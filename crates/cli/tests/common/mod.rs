//! Hermetic sandbox for running the real `apvm` binary in integration tests.
//!
//! Every spawned process gets a **cleared environment** plus a small
//! allow-list, so nothing from the developer's machine leaks in:
//!
//! - `HOME`/`USERPROFILE` → a temp dir (redirects `~/.apvm`, `~/.claude` and
//!   `~/.agents`; verified empirically — the `directories` crate honors
//!   `HOME` on Unix);
//! - the working directory → a temp dir (project-local skill installs);
//! - `PATH=/usr/bin:/bin`, and before them a `docker`, a `podman` and a `gh`
//!   that only fail ([`Sandbox::barrier_dir`]). A test with a `PATH` of its own
//!   puts its folder before [`Sandbox::path`];
//! - `GH_HOST` → a host that does not exist, and `GH_CONFIG_DIR` → a missing
//!   folder, so that a test with a `PATH` of its own gets no login of this
//!   machine's user either: a real `gh auth token` is asked for that host's,
//!   and would else find one in the system's key store, whatever its home;
//! - `DOCKER_HOST` and `CONTAINER_HOST` → a socket that does not exist, and
//!   `CONTAINERS_CONF` → settings that do not exist, so that a test with a
//!   `PATH` of its own reaches no real engine either. Without its settings no
//!   Podman does anything; before 4.0 it ignores `CONTAINER_HOST`;
//! - `APVM_LICENSES` → a missing file in a temp dir, for every run, so none
//!   can reach the real license file whatever its home;
//! - `APVM_NO_UPDATE_CHECK=1` and `NO_COLOR=1`; no `GITHUB_TOKEN`/`GH_TOKEN`.
//!
//! Only `LLVM_PROFILE_FILE` and `TMPDIR` pass through: the first lets
//! coverage tools collect the child's profile, the second keeps the child's
//! own temp files in the system temp location.
//!
//! The harness is Unix-only by design: on Windows the home directory comes
//! from the Known Folder API and ignores `USERPROFILE`, so these tests could
//! touch the real profile there.
#![cfg(unix)]
// Each integration-test binary uses a different subset of these helpers.
#![allow(dead_code)]

pub mod engine;
pub mod key;
pub mod placed;
pub mod rocket;
pub mod shell;
pub mod terminal;

use std::ffi::OsStr;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use apvm_container::test_support::FakeEngine;
use tempfile::TempDir;

/// Path of the `apvm` binary Cargo built for this test run.
pub const APVM: &str = env!("CARGO_BIN_EXE_apvm");

/// The address every engine's program gets: nothing is there.
pub const NO_ENGINE: &str = "unix:///nonexistent/apvm-tests.sock";

/// The settings every Podman gets: they are not there, and it refuses to work.
pub const NO_SETTINGS: &str = "/nonexistent/apvm-tests.conf";

/// The host whose login every `gh` is asked for: nobody has one.
pub const NO_GH_HOST: &str = "apvm-tests.invalid";

/// The settings every `gh` gets, and apvm's look into them: they are not there.
pub const NO_GH_SETTINGS: &str = "/nonexistent/apvm-tests-gh";

/// Isolated home, working directory and cache location for one test.
pub struct Sandbox {
    /// Fake `$HOME` (holds `.apvm/`, `.claude/` and `.agents/`).
    home: TempDir,
    /// Working directory for every spawned command.
    cwd: TempDir,
    /// Parent of the (initially missing) `APVM_CACHE_DIR`.
    scratch: TempDir,
    /// When `true`, `APVM_CACHE_DIR` is not exported (exercises the config
    /// file / default cache location instead).
    without_cache_env: bool,
    /// Allow-listed variables to drop again (see [`Sandbox::without_env`]).
    removed_env: Vec<&'static str>,
}

impl Sandbox {
    /// Create a sandbox whose `APVM_CACHE_DIR` points at a missing directory
    /// under a private temp dir.
    pub fn new() -> Self {
        let sandbox = Self {
            home: TempDir::new().expect("temp home"),
            cwd: TempDir::new().expect("temp cwd"),
            scratch: TempDir::new().expect("temp scratch"),
            without_cache_env: false,
            removed_env: Vec::new(),
        };
        let dir = sandbox.barrier_dir();
        std::fs::create_dir(&dir).expect("a directory");
        for name in ["docker", "podman"] {
            FakeEngine::install(&dir, name).forbid();
        }
        rocket::write_tool(&dir, "gh", "exit 1");
        sandbox
    }

    /// Create a sandbox that does **not** export `APVM_CACHE_DIR`, so the
    /// cache location comes from the config file or the `~/.apvm/cache`
    /// default (both inside the fake home).
    pub fn without_cache_env() -> Self {
        Self {
            without_cache_env: true,
            ..Self::new()
        }
    }

    /// Do not export `key` (one of the allow-listed defaults, e.g.
    /// `NO_COLOR`) to commands from this sandbox.
    pub fn without_env(mut self, key: &'static str) -> Self {
        self.removed_env.push(key);
        self
    }

    /// The fake home directory.
    pub fn home(&self) -> &Path {
        self.home.path()
    }

    /// The working directory every command runs in.
    pub fn cwd(&self) -> &Path {
        self.cwd.path()
    }

    /// The value exported as `APVM_CACHE_DIR` (missing until something
    /// creates it).
    pub fn cache_env_dir(&self) -> PathBuf {
        self.scratch.path().join("cache")
    }

    /// A private scratch directory for test fixtures.
    pub fn scratch(&self) -> &Path {
        self.scratch.path()
    }

    /// The directory with a `docker`, a `podman` and a `gh` that fail whatever
    /// they are asked. It stands before the system's in `PATH`.
    pub fn barrier_dir(&self) -> PathBuf {
        self.scratch().join("barrier")
    }

    /// The default `PATH` of every command.
    pub fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.barrier_dir().display())
    }

    /// [`Self::path`] with `dir` before it, for a test's own stand-ins.
    pub fn path_after(&self, dir: &Path) -> String {
        format!("{}:{}", dir.display(), self.path())
    }

    /// `~/.apvm/config.json` inside the fake home.
    pub fn config_file(&self) -> PathBuf {
        self.home().join(".apvm").join("config.json")
    }

    /// `~/.apvm/inventory.json` inside the fake home: the default site
    /// inventory.
    pub fn inventory_file(&self) -> PathBuf {
        self.home().join(".apvm").join("inventory.json")
    }

    /// The value exported as `APVM_LICENSES` (missing until something
    /// creates it).
    pub fn licenses_file(&self) -> PathBuf {
        self.scratch.path().join("licenses.json")
    }

    /// `~/.claude/skills/apvm-cli` inside the fake home.
    pub fn global_skill_dir(&self) -> PathBuf {
        self.home().join(".claude").join("skills").join("apvm-cli")
    }

    /// The working directory with symlinks resolved — what the child sees
    /// as its current directory (`getcwd`). On macOS the temp dir lives
    /// under `/var`, a symlink to `/private/var`, so paths apvm builds from
    /// its cwd differ textually from [`Sandbox::cwd`]; output assertions
    /// must use this.
    pub fn canonical_cwd(&self) -> PathBuf {
        self.cwd().canonicalize().expect("canonical cwd")
    }

    /// `./.claude/skills/apvm-cli` inside the working directory, as apvm
    /// prints it (built on [`Sandbox::canonical_cwd`]).
    pub fn local_skill_dir(&self) -> PathBuf {
        self.canonical_cwd()
            .join(".claude")
            .join("skills")
            .join("apvm-cli")
    }

    /// `~/.agents/skills/apvm-cli` inside the fake home: the global skill
    /// for other agents.
    pub fn global_agents_skill_dir(&self) -> PathBuf {
        self.home().join(".agents").join("skills").join("apvm-cli")
    }

    /// `./.agents/skills/apvm-cli` inside the working directory: the
    /// project-local skill for other agents, as apvm prints it (built on
    /// [`Sandbox::canonical_cwd`]).
    pub fn local_agents_skill_dir(&self) -> PathBuf {
        self.canonical_cwd()
            .join(".agents")
            .join("skills")
            .join("apvm-cli")
    }

    /// Build a hermetic command for `binary` (see the module docs).
    pub fn command_for(&self, binary: &Path) -> Command {
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .current_dir(self.cwd())
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("PATH", self.path())
            .env("DOCKER_HOST", NO_ENGINE)
            .env("CONTAINER_HOST", NO_ENGINE)
            .env("CONTAINERS_CONF", NO_SETTINGS)
            .env("GH_HOST", NO_GH_HOST)
            .env("GH_CONFIG_DIR", NO_GH_SETTINGS)
            .env("APVM_LICENSES", self.licenses_file())
            .env("APVM_NO_UPDATE_CHECK", "1")
            .env("NO_COLOR", "1");
        for passthrough in ["LLVM_PROFILE_FILE", "TMPDIR"] {
            if let Some(value) = std::env::var_os(passthrough) {
                cmd.env(passthrough, value);
            }
        }
        if !self.without_cache_env {
            cmd.env("APVM_CACHE_DIR", self.cache_env_dir());
        }
        for key in &self.removed_env {
            cmd.env_remove(key);
        }
        cmd
    }

    /// [`Self::command_for`] the test's `apvm`, whose main thread gets a stack of
    /// 512 KB. Windows gives a program 1 MB; with half of it, a test also
    /// notices a run that needs less than that now and may need more later.
    pub fn command_with_small_stack(&self) -> Command {
        let mut command = self.command_for(Path::new("/bin/sh"));
        command
            .args(["-c", "ulimit -s 512 && exec \"$0\" \"$@\""])
            .arg(APVM);
        command
    }

    /// Run the test's `apvm` binary with `args` and empty stdin.
    pub fn run(&self, args: &[&str]) -> Output {
        self.run_binary(Path::new(APVM), args, "")
    }

    /// Run the test's `apvm` binary with `args`, empty stdin, and the extra
    /// environment variables `env` (e.g. `APVM_INVENTORY`).
    pub fn run_with_env(&self, args: &[&str], env: &[(&str, &OsStr)]) -> Output {
        spawn_retrying_busy(|| {
            self.command_for(Path::new(APVM))
                .args(args)
                .envs(env.iter().copied())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("apvm must be spawnable")
        .wait_with_output()
        .expect("apvm must finish")
    }

    /// Run `binary` with `args`, feeding `stdin` and then closing it.
    ///
    /// The child may exit without reading `stdin` (see [`write_input`]);
    /// judge that from its output. `stdin` is written before the output is
    /// read, so keep it under the pipe buffer (64 KiB on Linux, as little as
    /// 16 KiB on macOS) whenever the child reads it and also writes a lot, or
    /// both sides block.
    pub fn run_binary(&self, binary: &Path, args: &[&str], stdin: &str) -> Output {
        let mut child = spawn_retrying_busy(|| {
            self.command_for(binary)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("apvm must be spawnable");
        // Dropping the handle closes stdin, so a prompt sees EOF after `stdin`.
        write_input(
            &mut child.stdin.take().expect("piped stdin"),
            stdin.as_bytes(),
        );
        child.wait_with_output().expect("apvm must finish")
    }

    /// Copy the test's `apvm` binary to `<home>/.apvm/bin/apvm` and return
    /// that path — the installer's layout. Self-destructive commands
    /// (`uninstall`) run against this throwaway copy, never the build output.
    ///
    /// Each call makes a new file, never writes into an earlier copy: macOS
    /// keeps what it knows of a file's code signature when the file is
    /// overwritten, and may kill (`SIGKILL`) what runs from it next
    /// (<https://developer.apple.com/documentation/security/updating-mac-software>);
    /// Linux refuses to overwrite a copy that still runs.
    pub fn installed_copy(&self) -> PathBuf {
        let bin_dir = self.home().join(".apvm").join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        let copy = bin_dir.join("apvm");
        match std::fs::remove_file(&copy) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                panic!("remove the earlier copy: {error}")
            }
            _ => {}
        }
        std::fs::copy(APVM, &copy).expect("copy apvm binary");
        copy
    }
}

/// A `git` for a test's own repository in `dir`: neither the repository this
/// process may be running for (a hook in a linked worktree gets its `GIT_DIR`)
/// nor this machine's settings (signing, …) reach it.
pub fn git_in(dir: &Path) -> Command {
    let mut git = apvm_core::git::command();
    git.current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS");
    git
}

/// Run `git <args>` in `repo`, at a fixed time and without this machine's
/// settings, so that a commit is always the same.
pub fn git(repo: &Path, args: &[&str]) {
    let time = "2026-01-02T03:04:05Z";
    let out = git_in(repo)
        .args(args)
        .env("GIT_DEFAULT_HASH", "sha1")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.test")
        .env("GIT_AUTHOR_DATE", time)
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.test")
        .env("GIT_COMMITTER_DATE", time)
        .output()
        .expect("git runs");
    assert_exit(&out, 0);
}

/// Write `input` to a child's stdin, treating a closed pipe as "not read".
///
/// A child may legitimately exit without reading its input (e.g. `apvm`
/// refusing a confirmation without a terminal), so the write races with its
/// exit and fails with `EPIPE` when the exit wins. Rust ignores `SIGPIPE` in
/// every binary it builds, test harnesses included, so that arrives as
/// [`ErrorKind::BrokenPipe`] instead of killing the test; it is ignored, and
/// the test judges the child by its output and exit status. Any other write
/// error panics.
///
/// # Arguments
///
/// * `stdin` - The child's piped stdin
/// * `input` - The bytes to write
pub fn write_input(stdin: &mut impl Write, input: &[u8]) {
    match stdin.write_all(input) {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => panic!("write stdin: {error}"),
        _ => {}
    }
}

/// Run `spawn`, retrying while the executable is "busy" (`ETXTBSY`).
///
/// Linux refuses to execute a file that any process holds open for writing.
/// A freshly written binary (e.g. [`Sandbox::installed_copy`]) can be hit by
/// that: if another test thread forks while the copy is still open for
/// writing, its child inherits that handle until its own `exec` closes it.
/// Retrying after a short, growing pause is the standard remedy; any other
/// outcome is returned as is.
///
/// # Arguments
///
/// * `spawn` - Starts the process (called again on each retry)
///
/// # Errors
///
/// The last spawn error, after up to 20 attempts for a busy executable.
pub fn spawn_retrying_busy(
    mut spawn: impl FnMut() -> std::io::Result<Child>,
) -> std::io::Result<Child> {
    let mut attempt = 1;
    loop {
        match spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 20 => {
                std::thread::sleep(std::time::Duration::from_millis(10 * attempt));
                attempt += 1;
            }
            result => return result,
        }
    }
}

/// What a stderr that can't be written is: a pipe whose reader is gone, and a
/// full disk where there is `/dev/full` (Linux). Each with its name.
#[cfg(unix)]
pub fn unwritable() -> Vec<(&'static str, Stdio)> {
    let (_, writer) = std::io::pipe().expect("a pipe");
    let full = std::fs::File::options().write(true).open("/dev/full");
    let full = full.ok().map(|file| ("a full disk", file.into()));
    let gone = ("a reader that is gone", writer.into());
    std::iter::once(gone).chain(full).collect()
}

/// Captured stdout as UTF-8 (lossy).
pub fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Captured stderr as UTF-8 (lossy).
pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Assert the process exited with `code`, printing both streams otherwise.
#[track_caller]
pub fn assert_exit(out: &Output, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "unexpected exit status\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout(out),
        stderr(out)
    );
}

/// The repository copy of a skill file, e.g. `SKILL.md` — the source the
/// binary embeds at compile time.
pub fn repo_skill_file(rel_path: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.claude/skills/apvm-cli")
        .join(rel_path);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

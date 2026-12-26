//! Identical builds at the same time run once (issue #3), proven with real
//! `apvm` processes: what one shares, and what the others do when it is
//! killed, fails or cannot store its result yet. The cases inside one process
//! are core's (`commands/build/turn_tests.rs`), the texts are those of
//! `cli_json/build.rs`.
//!
//! The processes meet through files: a packaging script records each run and
//! stalls while its `stall-<run>` exists; that a build waits is read from its
//! `--verbose` output. No test relies on a sleep being long enough, every
//! wait ends ([`until`]), and what is left behind on purpose ends with its
//! [`Stage`]. Hermetic: git takes a scratch repository for Imagify's, and the
//! site is the fake server of [`lab`].
//!
//! Unix only: so are the sandbox, the fake server and Imagify's build.
#![cfg(unix)]

mod common;
#[path = "common/lab.rs"]
mod lab;

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime};

use apvm_process::test_support::{lines, running, stops_soon};
use apvm_storage::ArtifactStore;
use common::{APVM, Sandbox, assert_exit, git_in, spawn_retrying_busy};
use lab::Lab;
use sha2::{Digest, Sha256};

/// The longest a test waits for one thing to happen: far more than it takes,
/// as a busy CI machine can be ten times slower than a developer's.
const PATIENCE: Duration = Duration::from_secs(60);

/// What all builds here make: one commit of Imagify in one version.
const IMAGIFY: [&str; 4] = ["imagify", "branch:develop", "--ver", "1.0"];

/// The file name of its package.
const ZIP: &str = "imagify-1.0.zip";

/// Wait until `happened`; panics after [`PATIENCE`].
#[track_caller]
fn until(what: &str, mut happened: impl FnMut() -> bool) {
    let start = Instant::now();
    while !happened() {
        assert!(start.elapsed() < PATIENCE, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The SHA-256 of `bytes`, as the cache records it.
fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---- the stage ----------------------------------------------------------------

/// A repository of Imagify whose packaging the test directs, run by run, and
/// the processes that build it with one cache.
struct Stage<'a> {
    sandbox: &'a Sandbox,
}

impl<'a> Stage<'a> {
    /// The repository and stand-ins for the tools of its build in `sandbox`.
    /// Run 1 stalls; runs 1 and 2 make different packages.
    fn new(sandbox: &'a Sandbox) -> Self {
        let stage = Self { sandbox };
        for dir in ["marks", "bin", "tmp", "repo/bin"] {
            fs::create_dir_all(sandbox.scratch().join(dir)).expect("directory");
        }
        for run in [1, 2] {
            stage.package(run, format!("made by run {run}").as_bytes());
        }
        stage.set("stall-1");
        // `gh` too: the real one could hand out a token.
        for tool in ["gh", "composer", "npm", "curl", "rsync", "zip"] {
            let tool = sandbox.scratch().join("bin").join(tool);
            fs::write(&tool, "#!/bin/sh\nexit 1\n").expect("tool");
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("executable");
        }
        stage.repository();
        stage
    }

    /// Commit the plugin and its packaging script, and send git there
    /// instead of to GitHub.
    fn repository(&self) {
        let repo = self.sandbox.scratch().join("repo");
        let plugin = "<?php\n/**\n * Plugin Name: Imagify\n * Version: 1.0\n */\n\
                      define( 'IMAGIFY_VERSION', '1.0' );\n";
        fs::write(repo.join("imagify.php"), plugin).expect("plugin");
        // Ends by itself after some minutes, whatever becomes of the test:
        // later than any wait of the test, which must not see it go on.
        let script = format!(
            "marks='{}'\n\
             echo $$ >> \"$marks/runs\"\n\
             run=$(($(wc -l < \"$marks/runs\")))\n\
             i=0; while [ -e \"$marks/stall-$run\" ] && [ $i -lt 6000 ]; do\n\
             sleep 0.05; i=$((i + 1)); done\n\
             if [ -e \"$marks/fail-$run\" ]; then exit 3; fi\n\
             mkdir -p generatedpackages && cp \"$marks/package-$run\" \"generatedpackages/$1\"\n",
            self.mark("").display()
        );
        fs::write(repo.join("bin/build-zip.sh"), script).expect("script");
        let identity = ["-c", "user.name=T", "-c", "user.email=t@example.test"];
        for args in [
            &["init", "-q", "-b", "develop"][..],
            &["add", "."],
            &["commit", "-q", "-m", "Imagify"],
        ] {
            let out = git_in(&repo).args(identity).args(args).output();
            assert_exit(&out.expect("git runs"), 0);
        }
        let config = format!(
            "[url \"file://{}\"]\n\tinsteadOf = https://github.com/wp-media/imagify-plugin.git\n",
            repo.display()
        );
        fs::write(self.sandbox.home().join(".gitconfig"), config).expect("git's config");
    }

    /// The file `name` through which the test and the packaging script meet.
    fn mark(&self, name: &str) -> PathBuf {
        self.sandbox.scratch().join("marks").join(name)
    }

    /// Make the mark `name` (`stall-<run>`, `fail-<run>`).
    fn set(&self, name: &str) {
        fs::write(self.mark(name), "").expect("mark");
    }

    /// Let run 1 go on.
    fn go_on(&self) {
        fs::remove_file(self.mark("stall-1")).expect("it stalls");
    }

    /// Make `bytes` what run number `run` packages.
    fn package(&self, run: usize, bytes: &[u8]) {
        fs::write(self.mark(&format!("package-{run}")), bytes).expect("package");
    }

    /// The process of each run of the packaging script so far.
    fn runs(&self) -> Vec<String> {
        lines(&self.mark("runs"))
    }

    /// Start `apvm <args>`, called `name` here, with its output in files.
    /// Its temporary files go where the sandbox removes them, as a killed
    /// process leaves some.
    fn start(&self, name: &'static str, args: &[&str]) -> Process<'_> {
        let scratch = self.sandbox.scratch();
        let output = |stream: &str| scratch.join(format!("{name}.{stream}"));
        let create = |stream: &str| File::create(output(stream)).expect("output file");
        let path = format!("{}:/usr/bin:/bin", scratch.join("bin").display());
        let mut command = self.sandbox.command_for(Path::new(APVM));
        command
            .args(args)
            .env("PATH", path)
            .env("TMPDIR", scratch.join("tmp"))
            .stdin(Stdio::null())
            .stdout(create("out"))
            .stderr(create("err"));
        Process {
            stage: self,
            name,
            child: spawn_retrying_busy(|| command.spawn()).expect("apvm starts"),
        }
    }

    /// Start a build that delivers into a directory of its own.
    fn build(&self, name: &'static str) -> Process<'_> {
        let out = self.out(name);
        let out = out.to_str().expect("UTF-8");
        let args = [
            &["build"],
            &IMAGIFY[..2],
            &[out],
            &IMAGIFY[2..],
            &["--json", "--verbose"],
        ];
        self.start(name, &args.concat())
    }

    /// [`Self::build`] that stalls while it packages (run 1), holding the
    /// build lock.
    fn holder(&self) -> Process<'_> {
        let mut holder = self.build("holder");
        until("the holder packages", || {
            holder.assert_runs();
            self.runs().len() == 1
        });
        holder
    }

    /// Where the build `name` delivers.
    fn out(&self, name: &str) -> PathBuf {
        self.sandbox.scratch().join("out").join(name)
    }

    /// When somebody last took a lock of a build. Each question of a waiting
    /// build takes one for a moment.
    fn last_locked(&self) -> Option<SystemTime> {
        let locks = fs::read_dir(self.sandbox.cache_env_dir().join(".apvm-locks")).ok()?;
        let files = locks.flatten().filter_map(|lock| lock.metadata().ok());
        files.filter_map(|file| file.modified().ok()).max()
    }

    /// Hold the lock that a write to the cache needs, until dropped.
    fn lock_cache(&self) -> File {
        let lock = self.sandbox.cache_env_dir().join(".apvm.lock");
        let lock = File::options().write(true).open(lock).expect("lock file");
        until("the cache is not in use", || lock.try_lock().is_ok());
        lock
    }

    /// Check that the packaging ran `count` times, and that all the cache
    /// holds is one build with the package of the last run.
    #[track_caller]
    fn assert_made_in_runs(&self, count: usize) {
        assert_eq!(self.runs().len(), count, "runs of the packaging script");
        let package = fs::read(self.mark(&format!("package-{count}"))).expect("package");
        let store = ArtifactStore::open(self.sandbox.cache_env_dir()).expect("cache");
        let builds = store.list_builds(None, None).expect("builds");
        let cached: Vec<_> = builds
            .iter()
            .flat_map(|build| &build.artifacts)
            .map(|file| (file.filename.as_str(), file.sha256.clone()))
            .collect();
        assert_eq!((builds.len(), cached), (1, vec![(ZIP, sha256(&package))]));
    }
}

impl Drop for Stage<'_> {
    /// End what a killed build left running, before the files go.
    fn drop(&mut self) {
        let _ = fs::remove_file(self.mark("stall-1"));
        let left: Vec<_> = self.runs().into_iter().filter(|p| !stops_soon(p)).collect();
        if !std::thread::panicking() {
            assert!(left.is_empty(), "still running: {left:?}");
        }
    }
}

/// A running `apvm`, killed at the latest when the test ends.
struct Process<'a> {
    stage: &'a Stage<'a>,
    name: &'static str,
    child: Child,
}

impl Process<'_> {
    /// What it wrote to `stream` (`out`, `err`) so far.
    fn output(&self, stream: &str) -> String {
        let file = format!("{}.{stream}", self.name);
        fs::read_to_string(self.stage.sandbox.scratch().join(file)).expect("output")
    }

    /// Print what it wrote. Never panics, as that would abort a test that
    /// is failing: hence no `eprintln!`. The test harness does not capture
    /// this, so it names the test.
    fn show(&self) {
        let test = std::thread::current();
        let test = test.name().unwrap_or("a test");
        let mut shown = format!("---- {test}: what '{}' wrote ----\n", self.name);
        for stream in ["out", "err"] {
            let file = format!("{}.{stream}", self.name);
            let text = match fs::read(self.stage.sandbox.scratch().join(file)) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(error) => format!("(cannot be read: {error})"),
            };
            shown.push_str(&format!("std{stream}:\n{}\n", text.trim_end()));
        }
        let _ = std::io::stderr().write_all(shown.as_bytes());
    }

    /// Check that it has not ended.
    #[track_caller]
    fn assert_runs(&mut self) {
        let ended = self.child.try_wait().expect("its status");
        let (name, stderr) = (self.name, self.output("err"));
        assert!(ended.is_none(), "{name} ended, {ended:?}:\n{stderr}");
    }

    /// Wait until it waits for the build of the holder.
    #[track_caller]
    fn waits(&mut self) {
        let wait = "[Waiting for another build] Waiting for another build of imagify v1.0 @ ";
        until("it waits for the other build", || {
            self.assert_runs();
            assert_eq!(self.stage.runs().len(), 1, "{} builds too", self.name);
            self.output("err").contains(wait)
        });
    }

    /// Wait until it, the only one that waits, asked twice more whether to go
    /// on, and check that it still waits.
    #[track_caller]
    fn waits_on(&mut self) {
        for _ in 0..2 {
            let before = self.stage.last_locked();
            until("it asks again", || {
                self.assert_runs();
                assert_eq!(self.stage.runs().len(), 1, "{} builds too", self.name);
                self.stage.last_locked() > before
            });
        }
    }

    /// Kill it without giving it a chance to clean up (`SIGKILL`).
    fn kill(&mut self) {
        self.child.kill().expect("killed");
        self.child.wait().expect("its status");
    }

    /// Wait for its end.
    #[track_caller]
    fn ends(&mut self) -> ExitStatus {
        let mut status = None;
        until("it ends", || {
            status = self.child.try_wait().expect("its status");
            status.is_some()
        });
        status.expect("it ended")
    }

    /// Wait for its success; the document it printed.
    #[track_caller]
    fn succeeds(&mut self) -> serde_json::Value {
        let status = self.ends();
        let (name, stderr) = (self.name, self.output("err"));
        assert!(status.success(), "{name}: {status}\n{stderr}");
        serde_json::from_str(&self.output("out")).expect("one JSON document")
    }

    /// Wait for its success, and check that it delivered the package of run
    /// number `run`, from `origin` (`built`, `cache`).
    #[track_caller]
    fn delivers(&mut self, run: usize, origin: &str) {
        let document = self.succeeds();
        assert_eq!(document["artifacts"][0]["origin"], origin, "{}", self.name);
        let delivered = fs::read(self.stage.out(self.name).join(ZIP)).expect("delivered");
        let package = fs::read(self.stage.mark(&format!("package-{run}"))).expect("package");
        assert_eq!(sha256(&delivered), sha256(&package), "{}", self.name);
    }
}

impl Drop for Process<'_> {
    /// End it. If the test failed, show what it wrote, as its files go now.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            self.show();
        }
    }
}

// ---- builds -------------------------------------------------------------------

#[test]
fn two_processes_build_once_and_the_second_waits_until_the_result_is_cached() {
    let sandbox = Sandbox::new();
    let stage = Stage::new(&sandbox);
    let mut holder = stage.holder();
    let mut waiter = stage.build("waiter");
    waiter.waits();

    // The holder delivers, but cannot store its result yet.
    let cache = stage.lock_cache();
    stage.go_on();
    let delivered = stage.out("holder").join(ZIP);
    until("the holder delivered", || delivered.exists());
    waiter.waits_on();
    holder.assert_runs();
    drop(cache);

    holder.delivers(1, "built");
    waiter.delivers(1, "cache");
    stage.assert_made_in_runs(1);
}

#[test]
fn a_waiter_builds_when_the_holder_is_killed_though_its_child_lives_on() {
    let sandbox = Sandbox::new();
    let stage = Stage::new(&sandbox);
    let mut holder = stage.holder();
    let mut waiter = stage.build("waiter");
    waiter.waits();

    holder.kill();
    waiter.delivers(2, "built");
    assert!(running(&stage.runs()[0]), "control: the child lived on");
    stage.assert_made_in_runs(2);
}

#[test]
fn a_waiter_builds_when_the_holder_fails() {
    let sandbox = Sandbox::new();
    let stage = Stage::new(&sandbox);
    stage.set("fail-1");
    let mut holder = stage.holder();
    let mut waiter = stage.build("waiter");
    waiter.waits();

    stage.go_on();
    assert_eq!(holder.ends().code(), Some(1), "{}", holder.output("err"));
    waiter.delivers(2, "built");
    stage.assert_made_in_runs(2);
}

#[test]
fn a_killed_waiter_disturbs_neither_the_holder_nor_the_next_waiter() {
    let sandbox = Sandbox::new();
    let stage = Stage::new(&sandbox);
    let mut holder = stage.holder();
    let mut killed = stage.build("killed");
    killed.waits();
    killed.kill();

    let mut waiter = stage.build("waiter");
    waiter.waits();
    holder.assert_runs();
    stage.go_on();
    holder.delivers(1, "built");
    waiter.delivers(1, "cache");
    assert!(!stage.out("killed").join(ZIP).exists());
    stage.assert_made_in_runs(1);
}

// ---- an install ---------------------------------------------------------------

#[test]
fn an_install_that_waits_for_a_build_leaves_its_site_free() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let stage = Stage::new(&lab.sandbox);
    let zip = lab.zip_of("built.zip", "imagify", "1.0", "", &[]);
    stage.package(1, &fs::read(zip).expect("zip"));
    let mut holder = stage.holder();
    let install = [
        &["wp", "install", "-s", "lab"],
        &IMAGIFY[..],
        &["-y", "--json", "--verbose"],
    ];
    let mut install = stage.start("install", &install.concat());
    install.waits();

    assert!(!lab.lock_dir().exists(), "it holds the site");
    assert_eq!(lab.tmp_entries(), [""; 0], "nothing is staged");
    // Another process changes the site meanwhile, without waiting for it.
    let deactivate = "wp deactivate -s lab akismet --lock-wait 0";
    let args: Vec<_> = deactivate.split(' ').collect();
    assert_exit(&lab.run(&args), 0);
    assert_eq!(lab.wp_plugins(), "akismet inactive\n");
    install.waits_on();

    stage.go_on();
    holder.delivers(1, "built");
    let document = install.succeeds();
    assert_eq!(document["build"]["artifacts"][0]["origin"], "cache");
    assert_eq!(lab.wp_plugins(), "akismet inactive\nimagify inactive\n");
    stage.assert_made_in_runs(1);
}

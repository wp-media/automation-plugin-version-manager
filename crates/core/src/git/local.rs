//! A developer's local git repository, opened read-only for `--repo` builds.
//!
//! apvm never writes to it (no index refresh, no lock files): every `git`
//! here is read-only plumbing run with `GIT_OPTIONAL_LOCKS=0`, through the
//! isolated [`super::tokio_command`]. The build itself runs in a temporary
//! clone made from [`LocalRepo::root`].

use std::path::{Path, PathBuf};

use crate::commands::deadline::{BuildLimits, step, within};
use crate::{Error, Result};

mod clone;
mod overlay;
mod resolve;
mod trust;

pub use overlay::{
    LARGE_UNTRACKED_BYTES, LARGE_UNTRACKED_FILES, Overlay, OverlayStats, OverlayWarning,
    safe_relative,
};
pub use resolve::LocalRef;
pub(crate) use resolve::is_ref_name;
pub use trust::{LocalTrust, UntrustedReason, UntrustedRepo};

/// Environment that stops read-only git commands from taking optional locks
/// (e.g. the index refresh `git status` would write).
const NO_OPTIONAL_LOCKS: (&str, &str) = ("GIT_OPTIONAL_LOCKS", "0");

/// Untranslated git messages, so [`failure_reason`] can match them.
const C_LOCALE: (&str, &str) = ("LC_ALL", "C");

/// Stops a partial (promisor) clone from fetching missing objects from its
/// remote during a read (git 2.44+; older git ignores it).
const NO_LAZY_FETCH: (&str, &str) = ("GIT_NO_LAZY_FETCH", "1");

/// Config overriding a user's `core.ignoreStat=true` for one command.
const IGNORE_STAT_OFF: [&str; 2] = ["-c", "core.ignoreStat=false"];
/// Config keeping a `core.fsmonitor` hook (a command in the repository's
/// config, which `diff-index` and `ls-files` would run) from running: the
/// user approves a commit's build scripts, not their config's commands.
/// Clean/smudge filters stay on (git-lfs needs them).
const FSMONITOR_OFF: [&str; 2] = ["-c", "core.fsmonitor=false"];

/// A local git work tree, validated by [`LocalRepo::open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRepo {
    /// Absolute work-tree root as git reports it; valid UTF-8 (it becomes
    /// the clone source "URL").
    root: PathBuf,
}

/// What `rev-parse --is-bare-repository --is-inside-work-tree` says about a
/// directory inside a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Location {
    /// Inside a work tree: usable.
    WorkTree,
    /// A bare repository (no work tree to build).
    Bare,
    /// In a repository but outside its work tree (e.g. inside `.git`).
    OutsideWorkTree,
}

impl LocalRepo {
    /// Opens the work tree containing `path` (the path itself or any of its
    /// subdirectories; a linked worktree resolves to that worktree's root).
    ///
    /// # Arguments
    /// * `path` - A directory inside the repository; relative paths resolve
    ///   against the current directory.
    ///
    /// # Returns
    /// The repository, rooted at its absolute work-tree root.
    ///
    /// # Errors
    /// * [`Error::LocalRepo`] - `path` is empty, missing, unreadable, not a
    ///   directory, not in a git repository, owned by another user (git's
    ///   `safe.directory`), otherwise refused by git, in a bare repository,
    ///   outside the work tree (e.g. inside `.git`), or its root is not
    ///   valid UTF-8 or not absolute.
    /// * [`Error::Git`] - `git` could not be run or failed unexpectedly.
    pub async fn open(path: &Path) -> Result<Self> {
        let abs = std::path::absolute(path)
            .map_err(|e| local_error(path, format!("is not a valid path: {e}")))?;
        ensure_directory(&abs).await?;
        match location(&abs).await? {
            Location::WorkTree => {}
            Location::Bare => {
                return Err(local_error(&abs, "is a bare repository (no work tree)"));
            }
            Location::OutsideWorkTree => {
                return Err(local_error(
                    &abs,
                    "is outside the repository's work tree (e.g. inside .git)",
                ));
            }
        }
        Ok(Self {
            root: top_level(&abs).await?,
        })
    }

    /// [`Self::open`], stopped at `limits`: a directory on a dead network
    /// mount answers neither `git` nor a plain read.
    ///
    /// A `git` that is stopped is killed. A read of the directory cannot be
    /// interrupted: it goes on in a blocking thread, which dropping the
    /// runtime waits for (`Runtime::shutdown_timeout` does not).
    ///
    /// # Arguments
    /// * `path` - As for [`Self::open`].
    /// * `limits` - The limits of the build to come. Opening is one step of
    ///   it (`resolve the reference`), and may take no longer than the whole
    ///   build either.
    ///
    /// # Errors
    /// * [`Error::BuildTimedOut`] - a limit was reached.
    /// * [`Error::Config`] - a limit is zero.
    /// * Those of [`Self::open`].
    pub async fn open_within(path: &Path, limits: BuildLimits) -> Result<Self> {
        limits.check()?;
        let open = within(limits.step, Some(step::RESOLVE), Self::open(path));
        within(limits.build, None, open).await
    }

    /// The absolute work-tree root (valid UTF-8).
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// Builds [`Error::LocalRepo`] for `path`.
fn local_error(path: &Path, reason: impl Into<String>) -> Error {
    Error::LocalRepo {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// Fails unless `path` exists and is a directory (symlinks followed).
async fn ensure_directory(path: &Path) -> Result<()> {
    match tokio::fs::metadata(path).await {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(local_error(path, "is not a directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(local_error(path, "does not exist"))
        }
        Err(e) => Err(local_error(path, format!("cannot be read: {e}"))),
    }
}

/// The base of every `git` this module runs: `git -C <dir>`, isolated from
/// the caller's repository ([`super::tokio_command`]), with optional locks
/// disabled and messages in the C locale (so [`failure_reason`] can match
/// them), and `core.ignoreStat` off (a user's `true` would trust stale
/// index stat data). Callers add arguments and any extra environment.
fn git_at(dir: &Path) -> tokio::process::Command {
    let mut cmd = super::tokio_command();
    cmd.env(NO_OPTIONAL_LOCKS.0, NO_OPTIONAL_LOCKS.1)
        .env(C_LOCALE.0, C_LOCALE.1)
        .args(IGNORE_STAT_OFF)
        .arg("-C")
        .arg(dir);
    cmd
}

/// [`git_at`] for reading the user's repository: lazy fetches are disabled
/// too, so a partial clone's missing objects are never fetched into it, and
/// so is its `core.fsmonitor` hook ([`FSMONITOR_OFF`]). Every git command
/// apvm runs in the user's repository is built here, `commit:` lookups
/// included for consistency (their plumbing, `rev-parse --disambiguate`
/// and `cat-file -t`, invokes neither the hook nor lazy fetches).
fn source_git(dir: &Path) -> tokio::process::Command {
    let mut cmd = git_at(dir);
    cmd.env(NO_LAZY_FETCH.0, NO_LAZY_FETCH.1)
        .args(FSMONITOR_OFF);
    cmd
}

/// Runs read-only `git -C <dir> <args>` in the user's repository
/// ([`source_git`]).
///
/// # Returns
/// The process output, whatever its exit status.
///
/// # Errors
/// [`Error::Git`] when `git` cannot be started.
async fn git_in(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    crate::process::output(source_git(dir).args(args))
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))
}

/// Classifies `dir` with `rev-parse --is-bare-repository --is-inside-work-tree`
/// (unlike `--show-toplevel`, it exits 0 in a bare repository).
///
/// # Errors
/// [`Error::LocalRepo`] when git exits non-zero (reason from
/// [`failure_reason`]), or
/// [`Error::Git`] for output it does not recognize.
async fn location(dir: &Path) -> Result<Location> {
    let out = git_in(
        dir,
        &["rev-parse", "--is-bare-repository", "--is-inside-work-tree"],
    )
    .await?;
    if !out.status.success() {
        let reason = failure_reason(&String::from_utf8_lossy(&out.stderr));
        return Err(local_error(dir, reason));
    }
    parse_location(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        Error::Git(format!(
            "unexpected git rev-parse output: {:?}",
            String::from_utf8_lossy(&out.stdout)
        ))
    })
}

/// git's message for a directory outside any repository.
const NOT_A_REPOSITORY: &str = "not a git repository";

/// git's message for a repository owned by another user.
const DUBIOUS_OWNERSHIP: &str = "detected dubious ownership";

/// The command git prints to trust a repository owned by another user.
const SAFE_DIRECTORY_FIX: &str = "git config --global --add safe.directory";

/// The line git prints right before [`SAFE_DIRECTORY_FIX`].
const EXCEPTION_INTRO: &str = "To add an exception for this directory, call:";

/// The reason for a failed `rev-parse`, from git's (C-locale) stderr, whose
/// first line is matched by prefix after `fatal: `:
/// - `not a git repository` → "is not in a git repository", keeping git's
///   detail for `not a git repository: <gitdir>` (a broken `.git` file);
/// - `detected dubious ownership` → git's `safe.directory` command;
/// - anything else → "could not be opened by git (<first line>)".
///
/// git's text has control characters escaped.
fn failure_reason(stderr: &str) -> String {
    let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    let message = first.strip_prefix("fatal: ").unwrap_or(first);
    if let Some(rest) = message.strip_prefix(NOT_A_REPOSITORY) {
        if rest.starts_with(':') {
            return format!(
                "is not in a git repository (git: {})",
                apvm_sites::printable(message)
            );
        }
        return "is not in a git repository".into();
    }
    if message.starts_with(DUBIOUS_OWNERSHIP) {
        let reason = "is owned by another user, so git refuses it";
        return match safe_directory_fix(stderr) {
            Some(fix) => format!(
                "{reason}; if you trust it, run: {}",
                apvm_sites::printable(fix)
            ),
            None => format!("{reason} (see git's safe.directory)"),
        };
    }
    if first.is_empty() {
        return "could not be opened by git".into();
    }
    format!(
        "could not be opened by git ({})",
        apvm_sites::printable(first)
    )
}

/// git's `safe.directory` command from a dubious-ownership refusal, only
/// when stderr has exactly git's shape: the `fatal:` line,
/// [`EXCEPTION_INTRO`], an empty line, then the command. git prints the
/// path raw, so a path with a newline adds lines (it appears twice) and is
/// refused rather than letting it forge or cut the command.
///
/// # Returns
/// The command (trimmed), or `None` when the shape or its argument's
/// quoting is not git's.
fn safe_directory_fix(stderr: &str) -> Option<&str> {
    let lines: Vec<&str> = stderr.lines().collect();
    let [_, intro, blank, command] = lines.as_slice() else {
        return None;
    };
    if intro.trim() != EXCEPTION_INTRO || !blank.trim().is_empty() {
        return None;
    }
    let command = command.trim();
    let arg = command
        .strip_prefix(SAFE_DIRECTORY_FIX)?
        .strip_prefix(' ')?;
    is_shell_word(arg).then_some(command)
}

/// Whether `arg` is one shell word as git writes it: unquoted without
/// whitespace or quotes, or single-quoted with each inner `'` written as
/// `'\''` (git's `sq_quote`).
fn is_shell_word(arg: &str) -> bool {
    let Some(quoted) = arg.strip_prefix('\'') else {
        return !arg.is_empty()
            && !arg.contains(|c: char| c.is_whitespace() || c == '\'' || c == '\\');
    };
    quoted
        .strip_suffix('\'')
        .is_some_and(|inner| inner.split("'\\''").all(|part| !part.contains('\'')))
}

/// Parses the two `true`/`false` lines of
/// `rev-parse --is-bare-repository --is-inside-work-tree`.
///
/// # Returns
/// The location, or `None` for any other output.
fn parse_location(stdout: &str) -> Option<Location> {
    let mut lines = stdout.lines().map(str::trim);
    let flags = (lines.next()?, lines.next()?, lines.next());
    match flags {
        ("true", _, None) => Some(Location::Bare),
        ("false", "true", None) => Some(Location::WorkTree),
        ("false", "false", None) => Some(Location::OutsideWorkTree),
        _ => None,
    }
}

/// The work-tree root containing `dir`, from `rev-parse --show-toplevel`.
///
/// # Errors
/// [`Error::LocalRepo`] when the root is not valid UTF-8 or not absolute
/// (e.g. a Cygwin `/cygdrive/c/…` path on Windows); [`Error::Git`]
/// when git fails or prints nothing.
async fn top_level(dir: &Path) -> Result<PathBuf> {
    let out = git_in(dir, &["rev-parse", "--show-toplevel"]).await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Git(format!(
            "git rev-parse --show-toplevel failed: {stderr}"
        )));
    }
    parse_top_level(out.stdout).map_err(|e| match e {
        TopLevelError::NotUtf8 => local_error(dir, "has a work-tree root that is not valid UTF-8"),
        TopLevelError::Empty => Error::Git("git rev-parse --show-toplevel printed nothing".into()),
        TopLevelError::NotAbsolute(root) => local_error(
            dir,
            format!(
                "has a work-tree root git reports as a relative path ('{}')",
                apvm_sites::printable(&root)
            ),
        ),
    })
}

/// Why `--show-toplevel` output is unusable.
#[derive(Debug, PartialEq, Eq)]
enum TopLevelError {
    /// The root path is not valid UTF-8.
    NotUtf8,
    /// git printed no path.
    Empty,
    /// The path is not absolute on this platform (the clone source must be).
    NotAbsolute(String),
}

/// Parses `--show-toplevel` output: one absolute path and a newline. Only
/// the line ending is removed, so a root ending in spaces stays intact.
fn parse_top_level(stdout: Vec<u8>) -> std::result::Result<PathBuf, TopLevelError> {
    let text = String::from_utf8(stdout).map_err(|_| TopLevelError::NotUtf8)?;
    let path = text.strip_suffix('\n').unwrap_or(&text);
    let path = path.strip_suffix('\r').unwrap_or(path);
    if path.is_empty() {
        return Err(TopLevelError::Empty);
    }
    let root = PathBuf::from(path);
    if !root.is_absolute() {
        return Err(TopLevelError::NotAbsolute(path.to_owned()));
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testutil::git;
    use tempfile::TempDir;

    /// The environment `cmd` sets (`None` = removed).
    fn envs(cmd: &tokio::process::Command) -> Vec<(String, Option<String>)> {
        cmd.as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    #[test]
    fn git_at_sets_the_base_environment_and_directory() {
        let cmd = git_at(Path::new("/r"));
        let set = envs(&cmd);
        assert!(set.contains(&("GIT_OPTIONAL_LOCKS".into(), Some("0".into()))));
        assert!(set.contains(&("LC_ALL".into(), Some("C".into()))));
        assert!(!set.iter().any(|(k, _)| k == "GIT_NO_LAZY_FETCH"));
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(args, ["-c", "core.ignoreStat=false", "-C", "/r"]);
    }

    #[test]
    fn source_git_also_disables_lazy_fetches() {
        let set = envs(&source_git(Path::new("/r")));
        assert!(set.contains(&("GIT_OPTIONAL_LOCKS".into(), Some("0".into()))));
        assert!(set.contains(&("LC_ALL".into(), Some("C".into()))));
        assert!(set.contains(&("GIT_NO_LAZY_FETCH".into(), Some("1".into()))));
    }

    #[test]
    fn source_git_also_disables_the_fsmonitor_hook() {
        let cmd = source_git(Path::new("/r"));
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(
            args,
            [
                "-c",
                "core.ignoreStat=false",
                "-C",
                "/r",
                "-c",
                "core.fsmonitor=false"
            ]
        );
    }

    const DATE: &str = "2024-01-01T10:00:00";

    /// A work tree with one commit, in a fresh temp dir.
    fn repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        git(dir.path(), &["init", "--quiet"], DATE);
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "c1"],
            DATE,
        );
        dir
    }

    /// `path` as git prints it (symlinks such as macOS `/var` resolved).
    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).expect("canonicalize")
    }

    /// Opens `path`, expecting [`Error::LocalRepo`]; returns its reason.
    async fn open_reason(path: &Path) -> String {
        match LocalRepo::open(path).await {
            Err(Error::LocalRepo { reason, .. }) => reason,
            other => panic!("expected Error::LocalRepo, got {other:?}"),
        }
    }

    const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);

    /// The limits of a build and of its steps, in hours.
    fn limits(build: u32, step: u32) -> BuildLimits {
        BuildLimits {
            build: Some(HOUR * build),
            step: Some(HOUR * step),
        }
    }

    /// The clock moves instead of the test waiting, so the real `git` (or the
    /// read of the directory before it) is what is too late, on every system.
    #[tokio::test(start_paused = true)]
    async fn opening_is_stopped_at_whichever_limit_comes_first() {
        let dir = repo();
        for (limits, stopped) in [
            (limits(2, 1), Some("resolve the reference")),
            (limits(1, 2), None),
        ] {
            let mut opening = std::pin::pin!(LocalRepo::open_within(dir.path(), limits));
            let first =
                std::future::poll_fn(|cx| std::task::Poll::Ready(opening.as_mut().poll(cx)));
            assert!(first.await.is_pending());
            tokio::time::advance(HOUR).await;
            let Err(Error::BuildTimedOut { limit, step }) = opening.await else {
                panic!("not stopped");
            };
            assert_eq!((limit, step.as_deref()), (HOUR, stopped));
        }
    }

    #[tokio::test]
    async fn within_its_limits_opening_ends_as_without_them() {
        let dir = repo();
        let opened = LocalRepo::open_within(dir.path(), limits(1, 1)).await;
        assert_eq!(
            opened.expect("open"),
            LocalRepo::open(dir.path()).await.expect("open")
        );

        let missing = dir.path().join("missing");
        let err = LocalRepo::open_within(&missing, limits(1, 1)).await;
        assert!(matches!(err, Err(Error::LocalRepo { .. })), "{err:?}");
    }

    #[tokio::test]
    async fn a_limit_of_zero_is_refused_before_anything_is_opened() {
        for zero in [limits(0, 1), limits(1, 0)] {
            let err = LocalRepo::open_within(Path::new("missing"), zero).await;
            assert!(matches!(err, Err(Error::Config(_))), "{err:?}");
        }
    }

    /// Compares two git-reported roots: canonicalized, so Windows'
    /// `C:/…` and `C:\…` forms compare equal.
    fn assert_root(repo: &LocalRepo, expected: &Path) {
        assert_eq!(canonical(repo.root()), canonical(expected));
    }

    #[tokio::test]
    async fn opens_the_work_tree_root() {
        let dir = repo();
        let opened = LocalRepo::open(dir.path()).await.expect("open");
        assert_root(&opened, dir.path());
        assert!(opened.root().is_absolute());
    }

    #[tokio::test]
    async fn a_subdirectory_resolves_to_the_root() {
        let dir = repo();
        let sub = dir.path().join("a/b");
        std::fs::create_dir_all(&sub).expect("mkdir");
        let opened = LocalRepo::open(&sub).await.expect("open");
        assert_root(&opened, dir.path());
    }

    #[tokio::test]
    async fn a_linked_worktree_resolves_to_its_own_root() {
        let dir = repo();
        let parent = TempDir::new().expect("temp dir");
        let wt = parent.path().join("wt");
        let wt_arg = wt.to_str().expect("utf-8 temp path");
        git(
            dir.path(),
            &["worktree", "add", "-q", "-b", "x", wt_arg],
            DATE,
        );
        let opened = LocalRepo::open(&wt).await.expect("open");
        assert_root(&opened, &wt);
    }

    #[tokio::test]
    async fn rejects_a_file() {
        let dir = repo();
        let file = dir.path().join("f");
        std::fs::write(&file, "x").expect("write");
        assert_eq!(open_reason(&file).await, "is not a directory");
    }

    #[tokio::test]
    async fn rejects_a_missing_path() {
        let dir = TempDir::new().expect("temp dir");
        assert_eq!(
            open_reason(&dir.path().join("missing")).await,
            "does not exist"
        );
    }

    #[tokio::test]
    async fn rejects_an_empty_path() {
        assert!(
            open_reason(Path::new(""))
                .await
                .starts_with("is not a valid path")
        );
    }

    #[tokio::test]
    async fn rejects_a_directory_outside_any_repository() {
        let dir = TempDir::new().expect("temp dir");
        assert_eq!(open_reason(dir.path()).await, "is not in a git repository");
    }

    #[tokio::test]
    async fn rejects_a_bare_repository() {
        let dir = TempDir::new().expect("temp dir");
        git(dir.path(), &["init", "--quiet", "--bare"], DATE);
        assert_eq!(
            open_reason(dir.path()).await,
            "is a bare repository (no work tree)"
        );
    }

    #[tokio::test]
    async fn rejects_the_git_directory() {
        let dir = repo();
        assert!(
            open_reason(&dir.path().join(".git"))
                .await
                .starts_with("is outside the repository's work tree")
        );
    }

    #[tokio::test]
    async fn error_names_the_path() {
        let dir = TempDir::new().expect("temp dir");
        let missing = dir.path().join("missing");
        let err = LocalRepo::open(&missing).await.expect_err("missing path");
        assert!(
            matches!(&err, Error::LocalRepo { path, .. } if path == &missing),
            "{err:?}"
        );
        let shown = err.to_string();
        assert!(shown.starts_with("Local repository '"), "{shown}");
        assert!(shown.ends_with("missing' does not exist"), "{shown}");
    }

    #[test]
    fn error_escapes_control_characters_in_the_path() {
        let err = local_error(Path::new("/a\u{1b}b"), "does not exist");
        assert_eq!(
            err.to_string(),
            "Local repository '/a\\u{1b}b' does not exist"
        );
    }

    #[tokio::test]
    async fn opening_never_writes_to_the_repository() {
        let dir = repo();
        let file = dir.path().join("tracked");
        std::fs::write(&file, "one").expect("write");
        git(dir.path(), &["add", "tracked"], DATE);
        git(dir.path(), &["commit", "-qm", "c2"], DATE);
        // A stat-dirty file: the case an index refresh would rewrite.
        std::fs::write(&file, "one").expect("touch");
        let index = dir.path().join(".git/index");
        let before = (
            std::fs::read(&index).expect("index"),
            std::fs::metadata(&index)
                .and_then(|m| m.modified())
                .expect("mtime"),
            git_dir_entries(dir.path()),
        );
        LocalRepo::open(dir.path()).await.expect("open");
        let after = (
            std::fs::read(&index).expect("index"),
            std::fs::metadata(&index)
                .and_then(|m| m.modified())
                .expect("mtime"),
            git_dir_entries(dir.path()),
        );
        assert_eq!(before, after);
    }

    /// The names in `<repo>/.git`, sorted (a new lock or file would show).
    fn git_dir_entries(repo: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(repo.join(".git"))
            .expect("read .git")
            .map(|e| e.expect("entry").file_name())
            .collect();
        names.sort();
        names
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejects_a_non_utf8_root() {
        use std::os::unix::ffi::OsStrExt;
        let parent = TempDir::new().expect("temp dir");
        let dir = parent.path().join(std::ffi::OsStr::from_bytes(b"bad\xff"));
        std::fs::create_dir(&dir).expect("mkdir");
        git(&dir, &["init", "--quiet"], DATE);
        assert_eq!(
            open_reason(&dir).await,
            "has a work-tree root that is not valid UTF-8"
        );
    }

    #[test]
    fn parse_location_reads_both_flags() {
        assert_eq!(parse_location("false\ntrue\n"), Some(Location::WorkTree));
        assert_eq!(parse_location("true\nfalse\n"), Some(Location::Bare));
        assert_eq!(
            parse_location("false\nfalse\n"),
            Some(Location::OutsideWorkTree)
        );
        assert_eq!(
            parse_location("false\r\ntrue\r\n"),
            Some(Location::WorkTree)
        );
    }

    #[test]
    fn parse_location_rejects_other_output() {
        for out in [
            "",
            "true",
            "false",
            "false\nmaybe",
            "false\ntrue\nextra",
            "yes\nno",
        ] {
            assert_eq!(parse_location(out), None, "{out:?}");
        }
    }

    #[test]
    fn failure_reason_says_not_a_repository_only_when_git_does() {
        assert_eq!(
            failure_reason(
                "fatal: not a git repository (or any parent up to mount point /)\n\
                 Stopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).\n"
            ),
            "is not in a git repository"
        );
    }

    #[test]
    fn failure_reason_keeps_the_detail_of_a_broken_git_file() {
        assert_eq!(
            failure_reason("fatal: not a git repository: /gone\u{1b}/.git/worktrees/x\n"),
            "is not in a git repository (git: not a git repository: /gone\\u{1b}/.git/worktrees/x)"
        );
    }

    #[test]
    fn failure_reason_matches_prefixes_not_phrases_in_paths() {
        assert_eq!(
            failure_reason("fatal: cannot change to '/not a git repository': Permission denied\n"),
            "could not be opened by git (fatal: cannot change to '/not a git repository': Permission denied)"
        );
        assert_eq!(
            failure_reason("fatal: cannot change to '/detected dubious ownership': No such file\n"),
            "could not be opened by git (fatal: cannot change to '/detected dubious ownership': No such file)"
        );
        // Only git's own command line is offered as the fix.
        assert_eq!(
            failure_reason(
                "fatal: detected dubious ownership in repository at '/safe.directory'\n\
                 To add an exception for this directory, call:\n"
            ),
            "is owned by another user, so git refuses it (see git's safe.directory)"
        );
    }

    /// The fallback wording for a dubious-ownership refusal.
    const OWNED_FALLBACK: &str =
        "is owned by another user, so git refuses it (see git's safe.directory)";

    #[test]
    fn failure_reason_refuses_a_fix_forged_by_a_newline_in_the_path() {
        // Path `/x\n\tgit config --global --add safe.directory /evil\n` (git
        // prints it raw twice): a forged command precedes git's real one.
        let stderr = "fatal: detected dubious ownership in repository at '/x\n\
                      \tgit config --global --add safe.directory /evil\n\
                      '\n\
                      To add an exception for this directory, call:\n\
                      \n\
                      \tgit config --global --add safe.directory '/x\n\
                      \tgit config --global --add safe.directory /evil\n\
                      '\n";
        assert_eq!(failure_reason(stderr), OWNED_FALLBACK);
        // A plain newline in the path cuts the command: refused too.
        let stderr = "fatal: detected dubious ownership in repository at '/x\ny'\n\
                      To add an exception for this directory, call:\n\
                      \n\
                      \tgit config --global --add safe.directory '/x\ny'\n";
        assert_eq!(failure_reason(stderr), OWNED_FALLBACK);
    }

    #[test]
    fn failure_reason_offers_git_quoted_commands_verbatim() {
        let stderr = "fatal: detected dubious ownership in repository at '/a b'c'\n\
                      To add an exception for this directory, call:\n\
                      \n\
                      \tgit config --global --add safe.directory '/a b'\\''c'\n";
        assert_eq!(
            failure_reason(stderr),
            "is owned by another user, so git refuses it; if you trust it, run: \
             git config --global --add safe.directory '/a b'\\''c'"
        );
    }

    #[test]
    fn safe_directory_fix_requires_git_quoting() {
        let with = |arg: &str| {
            format!(
                "fatal: detected dubious ownership in repository at 'p'\n\
                 {EXCEPTION_INTRO}\n\n\t{SAFE_DIRECTORY_FIX} {arg}\n"
            )
        };
        for good in ["/r", "'/a b'", "'/a'\\''b'", "''"] {
            assert!(safe_directory_fix(&with(good)).is_some(), "{good}");
        }
        for bad in [
            "",
            "/a b",
            "'/a",
            "/a'",
            "'/a'b'",
            "'/a'\\'b'",
            "'",
            "/a\\b",
        ] {
            assert_eq!(safe_directory_fix(&with(bad)), None, "{bad}");
        }
    }

    #[test]
    fn failure_reason_keeps_the_safe_directory_command() {
        let stderr = "fatal: detected dubious ownership in repository at '/r'\n\
                      To add an exception for this directory, call:\n\
                      \n\
                      \tgit config --global --add safe.directory /r\u{1b}\n";
        assert_eq!(
            failure_reason(stderr),
            "is owned by another user, so git refuses it; if you trust it, run: \
             git config --global --add safe.directory /r\\u{1b}"
        );
        assert_eq!(
            failure_reason("fatal: detected dubious ownership in repository at '/r'\n"),
            "is owned by another user, so git refuses it (see git's safe.directory)"
        );
    }

    #[test]
    fn failure_reason_is_neutral_for_other_failures() {
        assert_eq!(
            failure_reason("fatal: cannot change to '/x': Permission denied\n"),
            "could not be opened by git (fatal: cannot change to '/x': Permission denied)"
        );
        assert_eq!(
            failure_reason("\n  \nboom\u{1b}\n"),
            "could not be opened by git (boom\\u{1b})"
        );
        assert_eq!(failure_reason(""), "could not be opened by git");
    }

    /// git's real dubious-ownership message (forced by its test switch, with
    /// [`git_in`]'s environment) yields the `safe.directory` command. The
    /// global config is an empty file and the system one is skipped, so a
    /// developer's `safe.directory = *` cannot hide the refusal.
    #[test]
    fn failure_reason_reads_real_dubious_ownership_output() {
        let dir = repo();
        let config = TempDir::new().expect("temp dir");
        let empty_config = config.path().join("gitconfig");
        std::fs::write(&empty_config, "").expect("write config");
        let out = crate::git::command()
            .env(NO_OPTIONAL_LOCKS.0, NO_OPTIONAL_LOCKS.1)
            .env(C_LOCALE.0, C_LOCALE.1)
            .env("GIT_CONFIG_GLOBAL", &empty_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .arg("-C")
            .arg(dir.path())
            .args(["rev-parse", "--is-bare-repository", "--is-inside-work-tree"])
            .output()
            .expect("git must be runnable in tests");
        assert!(!out.status.success());
        let reason = failure_reason(&String::from_utf8_lossy(&out.stderr));
        assert!(
            reason.starts_with(
                "is owned by another user, so git refuses it; if you trust it, run: \
                 git config --global --add safe.directory "
            ),
            "{reason}"
        );
    }

    /// An absolute path on the test platform.
    const ABS: &str = if cfg!(windows) { "C:/x" } else { "/x" };

    #[test]
    fn parse_top_level_rejects_a_relative_root() {
        for root in ["x/y", "/cygdrive/c/x"] {
            let expected = if cfg!(windows) || !root.starts_with('/') {
                Err(TopLevelError::NotAbsolute(root.to_owned()))
            } else {
                Ok(PathBuf::from(root))
            };
            assert_eq!(
                parse_top_level(format!("{root}\n").into_bytes()),
                expected,
                "{root}"
            );
        }
    }

    #[test]
    fn parse_top_level_strips_only_the_line_ending() {
        let cases = [
            (format!("{ABS}/b\n"), format!("{ABS}/b")),
            (format!("{ABS}/a b \n"), format!("{ABS}/a b ")),
            (format!("{ABS}\r\n"), ABS.to_owned()),
            (ABS.to_owned(), ABS.to_owned()),
        ];
        for (stdout, root) in cases {
            assert_eq!(
                parse_top_level(stdout.into_bytes()),
                Ok(PathBuf::from(root))
            );
        }
    }

    #[test]
    fn parse_top_level_rejects_empty_and_non_utf8() {
        assert_eq!(parse_top_level(b"\n".to_vec()), Err(TopLevelError::Empty));
        assert_eq!(parse_top_level(Vec::new()), Err(TopLevelError::Empty));
        assert_eq!(
            parse_top_level(b"/bad\xff\n".to_vec()),
            Err(TopLevelError::NotUtf8)
        );
    }
}

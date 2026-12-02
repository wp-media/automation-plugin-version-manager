//! A developer's local git repository, opened read-only for `--repo` builds.
//!
//! apvm never writes to it (no index refresh, no lock files): every `git`
//! here is read-only plumbing run with `GIT_OPTIONAL_LOCKS=0`, through the
//! isolated [`super::tokio_command`]. The build itself runs in a temporary
//! clone made from [`LocalRepo::root`].

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Environment that stops read-only git commands from taking optional locks
/// (e.g. the index refresh `git status` would write).
const NO_OPTIONAL_LOCKS: (&str, &str) = ("GIT_OPTIONAL_LOCKS", "0");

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
    /// * [`Error::LocalRepo`] - `path` is empty, missing, not a directory,
    ///   not in a git repository, in a bare repository, outside the work
    ///   tree (e.g. inside `.git`), or its root is not valid UTF-8.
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

/// Runs read-only `git -C <dir> <args>` with optional locks disabled.
///
/// # Returns
/// The process output, whatever its exit status.
///
/// # Errors
/// [`Error::Git`] when `git` cannot be started.
async fn git_in(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    crate::process::output(
        super::tokio_command()
            .env(NO_OPTIONAL_LOCKS.0, NO_OPTIONAL_LOCKS.1)
            .arg("-C")
            .arg(dir)
            .args(args),
    )
    .await
    .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))
}

/// Classifies `dir` with `rev-parse --is-bare-repository --is-inside-work-tree`
/// (unlike `--show-toplevel`, it exits 0 in a bare repository).
///
/// # Errors
/// [`Error::LocalRepo`] when git exits non-zero (not a repository; git's
/// first stderr line is kept, e.g. a `safe.directory` refusal), or
/// [`Error::Git`] for output it does not recognize.
async fn location(dir: &Path) -> Result<Location> {
    let out = git_in(
        dir,
        &["rev-parse", "--is-bare-repository", "--is-inside-work-tree"],
    )
    .await?;
    if !out.status.success() {
        let reason = not_a_repo_reason(&String::from_utf8_lossy(&out.stderr));
        return Err(local_error(dir, reason));
    }
    parse_location(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        Error::Git(format!(
            "unexpected git rev-parse output: {:?}",
            String::from_utf8_lossy(&out.stdout)
        ))
    })
}

/// The reason for a failed `rev-parse`: git's first stderr line (e.g. a
/// `safe.directory` refusal) in parentheses, control characters escaped.
fn not_a_repo_reason(stderr: &str) -> String {
    let detail = stderr.lines().next().unwrap_or("").trim();
    if detail.is_empty() {
        return "is not in a git repository".into();
    }
    format!(
        "is not in a git repository ({})",
        apvm_sites::printable(detail)
    )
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
/// [`Error::LocalRepo`] when the root is not valid UTF-8; [`Error::Git`]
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
    })
}

/// Why `--show-toplevel` output is unusable.
#[derive(Debug, PartialEq, Eq)]
enum TopLevelError {
    /// The root path is not valid UTF-8.
    NotUtf8,
    /// git printed no path.
    Empty,
}

/// Parses `--show-toplevel` output: one path and a newline. Only the line
/// ending is removed, so a root ending in spaces stays intact.
fn parse_top_level(stdout: Vec<u8>) -> std::result::Result<PathBuf, TopLevelError> {
    let text = String::from_utf8(stdout).map_err(|_| TopLevelError::NotUtf8)?;
    let path = text.strip_suffix('\n').unwrap_or(&text);
    let path = path.strip_suffix('\r').unwrap_or(path);
    if path.is_empty() {
        return Err(TopLevelError::Empty);
    }
    Ok(PathBuf::from(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testutil::git;
    use tempfile::TempDir;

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
        let reason = open_reason(dir.path()).await;
        assert!(
            reason.starts_with("is not in a git repository ("),
            "{reason}"
        );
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
    fn not_a_repo_reason_keeps_the_first_stderr_line() {
        assert_eq!(
            not_a_repo_reason("fatal: not a git repository\nStopping at x\n"),
            "is not in a git repository (fatal: not a git repository)"
        );
        assert_eq!(not_a_repo_reason(""), "is not in a git repository");
        assert_eq!(
            not_a_repo_reason("a\u{1b}b"),
            "is not in a git repository (a\\u{1b}b)"
        );
    }

    #[test]
    fn parse_top_level_strips_only_the_line_ending() {
        assert_eq!(
            parse_top_level(b"/a/b\n".to_vec()),
            Ok(PathBuf::from("/a/b"))
        );
        assert_eq!(
            parse_top_level(b"/a b \n".to_vec()),
            Ok(PathBuf::from("/a b "))
        );
        assert_eq!(
            parse_top_level(b"C:/x\r\n".to_vec()),
            Ok(PathBuf::from("C:/x"))
        );
        assert_eq!(parse_top_level(b"/a".to_vec()), Ok(PathBuf::from("/a")));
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

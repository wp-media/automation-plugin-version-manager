//! `--repo <DIR> [--uncommitted]` of `apvm build` and `apvm wp install`:
//! build from a local clone (plan §4). The core does the work
//! ([`apvm_core::LocalSource`]); this module resolves `--repo` to its
//! work-tree root before the build (before any site, for `wp install`), so
//! the root (a parent repository found from a subdirectory too) is shown
//! and is what the core builds, and words the display.

use std::path::Path;

use apvm_core::git::LocalRepo;
use apvm_core::{BuildLimits, LocalOrigin, LocalSource, Result};
use apvm_sites::printable;

use super::OriginArgs;

/// The repository `origin`'s `--repo` names ([`open`]), `None` without
/// `--repo`.
///
/// # Arguments
///
/// * `origin` - `--repo`, `--uncommitted`
/// * `limits` - The build's time limits, for opening it too
///
/// # Errors
///
/// [`open`]'s.
pub async fn open_origin(origin: &OriginArgs, limits: BuildLimits) -> Result<Option<LocalOrigin>> {
    match &origin.repo {
        Some(dir) => Ok(Some(open(dir, origin.uncommitted, limits).await?)),
        None => Ok(None),
    }
}

/// The repository `--repo` names: its absolute work-tree root (a relative
/// `dir` resolves against the current directory), and `--uncommitted`.
/// Read-only: nothing in the repository is changed.
///
/// # Arguments
///
/// * `dir` - `--repo`: a directory inside the repository
/// * `uncommitted` - Whether `--uncommitted` was passed
/// * `limits` - The build's time limits: opening is a step of its own
///   clock, before the build's starts
///
/// # Errors
///
/// [`apvm_core::Error::LocalRepo`] when `dir` is not a directory inside a
/// git work tree (or is unusable: bare, non-UTF-8, …);
/// [`apvm_core::Error::Git`] when `git` can't be run;
/// [`apvm_core::Error::BuildTimedOut`] at one of `limits`.
pub async fn open(dir: &Path, uncommitted: bool, limits: BuildLimits) -> Result<LocalOrigin> {
    let repo = LocalRepo::open_within(dir, limits).await?;
    Ok(LocalOrigin {
        repo_dir: repo.root().to_path_buf(),
        uncommitted,
    })
}

/// The core's source for a build of `origin` (its root, already resolved).
///
/// # Arguments
///
/// * `origin` - The repository ([`open`])
pub fn source(origin: &LocalOrigin) -> LocalSource {
    LocalSource::new(origin.repo_dir.clone()).uncommitted(origin.uncommitted)
}

/// What follows a local build's reference in the `Reference:` and `Build
/// complete:` lines: ` (local: /path)` or ` (local: /path, + uncommitted
/// changes)`, the path escaped ([`printable`]).
///
/// # Arguments
///
/// * `origin` - The repository built from
pub fn suffix(origin: &LocalOrigin) -> String {
    format!(" ({})", description(&origin.repo_dir, origin.uncommitted))
}

/// `local: /path` or `local: /path, + uncommitted changes`, the path
/// escaped ([`printable`]; non-UTF-8 lossy).
///
/// # Arguments
///
/// * `repo_dir` - The repository's root
/// * `uncommitted` - Whether uncommitted changes are built too
pub fn description(repo_dir: &Path, uncommitted: bool) -> String {
    let path = printable(&repo_dir.to_string_lossy());
    if uncommitted {
        format!("local: {path}, + uncommitted changes")
    } else {
        format!("local: {path}")
    }
}

/// The `Source:` line of a local build's summary: it is never cached.
pub const SOURCE_SUMMARY: &str = "not cached (local build)";

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// An origin at `path`.
    fn origin(path: &str, uncommitted: bool) -> LocalOrigin {
        LocalOrigin {
            repo_dir: PathBuf::from(path),
            uncommitted,
        }
    }

    #[test]
    fn suffix_names_the_root_and_uncommitted_changes() {
        assert_eq!(suffix(&origin("/src/wpr", false)), " (local: /src/wpr)");
        assert_eq!(
            suffix(&origin("/src/wpr", true)),
            " (local: /src/wpr, + uncommitted changes)"
        );
    }

    #[test]
    fn suffix_escapes_the_path() {
        assert_eq!(
            suffix(&origin("/src/a\n\u{1b}[2J\u{202e}", false)),
            " (local: /src/a\\u{a}\\u{1b}[2J\\u{202e})"
        );
    }

    #[test]
    fn description_names_the_root_and_uncommitted_changes() {
        assert_eq!(description(Path::new("/src/wpr"), false), "local: /src/wpr");
        assert_eq!(
            description(Path::new("/src/a\u{1b}[2J"), true),
            "local: /src/a\\u{1b}[2J, + uncommitted changes"
        );
    }

    #[tokio::test]
    async fn without_repo_nothing_is_opened() {
        let origin = OriginArgs {
            uncommitted: true,
            ..OriginArgs::default()
        };
        assert_eq!(
            open_origin(&origin, BuildLimits::default())
                .await
                .expect("no repository"),
            None
        );
    }

    #[test]
    fn source_carries_the_root_and_the_uncommitted_flag() {
        let source = source(&origin("/src/wpr", true));
        assert_eq!(source, LocalSource::new("/src/wpr").uncommitted(true));
    }

    #[tokio::test]
    async fn open_resolves_a_relative_subdirectory_to_the_root() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let status = apvm_core::git::command()
            .args(["init", "-q"])
            .arg(dir.path())
            .status()
            .expect("git runs");
        assert!(status.success());
        let sub = dir.path().join("a").join("b");
        std::fs::create_dir_all(&sub).expect("subdirectory");
        // Relative to the current directory: `..` segments from the CWD.
        let cwd = std::env::current_dir().expect("cwd");
        let relative = pathdiff(&sub, &cwd);
        let opened = open(&relative, true, BuildLimits::default())
            .await
            .expect("a repository");
        let root = dir.path().canonicalize().expect("root");
        assert_eq!(opened.repo_dir.canonicalize().expect("opened root"), root);
        assert!(opened.repo_dir.is_absolute());
        assert!(opened.uncommitted);
    }

    /// `target` relative to `base` (both absolute): `..` up to their common
    /// ancestor, then down.
    fn pathdiff(target: &Path, base: &Path) -> PathBuf {
        let target: Vec<_> = target.components().collect();
        let base: Vec<_> = base.components().collect();
        let common = target.iter().zip(&base).take_while(|(a, b)| a == b).count();
        let mut relative = PathBuf::new();
        for _ in common..base.len() {
            relative.push("..");
        }
        for component in &target[common..] {
            relative.push(component);
        }
        relative
    }

    /// Whether git sees `dir` inside a work tree (a temp dir under a
    /// repository would make "outside any repository" tests meaningless).
    fn inside_a_work_tree(dir: &Path) -> bool {
        apvm_core::git::command()
            .args(["rev-parse", "--is-inside-work-tree"])
            .current_dir(dir)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    #[tokio::test]
    async fn open_refuses_a_directory_outside_any_repository() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        if inside_a_work_tree(dir.path()) {
            eprintln!(
                "skipped: the temp dir {} is inside a git work tree",
                dir.path().display()
            );
            return;
        }
        let Err(error) = open(dir.path(), false, BuildLimits::default()).await else {
            panic!("a plain directory is not a repository");
        };
        assert!(
            matches!(error, apvm_core::Error::LocalRepo { .. }),
            "{error:?}"
        );
    }
}

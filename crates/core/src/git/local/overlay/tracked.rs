//! The tracked half of the overlay: staged + unstaged changes against
//! `HEAD`, checked with a raw pass and then written as a binary patch to a
//! temporary file (streamed, never held in memory).
//!
//! 1. `git diff-index --raw -z` lists the changed paths with their modes,
//!    without reading any content. Submodules (mode `160000` on either
//!    side) are excluded from the patch with a warning; an uncommitted
//!    symlink (new mode `120000`) whose target is absolute, leaves the
//!    work tree or enters `.git` refuses the snapshot (`git apply` would
//!    recreate it, and zipping without `-y` packages its target's content).
//! 2. `git diff-index -p --binary …` writes the patch to the file.
//! 3. `git diff-index --numstat -z` counts the changed paths (a stat-only
//!    change, which the raw pass lists, has no entry here or in the patch).

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use tokio::io::AsyncReadExt;

use super::{
    C_LOCALE, NO_OPTIONAL_LOCKS, OverlayWarning, entry_path, git_failure, git_stdout,
    nul_separated, safe_relative, shown,
};
use crate::git::local::local_error;
use crate::{Error, Result};

/// `git diff-index` arguments (before the pathspecs) for a patch that
/// `git apply` accepts whatever the user's config: binary-safe, full blob
/// ids, no external or textconv drivers, no color, no rename detection,
/// whole-tree paths, `a/`/`b/` prefixes (the output of
/// `diff.noprefix`/`diff.mnemonicPrefix` would not apply).
pub(super) const DIFF_INDEX_ARGS: &[&str] = &[
    "diff-index",
    "-p",
    "--binary",
    "--full-index",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-renames",
    "--no-relative",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "HEAD",
    "--",
];

/// `git diff-index` arguments listing changed paths and modes, NUL-separated,
/// without reading content.
const RAW_ARGS: &[&str] = &[
    "diff-index",
    "--raw",
    "-z",
    "--no-renames",
    "--no-relative",
    "HEAD",
    "--",
];

/// `git diff-index` arguments (before the pathspecs) printing one
/// `added\tdeleted\tpath` record per changed path, NUL-terminated.
const NUMSTAT_ARGS: &[&str] = &[
    "diff-index",
    "--numstat",
    "-z",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--no-relative",
    "HEAD",
    "--",
];

/// git's mode for a symbolic link.
const SYMLINK_MODE: &str = "120000";

/// git's mode for a submodule (gitlink).
const SUBMODULE_MODE: &str = "160000";

/// The largest file read as a symlink's target where the work tree stores
/// links as plain files (`core.symlinks=false`); a larger one is refused.
const MAX_LINK_FILE: u64 = 4096;

/// Stops git from fetching missing objects of a partial clone (it would
/// write them into the user's object store).
const NO_LAZY_FETCH: (&str, &str) = ("GIT_NO_LAZY_FETCH", "1");

/// Default diff options git reads from the environment; an inherited `-u0`
/// makes a patch `git apply` refuses.
const DIFF_OPTS_VAR: &str = "GIT_DIFF_OPTS";

/// One record of `git diff-index --raw -z --no-renames`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawEntry {
    /// Mode in `HEAD` (`000000` when added).
    pub old_mode: String,
    /// Mode in the work tree (`000000` when deleted).
    pub new_mode: String,
    /// Path relative to the work-tree root.
    pub path: PathBuf,
}

/// The captured tracked changes.
#[derive(Debug)]
pub(super) struct Tracked {
    /// The patch file (empty for no changes).
    pub patch: PatchFile,
    /// Distinct tracked paths the patch changes.
    pub modified: usize,
    /// Submodules left out of the patch.
    pub warnings: Vec<OverlayWarning>,
}

/// A patch in a private temporary directory, removed when dropped.
#[derive(Debug)]
pub(super) struct PatchFile {
    /// Keeps the directory (mode 0700 on Unix) alive.
    _dir: tempfile::TempDir,
    /// The patch file inside it.
    pub path: PathBuf,
    /// Its size.
    pub bytes: u64,
}

/// Captures the tracked changes of the work tree at `root` (see the module
/// docs for the three passes).
///
/// # Errors
/// [`Error::LocalRepo`] for an uncommitted symlink pointing outside the
/// work tree; [`Error::Git`] when git fails or prints what isn't expected;
/// [`Error::Io`] when the patch file cannot be written.
pub(super) async fn capture(root: &Path) -> Result<Tracked> {
    let raw = git_stdout(root, RAW_ARGS).await?;
    let entries = parse_raw(&raw)
        .ok_or_else(|| Error::Git("unexpected git diff-index --raw output".into()))?;
    refuse_escaping_links(root, &entries).await?;
    let submodules = submodule_paths(&entries);
    let excludes = submodules
        .iter()
        .map(|p| exclude_pathspec(p))
        .collect::<Vec<_>>();
    let patch = write_patch(root, &excludes).await?;
    let modified = count_changed_paths(root, &excludes).await?;
    Ok(Tracked {
        patch,
        modified,
        warnings: submodules
            .into_iter()
            .map(OverlayWarning::Submodule)
            .collect(),
    })
}

/// Parses `git diff-index --raw -z --no-renames` output: records of
/// `:<old mode> <new mode> <old id> <new id> <status>` then the path, each
/// NUL-terminated.
///
/// # Returns
/// The entries, or `None` for output of any other shape (or a path that is
/// not usable on this platform, see [`entry_path`]).
pub(super) fn parse_raw(output: &[u8]) -> Option<Vec<RawEntry>> {
    let mut fields = nul_separated(output);
    let mut entries = Vec::new();
    while let Some(meta) = fields.next() {
        let meta = std::str::from_utf8(meta.strip_prefix(b":")?).ok()?;
        let [old_mode, new_mode, _, _, _] = meta.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        entries.push(RawEntry {
            old_mode: old_mode.to_owned(),
            new_mode: new_mode.to_owned(),
            path: entry_path(fields.next()?)?,
        });
    }
    Some(entries)
}

/// The paths of submodules changed on either side.
fn submodule_paths(entries: &[RawEntry]) -> Vec<PathBuf> {
    entries
        .iter()
        .filter(|e| e.old_mode == SUBMODULE_MODE || e.new_mode == SUBMODULE_MODE)
        .map(|e| e.path.clone())
        .collect()
}

/// A pathspec excluding exactly `path` (no glob or magic in the path).
fn exclude_pathspec(path: &Path) -> OsString {
    let mut spec = OsString::from(":(exclude,literal)");
    spec.push(path.as_os_str());
    spec
}

/// Fails when an uncommitted symlink (not a submodule) points outside the
/// work tree, naming every such link.
///
/// # Errors
/// [`Error::LocalRepo`] naming the links; [`Error::Git`] for an unsafe
/// path; [`Error::Io`] when a link cannot be read.
async fn refuse_escaping_links(root: &Path, entries: &[RawEntry]) -> Result<()> {
    let mut escaping = Vec::new();
    for entry in entries {
        if entry.new_mode != SYMLINK_MODE || entry.old_mode == SUBMODULE_MODE {
            continue;
        }
        let Some(path) = safe_relative(&entry.path) else {
            return Err(Error::Git(format!(
                "git diff-index listed an unsafe path: {}",
                shown(&entry.path)
            )));
        };
        let inside = link_target(root, path)
            .await?
            .is_some_and(|target| link_target_inside(path, &target));
        if !inside {
            escaping.push(path.to_path_buf());
        }
    }
    if escaping.is_empty() {
        return Ok(());
    }
    Err(escaping_links_error(root, &escaping))
}

/// [`Error::LocalRepo`] for uncommitted symlinks pointing outside the work
/// tree.
fn escaping_links_error(root: &Path, links: &[PathBuf]) -> Error {
    let names = links
        .iter()
        .map(|l| shown(l))
        .collect::<Vec<_>>()
        .join(", ");
    local_error(
        root,
        format!(
            "has uncommitted symlinks pointing outside it or into .git: {names} \
             (the build would package their targets' content); commit, remove or \
             replace them"
        ),
    )
}

/// The target of the symlink at `root/relative`. Where links are checked
/// out as plain files (`core.symlinks=false`), git stores the target as
/// the file's content, so that is read instead.
///
/// # Returns
/// The target, or `None` when the plain file is too large or its content
/// is not a usable path (treated as escaping: fail closed).
///
/// # Errors
/// [`Error::Io`] when the entry cannot be read.
async fn link_target(root: &Path, relative: &Path) -> Result<Option<PathBuf>> {
    let path = root.join(relative);
    let meta = tokio::fs::symlink_metadata(&path).await?;
    if meta.file_type().is_symlink() {
        return Ok(Some(tokio::fs::read_link(&path).await?));
    }
    if !meta.file_type().is_file() || meta.len() > MAX_LINK_FILE {
        return Ok(None);
    }
    Ok(entry_path(&tokio::fs::read(&path).await?))
}

/// Whether the symlink `link` (relative to the work-tree root) with target
/// `target` stays inside the work tree after lexical normalization (`..`
/// resolved against the link's directory), and out of any `.git`
/// directory. Absolute and rooted targets are outside. Lexical only: links
/// the target path goes through are not followed (committed ones are
/// already part of the repository; uncommitted ones are checked
/// themselves).
pub(super) fn link_target_inside(link: &Path, target: &Path) -> bool {
    let mut resolved: Vec<&std::ffi::OsStr> = Vec::new();
    let parent = link.parent().unwrap_or(Path::new(""));
    for component in parent.components().chain(target.components()) {
        match component {
            Component::Normal(name) if name.eq_ignore_ascii_case(".git") => return false,
            Component::Normal(name) => resolved.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if resolved.pop().is_none() {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// A `git -C <dir>` command for reading content of the user's repository:
/// the environment of [`super::git_in`] plus no lazy fetch (a partial
/// clone's missing blobs are never fetched into it) and no inherited
/// [`DIFF_OPTS_VAR`].
pub(super) fn content_git(dir: &Path) -> tokio::process::Command {
    let mut cmd = crate::git::tokio_command();
    cmd.env(NO_OPTIONAL_LOCKS.0, NO_OPTIONAL_LOCKS.1)
        .env(C_LOCALE.0, C_LOCALE.1)
        .env(NO_LAZY_FETCH.0, NO_LAZY_FETCH.1)
        .env_remove(DIFF_OPTS_VAR)
        .arg("-C")
        .arg(dir);
    cmd
}

/// Streams the patch of the work tree at `root` (minus `excludes`) into a
/// new private temporary file.
///
/// # Errors
/// [`Error::Git`] when git cannot run or fails; [`Error::Io`] when the file
/// cannot be created.
async fn write_patch(root: &Path, excludes: &[OsString]) -> Result<PatchFile> {
    let dir = tempfile::Builder::new().prefix("apvm-overlay-").tempdir()?;
    let path = dir.path().join("uncommitted.patch");
    let file = tokio::fs::File::create(&path).await?.into_std().await;
    let mut cmd = content_git(root);
    cmd.args(DIFF_INDEX_ARGS).args(excludes);
    run_to_file(cmd, file).await?;
    let bytes = tokio::fs::metadata(&path).await?.len();
    Ok(PatchFile {
        _dir: dir,
        path,
        bytes,
    })
}

/// Runs `cmd` with its stdout written to `file` and stdin closed.
///
/// # Errors
/// [`Error::Git`] when it cannot run or exits non-zero (with its stderr).
async fn run_to_file(mut cmd: tokio::process::Command, file: std::fs::File) -> Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::piped());
    let started = |e: std::io::Error| Error::Git(format!("Failed to execute git: {e}"));
    // Pipes before the guard: dropped after it (see `apvm_process::spawn`).
    let (mut pipes, mut running) = crate::process::spawn(&mut cmd).map_err(started)?;
    let mut stderr = Vec::new();
    let read_stderr = async {
        match pipes.stderr.as_mut() {
            Some(pipe) => pipe.read_to_end(&mut stderr).await.map(|_| ()),
            None => Ok(()),
        }
    };
    let (status, ()) = tokio::try_join!(running.wait(), read_stderr).map_err(started)?;
    if !status.success() {
        return Err(git_failure(&["diff-index"], &stderr));
    }
    Ok(())
}

/// The number of distinct tracked paths with content or mode changes
/// (minus `excludes`): a typechange is one path, a rename two.
///
/// # Errors
/// [`Error::Git`] when git fails.
async fn count_changed_paths(root: &Path, excludes: &[OsString]) -> Result<usize> {
    let mut cmd = content_git(root);
    cmd.args(NUMSTAT_ARGS).args(excludes);
    let out = crate::process::output(&mut cmd)
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))?;
    if !out.status.success() {
        return Err(git_failure(&["diff-index"], &out.stderr));
    }
    Ok(distinct_numstat_paths(&out.stdout))
}

/// Counts the distinct paths of `--numstat -z --no-renames` records
/// (`added\tdeleted\tpath`).
pub(super) fn distinct_numstat_paths(output: &[u8]) -> usize {
    nul_separated(output)
        .filter_map(|record| record.splitn(3, |b| *b == b'\t').nth(2))
        .collect::<HashSet<_>>()
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_raw_reads_modes_and_paths() {
        let out = b":100644 120000 aaaa 0000 T\0m\0:000000 160000 0000 bbbb A\0sub/sm\0\
                    :100644 100644 cccc 0000 M\0sp ace\0";
        let entry = |old: &str, new: &str, path: &str| RawEntry {
            old_mode: old.into(),
            new_mode: new.into(),
            path: PathBuf::from(path),
        };
        assert_eq!(
            parse_raw(out),
            Some(vec![
                entry("100644", "120000", "m"),
                entry("000000", "160000", "sub/sm"),
                entry("100644", "100644", "sp ace"),
            ])
        );
        assert_eq!(parse_raw(b""), Some(Vec::new()));
    }

    #[test]
    fn parse_raw_rejects_other_shapes() {
        for out in [
            &b"100644 100644 a b M\0m\0"[..],
            b":100644 100644 a b\0m\0",
            b":100644 100644 a b M\0",
            b":100644 100644 a b R100 extra\0m\0",
        ] {
            assert_eq!(parse_raw(out), None, "{:?}", String::from_utf8_lossy(out));
        }
    }

    #[test]
    fn submodules_are_found_on_either_side() {
        let entries = parse_raw(
            b":160000 160000 a b M\0sm\0:160000 000000 a 0 D\0gone\0\
              :000000 160000 0 b A\0new\0:100644 100644 a b M\0f\0",
        )
        .expect("parse");
        assert_eq!(
            submodule_paths(&entries),
            [
                PathBuf::from("sm"),
                PathBuf::from("gone"),
                PathBuf::from("new")
            ]
        );
    }

    #[test]
    fn exclude_pathspec_is_literal() {
        assert_eq!(
            exclude_pathspec(Path::new("a/*[x]")),
            OsString::from(":(exclude,literal)a/*[x]")
        );
    }

    #[test]
    fn link_targets_inside_the_tree_are_accepted() {
        for (link, target) in [
            ("l", "m"),
            ("l", "./m"),
            ("a/l", "../m"),
            ("a/b/l", "../../m"),
            ("a/l", "b/../c"),
            ("l", "."),
            ("l", "a/.github/x"),
        ] {
            assert!(
                link_target_inside(Path::new(link), Path::new(target)),
                "{link} -> {target}"
            );
        }
    }

    #[test]
    fn link_targets_outside_the_tree_or_into_git_are_refused() {
        for (link, target) in [
            ("l", "/etc/passwd"),
            ("l", ".."),
            ("l", "../x"),
            ("a/l", "../../x"),
            ("a/l", "b/../../../x"),
            ("l", ".git/config"),
            ("a/l", "../.GIT/hooks"),
            ("l", "sub/.git"),
        ] {
            assert!(
                !link_target_inside(Path::new(link), Path::new(target)),
                "{link} -> {target}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_rooted_link_targets_are_refused() {
        for target in [r"C:\x", r"\x", r"\\server\share", r"C:x"] {
            assert!(
                !link_target_inside(Path::new("l"), Path::new(target)),
                "{target}"
            );
        }
    }

    #[test]
    fn numstat_paths_are_counted_once() {
        let out = b"1\t1\tm\0-\t-\tb.bin\x000\t0\ts.sh\x001\t1\tm\0";
        assert_eq!(distinct_numstat_paths(out), 3);
        assert_eq!(distinct_numstat_paths(b""), 0);
        assert_eq!(distinct_numstat_paths(b"1\t1\ttab\tname\0"), 1);
    }

    #[test]
    fn escaping_links_error_names_every_link_escaped() {
        let err = escaping_links_error(
            Path::new("/r"),
            &[PathBuf::from("a"), PathBuf::from("b\u{1b}")],
        );
        assert_eq!(
            err.to_string(),
            "Local repository '/r' has uncommitted symlinks pointing outside it or into \
             .git: 'a', 'b\\u{1b}' (the build would package their targets' content); \
             commit, remove or replace them"
        );
    }
}

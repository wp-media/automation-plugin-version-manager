//! The final symlink check of [`super::Overlay::apply`], run on the clone
//! after the patch is applied and the untracked files are copied, so a
//! link may point at an untracked file. It does not depend on how the patch
//! was written or parsed: the clone itself is walked.
//!
//! Every symlink in the clone (outside `.git`, links not followed) is
//! checked with [`super::tracked::link_resolves_inside`], except committed
//! links left unchanged: a `120000` entry of `HEAD` (`git ls-tree`) that
//! `git diff-files` (work tree against the clone's untouched index, i.e.
//! `HEAD`) does not list. Those are part of the repository, as in any
//! build. `diff-files` does not refresh the index, so a link `git apply`
//! rewrote with the same target is listed too and merely checked.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::{entry_path, git_at, git_failure, local_error, nul_separated, shown, tracked};
use crate::{Error, Result};

/// `git ls-tree` arguments listing every entry of `HEAD` with its mode,
/// NUL-terminated, whole tree.
const LS_TREE_ARGS: &[&str] = &["ls-tree", "-r", "-z", "--full-tree", "HEAD"];

/// `git diff-files` arguments listing the work-tree paths that differ from
/// the index, NUL-terminated.
const DIFF_FILES_ARGS: &[&str] = &["diff-files", "-z", "--name-only", "--no-relative"];

/// git's mode for a symbolic link, as `ls-tree` prints it.
const SYMLINK_MODE: &[u8] = b"120000";

/// Fails when a symlink in the clone at `clone_root`, other than an
/// unchanged committed one, doesn't resolve safely (see the module docs).
///
/// # Arguments
/// * `clone_root` - The clone's work-tree root.
/// * `source_root` - The source repository, named in the error.
///
/// # Errors
/// [`Error::LocalRepo`] naming the unsafe links; [`Error::Git`] when git
/// fails or prints what isn't expected; [`Error::Io`] when the clone
/// cannot be read.
pub(super) async fn check(clone_root: &Path, source_root: &Path) -> Result<()> {
    let committed = committed_links(&git_out(clone_root, LS_TREE_ARGS).await?)
        .ok_or_else(|| Error::Git("unexpected git ls-tree output".into()))?;
    let changed = path_list(&git_out(clone_root, DIFF_FILES_ARGS).await?)
        .ok_or_else(|| Error::Git("unexpected git diff-files output".into()))?;
    let canonical = tokio::fs::canonicalize(clone_root).await?;
    let mut unsafe_links = Vec::new();
    for link in symlinks_in(clone_root).await? {
        if committed.contains(&link) && !changed.contains(&link) {
            continue;
        }
        if !tracked::link_resolves_inside(clone_root, &canonical, &link).await? {
            unsafe_links.push(link);
        }
    }
    if unsafe_links.is_empty() {
        return Ok(());
    }
    unsafe_links.sort();
    let names: Vec<String> = unsafe_links.iter().map(|l| shown(l)).collect();
    Err(local_error(
        source_root,
        format!(
            "changed during the build: symlinks {} now point outside it, into .git, at \
             their own directory or nowhere; run the build again",
            names.join(", ")
        ),
    ))
}

/// Runs `git <args>` in the clone ([`git_at`]).
///
/// # Returns
/// Its stdout.
///
/// # Errors
/// [`Error::Git`] when git cannot run or exits non-zero.
async fn git_out(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = crate::process::output(git_at(dir).args(args))
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))?;
    if !out.status.success() {
        return Err(git_failure(args, &out.stderr));
    }
    Ok(out.stdout)
}

/// The symlink paths of `git ls-tree -r -z` output
/// (`<mode> <type> <id>\t<path>` records).
///
/// # Returns
/// The paths, or `None` for a record of another shape.
pub(super) fn committed_links(output: &[u8]) -> Option<HashSet<PathBuf>> {
    let mut links = HashSet::new();
    for record in nul_separated(output) {
        let tab = record.iter().position(|b| *b == b'\t')?;
        let (meta, path) = (&record[..tab], &record[tab + 1..]);
        let mode = meta.split(|b| *b == b' ').next()?;
        if mode == SYMLINK_MODE {
            links.insert(entry_path(path)?);
        }
    }
    Some(links)
}

/// The paths of NUL-separated git output.
///
/// # Returns
/// The paths, or `None` for one not usable on this platform.
pub(super) fn path_list(output: &[u8]) -> Option<HashSet<PathBuf>> {
    nul_separated(output).map(entry_path).collect()
}

/// The symlinks under `root`, relative to it, outside any `.git`
/// directory; links are listed, never followed.
///
/// # Errors
/// [`Error::Io`] when a directory cannot be read.
async fn symlinks_in(root: &Path) -> Result<Vec<PathBuf>> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || walk_symlinks(&root))
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
}

/// Blocking body of [`symlinks_in`].
fn walk_symlinks(root: &Path) -> Result<Vec<PathBuf>> {
    let mut links = Vec::new();
    let entries = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !(e.file_type().is_dir() && e.file_name().eq_ignore_ascii_case(".git")));
    for entry in entries {
        let entry = entry.map_err(|e| Error::Io(std::io::Error::other(e)))?;
        if entry.file_type().is_symlink() {
            let relative = entry
                .path()
                .strip_prefix(root)
                .map_err(std::io::Error::other)?;
            links.push(relative.to_path_buf());
        }
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_links_keeps_only_symlink_entries() {
        let out = b"100644 blob aa\tm\x00120000 blob bb\tl\x00\
                    120000 blob cc\tdir/sp ace\x00160000 commit dd\tsm\x00";
        assert_eq!(
            committed_links(out),
            Some(
                [PathBuf::from("l"), PathBuf::from("dir/sp ace")]
                    .into_iter()
                    .collect()
            )
        );
        assert_eq!(committed_links(b""), Some(HashSet::new()));
        assert_eq!(committed_links(b"120000 blob bb l\x00"), None);
    }

    #[test]
    fn path_list_reads_nul_separated_paths() {
        assert_eq!(
            path_list(b"a\x00b c\x00"),
            Some(
                [PathBuf::from("a"), PathBuf::from("b c")]
                    .into_iter()
                    .collect()
            )
        );
        assert_eq!(path_list(b""), Some(HashSet::new()));
    }

    #[cfg(unix)]
    #[test]
    fn walk_lists_links_without_following_them_or_entering_git() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git/x")).expect("mkdir");
        std::fs::create_dir_all(root.join("a/b")).expect("mkdir");
        std::os::unix::fs::symlink("/", root.join(".git/x/l")).expect("symlink");
        std::os::unix::fs::symlink("/", root.join("a/b/l")).expect("symlink");
        std::os::unix::fs::symlink("a", root.join("loop")).expect("symlink");
        let mut links = walk_symlinks(root).expect("walk");
        links.sort();
        assert_eq!(links, [PathBuf::from("a/b/l"), PathBuf::from("loop")]);
    }
}

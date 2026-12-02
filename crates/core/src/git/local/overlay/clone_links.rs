//! The final symlink check of [`super::Overlay::apply`], run on the clone
//! after the patch is applied and the untracked files are copied (so a
//! link may point at an untracked file). It depends neither on how the
//! patch was written or parsed nor on index data: the clone itself is
//! walked (outside `.git`, links not followed) and **every** symlink, committed
//! or not, must resolve safely ([`super::tracked::link_resolves_inside`]).
//!
//! Committed links are not exempt: uncommitted changes around them (a link
//! or directory replaced, an untracked directory filling a dangling path)
//! can make an unchanged link escape, and no cheap rule tells those cases
//! apart. So a `--uncommitted` build refuses a repository whose committed
//! links resolve outside it, even unchanged (rare; fail closed), naming
//! them.

use std::path::{Path, PathBuf};

use super::{local_error, shown, tracked};
use crate::{Error, Result};

/// Fails when a symlink in the clone at `clone_root` doesn't resolve safely
/// (see the module docs).
///
/// # Arguments
/// * `clone_root` - The clone's work-tree root.
/// * `source_root` - The source repository, named in the error.
///
/// # Errors
/// [`Error::LocalRepo`] naming the unsafe links; [`Error::Io`] when the
/// clone cannot be read.
pub(super) async fn check(clone_root: &Path, source_root: &Path) -> Result<()> {
    let links = symlinks_in(clone_root).await?;
    if links.is_empty() {
        return Ok(());
    }
    let canonical = tokio::fs::canonicalize(clone_root).await?;
    let mut unsafe_links = Vec::new();
    for link in links {
        if !tracked::link_resolves_inside(clone_root, &canonical, &link).await? {
            unsafe_links.push(link);
        }
    }
    if unsafe_links.is_empty() {
        return Ok(());
    }
    unsafe_links.sort();
    Err(unsafe_links_error(source_root, &unsafe_links))
}

/// [`Error::LocalRepo`] naming the unsafe `links` of `source_root`'s build.
fn unsafe_links_error(source_root: &Path, links: &[PathBuf]) -> Error {
    let names: Vec<String> = links.iter().map(|l| shown(l)).collect();
    local_error(
        source_root,
        format!(
            "has symlinks that resolve outside it, into .git, at their own directory or \
             nowhere: {}; --uncommitted builds refuse such links, committed ones \
             included: remove or replace them",
            names.join(", ")
        ),
    )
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

/// Whether `entry` is a directory named `.git` (any case).
fn is_git_dir(entry: &walkdir::DirEntry) -> bool {
    entry.file_type().is_dir() && entry.file_name().eq_ignore_ascii_case(".git")
}

/// Blocking body of [`symlinks_in`].
fn walk_symlinks(root: &Path) -> Result<Vec<PathBuf>> {
    let mut links = Vec::new();
    let entries = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        // The root itself is never filtered (a clone may live at `x/.git`)
        // nor checked (a symlinked root would be listed as `""`).
        .filter_entry(|e| e.depth() == 0 || !is_git_dir(e));
    for entry in entries {
        let entry = entry.map_err(|e| Error::Io(std::io::Error::other(e)))?;
        if entry.depth() > 0 && entry.file_type().is_symlink() {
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
    fn the_error_names_every_link_escaped() {
        let err = unsafe_links_error(
            Path::new("/r"),
            &[PathBuf::from("a"), PathBuf::from("b\u{1b}")],
        );
        assert_eq!(
            err.to_string(),
            "Local repository '/r' has symlinks that resolve outside it, into .git, at their \
             own directory or nowhere: 'a', 'b\\u{1b}'; --uncommitted builds refuse such \
             links, committed ones included: remove or replace them"
        );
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

    #[cfg(unix)]
    #[test]
    fn walk_of_a_root_named_git_still_lists_its_links() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let root = dir.path().join(".git");
        std::fs::create_dir_all(root.join(".git")).expect("mkdir");
        std::os::unix::fs::symlink("/", root.join("l")).expect("symlink");
        std::os::unix::fs::symlink("/", root.join(".git/hidden")).expect("symlink");
        assert_eq!(walk_symlinks(&root).expect("walk"), [PathBuf::from("l")]);
    }

    #[cfg(unix)]
    #[test]
    fn walk_of_a_symlinked_root_does_not_list_the_root() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let real = dir.path().join("real");
        std::fs::create_dir(&real).expect("mkdir");
        std::os::unix::fs::symlink(&real, dir.path().join("root")).expect("symlink");
        assert_eq!(
            walk_symlinks(&dir.path().join("root")).expect("walk"),
            Vec::<PathBuf>::new()
        );
    }
}

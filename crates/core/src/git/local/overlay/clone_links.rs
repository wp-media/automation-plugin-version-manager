//! The final symlink check of [`super::Overlay::apply`], run on the clone
//! after the patch is applied and the untracked files are copied, so a
//! link may point at an untracked file. It does not depend on how the patch
//! was written or parsed, nor on index stat data (`core.ignoreStat` or
//! assume-unchanged bits can hide changes from `git diff-files`): the clone
//! itself is walked (outside `.git`, links not followed).
//!
//! A link is *committed-unchanged* when `HEAD` has it as a `120000` entry
//! (`git ls-tree`) whose blob (`git cat-file --batch`) equals the link's
//! target in the clone. The rule:
//! - every link committed-unchanged: none is checked, as in any build;
//! - otherwise **every** link is checked with
//!   [`super::tracked::link_resolves_inside`], committed ones included: a
//!   new or changed link can redirect an unchanged one (a directory turned
//!   into `sub/d -> ../other` sends a committed `sub/l -> d/../../x` out of
//!   the tree).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{entry_path, git_at, git_failure, local_error, nul_separated, shown, tracked};
use crate::{Error, Result};

/// `git ls-tree` arguments listing every entry of `HEAD` with its mode,
/// NUL-terminated, whole tree.
const LS_TREE_ARGS: &[&str] = &["ls-tree", "-r", "-z", "--full-tree", "HEAD"];

/// `git cat-file` arguments printing each object id read from stdin as
/// `<id> <type> <size>\n<content>\n`.
const CAT_FILE_ARGS: &[&str] = &["cat-file", "--batch"];

/// git's mode for a symbolic link, as `ls-tree` prints it.
const SYMLINK_MODE: &str = "120000";

/// Fails when a symlink in the clone at `clone_root` doesn't resolve safely,
/// per the module docs' rule.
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
    let links = symlinks_in(clone_root).await?;
    if links.is_empty() {
        return Ok(());
    }
    let committed = committed_links(&git_out(clone_root, LS_TREE_ARGS).await?)
        .ok_or_else(|| Error::Git("unexpected git ls-tree output".into()))?;
    let unchanged = committed_unchanged(clone_root, &committed, &links).await?;
    if links.iter().all(|link| unchanged.contains(link)) {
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

/// The `links` (clone-relative) whose target equals their committed blob.
///
/// # Errors
/// [`Error::Git`] when `git cat-file` fails or prints what isn't expected;
/// [`Error::Io`] when a link cannot be read.
async fn committed_unchanged(
    clone_root: &Path,
    committed: &HashMap<PathBuf, String>,
    links: &[PathBuf],
) -> Result<HashSet<PathBuf>> {
    let candidates: Vec<(&PathBuf, &String)> = links
        .iter()
        .filter_map(|link| committed.get(link).map(|id| (link, id)))
        .collect();
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let ids: Vec<&str> = candidates.iter().map(|(_, id)| id.as_str()).collect();
    let blobs = cat_blobs(clone_root, &ids).await?;
    let mut unchanged = HashSet::new();
    for ((link, _), blob) in candidates.into_iter().zip(blobs) {
        let target = tokio::fs::read_link(clone_root.join(link)).await?;
        if link_bytes(&target) == blob {
            unchanged.insert(link.clone());
        }
    }
    Ok(unchanged)
}

/// A link target as git stores it in a blob: the raw bytes on Unix, UTF-8
/// with `/` separators elsewhere.
fn link_bytes(target: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        target.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        target.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

/// The contents of the blobs `ids`, in order, from one
/// `git cat-file --batch` in `dir` (ids written to its stdin while its
/// output is read, so neither pipe can fill up and stall it).
///
/// # Errors
/// [`Error::Git`] when git cannot run, fails, or prints what isn't
/// expected.
async fn cat_blobs(dir: &Path, ids: &[&str]) -> Result<Vec<Vec<u8>>> {
    let mut cmd = git_at(dir);
    cmd.args(CAT_FILE_ARGS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let failed = |e: std::io::Error| Error::Git(format!("Failed to execute git: {e}"));
    // Pipes before the guard: dropped after it (see `apvm_process::spawn`).
    let (mut pipes, mut running) = crate::process::spawn(&mut cmd).map_err(failed)?;
    let input = batch_input(ids);
    let stdin = pipes.stdin.take();
    let write = async move {
        if let Some(mut stdin) = stdin {
            stdin.write_all(&input).await?;
        }
        Ok::<(), std::io::Error>(())
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let read_out = read_all(pipes.stdout.as_mut(), &mut out);
    let read_err = read_all(pipes.stderr.as_mut(), &mut err);
    let (status, (), (), ()) =
        tokio::try_join!(running.wait(), write, read_out, read_err).map_err(failed)?;
    if !status.success() {
        return Err(git_failure(CAT_FILE_ARGS, &err));
    }
    parse_batch(&out, ids.len())
        .ok_or_else(|| Error::Git("unexpected git cat-file --batch output".into()))
}

/// `ids` one per line, for `git cat-file --batch`.
fn batch_input(ids: &[&str]) -> Vec<u8> {
    let mut input = Vec::new();
    for id in ids {
        input.extend_from_slice(id.as_bytes());
        input.push(b'\n');
    }
    input
}

/// Reads `pipe` (if any) to its end into `buf`.
///
/// # Errors
/// When reading fails.
async fn read_all<R: tokio::io::AsyncRead + Unpin>(
    pipe: Option<&mut R>,
    buf: &mut Vec<u8>,
) -> std::io::Result<()> {
    if let Some(pipe) = pipe {
        pipe.read_to_end(buf).await?;
    }
    Ok(())
}

/// Parses `count` records of `git cat-file --batch` output:
/// `<id> blob <size>\n<size bytes>\n`.
///
/// # Returns
/// The contents, or `None` for a missing object, another type, or any
/// other shape.
pub(super) fn parse_batch(output: &[u8], count: usize) -> Option<Vec<Vec<u8>>> {
    let mut rest = output;
    let mut blobs = Vec::with_capacity(count);
    for _ in 0..count {
        let end = rest.iter().position(|b| *b == b'\n')?;
        let header = std::str::from_utf8(&rest[..end]).ok()?;
        let [_, "blob", size] = header.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        let size: usize = size.parse().ok()?;
        let body = rest.get(end + 1..end + 1 + size)?;
        if rest.get(end + 1 + size) != Some(&b'\n') {
            return None;
        }
        blobs.push(body.to_vec());
        rest = &rest[end + 2 + size..];
    }
    rest.is_empty().then_some(blobs)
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

/// The symlinks of `git ls-tree -r -z` output
/// (`<mode> <type> <id>\t<path>` records), with their blob ids.
///
/// # Returns
/// Path → blob id, or `None` for a record of another shape.
pub(super) fn committed_links(output: &[u8]) -> Option<HashMap<PathBuf, String>> {
    let mut links = HashMap::new();
    for record in nul_separated(output) {
        let tab = record.iter().position(|b| *b == b'\t')?;
        let (meta, path) = (&record[..tab], &record[tab + 1..]);
        let meta = std::str::from_utf8(meta).ok()?;
        let [mode, _, id] = meta.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        if mode == SYMLINK_MODE {
            links.insert(entry_path(path)?, id.to_owned());
        }
    }
    Some(links)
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
    fn committed_links_keeps_only_symlink_entries_with_their_ids() {
        let out = b"100644 blob aa\tm\x00120000 blob bb\tl\x00\
                    120000 blob cc\tdir/sp ace\x00160000 commit dd\tsm\x00";
        let expected: HashMap<PathBuf, String> = [
            (PathBuf::from("l"), "bb".to_owned()),
            (PathBuf::from("dir/sp ace"), "cc".to_owned()),
        ]
        .into_iter()
        .collect();
        assert_eq!(committed_links(out), Some(expected));
        assert_eq!(committed_links(b""), Some(HashMap::new()));
        assert_eq!(committed_links(b"120000 blob bb l\x00"), None);
        assert_eq!(committed_links(b"120000 bb\tl\x00"), None);
    }

    #[test]
    fn parse_batch_reads_blobs_in_order() {
        let out = b"aa blob 1\nm\nbb blob 0\n\ncc blob 4\na\nb\n\n";
        assert_eq!(
            parse_batch(out, 3),
            Some(vec![b"m".to_vec(), Vec::new(), b"a\nb\n".to_vec()])
        );
        assert_eq!(parse_batch(b"", 0), Some(Vec::new()));
    }

    #[test]
    fn parse_batch_rejects_missing_objects_and_other_shapes() {
        for (out, count) in [
            (&b"aa missing\n"[..], 1),
            (b"aa tree 1\nm\n", 1),
            (b"aa blob 2\nm\n", 1),
            (b"aa blob 1\nmX", 1),
            (b"aa blob 1\nm\n", 2),
            (b"aa blob 1\nm\nextra", 1),
            (b"aa blob x\nm\n", 1),
        ] {
            assert_eq!(
                parse_batch(out, count),
                None,
                "{}",
                String::from_utf8_lossy(out)
            );
        }
    }

    #[test]
    fn batch_input_is_one_id_per_line() {
        assert_eq!(batch_input(&["aa", "bb"]), b"aa\nbb\n");
        assert_eq!(batch_input(&[]), b"");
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

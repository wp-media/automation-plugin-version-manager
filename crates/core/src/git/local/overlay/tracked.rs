//! The tracked half of the overlay: staged + unstaged changes against the
//! base commit (the full SHA the build checks out, `HEAD`'s when checked;
//! never the name `HEAD`, which may move meanwhile), checked with a raw
//! pass and then written as a binary patch to a temporary file (streamed,
//! never held in memory).
//!
//! 1. `git diff-index --raw -z` lists the changed paths with their modes,
//!    without reading any content. Submodules (mode `160000` on either
//!    side) are excluded from the patch with a warning, and so are regular
//!    files whose name says that they hold a license key. An uncommitted
//!    symlink (new mode `120000`) refuses the snapshot unless it resolves,
//!    physically in the work tree (every link on the way followed), to an
//!    existing path inside it, outside `.git` and not the link's own
//!    directory or an ancestor (zipping would recurse): `git apply` recreates it
//!    and zipping without `-y` packages its target's content. Checking each
//!    link lexically is not enough: `d -> .` then `x -> d/../secret`.
//! 2. `git diff-index -p --binary …` streams the patch to a file in a
//!    private temporary directory (0700, file 0600 on Unix).
//! 3. The patch is scanned back ([`super::patch_scan`]): its distinct paths
//!    are the `modified` count (a stat-only change, which the raw pass
//!    lists, has no section), and every symlink it creates must be one
//!    step 1 checked (a link made between the passes refuses the snapshot,
//!    and so does a licensed zip written between them).
//!    [`super::Overlay::apply`] scans the patch again and re-checks, in the
//!    clone, every touched path that is a link there, which also catches a
//!    link retargeted between the passes.
//!
//! Not refused: links that only point at each other in a loop
//! (`a/l -> ../b`, `b/m -> ../a`) resolve inside the tree: a link-following zip may run very long or
//! exhaust resources on them, but never reads content from outside it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use tokio::io::AsyncReadExt;

use super::{
    OverlayWarning, entry_path, git_failure, git_stdout, may_hold_license, nul_separated,
    patch_scan, safe_relative, shown, source_git,
};
use crate::git::local::local_error;
use crate::{Error, Result};

/// `git diff-index` options for a patch that `git apply` accepts whatever
/// the user's config: binary-safe, full blob ids, no external or textconv
/// drivers, no color, no rename detection, whole-tree paths, `a/`/`b/`
/// prefixes (the output of `diff.noprefix`/`diff.mnemonicPrefix` would not
/// apply). [`diff_index_args`] adds the base commit.
const DIFF_INDEX_OPTS: &[&str] = &[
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
];

/// `git diff-index` options listing changed paths and modes, NUL-separated,
/// without reading content. [`raw_args`] adds the base commit.
const RAW_OPTS: &[&str] = &["diff-index", "--raw", "-z", "--no-renames", "--no-relative"];

/// The patch's `git diff-index` arguments ([`DIFF_INDEX_OPTS`]) against
/// `base`, before the pathspecs.
///
/// # Arguments
/// * `base` - The full commit SHA to diff against (checked by the caller:
///   never an option or a moving name)
pub(super) fn diff_index_args(base: &str) -> Vec<&str> {
    with_base(DIFF_INDEX_OPTS, base)
}

/// The raw pass's `git diff-index` arguments ([`RAW_OPTS`]) against `base`.
///
/// # Arguments
/// * `base` - As [`diff_index_args`]
fn raw_args(base: &str) -> Vec<&str> {
    with_base(RAW_OPTS, base)
}

/// `opts`, then `base`, then `--` (no pathspec read as a revision).
fn with_base<'a>(opts: &[&'a str], base: &'a str) -> Vec<&'a str> {
    opts.iter().copied().chain([base, "--"]).collect()
}

/// git's mode for a symbolic link.
const SYMLINK_MODE: &str = "120000";

/// git's mode for "not there": the old side of an added path.
const ABSENT_MODE: &str = "000000";

/// How git's modes for regular files start (`100644`, `100755`).
const REGULAR_MODE_PREFIX: &str = "100";

/// git's mode for a submodule (gitlink).
const SUBMODULE_MODE: &str = "160000";

/// The largest file read as a symlink's target where the work tree stores
/// links as plain files (`core.symlinks=false`); a larger one is refused.
const MAX_LINK_FILE: u64 = 4096;

/// Environment variables removed from content-reading commands: default
/// diff options (an inherited `-u0` makes a patch `git apply` refuses) and
/// global pathspec modes (an inherited `GIT_LITERAL_PATHSPECS=1` turns the
/// `:(exclude,literal)` submodule pathspecs into includes).
pub(super) const DROPPED_ENV_VARS: &[&str] = &[
    "GIT_DIFF_OPTS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// One record of `git diff-index --raw -z --no-renames`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawEntry {
    /// Mode in the base commit (`000000` when added).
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
    /// What was left out of the patch: submodules and licensed zips.
    pub warnings: Vec<OverlayWarning>,
}

/// A patch in a private temporary directory, removed when dropped.
#[derive(Debug)]
pub(super) struct PatchFile {
    /// Keeps the directory alive (0700 on Unix; on Windows, in the user's
    /// own temp directory).
    _dir: tempfile::TempDir,
    /// The patch file inside it (0600 on Unix).
    pub path: PathBuf,
    /// Its size.
    pub bytes: u64,
}

/// Captures the tracked changes of the work tree at `root` against the
/// commit `base` (see the module docs for the three passes).
///
/// # Arguments
/// * `root` - The work-tree root
/// * `base` - The full commit SHA the patch applies to (both passes diff
///   against it, so they agree even if `HEAD` moves meanwhile)
///
/// # Errors
/// [`Error::LocalRepo`] for an uncommitted symlink that doesn't resolve
/// inside the work tree, or one (or a licensed zip) made while reading; [`Error::Git`] when git
/// fails or prints what isn't expected; [`Error::Io`] when the patch file
/// cannot be written or read.
pub(super) async fn capture(root: &Path, base: &str) -> Result<Tracked> {
    let listed = list(root, base).await?;
    capture_listed(root, base, &listed).await
}

/// What step 1 found: the changed paths, and the symlinks it accepted.
#[derive(Debug)]
pub(super) struct Listed {
    /// The changed paths.
    entries: Vec<RawEntry>,
    /// The new or changed symlinks, all of which resolve safely.
    checked_links: HashSet<PathBuf>,
}

/// Step 1 of [`capture`] (same arguments): lists the changed paths and
/// refuses unsafe symlinks.
///
/// # Errors
/// As [`capture`], but for what the patch adds.
pub(super) async fn list(root: &Path, base: &str) -> Result<Listed> {
    let raw = git_stdout(root, &raw_args(base)).await?;
    let entries = parse_raw(&raw)
        .ok_or_else(|| Error::Git("unexpected git diff-index --raw output".into()))?;
    let checked_links = refuse_escaping_links(root, &entries).await?;
    Ok(Listed {
        entries,
        checked_links,
    })
}

/// Steps 2 and 3 of [`capture`]: writes the patch without what must be left
/// out and refuses it when it holds what `listed` could not know of, as the
/// work tree may change in between.
///
/// # Errors
/// As [`capture`].
pub(super) async fn capture_listed(root: &Path, base: &str, listed: &Listed) -> Result<Tracked> {
    let left_out = left_out(&listed.entries);
    let excludes = left_out
        .iter()
        .map(|(path, _)| exclude_pathspec(path))
        .collect::<Vec<_>>();
    let patch = write_patch(root, base, &excludes).await?;
    let scan = patch_scan::scan_file(&patch.path).await?;
    refuse_unchecked_links(root, &scan.symlinks, &listed.checked_links)?;
    refuse_licensed_zips(root, &scan.files)?;
    Ok(Tracked {
        patch,
        modified: scan.paths.len(),
        warnings: left_out.into_iter().map(|(_, warning)| warning).collect(),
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

/// The paths of `entries` the patch must not hold, each with its warning.
fn left_out(entries: &[RawEntry]) -> Vec<(PathBuf, OverlayWarning)> {
    entries
        .iter()
        .filter_map(|entry| Some((entry.path.clone(), left_out_as(entry)?)))
        .collect()
}

/// Why the patch must not hold `entry`: a submodule changed on either side,
/// or a regular file whose name says that it holds a license key. A
/// committed one counts too: its new content may hold a key that the commit
/// doesn't. Deleting such a file, or making it a link, is a change like any
/// other.
///
/// # Returns
/// The warning, or `None` for an entry that belongs in the patch.
fn left_out_as(entry: &RawEntry) -> Option<OverlayWarning> {
    let path = entry.path.clone();
    if entry.old_mode == SUBMODULE_MODE || entry.new_mode == SUBMODULE_MODE {
        return Some(OverlayWarning::Submodule(path));
    }
    if !entry.new_mode.starts_with(REGULAR_MODE_PREFIX) || !may_hold_license(&path) {
        return None;
    }
    Some(if entry.old_mode == ABSENT_MODE {
        OverlayWarning::LicensedZip(path)
    } else {
        OverlayWarning::LicensedZipChange(path)
    })
}

/// A pathspec excluding exactly `path` (no glob or magic in the path).
fn exclude_pathspec(path: &Path) -> OsString {
    let mut spec = OsString::from(":(exclude,literal)");
    spec.push(path.as_os_str());
    spec
}

/// Fails when an uncommitted symlink (not a submodule) doesn't resolve
/// inside the work tree, naming every such link.
///
/// # Returns
/// The checked symlink paths.
///
/// # Errors
/// [`Error::LocalRepo`] naming the links; [`Error::Git`] for an unsafe
/// path; [`Error::Io`] when the root or a link's type cannot be read.
async fn refuse_escaping_links(root: &Path, entries: &[RawEntry]) -> Result<HashSet<PathBuf>> {
    let canonical_root = tokio::fs::canonicalize(root).await?;
    let mut checked = HashSet::new();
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
        if link_resolves_inside(root, &canonical_root, path).await? {
            checked.insert(path.to_path_buf());
        } else {
            escaping.push(path.to_path_buf());
        }
    }
    if escaping.is_empty() {
        return Ok(checked);
    }
    Err(local_error(
        root,
        format!(
            "has uncommitted symlinks pointing outside it, into .git, at their own \
             directory or nowhere: {} \
             (the build would package their targets' content); commit, remove or \
             replace them",
            names(&escaping)
        ),
    ))
}

/// Fails when the patch creates a symlink step 1 did not check (made
/// between the two passes).
///
/// # Errors
/// [`Error::LocalRepo`] naming those links.
fn refuse_unchecked_links(
    root: &Path,
    created: &HashSet<PathBuf>,
    checked: &HashSet<PathBuf>,
) -> Result<()> {
    let unchecked = created.difference(checked).cloned().collect();
    refuse_late(root, unchecked, "became symlinks")
}

/// Fails when the patch leaves a regular file whose name says that it holds
/// a license key. Step 1 left out every one it saw, so this one was written
/// between the two passes; what it listed for the path (a deletion, a link)
/// says nothing about that.
///
/// # Arguments
/// * `files` - The regular files the patch leaves ([`patch_scan::PatchScan`])
///
/// # Errors
/// [`Error::LocalRepo`] naming those files.
fn refuse_licensed_zips(root: &Path, files: &HashSet<PathBuf>) -> Result<()> {
    let licensed = files.iter().filter(|path| may_hold_license(path));
    refuse_late(root, licensed.cloned().collect(), "appeared")
}

/// Fails when `paths`, changed between the two passes, is not empty.
///
/// # Arguments
/// * `happened` - What happened to them, for the message
///
/// # Errors
/// [`Error::LocalRepo`] naming the paths.
fn refuse_late(root: &Path, mut paths: Vec<PathBuf>, happened: &str) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    paths.sort();
    Err(local_error(
        root,
        format!(
            "changed while it was being read: {} {happened}; run the build again",
            names(&paths)
        ),
    ))
}

/// `paths` quoted and comma-separated, for messages.
fn names(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| shown(p))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the symlink at `root/relative` resolves, following every link
/// on the way, to a safe target (see [`safe_link_target`]): an existing
/// path inside `canonical_root`, outside `.git`, and not the link's own
/// directory or one of its ancestors. Where links are checked out as plain
/// files (`core.symlinks=false`), git stores the target as the file's
/// content, which is then resolved from the link's directory. A dangling,
/// unreadable or oversized target is unsafe (fail closed). Used on the
/// source at snapshot time and on the clone after applying.
///
/// # Errors
/// [`Error::Io`] when the entry's type cannot be read.
pub(super) async fn link_resolves_inside(
    root: &Path,
    canonical_root: &Path,
    relative: &Path,
) -> Result<bool> {
    let path = root.join(relative);
    let Ok(link_dir) = tokio::fs::canonicalize(path.parent().unwrap_or(root)).await else {
        return Ok(false);
    };
    let meta = tokio::fs::symlink_metadata(&path).await?;
    let resolved = if meta.file_type().is_symlink() {
        tokio::fs::canonicalize(&path).await
    } else {
        if !meta.file_type().is_file() || meta.len() > MAX_LINK_FILE {
            return Ok(false);
        }
        let Some(target) = entry_path(&tokio::fs::read(&path).await?) else {
            return Ok(false);
        };
        let base = path.parent().unwrap_or(root);
        tokio::fs::canonicalize(base.join(target)).await
    };
    Ok(resolved.is_ok_and(|target| safe_link_target(canonical_root, &link_dir, &target)))
}

/// Whether a link in the canonical directory `link_dir` may point at the
/// canonical path `target`: [`inside_root`], and not `link_dir` or one of
/// its ancestors (the root included), which zipping would recurse into.
pub(super) fn safe_link_target(canonical_root: &Path, link_dir: &Path, target: &Path) -> bool {
    inside_root(canonical_root, target) && !link_dir.starts_with(target)
}

/// Whether the canonical path `target` is `canonical_root` or below it, and
/// not in a `.git` directory (compared case-insensitively).
pub(super) fn inside_root(canonical_root: &Path, target: &Path) -> bool {
    target.strip_prefix(canonical_root).is_ok_and(|rest| {
        rest.components().all(|c| match c {
            Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
            _ => false,
        })
    })
}

/// A `git -C <dir>` command for reading content of the user's repository:
/// [`super::source_git`] (no optional locks, C locale, no lazy fetch)
/// without any of [`DROPPED_ENV_VARS`].
pub(super) fn content_git(dir: &Path) -> tokio::process::Command {
    let mut cmd = source_git(dir);
    for var in DROPPED_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// Streams the patch of the work tree at `root` against `base` (minus
/// `excludes`) into a new private temporary file (see [`PatchFile`]).
///
/// # Errors
/// [`Error::Git`] when git cannot run or fails; [`Error::Io`] when the file
/// cannot be created.
async fn write_patch(root: &Path, base: &str, excludes: &[OsString]) -> Result<PatchFile> {
    let dir = private_tempdir()?;
    let path = dir.path().join("uncommitted.patch");
    let file = create_private(&path)?;
    let mut cmd = content_git(root);
    cmd.args(diff_index_args(base)).args(excludes);
    run_to_file(cmd, file).await?;
    let bytes = tokio::fs::metadata(&path).await?.len();
    Ok(PatchFile {
        _dir: dir,
        path,
        bytes,
    })
}

/// A new temporary directory only its owner can enter (0700 on Unix; on
/// Windows the user's temp directory is already private).
///
/// # Errors
/// When it cannot be created.
fn private_tempdir() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("apvm-overlay-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// Creates the new file `path`, readable and writable by its owner only on
/// Unix (0600). Synchronous, so a stopped build removes the directory only
/// after the file is there, never while it is being made.
///
/// # Errors
/// When it exists or cannot be created.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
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
            left_out(&entries),
            ["sm", "gone", "new"].map(|path| {
                let path = PathBuf::from(path);
                (path.clone(), OverlayWarning::Submodule(path))
            })
        );
    }

    #[test]
    fn licensed_zips_are_left_out_by_what_becomes_of_them() {
        let zip = "out/a-LICENSED-b.zip";
        let decided = |old: &str, new: &str, path: &str| {
            left_out_as(&RawEntry {
                old_mode: old.into(),
                new_mode: new.into(),
                path: PathBuf::from(path),
            })
        };
        let path = PathBuf::from(zip);
        for mode in ["100644", "100755"] {
            let new = Some(OverlayWarning::LicensedZip(path.clone()));
            assert_eq!(decided("000000", mode, zip), new);
            let changed = Some(OverlayWarning::LicensedZipChange(path.clone()));
            for old in ["100644", "120000"] {
                assert_eq!(decided(old, mode, zip), changed, "{old}");
            }
            // One warning, the submodule's.
            let submodule = Some(OverlayWarning::Submodule(path.clone()));
            assert_eq!(decided("160000", mode, zip), submodule);
        }
        for (old, new, path) in [
            ("100644", "000000", zip),
            ("000000", "120000", zip),
            ("100644", "120000", zip),
            ("000000", "100644", "a.zip"),
            ("000000", "100644", "a-licensed-b.zip/f"),
        ] {
            assert_eq!(decided(old, new, path), None, "{old} {new} {path}");
        }
    }

    #[test]
    fn a_patch_that_leaves_a_licensed_zip_is_refused() {
        let root = Path::new("/r");
        let mut files = HashSet::from([PathBuf::from("m")]);
        refuse_licensed_zips(root, &files).expect("no such name");
        files.insert(PathBuf::from("a-licensed-b.zip"));
        let err = refuse_licensed_zips(root, &files).expect_err("a licensed zip");
        assert_eq!(
            err.to_string(),
            "Local repository '/r' changed while it was being read: 'a-licensed-b.zip' \
             appeared; run the build again"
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
    fn inside_root_requires_the_root_prefix_and_no_git_component() {
        let root = Path::new(if cfg!(windows) { r"C:\r" } else { "/r" });
        assert!(inside_root(root, root));
        assert!(inside_root(root, &root.join("a/b")));
        assert!(inside_root(root, &root.join("a/.github")));
        assert!(!inside_root(root, &root.join(".git/config")));
        assert!(!inside_root(root, &root.join("a/.GIT")));
        assert!(!inside_root(
            root,
            Path::new(if cfg!(windows) { r"C:\rx" } else { "/rx" })
        ));
        assert!(!inside_root(
            root,
            Path::new(if cfg!(windows) { r"C:\" } else { "/" })
        ));
    }

    #[test]
    fn safe_link_targets_exclude_the_link_directory_and_its_ancestors() {
        let root = Path::new(if cfg!(windows) { r"C:\r" } else { "/r" });
        let dir = root.join("a/b");
        assert!(safe_link_target(root, &dir, &root.join("a/c")));
        assert!(safe_link_target(root, &dir, &root.join("a/b/c")));
        assert!(safe_link_target(root, &dir, &root.join("m")));
        assert!(!safe_link_target(root, &dir, &dir));
        assert!(!safe_link_target(root, &dir, &root.join("a")));
        assert!(!safe_link_target(root, &dir, root));
        assert!(!safe_link_target(root, &dir, &root.join(".git")));
        assert!(!safe_link_target(root, root, root));
    }

    #[test]
    fn refuse_unchecked_links_names_links_made_between_passes() {
        let set = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<HashSet<_>>();
        let root = Path::new("/r");
        refuse_unchecked_links(root, &set(&["a"]), &set(&["a", "b"])).expect("all checked");
        let err = refuse_unchecked_links(root, &set(&["a", "z", "c\u{1b}"]), &set(&["a"]))
            .expect_err("unchecked");
        assert_eq!(
            err.to_string(),
            "Local repository '/r' changed while it was being read: 'c\\u{1b}', 'z' \
             became symlinks; run the build again"
        );
    }
}

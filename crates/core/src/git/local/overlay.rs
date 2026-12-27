//! The uncommitted overlay of a `--repo --uncommitted` build: the user's
//! staged, unstaged and untracked (not ignored) changes, captured from their
//! repository against the commit being built (`HEAD`'s, checked by the
//! caller) and replayed on a clean temporary clone of that commit.
//!
//! The source repository is only read, with plumbing that never refreshes or
//! writes the index (`GIT_OPTIONAL_LOCKS=0`):
//! - tracked changes ([`tracked`]): `git diff-index -p --binary … <base>`
//!   (the full SHA, never the name `HEAD`, which may move meanwhile),
//!   compared with the working tree and streamed to a temporary file.
//!   Porcelain `git diff`/`git status` would rewrite `.git/index` and honor
//!   display config (`diff.noprefix`, `color.ui`, `diff.external`) that
//!   breaks `git apply`, so every format choice is passed as a flag. A file
//!   whose stat data changed but whose content did not yields no entry.
//!   An uncommitted symlink that doesn't resolve inside the work tree
//!   refuses the snapshot; submodule changes are left out with a warning.
//! - untracked files: `git ls-files -z --others --exclude-standard`.
//!   Symlinks are skipped (zipping packages a link's target content, e.g. a
//!   `auth.json` link to `~/.composer/auth.json`), and so are nested git
//!   repositories, special files and paths with a `.git` component; each
//!   skip is an [`OverlayWarning`]. Hard links are copied as regular files
//!   (the same content `git add` would commit).
//! - zips that hold a license key, going by their name
//!   ([`names::may_hold_license`]): never taken from the work tree, or a key
//!   would end up in a normal build. An untracked or newly added one is left
//!   out, a committed one is built as committed; each with a warning.
//! - tracked files marked assume-unchanged or skip-worktree: git reports no
//!   changes to them, so they are built as committed and listed in one
//!   [`OverlayWarning::HiddenFromGit`].
//! - in the clone, after applying ([`clone_links`]): every symlink,
//!   committed ones included, must resolve safely, whatever the patch
//!   contained, so a repository with a committed link resolving outside it
//!   can't be built with `--uncommitted`. Links that only point at each other in a loop
//!   (`a/l -> ../b`, `b/m -> ../a`) stay inside the tree: a zip that follows links may run very long or
//!   exhaust resources on them, like on committed ones, but they never
//!   pull in content from outside the tree.
//!
//! **Exception to "only read":** git runs a path's configured clean filter
//! (`filter.<driver>.clean` from `.gitattributes`, e.g. git-lfs) on modified
//! work-tree files while diffing them, and has no flag to turn that off. Such
//! a filter is the user's own program and may write under `.git` (git-lfs
//! stores objects in `.git/lfs/objects`); the index is still never written.
//!
//! **Warnings:** core reports non-fatal problems as
//! [`crate::BuildEvent::Warning`] through the build's reporter, which
//! [`LocalRepo::snapshot`] does not have. So the snapshot keeps its skips in
//! [`Overlay::warnings`] and [`OverlayStats::summary`] words the size
//! report; the build pipeline reports both as `BuildEvent::Warning`.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use super::{LocalRepo, git_at, git_in, local_error, source_git};
use crate::license::names;
use crate::{Error, Result};

mod clone_links;
mod patch_scan;
mod tracked;

/// `git ls-files` arguments listing untracked, non-ignored paths, relative
/// to the work-tree root (where it runs), NUL-separated and unquoted. A
/// nested repository is listed once, as `dir/`.
const LS_UNTRACKED_ARGS: &[&str] = &["ls-files", "-z", "--others", "--exclude-standard"];

/// More untracked files than this make [`OverlayStats::summary`] suggest
/// checking `.gitignore`.
pub const LARGE_UNTRACKED_FILES: usize = 5_000;

/// More untracked bytes than this (200 MB) make [`OverlayStats::summary`]
/// suggest checking `.gitignore`.
pub const LARGE_UNTRACKED_BYTES: u64 = 200_000_000;

/// Uncommitted changes captured by [`LocalRepo::snapshot`], ready to be
/// replayed on a clone of the same base commit with [`Overlay::apply`].
///
/// The tracked changes are held as a patch in a private temporary file
/// (removed when the overlay is dropped); untracked files are listed and
/// read from the source repository when applied.
#[derive(Debug)]
pub struct Overlay {
    /// The source work-tree root the untracked paths are relative to.
    root: PathBuf,
    /// Staged + unstaged changes against the base commit, as a binary git
    /// patch.
    patch: tracked::PatchFile,
    /// Distinct tracked paths the patch changes.
    modified: usize,
    /// Untracked regular files, relative to `root` (validated).
    untracked: Vec<PathBuf>,
    /// Paths that were left out, and why.
    warnings: Vec<OverlayWarning>,
}

/// A path [`LocalRepo::snapshot`] leaves out of the overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayWarning {
    /// A changed submodule (tracked): its new commit is not applied.
    Submodule(PathBuf),
    /// An untracked path with a `.git` component (git would refuse to add
    /// it too).
    GitMetadata(PathBuf),
    /// A symbolic link: zipping would package its target's content.
    Symlink(PathBuf),
    /// A directory git lists as one entry: a nested git repository.
    NestedRepository(PathBuf),
    /// Neither a regular file, a directory nor a symlink (FIFO, socket, …).
    SpecialFile(PathBuf),
    /// A file, untracked or newly added to the index, whose name says that
    /// it holds a license key (`*-licensed-*.zip` or apvm's temporary
    /// `.apvm-licensed-*.tmp`, any case).
    LicensedZip(PathBuf),
    /// A committed file with such a name that differs from its commit (or
    /// was only touched): built as committed.
    LicensedZipChange(PathBuf),
    /// A path that is not valid UTF-8 where the platform requires it
    /// (shown lossily).
    InvalidPath(String),
    /// Tracked files marked assume-unchanged or skip-worktree in the
    /// source's index: git reports no changes to them, so the build uses
    /// their committed content (a sparse checkout lists its excluded files
    /// here too).
    HiddenFromGit(Vec<PathBuf>),
}

/// What [`Overlay::apply`] did to the clone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayStats {
    /// Distinct tracked paths the patch changed (a typechange is one path,
    /// a rename two: the old and the new).
    pub modified: usize,
    /// Size of the patch.
    pub patch_bytes: u64,
    /// Untracked files copied.
    pub untracked: usize,
    /// Bytes of the copied untracked files.
    pub untracked_bytes: u64,
}

impl LocalRepo {
    /// Captures the work tree's uncommitted changes against the commit
    /// `base` (the full SHA the build checks out; the caller checks it is
    /// `HEAD`'s, right before): staged and unstaged edits, deletions, mode
    /// changes and binaries (as a patch), and untracked, non-ignored files;
    /// never the content of a file whose name says that it holds a license
    /// key ([`OverlayWarning::LicensedZip`]).
    /// The index is never written; the only possible write is by a clean
    /// filter the user configured (e.g. git-lfs under `.git/lfs`, see the
    /// module docs).
    ///
    /// # Arguments
    /// * `base` - The full commit SHA (40 or 64 hex digits) the overlay
    ///   applies to. Diffing against it, not against the name `HEAD`, keeps
    ///   the patch consistent with the clone if `HEAD` moves meanwhile.
    ///
    /// # Returns
    /// The overlay; empty for a clean tree. Left-out paths (submodules,
    /// untracked symlinks, …) are in [`Overlay::warnings`].
    ///
    /// # Errors
    /// * [`Error::LocalRepo`] - an uncommitted symlink doesn't resolve
    ///   (links followed) to an existing path inside the work tree and
    ///   outside `.git`, or one appeared while reading.
    /// * [`Error::Git`] - `base` is not a full SHA, a git command fails
    ///   (e.g. `base` is not in the repository) or lists a path that could
    ///   escape the root.
    /// * [`Error::Io`] - the patch file or a path's type cannot be written
    ///   or read.
    pub async fn snapshot(&self, base: &str) -> Result<Overlay> {
        if !crate::git::is_full_sha(base) {
            return Err(Error::Git(format!(
                "an uncommitted snapshot needs a full commit SHA as its base, not '{}'",
                apvm_sites::printable(base)
            )));
        }
        let tracked = tracked::capture(&self.root, base).await?;
        let (untracked, untracked_warnings) = untracked_files(&self.root).await?;
        let mut warnings = tracked.warnings;
        warnings.extend(untracked_warnings);
        let hidden = hidden_paths(&self.root).await?;
        if !hidden.is_empty() {
            warnings.push(OverlayWarning::HiddenFromGit(hidden));
        }
        Ok(Overlay {
            root: self.root.clone(),
            patch: tracked.patch,
            modified: tracked.modified,
            untracked,
            warnings,
        })
    }
}

/// `git ls-files` arguments tagging each tracked path (`-v`: lowercase for
/// assume-unchanged, `S` for skip-worktree), NUL-terminated.
const LS_TAGGED_ARGS: &[&str] = &["ls-files", "-v", "-z"];

/// The tracked paths of the work tree at `root` that git hides changes of
/// (assume-unchanged or skip-worktree), sorted.
///
/// # Errors
/// [`Error::Git`] when `git ls-files` fails or prints what isn't expected.
async fn hidden_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let listing = git_stdout(root, LS_TAGGED_ARGS).await?;
    let mut hidden = parse_hidden(&listing)
        .ok_or_else(|| Error::Git("unexpected git ls-files -v output".into()))?;
    hidden.sort();
    Ok(hidden)
}

/// The hidden paths of `git ls-files -v -z` output (`<tag> <path>`
/// records): tag `S` (skip-worktree) or a lowercase letter
/// (assume-unchanged).
///
/// # Returns
/// The paths, or `None` for a record of another shape.
fn parse_hidden(output: &[u8]) -> Option<Vec<PathBuf>> {
    let mut hidden = Vec::new();
    for record in nul_separated(output) {
        let [tag, b' ', path @ ..] = record else {
            return None;
        };
        if *tag == b'S' || tag.is_ascii_lowercase() {
            hidden.push(entry_path(path)?);
        }
    }
    Some(hidden)
}

/// The untracked, non-ignored regular files of the work tree at `root`, and
/// the untracked paths left out.
///
/// # Errors
/// As [`classify_untracked`], or [`Error::Git`] when `git ls-files` fails.
async fn untracked_files(root: &Path) -> Result<(Vec<PathBuf>, Vec<OverlayWarning>)> {
    let listing = git_stdout(root, LS_UNTRACKED_ARGS).await?;
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    for raw in nul_separated(&listing) {
        match classify_untracked(root, raw).await? {
            Untracked::File(path) => files.push(path),
            Untracked::Skipped(warning) => warnings.push(warning),
            Untracked::Gone => {}
        }
    }
    Ok((files, warnings))
}

impl Overlay {
    /// Whether there is nothing to apply (a clean tree). Skipped paths
    /// don't count.
    pub fn is_empty(&self) -> bool {
        self.patch.bytes == 0 && self.untracked.is_empty()
    }

    /// The paths left out of the overlay, for the build to report.
    pub fn warnings(&self) -> &[OverlayWarning] {
        &self.warnings
    }

    /// Replays the overlay on `clone_root`, a clean clone checked out at the
    /// snapshot's base commit: applies the patch with `git apply`, copies the
    /// untracked files (with their permissions), creating directories as
    /// needed, then checks that every symlink in the clone, committed ones
    /// included, resolves safely (walking the clone, so
    /// whatever the patch contained, and after the copies, so a link may
    /// point at an untracked file). Stops at
    /// the first failure, leaving the clone partly changed:
    /// callers discard it.
    ///
    /// # Arguments
    /// * `clone_root` - The clone's work-tree root.
    ///
    /// # Returns
    /// What was changed.
    ///
    /// # Errors
    /// * [`Error::Git`] - the patch does not apply (the clone is not at the
    ///   base commit).
    /// * [`Error::LocalRepo`] - a symlink in the clone, committed or not,
    ///   doesn't resolve safely (see
    ///   [`LocalRepo::snapshot`]), or an untracked file is no longer a
    ///   regular file.
    /// * [`Error::Build`] - an untracked file's destination is not inside
    ///   the clone, is inside its `.git`, or is not a file.
    /// * [`Error::Io`] - a file cannot be read, written or created.
    pub async fn apply(&self, clone_root: &Path) -> Result<OverlayStats> {
        if self.patch.bytes > 0 {
            apply_patch(clone_root, &self.patch.path).await?;
        }
        let mut untracked_bytes = 0;
        for path in &self.untracked {
            untracked_bytes += copy_untracked(&self.root, clone_root, path)?;
            // A stopped build stops here, not only after the last file.
            tokio::task::yield_now().await;
        }
        clone_links::check(clone_root, &self.root).await?;
        Ok(OverlayStats {
            modified: self.modified,
            patch_bytes: self.patch.bytes,
            untracked: self.untracked.len(),
            untracked_bytes,
        })
    }
}

impl OverlayStats {
    /// Whether the untracked part is big enough to suggest a missing
    /// `.gitignore` entry (more than [`LARGE_UNTRACKED_FILES`] files or
    /// [`LARGE_UNTRACKED_BYTES`] bytes). The patch doesn't count: tracked
    /// changes are not a `.gitignore` matter.
    pub fn is_large(&self) -> bool {
        self.untracked > LARGE_UNTRACKED_FILES || self.untracked_bytes > LARGE_UNTRACKED_BYTES
    }

    /// The warning a build with this overlay reports, e.g. `Building with
    /// uncommitted changes: 2 modified (0.0 MB patch), 1 untracked file
    /// (0.1 MB); this build is not reproducible and is not cached`, plus
    /// `; check your .gitignore` when [`Self::is_large`].
    pub fn summary(&self) -> String {
        let plural = if self.untracked == 1 { "" } else { "s" };
        let mut text = format!(
            "Building with uncommitted changes: {} modified ({} patch), {} untracked \
             file{plural} ({}); this build is not reproducible and is not cached",
            self.modified,
            megabytes(self.patch_bytes),
            self.untracked,
            megabytes(self.untracked_bytes)
        );
        if self.is_large() {
            text.push_str("; check your .gitignore");
        }
        text
    }
}

/// `bytes` as decimal megabytes with one decimal (`1.5 MB`).
fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

impl fmt::Display for OverlayWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Submodule(path) => write!(
                f,
                "Skipped changed submodule {} (built at its committed state)",
                shown(path)
            ),
            Self::GitMetadata(path) => write!(
                f,
                "Skipped untracked path {} (it is inside a .git directory)",
                shown(path)
            ),
            Self::Symlink(path) => write!(
                f,
                "Skipped untracked symlink {} (the zip would hold its target's content)",
                shown(path)
            ),
            Self::NestedRepository(path) => write!(
                f,
                "Skipped untracked nested git repository {} (its files are not included)",
                shown(path)
            ),
            Self::SpecialFile(path) => {
                write!(f, "Skipped untracked {} (not a regular file)", shown(path))
            }
            Self::LicensedZip(path) => write!(
                f,
                "Skipped {} (its name says that it holds a license key, which must not end \
                 up in a build)",
                shown(path)
            ),
            Self::LicensedZipChange(path) => write!(
                f,
                "Built {} as committed, without any change to it (its name says that it \
                 holds a license key, which must not end up in a build)",
                shown(path)
            ),
            Self::InvalidPath(path) => write!(
                f,
                "Skipped untracked path '{}' (not valid UTF-8)",
                apvm_sites::printable(path)
            ),
            Self::HiddenFromGit(paths) => write_hidden(f, paths),
        }
    }
}

/// How many [`OverlayWarning::HiddenFromGit`] paths are named.
const HIDDEN_SHOWN: usize = 5;

/// Writes the [`OverlayWarning::HiddenFromGit`] message: the count and the
/// first [`HIDDEN_SHOWN`] paths.
fn write_hidden(f: &mut fmt::Formatter<'_>, paths: &[PathBuf]) -> fmt::Result {
    let names: Vec<String> = paths.iter().take(HIDDEN_SHOWN).map(|p| shown(p)).collect();
    let more = paths.len().saturating_sub(HIDDEN_SHOWN);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    write!(
        f,
        "{} tracked file(s) are marked assume-unchanged or skip-worktree, so any \
         changes to them are not included: {}{more}",
        paths.len(),
        names.join(", ")
    )
}

/// `path` in single quotes with control characters escaped, for messages.
fn shown(path: &Path) -> String {
    format!("'{}'", apvm_sites::printable(&path.to_string_lossy()))
}

/// Whether `path`'s last component says that the file holds a license key
/// ([`names::may_hold_license`]).
fn may_hold_license(path: &Path) -> bool {
    path.file_name().is_some_and(names::may_hold_license)
}

/// `path` when it is safe to join under a work-tree root: relative, only
/// plain components (no `..`, `.`, root or drive prefix), not empty, and
/// never into a `.git` directory (compared case-insensitively, as on
/// case-insensitive filesystems). A trailing `/` is allowed.
///
/// # Arguments
/// * `path` - A path from git's output.
///
/// # Returns
/// `path` itself, or `None` when it could escape the root or touch git's
/// metadata.
pub fn safe_relative(path: &Path) -> Option<&Path> {
    let mut components = path.components().peekable();
    components.peek()?;
    let safe = components.all(|c| match c {
        Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
        _ => false,
    });
    safe.then_some(path)
}

/// Whether `path` is non-empty and made of plain components only (no `..`,
/// `.`, root or prefix); unlike [`safe_relative`], `.git` is allowed.
fn is_plain_relative(path: &Path) -> bool {
    path.components().next().is_some()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// How one `ls-files --others` entry is handled.
#[derive(Debug, PartialEq, Eq)]
enum Untracked {
    /// A regular file to copy (its validated relative path).
    File(PathBuf),
    /// Left out, with the warning to report.
    Skipped(OverlayWarning),
    /// Deleted since git listed it: nothing to copy.
    Gone,
}

/// Classifies the `ls-files` entry `raw` by its type on disk (symlinks not
/// followed).
///
/// # Errors
/// [`Error::Git`] for a path that could escape the root (`..`, absolute;
/// git never lists one); [`Error::Io`] when its type cannot be read.
async fn classify_untracked(root: &Path, raw: &[u8]) -> Result<Untracked> {
    let Some(path) = entry_path(raw) else {
        return Ok(Untracked::Skipped(OverlayWarning::InvalidPath(
            String::from_utf8_lossy(raw).into_owned(),
        )));
    };
    if is_plain_relative(&path) && safe_relative(&path).is_none() {
        return Ok(Untracked::Skipped(OverlayWarning::GitMetadata(path)));
    }
    let Some(path) = safe_relative(&path).map(Path::to_path_buf) else {
        return Err(Error::Git(format!(
            "git ls-files listed an unsafe path: {}",
            shown(&path)
        )));
    };
    let meta = match tokio::fs::symlink_metadata(root.join(&path)).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Untracked::Gone),
        Err(e) => return Err(e.into()),
    };
    let kind = meta.file_type();
    Ok(if kind.is_symlink() {
        Untracked::Skipped(OverlayWarning::Symlink(path))
    } else if kind.is_dir() {
        Untracked::Skipped(OverlayWarning::NestedRepository(path))
    } else if !kind.is_file() {
        Untracked::Skipped(OverlayWarning::SpecialFile(path))
    } else if may_hold_license(&path) {
        Untracked::Skipped(OverlayWarning::LicensedZip(path))
    } else {
        Untracked::File(path)
    })
}

/// A git-output path as a `PathBuf`: any bytes on Unix.
#[cfg(unix)]
fn entry_path(raw: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(raw)))
}

/// A git-output path as a `PathBuf`: git writes UTF-8 on other platforms.
///
/// # Returns
/// `None` when `raw` is not valid UTF-8.
#[cfg(not(unix))]
fn entry_path(raw: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(raw).ok().map(PathBuf::from)
}

/// The non-empty entries of NUL-separated git output.
fn nul_separated(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output.split(|b| *b == 0).filter(|entry| !entry.is_empty())
}

/// Runs read-only `git <args>` in `dir` (see [`git_in`]).
///
/// # Returns
/// Its stdout.
///
/// # Errors
/// [`Error::Git`] when git cannot run or exits non-zero (with its stderr).
async fn git_stdout(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = git_in(dir, args).await?;
    if !out.status.success() {
        return Err(git_failure(args, &out.stderr));
    }
    Ok(out.stdout)
}

/// [`Error::Git`] for a failed `git <args>`, quoting its stderr (control
/// characters escaped).
fn git_failure(args: &[&str], stderr: &[u8]) -> Error {
    let command = args.first().copied().unwrap_or("git");
    Error::Git(format!(
        "git {command} failed: {}",
        apvm_sites::printable(String::from_utf8_lossy(stderr).trim())
    ))
}

/// Applies the non-empty patch file `patch` (outside the clone, so it never
/// becomes part of the build tree) to the work tree at `clone_root` with
/// `git apply`; the path is passed as an `OsStr` (not lossily).
///
/// # Errors
/// [`Error::Git`] when git cannot run or the patch does not apply.
async fn apply_patch(clone_root: &Path, patch: &Path) -> Result<()> {
    let out = crate::process::output(
        git_at(clone_root)
            .args(["apply", "--whitespace=nowarn", "--"])
            .arg(patch),
    )
    .await
    .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))?;
    if !out.status.success() {
        return Err(git_failure(&["apply"], &out.stderr));
    }
    Ok(())
}

/// Copies the untracked file `relative` from `source_root` to the same
/// place under `clone_root`.
///
/// Synchronous on purpose, as everything that writes to the clone must be:
/// `tokio::fs` works on a thread that outlives a stopped build, so it could
/// create the clone's directory again after the build removed it.
///
/// # Returns
/// The bytes copied.
///
/// # Errors
/// [`Error::LocalRepo`] when the source is no longer a regular file;
/// [`Error::Build`] when the destination resolves outside the clone or is
/// not a file; [`Error::Io`] on I/O failure.
fn copy_untracked(source_root: &Path, clone_root: &Path, relative: &Path) -> Result<u64> {
    let changed = || {
        local_error(
            source_root,
            format!(
                "changed during the build: {} is no longer a regular file",
                shown(relative)
            ),
        )
    };
    // Opened without following any symlink on the way (see
    // `open_no_follow`) and checked on the handle, so a file or parent
    // directory swapped for a link after the snapshot is never read.
    let Ok(mut source) = open_no_follow(source_root, relative) else {
        return Err(changed());
    };
    let meta = source.metadata()?;
    if !meta.file_type().is_file() {
        return Err(changed());
    }
    let dest = clone_root.join(relative);
    prepare_destination(clone_root, &dest)?;
    let copied = std::io::copy(&mut source, &mut std::fs::File::create(&dest)?)?;
    std::fs::set_permissions(&dest, meta.permissions())?;
    Ok(copied)
}

/// Opens `root/relative` read-only without following any symlink on the
/// way: from a descriptor of `root`, each intermediate component is opened
/// with `O_DIRECTORY | O_NOFOLLOW` and the last with `O_NOFOLLOW` (plus
/// `O_NONBLOCK` and `O_NOCTTY`, so a FIFO or a terminal can't block or
/// become the controlling terminal). A component swapped for a link fails
/// the open. `relative` is validated ([`safe_relative`]): plain components.
///
/// # Errors
/// When a component is a symlink, not a directory, or cannot be opened.
#[cfg(unix)]
fn open_no_follow(root: &Path, relative: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = rustix::fs::open(root, dir_flags, Mode::empty())?;
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(std::io::Error::other("not a plain relative path"));
        };
        if components.peek().is_none() {
            let file_flags = OFlags::RDONLY
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::NOCTTY
                | OFlags::CLOEXEC;
            let file = rustix::fs::openat(&dir, name, file_flags, Mode::empty())?;
            return Ok(std::fs::File::from(file));
        }
        dir = rustix::fs::openat(&dir, name, dir_flags | OFlags::NOFOLLOW, Mode::empty())?;
    }
    Err(std::io::Error::other("empty path"))
}

/// Opens `root/relative` read-only; a final symlink (reparse point) is
/// opened itself, not its target (`FILE_FLAG_OPEN_REPARSE_POINT`), so the
/// caller's file-type check on the handle refuses it. Gap: a parent
/// directory swapped for a link or junction after the snapshot is still
/// followed (std has no per-component no-follow open here).
///
/// # Errors
/// When the file cannot be opened.
#[cfg(windows)]
fn open_no_follow(root: &Path, relative: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// Win32 `FILE_FLAG_OPEN_REPARSE_POINT` (winbase.h).
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root.join(relative))
}

/// Opens `root/relative` read-only. No portable no-follow open here: the
/// caller's check on the handle sees the target's type, not the link's.
///
/// # Errors
/// When the file cannot be opened.
#[cfg(not(any(unix, windows)))]
fn open_no_follow(root: &Path, relative: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(root.join(relative))
}

/// `path` canonicalized as far as it exists: its nearest existing ancestor
/// canonicalized, with the missing components appended.
///
/// # Errors
/// [`Error::Io`] when an ancestor cannot be read or canonicalized.
fn would_be_canonical(path: &Path) -> Result<PathBuf> {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    return Err(e.into());
                };
                missing.push(name);
                existing = parent;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut resolved = std::fs::canonicalize(existing)?;
    resolved.extend(missing.into_iter().rev());
    Ok(resolved)
}

/// Creates `dest`'s parent directories and checks that they resolve inside
/// `clone_root` and outside its `.git` (no symlinked directory leads out)
/// and that `dest` is
/// absent or a regular file (copying onto a symlink would follow it).
/// Synchronous: see [`copy_untracked`].
///
/// # Errors
/// [`Error::Build`] when either check fails; [`Error::Io`] on I/O failure.
fn prepare_destination(clone_root: &Path, dest: &Path) -> Result<()> {
    let parent = dest.parent().unwrap_or(clone_root);
    let root = std::fs::canonicalize(clone_root)?;
    let outside = || {
        Error::Build(format!(
            "cannot copy an untracked file into the build clone: {} leads outside it or \
             into .git",
            shown(parent)
        ))
    };
    // Checked before creating anything, then again once it exists.
    if !tracked::inside_root(&root, &would_be_canonical(parent)?) {
        return Err(outside());
    }
    std::fs::create_dir_all(parent)?;
    if !tracked::inside_root(&root, &std::fs::canonicalize(parent)?) {
        return Err(outside());
    }
    match std::fs::symlink_metadata(dest) {
        Ok(meta) if !meta.file_type().is_file() => Err(Error::Build(format!(
            "cannot copy an untracked file into the build clone: {} is not a file",
            shown(dest)
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests;

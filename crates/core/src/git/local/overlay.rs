//! The uncommitted overlay of a `--repo --uncommitted` build: the user's
//! staged, unstaged and untracked (not ignored) changes, captured from their
//! repository and replayed on a clean temporary clone of its `HEAD`.
//!
//! The source repository is only read, with plumbing that never refreshes or
//! writes the index (`GIT_OPTIONAL_LOCKS=0`, through [`super::git_in`]):
//! - tracked changes: `git diff-index -p --binary … HEAD`, compared with the
//!   working tree. Porcelain `git diff`/`git status` would rewrite
//!   `.git/index` and honor display config (`diff.noprefix`, `color.ui`,
//!   `diff.external`) that breaks `git apply`, so every format choice is
//!   passed as a flag. A file whose stat data changed but whose content did
//!   not yields no patch entry.
//! - untracked files: `git ls-files -z --others --exclude-standard`.
//!   Symlinks are skipped (zipping packages a link's target content, e.g. a
//!   `auth.json` link to `~/.composer/auth.json`), and so are nested git
//!   repositories and special files; each skip is an [`OverlayWarning`].
//!
//! **Warnings:** core reports non-fatal problems as
//! [`crate::BuildEvent::Warning`] through the build's reporter, which
//! [`LocalRepo::snapshot`] does not have. So the snapshot keeps its skips in
//! [`Overlay::warnings`] and [`OverlayStats::summary`] words the size
//! report; the build pipeline reports both as `BuildEvent::Warning`.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use super::{C_LOCALE, LocalRepo, NO_OPTIONAL_LOCKS, git_in, local_error};
use crate::{Error, Result};

/// `git diff-index` arguments for a patch that `git apply` accepts whatever
/// the user's config: binary-safe, full blob ids, no external or textconv
/// drivers, no color, no rename detection, whole-tree paths, `a/`/`b/`
/// prefixes (the output of `diff.noprefix`/`diff.mnemonicPrefix` would not
/// apply).
const DIFF_INDEX_ARGS: &[&str] = &[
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

/// `git ls-files` arguments listing untracked, non-ignored paths, relative
/// to the work-tree root (where it runs), NUL-separated and unquoted. A
/// nested repository is listed once, as `dir/`.
const LS_UNTRACKED_ARGS: &[&str] = &["ls-files", "-z", "--others", "--exclude-standard"];

/// The line that starts each file's section of a git patch.
const PATCH_FILE_HEADER: &[u8] = b"diff --git ";

/// More untracked files than this make [`OverlayStats::summary`] suggest
/// checking `.gitignore`.
pub const LARGE_UNTRACKED_FILES: usize = 5_000;

/// More overlay bytes than this (200 MB) make [`OverlayStats::summary`]
/// suggest checking `.gitignore`.
pub const LARGE_OVERLAY_BYTES: u64 = 200_000_000;

/// Uncommitted changes captured by [`LocalRepo::snapshot`], ready to be
/// replayed on a clone of the same `HEAD` with [`Overlay::apply`].
///
/// The tracked changes are held as a patch; untracked files are listed and
/// read from the source repository when applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    /// The source work-tree root the untracked paths are relative to.
    root: PathBuf,
    /// Staged + unstaged changes against `HEAD`, as a binary git patch.
    patch: Vec<u8>,
    /// Untracked regular files, relative to `root` (validated).
    untracked: Vec<PathBuf>,
    /// Untracked paths that were skipped, and why.
    warnings: Vec<OverlayWarning>,
}

/// An untracked path [`LocalRepo::snapshot`] leaves out of the overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayWarning {
    /// A symbolic link: zipping would package its target's content.
    Symlink(PathBuf),
    /// A directory git lists as one entry: a nested git repository.
    NestedRepository(PathBuf),
    /// Neither a regular file, a directory nor a symlink (FIFO, socket, …).
    SpecialFile(PathBuf),
    /// A path that is not valid UTF-8 where the platform requires it
    /// (shown lossily).
    InvalidPath(String),
}

/// What [`Overlay::apply`] did to the clone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayStats {
    /// Tracked files the patch changed (a rename counts as a delete and an
    /// add).
    pub modified: usize,
    /// Untracked files copied.
    pub untracked: usize,
    /// Patch size plus the bytes of the copied untracked files.
    pub bytes: u64,
}

impl LocalRepo {
    /// Captures the work tree's uncommitted changes against `HEAD`: staged
    /// and unstaged edits, deletions, mode changes and binaries (as a
    /// patch), and untracked, non-ignored files. Nothing in the repository
    /// is written.
    ///
    /// # Returns
    /// The overlay; empty for a clean tree. Skipped untracked paths are in
    /// [`Overlay::warnings`].
    ///
    /// # Errors
    /// [`Error::Git`] when a git command fails (e.g. `HEAD` is unborn) or
    /// lists an unsafe path (see [`safe_relative`]).
    pub async fn snapshot(&self) -> Result<Overlay> {
        let patch = tracked_patch(&self.root).await?;
        let listing = git_stdout(&self.root, LS_UNTRACKED_ARGS).await?;
        let mut untracked = Vec::new();
        let mut warnings = Vec::new();
        for raw in nul_separated(&listing) {
            match classify_untracked(&self.root, raw).await? {
                Untracked::File(path) => untracked.push(path),
                Untracked::Skipped(warning) => warnings.push(warning),
                Untracked::Gone => {}
            }
        }
        Ok(Overlay {
            root: self.root.clone(),
            patch,
            untracked,
            warnings,
        })
    }
}

impl Overlay {
    /// Whether there is nothing to apply (a clean tree). Skipped paths
    /// don't count.
    pub fn is_empty(&self) -> bool {
        self.patch.is_empty() && self.untracked.is_empty()
    }

    /// The untracked paths left out of the overlay, for the build to report.
    pub fn warnings(&self) -> &[OverlayWarning] {
        &self.warnings
    }

    /// Replays the overlay on `clone_root`, a clean clone checked out at the
    /// source's `HEAD`: applies the patch with `git apply`, then copies the
    /// untracked files (with their permissions), creating directories as
    /// needed. Stops at the first failure, leaving the clone partly changed:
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
    ///   source's `HEAD`).
    /// * [`Error::LocalRepo`] - an untracked file is no longer a regular
    ///   file.
    /// * [`Error::Build`] - an untracked file's destination is not inside
    ///   the clone or not a file.
    /// * [`Error::Io`] - a file cannot be read, written or created.
    pub async fn apply(&self, clone_root: &Path) -> Result<OverlayStats> {
        apply_patch(clone_root, &self.patch).await?;
        let mut bytes = self.patch.len() as u64;
        for path in &self.untracked {
            bytes += copy_untracked(&self.root, clone_root, path).await?;
        }
        Ok(OverlayStats {
            modified: count_patched_files(&self.patch),
            untracked: self.untracked.len(),
            bytes,
        })
    }
}

impl OverlayStats {
    /// Whether the overlay is big enough to suggest a missing `.gitignore`
    /// entry (more than [`LARGE_UNTRACKED_FILES`] untracked files or
    /// [`LARGE_OVERLAY_BYTES`] bytes).
    pub fn is_large(&self) -> bool {
        self.untracked > LARGE_UNTRACKED_FILES || self.bytes > LARGE_OVERLAY_BYTES
    }

    /// The warning a build with this overlay reports, e.g. `Building with
    /// uncommitted changes: 2 modified, 1 untracked file (0.1 MB); this
    /// build is not reproducible and is not cached`, plus `; check your
    /// .gitignore` when [`Self::is_large`].
    pub fn summary(&self) -> String {
        let plural = if self.untracked == 1 { "" } else { "s" };
        let mut text = format!(
            "Building with uncommitted changes: {} modified, {} untracked file{plural} \
             ({:.1} MB); this build is not reproducible and is not cached",
            self.modified,
            self.untracked,
            self.bytes as f64 / 1_000_000.0
        );
        if self.is_large() {
            text.push_str("; check your .gitignore");
        }
        text
    }
}

impl fmt::Display for OverlayWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
            Self::InvalidPath(path) => write!(
                f,
                "Skipped untracked path '{}' (not valid UTF-8)",
                apvm_sites::printable(path)
            ),
        }
    }
}

/// `path` in single quotes with control characters escaped, for messages.
fn shown(path: &Path) -> String {
    format!("'{}'", apvm_sites::printable(&path.to_string_lossy()))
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
/// [`Error::Git`] for an unsafe path; [`Error::Io`] when its type cannot be
/// read.
async fn classify_untracked(root: &Path, raw: &[u8]) -> Result<Untracked> {
    let Some(path) = entry_path(raw) else {
        return Ok(Untracked::Skipped(OverlayWarning::InvalidPath(
            String::from_utf8_lossy(raw).into_owned(),
        )));
    };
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
    } else if kind.is_file() {
        Untracked::File(path)
    } else {
        Untracked::Skipped(OverlayWarning::SpecialFile(path))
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

/// The number of files a git patch changes: its `diff --git ` lines. No
/// other patch line can start so: content lines start with ` `, `+`, `-`
/// or `\`, base85 binary lines contain no space, and git quotes paths
/// with newlines.
fn count_patched_files(patch: &[u8]) -> usize {
    patch
        .split(|b| *b == b'\n')
        .filter(|line| line.starts_with(PATCH_FILE_HEADER))
        .count()
}

/// The staged + unstaged changes of the work tree at `root` against `HEAD`.
///
/// # Errors
/// [`Error::Git`] when `git diff-index` fails.
async fn tracked_patch(root: &Path) -> Result<Vec<u8>> {
    git_stdout(root, DIFF_INDEX_ARGS).await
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

/// Applies `patch` to the work tree at `clone_root` with `git apply`
/// (nothing to do for an empty patch, which `git apply` refuses). The patch
/// goes through a temporary file outside the clone, so it never becomes
/// part of the build tree; its path is passed as an `OsStr` (not lossily).
///
/// # Errors
/// [`Error::Git`] when git cannot run or the patch does not apply;
/// [`Error::Io`] when the temporary file cannot be written.
async fn apply_patch(clone_root: &Path, patch: &[u8]) -> Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    let dir = tempfile::Builder::new().prefix("apvm-overlay-").tempdir()?;
    let file = dir.path().join("uncommitted.patch");
    tokio::fs::write(&file, patch).await?;
    let out = crate::process::output(
        crate::git::tokio_command()
            .env(NO_OPTIONAL_LOCKS.0, NO_OPTIONAL_LOCKS.1)
            .env(C_LOCALE.0, C_LOCALE.1)
            .arg("-C")
            .arg(clone_root)
            .args(["apply", "--whitespace=nowarn", "--"])
            .arg(&file),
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
/// # Returns
/// The bytes copied.
///
/// # Errors
/// [`Error::LocalRepo`] when the source is no longer a regular file;
/// [`Error::Build`] when the destination resolves outside the clone or is
/// not a file; [`Error::Io`] on I/O failure.
async fn copy_untracked(source_root: &Path, clone_root: &Path, relative: &Path) -> Result<u64> {
    let source = source_root.join(relative);
    let is_file = tokio::fs::symlink_metadata(&source)
        .await
        .is_ok_and(|meta| meta.file_type().is_file());
    if !is_file {
        return Err(local_error(
            source_root,
            format!(
                "changed during the build: {} is no longer a regular file",
                shown(relative)
            ),
        ));
    }
    let dest = clone_root.join(relative);
    prepare_destination(clone_root, &dest).await?;
    Ok(tokio::fs::copy(&source, &dest).await?)
}

/// Creates `dest`'s parent directories and checks that they resolve inside
/// `clone_root` (no symlinked directory leads out) and that `dest` is
/// absent or a regular file (copying onto a symlink would follow it).
///
/// # Errors
/// [`Error::Build`] when either check fails; [`Error::Io`] on I/O failure.
async fn prepare_destination(clone_root: &Path, dest: &Path) -> Result<()> {
    let parent = dest.parent().unwrap_or(clone_root);
    tokio::fs::create_dir_all(parent).await?;
    let root = tokio::fs::canonicalize(clone_root).await?;
    if !tokio::fs::canonicalize(parent).await?.starts_with(&root) {
        return Err(Error::Build(format!(
            "cannot copy an untracked file into the build clone: {} leads outside it",
            shown(parent)
        )));
    }
    match tokio::fs::symlink_metadata(dest).await {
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

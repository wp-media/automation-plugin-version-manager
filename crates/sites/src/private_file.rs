//! Private files, written safely: the file handling behind the site
//! inventory ([`crate::inventory::io`]), usable for any other small file
//! that is private to the user. It knows nothing of a file's content, and
//! its errors ([`FileError`]) say what was being done in the caller's words
//! ([`Contexts`]).
//!
//! - [`open`]: opens a file for reading, or finds nothing there. Takes no
//!   lock: [`replace`] swaps the file in one rename, so a reader sees the
//!   old or the new content, never a mix.
//! - [`FileLock`]: the exclusive lock writers hold, on `<file>.lock`.
//! - [`replace`]: writes the new content to a private temp file next to the
//!   file (`0600` on Unix from its creation), syncs it to disk, renames it
//!   over the file and syncs the directory. A crash or a failed write
//!   leaves the previous file whole: never a partial one.
//! - [`remove`]: deletes the file and syncs the directory.
//! - [`remove_leftovers`]: deletes the temp files killed writers left, for
//!   a file with secrets.
//! - [`check_path`], [`check_target`]: refuse a path no write can use before
//!   the lock is taken, so the refusal creates nothing.
//!
//! A read-modify-write edit is [`check_target`], [`FileLock::acquire`],
//! [`open`] and read, change, [`replace`] or [`remove`], all but the first
//! under the lock.
//!
//! **Symbolic links are refused**: the file and its lock file must be
//! regular files (or missing), so apvm never reads, locks or replaces a
//! file elsewhere. Only the last component is checked: directories above it
//! may be links (macOS's `/tmp` is one).
//!
//! # Locking
//!
//! The lock is taken with `std::fs::File::try_lock` (`flock` on Unix,
//! `LockFileEx` on Windows): advisory, and only as reliable as the
//! filesystem on network mounts. A busy lock is retried until the caller's
//! limit ([`LOCK_WAIT`]): failing beats hanging forever. The lock file is
//! left in place: removing it while another process waits on it would let
//! two writers in, and Windows cannot remove a locked file.
//!
//! # Example
//!
//! ```
//! use std::io::{Read, Write};
//! use apvm_sites::private_file::{self, Contexts, FileLock, LOCK_WAIT};
//!
//! const NOTES: Contexts = Contexts {
//!     path: "invalid notes path",
//!     dir: "cannot create the notes directory",
//!     read: "cannot read the notes",
//!     write: "cannot write the notes",
//!     open_lock: "cannot open the notes lock file",
//!     lock: "cannot lock the notes with",
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let dir = tempfile::tempdir()?;
//! let path = dir.path().join("notes.txt");
//! assert!(private_file::open(&path, &NOTES)?.is_none()); // nothing there
//!
//! private_file::check_target(&path, &NOTES)?;
//! let lock = FileLock::acquire(&path, LOCK_WAIT, &NOTES)?;
//! private_file::replace(&path, &NOTES, |file| file.write_all(b"hello"))?;
//! drop(lock);
//!
//! let mut text = String::new();
//! if let Some(mut file) = private_file::open(&path, &NOTES)? {
//!     file.read_to_string(&mut text)?;
//! }
//! assert_eq!(text, "hello");
//! # Ok(())
//! # }
//! ```

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{shown, span};

/// How often opening a file is retried when it is replaced or removed
/// while it is opened (a concurrent save renames over it).
const OPEN_ATTEMPTS: usize = 8;

/// How long writers wait for another writer's lock before failing with
/// [`FileError::Busy`]. An edit holds the lock for milliseconds, so
/// reaching this limit means the holder is stuck (or hundreds of writers
/// queue at once: waiters poll, so the lock is not handed out in arrival
/// order).
pub const LOCK_WAIT: Duration = Duration::from_secs(10);

/// First pause between attempts to take a busy lock; it doubles up to
/// [`LOCK_POLL_MAX`], so short waits stay short and long ones stay cheap.
const LOCK_POLL_MIN: Duration = Duration::from_millis(5);

/// Longest pause between attempts to take a busy lock.
const LOCK_POLL_MAX: Duration = Duration::from_millis(100);

/// Suffix of the lock file's name: `inventory.json.lock`.
pub(crate) const LOCK_SUFFIX: &str = ".lock";

/// Why a file kept changing: it was replaced every time it was opened.
pub(crate) const KEPT_CHANGING: &str = "the file kept changing while it was opened";

/// Makes temp file names unique within the process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What a caller's errors say was being done. Each is followed by the path
/// it is about, e.g. `cannot read the inventory /home/me/inventory.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contexts {
    /// The path names no usable file (`invalid inventory path`).
    pub path: &'static str,
    /// Creating the file's directory (`cannot create the … directory`).
    pub dir: &'static str,
    /// Opening the file to read it (`cannot read the …`).
    pub read: &'static str,
    /// Writing the file (`cannot write the …`).
    pub write: &'static str,
    /// Opening or creating the lock file (`cannot open the … lock file`).
    pub open_lock: &'static str,
    /// Taking the lock (`cannot lock the … with`: the lock file follows).
    pub lock: &'static str,
}

/// Why a private file could not be opened, locked or replaced. Callers with
/// an error type of their own convert it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FileError {
    /// The file, or its lock file, is not a regular file. A symbolic link
    /// is never followed: it could make apvm read or replace a file
    /// elsewhere.
    #[error("refusing {}: it is {found}, not a regular file", shown(path))]
    NotAFile {
        /// The refused path.
        path: PathBuf,
        /// What is there instead.
        found: FileKind,
    },

    /// Another process held the lock for the whole wait limit.
    #[error("cannot lock {}: another process held it for {}", shown(path), span(*waited))]
    Busy {
        /// The lock file.
        path: PathBuf,
        /// How long apvm waited.
        waited: Duration,
    },

    /// The file, its lock file or its directory could not be read, written,
    /// locked or created, or the path names no file.
    #[error("{context} {}: {source}", shown(path))]
    Io {
        /// What was being done: one of the caller's [`Contexts`].
        context: &'static str,
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// What is at a path that should be a regular file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FileKind {
    /// A symbolic link (on Windows, also a junction), never followed.
    Symlink,
    /// A directory.
    Directory,
    /// Anything else: a socket, a device, a named pipe, …
    Special,
}

impl std::fmt::Display for FileKind {
    /// `a symbolic link`, `a directory` or `a special file`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Symlink => "a symbolic link",
            Self::Directory => "a directory",
            Self::Special => "a special file",
        })
    }
}

/// An exclusive lock on a file's lock file (`<file>.lock`), released on
/// drop.
///
/// Bind it to a named variable (`let _lock = …`) that lives as long as the
/// work it protects. An unbound one is released at once, which the compiler
/// warns about; so is `let _ = …`, without a warning.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct FileLock {
    /// The open lock file holding the lock.
    file: File,
}

impl FileLock {
    /// Take the lock of the file at `path`, waiting at most `wait` while
    /// another writer holds it, and create its directory (`0700` on Unix)
    /// and lock file (`0600`) when missing.
    ///
    /// # Arguments
    ///
    /// * `path` - The file to write (not the lock file)
    /// * `wait` - How long to retry a busy lock (usually [`LOCK_WAIT`])
    /// * `contexts` - What errors say was being done
    ///
    /// # Errors
    ///
    /// [`FileError::NotAFile`] when the lock file is a symbolic link, a
    /// directory or a special file; [`FileError::Busy`] when the lock
    /// stays busy for `wait`; [`FileError::Io`] when the path names no
    /// file, or the directory, the lock file or the lock cannot be created
    /// or taken.
    pub fn acquire(path: &Path, wait: Duration, contexts: &Contexts) -> Result<Self, FileError> {
        let lock_path =
            sibling(path, LOCK_SUFFIX).map_err(|source| io_error(contexts.path, path, source))?;
        create_parent(path, contexts.dir)?;
        let file = open_lock_file(&lock_path, contexts.open_lock)?;
        wait_for_lock(&file, &lock_path, wait, contexts.lock)?;
        Ok(Self { file })
    }

    /// Whether the lock file of the file at `path` exists, held or not, so that
    /// [`acquire`](Self::acquire) would not create one. Also `true` for
    /// anything else in its place, which `acquire` refuses; `false` when it
    /// cannot be told.
    pub fn file_exists(path: &Path) -> bool {
        sibling(path, LOCK_SUFFIX).is_ok_and(|lock_path| lock_path.symlink_metadata().is_ok())
    }
}

impl Drop for FileLock {
    /// Release the lock. Closing the file alone would not while a spawned
    /// child briefly holds a copy of the descriptor (until its exec).
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Retry `file.try_lock()` until it succeeds or `wait` has passed
/// ([`poll_lock`]). Polling, unlike a blocking `lock`, lets the wait end:
/// std has no timed lock.
///
/// # Arguments
///
/// * `file` - The open lock file
/// * `lock_path` - Its path, for errors
/// * `wait` - The limit; one so large the deadline overflows means no limit
/// * `context` - What is being done, for errors
///
/// # Errors
///
/// As [`poll_lock`].
fn wait_for_lock(
    file: &File,
    lock_path: &Path,
    wait: Duration,
    context: &'static str,
) -> Result<(), FileError> {
    poll_lock(|| file.try_lock(), lock_path, wait, context)
}

/// Call `try_lock` until it succeeds or `wait` has passed, pausing between
/// attempts (from [`LOCK_POLL_MIN`], doubling up to [`LOCK_POLL_MAX`], never
/// past the deadline). A zero `wait` makes exactly one attempt. Separate
/// from the file so tests can count the attempts.
///
/// # Arguments
///
/// * `try_lock` - One attempt to take the lock
/// * `lock_path` - The lock file's path, for errors
/// * `wait` - The limit; one so large the deadline overflows means no limit
/// * `context` - What is being done, for errors
///
/// # Errors
///
/// [`FileError::Busy`] when the lock is still busy at the deadline;
/// [`FileError::Io`] when an attempt fails for another reason.
fn poll_lock(
    mut try_lock: impl FnMut() -> Result<(), TryLockError>,
    lock_path: &Path,
    wait: Duration,
    context: &'static str,
) -> Result<(), FileError> {
    let deadline = Instant::now().checked_add(wait);
    let mut pause = LOCK_POLL_MIN;
    loop {
        match try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(source)) => {
                return Err(io_error(context, lock_path, source));
            }
            Err(TryLockError::WouldBlock) => {}
        }
        let left = match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
            None => pause,
        };
        if left.is_zero() {
            return Err(FileError::Busy {
                path: lock_path.to_path_buf(),
                waited: wait,
            });
        }
        thread::sleep(pause.min(left));
        pause = pause.saturating_mul(2).min(LOCK_POLL_MAX);
    }
}

/// Open the lock file, creating it when missing. An existing file is
/// checked by [`open_existing`]; creation never follows a symbolic link
/// (`O_CREAT | O_EXCL`), so a link that appears in between is refused on
/// the next look.
///
/// # Arguments
///
/// * `lock_path` - The lock file
/// * `context` - What is being done, for errors
///
/// # Errors
///
/// [`FileError::NotAFile`] or [`FileError::Io`].
fn open_lock_file(lock_path: &Path, context: &'static str) -> Result<File, FileError> {
    let mut open = |path: &Path| open_options(true).open(path);
    for _ in 0..OPEN_ATTEMPTS {
        if let Some(file) = open_existing(lock_path, context, &mut open)? {
            return Ok(file);
        }
        match create_private(lock_path) {
            Ok(file) => return Ok(file),
            // Created by another writer in between: open theirs.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(io_error(context, lock_path, err)),
        }
    }
    Err(io_error(
        context,
        lock_path,
        io::Error::other(KEPT_CHANGING),
    ))
}

/// Open the file at `path` for reading, without following a symbolic link
/// at it and without a lock. The caller reads, and may inspect, the open
/// file: what it sees is one file, even when the path is replaced meanwhile.
///
/// The file's mode and owner are not checked: a file others can read opens
/// too. A caller that keeps secrets in it checks the open file.
///
/// # Arguments
///
/// * `path` - The file
/// * `contexts` - What errors say was being done
///
/// # Returns
///
/// `None` when nothing is at `path` (or a directory above it is missing).
///
/// # Errors
///
/// [`FileError::NotAFile`] when `path` is not a regular file;
/// [`FileError::Io`] when it names no file (as [`check_path`]), cannot be
/// opened, or keeps being replaced.
pub fn open(path: &Path, contexts: &Contexts) -> Result<Option<File>, FileError> {
    // Checked here too, so a read never sees as missing a path a write refuses.
    check_path(path, contexts)?;
    let mut open = |path: &Path| open_options(false).open(path);
    open_existing(path, contexts.read, &mut open)
}

/// Opens a path; tests replace it to change the path while it is opened.
pub(crate) type Opener<'a> = &'a mut dyn FnMut(&Path) -> io::Result<File>;

/// Open an existing regular file without following a symbolic link at
/// `path`, retrying when it is replaced while being opened.
///
/// On Unix the path is inspected (`lstat`), opened, and the opened file
/// must be the inspected one (same device and inode), so a link swapped in
/// between is caught. On Windows the open itself does not follow links.
///
/// # Arguments
///
/// * `path` - The file
/// * `context` - What is being done, for errors
/// * `open` - Opens the path
///
/// # Returns
///
/// `None` when nothing is at `path` (or a directory above it is missing).
///
/// # Errors
///
/// [`FileError::NotAFile`] when `path` is not a regular file;
/// [`FileError::Io`] when it cannot be inspected or opened, or keeps
/// being replaced.
pub(crate) fn open_existing(
    path: &Path,
    context: &'static str,
    open: Opener<'_>,
) -> Result<Option<File>, FileError> {
    for _ in 0..OPEN_ATTEMPTS {
        let Some(before) = regular_file_metadata(path, context)? else {
            return Ok(None);
        };
        if let Some(file) = open_matching(path, &before, context, open)? {
            return Ok(Some(file));
        }
    }
    Err(io_error(context, path, io::Error::other(KEPT_CHANGING)))
}

/// Open `path` and keep the file only when it is the entry `before`
/// describes.
///
/// # Returns
///
/// `None` when the path was removed or replaced since `before` was read.
///
/// # Errors
///
/// [`FileError::Io`] when opening or inspecting fails otherwise.
fn open_matching(
    path: &Path,
    before: &Metadata,
    context: &'static str,
    open: Opener<'_>,
) -> Result<Option<File>, FileError> {
    let file = match open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error(context, path, err)),
    };
    let opened = file
        .metadata()
        .map_err(|source| io_error(context, path, source))?;
    Ok(same_entry(before, &opened).then_some(file))
}

/// The metadata of the regular file at `path`, without following a link.
///
/// # Returns
///
/// `None` when nothing is there.
///
/// # Errors
///
/// [`FileError::NotAFile`] when something other than a regular file is
/// there; [`FileError::Io`] when it cannot be inspected.
fn regular_file_metadata(
    path: &Path,
    context: &'static str,
) -> Result<Option<Metadata>, FileError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error(context, path, err)),
    };
    match file_kind(&metadata) {
        Some(found) => Err(FileError::NotAFile {
            path: path.to_path_buf(),
            found,
        }),
        None => Ok(Some(metadata)),
    }
}

/// What a non-regular entry is, from its own (not followed) metadata.
///
/// # Returns
///
/// `None` for a regular file.
fn file_kind(metadata: &Metadata) -> Option<FileKind> {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        Some(FileKind::Symlink)
    } else if file_type.is_dir() {
        Some(FileKind::Directory)
    } else if file_type.is_file() {
        None
    } else {
        Some(FileKind::Special)
    }
}

/// Options to open an existing file for reading (and writing), never
/// following a link at the path on Windows.
fn open_options(write: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    no_follow(&mut options);
    options
}

/// Windows: open a link itself, not its target (`FILE_FLAG_OPEN_REPARSE_POINT`),
/// so [`same_entry`] sees what the path holds.
#[cfg(windows)]
fn no_follow(options: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_FLAG_OPEN_REPARSE_POINT` from the Windows SDK.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
}

/// Elsewhere opens follow links; [`same_entry`] catches one swapped in.
#[cfg(not(windows))]
fn no_follow(_options: &mut OpenOptions) {}

/// Unix: whether the opened file is the regular file `before` described
/// (same device and inode), so the path was not swapped for a link or
/// another file while it was opened.
#[cfg(unix)]
fn same_entry(before: &Metadata, opened: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    opened.is_file() && before.dev() == opened.dev() && before.ino() == opened.ino()
}

/// Elsewhere: whether the opened entry is a regular file. On Windows the
/// open did not follow a link, so a link swapped in opens as a link and is
/// refused here.
#[cfg(not(unix))]
fn same_entry(_before: &Metadata, opened: &Metadata) -> bool {
    opened.is_file()
}

/// Replace `path` with a new file: write a private temp file (`0600` on
/// Unix from its creation) next to it, sync it, rename it over `path`,
/// then sync the directory. The caller holds the lock ([`FileLock`]).
///
/// # Arguments
///
/// * `path` - The file to replace
/// * `contexts` - What errors say was being done
/// * `write` - Writes the new content; its error aborts the replacement
///
/// # Errors
///
/// [`FileError::NotAFile`] when `path` is not a regular file;
/// [`FileError::Io`] when any step fails. The temp file is removed
/// and `path` is left as it was.
pub fn replace(
    path: &Path,
    contexts: &Contexts,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), FileError> {
    regular_file_metadata(path, contexts.write)?;
    let (temp, mut file) = TempPath::create(path, contexts)?;
    write(&mut file)
        .and_then(|()| file.sync_all())
        .map_err(|source| io_error(contexts.write, path, source))?;
    // Closed before the rename: Windows renames an open file less readily.
    drop(file);
    temp.rename_onto(path)
        .map_err(|source| io_error(contexts.write, path, source))?;
    sync_dir(parent_dir(path));
    Ok(())
}

/// Delete the file at `path`, then sync the directory. The caller holds the
/// lock ([`FileLock`]), whose file stays. A missing file is no error.
///
/// # Arguments
///
/// * `path` - The file to delete
/// * `contexts` - What errors say was being done (`write`)
///
/// # Errors
///
/// [`FileError::NotAFile`] when `path` is not a regular file (nothing is
/// deleted); [`FileError::Io`] when it cannot be deleted.
pub fn remove(path: &Path, contexts: &Contexts) -> Result<(), FileError> {
    if regular_file_metadata(path, contexts.write)?.is_none() {
        return Ok(());
    }
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            Err(io_error(contexts.write, path, err))
        }
        _ => {
            sync_dir(parent_dir(path));
            Ok(())
        }
    }
}

/// Delete the temp files that killed writers of `path` left next to it: a
/// kill during [`replace`] leaves one, which may hold the whole content.
/// The caller holds the lock ([`FileLock`]), and every writer of the file
/// must take it: a temp file in use would be deleted too.
///
/// Best effort: what cannot be listed or deleted stays. Only regular files
/// named exactly as [`replace`] names them are deleted, never a link.
///
/// # Arguments
///
/// * `path` - The file whose leftovers are deleted, itself untouched
pub fn remove_leftovers(path: &Path) {
    let (Ok(name), Ok(entries)) = (file_name(path), fs::read_dir(parent_dir(path))) else {
        return;
    };
    for entry in entries.flatten() {
        // The entry's own type: a link is not followed.
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        if is_file && is_temp_name(&entry.file_name(), name) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// A temp file next to the file it will replace, removed on drop unless it
/// was renamed into place.
#[derive(Debug)]
struct TempPath {
    /// The temp file.
    path: PathBuf,
    /// Whether it was renamed into place (nothing left to remove).
    renamed: bool,
}

impl TempPath {
    /// Create a new private temp file (`0600` on Unix from its creation)
    /// in `target`'s directory, named `.<name>.<pid>.<n>.tmp`.
    ///
    /// # Arguments
    ///
    /// * `target` - The file it will replace
    /// * `contexts` - What errors say was being done
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when `target` names no file or no temp file
    /// can be created.
    fn create(target: &Path, contexts: &Contexts) -> Result<(Self, File), FileError> {
        let name = file_name(target).map_err(|source| io_error(contexts.path, target, source))?;
        Self::create_named(target, contexts.write, || temp_name(name))
    }

    /// Create a new private temp file in `target`'s directory, trying
    /// names from `next_name` until one is free.
    ///
    /// # Arguments
    ///
    /// * `target` - The file it will replace
    /// * `context` - What is being done, for errors
    /// * `next_name` - Gives the next file name to try
    ///
    /// # Errors
    ///
    /// [`FileError::Io`] when no temp file can be created.
    fn create_named(
        target: &Path,
        context: &'static str,
        mut next_name: impl FnMut() -> OsString,
    ) -> Result<(Self, File), FileError> {
        let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
        for _ in 0..OPEN_ATTEMPTS {
            let path = target.with_file_name(next_name());
            match create_private(&path) {
                Ok(file) => {
                    return Ok((
                        Self {
                            path,
                            renamed: false,
                        },
                        file,
                    ));
                }
                // A leftover of a crashed process: try the next name.
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => last = err,
                Err(err) => return Err(io_error(context, target, err)),
            }
        }
        Err(io_error(context, target, last))
    }

    /// Rename the temp file over `target`.
    ///
    /// # Errors
    ///
    /// The rename's error; the temp file is then removed.
    fn rename_onto(mut self, target: &Path) -> io::Result<()> {
        fs::rename(&self.path, target)?;
        self.renamed = true;
        Ok(())
    }
}

impl Drop for TempPath {
    /// Remove the temp file unless it was renamed into place.
    fn drop(&mut self) {
        if !self.renamed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A temp file name for `name`, unique within this process:
/// `.<name>.<pid>.<n>.tmp`.
fn temp_name(name: &OsStr) -> OsString {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp = OsString::from(".");
    temp.push(name);
    temp.push(format!(".{}.{n}.tmp", std::process::id()));
    temp
}

/// Whether `temp` is a name [`temp_name`] makes for `name`, in any process.
fn is_temp_name(temp: &OsStr, name: &OsStr) -> bool {
    // As `u32` (a process id) or `u64` prints: no sign, no leading zero.
    let is_number = |text: &str| text.parse::<u64>().is_ok_and(|n| n.to_string() == text);
    temp.as_encoded_bytes()
        .strip_prefix(b".")
        .and_then(|rest| rest.strip_prefix(name.as_encoded_bytes()))
        .and_then(|rest| rest.strip_prefix(b"."))
        .and_then(|rest| rest.strip_suffix(b".tmp"))
        .and_then(|rest| std::str::from_utf8(rest).ok())
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(pid, n)| is_number(pid) && is_number(n))
}

/// Create a new file, failing if anything (a symbolic link included) is
/// already at `path`; `0600` on Unix from its creation.
fn create_private(path: &Path) -> io::Result<File> {
    let mut options = open_options(true);
    options.create_new(true);
    private_file(&mut options);
    options.open(path)
}

/// Unix: new files are private to the user.
#[cfg(unix)]
fn private_file(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

/// Elsewhere, files inherit the directory's access rules.
#[cfg(not(unix))]
fn private_file(_options: &mut OpenOptions) {}

/// Create the directories above `path` that are missing (`0700` on Unix;
/// existing ones are left as they are).
///
/// # Arguments
///
/// * `path` - The file whose directories are created
/// * `context` - What is being done, for errors
///
/// # Errors
///
/// [`FileError::Io`] when one cannot be created.
fn create_parent(path: &Path, context: &'static str) -> Result<(), FileError> {
    let dir = parent_dir(path);
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    private_dirs(&mut builder);
    builder
        .create(dir)
        .map_err(|source| io_error(context, dir, source))
}

/// Unix: new directories are private to the user.
#[cfg(unix)]
fn private_dirs(builder: &mut DirBuilder) {
    use std::os::unix::fs::DirBuilderExt;
    builder.mode(0o700);
}

/// Elsewhere, directories inherit their parent's access rules.
#[cfg(not(unix))]
fn private_dirs(_builder: &mut DirBuilder) {}

/// Unix: flush the directory so a rename or a removal survives a power loss.
/// Best effort: the change is already in place, and some filesystems
/// cannot sync a directory, so a failure here must not report it as failed.
#[cfg(unix)]
fn sync_dir(dir: &Path) {
    let _ = File::open(dir).and_then(|handle| handle.sync_all());
}

/// Elsewhere directories cannot be synced; the rename is still atomic.
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

/// Refuse a path that names no file: an empty one, `/`, `..`, or one ending
/// with a separator, `/.` or `/..`; and a file name ending with `.` or a
/// space (Windows would drop it when opening the file, but not from the
/// lock file's name). Takes no lock and touches nothing.
///
/// # Arguments
///
/// * `path` - The path as given
/// * `contexts` - What errors say was being done
///
/// # Errors
///
/// [`FileError::Io`] (invalid input) carrying `path`.
pub fn check_path(path: &Path, contexts: &Contexts) -> Result<(), FileError> {
    file_name(path)
        .map(drop)
        .map_err(|source| io_error(contexts.path, path, source))
}

/// Refuse, before the lock is taken, a write target no write can use: a
/// path that names no file, or a symbolic link, a directory or a special
/// file at the path. The refusal then creates neither the lock file nor a
/// directory. (A lock file that is not a regular file is refused when it
/// is opened, which creates nothing either: its directory exists.) Other
/// problems (an unreadable entry, a file in place of a directory) surface
/// where the entry is used, as do entries swapped in after this look.
///
/// # Arguments
///
/// * `path` - The file to write
/// * `contexts` - What errors say was being done
///
/// # Errors
///
/// [`FileError::Io`] (the path names no file);
/// [`FileError::NotAFile`].
pub fn check_target(path: &Path, contexts: &Contexts) -> Result<(), FileError> {
    check_path(path, contexts)?;
    match regular_file_metadata(path, contexts.write) {
        Err(err @ FileError::NotAFile { .. }) => Err(err),
        _ => Ok(()),
    }
}

/// The file name `path` ends with.
///
/// # Errors
///
/// Invalid input (callers add the path) when it ends with no name (an
/// empty path, `/`, `..`), or the name is not its last text: [`Path::file_name`]
/// skips a trailing separator or `.` (`inventory.json/`,
/// `inventory.json/.`), which name a directory. Also when the name ends
/// with `.` or a space (see [`portable_name`]).
fn file_name(path: &Path) -> io::Result<&OsStr> {
    let ends_with = |name: &OsStr| {
        path.as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes())
    };
    let invalid = |reason: &'static str| io::Error::new(io::ErrorKind::InvalidInput, reason);
    let name = path
        .file_name()
        .filter(|name| ends_with(name))
        .ok_or_else(|| invalid("the path names no file"))?;
    if !portable_name(name) {
        return Err(invalid("the file name ends with '.' or a space"));
    }
    Ok(name)
}

/// Whether a file name ends with neither `.` nor a space. Windows drops
/// those when it opens a file (`inventory.json.` opens `inventory.json`)
/// but not inside the lock file's name (`inventory.json..lock`), so two
/// writers spelling the path differently would lock different files and
/// both get in. Refused on every platform: no file of apvm needs such a name,
/// and one path then behaves alike everywhere.
pub(crate) fn portable_name(name: &OsStr) -> bool {
    !name.as_encoded_bytes().ends_with(b".") && !name.as_encoded_bytes().ends_with(b" ")
}

/// `path` with `suffix` appended to its file name (`inventory.json` →
/// `inventory.json.lock`).
///
/// # Errors
///
/// Invalid input (callers add the path) when `path` names no file.
pub(crate) fn sibling(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    let mut name = file_name(path)?.to_os_string();
    name.push(suffix);
    Ok(path.with_file_name(name))
}

/// The directory holding `path` (`.` for a bare file name).
fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// [`FileError::Io`] with its context and path.
fn io_error(context: &'static str, path: &Path, source: io::Error) -> FileError {
    FileError::Io {
        context,
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests;

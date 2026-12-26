//! Cross-process advisory lock serializing mutating store operations.
//!
//! SQLite (WAL mode) already serializes database writes on its own; this
//! lock exists for the **filesystem** side: it prevents, say, a `clean()`
//! in one process from deleting a directory while a `store()` in another
//! process is still copying files into it. Read-only operations never take
//! it. The locks of single builds are in [`crate::build_lock`]; both share
//! [`open_lock_file`] and [`LockedFile`].
//!
//! Implementation: `std::fs::File::lock` — `flock` on Unix, `LockFileEx` on
//! Windows (stable since Rust 1.89). Advisory locking over network
//! filesystems (NFS/SMB) is only as reliable as the server; keep the store
//! on a local disk.

use std::fs::{File, OpenOptions};
use std::path::Path;

use crate::error::{Error, IoContext, Result};
use crate::paths::LOCK_FILE_NAME;

/// A file this handle has locked, unlocked on drop.
#[derive(Debug)]
pub(crate) struct LockedFile {
    file: File,
}

impl LockedFile {
    /// Take over `file`, which the caller has just locked.
    pub(crate) fn new(file: File) -> Self {
        Self { file }
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        // Unlock, not just close: the lock then goes even while a spawned
        // child briefly holds a copy of the descriptor (until its exec).
        let _ = self.file.unlock();
    }
}

/// Open the lock file at `path`, creating it if needed; `what` names it in
/// errors. A symlink there is never followed (it would create or lock a file
/// outside the store).
///
/// # Errors
///
/// [`Error::Io`] when `path` is a symlink or cannot be opened.
pub(crate) fn open_lock_file(path: &Path, what: &str) -> Result<File> {
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(Error::Io {
            context: format!(
                "{what} {} is a symbolic link; refusing to follow it",
                path.display()
            ),
            source: std::io::Error::from(std::io::ErrorKind::InvalidInput),
        });
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .io_ctx(|| format!("failed to open {what} {}", path.display()))
}

/// Exclusive lock over the store, released on drop.
#[derive(Debug)]
pub(crate) struct StoreLock {
    /// Never read: held for its drop.
    _file: LockedFile,
}

impl StoreLock {
    /// Block until the store-wide exclusive lock is acquired.
    ///
    /// The lock file (`.apvm.lock`) is created on first use and never
    /// deleted: a process that still has the deleted file open could lock it
    /// while another locks the new one, and both would hold "the" lock.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the lock file is a symlink (never followed), or
    /// cannot be opened or locked.
    pub(crate) fn acquire(base_dir: &Path) -> Result<Self> {
        let path = base_dir.join(LOCK_FILE_NAME);
        let file = open_lock_file(&path, "store lock file")?;
        file.lock()
            .io_ctx(|| format!("failed to acquire store lock {}", path.display()))?;
        Ok(Self {
            _file: LockedFile::new(file),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_excludes_second_acquisition_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let held = StoreLock::acquire(dir.path()).unwrap();

        // A second open descriptor must not get the lock while it is held.
        let path = dir.path().join(LOCK_FILE_NAME);
        let probe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(probe.try_lock().is_err());

        drop(held);
        assert!(probe.try_lock().is_ok());
    }
}

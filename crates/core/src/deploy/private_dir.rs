//! A build's private directory (plan §6.7: build once into a private temp
//! dir) and the sweep of those an earlier run abandoned.
//!
//! [`create_in`] makes `<root>/apvm-deploy-XXXXXX` (mode `0700` on Unix),
//! holds an exclusive advisory lock on its [`LOCK_FILE`] for as long as
//! the [`PrivateDir`] lives, then sweeps the abandoned ones beside it. A
//! process that ends without unwinding (Ctrl-C, a kill) never drops its
//! `TempDir`; the next build removes what it left.
//!
//! The sweep is best effort and conservative: only a real directory (a
//! symbolic link is never followed) named exactly as [`create_in`] names
//! them, owned by the user who made the new one, mode `0700`, untouched
//! for [`STALE_AFTER`], and whose lock it can take: a live run's directory
//! is locked however long it idles (an overnight prompt, a library caller
//! holding `BuiltPackages`). It removes a directory only while holding
//! that lock. Anything else, and every error, is left alone. Unix only: on
//! Windows the per-user temporary directory is not shared and has no such
//! owner/mode to check, so nothing is swept (the lock is still held).

#[cfg(unix)]
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

use tempfile::TempDir;

use crate::error::Result;

/// The name prefix of a private build directory.
pub(super) const PREFIX: &str = "apvm-deploy-";

/// The random characters after [`PREFIX`] (ASCII alphanumerics).
pub(super) const RANDOM_LEN: usize = 6;

/// The file inside a private directory its owner keeps locked.
pub(super) const LOCK_FILE: &str = ".apvm-lock";

/// How long a private directory must have been untouched before the
/// sweep considers it (and then only if its lock is free). A day leaves a
/// wide margin over any build and still bounds the leak.
#[cfg(unix)]
pub(super) const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// A private directory, locked while this value lives; dropping it
/// releases the lock (explicitly, see its `Drop`) and removes the
/// directory and its files.
#[derive(Debug)]
pub(crate) struct PrivateDir {
    /// The held lock (declared first, so it is closed before the
    /// directory goes, which Windows needs to delete the file).
    lock: File,
    /// The directory.
    dir: TempDir,
}

impl PrivateDir {
    /// The directory's path.
    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for PrivateDir {
    /// Release the lock before the fields drop. Closing the file alone
    /// would not while a copy of its open file description lives on (one
    /// a child spawned meanwhile holds until its `exec`), which lets a
    /// concurrent sweep skip the directory; `unlock` frees it for every
    /// copy. An error only leaves that late release.
    fn drop(&mut self) {
        if let Err(error) = self.lock.unlock() {
            tracing::debug!("cannot unlock {}: {error}", self.dir.path().display());
        }
    }
}

/// Make a private directory in `root`, lock it, then sweep the abandoned
/// ones beside it ([`sweep_beside`]). Blocking: call it off the async
/// threads.
///
/// # Arguments
///
/// * `root` - Where to make it (the system's temporary directory in use)
///
/// # Errors
///
/// [`crate::Error::Io`] when the directory or its lock file cannot be
/// made or locked.
pub(crate) fn create_in(root: &Path) -> Result<PrivateDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(PREFIX).rand_bytes(RANDOM_LEN);
    #[cfg(unix)]
    {
        // tempfile's default is `0777` minus the umask (verified: `0755`).
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(root)?;
    let lock = open_lock(dir.path())?;
    // Uncontended: nobody else knows the new name yet.
    lock.lock()?;
    sweep_beside(dir.path());
    Ok(PrivateDir { lock, dir })
}

/// Open (creating it if needed) `dir`'s [`LOCK_FILE`].
///
/// # Arguments
///
/// * `dir` - A private directory
///
/// # Errors
///
/// The I/O error of the open.
fn open_lock(dir: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))
}

/// Whether `name` is one [`create_in`] makes: [`PREFIX`], then exactly
/// [`RANDOM_LEN`] ASCII alphanumerics.
///
/// # Arguments
///
/// * `name` - A directory entry's file name
#[cfg(unix)]
fn is_private_name(name: &OsStr) -> bool {
    let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(PREFIX)) else {
        return false;
    };
    rest.len() == RANDOM_LEN && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Remove the abandoned private directories beside `fresh`, the private
/// directory this run just made (its parent is the root; its owner is
/// this process's user). Errors are logged at debug level and otherwise
/// ignored.
///
/// # Arguments
///
/// * `fresh` - The directory just made by [`create_in`]
///
/// # Returns
///
/// How many directories were removed.
#[cfg(unix)]
fn sweep_beside(fresh: &Path) -> usize {
    use std::os::unix::fs::MetadataExt;

    let (Some(root), Ok(meta)) = (fresh.parent(), std::fs::symlink_metadata(fresh)) else {
        return 0;
    };
    sweep(root, meta.uid(), std::time::SystemTime::now(), STALE_AFTER)
}

/// Nothing to sweep off Unix (see the module docs).
///
/// # Arguments
///
/// * `_fresh` - The directory just made
///
/// # Returns
///
/// Always 0.
#[cfg(not(unix))]
fn sweep_beside(_fresh: &Path) -> usize {
    0
}

/// Remove every entry of `root` that [`is_private_name`] and [`is_stale`]
/// accept and whose lock is free ([`remove_unlocked`]).
///
/// # Arguments
///
/// * `root` - The directory to sweep
/// * `owner` - The uid an abandoned directory must have
/// * `now` - The current time
/// * `max_age` - How long it must have been untouched
///
/// # Returns
///
/// How many directories were removed.
#[cfg(unix)]
fn sweep(root: &Path, owner: u32, now: std::time::SystemTime, max_age: Duration) -> usize {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::debug!("cannot list {} to sweep: {error}", root.display());
            return 0;
        }
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !is_private_name(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        // `symlink_metadata`: a link is judged as a link (never a directory).
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if is_stale(&meta, owner, now, max_age) && remove_unlocked(&path) {
            removed += 1;
        }
    }
    removed
}

/// Remove the stale private directory `dir` if its lock is free, holding
/// the lock while removing it (a run that still holds it keeps its
/// directory). A lock path that is not a regular file (a link planted in
/// its place) keeps the directory, so it is never followed.
///
/// # Arguments
///
/// * `dir` - A stale private directory ([`is_stale`])
///
/// # Returns
///
/// Whether it was removed.
#[cfg(unix)]
fn remove_unlocked(dir: &Path) -> bool {
    let lock_path = dir.join(LOCK_FILE);
    if let Ok(meta) = std::fs::symlink_metadata(&lock_path)
        && !meta.file_type().is_file()
    {
        return false;
    }
    let lock = match open_lock(dir) {
        Ok(lock) => lock,
        Err(error) => {
            tracing::debug!("cannot open {}: {error}", lock_path.display());
            return false;
        }
    };
    if let Err(error) = lock.try_lock() {
        tracing::debug!("{} is in use ({error}): kept", dir.display());
        return false;
    }
    // `remove_dir_all` removes links inside without following them; the
    // lock is released when `lock` drops, after the removal.
    match std::fs::remove_dir_all(dir) {
        Ok(()) => true,
        Err(error) => {
            tracing::debug!("cannot sweep {}: {error}", dir.display());
            false
        }
    }
}

/// Whether `meta` (from `symlink_metadata`) is an abandoned-looking
/// private directory: a directory, owned by `owner`, mode `0700` (no
/// other bit), last modified at least `max_age` before `now` (a time in
/// the future, or none, is not). Its lock is checked separately.
///
/// # Arguments
///
/// * `meta` - The entry's own metadata (links not followed)
/// * `owner` - The uid it must have
/// * `now` - The current time
/// * `max_age` - How long it must have been untouched
#[cfg(unix)]
fn is_stale(
    meta: &std::fs::Metadata,
    owner: u32,
    now: std::time::SystemTime,
    max_age: Duration,
) -> bool {
    use std::os::unix::fs::MetadataExt;

    meta.file_type().is_dir()
        && meta.uid() == owner
        && meta.mode() & 0o7777 == 0o700
        && meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= max_age)
}

#[cfg(all(test, unix))]
mod tests;

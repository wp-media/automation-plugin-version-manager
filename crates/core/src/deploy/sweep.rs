//! Removes the private build directories ([`super::private_dir`]:
//! `<temp>/apvm-deploy-XXXXXX`) an earlier run left behind. A process that
//! ends without unwinding (Ctrl-C, a kill) never drops its `TempDir`, so
//! the next build sweeps the leftovers beside the directory it just made.
//!
//! Best effort and conservative: only a real directory (never a symbolic
//! link, which is not followed) named exactly as [`super::private_dir`]
//! names them, owned by the user who made the new one, mode `0700`, and
//! untouched for [`STALE_AFTER`]. Anything else, and every error, is left
//! alone. Unix only: on Windows the per-user temporary directory is not
//! shared and has no such owner/mode to check, so nothing is swept.

#[cfg(unix)]
use std::ffi::OsStr;
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

/// The name prefix of a private build directory.
pub(super) const PREFIX: &str = "apvm-deploy-";

/// The random characters after [`PREFIX`] (ASCII alphanumerics).
pub(super) const RANDOM_LEN: usize = 6;

/// How long a private directory must have been untouched before it counts
/// as abandoned. A live run holds its directory through the build and the
/// whole apply (uploads, lock waits), which can outlast an hour; a day
/// leaves a wide margin and still bounds the leak.
#[cfg(unix)]
pub(super) const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether `name` is one [`super::private_dir`] makes: [`PREFIX`], then
/// exactly [`RANDOM_LEN`] ASCII alphanumerics.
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
/// directory this run just made (its parent is the temporary directory;
/// its owner is this process's user). Errors are logged at debug level
/// and otherwise ignored.
///
/// # Arguments
///
/// * `fresh` - The directory just made by [`super::private_dir`]
///
/// # Returns
///
/// How many directories were removed.
#[cfg(unix)]
pub(super) fn sweep_beside(fresh: &Path) -> usize {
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
pub(super) fn sweep_beside(_fresh: &Path) -> usize {
    0
}

/// Remove every entry of `root` that [`is_private_name`] and [`is_stale`]
/// accept.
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
        if !is_stale(&meta, owner, now, max_age) {
            continue;
        }
        // `remove_dir_all` removes links inside without following them.
        match std::fs::remove_dir_all(&path) {
            Ok(()) => removed += 1,
            Err(error) => tracing::debug!("cannot sweep {}: {error}", path.display()),
        }
    }
    removed
}

/// Whether `meta` (from `symlink_metadata`) is an abandoned private
/// directory: a directory, owned by `owner`, mode `0700` (no other bit),
/// last modified at least `max_age` before `now` (a time in the future,
/// or none, is not).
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

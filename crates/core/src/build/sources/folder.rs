//! Reading a folder without ever following a link in it.
//!
//! On Unix every entry is opened from its folder's handle with `O_NOFOLLOW`:
//! a file or folder that is exchanged for a link while the tree is read fails,
//! and its target is never seen. Elsewhere there is no such call in the
//! standard library: [`by_path`] opens a link itself instead of its target,
//! but follows a parent folder that was exchanged meanwhile. Nobody else
//! writes to a build's private workspace at that time.

use std::fs::{File, Metadata};
use std::io;
use std::time::UNIX_EPOCH;

#[cfg(unix)]
mod by_handle;
#[cfg(any(not(unix), test))]
mod by_path;

#[cfg(unix)]
pub(super) use by_handle::Folder;
#[cfg(not(unix))]
pub(super) use by_path::Folder;

/// One entry of a [`Folder`] (`F`: which of the two implementations).
pub(super) struct Entry<F = Folder> {
    /// What it is, opened.
    pub(super) kind: Kind<F>,
    /// When it was changed, in seconds since 1970.
    pub(super) modified: u64,
}

/// What an entry is.
pub(super) enum Kind<F = Folder> {
    /// A folder.
    Folder(F),
    /// A regular file, at its start.
    File(File),
    /// A symbolic link and its target, with `/` between names.
    Link(Vec<u8>),
}

/// Whether the owner may run `file`: the bit git records.
///
/// # Errors
///
/// When the system does not tell.
#[cfg(unix)]
pub(super) fn is_executable(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    Ok(file.metadata()?.permissions().mode() & 0o100 != 0)
}

/// Whether the owner may run `file`: never here, where only git knows.
///
/// # Errors
///
/// None.
#[cfg(not(unix))]
pub(super) fn is_executable(_file: &File) -> io::Result<bool> {
    Ok(false)
}

/// When what `metadata` is about was changed, in seconds since 1970; 0 for an
/// earlier or unknown time.
fn modified(metadata: &Metadata) -> u64 {
    let modified = metadata.modified().ok();
    modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs())
}

/// The error for a socket, a pipe or a device: git stores none, and a build
/// would not get what it gets on this machine.
fn unsupported() -> io::Error {
    let why = "it is neither a file, a folder nor a link";
    io::Error::new(io::ErrorKind::Unsupported, why)
}

#[cfg(test)]
mod tests;

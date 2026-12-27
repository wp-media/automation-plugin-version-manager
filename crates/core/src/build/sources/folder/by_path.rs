//! [`Folder`] without handles, for Windows: entries are opened by their path.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use super::{Entry, Kind, modified, unsupported};

/// A folder's path.
pub(in super::super) struct Folder(PathBuf);

impl Folder {
    /// The folder at `path`, links followed.
    ///
    /// # Errors
    ///
    /// When it cannot be read or is no folder.
    pub(in super::super) fn open(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self(path.to_path_buf()))
    }

    /// When it was changed, in seconds since 1970.
    ///
    /// # Errors
    ///
    /// When the system does not tell.
    pub(in super::super) fn modified(&self) -> io::Result<u64> {
        Ok(modified(&self.0.metadata()?))
    }

    /// The names in it, in the order of their bytes.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub(in super::super) fn names(&self) -> io::Result<Vec<OsString>> {
        let entries = std::fs::read_dir(&self.0)?;
        let mut names = entries
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    /// The entry `name`, a file opened.
    ///
    /// # Errors
    ///
    /// When it cannot be opened, is no longer what it was a moment ago, or is
    /// neither file, folder nor link.
    pub(in super::super) fn entry(&self, name: &OsStr) -> io::Result<Entry<Self>> {
        let path = self.0.join(name);
        let metadata = path.symlink_metadata()?;
        let kind = if metadata.is_symlink() {
            Kind::Link(with_slashes(path.read_link()?))
        } else if metadata.is_dir() {
            Kind::Folder(Self(path))
        } else if metadata.is_file() {
            Kind::File(open_file(&path)?)
        } else {
            return Err(unsupported());
        };
        Ok(Entry {
            kind,
            modified: modified(&metadata),
        })
    }
}

/// Open the regular file at `path`. On Windows a link in its place is opened
/// itself, not its target, and then refused.
///
/// # Errors
///
/// When it cannot be opened or is no regular file.
fn open_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        /// Win32 `FILE_FLAG_OPEN_REPARSE_POINT` (winbase.h).
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(unsupported());
    }
    Ok(file)
}

/// A link's target as bytes, the system's separator replaced by `/`.
fn with_slashes(target: PathBuf) -> Vec<u8> {
    let mut target = target.into_os_string().into_encoded_bytes();
    for byte in &mut target {
        if std::path::is_separator(char::from(*byte)) {
            *byte = b'/';
        }
    }
    target
}

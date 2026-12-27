//! [`Folder`] on Unix: a handle, from which entries are opened by name.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, readlinkat, statat};

use super::{Entry, Kind, modified, unsupported};

/// Opens a folder.
const FOLDER: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

/// Opens a file; a pipe or a terminal in its place neither blocks nor takes
/// over.
const FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY)
    .union(OFlags::CLOEXEC);

/// A folder, held open.
pub(in super::super) struct Folder(File);

impl Folder {
    /// Open the folder at `path`, links followed.
    ///
    /// # Errors
    ///
    /// When it cannot be opened or is no folder.
    pub(in super::super) fn open(path: &Path) -> io::Result<Self> {
        let folder = rustix::fs::open(path, FOLDER, Mode::empty())?;
        Ok(Self(folder.into()))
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
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.0)? {
            let name = entry?.file_name().to_bytes().to_vec();
            if name != b"." && name != b".." {
                names.push(OsString::from_vec(name));
            }
        }
        names.sort();
        Ok(names)
    }

    /// The entry `name`, opened.
    ///
    /// # Errors
    ///
    /// When it cannot be opened, is no longer what it was a moment ago, or is
    /// neither file, folder nor link.
    pub(in super::super) fn entry(&self, name: &OsStr) -> io::Result<Entry<Self>> {
        let stat = statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => self.folder(name),
            FileType::RegularFile => self.file(name),
            FileType::Symlink => Ok(Entry {
                kind: Kind::Link(readlinkat(&self.0, name, Vec::new())?.into_bytes()),
                modified: u64::try_from(stat.st_mtime).unwrap_or(0),
            }),
            _ => Err(unsupported()),
        }
    }

    /// The folder `name` in it.
    ///
    /// # Errors
    ///
    /// When it cannot be opened, or is a link or no folder.
    pub(super) fn folder(&self, name: &OsStr) -> io::Result<Entry<Self>> {
        let folder = self.open_entry(name, FOLDER)?;
        Ok(Entry {
            modified: modified(&folder.metadata()?),
            kind: Kind::Folder(Self(folder)),
        })
    }

    /// The regular file `name` in it.
    ///
    /// # Errors
    ///
    /// When it cannot be opened, or is a link or no regular file.
    pub(super) fn file(&self, name: &OsStr) -> io::Result<Entry<Self>> {
        let file = self.open_entry(name, FILE)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(unsupported());
        }
        Ok(Entry {
            modified: modified(&metadata),
            kind: Kind::File(file),
        })
    }

    /// Open the entry `name` with `flags`, never through a link.
    ///
    /// # Errors
    ///
    /// The system's; for a link too.
    fn open_entry(&self, name: &OsStr, flags: OFlags) -> io::Result<File> {
        let entry = openat(&self.0, name, flags | OFlags::NOFOLLOW, Mode::empty())?;
        Ok(entry.into())
    }
}

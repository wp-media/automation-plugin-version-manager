//! The stored licenses: one private JSON file, `~/.apvm/licenses.json` in
//! the front ends (or the path in [`LICENSES_ENV`]); this library reads no
//! default path.
//!
//! The file holds keys, so everything unusual about it is refused, never
//! repaired silently: a symbolic link, a file that is open to other users
//! or belongs to one, any content but valid licenses. No error repeats
//! content: serde's messages quote values, so only their position is used.
//!
//! Opening, locking and replacing are [`apvm_sites::private_file`]'s: a
//! change is one rename under a lock, so a reader needs no lock and a failed
//! write leaves the old file whole.

mod access;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use apvm_sites::private_file::{self, Contexts, FileError, FileKind, FileLock};
use serde::{Deserialize, Serialize};

use super::{License, LicenseError};
use access::{Access, SystemAccess};

/// The environment variable that points front ends at another license file.
/// See [`env_override`].
pub const LICENSES_ENV: &str = "APVM_LICENSES";

/// The license file's name in a front end's default folder.
pub const LICENSES_FILE_NAME: &str = "licenses.json";

/// The format version this build reads and writes.
const VERSION: u64 = 1;

/// The largest file read or written.
const MAX_BYTES: usize = 1024 * 1024;

/// What the file's I/O errors say was being done.
const CONTEXTS: Contexts = Contexts {
    path: "invalid license file path",
    dir: "cannot create the license folder",
    read: "cannot read the license file",
    write: "cannot write the license file",
    open_lock: "cannot open the license lock file",
    lock: "cannot lock the license file with",
};

/// The license file's path from [`LICENSES_ENV`] (`APVM_LICENSES`), as
/// given. Front ends use it in place of their default.
///
/// # Returns
///
/// `None` when unset **or empty**: an accidental `APVM_LICENSES=` must not
/// move the file to the current folder.
pub fn env_override() -> Option<PathBuf> {
    non_empty_path(std::env::var_os(LICENSES_ENV))
}

/// Pure core of [`env_override`]: `value` as a path, unless unset or empty.
fn non_empty_path(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// The licenses in one private file, which is refused, never repaired, when
/// it is a symbolic link, open to other users, another user's, or holds
/// anything but valid licenses. No error repeats what it holds.
///
/// Holds only the path: every call reads the file again. Calls block: a change waits up to
/// [`LOCK_WAIT`](apvm_sites::private_file::LOCK_WAIT) for another apvm's, so
/// from async code use `spawn_blocking`.
///
/// # Example
///
/// ```
/// use apvm_core::{License, LicenseStore};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let dir = tempfile::tempdir()?;
/// let store = LicenseStore::new(dir.path().join("licenses.json"));
/// store.add(License::new("reseller", "qa@example.test", "fakekey1")?, false)?;
/// assert_eq!(store.get("reseller")?.email(), "qa@example.test");
/// store.remove("reseller")?; // the last one: deletes the file
/// assert!(store.list()?.is_empty());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseStore {
    path: PathBuf,
}

impl LicenseStore {
    /// The store in the file at `path`, which need not exist. Touches nothing.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every stored license, sorted by name. A missing file holds none.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] when the file is refused,
    /// [`LicenseError::Io`] when it cannot be read.
    pub fn list(&self) -> Result<Vec<License>, LicenseError> {
        self.load(&SystemAccess)
    }

    /// The license called `name` (white space around it is ignored).
    ///
    /// # Errors
    ///
    /// [`LicenseError::NotFound`], which does not repeat `name`: it may be a
    /// key typed in the wrong place. Otherwise as [`list`](Self::list).
    pub fn get(&self, name: &str) -> Result<License, LicenseError> {
        let mut licenses = self.list()?;
        let index = position(&licenses, name)?;
        Ok(licenses.swap_remove(index))
    }

    /// Stores `license`, creating the file (`0600` on Unix) and missing
    /// folders (`0700`).
    ///
    /// # Arguments
    ///
    /// * `license` - The license
    /// * `replace` - Whether it may take the place of one of the same name
    ///
    /// # Returns
    ///
    /// Whether it replaced one.
    ///
    /// # Errors
    ///
    /// The file is then as it was:
    /// - [`LicenseError::Exists`] without `replace`.
    /// - [`LicenseError::File`] as [`list`](Self::list); also when the new
    ///   file cannot be made private, would be too large, or when root would
    ///   create it in a user's folder (`sudo apvm`), where that user could
    ///   not use it.
    /// - [`LicenseError::Locked`] when another apvm kept the lock.
    /// - [`LicenseError::Io`].
    pub fn add(&self, license: License, replace: bool) -> Result<bool, LicenseError> {
        self.add_with(license, replace, &SystemAccess)
    }

    /// Removes the license called `name` (white space around it is ignored),
    /// and with the last one the file. The lock file stays.
    ///
    /// # Returns
    ///
    /// The removed license.
    ///
    /// # Errors
    ///
    /// [`LicenseError::NotFound`] as [`get`](Self::get); otherwise as
    /// [`add`](Self::add).
    pub fn remove(&self, name: &str) -> Result<License, LicenseError> {
        // Without the lock first: with no such license, nothing is created.
        self.get(name)?;
        self.edit(&SystemAccess, |licenses| {
            let index = position(licenses, name)?;
            Ok(licenses.remove(index))
        })
    }

    /// [`add`](Self::add) with replaceable `access`.
    ///
    /// # Errors
    ///
    /// Those of [`add`](Self::add).
    fn add_with(
        &self,
        license: License,
        replace: bool,
        access: &impl Access,
    ) -> Result<bool, LicenseError> {
        self.edit(access, |licenses| {
            let same = licenses.iter_mut().find(|old| old.name() == license.name());
            match same {
                Some(_) if !replace => Err(LicenseError::Exists {
                    name: license.name().to_string(),
                }),
                Some(old) => {
                    *old = license;
                    Ok(true)
                }
                None => {
                    licenses.push(license);
                    Ok(false)
                }
            }
        })
    }

    /// Loads the licenses, applies `change` and writes the result, all under
    /// the lock, so that concurrent changes all land.
    ///
    /// # Arguments
    ///
    /// * `access` - Who may use the file, and the lock's wait
    /// * `change` - Edits the licenses; its error leaves the file as it was
    ///
    /// # Returns
    ///
    /// What `change` returned.
    ///
    /// # Errors
    ///
    /// `change`'s, or those of [`add`](Self::add).
    fn edit<T>(
        &self,
        access: &impl Access,
        change: impl FnOnce(&mut Vec<License>) -> Result<T, LicenseError>,
    ) -> Result<T, LicenseError> {
        self.check_before_lock(access)?;
        let _lock = FileLock::acquire(&self.path, access.lock_wait(), &CONTEXTS)
            .map_err(|error| self.file_error(error))?;
        let mut licenses = self.load(access)?;
        let value = change(&mut licenses)?;
        self.save(licenses, access)?;
        Ok(value)
    }

    /// Refuses what no change can use before the lock creates its file: one
    /// left behind by `sudo apvm` would belong to root, and lock the user
    /// out. The file is looked at again under the lock.
    ///
    /// # Errors
    ///
    /// Those of [`load`](Self::load), and [`LicenseError::File`] when a new
    /// file would be made in another user's folder.
    fn check_before_lock(&self, access: &impl Access) -> Result<(), LicenseError> {
        private_file::check_target(&self.path, &CONTEXTS)
            .map_err(|error| self.file_error(error))?;
        if self.read(access)?.is_some() {
            return Ok(());
        }
        let foreign = access
            .foreign_folder(&self.path)
            .map_err(|source| self.io_error(CONTEXTS.dir, source))?;
        match foreign {
            Some(folder) => Err(self.refused(format!(
                "cannot be created: the folder '{}' belongs to another user; \
                 run apvm as that user, without sudo",
                shown(&folder)
            ))),
            None => Ok(()),
        }
    }

    /// The licenses in the file, sorted by name; none when it is missing.
    ///
    /// # Errors
    ///
    /// Those of [`list`](Self::list).
    fn load(&self, access: &impl Access) -> Result<Vec<License>, LicenseError> {
        let Some(bytes) = self.read(access)? else {
            return Ok(Vec::new());
        };
        parse(&bytes).map_err(|reason| self.refused(reason))
    }

    /// The file's bytes, read only once the open file is known to be private.
    ///
    /// # Returns
    ///
    /// `None` when the file is missing.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] when it is a link, no regular file, not private
    /// or larger than [`MAX_BYTES`]; [`LicenseError::Io`].
    fn read(&self, access: &impl Access) -> Result<Option<Vec<u8>>, LicenseError> {
        let opened = private_file::open(&self.path, &CONTEXTS);
        let Some(file) = opened.map_err(|error| self.file_error(error))? else {
            return Ok(None);
        };
        let failed = |source| self.io_error(CONTEXTS.read, source);
        if let Some(reason) = access.refusal(&file).map_err(failed)? {
            return Err(self.refused(reason));
        }
        let mut bytes = Vec::new();
        // One byte more than allowed tells a larger file.
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        if bytes.len() > MAX_BYTES {
            return Err(self.refused("is larger than 1 MiB"));
        }
        Ok(Some(bytes))
    }

    /// Replaces the file with `licenses`, or deletes it when there are none.
    /// The caller holds the lock.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] when the new file is not private or would be
    /// too large to read again; [`LicenseError::Io`].
    fn save(&self, licenses: Vec<License>, access: &impl Access) -> Result<(), LicenseError> {
        if licenses.is_empty() {
            return private_file::remove(&self.path, &CONTEXTS)
                .map_err(|error| self.file_error(error));
        }
        let text = to_text(licenses).map_err(|source| self.io_error(CONTEXTS.write, source))?;
        if text.len() > MAX_BYTES {
            return Err(self.refused("would be larger than 1 MiB"));
        }
        let mut private = true;
        let written = private_file::replace(&self.path, &CONTEXTS, |file| {
            // Before the first byte: not every file system has modes and owners.
            private = access.refusal(file)?.is_none();
            if !private {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            file.write_all(text.as_bytes())
        });
        if !private {
            return Err(self.refused("cannot be made private on this file system"));
        }
        written.map_err(|error| self.file_error(error))
    }

    /// [`LicenseError::File`] about this file.
    fn refused(&self, reason: impl Into<String>) -> LicenseError {
        LicenseError::File {
            path: self.path.clone(),
            reason: reason.into(),
        }
    }

    /// [`LicenseError::Io`] about this file.
    fn io_error(&self, context: &'static str, source: io::Error) -> LicenseError {
        LicenseError::Io {
            context,
            path: self.path.clone(),
            source,
        }
    }

    /// The store's error for one of [`private_file`], which knows nothing of
    /// the content. A refused lock file is named itself.
    fn file_error(&self, error: FileError) -> LicenseError {
        match error {
            FileError::NotAFile { path, found } => LicenseError::File {
                path,
                reason: match found {
                    FileKind::Symlink => "is a symbolic link, which apvm does not follow",
                    _ => "is not a regular file",
                }
                .to_string(),
            },
            FileError::Busy { waited, .. } => LicenseError::Locked {
                path: self.path.clone(),
                waited,
            },
            FileError::Io {
                context,
                path,
                source,
            } => LicenseError::Io {
                context,
                path,
                source,
            },
            // `FileError` may grow.
            other => self.io_error("cannot use the license file", io::Error::other(other)),
        }
    }
}

/// Where the license called `name` is in `licenses`.
///
/// # Errors
///
/// [`LicenseError::NotFound`], with the names there are.
fn position(licenses: &[License], name: &str) -> Result<usize, LicenseError> {
    let name = name.trim();
    licenses
        .iter()
        .position(|license| license.name() == name)
        .ok_or_else(|| LicenseError::NotFound {
            known: licenses.iter().map(|l| l.name().to_string()).collect(),
        })
}

/// A path as shown in messages: control characters escaped.
pub(super) fn shown(path: &Path) -> String {
    apvm_sites::printable(&path.display().to_string())
}

// ---- the file's content ----

/// The file. The only types that serialize a key, hence private and without
/// `Debug`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    licenses: Vec<Entry>,
}

/// One license in the file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    email: String,
    key: String,
}

/// The part of the file every version has.
#[derive(Deserialize)]
struct VersionOnly {
    version: u64,
}

/// The text of a file holding `licenses`, sorted by name.
///
/// # Errors
///
/// Serializing failed; the error does not say how, as it could quote a value.
fn to_text(mut licenses: Vec<License>) -> io::Result<String> {
    licenses.sort_by(|a, b| a.name.cmp(&b.name));
    let document = Document {
        version: VERSION,
        licenses: licenses.into_iter().map(Entry::from).collect(),
    };
    serde_json::to_string_pretty(&document)
        .map(|text| text + "\n")
        .map_err(|_| io::Error::other("cannot serialize the licenses"))
}

impl From<License> for Entry {
    /// The license as it is written.
    fn from(license: License) -> Self {
        Self {
            name: license.name,
            email: license.email,
            key: license.key,
        }
    }
}

/// The licenses in the file's `bytes`, sorted by name.
///
/// # Errors
///
/// Why the content is refused ([`LicenseError::File`]'s reason): where it is
/// wrong, never what is there.
fn parse(bytes: &[u8]) -> Result<Vec<License>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("not UTF-8 text"))?;
    // Some Windows editors write a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // First, so that a newer file is not refused for its unknown fields.
    let VersionOnly { version } = from_json(text)?;
    if version > VERSION {
        return Err(format!(
            "was written by a newer apvm (version {version}): update apvm"
        ));
    }
    if version < VERSION {
        return Err(invalid("version"));
    }
    let document: Document = from_json(text)?;
    let mut licenses = Vec::with_capacity(document.licenses.len());
    for (index, entry) in document.licenses.iter().enumerate() {
        let license = validated(entry, &licenses)
            .map_err(|field| invalid(&format!("licenses[{index}].{field}")))?;
        licenses.push(license);
    }
    licenses.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(licenses)
}

/// `text` as a `T`.
///
/// # Errors
///
/// The reason with the position only: serde's message quotes values.
fn from_json<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|error| {
        let (line, column) = (error.line(), error.column());
        invalid(&format!("line {line}, column {column}"))
    })
}

/// The license of `entry`, whose name none of `before` has.
///
/// # Errors
///
/// The name of the field that is wrong.
fn validated(entry: &Entry, before: &[License]) -> Result<License, &'static str> {
    let license =
        License::new(&entry.name, &entry.email, &entry.key).map_err(|error| match error {
            LicenseError::InvalidEmail => "email",
            LicenseError::InvalidKey => "key",
            _ => "name",
        })?;
    if before.iter().any(|other| other.name == license.name) {
        return Err("name");
    }
    Ok(license)
}

/// The reason for content that is wrong at `place`.
fn invalid(place: &str) -> String {
    format!("is not valid ({place}): fix it, or delete it and add the licenses again")
}

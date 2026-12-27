//! The stored licenses: one private JSON file, `~/.apvm/licenses.json` in
//! the front ends (or the path in [`LICENSES_ENV`]); this library reads no
//! default path.
//!
//! The file holds keys, so everything unusual about it is refused, never
//! repaired silently: a symbolic link, a file open to other users, a
//! change of another user's file, any content but valid licenses. No error repeats
//! content: serde's messages quote values, so only their position is used.
//!
//! Opening, locking and replacing are [`apvm_sites::private_file`]'s: a
//! change is one rename under a lock, so a reader needs no lock and a failed
//! write leaves the old file whole. The next change deletes the temp file a
//! killed one left.
//!
//! Which license is the default is in a second file ([`default`]), kept right
//! by every change of the licenses.

mod access;
mod default;
#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use apvm_sites::private_file::{self, Contexts, FileError, FileKind, FileLock};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{License, LicenseError, refuse_typed_keys};
use access::{Access, Purpose, SystemAccess};

/// The environment variable that points front ends at another license file.
/// See [`env_override`].
pub const LICENSES_ENV: &str = "APVM_LICENSES";

/// The license file's name in a front end's default folder.
pub const LICENSES_FILE_NAME: &str = "licenses.json";

/// The format version of both files that this build reads and writes.
const VERSION: u64 = 1;

/// The largest file read or written.
const MAX_BYTES: usize = 1024 * 1024;

/// What to do about a license file that is not valid.
const REMEDY: &str = "fix it, or delete it and add the licenses again";

/// What the I/O errors of both files say was being done.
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

/// The licenses in one private file. It is refused, never repaired, when it
/// is a symbolic link, open to other users, or holds anything but valid
/// licenses. Only its owner may use it, but root may read it. No error
/// repeats what it holds.
///
/// Holds only the path: every call reads the file again. Calls block: a
/// change waits up to [`LOCK_WAIT`](apvm_sites::private_file::LOCK_WAIT) for
/// another apvm's, so from async code use `spawn_blocking`.
///
/// One license can be the default ([`set_default`](Self::set_default)); its
/// name is in the file `<license file>.default`, under the same rules.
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
/// store.set_default("reseller")?;
/// assert_eq!(store.default_license()?.as_ref().map(License::name), Some("reseller"));
/// store.remove("reseller")?; // the last one: deletes the file, and the default
/// assert!(store.default_license()?.is_none());
/// assert!(store.list()?.is_empty());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseStore {
    path: PathBuf,
}

/// What a change works on.
struct Stored {
    licenses: Vec<License>,
    /// The name of the default license: always one of `licenses`.
    default: Option<String>,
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
        self.list_with(&SystemAccess)
    }

    /// [`list`](Self::list) with replaceable `access`.
    ///
    /// # Errors
    ///
    /// Those of [`list`](Self::list).
    fn list_with(&self, access: &impl Access) -> Result<Vec<License>, LicenseError> {
        self.load(access, Purpose::Read)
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

    /// The license called `name`, for a front end that was given `typed`
    /// beside it: refused when one of these values holds the key of any stored
    /// license, typed in the wrong place. Call it before anything is done with
    /// them or shown.
    ///
    /// # Arguments
    ///
    /// * `name` - The license's name (white space around it is ignored)
    /// * `typed` - Each value as typed, after the name of its argument
    ///   (`--ver`). A path not made absolute: the working directory may hold a
    ///   key in its name
    ///
    /// # Errors
    ///
    /// Those of [`get`](Self::get), then [`LicenseError::KeyTyped`]: a key
    /// counts wherever it is in a value, ASCII case ignored.
    pub fn get_unless_typed(
        &self,
        name: &str,
        typed: &[(&str, impl AsRef<OsStr>)],
    ) -> Result<License, LicenseError> {
        let mut licenses = self.list()?;
        let index = position(&licenses, name)?;
        refuse_typed_keys(&licenses, typed)?;
        Ok(licenses.swap_remove(index))
    }

    /// Whether a change is possible as far as can be told without making
    /// one, for a front end that asks the user for a license first. Creates
    /// nothing and takes no lock.
    ///
    /// It promises that the file, if there is one, is valid and one's own,
    /// and that a new one would not be made in a user's folder by root. A
    /// folder without write permission, a file system without modes, a full
    /// disk or a held lock are found by the change itself, which also checks
    /// all of this again.
    ///
    /// # Errors
    ///
    /// Those [`add`](Self::add) would give, but for `Exists` and `Locked`.
    pub fn check_writable(&self) -> Result<(), LicenseError> {
        self.check_writable_with(&SystemAccess)
    }

    /// Stores `license`, creating the file (`0600` on Unix) and missing
    /// folders (`0700`).
    ///
    /// # Arguments
    ///
    /// * `license` - The license
    /// * `replace` - Whether it may take the place of one of the same name. If
    ///   that is the default, it stays the default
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
    ///   file cannot be made private or would be too large, and when root
    ///   would change a user's file or create one in a user's folder
    ///   (`sudo apvm`), which that user could then not use.
    /// - [`LicenseError::Locked`] when another apvm kept the lock.
    /// - [`LicenseError::Io`].
    pub fn add(&self, license: License, replace: bool) -> Result<bool, LicenseError> {
        self.add_with(license, replace, &SystemAccess)
    }

    /// Removes the license called `name` (white space around it is ignored),
    /// and with the last one the file. The lock file stays. If it was the
    /// default, there is none then.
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
        self.remove_at(|licenses| position(licenses, name))
    }

    /// Removes `license` as [`remove`](Self::remove) does, but only while it
    /// is stored exactly so, email and key included: for a front end that
    /// asked the user about it first. Compared under the lock.
    ///
    /// # Returns
    ///
    /// Whether it was removed. If not, it is gone or was replaced, and
    /// nothing changed.
    ///
    /// # Errors
    ///
    /// Those of [`remove`](Self::remove), but for `NotFound`.
    pub fn remove_unchanged(&self, license: &License) -> Result<bool, LicenseError> {
        was_found(self.remove_at(|licenses| index_of(licenses, |stored| stored == license)))
    }

    /// Puts `new` in the place of `old`, also under another name, but only
    /// while `old` is stored exactly so, email and key included: for a front
    /// end that asked the user for the new values first. Compared under the
    /// lock. If `old` was the default, `new` is.
    ///
    /// # Arguments
    ///
    /// * `old` - The license as it was read
    /// * `new` - What takes its place. Its name may be `old`'s, but not that
    ///   of another license, which is never replaced
    ///
    /// # Returns
    ///
    /// Whether it did. If not, `old` is gone or was changed, and nothing
    /// changed.
    ///
    /// # Errors
    ///
    /// [`LicenseError::Exists`] when `old` is stored and another license has
    /// `new`'s name; otherwise as [`add`](Self::add).
    pub fn update_unchanged(&self, old: &License, new: License) -> Result<bool, LicenseError> {
        let name = new.name.clone();
        was_found(self.edit_at(
            |licenses| index_to_update(licenses, old, &name),
            |licenses, index| licenses[index] = new,
        ))
    }

    /// Removes the license whose index `find` returns.
    ///
    /// # Errors
    ///
    /// Those of [`edit_at`](Self::edit_at).
    fn remove_at(
        &self,
        find: impl Fn(&[License]) -> Result<usize, LicenseError>,
    ) -> Result<License, LicenseError> {
        self.edit_at(find, |licenses, index| licenses.remove(index))
    }

    /// Changes the license whose index `find` returns.
    ///
    /// # Arguments
    ///
    /// * `find` - Called without the lock and again under it, as the licenses
    ///   may have changed in between
    /// * `change` - Removes the license at that index, or puts another there
    ///
    /// # Returns
    ///
    /// What `change` returned.
    ///
    /// # Errors
    ///
    /// `find`'s, or those of [`add`](Self::add).
    fn edit_at<T>(
        &self,
        find: impl Fn(&[License]) -> Result<usize, LicenseError>,
        change: impl FnOnce(&mut Vec<License>, usize) -> T,
    ) -> Result<T, LicenseError> {
        // Without the lock first: with no such license, nothing is created.
        find(&self.list()?)?;
        self.edit(&SystemAccess, |stored| {
            let index = find(&stored.licenses)?;
            Ok(stored.change_at(index, change))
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
        self.edit(access, |stored| {
            let licenses = &mut stored.licenses;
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

    /// Loads the licenses and the default, applies `change` and writes the
    /// result, all under the lock, so that concurrent changes all land.
    ///
    /// A default that names no stored license counts as none, so its file goes
    /// with the change: a license added later must not become the default by
    /// its name. A default's file that cannot be used is left alone
    /// ([`default_to_change`](Self::default_to_change)).
    ///
    /// # Arguments
    ///
    /// * `access` - Who may use the file, and the lock's wait
    /// * `change` - Edits them; its error leaves the files as they were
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
        change: impl FnOnce(&mut Stored) -> Result<T, LicenseError>,
    ) -> Result<T, LicenseError> {
        self.check_writable_with(access)?;
        let _lock = self.lock(access)?;
        let licenses = self.load(access, Purpose::Change)?;
        // A killed apvm may have left a file with keys.
        self.remove_leftovers()?;
        // An unusable one reads as none, before and after: it is not touched.
        let before = self.default_to_change(access)?;
        let default = before.clone().filter(|name| is_stored(&licenses, name));
        let mut stored = Stored { licenses, default };
        let value = change(&mut stored)?;
        self.save_both(before.as_deref(), stored, access)?;
        Ok(value)
    }

    /// Deletes the temp files a killed apvm left of either file. The caller
    /// holds the lock, so no other writer has one now.
    ///
    /// # Errors
    ///
    /// Those of [`default_path`](Self::default_path).
    fn remove_leftovers(&self) -> Result<(), LicenseError> {
        private_file::remove_leftovers(&self.path);
        private_file::remove_leftovers(&self.default_path()?);
        Ok(())
    }

    /// Takes the lock both files are changed under.
    ///
    /// # Errors
    ///
    /// [`LicenseError::Locked`], or [`LicenseError::File`] and
    /// [`LicenseError::Io`] about the lock file.
    fn lock(&self, access: &impl Access) -> Result<FileLock, LicenseError> {
        FileLock::acquire(&self.path, access.lock_wait(), &CONTEXTS)
            .map_err(|error| self.file_error(error))
    }

    /// Writes `stored`. The caller holds the lock.
    ///
    /// The default goes first: a crash before the licenses are written leaves
    /// one that names nothing, which is refused, or none. The other way round
    /// a removed license's name would stay the default. If the licenses cannot
    /// be written, the old default is put back, as far as possible.
    ///
    /// # Arguments
    ///
    /// * `before` - The name the default's file holds now, if it is usable
    ///
    /// # Errors
    ///
    /// Those of [`save`](Self::save), about either file.
    fn save_both(
        &self,
        before: Option<&str>,
        stored: Stored,
        access: &impl Access,
    ) -> Result<(), LicenseError> {
        let default = stored.default.as_deref();
        if default == before {
            return self.save(stored.licenses, access);
        }
        self.save_default(default, access)?;
        self.save(stored.licenses, access).inspect_err(|_| {
            let _ = self.save_default(before, access);
        })
    }

    /// [`check_writable`](Self::check_writable) with replaceable `access`.
    /// Also runs before a change takes the lock: a lock file made by `sudo
    /// apvm` would belong to root, and lock the user out.
    ///
    /// # Errors
    ///
    /// Those of [`check_writable`](Self::check_writable).
    fn check_writable_with(&self, access: &impl Access) -> Result<(), LicenseError> {
        private_file::check_target(&self.path, &CONTEXTS)
            .map_err(|error| self.file_error(error))?;
        if let Some(bytes) = self.read(&self.path, access, Purpose::Change)? {
            return self.parsed(&bytes).map(drop);
        }
        self.refuse_foreign_folder(&self.path, "created", access)
    }

    /// Refuses to leave a file next to `path` when its folder belongs to
    /// another user, who could then not use it (`sudo apvm`).
    ///
    /// # Arguments
    ///
    /// * `path` - The license file or the default's
    /// * `verb` - What would be done to it, for the error (`created`)
    /// * `access` - Whose the folder may be
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`]; [`LicenseError::Io`] when no folder can be
    /// inspected.
    fn refuse_foreign_folder(
        &self,
        path: &Path,
        verb: &str,
        access: &impl Access,
    ) -> Result<(), LicenseError> {
        let foreign = access
            .foreign_folder(path)
            .map_err(|source| io_error(path, CONTEXTS.dir, source))?;
        match foreign {
            Some(folder) => Err(refused_file(
                path,
                format!(
                    "cannot be {verb}: the folder '{}' belongs to another user; \
                     run apvm as that user, or point APVM_LICENSES at a file elsewhere",
                    shown(&folder)
                ),
            )),
            None => Ok(()),
        }
    }

    /// The licenses in the file, sorted by name; none when it is missing.
    ///
    /// # Errors
    ///
    /// Those of [`list`](Self::list).
    fn load(&self, access: &impl Access, purpose: Purpose) -> Result<Vec<License>, LicenseError> {
        match self.read(&self.path, access, purpose)? {
            Some(bytes) => self.parsed(&bytes),
            None => Ok(Vec::new()),
        }
    }

    /// The licenses in the file's `bytes`, sorted by name.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] with the reason of [`parse`].
    fn parsed(&self, bytes: &[u8]) -> Result<Vec<License>, LicenseError> {
        parse(bytes).map_err(|reason| self.refused(reason))
    }

    /// The bytes of the file at `path`, read only once the open file is known
    /// to be private and to be apvm's for `purpose`.
    ///
    /// # Returns
    ///
    /// `None` when the file is missing.
    ///
    /// # Errors
    ///
    /// Those of [`open_private`](Self::open_private), then of [`read_all`].
    fn read(
        &self,
        path: &Path,
        access: &impl Access,
        purpose: Purpose,
    ) -> Result<Option<Vec<u8>>, LicenseError> {
        self.open_private(path, access, purpose)?
            .map(|file| read_all(path, file))
            .transpose()
    }

    /// The open file at `path` (the license file or the default's), unread,
    /// once it is known to be private and to be apvm's for `purpose`.
    ///
    /// # Returns
    ///
    /// `None` when the file is missing.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] when it is a link, no regular file or not
    /// private; [`LicenseError::Io`].
    fn open_private(
        &self,
        path: &Path,
        access: &impl Access,
        purpose: Purpose,
    ) -> Result<Option<File>, LicenseError> {
        let opened = private_file::open(path, &CONTEXTS);
        let Some(file) = opened.map_err(|error| self.file_error(error))? else {
            return Ok(None);
        };
        let refusal = access.refusal(&file, purpose);
        match refusal.map_err(|source| io_error(path, CONTEXTS.read, source))? {
            Some(reason) => Err(refused_file(path, reason)),
            None => Ok(Some(file)),
        }
    }

    /// Replaces the file with `licenses`, or deletes it when there are none.
    /// The caller holds the lock.
    ///
    /// # Errors
    ///
    /// Those of [`write`](Self::write).
    fn save(&self, licenses: Vec<License>, access: &impl Access) -> Result<(), LicenseError> {
        if licenses.is_empty() {
            return private_file::remove(&self.path, &CONTEXTS)
                .map_err(|error| self.file_error(error));
        }
        self.write(&self.path, to_text(licenses), access)
    }

    /// Replaces the file at `path` with a private one that holds `text`. The
    /// caller holds the lock.
    ///
    /// # Arguments
    ///
    /// * `path` - The license file or the default's
    /// * `text` - The new content, or why there is none ([`to_json`])
    /// * `access` - Whether the new file is private
    ///
    /// # Errors
    ///
    /// The file is then as it was: [`LicenseError::File`] when the new one is
    /// not private or would be too large to read again; [`LicenseError::Io`].
    fn write(
        &self,
        path: &Path,
        text: io::Result<String>,
        access: &impl Access,
    ) -> Result<(), LicenseError> {
        let text = text.map_err(|source| io_error(path, CONTEXTS.write, source))?;
        if text.len() > MAX_BYTES {
            return Err(refused_file(path, "would be larger than 1 MiB"));
        }
        let mut private = true;
        let written = private_file::replace(path, &CONTEXTS, |file| {
            // Before the first byte: not every file system has modes and owners.
            private = access.refusal(file, Purpose::Change)?.is_none();
            if !private {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            file.write_all(text.as_bytes())
        });
        if !private {
            return Err(refused_file(
                path,
                "cannot be made private on this file system: \
                 point APVM_LICENSES at a file on another one",
            ));
        }
        written.map_err(|error| self.file_error(error))
    }

    /// [`LicenseError::File`] about the license file.
    fn refused(&self, reason: impl Into<String>) -> LicenseError {
        refused_file(&self.path, reason)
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
            other => io_error(
                &self.path,
                "cannot use the license file",
                io::Error::other(other),
            ),
        }
    }
}

impl Stored {
    /// Changes the license at `index`. If it is the default, the default
    /// follows it to its new name, or is gone with it.
    ///
    /// # Arguments
    ///
    /// * `index` - Where the license is
    /// * `change` - Removes the license at that index, or puts another there
    ///
    /// # Returns
    ///
    /// What `change` returned.
    fn change_at<T>(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut Vec<License>, usize) -> T,
    ) -> T {
        let count = self.licenses.len();
        let is_default = self.default.as_deref() == Some(self.licenses[index].name());
        let value = change(&mut self.licenses, index);
        if is_default {
            // After a removal, another license is at the index.
            let is_there = self.licenses.len() == count;
            self.default = is_there.then(|| self.licenses[index].name.clone());
        }
        value
    }
}

/// [`LicenseError::File`] about the file at `path`.
fn refused_file(path: &Path, reason: impl Into<String>) -> LicenseError {
    LicenseError::File {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// [`LicenseError::Io`] about the file at `path`.
fn io_error(path: &Path, context: &'static str, source: io::Error) -> LicenseError {
    LicenseError::Io {
        context,
        path: path.to_path_buf(),
        source,
    }
}

/// What the open `file` at `path` holds.
///
/// # Errors
///
/// [`LicenseError::File`] when it is larger than [`MAX_BYTES`];
/// [`LicenseError::Io`].
fn read_all(path: &Path, file: File) -> Result<Vec<u8>, LicenseError> {
    let mut bytes = Vec::new();
    // One byte more than allowed tells a larger file.
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| io_error(path, CONTEXTS.read, source))?;
    if bytes.len() > MAX_BYTES {
        return Err(refused_file(path, "is larger than 1 MiB"));
    }
    Ok(bytes)
}

/// Whether one of `licenses` is called `name`.
fn is_stored(licenses: &[License], name: &str) -> bool {
    licenses.iter().any(|license| license.name() == name)
}

/// Where the license called `name` is in `licenses`.
///
/// # Errors
///
/// [`LicenseError::NotFound`], with the names there are.
fn position(licenses: &[License], name: &str) -> Result<usize, LicenseError> {
    let name = name.trim();
    index_of(licenses, |license| license.name() == name)
}

/// Where the license that `is_it` accepts is in `licenses`.
///
/// # Errors
///
/// [`LicenseError::NotFound`], with the names there are.
fn index_of(licenses: &[License], is_it: impl Fn(&License) -> bool) -> Result<usize, LicenseError> {
    licenses
        .iter()
        .position(is_it)
        .ok_or_else(|| LicenseError::NotFound {
            known: licenses.iter().map(|l| l.name().to_string()).collect(),
        })
}

/// Where `old` is in `licenses`, if a license called `new_name` may take its
/// place.
///
/// # Errors
///
/// [`LicenseError::NotFound`] when `old` is not stored exactly so, whoever has
/// the new name; then [`LicenseError::Exists`] when another license has it.
fn index_to_update(
    licenses: &[License],
    old: &License,
    new_name: &str,
) -> Result<usize, LicenseError> {
    let index = index_of(licenses, |stored| stored == old)?;
    // Names are unique, so only a new one can be another license's.
    if new_name != old.name && is_stored(licenses, new_name) {
        return Err(LicenseError::Exists {
            name: new_name.to_string(),
        });
    }
    Ok(index)
}

/// Whether the license to change was there, given the `result` of changing it.
///
/// # Errors
///
/// `result`'s, but for [`LicenseError::NotFound`].
fn was_found<T>(result: Result<T, LicenseError>) -> Result<bool, LicenseError> {
    match result {
        Ok(_) => Ok(true),
        Err(LicenseError::NotFound { .. }) => Ok(false),
        Err(error) => Err(error),
    }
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

/// The part of either file every version has.
#[derive(Deserialize)]
struct VersionOnly {
    version: u64,
}

/// The text of a file holding `licenses`, sorted by name.
///
/// # Errors
///
/// Those of [`to_json`].
fn to_text(mut licenses: Vec<License>) -> io::Result<String> {
    licenses.sort_by(|a, b| a.name.cmp(&b.name));
    let document = Document {
        version: VERSION,
        licenses: licenses.into_iter().map(Entry::from).collect(),
    };
    to_json(&document)
}

/// The text of a file holding `document`.
///
/// # Errors
///
/// Serializing failed; the error does not say how, as it could quote a value.
fn to_json(document: &impl Serialize) -> io::Result<String> {
    serde_json::to_string_pretty(document)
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
    let document: Document = document(bytes, REMEDY)?;
    let mut licenses = Vec::with_capacity(document.licenses.len());
    for (index, entry) in document.licenses.iter().enumerate() {
        let license = validated(entry, &licenses)
            .map_err(|field| invalid(&format!("licenses[{index}].{field}"), REMEDY))?;
        licenses.push(license);
    }
    licenses.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(licenses)
}

/// The document in a file's `bytes`, its values not checked yet.
///
/// # Arguments
///
/// * `bytes` - The file's content
/// * `remedy` - What to do about it when it is not valid
///
/// # Errors
///
/// As [`parse`]; also for a file of a newer apvm.
fn document<T: DeserializeOwned>(bytes: &[u8], remedy: &str) -> Result<T, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("not UTF-8 text", remedy))?;
    // Some Windows editors write a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // First, so that a newer file is not refused for its unknown fields.
    let VersionOnly { version } = from_json(text, remedy)?;
    if version > VERSION {
        // Larger numbers are no version, but may be a key in the wrong field.
        let version = match version {
            ..1000 => format!(" (version {version})"),
            _ => String::new(),
        };
        return Err(format!("was written by a newer apvm{version}: update apvm"));
    }
    if version < VERSION {
        return Err(invalid("version", remedy));
    }
    from_json(text, remedy)
}

/// `text` as a `T`; `remedy` as for [`document`].
///
/// # Errors
///
/// The reason with the position only: serde's message quotes values.
fn from_json<T: DeserializeOwned>(text: &str, remedy: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|error| {
        let (line, column) = (error.line(), error.column());
        invalid(&format!("line {line}, column {column}"), remedy)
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

/// The reason for content that is wrong at `place`, and the `remedy`.
fn invalid(place: &str, remedy: &str) -> String {
    format!("is not valid ({place}): {remedy}")
}

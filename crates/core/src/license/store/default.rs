//! The default license: the name of a stored one, in a small file of its own
//! beside the license file (`licenses.json.default`). Not a field in that one:
//! apvm 3.8.0 refuses fields it does not know, and nobody should have to read
//! the keys to learn that there is no default.
//!
//! The file holds no secret, but it decides where a key goes. So it follows
//! the license file's rules (private, one's own, no link) and is written under
//! the license file's lock.

use std::ffi::OsString;
use std::fs::File;
use std::io::ErrorKind;
use std::path::PathBuf;

use apvm_sites::private_file::{self, FileLock};
use serde::{Deserialize, Serialize};

use super::access::{Access, Purpose, SystemAccess};
use super::{
    CONTEXTS, LicenseStore, VERSION, document, invalid, position, read_all, refused_file, to_json,
};
use crate::license::{License, LicenseError};

/// What the default's file name adds to the license file's.
const DEFAULT_SUFFIX: &str = ".default";

/// What to do about a default's file that is not valid.
const REMEDY: &str = "set the default again with 'apvm license default <NAME>', \
                      or clear it with 'apvm license default --unset'";

/// The default's file. The name may be a key typed in the wrong place, hence
/// no `Debug`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultDocument {
    version: u64,
    name: String,
}

impl LicenseStore {
    /// The default license. The store only keeps the choice: a front end
    /// decides where it counts, and tells the user when it uses it. Nothing in
    /// this library applies it.
    ///
    /// Takes no lock: while another apvm renames or removes the default
    /// license, a call between its two writes can give `DefaultNotStored` once.
    ///
    /// # Returns
    ///
    /// `None` only when nothing is at the default's path.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] when either file is refused,
    /// [`LicenseError::DefaultNotStored`] when no stored license has the
    /// default's name, [`LicenseError::Io`] when either file, or its folder,
    /// cannot be read.
    pub fn default_license(&self) -> Result<Option<License>, LicenseError> {
        self.default_license_with(&SystemAccess, Purpose::Read)
    }

    /// [`default_license`](Self::default_license) as the next change of the
    /// licenses will find it, for a front end that tells what a change does to
    /// the default. Changes nothing itself.
    ///
    /// The two differ for root and a default's file of another user: root may
    /// read that, but its changes of the licenses leave it alone.
    ///
    /// # Returns
    ///
    /// As [`default_license`](Self::default_license). A license returned here
    /// is the default that a rename moves and a removal clears.
    ///
    /// # Errors
    ///
    /// Those of [`default_license`](Self::default_license);
    /// [`LicenseError::File`] also when either file is another user's. But for
    /// `DefaultNotStored`, a change that still succeeds leaves the default's
    /// file as it is.
    pub fn default_license_to_change(&self) -> Result<Option<License>, LicenseError> {
        self.default_license_with(&SystemAccess, Purpose::Change)
    }

    /// Whether something is at the default's path; `false` when that cannot be
    /// told. Reads no file. Only for telling that a default is not used, never
    /// to decide that there is none: that is
    /// [`default_license`](Self::default_license)'s.
    pub fn has_default(&self) -> bool {
        self.default_path()
            .is_ok_and(|path| path.symlink_metadata().is_ok())
    }

    /// Makes the stored license called `name` (white space around it is
    /// ignored) the default. An invalid default's file of one's own is
    /// replaced; the license file is not written.
    ///
    /// The default is a name, not a copy: it follows the license when
    /// [`update_unchanged`](Self::update_unchanged) renames it, and ends when
    /// it is removed. Not so while its file cannot be used (open to others,
    /// say): changes of the licenses leave that alone, so the name in it counts
    /// again once the file is repaired and a license has that name. A front end
    /// should tell when
    /// [`default_license_to_change`](Self::default_license_to_change) fails.
    ///
    /// # Returns
    ///
    /// Whether that changed anything.
    ///
    /// # Errors
    ///
    /// The default is then as it was:
    /// - [`LicenseError::NotFound`], which does not repeat `name`.
    /// - [`LicenseError::File`], [`LicenseError::Locked`] and
    ///   [`LicenseError::Io`] as [`add`](Self::add), about either file.
    pub fn set_default(&self, name: &str) -> Result<bool, LicenseError> {
        self.set_default_with(name, &SystemAccess)
    }

    /// Deletes the default's file, whatever it says. Neither its content nor
    /// the license file is read, so this works when they are broken.
    ///
    /// # Returns
    ///
    /// Whether there was one. If not, nothing is created either.
    ///
    /// # Errors
    ///
    /// The file is then as it was: [`LicenseError::File`] when it is a link, no
    /// regular file, open to other users or another user's, or when root would
    /// leave a lock file in a user's folder; [`LicenseError::Locked`];
    /// [`LicenseError::Io`].
    pub fn clear_default(&self) -> Result<bool, LicenseError> {
        self.clear_default_with(&SystemAccess)
    }

    /// [`default_license`](Self::default_license), or for `Change`
    /// [`default_license_to_change`](Self::default_license_to_change), with
    /// replaceable `access`.
    ///
    /// # Errors
    ///
    /// Those of these two.
    pub(super) fn default_license_with(
        &self,
        access: &impl Access,
        purpose: Purpose,
    ) -> Result<Option<License>, LicenseError> {
        let Some(name) = self.default_name(access, purpose)? else {
            return Ok(None);
        };
        let mut licenses = self.load(access, purpose)?;
        match position(&licenses, &name) {
            Ok(index) => Ok(Some(licenses.swap_remove(index))),
            Err(LicenseError::NotFound { known }) => Err(LicenseError::DefaultNotStored { known }),
            Err(error) => Err(error),
        }
    }

    /// [`set_default`](Self::set_default) with replaceable `access`.
    ///
    /// # Errors
    ///
    /// Those of [`set_default`](Self::set_default).
    pub(super) fn set_default_with(
        &self,
        name: &str,
        access: &impl Access,
    ) -> Result<bool, LicenseError> {
        // Without the lock first: a refusal creates nothing.
        self.check_writable_with(access)?;
        self.look_to_set(name, access)?;
        let _lock = self.lock(access)?;
        let (name, file) = self.look_to_set(name, access)?;
        self.remove_leftovers()?;
        let path = self.default_path()?;
        // The file is known to be one's own and private: what cannot be read
        // of it is its content, which is replaced.
        let now = file.and_then(|file| parse(&read_all(&path, file).ok()?).ok());
        if now.as_ref() == Some(&name) {
            return Ok(false);
        }
        self.save_default(Some(&name), access)?;
        Ok(true)
    }

    /// What [`set_default`](Self::set_default) must find, before it takes the
    /// lock and again under it.
    ///
    /// # Returns
    ///
    /// The name of the license called `name` as it is stored, and the default's
    /// file, unread, if there is one.
    ///
    /// # Errors
    ///
    /// Those of [`set_default`](Self::set_default).
    fn look_to_set(
        &self,
        name: &str,
        access: &impl Access,
    ) -> Result<(String, Option<File>), LicenseError> {
        let mut licenses = self.load(access, Purpose::Change)?;
        let index = position(&licenses, name)?;
        let file = self.open_private(&self.default_path()?, access, Purpose::Change)?;
        Ok((licenses.swap_remove(index).name, file))
    }

    /// [`clear_default`](Self::clear_default) with replaceable `access`.
    ///
    /// # Errors
    ///
    /// Those of [`clear_default`](Self::clear_default).
    pub(super) fn clear_default_with(&self, access: &impl Access) -> Result<bool, LicenseError> {
        let path = self.default_path()?;
        let is_there = || {
            let file = self.open_private(&path, access, Purpose::Change)?;
            Ok::<_, LicenseError>(file.is_some())
        };
        if !is_there()? {
            return Ok(false);
        }
        // Only a new lock file would lock the folder's owner out.
        if !FileLock::file_exists(self.path()) {
            self.refuse_foreign_folder(&path, "deleted", access)?;
        }
        let _lock = self.lock(access)?;
        private_file::remove_leftovers(&path);
        if !is_there()? {
            return Ok(false);
        }
        self.save_default(None, access)?;
        Ok(true)
    }

    /// The name in the default's file, whether or not a license has it.
    ///
    /// # Returns
    ///
    /// `None` when nothing is at the default's path.
    ///
    /// # Errors
    ///
    /// [`LicenseError::File`] when the file is refused, [`LicenseError::Io`]
    /// when it cannot be read.
    pub(super) fn default_name(
        &self,
        access: &impl Access,
        purpose: Purpose,
    ) -> Result<Option<String>, LicenseError> {
        let path = self.default_path()?;
        let Some(bytes) = self.read(&path, access, purpose)? else {
            return Ok(None);
        };
        let name = parse(&bytes).map_err(|reason| refused_file(&path, reason))?;
        Ok(Some(name))
    }

    /// [`default_name`](Self::default_name) for a change of the licenses, which
    /// leaves a default's file that cannot be used alone. The caller holds the
    /// lock.
    ///
    /// # Returns
    ///
    /// `None` also for a file that is refused or that apvm may not open: that
    /// can be another user's, which the user may be unable to repair, and must
    /// not stop the removal of a license.
    ///
    /// # Errors
    ///
    /// [`LicenseError::Io`] when reading failed otherwise. The file may be
    /// good, and the change would leave a wrong default in it.
    pub(super) fn default_to_change(
        &self,
        access: &impl Access,
    ) -> Result<Option<String>, LicenseError> {
        match self.default_name(access, Purpose::Change) {
            Err(LicenseError::File { .. }) => Ok(None),
            Err(LicenseError::Io { source, .. })
                if source.kind() == ErrorKind::PermissionDenied =>
            {
                Ok(None)
            }
            name => name,
        }
    }

    /// Makes `name` the default, or deletes the default's file. The caller
    /// holds the lock.
    ///
    /// # Errors
    ///
    /// Those of [`write`](Self::write); the file is then as it was.
    pub(super) fn save_default(
        &self,
        name: Option<&str>,
        access: &impl Access,
    ) -> Result<(), LicenseError> {
        let path = self.default_path()?;
        let Some(name) = name else {
            return private_file::remove(&path, &CONTEXTS).map_err(|error| self.file_error(error));
        };
        let document = DefaultDocument {
            version: VERSION,
            name: name.to_string(),
        };
        self.write(&path, to_json(&document), access)
    }

    /// The default's file, whether or not it exists.
    ///
    /// # Errors
    ///
    /// [`LicenseError::Io`] when the license file's path names no file.
    pub(super) fn default_path(&self) -> Result<PathBuf, LicenseError> {
        // Before a suffix makes a file name of it.
        private_file::check_path(self.path(), &CONTEXTS).map_err(|error| self.file_error(error))?;
        let mut name = OsString::from(self.path().file_name().unwrap_or_default());
        name.push(DEFAULT_SUFFIX);
        Ok(self.path().with_file_name(name))
    }
}

/// The name in the default's file's `bytes`.
///
/// # Errors
///
/// Why the content is refused: where it is wrong, never what is there.
fn parse(bytes: &[u8]) -> Result<String, String> {
    let document: DefaultDocument = document(bytes, REMEDY)?;
    License::check_name(&document.name).map_err(|_| invalid("name", REMEDY))?;
    Ok(document.name.trim().to_string())
}

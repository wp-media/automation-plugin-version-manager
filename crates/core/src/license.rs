//! WP Rocket licenses: a validated name, email and key, and the file a
//! plugin carries them in.
//!
//! [`LicenseStore`] keeps licenses in a file.
//!
//! The key is a secret. [`License`] has no `Display` and no `Serialize`, its
//! `Debug` (and [`LicenseFile`]'s) hides the key, and no [`LicenseError`]
//! repeats a refused value: it may be a key typed in the wrong place.
//!
//! Which plugin takes a license, and in which file, is up to its builder
//! ([`Builder::license_file`](crate::build::plugins::Builder::license_file));
//! ask through [`ProjectRegistry::license_file`](crate::projects::ProjectRegistry::license_file).

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "called once builds can be licensed")
)]
pub(crate) mod embed;
// For the writer, the filter and the delivery of licensed zips, which come
// later: whoever adds the last missing caller is told to remove this.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "called once licensed zips are written")
)]
pub(crate) mod names;
mod store;
#[cfg(test)]
pub(crate) mod tests;

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

pub use store::{LICENSES_ENV, LICENSES_FILE_NAME, LicenseStore, env_override};

use store::shown;

/// What `Debug` shows instead of a secret.
const HIDDEN: &str = "***";

/// The most characters of a license's name.
const MAX_NAME_LEN: usize = 64;
/// The exact length of a WP Rocket key (its `rocket_valid_key()`).
const KEY_LEN: usize = 8;
/// The most characters of an email address (RFC 5321's path limit).
const MAX_EMAIL_LEN: usize = 254;
/// The most characters before an email's `@` (RFC 5321).
const MAX_EMAIL_LOCAL_LEN: usize = 64;

/// A plugin license under a name of the user's choice. Its values are valid
/// by construction ([`License::new`]) and hold no character special in PHP.
#[derive(Clone, PartialEq, Eq)]
pub struct License {
    name: String,
    email: String,
    key: String,
}

impl License {
    /// A license of these values, surrounding white space removed.
    ///
    /// # Arguments
    ///
    /// * `name` - The user's own label: 1 to 64 of `a-z 0-9 . _ -`, starting
    ///   with a letter or digit, and not containing the key (ASCII case
    ///   ignored), since names are shown everywhere
    /// * `email` - The purchase's address: at most 254 characters, one `@`,
    ///   before it 1 to 64 of `A-Za-z0-9._%+-`, after it two or more
    ///   dot-separated labels of `A-Za-z0-9-`, none empty or with a `-` at
    ///   an end
    /// * `key` - The secret: exactly 8 of `A-Za-z0-9_-`, kept as typed
    ///
    /// # Errors
    ///
    /// [`LicenseError::InvalidName`], [`LicenseError::InvalidEmail`],
    /// [`LicenseError::InvalidKey`] or [`LicenseError::NameHoldsKey`],
    /// checked in this order.
    pub fn new(name: &str, email: &str, key: &str) -> Result<Self, LicenseError> {
        let (name, email, key) = (name.trim(), email.trim(), key.trim());
        Self::check_name(name)?;
        Self::check_email(email)?;
        if !is_key(key) {
            return Err(LicenseError::InvalidKey);
        }
        // Not asked of the email: a key typed there by mistake has no `@`.
        if name.contains(&key.to_ascii_lowercase()) {
            return Err(LicenseError::NameHoldsKey);
        }
        Ok(Self {
            name: name.to_string(),
            email: email.to_string(),
            key: key.to_string(),
        })
    }

    /// Checks a name as [`License::new`] does (white space around it is
    /// ignored), for a front end that has no key yet. That the name does not
    /// contain the key is left to `new`.
    ///
    /// # Errors
    ///
    /// [`LicenseError::InvalidName`].
    pub fn check_name(name: &str) -> Result<(), LicenseError> {
        if is_name(name.trim()) {
            Ok(())
        } else {
            Err(LicenseError::InvalidName)
        }
    }

    /// Checks an email as [`License::new`] does (white space around it is
    /// ignored), for a front end that has no key yet.
    ///
    /// # Errors
    ///
    /// [`LicenseError::InvalidEmail`].
    pub fn check_email(email: &str) -> Result<(), LicenseError> {
        if is_email(email.trim()) {
            Ok(())
        } else {
            Err(LicenseError::InvalidEmail)
        }
    }

    /// The user's label for this license.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The email address the license was bought with.
    pub fn email(&self) -> &str {
        &self.email
    }

    /// The secret itself: only for what must hold it. Never log or print it.
    pub fn expose_key(&self) -> &str {
        &self.key
    }
}

impl fmt::Debug for License {
    /// Everything but the key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("License")
            .field("name", &self.name)
            .field("email", &self.email)
            .field("key", &HIDDEN)
            .finish()
    }
}

/// A file a license adds to a plugin.
pub struct LicenseFile {
    /// Its name in the plugin's root folder.
    pub name: &'static str,
    /// Its text, **which holds the key**: never log or print it.
    pub content: String,
}

impl fmt::Debug for LicenseFile {
    /// Everything but the content.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LicenseFile")
            .field("name", &self.name)
            .field("content", &HIDDEN)
            .finish()
    }
}

/// Why a license is refused, or the stored ones cannot be used. A refused
/// name, email or key is never repeated: it may be a key typed in the wrong
/// place. Nor is anything a broken license file holds.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LicenseError {
    /// The name breaks a rule of [`License::new`].
    #[error(
        "invalid license name: use 1 to 64 lowercase letters, digits, '.', '_' or '-', \
         starting with a letter or digit"
    )]
    InvalidName,

    /// The email breaks a rule of [`License::new`].
    #[error("invalid license email: use a plain address such as name@example.com")]
    InvalidEmail,

    /// The key breaks a rule of [`License::new`].
    #[error(
        "invalid license key: a WP Rocket key has exactly 8 characters \
         (letters, digits, '_' or '-')"
    )]
    InvalidKey,

    /// The name contains the key, probably typed in the wrong place: names
    /// are shown, the key never is.
    #[error("invalid license name: it must not contain the license key")]
    NameHoldsKey,

    /// The project's plugin takes no license.
    #[error("'{project}' takes no license: only wp-rocket does")]
    NotSupported {
        /// The registered project's name.
        project: String,
    },

    /// No stored license has the name asked for.
    #[error("no license has that name ({})", stored_text(known))]
    NotFound {
        /// The names there are, sorted.
        known: Vec<String>,
    },

    /// A license of this name is stored already.
    #[error("a license named '{name}' exists already")]
    Exists {
        /// The name, which is a valid one.
        name: String,
    },

    /// The license file, or its lock file, is refused as it is.
    #[error("license file '{}' {reason}", shown(path))]
    File {
        /// The refused file.
        path: PathBuf,
        /// What is wrong, following the path. Never quotes the content.
        reason: String,
    },

    /// Another apvm held the license file's lock for the whole wait.
    #[error("license file '{}' is locked: another apvm held it for {} s", shown(path), waited.as_secs())]
    Locked {
        /// The license file.
        path: PathBuf,
        /// How long apvm waited.
        waited: Duration,
    },

    /// The license file, its lock file or its folder could not be read,
    /// written or created, or the path names no file.
    #[error("{context} '{}': {source}", shown(path))]
    Io {
        /// What was being done, e.g. `cannot read the license file`.
        context: &'static str,
        /// The file or folder.
        path: PathBuf,
        /// The system's error.
        #[source]
        source: io::Error,
    },
}

impl LicenseError {
    /// The stable code: `invalid_input` for what the user fixes in the
    /// arguments or the license file.
    ///
    /// # Returns
    ///
    /// `None` for [`Locked`](Self::Locked) and [`Io`](Self::Io), which have
    /// no code of their own: the caller uses its fallback (`build_failed` in
    /// a build).
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Locked { .. } | Self::Io { .. } => None,
            _ => Some(apvm_sites::Code::InvalidInput.as_str()),
        }
    }
}

/// What [`LicenseError::NotFound`] says about the `known` names.
fn stored_text(known: &[String]) -> String {
    if known.is_empty() {
        "none is stored; add one with 'apvm license add'".to_string()
    } else {
        format!("stored: {}", known.join(", "))
    }
}

/// Whether `name` is a license name: the same shape as an inventory id.
fn is_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.len() <= MAX_NAME_LEN
        && name.bytes().next().is_some_and(plain)
        && name
            .bytes()
            .all(|b| plain(b) || matches!(b, b'.' | b'_' | b'-'))
}

/// Whether `email` is a plain address (no quoting, no comments, ASCII only).
fn is_email(email: &str) -> bool {
    // A second `@` stays in the domain, whose labels allow none.
    email.len() <= MAX_EMAIL_LEN
        && email
            .split_once('@')
            .is_some_and(|(local, domain)| is_email_local(local) && is_domain(domain))
}

/// Whether `local` may stand before an email's `@`.
fn is_email_local(local: &str) -> bool {
    (1..=MAX_EMAIL_LOCAL_LEN).contains(&local.len())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
}

/// Whether `domain` is two or more dot-separated host name labels.
fn is_domain(domain: &str) -> bool {
    domain.contains('.') && domain.split('.').all(is_domain_label)
}

/// Whether `label` is one label of a host name.
fn is_domain_label(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether `key` has the shape of a WP Rocket key.
fn is_key(key: &str) -> bool {
    key.len() == KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

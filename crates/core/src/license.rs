//! WP Rocket licenses: a validated name, email and key, and the file a
//! plugin carries them in.
//!
//! [`LicenseStore`] keeps licenses in a file, and which one is the default.
//!
//! The key is a secret. [`License`] has no `Display` and no `Serialize`, its
//! `Debug` shows only the name and [`LicenseFile`]'s hides the content, and no
//! [`LicenseError`] repeats a refused value: it may be a key typed in the wrong
//! place.
//!
//! Which plugin takes a license, and in which file, is up to its builder
//! ([`Builder::license_file`](crate::build::plugins::Builder::license_file));
//! ask through [`ProjectRegistry::license_file`](crate::projects::ProjectRegistry::license_file).

pub(crate) mod embed;
pub(crate) mod names;
mod store;
#[cfg(test)]
pub(crate) mod tests;

use std::ffi::OsStr;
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

    /// A valid license with no real values, for asking a builder whether its
    /// plugin takes one. Never written anywhere.
    pub(crate) fn placeholder() -> Self {
        Self {
            name: "placeholder".to_string(),
            email: "placeholder@example.test".to_string(),
            key: "00000000".to_string(),
        }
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
    /// The name alone: requests that carry a license end up in debug
    /// output, where neither the key nor the buyer's address belongs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("License")
            .field("name", &self.name)
            .field("email", &HIDDEN)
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

    /// No stored license has the default's name
    /// ([`LicenseStore::default_license`]), which is not repeated.
    #[error(
        "the default license is not stored any more ({}): set one with \
         'apvm license default <NAME>', or clear it with 'apvm license default --unset'",
        stored_text(known)
    )]
    DefaultNotStored {
        /// The names there are, sorted.
        known: Vec<String>,
    },

    /// A value typed beside a license's name holds a stored key
    /// ([`LicenseStore::get_unless_typed`]). The value is not repeated.
    #[error(
        "{argument} contains a stored license key, which is not repeated here: a license is \
         given by its name, and its key only to 'apvm license add' or 'apvm license edit'. If \
         the value is meant as it is, pass it another way (a commit instead of a branch, a group \
         instead of a site) or rename it"
    )]
    KeyTyped {
        /// The argument, by the front end's name for it (`--ver`).
        argument: String,
    },

    /// A license of this name is stored already.
    #[error("a license named '{name}' exists already")]
    Exists {
        /// The name, which is a valid one.
        name: String,
    },

    /// The license file, its lock file or the default's file is refused as it
    /// is.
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

    /// The license file, its lock file, the default's file or their folder could
    /// not be read, written or created, or the path names no file.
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

/// Refuses values that would show or store the key of one of `licenses`:
/// versions, references and paths are printed, logged and become file names.
///
/// A key counts wherever it is in a value, ASCII case ignored, also when it is
/// a word (`features`) in a value that means just that. Real keys look random,
/// so this is rare, and the error says how to go on; guessing which it is
/// could show a key.
///
/// # Arguments
///
/// * `licenses` - The licenses whose keys must not show
/// * `typed` - Each value as typed, after the name of its argument. Not a path
///   made absolute: a key in the name of the working directory is not typed,
///   and would refuse everything there
///
/// # Errors
///
/// [`LicenseError::KeyTyped`] for the first such value.
fn refuse_typed_keys(
    licenses: &[License],
    typed: &[(&str, impl AsRef<OsStr>)],
) -> Result<(), LicenseError> {
    let holds_key = |value: &OsStr| {
        let value = value.as_encoded_bytes();
        licenses
            .iter()
            .any(|license| contains_ignoring_case(value, license.key.as_bytes()))
    };
    match typed.iter().find(|(_, value)| holds_key(value.as_ref())) {
        Some((argument, _)) => Err(LicenseError::KeyTyped {
            argument: (*argument).to_string(),
        }),
        None => Ok(()),
    }
}

/// Whether `text` contains `part`, which is not empty, ASCII case ignored.
fn contains_ignoring_case(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len())
        .any(|window| window.eq_ignore_ascii_case(part))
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

//! `apvm license default`: show, set or clear the default license; and what
//! the other `license` commands know and tell about it ([`Known`]).
//!
//! The store keeps the default right by itself: it follows a rename and ends
//! with a removal. Here that is only told.

use apvm_core::{License, LicenseError, LicenseStore};
use clap::Args;

use super::{Outcome, failure};
use crate::commands::inventory::{Console, Failure};

/// Kind of the warning about a default license that can't be used, or that
/// was dropped because no license has its name.
const UNUSABLE: &str = "default_license_unusable";

/// Told once a change of the licenses dropped a default that named none.
const DROPPED: &str = "the default license was not stored any more, so there is none now";

/// Where a default license counts, told when one is set. The help of
/// `license default` says the same.
pub const WHERE_IT_COUNTS: &str = "On a terminal, apvm build wp-rocket now puts it into the zip \
     unless you pass --license or --no-license. That zip holds the key: do not share it. A \
     script you start by hand in a terminal may use it too: put --no-license in it. Without a \
     terminal, with the output in a pipe or file (| tee, > file), with --json, in apvm wp \
     install and in Node.js it is never used.";

/// Arguments for `apvm license default`: none to show it. No value parser on
/// the name: clap would quote a refused value.
#[derive(Args, Debug)]
#[command(override_usage = "apvm license default [<NAME> | --unset]")]
pub struct DefaultArgs {
    /// The stored license to make the default ('apvm license list' shows them)
    name: Option<String>,
    /// Have no default license any more
    #[arg(long, conflicts_with = "name")]
    unset: bool,
}

/// `license default`.
///
/// # Arguments
///
/// * `store` - The licenses
/// * `args` - The command's arguments
///
/// # Errors
///
/// To show it, those of [`LicenseStore::default_license`]; to set it, an
/// unknown name (not repeated) and those of [`LicenseStore::set_default`]; to
/// clear it, those of [`LicenseStore::clear_default`].
pub fn default(store: &LicenseStore, args: &DefaultArgs) -> Result<Outcome, Failure> {
    if args.unset {
        let changed = store.clear_default().map_err(failure)?;
        return Ok(Outcome::DefaultCleared { changed });
    }
    let Some(name) = &args.name else {
        let license = store.default_license().map_err(failure)?;
        return Ok(Outcome::DefaultShown(license));
    };
    let license = store.get(name).map_err(failure)?;
    let changed = store.set_default(license.name()).map_err(failure)?;
    Ok(Outcome::DefaultSet { license, changed })
}

/// What a command knows about the default license. A command that changes the
/// licenses reads it right before that, as the change may drop or move it.
pub enum Known {
    /// Its name, or that there is none.
    Certain(Option<String>),
    /// It names no stored license (the error says so), so none is the default.
    /// The next change of the licenses drops it.
    NotStored(LicenseError),
    /// Its file can't be used, for this reason. It may name any license, and
    /// changes of the licenses leave it alone.
    Unusable(LicenseError),
}

impl Known {
    /// What is known about the default of `store`, for a command that only
    /// looks. Its licenses are known to be readable.
    pub fn read(store: &LicenseStore) -> Self {
        Self::from_found(store.default_license())
    }

    /// [`read`](Self::read) for a command that changes the licenses: a file
    /// that root could read, but whose default its change leaves alone, is
    /// [`Unusable`](Self::Unusable).
    pub fn read_to_change(store: &LicenseStore) -> Self {
        Self::from_found(store.default_license_to_change())
    }

    /// What the store's answer means.
    fn from_found(found: Result<Option<License>, LicenseError>) -> Self {
        match found {
            Ok(license) => Self::Certain(license.map(|license| license.name().to_string())),
            Err(error @ LicenseError::DefaultNotStored { .. }) => Self::NotStored(error),
            Err(error) => Self::Unusable(error),
        }
    }

    /// The default license's name; `None` also when that is not known.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Certain(name) => name.as_deref(),
            Self::NotStored(_) | Self::Unusable(_) => None,
        }
    }

    /// Whether the stored `license` is the default. `None`: not known.
    pub fn is(&self, license: &License) -> Option<bool> {
        match self {
            Self::Certain(name) => Some(name.as_deref() == Some(license.name())),
            Self::NotStored(_) => Some(false),
            Self::Unusable(_) => None,
        }
    }

    /// Warn when the default can't be used, for a command that changed nothing.
    ///
    /// # Arguments
    ///
    /// * `console` - Where to warn
    pub fn tell(&self, console: &mut Console<'_>) {
        if let Self::NotStored(error) | Self::Unusable(error) = self {
            let message = format!("the default license cannot be used: {error}");
            console.notice(UNUSABLE, &message);
        }
    }

    /// [`tell`](Self::tell) for a command that has just changed the licenses
    /// of `store`, which drops a default that names none of them.
    ///
    /// # Arguments
    ///
    /// * `store` - The licenses, changed since this was read
    /// * `console` - Where to warn
    pub fn tell_after_change(&self, store: &LicenseStore, console: &mut Console<'_>) {
        match self {
            // While another apvm renames the default license, it names none for
            // a moment: there is one then, and nothing was dropped.
            Self::NotStored(_) if store.has_default() => {}
            Self::NotStored(_) => console.notice(UNUSABLE, DROPPED),
            Self::Certain(_) | Self::Unusable(_) => self.tell(console),
        }
    }
}

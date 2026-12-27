//! The `--json` documents of `apvm license`. None has a field for the key,
//! not even a masked one: there is nothing to forget.

use std::path::Path;

use apvm_core::License;
use serde::Serialize;

/// A license without its key.
#[derive(Serialize)]
struct Entry<'a> {
    /// The user's label for it.
    name: &'a str,
    /// The email address it was bought with.
    email: &'a str,
}

impl<'a> From<&'a License> for Entry<'a> {
    /// All of `license` that may be shown.
    fn from(license: &'a License) -> Self {
        Self {
            name: license.name(),
            email: license.email(),
        }
    }
}

/// The document of `license add`.
#[derive(Serialize)]
pub struct Saved<'a> {
    /// The license stored.
    license: Entry<'a>,
    /// Whether it took the place of one of the same name.
    replaced: bool,
}

impl<'a> Saved<'a> {
    /// The document for `license`, which `replaced` one or not.
    pub fn new(license: &'a License, replaced: bool) -> Self {
        Self {
            license: license.into(),
            replaced,
        }
    }
}

/// The document of `license edit`.
#[derive(Serialize)]
pub struct Edited<'a> {
    /// The license as it is now.
    license: Entry<'a>,
    /// What changed (`name`, `email`, `key`), empty for nothing.
    changed: &'a [&'static str],
    /// Whether it is the default; `null`: not known.
    default: Option<bool>,
}

impl<'a> Edited<'a> {
    /// The document for `license`, of which `changed` is new.
    pub fn new(
        license: &'a License,
        changed: &'a [&'static str],
        is_default: Option<bool>,
    ) -> Self {
        Self {
            license: license.into(),
            changed,
            default: is_default,
        }
    }
}

/// The document of `license list`.
#[derive(Serialize)]
pub struct Listed<'a> {
    /// The license file, which need not exist.
    file: String,
    /// Every license, sorted by name.
    licenses: Vec<Entry<'a>>,
    /// The default license's name; `null`: there is none, or a notice says
    /// that it can't be used.
    default: Option<&'a str>,
}

impl<'a> Listed<'a> {
    /// The document for the `licenses` in `file`, of which the one called
    /// `default` is the default.
    pub fn new(licenses: &'a [License], default: Option<&'a str>, file: &Path) -> Self {
        Self {
            file: file.display().to_string(),
            licenses: licenses.iter().map(Entry::from).collect(),
            default,
        }
    }
}

/// The document of `license show`.
#[derive(Serialize)]
pub struct Shown<'a> {
    /// The license file.
    file: String,
    /// The license.
    license: Entry<'a>,
    /// Whether it is the default; `null`: not known.
    default: Option<bool>,
}

impl<'a> Shown<'a> {
    /// The document for `license`, stored in `file`.
    pub fn new(license: &'a License, is_default: Option<bool>, file: &Path) -> Self {
        Self {
            file: file.display().to_string(),
            license: license.into(),
            default: is_default,
        }
    }
}

/// The document of `license remove`.
#[derive(Serialize)]
pub struct Removed<'a> {
    /// The license that is gone.
    removed: Entry<'a>,
    /// Whether it was the default; `null`: not known.
    was_default: Option<bool>,
}

impl<'a> Removed<'a> {
    /// The document for the removed `license`.
    pub fn new(license: &'a License, was_default: Option<bool>) -> Self {
        Self {
            removed: license.into(),
            was_default,
        }
    }
}

/// The document of `license default`.
#[derive(Serialize)]
pub struct Default<'a> {
    /// The default license; `null`: there is none.
    default: Option<Entry<'a>>,
}

impl<'a> Default<'a> {
    /// The document for the default `license`, or for none.
    pub fn new(license: Option<&'a License>) -> Self {
        Self {
            default: license.map(Entry::from),
        }
    }
}

/// The document of `license default <NAME>` and `--unset`.
#[derive(Serialize)]
pub struct DefaultChange<'a> {
    /// The default license now; `null`: there is none.
    default: Option<Entry<'a>>,
    /// Whether that is new.
    changed: bool,
}

impl<'a> DefaultChange<'a> {
    /// The document for the default `license`, or for none, which `changed`
    /// something or not.
    pub fn new(license: Option<&'a License>, changed: bool) -> Self {
        Self {
            default: license.map(Entry::from),
            changed,
        }
    }
}

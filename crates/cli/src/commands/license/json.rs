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
}

impl<'a> Edited<'a> {
    /// The document for `license`, of which `changed` is new.
    pub fn new(license: &'a License, changed: &'a [&'static str]) -> Self {
        Self {
            license: license.into(),
            changed,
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
}

impl<'a> Listed<'a> {
    /// The document for the `licenses` in `file`.
    pub fn new(licenses: &'a [License], file: &Path) -> Self {
        Self {
            file: file.display().to_string(),
            licenses: licenses.iter().map(Entry::from).collect(),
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
}

impl<'a> Shown<'a> {
    /// The document for `license`, stored in `file`.
    pub fn new(license: &'a License, file: &Path) -> Self {
        Self {
            file: file.display().to_string(),
            license: license.into(),
        }
    }
}

/// The document of `license remove`.
#[derive(Serialize)]
pub struct Removed<'a> {
    /// The license that is gone.
    removed: Entry<'a>,
}

impl<'a> Removed<'a> {
    /// The document for the removed `license`.
    pub fn new(license: &'a License) -> Self {
        Self {
            removed: license.into(),
        }
    }
}

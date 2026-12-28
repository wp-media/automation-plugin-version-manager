//! The archives of a plugin's private libraries, in Composer's cache of the
//! container. Composer looks there before it asks GitHub, which gives it nothing
//! without a token, and the token stays outside.

use std::fs;
use std::path::Path;

use apvm_container::shown::Shown;
use serde_json::Value;
use sha1::{Digest, Sha1};

use super::path_of;
use crate::build::fs::naming;
use crate::build::php::start_of;
use crate::build::plugins::PrivateLibrary;
use crate::error::{Error, Result};
use crate::git::is_full_sha;
use crate::git::private::archive;

/// The most read of a `composer.lock`, whose author may not be trusted. Real
/// ones have less than 1 MiB.
const COMPOSER_LOCK_BYTES: usize = 16 * 1024 * 1024;

/// An archive that a `composer.lock` names.
#[derive(Debug, PartialEq, Eq)]
struct Archive<'a> {
    /// The library.
    library: &'a PrivateLibrary,
    /// The full hash of its commit.
    commit: String,
}

impl Archive<'_> {
    /// Its file below Composer's home: `<package>/<SHA-1 of the address>.zip`,
    /// as Composer's `FileDownloader` names it.
    fn cached(&self) -> String {
        let address = address(self.library, &self.commit);
        let hash = Sha1::digest(address.as_bytes());
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("composer/cache/files/{}/{hash}.zip", self.library.package)
    }
}

/// Where GitHub has the archive of a commit.
fn address(library: &PrivateLibrary, commit: &str) -> String {
    let repo = library.repo;
    format!("https://api.github.com/repos/{repo}/zipball/{commit}")
}

/// Make the archives that the plugin's `composer.lock` names.
///
/// # Arguments
///
/// * `libraries` - The plugin's libraries, already fetched
/// * `plugin` - The plugin's name, for errors
/// * `checkout` - The plugin's folder. Without a `composer.lock` that can be
///   read there is nothing to make
/// * `root` - The folder that stands for `/work`
///
/// # Errors
///
/// [`Error::Build`] when a library does not have its commit; [`Error::Io`] when
/// a folder cannot be made.
pub(super) async fn make(
    libraries: &[PrivateLibrary],
    plugin: &str,
    checkout: &Path,
    root: &Path,
) -> Result<()> {
    let lock = start_of(&checkout.join("composer.lock"), COMPOSER_LOCK_BYTES);
    for wanted in named_in(&lock.unwrap_or_default(), libraries) {
        let file = root.join(wanted.cached());
        let folder = file.parent().unwrap_or(root);
        fs::create_dir_all(folder).map_err(|error| naming("Failed to create", folder, &error))?;
        let copy = root.join(path_of(wanted.library));
        archive(&copy, &wanted.commit, &file)
            .await
            .map_err(|said| not_there(plugin, &wanted, &said))?;
    }
    Ok(())
}

/// The archives of `libraries` that the `composer.lock` with the content `lock`
/// names. One at another address is not among them: Composer would not take it
/// from the cache.
fn named_in<'a>(lock: &[u8], libraries: &'a [PrivateLibrary]) -> Vec<Archive<'a>> {
    let lock: Value = serde_json::from_slice(lock).unwrap_or_default();
    let packages = lock["packages"].as_array().map_or(&[][..], Vec::as_slice);
    let archive = |package: &Value| {
        let library = libraries
            .iter()
            .find(|library| package["name"] == library.package)?;
        let dist = &package["dist"];
        let commit = dist["reference"].as_str().filter(|sha| is_full_sha(sha))?;
        let is_githubs = dist["type"] == "zip" && dist["url"] == address(library, commit).as_str();
        is_githubs.then(|| Archive {
            library,
            commit: commit.to_string(),
        })
    };
    packages.iter().filter_map(archive).collect()
}

/// The error for a commit that a library's copy does not have: code of others
/// gets only some of its branches, and some commits are on none.
///
/// # Arguments
///
/// * `plugin` - The plugin's name
/// * `wanted` - The commit and its library
/// * `said` - Git's words
fn not_there(plugin: &str, wanted: &Archive<'_>, said: &Shown) -> Error {
    Error::Build(format!(
        "{plugin} needs the commit {} of the private repository {} (composer.lock), and no \
         branch or tag that this build gets has it: {said}",
        wanted.commit, wanted.library.repo
    ))
}

#[cfg(test)]
mod tests;

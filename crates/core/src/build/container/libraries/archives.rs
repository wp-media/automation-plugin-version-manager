//! The archives of a plugin's private libraries, in Composer's cache of the
//! container. Composer looks there before it asks GitHub, which gives it nothing
//! without a token, and the token stays outside.

use std::fs;
use std::io::ErrorKind;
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
pub(in super::super) struct Archive<'a> {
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

/// The archives that the plugin's `composer.lock` names, one of each library in
/// it. Asks nobody, so it comes before everything that takes time.
///
/// Without them a build does not work. An archive that is not in its cache
/// Composer asks GitHub for, which refuses, and the image's 2.11.4 does not clone
/// instead. A library without any `dist` it does clone, history and all.
///
/// # Arguments
///
/// * `libraries` - The plugin's libraries
/// * `plugin` - The plugin's name, for errors
/// * `checkout` - The plugin's folder
///
/// # Errors
///
/// [`Error::Build`] when the file cannot be used, or does not name the archive
/// of a library in it. A library that is not in it is not installed.
pub(in super::super) fn named_by<'a>(
    libraries: &'a [PrivateLibrary],
    plugin: &str,
    checkout: &Path,
) -> Result<Vec<Archive<'a>>> {
    let packages = locked(&checkout.join("composer.lock")).map_err(|problem| {
        Error::Build(format!(
            "{plugin} needs its composer.lock for a build in a container, as that names the \
             archives of its private libraries, but {problem}: commit the one that Composer writes"
        ))
    })?;
    let archive = |library| {
        archive_of(library, &packages)
            .map_err(|problem| {
                Error::Build(format!(
                    "{plugin}'s composer.lock {problem}, so a build in a container cannot install \
                     it: update the library with a Composer that has a GitHub token, and commit \
                     composer.lock"
                ))
            })
            .transpose()
    };
    libraries.iter().filter_map(archive).collect()
}

/// The packages that a `composer.lock` has for a build: not those for
/// development.
///
/// # Errors
///
/// What is wrong with the file, as the end of a sentence. Nothing of its content.
fn locked(file: &Path) -> std::result::Result<Vec<Value>, &'static str> {
    let kind = file
        .symlink_metadata()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => "there is none",
            _ => "it cannot be read",
        })?;
    if !kind.is_file() {
        return Err("it is not a regular file");
    }
    let content = start_of(file, COMPOSER_LOCK_BYTES).ok_or("it cannot be read")?;
    let mut lock: Value = serde_json::from_slice(&content).unwrap_or_default();
    match lock.get_mut("packages").map(Value::take) {
        Some(Value::Array(packages)) => Ok(packages),
        _ => Err("it is no list of packages, or larger than 16 MiB"),
    }
}

/// The archive of `library` that the lock file with `packages` names; `None` if
/// the library is not among them.
///
/// # Errors
///
/// What is wrong, as a part of a sentence: it is there twice, which Composer
/// never writes, or its archive is not GitHub's of a commit. Composer would not
/// take another one from its cache.
fn archive_of<'a>(
    library: &'a PrivateLibrary,
    packages: &[Value],
) -> std::result::Result<Option<Archive<'a>>, String> {
    // Composer takes a name in any case
    let is_it = |package: &&Value| {
        let name = package["name"].as_str().unwrap_or_default();
        name.eq_ignore_ascii_case(library.package)
    };
    let mut found = packages.iter().filter(is_it);
    let Some(package) = found.next() else {
        return Ok(None);
    };
    if found.next().is_some() {
        return Err(format!("has {} more than once", library.package));
    }
    let commit = commit_of(&package["dist"], library).ok_or_else(|| {
        format!(
            "does not name GitHub's archive of {} (dist, {})",
            library.package,
            address(library, "<commit>")
        )
    })?;
    Ok(Some(Archive { library, commit }))
}

/// The commit of `library` whose archive at GitHub a package's `dist` names.
fn commit_of(dist: &Value, library: &PrivateLibrary) -> Option<String> {
    let commit = dist["reference"].as_str().filter(|sha| is_full_sha(sha))?;
    let is_githubs = dist["type"] == "zip" && dist["url"] == address(library, commit).as_str();
    // With a checksum Composer compares, and git's archive is another file than
    // GitHub's. GitHub's archives have none in a lock file
    let has_no_checksum = dist["shasum"].as_str().unwrap_or_default().is_empty();
    (is_githubs && has_no_checksum).then(|| commit.to_string())
}

/// Make the archives.
///
/// # Arguments
///
/// * `archives` - Which ([`named_by`])
/// * `plugin` - The plugin's name, for errors
/// * `root` - The folder that stands for `/work`, with the libraries' copies
///
/// # Errors
///
/// [`Error::Build`] when a library does not have its commit; [`Error::Io`] when
/// a folder cannot be made.
pub(super) async fn make(archives: &[Archive<'_>], plugin: &str, root: &Path) -> Result<()> {
    for wanted in archives {
        let file = root.join(wanted.cached());
        let folder = file.parent().unwrap_or(root);
        fs::create_dir_all(folder).map_err(|error| naming("Failed to create", folder, &error))?;
        let copy = root.join(path_of(wanted.library));
        archive(&copy, &wanted.commit, &file)
            .await
            .map_err(|said| not_there(plugin, wanted, &said))?;
    }
    Ok(())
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

//! The private libraries of a plugin ([`Builder::private_libraries`]) for its
//! build in a container: fetched here, with apvm's token, and copied in beside
//! the sources, where git and Composer find them at their usual addresses.
//!
//! ```text
//! /work/composer/cache/files/…  the archives `composer.lock` names ([`archives`])
//! /work/private/<name>.git      the libraries, bare, with history
//! /work/home/.gitconfig         sends git there instead of to github.com
//! ```
//!
//! Composer (`COMPOSER_HOME=/work/composer`) installs the archives, as on a
//! system with a token: no history, none of the files that `.gitattributes`
//! leaves out (`export-ignore`), and no other word in `installed.json`. A
//! `composer.lock` that does not name them ends the build before it starts.
//!
//! The rest is for a Composer that looks for versions again, as BackWPup's gulp
//! tasks make it do: it asks each repository for its branches and tags.
//!
//! No file holds the token or anything of this machine
//! ([`crate::git::private`]).
//!
//! [`Builder::private_libraries`]: crate::build::plugins::Builder::private_libraries

mod archives;

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::WORK;
use crate::build::fs::{naming, private_dir_in};
use crate::build::plugins::PrivateLibrary;
use crate::error::{Error, Result};
use crate::git::private::{FetchError, History, fetch};

pub(super) use archives::{Archive, named_by};

/// Fetch `libraries` into a new folder, laid out as in [`WORK`], and make
/// `archives` of them.
///
/// One after the other: there are few, and small ones, and the first error is
/// always the same one.
///
/// # Arguments
///
/// * `libraries` - The plugin's libraries
/// * `archives` - Those that the plugin wants ([`named_by`])
/// * `plugin` - The plugin's name, for errors
/// * `is_untrusted` - Whether the code that gets them is not trusted. Then it
///   gets the default branches and tags only, as other branches may hold what
///   is not published yet
/// * `token` - apvm's GitHub token
/// * `workspace` - The build's private folder
///
/// # Returns
///
/// The folder, on Unix for its owner only, as the workspace may be one that all
/// can read. Removed on drop.
///
/// # Errors
///
/// [`Error::Build`] when one cannot be fetched, or does not have the commit that
/// the plugin wants; [`Error::Io`] when a file cannot be written.
pub(super) async fn prepare(
    libraries: &[PrivateLibrary],
    archives: &[Archive<'_>],
    plugin: &str,
    is_untrusted: bool,
    token: Option<&str>,
    workspace: &Path,
) -> Result<TempDir> {
    let history = match is_untrusted {
        true => History::DefaultBranchAndTags,
        false => History::All,
    };
    let folder = private_dir_in("private-", workspace)
        .map_err(|error| naming("Failed to create a folder in", workspace, &error))?;
    let root = folder.path();
    for library in libraries {
        let into = root.join(path_of(library));
        fetch(library.repo, history, token, &into)
            .await
            .map_err(|error| not_fetched(plugin, library.repo, &error))?;
    }
    write(&root.join("home/.gitconfig"), &git_config(libraries))?;
    archives::make(archives, plugin, root).await?;
    Ok(folder)
}

/// Write a file and the folder it is in.
///
/// # Errors
///
/// [`Error::Io`], naming the file.
fn write(file: &Path, content: &str) -> Result<()> {
    let folder = file.parent().unwrap_or(file);
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(file, content))
        .map_err(|error| naming("Failed to write", file, &error))?;
    Ok(())
}

/// Where a library is, below [`WORK`].
fn path_of(library: &PrivateLibrary) -> String {
    let name = library.repo.rsplit('/').next().unwrap_or(library.repo);
    format!("private/{name}.git")
}

/// Git's configuration in the container: each library's addresses at
/// github.com stand for its copy.
///
/// Only addresses that end in `.git`, as git compares just how an address
/// starts: `o/lib` would also stand for `o/lib-more`. For a repository of type
/// `vcs` Composer adds the ending itself; one of type `git` must have it.
fn git_config(libraries: &[PrivateLibrary]) -> String {
    const HOSTS: [&str; 3] = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ];
    let section = |library: &PrivateLibrary| {
        let address = |host| format!("\tinsteadOf = {host}{}.git\n", library.repo);
        let addresses = HOSTS.iter().map(address);
        let copy = path_of(library);
        format!("[url \"{WORK}/{copy}\"]\n{}", addresses.collect::<String>())
    };
    libraries.iter().map(section).collect()
}

/// The error for a library that was not fetched.
///
/// # Arguments
///
/// * `plugin` - The plugin's name
/// * `repo` - The library's repository
/// * `error` - Why
fn not_fetched(plugin: &str, repo: &str, error: &FetchError) -> Error {
    let needs = format!("{plugin} needs the private repository {repo}, which");
    Error::Build(match error {
        FetchError::NoAccess(said) => {
            let said = said.iter().map(|said| format!("\n{said}"));
            format!(
                "{needs} apvm's GitHub token cannot read: use a token that can{}",
                said.collect::<String>()
            )
        }
        FetchError::Failed(why) => format!("{needs} could not be fetched: {why}"),
    })
}

#[cfg(test)]
mod tests;

//! The private libraries of a plugin ([`Builder::private_libraries`]) for its
//! build in a container: fetched here, with apvm's token, and copied in beside
//! the sources, where git and Composer find them at their usual addresses.
//!
//! ```text
//! /work/private/<name>.git      the libraries, bare, with history
//! /work/home/.gitconfig         sends git there instead of to github.com
//! /work/composer/config.json    makes Composer clone them (COMPOSER_HOME)
//! ```
//!
//! The plugin's own files do not change by that, but what Composer installs
//! does: a clone also has the files that `.gitattributes` leaves out of an
//! archive (`export-ignore`), and `installed.json` calls it `source`. The
//! builder's commands have to undo that, or both get into the zip.
//!
//! No file holds the token or anything of this machine
//! ([`crate::git::private`]).
//!
//! [`Builder::private_libraries`]: crate::build::plugins::Builder::private_libraries

use std::fs;
use std::path::Path;

use serde_json::json;
use tempfile::TempDir;

use super::WORK;
use crate::build::fs::naming;
use crate::build::plugins::PrivateLibrary;
use crate::error::{Error, Result};
use crate::git::private::{FetchError, History, fetch};

/// Fetch `libraries` into a new folder, laid out as in [`WORK`].
///
/// One after the other: there are few, and small ones, and the first error is
/// always the same one.
///
/// # Arguments
///
/// * `libraries` - The plugin's libraries
/// * `plugin` - The plugin's name, for errors
/// * `is_untrusted` - Whether the code that gets them is not trusted. Then it
///   gets the default branches and tags only, as other branches may hold what
///   is not published yet
/// * `token` - apvm's GitHub token
/// * `workspace` - The build's private folder
///
/// # Returns
///
/// The folder, removed on drop.
///
/// # Errors
///
/// [`Error::Build`] when one cannot be fetched; [`Error::Io`] when a file
/// cannot be written.
pub(super) async fn prepare(
    libraries: &[PrivateLibrary],
    plugin: &str,
    is_untrusted: bool,
    token: Option<&str>,
    workspace: &Path,
) -> Result<TempDir> {
    let history = match is_untrusted {
        true => History::DefaultBranchAndTags,
        false => History::All,
    };
    let folder = tempfile::Builder::new()
        .prefix("private-")
        .tempdir_in(workspace)
        .map_err(|error| naming("Failed to create a folder in", workspace, &error))?;
    let root = folder.path();
    for library in libraries {
        let into = root.join(path_of(library));
        fetch(library.repo, history, token, &into)
            .await
            .map_err(|error| not_fetched(plugin, library.repo, &error))?;
    }
    for (name, content) in [
        ("home/.gitconfig", git_config(libraries)),
        ("composer/config.json", composer_config(libraries)),
    ] {
        write(&root.join(name), &content)?;
    }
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

/// Composer's own configuration in the container. The libraries are cloned:
/// as an archive (`dist`), Composer would ask GitHub for them.
///
/// Put together by hand, as `serde_json` sorts the names, and Composer takes
/// the first pattern that fits: `*` must be the last one. What the plugin's
/// `composer.json` prefers is added after ours, but replaces it for a package
/// that it names exactly.
fn composer_config(libraries: &[PrivateLibrary]) -> String {
    let clone = |library: &PrivateLibrary| format!("{}:\"source\",", json!(library.package));
    let clones: String = libraries.iter().map(clone).collect();
    format!("{{\"config\":{{\"preferred-install\":{{{clones}\"*\":\"dist\"}}}}}}\n")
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

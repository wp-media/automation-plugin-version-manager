//! The temporary clone a local build runs in, made from a [`LocalRepo`].
//!
//! `git clone --no-hardlinks` copies the object store (plan V6: commits
//! reachable only from a detached `HEAD` or a linked worktree are copied
//! too). Without `--no-hardlinks`, git hardlinks the source's object files
//! into the clone, so a build script writing to them would change the
//! user's repository. `--no-checkout` skips checking out the source's
//! `HEAD`: [`LocalRepo::check_out_in`] checks out the commit to build.
//!
//! A partial (blobless/treeless) source lacks objects; a checkout of such a
//! commit would silently leave files out (git 2.53 deletes them and exits
//! 0), so the commit's objects are listed first and any missing one is an
//! [`Error::LocalRepo`] with the remedy.

use std::path::Path;

use super::{LocalRepo, git_in, local_error, source_git};
use crate::commands::trust::is_full_sha;
use crate::git::Repository;
use crate::{Error, Result};
use apvm_sites::printable;

/// The remedy for a source repository that lacks objects of the commit.
const PARTIAL_CLONE_HINT: &str = "it is probably a partial clone; run `git fetch --refetch` or \
                                  use a full clone";

/// The first character of a missing object in
/// `rev-list --missing=print` output.
const MISSING_MARK: char = '?';

impl LocalRepo {
    /// Clones this repository into `dest` with `git clone --no-hardlinks
    /// --no-checkout -- <root> <dest>`, without a token and without
    /// fetching missing objects (`GIT_NO_LAZY_FETCH=1`). The repository is
    /// only read.
    ///
    /// # Arguments
    /// * `dest` - A path that does not exist yet, with an existing parent;
    ///   made absolute first (git runs in that parent).
    ///
    /// # Returns
    /// The clone, with no work tree checked out yet.
    ///
    /// # Errors
    /// [`Error::Git`] when `dest` has no parent, git cannot be started, or
    /// the clone exits non-zero (its stderr included, escaped);
    /// [`Error::Io`] when `dest` cannot be made absolute.
    pub async fn clone_into(&self, dest: &Path) -> Result<Repository> {
        let dest = std::path::absolute(dest)?;
        let parent = dest
            .parent()
            .ok_or_else(|| Error::Git(format!("cannot clone into '{}'", shown(&dest))))?;
        tracing::debug!(
            "Cloning local repository '{}' into '{}'",
            shown(&self.root),
            shown(&dest)
        );
        // `--`: the root is absolute (`open` checks it), so it can never be
        // read as an option or an scp-style `host:path` anyway.
        let mut cmd = source_git(parent);
        cmd.args(["clone", "--quiet", "--no-hardlinks", "--no-checkout", "--"])
            .arg(&self.root)
            .arg(&dest);
        let out = crate::process::output(&mut cmd)
            .await
            .map_err(|e| Error::Git(format!("Failed to execute git clone: {e}")))?;
        if !out.status.success() {
            return Err(Error::Git(format!(
                "git clone of local repository '{}' failed: {}",
                shown(&self.root),
                printable(String::from_utf8_lossy(&out.stderr).trim())
            )));
        }
        Repository::open(&dest)
    }

    /// Checks out commit `sha` detached in `clone` (made by
    /// [`clone_into`](Self::clone_into)) and verifies HEAD, after checking
    /// that the clone holds every object of the commit's tree.
    ///
    /// # Arguments
    /// * `clone` - The temporary clone.
    /// * `sha` - The full commit SHA to build.
    ///
    /// # Errors
    /// * [`Error::LocalRepo`] - objects of the commit are missing (a partial
    ///   clone), naming this repository and the remedy.
    /// * [`Error::Git`] - `sha` is not a full SHA, a git command fails, or
    ///   HEAD is not `sha` afterwards.
    pub async fn check_out_in(&self, clone: &Repository, sha: &str) -> Result<()> {
        self.ensure_complete(clone, sha).await?;
        clone.checkout_detached(sha).await?;
        clone.verify_head(sha).await
    }

    /// Fails unless `clone` holds commit `sha` and every tree and blob it
    /// references (`rev-list --objects --no-walk --missing=print`, local
    /// objects only).
    ///
    /// # Errors
    /// As [`check_out_in`](Self::check_out_in), minus the checkout.
    async fn ensure_complete(&self, clone: &Repository, sha: &str) -> Result<()> {
        if !is_full_sha(sha) {
            return Err(Error::Git(format!(
                "'{}' is not a full commit SHA",
                printable(sha)
            )));
        }
        let args = ["rev-list", "--objects", "--no-walk", "--missing=print", sha];
        let out = git_in(clone.path(), &args).await?;
        if !out.status.success() {
            return Err(Error::Git(format!(
                "git rev-list of commit {} failed: {}",
                short(sha),
                printable(String::from_utf8_lossy(&out.stderr).trim())
            )));
        }
        let missing = count_missing(&String::from_utf8_lossy(&out.stdout));
        if missing == 0 {
            return Ok(());
        }
        Err(local_error(
            &self.root,
            format!(
                "lacks {missing} object(s) of commit {}: {PARTIAL_CLONE_HINT}",
                short(sha)
            ),
        ))
    }
}

/// The number of missing objects in `rev-list --missing=print` output
/// (lines starting with [`MISSING_MARK`]).
fn count_missing(stdout: &str) -> usize {
    stdout
        .lines()
        .filter(|line| line.starts_with(MISSING_MARK))
        .count()
}

/// The first 7 characters of `sha` (the whole value when shorter).
fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// `path` for messages, control characters escaped.
fn shown(path: &Path) -> String {
    printable(&path.to_string_lossy())
}

#[cfg(test)]
mod tests;

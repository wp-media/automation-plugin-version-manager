//! The temporary clone a local build runs in, made from a [`LocalRepo`].
//!
//! `git clone --no-hardlinks --dissociate` copies the object store (plan
//! V6: commits reachable only from a detached `HEAD` or a linked worktree
//! are copied too) and leaves no link back to it: without
//! `--no-hardlinks` git hardlinks the source's object files into the
//! clone, and without `--dissociate` a source made with
//! `--shared`/`--reference` passes on its `objects/info/alternates`, so a
//! build script writing to those objects would change the user's (or the
//! reference's) store. The clone's `origin` (the user's path) is removed,
//! so nothing in it can `git push` into the user's repository.
//! `--no-checkout` skips checking out the source's `HEAD`:
//! [`LocalRepo::check_out_in`] checks out the commit to build.
//!
//! A source can lack objects of the commit: a partial (blobless/treeless)
//! clone has no blobs, and from a shallow source git clones through its
//! transport, which copies only what the branches, tags and `HEAD` reach.
//! A checkout of an incomplete commit would silently leave files out (git
//! 2.53 deletes them and exits 0), so the commit's objects are listed
//! first and anything missing is an [`Error::LocalRepo`] with the remedy.

use std::path::Path;

use super::{LocalRepo, git_at, git_in, local_error, source_git};
use crate::commands::trust::is_full_sha;
use crate::git::Repository;
use crate::{Error, Result};
use apvm_sites::printable;

/// The remedy when a (non-shallow) source lacks objects of the commit.
const PARTIAL_CLONE_HINT: &str = "it is probably a partial clone; run `git fetch --refetch` or \
                                  use a full clone";

/// The remedy when a shallow source's clone lacks the commit or its
/// objects.
const SHALLOW_HINT: &str = "the repository is shallow, so its clone gets only what its \
                            branches, tags and HEAD reach; build a branch or tag, or run \
                            `git fetch --unshallow`";

/// The first character of a missing object in
/// `rev-list --missing=print` output.
const MISSING_MARK: char = '?';

impl LocalRepo {
    /// Clones this repository into `dest` with `git clone --no-hardlinks
    /// --dissociate --no-checkout -- <root> <dest>`, without a token and
    /// without fetching missing objects (`GIT_NO_LAZY_FETCH=1`), then
    /// removes the clone's `origin`. The repository is only read.
    ///
    /// # Arguments
    /// * `dest` - A path that does not exist yet, with an existing parent;
    ///   made absolute first (git runs in that parent).
    ///
    /// # Returns
    /// The clone, with no work tree checked out yet and no remote.
    ///
    /// # Errors
    /// [`Error::Git`] when `dest` has no parent, git cannot be started, or
    /// the clone or the remote removal exits non-zero (stderr included,
    /// escaped); [`Error::Io`] when `dest` cannot be made absolute.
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
        cmd.args(CLONE_ARGS).arg(&self.root).arg(&dest);
        let what = format!("git clone of local repository '{}'", shown(&self.root));
        run(&mut cmd, &what).await?;
        // Also drops every `branch.*.remote` pointing at it.
        let mut remove = git_at(&dest);
        remove.args(["remote", "remove", "origin"]);
        run(&mut remove, "git remote remove origin in the clone").await?;
        Repository::open(&dest)
    }

    /// Checks out commit `sha` detached in `clone` (made by
    /// [`clone_into`](Self::clone_into)) and verifies HEAD, after checking
    /// that the clone holds the commit and every object of its tree.
    ///
    /// # Arguments
    /// * `clone` - The temporary clone.
    /// * `sha` - The full commit SHA to build.
    ///
    /// # Errors
    /// * [`Error::LocalRepo`] - the commit or objects of it are missing (a
    ///   partial or shallow source), naming this repository and the remedy.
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
        if !clone.has_commit(sha).await? {
            return Err(self
                .incomplete(&format!("lacks commit {}", short(sha)))
                .await);
        }
        let missing = missing_objects(clone, sha).await?;
        if missing == 0 {
            return Ok(());
        }
        let what = format!("lacks {missing} object(s) of commit {}", short(sha));
        Err(self.incomplete(&what).await)
    }

    /// [`Error::LocalRepo`] for a clone that `what` (lacks …), with the
    /// remedy for a shallow source or else for a partial clone; a failure to
    /// tell which is returned instead.
    async fn incomplete(&self, what: &str) -> Error {
        let hint = match self.is_shallow().await {
            Ok(true) => SHALLOW_HINT,
            Ok(false) => PARTIAL_CLONE_HINT,
            Err(e) => return e,
        };
        local_error(&self.root, format!("{what}: {hint}"))
    }

    /// Whether this repository is shallow
    /// (`rev-parse --is-shallow-repository`, read-only).
    ///
    /// # Errors
    /// [`Error::Git`] when git fails or answers neither `true` nor `false`.
    async fn is_shallow(&self) -> Result<bool> {
        let out = git_in(&self.root, &["rev-parse", "--is-shallow-repository"]).await?;
        match String::from_utf8_lossy(&out.stdout).trim() {
            "true" if out.status.success() => Ok(true),
            "false" if out.status.success() => Ok(false),
            _ => Err(Error::Git(format!(
                "git rev-parse --is-shallow-repository failed in local repository '{}': {}",
                shown(&self.root),
                printable(String::from_utf8_lossy(&out.stderr).trim())
            ))),
        }
    }
}

/// `git clone` arguments before the source and destination.
const CLONE_ARGS: [&str; 6] = [
    "clone",
    "--quiet",
    "--no-hardlinks",
    "--dissociate",
    "--no-checkout",
    "--",
];

/// Runs `cmd`, described as `what` in errors.
///
/// # Errors
/// [`Error::Git`] when it can't be started or exits non-zero (stderr
/// included, escaped).
async fn run(cmd: &mut tokio::process::Command, what: &str) -> Result<()> {
    let out = crate::process::output(cmd)
        .await
        .map_err(|e| Error::Git(format!("Failed to execute {what}: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    Err(Error::Git(format!(
        "{what} failed: {}",
        printable(String::from_utf8_lossy(&out.stderr).trim())
    )))
}

/// The number of objects of commit `sha` (present in `clone`) that are
/// missing from it.
///
/// # Errors
/// [`Error::Git`] when `git rev-list` fails.
async fn missing_objects(clone: &Repository, sha: &str) -> Result<usize> {
    let args = ["rev-list", "--objects", "--no-walk", "--missing=print", sha];
    let out = git_in(clone.path(), &args).await?;
    if !out.status.success() {
        return Err(Error::Git(format!(
            "git rev-list of commit {} failed: {}",
            short(sha),
            printable(String::from_utf8_lossy(&out.stderr).trim())
        )));
    }
    Ok(count_missing(&String::from_utf8_lossy(&out.stdout)))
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

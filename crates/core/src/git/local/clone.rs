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
//! transport, which copies only what the branches, tags and `HEAD` reach
//! (and, from a source that is also partial, fails on blobs it never
//! fetched).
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

/// The remedy when the source is both shallow and a partial clone.
const SHALLOW_PARTIAL_HINT: &str = "the repository is shallow and a partial clone, so its \
                                    clone gets only what its branches, tags and HEAD reach, \
                                    without the blobs it never fetched; run \
                                    `git fetch --unshallow` and `git fetch --refetch`, or use \
                                    a full clone";

/// The first character of a missing object in
/// `rev-list --missing=print` output.
const MISSING_MARK: char = '?';

impl LocalRepo {
    /// Clones this repository into `dest` with `git -c
    /// clone.rejectShallow=false clone --config core.autocrlf=false
    /// --config core.eol=lf --config core.attributesFile= --no-hardlinks
    /// --dissociate --no-checkout --origin origin -- <root> <dest>` (why
    /// each: `CLONE_ARGS`),
    /// without a token and without fetching missing objects
    /// (`GIT_NO_LAZY_FETCH=1`), then removes the clone's `origin`. The
    /// repository is only read.
    ///
    /// # Arguments
    /// * `dest` - A path that does not exist yet, with an existing parent;
    ///   made absolute first (git runs in that parent).
    ///
    /// # Returns
    /// The clone, with no work tree checked out yet and no remote.
    ///
    /// # Errors
    /// * [`Error::LocalRepo`] - the clone failed and the source is shallow
    ///   and a partial clone (the likely cause), with the remedy if git
    ///   reports missing objects.
    /// * [`Error::Git`] - `dest` has no parent, git cannot be started, or
    ///   the clone (otherwise) or the remote removal exits non-zero (stderr
    ///   included, escaped).
    /// * [`Error::Io`] - `dest` cannot be made absolute.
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
        let out = output_of(&mut cmd, &what).await?;
        if !out.status.success() {
            return Err(self.clone_failure(&what, &stderr_of(&out)).await);
        }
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
    /// remedy for a shallow, a shallow partial or else a partial source
    /// ([`missing_hint`](Self::missing_hint)); a failure to tell which is
    /// returned instead.
    async fn incomplete(&self, what: &str) -> Error {
        match self.missing_hint().await {
            Ok(hint) => local_error(&self.root, format!("{what}: {hint}")),
            Err(e) => e,
        }
    }

    /// The error for a failed `git clone` (`what`, with its escaped
    /// `stderr`): [`Error::LocalRepo`] with [`SHALLOW_PARTIAL_HINT`],
    /// worded as the likely cause only when git reports missing objects,
    /// when the source is shallow and a partial clone, the one case
    /// partiality makes the clone fail (the transport git uses for a shallow
    /// source can't send blobs it never fetched), as the failure may still
    /// be unrelated (e.g. a full disk); otherwise, or when that can't be
    /// told, the plain [`Error::Git`].
    async fn clone_failure(&self, what: &str, stderr: &str) -> Error {
        if self.is_shallow_and_partial().await {
            let reason = format!(
                "could not be cloned: {stderr}; if that reports missing objects: \
                 {SHALLOW_PARTIAL_HINT}"
            );
            return local_error(&self.root, reason);
        }
        Error::Git(format!("{what} failed: {stderr}"))
    }

    /// Whether this repository is shallow and a partial clone; `false` when
    /// either check fails (only a hint depends on it).
    async fn is_shallow_and_partial(&self) -> bool {
        matches!(self.is_shallow().await, Ok(true)) && matches!(self.is_partial().await, Ok(true))
    }

    /// The remedy for missing objects: shallow and/or partial source, or
    /// (neither detected) probably a partial clone.
    ///
    /// # Errors
    /// [`Error::Git`] when either check fails.
    async fn missing_hint(&self) -> Result<&'static str> {
        Ok(match (self.is_shallow().await?, self.is_partial().await?) {
            (true, true) => SHALLOW_PARTIAL_HINT,
            (true, false) => SHALLOW_HINT,
            (false, _) => PARTIAL_CLONE_HINT,
        })
    }

    /// Whether this repository is a partial clone: `extensions.partialClone`
    /// set or any `remote.<name>.promisor` true (read-only `git config`).
    ///
    /// # Errors
    /// [`Error::Git`] when `git config` fails other than "not set".
    async fn is_partial(&self) -> Result<bool> {
        let extension = git_in(&self.root, &["config", "--get", "extensions.partialClone"]).await?;
        if config_found(&extension, "extensions.partialClone")? {
            return Ok(true);
        }
        let args = [
            "config",
            "--bool",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ];
        let promisors = git_in(&self.root, &args).await?;
        if !config_found(&promisors, "remote.*.promisor")? {
            return Ok(false);
        }
        Ok(String::from_utf8_lossy(&promisors.stdout)
            .lines()
            .any(|line| line.ends_with(" true")))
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
///
/// `-c clone.rejectShallow=false` overrides a user's `true`, which would
/// refuse every shallow source; it is a config key rather than
/// `--no-reject-shallow` because a git without that option rejects it,
/// while an unknown `-c` key is ignored. `--origin origin` overrides a
/// user's `clone.defaultRemoteName`, so the remote to remove is always
/// `origin`. `--config core.autocrlf=false`, `--config core.eol=lf` and
/// `--config core.attributesFile=` (empty: no global attributes file, not
/// even the default `$XDG_CONFIG_HOME/git/attributes`; portable, unlike
/// `/dev/null`; the system `$(prefix)/etc/gitattributes` and
/// `$GIT_DIR/info/attributes` are still read) are written into the clone's
/// config, so a user's global `autocrlf=true`, `eol=crlf` (for
/// `text`/`text=auto` paths) or attributes such as `* text eol=crlf` can't
/// check text out with CRLF, which breaks shell build scripts and changes
/// the artifact; a repository's committed `.gitattributes` `eol=` rules
/// still apply (an uncommitted one doesn't: `git apply` writes the patch
/// with the clone's committed attributes).
/// The uncommitted patch matches, as `git diff-index` emits it in the
/// committed (normalized) form.
const CLONE_ARGS: [&str; 16] = [
    "-c",
    "clone.rejectShallow=false",
    "clone",
    "--quiet",
    "--config",
    "core.autocrlf=false",
    "--config",
    "core.eol=lf",
    "--config",
    "core.attributesFile=",
    "--no-hardlinks",
    "--dissociate",
    "--no-checkout",
    "--origin",
    "origin",
    "--",
];

/// Whether a `git config --get…` found a value (exit 0) or none (exit 1).
///
/// # Errors
/// [`Error::Git`] for any other exit, naming `key`.
fn config_found(out: &std::process::Output, key: &str) -> Result<bool> {
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Git(format!(
            "git config {key} failed: {}",
            printable(String::from_utf8_lossy(&out.stderr).trim())
        ))),
    }
}

/// Runs `cmd`, described as `what` in errors.
///
/// # Errors
/// [`Error::Git`] when it can't be started or exits non-zero (stderr
/// included, escaped).
async fn run(cmd: &mut tokio::process::Command, what: &str) -> Result<()> {
    let out = output_of(cmd, what).await?;
    if out.status.success() {
        return Ok(());
    }
    Err(Error::Git(format!("{what} failed: {}", stderr_of(&out))))
}

/// The output of `cmd`, described as `what` in errors, whatever its exit
/// status.
///
/// # Errors
/// [`Error::Git`] when it can't be started.
async fn output_of(cmd: &mut tokio::process::Command, what: &str) -> Result<std::process::Output> {
    crate::process::output(cmd)
        .await
        .map_err(|e| Error::Git(format!("Failed to execute {what}: {e}")))
}

/// `out`'s stderr, trimmed and escaped for messages.
fn stderr_of(out: &std::process::Output) -> String {
    printable(String::from_utf8_lossy(&out.stderr).trim())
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

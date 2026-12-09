//! Git repository operations.
//!
//! Uses the system `git` command for maximum compatibility with existing
//! authentication methods (SSH keys, credential helpers, etc.). The
//! token-authenticated operations bypass credential helpers and pass the token
//! only through the git command's environment (see `git::auth`).

use std::path::{Path, PathBuf};

use super::auth::TokenAuth;
use crate::error::{Error, Result};

/// A Git repository wrapper.
///
/// This uses the system `git` CLI for operations, which provides:
/// - Automatic SSH key usage
/// - Credential helper integration (macOS Keychain, etc.)
/// - GitHub CLI authentication support
/// - Maximum compatibility across environments
pub struct Repository {
    path: PathBuf,
}

impl Repository {
    /// Open an existing repository at the given path.
    pub fn open(path: &Path) -> Result<Self> {
        if !path.join(".git").exists() {
            return Err(Error::RepositoryNotFound(path.to_path_buf()));
        }

        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    /// Clone a repository from a URL to the given path.
    ///
    /// This uses the system `git` command, which automatically handles:
    /// - SSH keys (`~/.ssh/id_rsa`, `id_ed25519`, etc.)
    /// - Git credential helpers (macOS Keychain, Windows Credential Manager)
    /// - GitHub CLI authentication (`gh auth`)
    /// - Environment variables (`GIT_SSH_COMMAND`, etc.)
    ///
    /// # Arguments
    ///
    /// * `url` - Repository URL (HTTPS or SSH)
    /// * `path` - Local path to clone into
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Public repo - no auth needed
    /// Repository::clone("https://github.com/rust-lang/rust.git", &path).await?;
    ///
    /// // Private repo with SSH key configured
    /// Repository::clone("git@github.com:org/private-repo.git", &path).await?;
    /// ```
    pub async fn clone(url: &str, path: &Path) -> Result<Self> {
        tracing::info!("Cloning {} into {}", url, path.display());
        Self::run_clone(url, path, None).await
    }

    /// Clone a repository with explicit token authentication.
    ///
    /// Use this for private repositories when you have a GitHub token. The
    /// token reaches git only through the clone command's environment, as an
    /// auth header for the URL's host with redirects refused (see `git::auth`).
    ///
    /// # Arguments
    ///
    /// * `url` - Repository HTTPS URL (must start with `https://`)
    /// * `token` - GitHub Personal Access Token or App token
    /// * `path` - Local path to clone into
    ///
    /// # Security
    ///
    /// - The token is never in a URL, a command argument or a file: the
    ///   remote URL stored in the clone is `url` as given
    /// - Credential helpers are disabled for the clone, so none stores it
    /// - The token is redacted from error messages
    ///
    /// # Errors
    ///
    /// [`Error::Git`] for a non-HTTPS `url` (nothing run) or a failed clone.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let token = std::env::var("GITHUB_TOKEN")?;
    /// Repository::clone_with_token(
    ///     "https://github.com/org/private-repo.git",
    ///     &token,
    ///     &path
    /// ).await?;
    /// ```
    pub async fn clone_with_token(url: &str, token: &str, path: &Path) -> Result<Self> {
        if !url.starts_with("https://") {
            return Err(Error::Git(
                "Token authentication requires HTTPS URL (not SSH)".to_string(),
            ));
        }
        let auth = TokenAuth::for_https_url(url, token).await?;

        tracing::info!("Cloning {} into {} (with token auth)", url, path.display());
        Self::run_clone(url, path, Some(&auth))
            .await
            .map_err(|e| auth.redact_error(e))
    }

    /// Run `git clone` of `url` into `path`, authenticated by `auth` when
    /// given, pinning what a user's global git config would otherwise change:
    ///
    /// * `--origin origin`: `clone.defaultRemoteName` would rename the remote,
    ///   and every later step (fetch, pull, token lookup,
    ///   `refs/remotes/origin/…`) uses `origin`.
    /// * `core.autocrlf=false` and `core.eol=lf` (stored in the clone, so
    ///   later checkouts keep them): `autocrlf=true` (Git for Windows'
    ///   default) checks every text file out with CRLF, and `eol=crlf` does
    ///   so for `text=auto` files. CRLF breaks shell build scripts and makes
    ///   one commit's artifacts differ by machine, poisoning the shared cache.
    ///   A repository's own `eol` attributes still apply. `core.safecrlf` is
    ///   left alone: it only checks conversions when files are added.
    /// * `core.attributesFile=` (empty: no global attributes file, on every
    ///   platform, unlike `/dev/null`): a global `* text eol=crlf`, from
    ///   `core.attributesFile` or the default `$XDG_CONFIG_HOME/git/attributes`,
    ///   overrides both pins above, so that file is ignored in the clone.
    ///   The system attributes file and `$GIT_DIR/info/attributes` still
    ///   apply (stock git's system file only sets diff drivers).
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when git cannot be started or the clone fails (its
    /// stderr is included, unredacted).
    async fn run_clone(url: &str, path: &Path, auth: Option<&TokenAuth>) -> Result<Self> {
        Self::run_clone_as(url, path, auth, CloneTree::CheckedOut).await
    }

    /// Clone `url` into `path` without checking anything out: no file of
    /// any commit reaches the work tree (nor a checkout filter such as
    /// git-lfs' smudge) until a later, explicit checkout. For code that is
    /// approved for one commit only (another repository's build): its
    /// default branch's tip is never put on disk. The token, when given,
    /// is handled as in [`clone_with_token`](Self::clone_with_token) (only
    /// for an `https://` URL).
    ///
    /// # Arguments
    ///
    /// * `url` - Repository URL
    /// * `path` - Local path to clone into
    /// * `token` - Token for an `https://` URL (ignored otherwise)
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the clone fails (the token redacted).
    pub(crate) async fn clone_without_checkout(
        url: &str,
        path: &Path,
        token: Option<&str>,
    ) -> Result<Self> {
        let Some(token) = token.filter(|_| url.starts_with("https://")) else {
            return Self::run_clone_as(url, path, None, CloneTree::Empty).await;
        };
        let auth = TokenAuth::for_https_url(url, token).await?;
        Self::run_clone_as(url, path, Some(&auth), CloneTree::Empty)
            .await
            .map_err(|e| auth.redact_error(e))
    }

    /// [`run_clone`](Self::run_clone), checking out the default branch or
    /// not (`--no-checkout`) per `tree`.
    ///
    /// # Errors
    ///
    /// As [`run_clone`](Self::run_clone).
    async fn run_clone_as(
        url: &str,
        path: &Path,
        auth: Option<&TokenAuth>,
        tree: CloneTree,
    ) -> Result<Self> {
        let mut cmd = authenticated(super::tokio_command(), auth);
        cmd.args(["clone", "--origin", "origin"])
            .args(["--config", "core.autocrlf=false", "--config", "core.eol=lf"])
            .args(["--config", "core.attributesFile="]);
        if tree == CloneTree::Empty {
            cmd.arg("--no-checkout");
        }
        cmd.arg(url).arg(path);
        let output = crate::process::output(&mut cmd)
            .await
            .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git clone failed: {stderr}")));
        }

        tracing::debug!("Clone completed successfully");

        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    /// Get the repository path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fetch updates from all remotes.
    ///
    /// This fetches all branches and prunes deleted remote branches.
    pub async fn fetch(&self) -> Result<()> {
        self.run_fetch(None).await
    }

    /// Fetch with token authentication: [`fetch`](Self::fetch) with the token
    /// sent to `origin`'s host in the command's environment only (never in a
    /// URL, argument or file; see
    /// [`clone_with_token`](Self::clone_with_token)); the token is redacted
    /// from errors.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] for a non-HTTPS `origin` (nothing run) or a failed
    /// fetch.
    pub async fn fetch_with_token(&self, token: &str) -> Result<()> {
        let auth = self.origin_auth(token).await?;
        self.run_fetch(Some(&auth))
            .await
            .map_err(|e| auth.redact_error(e))
    }

    /// Run `git fetch --all --prune`, authenticated by `auth` when given.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when git cannot be started or the fetch fails.
    async fn run_fetch(&self, auth: Option<&TokenAuth>) -> Result<()> {
        tracing::debug!("Fetching updates in {}", self.path.display());

        let mut cmd = authenticated(super::tokio_command(), auth);
        let output = crate::process::output(
            cmd.args(["fetch", "--all", "--prune"])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git fetch: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git fetch failed: {stderr}")));
        }

        Ok(())
    }

    /// Fetch PR `number`'s head from `origin` into the private ref
    /// [`pull_head_ref`](Self::pull_head_ref) (`refs/apvm/pull/<N>`).
    ///
    /// GitHub serves `refs/pull/<N>/head` on the base repository for every
    /// PR (fork or not, open, closed or merged), so this works where the
    /// PR's branch is gone or lives in a fork. The refspec is forced (`+`):
    /// a re-fetch follows a PR that was force-pushed. The private namespace
    /// avoids `refs/remotes/origin/pull/<N>`, which would collide with an
    /// origin branch named `pull`.
    ///
    /// # Arguments
    ///
    /// * `number` - PR number (must be > 0)
    /// * `token` - Token for an HTTPS `origin`, sent exactly as by
    ///   [`fetch_with_token`](Self::fetch_with_token); `None` uses the system
    ///   git's own authentication
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `number` is 0, origin has no such PR head
    /// (`PR #N head not found on origin`), a token is given for a non-HTTPS
    /// `origin`, or the fetch fails. The token never appears in errors.
    pub async fn fetch_pull_head(&self, number: u64, token: Option<&str>) -> Result<()> {
        if number == 0 {
            return Err(Error::Git("Invalid PR number 0".to_string()));
        }
        let Some(token) = token else {
            return self.run_fetch_pull_head(number, None).await;
        };
        let auth = self.origin_auth(token).await?;
        self.run_fetch_pull_head(number, Some(&auth))
            .await
            .map_err(|e| auth.redact_error(e))
    }

    /// The local ref [`fetch_pull_head`](Self::fetch_pull_head) stores PR
    /// `number`'s head in: `refs/apvm/pull/<N>`.
    pub fn pull_head_ref(number: u64) -> String {
        format!("refs/apvm/pull/{number}")
    }

    /// Run `git fetch origin +refs/pull/<N>/head:refs/apvm/pull/<N>`,
    /// authenticated by `auth` when given.
    ///
    /// `LC_ALL=C` keeps git's messages in English, so a missing PR head is
    /// recognized whatever the user's locale.
    ///
    /// # Errors
    ///
    /// [`Error::Git`]: `PR #N head not found on origin` for a missing ref,
    /// else `git fetch failed: <stderr>`.
    async fn run_fetch_pull_head(&self, number: u64, auth: Option<&TokenAuth>) -> Result<()> {
        let refspec = format!("+refs/pull/{number}/head:{}", Self::pull_head_ref(number));
        tracing::debug!("git fetch origin {refspec} in {}", self.path.display());

        let mut cmd = authenticated(super::tokio_command(), auth);
        let output = crate::process::output(
            cmd.args(["fetch", "origin", &refspec])
                .env("LC_ALL", "C")
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git fetch: {e}")))?;

        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("couldn't find remote ref") {
            return Err(Error::Git(format!(
                "PR #{number} head not found on origin (refs/pull/{number}/head)"
            )));
        }
        Err(Error::Git(format!("git fetch failed: {stderr}")))
    }

    /// The token authentication for git operations on `origin`.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `origin` cannot be read or is not HTTPS, or as
    /// `TokenAuth::for_https_url`.
    async fn origin_auth(&self, token: &str) -> Result<TokenAuth> {
        let url = self.get_remote_url("origin").await?;
        if !url.starts_with("https://") {
            return Err(Error::Git(
                "Token authentication requires HTTPS remote URL".to_string(),
            ));
        }
        TokenAuth::for_https_url(&url, token).await
    }

    /// Checkout a specific ref (branch, tag, or commit).
    ///
    /// The name is resolved exactly as `git checkout <name>` resolves it —
    /// which, for a name shared by a tag and a branch that exists only on
    /// origin, picks the tag. When the kind is known, prefer
    /// [`checkout_origin_branch`](Self::checkout_origin_branch) or
    /// [`checkout_tag`](Self::checkout_tag), which cannot pick the other.
    pub async fn checkout(&self, reference: &str) -> Result<()> {
        self.run_checkout(&[reference]).await
    }

    /// Check out branch `name` exactly as origin has it: create — or reset —
    /// the local branch at `refs/remotes/origin/<name>` and switch to it.
    ///
    /// Unlike a bare `git checkout <name>`, a tag with the same name can never
    /// be picked instead, and an existing local branch lands on origin's
    /// latest fetched tip rather than a stale one.
    ///
    /// # Arguments
    ///
    /// * `name` - Branch name on origin (no `origin/` prefix)
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when origin has no such branch (as last fetched).
    pub async fn checkout_origin_branch(&self, name: &str) -> Result<()> {
        let start_point = format!("refs/remotes/origin/{name}");
        self.run_checkout(&["-B", name, &start_point, "--"]).await
    }

    /// Check out tag `tag` as a detached HEAD on the commit it points at.
    ///
    /// Uses the fully qualified `refs/tags/<tag>`, so a branch with the same
    /// name can never be picked instead.
    ///
    /// # Arguments
    ///
    /// * `tag` - Tag name (no `refs/tags/` prefix)
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the repository has no such tag.
    pub async fn checkout_tag(&self, tag: &str) -> Result<()> {
        self.checkout_detached(&format!("refs/tags/{tag}")).await
    }

    /// Check out `revision` as a detached HEAD on the commit it names.
    ///
    /// Pass something unambiguous — a full commit SHA or a fully qualified
    /// ref — since git resolves it with its usual revision rules.
    ///
    /// # Arguments
    ///
    /// * `revision` - A full SHA or a fully qualified ref
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the revision does not exist or the checkout fails.
    pub async fn checkout_detached(&self, revision: &str) -> Result<()> {
        self.run_checkout(&["--detach", revision, "--"]).await
    }

    /// Whether the repository holds commit `sha`
    /// (`git cat-file -e <sha>^{commit}`, local objects only).
    ///
    /// # Arguments
    ///
    /// * `sha` - A full commit SHA (40 or 64 hex digits, any case)
    ///
    /// # Returns
    ///
    /// `true` when `sha` names a commit object here; `false` when it is
    /// missing or not a commit.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `sha` is not a full SHA (refused before git sees
    /// it: a prefix could match another object, a name could be an option or
    /// a ref) or git cannot be started.
    pub async fn has_commit(&self, sha: &str) -> Result<bool> {
        if !crate::git::is_full_sha(sha) {
            return Err(Error::Git(format!(
                "'{}' is not a full commit SHA",
                apvm_sites::printable(sha)
            )));
        }
        let output = crate::process::output(
            super::tokio_command()
                .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
                // Never fetch a missing object (a partial clone would).
                .env("GIT_NO_LAZY_FETCH", "1")
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git cat-file: {e}")))?;
        Ok(output.status.success())
    }

    /// The full SHA of the commit the fully qualified ref `reference` points
    /// at, peeled (`git rev-parse --verify --quiet <reference>^{commit}`).
    ///
    /// # Arguments
    ///
    /// * `reference` - A fully qualified ref (`refs/…`), e.g.
    ///   [`pull_head_ref`](Self::pull_head_ref)
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `reference` does not start with `refs/` (refused
    /// before git), names no commit, git cannot be started, or its answer is
    /// not a full SHA.
    pub async fn commit_of(&self, reference: &str) -> Result<String> {
        // The `refs/` prefix guarantees the argument can't be read as an
        // option, so no `--end-of-options` (which `rev-parse` only accepts
        // from git 2.30; public builds don't require a newer git).
        if !reference.starts_with("refs/") {
            return Err(Error::Git(format!(
                "'{}' is not a fully qualified ref",
                super::shown_ref(reference)
            )));
        }
        let output = crate::process::output(
            super::tokio_command()
                .args(["rev-parse", "--verify", "--quiet"])
                .arg(format!("{reference}^{{commit}}"))
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git rev-parse: {e}")))?;
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || !crate::git::is_full_sha(&sha) {
            return Err(Error::Git(format!(
                "'{}' names no commit",
                super::shown_ref(reference)
            )));
        }
        Ok(sha)
    }

    /// Check that HEAD is commit `expected`, so a build never runs on a
    /// lookalike of what was resolved (or approved).
    ///
    /// # Arguments
    ///
    /// * `expected` - The full SHA HEAD must be (compared ignoring ASCII case)
    ///
    /// # Errors
    ///
    /// [`Error::Git`] `checked out <head> but expected <expected>` on a
    /// mismatch, or when HEAD cannot be read.
    pub async fn verify_head(&self, expected: &str) -> Result<()> {
        let head = self.get_head_commit().await?;
        if head.eq_ignore_ascii_case(expected) {
            return Ok(());
        }
        Err(Error::Git(format!(
            "checked out {head} but expected {}",
            apvm_sites::printable(expected)
        )))
    }

    /// Run `git checkout <args>` in this repository.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when git cannot be started or the checkout fails
    /// (its stderr is included).
    async fn run_checkout(&self, args: &[&str]) -> Result<()> {
        tracing::debug!("git checkout {} in {}", args.join(" "), self.path.display());

        let output = crate::process::output(
            super::tokio_command()
                .arg("checkout")
                .args(args)
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git checkout: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git checkout failed: {stderr}")));
        }

        Ok(())
    }

    /// Get the current branch name.
    pub async fn current_branch(&self) -> Result<String> {
        let output = crate::process::output(
            super::tokio_command()
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to get current branch: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git rev-parse failed: {stderr}")));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Pull latest changes from remote.
    pub async fn pull(&self) -> Result<()> {
        self.run_pull(None).await
    }

    /// Pull with token authentication: [`pull`](Self::pull) with the token
    /// sent exactly as by [`fetch_with_token`](Self::fetch_with_token); the
    /// token is redacted from errors.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] for a non-HTTPS `origin` (nothing run) or a failed
    /// pull.
    pub async fn pull_with_token(&self, token: &str) -> Result<()> {
        let auth = self.origin_auth(token).await?;
        self.run_pull(Some(&auth))
            .await
            .map_err(|e| auth.redact_error(e))
    }

    /// Run `git pull --ff-only`, authenticated by `auth` when given.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when git cannot be started or the pull fails.
    async fn run_pull(&self, auth: Option<&TokenAuth>) -> Result<()> {
        tracing::debug!("Pulling latest changes in {}", self.path.display());

        let mut cmd = authenticated(super::tokio_command(), auth);
        let output =
            crate::process::output(cmd.args(["pull", "--ff-only"]).current_dir(&self.path))
                .await
                .map_err(|e| Error::Git(format!("Failed to execute git pull: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git pull failed: {stderr}")));
        }

        Ok(())
    }

    /// Reset the working directory to a clean state.
    pub async fn reset_hard(&self) -> Result<()> {
        tracing::debug!("Resetting repository in {}", self.path.display());

        let output = crate::process::output(
            super::tokio_command()
                .args(["reset", "--hard", "HEAD"])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git reset: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git reset failed: {stderr}")));
        }

        // Also clean untracked files
        let output = crate::process::output(
            super::tokio_command()
                .args(["clean", "-fdx"])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git clean: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git clean failed: {stderr}")));
        }

        Ok(())
    }

    /// Get the URL of `remote` as configured (`remote.<name>.url`), before
    /// any `url.*.insteadOf` rewrite. With several `url` values, the first
    /// one: the one `git fetch` uses.
    ///
    /// The token is scoped to this URL's host, so a rewrite to another host
    /// does not receive it.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when git cannot be started or the remote has no URL.
    async fn get_remote_url(&self, remote: &str) -> Result<String> {
        let key = format!("remote.{remote}.url");
        let output = crate::process::output(
            super::tokio_command()
                .args(["config", "--get-all", &key])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to get remote URL: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!(
                "No URL configured for remote {remote}: {stderr}"
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout.lines().next().unwrap_or_default().trim().to_string())
    }

    /// Get the full commit SHA of the current HEAD.
    ///
    /// Returns the commit hash as a hexadecimal string:
    /// - 40 characters for SHA-1 repositories (most common)
    /// - 64 characters for SHA-256 repositories (Git 2.29+)
    ///
    /// # Example
    ///
    /// ```ignore
    /// let repo = Repository::open(&path)?;
    /// repo.checkout("main").await?;
    /// let commit = repo.get_head_commit().await?;
    /// // commit = "a1b2c3d4e5f6789012345678901234567890abcd"
    /// ```
    ///
    /// # References
    ///
    /// - [git-rev-parse(1)](https://git-scm.com/docs/git-rev-parse)
    pub async fn get_head_commit(&self) -> Result<String> {
        let output = crate::process::output(
            super::tokio_command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to get HEAD commit: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git rev-parse HEAD failed: {stderr}")));
        }

        let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();

        // Validate the commit hash format (hex characters only)
        if !commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Git(format!("Invalid commit hash format: {commit}")));
        }

        // Validate length: SHA-1 (40) or SHA-256 (64)
        if commit.len() != 40 && commit.len() != 64 {
            return Err(Error::Git(format!(
                "Unexpected commit hash length {}: {commit}",
                commit.len()
            )));
        }

        Ok(commit)
    }

    /// Get the short commit SHA of the current HEAD.
    ///
    /// Returns the first 7 characters of the commit hash, which is the
    /// standard short form used by Git and GitHub.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let commit_short = repo.get_head_commit_short().await?;
    /// // commit_short = "a1b2c3d"
    /// ```
    pub async fn get_head_commit_short(&self) -> Result<String> {
        let full = self.get_head_commit().await?;
        Ok(full[..7].to_string())
    }

    /// Get both full and short commit SHA of the current HEAD.
    ///
    /// This is a convenience method that returns both formats in a single call,
    /// useful when you need both (e.g., for storage metadata).
    ///
    /// # Returns
    ///
    /// A tuple of `(full_commit, short_commit)`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let (commit, commit_short) = repo.get_head_commit_pair().await?;
    /// // commit = "a1b2c3d4e5f6789012345678901234567890abcd"
    /// // commit_short = "a1b2c3d"
    /// ```
    pub async fn get_head_commit_pair(&self) -> Result<(String, String)> {
        let full = self.get_head_commit().await?;
        let short = full[..7].to_string();
        Ok((full, short))
    }
}

/// What a fresh clone's work tree holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloneTree {
    /// The default branch, checked out (git's default).
    CheckedOut,
    /// Nothing (`--no-checkout`).
    Empty,
}

/// `cmd` with `auth`'s environment set, when given.
///
/// # Returns
///
/// `cmd`, ready for its arguments.
fn authenticated(
    mut cmd: tokio::process::Command,
    auth: Option<&TokenAuth>,
) -> tokio::process::Command {
    if let Some(auth) = auth {
        auth.apply(&mut cmd);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that validates commit hash format checking logic.
    #[test]
    fn test_commit_hash_validation_logic() {
        // Valid SHA-1 (40 hex chars)
        let sha1 = "a1b2c3d4e5f6789012345678901234567890abcd";
        assert_eq!(sha1.len(), 40);
        assert!(sha1.chars().all(|c| c.is_ascii_hexdigit()));

        // Valid SHA-256 (64 hex chars)
        let sha256 = "a1b2c3d4e5f6789012345678901234567890abcda1b2c3d4e5f6789012345678";
        assert_eq!(sha256.len(), 64);
        assert!(sha256.chars().all(|c| c.is_ascii_hexdigit()));

        // Invalid: contains non-hex character
        let invalid = "a1b2c3d4e5f6789012345678901234567890abcg"; // 'g' is invalid
        assert!(!invalid.chars().all(|c| c.is_ascii_hexdigit()));

        // Invalid: wrong length
        let short = "a1b2c3d";
        assert!(short.len() != 40 && short.len() != 64);
    }

    /// Test short commit extraction.
    #[test]
    fn test_short_commit_extraction() {
        let full = "a1b2c3d4e5f6789012345678901234567890abcd";
        let short = &full[..7];
        assert_eq!(short, "a1b2c3d");
        assert_eq!(short.len(), 7);
    }

    /// Integration test that runs against the actual workspace repository.
    /// This test only runs if we're in a git repository.
    #[tokio::test]
    async fn test_get_head_commit_in_real_repo() {
        // Get the workspace root (where .git exists)
        let workspace = std::env::current_dir().expect("Failed to get current dir");

        // Skip if not in a git repo
        if !workspace.join(".git").exists() {
            eprintln!("Skipping test: not in a git repository");
            return;
        }

        let repo = Repository::open(&workspace).expect("Failed to open repo");

        // Test get_head_commit
        let commit = repo
            .get_head_commit()
            .await
            .expect("Failed to get HEAD commit");
        assert_eq!(commit.len(), 40, "SHA-1 commit should be 40 chars");
        assert!(
            commit.chars().all(|c| c.is_ascii_hexdigit()),
            "Commit should be hex only"
        );

        // Test get_head_commit_short
        let short = repo
            .get_head_commit_short()
            .await
            .expect("Failed to get short commit");
        assert_eq!(short.len(), 7, "Short commit should be 7 chars");
        assert_eq!(&commit[..7], short, "Short should match first 7 of full");

        // Test get_head_commit_pair
        let (full, short2) = repo
            .get_head_commit_pair()
            .await
            .expect("Failed to get commit pair");
        assert_eq!(full, commit);
        assert_eq!(short2, short);
    }

    // =========================================================================
    // Live behavior against local repositories (file:// — no network)
    // =========================================================================

    use crate::git::testutil::{
        Access, HttpGitServer, commit_change, file_url, files_containing, git, git_stdout,
        make_bare_remote_repo, make_remote_repo, set_pull_head,
    };
    use tempfile::TempDir;

    /// Token used by the auth-plumbing tests; distinctive so a leak is
    /// unmistakable in an assertion message.
    const TOKEN: &str = "ghp_TESTTOKEN_must_never_leak";

    /// An HTTPS URL nothing listens on: loopback port 1 is refused
    /// immediately, so token-auth paths fail fast without leaving the host.
    const DEAD_HTTPS_URL: &str = "https://127.0.0.1:1/org/repo.git";

    /// Clone `origin` (via `file://`) into a fresh temp dir. Returns the
    /// holder (keeps the clone alive) and the opened [`Repository`].
    async fn clone_of(origin: &TempDir) -> (TempDir, Repository) {
        let holder = TempDir::new().unwrap();
        let repo = Repository::clone(&file_url(origin), &holder.path().join("clone"))
            .await
            .expect("local clone must succeed");
        (holder, repo)
    }

    /// Point `origin` of `repo` at `url` (simulates an HTTPS-cloned repo).
    fn set_origin(repo: &Repository, url: &str) {
        git(
            repo.path(),
            &["remote", "set-url", "origin", url],
            "2025-01-01T00:00:00",
        );
    }

    #[test]
    fn open_rejects_directory_without_git_metadata() {
        let dir = TempDir::new().unwrap();
        let err = Repository::open(dir.path()).err().expect("must fail");
        assert!(
            matches!(&err, Error::RepositoryNotFound(p) if p == dir.path()),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn open_accepts_initialized_repository() {
        let origin = make_remote_repo();
        let repo = Repository::open(origin.path()).expect("must open");
        assert_eq!(repo.path(), origin.path());
    }

    #[tokio::test]
    async fn clone_checks_out_default_branch_at_remote_tip() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;

        assert_eq!(repo.current_branch().await.unwrap(), "main");
        let (full, short) = repo.get_head_commit_pair().await.unwrap();
        assert_eq!(full, git_stdout(origin.path(), &["rev-parse", "main"]));
        assert_eq!(full.len(), 40);
        assert_eq!(short, &full[..7]);
        assert_eq!(repo.get_head_commit().await.unwrap(), full);
        assert_eq!(repo.get_head_commit_short().await.unwrap(), short);
    }

    #[tokio::test]
    async fn clone_of_missing_source_fails_with_git_error() {
        let missing = TempDir::new().unwrap();
        let url = format!("{}/nope", file_url(&missing));
        let dest = missing.path().join("dest");

        let err = Repository::clone(&url, &dest)
            .await
            .err()
            .expect("must fail");
        assert!(err.to_string().contains("git clone failed"), "{err}");
    }

    #[tokio::test]
    async fn checkout_moves_head_to_tags_commits_and_branches() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;

        // Annotated tag → detached HEAD on the *tagged commit*.
        repo.checkout("v2.0.0-beta1").await.unwrap();
        assert_eq!(repo.current_branch().await.unwrap(), "HEAD");
        assert_eq!(
            repo.get_head_commit().await.unwrap(),
            git_stdout(origin.path(), &["rev-parse", "v2.0.0-beta1^{commit}"])
        );

        // Full commit SHA → detached HEAD on exactly that commit.
        let c1 = git_stdout(origin.path(), &["rev-parse", "v1.0.0"]);
        repo.checkout(&c1).await.unwrap();
        assert_eq!(repo.get_head_commit().await.unwrap(), c1);

        // Remote-only branch → DWIM creates a tracking branch (what builds
        // rely on for PR head branches that exist only on origin).
        repo.checkout("feature/x").await.unwrap();
        assert_eq!(repo.current_branch().await.unwrap(), "feature/x");
    }

    #[tokio::test]
    async fn exact_checkouts_never_confuse_a_branch_with_a_same_named_tag() {
        // origin has tag `v1.0.0` (commit c1) AND a branch `v1.0.0` at main's
        // tip. A bare `git checkout v1.0.0` in a fresh clone lands on the TAG,
        // so building `branch:v1.0.0` used to build the wrong commit.
        let origin = make_remote_repo();
        git(
            origin.path(),
            &["branch", "v1.0.0", "main"],
            "2025-01-01T00:00:00",
        );
        let (_holder, repo) = clone_of(&origin).await;
        let tag_commit = git_stdout(repo.path(), &["rev-parse", "refs/tags/v1.0.0^{commit}"]);
        let branch_tip = git_stdout(repo.path(), &["rev-parse", "refs/remotes/origin/v1.0.0"]);
        assert_ne!(tag_commit, branch_tip, "fixture: the two refs must differ");

        repo.checkout_origin_branch("v1.0.0").await.unwrap();
        assert_eq!(repo.get_head_commit().await.unwrap(), branch_tip);
        // On the branch itself (git abbreviates it as `heads/v1.0.0` here,
        // because the short name is ambiguous).
        assert_eq!(
            git_stdout(repo.path(), &["symbolic-ref", "HEAD"]),
            "refs/heads/v1.0.0"
        );

        repo.checkout_tag("v1.0.0").await.unwrap();
        assert_eq!(repo.get_head_commit().await.unwrap(), tag_commit);
        assert_eq!(repo.current_branch().await.unwrap(), "HEAD", "detached");
    }

    /// Set in a child run of [`rerun_with_global_git_config`].
    const GLOBAL_GIT_CONFIG_CHILD_ENV: &str = "APVM_TEST_GLOBAL_GIT_CONFIG_CHILD";

    /// Whether this process is a child run of [`rerun_with_global_git_config`].
    fn in_global_git_config_child() -> bool {
        std::env::var_os(GLOBAL_GIT_CONFIG_CHILD_ENV).is_some()
    }

    /// Re-run test `test` (its name within this module) as a child of the
    /// test binary with a private global git environment, and assert it
    /// passed. Setting these variables in this multi-threaded test process
    /// would leak into other tests (and is `unsafe`), so the child, seeing
    /// [`in_global_git_config_child`], does the checks.
    ///
    /// The child's `HOME` is `<dir>/home` and its `XDG_CONFIG_HOME`
    /// `<dir>/xdg`, so no real user file (`~/.gitconfig`, the default
    /// global attributes) is read; its `GIT_CONFIG_GLOBAL` holds what
    /// `setup` returns. `setup` gets `<dir>` (both subdirectories exist) and
    /// may write files there, e.g. `xdg/git/attributes`.
    fn rerun_with_global_git_config(test: &str, setup: impl FnOnce(&Path) -> String) {
        let dir = TempDir::new().unwrap();
        let (home, xdg) = (dir.path().join("home"), dir.path().join("xdg"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&xdg).unwrap();
        let config_path = dir.path().join("gitconfig");
        std::fs::write(&config_path, setup(dir.path())).unwrap();
        let module = module_path!();
        let module = module.split_once("::").map_or(module, |(_, rest)| rest);
        let name = format!("{module}::{test}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture", "--test-threads=1"])
            .env(GLOBAL_GIT_CONFIG_CHILD_ENV, "1")
            .env("GIT_CONFIG_GLOBAL", &config_path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        // Guards against a filter that matched nothing (0 tests also passes).
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    }

    /// A global `clone.defaultRemoteName` must not rename the clone's remote:
    /// fetch, pull and origin-branch checkout all rely on `origin`.
    #[tokio::test]
    async fn clone_names_its_remote_origin_whatever_the_global_default() {
        if in_global_git_config_child() {
            check_clone_remote_is_origin().await;
            return;
        }
        rerun_with_global_git_config(
            "clone_names_its_remote_origin_whatever_the_global_default",
            |_| "[clone]\n\tdefaultRemoteName = upstream\n".to_string(),
        );
    }

    /// A global `core.autocrlf=true` or `core.eol=crlf`, or a global
    /// attributes file with `* text eol=crlf`, must not check text files out
    /// with CRLF, at clone or at a later checkout. Each config sets both:
    /// `autocrlf=true` converts every text file, and once the clone pins
    /// `autocrlf=false`, `eol=crlf` would still convert `text=auto` ones.
    /// The attributes file comes from `core.attributesFile` in one run and
    /// from the default `$XDG_CONFIG_HOME/git/attributes` in the other.
    #[tokio::test]
    async fn clone_checks_out_lf_whatever_the_global_line_ending_config() {
        if in_global_git_config_child() {
            check_clone_keeps_lf().await;
            return;
        }
        const TEST: &str = "clone_checks_out_lf_whatever_the_global_line_ending_config";
        const CONFIG: &str = "[core]\n\tautocrlf = true\n\teol = crlf\n";
        const CRLF_ATTRIBUTES: &str = "* text eol=crlf\n";
        rerun_with_global_git_config(TEST, |dir| {
            let attributes = dir.join("attributes");
            std::fs::write(&attributes, CRLF_ATTRIBUTES).unwrap();
            // Forward slashes: a backslash starts an escape in a config value.
            let attributes = attributes.display().to_string().replace('\\', "/");
            format!("{CONFIG}\tattributesFile = \"{attributes}\"\n")
        });
        rerun_with_global_git_config(TEST, |dir| {
            let git_dir = dir.join("xdg").join("git");
            std::fs::create_dir_all(&git_dir).unwrap();
            std::fs::write(git_dir.join("attributes"), CRLF_ATTRIBUTES).unwrap();
            CONFIG.to_string()
        });
    }

    /// The child side of
    /// [`clone_checks_out_lf_whatever_the_global_line_ending_config`]: the
    /// LF files `plain` (no attributes) and `auto` (`text=auto`) on `main`
    /// and on branch `eol` stay LF in apvm's clone and after checking out
    /// `eol`, while a plain clone gets CRLF, and so does one with only the
    /// `autocrlf`/`eol` pins (proving git read the global attributes file).
    async fn check_clone_keeps_lf() {
        const DATE: &str = "2025-03-01T10:00:00";
        let origin = make_remote_repo();
        let dir = origin.path();
        // The fixture is committed exactly as written (LF).
        let commit_files = |message: &str| {
            std::fs::write(dir.join("plain"), format!("{message}\nplain\n")).unwrap();
            std::fs::write(dir.join("auto"), format!("{message}\nauto\n")).unwrap();
            git(dir, &["-c", "core.autocrlf=false", "add", "-A"], DATE);
            git(dir, &["commit", "-qm", message], DATE);
        };
        std::fs::write(dir.join(".gitattributes"), "auto text=auto\n").unwrap();
        commit_files("main");
        git(dir, &["checkout", "-q", "-b", "eol"], DATE);
        commit_files("eol");
        git(dir, &["checkout", "-q", "main"], DATE);
        let has_crlf = |path: &std::path::Path, file: &str| {
            std::fs::read(path.join(file)).unwrap().contains(&b'\r')
        };

        let probe = TempDir::new().unwrap();
        git(
            probe.path(),
            &["clone", "--quiet", &file_url(&origin), "."],
            DATE,
        );
        assert!(
            has_crlf(probe.path(), "plain") && has_crlf(probe.path(), "auto"),
            "fixture: the global config must give a plain clone CRLF"
        );
        let pinned_probe = TempDir::new().unwrap();
        git(
            pinned_probe.path(),
            &[
                "clone",
                "--quiet",
                "--config",
                "core.autocrlf=false",
                "--config",
                "core.eol=lf",
                &file_url(&origin),
                ".",
            ],
            DATE,
        );
        assert!(
            has_crlf(pinned_probe.path(), "plain") && has_crlf(pinned_probe.path(), "auto"),
            "fixture: the global attributes file must give CRLF despite the eol pins"
        );

        let (_holder, repo) = clone_of(&origin).await;
        for file in ["plain", "auto"] {
            assert!(!has_crlf(repo.path(), file), "{file} on main has CRLF");
        }
        repo.checkout_origin_branch("eol").await.unwrap();
        for file in ["plain", "auto"] {
            let contents = std::fs::read_to_string(repo.path().join(file)).unwrap();
            assert_eq!(contents, format!("eol\n{file}\n"), "{file} on eol");
        }
    }

    /// The child side of
    /// [`clone_names_its_remote_origin_whatever_the_global_default`]: runs
    /// with a global config renaming the default remote to `upstream`.
    async fn check_clone_remote_is_origin() {
        let origin = make_remote_repo();
        let probe = TempDir::new().unwrap();
        git(
            probe.path(),
            &["clone", "--quiet", &file_url(&origin), "."],
            "2025-01-01T10:00:00",
        );
        assert_eq!(
            git_stdout(probe.path(), &["remote"]),
            "upstream",
            "fixture: the global config must rename a plain clone's remote"
        );

        let (_holder, repo) = clone_of(&origin).await;
        assert_eq!(git_stdout(repo.path(), &["remote"]), "origin");
        repo.fetch().await.unwrap();
        repo.pull().await.unwrap();
        repo.checkout_origin_branch("feature/x").await.unwrap();
        assert_eq!(
            repo.get_head_commit().await.unwrap(),
            git_stdout(origin.path(), &["rev-parse", "feature/x"])
        );
    }

    #[tokio::test]
    async fn checkout_origin_branch_resets_an_existing_local_branch_to_origin() {
        // The default branch already exists locally after a clone; it must
        // land on origin's (freshly fetched) tip, not on a stale local one.
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let new_tip = commit_change(origin.path(), "four", "2025-02-01T10:00:00");
        repo.fetch().await.unwrap();

        repo.checkout_origin_branch("main").await.unwrap();

        assert_eq!(repo.get_head_commit().await.unwrap(), new_tip);
        assert_eq!(repo.current_branch().await.unwrap(), "main");
    }

    #[tokio::test]
    async fn exact_checkouts_of_missing_refs_fail_with_git_error() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;

        for err in [
            repo.checkout_origin_branch("no-such-branch")
                .await
                .unwrap_err(),
            repo.checkout_tag("no-such-tag").await.unwrap_err(),
        ] {
            assert!(err.to_string().contains("git checkout failed"), "{err}");
        }
        // A failed checkout leaves HEAD where it was.
        assert_eq!(repo.current_branch().await.unwrap(), "main");
    }

    #[tokio::test]
    async fn checkout_of_unknown_ref_fails_with_git_error() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;

        let err = repo.checkout("no-such-ref").await.unwrap_err();
        assert!(err.to_string().contains("git checkout failed"), "{err}");
    }

    #[tokio::test]
    async fn fetch_and_pull_bring_in_new_remote_commits() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let new_tip = commit_change(origin.path(), "four", "2025-02-01T10:00:00");

        repo.fetch().await.unwrap();
        // Fetch updates the remote-tracking ref but not the checkout...
        assert_eq!(
            git_stdout(repo.path(), &["rev-parse", "origin/main"]),
            new_tip
        );
        assert_ne!(repo.get_head_commit().await.unwrap(), new_tip);

        // ...pull fast-forwards the checkout.
        repo.pull().await.unwrap();
        assert_eq!(repo.get_head_commit().await.unwrap(), new_tip);
    }

    #[tokio::test]
    async fn pull_refuses_non_fast_forward() {
        // `--ff-only` must never create a merge commit in a build workspace:
        // diverged histories fail instead.
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        commit_change(origin.path(), "remote side", "2025-02-01T10:00:00");
        commit_change(repo.path(), "local side", "2025-02-01T11:00:00");

        let err = repo.pull().await.unwrap_err();
        assert!(err.to_string().contains("git pull failed"), "{err}");
    }

    #[tokio::test]
    async fn fetch_without_reachable_remote_fails_with_git_error() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, "file:///definitely/not/a/repo");

        let err = repo.fetch().await.unwrap_err();
        assert!(err.to_string().contains("git fetch failed"), "{err}");
    }

    #[tokio::test]
    async fn reset_hard_discards_changes_untracked_and_ignored_files() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let path = repo.path();
        std::fs::write(path.join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(path.join("f"), "dirty").unwrap();
        std::fs::create_dir(path.join("untracked-dir")).unwrap();
        std::fs::write(path.join("untracked-dir/x"), "x").unwrap();
        std::fs::write(path.join("ignored.log"), "build output").unwrap();

        repo.reset_hard().await.unwrap();

        // Tracked edits reverted; untracked AND ignored files (`-x`) gone, so
        // a reused workspace can never leak artifacts into the next build.
        assert_eq!(std::fs::read_to_string(path.join("f")).unwrap(), "three");
        assert!(!path.join(".gitignore").exists());
        assert!(!path.join("untracked-dir").exists());
        assert!(!path.join("ignored.log").exists());
    }

    #[tokio::test]
    async fn head_commit_of_repository_without_commits_is_an_error() {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init", "--quiet"], "2025-01-01T00:00:00");
        let repo = Repository::open(dir.path()).unwrap();

        let err = repo.get_head_commit().await.unwrap_err();
        assert!(err.to_string().contains("rev-parse HEAD failed"), "{err}");
        // The short/pair variants must propagate, never slice an empty SHA.
        assert!(repo.get_head_commit_short().await.is_err());
        assert!(repo.get_head_commit_pair().await.is_err());
    }

    #[tokio::test]
    async fn head_commit_supports_sha256_repositories() {
        let dir = TempDir::new().unwrap();
        git(
            dir.path(),
            &["init", "--quiet", "--object-format=sha256"],
            "2025-01-01T00:00:00",
        );
        commit_change(dir.path(), "one", "2025-01-01T00:00:00");
        let repo = Repository::open(dir.path()).unwrap();

        let (full, short) = repo.get_head_commit_pair().await.unwrap();
        assert_eq!(full.len(), 64);
        assert_eq!(short, &full[..7]);
    }

    // -------------------------------------------------------------------------
    // Token authentication plumbing
    // -------------------------------------------------------------------------

    #[tokio::test]
    async fn clone_with_token_rejects_non_https_urls_before_running_git() {
        let dir = TempDir::new().unwrap();
        for url in [
            "git@github.com:org/repo.git",
            "file:///tmp/repo",
            "http://h/r",
        ] {
            let dest = dir.path().join("dest");
            let err = Repository::clone_with_token(url, TOKEN, &dest)
                .await
                .err()
                .expect("must fail");
            assert!(err.to_string().contains("requires HTTPS"), "{url}: {err}");
            assert!(!dest.exists(), "{url}: nothing may be cloned");
        }
    }

    #[tokio::test]
    async fn clone_with_token_failure_never_leaks_the_token() {
        let dir = TempDir::new().unwrap();
        let err = Repository::clone_with_token(DEAD_HTTPS_URL, TOKEN, &dir.path().join("d"))
            .await
            .err()
            .expect("must fail");
        let msg = err.to_string();
        assert!(msg.contains("git clone failed"), "{msg}");
        assert!(!msg.contains(TOKEN), "token leaked: {msg}");
    }

    #[tokio::test]
    async fn token_fetch_and_pull_reject_non_https_origin_untouched() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let url_before = repo.get_remote_url("origin").await.unwrap();

        let err = repo.fetch_with_token(TOKEN).await.unwrap_err();
        assert!(err.to_string().contains("requires HTTPS"), "{err}");
        let err = repo.pull_with_token(TOKEN).await.unwrap_err();
        assert!(err.to_string().contains("requires HTTPS"), "{err}");

        assert_eq!(repo.get_remote_url("origin").await.unwrap(), url_before);
    }

    #[tokio::test]
    async fn token_fetch_and_pull_restore_clean_url_even_on_failure() {
        // SECURITY: the token-bearing URL is only temporary — a failed
        // network operation must not leave it persisted in .git/config.
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, DEAD_HTTPS_URL);

        let err = repo.fetch_with_token(TOKEN).await.unwrap_err();
        assert!(err.to_string().contains("git fetch failed"), "{err}");
        assert!(!err.to_string().contains(TOKEN), "token leaked: {err}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), DEAD_HTTPS_URL);

        let err = repo.pull_with_token(TOKEN).await.unwrap_err();
        assert!(err.to_string().contains("git pull failed"), "{err}");
        assert!(!err.to_string().contains(TOKEN), "token leaked: {err}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), DEAD_HTTPS_URL);
    }

    /// Point `origin` of `repo` at the HTTPS `clean_url` and route that URL
    /// to the local `origin` with a repo-local `insteadOf`, so token paths
    /// run hermetically: git then never contacts the HTTPS host.
    fn route_https_origin_to(repo: &Repository, clean_url: &str, origin: &TempDir) {
        set_origin(repo, clean_url);
        git(
            repo.path(),
            &[
                "config",
                &format!("url.{}.insteadOf", file_url(origin)),
                clean_url,
            ],
            "2025-01-01T00:00:00",
        );
    }

    /// Assert that no file of `repo` (its whole directory, `.git` included)
    /// holds `token` or its base64 credential.
    fn assert_no_token_stored(repo: &Repository, token: &str) {
        let credential = crate::git::auth::credential(token);
        for secret in [token, credential.as_str()] {
            let found = files_containing(repo.path(), secret);
            assert!(found.is_empty(), "token stored in {found:?}");
        }
    }

    /// The `http.<scope>.extraheader` key `auth` sets.
    fn header_key(auth: &TokenAuth) -> String {
        auth.env()
            .iter()
            .map(|(_, value)| value)
            .find(|value| value.ends_with(".extraheader"))
            .cloned()
            .expect("auth sets a header key")
    }

    #[tokio::test]
    async fn origin_auth_is_scoped_to_the_configured_host_not_a_rewrite() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, "https://user@github.com/org/repo.git");
        // A rewrite to another host must not carry the token there.
        git(
            repo.path(),
            &[
                "config",
                "url.https://mirror.invalid/.insteadOf",
                "https://user@github.com/",
            ],
            "2025-01-01T00:00:00",
        );

        let auth = repo.origin_auth(TOKEN).await.unwrap();

        assert_eq!(header_key(&auth), "http.https://github.com/.extraheader");
    }

    #[tokio::test]
    async fn token_operations_without_an_origin_url_fail_cleanly() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        git(
            repo.path(),
            &["remote", "remove", "origin"],
            "2025-01-01T00:00:00",
        );

        let err = repo.fetch_with_token(TOKEN).await.unwrap_err();

        assert!(
            err.to_string()
                .contains("No URL configured for remote origin"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn token_fetch_and_pull_run_on_the_clean_url_and_store_no_token() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let clean_url = "https://example.invalid/org/repo.git";
        route_https_origin_to(&repo, clean_url, &origin);
        let new_tip = commit_change(origin.path(), "four", "2025-02-01T10:00:00");

        repo.fetch_with_token(TOKEN).await.unwrap();
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), clean_url);
        assert_eq!(
            git_stdout(repo.path(), &["rev-parse", "origin/main"]),
            new_tip
        );

        repo.pull_with_token(TOKEN).await.unwrap();
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), clean_url);
        assert_eq!(repo.get_head_commit().await.unwrap(), new_tip);

        assert_no_token_stored(&repo, TOKEN);
    }

    // -------------------------------------------------------------------------
    // PR head refs (`refs/pull/<N>/head` → `refs/apvm/pull/<N>`)
    // -------------------------------------------------------------------------

    /// The commit `refs/apvm/pull/<number>` points at in `repo`.
    fn local_pull_head(repo: &Repository, number: u64) -> String {
        git_stdout(
            repo.path(),
            &["rev-parse", &Repository::pull_head_ref(number)],
        )
    }

    /// Whether `name` resolves in `repo` (a bare full SHA always does: append
    /// `^{commit}` to check the object exists).
    fn has_ref(repo: &Repository, name: &str) -> bool {
        crate::git::command()
            .args(["rev-parse", "--verify", "--quiet", name])
            .current_dir(repo.path())
            .output()
            .expect("git must be runnable in tests")
            .status
            .success()
    }

    #[test]
    fn pull_head_ref_is_in_the_private_namespace() {
        assert_eq!(Repository::pull_head_ref(7), "refs/apvm/pull/7");
    }

    #[tokio::test]
    async fn fetch_pull_head_fetches_a_commit_no_branch_contains() {
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;
        assert!(
            !has_ref(&repo, &format!("{head}^{{commit}}")),
            "fixture: the clone lacks the commit"
        );

        repo.fetch_pull_head(7, None).await.unwrap();

        assert_eq!(local_pull_head(&repo, 7), head);
        let branches = git_stdout(repo.path(), &["branch", "-r", "--contains", &head]);
        assert!(branches.is_empty(), "on no branch, got: {branches}");
    }

    #[tokio::test]
    async fn fetch_pull_head_works_beside_an_origin_branch_named_pull() {
        // `refs/remotes/origin/pull/7` would clash with the remote-tracking
        // ref of a branch named `pull`; the private namespace cannot.
        let origin = make_bare_remote_repo();
        git(
            origin.path(),
            &["branch", "pull", "main"],
            "2025-01-01T00:00:00",
        );
        let head = set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;
        assert!(has_ref(&repo, "refs/remotes/origin/pull"), "fixture");

        repo.fetch_pull_head(7, None).await.unwrap();

        assert_eq!(local_pull_head(&repo, 7), head);
    }

    #[tokio::test]
    async fn fetch_pull_head_of_a_missing_pr_names_it() {
        let origin = make_bare_remote_repo();
        set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;

        let err = repo.fetch_pull_head(8, None).await.unwrap_err();

        assert!(
            err.to_string().contains("PR #8 head not found on origin"),
            "{err}"
        );
        assert!(!has_ref(&repo, &Repository::pull_head_ref(8)));
    }

    #[tokio::test]
    async fn fetch_pull_head_follows_a_force_pushed_pr() {
        let origin = make_bare_remote_repo();
        let first = set_pull_head(origin.path(), 7, "first push");
        let (_holder, repo) = clone_of(&origin).await;
        repo.fetch_pull_head(7, None).await.unwrap();
        // A sibling of `first`, not a descendant: only a forced refspec
        // can move the local ref there.
        let second = set_pull_head(origin.path(), 7, "force push");
        assert_ne!(first, second, "fixture");

        repo.fetch_pull_head(7, None).await.unwrap();

        assert_eq!(local_pull_head(&repo, 7), second);
    }

    #[tokio::test]
    async fn fetch_pull_head_rejects_pr_zero_before_running_git() {
        let origin = make_bare_remote_repo();
        set_pull_head(origin.path(), 0, "never fetched");
        let (_holder, repo) = clone_of(&origin).await;

        for token in [None, Some(TOKEN)] {
            let err = repo.fetch_pull_head(0, token).await.unwrap_err();
            assert!(err.to_string().contains("Invalid PR number 0"), "{err}");
        }
        assert!(!has_ref(&repo, &Repository::pull_head_ref(0)));
    }

    #[tokio::test]
    async fn token_pull_head_fetch_rejects_non_https_origin_untouched() {
        let origin = make_bare_remote_repo();
        set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;
        let url_before = repo.get_remote_url("origin").await.unwrap();

        let err = repo.fetch_pull_head(7, Some(TOKEN)).await.unwrap_err();

        assert!(err.to_string().contains("requires HTTPS"), "{err}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), url_before);
        assert!(!has_ref(&repo, &Repository::pull_head_ref(7)));
    }

    #[tokio::test]
    async fn token_pull_head_fetch_restores_clean_url_on_failure() {
        let origin = make_bare_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, DEAD_HTTPS_URL);

        let err = repo.fetch_pull_head(7, Some(TOKEN)).await.unwrap_err();

        assert!(err.to_string().contains("git fetch failed"), "{err}");
        assert!(!err.to_string().contains(TOKEN), "token leaked: {err}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), DEAD_HTTPS_URL);
    }

    #[tokio::test]
    async fn token_pull_head_fetch_runs_on_the_clean_url_and_stores_no_token() {
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;
        let clean_url = "https://example.invalid/org/repo.git";
        route_https_origin_to(&repo, clean_url, &origin);

        repo.fetch_pull_head(7, Some(TOKEN)).await.unwrap();
        assert_eq!(local_pull_head(&repo, 7), head);
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), clean_url);

        // A missing PR fails through the same path: named, token-free.
        let err = repo.fetch_pull_head(8, Some(TOKEN)).await.unwrap_err();
        assert!(
            err.to_string().contains("PR #8 head not found on origin"),
            "{err}"
        );
        assert!(!err.to_string().contains(TOKEN), "token leaked: {err}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), clean_url);

        assert_no_token_stored(&repo, TOKEN);
    }

    // -------------------------------------------------------------------------
    // Commit checks (`has_commit`, `commit_of`, `verify_head`)
    // -------------------------------------------------------------------------

    #[tokio::test]
    async fn has_commit_finds_only_local_commit_objects() {
        let origin = make_bare_remote_repo();
        let pull_head = set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;
        let head = repo.get_head_commit().await.unwrap();
        let tree = git_stdout(repo.path(), &["rev-parse", "HEAD^{tree}"]);

        assert!(repo.has_commit(&head).await.unwrap());
        assert!(
            repo.has_commit(&head.to_ascii_uppercase()).await.unwrap(),
            "any case"
        );
        assert!(
            !repo.has_commit(&tree).await.unwrap(),
            "a tree is no commit"
        );
        assert!(
            !repo.has_commit(&pull_head).await.unwrap(),
            "not fetched yet"
        );
        repo.fetch_pull_head(7, None).await.unwrap();
        assert!(repo.has_commit(&pull_head).await.unwrap());
    }

    #[tokio::test]
    async fn has_commit_refuses_anything_but_a_full_sha() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let head = repo.get_head_commit().await.unwrap();

        for bad in [&head[..7], "main", "HEAD", "--all", "", &format!("{head}x")] {
            let err = repo.has_commit(bad).await.unwrap_err();
            assert!(
                err.to_string().contains("is not a full commit SHA"),
                "{err}"
            );
        }
        let err = repo.has_commit("a\u{1b}b").await.unwrap_err();
        assert!(err.to_string().contains("a\\u{1b}b"), "escaped: {err}");
    }

    #[tokio::test]
    async fn commit_of_peels_a_ref_to_its_full_sha() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let tagged = git_stdout(repo.path(), &["rev-parse", "v2.0.0^{commit}"]);

        // An annotated tag peels to its commit.
        assert_eq!(repo.commit_of("refs/tags/v2.0.0").await.unwrap(), tagged);
        let err = repo.commit_of("refs/apvm/pull/7").await.unwrap_err();
        assert!(err.to_string().contains("names no commit"), "{err}");
        // Anything but a fully qualified ref is refused before git, so an
        // option-looking or DWIM name never reaches it.
        for bad in ["--all", "HEAD", "main", "v2.0.0"] {
            let err = repo.commit_of(bad).await.unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("'{bad}' is not a fully qualified ref")),
                "{err}"
            );
        }
    }

    #[tokio::test]
    async fn verify_head_names_both_commits_on_a_mismatch() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let head = repo.get_head_commit().await.unwrap();
        let other = git_stdout(repo.path(), &["rev-parse", "v1.0.0"]);

        repo.verify_head(&head).await.unwrap();
        repo.verify_head(&head.to_ascii_uppercase()).await.unwrap();
        let err = repo.verify_head(&other).await.unwrap_err();
        assert!(matches!(err, Error::Git(_)), "{err:?}");
        assert_eq!(
            err.to_string(),
            format!("Git error: checked out {head} but expected {other}")
        );
        // A prefix is not the commit.
        assert!(repo.verify_head(&head[..7]).await.is_err());
    }

    // -------------------------------------------------------------------------
    // The token over real HTTP (loopback dumb-HTTP server, no network)
    // -------------------------------------------------------------------------

    /// The `Authorization` header git must send for `token`.
    fn expected_header(token: &str) -> String {
        format!("Basic {}", crate::git::auth::credential(token))
    }

    /// Token auth for the loopback `server` (the public API accepts HTTPS
    /// only; the header mechanism is the same for HTTP).
    fn server_auth(server: &HttpGitServer, token: &str) -> TokenAuth {
        TokenAuth::new(&server.scope(), token, None).unwrap()
    }

    #[tokio::test]
    async fn token_clone_fetch_pull_and_pull_head_send_the_header_and_store_nothing() {
        let origin = make_remote_repo();
        let server = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::Private(expected_header(TOKEN)),
        );
        let auth = server_auth(&server, TOKEN);
        let holder = TempDir::new().unwrap();

        let repo = Repository::run_clone(&server.url(), &holder.path().join("c"), Some(&auth))
            .await
            .unwrap();
        let cloned = server.authorizations().len();
        // Control: the server really demands the header.
        let err = repo.run_fetch(None).await.unwrap_err();
        assert!(err.to_string().contains("git fetch failed"), "{err}");
        let controlled = server.authorizations().len();

        let new_tip = commit_change(origin.path(), "four", "2025-02-01T10:00:00");
        let pr_head = set_pull_head(origin.path(), 7, "fork work");
        git(
            origin.path(),
            &["update-server-info"],
            "2025-02-01T10:00:00",
        );
        repo.run_fetch(Some(&auth)).await.unwrap();
        repo.run_pull(Some(&auth)).await.unwrap();
        repo.run_fetch_pull_head(7, Some(&auth)).await.unwrap();

        assert_eq!(repo.get_head_commit().await.unwrap(), new_tip);
        assert_eq!(local_pull_head(&repo, 7), pr_head);
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), server.url());
        // Every authenticated request carried exactly the header.
        let headers = server.authorizations();
        let expected = vec![expected_header(TOKEN)];
        let (clone, rest) = headers.split_at(cloned);
        let (control, authenticated) = rest.split_at(controlled - cloned);
        assert!(
            !clone.is_empty() && clone.iter().all(|h| *h == expected),
            "{headers:?}"
        );
        assert!(
            !control.is_empty() && control.iter().all(Vec::is_empty),
            "{headers:?}"
        );
        assert!(
            authenticated.len() >= 3 && authenticated.iter().all(|h| *h == expected),
            "{headers:?}"
        );
        assert_no_token_stored(&repo, TOKEN);
    }

    #[tokio::test]
    async fn a_rejected_token_fails_without_prompting_storing_or_leaking() {
        let origin = make_remote_repo();
        let server = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::Private(expected_header("the-right-token")),
        );
        let auth = server_auth(&server, TOKEN);
        let holder = TempDir::new().unwrap();

        let err = Repository::run_clone(&server.url(), &holder.path().join("c"), Some(&auth))
            .await
            .map_err(|e| auth.redact_error(e))
            .err()
            .expect("must fail");

        let msg = err.to_string();
        assert!(msg.contains("git clone failed"), "{msg}");
        assert!(msg.contains("terminal prompts disabled"), "{msg}");
        assert!(msg.contains("the GitHub token was rejected"), "{msg}");
        assert!(!msg.contains(TOKEN), "token leaked: {msg}");
        for secret in [TOKEN.to_string(), expected_header(TOKEN)] {
            assert!(files_containing(holder.path(), &secret).is_empty());
        }
    }

    #[tokio::test]
    async fn inherited_git_config_is_kept_and_cannot_capture_the_token() {
        // A caller's GIT_CONFIG_COUNT entries (simulated on the command, as
        // inherited): an `insteadOf` rewrite that must keep working, and a
        // `store` helper the token must never reach.
        let origin = make_remote_repo();
        let server = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::Private(expected_header(TOKEN)),
        );
        let holder = TempDir::new().unwrap();
        let store = holder.path().join("credentials");
        let alias = "https://example.invalid/org/repo.git";
        let auth = TokenAuth::new(&server.scope(), TOKEN, Some(std::ffi::OsStr::new("2"))).unwrap();

        let mut cmd = crate::git::tokio_command();
        cmd.env("GIT_CONFIG_COUNT", "2")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", server.url()),
            )
            .env("GIT_CONFIG_VALUE_0", alias)
            .env("GIT_CONFIG_KEY_1", "credential.helper")
            .env(
                "GIT_CONFIG_VALUE_1",
                format!("store --file={}", store.display()),
            );
        auth.apply(&mut cmd);
        let dest = holder.path().join("c");
        let output = crate::process::output(cmd.arg("clone").arg(alias).arg(&dest))
            .await
            .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!store.exists(), "the store helper was run");
        assert!(
            server
                .authorizations()
                .iter()
                .all(|h| *h == [expected_header(TOKEN)])
        );
        assert_eq!(git_stdout(&dest, &["remote", "get-url", "origin"]), alias);
        assert!(files_containing(holder.path(), TOKEN).is_empty());
    }

    // Unix-only: the logging helper is a shell snippet with a Unix path.
    #[cfg(unix)]
    #[tokio::test]
    async fn credential_helpers_are_never_asked_even_when_the_token_is_rejected() {
        let origin = make_remote_repo();
        let server = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::Private(expected_header("the-right-token")),
        );
        let holder = TempDir::new().unwrap();
        let log = holder.path().join("helper.log");
        let helper = format!("!echo called >> '{}'; true", log.display());
        let clone = |auth: Option<TokenAuth>, dest: &str| {
            let mut cmd = crate::git::tokio_command();
            cmd.env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "credential.helper")
                .env("GIT_CONFIG_VALUE_0", &helper)
                .env("GIT_TERMINAL_PROMPT", "0");
            if let Some(auth) = &auth {
                auth.apply(&mut cmd);
            }
            cmd.arg("clone")
                .arg(server.url())
                .arg(holder.path().join(dest));
            cmd
        };

        let auth = TokenAuth::new(&server.scope(), TOKEN, Some(std::ffi::OsStr::new("1"))).unwrap();
        let out = crate::process::output(&mut clone(Some(auth), "a"))
            .await
            .unwrap();
        assert!(!out.status.success());
        assert!(!log.exists(), "a helper was asked with the token set");

        // Control: without the token's environment the helper is asked.
        let out = crate::process::output(&mut clone(None, "b")).await.unwrap();
        assert!(!out.status.success());
        assert!(log.exists(), "fixture: the helper should run");
    }

    #[tokio::test]
    async fn a_public_repository_never_sees_the_token_but_a_bad_one_would_break_it() {
        // GitHub serves a public repository anonymously but refuses a bad
        // `Authorization` header (checked live: 200 vs 401), so a stale token
        // must only be sent for private repositories.
        let origin = make_remote_repo();
        let server = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::Public(expected_header("the-right-token")),
        );
        let holder = TempDir::new().unwrap();

        // Public build: no token is passed, the clone succeeds.
        Repository::run_clone(&server.url(), &holder.path().join("public"), None)
            .await
            .unwrap();
        assert!(server.authorizations().iter().all(Vec::is_empty));

        // With the stale token the same clone fails, with the hint.
        let auth = server_auth(&server, TOKEN);
        let err = Repository::run_clone(&server.url(), &holder.path().join("private"), Some(&auth))
            .await
            .map_err(|e| auth.redact_error(e))
            .err()
            .expect("must fail");
        assert!(
            err.to_string().contains("the GitHub token was rejected"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_redirect_never_carries_the_header_to_another_host() {
        let origin = make_remote_repo();
        // Serves anyone: once redirected there, git keeps sending its extra
        // headers with every later request (curl drops them only on the
        // redirected request itself).
        let target = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::Public(expected_header(TOKEN)),
        );
        let base = target.scope();
        let redirector = HttpGitServer::start(
            &origin.path().join(".git"),
            Access::RedirectTo(base.trim_end_matches('/').to_string()),
        );
        let holder = TempDir::new().unwrap();

        let auth = server_auth(&redirector, TOKEN);
        let err = Repository::run_clone(&redirector.url(), &holder.path().join("a"), Some(&auth))
            .await
            .err()
            .expect("a redirect must fail");
        assert!(err.to_string().contains("git clone failed"), "{err}");
        assert!(target.authorizations().is_empty(), "redirect followed");

        // Control: the header alone (no followRedirects=false) follows the
        // redirect and reaches the other host.
        let mut cmd = crate::git::tokio_command();
        cmd.env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.{}.extraheader", redirector.scope()),
            )
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: {}", expected_header(TOKEN)),
            )
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("clone")
            .arg(redirector.url())
            .arg(holder.path().join("b"));
        crate::process::output(&mut cmd).await.unwrap();
        assert!(
            target
                .authorizations()
                .iter()
                .any(|h| *h == [expected_header(TOKEN)]),
            "fixture: git follows the redirect with the header: {:?}",
            target.authorizations()
        );
    }

    #[tokio::test]
    async fn the_token_goes_to_the_first_of_several_origin_urls() {
        // `git fetch` uses the first `remote.origin.url`; `config --get` would
        // return the last one.
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, "https://github.com/org/repo.git");
        git(
            repo.path(),
            &[
                "config",
                "--add",
                "remote.origin.url",
                "https://other.invalid/o/r.git",
            ],
            "2025-01-01T00:00:00",
        );

        assert_eq!(
            repo.get_remote_url("origin").await.unwrap(),
            "https://github.com/org/repo.git"
        );
        let auth = repo.origin_auth(TOKEN).await.unwrap();
        assert_eq!(header_key(&auth), "http.https://github.com/.extraheader");
    }
}

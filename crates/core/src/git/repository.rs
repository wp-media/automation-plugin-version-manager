//! Git repository operations.
//!
//! Uses the system `git` command for maximum compatibility with existing
//! authentication methods (SSH keys, credential helpers, etc.).

use std::path::{Path, PathBuf};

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

        let output = crate::process::output(super::tokio_command().args(["clone", url]).arg(path))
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

    /// Clone a repository with explicit token authentication.
    ///
    /// Use this for private repositories when you have a GitHub token.
    /// The token is embedded in the URL only during clone, then removed
    /// from the remote configuration for security.
    ///
    /// # Arguments
    ///
    /// * `url` - Repository HTTPS URL (must start with `https://`)
    /// * `token` - GitHub Personal Access Token or App token
    /// * `path` - Local path to clone into
    ///
    /// # Security
    ///
    /// - Token is NOT stored in the cloned repository
    /// - Token is NOT logged in error messages
    /// - Remote URL is reset to token-free URL after clone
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
        // Validate URL format
        if !url.starts_with("https://") {
            return Err(Error::Git(
                "Token authentication requires HTTPS URL (not SSH)".to_string(),
            ));
        }

        tracing::info!("Cloning {} into {} (with token auth)", url, path.display());

        // Embed token in URL: https://github.com/... → https://x-access-token:{token}@github.com/...
        let authenticated_url =
            url.replacen("https://", &format!("https://x-access-token:{token}@"), 1);

        let output = crate::process::output(
            super::tokio_command()
                .args(["clone", &authenticated_url])
                .arg(path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // SECURITY: Never expose the token in error messages
            let safe_stderr = stderr.replace(token, "[REDACTED]");
            return Err(Error::Git(format!("git clone failed: {safe_stderr}")));
        }

        let repo = Self {
            path: path.to_path_buf(),
        };

        // SECURITY: Remove token from stored remote URL
        repo.set_remote_url("origin", url).await?;

        tracing::debug!("Clone completed successfully (token removed from remote)");

        Ok(repo)
    }

    /// Get the repository path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fetch updates from all remotes.
    ///
    /// This fetches all branches and prunes deleted remote branches.
    pub async fn fetch(&self) -> Result<()> {
        tracing::debug!("Fetching updates in {}", self.path.display());

        let output = crate::process::output(
            super::tokio_command()
                .args(["fetch", "--all", "--prune"])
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

    /// Fetch with token authentication: [`fetch`](Self::fetch) with `origin`
    /// temporarily set to the token-bearing URL, which is always restored
    /// (also on error); the token is redacted from errors.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] for a non-HTTPS `origin` (nothing run) or a failed
    /// fetch or remote-URL change.
    pub async fn fetch_with_token(&self, token: &str) -> Result<()> {
        self.with_token_remote(token, || self.fetch()).await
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
    /// * `token` - Token for an HTTPS `origin`, swapped in exactly as by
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
        match token {
            Some(token) => {
                self.with_token_remote(token, || self.run_fetch_pull_head(number))
                    .await
            }
            None => self.run_fetch_pull_head(number).await,
        }
    }

    /// The local ref [`fetch_pull_head`](Self::fetch_pull_head) stores PR
    /// `number`'s head in: `refs/apvm/pull/<N>`.
    pub fn pull_head_ref(number: u64) -> String {
        format!("refs/apvm/pull/{number}")
    }

    /// Run `git fetch origin +refs/pull/<N>/head:refs/apvm/pull/<N>` with
    /// whatever URL `origin` has now.
    ///
    /// `LC_ALL=C` keeps git's messages in English, so a missing PR head is
    /// recognized whatever the user's locale.
    ///
    /// # Errors
    ///
    /// [`Error::Git`]: `PR #N head not found on origin` for a missing ref,
    /// else `git fetch failed: <stderr>`.
    async fn run_fetch_pull_head(&self, number: u64) -> Result<()> {
        let refspec = format!("+refs/pull/{number}/head:{}", Self::pull_head_ref(number));
        tracing::debug!("git fetch origin {refspec} in {}", self.path.display());

        let output = crate::process::output(
            super::tokio_command()
                .args(["fetch", "origin", &refspec])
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

    /// Run `op` with `origin` temporarily pointing at its token-bearing URL.
    ///
    /// The one place the token touches the remote: the clean URL is
    /// **always** restored (also when `op` or the swap fails), and the token
    /// is **always** redacted from the returned errors.
    ///
    /// # Arguments
    ///
    /// * `token` - GitHub token embedded as `x-access-token:<token>@`
    /// * `op` - The git operation to run against `origin`
    ///
    /// # Returns
    ///
    /// `op`'s value.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `origin` is not HTTPS (nothing changed), or the
    /// swap, `op` or the restore fails; `op`'s error wins over the restore's.
    async fn with_token_remote<T, F, Fut>(&self, token: &str, op: F) -> Result<T>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let original_url = self.get_remote_url("origin").await?;
        if !original_url.starts_with("https://") {
            return Err(Error::Git(
                "Token authentication requires HTTPS remote URL".to_string(),
            ));
        }

        let auth_url =
            original_url.replacen("https://", &format!("https://x-access-token:{token}@"), 1);
        let result = match self.set_remote_url("origin", &auth_url).await {
            Ok(()) => op().await,
            Err(e) => Err(e),
        };
        // Restore even when the swap failed: it may have half-applied.
        let restore_result = self.set_remote_url("origin", &original_url).await;

        let value = result.map_err(|e| redact_token(e, token))?;
        restore_result.map_err(|e| redact_token(e, token))?;
        Ok(value)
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
        tracing::debug!("Pulling latest changes in {}", self.path.display());

        let output = crate::process::output(
            super::tokio_command()
                .args(["pull", "--ff-only"])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git pull: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git pull failed: {stderr}")));
        }

        Ok(())
    }

    /// Pull with token authentication: [`pull`](Self::pull) with `origin`
    /// temporarily set to the token-bearing URL, which is always restored
    /// (also on error); the token is redacted from errors.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] for a non-HTTPS `origin` (nothing run) or a failed
    /// pull or remote-URL change.
    pub async fn pull_with_token(&self, token: &str) -> Result<()> {
        self.with_token_remote(token, || self.pull()).await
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

    /// Set the URL for a remote.
    async fn set_remote_url(&self, remote: &str, url: &str) -> Result<()> {
        let output = crate::process::output(
            super::tokio_command()
                .args(["remote", "set-url", remote, url])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to set remote URL: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git remote set-url failed: {stderr}")));
        }

        Ok(())
    }

    /// Get the URL for a remote.
    async fn get_remote_url(&self, remote: &str) -> Result<String> {
        let output = crate::process::output(
            super::tokio_command()
                .args(["remote", "get-url", remote])
                .current_dir(&self.path),
        )
        .await
        .map_err(|e| Error::Git(format!("Failed to get remote URL: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Git(format!("git remote get-url failed: {stderr}")));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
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

/// Replace `token` with `[REDACTED]` in an [`Error::Git`] message; other
/// errors (which never carry git output) and an empty token pass unchanged.
///
/// # Arguments
///
/// * `err` - The error to clean
/// * `token` - The secret to remove
///
/// # Returns
///
/// `err` without the token.
fn redact_token(err: Error, token: &str) -> Error {
    match err {
        Error::Git(msg) if !token.is_empty() => Error::Git(msg.replace(token, "[REDACTED]")),
        other => other,
    }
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
        commit_change, file_url, git, git_stdout, make_bare_remote_repo, make_remote_repo,
        set_pull_head,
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
        let url = format!("file://{}/nope", missing.path().display());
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

    // Unix-only: on Windows `file_url` embeds a backslash path, which would
    // become the `url.<base>.insteadOf` config subsection — untested there.
    #[cfg(unix)]
    #[tokio::test]
    async fn token_fetch_and_pull_authenticate_then_restore_clean_url() {
        // Route the exact token-bearing URL to the local origin with a
        // repo-local `insteadOf`, so the success path runs hermetically.
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        let clean_url = "https://example.invalid/org/repo.git";
        let auth_url = format!("https://x-access-token:{TOKEN}@example.invalid/org/repo.git");
        set_origin(&repo, clean_url);
        git(
            repo.path(),
            &[
                "config",
                &format!("url.{}.insteadOf", file_url(&origin)),
                &auth_url,
            ],
            "2025-01-01T00:00:00",
        );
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

        let config = std::fs::read_to_string(repo.path().join(".git/config")).unwrap();
        assert!(
            !config.contains(&format!("url = {auth_url}")),
            "token-bearing remote URL persisted"
        );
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

    // Unix-only for the same reason as
    // `token_fetch_and_pull_authenticate_then_restore_clean_url`.
    #[cfg(unix)]
    #[tokio::test]
    async fn token_pull_head_fetch_authenticates_then_restores_clean_url() {
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let (_holder, repo) = clone_of(&origin).await;
        let clean_url = "https://example.invalid/org/repo.git";
        let auth_url = format!("https://x-access-token:{TOKEN}@example.invalid/org/repo.git");
        set_origin(&repo, clean_url);
        git(
            repo.path(),
            &[
                "config",
                &format!("url.{}.insteadOf", file_url(&origin)),
                &auth_url,
            ],
            "2025-01-01T00:00:00",
        );

        repo.fetch_pull_head(7, Some(TOKEN)).await.unwrap();
        assert_eq!(local_pull_head(&repo, 7), head);
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), clean_url);

        // A missing PR fails through the same path: named, URL clean.
        let err = repo.fetch_pull_head(8, Some(TOKEN)).await.unwrap_err();
        assert!(
            err.to_string().contains("PR #8 head not found on origin"),
            "{err}"
        );
        assert!(!err.to_string().contains(TOKEN), "token leaked: {err}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), clean_url);

        let config = std::fs::read_to_string(repo.path().join(".git/config")).unwrap();
        assert!(
            !config.contains(&format!("url = {auth_url}")),
            "token-bearing remote URL persisted"
        );
    }

    #[tokio::test]
    async fn with_token_remote_redacts_errors_and_restores_the_url() {
        // git usually strips credentials from its messages; the helper must
        // not rely on that, whatever the operation reports.
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, DEAD_HTTPS_URL);

        let err = repo
            .with_token_remote(TOKEN, || async {
                let seen = repo.get_remote_url("origin").await?;
                assert!(seen.contains(TOKEN), "op runs on the token URL: {seen}");
                Err::<(), _>(Error::Git(format!("failed for {seen}")))
            })
            .await
            .unwrap_err();

        let msg = err.to_string();
        assert!(!msg.contains(TOKEN), "token leaked: {msg}");
        assert!(msg.contains("x-access-token:[REDACTED]@127.0.0.1"), "{msg}");
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), DEAD_HTTPS_URL);
    }

    #[tokio::test]
    async fn with_token_remote_returns_the_operation_value() {
        let origin = make_remote_repo();
        let (_holder, repo) = clone_of(&origin).await;
        set_origin(&repo, DEAD_HTTPS_URL);

        let value = repo
            .with_token_remote(TOKEN, || async { Ok(42) })
            .await
            .unwrap();

        assert_eq!(value, 42);
        assert_eq!(repo.get_remote_url("origin").await.unwrap(), DEAD_HTTPS_URL);
    }

    #[test]
    fn redact_token_cleans_git_errors_only() {
        let redacted = redact_token(Error::Git(format!("a {TOKEN} b {TOKEN}")), TOKEN);
        assert_eq!(redacted.to_string(), "Git error: a [REDACTED] b [REDACTED]");

        // An empty token must not splice `[REDACTED]` between every char.
        let untouched = redact_token(Error::Git("abc".to_string()), "");
        assert_eq!(untouched.to_string(), "Git error: abc");

        let other = redact_token(Error::RepositoryNotFound("/x".into()), TOKEN);
        assert!(matches!(other, Error::RepositoryNotFound(_)), "{other}");
    }
}

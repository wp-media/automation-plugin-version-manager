//! Build workspace management using temporary directories.
//!
//! Provides isolated workspaces for builds using temp directories that are
//! automatically cleaned up when the workspace is dropped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tempfile::Builder;
use tokio::sync::OnceCell;

use crate::build::fs::{create_output_dir, naming};
use crate::error::{Error, Result};

use super::repository::Repository;
use super::scratch::ScratchDir;

/// Clone directory name for a repository URL with no usable last segment
/// (see `BuildWorkspace::repo_name_from_url`).
const FALLBACK_REPO_NAME: &str = "repo";

/// An isolated workspace for a single build operation.
///
/// Uses a temporary directory that is automatically cleaned up when dropped.
/// This ensures no leftover files even if the build fails or panics.
///
/// # Lifecycle
///
/// ```text
/// 1. new()           → Creates temp dir with consumer-provided namespace prefix
/// 2. clone_repo()    → Clones repository into workspace
/// 3. [build runs]    → Artifacts created in workspace
/// 4. collect_to()    → Moves artifacts to output directory
/// 5. Drop            → Temp dir automatically deleted
/// ```
///
/// # Example
///
/// ```ignore
/// let workspace = BuildWorkspace::new("myapp", "https://github.com/...", None)?;
/// workspace.clone_repo().await?;
/// let repo = workspace.repository();
///
/// // ... run build ...
///
/// // Move artifacts to output before workspace is dropped
/// workspace.collect_artifacts(&artifact_paths, output_dir)?;
/// // workspace automatically cleaned up here
/// ```
pub struct BuildWorkspace {
    /// The temporary directory (auto-cleaned on drop).
    temp_dir: ScratchDir,
    /// Repository URL to clone.
    repo_url: String,
    /// Repository name (derived from URL).
    repo_name: String,
    /// GitHub token for private repository access.
    github_token: Option<String>,
    /// Cached repository handle after cloning. An async cell, so concurrent
    /// [`clone_repo`](Self::clone_repo) calls wait for one clone instead of
    /// racing two `git clone`s into the same directory.
    repository: OnceCell<Repository>,
}

impl BuildWorkspace {
    /// Create a new isolated build workspace.
    ///
    /// Creates a temporary directory with a consumer-provided namespace prefix
    /// for easier identification in `/tmp` or system temp directory.
    ///
    /// # Arguments
    ///
    /// * `namespace` - Prefix for the temp directory (e.g., "myapp", "backwpup-build")
    /// * `repo_url` - Repository URL to clone
    /// * `github_token` - Optional GitHub token for cloning private repositories
    ///
    /// # Directory Naming
    ///
    /// The temp directory will be named like:
    /// - `{namespace}-XXXXXX` (e.g., `myapp-a1b2c3`)
    ///
    /// The repository will be cloned inside as `{namespace}-XXXXXX/{repo_name}/`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let workspace = BuildWorkspace::new(
    ///     "backwpup-build",
    ///     "https://github.com/inpsyde/backwpup.git",
    ///     Some("ghp_token"),
    /// )?;
    /// // Creates: /tmp/backwpup-build-XXXXXX/backwpup/
    /// ```
    pub fn new(namespace: &str, repo_url: &str, github_token: Option<&str>) -> Result<Self> {
        // Not through `with_repo_name`'s validation: a URL-derived name has
        // always been used as is.
        Self::create(
            namespace,
            repo_url,
            Self::repo_name_from_url(repo_url),
            github_token,
        )
    }

    /// Create a workspace whose clone directory is named `repo_name`
    /// instead of being derived from `source`'s last path segment.
    ///
    /// Local builds clone a developer's directory, whose name may hold
    /// spaces or shell metacharacters (`my repo;x`) that builders splice
    /// into shell commands; they pass the registry repository's name
    /// instead.
    ///
    /// # Arguments
    ///
    /// * `namespace` - Prefix for the temp directory
    /// * `source` - What [`clone_repo`](Self::clone_repo) clones (a URL),
    ///   or the local repository root, for logs
    /// * `repo_name` - The clone directory's name inside the temp directory
    /// * `github_token` - Optional token for cloning private repositories
    ///
    /// # Errors
    ///
    /// [`Error::Build`] when `repo_name` is not a single normal path
    /// component (empty, `.`, `..`, or containing a separator), so the clone
    /// always lands directly inside the temp directory; [`Error::Io`] when
    /// the temp directory cannot be created.
    pub fn with_repo_name(
        namespace: &str,
        source: &str,
        repo_name: &str,
        github_token: Option<&str>,
    ) -> Result<Self> {
        if !Self::is_single_component(repo_name) {
            return Err(Error::Build(format!(
                "invalid clone directory name '{}'",
                apvm_sites::printable(repo_name)
            )));
        }
        Self::create(namespace, source, repo_name.to_string(), github_token)
    }

    /// Create the temp directory `{namespace}-XXXXXX` and the workspace
    /// around it (the shared tail of [`new`](Self::new) and
    /// [`with_repo_name`](Self::with_repo_name)).
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the temp directory cannot be created.
    fn create(
        namespace: &str,
        source: &str,
        repo_name: String,
        github_token: Option<&str>,
    ) -> Result<Self> {
        let temp_dir = Builder::new()
            .prefix(&format!("{namespace}-"))
            .tempdir()
            .map_err(Error::Io)?;

        tracing::debug!("Created build workspace: {}", temp_dir.path().display());

        Ok(Self {
            temp_dir: temp_dir.into(),
            repo_url: source.to_string(),
            repo_name,
            github_token: github_token.map(String::from),
            repository: OnceCell::new(),
        })
    }

    /// Whether `name` is exactly one normal path component on this
    /// platform (no separator, not `.` or `..`, not empty).
    fn is_single_component(name: &str) -> bool {
        let mut components = Path::new(name).components();
        matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        ) && !name.contains(['/', '\\'])
    }

    /// Restrict the temp directory to its owner (`0700` on Unix; a no-op
    /// elsewhere), so other local users can't read the build tree. Local
    /// builds call it before cloning, as the tree may hold uncommitted work.
    ///
    /// Needed: `tempfile` creates directories with the default mode
    /// (`0777` minus the umask, e.g. `0755`), not `0700`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the permissions cannot be changed.
    pub fn restrict_to_owner(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(self.path(), fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// Clone the local repository `source` into this workspace
    /// ([`LocalRepo::clone_into`](crate::git::LocalRepo::clone_into): no
    /// hardlinks, no checkout, no token), caching the handle as
    /// [`clone_repo`](Self::clone_repo) does.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the clone fails.
    pub async fn clone_local(&self, source: &super::LocalRepo) -> Result<&Repository> {
        self.repository
            .get_or_try_init(|| async { source.clone_into(&self.repo_path()).await })
            .await
    }

    /// Clone the repository into this workspace.
    ///
    /// The workspace's token authenticates the clone only for an `https://`
    /// repository URL; other transports (SSH, `file://`) use the system git's
    /// own authentication. [`fetch`](Self::fetch) and [`pull`](Self::pull)
    /// follow the same rule.
    ///
    /// # Returns
    ///
    /// A [`Repository`] handle for the cloned repository. The repository
    /// is cached, so calling this multiple times — even concurrently —
    /// clones once and returns the same handle. A failed clone is not
    /// cached: the next call tries again.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the clone fails.
    pub async fn clone_repo(&self) -> Result<&Repository> {
        self.repository.get_or_try_init(|| self.clone_now()).await
    }

    /// Clone the repository like [`clone_repo`](Self::clone_repo) (same
    /// token rule, same cached handle), but check nothing out
    /// ([`Repository::clone_without_checkout`]): the work tree stays empty
    /// until the caller checks out the one commit it means to build.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the clone fails.
    pub(crate) async fn clone_repo_without_checkout(&self) -> Result<&Repository> {
        self.repository
            .get_or_try_init(|| async {
                let path = self.repo_path();
                tracing::debug!(
                    "Cloning {} into {} (no checkout)",
                    self.repo_url,
                    path.display()
                );
                Repository::clone_without_checkout(&self.repo_url, &path, self.https_token()).await
            })
            .await
    }

    /// Clone the repository into [`repo_path`](Self::repo_path), with the
    /// token only for an HTTPS URL ([`clone_repo`](Self::clone_repo) caches
    /// the result).
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the clone fails.
    async fn clone_now(&self) -> Result<Repository> {
        let repo_path = self.repo_path();

        tracing::debug!("Cloning {} into {}", self.repo_url, repo_path.display());

        match self.https_token() {
            Some(token) => Repository::clone_with_token(&self.repo_url, token, &repo_path).await,
            None => Repository::clone(&self.repo_url, &repo_path).await,
        }
    }

    /// Get the cloned repository handle.
    ///
    /// # Panics
    ///
    /// Panics if `clone_repo()` has not been called first.
    pub fn repository(&self) -> &Repository {
        self.repository
            .get()
            .expect("repository() called before clone_repo()")
    }

    /// Get the workspace root path.
    pub fn path(&self) -> &Path {
        self.temp_dir.path()
    }

    /// Get the path where the repository is/will be cloned.
    pub fn repo_path(&self) -> PathBuf {
        self.temp_dir.path().join(&self.repo_name)
    }

    /// Create a [`crate::build::BuildContext`] from this workspace.
    ///
    /// Maps the workspace's directory structure to the build context:
    /// - `workspace_dir` → the temp directory root ([`path()`](Self::path))
    /// - `repo_dir` → the cloned repository inside it ([`repo_path()`](Self::repo_path))
    ///
    /// # Example
    ///
    /// ```ignore
    /// let workspace = BuildWorkspace::new("wp-rocket", "https://...", None)?;
    /// workspace.clone_repo().await?;
    ///
    /// let context = workspace.to_build_context();
    /// // context.workspace_dir() == /tmp/wp-rocket-XXXXXX/
    /// // context.repo_dir()      == /tmp/wp-rocket-XXXXXX/wp-rocket/
    /// ```
    pub fn to_build_context(&self) -> crate::build::BuildContext {
        crate::build::BuildContext::new(self.repo_path(), self.temp_dir.path().to_path_buf())
    }

    /// Fetch updates for the repository. The workspace's token is used only
    /// for an `https://` repository URL, exactly as in
    /// [`clone_repo`](Self::clone_repo).
    pub async fn fetch(&self) -> Result<()> {
        let repo = self.repository();
        match self.https_token() {
            Some(token) => repo.fetch_with_token(token).await,
            None => repo.fetch().await,
        }
    }

    /// Pull latest changes. The workspace's token is used only for an
    /// `https://` repository URL, exactly as in [`clone_repo`](Self::clone_repo).
    pub async fn pull(&self) -> Result<()> {
        let repo = self.repository();
        match self.https_token() {
            Some(token) => repo.pull_with_token(token).await,
            None => repo.pull().await,
        }
    }

    /// Fetch PR `number`'s head into `refs/apvm/pull/<N>`
    /// ([`Repository::fetch_pull_head`]). The workspace's token is used only
    /// for an `https://` repository URL, exactly as in [`fetch`](Self::fetch).
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when [`clone_repo`](Self::clone_repo) has not run yet,
    /// or as [`Repository::fetch_pull_head`].
    pub async fn fetch_pull_request(&self, number: u64) -> Result<()> {
        let repo = self.cloned_repository("fetch_pull_request()")?;
        repo.fetch_pull_head(number, self.https_token()).await
    }

    /// The cloned repository handle, without panicking: the fallible
    /// counterpart of [`repository`](Self::repository).
    ///
    /// # Arguments
    ///
    /// * `caller` - What needs the repository, named in the error
    ///
    /// # Errors
    ///
    /// [`Error::Git`] `<caller> called before clone_repo()` when
    /// [`clone_repo`](Self::clone_repo) has not succeeded yet.
    pub(crate) fn cloned_repository(&self, caller: &str) -> Result<&Repository> {
        self.repository
            .get()
            .ok_or_else(|| Error::Git(format!("{caller} called before clone_repo()")))
    }

    /// Get the GitHub token if available.
    pub fn github_token(&self) -> Option<&str> {
        self.github_token.as_deref()
    }

    /// The token to authenticate git operations with: only for an `https://`
    /// repository URL. Other transports (SSH, `file://`) use the system git's
    /// own authentication, so clone, fetch and pull all follow one rule.
    ///
    /// # Returns
    ///
    /// The token, or `None` without one or for a non-HTTPS URL.
    fn https_token(&self) -> Option<&str> {
        self.github_token
            .as_deref()
            .filter(|_| self.repo_url.starts_with("https://"))
    }

    /// Collect artifacts from the workspace to an output directory.
    ///
    /// Moves files from the workspace to the specified output directory.
    /// This should be called before the workspace is dropped to preserve artifacts.
    ///
    /// # Arguments
    ///
    /// * `artifact_paths` - Paths to artifacts within the workspace
    /// * `output_dir` - Destination directory for artifacts
    ///
    /// # Returns
    ///
    /// Vector of paths to the collected artifacts in the output directory.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], naming the path, when `output_dir` cannot be created or
    /// an artifact cannot be written there; [`Error::Build`] for an artifact
    /// path without a file name.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let workspace = BuildWorkspace::new("apvm", Some("backwpup"), None)?;
    /// // ... build produces artifacts ...
    ///
    /// let artifacts = vec![
    ///     workspace.path().join("backwpup-5.1.0.zip"),
    ///     workspace.path().join("backwpup-pro-5.1.0.zip"),
    /// ];
    ///
    /// let collected = workspace.collect_artifacts(&artifacts, "/output")?;
    /// // Artifacts are now in /output/, workspace will be cleaned up on drop
    /// ```
    pub fn collect_artifacts<P: AsRef<Path>>(
        &self,
        artifact_paths: &[PathBuf],
        output_dir: P,
    ) -> Result<Vec<PathBuf>> {
        let output_dir = output_dir.as_ref();
        create_output_dir(output_dir)?;

        let mut collected = Vec::with_capacity(artifact_paths.len());

        for src in artifact_paths {
            if !src.exists() {
                tracing::warn!("Artifact not found, skipping: {}", src.display());
                continue;
            }

            let filename = src
                .file_name()
                .ok_or_else(|| Error::Build(format!("Invalid artifact path: {}", src.display())))?;

            let dest = output_dir.join(filename);

            // Try rename first (fast, same filesystem); if it fails (e.g.,
            // cross-device), copy instead.
            if fs::rename(src, &dest).is_err() {
                copy_into(src, output_dir, &dest)
                    .map_err(|error| naming("Failed to write artifact", &dest, &error))?;
                let _ = fs::remove_file(src);
            }

            tracing::debug!("Collected artifact: {}", dest.display());
            collected.push(dest);
        }

        Ok(collected)
    }

    /// Extract the repository name from a URL: the clone's directory name
    /// inside the workspace.
    ///
    /// The last segment after any `/`, `\` or `:` (trailing separators and
    /// `.git` dropped): one component with no `/`, `\` or `:`, never empty,
    /// `.` or `..`, so [`repo_path`](Self::repo_path) cannot escape the
    /// workspace. Names special to a platform (Windows `CON`, `repo.`) pass
    /// through, harmlessly. A URL without a usable segment gets
    /// [`FALLBACK_REPO_NAME`].
    ///
    /// Examples:
    /// - `https://github.com/org/repo.git` → `repo`
    /// - `https://github.com/org/repo` → `repo`
    /// - `git@github.com:org/repo.git` → `repo`
    /// - `file:///C:/tmp/.tmpX` and `file://C:\tmp\.tmpX` → `.tmpX`
    fn repo_name_from_url(url: &str) -> String {
        let is_separator = |c: char| matches!(c, '/' | '\\' | ':');
        let name = url
            .trim_end_matches(['/', '\\'])
            .trim_end_matches(".git")
            .rsplit(is_separator)
            .next()
            .unwrap_or_default();
        match name {
            "" | "." | ".." => FALLBACK_REPO_NAME.to_string(),
            name => name.to_string(),
        }
    }
}

/// Copy `src` to `dest`, a file of the directory `dir`: to a temporary file
/// in `dir` first, then renamed, so `dest` is never seen half-written.
///
/// # Errors
///
/// The system's error, without a path; the temporary file is removed.
fn copy_into(src: &Path, dir: &Path, dest: &Path) -> io::Result<()> {
    // Not `tempfile_in`: its errors name the temporary file.
    let tmp = Builder::new()
        .prefix(".apvm-artifact-")
        .suffix(".tmp")
        .make_in(dir, create_private)?;
    fs::copy(src, tmp.path())?;
    tmp.as_file().sync_all()?;
    fs::rename(tmp.path(), dest)
}

/// Create the file `path`, which must not exist, readable on Unix by its
/// owner only.
///
/// # Errors
///
/// The system's error; `AlreadyExists` when there is something at `path`.
fn create_private(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

impl Drop for BuildWorkspace {
    fn drop(&mut self) {
        // The directory removes itself, but we log it for debugging
        tracing::debug!(
            "Cleaning up build workspace: {}",
            self.temp_dir.path().display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_creates_temp_dir() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        assert!(workspace.path().exists());
        assert!(workspace.path().is_dir());
    }

    #[test]
    fn workspace_with_namespace_prefix() {
        let workspace =
            BuildWorkspace::new("myapp-build", "https://github.com/org/repo.git", None).unwrap();
        let path_str = workspace.path().to_string_lossy();
        assert!(path_str.contains("myapp-build-"));
    }

    #[test]
    fn workspace_cleaned_on_drop() {
        let path = {
            let workspace =
                BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
            workspace.path().to_path_buf()
        };
        // After drop, temp dir should be gone
        assert!(!path.exists());
    }

    #[test]
    fn repo_name_from_url_https() {
        assert_eq!(
            BuildWorkspace::repo_name_from_url("https://github.com/org/repo.git"),
            "repo"
        );
    }

    #[test]
    fn repo_name_from_url_https_no_git() {
        assert_eq!(
            BuildWorkspace::repo_name_from_url("https://github.com/org/repo"),
            "repo"
        );
    }

    #[test]
    fn repo_name_from_url_trailing_slash() {
        assert_eq!(
            BuildWorkspace::repo_name_from_url("https://github.com/org/repo/"),
            "repo"
        );
    }

    #[test]
    fn collect_artifacts_moves_files() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let output_dir = tempfile::tempdir().unwrap();

        // Create a test file in workspace
        let test_file = workspace.path().join("test-artifact.zip");
        fs::write(&test_file, b"test content").unwrap();

        // Collect it
        let collected = workspace
            .collect_artifacts(std::slice::from_ref(&test_file), output_dir.path())
            .unwrap();

        // File should be in output, not in workspace
        assert_eq!(collected.len(), 1);
        assert!(collected[0].exists());
        assert!(!test_file.exists());
        assert_eq!(fs::read_to_string(&collected[0]).unwrap(), "test content");
    }

    #[test]
    fn repo_name_from_url_scp_style_ssh() {
        assert_eq!(
            BuildWorkspace::repo_name_from_url("git@github.com:org/repo.git"),
            "repo"
        );
    }

    #[test]
    fn repo_name_from_url_takes_the_last_segment_of_any_file_url_form() {
        // Windows forms run on every platform: the name is pure string work.
        for url in [
            "file:///tmp/.tmpAb1",
            "file:///C:/Users/RUNNER~1/AppData/Local/Temp/.tmpAb1",
            r"file://C:\Users\RUNNER~1\AppData\Local\Temp\.tmpAb1",
            r"file://C:\Temp\.tmpAb1\",
        ] {
            assert_eq!(BuildWorkspace::repo_name_from_url(url), ".tmpAb1", "{url}");
        }
    }

    #[test]
    fn repo_name_from_url_splits_on_a_colon_without_a_slash() {
        assert_eq!(
            BuildWorkspace::repo_name_from_url("git@host:repo.git"),
            "repo"
        );
        assert_eq!(BuildWorkspace::repo_name_from_url("C:repo"), "repo");
    }

    #[test]
    fn repo_name_from_url_falls_back_when_no_plain_segment_is_left() {
        for url in [
            "",
            "/",
            "file:///",
            "https://github.com/org/.git",
            "https://github.com/org/..",
            "https://github.com/org/.",
            r"C:\",
            "C:",
        ] {
            assert_eq!(
                BuildWorkspace::repo_name_from_url(url),
                FALLBACK_REPO_NAME,
                "{url:?}"
            );
        }
    }

    #[test]
    fn repo_path_stays_inside_the_workspace_for_an_absolute_windows_path_url() {
        // The CI bug: the whole `C:\...` path as the name made `join` replace
        // the workspace root (on Windows), cloning into the origin itself.
        let workspace = BuildWorkspace::new(
            "test",
            r"file://C:\Users\RUNNER~1\AppData\Local\Temp\.tmpAb1",
            None,
        )
        .unwrap();
        assert_eq!(workspace.repo_path(), workspace.path().join(".tmpAb1"));
    }

    #[test]
    fn workspace_exposes_token_and_repo_path() {
        let workspace = BuildWorkspace::new(
            "test",
            "https://github.com/org/my-plugin.git",
            Some("ghp_x"),
        )
        .unwrap();
        assert_eq!(workspace.github_token(), Some("ghp_x"));
        assert_eq!(workspace.repo_path(), workspace.path().join("my-plugin"));

        let anonymous =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        assert_eq!(anonymous.github_token(), None);
    }

    #[test]
    fn to_build_context_maps_workspace_and_repo_dirs() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/my-plugin.git", None).unwrap();
        let context = workspace.to_build_context();
        assert_eq!(context.workspace_dir(), workspace.path());
        assert_eq!(context.repo_dir(), workspace.repo_path());
    }

    #[test]
    #[should_panic(expected = "repository() called before clone_repo()")]
    fn repository_before_clone_panics() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let _ = workspace.repository();
    }

    #[test]
    fn collect_artifacts_skips_missing_and_creates_output_dir() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let out = tempfile::tempdir().unwrap();
        let output_dir = out.path().join("nested/out");
        let present = workspace.path().join("present.zip");
        fs::write(&present, b"ok").unwrap();
        let missing = workspace.path().join("missing.zip");

        let collected = workspace
            .collect_artifacts(&[missing, present], &output_dir)
            .unwrap();

        // A missing artifact is skipped (warned), not fatal for the rest.
        assert_eq!(collected, vec![output_dir.join("present.zip")]);
        assert_eq!(fs::read(&collected[0]).unwrap(), b"ok");
    }

    #[test]
    fn collect_artifacts_replaces_stale_output_file() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("a.zip"), b"stale").unwrap();
        let src = workspace.path().join("a.zip");
        fs::write(&src, b"fresh").unwrap();

        workspace
            .collect_artifacts(std::slice::from_ref(&src), out.path())
            .unwrap();

        assert_eq!(fs::read(out.path().join("a.zip")).unwrap(), b"fresh");
    }

    #[test]
    fn collect_artifacts_rejects_path_without_file_name() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let out = tempfile::tempdir().unwrap();
        // Exists on disk but has no final file-name component.
        let bogus = workspace.path().join("..");

        let err = workspace
            .collect_artifacts(&[bogus], out.path())
            .unwrap_err();
        assert!(err.to_string().contains("Invalid artifact path"), "{err}");
    }

    #[test]
    fn collect_artifacts_failed_fallback_keeps_source_and_no_temp_files() {
        // A directory squatting on the destination name makes the fast
        // rename AND the copy-then-rename fallback fail. The artifact must
        // survive in the workspace and no `.apvm-artifact-*.tmp` may linger.
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let out = tempfile::tempdir().unwrap();
        fs::create_dir(out.path().join("a.zip")).unwrap();
        fs::write(out.path().join("a.zip/occupant"), b"x").unwrap();
        let src = workspace.path().join("a.zip");
        fs::write(&src, b"artifact").unwrap();

        assert!(
            workspace
                .collect_artifacts(std::slice::from_ref(&src), out.path())
                .is_err()
        );

        assert_eq!(fs::read(&src).unwrap(), b"artifact");
        let leftovers: Vec<_> = fs::read_dir(out.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".apvm-artifact-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    }

    #[test]
    fn collect_artifacts_names_the_output_directory_it_cannot_create() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let src = workspace.path().join("a.zip");
        fs::write(&src, b"artifact").unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        let system = fs::create_dir_all(file.path()).unwrap_err();

        let error = workspace
            .collect_artifacts(std::slice::from_ref(&src), file.path())
            .unwrap_err();

        let dir = file.path().display();
        assert_eq!(
            error.to_string(),
            format!("IO error: Failed to create output directory '{dir}': {system}")
        );
        assert!(matches!(error, Error::Io(error) if error.kind() == system.kind()));
        assert_eq!(fs::read(&src).unwrap(), b"artifact");
    }

    #[test]
    fn collect_artifacts_names_the_file_it_cannot_write() {
        let workspace =
            BuildWorkspace::new("test", "https://github.com/org/repo.git", None).unwrap();
        let src = workspace.path().join("a.zip");
        fs::write(&src, b"artifact").unwrap();
        // A directory in its place: a failure that root has too.
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("a.zip");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("occupant"), b"x").unwrap();
        let system = fs::rename(&src, &dest).unwrap_err();

        let error = workspace
            .collect_artifacts(std::slice::from_ref(&src), out.path())
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "IO error: Failed to write artifact '{}': {system}",
                dest.display()
            )
        );
        assert!(matches!(error, Error::Io(error) if error.kind() == system.kind()));
    }

    #[test]
    fn copy_into_a_directory_that_refuses_files_does_not_name_the_temporary_one() {
        let base = tempfile::tempdir().unwrap();
        let src = base.path().join("a.zip");
        fs::write(&src, b"artifact").unwrap();
        // Missing, so a file cannot be created there, whoever runs this.
        let dir = base.path().join("out");
        let system = fs::File::create(dir.join("a.zip")).unwrap_err();

        let error = copy_into(&src, &dir, &dir.join("a.zip")).unwrap_err();

        assert_eq!(error.kind(), system.kind());
        assert_eq!(error.to_string(), system.to_string());
    }

    #[test]
    fn copy_into_replaces_the_file_and_leaves_no_temporary_one() {
        let base = tempfile::tempdir().unwrap();
        let src = base.path().join("a.zip");
        fs::write(&src, b"fresh").unwrap();
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("a.zip");
        fs::write(&dest, b"stale").unwrap();

        copy_into(&src, out.path(), &dest).unwrap();

        assert_eq!(fs::read(&dest).unwrap(), b"fresh");
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn create_private_takes_no_existing_name_and_lets_only_the_owner_read() -> io::Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir()?;
        let [planted, link, dangling, target, new] =
            ["planted", "link", "dangling", "target", "new"].map(|name| dir.path().join(name));
        fs::write(&planted, b"theirs")?;
        symlink(&planted, &link)?;
        symlink(&target, &dangling)?;

        for taken in [&planted, &link, &dangling] {
            let refused = create_private(taken).map(drop).map_err(|e| e.kind());
            assert_eq!(refused, Err(io::ErrorKind::AlreadyExists), "{taken:?}");
        }
        assert_eq!(fs::read(&planted)?, b"theirs");
        assert!(!target.exists(), "created through the dangling link");

        let mode = create_private(&new)?.metadata()?.permissions().mode();
        assert_eq!(mode & 0o077, 0, "others have access: {mode:o}");
        Ok(())
    }

    // =========================================================================
    // Clone / fetch / pull against a local origin (file:// — no network)
    // =========================================================================

    use crate::git::testutil::{
        commit_change, file_url, git_stdout, make_bare_remote_repo, make_remote_repo, set_pull_head,
    };

    #[tokio::test]
    async fn clone_repo_clones_once_and_caches_the_handle() {
        let origin = make_remote_repo();
        let workspace = BuildWorkspace::new("test", &file_url(&origin), None).unwrap();

        let first = workspace.clone_repo().await.unwrap().path().to_path_buf();
        // Clone dir is named after the URL's last path segment.
        assert_eq!(first, workspace.repo_path());
        assert!(first.join(".git").exists());

        // A second call must reuse the clone (a re-clone into the existing
        // non-empty dir would fail).
        let second = workspace.clone_repo().await.unwrap().path().to_path_buf();
        assert_eq!(first, second);
        assert_eq!(workspace.repository().path(), first);
    }

    #[tokio::test]
    async fn concurrent_clone_repo_calls_share_one_clone() {
        // Two racing callers used to run two `git clone`s into the same
        // directory; the second failed with "already exists".
        let origin = make_remote_repo();
        let workspace = BuildWorkspace::new("test", &file_url(&origin), None).unwrap();

        let (first, second) = tokio::join!(workspace.clone_repo(), workspace.clone_repo());

        let (first, second) = (first.unwrap(), second.unwrap());
        assert!(
            std::ptr::eq(first, second),
            "both callers get the one handle"
        );
        assert_eq!(first.path(), workspace.repo_path());
    }

    #[tokio::test]
    async fn clone_repo_with_token_on_non_https_url_uses_plain_clone() {
        // Tokens only apply to HTTPS; other transports (SSH, file) must
        // clone with the system git's own auth instead of failing.
        let origin = make_remote_repo();
        let workspace = BuildWorkspace::new("test", &file_url(&origin), Some("ghp_x")).unwrap();

        let repo = workspace.clone_repo().await.unwrap();
        assert_eq!(
            git_stdout(repo.path(), &["remote", "get-url", "origin"]),
            file_url(&origin)
        );
    }

    #[tokio::test]
    async fn fetch_and_pull_with_token_on_non_https_url_use_plain_git() {
        // Regression: clone ignored the token for a non-HTTPS URL, but
        // fetch/pull always took the token path and failed with "requires
        // HTTPS". All three must follow the same rule.
        let origin = make_remote_repo();
        let workspace = BuildWorkspace::new("test", &file_url(&origin), Some("ghp_x")).unwrap();
        workspace.clone_repo().await.unwrap();
        let new_tip = commit_change(origin.path(), "four", "2025-02-01T10:00:00");

        workspace.fetch().await.unwrap();
        workspace.pull().await.unwrap();

        assert_eq!(
            workspace.repository().get_head_commit().await.unwrap(),
            new_tip
        );
    }

    #[test]
    fn tokens_apply_only_to_https_urls() {
        let https = BuildWorkspace::new("test", "https://github.com/o/r.git", Some("t")).unwrap();
        assert_eq!(https.https_token(), Some("t"));
        for url in ["git@github.com:o/r.git", "file:///tmp/r", "http://h/r.git"] {
            let other = BuildWorkspace::new("test", url, Some("t")).unwrap();
            assert_eq!(other.https_token(), None, "{url}");
            // The token is still reported as configured.
            assert_eq!(other.github_token(), Some("t"), "{url}");
        }
        let anonymous = BuildWorkspace::new("test", "https://github.com/o/r.git", None).unwrap();
        assert_eq!(anonymous.https_token(), None);
    }

    #[tokio::test]
    async fn fetch_and_pull_without_token_update_the_clone() {
        let origin = make_remote_repo();
        let workspace = BuildWorkspace::new("test", &file_url(&origin), None).unwrap();
        workspace.clone_repo().await.unwrap();
        let new_tip = commit_change(origin.path(), "four", "2025-02-01T10:00:00");

        workspace.fetch().await.unwrap();
        workspace.pull().await.unwrap();

        assert_eq!(
            workspace.repository().get_head_commit().await.unwrap(),
            new_tip
        );
    }

    #[tokio::test]
    async fn clone_repo_failure_propagates() {
        let missing = tempfile::tempdir().unwrap();
        let url = format!("{}/nope", file_url(&missing));
        let workspace = BuildWorkspace::new("test", &url, None).unwrap();

        let err = workspace.clone_repo().await.err().expect("must fail");
        assert!(err.to_string().contains("git clone failed"), "{err}");
    }

    #[tokio::test]
    async fn fetch_pull_request_fetches_the_pr_head() {
        // With a token on a non-HTTPS URL: the plain path, as for `fetch`.
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let workspace = BuildWorkspace::new("test", &file_url(&origin), Some("ghp_x")).unwrap();
        workspace.clone_repo().await.unwrap();

        workspace.fetch_pull_request(7).await.unwrap();

        assert_eq!(
            git_stdout(&workspace.repo_path(), &["rev-parse", "refs/apvm/pull/7"]),
            head
        );
    }

    #[tokio::test]
    async fn fetch_pull_request_before_clone_is_an_error_not_a_panic() {
        let workspace = BuildWorkspace::new("test", "https://github.com/o/r.git", None).unwrap();

        let err = workspace.fetch_pull_request(7).await.unwrap_err();

        assert!(err.to_string().contains("before clone_repo()"), "{err}");
    }

    // `with_repo_name`: cross-platform (Windows CI covers the naming).

    #[test]
    fn with_repo_name_ignores_a_windows_style_source_path() {
        let source = r"C:\Users\me\src\my repo;x";
        let workspace = BuildWorkspace::with_repo_name("t", source, "wp-rocket", None).unwrap();

        assert_eq!(workspace.repo_path(), workspace.path().join("wp-rocket"));
        assert_eq!(workspace.repo_path().parent(), Some(workspace.path()));
    }

    #[test]
    fn with_repo_name_ignores_a_unix_source_with_shell_metacharacters() {
        let workspace =
            BuildWorkspace::with_repo_name("t", "/home/me/my repo;x", "imagify-plugin", None)
                .unwrap();

        assert_eq!(
            workspace.repo_path(),
            workspace.path().join("imagify-plugin")
        );
    }

    #[test]
    fn with_repo_name_refuses_names_that_are_not_one_component() {
        for bad in ["", ".", "..", "a/b", r"a\b", "/abs", r"C:\x"] {
            let err = BuildWorkspace::with_repo_name("t", "/src", bad, None)
                .err()
                .unwrap_or_else(|| panic!("{bad:?} accepted"));
            assert!(
                err.to_string().contains("invalid clone directory name"),
                "{bad:?}: {err}"
            );
        }
    }

    #[test]
    fn new_still_names_the_clone_after_the_url() {
        let workspace =
            BuildWorkspace::new("t", "https://github.com/wp-media/wp-rocket.git", None).unwrap();
        assert_eq!(workspace.repo_path(), workspace.path().join("wp-rocket"));
    }

    #[cfg(unix)]
    #[test]
    fn restrict_to_owner_makes_the_temp_dir_private() {
        use std::os::unix::fs::PermissionsExt;
        let workspace = BuildWorkspace::with_repo_name("t", "/src", "r", None).unwrap();

        workspace.restrict_to_owner().unwrap();

        let mode = fs::metadata(workspace.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}

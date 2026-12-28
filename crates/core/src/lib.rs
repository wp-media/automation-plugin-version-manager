//! APVM Core Library
//!
//! This library provides the core functionality for the Automation Plugin Version Manager.
//! It can be used by the CLI or external applications.
//!
//! # Architecture
//!
//! - **Core builds artifacts** — handles git, builds, version detection.
//! - **Caching is built in** — when `Config::cache_enabled` is set (the
//!   default), builds and release downloads are served from and stored to
//!   the `apvm-storage` cache at `Config::cache_dir`. Cache failures always
//!   degrade to a normal build, never an error; an unusable cache is
//!   reported ([`Apvm::cache_status`], plus a build warning) and picked up
//!   again once repaired.
//! - **No default paths** — consumers supply the cache directory (the CLI
//!   and Node bindings each provide their own default, `~/.apvm/cache`).
//! - **One maintenance implementation** — [`maintenance::CacheMaintenance`]
//!   performs the `apvm cache` actions (usage, clean, clear, gc, verify,
//!   repair) for every front end.
//!
//! See [`build::plugins::VersionRequirement`] for how different projects handle versions.
//!
//! # Quick Start
//!
//! ```ignore
//! use apvm_core::{Apvm, BuildRequest, WarmRequest, NullReporter};
//! use apvm_config::Config;
//! use std::path::PathBuf;
//!
//! // Create config with an explicit cache directory
//! let config = Config::new(PathBuf::from("/var/lib/myapp/cache"));
//! let apvm = Apvm::new(config)?;
//!
//! // BackWPup: explicit version (defaults to 9.99.99 when omitted), specify output directory
//! let request = BuildRequest::new("backwpup", "pr:123", "/output")
//!     .version(Some("5.1.0".to_string()));
//! let output = apvm.build(request, &NullReporter).await?;
//!
//! // WP Rocket: version auto-detected from source
//! let output = apvm
//!     .build(BuildRequest::new("wp-rocket", "pr:456", "/output"), &NullReporter)
//!     .await?;
//!
//! // Artifacts are delivered to the output directory. When caching is enabled
//! // (the default), the build is served from / written to the cache configured
//! // via `config.cache_dir`.
//!
//! // Warm the cache without producing output: same pipeline, but nothing is
//! // delivered to an output directory. A later `build` of the same ref is then
//! // a cache hit. `WarmRequest` has no output_dir / no_cache.
//! let _ = apvm
//!     .warm_cache(WarmRequest::new("wp-rocket", "branch:develop"), &NullReporter)
//!     .await?;
//! ```

pub mod build;
mod cache_status;
pub mod commands;
pub mod config_io;
mod container_upkeep;
pub mod deploy;
pub mod error;
pub mod git;
pub mod github;
pub mod license;
pub mod maintenance;
pub mod projects;

// Child processes that never outlive their work (shared with apvm-sites):
// `crate::process::{command, output}` run every program core starts.
use apvm_process as process;

// Re-export Config from apvm-config
pub use apvm_config::Config;
pub use error::{Error, Result};

// What builds in a container need, so consumers have no direct dependency on
// apvm-container.
pub use apvm_container as container;
pub use container_upkeep::{clean_containers, container_status, engine_with_images};

// Re-export key types for convenience
pub use apvm_process::ProcessScope;
pub use build::BuildContext;
pub use build::progress::{
    BuildEvent, BuildPhase, BuildStep, ClosureReporter, NullReporter, ProgressReporter, SystemBuild,
};
pub use build::{ArtifactOrigin, PhpDiffers, PhpVersion, ProducedArtifact, VersionOverride};
pub use cache_status::CacheStatus;
pub use commands::{
    Advisor, BuildLimits, BuildOutput, BuildRequest, ContainerOrigin, ContainerRequest,
    ContainerUse, DROP_FROM_REPO_ADVICE, ForkApproval, LocalOrigin, LocalSource, Placement,
    SAFE_VERSION_CHARS, WarmRequest, ensure_fork_approved, ensure_local_approved, is_release_ref,
    is_safe_version, may_download_release, release_refusal_text, version_defect,
};
// Build → package → install (plan §8.1).
pub use deploy::{
    BindConfirmation, BuildPackageRequest, BuiltPackages, ConfirmedReasons, DeployError,
    InstallBuildOutcome, InstallBuildRequest,
};
pub use git::{BuildWorkspace, ForkInfo, RefResolver, RefSource, ResolvedRef};
pub use license::{License, LicenseError, LicenseStore};
pub use maintenance::{CacheMaintenance, CleanRequest};
// What builders declare about their WordPress plugins (`Apvm::plugin_hints`),
// so consumers read the hints without a direct apvm-sites dependency.
pub use apvm_sites::{
    FamilyTraits, PluginHint, PluginHints, ProjectHints, VariantHint, VariantMarker,
};

use std::path::Path;
use std::time::Duration;

use commands::deadline::within;
use github::GitHubClient;
use projects::ProjectRegistry;

/// How long the async constructors wait for the cache to be initialized:
/// creating a missing cache waits for the store's lock, which
/// another process may hold for as long as it likes.
const CACHE_INIT_LIMIT: Duration = Duration::from_secs(10);

/// Initialize the artifact cache of a new instance, best-effort: opening it
/// once creates the cache directory at construction, as consumers expect,
/// and closes it again — an instance holds no handle between builds (see
/// [`Apvm::cache_status`]). A cache problem must never prevent APVM from
/// building, so a failure is only logged: every build, warm and status
/// check opens the cache again and reports it.
///
/// Blocking: a SQLite open, which waits for a repair running meanwhile.
fn init_cache(config: &Config) {
    drop(cache_status::open_cache(config));
}

/// [`init_cache`] on the blocking thread pool, waiting at most `limit` for
/// it, so an async constructor neither blocks its runtime nor hangs.
///
/// Giving up is harmless: nobody uses the open's result, every build opens
/// the cache itself. An open still queued is cancelled; one already waiting
/// for the lock cannot be, so it finishes in the background on its own thread
/// (create or open the cache, then close it). If the directory was removed
/// and recreated meanwhile, that late open can create its database there.
///
/// Does nothing, and needs no runtime, when caching is off.
///
/// # Arguments
///
/// * `config` - The instance's configuration, its cache directory pinned
/// * `limit` - How long to wait
///
/// # Panics
///
/// With caching on, outside a Tokio runtime with time enabled.
async fn init_cache_within(config: &Config, limit: Duration) {
    if !config.cache_enabled {
        return;
    }
    let config = config.clone();
    let mut opening = tokio::task::spawn_blocking(move || init_cache(&config));
    match tokio::time::timeout(limit, &mut opening).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::debug!("initializing the artifact cache failed: {err}"),
        Err(_) => {
            opening.abort();
            tracing::debug!(
                "the artifact cache was not initialized within {limit:?}; going on without waiting"
            );
        }
    }
}

/// Selects which GitHub Release to download.
///
/// Used with [`Apvm::download_release`] to specify a concrete release tag
/// or a dynamic keyword that resolves to the latest/previous release.
///
/// # Keyword resolution
///
/// | Variant            | GitHub API endpoint                                       |
/// |--------------------|-----------------------------------------------------------|
/// | `LatestStable`     | `GET /repos/{owner}/{repo}/releases/latest`               |
/// | `PreviousStable`   | Second non-prerelease, non-draft from list releases       |
/// | `Latest`           | First non-draft from list releases (includes prereleases) |
/// | `PreviousLatest`   | Second non-draft from list releases                       |
///
/// References:
/// - <https://docs.github.com/en/rest/releases/releases#get-the-latest-release>
/// - <https://docs.github.com/en/rest/releases/releases#list-releases>
///
/// # Examples
///
/// ```ignore
/// use apvm_core::{Apvm, ReleaseSelector, NullReporter};
///
/// // Download a specific release by tag
/// apvm.download_release("backwpup", ReleaseSelector::Tag("5.6.8"), None, "/output", &NullReporter).await?;
///
/// // Download the latest stable release
/// apvm.download_release("backwpup", ReleaseSelector::LatestStable, None, "/output", &NullReporter).await?;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseSelector<'a> {
    /// A specific release tag (e.g., `"v5.6.8"`, `"5.6.8"`).
    Tag(&'a str),
    /// The latest stable release (non-prerelease, non-draft).
    LatestStable,
    /// The previous stable release (second non-prerelease, non-draft).
    PreviousStable,
    /// The very latest non-draft release, including prereleases.
    Latest,
    /// The previous non-draft release (second in the list).
    PreviousLatest,
}

impl<'a> ReleaseSelector<'a> {
    /// Convert to the `release:xxx` git ref string understood by the build pipeline.
    fn to_git_ref(self) -> String {
        match self {
            Self::Tag(tag) => format!("release:{tag}"),
            Self::LatestStable => "release:latest-stable".to_string(),
            Self::PreviousStable => "release:previous-stable".to_string(),
            Self::Latest => "release:latest".to_string(),
            Self::PreviousLatest => "release:previous-latest".to_string(),
        }
    }
}

impl std::fmt::Display for ReleaseSelector<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tag(tag) => write!(f, "release tag '{tag}'"),
            Self::LatestStable => write!(f, "latest stable release"),
            Self::PreviousStable => write!(f, "previous stable release"),
            Self::Latest => write!(f, "latest release"),
            Self::PreviousLatest => write!(f, "previous latest release"),
        }
    }
}

/// Main APVM instance that orchestrates all operations.
pub struct Apvm {
    /// Application configuration.
    pub config: Config,
    /// GitHub API client.
    pub github: GitHubClient,
    /// Project registry.
    pub registry: ProjectRegistry,
    /// Source of the resolved token (for diagnostics).
    pub token_source: Option<git::TokenSource>,
}

impl Apvm {
    /// Create a new APVM instance with the given configuration.
    ///
    /// This is the synchronous constructor that uses only the config token.
    /// For automatic token resolution from gh CLI, use [`Apvm::new_with_token_resolution`].
    /// An empty token (`""`) means none: public repositories only.
    ///
    /// Blocking, without a limit: creating a missing cache waits for its
    /// lock. From async code, use [`Apvm::new_async`].
    ///
    /// # Errors
    ///
    /// The GitHub client cannot be created; [`Error::Config`] when the token
    /// cannot be sent (blank but not empty, or holding a line break, another
    /// control or a non-ASCII character).
    pub fn new(config: Config) -> Result<Self> {
        let apvm = Self::assemble(config, ProjectRegistry::with_known_projects())?;
        init_cache(&apvm.config);
        Ok(apvm)
    }

    /// Like [`Apvm::new`] (it uses only the config token), for async code: it
    /// neither blocks the runtime on the cache nor waits for it longer than
    /// 10 s. Past that, the cache is left to the first build, which opens it
    /// anyway.
    ///
    /// # Errors
    ///
    /// As [`Apvm::new`]: the GitHub client cannot be created.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime with I/O and time enabled (`enable_all`).
    pub async fn new_async(config: Config) -> Result<Self> {
        Self::new_within(config, CACHE_INIT_LIMIT).await
    }

    /// [`Apvm::new_async`], waiting at most `cache_limit` for the cache to be
    /// initialized ([`init_cache_within`]).
    async fn new_within(config: Config, cache_limit: Duration) -> Result<Self> {
        let apvm = Self::assemble(config, ProjectRegistry::with_known_projects())?;
        init_cache_within(&apvm.config, cache_limit).await;
        Ok(apvm)
    }

    /// An instance that uses only the config token (an empty one means none,
    /// as in [`git::resolve_github_token`]), its cache directory pinned and
    /// its cache not initialized yet.
    ///
    /// # Arguments
    ///
    /// * `config` - The configuration as given to the constructor
    /// * `registry` - The projects it knows
    ///
    /// # Errors
    ///
    /// The GitHub client cannot be created.
    fn assemble(config: Config, registry: ProjectRegistry) -> Result<Self> {
        let mut config = config_io::pin_cache_dir(config);
        config.github_token = config.github_token.filter(|token| !token.is_empty());
        let github = match &config.github_token {
            Some(token) => GitHubClient::from_source(token, git::TokenSource::Config)?,
            None => GitHubClient::anonymous()?,
        };

        let token_source = config
            .github_token
            .as_ref()
            .map(|_| git::TokenSource::Config);

        Ok(Self {
            config,
            github,
            registry,
            token_source,
        })
    }

    /// Create a new APVM instance with automatic token resolution.
    ///
    /// This will try to resolve a GitHub token from multiple sources:
    ///
    /// 1. Config file token (explicit)
    /// 2. `GITHUB_TOKEN` environment variable
    /// 3. `GH_TOKEN` environment variable
    /// 4. `gh auth token` command (gh CLI >= 2.17.0)
    /// 5. gh CLI config file (`~/.config/gh/hosts.yml`)
    ///
    /// It always ends: `gh` and the initialization of the cache get 10 s
    /// each. Past that, `gh` is killed and skipped, and the cache is left to
    /// the first build, which opens it anyway.
    ///
    /// # Errors
    ///
    /// As [`Apvm::new`]: a token found but unusable is an error; it is not
    /// skipped for the next source or for anonymous access.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime with I/O and time enabled (`enable_all`).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let apvm = Apvm::new_with_token_resolution(config).await?;
    ///
    /// if let Some(source) = &apvm.token_source {
    ///     println!("Using token from: {}", source);
    /// }
    /// ```
    pub async fn new_with_token_resolution(config: Config) -> Result<Self> {
        Self::with_cache_limit(config, CACHE_INIT_LIMIT).await
    }

    /// [`Apvm::new_with_token_resolution`], waiting at most `cache_limit` for
    /// the cache to be initialized ([`init_cache_within`]).
    async fn with_cache_limit(config: Config, cache_limit: Duration) -> Result<Self> {
        let mut config = config_io::pin_cache_dir(config);
        // Resolve token from multiple sources
        let resolved = git::resolve_github_token(config.github_token.as_deref()).await;

        let (github, token_source) = match &resolved {
            Some(rt) => {
                tracing::info!("Using GitHub token from {}", rt.source);
                let github = GitHubClient::from_source(&rt.token, rt.source)?;
                (github, Some(rt.source))
            }
            None => {
                tracing::debug!("No GitHub token found, using anonymous client");
                (GitHubClient::anonymous()?, None)
            }
        };

        // Builds read the token from the config. Without one it is `None`,
        // never the empty token the caller may have passed.
        config.github_token = resolved.map(|rt| rt.token);

        let registry = ProjectRegistry::with_known_projects();
        init_cache_within(&config, cache_limit).await;

        Ok(Self {
            config,
            github,
            registry,
            token_source,
        })
    }

    /// Create an APVM instance with an empty registry.
    ///
    /// Use this when you want to inject projects manually via [`Apvm::register_project`].
    /// Blocking, without a limit, like [`Apvm::new`].
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mut apvm = Apvm::new_empty(config)?;
    /// apvm.register_project("my-plugin", my_project_info);
    /// ```
    pub fn new_empty(config: Config) -> Result<Self> {
        let apvm = Self::assemble(config, ProjectRegistry::new())?;
        init_cache(&apvm.config);
        Ok(apvm)
    }

    /// Register a project with the registry.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use apvm_core::projects::Project;
    /// use apvm_core::build::plugins::BackWPupBuilder;
    ///
    /// let project = Project {
    ///     name: "my-plugin".to_string(),
    ///     repo_url: "https://github.com/org/my-plugin.git".to_string(),
    ///     owner: "org".to_string(),
    ///     repo: "my-plugin".to_string(),
    ///     default_branch: "main".to_string(),
    ///     is_private: false,
    ///     has_releases: false,
    ///     builder: Box::new(BackWPupBuilder),
    /// };
    ///
    /// apvm.register_project(project);
    /// ```
    pub fn register_project(&mut self, project: projects::Project) {
        self.registry.register(project);
    }

    /// What the registered projects' builders declare about their WordPress
    /// plugins (slug per variant, variant markers, family traits), for
    /// apvm-sites. Delegates to [`ProjectRegistry::plugin_hints`].
    ///
    /// # Errors
    ///
    /// Only when a project added with [`Apvm::register_project`] declares
    /// inconsistent hints (see [`ProjectRegistry::plugin_hints`]); the
    /// built-in projects' hints are always valid (a unit test guards it).
    pub fn plugin_hints(&self) -> Result<PluginHints> {
        self.registry.plugin_hints()
    }

    /// Check if a GitHub token is available.
    pub fn has_token(&self) -> bool {
        self.token_source.is_some()
    }

    /// Get the source of the current token.
    pub fn token_source(&self) -> Option<git::TokenSource> {
        self.token_source
    }

    /// Whether builds on this instance use the artifact cache right now, and
    /// if not, why.
    ///
    /// Opens the cache afresh, exactly as each build does, and closes it
    /// again: it reports a cache damaged meanwhile and picks up one repaired
    /// meanwhile, by any front end or process. Builds still work whatever
    /// the status; they only run uncached.
    ///
    /// Blocking — a SQLite open with its integrity check, which also waits
    /// for a repair running meanwhile: from async code, call it inside
    /// `tokio::task::spawn_blocking`.
    pub fn cache_status(&self) -> CacheStatus {
        cache_status::open_cache(&self.config).1
    }

    /// Whether the artifact cache is active for this instance: shorthand for
    /// `self.cache_status().is_active()`, with the same check and cost.
    pub fn cache_active(&self) -> bool {
        self.cache_status().is_active()
    }

    /// The configured artifact cache directory (regardless of whether the
    /// store opened successfully), made absolute at construction
    /// ([`config_io::pin_cache_dir`]) — keep it absolute if you change
    /// [`Apvm::config`] afterwards, or it follows the current directory.
    pub fn cache_dir(&self) -> &Path {
        &self.config.cache_dir
    }

    /// Build a project from a [`BuildRequest`].
    ///
    /// This is the primary entry point; the `build_from_*` helpers are thin
    /// wrappers over it. See [`BuildRequest`] for the available options
    /// (version pin, variants, cache control, fork approval, time limits,
    /// and [`BuildRequest::local`] to build from a local repository, never
    /// cached).
    ///
    /// Dropping the returned future cancels the build: its processes are
    /// killed and its temporary workspace is removed.
    ///
    /// # Returns
    ///
    /// A [`BuildOutput`] containing the build result and git metadata.
    ///
    /// # Errors
    ///
    /// Any error of the build; [`Error::BuildTimedOut`] when it was stopped
    /// at one of its limits ([`BuildLimits`] says what they cover), and
    /// [`Error::Config`], before any work, for a limit of zero.
    ///
    /// # Panics
    ///
    /// On a Tokio runtime without time enabled (`enable_all` enables it):
    /// always with a time limit, the default, and with the cache on also
    /// without one.
    pub async fn build(
        &self,
        request: BuildRequest,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        // `false` = deliver artifacts to the output directory (a normal build).
        self.run(request, reporter, false).await
    }

    /// Warm the artifact cache for a project without producing any output.
    ///
    /// Runs the **same pipeline** as [`Apvm::build`] — resolve the ref, then
    /// serve/partially-reuse from the cache, clone + build the missing
    /// variants, or download release assets — and stores everything into the
    /// cache (when it is on and usable). The only difference is that **nothing
    /// is delivered to an output directory**: this primes the cache so that a
    /// later [`Apvm::build`] of the same reference is a fast cache hit.
    ///
    /// The request type is [`WarmRequest`], deliberately smaller than
    /// [`BuildRequest`]: there is no output directory (nothing is delivered), no
    /// cache-bypass (warming *is* a cache operation), and no version-strictness
    /// toggle (warming always pins the requested version exactly). See
    /// [`WarmRequest`] for the rationale.
    ///
    /// # Returns
    ///
    /// A [`BuildOutput`] describing what was cached. Each artifact's
    /// [`origin`](build::ProducedArtifact::origin) distinguishes what was
    /// **already cached** ([`ArtifactOrigin::Cache`]) from what had to be
    /// **built** ([`ArtifactOrigin::Built`]) or **downloaded**
    /// ([`ArtifactOrigin::Downloaded`]) — all of which are cached once this
    /// returns. When the cache is active, artifact paths point at their
    /// canonical locations inside the cache (never an output directory) —
    /// unless the cache refuses the write (e.g. a read-only database or a
    /// full disk), which is reported as a [`BuildEvent::Warning`].
    ///
    /// # Note
    ///
    /// If the cache is disabled (`Config::cache_enabled == false`) or unusable
    /// (see [`Apvm::cache_status`]), the pipeline still runs but caches
    /// nothing; a [`BuildEvent::Warning`] saying why is emitted to the
    /// reporter in that case, and because there is no cache to point at, the
    /// returned artifact paths are not durable (they reference a temporary
    /// workspace that is cleaned up). Inspect [`Apvm::cache_status`] up front
    /// if you need warming to be meaningful.
    ///
    /// # Errors
    ///
    /// As [`Apvm::build`]. The cache write counts for the limit of a warm:
    /// one stopped there is either cached completely or not at all.
    ///
    /// # Panics
    ///
    /// As [`Apvm::build`].
    pub async fn warm_cache(
        &self,
        request: WarmRequest,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        // `true` = warm-only: run the whole pipeline but deliver nothing to an
        // output directory. `WarmRequest::into_build_request` supplies the
        // fixed `output_dir = ""`, `no_cache = false`.
        self.run(request.into_build_request(), reporter, true).await
    }

    /// Run a build command (`warm_cache` = deliver nothing): check the
    /// request's limits, produce the artifacts within the build limit, then
    /// write them to the cache and let go of it, so the instance holds no
    /// handle between builds.
    async fn run(
        &self,
        request: BuildRequest,
        reporter: &dyn build::progress::ProgressReporter,
        warm_cache: bool,
    ) -> Result<commands::BuildOutput> {
        let limits = request.limits;
        limits.check()?;
        let mut cache = None;
        let work = self.produce(request, reporter, warm_cache, &mut cache);
        let produced = within(limits.build, None, work).await;
        // Delivered: what follows only concerns the cache, each part with
        // its own limit.
        let outcome = match produced {
            Ok(produced) => Ok(produced.finish(reporter).await),
            Err(error) => Err(error),
        };
        cache_status::close_async(cache).await;
        outcome
    }

    /// [`Apvm::run`] up to delivery, over the cache as it is now: opened
    /// afresh (see [`Apvm::cache_status`]), with its status, so an unusable
    /// cache is reported as a warning by the build. The open cache is also
    /// put in `cache`, for the caller to close however this ends.
    ///
    /// A local-repository build ([`BuildRequest::local`]) and a build from
    /// another GitHub repository ([`BuildRequest::from_repo`]) never open
    /// the cache: they neither read nor write it, so the cache directory is
    /// not even created.
    async fn produce(
        &self,
        request: BuildRequest,
        reporter: &dyn build::progress::ProgressReporter,
        warm_cache: bool,
        cache: &mut cache_status::Held,
    ) -> Result<commands::Produced> {
        let command =
            |store| commands::BuildCommand::new(&self.github, &self.registry, &self.config, store);
        if request.local.is_some() || request.from_repo.is_some() {
            return command(None).produce(request, reporter, warm_cache).await;
        }
        let (store, status) = cache_status::open_cache_async(&self.config).await;
        cache.clone_from(&store);
        command(store)
            .with_cache_status(status)
            .produce(request, reporter, warm_cache)
            .await
    }

    /// Shared helper for the `build_from_*` conveniences: assemble a
    /// [`BuildRequest`] from a concrete git ref and run it.
    async fn build_ref(
        &self,
        project: &str,
        version: Option<&str>,
        git_ref: String,
        variants: Option<&[&str]>,
        output_dir: impl AsRef<Path>,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        let request = BuildRequest::new(project, git_ref, output_dir.as_ref())
            .version(version.map(str::to_string))
            .variants(
                variants
                    .map(|v| v.iter().map(|s| s.to_string()).collect())
                    .unwrap_or_default(),
            );
        self.build(request, reporter).await
    }

    /// Build a project from a PR number.
    ///
    /// Convenience wrapper over [`Apvm::build`] with a `pr:{pr_number}` ref
    /// and default cache behavior.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name from registry
    /// * `version` - Version to build, or `None` for auto-detection
    /// * `pr_number` - Pull request number
    /// * `variants` - Optional specific variants to build (None = all)
    /// * `output_dir` - Directory where build artifacts will be placed
    /// * `reporter` - Progress reporter for receiving build events.
    ///   Use [`NullReporter`] to discard all events.
    pub async fn build_from_pr(
        &self,
        project: &str,
        version: Option<&str>,
        pr_number: u64,
        variants: Option<&[&str]>,
        output_dir: impl AsRef<Path>,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        self.build_ref(
            project,
            version,
            format!("pr:{pr_number}"),
            variants,
            output_dir,
            reporter,
        )
        .await
    }

    /// Build a project from a branch.
    ///
    /// Convenience wrapper over [`Apvm::build`] with a `branch:{branch}` ref.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name from registry
    /// * `version` - Version to build, or `None` for auto-detection
    /// * `branch` - Branch name
    /// * `variants` - Optional specific variants to build (None = all)
    /// * `output_dir` - Directory where build artifacts will be placed
    /// * `reporter` - Progress reporter for receiving build events.
    ///   Use [`NullReporter`] to discard all events.
    pub async fn build_from_branch(
        &self,
        project: &str,
        version: Option<&str>,
        branch: &str,
        variants: Option<&[&str]>,
        output_dir: impl AsRef<Path>,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        self.build_ref(
            project,
            version,
            format!("branch:{branch}"),
            variants,
            output_dir,
            reporter,
        )
        .await
    }

    /// Build a project from a tag.
    ///
    /// Convenience wrapper over [`Apvm::build`] with a `tag:{tag}` ref.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name from registry
    /// * `version` - Version to build, or `None` for auto-detection
    /// * `tag` - Tag name (e.g., "v1.0.0")
    /// * `variants` - Optional specific variants to build (None = all)
    /// * `output_dir` - Directory where build artifacts will be placed
    /// * `reporter` - Progress reporter for receiving build events.
    ///   Use [`NullReporter`] to discard all events.
    pub async fn build_from_tag(
        &self,
        project: &str,
        version: Option<&str>,
        tag: &str,
        variants: Option<&[&str]>,
        output_dir: impl AsRef<Path>,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        self.build_ref(
            project,
            version,
            format!("tag:{tag}"),
            variants,
            output_dir,
            reporter,
        )
        .await
    }

    /// Build a project from a specific commit SHA.
    ///
    /// Convenience wrapper over [`Apvm::build`] with a `commit:{commit}` ref.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name from registry
    /// * `version` - Version to build, or `None` for auto-detection
    /// * `commit` - Commit SHA (minimum 7 characters)
    /// * `variants` - Optional specific variants to build (None = all)
    /// * `output_dir` - Directory where build artifacts will be placed
    /// * `reporter` - Progress reporter for receiving build events.
    ///   Use [`NullReporter`] to discard all events.
    pub async fn build_from_commit(
        &self,
        project: &str,
        version: Option<&str>,
        commit: &str,
        variants: Option<&[&str]>,
        output_dir: impl AsRef<Path>,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        self.build_ref(
            project,
            version,
            format!("commit:{commit}"),
            variants,
            output_dir,
            reporter,
        )
        .await
    }

    /// Download pre-built assets from a GitHub Release.
    ///
    /// This bypasses the clone → build pipeline entirely: release assets are
    /// downloaded directly from GitHub. Use [`ReleaseSelector`] to specify
    /// an exact tag or a dynamic keyword (latest, previous, etc.).
    ///
    /// The version is always derived from the release tag — there is no
    /// version parameter because release assets are pre-built at a fixed
    /// version embedded in the tag name.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name from registry
    /// * `selector` - Which release to download (specific tag or keyword)
    /// * `variants` - Optional specific variants to download (None = all)
    /// * `output_dir` - Directory where downloaded assets will be placed
    /// * `reporter` - Progress reporter for receiving download events.
    ///   Use [`NullReporter`] to discard all events.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use apvm_core::{Apvm, ReleaseSelector, NullReporter};
    ///
    /// // Download a specific release
    /// apvm.download_release("backwpup", ReleaseSelector::Tag("5.6.8"), None, "/output", &NullReporter).await?;
    ///
    /// // Download the latest stable release
    /// apvm.download_release("backwpup", ReleaseSelector::LatestStable, None, "/output", &NullReporter).await?;
    ///
    /// // Download the latest release (including prereleases)
    /// apvm.download_release("backwpup", ReleaseSelector::Latest, None, "/output", &NullReporter).await?;
    ///
    /// // Download specific variants only
    /// apvm.download_release("backwpup", ReleaseSelector::LatestStable, Some(&["free", "pro-en"]), "/output", &NullReporter).await?;
    /// ```
    pub async fn download_release(
        &self,
        project: &str,
        selector: ReleaseSelector<'_>,
        variants: Option<&[&str]>,
        output_dir: impl AsRef<Path>,
        reporter: &dyn build::progress::ProgressReporter,
    ) -> Result<commands::BuildOutput> {
        self.build_ref(
            project,
            None,
            selector.to_git_ref(),
            variants,
            output_dir,
            reporter,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Artifact cache lifecycle (Apvm::new store opening — best-effort)
    // =========================================================================

    // `Apvm::new` builds an octocrab client, which requires a Tokio reactor,
    // hence `#[tokio::test]`. No network is performed — only client + store
    // construction — so these stay fast and offline.

    #[tokio::test]
    async fn cache_enabled_valid_dir_opens_store() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(dir.path().join("cache")); // enabled by default
        let apvm = Apvm::new(config).unwrap();
        assert!(
            apvm.cache_active(),
            "store should open for a writable cache dir"
        );
        assert!(apvm.cache_dir().ends_with("cache"));
    }

    #[tokio::test]
    async fn plugin_hints_describe_the_registered_projects() {
        let dir = tempfile::tempdir().unwrap();
        let apvm = Apvm::new(Config::new(dir.path().join("cache"))).unwrap();
        let hints = apvm.plugin_hints().unwrap();
        assert_eq!(hints, apvm.registry.plugin_hints().unwrap());
        let names: Vec<_> = hints.projects().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["backwpup", "imagify", "wp-rocket"]);

        let empty = Apvm::new_empty(Config::new(dir.path().join("empty"))).unwrap();
        assert_eq!(empty.plugin_hints().unwrap(), PluginHints::default());
    }

    /// `path` (absolute) relative to the current directory — `..` up to the
    /// root, then `path` — so no test changes the process-wide cwd. `None`
    /// when no relative path exists (another drive on Windows).
    fn relative_to_cwd(path: &Path) -> Option<std::path::PathBuf> {
        use std::path::{Component, PathBuf};
        let cwd = std::env::current_dir().unwrap();
        let prefix = |p: &Path| match p.components().next() {
            Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_owned()),
            _ => None,
        };
        if prefix(&cwd) != prefix(path) {
            return None;
        }
        let normal = |c: &Component| matches!(c, Component::Normal(_));
        let mut relative: PathBuf = cwd.components().filter(normal).map(|_| "..").collect();
        relative.extend(path.components().filter(normal));
        Some(relative)
    }

    #[tokio::test]
    async fn every_constructor_pins_a_relative_cache_dir() {
        // Audit C6: only `Apvm::new` was tested; the CLI goes through
        // `new_with_token_resolution`.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("cache");
        let Some(relative) = relative_to_cwd(&dir) else {
            return;
        };
        assert!(relative.is_relative());
        let instances = [
            Apvm::new(Config::new(relative.clone())).unwrap(),
            Apvm::new_with_token_resolution(Config::new(relative.clone()))
                .await
                .unwrap(),
            Apvm::new_async(Config::new(relative.clone()))
                .await
                .unwrap(),
            Apvm::new_empty(Config::new(relative)).unwrap(),
        ];
        for apvm in instances {
            // Pinned at construction: a later `chdir` cannot move the cache.
            assert!(
                apvm.cache_dir().is_absolute(),
                "{}",
                apvm.cache_dir().display()
            );
            assert_eq!(
                std::fs::canonicalize(apvm.cache_dir()).unwrap(),
                std::fs::canonicalize(&dir).unwrap()
            );
            assert!(apvm.cache_status().is_active());
        }
    }

    /// Run `constructor` (given its configuration and a short limit) while
    /// the lock of its missing cache is held, and check that it returns, and
    /// that the cache is active once the lock is free.
    ///
    /// It runs on a thread of its own, on a single-threaded runtime: a
    /// constructor that hangs, also by blocking the runtime, fails the test
    /// instead of hanging it.
    fn check_with_a_locked_missing_cache<F>(constructor: fn(Config, Duration) -> F)
    where
        F: Future<Output = Result<Apvm>> + 'static,
    {
        let dir = tempfile::tempdir().unwrap();
        // The store's lock, as another process creating or repairing it holds it.
        let lock = std::fs::File::create(dir.path().join(".apvm.lock")).unwrap();
        lock.lock().unwrap();
        // A token of its own, so no `gh` runs.
        let config = Config::with_token("ghp_test", dir.path().to_path_buf());

        let (sender, receiver) = std::sync::mpsc::channel();
        let creating = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let created = runtime.block_on(constructor(config, Duration::from_millis(300)));
            let _ = sender.send(created);
            // Dropping the runtime waits for the abandoned open.
        });
        let apvm = receiver
            .recv_timeout(Duration::from_secs(60))
            .expect("the constructor waits for the lock")
            .unwrap();
        let database = dir.path().join("apvm.db");
        assert!(!database.exists(), "the open got past a held lock");

        // Once the lock is free, the abandoned open and the one every build
        // does get along, in either order: the cache is reported as active.
        lock.unlock().unwrap();
        assert_eq!(apvm.cache_status(), CacheStatus::Active);
        assert!(database.exists());
        // The abandoned open is over before the directory is removed.
        creating.join().unwrap();
    }

    #[test]
    fn a_locked_missing_cache_does_not_hold_up_token_resolution() {
        check_with_a_locked_missing_cache(Apvm::with_cache_limit);
    }

    #[test]
    fn a_locked_missing_cache_does_not_hold_up_new_async() {
        check_with_a_locked_missing_cache(Apvm::new_within);
    }

    #[test]
    fn an_abandoned_open_still_queued_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let config = Config::new(cache.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            // Occupies the only blocking thread until `free` is dropped.
            let (free, occupied) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || {
                let _ = occupied.recv();
            });
            init_cache_within(&config, Duration::from_millis(50)).await;
            drop(free);
            blocker.await.unwrap();
            // Queued after the open, so it would have run by now.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
        });
        assert!(!cache.exists(), "the abandoned open ran");
    }

    #[test]
    fn a_disabled_cache_needs_no_timer() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(dir.path().join("cache")).set_cache_enabled(false);
        // Neither I/O nor time enabled.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(init_cache_within(&config, CACHE_INIT_LIMIT));
        assert!(!dir.path().join("cache").exists(), "nothing is created");
    }

    #[tokio::test]
    async fn every_constructor_refuses_a_token_that_cannot_be_sent() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let config = || Config::with_token("ghp_SECRET\r", cache.clone());
        for created in [
            Apvm::new(config()),
            Apvm::new_empty(config()),
            Apvm::new_async(config()).await,
            Apvm::new_with_token_resolution(config()).await,
        ] {
            let error = created.err().expect("an unusable token");
            assert!(matches!(error, Error::Config(_)), "{error:?}");
            let shown = error.to_string();
            assert!(shown.contains("(source: config file)"), "{shown}");
            assert!(!shown.contains("SECRET"), "{shown}");
        }
        assert!(!cache.exists(), "nothing is created for a refused token");
    }

    #[tokio::test]
    async fn an_empty_token_means_none() {
        let dir = tempfile::tempdir().unwrap();
        let config = || Config::with_token("", dir.path().join("cache"));
        for made in [
            Apvm::new(config()),
            Apvm::new_empty(config()),
            Apvm::new_async(config()).await,
        ] {
            let apvm = made.expect("an anonymous instance");
            assert!(!apvm.has_token());
            assert_eq!(apvm.token_source(), None);
            assert_eq!(apvm.github.token(), None);
            // What a private build checks: it must not see a token.
            assert_eq!(apvm.config.github_token, None);
        }
        // This one may find another token here; never the empty one.
        let resolved = Apvm::new_with_token_resolution(config()).await.unwrap();
        // Not `assert_eq`: a failure must not print a real token.
        assert!(resolved.config.github_token == resolved.github.token());
    }

    #[tokio::test]
    async fn new_async_makes_the_same_instance_as_new() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let with_token = Config::with_token("ghp_test", cache.clone());
        for config in [Config::new(cache), with_token] {
            let blocking = Apvm::new(config.clone()).unwrap();
            let made = Apvm::new_async(config).await.unwrap();
            assert_eq!(made.token_source(), blocking.token_source());
            assert_eq!(made.github.token(), blocking.github.token());
            assert_eq!(made.cache_dir(), blocking.cache_dir());
            assert_eq!(made.cache_status(), CacheStatus::Active);
            assert_eq!(
                made.plugin_hints().unwrap(),
                blocking.plugin_hints().unwrap()
            );
        }
    }

    #[tokio::test]
    async fn cache_disabled_opens_no_store() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(dir.path().join("cache")).set_cache_enabled(false);
        let apvm = Apvm::new(config).unwrap();
        assert!(!apvm.cache_active(), "disabled cache must not open a store");
        assert_eq!(apvm.cache_status(), CacheStatus::Disabled);
        assert!(!dir.path().join("cache").exists(), "nothing is created");
    }

    #[tokio::test]
    async fn new_survives_unopenable_cache_dir() {
        // A regular file where a directory is expected: `create_dir_all` on
        // "<file>/cache" fails, so the store cannot open — but Apvm::new must
        // still succeed with caching simply inactive. (The async constructor
        // shares the same `open_cache_store` helper.)
        let file = tempfile::NamedTempFile::new().unwrap();
        let bad_cache_dir = file.path().join("cache");
        let config = Config::new(bad_cache_dir.clone()); // enabled by default
        let apvm = Apvm::new(config).expect("Apvm::new must not fail on a cache-open error");
        assert!(
            !apvm.cache_active(),
            "a broken cache dir must leave the store None"
        );
        // The reason is reported: the path, then the I/O cause (on Unix
        // "cannot access store directory <path>: Not a directory").
        let CacheStatus::Unavailable { details } = apvm.cache_status() else {
            panic!("expected Unavailable, got {:?}", apvm.cache_status());
        };
        let path = bad_cache_dir.display().to_string();
        let cause = details
            .split_once(&format!("{path}: "))
            .map(|(_, cause)| cause);
        assert!(cause.is_some_and(|c| !c.is_empty()), "{details}");
    }

    #[test]
    fn release_selector_tag_to_git_ref() {
        assert_eq!(ReleaseSelector::Tag("5.6.8").to_git_ref(), "release:5.6.8");
        assert_eq!(
            ReleaseSelector::Tag("v1.0.0").to_git_ref(),
            "release:v1.0.0"
        );
    }

    #[test]
    fn release_selector_keywords_to_git_ref() {
        assert_eq!(
            ReleaseSelector::LatestStable.to_git_ref(),
            "release:latest-stable"
        );
        assert_eq!(
            ReleaseSelector::PreviousStable.to_git_ref(),
            "release:previous-stable"
        );
        assert_eq!(ReleaseSelector::Latest.to_git_ref(), "release:latest");
        assert_eq!(
            ReleaseSelector::PreviousLatest.to_git_ref(),
            "release:previous-latest"
        );
    }

    #[test]
    fn release_selector_display() {
        assert_eq!(
            ReleaseSelector::Tag("5.6.8").to_string(),
            "release tag '5.6.8'"
        );
        assert_eq!(
            ReleaseSelector::LatestStable.to_string(),
            "latest stable release"
        );
        assert_eq!(
            ReleaseSelector::PreviousStable.to_string(),
            "previous stable release"
        );
        assert_eq!(ReleaseSelector::Latest.to_string(), "latest release");
        assert_eq!(
            ReleaseSelector::PreviousLatest.to_string(),
            "previous latest release"
        );
    }

    #[test]
    fn release_selector_equality() {
        assert_eq!(ReleaseSelector::LatestStable, ReleaseSelector::LatestStable);
        assert_ne!(ReleaseSelector::LatestStable, ReleaseSelector::Latest);
        assert_eq!(ReleaseSelector::Tag("v1.0"), ReleaseSelector::Tag("v1.0"));
        assert_ne!(ReleaseSelector::Tag("v1.0"), ReleaseSelector::Tag("v2.0"));
    }

    #[test]
    fn release_selector_is_copy() {
        let selector = ReleaseSelector::LatestStable;
        let copied = selector; // Copy
        assert_eq!(selector, copied); // Both still usable
    }
}

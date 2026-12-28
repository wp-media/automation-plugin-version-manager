//! Build command implementation.
//!
//! This module provides the main build command that handles building a project
//! from any git reference (PR, branch, tag, or commit) with automatic detection.

use crate::build::fs::{create_output_dir, naming, private_temp_dir};
use crate::build::plugins::VersionOverride;
use crate::build::progress::{BuildEvent, BuildPhase, BuildStep, ProgressReporter};
use crate::build::{ArtifactOrigin, BuildResult, ProducedArtifact};
use crate::cache_status::CacheStatus;
use crate::commands::advisor::Advisor;
use crate::commands::build_target::BuildTarget;
use crate::commands::cache::{
    self, CacheKey, FastPathHit, FilesToStore, ReleaseReuseOutcome, ReuseOutcome, StoreJob,
};
use crate::commands::checked_out::{self, CheckedOut, Delivery, Place, build_checked_out, deliver};
use crate::commands::checkout::{checkout_resolved_on, unpinned_fork};
use crate::commands::container::{self, ContainerOrigin, ContainerRequest};
use crate::commands::deadline::{BuildLimits, step, within};
use crate::commands::from_repo;
use crate::commands::licensed::{self, HoldSuccess, Stage};
use crate::commands::local_build::{self, LocalOrigin, LocalSource};
use crate::commands::trust::{self, ForkApproval, ensure_fork_approved};
use crate::commands::turn::{self, Turn, take_turn};
use crate::error::{Error, Result};
use crate::git::{
    BuildWorkspace, GitHubRepo, RefResolver, RefSource, RemoteGit, ResolvedRef, is_full_sha,
};
use crate::github::client::{download_asset_owned, pr_fetch_error};
use crate::github::{GitHubClient, ReleaseAsset};
use crate::license::License;
use crate::projects::{Project, ProjectRegistry};
use apvm_config::Config;
use apvm_storage::{ArtifactStore, BuildKey, BuildLocks, ReleaseMetadata, StoredArtifact};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

// Re-export storage types for convenience (consumers don't need to add apvm-storage)
pub use apvm_storage::{BuildMetadata, SourceArtifact};

/// A request to build a project.
///
/// Bundles everything a build needs so per-invocation options (cache control,
/// version strictness) don't sprawl across positional arguments. Construct
/// with [`BuildRequest::new`] and refine with the chainable setters.
///
/// ```ignore
/// let request = BuildRequest::new("wp-rocket", "pr:456", "/output")
///     .version(Some("3.17.4".to_string()))
///     .no_cache(true);
/// ```
#[derive(Debug, Clone)]
pub struct BuildRequest {
    /// Project name from the registry.
    pub project: String,
    /// Version to build, or `None` to auto-detect / use the builder default.
    pub version: Option<String>,
    /// Git reference: PR number, branch, tag, commit, or release.
    pub git_ref: String,
    /// Variants to build; empty means the builder's default set (all).
    pub variants: Vec<String>,
    /// Directory the produced artifacts are delivered to.
    pub output_dir: PathBuf,
    /// Skip the artifact cache for this build. The build still runs and (unless
    /// caching is globally disabled) still warms the cache. Default `false`.
    pub no_cache: bool,
    /// Approval to build code that is not from the project's registry
    /// repository (a fork PR, or an untrusted local repository). Default
    /// [`ForkApproval::Deny`].
    pub fork_approval: ForkApproval,
    /// Build from this local repository instead of the registry
    /// repository: `git_ref` is resolved there, and the build never uses
    /// the cache (see [`LocalSource`]). Default `None`.
    pub local: Option<LocalSource>,
    /// Build from this github.com repository instead of the registry
    /// repository (e.g. a GitHub Security Advisory's temporary private
    /// fork): `git_ref` is resolved there (no `release:`), every checkout
    /// is pinned to the resolved commit, and the build never uses the
    /// cache. A repository of the registry repository's owner is trusted;
    /// any other needs [`Self::fork_approval`]. Not with [`Self::local`].
    /// Default `None`.
    pub from_repo: Option<GitHubRepo>,
    /// How long the build may take (see [`BuildLimits`]). Default: 1 h, and
    /// 30 min for each step.
    pub limits: BuildLimits,
    /// Put this license into the delivered zip, which is then named
    /// `<name>-licensed-<license's name>.zip` and, on Unix, readable by its
    /// owner only. Only for a project whose plugin takes one (`wp-rocket`;
    /// else [`LicenseError::NotSupported`](crate::LicenseError::NotSupported)
    /// before any work), and not with an [`Self::output_dir`] in the cache
    /// directory ([`Error::Cache`]). The build and the cache never see the
    /// license, so it changes neither what is built nor what is reused.
    /// Default `None`.
    pub license: Option<License>,
    /// Tell with a [`BuildEvent::SystemBuild`] what is to know about a build on
    /// this system: another PHP than the lowest one the plugin supports, code
    /// of others, and whether a container can be recommended. It never fails a
    /// build. Asks `composer` for its PHP (10 s at most), and an engine only if
    /// there is a reason ([`Advisor::presence`]), right before the first build
    /// command; never for artifacts of the cache, a release, or a build in a
    /// container. Default `None`: nothing is asked or told.
    pub advisor: Option<Advisor>,
    /// Run the build commands in a container instead of on this system, or
    /// fail: never on the system instead. An engine is only asked once there
    /// is something to build, not for artifacts of the cache or a release.
    /// The cache keeps such builds apart: neither kind is ever served for the
    /// other. Default `None`: on this system.
    pub container: Option<ContainerRequest>,
}

impl BuildRequest {
    /// Create a request with the required fields; all options default off,
    /// no version pin, the builder's default variant set, and the default
    /// time limits.
    pub fn new(
        project: impl Into<String>,
        git_ref: impl Into<String>,
        output_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            project: project.into(),
            version: None,
            git_ref: git_ref.into(),
            variants: Vec::new(),
            output_dir: output_dir.into(),
            no_cache: false,
            fork_approval: ForkApproval::Deny,
            local: None,
            from_repo: None,
            limits: BuildLimits::default(),
            license: None,
            advisor: None,
            container: None,
        }
    }

    /// Pin the version to build (`None` clears any pin).
    #[must_use]
    pub fn version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }

    /// Set the variants to build (empty = builder defaults).
    #[must_use]
    pub fn variants(mut self, variants: Vec<String>) -> Self {
        self.variants = variants;
        self
    }

    /// Skip the artifact cache for this build.
    #[must_use]
    pub fn no_cache(mut self, no_cache: bool) -> Self {
        self.no_cache = no_cache;
        self
    }

    /// Approve (or not) building code that is not from the project's
    /// registry repository (see [`ForkApproval`]).
    #[must_use]
    pub fn fork_approval(mut self, approval: ForkApproval) -> Self {
        self.fork_approval = approval;
        self
    }

    /// Build from a local repository (`None`: the registry repository).
    /// See [`LocalSource`].
    #[must_use]
    pub fn local(mut self, local: Option<LocalSource>) -> Self {
        self.local = local;
        self
    }

    /// Build from another github.com repository (`None`: the registry
    /// repository). See [`BuildRequest::from_repo`](Self::from_repo).
    #[must_use]
    pub fn from_repo(mut self, repo: Option<GitHubRepo>) -> Self {
        self.from_repo = repo;
        self
    }

    /// Limit how long the build may take (see [`BuildLimits`]).
    #[must_use]
    pub fn limits(mut self, limits: BuildLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Put a license into the delivered zip (`None`: none). See
    /// [`BuildRequest::license`](Self::license).
    #[must_use]
    pub fn license(mut self, license: Option<License>) -> Self {
        self.license = license;
        self
    }

    /// Tell what is to know about a build on this system (`None`: nothing).
    /// See [`advisor`](Self::advisor).
    #[must_use]
    pub fn advise(mut self, advisor: Option<Advisor>) -> Self {
        self.advisor = advisor;
        self
    }

    /// Build in a container (`None`: on this system). See
    /// [`container`](Self::container).
    #[must_use]
    pub fn container(mut self, container: Option<ContainerRequest>) -> Self {
        self.container = container;
        self
    }

    /// Borrow the variants as `&str` slices for the builder API.
    pub(super) fn variant_refs(&self) -> Vec<&str> {
        self.variants.iter().map(String::as_str).collect()
    }
}

/// A request to warm the artifact cache for a project.
///
/// Warming runs the **exact same pipeline** as a [`BuildRequest`] — resolve the
/// ref, then either serve/partially-reuse from the cache, clone + build the
/// missing variants, or download release assets — and stores everything into
/// the cache (when it is on and usable). The one difference is that it delivers
/// **nothing** to an output directory: its purpose is to populate the cache, not
/// to produce files for a caller.
///
/// That intent is encoded in the type: `WarmRequest` is deliberately a smaller
/// surface than [`BuildRequest`], omitting the two fields that would either
/// be meaningless or actively defeat warming:
///
/// - **no `output_dir`** — warming never writes artifacts anywhere but the
///   cache, so there is no output directory to accept;
/// - **no `no_cache`** — warming *is* a cache operation; bypassing the cache
///   would make it a no-op.
///
/// Construct with [`WarmRequest::new`] and refine with the chainable setters.
///
/// ```ignore
/// use apvm_core::WarmRequest;
///
/// // Warm BackWPup 5.1.0 from PR #123 (only the `free` variant).
/// let request = WarmRequest::new("backwpup", "pr:123")
///     .version(Some("5.1.0".to_string()))
///     .variants(vec!["free".to_string()]);
/// ```
#[derive(Debug, Clone)]
pub struct WarmRequest {
    /// Project name from the registry.
    pub project: String,
    /// Version to warm, or `None` to auto-detect / use the builder default.
    pub version: Option<String>,
    /// Git reference: PR number, branch, tag, commit, or release.
    pub git_ref: String,
    /// Variants to warm; empty means the builder's default set (all).
    pub variants: Vec<String>,
    /// Kept for API compatibility; no effect: a fork PR of another owner
    /// than the registry repository's is always refused with
    /// [`Error::Cache`] (such builds are never cached), and one of the
    /// owner needs no approval. Default [`ForkApproval::Deny`].
    pub fork_approval: ForkApproval,
    /// How long the warm may take, its cache write included (see
    /// [`BuildLimits`]). Default: 1 h, and 30 min for each step.
    pub limits: BuildLimits,
    /// Tell what is to know about a build on this system (as
    /// [`BuildRequest::advisor`]). Default `None`.
    pub advisor: Option<Advisor>,
    /// Build in a container (as [`BuildRequest::container`]), and warm the
    /// cache for such builds only. Default `None`.
    pub container: Option<ContainerRequest>,
}

impl WarmRequest {
    /// Create a warm request with the required fields; no version pin, the
    /// builder's default variant set, and the default time limits.
    pub fn new(project: impl Into<String>, git_ref: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            version: None,
            git_ref: git_ref.into(),
            variants: Vec::new(),
            fork_approval: ForkApproval::Deny,
            limits: BuildLimits::default(),
            advisor: None,
            container: None,
        }
    }

    /// Pin the version to warm (`None` clears any pin).
    #[must_use]
    pub fn version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }

    /// Set the variants to warm (empty = builder defaults).
    #[must_use]
    pub fn variants(mut self, variants: Vec<String>) -> Self {
        self.variants = variants;
        self
    }

    /// Set [`fork_approval`](Self::fork_approval). Kept for API
    /// compatibility: an untrusted fork PR warm (not owned by the registry
    /// owner) is always refused with [`Error::Cache`], whatever the
    /// approval.
    #[must_use]
    pub fn fork_approval(mut self, approval: ForkApproval) -> Self {
        self.fork_approval = approval;
        self
    }

    /// Limit how long the warm may take (see [`BuildLimits`]).
    #[must_use]
    pub fn limits(mut self, limits: BuildLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Tell what is to know about a build on this system (`None`: nothing).
    /// See [`advisor`](Self::advisor).
    #[must_use]
    pub fn advise(mut self, advisor: Option<Advisor>) -> Self {
        self.advisor = advisor;
        self
    }

    /// Build in a container (`None`: on this system). See
    /// [`container`](Self::container).
    #[must_use]
    pub fn container(mut self, container: Option<ContainerRequest>) -> Self {
        self.container = container;
        self
    }

    /// Lower a [`WarmRequest`] onto the [`BuildRequest`] the pipeline runs.
    ///
    /// The fields `WarmRequest` deliberately omits are filled with the only
    /// values that make sense for warming — and, crucially, the command is run
    /// with its `warm_cache` flag set, which is what actually guarantees the
    /// output directory is never touched (the `output_dir` below is never read):
    ///
    /// - `output_dir = ""` — never read in warm mode; warming copies nothing to
    ///   an output directory;
    /// - `no_cache = false` — warming must consult and populate the cache.
    ///
    /// `fork_approval` carries over unchanged, though an untrusted fork PR
    /// warm is refused before the gate (such builds are never cached);
    /// `limits`, `advisor` and `container` carry over too.
    pub(crate) fn into_build_request(self) -> BuildRequest {
        BuildRequest {
            project: self.project,
            version: self.version,
            git_ref: self.git_ref,
            variants: self.variants,
            output_dir: PathBuf::new(),
            no_cache: false,
            fork_approval: self.fork_approval,
            local: None,
            from_repo: None,
            limits: self.limits,
            // Nothing is delivered that could carry one.
            license: None,
            advisor: self.advisor,
            container: self.container,
        }
    }
}

/// Extended build result with git metadata.
///
/// Contains the build artifacts plus all the metadata needed
/// for storage operations (commit SHA, source type, branch name).
///
/// # Storage Integration
///
/// This type provides conversion methods to transform build output into
/// storage-compatible formats. The build pipeline uses them itself to warm
/// the artifact cache after a build; they remain public for consumers that
/// maintain their own [`apvm_storage::ArtifactStore`]. A licensed build
/// ([`Self::license`]) holds a key and must not be stored, so check that first:
///
/// ```ignore
/// let output = apvm
///     .build(BuildRequest::new("backwpup", "pr:123", "/output"), &NullReporter)
///     .await?;
///
/// // Convert for a consumer-owned store (the built-in cache already did this)
/// if output.license.is_none() {
///     let store = ArtifactStore::open("/my/own/store")?;
///     store.store(
///         &output.to_build_metadata("backwpup"),
///         &output.to_source_artifacts(),
///     )?;
/// }
/// ```
#[derive(Debug)]
pub struct BuildOutput {
    /// The build result containing artifacts.
    pub result: BuildResult,
    /// The resolved git reference.
    pub resolved_ref: ResolvedRef,
    /// Full commit SHA of what was built.
    pub commit: String,
    /// Short commit SHA (7 characters).
    pub commit_short: String,
    /// Branch name that was checked out.
    pub branch: String,
    /// Set when the builder rewrote the source version to the caller's
    /// requested version during this build (WP Rocket / Imagify). `None` when no
    /// override happened: no version was pinned, the artifacts were served from
    /// the cache (no build ran), the pinned version already matched source, or
    /// the builder does not support overrides.
    pub version_override: Option<VersionOverride>,
    /// Set for a build from a local repository ([`BuildRequest::local`]):
    /// which repository, and whether uncommitted changes were included.
    /// `None` for registry builds.
    pub local: Option<LocalOrigin>,
    /// Set for a build from another GitHub repository
    /// ([`BuildRequest::from_repo`]): its canonical `owner/repo`, as
    /// GitHub names it (after renames and transfers). `None` otherwise.
    pub from_repo: Option<String>,
    /// The name of the license in the delivered zip
    /// ([`BuildRequest::license`]); `None` without one. When set, the zip
    /// holds the license's key.
    pub license: Option<String>,
    /// Set for a build in a container ([`BuildRequest::container`]), also when
    /// the cache served it: with what is known of the container. `None` for a
    /// build on the system and for a release's assets, which nobody built
    /// here.
    pub container: Option<ContainerOrigin>,
}

impl BuildOutput {
    /// Whether every delivered artifact came from the cache (no build ran).
    ///
    /// Derived from artifact provenance: `true` only when there is at least
    /// one artifact and all of them have [`ArtifactOrigin::Cache`]. A partial
    /// build (some reused, some freshly built) is therefore `false`.
    pub fn from_cache(&self) -> bool {
        !self.result.artifacts.is_empty()
            && self
                .result
                .artifacts
                .iter()
                .all(|artifact| artifact.origin == ArtifactOrigin::Cache)
    }

    /// Get the source type for storage.
    pub fn source(&self) -> &RefSource {
        &self.resolved_ref.source
    }

    /// Get a human-readable description of what was built.
    ///
    /// For PRs this includes the resolved branch name (a fork's label):
    /// - `"PR #123 (branch: feature/foo) @ a1b2c3d"`
    /// - `"PR #1177 (fork: owner:develop) @ a219de9"`
    /// - `"branch 'develop' @ e4f5g6h"`
    /// - `"branch 'fix' @ e4f5g6h (repo: owner/repo)"` (another repository)
    pub fn description(&self) -> String {
        let repo = self
            .from_repo
            .as_deref()
            .map(|repo| format!(" (repo: {repo})"))
            .unwrap_or_default();
        format!(
            "{} @ {}{repo}",
            self.resolved_ref.detailed_description(),
            self.commit_short
        )
    }

    // =========================================================================
    // Storage Conversion Helpers
    // =========================================================================

    /// Convert to storage metadata.
    ///
    /// Creates a [`BuildMetadata`] struct suitable for passing to
    /// [`apvm_storage::ArtifactStore::store()`].
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (must match what was passed to `build()`)
    ///
    /// The version of a build in a container ends with `+apvm-container`
    /// there, as in apvm's own cache, so that it is never taken for a build on
    /// a system.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let output = apvm.build("backwpup", "5.6.0", "pr:123", None).await?;
    /// let metadata = output.to_build_metadata("backwpup");
    ///
    /// assert_eq!(metadata.project, "backwpup");
    /// assert_eq!(metadata.version, "5.6.0");
    /// ```
    pub fn to_build_metadata(&self, project: &str) -> BuildMetadata {
        BuildMetadata::new(
            project.to_string(),
            self.stored_version(),
            self.resolved_ref.to_build_source(),
            self.commit.clone(),
            self.branch.clone(),
        )
    }

    /// The version a store has for it ([`stored_version`]).
    fn stored_version(&self) -> String {
        stored_version(&self.result.version, self.container.is_some())
    }

    /// Convert artifacts to storage format.
    ///
    /// Transforms [`ProducedArtifact`]s into [`SourceArtifact`]s suitable
    /// for passing to [`apvm_storage::ArtifactStore::store()`].
    ///
    /// # Returns
    ///
    /// A vector of [`SourceArtifact`] structs. Returns an empty vector if
    /// no artifacts were produced, and for a licensed build
    /// ([`Self::license`]): its zip holds a key and must never be stored.
    /// Storing the empty vector fails, so check [`Self::license`] first.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let output = apvm.build("backwpup", "5.6.0", "pr:123", None).await?;
    /// let artifacts = output.to_source_artifacts();
    ///
    /// for artifact in &artifacts {
    ///     println!("  {} -> {}", artifact.path.display(), artifact.target_name);
    /// }
    /// ```
    pub fn to_source_artifacts(&self) -> Vec<SourceArtifact> {
        self.storable_artifacts().map(source_artifact).collect()
    }

    /// The artifacts a store may keep: all, or none of a licensed build.
    fn storable_artifacts(&self) -> impl Iterator<Item = &ProducedArtifact> {
        let artifacts = self.result.artifacts.iter();
        artifacts.filter(|_| self.license.is_none())
    }

    /// Check if a build at this commit already exists in storage.
    ///
    /// This is a convenience method for implementing "skip if exists" logic.
    /// Returns `true` if a build with the same commit exists, regardless of
    /// whether all variants are present.
    ///
    /// # Arguments
    ///
    /// * `store` - The artifact store to check
    /// * `project` - Project name
    ///
    /// # Example
    ///
    /// ```ignore
    /// let store = ArtifactStore::open(config.cache_dir)?;
    ///
    /// // Check before building (dry-run or skip logic)
    /// let exists = output.exists_in_store(&store, "backwpup")?;
    /// if exists {
    ///     println!("Build already exists at commit {}", output.commit_short);
    /// }
    /// ```
    pub fn exists_in_store(
        &self,
        store: &apvm_storage::ArtifactStore,
        project: &str,
    ) -> apvm_storage::Result<bool> {
        let existing = store.find_by_commit(project, &self.stored_version(), &self.commit_short)?;
        Ok(existing.is_some())
    }

    /// Get missing variants that need to be built.
    ///
    /// Compares the variants in this build output against what's already
    /// stored, returning only those that are missing. Useful for incremental
    /// builds where some variants may already exist.
    ///
    /// # Arguments
    ///
    /// * `store` - The artifact store to check
    /// * `project` - Project name
    ///
    /// # Returns
    ///
    /// A vector of variant IDs that are NOT yet stored. Returns all variants
    /// if no build exists for this commit.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let missing = output.missing_variants(&store, "backwpup")?;
    /// if missing.is_empty() {
    ///     println!("All variants already built!");
    /// } else {
    ///     println!("Need to store: {:?}", missing);
    /// }
    /// ```
    pub fn missing_variants(
        &self,
        store: &apvm_storage::ArtifactStore,
        project: &str,
    ) -> apvm_storage::Result<Vec<Option<String>>> {
        let existing =
            store.get_existing_variants(project, &self.stored_version(), &self.commit_short)?;

        let missing: Vec<Option<String>> = self
            .result
            .artifacts
            .iter()
            .map(|a| a.variant_id.clone())
            .filter(|v| !existing.contains(v))
            .collect();

        Ok(missing)
    }

    /// Filter artifacts to only those not yet stored.
    ///
    /// Returns [`SourceArtifact`]s for variants that don't exist in storage.
    /// This enables incremental storage where only new variants are copied.
    /// Empty for a licensed build, as [`Self::to_source_artifacts`].
    ///
    /// # Arguments
    ///
    /// * `store` - The artifact store to check
    /// * `project` - Project name
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Only store what's new (deduplication)
    /// let new_artifacts = output.to_source_artifacts_filtered(&store, "backwpup")?;
    /// if !new_artifacts.is_empty() {
    ///     store.store(&output.to_build_metadata("backwpup"), &new_artifacts)?;
    /// }
    /// ```
    pub fn to_source_artifacts_filtered(
        &self,
        store: &apvm_storage::ArtifactStore,
        project: &str,
    ) -> apvm_storage::Result<Vec<SourceArtifact>> {
        let existing =
            store.get_existing_variants(project, &self.stored_version(), &self.commit_short)?;

        let filtered: Vec<SourceArtifact> = self
            .storable_artifacts()
            .filter(|a| !existing.contains(&a.variant_id))
            .map(source_artifact)
            .collect();

        Ok(filtered)
    }
}

/// `artifact` in the form [`apvm_storage::ArtifactStore::store()`] takes.
fn source_artifact(artifact: &ProducedArtifact) -> SourceArtifact {
    SourceArtifact {
        variant_id: artifact.variant_id.clone(),
        path: artifact.path.clone(),
        target_name: artifact.filename.clone(),
    }
}

/// Extract a clean version string from a release tag name.
///
/// Strips common prefixes (`v`, `V`, `release-`, `release/`) used by
/// GitHub Release tags to get a bare version string suitable for storage
/// and display.
///
/// # Sources
///
/// - [`str::strip_prefix`](https://doc.rust-lang.org/std/primitive.str.html#method.strip_prefix)
///   (stable since Rust 1.45).
fn version_from_tag(tag: &str) -> String {
    tag.strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .or_else(|| tag.strip_prefix("release-"))
        .or_else(|| tag.strip_prefix("release/"))
        .unwrap_or(tag)
        .to_string()
}

/// Check whether an input string looks like a version tag.
///
/// This heuristic decides whether to try the GitHub Release API **before**
/// cloning, avoiding an expensive clone when a pre-built release exists.
///
/// # Rules
///
/// 1. Optional prefix: `v`, `V`, `release-`, `release/`
/// 2. After the prefix: only ASCII digits and dots
/// 3. At least 2 dot-separated segments (e.g., `1.0`)
/// 4. No empty segments, no leading/trailing dots
///
/// # Sources
///
/// - [`char::is_ascii_digit`](https://doc.rust-lang.org/std/primitive.char.html#method.is_ascii_digit)
///   (stable since Rust 1.24).
pub(super) fn looks_like_version_tag(input: &str) -> bool {
    let version_part = input
        .strip_prefix('v')
        .or_else(|| input.strip_prefix('V'))
        .or_else(|| input.strip_prefix("release-"))
        .or_else(|| input.strip_prefix("release/"))
        .unwrap_or(input);

    if !version_part.contains('.') {
        return false;
    }

    if !version_part.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }

    if version_part.starts_with('.') || version_part.ends_with('.') {
        return false;
    }

    version_part.split('.').all(|s| !s.is_empty()) && version_part.split('.').count() >= 2
}

/// Check whether a `release:` value is a recognized keyword rather than
/// a literal tag name.
///
/// The four recognized keywords are:
/// - `latest-stable` — latest non-prerelease, non-draft release
/// - `previous-stable` — second non-prerelease, non-draft release
/// - `latest` — very latest non-draft release (including prereleases)
/// - `previous-latest` — second non-draft release (including prereleases)
///
/// Comparison is case-insensitive.
fn is_release_keyword(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "latest-stable" | "previous-stable" | "latest" | "previous-latest"
    )
}

/// Whether `version` is safe to interpolate into a build command and to persist
/// as an artifact-store version: non-empty, ≤ 64 chars, `[A-Za-z0-9._+-]`, and
/// without `+apvm-`, which marks apvm's own entries there.
///
/// Build steps execute through a shell (`sh -c` / `cmd /C`) and builders splice
/// the resolved version straight into those strings — e.g. BackWPup's
/// `gulp free --packageVersion="{version}"`. Excluding shell-active characters
/// stops a caller-supplied version (CLI `--ver`, or `version` via the napi
/// bindings) from closing that quote and appending further commands.
///
/// Mirrors the charset `apvm_storage`'s `validate_version` enforces, so a
/// cache-enabled build rejects nothing the store would have accepted later — it
/// only refuses it *before* a shell runs. (A `--no-cache` build never reached the
/// store, so there the check is genuinely new; that is the gap it closes.)
/// Deliberately broader than the semver shape builders detect, so inputs such as
/// `v5.1.0` keep working; being an allowlist, anything unforeseen is refused
/// rather than passed through.
pub fn is_safe_version(version: &str) -> bool {
    has_safe_form(version) && !is_reserved(version)
}

/// The part of [`is_safe_version`] that [`SAFE_VERSION_CHARS`] tells.
fn has_safe_form(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// Why [`is_safe_version`] refuses a version, for messages: how a sentence that
/// starts with the version ends (`must use …`, `is reserved: …`). `None` for
/// one it accepts.
///
/// # Arguments
///
/// * `version` - The version
pub fn version_defect(version: &str) -> Option<String> {
    if !has_safe_form(version) {
        return Some(format!("must use {SAFE_VERSION_CHARS}"));
    }
    is_reserved(version)
        .then(|| format!("is reserved: '{RESERVED}' marks what apvm itself keeps in its cache"))
}

/// What is in a stored version only when apvm put it there.
const RESERVED: &str = "+apvm-";

/// The end of the stored version of a build in a container.
const CONTAINER_MARK: &str = "+apvm-container";

/// Whether `version` holds [`RESERVED`], in upper or lower case: on macOS and
/// Windows both name the same folder of the cache.
fn is_reserved(version: &str) -> bool {
    version.to_ascii_lowercase().contains(RESERVED)
}

/// The version under which the cache holds a build: with a mark if it was made
/// in a container. So neither kind of build is ever served, reused or waited
/// for in place of the other, and entries on the system are what they always
/// were.
///
/// # Arguments
///
/// * `version` - The version built
/// * `container` - Whether it is built in a container
fn stored_version(version: &str, container: bool) -> String {
    let mark = if container { CONTAINER_MARK } else { "" };
    format!("{version}{mark}")
}

/// The version built, from its [`stored_version`].
fn shown_version(stored: &str) -> &str {
    stored.strip_suffix(CONTAINER_MARK).unwrap_or(stored)
}

/// What a version may consist of, for messages. Front ends that check one
/// before a build (`apvm wp install --ver`, napi's `installBuild`) ask
/// [`version_defect`], which knows what is reserved too.
pub const SAFE_VERSION_CHARS: &str = "letters, digits, '.', '_', '+' or '-' (max 64 characters)";

/// Reject `version` unless [`is_safe_version`] accepts it.
///
/// The rejected value is untrusted: it may carry newlines or terminal escapes,
/// which must not reach a log line or a TTY verbatim, and be of any length. It
/// is cut to [`apvm_sites::MAX_PRINTED_CHARS`] characters (`…` marks a cut),
/// then rendered with [`str::escape_debug`].
pub(super) fn ensure_safe_version(project: &str, version: &str) -> Result<()> {
    let Some(defect) = version_defect(version) else {
        return Ok(());
    };
    let (kept, cut) = apvm_sites::clipped(version);
    if has_safe_form(version) {
        return Err(Error::Build(format!(
            "Version '{}{cut}' for project '{project}' {defect}. Use another version.",
            kept.escape_debug()
        )));
    }
    Err(Error::Build(format!(
        "Version '{}{cut}' for project '{project}' contains unsupported characters. \
         Use {SAFE_VERSION_CHARS}.",
        kept.escape_debug()
    )))
}

/// Return `version` only if [`is_safe_version`] accepts it.
///
/// Release rows carry the version as optional metadata; a version derived
/// from an exotic tag (spaces, unicode, …) is dropped rather than allowed to
/// fail the whole cache-warm for the release's assets.
fn storable_version(version: &str) -> Option<String> {
    is_safe_version(version).then(|| version.to_string())
}

/// Clone and fetch `target` into `workspace`. Another repository is
/// cloned without a checkout ([`BuildWorkspace::clone_repo_without_checkout`]):
/// its default branch's tip is unapproved code, so nothing of it reaches
/// the work tree (nor a checkout filter); only the pinned commit is
/// checked out later. A registry repository is cloned as always.
///
/// # Errors
///
/// [`Error::Git`] when the clone or the fetch fails.
async fn clone_target(workspace: &BuildWorkspace, target: &BuildTarget) -> Result<()> {
    if target.other_repo.is_some() {
        workspace.clone_repo_without_checkout().await?;
    } else {
        workspace.clone_repo().await?;
    }
    workspace.fetch().await
}

/// Put a registry clone on its up-to-date default branch in a clean state
/// before the resolved ref is checked out. Reset first, so the checkout
/// can't fail on uncommitted changes
/// (<https://git-scm.com/docs/git-checkout#_description>). Never for
/// another repository: its default branch's tip is unapproved code.
///
/// # Errors
///
/// [`Error::Git`] when a reset, the checkout or the pull fails.
async fn reset_to_default_branch(workspace: &BuildWorkspace, target: &BuildTarget) -> Result<()> {
    let repo = workspace.cloned_repository("reset_to_default_branch()")?;
    tracing::debug!(
        "Resetting repository and switching to default branch '{}'",
        apvm_sites::printable(&target.default_branch)
    );
    repo.reset_hard().await?;
    repo.checkout(&target.default_branch).await?;
    repo.reset_hard().await?;
    workspace.pull().await
}

/// Refuse a fork PR (trusted owner or not) whose head commit is unknown
/// (absent, or not a full SHA), right after resolving and before anything
/// is reported, cached, cloned or run: a fork builds only its pinned,
/// resolved head ([`checkout_resolved_on`]'s `pull_request_target` checks
/// again at checkout).
///
/// # Arguments
///
/// * `resolved` - The resolved reference
///
/// # Errors
///
/// [`Error::Git`] ([`unpinned_fork`]) for a fork PR without a full-SHA
/// `commit_sha`; `Ok(())` otherwise.
fn refuse_unpinned_fork(resolved: &ResolvedRef) -> Result<()> {
    match resolved.source {
        RefSource::PullRequest(number)
            if resolved.fork.is_some()
                && !resolved.commit_sha.as_deref().is_some_and(is_full_sha) =>
        {
            Err(unpinned_fork(number))
        }
        _ => Ok(()),
    }
}

/// The first 7 characters of a SHA (the whole value when shorter).
///
/// # Arguments
///
/// * `sha` - A commit SHA (ASCII hex)
pub(super) fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// Refuse to warm the cache with an untrusted fork PR, before the trust
/// gate: such builds are never stored ([`trust::is_cacheable`]), so the
/// warm gains nothing (anything cached at its commit came from a trusted
/// build) and asking for an approval first would only lead to this
/// refusal. A fork of the registry owner ([`trust::untrusted_fork`]) warms
/// like a same-repo PR.
///
/// # Arguments
///
/// * `resolved` - The reference to build
/// * `warm_cache` - Whether this run only warms the cache
///
/// # Errors
///
/// [`Error::Cache`] naming the PR and the fork when warming an untrusted
/// fork PR; `Ok(())` otherwise.
fn refuse_fork_warm(resolved: &ResolvedRef, warm_cache: bool) -> Result<()> {
    let Some(fork) = trust::untrusted_fork(resolved).filter(|_| warm_cache) else {
        return Ok(());
    };
    // Escaped: the label and repo come from GitHub.
    let origin = crate::error::fork_origin(fork.head_label.as_deref(), fork.head_repo.as_deref());
    Err(Error::Cache(format!(
        "{} comes from a fork ({origin}) not owned by the registry owner; such builds \
         are never cached, so there is nothing to warm: build it instead",
        resolved.source.description()
    )))
}

/// Human-readable branch label derived from the resolved source, used for
/// storage metadata and display. Mirrors the `RefSource` → branch mapping so
/// the fast-path (cache) and full-build paths agree.
pub(super) fn branch_label(resolved: &ResolvedRef) -> String {
    match &resolved.source {
        RefSource::PullRequest(_) | RefSource::Branch(_) => resolved.git_ref.clone(),
        RefSource::Tag(tag) => format!("tag/{tag}"),
        RefSource::Commit(sha) => format!("commit/{}", &sha[..7.min(sha.len())]),
        RefSource::Release(tag) => format!("release/{tag}"),
    }
}

/// The result of a build served from the cache: `hit`, found for `request` at
/// `resolved`.
fn output_of_hit(hit: FastPathHit, request: &BuildRequest, resolved: &ResolvedRef) -> BuildOutput {
    let variants_built = variants_built(&hit.artifacts);
    let result = BuildResult::new(
        hit.artifacts,
        request.output_dir.clone(),
        shown_version(&hit.version).to_string(),
        variants_built,
    );
    BuildOutput {
        result,
        resolved_ref: resolved.clone(),
        commit_short: hit.commit.chars().take(7).collect(),
        commit: hit.commit,
        branch: branch_label(resolved),
        // A cache hit never builds, so no source rewrite happens.
        version_override: None,
        local: None,
        // Another repository has no key (`BuildCommand::readable_commit`).
        from_repo: None,
        license: None,
        container: unknown_container(request),
    }
}

/// What is known of the container of artifacts that the cache served for
/// `request`: that there was one, if it asks for one.
fn unknown_container(request: &BuildRequest) -> Option<ContainerOrigin> {
    request
        .container
        .as_ref()
        .map(|_| ContainerOrigin::default())
}

/// Distinct variant ids present among `artifacts`, in first-seen order.
/// Variant-less (single-output) artifacts contribute nothing.
pub(super) fn variants_built(artifacts: &[ProducedArtifact]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for artifact in artifacts {
        if let Some(variant) = &artifact.variant_id
            && !seen.contains(variant)
        {
            seen.push(variant.clone());
        }
    }
    seen
}

/// Detect a version from already-fetched source files by materializing them
/// into a temporary directory that mirrors their repo-relative layout, then
/// delegating to the builder's own
/// [`detect_version`](crate::build::plugins::Builder::detect_version).
///
/// Reusing `detect_version` (rather than re-implementing parsing) guarantees
/// the pre-clone detection agrees with the post-checkout resolution. Returns
/// `None` on any I/O failure or when no version is found — the caller then
/// clones, so a miss is always safe.
fn detect_version_from_files(
    builder: &dyn crate::build::plugins::Builder,
    files: &[(&str, Vec<u8>)],
) -> Option<String> {
    // For its owner only: the files may be a private repository's
    let tmp = private_temp_dir("apvm-version-").ok()?;
    for (path, bytes) in files {
        let dest = tmp.path().join(path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        std::fs::write(&dest, bytes).ok()?;
    }
    builder.detect_version(tmp.path()).ok().flatten()
}

/// Re-point delivered artifacts at their canonical in-cache paths.
///
/// Warm-cache runs keep no output directory, so once the artifacts are stored,
/// their source paths — a soon-to-be-deleted workspace for freshly built
/// variants, a throwaway temp dir for freshly downloaded release assets — are
/// swapped for the stable locations inside the cache. Origins are left
/// untouched, so the result still distinguishes what was reused from what was
/// freshly built/downloaded. Matching is by filename, which is unique within a
/// stored build or release.
fn repoint_to_cache(artifacts: &mut [ProducedArtifact], stored: &[StoredArtifact]) {
    for artifact in artifacts.iter_mut() {
        if let Some(found) = stored.iter().find(|s| s.filename == artifact.filename) {
            artifact.path = found.path.clone();
        }
    }
}

/// Receive every asset of `downloads` as it arrives, within `limit` for all of
/// them ([`step::DOWNLOAD`]). The first failure ends it, and so does dropping
/// it; the downloads still running are then aborted.
///
/// # Arguments
///
/// * `limit` - The step limit
/// * `downloads` - The running downloads, each ending with an asset's name
///   and content
/// * `deliver` - Takes each asset
///
/// # Errors
///
/// The error of a download or of `deliver`; [`Error::Build`] when a download
/// panicked; [`Error::BuildTimedOut`] at the limit.
async fn receive_assets(
    limit: Option<Duration>,
    mut downloads: JoinSet<Result<(String, Vec<u8>)>>,
    mut deliver: impl FnMut(String, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let receive = async move {
        while let Some(joined) = downloads.join_next().await {
            let downloaded =
                joined.map_err(|e| Error::Build(format!("Download task failed: {e}")))?;
            let (name, bytes) = downloaded?;
            deliver(name, bytes)?;
        }
        Ok(())
    };
    within(limit, Some(step::DOWNLOAD), receive).await
}

/// A finished pipeline: its artifacts are delivered (or, for a warm, cached).
/// Only the cache write of a delivering build may be left.
pub(crate) struct Produced {
    /// The result.
    output: BuildOutput,
    /// The cache write still to do, if any.
    store_job: Option<StoreJob>,
    /// The build locks taken before the clone, if any: identical builds wait
    /// for this one as long as they are held.
    locks: Option<BuildLocks>,
}

impl Produced {
    /// An `output` with nothing left to store.
    fn complete(output: BuildOutput) -> Self {
        Self {
            output,
            store_job: None,
            locks: None,
        }
    }

    /// The same, holding `locks` until [`Self::finish`] is done.
    fn holding(mut self, locks: Option<BuildLocks>) -> Self {
        self.locks = locks;
        self
    }

    /// Do the cache write, if any ([`StoreJob::finish`]: bounded, a problem
    /// is only a warning on `reporter`), then free the build locks and hand
    /// out the result. In this order: a build that waits for this one looks
    /// for the result once the locks are free.
    pub(crate) async fn finish(self, reporter: &dyn ProgressReporter) -> BuildOutput {
        let Self {
            output,
            store_job,
            locks,
        } = self;
        if let Some(job) = store_job {
            job.finish(reporter).await;
        }
        turn::free(locks).await;
        output
    }
}

/// Command to build a project from any git reference.
///
/// Supports automatic detection of reference types:
/// - `123` → PR #123 (or branch if PR doesn't exist)
/// - `v1.0.0` → Tag (if exists) or branch
/// - `develop` → Branch
/// - `a1b2c3d` → Commit SHA
///
/// Explicit prefixes are also supported:
/// - `pr:123` → Force PR interpretation
/// - `tag:v1.0.0` → Force tag interpretation
/// - `tag:latest-stable` → Build from the latest stable tag (no alpha/beta/rc)
/// - `tag:previous-stable` → Build from the previous stable tag
/// - `tag:latest` → Build from the very latest tag (including prereleases)
/// - `tag:previous-latest` → Build from the tag before the very latest
/// - `branch:main` → Force branch interpretation
/// - `commit:a1b2c3d` → Force commit interpretation
/// - `release:5.6.8` → Download pre-built assets from GitHub Release
/// - `release:latest-stable` → Download the latest stable release (non-prerelease, non-draft)
/// - `release:previous-stable` → Download the previous stable release
/// - `release:latest` → Download the very latest non-draft release (including prereleases)
/// - `release:previous-latest` → Download the previous non-draft release
///
/// Version-like bare inputs (e.g., `5.6.8`, `v3.21.1`) are automatically
/// checked against the GitHub Release API before cloning, if the project
/// has releases enabled.
pub struct BuildCommand<'a> {
    github: &'a GitHubClient,
    registry: &'a ProjectRegistry,
    config: &'a Config,
    /// Shared artifact cache. `None` disables caching for this command
    /// (store unavailable or caching disabled by config). Held as an `Arc`
    /// so it can be cloned into `spawn_blocking` closures for cache I/O.
    store: Option<Arc<ArtifactStore>>,
    /// Why `store` is what it is, when the caller knows (see
    /// [`BuildCommand::with_cache_status`]).
    cache_status: Option<CacheStatus>,
    /// Test seam: the URL another repository's target clones and
    /// `ls-remote`s instead of `https://github.com/<full_name>.git` (a
    /// `file://` fixture), so the pipeline runs without the network.
    #[cfg(test)]
    target_url: Option<String>,
    /// Test seam: how the version lookup before the clone goes, instead of
    /// asking GitHub (its URL is GitHub's own, so no fake server can answer).
    #[cfg(test)]
    version_lookup: Option<VersionLookup>,
    /// Test seam: downloads a release's assets instead of
    /// [`download_asset_owned`], whose URL is GitHub's own.
    #[cfg(test)]
    asset_download: Option<AssetDownload>,
    /// Test seam: whether apvm runs in a container, so that the tests do not
    /// depend on where they run.
    #[cfg(test)]
    inside_container: bool,
    /// Test seam: what git was handed (see [`GitSeen`]).
    #[cfg(test)]
    git_seen: std::sync::Mutex<GitSeen>,
}

/// Test seam: how a version lookup before the clone goes.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum VersionLookup {
    /// It never ends.
    Stalls,
    /// It ends with this version (`None`: it failed).
    Ends(Option<&'static str>),
}

/// Test seam: a download of one asset, ending with its name and content.
#[cfg(test)]
pub(crate) type AssetDownloading =
    std::pin::Pin<Box<dyn Future<Output = Result<(String, Vec<u8>)>> + Send>>;

/// Test seam: starts the download of an asset.
#[cfg(test)]
pub(crate) type AssetDownload = fn(&ReleaseAsset) -> AssetDownloading;

/// Test seam: what a build handed git, recorded where it is handed over,
/// so tests check the call sites (not only the helpers they call).
#[cfg(test)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GitSeen {
    /// The token the `ls-remote` client (`RemoteGit`) holds, read from
    /// the built client, per resolution.
    pub(crate) remote_tokens: Vec<Option<String>>,
    /// The token the clone's workspace holds, per clone.
    pub(crate) workspace_tokens: Vec<Option<String>>,
    /// The clone directory's name and its temp directory's permission
    /// bits (`0` off Unix), per clone.
    pub(crate) clone_dirs: Vec<(String, u32)>,
}

impl<'a> BuildCommand<'a> {
    /// Create a new build command.
    ///
    /// `store` is the shared artifact cache (`None` to disable caching). The
    /// per-invocation `--no-cache` override lives on the [`BuildRequest`].
    pub fn new(
        github: &'a GitHubClient,
        registry: &'a ProjectRegistry,
        config: &'a Config,
        store: Option<Arc<ArtifactStore>>,
    ) -> Self {
        Self {
            github,
            registry,
            config,
            store,
            cache_status: None,
            #[cfg(test)]
            target_url: None,
            #[cfg(test)]
            version_lookup: None,
            #[cfg(test)]
            asset_download: None,
            #[cfg(test)]
            inside_container: false,
            #[cfg(test)]
            git_seen: std::sync::Mutex::default(),
        }
    }

    /// Test seam: what this command handed git so far.
    #[cfg(test)]
    pub(crate) fn git_seen(&self) -> GitSeen {
        self.git_seen
            .lock()
            .map(|seen| seen.clone())
            .unwrap_or_default()
    }

    /// Test seam: record `workspace`'s token, clone directory and mode.
    #[cfg(test)]
    fn see_workspace(&self, workspace: &BuildWorkspace) {
        let name = workspace
            .repo_path()
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(workspace.path()).map_or(0, |m| m.permissions().mode() & 0o777)
        };
        #[cfg(not(unix))]
        let mode = 0;
        if let Ok(mut seen) = self.git_seen.lock() {
            seen.workspace_tokens
                .push(workspace.github_token().map(str::to_string));
            seen.clone_dirs.push((name, mode));
        }
    }

    /// Test seam: clone another repository's target from `url` (see
    /// `target_url`).
    #[cfg(test)]
    pub(crate) fn with_target_url(mut self, url: impl Into<String>) -> Self {
        self.target_url = Some(url.into());
        self
    }

    /// Test seam: let the version lookup before the clone never end (see
    /// `version_lookup`).
    #[cfg(test)]
    pub(crate) fn with_stalled_version_lookup(self) -> Self {
        self.with_version_lookup(VersionLookup::Stalls)
    }

    /// Test seam: let the version lookup before the clone go as `lookup` says
    /// (see `version_lookup`).
    #[cfg(test)]
    pub(crate) fn with_version_lookup(mut self, lookup: VersionLookup) -> Self {
        self.version_lookup = Some(lookup);
        self
    }

    /// Test seam: download a release's assets with `download` (see
    /// `asset_download`).
    #[cfg(test)]
    pub(crate) fn with_asset_download(mut self, download: AssetDownload) -> Self {
        self.asset_download = Some(download);
        self
    }

    /// Test seam: be in a container (see `inside_container`).
    #[cfg(test)]
    pub(crate) fn inside_a_container(mut self) -> Self {
        self.inside_container = true;
        self
    }

    /// Record why the cache is (un)available, so [`BuildCommand::execute`]
    /// can say so: when caching is on but the cache is unusable
    /// ([`CacheStatus::Corrupted`] / [`CacheStatus::Unavailable`]), it emits
    /// one [`BuildEvent::Warning`] with the reason and the remedy instead of
    /// building uncached in silence. [`crate::Apvm`] always sets it.
    #[must_use]
    pub fn with_cache_status(mut self, status: CacheStatus) -> Self {
        self.cache_status = Some(status);
        self
    }

    /// Whether the cache should be consulted for this request: a store is
    /// available and the caller did not pass `--no-cache`.
    fn caching_enabled(&self, request: &BuildRequest) -> bool {
        self.store.is_some() && !request.no_cache
    }

    /// Report, once, that this run will not use the cache when the caller
    /// should know: caching is on but the cache is unusable (any run), or
    /// warming was requested without a cache. The pipeline still runs to
    /// completion either way.
    fn warn_if_uncached(&self, reporter: &dyn ProgressReporter, warm_cache: bool) {
        let unusable = self
            .cache_status
            .as_ref()
            .and_then(|status| status.warning(&self.config.cache_dir));
        if let Some(warning) = unusable {
            reporter.report(&BuildEvent::Warning(warning));
        } else if warm_cache && self.store.is_none() {
            // Warming needs a cache to warm: without one it populates
            // nothing, so the caller must not think the cache is now primed.
            reporter.report(&BuildEvent::Warning(
                "cache warming was requested, but the artifact cache is disabled or unavailable; \
                 nothing will be cached"
                    .to_string(),
            ));
        }
    }

    /// Execute the build described by `request`, with automatic ref detection.
    ///
    /// Orchestrates the phases and delegates the work (all private helpers):
    /// 1. Registry lookup + platform-support check (for a build in a
    ///    container: whether that is possible; either after step 3 if it
    ///    [may be a download](crate::may_download_release)) + private-repo auth check
    ///    (all fail-fast, before any network or git work). Every later step
    ///    reads the repository identity from one `BuildTarget` (the
    ///    project's registry repository, `BuildTarget::registry`).
    /// 2. Early GitHub resolution (`try_early_resolve_github_ref`).
    /// 3. Release refs short-circuit to `download_release`.
    /// 4. Reference resolution (`resolve_reference`); a fork PR of the
    ///    registry owner is marked trusted (`trust::mark_trusted_owner`,
    ///    plan S16: it then builds as a same-repo PR, but its checkout stays
    ///    pinned); any fork PR whose head commit is unknown is refused
    ///    (`refuse_unpinned_fork`). Reported as
    ///    [`BuildEvent::ReferenceResolved`]; an
    ///    untrusted fork PR warm is refused here (such builds are never
    ///    cached), then the trust gate ([`ensure_fork_approved`] with the
    ///    request's [`ForkApproval`]): an unapproved untrusted fork PR stops
    ///    here, before the cache.
    /// 5. Pre-clone cache fast path: the cache key is found once
    ///    (`cache_key`) and looked up (`serve_from_cache`); a full hit
    ///    returns here without cloning. After a miss, wait while others build
    ///    all that is missing (`take_turn`), then look again, or build
    ///    holding the locks that make identical builds wait for this one.
    /// 6. Clone → checkout → build → collect (`run_clone_build`), which also
    ///    does post-checkout partial reuse and best-effort cache warming (both
    ///    skipped for an approved untrusted fork PR, which is never cached).
    ///
    /// A request with [`BuildRequest::local`] leaves after step 1 for the
    /// local-repository pipeline (`local_build::run_local_build`): no
    /// private-repo token check, no GitHub resolution, no cache.
    ///
    /// A request with [`BuildRequest::from_repo`] (another GitHub
    /// repository, plan S7–S13) is refused with a local source, when
    /// warming, or for a `release:` ref, before any network call; its
    /// target comes from GitHub's metadata (`BuildTarget::from_repo`: the
    /// canonical name decides trust, the token check and git token follow
    /// its visibility). After resolving, a ref without a full commit is
    /// refused (`from_repo::refuse_unpinned_target`), the source-repo gate
    /// runs before the fork gate, the cache is never read nor written, and
    /// every checkout is pinned to the resolved commit.
    ///
    /// # Warm mode
    ///
    /// When `warm_cache` is `true` the pipeline runs identically but delivers
    /// **nothing** to `request.output_dir` (which is empty and ignored): the
    /// fast path / partial reuse copy nothing, freshly built or downloaded
    /// artifacts are only stored into the cache, and the returned artifacts are
    /// re-pointed at their canonical in-cache paths. `build()` always passes
    /// `false`; only `warm_cache()` passes `true`, so the delivering behavior of
    /// `build()` can never be turned off through a [`BuildRequest`].
    ///
    /// # Licenses
    ///
    /// The steps above never see [`BuildRequest::license`]: it is taken out
    /// first, they deliver into a private folder, and the licensed copy goes
    /// from there to `request.output_dir` (`commands::licensed`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::PrivateRepoNoToken`] if the project's repository is
    /// private and no GitHub token is configured. This check happens early to
    /// provide a clear error message before any git operations are attempted.
    /// Returns [`Error::ForkNotApproved`] / [`Error::ForkApprovalStale`] for an
    /// untrusted fork PR the request does not approve (step 4).
    /// [`Error::Container`] for a build in a container that is not possible
    /// (before any work, or once a version turned out to be no release; never
    /// for a release), or could not start or gave no usable zip. Local builds: see
    /// `local_build::run_local_build` ([`Error::LocalRepo`],
    /// [`Error::LocalRepoNotTrusted`], …). Another repository:
    /// [`Error::InvalidSourceRepo`], [`Error::SourceRepoNotFound`],
    /// [`Error::SourceRepoNotTrusted`], [`Error::SourceRepoApprovalStale`],
    /// [`Error::Cache`] (warming), [`Error::GitHub`] (a metadata lookup
    /// GitHub refused other than with 404). A license: [`Error::License`] for
    /// a project that takes none, [`Error::Cache`] when warming, both before
    /// any work, and [`Error::Sites`] when the build made no valid plugin zip
    /// to put it in. Limits ([`BuildRequest::limits`]):
    /// [`Error::BuildTimedOut`], and [`Error::Config`] for one of zero.
    ///
    /// # Panics
    ///
    /// On a Tokio runtime without time enabled (`enable_all` enables it):
    /// always with a time limit, the default, and with a store also
    /// without one.
    pub async fn execute(
        &self,
        request: BuildRequest,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Result<BuildOutput> {
        let limits = request.limits;
        limits.check()?;
        let work = self.produce(request, reporter, warm_cache);
        let produced = within(limits.build, None, work).await?;
        Ok(produced.finish(reporter).await)
    }

    /// [`execute`](Self::execute) up to delivery: everything but the cache
    /// write of a delivering build, returned as [`Produced`]'s job. A warm
    /// still stores in here: the write is its result, and reads files that
    /// go when this returns.
    ///
    /// The caller applies the build limit around this, so nothing may be
    /// awaited once everything is delivered: a delivered build would be
    /// reported as timed out (`delivery_tests` checks it).
    ///
    /// # Errors
    ///
    /// As [`execute`](Self::execute); nothing is left to store then.
    pub(crate) async fn produce(
        &self,
        mut request: BuildRequest,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Result<Produced> {
        // Taken out: what builds and caches never sees the key.
        let Some(license) = request.license.take() else {
            return self.produce_plain(request, reporter, warm_cache).await;
        };
        licensed::refuse_warm(warm_cache)?;
        let file = self.registry.license_file(&request.project, &license)?;
        let hints = self.registry.plugin_hints()?;
        let limit = request.limits.step;
        let stage = Stage::replacing_output_of(&mut request, &self.config.cache_dir)?;
        let mut produced = self
            .produce_plain(request, &HoldSuccess(reporter), warm_cache)
            .await?;
        let inspect = stage.inspect(&produced.output, hints);
        let package = within(limit, Some(step::ADD_LICENSE), inspect).await?;
        // Nothing may be awaited from here on.
        stage.deliver(&mut produced.output, &package, &license, &file, reporter)?;
        Ok(produced)
    }

    /// [`produce`](Self::produce) without a license: the whole pipeline, the
    /// same whether a license is added to its zip afterwards or not.
    ///
    /// # Errors
    ///
    /// As [`execute`](Self::execute); nothing is left to store then.
    async fn produce_plain(
        &self,
        request: BuildRequest,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Result<Produced> {
        debug_assert!(request.license.is_none(), "the key must stay in `produce`");

        // 1. Look up project in registry.
        let project_info = self.registry.get(&request.project)?;

        // Fail fast if this project cannot be built on the current platform,
        // or in the container asked for, BEFORE any network or git work. An
        // unsupported host (e.g. Imagify on Windows, whose packaging script needs
        // a Unix toolchain) gets an instant, actionable error instead of failing
        // deep inside the build. A download needs neither: what may be one waits
        // until that is known (3c).
        let checks_later = container::may_download_release(
            project_info,
            &request.git_ref,
            request.local.as_ref(),
            request.from_repo.as_ref(),
        );
        if !checks_later {
            self.ensure_possible(&request, project_info)?;
        }

        // For most builders the caller's version is spliced into shell-executed
        // build commands, so reject an unsafe one here — before any clone —
        // rather than after checkout. `resolve_version` remains the authoritative
        // check (it also covers detected and builder-default versions); this only
        // saves the caller a pointless clone. Builders that discard the supplied
        // version get the same check: stricter than needed, but nonsense input is
        // better refused than silently ignored.
        if let Some(version) = request.version.as_deref() {
            ensure_safe_version(&request.project, version)?;
        }

        // Another repository: refuse what it can never do (with a local
        // source, a warm, a release) before any network call.
        from_repo::refuse_conflicts(&request, warm_cache)?;
        from_repo::refuse_release_ref(&request)?;

        // A local-repository build takes its own pipeline from here: no
        // token (but to hide it), no GitHub resolution, never the cache.
        if let Some(source) = &request.local {
            return local_build::run_local_build(
                &request,
                source,
                project_info,
                self.config.github_token.as_deref(),
                reporter,
                warm_cache,
            )
            .await
            .map(Produced::complete);
        }

        // 2. Validate authentication for private repositories (fail-fast),
        // BEFORE any git operation, so users get a clear, actionable error
        // instead of a cryptic "Authentication failed" from git. For
        // another repository, the target's visibility decides (not the
        // registry project's).
        let limit = request.limits.step;
        let look_up = self.build_target(&request, project_info, reporter);
        let target = within(limit, Some(step::RESOLVE), look_up).await?;
        target.ensure_token(self.config.github_token.as_deref())?;

        self.warn_if_uncached(reporter, warm_cache);

        // 3. Early-resolve GitHub refs that don't need a local repo (PRs,
        // releases, version-as-release). See `try_early_resolve_github_ref`.
        let look_up = self.try_early_resolve_github_ref(
            &request.git_ref,
            &target.owner,
            &target.repo,
            target.has_releases,
            reporter,
        );
        let early_resolved = within(limit, Some(step::RESOLVE), look_up).await?;

        // 3b. Release refs download pre-built assets, skipping clone/build.
        // Never another repository's (refused before; kept total).
        if let Some(resolved) = &early_resolved
            && let RefSource::Release(tag) = &resolved.source
        {
            if let Some(other) = &target.other_repo {
                return Err(from_repo::release_refused(
                    &request.git_ref,
                    &other.full_name,
                ));
            }
            return self
                .download_release(&request, project_info, &target, tag, reporter, warm_cache)
                .await;
        }

        // 3c. No release of that name: it is a build after all.
        if checks_later {
            self.ensure_possible(&request, project_info)?;
        }

        // 4. Resolve the reference to a concrete commit before cloning, and
        // trust a fork PR of the registry owner (S16) before any gate.
        let resolve = self.resolve_reference(early_resolved, &target, &request.git_ref, reporter);
        let mut resolved = within(limit, Some(step::RESOLVE), resolve).await?;
        trust::mark_trusted_owner(&mut resolved, project_info);
        refuse_unpinned_fork(&resolved)?;
        from_repo::refuse_unpinned_target(&resolved, &target)?;

        self.build_resolved_on(
            &request,
            project_info,
            &target,
            resolved,
            reporter,
            warm_cache,
        )
        .await
    }

    /// Check that `project` can be built where `request` wants it: on this
    /// platform, or in a container, which needs nothing of the platform. Not
    /// for a release that is downloaded: that needs neither.
    ///
    /// # Errors
    ///
    /// The builder's; or [`container::container_possible`]'s.
    fn ensure_possible(&self, request: &BuildRequest, project: &Project) -> Result<()> {
        if request.container.is_none() {
            return project.builder.ensure_platform_supported();
        }
        #[cfg(not(test))]
        return container::container_possible(project);
        #[cfg(test)]
        container::possible(project, self.inside_container)
    }

    /// The repository this request builds from: the project's registry
    /// repository, or [`BuildRequest::from_repo`]'s, looked up on GitHub
    /// ([`GitHubClient::get_repository`]) and mapped by
    /// [`BuildTarget::from_repo`] (canonical name, trust, visibility).
    ///
    /// # Errors
    ///
    /// [`Error::SourceRepoNotFound`] when GitHub answers 404 (missing, or
    /// private and hidden from the token); [`Error::GitHub`] /
    /// [`Error::Git`] when the lookup fails or GitHub's answer is
    /// unexpected; [`Error::InvalidSourceRepo`] for the project's own
    /// repository.
    async fn build_target(
        &self,
        request: &BuildRequest,
        project_info: &Project,
        reporter: &dyn ProgressReporter,
    ) -> Result<BuildTarget> {
        let Some(repo) = &request.from_repo else {
            return Ok(BuildTarget::registry(project_info));
        };
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Preflight,
            message: format!("Looking up repository {repo}"),
        });
        let found = self.github.get_repository(repo).await;
        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Preflight,
        });
        let meta = found?.ok_or_else(|| Error::SourceRepoNotFound {
            repo: repo.full_name(),
        })?;
        #[cfg_attr(
            not(test),
            expect(unused_mut, reason = "only the test seam rewrites it")
        )]
        let mut target = BuildTarget::from_repo(&meta, project_info)?;
        #[cfg(test)]
        if let Some(url) = &self.target_url {
            target.repo_url = url.clone();
        }
        Ok(target)
    }

    /// Build (or warm) an already resolved reference: report it, gate it,
    /// then serve it from the cache or clone and build it (steps 4–6 of
    /// [`execute`](Self::execute)).
    ///
    /// `resolved` must already be marked (`trust::mark_trusted_owner`): a
    /// fork of the registry owner counts as a same-repo PR below. An
    /// untrusted fork PR warm is refused first ([`refuse_fork_warm`]: such
    /// builds are never cached). The trust gate ([`ensure_fork_approved`])
    /// then runs right after [`BuildEvent::ReferenceResolved`] and
    /// **before** the cache fast path, so even a fully cached untrusted
    /// fork PR needs the request's approval. The cache itself holds no
    /// trust: reading a full hit for an approved fork commit is safe only
    /// because untrusted fork builds are never stored (`run_clone_build`,
    /// [`trust::is_cacheable`]), so anything cached at that commit was
    /// built from trusted code.
    ///
    /// # Errors
    ///
    /// [`Error::Cache`] when warming an untrusted fork PR, and
    /// [`Error::ForkNotApproved`] / [`Error::ForkApprovalStale`] from the
    /// gate (in both cases nothing served, cloned or run); otherwise any
    /// error of `run_clone_build`.
    ///
    /// `project_info` supplies the name and builder; `target` the repository
    /// the code is fetched and cloned from.
    async fn build_resolved_on(
        &self,
        request: &BuildRequest,
        project_info: &Project,
        target: &BuildTarget,
        resolved: ResolvedRef,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Result<Produced> {
        // Surface *what* was resolved (branch/tag/commit/PR) before any clone
        // or cache work, so consumers can display it up front (and show
        // which PR a refused approval is about).
        reporter.report(&BuildEvent::ReferenceResolved {
            resolved: resolved.clone(),
        });

        // An untrusted fork warm could only be dropped: refuse it before
        // asking for an approval that could not help.
        refuse_fork_warm(&resolved, warm_cache)?;

        // Trust gates, in this order (plan S8, S16): another repository of
        // an untrusted owner needs the caller's approval for this exact
        // commit; then a fork PR not owned by the registry owner (also
        // inside another repository) needs it too, even when that commit
        // is cached. Its code can't reach the cache by another path
        // (`commit:<sha>`, partial reuse) because untrusted fork builds are
        // never stored (cache keys hold no trust).
        // The same in a container, only worded for it.
        let in_container = request.container.is_some();
        if let Some(other) = &target.other_repo {
            trust::ensure_source_repo_approved(other, &resolved, &request.fork_approval)
                .map_err(|refusal| refusal.for_build_in(in_container))?;
        }
        ensure_fork_approved(&resolved, &request.fork_approval)
            .map_err(|refusal| refusal.for_build_in(in_container))?;

        // 5. Pre-clone cache fast path (cases A/B/C). On a full hit the
        // artifacts are already delivered (or, when warming, already fully
        // cached) — no clone, no build.
        let mut locks = None;
        if let Some(key) = &self
            .cache_key(request, project_info, target, &resolved, reporter)
            .await
        {
            let serve = || self.serve_from_cache(key, request, &resolved, reporter, warm_cache);
            if let Some(output) = serve().await {
                return Ok(Produced::complete(output));
            }
            // Not cached: another build may be at it.
            match self.turn(key, request, target, &resolved, reporter).await {
                Turn::Build(held) => locks = held,
                Turn::Cached => {
                    if let Some(output) = serve().await {
                        return Ok(Produced::complete(output));
                    }
                    // Cleaned meanwhile, or not to be copied: build, without
                    // a second wait.
                }
            }
        }

        // 6. Clone → checkout → build → collect (with post-checkout partial
        // reuse and best-effort cache warming inside). On an error, or when
        // this is dropped, the locks go with it: nothing will be stored.
        let produced = self
            .run_clone_build(
                request,
                project_info,
                target,
                resolved,
                reporter,
                warm_cache,
            )
            .await?;
        Ok(produced.holding(locks))
    }

    /// Whether to build `key` now ([`take_turn`]): waits while others build
    /// all of it that is not cached. To be asked after a miss.
    ///
    /// A build that will not be stored, now or by others, never waits nor
    /// makes others wait: that of an untrusted fork PR has a key, as it may
    /// be served from the cache once approved, but is never stored
    /// ([`BuildTarget::caches`]). An abbreviated commit is no key for a lock.
    async fn turn(
        &self,
        key: &CacheKey,
        request: &BuildRequest,
        target: &BuildTarget,
        resolved: &ResolvedRef,
        reporter: &dyn ProgressReporter,
    ) -> Turn {
        let Some(store) = self.store.clone() else {
            return Turn::Build(None);
        };
        if !target.caches(resolved) || !is_full_sha(&key.commit) {
            return Turn::Build(None);
        }
        let (project, key) = (request.project.clone(), key.clone());
        let version = shown_version(&key.version);
        let build = format!("{project} v{version} @ {}", &key.commit[..7]);
        let ask = move || {
            let build = BuildKey::new(&project, &key.version, &key.commit)?;
            store.claim_build(&build, &key.variants)
        };
        take_turn(ask, &build, request.limits, reporter).await
    }

    /// The commit whose cached build may be read before cloning.
    ///
    /// `None` when caching is off or `--no-cache` is set, for another
    /// repository's `target` (it never reads the cache, plan S9), and when
    /// `resolved` has no commit yet: the post-checkout reuse still applies
    /// once HEAD is known.
    fn readable_commit<'r>(
        &self,
        request: &BuildRequest,
        target: &BuildTarget,
        resolved: &'r ResolvedRef,
    ) -> Option<&'r str> {
        if target.other_repo.is_some() || !self.caching_enabled(request) {
            return None;
        }
        resolved.commit_sha.as_deref()
    }

    /// Find, before cloning, the key under which the cache holds this build.
    /// Looks nothing up in the cache: [`serve_from_cache`](Self::serve_from_cache)
    /// does, as often as needed for one key.
    ///
    /// A hit requires an exact `(commit, version)` match, so the version must
    /// be known here. When it isn't predictable statically (a source-versioned
    /// builder with no `--ver`),
    /// [`detect_version_pre_clone_on`](Self::detect_version_pre_clone_on)
    /// fetches the source version file(s) at the commit from `target`'s
    /// repository and reads it without cloning. That asks GitHub and reports
    /// "Detecting version", so call this **once per build** and keep the key.
    ///
    /// Returns `None` (clone, and let the post-checkout reuse decide against
    /// the authoritative version) when the cache is not to be read or the
    /// commit is unknown ([`readable_commit`](Self::readable_commit)), or when
    /// the version cannot be determined before checkout. So also for a detected
    /// one that is [reserved](is_reserved): it could name the entry of a build
    /// in a container, and the check after the checkout refuses it.
    async fn cache_key(
        &self,
        request: &BuildRequest,
        project_info: &Project,
        target: &BuildTarget,
        resolved: &ResolvedRef,
        reporter: &dyn ProgressReporter,
    ) -> Option<CacheKey> {
        let commit = self.readable_commit(request, target, resolved)?;
        let builder = project_info.builder.as_ref();
        let version = match cache::predicted_version(builder, request.version.as_deref()) {
            Some(version) => version,
            None => {
                let limit = request.limits.step;
                self.detect_version_pre_clone_on(project_info, target, commit, limit, reporter)
                    .await
                    .filter(|detected| !is_reserved(detected))?
            }
        };
        Some(CacheKey {
            commit: commit.to_string(),
            version: stored_version(&version, request.container.is_some()),
            variants: cache::variant_keys(builder, &request.variant_refs()),
        })
    }

    /// Look `key` up and, on a **full** hit (every variant of the key cached
    /// at its commit and version), serve the build from the cache
    /// (behavior-matrix cases A/B).
    ///
    /// In a normal build the artifacts are copied into the output directory;
    /// when warming (`warm_cache`) nothing is copied — a full hit means the
    /// commit is already fully cached, so the returned artifacts simply
    /// reference the cache.
    ///
    /// `key` comes from [`cache_key`](Self::cache_key) for the same `request`
    /// and `resolved`. Each call is one look at the cache with its own `Cache`
    /// phase, so a caller may ask again after a miss.
    ///
    /// Returns `None` when the lookup misses or errors, or there is no store.
    async fn serve_from_cache(
        &self,
        key: &CacheKey,
        request: &BuildRequest,
        resolved: &ResolvedRef,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Option<BuildOutput> {
        let store = self.store.clone()?;
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Cache,
            message: format!(
                "Checking cache for commit {}",
                key.commit.chars().take(7).collect::<String>()
            ),
        });
        let hit = cache::fast_path_lookup_and_copy(
            store,
            request.project.clone(),
            key.commit.clone(),
            Some(key.version.clone()),
            key.variants.clone(),
            request.output_dir.clone(),
            !warm_cache,
        )
        .await;
        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Cache,
        });

        let hit = hit?;
        reporter.report(&BuildEvent::BuildSucceeded {
            artifacts: hit.artifacts.iter().map(|a| a.path.clone()).collect(),
        });
        Some(output_of_hit(hit, request, resolved))
    }

    /// Detect the version **before cloning** by fetching the builder's version
    /// source file(s) at `commit` and running the builder's own
    /// [`detect_version`](crate::build::plugins::Builder::detect_version) over
    /// them.
    ///
    /// This lets a source-versioned builder (WP Rocket / Imagify, whose version
    /// cannot be predicted statically) still take the pre-clone cache fast path.
    /// A commit is immutable, so the version read here is exactly the one a full
    /// build of that commit would produce — the cache key is correct, and no
    /// source override is needed later (source already carries this version).
    ///
    /// Best-effort: returns `None` when the builder declares no version files,
    /// on any fetch/parse failure (missing file, network/auth error), or once
    /// `limit` has passed, and the caller falls back to cloning. It never
    /// errors — a detection miss must never break a build.
    ///
    /// `target` is the repository the version file(s) are fetched from.
    async fn detect_version_pre_clone_on(
        &self,
        project_info: &Project,
        target: &BuildTarget,
        commit: &str,
        limit: Option<Duration>,
        reporter: &dyn ProgressReporter,
    ) -> Option<String> {
        let files = project_info.builder.version_source_files();
        if files.is_empty() {
            return None;
        }

        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Preflight,
            message: format!(
                "Detecting version at {}",
                commit.chars().take(7).collect::<String>()
            ),
        });
        let look_up = self.fetch_and_detect_version(project_info, target, commit, &files);
        let look_up = async { Ok(look_up.await) };
        let detected = within(limit, Some(step::RESOLVE), look_up)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "pre-clone version lookup stopped; will clone");
                None
            });
        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Preflight,
        });

        if let Some(version) = &detected {
            tracing::info!(%version, %commit, "detected version before cloning");
        }
        detected
    }

    /// Fetch `files` at `commit` and detect the version from them. Split from
    /// [`detect_version_pre_clone_on`](Self::detect_version_pre_clone_on) so the fetch
    /// (network) and the parsing (pure, unit-tested via
    /// [`detect_version_from_files`]) stay separable. The files come from
    /// `target`'s repository; `project_info`'s builder parses them.
    async fn fetch_and_detect_version(
        &self,
        project_info: &Project,
        target: &BuildTarget,
        commit: &str,
        files: &[&str],
    ) -> Option<String> {
        #[cfg(test)]
        match self.version_lookup {
            Some(VersionLookup::Stalls) => return std::future::pending().await,
            Some(VersionLookup::Ends(version)) => return version.map(str::to_string),
            None => {}
        }
        let mut fetched: Vec<(&str, Vec<u8>)> = Vec::with_capacity(files.len());
        for path in files {
            match self
                .github
                .get_file_content(&target.owner, &target.repo, path, commit)
                .await
            {
                Ok(Some(bytes)) => fetched.push((path, bytes)),
                Ok(None) => {
                    tracing::debug!(%path, %commit, "version file absent; cannot detect pre-clone");
                    return None;
                }
                Err(e) => {
                    tracing::debug!(error = %e, %path, "pre-clone version fetch failed; will clone");
                    return None;
                }
            }
        }
        detect_version_from_files(project_info.builder.as_ref(), &fetched)
    }

    /// Resolve a git reference to a concrete commit **before** cloning.
    ///
    /// Reuses the early GitHub resolution when present; otherwise runs the
    /// remote-enabled [`RefResolver`] (`git ls-remote` + commits API) so an
    /// unresolvable reference fails here — before any repository is cloned —
    /// and a resolvable one carries its commit SHA, ready for a cache lookup.
    /// The reference is resolved against `target`'s repository.
    async fn resolve_reference(
        &self,
        early_resolved: Option<ResolvedRef>,
        target: &BuildTarget,
        git_ref: &str,
        reporter: &dyn ProgressReporter,
    ) -> Result<ResolvedRef> {
        match early_resolved {
            Some(resolved) => {
                tracing::debug!(
                    "Using early-resolved ref: {} → {}",
                    resolved.source.description(),
                    apvm_sites::printable(&resolved.git_ref)
                );
                Ok(resolved)
            }
            None => {
                reporter.report(&BuildEvent::PhaseStarted {
                    phase: BuildPhase::Preflight,
                    message: format!(
                        "Resolving '{}' against remote",
                        crate::git::shown_ref(git_ref)
                    ),
                });
                let token = target.git_token(self.config.github_token.as_deref());
                let remote = RemoteGit::new(&target.repo_url, token);
                // Recorded from the built client: what it will really send.
                #[cfg(test)]
                if let Ok(mut seen) = self.git_seen.lock() {
                    seen.remote_tokens.push(remote.token().map(str::to_string));
                }
                let resolver =
                    RefResolver::new(self.github, &target.owner, &target.repo).with_remote(remote);
                let result = resolver.resolve(git_ref).await;
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                let resolved = result?;
                tracing::info!(
                    "Resolved '{}' to {} without cloning{}",
                    apvm_sites::printable(git_ref),
                    apvm_sites::printable(&resolved.detailed_description()),
                    resolved
                        .commit_sha
                        .as_deref()
                        .map(|sha| format!(" (commit {})", sha.chars().take(7).collect::<String>()))
                        .unwrap_or_default()
                );
                Ok(resolved)
            }
        }
    }

    /// Clone the repository, check out the resolved ref, build, and collect
    /// artifacts into the request's output directory.
    ///
    /// Reached when the pre-clone fast path did not fully hit. Once the
    /// authoritative version + commit are known (post-checkout), it performs
    /// **partial reuse**: requested variants already cached are copied from the
    /// store (origin [`ArtifactOrigin::Cache`]) and only the missing ones are
    /// built (origin [`ArtifactOrigin::Built`]). Storing the full delivered set
    /// is left to the returned [`Produced`]. The workspace is a temporary
    /// directory that is auto-cleaned when it drops, so artifacts are collected
    /// to the output directory before it goes out of scope.
    ///
    /// When `warm_cache` is set nothing is collected to an output directory:
    /// reused variants reference the cache in place, freshly built variants stay
    /// in the (still-live) workspace only long enough for the best-effort warm
    /// to copy them into the cache, and the returned artifacts are then
    /// re-pointed at their canonical in-cache paths.
    ///
    /// Any fork PR is built from the exact commit it was resolved (and, if
    /// untrusted, approved) at ([`checkout_resolved_on`] verifies HEAD before
    /// anything else). An untrusted one also builds without apvm's
    /// credential variables ([`trust::CREDENTIAL_ENV_VARS`]) and never
    /// touches the cache after checkout: no partial reuse, no store
    /// ([`trust::is_cacheable`]).
    ///
    /// Another repository's target ([`BuildTarget::from_repo`]) is cloned
    /// into a private workspace with a registry-named clone directory
    /// (`from_repo::target_workspace`), every ref is checked out pinned to
    /// its resolved commit, the checkout must hold the project's identity
    /// files ([`checked_out::ensure_identity`]) before anything runs, an
    /// untrusted owner's code builds without the credential variables, and
    /// the cache is never used ([`BuildTarget::caches`]).
    ///
    /// # Errors
    ///
    /// Any clone, checkout (including a HEAD that is not the commit to
    /// build), build, collect or cache error; [`Error::InvalidSourceRepo`]
    /// when another repository's checkout is not the project's.
    ///
    /// `target` is the repository cloned (a registry clone's default branch
    /// is checked out and pulled before the resolved ref; another
    /// repository's clone has no checkout before the pinned one);
    /// `project_info` names the workspace and supplies the builder.
    async fn run_clone_build(
        &self,
        request: &BuildRequest,
        project_info: &Project,
        target: &BuildTarget,
        resolved: ResolvedRef,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Result<Produced> {
        let output_dir = request.output_dir.as_path();
        let builder = project_info.builder.as_ref();
        let variants = request.variant_refs();

        // Create isolated build workspace (auto-cleaned on drop) and clone.
        let workspace =
            from_repo::target_workspace(project_info, target, self.config.github_token.as_deref())?;
        #[cfg(test)]
        self.see_workspace(&workspace);

        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Clone,
            message: format!("Cloning {}", target.repo_url),
        });
        let limit = request.limits.step;
        let clone = clone_target(&workspace, target);
        within(limit, Some(step::CLONE), clone).await?;
        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Clone,
        });

        let repo = workspace.cloned_repository("run_clone_build()")?;

        // A registry clone is reset onto its default branch first; another
        // repository's empty clone goes straight to the pinned commit.
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Checkout,
            // Escaped: a PR's label comes from GitHub (the CLI prints raw).
            message: format!(
                "Checking out {}",
                apvm_sites::printable(&resolved.detailed_description())
            ),
        });
        let check_out = async {
            if target.other_repo.is_none() {
                reset_to_default_branch(&workspace, target).await?;
            }
            // Checkout the resolved ref (by its exact kind, never a lookalike;
            // commits and PRs verified), before any cache reuse or build step.
            let other = target.other_repo.as_ref();
            checkout_resolved_on(&workspace, &resolved, other, reporter).await?;
            // Commit SHA after checkout — authoritative record of what was built.
            repo.get_head_commit_pair().await
        };
        let (commit, commit_short) = within(limit, Some(step::CHECK_OUT), check_out).await?;

        // Another repository's code must be this project's, checked before
        // anything reads or runs it (as local builds do).
        if let Some(other) = &target.other_repo {
            checked_out::ensure_identity(project_info, repo.path(), &commit_short, |reason| {
                from_repo::identity_error(other, reason)
            })?;
        }
        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Checkout,
        });

        // Resolve version AFTER checkout so detect_version sees the right files.
        let resolved_version = self.resolve_version(
            &request.project,
            request.version.as_deref(),
            builder,
            repo.path(),
        )?;

        tracing::info!(
            "Building {} v{} from {}",
            request.project,
            resolved_version,
            apvm_sites::printable(&resolved.detailed_description())
        );
        if variants.is_empty() {
            tracing::info!("Building all variants");
        } else {
            tracing::info!("Building variants: {}", variants.join(", "));
        }

        let branch = branch_label(&resolved);
        tracing::debug!(
            "Checked out {} at commit {}",
            apvm_sites::printable(&resolved.git_ref),
            commit_short
        );

        // Post-checkout partial reuse (behavior-matrix cases D/E/F). Now that
        // the authoritative version + commit are known, copy whichever
        // requested variants are already cached and build only the rest.
        // Never for an untrusted fork PR nor another repository: such a
        // build must not touch the cache (this gates the store below too).
        let cacheable = target.caches(&resolved);
        let caching = cacheable && self.caching_enabled(request);
        let keys = cache::variant_keys(builder, &variants);
        let reuse = if let (true, Some(store)) = (caching, self.store.clone()) {
            reporter.report(&BuildEvent::PhaseStarted {
                phase: BuildPhase::Cache,
                message: format!("Checking cache for v{resolved_version} @ {commit_short}"),
            });
            let outcome = cache::reuse_and_copy(
                store,
                request.project.clone(),
                stored_version(&resolved_version, request.container.is_some()),
                commit.clone(),
                keys.clone(),
                output_dir.to_path_buf(),
                !warm_cache,
            )
            .await;
            reporter.report(&BuildEvent::PhaseCompleted {
                phase: BuildPhase::Cache,
            });
            outcome
        } else {
            ReuseOutcome {
                to_build: keys,
                ..ReuseOutcome::default()
            }
        };
        let ReuseOutcome {
            reused,
            in_cache,
            to_build,
        } = reuse;

        // Records a source version rewrite when it happens in the build path.
        let mut version_override: Option<VersionOverride> = None;
        // What is known of the container, if it is a build in one.
        let mut container = unknown_container(request);

        // The files for the cache write below; empty when nothing is stored.
        let mut files = FilesToStore::default();

        // Build only the variants not served from the cache (if any).
        let mut artifacts = reused;
        if to_build.is_empty() {
            // Everything was reused — skip the builder entirely.
            tracing::info!(
                "All {} requested variant(s) reused from cache",
                artifacts.len()
            );
            let paths = artifacts.iter().map(|a| a.path.clone()).collect();
            reporter.report(&BuildEvent::BuildSucceeded { artifacts: paths });
        } else {
            if !artifacts.is_empty() {
                tracing::info!(
                    "Reusing {} cached variant(s); building {} more",
                    artifacts.len(),
                    to_build.len()
                );
            }
            // For a single-output builder the lone key is `None`; passing an
            // empty variant slice builds that one output. For a multi-variant
            // builder these are the concrete variant ids still needed.
            let build_variant_strs: Vec<&str> =
                to_build.iter().filter_map(|k| k.as_deref()).collect();

            // Rewrite a pinned version into the source and build (untrusted
            // code without credentials). The artifacts stay in the (still
            // live) workspace until the cache write has its own copy: once in
            // output_dir, another build may replace them. Warming never
            // delivers them; their paths are re-pointed to the cache
            // afterwards. Origin stays `Built`.
            let spec = CheckedOut {
                workspace: &workspace,
                builder,
                version: &resolved_version,
                pinned: request.version.is_some(),
                strip_credentials: target.strips_credentials(&resolved),
                step_limit: request.limits.step,
                token: self.config.github_token.as_deref(),
                advisor: request.advisor.as_ref(),
                place: Place::of(request),
            };
            let keep = Delivery::KeepInWorkspace;
            let built = build_checked_out(&spec, &build_variant_strs, keep, reporter).await?;
            version_override = built.version_override;
            container = built.container;
            if cacheable && self.store.is_some() {
                files = FilesToStore::of_workspace(&built.artifacts, warm_cache);
            }
            let delivery = if warm_cache {
                keep
            } else {
                Delivery::Output(output_dir)
            };
            artifacts.extend(deliver(&workspace, built.artifacts, delivery)?);
        }

        // Workspace is automatically cleaned up when it goes out of scope.
        let variants_built = variants_built(&artifacts);
        let mut output = BuildOutput {
            result: BuildResult::new(
                artifacts,
                output_dir.to_path_buf(),
                resolved_version,
                variants_built,
            ),
            resolved_ref: resolved,
            commit,
            commit_short,
            branch,
            version_override,
            local: None,
            from_repo: target.other_repo_name(),
            license: None,
            container,
        };

        // Best-effort warm: record the full delivered set under its
        // authoritative (version, commit). Gated on store presence only — NOT
        // on `caching` — so `--no-cache` (which skips *reading* the cache)
        // still writes, keeping the cache fresh. Only a store that could not be
        // opened / disabled config (`store == None`) skips warming. Idempotent:
        // reused files are recognized, not recopied; never fails the build.
        //
        // A delivered build leaves the write to the caller. In warm mode it is
        // the whole point (built artifacts are still in the workspace and
        // copied in here), and the returned build lets us re-point the
        // artifacts at their stable in-cache paths before the workspace is
        // dropped.
        //
        // An untrusted fork PR's or another repository's build is never
        // stored (cache keys hold no trust, nor the repository).
        let mut store_job = None;
        if !cacheable {
            tracing::debug!("untrusted fork PR or other-repository build: not stored in the cache");
        } else if let Some(store) = self.store.clone() {
            let metadata = output.to_build_metadata(&request.project);
            let files = files.reusing(in_cache);
            if !warm_cache {
                store_job = Some(StoreJob::build(store, metadata, files));
            } else {
                let write =
                    async { Ok(cache::store_build(store, metadata, files, reporter).await) };
                if let Some(stored) = within(limit, Some(step::WRITE_CACHE), write).await? {
                    repoint_to_cache(&mut output.result.artifacts, &stored.artifacts);
                }
            }
        }

        Ok(Produced {
            output,
            store_job,
            locks: None,
        })
    }

    /// Attempt to resolve GitHub-hosted refs before cloning.
    ///
    /// This performs early validation for references that can be resolved
    /// without a local repository, avoiding expensive clones when possible.
    ///
    /// # Behavior by Input Type
    ///
    /// | Input          | Early check? | On failure                        |
    /// |----------------|--------------|-----------------------------------|
    /// | `pr:123`       | Yes          | Return error immediately          |
    /// | `123` (bare)   | Yes          | Return `Ok(None)` (fallback)      |
    /// | `release:TAG`  | Yes          | Immediate `ResolvedRef`           |
    /// | `release:latest-stable` | Yes | Resolve via GitHub API            |
    /// | `release:previous-stable` | Yes | Resolve via GitHub API          |
    /// | `release:latest` | Yes        | Resolve via GitHub API            |
    /// | `release:previous-latest` | Yes | Resolve via GitHub API          |
    /// | `5.6.8` / `v5.6.8` (version-like, `has_releases=true`) | Yes | Return `Ok(None)` (fallback) |
    /// | `branch:main`, `tag:v1.0.0`, `tag:latest-stable`, `commit:SHA`, bare names | Not here | Resolved clone-free by the remote-enabled [`RefResolver`] in [`Self::execute`] step 4 |
    ///
    /// Inputs this method returns `Ok(None)` for are still resolved
    /// **before any clone**: the caller runs them through a
    /// [`RefResolver`] configured with a [`RemoteGit`] (`git ls-remote` +
    /// GitHub commits API), so an unresolvable reference fails early.
    ///
    /// # Arguments
    ///
    /// * `git_ref` - The raw git reference string from user input
    /// * `owner` - Repository owner (e.g., "wp-media")
    /// * `repo` - Repository name (e.g., "backwpup-pro")
    /// * `has_releases` - Whether the project supports GitHub Releases
    /// * `reporter` - Progress reporter for build events
    ///
    /// # Returns
    ///
    /// - `Ok(Some(resolved))` — Ref was resolved (PR, release, or version-like release match)
    /// - `Ok(None)` — Not resolvable early; needs local repo
    /// - `Err(...)` — Explicit prefix and lookup failed (e.g., `pr:123` not found)
    async fn try_early_resolve_github_ref(
        &self,
        git_ref: &str,
        owner: &str,
        repo: &str,
        has_releases: bool,
        reporter: &dyn ProgressReporter,
    ) -> Result<Option<ResolvedRef>> {
        let trimmed = git_ref.trim();

        // Determine whether this is an explicit `pr:` prefix or bare digits.
        // Anything else (branch:, tag:, commit:, or non-digit text) is not
        // a candidate for early GitHub resolution.
        let (pr_number, is_explicit) = match trimmed.split_once(':') {
            Some((prefix, value)) if !value.is_empty() => {
                match prefix.to_lowercase().as_str() {
                    "pr" => {
                        let num = value.parse::<u64>().map_err(|_| {
                            Error::Git(format!(
                                "Invalid PR number: '{}'",
                                crate::git::shown_ref(value)
                            ))
                        })?;
                        (num, true)
                    }
                    "release" => {
                        // Special keywords: resolve the concrete release tag
                        // via the GitHub API, then return as a normal Release ref.
                        if is_release_keyword(value) {
                            return self
                                .resolve_release_keyword(trimmed, value, owner, repo, reporter)
                                .await;
                        }

                        // Regular release:TAG — return immediately for the
                        // caller to handle via download_release().
                        return Ok(Some(ResolvedRef {
                            input: trimmed.to_string(),
                            source: RefSource::Release(value.to_string()),
                            git_ref: value.to_string(),
                            commit_sha: None,
                            fork: None,
                        }));
                    }
                    _ => {
                        // Other explicit prefix (branch:, tag:, commit:) — skip
                        return Ok(None);
                    }
                }
            }
            _ => {
                // No prefix — check if bare digits (potential PR number)
                if trimmed.chars().all(|c| c.is_ascii_digit()) && !trimmed.is_empty() {
                    match trimmed.parse::<u64>() {
                        Ok(num) => (num, false),
                        Err(_) => return Ok(None),
                    }
                } else if has_releases && looks_like_version_tag(trimmed) {
                    // Input looks like a version tag (e.g., "v5.6.8", "5.6.8")
                    // and the project has releases enabled. Try the GitHub
                    // Release API BEFORE cloning to avoid the expensive
                    // clone → build pipeline when a pre-built release exists.
                    return self
                        .try_resolve_version_as_release(trimmed, owner, repo, reporter)
                        .await;
                } else {
                    return Ok(None);
                }
            }
        };

        // At this point we have a PR number to look up.
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Preflight,
            message: format!("Verifying PR #{pr_number} exists"),
        });

        let pr_result = self.github.get_pull_request(owner, repo, pr_number).await;

        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Preflight,
        });

        match pr_result {
            Ok(pr) => {
                let resolved = ResolvedRef::from_pull_request(&pr, trimmed);
                // Escaped: the label and title come from GitHub.
                tracing::info!(
                    "{} found: '{}'",
                    apvm_sites::printable(&resolved.detailed_description()),
                    apvm_sites::printable(&pr.title)
                );
                Ok(Some(resolved))
            }
            Err(e) => {
                if is_explicit {
                    // Explicit `pr:123` — the user specifically requested this PR,
                    // so a failure is a hard error. No clone should happen.
                    // A 404 is `RefNotFound` (the user's to fix).
                    Err(pr_fetch_error(pr_number, &e))
                } else {
                    // Bare digits (auto-detect) — PR not found is not fatal,
                    // the resolver will try branch/tag/commit after cloning.
                    tracing::debug!(
                        "Early PR #{pr_number} lookup failed ({}), will retry after clone",
                        e
                    );
                    Ok(None)
                }
            }
        }
    }

    /// Attempt to match a version-like input to a GitHub Release.
    ///
    /// Tries the exact input first, then a `v`-prefixed or `v`-stripped
    /// variant. This handles the common case where the user types `5.6.8`
    /// but the GitHub tag is `v5.6.8`, or vice versa.
    ///
    /// Returns `Ok(None)` if no release matches — the caller falls through
    /// to clone → resolve → build.
    ///
    /// # Arguments
    ///
    /// * `input` - The version-like string (e.g., `"5.6.8"`, `"v3.21.1"`)
    /// * `owner` - Repository owner
    /// * `repo` - Repository name
    /// * `reporter` - Progress reporter for build events
    ///
    /// # Sources
    ///
    /// - [`GitHubClient::get_release_by_tag`] returns `Ok(None)` on 404,
    ///   `Err` on network/auth errors.
    async fn try_resolve_version_as_release(
        &self,
        input: &str,
        owner: &str,
        repo: &str,
        reporter: &dyn ProgressReporter,
    ) -> Result<Option<ResolvedRef>> {
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Preflight,
            message: format!(
                "Checking for release matching '{}'",
                crate::git::shown_ref(input)
            ),
        });

        // 1. Try exact match (e.g., input="v5.6.8" → tag "v5.6.8")
        match self.github.get_release_by_tag(owner, repo, input).await {
            Ok(Some(_release)) => {
                tracing::info!("Found GitHub Release for tag '{input}'");
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                return Ok(Some(ResolvedRef {
                    input: input.to_string(),
                    source: RefSource::Release(input.to_string()),
                    git_ref: input.to_string(),
                    commit_sha: None,
                    fork: None,
                }));
            }
            Ok(None) => {
                tracing::debug!("No release for exact tag '{input}', trying variant");
            }
            Err(e) => {
                // API error (network, auth, rate-limit) — don't block the
                // build pipeline, fall through to clone.
                tracing::debug!("Release lookup for '{input}' failed: {e}, will try clone");
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                return Ok(None);
            }
        }

        // 2. Try variant: if input starts with 'v'/'V', strip it; otherwise add 'v'.
        //    This covers the common mismatch where users type "5.6.8" but the
        //    GitHub Release tag is "v5.6.8", or vice versa.
        let variant = if input.starts_with('v') || input.starts_with('V') {
            input[1..].to_string()
        } else {
            format!("v{input}")
        };

        match self.github.get_release_by_tag(owner, repo, &variant).await {
            Ok(Some(_release)) => {
                tracing::info!("Found GitHub Release for tag '{variant}' (input was '{input}')");
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                Ok(Some(ResolvedRef {
                    input: input.to_string(),
                    source: RefSource::Release(variant.clone()),
                    git_ref: variant,
                    commit_sha: None,
                    fork: None,
                }))
            }
            Ok(None) => {
                tracing::debug!("No release for '{input}' or '{variant}', will clone and build");
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                Ok(None)
            }
            Err(e) => {
                tracing::debug!("Release lookup for '{variant}' failed: {e}, will try clone");
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                Ok(None)
            }
        }
    }

    /// Resolve a `release:` keyword to a concrete release tag via the GitHub API.
    ///
    /// Recognized keywords:
    /// - `latest-stable` — latest non-prerelease, non-draft release (via
    ///   GitHub's "Get the latest release" endpoint).
    /// - `previous-stable` — the second non-prerelease, non-draft release.
    /// - `latest` — very latest non-draft release (may be a prerelease).
    /// - `previous-latest` — the second non-draft release.
    ///
    /// # Sources
    ///
    /// - GitHub "Get the latest release" (non-prerelease, non-draft):
    ///   <https://docs.github.com/en/rest/releases/releases#get-the-latest-release>
    /// - GitHub "List releases" (ordered by `created_at` desc):
    ///   <https://docs.github.com/en/rest/releases/releases#list-releases>
    async fn resolve_release_keyword(
        &self,
        user_input: &str,
        keyword: &str,
        owner: &str,
        repo: &str,
        reporter: &dyn ProgressReporter,
    ) -> Result<Option<ResolvedRef>> {
        let label = keyword.to_ascii_lowercase();

        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Preflight,
            message: format!("Resolving release:{label} from {owner}/{repo}"),
        });

        let release_opt = match label.as_str() {
            "latest-stable" => self.github.get_latest_stable_release(owner, repo).await?,
            "previous-stable" => self.github.get_previous_stable_release(owner, repo).await?,
            "latest" => self.github.get_latest_release_any(owner, repo).await?,
            "previous-latest" => self.github.get_previous_release_any(owner, repo).await?,
            _ => {
                reporter.report(&BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Preflight,
                });
                return Err(Error::Git(format!(
                    "Unknown release keyword '{}'. \
                     Valid keywords: latest-stable, previous-stable, latest, previous-latest",
                    crate::git::shown_ref(keyword)
                )));
            }
        };

        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Preflight,
        });

        let release = release_opt.ok_or_else(|| Error::ReleaseNotFound {
            tag: keyword.to_string(),
            repo: format!("{owner}/{repo}"),
        })?;

        tracing::info!(
            "Resolved 'release:{keyword}' to release tag '{}'",
            release.tag_name
        );

        Ok(Some(ResolvedRef {
            input: user_input.to_string(),
            source: RefSource::Release(release.tag_name.clone()),
            git_ref: release.tag_name,
            commit_sha: None,
            fork: None,
        }))
    }

    /// Download pre-built assets from a GitHub Release.
    ///
    /// This bypasses the entire clone → build pipeline: the release's
    /// zip assets are downloaded in parallel directly to `output_dir`.
    ///
    /// The version is always derived from the release tag (via [`version_from_tag`]),
    /// not from the CLI `--ver` argument. If `--ver` was provided, a warning is
    /// emitted because the release's artifacts are pre-built at a fixed version.
    ///
    /// # Arguments
    ///
    /// * `request` - The build request: its variants (none: all matching
    ///   assets), output directory (ignored by a warm), `no_cache` (skips
    ///   *reading* the cache only) and step limit; its version is ignored with
    ///   a warning
    /// * `project_info` - Project information from registry (name, builder)
    /// * `target` - The repository the release is fetched from
    /// * `tag` - Release tag name (e.g., `"v5.6.8"`) the request's reference
    ///   (e.g., `"5.6.8"`, `"release:v5.6.8"`) resolved to
    /// * `reporter` - Progress reporter for receiving build events
    /// * `warm_cache` - Warm-only: deliver nothing; cached assets are referenced
    ///   in place and freshly downloaded ones go to a temp dir just long enough
    ///   to be copied into the cache
    async fn download_release(
        &self,
        request: &BuildRequest,
        project_info: &Project,
        target: &BuildTarget,
        tag: &str,
        reporter: &dyn ProgressReporter,
        warm_cache: bool,
    ) -> Result<Produced> {
        let user_input = &request.git_ref;
        let variants = request.variant_refs();
        let output_dir = request.output_dir.as_path();
        let limit = request.limits.step;
        let owner = &target.owner;
        let repo = &target.repo;
        let builder = project_info.builder.as_ref();

        // Validate that the project supports releases
        if !target.has_releases {
            // What it advises instead has to be possible
            let on_system = request.container.is_none();
            let unsupported = on_system.then(|| builder.ensure_platform_supported().err());
            return Err(Error::ReleasesNotAvailable {
                project: project_info.name.clone(),
                tag: tag.to_string(),
                unsupported: unsupported.flatten().map(|error| error.to_string()),
            });
        }

        // Surface the resolved release before downloading, mirroring the
        // clone/build path's ReferenceResolved event so consumers can display
        // what is being fetched.
        reporter.report(&BuildEvent::ReferenceResolved {
            resolved: ResolvedRef {
                input: user_input.to_string(),
                source: RefSource::Release(tag.to_string()),
                git_ref: tag.to_string(),
                commit_sha: None,
                fork: None,
            },
        });

        // Fetch the release from GitHub
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Preflight,
            message: format!(
                "Fetching release '{}' from {owner}/{repo}",
                crate::git::shown_ref(tag)
            ),
        });

        let look_up = self.github.get_release_by_tag(owner, repo, tag);
        let release = within(limit, Some(step::RESOLVE), look_up)
            .await?
            .ok_or_else(|| Error::ReleaseNotFound {
                tag: tag.to_string(),
                repo: format!("{owner}/{repo}"),
            })?;

        reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Preflight,
        });

        // Emit info about pre-release / draft status
        if release.draft {
            reporter.report(&BuildEvent::Warning(format!(
                "Release '{tag}' is a DRAFT release"
            )));
        }
        if release.prerelease {
            reporter.report(&BuildEvent::Warning(format!(
                "Release '{tag}' is a PRE-RELEASE"
            )));
        }

        // Filter assets: only those matching the builder + requested variants
        let matched_assets: Vec<_> = release
            .assets
            .iter()
            .filter(|a| builder.matches_release_asset(&a.name))
            .filter(|a| {
                if variants.is_empty() {
                    return true;
                }
                match builder.variant_from_release_asset(&a.name) {
                    Some(v) => variants.contains(&v.as_str()),
                    None => true,
                }
            })
            .collect();

        if matched_assets.is_empty() {
            let available = release
                .assets
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(Error::NoMatchingReleaseAssets {
                tag: tag.to_string(),
                repo: format!("{owner}/{repo}"),
                available,
            });
        }

        // The requested asset filenames (order preserved for stable output).
        let requested_names: Vec<String> = matched_assets.iter().map(|a| a.name.clone()).collect();

        // Consult the release cache: copy any already-cached assets and learn
        // which still need downloading (full hit, partial, or full miss —
        // mirroring the build cache).
        let caching = self.caching_enabled(request);
        let reuse = if let (true, Some(store)) = (caching, self.store.clone()) {
            reporter.report(&BuildEvent::PhaseStarted {
                phase: BuildPhase::Cache,
                message: format!("Checking cache for release '{tag}'"),
            });
            let outcome = cache::reuse_release_assets(
                store,
                project_info.name.clone(),
                tag.to_string(),
                requested_names.clone(),
                output_dir.to_path_buf(),
                !warm_cache,
            )
            .await;
            reporter.report(&BuildEvent::PhaseCompleted {
                phase: BuildPhase::Cache,
            });
            outcome
        } else {
            ReleaseReuseOutcome {
                to_download: requested_names,
                ..ReleaseReuseOutcome::default()
            }
        };
        let ReleaseReuseOutcome {
            cached,
            in_cache,
            to_download: to_download_names,
        } = reuse;

        // Warming delivers nothing to the output directory: freshly downloaded
        // assets land in a throwaway temp dir just long enough for the cache to
        // copy them in (the temp dir lives until this function returns, after
        // the warm below). A normal download writes straight to the output dir,
        // creating it first (the no-cache path skips the reuse helper that would
        // otherwise create it). The temp dir is for its owner only, as the
        // assets may come from a private repository.
        let warm_tmp = if warm_cache {
            Some(private_temp_dir("apvm-warm-").map_err(Error::Io)?)
        } else {
            create_output_dir(output_dir).map_err(|e| Error::Build(e.to_string()))?;
            None
        };
        let download_dir: &Path = match &warm_tmp {
            Some(tmp) => tmp.path(),
            None => output_dir,
        };

        // Assets still needing a download.
        let to_download: Vec<&ReleaseAsset> = matched_assets
            .iter()
            .copied()
            .filter(|a| to_download_names.contains(&a.name))
            .collect();

        let mut artifacts: Vec<ProducedArtifact> = Vec::with_capacity(matched_assets.len());
        // The files for the cache write below; stays empty without a cache.
        let mut files = FilesToStore::default();

        // Cache-origin artifacts: copied into output_dir by the reuse helper
        // for a normal download, or referenced in place in the cache when
        // warming. The variant id is derived from the filename so provenance
        // matches the download path exactly.
        for asset in cached {
            let variant_id = builder.variant_from_release_asset(&asset.filename);
            artifacts.push(
                ProducedArtifact::new(variant_id, asset.path, asset.filename, asset.size)
                    .with_origin(ArtifactOrigin::Cache),
            );
        }

        // Download the remaining assets in parallel (if any).
        if !to_download.is_empty() {
            reporter.report(&BuildEvent::PhaseStarted {
                phase: BuildPhase::ReleaseDownload,
                message: format!(
                    "Downloading {} asset(s) from release '{tag}'",
                    to_download.len()
                ),
            });

            // JoinSet::spawn requires `Future + Send + 'static`, so we use the
            // standalone `download_asset_owned` (takes all data by ownership).
            // `receive_assets` owns the set: at the first error, the limit or a
            // dropped build, the remaining tasks are aborted.
            let token = self.github.token();
            let mut download_tasks: JoinSet<Result<(String, Vec<u8>)>> = JoinSet::new();
            for asset in &to_download {
                reporter.report(&BuildEvent::StepStarted {
                    step: BuildStep::new(
                        format!("Downloading {}", asset.name),
                        format!("GET {}", asset.download_url),
                    ),
                });
                #[cfg(test)]
                if let Some(download) = self.asset_download {
                    download_tasks.spawn(download(asset));
                    continue;
                }
                download_tasks.spawn(download_asset_owned(
                    token.clone(),
                    owner.to_string(),
                    repo.to_string(),
                    (*asset).clone(),
                ));
            }

            receive_assets(limit, download_tasks, |asset_name, bytes| {
                // Warming writes to the temp dir; a normal download to the
                // output dir (both are `download_dir`), where another build
                // may replace it: the cache write gets its own copy.
                let dest = download_dir.join(&asset_name);
                let saved = if self.store.is_some() {
                    files.save_download(&asset_name, &bytes, &dest, warm_cache)
                } else {
                    std::fs::write(&dest, &bytes)
                };
                saved.map_err(|e| {
                    Error::Build(naming("Failed to write asset", &dest, &e).to_string())
                })?;

                reporter.report(&BuildEvent::StepCompleted {
                    step: BuildStep::new(
                        format!("Downloaded {asset_name}"),
                        format!("{} bytes", bytes.len()),
                    ),
                });

                let variant_id = builder.variant_from_release_asset(&asset_name);
                artifacts.push(
                    ProducedArtifact::new(variant_id, dest, asset_name, bytes.len() as u64)
                        .with_origin(ArtifactOrigin::Downloaded),
                );
                Ok(())
            })
            .await?;

            reporter.report(&BuildEvent::PhaseCompleted {
                phase: BuildPhase::ReleaseDownload,
            });
        }

        // The version is always derived from the release tag, not the CLI --ver
        // arg. Release assets are pre-built at a fixed version in the tag name.
        let resolved_version = version_from_tag(tag);
        if let Some(provided) = request.version.as_deref() {
            reporter.report(&BuildEvent::Warning(format!(
                "Ignoring provided version '{provided}': \
                 release '{tag}' already defines version '{resolved_version}'"
            )));
        }

        let resolved_ref = ResolvedRef {
            input: user_input.to_string(),
            source: RefSource::Release(tag.to_string()),
            git_ref: tag.to_string(),
            commit_sha: None,
            fork: None,
        };

        let variants_built = variants_built(&artifacts);
        let result = BuildResult::new(
            artifacts,
            output_dir.to_path_buf(),
            resolved_version,
            variants_built,
        );

        let filenames: Vec<_> = result.artifacts.iter().map(|a| a.path.clone()).collect();
        reporter.report(&BuildEvent::BuildSucceeded {
            artifacts: filenames,
        });

        let mut output = BuildOutput {
            result,
            resolved_ref,
            commit: format!("release-{tag}"),
            commit_short: tag.to_string(),
            branch: format!("release/{tag}"),
            // Release assets are pre-built; no source is checked out or rewritten.
            version_override: None,
            local: None,
            // Never another repository's (`from_repo::refuse_release_ref`).
            from_repo: None,
            license: None,
            // Whatever was asked for: nothing was built here.
            container: None,
        };

        // Best-effort warm: cache the full delivered asset set under this tag.
        // Gated on store presence only (like the build path) so `--no-cache`
        // still refreshes the cache; only a disabled/unopened store skips it.
        //
        // A delivered download leaves the write to the caller. In warm mode it
        // is the whole point (freshly downloaded assets live in the temp dir
        // and are copied in here), and the returned release lets us re-point
        // the artifacts at their stable in-cache paths before the temp dir is
        // dropped.
        let mut store_job = None;
        if let Some(store) = self.store.clone() {
            let mut metadata = ReleaseMetadata::new(&project_info.name, tag);
            // The version is informational on release rows; an exotic tag can
            // derive a string the store would reject, which must not prevent
            // the assets themselves from being cached.
            metadata.version = storable_version(&output.result.version);
            metadata.prerelease = release.prerelease;
            metadata.draft = release.draft;
            // The files carry no `variant_id`: release assets are cached by
            // filename (the variant is encoded in the filename, e.g.
            // `backwpup-pro-en-5.6.8.zip`), and `store_release` ignores it. The
            // delivered `output` artifacts still carry the resolved variant for
            // provenance display.
            let files = files.reusing(in_cache);
            if !warm_cache {
                store_job = Some(StoreJob::release(store, metadata, files));
            } else {
                let write =
                    async { Ok(cache::store_release(store, metadata, files, reporter).await) };
                if let Some(stored) = within(limit, Some(step::WRITE_CACHE), write).await? {
                    repoint_to_cache(&mut output.result.artifacts, &stored.assets);
                }
            }
        }

        Ok(Produced {
            output,
            store_job,
            locks: None,
        })
    }

    /// Resolve the version based on the builder's
    /// [`VersionRequirement`](crate::build::plugins::VersionRequirement)
    /// ([`checked_out::resolve_version`]).
    ///
    /// # Errors
    ///
    /// As [`checked_out::resolve_version`].
    fn resolve_version(
        &self,
        project: &str,
        version: Option<&str>,
        builder: &dyn crate::build::plugins::Builder,
        working_dir: &std::path::Path,
    ) -> Result<String> {
        checked_out::resolve_version(project, version, builder, working_dir)
    }
}

// Unix: the hermetic builds run `sh` commands against `file://` remotes.
#[cfg(all(test, unix))]
mod owner_trust_tests;

#[cfg(all(test, unix))]
mod php_tests;

#[cfg(all(test, unix))]
mod from_repo_tests;

#[cfg(all(test, unix))]
mod cache_key_tests;

#[cfg(all(test, unix))]
mod delivery_tests;

#[cfg(all(test, unix))]
mod step_limit_tests;

#[cfg(all(test, unix))]
mod stop_tests;

#[cfg(all(test, unix))]
mod license_tests;

#[cfg(all(test, unix))]
mod license_install_tests;

#[cfg(all(test, unix))]
mod turn_tests;

#[cfg(all(test, unix))]
mod container_tests;

#[cfg(all(test, unix))]
mod container_trust_tests;

#[cfg(all(test, unix))]
mod container_library_tests;

#[cfg(test)]
mod platform_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::BuildContext;
    use crate::build::plugins::{BuildArtifact, Builder, VersionRequirement};
    use crate::build::progress::{BuildStep, NullReporter};
    // Moved out of the parent with the checkout code (`commands::checkout`).
    use crate::git::BuildWorkspace;
    #[cfg(unix)]
    use crate::git::Repository;
    use crate::projects::Project;
    use std::path::PathBuf;
    use tempfile::TempDir;

    // Registry-target adapters: the pipeline takes a `BuildTarget` next to
    // the `Project`; these keep the project-only call shape for the tests,
    // building the target exactly as `execute` does for a registry build.

    /// [`BuildTarget::git_token`] of `project`'s registry target.
    fn git_token<'t>(project: &Project, token: Option<&'t str>) -> Option<&'t str> {
        BuildTarget::registry(project).git_token(token)
    }

    /// [`checkout_resolved_on`] of a registry build (nothing pinned beyond
    /// commits and fork PRs).
    async fn checkout_resolved(
        workspace: &BuildWorkspace,
        resolved: &ResolvedRef,
        reporter: &dyn ProgressReporter,
    ) -> Result<()> {
        checkout_resolved_on(workspace, resolved, None, reporter).await
    }

    impl BuildCommand<'_> {
        /// [`BuildCommand::build_resolved_on`] for `project_info`'s registry
        /// target, with its cache write.
        async fn build_resolved(
            &self,
            request: &BuildRequest,
            project_info: &Project,
            resolved: ResolvedRef,
            reporter: &dyn ProgressReporter,
            warm_cache: bool,
        ) -> Result<BuildOutput> {
            let target = BuildTarget::registry(project_info);
            let produced = self
                .build_resolved_on(
                    request,
                    project_info,
                    &target,
                    resolved,
                    reporter,
                    warm_cache,
                )
                .await?;
            Ok(produced.finish(reporter).await)
        }

        /// The pre-clone fast path: [`BuildCommand::cache_key`], then
        /// [`BuildCommand::serve_from_cache`]. It repeats the lines of
        /// `build_resolved_on` that join the two, without the turn that
        /// follows a miss, and so tests neither: the whole builds of
        /// `cache_key_tests` and `turn_tests` do.
        pub(super) async fn try_cache_fast_path_on(
            &self,
            request: &BuildRequest,
            project_info: &Project,
            target: &BuildTarget,
            resolved: &ResolvedRef,
            reporter: &dyn ProgressReporter,
            warm_cache: bool,
        ) -> Option<BuildOutput> {
            let key = self
                .cache_key(request, project_info, target, resolved, reporter)
                .await?;
            self.serve_from_cache(&key, request, resolved, reporter, warm_cache)
                .await
        }

        /// [`BuildCommand::try_cache_fast_path_on`] for `project_info`'s
        /// registry target.
        async fn try_cache_fast_path(
            &self,
            request: &BuildRequest,
            project_info: &Project,
            resolved: &ResolvedRef,
            reporter: &dyn ProgressReporter,
            warm_cache: bool,
        ) -> Option<BuildOutput> {
            let target = BuildTarget::registry(project_info);
            self.try_cache_fast_path_on(
                request,
                project_info,
                &target,
                resolved,
                reporter,
                warm_cache,
            )
            .await
        }

        /// [`BuildCommand::detect_version_pre_clone_on`] for
        /// `project_info`'s registry target.
        async fn detect_version_pre_clone(
            &self,
            project_info: &Project,
            commit: &str,
            reporter: &dyn ProgressReporter,
        ) -> Option<String> {
            let target = BuildTarget::registry(project_info);
            self.detect_version_pre_clone_on(project_info, &target, commit, None, reporter)
                .await
        }
    }

    /// Minimal builder for testing purposes.
    struct TestBuilder;

    impl Builder for TestBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Required
        }

        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }

        fn build_commands(
            &self,
            _context: &BuildContext,
            _version: &str,
            _variants: &[&str],
        ) -> Vec<BuildStep> {
            vec![]
        }

        fn artifacts(
            &self,
            _context: &BuildContext,
            _version: &str,
            _variants: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    /// Single-output builder that, unlike [`TestBuilder`], advertises a default
    /// version — used to exercise the "no `--ver` but a builder default exists"
    /// (case B) path.
    struct DefaultVersionBuilder;

    impl Builder for DefaultVersionBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Required
        }
        fn default_version(&self) -> Option<&'static str> {
            Some("9.99.99")
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    /// Optional-version builder with no default (like WP Rocket / Imagify):
    /// with no `--ver`, the version comes from source and is unknown before
    /// checkout, so [`cache::predicted_version`] returns `None` and the
    /// pre-clone fast path is skipped.
    struct OptionalNoDefaultBuilder;

    impl Builder for OptionalNoDefaultBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Optional
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    // =========================================================================
    // Fast-path integration: `try_cache_fast_path` end-to-end against a real
    // (temp) store, no git/GitHub. Exercises variant-key derivation, lookup,
    // copy, BuildOutput assembly, and the exact-version gating.
    // =========================================================================

    const TEST_SHA: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

    /// Seed a single-output build for `project` at `(version, TEST_SHA)` into a
    /// fresh temp store. The source file is copied into the store, so the
    /// returned store owns its own copy.
    fn seed_single_output(
        project: &str,
        version: &str,
    ) -> (TempDir, std::sync::Arc<apvm_storage::ArtifactStore>) {
        let cache = TempDir::new().unwrap();
        let store = apvm_storage::ArtifactStore::open(cache.path()).unwrap();
        let src = TempDir::new().unwrap();
        let file = src.path().join("plugin.zip");
        std::fs::write(&file, b"cached-plugin-bytes").unwrap();
        store
            .store(
                &BuildMetadata::new(
                    project,
                    version,
                    apvm_storage::BuildSource::Commit(TEST_SHA.to_string()),
                    TEST_SHA,
                    None,
                ),
                &[SourceArtifact {
                    variant_id: None,
                    path: file,
                    target_name: "plugin.zip".to_string(),
                }],
            )
            .unwrap();
        (cache, std::sync::Arc::new(store))
    }

    fn single_output_project(name: &str, builder: Box<dyn Builder>) -> Project {
        Project {
            name: name.to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            owner: "test".to_string(),
            repo: "repo".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: false,
            builder,
        }
    }

    fn resolved_commit() -> ResolvedRef {
        ResolvedRef {
            input: format!("commit:{TEST_SHA}"),
            source: RefSource::Commit(TEST_SHA.to_string()),
            git_ref: TEST_SHA.to_string(),
            commit_sha: Some(TEST_SHA.to_string()),
            fork: None,
        }
    }

    /// A fork PR resolved at `TEST_SHA` (the seeded cache's commit).
    fn resolved_fork_pr() -> ResolvedRef {
        ResolvedRef {
            input: "pr:9172".to_string(),
            source: RefSource::PullRequest(9172),
            git_ref: "jay23606:feature".to_string(),
            commit_sha: Some(TEST_SHA.to_string()),
            fork: Some(crate::git::ForkInfo {
                head_repo: Some("jay23606/repo".to_string()),
                head_label: Some("jay23606:feature".to_string()),
                trusted_owner: false,
            }),
        }
    }

    /// `build_resolved` of [`resolved_fork_pr`] with `approval`, over a
    /// store holding the full build of its commit (`cached`) or no store,
    /// plus the events reported, as `(result, events)`.
    async fn build_fork(
        approval: ForkApproval,
        cached: bool,
        warm: bool,
    ) -> (Result<BuildOutput>, Vec<BuildEvent>) {
        let (cache, store) = seed_single_output("test", "1.0.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, cached.then_some(store));
        let out = TempDir::new().unwrap();
        let output_dir = if warm {
            PathBuf::new()
        } else {
            out.path().to_path_buf()
        };
        let request = BuildRequest::new("test", "pr:9172", output_dir)
            .version(Some("1.0.0".to_string()))
            .fork_approval(approval);
        let events = std::sync::Mutex::new(Vec::new());
        let reporter =
            crate::ClosureReporter::new(|event| events.lock().unwrap().push(event.clone()));
        let project_info = registry.get("test").unwrap();
        let result = cmd
            .build_resolved(&request, project_info, resolved_fork_pr(), &reporter, warm)
            .await;
        (result, events.into_inner().unwrap())
    }

    #[tokio::test]
    async fn the_fork_gate_runs_before_the_cache_fast_path() {
        let (result, events) = build_fork(ForkApproval::Deny, true, false).await;
        assert!(
            matches!(&result, Err(Error::ForkNotApproved { pr: 9172, commit: Some(c), .. }) if c == TEST_SHA),
            "a full cache hit must not stand in for an approval: {result:?}"
        );
        // The reference is reported first (front ends show which PR it
        // is), and nothing after it: no cache check, no clone.
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(matches!(events[0], BuildEvent::ReferenceResolved { .. }));
    }

    #[tokio::test]
    async fn a_stale_fork_approval_is_refused_before_the_cache() {
        let other = "b".repeat(40);
        let (result, events) = build_fork(ForkApproval::Commit(other.clone()), true, false).await;
        assert!(
            matches!(&result, Err(Error::ForkApprovalStale { approved, current: Some(c), .. })
                if *approved == other && c == TEST_SHA),
            "{result:?}"
        );
        assert_eq!(events.len(), 1, "{events:?}");
    }

    #[tokio::test]
    async fn an_approved_fork_is_served_from_a_full_cache_hit() {
        let approvals = [
            ForkApproval::Commit(TEST_SHA.to_string()),
            ForkApproval::Any,
        ];
        for approval in approvals {
            let (result, _) = build_fork(approval.clone(), true, false).await;
            let output = result.unwrap_or_else(|e| panic!("{approval:?}: {e}"));
            assert!(output.from_cache(), "{approval:?}");
        }
    }

    #[tokio::test]
    async fn every_fork_warm_is_refused_before_the_trust_gate() {
        // Untrusted fork builds are never stored, so a warm gains nothing (a
        // cached commit came from a trusted build): refused whatever the approval
        // and the cache, before asking for an approval or cloning.
        let approvals = [
            ForkApproval::Deny,
            ForkApproval::Commit(TEST_SHA.to_string()),
            ForkApproval::Any,
        ];
        for (approval, cached) in approvals
            .into_iter()
            .flat_map(|a| [(a.clone(), false), (a, true)])
        {
            let (result, events) = build_fork(approval.clone(), cached, true).await;
            match result {
                Err(Error::Cache(message)) => {
                    assert!(
                        message.contains("PR #9172 comes from a fork (jay23606:feature)"),
                        "{message}"
                    );
                    assert!(message.contains("nothing to warm"), "{message}");
                }
                other => {
                    panic!("{approval:?} cached={cached}: expected the warm refusal, got {other:?}")
                }
            }
            // Only the reference was reported: no cache check, no clone.
            assert_eq!(events.len(), 1, "{approval:?} cached={cached}: {events:?}");
            assert!(matches!(events[0], BuildEvent::ReferenceResolved { .. }));
        }
    }

    #[tokio::test]
    async fn fast_path_full_hit_delivers_from_cache() {
        let (cache, store) = seed_single_output("test", "1.0.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));

        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", format!("commit:{TEST_SHA}"), out.path())
            .version(Some("1.0.0".to_string()));
        let resolved = resolved_commit();
        let project_info = registry.get("test").unwrap();

        let output = cmd
            .try_cache_fast_path(&request, project_info, &resolved, &NullReporter, false)
            .await
            .expect("expected a full cache hit");

        assert!(output.from_cache(), "all artifacts should be cache-origin");
        assert_eq!(output.result.artifacts.len(), 1);
        assert_eq!(output.result.artifacts[0].origin, ArtifactOrigin::Cache);
        assert_eq!(output.result.version, "1.0.0");
        assert!(out.path().join("plugin.zip").is_file());
    }

    /// The early `pr:N` lookup: a PR GitHub does not have (404) is
    /// `RefNotFound`, any other failure `Git`, both worded as before; a
    /// bare number that fails is left to the resolver (`Ok(None)`).
    #[tokio::test]
    async fn early_pr_lookup_types_a_missing_pr() {
        let registry = ProjectRegistry::new();
        let config = Config::new(TempDir::new().unwrap().path().to_path_buf());
        for (status, missing) in [(404, true), (500, false)] {
            let github = crate::github::fake::client_answering(status);
            let cmd = BuildCommand::new(&github, &registry, &config, None);
            let err = cmd
                .try_early_resolve_github_ref("pr:7", "o", "r", false, &NullReporter)
                .await
                .unwrap_err();
            assert_eq!(matches!(err, Error::RefNotFound(_)), missing, "{err:?}");
            assert!(matches!(err, Error::RefNotFound(_) | Error::Git(_)));
            assert!(
                err.to_string()
                    .starts_with("Git error: Failed to fetch PR #7: GitHub API error: "),
                "{err}"
            );
            let bare = cmd
                .try_early_resolve_github_ref("7", "o", "r", false, &NullReporter)
                .await
                .unwrap();
            assert!(bare.is_none());
        }
    }

    /// The warnings `warn_if_uncached` emits for a command over `store`
    /// with `status`, in a build (`warm == false`) or a warm.
    async fn uncached_warnings(
        store: Option<Arc<ArtifactStore>>,
        status: Option<CacheStatus>,
        warm: bool,
    ) -> Vec<String> {
        let cache = TempDir::new().unwrap();
        let registry = ProjectRegistry::new();
        let config = Config::new(cache.path().join("cache"));
        let github = GitHubClient::anonymous().unwrap();
        let mut cmd = BuildCommand::new(&github, &registry, &config, store);
        if let Some(status) = status {
            cmd = cmd.with_cache_status(status);
        }
        let warnings = std::sync::Mutex::new(Vec::new());
        let reporter = crate::ClosureReporter::new(|event| {
            if let BuildEvent::Warning(message) = event {
                warnings.lock().unwrap().push(message.clone());
            }
        });
        cmd.warn_if_uncached(&reporter, warm);
        warnings.into_inner().unwrap()
    }

    #[tokio::test]
    async fn an_unusable_cache_warns_once_with_its_reason_in_builds_and_warms() {
        let corrupted = || CacheStatus::Corrupted {
            details: "file is not a database".to_string(),
        };
        for warm in [false, true] {
            let warnings = uncached_warnings(None, Some(corrupted()), warm).await;
            assert_eq!(warnings.len(), 1, "warm={warm}: {warnings:?}");
            assert!(warnings[0].contains("needs repair: file is not a database"));
            assert!(warnings[0].contains("`apvm cache repair`"));

            let unavailable = CacheStatus::Unavailable {
                details: "denied".to_string(),
            };
            let warnings = uncached_warnings(None, Some(unavailable), warm).await;
            assert_eq!(warnings.len(), 1, "warm={warm}: {warnings:?}");
            assert!(warnings[0].contains("is unavailable: denied"));
        }
    }

    #[tokio::test]
    async fn a_disabled_or_unknown_cache_keeps_the_generic_warm_warning_only() {
        let generic = "cache warming was requested, but the artifact cache is disabled or \
                       unavailable; nothing will be cached";
        for status in [Some(CacheStatus::Disabled), None] {
            assert_eq!(
                uncached_warnings(None, status.clone(), true).await,
                [generic],
                "{status:?}"
            );
            assert!(
                uncached_warnings(None, status.clone(), false)
                    .await
                    .is_empty(),
                "a build with caching off is not news: {status:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_active_cache_does_not_warn() {
        let (_cache, store) = seed_single_output("test", "1.0.0");
        for warm in [false, true] {
            let warnings =
                uncached_warnings(Some(Arc::clone(&store)), Some(CacheStatus::Active), warm).await;
            assert!(warnings.is_empty(), "warm={warm}: {warnings:?}");
        }
    }

    /// Guard wiring, not just the predicate: `resolve_version` must refuse a
    /// caller-supplied version before it can reach a build command. `TestBuilder`
    /// is [`VersionRequirement::Required`], the path that has no
    /// `apply_version_override` to validate it (as BackWPup does not).
    // `#[tokio::test]` because `GitHubClient::anonymous()` spawns a tower buffer
    // worker, which needs a runtime; `resolve_version` itself is synchronous.
    #[tokio::test]
    async fn resolve_version_rejects_shell_unsafe_caller_version() {
        let cache = TempDir::new().unwrap();
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, None);
        let work = TempDir::new().unwrap();

        let err = cmd
            .resolve_version(
                "test",
                Some(r#"1.0"; touch /tmp/pwned; #"#),
                &TestBuilder,
                work.path(),
            )
            .expect_err("a shell-unsafe version must not resolve")
            .to_string();

        assert!(
            err.contains("unsupported characters"),
            "unexpected error: {err}"
        );
        // Escaped, and the raw quote-closing sequence is not echoed verbatim.
        assert!(!err.contains(r#"1.0"; touch"#), "value not escaped: {err}");
    }

    #[tokio::test]
    async fn resolve_version_accepts_safe_caller_version() {
        let cache = TempDir::new().unwrap();
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, None);
        let work = TempDir::new().unwrap();

        let resolved = cmd
            .resolve_version("test", Some("5.1.0"), &TestBuilder, work.path())
            .expect("a normal version must resolve");
        assert_eq!(resolved, "5.1.0");
    }

    #[tokio::test]
    async fn fast_path_skipped_when_no_cache_flag_set() {
        let (cache, store) = seed_single_output("test", "1.0.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));

        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", format!("commit:{TEST_SHA}"), out.path())
            .version(Some("1.0.0".to_string()))
            .no_cache(true);
        let resolved = resolved_commit();
        let project_info = registry.get("test").unwrap();

        let output = cmd
            .try_cache_fast_path(&request, project_info, &resolved, &NullReporter, false)
            .await;
        assert!(output.is_none(), "--no-cache must bypass the fast path");
    }

    #[tokio::test]
    async fn fast_path_no_pin_with_builder_default_misses_a_different_version() {
        // No `--ver`, but the builder has a default (9.99.99). The cache holds
        // 5.6.0, so the predicted-and-required version (9.99.99) does not match:
        // the fast path misses and the caller rebuilds at the default version.
        let (cache, store) = seed_single_output("test", "5.6.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project(
            "test",
            Box::new(DefaultVersionBuilder),
        ));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));

        let out = TempDir::new().unwrap();
        // No `.version(...)` → the builder default (9.99.99) is what would build.
        let request = BuildRequest::new("test", format!("commit:{TEST_SHA}"), out.path());
        let resolved = resolved_commit();
        let project_info = registry.get("test").unwrap();

        let output = cmd
            .try_cache_fast_path(&request, project_info, &resolved, &NullReporter, false)
            .await;

        assert!(
            output.is_none(),
            "cached 5.6.0 must not satisfy a default-9.99.99 build"
        );
        assert!(
            std::fs::read_dir(out.path()).unwrap().next().is_none(),
            "a version mismatch must not deliver anything"
        );
    }

    #[tokio::test]
    async fn fast_path_no_predictable_version_skips_the_fast_path() {
        // An optional-version builder with no default and no `--ver`: the
        // version cannot be known before checkout, so the fast path is skipped
        // entirely (the caller clones and lets post-checkout reuse decide),
        // even though the commit IS cached.
        let (cache, store) = seed_single_output("test", "1.0.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project(
            "test",
            Box::new(OptionalNoDefaultBuilder),
        ));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));

        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", format!("commit:{TEST_SHA}"), out.path());
        let resolved = resolved_commit();
        let project_info = registry.get("test").unwrap();

        let output = cmd
            .try_cache_fast_path(&request, project_info, &resolved, &NullReporter, false)
            .await;
        assert!(
            output.is_none(),
            "an unpredictable version must skip the pre-clone fast path"
        );
    }

    #[tokio::test]
    async fn fast_path_pinned_wrong_version_misses() {
        // User pinned 2.0.0, cache holds 1.0.0 → miss (a different cached
        // version is never served), so the caller rebuilds at 2.0.0.
        let (cache, store) = seed_single_output("test", "1.0.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));

        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", format!("commit:{TEST_SHA}"), out.path())
            .version(Some("2.0.0".to_string()));
        let resolved = resolved_commit();
        let project_info = registry.get("test").unwrap();

        let output = cmd
            .try_cache_fast_path(&request, project_info, &resolved, &NullReporter, false)
            .await;
        assert!(
            output.is_none(),
            "pinned 2.0.0 but cache holds 1.0.0 ⇒ miss"
        );
        assert!(
            std::fs::read_dir(out.path()).unwrap().next().is_none(),
            "a version mismatch must not deliver anything"
        );
    }

    #[tokio::test]
    async fn fast_path_warm_hit_references_cache_without_output() {
        // A warm-mode full hit: the commit is already cached, so the artifacts
        // reference the cache and NOTHING is written to the output directory.
        let (cache, store) = seed_single_output("test", "1.0.0");
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));

        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", format!("commit:{TEST_SHA}"), out.path())
            .version(Some("1.0.0".to_string()));
        let resolved = resolved_commit();
        let project_info = registry.get("test").unwrap();

        let output = cmd
            .try_cache_fast_path(&request, project_info, &resolved, &NullReporter, true)
            .await
            .expect("expected a full cache hit");

        assert!(output.from_cache());
        assert_eq!(output.result.artifacts.len(), 1);
        assert_eq!(output.result.artifacts[0].origin, ArtifactOrigin::Cache);
        // The artifact references the in-cache file, not the output directory.
        assert!(
            output.result.artifacts[0].path.starts_with(cache.path()),
            "warm artifact must reference the in-cache file"
        );
        assert!(output.result.artifacts[0].path.is_file());
        // Nothing was written to the output directory.
        assert!(
            std::fs::read_dir(out.path()).unwrap().next().is_none(),
            "warm fast-path must not write to the output directory"
        );
    }

    // =========================================================================
    // Pre-clone version detection: parse fetched source files with the real
    // builder's `detect_version`, and the empty-files short-circuit (no network).
    // =========================================================================

    #[test]
    fn detect_version_from_files_reads_the_plugin_header() {
        // The real WP Rocket builder reads `wp-rocket.php`; feeding it that file
        // (as it would be fetched at a commit) yields the header version — the
        // same result a full checkout would produce.
        let php = "<?php\n/**\n * Plugin Name: WP Rocket\n * Version: 3.17.4\n */\n";
        let files = vec![("wp-rocket.php", php.as_bytes().to_vec())];
        let version = detect_version_from_files(&crate::build::plugins::WpRocketBuilder, &files);
        assert_eq!(version.as_deref(), Some("3.17.4"));
    }

    #[test]
    fn detect_version_from_files_none_when_header_missing() {
        // A file present but with no version header → no detection (the caller
        // then clones), never a panic or a bogus version.
        let files = vec![("wp-rocket.php", b"<?php // no header\n".to_vec())];
        let version = detect_version_from_files(&crate::build::plugins::WpRocketBuilder, &files);
        assert_eq!(version, None);
    }

    #[test]
    fn detect_version_from_files_none_when_wrong_file_supplied() {
        // Supplying an unrelated file (not the one `detect_version` reads) must
        // not yield a version — the builder looks for `wp-rocket.php`.
        let files = vec![("README.md", b"# unrelated\nVersion: 9.9.9\n".to_vec())];
        let version = detect_version_from_files(&crate::build::plugins::WpRocketBuilder, &files);
        assert_eq!(version, None);
    }

    #[tokio::test]
    async fn detect_version_pre_clone_short_circuits_without_version_files() {
        // A builder that declares no version source files never touches the
        // network — detection returns None immediately and the caller clones.
        let mut registry = ProjectRegistry::new();
        registry.register(single_output_project("test", Box::new(TestBuilder)));
        let config = Config::new(PathBuf::from("/tmp/cache"));
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, None);
        let project_info = registry.get("test").unwrap();

        let detected = cmd
            .detect_version_pre_clone(project_info, TEST_SHA, &NullReporter)
            .await;
        assert!(
            detected.is_none(),
            "no version_source_files ⇒ no detection, no network call"
        );
    }

    #[test]
    fn warm_request_into_build_request_sets_fixed_defaults() {
        let request = WarmRequest::new("backwpup", "pr:123")
            .version(Some("5.1.0".to_string()))
            .variants(vec!["free".to_string()])
            .into_build_request();

        // Carried-over fields.
        assert_eq!(request.project, "backwpup");
        assert_eq!(request.git_ref, "pr:123");
        assert_eq!(request.version.as_deref(), Some("5.1.0"));
        assert_eq!(request.variants, vec!["free".to_string()]);

        // The two fields `WarmRequest` omits get their only sensible warm
        // values — this is what makes warming impossible to misconfigure.
        assert_eq!(request.output_dir, PathBuf::new(), "no output directory");
        assert!(
            !request.no_cache,
            "warming must consult + populate the cache"
        );
        assert_eq!(request.fork_approval, ForkApproval::Deny, "deny by default");
    }

    #[test]
    fn requests_have_the_default_limits_and_carry_the_given_ones() {
        let limits = BuildLimits {
            build: Some(std::time::Duration::from_secs(60)),
            step: Some(std::time::Duration::from_secs(30)),
        };
        let build = BuildRequest::new("p", "develop", "/o");
        assert_eq!(build.limits, BuildLimits::default());
        assert_eq!(build.limits(limits).limits, limits);
        let warm = WarmRequest::new("p", "develop");
        assert_eq!(warm.limits, BuildLimits::default());
        let lowered = warm.clone().into_build_request();
        assert_eq!(lowered.limits, BuildLimits::default());
        let lowered = warm.limits(limits).into_build_request();
        assert_eq!(lowered.limits, limits, "a warm carries them over");
    }

    #[test]
    fn requests_have_an_advisor_only_when_given_one() {
        let build = BuildRequest::new("p", "main", "/out");
        assert_eq!(build.advisor, None);
        let advisor = Advisor::knowing(apvm_container::Presence::Absent { wanted: None });
        let given = build.advise(Some(advisor.clone()));
        assert_eq!(given.advisor, Some(advisor.clone()));
        for given in [None, Some(advisor)] {
            let warm = WarmRequest::new("p", "main");
            assert_eq!(warm.advisor, None);
            let lowered = warm.advise(given.clone()).into_build_request();
            assert_eq!(lowered.advisor, given, "a warm carries it over");
        }
    }

    #[test]
    fn requests_build_on_the_system_unless_told_and_a_warm_carries_it_over() {
        let podman = ContainerRequest::new().engine(Some(apvm_container::Kind::Podman));
        let build = BuildRequest::new("p", "main", "/out");
        assert_eq!(build.container, None);
        let build = build.container(Some(podman.clone()));
        assert_eq!(build.container.as_ref(), Some(&podman));
        assert_eq!(build.container(None).container, None);
        for asked in [None, Some(podman)] {
            let warm = WarmRequest::new("p", "main");
            assert_eq!(warm.container, None);
            let lowered = warm.container(asked.clone()).into_build_request();
            assert_eq!(lowered.container, asked);
        }
    }

    #[test]
    fn requests_deny_forks_by_default_and_carry_an_approval() {
        assert_eq!(
            BuildRequest::new("p", "pr:1", "/o").fork_approval,
            ForkApproval::Deny
        );
        let approved = ForkApproval::Commit(TEST_SHA.to_string());
        let build = BuildRequest::new("p", "pr:1", "/o").fork_approval(approved.clone());
        assert_eq!(build.fork_approval, approved);
        let warm = WarmRequest::new("p", "pr:1")
            .fork_approval(ForkApproval::Any)
            .into_build_request();
        assert_eq!(
            warm.fork_approval,
            ForkApproval::Any,
            "warm carries it over"
        );
    }

    #[test]
    fn git_operations_get_the_token_for_private_projects_only() {
        let mut project = single_output_project("p", Box::new(TestBuilder));
        assert_eq!(git_token(&project, Some("ghp_x")), None, "public");
        project.is_private = true;
        assert_eq!(git_token(&project, Some("ghp_x")), Some("ghp_x"));
        assert_eq!(git_token(&project, None), None);
    }

    #[tokio::test]
    async fn test_private_repo_fails_without_token() {
        // Setup: Create registry with a PRIVATE project
        let mut registry = ProjectRegistry::new();
        registry.register(Project {
            name: "test-private".to_string(),
            repo_url: "https://github.com/test/private-repo.git".to_string(),
            owner: "test".to_string(),
            repo: "private-repo".to_string(),
            default_branch: "main".to_string(),
            is_private: true,
            has_releases: false,
            builder: Box::new(TestBuilder),
        });

        // Config WITHOUT token
        let config = Config::new(PathBuf::from("/tmp/cache"));

        // GitHub client (anonymous - no token)
        let github = GitHubClient::anonymous().unwrap();

        // Create the command
        let cmd = BuildCommand::new(&github, &registry, &config, None);

        // Execute should fail IMMEDIATELY with PrivateRepoNoToken error
        let output_dir = TempDir::new().unwrap();
        let result = cmd
            .execute(
                BuildRequest::new("test-private", "main", output_dir.path())
                    .version(Some("1.0.0".to_string())),
                &NullReporter,
                false,
            )
            .await;

        // Verify it's the correct error type
        assert!(result.is_err());
        let err = result.unwrap_err();
        let err_string = err.to_string();

        assert!(
            err_string.contains("private and requires a GitHub token"),
            "Expected PrivateRepoNoToken error, got: {}",
            err_string
        );
        assert!(
            err_string.contains("test/private-repo"),
            "Expected repo name in error, got: {}",
            err_string
        );
    }

    #[tokio::test]
    async fn test_public_repo_does_not_require_token() {
        // Setup: Create registry with a PUBLIC project
        let mut registry = ProjectRegistry::new();
        registry.register(Project {
            name: "test-public".to_string(),
            // Nowhere, and local: the lookup of the reference must not reach
            // the network.
            repo_url: "file:///nonexistent/apvm-public-repo".to_string(),
            owner: "test".to_string(),
            repo: "public-repo".to_string(),
            default_branch: "main".to_string(),
            is_private: false, // PUBLIC repo
            has_releases: false,
            builder: Box::new(TestBuilder),
        });

        // Config WITHOUT token
        let config = Config::new(PathBuf::from("/tmp/cache"));

        // GitHub client (anonymous - no token)
        let github = GitHubClient::anonymous().unwrap();

        // Create the command
        let cmd = BuildCommand::new(&github, &registry, &config, None);

        // Execute should NOT fail with PrivateRepoNoToken error
        // (it will fail later because the repo doesn't exist, but that's fine)
        let output_dir = TempDir::new().unwrap();
        let result = cmd
            .execute(
                BuildRequest::new("test-public", "main", output_dir.path())
                    .version(Some("1.0.0".to_string())),
                &NullReporter,
                false,
            )
            .await;

        // The error should NOT be PrivateRepoNoToken
        if let Err(e) = result {
            let err_string = e.to_string();
            assert!(
                !err_string.contains("private and requires a GitHub token"),
                "Public repo should not trigger PrivateRepoNoToken error, got: {}",
                err_string
            );
        }
        // If it somehow succeeds (shouldn't with fake repo), that's also fine
    }

    // =========================================================================
    // version_from_tag tests
    // =========================================================================

    #[test]
    fn test_version_from_tag_strips_lowercase_v() {
        assert_eq!(version_from_tag("v5.6.8"), "5.6.8");
        assert_eq!(version_from_tag("v3.21.1"), "3.21.1");
        assert_eq!(version_from_tag("v0.1.0"), "0.1.0");
    }

    #[test]
    fn test_version_from_tag_strips_uppercase_v() {
        assert_eq!(version_from_tag("V5.6.8"), "5.6.8");
        assert_eq!(version_from_tag("V3.21.1"), "3.21.1");
    }

    #[test]
    fn test_version_from_tag_strips_release_dash() {
        assert_eq!(version_from_tag("release-1.0.0"), "1.0.0");
        assert_eq!(version_from_tag("release-2.3.4"), "2.3.4");
    }

    #[test]
    fn test_version_from_tag_strips_release_slash() {
        assert_eq!(version_from_tag("release/1.0.0"), "1.0.0");
        assert_eq!(version_from_tag("release/2.3.4"), "2.3.4");
    }

    #[test]
    fn test_version_from_tag_leaves_bare_version() {
        assert_eq!(version_from_tag("5.6.8"), "5.6.8");
        assert_eq!(version_from_tag("1.0"), "1.0");
        assert_eq!(version_from_tag("3.22.3.1"), "3.22.3.1");
    }

    #[test]
    fn test_version_from_tag_non_version_strings() {
        // These don't have a known prefix, so they are returned as-is
        assert_eq!(version_from_tag("develop"), "develop");
        assert_eq!(version_from_tag("main"), "main");
        assert_eq!(version_from_tag("feature/v2"), "feature/v2");
    }

    // =========================================================================
    // storable_version tests
    // =========================================================================

    #[test]
    fn test_storable_version_accepts_store_safe_strings() {
        assert_eq!(storable_version("5.6.8"), Some("5.6.8".to_string()));
        assert_eq!(
            storable_version("5.6.8-beta.1+build_2"),
            Some("5.6.8-beta.1+build_2".to_string())
        );
        assert_eq!(storable_version("nightly"), Some("nightly".to_string()));
    }

    #[test]
    fn test_storable_version_drops_store_unsafe_strings() {
        assert_eq!(storable_version(""), None);
        assert_eq!(storable_version("5.6.8 (beta)"), None); // spaces/parens
        assert_eq!(storable_version("feature/v2"), None); // slash
        assert_eq!(storable_version(&"9".repeat(65)), None); // too long
    }

    // =========================================================================
    // is_safe_version tests
    // =========================================================================

    #[test]
    fn test_is_safe_version_accepts_real_world_versions() {
        for v in [
            "5.1.0",
            "3.23.1",
            "9.99.99",
            "v5.1.0", // established input; stricter semver checks reject it
            "4.0.0-beta1",
            "1.0.0-beta.1+build", // full semver with build metadata
            "nightly",
            &"9".repeat(64), // exactly at the limit
        ] {
            assert!(is_safe_version(v), "'{v}' should be accepted");
        }
    }

    /// Build steps run through `sh -c` / `cmd /C` and builders splice the
    /// resolved version into those command strings (e.g. BackWPup's
    /// `gulp free --packageVersion="{version}"`). A version able to close that
    /// quote could append arbitrary commands, so every shell-active character
    /// must be refused.
    #[test]
    fn test_is_safe_version_rejects_shell_metacharacters() {
        for v in [
            r#"1.0"; touch /tmp/pwned; #"#, // closes the quote, chains a command
            "1.0; rm -rf /",
            "1.0 && whoami",
            "1.0 | tee /tmp/x",
            "1.0$(whoami)",
            "1.0`whoami`",
            "1.0${HOME}",
            "1.0\nwhoami", // newline as a command separator
            "1.0 beta",    // bare space splits the shell argument
            "1.0'",
            "1.0>out",
            "1.0<in",
            "feature/v2",    // path separator
            "",              // empty
            &"9".repeat(65), // over the 64-char limit
        ] {
            assert!(
                !is_safe_version(v),
                "'{}' must be rejected",
                v.escape_debug()
            );
        }
    }

    /// Pin the accepted charset against an explicit literal set, written out
    /// independently of the implementation so editing either side fails here.
    ///
    /// Sweeps the whole 7-bit range, which also covers the control characters
    /// (NUL, newline, ESC) that make log and terminal injection possible.
    #[test]
    fn test_is_safe_version_charset_boundary() {
        const ALLOWED: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._+-";

        for byte in 0u8..=127 {
            let ch = byte as char;
            // Prefixed with a digit so only `ch` decides the outcome.
            assert_eq!(
                is_safe_version(&format!("1{ch}")),
                ALLOWED.contains(ch),
                "ASCII {byte:#04x} ({:?}) classified wrongly",
                ch.escape_debug().to_string()
            );
        }
    }

    /// Non-ASCII must be refused: the store's charset is ASCII-only, and a
    /// multi-byte character would also make the byte-length limit misleading.
    #[test]
    fn test_is_safe_version_rejects_non_ascii() {
        for v in ["1.0-café", "1.0-日本語", "1.0\u{202e}", "1.0\u{00a0}beta"] {
            assert!(
                !is_safe_version(v),
                "'{}' must be rejected",
                v.escape_debug()
            );
        }
    }

    /// The rejected value is untrusted, so the message must not carry raw
    /// newlines or terminal escapes into a log line or a TTY.
    #[test]
    fn test_ensure_safe_version_escapes_the_rejected_value() {
        let err = ensure_safe_version("backwpup", "1.0\n\u{1b}[31mRED")
            .expect_err("control characters must be rejected")
            .to_string();

        assert!(
            !err.contains('\n') && !err.contains('\u{1b}'),
            "error must not embed raw control characters: {err:?}"
        );
        assert!(
            err.contains("1.0\\n\\u{1b}[31mRED"),
            "error should show the escaped value: {err}"
        );
    }

    /// A refused value of any length is echoed cut, so it cannot flood a
    /// terminal or a log line; the cut never splits an escape.
    #[test]
    fn test_ensure_safe_version_caps_a_long_rejected_value() {
        let long = format!("{}\n{}", "9".repeat(63), "9".repeat(10_000));
        let err = ensure_safe_version("backwpup", &long)
            .expect_err("a long version must be rejected")
            .to_string();
        let shown = format!("'{}\\n…'", "9".repeat(63));
        assert!(err.contains(&shown), "{err}");
        assert!(err.len() < 300, "{err}");
    }

    #[test]
    fn only_apvm_marks_a_stored_version() {
        assert_eq!(stored_version("3.24.5", false), "3.24.5");
        assert_eq!(stored_version("3.24.5", true), "3.24.5+apvm-container");
        for version in ["3.24.5", "1.0+build.5", "1.0+apvm"] {
            for container in [false, true] {
                let stored = stored_version(version, container);
                assert_eq!(shown_version(&stored), version);
                assert_eq!(is_safe_version(&stored), !container, "{stored}");
            }
        }
        let defect = |version| version_defect(version).unwrap_or_default();
        assert_eq!(defect("1.0+apvm"), "");
        assert!(defect("1+apvm-x").starts_with("is reserved: '+apvm-'"));
        // What it may hold comes first: that is wrong too
        assert_eq!(defect("1+apvm-;"), format!("must use {SAFE_VERSION_CHARS}"));
        // For later kinds too
        for version in [
            "1+apvm-",
            "1+APVM-x",
            "1.0+apvm-container2",
            "1+apvm-php8.4",
        ] {
            assert!(!is_safe_version(version), "{version}");
        }
    }

    #[test]
    fn test_ensure_safe_version_accepts_valid_version() {
        assert!(ensure_safe_version("backwpup", "5.1.0").is_ok());
    }

    // =========================================================================
    // looks_like_version_tag tests
    // =========================================================================

    #[test]
    fn test_looks_like_version_tag_bare_versions() {
        assert!(looks_like_version_tag("5.6.8"));
        assert!(looks_like_version_tag("1.0"));
        assert!(looks_like_version_tag("3.22.3.1"));
        assert!(looks_like_version_tag("0.0.1"));
        assert!(looks_like_version_tag("10.20.30"));
    }

    #[test]
    fn test_looks_like_version_tag_with_v_prefix() {
        assert!(looks_like_version_tag("v5.6.8"));
        assert!(looks_like_version_tag("V3.21.1"));
        assert!(looks_like_version_tag("v0.1.0"));
        assert!(looks_like_version_tag("V10.20.30"));
    }

    #[test]
    fn test_looks_like_version_tag_with_release_prefix() {
        assert!(looks_like_version_tag("release-1.0.0"));
        assert!(looks_like_version_tag("release/2.0.0"));
    }

    #[test]
    fn test_looks_like_version_tag_rejects_non_version() {
        assert!(!looks_like_version_tag("develop"));
        assert!(!looks_like_version_tag("main"));
        assert!(!looks_like_version_tag("feature/foo"));
        assert!(!looks_like_version_tag("abc1234"));
        assert!(!looks_like_version_tag("123"));
        assert!(!looks_like_version_tag("v1"));
        assert!(!looks_like_version_tag(""));
    }

    #[test]
    fn test_looks_like_version_tag_rejects_malformed() {
        // Leading/trailing dots
        assert!(!looks_like_version_tag(".1.0"));
        assert!(!looks_like_version_tag("1.0."));
        assert!(!looks_like_version_tag("v.1.0"));
        // Empty segments
        assert!(!looks_like_version_tag("1..0"));
        // Non-digit characters in version part
        assert!(!looks_like_version_tag("1.0.0-beta"));
        assert!(!looks_like_version_tag("v1.0.0-rc1"));
        assert!(!looks_like_version_tag("1.0.0a"));
    }

    #[test]
    fn test_looks_like_version_tag_needs_at_least_two_segments() {
        assert!(looks_like_version_tag("1.0"));
        assert!(looks_like_version_tag("1.0.0"));
        assert!(looks_like_version_tag("1.0.0.0"));
        // Single segment is not a version
        assert!(!looks_like_version_tag("v1"));
        assert!(!looks_like_version_tag("123"));
    }

    // =========================================================================
    // is_release_keyword tests
    // =========================================================================

    #[test]
    fn test_is_release_keyword_recognized() {
        assert!(is_release_keyword("latest-stable"));
        assert!(is_release_keyword("previous-stable"));
        assert!(is_release_keyword("latest"));
        assert!(is_release_keyword("previous-latest"));
    }

    #[test]
    fn test_is_release_keyword_case_insensitive() {
        assert!(is_release_keyword("Latest-Stable"));
        assert!(is_release_keyword("LATEST"));
        assert!(is_release_keyword("Previous-Latest"));
        assert!(is_release_keyword("PREVIOUS-STABLE"));
    }

    #[test]
    fn test_is_release_keyword_rejects_non_keywords() {
        assert!(!is_release_keyword("v5.6.8"));
        assert!(!is_release_keyword("5.6.8"));
        assert!(!is_release_keyword("stable"));
        assert!(!is_release_keyword("previous"));
        assert!(!is_release_keyword(""));
        assert!(!is_release_keyword("latest-"));
        assert!(!is_release_keyword("some-tag"));
    }

    // =========================================================================
    // BuildOutput tests
    // =========================================================================

    use crate::git::{RefSource, ResolvedRef};

    /// Helper: create a minimal BuildOutput for testing.
    fn make_build_output(
        artifacts: Vec<ProducedArtifact>,
        version: &str,
        source: RefSource,
        commit: &str,
        branch: &str,
    ) -> BuildOutput {
        BuildOutput {
            result: crate::build::BuildResult::new(
                artifacts,
                std::path::PathBuf::from("/build"),
                version.to_string(),
                vec![],
            ),
            resolved_ref: ResolvedRef {
                input: "test-input".to_string(),
                source,
                git_ref: branch.to_string(),
                commit_sha: Some(commit.to_string()),
                fork: None,
            },
            commit: commit.to_string(),
            commit_short: commit[..7].to_string(),
            branch: branch.to_string(),
            version_override: None,
            local: None,
            from_repo: None,
            license: None,
            container: None,
        }
    }

    #[test]
    fn test_build_output_to_build_metadata() {
        let output = make_build_output(
            vec![],
            "3.17.4",
            RefSource::PullRequest(99),
            "abc1234567890",
            "develop",
        );

        let meta = output.to_build_metadata("wp-rocket");
        assert_eq!(meta.project, "wp-rocket");
        assert_eq!(meta.version, "3.17.4");
        assert_eq!(meta.commit, "abc1234567890");
        assert_eq!(meta.branch.as_deref(), Some("develop"));
    }

    // =========================================================================
    // BuildOutput::from_cache — derived from artifact provenance
    // =========================================================================

    fn artifact(name: &str, origin: ArtifactOrigin) -> ProducedArtifact {
        ProducedArtifact::new(None, PathBuf::from(format!("/{name}")), name.to_string(), 1)
            .with_origin(origin)
    }

    #[test]
    fn from_cache_false_when_all_built() {
        let output = make_build_output(
            vec![artifact("a.zip", ArtifactOrigin::Built)],
            "1.0.0",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );
        assert!(!output.from_cache());
    }

    #[test]
    fn from_cache_true_when_all_cached() {
        let output = make_build_output(
            vec![
                artifact("a.zip", ArtifactOrigin::Cache),
                artifact("b.zip", ArtifactOrigin::Cache),
            ],
            "1.0.0",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );
        assert!(output.from_cache());
    }

    #[test]
    fn from_cache_false_when_mixed_partial() {
        // A partial build (some reused, some freshly built) is not "from cache".
        let output = make_build_output(
            vec![
                artifact("a.zip", ArtifactOrigin::Cache),
                artifact("b.zip", ArtifactOrigin::Built),
            ],
            "1.0.0",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );
        assert!(!output.from_cache());
    }

    #[test]
    fn from_cache_false_when_no_artifacts() {
        let output = make_build_output(
            vec![],
            "1.0.0",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );
        assert!(!output.from_cache());
    }

    #[test]
    fn test_build_output_to_source_artifacts() {
        let output = make_build_output(
            vec![
                ProducedArtifact::new(
                    Some("free".into()),
                    std::path::PathBuf::from("/build/free.zip"),
                    "free.zip".into(),
                    100,
                ),
                ProducedArtifact::new(
                    Some("pro".into()),
                    std::path::PathBuf::from("/build/pro.zip"),
                    "pro.zip".into(),
                    200,
                ),
            ],
            "5.1.0",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );

        let artifacts = output.to_source_artifacts();
        assert_eq!(artifacts.len(), 2);
        assert_eq!(artifacts[0].variant_id, Some("free".to_string()));
        assert_eq!(artifacts[0].target_name, "free.zip");
        assert_eq!(artifacts[1].variant_id, Some("pro".to_string()));
    }

    #[test]
    fn test_build_output_source() {
        let output = make_build_output(
            vec![],
            "3.17.4",
            RefSource::PullRequest(42),
            "abc1234567890",
            "develop",
        );
        assert_eq!(*output.source(), RefSource::PullRequest(42));
    }

    #[test]
    fn test_build_output_description_pr() {
        let output = make_build_output(
            vec![],
            "3.17.4",
            RefSource::PullRequest(42),
            "abc1234567890",
            "feature/foo",
        );
        let desc = output.description();
        assert!(desc.contains("PR #42"));
        assert!(desc.contains("abc1234"));
    }

    #[test]
    fn test_build_output_description_branch() {
        let output = make_build_output(
            vec![],
            "3.17.4",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );
        let desc = output.description();
        assert!(desc.contains("develop"));
        assert!(desc.contains("abc1234"));
    }

    #[test]
    fn test_build_output_exists_in_store() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = apvm_storage::ArtifactStore::open(dir.path()).unwrap();

        let output = make_build_output(
            vec![],
            "3.17.4",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );

        // Nothing stored yet
        assert!(!output.exists_in_store(&store, "wp-rocket").unwrap());
    }

    #[test]
    fn test_build_output_missing_variants_empty_store() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = apvm_storage::ArtifactStore::open(dir.path()).unwrap();

        let output = make_build_output(
            vec![ProducedArtifact::new(
                Some("free".into()),
                std::path::PathBuf::from("/free.zip"),
                "free.zip".into(),
                100,
            )],
            "5.1.0",
            RefSource::Branch("develop".into()),
            "abc1234567890",
            "develop",
        );

        let missing = output.missing_variants(&store, "backwpup").unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0], Some("free".to_string()));
    }

    #[test]
    fn an_output_finds_only_builds_of_its_own_kind_in_a_store() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = apvm_storage::ArtifactStore::open(dir.path()).unwrap();
        let file = dir.path().join("made.zip");
        std::fs::write(&file, "zip").unwrap();
        let on_system = make_build_output(
            vec![ProducedArtifact::new(None, file, "p.zip".into(), 3)],
            "3.17.4",
            RefSource::Branch("develop".into()),
            TEST_SHA,
            "develop",
        );
        let mut in_container = make_build_output(
            on_system.result.artifacts.clone(),
            "3.17.4",
            RefSource::Branch("develop".into()),
            TEST_SHA,
            "develop",
        );
        in_container.container = Some(ContainerOrigin::default());

        for (own, other, version) in [
            (&in_container, &on_system, "3.17.4+apvm-container"),
            (&on_system, &in_container, "3.17.4"),
        ] {
            let metadata = own.to_build_metadata("p");
            assert_eq!(metadata.version, version);
            store.store(&metadata, &own.to_source_artifacts()).unwrap();
            assert!(own.exists_in_store(&store, "p").unwrap());
            assert!(own.missing_variants(&store, "p").unwrap().is_empty());
            let new = own.to_source_artifacts_filtered(&store, "p").unwrap();
            assert!(new.is_empty());

            store.clear_all().unwrap();
            store.store(&metadata, &own.to_source_artifacts()).unwrap();
            assert!(!other.exists_in_store(&store, "p").unwrap());
            assert_eq!(other.missing_variants(&store, "p").unwrap(), [None]);
            let new = other.to_source_artifacts_filtered(&store, "p").unwrap();
            assert_eq!(new.len(), 1);
        }
    }

    // =========================================================================
    // Pure helpers: labels, variant lists, pre-clone detection, re-pointing
    // =========================================================================

    /// A resolved ref of `source` whose checked-out name is `git_ref`.
    fn resolved(source: RefSource, git_ref: &str) -> ResolvedRef {
        ResolvedRef {
            input: git_ref.to_string(),
            source,
            git_ref: git_ref.to_string(),
            commit_sha: None,
            fork: None,
        }
    }

    #[test]
    fn branch_label_names_each_source_kind() {
        // Stored as build metadata and shown to users, so the format matters.
        let label = |source, git_ref| branch_label(&resolved(source, git_ref));
        assert_eq!(
            label(RefSource::PullRequest(7), "feature/pr-head"),
            "feature/pr-head"
        );
        assert_eq!(label(RefSource::Branch("dev".into()), "dev"), "dev");
        assert_eq!(label(RefSource::Tag("v1.2".into()), "v1.2"), "tag/v1.2");
        assert_eq!(
            label(RefSource::Commit(TEST_SHA.into()), TEST_SHA),
            "commit/a1b2c3d"
        );
        assert_eq!(
            label(RefSource::Release("5.6.8".into()), "5.6.8"),
            "release/5.6.8"
        );
    }

    #[test]
    fn branch_label_tolerates_a_sha_shorter_than_seven_chars() {
        // Must not panic slicing `[..7]` on an unvalidated short SHA.
        let label = branch_label(&resolved(RefSource::Commit("abc".into()), "abc"));
        assert_eq!(label, "commit/abc");
    }

    #[test]
    fn variants_built_dedupes_in_first_seen_order_and_skips_single_output() {
        let with_variant = |variant: Option<&str>| {
            ProducedArtifact::new(
                variant.map(str::to_string),
                PathBuf::from("/a.zip"),
                "a.zip".to_string(),
                1,
            )
        };
        let artifacts = [
            with_variant(Some("pro")),
            with_variant(None),
            with_variant(Some("free")),
            with_variant(Some("pro")),
        ];

        assert_eq!(variants_built(&artifacts), ["pro", "free"]);
        assert!(variants_built(&[with_variant(None)]).is_empty());
    }

    /// Detects the version from `sub/plugin.php`, so pre-clone detection must
    /// recreate the file's repo-relative directory layout.
    struct NestedVersionBuilder;

    impl Builder for NestedVersionBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Optional
        }
        fn detect_version(&self, working_dir: &std::path::Path) -> Result<Option<String>> {
            crate::build::detect_wordpress_plugin_version(&working_dir.join("sub/plugin.php"))
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    #[test]
    fn detect_version_from_files_recreates_nested_paths() {
        let header = b"<?php\n/**\n * Plugin Name: Demo\n * Version: 4.5.6\n */\n".to_vec();

        let detected =
            detect_version_from_files(&NestedVersionBuilder, &[("sub/plugin.php", header)]);

        assert_eq!(detected.as_deref(), Some("4.5.6"));
    }

    /// Its version is the mode of the folder it is looked up in.
    #[cfg(unix)]
    struct ModeBuilder;

    #[cfg(unix)]
    impl Builder for ModeBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Optional
        }
        fn detect_version(&self, working_dir: &std::path::Path) -> Result<Option<String>> {
            let mode = crate::build::fs::testutil::mode_of(working_dir);
            Ok(Some(format!("{mode:o}")))
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    #[cfg(unix)]
    #[test]
    fn detect_version_from_files_keeps_them_from_other_users() {
        let mode = detect_version_from_files(&ModeBuilder, &[("plugin.php", vec![])]);
        assert_eq!(mode.as_deref(), Some("700"));
    }

    #[test]
    fn repoint_to_cache_swaps_paths_by_filename_and_keeps_origin() {
        let mut artifacts = vec![
            ProducedArtifact::new(None, PathBuf::from("/ws/a.zip"), "a.zip".into(), 1)
                .with_origin(ArtifactOrigin::Built),
            ProducedArtifact::new(None, PathBuf::from("/ws/b.zip"), "b.zip".into(), 1)
                .with_origin(ArtifactOrigin::Cache),
        ];
        let stored = [StoredArtifact {
            variant_id: None,
            filename: "a.zip".into(),
            size_bytes: 1,
            sha256: String::new(),
            path: PathBuf::from("/cache/a.zip"),
        }];

        repoint_to_cache(&mut artifacts, &stored);

        assert_eq!(artifacts[0].path, PathBuf::from("/cache/a.zip"));
        assert_eq!(artifacts[0].origin, ArtifactOrigin::Built);
        // No stored match: the path is left alone rather than dropped.
        assert_eq!(artifacts[1].path, PathBuf::from("/ws/b.zip"));
    }

    #[test]
    fn to_source_artifacts_filtered_skips_variants_already_cached() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = apvm_storage::ArtifactStore::open(dir.path()).unwrap();
        let src = tempfile::TempDir::new().unwrap();
        let file = |name: &str| {
            let path = src.path().join(name);
            std::fs::write(&path, name).unwrap();
            path
        };
        let produced = |variant: &str| {
            ProducedArtifact::new(
                Some(variant.to_string()),
                file(&format!("{variant}.zip")),
                format!("{variant}.zip"),
                1,
            )
        };
        let output = make_build_output(
            vec![produced("free"), produced("pro")],
            "5.1.0",
            RefSource::Branch("develop".into()),
            TEST_SHA,
            "develop",
        );
        // Cache only `free` for this exact (version, commit).
        let free_only: Vec<SourceArtifact> = output
            .to_source_artifacts()
            .into_iter()
            .filter(|a| a.variant_id.as_deref() == Some("free"))
            .collect();
        store
            .store(&output.to_build_metadata("backwpup"), &free_only)
            .unwrap();

        let remaining = output
            .to_source_artifacts_filtered(&store, "backwpup")
            .unwrap();

        assert_eq!(remaining.len(), 1, "{remaining:?}");
        assert_eq!(remaining[0].variant_id.as_deref(), Some("pro"));
        assert_eq!(remaining[0].target_name, "pro.zip");
    }

    // =========================================================================
    // Checking out the resolved ref in the clone
    // =========================================================================

    /// A cloned and fetched workspace of `origin` (a `file://` remote).
    async fn cloned_workspace(origin: &TempDir) -> BuildWorkspace {
        use crate::git::testutil::file_url;
        let workspace = BuildWorkspace::new("test", &file_url(origin), None).unwrap();
        workspace.clone_repo().await.unwrap();
        workspace.fetch().await.unwrap();
        workspace
    }

    /// A fresh clone of a fixture origin with a branch named `deadbeef` — a
    /// SHA-looking name that no object in the repo starts with.
    async fn clone_with_hex_named_branch() -> (TempDir, BuildWorkspace) {
        use crate::git::testutil::{git, git_stdout, make_remote_repo};
        let origin = make_remote_repo();
        git(
            origin.path(),
            // Not HEAD's commit, so a wrong checkout of it moves HEAD.
            &["branch", "deadbeef", "v1.0.0"],
            "2025-01-01T00:00:00",
        );
        assert!(
            git_stdout(origin.path(), &["rev-parse", "--disambiguate=deadbeef"]).is_empty(),
            "fixture precondition: no object starts with deadbeef"
        );
        let workspace = cloned_workspace(&origin).await;
        (origin, workspace)
    }

    /// A `Commit` source as pre-clone resolution yields it when the GitHub API
    /// was unavailable: the user's input, trusted unverified.
    fn unverified_commit(input: &str) -> ResolvedRef {
        ResolvedRef {
            input: format!("commit:{input}"),
            source: RefSource::Commit(input.to_string()),
            git_ref: input.to_string(),
            commit_sha: Some(input.to_string()),
            fork: None,
        }
    }

    #[tokio::test]
    async fn an_unverified_commit_never_checks_out_a_same_named_branch() {
        // `git checkout deadbeef` would happily create and build the branch;
        // a commit source must match a commit object or fail.
        let (_origin, workspace) = clone_with_hex_named_branch().await;
        let repo = workspace.repository();
        let head_before = repo.get_head_commit().await.unwrap();

        let err = checkout_resolved(&workspace, &unverified_commit("deadbeef"), &NullReporter)
            .await
            .unwrap_err();

        assert!(
            err.to_string().contains("Commit 'deadbeef' not found"),
            "{err}"
        );
        assert_eq!(repo.get_head_commit().await.unwrap(), head_before);
    }

    #[tokio::test]
    async fn an_abbreviated_commit_is_checked_out_detached_at_the_full_sha() {
        use crate::git::testutil::git_stdout;
        let (_origin, workspace) = clone_with_hex_named_branch().await;
        let repo = workspace.repository();
        let full = git_stdout(repo.path(), &["rev-parse", "v1.0.0"]);

        checkout_resolved(&workspace, &unverified_commit(&full[..8]), &NullReporter)
            .await
            .unwrap();

        assert_eq!(repo.get_head_commit().await.unwrap(), full);
        assert_eq!(repo.current_branch().await.unwrap(), "HEAD", "detached");
    }

    /// PR `number` resolved at `head_sha`, from a fork (labelled
    /// `me:<git_ref>`) or from the base repo, as `from_pull_request` builds
    /// it.
    fn pull_request(number: u64, git_ref: &str, head_sha: Option<&str>, fork: bool) -> ResolvedRef {
        ResolvedRef {
            input: format!("pr:{number}"),
            source: RefSource::PullRequest(number),
            git_ref: git_ref.to_string(),
            commit_sha: head_sha.map(str::to_string),
            fork: fork.then(|| crate::git::ForkInfo {
                head_repo: Some("me/repo".to_string()),
                head_label: Some(format!("me:{git_ref}")),
                trusted_owner: false,
            }),
        }
    }

    /// Records every reported event.
    #[derive(Default)]
    struct Recorder(std::sync::Mutex<Vec<BuildEvent>>);

    impl ProgressReporter for Recorder {
        fn report(&self, event: &BuildEvent) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    impl Recorder {
        /// The text of every reported [`BuildEvent::Warning`].
        fn warnings(&self) -> Vec<String> {
            let events = self.0.lock().unwrap();
            let warnings = events.iter().filter_map(|event| match event {
                BuildEvent::Warning(text) => Some(text.clone()),
                _ => None,
            });
            warnings.collect()
        }
    }

    /// `checkout_resolved` of `resolved` in `workspace`, with its warnings.
    async fn check_out(
        workspace: &BuildWorkspace,
        resolved: &ResolvedRef,
    ) -> (Result<()>, Vec<String>) {
        let reporter = Recorder::default();
        let result = checkout_resolved(workspace, resolved, &reporter).await;
        (result, reporter.warnings())
    }

    #[tokio::test]
    async fn a_pr_on_no_branch_is_checked_out_detached_at_its_head() {
        // (a) A fork's head is on no origin branch, only on refs/pull/N/head.
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        for fork in [true, false] {
            let origin = make_bare_remote_repo();
            let head = set_pull_head(origin.path(), 7, "fork work");
            let workspace = cloned_workspace(&origin).await;

            let (result, warnings) =
                check_out(&workspace, &pull_request(7, "feature", Some(&head), fork)).await;

            result.unwrap_or_else(|e| panic!("fork={fork}: {e}"));
            assert!(warnings.is_empty(), "{warnings:?}");
            let repo = workspace.repository();
            assert_eq!(repo.get_head_commit().await.unwrap(), head);
            assert_eq!(repo.current_branch().await.unwrap(), "HEAD", "detached");
        }
    }

    #[tokio::test]
    async fn a_pr_named_like_an_origin_branch_builds_the_pr_commit() {
        // (b) V3: fork branch `develop` must not build origin's `develop`.
        use crate::git::testutil::{git, git_stdout, make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        git(
            origin.path(),
            &["branch", "develop", "v1.0.0"],
            "2025-01-01T00:00:00",
        );
        let head = set_pull_head(origin.path(), 1177, "fork develop");
        let workspace = cloned_workspace(&origin).await;
        let repo = workspace.repository();
        let origin_develop = git_stdout(repo.path(), &["rev-parse", "origin/develop"]);
        assert_ne!(origin_develop, head, "fixture");

        let (result, _) = check_out(
            &workspace,
            &pull_request(1177, "develop", Some(&head), true),
        )
        .await;

        result.unwrap();
        assert_eq!(repo.get_head_commit().await.unwrap(), head);
        assert_ne!(repo.current_branch().await.unwrap(), "develop");
    }

    /// An origin whose PR 7 was force-pushed after it was resolved: the
    /// resolved head (`.1`) is on no ref, so no clone has it; the current
    /// head is `.2`.
    fn force_pushed_pr_origin() -> (TempDir, String, String) {
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let resolved = set_pull_head(origin.path(), 7, "first push");
        let current = set_pull_head(origin.path(), 7, "force push");
        (origin, resolved, current)
    }

    #[tokio::test]
    async fn a_moved_same_repo_pr_builds_its_current_head_with_one_warning() {
        // (c) Same-repo PR: the resolved head is gone; build the fetched tip.
        let (origin, resolved, current) = force_pushed_pr_origin();
        let workspace = cloned_workspace(&origin).await;

        let (result, warnings) = check_out(
            &workspace,
            &pull_request(7, "feature", Some(&resolved), false),
        )
        .await;

        result.unwrap();
        assert_eq!(
            workspace.repository().get_head_commit().await.unwrap(),
            current
        );
        assert_eq!(
            warnings,
            [format!(
                "PR #7 moved since it was resolved; building its current head {}",
                &current[..7]
            )]
        );
    }

    #[tokio::test]
    async fn a_moved_fork_pr_is_refused_not_built_at_its_current_head() {
        // (c) Fork PR: the approval is bound to the resolved head; the
        // fetched tip is unapproved code.
        let (origin, resolved, _) = force_pushed_pr_origin();
        let workspace = cloned_workspace(&origin).await;
        let repo = workspace.repository();
        let head_before = repo.get_head_commit().await.unwrap();

        let (result, warnings) = check_out(
            &workspace,
            &pull_request(7, "feature", Some(&resolved), true),
        )
        .await;

        let err = result.unwrap_err();
        assert!(matches!(err, Error::Git(_)), "{err:?}");
        let message = err.to_string();
        assert!(
            message.contains(&format!(
                "PR #7: the fetched refs/pull/7/head doesn't contain resolved commit {} \
                 (the PR was pushed to, or GitHub hasn't updated the ref yet)",
                &resolved[..7]
            )),
            "{message}"
        );
        assert!(message.contains("re-run to resolve it again"), "{message}");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(repo.get_head_commit().await.unwrap(), head_before);
    }

    #[tokio::test]
    async fn a_pr_without_a_known_head_builds_the_fetched_tip_silently() {
        // (d) Defensive: octocrab's `sha` is required, but stay total. Only
        // for a same-repo PR: a fork's unknown head is refused (below).
        let (origin, _, current) = force_pushed_pr_origin();
        let workspace = cloned_workspace(&origin).await;

        let (result, warnings) =
            check_out(&workspace, &pull_request(7, "feature", None, false)).await;

        result.unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            workspace.repository().get_head_commit().await.unwrap(),
            current
        );
    }

    #[tokio::test]
    async fn a_fork_pr_without_a_known_head_is_never_built_unpinned() {
        // Fail closed: whatever its owner (trusted or not, the checkout is
        // the same), a fork PR builds only its resolved head.
        let (origin, _, _) = force_pushed_pr_origin();
        let workspace = cloned_workspace(&origin).await;
        let head_before = workspace.repository().get_head_commit().await.unwrap();

        let (result, warnings) =
            check_out(&workspace, &pull_request(7, "feature", None, true)).await;

        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("PR #7 comes from a fork and its head commit is unknown"),
            "{message}"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            workspace.repository().get_head_commit().await.unwrap(),
            head_before,
            "nothing checked out"
        );
    }

    #[tokio::test]
    async fn a_missing_pr_head_ref_or_a_short_head_sha_fails() {
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let workspace = cloned_workspace(&origin).await;

        let (result, _) = check_out(&workspace, &pull_request(8, "x", Some(&head), true)).await;
        let err = result.unwrap_err().to_string();
        assert!(err.contains("PR #8 head not found on origin"), "{err}");

        // A prefix could name another object: never trusted as the head.
        let (result, _) =
            check_out(&workspace, &pull_request(7, "x", Some(&head[..7]), false)).await;
        let err = result.unwrap_err().to_string();
        assert!(err.contains("is not a full commit SHA"), "{err}");
    }

    /// Install a `post-checkout` hook in `repo` that moves HEAD to `commit`
    /// behind git's back (a stand-in for anything that makes the checkout
    /// end elsewhere). Written by `sh`, so this process never holds the
    /// executable open for writing (Linux `ETXTBSY`).
    #[cfg(unix)]
    fn move_head_after_checkout(repo: &Repository, commit: &str) {
        let hook = repo.path().join(".git/hooks/post-checkout");
        let script = format!("#!/bin/sh\ngit update-ref --no-deref HEAD {commit}\n");
        let status = std::process::Command::new("sh")
            .args(["-c", r#"printf '%s' "$1" > "$2" && chmod +x "$2""#, "sh"])
            .arg(script)
            .arg(&hook)
            .status()
            .unwrap();
        assert!(status.success(), "hook not installed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkout_that_ends_elsewhere_fails_verification() {
        // (e) `verify_head` stops a PR or commit build on a lookalike: the
        // error comes from the checkout step, before any reuse or build.
        use crate::git::testutil::{git_stdout, make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let workspace = cloned_workspace(&origin).await;
        let repo = workspace.repository();
        let lookalike = git_stdout(repo.path(), &["rev-parse", "v1.0.0^{commit}"]);
        move_head_after_checkout(repo, &lookalike);
        let commit = git_stdout(repo.path(), &["rev-parse", "v2.0.0^{commit}"]);

        let cases = [
            (pull_request(7, "feature", Some(&head), true), head.clone()),
            (unverified_commit(&commit), commit.clone()),
        ];
        for (resolved, expected) in cases {
            let (result, _) = check_out(&workspace, &resolved).await;

            let err = result.unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("Git error: checked out {lookalike} but expected {expected}")
            );
        }
    }

    #[tokio::test]
    async fn a_checkout_needs_a_cloned_workspace() {
        let workspace = BuildWorkspace::new("test", "file:///nowhere", None).unwrap();

        let (result, _) = check_out(&workspace, &unverified_commit("deadbeef")).await;

        let err = result.unwrap_err().to_string();
        assert!(err.contains("called before clone_repo()"), "{err}");
    }

    #[test]
    fn warming_is_refused_for_fork_prs_only() {
        let fork = pull_request(7, "a\u{202e}b", Some(TEST_SHA), true);
        let err = refuse_fork_warm(&fork, true).unwrap_err().to_string();
        // GitHub-controlled names are escaped (no terminal reordering).
        assert!(err.contains("(me:a\\u{202e}b)"), "{err:?}");
        assert!(refuse_fork_warm(&fork, false).is_ok(), "a build");
        let same_repo = pull_request(7, "x", Some(TEST_SHA), false);
        assert!(refuse_fork_warm(&same_repo, true).is_ok());
        assert!(refuse_fork_warm(&unverified_commit("deadbeef"), true).is_ok());
    }

    #[test]
    fn short_sha_keeps_seven_characters_at_most() {
        assert_eq!(short_sha(TEST_SHA), "a1b2c3d");
        assert_eq!(short_sha("abc"), "abc");
    }

    // =========================================================================
    // Fork builds never reach the cache
    // =========================================================================

    /// Packages the checked-out `f` file as the artifact.
    struct SourceBuilder;

    impl Builder for SourceBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Required
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![BuildStep::new("package", "cp f plugin.zip")]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![BuildArtifact {
                variant_id: None,
                source_path: "plugin.zip".to_string(),
                target_name: "plugin.zip".to_string(),
            }])
        }
    }

    /// Every path under `dir` (recursively) whose file name contains
    /// `needle`.
    fn paths_named(dir: &std::path::Path, needle: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(&next).unwrap() {
                let path = entry.unwrap().path();
                if path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().contains(needle))
                {
                    found.push(path.clone());
                }
                if path.is_dir() {
                    pending.push(path);
                }
            }
        }
        found
    }

    /// Build PR 7 of `origin` (resolved at `head`, from a fork or not,
    /// approved with [`ForkApproval::Any`]) through `build_resolved` with a
    /// store in `cache`, then ask for `commit:<head>` through the fast path.
    ///
    /// # Returns
    ///
    /// The PR build's output, the store, and whether the commit request hit.
    async fn build_pr_then_request_its_commit(
        origin: &TempDir,
        head: &str,
        fork: bool,
        cache: &TempDir,
    ) -> (BuildOutput, Arc<ArtifactStore>, bool) {
        use crate::git::testutil::file_url;
        let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
        let mut project = single_output_project("test", Box::new(SourceBuilder));
        project.repo_url = file_url(origin);
        let mut registry = ProjectRegistry::new();
        registry.register(project);
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(Arc::clone(&store)));
        let project_info = registry.get("test").unwrap();
        let version = Some("1.0.0".to_string());

        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", "pr:7", out.path())
            .version(version.clone())
            .fork_approval(ForkApproval::Any);
        let resolved = pull_request(7, "feature", Some(head), fork);
        let output = cmd
            .build_resolved(&request, project_info, resolved, &NullReporter, false)
            .await
            .unwrap();
        assert!(out.path().join("plugin.zip").is_file(), "delivered");

        let later = TempDir::new().unwrap();
        let commit_request =
            BuildRequest::new("test", format!("commit:{head}"), later.path()).version(version);
        let commit_ref = ResolvedRef {
            input: format!("commit:{head}"),
            source: RefSource::Commit(head.to_string()),
            git_ref: head.to_string(),
            commit_sha: Some(head.to_string()),
            fork: None,
        };
        let hit = cmd
            .try_cache_fast_path(
                &commit_request,
                project_info,
                &commit_ref,
                &NullReporter,
                false,
            )
            .await
            .is_some();
        (output, store, hit)
    }

    #[tokio::test]
    async fn an_approved_fork_build_is_never_stored_in_the_cache() {
        // (f) A stored fork build would be served unapproved to
        // `commit:<sha>` (no fork, no gate) or by partial reuse.
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "fork work");
        let cache = TempDir::new().unwrap();

        let (output, store, hit) =
            build_pr_then_request_its_commit(&origin, &head, true, &cache).await;

        assert_eq!(output.commit, head, "built the approved commit");
        assert!(!output.from_cache());
        assert!(
            store
                .find_by_commit("test", "1.0.0", &head)
                .unwrap()
                .is_none(),
            "no cache row"
        );
        assert!(
            store.list_builds(None, None).unwrap().is_empty(),
            "no row at all"
        );
        assert_eq!(paths_named(cache.path(), &head[..7]), Vec::<PathBuf>::new());
        assert!(!hit, "a later commit:<sha> request must miss");
    }

    /// Build PR 7 of `origin`, resolved at its fetched `tip`, through
    /// `run_clone_build` (past the gate and the pre-clone fast path, so only
    /// post-checkout partial reuse could use the cache), over a store
    /// already holding a reusable build of `tip`.
    ///
    /// # Returns
    ///
    /// The output and the delivered `plugin.zip`'s bytes.
    async fn build_pr_over_a_cached_copy(
        origin: &TempDir,
        tip: &str,
        fork: bool,
    ) -> (BuildOutput, Vec<u8>) {
        use crate::git::testutil::file_url;
        let cache = TempDir::new().unwrap();
        let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
        let src = TempDir::new().unwrap();
        let file = src.path().join("plugin.zip");
        std::fs::write(&file, b"cached-plugin-bytes").unwrap();
        let metadata = BuildMetadata::new(
            "test",
            "1.0.0",
            apvm_storage::BuildSource::Commit(tip.to_string()),
            tip,
            None,
        );
        let artifact = SourceArtifact {
            variant_id: None,
            path: file,
            target_name: "plugin.zip".to_string(),
        };
        store.store(&metadata, &[artifact]).unwrap();
        let mut project = single_output_project("test", Box::new(SourceBuilder));
        project.repo_url = file_url(origin);
        let mut registry = ProjectRegistry::new();
        registry.register(project);
        let config = Config::new(cache.path().to_path_buf());
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, Some(store));
        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", "pr:7", out.path())
            .version(Some("1.0.0".to_string()))
            .fork_approval(ForkApproval::Any);

        let project_info = registry.get("test").unwrap();
        let output = cmd
            .run_clone_build(
                &request,
                project_info,
                &BuildTarget::registry(project_info),
                pull_request(7, "feature", Some(tip), fork),
                &NullReporter,
                false,
            )
            .await
            .unwrap()
            .finish(&NullReporter)
            .await;

        let delivered = std::fs::read(out.path().join("plugin.zip")).unwrap();
        (output, delivered)
    }

    #[tokio::test]
    async fn an_approved_fork_build_never_reuses_cached_variants() {
        // A cached build at the fork's commit came from a non-fork build,
        // but a fork build must not touch the cache after checkout at all.
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let tip = set_pull_head(origin.path(), 7, "fork work");

        let (output, delivered) = build_pr_over_a_cached_copy(&origin, &tip, true).await;

        assert_eq!(output.commit, tip);
        let origins: Vec<_> = output.result.artifacts.iter().map(|a| a.origin).collect();
        assert_eq!(origins, [ArtifactOrigin::Built]);
        assert_ne!(delivered, b"cached-plugin-bytes", "built, not reused");
    }

    #[tokio::test]
    async fn a_same_repo_pr_build_reuses_cached_variants() {
        // Control for the test above: the cached copy is reusable.
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let tip = set_pull_head(origin.path(), 7, "same-repo work");

        let (output, delivered) = build_pr_over_a_cached_copy(&origin, &tip, false).await;

        let origins: Vec<_> = output.result.artifacts.iter().map(|a| a.origin).collect();
        assert_eq!(origins, [ArtifactOrigin::Cache]);
        assert_eq!(delivered, b"cached-plugin-bytes");
    }

    #[tokio::test]
    async fn a_same_repo_pr_build_is_still_stored_in_the_cache() {
        // Control for the test above: the same build, not from a fork.
        use crate::git::testutil::{make_bare_remote_repo, set_pull_head};
        let origin = make_bare_remote_repo();
        let head = set_pull_head(origin.path(), 7, "same-repo work");
        let cache = TempDir::new().unwrap();

        let (output, store, hit) =
            build_pr_then_request_its_commit(&origin, &head, false, &cache).await;

        assert_eq!(output.commit, head);
        assert!(
            store
                .find_by_commit("test", "1.0.0", &head)
                .unwrap()
                .is_some()
        );
        assert!(hit, "the stored build serves commit:<sha>");
    }

    // =========================================================================
    // The pipeline reads the build target, not the project
    // =========================================================================

    /// A repository whose only branch is `trunk` (no `main`), with `f`
    /// holding `marker`, returning it and its HEAD commit.
    fn trunk_only_origin(marker: &str) -> (TempDir, String) {
        use crate::git::testutil::{git, git_stdout};
        let dir = TempDir::new().unwrap();
        let date = "2025-03-01T10:00:00";
        git(
            dir.path(),
            &["init", "--quiet", "--initial-branch=trunk"],
            date,
        );
        std::fs::write(dir.path().join("f"), marker).unwrap();
        git(dir.path(), &["add", "f"], date);
        git(dir.path(), &["commit", "-qm", "target"], date);
        let head = git_stdout(dir.path(), &["rev-parse", "HEAD"]);
        (dir, head)
    }

    #[tokio::test]
    async fn a_build_clones_and_checks_out_the_target_not_the_project_repo() {
        // P3.4 swaps the target for another repository: the clone URL, the
        // "Cloning" message and the default-branch checkout must all come
        // from it. The project's own origin has `main` and no `trunk`; the
        // target's has `trunk` and no `main`, so reading either field from
        // the project fails the build (or delivers the project's code).
        use crate::git::testutil::{file_url, make_remote_repo};
        let project_origin = make_remote_repo();
        let (target_origin, target_head) = trunk_only_origin("target-marker");
        let mut project = single_output_project("test", Box::new(SourceBuilder));
        project.repo_url = file_url(&project_origin);
        let mut registry = ProjectRegistry::new();
        registry.register(project);
        let project_info = registry.get("test").unwrap();
        let mut target = BuildTarget::registry(project_info);
        target.repo_url = file_url(&target_origin);
        target.default_branch = "trunk".to_string();
        let config = Config::new(PathBuf::from("/nonexistent-apvm-cache"));
        let github = GitHubClient::anonymous().unwrap();
        let cmd = BuildCommand::new(&github, &registry, &config, None);
        let out = TempDir::new().unwrap();
        let request =
            BuildRequest::new("test", "branch:trunk", out.path()).version(Some("1.0.0".into()));
        let resolved = ResolvedRef {
            input: "branch:trunk".to_string(),
            source: RefSource::Branch("trunk".to_string()),
            git_ref: "trunk".to_string(),
            commit_sha: None,
            fork: None,
        };
        let events = std::sync::Mutex::new(Vec::new());
        let reporter =
            crate::ClosureReporter::new(|event| events.lock().unwrap().push(event.clone()));

        let output = cmd
            .build_resolved_on(&request, project_info, &target, resolved, &reporter, false)
            .await
            .unwrap()
            .finish(&reporter)
            .await;

        assert_eq!(output.commit, target_head, "built the target's commit");
        let delivered = std::fs::read(out.path().join("plugin.zip")).unwrap();
        assert_eq!(delivered, b"target-marker", "built the target's code");
        let cloning = format!("Cloning {}", target.repo_url);
        let announced = events.into_inner().unwrap().iter().any(|event| {
            matches!(event, BuildEvent::PhaseStarted { message, .. } if *message == cloning)
        });
        assert!(announced, "the clone message names the target's URL");
    }

    // =========================================================================
    // A stopped build's detached cache write is harmless
    // =========================================================================

    /// Start `build`, run `meanwhile` once its cache write waits (the cache
    /// must be locked), then drop the build.
    async fn stop_once_built(
        build: impl AsyncFnOnce(&dyn ProgressReporter) -> Result<BuildOutput>,
        meanwhile: impl FnOnce(),
    ) {
        // Nothing is awaited between this event and the cache write, so
        // whoever sees it finds the build waiting for the write.
        let built = tokio::sync::Notify::new();
        let reporter = crate::ClosureReporter::new(|event| {
            if matches!(event, BuildEvent::BuildSucceeded { .. }) {
                built.notify_one();
            }
        });
        tokio::select! {
            biased;
            result = build(&reporter) => {
                panic!("ended although the cache is locked: {:?}", result.map(|o| o.commit));
            }
            () = built.notified() => meanwhile(),
        }
    }

    /// A `test` project over [`crate::git::testutil::make_remote_repo`] and
    /// an open cache, for builds stopped while their cache write waits.
    struct StoppableBuilds {
        origin: TempDir,
        cache: TempDir,
        out: TempDir,
        store: Arc<ArtifactStore>,
        registry: ProjectRegistry,
        config: Config,
        github: GitHubClient,
    }

    impl StoppableBuilds {
        /// The origin, an empty cache and an empty output directory.
        fn new() -> Self {
            Self::with_builder(Box::new(SourceBuilder))
        }

        /// [`Self::new`], built with `builder`.
        fn with_builder(builder: Box<dyn Builder>) -> Self {
            use crate::git::testutil::{file_url, make_remote_repo};
            let origin = make_remote_repo();
            let cache = TempDir::new().unwrap();
            let mut project = single_output_project("test", builder);
            project.repo_url = file_url(&origin);
            let mut registry = ProjectRegistry::new();
            registry.register(project);
            Self {
                store: Arc::new(ArtifactStore::open(cache.path()).unwrap()),
                config: Config::new(cache.path().to_path_buf()),
                github: GitHubClient::anonymous().unwrap(),
                out: TempDir::new().unwrap(),
                origin,
                cache,
                registry,
            }
        }

        /// Commit `content` to the origin; the commit's SHA.
        fn commit(&self, content: &str) -> String {
            crate::git::testutil::commit_change(self.origin.path(), content, "2025-05-01T10:00:00")
        }

        /// Clone and build `commit` into the shared output directory (or
        /// warm the cache with it), its cache write included.
        async fn build(
            &self,
            commit: &str,
            reporter: &dyn ProgressReporter,
            warm_cache: bool,
        ) -> Result<BuildOutput> {
            let produced = self.produce(commit, reporter, warm_cache).await?;
            Ok(produced.finish(reporter).await)
        }

        /// [`Self::build`] without the cache write of a delivering build.
        async fn produce(
            &self,
            commit: &str,
            reporter: &dyn ProgressReporter,
            warm_cache: bool,
        ) -> Result<Produced> {
            let store = Some(Arc::clone(&self.store));
            let cmd = BuildCommand::new(&self.github, &self.registry, &self.config, store);
            let project = self.registry.get("test").unwrap();
            let request = BuildRequest::new("test", format!("commit:{commit}"), self.out.path())
                .version(Some("1.0.0".to_string()));
            let resolved = ResolvedRef {
                input: format!("commit:{commit}"),
                source: RefSource::Commit(commit.to_string()),
                git_ref: commit.to_string(),
                commit_sha: Some(commit.to_string()),
                fork: None,
            };
            let target = BuildTarget::registry(project);
            cmd.run_clone_build(&request, project, &target, resolved, reporter, warm_cache)
                .await
        }

        /// Start building `commit`, run `meanwhile` once its cache write
        /// waits (the cache must be locked), then drop the build.
        async fn stop_while_storing(
            &self,
            commit: &str,
            warm_cache: bool,
            meanwhile: impl FnOnce(),
        ) {
            let build = async |reporter: &dyn ProgressReporter| {
                self.build(commit, reporter, warm_cache).await
            };
            stop_once_built(build, meanwhile).await;
        }

        /// The cached zip of `commit`, if there is a healthy one.
        fn cached(&self, commit: &str) -> Option<String> {
            let build = self
                .store
                .find_by_commit("test", "1.0.0", commit)
                .unwrap()?;
            Some(std::fs::read_to_string(&build.artifacts[0].path).unwrap())
        }

        /// The `plugin.zip` in the shared output directory.
        fn delivered(&self) -> String {
            std::fs::read_to_string(self.out.path().join("plugin.zip")).unwrap()
        }
    }

    #[tokio::test]
    async fn a_stopped_build_caches_its_own_zip_not_the_next_builds() {
        use crate::commands::cache::testutil::{
            detached_work_ended, lock_cache, private_copies_of, private_copy_removed,
            unique_content,
        };
        let builds = StoppableBuilds::new();
        let (first, second) = (unique_content("first"), unique_content("second"));
        let first_commit = builds.commit(&first);
        let second_commit = builds.commit(&second);

        let lock = lock_cache(builds.cache.path());
        builds
            .stop_while_storing(&first_commit, false, || {
                assert_eq!(builds.delivered(), first);
                assert_eq!(private_copies_of(&first).len(), 1, "the store's copy");
            })
            .await;
        builds
            .stop_while_storing(&second_commit, false, || {
                assert_eq!(builds.delivered(), second);
            })
            .await;
        drop(lock);
        detached_work_ended(&builds.store, 1).await;

        assert_eq!(builds.cached(&first_commit), Some(first.clone()));
        assert_eq!(builds.cached(&second_commit), Some(second.clone()));
        assert_eq!(builds.delivered(), second, "the output is left alone");
        private_copy_removed(&first).await;
        private_copy_removed(&second).await;
    }

    #[tokio::test]
    async fn a_build_ends_while_the_cache_stays_locked() {
        // Delivered first; then the write is given up, its private copy gone
        // at once (the process may exit now), and never recorded later.
        use crate::commands::cache::testutil::{
            detached_work_ended, lock_cache, private_copies_of, unique_content, with_warnings,
        };
        let builds = StoppableBuilds::new();
        let content = unique_content("given-up");
        let commit = builds.commit(&content);

        let lock = lock_cache(builds.cache.path());
        let ((), warnings) = with_warnings(async |reporter: &dyn ProgressReporter| {
            let produced = builds.produce(&commit, reporter, false).await.unwrap();
            assert_eq!(builds.delivered(), content);
            assert_eq!(private_copies_of(&content).len(), 1);
            let wait = std::time::Duration::from_millis(100);
            let job = produced.store_job.expect("a cache write to do");
            job.finish_within(wait, reporter).await;
        })
        .await;
        assert_eq!(
            warnings,
            [
                "this build was not written to the artifact cache within 100ms; \
              it may not be cached"
            ]
        );
        assert!(private_copies_of(&content).is_empty(), "removed at once");

        drop(lock);
        detached_work_ended(&builds.store, 1).await;
        assert_eq!(builds.cached(&commit), None);
        assert!(builds.store.list_builds(None, None).unwrap().is_empty());

        builds.build(&commit, &NullReporter, false).await.unwrap();
        assert_eq!(builds.cached(&commit), Some(content), "the next one is");
    }

    #[tokio::test]
    async fn a_build_is_cached_once_finished_and_a_warm_leaves_no_job() {
        use crate::commands::cache::testutil::with_warnings;
        let builds = StoppableBuilds::new();
        let commit = builds.commit("finished");
        let ((), warnings) = with_warnings(async |reporter: &dyn ProgressReporter| {
            let produced = builds.produce(&commit, reporter, false).await.unwrap();
            assert_eq!(builds.cached(&commit), None, "only delivered so far");
            produced.finish(reporter).await;
        })
        .await;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(builds.cached(&commit).as_deref(), Some("finished"));

        let warmed = builds.commit("warmed");
        let produced = builds.produce(&warmed, &NullReporter, true).await.unwrap();
        assert!(produced.store_job.is_none());
        assert_eq!(builds.cached(&warmed).as_deref(), Some("warmed"));
    }

    #[tokio::test]
    async fn a_stopped_warm_leaves_no_record() {
        // Its files are in its own workspace, removed when it was dropped.
        use crate::commands::cache::testutil::{
            detached_work_ended, lock_cache, private_copies_of, unique_content,
        };
        let builds = StoppableBuilds::new();
        let content = unique_content("warm");
        let commit = builds.commit(&content);

        let lock = lock_cache(builds.cache.path());
        let no_copy = || assert!(private_copies_of(&content).is_empty());
        builds.stop_while_storing(&commit, true, no_copy).await;
        drop(lock);
        detached_work_ended(&builds.store, 1).await;

        assert_eq!(builds.cached(&commit), None);
        assert!(builds.store.list_builds(None, None).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(builds.out.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_build_served_from_the_cache_makes_no_private_copy() {
        // Its store only refreshes the record, so there is nothing to copy.
        use crate::commands::cache::testutil::{
            detached_work_ended, lock_cache, private_copies_of, unique_content,
        };
        let builds = StoppableBuilds::new();
        let content = unique_content("reused");
        let commit = builds.commit(&content);
        builds.build(&commit, &NullReporter, false).await.unwrap();
        assert!(private_copies_of(&content).is_empty(), "removed once built");

        let lock = lock_cache(builds.cache.path());
        builds
            .stop_while_storing(&commit, false, || {
                assert_eq!(builds.delivered(), content);
                assert!(private_copies_of(&content).is_empty());
                std::fs::write(builds.out.path().join("plugin.zip"), "a later build").unwrap();
            })
            .await;
        drop(lock);
        detached_work_ended(&builds.store, 1).await;

        assert_eq!(builds.cached(&commit), Some(content));
        assert_eq!(builds.delivered(), "a later build");
    }

    /// Packages the checked-out `f` file as `free.zip` and `pro.zip`.
    struct TwoVariantBuilder;

    impl Builder for TwoVariantBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Required
        }
        fn variants(&self) -> Vec<crate::build::plugins::BuildVariant> {
            ["free", "pro"]
                .map(|id| crate::build::plugins::BuildVariant {
                    id,
                    name: id,
                    description: id,
                })
                .to_vec()
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, variants: &[&str]) -> Vec<BuildStep> {
            variants
                .iter()
                .map(|v| BuildStep::new("package", format!("cp f {v}.zip")))
                .collect()
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            variants: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(variants
                .iter()
                .map(|v| BuildArtifact {
                    variant_id: Some((*v).to_string()),
                    source_path: format!("{v}.zip"),
                    target_name: format!("{v}.zip"),
                })
                .collect())
        }
    }

    #[tokio::test]
    async fn a_partly_reused_build_never_caches_what_another_build_delivered() {
        // `free` is reused, `pro` built. While the cache write waits, `free`
        // leaves the cache and another build delivers both names.
        use crate::commands::cache::testutil::{detached_work_ended, lock_cache, unique_content};
        let builds = StoppableBuilds::with_builder(Box::new(TwoVariantBuilder));
        let content = unique_content("partly-reused");
        let commit = builds.commit(&content);
        let src = TempDir::new().unwrap();
        let free = src.path().join("free.zip");
        std::fs::write(&free, "cached free").unwrap();
        let source = apvm_storage::BuildSource::Commit(commit.clone());
        let seeded = builds
            .store
            .store(
                &BuildMetadata::new("test", "1.0.0", source, commit.as_str(), None),
                &[SourceArtifact {
                    variant_id: Some("free".to_string()),
                    path: free,
                    target_name: "free.zip".to_string(),
                }],
            )
            .unwrap();
        let cached_free = seeded.build.artifacts[0].path.clone();

        let lock = lock_cache(builds.cache.path());
        builds
            .stop_while_storing(&commit, false, || {
                let out = |name: &str| builds.out.path().join(name);
                let delivered = |name| std::fs::read_to_string(out(name)).unwrap();
                assert_eq!(delivered("free.zip"), "cached free");
                assert_eq!(delivered("pro.zip"), content);
                std::fs::write(out("free.zip"), "another build").unwrap();
                std::fs::write(out("pro.zip"), "another build").unwrap();
                std::fs::remove_file(&cached_free).unwrap();
            })
            .await;
        drop(lock);
        detached_work_ended(&builds.store, 1).await;

        assert!(!cached_free.exists(), "not stored again from the output");
        let build = &builds.store.list_builds(None, None).unwrap()[0];
        let pro = build.artifact(Some("pro")).expect("the new variant");
        assert_eq!(std::fs::read_to_string(&pro.path).unwrap(), content);
    }

    /// Provides every `.zip` asset of a release.
    struct ReleaseBuilder;

    impl Builder for ReleaseBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Embedded
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
        fn matches_release_asset(&self, asset_name: &str) -> bool {
            asset_name.ends_with(".zip")
        }
    }

    /// GitHub's JSON for release `v1.0.0` of `test/repo` with `plugin.zip`.
    fn release_json() -> String {
        let api = "https://api.github.com/repos/test/repo/releases";
        serde_json::json!({
            "url": format!("{api}/1"),
            "html_url": "https://github.com/test/repo/releases/tag/v1.0.0",
            "assets_url": format!("{api}/1/assets"),
            "upload_url": format!("{api}/1/assets"),
            "id": 1,
            "node_id": "R1",
            "tag_name": "v1.0.0",
            "target_commitish": "main",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "url": format!("{api}/assets/77"),
                "browser_download_url": "https://github.com/test/repo/plugin.zip",
                "id": 77,
                "node_id": "A77",
                "name": "plugin.zip",
                "state": "uploaded",
                "content_type": "application/zip",
                "size": 5,
                "download_count": 0,
                "created_at": "2025-01-01T00:00:00Z",
                "updated_at": "2025-01-01T00:00:00Z",
            }],
        })
        .to_string()
    }

    #[tokio::test]
    async fn a_reused_release_never_caches_what_another_build_delivered() {
        // The real download pipeline against a fake GitHub, the asset cached.
        // While the cache write waits, the asset leaves the cache and another
        // build delivers the same name.
        use crate::commands::cache::testutil::{detached_work_ended, lock_cache};
        let (cache, out) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
        let file = out.path().join("plugin.zip");
        std::fs::write(&file, "asset").unwrap();
        let asset = SourceArtifact {
            variant_id: None,
            path: file.clone(),
            target_name: "plugin.zip".to_string(),
        };
        let seeded = store
            .store_release(&ReleaseMetadata::new("test", "v1.0.0"), &[asset])
            .unwrap();
        let cached = seeded.release.assets[0].path.clone();
        std::fs::remove_file(&file).unwrap();
        let mut registry = ProjectRegistry::new();
        let mut project = single_output_project("test", Box::new(ReleaseBuilder));
        project.has_releases = true;
        registry.register(project);
        let project = registry.get("test").unwrap();
        let target = BuildTarget::registry(project);
        let config = Config::new(cache.path().to_path_buf());
        let json = release_json();
        let route = "/repos/test/repo/releases/tags/v1.0.0";
        let github = crate::github::fake::client_routes(&[(route, 200, &json)]);
        let cmd = BuildCommand::new(&github, &registry, &config, Some(Arc::clone(&store)));
        let holders = Arc::strong_count(&store);

        let lock = lock_cache(cache.path());
        let download = async |reporter: &dyn ProgressReporter| {
            let request = BuildRequest::new("test", "release:v1.0.0", out.path());
            let produced = cmd
                .download_release(&request, project, &target, "v1.0.0", reporter, false)
                .await?;
            Ok(produced.finish(reporter).await)
        };
        stop_once_built(download, || {
            assert_eq!(std::fs::read(&file).unwrap(), b"asset", "delivered");
            std::fs::write(&file, "another build").unwrap();
            std::fs::remove_file(&cached).unwrap();
        })
        .await;
        drop(lock);
        detached_work_ended(&store, holders).await;

        assert!(!cached.exists(), "not stored again from the output");
    }
}

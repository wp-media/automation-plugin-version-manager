//! JavaScript-compatible type definitions for APVM build operations.
//!
//! This module provides N-API-compatible representations of all core types
//! needed for build operations: events, phases, steps, outputs, and artifacts.
//!
//! # Type Mapping Strategy
//!
//! | Rust Type          | JS Representation       | Rationale                          |
//! |--------------------|-------------------------|------------------------------------|
//! | `BuildPhase`       | String enum             | Ergonomic in TS switch statements  |
//! | `OutputStream`     | String enum             | Only two variants                  |
//! | `BuildStep`        | Plain object            | Simple data transfer               |
//! | `ProducedArtifact` | Plain object            | Simple data transfer               |
//! | `BuildResult`      | Plain object            | Simple data transfer               |
//! | `BuildOutput`      | Plain object            | Immutable result data              |
//! | `LocalOrigin`      | Plain object            | Simple data transfer               |
//! | `RefSource`        | Tagged union (object)   | Discriminated union pattern in TS  |
//! | `ResolvedRef`      | Plain object            | Simple data transfer               |
//! | `BuildEvent`       | Tagged union (object)   | Discriminated union pattern in TS  |

use std::time::Duration;

use napi::bindgen_prelude::{Either, Null, Object};
use napi_derive::napi;

use crate::container::{JsContainerOrigin, JsImageCost};
use crate::sites_input::{js_number, whole_number};

// =============================================================================
// Build Phase (String Enum)
// =============================================================================

/// High-level phases of the build process.
///
/// Each build goes through these phases in order. Use this to track
/// overall build progress in your UI.
///
/// Members are plain enumerable properties, like a compiled TypeScript
/// enum: `Object.values()` lists every value in declaration order.
///
/// # TypeScript
///
/// ```typescript
/// switch (event.phase) {
///   case 'Clone': console.log('Cloning repository...'); break;
///   case 'Build': console.log('Building plugin...'); break;
///   case 'CollectArtifacts': console.log('Almost done...'); break;
/// }
/// ```
#[napi(string_enum)]
#[derive(Debug)]
pub enum JsBuildPhase {
    /// Pre-clone verification of GitHub references (PR existence, etc.).
    Preflight,
    /// Consulting the artifact cache for a prior build of the resolved commit.
    Cache,
    /// Waiting for another build that is already making the same artifacts, in
    /// this process or another one. At most once per build.
    WaitForBuild,
    /// Downloading pre-built assets from a GitHub Release.
    ReleaseDownload,
    /// Cloning the git repository.
    Clone,
    /// Checking out the target ref (branch, tag, PR, commit).
    Checkout,
    /// Preparing the container of a build in one: making its image if it is
    /// missing, starting it, copying the sources in.
    PrepareContainer,
    /// Verifying tool dependencies (npm, composer, etc.).
    DependencyCheck,
    /// Running builder's pre-build hook.
    PreBuild,
    /// Executing setup commands (dependency installation).
    Setup,
    /// Running the main build commands.
    Build,
    /// Running builder's build hook.
    BuildHook,
    /// Running builder's post-build hook.
    PostBuild,
    /// Collecting and verifying build artifacts.
    CollectArtifacts,
}

impl From<apvm_core::BuildPhase> for JsBuildPhase {
    /// The member with the phase's name.
    ///
    /// `BuildPhase` is `#[non_exhaustive]`, so the compiler demands the `_`
    /// arm and does not notice a phase without an arm of its own. The test
    /// `every_build_phase_maps_to_its_namesake` does, so `_` is never reached;
    /// it gives `Build`, the least wrong answer for a phase of a build.
    fn from(phase: apvm_core::BuildPhase) -> Self {
        match phase {
            apvm_core::BuildPhase::Preflight => Self::Preflight,
            apvm_core::BuildPhase::Cache => Self::Cache,
            apvm_core::BuildPhase::WaitForBuild => Self::WaitForBuild,
            apvm_core::BuildPhase::ReleaseDownload => Self::ReleaseDownload,
            apvm_core::BuildPhase::Clone => Self::Clone,
            apvm_core::BuildPhase::Checkout => Self::Checkout,
            apvm_core::BuildPhase::PrepareContainer => Self::PrepareContainer,
            apvm_core::BuildPhase::DependencyCheck => Self::DependencyCheck,
            apvm_core::BuildPhase::PreBuild => Self::PreBuild,
            apvm_core::BuildPhase::Setup => Self::Setup,
            apvm_core::BuildPhase::Build => Self::Build,
            apvm_core::BuildPhase::BuildHook => Self::BuildHook,
            apvm_core::BuildPhase::PostBuild => Self::PostBuild,
            apvm_core::BuildPhase::CollectArtifacts => Self::CollectArtifacts,
            _ => Self::Build,
        }
    }
}

// =============================================================================
// Output Stream (String Enum)
// =============================================================================

/// Which output stream a command line came from.
///
/// Used in `CommandOutput` events to distinguish between stdout and stderr.
///
/// Members are plain enumerable properties, like a compiled TypeScript
/// enum: `Object.values()` lists every value in declaration order.
#[napi(string_enum)]
pub enum JsOutputStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

impl From<apvm_core::build::progress::OutputStream> for JsOutputStream {
    fn from(stream: apvm_core::build::progress::OutputStream) -> Self {
        match stream {
            apvm_core::build::progress::OutputStream::Stdout => Self::Stdout,
            apvm_core::build::progress::OutputStream::Stderr => Self::Stderr,
        }
    }
}

// =============================================================================
// Release Selector (String Enum)
// =============================================================================

/// Selects which GitHub Release to download.
///
/// Use with `Apvm.downloadReleaseBySelector()` to dynamically resolve
/// the latest or previous release without knowing the exact tag.
/// Drafts are always excluded.
///
/// Members are plain enumerable properties, like a compiled TypeScript
/// enum: `Object.values()` lists every value in declaration order.
///
/// | Variant          | Resolves to                                                |
/// |------------------|------------------------------------------------------------|
/// | `LatestStable`   | Latest non-prerelease, non-draft release                   |
/// | `PreviousStable` | Previous non-prerelease, non-draft release                 |
/// | `Latest`         | Very latest non-draft release (including prereleases)      |
/// | `PreviousLatest` | Previous non-draft release                                 |
///
/// References:
/// - <https://docs.github.com/en/rest/releases/releases#get-the-latest-release>
/// - <https://docs.github.com/en/rest/releases/releases#list-releases>
///
/// # TypeScript
///
/// ```typescript
/// import { Apvm, JsReleaseSelector } from 'apvm-napi';
///
/// const output = await apvm.downloadReleaseBySelector(
///   'backwpup',
///   JsReleaseSelector.LatestStable,
///   '/tmp/output',
/// );
/// ```
#[napi(string_enum)]
pub enum JsReleaseSelector {
    /// Latest stable release (non-prerelease, non-draft).
    LatestStable,
    /// Previous stable release.
    PreviousStable,
    /// Very latest non-draft release (including prereleases).
    Latest,
    /// Previous non-draft release.
    PreviousLatest,
}

// =============================================================================
// Build Step (Plain Object)
// =============================================================================

/// A single build step within a phase.
///
/// Steps represent individual shell commands or operations. The `label`
/// is a human-readable description suitable for display, while `command`
/// contains the actual shell command (useful for debug/verbose logging).
///
/// # TypeScript
///
/// ```typescript
/// console.log(`Running: ${step.label}`);
/// // verbose mode:
/// console.log(`  $ ${step.command}`);
/// ```
#[napi(object)]
pub struct JsBuildStep {
    /// Human-readable description of what this step does.
    ///
    /// Example: `"Installing production dependencies"`
    pub label: String,
    /// The actual shell command being executed.
    ///
    /// Example: `"composer install --no-dev --no-scripts"`
    pub command: String,
}

impl From<&apvm_core::BuildStep> for JsBuildStep {
    fn from(step: &apvm_core::BuildStep) -> Self {
        Self {
            label: step.label.clone(),
            command: step.command.clone(),
        }
    }
}

// =============================================================================
// Ref Source (Tagged Union)
// =============================================================================

/// The type of git reference that was resolved.
///
/// This uses a discriminated union pattern — check the `type` field
/// to determine the variant, then read `value` for the associated data.
///
/// # TypeScript
///
/// ```typescript
/// switch (source.type) {
///   case 'pull_request': console.log(`PR #${source.value}`); break;
///   case 'branch': console.log(`Branch: ${source.value}`); break;
///   case 'tag': console.log(`Tag: ${source.value}`); break;
///   case 'commit': console.log(`Commit: ${source.value}`); break;
///   case 'release': console.log(`Release: ${source.value}`); break;
/// }
/// ```
#[napi(object)]
pub struct JsRefSource {
    /// The type of reference: `"pull_request"`, `"branch"`, `"tag"`, `"commit"`, or `"release"`.
    #[napi(js_name = "type")]
    pub kind: String,
    /// The value associated with the reference type.
    ///
    /// - For `pull_request`: the PR number as a string (e.g., `"123"`)
    /// - For `branch`: the branch name (e.g., `"develop"`)
    /// - For `tag`: the tag name (e.g., `"v1.0.0"`)
    /// - For `commit`: the commit SHA (e.g., `"a1b2c3d"`)
    /// - For `release`: the release tag (e.g., `"5.6.8"`)
    pub value: String,
    /// A human-readable description (e.g., `"PR #123"`, `"branch 'develop'"`):
    /// the name escaped and cut at 256 characters (`…`); `value` is exact.
    pub description: String,
}

impl From<&apvm_core::RefSource> for JsRefSource {
    fn from(source: &apvm_core::RefSource) -> Self {
        let (kind, value) = match source {
            apvm_core::RefSource::PullRequest(n) => ("pull_request".to_string(), n.to_string()),
            apvm_core::RefSource::Branch(s) => ("branch".to_string(), s.clone()),
            apvm_core::RefSource::Tag(s) => ("tag".to_string(), s.clone()),
            apvm_core::RefSource::Commit(s) => ("commit".to_string(), s.clone()),
            apvm_core::RefSource::Release(s) => ("release".to_string(), s.clone()),
        };
        Self {
            kind,
            value,
            description: source.description(),
        }
    }
}

// =============================================================================
// Resolved Ref (Plain Object)
// =============================================================================

/// A resolved git reference with full metadata.
///
/// Returned as part of [`JsBuildOutput`] to describe exactly what was built.
#[napi(object)]
pub struct JsResolvedRef {
    /// The original input from the user (e.g., `"pr:123"`, `"develop"`).
    pub input: String,
    /// The detected source type and value.
    pub source: JsRefSource,
    /// The git ref that was checked out (branch name, tag, or commit SHA).
    /// For a PR from a fork it is the head's `owner:branch` label instead
    /// (e.g. `"jay23606:fix-x"`), which is not a branch of the base repo.
    pub git_ref: String,
    /// Full commit SHA, if resolved.
    pub commit_sha: Option<String>,
}

impl From<&apvm_core::ResolvedRef> for JsResolvedRef {
    fn from(resolved: &apvm_core::ResolvedRef) -> Self {
        Self {
            input: resolved.input.clone(),
            source: JsRefSource::from(&resolved.source),
            git_ref: resolved.git_ref.clone(),
            commit_sha: resolved.commit_sha.clone(),
        }
    }
}

// =============================================================================
// Produced Artifact (Plain Object)
// =============================================================================

/// A single artifact produced by a build.
///
/// Represents a built file (typically a zip archive) that can be stored
/// or distributed.
///
/// # TypeScript
///
/// ```typescript
/// for (const artifact of output.result.artifacts) {
///   console.log(`${artifact.filename} (${artifact.size} bytes)`);
///   if (artifact.variantId) {
///     console.log(`  Variant: ${artifact.variantId}`);
///   }
/// }
/// ```
#[napi(object)]
pub struct JsProducedArtifact {
    /// Variant ID this artifact belongs to.
    ///
    /// `null` for single-variant projects (e.g., WP Rocket).
    /// Set to variant name for multi-variant projects (e.g., `"pro"`, `"free"`).
    pub variant_id: Option<String>,
    /// Full path to the artifact file on disk.
    pub path: String,
    /// Target filename (how it should be named in storage).
    pub filename: String,
    /// File size in bytes.
    ///
    /// Note: Represented as a JavaScript `number`. Files larger than 2^53 bytes
    /// (8 PB) would lose precision, which is not a practical concern.
    pub size: f64,
    /// Where this artifact came from: `"cache"`, `"built"`, or `"downloaded"`.
    ///
    /// Lets JS consumers report provenance per artifact — including a partial
    /// build where some variants are reused from cache and others are built.
    pub origin: String,
}

impl From<&apvm_core::build::ProducedArtifact> for JsProducedArtifact {
    fn from(artifact: &apvm_core::build::ProducedArtifact) -> Self {
        Self {
            variant_id: artifact.variant_id.clone(),
            path: artifact.path.to_string_lossy().to_string(),
            filename: artifact.filename.clone(),
            size: artifact.size as f64,
            origin: artifact.origin.to_string(),
        }
    }
}

// =============================================================================
// Build Result (Plain Object)
// =============================================================================

/// Result of a successful build operation.
///
/// Contains all produced artifacts, the resolved version, and build context.
#[napi(object)]
pub struct JsBuildResult {
    /// The artifacts produced by the build.
    pub artifacts: Vec<JsProducedArtifact>,
    /// The directory where the build was performed.
    pub build_dir: String,
    /// The version that was built (e.g., `"5.1.0"`, `"3.17.4"`).
    pub version: String,
    /// The variants that were built (empty array if no variants).
    ///
    /// Example: `["pro", "free"]` for BackWPup, `[]` for WP Rocket.
    pub variants_built: Vec<String>,
    /// Total size of all artifacts in bytes.
    pub total_size: f64,
    /// Number of artifacts produced.
    pub artifact_count: u32,
}

impl From<&apvm_core::build::BuildResult> for JsBuildResult {
    fn from(result: &apvm_core::build::BuildResult) -> Self {
        Self {
            artifacts: result
                .artifacts
                .iter()
                .map(JsProducedArtifact::from)
                .collect(),
            build_dir: result.build_dir.to_string_lossy().to_string(),
            version: result.version.clone(),
            variants_built: result.variants_built.clone(),
            total_size: result.total_size() as f64,
            artifact_count: result.artifacts.len() as u32,
        }
    }
}

// =============================================================================
// Version Override (Plain Object)
// =============================================================================

/// A version override applied to a plugin's source before building.
///
/// Present on [`JsBuildOutput::version_override`] when a build rewrote the
/// plugin's source version to the requested version (WP Rocket / Imagify). Lets
/// JS consumers surface that the delivered artifact carries a version different
/// from the one in source.
///
/// # TypeScript
///
/// ```typescript
/// if (output.versionOverride) {
///   const o = output.versionOverride;
///   console.log(`Overrode ${o.from} → ${o.to} in ${o.file} (${o.sites.join(', ')})`);
/// }
/// ```
#[napi(object)]
pub struct JsVersionOverride {
    /// Filename of the plugin file that was rewritten (e.g. `"wp-rocket.php"`).
    pub file: String,
    /// The version found in source before the override.
    pub from: String,
    /// The version written in its place (the caller's requested version).
    pub to: String,
    /// Human-readable labels of the declarations rewritten in `file`,
    /// e.g. `["Version: header", "WP_ROCKET_VERSION"]`.
    pub sites: Vec<String>,
}

impl From<&apvm_core::VersionOverride> for JsVersionOverride {
    fn from(value: &apvm_core::VersionOverride) -> Self {
        Self {
            file: value.file.clone(),
            from: value.from.clone(),
            to: value.to.clone(),
            sites: value.sites.clone(),
        }
    }
}

// =============================================================================
// Local Origin (Plain Object)
// =============================================================================

/// What a local repository build (`BuildOptions.repoPath`) was built from.
///
/// # TypeScript
///
/// ```typescript
/// if (output.local) {
///   console.log(`Built from ${output.local.repoPath}`, output.local.uncommitted ? '(+ uncommitted)' : '');
/// }
/// ```
#[napi(object)]
pub struct JsLocalOrigin {
    /// The repository's absolute work-tree root (as git reports it: the
    /// root of the repository containing `repoPath`, `/` separators on
    /// Windows).
    pub repo_path: String,
    /// Whether uncommitted changes were included (`includeUncommitted`).
    pub uncommitted: bool,
}

impl From<&apvm_core::LocalOrigin> for JsLocalOrigin {
    fn from(origin: &apvm_core::LocalOrigin) -> Self {
        Self {
            // The core requires a UTF-8 root, so this is lossless.
            repo_path: origin.repo_dir.to_string_lossy().into_owned(),
            uncommitted: origin.uncommitted,
        }
    }
}

// =============================================================================
// Build Output (Plain Object)
// =============================================================================

/// Complete output from a build operation.
///
/// This is the main return type from all `Apvm.build*()` methods. It contains
/// the build artifacts, the resolved git reference, and all metadata needed
/// to identify and store the build.
///
/// # TypeScript
///
/// ```typescript
/// const output = await apvm.build({ project: 'wp-rocket', gitRef: 'pr:456', outputDir: '/tmp' });
///
/// console.log(`Built: ${output.description}`);
/// console.log(`Version: ${output.result.version}`);
/// console.log(`Commit: ${output.commitShort}`);
/// console.log(`Artifacts: ${output.result.artifacts.length}`);
///
/// for (const artifact of output.result.artifacts) {
///   console.log(`  ${artifact.filename} (${artifact.size} bytes)`);
/// }
/// ```
#[napi(object)]
pub struct JsBuildOutput {
    /// The build result containing artifacts and version info.
    pub result: JsBuildResult,
    /// The resolved git reference with full metadata.
    pub resolved_ref: JsResolvedRef,
    /// Full commit SHA of what was built.
    pub commit: String,
    /// Short commit SHA (7 characters).
    pub commit_short: String,
    /// Branch name that was checked out (`owner:branch` for a fork PR, as
    /// `resolvedRef.gitRef`).
    pub branch: String,
    /// Human-readable description of what was built.
    ///
    /// Example: `"PR #123 (branch: feature/x) @ a1b2c3d"`, `"PR #1177 (fork:
    /// owner:develop) @ a219de9"`, `"branch 'develop' @ e4f5g6h"`. The name
    /// is escaped and cut at 256 characters (`…`); `resolvedRef.gitRef` and
    /// `resolvedRef.source.value` are exact.
    pub description: String,
    /// `true` when every artifact was served from the cache (no build ran).
    ///
    /// Derived from per-artifact provenance; a partial build (some reused,
    /// some freshly built) is `false`. See each artifact's `origin`.
    pub from_cache: bool,
    /// Set when the build rewrote the plugin's source version to the requested
    /// version (WP Rocket / Imagify). `null` when no override happened: no
    /// version was pinned, artifacts came from the cache, the pinned version
    /// already matched source, or the plugin does not support overrides.
    pub version_override: Option<JsVersionOverride>,
    /// Set for a build from a local repository (`repoPath`): its root and
    /// whether uncommitted changes were included. Absent (`undefined`) for
    /// builds from the project's repository (and for `warmCache()`).
    pub local: Option<JsLocalOrigin>,
    /// Set for a build from another GitHub repository (`fromRepo`): its
    /// canonical `owner/repo` as GitHub names it (its case, after a rename
    /// or transfer), not as typed. `null` for every other build.
    pub from_repo: Either<String, Null>,
    /// The name of the license in the delivered zip (`license`). The zip
    /// then holds that license's key: do not share it. `null` without one.
    pub license: Either<String, Null>,
    /// Set when the artifacts were built in a container (`container`): what is
    /// known of it. `null` for a build on this system, a release that was
    /// downloaded, and an instance's default where apvm runs in a container
    /// itself.
    pub container: Either<JsContainerOrigin, Null>,
}

impl From<apvm_core::BuildOutput> for JsBuildOutput {
    fn from(output: apvm_core::BuildOutput) -> Self {
        let description = output.description();
        let from_cache = output.from_cache();
        Self {
            result: JsBuildResult::from(&output.result),
            resolved_ref: JsResolvedRef::from(&output.resolved_ref),
            commit: output.commit.clone(),
            commit_short: output.commit_short.clone(),
            branch: output.branch.clone(),
            description,
            from_cache,
            version_override: output
                .version_override
                .as_ref()
                .map(JsVersionOverride::from),
            local: output.local.as_ref().map(JsLocalOrigin::from),
            from_repo: output.from_repo.map_or(Either::B(Null), Either::A),
            license: output.license.map_or(Either::B(Null), Either::A),
            container: output
                .container
                .map_or(Either::B(Null), |origin| Either::A(origin.into())),
        }
    }
}

// =============================================================================
// Build Event (Tagged Union)
// =============================================================================

/// A build progress event.
///
/// Events use a discriminated union pattern — check the `type` field to
/// determine the event variant, then access the corresponding fields.
///
/// # Event Types
///
/// | `type`             | Fields Available                              |
/// |--------------------|-----------------------------------------------|
/// | `reference_resolved` | `resolvedRef`                               |
/// | `phase_started`    | `phase`, `message`                            |
/// | `phase_completed`  | `phase`                                       |
/// | `step_started`     | `step`                                        |
/// | `step_completed`   | `step`                                        |
/// | `command_output`   | `stream`, `line`                              |
/// | `warning`          | `message`                                     |
/// | `container_image`  | `image`                                       |
/// | `build_succeeded`  | `artifacts` (list of file paths)              |
/// | `build_failed`     | `reason`                                      |
///
/// # TypeScript
///
/// ```typescript
/// apvm.build({
///   project: 'wp-rocket',
///   gitRef: 'pr:456',
///   outputDir: '/tmp',
///   onProgress: (event) => {
///     switch (event.type) {
///       case 'reference_resolved':
///         console.log(`Building ${event.resolvedRef?.source.description}`);
///         break;
///       case 'phase_started':
///         console.log(`[${event.phase}] ${event.message}`);
///         break;
///       case 'step_started':
///         console.log(`  Running: ${event.step?.label}`);
///         break;
///       case 'command_output':
///         if (verbose) console.log(`    [${event.stream}] ${event.line}`);
///         break;
///       case 'build_succeeded':
///         console.log(`Done! ${event.artifacts?.length} artifacts`);
///         break;
///       case 'build_failed':
///         console.error(`FAILED: ${event.reason}`);
///         break;
///     }
///   },
/// });
/// ```
#[napi(object)]
pub struct JsBuildEvent {
    /// Event type discriminator.
    ///
    /// One of: `"reference_resolved"`, `"phase_started"`, `"phase_completed"`,
    /// `"step_started"`, `"step_completed"`, `"command_output"`, `"warning"`,
    /// `"container_image"`, `"build_succeeded"`, `"build_failed"`. A later
    /// version may add more: ignore one you do not know.
    #[napi(js_name = "type")]
    pub kind: String,

    /// Build phase (present for `phase_started` and `phase_completed` events).
    pub phase: Option<JsBuildPhase>,

    /// Human-readable message (present for `phase_started` and `warning` events).
    pub message: Option<String>,

    /// Build step details (present for `step_started` and `step_completed` events).
    pub step: Option<JsBuildStep>,

    /// Output stream type (present for `command_output` events).
    pub stream: Option<JsOutputStream>,

    /// Command output line (present for `command_output` events).
    pub line: Option<String>,

    /// Artifact file paths (present for `build_succeeded` events).
    pub artifacts: Option<Vec<String>>,

    /// Failure reason (present for `build_failed` events).
    pub reason: Option<String>,

    /// The resolved reference (present for `reference_resolved` events).
    ///
    /// Describes what the input git ref resolved to — its source kind
    /// (`branch`/`tag`/`commit`/`pull_request`/`release`), the ref that will be
    /// checked out, and the commit SHA when known this early. Lets consumers
    /// display *what* is being built as soon as it is known, before the
    /// clone/download.
    pub resolved_ref: Option<JsResolvedRef>,

    /// What making the image of a container build costs (present for
    /// `container_image` events): sent before the first byte is downloaded,
    /// and only when something is missing. Then a step makes it. Nothing asks:
    /// abort the call's `signal` to stop it.
    pub image: Option<JsImageCost>,
}

impl JsBuildEvent {
    /// `event` as a callback gets it.
    ///
    /// # Arguments
    ///
    /// * `event` - The build's event
    ///
    /// # Returns
    ///
    /// `None` for one that JavaScript does not get.
    pub(crate) fn of(event: &apvm_core::BuildEvent) -> Option<Self> {
        Some(match event {
            apvm_core::BuildEvent::ReferenceResolved { resolved } => Self {
                kind: "reference_resolved".to_string(),
                phase: None,
                message: None,
                step: None,
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: Some(JsResolvedRef::from(resolved)),
                image: None,
            },
            apvm_core::BuildEvent::PhaseStarted { phase, message } => Self {
                kind: "phase_started".to_string(),
                phase: Some(JsBuildPhase::from(*phase)),
                message: Some(message.clone()),
                step: None,
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::PhaseCompleted { phase } => Self {
                kind: "phase_completed".to_string(),
                phase: Some(JsBuildPhase::from(*phase)),
                message: None,
                step: None,
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::StepStarted { step } => Self {
                kind: "step_started".to_string(),
                phase: None,
                message: None,
                step: Some(JsBuildStep::from(step)),
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::StepCompleted { step } => Self {
                kind: "step_completed".to_string(),
                phase: None,
                message: None,
                step: Some(JsBuildStep::from(step)),
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::CommandOutput { stream, line } => Self {
                kind: "command_output".to_string(),
                phase: None,
                message: None,
                step: None,
                stream: Some(JsOutputStream::from(*stream)),
                line: Some(line.clone()),
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::Warning(msg) => Self {
                kind: "warning".to_string(),
                phase: None,
                message: Some(msg.clone()),
                step: None,
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::BuildSucceeded { artifacts } => Self {
                kind: "build_succeeded".to_string(),
                phase: None,
                message: None,
                step: None,
                stream: None,
                line: None,
                artifacts: Some(
                    artifacts
                        .iter()
                        .map(|p| p.to_string_lossy().to_string())
                        .collect(),
                ),
                reason: None,
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::BuildFailed { reason } => Self {
                kind: "build_failed".to_string(),
                phase: None,
                message: None,
                step: None,
                stream: None,
                line: None,
                artifacts: None,
                reason: Some(reason.clone()),
                resolved_ref: None,
                image: None,
            },
            apvm_core::BuildEvent::ContainerImage(cost) => Self {
                kind: "container_image".to_string(),
                phase: None,
                message: None,
                step: None,
                stream: None,
                line: None,
                artifacts: None,
                reason: None,
                resolved_ref: None,
                image: Some(JsImageCost::from(cost)),
            },
            // Advice for a person at a terminal. The addon never asks for it.
            apvm_core::BuildEvent::SystemBuild(_) => return None,
        })
    }
}

// =============================================================================
// Build Options (Input Object)
// =============================================================================

/// Options for a build operation.
///
/// Pass this object to any `Apvm.build*()` method to configure the build.
///
/// # Required Fields
///
/// - `project` — Project name (`"backwpup"` or `"wp-rocket"`)
/// - `outputDir` — Directory where artifacts will be placed
///
/// # PHP
///
/// The build commands run with the PHP of this system. Built with a newer one
/// than the lowest the plugin supports, the zip may fail on sites with an older
/// PHP, unless the plugin's `composer.json` pins that lowest one
/// (`config.platform.php`). Nothing here tells so (the CLI does). A build in a
/// container (`container`) runs with the lowest one.
///
/// # TypeScript
///
/// ```typescript
/// // Minimal (WP Rocket, version auto-detected)
/// await apvm.build({
///   project: 'wp-rocket',
///   gitRef: 'pr:456',
///   outputDir: '/tmp/output',
/// });
///
/// // Full options (BackWPup, explicit version instead of the 9.99.99 default), with progress events
/// await apvm.build(
///   {
///     project: 'backwpup',
///     gitRef: 'pr:123',
///     version: '5.1.0',
///     variants: ['pro', 'free'],
///     outputDir: '/tmp/output',
///   },
///   (err, event) => console.log(err ?? event),
/// );
/// ```
// Never sent to JavaScript, and a `signal` cannot be.
#[napi(object, object_to_js = false)]
pub struct BuildOptions<'a> {
    /// The project to build.
    ///
    /// Must be a registered project name: `"backwpup"`, `"wp-rocket"`, or
    /// `"imagify"`. Call `listProjects()` for the authoritative list.
    pub project: String,

    /// Git reference to build from.
    ///
    /// Supports automatic detection or explicit prefixes:
    /// - `"123"` → PR #123 (or branch if PR doesn't exist)
    /// - `"pr:123"` → Force PR interpretation
    /// - `"branch:develop"` → Force branch interpretation
    /// - `"tag:v1.0.0"` → Force tag interpretation
    /// - `"tag:latest-stable"` → Build from the latest stable tag (no alpha/beta/rc)
    /// - `"tag:previous-stable"` → Build from the previous stable tag
    /// - `"tag:latest"` → Build from the very latest tag (including prereleases)
    /// - `"tag:previous-latest"` → Build from the tag before the very latest
    /// - `"commit:a1b2c3d"` → Force commit interpretation
    /// - `"release:5.6.8"` → Download from GitHub Release
    /// - `"release:latest-stable"` → Download the latest stable release (non-prerelease, non-draft)
    /// - `"release:previous-stable"` → Download the previous stable release
    /// - `"release:latest"` → Download the very latest non-draft release (including prereleases)
    /// - `"release:previous-latest"` → Download the previous non-draft release
    /// - `"develop"` → Branch name
    /// - `"v1.0.0"` → Tag (if exists) or branch
    /// - `"5.6.8"` → GitHub Release (if project has releases), else tag/branch
    pub git_ref: String,

    /// Version to build.
    ///
    /// - **BackWPup**: Optional — defaults to `9.99.99` (a development
    ///   version) when omitted; ignored for `release:` downloads (the
    ///   release's own version is used)
    /// - **WP Rocket / Imagify**: Optional — auto-detected from source when
    ///   omitted, or, when provided and the build path is taken, rewritten into
    ///   the plugin's source so the artifact carries the requested version
    ///   (reported via [`JsBuildOutput::version_override`]).
    pub version: Option<String>,

    /// Specific variants to build.
    ///
    /// When `null` or omitted, default variants are built.
    ///
    /// - **BackWPup**: Supports `["free", "pro-de", "pro-en"]`
    /// - **WP Rocket**: Has no variants (this field is ignored)
    pub variants: Option<Vec<String>>,

    /// Directory where build artifacts will be placed.
    ///
    /// Must be an absolute path. The directory will be created if it
    /// doesn't exist.
    pub output_dir: String,

    /// Bypass the artifact cache for this build (defaults to `false`).
    ///
    /// The build still runs and, unless caching is disabled at the instance
    /// level (`cacheEnabled: false`), still warms the cache.
    pub no_cache: Option<bool>,

    /// Approve building this exact commit of a fork PR, or of an untrusted
    /// local repository (`repoPath`): the full SHA (40 or 64 hex digits) a
    /// `ForkNotApproved` or `LocalRepoNotTrusted` rejection gives as
    /// `err.commit`. Passed through unchecked: anything else (a prefix, an
    /// older push, a moved `HEAD`) never matches, so a fork PR then rejects
    /// with `ForkApprovalStale` and a local repository, trusted or not,
    /// with `LocalApprovalStale`. Ignored for code of the project
    /// repository's owner (its own PRs, and forks it owns: those need no
    /// approval). Not with `trustFork: true` (`InvalidArg`). `null` is
    /// absent (as `err.commit` of an unknown commit).
    pub approved_fork_commit: Option<Either<String, Null>>,

    /// Approve building a fork PR not owned by the project repository's
    /// owner, or an untrusted local repository
    /// (`repoPath`), whatever its commit (scripts and CI that opted in;
    /// defaults to `false`). Its build scripts run on this machine with
    /// the user's permissions, without the credential variables (GitHub,
    /// npm and Composer tokens, the SSH agent). Not with
    /// `approvedForkCommit` (`InvalidArg`). `null` is absent.
    pub trust_fork: Option<Either<bool, Null>>,

    /// Build from this local git repository instead of the project's
    /// GitHub repository: an absolute path (`InvalidArg` otherwise) to a
    /// directory inside it (its work-tree root is used). `gitRef` is
    /// resolved there (`branch:`/`tag:`/`commit:` prefixes, or a bare
    /// name, `HEAD`, `HEAD~2`, `origin/x`, a SHA; no `pr:`/`release:`).
    /// Never cached (`noCache` is irrelevant). A repository whose `origin`
    /// is not a GitHub repository of the project repository's owner (any
    /// of its repositories is trusted), or whose branch at the built
    /// commit tracks a PR or a foreign remote, rejects with
    /// `LocalRepoNotTrusted` (`err.repoPath`, `err.origin`, `err.reason`:
    /// `'noOrigin' | 'foreignOrigin' | 'pullRequestCheckout' |
    /// 'foreignTracking'`, `err.commit`) unless `approvedForkCommit` or
    /// `trustFork` approves it. An unusable path (not a directory, not in
    /// a git work tree, a bare repository, …) rejects with `InvalidArg`.
    /// `null` is absent.
    pub repo_path: Option<Either<String, Null>>,

    /// With `repoPath`, add the repository's staged, unstaged and untracked
    /// (not ignored) changes on top of `HEAD` (defaults to `false`);
    /// `gitRef` must then resolve to `HEAD`'s commit. Files named
    /// `*-licensed-*.zip` or `.apvm-licensed-*.tmp` hold a license key and
    /// are left out, a committed one is built as committed (a `warning`
    /// event). `true` without `repoPath` rejects with `InvalidArg`. `null`
    /// is absent.
    pub include_uncommitted: Option<Either<bool, Null>>,

    /// Build `gitRef` from this other github.com repository instead of the
    /// project's: `OWNER/REPO` (no URL or host; one trailing `.git` is
    /// dropped), e.g. a GitHub Security Advisory temporary private fork.
    /// `gitRef` (`pr:`, branch, tag, commit) is resolved there; a
    /// `release:` one rejects with `InvalidArg` (release assets are
    /// prebuilt, never built here), as do an invalid name, the project's
    /// own repository, and `repoPath` beside it. Never cached; the build is
    /// pinned to the resolved commit. A repository of another owner than
    /// the project repository's is untrusted: it rejects with
    /// `SourceRepoNotTrusted` (`err.repo`, `err.commit`) unless
    /// `approvedForkCommit` or `trustFork` approves it. The token is sent
    /// to git only for a private repository; a missing one (or one the
    /// token can't see) rejects with `InvalidArg`. `null` is absent.
    pub from_repo: Option<Either<String, Null>>,

    /// Put a stored license into the delivered zip: the license's name, such
    /// as `'reseller'`, never its key. Only for `wp-rocket`. Store one with
    /// the CLI, `apvm license add reseller`; it is read from the file in
    /// `APVM_LICENSES`, else `~/.apvm/licenses.json`.
    ///
    /// The zip is named `wp-rocket-<version>-licensed-<name>.zip` and holds
    /// the license's key: do not share it. The build is cached without the
    /// license. An unknown name, a stored key in another option, another
    /// project or an unusable license file rejects with `InvalidArg` before
    /// anything is built; the message never repeats an unknown name or that
    /// option's value. `null` is absent.
    pub license: Option<Either<String, Null>>,

    /// The longest time for the whole build, in **milliseconds**: a whole
    /// number from 1 to 86400000 (24 h); anything else rejects with
    /// `InvalidArg`. Defaults to 3600000 (1 h). It ends when the zips are
    /// delivered; a build that reaches it rejects with `BuildTimedOut`
    /// (`err.timeoutMs`, `err.step`: `null`). `null` is the default.
    ///
    /// Time spent waiting for another build of the same artifacts (phase
    /// `WaitForBuild`) counts. It takes at most a quarter of `timeoutMs`, or
    /// `stepTimeoutMs` if shorter (15 min by default); then the call builds in
    /// the time left. `noCache` never waits.
    pub timeout_ms: Option<Either<f64, Null>>,

    /// The longest time for each step (each lookup, the clone, the checkout,
    /// each tool install or build command, the downloads of a release; in a
    /// container also fetching the private libraries, making the image, and
    /// copying in and out), in **milliseconds**, with the range of `timeoutMs`.
    /// Defaults to 1800000 (30 min). A step that reaches it rejects with `BuildTimedOut`
    /// (`err.timeoutMs`, `err.step`: its name). `timeoutMs` still ends the
    /// whole build: raise both for a step that needs longer. `null` is the
    /// default.
    pub step_timeout_ms: Option<Either<f64, Null>>,

    /// Run the build commands in a throwaway container (Docker or Podman)
    /// instead of on this system: `true`, or `false` to build on this system
    /// whatever the instance's default (`ApvmConfig`'s `container`). `null` is
    /// absent: that default.
    ///
    /// Use it for code of others, when this system's PHP is not the lowest the
    /// plugin supports, and on Windows for every plugin: builds directly on it
    /// are little tested in real use, `imagify` is built no other way there and
    /// `wp-rocket` is packaged in a way of its own.
    ///
    /// - **What it protects:** the scripts cannot read this machine's files,
    ///   environment and keys, nor apvm's token, licenses and cache. Nothing of
    ///   this machine is mounted, and only the sources of the built commit go
    ///   in, for `backwpup` also its three private libraries.
    /// - **What it does not:** they reach the internet, your network and
    ///   services on this machine (on macOS and Windows count on those that
    ///   listen only on `127.0.0.1` too), and can send the sources away. The zip holds
    ///   what they made. So code of others still needs `approvedForkCommit` or
    ///   `trustFork`.
    /// - **PHP:** always the lowest the plugin supports, from its main file at
    ///   the built commit (`output.container.php`).
    /// - **Disk:** the first build makes an image: about 90 MB to download, 370
    ///   MB while it is made, 210 MB kept (`container_image` event, with the
    ///   numbers). `cleanContainers()` removes it. Memory: 4 GiB at
    ///   most.
    ///
    /// Cached apart from builds on this system; a cached one needs no engine.
    /// For a release that is downloaded it changes nothing. Rejects with
    /// `ContainerUnavailable` without a usable engine or where apvm runs in a
    /// container itself, with `ContainerFailed` for what else can go wrong
    /// (`JsContainerError`): it never builds on this system instead.
    pub container: Option<Either<bool, Null>>,

    /// Not an option of a build: the engine is the instance's (`ApvmConfig`'s
    /// `containerEngine`). Any value but `null` rejects with `InvalidArg`,
    /// instead of using another engine. Typed `never`, so TypeScript refuses
    /// every value.
    #[napi(ts_type = "never")]
    pub container_engine: Option<Either<String, Null>>,

    /// Any `AbortSignal`: cancels the build when it aborts. The build's
    /// processes are killed, its temporary workspace is removed, and the promise rejects with
    /// `BuildCancelled`. An abort before the promise settles always does,
    /// even once the zips were delivered: ignore those in `outputDir`. One
    /// that already aborted rejects at once, starting nothing; a later abort
    /// changes nothing. `signal.reason` is not used (`AbortSignal.timeout()`
    /// is a `BuildCancelled` too: the build's own limit is `timeoutMs`). One
    /// signal can cancel many builds. Another object rejects with
    /// `InvalidArg`. `null` is absent.
    // Spelled out: the name `AbortSignal` does not compile for a TypeScript
    // caller with neither `@types/node` nor the DOM library.
    #[napi(
        ts_type = "{ readonly aborted: boolean, addEventListener(type: 'abort', listener: () => void, options?: { once?: boolean }): void, removeEventListener(type: 'abort', listener: () => void): void } | null"
    )]
    pub signal: Option<Either<Object<'a>, Null>>,
}

// =============================================================================
// Warm Options (Input Object)
// =============================================================================

/// Options for a cache-warm operation.
///
/// Pass this object to `Apvm.warmCache()`. Warming runs the **same pipeline**
/// as a build — resolve the ref, reuse whatever is already cached, and build or
/// download only what is missing — then stores everything into the cache (when
/// it is on and usable). The one difference is that it delivers **nothing** to
/// an output directory; its purpose is to prime the cache so a later `build()`
/// of the same reference is an instant hit.
///
/// It is therefore a deliberately smaller surface than [`BuildOptions`]:
///
/// - **no `outputDir`** — warming never writes artifacts anywhere but the cache;
/// - **no `noCache`** — warming *is* a cache operation, so bypassing the cache
///   would make it a no-op.
///
/// # Required Fields
///
/// - `project` — Project name (`"backwpup"`, `"wp-rocket"`, or `"imagify"`)
/// - `gitRef` — Reference to warm (same syntax as a build)
///
/// # TypeScript
///
/// ```typescript
/// // Warm WP Rocket's develop branch into the cache.
/// await apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop' });
///
/// // Warm a specific BackWPup version + variants, with progress.
/// await apvm.warmCache(
///   {
///     project: 'backwpup',
///     gitRef: 'pr:123',
///     version: '5.1.0',
///     variants: ['free', 'pro-en'],
///   },
///   (err, event) => {
///     if (err || !event) return;
///     console.log(event.type, event.message);
///   },
/// );
/// ```
// Never sent to JavaScript, and a `signal` cannot be.
#[napi(object, object_to_js = false)]
pub struct WarmOptions<'a> {
    /// The project to warm.
    ///
    /// Must be a registered project name: `"backwpup"`, `"wp-rocket"`, or
    /// `"imagify"`. Call `listProjects()` for the authoritative list.
    pub project: String,

    /// Git reference to warm.
    ///
    /// Accepts exactly the same syntax as [`BuildOptions::git_ref`] — automatic
    /// detection or explicit `pr:`/`branch:`/`tag:`/`commit:`/`release:`
    /// prefixes, including the `latest`/`previous` keywords.
    pub git_ref: String,

    /// Version to warm.
    ///
    /// - **BackWPup**: Optional — defaults to `9.99.99` (a development
    ///   version) when omitted
    /// - **WP Rocket / Imagify**: Optional, auto-detected from source if omitted
    ///
    /// Warming always pins this version exactly (there is no lenient fallback):
    /// warming `"5.1.0"` never caches another version instead. Only a release
    /// download ignores it: the release's own version is used.
    pub version: Option<String>,

    /// Specific variants to warm.
    ///
    /// When `null` or omitted, the builder's default variants are warmed.
    ///
    /// - **BackWPup**: Supports `["free", "pro-de", "pro-en"]`
    /// - **WP Rocket / Imagify**: Have no variants (this field is ignored)
    pub variants: Option<Vec<String>>,

    /// Approve building this exact commit of an untrusted fork PR: the full SHA (40
    /// or 64 hex digits) a `ForkNotApproved` rejection gives as
    /// `err.commit`. Passed through unchecked: anything else (a prefix, an
    /// older push) never matches, so a fork PR then rejects with
    /// `ForkApprovalStale`. Ignored for code of the project repository's
    /// owner. Not with `trustFork: true` (`InvalidArg`). `null` is absent
    /// (as `err.commit` of an unknown commit). Kept like `BuildOptions`'
    /// for compatibility, but a warm of a fork PR not owned by the project
    /// repository's owner is refused before any approval is checked
    /// (`GenericFailure`: such builds are never cached, so there is
    /// nothing to warm); one of the owner warms like a same-repo PR.
    pub approved_fork_commit: Option<Either<String, Null>>,

    /// Approve building a fork PR whatever its commit (defaults to
    /// `false`). Not with `approvedForkCommit` (`InvalidArg`). `null` is
    /// absent. Kept like `BuildOptions`' for compatibility, but a warm of a
    /// fork PR not owned by the project repository's owner is refused
    /// before any approval is checked (`GenericFailure`: such builds are
    /// never cached, so there is nothing to warm).
    pub trust_fork: Option<Either<bool, Null>>,

    /// Not a warm option: a build from another GitHub repository is never
    /// cached, so there is nothing to warm. Any value but `null` rejects
    /// with `InvalidArg` (instead of warming the project's repository).
    /// Typed `never`, so TypeScript refuses every value; `null` is
    /// accepted at runtime only (as absent).
    #[napi(ts_type = "never")]
    pub from_repo: Option<Either<String, Null>>,

    /// Not a warm option: a license goes only into a delivered zip, never
    /// into the cache. Any value but `null` rejects with `InvalidArg`.
    /// Typed `never`, as `fromRepo`.
    #[napi(ts_type = "never")]
    pub license: Option<Either<String, Null>>,

    /// The longest time for the whole warm, in **milliseconds**, as
    /// `BuildOptions`' (default 3600000, 1 h; waiting for another build
    /// counts). Unlike there, writing to the cache counts too. `null` is the
    /// default.
    pub timeout_ms: Option<Either<f64, Null>>,

    /// The longest time for each step, in **milliseconds**, as
    /// `BuildOptions`' (default 1800000, 30 min); writing to the cache is
    /// one more step. `null` is the default.
    pub step_timeout_ms: Option<Either<f64, Null>>,

    /// Warm with a build in a container, as `BuildOptions`' `container`. Only
    /// builds with the same choice are served from it. `null` is absent.
    pub container: Option<Either<bool, Null>>,

    /// Not an option of a warm: the engine is the instance's (`ApvmConfig`'s
    /// `containerEngine`). Any value but `null` rejects with `InvalidArg`,
    /// instead of using another engine. Typed `never`, as `fromRepo`.
    #[napi(ts_type = "never")]
    pub container_engine: Option<Either<String, Null>>,

    /// Any `AbortSignal`: cancels the warm when it aborts, as `BuildOptions`'. A cache write
    /// under way ends on its own: what it stored is complete, or absent.
    /// `null` is absent.
    // Spelled out: the name `AbortSignal` does not compile for a TypeScript
    // caller with neither `@types/node` nor the DOM library.
    #[napi(
        ts_type = "{ readonly aborted: boolean, addEventListener(type: 'abort', listener: () => void, options?: { once?: boolean }): void, removeEventListener(type: 'abort', listener: () => void): void } | null"
    )]
    pub signal: Option<Either<Object<'a>, Null>>,
}

/// The value of an option that may be `null`: `null` and absent are both
/// `None` (a plain `Option` field throws on `null`).
///
/// # Arguments
///
/// * `value` - The option as napi read it
pub(crate) fn given<T>(value: Option<Either<T, Null>>) -> Option<T> {
    match value {
        Some(Either::A(value)) => Some(value),
        Some(Either::B(Null)) | None => None,
    }
}

/// The longest time a limit option ([`LimitNames`]) takes, in milliseconds:
/// 24 h, as good as none (the CLI's `--timeout`, which counts seconds, takes
/// the same).
pub(crate) const MAX_LIMIT_MS: u32 = 24 * 60 * 60 * 1000;

/// What a method calls its two time limit options, for messages.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LimitNames {
    /// The limit of the whole build.
    pub build: &'static str,
    /// The limit of each step.
    pub step: &'static str,
}

/// The limit options of `build()` and `warmCache()`.
pub(crate) const BUILD_LIMITS: LimitNames = LimitNames {
    build: "timeoutMs",
    step: "stepTimeoutMs",
};

/// The limit options of `installBuild()`: they limit its build only, so
/// their names say so.
pub(crate) const INSTALL_LIMITS: LimitNames = LimitNames {
    build: "buildTimeoutMs",
    step: "buildStepTimeoutMs",
};

/// The time limits a call's `timeoutMs` and `stepTimeoutMs` ask for
/// ([`named_limits`] with [`BUILD_LIMITS`]).
///
/// # Arguments
///
/// * `timeout_ms` - `timeoutMs`
/// * `step_timeout_ms` - `stepTimeoutMs`
///
/// # Errors
///
/// A message (an `InvalidArg` rejection) naming the first option that is not
/// a whole number from 1 to [`MAX_LIMIT_MS`].
pub(crate) fn build_limits(
    timeout_ms: Option<Either<f64, Null>>,
    step_timeout_ms: Option<Either<f64, Null>>,
) -> Result<apvm_core::BuildLimits, String> {
    named_limits(&BUILD_LIMITS, timeout_ms, step_timeout_ms)
}

/// The time limits a call's two options ask for, each the default when absent
/// or `null`.
///
/// They are read as `f64`, not as an integer type, whose conversion from a JS
/// number silently wraps or cuts what it cannot hold.
///
/// # Arguments
///
/// * `names` - The options' names, for the message
/// * `build` - The limit of the whole build, in milliseconds
/// * `step` - The limit of each step, in milliseconds
///
/// # Errors
///
/// A message naming the first option that is not a whole number from 1 to
/// [`MAX_LIMIT_MS`].
pub(crate) fn named_limits(
    names: &LimitNames,
    build: Option<Either<f64, Null>>,
    step: Option<Either<f64, Null>>,
) -> Result<apvm_core::BuildLimits, String> {
    let defaults = apvm_core::BuildLimits::default();
    Ok(apvm_core::BuildLimits {
        build: limit(build, names.build)?.or(defaults.build),
        step: limit(step, names.step)?.or(defaults.step),
    })
}

/// One time limit option; `None` when absent or `null`.
///
/// # Arguments
///
/// * `value` - The option as napi read it
/// * `name` - Its name, for the message
///
/// # Errors
///
/// A message when it is not a whole number from 1 to [`MAX_LIMIT_MS`].
fn limit(value: Option<Either<f64, Null>>, name: &str) -> Result<Option<Duration>, String> {
    let Some(number) = given(value) else {
        return Ok(None);
    };
    whole_number(number, MAX_LIMIT_MS)
        .filter(|millis| *millis > 0)
        .map(|millis| Some(Duration::from_millis(millis.into())))
        .ok_or_else(|| {
            format!(
                "`{name}` must be a whole number of milliseconds from 1 to {MAX_LIMIT_MS} \
                 (24 h), got {}",
                js_number(number)
            )
        })
}

/// The core approval a call's `approvedForkCommit` and `trustFork` ask for
/// (fork PRs need one: a `ForkNotApproved` rejection names the commit).
///
/// Pure, so the mapping is unit-tested. The commit is passed through
/// unchecked: the core matches it against the full head SHA only.
///
/// # Arguments
///
/// * `approved_commit` - `approvedForkCommit`
/// * `trust_fork` - `trustFork`
///
/// # Returns
///
/// [`ForkApproval::Commit`](apvm_core::ForkApproval::Commit) for a commit,
/// [`ForkApproval::Any`](apvm_core::ForkApproval::Any) for
/// `trustFork: true`, else [`ForkApproval::Deny`](apvm_core::ForkApproval::Deny).
///
/// # Errors
///
/// A message (an `InvalidArg` rejection) when both approve.
pub(crate) fn fork_approval(
    approved_commit: Option<String>,
    trust_fork: Option<bool>,
) -> Result<apvm_core::ForkApproval, String> {
    match (approved_commit, trust_fork.unwrap_or(false)) {
        (Some(_), true) => Err(BOTH_APPROVALS.to_string()),
        (Some(commit), false) => Ok(apvm_core::ForkApproval::Commit(commit)),
        (None, true) => Ok(apvm_core::ForkApproval::Any),
        (None, false) => Ok(apvm_core::ForkApproval::Deny),
    }
}

/// The local repository a call's `repoPath` and `includeUncommitted` ask
/// to build from.
///
/// Pure, so the validation is unit-tested. `repoPath` must be absolute by
/// [`Path::is_absolute`](std::path::Path::is_absolute) on this platform
/// (`C:\x` on Windows, `/x` elsewhere): a relative one would resolve
/// against the Node process's current directory, which a library caller
/// rarely means.
///
/// # Arguments
///
/// * `repo_path` - `repoPath`
/// * `include_uncommitted` - `includeUncommitted`
///
/// # Returns
///
/// The core source for a `repoPath`, `None` without one.
///
/// # Errors
///
/// A message (an `InvalidArg` rejection) for a relative `repoPath`, or
/// `includeUncommitted: true` without `repoPath`. Neither names the path:
/// it is the caller's own, and raw text is never put in a message.
pub(crate) fn local_source(
    repo_path: Option<String>,
    include_uncommitted: Option<bool>,
) -> Result<Option<apvm_core::LocalSource>, String> {
    let uncommitted = include_uncommitted.unwrap_or(false);
    let Some(path) = repo_path else {
        return if uncommitted {
            Err(UNCOMMITTED_WITHOUT_REPO.to_string())
        } else {
            Ok(None)
        };
    };
    if !std::path::Path::new(&path).is_absolute() {
        return Err(RELATIVE_REPO_PATH.to_string());
    }
    Ok(Some(
        apvm_core::LocalSource::new(path).uncommitted(uncommitted),
    ))
}

/// The other GitHub repository a call's `fromRepo` asks to build from.
///
/// Pure, so the validation is unit-tested. Checked in this order: the name
/// ([`GitHubRepo::parse`](apvm_core::git::GitHubRepo::parse): strict
/// `OWNER/REPO`, its refusal cut and escaped), one source per build (not
/// with `repoPath`), then no release reference
/// ([`apvm_core::is_release_ref`]: release assets of another repository
/// are prebuilt binaries no build gate sees). The core refuses the last
/// two again; refusing here rejects before any site is reached.
///
/// # Arguments
///
/// * `from_repo` - `fromRepo` (`None`: absent or `null`)
/// * `git_ref` - `gitRef`, as typed
/// * `has_repo_path` - Whether `repoPath` is given
///
/// # Returns
///
/// The parsed repository, `None` without `fromRepo`.
///
/// # Errors
///
/// A message (an `InvalidArg` rejection) for an invalid name, `repoPath`
/// beside it, or a `release:` `gitRef`. Neither of the last two echoes the
/// caller's values.
pub(crate) fn source_repo(
    from_repo: Option<String>,
    git_ref: &str,
    has_repo_path: bool,
) -> Result<Option<apvm_core::git::GitHubRepo>, String> {
    let Some(input) = from_repo else {
        return Ok(None);
    };
    let repo =
        apvm_core::git::GitHubRepo::parse(&input).map_err(|err| format!("`fromRepo`: {err}"))?;
    if has_repo_path {
        return Err(FROM_REPO_WITH_REPO_PATH.to_string());
    }
    if apvm_core::is_release_ref(git_ref) {
        return Err(FROM_REPO_RELEASE.to_string());
    }
    Ok(Some(repo))
}

/// The build sources a call asks for: the local repository and the other
/// GitHub repository, as `build()` and `installBuild()` both read them.
///
/// Pure. `fromRepo` is checked first ([`source_repo`]: name, then not with
/// a given `repoPath`, then no release), and only then `repoPath` itself
/// ([`local_source`]): the two never combine, whatever the path, so the
/// conflict is reported before the path's own checks, the same on every
/// platform (what is absolute differs between them).
///
/// # Arguments
///
/// * `repo_path` - `repoPath` (`None`: absent or `null`)
/// * `include_uncommitted` - `includeUncommitted`
/// * `from_repo` - `fromRepo` (`None`: absent or `null`)
/// * `git_ref` - `gitRef`, as typed
///
/// # Returns
///
/// The local source and the other repository; at most one is `Some`.
///
/// # Errors
///
/// The refusal of [`source_repo`], else of [`local_source`].
pub(crate) fn build_sources(
    repo_path: Option<String>,
    include_uncommitted: Option<bool>,
    from_repo: Option<String>,
    git_ref: &str,
) -> Result<BuildSources, String> {
    let other = source_repo(from_repo, git_ref, repo_path.is_some())?;
    let local = local_source(repo_path, include_uncommitted)?;
    Ok((local, other))
}

/// What [`build_sources`] returns: the local repository, the other GitHub
/// repository.
pub(crate) type BuildSources = (
    Option<apvm_core::LocalSource>,
    Option<apvm_core::git::GitHubRepo>,
);

/// Why `fromRepo` beside `repoPath` is refused.
const FROM_REPO_WITH_REPO_PATH: &str = "`fromRepo` and `repoPath` cannot be combined: a build \
     takes one source, a local repository or another GitHub repository";

/// Why a `release:` `gitRef` with `fromRepo` is refused.
const FROM_REPO_RELEASE: &str = "`fromRepo` can't build a `release:` `gitRef`: release assets \
     are prebuilt, never built here; build a branch, tag, commit or PR of that repository \
     instead";

/// Why `warmCache()` refuses `fromRepo`.
pub(crate) const FROM_REPO_WARM: &str = "`fromRepo` is not a `warmCache()` option: builds \
     from another GitHub repository are never cached, so there is nothing to warm";

/// Why `warmCache()` refuses `license`.
pub(crate) const LICENSE_WARM: &str = "`license` is not a `warmCache()` option: a license goes \
     only into a delivered zip, and warming the cache delivers none";

/// Why a relative (or empty) `repoPath` is refused.
const RELATIVE_REPO_PATH: &str = "`repoPath` must be an absolute path to a directory inside a \
     local git repository";

/// Why `includeUncommitted: true` without `repoPath` is refused.
const UNCOMMITTED_WITHOUT_REPO: &str = "`includeUncommitted: true` requires `repoPath`: \
     uncommitted changes come from a local repository";

/// Why a call with both fork approvals is refused.
const BOTH_APPROVALS: &str = "`approvedForkCommit` and `trustFork: true` cannot be combined: pass \
     `approvedForkCommit` to approve one commit of a fork PR, or `trustFork: true` to approve any";

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use apvm_core::build::progress::OutputStream;
    use apvm_core::build::{BuildResult, ProducedArtifact};
    use apvm_core::{
        ArtifactOrigin, BuildEvent, BuildOutput, BuildPhase, BuildStep, RefSource, ResolvedRef,
        VersionOverride,
    };

    use super::*;

    /// The limits of these two options.
    fn limits(timeout: f64, step: f64) -> Result<apvm_core::BuildLimits, String> {
        build_limits(Some(Either::A(timeout)), Some(Either::A(step)))
    }

    #[test]
    fn limits_are_whole_milliseconds_up_to_a_day() {
        for (millis, limit) in [
            (1.0, Duration::from_millis(1)),
            (1_500.0, Duration::from_millis(1_500)),
            (86_400_000.0, Duration::from_secs(24 * 60 * 60)),
        ] {
            // A step limit above the build's is fine.
            let given = limits(1.0, millis).unwrap();
            assert_eq!(given.build, Some(Duration::from_millis(1)));
            assert_eq!(given.step, Some(limit));
            assert_eq!(limits(millis, 1.0).unwrap().build, Some(limit));
        }
    }

    #[test]
    fn an_absent_or_null_limit_is_its_default() {
        let defaults = apvm_core::BuildLimits::default();
        let null = || Some(Either::B(Null));
        assert_eq!(build_limits(None, None), Ok(defaults));
        assert_eq!(build_limits(null(), null()), Ok(defaults));
        // Each on its own.
        let build = build_limits(Some(Either::A(7.0)), null()).unwrap();
        assert_eq!(build.build, Some(Duration::from_millis(7)));
        assert_eq!(build.step, defaults.step);
        let step = build_limits(None, Some(Either::A(7.0))).unwrap();
        assert_eq!(step.build, defaults.build);
        assert_eq!(step.step, Some(Duration::from_millis(7)));
    }

    #[test]
    fn a_limit_out_of_range_is_refused_never_wrapped() {
        for (value, shown) in [
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (0.0, "0"),
            (-0.0, "-0"),
            (-1.0, "-1"),
            (0.5, "0.5"),
            (1.5, "1.5"),
            (86_400_001.0, "86400001"),
            // As an integer type these would wrap to 1.
            (4_294_967_297.0, "4294967297"),
            (18_446_744_073_709_551_616.0, "18446744073709552000"),
        ] {
            let refused = |name: &str| {
                Err(format!(
                    "`{name}` must be a whole number of milliseconds from 1 to 86400000 \
                     (24 h), got {shown}"
                ))
            };
            assert_eq!(limits(value, 1.0), refused("timeoutMs"));
            assert_eq!(limits(1.0, value), refused("stepTimeoutMs"));
        }
    }

    #[test]
    fn fork_approval_maps_each_option_alone() {
        let sha = "c".repeat(40);
        assert_eq!(fork_approval(None, None), Ok(apvm_core::ForkApproval::Deny));
        assert_eq!(
            fork_approval(None, Some(false)),
            Ok(apvm_core::ForkApproval::Deny)
        );
        assert_eq!(
            fork_approval(None, Some(true)),
            Ok(apvm_core::ForkApproval::Any)
        );
        assert_eq!(
            fork_approval(Some(sha.clone()), None),
            Ok(apvm_core::ForkApproval::Commit(sha.clone()))
        );
        assert_eq!(
            fork_approval(Some(sha.clone()), Some(false)),
            Ok(apvm_core::ForkApproval::Commit(sha))
        );
    }

    #[test]
    fn fork_approval_passes_any_commit_through() {
        // The core matches the full SHA only: a prefix or junk is stale
        // there, never refused here.
        for commit in ["", "abc1234", "not a sha"] {
            assert_eq!(
                fork_approval(Some(commit.to_string()), None),
                Ok(apvm_core::ForkApproval::Commit(commit.to_string()))
            );
        }
    }

    #[test]
    fn null_options_are_absent() {
        assert_eq!(given::<bool>(None), None);
        assert_eq!(given::<bool>(Some(Either::B(Null))), None);
        assert_eq!(given(Some(Either::A(true))), Some(true));
        assert_eq!(
            given(Some(Either::A("c".to_string()))),
            Some("c".to_string())
        );
    }

    #[test]
    fn fork_approval_refuses_both_approvals() {
        let both = fork_approval(Some("c".repeat(40)), Some(true));
        assert_eq!(both, Err(BOTH_APPROVALS.to_string()));
        let message = BOTH_APPROVALS;
        assert!(message.contains("approvedForkCommit") && message.contains("trustFork: true"));
    }

    /// An absolute path on this platform.
    const ABS: &str = if cfg!(windows) {
        "C:\\src\\repo"
    } else {
        "/src/repo"
    };

    #[test]
    fn local_source_maps_repo_path_and_uncommitted() {
        assert_eq!(local_source(None, None), Ok(None));
        assert_eq!(local_source(None, Some(false)), Ok(None));
        assert_eq!(
            local_source(Some(ABS.to_string()), None),
            Ok(Some(apvm_core::LocalSource::new(ABS)))
        );
        assert_eq!(
            local_source(Some(ABS.to_string()), Some(false)),
            Ok(Some(apvm_core::LocalSource::new(ABS)))
        );
        assert_eq!(
            local_source(Some(ABS.to_string()), Some(true)),
            Ok(Some(apvm_core::LocalSource::new(ABS).uncommitted(true)))
        );
    }

    #[test]
    fn local_source_refuses_relative_paths() {
        // `/x` has no drive on Windows, so it is relative there too.
        let mut relative = vec!["", ".", "repo", "./repo", "../repo", "repo/sub"];
        if cfg!(windows) {
            relative.extend(["/repo", "\\repo", "C:repo"]);
        }
        for path in relative {
            for uncommitted in [None, Some(false), Some(true)] {
                assert_eq!(
                    local_source(Some(path.to_string()), uncommitted),
                    Err(RELATIVE_REPO_PATH.to_string()),
                    "{path:?}"
                );
            }
        }
        assert!(RELATIVE_REPO_PATH.contains("`repoPath` must be an absolute path"));
    }

    #[test]
    fn local_source_accepts_platform_absolute_paths() {
        let absolute: &[&str] = if cfg!(windows) {
            &["C:\\x", "C:/x", "\\\\server\\share\\x"]
        } else {
            &["/", "/x", "/x/../y"]
        };
        for path in absolute {
            assert_eq!(
                local_source(Some((*path).to_string()), Some(true)),
                Ok(Some(apvm_core::LocalSource::new(*path).uncommitted(true))),
                "{path:?}"
            );
        }
    }

    #[test]
    fn local_source_refuses_uncommitted_without_a_repo() {
        assert_eq!(
            local_source(None, Some(true)),
            Err(UNCOMMITTED_WITHOUT_REPO.to_string())
        );
        assert!(
            UNCOMMITTED_WITHOUT_REPO.contains("`includeUncommitted: true` requires `repoPath`")
        );
    }

    /// `source_repo` of `from_repo` for `git_ref`, no `repoPath`.
    fn source(from_repo: &str, git_ref: &str) -> Result<Option<String>, String> {
        source_repo(Some(from_repo.to_string()), git_ref, false)
            .map(|repo| repo.map(|repo| repo.full_name()))
    }

    #[test]
    fn source_repo_parses_owner_slash_repo() {
        assert_eq!(source_repo(None, "pr:1", false), Ok(None));
        // Absent with `repoPath`, or with a release: nothing to refuse.
        assert_eq!(source_repo(None, "release:latest", true), Ok(None));
        assert_eq!(source("o/r", "pr:7"), Ok(Some("o/r".to_string())));
        // One trailing `.git` dropped, case kept.
        assert_eq!(
            source("Some-Owner/Re.po_x.git", "branch:develop"),
            Ok(Some("Some-Owner/Re.po_x".to_string()))
        );
        // A tag, a commit, a bare name or number are built there.
        for git_ref in ["tag:v1", "commit:abc1234", "develop", "123", "releases/x"] {
            assert!(source("o/r", git_ref).is_ok(), "{git_ref}");
        }
    }

    #[test]
    fn source_repo_refuses_an_invalid_name_escaped() {
        for input in [
            "",
            "o",
            "o/r/x",
            "https://github.com/o/r",
            "github.com/o/r",
            "-o/r",
            "o/.",
            "o/..",
            " o/r",
            "o/r\u{1b}[31m",
        ] {
            let err = source(input, "pr:1").expect_err(input);
            assert!(err.starts_with("`fromRepo`: Invalid repository '"), "{err}");
            assert!(!err.contains('\u{1b}'), "{err}");
        }
    }

    #[test]
    fn source_repo_refuses_a_local_repository_beside_it() {
        assert_eq!(
            source_repo(Some("o/r".to_string()), "HEAD", true),
            Err(FROM_REPO_WITH_REPO_PATH.to_string())
        );
        // The name is checked first: an invalid one says so.
        let err = source_repo(Some("bad".to_string()), "HEAD", true).unwrap_err();
        assert!(err.starts_with("`fromRepo`: Invalid repository"), "{err}");
    }

    /// `build_sources` with `includeUncommitted` absent.
    fn sources(
        repo_path: Option<&str>,
        from_repo: Option<&str>,
        git_ref: &str,
    ) -> Result<BuildSources, String> {
        build_sources(
            repo_path.map(str::to_string),
            None,
            from_repo.map(str::to_string),
            git_ref,
        )
    }

    #[test]
    fn build_sources_maps_each_source_alone() {
        assert_eq!(sources(None, None, "pr:1"), Ok((None, None)));
        assert_eq!(
            sources(Some(ABS), None, "HEAD"),
            Ok((Some(apvm_core::LocalSource::new(ABS)), None))
        );
        assert_eq!(
            build_sources(Some(ABS.to_string()), Some(true), None, "HEAD"),
            Ok((
                Some(apvm_core::LocalSource::new(ABS).uncommitted(true)),
                None
            ))
        );
        assert_eq!(
            sources(None, Some("o/r"), "pr:1"),
            Ok((None, apvm_core::git::GitHubRepo::parse("o/r").ok()))
        );
    }

    #[test]
    fn build_sources_reports_the_conflict_before_the_path() {
        // Relative on every platform: the conflict wins whatever the path.
        for path in ["", "repo", "./repo", ABS] {
            assert_eq!(
                sources(Some(path), Some("o/r"), "pr:1"),
                Err(FROM_REPO_WITH_REPO_PATH.to_string()),
                "{path:?}"
            );
        }
        // The conflict wins over a release reference too.
        assert_eq!(
            sources(Some("repo"), Some("o/r"), "release:latest"),
            Err(FROM_REPO_WITH_REPO_PATH.to_string())
        );
        // An invalid name is reported first.
        let err = sources(Some("repo"), Some("bad"), "pr:1").unwrap_err();
        assert!(err.starts_with("`fromRepo`: Invalid repository"), "{err}");
    }

    #[test]
    fn build_sources_checks_each_source_s_own_rules() {
        assert_eq!(
            sources(Some("repo"), None, "HEAD"),
            Err(RELATIVE_REPO_PATH.to_string())
        );
        assert_eq!(
            build_sources(None, Some(true), Some("o/r".to_string()), "pr:1"),
            Err(UNCOMMITTED_WITHOUT_REPO.to_string())
        );
        assert_eq!(
            sources(None, Some("o/r"), "release:latest"),
            Err(FROM_REPO_RELEASE.to_string())
        );
    }

    #[test]
    fn source_repo_refuses_a_release_without_echoing_it() {
        for git_ref in [
            "release:latest-stable",
            "release:5.6.8",
            "RELEASE:latest",
            " release:x",
            "release:secret-tag",
        ] {
            assert_eq!(
                source("o/r", git_ref),
                Err(FROM_REPO_RELEASE.to_string()),
                "{git_ref}"
            );
        }
        assert!(!FROM_REPO_RELEASE.contains("secret-tag"));
        assert!(FROM_REPO_RELEASE.contains("`release:`"));
    }

    #[test]
    fn build_output_names_its_other_repository_or_null() {
        let registry = JsBuildOutput::from(output(branch_ref(), Vec::new()));
        assert!(matches!(registry.from_repo, Either::B(Null)));
        let mut other = output(branch_ref(), Vec::new());
        other.from_repo = Some("Owner/Repo".to_string());
        let js = JsBuildOutput::from(other);
        assert!(matches!(js.from_repo, Either::A(ref name) if name == "Owner/Repo"));
    }

    #[test]
    fn local_origins_keep_the_root_and_the_uncommitted_flag() {
        for uncommitted in [false, true] {
            let origin = JsLocalOrigin::from(&apvm_core::LocalOrigin {
                repo_dir: PathBuf::from(ABS),
                uncommitted,
            });
            assert_eq!(
                (origin.repo_path.as_str(), origin.uncommitted),
                (ABS, uncommitted)
            );
        }
    }

    #[test]
    fn build_output_carries_its_local_origin() {
        let registry = JsBuildOutput::from(output(branch_ref(), Vec::new()));
        assert!(registry.local.is_none());
        let mut local = output(branch_ref(), Vec::new());
        local.local = Some(apvm_core::LocalOrigin {
            repo_dir: PathBuf::from(ABS),
            uncommitted: true,
        });
        let js = JsBuildOutput::from(local).local.expect("a local origin");
        assert_eq!((js.repo_path.as_str(), js.uncommitted), (ABS, true));
    }

    /// A resolved branch ref at commit `abc1234…`.
    fn branch_ref() -> ResolvedRef {
        ResolvedRef {
            input: "branch:develop".to_string(),
            source: RefSource::Branch("develop".to_string()),
            git_ref: "develop".to_string(),
            commit_sha: Some("abc1234def".to_string()),
            fork: None,
        }
    }

    /// An artifact of `size` bytes with `origin`.
    fn artifact(variant: Option<&str>, size: u64, origin: ArtifactOrigin) -> ProducedArtifact {
        ProducedArtifact::new(
            variant.map(str::to_string),
            PathBuf::from(format!("/out/{size}.zip")),
            format!("{size}.zip"),
            size,
        )
        .with_origin(origin)
    }

    /// A build output for `resolved` holding `artifacts`.
    fn output(resolved: ResolvedRef, artifacts: Vec<ProducedArtifact>) -> BuildOutput {
        BuildOutput {
            result: BuildResult::new(
                artifacts,
                PathBuf::from("/out"),
                "3.17.0".to_string(),
                vec!["free".to_string()],
            ),
            resolved_ref: resolved,
            commit: "abc1234def".to_string(),
            commit_short: "abc1234".to_string(),
            branch: "develop".to_string(),
            version_override: None,
            local: None,
            from_repo: None,
            license: None,
            container: None,
        }
    }

    /// Whether every optional payload field of `event` is unset — the
    /// fields a JS consumer sees as absent.
    fn payload_is_empty(event: &JsBuildEvent) -> bool {
        event.phase.is_none()
            && event.message.is_none()
            && event.step.is_none()
            && event.stream.is_none()
            && event.line.is_none()
            && event.artifacts.is_none()
            && event.reason.is_none()
            && event.resolved_ref.is_none()
            && event.image.is_none()
    }

    #[test]
    fn every_build_phase_maps_to_its_namesake() {
        // A swapped arm, or a phase left to the `_` arm, would hand JS
        // consumers the wrong phase. The compiler reports neither.
        for phase in BuildPhase::ALL {
            let js = JsBuildPhase::from(*phase);
            assert_eq!(format!("{js:?}"), format!("{phase:?}"));
        }
    }

    #[test]
    fn output_streams_map_to_their_namesakes() {
        assert!(matches!(
            JsOutputStream::from(OutputStream::Stdout),
            JsOutputStream::Stdout
        ));
        assert!(matches!(
            JsOutputStream::from(OutputStream::Stderr),
            JsOutputStream::Stderr
        ));
    }

    #[test]
    fn ref_sources_use_the_documented_type_strings() {
        // `type` is a documented discriminant JS code switches on.
        let cases = [
            (RefSource::PullRequest(42), "pull_request", "42", "PR #42"),
            (
                RefSource::Branch("dev".into()),
                "branch",
                "dev",
                "branch 'dev'",
            ),
            (RefSource::Tag("v1".into()), "tag", "v1", "tag 'v1'"),
            (
                RefSource::Commit("abcdef123456".into()),
                "commit",
                "abcdef123456",
                "commit abcdef1",
            ),
            (
                RefSource::Release("v2".into()),
                "release",
                "v2",
                "release 'v2'",
            ),
        ];
        for (source, kind, value, description) in cases {
            let js = JsRefSource::from(&source);
            assert_eq!(
                (js.kind.as_str(), js.value.as_str(), js.description.as_str()),
                (kind, value, description)
            );
        }
    }

    #[test]
    fn resolved_refs_keep_every_field() {
        let js = JsResolvedRef::from(&branch_ref());
        assert_eq!(js.input, "branch:develop");
        assert_eq!(js.source.kind, "branch");
        assert_eq!(js.git_ref, "develop");
        assert_eq!(js.commit_sha.as_deref(), Some("abc1234def"));
    }

    #[test]
    fn artifacts_report_origin_strings_and_sizes() {
        for (origin, name) in [
            (ArtifactOrigin::Built, "built"),
            (ArtifactOrigin::Cache, "cache"),
            (ArtifactOrigin::Downloaded, "downloaded"),
        ] {
            let js = JsProducedArtifact::from(&artifact(Some("pro"), 7, origin));
            assert_eq!(js.origin, name);
            assert_eq!(js.variant_id.as_deref(), Some("pro"));
            assert_eq!(js.path, "/out/7.zip");
            assert_eq!(js.filename, "7.zip");
            assert_eq!(js.size, 7.0);
        }
    }

    #[test]
    fn build_results_carry_totals_computed_from_the_artifacts() {
        let result = BuildResult::new(
            vec![
                artifact(None, 3, ArtifactOrigin::Built),
                artifact(None, 4, ArtifactOrigin::Built),
            ],
            PathBuf::from("/out"),
            "1.0".to_string(),
            vec!["free".to_string(), "pro".to_string()],
        );
        let js = JsBuildResult::from(&result);
        assert_eq!((js.artifact_count, js.total_size), (2, 7.0));
        assert_eq!(js.artifacts.len(), 2);
        assert_eq!(js.build_dir, "/out");
        assert_eq!(js.version, "1.0");
        assert_eq!(js.variants_built, ["free", "pro"]);
    }

    #[test]
    fn build_output_is_from_cache_only_when_every_artifact_is() {
        let all_cached = output(
            branch_ref(),
            vec![
                artifact(None, 1, ArtifactOrigin::Cache),
                artifact(None, 2, ArtifactOrigin::Cache),
            ],
        );
        assert!(JsBuildOutput::from(all_cached).from_cache);

        let mixed = output(
            branch_ref(),
            vec![
                artifact(None, 1, ArtifactOrigin::Cache),
                artifact(None, 2, ArtifactOrigin::Built),
            ],
        );
        assert!(!JsBuildOutput::from(mixed).from_cache);

        // Nothing produced is not a cache hit.
        assert!(!JsBuildOutput::from(output(branch_ref(), vec![])).from_cache);
    }

    #[test]
    fn build_output_describes_the_ref_and_keeps_its_metadata() {
        let pr = ResolvedRef {
            input: "pr:12".to_string(),
            source: RefSource::PullRequest(12),
            git_ref: "feature/x".to_string(),
            commit_sha: None,
            fork: None,
        };
        let mut built = output(pr, vec![artifact(None, 1, ArtifactOrigin::Built)]);
        built.version_override = Some(VersionOverride {
            file: "wp-rocket.php".to_string(),
            from: "3.16".to_string(),
            to: "3.17.0".to_string(),
            sites: vec!["header".to_string(), "constant".to_string()],
        });
        let js = JsBuildOutput::from(built);
        assert_eq!(js.description, "PR #12 (branch: feature/x) @ abc1234");
        assert_eq!(js.commit, "abc1234def");
        assert_eq!(js.commit_short, "abc1234");
        assert_eq!(js.branch, "develop");
        assert_eq!(js.resolved_ref.source.kind, "pull_request");
        let applied = js.version_override.expect("the override is passed through");
        assert_eq!(
            (applied.file, applied.from, applied.to, applied.sites),
            (
                "wp-rocket.php".to_string(),
                "3.16".to_string(),
                "3.17.0".to_string(),
                vec!["header".to_string(), "constant".to_string()]
            )
        );
        assert!(
            JsBuildOutput::from(output(branch_ref(), vec![]))
                .version_override
                .is_none()
        );
    }

    #[test]
    fn each_event_sets_its_type_and_only_its_own_payload() {
        let step = BuildStep::new("Install", "npm ci");
        let cases: Vec<(BuildEvent, &str)> = vec![
            (
                BuildEvent::ReferenceResolved {
                    resolved: branch_ref(),
                },
                "reference_resolved",
            ),
            (
                BuildEvent::PhaseStarted {
                    phase: BuildPhase::Clone,
                    message: "Cloning".to_string(),
                },
                "phase_started",
            ),
            (
                BuildEvent::PhaseCompleted {
                    phase: BuildPhase::Clone,
                },
                "phase_completed",
            ),
            (
                BuildEvent::StepStarted { step: step.clone() },
                "step_started",
            ),
            (BuildEvent::StepCompleted { step }, "step_completed"),
            (
                BuildEvent::CommandOutput {
                    stream: OutputStream::Stderr,
                    line: "warn".to_string(),
                },
                "command_output",
            ),
            (BuildEvent::Warning("w".to_string()), "warning"),
            (
                BuildEvent::BuildSucceeded {
                    artifacts: vec![PathBuf::from("/out/a.zip")],
                },
                "build_succeeded",
            ),
            (
                BuildEvent::BuildFailed {
                    reason: "boom".to_string(),
                },
                "build_failed",
            ),
            (BuildEvent::ContainerImage(image_cost()), "container_image"),
        ];
        for (event, kind) in cases {
            let js = JsBuildEvent::of(&event).expect(kind);
            assert_eq!(js.kind, kind);
            // Clear the fields this kind owns; anything left set leaked in.
            let rest = match kind {
                "reference_resolved" => {
                    assert_eq!(
                        js.resolved_ref.as_ref().map(|r| r.git_ref.as_str()),
                        Some("develop")
                    );
                    JsBuildEvent {
                        resolved_ref: None,
                        ..js
                    }
                }
                "phase_started" => {
                    assert!(matches!(js.phase, Some(JsBuildPhase::Clone)));
                    assert_eq!(js.message.as_deref(), Some("Cloning"));
                    JsBuildEvent {
                        phase: None,
                        message: None,
                        ..js
                    }
                }
                "phase_completed" => {
                    assert!(matches!(js.phase, Some(JsBuildPhase::Clone)));
                    JsBuildEvent { phase: None, ..js }
                }
                "step_started" | "step_completed" => {
                    let step = js.step.as_ref().expect("a step event carries its step");
                    assert_eq!(
                        (step.label.as_str(), step.command.as_str()),
                        ("Install", "npm ci")
                    );
                    JsBuildEvent { step: None, ..js }
                }
                "command_output" => {
                    assert!(matches!(js.stream, Some(JsOutputStream::Stderr)));
                    assert_eq!(js.line.as_deref(), Some("warn"));
                    JsBuildEvent {
                        stream: None,
                        line: None,
                        ..js
                    }
                }
                "warning" => {
                    assert_eq!(js.message.as_deref(), Some("w"));
                    JsBuildEvent {
                        message: None,
                        ..js
                    }
                }
                "build_succeeded" => {
                    assert_eq!(
                        js.artifacts.as_deref(),
                        Some(&["/out/a.zip".to_string()][..])
                    );
                    JsBuildEvent {
                        artifacts: None,
                        ..js
                    }
                }
                "build_failed" => {
                    assert_eq!(js.reason.as_deref(), Some("boom"));
                    JsBuildEvent { reason: None, ..js }
                }
                "container_image" => {
                    let cost = js.image.as_ref().expect("a cost");
                    assert_eq!(cost.engine, "docker");
                    let bytes = (cost.download, cost.peak, cost.kept);
                    assert_eq!(bytes, (90e6, 370e6, 210e6));
                    JsBuildEvent { image: None, ..js }
                }
                other => panic!("unexpected kind {other}"),
            };
            assert!(
                payload_is_empty(&rest),
                "{kind} set a field it does not own"
            );
        }
    }

    #[test]
    fn what_is_to_know_about_the_system_is_no_event_for_javascript() {
        let event = BuildEvent::SystemBuild(apvm_core::SystemBuild::default());
        assert!(JsBuildEvent::of(&event).is_none());
    }

    /// What an image costs that is made for the first time.
    fn image_cost() -> apvm_core::container::image::Cost {
        apvm_core::container::image::Cost {
            engine: apvm_core::container::Kind::Docker,
            download: 90_000_000,
            peak: 370_000_000,
            kept: 210_000_000,
        }
    }

    #[test]
    fn build_output_names_its_container_or_null() {
        let system = JsBuildOutput::from(output(branch_ref(), Vec::new()));
        assert!(matches!(system.container, Either::B(Null)));
        // From the cache: there was one, and no more is known
        let mut cached = output(branch_ref(), Vec::new());
        cached.container = Some(apvm_core::ContainerOrigin::default());
        let Either::A(origin) = JsBuildOutput::from(cached).container else {
            panic!("a container");
        };
        assert_eq!((origin.php, origin.engine), (None, None));
    }
}

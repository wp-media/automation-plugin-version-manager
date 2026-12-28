//! Main APVM class exposed to Node.js.
//!
//! Provides the primary interface for building WordPress plugins from
//! JavaScript/TypeScript. All build operations are async and return
//! Promises that resolve with [`JsBuildOutput`].
//!
//! # Architecture
//!
//! ```text
//! ┌────────────────┐     ┌──────────────┐     ┌──────────────┐
//! │  JS Consumer   │────►│   JsApvm     │────►│  apvm_core   │
//! │  (TypeScript)  │     │  (N-API)     │     │   ::Apvm     │
//! └────────────────┘     └──────────────┘     └──────────────┘
//!       Promises            bridges              Rust async
//! ```
//!
//! The `JsApvm` wraps `apvm_core::Apvm` inside an `Arc` so that multiple
//! concurrent build operations can safely share the same instance.

use std::sync::Arc;

use apvm_core::projects::ProjectRegistry;
use napi::Env;
use napi::bindgen_prelude::{Either, Null, PromiseRaw, Unknown};
use napi::threadsafe_function::ThreadsafeFunction;
use napi_derive::napi;

use crate::cache::ApvmCache;
use crate::cache_types::JsCacheStatus;
use crate::config::{ApvmConfig, check_token_option, resolve_config};
use crate::container::{BuildFromOptions, ContainerDefaults, ENGINE_OF_INSTANCE};
use crate::container_upkeep::{self, JsContainerCleanReport, JsContainerStatus};
use crate::error::{approval_hint, core_error_to_napi, core_js_error, limit_option, longer_hint};
use crate::license::{self, Given, StoredLicense, Unquoted};
use crate::progress::JsProgressReporter;
use crate::single_copy::ensure_single_copy;
use crate::sites::{Rejection, SiteManager, spawn, spawn_until};
use crate::sites_install_build::{InstallBuild, install_build};
use crate::teardown;
use crate::types::{
    BuildOptions, FROM_REPO_WARM, JsBuildEvent, JsBuildOutput, JsReleaseSelector, LICENSE_WARM,
    WarmOptions, build_limits, build_sources, fork_approval, given,
};

/// Main APVM instance for building WordPress plugins.
///
/// Create an instance using `Apvm.create()` or `Apvm.createWithTokenResolution()`,
/// then call the `build()` method (or the convenience methods `buildFromPr()`,
/// `buildFromBranch()`, `buildFromTag()`, `buildFromCommit()`) to produce
/// plugin artifacts.
///
/// The instance is safe to use concurrently — you can fire multiple `build()`
/// calls in parallel and they will run independently on the tokio runtime.
/// Calls for the same artifacts (project, version, commit, variants) share one
/// build: the others wait for it (`WaitForBuild` events) and take its result
/// from the cache.
///
/// # TypeScript
///
/// ```typescript
/// import { Apvm } from 'apvm-napi';
///
/// // Minimal — no config needed, cache defaults to ~/.apvm/cache
/// const apvm = await Apvm.create({});
///
/// // Create with explicit cache dir and token
/// const apvm = await Apvm.create({
///   cacheDir: '/var/lib/apvm/cache',
///   githubToken: 'ghp_xxxxxxxxxxxx',
/// });
///
/// // Or with automatic token resolution (tries env vars, gh CLI, etc.)
/// const apvm = await Apvm.createWithTokenResolution({});
///
/// // Build WP Rocket from a PR
/// const output = await apvm.build({
///   project: 'wp-rocket',
///   gitRef: 'pr:456',
///   outputDir: '/tmp/output',
///   onProgress: (err, event) => {
///     if (err || !event) return;
///     console.log(event.type, event.message);
///   },
/// });
/// ```
#[napi]
pub struct Apvm {
    /// Inner APVM instance, wrapped in Arc for safe concurrent access.
    inner: Arc<apvm_core::Apvm>,
    /// Where its builds run when a call does not say.
    containers: ContainerDefaults,
}

#[napi]
impl Apvm {
    /// Create a new APVM instance with the given configuration.
    ///
    /// Uses the provided GitHub token directly (if any). For automatic token
    /// resolution from environment variables and `gh` CLI, use
    /// `createWithTokenResolution()` instead.
    ///
    /// This method is async because the underlying HTTP client (octocrab)
    /// requires a Tokio runtime during initialization. It waits at most 10 s
    /// for a missing cache that another process has locked; the first build
    /// then creates it.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration options. All fields are optional:
    ///   - `cacheDir` — artifact cache base (defaults to `~/.apvm/cache`)
    ///   - `cacheEnabled` — whether the cache is active (defaults to `true`)
    ///   - `githubToken` — GitHub PAT for private repos
    ///   - `container` — build in a container by default (defaults to `false`)
    ///   - `containerEngine` — `'docker'` or `'podman'` (defaults to whichever
    ///     can be used)
    ///
    /// # Throws
    ///
    /// - If `githubToken` cannot be sent: only spaces, or with a line break,
    ///   another control or a non-ASCII character (`code` `'InvalidArg'`; the
    ///   message never quotes it). An empty string means no token.
    /// - If `containerEngine` is neither `'docker'` nor `'podman'` (`code`
    ///   `'InvalidArg'`)
    /// - If the GitHub client cannot be initialized
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// // Minimal — cache defaults to ~/.apvm/cache
    /// const apvm = await Apvm.create({});
    ///
    /// // With explicit config
    /// const apvm = await Apvm.create({
    ///   cacheDir: '/var/lib/apvm/cache',
    ///   githubToken: 'ghp_xxxxxxxxxxxx',
    /// });
    /// ```
    #[napi(
        ts_args_type = "config?: ApvmConfig | undefined | null",
        ts_return_type = "Promise<Apvm>"
    )]
    pub fn create<'env>(
        env: &'env Env,
        config: Option<ApvmConfig>,
    ) -> napi::Result<PromiseRaw<'env, Apvm>> {
        ensure_single_copy(env)?;
        // Resolved now, on the calling thread: `APVM_CACHE_DIR` counts as it
        // is when `create()` is called (not when the promise runs), and the
        // environment is never read off the JS thread while JS may write it.
        let containers = ContainerDefaults::of(config.as_ref());
        let rust_config = resolve_config(env, config);
        let call = teardown::begin_call(env)?;
        // Octocrab (HTTP client) requires a Tokio runtime during
        // initialization, which is why creation is async. The core refuses a
        // token octocrab would panic on; the task of its own turns any other
        // panic of the HTTP client into a rejection.
        env.spawn_future(call.run(async move {
            let containers = containers.map_err(invalid_config)?;
            check_token_option(&rust_config).map_err(core_error_to_napi)?;
            let inner = tokio::spawn(apvm_core::Apvm::new_async(rust_config))
                .await
                .map_err(|join| {
                    napi::Error::new(
                        napi::Status::GenericFailure,
                        format!("creating the instance did not complete: {join}"),
                    )
                })?
                .map_err(core_error_to_napi)?;
            Ok(Self {
                inner: Arc::new(inner),
                containers,
            })
        }))
    }

    /// Create a new APVM instance with automatic GitHub token resolution.
    ///
    /// Tries to find a GitHub token from multiple sources (in order):
    ///
    /// 1. The `githubToken` field in the config (if provided)
    /// 2. `GITHUB_TOKEN` environment variable
    /// 3. `GH_TOKEN` environment variable
    /// 4. `gh auth token` command (gh CLI >= 2.17.0)
    /// 5. gh CLI config file (`~/.config/gh/hosts.yml`)
    ///
    /// This method is async because it may need to execute `gh auth token`
    /// as a subprocess, killed and skipped after 10 s. The wait for a locked
    /// cache is limited as in `create()`.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration options. All fields are optional:
    ///   - `cacheDir` — artifact cache base (defaults to `~/.apvm/cache`)
    ///   - `cacheEnabled` — whether the cache is active (defaults to `true`)
    ///   - `githubToken` — if set, skips resolution and uses this token
    ///   - `container`, `containerEngine` — as in `create()`
    ///
    /// # Throws
    ///
    /// - If the token found cannot be sent, as in `create()`: the message
    ///   names its source; the next one is not tried
    /// - If `containerEngine` is unknown, as in `create()`
    /// - If the GitHub client cannot be initialized
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// // Minimal — resolves token automatically, cache defaults to ~/.apvm/cache
    /// const apvm = await Apvm.createWithTokenResolution({});
    ///
    /// // With explicit cache dir
    /// const apvm = await Apvm.createWithTokenResolution({
    ///   cacheDir: '/var/lib/apvm/cache',
    /// });
    ///
    /// console.log('Has token:', apvm.hasToken());
    /// ```
    #[napi(
        ts_args_type = "config?: ApvmConfig | undefined | null",
        ts_return_type = "Promise<Apvm>"
    )]
    pub fn create_with_token_resolution<'env>(
        env: &'env Env,
        config: Option<ApvmConfig>,
    ) -> napi::Result<PromiseRaw<'env, Apvm>> {
        ensure_single_copy(env)?;
        // `APVM_CACHE_DIR` is read now, as in `create()`. (Token resolution
        // still reads `GITHUB_TOKEN` / `GH_TOKEN` when the promise runs.)
        let containers = ContainerDefaults::of(config.as_ref());
        let rust_config = resolve_config(env, config);
        let call = teardown::begin_call(env)?;
        env.spawn_future(call.run(async move {
            let containers = containers.map_err(invalid_config)?;
            check_token_option(&rust_config).map_err(core_error_to_napi)?;
            let inner = apvm_core::Apvm::new_with_token_resolution(rust_config)
                .await
                .map_err(core_error_to_napi)?;
            Ok(Self {
                inner: Arc::new(inner),
                containers,
            })
        }))
    }

    /// Check if a GitHub token is available.
    ///
    /// Returns `true` if a token was found (either from config or resolved
    /// from environment). A token is required for building from private
    /// repositories (e.g., BackWPup).
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// if (!apvm.hasToken()) {
    ///   console.warn('No GitHub token — private repos will fail');
    /// }
    /// ```
    #[napi]
    pub fn has_token(&self) -> bool {
        self.inner.has_token()
    }

    /// Get a human-readable description of where the token came from.
    ///
    /// Returns `null` if no token is available.
    ///
    /// Possible values: `"config file"` (the `githubToken` option; apvm's own
    /// config file is never read here), `"GITHUB_TOKEN env"`,
    /// `"GH_TOKEN env"`, `"gh auth token"`, `"gh config file"`.
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const source = apvm.tokenSource();
    /// if (source) {
    ///   console.log(`Token from: ${source}`);
    /// }
    /// ```
    #[napi]
    pub fn token_source(&self) -> Option<String> {
        self.inner.token_source().map(|s| s.to_string())
    }

    /// A maintenance handle for the cache this instance builds into (its
    /// `cacheDir` after `APVM_CACHE_DIR`, fixed at `create()`). Works whether
    /// caching is enabled or not; touches nothing on disk.
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const usage = await apvm.cache().info();
    /// console.log(`${usage.buildCount} builds, ${usage.totalBytes} bytes`);
    /// ```
    #[napi]
    pub fn cache(&self) -> ApvmCache {
        ApvmCache::new(apvm_core::CacheMaintenance::new(self.inner.cache_dir()))
    }

    /// A `SiteManager` for the inventory's sites that knows this instance's
    /// projects (their plugins' families and variants). Same options as
    /// `SiteManager.create()`.
    ///
    /// # Throws
    ///
    /// As `SiteManager.create()`; `GenericFailure` when a project declares
    /// inconsistent plugin hints.
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const sites = apvm.sites({ logDir: '/var/log/apvm' });
    /// const report = await sites.listPlugins({ groups: ['qa'] }, { project: 'backwpup' });
    /// ```
    #[napi(ts_args_type = "options?: JsSiteManagerOptions | undefined | null")]
    pub fn sites(&self, env: &Env, options: Option<Unknown<'_>>) -> napi::Result<SiteManager> {
        let hints = self
            .inner
            .plugin_hints()
            .map_err(|err| core_js_error(env, &err))?;
        SiteManager::build(env, options, hints, "apvm.sites()")
    }

    /// Build `project` at `gitRef` and install the build's packages on
    /// `targets` (as `apvm wp install <PLUGIN> <GIT_REF>`, plan §11 and
    /// P8.7): plan, then build (cache-aware, into a private directory) only
    /// when some site runs a step, bind, apply, and remove the directory.
    /// `options` are `install()`'s but `zips`, plus `project`, `gitRef`,
    /// `variants`, `version`, `noCache`, `allowBindConfirmations`,
    /// `approvedForkCommit`, `trustFork`, `repoPath`, `includeUncommitted`,
    /// `fromRepo`, `license`, `container`, `buildTimeoutMs` and
    /// `buildStepTimeoutMs`.
    ///
    /// A fork PR not owned by the project repository's owner builds only
    /// when approved (its scripts run on this machine), as in `build()`:
    /// `approvedForkCommit` (that commit) or `trustFork: true`. The build
    /// starts after the plan, so a rejection names the commit only then.
    ///
    /// Nothing is asked: the call accepts what the plan shows (a replace, a
    /// reinstall, a sibling's switch, `network_switch`, `network_restore`).
    /// A reason that only binding the built packages reveals (on a
    /// multisite, a network-only build's `network_restore` or
    /// `network_switch`, which `install()` accepts as its zips' headers are
    /// known at the plan) rejects with `ConfirmationRequired`, nothing
    /// changed, unless `allowBindConfirmations: true`. `dryRun: true`
    /// resolves with the plan and builds nothing (no cache, `gh` or network
    /// use). Site events go to `onEvent`, build events to `onBuild`. A
    /// rejection after the run log started carries its path as `err.log`
    /// when the log was written whole (it ends `failed: <code>:
    /// <message>`, a snake_case code); a log that could not be started or
    /// finished has no `err.log`, and why ends the message (`(run log:
    /// …)`).
    ///
    /// # Throws
    ///
    /// (Rejects; no site changed) `InvalidArg` for bad arguments (`sites`
    /// not a `SiteManager`, bad targets or options, an unknown project, a
    /// missing, unknown or repeated variant, a `license` that is not
    /// stored or not for the project), before any build or connection,
    /// both fork approvals included; `VariantConflict` for two
    /// variants installing to one slug; `ConfirmationRequired` as above;
    /// the build's errors (`GenericFailure` for git/build failures,
    /// `BuildTimedOut` for a build stopped at a time limit
    /// (`buildTimeoutMs`, default 1 hour; `buildStepTimeoutMs`, default 30
    /// minutes; they limit the build only, not the work on the sites), with
    /// `build()`'s properties and a message naming the option to raise,
    /// `InvalidArg` for a missing token or release, `ForkNotApproved` for
    /// an unapproved fork PR not owned by the project repository's owner
    /// and `ForkApprovalStale` for an `approvedForkCommit` that is not its
    /// head, with `build()`'s properties and a message ending with how to
    /// approve, `PackageInvalid` for an artifact that is not the declared
    /// plugin; `ContainerUnavailable` and `ContainerFailed`, as from
    /// `build()`: where that is known without an engine, before any site is
    /// contacted).
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const { report, build } = await apvm.installBuild(
    ///   apvm.sites(),
    ///   { groups: ['qa'] },
    ///   { project: 'backwpup', gitRef: 'pr:123', variants: ['pro-en'], activate: true },
    /// );
    /// if (!report.ok) console.table(report.sites);
    /// console.log(build?.description, build?.fromCache);
    /// ```
    #[napi(
        ts_generic_types = "O extends JsInstallBuildOptions",
        ts_args_type = "sites: SiteManager, targets: JsTargets, options: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void, onBuild?: (err: Error | null, event: JsBuildEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsInstallBuildResult : 'dryRun' extends keyof O ? JsPlanReport | JsInstallBuildResult : JsInstallBuildResult>"
    )]
    pub fn install_build<'env>(
        &self,
        env: &'env Env,
        sites: Option<Unknown<'_>>,
        targets: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
        on_build: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, InstallBuild>> {
        install_build(
            env,
            Arc::clone(&self.inner),
            self.containers,
            [sites, targets, options, on_event, on_build],
        )
    }

    /// Whether builds on this instance use the artifact cache right now:
    /// `active`, `disabled` (`cacheEnabled: false`), `corrupted` (call
    /// `cache().repair()`) or `unavailable`, with a `reason` for the last two.
    ///
    /// Opens the cache afresh, exactly as each build does (an instance holds
    /// no handle between builds), so it reports a cache damaged meanwhile,
    /// and after a `repair()` — from this process, the CLI or anywhere else —
    /// it reports `active` again and builds resume caching, with no new
    /// instance. Builds work whatever the status; they only run uncached.
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const status = await apvm.cacheStatus();
    /// if (status.state === 'corrupted') {
    ///   await apvm.cache().repair();
    /// }
    /// ```
    #[napi(ts_return_type = "Promise<JsCacheStatus>")]
    pub fn cache_status<'env>(
        &self,
        env: &'env Env,
    ) -> napi::Result<PromiseRaw<'env, JsCacheStatus>> {
        let apvm = Arc::clone(&self.inner);
        let call = teardown::begin_call(env)?;
        env.spawn_future(call.run(async move {
            // A SQLite open, which may wait for a running repair: blocking.
            let status = tokio::task::spawn_blocking(move || apvm.cache_status())
                .await
                .map_err(|join| {
                    napi::Error::new(
                        napi::Status::GenericFailure,
                        format!("the cache check did not complete: {join}"),
                    )
                })?;
            Ok(JsCacheStatus::from(&status))
        }))
    }

    /// The Docker or Podman that this instance's builds in a container use (its
    /// `containerEngine`, else the first that can be used), and what apvm keeps
    /// there: `apvm container status`. Changes nothing, and needs no
    /// `container: true`.
    ///
    /// Without a usable engine it resolves too: `problem` says why.
    /// Takes a second or less; at most a minute with an engine that hangs.
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const { engine, problem, images, bytes } = await apvm.containerStatus();
    /// console.log(problem ? problem.message : `${engine}: ${images.length} images, ${bytes} bytes`);
    /// ```
    #[napi(ts_return_type = "Promise<JsContainerStatus>")]
    pub fn container_status<'env>(
        &self,
        env: &'env Env,
    ) -> napi::Result<PromiseRaw<'env, JsContainerStatus>> {
        spawn(env, Ok(container_upkeep::status(self.containers.engine())))
    }

    /// Remove what apvm keeps in that engine: its images, also those of other
    /// versions of apvm, and its leftover containers and volumes
    /// (`apvm container clean`). There is no prompt: the call is the consent.
    /// With `dryRun: true`, only reports them. The next build in a container
    /// makes its image again.
    ///
    /// Nothing else is touched. What an apvm works with, or any container uses,
    /// stays, and so does what the engine does not remove: `kept` says why, and
    /// the call resolves all the same.
    ///
    /// Takes seconds; at most about 5 minutes with an engine that hangs.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for options that are not a plain object, have an
    /// unknown key, or a `dryRun` that is no boolean (`undefined` and `null`
    /// too: omit it instead), before any engine is asked;
    /// `ContainerUnavailable`, with `reason` and `engine`, when there is no
    /// engine to clean, or it stops answering: the message says so if something
    /// may be gone by then.
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const { bytesFreed, kept } = await apvm.cleanContainers();
    /// for (const { name, message } of kept) console.log(`${name} stays: ${message}`);
    /// ```
    #[napi(
        ts_args_type = "options?: CleanContainersOptions | undefined | null",
        ts_return_type = "Promise<JsContainerCleanReport>"
    )]
    pub fn clean_containers<'env>(
        &self,
        env: &'env Env,
        options: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, JsContainerCleanReport>> {
        let engine = self.containers.engine();
        let dry_run = container_upkeep::read_dry_run(options);
        spawn(
            env,
            dry_run.map(|dry_run| container_upkeep::clean(engine, dry_run)),
        )
    }

    /// List all registered project names.
    ///
    /// Returns the names of projects that can be built (e.g., `["backwpup", "wp-rocket"]`).
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const projects = apvm.listProjects();
    /// // => ['backwpup', 'wp-rocket']
    /// ```
    #[napi]
    pub fn list_projects(&self) -> Vec<String> {
        self.inner.registry.list().map(|p| p.name.clone()).collect()
    }

    /// Build a project from any git reference.
    ///
    /// This is the primary build method. It accepts a flexible `gitRef` string
    /// that supports automatic detection of the reference type, or explicit
    /// prefixes for disambiguation.
    ///
    /// Supported prefixes:
    /// - `pr:123` — Build from Pull Request
    /// - `tag:v1.0.0` — Build from tag
    /// - `tag:latest-stable` — Build from the latest stable tag (no alpha/beta/rc)
    /// - `tag:previous-stable` — Build from the previous stable tag
    /// - `tag:latest` — Build from the very latest tag (including prereleases)
    /// - `tag:previous-latest` — Build from the tag before the very latest
    /// - `branch:develop` — Build from branch
    /// - `commit:a1b2c3d` — Build from commit
    /// - `release:5.6.8` — Download pre-built GitHub Release assets
    /// - `release:latest-stable` — Download the latest stable release (non-prerelease, non-draft)
    /// - `release:previous-stable` — Download the previous stable release
    /// - `release:latest` — Download the very latest non-draft release (including prereleases)
    /// - `release:previous-latest` — Download the previous non-draft release
    ///
    /// The build runs asynchronously on the tokio runtime and returns a
    /// Promise that resolves with the complete build output.
    ///
    /// # Arguments
    ///
    /// * `options` - Build configuration (project, gitRef, outputDir, etc.)
    /// * `on_progress` - Optional callback for receiving build progress events.
    ///   Called with Node.js error-first callback shape:
    ///   `(err, event) => void`, where `event` is a [`JsBuildEvent`].
    ///
    /// A fork PR not owned by the project repository's owner builds only
    /// when approved (its scripts run on this machine): `approvedForkCommit`
    /// (that commit) or `trustFork: true`. One of the owner needs none.
    ///
    /// With `repoPath`, `gitRef` is built from that local repository
    /// (never cached; `includeUncommitted` adds its uncommitted changes);
    /// an untrusted one needs the same approval. With `fromRepo`
    /// (`OWNER/REPO`), `gitRef` is built from that other github.com
    /// repository (never cached, pinned to the resolved commit); one of
    /// another owner than the project repository's needs the same
    /// approval.
    ///
    /// With `license` (the name of a license stored with `apvm license
    /// add`), the delivered zip holds that license, key included, and
    /// `output.license` is its name. Only `wp-rocket` takes one; the cache
    /// never gets it. It is read before anything else is used: another option
    /// that holds a stored key is refused by its name, never quoted.
    ///
    /// With `container: true`, the build commands run in a throwaway container
    /// with the lowest PHP the plugin supports, away from this machine's files
    /// and keys, but not from the network (see `BuildOptions`' `container`).
    ///
    /// # Throws
    ///
    /// (Rejects)
    /// - `InvalidArg` if the project is not found, a private repo has no
    ///   token, both `approvedForkCommit` and `trustFork: true` are set,
    ///   `repoPath` is relative or unusable (not a directory, not in a git
    ///   work tree, a bare repository, not the project's code, …),
    ///   `includeUncommitted: true` comes without `repoPath`, or
    ///   `fromRepo` is invalid, beside `repoPath`, beside a `release:`
    ///   `gitRef`, missing or hidden from the token, the project's own
    ///   repository or not the project's code, `license` is not stored
    ///   (the message never repeats the name: it may be a key), another
    ///   option beside it holds a stored key, the project takes none or the
    ///   license file is refused, `timeoutMs` or
    ///   `stepTimeoutMs` is not a whole number from 1 to 86400000,
    ///   `containerEngine` is given (it belongs to the instance), or `signal`
    ///   is not an `AbortSignal`
    /// - `ForkNotApproved` for an unapproved fork PR (nothing cloned or
    ///   run), with `err.prNumber`, `err.headRepo`, `err.headLabel` and
    ///   `err.commit` (each `null` when unknown): retry with
    ///   `approvedForkCommit: err.commit`
    /// - `ForkApprovalStale` when `approvedForkCommit` is not the PR's
    ///   current head (a newer push), with `err.prNumber`, `err.approved`
    ///   and `err.current` (`null` when unknown)
    /// - `LocalRepoNotTrusted` for an unapproved untrusted `repoPath`
    ///   (nothing cloned or run), with `err.repoPath` (its root),
    ///   `err.origin` (`null` without one), `err.reason` (`'noOrigin'`,
    ///   `'foreignOrigin'`, `'pullRequestCheckout'` or `'foreignTracking'`)
    ///   and `err.commit`: retry with `approvedForkCommit: err.commit`
    /// - `LocalApprovalStale` when `approvedForkCommit` is not the commit
    ///   `gitRef` resolves to now in `repoPath` (e.g. `HEAD` moved; trusted
    ///   repository or not; nothing cloned or run), with `err.repoPath`,
    ///   `err.approved` (as given) and `err.current`
    /// - `SourceRepoNotTrusted` for an unapproved `fromRepo` of another
    ///   owner (nothing cloned or run), with `err.repo` and `err.commit`;
    ///   `SourceRepoApprovalStale` when `approvedForkCommit` is not the
    ///   commit `gitRef` resolves to there now, with `err.repo`,
    ///   `err.approved` and `err.current`
    /// - `BuildTimedOut` for a build stopped at a time limit (`timeoutMs`,
    ///   default 1 hour; `stepTimeoutMs`, default 30 minutes), with
    ///   `err.timeoutMs` (the limit) and `err.step` (the step's name; `null`
    ///   for the limit of the whole build). Waiting for another call that
    ///   makes the same artifacts counts for that one
    /// - `BuildCancelled` for a build whose `signal` aborted before the
    ///   promise settled
    /// - `ContainerUnavailable` for a build in a container when there is no
    ///   engine to run it, or apvm runs in a container itself, and
    ///   `ContainerFailed` when it cannot be done or ends without a usable zip,
    ///   with `err.reason` and `err.engine` (`JsContainerError`)
    /// - `GenericFailure` for git, build, or I/O errors, a license file that
    ///   cannot be read, or a `license` with `outputDir` in the cache
    ///   directory
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// // Minimal (WP Rocket from a PR)
    /// const output = await apvm.build({
    ///   project: 'wp-rocket',
    ///   gitRef: 'pr:456',
    ///   outputDir: '/tmp/output',
    /// });
    ///
    /// // Full (BackWPup with version, variants, and progress)
    /// const output = await apvm.build(
    ///   {
    ///     project: 'backwpup',
    ///     gitRef: 'pr:123',
    ///     version: '5.1.0',
    ///     variants: ['pro'],
    ///     outputDir: '/tmp/output',
    ///   },
    ///   (err, event) => {
    ///     if (err || !event) return;
    ///     if (event.type === 'phase_started') {
    ///       console.log(`[${event.phase}] ${event.message}`);
    ///     }
    ///   },
    /// );
    /// ```
    #[napi(
        ts_args_type = "options: BuildOptions, onProgress?: (err: Error | null, event: JsBuildEvent) => void",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    pub fn build<'env>(
        &self,
        env: &'env Env,
        options: Unquoted<BuildOptions<'_>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        self.start_build(env, options.0, on_progress)
    }

    /// Warm the artifact cache for a project without producing any output.
    ///
    /// Runs the **same pipeline** as [`Apvm::build`] — resolve the reference,
    /// reuse whatever is already cached, and build or download only what is
    /// missing — then stores everything into the cache (when it is on and
    /// usable). The one difference is that **nothing is delivered to an output
    /// directory**: this primes the cache so a later `build()` of the same
    /// reference is an instant hit.
    ///
    /// The options type is [`WarmOptions`], deliberately smaller than
    /// [`BuildOptions`]: there is no `outputDir` (nothing is delivered) and no
    /// `noCache` (warming *is* a cache operation).
    ///
    /// # Arguments
    ///
    /// * `options` - Warm configuration (project, gitRef, version, variants)
    /// * `on_progress` - Optional progress callback, same shape as `build()`
    ///
    /// # Throws
    ///
    /// (Rejects) as `build()`: `InvalidArg` (unknown project, private repo
    /// without a token, both fork approvals, a time limit out of range, a
    /// `signal` that is not an `AbortSignal`, a `fromRepo`: builds from
    /// another repository are never cached, a `license`: the cache never
    /// gets one, a `containerEngine`: it belongs to the instance),
    /// `BuildTimedOut` at a time limit, `ContainerUnavailable` and
    /// `ContainerFailed` for a build in a container,
    /// `BuildCancelled` when its `signal` aborted, `GenericFailure` for git,
    /// build, or I/O errors, and for a fork PR not owned by the project
    /// repository's owner, whatever its approval options (such builds are
    /// never cached, so there is nothing to warm).
    ///
    /// # Returns
    ///
    /// A [`JsBuildOutput`] describing what was warmed. Each artifact's `origin`
    /// distinguishes what was already cached (`"cache"`) from what had to be
    /// `"built"` or `"downloaded"` to warm it. Each `path` is the file inside
    /// the cache, not in an output directory.
    ///
    /// It also resolves when the cache is off, unusable or refuses the write
    /// (e.g. a full disk). A `warning` event then says why, and the `path` of
    /// an artifact that was not stored names a temporary file that is already
    /// removed: an artifact is cached only if its `path` exists. To know
    /// beforehand whether the cache is usable, see [`Apvm::cache_status`]
    /// (`cacheStatus()`).
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// // Prime the cache for WP Rocket's develop branch.
    /// await apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop' });
    ///
    /// // A later build of the same ref is then served from the cache.
    /// const output = await apvm.build({
    ///   project: 'wp-rocket',
    ///   gitRef: 'branch:develop',
    ///   outputDir: '/tmp/output',
    /// });
    /// console.log(output.fromCache); // true
    /// ```
    #[napi(
        ts_args_type = "options: WarmOptions, onProgress?: (err: Error | null, event: JsBuildEvent) => void",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    pub fn warm_cache<'env>(
        &self,
        env: &'env Env,
        options: Unquoted<WarmOptions<'_>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        let options = options.0;
        let apvm = Arc::clone(&self.inner);
        let signal = given(options.signal);
        let containers = self.containers;
        let work =
            warm_request(options, containers).map(|request| run_warm(apvm, request, on_progress));
        spawn_until(env, signal, work)
    }

    /// Build a project from a pull request number.
    ///
    /// Convenience method equivalent to `build({ gitRef: 'pr:{prNumber}', ... })`.
    /// It takes no approval: a fork PR not owned by the project
    /// repository's owner rejects with `ForkNotApproved`; approve it
    /// through `build()` (`approvedForkCommit` or `trustFork`).
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (`"backwpup"` or `"wp-rocket"`)
    /// * `pr_number` - Pull request number
    /// * `output_dir` - Directory for build artifacts
    /// * `version` - Optional version (BackWPup defaults to `9.99.99`)
    /// * `variants` - Optional variant filter
    /// * `on_progress` - Optional progress callback
    /// * `options` - Optional: whether to build in a container. Anything but a
    ///   plain object, and any other key, throws `InvalidArg`
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const output = await apvm.buildFromPr(
    ///   'wp-rocket', 456, '/tmp/output',
    ///   undefined, undefined,
    ///   (err, event) => {
    ///     if (err || !event) return;
    ///     console.log(event.type);
    ///   },
    /// );
    /// ```
    #[napi(
        ts_args_type = "project: string, prNumber: number, outputDir: string, version?: string, variants?: string[], onProgress?: (err: Error | null, event: JsBuildEvent) => void, options?: BuildFromOptions | null",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    // The arguments mirror the published JS signature; napi adds `self`/`env`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_from_pr<'env>(
        &self,
        env: &'env Env,
        project: String,
        pr_number: u32,
        output_dir: String,
        version: Option<String>,
        variants: Option<Vec<String>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
        options: Option<BuildFromOptions>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        self.start_build(
            env,
            BuildOptions {
                project,
                git_ref: format!("pr:{pr_number}"),
                version,
                variants,
                output_dir,
                no_cache: None,
                approved_fork_commit: None,
                trust_fork: None,
                repo_path: None,
                include_uncommitted: None,
                from_repo: None,
                license: None,
                timeout_ms: None,
                step_timeout_ms: None,
                container: options.and_then(|options| options.container),
                container_engine: None,
                signal: None,
            },
            on_progress,
        )
    }

    /// Build a project from a branch name.
    ///
    /// Convenience method equivalent to `build({ gitRef: 'branch:{branch}', ... })`.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (`"backwpup"` or `"wp-rocket"`)
    /// * `branch` - Branch name (e.g., `"develop"`, `"feature/my-feature"`)
    /// * `output_dir` - Directory for build artifacts
    /// * `version` - Optional version (BackWPup defaults to `9.99.99`)
    /// * `variants` - Optional variant filter
    /// * `on_progress` - Optional progress callback
    /// * `options` - Optional: whether to build in a container. Anything but a
    ///   plain object, and any other key, throws `InvalidArg`
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const output = await apvm.buildFromBranch(
    ///   'wp-rocket', 'develop', '/tmp/output',
    /// );
    /// ```
    #[napi(
        ts_args_type = "project: string, branch: string, outputDir: string, version?: string, variants?: string[], onProgress?: (err: Error | null, event: JsBuildEvent) => void, options?: BuildFromOptions | null",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    // The arguments mirror the published JS signature; napi adds `self`/`env`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_from_branch<'env>(
        &self,
        env: &'env Env,
        project: String,
        branch: String,
        output_dir: String,
        version: Option<String>,
        variants: Option<Vec<String>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
        options: Option<BuildFromOptions>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        self.start_build(
            env,
            BuildOptions {
                project,
                git_ref: format!("branch:{branch}"),
                version,
                variants,
                output_dir,
                no_cache: None,
                approved_fork_commit: None,
                trust_fork: None,
                repo_path: None,
                include_uncommitted: None,
                from_repo: None,
                license: None,
                timeout_ms: None,
                step_timeout_ms: None,
                container: options.and_then(|options| options.container),
                container_engine: None,
                signal: None,
            },
            on_progress,
        )
    }

    /// Build a project from a tag.
    ///
    /// Convenience method equivalent to `build({ gitRef: 'tag:{tag}', ... })`.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (`"backwpup"` or `"wp-rocket"`)
    /// * `tag` - Tag name (e.g., `"v1.0.0"`, `"3.17.4"`)
    /// * `output_dir` - Directory for build artifacts
    /// * `version` - Optional version (BackWPup defaults to `9.99.99`)
    /// * `variants` - Optional variant filter
    /// * `on_progress` - Optional progress callback
    /// * `options` - Optional: whether to build in a container. Anything but a
    ///   plain object, and any other key, throws `InvalidArg`
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const output = await apvm.buildFromTag(
    ///   'wp-rocket', 'v3.17.4', '/tmp/output',
    /// );
    /// ```
    #[napi(
        ts_args_type = "project: string, tag: string, outputDir: string, version?: string, variants?: string[], onProgress?: (err: Error | null, event: JsBuildEvent) => void, options?: BuildFromOptions | null",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    // The arguments mirror the published JS signature; napi adds `self`/`env`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_from_tag<'env>(
        &self,
        env: &'env Env,
        project: String,
        tag: String,
        output_dir: String,
        version: Option<String>,
        variants: Option<Vec<String>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
        options: Option<BuildFromOptions>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        self.start_build(
            env,
            BuildOptions {
                project,
                git_ref: format!("tag:{tag}"),
                version,
                variants,
                output_dir,
                no_cache: None,
                approved_fork_commit: None,
                trust_fork: None,
                repo_path: None,
                include_uncommitted: None,
                from_repo: None,
                license: None,
                timeout_ms: None,
                step_timeout_ms: None,
                container: options.and_then(|options| options.container),
                container_engine: None,
                signal: None,
            },
            on_progress,
        )
    }

    /// Build a project from a specific commit SHA.
    ///
    /// Convenience method equivalent to `build({ gitRef: 'commit:{commit}', ... })`.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (`"backwpup"` or `"wp-rocket"`)
    /// * `commit` - Commit SHA (minimum 7 characters)
    /// * `output_dir` - Directory for build artifacts
    /// * `version` - Optional version (BackWPup defaults to `9.99.99`)
    /// * `variants` - Optional variant filter
    /// * `on_progress` - Optional progress callback
    /// * `options` - Optional: whether to build in a container. Anything but a
    ///   plain object, and any other key, throws `InvalidArg`
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const output = await apvm.buildFromCommit(
    ///   'wp-rocket', 'a1b2c3d', '/tmp/output',
    /// );
    /// ```
    #[napi(
        ts_args_type = "project: string, commit: string, outputDir: string, version?: string, variants?: string[], onProgress?: (err: Error | null, event: JsBuildEvent) => void, options?: BuildFromOptions | null",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    // The arguments mirror the published JS signature; napi adds `self`/`env`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_from_commit<'env>(
        &self,
        env: &'env Env,
        project: String,
        commit: String,
        output_dir: String,
        version: Option<String>,
        variants: Option<Vec<String>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
        options: Option<BuildFromOptions>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        self.start_build(
            env,
            BuildOptions {
                project,
                git_ref: format!("commit:{commit}"),
                version,
                variants,
                output_dir,
                no_cache: None,
                approved_fork_commit: None,
                trust_fork: None,
                repo_path: None,
                include_uncommitted: None,
                from_repo: None,
                license: None,
                timeout_ms: None,
                step_timeout_ms: None,
                container: options.and_then(|options| options.container),
                container_engine: None,
                signal: None,
            },
            on_progress,
        )
    }

    /// Download pre-built assets from a specific GitHub Release.
    ///
    /// This bypasses the clone → build pipeline entirely — release assets
    /// are downloaded directly from GitHub. The version is derived from
    /// the release tag automatically.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (`"backwpup"` or `"wp-rocket"`)
    /// * `tag` - Release tag (e.g., `"5.6.8"`, `"v5.6.8"`)
    /// * `output_dir` - Directory for downloaded assets
    /// * `variants` - Optional variant filter
    /// * `on_progress` - Optional progress callback
    ///
    /// # Throws
    ///
    /// - `InvalidArg` if the project is not found
    /// - `InvalidArg` if a private repo has no token
    /// - `GenericFailure` if the release or assets are not found
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// const output = await apvm.downloadRelease(
    ///   'backwpup', '5.6.8', '/tmp/output',
    /// );
    ///
    /// // With variants and progress
    /// const output = await apvm.downloadRelease(
    ///   'backwpup', '5.6.8', '/tmp/output',
    ///   ['free', 'pro-en'],
    ///   (err, event) => {
    ///     if (err || !event) return;
    ///     console.log(event.type, event.message);
    ///   },
    /// );
    /// ```
    #[napi(
        ts_args_type = "project: string, tag: string, outputDir: string, variants?: string[], onProgress?: (err: Error | null, event: JsBuildEvent) => void",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    pub fn download_release<'env>(
        &self,
        env: &'env Env,
        project: String,
        tag: String,
        output_dir: String,
        variants: Option<Vec<String>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        self.start_build(
            env,
            BuildOptions {
                project,
                git_ref: format!("release:{tag}"),
                version: None,
                variants,
                output_dir,
                no_cache: None,
                approved_fork_commit: None,
                trust_fork: None,
                repo_path: None,
                include_uncommitted: None,
                from_repo: None,
                license: None,
                timeout_ms: None,
                step_timeout_ms: None,
                // A download is no build, whatever the instance's default
                container: Some(Either::A(false)),
                container_engine: None,
                signal: None,
            },
            on_progress,
        )
    }

    /// Download pre-built assets using a release selector keyword.
    ///
    /// Instead of specifying an exact tag, use a [`JsReleaseSelector`] to
    /// dynamically resolve the latest or previous release from the GitHub
    /// Releases API. Drafts are always excluded.
    ///
    /// # Arguments
    ///
    /// * `project` - Project name (`"backwpup"` or `"wp-rocket"`)
    /// * `selector` - Which release to download (see [`JsReleaseSelector`])
    /// * `output_dir` - Directory for downloaded assets
    /// * `variants` - Optional variant filter
    /// * `on_progress` - Optional progress callback
    ///
    /// # Throws
    ///
    /// - `InvalidArg` if the project is not found
    /// - `InvalidArg` if a private repo has no token
    /// - `GenericFailure` if no matching release is found
    ///
    /// # TypeScript
    ///
    /// ```typescript
    /// import { JsReleaseSelector } from 'apvm-napi';
    ///
    /// // Download the latest stable release
    /// const output = await apvm.downloadReleaseBySelector(
    ///   'backwpup',
    ///   JsReleaseSelector.LatestStable,
    ///   '/tmp/output',
    /// );
    ///
    /// // Download the very latest release (including prereleases)
    /// const output = await apvm.downloadReleaseBySelector(
    ///   'backwpup',
    ///   JsReleaseSelector.Latest,
    ///   '/tmp/output',
    ///   undefined,
    ///   (err, event) => {
    ///     if (err || !event) return;
    ///     console.log(event.type, event.message);
    ///   },
    /// );
    /// ```
    #[napi(
        ts_args_type = "project: string, selector: JsReleaseSelector, outputDir: string, variants?: string[], onProgress?: (err: Error | null, event: JsBuildEvent) => void",
        ts_return_type = "Promise<JsBuildOutput>"
    )]
    pub fn download_release_by_selector<'env>(
        &self,
        env: &'env Env,
        project: String,
        selector: JsReleaseSelector,
        output_dir: String,
        variants: Option<Vec<String>>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        let keyword = release_keyword(&selector);
        self.start_build(
            env,
            BuildOptions {
                project,
                git_ref: format!("release:{keyword}"),
                version: None,
                variants,
                output_dir,
                no_cache: None,
                approved_fork_commit: None,
                trust_fork: None,
                repo_path: None,
                include_uncommitted: None,
                from_repo: None,
                license: None,
                timeout_ms: None,
                step_timeout_ms: None,
                // A download is no build, whatever the instance's default
                container: Some(Either::A(false)),
                container_engine: None,
                signal: None,
            },
            on_progress,
        )
    }
}

impl Apvm {
    /// Start a build: [`build`](Self::build), once its options are read, and
    /// the positional methods, which build through it.
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `options` - What to build
    /// * `on_progress` - Optional JS progress callback
    ///
    /// # Errors
    ///
    /// When the call cannot be registered or the promise created; everything
    /// else rejects.
    fn start_build<'env>(
        &self,
        env: &'env Env,
        mut options: BuildOptions<'_>,
        on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
    ) -> napi::Result<PromiseRaw<'env, JsBuildOutput>> {
        let apvm = Arc::clone(&self.inner);
        let signal = given(options.signal);
        let license = given(options.license.take()).map(|name| {
            StoredLicense::named(env, name, texts_beside_license(&options, &apvm.registry))
        });
        let work = match (build_request(options, self.containers), &license) {
            (Err(refusal), None) => Err(refusal),
            // With a license, a refusal may quote its key: `run_build` rejects
            // with it once that is ruled out.
            (request, _) => Ok(run_build(apvm, request, license, on_progress)),
        };
        spawn_until(env, signal, work)
    }
}

/// The core build request of `options`, including per-call cache
/// overrides, the fork approval ([`fork_approval`]), then the local
/// repository and the other GitHub repository ([`build_sources`], which
/// `installBuild()` shares, so both refuse in the same order), last the time
/// limits ([`build_limits`]). Its `signal` is for the caller
/// ([`spawn_until`]), and so is its `license`, which has to be read from a
/// file ([`run_build`]).
///
/// # Arguments
///
/// * `options` - The JS build options
/// * `containers` - The instance's defaults, for a call without `container`
///
/// # Errors
///
/// The message of an `InvalidArg` rejection: both fork approvals, a
/// relative `repoPath`, `includeUncommitted: true` without `repoPath`, an
/// invalid `fromRepo`, `fromRepo` with `repoPath`, `fromRepo` with a
/// `release:` `gitRef`, a `containerEngine`, or a time limit out of range.
fn build_request(
    options: BuildOptions<'_>,
    containers: ContainerDefaults,
) -> Result<apvm_core::BuildRequest, String> {
    let approval = fork_approval(
        given(options.approved_fork_commit),
        given(options.trust_fork),
    )?;
    let (local, from_repo) = build_sources(
        given(options.repo_path),
        given(options.include_uncommitted),
        given(options.from_repo),
        &options.git_ref,
    )?;
    if given(options.container_engine).is_some() {
        return Err(ENGINE_OF_INSTANCE.to_string());
    }
    let limits = build_limits(options.timeout_ms, options.step_timeout_ms)?;
    Ok(
        apvm_core::BuildRequest::new(options.project, options.git_ref, options.output_dir)
            .version(options.version)
            .variants(options.variants.unwrap_or_default())
            .no_cache(options.no_cache.unwrap_or(false))
            .fork_approval(approval)
            .local(local)
            .from_repo(from_repo)
            .limits(limits)
            .container(containers.request(given(options.container))),
    )
}

/// Every text in `options` that a build may show, store or repeat in an error,
/// as given, under its option's name: none may hold a stored license key
/// ([`license::read`]). A project apvm knows is left out: it is no key, and is
/// shown in any case.
///
/// # Arguments
///
/// * `options` - The JS build options, their `license` taken
/// * `registry` - The projects apvm knows
fn texts_beside_license(options: &BuildOptions<'_>, registry: &ProjectRegistry) -> Vec<Given> {
    // Every field is named, so that a new one is not forgotten.
    let BuildOptions {
        project,
        git_ref,
        version,
        variants,
        output_dir,
        no_cache: _,
        approved_fork_commit,
        trust_fork: _,
        repo_path,
        include_uncommitted: _,
        from_repo,
        license: _,
        timeout_ms: _,
        step_timeout_ms: _,
        container: _,
        // Refused, and never quoted
        container_engine: _,
        signal: _,
    } = options;
    let nullable = |option: &'static str, value: &Option<Either<String, Null>>| {
        given(value.clone()).map(|text| Given::option(option, text))
    };
    let unknown_project = registry.get(project).is_err();
    unknown_project
        .then(|| Given::option("project", project))
        .into_iter()
        .chain([
            Given::option("gitRef", git_ref),
            Given::option("outputDir", output_dir),
        ])
        .chain(version.iter().map(|text| Given::option("version", text)))
        .chain(
            variants
                .iter()
                .flatten()
                .map(|text| Given::option("variants", text)),
        )
        .chain(nullable("approvedForkCommit", approved_fork_commit))
        .chain(nullable("repoPath", repo_path))
        .chain(nullable("fromRepo", from_repo))
        .collect()
}

/// The core warm request of `options`. There is intentionally no output
/// directory and no cache-bypass knob — warming always delivers nothing
/// and consults + populates the cache. Its `signal` is for the caller
/// ([`spawn_until`]).
///
/// # Arguments
///
/// * `options` - The JS warm options
/// * `containers` - The instance's defaults, for a call without `container`
///
/// # Errors
///
/// The message of an `InvalidArg` rejection: both fork approvals, a
/// `fromRepo` (not `null`): such builds are never cached, a `license` (not
/// `null`, and never quoted), a `containerEngine`, or a time limit out of
/// range.
fn warm_request(
    options: WarmOptions<'_>,
    containers: ContainerDefaults,
) -> Result<apvm_core::WarmRequest, String> {
    if given(options.from_repo).is_some() {
        return Err(FROM_REPO_WARM.to_string());
    }
    if given(options.license).is_some() {
        return Err(LICENSE_WARM.to_string());
    }
    let approval = fork_approval(
        given(options.approved_fork_commit),
        given(options.trust_fork),
    )?;
    if given(options.container_engine).is_some() {
        return Err(ENGINE_OF_INSTANCE.to_string());
    }
    let limits = build_limits(options.timeout_ms, options.step_timeout_ms)?;
    Ok(
        apvm_core::WarmRequest::new(options.project, options.git_ref)
            .version(options.version)
            .variants(options.variants.unwrap_or_default())
            .fork_approval(approval)
            .limits(limits)
            .container(containers.request(given(options.container))),
    )
}

/// Read the license, if any, then run a build to completion, reporting
/// progress to `on_progress` if given.
///
/// A free function over a cloned `Arc`, not an `async fn(&self)` method: a
/// napi async method keeps a native borrow of the JS object until its future
/// ends, and when a worker thread's env is torn down first, napi-rs releases
/// that borrow off the JS thread and aborts the whole process (or it crashes
/// outright). Spawning this future from a synchronous method borrows nothing
/// past the call.
///
/// # Arguments
///
/// * `apvm` - The core instance
/// * `request` - What to build, or why the options were refused
/// * `license` - The license to put into the zip
/// * `on_progress` - Optional JS progress callback
///
/// # Errors
///
/// The core error, as a rejection ([`rejection`]), first of the license
/// ([`license::read`]); then `request`'s refusal (`InvalidArg`).
async fn run_build(
    apvm: Arc<apvm_core::Apvm>,
    request: Result<apvm_core::BuildRequest, String>,
    license: Option<StoredLicense>,
    on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
) -> Result<JsBuildOutput, Rejection> {
    let license = license::read(license)
        .await
        .map_err(|err| rejection(&err))?;
    let request = request.map_err(Rejection::invalid)?.license(license);
    let output = match on_progress {
        Some(callback) => {
            apvm.build(request, &JsProgressReporter::new(callback))
                .await
        }
        None => apvm.build(request, &apvm_core::NullReporter).await,
    };
    output
        .map(JsBuildOutput::from)
        .map_err(|err| rejection(&err))
}

/// Warm the cache to completion, reporting progress to `on_progress` if
/// given. A free function for the same reason as [`run_build`].
///
/// # Arguments
///
/// * `apvm` - The core instance
/// * `request` - What to warm
/// * `on_progress` - Optional JS progress callback
///
/// # Errors
///
/// The core error, as a rejection ([`rejection`]).
async fn run_warm(
    apvm: Arc<apvm_core::Apvm>,
    request: apvm_core::WarmRequest,
    on_progress: Option<ThreadsafeFunction<JsBuildEvent>>,
) -> Result<JsBuildOutput, Rejection> {
    let output = match on_progress {
        Some(callback) => {
            apvm.warm_cache(request, &JsProgressReporter::new(callback))
                .await
        }
        None => apvm.warm_cache(request, &apvm_core::NullReporter).await,
    };
    output
        .map(JsBuildOutput::from)
        .map_err(|err| rejection(&err))
}

/// A failed build or warm as its rejection ([`Rejection::core`]: the JS
/// code and details), the message of a fork PR or a local repository that
/// needs an approval, or of a time limit, ending with what to do
/// ([`retry_hint`]).
///
/// # Arguments
///
/// * `err` - The core error
fn rejection(err: &apvm_core::Error) -> Rejection {
    let mut rejection = Rejection::core(err);
    if let (Some(hint), Rejection::Coded { message, .. }) = (retry_hint(err), &mut rejection) {
        message.push_str(&hint);
    }
    rejection
}

/// How to approve, through `build()`'s options, the code of an approval
/// rejection ([`approval_hint`]; `warmCache()` shares `build()`'s options
/// and texts), and the option that gives a build stopped at a time limit
/// longer ([`limit_option`]). It names the methods that have it, as the
/// others (`buildFromPr()`, …) build through them.
///
/// # Arguments
///
/// * `err` - The core error
///
/// # Returns
///
/// The text the message ends with; `None` for any other error.
fn retry_hint(err: &apvm_core::Error) -> Option<String> {
    approval_hint(err, "build()").or_else(|| {
        limit_option(err).map(|option| longer_hint(option, "`build()` or `warmCache()`"))
    })
}

/// The rejection of a factory whose config is refused.
///
/// # Arguments
///
/// * `message` - Why
fn invalid_config(message: String) -> napi::Error {
    napi::Error::new(napi::Status::InvalidArg, message)
}

/// The `release:` keyword the core resolves for `selector` (see the core's
/// release-keyword list): pure, so the mapping is unit-tested.
fn release_keyword(selector: &JsReleaseSelector) -> &'static str {
    match selector {
        JsReleaseSelector::LatestStable => "latest-stable",
        JsReleaseSelector::PreviousStable => "previous-stable",
        JsReleaseSelector::Latest => "latest",
        JsReleaseSelector::PreviousLatest => "previous-latest",
    }
}

#[cfg(test)]
mod tests {
    use apvm_core::ContainerRequest;

    use super::*;

    /// [`super::build_request`] of an instance without defaults.
    fn build_request(options: BuildOptions<'_>) -> Result<apvm_core::BuildRequest, String> {
        super::build_request(options, ContainerDefaults::default())
    }

    /// [`super::warm_request`] of an instance without defaults.
    fn warm_request(options: WarmOptions<'_>) -> Result<apvm_core::WarmRequest, String> {
        super::warm_request(options, ContainerDefaults::default())
    }

    /// Build options for `pr:7` with these fork approvals.
    fn build_options(commit: Option<&str>, trust: Option<bool>) -> BuildOptions<'static> {
        BuildOptions {
            project: "wp-rocket".to_string(),
            git_ref: "pr:7".to_string(),
            version: Some("1.2.3".to_string()),
            variants: Some(vec!["x".to_string()]),
            output_dir: "/out".to_string(),
            no_cache: Some(true),
            approved_fork_commit: commit.map(|commit| Either::A(commit.to_string())),
            trust_fork: trust.map(Either::A),
            repo_path: None,
            include_uncommitted: None,
            from_repo: None,
            license: None,
            timeout_ms: None,
            step_timeout_ms: None,
            container: None,
            container_engine: None,
            signal: None,
        }
    }

    /// Warm options for `pr:7` with these fork approvals.
    fn warm_options(commit: Option<&str>, trust: Option<bool>) -> WarmOptions<'static> {
        WarmOptions {
            project: "wp-rocket".to_string(),
            git_ref: "pr:7".to_string(),
            version: None,
            variants: None,
            approved_fork_commit: commit.map(|commit| Either::A(commit.to_string())),
            trust_fork: trust.map(Either::A),
            from_repo: None,
            license: None,
            timeout_ms: None,
            step_timeout_ms: None,
            container: None,
            container_engine: None,
            signal: None,
        }
    }

    #[test]
    fn build_options_map_onto_the_core_request() {
        let sha = "c".repeat(40);
        let request = build_request(build_options(Some(&sha), None)).unwrap();
        assert_eq!(request.project, "wp-rocket");
        assert_eq!(request.git_ref, "pr:7");
        assert_eq!(request.version.as_deref(), Some("1.2.3"));
        assert_eq!(request.variants, ["x"]);
        assert_eq!(request.output_dir, std::path::PathBuf::from("/out"));
        assert!(request.no_cache);
        assert_eq!(request.fork_approval, apvm_core::ForkApproval::Commit(sha));
        let trusted = build_request(build_options(None, Some(true))).unwrap();
        assert_eq!(trusted.fork_approval, apvm_core::ForkApproval::Any);
        let plain = build_request(build_options(None, None)).unwrap();
        assert_eq!(plain.fork_approval, apvm_core::ForkApproval::Deny);
        let both = build_request(build_options(Some("c"), Some(true)));
        assert!(both.unwrap_err().contains("cannot be combined"));
    }

    #[test]
    fn builds_and_warms_get_the_default_limits() {
        let defaults = apvm_core::BuildLimits::default();
        assert!(defaults.build.is_some() && defaults.step.is_some());
        let build = build_request(build_options(None, None)).unwrap();
        assert_eq!(build.limits, defaults);
        let warm = warm_request(warm_options(None, None)).unwrap();
        assert_eq!(warm.limits, defaults);
    }

    #[test]
    fn builds_and_warms_take_their_own_limits() {
        let limits = apvm_core::BuildLimits {
            build: Some(std::time::Duration::from_millis(90_000)),
            step: Some(std::time::Duration::from_millis(1_500)),
        };
        let mut options = build_options(None, None);
        options.timeout_ms = Some(Either::A(90_000.0));
        options.step_timeout_ms = Some(Either::A(1_500.0));
        assert_eq!(build_request(options).unwrap().limits, limits);
        let mut options = warm_options(None, None);
        options.timeout_ms = Some(Either::A(90_000.0));
        options.step_timeout_ms = Some(Either::A(1_500.0));
        assert_eq!(warm_request(options).unwrap().limits, limits);
    }

    #[test]
    fn builds_and_warms_refuse_a_limit_out_of_range() {
        let mut options = build_options(None, None);
        options.timeout_ms = Some(Either::A(0.0));
        let err = build_request(options).unwrap_err();
        assert!(err.starts_with("`timeoutMs` must be"), "{err}");
        let mut options = warm_options(None, None);
        options.step_timeout_ms = Some(Either::A(f64::NAN));
        let err = warm_request(options).unwrap_err();
        assert!(err.starts_with("`stepTimeoutMs` must be"), "{err}");
    }

    #[test]
    fn builds_and_warms_refuse_an_engine_of_their_own() {
        let podman = || Some(Either::A("podman".to_string()));
        let mut build = build_options(None, None);
        let mut warm = warm_options(None, None);
        (build.container_engine, warm.container_engine) = (podman(), podman());
        assert_eq!(build_request(build).unwrap_err(), ENGINE_OF_INSTANCE);
        assert_eq!(warm_request(warm).unwrap_err(), ENGINE_OF_INSTANCE);
        let mut build = build_options(None, None);
        build.container_engine = Some(Either::B(Null));
        assert!(build_request(build).is_ok(), "null is absent");
    }

    #[test]
    fn builds_and_warms_run_in_a_container_only_when_asked() {
        let podman = ContainerDefaults::of(Some(&ApvmConfig {
            container: Some(true),
            container_engine: Some("podman".to_string()),
            ..ApvmConfig::default()
        }))
        .unwrap();
        let any = Some(ContainerRequest::new());
        let its = Some(ContainerRequest::new().engine(Some(apvm_core::container::Kind::Podman)));
        let plain = ContainerDefaults::default();
        for (defaults, asked, expected) in [
            (plain, None, None),
            (plain, Some(Either::B(Null)), None),
            (plain, Some(Either::A(false)), None),
            (plain, Some(Either::A(true)), any),
            (podman, Some(Either::A(false)), None),
            (podman, Some(Either::A(true)), its),
        ] {
            let mut options = build_options(None, None);
            options.container = asked;
            let build = super::build_request(options, defaults).unwrap();
            assert_eq!(build.container, expected, "{defaults:?}");
            let mut options = warm_options(None, None);
            options.container = asked;
            let warm = super::warm_request(options, defaults).unwrap();
            assert_eq!(warm.container, expected, "{defaults:?}");
        }
    }

    #[test]
    fn build_options_map_the_local_repository() {
        let root = if cfg!(windows) { "C:\\repo" } else { "/repo" };
        assert_eq!(
            build_request(build_options(None, None)).unwrap().local,
            None
        );
        let mut options = build_options(None, Some(true));
        options.repo_path = Some(Either::A(root.to_string()));
        options.include_uncommitted = Some(Either::A(true));
        let request = build_request(options).unwrap();
        assert_eq!(
            request.local,
            Some(apvm_core::LocalSource::new(root).uncommitted(true))
        );
        // The approval options approve an untrusted repository too.
        assert_eq!(request.fork_approval, apvm_core::ForkApproval::Any);
        // `null` is absent, as for the approvals.
        let mut options = build_options(None, None);
        options.repo_path = Some(Either::A(root.to_string()));
        options.include_uncommitted = Some(Either::B(Null));
        let request = build_request(options).unwrap();
        assert_eq!(request.local, Some(apvm_core::LocalSource::new(root)));
        let mut options = build_options(None, None);
        options.repo_path = Some(Either::B(Null));
        options.include_uncommitted = Some(Either::A(false));
        assert_eq!(build_request(options).unwrap().local, None);
    }

    #[test]
    fn build_options_refuse_an_unusable_local_repository() {
        let mut relative = build_options(None, None);
        relative.repo_path = Some(Either::A("repo".to_string()));
        let err = build_request(relative).unwrap_err();
        assert!(err.contains("must be an absolute path"), "{err}");
        let mut alone = build_options(None, None);
        alone.include_uncommitted = Some(Either::A(true));
        let err = build_request(alone).unwrap_err();
        assert!(err.contains("requires `repoPath`"), "{err}");
        // Both approvals still refused, whatever the repository.
        let mut both = build_options(Some("c"), Some(true));
        both.repo_path = Some(Either::A("/repo".to_string()));
        assert!(
            build_request(both)
                .unwrap_err()
                .contains("cannot be combined")
        );
    }

    #[test]
    fn build_options_map_the_other_repository() {
        assert_eq!(
            build_request(build_options(None, None)).unwrap().from_repo,
            None
        );
        let mut options = build_options(None, Some(true));
        options.from_repo = Some(Either::A("Owner/Repo.git".to_string()));
        let request = build_request(options).unwrap();
        assert_eq!(
            request.from_repo.map(|repo| repo.full_name()).as_deref(),
            Some("Owner/Repo")
        );
        // The approval options approve another owner's repository too.
        assert_eq!(request.fork_approval, apvm_core::ForkApproval::Any);
        // `null` is absent.
        let mut options = build_options(None, None);
        options.from_repo = Some(Either::B(Null));
        assert_eq!(build_request(options).unwrap().from_repo, None);
    }

    #[test]
    fn build_options_refuse_an_unusable_other_repository() {
        let refused = |from_repo: &str, edit: fn(&mut BuildOptions)| {
            let mut options = build_options(None, None);
            options.from_repo = Some(Either::A(from_repo.to_string()));
            edit(&mut options);
            build_request(options).unwrap_err()
        };
        let err = refused("https://github.com/o/r", |_| {});
        assert!(err.starts_with("`fromRepo`: Invalid repository"), "{err}");
        let err = refused("o/r", |o| {
            o.repo_path = Some(Either::A("/repo".to_string()))
        });
        assert!(
            err.contains("`fromRepo` and `repoPath` cannot be combined"),
            "{err}"
        );
        let err = refused("o/r", |o| o.git_ref = "release:latest-stable".to_string());
        assert!(err.contains("can't build a `release:` `gitRef`"), "{err}");
        // A `null` repoPath is absent: no conflict.
        let mut options = build_options(None, None);
        options.from_repo = Some(Either::A("o/r".to_string()));
        options.repo_path = Some(Either::B(Null));
        assert!(build_request(options).is_ok());
    }

    #[test]
    fn build_options_report_the_other_repository_conflict_before_the_path() {
        // A path relative on every platform: the conflict is reported, not
        // the path, as `installBuild()` does.
        for path in ["repo", ""] {
            let mut options = build_options(None, None);
            options.from_repo = Some(Either::A("o/r".to_string()));
            options.repo_path = Some(Either::A(path.to_string()));
            let err = build_request(options).unwrap_err();
            assert!(
                err.starts_with("`fromRepo` and `repoPath` cannot be combined"),
                "{path:?}: {err}"
            );
        }
    }

    #[test]
    fn warm_options_refuse_another_repository() {
        let mut options = warm_options(None, None);
        options.from_repo = Some(Either::A("o/r".to_string()));
        assert_eq!(
            warm_request(options).unwrap_err(),
            FROM_REPO_WARM.to_string()
        );
        // Even an invalid name: it is not a warm option at all.
        let mut options = warm_options(None, None);
        options.from_repo = Some(Either::A(String::new()));
        assert_eq!(
            warm_request(options).unwrap_err(),
            FROM_REPO_WARM.to_string()
        );
        let mut options = warm_options(None, None);
        options.from_repo = Some(Either::B(Null));
        assert!(warm_request(options).is_ok());
    }

    #[test]
    fn warm_options_refuse_a_license_without_repeating_it() {
        for value in ["reseller", "fakekey1", ""] {
            let mut options = warm_options(None, None);
            options.license = Some(Either::A(value.to_string()));
            // The whole text: so no part of the value is in it.
            assert_eq!(
                warm_request(options).unwrap_err(),
                "`license` is not a `warmCache()` option: a license goes only into a delivered \
                 zip, and warming the cache delivers none"
            );
        }
        let mut options = warm_options(None, None);
        options.license = Some(Either::B(Null));
        assert!(warm_request(options).is_ok());
    }

    #[test]
    fn every_text_beside_a_license_is_checked_under_its_option() {
        let registry = ProjectRegistry::with_known_projects();
        let text = |value: &str| Some(Either::A(value.to_string()));
        let options = |project: &str| BuildOptions {
            project: project.to_string(),
            repo_path: text("/repo"),
            from_repo: text("o/r"),
            ..build_options(Some("c0ffee"), None)
        };
        let known = vec![
            Given::option("gitRef", "pr:7"),
            Given::option("outputDir", "/out"),
            Given::option("version", "1.2.3"),
            Given::option("variants", "x"),
            Given::option("approvedForkCommit", "c0ffee"),
            Given::option("repoPath", "/repo"),
            Given::option("fromRepo", "o/r"),
        ];
        assert_eq!(
            texts_beside_license(&options("wp-rocket"), &registry),
            known
        );
        // Only a project apvm does not know could be a key.
        let mut unknown = vec![Given::option("project", "nope")];
        unknown.extend(known);
        assert_eq!(texts_beside_license(&options("nope"), &registry), unknown);
        // `null` and absent options hold nothing.
        let mut bare = build_options(None, None);
        bare.version = None;
        bare.variants = None;
        bare.repo_path = Some(Either::B(Null));
        assert_eq!(texts_beside_license(&bare, &registry), known_refs());
    }

    /// What the options that are always there hold in [`build_options`].
    fn known_refs() -> Vec<Given> {
        vec![
            Given::option("gitRef", "pr:7"),
            Given::option("outputDir", "/out"),
        ]
    }

    #[test]
    fn warm_options_map_onto_the_core_request() {
        let sha = "c".repeat(40);
        let request = warm_request(warm_options(Some(&sha), Some(false))).unwrap();
        assert_eq!(
            (request.project.as_str(), request.git_ref.as_str()),
            ("wp-rocket", "pr:7")
        );
        assert_eq!(request.fork_approval, apvm_core::ForkApproval::Commit(sha));
        let trusted = warm_request(warm_options(None, Some(true))).unwrap();
        assert_eq!(trusted.fork_approval, apvm_core::ForkApproval::Any);
        let plain = warm_request(warm_options(None, None)).unwrap();
        assert_eq!(plain.fork_approval, apvm_core::ForkApproval::Deny);
        let both = warm_request(warm_options(Some("c"), Some(true)));
        assert!(both.unwrap_err().contains("cannot be combined"));
    }

    #[test]
    fn null_fork_options_are_absent() {
        // `err.commit` is `null` for an unknown commit: passing it on with
        // `trustFork: true` must not count as both approvals.
        let mut options = build_options(None, Some(true));
        options.approved_fork_commit = Some(Either::B(Null));
        let request = build_request(options).unwrap();
        assert_eq!(request.fork_approval, apvm_core::ForkApproval::Any);
        let mut options = warm_options(Some("c"), None);
        options.trust_fork = Some(Either::B(Null));
        let request = warm_request(options).unwrap();
        assert_eq!(
            request.fork_approval,
            apvm_core::ForkApproval::Commit("c".into())
        );
        let mut options = build_options(None, None);
        options.approved_fork_commit = Some(Either::B(Null));
        options.trust_fork = Some(Either::B(Null));
        let request = build_request(options).unwrap();
        assert_eq!(request.fork_approval, apvm_core::ForkApproval::Deny);
    }

    /// A fork PR without approval, its commit known or not.
    fn fork_pr(commit: Option<String>) -> apvm_core::Error {
        apvm_core::Error::ForkNotApproved {
            pr: 7,
            head_repo: Some("someone/r".to_string()),
            head_label: Some("someone:x".to_string()),
            commit,
            in_container: false,
        }
    }

    #[test]
    fn a_fork_pr_rejection_says_how_to_approve_it() {
        let known = fork_pr(Some("c".repeat(40)));
        let Rejection::Coded {
            code,
            message,
            props,
        } = rejection(&known)
        else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "ForkNotApproved");
        assert!(message.starts_with(&known.to_string()), "{message}");
        assert!(
            message.ends_with("or `trustFork: true` (any commit)"),
            "{message}"
        );
        assert!(message.contains("retry `build()` with `approvedForkCommit` set to"));
        assert_eq!(props, crate::error::core_error_props(&known));
        let unknown = fork_pr(None);
        let Rejection::Coded { message, .. } = rejection(&unknown) else {
            panic!("a coded rejection");
        };
        assert!(
            message.ends_with(". Only `trustFork: true` approves it (in `build()`)"),
            "{message}"
        );
    }

    #[test]
    fn an_untrusted_repository_rejection_says_how_to_approve_it() {
        let err = apvm_core::Error::LocalRepoNotTrusted {
            path: std::path::PathBuf::from("/repo"),
            origin: None,
            reason: Box::new(apvm_core::git::UntrustedReason::NoOrigin),
            commit: "c".repeat(40),
            in_container: false,
        };
        let Rejection::Coded {
            code,
            message,
            props,
        } = rejection(&err)
        else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "LocalRepoNotTrusted");
        assert_eq!(
            message,
            format!(
                "{err}. To build it, retry `build()` with `approvedForkCommit` set to \
                 `err.commit` (this commit only) or `trustFork: true` (any commit)"
            )
        );
        assert_eq!(props, crate::error::core_error_props(&err));
    }

    #[test]
    fn a_stale_approval_names_where_the_current_commit_is() {
        let stale = |current: Option<String>| apvm_core::Error::ForkApprovalStale {
            pr: 7,
            approved: "a".repeat(40),
            current,
        };
        let known = stale(Some("c".repeat(40)));
        let Rejection::Coded { message, .. } = rejection(&known) else {
            panic!("a coded rejection");
        };
        assert_eq!(message, format!("{known} (`err.current`)"));
        assert_eq!(retry_hint(&stale(None)), None);
    }

    #[test]
    fn a_stale_local_approval_says_how_to_approve_the_new_commit() {
        let err = apvm_core::Error::LocalApprovalStale {
            path: std::path::PathBuf::from("/repo"),
            approved: "a".repeat(40),
            current: "c".repeat(40),
        };
        let Rejection::Coded {
            code,
            message,
            props,
        } = rejection(&err)
        else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "LocalApprovalStale");
        assert_eq!(
            message,
            format!(
                "{err}. To build the new commit, review it and retry `build()` with \
                 `approvedForkCommit` set to `err.current`"
            )
        );
        assert_eq!(props, crate::error::core_error_props(&err));
    }

    #[test]
    fn a_source_repo_rejection_says_how_to_approve_it() {
        let not_trusted = |commit: Option<String>| apvm_core::Error::SourceRepoNotTrusted {
            repo: "someone/wp-rocket".to_string(),
            reference: "pr:1".to_string(),
            commit,
            in_container: false,
        };
        let known = not_trusted(Some("c".repeat(40)));
        let Rejection::Coded {
            code,
            message,
            props,
        } = rejection(&known)
        else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "SourceRepoNotTrusted");
        assert_eq!(
            message,
            format!(
                "{known}: retry `build()` with `approvedForkCommit` set to `err.commit` \
                 (this commit only) or `trustFork: true` (any commit)"
            )
        );
        assert_eq!(props, crate::error::core_error_props(&known));
        let unknown = not_trusted(None);
        let Rejection::Coded { message, .. } = rejection(&unknown) else {
            panic!("a coded rejection");
        };
        assert_eq!(
            message,
            format!("{unknown} (`trustFork: true` in `build()`)")
        );
    }

    #[test]
    fn a_stale_source_repo_approval_names_where_the_current_commit_is() {
        let stale = |current: Option<String>| apvm_core::Error::SourceRepoApprovalStale {
            repo: "someone/wp-rocket".to_string(),
            approved: "a".repeat(40),
            current,
        };
        let known = stale(Some("c".repeat(40)));
        let Rejection::Coded { code, message, .. } = rejection(&known) else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "SourceRepoApprovalStale");
        assert_eq!(message, format!("{known} (`err.current`)"));
        // No commit to name: only `trustFork` approves it.
        let unknown = stale(None);
        let Rejection::Coded { code, message, .. } = rejection(&unknown) else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "SourceRepoApprovalStale");
        assert_eq!(
            message,
            format!("{unknown} (`trustFork: true` in `build()`)")
        );
        assert!(
            message.contains("its commit is unknown: only an approval of any commit builds it"),
            "{message}"
        );
    }

    #[test]
    fn a_build_stopped_at_a_limit_says_how_to_give_it_longer() {
        for (step, option) in [
            (Some("npm ci".to_string()), "stepTimeoutMs"),
            (None, "timeoutMs"),
        ] {
            let limit = std::time::Duration::from_secs(1800);
            let err = apvm_core::Error::BuildTimedOut { limit, step };
            let Rejection::Coded { code, message, .. } = rejection(&err) else {
                panic!("a coded rejection");
            };
            assert_eq!(code, "BuildTimedOut");
            let advice = format!(
                "{err}. To give it longer, raise the option `{option}` (milliseconds) of \
                 `build()` or `warmCache()`"
            );
            assert_eq!(message, advice);
        }
        // The longest limit there is: no advice that cannot be followed.
        let err = apvm_core::Error::BuildTimedOut {
            limit: std::time::Duration::from_secs(24 * 60 * 60),
            step: None,
        };
        assert_eq!(rejection(&err), Rejection::core(&err));
    }

    #[test]
    fn other_rejections_keep_the_core_message() {
        let stale = apvm_core::Error::ForkApprovalStale {
            pr: 7,
            approved: "a".repeat(40),
            current: None,
        };
        let missing = apvm_core::Error::ProjectNotFound("nope".to_string());
        for err in [stale, missing] {
            assert_eq!(rejection(&err), Rejection::core(&err), "{err}");
            assert_eq!(retry_hint(&err), None, "{err}");
        }
    }

    #[test]
    fn every_selector_maps_to_a_distinct_core_keyword() {
        // These exact strings are what the core recognizes; any other text
        // after `release:` is taken as a literal tag name.
        let keywords = [
            release_keyword(&JsReleaseSelector::LatestStable),
            release_keyword(&JsReleaseSelector::PreviousStable),
            release_keyword(&JsReleaseSelector::Latest),
            release_keyword(&JsReleaseSelector::PreviousLatest),
        ];
        assert_eq!(
            keywords,
            [
                "latest-stable",
                "previous-stable",
                "latest",
                "previous-latest"
            ]
        );
    }
}

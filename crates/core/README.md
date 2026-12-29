# APVM Core

The core library for the **Automation Plugin Version Manager**. This crate contains all the heavy logic: git operations, GitHub API integration, build orchestration, version detection, and release downloads. It is consumed by both the [CLI](../cli/README.md) and the [NAPI bindings](../napi/README.md).

Design principles:

- **Core builds artifacts** — handles git, builds, version detection
- **Caching is built in** — with `Config::cache_enabled` (the default), builds and release downloads are served from and stored to the [`apvm-storage`](../storage/) cache at `Config::cache_dir`; cache failures always degrade to a normal build, never an error — and an unusable cache is reported (see [Cache status](#cache-status))
- **No default paths** — consumers supply the cache directory (the CLI and Node bindings default to `~/.apvm/cache`)

## Quick Start

```rust,ignore
use apvm_core::{Apvm, BuildRequest, NullReporter};
use apvm_config::Config;
use std::path::PathBuf;

// Create config with an explicit cache directory (caching on by default)
let config = Config::new(PathBuf::from("/var/lib/myapp/cache"));
let apvm = Apvm::new(config)?;

// BackWPup: explicit version (defaults to 9.99.99 when omitted), artifacts delivered to the output directory
let request = BuildRequest::new("backwpup", "pr:123", "/output")
    .version(Some("5.1.0".to_string()));
let output = apvm.build(request, &NullReporter).await?;

// WP Rocket: version auto-detected from source
let output = apvm
    .build(BuildRequest::new("wp-rocket", "pr:456", "/output"), &NullReporter)
    .await?;

// Provenance: was this served from the cache?
println!("from cache: {}", output.from_cache());
for artifact in &output.result.artifacts {
    println!("  {} ({})", artifact.filename, artifact.origin);
}
```

## Architecture

```
apvm-core/src/
├── lib.rs          Main Apvm struct (entry point)
├── error.rs        Error types (thiserror-based)
├── config_io.rs    Configuration file load/save helpers
├── license.rs      License (validated; Debug shows only its name, errors never the key), LicenseFile, LicenseError
├── license/
│   ├── names.rs        The names of zips that hold a key
│   ├── store.rs        LicenseStore: the private file of stored licenses
│   └── store/
│       ├── access.rs   Who may use that file (mode, owner)
│       └── default.rs  The default license, in a file of its own
├── maintenance.rs  CacheMaintenance — the `apvm cache` actions, shared by every front end
├── cache_status.rs CacheStatus — whether the cache is usable, and how a build opens it
├── build/          Build system
│   ├── mod.rs          Re-exports, VersionRequirement overview
│   ├── context.rs      BuildContext (shared build state)
│   ├── runner.rs       BuildRunner (command execution)
│   ├── result.rs       BuildResult, ProducedArtifact
│   ├── progress.rs     ProgressReporter trait + implementations
│   ├── fs.rs           Filesystem helpers (zip, collect artifacts)
│   └── plugins/        Per-plugin builder implementations
│       ├── mod.rs          Builder trait, VersionRequirement
│       ├── bwu.rs          BackWPup builder
│       ├── wpr.rs          WP Rocket builder
│       └── imagify.rs      Imagify builder
├── deploy.rs       Build → package → install on WordPress sites (declared_packages, build_package, install_build)
├── deploy/
│   └── private_dir.rs  A build's private `0700` directory (locked while held) and the sweep of abandoned ones
├── commands/       High-level command implementations
│   ├── mod.rs          Re-exports
│   ├── build.rs        BuildCommand + BuildRequest (full build orchestration)
│   ├── cache.rs        Artifact-cache decisions (lookups, reuse, warming)
│   ├── build_target.rs The repository a build clones (registry, or another GitHub repository)
│   ├── deadline.rs     BuildLimits and how work is stopped at a limit
│   ├── checked_out.rs  Steps shared by builds with a checked-out tree (identity, version, builder, artifacts)
│   ├── checkout.rs     Checking out a resolved ref by its exact kind, verified (pinned for another repository)
│   ├── from_repo.rs    Guards of builds from another GitHub repository (`from_repo`)
│   ├── licensed.rs     Licensed builds: a license added to the delivered copy only
│   ├── local_build.rs  Builds from a developer's local repository (`--repo`)
│   ├── trust.rs        Trust gate for code not from the registry repository's owner
│   └── turn.rs         Whether a build starts now or waits for an identical one
├── git/            Git operations
│   ├── mod.rs          Re-exports, `is_full_sha`
│   ├── auth.rs         Token auth for HTTPS git through the command's environment only
│   ├── command.rs      `git` isolated from the caller's repository (location variables such as GIT_DIR removed)
│   ├── local.rs        LocalRepo: a developer's clone, opened read-only for local builds
│   ├── local/
│   │   ├── resolve.rs      LocalRepo::resolve (local ref → LocalRef)
│   │   ├── trust.rs        LocalRepo::trust (is it the registry owner's code?)
│   │   ├── clone.rs        The temporary clone a local build runs in
│   │   ├── overlay.rs      `--uncommitted` overlay: captured changes replayed on the clone
│   │   └── overlay/
│   │       ├── tracked.rs      Staged + unstaged changes, written as a binary patch
│   │       ├── patch_scan.rs   Bounded-memory scan of that patch (paths, symlinks)
│   │       └── clone_links.rs  Final symlink check on the clone
│   ├── github_repo.rs  GitHubRepo: strict `OWNER/REPO` (github.com only, no URLs)
│   ├── remote.rs       Remote queries without a clone (pre-clone ref resolution)
│   ├── repository.rs   Low-level git commands
│   ├── resolver.rs     RefResolver (ref → ResolvedRef), tag keywords, is_prerelease_tag
│   ├── workspace.rs    BuildWorkspace (temp dir management)
│   ├── token.rs        GitHub token resolution from multiple sources
│   └── testutil.rs     Local `file://` repositories for tests (test-only)
├── github/         GitHub API integration
│   ├── mod.rs          Re-exports
│   ├── client.rs       GitHubClient (octocrab wrapper)
│   ├── models.rs       PullRequest, Release, ReleaseAsset, RepoMeta
│   └── fake.rs         A local fake GitHub API for tests: one status, or routes (test-only)
└── projects/       Project management
    ├── mod.rs          Re-exports
    ├── registry.rs     ProjectRegistry, Project definitions, plugin_hints, project_for_slug
    └── hints.rs        Builder declarations → apvm-sites ProjectHints
```

Unit tests sit inline (`#[cfg(test)] mod tests`) or, when large, in a `tests.rs` beside the module
(`deploy/tests.rs`, `deploy/private_dir/tests.rs`, `git/local/clone/tests.rs`,
`git/local/overlay/tests.rs`). End-to-end tests live in `tests/`: `build_e2e`, `cache_e2e` and
`local_build_e2e` against local git repositories; `imagify_build_e2e` clones the real repository
over the network and is `#[ignore]` (run explicitly).

## Main Entry Point: `Apvm`

The `Apvm` struct is the primary interface. It holds the config, GitHub client, project registry, and token source.

Every constructor makes `config.cache_dir` absolute against the current directory (`config_io::pin_cache_dir`), so a process that later changes directory keeps using the same cache, and the open store is reused across builds.

```rust,ignore
use apvm_core::Apvm;

// Synchronous constructor (uses only config token)
let apvm = Apvm::new(config)?;

// The same for async code (never blocks the runtime)
let apvm = Apvm::new_async(config).await?;

// Async constructor (resolves token from env/gh CLI)
let apvm = Apvm::new_with_token_resolution(config).await?;

// Check token state
apvm.has_token();            // bool
apvm.token_source();         // Option<&str>
```

The async constructors wait at most 10 s for a missing cache that another process has locked (the first build then creates it), and need a runtime with I/O and time enabled; `Apvm::new` waits without a limit.

### `Apvm::download_release()`

Downloads pre-built assets from a GitHub Release, bypassing the clone → build pipeline entirely. The version is always derived from the release tag — there is no version parameter.

Accepts a [`ReleaseSelector`] value to specify either an exact tag or a dynamic keyword:

```rust,ignore
use apvm_core::{Apvm, ReleaseSelector, NullReporter};

// Specific release tag
let output = apvm
    .download_release("backwpup", ReleaseSelector::Tag("5.6.8"), None, "/tmp/output", &NullReporter)
    .await?;

// Latest stable release (non-prerelease, non-draft)
let output = apvm
    .download_release("backwpup", ReleaseSelector::LatestStable, None, "/tmp/output", &NullReporter)
    .await?;

// Specific variants only
let output = apvm
    .download_release("backwpup", ReleaseSelector::LatestStable, Some(&["free", "pro-en"]), "/tmp/output", &NullReporter)
    .await?;
```

### `ReleaseSelector`

Typed enum for selecting which GitHub Release to download. Defined at the crate root so it is available as `apvm_core::ReleaseSelector`.

| Variant          | Resolves to                                                           |
|------------------|-----------------------------------------------------------------------|
| `Tag(&str)`      | A specific release tag, e.g., `"5.6.8"`, `"v5.6.8"`                  |
| `LatestStable`   | Latest non-prerelease, non-draft release (`releases/latest` endpoint) |
| `PreviousStable` | Second non-prerelease, non-draft release                              |
| `Latest`         | Very latest non-draft release (includes prereleases)                  |
| `PreviousLatest` | Second non-draft release                                              |

The enum derives `Debug`, `Clone`, `Copy`, `PartialEq`, and `Eq`, and implements `Display` for human-readable descriptions.

Internally, `to_git_ref()` converts the selector to the `release:xxx` string consumed by `BuildCommand`. For example, `ReleaseSelector::LatestStable` becomes `"release:latest-stable"`.

References:
- [`GET /repos/{owner}/{repo}/releases/latest`](https://docs.github.com/en/rest/releases/releases#get-the-latest-release)
- [`GET /repos/{owner}/{repo}/releases`](https://docs.github.com/en/rest/releases/releases#list-releases)

### Token Resolution

When using `new_with_token_resolution`, the token is resolved in this order:

1. `config.github_token` (explicit)
2. `GITHUB_TOKEN` environment variable
3. `GH_TOKEN` environment variable
4. `gh auth token` command ([gh CLI](https://cli.github.com/) ≥ 2.17.0), killed and skipped after 10 s
5. gh CLI config file (`~/.config/gh/hosts.yml`)

Implemented in `git::token::resolve_github_token()`.

## Build System

### Build Pipeline

The build pipeline is orchestrated by `BuildCommand` and follows these phases:

```
Preflight → Cache → [WaitForBuild → Cache] → Clone → Checkout → [Cache] → DependencyCheck → PreBuild → Setup → Build → BuildHook → PostBuild → CollectArtifacts
```

The first `Cache` phase is the pre-clone fast path: when the resolved commit
is fully cached, the pipeline stops there and delivers the cached artifacts.
`WaitForBuild` runs only while [another build makes the same artifacts](#identical-builds-run-once).
The post-checkout `[Cache]` pass reuses whichever requested variants are
already cached at the authoritative version and builds only the rest.

For release downloads (e.g., `release:5.6.8`), the pipeline short-circuits to:

```
Preflight → Cache → ReleaseDownload
```

(`ReleaseDownload` is skipped entirely when every requested asset is cached.)

A [local-repository build](#local-repository-builds) never uses the cache or GitHub:

```
Clone → Checkout → DependencyCheck → PreBuild → Setup → Build → BuildHook → PostBuild → CollectArtifacts
```

### `BuildContext`

Shared state for a build operation, carrying the plugin name, version, variants, output directory, and workspace reference.

### `BuildRunner`

Executes shell commands (npm, composer, gulp, etc.) through the [child-process layer](#child-processes), and build hooks, streams stdout/stderr to the progress reporter, and collects results. Commands inherit apvm's environment except the variables that point git at another repository (`git::REPOSITORY_ENV_VARS`: git exports `GIT_DIR` and others to hooks, so a build started from one would work on the caller's repository instead of the clone) and those named with `without_env(names)` (credential variables for code not from the registry repository, see [Trust gate](#trust-gate-forkapproval)). `step_limit(Some(limit))` stops each setup, build or tool-install command that takes longer (`Error::BuildTimedOut`; for an optional tool only a warning). `used_php()` is the PHP those commands run with: `composer --version`'s, else `php --version`'s, asked in the workspace above the clone for 10 s at most; `None` without an answer, never an error.

### `BuildResult` and `ProducedArtifact`

```rust,ignore
pub struct BuildResult {
    pub artifacts: Vec<ProducedArtifact>,
    pub build_dir: PathBuf,
    pub version: String,
    pub variants_built: Vec<String>,
}

pub struct ProducedArtifact {
    pub variant_id: Option<String>, // None for single-output plugins
    pub path: PathBuf,
    pub filename: String,
    pub size: u64,
    pub origin: ArtifactOrigin,     // Cache | Built | Downloaded
}
```

`ArtifactOrigin` records where each delivered file came from, so consumers can
report provenance precisely — including partial builds where some variants
were reused from the cache and others were built fresh.

### Progress Reporting

The `ProgressReporter` trait allows consumers to receive build events:

```rust,ignore
pub trait ProgressReporter: Send + Sync {
    fn report(&self, event: &BuildEvent);
}
```

Built-in implementations:

- **`ClosureReporter`** — wraps an `Fn(&BuildEvent)` closure (used by CLI)
- **`NullReporter`** — discards all events (used in tests)

`BuildEvent` is an enum with variants for each phase/step lifecycle event, command output, warnings, and success/failure. `SystemBuild` holds facts about a build on this system, for the consumer to word: `untrusted` (code of others, approved), `windows_way` (this is Windows, and the plugin is packaged in another way there: `Builder::has_windows_way`), `presence` (the engine for a container that can be recommended, for any of its reasons or because this is Windows, where it is for every plugin: usable, silent, absent, or a Docker that works with another engine; `None` when none can, and no engine was asked), and `php: Some(PhpDiffers { used, lowest, pinned, container })` when it runs with another PHP than the plugin's lowest one (`Requires PHP` of `Builder::main_file` in the checkout). `pinned` is the PHP Composer picks libraries for instead of `used`: `config.platform.php` of the plugin's `composer.json`. A newer `used` is not reported when `pinned` is not above `lowest`. `container` is the PHP a container would have, if that helps. The event comes at most once, right before the first command, and only for a request with `advise(Some(Advisor))` (default `None`: no process is started for it). `Advisor::recommend(project, engine)` looks for an engine once for all its clones, for a second at most, and only with a reason; `Advisor::warn_only()` never does: for who declined a container or runs in one.

`BuildPhase` names the phases of the [pipeline](#build-pipeline). It is `#[non_exhaustive]`: a `match` in another crate needs a `_` arm, and `BuildPhase::ALL` lists every phase, to test that none is forgotten.

### Version Handling

The `VersionRequirement` enum controls how each plugin handles versions:

| Variant    | Behavior                                                         | Example            |
|------------|------------------------------------------------------------------|--------------------|
| `Required` | Version **must** be provided via parameter                       | BackWPup           |
| `Embedded` | Version is auto-detected from source code; parameter is ignored  | —                  |
| `Optional` | Version can be provided to override, or auto-detected if omitted | WP Rocket, Imagify |

Version detection helpers:

- `detect_wordpress_plugin_version(path)` — parses `Version:` header from PHP plugin files
- `detect_wordpress_readme_version(path)` — parses `Stable tag:` from `readme.txt`

### Plugin Builders

Each plugin implements the `Builder` trait:

```rust,ignore
pub trait Builder: Send + Sync {
    fn version_requirement(&self) -> VersionRequirement;
    fn default_version(&self) -> Option<&str>;
    fn has_variants(&self) -> bool;
    fn variants(&self) -> Vec<Variant>;
    fn default_variants(&self) -> Vec<String>;
    // WordPress plugin identity (defaults declare nothing):
    fn plugin_slug(&self, variant: Option<&str>) -> Option<&'static str>;
    fn variant_marker(&self, variant: &str) -> Option<VariantMarker>;
    fn family_traits(&self) -> Option<FamilyTraits>;
    // Files a local-repository build requires in its checkout (default: the
    // version source files; BackWPup: backwpup.php). Empty = local builds refused.
    fn identity_files(&self) -> Vec<&'static str>;
    // The file WordPress reads the plugin's headers from (default: None).
    fn main_file(&self) -> Option<&'static str>;
    // The file that carries a license (default: None, takes no license).
    fn license_file(&self, license: &License) -> Option<LicenseFile>;
    // Whether Windows packages it in another way (default: false; WP Rocket: true).
    fn has_windows_way(&self) -> bool;
    // A build in a Linux container, on any host (default: false, not possible).
    fn supports_container(&self) -> bool;
    // Its commands (default: setup_commands, then build_commands) and where they
    // leave each zip (default: none). `context` holds the container's paths.
    fn container_commands(&self, context: &BuildContext, version: &str, variants: &[&str]) -> Vec<BuildStep>;
    fn container_artifacts(&self, context: &BuildContext, version: &str, variants: &[&str]) -> Vec<ContainerArtifact>;
    // What only private repositories have of its libraries (default: none).
    fn private_libraries(&self) -> &'static [PrivateLibrary];
    // ... build hooks, dependency checks, etc.
}
```

A request with a [container](#builds-in-a-container) uses the three container methods. All three plugins support a container. `private_libraries` names what Composer needs from private repositories there: core fetches it on this machine with the token, which stays outside, and puts the archives that `composer.lock` names into Composer's cache. A checkout whose `composer.lock` does not name them is refused before an engine is asked (`Error::Build`).
In a container WP Rocket runs its Unix commands on every host, and Imagify first removes the zips its sources
came with and drops the development package `roave/security-advisories` from `composer.json`: with it Composer finds no solution for the plugin's lowest PHP.

Current implementations:

- **`BackWPupBuilder`** (`bwu.rs`) — multi-variant (free, pro-de, pro-en), version required by its build (defaults to `9.99.99`), supports GitHub Releases
- **`WpRocketBuilder`** (`wpr.rs`) — single output, version optional (detected from or rewritten into `wp-rocket.php`), the only one that takes a `License` (`licence-data.php`, upstream's file with the key and email filled in)
- **`ImagifyBuilder`** (`imagify.rs`) — single output, version optional (detected from or rewritten into `imagify.php`)

`ProjectRegistry::license_file(project, &license)` returns that file, or `LicenseError::NotSupported`. Its
`content` holds the key: never log it. [Licensed builds](#licensed-builds) put it into the zip. `takes_license(project)`
tells without a license at hand whether the plugin takes one (`false` for an unknown project).

### Plugin hints (site deployment)

Builders also declare what their zips install on a WordPress site: the plugin
slug per variant (`free` → `backwpup`, `pro-de`/`pro-en` → `backwpup-pro`,
`wp-rocket`, `imagify`), the marker file that tells same-slug variants apart
(`inc/Pro/License/License.php` containing `https://backwpup.de/` or
`https://backwpup.com/`), and the family traits of a multi-slug project
(BackWPup: conflicts when both are active, shared data).

`ProjectRegistry::plugin_hints()` (and `Apvm::plugin_hints()`) turns these
into a validated `apvm_sites::PluginHints`, projects in name order; builders
that keep the defaults are left out. `ProjectRegistry::project_for_slug(slug)`
finds the project that installs a slug (`backwpup-pro` → `backwpup`), and
`Project::plugin_slugs()` lists a project's slugs. The hint types are
re-exported from the crate root.

### Build → package → install (`deploy`)

`Apvm::declared_packages(project, variants)` gives the `apvm_sites`
build sources an install plans with (variant rules: a project with several
variants needs explicit ones; two of one slug are `variant_conflict`; a
single-variant project maps through its only variant);
`ProjectRegistry::declared_packages` gives the same without an instance
(no config, token or cache). A missing PR (GitHub 404), tag, branch or
commit is `Error::RefNotFound` (shown as `Git error: …`); a bare name is
only when every lookup confirmed it absent (a failed PR fetch or commit
check is returned as `Error::Git`, as is a tag keyword with too few tags).
`Apvm::build_package` builds once into a private temporary directory
(locked while held; first sweeping this user's `0700` `apvm-deploy-*`
dirs untouched for a day whose lock is free, which an interrupted run
left; Unix, links never followed, off the async thread) and
inspects each zip (slug must match the declaration); keep the returned
`BuiltPackages` until the plan it is bound to (`BuiltPackages::bind`) is
applied. `Apvm::install_build(&SiteManager, …)` runs plan → build → bind →
apply without prompts and returns `InstallBuildOutcome { report, build }`;
when no site would run a step it builds nothing (`build: None`, the plan's
report). A confirmation reason binding adds (`ConfirmedReasons::added`: a
network-wide restore, `network_restore`, or a sibling switch beyond the
site, `network_switch`, both from a built package's `Network` header)
stops it with `confirmation_required` unless
`allow_bind_confirmations` (`BuiltPackages::bind_gated(plan, allowed)`
is that gate, public for front ends that do not ask, such as napi's
`installBuild`). Front ends that confirm run the steps
themselves (the CLI's `wp install <PLUGIN> <GIT_REF>`), skipping the build
when `deploy::runs_steps(&plan)` is false and reporting
`deploy::unapplied(&plan, reporter)` instead. `BuildPackageRequest`
(`new(project, git_ref)` + `variants`, `version`, `no_cache`,
`fork_approval`, `local`, `from_repo`, `limits`, `license` setters) carries the build's [`ForkApproval`](#trust-gate-forkapproval)
(default `Deny`), an optional `LocalSource` and an optional `GitHubRepo`
(default `None`: the registry repository) to the build: a local install build is a [local repository build](#local-repository-builds)
(same trust check, never cached; the repository is opened when the build
starts), a `from_repo` one a [build from another repository](#builds-from-another-github-repository).
Its `limits` are the build's [time limits](#time-limits-and-cancelling); the
plan and the apply are not covered.
Its `license` makes the package a [licensed](#licensed-builds) one.
`request.check_license(&registry, cache_dir)` checks all it needs: the project
takes a license (`Error::License`), and the system's temporary directory, where
packages are built, is not in the cache directory (`Error::Config`, naming
`APVM_CACHE_DIR` and `TMPDIR`; `TMP` on Windows). Without a license it does
nothing. `install_build` and `build_package` call it first; a front end that
runs the steps itself calls it before it contacts any site. On this machine the licensed zip is only in the private directory,
and is removed with it. Its package is marked `PluginPackage::holding_secret`: no
site event or run log has its SHA-256, from which the key could be guessed
(`package.sha256()` and the message of `upload_corrupted` still have it).
Its `log_line()` is the run log's `build: …` line. It has
` approval any` / ` approval commit <sha7>` only when approved, then
` local '<dir>'[ +uncommitted]` only for a local build (the directory as
given, cut at 256 characters, quoted and escaped), then ` repo '<owner/repo>'`
only for another repository (as typed, quoted), then ` build-timeout <T>`
and/or ` build-step-timeout <T>` only for a limit other than its default
(`2 h`, `1500 ms`; `none` for no limit), then ` license '<name>'` only with a
license (never its email or key), then ` container yes` or ` container unless-release`
only with a container asked for (`container_use`).
Errors: `Error::Deploy(DeployError)`, with `code()`. `deploy::error_code(&Error)`
is the stable code front ends report for a failed build-and-install:
`DeployError::code()`, the sites error's code, `invalid_input` (unknown
project, repository, release or reference, missing token, `LocalRepo`,
`SourceRepoNotFound`, `InvalidSourceRepo`, `License` unless its file is locked
or unreadable), `not_approved`
(`deploy::NOT_APPROVED`: `ForkNotApproved`, `ForkApprovalStale`,
`LocalRepoNotTrusted`, `LocalApprovalStale`, `SourceRepoNotTrusted`,
`SourceRepoApprovalStale`), `build_timed_out` (`deploy::BUILD_TIMED_OUT`:
`BuildTimedOut`), else
`build_failed` (`deploy::BUILD_FAILED`). Tests run
the real `SiteManager` over apvm-sites' fake site (its `test-support`
feature, a dev-dependency only).

## Git Module

### `Repository`

Low-level git command wrapper. Executes `git` through the [child-process layer](#child-processes).

Operations: clone, fetch, checkout, get commit SHA, list tags, list branches.

**Token authentication** (`*_with_token`, `fetch_pull_head`, and `RemoteGit` with a token; HTTPS only; `BuildCommand` passes the token to git for private projects only, since GitHub refuses a bad token even on a public repository): the token is never put in a URL, a command argument or a file. Each git command gets it through its own environment as `GIT_CONFIG_COUNT` entries, which needs git ≥ 2.31 (probed once; an older git is refused): an `http.https://<host>/.extraheader` `Authorization: Basic base64(x-access-token:<token>)` header for the remote's configured host, `followRedirects=false` for that host (a redirect would carry the header to another host, so a redirected remote fails), and an empty `credential.helper` (no helper sees or stores it), with `GIT_TERMINAL_PROMPT=0` and an empty `GIT_ASKPASS` so a rejected token fails without prompting (with a "token was rejected" hint). Entries a caller already passes in `GIT_CONFIG_COUNT` are kept. Errors are redacted (raw and base64 token). Implemented in `git::auth`.

### `LocalRepo`

A developer's local clone, for local builds. `LocalRepo::open(path)` makes `path` absolute (`std::path::absolute`, no Windows `\\?\` prefix), requires a directory inside a git work tree (not bare, not inside `.git`) and returns its root (`rev-parse --show-toplevel`; a subdirectory or linked worktree resolves to its work-tree root), which must be absolute and valid UTF-8. Never writes to the repository: read-only plumbing with `GIT_OPTIONAL_LOCKS=0` (and `LC_ALL=C`, so git's messages can be matched: a `safe.directory` refusal keeps git's fix command). Errors: `Error::LocalRepo { path, reason }`. `LocalRepo::open_within(path, limits)` is the same, stopped at a build's [limits](#time-limits-and-cancelling) with `Error::BuildTimedOut` (step `resolve the reference`): a dead network mount answers neither `git`, which is killed, nor a read of the directory, which goes on in a blocking thread. Dropping the runtime waits for that thread; `Runtime::shutdown_timeout` does not.

`LocalRepo::resolve(git_ref)` → `LocalRef { source, sha }` (full commit SHA; `source` is `RefSource::Branch`/`Tag`/`Commit`, never a PR or release). `branch:X` → exactly `refs/heads/X`; `tag:X` → exactly `refs/tags/X` (peeled); existence is checked with `show-ref --verify`, so a branch literally named `refs/tags/X` never answers. `commit:X` (7–64 hex) → the commit object (objects only, like remote builds: a ref spelled like it never answers). Bare `X` → tag, else branch, else any revision git resolves to a commit (`HEAD`, `HEAD~2`, `origin/x`, a short SHA): **tag > branch > commit**, while remote builds try a hex-looking name as a commit first; a full 40/64-hex SHA is always the object. Peeling is `rev-parse --verify --quiet <rev>^{commit}` (no `--end-of-options`, which needs git ≥ 2.30: a revision starting with `-` is refused before git); its `git` calls also set `GIT_NO_LAZY_FETCH=1` (`commit:` lists local objects only, so never fetches). Refused before git, as `Error::Git` with a hint to build PRs without the local repo: `pr:`, `release:`, `tag:` keywords, unknown prefixes, empty input, a leading `-`, control characters, invalid branch/tag names. A missing ref is `Error::RefNotFound`, naming the repository. User input in messages is escaped.

`LocalRepo::clone_into(dest)` makes the build's temporary clone: `git -c clone.rejectShallow=false clone --config core.autocrlf=false --config core.eol=lf --config core.attributesFile= --no-hardlinks --dissociate --no-checkout --origin origin -- <root> <dest>` (overriding a user's `clone.rejectShallow`, which would refuse a shallow source, as a `-c` key that a git without the setting ignores; `core.autocrlf=false`/`core.eol=lf`/`core.attributesFile=` (empty: no global attributes file, XDG default included; the system `$(prefix)/etc/gitattributes` and `$GIT_DIR/info/attributes` are still read) persist in the clone, so a global `autocrlf=true`, `eol=crlf` or `* text eol=crlf` attribute can't build text with CRLF (committed `.gitattributes` `eol=` rules still win; an uncommitted one doesn't, as `git apply` writes the `--uncommitted` patch with the clone's committed attributes; only global config is neutralized: `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS` in apvm's environment override these pins) and the normalized uncommitted patch applies; `--origin` overrides a `clone.defaultRemoteName`) (no token, `GIT_NO_LAZY_FETCH=1`, exit status checked), then `git remote remove origin`. The clone shares nothing writable with the user's repository: objects are copied, never hardlinked, no `alternates` is inherited from a `--shared`/`--reference` source, and no remote points back (a build can't `git push` into it). From a **shallow** source git clones through its transport, which copies only what its branches, tags and `HEAD` reach. `check_out_in(clone, sha)` first requires the commit and all its objects (`has_commit`, then `rev-list --objects --no-walk --missing=print`): anything missing is `Error::LocalRepo` with a hint: for a shallow source (`rev-parse --is-shallow-repository`) "build a branch or tag, or run `git fetch --unshallow`", for a shallow partial one (`extensions.partialClone` or a `remote.*.promisor` true; its clone already fails, as the transport can't send unfetched blobs, so any clone failure of such a source keeps git's error plus the same hint, worded "if that reports missing objects" as the failure may be unrelated; for other sources it keeps git's error alone) both `--unshallow` and `--refetch`, else "probably a partial clone; run `git fetch --refetch` or use a full clone" (a partial commit's checkout would silently drop files). Then `checkout --detach <sha>` and `Repository::verify_head`. Every git command in the user's repository runs with `-c core.fsmonitor=false`, so a hook configured there never runs (`commit:` lookups are routed the same way via `expand_commit_with` for consistency; their `rev-parse --disambiguate`/`cat-file -t` never invoke it) (clean/smudge filters stay on, for git-lfs).

### `RefResolver`

Resolves a user-provided ref string (e.g., `"pr:123"`, `"develop"`, `"tag:latest-stable"`) into a concrete `ResolvedRef`:

```rust,ignore
pub struct ResolvedRef {
    pub input: String,              // As typed (e.g., "pr:123")
    pub source: RefSource,          // PR, Branch, Tag, Commit, Release
    pub git_ref: String,            // Branch/tag/SHA; a fork PR's `owner:branch` label
    pub commit_sha: Option<String>, // Full SHA, when known before cloning
    pub fork: Option<ForkInfo>,     // Fork PRs (or unknown head repo): head repo + label + trusted_owner
}
```

`ForkInfo { head_repo, head_label, trusted_owner }`: `trusted_owner` is `false` when resolved; the build sets it (`trust::mark_trusted_owner`) when the API's `head.repo.full_name` is `<registry owner>/<repo>` ([trust gate](#trust-gate-forkapproval)).

`detailed_description()` reads `PR #123 (branch: feature/x)` or, for a fork, `PR #1177 (fork: owner:branch)`.

### Tag Keywords

`resolve_tag_keyword()` handles dynamic tag resolution using [`git tag --sort=-creatordate`](https://git-scm.com/docs/git-for-each-ref#_field_names):

| Keyword            | Logic                                                    |
|--------------------|----------------------------------------------------------|
| `latest-stable`    | First tag not matching `is_prerelease_tag()`             |
| `previous-stable`  | Second tag not matching `is_prerelease_tag()`            |
| `latest`           | First tag in the sorted list (any kind)                  |
| `previous-latest`  | Second tag in the sorted list                            |

`is_prerelease_tag(tag)` returns `true` if the lowercased tag contains `-alpha`, `-beta`, or `-rc`.

### `BuildWorkspace`

Manages a temporary directory for build operations, removed when the workspace is dropped. A killed build tool may still create a file at that moment, so a removal that fails with "directory not empty" is tried again for up to 1 s, blocking. `new(namespace, url, token)` names the clone directory after the URL's last segment; `with_repo_name(namespace, source, repo_name, token)` takes the name explicitly (one normal path component, else `Error::Build`): local builds pass the registry repository's name, never the user's directory name, which builders splice into shell commands. The temp directory is made `0700` (Unix), as the sources may be private; `restrict_to_owner()`, which did that for some builds, is deprecated; `clone_local(&LocalRepo)` clones through `LocalRepo::clone_into`.

### `GitHubRepo`

A github.com repository typed as `OWNER/REPO` (to build from another repository). `parse` is strict: no URL, host or spaces; exactly one `/`; `OWNER` 1–39 of `[A-Za-z0-9-]`, not starting with `-`; `REPO` 1–100 of `[A-Za-z0-9._-]` after one trailing `.git` is dropped, not `.`/`..`. A refusal (`InvalidGitHubRepo`) shows the input cut and escaped. `full_name()`, `eq_ignore_case(owner, repo)`.

### Token Resolution

`resolve_github_token()` implements the 5-source token resolution chain (see above).

`is_valid_token_format()` validates known GitHub token prefixes (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`), exported as `KNOWN_TOKEN_PREFIXES`. The same check vets `gh auth token` output (a single whitespace-free token), so a fine-grained `github_pat_` token stored in `gh` is picked up too.

## GitHub Module

### `GitHubClient`

Wraps [octocrab](https://docs.rs/octocrab/0.55) with methods for:

| Method                        | Description                                          | API Endpoint |
|-------------------------------|------------------------------------------------------|-------------|
| `get_pull_request()`          | Fetch PR metadata                                    | [`GET /repos/{owner}/{repo}/pulls/{pull_number}`](https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request) |
| `get_repository()`            | `RepoMeta` (canonical `full_name`, `private`, `default_branch`); `None` on 404; a missing or invalid field is an error | [`GET /repos/{owner}/{repo}`](https://docs.github.com/en/rest/repos/repos#get-a-repository) |
| `get_release_by_tag()`        | Fetch release by tag, returns `None` on 404          | [`GET /repos/{owner}/{repo}/releases/tags/{tag}`](https://docs.github.com/en/rest/releases/releases#get-a-release-by-tag-name) |
| `get_latest_stable_release()` | Latest non-prerelease, non-draft release             | [`GET /repos/{owner}/{repo}/releases/latest`](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) |
| `get_previous_stable_release()` | Second stable release                              | [`GET /repos/{owner}/{repo}/releases`](https://docs.github.com/en/rest/releases/releases#list-releases) (filtered) |
| `get_latest_release_any()`    | Latest non-draft release (includes prereleases)      | List releases, filtered |
| `get_previous_release_any()`  | Previous non-draft release                           | List releases, filtered |

The shared `get_nth_release(owner, repo, index, stable_only)` method underpins the list-based methods: it fetches up to 30 releases via `list().per_page(30).send()`, filters out drafts (and optionally prereleases), then takes the item at `index`.

### Models

- **`PullRequest`** — number, title, base/head branches, URL
- **`Release`** — tag name, assets list, prerelease/draft flags
- **`ReleaseAsset`** — name, download URL, size
- **`RepoMeta`** — canonical `full_name` (`GitHubRepo`), `private`, `default_branch` (a valid branch name)

## Commands Module

### `BuildCommand` and `BuildRequest`

The high-level build orchestrator, driven by a `BuildRequest` (project, git
ref, output directory, optional version/variants, the per-call cache
override `no_cache`, `fork_approval`, `local: Option<LocalSource>`,
`from_repo: Option<GitHubRepo>`, the [`limits`](#time-limits-and-cancelling), a
[`license`](#licensed-builds), [`advise`](#progress-reporting) and
[`container`](#builds-in-a-container)). A request with `local` takes the [local pipeline](#local-repository-builds)
right after the project/platform/version checks; one with `from_repo`
[builds from that repository](#builds-from-another-github-repository).
Otherwise it:

1. Validates the project exists in the registry
2. Checks if the ref is a release keyword and resolves it via the GitHub API
3. Checks if the ref is a plain release tag and serves/downloads its assets (cache-aware)
4. Resolves the ref to a commit **before** cloning, applies the [trust gate](#trust-gate-forkapproval), then tries the cache fast path. A hit requires the commit **and** version to match; when the version isn't known statically (a source-versioned plugin built without `--ver`), it is detected pre-clone by fetching just the plugin's version file at the commit (no clone), so a repeat build of the same commit still hits the cache
5. Falls through to git-based builds (clone → checkout → build → collect), reusing any cached variants and warming the cache afterwards. That write starts once the artifacts are delivered and is waited for at most 60 s (e.g. another process holds the cache lock); then the build succeeds with a `Warning` that it may not be cached

### Identical builds run once

A build that misses the cache takes a build lock per variant (project, version, full commit, variant), kept in the cache directory, and holds it until its cache write ended or was given up. If others hold the lock of **every** variant it still misses, it waits for them, whether they run in this process or another one:

- It reports `WaitForBuild` once (`Waiting for another build of backwpup v9.99.99 @ 1dceea8`), looks in the cache every 500 ms and holds no lock meanwhile. When everything is there it delivers it (origin `Cache`): the same files for both callers.
- When the other build ends without a result (failed, stopped, killed, not stored), one of the waiting builds takes over. After two such builds the rest stop waiting and all build.
- The wait counts for the [build limit](#time-limits-and-cancelling) and takes at most a quarter of it, or the step limit if shorter: 15 min by default (a missing limit counts as its default). Then it reports one `Warning` and builds in the time left. So a build that needs more than three quarters of its limit can time out after a full wait: raise the limit, or set `no_cache`.

With a variant left that nobody builds, it does not wait but builds all it misses. Whatever goes wrong with the locks fails no build: one that cannot be used (read-only directory, a file system without locks, no answer within 10 s) means building without one.

Neither waiting nor making others wait: `no_cache`, builds that are never stored (`local`, `from_repo`, an untrusted fork PR, cache off), release downloads, and a build whose version is only known after the checkout (GitHub did not give the version file). On network drives locks may not work, and the lock directory is private to its owner, so a cache shared by several users is not deduplicated between them: such builds run side by side, as do those next to an apvm before 3.7.0.

### Time limits and cancelling

Every build and warm has two limits: 1 h in all, 30 min per step (`BuildLimits::default()`). `.limits(BuildLimits { build, step })` on `BuildRequest`, `WarmRequest` and, for the build of an install (`Apvm::build_package`, `Apvm::install_build`), `BuildPackageRequest` changes them: each an `Option<Duration>`, `None` for no limit. Zero is `Error::Config` before any work (`install_build`: before any site is contacted). What reaches a limit is stopped and ends with `Error::BuildTimedOut { limit, step }`; whichever limit comes first gives the error. An install stopped this way has changed no site.

Builds, warms and installs need a Tokio runtime with time enabled (`enable_all`): on one without, they panic. With both limits `None` that is still so whenever the cache is on: closing it has a wait of its own.

- **`build`** covers the call from its start to the delivery of the artifacts, opening the cache included. What follows delivery is outside it, so a delivered build is never reported as timed out: the cache write and closing the cache (at most 90 s in all). For a warm the cache write is the result, so it is inside. Time spent [waiting for another build](#identical-builds-run-once) counts.
- **`step`** is what each step may take; every one starts anew. `BuildTimedOut::step` names it (`None`: the build limit):

| Step | Covers |
|---|---|
| `resolve the reference` | each GitHub or git lookup before the clone; local builds: opening the repository, the ref, the trust check, the snapshot of uncommitted changes |
| `clone` | clone and fetch |
| `check out` | everything from there to the verified commit, uncommitted changes included |
| the builder's label | each tool install, setup or build command |
| `download the release` | all assets together |
| `add the license` | inspecting the built zip, with a `license` only; writing the licensed one is not interrupted |
| `write the cache` | warms only |

Two steps do not end the build at their limit: an optional tool that is not installed in time is a `Warning`, and a version not found in time before the clone is read after it. Looking a build up in the cache and waiting for another build count for `build` only.

So everything a build waits for is limited: GitHub, git, downloads, build commands, the cache, other builds. Not limited:

- Rust code without an `await` (a builder's hooks, zipping, copying to the output directory): it is not interrupted, a limit is noticed when it returns;
- what an install does around its build: preparing the temporary directory, inspecting the zips;
- what a caller does before the call. The CLI asks its questions outside every limit, and opens a `--repo` clone first, with [`LocalRepo::open_within`](#localrepo): the same limits, on a clock of its own.

To cancel a build, drop its future (e.g. `tokio::select!`, `JoinHandle::abort`). Stopped either way:

- the running step's [process tree](#child-processes) is killed, except a process whose parent had already exited and, on Windows, everything but the command itself;
- the temporary workspace is removed (on Windows, files still open may stay), and nothing of the build writes to the output directory any more. Zips put there before the stop stay, complete, but may not be all of them: ignore them;
- a cache write under way goes on in the background from its own copies (a warm's fails once its workspace is gone): the build is cached completely or not at all.

### Trust gate (`ForkApproval`)

Building runs the repository's own scripts (npm, composer) as the user. Code from the project's registry repository (branches, tags, commits, same-repo PRs) is trusted, and so is code from any other `github.com` repository of the registry repository's owner (`Project::owner`, `wp-media` today; exact login, ASCII case ignored, so `wp-media-x` doesn't match): a fork PR whose head repository (the API's `head.repo.full_name`: exactly `owner/repo`) it owns builds as a same-repo PR (no approval, credentials kept, cached and warmable), but its checkout stays pinned to the resolved head; a deleted head repository stays untrusted. Other code (a fork PR of another owner, `ResolvedRef::fork` without `trusted_owner`; an untrusted local repository, [below](#local-trust-check)) needs the caller's approval, set with `.fork_approval(..)` on `BuildRequest` (`WarmRequest` keeps the setter for API compatibility only: an untrusted fork PR warm is always refused with `Error::Cache`, since such builds are never cached):

| `ForkApproval` | Untrusted fork PR outcome |
|---|---|
| `Deny` (default) | `Error::ForkNotApproved { pr, head_repo, head_label, commit, in_container }` |
| `Commit(sha)` | Builds only if `sha` is the PR's full resolved head SHA (40/64 hex, either case; no prefix); otherwise, or when the head SHA is unknown, `Error::ForkApprovalStale { pr, approved, current }` |
| `Any` | Builds whatever the commit |

`ensure_fork_approved(&resolved, &approval)` (pure) runs right after `ReferenceResolved` is reported and before the cache, so a fully cached untrusted fork PR needs approval too; on refusal nothing is served, cloned or run. Approvals are never stored. The cache holds no trust (keys are project + commit + version), so untrusted fork builds are never stored in it and skip post-checkout partial reuse (`trust::is_cacheable`); otherwise a `commit:<sha>` build or partial reuse could serve fork-built code unapproved. Warming an untrusted fork PR is refused with `Error::Cache` right after `ReferenceResolved`, before the gate (such a warm gains nothing: anything cached at its commit came from a trusted build). An approved untrusted fork PR's build commands run without the credential variables (`BuildRunner::without_env`): `GITHUB_TOKEN`, `GH_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, `COMPOSER_AUTH`, `NPM_TOKEN`, `NODE_AUTH_TOKEN` and `SSH_AUTH_SOCK` (the SSH agent, also used for site deployment). Not a sandbox: the scripts run as the user, and every other environment variable (cloud credentials included) and the user's files stay reachable (SSH keys, `~/.apvm/config.json`, `~/.apvm/cache`, `gh`'s login). **Checkout:** every PR is fetched from `refs/pull/<N>/head` into `refs/apvm/pull/<N>` and checked out detached at the resolved head SHA if the clone has it (`Repository::has_commit`), else at the fetched tip with a `Warning` (same-repo PR) or `Error::Git` (any fork PR, trusted owner or not: only the resolved, approved commit builds; a fork PR whose head commit is unknown is refused too); `Repository::verify_head` then fails with `checked out <a> but expected <b>` before any reuse or build (commit refs are verified too).

#### Local trust check

`LocalRepo::trust(&project, sha)` → `LocalTrust::Trusted` or `Untrusted(UntrustedRepo { path, origin, reason })` (plan §4.1); every [local build](#local-repository-builds) runs it before anything is cloned or run. A URL is trusted when it is `github.com/<registry owner>/<any repo>` (owner ASCII case ignored; any accepted form below). First match wins:

| Check (read-only git, `GIT_OPTIONAL_LOCKS=0`) | `UntrustedReason` |
|---|---|
| `git config --get remote.origin.url` exits 1 | `NoOrigin` |
| `git ls-remote --get-url origin` (first URL, `insteadOf` applied, no network) is not `github.com/<registry owner>/*` | `ForeignOrigin { url }` |
| a local branch whose tip is `sha` (from `for-each-ref`, full `%(refname)`) has a `branch.<name>.merge` of `refs/pull/<N>/head` or `/merge` (`N` decimal, > 0), as `gh pr checkout` of a fork PR that disallows maintainer edits, when the fork isn't already a remote (or a hand setup), leaves; even when `origin` is the owner's (its PR refs serve heads written in outside forks) | `PullRequestCheckout { branch, pr }` |
| such a branch has a `branch.<name>.remote` other than `origin`/`.` whose `ls-remote --get-url` is not `github.com/<registry owner>/*` (a name starting with `-` is never passed to git: foreign), e.g. `gh pr checkout` of a fork PR that allows maintainer edits or whose fork is already a remote (remote = the fork) | `ForeignTracking { branch, remote, url }` |

URLs read, with a strict grammar so the host is the one git connects to: `https://[userinfo@]host[:443]/owner/repo`, `ssh://[userinfo@]host[:22]/owner/repo`, `git://host[:9418]/owner/repo`, scp-style `[user@]host:owner/repo`; optional `.git` and trailing `/`; lowercase scheme; userinfo is RFC 3986 unreserved, sub-delims, `:` (not for `ssh://`: no password there, and git splits host:port at its first `:`; scp user: unreserved), never starting with `-`; a `\r` in git's output is kept, so refused. Anything else is foreign (a false prompt is safe): `?`, `#`, `\`, whitespace or non-ASCII anywhere (`https://evil.com#@github.com/…` connects to evil.com), `%` in userinfo (git decodes `ssh://` URLs first: `ssh://evil.com%2f@github.com/…` reaches evil.com), a second `@`, other schemes (`http://`, `file://`) or ports, local paths, extra path segments, other hosts incl. `www.github.com` and GitHub Enterprise. URLs in `origin`/`url` carry no credentials: userinfo is removed before the query and fragment are cut, and a removed part that is not plain userinfo (e.g. contains `%`) shows as `***@`; a tracked remote given as a URL is shown the same way. A short `sha` or any failed git read is `Error::Git`, never trusted. A heuristic, not a boundary: fork code fetched by hand without tracking, merged into another branch, checked out as a detached `HEAD` (`git checkout <PR commit>`), or an older commit of a PR branch is not detected.

`ensure_local_approved(&trust, sha, &approval)` (pure) reuses `ForkApproval`: `Trusted` always passes; untrusted passes with `Any` or `Commit` of exactly `sha` (full, either case; with uncommitted changes still `HEAD`'s commit), else `Error::LocalRepoNotTrusted { path, origin, reason: Box<UntrustedReason>, commit, in_container }`. Its message escapes the path, origin, remote and branch.

### Local repository builds

`BuildRequest::new(project, git_ref, out).local(Some(LocalSource::new(dir).uncommitted(bool)))` builds `git_ref` from a local clone (`commands::local_build`, plan §4):

1. `LocalRepo::open(dir)` → `resolve(git_ref)` (local refs only) → `ReferenceResolved` (a `Branch`/`Tag`/`Commit` `ResolvedRef`, never a fork).
2. With `uncommitted`: the ref must be `HEAD`'s commit (else `Error::LocalRepo`), checked before any approval question. A `ForkApproval::Commit` must name the resolved commit even for a trusted repository (else `Error::LocalApprovalStale { path, approved, current }`: the ref moved after the approval).
3. `trust` + `ensure_local_approved` with the request's `fork_approval`: an unapproved untrusted repository is `Error::LocalRepoNotTrusted`, before anything is cloned or run. With `uncommitted`: `HEAD` re-checked, then `snapshot(sha)` (diffed against that SHA, not the name `HEAD`); skipped paths are reported as `Warning`s. Files whose name says that they hold a license key (`license::names`: `*-licensed-*.zip`, `.apvm-licensed-*.tmp`, any case) are never taken from the work tree: an untracked or newly added one is skipped (`OverlayWarning::LicensedZip`), a committed one is built as committed (`LicensedZipChange` if it differs); one written while the changes are read is `Error::LocalRepo`.
4. `BuildWorkspace::with_repo_name(project, root, project.repo, None)` + `clone_local` (`Clone` phase), then `check_out_in` (`Checkout` phase), `Overlay::apply` (always with `uncommitted`, even empty: it re-checks every symlink) with its `OverlayStats::summary()` `Warning`.
5. Identity check: every `Builder::identity_files()` must be a file in the checkout, else `Error::LocalRepo` "…is not a <project> repository"; an empty list is refused too.
6. Version resolution, optional version override, build and collect to `output_dir` (shared with registry builds: `commands::checked_out`). An approved untrusted repository builds without `CREDENTIAL_ENV_VARS`.

The user's repository is only read. Never cached: no lookup, reuse or store; `Apvm::build` doesn't even open the cache, and `BuildCommand::execute(…, warm_cache = true)` with `local` is `Error::Cache`. No GitHub call and no token (a private project builds without one). `BuildOutput::local = Some(LocalOrigin { repo_dir, uncommitted })` (the work-tree root).

### Builds from another GitHub repository

`BuildRequest::new(project, git_ref, out).from_repo(Some(GitHubRepo::parse("owner/repo")?))` builds a registered project from another github.com repository, e.g. a GitHub Security Advisory's temporary private fork (`commands::from_repo`, plan S7–S13):

1. Refused before any network call: with `local` (`Error::InvalidSourceRepo`), when warming (`Error::Cache`), and a `release:` ref (`InvalidSourceRepo`; `is_release_ref(git_ref)` is the same check, public for front ends).
2. `GitHubClient::get_repository`: 404 → `Error::SourceRepoNotFound` (missing, or private and hidden from the token); other failures propagate (`Error::GitHub`). The **canonical** `full_name` (after renames and transfers) makes the target: clone URL `https://github.com/<full_name>.git`, GitHub's default branch and visibility, no releases. The project's own repository (ASCII case ignored) is `InvalidSourceRepo` ("drop --from-repo"). Trusted only when the canonical owner is the registry owner (`trust::is_trusted_owner`, S16): a repository transferred out of the owner is untrusted. `PrivateRepoNoToken` is checked on the target, not the registry project; git gets the token only when GitHub says the target is private.
3. The ref is resolved in the target (`pr:` numbers are the target's). A `tag:` keyword (`tag:latest`, …) downloads the target's tags (`RemoteGit::tags_by_creatordate`: a shallow tags-only fetch into a temporary bare repository) before any approval; nothing of it is checked out or run. A ref without a full commit SHA is refused (`Error::Git`) before it is reported. Gates after `ReferenceResolved`, in order: `ensure_source_repo_approved` (untrusted owner: `SourceRepoNotTrusted` / `SourceRepoApprovalStale`, same `ForkApproval`), then `ensure_fork_approved` (a fork PR inside the target whose head another owner holds). One `Commit(sha)` passes both. Nothing is cloned or run before.
4. Never cached, trusted or not: no fast path, no partial reuse, no store (`BuildTarget::caches`); `Apvm::build` doesn't open the cache.
5. `BuildWorkspace::with_repo_name(project, url, project.repo, token-if-private)`, cloned with `--no-checkout` (`clone_repo_without_checkout`): the default branch's tip, unapproved, never reaches the work tree nor a checkout filter (git-lfs' smudge); no default-branch checkout or pull either. **Every** checkout is pinned to the resolved commit and verified: a branch, tag or commit is checked out detached at it (a commit the clone lacks, e.g. after a force push, is `Error::Git`, never the moved tip); any PR (same-repo or fork) builds only its resolved head.
6. Identity check after checkout (`checked_out::ensure_identity`, shared with local builds): `InvalidSourceRepo` "Repository '<owner/repo>' is not a <project> repository: … missing at <sha7>". An untrusted owner's code builds without `CREDENTIAL_ENV_VARS`; a trusted one keeps them.

`BuildOutput::from_repo = Some(<canonical owner/repo>)`; `description()` ends with ` (repo: <owner/repo>)`.

### Licensed builds

`BuildRequest::new("wp-rocket", git_ref, out).license(Some(License::new(name, email, key)?))` delivers one zip with that license in it, `wp-rocket-<version>-licensed-<name>.zip`, on Unix `0600`. Every source works, `no_cache` too (`commands::licensed`):

1. `BuildCommand::produce` takes the license out of the request. Refused before any work: a project that takes none (`LicenseError::NotSupported`), a warm, and an output directory in the cache directory (`Error::Cache`; real paths are compared, with the cache off too): there `ArtifactStore::repair` could take the zip for a cached build.
2. The pipeline above runs as without a license, only into a private temporary folder. It never sees the license: cache keys, locks and stored files are the same, a cached zip is reused for any license, and identical builds share one run whatever their licenses.
3. That zip is inspected (`PluginPackage::inspect`; `Error::Sites` when it is no plugin zip). Then its copy with the plugin's license file replaced, or added, is written to the output directory under its final name, complete or not at all. The zip without the license never gets there.
4. `StepCompleted` (`Added license '<name>'`) and `BuildSucceeded` with the delivered path follow. `BuildOutput::license` is the license's name; an artifact's `origin` still says whether the plugin was built or cached.

**Never store a licensed zip:** `to_source_artifacts()` and `to_source_artifacts_filtered()` return nothing for it, and storing nothing is an error, so check `output.license` first. A kill can leave an `apvm-license-*` folder without a key in the temporary directory, or, within milliseconds, an `.apvm-licensed-*.tmp` with the key in the output directory; both are private to you.

**Keep the output directory outside a clone built with `uncommitted`:** zips built before are packed as any untracked file, and in a very small plugin one of them can make the inspection refuse the new zip as ambiguous.

### Builds in a container

`.container(Some(ContainerRequest::new().engine(Option<Kind>)))` on `BuildRequest`, `WarmRequest` and `BuildPackageRequest` runs the build commands in a container of Docker or Podman, with the lowest PHP the plugin supports (`commands::container`, `build::container`). Everything else stays on this machine and works as described above. `.unknown_engine()` is for a choice this apvm does not know (`Failure::UnknownEngine` once an engine is needed: not for a release or a cached build).

- **Advice for a build on the system:** `.advise(Some(Advisor))` on the same three requests (field `advisor`, default `None`) lets `BuildEvent::SystemBuild` say whether a container could be used instead. It changes nothing that is built.
- **Where to build** is one rule for all front ends, `Placement::choose(asked, default, inside)`: what the user asked for, else the default, which inside a container means the system (`SystemInsideContainer`: worth a note).
- **Never on the system instead.** A plugin without a container build is refused, and an apvm that runs in a container itself (`Error::Container`): before any work, and by `install_build` before any site. A front end that runs the steps of an install itself calls `BuildPackageRequest::check_possible` before that, which also refuses a system build that this platform cannot do.
- **A release that is downloaded is no build:** a container asked for changes nothing then, and neither that nor a platform the plugin cannot be built on (`PlatformUnsupported`) is a reason to refuse. `may_download_release` tells what may be one, `BuildPackageRequest::container_use` the same for a plan and the log line: `release:…`, and a version such as `5.6.8` if the project has releases. A version without a release is a build, so it is refused after that lookup; `install_build` then has planned, but changed no site.
- **Untrusted code needs the same approval** as on the system ([trust gate](#trust-gate-forkapproval)), asked for before the clone and before any engine, and is never cached. In there its scripts cannot read this machine's files, keys or token, but they reach the internet and your network, and the zip still holds that code. The refusals say so (`in_container` of `ForkNotApproved`, `LocalRepoNotTrusted` and `SourceRepoNotTrusted`, new in 3.10.0: patterns and literals outside the crate that name every field need it).
- **Private libraries** (BackWPup has three) go in too, also for untrusted code once it is approved: then only their default branches and tags, after a `BuildEvent::Warning`. A `local` build uses the token for them, and only for them. `Error::Build` names a repository that the token cannot read.
- **Podman's own settings** (`volumes`, `mounts`, `devices` in `containers.conf`; `mounts.conf`) can put something of this machine into every container. Untrusted code is then refused before its sources go in, whatever was approved (`Error::Container` with reason `hostMounts`); trusted code is built. Not told is what looks like the container's own, above all this machine's `/sys`, and, where it is mounted with `ptmxmode=666` (NixOS, or Podman itself runs in a container), its `/dev/pts` if no terminal is open at the start; one opened later appears. A line of `mounts` in a place where apvm has a folder of the container's own, such as `/dev/shm`, stops every build (reason `start`; the text names the setting).
- **Limits** of memory (4 GiB) and processes (2 048) are left out where the engine cannot set them (`container::run::Unlimited`), after a `BuildEvent::Warning`.
- **An engine is asked once, and only when something is to be built:** never for what the cache or a release has.
- **The cache keeps both kinds apart** by a mark at the end of the version, `3.24.5+apvm-container`: no hit, reuse or wait across them. It is seen in the folders of the cache only; results and events have the plain version. Such a version cannot be asked for (`is_safe_version`; `version_defect` says why), and one over 49 characters is built but not cached in a container (a `Warning`). What an earlier apvm cached serves the system only; an earlier apvm sees the marked entries as versions like others and never asks for one.
- **`BuildOutput::container`** is `Some` for such a build, also from the cache, which does not record more: `php` and `engine` are then `None`. If only some variants were cached, they are those of the variants built now. `None` for a release's assets.

### `BuildOutput`

The return type of a successful build:

```rust,ignore
pub struct BuildOutput {
    pub result: BuildResult,                // Artifacts + version
    pub resolved_ref: ResolvedRef,          // Git ref metadata
    pub commit: String,                     // Full SHA
    pub commit_short: String,               // 7-char SHA
    pub branch: String,                     // Checked-out branch
    pub version_override: Option<VersionOverride>, // Set if the source version was rewritten
    pub local: Option<LocalOrigin>,         // Local-repository builds only
    pub from_repo: Option<String>,          // Builds from another GitHub repository only
    pub license: Option<String>,            // Name of the license in the zip; set: the zip holds its key
    pub container: Option<ContainerOrigin>, // Builds in a container only: its PHP and engine, if known
}
```

`BuildRequest`, `WarmRequest` and `BuildOutput` are not `#[non_exhaustive]`: struct literals outside the crate must list every field (`local` since 3.4.0, `from_repo` since 3.5.0, `limits` of both requests since 3.6.0, `license` of `BuildRequest` and `BuildOutput` since 3.8.0, `container` of all three and `advisor` of both requests since 3.10.0), so prefer the requests' `new` and setters.

Helper methods: `description()` renders a human-readable summary (e.g.
`PR #123 (branch: feature/x) @ a1b2c3d`; `… (repo: owner/repo)` for another
repository), and `from_cache()` is `true` when every delivered
artifact came from the cache (a partial build is `false`).

## Cache Maintenance

`maintenance::CacheMaintenance` is the single implementation of the
`apvm cache` actions — `usage`, `clean`, `clear`, `gc`, `verify`, `repair`.
The CLI (`apvm cache`) and the Node bindings (`ApvmCache`) are thin adapters
over it, so they cannot drift apart. It works on a cache directory directly (no `Apvm`, no GitHub
client) and ignores `cache_enabled`.

- **Validates first:** a bad `CleanRequest` (`older_than` spec, `project`)
  fails whether or not the cache exists.
- **Only real caches:** a directory is a cache only if it holds the cache
  database. Missing or empty → every action returns `Ok(None)` and nothing is
  created. Someone else's data (`ForeignDirectory`), a lost database
  (`MissingDatabase`), a regular file, an empty path, or a path that can't be
  inspected are errors — never "empty".
- **Repair resets in place:** `repair()` resets a corrupt database in place
  (keeping a copy). A database file SQLite can no longer read is only reset
  once nobody has it open: a build running meanwhile, here or in another
  process, makes repair fail with `DatabaseInUse`, nothing changed (idle
  `Apvm` instances hold no handle). Crash-safe: an interrupted repair leaves
  the cache "needs repair" (`MissingDatabase`), never half-indexed.
- **Surfaces errors:** a corrupt database (`DatabaseCorrupted`, or unreadable
  rows: `Data`) comes back inside `Error::Storage` for each front end to
  annotate. `repair()` is the remedy — it also rebuilds a lost database — and
  a no-op on a healthy one.
- **`gc(mode)` removes what `verify(mode)` reports** (except unreadable files): records whose files are
  missing or the wrong size (`VerifyMode::Checksum`: also the wrong content),
  or whose record is corrupt (`VerifyProblem::InvalidRecord`), with the bad files; builds left without files go too, and the next build
  caches them again. Files it cannot read are kept and listed in
  `GcReport::failures`.

The storage types it takes and returns (`CleanTarget`, `VerifyMode`, the
report types, `StoreState`, …) are re-exported from `maintenance`, so
callers need no `apvm-storage` dependency.

```rust,ignore
use apvm_core::maintenance::{CacheMaintenance, CleanRequest, CleanTarget, VerifyMode};

let cache = CacheMaintenance::new("/home/me/.apvm/cache");
let request = CleanRequest::default()
    .older_than(Some("30d".to_string()))    // `m`, `h`, `d`, `w` — parse_duration()
    .project(Some("backwpup".to_string()))
    .target(CleanTarget::Builds);
match cache.clean(&request)? {
    Some(report) => println!("removed {} build(s)", report.builds_deleted),
    None => println!("nothing has been cached yet"),
}
let issues = cache.verify(VerifyMode::Checksum)?;       // Option<Vec<VerifyIssue>>
let report = cache.gc(VerifyMode::Checksum)?;           // …removes what verify found
```

All I/O is blocking; from async code, call it inside `spawn_blocking`.

## Cache Status

Builds never fail because of the cache, but they no longer skip it silently.
`Apvm::cache_status()` returns a `CacheStatus`:

| Status | Meaning |
|---|---|
| `Active` | Caching is on and the cache is open |
| `Disabled` | `Config::cache_enabled` is `false` |
| `Corrupted { details }` | The database is corrupt, or lost while cached builds remain — `repair()` fixes it |
| `Unavailable { details }` | Anything else: the directory can't be created, holds someone else's data, or has a newer apvm's database |

Every `build` / `warm_cache` (and `cache_status` call) opens the cache afresh
and closes it when done: an instance holds no handle between builds. So it
reports a cache damaged meanwhile, picks up one another front end or process
has since repaired, and never stands in the way of a repair from any process.
While caching is on but the cache is `Corrupted` or `Unavailable`,
each build emits exactly one `BuildEvent::Warning` with the reason (and, for
`Corrupted`, the remedy) and runs uncached. `cache_active()` is
`cache_status().is_active()`; Node exposes it as `apvm.cacheStatus()`. `cache_status()` is blocking; from async code,
call it inside `spawn_blocking`.

## Configuration I/O

`config_io` provides load/save helpers for `apvm_config::Config`:

- `load_config(path)` — load from file, error if missing
- `load_config_or_default(path)` — load from file, return default if missing
- `load_config_file(path, default)` — load and merge with provided defaults
- `save_config_file(file, path)` — write to disk

The `apvm-config` crate itself is pure types with no I/O — this module provides the "batteries included" option.

## Licenses

`LicenseStore` keeps WP Rocket licenses (name, email, key) in one JSON file. Core reads no default path: a front end uses
`license::env_override()` (`APVM_LICENSES`; empty counts as unset), else its own.

```rust,ignore
use apvm_core::{License, LicenseStore};

let store = LicenseStore::new(path);
let replaced = store.add(License::new("reseller", "qa@example.test", key)?, false)?; // true: replace one of that name
let license = store.get("reseller")?;
let license = store.get_unless_typed("reseller", &[("--ver", ver)])?; // refused when a value beside it holds a stored key
let all = store.list()?;               // sorted by name; empty without a file
let removed = store.remove("reseller")?; // the last one deletes the file
let done = store.remove_unchanged(&license)?; // only while stored exactly so: after asking a user; false: it is not
let done = store.update_unchanged(&license, new)?; // likewise, puts `new` there, also under another name that is free
store.check_writable()?;               // before asking a user for a license; `add` checks again
let changed = store.set_default("reseller")?;  // a stored one only
let default = store.default_license()?; // None: no default is set
let default = store.default_license_to_change()?; // likewise, as a change will find it: to tell what it does to it
let is_set = store.has_default();      // reads no file: only to tell that a default is not used
let was_set = store.clear_default()?;  // also with a broken default or license file
```

- **Private:** the file is `0600` and new folders `0700` (Unix). A file with any access for others, a symbolic link or
  invalid content is refused, never repaired. On Windows access comes from the folder.
- **One owner:** only its owner changes the file. Root may read a user's (the host's `~/.apvm` in a container), but not
  change it, nor create one in a user's folder (`sudo apvm`): the user could not use it afterwards.
- **File systems without modes** (such as a Windows drive in WSL) cannot hold the file: `chmod` has no effect there.
- **The way out** of these is a file elsewhere: `APVM_LICENSES`.
- **Safe:** a change happens under a lock (`<file>.lock`, which stays) and replaces the file in one rename. The
  temp file of a killed apvm, which may hold keys, is deleted by the next change. Calls block, up to 10 s for the lock:
  use `spawn_blocking` in async code.
- **The default is only kept, never applied:** a front end decides where it counts, and must tell the user when it uses
  it. It is a name in `<license file>.default`, under the same rules and the same lock. It follows its license when that
  is renamed or replaced, and ends when it is removed, unless its file cannot be used (next point). One whose license is gone (removed by apvm 3.8.0) is
  `DefaultNotStored`, never `None`, and the next change of the licenses drops it. While another apvm renames or removes
  the default license, a reader can get `DefaultNotStored` once.
- **A default file that cannot be used** (broken, a link, open to others, no permission) stops no change of the licenses
  and stays as it is. Its name counts again once the file is repaired and a license has that name, so a front end should
  tell when `default_license_to_change()` fails before a change. That refuses also another user's file, which root may read,
  but does not change. Any other error while reading it fails the change: the file may be good.
- **No key in errors:** they name the file and the place (`line 3, column 14`, `licenses[1].key`), never the content, and
  `NotFound` does not repeat the name asked for, `DefaultNotStored` the default's, nor `KeyTyped` the value that holds a key. `LicenseError::code()` is `invalid_input`, or `None` for a locked file and
  I/O errors, where the caller's own fallback applies.

## Child Processes

Every program core runs — git, `gh`, a builder's shell steps — goes through one layer, the [`apvm-process`](../process/README.md) crate (shared with apvm-sites, whose `ssh` calls get the same guarantees and join the same `ProcessScope`). Its stdout and stderr are captured and its stdin is closed (end-of-file at once), so a program asking a question nobody could see fails or goes on instead of waiting forever. Of a build command only the last 4 MiB of each stream are kept, so one that prints without end does not fill the memory. If the future awaiting it is dropped (a cancelled build, a Node.js worker exiting), the child **and every process it started** are killed, best-effort. On Unix the tree is frozen (`SIGSTOP`), then killed (`SIGKILL`), through the `kill` system call and the process table (`/proc` on Linux, `/bin/ps` elsewhere), so Linux needs no `kill` or `ps` program. On Windows only the child itself is killed: `taskkill /T` matches children by a parent PID that Windows never clears, so a recycled PID would make it kill unrelated processes. The tree is found by ancestry rather than by process group, so a terminal's Ctrl+C still reaches the children. A process that outlives its own parent (e.g. a daemon) has left the tree and is not found. The workspace `clippy.toml` forbids spawning through `tokio::process::Command` directly.

Dropping is not always possible in time: Node.js `process.exit()` drops nothing. An embedder can run calls inside a `ProcessScope`, which records every process tree started within it. `kill_all()` then kills them synchronously and refuses new ones:

```rust,ignore
use apvm_core::ProcessScope;

let scope = ProcessScope::new();
let output = scope.run(apvm.build(request, &reporter)).await?;

// On shutdown, from any thread:
scope.kill_all();
```

Processes must be awaited in the scoped future's own task: a `tokio::spawn`ed task is outside the scope.

## Error Handling

All errors use the `Error` enum derived with [thiserror](https://docs.rs/thiserror/2):

| Variant                    | Description                                   |
|----------------------------|-----------------------------------------------|
| `GitHub(octocrab::Error)`  | GitHub API errors (rate limit, auth, network); an HTTP error shows its status and GitHub's message |
| `Git(String)`              | Git command failures                           |
| `Build(String)`            | Build process failures                         |
| `BuildTimedOut { limit, step }` | A build or warm stopped at a [time limit](#time-limits-and-cancelling): of `step`, or of the whole build (`None`) |
| `Config(String)`           | Invalid configuration, or a time limit of zero |
| `Project(String)`          | Project-level errors                           |
| `ProjectNotFound(String)`  | Unknown project name                           |
| `LocalRepo { path, reason }` | Unusable local repository (missing, not a work tree, bare, non-UTF-8 root), uncommitted changes on a ref that is not `HEAD`, a partial clone missing objects, an unsafe overlay symlink, or not the project's repository (identity files) |
| `PrivateRepoNoToken`       | Private repo without authentication            |
| `ForkNotApproved { pr, head_repo, head_label, commit, in_container }` | Fork PR without approval ([trust gate](#trust-gate-forkapproval)); `in_container` words it, and the two like it, for a [build in a container](#builds-in-a-container) |
| `ForkApprovalStale { pr, approved, current }` | Fork PR approved for another (or an unknown) commit |
| `LocalRepoNotTrusted { path, origin, reason, commit, in_container }` | Local repository not from the registry owner, without approval ([local trust check](#local-trust-check)) |
| `LocalApprovalStale { path, approved, current }` | Local repository build approved for another commit than its ref resolves to now (trusted or not) |
| `SourceRepoNotFound { repo }` | Other GitHub repository to build from is missing or hidden from the token |
| `InvalidSourceRepo(String)` | Other GitHub repository unusable as asked (invalid `owner/repo`: `From<InvalidGitHubRepo>`); the text is the whole message |
| `SourceRepoNotTrusted { repo, reference, commit, in_container }` | Other owner's GitHub repository without approval; ends with how to approve (`commit` `None` → only `Any`) |
| `SourceRepoApprovalStale { repo, approved, current }` | Other GitHub repository approved for another (or an unknown) commit |
| `ReleaseNotFound`          | No release for given tag                       |
| `ReleasesNotAvailable { project, tag, unsupported }` | apvm downloads no releases of this plugin; `unsupported` (3.10.0): why it cannot be built here either |
| `NoMatchingReleaseAssets`  | No variant-matching assets in release          |
| `Io(io::Error)`            | Filesystem errors                              |
| `Json(serde_json::Error)`  | JSON parse errors                              |
| `Sites(apvm_sites::Error)` | Site-management errors (invalid plugin hints, refused plans/binds, invalid packages) |
| `Deploy(DeployError)`      | Build-install rules: variants, a build not matching its declaration, a confirmation bind added |
| `License(LicenseError)`    | Invalid license name, email or key (the value is never repeated: it may be a key), a project that takes no license, a name that is not stored or is taken, a default that is not stored any more, a value beside it that holds a stored key, or an unusable [license file](#licenses) |
| `Update(String)`           | Self-update errors                             |
| `Uninstall(String)`        | Self-uninstall errors                          |

All library code returns `Result<T>` (alias for `Result<T, Error>`). **No panics** — errors are always propagated.

## Dependencies

| Crate                                            | Version | Purpose                           |
|--------------------------------------------------|---------|-----------------------------------|
| [octocrab](https://docs.rs/octocrab/0.55)       | 0.55    | GitHub API client                 |
| [tokio](https://docs.rs/tokio/1)                | 1       | Async runtime                     |
| [reqwest](https://docs.rs/reqwest/0.13)         | 0.13    | HTTP downloads (native-tls)       |
| [serde](https://docs.rs/serde/1)                | 1       | Serialization                     |
| [serde_json](https://docs.rs/serde_json/1)      | 1       | JSON parsing                      |
| [thiserror](https://docs.rs/thiserror/2)        | 2       | Error type derivation             |
| [tracing](https://docs.rs/tracing/0.1)          | 0.1     | Structured logging                |
| [which](https://docs.rs/which/8)                | 8       | Tool dependency checking          |
| [glob](https://docs.rs/glob/0.3)                | 0.3     | File pattern matching             |
| [walkdir](https://docs.rs/walkdir/2)            | 2       | Recursive directory traversal     |
| [zip](https://docs.rs/zip/9)                    | 9       | ZIP archive creation (deflate)    |
| [tempfile](https://docs.rs/tempfile/3)           | 3       | Temporary build directories       |
| [directories](https://docs.rs/directories/6)    | 6       | Platform directory resolution     |
| [rustix](https://docs.rs/rustix/1)              | 1       | `kill(2)` for process trees (Unix) |
| [apvm-config](../config/)                        | workspace | Configuration types             |
| [apvm-sites](../sites/)                          | workspace | Plugin hints for site deployment |
| [apvm-storage](../storage/)                      | workspace | Artifact storage                |

## Running Tests

```sh
cargo test -p apvm-core
```

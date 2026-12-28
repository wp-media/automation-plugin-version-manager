//! `apvm.installBuild()` (plan §11, P8.7): build a project at a git
//! reference and install the build's packages on sites, from Node — the
//! flow of `apvm wp install <PLUGIN> <GIT_REF>` (P8.6) without prompts:
//!
//! ```text
//! read the arguments (strict; install()'s flags, KEYS but `zips`)
//!   → the license, if any (its file, no key in what else was given)
//!   → a refusal of the arguments → whether the project takes the license
//!   → the variant rules (apvm's registry: no network, before any site)
//!   → targets and request checked → run log → plan
//!   → dryRun: the plan (nothing built: no cache, no gh, no download)
//!   → no site runs a step: the plan as the result, nothing built
//!   → build_package (private 0700 dir, cache-aware; `onBuild` events)
//!   → bind → a reason binding added? ConfirmationRequired unless allowed
//!   → apply → the private dir (and the zips) removed
//! ```
//!
//! The call is the intent: it accepts the reasons the plan shows (replace,
//! reinstall, a sibling's switch, `network_switch`, `network_restore`), as
//! `install()` does. Only a reason that binding the built packages adds —
//! one the plan could not show, as only the package says it is
//! network-only (`network_restore`, `network_switch`: core's
//! [`apvm_core::BindConfirmation`]) — rejects with `ConfirmationRequired` unless
//! `allowBindConfirmations` ([`BuiltPackages::bind_gated`]). So a
//! `network_switch` that `install()` accepts (a zip's headers are known at
//! the plan) is refused here when binding reveals it.
//!
//! A fork PR not owned by the project repository's owner builds only when
//! the options approve it, as in `build()` (`approvedForkCommit`,
//! `trustFork`: [`OriginFields`]); else the build rejects with
//! `ForkNotApproved` / `ForkApprovalStale`, its message ending with how to
//! approve ([`retry_hint`]). The approval is in the run log's `build:` line.
//!
//! `repoPath` (absolute) / `includeUncommitted` build from a local clone,
//! as `build()`'s (never cached; same trust check and approvals:
//! `LocalRepoNotTrusted` / `LocalApprovalStale`). Only their shape is
//! checked when the call is read: the repository is opened when the build
//! starts, after the plan (plan S6, as `build()` opens it), so an unusable
//! path rejects (`InvalidArg`) only then, and a `dryRun` never opens it.
//!
//! `fromRepo` (`OWNER/REPO`) builds from another github.com repository, as
//! `build()`'s (never cached; another owner's: `SourceRepoNotTrusted` /
//! `SourceRepoApprovalStale` unless approved). Its name, its conflict with
//! `repoPath` and a `release:` `gitRef` are refused when the call is read;
//! the repository is looked up when the build starts.
//!
//! `license` names a stored license to put into the package, as `build()`'s.
//! It is read before anything given is used or shown, a refusal of the
//! arguments included: a text beside it that holds a stored key is refused by
//! its option ([`named_license`], [`license::read`]). It is checked against
//! the project before the variant rules and any site ([`licensed`]). The run
//! log and the events have its name, but not
//! the package's SHA-256, from which the key could be guessed
//! ([`apvm_sites::PluginPackage::holding_secret`], set by core).
//!
//! `container` runs the build's commands in a container, as `build()`'s; the
//! instance's default counts too ([`ContainerDefaults`]). What rules it out
//! without an engine is refused before any site ([`declared`]); the engine is
//! asked when the build starts. The run log's `build:` line tells of it
//! ([`BuildPackageRequest::log_line`]).
//!
//! `buildTimeoutMs` / `buildStepTimeoutMs` limit the build only, never the
//! work on the sites ([`install_limits`]: `build()`'s range and defaults,
//! refused when the call is read). A build stopped at one rejects with
//! `BuildTimedOut`, no site changed, its message naming the option to raise.
//!
//! A failure after the run log started is noted in it (`failed: <code>:
//! <message>`, the §4.5 snake_case code, as the CLI's), and the rejection
//! carries the log's path as `err.log` when it was written whole, else
//! why not in its message ([`Rejection::with_log`]).
//!
//! Cancellation: when the worker exits, the call's future is dropped (the
//! build's processes killed, the private directory removed by its guard);
//! `process.exit()` kills the processes, and an abandoned directory is
//! swept by a later build ([`apvm_core::deploy`]).

use std::sync::Arc;

use apvm_core::deploy::{error_code, runs_steps, unapplied};
use apvm_core::projects::ProjectRegistry;
use apvm_core::{
    BuildLimits, BuildOutput, BuildPackageRequest, BuiltPackages, DeployError, License,
};
use apvm_sites::Targets;
use apvm_sites::ops::model::PackageSource;
use apvm_sites::ops::plan::{BatchPlan, Unbound};
use apvm_sites::ops::record::PlanRecord;
use apvm_sites::ops::report::Report;
use napi::Env;
use napi::bindgen_prelude::{Either, Null, PromiseRaw, Unknown};
use napi::threadsafe_function::ThreadsafeFunction;
use napi_derive::napi;

use crate::container::ContainerDefaults;
use crate::error::{approval_hint, longer_hint, named_limit_option};
use crate::license::{self, Given, StoredLicense};
use crate::progress::JsProgressReporter;
use crate::sites::{
    Context, Rejection, Run, SiteManager, precheck, read_on_event, read_threadsafe, settle_read,
    sites, spawn,
};
use crate::sites_input::{Fields, present};
use crate::sites_install::{InstallCall, JsIfInstalled, KEYS, RunInputs, call_in, read_flags};
use crate::sites_lifecycle::Operation;
use crate::sites_lifecycle_report::{JsPlanReport, JsReport};
use crate::sites_progress::JsSiteEvent;
use crate::sites_query::read_targets;
use crate::types::{
    INSTALL_LIMITS, JsBuildEvent, JsBuildOutput, build_sources, fork_approval, named_limits,
};

/// The method, for messages.
pub const INSTALL_BUILD: &str = "apvm.installBuild()";

/// The keys only `apvm.installBuild()`'s options have (besides
/// `install()`'s, [`KEYS`] but `zips`).
const BUILD_KEYS: &[&str] = &[
    "project",
    "gitRef",
    "variants",
    "version",
    "noCache",
    "allowBindConfirmations",
    "approvedForkCommit",
    "trustFork",
    "repoPath",
    "includeUncommitted",
    "fromRepo",
    "license",
    "container",
    "buildTimeoutMs",
    "buildStepTimeoutMs",
];

/// What `apvm.installBuild()` resolves with: a `dryRun`'s plan, else the
/// result.
pub type InstallBuild = Either<JsPlanReport, JsInstallBuildResult>;

/// `apvm.installBuild()`'s options: what to build, then `install()`'s
/// options but `zips`.
///
/// # TypeScript
///
/// ```typescript
/// await apvm.installBuild(apvm.sites(), { groups: ['qa'] }, {
///   project: 'backwpup',
///   gitRef: 'release:latest-stable',
///   variants: ['free'],
///   activate: true,
/// });
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_install_build`"
)]
pub struct JsInstallBuildOptions {
    /// The apvm project (`backwpup`, `wp-rocket`, `imagify`).
    pub project: String,
    /// The git reference, as `build()` takes it (`pr:123`, `tag:v1.0`,
    /// `branch:develop`, `release:latest-stable`, …).
    pub git_ref: String,
    /// The variants to install: required for a project with several
    /// (BackWPup: `free`, `pro-de`, `pro-en`; two installing to one slug
    /// are refused), optional for one with a single variant.
    pub variants: Option<Vec<String>>,
    /// The version to build (as `build()`'s `version`).
    pub version: Option<String>,
    /// Bypass the artifact cache for this build. Default `false`.
    pub no_cache: Option<bool>,
    /// Approve building this exact commit of a fork PR not owned by the
    /// project repository's owner, as `build()`'s: the full SHA (40 or 64
    /// hex digits) a `ForkNotApproved` rejection gives as `err.commit`.
    /// Passed through unchecked: anything else (a prefix, an older push)
    /// never matches, so the call then rejects with `ForkApprovalStale`.
    /// Ignored for code of the project repository's owner (its own PRs,
    /// and forks it owns: those need no approval). Not with
    /// `trustFork: true` (`InvalidArg`). `null` is absent.
    pub approved_fork_commit: Option<Either<String, Null>>,
    /// Approve building a fork PR not owned by the project repository's
    /// owner, whatever its commit, as `build()`'s. Its build scripts run on
    /// this machine with the user's permissions, without the credential
    /// variables. Default `false`. Not with `approvedForkCommit`
    /// (`InvalidArg`). `null` is absent.
    pub trust_fork: Option<Either<bool, Null>>,
    /// Build `gitRef` from this local git repository instead of GitHub, as
    /// `build()`'s `repoPath`: an absolute path (a relative one rejects
    /// with `InvalidArg` before anything is reached), never cached. The
    /// repository is opened when the build starts, after the plan (a
    /// `dryRun` never opens it): an unusable path (not a directory, not in
    /// a git work tree, a bare repository, …) then rejects with
    /// `InvalidArg`, no site changed. An untrusted repository rejects with
    /// `LocalRepoNotTrusted` (or `LocalApprovalStale`), `build()`'s
    /// properties, unless `approvedForkCommit` / `trustFork` approves it.
    /// `null` is absent.
    pub repo_path: Option<Either<String, Null>>,
    /// With `repoPath`, add the repository's staged, unstaged and untracked
    /// (not ignored) changes on top of `HEAD`, as `build()`'s (`gitRef`
    /// must then resolve to `HEAD`'s commit). Default `false`. `true`
    /// without `repoPath` rejects with `InvalidArg`. `null` is absent.
    pub include_uncommitted: Option<Either<bool, Null>>,
    /// Build `gitRef` from this other github.com repository, as `build()`'s
    /// `fromRepo` (`OWNER/REPO`; never cached; pinned to the resolved
    /// commit). An invalid name, `repoPath` beside it, or a `release:`
    /// `gitRef` rejects with `InvalidArg` before anything is reached. A
    /// repository of another owner than the project repository's rejects
    /// with `SourceRepoNotTrusted` (or `SourceRepoApprovalStale`),
    /// `build()`'s properties, when the build starts unless
    /// `approvedForkCommit` / `trustFork` approves it. `null` is absent.
    pub from_repo: Option<Either<String, Null>>,
    /// Install the package with this stored license in it, as `build()`'s
    /// `license`: the license's name, such as `'reseller'`, never its key.
    /// Only for `wp-rocket`. An unknown name, a stored key in another option
    /// or a target's id, another project or an unusable license file rejects
    /// with `InvalidArg` before any site is reached, also with `dryRun`. A
    /// site that already has a license may keep it. `null` is absent.
    ///
    /// The zip, which holds the key, is removed once the run ended. A
    /// `process.exit()` or a kill during it leaves the zip in a private
    /// `apvm-deploy-*` folder of the temporary directory: a later
    /// `installBuild()` or `apvm wp install` of a build removes it after 24
    /// hours; on Windows, delete it by hand. During an upload or install it can
    /// stay on the server too, private to the plugin files' owner, until an
    /// install there a day later.
    pub license: Option<Either<String, Null>>,
    /// Run the build commands in a throwaway container instead of on this
    /// system, as `build()`'s `container`: what it protects, what it does not
    /// and what it costs is said there. Only the build runs in it: the
    /// connections to the sites do not. A build that cannot run in one at all
    /// (apvm runs in a container itself, `backwpup`) rejects before any site
    /// is contacted, also with `dryRun`; the engine is looked for when the
    /// build starts, after the plan, and no site has changed when that rejects.
    /// `null` is absent: the instance's default.
    pub container: Option<Either<bool, Null>>,
    /// The longest time for the whole build, in **milliseconds**, as
    /// `build()`'s `timeoutMs`: a whole number from 1 to 86400000 (24 h);
    /// anything else rejects with `InvalidArg` before anything is reached.
    /// Defaults to 3600000 (1 h). It limits the build only, not the plan or
    /// the work on the sites. A build that reaches it rejects with
    /// `BuildTimedOut` (`err.timeoutMs`, `err.step`: `null`), no site
    /// changed. `null` is the default.
    ///
    /// Time spent waiting for another build of the same artifacts counts: at
    /// most a quarter of `buildTimeoutMs`, or `buildStepTimeoutMs` if shorter
    /// (15 min by default).
    pub build_timeout_ms: Option<Either<f64, Null>>,
    /// The longest time for each step of the build, in **milliseconds**, as
    /// `build()`'s `stepTimeoutMs`, with the range of `buildTimeoutMs`.
    /// Defaults to 1800000 (30 min). A step that reaches it rejects with
    /// `BuildTimedOut` (`err.timeoutMs`, `err.step`: its name), no site
    /// changed. `buildTimeoutMs` still ends the whole build: raise both for a
    /// step that needs longer. `null` is the default.
    pub build_step_timeout_ms: Option<Either<f64, Null>>,
    /// Where the plugin is already installed. Default `fail`.
    pub if_installed: Option<JsIfInstalled>,
    /// Activate each plugin after installing it, then check that WordPress
    /// boots. Default `false`.
    pub activate: Option<bool>,
    /// With `activate`: network-activate (multisite only). Default `false`.
    pub network: Option<bool>,
    /// With `activate`: keep an active sibling active. Default `false`.
    pub keep_siblings: Option<bool>,
    /// Check that WordPress still boots after each activation. Default
    /// `true`.
    pub health_check: Option<bool>,
    /// Install on sites that set `DISALLOW_FILE_MODS`. Default `false`.
    pub allow_file_mods: Option<bool>,
    /// Apply even when binding the built packages adds a confirmation
    /// reason the plan could not show (a network-only build on a
    /// multisite: `network_restore`, `network_switch`): the CLI's `-y` for
    /// that second question. Default `false`: such a call rejects with
    /// `ConfirmationRequired` and changes nothing.
    pub allow_bind_confirmations: Option<bool>,
    /// Return the plan; build nothing, change nothing. Default `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock, 0–86400 s.
    /// Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// An applied `apvm.installBuild()`: the run's report and what was built.
#[napi(object, use_nullable = true)]
pub struct JsInstallBuildResult {
    /// The run's report; its `packages` are the built ones (their files
    /// were in a private directory, removed once the run ended).
    pub report: JsReport,
    /// What was built: the resolved reference, commit, `fromCache`, the
    /// artifacts' origins (their paths are gone with the private
    /// directory). `null` when no site ran a step, so nothing was built.
    pub build: Option<JsBuildOutput>,
}

/// An `apvm.installBuild()` call, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallBuildCall {
    /// What to build; without its license until [`licensed`] adds it.
    pub build: BuildPackageRequest,
    /// How to install it (no zips).
    pub install: InstallCall,
    /// `allowBindConfirmations`.
    pub allow_bind_confirmations: bool,
}

/// The build options as read (pure input of [`build_request`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BuildFields {
    /// `project`.
    project: String,
    /// `gitRef`.
    git_ref: String,
    /// `variants` (`None`: not given).
    variants: Option<Vec<String>>,
    /// `version`.
    version: Option<String>,
    /// `noCache`.
    no_cache: bool,
}

/// Where the build's code may come from and what approves it, as read
/// (pure input of [`OriginFields::apply`]): `build()`'s options of the
/// same names. One place for the source options, so later ones join here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct OriginFields {
    /// `approvedForkCommit` (`None`: absent or `null`).
    approved_fork_commit: Option<String>,
    /// `trustFork` (`None`: absent or `null`).
    trust_fork: Option<bool>,
    /// `repoPath` (`None`: absent or `null`).
    repo_path: Option<String>,
    /// `includeUncommitted` (`None`: absent or `null`).
    include_uncommitted: Option<bool>,
    /// `fromRepo` (`None`: absent or `null`), as typed.
    from_repo: Option<String>,
}

impl OriginFields {
    /// Read the source options of `fields` (`null` is absent).
    ///
    /// # Arguments
    ///
    /// * `fields` - The options, checked against [`keys`]
    ///
    /// # Errors
    ///
    /// A message for a wrong type.
    fn read(fields: &Fields<'_, '_>) -> Result<Self, String> {
        Ok(Self {
            approved_fork_commit: fields.string("approvedForkCommit")?,
            trust_fork: fields.bool("trustFork")?,
            repo_path: fields.string("repoPath")?,
            include_uncommitted: fields.bool("includeUncommitted")?,
            from_repo: fields.string("fromRepo")?,
        })
    }

    /// `request` with these options applied (pure), each mapped as
    /// `build()` maps it: the fork approval ([`fork_approval`]; the commit
    /// passed through unchecked, matched by the core against the full head
    /// SHA only), then the local repository (not opened here: the build
    /// opens it) and the other GitHub repository (checked against the
    /// request's `gitRef`, so a release is refused before any site), both
    /// by [`build_sources`], in its order.
    ///
    /// # Arguments
    ///
    /// * `request` - The build request ([`build_request`])
    ///
    /// # Errors
    ///
    /// A message naming the call for both approvals, a relative
    /// `repoPath`, `includeUncommitted: true` without `repoPath`, an
    /// invalid `fromRepo`, `fromRepo` with `repoPath`, or `fromRepo` with a
    /// `release:` `gitRef`.
    fn apply(self, request: BuildPackageRequest) -> Result<BuildPackageRequest, String> {
        let approval = fork_approval(self.approved_fork_commit, self.trust_fork).map_err(named)?;
        let (local, from_repo) = build_sources(
            self.repo_path,
            self.include_uncommitted,
            self.from_repo,
            &request.git_ref,
        )
        .map_err(named)?;
        Ok(request
            .fork_approval(approval)
            .local(local)
            .from_repo(from_repo))
    }
}

/// `message` naming this call, as its other refusals do (pure).
///
/// # Arguments
///
/// * `message` - A shared helper's refusal ([`fork_approval`],
///   [`build_sources`], [`named_limits`])
fn named(message: String) -> String {
    format!("{INSTALL_BUILD}: {message}")
}

/// The build's time limits (pure): `build()`'s range and defaults, under
/// this call's names ([`INSTALL_LIMITS`]).
///
/// # Arguments
///
/// * `build` - `buildTimeoutMs` (`None`: absent or `null`)
/// * `step` - `buildStepTimeoutMs` (`None`: absent or `null`)
///
/// # Errors
///
/// A message naming the call and the first option out of range.
fn install_limits(build: Option<f64>, step: Option<f64>) -> Result<BuildLimits, String> {
    named_limits(&INSTALL_LIMITS, build.map(Either::A), step.map(Either::A)).map_err(named)
}

/// The keys `apvm.installBuild()`'s options may have.
fn keys() -> Vec<&'static str> {
    KEYS.iter()
        .copied()
        .filter(|key| *key != "zips")
        .chain(BUILD_KEYS.iter().copied())
        .collect()
}

/// The license `apvm.installBuild()`'s options name, if any, with every other
/// text of the call, which may be a key given in the wrong place: the options,
/// and the targets, whose ids errors and run logs repeat. Refuses nothing: the
/// strict reads do ([`read_install_build`], [`read_targets`]).
///
/// # Arguments
///
/// * `env` - The calling env
/// * `targets` - The targets argument
/// * `options` - The options argument
/// * `registry` - The projects apvm knows: such a one is no key
fn named_license(
    env: &Env,
    targets: Option<Unknown<'_>>,
    options: Option<Unknown<'_>>,
    registry: &ProjectRegistry,
) -> Option<StoredLicense> {
    let options = Fields::texts(env, options, "options.");
    let (name, beside) = split_license(options, registry)?;
    let targets = Fields::texts(env, targets, "targets.");
    let targets = targets
        .into_iter()
        .map(|(path, text)| Given::option(&path, text));
    Some(StoredLicense::named(env, name, beside).beside(targets))
}

/// The license's name among the texts of the options, and the others (pure).
///
/// # Arguments
///
/// * `options` - Each text after its path ([`Fields::texts`])
/// * `registry` - The projects apvm knows: such a one is left out
///
/// # Returns
///
/// `None` without a `license`.
fn split_license(
    options: Vec<(String, String)>,
    registry: &ProjectRegistry,
) -> Option<(String, Vec<Given>)> {
    let (licenses, others): (Vec<_>, Vec<_>) = options
        .into_iter()
        .partition(|(path, _)| path == "options.license");
    let (_, name) = licenses.into_iter().next()?;
    let beside = others
        .into_iter()
        .filter(|(path, text)| path != "options.project" || registry.get(text).is_err())
        .map(|(path, text)| Given::option(&path, text))
        .collect();
    Some((name, beside))
}

/// Read `apvm.installBuild()`'s options, but for the name of the license
/// ([`named_license`]), of which only the type is checked here.
///
/// # Arguments
///
/// * `options` - The options argument (required: it holds `project`)
/// * `containers` - The instance's defaults, for a call without `container`
///
/// # Errors
///
/// A message for missing options, a non-record, an unknown key (`zips`
/// included), a wrong type, an empty `project` / `gitRef` / `version`,
/// both fork approvals, a relative `repoPath`, `includeUncommitted: true`
/// without `repoPath`, an invalid `fromRepo` (or one with `repoPath` or a
/// `release:` `gitRef`), a time limit out of range, or one of `install()`'s
/// flag refusals.
pub(crate) fn read_install_build(
    options: Option<Unknown<'_>>,
    containers: ContainerDefaults,
) -> Result<InstallBuildCall, String> {
    let value =
        present(options)?.ok_or_else(|| format!("{INSTALL_BUILD}: `options` is required"))?;
    let fields = Fields::read(value, INSTALL_BUILD, "options.", &keys())?;
    let build = BuildFields {
        project: fields.required_string("project")?,
        git_ref: fields.required_string("gitRef")?,
        variants: fields.string_list("variants")?,
        version: fields.string("version")?,
        no_cache: fields.bool("noCache")?.unwrap_or(false),
    };
    let origin = OriginFields::read(&fields)?;
    fields.string("license")?;
    // Any number here: `install_limits` checks the range, in `build()`'s words.
    let build_timeout = fields.number("buildTimeoutMs")?;
    let step_timeout = fields.number("buildStepTimeoutMs")?;
    let allow = fields.bool("allowBindConfirmations")?.unwrap_or(false);
    let install = call_in(
        INSTALL_BUILD,
        Vec::new(),
        read_flags(&fields, INSTALL_BUILD)?,
    )?;
    Ok(InstallBuildCall {
        build: origin
            .apply(build_request(build)?)?
            .limits(install_limits(build_timeout, step_timeout)?)
            .container(containers.request(fields.bool("container")?)),
        install,
        allow_bind_confirmations: allow,
    })
}

/// The core build request `given` makes (pure). The reference is passed
/// as typed, as `build()` passes it.
///
/// # Errors
///
/// A message for an empty `project`, `gitRef` or `version`, or a
/// `version` the build would refuse ([`apvm_core::version_defect`]):
/// refused here, before any site is reached, rather than as a failed
/// build after every site was probed.
fn build_request(given: BuildFields) -> Result<BuildPackageRequest, String> {
    for (text, key) in [
        (Some(&given.project), "project"),
        (Some(&given.git_ref), "gitRef"),
        (given.version.as_ref(), "version"),
    ] {
        if text.is_some_and(|text| text.trim().is_empty()) {
            return Err(format!(
                "{INSTALL_BUILD}: `options.{key}` must not be empty"
            ));
        }
    }
    if let Some(version) = given.version.as_deref()
        && let Some(defect) = apvm_core::version_defect(version)
    {
        return Err(format!(
            "{INSTALL_BUILD}: `options.version` {defect}, got '{}'",
            apvm_sites::printable_clipped(version)
        ));
    }
    Ok(BuildPackageRequest::new(given.project, given.git_ref)
        .variants(given.variants.unwrap_or_default())
        .version(given.version)
        .no_cache(given.no_cache))
}

/// A core error as a rejection ([`Rejection::core`]: its JS code,
/// `InvalidArg`, `VariantConflict`, `ConfirmationRequired`,
/// `PackageInvalid`, `ForkNotApproved`, `ForkApprovalStale`,
/// `GenericFailure`, …, and its details), its message ending with the
/// option that gets past it ([`retry_hint`]).
///
/// # Arguments
///
/// * `error` - The core error
fn core(error: &apvm_core::Error) -> Rejection {
    let mut rejection = Rejection::core(error);
    if let (Some(hint), Rejection::Coded { message, .. }) = (retry_hint(error), &mut rejection) {
        message.push_str(&hint);
    }
    rejection
}

/// What ends the message of `error`'s rejection (pure): for
/// `ConfirmationRequired`, the option that applies it; for an approval
/// rejection, how to approve through this call's options
/// ([`approval_hint`]); for a build stopped at a time limit, this call's
/// option that raises it ([`named_limit_option`]).
///
/// # Arguments
///
/// * `error` - The core error
///
/// # Returns
///
/// The text; `None` for any other error, and for a limit that cannot be
/// raised.
fn retry_hint(error: &apvm_core::Error) -> Option<String> {
    match error {
        apvm_core::Error::Deploy(DeployError::ConfirmationRequired { .. }) => {
            Some(". Pass `allowBindConfirmations: true` to apply it".to_string())
        }
        _ => approval_hint(error, "installBuild()").or_else(|| {
            named_limit_option(error, &INSTALL_LIMITS)
                .map(|option| longer_hint(option, "`installBuild()`"))
        }),
    }
}

/// Why a call failed once its run log started.
#[derive(Debug)]
enum Failure {
    /// The library refused the plan.
    Sites(apvm_sites::Error),
    /// The build, `bind`, or a reason binding added (core).
    Core(apvm_core::Error),
}

impl Failure {
    /// The stable code (plan §4.5) the run log records, as the CLI's.
    fn code(&self) -> &'static str {
        match self {
            Self::Sites(error) => error.code().as_str(),
            Self::Core(error) => error_code(error),
        }
    }

    /// The rejection, with its JS code ([`sites()`], [`core()`]).
    fn rejection(self) -> Rejection {
        match self {
            Self::Sites(error) => sites(error),
            Self::Core(error) => core(&error),
        }
    }
}

/// `failure` as a rejection, noted first with `note` (the run log's
/// writer) as `failed: <code>: <message>`: the §4.5 code, as the CLI's,
/// and the rejection's message.
///
/// # Arguments
///
/// * `failure` - Why the call failed
/// * `note` - Writes a line to the run log
fn noted(failure: Failure, note: impl Fn(&str)) -> Rejection {
    let code = failure.code();
    let rejection = failure.rejection();
    if let Rejection::Coded { message, .. } = &rejection {
        note(&format!("failed: {code}: {message}"));
    }
    rejection
}

/// The build sources of `request` (plan §6.9's variant rules, from the
/// builders' hints; no network, no instance state), if it can be built here.
///
/// # Arguments
///
/// * `registry` - apvm's projects
/// * `request` - What to build
///
/// # Errors
///
/// `InvalidArg` for an unknown project, a missing, unknown or repeated
/// variant; `VariantConflict` for two variants installing to one slug;
/// [`BuildPackageRequest::check_possible`]'s.
fn declared(
    registry: &ProjectRegistry,
    request: &BuildPackageRequest,
) -> Result<Vec<PackageSource>, Rejection> {
    let sources = registry.declared_packages(&request.project, &request.variants);
    let sources = sources.map_err(|error| core(&error))?;
    request
        .check_possible(registry)
        .map_err(|error| core(&error))?;
    Ok(sources)
}

/// `call` with its license, once the project is known to take one, before any
/// site is reached. As given without one.
///
/// # Arguments
///
/// * `apvm` - The instance that builds
/// * `call` - The call
/// * `license` - Its license, read
///
/// # Errors
///
/// [`BuildPackageRequest::check_license`]'s.
fn licensed(
    apvm: &apvm_core::Apvm,
    mut call: InstallBuildCall,
    license: Option<License>,
) -> Result<InstallBuildCall, Rejection> {
    call.build = call.build.license(license);
    call.build
        .check_license(&apvm.registry, apvm.cache_dir())
        .map_err(|error| core(&error))?;
    Ok(call)
}

/// Run `apvm.installBuild()`: read its arguments (a refusal rejects
/// before anything starts, but after the license is read, as it may quote a
/// key), then build and install ([`run`]).
///
/// # Arguments
///
/// * `env` - The calling env
/// * `apvm` - The instance that builds
/// * `containers` - Where it builds when the call does not say
/// * `arguments` - `sites`, `targets`, `options`, `onEvent`, `onBuild`
///
/// # Errors
///
/// When the call cannot be registered or the promise created.
pub(crate) fn install_build<'env>(
    env: &'env Env,
    apvm: Arc<apvm_core::Apvm>,
    containers: ContainerDefaults,
    arguments: [Option<Unknown<'_>>; 5],
) -> napi::Result<PromiseRaw<'env, InstallBuild>> {
    let [manager, targets, options, on_event, on_build] = arguments;
    let license = named_license(env, targets, options, &apvm.registry);
    let input = SiteManager::context_of(env, manager, INSTALL_BUILD).and_then(|context| {
        Ok(Input {
            context,
            targets: read_targets(targets, INSTALL_BUILD)?,
            call: read_install_build(options, containers)?,
            on_event: read_on_event(on_event, INSTALL_BUILD)?,
            on_build: read_threadsafe(on_build, INSTALL_BUILD, "onBuild")?,
        })
    });
    let work = match (settle_read(env, input), license) {
        (Err(refusal), None) => Err(refusal),
        (Err(refusal), Some(license)) => {
            let license = license.beside([Given::refusal(&refusal)]);
            Ok(run(apvm, Err(refusal), Some(license)))
        }
        (Ok(input), license) => Ok(run(apvm, Ok(input), license)),
    };
    spawn(env, work)
}

/// A call's arguments, read.
struct Input {
    /// The sites' manager.
    context: Context,
    /// The sites.
    targets: Targets,
    /// What to build and how to install it.
    call: InstallBuildCall,
    /// The sites' events.
    on_event: Option<ThreadsafeFunction<JsSiteEvent>>,
    /// The build's events.
    on_build: Option<ThreadsafeFunction<JsBuildEvent>>,
}

/// How a call ended.
enum Outcome {
    /// A dry run: the plan.
    DryRun(BatchPlan<Unbound>),
    /// Applied (or reported as planned when no site runs a step); boxed,
    /// as a run's result is large next to a plan.
    Applied(Box<Applied>),
}

/// An applied call's result.
struct Applied {
    /// What happened.
    report: Report,
    /// The plan it applied.
    record: PlanRecord,
    /// The built packages (none when nothing was built).
    inputs: RunInputs,
    /// What was built, if anything.
    build: Option<BuildOutput>,
}

/// The license, the variant rules, the checks and the run log around
/// [`steps`]; a failure after the log started is noted in it ([`noted`]) and
/// carries its path ([`Rejection::with_log`]).
///
/// # Arguments
///
/// * `apvm` - The instance that builds
/// * `input` - The call's arguments, or why they were refused
/// * `license` - The license to put into the package, not read yet
///
/// # Errors
///
/// The license's refusals ([`license::read`]), then `input`'s; the variant
/// rules' and the library's refusals; the build's errors; `ConfirmationRequired` (with `err.log` once the log
/// started and was written). No site changed in any case.
async fn run(
    apvm: Arc<apvm_core::Apvm>,
    input: Result<Input, String>,
    license: Option<StoredLicense>,
) -> Result<InstallBuild, Rejection> {
    // First: any refusal or log line after it may repeat what was given.
    let license = license::read(license).await.map_err(|error| core(&error))?;
    let Input {
        context,
        targets,
        call,
        on_event,
        on_build,
    } = input.map_err(Rejection::invalid)?;
    let call = licensed(&apvm, call, license)?;
    let sources = declared(&apvm.registry, &call.build)?;
    let operation = call.install.operation_of(sources);
    let selection = precheck(&context, &targets, &operation)?;
    let kind = operation.request.kind();
    let run = Run::start(context.log_dir(), kind.as_str(), on_event);
    run.note(&call.build.log_line());
    let build = Build {
        apvm: &apvm,
        call: &call,
        on_build,
    };
    let outcome = steps(&context, &targets, operation, &run, build)
        .await
        .map_err(|failure| noted(failure, |line| run.note(line)));
    let log = run.finish();
    // A failure after the log started carries what the log became.
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(rejection) => return Err(rejection.with_log(log)),
    };
    Ok(match outcome {
        Outcome::DryRun(plan) => Either::A(JsPlanReport::new(
            &plan,
            &selection,
            &RunInputs::default(),
            log,
        )),
        Outcome::Applied(applied) => {
            let Applied {
                report,
                record,
                inputs,
                build,
            } = *applied;
            Either::B(JsInstallBuildResult {
                report: JsReport::new(&report, &record, &selection, &inputs, log),
                build: build.map(JsBuildOutput::from),
            })
        }
    })
}

/// What [`steps`] builds, and where its events go.
struct Build<'a> {
    /// The instance.
    apvm: &'a apvm_core::Apvm,
    /// The call.
    call: &'a InstallBuildCall,
    /// The build's events.
    on_build: Option<ThreadsafeFunction<JsBuildEvent>>,
}

impl Build<'_> {
    /// Build the packages (cache-aware, into a private directory).
    ///
    /// # Errors
    ///
    /// The build's (`GenericFailure` for git or build failures,
    /// `InvalidArg` for a missing token or release or an unusable
    /// `repoPath`, `PackageInvalid` for an artifact that is not the
    /// declared plugin, an approval rejection for untrusted code).
    async fn make(self) -> Result<BuiltPackages, apvm_core::Error> {
        let Self {
            apvm,
            call,
            on_build,
        } = self;
        let request = call.build.clone();
        match on_build {
            Some(callback) => {
                apvm.build_package(request, &JsProgressReporter::new(callback))
                    .await
            }
            None => apvm.build_package(request, &apvm_core::NullReporter).await,
        }
    }
}

/// Plan; then, unless a dry run or a plan no site acts on, build, bind
/// (gated) and apply (plan §4.4, P8.5's stepwise flow).
///
/// # Arguments
///
/// * `context` - The manager
/// * `targets` - The sites
/// * `operation` - The install of the declared build sources
/// * `run` - The events' receivers and the run log
/// * `build` - What to build
///
/// # Errors
///
/// The library's refusal; the build's errors; `bind`'s refusal;
/// `ConfirmationRequired` ([`BuiltPackages::bind_gated`]). No site changed
/// in any case.
async fn steps(
    context: &Context,
    targets: &Targets,
    operation: Operation,
    run: &Run,
    build: Build<'_>,
) -> Result<Outcome, Failure> {
    let allowed = build.call.allow_bind_confirmations;
    let manager = context.manager_for(operation.lock_wait);
    let reporter = run.reporter();
    let planned = manager
        .plan(operation.request, operation.options, targets, &reporter)
        .await
        .map_err(Failure::Sites)?;
    if operation.dry_run {
        return Ok(Outcome::DryRun(planned));
    }
    if !runs_steps(&planned) {
        return Ok(Outcome::Applied(Box::new(Applied {
            record: PlanRecord::of(&planned),
            report: unapplied(&planned, &reporter),
            inputs: RunInputs::default(),
            build: None,
        })));
    }
    let built = build.make().await.map_err(Failure::Core)?;
    let inputs = RunInputs::built(built.packages());
    inputs.log.iter().for_each(|line| run.note(line));
    let bound = built.bind_gated(planned, allowed).map_err(Failure::Core)?;
    let record = PlanRecord::of(&bound);
    let report = manager.apply(bound, &reporter).await;
    // The zips were uploaded during the apply: their directory goes now.
    Ok(Outcome::Applied(Box::new(Applied {
        report,
        record,
        inputs,
        build: Some(built.into_output()),
    })))
}

#[cfg(test)]
mod tests;

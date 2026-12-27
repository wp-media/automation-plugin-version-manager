//! `SiteManager` — work on the inventory's WordPress sites from Node.js
//! (plan §11): the probe, the plugin list, status queries and the
//! `isInstalled` / `isActive` answers (P5.4), the lifecycle methods
//! `activate`, `deactivate`, `uninstall`, `reset`, `deletePlugins` and
//! `ownership` (P7.5), `install` of plugin zips (P8.4,
//! [`crate::sites_install`]), and WP-CLI passthrough (`runWp`,
//! `classifyWp`: P9.3, [`crate::sites_run`]). `apvm.installBuild()` (P8.7,
//! [`crate::sites_install_build`]) runs on a manager's [`Context`].
//!
//! A thin adapter over [`apvm_sites::SiteManager`], which owns every rule
//! (targets, SSH, the probe, retries, variants, the status table, the
//! planner, the executor, the site lock), so the CLI's `apvm site test` /
//! `apvm wp …` and Node cannot drift apart. This module adds the JS
//! argument reading ([`crate::sites_query`], [`crate::sites_lifecycle`]),
//! the reports ([`crate::sites_report`], [`crate::sites_lifecycle_report`]),
//! the event callback ([`crate::sites_progress`]), the run log, the default
//! locations and the `err.code`s.
//!
//! # Lifecycle methods
//!
//! Plan (probe and read each site), then apply: every site with steps at
//! once (at most `jobs`), each under its site lock, each step verified,
//! never retried. No method asks: a call is the intent (plan §11), and
//! `dryRun: true` resolves with the plan ([`JsPlanReport`], `dryRun:
//! true`) instead of the result ([`JsReport`], `dryRun: false`); the
//! TypeScript signatures narrow the promise from a literal `dryRun`. An item
//! that could not be done is its `outcome`/`code` in the report, never a
//! rejection. A busy site lock is waited for up to `lockWaitSecs` (default
//! 60 s), else the site's items are `site_locked`. When the process exits
//! (or the worker ends) mid-apply, the `ssh` children are killed: a
//! command in flight may still have run, and the site's lock stays until
//! it expires (30 minutes) or `apvm site unlock` clears it.
//!
//! # Resolve vs reject
//!
//! A promise resolves with a report whenever work ran: a site that could
//! not be reached or read is that site's `error` (snake_case code, plan
//! §4.5). It rejects only before any site is reached, or when the answer
//! cannot be given:
//!
//! | `err.code` | When |
//! |---|---|
//! | `InvalidArg` | a bad argument (wrong type, unknown key, refused slug, unknown project, variant or target id, bad expectations, a request no site can satisfy), or one that threw while it was read (a getter, a `Proxy` trap: never a synchronous throw) |
//! | `PackageInvalid` | `install()`: a zip breaks an inspection rule (plan §6.10; the CLI's `package_invalid`); no site is reached, no run log written |
//! | `Undetermined` | `isInstalled()` / `isActive()`: the site could not be checked (unreachable, probe failed, the plugin cannot be told); never answered as `false` |
//! | `ConfirmationRequired` | `runWp()`: a `may-write` command without `allowWrites: true` |
//!
//! `SiteManager.create()` and `apvm.sites()` are synchronous and throw:
//! `InvalidArg`, or the inventory's codes (`InventoryInvalid`,
//! `InventoryUnsupported`, `InventoryIo`).
//!
//! # Calls
//!
//! Each method is a plain function returning a promise (never an
//! `async fn(&self)`, which aborts Node when a worker exits mid-call). Its
//! work runs on the Tokio runtime under the env's call guard
//! ([`crate::teardown`]): every `ssh` it starts is killed when the worker
//! exits or the process calls `process.exit()`.

use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use apvm_sites::ops::model::PluginSelection;
use apvm_sites::ops::plan::{BatchPlan, Unbound, plan};
use apvm_sites::ops::record::PlanRecord;
use apvm_sites::ops::report::Report;
use apvm_sites::ops::runner::{MAX_JOBS, jobs};
use apvm_sites::ops::staging;
use apvm_sites::ops::status::{
    Check, Expectations, ExpectedState, Query, StatusReport, Verdict, check_query,
};
use apvm_sites::remote::SshOptions;
use apvm_sites::wp::Slug;
use apvm_sites::{
    Fanout, Inventory, LogFileReporter, PluginHints, SessionOptions, SiteReporter, TargetWarning,
    Targets, layout, printable,
};
use napi::bindgen_prelude::{
    ClassInstance, Either, FromNapiValue, JavaScriptClassExt, JsValuesTupleIntoVec, Object,
    PromiseRaw, ToNapiValue, Unknown,
};
use napi::threadsafe_function::ThreadsafeFunction;
use napi::{Env, Status, ValueType};
use napi_derive::napi;
use tokio::sync::watch;

use crate::abort::AbortWatch;
use crate::cache_input::type_name;
use crate::error::{
    ErrorProp, ErrorProps, OrInvalidArg, core_error_code, core_error_props, core_error_to_napi,
    core_message, invalid_arg, js_error_with, sites_error_code, take_pending_exception,
};
use crate::sites_input::{
    Fields, check_function, js_number, present, string_argument, whole_number,
};
use crate::sites_install::{INSTALL, RunInputs, read_install};
use crate::sites_inventory::SiteInventory;
use crate::sites_lifecycle::{Operation, Verb, read_operation};
use crate::sites_lifecycle_report::{JsPlanReport, JsReport};
use crate::sites_progress::{JsSiteEvent, JsSiteReporter};
use crate::sites_query::{
    read_is_active_options, read_list_filter, read_selection, read_status_options, read_targets,
    slugs_of,
};
use crate::sites_report::{JsListReport, JsProbeReport, JsStatusReport, LogOutcome, path_text};
use crate::sites_run::{
    CLASSIFY_WP, CONFIRMATION_REQUIRED, JsWpClassification, RUN_WP, classification, read_args,
    read_run_options, request, unconfirmed,
};
use crate::sites_run_report::JsRunReport;
use crate::teardown::{self, CallGuard, Cancelled};

/// Keys of `SiteManager.create()`'s options.
const CREATE_KEYS: &[&str] = &["inventory", "controlDir", "jobs", "logDir"];

/// The `err.code` of an answer that cannot be given.
const UNDETERMINED: &str = "Undetermined";

/// The `err.code` of a build its caller aborted.
const BUILD_CANCELLED: &str = "BuildCancelled";

/// What a lifecycle method resolves with: the plan of a `dryRun`, else
/// the applied run's result.
type Lifecycle = Either<JsPlanReport, JsReport>;

/// Options of `SiteManager.create()` and `apvm.sites()`.
///
/// # TypeScript
///
/// ```typescript
/// const manager = SiteManager.create({ jobs: 8, logDir: '/var/log/apvm' });
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `SiteManager::build`"
)]
pub struct JsSiteManagerOptions {
    /// The inventory: a `SiteInventory` (its current records, copied), or
    /// the path of an inventory file. Default: `APVM_INVENTORY`, else
    /// `~/.apvm/inventory.json` (read once, now).
    #[napi(ts_type = "SiteInventory | string")]
    pub inventory: Option<String>,
    /// Where shared SSH connections' sockets go (a short absolute path,
    /// created `0700`). Default `~/.apvm/ssh-mux`, the CLI's.
    pub control_dir: Option<String>,
    /// Sites worked on at once, 1–32 (default 4; at most 4 per server).
    pub jobs: Option<u32>,
    /// A directory for run logs: each call writes one
    /// (`<time>-<operation>.log`, `0600`; `-2`, `-3`, … for a later
    /// same-second run of the same operation), and the newest 50 are kept.
    /// Default: no log.
    pub log_dir: Option<String>,
}

/// Read-only work on the inventory's sites: probe them, list their
/// plugins, query and assert plugin states.
///
/// Get one with `SiteManager.create(options?)` (apvm's own plugin
/// knowledge: BackWPup's variants and family) or `apvm.sites(options?)`
/// (this instance's projects). It works on a copy of the inventory taken
/// then: create a new one after editing the inventory.
///
/// # TypeScript
///
/// ```typescript
/// const manager = SiteManager.create();
/// const report = await manager.status(
///   { groups: ['qa'] },
///   { slugs: ['backwpup-pro'] },
///   { expect: JsExpectedState.Active, variant: 'pro-en' },
/// );
/// if (!report.ok) console.table(report.rows);
///
/// try {
///   if (await manager.isActive('shop', 'backwpup-pro')) console.log('active');
/// } catch (e) {
///   if ((e as { code?: string }).code !== 'Undetermined') throw e;
///   // The site could not be checked (unreachable, probe failed, …).
/// }
/// ```
#[napi]
pub struct SiteManager {
    /// What every call works with.
    context: Context,
}

/// What a `SiteManager`'s calls work with (cheap to clone into a call).
#[derive(Clone)]
pub(crate) struct Context {
    /// The library's manager.
    manager: Arc<apvm_sites::SiteManager>,
    /// What apvm knows about its plugins (filters and queries).
    hints: Arc<PluginHints>,
    /// Where run logs go, if anywhere.
    log_dir: Option<PathBuf>,
    /// How `manager` reaches sites: a call with its own lock wait
    /// (`lockWaitSecs`) gets a manager of its own from it.
    session: SessionOptions,
}

#[napi]
impl SiteManager {
    /// A manager of the inventory's sites with apvm's own plugin knowledge.
    ///
    /// # Throws
    ///
    /// `InvalidArg` (bad options: not a plain object, an unknown key, a
    /// wrong type, `jobs` outside 1–32, an empty path); the inventory's
    /// codes when it is loaded from a file (`InventoryInvalid`,
    /// `InventoryUnsupported`, `InventoryIo`).
    #[napi(
        factory,
        ts_args_type = "options?: JsSiteManagerOptions | undefined | null"
    )]
    pub fn create(env: &Env, options: Option<Unknown<'_>>) -> napi::Result<Self> {
        let hints = apvm_core::projects::ProjectRegistry::with_known_projects()
            .plugin_hints()
            .map_err(core_error_to_napi)?;
        Self::build(env, options, hints, "SiteManager.create()")
    }

    /// Probe each targeted site (as `apvm site test`): login user, who
    /// WP-CLI runs as, WordPress, the WordPress user, what the identity
    /// can do. Read-only; a failure is never retried.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for bad targets or a non-function `onEvent`.
    #[napi(
        ts_args_type = "targets: JsTargets, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<JsProbeReport>"
    )]
    pub fn probe<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, JsProbeReport>> {
        let input = read_targets(targets, "probe()")
            .and_then(|targets| Ok((targets, read_on_event(on_event, "probe()")?)));
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(targets, on_event)| async move {
                check_targets(&context.manager, &targets)?;
                let run = Run::start(context.log_dir.as_deref(), "probe", on_event);
                let report = context
                    .manager
                    .probe(&targets, &run.reporter())
                    .await
                    .map_err(sites)?;
                Ok(JsProbeReport::new(&report, run.finish()))
            }),
        )
    }

    /// List the plugins of each targeted site, variants annotated (as
    /// `apvm wp list`). Read-only; connection failures are tried again.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for bad targets or a bad filter (a refused
    /// slug, an unknown project or status) or a non-function `onEvent`.
    #[napi(
        ts_args_type = "targets: JsTargets, filter?: JsListFilter | undefined | null, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<JsListReport>"
    )]
    pub fn list_plugins<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        filter: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, JsListReport>> {
        let input = read_targets(targets, "listPlugins()").and_then(|targets| {
            Ok((
                targets,
                read_list_filter(filter, &self.context.hints)?,
                read_on_event(on_event, "listPlugins()")?,
            ))
        });
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(targets, filter, on_event)| async move {
                check_targets(&context.manager, &targets)?;
                let run = Run::start(context.log_dir.as_deref(), "list", on_event);
                let report = context
                    .manager
                    .list(&targets, &filter, &run.reporter())
                    .await
                    .map_err(sites)?;
                Ok(JsListReport::new(&report, run.finish()))
            }),
        )
    }

    /// Show or assert whether plugins are installed or active, which
    /// version and variant (as `apvm wp status`): one row per site ×
    /// plugin, absent ones included. `report.verdict` is `met`, `not_met`
    /// or `undetermined` (an unreachable site is never "not installed").
    /// Read-only; connection failures are tried again.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for bad targets, plugins or options (an
    /// unknown project or variant, a version or variant with
    /// `expect: 'absent'`) or a non-function `onEvent`.
    #[napi(
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: JsStatusOptions | undefined | null, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<JsStatusReport>"
    )]
    pub fn status<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, JsStatusReport>> {
        let input = read_targets(targets, "status()").and_then(|targets| {
            Ok((
                targets,
                read_selection(plugins, "status()")?,
                read_status_options(options)?,
                read_on_event(on_event, "status()")?,
            ))
        });
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(targets, plugins, expectations, on_event)| async move {
                let question = Question {
                    targets,
                    plugins,
                    expectations,
                };
                let (report, log) = question.ask(&context, "status", on_event).await?;
                let assertion = question.expectations.is_assertion();
                Ok(JsStatusReport::new(
                    &report,
                    &question.plugins,
                    assertion,
                    log,
                ))
            }),
        )
    }

    /// Whether `slug` is installed on `site` (as `apvm wp is-installed`).
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for an unknown site or a refused slug;
    /// `Undetermined` when the site cannot tell (unreachable, probe failed).
    #[napi(
        ts_args_type = "site: string, slug: string",
        ts_return_type = "Promise<boolean>"
    )]
    pub fn is_installed<'env>(
        &self,
        env: &'env Env,
        site: Unknown<'_>,
        slug: Unknown<'_>,
    ) -> napi::Result<PromiseRaw<'env, bool>> {
        let input = read_answer(site, slug, "isInstalled()")
            .map(|(site, slug)| (site, slug, ExpectedState::Installed));
        self.answer(env, input, "is-installed")
    }

    /// Whether `slug` is active on `site` (as `apvm wp is-active`):
    /// active or network-active, or with `network: true` network-active
    /// only.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for an unknown site, a refused slug or bad
    /// options; `Undetermined` when the site cannot tell (unreachable,
    /// probe failed).
    #[napi(
        ts_args_type = "site: string, slug: string, options?: JsIsActiveOptions | undefined | null",
        ts_return_type = "Promise<boolean>"
    )]
    pub fn is_active<'env>(
        &self,
        env: &'env Env,
        site: Unknown<'_>,
        slug: Unknown<'_>,
        options: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, bool>> {
        let input = read_answer(site, slug, "isActive()").and_then(|(site, slug)| {
            let network = read_is_active_options(options)?;
            let state = if network {
                ExpectedState::ActiveNetwork
            } else {
                ExpectedState::Active
            };
            Ok((site, slug, state))
        });
        self.answer(env, input, "is-active")
    }

    /// Install plugin zips (as `apvm wp install --zip`): each zip is
    /// inspected locally first (plan §6.10), then, per site under its lock,
    /// uploaded to a private staging directory and verified, installed
    /// (`wp plugin install <staged> [--force]`), verified (main file and
    /// version), owned like the plugins directory and, with `activate`,
    /// activated in `Requires Plugins` order and boot-checked. `ifInstalled`
    /// (default `fail`) decides what happens where the plugin is
    /// installed. Nothing is asked: the call accepts replacing files,
    /// a reinstall's removal and a sibling's switch-off ([`crate::sites_install`]);
    /// `dryRun: true` returns the plan and uploads nothing. The reports list
    /// the inspected `packages` and their warnings.
    ///
    /// # Throws
    ///
    /// (Rejects, before any site is reached or a run log started)
    /// `PackageInvalid` for a zip that breaks an inspection rule (the first
    /// one, naming its file and the rule); `InvalidArg` for bad targets or
    /// options (no zip, an unknown key, `network`/`keepSiblings` without
    /// `activate`, …) or a non-function `onEvent`.
    #[napi(
        ts_generic_types = "O extends JsInstallOptions",
        ts_args_type = "targets: JsTargets, options: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn install<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        let input = read_targets(targets, INSTALL).and_then(|targets| {
            Ok((
                targets,
                read_install(options)?,
                read_on_event(on_event, INSTALL)?,
            ))
        });
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(targets, call, on_event)| async move {
                let packages = staging::inspect_all(&call.zips, &context.hints)
                    .await
                    .map_err(sites)?;
                let inputs = RunInputs::of(&packages);
                let operation = call.operation(packages);
                run_operation(&context, &targets, operation, on_event, inputs).await
            }),
        )
    }

    /// Activate plugins (as `apvm wp activate`): an active sibling
    /// (BackWPup free next to pro) is switched off first unless
    /// `keepSiblings`; WordPress must still boot after each activation
    /// unless `healthCheck: false`.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` for bad targets, plugins or options, a
    /// request no site can satisfy (an unknown project), or a non-function
    /// `onEvent`; nothing is reached then.
    #[napi(
        ts_generic_types = "O extends JsActivateOptions | undefined | null = undefined",
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn activate<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        self.lifecycle(env, Verb::Activate, [targets, plugins, options, on_event])
    }

    /// Deactivate plugins (as `apvm wp deactivate`); network-wide when
    /// the site shows them network-active. `noLoad` deactivates a plugin
    /// that crashes WordPress without loading it.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` as `activate()`.
    #[napi(
        ts_generic_types = "O extends JsDeactivateOptions | undefined | null = undefined",
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn deactivate<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        self.lifecycle(env, Verb::Deactivate, [targets, plugins, options, on_event])
    }

    /// Uninstall plugins: data and files (as `apvm wp uninstall`).
    /// Every active target is deactivated first (verified), then its
    /// uninstall routine runs in a process that did not load it.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` as `activate()`.
    #[napi(
        ts_generic_types = "O extends JsRemoveOptions | undefined | null = undefined",
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn uninstall<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        self.lifecycle(env, Verb::Uninstall, [targets, plugins, options, on_event])
    }

    /// Reset plugins: remove their data, keep their files (as `apvm wp
    /// reset`; WP-CLI also deletes their translation files). With
    /// `activate`, each is activated again afterwards: an inactive one
    /// next to an active sibling switches it off unless `keepSiblings`.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` as `activate()`, and
    /// `keepSiblings` without `activate`.
    #[napi(
        ts_generic_types = "O extends JsResetOptions | undefined | null = undefined",
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn reset<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        self.lifecycle(env, Verb::Reset, [targets, plugins, options, on_event])
    }

    /// Delete plugins' files, keeping their data (as `apvm wp delete`).
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` as `activate()`.
    #[napi(
        js_name = "deletePlugins",
        ts_generic_types = "O extends JsRemoveOptions | undefined | null = undefined",
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn delete_plugins<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        self.lifecycle(env, Verb::Delete, [targets, plugins, options, on_event])
    }

    /// Check, and with `fix` repair, the owner, group and group bits of
    /// installed plugins' files (as `apvm wp ownership`, plan §6.8). Each
    /// item's `ownership` holds the findings, the repairs sent and, for a
    /// foreign owner (`ownership_unfixable`), the commands an
    /// administrator can run as root; apvm never runs root.
    ///
    /// # Throws
    ///
    /// (Rejects) `InvalidArg` as `activate()`.
    #[napi(
        ts_generic_types = "O extends JsOwnershipOptions | undefined | null = undefined",
        ts_args_type = "targets: JsTargets, plugins: JsPluginSelection, options?: O, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<O extends { dryRun: true } ? JsPlanReport : O extends { dryRun: false } ? JsReport : 'dryRun' extends keyof O ? JsPlanReport | JsReport : JsReport>"
    )]
    pub fn ownership<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        plugins: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        self.lifecycle(env, Verb::Ownership, [targets, plugins, options, on_event])
    }

    /// What a WP-CLI command may do, as `runWp()` sees it (plan §6.12):
    /// `read-only`, `may-write` (needs `allowWrites`) or `refused` (with
    /// why). Pure: reaches nothing.
    ///
    /// # Throws
    ///
    /// `InvalidArg` when `args` is not a plain array of strings (or an
    /// item holds a lone surrogate). A refused command is a result, not a
    /// throw.
    #[napi(ts_args_type = "args: string[]")]
    pub fn classify_wp(env: &Env, args: Option<Unknown<'_>>) -> napi::Result<JsWpClassification> {
        let args = settle_read(env, read_args(args, CLASSIFY_WP)).or_invalid_arg(env)?;
        Ok(classification(&args))
    }

    /// Run one WP-CLI command on each targeted site (as `apvm wp run`):
    /// the arguments verbatim (no shell), as the site's identity and
    /// WordPress user, under the site lock. Each site's `exit`, `stdout`
    /// and `stderr` are WP-CLI's; a site apvm could not run it on has
    /// `exit` 255 and an `error`. Never retried.
    ///
    /// # Throws
    ///
    /// (Rejects, before any site is reached or a run log started)
    /// `InvalidArg` for bad targets, arguments or options, or a refused
    /// command (`classifyWp()` says why); `ConfirmationRequired` for a
    /// `may-write` command without `allowWrites: true`.
    #[napi(
        ts_args_type = "targets: JsTargets, args: string[], options?: JsRunWpOptions | undefined | null, onEvent?: (err: Error | null, event: JsSiteEvent) => void",
        ts_return_type = "Promise<JsRunReport>"
    )]
    pub fn run_wp<'env>(
        &self,
        env: &'env Env,
        targets: Option<Unknown<'_>>,
        args: Option<Unknown<'_>>,
        options: Option<Unknown<'_>>,
        on_event: Option<Unknown<'_>>,
    ) -> napi::Result<PromiseRaw<'env, JsRunReport>> {
        let input = read_targets(targets, RUN_WP).and_then(|targets| {
            Ok((
                targets,
                read_args(args, RUN_WP)?,
                read_run_options(options)?,
                read_on_event(on_event, RUN_WP)?,
            ))
        });
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(targets, args, options, on_event)| async move {
                let run = request(&args, &options).map_err(sites)?;
                check_targets(&context.manager, &targets)?;
                if let Some(message) = unconfirmed(&run, options.allow_writes) {
                    return Err(Rejection::coded(CONFIRMATION_REQUIRED, message));
                }
                let manager = context.manager_for(options.lock_wait);
                let log = Run::start(context.log_dir.as_deref(), "run", on_event);
                let report = manager
                    .run_wp(&targets, run, &log.reporter())
                    .await
                    .map_err(sites)?;
                Ok(JsRunReport::new(&report, &args, log.finish()))
            }),
        )
    }
}

impl SiteManager {
    /// A manager from `options` with `hints` (`create()`, `apvm.sites()`).
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `options` - The options argument
    /// * `hints` - What apvm knows about its plugins
    /// * `what` - The call, for messages
    ///
    /// # Errors
    ///
    /// `InvalidArg` for bad options; the inventory's errors.
    pub(crate) fn build(
        env: &Env,
        options: Option<Unknown<'_>>,
        hints: PluginHints,
        what: &str,
    ) -> napi::Result<Self> {
        let options = read_options(env, options, what)?;
        let ssh = match options.control_dir.or_else(default_control_dir) {
            Some(dir) => SshOptions::new()
                .with_control_dir(dir)
                .with_tmp_control_fallback(),
            None => SshOptions::new(),
        };
        let session = SessionOptions::new(ssh).with_jobs(options.jobs);
        let inner = apvm_sites::SiteManager::new(options.inventory, hints.clone(), session.clone());
        Ok(Self {
            context: Context {
                manager: Arc::new(inner),
                hints: Arc::new(hints),
                log_dir: options.log_dir,
                session,
            },
        })
    }

    /// The context of the `SiteManager` argument `value` (another call's
    /// manager: `apvm.installBuild()`'s `sites`).
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `value` - The argument
    /// * `what` - The call, for messages
    ///
    /// # Errors
    ///
    /// A message when it is missing or is not a `SiteManager`.
    pub(crate) fn context_of(
        env: &Env,
        value: Option<Unknown<'_>>,
        what: &str,
    ) -> Result<Context, String> {
        let value = present(value)?.ok_or_else(|| format!("{what}: `sites` is required"))?;
        let kind = value.get_type().map_err(|e| e.to_string())?;
        let is_manager = kind == ValueType::Object
            && Self::instance_of(env, &value).map_err(|e| e.to_string())?;
        if !is_manager {
            return Err(format!(
                "{what}: `sites` must be a SiteManager (apvm.sites() or SiteManager.create()), \
                 got {}",
                type_name(kind)
            ));
        }
        // Checked to be a `SiteManager` (napi checks its type tag too).
        let instance = ClassInstance::<Self>::from_unknown(value).map_err(|e| e.to_string())?;
        Ok(instance.context.clone())
    }

    /// Run lifecycle method `verb`: read its arguments (a refusal rejects
    /// before anything starts), then plan and apply ([`run_operation`]).
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `verb` - The method
    /// * `arguments` - Its targets, plugins, options and `onEvent`
    fn lifecycle<'env>(
        &self,
        env: &'env Env,
        verb: Verb,
        arguments: [Option<Unknown<'_>>; 4],
    ) -> napi::Result<PromiseRaw<'env, Lifecycle>> {
        let [targets, plugins, options, on_event] = arguments;
        let what = verb.method();
        let input = read_targets(targets, what).and_then(|targets| {
            Ok((
                targets,
                read_operation(verb, plugins, options)?,
                read_on_event(on_event, what)?,
            ))
        });
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(targets, operation, on_event)| async move {
                run_operation(
                    &context,
                    &targets,
                    operation,
                    on_event,
                    RunInputs::default(),
                )
                .await
            }),
        )
    }

    /// Answer `state` of one plugin on one site (`isInstalled()`,
    /// `isActive()`).
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `input` - The site, slug and state asked about, or why they were
    ///   refused
    /// * `operation` - The run log's name
    fn answer<'env>(
        &self,
        env: &'env Env,
        input: Result<(String, Slug, ExpectedState), String>,
        operation: &'static str,
    ) -> napi::Result<PromiseRaw<'env, bool>> {
        let context = self.context.clone();
        spawn(
            env,
            input.map(|(site, slug, state)| async move {
                let question = Question {
                    targets: Targets::new().with_sites([site]),
                    plugins: PluginSelection::Slugs(vec![slug]),
                    expectations: Expectations::new().with_state(state),
                };
                let (report, log) = question.ask(&context, operation, None).await?;
                answer(&report, log.path.as_deref())
            }),
        )
    }
}

// =============================================================================
// Options
// =============================================================================

/// `create()`'s options, read.
struct Options {
    /// The inventory.
    inventory: Inventory,
    /// The control directory, absolute.
    control_dir: Option<PathBuf>,
    /// Sites at once.
    jobs: std::num::NonZeroUsize,
    /// The run-log directory, absolute.
    log_dir: Option<PathBuf>,
}

/// Read `create()`'s options.
///
/// # Arguments
///
/// * `env` - The calling env
/// * `options` - The argument
/// * `what` - The call, for messages
///
/// # Errors
///
/// `InvalidArg`, or the inventory's errors.
fn read_options(env: &Env, options: Option<Unknown<'_>>, what: &str) -> napi::Result<Options> {
    let Some(value) = present(options).or_invalid_arg(env)? else {
        return Ok(Options {
            inventory: load_inventory(env, None, what)?,
            control_dir: None,
            jobs: read_jobs(None, what).or_invalid_arg(env)?,
            log_dir: None,
        });
    };
    let fields = Fields::read(value, what, "options.", CREATE_KEYS).or_invalid_arg(env)?;
    let requested = fields.number("jobs").or_invalid_arg(env)?;
    Ok(Options {
        inventory: load_inventory(env, fields.value("inventory").or_invalid_arg(env)?, what)?,
        control_dir: directory(fields.string("controlDir"), what, "options.controlDir")
            .or_invalid_arg(env)?,
        jobs: read_jobs(requested, what).or_invalid_arg(env)?,
        log_dir: directory(fields.string("logDir"), what, "options.logDir").or_invalid_arg(env)?,
    })
}

/// `requested` as the number of sites at once (default 4).
///
/// # Arguments
///
/// * `requested` - The `jobs` option, if given (any JS number)
/// * `what` - The call, for messages
///
/// # Errors
///
/// One message for anything but a whole number from 1 to [`MAX_JOBS`]
/// (0, negative, fractional, too large, `NaN`, infinite).
fn read_jobs(requested: Option<f64>, what: &str) -> Result<std::num::NonZeroUsize, String> {
    let Some(number) = requested else {
        return jobs(apvm_sites::ops::runner::DEFAULT_JOBS).map_err(|e| e.to_string());
    };
    // `MAX_JOBS` (32) fits a u32; `jobs` refuses 0.
    let max = u32::try_from(MAX_JOBS).unwrap_or(u32::MAX);
    whole_number(number, max)
        .and_then(|n| jobs(n as usize).ok())
        .ok_or_else(|| {
            format!(
                "{what}: `options.jobs` must be a whole number from 1 to {MAX_JOBS}, got {}",
                js_number(number)
            )
        })
}

/// An optional directory option, made absolute (so a later
/// `process.chdir()` changes nothing).
///
/// # Arguments
///
/// * `value` - The option as read
/// * `what`, `label` - The call and the option, for messages
///
/// # Errors
///
/// The read's message; a message for an empty path or one that cannot be
/// made absolute.
fn directory(
    value: Result<Option<String>, String>,
    what: &str,
    label: &str,
) -> Result<Option<PathBuf>, String> {
    let Some(text) = value? else {
        return Ok(None);
    };
    if text.is_empty() {
        return Err(format!("{what}: `{label}` must not be empty"));
    }
    std::path::absolute(&text)
        .map(Some)
        .map_err(|error| format!("{what}: `{label}` cannot be made absolute: {error}"))
}

/// The inventory `options.inventory` names: a `SiteInventory`'s records,
/// a file, or (absent) the default file.
///
/// # Arguments
///
/// * `env` - The calling env
/// * `value` - The option and its type, if given
/// * `what` - The call, for messages
///
/// # Errors
///
/// `InvalidArg` for another type; [`SiteInventory::load`]'s errors.
fn load_inventory(
    env: &Env,
    value: Option<(Unknown<'_>, ValueType)>,
    what: &str,
) -> napi::Result<Inventory> {
    match value {
        None => Ok(SiteInventory::load(env, None)?.inventory().clone()),
        Some((path, ValueType::String)) => {
            Ok(SiteInventory::load(env, Some(path))?.inventory().clone())
        }
        Some((object, ValueType::Object)) if SiteInventory::instance_of(env, &object)? => {
            // Checked to be a `SiteInventory` (napi checks its type tag too).
            let instance = ClassInstance::<SiteInventory>::from_unknown(object)?;
            Ok(instance.inventory().clone())
        }
        Some((_, kind)) => Err(invalid_arg(
            env,
            &format!(
                "{what}: `options.inventory` must be a SiteInventory or a path string, got {}",
                type_name(kind)
            ),
        )),
    }
}

/// The CLI's control directory, `~/.apvm/ssh-mux`, when the home
/// directory is known (else no shared connections).
fn default_control_dir() -> Option<PathBuf> {
    let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
    Some(home.join(".apvm").join(layout::SSH_CONTROL_DIR_NAME))
}

/// A method's optional `onEvent` callback, made callable from any thread.
///
/// # Arguments
///
/// * `value` - The argument
/// * `what` - The call, for messages
///
/// # Errors
///
/// A message when it is given but is not a function.
pub(crate) fn read_on_event(
    value: Option<Unknown<'_>>,
    what: &str,
) -> Result<Option<ThreadsafeFunction<JsSiteEvent>>, String> {
    read_threadsafe(value, what, "onEvent")
}

/// An optional callback argument `name`, made callable from any thread
/// with events of type `T`.
///
/// # Arguments
///
/// * `value` - The argument
/// * `what` - The call, for messages
/// * `name` - The argument's name (`onBuild`)
///
/// # Errors
///
/// A message when it is given but is not a function.
pub(crate) fn read_threadsafe<T>(
    value: Option<Unknown<'_>>,
    what: &str,
    name: &str,
) -> Result<Option<ThreadsafeFunction<T>>, String>
where
    T: 'static + JsValuesTupleIntoVec,
    ThreadsafeFunction<T>: FromNapiValue,
{
    let Some(value) = present(value)? else {
        return Ok(None);
    };
    check_function(&value, what, name)?;
    ThreadsafeFunction::from_unknown(value)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// `isInstalled()`/`isActive()`'s site and slug.
///
/// # Errors
///
/// A message for a non-string or a refused slug.
fn read_answer(site: Unknown<'_>, slug: Unknown<'_>, what: &str) -> Result<(String, Slug), String> {
    let site = string_argument(site, what, "site")?;
    let typed = string_argument(slug, what, "slug")?;
    let slug = slugs_of(std::slice::from_ref(&typed), what, "slug")?
        .pop()
        .ok_or_else(|| format!("{what}: `slug` is required"))?;
    Ok((site, slug))
}

// =============================================================================
// Running a call
// =============================================================================

/// Why a call's promise rejects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// A JS `Error` with this `code` and message.
    Coded {
        /// The `err.code`.
        code: String,
        /// The message.
        message: String,
        /// Its other properties (a core error's details:
        /// [`core_error_props`]).
        props: ErrorProps,
    },
    /// A [`Self::Coded`] rejection of a call that failed after its run log
    /// started: the log's path is `err.log` too ([`Self::with_log`]).
    Logged {
        /// The `err.code`.
        code: String,
        /// The message.
        message: String,
        /// The `err.log`: the run log's path.
        log: String,
        /// Its other properties, as [`Self::Coded`]'s.
        props: ErrorProps,
    },
    /// The env was torn down (no JavaScript sees it).
    Cancelled,
}

impl From<Cancelled> for Rejection {
    /// The env's teardown, or an abort as the error its caller gets.
    fn from(cancelled: Cancelled) -> Self {
        match cancelled {
            Cancelled::TornDown => Self::Cancelled,
            Cancelled::Aborted => Self::coded(BUILD_CANCELLED, cancelled.message()),
        }
    }
}

impl Rejection {
    /// A [`Self::Coded`] rejection with no other properties.
    ///
    /// # Arguments
    ///
    /// * `code` - The `err.code`
    /// * `message` - The message
    pub(crate) fn coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Coded {
            code: code.into(),
            message: message.into(),
            props: Vec::new(),
        }
    }

    /// A refused argument (`InvalidArg`).
    ///
    /// # Arguments
    ///
    /// * `message` - Why
    pub(crate) fn invalid(message: String) -> Self {
        Self::coded(Status::InvalidArg.as_ref(), message)
    }

    /// A core error, with its JS code ([`core_error_code`]), message
    /// ([`core_message`]) and details ([`core_error_props`]).
    ///
    /// # Arguments
    ///
    /// * `error` - The core error
    pub(crate) fn core(error: &apvm_core::Error) -> Self {
        Self::Coded {
            code: core_error_code(error),
            message: core_message(error),
            props: core_error_props(error),
        }
    }

    /// This rejection with what its run log became (a call that failed
    /// after its log started): the log's path as `err.log` when it was
    /// written whole; why it was not (cannot start, incomplete: a report's
    /// `run_log` warnings) appended to the message, `(run log: …)`, as a
    /// rejection has no warnings. Unchanged when it is not a
    /// [`Self::Coded`] one.
    ///
    /// # Arguments
    ///
    /// * `log` - The run log's outcome
    pub(crate) fn with_log(self, log: LogOutcome) -> Self {
        let Self::Coded {
            code,
            mut message,
            props,
        } = self
        else {
            return self;
        };
        if !log.notes.is_empty() {
            message = format!("{message} (run log: {})", log.notes.join("; "));
        }
        match log.path {
            Some(log) => Self::Logged {
                code,
                message,
                log,
                props,
            },
            None => Self::Coded {
                code,
                message,
                props,
            },
        }
    }

    /// The JS error.
    ///
    /// # Arguments
    ///
    /// * `env` - The env the promise settles in
    fn into_napi(self, env: &Env) -> napi::Error {
        match self {
            Self::Coded {
                code,
                message,
                props,
            } => js_error_with(env, &code, &message, &props),
            Self::Logged {
                code,
                message,
                log,
                mut props,
            } => {
                props.push(("log", ErrorProp::Text(log)));
                js_error_with(env, &code, &message, &props)
            }
            Self::Cancelled => Cancelled::TornDown.into(),
        }
    }
}

/// A library refusal as a rejection, with its PascalCase code.
///
/// # Arguments
///
/// * `error` - The library's error
pub(crate) fn sites(error: apvm_sites::Error) -> Rejection {
    Rejection::coded(sites_error_code(error.code()), error.to_string())
}

/// [`spawn_until`] for a call its caller cannot abort.
///
/// # Arguments
///
/// * `env` - The calling env
/// * `work` - The call's work, or why its arguments were refused
///
/// # Errors
///
/// As [`spawn_until`]'s.
pub(crate) fn spawn<'env, V, F>(
    env: &'env Env,
    work: Result<F, String>,
) -> napi::Result<PromiseRaw<'env, V>>
where
    V: ToNapiValue + Send + 'static,
    F: Future<Output = Result<V, Rejection>> + Send + 'static,
{
    spawn_until(env, None, work)
}

/// Run `work` (or reject with its refusal) under the env's call guard until
/// `signal` aborts, and return a promise for it: a rejection becomes a JS
/// `Error` with its `code` on the JS thread.
///
/// The signal is read last, so a call refused for another argument never
/// touches it. Its listener is removed on every way out: by the completion
/// callback, which always runs ([`outcome`] turns a panic into a rejection;
/// napi-rs would drop the callback uncalled) unless the env goes away with
/// the signal; or here, when there is no promise.
///
/// # Arguments
///
/// * `env` - The calling env
/// * `signal` - The caller's `AbortSignal` (not checked yet), if given
/// * `work` - The call's work, or why its arguments were refused
///
/// # Errors
///
/// When the call cannot be registered or the promise created.
pub(crate) fn spawn_until<'env, V, F>(
    env: &'env Env,
    signal: Option<Object<'_>>,
    work: Result<F, String>,
) -> napi::Result<PromiseRaw<'env, V>>
where
    V: ToNapiValue + Send + 'static,
    F: Future<Output = Result<V, Rejection>> + Send + 'static,
{
    let work = settle_read(env, work);
    let call = teardown::begin_call(env)?;
    let read = work.and_then(|work| {
        let watch = signal.map(|signal| settle_read(env, AbortWatch::start(env, &signal)));
        Ok((work, watch.transpose()?.map(Arc::new)))
    });
    let (work, watch) = match read {
        Ok((work, watch)) => (Ok(work), watch),
        Err(refusal) => (Err(refusal), None),
    };
    let abort = watch.as_ref().map(|watch| watch.receiver());
    let settling = watch.clone();
    let task = async move { Ok(outcome(call, abort, work).await) };
    let promise = env.spawn_future_with_callback(task, move |env, outcome| {
        let aborted = settling.is_some_and(|watch| watch.end(env));
        settled(outcome, aborted).map_err(|rejection| rejection.into_napi(env))
    });
    if let (Err(_), Some(watch)) = (&promise, watch) {
        watch.end(env);
    }
    promise
}

/// What a call's work comes to, off the JS thread. A panic is a
/// `GenericFailure` rejection with its message, as napi-rs reports one.
///
/// # Arguments
///
/// * `call` - The call's guard
/// * `abort` - Becomes `true` when the caller aborts
/// * `work` - The call's work, or why its arguments were refused
///
/// # Errors
///
/// The rejection: the refusal (`InvalidArg`), the work's own, its panic, or
/// why it was stopped ([`Cancelled`]).
async fn outcome<V>(
    call: CallGuard,
    abort: Option<watch::Receiver<bool>>,
    work: Result<impl Future<Output = Result<V, Rejection>>, String>,
) -> Result<V, Rejection> {
    let work = work.map_err(Rejection::invalid)?;
    let mut running = pin!(call.run_until(abort, work));
    // Never polled again after a panic: that ends it.
    std::future::poll_fn(|cx| {
        catch_unwind(AssertUnwindSafe(|| running.as_mut().poll(cx)))
            .unwrap_or_else(|panic| Poll::Ready(Err(panicked(panic.as_ref()))))
    })
    .await
}

/// A panic as a rejection.
///
/// # Arguments
///
/// * `panic` - What it carries: a message, but for `panic_any`
fn panicked(panic: &(dyn Any + Send)) -> Rejection {
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Panic in async function");
    Rejection::coded(Status::GenericFailure.as_ref(), message)
}

/// What a call's promise settles with, decided on the JS thread. An abort up
/// to this moment cancels the call, even one whose work had already ended and
/// whose outcome was only waiting for this thread.
///
/// # Arguments
///
/// * `outcome` - What the work came to
/// * `aborted` - Whether the caller aborted
fn settled<V>(outcome: Result<V, Rejection>, aborted: bool) -> Result<V, Rejection> {
    if aborted {
        return Err(Cancelled::Aborted.into());
    }
    outcome
}

/// A read of JS arguments, with what an argument threw (a getter, a
/// `Proxy` trap) cleared: left pending, the raw exception would be thrown
/// synchronously instead of the call's `InvalidArg` rejection (or throw).
/// The message names what was thrown ([`take_pending_exception`]).
///
/// # Arguments
///
/// * `env` - The calling env
/// * `read` - The read, or why it failed
pub(crate) fn settle_read<T>(env: &Env, read: Result<T, String>) -> Result<T, String> {
    let Err(message) = read else {
        return read;
    };
    Err(match take_pending_exception(env) {
        Some(thrown) => format!("an argument threw while it was read: {thrown}"),
        None => message,
    })
}

/// Refuse targets the inventory cannot resolve before a run log is
/// started (the library resolves them again: cheap, and it never reaches
/// a site for refused ones).
///
/// # Returns
///
/// What to know about the selection (an empty group, …).
///
/// # Errors
///
/// The library's refusal.
fn check_targets(
    manager: &apvm_sites::SiteManager,
    targets: &Targets,
) -> Result<Vec<TargetWarning>, Rejection> {
    manager
        .inventory()
        .resolve_targets(targets)
        .map(|resolved| resolved.warnings)
        .map_err(sites)
}

/// Plan `operation` on `targets`, then (unless a dry run) apply it: one
/// run log (opening with `inputs`' lines), every event to `on_event`.
/// Refused targets and requests no site can satisfy reject before the run
/// log starts or any site is reached.
///
/// # Arguments
///
/// * `context` - The manager, hints and run-log directory
/// * `targets` - The sites
/// * `operation` - The request, its options and whether to apply it
/// * `on_event` - The JS callback
/// * `inputs` - What the call brings besides the plan (an install's
///   packages)
///
/// # Errors
///
/// The library's refusal (`InvalidArg`).
async fn run_operation(
    context: &Context,
    targets: &Targets,
    operation: Operation,
    on_event: Option<ThreadsafeFunction<JsSiteEvent>>,
    inputs: RunInputs,
) -> Result<Lifecycle, Rejection> {
    let selection = precheck(context, targets, &operation)?;
    let kind = operation.request.kind();
    let run = Run::start(context.log_dir.as_deref(), kind.as_str(), on_event);
    inputs.log.iter().for_each(|line| run.note(line));
    let outcome = plan_and_apply(context, targets, operation, &run.reporter()).await;
    let log = run.finish();
    Ok(match outcome? {
        Planned::DryRun(plan) => Either::A(JsPlanReport::new(&plan, &selection, &inputs, log)),
        Planned::Applied(report, record) => {
            Either::B(JsReport::new(&report, &record, &selection, &inputs, log))
        }
    })
}

/// Refuse, before a run log starts or any site is reached, targets the
/// inventory cannot resolve and a request no site can satisfy (no slug,
/// an unknown project: the planner refuses it whatever the sites hold, so
/// it is asked with none).
///
/// # Arguments
///
/// * `context` - The manager and hints
/// * `targets` - The sites
/// * `operation` - What to do
///
/// # Returns
///
/// What to know about the selection (an empty group, …).
///
/// # Errors
///
/// The library's refusal (`InvalidArg`).
pub(crate) fn precheck(
    context: &Context,
    targets: &Targets,
    operation: &Operation,
) -> Result<Vec<TargetWarning>, Rejection> {
    let selection = check_targets(&context.manager, targets)?;
    plan(
        operation.request.clone(),
        operation.options,
        &context.hints,
        &[],
    )
    .map_err(sites)?;
    Ok(selection)
}

impl Context {
    /// Where run logs go, if anywhere.
    pub(crate) fn log_dir(&self) -> Option<&Path> {
        self.log_dir.as_deref()
    }

    /// The manager a call works with: the shared one, or, for a call with
    /// its own lock wait, a new one over the same inventory, hints and
    /// SSH options (their per-server limits are shared by every clone).
    ///
    /// # Arguments
    ///
    /// * `lock_wait` - The call's `lockWaitSecs`, if given
    pub(crate) fn manager_for(&self, lock_wait: Option<Duration>) -> Arc<apvm_sites::SiteManager> {
        let Some(wait) = lock_wait else {
            return Arc::clone(&self.manager);
        };
        Arc::new(apvm_sites::SiteManager::new(
            self.manager.inventory().clone(),
            PluginHints::clone(&self.hints),
            self.session.clone().with_lock_wait(wait),
        ))
    }
}

/// How a lifecycle call ended.
enum Planned {
    /// A dry run: the plan.
    DryRun(BatchPlan<Unbound>),
    /// Applied: the report, and the plan it applied.
    Applied(Report, PlanRecord),
}

/// Plan, then apply unless `operation` is a dry run (plan §4.4; no
/// confirmation: the call is the intent).
///
/// # Arguments
///
/// * `context` - The manager
/// * `targets` - The sites
/// * `operation` - What to do
/// * `reporter` - Receives the events
///
/// # Errors
///
/// The library's refusal of the request or targets, or of binding the plan
/// (no package is bound: an install's zips are part of its request, so only
/// builds need binding, P8.7).
async fn plan_and_apply(
    context: &Context,
    targets: &Targets,
    operation: Operation,
    reporter: &dyn SiteReporter,
) -> Result<Planned, Rejection> {
    let manager = context.manager_for(operation.lock_wait);
    let planned = manager
        .plan(operation.request, operation.options, targets, reporter)
        .await
        .map_err(sites)?;
    if operation.dry_run {
        return Ok(Planned::DryRun(planned));
    }
    let bound = planned.bind(Vec::new()).map_err(sites)?;
    let record = PlanRecord::of(&bound);
    let report = manager.apply(bound, reporter).await;
    Ok(Planned::Applied(report, record))
}

/// One call's event receivers: the JS callback and the run log.
pub(crate) struct Run {
    /// The JS callback, if one was given.
    events: Option<JsSiteReporter>,
    /// The run log.
    log: RunLog,
}

impl Run {
    /// Start a call's run ([`RunLog::start`]).
    ///
    /// # Arguments
    ///
    /// * `dir` - The run-log directory
    /// * `operation` - The log's name (`list`)
    /// * `on_event` - The JS callback
    pub(crate) fn start(
        dir: Option<&Path>,
        operation: &str,
        on_event: Option<ThreadsafeFunction<JsSiteEvent>>,
    ) -> Self {
        Self {
            events: on_event.map(JsSiteReporter::new),
            log: RunLog::start(dir, operation),
        }
    }

    /// The reporter that passes each event to the callback, then the log.
    pub(crate) fn reporter(&self) -> Fanout<'_> {
        let mut reporters: Vec<&dyn SiteReporter> = Vec::new();
        if let Some(events) = &self.events {
            reporters.push(events);
        }
        if let Some(log) = &self.log.file {
            reporters.push(log);
        }
        Fanout::new(reporters)
    }

    /// Write a line of the call's own to the run log, if one is written
    /// ([`LogFileReporter::note`]).
    ///
    /// # Arguments
    ///
    /// * `line` - The text
    pub(crate) fn note(&self, line: &str) {
        if let Some(log) = &self.log.file {
            log.note(line);
        }
    }

    /// End the run: the log's outcome (the callback is released).
    pub(crate) fn finish(self) -> LogOutcome {
        self.log.finish()
    }
}

/// A call's run log (none without a directory).
struct RunLog {
    /// The log, if one is written.
    file: Option<LogFileReporter>,
    /// Why there is no log although a directory was given.
    notes: Vec<String>,
}

impl RunLog {
    /// Start the log of `operation` in `dir` (when given); a log that
    /// cannot be started is a warning, since a read changes nothing.
    ///
    /// # Arguments
    ///
    /// * `dir` - The run-log directory
    /// * `operation` - The log's name (`list`)
    fn start(dir: Option<&Path>, operation: &str) -> Self {
        let mut log = Self {
            file: None,
            notes: Vec::new(),
        };
        if let Some(dir) = dir {
            match LogFileReporter::create(dir, operation) {
                Ok(file) => log.file = Some(file),
                Err(error) => log.notes.push(format!(
                    "cannot start the run log in {}: {error}",
                    printable(&path_text(dir))
                )),
            }
        }
        log
    }

    /// End the log: its path, or why it is incomplete.
    fn finish(self) -> LogOutcome {
        let mut outcome = LogOutcome {
            path: None,
            notes: self.notes,
        };
        if let Some(file) = self.file {
            let path = path_text(file.path());
            match file.finish() {
                Ok(written) => outcome.path = Some(path_text(&written)),
                Err(error) => outcome.notes.push(format!(
                    "the run log {} is incomplete: {error}",
                    printable(&path)
                )),
            }
        }
        outcome
    }
}

/// A status query: targets, plugins and expectations.
struct Question {
    /// The sites.
    targets: Targets,
    /// The plugins.
    plugins: PluginSelection,
    /// What is asserted.
    expectations: Expectations,
}

impl Question {
    /// Ask it: refused queries and targets reject before the run log
    /// starts.
    ///
    /// # Arguments
    ///
    /// * `context` - The manager, hints and run-log directory
    /// * `operation` - The log's name
    /// * `on_event` - The JS callback
    ///
    /// # Errors
    ///
    /// The library's refusal (`InvalidArg`).
    async fn ask(
        &self,
        context: &Context,
        operation: &str,
        on_event: Option<ThreadsafeFunction<JsSiteEvent>>,
    ) -> Result<(StatusReport, LogOutcome), Rejection> {
        let query = Query {
            plugins: &self.plugins,
            expectations: &self.expectations,
        };
        check_query(query, &context.hints).map_err(sites)?;
        check_targets(&context.manager, &self.targets)?;
        let run = Run::start(context.log_dir.as_deref(), operation, on_event);
        let report = context
            .manager
            .status(&self.targets, query, &run.reporter())
            .await
            .map_err(sites)?;
        Ok((report, run.finish()))
    }
}

/// The answer of a one-site, one-plugin assertion: `true` met, `false`
/// definitively not met.
///
/// # Arguments
///
/// * `report` - The query's report
/// * `log` - The run log, if one was written
///
/// # Errors
///
/// `Undetermined` with why, when the site cannot tell.
fn answer(report: &StatusReport, log: Option<&str>) -> Result<bool, Rejection> {
    match report.verdict() {
        Verdict::Met => Ok(true),
        Verdict::NotMet => Ok(false),
        Verdict::Undetermined => Err(Rejection::coded(UNDETERMINED, undetermined(report, log))),
    }
}

/// Why a one-site query cannot be answered, with where to look next.
///
/// # Arguments
///
/// * `report` - The query's report
/// * `log` - The run log, if one was written
fn undetermined(report: &StatusReport, log: Option<&str>) -> String {
    let mut message = report.sites.first().map_or_else(
        || "cannot tell: no site was checked".to_string(),
        |site| match &site.outcome {
            Err(error) => format!(
                "cannot tell: site '{}' could not be checked ({}): {error}\n  diagnose: \
                 manager.probe({{ sites: ['{}'] }})",
                site.site,
                error.code(),
                site.site
            ),
            Ok(status) => {
                let why = status.rows.iter().find_map(|row| match &row.check {
                    Check::Undetermined(why) => Some(why.to_string()),
                    _ => None,
                });
                format!(
                    "cannot tell on site '{}': {}",
                    site.site,
                    why.unwrap_or_else(|| "the plugin could not be checked".to_string())
                )
            }
        },
    );
    if let Some(log) = log {
        message.push_str(&format!("\n  run log: {}", printable(log)));
    }
    message
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use apvm_sites::ops::status::{Observed, SiteStatus, SiteStatusRun, StatusRow, Unknown};

    use super::*;

    /// A one-site report whose site has `rows`, or failed.
    fn report(outcome: Result<Vec<StatusRow>, apvm_sites::Error>) -> StatusReport {
        StatusReport {
            sites: vec![SiteStatusRun {
                site: "shop".into(),
                attempts: 3,
                outcome: outcome.map(|rows| SiteStatus {
                    rows,
                    unselected: Vec::new(),
                    warnings: Vec::new(),
                }),
            }],
            warnings: Vec::new(),
        }
    }

    /// A row of `akismet` checked as `check`.
    fn row(check: Check) -> StatusRow {
        StatusRow {
            plugin: Slug::new("akismet").unwrap(),
            observed: Observed::Absent,
            check,
            ownership: None,
        }
    }

    #[test]
    fn answers_are_true_when_met_false_when_not_and_rejected_otherwise() {
        assert_eq!(answer(&report(Ok(vec![row(Check::Met)])), None), Ok(true));
        let not_met = row(Check::NotMet(Vec::new()));
        assert_eq!(answer(&report(Ok(vec![not_met])), None), Ok(false));
        let unknown = Check::Undetermined(Unknown::Variant {
            label: "pro-?".into(),
        });
        let Err(Rejection::Coded { code, message, .. }) =
            answer(&report(Ok(vec![row(unknown)])), Some("/l/x.log"))
        else {
            panic!("undetermined rejects");
        };
        assert_eq!(code, "Undetermined");
        assert_eq!(
            message,
            "cannot tell on site 'shop': the variant is unknown ('pro-?')\n  run log: /l/x.log"
        );
    }

    #[test]
    fn an_unreachable_site_is_undetermined_never_false() {
        let unreachable = apvm_sites::Error::Timeout {
            after: Duration::from_secs(10),
            started: false,
        };
        let Err(Rejection::Coded { code, message, .. }) = answer(&report(Err(unreachable)), None)
        else {
            panic!("a failed site rejects");
        };
        assert_eq!(code, UNDETERMINED);
        assert!(
            message.starts_with("cannot tell: site 'shop' could not be checked (timeout): "),
            "{message}"
        );
        assert!(
            message.ends_with("\n  diagnose: manager.probe({ sites: ['shop'] })"),
            "{message}"
        );
        let empty = StatusReport {
            sites: Vec::new(),
            warnings: Vec::new(),
        };
        assert_eq!(answer(&empty, None), Ok(true), "nothing asserted is met");
        assert_eq!(
            undetermined(&empty, None),
            "cannot tell: no site was checked"
        );
    }

    #[test]
    fn jobs_are_one_to_thirty_two_and_default_to_four() {
        assert_eq!(read_jobs(None, "x()").map(|j| j.get()), Ok(4));
        assert_eq!(read_jobs(Some(1.0), "x()").map(|j| j.get()), Ok(1));
        assert_eq!(read_jobs(Some(32.0), "x()").map(|j| j.get()), Ok(32));
        let refused = [
            (0.0, "0"),
            (33.0, "33"),
            (f64::from(u32::MAX), "4294967295"),
            (-1.0, "-1"),
            (1.5, "1.5"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ];
        for (number, shown) in refused {
            assert_eq!(
                read_jobs(Some(number), "x()"),
                Err(format!(
                    "x(): `options.jobs` must be a whole number from 1 to 32, got {shown}"
                ))
            );
        }
    }

    #[test]
    fn directories_are_made_absolute_and_never_empty() {
        assert_eq!(directory(Ok(None), "x()", "d"), Ok(None));
        assert_eq!(
            directory(Ok(Some(String::new())), "x()", "d"),
            Err("x(): `d` must not be empty".to_string())
        );
        let relative = directory(Ok(Some("logs".into())), "x()", "d")
            .unwrap()
            .unwrap();
        assert!(relative.is_absolute() && relative.ends_with("logs"));
        assert_eq!(
            directory(Err("bad".into()), "x()", "d"),
            Err("bad".to_string())
        );
    }

    #[test]
    fn library_refusals_keep_their_pascal_case_code() {
        let refused = apvm_sites::Error::InvalidInput {
            subject: "targets".into(),
            problems: Vec::new(),
        };
        let Rejection::Coded { code, .. } = sites(refused) else {
            panic!("coded");
        };
        assert_eq!(code, "InvalidArg");
        let Rejection::Coded {
            code,
            message,
            props,
        } = Rejection::invalid("nope".into())
        else {
            panic!("coded");
        };
        assert_eq!((code.as_str(), message.as_str()), ("InvalidArg", "nope"));
        assert!(props.is_empty());
        assert_eq!(Rejection::from(Cancelled::TornDown), Rejection::Cancelled);
    }

    #[test]
    fn an_aborted_build_has_its_own_code() {
        assert_eq!(
            Rejection::from(Cancelled::Aborted),
            Rejection::coded("BuildCancelled", "The build was cancelled")
        );
    }

    /// A call's guard, of an env that stays.
    fn call() -> CallGuard {
        teardown::EnvCalls::new().begin()
    }

    /// Work that panics with `panic` once polled a second time.
    async fn panicking(panic: impl FnOnce()) -> Result<(), Rejection> {
        tokio::task::yield_now().await;
        panic();
        Ok(())
    }

    #[tokio::test]
    async fn work_that_panics_is_a_rejection() {
        // Not an unwinding task: napi-rs would never run the completion
        // callback, which removes the caller's abort listener.
        let cases: [(fn(), &str); 3] = [
            (|| panic!("static"), "static"),
            (|| panic!("number {}", 7), "number 7"),
            (|| std::panic::panic_any(7), "Panic in async function"),
        ];
        for (panic, message) in cases {
            assert_eq!(
                outcome(call(), None, Ok(panicking(panic))).await,
                Err(Rejection::coded("GenericFailure", message))
            );
        }
    }

    #[tokio::test]
    async fn an_outcome_is_the_works_own_or_its_refusal() {
        let done = async { Ok::<u8, Rejection>(7) };
        assert_eq!(outcome(call(), None, Ok(done)).await, Ok(7));
        let failed = async { Err::<u8, _>(Rejection::coded("X", "x")) };
        assert_eq!(
            outcome(call(), None, Ok(failed)).await,
            Err(Rejection::coded("X", "x"))
        );
        let refused: Result<std::future::Ready<Result<u8, Rejection>>, _> = Err("bad".to_string());
        assert_eq!(
            outcome(call(), None, refused).await,
            Err(Rejection::invalid("bad".to_string()))
        );
    }

    #[tokio::test]
    async fn an_aborted_call_never_starts_its_work() {
        let abort = watch::Sender::new(true);
        let work = panicking(|| panic!("it ran"));
        assert_eq!(
            outcome(call(), Some(abort.subscribe()), Ok(work)).await,
            Err(Cancelled::Aborted.into())
        );
    }

    #[test]
    fn an_abort_before_the_promise_settles_replaces_any_outcome() {
        let failed = || Rejection::coded("BuildTimedOut", "too late");
        assert_eq!(settled(Ok(7), true), Err(Cancelled::Aborted.into()));
        assert_eq!(
            settled::<u8>(Err(failed()), true),
            Err(Cancelled::Aborted.into())
        );
        assert_eq!(settled(Ok(7), false), Ok(7));
        assert_eq!(settled::<u8>(Err(failed()), false), Err(failed()));
    }

    #[test]
    fn a_coded_rejection_carries_what_its_run_log_became() {
        let refused = || Rejection::invalid("nope".into());
        let log = |path: Option<&str>, notes: &[&str]| LogOutcome {
            path: path.map(str::to_string),
            notes: notes.iter().map(|note| (*note).to_string()).collect(),
        };
        // Written whole: its path is `err.log`.
        assert_eq!(
            refused().with_log(log(Some("/logs/a-install.log"), &[])),
            Rejection::Logged {
                code: "InvalidArg".into(),
                message: "nope".into(),
                log: "/logs/a-install.log".into(),
                props: Vec::new(),
            }
        );
        // No log asked for: unchanged.
        assert_eq!(refused().with_log(log(None, &[])), refused());
        // Not written, or incomplete: why is in the message, never lost.
        let incomplete = "the run log '/logs/a.log' is incomplete: disk full";
        assert_eq!(
            refused().with_log(log(None, &[incomplete])),
            Rejection::Coded {
                code: "InvalidArg".into(),
                message: format!("nope (run log: {incomplete})"),
                props: Vec::new(),
            }
        );
        assert_eq!(
            refused().with_log(log(Some("/logs/b.log"), &["a", "b"])),
            Rejection::Logged {
                code: "InvalidArg".into(),
                message: "nope (run log: a; b)".into(),
                log: "/logs/b.log".into(),
                props: Vec::new(),
            }
        );
        // A cancelled call has no error to carry it.
        assert_eq!(
            Rejection::Cancelled.with_log(log(Some("/logs/a.log"), &["x"])),
            Rejection::Cancelled
        );
    }

    #[test]
    fn a_core_rejection_keeps_its_details_with_its_run_log() {
        let error = apvm_core::Error::ForkApprovalStale {
            pr: 3,
            approved: "a".repeat(40),
            current: None,
        };
        let props = core_error_props(&error);
        assert_eq!(
            Rejection::core(&error),
            Rejection::Coded {
                code: "ForkApprovalStale".into(),
                message: error.to_string(),
                props: props.clone(),
            }
        );
        let logged = Rejection::core(&error).with_log(LogOutcome {
            path: Some("/logs/a.log".into()),
            notes: Vec::new(),
        });
        assert_eq!(
            logged,
            Rejection::Logged {
                code: "ForkApprovalStale".into(),
                message: error.to_string(),
                log: "/logs/a.log".into(),
                props,
            }
        );
    }

    #[test]
    fn a_call_shares_the_manager_unless_it_has_its_own_lock_wait() {
        let session = SessionOptions::new(SshOptions::new());
        let hints = PluginHints::new(Vec::new()).unwrap();
        let shared = apvm_sites::SiteManager::new(Inventory::new(), hints.clone(), session.clone());
        let context = Context {
            manager: Arc::new(shared),
            hints: Arc::new(hints),
            log_dir: None,
            session,
        };
        let default = context.manager_for(None);
        assert!(Arc::ptr_eq(&default, &context.manager));
        let own = context.manager_for(Some(Duration::ZERO));
        assert!(!Arc::ptr_eq(&own, &context.manager));
        assert_eq!(own.inventory(), context.manager.inventory());
    }

    #[test]
    fn runs_without_a_directory_write_no_log() {
        let log = RunLog::start(None, "list");
        assert!(log.file.is_none() && log.notes.is_empty());
        assert_eq!(log.finish(), LogOutcome::default());
    }

    #[test]
    fn runs_log_into_their_directory_or_say_why_not() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = RunLog::start(Some(dir.path()), "list").finish();
        let path = outcome.path.expect("a log");
        assert!(path.ends_with("-list.log"), "{path}");
        assert!(outcome.notes.is_empty());
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let outcome = RunLog::start(Some(&file), "list").finish();
        assert_eq!(outcome.path, None);
        assert_eq!(outcome.notes.len(), 1);
        assert!(
            outcome.notes[0].starts_with("cannot start the run log in "),
            "{:?}",
            outcome.notes
        );
    }
}

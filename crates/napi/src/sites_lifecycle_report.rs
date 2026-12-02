//! What the lifecycle methods resolve with (plan §11, P7.5): the plan of a
//! `dryRun` ([`JsPlanReport`], `dryRun: true`) or the result of an applied
//! run ([`JsReport`], `dryRun: false`).
//!
//! The shapes are the CLI's `--json` documents (`apvm wp activate|…
//! --json`, schema 1) in camelCase, without `schema` and, since Node never
//! asks (plan §11 "No prompts"), without the plan's `confirmation`.
//! Nullable fields are always present. Notes and warnings are `{ kind,
//! message }`, with the stable kinds and words of
//! [`apvm_sites::ops::words`] (the CLI's), their site text escaped;
//! selection warnings have kind `targets`, the run log's problems
//! `run_log`, an install's package warnings `package_*` with their `file`.
//! An install's reports also list its inspected `packages` (the CLI shows
//! them as text). Commands, stderr lines and other raw site text stay
//! unescaped: escape them before showing them in a terminal.

use apvm_sites::TargetWarning;
use apvm_sites::ops::model::{
    Action, Disposition, Now, PlanItem, PlanUser, PlanWarning, SitePlan, SiteVariant,
};
use apvm_sites::ops::ownership::{Listing, OwnershipReport};
use apvm_sites::ops::plan::BatchPlan;
use apvm_sites::ops::record::PlanRecord;
use apvm_sites::ops::report::{ItemReport, Report, SiteReport, StepFailure};
use apvm_sites::ops::words;
use apvm_sites::wp::ActivationScope;
use napi_derive::napi;

use crate::sites_install::{JsPackage, RunInputs};
use crate::sites_progress::count;
use crate::sites_report::{JsSiteError, JsWpUser, LogOutcome};

/// The kind of the selection's warnings.
const TARGETS: &str = "targets";

/// The kind of the run log's problems.
const RUN_LOG: &str = "run_log";

// =============================================================================
// Shared
// =============================================================================

/// A note or warning (the lifecycle reports' and `runWp()`'s).
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsNote {
    /// Its stable kind (`switch`, `missing_dependency`, `lock_left_in_flight`,
    /// `wp_user_missing`, `timeout_clamped`, `same_install`, …; `targets`
    /// for the selection's warnings, `run_log` for the run log's
    /// problems).
    pub kind: String,
    /// In words (site text escaped).
    pub message: String,
    /// The local file it is about (an install's package warnings: the zip's
    /// absolute path as resolved at the call); absent otherwise.
    pub file: Option<String>,
}

impl JsNote {
    /// A note of `kind`.
    ///
    /// # Arguments
    ///
    /// * `pair` - Its kind and message ([`words`])
    pub(crate) fn of((kind, message): (&str, String)) -> Self {
        Self {
            kind: kind.to_string(),
            message,
            file: None,
        }
    }
}

/// The batch's warnings: the selection's, then the plan's, then the
/// call's own (an install's package warnings), then the run log's
/// problems.
///
/// # Arguments
///
/// * `targets` - The selection's warnings
/// * `plan` - The batch's plan warnings
/// * `own` - The call's own warnings
/// * `log` - The run log's problems
fn batch_warnings(
    targets: &[TargetWarning],
    plan: &[PlanWarning],
    own: &[JsNote],
    log: Vec<String>,
) -> Vec<JsNote> {
    let selection = targets
        .iter()
        .map(|warning| JsNote::of((TARGETS, warning.to_string())));
    let log = log
        .into_iter()
        .map(|message| JsNote::of((RUN_LOG, message)));
    selection
        .chain(plan_warnings(plan))
        .chain(own.iter().cloned())
        .chain(log)
        .collect()
}

/// Plan warnings as notes.
///
/// # Arguments
///
/// * `warnings` - The warnings
fn plan_warnings(warnings: &[PlanWarning]) -> impl Iterator<Item = JsNote> + '_ {
    warnings.iter().map(|w| JsNote::of(words::warning(w)))
}

/// The WordPress user a plan's site acts as; `None` without one (`wpUser:
/// false`, or none eligible: the items say `wp_user_missing`).
///
/// # Arguments
///
/// * `user` - The plan's user
fn plan_user(user: Option<&PlanUser>) -> Option<JsWpUser> {
    match user {
        Some(PlanUser::User(user)) => Some(JsWpUser::from(user)),
        _ => None,
    }
}

// =============================================================================
// Plan (dry run)
// =============================================================================

/// What a plugin is before the plan.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsNow {
    /// `absent`, WP-CLI's status, or `null` when it cannot be told.
    pub status: Option<String>,
    /// The `Version` header, if any.
    pub version: Option<String>,
    /// The variant's name, for a plugin with variants (`null` when unknown
    /// or without variants).
    pub variant: Option<String>,
    /// Whether the variant is known; `null` without variants.
    pub variant_known: Option<bool>,
}

impl From<&Now> for JsNow {
    /// The JS form of a plugin's state before the plan.
    fn from(now: &Now) -> Self {
        let mut js = Self {
            status: None,
            version: None,
            variant: None,
            variant_known: None,
        };
        match now {
            Now::Absent => js.status = Some("absent".into()),
            Now::Installed(installed) => {
                js.status = Some(installed.status.as_str().to_string());
                js.version = installed.version.clone();
                js.variant = match &installed.variant {
                    Some(SiteVariant::Known(name)) => Some(name.clone()),
                    _ => None,
                };
                js.variant_known = installed
                    .variant
                    .as_ref()
                    .map(|variant| matches!(variant, SiteVariant::Known(_)));
            }
            _ => {}
        }
        js
    }
}

/// Another site of a multisite network.
#[napi(object)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsSubsite {
    /// Its blog ID.
    pub id: f64,
    /// Its URL (raw).
    pub url: String,
}

/// A planned step.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsPlannedStep {
    /// `deactivate`, `switch_off`, `activate`, `reactivate`, `uninstall`,
    /// `reset`, `delete`, `check_ownership`, `repair_ownership`,
    /// `boot_check`, `deactivate_subsite`, `install`, `replace`.
    pub action: String,
    /// The plugin it acts on (a sibling for `switch_off`).
    pub plugin: String,
    /// Network-wide (multisite).
    pub network: bool,
    /// The other site of the network it acts on (`deactivate_subsite`).
    pub subsite: Option<JsSubsite>,
    /// The step in words, as the CLI's plan shows it.
    pub text: String,
}

/// A planned item: one plugin on one site.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsPlannedItem {
    /// The slug.
    pub plugin: String,
    /// What it is now.
    pub now: JsNow,
    /// What happens to it.
    #[napi(ts_type = "'act' | 'no-op' | 'skipped' | 'blocked'")]
    pub disposition: String,
    /// A block's code (`variant_conflict`, `not_installed`, …).
    pub code: Option<String>,
    /// A skip's or block's reason.
    pub message: Option<String>,
    /// Its steps, in order.
    pub steps: Vec<JsPlannedStep>,
    /// What its family's guards will do (plan §6.9).
    pub notes: Vec<JsNote>,
}

/// A planned site.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsSitePlan {
    /// The site id.
    pub site: String,
    /// The WordPress user its changes act as (plan §6.16); `null` without
    /// one.
    pub wp_user: Option<JsWpUser>,
    /// Its items, in plan order.
    pub items: Vec<JsPlannedItem>,
    /// The site's plan warnings.
    pub warnings: Vec<JsNote>,
}

/// A site that failed its preflight (probe or reads): nothing is planned
/// for it.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsFailedSite {
    /// The site id.
    pub site: String,
    /// The stable snake_case code (`ssh_unreachable`, …).
    pub code: String,
    /// What happened.
    pub message: String,
}

/// A `dryRun`'s plan: nothing was changed.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsPlanReport {
    /// The operation.
    #[napi(
        ts_type = "'install' | 'activate' | 'deactivate' | 'uninstall' | 'reset' | 'delete' | 'ownership'"
    )]
    pub operation: String,
    /// Always `true`: the plan of a dry run.
    #[napi(ts_type = "true")]
    pub dry_run: bool,
    /// No item is blocked and no site failed its preflight (the CLI's exit
    /// 0).
    pub ok: bool,
    /// Each planned site, in inventory order.
    pub sites: Vec<JsSitePlan>,
    /// Each site that failed its preflight.
    pub failed: Vec<JsFailedSite>,
    /// About the selection of sites, the whole batch, the packages and the
    /// run log.
    pub warnings: Vec<JsNote>,
    /// The packages an install inspected, in the order given (empty for
    /// the other operations).
    pub packages: Vec<JsPackage>,
    /// The run log, when one was written.
    pub log: Option<String>,
}

impl JsPlanReport {
    /// The JS form of a plan.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan
    /// * `targets` - The selection's warnings
    /// * `inputs` - The call's packages and their warnings
    /// * `log` - The run log's outcome
    pub(crate) fn new<S>(
        plan: &BatchPlan<S>,
        targets: &[TargetWarning],
        inputs: &RunInputs,
        log: LogOutcome,
    ) -> Self {
        Self {
            operation: plan.kind().as_str().to_string(),
            dry_run: true,
            ok: plannable(plan),
            sites: plan
                .sites()
                .iter()
                .map(|site| site_plan(site, plan_user(plan.wp_user(&site.site))))
                .collect(),
            failed: plan
                .failed()
                .iter()
                .map(|failure| JsFailedSite {
                    site: failure.site.clone(),
                    code: failure.error.code.as_str().to_string(),
                    message: failure.error.message.clone(),
                })
                .collect(),
            warnings: batch_warnings(targets, plan.warnings(), &inputs.warnings, log.notes),
            packages: inputs.packages.clone(),
            log: log.path,
        }
    }
}

/// Whether applying `plan` could do everything: no item is blocked and no
/// site failed its preflight.
///
/// # Arguments
///
/// * `plan` - The plan
fn plannable<S>(plan: &BatchPlan<S>) -> bool {
    let blocked = plan
        .sites()
        .iter()
        .flat_map(|site| &site.items)
        .any(|item| matches!(item.disposition, Disposition::Blocked(_)));
    !blocked && plan.failed().is_empty()
}

/// A planned site's JS form.
///
/// # Arguments
///
/// * `site` - The site's plan
/// * `wp_user` - The WordPress user it acts as
fn site_plan(site: &SitePlan, wp_user: Option<JsWpUser>) -> JsSitePlan {
    JsSitePlan {
        site: site.site.clone(),
        wp_user,
        items: site
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| planned_item(site, index, item))
            .collect(),
        warnings: plan_warnings(&site.warnings).collect(),
    }
}

/// A planned item's JS form.
///
/// # Arguments
///
/// * `site` - Its site's plan
/// * `index` - Its index
/// * `item` - The item
fn planned_item(site: &SitePlan, index: usize, item: &PlanItem) -> JsPlannedItem {
    let block = match &item.disposition {
        Disposition::Blocked(reason) => Some(reason),
        _ => None,
    };
    JsPlannedItem {
        plugin: item.slug.as_str().to_string(),
        now: JsNow::from(&item.now),
        disposition: words::disposition_kind(&item.disposition).to_string(),
        code: block.map(|reason| reason.code().as_str().to_string()),
        message: match &item.disposition {
            Disposition::Skipped(reason) => Some(words::skip_text(*reason).to_string()),
            _ => block.map(ToString::to_string),
        },
        steps: site
            .steps_of(index)
            .map(|step| planned_step(&step.action, item))
            .collect(),
        notes: item
            .notes
            .iter()
            .map(|note| JsNote::of(words::note(note, &item.slug)))
            .collect(),
    }
}

/// A planned step's JS form.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `item` - Its item
fn planned_step(action: &Action, item: &PlanItem) -> JsPlannedStep {
    let network = match action {
        Action::Deactivate { scope, .. } | Action::Activate { scope, .. } => {
            *scope == ActivationScope::Network
        }
        _ => false,
    };
    let subsite = match action {
        Action::DeactivateSubsite { subsite, .. } => Some(JsSubsite {
            // Blog IDs are far below 2^53: exact as a JS number.
            id: subsite.id.get() as f64,
            url: subsite.url.clone(),
        }),
        _ => None,
    };
    JsPlannedStep {
        action: words::action_kind(action).to_string(),
        plugin: action.slug().as_str().to_string(),
        network,
        subsite,
        text: words::step_text(action, &item.slug),
    }
}

// =============================================================================
// Result (applied)
// =============================================================================

/// A verified step.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsStepDone {
    /// Its index in the site's plan.
    pub step: u32,
    /// Its action (as [`JsPlannedStep::action`]); `null` when the plan
    /// does not describe it.
    pub action: Option<String>,
    /// The plugin it acted on; `null` as `action`.
    pub plugin: Option<String>,
    /// What ran.
    pub command: String,
}

/// Where an item stopped.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsStepFailure {
    /// The step's index in the site's plan.
    pub step: u32,
    /// Its action; `null` when the plan does not describe it.
    pub action: Option<String>,
    /// The plugin it acted on; `null` as `action`.
    pub plugin: Option<String>,
    /// What ran.
    pub command: String,
    /// Its exit status, when it ran to its end.
    pub exit_code: Option<i32>,
    /// The best explaining stderr line.
    pub stderr: Option<String>,
    /// What re-reading the site showed, in words.
    pub observed: Option<String>,
}

/// One listing of an ownership check.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsOwnershipListing {
    /// How many entries were found.
    pub count: f64,
    /// The first ones (at most 20), escaped.
    pub entries: Vec<String>,
    /// Why it cannot be trusted (`find` failed), if so.
    pub error: Option<String>,
    /// The server's `find` cannot run it (busybox).
    pub unsupported: bool,
}

impl From<&Listing> for JsOwnershipListing {
    /// The JS form of a listing.
    fn from(listing: &Listing) -> Self {
        Self {
            // At most the files of one plugin: far below 2^53.
            count: listing.count as f64,
            entries: listing.entries.clone(),
            error: listing.error.clone(),
            unsupported: listing.unsupported,
        }
    }
}

/// The ownership a plugin's files must have.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsExpectedOwnership {
    /// The owner's uid.
    pub uid: u32,
    /// The group's gid.
    pub gid: u32,
    /// The group bits (and setgid) every directory needs, four octal
    /// digits (`2070`).
    pub dir_bits: String,
    /// The group bits every file needs, four octal digits (`0060`).
    pub file_bits: String,
}

/// What an ownership check's listings found.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsOwnershipFindings {
    /// Entries of another owner.
    pub owner: JsOwnershipListing,
    /// The owner's entries in another group.
    pub group: JsOwnershipListing,
    /// Directories missing bits (`null`: not checked, an owner/group-only
    /// check).
    pub dirs: Option<JsOwnershipListing>,
    /// Files missing bits (`null`: not checked).
    pub files: Option<JsOwnershipListing>,
    /// Entries others may write (`null`: not checked; reported, never a
    /// mismatch).
    pub open: Option<JsOwnershipListing>,
}

/// A repair that was sent.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsOwnershipRepair {
    /// The ladder's rung.
    #[napi(ts_type = "'chgrp' | 'chmod'")]
    pub rung: String,
    /// What ran.
    pub command: String,
    /// Its exit status (`null`: none).
    pub exit_code: Option<i32>,
    /// Why it failed, if it did.
    pub error: Option<String>,
}

/// A plugin's ownership check (plan §6.8): findings, repairs and what an
/// administrator can run (as the CLI's `--json` `ownership`).
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsOwnership {
    /// The plugin's folder or file.
    pub entry: String,
    /// What it must have.
    pub expected: JsExpectedOwnership,
    /// The last check's listings.
    pub findings: JsOwnershipFindings,
    /// The repairs sent, in order.
    pub repairs: Vec<JsOwnershipRepair>,
    /// What an administrator can review and run as root to fix what is
    /// left (apvm never runs them): safe only while no process of another
    /// account can write the plugins directory, its parents or the plugin.
    pub commands: Vec<String>,
    /// Whether the site's policy and the request allowed repairs (`false`:
    /// check only, no `fix` or the policy is `check`).
    pub repair_allowed: bool,
    /// The site asked for the deprecated `mirror-root` policy, which acts
    /// as `mirror`.
    pub mirror_root: bool,
    /// The precaution `commands` need (`apvm never runs this as root; …`);
    /// `null` without commands.
    pub precaution: Option<String>,
}

impl From<&OwnershipReport> for JsOwnership {
    /// The JS form of an ownership report.
    fn from(report: &OwnershipReport) -> Self {
        let findings = &report.findings;
        let expected = report.expected;
        Self {
            entry: report.entry.clone(),
            expected: JsExpectedOwnership {
                uid: expected.owner.uid,
                gid: expected.owner.gid,
                dir_bits: format!("{:04o}", expected.dir_bits),
                file_bits: format!("{:04o}", expected.file_bits),
            },
            findings: JsOwnershipFindings {
                owner: JsOwnershipListing::from(&findings.owner),
                group: JsOwnershipListing::from(&findings.group),
                dirs: findings.dirs.as_ref().map(JsOwnershipListing::from),
                files: findings.files.as_ref().map(JsOwnershipListing::from),
                open: findings.open.as_ref().map(JsOwnershipListing::from),
            },
            repairs: report
                .repairs
                .iter()
                .map(|repair| JsOwnershipRepair {
                    rung: repair.rung.as_str().to_string(),
                    command: repair.command.clone(),
                    exit_code: repair.exit_code,
                    error: repair.error.clone(),
                })
                .collect(),
            commands: report.commands.clone(),
            repair_allowed: report.repair_allowed,
            mirror_root: report.mirror_root,
            precaution: (!report.commands.is_empty())
                .then(|| words::ownership_precaution(report.commands.len())),
        }
    }
}

/// An item's result.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsItemResult {
    /// The slug.
    pub plugin: String,
    /// What happened (`done`, `no-op` and `skipped` are successes).
    #[napi(ts_type = "'done' | 'no-op' | 'skipped' | 'blocked' | 'failed' | 'unknown'")]
    pub outcome: String,
    /// Why it is not a success (`health_check_failed`, `site_locked`,
    /// `outcome_unknown`, …).
    pub code: Option<String>,
    /// What to know about its outcome.
    pub message: Option<String>,
    /// Its verified command steps, also when it stopped later.
    pub steps_done: Vec<JsStepDone>,
    /// Where it stopped.
    pub failure: Option<JsStepFailure>,
    /// Siblings switched off and not turned back on.
    pub switched_off: Vec<String>,
    /// Its plan notes (plan §6.9).
    pub notes: Vec<JsNote>,
    /// What else to know about how it went.
    pub warnings: Vec<JsNote>,
    /// Its last ownership check; `null` when none ran.
    pub ownership: Option<JsOwnership>,
}

/// A site's result.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsSiteResult {
    /// The site id.
    pub site: String,
    /// The site and every item succeeded.
    pub ok: bool,
    /// A file-changing step was sent to it: reload PHP-FPM if its OPcache
    /// does not check timestamps (`opcache.validate_timestamps=0`).
    pub files_changed: bool,
    /// The WordPress user its changes acted as, from the apply-time probe
    /// (plan §6.16); `null` when it was not probed at apply or acts
    /// without one.
    pub wp_user: Option<JsWpUser>,
    /// Why the site as a whole could not be worked on.
    pub error: Option<JsSiteError>,
    /// Its items, in plan order.
    pub items: Vec<JsItemResult>,
    /// The site's plan warnings, then its run's (the site lock).
    pub warnings: Vec<JsNote>,
}

/// An applied run's result.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsReport {
    /// The operation.
    #[napi(
        ts_type = "'install' | 'activate' | 'deactivate' | 'uninstall' | 'reset' | 'delete' | 'ownership'"
    )]
    pub operation: String,
    /// Always `false`: the plan was applied.
    #[napi(ts_type = "false")]
    pub dry_run: bool,
    /// Every item succeeded and no site failed (the CLI's exit 0).
    pub ok: bool,
    /// A file-changing step was sent to some site.
    pub files_changed: bool,
    /// Each site: planned ones in plan order, then those that failed their
    /// preflight.
    pub sites: Vec<JsSiteResult>,
    /// About the selection of sites, the whole batch (as planned), the
    /// packages and the run log.
    pub warnings: Vec<JsNote>,
    /// The packages an install inspected, in the order given (empty for
    /// the other operations).
    pub packages: Vec<JsPackage>,
    /// The run log, when one was written.
    pub log: Option<String>,
}

impl JsReport {
    /// The JS form of an applied run.
    ///
    /// # Arguments
    ///
    /// * `report` - What happened
    /// * `plan` - The applied plan (steps, warnings and notes)
    /// * `targets` - The selection's warnings
    /// * `inputs` - The call's packages and their warnings
    /// * `log` - The run log's outcome
    pub(crate) fn new(
        report: &Report,
        plan: &PlanRecord,
        targets: &[TargetWarning],
        inputs: &RunInputs,
        log: LogOutcome,
    ) -> Self {
        Self {
            operation: report.kind.as_str().to_string(),
            dry_run: false,
            ok: report.ok(),
            files_changed: report.files_changed(),
            sites: report
                .sites
                .iter()
                .map(|site| site_result(site, plan))
                .collect(),
            warnings: batch_warnings(targets, plan.warnings(), &inputs.warnings, log.notes),
            packages: inputs.packages.clone(),
            log: log.path,
        }
    }
}

/// A site's result.
///
/// # Arguments
///
/// * `site` - The site's report
/// * `plan` - The applied plan
fn site_result(site: &SiteReport, plan: &PlanRecord) -> JsSiteResult {
    JsSiteResult {
        site: site.site.clone(),
        ok: site.ok(),
        files_changed: site.files_changed,
        wp_user: site.wp_user.as_ref().map(JsWpUser::from),
        error: site.error.as_ref().map(|error| JsSiteError {
            code: error.code.as_str().to_string(),
            message: error.message.clone(),
        }),
        items: site
            .items
            .iter()
            .map(|item| item_result(&site.site, item, plan))
            .collect(),
        warnings: plan_warnings(plan.site_warnings(&site.site))
            .chain(
                site.warnings
                    .iter()
                    .map(|w| JsNote::of(words::site_warning(w))),
            )
            .collect(),
    }
}

/// An item's result.
///
/// # Arguments
///
/// * `site` - Its site's id
/// * `item` - The item's report
/// * `plan` - The applied plan
fn item_result(site: &str, item: &ItemReport, plan: &PlanRecord) -> JsItemResult {
    let step = |index| step_ref(plan.action(site, index));
    JsItemResult {
        plugin: item.slug.as_str().to_string(),
        outcome: item.outcome.as_str().to_string(),
        code: item.code.map(|code| code.as_str().to_string()),
        message: item.message.clone(),
        steps_done: item
            .steps_done
            .iter()
            .map(|done| {
                let (action, plugin) = step(done.step);
                JsStepDone {
                    step: count(done.step),
                    action,
                    plugin,
                    command: done.command.clone(),
                }
            })
            .collect(),
        failure: item
            .failure
            .as_ref()
            .map(|failure| step_failure(failure, step(failure.step))),
        switched_off: item
            .switched_off
            .iter()
            .map(|slug| slug.as_str().to_string())
            .collect(),
        notes: plan
            .notes(site, &item.slug)
            .iter()
            .map(|note| JsNote::of(words::note(note, &item.slug)))
            .collect(),
        warnings: item
            .warnings
            .iter()
            .map(|w| JsNote::of(words::item_warning(w)))
            .collect(),
        ownership: item.ownership.as_ref().map(JsOwnership::from),
    }
}

/// A planned step's action kind and plugin, or `(None, None)` without it.
///
/// # Arguments
///
/// * `action` - The step's action, if the plan describes it
fn step_ref(action: Option<&Action>) -> (Option<String>, Option<String>) {
    match action {
        Some(action) => (
            Some(words::action_kind(action).to_string()),
            Some(action.slug().as_str().to_string()),
        ),
        None => (None, None),
    }
}

/// Where an item stopped, in its JS form.
///
/// # Arguments
///
/// * `failure` - The step failure
/// * `step` - Its step's action kind and plugin ([`step_ref`])
fn step_failure(failure: &StepFailure, step: (Option<String>, Option<String>)) -> JsStepFailure {
    let (action, plugin) = step;
    JsStepFailure {
        step: count(failure.step),
        action,
        plugin,
        command: failure.command.clone(),
        exit_code: failure.exit_code,
        stderr: failure.stderr.clone(),
        observed: failure.observed.as_ref().map(ToString::to_string),
    }
}

#[cfg(test)]
mod tests;

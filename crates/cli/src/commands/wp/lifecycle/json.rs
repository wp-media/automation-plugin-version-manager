//! The `--json` documents of a lifecycle run (`"schema": 1`, plan §5.1):
//! the plan of a dry run, and the result of an applied run. Text from the
//! sites is kept raw (JSON escapes it); stable names come from
//! [`words`].
//!
//! ```text
//! plan:   {schema, operation, dry_run: true, ok, confirmation: [reason]|null,
//!          sites: [{site, wp_user, items: [{plugin, now, disposition, code, message,
//!          steps: [{action, plugin, network, text}], notes: [{kind, message}]}],
//!          warnings: [{kind, message}]}], failed: [{site, code, message}],
//!          warnings: [{kind, message}], log}
//! result: {schema, operation, dry_run: false, ok, files_changed,
//!          sites: [{site, ok, files_changed, error, items: [{plugin, outcome, code,
//!          message, steps_done: [{step, command}], failure, switched_off, warnings}]}],
//!          warnings, log}
//! ```

use std::path::Path;

use apvm_sites::TargetWarning;
use apvm_sites::ops::model::{
    Action, Disposition, Now, OperationKind, PlanItem, SitePlan, SiteVariant,
};
use apvm_sites::ops::report::{ItemReport, Report, SiteError, SiteReport, StepFailure};
use apvm_sites::wp::ActivationScope;
use serde::Serialize;

use super::confirm::Confirmation;
use super::text::{PlanParts, Users, not_plannable};
use super::words;
use crate::commands::inventory::{Failure, json_document};
use crate::commands::remote::check::WpUserSummary;

/// A dry run's plan.
///
/// # Arguments
///
/// * `kind` - The operation
/// * `plan` - The plan
/// * `users` - Each planned site's WordPress user
/// * `confirmation` - Why applying it would ask first, if it would
/// * `warnings` - What to know about the selection of sites
/// * `log` - The run log, if one was written
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn plan_json(
    kind: OperationKind,
    plan: PlanParts<'_>,
    users: &Users,
    confirmation: Option<&Confirmation>,
    warnings: &[TargetWarning],
    log: Option<&Path>,
) -> Result<String, Failure> {
    let mut all_warnings: Vec<NoteJson> = warnings.iter().map(target_warning).collect();
    all_warnings.extend(plan.warnings.iter().map(|w| note_json(words::warning(w))));
    json_document(&PlanJson {
        operation: kind.as_str(),
        dry_run: true,
        ok: not_plannable(plan).is_none(),
        confirmation: confirmation
            .map(|confirmation| confirmation.reasons.iter().map(|r| r.kind()).collect()),
        sites: plan
            .sites
            .iter()
            .map(|site| site_plan_json(site, users))
            .collect(),
        failed: plan
            .failed
            .iter()
            .map(|failure| FailedJson {
                site: &failure.site,
                code: failure.error.code.as_str(),
                message: &failure.error.message,
            })
            .collect(),
        warnings: all_warnings,
        log: log.map(|path| path.display().to_string()),
    })
}

/// An applied run's result.
///
/// # Arguments
///
/// * `report` - What happened
/// * `warnings` - What to know about the selection of sites
/// * `log` - The run log, if one was written
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn result_json(
    report: &Report,
    warnings: &[TargetWarning],
    log: Option<&Path>,
) -> Result<String, Failure> {
    json_document(&ResultJson {
        operation: report.kind.as_str(),
        dry_run: false,
        ok: report.ok(),
        files_changed: report.files_changed(),
        sites: report.sites.iter().map(site_result_json).collect(),
        warnings: warnings.iter().map(target_warning).collect(),
        log: log.map(|path| path.display().to_string()),
    })
}

/// A dry run's document.
#[derive(Serialize)]
struct PlanJson<'a> {
    /// `activate`, `uninstall`, …
    operation: &'static str,
    /// Always `true`.
    dry_run: bool,
    /// No item is blocked and no site failed its preflight (exit 0).
    ok: bool,
    /// Why applying it would ask first; `null` when it would not.
    confirmation: Option<Vec<&'static str>>,
    /// Each planned site.
    sites: Vec<SitePlanJson<'a>>,
    /// Each site that failed its preflight.
    failed: Vec<FailedJson<'a>>,
    /// About the selection of sites and the whole batch.
    warnings: Vec<NoteJson>,
    /// The run log, if one was written.
    log: Option<String>,
}

/// A planned site.
#[derive(Serialize)]
struct SitePlanJson<'a> {
    /// The site id.
    site: &'a str,
    /// The WordPress user its changes act as (plan §6.16); `null` without
    /// one.
    wp_user: Option<&'a WpUserSummary>,
    /// Its items, in plan order.
    items: Vec<ItemPlanJson<'a>>,
    /// The site's plan warnings.
    warnings: Vec<NoteJson>,
}

/// A planned item.
#[derive(Serialize)]
struct ItemPlanJson<'a> {
    /// The slug.
    plugin: &'a str,
    /// What it is now.
    now: NowJson<'a>,
    /// `act`, `no-op`, `skipped`, `blocked`.
    disposition: &'static str,
    /// A block's code.
    code: Option<&'static str>,
    /// A skip's or block's reason.
    message: Option<String>,
    /// Its steps, in order.
    steps: Vec<StepJson<'a>>,
    /// What its family's guards will do (plan §6.9).
    notes: Vec<NoteJson>,
}

/// What a plugin is before the plan.
#[derive(Serialize)]
struct NowJson<'a> {
    /// `absent`, WP-CLI's status, or `null` when it cannot be told.
    status: Option<&'a str>,
    /// The `Version` header, if any.
    version: Option<&'a str>,
    /// The variant's name, for a plugin with variants (`null` when unknown
    /// or without variants).
    variant: Option<&'a str>,
    /// Whether the variant is known; `null` without variants.
    variant_known: Option<bool>,
}

/// A planned step.
#[derive(Serialize)]
struct StepJson<'a> {
    /// `deactivate`, `switch_off`, `activate`, … ([`words::action_kind`]).
    action: &'static str,
    /// The plugin it acts on.
    plugin: &'a str,
    /// Network-wide (multisite).
    network: bool,
    /// The step in words, as the text plan shows it.
    text: String,
}

/// A note or warning.
#[derive(Serialize)]
struct NoteJson {
    /// Its stable kind (`switch`, `missing_dependency`, …; `targets` for
    /// the selection's warnings).
    kind: &'static str,
    /// In words.
    message: String,
}

/// A site that failed its preflight.
#[derive(Serialize)]
struct FailedJson<'a> {
    /// The site id.
    site: &'a str,
    /// The stable code.
    code: &'static str,
    /// The message.
    message: &'a str,
}

/// An applied run's document.
#[derive(Serialize)]
struct ResultJson<'a> {
    /// `activate`, `uninstall`, …
    operation: &'static str,
    /// Always `false`.
    dry_run: bool,
    /// Every item succeeded and no site failed (exit 0).
    ok: bool,
    /// A file-changing step was sent to some site (the OPcache note's
    /// condition, plan §6.4).
    files_changed: bool,
    /// Each site: planned ones in plan order, then those that failed their
    /// preflight.
    sites: Vec<SiteResultJson<'a>>,
    /// About the selection of sites.
    warnings: Vec<NoteJson>,
    /// The run log, if one was written.
    log: Option<String>,
}

/// A site's result.
#[derive(Serialize)]
struct SiteResultJson<'a> {
    /// The site id.
    site: &'a str,
    /// The site and every item succeeded.
    ok: bool,
    /// A file-changing step was sent to it.
    files_changed: bool,
    /// Why the site as a whole could not be worked on.
    error: Option<ErrorJson<'a>>,
    /// Its items, in plan order.
    items: Vec<ItemResultJson<'a>>,
}

/// An error's code and message.
#[derive(Serialize)]
struct ErrorJson<'a> {
    /// The stable code.
    code: &'static str,
    /// The message.
    message: &'a str,
}

/// An item's result.
#[derive(Serialize)]
struct ItemResultJson<'a> {
    /// The slug.
    plugin: &'a str,
    /// `done`, `no-op`, `skipped`, `blocked`, `failed`, `unknown`.
    outcome: &'static str,
    /// Why it is not a success.
    code: Option<&'static str>,
    /// What to know about its outcome.
    message: Option<&'a str>,
    /// Its verified command steps, also when it stopped later.
    steps_done: Vec<StepDoneJson<'a>>,
    /// Where it stopped.
    failure: Option<FailureJson<'a>>,
    /// Siblings switched off and not turned back on.
    switched_off: Vec<&'a str>,
    /// What else to know.
    warnings: Vec<String>,
}

/// A verified step.
#[derive(Serialize)]
struct StepDoneJson<'a> {
    /// Its index in the site's plan.
    step: usize,
    /// What ran.
    command: &'a str,
}

/// Where an item stopped.
#[derive(Serialize)]
struct FailureJson<'a> {
    /// The step's index in the site's plan.
    step: usize,
    /// What ran.
    command: &'a str,
    /// Its exit status, when it ran to its end.
    exit_code: Option<i32>,
    /// The best explaining stderr line.
    stderr: Option<&'a str>,
    /// What re-reading the site showed, in words.
    observed: Option<String>,
}

/// A selection warning as a note of kind `targets`.
///
/// # Arguments
///
/// * `warning` - The warning
fn target_warning(warning: &TargetWarning) -> NoteJson {
    NoteJson {
        kind: "targets",
        message: warning.to_string(),
    }
}

/// A `(kind, message)` pair as a note.
///
/// # Arguments
///
/// * `pair` - From [`words::note`] or [`words::warning`]
fn note_json((kind, message): (&'static str, String)) -> NoteJson {
    NoteJson { kind, message }
}

/// A planned site's object.
///
/// # Arguments
///
/// * `site` - The site's plan
/// * `users` - Each site's WordPress user
fn site_plan_json<'a>(site: &'a SitePlan, users: &'a Users) -> SitePlanJson<'a> {
    SitePlanJson {
        site: &site.site,
        wp_user: users.get(&site.site).and_then(|user| user.summary()),
        items: site
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| item_plan_json(site, index, item))
            .collect(),
        warnings: site
            .warnings
            .iter()
            .map(|w| note_json(words::warning(w)))
            .collect(),
    }
}

/// A planned item's object.
///
/// # Arguments
///
/// * `site` - Its site's plan
/// * `index` - Its index
/// * `item` - The item
fn item_plan_json<'a>(site: &'a SitePlan, index: usize, item: &'a PlanItem) -> ItemPlanJson<'a> {
    let block = match &item.disposition {
        Disposition::Blocked(reason) => Some(reason),
        _ => None,
    };
    ItemPlanJson {
        plugin: item.slug.as_str(),
        now: now_json(&item.now),
        disposition: words::disposition_kind(&item.disposition),
        code: block.map(|reason| reason.code().as_str()),
        message: match &item.disposition {
            Disposition::Skipped(reason) => Some(words::skip_text(*reason).to_string()),
            _ => block.map(ToString::to_string),
        },
        steps: site
            .steps_of(index)
            .map(|step| step_json(&step.action, item))
            .collect(),
        notes: item
            .notes
            .iter()
            .map(|n| note_json(words::note(n)))
            .collect(),
    }
}

/// A step's object.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `item` - Its item
fn step_json<'a>(action: &'a Action, item: &PlanItem) -> StepJson<'a> {
    let network = match action {
        Action::Deactivate { scope, .. } | Action::Activate { scope, .. } => {
            *scope == ActivationScope::Network
        }
        _ => false,
    };
    StepJson {
        action: words::action_kind(action),
        plugin: action.slug().as_str(),
        network,
        text: words::step_text(action, &item.slug),
    }
}

/// What a plugin is now, as an object.
///
/// # Arguments
///
/// * `now` - Its state before the plan
fn now_json(now: &Now) -> NowJson<'_> {
    let mut json = NowJson {
        status: None,
        version: None,
        variant: None,
        variant_known: None,
    };
    match now {
        Now::Absent => json.status = Some("absent"),
        Now::Installed(installed) => {
            json.status = Some(installed.status.as_str());
            json.version = installed.version.as_deref();
            json.variant = match &installed.variant {
                Some(SiteVariant::Known(name)) => Some(name),
                _ => None,
            };
            json.variant_known = installed
                .variant
                .as_ref()
                .map(|variant| matches!(variant, SiteVariant::Known(_)));
        }
        _ => {}
    }
    json
}

/// A site's result object.
///
/// # Arguments
///
/// * `site` - The site's result
fn site_result_json(site: &SiteReport) -> SiteResultJson<'_> {
    SiteResultJson {
        site: &site.site,
        ok: site.ok(),
        files_changed: site.files_changed,
        error: site.error.as_ref().map(error_json),
        items: site.items.iter().map(item_result_json).collect(),
    }
}

/// An error's object.
///
/// # Arguments
///
/// * `error` - The error
fn error_json(error: &SiteError) -> ErrorJson<'_> {
    ErrorJson {
        code: error.code.as_str(),
        message: &error.message,
    }
}

/// An item's result object.
///
/// # Arguments
///
/// * `item` - The item's result
fn item_result_json(item: &ItemReport) -> ItemResultJson<'_> {
    ItemResultJson {
        plugin: item.slug.as_str(),
        outcome: item.outcome.as_str(),
        code: item.code.map(|code| code.as_str()),
        message: item.message.as_deref(),
        steps_done: item
            .steps_done
            .iter()
            .map(|done| StepDoneJson {
                step: done.step,
                command: &done.command,
            })
            .collect(),
        failure: item.failure.as_ref().map(failure_json),
        switched_off: item.switched_off.iter().map(|slug| slug.as_str()).collect(),
        warnings: item.warnings.iter().map(ToString::to_string).collect(),
    }
}

/// Where an item stopped, as an object.
///
/// # Arguments
///
/// * `failure` - The step failure
fn failure_json(failure: &StepFailure) -> FailureJson<'_> {
    FailureJson {
        step: failure.step,
        command: &failure.command,
        exit_code: failure.exit_code,
        stderr: failure.stderr.as_deref(),
        observed: failure.observed.as_ref().map(ToString::to_string),
    }
}

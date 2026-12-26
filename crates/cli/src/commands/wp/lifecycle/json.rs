//! The `--json` documents of a lifecycle run (`"schema": 1`, plan §5.1):
//! the plan of a dry run, and the result of an applied run. Text from the
//! sites is kept raw (JSON escapes it); stable names come from
//! [`words`].
//!
//! ```text
//! plan:   {schema, operation, dry_run: true, ok, confirmation: [reason]|null,
//!          sites: [{site, wp_user, items: [{plugin, now, disposition, code, message,
//!          steps: [{action, plugin, network, subsite: {id, url}|null, text}],
//!          notes: [{kind, message}]}],
//!          warnings: [{kind, message}]}], failed: [{site, code, message}],
//!          warnings: [{kind, message}], log}
//! result: {schema, operation, dry_run: false, ok, files_changed,
//!          sites: [{site, ok, files_changed, wp_user, error: {code, message}|null,
//!          items: [{plugin, outcome, code, message,
//!          steps_done: [{step, action, plugin, command}],
//!          failure: {step, action, plugin, command, exit_code, stderr, observed}|null,
//!          switched_off, notes: [{kind, message}], warnings: [{kind, message}],
//!          ownership?: {…}}],
//!          warnings: [{kind, message}]}], warnings: [{kind, message}], log}
//! aborted: {schema, operation, dry_run: false, aborted: true, ok: true}
//! ```
//!
//! An install's plan and result end with its own fields, and its aborted
//! document with the `build` that finished
//! ([`install::json`](crate::commands::wp::install::json)).
//!
//! `step` indexes the site's plan; `action`/`plugin` say what it is
//! (`null` when the plan does not describe it).

use std::path::Path;

use apvm_sites::TargetWarning;
use apvm_sites::ops::model::{
    Action, Disposition, Now, OperationKind, PlanItem, PlanWarning, SitePlan, SiteVariant,
};
use apvm_sites::ops::report::{ItemReport, Report, SiteError, SiteReport, StepFailure};
use apvm_sites::wp::ActivationScope;
use serde::Serialize;

use super::RunWarning;
use super::confirm::Confirmation;
use super::record::PlanRecord;
use super::text::{PlanParts, Users, not_plannable};
use super::words;
use crate::commands::build::json::Built;
use crate::commands::inventory::{Failure, json_document};
use crate::commands::remote::check::WpUserSummary;
use crate::commands::wp::install::json::InstallFields;
use crate::commands::wp::ownership::{self, render::OwnershipJson};

/// A dry run's plan.
///
/// # Arguments
///
/// * `kind` - The operation
/// * `plan` - The plan
/// * `users` - Each planned site's WordPress user
/// * `confirmation` - Why applying it would ask first, if it would
/// * `warnings` - What to know about the selection of sites, then the
///   run's own (`install --zip`'s packages)
/// * `log` - The run log, if one was written
/// * `install` - An install's own fields
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn plan_document(
    kind: OperationKind,
    plan: PlanParts<'_>,
    users: &Users,
    confirmation: Option<&Confirmation>,
    warnings: (&[TargetWarning], &[RunWarning]),
    log: Option<&Path>,
    install: Option<InstallFields<'_>>,
) -> Result<String, Failure> {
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
        warnings: batch_warnings(warnings, plan.warnings),
        log: log.map(|path| path.display().to_string()),
        install,
    })
}

/// [`plan_document`] without an install's fields.
#[cfg(test)]
pub fn plan_json(
    kind: OperationKind,
    plan: PlanParts<'_>,
    users: &Users,
    confirmation: Option<&Confirmation>,
    warnings: (&[TargetWarning], &[RunWarning]),
    log: Option<&Path>,
) -> Result<String, Failure> {
    plan_document(kind, plan, users, confirmation, warnings, log, None)
}

/// An applied run's result.
///
/// # Arguments
///
/// * `report` - What happened
/// * `plan` - The applied plan (steps, warnings and notes)
/// * `warnings` - What to know about the selection of sites, then the
///   run's own (`install --zip`'s packages)
/// * `log` - The run log, if one was written
/// * `install` - An install's own fields
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn result_document(
    report: &Report,
    plan: &PlanRecord,
    warnings: (&[TargetWarning], &[RunWarning]),
    log: Option<&Path>,
    install: Option<InstallFields<'_>>,
) -> Result<String, Failure> {
    json_document(&ResultJson {
        operation: report.kind.as_str(),
        dry_run: false,
        ok: report.ok(),
        files_changed: report.files_changed(),
        sites: report
            .sites
            .iter()
            .map(|site| site_result_json(site, plan))
            .collect(),
        warnings: batch_warnings(warnings, plan.warnings()),
        log: log.map(|path| path.display().to_string()),
        install,
    })
}

/// [`result_document`] without an install's fields.
#[cfg(test)]
pub fn result_json(
    report: &Report,
    plan: &PlanRecord,
    warnings: (&[TargetWarning], &[RunWarning]),
    log: Option<&Path>,
) -> Result<String, Failure> {
    result_document(report, plan, warnings, log, None)
}

/// A declined confirmation's document: nothing changed (exit 0).
///
/// # Arguments
///
/// * `kind` - The operation
/// * `build` - The build that had finished, if any
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn aborted_json(kind: OperationKind, build: Option<&Built>) -> Result<String, Failure> {
    json_document(&AbortedJson {
        operation: kind.as_str(),
        dry_run: false,
        aborted: true,
        ok: true,
        build,
    })
}

/// A declined run's document.
#[derive(Serialize)]
struct AbortedJson<'a> {
    /// `activate`, `uninstall`, …
    operation: &'static str,
    /// Always `false`: it was not a dry run.
    dry_run: bool,
    /// Always `true`.
    aborted: bool,
    /// Always `true` (exit 0).
    ok: bool,
    /// The build that had finished; left out without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<&'a Built>,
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
    /// An install's own fields; none for any other operation.
    #[serde(flatten)]
    install: Option<InstallFields<'a>>,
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
    /// The other site of the network it acts on (`deactivate_subsite`).
    subsite: Option<SubsiteJson<'a>>,
    /// The step in words, as the text plan shows it.
    text: String,
}

/// Another site of a multisite network.
#[derive(Serialize)]
struct SubsiteJson<'a> {
    /// Its blog ID.
    id: u64,
    /// Its URL (`--url`), raw.
    url: &'a str,
}

/// A note or warning.
#[derive(Serialize)]
struct NoteJson {
    /// Its stable kind (`switch`, `missing_dependency`, …; `targets` for
    /// the selection's warnings).
    kind: &'static str,
    /// The local file it is about (a run warning's), when it is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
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
    /// About the selection of sites and the whole batch, as planned.
    warnings: Vec<NoteJson>,
    /// The run log, if one was written.
    log: Option<String>,
    /// An install's own fields; none for any other operation.
    #[serde(flatten)]
    install: Option<InstallFields<'a>>,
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
    /// The WordPress user its changes acted as, from the apply-time probe
    /// (plan §6.16); `null` when it was not probed at apply or acts
    /// without one.
    wp_user: Option<WpUserSummary>,
    /// Why the site as a whole could not be worked on.
    error: Option<ErrorJson<'a>>,
    /// Its items, in plan order.
    items: Vec<ItemResultJson<'a>>,
    /// The site's plan warnings, then its run's (the site lock).
    warnings: Vec<NoteJson>,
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
    /// What it was before the run, as the plan's `now`; `null` for an item
    /// not planned.
    before: Option<NowJson<'a>>,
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
    /// Its plan notes (plan §6.9).
    notes: Vec<NoteJson>,
    /// What else to know about how it went.
    warnings: Vec<NoteJson>,
    /// Its last ownership check: findings, repairs, an administrator's
    /// commands ([`ownership::render::json`]); left out without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    ownership: Option<OwnershipJson<'a>>,
}

/// A verified step.
#[derive(Serialize)]
struct StepDoneJson<'a> {
    /// Its index in the site's plan.
    step: usize,
    /// Its action ([`words::action_kind`]); `null` when the plan does not
    /// describe it.
    action: Option<&'static str>,
    /// The plugin it acted on; `null` as `action`.
    plugin: Option<&'a str>,
    /// What ran.
    command: &'a str,
}

/// Where an item stopped.
#[derive(Serialize)]
struct FailureJson<'a> {
    /// The step's index in the site's plan.
    step: usize,
    /// Its action ([`words::action_kind`]); `null` when the plan does not
    /// describe it.
    action: Option<&'static str>,
    /// The plugin it acted on; `null` as `action`.
    plugin: Option<&'a str>,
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
        file: None,
        message: warning.to_string(),
    }
}

/// The selection's warnings, then the batch's plan warnings, then the
/// run's own.
///
/// # Arguments
///
/// * `(targets, own)` - What to know about the selection of sites, and
///   the run's own warnings
/// * `plan` - The batch's plan warnings
fn batch_warnings(
    (targets, own): (&[TargetWarning], &[RunWarning]),
    plan: &[PlanWarning],
) -> Vec<NoteJson> {
    let mut all: Vec<NoteJson> = targets.iter().map(target_warning).collect();
    all.extend(plan_warnings(plan));
    all.extend(own.iter().map(|warning| NoteJson {
        kind: warning.kind,
        file: warning.file.clone(),
        message: warning.message.clone(),
    }));
    all
}

/// Plan warnings as notes.
///
/// # Arguments
///
/// * `warnings` - The warnings
fn plan_warnings(warnings: &[PlanWarning]) -> impl Iterator<Item = NoteJson> + '_ {
    warnings.iter().map(|w| note_json(words::warning(w)))
}

/// A `(kind, message)` pair as a note.
///
/// # Arguments
///
/// * `pair` - From [`words::note`] or [`words::warning`]
fn note_json((kind, message): (&'static str, String)) -> NoteJson {
    NoteJson {
        kind,
        file: None,
        message,
    }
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
        warnings: plan_warnings(&site.warnings).collect(),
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
            .map(|n| note_json(words::note(n, &item.slug)))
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
    let subsite = match action {
        Action::DeactivateSubsite { subsite, .. } => Some(SubsiteJson {
            id: subsite.id.get(),
            url: &subsite.url,
        }),
        _ => None,
    };
    StepJson {
        action: words::action_kind(action),
        plugin: action.slug().as_str(),
        network,
        subsite,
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
/// * `plan` - The applied plan
fn site_result_json<'a>(site: &'a SiteReport, plan: &'a PlanRecord) -> SiteResultJson<'a> {
    SiteResultJson {
        site: &site.site,
        ok: site.ok(),
        files_changed: site.files_changed,
        wp_user: site.wp_user.as_ref().map(WpUserSummary::of),
        error: site.error.as_ref().map(error_json),
        items: site
            .items
            .iter()
            .map(|item| item_result_json(&site.site, item, plan))
            .collect(),
        warnings: plan_warnings(plan.site_warnings(&site.site))
            .chain(
                site.warnings
                    .iter()
                    .map(|warning| note_json(words::site_warning(warning))),
            )
            .collect(),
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
/// * `site` - Its site's id
/// * `item` - The item's result
/// * `plan` - The applied plan
fn item_result_json<'a>(
    site: &str,
    item: &'a ItemReport,
    plan: &'a PlanRecord,
) -> ItemResultJson<'a> {
    let step = |index| step_ref(plan.action(site, index));
    ItemResultJson {
        plugin: item.slug.as_str(),
        before: plan
            .item(site, &item.slug)
            .map(|(_, _, planned)| now_json(&planned.now)),
        outcome: item.outcome.as_str(),
        code: item.code.map(|code| code.as_str()),
        message: item.message.as_deref(),
        steps_done: item
            .steps_done
            .iter()
            .map(|done| {
                let (action, plugin) = step(done.step);
                StepDoneJson {
                    step: done.step,
                    action,
                    plugin,
                    command: &done.command,
                }
            })
            .collect(),
        failure: item
            .failure
            .as_ref()
            .map(|failure| failure_json(failure, step(failure.step))),
        switched_off: item.switched_off.iter().map(|slug| slug.as_str()).collect(),
        notes: plan
            .notes(site, &item.slug)
            .iter()
            .map(|n| note_json(words::note(n, &item.slug)))
            .collect(),
        warnings: item
            .warnings
            .iter()
            .map(|w| note_json(words::item_warning(w)))
            .collect(),
        ownership: item.ownership.as_ref().map(ownership::render::json),
    }
}

/// A planned step's action kind and plugin, or `(None, None)` without it.
///
/// # Arguments
///
/// * `action` - The step's action, if the plan describes it
fn step_ref(action: Option<&Action>) -> (Option<&'static str>, Option<&str>) {
    match action {
        Some(action) => (
            Some(words::action_kind(action)),
            Some(action.slug().as_str()),
        ),
        None => (None, None),
    }
}

/// Where an item stopped, as an object.
///
/// # Arguments
///
/// * `failure` - The step failure
/// * `step` - Its step's action kind and plugin ([`step_ref`])
fn failure_json<'a>(
    failure: &'a StepFailure,
    step: (Option<&'static str>, Option<&'a str>),
) -> FailureJson<'a> {
    let (action, plugin) = step;
    FailureJson {
        step: failure.step,
        action,
        plugin,
        command: &failure.command,
        exit_code: failure.exit_code,
        stderr: failure.stderr.as_deref(),
        observed: failure.observed.as_ref().map(ToString::to_string),
    }
}

#[cfg(test)]
mod tests {
    use apvm_sites::EntityKind;

    use super::*;
    use crate::commands::wp::lifecycle::fixtures::slug;

    #[test]
    fn batch_warnings_list_the_selection_then_the_plan() {
        let targets = [TargetWarning::NoSites {
            kind: EntityKind::Group,
            id: "empty".into(),
        }];
        let plan = [PlanWarning::DuplicateSource {
            slug: slug("a"),
            copies: 2,
        }];
        let kinds: Vec<(&str, String)> = batch_warnings((&targets, &[]), &plan)
            .into_iter()
            .map(|note| (note.kind, note.message))
            .collect();
        assert_eq!(
            kinds,
            [
                ("targets", targets[0].to_string()),
                (
                    "duplicate_source",
                    "the same a package was given twice: it is installed once".into()
                ),
            ]
        );
        assert!(batch_warnings((&[], &[]), &[]).is_empty());
    }

    #[test]
    fn a_subsite_step_names_its_site_and_raw_url() {
        let plan = crate::commands::wp::lifecycle::fixtures::plan_of(
            crate::commands::wp::lifecycle::fixtures::uninstall(&["a"]),
            &[crate::commands::wp::lifecycle::fixtures::site(
                "s",
                &[("a/a.php", "inactive", "1")],
            )],
        );
        let item = &plan.sites()[0].items[0];
        let action = Action::DeactivateSubsite {
            slug: slug("a"),
            subsite: apvm_sites::ops::model::SubsiteRef {
                id: std::num::NonZeroU64::new(2).unwrap(),
                url: "http://m.test/sub1/".into(),
            },
            cause: apvm_sites::ops::model::Cause::Requested,
        };
        let json = serde_json::to_value(step_json(&action, item)).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "action": "deactivate_subsite",
                "plugin": "a",
                "network": false,
                "subsite": {"id": 2, "url": "http://m.test/sub1/"},
                "text": "deactivate on site 2 (http://m.test/sub1/)"
            })
        );
        let plain = Action::Uninstall { slug: slug("a") };
        let json = serde_json::to_value(step_json(&plain, item)).unwrap();
        assert_eq!(json["subsite"], serde_json::Value::Null);
    }
}

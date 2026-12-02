//! The lifecycle reports mirror the CLI's `--json` documents: plans with
//! their steps, notes and dispositions; results with their verified steps,
//! failures, warnings and the applied plan's words.

use apvm_sites::ops::lock::LockWarning;
use std::num::NonZeroU64;

use apvm_sites::ops::model::{
    Activation, Cause, Disposition, OperationKind, OperationRequest, PlanFacts, PlanOptions,
    PluginSelection, SiteInput, SiteVariant, SkipReason, SubsiteRef,
};
use apvm_sites::ops::ownership::Expected;
use apvm_sites::ops::plan::{BatchPlan, Unbound, plan};
use apvm_sites::ops::report::{
    ItemWarning, OWNERSHIP_OFF, Outcome, SiteError, SiteWarning, StepDone, StepFailure,
};
use apvm_sites::remote::OwnerIds;
use apvm_sites::wp::{CommandOutput, PluginList, Slug, parse};
use apvm_sites::{Code, EntityKind, PluginHints};

use super::*;

/// A slug.
fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

/// apvm's own plugin knowledge (BackWPup's family and variants).
fn hints() -> PluginHints {
    apvm_core::projects::ProjectRegistry::with_known_projects()
        .plugin_hints()
        .unwrap()
}

/// `plugin list` of `rows` (`(name, status, version)`, folder plugins).
fn list(rows: &[(&str, &str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(name, status, version)| {
            format!(
                r#"{{"name":"{name}","status":"{status}","version":"{version}","file":"{name}/{name}.php","title":"T"}}"#
            )
        })
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::plugin_list(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .unwrap()
        .value
}

/// Site `id` holding `rows` (single site, PHP 8.4.26, WordPress 6.9).
fn site(id: &str, rows: &[(&str, &str, &str)]) -> SiteInput {
    let facts = PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    };
    SiteInput::new(id, facts, list(rows))
}

/// Site `shop`: BackWPup free active, pro (pro-en) inactive, Akismet
/// active.
fn shop() -> SiteInput {
    let mut input = site(
        "shop",
        &[
            ("backwpup", "active", "5.7.6"),
            ("backwpup-pro", "inactive", "5.7.7"),
            ("akismet", "active", "5.3"),
        ],
    );
    input
        .variants
        .insert(slug("backwpup-pro"), SiteVariant::Known("pro-en".into()));
    input
}

/// The pure plan of `request` on `sites`.
fn planned(request: OperationRequest, sites: &[SiteInput]) -> BatchPlan<Unbound> {
    plan(request, PlanOptions::default(), &hints(), sites).unwrap()
}

/// `activate` of `slugs` with a boot check, switching siblings.
fn activate(slugs: &[&str]) -> OperationRequest {
    OperationRequest::Activate {
        plugins: PluginSelection::Slugs(slugs.iter().map(|s| slug(s)).collect()),
        activation: Activation {
            network: false,
            keep_siblings: false,
        },
        health_check: true,
    }
}

#[test]
fn a_plan_shows_each_item_now_its_steps_and_notes() {
    let batch = planned(activate(&["backwpup-pro", "akismet", "ghost"]), &[shop()]);
    let js = JsPlanReport::new(&batch, &[], &RunInputs::default(), LogOutcome::default());
    assert_eq!(js.operation, "activate");
    assert!(js.dry_run);
    assert!(!js.ok, "an item is blocked");
    assert_eq!((js.log.as_ref(), js.failed.len()), (None, 0));
    let site = &js.sites[0];
    assert_eq!(site.site, "shop");
    assert_eq!(site.wp_user, None, "the pure plan probed no user");
    let pro = &site.items[0];
    assert_eq!(pro.plugin, "backwpup-pro");
    assert_eq!(
        pro.now,
        JsNow {
            status: Some("inactive".into()),
            version: Some("5.7.7".into()),
            variant: Some("pro-en".into()),
            variant_known: Some(true),
        }
    );
    assert_eq!(pro.disposition, "act");
    assert_eq!((pro.code.as_ref(), pro.message.as_ref()), (None, None));
    let steps: Vec<(&str, &str, &str)> = pro
        .steps
        .iter()
        .map(|s| (s.action.as_str(), s.plugin.as_str(), s.text.as_str()))
        .collect();
    assert_eq!(
        steps,
        [
            ("switch_off", "backwpup", "switch off backwpup"),
            ("activate", "backwpup-pro", "activate"),
            ("boot_check", "backwpup-pro", "boot check"),
        ]
    );
    assert!(pro.steps.iter().all(|s| !s.network && s.subsite.is_none()));
    assert_eq!(pro.notes.len(), 1);
    assert_eq!(pro.notes[0].kind, "switch");
    assert!(
        pro.notes[0]
            .message
            .starts_with("backwpup is switched off first")
    );
    // Already active: nothing to do; not installed: blocked with its code.
    let akismet = &site.items[1];
    assert_eq!(
        (akismet.disposition.as_str(), akismet.steps.len()),
        ("no-op", 0)
    );
    assert_eq!(akismet.now.variant_known, None, "no variants");
    let ghost = &site.items[2];
    assert_eq!(ghost.now.status.as_deref(), Some("absent"));
    assert_eq!(ghost.disposition, "blocked");
    assert_eq!(ghost.code.as_deref(), Some("not_installed"));
    assert!(ghost.message.is_some());
}

#[test]
fn a_dry_run_is_ok_without_blocked_items_and_skips_say_why() {
    let deactivate = OperationRequest::Deactivate {
        plugins: PluginSelection::Slugs(vec![slug("akismet"), slug("ghost")]),
        no_load: true,
    };
    let batch = planned(deactivate, &[shop()]);
    let js = JsPlanReport::new(&batch, &[], &RunInputs::default(), LogOutcome::default());
    assert!(js.ok);
    assert_eq!(js.operation, "deactivate");
    let ghost = &js.sites[0].items[1];
    assert_eq!(ghost.disposition, "skipped");
    assert_eq!(ghost.message.as_deref(), Some("not installed"));
    assert_eq!(ghost.code, None);
    let step = &js.sites[0].items[0].steps[0];
    assert_eq!(
        (step.action.as_str(), step.text.as_str()),
        ("deactivate", "deactivate (not loaded)")
    );
}

#[test]
fn batch_warnings_list_the_selection_then_the_plan_then_the_log() {
    let targets = [TargetWarning::NoSites {
        kind: EntityKind::Group,
        id: "empty".into(),
    }];
    let plan = [PlanWarning::DuplicateSource {
        slug: slug("a"),
        copies: 2,
    }];
    let notes = batch_warnings(
        &targets,
        &plan,
        &[],
        vec!["cannot start the run log".into()],
    );
    let kinds: Vec<&str> = notes.iter().map(|n| n.kind.as_str()).collect();
    assert_eq!(kinds, ["targets", "duplicate_source", "run_log"]);
    assert_eq!(notes[0].message, targets[0].to_string());
    assert_eq!(notes[2].message, "cannot start the run log");
    assert!(batch_warnings(&[], &[], &[], Vec::new()).is_empty());
}

#[test]
fn a_result_names_each_step_from_the_applied_plan() {
    let batch = planned(activate(&["backwpup-pro"]), &[shop()]);
    let record = PlanRecord::of(&batch);
    // The switch-off was verified, then the activation failed: the sibling
    // stays off.
    let mut item = ItemReport::new(slug("backwpup-pro"), Outcome::Failed);
    item.code = Some(Code::WpCommandFailed);
    item.message = Some("the activation failed".into());
    item.steps_done = vec![StepDone::new(0, "wp plugin deactivate backwpup")];
    let mut failure = StepFailure::new(1, "wp plugin activate backwpup-pro");
    failure.exit_code = Some(1);
    failure.stderr = Some("Error: \u{1b}boom".into());
    item.failure = Some(failure);
    item.switched_off = vec![slug("backwpup")];
    item.warnings = vec![ItemWarning::OwnershipNotChecked];
    let mut site = SiteReport::new("shop");
    site.items = vec![item];
    site.warnings = vec![SiteWarning::Lock(LockWarning::Vanished {
        path: "/tmp/apvm-lock-x".into(),
    })];
    let report = Report::new(OperationKind::Activate, vec![site]);
    let log = LogOutcome {
        path: Some("/logs/x-activate.log".into()),
        notes: Vec::new(),
    };
    let js = JsReport::new(&report, &record, &[], &RunInputs::default(), log);
    assert_eq!(js.operation, "activate");
    assert!(!js.dry_run && !js.ok && !js.files_changed);
    assert_eq!(js.log.as_deref(), Some("/logs/x-activate.log"));
    let site = &js.sites[0];
    assert!(!site.ok);
    assert_eq!((site.error.as_ref(), site.wp_user.as_ref()), (None, None));
    assert_eq!(site.warnings.len(), 1);
    assert_eq!(site.warnings[0].kind, "lock_vanished");
    let item = &site.items[0];
    assert_eq!(item.outcome, "failed");
    assert_eq!(item.code.as_deref(), Some("wp_command_failed"));
    assert_eq!(item.message.as_deref(), Some("the activation failed"));
    assert_eq!(
        item.steps_done,
        [JsStepDone {
            step: 0,
            action: Some("switch_off".into()),
            plugin: Some("backwpup".into()),
            command: "wp plugin deactivate backwpup".into(),
        }]
    );
    let failure = item.failure.as_ref().unwrap();
    assert_eq!(failure.step, 1);
    assert_eq!(failure.action.as_deref(), Some("activate"));
    assert_eq!(failure.plugin.as_deref(), Some("backwpup-pro"));
    assert_eq!(failure.exit_code, Some(1));
    assert_eq!(failure.stderr.as_deref(), Some("Error: \u{1b}boom"), "raw");
    assert_eq!(failure.observed, None);
    assert_eq!(item.switched_off, ["backwpup"]);
    assert_eq!(item.notes.len(), 1, "the plan's note");
    assert_eq!(item.notes[0].kind, "switch");
    assert_eq!(item.warnings[0].kind, "ownership_not_checked");
    assert_eq!(item.ownership, None);
}

#[test]
fn a_step_the_plan_does_not_describe_has_no_action_and_failed_sites_keep_their_error() {
    let batch = planned(activate(&["akismet"]), &[shop()]);
    let record = PlanRecord::of(&batch);
    let mut item = ItemReport::new(slug("akismet"), Outcome::Done);
    item.steps_done = vec![StepDone::new(42, "wp something")];
    let mut site = SiteReport::new("shop");
    site.items = vec![item];
    site.files_changed = true;
    let mut down = SiteReport::new("down");
    down.error = Some(SiteError::new(Code::SshUnreachable, "refused"));
    let report = Report::new(OperationKind::Activate, vec![site, down]);
    let js = JsReport::new(
        &report,
        &record,
        &[],
        &RunInputs::default(),
        LogOutcome::default(),
    );
    assert!(js.files_changed && !js.ok);
    let done = &js.sites[0].items[0].steps_done[0];
    assert_eq!((done.action.as_ref(), done.plugin.as_ref()), (None, None));
    assert!(js.sites[0].ok && js.sites[0].files_changed);
    let down = &js.sites[1];
    assert!(!down.ok && down.items.is_empty());
    assert_eq!(
        down.error,
        Some(JsSiteError {
            code: "ssh_unreachable".into(),
            message: "refused".into(),
        })
    );
}

#[test]
fn network_and_subsite_steps_say_where_they_act() {
    let batch = planned(activate(&["akismet"]), &[shop()]);
    let item = &batch.sites()[0].items[0];
    let network = Action::Activate {
        slug: slug("akismet"),
        scope: ActivationScope::Network,
        cause: Cause::Requested,
    };
    let js = planned_step(&network, item);
    assert!(js.network && js.subsite.is_none());
    assert_eq!(js.text, "activate (network)");
    let subsite = Action::DeactivateSubsite {
        slug: slug("akismet"),
        subsite: SubsiteRef {
            id: NonZeroU64::new(2).unwrap(),
            url: "http://m.test/sub\u{1b}1/".into(),
        },
        cause: Cause::Requested,
    };
    let js = planned_step(&subsite, item);
    assert_eq!(js.action, "deactivate_subsite");
    assert!(!js.network);
    let shown = js.subsite.unwrap();
    assert_eq!(shown.id, 2.0);
    assert_eq!(shown.url, "http://m.test/sub\u{1b}1/", "raw");
}

#[test]
fn an_ownership_check_shows_its_policy_and_the_precaution_its_commands_need() {
    let expected = Expected::new(OwnerIds { uid: 33, gid: 33 }, 0o2775);
    let mut report = OwnershipReport::new("/srv/wp/plugins/akismet", expected);
    let js = JsOwnership::from(&report);
    assert_eq!(
        js.expected,
        JsExpectedOwnership {
            uid: 33,
            gid: 33,
            dir_bits: "2070".into(),
            file_bits: "0060".into(),
        }
    );
    assert_eq!((js.repair_allowed, js.mirror_root), (false, false));
    assert_eq!(js.precaution, None, "no command, no precaution");
    report.findings.owner.count = 1;
    report.findings.owner.entries = vec!["'/srv/wp/plugins/akismet'".into()];
    report.commands = vec!["chown -R -- +33:+33 '/srv/wp/plugins/akismet'".into()];
    report.repair_allowed = true;
    report.mirror_root = true;
    let js = JsOwnership::from(&report);
    assert_eq!(js.findings.owner.count, 1.0);
    assert_eq!(js.commands, report.commands);
    assert_eq!((js.repair_allowed, js.mirror_root), (true, true));
    assert_eq!(
        js.precaution.as_deref(),
        Some(words::ownership_precaution(1).as_str())
    );
    assert!(
        js.precaution
            .unwrap()
            .starts_with("apvm never runs this as root")
    );
}

#[test]
fn an_ownership_check_on_a_site_whose_policy_is_off_is_skipped_in_the_plan_and_the_result() {
    let request = OperationRequest::Ownership {
        plugins: PluginSelection::Slugs(vec![slug("akismet")]),
        fix: false,
    };
    let batch = planned(request, &[shop()]);
    // What the manager makes of a site whose policy is off (plan §6.8):
    // the item skipped, its steps dropped.
    let mut site = batch.sites()[0].clone();
    site.items[0].disposition = Disposition::Skipped(SkipReason::OwnershipOff);
    site.steps.clear();
    let item = planned_item(&site, 0, &site.items[0]);
    assert_eq!(item.disposition, "skipped");
    assert_eq!(item.code, None);
    assert_eq!(item.message.as_deref(), Some(OWNERSHIP_OFF));
    assert!(item.steps.is_empty());
    let mut skipped = ItemReport::new(slug("akismet"), Outcome::Skipped);
    skipped.message = Some(OWNERSHIP_OFF.into());
    let record = PlanRecord::of(&batch);
    let js = item_result("shop", &skipped, &record);
    assert_eq!(js.outcome, "skipped");
    assert_eq!(js.code, None);
    assert_eq!(js.message.as_deref(), Some(OWNERSHIP_OFF));
    assert_eq!(js.ownership, None, "nothing was checked");
}

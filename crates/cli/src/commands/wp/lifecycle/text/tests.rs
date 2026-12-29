//! Snapshots of the plan and result text (no colors: they print none,
//! whatever `NO_COLOR` says), the OPcache note, and the exit decisions.

use std::path::PathBuf;

use apvm_sites::ops::lock::HoldingRun;
use apvm_sites::ops::model::{OperationKind, OperationRequest, SiteInput};
use apvm_sites::ops::report::{ItemWarning, StepDone, StepFailure};
use apvm_sites::ops::verify::Observed;

use super::*;
use crate::commands::remote::check::WpUserSummary;
use crate::commands::wp::lifecycle::fixtures::*;
use crate::commands::wp::list::tests::locked_by;

/// `shop` (pro-de inactive next to an active free, akismet active) and
/// `blog` (the same, but no WordPress user may act).
fn sites() -> Vec<SiteInput> {
    let [free, pro] = backwpup("inactive");
    let rows = [free, pro, ("akismet/akismet.php", "active", "5.3")];
    let mut blog = site_with_pro("blog", &rows, "pro-en");
    blog.facts.wp_user_missing = true;
    vec![site_with_pro("shop", &rows, "pro-de"), blog]
}

/// `activate backwpup-pro akismet missing` on [`sites`].
fn activation() -> BatchPlan<apvm_sites::ops::plan::Unbound> {
    plan_of(activate(&["backwpup-pro", "akismet", "missing"]), &sites())
}

/// `shop`: admin (#1, picked); `blog`: none.
fn users() -> Users {
    let admin = SiteUser::User(WpUserSummary {
        id: 1,
        login: Some("admin".into()),
        source: "picked",
    });
    Users::from([("shop".into(), admin), ("blog".into(), SiteUser::Missing)])
}

/// `ftpsite`, unreachable at preflight.
fn ftpsite_timeout() -> Vec<SiteFailure> {
    vec![SiteFailure::new(
        "ftpsite",
        SiteError::new(Code::SshTimeout, "ssh did not answer within 15 s"),
    )]
}

/// The run log's path.
fn log() -> PathBuf {
    PathBuf::from("/logs/2026-11-30T10-00-00Z-activate.log")
}

#[test]
fn the_plan_names_each_sites_user_its_items_notes_and_failures() {
    let plan = activation();
    let failed = ftpsite_timeout();
    let parts = PlanParts {
        failed: &failed,
        ..PlanParts::of(&plan)
    };
    let expected = "\
Sites
  shop  WordPress user admin (#1, picked)
  blog  WordPress user none (wp_user_missing)

Plan
  SITE  PLUGIN        NOW                      ACTIONS
  shop  backwpup-pro  pro-de 5.7.7 · inactive  switch off backwpup → activate → boot check
  shop  akismet       5.3 · active             nothing to do
  shop  missing       —                        blocked: not installed (not_installed)
  blog  backwpup-pro  pro-en 5.7.7 · inactive  blocked: no WordPress user may act on plugins (wp_user_missing)
  blog  akismet       5.3 · active             nothing to do
  blog  missing       —                        blocked: not installed (not_installed)
  note: shop backwpup-pro: backwpup is switched off first (they conflict when active) and not turned back on if the activation fails; --keep-siblings keeps both active
✗ ftpsite: ssh_timeout: ssh did not answer within 15 s
  diagnose: apvm site test ftpsite
";
    assert_eq!(plan_text(parts, &users(), Some(&log())), expected);
}

#[test]
fn the_plan_shows_warnings_unknown_users_and_empty_selections() {
    let plan = plan_of(
        OperationRequest::Deactivate {
            plugins: apvm_sites::ops::model::PluginSelection::Project("backwpup".into()),
            no_load: false,
        },
        &[site("bare", &[("akismet/akismet.php", "active", "5.3")])],
    );
    let expected = "\
Sites
  bare  WordPress user ?

Plan
  SITE  PLUGIN  NOW  ACTIONS
  bare  —            nothing selected
  warn: bare: no plugin is selected
";
    assert_eq!(
        plan_text(PlanParts::of(&plan), &Users::new(), None),
        expected
    );
    // Nothing planned and nothing failed.
    let empty = PlanParts {
        sites: &[],
        warnings: &[],
        failed: &[],
        sources: &[],
    };
    assert_eq!(plan_text(empty, &Users::new(), None), "No site to plan.\n");
    // A failure apvm site test cannot reproduce points to the run log.
    let failed = [SiteFailure::new(
        "x",
        SiteError::new(Code::WpCommandFailed, "bad\u{1b}[2J output"),
    )];
    let parts = PlanParts {
        failed: &failed,
        ..empty
    };
    assert_eq!(
        plan_text(parts, &Users::new(), Some(&log())),
        "✗ x: wp_command_failed: bad\\u{1b}[2J output\n  \
         diagnose: see the run log /logs/2026-11-30T10-00-00Z-activate.log\n"
    );
}

/// What applying [`activation`] might report: `shop` done, `blog` (had a
/// user at apply) failing its boot check after the switch, `ftpsite`
/// unreachable.
fn activation_report() -> Report {
    let mut done = ItemReport::new(slug("backwpup-pro"), Outcome::Done);
    done.steps_done = vec![
        StepDone::new(0, "wp plugin deactivate backwpup"),
        StepDone::new(1, "wp plugin activate backwpup-pro"),
        StepDone::new(2, "wp option get siteurl"),
    ];
    let noop = ItemReport::new(slug("akismet"), Outcome::NoOp);
    let mut blocked = ItemReport::new(slug("missing"), Outcome::Blocked);
    blocked.code = Some(Code::NotInstalled);
    blocked.message = Some("not installed".into());
    let mut shop = SiteReport::new("shop");
    shop.items = vec![done, noop, blocked.clone()];
    let mut failed = ItemReport::new(slug("backwpup-pro"), Outcome::Failed);
    failed.code = Some(Code::HealthCheckFailed);
    failed.message = Some("WordPress does not boot with backwpup-pro active".into());
    failed.steps_done = vec![
        StepDone::new(0, "wp plugin deactivate backwpup"),
        StepDone::new(1, "wp plugin activate backwpup-pro"),
    ];
    let mut failure = StepFailure::new(2, "wp option get siteurl");
    failure.exit_code = Some(255);
    failure.stderr = Some("Error: There has been a critical error\u{7}".into());
    failure.observed = Some(Observed::Absent);
    failed.failure = Some(failure);
    failed.switched_off = vec![slug("backwpup")];
    failed.warnings = vec![ItemWarning::BootNotices {
        lines: vec!["Deprecated: x".into()],
    }];
    let mut blog = SiteReport::new("blog");
    blog.items = vec![
        failed,
        ItemReport::new(slug("akismet"), Outcome::NoOp),
        blocked,
    ];
    let mut ftpsite = SiteReport::new("ftpsite");
    ftpsite.error = Some(SiteError::new(Code::SshTimeout, "ssh did not answer"));
    Report::new(OperationKind::Activate, vec![shop, blog, ftpsite])
}

#[test]
fn results_show_what_each_item_did_and_where_it_stopped() {
    // At apply, `blog` had a user: its plan acted as `shop`'s.
    let mut acting = sites();
    acting[1].facts.wp_user_missing = false;
    let plan = plan_of(activate(&["backwpup-pro", "akismet", "missing"]), &acting);
    let expected = "\
Results
  ✓ shop  backwpup-pro  done     backwpup switched off · activated · boots
  ✓ shop  akismet       no-op
  ✗ shop  missing       blocked  not_installed: not installed
  ✗ blog  backwpup-pro  failed   health_check_failed: WordPress does not boot with backwpup-pro active
      done before it stopped: backwpup switched off · activated
      stopped at: wp option get siteurl (exit 255): Error: There has been a critical error\\u{7}
      site shows: not installed
      recover: apvm wp deactivate backwpup-pro -s blog --no-load (the plugin is not loaded, so its deactivation hook does not run)
      switched off, not turned back on: backwpup
      warn: PHP printed notices while booting: Deprecated: x
  ✓ blog  akismet       no-op
  ✗ blog  missing       blocked  not_installed: not installed
✗ ftpsite: ssh_timeout: ssh did not answer
  diagnose: apvm site test ftpsite
1 done, 2 no-op, 2 blocked, 1 failed; 1 of 3 sites failed. Log: /logs/2026-11-30T10-00-00Z-activate.log
";
    let text = result_text(&activation_report(), &PlanRecord::of(&plan), Some(&log()));
    assert_eq!(text, expected);
}

#[test]
fn only_a_failed_boot_check_shows_how_to_recover() {
    assert_eq!(
        recovery("shop", &slug("fatal-load")),
        "apvm wp deactivate fatal-load -s shop --no-load (the plugin is not loaded, so its \
         deactivation hook does not run)"
    );
    // A boot check that did not complete is unknown, not failed: no
    // recovery is suggested for what may not be broken.
    let mut unknown = ItemReport::new(slug("a"), Outcome::Unknown);
    unknown.code = Some(Code::OutcomeUnknown);
    let mut fatal = ItemReport::new(slug("b"), Outcome::Failed);
    fatal.code = Some(Code::WpCommandFailed);
    for item in [&unknown, &fatal] {
        let text = item_details("s", item, &PlanRecord::default());
        assert!(!text.contains("recover"), "{text}");
    }
    let mut broke = ItemReport::new(slug("c"), Outcome::Failed);
    broke.code = Some(Code::HealthCheckFailed);
    assert_eq!(
        item_details("s", &broke, &PlanRecord::default()),
        format!("      recover: {}\n", recovery("s", &slug("c")))
    );
}

#[test]
fn results_fall_back_to_commands_and_messages() {
    // Without the plan's steps, a verified step shows its command; a
    // skipped item its message; an unknown one its code alone.
    let mut done = ItemReport::new(slug("a"), Outcome::Done);
    done.steps_done = vec![StepDone::new(0, "wp plugin delete a")];
    let mut skipped = ItemReport::new(slug("b"), Outcome::Skipped);
    skipped.message = Some("not installed".into());
    let mut unknown = ItemReport::new(slug("c"), Outcome::Unknown);
    unknown.code = Some(Code::OutcomeUnknown);
    let mut site = SiteReport::new("s");
    site.items = vec![done, skipped, unknown];
    let report = Report::new(OperationKind::Delete, vec![site]);
    let expected = "\
Results
  ✓ s  a  done     wp plugin delete a
  – s  b  skipped  not installed
  ? s  c  unknown  outcome_unknown
1 done, 1 skipped, 1 unknown.
";
    assert_eq!(result_text(&report, &PlanRecord::default(), None), expected);
    let nothing = Report::new(OperationKind::Delete, vec![SiteReport::new("s")]);
    assert_eq!(
        result_text(&nothing, &PlanRecord::default(), None),
        "Nothing to do.\n"
    );
}

#[test]
fn a_sites_lock_warnings_follow_its_results() {
    use apvm_sites::ops::lock::LockWarning;
    use apvm_sites::ops::report::SiteWarning;
    let mut site = SiteReport::new("s");
    site.items = vec![ItemReport::new(slug("a"), Outcome::Done)];
    site.warnings = vec![SiteWarning::Lock(LockWarning::LeftInFlight {
        path: "/tmp/apvm-lock-0123456789abcdef".into(),
        command: "'wp plugin activate a'".into(),
    })];
    let report = Report::new(OperationKind::Activate, vec![site]);
    let text = result_text(&report, &PlanRecord::default(), None);
    assert!(
        text.contains(
            "  warn: s: the site lock '/tmp/apvm-lock-0123456789abcdef' was left in place: \
             'wp plugin activate a' may still be running on the site; it expires after 30 \
             minutes\n"
        ),
        "{text}"
    );
}

#[test]
fn the_summary_says_nothing_to_do_only_when_no_site_failed() {
    // Only an unreachable site: its failure, not "Nothing to do".
    let mut down = SiteReport::new("down");
    down.error = Some(SiteError::new(Code::SshTimeout, "late"));
    let report = Report::new(OperationKind::Delete, vec![SiteReport::new("up"), down]);
    assert_eq!(result_summary(&report, None), "1 of 2 sites failed.\n");
    assert_eq!(
        result_summary(&Report::new(OperationKind::Delete, Vec::new()), None),
        "Nothing to do.\n"
    );
}

#[test]
fn the_dry_run_footer_says_what_applying_asks() {
    let plan = plan_of(
        uninstall(&["backwpup-pro"]),
        &[site_with_pro("s", &backwpup("inactive"), "pro-de")],
    );
    let confirmation = Confirmation::of(&plan).expect("asks");
    assert_eq!(
        dry_run_footer(Some(&confirmation)),
        "Dry run: nothing changed (applying asks: removes plugin data and files).\n"
    );
    assert_eq!(dry_run_footer(None), "Dry run: nothing changed.\n");
}

/// A report whose sites changed files as `changed` says.
fn changed(changed: &[bool]) -> Report {
    let sites = changed
        .iter()
        .enumerate()
        .map(|(index, changed)| {
            let mut site = SiteReport::new(format!("s{index}"));
            site.files_changed = *changed;
            site
        })
        .collect();
    Report::new(OperationKind::Uninstall, sites)
}

#[test]
fn the_opcache_note_is_once_and_only_after_file_changes() {
    assert_eq!(opcache_note(&changed(&[true, true])), Some(OPCACHE_NOTE));
    assert_eq!(opcache_note(&changed(&[false, true])), Some(OPCACHE_NOTE));
    assert_eq!(opcache_note(&changed(&[false, false])), None);
    assert_eq!(opcache_note(&changed(&[])), None);
    assert_eq!(
        OPCACHE_NOTE,
        "Note: if PHP-FPM on these servers runs OPcache without timestamp checks \
         (opcache.validate_timestamps=0), reload PHP-FPM to serve the new plugin code.\n"
    );
}

#[test]
fn a_run_is_done_only_when_every_item_succeeded_and_no_site_failed() {
    assert_eq!(not_done(&changed(&[true])), None);
    let (message, code) = not_done(&activation_report()).expect("not done");
    assert_eq!(message, "3 of 6 items not done; 1 of 3 sites failed");
    assert_eq!(code, Code::NotInstalled, "the first item's code");
    // Only a failed site: its code.
    let mut site = SiteReport::new("x");
    site.error = Some(SiteError::new(Code::SshTimeout, "late"));
    let report = Report::new(OperationKind::Delete, vec![SiteReport::new("ok"), site]);
    assert_eq!(
        not_done(&report),
        Some(("1 of 2 sites failed".into(), Code::SshTimeout))
    );
}

#[test]
fn a_dry_run_fails_when_an_item_is_blocked_or_a_site_failed() {
    let rows = [("akismet/akismet.php", "active", "5.3")];
    let clean = plan_of(deactivate(&["akismet"]), &[site("s", &rows)]);
    assert_eq!(not_plannable(PlanParts::of(&clean)), None);
    let failed = ftpsite_timeout();
    let with_failure = PlanParts {
        failed: &failed,
        ..PlanParts::of(&clean)
    };
    assert_eq!(
        not_plannable(with_failure),
        Some(("1 of 2 sites failed".into(), Code::SshTimeout))
    );
    let blocked = activation();
    assert_eq!(
        not_plannable(PlanParts::of(&blocked)),
        Some(("3 of 6 items blocked".into(), Code::NotInstalled))
    );
}

#[test]
fn an_unfixable_ownership_shows_what_mismatches_the_command_and_the_precaution() {
    use crate::commands::wp::ownership::render::{lines, tests::report};
    let owned = report(2);
    let mut item = ItemReport::new(slug("akismet"), Outcome::Failed);
    item.code = Some(Code::OwnershipUnfixable);
    item.message = Some("the long library message, commands included".into());
    item.ownership = Some(owned.clone());
    let mut site = SiteReport::new("s");
    site.items = vec![item];
    let report = Report::new(OperationKind::Ownership, vec![site]);
    let text = result_text(&report, &PlanRecord::default(), None);
    // The row says what mismatches; the lines below carry the rest.
    let mut expected = String::from(
        "Results\n  ✗ s  akismet  failed  ownership_unfixable: the ownership of '/p/akismet' \
         does not match: 2 entries not owned by uid 33: e0, e1\n",
    );
    for (label, body) in lines(&owned) {
        expected.push_str(&format!("      {label}: {body}\n"));
    }
    expected.push_str("1 failed.\n");
    assert_eq!(text, expected);
    assert!(
        text.contains("      run as root: l=$(find '/p/akismet' "),
        "{text}"
    );
    assert!(
        text.contains("      precaution: apvm never runs this as root"),
        "{text}"
    );
    assert!(!text.contains("the long library message"), "{text}");
}

#[test]
fn a_clean_or_repaired_ownership_adds_only_its_repairs() {
    use crate::commands::wp::ownership::render::tests::report;
    use apvm_sites::ops::ownership::{Repair, Rung};
    let mut done = ItemReport::new(slug("akismet"), Outcome::Done);
    done.ownership = Some(report(0));
    assert_eq!(item_details("s", &done, &PlanRecord::default()), "");
    let mut repaired = report(0);
    repaired.repairs = vec![Repair::new(
        Rung::Group,
        "chgrp -R -h -- +33 '/p/akismet'",
        Some(0),
        None,
    )];
    done.ownership = Some(repaired);
    assert_eq!(
        item_details("s", &done, &PlanRecord::default()),
        "      repaired: chgrp -R -h -- +33 '/p/akismet'\n"
    );
    // Another failure keeps its message even with an ownership report.
    let mut failed = ItemReport::new(slug("akismet"), Outcome::Failed);
    failed.code = Some(Code::WpCommandFailed);
    failed.message = Some("boom".into());
    failed.ownership = Some(report(0));
    assert_eq!(
        item_detail("s", &failed, &PlanRecord::default()),
        "wp_command_failed: boom"
    );
}

/// The messages of `advice`, each checked to be a line of `text`.
fn hints_in(advice: Vec<Advice>, text: &str) -> Vec<String> {
    let messages = advice.into_iter().map(|(kind, message)| {
        assert_eq!(kind, HINT);
        let line = |line: &str| line.trim_start() == message;
        assert!(text.lines().any(line), "{message}\n{text}");
        message
    });
    messages.collect()
}

#[test]
fn advice_is_the_recovery_and_diagnosis_lines_of_the_text() {
    let report = activation_report();
    let text = result_text(&report, &PlanRecord::default(), Some(&log()));
    assert_eq!(
        hints_in(result_advice(&report, Some(&log())), &text),
        [
            "recover: apvm wp deactivate backwpup-pro -s blog --no-load (the plugin is not \
             loaded, so its deactivation hook does not run)",
            "diagnose: apvm site test ftpsite",
        ]
    );
    let plan = activation();
    let mut failed = ftpsite_timeout();
    failed.push(SiteFailure::new(
        "busy",
        SiteError::new(Code::SiteLocked, "locked"),
    ));
    let parts = PlanParts {
        failed: &failed,
        ..PlanParts::of(&plan)
    };
    let text = plan_text(parts, &users(), Some(&log()));
    assert_eq!(
        hints_in(plan_advice(parts, Some(&log())), &text),
        [
            "diagnose: apvm site test ftpsite".to_string(),
            format!("diagnose: see the run log {}", log().display()),
        ]
    );
    // A lock another run held: how to remove it, a line of the text too.
    let run = HoldingRun::new(Some("qa@laptop".into()), Some(42));
    let mut site = SiteReport::new("shop");
    site.error = Some(locked_by(run));
    let locked = Report::new(OperationKind::Install, vec![site]);
    let text = result_text(&locked, &PlanRecord::default(), None);
    let hints = hints_in(result_advice(&locked, None), &text);
    assert!(hints[0].starts_with("unlock: only if "), "{hints:?}");
    assert_eq!(hints.len(), 1);
    // Without a log, there is nowhere to look for `busy`.
    assert_eq!(plan_advice(parts, None).len(), 1);
    assert_eq!(plan_advice(PlanParts::of(&plan), Some(&log())), []);
}

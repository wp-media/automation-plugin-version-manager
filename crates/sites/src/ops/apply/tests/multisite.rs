//! Deactivations on the other sites of a multisite network before a
//! removal (plan §6.11), run over [`FakeSite`] from plans made with the
//! multisite gate open (P10.2 removes it).

use super::*;
use crate::ops::plan::plan_gated;

/// The bound plan of `request` on a multisite whose current site has
/// `rows` and whose other sites activated `subsites` (`(id, slugs)`).
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - `(slug, status)` pairs
/// * `subsites` - The other sites and their own activations
/// * `probe` - The site's probe (its user)
fn planned_multisite(
    request: OperationRequest,
    rows: &[(&str, &str)],
    subsites: &[(u64, Vec<String>)],
    probe: &SiteProbe,
) -> BatchPlan<Bound> {
    let mut facts = PlanFacts::of(probe);
    facts.multisite = true;
    let mut input = SiteInput::new("single", facts, list(rows));
    for (name, _) in rows {
        input.requires.insert(slug(name), Vec::new());
    }
    let json = subsites_json(subsites);
    let output = CommandOutput::new(0, json.as_bytes(), b"");
    input.subsites = Some(parse::subsite_activations(&output).unwrap().value);
    let batch = plan_gated(request, PlanOptions::default(), &hints(), &[input], true).unwrap();
    assert!(batch.is_complete(), "{:?}", batch.sites()[0].pending_reads);
    batch.bind(Vec::new()).unwrap()
}

/// `akismet` activated on its own by sites 2 and 3.
fn akismet_on_2_and_3() -> Vec<(u64, Vec<String>)> {
    vec![(2, vec!["akismet".into()]), (3, vec!["akismet".into()])]
}

/// Uninstall `akismet` (inactive on the current site) on a network whose
/// sites 2 and 3 activated it, with `edit` applied to the fake.
///
/// # Arguments
///
/// * `edit` - Faults and changes after planning
async fn uninstall_akismet(edit: impl FnOnce(&mut FakeState)) -> (SiteReport, FakeSite, Events) {
    let rows = [("akismet", "inactive")];
    let probe = probed(None).await;
    let subsites = akismet_on_2_and_3();
    let plan = planned_multisite(uninstall(&["akismet"]), &rows, &subsites, &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| {
        state.subsites = subsites;
        edit(state);
    });
    let events = Events::default();
    let report = run_on(&fake, probe, &plan, &events).await;
    (report, fake, events)
}

#[tokio::test]
async fn other_sites_are_deactivated_and_verified_before_the_uninstall() {
    let (report, fake, events) = uninstall_akismet(|_| {}).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert_eq!(fake.status("akismet"), "absent");
    assert_eq!(
        fake.ops(),
        [
            "list",
            "subsites",
            "deactivate@2 akismet",
            "subsites",
            "list",
            "subsites",
            "deactivate@3 akismet",
            "subsites",
            "list",
            "own check",
            "uninstall akismet",
            "list"
        ]
    );
    // Each runs on its site, as the WordPress user; the reads do not.
    let scripts = fake.scripts();
    let on = |id: &str| {
        scripts
            .iter()
            .find(|s| s.contains(&format!("--url='http://single.test/s{id}/'")))
            .unwrap()
    };
    for id in ["2", "3"] {
        let script = on(id);
        assert!(
            script.contains("--user=1 'plugin' 'deactivate' 'akismet'"),
            "{script}"
        );
        assert!(!script.contains("--url='http://single.test' "), "{script}");
    }
    assert!(
        scripts
            .iter()
            .filter(|s| s.contains("get_sites("))
            .all(|s| !s.contains("--user=") && s.contains("--url='http://single.test'"))
    );
    let done: Vec<&str> = item(&report, "akismet")
        .steps_done
        .iter()
        .map(|d| d.command.as_str())
        .collect();
    assert_eq!(
        done,
        [
            "wp --url=http://single.test/s2/ plugin deactivate akismet",
            "wp --url=http://single.test/s3/ plugin deactivate akismet",
            "wp plugin uninstall akismet"
        ]
    );
    assert!(
        events
            .commands()
            .contains(&"wp eval SUBSITE_ACTIVATIONS".to_string())
    );
}

#[tokio::test]
async fn a_site_that_no_longer_shows_the_plugin_active_is_drift() {
    let (report, fake, _) = uninstall_akismet(|state| {
        state.subsites = vec![(2, Vec::new()), (3, vec!["akismet".into()])];
    })
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Blocked, Some(Code::StateDrifted))
    );
    let message = akismet.message.as_deref().unwrap_or_default();
    assert!(
        message.contains("it shows not active on site 2, not active on site 2"),
        "{message}"
    );
    assert_eq!(fake.status("akismet"), "inactive");
    assert!(!fake.ops().iter().any(|op| op.starts_with("deactivate")));
}

#[tokio::test]
async fn a_refused_deactivation_stops_the_removal() {
    let (report, fake, _) = uninstall_akismet(|state| {
        state.faults.push(refuses("deactivate@3", "akismet", 1));
    })
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    let failure = akismet.failure.as_ref().unwrap();
    assert_eq!(
        failure.command,
        "wp --url=http://single.test/s3/ plugin deactivate akismet"
    );
    assert_eq!(
        failure.observed,
        Some(Observed::Subsite {
            id: std::num::NonZeroU64::new(3).unwrap(),
            active: true
        })
    );
    // Site 2's deactivation stays done; nothing was removed.
    assert_eq!(akismet.steps_done.len(), 1);
    assert_eq!(fake.status("akismet"), "inactive");
    assert!(!fake.ops().contains(&"uninstall akismet".to_string()));
}

#[tokio::test]
async fn a_lost_deactivation_is_judged_by_the_read_and_halts_the_site() {
    // Applied: done with a warning, but nothing more is sent.
    let (report, fake, _) = uninstall_akismet(|state| {
        state.faults.push(Fault::Lost {
            verb: "deactivate@2",
            slug: "akismet",
            applied: true,
            reads_fail: 0,
        });
    })
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Failed, Some(Code::OutcomeUnknown))
    );
    assert!(!fake.ops().contains(&"deactivate@3 akismet".to_string()));
    // Not applied: unknown, in flight.
    let (report, _, _) = uninstall_akismet(|state| {
        state.faults.push(Fault::Lost {
            verb: "deactivate@2",
            slug: "akismet",
            applied: false,
            reads_fail: 0,
        });
    })
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
}

#[tokio::test]
async fn an_unreadable_network_stops_the_item_before_anything_runs() {
    let (report, fake, _) = uninstall_akismet(|state| state.subsite_reads_fail = 1).await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::SshConnectionLost))
    );
    let message = item(&report, "akismet")
        .message
        .as_deref()
        .unwrap_or_default();
    assert!(
        message.starts_with("the site could not be read"),
        "{message}"
    );
    assert_eq!(fake.status("akismet"), "inactive");
    assert!(!fake.ops().iter().any(|op| op.starts_with("deactivate")));
}

#[tokio::test]
async fn a_lost_deactivation_whose_site_cannot_be_read_again_is_unknown() {
    let (report, fake, _) = uninstall_akismet(|state| {
        state.faults.push(Fault::Lost {
            verb: "deactivate@2",
            slug: "akismet",
            applied: true,
            reads_fail: 1,
        });
    })
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    let message = akismet.message.as_deref().unwrap_or_default();
    assert!(message.contains("re-reading the site failed"), "{message}");
    assert!(!fake.ops().contains(&"uninstall akismet".to_string()));
}

#[test]
fn subsite_predicates_hold_only_for_their_site() {
    let two = std::num::NonZeroU64::new(2).unwrap();
    let three = std::num::NonZeroU64::new(3).unwrap();
    let active = Observed::Subsite {
        id: two,
        active: true,
    };
    let inactive = Observed::Subsite {
        id: two,
        active: false,
    };
    assert!(Expect::ActiveOnSubsite(two).holds(&active));
    assert!(!Expect::ActiveOnSubsite(three).holds(&active));
    assert!(Expect::InactiveOnSubsite(two).holds(&inactive));
    assert!(!Expect::InactiveOnSubsite(two).holds(&active));
    // A list predicate never holds for a subsite read, nor the reverse.
    assert!(!Expect::AnyRegular.holds(&active));
    assert!(!Expect::InactiveOnSubsite(two).holds(&Observed::Absent));
    assert_eq!(active.to_string(), "active on site 2");
    assert_eq!(
        Expect::InactiveOnSubsite(two).to_string(),
        "not active on site 2"
    );
}

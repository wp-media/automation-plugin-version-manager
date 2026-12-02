//! Deactivations on the other sites of a multisite network before a
//! removal (plan §6.11), the network re-read right before each removal
//! (plan D14), and a family's switches beyond the current site (plan
//! §6.9), run over [`FakeSite`] probed as a multisite.

use super::*;
use crate::ops::plan::plan;

/// The probe of the test site as the main site of a multisite network.
async fn probed_multisite() -> SiteProbe {
    let mut probe = probed(None).await;
    probe.facts.multisite = true;
    probe
}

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
    planned_network(request, rows, (subsites, &[]), probe)
}

/// [`planned_multisite`], the main (current) site having activated
/// `network.1` on its own too.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - `(slug, status)` pairs
/// * `network` - The other sites, and the main site's own activations
/// * `probe` - The site's probe (its user)
fn planned_network(
    request: OperationRequest,
    rows: &[(&str, &str)],
    network: (&[(u64, Vec<String>)], &[String]),
    probe: &SiteProbe,
) -> BatchPlan<Bound> {
    let (subsites, main) = network;
    let mut facts = PlanFacts::of(probe);
    facts.multisite = true;
    let mut input = SiteInput::new("single", facts, list(rows));
    for (name, _) in rows {
        input.requires.insert(slug(name), Vec::new());
        input.owners.insert(slug(name), OwnerPrecheck::Clear);
    }
    let json = subsites_json(1, subsites, main);
    let output = CommandOutput::new(0, json.as_bytes(), b"");
    input.subsites = Some(parse::subsite_activations(&output).unwrap().value);
    let batch = plan(request, PlanOptions::default(), &hints(), &[input]).unwrap();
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
    let probe = probed_multisite().await;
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
            "subsites@2",
            "deactivate@2 akismet",
            "subsites@2",
            "list",
            "subsites@3",
            "deactivate@3 akismet",
            "subsites@3",
            "list",
            "own check",
            "subsites",
            "uninstall akismet",
            "list"
        ]
    );
    // Each runs on its site (its reads too), as the WordPress user; the
    // reads do not.
    let scripts = fake.scripts();
    let on = |id: &str| {
        scripts
            .iter()
            .find(|s| {
                s.contains(&format!("--url='http://single.test/s{id}/'"))
                    && s.contains("'plugin' 'deactivate'")
            })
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
    let reads: Vec<&String> = scripts
        .iter()
        .filter(|s| s.contains(SUBSITES_MARKER))
        .collect();
    assert_eq!(reads.len(), 5);
    for (read, id) in reads.iter().zip(["2", "2", "3", "3"]) {
        assert!(!read.contains("--user="), "{read}");
        let url = format!("--url='http://single.test/s{id}/'");
        assert!(read.contains(&url), "{read}");
    }
    // The re-read before the removal runs on the current site.
    let last = reads.last().unwrap();
    assert!(!last.contains("/s2/") && !last.contains("/s3/"), "{last}");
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
            .contains(&"wp --url=http://single.test/s2/ eval SUBSITE_ACTIVATIONS".to_string())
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

#[tokio::test]
async fn a_url_that_loads_another_site_is_refused_before_anything_is_sent() {
    // WordPress routes site 2's URL to the main site (a changed path).
    let (report, fake, _) = uninstall_akismet(|state| state.misrouted = vec![2]).await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Blocked, Some(Code::Undetermined))
    );
    assert_eq!(
        akismet.message.as_deref(),
        Some(
            "--url=http://single.test/s2/ loads site 1, not site 2: WordPress routes that URL \
             to another site; nothing was sent"
        )
    );
    assert_eq!(fake.ops(), ["list", "subsites@2"]);
    assert_eq!(fake.status("akismet"), "inactive");
}

#[test]
fn a_read_counts_only_when_its_url_loaded_the_subsite() {
    let two = std::num::NonZeroU64::new(2).unwrap();
    let subsite = SubsiteRef {
        id: two,
        url: "http://n.test/two/".into(),
    };
    let observed = Observed::Subsite {
        id: two,
        active: true,
    };
    let read = |current| Routed {
        current: std::num::NonZeroU64::new(current).unwrap(),
        observed: observed.clone(),
    };
    assert_eq!(routed(&subsite, read(2)), Ok(observed.clone()));
    assert_eq!(
        routed(&subsite, read(1)),
        Err(
            "--url=http://n.test/two/ loads site 1, not site 2: WordPress routes that URL to \
             another site"
                .into()
        )
    );
}

#[tokio::test]
async fn a_misrouted_re_read_after_the_command_is_unknown() {
    // The command ran; the read that would verify it loads another site.
    let (report, fake, _) = uninstall_akismet(|state| {
        state.faults.push(Fault::Misroute {
            verb: "deactivate@2",
            slug: "akismet",
            id: 2,
        });
    })
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    let message = akismet.message.as_deref().unwrap_or_default();
    assert!(message.contains("loads site 1, not site 2"), "{message}");
    assert!(!fake.ops().contains(&"uninstall akismet".to_string()));
}

#[tokio::test]
async fn the_current_sites_own_activation_is_removed_after_the_network_one() {
    let rows = [("akismet", "active-network")];
    let probe = probed_multisite().await;
    let subsites = vec![(2, vec!["akismet".to_string()])];
    let main = vec!["akismet".to_string()];
    let plan = planned_network(uninstall(&["akismet"]), &rows, (&subsites, &main), &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| {
        state.subsites = subsites;
        state.main_own = main;
    });
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert_eq!(
        fake.ops(),
        [
            "list",
            "deactivate akismet",
            "list",
            "deactivate akismet",
            "list",
            "subsites@2",
            "deactivate@2 akismet",
            "subsites@2",
            "list",
            "own check",
            "subsites",
            "uninstall akismet",
            "list"
        ]
    );
    let scripts = fake.scripts();
    let deactivations: Vec<bool> = scripts
        .iter()
        .filter(|s| s.contains("'plugin' 'deactivate'") && !s.contains("/s2/"))
        .map(|s| s.contains("'--network'"))
        .collect();
    assert_eq!(deactivations, [true, false]);
    assert_eq!(fake.status("akismet"), "absent");
}

#[tokio::test]
async fn a_subsite_step_keeps_the_lock_after_its_read_and_after_its_command() {
    // Per subsite step: when it starts, before its read, after the read
    // (right before the command), and before the verifying re-read.
    let run = |fails_at| async move {
        let rows = [("akismet", "inactive")];
        let probe = probed_multisite().await;
        let subsites = akismet_on_2_and_3();
        let plan = planned_multisite(uninstall(&["akismet"]), &rows, &subsites, &probe);
        let fake = FakeSite::new(&rows, Vec::new());
        fake.with(|state| state.subsites = subsites);
        let lock = MemoryLock::new(fails_at);
        let session = Session::new(&fake, probe, Duration::from_secs(60));
        let executed = Executor::new(
            &session,
            &plan.sites()[0],
            plan.sources(),
            &crate::progress::NullReporter,
            Retries::NONE,
        )
        .with_heartbeat(&lock)
        .execute()
        .await;
        (executed, fake.ops(), lock.beats())
    };
    // Kept: 2 subsite steps × 4, the ownership check (start, before the
    // step's command, before its `find`), the uninstall (start, before
    // the command, before the re-read).
    let (executed, _, beats) = run(None).await;
    assert!(executed.report.ok(), "{:?}", executed.report);
    assert_eq!(beats, 2 * 4 + 3 + 3);
    // Lost after the subsite read: nothing is sent.
    let (executed, ops, beats) = run(Some(3)).await;
    assert_eq!(ops, ["list", "subsites@2"]);
    assert_eq!(beats, 3);
    let akismet = item(&executed.report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    assert_eq!(
        akismet.message.as_deref(),
        Some(
            "not attempted: the site lock '/tmp/x' is gone, so nothing more was changed on the \
             site"
        )
    );
    assert_eq!(
        executed.lock_lost.as_deref(),
        Some("the site lock '/tmp/x' is gone")
    );
    // Lost while the command ran: it is still verified, then nothing more
    // is sent.
    let (executed, ops, beats) = run(Some(4)).await;
    assert_eq!(
        ops,
        ["list", "subsites@2", "deactivate@2 akismet", "subsites@2"]
    );
    assert_eq!(beats, 4);
    let akismet = item(&executed.report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::SiteLocked))
    );
    assert_eq!(akismet.steps_done.len(), 1);
}

/// `activate <names> [--network]` without boot checks.
///
/// # Arguments
///
/// * `names` - The plugins
/// * `network` - `--network`
fn activate_on(names: &[&str], network: bool) -> OperationRequest {
    OperationRequest::Activate {
        plugins: named(names),
        activation: crate::ops::model::Activation {
            network,
            keep_siblings: false,
        },
        health_check: false,
    }
}

#[tokio::test]
async fn a_site_that_activated_the_plugin_since_the_plan_stops_the_removal() {
    // Planned with no other site using it; site 2 activated it since.
    let (report, fake, _) = {
        let rows = [("akismet", "inactive")];
        let probe = probed_multisite().await;
        let plan = planned_multisite(uninstall(&["akismet"]), &rows, &[], &probe);
        let fake = FakeSite::new(&rows, Vec::new());
        fake.with(|state| state.subsites = vec![(2, vec!["akismet".into()])]);
        let events = Events::default();
        let report = run_on(&fake, probe, &plan, &events).await;
        (report, fake, events)
    };
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Blocked, Some(Code::StateDrifted))
    );
    assert_eq!(
        akismet.message.as_deref(),
        Some(
            "the site changed since the plan: site 2 of the network activated 'akismet' on its \
             own, so nothing was removed"
        )
    );
    assert_eq!(fake.ops(), ["list", "own check", "subsites"]);
    assert_eq!(fake.status("akismet"), "inactive");
}

#[tokio::test]
async fn a_site_that_activates_during_pass_one_stops_the_removal_after_it() {
    // The plan knows site 2; site 3 activated it after the plan.
    let rows = [("akismet", "inactive")];
    let probe = probed_multisite().await;
    let planned = vec![(2, vec!["akismet".to_string()])];
    let plan = planned_multisite(uninstall(&["akismet"]), &rows, &planned, &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| state.subsites = akismet_on_2_and_3());
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::StateDrifted))
    );
    let message = akismet.message.as_deref().unwrap_or_default();
    assert!(
        message.contains("site 3 of the network activated"),
        "{message}"
    );
    // Site 2's deactivation is done; nothing was removed.
    assert_eq!(akismet.steps_done.len(), 1);
    assert!(!fake.ops().contains(&"uninstall akismet".to_string()));
    assert_eq!(fake.status("akismet"), "inactive");
}

#[tokio::test]
async fn every_removal_reads_the_network_first_and_an_unreadable_one_removes_nothing() {
    for (request, verb) in [
        (uninstall(&["akismet"]), "uninstall akismet"),
        (
            OperationRequest::Reset {
                plugins: named(&["akismet"]),
                reactivate: false,
                keep_siblings: false,
            },
            "reset akismet",
        ),
        (
            OperationRequest::Delete {
                plugins: named(&["akismet"]),
            },
            "delete akismet",
        ),
    ] {
        let rows = [("akismet", "inactive")];
        let probe = probed_multisite().await;
        let plan = planned_multisite(request.clone(), &rows, &[], &probe);
        // Readable and clear: the removal runs right after the read.
        let fake = FakeSite::new(&rows, Vec::new());
        let report = run_on(&fake, probe.clone(), &plan, &Events::default()).await;
        assert_eq!(result(&report, "akismet"), (Outcome::Done, None), "{verb}");
        let ops = fake.ops();
        let at = ops.iter().position(|op| op == verb).unwrap();
        assert_eq!(ops[at - 1], "subsites", "{verb}: {ops:?}");
        // Unreadable: fails closed.
        let fake = FakeSite::new(&rows, Vec::new());
        fake.with(|state| state.subsite_reads_fail = 1);
        let report = run_on(&fake, probe, &plan, &Events::default()).await;
        let akismet = item(&report, "akismet");
        assert_eq!(
            (akismet.outcome, akismet.code),
            (Outcome::Blocked, Some(Code::SshConnectionLost)),
            "{verb}"
        );
        let message = akismet.message.as_deref().unwrap_or_default();
        assert!(
            message.starts_with("the network could not be read before removing 'akismet'")
                && message.ends_with("; nothing was removed"),
            "{message}"
        );
        assert!(!fake.ops().contains(&verb.to_string()), "{verb}");
    }
}

#[tokio::test]
async fn a_single_site_never_reads_the_network_before_a_removal() {
    let rows = [("akismet", "inactive")];
    let probe = probed(None).await;
    let plan = planned(uninstall(&["akismet"]), &rows, &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert!(!fake.ops().iter().any(|op| op.starts_with("subsites")));
}

#[test]
fn network_drift_names_every_site_that_activated_the_plugin() {
    let read = |subsites: &[(u64, Vec<String>)]| {
        let json = subsites_json(1, subsites, &[]);
        parse::subsite_activations(&CommandOutput::new(0, json.as_bytes(), b""))
            .unwrap()
            .value
    };
    let akismet = slug("akismet");
    let file = "akismet/akismet.php";
    assert_eq!(network_drift(&read(&[]), &akismet, file), None);
    assert_eq!(
        network_drift(&read(&[(2, vec!["other".into()])]), &akismet, file),
        None
    );
    assert_eq!(
        network_drift(&read(&akismet_on_2_and_3()), &akismet, file).as_deref(),
        Some(
            "the site changed since the plan: sites 2, 3 of the network activated 'akismet' on \
             their own, so nothing was removed"
        )
    );
}

#[tokio::test]
async fn network_over_a_site_activation_widens_it() {
    let rows = [("akismet", "active")];
    let probe = probed_multisite().await;
    let plan = planned_multisite(activate_on(&["akismet"], true), &rows, &[], &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert_eq!(fake.status("akismet"), "active-network");
    assert!(
        fake.scripts()
            .iter()
            .any(|s| s.contains("'plugin' 'activate' 'akismet' '--network'"))
    );
}

#[tokio::test]
async fn a_network_activation_switches_the_sibling_off_on_other_sites_first() {
    let rows = [("backwpup", "inactive"), ("backwpup-pro", "inactive")];
    let probe = probed_multisite().await;
    let subsites = vec![(2, vec!["backwpup".to_string()])];
    let plan = planned_multisite(
        activate_on(&["backwpup-pro"], true),
        &rows,
        &subsites,
        &probe,
    );
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| state.subsites = subsites);
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!((pro.outcome, pro.code), (Outcome::Done, None));
    assert_eq!(
        fake.ops(),
        [
            "list",
            "subsites@2",
            "deactivate@2 backwpup",
            "subsites@2",
            "list",
            // The siblings re-read right before the network activation.
            "subsites",
            "activate backwpup-pro",
            "list"
        ]
    );
    assert_eq!(
        pro.steps_done[0].command,
        "wp --url=http://single.test/s2/ plugin deactivate backwpup"
    );
    assert_eq!(fake.status("backwpup-pro"), "active-network");
    // A failed activation after it: the sibling stays off there, said so.
    let probe = probed_multisite().await;
    let subsites = vec![(2, vec!["backwpup".to_string()])];
    let plan = planned_multisite(
        activate_on(&["backwpup-pro"], true),
        &rows,
        &subsites,
        &probe,
    );
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| {
        state.subsites = subsites;
        state.faults.push(refuses("activate", "backwpup-pro", 1));
    });
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!(pro.outcome, Outcome::Failed);
    assert_eq!(pro.switched_off, [slug("backwpup")]);
    // Drift on that site (free deactivated there since): nothing runs.
    let rows = [("backwpup", "inactive"), ("backwpup-pro", "inactive")];
    let probe = probed_multisite().await;
    let subsites = vec![(2, vec!["backwpup".to_string()])];
    let plan = planned_multisite(
        activate_on(&["backwpup-pro"], true),
        &rows,
        &subsites,
        &probe,
    );
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| state.subsites = vec![(2, Vec::new())]);
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    assert_eq!(
        result(&report, "backwpup-pro"),
        (Outcome::Blocked, Some(Code::StateDrifted))
    );
    assert_eq!(fake.status("backwpup-pro"), "inactive");
}

/// Activate pro network-wide (planned with free on its own on site 2 and
/// `rows` here), on a fake changed by `edit` after planning.
///
/// # Arguments
///
/// * `rows` - `(slug, status)` pairs, at planning and on the fake
/// * `edit` - Changes after planning
async fn activate_pro_network(
    rows: &[(&str, &str)],
    edit: impl FnOnce(&mut FakeState),
) -> (SiteReport, FakeSite) {
    let probe = probed_multisite().await;
    let subsites = vec![(2, vec!["backwpup".to_string()])];
    let plan = planned_multisite(
        activate_on(&["backwpup-pro"], true),
        rows,
        &subsites,
        &probe,
    );
    let fake = FakeSite::new(rows, Vec::new());
    fake.with(|state| {
        state.subsites = subsites;
        edit(state);
    });
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    (report, fake)
}

#[tokio::test]
async fn a_sibling_activated_since_the_plan_stops_the_network_activation() {
    let rows = [("backwpup", "inactive"), ("backwpup-pro", "inactive")];
    // Site 3 activated free on its own after the plan.
    let (report, fake) = activate_pro_network(&rows, |state| {
        state.subsites.push((3, vec!["backwpup".into()]));
    })
    .await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!(
        (pro.outcome, pro.code),
        (Outcome::Failed, Some(Code::StateDrifted))
    );
    assert_eq!(
        pro.message.as_deref(),
        Some(
            "the site changed since the plan: site 3 of the network activated 'backwpup' on its \
             own, so 'backwpup-pro' was not activated network-wide"
        )
    );
    // Site 2's switch is done and said so; pro was never activated.
    assert_eq!(pro.switched_off, [slug("backwpup")]);
    assert!(!fake.ops().contains(&"activate backwpup-pro".to_string()));
    assert_eq!(fake.status("backwpup-pro"), "inactive");
    // Free activated on this site since the plan: the list shows it.
    let (report, fake) = activate_pro_network(&rows, |state| {
        state.plugins.retain(|(slug, _)| slug != "backwpup");
        state.plugins.push(("backwpup".into(), "active".into()));
    })
    .await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!(pro.code, Some(Code::StateDrifted));
    assert_eq!(
        pro.message.as_deref(),
        Some(
            "the site changed since the plan: this site shows 'backwpup' active, so \
             'backwpup-pro' was not activated network-wide"
        )
    );
    assert_eq!(fake.status("backwpup-pro"), "inactive");
}

#[tokio::test]
async fn an_unreadable_network_before_a_switching_network_activation_activates_nothing() {
    // Free network-active: its network switch runs, then the re-read fails.
    let rows = [("backwpup", "active-network"), ("backwpup-pro", "inactive")];
    let probe = probed_multisite().await;
    let plan = planned_multisite(activate_on(&["backwpup-pro"], true), &rows, &[], &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| state.subsite_reads_fail = 1);
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!(
        (pro.outcome, pro.code),
        (Outcome::Failed, Some(Code::SshConnectionLost))
    );
    let message = pro.message.as_deref().unwrap_or_default();
    assert!(
        message.starts_with(
            "the site could not be read before activating 'backwpup-pro' network-wide"
        ) && message.ends_with("; nothing was activated"),
        "{message}"
    );
    assert_eq!(fake.status("backwpup"), "inactive");
    assert_eq!(fake.status("backwpup-pro"), "inactive");
}

#[tokio::test]
async fn activations_without_switches_never_read_the_siblings() {
    // Pro network-wide with free inactive everywhere: no switch, no read.
    let rows = [("backwpup", "inactive"), ("backwpup-pro", "inactive")];
    let probe = probed_multisite().await;
    let plan = planned_multisite(activate_on(&["backwpup-pro"], true), &rows, &[], &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    assert_eq!(result(&report, "backwpup-pro"), (Outcome::Done, None));
    assert!(!fake.ops().iter().any(|op| op.starts_with("subsites")));
}

#[test]
fn sibling_drift_names_where_a_switched_sibling_is_active_again() {
    let read = |subsites: &[(u64, Vec<String>)], main: &[String]| {
        let json = subsites_json(1, subsites, main);
        parse::subsite_activations(&CommandOutput::new(0, json.as_bytes(), b""))
            .unwrap()
            .value
    };
    let pro = slug("backwpup-pro");
    let free = || slug("backwpup");
    let file = "backwpup/backwpup.php".to_string();
    let inactive = vec![(free(), SiblingHere::Inactive(file.clone()))];
    assert_eq!(sibling_drift(&read(&[], &[]), &pro, &inactive), None);
    assert_eq!(
        sibling_drift(
            &read(&[(2, vec!["backwpup".into()])], &[]),
            &pro,
            &[(free(), SiblingHere::Absent)]
        ),
        None,
        "not installed: active nowhere"
    );
    assert_eq!(
        sibling_drift(
            &read(
                &[(2, vec!["backwpup".into()]), (4, vec!["backwpup".into()])],
                &[]
            ),
            &pro,
            &inactive
        )
        .as_deref(),
        Some(
            "the site changed since the plan: sites 2, 4 of the network activated 'backwpup' on \
             their own, so 'backwpup-pro' was not activated network-wide"
        )
    );
    // This site's own list counts too.
    assert!(
        sibling_drift(&read(&[], &["backwpup".into()]), &pro, &inactive)
            .is_some_and(|m| m.contains("site 1 of the network"))
    );
    let network_active = vec![(free(), SiblingHere::Active(PluginStatus::ActiveNetwork))];
    assert_eq!(
        sibling_drift(&read(&[], &[]), &pro, &network_active).as_deref(),
        Some(
            "the site changed since the plan: this site shows 'backwpup' active-network, so \
             'backwpup-pro' was not activated network-wide"
        )
    );
}

#[test]
fn sibling_here_reads_the_list_and_never_guesses() {
    let (pro, free) = (slug("backwpup-pro"), slug("backwpup"));
    let installed = |status| Observed::Installed {
        status,
        version: None,
        file: "backwpup/backwpup.php".into(),
    };
    assert_eq!(
        sibling_here(&pro, &free, Observed::Absent),
        Ok(SiblingHere::Absent)
    );
    assert_eq!(
        sibling_here(&pro, &free, installed(PluginStatus::Inactive)),
        Ok(SiblingHere::Inactive("backwpup/backwpup.php".into()))
    );
    for status in [PluginStatus::Active, PluginStatus::ActiveNetwork] {
        assert_eq!(
            sibling_here(&pro, &free, installed(status.clone())),
            Ok(SiblingHere::Active(status))
        );
    }
    let undetermined = Observed::Undetermined(crate::ops::model::Undetermined::Shadowed);
    let Err((code, message)) = sibling_here(&pro, &free, undetermined) else {
        panic!("never guessed");
    };
    assert_eq!(code, Code::Undetermined);
    assert!(
        message.starts_with("whether sibling 'backwpup' is active cannot be told"),
        "{message}"
    );
}

#[test]
fn a_subsite_switch_is_reported_as_switching_off() {
    let subsite = SubsiteRef {
        id: NonZeroU64::new(2).unwrap(),
        url: "http://n.test/s2/".into(),
    };
    let on = |cause| Action::DeactivateSubsite {
        slug: slug("backwpup"),
        subsite: subsite.clone(),
        cause,
    };
    assert_eq!(
        describe(&on(Cause::Switch)),
        "switching off 'backwpup' on site 2"
    );
    assert_eq!(
        describe(&on(Cause::Requested)),
        "deactivating 'backwpup' on site 2"
    );
    assert_eq!(
        describe(&on(Cause::Reinstall)),
        "deactivating 'backwpup' on site 2"
    );
}

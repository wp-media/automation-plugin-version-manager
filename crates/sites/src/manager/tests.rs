//! [`SiteManager`] over fake sites: preflight failures, the planning loop
//! with its pending reads, and applying across sites with honest reports.

use std::sync::Arc;

use super::*;
use crate::error::Error;
use crate::inventory::{Server, Site};
use crate::ops::apply::tests::{FakeSite, activate, hints, item, named, result};
use crate::ops::report::Outcome;
use crate::progress::NullReporter;
use crate::remote::fake::Reply;
use crate::wp::probe::tests::{Host, happy, happy_multisite};

/// Transports to fake sites, by server id.
struct Fakes(HashMap<String, Arc<FakeSite>>);

impl Transports for Fakes {
    fn transport(&self, server: &ResolvedServer) -> Arc<dyn Transport> {
        let fake = self.0.get(&server.id).cloned().unwrap_or_default();
        fake as Arc<dyn Transport>
    }
}

/// An inventory with one site per id, each on its own server, all at
/// `/var/www/single` (the probe fixtures' site).
///
/// # Arguments
///
/// * `ids` - The site ids
fn inventory(ids: &[&str]) -> Inventory {
    let mut inventory = Inventory::new();
    for id in ids {
        let server = format!("srv-{id}");
        inventory
            .add_server(Server::new(&server, "203.0.113.1"))
            .unwrap();
        let mut site = Site::new(*id, &server, "/var/www/single");
        site.url = Some("http://single.test".into());
        inventory.add_site(site).unwrap();
    }
    inventory
}

/// `probes` happy probes in a row.
///
/// # Arguments
///
/// * `probes` - How many
fn probes(probes: usize) -> Vec<Reply> {
    (0..probes).flat_map(|_| happy(&Host::deploy())).collect()
}

/// A failed probe: the connection cannot be made.
fn unreachable() -> Vec<Reply> {
    vec![Reply::Fails(Box::new(|| Error::Timeout {
        after: std::time::Duration::from_secs(10),
        started: false,
    }))]
}

/// A manager of `sites` (`(id, fake)`), 2 jobs.
///
/// # Arguments
///
/// * `sites` - The sites and their fakes
fn manager(sites: &[(&str, &Arc<FakeSite>)]) -> SiteManager {
    let ids: Vec<&str> = sites.iter().map(|(id, _)| *id).collect();
    let fakes = sites
        .iter()
        .map(|(id, fake)| (format!("srv-{id}"), Arc::clone(fake)))
        .collect();
    SiteManager::with_transports(
        inventory(&ids),
        hints(),
        Box::new(Fakes(fakes)),
        NonZeroUsize::MIN.saturating_add(1),
    )
}

/// Every site of the inventory.
fn all() -> Targets {
    Targets {
        all_sites: true,
        ..Targets::default()
    }
}

#[tokio::test]
async fn an_unreachable_site_fails_its_preflight_and_the_others_are_planned() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let two = Arc::new(FakeSite::new(&[], unreachable()));
    let sites = manager(&[("one", &one), ("two", &two)]);
    let request = OperationRequest::Deactivate {
        plugins: named(&["akismet"]),
        no_load: false,
    };
    let batch = sites
        .plan(request, PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    assert!(batch.is_complete());
    assert_eq!(batch.sites().len(), 1);
    assert_eq!(batch.sites()[0].site, "one");
    assert_eq!(batch.failed().len(), 1);
    assert_eq!(batch.failed()[0].site, "two");
    assert_eq!(batch.failed()[0].error.code, Code::Timeout);
    // The plan read akismet's `Requires Plugins` before it was complete.
    assert_eq!(one.ops(), ["list", "requires akismet"]);
    // Applying it reports the failed site too: not ok.
    let bound = batch.bind(Vec::new()).unwrap();
    one.with(|state| state.probes.extend(probes(1)));
    let report = sites.apply(bound, &NullReporter).await;
    assert_eq!(report.sites.len(), 2);
    assert_eq!(result(&report.sites[0], "akismet"), (Outcome::Done, None));
    assert_eq!(report.sites[1].site, "two");
    assert_eq!(
        report.sites[1].error.as_ref().map(|e| e.code),
        Some(Code::Timeout)
    );
    assert!(!report.ok());
    assert_eq!(one.status("akismet"), "inactive");
}

#[tokio::test]
async fn a_failed_pending_read_drops_its_site_and_leaves_the_others_plans_unchanged() {
    let rows = [("akismet", "inactive")];
    for regular in [false, true] {
        // `two` needs a read that fails: `Requires Plugins`, or
        // `REGULAR_PLUGINS` (a must-use `akismet.php` may hide akismet).
        let one = Arc::new(FakeSite::new(&rows, probes(1)));
        let two_rows: &[(&str, &str)] = if regular {
            &[("akismet", "must-use")]
        } else {
            &rows
        };
        let two = Arc::new(FakeSite::new(two_rows, probes(1)));
        two.with(|state| {
            state.requires_fail = !regular;
            state.regular_fails = regular;
        });
        let sites = manager(&[("one", &one), ("two", &two)]);
        let batch = sites
            .plan(
                activate(&["akismet"]),
                PlanOptions::default(),
                &all(),
                &NullReporter,
            )
            .await
            .unwrap();
        assert!(batch.is_complete());
        let failed: Vec<(&str, Code)> = batch
            .failed()
            .iter()
            .map(|f| (f.site.as_str(), f.error.code))
            .collect();
        let code = if regular {
            Code::SshConnectionLost
        } else {
            Code::WpCommandFailed
        };
        assert_eq!(failed, [("two", code)], "regular: {regular}");
        // `one` alone plans the same.
        let alone = Arc::new(FakeSite::new(&rows, probes(1)));
        let only = manager(&[("one", &alone)]);
        let alone_plan = only
            .plan(
                activate(&["akismet"]),
                PlanOptions::default(),
                &all(),
                &NullReporter,
            )
            .await
            .unwrap();
        assert_eq!(batch.sites(), alone_plan.sites());
        assert_eq!(
            batch.sites()[0].items[0].disposition,
            crate::ops::model::Disposition::Act
        );
    }
}

#[tokio::test]
async fn a_regular_read_resolves_a_shadowed_plugin_before_planning_again() {
    let two = Arc::new(FakeSite::new(&[("akismet", "must-use")], probes(1)));
    let sites = manager(&[("two", &two)]);
    let batch = sites
        .plan(
            activate(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    assert!(batch.failed().is_empty());
    assert_eq!(two.ops(), ["list", "regular"]);
    // Only the must-use plugin, no regular one: never changed by apvm.
    let item = &batch.sites()[0].items[0];
    assert_eq!(
        item.disposition,
        crate::ops::model::Disposition::Blocked(crate::ops::model::BlockReason::Unmanaged(
            crate::wp::PluginStatus::MustUse
        ))
    );
}

#[tokio::test]
async fn apply_reports_every_site_and_a_failed_probe_blocks_its_items() {
    let rows = [("akismet", "inactive"), ("backwpup", "active")];
    let one = Arc::new(FakeSite::new(&rows, probes(1)));
    let two = Arc::new(FakeSite::new(&rows, probes(1)));
    let three = Arc::new(FakeSite::new(&rows, probes(1)));
    let sites = manager(&[("one", &one), ("two", &two), ("three", &three)]);
    let request = activate(&["akismet"]);
    let batch = sites
        .plan(request, PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    let planned: Vec<String> = batch.sites().iter().map(|s| s.site.clone()).collect();
    assert_eq!(planned.len(), 3, "{:?}", batch.failed());
    // `one` is probed again; `two` cannot be; `three` changed since: drift.
    one.with(|state| state.probes.extend(probes(1)));
    two.with(|state| state.probes.extend(unreachable()));
    three.with(|state| {
        state.probes.extend(probes(1));
        state.plugins[0].1 = "active".into();
    });
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    let ids: Vec<&str> = report.sites.iter().map(|s| s.site.as_str()).collect();
    // Plan order, the site that failed at apply in its place.
    assert_eq!(ids, planned);
    let by_id = |id: &str| report.sites.iter().find(|s| s.site == id).unwrap();
    assert_eq!(result(by_id("one"), "akismet"), (Outcome::Done, None));
    let two_report = by_id("two");
    assert_eq!(
        two_report.error.as_ref().map(|e| e.code),
        Some(Code::Timeout)
    );
    assert_eq!(
        result(two_report, "akismet"),
        (Outcome::Blocked, Some(Code::Timeout))
    );
    assert_eq!(
        result(by_id("three"), "akismet"),
        (Outcome::Blocked, Some(Code::StateDrifted))
    );
    assert!(!report.ok());
    assert!(!report.files_changed());
    assert_eq!(item(by_id("one"), "akismet").outcome, Outcome::Done);
    assert_eq!(one.status("akismet"), "active");
}

#[tokio::test]
async fn sites_without_steps_are_not_contacted_at_apply() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let batch = sites
        .plan(
            activate(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    let before = one.ops();
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    assert_eq!(result(&report.sites[0], "akismet"), (Outcome::NoOp, None));
    assert!(report.ok());
    assert_eq!(one.ops(), before, "no command at apply");
}

#[tokio::test]
async fn a_lone_ownership_check_is_planned_and_run_as_the_site_policy_says() {
    // P6.3: `apvm wp ownership` is no longer blocked as unavailable.
    let check = || OperationRequest::Ownership {
        plugins: named(&["akismet"]),
        fix: false,
    };
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let batch = sites
        .plan(check(), PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    let site = &batch.sites()[0];
    assert_eq!(
        site.items[0].disposition,
        crate::ops::model::Disposition::Act
    );
    assert_eq!(site.steps.len(), 1);
    one.with(|state| state.probes.extend(probes(1)));
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    assert_eq!(result(&report.sites[0], "akismet"), (Outcome::Done, None));
    assert!(report.ok());
    assert_eq!(one.ops().last().map(String::as_str), Some("own check"));
}

/// Every event of a run.
#[derive(Default)]
struct Events(std::sync::Mutex<Vec<SiteEvent>>);

impl SiteReporter for Events {
    fn report(&self, event: &SiteEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

impl Events {
    /// The commands reported, in order.
    fn commands(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                SiteEvent::Command { command, .. } => Some(command.command.clone()),
                _ => None,
            })
            .collect()
    }

    /// The retries reported: `(code, attempt)`.
    fn retries(&self) -> Vec<(Code, u32)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                SiteEvent::SiteRetrying { code, attempt, .. } => Some((*code, *attempt)),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test]
async fn every_preflight_command_is_reported_probe_and_pending_reads_included() {
    let probe_steps = happy(&Host::deploy()).len();
    for (rows, read) in [
        ([("akismet", "inactive")], "wp plugin get akismet"),
        ([("akismet", "must-use")], "wp eval REGULAR_PLUGINS"),
    ] {
        let one = Arc::new(FakeSite::new(&rows, probes(1)));
        let sites = manager(&[("one", &one)]);
        let events = Events::default();
        sites
            .plan(
                activate(&["akismet"]),
                PlanOptions::default(),
                &all(),
                &events,
            )
            .await
            .unwrap();
        let mut want = vec!["probe".to_string(); probe_steps];
        want.extend(["wp plugin list".to_string(), read.to_string()]);
        assert_eq!(events.commands(), want);
    }
    // A probe that cannot connect is reported with its exit.
    let two = Arc::new(FakeSite::new(&[], Vec::new()));
    two.with(|state| {
        state.probes.push_back(Reply::status(
            255,
            "",
            "ssh: connect to host x port 22: Connection refused\r\n",
        ))
    });
    let sites = manager(&[("two", &two)]);
    let events = Events::default();
    let batch = sites
        .plan(
            activate(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &events,
        )
        .await
        .unwrap();
    assert_eq!(batch.failed().len(), 1);
    let exits: Vec<crate::remote::Exit> = events
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            SiteEvent::Command { command, .. } => Some(command.exit),
            _ => None,
        })
        .collect();
    assert_eq!(exits, [crate::remote::Exit::TransportFailed]);
}

#[tokio::test(start_paused = true)]
async fn pending_reads_are_tried_again_after_a_lost_connection() {
    for (rows, op) in [
        ([("akismet", "inactive")], "requires akismet"),
        ([("akismet", "must-use")], "regular"),
    ] {
        let one = Arc::new(FakeSite::new(&rows, probes(1)));
        one.with(|state| state.pending_lost = 1);
        let sites = manager(&[("one", &one)]).with_read_retries(Retries::READS);
        let events = Events::default();
        let batch = sites
            .plan(
                activate(&["akismet"]),
                PlanOptions::default(),
                &all(),
                &events,
            )
            .await
            .unwrap();
        assert!(batch.failed().is_empty(), "{:?}", batch.failed());
        assert!(batch.is_complete());
        assert_eq!(one.ops(), ["list", op, op]);
        assert_eq!(events.retries(), [(Code::SshConnectionLost, 2)]);
    }
    // Never more than the retries allow: then the site fails.
    let one = Arc::new(FakeSite::new(&[("akismet", "inactive")], probes(1)));
    one.with(|state| state.pending_lost = 3);
    let sites = manager(&[("one", &one)]).with_read_retries(Retries::READS);
    let batch = sites
        .plan(
            activate(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    assert_eq!(batch.failed()[0].error.code, Code::SshConnectionLost);
    assert_eq!(one.ops().len(), 1 + 3, "{:?}", one.ops());
}

#[tokio::test]
async fn bad_targets_and_requests_are_errors() {
    let one = Arc::new(FakeSite::new(&[], Vec::new()));
    let sites = manager(&[("one", &one)]);
    let targets = Targets {
        sites: vec!["nope".into()],
        ..Targets::default()
    };
    let error = sites
        .plan(
            activate(&["akismet"]),
            PlanOptions::default(),
            &targets,
            &NullReporter,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    let error = sites
        .plan(activate(&[]), PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert!(one.ops().is_empty());
}

#[test]
fn plan_and_apply_futures_are_send() {
    fn send<T: Send>(_: &T) {}
    let sites = manager(&[]);
    let targets = all();
    let plan = sites.plan(
        activate(&["a"]),
        PlanOptions::default(),
        &targets,
        &NullReporter,
    );
    send(&plan);
    drop(plan);
    let bound = crate::ops::plan::plan(activate(&["a"]), PlanOptions::default(), &hints(), &[])
        .unwrap()
        .bind(Vec::new())
        .unwrap();
    let apply = sites.apply(bound, &NullReporter);
    send(&apply);
    let _ = format!("{sites:?}");
}

/// `n` happy multisite probes in a row.
///
/// # Arguments
///
/// * `n` - How many
fn multisite_probes(n: usize) -> Vec<Reply> {
    (0..n)
        .flat_map(|_| happy_multisite(&Host::deploy()))
        .collect()
}

#[tokio::test]
async fn multisite_reads_are_made_only_behind_the_open_gate() {
    let uninstall = || OperationRequest::Uninstall {
        plugins: named(&["akismet"]),
    };
    let fake = || {
        let fake = Arc::new(FakeSite::new(
            &[("akismet", "inactive")],
            multisite_probes(1),
        ));
        fake.with(|state| state.subsites = vec![(2, vec!["akismet".into()])]);
        fake
    };
    // Closed (until P10.2): blocked, nothing more read.
    let closed = fake();
    let batch = manager(&[("one", &closed)])
        .plan(uninstall(), PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    assert_eq!(closed.ops(), ["list"]);
    assert_eq!(
        batch.sites()[0].items[0].disposition,
        crate::ops::model::Disposition::Blocked(
            crate::ops::model::BlockReason::MultisiteUnsupported
        )
    );
    // Open: the network is read, site 2 deactivated before the uninstall.
    let open = fake();
    let sites = manager(&[("one", &open)]).with_multisite_mutations();
    let batch = sites
        .plan(uninstall(), PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    assert_eq!(open.ops(), ["list", "subsites"]);
    // Apply probes again.
    open.with(|state| state.probes.extend(multisite_probes(1)));
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    assert_eq!(result(&report.sites[0], "akismet"), (Outcome::Done, None));
    assert_eq!(open.status("akismet"), "absent");
    assert!(open.ops().contains(&"deactivate@2 akismet".to_string()));
    open.with(|state| assert_eq!(state.subsites, [(2, Vec::<String>::new())]));
}

#[tokio::test]
async fn a_network_only_plugin_is_read_and_planned_network_wide() {
    let two = Arc::new(FakeSite::new(
        &[("akismet", "inactive")],
        multisite_probes(1),
    ));
    two.with(|state| state.network_only = vec!["akismet".into()]);
    let batch = manager(&[("two", &two)])
        .with_multisite_mutations()
        .plan(
            activate(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    assert!(batch.is_complete() && batch.failed().is_empty());
    assert_eq!(two.ops(), ["list", "requires akismet", "headers"]);
    let step = &batch.sites()[0].steps[0];
    assert_eq!(
        step.verify,
        crate::ops::model::Verify::Active(crate::wp::ActivationScope::Network)
    );
}

#[tokio::test]
async fn a_failed_network_read_fails_its_site() {
    let two = Arc::new(FakeSite::new(
        &[("akismet", "inactive")],
        multisite_probes(1),
    ));
    two.with(|state| state.subsite_reads_fail = 1);
    let batch = manager(&[("two", &two)])
        .with_multisite_mutations()
        .plan(
            OperationRequest::Uninstall {
                plugins: named(&["akismet"]),
            },
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    assert!(batch.sites().is_empty());
    let failed: Vec<(&str, Code)> = batch
        .failed()
        .iter()
        .map(|f| (f.site.as_str(), f.error.code))
        .collect();
    assert_eq!(failed, [("two", Code::SshConnectionLost)]);
}

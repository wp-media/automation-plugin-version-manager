//! [`SiteManager`] over fake sites: preflight failures, the planning loop
//! with its pending reads, and applying across sites with honest reports.

use std::sync::{Arc, Mutex};

use super::*;
use crate::error::Error;
use crate::inventory::{Server, Site};
use crate::ops::apply::tests::{FakeSite, activate, hints, item, named, result};
use crate::ops::lock::LockWarning;
use crate::ops::report::{Outcome, SiteWarning};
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
pub(super) fn probes(probes: usize) -> Vec<Reply> {
    (0..probes).flat_map(|_| happy(&Host::deploy())).collect()
}

/// A failed probe: the connection cannot be made.
pub(super) fn unreachable() -> Vec<Reply> {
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
pub(super) fn manager(sites: &[(&str, &Arc<FakeSite>)]) -> SiteManager {
    let ids: Vec<&str> = sites.iter().map(|(id, _)| *id).collect();
    manager_of(inventory(&ids), sites)
}

/// A manager of `inventory` whose sites' servers are the fakes of `sites`
/// (`(id, fake)`, server `srv-<id>`), 2 jobs.
///
/// # Arguments
///
/// * `inventory` - The inventory ([`inventory`]'s layout)
/// * `sites` - The sites and their fakes
fn manager_of(inventory: Inventory, sites: &[(&str, &Arc<FakeSite>)]) -> SiteManager {
    let fakes = sites
        .iter()
        .map(|(id, fake)| (format!("srv-{id}"), Arc::clone(fake)))
        .collect();
    SiteManager::with_transports(
        inventory,
        hints(),
        Box::new(Fakes(fakes)),
        NonZeroUsize::MIN.saturating_add(1),
    )
}

/// Every site of the inventory.
pub(super) fn all() -> Targets {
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
    // The plan names the WordPress user its probe found, for planned sites
    // only.
    assert!(matches!(batch.wp_user("one"), Some(PlanUser::User(user)) if user.id.get() == 1));
    assert_eq!(batch.wp_user("two"), None);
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
    // The user that acted, from the apply-time probe: also on a site whose
    // items stopped there (drift); none where the probe failed.
    let acted = |id: &str| by_id(id).wp_user.as_ref().map(|user| user.id.get());
    assert_eq!(
        (acted("one"), acted("two"), acted("three")),
        (Some(1), None, Some(1))
    );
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
    assert_eq!(report.sites[0].wp_user, None, "not probed at apply");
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

#[tokio::test]
async fn an_ownership_check_on_a_site_whose_policy_is_off_is_skipped_unlocked() {
    let check = OperationRequest::Ownership {
        plugins: named(&["akismet"]),
        fix: true,
    };
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let off = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let mut inventory = inventory(&["one", "off"]);
    let mut site = Site::new("off", "srv-off", "/var/www/single");
    site.url = Some("http://single.test".into());
    site.ownership = Some(OwnershipPolicy::Off);
    inventory.remove_site("off").unwrap();
    inventory.add_site(site).unwrap();
    let sites = manager_of(inventory, &[("one", &one), ("off", &off)]);
    let batch = sites
        .plan(check, PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    let planned = |id: &str| batch.sites().iter().find(|s| s.site == id).unwrap();
    assert_eq!(
        planned("off").items[0].disposition,
        crate::ops::model::Disposition::Skipped(crate::ops::model::SkipReason::OwnershipOff)
    );
    assert!(planned("off").steps.is_empty());
    assert_eq!(planned("one").steps.len(), 1, "other sites still check");
    one.with(|state| state.probes.extend(probes(1)));
    let before = off.ops();
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    let by_id = |id: &str| report.sites.iter().find(|s| s.site == id).unwrap();
    let skipped = item(by_id("off"), "akismet");
    assert_eq!((skipped.outcome, skipped.code), (Outcome::Skipped, None));
    assert_eq!(
        skipped.message.as_deref(),
        Some("not checked: the site's ownership policy is off")
    );
    assert!(skipped.warnings.is_empty(), "{skipped:?}");
    // Not contacted at apply: no probe, no lock.
    assert_eq!(off.ops(), before);
    assert_eq!(result(by_id("one"), "akismet"), (Outcome::Done, None));
    assert!(report.ok());
}

/// `uninstall` of `names`.
fn uninstall_of(names: &[&str]) -> OperationRequest {
    OperationRequest::Uninstall {
        plugins: named(names),
    }
}

#[tokio::test]
async fn a_foreign_owner_blocks_a_removal_at_plan_time_so_nothing_runs() {
    // An active plugin owned by another account: the owner pre-check (one
    // listing, at plan time) blocks the uninstall, so it is never
    // deactivated for a removal that would fail.
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    one.with(|state| {
        state.own = vec![Reply::Steps(vec![crate::remote::fake::FakeStep::ok(
            "/var/www/single/wp-content/plugins/akismet\n1\n",
        )])]
        .into();
    });
    let sites = manager(&[("one", &one)]);
    let batch = sites
        .plan(
            uninstall_of(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    assert!(batch.is_complete() && batch.failed().is_empty());
    assert_eq!(one.ops(), ["list", "requires akismet", "own check"]);
    let scripts = one.scripts();
    let script = scripts.last().unwrap();
    assert_eq!(script.matches("' sh owner '").count(), 1, "{script}");
    assert_eq!(script.matches("' sh group '").count(), 0, "{script}");
    let site = &batch.sites()[0];
    let crate::ops::model::Disposition::Blocked(reason) = &site.items[0].disposition else {
        panic!("{:?}", site.items[0].disposition);
    };
    assert_eq!(reason.code(), Code::OwnershipUnfixable);
    let message = reason.to_string();
    for part in [
        "1 entries not owned by uid ",
        "l=$(find ",
        "-links +1 -print) && test -z \"$l\" && chown -R -P -h -- ",
        "found before any step ran, so nothing was changed",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert!(site.steps.is_empty());
    // Applying sends nothing to the site: the plugin stays active.
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    assert_eq!(
        result(&report.sites[0], "akismet"),
        (Outcome::Blocked, Some(Code::OwnershipUnfixable))
    );
    assert_eq!(one.ops(), ["list", "requires akismet", "own check"]);
    assert_eq!(one.status("akismet"), "active");
}

#[tokio::test]
async fn a_foreign_owner_blocks_a_reinstall_before_any_staging_or_step() {
    // A reinstall uninstalls first: the pre-check blocks it at plan time,
    // so the apply neither deactivates the plugin nor stages its package.
    let dir = tempfile::tempdir().unwrap();
    let package = crate::ops::install::tests::package(dir.path(), "akismet", "2.0");
    let request = OperationRequest::Install {
        sources: vec![crate::ops::model::PackageSource::zip(package)],
        policy: crate::ops::model::IfInstalled::Reinstall,
        activate: None,
        health_check: true,
    };
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    one.with(|state| {
        state.own = vec![Reply::Steps(vec![crate::remote::fake::FakeStep::ok(
            "/var/www/single/wp-content/plugins/akismet\n1\n",
        )])]
        .into();
    });
    let sites = manager(&[("one", &one)]);
    let batch = sites
        .plan(request, PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    assert!(batch.is_complete() && batch.failed().is_empty());
    assert_eq!(one.ops().last().map(String::as_str), Some("own check"));
    let planned = one.ops();
    let site = &batch.sites()[0];
    let crate::ops::model::Disposition::Blocked(reason) = &site.items[0].disposition else {
        panic!("{:?}", site.items[0].disposition);
    };
    assert_eq!(reason.code(), Code::OwnershipUnfixable);
    assert!(site.steps.is_empty());
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    assert_eq!(
        result(&report.sites[0], "akismet"),
        (Outcome::Blocked, Some(Code::OwnershipUnfixable))
    );
    // Nothing at apply: no lock, no staging, no command.
    assert_eq!(one.ops(), planned);
    assert!(lock_ops(&one).is_empty(), "{:?}", lock_ops(&one));
    assert!(!report.files_changed());
    assert_eq!(one.status("akismet"), "active");
}

#[tokio::test]
async fn a_clear_owner_precheck_plans_the_removal_and_off_skips_it() {
    // Clear (the fake's empty listing): planned as usual; the check before
    // the removal still runs at apply.
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let batch = sites
        .plan(
            uninstall_of(&["akismet"]),
            PlanOptions::default(),
            &all(),
            &NullReporter,
        )
        .await
        .unwrap();
    assert_eq!(one.ops(), ["list", "requires akismet", "own check"]);
    assert_eq!(
        batch.sites()[0].items[0].disposition,
        crate::ops::model::Disposition::Act
    );
    // `ownership: off`: no pre-check is sent.
    let mut inventory = Inventory::new();
    inventory
        .add_server(Server::new("srv-one", "203.0.113.1"))
        .unwrap();
    let mut site = Site::new("one", "srv-one", "/var/www/single");
    site.url = Some("http://single.test".into());
    site.ownership = Some(crate::inventory::OwnershipPolicy::Off);
    inventory.add_site(site).unwrap();
    let off = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let fakes = HashMap::from([("srv-one".to_string(), Arc::clone(&off))]);
    let batch = SiteManager::with_transports(
        inventory,
        hints(),
        Box::new(Fakes(fakes)),
        NonZeroUsize::MIN,
    )
    .plan(
        uninstall_of(&["akismet"]),
        PlanOptions::default(),
        &all(),
        &NullReporter,
    )
    .await
    .unwrap();
    assert_eq!(off.ops(), ["list", "requires akismet"]);
    assert!(batch.is_complete());
    assert_eq!(
        batch.sites()[0].items[0].disposition,
        crate::ops::model::Disposition::Act
    );
}

/// Every event of a run.
#[derive(Default)]
pub(super) struct Events(pub(super) std::sync::Mutex<Vec<SiteEvent>>);

impl SiteReporter for Events {
    fn report(&self, event: &SiteEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

impl Events {
    /// The commands reported, in order.
    pub(super) fn commands(&self) -> Vec<String> {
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
    pub(super) fn retries(&self) -> Vec<(Code, u32)> {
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
async fn bad_targets_and_requests_are_errors_before_any_site_is_contacted() {
    let one = Arc::new(FakeSite::new(&[], probes(1)));
    let queued = probes(1).len();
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
    let project = OperationRequest::Deactivate {
        plugins: crate::ops::model::PluginSelection::Project("nope".into()),
        no_load: false,
    };
    let error = sites
        .plan(project, PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(error.problems()[0].location, "project");
    // Not even probed.
    assert_eq!(one.state.lock().unwrap().probes.len(), queued);
    assert!(one.ops().is_empty() && one.scripts().is_empty());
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
    // The removal's owner pre-check follows the network read.
    assert_eq!(open.ops(), ["list", "subsites", "own check"]);
    // Every read at once (a shadowed active plugin on the open network):
    // the regular list reveals the removal, whose requires, network and
    // owner reads follow in one pass; the plan completes.
    let shadowed = Arc::new(FakeSite::new(
        &[("akismet", "must-use"), ("akismet", "active")],
        multisite_probes(1),
    ));
    shadowed.with(|state| {
        state.shadowing = true;
        state.subsites = vec![(2, vec!["akismet".into()])];
    });
    let every = manager(&[("one", &shadowed)])
        .with_multisite_mutations()
        .plan(uninstall(), PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    assert!(every.is_complete() && every.failed().is_empty());
    assert_eq!(
        shadowed.ops(),
        [
            "list",
            "regular",
            "requires akismet",
            "subsites",
            "own check"
        ]
    );
    assert_eq!(
        every.sites()[0].items[0].disposition,
        crate::ops::model::Disposition::Act
    );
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

/// Plan `request` on `fake` (site `one`), queue a probe for the apply,
/// edit the fake, and apply with `manager`, recording every event.
///
/// # Arguments
///
/// * `sites` - The manager of `one`
/// * `fake` - Its fake site
/// * `request` - What to do
/// * `edit` - Changes before the apply (the lock's faults)
async fn apply_one(
    sites: &SiteManager,
    fake: &FakeSite,
    request: OperationRequest,
    edit: impl FnOnce(&mut crate::ops::apply::tests::FakeState),
) -> (Report, Vec<SiteEvent>) {
    let batch = sites
        .plan(request, PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap();
    fake.with(|state| {
        state.probes.extend(probes(1));
        edit(state);
    });
    let events = Mutex::new(Vec::new());
    let reporter = crate::progress::ClosureReporter::new(|event: &SiteEvent| {
        events.lock().unwrap().push(event.clone());
    });
    let report = sites
        .apply(batch.bind(Vec::new()).unwrap(), &reporter)
        .await;
    (report, events.into_inner().unwrap())
}

/// The lock commands `fake` answered.
///
/// # Arguments
///
/// * `fake` - The fake site
fn lock_ops(fake: &FakeSite) -> Vec<String> {
    fake.state.lock().unwrap().lock.ops.clone()
}

/// The warnings events reported for site `one`.
///
/// # Arguments
///
/// * `events` - Every event
fn warned(events: &[SiteEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            SiteEvent::SiteWarning { site, message } if site == "one" => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// Deactivate `akismet`.
fn deactivate() -> OperationRequest {
    OperationRequest::Deactivate {
        plugins: named(&["akismet"]),
        no_load: false,
    }
}

#[tokio::test]
async fn the_lock_is_taken_before_the_steps_and_released_after() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, events) = apply_one(&sites, &one, deactivate(), |_| {}).await;
    assert!(report.ok(), "{report:?}");
    assert!(report.sites[0].warnings.is_empty());
    assert_eq!(lock_ops(&one), ["take", "release"]);
    assert_eq!(one.state.lock().unwrap().lock.held, None);
    // Each lock call is reported as a command, the take before any step.
    let labels: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            SiteEvent::Command { command, .. } if command.command != "probe" => {
                Some(command.command.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        labels,
        [
            "site lock",
            "wp plugin list",
            "wp plugin deactivate akismet",
            "wp plugin list",
            "site lock"
        ]
    );
}

#[tokio::test]
async fn a_lock_busy_past_the_wait_blocks_every_item_and_runs_nothing() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]).with_lock_wait(Duration::ZERO);
    let (report, events) = apply_one(&sites, &one, deactivate(), |state| {
        state.lock.busy = 1;
    })
    .await;
    let site = &report.sites[0];
    assert_eq!(site.error.as_ref().map(|e| e.code), Some(Code::SiteLocked));
    assert_eq!(
        result(site, "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    assert!(site.warnings.is_empty(), "the lock was never this run's");
    assert!(!report.ok());
    assert_eq!(lock_ops(&one), ["take"]);
    assert_eq!(
        one.ops(),
        ["list", "requires akismet"],
        "only the plan's reads ran"
    );
    assert_eq!(one.status("akismet"), "active");
    assert!(
        site.error
            .as_ref()
            .unwrap()
            .message
            .contains("held by 'other@host'"),
        "{site:?}"
    );
    assert!(warned(&events).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_busy_lock_is_waited_for_and_its_holder_shown() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, events) = apply_one(&sites, &one, deactivate(), |state| {
        state.lock.busy = 2;
    })
    .await;
    assert!(report.ok(), "{report:?}");
    assert_eq!(lock_ops(&one), ["take", "take", "take", "release"]);
    let waits: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            SiteEvent::SiteStep { step, .. } if step.starts_with("waiting") => Some(step.as_str()),
            _ => None,
        })
        .collect();
    // Shown once: the holder did not change.
    assert_eq!(
        waits,
        [
            "waiting for the site lock: held by 'other@host' (uid 33, pid 7, 'delete') since \
          '2026-11-30T10:00:00Z'"
        ]
    );
}

#[tokio::test]
async fn a_stale_lock_removed_and_a_failed_release_are_warnings() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, events) = apply_one(&sites, &one, deactivate(), |state| {
        state.lock.stale = true;
        state.lock.release_fails = true;
    })
    .await;
    assert!(report.ok(), "warnings never fail a site: {report:?}");
    let warnings = &report.sites[0].warnings;
    assert!(
        matches!(
            &warnings[..],
            [
                SiteWarning::Lock(LockWarning::StaleRemoved { .. }),
                SiteWarning::Lock(LockWarning::ReleaseFailed { .. })
            ]
        ),
        "{warnings:?}"
    );
    let messages: Vec<String> = warnings.iter().map(ToString::to_string).collect();
    assert_eq!(warned(&events), messages, "each warning is an event too");
    assert_eq!(one.status("akismet"), "inactive");
}

#[tokio::test]
async fn after_an_in_flight_command_the_lock_is_left_and_nothing_more_is_sent() {
    let rows = [("akismet", "active"), ("hello", "active")];
    let one = Arc::new(FakeSite::new(&rows, probes(1)));
    let sites = manager(&[("one", &one)]);
    let request = OperationRequest::Deactivate {
        plugins: named(&["akismet", "hello"]),
        no_load: false,
    };
    let (report, events) = apply_one(&sites, &one, request, |state| {
        state.faults.push(crate::ops::apply::tests::Fault::Lost {
            verb: "deactivate",
            slug: "akismet",
            applied: true,
            reads_fail: 0,
        });
    })
    .await;
    let site = &report.sites[0];
    // The lost command is done (re-read) but in flight: hello's step never
    // ran, and the lock was not released.
    assert_eq!(result(site, "akismet").0, Outcome::Done);
    assert_eq!(
        result(site, "hello"),
        (Outcome::Blocked, Some(Code::OutcomeUnknown))
    );
    assert_eq!(lock_ops(&one), ["take"]);
    assert!(one.state.lock().unwrap().lock.held.is_some());
    let [SiteWarning::Lock(LockWarning::LeftInFlight { command, .. })] = &site.warnings[..] else {
        panic!("{:?}", site.warnings);
    };
    assert_eq!(command, "'wp plugin deactivate akismet'");
    assert_eq!(warned(&events), [site.warnings[0].to_string()]);
    assert_eq!(one.status("hello"), "active");
}

#[tokio::test(start_paused = true)]
async fn a_long_run_refreshes_its_lock_and_stops_when_it_was_taken_over() {
    let rows = [("akismet", "active"), ("hello", "active")];
    let request = || OperationRequest::Deactivate {
        plugins: named(&["akismet", "hello"]),
        no_load: false,
    };
    // Each command takes 3 minutes: the lock is refreshed after each one
    // (before its verifying re-read), and released at the end.
    let one = Arc::new(FakeSite::new(&rows, probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, _) = apply_one(&sites, &one, request(), |state| {
        state.slow = Duration::from_secs(180);
    })
    .await;
    assert!(report.ok(), "{report:?}");
    assert_eq!(lock_ops(&one), ["take", "refresh", "refresh", "release"]);
    assert!(report.sites[0].warnings.is_empty());
    // Another run broke the lock during akismet's command: the refresh
    // sees its holder, akismet is still verified, hello is not attempted,
    // and the release leaves the other's lock.
    let one = Arc::new(FakeSite::new(&rows, probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, events) = apply_one(&sites, &one, request(), |state| {
        state.slow = Duration::from_secs(180);
        state.lock.stolen = true;
    })
    .await;
    let site = &report.sites[0];
    assert_eq!(result(site, "akismet").0, Outcome::Done);
    assert_eq!(
        result(site, "hello"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    let message = item(site, "hello").message.clone().unwrap();
    assert!(
        message.starts_with("not attempted: the site lock ")
            && message.contains("is no longer this run's: it is held by 'other@host'"),
        "{message}"
    );
    assert_eq!(one.status("hello"), "active");
    assert_eq!(lock_ops(&one), ["take", "refresh", "release"]);
    assert!(
        matches!(
            &site.warnings[..],
            [SiteWarning::Lock(LockWarning::Replaced {
                holder: Some(_),
                ..
            })]
        ),
        "{:?}",
        site.warnings
    );
    assert_eq!(warned(&events), [site.warnings[0].to_string()]);
    assert_eq!(
        one.state.lock().unwrap().lock.held.as_deref(),
        Some("0123456789abcdef0123456789abcdef"),
        "the other run's lock stays"
    );
}

#[tokio::test]
async fn a_take_that_loses_its_connection_may_leave_the_lock_and_stops_the_site() {
    let one = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, events) = apply_one(&sites, &one, deactivate(), |state| {
        state.lock.take_lost = true;
    })
    .await;
    let site = &report.sites[0];
    assert_eq!(
        site.error.as_ref().map(|e| e.code),
        Some(Code::SshConnectionLost)
    );
    assert_eq!(
        result(site, "akismet"),
        (Outcome::Blocked, Some(Code::SshConnectionLost))
    );
    assert!(
        matches!(
            &site.warnings[..],
            [SiteWarning::Lock(LockWarning::MayRemain { .. })]
        ),
        "{site:?}"
    );
    assert_eq!(warned(&events).len(), 1);
    assert_eq!(lock_ops(&one), ["take"], "no release, no steps");
    assert_eq!(
        one.ops(),
        ["list", "requires akismet"],
        "only the plan's reads ran"
    );
}

/// Plan a deactivation on sites `a` and `b` of server `srv` (paths
/// `/var/www/single` and `/srv/alias`, which the fake's probes find as one
/// install) and `c` of server `other`, with `b`'s `remote_tmp_dir` set to
/// `b_tmp`.
///
/// # Arguments
///
/// * `b_tmp` - Site `b`'s `remote_tmp_dir` (`None`: the default)
async fn plan_aliases(b_tmp: Option<&str>) -> BatchPlan<Unbound> {
    // Two sites on one server whose probes find the same plugins
    // directory, and one on another server.
    let mut inventory = Inventory::new();
    for server in ["srv", "other"] {
        inventory
            .add_server(Server::new(server, "203.0.113.1"))
            .unwrap();
    }
    for (id, server, path) in [
        ("a", "srv", "/var/www/single"),
        ("b", "srv", "/srv/alias"),
        ("c", "other", "/var/www/single"),
    ] {
        let mut site = Site::new(id, server, path);
        site.url = Some("http://single.test".into());
        if id == "b" {
            site.remote_tmp_dir = b_tmp.map(str::to_string);
        }
        inventory.add_site(site).unwrap();
    }
    // One fake answers both sites of `srv`, one at a time (1 job): each
    // probe, then its `plugin list`, queued in that order.
    let list = || {
        let rows = [("akismet".to_string(), "active".to_string())];
        Reply::ok(crate::ops::apply::tests::list_json(&rows, false))
    };
    let mut queue = probes(1);
    queue.push(list());
    queue.extend(probes(1));
    queue.push(list());
    let srv = Arc::new(FakeSite::new(&[("akismet", "active")], queue));
    let other = Arc::new(FakeSite::new(&[("akismet", "active")], probes(1)));
    let fakes = HashMap::from([("srv".to_string(), srv), ("other".to_string(), other)]);
    let sites = SiteManager::with_transports(
        inventory,
        hints(),
        Box::new(Fakes(fakes)),
        NonZeroUsize::MIN,
    );
    sites
        .plan(deactivate(), PlanOptions::default(), &all(), &NullReporter)
        .await
        .unwrap()
}

#[tokio::test]
async fn sites_of_one_install_sharing_a_lock_get_a_batch_warning() {
    let batch = plan_aliases(None).await;
    assert!(batch.failed().is_empty(), "{:?}", batch.failed());
    assert_eq!(batch.sites().len(), 3);
    assert_eq!(
        batch.warnings(),
        [PlanWarning::SameInstall {
            sites: vec!["a".into(), "b".into()],
            plugins_dir: "/var/www/single/wp-content/plugins".into(),
        }]
    );
}

#[tokio::test]
async fn sites_of_one_install_locking_it_in_different_places_are_not_planned() {
    let batch = plan_aliases(Some("/var/tmp")).await;
    let planned: Vec<&str> = batch
        .sites()
        .iter()
        .map(|site| site.site.as_str())
        .collect();
    assert_eq!(planned, ["c"]);
    assert!(batch.warnings().is_empty(), "{:?}", batch.warnings());
    let failed: Vec<(&str, Code)> = batch
        .failed()
        .iter()
        .map(|failure| (failure.site.as_str(), failure.error.code))
        .collect();
    assert_eq!(
        failed,
        [("a", Code::InvalidInput), ("b", Code::InvalidInput)]
    );
    assert_eq!(
        batch.failed()[0].error.message,
        "sites 'a', 'b' are one WordPress install (plugins directory \
         '/var/www/single/wp-content/plugins') but lock it in different places ('a': \
         '/tmp/apvm-lock-3b45ea6d50e5c651', 'b': '/var/tmp/apvm-lock-3b45ea6d50e5c651'), so \
         they could change it at the same time; give them the same remote_tmp_dir, or target \
         only one of them"
    );
}

#[test]
fn installs_group_by_server_and_plugins_dir_in_target_order() {
    let install = |site: &str, server: &str, dir: &str, lock: Option<&str>| Install {
        site: site.into(),
        server: server.into(),
        plugins_dir: dir.into(),
        lock: lock.map(str::to_string),
    };
    let installs = [
        install("z", "s", "/p", Some("/tmp/l")),
        install("x", "s", "/q", Some("/tmp/l")),
        install("y", "s", "/p", Some("/tmp/l")),
        install("w", "t", "/p", Some("/tmp/l")),
    ];
    let (warnings, failures) = check_installs(&installs, &[]);
    assert_eq!(
        warnings,
        [PlanWarning::SameInstall {
            sites: vec!["z".into(), "y".into()],
            plugins_dir: "/p".into(),
        }]
    );
    assert!(failures.is_empty());
    assert_eq!(
        check_installs(&installs[..2], &[]),
        (Vec::new(), Vec::new())
    );
    // Another lock path, or none, in a group: every site of it fails,
    // the others are untouched.
    for odd in [Some("/var/tmp/l"), None] {
        let mut installs = installs.to_vec();
        installs.push(install("v", "s", "/p", odd));
        let (warnings, failures) = check_installs(&installs, &[]);
        assert!(warnings.is_empty(), "{warnings:?}");
        let failed: Vec<&str> = failures.iter().map(|f| f.site.as_str()).collect();
        assert_eq!(failed, ["z", "y", "v"]);
        assert!(failures.iter().all(|f| f.error.code == Code::InvalidInput));
    }
    let lone = [install("z", "s", "/p", None), install("y", "s", "/p", None)];
    assert_eq!(
        check_installs(&lone, &[]).1.len(),
        2,
        "unknown locks are not shared"
    );
}

#[tokio::test]
async fn a_lock_is_read_then_removed_only_as_shown() {
    let one = Arc::new(FakeSite::new(&[], probes(1)));
    let sites = manager(&[("one", &one)]);
    assert_eq!(sites.lock_holder("one", &NullReporter).await.unwrap(), None);
    one.with(|state| {
        state.lock.held = Some("0123456789abcdef0123456789abcdef".into());
        state.probes.extend(probes(1));
    });
    let mut shown = crate::remote::lock::parse(crate::ops::apply::tests::OTHER_HOLDER.as_bytes())
        .unwrap()
        .current
        .unwrap();
    assert_eq!(
        sites.unlock("one", &shown, &NullReporter).await.unwrap(),
        crate::ops::lock::Removal::Removed
    );
    assert_eq!(one.state.lock().unwrap().lock.held, None);
    shown.token = None;
    one.with(|state| state.probes.extend(probes(1)));
    assert_eq!(
        sites.unlock("one", &shown, &NullReporter).await.unwrap(),
        crate::ops::lock::Removal::Absent
    );
    assert_eq!(lock_ops(&one), ["read", "release", "release"]);
    let error = sites.lock_holder("nope", &NullReporter).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
}

/// Install a zip of `akismet` 2.0 on site `one` (no plugins), `edit`
/// applied to the fake before the apply; the report, the events, the fake.
///
/// # Arguments
///
/// * `edit` - Faults before the apply
async fn install_one(
    edit: impl FnOnce(&mut crate::ops::apply::tests::FakeState),
) -> (Report, Vec<SiteEvent>, Arc<FakeSite>) {
    let dir = tempfile::tempdir().unwrap();
    let package = crate::ops::install::tests::package(dir.path(), "akismet", "2.0");
    let request = OperationRequest::Install {
        sources: vec![crate::ops::model::PackageSource::zip(package)],
        policy: crate::ops::model::IfInstalled::Fail,
        activate: None,
        health_check: true,
    };
    let one = Arc::new(FakeSite::new(&[], probes(1)));
    let sites = manager(&[("one", &one)]);
    let (report, events) = apply_one(&sites, &one, request, edit).await;
    (report, events, one)
}

/// The commands reported for site `one`, probes left out.
///
/// # Arguments
///
/// * `events` - Every event
fn command_labels(events: &[SiteEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            SiteEvent::Command { command, .. } if command.command != "probe" => {
                Some(command.command.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn disallow_file_mods_set_after_planning_blocks_the_install_at_apply() {
    use crate::wp::probe::tests::happy_disallowing_file_mods;
    for allow_file_mods in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let package = crate::ops::install::tests::package(dir.path(), "akismet", "2.0");
        let request = OperationRequest::Install {
            sources: vec![crate::ops::model::PackageSource::zip(package)],
            policy: crate::ops::model::IfInstalled::Fail,
            activate: None,
            health_check: true,
        };
        // Planned on a site without the constant: the install acts.
        let one = Arc::new(FakeSite::new(&[], probes(1)));
        let sites = manager(&[("one", &one)]);
        let options = PlanOptions { allow_file_mods };
        let batch = sites
            .plan(request, options, &all(), &NullReporter)
            .await
            .unwrap();
        assert!(batch.mutates());
        assert_eq!(batch.options(), options);
        // The apply's fresh probe finds it.
        one.with(|state| {
            state
                .probes
                .extend(happy_disallowing_file_mods(&Host::deploy()));
        });
        let report = sites
            .apply(batch.bind(Vec::new()).unwrap(), &NullReporter)
            .await;
        let site = &report.sites[0];
        let staged = one.ops().iter().any(|op| op.starts_with("stage "));
        if allow_file_mods {
            assert_eq!(result(site, "akismet"), (Outcome::Done, None));
            assert!(staged);
            continue;
        }
        assert_eq!(
            result(site, "akismet"),
            (Outcome::Blocked, Some(Code::FileModsDisallowed)),
            "{report:?}"
        );
        // Nothing staged, read or installed at apply (the one `list` is the
        // plan's); the lock was taken and released.
        assert_eq!(one.ops(), ["list"]);
        assert_eq!(lock_ops(&one), ["take", "release"]);
        assert!(!report.files_changed());
    }
}

#[tokio::test]
async fn an_install_is_planned_then_staged_run_and_cleaned_up_under_the_lock() {
    let (report, events, one) = install_one(|_| {}).await;
    assert!(report.ok(), "{report:?}");
    assert!(report.files_changed());
    assert_eq!(result(&report.sites[0], "akismet"), (Outcome::Done, None));
    assert_eq!(one.status("akismet"), "inactive");
    let install = format!(
        "wp plugin install {}/package-1.zip",
        crate::ops::apply::tests::STAGING_DIR
    );
    assert_eq!(
        command_labels(&events),
        [
            "site lock",
            "staging create",
            "staging space",
            "staging upload",
            "staging verify",
            "wp plugin list",
            install.as_str(),
            "wp plugin list",
            "find (ownership check of 'akismet')",
            "staging remove",
            "site lock"
        ]
    );
    assert_eq!(lock_ops(&one), ["take", "release"]);
}

#[tokio::test]
async fn every_failed_install_cleans_up_its_staging_then_releases_the_lock() {
    type Edit = fn(&mut crate::ops::apply::tests::FakeState);
    let cases: [(Edit, Outcome, Code, bool); 4] = [
        (
            |state| state.staging.create_fails = true,
            Outcome::Blocked,
            Code::StagingFailed,
            false,
        ),
        (
            |state| state.staging.corrupt = vec![1],
            Outcome::Blocked,
            Code::UploadCorrupted,
            true,
        ),
        (
            |state| {
                state.faults.push(crate::ops::apply::tests::Fault::Exit {
                    verb: "install",
                    slug: "akismet",
                    exit: 1,
                    stderr: "Error: Could not create directory.\n",
                    applied: false,
                });
            },
            Outcome::Failed,
            Code::WpCommandFailed,
            true,
        ),
        (
            |state| state.staging.installs_version = Some("9.9".into()),
            Outcome::Failed,
            Code::VerificationFailed,
            true,
        ),
    ];
    for (index, (edit, outcome, code, created)) in cases.into_iter().enumerate() {
        let (report, events, one) = install_one(edit).await;
        let site = &report.sites[0];
        assert_eq!(
            result(site, "akismet"),
            (outcome, Some(code)),
            "case {index}"
        );
        assert!(!report.ok());
        assert_eq!(lock_ops(&one), ["take", "release"], "case {index}");
        assert_eq!(one.state.lock().unwrap().lock.held, None);
        // A created directory is removed before the lock's release.
        let labels = command_labels(&events);
        let removed = one.ops().contains(&"stage remove".to_string());
        assert_eq!(removed, created, "case {index}: {:?}", one.ops());
        assert_eq!(labels.last().map(String::as_str), Some("site lock"));
        if created {
            assert_eq!(labels[labels.len() - 2], "staging remove", "case {index}");
        }
        assert!(
            site.warnings.is_empty(),
            "case {index}: {:?}",
            site.warnings
        );
    }
}

#[tokio::test]
async fn an_install_in_flight_leaves_the_lock_and_the_staging_directory() {
    let (report, events, one) = install_one(|state| {
        state.faults.push(crate::ops::apply::tests::Fault::Lost {
            verb: "install",
            slug: "akismet",
            applied: false,
            reads_fail: 0,
        });
    })
    .await;
    let site = &report.sites[0];
    assert_eq!(
        result(site, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    assert_eq!(lock_ops(&one), ["take"]);
    assert!(!one.ops().contains(&"stage remove".to_string()));
    let kinds: Vec<bool> = site
        .warnings
        .iter()
        .map(|w| matches!(w, SiteWarning::Staging(_)))
        .collect();
    // The staging directory's warning first (the executor's), then the
    // lock's.
    assert_eq!(kinds, [true, false], "{:?}", site.warnings);
    assert!(matches!(
        &site.warnings[1],
        SiteWarning::Lock(LockWarning::LeftInFlight { .. })
    ));
    let warnings: Vec<String> = site.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(warned(&events), warnings);
}

// ── variants of the plugins an install replaces (plan §6.9) ──────────────

/// Hints where `backwpup-pro`'s variants `pro-de` and `pro-en` are told
/// apart by a marker in `inc/License.php`, `backwpup` has one unmarked
/// variant and `akismet` none.
fn marked_hints() -> PluginHints {
    use crate::hints::{FamilyTraits, PluginHint, ProjectHints, VariantHint, VariantMarker};
    let marked = |name: &str, needle: &str| VariantHint {
        name: name.into(),
        marker: Some(VariantMarker {
            path: "inc/License.php".into(),
            needle: needle.into(),
        }),
    };
    let plugin = |slug: &str, variants: Vec<VariantHint>| PluginHint {
        slug: slug.into(),
        variants,
    };
    let free = VariantHint {
        name: "free".into(),
        marker: None,
    };
    PluginHints::new(vec![
        ProjectHints {
            name: "backwpup".into(),
            plugins: vec![
                plugin("backwpup", vec![free]),
                plugin(
                    "backwpup-pro",
                    vec![marked("pro-de", "x.de/"), marked("pro-en", "x.com/")],
                ),
            ],
            family: Some(FamilyTraits {
                conflicts_when_active: true,
                shared_data: true,
            }),
        },
        ProjectHints {
            name: "akismet".into(),
            plugins: vec![plugin("akismet", Vec::new())],
            family: None,
        },
    ])
    .unwrap()
}

/// A zip of `slug` at `version` in `dir`, with `inc/License.php` holding
/// `license` when given, inspected with [`marked_hints`].
///
/// # Arguments
///
/// * `dir` - Where
/// * `slug` - The plugin
/// * `version` - Its `Version` header
/// * `license` - The marker file's text, if any
fn marked_zip(
    dir: &std::path::Path,
    slug: &str,
    version: &str,
    license: Option<&str>,
) -> crate::PluginPackage {
    use std::io::Write;
    let options = zip::write::SimpleFileOptions::default();
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let main = format!("<?php\n/**\n * Plugin Name: {slug}\n * Version: {version}\n */\n");
    writer
        .start_file(format!("{slug}/{slug}.php"), options)
        .unwrap();
    writer.write_all(main.as_bytes()).unwrap();
    if let Some(license) = license {
        writer
            .start_file(format!("{slug}/inc/License.php"), options)
            .unwrap();
        writer.write_all(license.as_bytes()).unwrap();
    }
    let path = dir.join(format!("{slug}-{version}.zip"));
    std::fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();
    crate::PluginPackage::inspect(&path, &marked_hints()).unwrap()
}

/// Plan installing `packages` (`--force`) on site `one` with
/// [`marked_hints`], reads retried ([`Retries::READS`]).
///
/// # Arguments
///
/// * `one` - The site
/// * `packages` - The zips
/// * `events` - Receives the events
async fn plan_marked(
    one: &Arc<FakeSite>,
    packages: Vec<crate::PluginPackage>,
    events: &dyn SiteReporter,
) -> BatchPlan<Unbound> {
    let request = OperationRequest::Install {
        sources: packages
            .into_iter()
            .map(crate::ops::model::PackageSource::zip)
            .collect(),
        policy: crate::ops::model::IfInstalled::Replace,
        activate: None,
        health_check: true,
    };
    let fakes = Fakes([("srv-one".to_string(), Arc::clone(one))].into());
    SiteManager::with_transports(
        inventory(&["one"]),
        marked_hints(),
        Box::new(fakes),
        NonZeroUsize::MIN,
    )
    .with_read_retries(Retries::READS)
    .plan(request, PlanOptions::default(), &all(), events)
    .await
    .unwrap()
}

/// The `now` variant and notes of `slug`'s item on the only site.
///
/// # Arguments
///
/// * `batch` - The plan
/// * `slug` - The item's plugin
fn variant_and_notes(
    batch: &BatchPlan<Unbound>,
    slug: &str,
) -> (Option<SiteVariant>, Vec<crate::ops::model::PlanNote>) {
    let site = &batch.sites()[0];
    let item = site
        .items
        .iter()
        .find(|item| item.slug.as_str() == slug)
        .unwrap();
    let variant = match &item.now {
        crate::ops::model::Now::Installed(installed) => installed.variant.clone(),
        _ => None,
    };
    (variant, item.notes.clone())
}

#[tokio::test]
async fn an_install_reads_the_replaced_plugins_markers_and_notes_the_variant_change() {
    use crate::ops::model::PlanNote;
    use crate::remote::fake::FakeStep;
    let dir = tempfile::tempdir().unwrap();
    let en = marked_zip(dir.path(), "backwpup-pro", "5.7.7", Some("x.com/"));
    let one = Arc::new(FakeSite::new(&[("backwpup-pro", "active")], probes(1)));
    one.with(|state| {
        state.versions.insert("backwpup-pro".into(), "5.7.6".into());
        // pro-de's marker found, pro-en's absent.
        state.markers.push_back(Reply::Steps(vec![
            FakeStep::status(0, "", ""),
            FakeStep::status(3, "", ""),
        ]));
    });
    let events = Events::default();
    let batch = plan_marked(&one, vec![en], &events).await;
    assert!(batch.is_complete(), "{batch:?}");
    let (variant, notes) = variant_and_notes(&batch, "backwpup-pro");
    assert_eq!(variant, Some(SiteVariant::Known("pro-de".into())));
    assert!(
        notes.contains(&PlanNote::VariantReplaced {
            from: SiteVariant::Known("pro-de".into()),
            from_version: Some("5.7.6".into()),
            to: "pro-en".into(),
            to_version: Some("5.7.7".into()),
        }),
        "{notes:?}"
    );
    // One marker script (both checks), reported, after the plugin list.
    assert_eq!(one.ops(), ["list", "markers"]);
    let commands = events.commands();
    assert_eq!(
        commands.last().map(String::as_str),
        Some("grep -F -q (variant markers, 2 check(s))"),
        "{commands:?}"
    );
}

#[tokio::test]
async fn the_same_variant_has_no_note_and_unreadable_markers_are_unknown_with_a_warning() {
    use crate::remote::fake::FakeStep;
    let dir = tempfile::tempdir().unwrap();
    let en = marked_zip(dir.path(), "backwpup-pro", "5.7.7", Some("x.com/"));
    // pro-en on the site too: a plain replacement, no note.
    let one = Arc::new(FakeSite::new(&[("backwpup-pro", "inactive")], probes(1)));
    one.with(|state| {
        state.markers.push_back(Reply::Steps(vec![
            FakeStep::status(3, "", ""),
            FakeStep::status(0, "", ""),
        ]))
    });
    let batch = plan_marked(&one, vec![en.clone()], &NullReporter).await;
    let (variant, notes) = variant_and_notes(&batch, "backwpup-pro");
    assert_eq!(variant, Some(SiteVariant::Known("pro-en".into())));
    assert!(notes.is_empty(), "{notes:?}");
    // A check that cannot tell (a refused sudo): unknown, never a guess,
    // and the replacement is still noted (from an unknown variant).
    let two = Arc::new(FakeSite::new(&[("backwpup-pro", "inactive")], probes(1)));
    two.with(|state| {
        state.markers.push_back(Reply::Steps(vec![
            FakeStep::status(1, "", "sudo: a password is required\n"),
            FakeStep::status(3, "", ""),
        ]))
    });
    let events = Events::default();
    let batch = plan_marked(&two, vec![en], &events).await;
    let (variant, notes) = variant_and_notes(&batch, "backwpup-pro");
    assert_eq!(variant, Some(SiteVariant::Unknown));
    assert!(
        notes.iter().any(|note| matches!(
            note,
            crate::ops::model::PlanNote::VariantReplaced {
                from: SiteVariant::Unknown,
                ..
            }
        )),
        "{notes:?}"
    );
    let warnings: Vec<String> = (events.0.lock().unwrap().iter())
        .filter_map(|event| match event {
            SiteEvent::SiteWarning { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("cannot read the variant markers of 'backwpup-pro'"),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn markers_are_read_only_for_installed_plugins_with_markers_and_only_by_installs() {
    let dir = tempfile::tempdir().unwrap();
    let free = marked_zip(dir.path(), "backwpup", "5.0", None);
    let akismet = marked_zip(dir.path(), "akismet", "5.3", None);
    let pro = marked_zip(dir.path(), "backwpup-pro", "5.7.7", Some("x.com/"));
    // Installed, but no markers to read: the one unmarked variant is the
    // variant (no round trip); akismet has none; pro is not installed.
    let one = Arc::new(FakeSite::new(
        &[("backwpup", "inactive"), ("akismet", "inactive")],
        probes(1),
    ));
    let batch = plan_marked(&one, vec![free, akismet, pro], &NullReporter).await;
    assert_eq!(
        variant_and_notes(&batch, "backwpup").0,
        Some(SiteVariant::Known("free".into()))
    );
    assert_eq!(variant_and_notes(&batch, "akismet").0, None);
    assert_eq!(variant_and_notes(&batch, "backwpup-pro").0, None);
    assert_eq!(one.ops(), ["list"], "no marker script");
    // Another operation never reads them.
    let two = Arc::new(FakeSite::new(&[("backwpup-pro", "inactive")], probes(1)));
    let fakes = Fakes([("srv-two".to_string(), Arc::clone(&two))].into());
    let batch = SiteManager::with_transports(
        inventory(&["two"]),
        marked_hints(),
        Box::new(fakes),
        NonZeroUsize::MIN,
    )
    .plan(
        crate::ops::model::OperationRequest::Deactivate {
            plugins: crate::ops::model::PluginSelection::Slugs(vec![
                Slug::new("backwpup-pro").unwrap(),
            ]),
            no_load: false,
        },
        PlanOptions::default(),
        &all(),
        &NullReporter,
    )
    .await
    .unwrap();
    assert!(batch.is_complete());
    assert!(
        !two.ops().contains(&"markers".to_string()),
        "{:?}",
        two.ops()
    );
}

#[tokio::test(start_paused = true)]
async fn a_marker_read_that_loses_its_connection_is_retried_then_fails_the_site() {
    let dir = tempfile::tempdir().unwrap();
    let en = marked_zip(dir.path(), "backwpup-pro", "5.7.7", Some("x.com/"));
    let lost = || Reply::status(255, "", "Connection to x closed by remote host.\r\n");
    // Lost once: tried again, then read.
    let one = Arc::new(FakeSite::new(&[("backwpup-pro", "active")], probes(1)));
    one.with(|state| state.markers.push_back(lost()));
    let events = Events::default();
    let batch = plan_marked(&one, vec![en.clone()], &events).await;
    assert!(batch.failed().is_empty(), "{:?}", batch.failed());
    assert_eq!(one.ops(), ["list", "markers", "markers"]);
    assert_eq!(events.retries(), [(Code::SshConnectionLost, 2)]);
    // Lost every time: the site fails its preflight, never planned on a
    // guessed variant.
    let two = Arc::new(FakeSite::new(&[("backwpup-pro", "active")], probes(1)));
    two.with(|state| state.markers.extend([lost(), lost(), lost()]));
    let batch = plan_marked(&two, vec![en], &NullReporter).await;
    assert_eq!(batch.failed()[0].error.code, Code::SshConnectionLost);
    assert!(batch.sites().is_empty());
    assert_eq!(two.ops(), ["list", "markers", "markers", "markers"]);
}

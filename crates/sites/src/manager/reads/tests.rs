//! [`SiteManager::probe`] and [`SiteManager::list`] over fake sites: one
//! result per site in inventory order, failures kept per site, retries only
//! for the list, bad targets reaching nothing.

use std::sync::Arc;

use super::super::tests::{Events, all, manager, probes, unreachable};
use crate::error::Code;
use crate::inventory::Targets;
use crate::ops::apply::tests::FakeSite;
use crate::ops::list::ListFilter;
use crate::ops::runner::Retries;
use crate::progress::{NullReporter, SiteEvent};
use crate::remote::fake::Reply;
use crate::wp::probe::tests::{Host, happy};

/// A probe reply of a connection ssh dropped (exit 255 once the call
/// started: `ssh_connection_lost`, a retryable code).
fn refused() -> Reply {
    Reply::status(
        255,
        "",
        "ssh: connect to host x port 22: Connection refused\r\n",
    )
}

#[tokio::test]
async fn probe_reports_every_site_in_order_and_a_failure_alone() {
    let one = Arc::new(FakeSite::new(&[], probes(1)));
    let two = Arc::new(FakeSite::new(&[], unreachable()));
    let sites = manager(&[("one", &one), ("two", &two)]);
    let events = Events::default();
    let report = sites.probe(&all(), &events).await.unwrap();
    assert!(!report.ok());
    let ids: Vec<&str> = report.sites.iter().map(|s| s.site.as_str()).collect();
    assert_eq!(ids, ["one", "two"]);
    let probe = report.sites[0].outcome.as_ref().unwrap();
    assert_eq!(probe.site_id, "one");
    assert_eq!(
        report.sites[1].outcome.as_ref().unwrap_err().code(),
        Code::Timeout
    );
    // The probe reads nothing else, and every probe script is reported.
    assert!(one.ops().is_empty(), "{:?}", one.ops());
    let steps = happy(&Host::deploy()).len();
    let commands = events.commands();
    // `two`'s call never started: no command to report.
    assert_eq!(commands.iter().filter(|c| *c == "probe").count(), steps);
    let probing = events.0.lock().unwrap().iter().any(|event| {
        matches!(event, SiteEvent::SiteStep { site, step } if site == "one" && step == "probing")
    });
    assert!(probing);
}

#[tokio::test(start_paused = true)]
async fn probe_is_never_retried_and_list_retries_connection_failures() {
    let one = Arc::new(FakeSite::new(&[], vec![refused(), refused(), refused()]));
    let sites = manager(&[("one", &one)]).with_read_retries(Retries::READS);
    let events = Events::default();
    let report = sites.probe(&all(), &events).await.unwrap();
    assert_eq!(report.sites[0].attempts, 1);
    assert_eq!(
        report.sites[0].outcome.as_ref().unwrap_err().code(),
        Code::SshConnectionLost
    );
    assert!(events.retries().is_empty());
    // The two replies left feed the list's first two attempts; the third
    // finds none (a fake site with no reply left fails too).
    let report = sites
        .list(&all(), &ListFilter::new(), &events)
        .await
        .unwrap();
    assert_eq!(report.sites[0].attempts, 3);
    assert_eq!(
        events.retries(),
        [(Code::SshConnectionLost, 2), (Code::SshConnectionLost, 3)]
    );
}

#[tokio::test]
async fn list_shows_each_sites_plugins_filtered_and_keeps_failures_per_site() {
    let one = Arc::new(FakeSite::new(
        &[("akismet", "active"), ("hello", "inactive")],
        probes(1),
    ));
    let two = Arc::new(FakeSite::new(&[], unreachable()));
    let sites = manager(&[("one", &one), ("two", &two)]);
    let report = sites
        .list(&all(), &ListFilter::new(), &NullReporter)
        .await
        .unwrap();
    assert!(!report.ok());
    let listing = report.sites[0].outcome.as_ref().unwrap();
    let names: Vec<&str> = listing.plugins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["akismet", "hello"]);
    assert!(listing.plugins.iter().all(|p| p.variant.is_none()));
    assert_eq!(report.sites[1].site, "two");
    assert!(report.sites[1].outcome.is_err());
    let only = Targets {
        sites: vec!["one".into()],
        ..Targets::default()
    };
    one.with(|state| state.probes.extend(probes(1)));
    let filter = ListFilter::new().with_slugs([crate::wp::Slug::new("hello").unwrap()]);
    let report = sites.list(&only, &filter, &NullReporter).await.unwrap();
    assert!(report.ok());
    let listing = report.sites[0].outcome.as_ref().unwrap();
    let names: Vec<&str> = listing.plugins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["hello"]);
}

#[tokio::test]
async fn bad_targets_reach_nothing() {
    let one = Arc::new(FakeSite::new(&[], probes(1)));
    let sites = manager(&[("one", &one)]);
    let targets = Targets {
        sites: vec!["nope".into()],
        ..Targets::default()
    };
    let error = sites.probe(&targets, &NullReporter).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    let error = sites
        .list(&Targets::default(), &ListFilter::new(), &NullReporter)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert!(one.ops().is_empty());
    assert_eq!(one.state.lock().unwrap().probes.len(), probes(1).len());
    // Left unused on purpose: the fake fails a test that leaves any.
    one.with(|state| state.probes.clear());
}

#[test]
fn probe_and_list_futures_are_send() {
    fn send<T: Send>(_: &T) {}
    let sites = manager(&[]);
    let targets = all();
    let filter = ListFilter::new();
    send(&sites.probe(&targets, &NullReporter));
    send(&sites.list(&targets, &filter, &NullReporter));
}

//! Plans applied end to end through the real SSH transport, real shells,
//! `fake-sudo` and `fake-wp` (plan §12, Unix only; the probe's
//! [`Lab`]): [`SiteManager::plan`] then [`SiteManager::apply`], with
//! `fake-wp` keeping the site's plugins in a state file.

use crate::ops::apply::tests::{activate, hints, named, result};
use crate::ops::model::{OperationRequest, PlanOptions};
use crate::ops::report::{Outcome, Report};
use crate::progress::NullReporter;
use crate::wp::probe::hermetic::{Lab, whoami};
use crate::{Code, SessionOptions, SiteManager, Targets};

/// A lab whose site has `plugins` (`SLUG STATUS` lines), sudo allowed.
///
/// # Arguments
///
/// * `plugins` - fake-wp's `plugins` file
fn lab(plugins: &str) -> Option<Lab> {
    let lab = Lab::new()?;
    lab.sudo_policy(&[&format!("allow {}:*", whoami())]);
    std::fs::write(lab.root.join(".fake-wp/plugins"), plugins).unwrap();
    Some(lab)
}

/// fake-wp's `plugins` file now.
///
/// # Arguments
///
/// * `lab` - The lab
fn plugins(lab: &Lab) -> String {
    std::fs::read_to_string(lab.root.join(".fake-wp/plugins")).unwrap()
}

/// Plan, bind and apply `request` on the lab's site.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `request` - What to do
async fn run(lab: &Lab, request: OperationRequest) -> Report {
    let manager = SiteManager::new(
        lab.inventory(|_| {}),
        hints(),
        SessionOptions::new(lab.ssh_options()),
    );
    let targets = Targets {
        all_sites: true,
        ..Targets::default()
    };
    let plan = manager
        .plan(request, PlanOptions::default(), &targets, &NullReporter)
        .await
        .unwrap();
    assert!(plan.failed().is_empty(), "{:?}", plan.failed());
    manager
        .apply(plan.bind(Vec::new()).unwrap(), &NullReporter)
        .await
}

/// fake-wp's log as `(first two arguments, user)` per call.
///
/// # Arguments
///
/// * `lab` - The lab
fn calls(lab: &Lab) -> Vec<(String, String)> {
    lab.wp_log()
        .split("end\n")
        .filter(|call| !call.trim().is_empty())
        .map(|call| {
            let args: Vec<&str> = call
                .lines()
                .filter_map(|line| line.strip_prefix("arg: "))
                .take(2)
                .collect();
            let user = call
                .lines()
                .find_map(|line| line.strip_prefix("user: "))
                .unwrap_or_default();
            (args.join(" "), user.to_string())
        })
        .collect()
}

#[tokio::test]
async fn a_switch_runs_end_to_end_as_the_wordpress_user() {
    let Some(lab) = lab("backwpup active\nbackwpup-pro inactive\n") else {
        return;
    };
    let report = run(&lab, activate(&["backwpup-pro"])).await;
    assert!(report.ok(), "{report:?}");
    assert_eq!(
        result(&report.sites[0], "backwpup-pro"),
        (Outcome::Done, None)
    );
    assert!(!report.files_changed());
    assert_eq!(plugins(&lab), "backwpup inactive\nbackwpup-pro active\n");
    // Without the two probes: the plan's reads (`Requires Plugins` of both:
    // one is activated, the other switched off), then the apply's steps.
    let wp: Vec<(String, String)> = calls(&lab)
        .into_iter()
        .filter(|(args, _)| args != "cli version" && !args.starts_with("eval"))
        .collect();
    let expected = [
        ("plugin list", "none"),
        ("plugin get", "none"),
        ("plugin get", "none"),
        ("plugin list", "none"),
        ("plugin deactivate", "1"),
        ("plugin list", "none"),
        ("plugin activate", "1"),
        ("plugin list", "none"),
        ("option get", "none"),
    ];
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(a, u)| (a.to_string(), u.to_string()))
        .collect();
    assert_eq!(wp, expected);
}

#[tokio::test]
async fn a_removal_changes_files_and_a_failed_boot_is_reported() {
    let Some(lab) = lab("akismet active\nhello inactive\n") else {
        return;
    };
    let report = run(
        &lab,
        OperationRequest::Uninstall {
            plugins: named(&["akismet"]),
        },
    )
    .await;
    assert_eq!(result(&report.sites[0], "akismet"), (Outcome::Done, None));
    assert!(report.files_changed());
    assert_eq!(plugins(&lab), "hello inactive\n");
    // WordPress no longer boots once hello is active: failed, not undone.
    std::fs::write(lab.root.join(".fake-wp/boot-fails"), "").unwrap();
    let report = run(&lab, activate(&["hello"])).await;
    assert_eq!(
        result(&report.sites[0], "hello"),
        (Outcome::Failed, Some(Code::HealthCheckFailed))
    );
    assert!(!report.ok());
    assert_eq!(plugins(&lab), "hello active\n");
}

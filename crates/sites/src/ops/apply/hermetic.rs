//! Plans applied end to end through the real SSH transport, real shells,
//! `fake-sudo` and `fake-wp` (plan §12, Unix only; the probe's
//! [`Lab`]): [`SiteManager::plan`] then [`SiteManager::apply`], with
//! `fake-wp` keeping the site's plugins in a state file, and the real
//! site lock script in the lab's own temporary directory.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::ops::apply::tests::{activate, hints, named, result};
use crate::ops::lock::LockWarning;
use crate::ops::model::{OperationRequest, PlanOptions};
use crate::ops::report::{Outcome, Report, SiteWarning};
use crate::progress::NullReporter;
use crate::remote::LockName;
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

/// The lab site's `remote_tmp_dir`: `tmp` next to its WordPress root,
/// `0700`, made on first use.
///
/// # Arguments
///
/// * `lab` - The lab
fn tmp(lab: &Lab) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let tmp = lab.root.parent().unwrap().join("tmp");
    if !tmp.exists() {
        std::fs::create_dir(&tmp).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    tmp
}

/// The lab site's lock directory (keyed on its plugins directory).
///
/// # Arguments
///
/// * `lab` - The lab
fn lock_dir(lab: &Lab) -> PathBuf {
    let plugins = lab.root.join("wp-content/plugins");
    tmp(lab).join(LockName::of(plugins.to_str().unwrap()).as_str())
}

/// Plan, bind and apply `request` on the lab's site.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `request` - What to do
async fn run(lab: &Lab, request: OperationRequest) -> Report {
    run_waiting(lab, request, Duration::from_secs(60)).await
}

/// [`run`], waiting up to `wait` for a busy lock.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `request` - What to do
/// * `wait` - The lock wait
async fn run_waiting(lab: &Lab, request: OperationRequest, wait: Duration) -> Report {
    let tmp = tmp(lab).to_str().unwrap().to_string();
    let manager = SiteManager::new(
        lab.inventory(|site| site.remote_tmp_dir = Some(tmp)),
        hints(),
        SessionOptions::new(lab.ssh_options()).with_lock_wait(wait),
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

#[tokio::test]
async fn the_real_lock_is_taken_released_waited_for_and_broken_when_stale() {
    let Some(lab) = lab("akismet active\n") else {
        return;
    };
    let lock = lock_dir(&lab);
    // Taken around the steps, then removed: nothing is left.
    let report = run(
        &lab,
        OperationRequest::Deactivate {
            plugins: named(&["akismet"]),
            no_load: false,
        },
    )
    .await;
    assert!(report.ok(), "{report:?}");
    assert!(report.sites[0].warnings.is_empty(), "{report:?}");
    assert!(!lock.exists());
    assert_eq!(std::fs::read_dir(tmp(&lab)).unwrap().count(), 0);
    // Another holder's lock: nothing runs, every item is blocked with
    // site_locked, and the other lock stays.
    std::fs::create_dir(&lock).unwrap();
    std::fs::write(
        lock.join("holder"),
        "token=0123456789abcdef0123456789abcdef\nby=x@y\n",
    )
    .unwrap();
    let report = run_waiting(&lab, activate(&["akismet"]), Duration::ZERO).await;
    assert_eq!(
        result(&report.sites[0], "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    let error = report.sites[0].error.as_ref().unwrap();
    assert!(error.message.contains("held by 'x@y'"), "{}", error.message);
    assert_eq!(plugins(&lab), "akismet inactive\n");
    assert!(lock.join("holder").exists());
    // The same lock, 31 minutes old: broken with a warning, then the
    // operation runs and its own lock is released.
    let old = SystemTime::now() - Duration::from_secs(31 * 60);
    std::fs::File::open(&lock)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let report = run_waiting(&lab, activate(&["akismet"]), Duration::ZERO).await;
    assert!(report.ok(), "{report:?}");
    assert_eq!(plugins(&lab), "akismet active\n");
    assert!(
        matches!(
            &report.sites[0].warnings[..],
            [SiteWarning::Lock(LockWarning::StaleRemoved { holder, .. })]
                if holder.by.as_deref() == Some("x@y") && holder.stale
        ),
        "{report:?}"
    );
    assert!(!lock.exists());
    assert_eq!(std::fs::read_dir(tmp(&lab)).unwrap().count(), 0);
}

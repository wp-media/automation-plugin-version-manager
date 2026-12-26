//! Plans applied end to end through the real SSH transport, real shells,
//! `fake-sudo` and `fake-wp` (plan §12, Unix only; the probe's
//! [`Lab`]): [`SiteManager::plan`] then [`SiteManager::apply`], with
//! `fake-wp` keeping the site's plugins in a state file, each plugin's
//! folder on disk for the ownership step (plan §6.8: this machine's
//! `find`, `sed`, `chgrp` and `chmod`), and the real site lock script in
//! the lab's own temporary directory.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::inventory::OwnershipPolicy;
use crate::ops::apply::tests::{activate, hints, named, result};
use crate::ops::lock::LockWarning;
use crate::ops::model::{OperationRequest, PlanOptions};
use crate::ops::report::{Outcome, Report, SiteWarning};
use crate::progress::NullReporter;
use crate::remote::LockName;
use crate::wp::probe::hermetic::{Lab, ids, whoami};
use crate::{Code, SessionOptions, SiteManager, Targets};

/// A lab whose site has `plugins` (`SLUG STATUS` lines), sudo allowed;
/// each plugin is a folder `SLUG/SLUG.php` (`0755`/`0644`, the user's
/// own group), as the plugins directory (`0755`) expects.
///
/// # Arguments
///
/// * `plugins` - fake-wp's `plugins` file
fn lab(plugins: &str) -> Option<Lab> {
    let lab = Lab::new()?;
    lab.sudo_policy(&[&format!("allow {}:*", whoami())]);
    std::fs::write(lab.root.join(".fake-wp/plugins"), plugins).unwrap();
    for slug in plugins.lines().filter_map(|line| line.split(' ').next()) {
        let folder = folder(&lab, slug);
        std::fs::create_dir(&folder).unwrap();
        let main = folder.join(format!("{slug}.php"));
        std::fs::write(&main, "<?php\n").unwrap();
        for (path, mode) in [(&folder, 0o755), (&main, 0o644)] {
            std::os::unix::fs::chown(path, None, Some(ids().1)).unwrap();
            set_mode(path, mode);
        }
    }
    Some(lab)
}

/// The folder of plugin `slug` in the lab.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `slug` - The plugin
fn folder(lab: &Lab, slug: &str) -> PathBuf {
    lab.root.join("wp-content/plugins").join(slug)
}

/// Set `path`'s mode.
///
/// # Arguments
///
/// * `path` - A file or directory
/// * `mode` - Its mode
fn set_mode(path: &std::path::Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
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
    run_full(
        lab,
        request,
        OwnershipPolicy::Mirror,
        Duration::from_secs(60),
    )
    .await
}

/// [`run`], waiting up to `wait` for a busy lock.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `request` - What to do
/// * `wait` - The lock wait
async fn run_waiting(lab: &Lab, request: OperationRequest, wait: Duration) -> Report {
    run_full(lab, request, OwnershipPolicy::Mirror, wait).await
}

/// [`run`] on a site whose `ownership` is `policy`.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `request` - What to do
/// * `policy` - The site's `ownership`
async fn run_with(lab: &Lab, request: OperationRequest, policy: OwnershipPolicy) -> Report {
    run_full(lab, request, policy, Duration::from_secs(60)).await
}

/// [`run`] with the site's `ownership` and the lock wait.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `request` - What to do
/// * `policy` - The site's `ownership`
/// * `wait` - The lock wait
async fn run_full(
    lab: &Lab,
    request: OperationRequest,
    policy: OwnershipPolicy,
    wait: Duration,
) -> Report {
    let tmp = tmp(lab).to_str().unwrap().to_string();
    let manager = SiteManager::new(
        lab.inventory(|site| {
            site.remote_tmp_dir = Some(tmp);
            site.ownership = Some(policy);
        }),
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
    assert_eq!(
        result(&report.sites[0], "akismet"),
        (Outcome::Done, None),
        "{report:?}"
    );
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

#[tokio::test]
async fn site_unlock_removes_only_the_lock_it_showed_through_the_real_script() {
    use crate::ops::lock::Removal;
    let Some(lab) = lab("akismet active\n") else {
        return;
    };
    let dir = tmp(&lab).to_str().unwrap().to_string();
    let manager = SiteManager::new(
        lab.inventory(|site| site.remote_tmp_dir = Some(dir)),
        hints(),
        SessionOptions::new(lab.ssh_options()),
    );
    let site = "lab";
    let lock = lock_dir(&lab);
    let holder = |token: &str, by: &str| {
        std::fs::write(lock.join("holder"), format!("token={token}\nby={by}\n")).unwrap();
    };
    assert_eq!(
        manager.lock_holder(site, &NullReporter).await.unwrap(),
        None
    );
    std::fs::create_dir(&lock).unwrap();
    holder("0123456789abcdef0123456789abcdef", "x@y");
    let shown = manager
        .lock_holder(site, &NullReporter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.by.as_deref(), Some("x@y"));
    // Another run took the site meanwhile: its lock is left alone.
    holder("fedcba9876543210fedcba9876543210", "z@w");
    let removal = manager.unlock(site, &shown, &NullReporter).await.unwrap();
    assert!(
        matches!(&removal, Removal::Changed(Some(now)) if now.by.as_deref() == Some("z@w")),
        "{removal:?}"
    );
    assert!(lock.join("holder").exists());
    // The lock shown now is removed, and only once.
    let shown = manager
        .lock_holder(site, &NullReporter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        manager.unlock(site, &shown, &NullReporter).await.unwrap(),
        Removal::Removed
    );
    assert!(!lock.exists());
    assert_eq!(
        manager.unlock(site, &shown, &NullReporter).await.unwrap(),
        Removal::Absent
    );
    assert_eq!(std::fs::read_dir(tmp(&lab)).unwrap().count(), 0);
}

#[tokio::test]
async fn site_unlock_removes_a_damaged_lock_only_as_it_showed_it() {
    use crate::ops::lock::Removal;
    let Some(lab) = lab("akismet active\n") else {
        return;
    };
    let dir = tmp(&lab).to_str().unwrap().to_string();
    let manager = SiteManager::new(
        lab.inventory(|site| site.remote_tmp_dir = Some(dir)),
        hints(),
        SessionOptions::new(lab.ssh_options()),
    );
    let lock = lock_dir(&lab);
    // A holder cut short by a full disk, some minutes ago.
    let write = |holder: &str| {
        std::fs::write(lock.join("holder"), holder).unwrap();
        for path in [lock.join("holder"), lock.clone()] {
            let when = SystemTime::now() - Duration::from_secs(180);
            std::fs::File::open(path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        }
    };
    std::fs::create_dir(&lock).unwrap();
    write("token=0123456789abc");
    let show = || async { manager.lock_holder("lab", &NullReporter).await.unwrap() };
    let shown = show().await.unwrap();
    assert!(shown.mine && shown.token().is_none(), "{shown:?}");
    // While the question was open: another damaged one, then a valid one.
    for (holder, by) in [
        ("token=fedcba98765\n", None),
        (
            "token=fedcba9876543210fedcba9876543210\nby=z@w\n",
            Some("z@w"),
        ),
    ] {
        write(holder);
        let removal = manager.unlock("lab", &shown, &NullReporter).await.unwrap();
        assert!(
            matches!(&removal, Removal::Changed(Some(now)) if now.by.as_deref() == by),
            "{removal:?}"
        );
        assert_eq!(
            std::fs::read_to_string(lock.join("holder")).unwrap(),
            holder
        );
    }
    // Shown again, and unchanged: removed.
    write("token=0123456789abc");
    let shown = show().await.unwrap();
    assert_eq!(
        manager.unlock("lab", &shown, &NullReporter).await.unwrap(),
        Removal::Removed
    );
    assert_eq!(std::fs::read_dir(tmp(&lab)).unwrap().count(), 0);
}

/// `apvm wp ownership` of `slug` (`fix`: `--fix`).
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `fix` - Repair
fn ownership(slug: &str, fix: bool) -> OperationRequest {
    OperationRequest::Ownership {
        plugins: named(&[slug]),
        fix,
    }
}

/// The mode of `path`'s permission and special bits.
///
/// # Arguments
///
/// * `path` - A file or directory
fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[tokio::test]
async fn missing_group_bits_are_added_without_root_and_reported_when_check_only() {
    let Some(lab) = lab("akismet inactive\n") else {
        return;
    };
    let main = folder(&lab, "akismet").join("akismet.php");
    set_mode(&main, 0o600);
    // `check` reports, changes nothing.
    let report = run_with(&lab, ownership("akismet", true), OwnershipPolicy::Check).await;
    let item = &report.sites[0].items[0];
    assert_eq!(
        (item.outcome, item.code),
        (Outcome::Failed, Some(Code::OwnershipUnfixable))
    );
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(owned.findings.files.as_ref().map(|f| f.count), Some(1));
    assert!(owned.repairs.is_empty());
    assert_eq!(owned.commands.len(), 1, "{:?}", owned.commands);
    assert!(owned.commands[0].ends_with("-type f -exec chmod g+r {} +"));
    assert_eq!(mode(&main), 0o600);
    // `off`: skipped at plan time (nothing runs, no lock), and says so.
    let report = run_with(&lab, ownership("akismet", true), OwnershipPolicy::Off).await;
    let item = &report.sites[0].items[0];
    assert_eq!((item.outcome, item.code), (Outcome::Skipped, None));
    assert_eq!(
        item.message.as_deref(),
        Some(crate::ops::report::OWNERSHIP_OFF)
    );
    assert!(item.ownership.is_none());
    assert!(item.warnings.is_empty());
    assert_eq!(mode(&main), 0o600);
    // `mirror` repairs it as the identity: only group bits are added.
    let report = run(&lab, ownership("akismet", true)).await;
    let item = &report.sites[0].items[0];
    assert_eq!((item.outcome, item.code), (Outcome::Done, None), "{item:?}");
    assert_eq!(mode(&main), 0o640);
    assert_eq!(item.steps_done.len(), 1);
    assert!(item.steps_done[0].command.contains("-exec chmod g+r {} +"));
    // Clean now: a check repairs nothing.
    let report = run(&lab, ownership("akismet", false)).await;
    let item = &report.sites[0].items[0];
    assert_eq!((item.outcome, item.steps_done.len()), (Outcome::Done, 0));
}

#[tokio::test]
async fn an_unreadable_tree_is_an_offender_never_clean() {
    let Some(lab) = lab("akismet inactive\n") else {
        return;
    };
    // An unreadable subtree is an offender, never clean.
    let locked = folder(&lab, "akismet").join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::create_dir(locked.join("inner")).unwrap();
    set_mode(&locked, 0o000);
    let report = run(&lab, ownership("akismet", false)).await;
    set_mode(&locked, 0o755);
    let item = &report.sites[0].items[0];
    if ids().0 != 0 {
        assert_eq!(
            (item.outcome, item.code),
            (Outcome::Failed, Some(Code::OwnershipUnfixable)),
            "{item:?}"
        );
        let owner = &item.ownership.as_ref().unwrap().findings.owner;
        assert!(owner.error.is_some(), "{owner:?}");
    }
}

#[tokio::test]
async fn a_group_mismatch_is_repaired_with_chgrp_as_the_owner() {
    let Some(lab) = lab("akismet inactive\n") else {
        return;
    };
    // Another group this user is in (skipped when it has none).
    let out = std::process::Command::new("id").arg("-G").output().unwrap();
    let groups = String::from_utf8(out.stdout).unwrap();
    let Some(other) = groups
        .split_whitespace()
        .filter_map(|g| g.parse::<u32>().ok())
        .find(|g| *g != ids().1)
    else {
        eprintln!("skipped: this user is in one group only");
        return;
    };
    let main = folder(&lab, "akismet").join("akismet.php");
    std::os::unix::fs::chown(&main, None, Some(other)).unwrap();
    let report = run(&lab, ownership("akismet", true)).await;
    let item = &report.sites[0].items[0];
    assert_eq!((item.outcome, item.code), (Outcome::Done, None), "{item:?}");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(&main).unwrap().gid(), ids().1);
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(owned.repairs.len(), 1);
    assert!(owned.repairs[0].command.starts_with("chgrp -R -h -- +"));
}

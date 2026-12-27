//! Install execution over [`FakeSite`]: the `--if-installed` matrix, the
//! version check, staging before the first step and its cleanup on every
//! path (left after an in-flight install), staging failures blocking only
//! their items, the lock kept while staging, siblings, `DISALLOW_FILE_MODS`.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;
use crate::error::Code;
use crate::ops::apply::Executor;
use crate::ops::apply::tests::{
    Events, FakeSite, FakeState, Fault, STAGING_DIR, hints, item, list, probed, result, slug,
};
use crate::ops::events::HIDDEN_OUTPUT;
use crate::ops::model::{
    Activation, IfInstalled, OperationRequest, PackageSource, PlanFacts, PlanOptions, SiteInput,
};
use crate::ops::plan::{BatchPlan, Bound, plan};
use crate::ops::report::{ItemWarning, Outcome, SiteReport, SiteWarning};
use crate::ops::runner::Retries;
use crate::progress::{ClosureReporter, NullReporter};
use crate::remote::BoxFuture;
use crate::session::Session;
use crate::wp::probe::SiteProbe;
use crate::wp::probe::tests::{Host, happy, site};

/// Write `<slug>-<version>.zip` (`<slug>/<slug>.php` with `version`) into
/// `dir` and inspect it with the test hints.
///
/// # Arguments
///
/// * `dir` - Where
/// * `slug` - The plugin
/// * `version` - Its `Version` header
pub(crate) fn package(dir: &Path, slug: &str, version: &str) -> PluginPackage {
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    let main = format!("<?php\n/**\n * Plugin Name: {slug}\n * Version: {version}\n */\n");
    writer
        .start_file(format!("{slug}/{slug}.php"), options)
        .unwrap();
    writer.write_all(main.as_bytes()).unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let path = dir.join(format!("{slug}-{version}.zip"));
    std::fs::write(&path, bytes).unwrap();
    PluginPackage::inspect(&path, &hints()).unwrap()
}

/// An install of `packages`, with the boot check.
///
/// # Arguments
///
/// * `packages` - The zips
/// * `policy` - `--if-installed`
/// * `activate` - `--activate`
fn install_req(
    packages: Vec<PluginPackage>,
    policy: IfInstalled,
    activate: Option<Activation>,
) -> OperationRequest {
    OperationRequest::Install {
        sources: packages.into_iter().map(PackageSource::zip).collect(),
        policy,
        activate,
        health_check: true,
    }
}

/// The bound plan of `request` on a site with `rows`, with `facts` edited.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - `(slug, status)` pairs
/// * `probe` - The site's probe
/// * `options` - `--allow-file-mods`
/// * `facts` - A change to the probe's facts
fn bound(
    request: OperationRequest,
    rows: &[(&str, &str)],
    probe: &SiteProbe,
    options: PlanOptions,
    facts: impl FnOnce(&mut PlanFacts),
) -> BatchPlan<Bound> {
    let mut site_facts = PlanFacts::of(probe);
    facts(&mut site_facts);
    let mut input = SiteInput::new("single", site_facts, list(rows));
    // Read already: no plugin needs anything, and no owner is foreign.
    for (name, _) in rows {
        input.requires.insert(slug(name), Vec::new());
        input
            .owners
            .insert(slug(name), crate::ops::model::OwnerPrecheck::Clear);
    }
    let batch = plan(request, options, &hints(), &[input]).unwrap();
    assert!(batch.is_complete());
    batch.bind(Vec::new()).unwrap()
}

/// A heartbeat whose lock is lost from the `lost_at`-th beat on.
struct Beats {
    /// Beats so far.
    count: AtomicUsize,
    /// The first beat that fails (1-based; `usize::MAX`: never).
    lost_at: usize,
}

impl Beats {
    /// A heartbeat lost from beat `lost_at` on.
    ///
    /// # Arguments
    ///
    /// * `lost_at` - The first failing beat
    fn new(lost_at: usize) -> Self {
        Self {
            count: AtomicUsize::new(0),
            lost_at,
        }
    }
}

impl Heartbeat for Beats {
    fn beat(&self) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move {
            let n = self.count.fetch_add(1, Ordering::SeqCst).saturating_add(1);
            if n >= self.lost_at {
                Err("the site lock was taken over by another run".to_string())
            } else {
                Ok(())
            }
        })
    }
}

/// A heartbeat that holds and marks each beat in its site's operations
/// (`beat`), to show where the lock was kept.
struct Marking<'f>(&'f FakeSite);

impl Heartbeat for Marking<'_> {
    fn beat(&self) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move {
            self.0.state.lock().unwrap().ops.push("beat".into());
            Ok(())
        })
    }
}

/// How a test run is set up.
struct Run<'p> {
    /// The plan.
    plan: &'p BatchPlan<Bound>,
    /// The heartbeat (`None`: no lock).
    beats: Option<&'p Beats>,
    /// Whether the executor is told where to stage.
    staging: bool,
}

/// Apply `run.plan` on `fake` with the probe's staging settings.
///
/// # Arguments
///
/// * `fake` - The site
/// * `probe` - Its probe
/// * `run` - The plan and options
/// * `events` - Receives the events
async fn execute(fake: &FakeSite, probe: SiteProbe, run: Run<'_>, events: &Events) -> Executed {
    let staging = StagingSite::new(&probe, &site(|_| {})).map_err(|e| SiteError::from(&e));
    let session = Session::new(fake, probe, Duration::from_secs(60));
    let reporter = ClosureReporter::new(|event: &SiteEvent| {
        events.0.lock().unwrap().push(event.clone());
    });
    let mut executor = Executor::new(
        &session,
        &run.plan.sites()[0],
        run.plan.sources(),
        &reporter,
        Retries::NONE,
    );
    if run.staging {
        executor = executor.with_staging(staging);
    }
    if let Some(beats) = run.beats {
        executor = executor.with_heartbeat(beats);
    }
    executor.execute().await
}

/// Install on a site with `rows`, `edit` applied to the fake.
///
/// # Arguments
///
/// * `request` - The install
/// * `rows` - The plugins, as planned and as the site has them
/// * `edit` - Faults after planning
async fn apply(
    request: OperationRequest,
    rows: &[(&str, &str)],
    edit: impl FnOnce(&mut FakeState),
) -> (Executed, FakeSite, Events) {
    let probe = probed(None).await;
    let plan = bound(request, rows, &probe, PlanOptions::default(), |_| {});
    let fake = FakeSite::new(rows, Vec::new());
    fake.with(edit);
    let events = Events::default();
    let run = Run {
        plan: &plan,
        beats: None,
        staging: true,
    };
    let executed = execute(&fake, probe, run, &events).await;
    (executed, fake, events)
}

/// The staging and install operations `fake` saw, in order.
///
/// # Arguments
///
/// * `fake` - The site
fn staging_ops(fake: &FakeSite) -> Vec<String> {
    fake.ops()
        .into_iter()
        .filter(|op| op.starts_with("stage ") || op.starts_with("install "))
        .collect()
}

/// `fake`'s operations without staging and plugin lists.
///
/// # Arguments
///
/// * `fake` - The site
fn plugin_ops(fake: &FakeSite) -> Vec<String> {
    fake.ops()
        .into_iter()
        .filter(|op| !op.starts_with("stage ") && op != "list")
        .collect()
}

/// The version of `slug` on `fake` (`1.0` when never set).
///
/// # Arguments
///
/// * `fake` - The site
/// * `slug` - The plugin
fn version(fake: &FakeSite, slug: &str) -> String {
    fake.state
        .lock()
        .unwrap()
        .versions
        .get(slug)
        .cloned()
        .unwrap_or_else(|| "1.0".into())
}

/// The site's staging warnings.
///
/// # Arguments
///
/// * `report` - The site's report
fn staging_warnings(report: &SiteReport) -> Vec<&StagingWarning> {
    report
        .warnings
        .iter()
        .filter_map(|w| match w {
            SiteWarning::Staging(w) => Some(w),
            _ => None,
        })
        .collect()
}

/// The staged zip's path of package `n`.
///
/// # Arguments
///
/// * `n` - The package number
fn zip_path(n: u32) -> String {
    format!("{STAGING_DIR}/package-{n}.zip")
}

/// The last staging or install operation of `fake`.
///
/// # Arguments
///
/// * `fake` - The site
fn last_staging_op(fake: &FakeSite) -> Option<String> {
    staging_ops(fake).last().cloned()
}

#[test]
fn installs_take_at_least_the_install_timeout() {
    for (site, want) in [
        (1, 900),
        (300, 900),
        (900, 900),
        (901, 901),
        (86_400, 86_400),
    ] {
        assert_eq!(
            install_timeout(Duration::from_secs(site)),
            Duration::from_secs(want),
            "{site}"
        );
    }
}

#[tokio::test]
async fn the_sources_to_stage_are_the_install_steps_each_once_in_step_order() {
    let dir = tempfile::tempdir().unwrap();
    let probe = probed(None).await;
    let b = package(dir.path(), "basic", "2.0");
    let a = package(dir.path(), "akismet", "2.0");
    // `akismet` is reinstalled (its install follows its removal), `basic`
    // installed fresh: both staged, in step order.
    let req = install_req(vec![b, a], IfInstalled::Reinstall, None);
    let rows = [("akismet", "active")];
    let plan = bound(req, &rows, &probe, PlanOptions::default(), |_| {});
    let mut want: Vec<usize> = plan.sites()[0]
        .steps
        .iter()
        .filter_map(|step| match step.action {
            Action::Install { source, .. } => Some(source),
            _ => None,
        })
        .collect();
    want.dedup();
    assert_eq!(want.len(), 2);
    let site_plan = &plan.sites()[0];
    assert_eq!(sources_to_stage(site_plan, |_| true), want);
    // An item blocked before staging stages nothing.
    let basic = site_plan
        .items
        .iter()
        .position(|item| item.slug.as_str() == "basic")
        .unwrap();
    let akismet_source = site_plan
        .items
        .iter()
        .find(|item| item.slug.as_str() == "akismet")
        .and_then(|item| item.source)
        .unwrap();
    assert_eq!(
        sources_to_stage(site_plan, |item| item != basic),
        [akismet_source]
    );
    assert_eq!(sources_to_stage(site_plan, |_| false), Vec::<usize>::new());
    // Skipped: nothing to stage.
    let req = install_req(
        vec![package(dir.path(), "akismet", "2.0")],
        IfInstalled::Skip,
        None,
    );
    let plan = bound(req, &rows, &probe, PlanOptions::default(), |_| {});
    assert_eq!(
        sources_to_stage(&plan.sites()[0], |_| true),
        Vec::<usize>::new()
    );
}

#[test]
fn an_item_is_unstaged_by_the_first_of_its_sources_that_is() {
    let mut uploads = Uploads::default();
    let why = |code| Unstaged {
        code,
        message: "m".into(),
    };
    uploads.unstaged.insert(2, why(Code::UploadCorrupted));
    uploads.unstage_rest(&[0, 1, 2], &why(Code::SiteLocked));
    assert_eq!(
        uploads.unstaged_of([2]).unwrap().code,
        Code::UploadCorrupted
    );
    assert_eq!(uploads.unstaged_of([1, 2]).unwrap().code, Code::SiteLocked);
    assert_eq!(uploads.unstaged_of([]), None);
    assert!(uploads.staged(0).is_none());
}

#[tokio::test]
async fn a_fresh_install_stages_installs_verifies_checks_ownership_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let req = install_req(
        vec![package(dir.path(), "akismet", "5.0")],
        IfInstalled::Fail,
        None,
    );
    let (executed, fake, events) = apply(req, &[], |_| {}).await;
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Done, None),
        "{report:?}"
    );
    assert_eq!(fake.status("akismet"), "inactive");
    assert_eq!(version(&fake, "akismet"), "5.0");
    assert_eq!(
        staging_ops(&fake),
        [
            "stage create",
            "stage space",
            "stage upload 1",
            "stage verify",
            "install akismet",
            "stage remove"
        ]
    );
    // The ownership check runs after the install, before the cleanup.
    let ops = fake.ops();
    let at = |op: &str| ops.iter().position(|o| o == op).unwrap();
    assert!(at("install akismet") < at("own check"));
    assert!(at("own check") < at("stage remove"));
    let done: Vec<&str> = item(report, "akismet")
        .steps_done
        .iter()
        .map(|d| d.command.as_str())
        .collect();
    assert_eq!(done, [format!("wp plugin install {}", zip_path(1))]);
    assert!(report.files_changed);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(executed.in_flight, None);
    // Never `--activate` or `--force`; with the WordPress user.
    let script = fake
        .scripts()
        .into_iter()
        .find(|s| s.contains("'plugin' 'install'"))
        .unwrap();
    let call = format!("--user=1 'plugin' 'install' '{}'", zip_path(1));
    assert!(script.contains(&call), "{script}");
    assert!(!script.contains("--activate") && !script.contains("--force"));
    // Each kind of staging call is reported under its own label, the
    // install by its command.
    let commands = events.commands();
    let staged: Vec<&str> = commands
        .iter()
        .map(String::as_str)
        .filter(|c| c.starts_with("staging"))
        .collect();
    assert_eq!(
        staged,
        [CREATE, SPACE, UPLOAD, VERIFY, REMOVE],
        "{commands:?}"
    );
    assert!(commands.contains(&format!("wp plugin install {}", zip_path(1))));
}

/// The events of installing `akismet`, verified by its hash, whether its
/// upload arrived whole or `corrupt`; and the hash.
async fn install_events(secret: bool, corrupt: bool) -> (Vec<SiteEvent>, String) {
    let dir = tempfile::tempdir().unwrap();
    let mut zip = package(dir.path(), "akismet", "5.0");
    let hash = zip.sha256().to_string();
    if secret {
        zip = zip.holding_secret();
    }
    let req = install_req(vec![zip], IfInstalled::Fail, None);
    let (executed, _, events) = apply(req, &[], |state| {
        if corrupt {
            state.staging.corrupt = vec![1];
        }
    })
    .await;
    let expected = if corrupt {
        (Outcome::Blocked, Some(Code::UploadCorrupted))
    } else {
        (Outcome::Done, None)
    };
    assert_eq!(result(&executed.report, "akismet"), expected);
    (events.all(), hash)
}

#[tokio::test]
async fn the_hash_of_a_package_with_a_secret_is_in_no_event() {
    for corrupt in [false, true] {
        let (events, hash) = install_events(true, corrupt).await;
        assert!(!format!("{events:?}").contains(&hash), "{events:?}");
        // Only the output of the call that reads the hash is hidden.
        let stdouts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                SiteEvent::Command { command, .. } => Some(command),
                _ => None,
            })
            .filter(|command| command.stdout.text == HIDDEN_OUTPUT)
            .map(|command| command.command.as_str())
            .collect();
        assert_eq!(stdouts, [VERIFY]);
    }
    // Any other package's is told, as the server printed it.
    let (events, hash) = install_events(false, false).await;
    let events = format!("{events:?}");
    assert!(events.contains(&hash), "{events}");
    assert!(!events.contains(HIDDEN_OUTPUT), "{events}");
}

#[tokio::test]
async fn a_queued_probe_never_answers_the_staging_space_check() {
    // Staging's space check sends `df -Pk` as probe step C does: the fake
    // answers it from its state, leaving the queued probe untouched.
    let dir = tempfile::tempdir().unwrap();
    let req = install_req(
        vec![package(dir.path(), "akismet", "5.0")],
        IfInstalled::Fail,
        None,
    );
    let queued = happy(&Host::deploy());
    let count = queued.len();
    let (executed, fake, _) = apply(req, &[], |state| state.probes.extend(queued)).await;
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Done, None),
        "{report:?}"
    );
    assert!(fake.ops().contains(&"stage space".to_string()));
    assert_eq!(fake.state.lock().unwrap().probes.len(), count);
    // Left unused on purpose: the fake fails a test that leaves any.
    fake.with(|state| state.probes.clear());
}

#[tokio::test]
async fn installed_plugins_follow_the_if_installed_table() {
    use IfInstalled::{Fail, Reinstall, Replace, Skip};
    /// One row: what is asked, and what must come of it.
    struct Row {
        policy: IfInstalled,
        before: &'static str,
        outcome: Outcome,
        code: Option<Code>,
        after: &'static str,
        version: &'static str,
        forced: bool,
        uninstalled: bool,
    }
    let row = |policy, before, outcome, code, after, version, forced, uninstalled| Row {
        policy,
        before,
        outcome,
        code,
        after,
        version,
        forced,
        uninstalled,
    };
    let already = Some(Code::AlreadyInstalled);
    let table = [
        row(
            Fail,
            "inactive",
            Outcome::Blocked,
            already,
            "inactive",
            "1.0",
            false,
            false,
        ),
        row(
            Fail,
            "active",
            Outcome::Blocked,
            already,
            "active",
            "1.0",
            false,
            false,
        ),
        row(
            Skip,
            "inactive",
            Outcome::Skipped,
            None,
            "inactive",
            "1.0",
            false,
            false,
        ),
        row(
            Skip,
            "active",
            Outcome::Skipped,
            None,
            "active",
            "1.0",
            false,
            false,
        ),
        row(
            Replace,
            "inactive",
            Outcome::Done,
            None,
            "inactive",
            "2.0",
            true,
            false,
        ),
        // Replaced over an active plugin: stays active, no activation.
        row(
            Replace,
            "active",
            Outcome::Done,
            None,
            "active",
            "2.0",
            true,
            false,
        ),
        row(
            Reinstall,
            "inactive",
            Outcome::Done,
            None,
            "inactive",
            "2.0",
            false,
            true,
        ),
        // Deactivated, uninstalled, installed, activated again.
        row(
            Reinstall,
            "active",
            Outcome::Done,
            None,
            "active",
            "2.0",
            false,
            true,
        ),
    ];
    for row in table {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![package(dir.path(), "akismet", "2.0")];
        let req = install_req(packages, row.policy, None);
        let (executed, fake, _) = apply(req, &[("akismet", row.before)], |_| {}).await;
        let case = format!("{:?} over {}", row.policy, row.before);
        let report = &executed.report;
        assert_eq!(
            result(report, "akismet"),
            (row.outcome, row.code),
            "{case}: {report:?}"
        );
        assert_eq!(fake.status("akismet"), row.after, "{case}");
        assert_eq!(version(&fake, "akismet"), row.version, "{case}");
        let ops = fake.ops();
        let has = |op: &str| ops.iter().any(|o| o == op);
        assert_eq!(has("uninstall akismet"), row.uninstalled, "{case}");
        let forced = fake
            .scripts()
            .iter()
            .any(|s| s.contains("'install'") && s.contains("'--force'"));
        assert_eq!(forced, row.forced, "{case}");
        // Nothing to install: nothing staged at all.
        let staged = row.outcome == Outcome::Done;
        assert_eq!(has("stage create"), staged, "{case}");
        assert_eq!(has("stage remove"), staged, "{case}");
        let plugin = plugin_ops(&fake);
        match (row.policy, row.before) {
            (Replace, "active") => assert_eq!(plugin, ["install akismet", "own check"], "{case}"),
            (Reinstall, "active") => assert_eq!(
                plugin,
                [
                    "deactivate akismet",
                    "own check",
                    "uninstall akismet",
                    "install akismet",
                    "own check",
                    "activate akismet",
                    "boot"
                ],
                "{case}"
            ),
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_version_the_package_does_not_have_is_verification_failed_and_staging_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![package(dir.path(), "akismet", "2.0")];
    let req = install_req(packages, IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |state| {
        state.staging.installs_version = Some("9.9".into());
    })
    .await;
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Failed, Some(Code::VerificationFailed))
    );
    let item = item(report, "akismet");
    let failure = item.failure.as_ref().unwrap();
    assert_eq!(
        failure.command,
        format!("wp plugin install {}", zip_path(1))
    );
    let message = item.message.as_deref().unwrap();
    assert!(
        message.contains("'9.9'") && message.contains("'2.0'"),
        "{message}"
    );
    assert_eq!(last_staging_op(&fake).as_deref(), Some("stage remove"));
    // No ownership check after a failed install.
    assert!(!fake.ops().contains(&"own check".to_string()));
}

#[tokio::test]
async fn a_failed_install_is_wp_command_failed_and_staging_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![package(dir.path(), "akismet", "2.0")];
    let req = install_req(packages, IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |state| {
        state.faults.push(Fault::Exit {
            verb: "install",
            slug: "akismet",
            exit: 1,
            stderr: "Error: The package could not be installed. PCLZIP_ERR_BAD_FORMAT\n",
            applied: false,
        });
    })
    .await;
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    assert_eq!(fake.status("akismet"), "absent");
    assert_eq!(last_staging_op(&fake).as_deref(), Some("stage remove"));
    assert!(report.files_changed);
}

#[tokio::test]
async fn an_install_in_flight_leaves_the_staging_directory_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![
        package(dir.path(), "akismet", "2.0"),
        package(dir.path(), "basic", "1.0"),
    ];
    let req = install_req(packages, IfInstalled::Fail, None);
    let (executed, fake, events) = apply(req, &[], |state| {
        state.faults.push(Fault::Lost {
            verb: "install",
            slug: "akismet",
            applied: true,
            reads_fail: 0,
        });
    })
    .await;
    let report = &executed.report;
    // The install reached its state, but may still be running: its item
    // stops before the ownership check (failed, the install listed as
    // done), the next item is not attempted, and nothing more is sent, the
    // cleanup included.
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Failed, Some(Code::OutcomeUnknown))
    );
    assert_eq!(item(report, "akismet").steps_done.len(), 1);
    assert!(!fake.ops().contains(&"own check".to_string()));
    assert_eq!(
        result(report, "basic"),
        (Outcome::Blocked, Some(Code::OutcomeUnknown))
    );
    let command = format!("'wp plugin install {}'", zip_path(1));
    assert_eq!(executed.in_flight.as_deref(), Some(command.as_str()));
    assert!(!fake.ops().contains(&"stage remove".to_string()));
    let left = StagingWarning::LeftInFlight {
        dir: STAGING_DIR.into(),
        command: command.clone(),
    };
    assert_eq!(staging_warnings(report), [&left]);
    assert_eq!(
        left.to_string(),
        format!(
            "the staging directory '{STAGING_DIR}' was left in place: {command} may still be \
             running on the site, so nothing more was sent to it; a later run removes it after \
             24 hours"
        )
    );
    // Reported as a site warning event too.
    let warned = events.0.lock().unwrap().iter().any(
        |e| matches!(e, SiteEvent::SiteWarning { message, .. } if *message == left.to_string()),
    );
    assert!(warned);
}

#[tokio::test]
async fn a_staging_directory_that_cannot_be_created_blocks_every_install_before_any_step() {
    let dir = tempfile::tempdir().unwrap();
    // A reinstall deactivates and uninstalls before installing: none of
    // it runs without the package on the server.
    let packages = vec![
        package(dir.path(), "akismet", "2.0"),
        package(dir.path(), "basic", "1.0"),
    ];
    let req = install_req(packages, IfInstalled::Reinstall, None);
    let (executed, fake, _) = apply(req, &[("akismet", "active")], |state| {
        state.staging.create_fails = true;
    })
    .await;
    let report = &executed.report;
    for slug in ["akismet", "basic"] {
        assert_eq!(
            result(report, slug),
            (Outcome::Blocked, Some(Code::StagingFailed)),
            "{slug}"
        );
        let message = item(report, slug).message.clone().unwrap();
        assert!(
            message.starts_with("the package could not be staged: cannot create"),
            "{message}"
        );
    }
    assert_eq!(fake.status("akismet"), "active");
    assert_eq!(staging_ops(&fake), ["stage create"]);
    assert_eq!(plugin_ops(&fake), Vec::<String>::new());
    assert!(!report.files_changed);
}

#[tokio::test]
async fn a_package_that_fails_its_upload_blocks_only_its_item() {
    let dir = tempfile::tempdir().unwrap();
    let packages = || {
        vec![
            package(dir.path(), "akismet", "2.0"),
            package(dir.path(), "basic", "1.0"),
        ]
    };
    // A corrupt upload: only that package.
    let req = install_req(packages(), IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |state| state.staging.corrupt = vec![1]).await;
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Blocked, Some(Code::UploadCorrupted))
    );
    assert_eq!(result(report, "basic"), (Outcome::Done, None));
    assert_eq!(
        staging_ops(&fake),
        [
            "stage create",
            "stage space",
            "stage upload 1",
            "stage verify",
            "stage space",
            "stage upload 2",
            "stage verify",
            "install basic",
            "stage remove"
        ]
    );
    // Too little space: nothing uploaded, both blocked.
    let req = install_req(packages(), IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |state| state.staging.free_kib = Some(0)).await;
    for slug in ["akismet", "basic"] {
        assert_eq!(
            result(&executed.report, slug),
            (Outcome::Blocked, Some(Code::InsufficientSpace))
        );
    }
    assert!(!fake.ops().iter().any(|op| op.starts_with("stage upload")));
    assert_eq!(last_staging_op(&fake).as_deref(), Some("stage remove"));
    // A lost upload: the server is likely gone, so the rest are not tried.
    let req = install_req(packages(), IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |state| state.staging.upload_lost = Some(1)).await;
    for slug in ["akismet", "basic"] {
        let (outcome, code) = result(&executed.report, slug);
        assert_eq!(outcome, Outcome::Blocked, "{slug}");
        assert_eq!(code, Some(Code::SshConnectionLost), "{slug}");
    }
    assert!(!fake.ops().contains(&"stage upload 2".to_string()));
    assert_eq!(last_staging_op(&fake).as_deref(), Some("stage remove"));
}

#[tokio::test]
async fn a_failed_cleanup_is_a_site_warning() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![package(dir.path(), "akismet", "2.0")];
    let req = install_req(packages, IfInstalled::Fail, None);
    let (executed, _, _) = apply(req, &[], |state| state.staging.remove_fails = true).await;
    assert_eq!(result(&executed.report, "akismet"), (Outcome::Done, None));
    assert_eq!(
        staging_warnings(&executed.report),
        [&StagingWarning::CleanupFailed {
            dir: STAGING_DIR.into(),
            reason: Some("rm: cannot remove: busy".into()),
        }]
    );
}

#[tokio::test]
async fn two_packages_share_one_staging_directory() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![
        package(dir.path(), "backwpup", "5.0"),
        package(dir.path(), "backwpup-pro", "5.0"),
    ];
    let req = install_req(packages, IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |_| {}).await;
    for slug in ["backwpup", "backwpup-pro"] {
        assert_eq!(
            result(&executed.report, slug),
            (Outcome::Done, None),
            "{slug}"
        );
        assert_eq!(version(&fake, slug), "5.0");
    }
    let ops = staging_ops(&fake);
    let count = |op: &str| ops.iter().filter(|o| *o == op).count();
    assert_eq!(
        (count("stage create"), count("stage remove")),
        (1, 1),
        "{ops:?}"
    );
    // Both are uploaded before the first install.
    let at = |op: &str| ops.iter().position(|o| o == op).unwrap();
    assert!(at("stage upload 2") < at("install backwpup"));
}

#[tokio::test]
async fn activating_next_to_an_active_sibling_switches_unless_siblings_are_kept() {
    for keep_siblings in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let activation = Activation {
            network: false,
            keep_siblings,
        };
        let packages = vec![package(dir.path(), "backwpup-pro", "5.0")];
        let req = install_req(packages, IfInstalled::Fail, Some(activation));
        let (executed, fake, _) = apply(req, &[("backwpup", "active")], |_| {}).await;
        let report = &executed.report;
        assert_eq!(
            result(report, "backwpup-pro"),
            (Outcome::Done, None),
            "{report:?}"
        );
        assert_eq!(fake.status("backwpup-pro"), "active");
        let free = if keep_siblings { "active" } else { "inactive" };
        assert_eq!(fake.status("backwpup"), free, "keep {keep_siblings}");
        let mut want = vec!["install backwpup-pro", "own check"];
        if !keep_siblings {
            // The switch runs right before the activation (plan §6.3).
            want.push("deactivate backwpup");
        }
        want.extend(["activate backwpup-pro", "boot"]);
        assert_eq!(plugin_ops(&fake), want, "keep {keep_siblings}");
    }
}

#[tokio::test]
async fn disallow_file_mods_blocks_installs_unless_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let probe = probed(None).await;
    for allow in [false, true] {
        let packages = vec![package(dir.path(), "akismet", "2.0")];
        let req = install_req(packages, IfInstalled::Fail, None);
        let options = PlanOptions {
            allow_file_mods: allow,
        };
        let plan = bound(req, &[], &probe, options, |facts| {
            facts.disallow_file_mods = true;
        });
        let fake = FakeSite::new(&[], Vec::new());
        let run = Run {
            plan: &plan,
            beats: None,
            staging: true,
        };
        let executed = execute(&fake, probe.clone(), run, &Events::default()).await;
        let want = if allow {
            (Outcome::Done, None)
        } else {
            (Outcome::Blocked, Some(Code::FileModsDisallowed))
        };
        assert_eq!(result(&executed.report, "akismet"), want, "allow {allow}");
        // Blocked: nothing staged, nothing sent.
        assert_eq!(fake.ops().is_empty(), !allow, "{:?}", fake.ops());
    }
}

#[tokio::test]
async fn disallow_file_mods_set_since_the_plan_blocks_installs_before_staging() {
    let dir = tempfile::tempdir().unwrap();
    let probe = probed(None).await;
    let mut now = probe.clone();
    now.facts.disallow_file_mods = true;
    for policy in [IfInstalled::Fail, IfInstalled::Reinstall] {
        let rows: &[(&str, &str)] = if policy == IfInstalled::Fail {
            &[]
        } else {
            &[("akismet", "active")]
        };
        let packages = vec![package(dir.path(), "akismet", "2.0")];
        // Planned without the constant (and without --allow-file-mods).
        let plan = bound(
            install_req(packages, policy, None),
            rows,
            &probe,
            PlanOptions::default(),
            |_| {},
        );
        assert!(!plan.sites()[0].steps.is_empty());
        for allowed in [false, true] {
            let fake = FakeSite::new(rows, Vec::new());
            let staging = StagingSite::new(&now, &site(|_| {})).map_err(|e| SiteError::from(&e));
            let session = Session::new(&fake, now.clone(), Duration::from_secs(60));
            let executed = Executor::new(
                &session,
                &plan.sites()[0],
                plan.sources(),
                &NullReporter,
                Retries::NONE,
            )
            .with_staging(staging)
            .with_file_mods(allowed)
            .execute()
            .await;
            let report = &executed.report;
            if allowed {
                assert_eq!(result(report, "akismet"), (Outcome::Done, None));
                continue;
            }
            assert_eq!(
                result(report, "akismet"),
                (Outcome::Blocked, Some(Code::FileModsDisallowed)),
                "{policy:?}"
            );
            // Nothing staged, nothing sent (a reinstall's deactivation
            // included).
            assert!(fake.ops().is_empty(), "{policy:?}: {:?}", fake.ops());
            assert!(report.warnings.is_empty() && !report.files_changed);
        }
    }
}

#[test]
fn only_a_transport_failure_stops_the_other_packages() {
    let staging = Error::Staging(Box::new(crate::ops::staging::StagingFailure::Unreadable {
        step: "verify",
        reason: String::new(),
    }));
    let source = Error::UploadSource {
        path: "/tmp/a.zip".into(),
        source: std::io::Error::other("gone"),
    };
    let invalid = Error::InvalidInput {
        subject: "staging".into(),
        problems: Vec::new(),
    };
    for error in [&staging, &source, &invalid] {
        assert!(!stops_the_rest(error), "{error}");
    }
    let lost = Error::Timeout {
        after: Duration::from_secs(1),
        started: true,
    };
    assert!(stops_the_rest(&lost));
}

#[tokio::test]
async fn an_unreadable_local_zip_blocks_only_its_item() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![
        package(dir.path(), "akismet", "2.0"),
        package(dir.path(), "basic", "1.0"),
    ];
    let req = install_req(packages, IfInstalled::Fail, None);
    let (executed, fake, _) = apply(req, &[], |state| state.staging.unreadable = Some(1)).await;
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Blocked, Some(Code::ProcessFailed)),
        "{report:?}"
    );
    let message = item(report, "akismet").message.clone().unwrap_or_default();
    assert!(message.contains("cannot read the upload"), "{message}");
    assert_eq!(result(report, "basic"), (Outcome::Done, None));
    assert_eq!(
        staging_ops(&fake),
        [
            "stage create",
            "stage space",
            "stage upload 1",
            "stage space",
            "stage upload 2",
            "stage verify",
            "install basic",
            "stage remove"
        ]
    );
}

#[tokio::test]
async fn a_replace_with_the_installed_version_is_done_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    for (installed, warned) in [("2.0", true), ("1.0", false)] {
        let packages = vec![package(dir.path(), "akismet", "2.0")];
        let req = install_req(packages, IfInstalled::Replace, None);
        let (executed, fake, _) = apply(req, &[("akismet", "active")], |state| {
            state.versions.insert("akismet".into(), installed.into());
        })
        .await;
        let report = &executed.report;
        assert_eq!(
            result(report, "akismet"),
            (Outcome::Done, None),
            "{installed}: {report:?}"
        );
        assert_eq!(version(&fake, "akismet"), "2.0");
        let warnings = &item(report, "akismet").warnings;
        let want = if warned {
            vec![ItemWarning::ReplaceUnconfirmed]
        } else {
            Vec::new()
        };
        assert_eq!(warnings, &want, "{installed}");
    }
}

#[tokio::test]
async fn the_lock_is_kept_while_staging_and_a_lost_lock_stages_nothing_more() {
    let dir = tempfile::tempdir().unwrap();
    let probe = probed(None).await;
    let packages = vec![
        package(dir.path(), "akismet", "2.0"),
        package(dir.path(), "basic", "1.0"),
    ];
    let req = install_req(packages, IfInstalled::Fail, None);
    let plan = bound(req, &[], &probe, PlanOptions::default(), |_| {});
    // Beats: before the create (1), then before each package's space
    // check, upload and verification (2-4, 5-7). A loss at any of them
    // stops staging there; the run's own directory is still removed (it
    // is not the site).
    let staged = |ops: &[&str]| {
        let mut all = vec!["stage create"];
        all.extend(ops);
        all.push("stage remove");
        all.into_iter().map(String::from).collect::<Vec<_>>()
    };
    for (lost_at, ops) in [
        (3, staged(&["stage space"])),
        (4, staged(&["stage space", "stage upload 1"])),
        (
            5,
            staged(&["stage space", "stage upload 1", "stage verify"]),
        ),
        (
            6,
            staged(&[
                "stage space",
                "stage upload 1",
                "stage verify",
                "stage space",
            ]),
        ),
    ] {
        let beats = Beats::new(lost_at);
        let fake = FakeSite::new(&[], Vec::new());
        let run = Run {
            plan: &plan,
            beats: Some(&beats),
            staging: true,
        };
        let executed = execute(&fake, probe.clone(), run, &Events::default()).await;
        for slug in ["akismet", "basic"] {
            assert_eq!(
                result(&executed.report, slug),
                (Outcome::Blocked, Some(Code::SiteLocked)),
                "{slug} lost at {lost_at}"
            );
        }
        assert_eq!(
            executed.lock_lost.as_deref(),
            Some("the site lock was taken over by another run")
        );
        assert_eq!(staging_ops(&fake), ops, "lost at {lost_at}");
        assert_eq!(plugin_ops(&fake), Vec::<String>::new());
    }
    // Lost before the create: nothing is created.
    let beats = Beats::new(1);
    let fake = FakeSite::new(&[], Vec::new());
    let run = Run {
        plan: &plan,
        beats: Some(&beats),
        staging: true,
    };
    let executed = execute(&fake, probe.clone(), run, &Events::default()).await;
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    assert!(fake.ops().is_empty(), "{:?}", fake.ops());
    // A lock that holds is kept before every staging call (no call starts
    // more than one call's time after a keep), then at the install
    // step's start, before its command and before its re-read.
    let packages = vec![package(dir.path(), "akismet", "2.0")];
    let req = install_req(packages, IfInstalled::Fail, None);
    let plan = bound(req, &[], &probe, PlanOptions::default(), |_| {});
    let fake = FakeSite::new(&[], Vec::new());
    let marking = Marking(&fake);
    let staging = StagingSite::new(&probe, &site(|_| {})).map_err(|e| SiteError::from(&e));
    let session = Session::new(&fake, probe, Duration::from_secs(60));
    let executed = Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &NullReporter,
        Retries::NONE,
    )
    .with_staging(staging)
    .with_heartbeat(&marking)
    .execute()
    .await;
    assert_eq!(result(&executed.report, "akismet"), (Outcome::Done, None));
    // The ownership step that follows keeps the lock too.
    let ops = fake.ops();
    let want = [
        "beat",
        "stage create",
        "beat",
        "stage space",
        "beat",
        "stage upload 1",
        "beat",
        "stage verify",
        "beat",
        "list",
        "beat",
        "install akismet",
        "beat",
        "list",
        "beat",
    ];
    assert!(ops.starts_with(&want.map(String::from)), "{ops:?}");
}

#[tokio::test]
async fn an_executor_without_usable_staging_settings_blocks_installs() {
    let dir = tempfile::tempdir().unwrap();
    let probe = probed(None).await;
    let packages = vec![package(dir.path(), "akismet", "2.0")];
    let req = install_req(packages, IfInstalled::Fail, None);
    let plan = bound(req, &[], &probe, PlanOptions::default(), |_| {});
    let fake = FakeSite::new(&[], Vec::new());
    let run = Run {
        plan: &plan,
        beats: None,
        staging: false,
    };
    let executed = execute(&fake, probe.clone(), run, &Events::default()).await;
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::InvalidInput))
    );
    assert!(fake.ops().is_empty());
    // A checksum tool apvm cannot run: its staging error.
    let mut unusable = probe.clone();
    unusable.host.checksum = Some("sha256sum".into());
    let error = StagingSite::new(&unusable, &site(|_| {})).unwrap_err();
    let session = Session::new(&fake, probe, Duration::from_secs(60));
    let executed = Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &NullReporter,
        Retries::NONE,
    )
    .with_staging(Err(SiteError::from(&error)))
    .execute()
    .await;
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::StagingFailed))
    );
    assert!(fake.ops().is_empty());
}

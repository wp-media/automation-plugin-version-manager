//! End-to-end tests of the time limits of a build ([`BuildLimits`]) through the
//! public `Apvm::build` and `Apvm::warm_cache`: real git and builder
//! commands on a local repository, no network.
//!
//! The limit is an hour and the test moves tokio's clock past it at the
//! moment under test ([`jump`]), so how fast the machine is does not matter
//! (see [`test_support`]).
//!
//! Requires `git` and `sh` in `PATH`, so the file is Unix-gated.
#![cfg(unix)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use apvm_core::build::plugins::{BuildArtifact, Builder, VersionRequirement};
use apvm_core::build::progress::{BuildPhase, BuildStep};
use apvm_core::commands::BuildCommand;
use apvm_core::projects::Project;
use apvm_core::{
    Apvm, BuildContext, BuildEvent, BuildLimits, BuildOutput, BuildPackageRequest, BuildRequest,
    CacheMaintenance, ClosureReporter, Config, Error, ForkApproval, InstallBuildRequest,
    LocalSource, NullReporter, ProgressReporter, Result, WarmRequest,
};
use apvm_process::test_support::{self, during, jump};
use apvm_sites::Targets;
use apvm_sites::ops::model::IfInstalled;
use apvm_sites::test_support::FakeSite;
use tempfile::TempDir;
use tokio::sync::Notify;

const HOUR: Duration = Duration::from_secs(3600);

/// An hour for the build, nothing for its steps.
const ONE_HOUR: BuildLimits = BuildLimits {
    build: Some(HOUR),
    step: None,
};

/// The shell script of a fixture's only step, given the fixture's directory.
type Script = fn(&Path) -> String;

/// Runs `script` as its only step, which packages `plugin.zip`.
struct ScriptBuilder {
    script: String,
    /// How long its hook after the last step takes, in tokio's time.
    hook: Duration,
}

impl Builder for ScriptBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn plugin_slug(&self, _: Option<&str>) -> Option<&'static str> {
        Some("src")
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        vec![BuildStep::new("package", self.script.clone())]
    }
    fn post_build_hook(
        &self,
        _: &BuildContext,
        _: &str,
        _: &[&str],
        _: &dyn ProgressReporter,
    ) -> Result<()> {
        jump(self.hook);
        Ok(())
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(vec![BuildArtifact {
            variant_id: None,
            source_path: "plugin.zip".to_string(),
            target_name: "plugin.zip".to_string(),
        }])
    }
}

/// The script that packages the checked-out `f`.
fn package_f(_: &Path) -> String {
    "cp f plugin.zip".to_string()
}

/// Run git in `dir`.
fn git(dir: &Path, args: &[&str]) {
    let identity = ["-c", "user.email=test@apvm.dev", "-c", "user.name=test"];
    let out = apvm_core::git::command()
        .args(identity)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to spawn git");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?} failed: {stderr}");
}

/// A project `src` over a scratch repository, its cache and output directory.
struct Fixture {
    root: PathBuf,
    apvm: Apvm,
}

impl Fixture {
    /// The project in the empty directory `root`, built with `script`, its
    /// hook taking `hook`.
    fn new(root: &Path, script: Script, hook: Duration) -> Self {
        let repo = root.join("repo");
        for dir in [&repo, &root.join("out")] {
            std::fs::create_dir(dir).unwrap();
        }
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(repo.join("f"), "content").unwrap();
        git(&repo, &["add", "f"]);
        git(&repo, &["commit", "-qm", "one"]);
        let mut apvm = Apvm::new_empty(Config::new(root.join("cache"))).unwrap();
        apvm.register_project(Project {
            name: "src".to_string(),
            repo_url: repo.to_string_lossy().to_string(),
            owner: "test".to_string(),
            repo: "fixture".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: false,
            builder: Box::new(ScriptBuilder {
                script: script(root),
                hook,
            }),
        });
        Self {
            root: root.to_path_buf(),
            apvm,
        }
    }

    /// A path inside the fixture.
    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// A build of `main` into `out`, limited to an hour.
    fn build(&self) -> BuildRequest {
        BuildRequest::new("src", "branch:main", self.path("out"))
            .version(Some("1.0.0".to_string()))
            .limits(ONE_HOUR)
    }

    /// The same from the repository as a local one.
    fn local_build(&self) -> BuildRequest {
        let source = LocalSource::new(self.path("repo"));
        BuildRequest::new("src", "main", self.path("out"))
            .version(Some("1.0.0".to_string()))
            .local(Some(source))
            .fork_approval(ForkApproval::Any)
            .limits(ONE_HOUR)
    }

    /// A warm of `main`, limited to an hour.
    fn warm(&self) -> WarmRequest {
        WarmRequest::new("src", "branch:main")
            .version(Some("1.0.0".to_string()))
            .limits(ONE_HOUR)
    }

    /// What an install builds: `main`, of a local clone if `local`. Its
    /// limits are not the caller's to set.
    fn package(&self, local: bool) -> BuildPackageRequest {
        let source = local.then(|| LocalSource::new(self.path("repo")));
        BuildPackageRequest::new("src", "main")
            .version(Some("1.0.0".to_string()))
            .local(source)
            .fork_approval(ForkApproval::Any)
    }

    /// The number of files in the output directory.
    fn delivered(&self) -> usize {
        std::fs::read_dir(self.path("out")).unwrap().count()
    }

    /// The number of builds in the cache.
    fn cached(&self) -> u64 {
        let usage = CacheMaintenance::new(self.path("cache")).usage().unwrap();
        usage.map_or(0, |usage| usage.build_count)
    }

    /// Hold the cache's lock, as another process does, until dropped.
    fn lock_cache(&self) -> File {
        let lock = File::create(self.path("cache/.apvm.lock")).unwrap();
        lock.lock().unwrap();
        lock
    }
}

/// Run `test` with a [`Fixture`] of `script` and `hook`
/// ([`test_support::must_end`]). The directory is removed last: a stopped
/// build's cache work goes on in blocking threads, which dropping the runtime
/// waits for.
fn with_fixture(script: Script, hook: Duration, test: impl AsyncFnOnce(Fixture) + Send + 'static) {
    test_support::must_end(move || {
        let root = TempDir::new().unwrap();
        let test = async { test(Fixture::new(root.path(), script, hook)).await };
        test_support::runtime().block_on(test);
    });
}

/// Check that `result` is the build limit of an hour, reached.
fn assert_timed_out(result: Result<BuildOutput>) {
    assert_timed_out_in(None, result);
}

/// Check that `result` is a limit of an hour, reached: the one of `expected`,
/// a step, or of the build (`None`).
fn assert_timed_out_in(expected: Option<&str>, result: Result<BuildOutput>) {
    assert_reached(HOUR, expected, result);
}

/// Check that `result` is the limit `reached`, of the step `expected` or of
/// the build (`None`).
fn assert_reached<T>(reached: Duration, expected: Option<&str>, result: Result<T>) {
    match result {
        Err(Error::BuildTimedOut { limit, step }) => {
            assert_eq!((limit, step.as_deref()), (reached, expected));
        }
        other => panic!("not timed out: {:?}", other.map(drop)),
    }
}

/// A script that records its directory in `place`, then runs for a minute
/// with a process of its own (their PIDs in `pids`).
fn endless(root: &Path) -> String {
    let heartbeat = test_support::heartbeat(&root.join("beats"), &root.join("pids"));
    format!("pwd > '{}'; {heartbeat}", root.join("place").display())
}

/// [`check_stopped_by`] the limit of the build.
async fn check_stopped_in_its_step(
    fixture: &Fixture,
    build: impl Future<Output = Result<BuildOutput>>,
) {
    check_stopped_by(None, fixture, build).await;
}

/// [`check_stopped_at`] an hour.
async fn check_stopped_by(
    expected: Option<&str>,
    fixture: &Fixture,
    build: impl Future<Output = Result<BuildOutput>>,
) {
    check_stopped_at(HOUR, expected, fixture, build).await;
}

/// Run `build` ([`endless`]) until its step runs, let the time to its `limit`
/// pass, and check the error (`expected`: see [`assert_reached`]) and what is
/// left when it arrives.
async fn check_stopped_at<T>(
    limit: Duration,
    expected: Option<&str>,
    fixture: &Fixture,
    build: impl Future<Output = Result<T>>,
) {
    let pids = fixture.path("pids");
    let stopped = async {
        let result = build.await;
        let place = std::fs::read_to_string(fixture.path("place")).unwrap_or_default();
        let checkout = Path::new(place.trim_end());
        // Looked at in the same poll that returned the error.
        (result, checkout.parent().is_some_and(Path::exists))
    };
    let time_passes = async {
        // The step and the heartbeat it started.
        test_support::lines_written(&pids, 2).await;
        jump(limit);
    };

    let (result, workspace_left) = during(stopped, time_passes).await;

    assert_reached(limit, expected, result);
    assert!(!workspace_left, "the workspace is still there");
    if test_support::tree_visible() {
        let pids = test_support::recorded_pids(&pids);
        assert_eq!(pids.len(), 2, "the step and its heartbeat");
        test_support::assert_all_gone(pids, "a process of the build").await;
    }
    assert_eq!(fixture.delivered(), 0);
    assert_eq!(fixture.cached(), 0);
}

#[test]
fn a_build_is_stopped_at_its_limit() {
    with_fixture(endless, Duration::ZERO, async |fixture: Fixture| {
        let build = fixture.apvm.build(fixture.build(), &NullReporter);
        check_stopped_in_its_step(&fixture, build).await;
    });
}

#[test]
fn a_local_build_is_stopped_at_its_limit() {
    with_fixture(endless, Duration::ZERO, async |fixture: Fixture| {
        let build = fixture.apvm.build(fixture.local_build(), &NullReporter);
        check_stopped_in_its_step(&fixture, build).await;
    });
}

#[test]
fn a_warm_is_stopped_at_its_limit() {
    with_fixture(endless, Duration::ZERO, async |fixture: Fixture| {
        let warm = fixture.apvm.warm_cache(fixture.warm(), &NullReporter);
        check_stopped_in_its_step(&fixture, warm).await;
    });
}

#[test]
fn a_step_is_stopped_at_its_own_limit_in_every_pipeline() {
    let limits = BuildLimits {
        build: Some(HOUR * 2),
        step: Some(HOUR),
    };
    with_fixture(endless, Duration::ZERO, async move |fixture: Fixture| {
        let request = fixture.build().limits(limits);
        let build = fixture.apvm.build(request, &NullReporter);
        check_stopped_by(Some("package"), &fixture, build).await;
    });
    with_fixture(endless, Duration::ZERO, async move |fixture: Fixture| {
        let request = fixture.local_build().limits(limits);
        let build = fixture.apvm.build(request, &NullReporter);
        check_stopped_by(Some("package"), &fixture, build).await;
    });
    with_fixture(endless, Duration::ZERO, async move |fixture: Fixture| {
        let request = fixture.warm().limits(limits);
        let warm = fixture.apvm.warm_cache(request, &NullReporter);
        check_stopped_by(Some("package"), &fixture, warm).await;
    });
}

#[test]
fn a_build_limit_shorter_than_the_step_limit_comes_first() {
    let limits = BuildLimits {
        build: Some(HOUR),
        step: Some(HOUR * 2),
    };
    with_fixture(endless, Duration::ZERO, async move |fixture: Fixture| {
        let request = fixture.build().limits(limits);
        let build = fixture.apvm.build(request, &NullReporter);
        check_stopped_by(None, &fixture, build).await;
    });
}

#[test]
fn a_build_command_run_directly_keeps_the_build_limit() {
    // Long enough to be stopped, short enough to fail soon if it is not.
    let slow = |_: &Path| "sleep 5; cp f plugin.zip".to_string();
    with_fixture(slow, Duration::ZERO, async |fixture: Fixture| {
        let Apvm {
            github,
            registry,
            config,
            ..
        } = &fixture.apvm;
        let command = BuildCommand::new(github, registry, config, None);
        let hour_passes = ClosureReporter::new(|event: &BuildEvent| {
            if matches!(event, BuildEvent::StepStarted { .. }) {
                jump(HOUR);
            }
        });
        let stopped = command.execute(fixture.build(), &hour_passes, false).await;
        assert_timed_out(stopped);

        let zero = BuildLimits {
            build: Some(Duration::ZERO),
            step: None,
        };
        let request = fixture.build().limits(zero);
        let refused = command.execute(request, &NullReporter, false).await;
        let err = refused.map(|output| output.commit).unwrap_err();
        assert!(matches!(err, Error::Config(_)), "{err:?}");
        assert_eq!(fixture.delivered(), 0);
    });
}

#[test]
fn a_build_delivered_after_its_limit_succeeds() {
    // The limit passes while the last hook runs, which nothing can interrupt.
    with_fixture(package_f, HOUR * 2, async |fixture: Fixture| {
        for request in [fixture.build(), fixture.local_build()] {
            let start = tokio::time::Instant::now();
            let output = fixture.apvm.build(request, &NullReporter).await.unwrap();
            assert!(start.elapsed() >= HOUR * 2, "control: the limit passed");
            assert!(output.result.artifacts[0].path.is_file());
        }
        assert_eq!(fixture.cached(), 1, "the registry build is cached as usual");
    });
}

/// Run `build`, letting two hours pass once its artifacts are built and it
/// waits for something (the cache write: nothing else comes after).
///
/// # Returns
///
/// Its result and warnings.
async fn hours_pass_once_built(
    build: impl AsyncFnOnce(&dyn ProgressReporter) -> Result<BuildOutput>,
) -> (Result<BuildOutput>, Vec<String>) {
    let (built, warnings) = (Notify::new(), Mutex::new(Vec::new()));
    let reporter = ClosureReporter::new(|event: &BuildEvent| match event {
        BuildEvent::BuildSucceeded { .. } => built.notify_one(),
        BuildEvent::Warning(text) => warnings.lock().unwrap().push(text.clone()),
        _ => {}
    });
    let hours_pass = async {
        built.notified().await;
        jump(HOUR * 2);
    };
    let result = during(build(&reporter), hours_pass).await;
    (result, warnings.into_inner().unwrap())
}

#[test]
fn the_cache_write_of_a_delivered_build_does_not_count_but_a_warms_does() {
    with_fixture(package_f, Duration::ZERO, async |fixture: Fixture| {
        let apvm = &fixture.apvm;

        // Both writes wait for the lock while the two hours pass.
        let lock = fixture.lock_cache();
        let build =
            async |reporter: &dyn ProgressReporter| apvm.build(fixture.build(), reporter).await;
        let (built, warnings) = hours_pass_once_built(build).await;
        let warm =
            async |reporter: &dyn ProgressReporter| apvm.warm_cache(fixture.warm(), reporter).await;
        let (warmed, _) = hours_pass_once_built(warm).await;
        drop(lock);

        let output = built.expect("delivered, so not timed out");
        assert!(output.result.artifacts[0].path.is_file());
        assert!(
            warnings.iter().any(|w| w.contains("may not be cached")),
            "control: the write was still waiting: {warnings:?}"
        );
        assert_timed_out(warmed);
    });
}

#[test]
fn a_warm_whose_cache_write_waits_too_long_is_stopped() {
    let limits = BuildLimits {
        build: None,
        step: Some(HOUR),
    };
    with_fixture(package_f, Duration::ZERO, async move |fixture: Fixture| {
        let lock = fixture.lock_cache();
        let warm = async |reporter: &dyn ProgressReporter| {
            let request = fixture.warm().limits(limits);
            fixture.apvm.warm_cache(request, reporter).await
        };
        let (warmed, _) = hours_pass_once_built(warm).await;
        drop(lock);
        assert_timed_out_in(Some("write the cache"), warmed);
    });
}

/// Build `main` with `limits`, the clone and the checkout taking 40 minutes
/// each.
async fn build_in_80_minutes(fixture: &Fixture, limits: BuildLimits) -> Result<BuildOutput> {
    let (cloning, checking_out) = (Notify::new(), Notify::new());
    let reporter = ClosureReporter::new(|event: &BuildEvent| match event {
        BuildEvent::PhaseStarted { phase, .. } if *phase == BuildPhase::Clone => {
            cloning.notify_one();
        }
        BuildEvent::PhaseStarted { phase, .. } if *phase == BuildPhase::Checkout => {
            checking_out.notify_one();
        }
        _ => {}
    });
    let time_passes = async {
        for started in [&cloning, &checking_out] {
            started.notified().await;
            jump(HOUR * 2 / 3);
        }
    };
    let request = fixture.build().limits(limits);
    during(fixture.apvm.build(request, &reporter), time_passes).await
}

#[test]
fn the_build_limit_ends_a_build_whose_steps_are_all_in_time() {
    with_fixture(package_f, Duration::ZERO, async |fixture: Fixture| {
        let mut limits = BuildLimits {
            build: Some(HOUR),
            step: Some(HOUR),
        };
        assert_timed_out(build_in_80_minutes(&fixture, limits).await);
        assert_eq!(fixture.delivered(), 0);

        limits.build = None;
        let built = build_in_80_minutes(&fixture, limits).await;
        assert!(built.is_ok(), "control: every step is in time");
    });
}

/// Hold `lock` on a thread until the returned sender is dropped, but at most
/// ten seconds of real time. The thread returns whether it was in time.
fn hold_for_a_while(lock: File) -> (mpsc::Sender<()>, JoinHandle<bool>) {
    let (release, released) = mpsc::channel();
    let holding = std::thread::spawn(move || {
        let waited = released.recv_timeout(Duration::from_secs(10));
        drop(lock);
        waited == Err(mpsc::RecvTimeoutError::Disconnected)
    });
    (release, holding)
}

#[test]
fn opening_the_cache_counts_for_the_limit() {
    // Creating a missing cache waits for its lock. Nothing can end this
    // build before the lock is free, so a short real limit is safe here.
    with_fixture(package_f, Duration::ZERO, async |mut fixture: Fixture| {
        fixture.apvm.config.cache_dir = fixture.path("other");
        std::fs::create_dir(fixture.path("other")).unwrap();
        let lock = File::create(fixture.path("other/.apvm.lock")).unwrap();
        lock.lock().unwrap();
        let (release, holding) = hold_for_a_while(lock);
        let limits = BuildLimits {
            build: Some(Duration::from_millis(100)),
            step: None,
        };

        let request = fixture.build().limits(limits);
        let result = fixture.apvm.build(request, &NullReporter).await;
        drop(release);

        assert!(holding.join().unwrap(), "the build waited for the lock");
        let err = result.map(|output| output.commit).unwrap_err();
        assert!(matches!(err, Error::BuildTimedOut { .. }), "{err:?}");
        assert_eq!(fixture.delivered(), 0);
    });
}

#[test]
fn a_limit_of_zero_is_refused_before_any_work() {
    with_fixture(package_f, Duration::ZERO, async |mut fixture: Fixture| {
        fixture.apvm.config.cache_dir = fixture.path("unopened");
        let events = Mutex::new(0);
        let reporter = ClosureReporter::new(|_: &BuildEvent| *events.lock().unwrap() += 1);
        let zero = Some(Duration::ZERO);
        let build = BuildLimits {
            build: zero,
            step: None,
        };
        let step = BuildLimits {
            build: None,
            step: zero,
        };

        for limits in [build, step] {
            let apvm = &fixture.apvm;
            let results = [
                apvm.build(fixture.build().limits(limits), &reporter).await,
                apvm.build(fixture.local_build().limits(limits), &reporter)
                    .await,
                apvm.warm_cache(fixture.warm().limits(limits), &reporter)
                    .await,
            ];
            for result in results {
                let err = result.map(|output| output.commit).unwrap_err();
                assert!(matches!(err, Error::Config(_)), "{err:?}");
            }
        }
        assert_eq!(*events.lock().unwrap(), 0, "nothing was started");
        assert!(
            !fixture.path("unopened").exists(),
            "the cache was not opened"
        );
    });
}

// ---- the default limits -----------------------------------------------------

/// Check that what `start` starts, without limits of its own, is stopped once
/// its step has run for half an hour.
fn stopped_by_default(start: impl AsyncFnOnce(&Fixture) -> Result<()> + Send + 'static) {
    with_fixture(endless, Duration::ZERO, async move |fixture: Fixture| {
        check_stopped_at(HOUR / 2, Some("package"), &fixture, start(&fixture)).await;
    });
}

#[test]
fn a_build_or_warm_without_limits_gets_the_default_ones() {
    let version = || Some("1.0.0".to_string());
    stopped_by_default(async move |fixture| {
        let request = BuildRequest::new("src", "branch:main", fixture.path("out"));
        let build = fixture
            .apvm
            .build(request.version(version()), &NullReporter);
        build.await.map(drop)
    });
    stopped_by_default(async move |fixture| {
        let request = BuildRequest::new("src", "main", fixture.path("out"))
            .version(version())
            .local(Some(LocalSource::new(fixture.path("repo"))))
            .fork_approval(ForkApproval::Any);
        fixture.apvm.build(request, &NullReporter).await.map(drop)
    });
    stopped_by_default(async move |fixture| {
        let request = WarmRequest::new("src", "branch:main").version(version());
        let warm = fixture.apvm.warm_cache(request, &NullReporter);
        warm.await.map(drop)
    });
    stopped_by_default(async |fixture| {
        let out = fixture.path("out");
        let apvm = &fixture.apvm;
        let build = apvm.build_from_branch("src", Some("1.0.0"), "main", None, out, &NullReporter);
        build.await.map(drop)
    });
}

#[test]
fn an_installs_build_gets_the_default_limits() {
    for local in [false, true] {
        stopped_by_default(async move |fixture| {
            let request = fixture.package(local);
            let build = fixture.apvm.build_package(request, &NullReporter);
            build.await.map(drop)
        });
    }
}

#[test]
fn an_install_whose_build_reaches_its_limit_changes_no_site() {
    stopped_by_default(async |fixture| {
        // A reinstall: applied, it would remove the active plugin first.
        let site = FakeSite::new(&[("src", "active")]);
        let hints = fixture.apvm.plugin_hints()?;
        let manager = apvm_sites::test_support::manager(&[("shop", &site)], hints)?;
        let targets = Targets::new().with_sites(["shop"]);
        let request = InstallBuildRequest::new(fixture.package(false), targets)
            .policy(IfInstalled::Reinstall);
        site.queue_probes(1);

        let quiet = &apvm_sites::NullReporter;
        let install = fixture
            .apvm
            .install_build(&manager, request, &NullReporter, quiet);
        let result = install.await.map(drop);

        let error = result.as_ref().expect_err("stopped");
        assert_eq!(apvm_core::deploy::error_code(error), "build_timed_out");
        assert_eq!(site.status("src"), "active");
        // Everything an install does to a site starts with its staging.
        let changes = ["stage", "uninstall", "install", "activate"];
        let ops = site.ops();
        assert!(!ops.is_empty(), "control: the site was planned");
        let changed = |op: &String| changes.iter().any(|change| op.starts_with(change));
        assert!(!ops.iter().any(changed), "{ops:?}");
        result
    });
}

/// Build `main` with the default limits, its clone, checkout and only step
/// taking `each`.
async fn build_in_three(fixture: &Fixture, each: Duration) -> Result<BuildOutput> {
    let reporter = ClosureReporter::new(|event: &BuildEvent| {
        let slow = match event {
            BuildEvent::PhaseStarted { phase, .. } => {
                matches!(phase, BuildPhase::Clone | BuildPhase::Checkout)
            }
            event => matches!(event, BuildEvent::StepStarted { .. }),
        };
        if slow {
            jump(each);
        }
    });
    let request = BuildRequest::new("src", "branch:main", fixture.path("out"))
        .version(Some("1.0.0".to_string()));
    fixture.apvm.build(request, &reporter).await
}

#[test]
fn a_build_whose_steps_are_all_in_time_ends_after_an_hour_by_default() {
    let minutes = |count: u64| Duration::from_secs(count * 60);
    with_fixture(package_f, Duration::ZERO, async move |fixture: Fixture| {
        let stopped = build_in_three(&fixture, minutes(25)).await;
        assert_reached(HOUR, None, stopped);
        assert_eq!(fixture.delivered(), 0);

        let built = build_in_three(&fixture, minutes(15)).await;
        assert!(built.is_ok(), "control: 45 minutes are in time");
    });
}

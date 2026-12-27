//! A stopped build leaves nothing behind, wherever it is stopped: its
//! processes are gone, its temporary directories are removed, nothing writes
//! to the output directory any more, the cache holds whole builds only, no
//! build lock is held, and a retry into the same directory succeeds.
//!
//! Every test runs in a process of its own whose temp directory is private
//! ([`in_own_temp`]): whatever a build leaves there is found, under any name,
//! and other tests are not in the way. No test depends on the machine's
//! speed: tokio's clock is moved past a limit once the build is where the
//! test wants it ([`jump`]). Hermetic: git and `sh` only, GitHub is a fake.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::Poll;
use std::time::Duration;

use apvm_config::Config;
use apvm_storage::{BuildClaim, BuildKey, BuildLocks, VerifyMode};
use tempfile::TempDir;
use tokio::sync::Notify;

use super::delivery_tests::{Fixture, RELEASE, SourceBuilder};
use super::{BuildCommand, BuildOutput, BuildRequest};
use crate::BuildLimits;
use crate::build::progress::{
    BuildEvent, BuildPhase, ClosureReporter, NullReporter, ProgressReporter,
};
use crate::commands::{ForkApproval, LocalSource};
use crate::error::{Error, Result};
use crate::git::testutil::{commit_change, git_stdout};
use crate::github::ReleaseAsset;
use crate::github::fake::client_routes;
use crate::process::test_support::{self, during, jump, must_end, runtime};

const HOUR: Duration = Duration::from_secs(3600);

/// Set (to `1`) only in the process a test runs its body in.
const CHILD_ENV: &str = "APVM_TEST_STOPPED_BUILD";

/// What `f` holds on the `main` branch of the [`Fixture`]'s repository.
const MAIN: &str = "three";

/// No name and no content.
const NOTHING: [&str; 0] = [];

/// The route of the [`release`] `v1.0.0`.
const RELEASE_ROUTE: &str = "/repos/test/repo/releases/tags/v1.0.0";

// ---- the stage --------------------------------------------------------------

/// Run `test`, the body of this module's test `name`, in a process of its own
/// ([`in_own_temp_of`]).
fn in_own_temp(name: &str, test: impl FnOnce() + Send + 'static) {
    in_own_temp_of(module_path!(), name, test);
}

/// Run `test`, the body of the test `name` in the module `path`
/// (`module_path!()`), in a process of its own with an empty temp directory; a
/// hanging test fails.
pub(super) fn in_own_temp_of(path: &str, name: &str, test: impl FnOnce() + Send + 'static) {
    if std::env::var_os(CHILD_ENV).is_some() {
        return must_end(test);
    }
    let temp = TempDir::new().unwrap();
    let (_, module) = path.split_once("::").unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
        .env(CHILD_ENV, "1")
        .env("TMPDIR", temp.path())
        // Lets `Stage` configure git for this process alone.
        .env("GIT_CONFIG_GLOBAL", temp.path().join(GIT_CONFIG))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success(), "{stdout}\n{stderr}");
    // Guards against a name that matched nothing (0 tests also passes).
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

/// The name of the test process's git configuration, in its temp directory.
const GIT_CONFIG: &str = "gitconfig";

/// Where a build stalls while [`Stage::stall`] asks for it.
#[derive(Clone, Copy, PartialEq)]
enum StallsIn {
    /// The remote's side of the clone.
    Clone,
    /// The setup step.
    Setup,
    /// The build step.
    Build,
    /// Nowhere.
    Nothing,
}

/// The project, its cache and an output directory, all in the private temp
/// directory, and what was there before any build ran.
struct Stage {
    fixture: Fixture,
    out: TempDir,
    /// Files the stalled processes read and write.
    marks: TempDir,
    /// The names in the temp directory before the first build.
    before: BTreeSet<OsString>,
}

impl Stage {
    /// A project whose builds can be made to stall in `place`.
    fn new(place: StallsIn) -> Self {
        let marks = TempDir::new().unwrap();
        let stall = stalling_script(marks.path());
        let script = |at| (place == at).then(|| stall.clone());
        let builder = SourceBuilder {
            setup: script(StallsIn::Setup),
            before_package: script(StallsIn::Build).unwrap_or_default(),
            ..SourceBuilder::default()
        };
        let config = std::env::temp_dir().join(GIT_CONFIG);
        std::fs::write(&config, "").unwrap();
        if let Some(script) = script(StallsIn::Clone) {
            configure_clone_hook(&config, marks.path(), &script);
        }
        let mut stage = Self {
            fixture: Fixture::building(None, builder),
            out: TempDir::new().unwrap(),
            marks,
            before: BTreeSet::new(),
        };
        stage.before = stage.in_temp();
        stage
    }

    /// The names in the temp directory now.
    fn in_temp(&self) -> BTreeSet<OsString> {
        let entries = std::fs::read_dir(std::env::temp_dir()).unwrap();
        entries.map(|entry| entry.unwrap().file_name()).collect()
    }

    /// What builds put in the temp directory and did not remove.
    fn left_in_temp(&self) -> Vec<OsString> {
        let now = self.in_temp();
        now.difference(&self.before).cloned().collect()
    }

    /// Whether builds stall from now on.
    fn stall(&self, stall: bool) {
        let flag = self.marks.path().join(STALL);
        if stall {
            std::fs::write(flag, "").unwrap();
        } else {
            std::fs::remove_file(flag).unwrap();
        }
    }

    /// A request for `git_ref` into the output directory.
    fn request(&self, git_ref: &str) -> BuildRequest {
        BuildRequest::new("test", git_ref, self.out.path())
    }

    /// A request for the local repository with its uncommitted changes.
    fn uncommitted(&self) -> BuildRequest {
        let source = LocalSource::new(self.fixture.origin.path()).uncommitted(true);
        self.request("HEAD")
            .local(Some(source))
            .fork_approval(ForkApproval::Any)
    }

    /// Give `test` the command that builds and warms with this stage's cache.
    async fn with_command<T>(&self, test: impl AsyncFnOnce(BuildCommand<'_>) -> T) -> T {
        let release = release();
        let github = client_routes(&[(RELEASE_ROUTE, 200, &release)]);
        let config = Config::new(self.fixture.cache.path().to_path_buf());
        let store = Some(Arc::clone(&self.fixture.store));
        let command = BuildCommand::new(&github, &self.fixture.registry, &config, store);
        test(command.with_asset_download(download)).await
    }

    /// Run `request`, letting an hour pass, the limit of a step, once a
    /// process of it stalls. Check that it ended in `step` and that neither
    /// its processes nor its directories are left.
    fn stop_stalled(&self, step: &str, request: BuildRequest, warm: bool) {
        let pids = self.marks.path().join(PIDS);
        self.stall(true);
        let run = self.with_command(async |command| {
            let stopped = async {
                let result = command.execute(step_hour(request), &NullReporter, warm);
                // Looked at in the same poll that returned the error.
                (result.await, self.left_in_temp())
            };
            let mut running = vec![];
            let hour_passes = async {
                test_support::lines_written(&pids, STALLED).await;
                running = self.left_in_temp();
                jump(HOUR);
            };
            let (result, left) = during(stopped, hour_passes).await;
            assert_stopped_in(step, result);
            assert_eq!(left, NOTHING, "still there when the build ended");
            assert!(!running.is_empty(), "control: it had a workspace");
            if test_support::tree_visible() {
                let pids = test_support::recorded_pids(&pids);
                test_support::assert_all_gone(pids, "a process of the build").await;
            }
        });
        runtime().block_on(run);
        std::fs::remove_file(&pids).unwrap();
        self.stall(false);
    }

    /// Check what a build stopped before its delivery must leave, now that
    /// its runtime, and so its last thread, ended.
    fn assert_untouched(&self) {
        assert_eq!(self.left_in_temp(), NOTHING);
        assert_eq!(self.delivered(), []);
        assert_eq!(self.cached_contents(), NOTHING);
        self.assert_no_build_lock("stopped");
    }

    /// Check that `request` now builds, delivers `content` alone and, if it
    /// is one to `cache`, caches it.
    fn assert_builds(&self, request: BuildRequest, content: &str, cache: bool) {
        let cached = self.cached_contents();
        let build =
            self.with_command(async |command| command.execute(request, &NullReporter, false).await);
        runtime().block_on(build).unwrap();
        assert_eq!(self.delivered(), [("plugin.zip".into(), content.into())]);
        assert_eq!(self.left_in_temp(), NOTHING);
        let mut expected = cached;
        if cache {
            expected.push(content.to_string());
        }
        assert_eq!(self.cached_contents(), expected);
    }

    /// The names and contents in the output directory, sorted.
    fn delivered(&self) -> Vec<(String, String)> {
        let read = |path: PathBuf| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&path).unwrap())
        };
        let entries = std::fs::read_dir(self.out.path()).unwrap();
        let mut files: Vec<_> = entries.map(|entry| read(entry.unwrap().path())).collect();
        files.sort();
        files
    }

    /// The contents of every build's and release's files in the cache, after
    /// checking that each is there with its recorded checksum.
    fn cached_contents(&self) -> Vec<String> {
        let store = &self.fixture.store;
        assert_eq!(store.verify(VerifyMode::Checksum).unwrap(), []);
        let builds = store.list_builds(None, None).unwrap().into_iter();
        let releases = store.list_releases("test").unwrap().into_iter();
        let files = builds
            .flat_map(|build| build.artifacts)
            .chain(releases.flat_map(|release| release.assets));
        let mut contents: Vec<_> = files
            .map(|file| std::fs::read_to_string(file.path).unwrap())
            .collect();
        contents.sort();
        contents
    }

    /// Ask for the right to build `main` at version 1.0.0.
    fn claim(&self) -> BuildClaim {
        let commit = git_stdout(self.fixture.origin.path(), &["rev-parse", "main"]);
        let key = BuildKey::new("test", "1.0.0", &commit).unwrap();
        self.fixture.store.claim_build(&key, &[None]).unwrap()
    }

    /// Cache version 1.0.0 of `main`, which is at `commit`.
    fn cache_main(&self, commit: &str) {
        let source = apvm_storage::BuildSource::Branch("main".to_string());
        let metadata = apvm_storage::BuildMetadata::new("test", "1.0.0", source, commit, None);
        let file = apvm_storage::SourceArtifact {
            variant_id: None,
            path: self.fixture.origin.path().join("f"),
            target_name: "plugin.zip".to_string(),
        };
        self.fixture.store.store(&metadata, &[file]).unwrap();
    }

    /// Check that nobody holds a build lock, of any build.
    fn assert_no_build_lock(&self, when: &str) {
        let locks = self.fixture.cache.path().join(".apvm-locks");
        for entry in std::fs::read_dir(locks).into_iter().flatten() {
            let file = File::open(entry.unwrap().path()).unwrap();
            assert!(file.try_lock().is_ok(), "{when}: a build lock is held");
        }
    }

    /// Hold the cache's lock, as another process does, until dropped.
    fn lock_cache(&self) -> File {
        let lock = File::create(self.fixture.cache.path().join(".apvm.lock")).unwrap();
        lock.lock().unwrap();
        lock
    }
}

/// The file in [`Stage::marks`] whose presence makes builds stall.
const STALL: &str = "stall";

/// The file in [`Stage::marks`] with the PIDs of the stalled processes.
const PIDS: &str = "pids";

/// How many processes stall: the script, its heartbeat and four writers.
const STALLED: usize = 6;

/// Shell code that, while [`STALL`] is in `marks`, runs for a minute with a
/// heartbeat and four processes that keep creating files in the current
/// directory (their PIDs in [`PIDS`]).
fn stalling_script(marks: &Path) -> String {
    let pids = marks.join(PIDS);
    let heartbeat = test_support::heartbeat(&marks.join("beats"), &pids);
    format!(
        "if [ -e '{}' ]; then\n\
         for writer in 1 2 3 4; do\n\
         ( i=0; while [ $i -lt 100000 ]; do : > \"left-$writer-$i\"; i=$((i + 1)); done ) &\n\
         echo $! >> '{}'\n\
         done\n\
         {heartbeat}\nfi",
        marks.join(STALL).display(),
        pids.display()
    )
}

/// Make git's side that serves a repository run `script` first, through the
/// global configuration `config` (git reads this setting nowhere else).
fn configure_clone_hook(config: &Path, marks: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let hook = marks.join("hook");
    // In `marks`: git runs it in the repository it serves.
    let script = format!(
        "#!/bin/sh\ncd '{}'\n{script}\ncd - >/dev/null\nexec \"$@\"\n",
        marks.display()
    );
    std::fs::write(&hook, script).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let setting = format!("[uploadpack]\n\tpackObjectsHook = {}\n", hook.display());
    std::fs::write(config, setting).unwrap();
}

/// `request` with an hour for each step and nothing for the build.
fn step_hour(request: BuildRequest) -> BuildRequest {
    request.limits(BuildLimits {
        build: None,
        step: Some(HOUR),
    })
}

/// Check that `result` is the limit of an hour, reached in `step`.
fn assert_stopped_in(step: &str, result: Result<BuildOutput>) {
    match result {
        Err(Error::BuildTimedOut { limit, step: named }) => {
            assert_eq!((limit, named.as_deref()), (HOUR, Some(step)));
        }
        other => panic!("not timed out: {:?}", other.map(|output| output.commit)),
    }
}

// ---- stopped in a step that runs processes ------------------------------------

#[test]
fn stopped_in_the_clone() {
    in_own_temp("stopped_in_the_clone", || {
        let stage = Stage::new(StallsIn::Clone);
        for warm in [false, true] {
            stage.stop_stalled("clone", stage.request("branch:main"), warm);
            stage.assert_untouched();
        }
        stage.assert_builds(stage.request("branch:main"), MAIN, true);
    });
}

#[test]
fn stopped_in_a_setup_step() {
    in_own_temp("stopped_in_a_setup_step", || {
        let stage = Stage::new(StallsIn::Setup);
        for warm in [false, true] {
            stage.stop_stalled("set up", stage.request("branch:main"), warm);
            stage.assert_untouched();
        }
        stage.assert_builds(stage.request("branch:main"), MAIN, true);
    });
}

#[test]
fn stopped_in_a_build_step() {
    in_own_temp("stopped_in_a_build_step", || {
        let stage = Stage::new(StallsIn::Build);
        std::fs::write(stage.fixture.origin.path().join("f"), "changed").unwrap();
        for warm in [false, true] {
            stage.stop_stalled("package", stage.request("branch:main"), warm);
            stage.assert_untouched();
        }
        stage.stop_stalled("package", stage.uncommitted(), false);
        stage.assert_untouched();
        stage.assert_builds(stage.uncommitted(), "changed", false);
        stage.assert_builds(stage.request("branch:main"), MAIN, true);
    });
}

// ---- stopped at every pause ---------------------------------------------------

/// Where a run of [`stop_when`] is: how often the work paused, and how often
/// it handed work to a blocking thread. The first number varies a little
/// between runs, with the timing of processes; the second does not.
#[derive(Default)]
pub(super) struct Reached {
    pub(super) pauses: usize,
    pub(super) blocking: usize,
}

/// Keeps blocking threads that start waiting while it is shut.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
    /// A thread started.
    started: Notify,
    /// A thread ended, having nothing to do.
    ended: Notify,
}

impl Gate {
    /// Open or shut it.
    fn set_open(&self, open: bool) {
        *self.open.lock().unwrap() = open;
        self.opened.notify_all();
    }

    /// What a thread does before its first task.
    fn pass(&self) {
        self.started.notify_one();
        let open = self.open.lock().unwrap();
        drop(self.opened.wait_while(open, |open| !*open).unwrap());
    }
}

/// Run `work` until `stop` says so at one of its pauses, and drop it there.
/// Blocking work it still waits for only starts after that: the worst case of
/// a thread that outlives a stopped build.
///
/// # Returns
///
/// The output of work that was not stopped, or `None` once all that stopped
/// work left to blocking threads is done.
pub(super) fn stop_when<T>(
    stop: impl Fn(&Reached) -> bool,
    work: impl Future<Output = T>,
) -> Option<T> {
    let gate = Arc::new(Gate::default());
    let (starts, ends) = (Arc::clone(&gate), Arc::clone(&gate));
    // One thread is kept busy and an idle one ends at once, so every task
    // starts a thread, which waits at the gate first.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(2)
        .thread_keep_alive(Duration::from_millis(1))
        .on_thread_start(move || starts.pass())
        .on_thread_stop(move || ends.ended.notify_one())
        .build()
        .unwrap();
    runtime.block_on(async {
        let (_busy, end) = std::sync::mpsc::channel::<()>();
        gate.set_open(true);
        tokio::task::spawn_blocking(move || end.recv());
        gate.started.notified().await;

        let mut work = Box::pin(work);
        let mut reached = Reached::default();
        loop {
            gate.set_open(false);
            if let Poll::Ready(output) = poll_once(work.as_mut()).await {
                gate.set_open(true);
                return Some(output);
            }
            reached.pauses += 1;
            let mut waits = !stop(&reached);
            if waits && starts_or_wakes(&gate).await {
                reached.blocking += 1;
                waits = !stop(&reached);
                if waits {
                    gate.set_open(true);
                    gate.ended.notified().await;
                }
            }
            if !waits {
                drop(work);
                gate.set_open(true);
                // Behind all that the work queued.
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                return None;
            }
        }
    })
}

/// Poll `work` once, on behalf of the calling task.
async fn poll_once<T>(mut work: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
    std::future::poll_fn(|context| Poll::Ready(work.as_mut().poll(context))).await
}

/// Wait until a thread starts at `gate` or the calling task is woken by
/// something else.
///
/// # Returns
///
/// Whether a thread started.
async fn starts_or_wakes(gate: &Gate) -> bool {
    let mut polled = false;
    let woken = std::future::poll_fn(|_| match std::mem::replace(&mut polled, true) {
        false => Poll::Pending,
        true => Poll::Ready(()),
    });
    tokio::select! {
        biased;
        () = gate.started.notified() => true,
        () = woken => false,
    }
}

/// Stop `request` at each of its pauses in turn, and each time it waits for a
/// blocking thread, checking after each stop that nothing is left; then it
/// succeeds.
///
/// # Arguments
///
/// * `stage` - Where it runs
/// * `request` - A build, or with `warm` a warm
/// * `content` - What its only file holds
///
/// # Returns
///
/// How often it waited for a blocking thread.
fn stop_everywhere(stage: &Stage, request: &BuildRequest, warm: bool, content: &str) -> usize {
    let others = Others {
        before: &|| (),
        reporter: &NullReporter,
        after: &|_| (),
    };
    stop_everywhere_among(&others, stage, request, warm, content)
}

/// What goes on around each run of [`stop_everywhere_among`].
struct Others<'a> {
    /// Done before each run.
    before: &'a dyn Fn(),
    /// Told what a run reports.
    reporter: &'a dyn ProgressReporter,
    /// Done after each run, told where it was stopped.
    after: &'a dyn Fn(&str),
}

/// [`stop_everywhere`], with `others` around each run.
fn stop_everywhere_among(
    others: &Others<'_>,
    stage: &Stage,
    request: &BuildRequest,
    warm: bool,
    content: &str,
) -> usize {
    let stopped_at = |stop: &dyn Fn(&Reached) -> bool, place: &str| {
        (others.before)();
        let run = stage.with_command(async |command| {
            let request = request.clone();
            command.execute(request, others.reporter, warm).await
        });
        let ended = stop_when(stop, run);
        (others.after)(place);
        stage.assert_no_build_lock(place);
        assert_eq!(stage.left_in_temp(), NOTHING, "stopped at {place}");
        // The whole file or none, whatever was reached.
        let delivered = stage.delivered().into_iter().map(|(_, content)| content);
        for found in delivered.chain(stage.cached_contents()) {
            assert_eq!(found, content, "stopped at {place}");
        }
        ended.map(Result::unwrap).is_none()
    };
    let mut pause = 1;
    while stopped_at(
        &|reached| reached.pauses == pause,
        &format!("pause {pause}"),
    ) {
        pause += 1;
    }
    let mut task = 1;
    while stopped_at(
        &|reached| reached.blocking == task,
        &format!("blocking task {task}"),
    ) {
        task += 1;
    }
    task - 1
}

#[test]
fn stopped_at_any_pause_of_a_build_with_uncommitted_changes() {
    let name = "stopped_at_any_pause_of_a_build_with_uncommitted_changes";
    in_own_temp(name, || {
        let stage = Stage::new(StallsIn::Nothing);
        let repo = stage.fixture.origin.path();
        std::fs::write(repo.join("f"), "local").unwrap();
        std::fs::create_dir_all(repo.join("new/deep")).unwrap();
        for file in ["new/deep/one", "two"] {
            std::fs::write(repo.join(file), "new").unwrap();
        }
        let blocking = stop_everywhere(&stage, &stage.uncommitted(), false, "local");
        assert!(blocking > 0, "control");
        assert_eq!(stage.delivered(), [("plugin.zip".into(), "local".into())]);
    });
}

#[test]
fn stopped_at_any_pause_of_a_registry_build() {
    in_own_temp("stopped_at_any_pause_of_a_registry_build", || {
        let stage = Stage::new(StallsIn::Nothing);
        let request = stage.request("branch:main").no_cache(true);
        let blocking = stop_everywhere(&stage, &request, false, MAIN);
        assert_eq!(blocking, 1, "control: the cache write");
        assert_eq!(stage.delivered(), [("plugin.zip".into(), MAIN.into())]);
        assert_eq!(stage.cached_contents(), [MAIN]);
    });
}

#[test]
fn stopped_at_any_pause_of_a_warm() {
    in_own_temp("stopped_at_any_pause_of_a_warm", || {
        let stage = Stage::new(StallsIn::Nothing);
        let request = stage.request("branch:main").no_cache(true);
        let blocking = stop_everywhere(&stage, &request, true, MAIN);
        assert_eq!(blocking, 1, "control: the cache write");
        assert_eq!(stage.delivered(), []);
        assert_eq!(stage.cached_contents(), [MAIN]);
    });
}

#[test]
fn stopped_at_any_pause_of_a_build_that_holds_build_locks() {
    let name = "stopped_at_any_pause_of_a_build_that_holds_build_locks";
    in_own_temp(name, || {
        let stage = Stage::new(StallsIn::Nothing);
        let locks = stage.fixture.cache.path().join(".apvm-locks");
        // Known before the clone, so it takes its turn.
        let request = stage.request("branch:main").version(Some("1.0.0".into()));
        let others = Others {
            // A cache write goes on after a stop: the next run must build too.
            before: &|| {
                stage.fixture.store.clear_all().unwrap();
            },
            reporter: &NullReporter,
            after: &|_| (),
        };
        let blocking = stop_everywhere_among(&others, &stage, &request, false, MAIN);
        // Two lookups, the question, the cache write, freeing the locks.
        assert_eq!(blocking, 5, "control");
        assert!(locks.is_dir(), "control: there are locks");
        assert_eq!(stage.delivered(), [("plugin.zip".into(), MAIN.into())]);
        assert_eq!(stage.cached_contents(), [MAIN]);
    });
}

#[test]
fn stopped_at_any_pause_of_a_build_that_waits_for_another() {
    let name = "stopped_at_any_pause_of_a_build_that_waits_for_another";
    in_own_temp(name, || {
        let stage = Stage::new(StallsIn::Nothing);
        let request = stage.request("branch:main").version(Some("1.0.0".into()));
        let commit = git_stdout(stage.fixture.origin.path(), &["rev-parse", "main"]);
        // Another build, which stores its result once somebody waits for it.
        let other: Mutex<Option<BuildLocks>> = Mutex::new(None);
        let stores = ClosureReporter::new(|event: &BuildEvent| {
            if let BuildEvent::PhaseStarted {
                phase: BuildPhase::WaitForBuild,
                ..
            } = event
            {
                assert!(matches!(stage.claim(), BuildClaim::Busy(_)));
                stage.cache_main(&commit);
                other.lock().unwrap().take();
            }
        });
        let others = Others {
            before: &|| {
                stage.fixture.store.clear_all().unwrap();
                let BuildClaim::Mine(locks) = stage.claim() else {
                    panic!("its locks are free");
                };
                *other.lock().unwrap() = Some(locks);
            },
            reporter: &stores,
            after: &|place| {
                // Stopped before it waited: the other build still has them.
                if let Some(locks) = other.lock().unwrap().take() {
                    let claim = stage.claim();
                    assert!(matches!(claim, BuildClaim::Busy(_)), "{place}: {claim:?}");
                    drop(locks);
                }
            },
        };
        let blocking = stop_everywhere_among(&others, &stage, &request, false, MAIN);
        // Each lookup and each question, before and after the only pause.
        assert_eq!(blocking, 4, "control");
        assert_eq!(stage.delivered(), [("plugin.zip".into(), MAIN.into())]);
    });
}

// ---- stopped while the cache write waits ----------------------------------------

/// Run `request` until it waits for the cache's lock, which the caller
/// holds, to write what it built. Then `meanwhile` runs.
async fn until_the_write_waits(
    stage: &Stage,
    request: BuildRequest,
    warm: bool,
    meanwhile: impl FnOnce(),
) -> Result<BuildOutput> {
    let built = Notify::new();
    let reporter = ClosureReporter::new(|event: &BuildEvent| {
        if matches!(event, BuildEvent::BuildSucceeded { .. }) {
            built.notify_one();
        }
    });
    let writing = async {
        // Nothing else is awaited once everything is built.
        built.notified().await;
        meanwhile();
    };
    let run = stage.with_command(async |command| command.execute(request, &reporter, warm).await);
    during(run, writing).await
}

#[test]
fn stopped_in_the_blocked_cache_write_of_a_warm() {
    in_own_temp("stopped_in_the_blocked_cache_write_of_a_warm", || {
        let stage = Stage::new(StallsIn::Nothing);
        let lock = stage.lock_cache();
        let runtime = runtime();
        let warm = step_hour(stage.request("branch:main"));
        let (result, left) = runtime.block_on(async {
            let result = until_the_write_waits(&stage, warm, true, || jump(HOUR)).await;
            (result, stage.left_in_temp())
        });
        assert_stopped_in("write the cache", result);
        assert_eq!(left, NOTHING);

        drop(lock);
        // Ends once the write, which now has the lock, did.
        drop(runtime);

        stage.assert_untouched();
        stage.assert_builds(stage.request("branch:main"), MAIN, true);
    });
}

#[test]
fn stopped_in_the_blocked_cache_write_of_a_build() {
    in_own_temp("stopped_in_the_blocked_cache_write_of_a_build", || {
        let stage = Stage::new(StallsIn::Nothing);
        let origin = stage.fixture.origin.path();
        let lock = stage.lock_cache();
        let runtime = runtime();
        runtime.block_on(async {
            // No limit covers this write, so the build is stopped as a cancel
            // does it: by dropping it.
            let waits = Notify::new();
            let request = stage.request("branch:main");
            let build = until_the_write_waits(&stage, request, false, || waits.notify_one());
            tokio::select! {
                biased;
                result = build => panic!("it ended: {:?}", result.map(|output| output.commit)),
                () = waits.notified() => {}
            }
            assert_eq!(stage.delivered(), [("plugin.zip".into(), MAIN.into())]);

            // Another build delivers to the same directory before the first
            // one's write gets its turn.
            commit_change(origin, "later", "2025-06-01T10:00:00");
            let request = stage.request("branch:main");
            let mut lock = Some(lock);
            let release = || drop(lock.take());
            let retry = until_the_write_waits(&stage, request, false, release).await;
            retry.unwrap();
        });
        // Ends once the first build's write did.
        drop(runtime);

        assert_eq!(stage.delivered(), [("plugin.zip".into(), "later".into())]);
        assert_eq!(stage.cached_contents(), ["later", MAIN]);
        assert_eq!(stage.left_in_temp(), NOTHING);
    });
}

// ---- stopped in a release download ------------------------------------------------

/// The release `v1.0.0` with a second asset, `plugin-stalls.zip`.
fn release() -> String {
    let mut release: serde_json::Value = serde_json::from_str(RELEASE).unwrap();
    let mut second = release["assets"][0].clone();
    second["id"] = 78.into();
    second["name"] = "plugin-stalls.zip".into();
    release["assets"].as_array_mut().unwrap().push(second);
    release.to_string()
}

/// Downloads an asset: its content is its name.
fn download(asset: &ReleaseAsset) -> super::AssetDownloading {
    let name = asset.name.clone();
    Box::pin(async move { Ok((name.clone(), name.into_bytes())) })
}

/// [`download`], but `plugin-stalls.zip` never arrives.
fn stalling_download(asset: &ReleaseAsset) -> super::AssetDownloading {
    if asset.name == "plugin-stalls.zip" {
        return Box::pin(std::future::pending());
    }
    download(asset)
}

#[test]
fn stopped_in_a_release_download() {
    in_own_temp("stopped_in_a_release_download", || {
        let stage = Stage::new(StallsIn::Nothing);
        let whole = |name: &str| (name.to_string(), name.to_string());
        for warm in [false, true] {
            let run = stage.with_command(async |command| {
                let received = Notify::new();
                let reporter = ClosureReporter::new(|event: &BuildEvent| {
                    if matches!(event, BuildEvent::StepCompleted { .. }) {
                        received.notify_one();
                    }
                });
                let command = command.with_asset_download(stalling_download);
                let request = step_hour(stage.request("release:v1.0.0"));
                let hour_passes = async {
                    received.notified().await;
                    jump(HOUR);
                };
                let result = during(command.execute(request, &reporter, warm), hour_passes).await;
                (result, stage.left_in_temp())
            });
            let (result, left) = runtime().block_on(run);
            assert_stopped_in("download the release", result);
            assert_eq!(left, NOTHING);
            assert_eq!(stage.cached_contents(), NOTHING);
        }
        // The one that arrived before the stop, whole; a warm delivers none.
        assert_eq!(stage.delivered(), [whole("plugin.zip")]);

        let request = stage.request("release:v1.0.0");
        let retry = stage
            .with_command(async |command| command.execute(request, &NullReporter, false).await);
        runtime().block_on(retry).unwrap();
        let both = [whole("plugin-stalls.zip"), whole("plugin.zip")];
        assert_eq!(stage.delivered(), both);
        assert_eq!(stage.cached_contents(), ["plugin-stalls.zip", "plugin.zip"]);
        assert_eq!(stage.left_in_temp(), NOTHING);
    });
}

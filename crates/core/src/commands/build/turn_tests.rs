//! Identical builds at the same time run once (issue #3): whole builds, each
//! with a real clone and a real builder command, that meet at the build locks
//! of one cache. How a build waits is tested in `turn::tests`; here is what a
//! build does with its turn, and for how long it keeps others waiting.
//!
//! Nothing depends on the machine's speed: a builder command stalls until the
//! test lets it go on, the test acts on what the builds report, and limits
//! are reached by moving tokio's clock ([`jump`]). Hermetic: git and `sh`
//! only, GitHub is a fake.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_config::Config;
use apvm_storage::{ArtifactStore, BuildClaim, BuildKey, BuildLocks};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio::sync::Notify;

use super::cache_key_tests::in_words;
use super::from_repo_tests::{pr_json, repo_json};
use super::{BuildCommand, BuildOutput, BuildRequest, Produced};
use crate::build::plugins::{BuildArtifact, BuildVariant, Builder, VersionRequirement};
use crate::build::progress::{
    BuildEvent, BuildPhase, BuildStep, ClosureReporter, NullReporter, ProgressReporter,
};
use crate::build::{ArtifactOrigin, BuildContext};
use crate::commands::build_target::BuildTarget;
use crate::commands::cache::testutil::lock_cache;
use crate::commands::deadline::WaitClock;
use crate::commands::{ForkApproval, LocalSource, WarmRequest};
use crate::error::{Error, Result};
use crate::git::testutil::{file_url, git_stdout, make_remote_repo, set_pull_head};
use crate::git::{GitHubRepo, RefSource, ResolvedRef};
use crate::github::fake::client_routes;
use crate::process::test_support::{during, jump, lines, lines_written, must_end, runtime};
use crate::projects::Project;
use crate::{Apvm, BuildLimits};

const HOUR: Duration = Duration::from_secs(3600);

/// No limit reached by a test that moves the clock by some hours. A wait may
/// then take a day too.
const DAY: BuildLimits = BuildLimits {
    build: Some(Duration::from_secs(24 * 3600)),
    step: Some(Duration::from_secs(24 * 3600)),
};

// ---- the stage --------------------------------------------------------------

/// While this file is in [`Stage::marks`], builds stall in their only step.
const STALL: &str = "stall";

/// While this file is in [`Stage::marks`], that step fails.
const FAIL: &str = "fail";

/// The file in [`Stage::marks`] with a line for each run of the step.
const RUNS: &str = "runs";

/// Builds the variants `a` and `b`, with other bytes in every run.
struct MarkedBuilder {
    marks: PathBuf,
}

impl MarkedBuilder {
    /// The variants to build for a request of `variants`.
    fn chosen(variants: &[&str]) -> Vec<&'static str> {
        let all = ["a", "b"].into_iter();
        all.filter(|id| variants.is_empty() || variants.contains(id))
            .collect()
    }
}

impl Builder for MarkedBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn default_version(&self) -> Option<&'static str> {
        Some("1.0.0")
    }
    fn variants(&self) -> Vec<BuildVariant> {
        let variant = |id| BuildVariant {
            id,
            name: id,
            description: "",
        };
        vec![variant("a"), variant("b")]
    }
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, variants: &[&str]) -> Vec<BuildStep> {
        let variants = Self::chosen(variants).join(" ");
        let script = format!(
            "marks='{}'\n\
             echo \"$$\" >> \"$marks/{RUNS}\"\n\
             while [ -e \"$marks/{STALL}\" ]; do sleep 0.02; done\n\
             if [ -e \"$marks/{FAIL}\" ]; then exit 3; fi\n\
             for variant in {variants}; do echo \"run $$\" > \"$variant.zip\"; done",
            self.marks.display()
        );
        vec![BuildStep::new("package", script)]
    }
    fn artifacts(
        &self,
        _: &BuildContext,
        _: &str,
        variants: &[&str],
    ) -> Result<Vec<BuildArtifact>> {
        let artifact = |id: &str| BuildArtifact {
            variant_id: Some(id.to_string()),
            source_path: format!("{id}.zip"),
            target_name: format!("{id}.zip"),
        };
        Ok(Self::chosen(variants).into_iter().map(artifact).collect())
    }
}

/// The project `test` over a scratch repository, and an instance with a cache
/// that builds it.
struct Stage {
    marks: TempDir,
    origin: TempDir,
    cache: TempDir,
    apvm: Apvm,
    /// The same cache, for the test.
    store: Arc<ArtifactStore>,
}

impl Stage {
    /// An empty cache; builds neither stall nor fail. The GitHub client needs
    /// a runtime to be made in.
    fn new(runtime: &Runtime) -> Self {
        let _context = runtime.enter();
        let (marks, origin) = (TempDir::new().unwrap(), make_remote_repo());
        let cache = TempDir::new().unwrap();
        let mut apvm = Apvm::new_empty(Config::new(cache.path().to_path_buf())).unwrap();
        apvm.register_project(Project {
            name: "test".to_string(),
            repo_url: file_url(&origin),
            owner: "test".to_string(),
            repo: "repo".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: false,
            builder: Box::new(MarkedBuilder {
                marks: marks.path().to_path_buf(),
            }),
        });
        Self {
            store: Arc::new(ArtifactStore::open(cache.path()).unwrap()),
            marks,
            origin,
            cache,
            apvm,
        }
    }

    /// Put the file `mark` in place, or take it away.
    fn set(&self, mark: &str, on: bool) {
        let mark = self.marks.path().join(mark);
        if on {
            std::fs::write(mark, "").unwrap();
        } else {
            std::fs::remove_file(mark).unwrap();
        }
    }

    /// How often the builder ran.
    fn runs(&self) -> usize {
        lines(&self.marks.path().join(RUNS)).len()
    }

    /// Wait until the builder ran `count` times.
    async fn ran(&self, count: usize) {
        lines_written(&self.marks.path().join(RUNS), count).await;
    }

    /// The commit `main` is at.
    fn commit(&self) -> String {
        git_stdout(self.origin.path(), &["rev-parse", "main"])
    }

    /// Ask for the build locks of `variants` of `main` at version 1.0.0.
    fn claim(&self, variants: &[&str]) -> BuildClaim {
        let commit = self.commit();
        let key = BuildKey::new("test", "1.0.0", &commit).unwrap();
        let variants: Vec<_> = variants.iter().map(|v| Some(v.to_string())).collect();
        self.store.claim_build(&key, &variants).unwrap()
    }

    /// Be another build, of all variants of `main`.
    fn hold(&self) -> BuildLocks {
        match self.claim(&["a", "b"]) {
            BuildClaim::Mine(locks) => locks,
            other => panic!("not free: {other:?}"),
        }
    }

    /// The names of the files of all cached builds.
    fn cached(&self) -> Vec<String> {
        let builds = self.store.list_builds(None, None).unwrap();
        let files = builds.into_iter().flat_map(|build| build.artifacts);
        files.map(|file| file.filename).collect()
    }

    /// Whether some build ever asked for a build lock.
    fn has_lock_files(&self) -> bool {
        self.cache.path().join(".apvm-locks").exists()
    }
}

/// Run `test` on a stage; a hanging test fails. The files go last: ending the
/// runtime waits for the detached cache work.
fn on_stage(test: impl AsyncFnOnce(&Stage) + Send + 'static) {
    must_end(|| {
        let runtime = runtime();
        let stage = Stage::new(&runtime);
        runtime.block_on(async { test(&stage).await });
        drop(runtime);
    });
}

/// Which of the two callers of the build limit runs a build.
#[derive(Debug, Clone, Copy)]
enum Through {
    /// `Apvm::run`, which opens the cache for each build.
    Apvm,
    /// [`BuildCommand::execute`], over the open cache.
    Command,
}

/// Somebody who builds into a directory of their own and keeps what is
/// reported.
struct Caller<'a> {
    stage: &'a Stage,
    through: Through,
    out: TempDir,
    told: Mutex<Vec<String>>,
    /// The build began to wait for another one.
    waits: Notify,
    /// The build has its artifacts.
    built: Notify,
}

impl ProgressReporter for Caller<'_> {
    fn report(&self, event: &BuildEvent) {
        self.told.lock().unwrap().extend(in_words(event));
        match event {
            BuildEvent::PhaseStarted {
                phase: BuildPhase::WaitForBuild,
                ..
            } => self.waits.notify_one(),
            BuildEvent::BuildSucceeded { .. } => self.built.notify_one(),
            _ => {}
        }
    }
}

impl<'a> Caller<'a> {
    /// One that builds on `stage` through its instance.
    fn new(stage: &'a Stage) -> Self {
        Self::through(stage, Through::Apvm)
    }

    /// One that builds on `stage` `through` either.
    fn through(stage: &'a Stage, through: Through) -> Self {
        Self {
            stage,
            through,
            out: TempDir::new().unwrap(),
            told: Mutex::default(),
            waits: Notify::new(),
            built: Notify::new(),
        }
    }

    /// A request for `main`.
    fn request(&self) -> BuildRequest {
        BuildRequest::new("test", "branch:main", self.out.path())
    }

    /// Build `main` with the default limits.
    async fn build(&self) -> Result<BuildOutput> {
        self.run(self.request()).await
    }

    /// Build `variants` of `main`.
    async fn build_variants(&self, variants: &[&str]) -> Result<BuildOutput> {
        let variants = variants.iter().map(|v| v.to_string()).collect();
        self.run(self.request().variants(variants)).await
    }

    /// Run `request`.
    async fn run(&self, request: BuildRequest) -> Result<BuildOutput> {
        let apvm = &self.stage.apvm;
        match self.through {
            Through::Apvm => apvm.build(request, self).await,
            Through::Command => {
                let store = Some(Arc::clone(&self.stage.store));
                BuildCommand::new(&apvm.github, &apvm.registry, &apvm.config, store)
                    .execute(request, self, false)
                    .await
            }
        }
    }

    /// Everything reported that contains `text`.
    fn told(&self, text: &str) -> Vec<String> {
        let told = self.told.lock().unwrap();
        told.iter()
            .filter(|event| event.contains(text))
            .cloned()
            .collect()
    }

    /// The warnings, and how often it began and ended to wait.
    fn told_of_waits(&self) -> (Vec<String>, usize, usize) {
        let count = |text| self.told(text).len();
        (
            self.told("warning:"),
            count("start WaitForBuild"),
            count("end WaitForBuild"),
        )
    }

    /// Check that it waited once, was told of the end and of nothing else.
    fn assert_waited(&self) {
        assert_eq!(self.told_of_waits(), (vec![], 1, 1));
    }

    /// Check that it did not wait.
    fn assert_did_not_wait(&self) {
        assert_eq!(self.told("WaitForBuild"), [""; 0]);
    }

    /// The names and contents delivered, sorted.
    fn delivered(&self) -> Vec<(String, String)> {
        let entries = std::fs::read_dir(self.out.path()).unwrap();
        let mut files: Vec<_> = entries
            .map(|entry| {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, std::fs::read_to_string(path).unwrap())
            })
            .collect();
        files.sort();
        files
    }
}

/// Where each artifact of `output` came from.
fn origins(output: &BuildOutput) -> Vec<ArtifactOrigin> {
    let artifacts = output.result.artifacts.iter();
    artifacts.map(|artifact| artifact.origin).collect()
}

/// Both variants, taken from the cache.
const FROM_CACHE: [ArtifactOrigin; 2] = [ArtifactOrigin::Cache; 2];

/// Both variants, built.
const BUILT: [ArtifactOrigin; 2] = [ArtifactOrigin::Built; 2];

// ---- one run for all ----------------------------------------------------------

#[test]
fn two_identical_builds_run_once() {
    for through in [Through::Apvm, Through::Command] {
        on_stage(async move |stage| {
            let (one, two) = (
                Caller::through(stage, through),
                Caller::through(stage, through),
            );
            stage.set(STALL, true);
            let second = async {
                stage.ran(1).await;
                let goes_on = async {
                    two.waits.notified().await;
                    stage.set(STALL, false);
                };
                during(two.build(), goes_on).await
            };
            let (built, served) = tokio::join!(one.build(), second);

            let (built, served) = (built.unwrap(), served.unwrap());
            assert_eq!(stage.runs(), 1, "{through:?}");
            assert_eq!(
                (origins(&built), origins(&served)),
                (BUILT.into(), FROM_CACHE.into())
            );
            assert_eq!(one.delivered(), two.delivered());
            assert_eq!(two.delivered().len(), 2);
            assert_eq!(built.commit, served.commit);
            assert_eq!(stage.cached(), ["a.zip", "b.zip"]);
            one.assert_did_not_wait();
            two.assert_waited();

            // In this order, and nothing else.
            let short = &stage.commit()[..7];
            let looks = [
                format!("start Cache: Checking cache for commit {short}"),
                "end Cache".to_string(),
            ];
            let waits = [
                format!("start WaitForBuild: Waiting for another build of test v1.0.0 @ {short}"),
                "end WaitForBuild".to_string(),
            ];
            let told = two.told.lock().unwrap();
            let resolved = told.iter().position(|event| event == "resolved").unwrap();
            let served = ["2 delivered".to_string()];
            assert_eq!(
                told[resolved + 1..],
                [&looks[..], &waits, &looks, &served].concat()
            );
        });
    }
}

#[test]
fn ten_identical_builds_run_once() {
    on_stage(async |stage| {
        let callers: Vec<_> = (0..10).map(|_| Caller::new(stage)).collect();
        let [c0, c1, c2, c3, c4, c5, c6, c7, c8, c9] = &callers[..] else {
            panic!("ten");
        };
        let outputs = tokio::join!(
            c0.build(),
            c1.build(),
            c2.build(),
            c3.build(),
            c4.build(),
            c5.build(),
            c6.build(),
            c7.build(),
            c8.build(),
            c9.build(),
        );
        assert!(outputs.0.is_ok() && outputs.9.is_ok());
        assert_eq!(stage.runs(), 1);
        let distinct: BTreeSet<_> = callers.iter().map(Caller::delivered).collect();
        assert_eq!(distinct.len(), 1, "the same bytes for all: {distinct:?}");
        assert_eq!(distinct.first().unwrap().len(), 2);
    });
}

#[test]
fn a_warm_shares_its_build_with_warms_and_builds() {
    on_stage(async |stage| {
        let (one, two, build) = (Caller::new(stage), Caller::new(stage), Caller::new(stage));
        let warm = async |caller| {
            let request = WarmRequest::new("test", "branch:main");
            stage.apvm.warm_cache(request, caller).await.unwrap()
        };
        stage.set(STALL, true);
        let others = async {
            stage.ran(1).await;
            let all_wait = async {
                two.waits.notified().await;
                build.waits.notified().await;
                stage.set(STALL, false);
            };
            tokio::join!(warm(&two), build.build(), all_wait)
        };
        let (made, (warmed, built, ())) = tokio::join!(warm(&one), others);

        assert_eq!(stage.runs(), 1);
        assert_eq!(origins(&made), BUILT);
        assert_eq!(origins(&warmed), FROM_CACHE);
        assert_eq!(origins(&built.unwrap()), FROM_CACHE);
        for artifact in &warmed.result.artifacts {
            assert!(artifact.path.starts_with(stage.cache.path()));
        }
        assert_eq!(two.delivered(), []);
        assert_eq!(build.delivered().len(), 2);
        two.assert_waited();
        build.assert_waited();
        // Free as soon as the warm returned.
        stage.store.clear_all().unwrap();
        drop(stage.hold());
    });
}

// ---- variants -------------------------------------------------------------------

#[test]
fn a_build_waits_only_if_others_make_all_it_misses() {
    on_stage(async |stage| {
        let (a, both, b) = (Caller::new(stage), Caller::new(stage), Caller::new(stage));
        stage.set(STALL, true);
        let others = async {
            stage.ran(1).await;
            // `b` is free: it builds both.
            let second = both.build();
            let third = async {
                stage.ran(2).await;
                let goes_on = async {
                    b.waits.notified().await;
                    stage.set(STALL, false);
                };
                during(b.build_variants(&["b"]), goes_on).await
            };
            tokio::join!(second, third)
        };
        let (of_a, (of_both, of_b)) = tokio::join!(a.build_variants(&["a"]), others);

        assert_eq!(origins(&of_a.unwrap()), [ArtifactOrigin::Built]);
        assert_eq!(origins(&of_both.unwrap()), BUILT);
        assert_eq!(origins(&of_b.unwrap()), [ArtifactOrigin::Cache]);
        assert_eq!(stage.runs(), 2);
        a.assert_did_not_wait();
        both.assert_did_not_wait();
        b.assert_waited();
        assert_eq!(b.delivered(), both.delivered()[1..], "what `both` made");
    });
}

#[test]
fn a_build_takes_what_several_others_made() {
    on_stage(async |stage| {
        let (a, b, both) = (Caller::new(stage), Caller::new(stage), Caller::new(stage));
        stage.set(STALL, true);
        let waits = async {
            stage.ran(2).await;
            let goes_on = async {
                both.waits.notified().await;
                stage.set(STALL, false);
            };
            during(both.build(), goes_on).await
        };
        let (of_a, of_b, of_both) =
            tokio::join!(a.build_variants(&["a"]), b.build_variants(&["b"]), waits);
        of_a.unwrap();
        of_b.unwrap();
        assert_eq!(origins(&of_both.unwrap()), FROM_CACHE);
        assert_eq!(stage.runs(), 2);
        both.assert_waited();
        assert_eq!(both.delivered(), [a.delivered(), b.delivered()].concat());
    });
}

// ---- a build that ends without a result --------------------------------------------

/// Let `holder` run in its step while a second caller waits, then end it with
/// `end`; the second one must build, without a warning. Its limits are a day.
async fn takes_over_after(
    stage: &Stage,
    holder: impl Future<Output = ()>,
    end: impl AsyncFnOnce(),
) {
    let waiter = Caller::new(stage);
    stage.set(STALL, true);
    let takes_over = async {
        stage.ran(1).await;
        let ends = async {
            waiter.waits.notified().await;
            end().await;
            // The waiter's own run.
            stage.ran(2).await;
            stage.set(STALL, false);
        };
        during(waiter.run(waiter.request().limits(DAY)), ends).await
    };
    let ((), output) = tokio::join!(holder, takes_over);
    assert_eq!(origins(&output.unwrap()), BUILT);
    assert_eq!(stage.runs(), 2);
    waiter.assert_waited();
    assert_eq!(stage.cached(), ["a.zip", "b.zip"]);
}

#[test]
fn a_waiter_builds_after_a_failed_build() {
    on_stage(async |stage| {
        let holder = Caller::new(stage);
        let failed = Notify::new();
        let fails = async {
            let result = holder.build().await;
            assert!(matches!(result, Err(Error::Build(_))));
            failed.notify_one();
        };
        takes_over_after(stage, fails, async || {
            stage.set(FAIL, true);
            stage.set(STALL, false);
            failed.notified().await;
            stage.set(FAIL, false);
            stage.set(STALL, true);
        })
        .await;
    });
}

#[test]
fn a_waiter_builds_after_a_cancelled_build() {
    on_stage(async |stage| {
        let (holder, cancel) = (Caller::new(stage), Notify::new());
        let cancelled = async {
            tokio::select! {
                result = holder.build() => panic!("ended: {:?}", result.map(drop)),
                () = cancel.notified() => {}
            }
        };
        takes_over_after(stage, cancelled, async || cancel.notify_one()).await;
    });
}

#[test]
fn a_waiter_builds_after_a_build_that_ran_out_of_time() {
    on_stage(async |stage| {
        let holder = Caller::new(stage);
        let times_out = async {
            let request = holder.request().limits(BuildLimits {
                build: Some(HOUR),
                step: None,
            });
            let result = holder.run(request).await;
            assert!(matches!(result, Err(Error::BuildTimedOut { .. })));
        };
        takes_over_after(stage, times_out, async || jump(HOUR)).await;
    });
}

#[test]
fn a_waiter_builds_after_a_build_the_cache_refused() {
    on_stage(async |stage| {
        let (holder, waiter) = (Caller::new(stage), Caller::new(stage));
        // A file where the project's builds go.
        std::fs::write(stage.cache.path().join("test"), "").unwrap();
        stage.set(STALL, true);
        let second = async {
            stage.ran(1).await;
            let goes_on = async {
                waiter.waits.notified().await;
                stage.set(STALL, false);
            };
            during(waiter.build(), goes_on).await
        };
        let (first, second) = tokio::join!(holder.build(), second);
        assert_eq!(origins(&first.unwrap()), BUILT);
        assert_eq!(origins(&second.unwrap()), BUILT);
        assert_eq!(stage.runs(), 2);
        for caller in [&holder, &waiter] {
            assert_eq!(caller.delivered().len(), 2);
            let warnings = caller.told("warning:");
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            assert!(warnings[0].contains("could not be stored"), "{warnings:?}");
        }
    });
}

#[test]
fn a_build_that_cannot_be_made_fails_for_everyone_with_its_own_error() {
    on_stage(async |stage| {
        stage.set(FAIL, true);
        let callers: Vec<_> = (0..5).map(|_| Caller::new(stage)).collect();
        let [one, two, three, four, five] = &callers[..] else {
            panic!("five");
        };
        let failed = tokio::join!(
            one.build(),
            two.build(),
            three.build(),
            four.build(),
            five.build()
        );
        for result in [failed.0, failed.1, failed.2, failed.3, failed.4] {
            assert!(matches!(result, Err(Error::Build(_))));
        }
        // Everyone tried, and nobody was warned about the others.
        assert_eq!(stage.runs(), 5);
        assert!(
            callers
                .iter()
                .all(|caller| caller.told("warning:").is_empty())
        );
        drop(stage.hold());
    });
}

// ---- how long a build keeps others waiting --------------------------------------------

/// Whether builds of all variants of `main` have to wait now.
fn is_held(stage: &Stage) -> bool {
    matches!(stage.claim(&["a", "b"]), BuildClaim::Busy(_))
}

/// Build with `holder` while the cache is locked by another process, and run
/// `meanwhile` once the cache write waits for that.
async fn while_the_write_waits(
    holder: &Caller<'_>,
    meanwhile: impl Future<Output = ()>,
) -> BuildOutput {
    let writing = async {
        // Nothing else is awaited once everything is built.
        holder.built.notified().await;
        meanwhile.await;
    };
    during(holder.build(), writing).await.unwrap()
}

#[test]
fn a_build_keeps_its_locks_until_the_cache_write_ended() {
    for through in [Through::Apvm, Through::Command] {
        on_stage(async move |stage| {
            let holder = Caller::through(stage, through);
            let mut lock = Some(lock_cache(stage.cache.path()));
            while_the_write_waits(&holder, async {
                assert_eq!(holder.delivered().len(), 2, "delivered");
                assert!(is_held(stage), "not in the cache yet: {through:?}");
                lock.take();
            })
            .await;
            assert!(matches!(stage.claim(&["a", "b"]), BuildClaim::Cached));
            // Free, not only cached.
            stage.store.clear_all().unwrap();
            drop(stage.hold());
        });
    }
}

#[test]
fn a_build_frees_its_locks_when_it_gives_up_its_cache_write() {
    on_stage(async |stage| {
        let holder = Caller::new(stage);
        let lock = lock_cache(stage.cache.path());
        while_the_write_waits(&holder, async {
            assert!(is_held(stage));
            jump(HOUR);
        })
        .await;
        let warnings = holder.told("warning:");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("may not be cached"), "{warnings:?}");
        assert!(!is_held(stage), "nobody waits for a result that won't come");
        drop(lock);
    });
}

#[test]
fn a_build_that_panics_or_whose_runtime_ends_frees_its_locks() {
    must_end(|| {
        let runtime = runtime();
        let stage = Stage::new(&runtime);
        let panics = ClosureReporter::new(|event: &BuildEvent| {
            if matches!(event, BuildEvent::StepStarted { .. }) {
                assert!(is_held(&stage), "control: it holds them");
                panic!("a bug in a reporter");
            }
        });
        let out = TempDir::new().unwrap();
        let request = BuildRequest::new("test", "branch:main", out.path());
        let build = || runtime.block_on(stage.apvm.build(request.clone(), &panics));
        assert!(catch_unwind(AssertUnwindSafe(build)).is_err());
        assert!(!is_held(&stage));

        stage.set(STALL, true);
        let stage = Arc::new(stage);
        let (building, request) = (Arc::clone(&stage), request.clone());
        runtime.spawn(async move { building.apvm.build(request, &NullReporter).await });
        runtime.block_on(stage.ran(1));
        assert!(is_held(&stage), "control: it holds them");
        drop(runtime);
        assert!(!is_held(&stage));
    });
}

#[test]
fn a_result_cleaned_before_it_is_served_is_built_without_a_second_wait() {
    on_stage(async |stage| {
        // Stands for another build: it stores its result while `caller`
        // waits; then the cache is cleaned and a third build starts.
        let held = Mutex::new(Some(stage.hold()));
        let caller = Caller::new(stage);
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            caller.report(event);
            if let BuildEvent::PhaseCompleted {
                phase: BuildPhase::WaitForBuild,
            } = event
            {
                stage.store.clear_all().unwrap();
                *held.lock().unwrap() = Some(stage.hold());
            }
        });
        let stores = async {
            caller.waits.notified().await;
            store_both(stage);
            held.lock().unwrap().take();
        };
        let request = caller.request();
        let output = during(stage.apvm.build(request, &reporter), stores).await;

        assert_eq!(origins(&output.unwrap()), BUILT);
        caller.assert_waited();
        assert_eq!(caller.told("start Cache").len(), 3, "a miss each time");
        assert!(is_held(stage) || !stage.cached().is_empty());
    });
}

/// Store both variants of `main`, as another build does.
fn store_both(stage: &Stage) {
    let dir = TempDir::new().unwrap();
    let files: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|id| {
            let path = dir.path().join(id);
            std::fs::write(&path, id).unwrap();
            apvm_storage::SourceArtifact {
                variant_id: Some(id.to_string()),
                path,
                target_name: format!("{id}.zip"),
            }
        })
        .collect();
    let commit = stage.commit();
    let source = apvm_storage::BuildSource::Branch("main".to_string());
    let metadata = apvm_storage::BuildMetadata::new("test", "1.0.0", source, commit, None);
    stage.store.store(&metadata, &files).unwrap();
}

#[test]
fn a_cached_build_that_cannot_be_delivered_is_looked_up_no_more_than_before() {
    on_stage(async |stage| {
        store_both(stage);
        let caller = Caller::new(stage);
        // A directory where a zip goes.
        std::fs::create_dir(caller.out.path().join("b.zip")).unwrap();
        assert!(caller.build().await.is_err());
        // Before the clone and after the checkout.
        assert_eq!(caller.told("start Cache").len(), 2);
        assert_eq!(caller.told_of_waits(), (vec![], 0, 0));
        assert!(!is_held(stage));
    });
}

// ---- time -----------------------------------------------------------------------------

/// An hour for the build, so also for a wait.
const ONE_HOUR: BuildLimits = BuildLimits {
    build: Some(HOUR),
    step: Some(Duration::from_secs(2 * 3600)),
};

#[test]
fn a_build_that_waited_its_longest_time_has_its_whole_limit_left() {
    let minutes = |count: u64| Duration::from_secs(count * 60);
    for through in [Through::Apvm, Through::Command] {
        for (work, in_time) in [(minutes(59), true), (HOUR, false)] {
            on_stage(async move |stage| {
                let _hangs = stage.hold();
                let caller = Caller::through(stage, through);
                stage.set(STALL, true);
                let start = tokio::time::Instant::now();
                let hours_pass = async {
                    caller.waits.notified().await;
                    jump(HOUR);
                    stage.ran(1).await;
                    jump(work);
                    stage.set(STALL, false);
                };
                let request = caller.request().limits(ONE_HOUR);
                let built = during(caller.run(request), hours_pass).await;

                assert!(start.elapsed() >= HOUR + work, "control");
                match built {
                    Ok(output) => assert!(in_time && origins(&output) == BUILT),
                    Err(Error::BuildTimedOut { limit, step: None }) => {
                        assert!(!in_time, "{through:?}: the wait counted");
                        assert_eq!(limit, HOUR);
                    }
                    Err(other) => panic!("{other:?}"),
                }
                // One warning, and no other wait.
                let (warnings, began, ended) = caller.told_of_waits();
                let short = &stage.commit()[..7];
                let warning = format!(
                    "warning: another build of test v1.0.0 @ {short} is still running after \
                     1 h; building it here too"
                );
                assert_eq!((warnings, began, ended), (vec![warning], 1, 1));
            });
        }
    }
}

#[test]
fn a_waiting_build_pauses_only_its_own_clock() {
    for through in [Through::Apvm, Through::Command] {
        on_stage(async move |stage| {
            let held = stage.hold();
            let (waiter, other) = (
                Caller::through(stage, through),
                Caller::through(stage, through),
            );
            stage.set(STALL, true);
            // Another build at the same time, which does not wait.
            let version = Some("2.0.0".to_string());
            let request = other.request().version(version).limits(ONE_HOUR);
            let times_out = async {
                let result = other.run(request).await;
                assert!(matches!(
                    result,
                    Err(Error::BuildTimedOut { step: None, .. })
                ));
                stage.set(STALL, false);
                drop(held);
            };
            let hour_passes = async {
                waiter.waits.notified().await;
                stage.ran(1).await;
                jump(HOUR);
            };
            let request = waiter.request().limits(DAY);
            let (built, (), ()) = tokio::join!(waiter.run(request), times_out, hour_passes);
            assert_eq!(origins(&built.unwrap()), BUILT);
            waiter.assert_waited();
        });
    }
}

// ---- builds that neither wait nor lock ---------------------------------------------------

#[test]
fn a_build_without_a_use_for_the_cache_neither_waits_nor_locks() {
    on_stage(async |stage| {
        let head = set_pull_head(stage.origin.path(), 7, "from a fork");
        let pr = pr_json("test/repo", "jay/repo", &head);
        let other = repo_json("other/repo", false, "main");
        let github = client_routes(&[
            ("/repos/test/repo/pulls/7", 200, &pr),
            ("/repos/other/repo", 200, &other),
        ]);
        let apvm = &stage.apvm;
        let store = Some(Arc::clone(&stage.store));
        let command = BuildCommand::new(&github, &apvm.registry, &apvm.config, store)
            .with_target_url(file_url(&stage.origin));

        let caller = Caller::new(stage);
        let of = |git_ref: &str| {
            BuildRequest::new("test", git_ref, caller.out.path()).fork_approval(ForkApproval::Any)
        };
        let local = LocalSource::new(stage.origin.path());
        let from_repo = GitHubRepo::parse("other/repo").unwrap();
        for (what, request) in [
            ("--no-cache", of("branch:main").no_cache(true)),
            ("a fork", of("pr:7")),
            ("--repo", of("HEAD").local(Some(local.clone()))),
            (
                "--uncommitted",
                of("HEAD").local(Some(local.uncommitted(true))),
            ),
            ("--from-repo", of("branch:main").from_repo(Some(from_repo))),
        ] {
            let built = command.execute(request, &caller, false).await;
            assert_eq!(origins(&built.unwrap()), BUILT, "{what}");
            assert!(!stage.has_lock_files(), "{what}");
        }
        // It did look in the cache, as it may.
        assert_eq!(caller.told("start Cache").len(), 1, "the approved fork");

        // Nor does a commit that GitHub could not complete, however short.
        let project = apvm.registry.get("test").unwrap();
        for length in [10, 5] {
            let short = stage.commit()[..length].to_string();
            let resolved = ResolvedRef {
                input: format!("commit:{short}"),
                source: RefSource::Commit(short.clone()),
                git_ref: short.clone(),
                commit_sha: Some(short),
                fork: None,
            };
            let produced: Produced = command
                .build_resolved_on(
                    &of("commit"),
                    project,
                    &BuildTarget::registry(project),
                    resolved,
                    &caller,
                    false,
                    &WaitClock::default(),
                )
                .await
                .unwrap();
            produced.finish(&caller).await;
            assert!(!stage.has_lock_files(), "a commit of {length} characters");
        }
        caller.assert_did_not_wait();

        stage.store.clear_all().unwrap();
        caller.build().await.unwrap();
        assert!(stage.has_lock_files(), "control: any other build does");
    });
}

#[test]
fn a_build_with_the_cache_off_or_locks_impossible_builds_in_silence() {
    on_stage(async |stage| {
        // A file where the lock files go.
        std::fs::write(stage.cache.path().join(".apvm-locks"), "").unwrap();
        let caller = Caller::new(stage);
        assert_eq!(origins(&caller.build().await.unwrap()), BUILT);
        assert_eq!(caller.told_of_waits(), (vec![], 0, 0));
        assert_eq!(stage.cached(), ["a.zip", "b.zip"]);
    });
    on_stage(async |stage| {
        let _held = stage.hold();
        let config = Config::new(stage.cache.path().to_path_buf()).set_cache_enabled(false);
        let apvm = &stage.apvm;
        let caller = Caller::new(stage);
        let command = BuildCommand::new(&apvm.github, &apvm.registry, &config, None);
        let built = command.execute(caller.request(), &caller, false).await;
        assert_eq!(origins(&built.unwrap()), BUILT);
        assert_eq!(caller.told_of_waits(), (vec![], 0, 0));
    });
}

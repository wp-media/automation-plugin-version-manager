//! A build's turn, on every system: a real cache whose locks the tests hold
//! as other builds would, but neither git nor a build.
//!
//! Tokio's paused clock gives exact times here. All that is ever pending is
//! one of its timers or a question on a blocking thread, during which it does
//! not move by itself.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;

use apvm_storage::{ArtifactStore, BuildKey, BuildMetadata, BuildSource, SourceArtifact};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep};

use super::*;
use crate::build::progress::NullReporter;

/// A full commit SHA.
const COMMIT: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

/// What is built, as the user sees it.
const BUILD: &str = "backwpup v5.6.0 @ a1b2c3d";

/// How the wait is announced and ended, in the words of [`Told`].
const WAITED: [&str; 2] = [
    "start WaitForBuild: Waiting for another build of backwpup v5.6.0 @ a1b2c3d",
    "end WaitForBuild",
];

/// `count` seconds.
const fn secs(count: u64) -> Duration {
    Duration::from_secs(count)
}

// ---- tests that end ----------------------------------------------------------

/// Run `test` on a thread of its own, so that one that hangs fails after a
/// minute of real time: a timeout of tokio's would follow the paused clock.
/// (`apvm_process::test_support` has the same, but on Unix only.)
fn must_end(test: impl FnOnce() + Send + 'static) {
    let (sender, ended) = mpsc::channel::<()>();
    let testing = std::thread::spawn(move || {
        let _ends = sender;
        test();
    });
    // Nothing is ever sent: the thread's end, also by a panic, disconnects.
    let waited = ended.recv_timeout(secs(60));
    assert_eq!(
        waited,
        Err(mpsc::RecvTimeoutError::Disconnected),
        "it hangs"
    );
    if let Err(panic) = testing.join() {
        std::panic::resume_unwind(panic);
    }
}

/// A single-threaded runtime whose clock is paused.
fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

/// Run `test` on a [`paused_runtime`]; it [`must_end`].
fn on_a_paused_clock<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
    must_end(move || paused_runtime().block_on(test()));
}

// ---- the stage --------------------------------------------------------------

/// A cache, and other builds of one commit that use it.
struct Cache {
    /// Before its directory: Windows removes no open file.
    store: Arc<ArtifactStore>,
    dir: TempDir,
}

impl Cache {
    /// An empty one.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = ArtifactStore::open(dir.path().join("cache")).unwrap();
        Self {
            dir,
            store: Arc::new(store),
        }
    }

    /// The question for `variants`.
    fn ask(
        &self,
        variants: &[&str],
    ) -> impl Fn() -> apvm_storage::Result<BuildClaim> + Send + Sync + 'static {
        let store = Arc::clone(&self.store);
        let variants: Vec<_> = variants.iter().map(|v| Some(v.to_string())).collect();
        move || {
            let key = BuildKey::new("backwpup", "5.6.0", COMMIT)?;
            store.claim_build(&key, &variants)
        }
    }

    /// The answer for `variants` now.
    fn claim(&self, variants: &[&str]) -> BuildClaim {
        self.ask(variants)().unwrap()
    }

    /// Be the build that makes `variants`.
    fn hold(&self, variants: &[&str]) -> BuildLocks {
        match self.claim(variants) {
            BuildClaim::Mine(locks) => locks,
            other => panic!("{variants:?} not free: {other:?}"),
        }
    }

    /// Put `variants` in the cache.
    fn put(&self, variants: &[&str]) {
        let source = BuildSource::Branch("develop".to_string());
        let metadata =
            BuildMetadata::new("backwpup", "5.6.0", source, COMMIT, "develop".to_string());
        let files: Vec<_> = variants
            .iter()
            .map(|variant| {
                let path = self.dir.path().join(variant);
                std::fs::write(&path, variant).unwrap();
                SourceArtifact {
                    variant_id: Some(variant.to_string()),
                    path,
                    target_name: format!("{variant}.zip"),
                }
            })
            .collect();
        self.store.store(&metadata, &files).unwrap();
    }

    /// Whether nobody holds the lock of `variant` (not cached).
    fn is_free(&self, variant: &str) -> bool {
        matches!(self.claim(&[variant]), BuildClaim::Mine(_))
    }
}

/// Keeps what is reported, in words.
#[derive(Default)]
struct Told(Mutex<Vec<String>>);

impl ProgressReporter for Told {
    fn report(&self, event: &BuildEvent) {
        let words = match event {
            BuildEvent::PhaseStarted { phase, message } => format!("start {phase:?}: {message}"),
            BuildEvent::PhaseCompleted { phase } => format!("end {phase:?}"),
            BuildEvent::Warning(text) => format!("warning: {text}"),
            other => format!("{other:?}"),
        };
        self.0.lock().unwrap().push(words);
    }
}

impl Told {
    /// All of it.
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// The limits of the tests: an hour, so a wait may take 15 min.
fn limits() -> BuildLimits {
    BuildLimits::default()
}

/// Take the turn of a build of `variants`, and `meanwhile` run what others do.
///
/// # Returns
///
/// The turn, what was reported, and how long the build waited.
async fn turn_while(
    cache: &Cache,
    variants: &[&str],
    meanwhile: impl Future<Output = ()>,
) -> (Turn, Vec<String>, Duration) {
    let (told, start) = (Told::default(), Instant::now());
    let turn = async {
        let turn = take_turn(cache.ask(variants), BUILD, limits(), &told).await;
        (turn, start.elapsed())
    };
    let ((turn, waited), ()) = tokio::join!(turn, meanwhile);
    (turn, told.all(), waited)
}

/// Whether `turn` is to build with locks.
fn has_locks(turn: &Turn) -> bool {
    matches!(turn, Turn::Build(Some(_)))
}

/// Whether `turn` is to build without a lock.
fn has_none(turn: &Turn) -> bool {
    matches!(turn, Turn::Build(None))
}

// ---- the decision -----------------------------------------------------------

/// The time `next` says to wait.
fn pause(next: Next) -> Duration {
    match next {
        Next::Wait(pause) => pause,
        other => panic!("no wait: {other:?}"),
    }
}

/// Why `next` gives up.
fn reason(next: Next) -> GivenUp {
    match next {
        Next::GiveUp(reason) => reason,
        other => panic!("not given up: {other:?}"),
    }
}

#[test]
fn an_answer_that_is_not_busy_ends_the_wait() {
    let cache = Cache::new();
    // However long it has waited already, and whoever ended meanwhile.
    let next = |claim| {
        let mut waiting = Waiting::new(secs(60));
        waiting.fruitless = FRUITLESS_BUILDS;
        match waiting.next(claim, secs(90)) {
            Next::Take(turn) => turn,
            other => panic!("{other:?}"),
        }
    };
    assert!(has_locks(&next(cache.claim(&["free"]))));
    assert!(has_none(&next(BuildClaim::Unusable)));
    cache.put(&["free"]);
    assert!(matches!(next(cache.claim(&["free"])), Turn::Cached));
}

#[test]
fn a_wait_ends_exactly_at_its_longest_time() {
    let cache = Cache::new();
    let _other = cache.hold(&["free"]);
    let mut waiting = Waiting::new(secs(60));
    let ms = Duration::from_millis;
    let mut after = |waited| waiting.next(cache.claim(&["free"]), waited);
    assert_eq!(pause(after(Duration::ZERO)), POLL);
    assert_eq!(pause(after(ms(59_500))), POLL);
    // The last pause ends with the time, not after it.
    assert_eq!(pause(after(ms(59_900))), ms(100));
    assert_eq!(reason(after(secs(60))), GivenUp::TooLong);
    assert_eq!(reason(after(secs(61))), GivenUp::TooLong);
}

#[test]
fn only_builds_that_ended_without_a_result_are_counted() {
    let cache = Cache::new();
    let mut waiting = Waiting::new(secs(60));
    let mut next = || waiting.next(cache.claim(&["free", "pro", "de"]), secs(1));
    let (free, pro) = (cache.hold(&["free"]), cache.hold(&["pro"]));
    let de = cache.hold(&["de"]);
    assert_eq!(pause(next()), POLL);
    // The same holders.
    assert_eq!(pause(next()), POLL);
    // One is done; the others go on.
    cache.put(&["de"]);
    drop(de);
    assert_eq!(pause(next()), POLL);
    // One failed and somebody else took over, while the other goes on.
    drop(free);
    let free = cache.hold(&["free"]);
    assert_eq!(pause(next()), POLL);
    assert_eq!(pause(next()), POLL);
    // The second.
    drop(pro);
    let pro = cache.hold(&["pro"]);
    assert_eq!(reason(next()), GivenUp::NoResult);
    drop((free, pro));
}

// ---- asking and waiting -----------------------------------------------------

#[test]
fn a_build_nobody_else_makes_starts_at_once_and_reports_nothing() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let _other = cache.hold(&["free"]);
        let start = Instant::now();

        // One of its variants is free: nothing to gain from waiting.
        let (turn, told, waited) = turn_while(&cache, &["free", "pro"], async {}).await;

        assert!(has_locks(&turn));
        assert!(!cache.is_free("pro"), "locked for others");
        assert_eq!((told.len(), waited), (0, Duration::ZERO));
        assert_eq!(start.elapsed(), Duration::ZERO);
        free(match turn {
            Turn::Build(locks) => locks,
            Turn::Cached => None,
        })
        .await;
        assert!(cache.is_free("pro"));
    });
}

#[test]
fn a_result_that_is_there_at_the_first_question_is_no_reason_to_look_again() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        cache.put(&["free"]);
        let (turn, told, _) = turn_while(&cache, &["free"], async {}).await;
        assert!(has_none(&turn), "{turn:?}");
        assert_eq!(told, [""; 0]);
    });
}

#[test]
fn a_build_waits_until_the_other_one_has_stored_its_result() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let other = cache.hold(&["free"]);
        let stores = async {
            sleep(secs(300)).await;
            cache.put(&["free"]);
            // Served as soon as it is there, not once the lock is free.
            sleep(secs(5)).await;
            drop(other);
        };

        let (turn, told, waited) = turn_while(&cache, &["free"], stores).await;

        assert!(matches!(turn, Turn::Cached), "{turn:?}");
        assert_eq!(told, WAITED);
        assert!(waited >= secs(300) && waited <= secs(301), "{waited:?}");
    });
}

#[test]
fn a_build_takes_over_from_one_that_ended_without_a_result() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let other = cache.hold(&["free"]);
        let fails = async {
            sleep(secs(300)).await;
            drop(other);
        };

        let (turn, told, waited) = turn_while(&cache, &["free"], fails).await;

        assert!(has_locks(&turn), "{turn:?}");
        assert!(!cache.is_free("free"), "locked for others");
        assert_eq!(told, WAITED);
        assert!(waited <= secs(301), "{waited:?}");
    });
}

#[test]
fn after_a_failure_one_waiter_builds_and_after_two_all_do() {
    on_a_paused_clock(|| async {
        const WAITERS: usize = 10;
        let (cache, told) = (Arc::new(Cache::new()), Arc::new(Told::default()));
        let start = Instant::now();
        let first = cache.hold(&["free"]);
        let mut waiters = JoinSet::new();
        for _ in 0..WAITERS {
            let (cache, told) = (Arc::clone(&cache), Arc::clone(&told));
            waiters.spawn(async move {
                let turn = take_turn(cache.ask(&["free"]), BUILD, limits(), &*told).await;
                let began = start.elapsed();
                // Builds for a minute, then fails too.
                sleep(secs(60)).await;
                (began, has_locks(&turn))
            });
        }
        sleep(secs(60)).await;
        drop(first);
        let mut began = waiters.join_all().await;
        began.sort();

        // Neither a herd after the first failure nor a queue after the second.
        let (second, rest) = began.split_first().unwrap();
        assert!(second.0 <= secs(61) && second.1, "{second:?}");
        let third_round = secs(120)..=secs(122);
        assert!(
            rest.iter().all(|(at, _)| third_round.contains(at)),
            "{rest:?}"
        );
        let with_locks = rest.iter().filter(|(_, locks)| *locks).count();
        assert_eq!(with_locks, 1, "{rest:?}");
        // Each told of its wait, and of nothing to worry about.
        let told = told.all();
        assert_eq!(told.len(), WAITERS * 2);
        assert!(told.iter().all(|event| WAITED.contains(&event.as_str())));
    });
}

#[test]
fn a_wait_that_takes_too_long_ends_with_one_warning() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let _hangs = cache.hold(&["free"]);
        let limits = |build, step| BuildLimits {
            build: Some(build),
            step,
        };
        for (limits, longest, named) in [
            (BuildLimits::default(), secs(900), "15 min"),
            (limits(secs(480), None), secs(120), "2 min"),
            (limits(secs(3_601), None), secs(900), "15 min"),
            (limits(secs(1), None), Duration::from_millis(250), "250 ms"),
            (limits(secs(3_600), Some(secs(45))), secs(45), "45 s"),
        ] {
            let (told, start) = (Told::default(), Instant::now());
            let turn = take_turn(cache.ask(&["free"]), BUILD, limits, &told).await;

            assert!(has_none(&turn), "{turn:?}");
            assert_eq!(start.elapsed(), longest, "{limits:?}");
            let [start, end] = WAITED;
            let warning = format!(
                "warning: another build of backwpup v5.6.0 @ a1b2c3d is still running after \
                 {named}; building it here too"
            );
            assert_eq!(told.all(), [start, end, &warning]);
        }
    });
}

#[test]
fn a_new_holder_does_not_start_the_wait_anew() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let first = cache.hold(&["free"]);
        let taken_over = async {
            // Between two questions: none can take the lock meanwhile.
            sleep(secs(600) + POLL / 2).await;
            drop(first);
            cache.hold(&["free"])
        };
        let (told, start) = (Told::default(), Instant::now());
        let turn = async {
            let turn = take_turn(cache.ask(&["free"]), BUILD, limits(), &told).await;
            (turn, start.elapsed())
        };
        // The second one holds the lock until the end of the test.
        let ((turn, waited), _second) = tokio::join!(turn, taken_over);

        assert!(has_none(&turn), "{turn:?}");
        assert_eq!(waited, secs(900), "15 min in all");
        assert_eq!(told.all().len(), 3, "one wait and one warning");
    });
}

#[test]
fn a_limit_too_small_to_wait_builds_at_once_and_says_nothing() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let _hangs = cache.hold(&["free"]);
        let limits = BuildLimits {
            build: Some(Duration::from_nanos(3)),
            step: None,
        };
        let (told, start) = (Told::default(), Instant::now());
        let turn = take_turn(cache.ask(&["free"]), BUILD, limits, &told).await;
        assert!(has_none(&turn), "{turn:?}");
        assert_eq!(told.all(), [""; 0]);
        assert_eq!(start.elapsed(), Duration::ZERO);
    });
}

#[test]
fn a_wait_counts_for_the_build_limit_and_leaves_three_quarters_of_it() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let _hangs = cache.hold(&["free"]);
        let limits = BuildLimits {
            build: Some(secs(480)),
            step: None,
        };
        // A build of 278 s beside an identical one was the case against
        // counting the wait while that could take half the limit.
        for (work, ended) in [(278, Ok(398)), (359, Ok(479)), (361, Err(480))] {
            let start = Instant::now();
            let build = async {
                let turn = take_turn(cache.ask(&["free"]), BUILD, limits, &NullReporter);
                assert!(has_none(&turn.await));
                sleep(secs(work)).await;
                Ok(())
            };
            let built = within(limits.build, None, build).await;
            let took = start.elapsed().as_secs();
            assert_eq!(built.map(|()| took).map_err(|_| took), ended, "{work} s");
        }
    });
}

#[test]
fn a_wait_ends_with_the_build_limit_if_that_comes_first() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let _hangs = cache.hold(&["free"]);
        let (told, start) = (Told::default(), Instant::now());
        let build = async {
            // What came before the wait left less than a quarter.
            sleep(secs(3_000)).await;
            Ok(take_turn(cache.ask(&["free"]), BUILD, limits(), &told).await)
        };
        let ended = within(limits().build, None, build).await;
        assert!(ended.is_err(), "{ended:?}");
        assert_eq!(start.elapsed(), secs(3_600));
        assert_eq!(told.all(), WAITED[..1], "as any phase that is stopped");
    });
}

#[test]
fn a_wait_is_measured_from_its_begin() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let _hangs = cache.hold(&["free"]);
        // The first question is answered after 5 s.
        let (answer, answered) = mpsc::channel::<()>();
        let (answered, claim) = (Mutex::new(answered), cache.ask(&["free"]));
        let ask = move || {
            // Ends when the sender is dropped; later questions go on at once.
            let _ = answered.lock().unwrap().recv();
            claim()
        };
        let start = Instant::now();
        let slowly = async {
            tokio::time::advance(secs(5)).await;
            drop(answer);
        };
        let turn = take_turn(ask, BUILD, limits(), &NullReporter);
        let (turn, ()) = tokio::join!(turn, slowly);
        assert!(has_none(&turn), "{turn:?}");
        assert_eq!(start.elapsed(), secs(5 + 900));
    });
}

#[test]
fn a_cancelled_waiter_leaves_the_other_build_alone() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        let other = cache.hold(&["free"]);
        let told = Told::default();
        let turn = take_turn(cache.ask(&["free"]), BUILD, limits(), &told);

        let cancelled = tokio::time::timeout(secs(60), turn).await;

        assert!(cancelled.is_err(), "it waits: {cancelled:?}");
        assert_eq!(told.all(), WAITED[..1], "as any phase that is cancelled");
        assert!(!cache.is_free("free"), "still the other build's");
        drop(other);
        assert!(cache.is_free("free"), "the waiter took nothing");
    });
}

// ---- answers that do not come -------------------------------------------------

#[test]
fn without_a_usable_answer_a_build_starts_and_says_nothing() {
    on_a_paused_clock(|| async {
        let cache = Cache::new();
        cache.put(&["free"]);
        let stored = cache.store.find_by_commit("backwpup", "5.6.0", COMMIT);
        let file = stored.unwrap().unwrap().artifacts[0].path.clone();
        std::fs::write(file, "damaged").unwrap();
        let (turn, told, _) = turn_while(&cache, &["pro"], async {}).await;
        assert!(has_none(&turn), "{turn:?}");
        assert_eq!(told, [""; 0]);

        type Ask = fn() -> apvm_storage::Result<BuildClaim>;
        let fails: Ask = || {
            let source = std::io::Error::other("no locks here");
            let context = "locking".to_string();
            Err(apvm_storage::Error::Io { context, source })
        };
        let panics: Ask = || panic!("a bug");
        for ask in [fails, panics] {
            let told = Told::default();
            let turn = take_turn(ask, BUILD, limits(), &told).await;
            assert!(has_none(&turn), "{turn:?}");
            assert_eq!(told.all(), [""; 0]);
        }
    });
}

/// Run a turn whose question number `hangs` has no answer in time. The clock
/// moves on by `limit`, when the turn must end; the answer, which locks what is
/// free, comes just after that.
///
/// # Returns
///
/// What was reported.
fn turn_without_an_answer(
    cache: &Cache,
    hangs: u32,
    limits: BuildLimits,
    limit: Duration,
) -> Vec<String> {
    let runtime = paused_runtime();
    let (over, is_over) = mpsc::channel::<()>();
    let (is_over, asked) = (Mutex::new(is_over), AtomicU32::new(0));
    let hanging = Arc::new(Notify::new());
    let (hangs_now, claim) = (Arc::clone(&hanging), cache.ask(&["free"]));
    let ask = move || {
        if asked.fetch_add(1, Ordering::Relaxed) + 1 == hangs {
            hangs_now.notify_one();
            // Ends when the sender is dropped, also by a failed test.
            let _ = is_over.lock().unwrap().recv();
        }
        claim()
    };
    let told = Told::default();
    runtime.block_on(async {
        let time_passes = async {
            let over = over;
            hanging.notified().await;
            let nearly = limit - Duration::from_millis(1);
            tokio::time::advance(nearly).await;
            let asked_at = Instant::now();
            tokio::time::advance(limit - nearly).await;
            // Lets the turn end first, if it does.
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            drop(over);
            asked_at
        };
        let turn = async {
            let turn = take_turn(ask, BUILD, limits, &told).await;
            (turn, Instant::now())
        };
        let ((turn, ended), nearly) = tokio::join!(turn, time_passes);
        assert!(has_none(&turn), "{turn:?}");
        assert!(ended > nearly, "it waited for the answer");
    });
    // Ends once the late answer was given.
    drop(runtime);
    told.all()
}

#[test]
fn a_question_without_an_answer_is_given_up_and_a_late_lock_is_freed() {
    must_end(|| {
        let cache = Cache::new();
        let told = turn_without_an_answer(&cache, 1, limits(), secs(10));
        assert_eq!(told, [""; 0]);
        assert!(cache.is_free("free"), "nobody holds the late lock");

        // The limit of a step, if that is shorter.
        let limits = BuildLimits {
            build: None,
            step: Some(secs(3)),
        };
        turn_without_an_answer(&cache, 1, limits, secs(3));
    });
}

#[test]
fn a_wait_ends_when_the_cache_stops_answering() {
    must_end(|| {
        let cache = Cache::new();
        let other = cache.hold(&["free"]);
        let told = turn_without_an_answer(&cache, 3, limits(), secs(10));
        // Without a warning: the other build is none of the user's problems.
        assert_eq!(told, WAITED);
        drop(other);
    });
}

#[test]
fn nothing_to_free_is_fine() {
    on_a_paused_clock(|| async {
        free(None).await;
        free(Some(BuildLocks::default())).await;
    });
}

#[test]
fn locks_that_cannot_be_freed_yet_are_not_waited_for() {
    must_end(|| {
        let cache = Cache::new();
        let locks = cache.hold(&["free"]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (release, released) = mpsc::channel::<()>();
        runtime.block_on(async {
            // The pool's only thread is taken, so freeing stays queued. Not for
            // ever: if it is waited for, the next assertion fails.
            let blocker = tokio::task::spawn_blocking(move || released.recv_timeout(secs(10)));

            free_within(Some(locks), Duration::from_millis(50)).await;
            assert!(!cache.is_free("free"), "not freed yet");

            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            // Queued behind the freeing, on the same thread.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(cache.is_free("free"), "freed in the background");
        });
    });
}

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
use crate::commands::deadline::within_unless_paused;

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

/// The limits of the tests: an hour, so a wait may take half of one.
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
    let (told, clock) = (Told::default(), WaitClock::default());
    let turn = take_turn(cache.ask(variants), BUILD, limits(), &clock, &told);
    let (turn, ()) = tokio::join!(turn, meanwhile);
    assert!(!clock.is_paused(), "the clock goes on");
    (turn, told.all(), clock.paused())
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

#[tokio::test(start_paused = true)]
async fn a_build_nobody_else_makes_starts_at_once_and_reports_nothing() {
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
}

#[tokio::test(start_paused = true)]
async fn a_result_that_is_there_at_the_first_question_is_no_reason_to_look_again() {
    let cache = Cache::new();
    cache.put(&["free"]);
    let (turn, told, _) = turn_while(&cache, &["free"], async {}).await;
    assert!(has_none(&turn), "{turn:?}");
    assert_eq!(told, [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_build_waits_until_the_other_one_has_stored_its_result() {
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
}

#[tokio::test(start_paused = true)]
async fn a_build_takes_over_from_one_that_ended_without_a_result() {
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
}

#[tokio::test(start_paused = true)]
async fn after_a_failure_one_waiter_builds_and_after_two_all_do() {
    const WAITERS: usize = 10;
    let (cache, told) = (Arc::new(Cache::new()), Arc::new(Told::default()));
    let start = Instant::now();
    let first = cache.hold(&["free"]);
    let mut waiters = JoinSet::new();
    for _ in 0..WAITERS {
        let (cache, told) = (Arc::clone(&cache), Arc::clone(&told));
        waiters.spawn(async move {
            let clock = WaitClock::default();
            let turn = take_turn(cache.ask(&["free"]), BUILD, limits(), &clock, &*told).await;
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
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_takes_too_long_ends_with_one_warning() {
    let cache = Cache::new();
    let _hangs = cache.hold(&["free"]);

    let (turn, told, waited) = turn_while(&cache, &["free"], async {}).await;

    assert!(has_none(&turn), "{turn:?}");
    assert_eq!(waited, limits().longest_wait());
    let [start, end] = WAITED;
    let warning = "warning: another build of backwpup v5.6.0 @ a1b2c3d is still running after \
                   30 min; building it here too";
    assert_eq!(told, [start, end, warning]);
}

#[tokio::test(start_paused = true)]
async fn waiting_does_not_count_for_the_build_limit() {
    let cache = Cache::new();
    let limits = BuildLimits {
        build: Some(secs(480)),
        step: None,
    };
    for (work, in_time) in [(secs(470), true), (secs(481), false)] {
        let _hangs = cache.hold(&["free"]);
        let (clock, start) = (WaitClock::default(), Instant::now());
        let build = async {
            let turn = take_turn(cache.ask(&["free"]), BUILD, limits, &clock, &NullReporter);
            assert!(has_none(&turn.await));
            sleep(work).await;
            Ok(())
        };
        let built = within_unless_paused(limits.build, &clock, build).await;
        assert_eq!(built.is_ok(), in_time, "{built:?}");
        // The wait took all it may, and the build had its whole limit too.
        assert_eq!(start.elapsed(), secs(480) + work.min(secs(480)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_waiter_leaves_the_other_build_alone() {
    let cache = Cache::new();
    let other = cache.hold(&["free"]);
    let (told, clock) = (Told::default(), WaitClock::default());
    let turn = take_turn(cache.ask(&["free"]), BUILD, limits(), &clock, &told);

    let cancelled = tokio::time::timeout(secs(60), turn).await;

    assert!(cancelled.is_err(), "it waits: {cancelled:?}");
    assert!(!clock.is_paused());
    assert_eq!(told.all(), WAITED[..1], "as any phase that is cancelled");
    assert!(!cache.is_free("free"), "still the other build's");
    drop(other);
    assert!(cache.is_free("free"), "the waiter took nothing");
}

// ---- answers that do not come -------------------------------------------------

#[tokio::test(start_paused = true)]
async fn without_a_usable_answer_a_build_starts_and_says_nothing() {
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
        let (told, clock) = (Told::default(), WaitClock::default());
        let turn = take_turn(ask, BUILD, limits(), &clock, &told).await;
        assert!(has_none(&turn), "{turn:?}");
        assert_eq!(told.all(), [""; 0]);
    }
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
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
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
    let (told, clock) = (Told::default(), WaitClock::default());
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
            let turn = take_turn(ask, BUILD, limits, &clock, &told).await;
            (turn, Instant::now())
        };
        let ((turn, ended), nearly) = tokio::join!(turn, time_passes);
        assert!(has_none(&turn), "{turn:?}");
        assert!(ended > nearly, "it waited for the answer");
        assert!(!clock.is_paused(), "no pause that lasts for ever");
    });
    // Ends once the late answer was given.
    drop(runtime);
    told.all()
}

#[test]
fn a_question_without_an_answer_is_given_up_and_a_late_lock_is_freed() {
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
}

#[test]
fn a_wait_ends_when_the_cache_stops_answering() {
    let cache = Cache::new();
    let other = cache.hold(&["free"]);
    let told = turn_without_an_answer(&cache, 3, limits(), secs(10));
    // Without a warning: the other build is none of the user's problems.
    assert_eq!(told, WAITED);
    drop(other);
}

#[tokio::test]
async fn nothing_to_free_is_fine() {
    free(None).await;
    free(Some(BuildLocks::default())).await;
}

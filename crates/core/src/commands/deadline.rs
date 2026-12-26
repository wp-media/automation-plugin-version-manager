//! Time limits of a build: what a request asks for ([`BuildLimits`]) and how
//! work is stopped at its limit: a step by [`within`], the whole build by
//! [`within_unless_paused`], whose clock ([`WaitClock`]) can stand still.
//!
//! Dropping work is what stops it: that kills the processes it started and
//! removes its temporary workspace. Work already handed to a blocking thread
//! (cache lookups and writes) ends on its own, without touching the output
//! directory.

use std::pin::pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::time::Instant;

use crate::error::{Error, Result};

#[cfg(test)]
mod pause_tests;

/// How long a build or warm may take
/// ([`BuildRequest::limits`](crate::BuildRequest::limits),
/// [`WarmRequest::limits`](crate::WarmRequest::limits)). `None` is no limit;
/// the default is [`Self::DEFAULT_BUILD`] and [`Self::DEFAULT_STEP`].
///
/// What runs out of time ends with [`Error::BuildTimedOut`]; a limit of zero
/// is refused with [`Error::Config`] before anything else happens. A limit
/// panics on a Tokio runtime without time enabled (`enable_all` enables it).
///
/// To cancel a build at any moment, drop its future: it stops the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildLimits {
    /// The longest time from the start of the call to the delivery of the
    /// artifacts: opening the cache, resolving, cloning, building, copying.
    ///
    /// Not covered is time spent waiting for another build of the same
    /// artifacts ([`BuildPhase::WaitForBuild`](crate::BuildPhase)): at most
    /// the shorter of the two limits, a missing one counting as its default.
    /// So a call can take this limit plus that wait, 1 h 30 min by default;
    /// for a hard ceiling, put a timeout of your own around it.
    ///
    /// Nor is what follows delivery, so a delivered build is never reported
    /// as timed out: writing it to the cache and closing the cache (at most
    /// 90 s in all). For a warm the cache write is the result, so it is
    /// covered. Work that can't be interrupted (e.g. a builder's own Rust
    /// hook) is stopped only once it returns.
    pub build: Option<Duration>,
    /// The longest time for one step; each has all of it, and the error names
    /// the one that was stopped:
    ///
    /// - `resolve the reference`: each GitHub or git lookup before the clone;
    /// - `clone`, `check out`;
    /// - the builder's own name of a step: each tool install, setup or build
    ///   command;
    /// - `download the release`: all assets together;
    /// - `write the cache`: of a warm only.
    ///
    /// Two of them do not end the build: an optional tool that is not
    /// installed in time is a warning, and a version not found in time before
    /// the clone is read after it. Opening the cache and looking a build up in
    /// it only count for [`Self::build`]; waiting for another build counts for
    /// neither.
    pub step: Option<Duration>,
}

/// The names of the pipeline's own steps, as [`Error::BuildTimedOut`] shows
/// them. A builder's command goes by its label.
pub(crate) mod step {
    /// Each lookup before the clone.
    pub(crate) const RESOLVE: &str = "resolve the reference";
    /// Clone and fetch.
    pub(crate) const CLONE: &str = "clone";
    /// From the clone to the verified commit, uncommitted changes included.
    pub(crate) const CHECK_OUT: &str = "check out";
    /// One question whether another build makes the same artifacts. Never in
    /// an error: without an answer the build goes on.
    pub(crate) const CLAIM: &str = "look for another build";
    /// All assets of a release.
    pub(crate) const DOWNLOAD: &str = "download the release";
    /// The cache write of a warm.
    pub(crate) const WRITE_CACHE: &str = "write the cache";
}

impl Default for BuildLimits {
    /// [`Self::DEFAULT_BUILD`] for the build, [`Self::DEFAULT_STEP`] for each
    /// step.
    fn default() -> Self {
        Self {
            build: Some(Self::DEFAULT_BUILD),
            step: Some(Self::DEFAULT_STEP),
        }
    }
}

impl BuildLimits {
    /// The longest time a build or warm takes unless told otherwise: 1 hour.
    pub const DEFAULT_BUILD: Duration = Duration::from_secs(60 * 60);

    /// The longest time each step takes unless told otherwise: 30 minutes.
    pub const DEFAULT_STEP: Duration = Duration::from_secs(30 * 60);

    /// Check that every limit is above zero.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] naming the limit that is zero.
    pub(crate) fn check(&self) -> Result<()> {
        for (what, limit) in [("build", self.build), ("step", self.step)] {
            if limit.is_some_and(|limit| limit.is_zero()) {
                return Err(Error::Config(format!(
                    "the time limit of a {what} must be greater than zero"
                )));
            }
        }
        Ok(())
    }

    /// The longest time a build waits, in all, for others that make the same
    /// artifacts: the shorter limit, as neither one step nor the wait should
    /// outlast it. A missing limit counts as its default, so every wait ends.
    pub(crate) fn longest_wait(&self) -> Duration {
        let step = self.step.unwrap_or(Self::DEFAULT_STEP);
        step.min(self.build.unwrap_or(Self::DEFAULT_BUILD))
    }
}

/// Run `work`, stopping it once `limit` has passed (`None`: never).
///
/// `work` is dropped before the error is returned, so its processes were
/// killed and its workspace removed by then. It is polled before the clock is
/// looked at: work that is done wins, however late. It is boxed, so limits
/// can be nested without the futures around them doubling in size each time.
///
/// # Arguments
///
/// * `limit` - The longest time `work` may take
/// * `step` - The step's name for the error; a whole build has none, and is
///   limited by [`within_unless_paused`]
/// * `work` - What to run
///
/// # Errors
///
/// `work`'s own error, or [`Error::BuildTimedOut`] at the limit.
///
/// # Panics
///
/// With a limit, outside a Tokio runtime with time enabled.
pub(crate) fn within<T>(
    limit: Option<Duration>,
    step: Option<&str>,
    work: impl Future<Output = Result<T>>,
) -> impl Future<Output = Result<T>> {
    let work = Box::pin(work);
    async move {
        let Some(limit) = limit else {
            return work.await;
        };
        #[cfg(test)]
        let _armed = step.map(armed::enter);
        // A limit too far away for the clock never expires (tokio's `timeout`).
        match tokio::time::timeout(limit, work).await {
            Ok(outcome) => outcome,
            Err(_) => Err(Error::BuildTimedOut {
                limit,
                step: step.map(str::to_string),
            }),
        }
    }
}

/// The clock of one call's build limit ([`within_unless_paused`]): it can
/// stand still ([`Self::pause`]) while the build only waits for others.
///
/// One per call, handed down as a parameter: calls sharing one would pause
/// each other. Only the limited work itself may pause it: the limit learns of
/// a change when it polls the work, so a guard held outside of it would be
/// noticed at the next wake-up only. That both are borrowed keeps them out of
/// spawned tasks; the rest is up to the caller.
#[derive(Debug, Default)]
pub(crate) struct WaitClock(Mutex<Pauses>);

/// What a [`WaitClock`] knows. It stands still while `guards` is above zero.
#[derive(Debug, Default)]
struct Pauses {
    /// The [`PauseGuard`]s alive.
    guards: usize,
    /// When the pause under way began: with the first of `guards`.
    since: Option<Instant>,
    /// The length of all pauses that ended.
    ended: Duration,
}

impl WaitClock {
    /// Stop the clock until the guard is dropped; with several guards, until
    /// the last one is. Time under several guards counts once.
    pub(crate) fn pause(&self) -> PauseGuard<'_> {
        let mut pauses = self.pauses();
        pauses.guards += 1;
        pauses.since.get_or_insert_with(Instant::now);
        PauseGuard(self)
    }

    /// Whether the clock stands still now.
    pub(crate) fn is_paused(&self) -> bool {
        self.pauses().guards > 0
    }

    /// How long the clock has stood still in all, a pause under way included.
    pub(crate) fn paused(&self) -> Duration {
        let pauses = self.pauses();
        pauses.ended.saturating_add(under_way(pauses.since))
    }

    /// End the pause of one guard.
    fn resume(&self) {
        let mut pauses = self.pauses();
        pauses.guards = pauses.guards.saturating_sub(1);
        if pauses.guards == 0 {
            let last = under_way(pauses.since.take());
            pauses.ended = pauses.ended.saturating_add(last);
        }
    }

    /// The state, locked: never across an `await`. A panic elsewhere cannot
    /// leave it half changed, so a poisoned lock is no reason to fail.
    fn pauses(&self) -> MutexGuard<'_, Pauses> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The time since `since`; zero for `None`, or if the clock went backwards.
fn under_way(since: Option<Instant>) -> Duration {
    since.map_or(Duration::ZERO, |since| {
        Instant::now().saturating_duration_since(since)
    })
}

/// Keeps a [`WaitClock`] still until dropped, however that happens (also by a
/// cancel or a panic).
#[must_use = "the clock goes on once this is dropped"]
#[derive(Debug)]
pub(crate) struct PauseGuard<'a>(&'a WaitClock);

impl Drop for PauseGuard<'_> {
    fn drop(&mut self) {
        self.0.resume();
    }
}

/// [`within`] for a whole build, not counting the time `clock` stands still:
/// `work` is stopped once it has run for `limit` besides its pauses, and
/// never during one.
///
/// Only `work` may pause `clock` ([`WaitClock`]): both are polled together, so
/// the timer is set right after the poll that let the clock go on, even if `work`
/// is never woken again. As with [`within`], work that is done wins, and
/// `work` is boxed and dropped before the error is returned.
///
/// # Arguments
///
/// * `limit` - The longest time `work` may take, its pauses not counted
/// * `clock` - The clock of this call, not paused before
/// * `work` - What to run
///
/// # Errors
///
/// `work`'s own error, or [`Error::BuildTimedOut`] with `limit` as given.
///
/// # Panics
///
/// As [`within`].
pub(crate) fn within_unless_paused<T>(
    limit: Option<Duration>,
    clock: &WaitClock,
    work: impl Future<Output = Result<T>>,
) -> impl Future<Output = Result<T>> {
    let mut work = Box::pin(work);
    async move {
        let Some(limit) = limit else {
            return work.await;
        };
        // For a limit too far away for the clock, tokio picks a far future.
        let mut timer = pin!(tokio::time::sleep(limit));
        let end = timer.deadline();
        let in_time = std::future::poll_fn(|context| {
            if let Poll::Ready(outcome) = work.as_mut().poll(context) {
                return Poll::Ready(Some(outcome));
            }
            if clock.is_paused() {
                return Poll::Pending;
            }
            // Beyond what the clock can show: never.
            let Some(end) = end.checked_add(clock.paused()) else {
                return Poll::Pending;
            };
            if timer.deadline() != end {
                timer.as_mut().reset(end);
            }
            // Unconstrained: work that used up tokio's budget for this poll
            // must not keep the timer from being looked at.
            let timer = pin!(tokio::task::unconstrained(timer.as_mut()));
            timer.poll(context).map(|()| None)
        })
        .await;
        in_time.unwrap_or(Err(Error::BuildTimedOut { limit, step: None }))
    }
}

/// Test seam: the limited steps of the current thread, so a test can check
/// every pause of the pipeline (`build::step_limit_tests`).
#[cfg(test)]
pub(crate) mod armed {
    use std::cell::RefCell;

    thread_local! {
        /// The steps under way, the innermost last.
        static UNDER_WAY: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        /// Every step started, in order.
        static STARTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// Ends its step when dropped.
    pub(super) struct Armed;

    impl Drop for Armed {
        fn drop(&mut self) {
            UNDER_WAY.with_borrow_mut(|steps| steps.pop());
        }
    }

    /// Start `step`.
    pub(super) fn enter(step: &str) -> Armed {
        UNDER_WAY.with_borrow_mut(|steps| steps.push(step.to_string()));
        STARTED.with_borrow_mut(|steps| steps.push(step.to_string()));
        Armed
    }

    /// Whether a limited step is under way.
    pub(crate) fn is_armed() -> bool {
        UNDER_WAY.with_borrow(|steps| !steps.is_empty())
    }

    /// The steps started since the last call, repetitions in a row left out.
    pub(crate) fn take_started() -> Vec<String> {
        let mut steps = STARTED.take();
        steps.dedup();
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::time::{Instant, sleep};

    const HOUR: Duration = Duration::from_secs(3600);

    /// Work that takes `duration`, then returns 7.
    async fn seven_after(duration: Duration) -> Result<u8> {
        sleep(duration).await;
        Ok(7)
    }

    /// Sets its flag when dropped, as a workspace or a child is cleaned up.
    struct Cleanup<'a>(&'a Cell<bool>);

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_ends_in_time_returns_its_own_outcome() {
        let in_time = seven_after(HOUR - Duration::from_millis(1));
        assert_eq!(within(Some(HOUR), None, in_time).await.unwrap(), 7);

        let failing = async { Err::<(), _>(Error::Build("broke".into())) };
        let err = within(Some(HOUR), None, failing).await.unwrap_err();
        assert!(matches!(err, Error::Build(_)), "{err:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn work_past_its_limit_is_dropped_then_reported() {
        for step in [None, Some("clone")] {
            let (start, cleaned) = (Instant::now(), Cell::new(false));
            let work = async {
                let _cleanup = Cleanup(&cleaned);
                seven_after(HOUR * 2).await
            };

            let err = within(Some(HOUR), step, work).await.unwrap_err();

            assert!(cleaned.get(), "dropped before the error is returned");
            assert_eq!(start.elapsed(), HOUR);
            let Error::BuildTimedOut { limit, step: named } = err else {
                panic!("{err:?}");
            };
            assert_eq!((limit, named.as_deref()), (HOUR, step));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_limit_work_takes_as_long_as_it_needs() {
        let year = HOUR * 24 * 365;
        assert_eq!(within(None, None, seven_after(year)).await.unwrap(), 7);
    }

    #[test]
    fn without_a_limit_no_timer_is_needed() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let done = runtime.block_on(within(None, None, async { Ok(7) }));
        assert_eq!(done.unwrap(), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_is_done_wins_over_a_limit_already_passed() {
        // Synchronous work: the clock moves on without a pause in between.
        let late = async {
            let mut advance = std::pin::pin!(tokio::time::advance(HOUR * 2));
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            let _ = advance.as_mut().poll(&mut context);
            Ok(7)
        };
        let start = Instant::now();
        assert_eq!(within(Some(HOUR), None, late).await.unwrap(), 7);
        assert_eq!(start.elapsed(), HOUR * 2, "control: the limit had passed");
    }

    #[tokio::test(start_paused = true)]
    async fn huge_limits_neither_panic_nor_expire() {
        let halfway = Duration::from_secs(u64::MAX / 4);
        for limit in [Duration::MAX, halfway, Duration::from_millis(u64::MAX)] {
            let work = seven_after(HOUR * 24);
            assert_eq!(within(Some(limit), None, work).await.unwrap(), 7);
        }
    }

    #[tokio::test]
    async fn a_limit_does_not_grow_the_future_it_is_awaited_in() {
        let big = async {
            let held = [7_u8; 10_000];
            sleep(HOUR).await;
            Ok(held[0])
        };
        assert!(size_of_val(&big) >= 10_000, "control");
        let limited = within(Some(HOUR), None, within(Some(HOUR), None, big));
        assert!(size_of_val(&limited) < 1_000, "{}", size_of_val(&limited));
    }

    #[test]
    fn only_a_limit_of_zero_is_refused() {
        let least = Some(Duration::from_nanos(1));
        for limits in [
            BuildLimits::default(),
            BuildLimits {
                build: least,
                step: least,
            },
            // A step limit above the build limit is allowed.
            BuildLimits {
                build: least,
                step: Some(Duration::MAX),
            },
        ] {
            assert!(limits.check().is_ok(), "{limits:?}");
        }

        let zero = Some(Duration::ZERO);
        let build = BuildLimits {
            build: zero,
            step: least,
        };
        let step = BuildLimits {
            build: None,
            step: zero,
        };
        for (limits, named) in [(build, "build"), (step, "step")] {
            let err = limits.check().unwrap_err();
            assert!(matches!(err, Error::Config(_)), "{err:?}");
            assert!(err.to_string().contains(&format!("of a {named} ")), "{err}");
        }
    }

    #[test]
    fn a_wait_ends_at_the_shorter_limit_or_its_default() {
        let minutes = |count: u64| Duration::from_secs(count * 60);
        for (build, step, longest) in [
            (Some(60), Some(30), 30),
            (Some(8), Some(30), 8),
            (Some(60), Some(90), 60),
            (None, Some(120), 60),
            (Some(120), None, 30),
            (Some(5), None, 5),
            (None, None, 30),
        ] {
            let limits = BuildLimits {
                build: build.map(minutes),
                step: step.map(minutes),
            };
            assert_eq!(limits.longest_wait(), minutes(longest), "{limits:?}");
        }
    }

    #[test]
    fn by_default_a_build_has_an_hour_and_a_step_half_an_hour() {
        let limits = BuildLimits::default();
        assert_eq!((limits.build, limits.step), (Some(HOUR), Some(HOUR / 2)));
    }
}

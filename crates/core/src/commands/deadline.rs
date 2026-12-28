//! Time limits of a build: what a request asks for ([`BuildLimits`]) and how
//! work, a step or the whole build, is stopped at its limit ([`within`]).
//!
//! Dropping work is what stops it: that kills the processes it started and
//! removes its temporary workspace. Work already handed to a blocking thread
//! (cache lookups and writes) ends on its own, without touching the output
//! directory.

use std::time::Duration;

use crate::error::{Error, Result};

/// How long a build or warm may take
/// ([`BuildRequest::limits`](crate::BuildRequest::limits),
/// [`WarmRequest::limits`](crate::WarmRequest::limits), and for the build of an
/// install
/// [`BuildPackageRequest::limits`](crate::deploy::BuildPackageRequest::limits)).
/// `None` is no limit; the default is [`Self::DEFAULT_BUILD`] and [`Self::DEFAULT_STEP`].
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
    /// Waiting for another build of the same artifacts
    /// ([`BuildPhase::WaitForBuild`](crate::BuildPhase)) counts too. It takes
    /// at most a quarter of this limit, or [`Self::step`] if that is shorter
    /// (a missing limit counts as its default): 15 min by default. So a build
    /// that needs more than three quarters of its limit can time out after a
    /// full wait; one with `no_cache` never waits.
    ///
    /// Not covered is what follows delivery, so a delivered build is never
    /// reported as timed out: writing it to the cache and closing the cache
    /// (at most 90 s in all). For a warm the cache write is the result, so it
    /// is covered. Work that can't be interrupted (e.g. a builder's own Rust
    /// hook) is stopped only once it returns.
    pub build: Option<Duration>,
    /// The longest time for one step; each has all of it, and the error names
    /// the one that was stopped:
    ///
    /// - `resolve the reference`: each GitHub or git lookup before the clone;
    /// - `clone`, `check out`;
    /// - the builder's own name of a step: each tool install, setup or build
    ///   command;
    /// - of a build in a container also `Fetching the private libraries`,
    ///   `pack the sources`, `Making the container image`, `copy the sources into the container`,
    ///   `copy the zips out of the container` and `check the zips`. Finding the
    ///   engine, starting and ending the container have limits of their own,
    ///   about a minute each;
    /// - `download the release`: all assets together;
    /// - `add the license`: inspecting the built zip, with a license only;
    /// - `write the cache`: of a warm only.
    ///
    /// Two of them do not end the build: an optional tool that is not
    /// installed in time is a warning, and a version not found in time before
    /// the clone is read after it. Opening the cache, looking a build up in it
    /// and waiting for another build only count for [`Self::build`].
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
    /// All private libraries of a container build, together. Also the label of
    /// the step that is reported.
    pub(crate) const FETCH_LIBRARIES: &str = "Fetching the private libraries";
    /// The sources of a container build, as a tar.
    pub(crate) const PACK: &str = "pack the sources";
    /// Downloads included. Also the label of the step that is reported.
    pub(crate) const MAKE_IMAGE: &str = "Making the container image";
    /// The tar on its way into the container.
    pub(crate) const COPY_IN: &str = "copy the sources into the container";
    /// All zips of the build, together.
    pub(crate) const COPY_OUT: &str = "copy the zips out of the container";
    /// Inspecting the zips that came out of the container.
    pub(crate) const CHECK_ZIPS: &str = "check the zips";
    /// All assets of a release.
    pub(crate) const DOWNLOAD: &str = "download the release";
    /// Inspecting the zip a license goes into. Writing the licensed one is not
    /// awaited.
    pub(crate) const ADD_LICENSE: &str = "add the license";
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
    /// artifacts: a quarter of the build limit, which keeps running, so that
    /// most of it is left for an own build; or the step limit if shorter. A
    /// missing limit counts as its default, so every wait ends. Near zero for
    /// a tiny limit: the build then hardly waits, or not at all.
    pub(crate) fn longest_wait(&self) -> Duration {
        let quarter = self.build.unwrap_or(Self::DEFAULT_BUILD) / 4;
        // Rounded down for the warning that names it: `900 s`, not `900250 ms`.
        let quarter = match quarter.as_secs() {
            0 => quarter,
            seconds => Duration::from_secs(seconds),
        };
        quarter.min(self.step.unwrap_or(Self::DEFAULT_STEP))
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
/// * `step` - The step's name for the error; `None` for the whole build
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

    /// Move tokio's paused clock on by `duration` without a pause, as
    /// synchronous work does.
    fn advance_without_a_pause(duration: Duration) {
        let mut advance = std::pin::pin!(tokio::time::advance(duration));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let _ = advance.as_mut().poll(&mut context);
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

            let mut limited = std::pin::pin!(within(Some(HOUR), step, work));
            let err = limited.as_mut().await.unwrap_err();

            // `limited` still exists.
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
        let late = async {
            advance_without_a_pause(HOUR * 2);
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

    #[tokio::test(start_paused = true)]
    async fn work_due_at_the_same_moment_as_its_limit_wins() {
        assert_eq!(
            within(Some(HOUR), None, seven_after(HOUR)).await.unwrap(),
            7
        );
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_never_yields_by_itself_is_stopped_too() {
        // It uses up tokio's budget in every poll, which must not hide the timer.
        let work = async {
            for _ in 0..1_000_000 {
                advance_without_a_pause(Duration::from_secs(1));
                tokio::task::consume_budget().await;
            }
            Ok(())
        };
        let err = within(Some(HOUR), None, work).await.unwrap_err();
        assert!(matches!(err, Error::BuildTimedOut { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn a_limited_future_is_small_and_can_be_spawned() {
        /// Compiles only for what a multi-thread runtime can run.
        fn is_send(_: &impl Send) {}
        let big = async {
            let held = [7_u8; 10_000];
            sleep(HOUR).await;
            Ok(held[0])
        };
        assert!(size_of_val(&big) >= 10_000, "control");
        let limited = within(Some(HOUR), None, within(Some(HOUR), None, big));
        is_send(&limited);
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
    fn a_wait_ends_at_a_quarter_of_the_build_limit_or_at_the_step_limit() {
        let (secs, nanos) = (Duration::from_secs, Duration::from_nanos);
        let of = |build, step| BuildLimits { build, step }.longest_wait();

        assert_eq!(BuildLimits::default().longest_wait(), secs(900));
        // The step limit is shorter, or not; as long as the quarter.
        assert_eq!(of(Some(HOUR), Some(secs(60))), secs(60));
        assert_eq!(of(Some(secs(480)), Some(HOUR)), secs(120));
        assert_eq!(of(Some(HOUR), Some(secs(900))), secs(900));
        // A missing limit counts as its default.
        assert_eq!(of(None, Some(HOUR * 2)), secs(900));
        assert_eq!(of(None, Some(secs(60))), secs(60));
        assert_eq!(of(Some(HOUR * 24), None), HOUR / 2);
        assert_eq!(of(Some(secs(480)), None), secs(120));
        assert_eq!(of(None, None), secs(900));
        // Whole seconds, from one on.
        assert_eq!(of(Some(secs(3_603)), None), secs(900));
        assert_eq!(of(Some(secs(7)), None), secs(1));
        assert_eq!(of(Some(secs(3)), None), Duration::from_millis(750));
        // Neither the least nor the greatest limit is a problem.
        assert_eq!(of(Some(nanos(3)), None), Duration::ZERO);
        assert_eq!(of(Some(HOUR), Some(nanos(1))), nanos(1));
        assert_eq!(of(Some(Duration::MAX), Some(HOUR)), HOUR);
    }

    #[test]
    fn by_default_a_build_has_an_hour_and_a_step_half_an_hour() {
        let limits = BuildLimits::default();
        assert_eq!((limits.build, limits.step), (Some(HOUR), Some(HOUR / 2)));
    }
}

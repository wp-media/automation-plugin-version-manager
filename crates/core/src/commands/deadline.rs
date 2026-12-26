//! Time limits of a build: what a request asks for ([`BuildLimits`]) and how
//! work is stopped at its limit ([`within`]).
//!
//! Dropping work is what stops it: that kills the processes it started and
//! removes its temporary workspace. Work already handed to a blocking thread
//! (cache lookups and writes) ends on its own, without touching the output
//! directory.

use std::time::Duration;

use crate::error::{Error, Result};

/// How long a build or warm may take
/// ([`BuildRequest::limits`](crate::BuildRequest::limits),
/// [`WarmRequest::limits`](crate::WarmRequest::limits)). `None` is no limit.
///
/// What runs out of time ends with [`Error::BuildTimedOut`]; a limit of zero
/// is refused with [`Error::Config`] before anything else happens. Limits need
/// a Tokio runtime with time enabled (`enable_all`).
///
/// To cancel a build at any moment, drop its future: it stops the same way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildLimits {
    /// The longest time from the start of the call to the delivery of the
    /// artifacts: opening the cache, resolving, cloning, building, copying.
    ///
    /// Not covered is what follows delivery, so a delivered build is never
    /// reported as timed out: writing it to the cache and closing the cache
    /// (at most 80 s in all). For a warm the cache write is the result, so it
    /// is covered. Work that can't be interrupted (e.g. a builder's own Rust
    /// hook) is stopped only once it returns.
    pub build: Option<Duration>,
    /// The longest time for one step of the build. Only checked to be above
    /// zero so far: no step is stopped by it yet.
    pub step: Option<Duration>,
}

impl BuildLimits {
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
    fn nothing_is_limited_by_default() {
        let limits = BuildLimits::default();
        assert_eq!((limits.build, limits.step), (None, None));
    }
}

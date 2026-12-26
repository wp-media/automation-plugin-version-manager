//! The build limit whose clock can stand still: [`within_unless_paused`] and
//! its [`WaitClock`]. Everything pending is a tokio timer, so tokio's paused
//! clock gives exact times on every system.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Waker};

use tokio::time::sleep;

use super::*;

/// The limit of these tests.
const LIMIT: Duration = secs(480);

/// Longer than any test here takes: work still running then is never stopped.
const NEVER: Duration = secs(480 * 100);

/// `count` seconds.
const fn secs(count: u64) -> Duration {
    Duration::from_secs(count)
}

/// Move tokio's paused clock on by `duration` without a pause, as
/// synchronous work does.
fn work_without_a_pause(duration: Duration) {
    let mut advance = pin!(tokio::time::advance(duration));
    let _ = advance
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));
}

/// Wait `duration` with the clock standing still.
async fn wait(clock: &WaitClock, duration: Duration) {
    let _pause = clock.pause();
    sleep(duration).await;
}

/// Run `work` within [`LIMIT`].
///
/// # Returns
///
/// Whether it was finished in time (else it was stopped with the error of
/// this limit), and how long that took. Fails if neither happened
/// by [`NEVER`].
async fn run(clock: &WaitClock, work: impl Future<Output = ()>) -> (bool, Duration) {
    let start = Instant::now();
    let work = async {
        work.await;
        Ok(())
    };
    let limited = within_unless_paused(Some(LIMIT), clock, work);
    let ended = tokio::time::timeout(NEVER, limited).await;
    let in_time = match ended.expect("work past its limit is stopped") {
        Ok(()) => true,
        Err(Error::BuildTimedOut { limit, step: None }) if limit == LIMIT => false,
        Err(other) => panic!("not the build limit: {other:?}"),
    };
    (in_time, start.elapsed())
}

// ---- the limit --------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn without_a_pause_it_is_the_plain_limit() {
    let clock = WaitClock::default();
    let just_in_time = LIMIT - Duration::from_millis(1);
    let ended = run(&clock, sleep(just_in_time)).await;
    assert_eq!(ended, (true, just_in_time));
    let stopped = run(&clock, sleep(LIMIT * 2)).await;
    assert_eq!(stopped, (false, LIMIT));

    let failing = async { Err::<(), _>(Error::Build("broke".into())) };
    let own = within_unless_paused(Some(LIMIT), &clock, failing).await;
    assert!(matches!(own, Err(Error::Build(_))), "{own:?}");
}

#[tokio::test(start_paused = true)]
async fn time_paused_does_not_count() {
    for (own_work, ended) in [(278, (true, secs(556))), (480, (false, secs(757)))] {
        let clock = WaitClock::default();
        let work = async {
            sleep(secs(1)).await;
            wait(&clock, secs(277)).await;
            sleep(secs(own_work)).await;
        };
        assert_eq!(
            run(&clock, work).await,
            ended,
            "{own_work} s after the wait"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn several_pauses_add_up() {
    let clock = WaitClock::default();
    let work = async {
        for _ in 0..3 {
            sleep(secs(100)).await;
            wait(&clock, secs(1000)).await;
        }
        sleep(LIMIT).await;
    };
    assert_eq!(run(&clock, work).await, (false, LIMIT + secs(3000)));
}

#[tokio::test(start_paused = true)]
async fn a_paused_clock_never_ends_the_work() {
    let clock = WaitClock::default();
    let pause = LIMIT * 10;
    // The pause begins with the limit just used up: a timer looked at now
    // would end the work.
    let work = async {
        sleep(LIMIT - secs(1)).await;
        work_without_a_pause(secs(1));
        wait(&clock, pause).await;
        sleep(LIMIT).await;
    };
    assert_eq!(run(&clock, work).await, (false, LIMIT + pause));

    let ends_paused = async {
        let _pause = clock.pause();
        sleep(pause).await;
    };
    assert_eq!(run(&clock, ends_paused).await, (true, pause));
}

#[tokio::test(start_paused = true)]
async fn a_paused_clock_does_not_keep_waking_the_work() {
    let clock = WaitClock::default();
    let mut polls = 0;
    let mut waiting = pin!(wait(&clock, LIMIT * 10));
    let work = std::future::poll_fn(|context| {
        polls += 1;
        waiting.as_mut().poll(context)
    });
    assert_eq!(run(&clock, work).await, (true, LIMIT * 10));
    // The first poll and the end of the wait.
    assert_eq!(polls, 2);
}

#[tokio::test(start_paused = true)]
async fn work_that_hangs_right_after_a_pause_is_stopped_on_time() {
    // The poll that lets the clock go on is the last one: a pause over
    // several polls, then one that begins and ends within a single poll.
    let clock = WaitClock::default();
    let work = async {
        wait(&clock, secs(1000)).await;
        std::future::pending().await
    };
    assert_eq!(run(&clock, work).await, (false, LIMIT + secs(1000)));

    let clock = WaitClock::default();
    let work = async {
        let pause = clock.pause();
        work_without_a_pause(secs(1000));
        drop(pause);
        std::future::pending().await
    };
    assert_eq!(run(&clock, work).await, (false, LIMIT + secs(1000)));
}

#[tokio::test(start_paused = true)]
async fn a_limit_passed_before_the_pause_ends_the_work_after_it() {
    let clock = WaitClock::default();
    let work = async {
        work_without_a_pause(LIMIT * 2);
        wait(&clock, secs(10)).await;
        std::future::pending().await
    };
    assert_eq!(run(&clock, work).await, (false, LIMIT * 2 + secs(10)));
}

#[tokio::test(start_paused = true)]
async fn finished_work_wins_over_the_limit() {
    // Late without a pause, and after one.
    let clock = WaitClock::default();
    let late = async { work_without_a_pause(LIMIT * 2) };
    assert_eq!(run(&clock, late).await, (true, LIMIT * 2));

    let late = async {
        wait(&clock, secs(10)).await;
        work_without_a_pause(LIMIT * 2);
    };
    assert_eq!(run(&clock, late).await, (true, LIMIT * 2 + secs(10)));

    // Work and limit are due at the same moment.
    let clock = WaitClock::default();
    let together = async {
        wait(&clock, secs(10)).await;
        sleep(LIMIT).await;
    };
    assert_eq!(run(&clock, together).await, (true, LIMIT + secs(10)));
}

#[tokio::test(start_paused = true)]
async fn a_step_limit_goes_on_while_the_build_limit_stands_still() {
    let clock = WaitClock::default();
    let start = Instant::now();
    let work = async {
        let _pause = clock.pause();
        let hangs = std::future::pending::<Result<()>>();
        within(Some(LIMIT * 3), Some("clone"), hangs).await
    };
    let err = within_unless_paused(Some(LIMIT), &clock, work)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::BuildTimedOut { step: Some(step), .. } if step == "clone"),
        "{err:?}"
    );
    assert_eq!(start.elapsed(), LIMIT * 3);
}

#[tokio::test(start_paused = true)]
async fn work_that_never_yields_by_itself_is_stopped_too() {
    // It uses up tokio's budget in every poll, which would hide the timer.
    let clock = WaitClock::default();
    let work = async {
        for _ in 0..1_000_000 {
            work_without_a_pause(Duration::from_millis(10));
            tokio::task::consume_budget().await;
        }
    };
    assert!(!run(&clock, work).await.0, "never stopped");
}

#[tokio::test(start_paused = true)]
async fn stopped_work_is_dropped_before_the_error_is_returned() {
    let (clock, alive) = (WaitClock::default(), Arc::new(()));
    let held = Arc::clone(&alive);
    let work = async move {
        let _held = held;
        std::future::pending::<Result<()>>().await
    };
    let mut limited = pin!(within_unless_paused(Some(LIMIT), &clock, work));
    let ended = tokio::time::timeout(NEVER, limited.as_mut()).await;
    let err = ended.expect("it is stopped").unwrap_err();
    assert!(matches!(err, Error::BuildTimedOut { .. }), "{err:?}");
    assert_eq!(
        Arc::strong_count(&alive),
        1,
        "dropped, its future still here"
    );
}

#[tokio::test(start_paused = true)]
async fn without_a_limit_pauses_change_nothing() {
    let clock = WaitClock::default();
    let work = async {
        wait(&clock, LIMIT * 100).await;
        sleep(LIMIT * 100).await;
        Ok(7)
    };
    assert_eq!(within_unless_paused(None, &clock, work).await.unwrap(), 7);
}

#[test]
fn without_a_limit_no_timer_is_needed() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let clock = WaitClock::default();
    let done = runtime.block_on(within_unless_paused(None, &clock, async { Ok(7) }));
    assert_eq!(done.unwrap(), 7);
}

#[tokio::test(start_paused = true)]
async fn huge_limits_and_pauses_neither_panic_nor_expire() {
    let halfway = Duration::from_secs(u64::MAX / 4);
    for limit in [Duration::MAX, halfway, Duration::from_millis(u64::MAX)] {
        for ended in [Duration::ZERO, Duration::MAX] {
            let clock = WaitClock::default();
            clock.pauses().ended = ended;
            let work = async {
                wait(&clock, LIMIT).await;
                sleep(LIMIT).await;
                Ok(7)
            };
            let done = within_unless_paused(Some(limit), &clock, work).await;
            assert_eq!(done.unwrap(), 7, "{limit:?}, paused {ended:?}");
        }
    }
}

#[tokio::test]
async fn the_limited_future_is_small_and_can_be_spawned() {
    /// Compiles only for what a multi-thread runtime can run.
    fn small_and_send(future: impl Future + Send) -> usize {
        size_of_val(&future)
    }
    let clock = WaitClock::default();
    let big = async {
        let held = [7_u8; 10_000];
        wait(&clock, LIMIT).await;
        Ok(held[0])
    };
    assert!(size_of_val(&big) >= 10_000, "control");
    let size = small_and_send(within_unless_paused(Some(LIMIT), &clock, big));
    assert!(size < 1_000, "{size}");
}

// ---- the clock --------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn overlapping_pauses_count_once_and_end_with_the_last() {
    // Dropped in either order: nested, and overlapping.
    for first_ends_first in [true, false] {
        let clock = WaitClock::default();
        let first = clock.pause();
        sleep(secs(1)).await;
        let second = clock.pause();
        sleep(secs(2)).await;
        let (ends, stays) = if first_ends_first {
            (first, second)
        } else {
            (second, first)
        };
        drop(ends);
        assert!(clock.is_paused(), "one guard is left");
        sleep(secs(4)).await;
        assert_eq!(clock.paused(), secs(7), "the pause under way counts");
        drop(stays);
        assert!(!clock.is_paused());
        sleep(secs(8)).await;
        assert_eq!(clock.paused(), secs(7), "it goes on");

        wait(&clock, secs(16)).await;
        assert_eq!(clock.paused(), secs(23), "a later pause adds to it");
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_wait_lets_the_clock_go_on() {
    let clock = WaitClock::default();
    let work = async {
        let cancelled = tokio::time::timeout(secs(10), wait(&clock, LIMIT * 9)).await;
        assert!(cancelled.is_err(), "control: it was dropped while waiting");
        std::future::pending().await
    };
    assert_eq!(run(&clock, work).await, (false, LIMIT + secs(10)));
}

#[tokio::test(start_paused = true)]
async fn a_dropped_call_ends_its_pause() {
    let clock = WaitClock::default();
    let call = run(&clock, wait(&clock, LIMIT * 9));
    assert!(tokio::time::timeout(secs(10), call).await.is_err());
    assert!(!clock.is_paused());
    assert_eq!(clock.paused(), secs(10));
}

#[tokio::test(start_paused = true)]
async fn a_panic_ends_the_pause() {
    let clock = WaitClock::default();
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let _pause = clock.pause();
        work_without_a_pause(secs(10));
        panic!("on purpose");
    }));
    assert!(panicked.is_err(), "control");
    assert!(!clock.is_paused());
    assert_eq!(clock.paused(), secs(10));
}

#[tokio::test(start_paused = true)]
async fn a_poisoned_clock_still_works() {
    let clock = WaitClock::default();
    let poisoned = catch_unwind(AssertUnwindSafe(|| {
        let _state = clock.pauses();
        panic!("on purpose");
    }));
    assert!(poisoned.is_err() && clock.0.is_poisoned(), "control");
    wait(&clock, secs(10)).await;
    assert_eq!(clock.paused(), secs(10));
}

#[tokio::test(start_paused = true)]
async fn a_pause_begun_in_the_future_has_no_length() {
    let clock = WaitClock::default();
    let pause = clock.pause();
    clock.pauses().since = Some(Instant::now() + LIMIT);
    assert_eq!(clock.paused(), Duration::ZERO);
    drop(pause);
    assert_eq!(clock.paused(), Duration::ZERO);
}

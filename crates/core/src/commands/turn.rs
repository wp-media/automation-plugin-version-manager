//! A build's turn: whether it builds now, or waits for another build that is
//! making the same artifacts and takes them from the cache.
//!
//! Three parts, kept apart: [`Waiting`] decides, without a clock or a cache;
//! [`answer`] puts one question to the cache; [`take_turn`] repeats that with
//! pauses in between. What the build does with its [`Turn`] is up to
//! [`BuildCommand`](super::BuildCommand).
//!
//! Waiting only saves work. So nothing here fails a build: whatever goes
//! wrong means that it builds, without a lock.

use std::sync::Arc;
use std::time::Duration;

use apvm_storage::{BuildClaim, BuildLocks, BusyBuilds};

use crate::build::progress::{BuildEvent, BuildPhase, ProgressReporter};
use crate::commands::deadline::{BuildLimits, PauseGuard, WaitClock, step, within};
use crate::error::limit_text;

/// Pause between two questions of a waiting build.
const POLL: Duration = Duration::from_millis(500);

/// The longest time one question may take: far more than it needs, so only a
/// cache that does not answer (e.g. a dead network mount) uses it up.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// How long [`free`] waits for the locks to be freed.
const FREE_WAIT: Duration = Duration::from_secs(10);

/// After so many builds that ended without a result a build waits no more: the
/// commit most likely cannot be built, and callers must not fail one by one.
const FRUITLESS_BUILDS: u32 = 2;

/// What a build does next.
#[derive(Debug)]
pub(crate) enum Turn {
    /// Take the artifacts from the cache: others made all of them while this
    /// build waited.
    Cached,
    /// Build, holding these locks until the result is in the cache; `None`:
    /// without one, and without waiting again.
    Build(Option<BuildLocks>),
}

/// The decision after one answer.
#[derive(Debug)]
enum Next {
    /// The turn has come.
    Take(Turn),
    /// Ask again after this time.
    Wait(Duration),
    /// Build without a lock, as waiting longer is no use.
    GiveUp(GivenUp),
}

/// Why a build stops waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GivenUp {
    /// It waited for its longest time.
    TooLong,
    /// [`FRUITLESS_BUILDS`] ended.
    NoResult,
}

/// What a build remembers from one answer to the next.
#[derive(Debug)]
struct Waiting {
    /// The longest it waits in all.
    longest: Duration,
    /// The last answer that others are building.
    last: Option<BusyBuilds>,
    /// The builds that ended without a result meanwhile.
    fruitless: u32,
}

impl Waiting {
    /// Nothing asked yet; the wait may take `longest` in all.
    fn new(longest: Duration) -> Self {
        Self {
            longest,
            last: None,
            fruitless: 0,
        }
    }

    /// Decide what follows from `claim`, after having `waited` so long in all.
    fn next(&mut self, claim: BuildClaim, waited: Duration) -> Next {
        let busy = match claim {
            BuildClaim::Cached => return Next::Take(Turn::Cached),
            BuildClaim::Mine(locks) => return Next::Take(Turn::Build(Some(locks))),
            BuildClaim::Busy(busy) => busy,
            // `Unusable`, or an answer a later storage crate adds.
            _ => return Next::Take(Turn::Build(None)),
        };
        // Not `!=`: a variant that was stored, or one that is busy only now,
        // changes the answer too, and neither is a build without a result.
        let earlier = self.last.as_ref();
        if earlier.is_some_and(|earlier| busy.has_new_holder_since(earlier)) {
            self.fruitless += 1;
        }
        self.last = Some(busy);

        if self.fruitless >= FRUITLESS_BUILDS {
            return Next::GiveUp(GivenUp::NoResult);
        }
        match self.longest.saturating_sub(waited) {
            Duration::ZERO => Next::GiveUp(GivenUp::TooLong),
            left => Next::Wait(left.min(POLL)),
        }
    }
}

/// A wait under way: the build clock stands still and the phase is reported.
/// Dropped without [`end`](Self::end) (the build was cancelled), the clock goes
/// on and nothing more is reported, as in every other phase.
struct Wait<'a> {
    /// Never read: held for its drop.
    _pause: PauseGuard<'a>,
    reporter: &'a dyn ProgressReporter,
}

impl<'a> Wait<'a> {
    /// Stop `clock` and report that `build` is being waited for.
    fn begin(clock: &'a WaitClock, reporter: &'a dyn ProgressReporter, build: &str) -> Self {
        let pause = clock.pause();
        reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::WaitForBuild,
            message: format!("Waiting for another build of {build}"),
        });
        Self {
            _pause: pause,
            reporter,
        }
    }

    /// Report the end of the wait and let the clock go on.
    fn end(self) {
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::WaitForBuild,
        });
    }
}

/// Find out, after a miss in the cache, whether to build now, waiting as long
/// as others make all that is missing. Never fails, and between two questions
/// holds neither a lock nor a thread; the cache stays open, though (`ask` has
/// it), as during any build. Dropping it ends the wait at once; a question
/// under way ends on its own and frees what it locked.
///
/// The first time others are busy, [`BuildPhase::WaitForBuild`] is reported
/// (and its end) and `clock` stands still until this returns. A build that
/// need not wait reports nothing and is told to build. A wait that took
/// [`BuildLimits::longest_wait`] ends with one warning. Only a cache that does
/// not answer can prolong it, by one question ([`ANSWER_WAIT`] at most).
///
/// # Arguments
///
/// * `ask` - One question to the cache: it claims the build, blocking briefly
/// * `build` - What is built, for the user: `<project> v<version> @ <commit>`
/// * `limits` - The limits of this build
/// * `clock` - The clock of its build limit; how long it stood still is how
///   long this build has waited
/// * `reporter` - Told of the wait
pub(crate) async fn take_turn(
    ask: impl Fn() -> apvm_storage::Result<BuildClaim> + Send + Sync + 'static,
    build: &str,
    limits: BuildLimits,
    clock: &WaitClock,
    reporter: &dyn ProgressReporter,
) -> Turn {
    let ask = Arc::new(ask);
    let longest = limits.longest_wait();
    let mut waiting = Waiting::new(longest);
    let mut wait = None;
    let (turn, given_up) = loop {
        let claim = answer(&ask, limits.step).await;
        match waiting.next(claim, clock.paused()) {
            Next::Take(turn) => break (turn, None),
            Next::GiveUp(reason) => break (Turn::Build(None), Some(reason)),
            Next::Wait(pause) => {
                wait.get_or_insert_with(|| Wait::begin(clock, reporter, build));
                tokio::time::sleep(pause).await;
            }
        }
    };
    let Some(wait) = wait else {
        // Cached already: the caller, who has just looked, could not use it
        // (it cannot be copied), or it was stored since. Not worth a second
        // look, which would be reported: the build reuses what is there.
        return match turn {
            Turn::Cached => Turn::Build(None),
            build => build,
        };
    };
    wait.end();
    if let Some(reason) = given_up {
        report_given_up(reason, build, longest, reporter);
    }
    turn
}

/// Say why the wait for `build` ended without a result: a warning after the
/// `longest` time; else only a log line, as each failed build told its caller.
fn report_given_up(
    reason: GivenUp,
    build: &str,
    longest: Duration,
    reporter: &dyn ProgressReporter,
) {
    match reason {
        GivenUp::TooLong => reporter.report(&BuildEvent::Warning(format!(
            "another build of {build} is still running after {}; building it here too",
            limit_text(longest)
        ))),
        GivenUp::NoResult => {
            tracing::info!("{FRUITLESS_BUILDS} builds of {build} ended without a result");
        }
    }
}

/// Ask once, on a blocking thread, for at most [`ANSWER_WAIT`] or the `step`
/// limit if that is shorter. Any failure is logged and counts as
/// [`BuildClaim::Unusable`]: build without a lock.
///
/// An answer that comes too late, or once the caller was dropped, is dropped
/// by the runtime, which frees its locks.
async fn answer<A>(ask: &Arc<A>, step: Option<Duration>) -> BuildClaim
where
    A: Fn() -> apvm_storage::Result<BuildClaim> + Send + Sync + 'static,
{
    let ask = Arc::clone(ask);
    let question = tokio::task::spawn_blocking(move || ask());
    let limit = step.map_or(ANSWER_WAIT, |step| step.min(ANSWER_WAIT));
    let answered = within(Some(limit), Some(step::CLAIM), async { Ok(question.await) });
    let reason = match answered.await {
        Ok(Ok(Ok(BuildClaim::Unusable))) => "the cached build is damaged".to_string(),
        Ok(Ok(Ok(claim))) => return claim,
        Ok(Ok(Err(error))) => error.detail(),
        Ok(Err(panicked)) => panicked.to_string(),
        Err(too_late) => too_late.to_string(),
    };
    tracing::debug!(reason, "building without a build lock");
    BuildClaim::Unusable
}

/// Free `locks`, on a blocking thread and waiting at most [`FREE_WAIT`]: on a
/// dead network mount even that can hang, and must not hold up a delivered
/// build. Others see them free once this returns, unless that time ran out.
///
/// # Panics
///
/// With locks, outside a Tokio runtime with time enabled.
pub(crate) async fn free(locks: Option<BuildLocks>) {
    free_within(locks, FREE_WAIT).await;
}

/// [`free`], waiting at most `wait`; the locks are freed even if that ends
/// first.
async fn free_within(locks: Option<BuildLocks>, wait: Duration) {
    let Some(locks) = locks else {
        return;
    };
    let freeing = tokio::task::spawn_blocking(move || drop(locks));
    if tokio::time::timeout(wait, freeing).await.is_err() {
        tracing::debug!("the build locks are still held after {wait:?}; not waiting");
    }
}

#[cfg(test)]
mod tests;

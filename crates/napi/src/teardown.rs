//! Cancelling a JS environment's in-flight calls: all of them when it is
//! torn down, one when its caller aborts it.
//!
//! A Node.js worker thread runs its own environment (env). When the worker
//! exits, the promises of its pending calls can never settle — yet their
//! futures would keep running on the shared Tokio runtime whenever the addon
//! stays loaded elsewhere (e.g. the main thread): a whole build, with its
//! git and tool processes, for nobody.
//!
//! Each env gets one [`EnvCalls`]. Every call registers with it
//! ([`begin_call`]) and runs under the returned [`CallGuard`], inside the
//! env's [`ProcessScope`], which records every process tree the call starts
//! (git, `gh`, build steps). When the env goes away:
//!
//! - its cleanup hook (worker exit, `worker.terminate()`) kills those trees
//!   at once, then cancels the calls and waits, at most [`TEARDOWN_WAIT`],
//!   until they have stopped (dropping their work and temp files);
//! - its `process` `exit` event kills those trees too (best-effort, and
//!   only on a real exit): the main thread's `process.exit()`, uncaught
//!   exceptions and unhandled rejections run no cleanup hooks and drop no
//!   futures, but do emit `exit`.
//!
//! Only this env's processes are touched: a worker exiting never stops the
//! main thread's builds.
//!
//! An abort ([`CallGuard::run_until`]) stops one call only: dropping its work
//! kills the processes it started, and the env's scope stays open for its
//! other calls. Until they are killed they stay recorded in the scope, so a
//! `process.exit()` meanwhile kills them too.
//!
//! An env lives on exactly one JS thread (the main thread or one worker),
//! and calls into the addon for it always arrive on that thread, so the
//! registry is a thread-local — keyed by env, as a thread may host more than
//! one (an embedder's choice).

use std::cell::RefCell;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use apvm_core::ProcessScope;
use napi::Env;
use napi::bindgen_prelude::{Function, Unknown};
use tokio::sync::watch;

use crate::error::{clear_pending_exception, exception_pending};

/// Longest an env teardown waits for its cancelled calls to stop. Stopping
/// is quick (kill the child processes, drop the work), but dropping a build
/// may remove a large temp workspace; past this the teardown proceeds.
pub(crate) const TEARDOWN_WAIT: Duration = Duration::from_secs(2);

thread_local! {
    /// The calls registry of each env on this JS thread, by env address:
    /// added on the env's first call, removed by that env's cleanup hook.
    static ENV_CALLS: RefCell<Vec<(usize, Arc<EnvCalls>)>> = const { RefCell::new(Vec::new()) };
}

/// The in-flight calls of one env, and the switch that cancels them.
pub(crate) struct EnvCalls {
    /// Flipped to `true` once, at env teardown.
    cancelled: watch::Sender<bool>,
    /// Number of calls begun and not yet finished.
    active: Mutex<usize>,
    /// Signalled whenever `active` drops to zero.
    idle: Condvar,
    /// Every process tree the env's calls started and that still runs.
    processes: ProcessScope,
    /// Whether the env's `process` `exit` hook is in place.
    exit_hooked: AtomicBool,
}

impl EnvCalls {
    /// An empty registry, not cancelled.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: watch::Sender::new(false),
            active: Mutex::new(0),
            idle: Condvar::new(),
            processes: ProcessScope::new(),
            exit_hooked: AtomicBool::new(false),
        })
    }

    /// The env is going away: kill every process tree its calls started,
    /// then cancel the calls and wait (at most `timeout`) until they stopped.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Longest time to wait for the calls
    ///
    /// # Returns
    ///
    /// Whether every call had stopped in time.
    pub(crate) fn tear_down(&self, timeout: Duration) -> bool {
        self.processes.kill_all();
        self.cancel_and_wait(timeout)
    }

    /// Register a call; it counts as active until its guard is dropped.
    ///
    /// # Returns
    ///
    /// The guard to run the call's work under ([`CallGuard::run_until`]).
    pub(crate) fn begin(self: &Arc<Self>) -> CallGuard {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        CallGuard {
            calls: Arc::clone(self),
            cancelled: self.cancelled.subscribe(),
        }
    }

    /// Cancel every call (including any begun later) and wait until none is
    /// active, or until `timeout` passes.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Longest time to wait
    ///
    /// # Returns
    ///
    /// Whether every call had stopped in time.
    pub(crate) fn cancel_and_wait(&self, timeout: Duration) -> bool {
        self.cancelled.send_replace(true);
        let deadline = Instant::now() + timeout;
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        while *active > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            active = self
                .idle
                .wait_timeout(active, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// Mark one call finished, waking a waiting teardown when it was the
    /// last.
    fn end(&self) {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        *active = active.saturating_sub(1);
        if *active == 0 {
            self.idle.notify_all();
        }
    }
}

/// Why a call was stopped before its work finished.
///
/// Kept separate from `napi::Error` so the cancellation logic is testable
/// outside Node.js; converted at the napi boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cancelled {
    /// The env that made the call was torn down.
    TornDown,
    /// The caller aborted the call.
    Aborted,
}

impl Cancelled {
    /// The error message.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::TornDown => "the JavaScript environment that made this call was torn down",
            Self::Aborted => "The build was cancelled",
        }
    }
}

impl From<Cancelled> for napi::Error {
    /// A napi error with status `Cancelled`. After a teardown no JavaScript
    /// ever sees it: the promise can no longer settle.
    fn from(cancelled: Cancelled) -> Self {
        napi::Error::new(napi::Status::Cancelled, cancelled.message())
    }
}

/// One registered call. Dropping it marks the call finished.
pub(crate) struct CallGuard {
    /// The registry this call counts in.
    calls: Arc<EnvCalls>,
    /// Becomes `true` when the env is torn down.
    cancelled: watch::Receiver<bool>,
}

impl CallGuard {
    /// [`Self::run_until`] for a call its caller cannot abort.
    ///
    /// # Arguments
    ///
    /// * `work` - The call's future
    ///
    /// # Returns
    ///
    /// `work`'s result.
    ///
    /// # Errors
    ///
    /// `work`'s error, or [`Cancelled::TornDown`] (converted into `E`).
    pub(crate) async fn run<T, E: From<Cancelled>>(
        self,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        self.run_until(None, work).await
    }

    /// Run `work` until it finishes, the env is torn down or the caller
    /// aborts, whichever comes first. When stopped, `work` is dropped, which
    /// kills the processes it started, before this returns.
    ///
    /// An abort made while `work` was finishing still counts. One made after
    /// this returned does not: until the promise settles on the JS thread,
    /// that is for the settling code to check.
    ///
    /// # Arguments
    ///
    /// * `abort` - Becomes `true` when the caller aborts, for good; `None`, or
    ///   a sender dropped at `false`: never
    /// * `work` - The call's future
    ///
    /// # Returns
    ///
    /// `work`'s result.
    ///
    /// # Errors
    ///
    /// `work`'s error, or the [`Cancelled`] reason (converted into `E`); a
    /// teardown wins over an abort.
    pub(crate) async fn run_until<T, E: From<Cancelled>>(
        mut self,
        mut abort: Option<watch::Receiver<bool>>,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let processes = self.calls.processes.clone();
        tokio::select! {
            // In this order, so a call already torn down or aborted never
            // starts.
            biased;
            _ = self.cancelled.wait_for(|cancelled| *cancelled) => Err(Cancelled::TornDown.into()),
            () = aborted(abort.as_mut()) => Err(Cancelled::Aborted.into()),
            result = processes.run(work) => {
                if abort.is_some_and(|abort| *abort.borrow()) {
                    return Err(Cancelled::Aborted.into());
                }
                result
            }
        }
    }
}

/// Wait until the caller aborts: for ever without an `abort`, or once its
/// sender is gone without having aborted.
///
/// # Arguments
///
/// * `abort` - Becomes `true` when the caller aborts
async fn aborted(abort: Option<&mut watch::Receiver<bool>>) {
    if let Some(abort) = abort
        && abort.wait_for(|aborted| *aborted).await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

impl Drop for CallGuard {
    /// The call finished, or its future was dropped (even unpolled): it no
    /// longer counts as active.
    fn drop(&mut self) {
        self.calls.end();
    }
}

/// Register a call on the env of the current JS thread: on the env's first
/// call, set up its teardown (cleanup hook); until it is in place, its
/// `process` `exit` hook too.
///
/// # Arguments
///
/// * `env` - The calling env (the current JS thread's)
///
/// # Returns
///
/// The guard to run the call's work under.
///
/// # Errors
///
/// When the env cleanup hook cannot be registered.
pub(crate) fn begin_call(env: &Env) -> napi::Result<CallGuard> {
    let calls = match registered(env.raw().addr()) {
        Some(calls) => calls,
        None => register_env(env)?,
    };
    hook_process_exit(env, &calls);
    Ok(calls.begin())
}

/// Create the registry of the current env, torn down by its cleanup hook.
///
/// # Arguments
///
/// * `env` - The calling env (the current JS thread's)
///
/// # Returns
///
/// The env's new registry.
///
/// # Errors
///
/// When the env cleanup hook cannot be registered.
fn register_env(env: &Env) -> napi::Result<Arc<EnvCalls>> {
    let key = env.raw().addr();
    let calls = EnvCalls::new();
    env.add_env_cleanup_hook((key, Arc::clone(&calls)), |(key, calls)| {
        calls.tear_down(TEARDOWN_WAIT);
        forget(key);
    })?;
    ENV_CALLS.with(|registry| registry.borrow_mut().push((key, Arc::clone(&calls))));
    Ok(calls)
}

/// Make the env kill its calls' processes when its `process` really exits
/// ([`EXIT_HOOK_INSTALLER`]) — best-effort: without it only a main-thread
/// exit (`process.exit()`, a crash) escapes cleanup, the cleanup hook
/// covering every other. A failed attempt is retried on the next call.
///
/// # Arguments
///
/// * `env` - The calling env (the current JS thread's)
/// * `calls` - The env's registry
fn hook_process_exit(env: &Env, calls: &EnvCalls) {
    // Only this JS thread reads or writes the flag.
    if calls.exit_hooked.load(Ordering::Relaxed) {
        return;
    }
    // An exception already pending is not ours to clear: leave the hook for
    // a later call.
    if exception_pending(env) {
        return;
    }
    // Set first, so a call made back into the addon from the JavaScript
    // below does not hook a second time.
    calls.exit_hooked.store(true, Ordering::Relaxed);
    if install_exit_hook(env, calls.processes.clone()).is_err() {
        calls.exit_hooked.store(false, Ordering::Relaxed);
        // Ours (e.g. from a patched `process`): never surface it from a call
        // that itself goes on.
        clear_pending_exception(env);
    }
}

/// JavaScript that hooks `exit` with `kill`, given as its argument.
///
/// - A stray `process.emit('exit')` is ignored: `process._exiting` is
///   `false` then, and `true` on any real exit (Node.js 18 to 26); without
///   the property, every `exit` counts as real.
/// - A host already at its listener limit gets no `MaxListenersExceededWarning`
///   for it: Node.js's documented bump-and-restore of `setMaxListeners`.
/// - It throws only when no listener was added, so failing means retrying.
const EXIT_HOOK_INSTALLER: &str = r#"(function installApvmExitHook(kill) {
  'use strict';
  const listener = function apvmKillChildProcesses() {
    if (process._exiting !== false) kill();
  };
  const max = process.getMaxListeners();
  const full = max > 0 && process.listenerCount('exit') >= max;
  if (full) process.setMaxListeners(max + 1);
  try {
    process.on('exit', listener);
  } finally {
    if (full) {
      try { process.setMaxListeners(max); } catch {}
    }
  }
})"#;

/// Run [`EXIT_HOOK_INSTALLER`] in `env` with a function that kills
/// `processes` — `exit` listeners run synchronously on this thread, the one
/// moment the main thread's `process.exit()` offers: it skips env cleanup
/// hooks and drops no futures.
///
/// # Arguments
///
/// * `env` - The env whose `process` to hook
/// * `processes` - The env's process scope
///
/// # Errors
///
/// When the script cannot run or throws; a JS exception may then be left
/// pending in `env`.
fn install_exit_hook(env: &Env, processes: ProcessScope) -> napi::Result<()> {
    let install: Function<'_, Function<'_, (), ()>, Unknown<'_>> =
        env.run_script(EXIT_HOOK_INSTALLER)?;
    let kill = env.create_function_from_closure("apvmKill", move |_| {
        processes.kill_all();
        Ok(())
    })?;
    install.call(kill)?;
    Ok(())
}

/// The registry of the env at `key` on this thread, if it made a call yet.
///
/// # Arguments
///
/// * `key` - The env's address
///
/// # Returns
///
/// The env's registry, or `None` before its first call.
fn registered(key: usize) -> Option<Arc<EnvCalls>> {
    ENV_CALLS.with(|registry| {
        registry
            .borrow()
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, calls)| Arc::clone(calls))
    })
}

/// Drop the registry of the torn-down env at `key` (whose address a later
/// env may reuse). Never panics: it runs in a cleanup hook, possibly late in
/// the thread's exit.
///
/// # Arguments
///
/// * `key` - The env's address
fn forget(key: usize) {
    let _ = ENV_CALLS.try_with(|registry| {
        if let Ok(mut registry) = registry.try_borrow_mut() {
            registry.retain(|(k, _)| *k != key);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Waker};

    use super::*;

    /// Sets its flag when dropped — proves cancelled work was dropped.
    struct SetOnDrop(Arc<AtomicBool>);

    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn a_call_that_finishes_returns_its_result_and_ends() {
        let calls = EnvCalls::new();
        let result = calls.begin().run(async { Ok::<_, Cancelled>(42) }).await;
        assert_eq!(result, Ok(42));
        assert!(calls.cancel_and_wait(Duration::ZERO), "nothing is active");
    }

    #[tokio::test]
    async fn teardown_cancels_pending_calls_and_drops_their_work() {
        let calls = EnvCalls::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = SetOnDrop(Arc::clone(&dropped));
        let guard = calls.begin();
        let pending = tokio::spawn(guard.run(async move {
            let _flag = flag;
            std::future::pending::<Result<(), Cancelled>>().await
        }));

        // The hook runs on the JS thread while the runtime keeps working.
        let stopped = {
            let calls = Arc::clone(&calls);
            tokio::task::spawn_blocking(move || calls.cancel_and_wait(Duration::from_secs(5)))
                .await
                .unwrap()
        };

        assert!(stopped, "the cancelled call ended in time");
        assert!(dropped.load(Ordering::SeqCst), "its work was dropped");
        assert_eq!(pending.await.unwrap(), Err(Cancelled::TornDown));
    }

    #[tokio::test]
    async fn a_call_begun_after_teardown_never_runs_its_work() {
        let calls = EnvCalls::new();
        assert!(calls.cancel_and_wait(Duration::ZERO));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let result = calls
            .begin()
            .run(async move {
                flag.store(true, Ordering::SeqCst);
                Ok::<_, Cancelled>(())
            })
            .await;
        assert_eq!(result, Err(Cancelled::TornDown));
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[test]
    fn teardown_gives_up_after_the_timeout() {
        // A call that never ends (its guard is never dropped) must not block
        // the env teardown forever.
        let calls = EnvCalls::new();
        let _stuck = calls.begin();
        let started = Instant::now();
        assert!(!calls.cancel_and_wait(Duration::from_millis(100)));
        assert!(started.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn tear_down_closes_the_process_scope_before_waiting() {
        // Killing comes first: a call that does not stop in time must not
        // delay the kill of its processes by the whole wait.
        let calls = EnvCalls::new();
        let stuck = calls.begin();
        let tearing = {
            let calls = Arc::clone(&calls);
            std::thread::spawn(move || calls.tear_down(Duration::from_secs(10)))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !calls.processes.is_closed() {
            assert!(
                Instant::now() < deadline,
                "the scope was not closed in time"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let still_waiting = !tearing.is_finished();
        drop(stuck);
        assert!(still_waiting, "the scope closed only after the wait");
        assert!(tearing.join().unwrap(), "the teardown ended with the call");
        assert!(*calls.cancelled.borrow(), "later calls are refused");
    }

    /// A call's own error, or its cancellation.
    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Failed,
        Cancelled(Cancelled),
    }

    impl From<Cancelled> for Outcome {
        fn from(cancelled: Cancelled) -> Self {
            Outcome::Cancelled(cancelled)
        }
    }

    #[tokio::test]
    async fn a_failing_call_returns_its_own_error_and_ends() {
        let calls = EnvCalls::new();
        let result = calls
            .begin()
            .run(async { Err::<(), _>(Outcome::Failed) })
            .await;
        assert_eq!(result, Err(Outcome::Failed));
        assert!(calls.cancel_and_wait(Duration::ZERO), "nothing is active");
    }

    #[tokio::test]
    async fn teardown_waits_for_every_concurrent_call() {
        let calls = EnvCalls::new();
        let pending: Vec<_> = (0..3)
            .map(|_| {
                let guard = calls.begin();
                tokio::spawn(guard.run(std::future::pending::<Result<(), Outcome>>()))
            })
            .collect();
        let stopped = {
            let calls = Arc::clone(&calls);
            tokio::task::spawn_blocking(move || calls.tear_down(Duration::from_secs(5)))
                .await
                .unwrap()
        };
        assert!(stopped, "every call ended in time");
        for call in pending {
            assert_eq!(
                call.await.unwrap(),
                Err(Outcome::Cancelled(Cancelled::TornDown))
            );
        }
    }

    #[test]
    fn a_call_dropped_before_it_ever_ran_still_ends() {
        // E.g. `spawn_future` failing: the future is dropped unpolled.
        let calls = EnvCalls::new();
        let call = calls.begin().run(async { Ok::<_, Cancelled>(()) });
        drop(call);
        assert!(calls.cancel_and_wait(Duration::ZERO));
    }

    #[test]
    fn each_env_on_a_thread_has_its_own_registry() {
        let (first, second) = (EnvCalls::new(), EnvCalls::new());
        ENV_CALLS.with(|registry| {
            registry
                .borrow_mut()
                .extend([(1, Arc::clone(&first)), (2, Arc::clone(&second))]);
        });
        assert!(registered(1).is_some_and(|calls| Arc::ptr_eq(&calls, &first)));
        assert!(registered(2).is_some_and(|calls| Arc::ptr_eq(&calls, &second)));
        assert!(registered(3).is_none());

        forget(1);
        assert!(registered(1).is_none(), "the torn-down env is forgotten");
        assert!(registered(2).is_some(), "the other env is kept");
        forget(2);
        forget(2); // idempotent
        assert!(registered(2).is_none());
    }

    #[test]
    fn calls_are_counted_until_their_guards_drop() {
        let calls = EnvCalls::new();
        let first = calls.begin();
        let second = calls.begin();
        drop(first);
        assert!(!calls.cancel_and_wait(Duration::from_millis(10)));
        drop(second);
        assert!(calls.cancel_and_wait(Duration::ZERO));
    }

    /// Poll `call` once, without waiting for it.
    fn poll_once<F: Future + Unpin>(call: &mut F) -> Poll<F::Output> {
        Pin::new(call).poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Wait for `work`, but fail the test instead of hanging when what should
    /// stop it does not: well under the 60 s a test's processes live.
    async fn soon<F: Future>(work: F) -> F::Output {
        tokio::time::timeout(Duration::from_secs(20), work)
            .await
            .expect("not stopped within 20 s")
    }

    /// Work that never finishes and sets `dropped` when it is dropped.
    async fn endless(dropped: Arc<AtomicBool>) -> Result<(), Cancelled> {
        let _flag = SetOnDrop(dropped);
        std::future::pending().await
    }

    /// Work that sets `ran` once it starts, and finishes at once.
    async fn immediate(ran: Arc<AtomicBool>) -> Result<(), Cancelled> {
        ran.store(true, Ordering::SeqCst);
        Ok(())
    }

    #[tokio::test]
    async fn an_abort_drops_the_work_of_its_call_only() {
        let calls = EnvCalls::new();
        let abort = watch::Sender::new(false);
        let (dropped, other_dropped) = <(Arc<AtomicBool>, Arc<AtomicBool>)>::default();
        let mut call = Box::pin(
            calls
                .begin()
                .run_until(Some(abort.subscribe()), endless(Arc::clone(&dropped))),
        );
        let mut other = Box::pin(calls.begin().run(endless(Arc::clone(&other_dropped))));
        assert!(poll_once(&mut call).is_pending());
        assert!(poll_once(&mut other).is_pending());

        abort.send_replace(true);
        // The very poll that reports the abort has dropped the work.
        assert_eq!(poll_once(&mut call), Poll::Ready(Err(Cancelled::Aborted)));
        assert!(dropped.load(Ordering::SeqCst), "its work was dropped");

        assert!(poll_once(&mut other).is_pending(), "the other call goes on");
        assert!(!other_dropped.load(Ordering::SeqCst));
        assert!(!calls.processes.is_closed(), "the env can start processes");
        assert_eq!(*calls.active.lock().unwrap(), 1, "the aborted call ended");
    }

    #[tokio::test]
    async fn a_call_aborted_before_it_starts_never_runs_its_work() {
        let calls = EnvCalls::new();
        let abort = watch::Sender::new(true);
        let receiver = abort.subscribe();
        // The abort counts even when its sender is gone since.
        drop(abort);
        let ran = Arc::new(AtomicBool::new(false));
        let result = calls
            .begin()
            .run_until(Some(receiver), immediate(Arc::clone(&ran)))
            .await;
        assert_eq!(result, Err(Cancelled::Aborted));
        assert!(!ran.load(Ordering::SeqCst));
        assert!(calls.cancel_and_wait(Duration::ZERO), "nothing is active");
    }

    #[tokio::test]
    async fn one_abort_stops_every_call_that_shares_it() {
        let calls = EnvCalls::new();
        let abort = watch::Sender::new(false);
        let pending: Vec<_> = (0..3)
            .map(|_| {
                let work = endless(Arc::default());
                tokio::spawn(calls.begin().run_until(Some(abort.subscribe()), work))
            })
            .collect();
        tokio::task::yield_now().await; // each one starts
        abort.send_replace(true);
        abort.send_replace(true); // twice: no difference
        for call in pending {
            assert_eq!(soon(call).await.unwrap(), Err(Cancelled::Aborted));
        }
        assert!(calls.cancel_and_wait(Duration::ZERO), "nothing is active");
    }

    #[tokio::test]
    async fn an_abort_while_the_work_finishes_wins_over_its_result() {
        let calls = EnvCalls::new();
        for result in [Ok(()), Err(Outcome::Failed)] {
            let abort = watch::Sender::new(false);
            let receiver = abort.subscribe();
            // Aborts within the poll that finishes the work.
            let work = async move {
                abort.send_replace(true);
                result
            };
            assert_eq!(
                calls.begin().run_until(Some(receiver), work).await,
                Err(Outcome::Cancelled(Cancelled::Aborted))
            );
        }
    }

    #[tokio::test]
    async fn an_abort_after_the_call_ended_changes_nothing() {
        let calls = EnvCalls::new();
        let abort = watch::Sender::new(false);
        let ran = Arc::new(AtomicBool::new(false));
        let result = calls
            .begin()
            .run_until(Some(abort.subscribe()), immediate(Arc::clone(&ran)))
            .await;
        abort.send_replace(true);
        assert_eq!(result, Ok(()));
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(calls.begin().run(immediate(ran)).await, Ok(()));
    }

    #[tokio::test]
    async fn a_dropped_abort_sender_is_not_an_abort() {
        let calls = EnvCalls::new();
        let abort = watch::Sender::new(false);
        let (finish, finished) = tokio::sync::oneshot::channel();
        let work = async move { Ok::<u8, Cancelled>(finished.await.unwrap()) };
        let mut call = Box::pin(calls.begin().run_until(Some(abort.subscribe()), work));
        assert!(poll_once(&mut call).is_pending());
        drop(abort);
        assert!(poll_once(&mut call).is_pending(), "the work goes on");
        finish.send(42).unwrap();
        assert_eq!(soon(call).await, Ok(42));
    }

    #[tokio::test]
    async fn teardown_wins_over_an_abort() {
        let calls = EnvCalls::new();
        let abort = watch::Sender::new(false);
        let work = endless(Arc::default());
        let mut call = Box::pin(calls.begin().run_until(Some(abort.subscribe()), work));
        assert!(poll_once(&mut call).is_pending());
        abort.send_replace(true);
        calls.cancelled.send_replace(true);
        assert_eq!(soon(call).await, Err(Cancelled::TornDown));
    }

    /// An abort against real processes (Unix).
    #[cfg(unix)]
    mod processes {
        use std::path::{Path, PathBuf};

        use apvm_process::test_support;

        use super::*;

        /// Work that runs a shell and its child until they are killed.
        ///
        /// # Arguments
        ///
        /// * `dir` - Where they write: `beats` as long as they run, `pids`
        async fn beating(dir: PathBuf) -> Result<(), Cancelled> {
            let code = test_support::heartbeat(&dir.join("beats"), &dir.join("pids"));
            let mut shell = apvm_process::command("sh");
            shell.args(["-c", &code]);
            apvm_process::output(&mut shell).await.unwrap();
            Ok(())
        }

        /// Wait, off the async threads, until the processes in `dir` run.
        async fn running(dir: &Path) {
            let dir = dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                test_support::wait_for_lines(&dir.join("pids"), 2);
                test_support::wait_for_lines(&dir.join("beats"), 1);
            })
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn an_abort_kills_the_processes_of_its_call_only() {
            if !test_support::tree_visible() {
                return;
            }
            let calls = EnvCalls::new();
            let abort = watch::Sender::new(false);
            let (dir, other_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let call = tokio::spawn(
                calls
                    .begin()
                    .run_until(Some(abort.subscribe()), beating(dir.path().into())),
            );
            let other = tokio::spawn(calls.begin().run(beating(other_dir.path().into())));
            running(dir.path()).await;
            running(other_dir.path()).await;

            abort.send_replace(true);
            assert_eq!(soon(call).await.unwrap(), Err(Cancelled::Aborted));
            let pids = test_support::recorded_pids(&dir.path().join("pids"));
            let others = test_support::recorded_pids(&other_dir.path().join("pids"));
            let gone = tokio::task::spawn_blocking(move || {
                test_support::assert_all_gone(&pids, "a process of the aborted call");
            });
            gone.await.unwrap();
            let still_running = others.iter().all(|&pid| test_support::exists(pid));

            // What `process.exit()` does still reaches the other call.
            calls.processes.kill_all();
            soon(other).await.unwrap().unwrap();
            assert!(still_running, "the other call's processes were killed");
        }
    }
}

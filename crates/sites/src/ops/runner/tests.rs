//! Tests of the fan-out runner: limits, ordering, cancellation, retries,
//! events and the caller's process scope. Ordering is driven by yields and
//! tokio's paused clock, never by real waits.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::sync::Mutex;
use std::task::{Context, Waker};
use std::time::Duration;

use apvm_process::ProcessScope;

use super::*;
use crate::progress::ClosureReporter;
use crate::remote::{Captured, Execution, Exit, Nonce, classify};
use crate::{Inventory, Server, Site, Targets};

/// `count` sites `s0`, `s1`, … on one server, resolved in inventory order.
fn sites(count: usize) -> Vec<ResolvedSite> {
    let mut inventory = Inventory::new();
    inventory
        .add_server(Server::new("eu-1", "203.0.113.10"))
        .expect("server");
    for index in 0..count {
        let id = format!("s{index}");
        inventory
            .add_site(Site::new(&id, "eu-1", format!("/var/www/{id}")))
            .expect("site");
    }
    if count == 0 {
        return Vec::new();
    }
    inventory
        .resolve_targets(&Targets::all())
        .expect("resolved")
        .sites
}

/// An ssh failure classified from `stderr`.
fn ssh_error(stderr: &str) -> Error {
    let execution = Execution::new(
        Nonce::random(),
        Exit::TransportFailed,
        Captured::whole(Vec::new()),
        Captured::whole(stderr.as_bytes().to_vec()),
        true,
        Duration::ZERO,
    );
    Error::Ssh(classify(&execution).expect("exit 255 is classified"))
}

/// A refused connection (`ssh_unreachable`, retryable).
fn unreachable() -> Error {
    ssh_error("ssh: connect to host 203.0.113.10 port 22: Connection refused\r\n")
}

/// A refused login (`ssh_auth_failed`, never retried).
fn auth_failed() -> Error {
    ssh_error("deploy@203.0.113.10: Permission denied (publickey).\r\n")
}

/// Yield to the scheduler `times` times.
async fn yields(times: usize) {
    for _ in 0..times {
        tokio::task::yield_now().await;
    }
}

/// Records events (as short strings) in order.
#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl Recorder {
    /// The events so far.
    fn events(&self) -> Vec<String> {
        self.0.lock().expect("recorder").clone()
    }
}

impl SiteReporter for Recorder {
    fn report(&self, event: &SiteEvent) {
        let line = match event {
            SiteEvent::RunStarted { sites } => format!("run {}", sites.join(",")),
            SiteEvent::SiteStarted { site } => format!("start {site}"),
            SiteEvent::SiteRetrying {
                site,
                code,
                attempt,
                attempts,
                delay,
            } => format!("retry {site} {code} {attempt}/{attempts} {delay:?}"),
            SiteEvent::SiteFinished { site, outcome } => match outcome {
                SiteOutcome::Done => format!("done {site}"),
                SiteOutcome::Failed { code, .. } => format!("failed {site} {code}"),
            },
            SiteEvent::RunFinished { done, failed } => format!("end {done}/{failed}"),
            other => format!("{other:?}"),
        };
        self.0.lock().expect("recorder").push(line);
    }
}

/// `n` jobs.
fn n(jobs: usize) -> NonZeroUsize {
    NonZeroUsize::new(jobs).expect("non-zero")
}

// ── jobs and retries ─────────────────────────────────────────────────────

#[test]
fn jobs_accepts_one_to_the_maximum_only() {
    assert_eq!(jobs(1).expect("1").get(), 1);
    assert_eq!(jobs(MAX_JOBS).expect("max").get(), MAX_JOBS);
    for refused in [0, MAX_JOBS + 1, usize::MAX] {
        let error = jobs(refused).expect_err("refused");
        assert_eq!(error.code(), Code::InvalidInput);
        assert_eq!(error.problems()[0].location, "jobs");
        assert!(
            error.problems()[0]
                .message
                .contains(&format!("from 1 to {MAX_JOBS}, not {refused}")),
            "{error}"
        );
    }
    assert_eq!(DEFAULT_JOBS, 4);
    assert!(jobs(DEFAULT_JOBS).is_ok());
}

#[test]
fn only_connection_failures_are_retryable() {
    for code in [
        Code::SshUnreachable,
        Code::SshTimeout,
        Code::SshConnectionLost,
    ] {
        assert!(is_retryable(code), "{code}");
    }
    for code in [
        Code::SshAuthFailed,
        Code::SshHostKeyUnknown,
        Code::SshHostKeyChanged,
        Code::SshFailed,
        Code::SshMissing,
        Code::Timeout,
        Code::SudoNotAllowed,
        Code::WpCommandFailed,
        Code::ProcessFailed,
        Code::ProbeFailed,
        Code::InvalidInput,
    ] {
        assert!(!is_retryable(code), "{code}");
    }
}

#[test]
fn reads_retry_twice_after_one_then_three_seconds() {
    let reads = Retries::READS;
    assert_eq!(reads.attempts(), 3);
    assert_eq!(
        reads.delay_after(1, Code::SshTimeout),
        Some(Duration::from_secs(1))
    );
    assert_eq!(
        reads.delay_after(2, Code::SshTimeout),
        Some(Duration::from_secs(3))
    );
    assert_eq!(reads.delay_after(3, Code::SshTimeout), None);
    assert_eq!(reads.delay_after(0, Code::SshTimeout), None);
    assert_eq!(reads.delay_after(1, Code::SshAuthFailed), None);
    assert_eq!(Retries::NONE.attempts(), 1);
    assert_eq!(Retries::NONE.delay_after(1, Code::SshUnreachable), None);
}

#[test]
fn a_runner_never_retries_unless_asked() {
    let runner = Runner::new(n(2));
    assert_eq!(runner.jobs(), n(2));
    assert_eq!(runner.retries(), Retries::NONE);
    assert_eq!(
        runner.with_retries(Retries::READS).retries(),
        Retries::READS
    );
}

// ── fan_out ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn fan_out_keeps_the_input_order_whatever_finishes_first() {
    // Later tasks yield less, so they finish first.
    let finished = RefCell::new(Vec::new());
    let tasks = (0..5).map(|index| {
        let finished = &finished;
        async move {
            yields(10 - 2 * index).await;
            finished.borrow_mut().push(index);
            index
        }
    });
    assert_eq!(fan_out(tasks, n(5)).await, [0, 1, 2, 3, 4]);
    assert_eq!(*finished.borrow(), [4, 3, 2, 1, 0]);
}

#[tokio::test]
async fn fan_out_runs_at_most_jobs_at_once_and_all_of_them() {
    let running = Cell::new(0_usize);
    let most = Cell::new(0_usize);
    let tasks = (0..7).map(|_| async {
        running.set(running.get() + 1);
        most.set(most.get().max(running.get()));
        yields(3).await;
        running.set(running.get() - 1);
    });
    assert_eq!(fan_out(tasks, n(3)).await.len(), 7);
    assert_eq!(most.get(), 3, "the limit is reached and never passed");
    assert_eq!(running.get(), 0);
}

#[tokio::test]
async fn fan_out_with_nothing_to_do_returns_nothing() {
    let tasks: Vec<std::future::Ready<u8>> = Vec::new();
    assert!(fan_out(tasks, NonZeroUsize::MIN).await.is_empty());
}

#[tokio::test]
async fn fan_out_starts_tasks_in_input_order_when_one_ends_at_once() {
    // Task 0 ends on its first poll while 1 and 2 start in the same round:
    // the rest must keep their order (a swap would start 2 before 1).
    let started = RefCell::new(Vec::new());
    let tasks = (0..6).map(|index| {
        let started = &started;
        async move {
            started.borrow_mut().push(index);
            yields(if index == 0 { 0 } else { 2 }).await;
        }
    });
    fan_out(tasks, n(3)).await;
    assert_eq!(*started.borrow(), [0, 1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn fan_out_takes_a_task_only_when_a_slot_is_free() {
    let log = RefCell::new(Vec::new());
    let tasks = (0..3).map(|index| {
        log.borrow_mut().push(format!("made {index}"));
        let log = &log;
        async move {
            yields(1).await;
            log.borrow_mut().push(format!("ended {index}"));
        }
    });
    fan_out(tasks, n(1)).await;
    assert_eq!(
        *log.borrow(),
        [
            "made 0", "ended 0", "made 1", "ended 1", "made 2", "ended 2"
        ]
    );
}

/// Counts its drops.
struct DropCount<'a>(&'a Cell<usize>);

impl Drop for DropCount<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn dropping_fan_out_drops_the_running_tasks_and_starts_no_more() {
    let started = Cell::new(0_usize);
    let dropped = Cell::new(0_usize);
    let tasks = (0..5).map(|_| async {
        let _guard = DropCount(&dropped);
        started.set(started.get() + 1);
        std::future::pending::<()>().await;
    });
    let mut run = Box::pin(fan_out(tasks, n(2)));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(run.as_mut().poll(&mut cx).is_pending());
    assert_eq!((started.get(), dropped.get()), (2, 0));
    drop(run);
    assert_eq!((started.get(), dropped.get()), (2, 2));
}

// ── Runner::run ──────────────────────────────────────────────────────────

#[tokio::test]
async fn run_reports_each_site_and_returns_results_in_order() {
    let sites = sites(3);
    let recorder = Recorder::default();
    let runs = Runner::new(n(1))
        .run(&sites, &recorder, |site| async move {
            match site.id.as_str() {
                "s1" => Err(auth_failed()),
                id => Ok(id.len()),
            }
        })
        .await;
    let ids: Vec<&str> = runs.iter().map(|run| run.site.id.as_str()).collect();
    assert_eq!(ids, ["s0", "s1", "s2"]);
    assert!(runs.iter().all(|run| run.attempts == 1));
    assert_eq!(runs[0].outcome.as_ref().ok(), Some(&2));
    assert_eq!(
        runs[1].outcome.as_ref().err().map(Error::code),
        Some(Code::SshAuthFailed)
    );
    assert_eq!(
        recorder.events(),
        [
            "run s0,s1,s2",
            "start s0",
            "done s0",
            "start s1",
            "failed s1 ssh_auth_failed",
            "start s2",
            "done s2",
            "end 2/1",
        ]
    );
}

#[tokio::test]
async fn run_starts_in_order_and_reports_ends_as_they_come() {
    let sites = sites(3);
    let recorder = Recorder::default();
    // s0 takes longest, s2 the least.
    Runner::new(n(3))
        .run(&sites, &recorder, |site| async move {
            let index: usize = site.id[1..].parse().expect("index");
            yields(6 - 2 * index).await;
            Ok(())
        })
        .await;
    assert_eq!(
        recorder.events(),
        [
            "run s0,s1,s2",
            "start s0",
            "start s1",
            "start s2",
            "done s2",
            "done s1",
            "done s0",
            "end 3/0",
        ]
    );
}

#[tokio::test]
async fn run_works_on_at_most_jobs_sites_at_once() {
    let sites = sites(9);
    let running = Mutex::new((0_usize, 0_usize));
    Runner::new(n(4))
        .run(&sites, &crate::NullReporter, |_| async {
            {
                let mut counts = running.lock().expect("counts");
                counts.0 += 1;
                counts.1 = counts.1.max(counts.0);
            }
            yields(2).await;
            running.lock().expect("counts").0 -= 1;
            Ok(())
        })
        .await;
    assert_eq!(*running.lock().expect("counts"), (0, 4));
}

#[tokio::test]
async fn run_on_no_sites_reports_an_empty_run() {
    let recorder = Recorder::default();
    let runs = Runner::new(n(2))
        .run(&[], &recorder, |_| async { Ok(()) })
        .await;
    assert!(runs.is_empty());
    assert_eq!(recorder.events(), ["run ", "end 0/0"]);
}

#[tokio::test(start_paused = true)]
async fn reads_are_retried_after_connection_failures_with_their_delays() {
    let sites = sites(1);
    let recorder = Recorder::default();
    let calls = Cell::new(0_u32);
    let start = tokio::time::Instant::now();
    let runs = Runner::new(n(1))
        .with_retries(Retries::READS)
        .run(&sites, &recorder, |_| {
            calls.set(calls.get() + 1);
            let call = calls.get();
            async move {
                if call < 3 {
                    Err(unreachable())
                } else {
                    Ok(call)
                }
            }
        })
        .await;
    assert_eq!(start.elapsed(), Duration::from_secs(4), "1 s, then 3 s");
    assert_eq!(runs[0].attempts, 3);
    assert_eq!(runs[0].outcome.as_ref().ok(), Some(&3));
    assert_eq!(
        recorder.events(),
        [
            "run s0",
            "start s0",
            "retry s0 ssh_unreachable 2/3 1s",
            "retry s0 ssh_unreachable 3/3 3s",
            "done s0",
            "end 1/0",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn retries_end_with_the_last_failure() {
    let sites = sites(1);
    let recorder = Recorder::default();
    let runs = Runner::new(n(1))
        .with_retries(Retries::READS)
        .run(&sites, &recorder, |_| async { Err::<(), _>(unreachable()) })
        .await;
    assert_eq!(runs[0].attempts, 3);
    assert_eq!(
        runs[0].outcome.as_ref().err().map(Error::code),
        Some(Code::SshUnreachable)
    );
    assert_eq!(
        recorder.events().last().map(String::as_str),
        Some("end 0/1")
    );
}

#[tokio::test(start_paused = true)]
async fn refusals_are_not_retried_even_for_reads() {
    let sites = sites(1);
    let calls = Cell::new(0_u32);
    let runs = Runner::new(n(1))
        .with_retries(Retries::READS)
        .run(&sites, &crate::NullReporter, |_| {
            calls.set(calls.get() + 1);
            async { Err::<(), _>(auth_failed()) }
        })
        .await;
    assert_eq!((runs[0].attempts, calls.get()), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn work_that_may_change_a_site_is_never_retried() {
    let sites = sites(1);
    let calls = Cell::new(0_u32);
    let runs = Runner::new(n(1))
        .run(&sites, &crate::NullReporter, |_| {
            calls.set(calls.get() + 1);
            async { Err::<(), _>(unreachable()) }
        })
        .await;
    assert_eq!((runs[0].attempts, calls.get()), (1, 1));
}

#[tokio::test]
async fn site_work_runs_in_the_callers_process_scope() {
    // No task is spawned, so processes a site starts are recorded in the
    // caller's scope (napi's teardown kills them).
    let sites = sites(3);
    let scope = ProcessScope::new();
    let seen = Mutex::new(Vec::new());
    scope
        .run(
            Runner::new(n(2)).run(&sites, &crate::NullReporter, |_| async {
                seen.lock()
                    .expect("seen")
                    .push(ProcessScope::current().is_some());
                Ok(())
            }),
        )
        .await;
    assert_eq!(*seen.lock().expect("seen"), [true, true, true]);
    // And outside one, none.
    Runner::new(n(1))
        .run(&sites[..1], &crate::NullReporter, |_| async {
            assert!(ProcessScope::current().is_none());
            Ok(())
        })
        .await;
}

#[test]
fn a_run_of_send_work_is_send() {
    // Node's bindings run it on a multi-threaded runtime.
    fn assert_send<T: Send>(_: &T) {}
    let sites = sites(1);
    let reporter = ClosureReporter::new(|_| {});
    let runner = Runner::new(n(1));
    let run = runner.run(&sites, &reporter, |_| async { Ok(()) });
    assert_send(&run);
}

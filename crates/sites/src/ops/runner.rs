//! The fan-out runner (plan D8, §6.1 items 8 and 10): the same work on
//! many sites, a bounded number at once, results in the order asked.
//!
//! - [`fan_out`]: runs futures at most `jobs` at a time and returns their
//!   outputs in input order, whatever order they finish in.
//! - [`Runner`]: [`fan_out`] over sites, with [`SiteEvent`]s for each site
//!   (started, retrying, finished) and the run, and [`Retries`] for reads.
//!
//! **No task is spawned.** Every site's future is polled by the caller's
//! task, so:
//! - the caller's [`apvm_process::ProcessScope`] (task-local) covers every
//!   process a site starts, and napi's teardown kills them (rev 15);
//! - dropping the run (a cancelled call, a timeout around it) drops every
//!   site's future, which kills their processes, and starts no more;
//! - futures may borrow (the sites, the transports, the reporter).
//!
//! `jobs` bounds the sites worked on at once (default [`DEFAULT_JOBS`],
//! plan §5.1); the transports bound the calls per server
//! ([`crate::remote::ServerLimits`], 4 by default), so many sites on one
//! server wait there, not here.

use std::future::{Future, poll_fn};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::error::{Code, Error, Result};
use crate::inventory::ResolvedSite;
use crate::problem::Problem;
use crate::progress::{SiteEvent, SiteOutcome, SiteReporter};

#[cfg(test)]
mod tests;

/// Sites worked on at once unless the caller says otherwise (plan §5.1).
pub const DEFAULT_JOBS: usize = 4;

/// The most sites a caller may work on at once ([`jobs`]).
pub const MAX_JOBS: usize = 32;

/// `requested` as a number of jobs, when it is 1 to [`MAX_JOBS`].
///
/// # Arguments
///
/// * `requested` - The number asked for (`-j`, Node's `jobs`)
///
/// # Errors
///
/// [`Error::InvalidInput`] at `jobs` for 0 or more than [`MAX_JOBS`].
pub fn jobs(requested: usize) -> Result<NonZeroUsize> {
    NonZeroUsize::new(requested)
        .filter(|jobs| jobs.get() <= MAX_JOBS)
        .ok_or_else(|| Error::InvalidInput {
            subject: "runner".into(),
            problems: vec![Problem::new(
                "jobs",
                format!("must be a whole number from 1 to {MAX_JOBS}, not {requested}"),
            )],
        })
}

/// When a site's work is tried again (plan §6.1 item 8): only work that
/// changes nothing (reads) may use anything but [`Retries::NONE`], and
/// only failures on the way to the server ([`is_retryable`]) are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retries {
    /// The wait before each retry.
    delays: &'static [Duration],
}

impl Retries {
    /// Never: the only choice for work that may change a site.
    pub const NONE: Self = Self { delays: &[] };

    /// Reads: twice, after 1 s and then 3 s.
    pub const READS: Self = Self {
        delays: &[Duration::from_secs(1), Duration::from_secs(3)],
    };

    /// How many attempts a site may make in all.
    pub fn attempts(self) -> u32 {
        u32::try_from(self.delays.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1)
    }

    /// The wait before trying again after attempt `attempt` (1-based)
    /// failed with `code`, or `None` when it is not tried again.
    ///
    /// # Arguments
    ///
    /// * `attempt` - The attempt that failed
    /// * `code` - Its failure's code
    pub fn delay_after(self, attempt: u32, code: Code) -> Option<Duration> {
        if !is_retryable(code) {
            return None;
        }
        let index = usize::try_from(attempt).ok()?.checked_sub(1)?;
        self.delays.get(index).copied()
    }
}

/// Whether a read that failed with `code` may be tried again: the
/// connection could not be made in time, or was lost (`ssh_unreachable`,
/// `ssh_timeout`, `ssh_connection_lost`). Refusals (authentication, host
/// keys, sudo) and a command's own timeout are not: trying again would
/// fail the same way, or take as long again.
///
/// # Arguments
///
/// * `code` - The failure's code
pub fn is_retryable(code: Code) -> bool {
    matches!(
        code,
        Code::SshUnreachable | Code::SshTimeout | Code::SshConnectionLost
    )
}

/// One site's work, as the runner returns it.
#[derive(Debug)]
#[non_exhaustive]
pub struct SiteRun<'s, T> {
    /// The site.
    pub site: &'s ResolvedSite,
    /// How many attempts were made (1 without a retry).
    pub attempts: u32,
    /// What the last attempt returned.
    pub outcome: Result<T>,
}

/// Runs the same work on many sites, a bounded number at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Runner {
    /// Sites worked on at once.
    jobs: NonZeroUsize,
    /// When a site's work is tried again.
    retries: Retries,
}

impl Runner {
    /// A runner working on at most `jobs` sites at once, never retrying.
    ///
    /// # Arguments
    ///
    /// * `jobs` - Sites worked on at once (see [`jobs`])
    pub const fn new(jobs: NonZeroUsize) -> Self {
        Self {
            jobs,
            retries: Retries::NONE,
        }
    }

    /// The same runner, retrying as `retries` says (reads only).
    ///
    /// # Arguments
    ///
    /// * `retries` - When a site's work is tried again
    pub const fn with_retries(mut self, retries: Retries) -> Self {
        self.retries = retries;
        self
    }

    /// Sites worked on at once.
    pub const fn jobs(&self) -> NonZeroUsize {
        self.jobs
    }

    /// When a site's work is tried again.
    pub const fn retries(&self) -> Retries {
        self.retries
    }

    /// Run `work` on each of `sites`, at most [`Self::jobs`] at once, and
    /// report the run, each site's start and end, and each retry.
    ///
    /// Sites start in the order given; [`SiteEvent::RunFinished`] comes
    /// after every site finished (not when the run is dropped).
    ///
    /// # Arguments
    ///
    /// * `sites` - The sites
    /// * `reporter` - Receives the events
    /// * `work` - A site's work (called again for each retry)
    ///
    /// # Returns
    ///
    /// One [`SiteRun`] per site, in the order of `sites`.
    pub async fn run<'s, T, W, F>(
        &self,
        sites: &'s [ResolvedSite],
        reporter: &dyn SiteReporter,
        work: W,
    ) -> Vec<SiteRun<'s, T>>
    where
        W: Fn(&'s ResolvedSite) -> F,
        F: Future<Output = Result<T>>,
    {
        reporter.report(&SiteEvent::RunStarted {
            sites: sites.iter().map(|site| site.id.clone()).collect(),
        });
        let work = &work;
        // A vector of (not yet started) futures, not a lazy `map`: rustc
        // cannot prove a closure in the run's state general enough for the
        // run to be `Send` (Node's bindings need it).
        let mut tasks = Vec::with_capacity(sites.len());
        for site in sites {
            tasks.push(self.site_task(site, reporter, work));
        }
        let runs = fan_out(tasks, self.jobs).await;
        let done = runs.iter().filter(|run| run.outcome.is_ok()).count();
        reporter.report(&SiteEvent::RunFinished {
            done,
            failed: runs.len() - done,
        });
        runs
    }

    /// One site's work, retried as [`Self::retries`] says, between its
    /// start and end events.
    ///
    /// # Arguments
    ///
    /// * `site` - The site
    /// * `reporter` - Receives the events
    /// * `work` - The site's work
    async fn site_task<'s, T, W, F>(
        &self,
        site: &'s ResolvedSite,
        reporter: &dyn SiteReporter,
        work: &W,
    ) -> SiteRun<'s, T>
    where
        W: Fn(&'s ResolvedSite) -> F,
        F: Future<Output = Result<T>>,
    {
        reporter.report(&SiteEvent::SiteStarted {
            site: site.id.clone(),
        });
        let (attempt, outcome) = retrying(self.retries, reporter, &site.id, || work(site)).await;
        reporter.report(&SiteEvent::SiteFinished {
            site: site.id.clone(),
            outcome: SiteOutcome::of(&outcome),
        });
        SiteRun {
            site,
            attempts: attempt,
            outcome,
        }
    }
}

/// Run `work` until it succeeds or [`Retries::delay_after`] says stop,
/// reporting each retry ([`SiteEvent::SiteRetrying`]). Only for work that
/// changes nothing (reads, plan §6.1 item 8).
///
/// # Arguments
///
/// * `retries` - When it is tried again
/// * `reporter` - Receives the retry events
/// * `site` - The site id, for the events
/// * `work` - One attempt
///
/// # Returns
///
/// The attempts made, and the last attempt's result.
pub(crate) async fn retrying<T, W, F>(
    retries: Retries,
    reporter: &dyn SiteReporter,
    site: &str,
    mut work: W,
) -> (u32, Result<T>)
where
    W: FnMut() -> F,
    F: Future<Output = Result<T>>,
{
    let mut attempt = 1;
    loop {
        let outcome = work().await;
        let retry = match &outcome {
            Err(error) => retries
                .delay_after(attempt, error.code())
                .map(|delay| (error.code(), delay)),
            Ok(_) => None,
        };
        let Some((code, delay)) = retry else {
            return (attempt, outcome);
        };
        attempt += 1;
        reporter.report(&SiteEvent::SiteRetrying {
            site: site.to_string(),
            code,
            attempt,
            attempts: retries.attempts(),
            delay,
        });
        tokio::time::sleep(delay).await;
    }
}

/// Run `tasks`, at most `jobs` at a time, in the caller's task, and return
/// their outputs in the order of `tasks` (whatever order they finish in).
///
/// Tasks are taken from the iterator only when a slot is free, and each is
/// first polled in that order, so work starts in input order. Dropping the
/// returned future drops the running tasks and starts no more.
///
/// # Arguments
///
/// * `tasks` - The futures to run
/// * `jobs` - How many may run at once
pub async fn fan_out<I, F>(tasks: I, jobs: NonZeroUsize) -> Vec<F::Output>
where
    I: IntoIterator<Item = F>,
    F: Future,
{
    let mut queue = tasks.into_iter();
    let mut done: Vec<Option<F::Output>> = Vec::new();
    let mut running: Vec<(usize, Pin<Box<F>>)> = Vec::new();
    loop {
        while running.len() < jobs.get() {
            let Some(task) = queue.next() else { break };
            running.push((done.len(), Box::pin(task)));
            done.push(None);
        }
        if running.is_empty() {
            break;
        }
        poll_fn(|cx| poll_running(&mut running, &mut done, cx)).await;
    }
    // Every task ran to its end, so every slot is filled.
    done.into_iter().flatten().collect()
}

/// Poll every running task once, in order; store the outputs of those that
/// finished in their slots.
///
/// # Arguments
///
/// * `running` - The running tasks, with their slots
/// * `done` - The outputs, by slot
/// * `cx` - The waker of the caller's task
///
/// # Returns
///
/// Ready when at least one task finished (a slot is free), else pending
/// (every task registered `cx`'s waker).
fn poll_running<F: Future>(
    running: &mut Vec<(usize, Pin<Box<F>>)>,
    done: &mut [Option<F::Output>],
    cx: &mut Context<'_>,
) -> Poll<()> {
    let mut finished = false;
    let mut index = 0;
    while let Some((slot, task)) = running.get_mut(index) {
        match task.as_mut().poll(cx) {
            Poll::Ready(output) => {
                if let Some(entry) = done.get_mut(*slot) {
                    *entry = Some(output);
                }
                // `remove`, not `swap_remove`: the order of the rest is
                // kept, so tasks added this round are first polled (start)
                // in input order.
                running.remove(index);
                finished = true;
            }
            Poll::Pending => index += 1,
        }
    }
    if finished {
        Poll::Ready(())
    } else {
        Poll::Pending
    }
}

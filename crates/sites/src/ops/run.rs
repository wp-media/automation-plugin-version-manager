//! `wp run` (plan §6.12): one WP-CLI command, the caller's arguments taken
//! verbatim, on each targeted site, as [`SiteManager::run_wp`](crate::SiteManager::run_wp)
//! runs it.
//!
//! ```text
//! WpRun::new ──classify: refused──► invalid_input (nothing reached)
//!    │ may-write without allow_writes ──► invalid_input (front ends confirm first)
//!    ▼ per site, at most `jobs` at once, never retried
//! probe ─► lock (waits up to lock_wait, else site_locked) ─► run ─► release
//!                                                            └─ lost may-write ─► lock left (in flight)
//! ```
//!
//! - **Command:** the site's hermetic WP-CLI base (identity, `--path`,
//!   `--url`, the umask `--exec`) with the arguments after it, each a
//!   quoted word of a stdin-delivered script, so quotes, backslashes,
//!   newlines and `$()` arrive verbatim.
//! - **WordPress user** (plan §6.16): `--user=<ID>` from the probe, unless
//!   the arguments carry `--user=…` (never both) or the site's `wp_user` is
//!   `false`; with no user resolved, the command runs without one and the
//!   site's report says so ([`RunWarning::NoWpUser`]).
//! - **Lock:** every `wp run` takes the site lock, read-only ones included
//!   (they load plugins, which may write). It is released on every path,
//!   except after a may-write command whose call was lost or timed out:
//!   that command may still be running, so nothing more is sent to the
//!   site and the lock is left to expire (plan §6.4 Always-run).
//! - **Exit codes** ([`RunReport::exit_code`]): one site, WP-CLI's own
//!   status (its 255 arrives as 254), or [`NOT_RUN`] (255) when apvm could
//!   not run the command or did not see it end; several sites, 0 only when
//!   every one exited 0, else 1.

use std::num::NonZeroU64;
use std::time::Duration;

use crate::error::{Code, Error, Result};
use crate::inventory::{COMMAND_TIMEOUT_MAX_SECS, ResolvedSite, TargetWarning};
use crate::manager::waiting_for;
use crate::ops::apply::not_sent;
use crate::ops::events::{SITE_LOCK, SiteCommands};
use crate::ops::lock::{LockSite, LockWarning, SiteLock, local_holder, may_remain};
use crate::ops::report::SiteError;
use crate::problem::{Problem, printable, quoted};
use crate::progress::{SiteEvent, SiteReporter};
use crate::remote::call::framed_stdout;
use crate::remote::{Execution, Exit, LockHolder, Nonce, Script, Transport, WpCli};
use crate::session::Session;
use crate::wp::classify::{WpClassification, classify, sets_user};
use crate::wp::probe::{self, ResolvedWpUser, SiteProbe};

/// The exit code of a single-site `wp run` that apvm could not run, or
/// whose end it did not see (never WP-CLI's: its 255 arrives as 254).
pub const NOT_RUN: i32 = 255;

/// What [`run_wp`](crate::SiteManager::run_wp) errors call the request.
const SUBJECT: &str = "wp run";

/// The holder's operation in the site lock.
const OPERATION: &str = "run";

/// One `wp run` command: its arguments, already classified (never
/// refused), whether writes are allowed, and its timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WpRun {
    /// WP-CLI's arguments, verbatim.
    args: Vec<String>,
    /// What they may do: read-only or may-write.
    classification: WpClassification,
    /// Whether a may-write command may run (confirmed).
    allow_writes: bool,
    /// The command's timeout (`None`: the site's command timeout).
    timeout: Option<Duration>,
}

impl WpRun {
    /// A command with these arguments ([`classify`]), writes not allowed.
    ///
    /// # Arguments
    ///
    /// * `args` - WP-CLI's arguments, after apvm's own
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] when [`classify`] refuses them (located as
    /// `args[<i>]` for one argument, else `args`).
    pub fn new<S: AsRef<str>>(args: &[S]) -> Result<Self> {
        let classification = classify(args);
        if let WpClassification::Refused(refusal) = &classification {
            let location = refusal
                .index()
                .map_or_else(|| "args".to_string(), |index| format!("args[{index}]"));
            return Err(invalid(location, refusal.to_string()));
        }
        Ok(Self {
            args: args.iter().map(|arg| arg.as_ref().to_string()).collect(),
            classification,
            allow_writes: false,
            timeout: None,
        })
    }

    /// The same command, a may-write one allowed to run or not (the CLI's
    /// confirmation, Node's `allowWrites`).
    ///
    /// # Arguments
    ///
    /// * `allow` - Whether writes are allowed
    #[must_use = "the builder returns the changed request"]
    pub fn allow_writes(mut self, allow: bool) -> Self {
        self.allow_writes = allow;
        self
    }

    /// The same command with its own timeout (`--timeout`), instead of
    /// each site's command timeout.
    ///
    /// # Arguments
    ///
    /// * `secs` - Seconds, 1 to 86400 (as `command_timeout_secs`)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] outside that range.
    pub fn with_timeout(mut self, secs: u32) -> Result<Self> {
        crate::allowlist::seconds(secs, COMMAND_TIMEOUT_MAX_SECS)
            .map_err(|reason| invalid("timeout", reason))?;
        self.timeout = Some(Duration::from_secs(secs.into()));
        Ok(self)
    }

    /// WP-CLI's arguments.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// What the command may do (read-only or may-write).
    pub fn classification(&self) -> &WpClassification {
        &self.classification
    }

    /// Its own timeout, if any.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// The command for people and events: `wp` and the arguments, control
    /// and invisible characters escaped (`wp eval 'a\u{a}b'` stays one
    /// line).
    pub fn label(&self) -> String {
        let words: Vec<String> = self.args.iter().map(|arg| printable(arg)).collect();
        format!("wp {}", words.join(" "))
    }

    /// Check that the command may run: a may-write one only when writes
    /// are allowed.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] for a may-write command without
    /// [`WpRun::allow_writes`].
    pub fn check_allowed(&self) -> Result<()> {
        if self.classification.needs_confirmation() && !self.allow_writes {
            return Err(invalid(
                "args",
                format!(
                    "{} may write to the site: confirm it first (allow writes)",
                    quoted(&self.label())
                ),
            ));
        }
        Ok(())
    }
}

/// An [`Error::InvalidInput`] about a `wp run` request.
///
/// # Arguments
///
/// * `location` - What is wrong (`args[2]`, `timeout`)
/// * `message` - Why
fn invalid(location: impl Into<String>, message: impl Into<String>) -> Error {
    Error::InvalidInput {
        subject: SUBJECT.into(),
        problems: vec![Problem::new(location, message)],
    }
}

/// What a command printed on a site, and its exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// WP-CLI's exit status (its 255 arrives as 254).
    pub exit_code: i32,
    /// stdout after apvm's frame (login noise dropped).
    pub stdout: Vec<u8>,
    /// Whether stdout was cut at the transport's limit (8 MiB).
    pub stdout_truncated: bool,
    /// stderr (a login shell's noise included).
    pub stderr: Vec<u8>,
    /// Whether stderr was cut at the transport's limit (1 MiB).
    pub stderr_truncated: bool,
    /// How long the call took.
    pub elapsed: Duration,
}

/// Something about a site's `wp run` worth telling that does not fail it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RunWarning {
    /// No WordPress user may act on plugins and the site does not opt out
    /// (`wp_user_missing`): the command ran without a user.
    #[error(
        "no WordPress user may act on plugins, so the command ran without one; set the \
         site's wp_user (or false to run without a user on purpose), or pass --user=…"
    )]
    NoWpUser,
    /// About the site lock (plan §6.13).
    #[error("{0}")]
    Lock(LockWarning),
}

impl RunWarning {
    /// The stable code, for the warnings that have one.
    pub fn code(&self) -> Option<Code> {
        match self {
            Self::NoWpUser => Some(Code::WpUserMissing),
            Self::Lock(_) => None,
        }
    }
}

/// One site's `wp run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteRunReport {
    /// The site's id.
    pub site: String,
    /// What the command printed, or why apvm could not run it or did not
    /// see it end.
    pub result: std::result::Result<RunOutput, SiteError>,
    /// The WordPress user apvm passed (`--user=<ID>`); `None` when the
    /// arguments chose one, the site opts out, none was resolved, or the
    /// command did not get that far.
    pub wp_user: Option<ResolvedWpUser>,
    /// What the user should know, in order.
    pub warnings: Vec<RunWarning>,
}

impl SiteRunReport {
    /// A site whose command never ran, for `error`.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `error` - Why
    pub fn failed(site: impl Into<String>, error: SiteError) -> Self {
        Self {
            site: site.into(),
            result: Err(error),
            wp_user: None,
            warnings: Vec::new(),
        }
    }

    /// The site's exit code: WP-CLI's, or [`NOT_RUN`].
    pub fn exit_code(&self) -> i32 {
        self.result
            .as_ref()
            .map_or(NOT_RUN, |output| output.exit_code)
    }

    /// Whether the command ran and exited 0.
    pub fn ok(&self) -> bool {
        self.exit_code() == 0
    }
}

/// A `wp run` on every targeted site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// What the command may do.
    pub classification: WpClassification,
    /// Each site's run, in target order.
    pub sites: Vec<SiteRunReport>,
    /// What the user should know about the targets.
    pub warnings: Vec<TargetWarning>,
}

impl RunReport {
    /// Whether every site ran the command and it exited 0.
    pub fn ok(&self) -> bool {
        self.sites.iter().all(SiteRunReport::ok)
    }

    /// The exit code (plan §5.5): one site, its [`SiteRunReport::exit_code`];
    /// several, 0 when every one is ok, else 1.
    pub fn exit_code(&self) -> i32 {
        match &self.sites[..] {
            [only] => only.exit_code(),
            _ => i32::from(!self.ok()),
        }
    }
}

/// Which WordPress user a site's `wp run` acts as (plan §6.16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunUser {
    /// The probe's user: apvm passes `--user=<ID>`.
    Probe(NonZeroU64),
    /// The arguments carry `--user=…`: apvm adds none.
    Arguments,
    /// The site's `wp_user` is `false`: none, on purpose.
    Off,
    /// None resolved: none, with a warning.
    Missing,
}

/// The user a `wp run` acts as.
///
/// # Arguments
///
/// * `in_args` - Whether the arguments carry `--user=…`
/// * `probed` - The probe's user, if any
/// * `off` - Whether the site's `wp_user` is `false`
fn run_user(in_args: bool, probed: Option<NonZeroU64>, off: bool) -> RunUser {
    match probed {
        _ if in_args => RunUser::Arguments,
        _ if off => RunUser::Off,
        Some(id) => RunUser::Probe(id),
        None => RunUser::Missing,
    }
}

/// The site's WP-CLI command for `run`, and the user it acts as.
///
/// # Arguments
///
/// * `probe` - The site's probe
/// * `run` - The command
///
/// # Errors
///
/// [`Error::InvalidInput`] if [`WpCli::arg`] refuses an argument (never
/// for a classified command).
fn command(probe: &SiteProbe, run: &WpRun) -> Result<(WpCli, RunUser)> {
    let user = run_user(
        sets_user(run.args()),
        probe.wp_user.as_ref().map(|user| user.id),
        probe.wp_user_off(),
    );
    let base = match user {
        RunUser::Probe(id) => probe.wp().clone().user(id),
        _ => probe.wp().clone(),
    };
    Ok((base.wp_cli().args(run.args())?, user))
}

/// Whether the site lock is left after the command: a may-write command
/// whose call may have run and was not seen to end (plan §6.4 Always-run;
/// [`not_sent`] errors prove nothing ran).
///
/// # Arguments
///
/// * `classification` - What the command may do
/// * `error` - The call's error, if it failed
fn leaves_lock(classification: &WpClassification, error: Option<&Error>) -> bool {
    classification.needs_confirmation() && error.is_some_and(|error| !not_sent(error))
}

/// The output of a call that ran to its end.
///
/// # Arguments
///
/// * `execution` - The call
/// * `nonce` - Its script's nonce
///
/// # Errors
///
/// [`Error::Killed`] for a call without an exit status (never after
/// [`crate::remote::call::call`]).
fn output(execution: &Execution, nonce: &Nonce) -> Result<RunOutput> {
    let Exit::Status(exit_code) = execution.exit() else {
        return Err(Error::Killed {
            exit: execution.exit(),
        });
    };
    Ok(RunOutput {
        exit_code,
        stdout: framed_stdout(execution, nonce).to_vec(),
        stdout_truncated: execution.stdout().is_truncated(),
        stderr: execution.stderr().bytes().to_vec(),
        stderr_truncated: execution.stderr().is_truncated(),
        elapsed: execution.elapsed(),
    })
}

/// Run `run` on `site`: probe, lock, command, then release the lock (or
/// leave it, [`leaves_lock`]).
///
/// # Arguments
///
/// * `transport` - The site's server
/// * `site` - The site
/// * `run` - The command (classified, allowed)
/// * `reporter` - Receives the events
/// * `lock_wait` - How long to wait for a busy lock
///
/// # Returns
///
/// The site's report; a lock that could not be taken is its error (nothing
/// ran).
///
/// # Errors
///
/// A failed probe, a refused lock path or command (nothing was sent).
pub(crate) async fn run_site(
    transport: &dyn Transport,
    site: &ResolvedSite,
    run: &WpRun,
    reporter: &dyn SiteReporter,
    lock_wait: Duration,
) -> Result<SiteRunReport> {
    let commands = SiteCommands::new(reporter, site.id.clone());
    let say = |what: &str| step(reporter, &site.id, what);
    say("probing");
    let session = commands.open(transport, site).await?;
    let (wp, user) = command(session.probe(), run)?;
    let lock_site = LockSite::new(session.probe(), site)?;
    let path = lock_site.path().to_string();
    let recorder = commands.recording(transport, SITE_LOCK);
    say("locking");
    let waiting = |holder: Option<&LockHolder>| say(&waiting_for(holder));
    let holder = local_holder(OPERATION);
    let lock = SiteLock::acquire(&recorder, lock_site, &holder, lock_wait, &waiting).await;
    let lock = match lock {
        Ok(lock) => lock,
        Err(error) => return Ok(not_locked(&site.id, &path, &error, reporter)),
    };
    let mut warnings = Vec::new();
    for warning in lock.warnings() {
        warnings.push(warn(reporter, &site.id, RunWarning::Lock(warning.clone())));
    }
    if user == RunUser::Missing {
        warnings.push(warn(reporter, &site.id, RunWarning::NoWpUser));
    }
    say("running");
    let result = execute(&commands, &session, site, run, &wp).await;
    let found = lock.warnings().len();
    let ended = if leaves_lock(run.classification(), result.as_ref().err()) {
        lock.leave(quoted(&run.label()))
    } else {
        lock.release().await
    };
    for warning in ended.into_iter().skip(found) {
        warnings.push(warn(reporter, &site.id, RunWarning::Lock(warning)));
    }
    let wp_user = match user {
        RunUser::Probe(_) => session.probe().wp_user.clone(),
        _ => None,
    };
    Ok(SiteRunReport {
        site: site.id.clone(),
        result: result.map_err(|error| SiteError::from(&error)),
        wp_user,
        warnings,
    })
}

/// Run the command on the site as its identity, reported as
/// [`WpRun::label`], with the request's timeout or the site's.
///
/// # Arguments
///
/// * `commands` - Runs and reports it
/// * `session` - The probed site
/// * `site` - The site (its command timeout)
/// * `run` - The command
/// * `wp` - Its WP-CLI command line ([`command`])
///
/// # Errors
///
/// The call's errors: it did not run the script to its end.
async fn execute(
    commands: &SiteCommands<'_>,
    session: &Session<'_>,
    site: &ResolvedSite,
    run: &WpRun,
    wp: &WpCli,
) -> Result<RunOutput> {
    let timeout = run.timeout().unwrap_or_else(|| probe::site_timeout(site));
    let nonce = Nonce::random();
    let script = Script::wp(nonce.clone(), session.identity(), wp);
    let execution = commands
        .framed(session.transport(), &run.label(), script, timeout)
        .await?;
    output(&execution, &nonce)
}

/// Report that `site` moved to `what`.
///
/// # Arguments
///
/// * `reporter` - Receives the event
/// * `site` - The site's id
/// * `what` - What it does now
fn step(reporter: &dyn SiteReporter, site: &str, what: &str) {
    reporter.report(&SiteEvent::SiteStep {
        site: site.to_string(),
        step: what.into(),
    });
}

/// Report `warning` as a [`SiteEvent::SiteWarning`], and return it.
///
/// # Arguments
///
/// * `reporter` - Receives the event
/// * `site` - The site's id
/// * `warning` - The warning
fn warn(reporter: &dyn SiteReporter, site: &str, warning: RunWarning) -> RunWarning {
    reporter.report(&SiteEvent::SiteWarning {
        site: site.to_string(),
        message: warning.to_string(),
    });
    warning
}

/// The report of a site whose lock was not taken: the error; when the
/// lock may be this run's anyway ([`may_remain`]), a warning that it
/// expires.
///
/// # Arguments
///
/// * `site` - The site's id
/// * `path` - The lock's path
/// * `error` - Why it was not taken
/// * `reporter` - Receives the warning
fn not_locked(site: &str, path: &str, error: &Error, reporter: &dyn SiteReporter) -> SiteRunReport {
    let mut report = SiteRunReport::failed(site, SiteError::from(error));
    if may_remain(error) {
        let warning = LockWarning::MayRemain {
            path: path.to_string(),
        };
        report
            .warnings
            .push(warn(reporter, site, RunWarning::Lock(warning)));
    }
    report
}

#[cfg(all(test, unix))]
mod hermetic;
#[cfg(test)]
mod tests;

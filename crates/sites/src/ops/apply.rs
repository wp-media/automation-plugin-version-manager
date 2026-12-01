//! The executor (plan §4.4 Applying, §6.4, §6.5, §6.9, §9): runs one
//! site's plan through its [`Session`], one step at a time, each verified
//! by re-reading the site.
//!
//! Per step, in [`SitePlan::steps`] order:
//!
//! 1. its item already ended → skipped; else it first keeps the site lock
//!    ([`Heartbeat`], refreshed only when due; kept again between a
//!    read's `plugin list` and `REGULAR_PLUGINS`, right before the command
//!    and before the verifying re-read, so no call starts more than one
//!    call's time after a keep): a lock that is no longer this
//!    run's (or cannot be confirmed) stops this and every later item,
//!    `site_locked` ([`lock_lost`]): nothing more is changed under it;
//! 2. a guard (a family member's pass-1 deactivation) did not end done →
//!    the item stops with the guard's code (plan §6.3);
//! 3. its precondition ([`expect_before`]) against the last read → else
//!    it stops, `state_drifted` (the read that verified step *i* is step
//!    *i+1*'s precondition);
//! 4. the command, then a fresh `plugin list` → [`decide`]: the state
//!    decides (`done`, with a warning for a non-zero exit or `Error:`
//!    lines; `failed` for any other state, whatever the exit code); a
//!    re-read that fails or cannot tell is `unknown`, never guessed; a
//!    reset (or a replace over the same file and version) leaves the
//!    state it found, so the re-read cannot confirm it ([`confirms`]): a
//!    complaint is `failed`, a lost one `unknown`; a lost or timed-out
//!    command is re-read too (`done` / `unknown`, never `failed`) and may
//!    still be running on the site (the remote guard ends it only once
//!    the channel closes, or at the deadline on a dead connection), so
//!    **no later step of the site runs** (their items stop,
//!    `outcome_unknown`; plan §6.1 item 7), and so is one whose start was
//!    not seen (no nonce line, a timeout before it); only a command the
//!    session refused ([`not_sent`]) ran nothing: its item stops.
//!
//! A deactivation on another site of a multisite network (plan §6.11)
//! also needs a fresh `SUBSITE_ACTIVATIONS` read run with that site's
//! `--url` to have loaded that very site (else `undetermined`: the URL
//! routes elsewhere) and to show the plugin active there (else
//! `state_drifted`); the lock is kept after that read, then the command
//! runs with `--url=<subsite>`, the lock is kept again, and the same read
//! verifies it. On a multisite, every removal (uninstall, reset, delete, a
//! reinstall's uninstall) first reads `SUBSITE_ACTIVATIONS` again: a site
//! that activated the plugin on its own since the plan (its pass-1 steps
//! cover none) stops the item, `state_drifted`, with nothing removed (plan
//! D14, [`network_drift`]). Likewise a network activation whose item
//! switches siblings off first re-reads them (this site's list and
//! `SUBSITE_ACTIVATIONS`): a sibling active again anywhere stops it,
//! `state_drifted`, with nothing activated ([`sibling_drift`]). Between
//! such a re-read and the command one lock keep's round trip remains
//! (plan §6.11): closing it needs a remote-side guard.
//!
//! An item that stops is `blocked` when none of its steps ran, else
//! `failed` ([`stop_outcome`]); [`ItemReport::steps_done`] lists what
//! each item's verified command steps changed.
//!
//! Mutations are never retried (plan §9 rule 5); only reads are.
//! Decisions ([`decide`], [`boot_verdict`], [`guard_block`],
//! [`stop_outcome`], [`in_flight_command`], [`halted`], [`lock_lost`],
//! [`not_sent`], [`routed`], [`network_drift`], [`sibling_drift`]) are pure; the
//! [`Executor`] is the I/O
//! around them.
//!
//! **No rollback after a switch** (plan §6.9): a sibling switched off for
//! an activation that then fails stays off; the item's report names it
//! ([`ItemReport::switched_off`]).
//!
//! **Ownership steps** (`Own`, plan §6.8) run the check and the repair
//! ladder the site's `ownership` policy allows ([`ownership`](crate::ops::ownership)):
//! clean → done (the repairs in [`ItemReport::steps_done`]); still
//! mismatched → `ownership_unfixable` (`blocked` before a removal that
//! nothing of the item reached, else `failed`), with the entries and an
//! administrator's commands in [`ItemReport::ownership`]; a re-check that
//! cannot be read after a repair → `unknown`; a repair whose call did not
//! end is in flight like any mutation; a check before a removal that the
//! server's `find` cannot run (no `-uid`, busybox) is skipped with
//! [`ItemWarning::OwnershipUnsupported`]; policy `off` runs nothing.
//! Nothing runs as root.
//!
//! **Installs** (plan §6.7): the packages of the site's install steps are
//! staged before its first step ([`install::with_staging`]); an item whose
//! package could not be staged is `blocked` with the staging code before
//! anything of it runs. `wp plugin install <staged zip> [--force]` is then
//! a step like the others (its timeout [`install::install_timeout`]),
//! verified by the package's main file and version; the staging directory
//! is removed after the last step, or left to the 24 h sweep after an
//! in-flight command ([`SiteWarning::Staging`]). A replace whose site
//! already had the package's file and version is done with
//! [`ItemWarning::ReplaceUnconfirmed`] ([`unconfirmed_replace`]).
//!
//! **`DISALLOW_FILE_MODS` again** (plan §6.7): before anything is staged
//! or run, the fresh probe is gated like the plan's: without
//! `--allow-file-mods` ([`Executor::with_file_mods`]), every item with a
//! file-changing step is `blocked` (`file_mods_disallowed`,
//! [`file_mods_blocked`]); the constant may have been set since the plan.

use std::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};

use crate::error::{Code, Error};
use crate::inventory::OwnershipPolicy;
use crate::ops::events::{BOOT_CHECK, SiteCommands, subsite_label, target_label};
use crate::ops::install::{self, Stage, Uploads};
use crate::ops::model::{
    Action, Cause, Disposition, OwnCheck, Phase, PlanItem, PlanNote, SitePlan, Step, SubsiteRef,
};
use crate::ops::ownership::run::{OwnEnd, OwnRequest, Ownership};
use crate::ops::ownership::{Allowed, OwnershipReport, entry_of, unfixable_message};
use crate::ops::plan::PlannedSource;
use crate::ops::report::{
    ItemReport, ItemWarning, Outcome, SiteError, SiteReport, SiteWarning, StepDone, StepFailure,
};
use crate::ops::runner::Retries;
use crate::ops::staging::{StagedPackage, StagingSite, StagingWarning};
use crate::ops::verify::{Expect, Observed, expect_after, expect_before, subsite_before};
use crate::progress::{SiteEvent, SiteReporter};
use crate::remote::BoxFuture;
use crate::session::{Read, Session, SitePlugins, SiteTarget, TargetOp};
use crate::wp::parse::{self, BootCheck};
use crate::wp::{ActivationScope, DeactivateMode, InstallMode, PluginStatus, Slug};

#[cfg(all(test, unix))]
mod hermetic;
// Built for the `test-support` façade too (`crate::test_support`), where
// only the fake site is used: the other helpers are dead code there (40
// items; narrowing per item, or moving `FakeSite` out, is not worth it).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub(crate) mod tests;

/// How a step ended, for the guards of later steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepEnd {
    /// Ran and verified.
    Done,
    /// Not run, or not verified: the code its item ended with.
    NotDone(Code),
}

/// A command that was sent to the site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sent {
    /// It ran to its end with this exit status.
    Ran {
        /// What ran, for people.
        command: String,
        /// Its exit status.
        exit_code: i32,
        /// Its `Error:` lines, escaped.
        lines: Vec<String>,
        /// Its best explaining stderr line, escaped.
        message: Option<String>,
    },
    /// The transport failed (a lost connection, a timeout): it may have
    /// run, in part or in full.
    Lost {
        /// What ran, for people.
        command: String,
        /// The transport failure.
        error: SiteError,
    },
}

/// What a step's verification decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The expected state holds.
    Done(Done),
    /// The item ends here.
    Ended(Box<Ending>),
}

/// A step that reached its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Done {
    /// The command that ran (`None`: the step sent none).
    pub(crate) command: Option<String>,
    /// What the user should know.
    pub(crate) warnings: Vec<ItemWarning>,
    /// The command may still be running on the site (its connection was
    /// lost or it timed out), although the state is reached: no further
    /// command is sent to the site.
    pub(crate) in_flight: bool,
}

impl Done {
    /// A done step whose command ended (or that sent none).
    ///
    /// # Arguments
    ///
    /// * `command` - What ran, if anything
    /// * `warnings` - What the user should know
    pub(crate) fn ended(command: Option<&str>, warnings: Vec<ItemWarning>) -> Verdict {
        Verdict::Done(Self {
            command: command.map(str::to_string),
            warnings,
            in_flight: false,
        })
    }
}

/// How an item ends before it is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ending {
    /// Blocked, failed or unknown.
    pub(crate) outcome: Outcome,
    /// The stable code.
    pub(crate) code: Code,
    /// Why, in words.
    pub(crate) message: String,
    /// Where it stopped, when a command was sent.
    pub(crate) failure: Option<StepFailure>,
    /// The command may still be running on the site: its connection was
    /// lost or it timed out (killing the local ssh does not stop the
    /// remote shell), so no further command is sent to the site.
    pub(crate) in_flight: bool,
}

impl Ending {
    /// An item that ends at a step that ran nothing.
    ///
    /// # Arguments
    ///
    /// * `outcome` - Blocked or failed ([`stop_outcome`])
    /// * `code` - The stable code
    /// * `message` - Why
    fn new(outcome: Outcome, code: Code, message: String) -> Self {
        Self {
            outcome,
            code,
            message,
            failure: None,
            in_flight: false,
        }
    }
}

impl Sent {
    /// What ran, for people.
    fn command(&self) -> &str {
        match self {
            Self::Ran { command, .. } | Self::Lost { command, .. } => command,
        }
    }

    /// Whether the command may still be running on the site.
    fn in_flight(&self) -> bool {
        matches!(self, Self::Lost { .. })
    }

    /// How it ended, as a message's first clause.
    fn summary(&self) -> String {
        match self {
            Self::Ran {
                command,
                exit_code,
                message,
                ..
            } => format!(
                "'{command}' exited {exit_code}{}",
                message
                    .as_ref()
                    .map(|m| format!(" ({m})"))
                    .unwrap_or_default()
            ),
            Self::Lost { error, .. } => {
                format!("{}; the command may still be running", error.message)
            }
        }
    }

    /// The warnings of a command that reached its state.
    fn warnings(self) -> Vec<ItemWarning> {
        match self {
            Self::Ran {
                command,
                exit_code,
                lines,
                message,
            } => complaint(command, exit_code, lines, message),
            Self::Lost { command, error } => vec![ItemWarning::ConnectionLost {
                command,
                code: error.code,
            }],
        }
    }

    /// The step failure of this command at `step`, with what was seen.
    ///
    /// # Arguments
    ///
    /// * `step` - The step's index
    /// * `observed` - What the re-read showed
    fn failure(&self, step: usize, observed: Option<Observed>) -> StepFailure {
        let (exit_code, stderr) = match self {
            Self::Ran {
                exit_code, message, ..
            } => (Some(*exit_code), message.clone()),
            Self::Lost { .. } => (None, None),
        };
        failure(step, self.command().into(), exit_code, stderr, observed)
    }
}

/// Decide a mutation's outcome from the command and the re-read (plan
/// §6.4, §9 rules 1 and 5): the state decides, never the exit code.
///
/// - the expected state → done (with a warning for a complaint or a lost
///   connection; in flight after a lost one: the site's later steps
///   stop), unless the re-read cannot confirm the step: it confirms it
///   when it no longer satisfies the precondition, or when the state it
///   shows is the expected one and the state found was not (a replace
///   that changed the version); otherwise (a reset, a replace over the
///   same file and version) a lost command is `unknown` and a complaint
///   (non-zero exit, `Error:` lines) `failed` (`wp_command_failed`);
/// - another state after a command that ran to its end → `failed`
///   (`wp_command_failed` for a non-zero exit, else
///   `verification_failed`);
/// - another state after a lost or timed-out command → `unknown`
///   (`outcome_unknown`), in flight: the remote command may still be
///   running and change the state later;
/// - a re-read that cannot tell ([`Observed::Undetermined`]) or failed →
///   `unknown` (`outcome_unknown`), never guessed.
///
/// # Arguments
///
/// * `step` - The step's index
/// * `sent` - What the command did
/// * `reread` - The plugin as the site shows it afterwards, or why it
///   could not be read
/// * `found` - What the precondition read showed before the command
/// * `before` - The state the step had to find (its precondition)
/// * `expect` - The state the step must leave
pub(crate) fn decide(
    step: usize,
    sent: Sent,
    reread: std::result::Result<Observed, SiteError>,
    found: &Observed,
    before: &Expect,
    expect: &Expect,
) -> Verdict {
    let observed = match reread {
        Ok(observed) if expect.holds(&observed) => {
            let confirms = confirms(&observed, found, before, expect);
            return reached(step, sent, (observed, found), confirms);
        }
        Ok(observed) => observed,
        Err(read) => {
            let text = format!(
                "{}, and re-reading the site failed: {}",
                sent.summary(),
                read.message
            );
            return unknown(step, &sent, text, None);
        }
    };
    let text = format!(
        "{}; the site shows {observed}, not {expect}",
        sent.summary()
    );
    match &sent {
        Sent::Ran { exit_code, .. } if !matches!(observed, Observed::Undetermined(_)) => {
            let code = if *exit_code == 0 {
                Code::VerificationFailed
            } else {
                Code::WpCommandFailed
            };
            ended(
                Outcome::Failed,
                code,
                text,
                sent.failure(step, Some(observed)),
            )
        }
        _ => unknown(step, &sent, text, Some(observed)),
    }
}

/// Whether a re-read that shows the expected state proves the step ran:
/// it no longer satisfies the precondition (an activation, a removal), or
/// the state found before the command was not the expected one (a replace
/// that changed the main file or version). Compares what was seen, not
/// only the predicates: a state the site already had proves nothing.
///
/// # Arguments
///
/// * `observed` - What the re-read showed (it satisfies `expect`)
/// * `found` - What the precondition read showed
/// * `before` - The step's precondition
/// * `expect` - The state the step must leave
pub(crate) fn confirms(
    observed: &Observed,
    found: &Observed,
    before: &Expect,
    expect: &Expect,
) -> bool {
    !before.holds(observed) || !expect.holds(found)
}

/// The verdict of a command whose re-read shows the expected state.
///
/// # Arguments
///
/// * `step` - The step's index
/// * `sent` - What the command did
/// * `seen` - What the re-read showed, and what the precondition read
///   showed before the command
/// * `confirms` - Whether the re-read proves the step ran ([`confirms`])
fn reached(step: usize, sent: Sent, seen: (Observed, &Observed), confirms: bool) -> Verdict {
    let (observed, found) = seen;
    if !confirms {
        let complained = match &sent {
            Sent::Ran {
                exit_code, lines, ..
            } => *exit_code != 0 || !lines.is_empty(),
            Sent::Lost { .. } => false,
        };
        // "As before" only when it is literally what was found.
        let unchanged = if observed == *found {
            "as before the command"
        } else {
            "a state the site already satisfied before the command"
        };
        let text = format!(
            "{}; the site shows {observed}, {unchanged}, which cannot confirm it",
            sent.summary()
        );
        if sent.in_flight() {
            return unknown(step, &sent, text, Some(observed));
        }
        if complained {
            let failure = sent.failure(step, Some(observed));
            return ended(Outcome::Failed, Code::WpCommandFailed, text, failure);
        }
    }
    Verdict::Done(Done {
        command: Some(sent.command().to_string()),
        in_flight: sent.in_flight(),
        warnings: sent.warnings(),
    })
}

/// The warning of a replace that reached its state although the site
/// already showed it before the command ([`ItemWarning::ReplaceUnconfirmed`],
/// plan §9): the same file and version, so the re-read cannot tell that
/// anything was replaced. `None` for any other step or state.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `found` - What the precondition read showed
/// * `expect` - The state the step must leave
pub(crate) fn unconfirmed_replace(
    action: &Action,
    found: &Observed,
    expect: &Expect,
) -> Option<ItemWarning> {
    let replace = matches!(
        action,
        Action::Install {
            mode: InstallMode::Replace,
            ..
        }
    );
    (replace && expect.holds(found)).then_some(ItemWarning::ReplaceUnconfirmed)
}

/// An `unknown` verdict (`outcome_unknown`), in flight when `sent` was
/// lost.
///
/// # Arguments
///
/// * `step` - The step's index
/// * `sent` - What the command did
/// * `message` - Why
/// * `observed` - What the re-read showed, if it read
fn unknown(step: usize, sent: &Sent, message: String, observed: Option<Observed>) -> Verdict {
    Verdict::Ended(Box::new(Ending {
        outcome: Outcome::Unknown,
        code: Code::OutcomeUnknown,
        message,
        failure: Some(sent.failure(step, observed)),
        in_flight: sent.in_flight(),
    }))
}

/// The warning for a command that reached its state but complained: a
/// non-zero exit or `Error:` lines (none otherwise).
///
/// # Arguments
///
/// * `command` - What ran
/// * `exit_code` - Its exit status
/// * `lines` - Its `Error:` lines
/// * `message` - Its best stderr line (shown when there is no `Error:` line)
fn complaint(
    command: String,
    exit_code: i32,
    lines: Vec<String>,
    message: Option<String>,
) -> Vec<ItemWarning> {
    if exit_code == 0 && lines.is_empty() {
        return Vec::new();
    }
    let lines = if lines.is_empty() {
        message.into_iter().collect()
    } else {
        lines
    };
    vec![ItemWarning::CommandComplained {
        command,
        exit_code,
        lines,
    }]
}

/// A [`Verdict::Ended`] with a step failure, the command no longer
/// running.
///
/// # Arguments
///
/// * `outcome` - How the item ends
/// * `code` - The stable code
/// * `message` - Why
/// * `failure` - Where it stopped
fn ended(outcome: Outcome, code: Code, message: String, failure: StepFailure) -> Verdict {
    Verdict::Ended(Box::new(Ending {
        outcome,
        code,
        message,
        failure: Some(failure),
        in_flight: false,
    }))
}

/// A [`StepFailure`].
///
/// # Arguments
///
/// * `step` - The step's index
/// * `command` - What ran
/// * `exit_code` - Its exit status, when it ran to its end
/// * `stderr` - Its best stderr line
/// * `observed` - What the re-read showed
fn failure(
    step: usize,
    command: String,
    exit_code: Option<i32>,
    stderr: Option<String>,
    observed: Option<Observed>,
) -> StepFailure {
    StepFailure {
        step,
        command,
        exit_code,
        stderr,
        observed,
    }
}

/// Decide a boot check's outcome (plan §6.4 `Boots`): any verdict but
/// [`BootCheck::Boots`] is `health_check_failed`; a check that did not run
/// to its end is `unknown` (the plugin is active, whether WordPress boots
/// is not known).
///
/// # Arguments
///
/// * `step` - The step's index
/// * `check` - The boot check's verdict, or why it did not complete
pub(crate) fn boot_verdict(
    step: usize,
    check: std::result::Result<BootCheck, SiteError>,
) -> Verdict {
    match check {
        Ok(BootCheck::Boots {
            notices,
            siteurl_changed,
        }) => {
            let mut warnings = Vec::new();
            if !notices.is_empty() {
                warnings.push(ItemWarning::BootNotices {
                    lines: notices.lines().to_vec(),
                });
            }
            if let Some(url) = siteurl_changed {
                warnings.push(ItemWarning::SiteUrlChanged { url });
            }
            Done::ended(Some(BOOT_CHECK), warnings)
        }
        Ok(BootCheck::Fails { exit_code, message }) => ended(
            Outcome::Failed,
            Code::HealthCheckFailed,
            format!(
                "WordPress does not boot with the plugin active: exit {exit_code}{}",
                message
                    .as_ref()
                    .map(|m| format!(" ({m})"))
                    .unwrap_or_default()
            ),
            failure(step, BOOT_CHECK.into(), Some(exit_code), message, None),
        ),
        Ok(BootCheck::NoBoot { defect }) => ended(
            Outcome::Failed,
            Code::HealthCheckFailed,
            format!("WordPress did not finish booting with the plugin active: it {defect}"),
            failure(step, BOOT_CHECK.into(), Some(0), None, None),
        ),
        // It loads every plugin and may still be running: in flight.
        Err(error) => Verdict::Ended(Box::new(Ending {
            outcome: Outcome::Unknown,
            code: Code::OutcomeUnknown,
            message: format!(
                "the boot check did not complete and may still be running: {}",
                error.message
            ),
            failure: Some(failure(step, BOOT_CHECK.into(), None, None, None)),
            in_flight: true,
        })),
    }
}

/// Why `step` must not run because a guard did not end done (plan §6.3: a
/// failed pass-1 deactivation of a family member blocks the pass-2 steps
/// that run an uninstall routine), as the guard's code and a message.
///
/// # Arguments
///
/// * `step` - The step
/// * `plan` - The site's plan (the guards' slugs)
/// * `ends` - How earlier steps ended (`None`: not reached)
pub(crate) fn guard_block(
    step: &Step,
    plan: &SitePlan,
    ends: &[Option<StepEnd>],
) -> Option<(Code, String)> {
    step.guards.iter().find_map(|&guard| {
        let code = match ends.get(guard).copied().flatten() {
            Some(StepEnd::Done) => return None,
            Some(StepEnd::NotDone(code)) => code,
            // Guards are earlier steps; one never reached is not done.
            None => Code::Undetermined,
        };
        let sibling = plan
            .steps
            .get(guard)
            .map_or("a family member".to_string(), |s| {
                format!("'{}'", s.action.slug())
            });
        Some((
            code,
            format!(
                "{sibling} was not deactivated ({code}), and this step runs an uninstall \
                 routine that assumed it inactive"
            ),
        ))
    })
}

/// The command a verdict left running on the site, if any (plan §6.1 item
/// 7: a lost or timed-out command may still run remotely).
///
/// # Arguments
///
/// * `verdict` - A step's verdict
pub(crate) fn in_flight_command(verdict: &Verdict) -> Option<String> {
    match verdict {
        Verdict::Done(Done {
            command: Some(command),
            in_flight: true,
            ..
        }) => Some(format!("'{command}'")),
        Verdict::Ended(ending) if ending.in_flight => Some(
            ending
                .failure
                .as_ref()
                .map_or_else(|| "a command".into(), |f| format!("'{}'", f.command)),
        ),
        _ => None,
    }
}

/// How an item ends when a command that may still be running on its site
/// stops every later step: [`stop_outcome`] (`blocked` when none of its
/// steps ran, else `failed`) with `outcome_unknown`.
///
/// # Arguments
///
/// * `command` - The command still running, as [`in_flight_command`] says
/// * `started` - Whether a step of the item ran
pub(crate) fn halted(command: &str, started: bool) -> Ending {
    let what = if started { "stopped" } else { "not attempted" };
    Ending::new(
        stop_outcome(started),
        Code::OutcomeUnknown,
        format!(
            "{what}: {command} may still be running on the site, so no more commands were \
             sent to it"
        ),
    )
}

/// How an item ends when the site lock is no longer this run's (or a
/// refresh could not confirm it): [`stop_outcome`] with `site_locked`.
///
/// # Arguments
///
/// * `reason` - Why, as [`Heartbeat::beat`] says
/// * `started` - Whether a step of the item ran
pub(crate) fn lock_lost(reason: &str, started: bool) -> Ending {
    let what = if started { "stopped" } else { "not attempted" };
    Ending::new(
        stop_outcome(started),
        Code::SiteLocked,
        format!("{what}: {reason}, so nothing more was changed on the site"),
    )
}

/// Keeps the site lock while a site's plan runs (plan §6.13): called
/// when each step starts, between the two reads of an observation that
/// needs `REGULAR_PLUGINS`, before its command and before the command's
/// verifying re-read.
pub(crate) trait Heartbeat: Sync {
    /// Confirm the lock is still this run's, refreshing it when due.
    ///
    /// # Returns
    ///
    /// `Err` with why the lock is not (or cannot be confirmed as) this
    /// run's: nothing more may be changed under it.
    fn beat(&self) -> BoxFuture<'_, std::result::Result<(), String>>;
}

/// Whether `error` proves a command was never sent, so nothing ran and
/// nothing is in flight: the session refused it before any transport call
/// (no WordPress user, an invalid command). Anything after the call
/// started is not proof (plan §6.1 item 2): a missing nonce line
/// (`ScriptNotRun`) may be a login shell that ate it while the script
/// ran, and a timeout before the nonce was seen does not prove the script
/// never starts; those take the in-flight path.
///
/// # Arguments
///
/// * `error` - The command's error
pub(crate) fn not_sent(error: &Error) -> bool {
    matches!(
        error,
        Error::WpUserMissing { .. } | Error::InvalidInput { .. }
    )
}

/// How an item that stops before a step ends (a guard, a halt, drift, a
/// failed read, a command not sent): `blocked` when none of its steps ran
/// yet (not attempted), else `failed` (attempted, not complete; its
/// [`ItemReport::steps_done`] say what changed).
///
/// # Arguments
///
/// * `started` - Whether a step of the item ran
pub(crate) fn stop_outcome(started: bool) -> Outcome {
    if started {
        Outcome::Failed
    } else {
        Outcome::Blocked
    }
}

/// The items `DISALLOW_FILE_MODS` blocks at apply time (plan §6.7): every
/// item with a file-changing step ([`Action::changes_files`]: install,
/// uninstall, reset, delete) when the fresh probe found the constant and
/// `--allow-file-mods` was not given. The planner gated on the plan's
/// probe; the constant may have been set since.
///
/// # Arguments
///
/// * `plan` - The site's plan
/// * `disallowed` - The fresh probe found `DISALLOW_FILE_MODS`
/// * `allowed` - `--allow-file-mods`
///
/// # Returns
///
/// The items' indices, ascending, each once.
pub(crate) fn file_mods_blocked(plan: &SitePlan, disallowed: bool, allowed: bool) -> Vec<usize> {
    if !disallowed || allowed {
        return Vec::new();
    }
    let mut items: Vec<usize> = plan
        .steps
        .iter()
        .filter(|step| step.action.changes_files())
        .map(|step| step.item)
        .collect();
    items.sort_unstable();
    items.dedup();
    items
}

/// Why a step stopped before its command was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Halt {
    /// Its item stops with this code and message ([`stop_outcome`]).
    Stop(Code, String),
    /// The site lock is no longer this run's ([`lock_lost`]).
    LockLost(String),
}

/// A `SUBSITE_ACTIVATIONS` read made with a subsite's `--url`: the site
/// WordPress loaded for that URL, and what the read shows for the step's
/// subsite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Routed {
    /// `get_current_blog_id()` under that `--url`.
    pub(crate) current: NonZeroU64,
    /// The plugin on the step's subsite.
    pub(crate) observed: Observed,
}

/// What a read made with `subsite`'s `--url` shows, when that URL loaded
/// `subsite` itself. WordPress routes a URL by its domain and path, and
/// one that matches no site (an unknown subdirectory) loads the main site
/// instead, so a command sent with it would act there.
///
/// # Arguments
///
/// * `subsite` - The step's subsite
/// * `read` - The read
///
/// # Errors
///
/// Why the URL cannot target the subsite: it loaded another site.
pub(crate) fn routed(subsite: &SubsiteRef, read: Routed) -> std::result::Result<Observed, String> {
    if read.current == subsite.id {
        return Ok(read.observed);
    }
    Err(format!(
        "--url={} loads site {}, not site {}: WordPress routes that URL to another site",
        subsite.url, read.current, subsite.id
    ))
}

/// Why a removal must not run (plan D14): the sites of `network` whose
/// own activations name the plugin (main file `file`), which no pass-1
/// step deactivated (each verified one left it inactive there), so they
/// activated it since the plan. `None` when no site has.
///
/// # Arguments
///
/// * `network` - A fresh `SUBSITE_ACTIVATIONS` read
/// * `slug` - The plugin
/// * `file` - Its main file
pub(crate) fn network_drift(
    network: &crate::wp::SubsiteActivations,
    slug: &Slug,
    file: &str,
) -> Option<String> {
    let (sites, own) = own_activations(network, file)?;
    Some(format!(
        "the site changed since the plan: {sites} of the network activated '{slug}' on {own} \
         own, so nothing was removed"
    ))
}

/// Why a network activation must not run (plan §6.9, §6.11): a sibling the
/// plan switched off is active again, on this site (`here`, as its last
/// `plugin list` shows it) or in some site's own activations in `network`
/// (the plan's switch steps left it inactive on every site they named, so
/// it was activated since). `None` when no sibling is.
///
/// # Arguments
///
/// * `network` - A fresh `SUBSITE_ACTIVATIONS` read
/// * `plugin` - The plugin to be activated network-wide
/// * `siblings` - Each switched sibling, and its main file (`None`: not
///   installed) and status on this site
pub(crate) fn sibling_drift(
    network: &crate::wp::SubsiteActivations,
    plugin: &Slug,
    siblings: &[(Slug, SiblingHere)],
) -> Option<String> {
    siblings.iter().find_map(|(sibling, here)| {
        let changed = match here {
            SiblingHere::Absent => return None,
            SiblingHere::Active(status) => format!("this site shows '{sibling}' {status}"),
            SiblingHere::Inactive(file) => {
                let (sites, own) = own_activations(network, file)?;
                format!("{sites} of the network activated '{sibling}' on {own} own")
            }
        };
        Some(format!(
            "the site changed since the plan: {changed}, so '{plugin}' was not activated \
             network-wide"
        ))
    })
}

/// A switched sibling on this site, as the last read shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SiblingHere {
    /// Not installed (active nowhere).
    Absent,
    /// Installed and inactive here: its main file.
    Inactive(String),
    /// Active here (`active` or `active-network`).
    Active(PluginStatus),
}

/// The sites of `network` whose own activations name `file`: `site 2` or
/// `sites 2, 3`, and `its` or `their`. `None` when none does.
///
/// # Arguments
///
/// * `network` - A `SUBSITE_ACTIVATIONS` read
/// * `file` - The plugin's main file
fn own_activations(
    network: &crate::wp::SubsiteActivations,
    file: &str,
) -> Option<(String, &'static str)> {
    let ids: Vec<String> = network
        .sites()
        .iter()
        .filter(|site| site.is_active(file))
        .map(|site| site.id().to_string())
        .collect();
    match ids.len() {
        0 => None,
        1 => Some((format!("site {}", ids.join(", ")), "its")),
        _ => Some((format!("sites {}", ids.join(", ")), "their")),
    }
}

/// The siblings `plan`'s item `item` switches off (its `switch` notes).
///
/// # Arguments
///
/// * `plan` - The site's plan
/// * `item` - The item's index
pub(crate) fn switched_siblings(plan: &SitePlan, item: usize) -> Vec<Slug> {
    plan.items
        .get(item)
        .map(|item| {
            item.notes
                .iter()
                .filter_map(|note| match note {
                    PlanNote::Switch { sibling, .. } => Some(sibling.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A switched sibling as `observed` here, for [`sibling_drift`].
///
/// # Arguments
///
/// * `plugin` - The plugin to be activated network-wide
/// * `sibling` - The sibling
/// * `observed` - What the last read shows for it
///
/// # Errors
///
/// `undetermined` when the read cannot tell (never guessed).
pub(crate) fn sibling_here(
    plugin: &Slug,
    sibling: &Slug,
    observed: Observed,
) -> std::result::Result<SiblingHere, (Code, String)> {
    match observed {
        Observed::Absent => Ok(SiblingHere::Absent),
        Observed::Installed { status, file, .. } => Ok(match ActivationScope::of(&status) {
            Some(_) => SiblingHere::Active(status),
            None => SiblingHere::Inactive(file),
        }),
        other => Err((
            Code::Undetermined,
            format!(
                "whether sibling '{sibling}' is active cannot be told ({other}), so '{plugin}' \
                 was not activated network-wide"
            ),
        )),
    }
}

/// An item while its site's plan runs.
#[derive(Debug, Default)]
struct ItemRun {
    /// Whether one of its steps ran.
    started: bool,
    /// How it ended, if it did before its last step.
    ending: Option<Ending>,
    /// Siblings its switch steps turned off.
    switched: Vec<Slug>,
    /// Its command steps that ran and were verified.
    done: Vec<StepDone>,
    /// What the user should know.
    warnings: Vec<ItemWarning>,
    /// Its last ownership step's report.
    ownership: Option<OwnershipReport>,
}

/// The site's plugins as last read: `plugin list`, and `REGULAR_PLUGINS`
/// once a plugin needed it (shadowed or unreadable in the list).
struct Snapshot {
    /// `plugin list`.
    list: SitePlugins,
    /// `REGULAR_PLUGINS`, read on demand.
    regular: Option<SitePlugins>,
}

impl Snapshot {
    /// Whether `slug` needs the regular read to be seen.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    fn needs_regular(&self, slug: &Slug) -> bool {
        self.regular.is_none()
            && matches!(
                self.list.list().find(slug),
                crate::wp::Lookup::Shadowed { .. } | crate::wp::Lookup::Unreadable { .. }
            )
    }

    /// What the reads show for `slug`.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    fn observe(&self, slug: &Slug) -> Observed {
        let lookup = self.list.list().find(slug);
        match (&lookup, &self.regular) {
            (
                crate::wp::Lookup::Shadowed { .. } | crate::wp::Lookup::Unreadable { .. },
                Some(regular),
            ) => Observed::of(&regular.list().find_regular(slug)),
            _ => Observed::of(&lookup),
        }
    }

    /// `slug` resolved for a command, in whichever read names it uniquely.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    fn target(&self, slug: &Slug) -> Option<SiteTarget<'_>> {
        self.list
            .resolve(slug)
            .or_else(|| self.regular.as_ref().and_then(|r| r.resolve(slug)))
    }
}

/// What running one site's plan did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Executed {
    /// Each item's report.
    pub(crate) report: SiteReport,
    /// The command that may still be running on the site (a lost or
    /// timed-out one, or one whose start was not seen), quoted, as
    /// [`in_flight_command`] says: nothing more may be sent to the site in
    /// this run (plan §6.4 Always-run).
    pub(crate) in_flight: Option<String>,
    /// Why the site lock stopped the site's remaining items, if it did
    /// ([`lock_lost`]).
    pub(crate) lock_lost: Option<String>,
}

impl Heartbeat for Executor<'_, '_> {
    /// [`Executor::beat`]: the loss is recorded for the rest of the site.
    fn beat(&self) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { Executor::beat(self).await.map_or(Ok(()), Err) })
    }
}

/// Runs one site's plan through its session.
pub(crate) struct Executor<'a, 't> {
    /// The probed site.
    session: &'a Session<'t>,
    /// Its plan.
    plan: &'a SitePlan,
    /// The batch's sources (install packages).
    sources: &'a [PlannedSource],
    /// Receives the events.
    reporter: &'a dyn SiteReporter,
    /// Runs and reports the commands.
    commands: SiteCommands<'a>,
    /// When reads are tried again.
    retries: Retries,
    /// Keeps the site lock (`None`: no lock, the executor's own tests).
    heartbeat: Option<&'a dyn Heartbeat>,
    /// Why the site lock is no longer this run's, once it is not.
    lost: Mutex<Option<String>>,
    /// The site's `ownership` policy.
    policy: OwnershipPolicy,
    /// Where an install's packages are staged, or why they cannot be
    /// (`None`: not given, so installs are blocked).
    staging: Option<std::result::Result<StagingSite, SiteError>>,
    /// The packages staged for this run's install steps.
    uploads: Mutex<Uploads>,
    /// `--allow-file-mods` ([`BatchPlan::options`](crate::ops::plan::BatchPlan::options)).
    allow_file_mods: bool,
}

impl<'a, 't> Executor<'a, 't> {
    /// An executor of `plan` on `session`'s site.
    ///
    /// # Arguments
    ///
    /// * `session` - The probed site
    /// * `plan` - Its plan
    /// * `sources` - The batch's sources ([`BatchPlan::sources`](crate::ops::plan::BatchPlan::sources))
    /// * `reporter` - Receives the events
    /// * `retries` - When reads are tried again ([`Retries::READS`])
    pub(crate) fn new(
        session: &'a Session<'t>,
        plan: &'a SitePlan,
        sources: &'a [PlannedSource],
        reporter: &'a dyn SiteReporter,
        retries: Retries,
    ) -> Self {
        Self {
            session,
            plan,
            sources,
            reporter,
            commands: SiteCommands::new(reporter, plan.site.clone()),
            retries,
            heartbeat: None,
            lost: Mutex::new(None),
            policy: OwnershipPolicy::default(),
            staging: None,
            uploads: Mutex::new(Uploads::default()),
            allow_file_mods: false,
        }
    }

    /// The same executor, changing plugin files on a site that sets
    /// `DISALLOW_FILE_MODS` when `allowed` (`--allow-file-mods`, the
    /// plan's [`PlanOptions`](crate::ops::model::PlanOptions); default
    /// not).
    ///
    /// # Arguments
    ///
    /// * `allowed` - Whether file changes are allowed anyway
    #[must_use = "the builder returns the changed value"]
    pub(crate) fn with_file_mods(mut self, allowed: bool) -> Self {
        self.allow_file_mods = allowed;
        self
    }

    /// The same executor, keeping the site lock through `heartbeat`
    /// ([`Heartbeat`] says when).
    ///
    /// # Arguments
    ///
    /// * `heartbeat` - The held lock
    #[must_use = "the builder returns the changed value"]
    pub(crate) fn with_heartbeat(mut self, heartbeat: &'a dyn Heartbeat) -> Self {
        self.heartbeat = Some(heartbeat);
        self
    }

    /// The same executor, its ownership steps run as `policy` allows
    /// (default [`OwnershipPolicy::Mirror`]).
    ///
    /// # Arguments
    ///
    /// * `policy` - The site's `ownership`
    #[must_use = "the builder returns the changed value"]
    pub(crate) fn with_ownership(mut self, policy: OwnershipPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The same executor, staging install packages as `site` says (plan
    /// §6.6), or blocking installs with its error.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's staging settings ([`StagingSite::new`]), or
    ///   why it has none
    #[must_use = "the builder returns the changed value"]
    pub(crate) fn with_staging(
        mut self,
        site: std::result::Result<StagingSite, SiteError>,
    ) -> Self {
        self.staging = Some(site);
        self
    }

    /// Run every step and report each item (tests: the manager uses
    /// [`Executor::execute`]).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn run(&self) -> SiteReport {
        self.execute().await.report
    }

    /// Run every step: each item's report, and the command left running
    /// on the site, if any ([`Executed::in_flight`]). An install stages
    /// its packages first and removes them last (or leaves them after an
    /// in-flight command), whatever the steps did.
    pub(crate) async fn execute(&self) -> Executed {
        let mut items: Vec<ItemRun> = self.plan.items.iter().map(|_| ItemRun::default()).collect();
        self.block_file_mods(&mut items);
        let acting = |item: usize| items.get(item).is_some_and(|run| run.ending.is_none());
        let wanted = install::sources_to_stage(self.plan, acting);
        if wanted.is_empty() {
            return self.run_steps(items, Uploads::default()).await;
        }
        let recorder = self
            .commands
            .recording(self.session.transport(), install::CREATE);
        let stage = Stage {
            recorder: &recorder,
            site: self.staging.clone().unwrap_or_else(|| {
                Err(SiteError::new(
                    Code::InvalidInput,
                    "no staging directory is configured for this run",
                ))
            }),
            sources: self.sources,
            wanted,
            heartbeat: Some(self),
            reporter: self.reporter,
            site_id: &self.plan.site,
        };
        let (mut executed, warnings) =
            install::with_staging(stage, |uploads| self.run_steps(items, uploads)).await;
        self.warn_staging(&mut executed.report, warnings);
        executed
    }

    /// Report each staging finding as an event and in the site's report.
    ///
    /// # Arguments
    ///
    /// * `report` - The site's report
    /// * `warnings` - The findings
    fn warn_staging(&self, report: &mut SiteReport, warnings: Vec<StagingWarning>) {
        for warning in warnings {
            self.reporter.report(&SiteEvent::SiteWarning {
                site: self.plan.site.clone(),
                message: warning.to_string(),
            });
            report.warnings.push(SiteWarning::Staging(warning));
        }
    }

    /// Run every step with `uploads` staged.
    ///
    /// # Arguments
    ///
    /// * `items` - The items' runs (some already blocked)
    /// * `uploads` - The install packages on the server
    async fn run_steps(&self, mut items: Vec<ItemRun>, uploads: Uploads) -> Executed {
        self.block_unstaged(&mut items, &uploads);
        *self.uploads.lock().unwrap_or_else(PoisonError::into_inner) = uploads;
        let mut ends: Vec<Option<StepEnd>> = vec![None; self.plan.steps.len()];
        let mut snapshot: Option<Snapshot> = None;
        let mut files_changed = false;
        // The command that may still be running on the site, once one is.
        let mut in_flight: Option<String> = None;
        for (index, step) in self.plan.steps.iter().enumerate() {
            let Some(item) = items.get_mut(step.item) else {
                continue;
            };
            if item.ending.is_none()
                && let Some(command) = &in_flight
            {
                item.ending = Some(halted(command, item.started));
            }
            if item.ending.is_none()
                && let Some(reason) = self.beat().await
            {
                item.ending = Some(lock_lost(&reason, item.started));
            }
            if let Some(ending) = &item.ending {
                ends[index] = Some(StepEnd::NotDone(ending.code));
                continue;
            }
            let verdict = self
                .step(
                    index,
                    step,
                    &ends,
                    &mut snapshot,
                    &mut files_changed,
                    (item.started, &mut item.ownership),
                )
                .await;
            item.started |= verdict.1;
            in_flight = in_flight.or_else(|| in_flight_command(&verdict.0));
            ends[index] = Some(Self::record(item, index, step, verdict.0));
        }
        let report = SiteReport {
            site: self.plan.site.clone(),
            error: None,
            items: self
                .plan
                .items
                .iter()
                .zip(items)
                .map(|(planned, run)| item_report(planned, run))
                .collect(),
            files_changed,
            warnings: Vec::new(),
            // `apply_site` names the probe's user.
            wp_user: None,
        };
        let lock_lost = self
            .lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Executed {
            report,
            in_flight,
            lock_lost,
        }
    }

    /// Keep the site lock, if there is one; once it is lost, nothing more
    /// is sent for it and the first reason is kept.
    ///
    /// # Returns
    ///
    /// Why it is no longer this run's, if it is not.
    async fn beat(&self) -> Option<String> {
        if let Some(reason) = self
            .lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Some(reason);
        }
        let reason = self.heartbeat?.beat().await.err()?;
        *self.lost.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason.clone());
        Some(reason)
    }

    /// Items that change plugin files on a site whose fresh probe found
    /// `DISALLOW_FILE_MODS` without `--allow-file-mods` ([`file_mods_blocked`]):
    /// `blocked` (`file_mods_disallowed`) before anything is staged or run.
    ///
    /// # Arguments
    ///
    /// * `items` - The items' runs
    fn block_file_mods(&self, items: &mut [ItemRun]) {
        let disallowed = self.session.probe().facts.disallow_file_mods;
        for index in file_mods_blocked(self.plan, disallowed, self.allow_file_mods) {
            if let Some(item) = items.get_mut(index) {
                item.ending = Some(Ending::new(
                    Outcome::Blocked,
                    Code::FileModsDisallowed,
                    "the site sets DISALLOW_FILE_MODS (found when applying), and this item \
                     changes plugin files"
                        .into(),
                ));
            }
        }
    }

    /// Items whose package could not be staged: `blocked` with the
    /// staging code before any of their steps runs (a reinstall's
    /// deactivation and uninstall included); an item already ended keeps
    /// its ending.
    ///
    /// # Arguments
    ///
    /// * `items` - The items' runs
    /// * `uploads` - What staging left
    fn block_unstaged(&self, items: &mut [ItemRun], uploads: &Uploads) {
        for (index, item) in items.iter_mut().enumerate() {
            let sources = self
                .plan
                .steps
                .iter()
                .filter(|step| step.item == index)
                .filter_map(|step| match step.action {
                    Action::Install { source, .. } => Some(source),
                    _ => None,
                });
            if item.ending.is_some() {
                continue;
            }
            if let Some(why) = uploads.unstaged_of(sources) {
                let ending = Ending::new(Outcome::Blocked, why.code, why.message.clone());
                item.ending = Some(ending);
            }
        }
    }

    /// Record a step's verdict on its item.
    ///
    /// # Arguments
    ///
    /// * `item` - The item's run
    /// * `index` - The step's index
    /// * `step` - The step
    /// * `verdict` - What its verification decided
    fn record(item: &mut ItemRun, index: usize, step: &Step, verdict: Verdict) -> StepEnd {
        match verdict {
            Verdict::Done(done) => {
                item.warnings.extend(done.warnings);
                if let Some(command) = done.command {
                    item.done.push(StepDone {
                        step: index,
                        command,
                    });
                }
                if let Action::Deactivate {
                    slug,
                    cause: Cause::Switch,
                    ..
                }
                | Action::DeactivateSubsite {
                    slug,
                    cause: Cause::Switch,
                    ..
                } = &step.action
                    && !item.switched.contains(slug)
                {
                    item.switched.push(slug.clone());
                }
                StepEnd::Done
            }
            Verdict::Ended(ending) => {
                let code = ending.code;
                item.ending = Some(*ending);
                StepEnd::NotDone(code)
            }
        }
    }

    /// Run one step: guards, precondition, command, verification.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index
    /// * `step` - The step
    /// * `ends` - How earlier steps ended
    /// * `snapshot` - The last read (`None`: read before the step)
    /// * `files_changed` - Set when a file-changing command is sent
    /// * `item` - Whether a step of the item ran, and where an ownership
    ///   step's report goes
    ///
    /// # Returns
    ///
    /// The verdict, and whether this step ran a command.
    async fn step(
        &self,
        index: usize,
        step: &Step,
        ends: &[Option<StepEnd>],
        snapshot: &mut Option<Snapshot>,
        files_changed: &mut bool,
        item: (bool, &mut Option<OwnershipReport>),
    ) -> (Verdict, bool) {
        let (started, ownership) = item;
        let end = |outcome, code, message| {
            (
                Verdict::Ended(Box::new(Ending::new(outcome, code, message))),
                false,
            )
        };
        let stop = |code, message| end(stop_outcome(started), code, message);
        if let Some((code, message)) = guard_block(step, self.plan, ends) {
            return stop(code, message);
        }
        let slug = step.action.slug();
        let observed = match self.observe(snapshot, slug).await {
            Ok(observed) => observed,
            Err(error) => {
                return stop(
                    error.code,
                    format!("the site could not be read: {}", error.message),
                );
            }
        };
        let before = expect_before(&step.action, step.verify);
        if !before.holds(&observed) {
            return stop(
                Code::StateDrifted,
                format!("the site changed since the plan: it shows {observed}, not {before}"),
            );
        }
        if let Err((code, message)) = self.network_clear(&step.action, snapshot.as_ref()).await {
            return stop(code, message);
        }
        if let Err((code, message)) = self.siblings_clear(step, snapshot).await {
            return stop(code, message);
        }
        // The pre-read may have taken a while: keep the lock right before
        // the command.
        if let Some(reason) = self.beat().await {
            return (Verdict::Ended(Box::new(lock_lost(&reason, started))), false);
        }
        self.reporter.report(&SiteEvent::SiteStep {
            site: self.plan.site.clone(),
            step: describe(&step.action),
        });
        match &step.action {
            Action::HealthCheck { .. } => {
                // A request with every plugin loaded may change them, so a
                // check whose start was not seen is in flight like a
                // mutation (`boot_verdict`); only a refusal is not sent.
                *snapshot = None;
                match self.boot().await {
                    Err(error) if not_sent(&error) => stop(error.code(), error.to_string()),
                    check => {
                        let check = check.map_err(|error| SiteError::from(&error));
                        (boot_verdict(index, check), true)
                    }
                }
            }
            Action::Own { check, repair, .. } => {
                let Some(allowed) = Allowed::of(self.policy, *repair) else {
                    // `off`: said only when ownership was what was asked.
                    let warnings = if step.phase == Phase::Ownership {
                        vec![ItemWarning::OwnershipNotChecked]
                    } else {
                        Vec::new()
                    };
                    return (Done::ended(None, warnings), false);
                };
                let request = match self.own_request(slug, *check, allowed, snapshot.as_ref()) {
                    Ok(request) => request,
                    Err((code, message)) => return stop(code, message),
                };
                let end = Ownership::new(self.session, &self.commands, self.retries)
                    .with_heartbeat(self)
                    .run(&request)
                    .await;
                let place = OwnPlace {
                    step: index,
                    started,
                    before_removal: step.phase == Phase::Remove,
                };
                own_verdict(place, end, allowed, ownership)
            }
            Action::DeactivateSubsite { subsite, .. } => {
                match self
                    .deactivate_subsite(index, step, subsite, snapshot)
                    .await
                {
                    Ok(done) => (done, true),
                    Err(Halt::Stop(code, message)) => stop(code, message),
                    Err(Halt::LockLost(reason)) => {
                        (Verdict::Ended(Box::new(lock_lost(&reason, started))), false)
                    }
                }
            }
            action => match self
                .mutate(index, step, (action, &observed), snapshot, files_changed)
                .await
            {
                Ok(done) => (done, true),
                Err((code, message)) => stop(code, message),
            },
        }
    }

    /// The ownership step of `slug` as last read: its folder (or file)
    /// under the probe's plugins directory.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    /// * `check` - Which check
    /// * `allowed` - What the policy allows
    /// * `snapshot` - The last read (the precondition read it)
    ///
    /// # Errors
    ///
    /// The code and message when the plugin cannot be named (nothing ran).
    fn own_request<'s>(
        &self,
        slug: &'s Slug,
        check: OwnCheck,
        allowed: Allowed,
        snapshot: Option<&Snapshot>,
    ) -> std::result::Result<OwnRequest<'s>, (Code, String)> {
        let unnamed = || (Code::Undetermined, format!("'{slug}' cannot be named"));
        let target = snapshot.and_then(|s| s.target(slug)).ok_or_else(unnamed)?;
        let row = self.session.target(&target).map_err(|_| unnamed())?.row();
        let entry = entry_of(&self.session.probe().plugins_dir.path, row)
            .map_err(|error| (error.code(), error.to_string()))?;
        Ok(OwnRequest {
            slug,
            entry,
            full: check == OwnCheck::Full,
            allowed,
        })
    }

    /// Run a lifecycle command and verify it.
    ///
    /// # Arguments
    ///
    /// * `index` - The step's index
    /// * `step` - The step
    /// * `act` - Its action (a lifecycle command or an install), and what
    ///   the precondition read found
    /// * `snapshot` - The last read; replaced by the verifying read
    /// * `files_changed` - Set when a file-changing command is sent
    ///
    /// # Errors
    ///
    /// The code and message of a command that was not sent (nothing ran).
    async fn mutate(
        &self,
        index: usize,
        step: &Step,
        act: (&Action, &Observed),
        snapshot: &mut Option<Snapshot>,
        files_changed: &mut bool,
    ) -> std::result::Result<Verdict, (Code, String)> {
        let (action, found) = act;
        let Some(expect) = expect_after(step.verify, self.package(action)) else {
            return Err((Code::InvalidInput, "this step cannot be run".into()));
        };
        let slug = action.slug();
        let (command, result) = self.send(action, snapshot.as_ref()).await?;
        let sent = self.sent(command, result)?;
        *files_changed |= action.changes_files();
        *snapshot = None;
        // Keep the lock after a long command; a loss stops the later steps,
        // but this one is still verified (the command ran).
        self.beat().await;
        let reread = self.observe(snapshot, slug).await;
        let before = expect_before(action, step.verify);
        let mut verdict = decide(index, sent, reread, found, &before, &expect);
        if let Verdict::Done(done) = &mut verdict {
            done.warnings
                .extend(unconfirmed_replace(action, found, &expect));
        }
        Ok(verdict)
    }

    /// Send `action`'s command: an install of its staged package, or a
    /// lifecycle command on the plugin as `snapshot` names it.
    ///
    /// # Arguments
    ///
    /// * `action` - The step's action
    /// * `snapshot` - The last read (the precondition read it)
    ///
    /// # Returns
    ///
    /// What ran, for people, and its result.
    ///
    /// # Errors
    ///
    /// The code and message when nothing could be sent (nothing ran).
    async fn send(
        &self,
        action: &Action,
        snapshot: Option<&Snapshot>,
    ) -> std::result::Result<(String, crate::Result<crate::session::CommandRun>), (Code, String)>
    {
        let slug = action.slug();
        if let Action::Install { source, mode, .. } = action {
            let staged = self.staged(*source).ok_or_else(|| {
                let message = format!("the package of '{slug}' was not staged");
                (Code::InvalidInput, message)
            })?;
            let label = crate::ops::events::install_label(&staged.zip, *mode);
            let timeout = install::install_timeout(self.session.timeout());
            let result = self
                .commands
                .install(self.session, &staged.zip, *mode, timeout)
                .await;
            return Ok((label, result));
        }
        let Some(op) = target_op(action) else {
            return Err((Code::InvalidInput, "this step cannot be run".into()));
        };
        let Some(target) = snapshot.and_then(|s| s.target(slug)) else {
            return Err((
                Code::Undetermined,
                format!("'{slug}' cannot be named in a command"),
            ));
        };
        let result = self.commands.run_on(self.session, &target, op).await;
        Ok((target_label(op, slug), result))
    }

    /// The staged package of `source`, if staging put it on the server.
    ///
    /// # Arguments
    ///
    /// * `source` - An install's source
    fn staged(&self, source: usize) -> Option<StagedPackage> {
        self.uploads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .staged(source)
            .cloned()
    }

    /// Deactivate the plugin on another site of the network and verify it
    /// there (plan §6.11). Before the command, a `SUBSITE_ACTIVATIONS` read
    /// run with the subsite's `--url` must have loaded that very site
    /// (WordPress routes an unknown path to the main site: else
    /// `undetermined`, [`routed`]) and show the plugin active there (else
    /// `state_drifted`); the lock is kept after that read and after the
    /// command (as in [`Self::mutate`]); the command's outcome follows
    /// [`decide`] on the same read made again.
    ///
    /// # Arguments
    ///
    /// * `index` - The step's index
    /// * `step` - The step
    /// * `subsite` - The other site
    /// * `snapshot` - The last read (it names the plugin); dropped after
    ///   the command
    ///
    /// # Errors
    ///
    /// Why nothing was sent: the plugin cannot be named, the precondition
    /// read failed, was routed elsewhere or does not hold, the lock was
    /// lost, or the session refused the command.
    async fn deactivate_subsite(
        &self,
        index: usize,
        step: &Step,
        subsite: &SubsiteRef,
        snapshot: &mut Option<Snapshot>,
    ) -> std::result::Result<Verdict, Halt> {
        let slug = step.action.slug();
        let op = TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::Load);
        let (Some(before), Some(expect)) = (
            subsite_before(&step.action),
            expect_after(step.verify, None),
        ) else {
            return Err(Halt::Stop(
                Code::InvalidInput,
                "this step cannot be run".into(),
            ));
        };
        let unnamed = || {
            Halt::Stop(
                Code::Undetermined,
                format!("'{slug}' cannot be named in a command"),
            )
        };
        // The target borrows the snapshot, which the verification drops.
        let (file, seen, result) = {
            let target = snapshot.as_ref().and_then(|s| s.target(slug));
            let target = target.ok_or_else(unnamed)?;
            let row = self.session.target(&target).map_err(|_| unnamed())?.row();
            let file = row.file().to_string();
            let seen = self.subsite_state(subsite, &file).await.map_err(|error| {
                let message = format!("the site could not be read: {}", error.message);
                Halt::Stop(error.code, message)
            })?;
            let seen = routed(subsite, seen).map_err(|message| {
                Halt::Stop(Code::Undetermined, format!("{message}; nothing was sent"))
            })?;
            if !before.holds(&seen) {
                return Err(Halt::Stop(
                    Code::StateDrifted,
                    format!("the site changed since the plan: it shows {seen}, not {before}"),
                ));
            }
            // The read may have taken a while: keep the lock right before
            // the command.
            if let Some(reason) = self.beat().await {
                return Err(Halt::LockLost(reason));
            }
            let session = self.session;
            let run = self
                .commands
                .run_on_subsite(session, &target, &subsite.url, op)
                .await;
            (file, seen, run)
        };
        let sent = self
            .sent(subsite_label(op, slug, &subsite.url), result)
            .map_err(|(code, message)| Halt::Stop(code, message))?;
        *snapshot = None;
        // Keep the lock after the command; a loss stops the later steps,
        // but this one is still verified (the command ran).
        self.beat().await;
        let reread = self.subsite_state(subsite, &file).await.and_then(|seen| {
            routed(subsite, seen).map_err(|message| SiteError::new(Code::Undetermined, message))
        });
        Ok(decide(index, sent, reread, &seen, &before, &expect))
    }

    /// Before a removal on a multisite (plan D14): a fresh
    /// `SUBSITE_ACTIVATIONS` read must show no site of the network with the
    /// plugin among its own activations ([`network_drift`]); the plan's
    /// pass-1 steps deactivated those it knew. Any other step, or a single
    /// site, reads nothing.
    ///
    /// # Arguments
    ///
    /// * `action` - The step's action
    /// * `snapshot` - The last read (it names the plugin)
    ///
    /// # Errors
    ///
    /// The code and message that stop the item before anything is
    /// removed: the plugin cannot be named, the read failed (its code), or
    /// a site activated it (`state_drifted`).
    async fn network_clear(
        &self,
        action: &Action,
        snapshot: Option<&Snapshot>,
    ) -> std::result::Result<(), (Code, String)> {
        let removal = matches!(
            action,
            Action::Uninstall { .. } | Action::Reset { .. } | Action::Delete { .. }
        );
        if !removal || !self.session.probe().facts.multisite {
            return Ok(());
        }
        let slug = action.slug();
        let unnamed = || {
            let message = format!("'{slug}' cannot be named in a command; nothing was removed");
            (Code::Undetermined, message)
        };
        let target = snapshot.and_then(|s| s.target(slug)).ok_or_else(unnamed)?;
        let file = self
            .session
            .target(&target)
            .map_err(|_| unnamed())?
            .row()
            .file()
            .to_string();
        let network = self
            .commands
            .retrying(self.retries, || {
                self.commands.subsite_activations(self.session, None)
            })
            .await
            .map_err(|error| {
                let error = SiteError::from(&error);
                let message = format!(
                    "the network could not be read before removing '{slug}': {}; nothing was \
                     removed",
                    error.message
                );
                (error.code, message)
            })?;
        match network_drift(&network, slug, &file) {
            Some(message) => Err((Code::StateDrifted, message)),
            None => Ok(()),
        }
    }

    /// Before a network activation that switches siblings off on a
    /// multisite (plan §6.9, §6.11): each switched sibling must still be
    /// inactive here and in every site's own activations (a fresh
    /// `SUBSITE_ACTIVATIONS` read), as the plan's switch steps left it
    /// ([`sibling_drift`]). Any other step, a single site, or an item
    /// with no switch reads nothing.
    ///
    /// # Arguments
    ///
    /// * `step` - The step
    /// * `snapshot` - The last read (it may gain `REGULAR_PLUGINS`)
    ///
    /// # Errors
    ///
    /// The code and message that stop the item before the activation: a
    /// read failed (its code), cannot tell (`undetermined`), or a sibling
    /// is active again (`state_drifted`).
    async fn siblings_clear(
        &self,
        step: &Step,
        snapshot: &mut Option<Snapshot>,
    ) -> std::result::Result<(), (Code, String)> {
        let Action::Activate {
            slug,
            scope: ActivationScope::Network,
            ..
        } = &step.action
        else {
            return Ok(());
        };
        let switched = switched_siblings(self.plan, step.item);
        if switched.is_empty() || !self.session.probe().facts.multisite {
            return Ok(());
        }
        let unread = |error: SiteError| {
            let message = format!(
                "the site could not be read before activating '{slug}' network-wide: {}; \
                 nothing was activated",
                error.message
            );
            (error.code, message)
        };
        let mut siblings = Vec::with_capacity(switched.len());
        for sibling in switched {
            let observed = self.observe(snapshot, &sibling).await.map_err(unread)?;
            let here = sibling_here(slug, &sibling, observed)?;
            siblings.push((sibling, here));
        }
        let network = self
            .commands
            .retrying(self.retries, || {
                self.commands.subsite_activations(self.session, None)
            })
            .await
            .map_err(|error| unread(SiteError::from(&error)))?;
        match sibling_drift(&network, slug, &siblings) {
            Some(message) => Err((Code::StateDrifted, message)),
            None => Ok(()),
        }
    }

    /// What `subsite` shows for the plugin whose main file is `file`: a
    /// fresh `SUBSITE_ACTIVATIONS` read run with the subsite's `--url`,
    /// tried again as [`Self::retries`] says, and the site it loaded.
    ///
    /// # Arguments
    ///
    /// * `subsite` - The other site
    /// * `file` - The plugin's main file
    async fn subsite_state(
        &self,
        subsite: &SubsiteRef,
        file: &str,
    ) -> std::result::Result<Routed, SiteError> {
        self.commands
            .retrying(self.retries, || {
                self.commands
                    .subsite_activations(self.session, Some(&subsite.url))
            })
            .await
            .map(|network| Routed {
                current: network.current(),
                observed: Observed::on_subsite(&network, subsite.id, file),
            })
            .map_err(|error| SiteError::from(&error))
    }

    /// What a mutation's call did, for [`decide`].
    ///
    /// # Arguments
    ///
    /// * `command` - What ran, for people
    /// * `result` - The call's result
    ///
    /// # Errors
    ///
    /// The code and message of a command that was not sent (nothing ran).
    fn sent(
        &self,
        command: String,
        result: crate::Result<crate::session::CommandRun>,
    ) -> std::result::Result<Sent, (Code, String)> {
        match result {
            Ok(run) => {
                let output = run.output();
                Ok(Sent::Ran {
                    command,
                    exit_code: run.exit_code(),
                    lines: output.error_lines(),
                    message: output.message(),
                })
            }
            // Nothing ran: refused, or it never reached the shell.
            Err(error) if not_sent(&error) => Err((error.code(), error.to_string())),
            Err(error) => Ok(Sent::Lost {
                command,
                error: SiteError::from(&error),
            }),
        }
    }

    /// The package an install action installs.
    ///
    /// # Arguments
    ///
    /// * `action` - The action
    fn package(&self, action: &Action) -> Option<&crate::package::PluginPackage> {
        match action {
            Action::Install { source, .. } => {
                self.sources.get(*source).and_then(PlannedSource::package)
            }
            _ => None,
        }
    }

    /// What the site shows for `slug`, reading it first when `snapshot` is
    /// empty, and `REGULAR_PLUGINS` when the list cannot see the plugin.
    ///
    /// # Arguments
    ///
    /// * `snapshot` - The last read
    /// * `slug` - The plugin
    async fn observe(
        &self,
        snapshot: &mut Option<Snapshot>,
        slug: &Slug,
    ) -> std::result::Result<Observed, SiteError> {
        let current = match snapshot.take() {
            Some(current) => current,
            None => Snapshot {
                list: self.read(Read::List).await?,
                regular: None,
            },
        };
        let current = if current.needs_regular(slug) {
            // Two reads, each up to a call's time: keep the lock between
            // them (a loss stops the step at its next keep, before any
            // command).
            self.beat().await;
            Snapshot {
                regular: Some(self.read(Read::Regular).await?),
                ..current
            }
        } else {
            current
        };
        let observed = current.observe(slug);
        *snapshot = Some(current);
        Ok(observed)
    }

    /// A read of the site's plugins, tried again as [`Self::retries`] says.
    ///
    /// # Arguments
    ///
    /// * `read` - Which read
    async fn read(&self, read: Read) -> std::result::Result<SitePlugins, SiteError> {
        self.commands
            .retrying(self.retries, || self.commands.read(self.session, read))
            .await
            .map_err(|error| SiteError::from(&error))
    }

    /// The boot check (never retried: it loads every plugin).
    async fn boot(&self) -> crate::Result<BootCheck> {
        let run = self.commands.boot_check(self.session).await?;
        Ok(parse::boot_check(
            &run.output(),
            &self.session.probe().facts.siteurl,
        ))
    }
}

/// Where an ownership step sits in its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OwnPlace {
    /// The step's index.
    pub(crate) step: usize,
    /// Whether an earlier step of the item ran.
    pub(crate) started: bool,
    /// Whether it is the check before a removal (plan §6.8 When).
    pub(crate) before_removal: bool,
}

/// The verdict of an ownership step, its report kept in `ownership`.
///
/// - clean → done; its repairs (if any) are the step's command, and `o+w`
///   entries a warning;
/// - a check before a removal that this server's `find` cannot run → done
///   with [`ItemWarning::OwnershipUnsupported`] (the removal goes on);
/// - still mismatched → `ownership_unfixable`: `failed`, except before a
///   removal when nothing of the item ran or changed (`blocked`);
/// - a check that could not be read → the item stops with the read's code
///   (`blocked` when nothing of the item ran); after a repair, `unknown`
///   (`outcome_unknown`; the repair ended, so not in flight);
/// - a repair whose call did not end → `unknown`, in flight.
///
/// # Arguments
///
/// * `place` - Where the step sits
/// * `end` - How the step ended
/// * `allowed` - What the policy allowed
/// * `ownership` - Receives the step's report
///
/// # Returns
///
/// The verdict, and whether a repair was sent.
pub(crate) fn own_verdict(
    place: OwnPlace,
    end: OwnEnd,
    allowed: Allowed,
    ownership: &mut Option<OwnershipReport>,
) -> (Verdict, bool) {
    let (verdict, report) = match end {
        OwnEnd::Clean(report) => (own_clean(&report), report),
        OwnEnd::Unsupported(report) => {
            let warnings = vec![ItemWarning::OwnershipUnsupported];
            (Done::ended(None, warnings), report)
        }
        OwnEnd::Unfixable(report) => (own_unfixable(place, &report, allowed), report),
        OwnEnd::Unread { report, error } => (own_unread(place, &report, &error), report),
        OwnEnd::LockLost { report, reason } => {
            // Repairs sent before the loss changed the item: `failed`.
            let started = place.started || !report.repairs.is_empty();
            let ending = lock_lost(&reason, started);
            (Verdict::Ended(Box::new(ending)), report)
        }
        OwnEnd::InFlight {
            report,
            command,
            error,
        } => {
            let ending = Ending {
                outcome: Outcome::Unknown,
                code: Code::OutcomeUnknown,
                message: format!(
                    "'{command}': {}; the command may still be running",
                    error.message
                ),
                failure: Some(failure(place.step, command, None, None, None)),
                in_flight: true,
            };
            (Verdict::Ended(Box::new(ending)), report)
        }
    };
    let repaired = !report.repairs.is_empty();
    *ownership = Some(report);
    (verdict, repaired)
}

/// Done: the repairs (if any) as the step's command, `o+w` entries as a
/// warning.
///
/// # Arguments
///
/// * `report` - The clean step's report
fn own_clean(report: &OwnershipReport) -> Verdict {
    let commands: Vec<&str> = report.repairs.iter().map(|r| r.command.as_str()).collect();
    let command = (!commands.is_empty()).then(|| commands.join(" ; "));
    let warnings = report
        .findings
        .open
        .as_ref()
        .filter(|open| open.count > 0)
        .map(|open| ItemWarning::OpenToOthers {
            count: open.count,
            entries: open.entries.clone(),
        })
        .into_iter()
        .collect();
    Verdict::Done(Done {
        command,
        warnings,
        in_flight: false,
    })
}

/// `ownership_unfixable`: `blocked` before a removal when nothing of the
/// item ran or changed (the removal never started), else `failed` with the
/// last repair (or the check) as where it stopped.
///
/// # Arguments
///
/// * `place` - Where the step sits
/// * `report` - The step's report
/// * `allowed` - What the policy allowed
fn own_unfixable(place: OwnPlace, report: &OwnershipReport, allowed: Allowed) -> Verdict {
    let message = unfixable_message(report, allowed);
    let changed = place.started || !report.repairs.is_empty();
    if place.before_removal && !changed {
        let ending = Ending::new(Outcome::Blocked, Code::OwnershipUnfixable, message);
        return Verdict::Ended(Box::new(ending));
    }
    let last = report.repairs.last();
    let command = last.map_or_else(
        || format!("ownership check of '{}'", report.entry),
        |r| r.command.clone(),
    );
    let failure = failure(
        place.step,
        command,
        last.and_then(|r| r.exit_code),
        last.and_then(|r| r.error.clone()),
        None,
    );
    ended(Outcome::Failed, Code::OwnershipUnfixable, message, failure)
}

/// A check that could not be read: the item stops with the read's code
/// (`blocked` when nothing of it ran), or, after a repair that ended,
/// `unknown` (`outcome_unknown`): what the repair did cannot be told.
///
/// # Arguments
///
/// * `place` - Where the step sits
/// * `report` - The step's report
/// * `error` - Why the check could not be read
fn own_unread(place: OwnPlace, report: &OwnershipReport, error: &SiteError) -> Verdict {
    let entry = crate::problem::printable(&report.entry);
    let Some(last) = report.repairs.last() else {
        let message = format!(
            "the ownership of '{entry}' could not be checked: {}",
            error.message
        );
        let outcome = stop_outcome(place.started);
        return Verdict::Ended(Box::new(Ending::new(outcome, error.code, message)));
    };
    let message = format!(
        "the ownership of '{entry}' was repaired, but the check after '{}' could not be read \
         ({}): what it changed is unknown",
        last.command, error.message
    );
    let failure = failure(
        place.step,
        last.command.clone(),
        last.exit_code,
        last.error.clone(),
        None,
    );
    ended(Outcome::Unknown, Code::OutcomeUnknown, message, failure)
}

/// The session operation of a lifecycle action (`None` for the others).
///
/// # Arguments
///
/// * `action` - The action
fn target_op(action: &Action) -> Option<TargetOp> {
    Some(match action {
        Action::Deactivate { scope, mode, .. } => TargetOp::Deactivate(*scope, *mode),
        Action::Activate { scope, .. } => TargetOp::Activate(*scope),
        Action::Uninstall { .. } => TargetOp::Uninstall,
        Action::Reset { .. } => TargetOp::Reset,
        Action::Delete { .. } => TargetOp::Delete,
        _ => return None,
    })
}

/// What a step does, for progress (`deactivating 'akismet'`).
///
/// # Arguments
///
/// * `action` - The step's action
fn describe(action: &Action) -> String {
    let verb = match action {
        Action::Deactivate {
            cause: Cause::Switch,
            ..
        } => "switching off",
        Action::Deactivate { .. } => "deactivating",
        Action::DeactivateSubsite { subsite, cause, .. } => {
            let verb = if *cause == Cause::Switch {
                "switching off"
            } else {
                "deactivating"
            };
            return format!("{verb} '{}' on site {}", action.slug(), subsite.id);
        }
        Action::Own { .. } => "checking ownership of",
        Action::Uninstall { .. } => "uninstalling",
        Action::Reset { .. } => "resetting",
        Action::Delete { .. } => "deleting",
        Action::Install { .. } => "installing",
        Action::Activate { .. } => "activating",
        Action::HealthCheck { .. } => "checking that WordPress boots with",
    };
    format!("{verb} '{}'", action.slug())
}

/// An item's report from its plan and its run.
///
/// # Arguments
///
/// * `planned` - The planned item
/// * `run` - What happened
fn item_report(planned: &PlanItem, run: ItemRun) -> ItemReport {
    if planned.disposition != Disposition::Act {
        return ItemReport::planned(planned, None);
    }
    let Some(ending) = run.ending else {
        return ItemReport {
            steps_done: run.done,
            warnings: run.warnings,
            ownership: run.ownership,
            ..ItemReport::new(planned.slug.clone(), Outcome::Done)
        };
    };
    ItemReport {
        failure: ending.failure,
        switched_off: run.switched,
        steps_done: run.done,
        warnings: run.warnings,
        ownership: run.ownership,
        ..ItemReport::ended(
            planned.slug.clone(),
            ending.outcome,
            ending.code,
            ending.message,
        )
    }
}

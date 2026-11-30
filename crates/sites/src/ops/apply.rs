//! The executor (plan §4.4 Applying, §6.4, §6.5, §6.9, §9): runs one
//! site's plan through its [`Session`], one step at a time, each verified
//! by re-reading the site.
//!
//! Per step, in [`SitePlan::steps`] order:
//!
//! 1. its item already ended → skipped;
//! 2. a guard (a family member's pass-1 deactivation) did not end done →
//!    the item is `blocked` with the guard's code, even when its own
//!    earlier steps ran (plan §6.3 failure propagation: its remaining
//!    steps were not attempted, and none of them failed);
//! 3. its precondition ([`expect_before`]) against the last read → else
//!    `state_drifted` (the read that verified step *i* is step *i+1*'s
//!    precondition);
//! 4. the command, then a fresh `plugin list` → [`decide`]: the state
//!    decides (`done`, with a warning for a non-zero exit or `Error:`
//!    lines; `failed` for any other state, whatever the exit code); a
//!    re-read that fails or cannot tell is `unknown`, never guessed; a
//!    lost or timed-out command is re-read too (`done` / `unknown`): it
//!    may still be running on the site (ssh does not stop the remote
//!    shell), so it is never `failed`, and **no later step of the site
//!    runs** (their items are `blocked`, `outcome_unknown`; plan §6.1
//!    item 7); a command the session refused (no WordPress user) ran
//!    nothing.
//!
//! Mutations are never retried (plan §9 rule 5); only reads are.
//! Decisions ([`decide`], [`boot_verdict`], [`guard_block`],
//! [`stop_outcome`], [`in_flight_command`], [`halted`]) are pure; the
//! [`Executor`] is the I/O around them.
//!
//! **No rollback after a switch** (plan §6.9): a sibling switched off for
//! an activation that then fails stays off; the item's report names it
//! ([`ItemReport::switched_off`]).
//!
//! Not run by this build yet: ownership checks (P6.3: one inside a
//! removal is reported as [`ItemWarning::OwnershipNotChecked`]; an item
//! that is nothing but checks, `apvm wp ownership`, is `blocked`) and
//! installs (P8.2: `blocked`). [`SiteManager::plan`](crate::SiteManager::plan)
//! blocks both at plan time; the executor blocks them again before
//! anything runs ([`Unavailable`]).

use crate::error::{Code, Error};
use crate::ops::model::{Action, Cause, Disposition, PlanItem, SitePlan, Step, Unavailable};
use crate::ops::plan::PlannedSource;
use crate::ops::report::{ItemReport, ItemWarning, Outcome, SiteError, SiteReport, StepFailure};
use crate::ops::runner::Retries;
use crate::ops::verify::{Expect, Observed, expect_after, expect_before};
use crate::progress::{CommandEvent, SiteEvent, SiteReporter};
use crate::remote::Exit;
use crate::session::{CommandRun, Read, Session, SitePlugins, SiteTarget, TargetOp};
use crate::wp::parse::{self, BootCheck};
use crate::wp::{Slug, WpCommand};

#[cfg(all(test, unix))]
mod hermetic;
#[cfg(test)]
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
    Done(Vec<ItemWarning>),
    /// The item ends here.
    Ended(Box<Ending>),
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
///   connection);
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
/// * `expect` - The state the step must leave
pub(crate) fn decide(
    step: usize,
    sent: Sent,
    reread: std::result::Result<Observed, SiteError>,
    expect: &Expect,
) -> Verdict {
    let observed = match reread {
        Ok(observed) if expect.holds(&observed) => return Verdict::Done(sent.warnings()),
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
    const COMMAND: &str = "wp option get siteurl";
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
            Verdict::Done(warnings)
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
            failure(step, COMMAND.into(), Some(exit_code), message, None),
        ),
        Ok(BootCheck::NoBoot { defect }) => ended(
            Outcome::Failed,
            Code::HealthCheckFailed,
            format!("WordPress did not finish booting with the plugin active: it {defect}"),
            failure(step, COMMAND.into(), Some(0), None, None),
        ),
        // It loads every plugin and may still be running: in flight.
        Err(error) => Verdict::Ended(Box::new(Ending {
            outcome: Outcome::Unknown,
            code: Code::OutcomeUnknown,
            message: format!(
                "the boot check did not complete and may still be running: {}",
                error.message
            ),
            failure: Some(failure(step, COMMAND.into(), None, None, None)),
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
/// stops every later step: `blocked` (its remaining steps were not
/// attempted) with `outcome_unknown`.
///
/// # Arguments
///
/// * `command` - The command still running, as [`in_flight_command`] says
pub(crate) fn halted(command: &str) -> Ending {
    Ending::new(
        Outcome::Blocked,
        Code::OutcomeUnknown,
        format!(
            "not attempted: {command} may still be running on the site (its outcome is \
             unknown), so no more commands were sent to it"
        ),
    )
}

/// How an item that stops before a step ends: `blocked` when none of its
/// steps ran yet (not attempted), else `failed`.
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

/// An item while its site's plan runs.
#[derive(Debug, Default)]
struct ItemRun {
    /// Whether one of its steps ran.
    started: bool,
    /// How it ended, if it did before its last step.
    ending: Option<Ending>,
    /// Siblings its switch steps turned off.
    switched: Vec<Slug>,
    /// What the user should know.
    warnings: Vec<ItemWarning>,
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
    /// When reads are tried again.
    retries: Retries,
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
            retries,
        }
    }

    /// Run every step and report each item.
    pub(crate) async fn run(&self) -> SiteReport {
        let mut items: Vec<ItemRun> = self.plan.items.iter().map(|_| ItemRun::default()).collect();
        self.block_unavailable(&mut items);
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
                item.ending = Some(halted(command));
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
                    item.started,
                )
                .await;
            item.started |= verdict.1;
            in_flight = in_flight.or_else(|| in_flight_command(&verdict.0));
            ends[index] = Some(Self::record(item, step, verdict.0));
        }
        SiteReport {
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
        }
    }

    /// Items that need a step this build cannot run ([`Unavailable::of`]:
    /// an install, or nothing but ownership checks): `blocked` before
    /// anything runs. [`SiteManager::plan`](crate::SiteManager::plan)
    /// blocks them already; this keeps a plan from elsewhere (the pure
    /// planner) from running them.
    ///
    /// # Arguments
    ///
    /// * `items` - The items' runs
    fn block_unavailable(&self, items: &mut [ItemRun]) {
        for (index, item) in items.iter_mut().enumerate() {
            let actions = self.plan.steps.iter().filter(|step| step.item == index);
            if let Some(what) = Unavailable::of(actions.map(|step| &step.action)) {
                item.ending = Some(Ending::new(
                    Outcome::Blocked,
                    Code::InvalidInput,
                    what.to_string(),
                ));
            }
        }
    }

    /// Record a step's verdict on its item.
    ///
    /// # Arguments
    ///
    /// * `item` - The item's run
    /// * `step` - The step
    /// * `verdict` - What its verification decided
    fn record(item: &mut ItemRun, step: &Step, verdict: Verdict) -> StepEnd {
        match verdict {
            Verdict::Done(warnings) => {
                item.warnings.extend(warnings);
                if let Action::Deactivate {
                    slug,
                    cause: Cause::Switch,
                    ..
                } = &step.action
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
    /// * `started` - Whether a step of the item ran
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
        started: bool,
    ) -> (Verdict, bool) {
        let end = |outcome, code, message| {
            (
                Verdict::Ended(Box::new(Ending::new(outcome, code, message))),
                false,
            )
        };
        let stop = |code, message| end(stop_outcome(started), code, message);
        let blocked = |code, message| end(Outcome::Blocked, code, message);
        if let Some((code, message)) = guard_block(step, self.plan, ends) {
            // Not attempted, whatever the item's earlier steps did: its
            // remaining steps never ran, and none of them failed.
            return blocked(code, message);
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
        self.reporter.report(&SiteEvent::SiteStep {
            site: self.plan.site.clone(),
            step: describe(&step.action),
        });
        match &step.action {
            Action::HealthCheck { .. } => {
                // A request with every plugin loaded may change them.
                *snapshot = None;
                (boot_verdict(index, self.boot().await), true)
            }
            // Only inside a removal: a lone check is blocked up front.
            Action::Own { .. } => (Verdict::Done(vec![ItemWarning::OwnershipNotChecked]), false),
            Action::Install { .. } => stop(Code::InvalidInput, Unavailable::Install.to_string()),
            action => match self
                .mutate(index, step, action, snapshot, files_changed)
                .await
            {
                Ok(done) => (done, true),
                Err((code, message)) => stop(code, message),
            },
        }
    }

    /// Run a lifecycle command and verify it.
    ///
    /// # Arguments
    ///
    /// * `index` - The step's index
    /// * `step` - The step
    /// * `action` - Its action (a lifecycle command)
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
        action: &Action,
        snapshot: &mut Option<Snapshot>,
        files_changed: &mut bool,
    ) -> std::result::Result<Verdict, (Code, String)> {
        let (Some(op), Some(expect)) = (
            target_op(action),
            expect_after(step.verify, self.package(action)),
        ) else {
            return Err((Code::InvalidInput, "this step cannot be run".into()));
        };
        let slug = action.slug();
        let result = {
            let Some(target) = snapshot.as_ref().and_then(|s| s.target(slug)) else {
                return Err((
                    Code::Undetermined,
                    format!("'{slug}' cannot be named in a command"),
                ));
            };
            self.session.run_on(&target, op).await
        };
        let command = format!("wp {}", op_label(op));
        let sent = match result {
            Ok(run) => {
                self.command_event(&run);
                let output = run.output();
                Sent::Ran {
                    command,
                    exit_code: run.exit_code(),
                    lines: output.error_lines(),
                    message: output.message(),
                }
            }
            // Nothing ran: the session refused the command.
            Err(error @ (Error::WpUserMissing { .. } | Error::InvalidInput { .. })) => {
                return Err((error.code(), error.to_string()));
            }
            Err(error) => Sent::Lost {
                command,
                error: SiteError::from(&error),
            },
        };
        *files_changed |= action.changes_files();
        *snapshot = None;
        let reread = self.observe(snapshot, slug).await;
        Ok(decide(index, sent, reread, &expect))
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
        let mut attempt = 1;
        loop {
            let error = match self.session.read_plugins(read).await {
                Ok((run, plugins)) => {
                    self.command_event(&run);
                    match plugins {
                        Ok(plugins) => return Ok(plugins),
                        Err(error) => return Err(SiteError::from(&error)),
                    }
                }
                Err(error) => error,
            };
            let Some(delay) = self.retries.delay_after(attempt, error.code()) else {
                return Err(SiteError::from(&error));
            };
            attempt += 1;
            tokio::time::sleep(delay).await;
        }
    }

    /// The boot check (never retried: it loads every plugin).
    async fn boot(&self) -> std::result::Result<BootCheck, SiteError> {
        let run = self
            .session
            .run(&WpCommand::boot_check())
            .await
            .map_err(|error| SiteError::from(&error))?;
        self.command_event(&run);
        Ok(parse::boot_check(
            &run.output(),
            &self.session.probe().facts.siteurl,
        ))
    }

    /// Report a command that ran.
    ///
    /// # Arguments
    ///
    /// * `run` - The run
    fn command_event(&self, run: &CommandRun) {
        let output = run.output();
        let command = CommandEvent::new(
            format!("wp {}", run.kind().label()),
            Exit::Status(run.exit_code()),
            output.stdout(),
            output.stderr(),
            run.elapsed(),
        )
        .with_stdout_truncated(output.stdout_truncated());
        self.reporter.report(&SiteEvent::Command {
            site: self.plan.site.clone(),
            command,
        });
    }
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

/// The WP-CLI command of a session operation, for messages.
///
/// # Arguments
///
/// * `op` - The operation
fn op_label(op: TargetOp) -> &'static str {
    match op {
        TargetOp::RequiresPlugins => "plugin get",
        TargetOp::Activate(_) => "plugin activate",
        TargetOp::Deactivate(..) => "plugin deactivate",
        TargetOp::Uninstall | TargetOp::Reset => "plugin uninstall",
        TargetOp::Delete => "plugin delete",
    }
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
            warnings: run.warnings,
            ..ItemReport::new(planned.slug.clone(), Outcome::Done)
        };
    };
    ItemReport {
        failure: ending.failure,
        switched_off: run.switched,
        warnings: run.warnings,
        ..ItemReport::ended(
            planned.slug.clone(),
            ending.outcome,
            ending.code,
            ending.message,
        )
    }
}

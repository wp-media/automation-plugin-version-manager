//! What an applied plan did (plan §4.5, §6.4, §9): one [`ItemReport`] per
//! planned plugin with an honest [`Outcome`] (state decides it, never a
//! guess), one [`SiteReport`] per site (with `files_changed` for the
//! front ends' OPcache note, and [`SiteWarning`]s such as a site lock left
//! after an in-flight command), and the run's [`Report`].
//!
//! Partial failures never hide successes: every site and item is listed,
//! and [`Report::ok`] is false when anything is blocked, failed or unknown.

use crate::error::{Code, Error};
use crate::ops::lock::{HoldingRun, LockWarning};
use crate::ops::model::{Disposition, OperationKind, PlanItem, SitePlan, SkipReason};
use crate::ops::ownership::OwnershipReport;
use crate::ops::plan::BatchPlan;
use crate::ops::staging::StagingWarning;
use crate::ops::verify::Observed;
use crate::wp::Slug;
use crate::wp::probe::ResolvedWpUser;

/// How an item ended (plan §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Outcome {
    /// Changed and verified.
    Done,
    /// Already in the requested state.
    NoOp,
    /// Skipped on purpose.
    Skipped,
    /// Not attempted: a precondition failed.
    Blocked,
    /// Attempted; the re-read state says it did not happen.
    Failed,
    /// The connection was lost mid-change and the state could not be read
    /// back.
    Unknown,
}

impl Outcome {
    /// The outcome as front ends spell it (`no-op`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::NoOp => "no-op",
            Self::Skipped => "skipped",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the run may still exit 0 (done, no-op, skipped).
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Done | Self::NoOp | Self::Skipped)
    }
}

impl std::fmt::Display for Outcome {
    /// [`Outcome::as_str`].
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where an attempted item stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StepFailure {
    /// The step ([`SitePlan::steps`](crate::ops::model::SitePlan::steps)
    /// index).
    pub step: usize,
    /// What it ran, for people (`wp plugin deactivate`).
    pub command: String,
    /// The command's exit status, when it ran to its end.
    pub exit_code: Option<i32>,
    /// The best explaining stderr line, escaped ([`CommandOutput::message`](crate::wp::CommandOutput::message)).
    pub stderr: Option<String>,
    /// What re-reading the site showed, when it was read.
    pub observed: Option<Observed>,
}

impl StepFailure {
    /// Step `step` failed running `command`, nothing else known (fields
    /// are public: front ends' mappings and tests fill the rest).
    ///
    /// # Arguments
    ///
    /// * `step` - The step's index in the site's plan
    /// * `command` - What it ran, for people
    pub fn new(step: usize, command: impl Into<String>) -> Self {
        Self {
            step,
            command: command.into(),
            exit_code: None,
            stderr: None,
            observed: None,
        }
    }
}

/// Something about an item worth telling that does not change its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ItemWarning {
    /// The expected state was reached, but the command exited non-zero or
    /// printed `Error:` lines (plan §6.4).
    CommandComplained {
        /// What ran.
        command: String,
        /// Its exit status.
        exit_code: i32,
        /// Its `Error:` lines (or best stderr line), escaped.
        lines: Vec<String>,
    },
    /// The connection was lost during the command, and re-reading the site
    /// showed the expected state.
    ConnectionLost {
        /// What ran.
        command: String,
        /// The transport failure's code.
        code: Code,
    },
    /// The boot check passed, with PHP notices around its output (escaped
    /// excerpts).
    BootNotices {
        /// The first lines.
        lines: Vec<String>,
    },
    /// The boot check printed another URL than the site's `siteurl` (a
    /// plugin filters it): not a failure.
    SiteUrlChanged {
        /// The URL printed, escaped.
        url: String,
    },
    /// The plugin's ownership was not checked: the site's `ownership`
    /// policy is `off` (plan §6.8).
    OwnershipNotChecked,
    /// The plugin's ownership was not checked before its removal: the
    /// server's `find` has no `-uid`/`-gid` (busybox). The removal went on:
    /// it does not need the check to be safe (plan §6.8).
    OwnershipUnsupported,
    /// Entries of the plugin that others may write (`o+w`): reported,
    /// never changed (plan §6.8).
    OpenToOthers {
        /// How many.
        count: u64,
        /// The first ones (at most 20), escaped.
        entries: Vec<String>,
    },
    /// A replace (`--if-installed replace`) ran without complaint, but the
    /// site already had the package's main file and version before it, so
    /// re-reading the site cannot tell whether it replaced anything (plan
    /// §9).
    ReplaceUnconfirmed,
}

impl std::fmt::Display for ItemWarning {
    /// The warning, in words.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CommandComplained {
                command,
                exit_code,
                lines,
            } => {
                write!(
                    f,
                    "'{command}' exited {exit_code} but the state is as expected"
                )?;
                if !lines.is_empty() {
                    write!(f, ": {}", lines.join(" / "))?;
                }
                Ok(())
            }
            Self::ConnectionLost { command, code } => write!(
                f,
                "the connection was lost during '{command}' ({code}); re-reading the site \
                 shows the expected state"
            ),
            Self::BootNotices { lines } => {
                write!(
                    f,
                    "PHP printed notices while booting: {}",
                    lines.join(" / ")
                )
            }
            Self::SiteUrlChanged { url } => {
                write!(f, "WordPress booted and printed another site URL: {url}")
            }
            Self::OwnershipNotChecked => {
                f.write_str("ownership was not checked: the site's ownership policy is off")
            }
            Self::OwnershipUnsupported => f.write_str(
                "ownership was not checked before the removal: this server's find has no \
                 -uid/-gid (busybox find?)",
            ),
            Self::OpenToOthers { count, entries } => write!(
                f,
                "{count} entries are writable by others (o+w): {}",
                entries.join(", ")
            ),
            Self::ReplaceUnconfirmed => f.write_str(
                "the installed file and version are unchanged, so the replacement cannot be \
                 confirmed",
            ),
        }
    }
}

/// One planned plugin's result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ItemReport {
    /// The plugin.
    pub slug: Slug,
    /// How it ended.
    pub outcome: Outcome,
    /// The stable code, for every outcome but done and no-op.
    pub code: Option<Code>,
    /// Why, in words (no front-end remedy).
    pub message: Option<String>,
    /// Where an attempted item stopped.
    pub failure: Option<StepFailure>,
    /// Active siblings this item switched off that stay off because the
    /// item did not end done (plan §6.9: no rollback after a switch).
    pub switched_off: Vec<Slug>,
    /// The item's command steps that ran and were verified, in order
    /// (whatever the item's outcome: what a stopped item already changed).
    pub steps_done: Vec<StepDone>,
    /// What else the user should know.
    pub warnings: Vec<ItemWarning>,
    /// The last ownership step's check, repairs and, when still
    /// mismatched, an administrator's commands (plan §6.8).
    pub ownership: Option<OwnershipReport>,
}

/// A command step that ran and was verified.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StepDone {
    /// Its index in the site's plan ([`SitePlan::steps`](crate::ops::model::SitePlan::steps)).
    pub step: usize,
    /// What ran, for people (`wp plugin deactivate akismet`).
    pub command: String,
}

impl StepDone {
    /// Step `step` ran `command` and was verified.
    ///
    /// # Arguments
    ///
    /// * `step` - Its index in the site's plan
    /// * `command` - What ran, for people
    pub fn new(step: usize, command: impl Into<String>) -> Self {
        Self {
            step,
            command: command.into(),
        }
    }
}

impl ItemReport {
    /// An item with `outcome`, nothing else said (fields are public:
    /// front ends' mappings and tests fill the rest).
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    /// * `outcome` - How it ended
    pub fn new(slug: Slug, outcome: Outcome) -> Self {
        Self {
            slug,
            outcome,
            code: None,
            message: None,
            failure: None,
            switched_off: Vec::new(),
            steps_done: Vec::new(),
            warnings: Vec::new(),
            ownership: None,
        }
    }

    /// An item that ended without done: `outcome`, `code` and why.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    /// * `outcome` - How it ended
    /// * `code` - The stable code
    /// * `message` - Why, in words
    pub(crate) fn ended(slug: Slug, outcome: Outcome, code: Code, message: String) -> Self {
        Self {
            code: Some(code),
            message: Some(message),
            ..Self::new(slug, outcome)
        }
    }

    /// The report of an item the plan did not act on (no-op, skipped,
    /// blocked), or of an acting one that never started for `blocked_by`
    /// (the site could not be worked on).
    ///
    /// # Arguments
    ///
    /// * `item` - The planned item
    /// * `blocked_by` - Why an acting item was not attempted
    pub(crate) fn planned(item: &PlanItem, blocked_by: Option<&SiteError>) -> Self {
        let slug = item.slug.clone();
        match &item.disposition {
            Disposition::NoOp => Self::new(slug, Outcome::NoOp),
            Disposition::Skipped(reason) => Self {
                message: Some(skip_message(*reason).into()),
                ..Self::new(slug, Outcome::Skipped)
            },
            Disposition::Blocked(reason) => {
                Self::ended(slug, Outcome::Blocked, reason.code(), reason.to_string())
            }
            // An acting item reported without running: its site failed.
            _ => match blocked_by {
                Some(error) => Self::ended(
                    slug,
                    Outcome::Blocked,
                    error.code,
                    format!("not attempted: {}", error.message),
                ),
                None => Self::new(slug, Outcome::Done),
            },
        }
    }
}

/// Why an ownership check was skipped ([`SkipReason::OwnershipOff`]).
pub const OWNERSHIP_OFF: &str = "not checked: the site's ownership policy is off";

/// Why an item was skipped, in words.
///
/// # Arguments
///
/// * `reason` - The planner's reason
fn skip_message(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::NotInstalled => "not installed",
        SkipReason::AlreadyInstalled => "already installed",
        SkipReason::OwnershipOff => OWNERSHIP_OFF,
    }
}

/// Why a whole site could not be worked on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SiteError {
    /// The stable code (`ssh_unreachable`, `probe_failed`, …).
    pub code: Code,
    /// The error's message.
    pub message: String,
    /// The run that holds the site's lock, when waiting for it was the error
    /// ([`LockFailure::holding_run`]).
    ///
    /// [`LockFailure::holding_run`]: crate::ops::lock::LockFailure::holding_run
    pub holding_run: Option<HoldingRun>,
}

impl SiteError {
    /// An error with `code` and `message`.
    ///
    /// # Arguments
    ///
    /// * `code` - The stable code
    /// * `message` - The message
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            holding_run: None,
        }
    }
}

impl From<&Error> for SiteError {
    /// The code and message of `error`, and the run that holds the lock.
    fn from(error: &Error) -> Self {
        let holding_run = match error {
            Error::Lock(failure) => failure.holding_run(),
            _ => None,
        };
        Self {
            holding_run,
            ..Self::new(error.code(), error.to_string())
        }
    }
}

/// A targeted site that failed its preflight (plan §4.4): unreachable, a
/// failed probe or read. It has no plan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SiteFailure {
    /// The site's id.
    pub site: String,
    /// Why.
    pub error: SiteError,
}

impl SiteFailure {
    /// Site `site` failed with `error`.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `error` - Why
    pub fn new(site: impl Into<String>, error: SiteError) -> Self {
        Self {
            site: site.into(),
            error,
        }
    }
}

/// One site's result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SiteReport {
    /// The site's id.
    pub site: String,
    /// Why the site as a whole could not be worked on (its acting items
    /// are then `blocked` with this code), if so.
    pub error: Option<SiteError>,
    /// One per planned plugin, in plan order (none for a site that failed
    /// its preflight).
    pub items: Vec<ItemReport>,
    /// Whether a step that changes plugin files was sent to the site
    /// (install, replace, reinstall, uninstall, reset, delete), whatever
    /// its outcome: front ends then remind about OPcache (plan §6.4, D24).
    pub files_changed: bool,
    /// What the user should know about the site's run that does not fail
    /// it (the site lock), in the order found.
    pub warnings: Vec<SiteWarning>,
    /// The WordPress user its changes acted as (`--user=<id>`, plan
    /// §6.16), as the apply-time probe resolved it; `None` when the site
    /// was not probed at apply (no steps, a failed probe or preflight) or
    /// acts without one (`wp_user: false`).
    pub wp_user: Option<ResolvedWpUser>,
}

/// Something about a site's run worth telling that does not fail it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SiteWarning {
    /// About the site lock (plan §6.13): a stale lock removed, a lock left
    /// after an in-flight command, a release that did not happen.
    #[error("{0}")]
    Lock(LockWarning),
    /// About an install's staging directory (plan §6.6): a sweep that
    /// failed or was skipped, space that could not be read, a size-only
    /// check, a removal that failed, a directory left after an in-flight
    /// command.
    #[error("{0}")]
    Staging(StagingWarning),
}

impl SiteReport {
    /// Site `site`'s report: no error, no item, no file changed, no warning,
    /// no user (fields are public: front ends' mappings and tests fill the
    /// rest).
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    pub fn new(site: impl Into<String>) -> Self {
        Self {
            site: site.into(),
            error: None,
            items: Vec::new(),
            files_changed: false,
            warnings: Vec::new(),
            wp_user: None,
        }
    }

    /// A site that failed before any step: its items as planned, acting
    /// ones `blocked` with `error`.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `items` - Its planned items
    /// * `error` - Why
    pub(crate) fn failed(site: impl Into<String>, items: &[PlanItem], error: SiteError) -> Self {
        Self {
            site: site.into(),
            items: items
                .iter()
                .map(|item| ItemReport::planned(item, Some(&error)))
                .collect(),
            error: Some(error),
            files_changed: false,
            warnings: Vec::new(),
            wp_user: None,
        }
    }

    /// A site without steps: its items as planned (nothing to connect
    /// for).
    ///
    /// # Arguments
    ///
    /// * `site` - Its plan
    pub(crate) fn planned_only(site: &SitePlan) -> Self {
        Self {
            items: site
                .items
                .iter()
                .map(|item| ItemReport::planned(item, None))
                .collect(),
            ..Self::new(site.site.clone())
        }
    }

    /// A site that failed its preflight: no plan, no item.
    ///
    /// # Arguments
    ///
    /// * `failure` - Why
    pub(crate) fn preflight_failed(failure: &SiteFailure) -> Self {
        Self {
            error: Some(failure.error.clone()),
            ..Self::new(failure.site.clone())
        }
    }

    /// Whether the site and every item succeeded.
    pub fn ok(&self) -> bool {
        self.error.is_none() && self.items.iter().all(|item| item.outcome.is_success())
    }
}

/// The result of applying a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Report {
    /// The operation.
    pub kind: OperationKind,
    /// The planned sites in plan order, then those that failed their
    /// preflight.
    pub sites: Vec<SiteReport>,
}

impl Report {
    /// The report of `kind` over `sites`.
    ///
    /// # Arguments
    ///
    /// * `kind` - The operation
    /// * `sites` - Each site's report
    pub fn new(kind: OperationKind, sites: Vec<SiteReport>) -> Self {
        Self { kind, sites }
    }

    /// The report of `plan` applied while no site runs a step: each
    /// site's items as planned, then the sites that failed their preflight,
    /// exactly what [`SiteManager::apply`](crate::SiteManager::apply)
    /// reports for such a plan, without connecting. Lets a caller skip work
    /// that only an apply needs (an apvm build to bind) when nothing would
    /// run; for a plan with steps, apply it. It sends no event: a caller
    /// reporting progress sends the apply's own, a run over no site
    /// ([`SiteEvent::RunStarted`](crate::SiteEvent::RunStarted) with no
    /// site, then `RunFinished { done: 0, failed: 0 }`).
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan, bound or not
    pub fn of_plan<S>(plan: &BatchPlan<S>) -> Self {
        let mut sites: Vec<SiteReport> =
            plan.sites().iter().map(SiteReport::planned_only).collect();
        sites.extend(plan.failed().iter().map(SiteReport::preflight_failed));
        Self::new(plan.kind(), sites)
    }

    /// Whether everything succeeded: exit 0 (plan §4.4 Reported).
    pub fn ok(&self) -> bool {
        self.sites.iter().all(SiteReport::ok)
    }

    /// Whether any site had a file-changing step sent ([`SiteReport::files_changed`]).
    pub fn files_changed(&self) -> bool {
        self.sites.iter().any(|site| site.files_changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::model::{BlockReason, Now};

    fn slug(text: &str) -> Slug {
        Slug::new(text).unwrap()
    }

    fn item(disposition: Disposition) -> PlanItem {
        PlanItem {
            slug: slug("a"),
            source: None,
            now: Now::Absent,
            disposition,
            notes: Vec::new(),
        }
    }

    fn error() -> SiteError {
        SiteError::new(Code::SshUnreachable, "no route")
    }

    #[test]
    fn outcomes_have_stable_names_and_only_three_succeed() {
        let all = [
            (Outcome::Done, "done", true),
            (Outcome::NoOp, "no-op", true),
            (Outcome::Skipped, "skipped", true),
            (Outcome::Blocked, "blocked", false),
            (Outcome::Failed, "failed", false),
            (Outcome::Unknown, "unknown", false),
        ];
        for (outcome, name, success) in all {
            assert_eq!(outcome.to_string(), name);
            assert_eq!(outcome.is_success(), success, "{name}");
        }
    }

    #[test]
    fn planned_dispositions_become_outcomes() {
        let noop = ItemReport::planned(&item(Disposition::NoOp), None);
        assert_eq!((noop.outcome, noop.code), (Outcome::NoOp, None));
        let skipped =
            ItemReport::planned(&item(Disposition::Skipped(SkipReason::NotInstalled)), None);
        assert_eq!(skipped.outcome, Outcome::Skipped);
        assert_eq!(skipped.message.as_deref(), Some("not installed"));
        let off = ItemReport::planned(&item(Disposition::Skipped(SkipReason::OwnershipOff)), None);
        assert_eq!((off.outcome, off.code), (Outcome::Skipped, None));
        assert_eq!(off.message.as_deref(), Some(OWNERSHIP_OFF));
        let blocked = ItemReport::planned(
            &item(Disposition::Blocked(BlockReason::WpUserMissing)),
            Some(&error()),
        );
        assert_eq!(
            (blocked.outcome, blocked.code),
            (Outcome::Blocked, Some(Code::WpUserMissing))
        );
        assert_eq!(
            blocked.message.as_deref(),
            Some("no WordPress user may act on plugins")
        );
        // An acting item of a failed site is blocked with the site's code.
        let act = ItemReport::planned(&item(Disposition::Act), Some(&error()));
        assert_eq!(
            (act.outcome, act.code),
            (Outcome::Blocked, Some(Code::SshUnreachable))
        );
        assert_eq!(act.message.as_deref(), Some("not attempted: no route"));
    }

    #[test]
    fn a_report_is_ok_only_when_every_site_and_item_is() {
        let site = |outcome| SiteReport {
            site: "s".into(),
            error: None,
            items: vec![ItemReport::new(slug("a"), outcome)],
            files_changed: false,
            warnings: Vec::new(),
            wp_user: None,
        };
        let mut report = Report {
            kind: OperationKind::Activate,
            sites: vec![site(Outcome::Done), site(Outcome::Skipped)],
        };
        assert!(report.ok());
        assert!(!report.files_changed());
        report.sites.push(site(Outcome::Unknown));
        assert!(!report.ok());
        let failed = SiteReport::failed("t", &[item(Disposition::NoOp)], error());
        assert_eq!(failed.items[0].outcome, Outcome::NoOp);
        assert!(!failed.ok(), "a failed site is never ok");
        let mut changed = site(Outcome::Failed);
        changed.files_changed = true;
        let report = Report {
            kind: OperationKind::Delete,
            sites: vec![changed],
        };
        assert!(report.files_changed());
        // A warning (a lock left to expire) never makes a site fail.
        let mut warned = site(Outcome::Done);
        warned
            .warnings
            .push(SiteWarning::Lock(LockWarning::Vanished {
                path: "/tmp/apvm-lock-0123456789abcdef".into(),
            }));
        assert!(warned.ok());
        assert_eq!(
            warned.warnings[0].to_string(),
            "the site lock '/tmp/apvm-lock-0123456789abcdef' was gone before its release"
        );
    }

    #[test]
    fn public_constructors_start_empty() {
        let site = SiteReport::new("s");
        assert_eq!(
            (site.site.as_str(), &site.error, site.items.len()),
            ("s", &None, 0)
        );
        assert!(!site.files_changed);
        assert_eq!(site.wp_user, None);
        assert!(site.ok(), "nothing failed");
        let report = Report::new(OperationKind::Reset, vec![site]);
        assert_eq!(report.kind, OperationKind::Reset);
        assert!(report.ok());
        let failure = StepFailure::new(2, "wp plugin delete a");
        assert_eq!(
            (failure.step, failure.command.as_str()),
            (2, "wp plugin delete a")
        );
        assert_eq!(
            (failure.exit_code, failure.stderr, failure.observed),
            (None, None, None)
        );
        let done = StepDone::new(1, "wp plugin activate a");
        assert_eq!(
            (done.step, done.command.as_str()),
            (1, "wp plugin activate a")
        );
        let error = SiteError::new(Code::SshTimeout, "late");
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::SshTimeout, "late")
        );
    }

    #[test]
    fn warnings_read_well() {
        let complained = ItemWarning::CommandComplained {
            command: "wp plugin activate".into(),
            exit_code: 1,
            lines: vec!["Error: x".into()],
        };
        assert_eq!(
            complained.to_string(),
            "'wp plugin activate' exited 1 but the state is as expected: Error: x"
        );
        let lost = ItemWarning::ConnectionLost {
            command: "wp plugin delete".into(),
            code: Code::SshConnectionLost,
        };
        assert!(lost.to_string().contains("(ssh_connection_lost)"));
        assert_eq!(
            ItemWarning::OwnershipNotChecked.to_string(),
            "ownership was not checked: the site's ownership policy is off"
        );
        assert_eq!(
            ItemWarning::OwnershipUnsupported.to_string(),
            "ownership was not checked before the removal: this server's find has no \
             -uid/-gid (busybox find?)"
        );
        let open = ItemWarning::OpenToOthers {
            count: 2,
            entries: vec!["/p/a".into(), "/p/b".into()],
        };
        assert_eq!(
            open.to_string(),
            "2 entries are writable by others (o+w): /p/a, /p/b"
        );
    }
}

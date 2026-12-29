//! The site lock (plan §6.13): one apvm run at a time changes a WordPress
//! install.
//!
//! ```text
//! acquire ──mkdir──► Held ──release (token matches)──► Released
//!    │ busy: wait (1 s, 2 s, 4 s, then 5 s polls) up to `lock_wait`, else site_locked
//!    │ a stale lock of this identity (> 30 min): broken, with a warning
//!    │            Held ──keep (due every 2 min: refresh)──► Held
//!    │            Held ──keep: gone, another holder's, or failed──► the site's rest stops
//!    └──────────── Held ──leave (an in-flight command)──► left to expire
//! ```
//!
//! - **Where:** `<remote_tmp_dir>/apvm-lock-<16 hex>` ([`LockName`]), a
//!   `0700` directory made by the site's identity, keyed on the physical
//!   path of the site's plugins directory (the probe's walk), so two
//!   inventory sites of one install share it. Every action runs behind
//!   the temporary directory's check (the staging guard): owned by root or
//!   the identity, writable by others only when sticky, else
//!   `staging_failed` ([`LockFailure::UnsafeTmpDir`]).
//! - **Holder:** a `holder` file: a random token, the local `user@host`,
//!   pid, operation and the server's start time ([`HolderInfo`],
//!   [`LockHolder`]).
//! - **Busy:** [`SiteLock::acquire`] polls until `lock_wait` passed, then
//!   `site_locked`; each new holder seen is passed to the caller (to print
//!   it). Another account's entry at the lock's name (a sticky `/tmp`) is
//!   reported, never removed.
//! - **Heartbeat:** a lock is stale 30 minutes after it was taken or last
//!   refreshed (the directory's mtime). The executor calls
//!   [`SiteLock::keep`] when each step starts, between a read's `plugin
//!   list` and `REGULAR_PLUGINS`, before its command and before the
//!   verifying re-read, and before each staging call; at most
//!   every [`REFRESH_EVERY`] it refreshes the lock (`touch`, only while
//!   the token is this run's), else it is a no-op. A lock no longer this
//!   run's, or a refresh that failed, stops the site's remaining items
//!   (`site_locked`).
//! - **Release:** [`SiteLock::release`] removes the lock only while its
//!   token is this run's (a lock another run broke as stale and retook is
//!   left alone, with a warning); [`SiteLock::leave`] sends nothing, for a
//!   site with a command in flight (plan §6.4 Always-run: it expires as
//!   stale after 30 minutes).
//! - **Manual:** [`read`] and [`remove_shown`] (`apvm site unlock`, P7.4)
//!   remove only the lock that was shown: by its token, or, for a damaged
//!   one (a holder cut short by a full disk, or none), by its inodes and
//!   size, and only once it is over a minute old: until then another run may
//!   be taking it.
//!
//! Every call is one script run as the identity; a lock call is never
//! retried (taking a lock changes the site).

use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::{Instant, sleep};

use crate::error::{Error, Result};
use crate::inventory::ResolvedSite;
use crate::ops::apply::Heartbeat;
use crate::problem::{printable, quoted};
use crate::remote::call::{call_steps, last_line};
use crate::remote::lock::{
    LOCK_ABSENT, LOCK_BUSY, LOCK_CHANGED, LockCommand, LockOutput, is_written_by, lock_path, parse,
};
use crate::remote::staging::GUARD_REFUSED;
use crate::remote::steps::{StepOutput, Steps};
use crate::remote::{BoxFuture, HolderInfo, Identity, LockHolder, LockName, LockToken, Transport};
use crate::wp::probe::{self, SiteProbe};

/// How old a lock must be before another run of the same identity breaks
/// it (longer than any operation; the lock script's `-mmin +30`).
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);

/// The least time between two refreshes of a held lock
/// ([`SiteLock::keep`]). The executor keeps the lock when each step
/// starts, between an observation's `plugin list` and `REGULAR_PLUGINS`
/// reads, right before the command and before its verifying re-read, and
/// staging (P8.2) before its create and before each package's space
/// check, upload and verification, so no call starts more than this after
/// the lock's last refresh, and the lock's age never exceeds this plus
/// the longest single call: a command (300 s by default; an install or an
/// upload 900 s) or a site read with its retries (3 × 300 s plus 1 s and
/// 3 s of backoff = 904 s). With the default timeouts that is under
/// 2 min + 904 s ≈ 17 min, inside [`STALE_AFTER`]. A lock lost during a
/// read is caught at the next keep, before any command. A
/// `command_timeout_secs` raised so that one call (retries included)
/// outlasts 28 minutes can still have the lock broken as stale mid-call;
/// the next `keep` then stops the site. Refreshing costs one call at most
/// every 2 minutes.
pub const REFRESH_EVERY: Duration = Duration::from_secs(2 * 60);

/// How long [`SiteLock::acquire`] waits for a busy lock by default (the
/// CLI's `--lock-wait`).
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(60);

/// The longest wait for a busy lock a front end accepts (`--lock-wait`,
/// Node's `lockWaitSecs`): a day. A lock nobody refreshes is broken after
/// 30 minutes ([`STALE_AFTER`]); a longer wait only serves a run that keeps
/// its lock refreshed, and a bound keeps a typo from waiting forever.
pub const MAX_LOCK_WAIT_SECS: u32 = 86_400;

/// The first wait between two tries of a busy lock; it doubles up to
/// [`LAST_POLL`].
const FIRST_POLL: Duration = Duration::from_secs(1);
/// The longest wait between two tries of a busy lock.
const LAST_POLL: Duration = Duration::from_secs(5);

/// What the lock needs to know about a probed site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockSite {
    /// Who runs every lock command (the probe's identity).
    identity: Identity,
    /// The identity's uid (the lock's owner).
    uid: u32,
    /// The site's `remote_tmp_dir`.
    tmp: String,
    /// The lock's name.
    name: LockName,
    /// `<tmp>/<name>`, for messages.
    path: String,
    /// Each lock command's timeout.
    timeout: Duration,
}

impl LockSite {
    /// The lock of `site`, as `probe` found it: its identity and uid, its
    /// `remote_tmp_dir`, the name keyed on the plugins directory's physical
    /// path; the site's command timeout.
    ///
    /// # Arguments
    ///
    /// * `probe` - The site's probe
    /// * `site` - The site, resolved (the one probed)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] when `probe` is another site's, or the
    /// site's `remote_tmp_dir` (or the lock's path in it) breaks the
    /// temporary directory rule.
    pub fn new(probe: &SiteProbe, site: &ResolvedSite) -> Result<Self> {
        if probe.site_id != site.id {
            return Err(Error::InvalidInput {
                subject: "site lock".into(),
                problems: vec![crate::Problem::new(
                    "probe",
                    format!(
                        "probes site {}, not {}",
                        quoted(&probe.site_id),
                        quoted(&site.id)
                    ),
                )],
            });
        }
        let tmp = site.remote_tmp_dir.value.clone();
        let name = LockName::of(&probe.plugins_dir.path);
        let path = lock_path(&tmp, &name)?;
        Ok(Self {
            identity: probe.identity.identity.clone(),
            uid: probe.identity.uid,
            tmp,
            name,
            path,
            timeout: probe::site_timeout(site),
        })
    }

    /// The same site with another command timeout.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Each lock command's timeout
    #[must_use = "the builder returns the changed value"]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The lock's name.
    pub fn name(&self) -> &LockName {
        &self.name
    }

    /// The lock's path on the server.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Why the site lock could not be taken, read or removed, with its stable
/// code ([`LockFailure::code`]). Remote text is escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LockFailure {
    /// Another holder kept the lock for the whole wait (`site_locked`).
    #[error("the site lock {} is {}; gave up after {} s", quoted(path), busy(holder), waited.as_secs())]
    Busy {
        /// The lock's path.
        path: String,
        /// Who holds it (`None`: it was gone when it was to be read).
        holder: Option<LockHolder>,
        /// How long apvm waited.
        waited: Duration,
    },
    /// The temporary directory's check refused it (`staging_failed`: the
    /// same rule as staging's).
    #[error(
        "refusing to lock in {}{}; it must be owned by root or the site's identity, \
         and writable by other accounts only when sticky (as /tmp is)",
        quoted(dir),
        detail(line)
    )]
    UnsafeTmpDir {
        /// The site's `remote_tmp_dir`.
        dir: String,
        /// What the check printed, escaped.
        line: Option<String>,
    },
    /// A lock command failed (`site_locked`).
    #[error(
        "cannot {step} the site lock {}: exit status {status}{}",
        quoted(path),
        detail(line)
    )]
    Failed {
        /// The lock's path.
        path: String,
        /// `take`, `refresh`, `release` or `read`.
        step: &'static str,
        /// The script's exit status.
        status: i32,
        /// Its last stderr line, escaped.
        line: Option<String>,
    },
    /// The held lock is no longer this run's (`site_locked`): it was
    /// removed, or another holder has it (broken as stale and taken).
    #[error(
        "the site lock {} is no longer this run's: {}",
        quoted(path),
        lost(holder)
    )]
    Lost {
        /// The lock's path.
        path: String,
        /// Who holds it now (`None`: nobody, it is gone).
        holder: Option<LockHolder>,
    },
    /// The lock to remove has a holder of which no token could be read, but
    /// that is not known to have none (`site_locked`).
    #[error(
        "cannot remove the site lock {}: no token could be read from its holder, so it may be a \
         live run's; the next run removes it once it is 30 minutes old, or remove it by hand",
        quoted(path)
    )]
    Unidentified {
        /// The lock's path.
        path: String,
    },
    /// A lock command printed what apvm cannot read with certainty
    /// (`site_locked`).
    #[error(
        "cannot read what the site lock {}'s '{step}' printed: {reason}",
        quoted(path)
    )]
    Unreadable {
        /// The lock's path.
        path: String,
        /// `take`, `refresh`, `release` or `read`.
        step: &'static str,
        /// Why, escaped.
        reason: String,
    },
}

impl LockFailure {
    /// The stable code: `staging_failed` for an unsafe temporary directory
    /// (the rule staging applies to it), else `site_locked`.
    pub fn code(&self) -> crate::Code {
        match self {
            Self::UnsafeTmpDir { .. } => crate::Code::StagingFailed,
            _ => crate::Code::SiteLocked,
        }
    }

    /// The run whose lock was waited for in vain, when that lock is one a
    /// manual removal ([`remove_shown`]) could be about.
    ///
    /// # Returns
    ///
    /// `None` for any other failure, for an entry that is not the site
    /// identity's lock ([`LockHolder::mine`]: never removed), and for a lock
    /// that was gone when it was to be read. A lock that another run took
    /// during the wait has one: that run.
    pub fn holding_run(&self) -> Option<HoldingRun> {
        let Self::Busy {
            holder: Some(holder),
            ..
        } = self
        else {
            return None;
        };
        let run = || HoldingRun::new(holder.by.clone(), holder.pid);
        holder.mine.then(run)
    }
}

/// The run that held a site's lock when the wait for it ended
/// ([`LockFailure::holding_run`]). Nothing tells apvm whether it still works
/// or was interrupted and left its lock.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HoldingRun {
    /// Its `user@host`, of `[A-Za-z0-9._@+-]` only ([`HolderInfo::by`]).
    pub by: Option<String>,
    /// Its process id there.
    pub pid: Option<u32>,
}

impl HoldingRun {
    /// The run of process `pid` of `by`.
    ///
    /// # Arguments
    ///
    /// * `by` - Its `user@host`, if known. Dropped when apvm cannot have
    ///   written it: whoever can write on the server could otherwise put
    ///   words into the advice that names it
    /// * `pid` - Its process id, if known
    pub fn new(by: Option<String>, pid: Option<u32>) -> Self {
        let by = by.filter(|by| is_written_by(by));
        Self { by, pid }
    }
}

/// `held` (unknown holder) or the holder's description.
///
/// # Arguments
///
/// * `holder` - The holder, if read
fn busy(holder: &Option<LockHolder>) -> String {
    holder
        .as_ref()
        .map_or_else(|| "held".into(), ToString::to_string)
}

/// `it is gone`, or who holds the lock now.
///
/// # Arguments
///
/// * `holder` - The holder now, if any
fn lost(holder: &Option<LockHolder>) -> String {
    holder.as_ref().map_or_else(
        || "it is gone".into(),
        |holder| format!("it is {holder} now"),
    )
}

/// `: <line>` when there is one.
///
/// # Arguments
///
/// * `line` - An escaped line
fn detail(line: &Option<String>) -> String {
    line.as_ref()
        .map(|line| format!(": {line}"))
        .unwrap_or_default()
}

/// What the user should know about a site's lock, that does not fail the
/// site.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LockWarning {
    /// A stale lock of this identity (older than 30 minutes) was removed
    /// before this run took the lock.
    #[error("removed the stale site lock {} ({holder})", quoted(path))]
    StaleRemoved {
        /// The lock's path.
        path: String,
        /// What it said.
        holder: LockHolder,
    },
    /// A command may still be running on the site (plan §6.1 item 7), so
    /// apvm sent nothing more to it: the lock stays until it expires.
    #[error(
        "the site lock {} was left in place: {command} may still be running on the site; \
         it expires after 30 minutes",
        quoted(path)
    )]
    LeftInFlight {
        /// The lock's path.
        path: String,
        /// The command still running, quoted.
        command: String,
    },
    /// Taking the lock failed after its command was sent, so the lock may
    /// be this run's; nothing more was sent to release it.
    #[error(
        "the site lock {} may have been taken before the call failed; it expires after \
         30 minutes",
        quoted(path)
    )]
    MayRemain {
        /// The lock's path.
        path: String,
    },
    /// The lock could not be released; it expires after 30 minutes.
    #[error(
        "cannot release the site lock {}: {}; it expires after 30 minutes",
        quoted(path),
        printable(reason)
    )]
    ReleaseFailed {
        /// The lock's path.
        path: String,
        /// Why.
        reason: String,
    },
    /// The lock was gone before its release (another run removed it as
    /// stale: this run held it more than 30 minutes).
    #[error("the site lock {} was gone before its release", quoted(path))]
    Vanished {
        /// The lock's path.
        path: String,
    },
    /// Another holder's lock is at the lock's name now (this run's was
    /// removed as stale and taken again); it was left alone.
    #[error(
        "the site lock {} was not released: it is {} now",
        quoted(path),
        busy(holder)
    )]
    Replaced {
        /// The lock's path.
        path: String,
        /// Who holds it now, if read.
        holder: Option<LockHolder>,
    },
}

/// How a [`remove`] or [`remove_shown`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Removal {
    /// The lock was removed.
    Removed,
    /// There was no lock.
    Absent,
    /// Another holder's lock is there now, or the one shown changed; it was
    /// left alone.
    Changed(Option<LockHolder>),
    /// The entry at the lock's name is not this identity's directory
    /// (another account's, a link, a file); it was left alone.
    NotOurs(LockHolder),
}

/// The site lock, held by this run. Release it with [`SiteLock::release`],
/// or [`SiteLock::leave`] it after an in-flight command; a dropped (or
/// cancelled) lock stays on the server until it expires.
#[must_use = "a site lock must be released with SiteLock::release or left with SiteLock::leave"]
pub struct SiteLock<'t> {
    /// Where the site's server is.
    transport: &'t dyn Transport,
    /// The site.
    site: LockSite,
    /// This holder's token.
    token: LockToken,
    /// Findings so far.
    warnings: Vec<LockWarning>,
    /// When the lock was last known to be refreshed: the start of the
    /// call that took or refreshed it (so never later than its mtime).
    refreshed: Mutex<Instant>,
}

impl fmt::Debug for SiteLock<'_> {
    /// The site and the token (the transport has no `Debug`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiteLock")
            .field("site", &self.site)
            .field("token", &self.token)
            .field("warnings", &self.warnings)
            .field("refreshed", &self.refreshed)
            .finish_non_exhaustive()
    }
}

/// What one try to take the lock found.
enum Attempt {
    /// Taken.
    Taken,
    /// Another holder has it (`None`: it was gone when it was to be read).
    Busy(Option<LockHolder>),
}

impl<'t> SiteLock<'t> {
    /// Take `site`'s lock as `holder`, waiting up to `wait` while another
    /// holder has it.
    ///
    /// # Arguments
    ///
    /// * `transport` - Where the site's server is
    /// * `site` - The site
    /// * `holder` - Who takes it
    /// * `wait` - How long to wait for a busy lock (`ZERO`: one try)
    /// * `waiting` - Called with each new holder seen before a wait
    ///
    /// # Errors
    ///
    /// [`Error::Lock`]: `site_locked` ([`LockFailure::Busy`] after the
    /// wait, a failed or unreadable lock command), `staging_failed` (an
    /// unsafe temporary directory); a transport failure. After any error
    /// but a refused value or a lock that was never free, the lock may be
    /// this run's ([`may_remain`]).
    pub async fn acquire(
        transport: &'t dyn Transport,
        site: LockSite,
        holder: &HolderInfo,
        wait: Duration,
        waiting: &(dyn Fn(Option<&LockHolder>) + Sync),
    ) -> Result<Self> {
        let token = LockToken::random();
        let start = Instant::now();
        let mut delay = FIRST_POLL;
        let mut warnings = Vec::new();
        let mut seen: Option<Option<LockHolder>> = None;
        let taken = loop {
            let sent = Instant::now();
            let (attempt, broken) = try_take(transport, &site, &token, holder).await?;
            warnings.extend(broken.map(|holder| LockWarning::StaleRemoved {
                path: site.path.clone(),
                holder,
            }));
            let current = match attempt {
                Attempt::Taken => break sent,
                Attempt::Busy(current) => current,
            };
            let waited = start.elapsed();
            let Some(left) = wait.checked_sub(waited).filter(|left| !left.is_zero()) else {
                return Err(fail(LockFailure::Busy {
                    path: site.path.clone(),
                    holder: current,
                    waited,
                }));
            };
            if seen.as_ref() != Some(&current) {
                waiting(current.as_ref());
                seen = Some(current);
            }
            sleep(delay.min(left)).await;
            delay = (delay * 2).min(LAST_POLL);
        };
        Ok(Self {
            transport,
            site,
            token,
            warnings,
            refreshed: Mutex::new(taken),
        })
    }

    /// Keep the lock before a step: refresh it when
    /// [`REFRESH_EVERY`] passed since it was taken or last refreshed, else
    /// nothing is sent.
    ///
    /// # Errors
    ///
    /// [`LockFailure::Lost`] when the lock is gone or another holder's;
    /// any failure of the refresh (the lock cannot be confirmed as this
    /// run's). Either way the caller sends nothing more under it.
    pub async fn keep(&self) -> Result<()> {
        let last = *self
            .refreshed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.elapsed() < REFRESH_EVERY {
            return Ok(());
        }
        let sent = Instant::now();
        refresh(self.transport, &self.site, &self.token).await?;
        *self
            .refreshed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = sent;
        Ok(())
    }

    /// The lock's site.
    pub fn site(&self) -> &LockSite {
        &self.site
    }

    /// The findings so far (a stale lock removed).
    pub fn warnings(&self) -> &[LockWarning] {
        &self.warnings
    }

    /// Remove the lock, if it is still this run's.
    ///
    /// # Returns
    ///
    /// Every finding of this lock, with one about the release last when it
    /// did not remove the lock (failed, gone, replaced).
    pub async fn release(self) -> Vec<LockWarning> {
        let mut warnings = self.warnings;
        let path = self.site.path.clone();
        let warning = match remove(self.transport, &self.site, &self.token).await {
            Ok(Removal::Removed) => None,
            Ok(Removal::Absent) => Some(LockWarning::Vanished { path }),
            Ok(Removal::Changed(holder)) => Some(LockWarning::Replaced { path, holder }),
            Ok(Removal::NotOurs(holder)) => Some(LockWarning::Replaced {
                path,
                holder: Some(holder),
            }),
            Err(error) => Some(LockWarning::ReleaseFailed {
                path,
                reason: error.to_string(),
            }),
        };
        warnings.extend(warning);
        warnings
    }

    /// Leave the lock in place without sending anything: `command` may
    /// still be running on the site (plan §6.4 Always-run).
    ///
    /// # Arguments
    ///
    /// * `command` - The command in flight, quoted
    ///
    /// # Returns
    ///
    /// Every finding of this lock, [`LockWarning::LeftInFlight`] last.
    pub fn leave(self, command: impl Into<String>) -> Vec<LockWarning> {
        let mut warnings = self.warnings;
        warnings.push(LockWarning::LeftInFlight {
            path: self.site.path,
            command: command.into(),
        });
        warnings
    }
}

impl Heartbeat for SiteLock<'_> {
    /// [`SiteLock::keep`], its error as text.
    fn beat(&self) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move { self.keep().await.map_err(|error| error.to_string()) })
    }
}

/// One try to take the lock.
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
/// * `token` - This holder's token
/// * `holder` - Who takes it
///
/// # Returns
///
/// Whether it was taken, and the stale lock removed on the way, if any.
async fn try_take(
    transport: &dyn Transport,
    site: &LockSite,
    token: &LockToken,
    holder: &HolderInfo,
) -> Result<(Attempt, Option<LockHolder>)> {
    let step = "take";
    let command = LockCommand::Acquire { token, holder };
    let (status, output) = run(transport, site, command, step).await?;
    let attempt = match status {
        0 => Attempt::Taken,
        LOCK_BUSY => Attempt::Busy(output.current),
        status => return Err(unexpected(site, step, status)),
    };
    Ok((attempt, output.broken))
}

/// Describe `site`'s lock.
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
///
/// # Returns
///
/// The lock, or `None` when there is none.
///
/// # Errors
///
/// [`Error::Lock`] (a failed or unreadable command, an unsafe temporary
/// directory); a transport failure.
pub async fn read(transport: &dyn Transport, site: &LockSite) -> Result<Option<LockHolder>> {
    let step = "read";
    let (status, output) = run(transport, site, LockCommand::Read, step).await?;
    match status {
        0 => output
            .current
            .map(Some)
            .ok_or_else(|| unreadable(site, step, "no lock described")),
        LOCK_ABSENT => Ok(None),
        status => Err(unexpected(site, step, status)),
    }
}

/// Refresh the age of `site`'s lock while its token is `token`.
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
/// * `token` - This holder's token
///
/// # Errors
///
/// [`LockFailure::Lost`] when the lock is gone or another holder's;
/// [`Error::Lock`] (a failed or unreadable command, an unsafe temporary
/// directory); a transport failure.
async fn refresh(transport: &dyn Transport, site: &LockSite, token: &LockToken) -> Result<()> {
    let step = "refresh";
    let (status, output) = run(transport, site, LockCommand::Refresh { token }, step).await?;
    let holder = match status {
        0 => return Ok(()),
        LOCK_ABSENT => None,
        LOCK_BUSY | LOCK_CHANGED => output.current,
        status => return Err(unexpected(site, step, status)),
    };
    Err(fail(LockFailure::Lost {
        path: site.path.clone(),
        holder,
    }))
}

/// Why [`remove_shown`] would refuse `shown` whatever is there now, for a
/// caller that asks before it removes: nothing tells it from another lock.
///
/// # Arguments
///
/// * `shown` - The lock [`read`] returned
///
/// # Returns
///
/// `None` for one that can be told, and for an entry that is not the
/// identity's directory ([`LockHolder::mine`], [`Removal::NotOurs`]).
pub fn refusal(shown: &LockHolder) -> Option<LockFailure> {
    let told = shown.seen.is_some() || shown.token().is_some();
    (shown.mine && !told).then(|| unidentified(shown))
}

/// [`LockFailure::Unidentified`] for the lock `shown`.
///
/// # Arguments
///
/// * `shown` - The lock
fn unidentified(shown: &LockHolder) -> LockFailure {
    LockFailure::Unidentified {
        path: shown.path.clone(),
    }
}

/// Remove `site`'s lock if it is still the one `shown`.
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
/// * `shown` - The lock [`read`] returned
///
/// # Errors
///
/// Those of [`remove`]; a damaged lock that may be another run's, being taken
/// ([`LockFailure::Failed`]); that of [`refusal`] (nothing sent).
pub async fn remove_shown(
    transport: &dyn Transport,
    site: &LockSite,
    shown: &LockHolder,
) -> Result<Removal> {
    let command = match (&shown.seen, shown.token()) {
        (Some(seen), _) => LockCommand::RemoveDamaged { seen },
        (None, Some(token)) => LockCommand::Remove { token },
        (None, None) if !shown.mine => return Ok(Removal::NotOurs(shown.clone())),
        (None, None) => return Err(fail(unidentified(shown))),
    };
    remove_with(transport, site, command).await
}

/// Remove `site`'s lock when its holder's token is `token` (one without a
/// valid token needs [`remove_shown`]).
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
/// * `token` - The token the lock must have
///
/// # Errors
///
/// [`Error::Lock`] (a failed or unreadable command, an unsafe temporary
/// directory); a transport failure.
pub async fn remove(
    transport: &dyn Transport,
    site: &LockSite,
    token: &LockToken,
) -> Result<Removal> {
    remove_with(transport, site, LockCommand::Remove { token }).await
}

/// Run a removal `command` and read how it ended.
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
/// * `command` - [`LockCommand::Remove`] or [`LockCommand::RemoveDamaged`]
///
/// # Errors
///
/// Those of [`remove`].
async fn remove_with(
    transport: &dyn Transport,
    site: &LockSite,
    command: LockCommand<'_>,
) -> Result<Removal> {
    let step = "release";
    let (status, output) = run(transport, site, command, step).await?;
    match status {
        0 => Ok(Removal::Removed),
        LOCK_ABSENT => Ok(Removal::Absent),
        LOCK_CHANGED => Ok(Removal::Changed(output.current)),
        LOCK_BUSY => output
            .current
            .map(Removal::NotOurs)
            .ok_or_else(|| unreadable(site, step, "no lock described")),
        status => Err(unexpected(site, step, status)),
    }
}

/// Whether the lock may be this run's after [`SiteLock::acquire`] failed
/// with `error`, so it may remain until it expires: its command was sent
/// and may have run (a transport failure, output apvm cannot read), or
/// the take reported a lock it left in place (a holder it could not
/// write: its line ends `; it expires after 30 minutes`). Not after a refused value (nothing sent), a
/// busy lock, or any other failure the command reported.
///
/// # Arguments
///
/// * `error` - The error
pub fn may_remain(error: &Error) -> bool {
    match error {
        Error::Lock(failure) => match &**failure {
            LockFailure::Unreadable { .. } => true,
            LockFailure::Failed {
                line: Some(line), ..
            } => line.starts_with("left ") && line.ends_with(LEFT_SUFFIX),
            _ => false,
        },
        Error::InvalidInput { .. } => false,
        _ => true,
    }
}

/// How the lock script's last line ends when it left a lock it took but
/// could not finish (`apvm: left <path>; it expires after 30 minutes`).
const LEFT_SUFFIX: &str = "; it expires after 30 minutes";

/// Run one lock command and read its output.
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site
/// * `command` - The command
/// * `step` - Its name, for messages
///
/// # Returns
///
/// Its exit status and what it printed.
///
/// # Errors
///
/// A transport failure; [`LockFailure::UnsafeTmpDir`] when the check
/// refused the temporary directory; [`LockFailure::Failed`] for any status
/// but 0 and the lock's own ([`LOCK_BUSY`], [`LOCK_ABSENT`],
/// [`LOCK_CHANGED`]); [`LockFailure::Unreadable`] for output that is not
/// the lock's grammar.
async fn run(
    transport: &dyn Transport,
    site: &LockSite,
    command: LockCommand<'_>,
    step: &'static str,
) -> Result<(i32, LockOutput)> {
    let statement = command.statement(&site.identity, site.uid, &site.tmp, &site.name)?;
    let outputs = call_steps(transport, Steps::new(statement, []), site.timeout)
        .await?
        .map_err(|error| unreadable(site, step, &error.to_string()))?;
    let [output] = outputs.as_slice() else {
        let reason = format!("{} outputs instead of 1", outputs.len());
        return Err(unreadable(site, step, &reason));
    };
    checked(site, step, output)
}

/// The status and description of a lock command's `output`, or the
/// failure it reports.
///
/// # Arguments
///
/// * `site` - The site
/// * `step` - The command's name
/// * `output` - Its output
fn checked(site: &LockSite, step: &'static str, output: &StepOutput) -> Result<(i32, LockOutput)> {
    match output.status {
        GUARD_REFUSED => Err(fail(LockFailure::UnsafeTmpDir {
            dir: site.tmp.clone(),
            line: guard_line(&output.stderr),
        })),
        0 | LOCK_BUSY | LOCK_ABSENT | LOCK_CHANGED => {
            let parsed = parse(&output.stdout)
                .ok_or_else(|| unreadable(site, step, &excerpt(&output.stdout)))?
                .identified(site.uid)
                .at(&site.path);
            Ok((output.status, parsed))
        }
        status => Err(fail(LockFailure::Failed {
            path: site.path.clone(),
            step,
            status,
            line: guard_line(&output.stderr),
        })),
    }
}

/// A status this step does not expect (such as [`LOCK_CHANGED`] from
/// `take`), as a failure.
///
/// # Arguments
///
/// * `site` - The site
/// * `step` - The command's name
/// * `status` - Its exit status
fn unexpected(site: &LockSite, step: &'static str, status: i32) -> Error {
    fail(LockFailure::Failed {
        path: site.path.clone(),
        step,
        status,
        line: None,
    })
}

/// [`LockFailure::Unreadable`] as an error.
///
/// # Arguments
///
/// * `site` - The site
/// * `step` - The command's name
/// * `reason` - Why
fn unreadable(site: &LockSite, step: &'static str, reason: &str) -> Error {
    fail(LockFailure::Unreadable {
        path: site.path.clone(),
        step,
        reason: printable(reason),
    })
}

/// The start of what a command printed, quoted, for a message.
///
/// # Arguments
///
/// * `stdout` - What it printed
fn excerpt(stdout: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(stdout).chars().take(120).collect();
    format!("unexpected output {}", quoted(&text))
}

/// The last stderr line of a guarded script, without the `apvm: ` prefix
/// of its own messages.
///
/// # Arguments
///
/// * `stderr` - Its stderr
fn guard_line(stderr: &[u8]) -> Option<String> {
    last_line(stderr).map(|line| match line.strip_prefix("apvm: ") {
        Some(rest) => rest.to_string(),
        None => line,
    })
}

/// A [`LockFailure`] as an error.
///
/// # Arguments
///
/// * `failure` - The failure
fn fail(failure: LockFailure) -> Error {
    Error::Lock(Box::new(failure))
}

/// This process as a lock holder doing `operation`: the local `user@host`
/// (`USER`, `LOGNAME` or `USERNAME`; the host name from `uname`, or
/// `COMPUTERNAME` on Windows) and the process id.
///
/// # Arguments
///
/// * `operation` - What it does, such as `activate`
pub fn local_holder(operation: &'static str) -> HolderInfo {
    let user = ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    HolderInfo::new(
        &user_at_host(user, host_name()),
        std::process::id(),
        operation,
    )
}

/// `user@host`, `unknown` for a part that is not known.
///
/// # Arguments
///
/// * `user` - The user name, if known
/// * `host` - The host name, if known
fn user_at_host(user: Option<String>, host: Option<String>) -> String {
    format!(
        "{}@{}",
        user.as_deref().unwrap_or("unknown"),
        host.as_deref().unwrap_or("unknown")
    )
}

/// This machine's host name (`uname`'s node name), if readable.
#[cfg(unix)]
fn host_name() -> Option<String> {
    let uname = rustix::system::uname();
    let name = uname.nodename().to_string_lossy().into_owned();
    (!name.is_empty()).then_some(name)
}

/// This machine's host name (`COMPUTERNAME`), if set.
#[cfg(not(unix))]
fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests;

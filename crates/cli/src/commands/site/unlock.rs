//! `apvm site unlock <ID> [-y] [--json]`: remove a stuck site lock (plan §5.2,
//! §6.13, P7.4).
//!
//! ```text
//! Reading  ─ probe + read the lock (as the identity) ─► none: "Site 'x' has no lock." (exit 0)
//! Shown    ─ "Site 'x' is locked: held by 'u@h' (uid 33, pid 42, activate) since …"
//!          ─ not the identity's lock directory ─► left alone, site_locked (exit 1), nothing asked
//!          ─ its token cannot be read: maybe a live run's ─► the same
//! Gate     ─ -y, or a terminal's yes ─ declined: "Aborted. Nothing changed." (exit 0)
//!                                    ─ no terminal: confirmation_required (exit 1)
//! Removing ─ only the lock shown ─► removed / already gone (exit 0)
//!                                ─► replaced or not the identity's: left alone, site_locked (exit 1)
//!                                ─► damaged and maybe being taken: left alone, site_locked (exit 1)
//! ```
//!
//! The lock is removed as the identity, by its token (a damaged one, which
//! has none, by what `apvm-sites` saw of it and its age), so a lock taken by another run
//! while the question was open is never removed. A lock of
//! another account (sticky `/tmp`), or anything but a lock directory at
//! its name, is left to its owner or an administrator: refused as soon as
//! it is read, before any question (the removal script refuses it too).
//!
//! With `--json` the `Shown` line goes to stderr, and each way it ends is one
//! document: [`UnlockJson`] for the five outcomes, else `aborted` or the
//! caller's `error`. The lock shown is a [`LOCK_HOLDER`] notice in those
//! whose `holder` is not it.

use std::cell::RefCell;

use apvm_sites::ops::lock::{LockFailure, Removal, refusal};
use apvm_sites::remote::{LockHolder, SshOptions};
use apvm_sites::{Inventory, NullReporter, PluginHints, SessionOptions, SiteManager};
use clap::Args;
use serde::Serialize;

use super::current;
use crate::commands::inventory::{
    Console, Failure, HINT, confirm_change, json_document, load, show_aborted,
};
use crate::commands::remote::LocalFuture;
use std::path::Path;

/// Arguments for `apvm site unlock`.
#[derive(Args, Debug)]
pub(super) struct UnlockArgs {
    /// Id of the site whose lock to remove
    id: String,
    /// Skip the confirmation prompt (required when stdin is not a terminal)
    #[arg(short = 'y', long = "yes")]
    yes: bool,
    /// Print how it ended as JSON
    #[arg(long)]
    pub(super) json: bool,
}

/// A lock as it was shown: its description, and a handle the
/// [`SiteLocks`] that read it knows it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownLock {
    /// What the confirmation shows (`held by 'u@h' (uid 33, …)`).
    pub text: String,
    /// Whether it is the identity's own lock directory
    /// ([`LockHolder::mine`]): anything else is never removed.
    pub mine: bool,
    /// Why removing it would be refused whatever is there by then
    /// ([`refusal`]), so nothing is asked.
    pub refusal: Option<LockFailure>,
    /// The reader's handle for it.
    pub key: usize,
}

/// How a removal ended, holders as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlocked {
    /// The lock shown was removed.
    Removed,
    /// There was no lock any more.
    Absent,
    /// Another holder's lock is there now (its description, when read);
    /// it was left alone.
    Changed(Option<String>),
    /// The entry at the lock's name is not the identity's lock directory
    /// (its description); it was left alone.
    NotOurs(String),
}

impl From<Removal> for Unlocked {
    /// The removal, holders described.
    fn from(removal: Removal) -> Self {
        let text = |holder: &LockHolder| holder.to_string();
        match removal {
            Removal::Removed => Self::Removed,
            Removal::Absent => Self::Absent,
            Removal::Changed(holder) => Self::Changed(holder.as_ref().map(text)),
            Removal::NotOurs(holder) => Self::NotOurs(text(&holder)),
            // A removal this build does not know: nothing is claimed.
            other => Self::Changed(Some(format!("{other:?}"))),
        }
    }
}

/// Reads and removes site locks: the inventory's sites over SSH, a fake in
/// tests.
pub trait SiteLocks {
    /// Site `site`'s lock (plan §6.13): probe it, then read the lock as the
    /// identity; `None` when it has none.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    fn holder<'a>(
        &'a self,
        site: &'a str,
    ) -> LocalFuture<'a, apvm_sites::Result<Option<ShownLock>>>;

    /// Remove `site`'s lock if it is still `shown`.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `shown` - The lock [`SiteLocks::holder`] returned
    fn unlock<'a>(
        &'a self,
        site: &'a str,
        shown: &'a ShownLock,
    ) -> LocalFuture<'a, apvm_sites::Result<Unlocked>>;
}

/// The real [`SiteLocks`]: a [`SiteManager`] of the inventory (strict host
/// keys, shared connections in the control directory).
pub struct ManagerLocks {
    /// The manager.
    manager: SiteManager,
    /// The locks read so far, by [`ShownLock::key`].
    read: RefCell<Vec<LockHolder>>,
}

impl ManagerLocks {
    /// Locks of `inventory`'s sites, connecting with `ssh`.
    ///
    /// # Arguments
    ///
    /// * `inventory` - The inventory
    /// * `ssh` - How to connect
    ///
    /// # Errors
    ///
    /// None expected: empty plugin hints are always valid.
    pub fn new(inventory: Inventory, ssh: SshOptions) -> apvm_sites::Result<Self> {
        let hints = PluginHints::new(Vec::new())?;
        Ok(Self {
            manager: SiteManager::new(inventory, hints, SessionOptions::new(ssh)),
            read: RefCell::new(Vec::new()),
        })
    }
}

impl SiteLocks for ManagerLocks {
    fn holder<'a>(
        &'a self,
        site: &'a str,
    ) -> LocalFuture<'a, apvm_sites::Result<Option<ShownLock>>> {
        Box::pin(async move {
            let Some(holder) = self.manager.lock_holder(site, &NullReporter).await? else {
                return Ok(None);
            };
            let mut read = self.read.borrow_mut();
            read.push(holder.clone());
            Ok(Some(ShownLock {
                text: holder.to_string(),
                mine: holder.mine,
                refusal: refusal(&holder),
                key: read.len() - 1,
            }))
        })
    }

    fn unlock<'a>(
        &'a self,
        site: &'a str,
        shown: &'a ShownLock,
    ) -> LocalFuture<'a, apvm_sites::Result<Unlocked>> {
        Box::pin(async move {
            let holder = self.read.borrow().get(shown.key).cloned();
            let Some(holder) = holder else {
                // Not a lock this reader showed: nothing is removed.
                return Ok(Unlocked::Changed(None));
            };
            let removal = self.manager.unlock(site, &holder, &NullReporter).await?;
            Ok(removal.into())
        })
    }
}

/// `apvm site unlock`: show the lock, refuse one that is not the
/// identity's, confirm (unless `-y`), remove only that lock.
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `args` - The arguments
/// * `console` - Where output goes and the question is asked
/// * `locks` - Makes the lock reader from the loaded inventory
///
/// # Errors
///
/// An unreadable inventory or unknown site (before connecting); the
/// probe's or the lock command's failure; [`Failure::ConfirmationRequired`]
/// without a terminal; [`ShownLock::refusal`] (before asking);
/// [`Failure::NotDone`] (`site_locked`) when the lock is not the identity's
/// (before asking) or was replaced.
pub(super) async fn unlock(
    path: &Path,
    args: &UnlockArgs,
    console: &mut Console<'_>,
    locks: impl FnOnce(Inventory) -> Result<Box<dyn SiteLocks>, Failure>,
) -> Result<(), Failure> {
    let inventory = load(path, console)?;
    current(&inventory, &args.id)?;
    let locks = locks(inventory)?;
    let id = args.id.as_str();
    let Some(shown) = locks.holder(id).await? else {
        return report_no_lock(args, console);
    };
    show_holder(args, &shown, console);
    if !shown.mine {
        // Asking would be pointless: the removal would refuse it anyway.
        let not_ours = Unlocked::NotOurs(shown.text.clone());
        return report(args, &shown, &not_ours, console);
    }
    let ended = match &shown.refusal {
        Some(failure) => Err(apvm_sites::Error::Lock(Box::new(failure.clone())).into()),
        None => remove_shown(locks.as_ref(), args, &shown, console).await,
    };
    if args.json && !matches!(ended, Ok(Some(Unlocked::Removed | Unlocked::Absent))) {
        // The document that follows has no `holder`, or another one's.
        console.note(LOCK_HOLDER, &shown.text);
    }
    match ended? {
        Some(unlocked) => report(args, &shown, &unlocked, console),
        None => show_aborted("site unlock", args.json, console),
    }
}

/// The notice kind of the lock that was shown.
const LOCK_HOLDER: &str = "lock_holder";

/// Tell what holds the lock, before anything is asked or removed; with
/// `--json` on stderr.
///
/// # Arguments
///
/// * `args` - The arguments
/// * `shown` - The lock
/// * `console` - Where it goes
fn show_holder(args: &UnlockArgs, shown: &ShownLock, console: &mut Console<'_>) {
    let line = format!("Site '{}' is locked: {}.\n", args.id, shown.text);
    if args.json {
        (console.err)(&line);
    } else {
        console.print(&line);
    }
}

/// Confirm (unless `-y`), then remove the lock shown.
///
/// # Arguments
///
/// * `locks` - What read it
/// * `args` - The arguments
/// * `shown` - The lock
/// * `console` - Where the question is asked
///
/// # Returns
///
/// How the removal ended; `None` when the user declined.
///
/// # Errors
///
/// Those of [`confirm_change`]; the lock command's failure, after which the
/// lock may be gone (the connection can drop right after the removal).
async fn remove_shown(
    locks: &dyn SiteLocks,
    args: &UnlockArgs,
    shown: &ShownLock,
    console: &mut Console<'_>,
) -> Result<Option<Unlocked>, Failure> {
    let id = args.id.as_str();
    let unanswerable = || {
        format!(
            "not removing the lock of site '{id}': it needs a confirmation, and stdin is not a \
             terminal; pass -y (--yes) to remove it without asking"
        )
    };
    let question = format!("Remove this lock of site '{id}'?");
    if !confirm_change(console, args.yes, &question, unanswerable)? {
        return Ok(None);
    }
    Ok(Some(locks.unlock(id, shown).await?))
}

/// Report that there is no lock (exit 0).
///
/// # Arguments
///
/// * `args` - The arguments
/// * `console` - Where it goes
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
fn report_no_lock(args: &UnlockArgs, console: &mut Console<'_>) -> Result<(), Failure> {
    let id = args.id.as_str();
    if args.json {
        let document = json_document(&UnlockJson {
            ok: true,
            site: id,
            outcome: "no_lock",
            holder: None,
        })?;
        console.show(&document, true);
    } else {
        console.print(&format!("Site '{id}' has no lock: nothing to remove.\n"));
    }
    Ok(())
}

/// Report how the removal ended and decide the exit.
///
/// # Arguments
///
/// * `args` - The arguments
/// * `shown` - The lock that was shown
/// * `unlocked` - How it ended
/// * `console` - Where the report goes
///
/// # Errors
///
/// [`Failure::NotDone`] (`site_locked`) when nothing was removed because
/// the lock changed or is not the identity's (its document is printed);
/// [`Failure::Json`] when serialization fails (not expected).
fn report(
    args: &UnlockArgs,
    shown: &ShownLock,
    unlocked: &Unlocked,
    console: &mut Console<'_>,
) -> Result<(), Failure> {
    let said = sentence(&args.id, unlocked);
    if let Err(refusal) = &said {
        console.note_once(HINT, refusal.hint);
    }
    if args.json {
        console.show(
            &json_document(&UnlockJson::new(&args.id, shown, unlocked))?,
            true,
        );
    } else if let Ok(done) = &said {
        console.print(done);
    }
    said.map(drop).map_err(|refusal| Failure::NotDone {
        message: refusal.message,
        code: apvm_sites::Code::SiteLocked.as_str(),
    })
}

/// Why a lock was left alone.
struct Refusal {
    /// The whole sentence, `hint` included.
    message: String,
    /// What to do about it.
    hint: &'static str,
}

/// What to do about a lock that was replaced since it was shown.
const CHANGED_HINT: &str = "run the command again to see it";

/// What to do about a lock that is not the site identity's.
const NOT_OURS_HINT: &str = "its owner or an administrator must remove it";

/// How the removal ended, for people: the line to print, or why nothing was
/// removed.
///
/// # Arguments
///
/// * `id` - The site id
/// * `unlocked` - How it ended
fn sentence(id: &str, unlocked: &Unlocked) -> Result<String, Refusal> {
    match unlocked {
        Unlocked::Removed => Ok(format!("Removed the lock of site '{id}'.\n")),
        Unlocked::Absent => Ok(format!(
            "The lock of site '{id}' was already gone: nothing removed.\n"
        )),
        Unlocked::Changed(now) => {
            let now = now.as_deref().unwrap_or("held by another run");
            Err(Refusal {
                message: format!(
                    "the lock of site '{id}' changed since it was shown (now {now}); nothing \
                     removed: {CHANGED_HINT}"
                ),
                hint: CHANGED_HINT,
            })
        }
        Unlocked::NotOurs(holder) => Err(Refusal {
            message: format!(
                "the entry at the lock of site '{id}' is not the site identity's lock ({holder}); \
                 nothing removed: {NOT_OURS_HINT}"
            ),
            hint: NOT_OURS_HINT,
        }),
    }
}

/// `--json` body of `site unlock`.
#[derive(Serialize)]
struct UnlockJson<'a> {
    /// Whether the site is without the lock shown, or had none.
    ok: bool,
    /// The site id.
    site: &'a str,
    /// How it ended.
    outcome: &'static str,
    /// Who holds the lock left alone, else who held the one shown (`None`:
    /// no lock, or its holder could not be read).
    holder: Option<&'a str>,
}

impl<'a> UnlockJson<'a> {
    /// How the removal of a lock ended.
    ///
    /// # Arguments
    ///
    /// * `id` - The site id
    /// * `shown` - The lock that was shown
    /// * `unlocked` - How it ended
    fn new(id: &'a str, shown: &'a ShownLock, unlocked: &'a Unlocked) -> Self {
        let (ok, outcome, holder) = match unlocked {
            Unlocked::Removed => (true, "removed", Some(shown.text.as_str())),
            Unlocked::Absent => (true, "already_gone", Some(shown.text.as_str())),
            Unlocked::Changed(now) => (false, "changed", now.as_deref()),
            Unlocked::NotOurs(now) => (false, "not_ours", Some(now.as_str())),
        };
        Self {
            ok,
            site: id,
            outcome,
            holder,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

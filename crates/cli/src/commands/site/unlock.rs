//! `apvm site unlock <ID> [-y]`: remove a stuck site lock (plan §5.2,
//! §6.13, P7.4).
//!
//! ```text
//! Reading  ─ probe + read the lock (as the identity) ─► none: "Site 'x' has no lock." (exit 0)
//! Shown    ─ "Site 'x' is locked: held by 'u@h' (uid 33, pid 42, activate) since …"
//!          ─ not the identity's lock directory ─► left alone, site_locked (exit 1), nothing asked
//! Gate     ─ -y, or a terminal's yes ─ declined: "Aborted. Nothing changed." (exit 0)
//!                                    ─ no terminal: confirmation_required (exit 1)
//! Removing ─ only the lock shown (its token) ─► removed / already gone (exit 0)
//!                                            ─► replaced or not the identity's: left alone, site_locked (exit 1)
//! ```
//!
//! The lock is removed as the identity, by token, so a lock taken by
//! another run while the question was open is never removed. A lock of
//! another account (sticky `/tmp`), or anything but a lock directory at
//! its name, is left to its owner or an administrator: refused as soon as
//! it is read, before any question (the removal script refuses it too).

use std::cell::RefCell;

use apvm_sites::ops::lock::Removal;
use apvm_sites::remote::{LockHolder, SshOptions};
use apvm_sites::{Inventory, NullReporter, PluginHints, SessionOptions, SiteManager};
use clap::Args;

use super::current;
use crate::commands::inventory::{ABORTED, Console, Failure, HINT, confirm_change, load};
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

    /// Remove `site`'s lock if it is still `shown` (by token).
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
/// without a terminal; [`Failure::NotDone`] (`site_locked`) when the lock
/// is not the identity's (before asking) or was replaced.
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
        console.print(&format!("Site '{id}' has no lock: nothing to remove.\n"));
        return Ok(());
    };
    console.print(&format!("Site '{id}' is locked: {}.\n", shown.text));
    if !shown.mine {
        // Asking would be pointless: the removal would refuse it anyway.
        return report(id, &Unlocked::NotOurs(shown.text), console);
    }
    let refusal = || {
        format!(
            "not removing the lock of site '{id}': it needs a confirmation, and stdin is not a \
             terminal; pass -y (--yes) to remove it without asking"
        )
    };
    let question = format!("Remove this lock of site '{id}'?");
    if !confirm_change(console, args.yes, &question, refusal)? {
        console.print(ABORTED);
        return Ok(());
    }
    let unlocked = locks.unlock(id, &shown).await?;
    report(id, &unlocked, console)
}

/// What to do about a lock that was replaced since it was shown.
const CHANGED_HINT: &str = "run the command again to see it";

/// What to do about a lock that is not the site identity's.
const NOT_OURS_HINT: &str = "its owner or an administrator must remove it";

/// Print how the removal ended and decide the exit.
///
/// # Arguments
///
/// * `id` - The site id
/// * `unlocked` - How it ended
/// * `console` - Where it goes
///
/// # Errors
///
/// [`Failure::NotDone`] (`site_locked`) when nothing was removed because
/// the lock changed or is not the identity's.
fn report(id: &str, unlocked: &Unlocked, console: &mut Console<'_>) -> Result<(), Failure> {
    let refused = |message: String| Failure::NotDone {
        message,
        code: apvm_sites::Code::SiteLocked.as_str(),
    };
    match unlocked {
        Unlocked::Removed => console.print(&format!("Removed the lock of site '{id}'.\n")),
        Unlocked::Absent => console.print(&format!(
            "The lock of site '{id}' was already gone: nothing removed.\n"
        )),
        Unlocked::Changed(now) => {
            console.note_once(HINT, CHANGED_HINT);
            let now = now.as_deref().unwrap_or("held by another run");
            return Err(refused(format!(
                "the lock of site '{id}' changed since it was shown (now {now}); nothing \
                 removed: {CHANGED_HINT}"
            )));
        }
        Unlocked::NotOurs(holder) => {
            console.note_once(HINT, NOT_OURS_HINT);
            return Err(refused(format!(
                "the entry at the lock of site '{id}' is not the site identity's lock ({holder}); \
                 nothing removed: {NOT_OURS_HINT}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;

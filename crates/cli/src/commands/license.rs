//! `apvm license` — the WP Rocket licenses stored on this machine
//! ([`LicenseStore`]).
//!
//! ```text
//! apvm license add <NAME> [--email <EMAIL>] [--key-stdin] [--replace]
//! apvm license edit <NAME> [--email <EMAIL>] [--name <NEW_NAME>] [--new-key] [--key-stdin]
//! apvm license list
//! apvm license show <NAME>
//! apvm license remove <NAME> [-y]
//! ```
//!
//! The key is never printed, in no form, and is not accepted as an argument:
//! those end up in the shell history and in `ps`. What is typed as a name may
//! be a key in the wrong place, so a name is repeated only once it is stored
//! or was accepted; [`crate::usage`] does the same for arguments clap refuses.

use std::ffi::OsString;
use std::path::Path;

use apvm_core::{License, LicenseError, LicenseStore};
use clap::{Args, Subcommand};

use super::inventory::{
    ABORTED, Console, Failure, HINT, confirm_change, field_table, show_aborted, table,
};
use super::json::Reply;
use edit::EditArgs;
use input::{Input, TerminalInput};

mod edit;
mod input;
mod json;
#[cfg(test)]
mod tests;

/// Code of a license file that could not be read, locked or written.
const LICENSE_FAILED: &str = "license_failed";

/// What `list` says when nothing is stored.
const NO_LICENSES: &str = "No licenses stored. Add one: apvm license add <NAME>";

/// Arguments for `apvm license`.
#[derive(Args, Debug)]
pub struct LicenseArgs {
    /// What to do with the licenses.
    #[command(subcommand)]
    action: LicenseAction,
}

/// `apvm license` subcommands.
#[derive(Subcommand, Debug)]
enum LicenseAction {
    /// Store a license; asks for its key without showing it
    Add(AddArgs),
    /// Change a stored license: its email, its key or its name
    Edit(EditArgs),
    /// List the stored licenses, without their keys
    List,
    /// Show a stored license, without its key
    Show(ShowArgs),
    /// Remove a stored license
    Remove(RemoveArgs),
}

/// Arguments for `apvm license add`. No value parser on the name or the
/// email: clap would quote a refused value.
#[derive(Args, Debug)]
struct AddArgs {
    /// A name of your own choice for this license, such as 'reseller'. It only tells your licenses apart; it is not a type of license (lowercase letters, digits, '.', '_' and '-')
    name: String,
    /// The email address the license was bought with (asked for when left out)
    #[arg(long)]
    email: Option<String>,
    /// Read the key from stdin, as one line, for scripts (a terminal is asked instead)
    #[arg(long)]
    key_stdin: bool,
    /// Replace the license stored under this name
    #[arg(long)]
    replace: bool,
}

/// Arguments for `apvm license show`.
#[derive(Args, Debug)]
struct ShowArgs {
    /// The license's name ('apvm license list' shows them)
    name: String,
}

/// Arguments for `apvm license remove`.
#[derive(Args, Debug)]
struct RemoveArgs {
    /// The license's name ('apvm license list' shows them)
    name: String,
    /// Skip the confirmation prompt (required when stdin is not a terminal)
    #[arg(short = 'y', long = "yes")]
    yes: bool,
}

/// What a command did.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// `add` stored `license`.
    Saved {
        /// The license.
        license: License,
        /// Whether it took the place of one of the same name.
        replaced: bool,
    },
    /// `edit` was given these values for a license.
    Edited {
        /// The license as it is now.
        license: License,
        /// Its name before.
        old_name: String,
        /// What changed: of `name`, `email` and `key`, in this order. Empty
        /// when all was so already, and nothing was written.
        changed: Vec<&'static str>,
    },
    /// `list` read these, sorted by name.
    Listed(Vec<License>),
    /// `show` read this one.
    Shown(License),
    /// `remove` removed this one.
    Removed(License),
    /// `remove` was declined at its question.
    Declined,
}

impl LicenseArgs {
    /// Run the command on the real terminal, for text output.
    ///
    /// # Arguments
    ///
    /// * `file` - The license file
    ///
    /// # Errors
    ///
    /// Those of [`LicenseArgs::run`].
    pub fn execute(&self, file: &Path) -> Result<(), Failure> {
        Console::with_terminal(|console| {
            let outcome = self.run(file, &mut TerminalInput, console)?;
            console.print(&text(&outcome, file));
            Ok(())
        })
    }

    /// Run the command on the real terminal, for its `--json` document.
    ///
    /// # Arguments
    ///
    /// * `file` - The license file
    /// * `console` - The run's console (`main`'s): notices for the document
    ///
    /// # Errors
    ///
    /// Those of [`LicenseArgs::run`].
    pub fn reply(&self, file: &Path, console: &mut Console<'_>) -> Result<Reply, Failure> {
        let outcome = self.run(file, &mut TerminalInput, console)?;
        reply(&outcome, file, console)
    }

    /// Run the command, without reporting what it did.
    ///
    /// # Arguments
    ///
    /// * `file` - The license file
    /// * `input` - Where the email and the key come from
    /// * `console` - Where a removal is confirmed
    ///
    /// # Errors
    ///
    /// Those of [`add`], [`edit::edit`], [`remove`], [`LicenseStore::list`]
    /// and [`LicenseStore::get`]. None repeats a value that was refused.
    fn run(
        &self,
        file: &Path,
        input: &mut impl Input,
        console: &mut Console<'_>,
    ) -> Result<Outcome, Failure> {
        let store = LicenseStore::new(file);
        match &self.action {
            LicenseAction::Add(args) => add(&store, args, input),
            LicenseAction::Edit(args) => edit::edit(&store, args, input),
            LicenseAction::List => store.list().map(Outcome::Listed).map_err(failure),
            LicenseAction::Show(args) => {
                let license = store.get(&args.name).map_err(failure)?;
                Ok(Outcome::Shown(license))
            }
            LicenseAction::Remove(args) => remove(&store, args, console),
        }
    }
}

/// A value as typed, after the name of its argument as the help has it.
pub type Typed = (&'static str, OsString);

/// The stored license called `name`, for a command that uses one
/// (`--license` of `apvm build` and `apvm wp install`). To be called before
/// anything typed is used or shown.
///
/// # Arguments
///
/// * `name` - As typed; it may be a key in the wrong place
/// * `typed` - What else was typed, which may be one too
/// * `file` - The license file
///
/// # Errors
///
/// Those of [`LicenseStore::get_unless_typed`]: an unknown name or a value
/// that holds a stored key (neither is repeated), a file that is refused or
/// cannot be read.
pub fn stored(name: &str, typed: &[Typed], file: &Path) -> apvm_core::Result<License> {
    Ok(LicenseStore::new(file).get_unless_typed(name, typed)?)
}

/// The command's failure for the store's `error`.
fn failure(error: LicenseError) -> Failure {
    Failure::command(error.into(), LICENSE_FAILED)
}

/// `license add`. Everything that can be refused without the key is, before
/// it is asked for. The store checks all of it again under its lock, which is
/// not held during the questions.
///
/// # Arguments
///
/// * `store` - The licenses
/// * `args` - The command's arguments
/// * `input` - Where the email and the key come from
///
/// # Errors
///
/// A refused name, email or key; a taken name without `--replace`; nobody to
/// ask; the store's errors.
fn add(store: &LicenseStore, args: &AddArgs, input: &mut impl Input) -> Result<Outcome, Failure> {
    let name = args.name.trim();
    License::check_name(name).map_err(failure)?;
    store.check_writable().map_err(failure)?;
    if !args.replace {
        ensure_free(store, name).map_err(failure)?;
    }
    let email = input::email(args.email.as_deref(), input)?;
    License::check_email(&email).map_err(failure)?;
    let key = input::key(args.key_stdin, input)?;
    let license = License::new(name, &email, &key).map_err(failure)?;
    let replaced = store.add(license.clone(), args.replace).map_err(failure)?;
    Ok(Outcome::Saved { license, replaced })
}

/// Refuse a `name` that is stored already.
///
/// # Errors
///
/// [`LicenseError::Exists`], and those of [`LicenseStore::list`].
fn ensure_free(store: &LicenseStore, name: &str) -> Result<(), LicenseError> {
    if store.list()?.iter().any(|license| license.name() == name) {
        return Err(LicenseError::Exists { name: name.into() });
    }
    Ok(())
}

/// `license remove`: find the license, confirm (unless `-y`), remove it. Once
/// confirmed, only the license that was asked about.
///
/// # Arguments
///
/// * `store` - The licenses
/// * `args` - The command's arguments
/// * `console` - Where to ask
///
/// # Errors
///
/// An unknown name (not repeated), those of [`confirm_change`],
/// [`Failure::Changed`] when it changed during the question, and the store's.
fn remove(
    store: &LicenseStore,
    args: &RemoveArgs,
    console: &mut Console<'_>,
) -> Result<Outcome, Failure> {
    let license = store.get(&args.name).map_err(failure)?;
    store.check_writable().map_err(failure)?;
    let question = format!("Remove license {}?", shown(&license));
    let refusal = || {
        format!(
            "not removing license '{}': it needs a confirmation, and stdin is not a terminal; \
             pass -y (--yes) to remove it without asking",
            license.name()
        )
    };
    if !confirm_change(console, args.yes, &question, refusal)? {
        return Ok(Outcome::Declined);
    }
    if args.yes {
        let removed = store.remove(license.name()).map_err(failure)?;
        return Ok(Outcome::Removed(removed));
    }
    if !store.remove_unchanged(&license).map_err(failure)? {
        return Err(Failure::Changed(format!(
            "license '{}' changed while you were confirming; nothing was removed: \
             run the command again",
            license.name()
        )));
    }
    Ok(Outcome::Removed(license))
}

/// A license as a sentence names it: `'reseller' (qa@example.test)`.
fn shown(license: &License) -> String {
    format!("'{}' ({})", license.name(), license.email())
}

/// The text of `outcome`.
///
/// # Arguments
///
/// * `outcome` - What the command did
/// * `file` - The license file
fn text(outcome: &Outcome, file: &Path) -> String {
    match outcome {
        Outcome::Saved { license, replaced } => {
            let verb = if *replaced { "Replaced" } else { "Saved" };
            format!("{verb} license {}.\n", shown(license))
        }
        Outcome::Edited {
            license,
            old_name,
            changed,
        } => edited_text(license, old_name, changed),
        Outcome::Listed(licenses) if licenses.is_empty() => format!("{NO_LICENSES}\n"),
        Outcome::Listed(licenses) => list_text(licenses, file),
        Outcome::Shown(license) => show_text(license, file),
        Outcome::Removed(license) => format!("Removed license '{}'.\n", license.name()),
        Outcome::Declined => ABORTED.into(),
    }
}

/// What `edit` says of `license`, which was called `old_name`.
fn edited_text(license: &License, old_name: &str, changed: &[&str]) -> String {
    let name = license.name();
    let was = match name == old_name {
        true => String::new(),
        false => format!(" (was '{old_name}')"),
    };
    field_table::names_line(
        &format!("Updated license '{name}'{was}"),
        &format!("License '{name}' is unchanged."),
        changed,
    )
}

/// What `show` says of `license`, stored in `file`. Of the key only that there
/// is one: its length or first characters would help to guess it.
fn show_text(license: &License, file: &Path) -> String {
    let rows = [
        ("email", license.email().to_string()),
        ("key", "stored, never shown".to_string()),
        ("file", file.display().to_string()),
    ]
    .map(|(what, value)| vec![what.to_string(), value]);
    format!("License '{}'\n{}", license.name(), table("  ", &rows))
}

/// The table of `licenses`, then where they are stored.
fn list_text(licenses: &[License], file: &Path) -> String {
    let header = vec!["NAME".to_string(), "EMAIL".to_string()];
    let rows = licenses
        .iter()
        .map(|license| vec![license.name().to_string(), license.email().to_string()]);
    let rows: Vec<Vec<String>> = std::iter::once(header).chain(rows).collect();
    format!("{}\nFile: {}\n", table("  ", &rows), file.display())
}

/// The `--json` answer for `outcome`.
///
/// # Arguments
///
/// * `outcome` - What the command did
/// * `file` - The license file
/// * `console` - The run's console, for the notices and a declined question
///
/// # Errors
///
/// Those of [`Reply::document`].
fn reply(outcome: &Outcome, file: &Path, console: &mut Console<'_>) -> Result<Reply, Failure> {
    match outcome {
        Outcome::Saved { license, replaced } => {
            Reply::document(&json::Saved::new(license, *replaced), Ok(()))
        }
        Outcome::Edited {
            license, changed, ..
        } => Reply::document(&json::Edited::new(license, changed), Ok(())),
        Outcome::Listed(licenses) => {
            if licenses.is_empty() {
                console.note(HINT, NO_LICENSES);
            }
            Reply::document(&json::Listed::new(licenses, file), Ok(()))
        }
        Outcome::Shown(license) => Reply::document(&json::Shown::new(license, file), Ok(())),
        Outcome::Removed(license) => Reply::document(&json::Removed::new(license), Ok(())),
        Outcome::Declined => {
            show_aborted("license remove", true, console)?;
            Ok(Reply::Printed(Ok(())))
        }
    }
}

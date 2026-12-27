//! `apvm license` — the WP Rocket licenses stored on this machine
//! ([`LicenseStore`]).
//!
//! ```text
//! apvm license add <NAME> [--email <EMAIL>] [--key-stdin] [--replace]
//! apvm license edit <NAME> [--email <EMAIL>] [--name <NEW_NAME>] [--new-key] [--key-stdin]
//! apvm license list
//! apvm license show <NAME>
//! apvm license remove <NAME> [-y]
//! apvm license default [<NAME> | --unset]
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
use default::{DefaultArgs, Known, WHERE_IT_COUNTS};
use edit::EditArgs;
use input::{Input, TerminalInput};

mod default;
mod edit;
mod input;
mod json;
#[cfg(test)]
mod tests;

/// Code of a license file that could not be read, locked or written.
const LICENSE_FAILED: &str = "license_failed";

/// What `list` says when nothing is stored.
const NO_LICENSES: &str = "No licenses stored. Add one: apvm license add <NAME>";

/// What `default` says when there is none.
const NO_DEFAULT: &str = "No default license. Set one: apvm license default <NAME>";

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
    /// Show, set or clear the license apvm build uses without --license
    ///
    /// On a terminal, apvm build wp-rocket puts it into the zip unless you pass
    /// --license or --no-license. That zip holds the key: do not share it. A
    /// script you start by hand in a terminal may use it too: put --no-license
    /// in it. Without a terminal, with the output in a pipe or file (| tee, >
    /// file), with --json, in apvm wp install and in Node.js it is never used.
    Default(DefaultArgs),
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
        /// Whether it is the default. `None`: not known.
        is_default: Option<bool>,
    },
    /// `list` read these.
    Listed {
        /// Every license, sorted by name.
        licenses: Vec<License>,
        /// The default license's name; `None` also when it can't be used.
        default: Option<String>,
    },
    /// `show` read `license`.
    Shown {
        /// The license.
        license: License,
        /// Whether it is the default. `None`: not known.
        is_default: Option<bool>,
    },
    /// `remove` removed `license`.
    Removed {
        /// The license that is gone.
        license: License,
        /// Whether it was the default. `None`: not known.
        was_default: Option<bool>,
    },
    /// `remove` was declined at its question.
    Declined,
    /// `default` read this one, or that there is none.
    DefaultShown(Option<License>),
    /// `default <NAME>` was given `license`.
    DefaultSet {
        /// The default license now.
        license: License,
        /// Whether it was not already.
        changed: bool,
    },
    /// `default --unset` left no default.
    DefaultCleared {
        /// Whether there was one.
        changed: bool,
    },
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
    /// * `console` - Where a removal is confirmed, and a default license that
    ///   can't be used is told
    ///
    /// # Errors
    ///
    /// Those of [`add`], [`edit::edit`], [`remove`], [`default::default`],
    /// [`LicenseStore::list`] and [`LicenseStore::get`]. None repeats a value
    /// that was refused.
    fn run(
        &self,
        file: &Path,
        input: &mut impl Input,
        console: &mut Console<'_>,
    ) -> Result<Outcome, Failure> {
        let store = LicenseStore::new(file);
        match &self.action {
            LicenseAction::Add(args) => add(&store, args, input, console),
            LicenseAction::Edit(args) => edit::edit(&store, args, input, console),
            LicenseAction::List => list(&store, console),
            LicenseAction::Show(args) => show(&store, args, console),
            LicenseAction::Remove(args) => remove(&store, args, console),
            LicenseAction::Default(args) => default::default(&store, args),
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
/// * `console` - Where a default license that can't be used is told
///
/// # Errors
///
/// A refused name, email or key; a taken name without `--replace`; nobody to
/// ask; the store's errors.
fn add(
    store: &LicenseStore,
    args: &AddArgs,
    input: &mut impl Input,
    console: &mut Console<'_>,
) -> Result<Outcome, Failure> {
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
    let default = Known::read_to_change(store);
    let replaced = store.add(license.clone(), args.replace).map_err(failure)?;
    default.tell_after_change(store, console);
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

/// `license list`: a default license that can't be used is only a warning, as
/// this is the command one looks with.
///
/// # Errors
///
/// Those of [`LicenseStore::list`].
fn list(store: &LicenseStore, console: &mut Console<'_>) -> Result<Outcome, Failure> {
    let licenses = store.list().map_err(failure)?;
    let default = Known::read(store);
    default.tell(console);
    Ok(Outcome::Listed {
        licenses,
        default: default.name().map(String::from),
    })
}

/// `license show`, which only warns of the default as [`list`] does.
///
/// # Errors
///
/// Those of [`LicenseStore::get`].
fn show(
    store: &LicenseStore,
    args: &ShowArgs,
    console: &mut Console<'_>,
) -> Result<Outcome, Failure> {
    let license = store.get(&args.name).map_err(failure)?;
    let default = Known::read(store);
    default.tell(console);
    let is_default = default.is(&license);
    Ok(Outcome::Shown {
        license,
        is_default,
    })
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
    let question = removal_question(&license, Known::read_to_change(store).is(&license));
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
    // Again: it may have changed during the question.
    let default = Known::read_to_change(store);
    let license = remove_confirmed(store, license, args.yes)?;
    default.tell_after_change(store, console);
    let was_default = default.is(&license);
    Ok(Outcome::Removed {
        license,
        was_default,
    })
}

/// The question before `license` is removed.
///
/// # Arguments
///
/// * `license` - The license
/// * `is_default` - Whether it is the default. `None`: not known
fn removal_question(license: &License, is_default: Option<bool>) -> String {
    let default = match is_default {
        Some(true) => ", the default license",
        Some(false) | None => "",
    };
    format!("Remove license {}{default}?", shown(license))
}

/// Remove `license`, once that is confirmed.
///
/// # Arguments
///
/// * `store` - The licenses
/// * `license` - The license as it was read
/// * `unasked` - `-y`: nobody was asked about it, so whatever has its name now
///   is removed; else only exactly this one
///
/// # Returns
///
/// The removed license.
///
/// # Errors
///
/// [`Failure::Changed`] when it is not the one asked about any more, and the
/// store's.
fn remove_confirmed(
    store: &LicenseStore,
    license: License,
    unasked: bool,
) -> Result<License, Failure> {
    if unasked {
        return store.remove(license.name()).map_err(failure);
    }
    if store.remove_unchanged(&license).map_err(failure)? {
        return Ok(license);
    }
    Err(Failure::Changed(format!(
        "license '{}' changed while you were confirming; nothing was removed: \
         run the command again",
        license.name()
    )))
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
            is_default,
        } => edited_text(license, old_name, changed, *is_default),
        Outcome::Listed { licenses, .. } if licenses.is_empty() => format!("{NO_LICENSES}\n"),
        Outcome::Listed { licenses, default } => list_text(licenses, default.as_deref(), file),
        Outcome::Shown {
            license,
            is_default,
        } => show_text(license, *is_default, file),
        Outcome::Removed {
            license,
            was_default,
        } => removed_text(license, *was_default),
        Outcome::Declined => ABORTED.into(),
        Outcome::DefaultShown(Some(license)) => format!("Default license: {}\n", shown(license)),
        Outcome::DefaultShown(None) => format!("{NO_DEFAULT}\n"),
        Outcome::DefaultSet { license, changed } => default_set_text(license, *changed),
        Outcome::DefaultCleared { changed: true } => "There is no default license now.\n".into(),
        Outcome::DefaultCleared { changed: false } => "There was no default license.\n".into(),
    }
}

/// What `edit` says.
///
/// # Arguments
///
/// * `license` - The license as it is now
/// * `old_name` - Its name before
/// * `changed` - What changed, by its words for it
/// * `is_default` - Whether it is the default, which is told after a rename.
///   `None`: not known
fn edited_text(
    license: &License,
    old_name: &str,
    changed: &[&str],
    is_default: Option<bool>,
) -> String {
    let name = license.name();
    let was = match name == old_name {
        true => String::new(),
        false => format!(" (was '{old_name}')"),
    };
    let mut text = field_table::names_line(
        &format!("Updated license '{name}'{was}"),
        &format!("License '{name}' is unchanged."),
        changed,
    );
    if name != old_name && is_default == Some(true) {
        text.push_str("It stays the default license.\n");
    }
    text
}

/// What `remove` says.
///
/// # Arguments
///
/// * `license` - The license that is gone
/// * `was_default` - Whether it was the default, which is told. `None`: not
///   known
fn removed_text(license: &License, was_default: Option<bool>) -> String {
    let default = match was_default {
        Some(true) => " It was the default license; there is none now.",
        Some(false) | None => "",
    };
    format!("Removed license '{}'.{default}\n", license.name())
}

/// What `default <NAME>` says.
///
/// # Arguments
///
/// * `license` - The default license now
/// * `changed` - Whether it was not already; where it counts is told then
fn default_set_text(license: &License, changed: bool) -> String {
    let license = shown(license);
    match changed {
        true => format!("{license} is now the default license.\n\n{WHERE_IT_COUNTS}\n"),
        false => format!("{license} is the default license already.\n"),
    }
}

/// What `show` says. Of the key only that there is one: its length or first
/// characters would help to guess it.
///
/// # Arguments
///
/// * `license` - The license
/// * `is_default` - Whether it is the default. `None`: not known
/// * `file` - The license file
fn show_text(license: &License, is_default: Option<bool>, file: &Path) -> String {
    let default = match is_default {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    let rows = [
        ("email", license.email().to_string()),
        ("key", "stored, never shown".to_string()),
        ("default", default.to_string()),
        ("file", file.display().to_string()),
    ]
    .map(|(what, value)| vec![what.to_string(), value]);
    format!("License '{}'\n{}", license.name(), table("  ", &rows))
}

/// The table of `licenses`, then the name of the `default` one, if there is
/// one, and the `file` they are stored in.
fn list_text(licenses: &[License], default: Option<&str>, file: &Path) -> String {
    let header = vec!["NAME".to_string(), "EMAIL".to_string()];
    let rows = licenses
        .iter()
        .map(|license| vec![license.name().to_string(), license.email().to_string()]);
    let rows: Vec<Vec<String>> = std::iter::once(header).chain(rows).collect();
    let default = default.map_or_else(String::new, |name| format!("Default: {name}\n"));
    let table = table("  ", &rows);
    format!("{table}\n{default}File: {}\n", file.display())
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
            license,
            changed,
            is_default,
            ..
        } => Reply::document(&json::Edited::new(license, changed, *is_default), Ok(())),
        Outcome::Listed { licenses, default } => {
            if licenses.is_empty() {
                console.note(HINT, NO_LICENSES);
            }
            let document = json::Listed::new(licenses, default.as_deref(), file);
            Reply::document(&document, Ok(()))
        }
        Outcome::Shown {
            license,
            is_default,
        } => Reply::document(&json::Shown::new(license, *is_default, file), Ok(())),
        Outcome::Removed {
            license,
            was_default,
        } => Reply::document(&json::Removed::new(license, *was_default), Ok(())),
        Outcome::DefaultShown(license) => {
            if license.is_none() {
                console.note(HINT, NO_DEFAULT);
            }
            Reply::document(&json::Default::new(license.as_ref()), Ok(()))
        }
        Outcome::DefaultSet { license, changed } => {
            if *changed {
                console.note(HINT, WHERE_IT_COUNTS);
            }
            Reply::document(&json::DefaultChange::new(Some(license), *changed), Ok(()))
        }
        Outcome::DefaultCleared { changed } => {
            Reply::document(&json::DefaultChange::new(None, *changed), Ok(()))
        }
        Outcome::Declined => {
            show_aborted("license remove", true, console)?;
            Ok(Reply::Printed(Ok(())))
        }
    }
}

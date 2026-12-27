//! `apvm license edit`: change a stored license without typing the rest again.

use apvm_core::{License, LicenseError, LicenseStore};
use clap::{ArgGroup, Args};

use super::default::Known;
use super::input::{self, Input};
use super::{Outcome, ensure_free, failure};
use crate::commands::inventory::{Console, Failure};

/// Arguments for `apvm license edit`: at least one change. No value parser on
/// a name or the email: clap would quote a refused value.
#[derive(Args, Debug)]
#[command(
    override_usage = "apvm license edit <NAME> <OPTION>…",
    group(
        ArgGroup::new("change")
            .required(true)
            .multiple(true)
            .args(["email", "new_name", "new_key", "key_stdin"])
    )
)]
pub struct EditArgs {
    /// The license's name ('apvm license list' shows them)
    name: String,
    /// The email address the license was bought with
    #[arg(long)]
    email: Option<String>,
    /// A new name of your own choice; what it is the name of stays the same
    #[arg(long = "name", value_name = "NEW_NAME")]
    new_name: Option<String>,
    /// Ask for a new key, without showing it
    #[arg(long)]
    new_key: bool,
    /// Read the new key from stdin, as one line, for scripts (a terminal is asked instead)
    #[arg(long)]
    key_stdin: bool,
}

/// `license edit`. Everything that can be refused without the new key is,
/// before it is asked for. The store changes the license only while it is
/// still the one read here, as its lock is not held during the question.
///
/// # Arguments
///
/// * `store` - The licenses
/// * `args` - The command's arguments
/// * `input` - Where the new key comes from
/// * `console` - Where a default license that can't be used is told
///
/// # Errors
///
/// A refused name, email or key; an unknown name; a new name that holds a
/// stored key or is another license's; nobody to ask; [`Failure::Changed`]
/// when the license changed during the question; the store's errors.
pub fn edit(
    store: &LicenseStore,
    args: &EditArgs,
    input: &mut impl Input,
    console: &mut Console<'_>,
) -> Result<Outcome, Failure> {
    check_shapes(args).map_err(failure)?;
    let new_name = args.new_name.as_deref().map(str::trim);
    let typed = new_name.map(|name| ("--name", name));
    let old = store
        .get_unless_typed(&args.name, typed.as_slice())
        .map_err(failure)?;
    // Root can read another user's licenses, but must not change them: say so
    // before asking for a key that could not be stored.
    store.check_writable().map_err(failure)?;
    if let Some(name) = new_name.filter(|name| *name != old.name()) {
        ensure_free(store, name).map_err(taken_or_failed)?;
    }
    let license = with_changes(&old, args, input)?;
    let changed = changes(&old, &license);
    let default = Known::read_to_change(store);
    if changed.is_empty() {
        // The same values again: nothing to write.
        default.tell(console);
    } else {
        replace(store, &old, &license)?;
        default.tell_after_change(store, console);
    }
    Ok(Outcome::Edited {
        license,
        old_name: old.name().to_string(),
        changed,
        // Read before the change: if `old` was the default, `license` is.
        is_default: default.is(&old),
    })
}

/// Check the new name and email for their shape.
///
/// # Errors
///
/// [`LicenseError::InvalidName`], [`LicenseError::InvalidEmail`].
fn check_shapes(args: &EditArgs) -> Result<(), LicenseError> {
    args.new_name
        .as_deref()
        .map_or(Ok(()), License::check_name)?;
    args.email.as_deref().map_or(Ok(()), License::check_email)
}

/// `old` with what `args` change; asks for the new key if they want one.
///
/// # Errors
///
/// Those of [`input::key`] and [`License::new`].
fn with_changes(
    old: &License,
    args: &EditArgs,
    input: &mut impl Input,
) -> Result<License, Failure> {
    let new_key = (args.new_key || args.key_stdin)
        .then(|| input::key(args.key_stdin, input))
        .transpose()?;
    License::new(
        args.new_name.as_deref().unwrap_or(old.name()),
        args.email.as_deref().unwrap_or(old.email()),
        new_key.as_deref().unwrap_or(old.expose_key()),
    )
    .map_err(failure)
}

/// What differs between two versions of a license, by the words `edit`
/// reports.
fn changes(old: &License, new: &License) -> Vec<&'static str> {
    [
        ("name", old.name() != new.name()),
        ("email", old.email() != new.email()),
        ("key", old.expose_key() != new.expose_key()),
    ]
    .into_iter()
    .filter_map(|(what, differs)| differs.then_some(what))
    .collect()
}

/// Store `new` in the place of `old`.
///
/// # Errors
///
/// [`Failure::Changed`] when `old` is not stored exactly so any more, those of
/// [`taken_or_failed`].
fn replace(store: &LicenseStore, old: &License, new: &License) -> Result<(), Failure> {
    let replaced = store.update_unchanged(old, new.clone());
    if replaced.map_err(taken_or_failed)? {
        return Ok(());
    }
    Err(Failure::Changed(format!(
        "license '{}' changed meanwhile; nothing was changed: run the command again",
        old.name()
    )))
}

/// The failure for the store's `error`. A taken name has words of its own:
/// those of `license add` recommend `--replace`, which `edit` does not have.
fn taken_or_failed(error: LicenseError) -> Failure {
    match error {
        LicenseError::Exists { name } => Failure::Usage(format!(
            "a license named '{name}' exists already: choose another name, or remove that one first"
        )),
        error => failure(error),
    }
}

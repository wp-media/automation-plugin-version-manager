//! When `apvm build` uses the default license, and what it tells about it.
//!
//! A default saves typing. So it counts only for a build typed at a terminal
//! ([`all_terminals`]): what a program runs gets a key only by its name. It
//! supplies that name and nothing else: from there on, all is as for
//! `--license`.

use std::io::{self, IsTerminal};
use std::path::Path;

use apvm_core::projects::ProjectRegistry;
use apvm_core::{LicenseStore, Result};

use super::{BuildArgs, View};
use crate::{prompt, status};

/// Kind of the notice that a default license is set, but not used.
pub(crate) const NOT_USED: &str = "default_license_not_used";

/// The note of a build with `--json`.
const NOT_WITH_JSON: &str = "The default license is not used with --json: pass --license <NAME> \
     to put one into the zip, or --no-license.";

/// The note of a build that runs without a terminal on every stream.
const NO_TERMINAL: &str = "The default license is used only when stdin, stdout and stderr are \
     all terminals: pass --license <NAME> to put one into the zip, or --no-license.";

/// Told before the error when the default license counts but can't be used,
/// or nobody can tell whether there is one.
const UNUSABLE: &str = "Note: No --license given: a default license, if one is set, can't be \
     used; --no-license builds without one.";

/// What a build does with a default license, if one is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefaultUse {
    /// Nothing, and nothing is told: another option decides, or nothing that
    /// could take a license is delivered.
    Never,
    /// Not used because of `--json`, which is told.
    NotWithJson,
    /// Not used because a stream is no terminal, which is told.
    NoTerminal,
    /// Its license goes into the zip.
    Counts,
}

/// Whether stdin, stdout and stderr are all terminals. Stricter than the rule
/// for questions ([`prompt::on_terminal`]): in `out=$(apvm build …)` and
/// `apvm build … | tee` a program takes the output.
pub(super) fn all_terminals() -> bool {
    prompt::on_terminal() && io::stdout().is_terminal()
}

/// What the build `args` does with a default license.
///
/// # Arguments
///
/// * `args` - The command
/// * `takes_license` - Whether its plugin takes a license
/// * `json` - `--json`
/// * `all_terminals` - What [`all_terminals`] says
fn use_of(args: &BuildArgs, takes_license: bool, json: bool, all_terminals: bool) -> DefaultUse {
    if args.license.is_some() || args.no_license || args.warm_cache || !takes_license {
        return DefaultUse::Never;
    }
    if json {
        return DefaultUse::NotWithJson;
    }
    if !all_terminals {
        return DefaultUse::NoTerminal;
    }
    DefaultUse::Counts
}

/// The name of the default license when the build `args` is to use it. Tells
/// that it is used, or that one is set but not used.
///
/// # Arguments
///
/// * `args` - The command
/// * `registry` - The plugins apvm knows
/// * `licenses` - The license file; read only when the default counts and one
///   is set
/// * `view` - Where it is told
///
/// # Returns
///
/// `None` for a build without the default license.
///
/// # Errors
///
/// When the default counts, those of [`LicenseStore::default_license`]:
/// anything but a certain "there is none" must not end in a zip without a
/// license.
pub(super) fn name(
    args: &BuildArgs,
    registry: &ProjectRegistry,
    licenses: &Path,
    view: &View,
) -> Result<Option<String>> {
    let store = LicenseStore::new(licenses);
    let takes_license = registry.takes_license(&args.plugin);
    let why_not = match use_of(args, takes_license, view.is_json(), view.all_terminals) {
        DefaultUse::Never => return Ok(None),
        DefaultUse::Counts => return used(&store),
        DefaultUse::NotWithJson => NOT_WITH_JSON,
        DefaultUse::NoTerminal => NO_TERMINAL,
    };
    if store.has_default() {
        // Best effort: a default that is not used must not stop a program.
        view.try_tell("Note", NOT_USED, why_not);
    }
    Ok(None)
}

/// The name of the default license of `store`, which counts: told on stderr,
/// before the build starts.
///
/// # Errors
///
/// Those of [`LicenseStore::default_license`], after a line that says why the
/// licenses matter although none was asked for.
fn used(store: &LicenseStore) -> Result<Option<String>> {
    let found = store.default_license();
    let license = found.inspect_err(|_| status::print_line(UNUSABLE))?;
    Ok(license.map(|license| {
        let name = license.name().to_string();
        status::print_line(&used_text(&name));
        name
    }))
}

/// The line that says that the default license called `name` is used.
fn used_text(name: &str) -> String {
    format!(
        "Note: No --license given: the default license '{name}' is used; --no-license leaves it \
         out."
    )
}

#[cfg(test)]
mod tests;

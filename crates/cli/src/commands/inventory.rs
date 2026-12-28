//! Shared plumbing of the site-inventory commands (`apvm server`, `apvm site`
//! and `apvm group`).
//!
//! - [`Failure`]: why an inventory command failed, with the stable code of
//!   plan §4.5, a human rendering (one problem per line, plus a remedy) and
//!   a `--json` rendering.
//! - [`name_flags`]: rewrites the locations of a refused record (`ssh.port`)
//!   into the flags the user typed (`--port`); [`name_target_flags`] does
//!   the same for a target selection (`sites[1]` → `--site`).
//! - [`Console`]: where a command's output, warnings and confirmation
//!   prompts go; injected so whole commands run in unit tests. A warning
//!   that belongs in the `--json` document too is a [`Note`]
//!   ([`Console::notice`]), added by [`Console::show`]; advice printed for
//!   people is one of kind [`HINT`] ([`Console::note_once`]).
//! - [`load`], [`confirm_change`], [`json_document`] and [`table`]: reading the
//!   inventory, asking before a removal, `--json` documents
//!   (`"schema": 1`) and aligned columns.
//! - [`field_table`]: the one-table field pattern (each command declares its
//!   settings once; applying, clearing, conflicts, reports and the locked
//!   change derive from it).
//! - [`removal::remove_or_decline`]: a removal that asks first and re-checks
//!   what was confirmed under the lock.
//! - [`error_document`], [`aborted_document`]: the `--json` documents of a
//!   failure and of a declined question ([`show_aborted`] prints it).
//!
//! Every change goes through `apvm_sites::inventory::io::update` (lock →
//! load → change → save, all under the inventory's lock), never a `load`
//! followed by a `save`, which could lose another process's edit.

use std::borrow::Cow;
use std::io::{self, Write};
use std::path::Path;

use apvm_core::LicenseError;
use apvm_sites::inventory::io as inventory_io;
use apvm_sites::{Code, EntityKind, Error, INVENTORY_VERSION, Inventory, Problem, ResolvedSsh};
use serde::Serialize;
use serde_json::Value;

use crate::commands::build::advice::CONTAINER_ADVICE;
use crate::commands::build::container::advice;
use crate::commands::build::json::Built;
use crate::prompt;
use crate::status::{warn_line, yellow};

pub mod field_table;
pub mod removal;

pub use removal::{ABORTED, Removal};

/// Version of every `--json` document (`"schema": 1`, plan §5.1).
pub const JSON_SCHEMA: u32 = 1;

/// Code of a failure apvm cannot explain by the user's input or files: a
/// `--json` document that could not be serialized, or apvm itself that could
/// not start a command (neither expected).
pub const INTERNAL_ERROR: &str = "internal_error";

/// Code of a change that needs a confirmation the user could not give
/// (plan §4.5).
const CONFIRMATION_REQUIRED: &str = "confirmation_required";

/// What the `--json` document says of a config file apvm cannot use
/// ([`Failure::unusable_config`]).
const UNUSABLE_CONFIG: &str = "apvm's config file cannot be read or is not valid: \
     see the error on stderr, or 'apvm config path'";

/// Kind of a notice that says what the user can do next, as the text
/// output does (a remedy, `diagnose: …`, `recover: …`).
pub const HINT: &str = "hint";

// ─────────────────────────────────────────────────────────────────────────────
// Failure
// ─────────────────────────────────────────────────────────────────────────────

/// Why an inventory command failed. Every failure exits with status 1,
/// except [`Failure::Unmet`] (1 or 3), [`Failure::Refused`] (2),
/// [`Failure::Passthrough`] (WP-CLI's) and [`Failure::NotRun`] (255).
#[derive(Debug)]
pub enum Failure {
    /// The sites library refused: invalid input (already naming the flags
    /// the user typed, see [`name_flags`]), an unknown or taken id, or an
    /// inventory file that cannot be read, locked or written.
    Sites(Error),
    /// A library refusal with the CLI's own remedy for it (`--notes ""`:
    /// `to clear it: --unset notes`); otherwise as [`Failure::Sites`].
    Remedied {
        /// What the library returned.
        error: Error,
        /// What the user can do, one line each, shown after the library's
        /// message and its general remedy.
        remedies: Vec<String>,
    },
    /// Arguments that contradict each other (`--user` with `--unset user`).
    Usage(String),
    /// apvm itself refused or failed (`wp install <PLUGIN> <GIT_REF>`: the
    /// variant rules, a build that failed or does not match its builder's
    /// declaration, the config file); a sites refusal it carries becomes
    /// [`Failure::Sites`] ([`From`]). Its code: [`core_code`]. What helps when
    /// there was no container is shown after it ([`advice`]), as `apvm build`
    /// does.
    Core(apvm_core::Error),
    /// Code not trusted by its source (a fork PR) was not built: declined
    /// at the prompt, nobody to ask (no terminal), or changed since it was
    /// approved (`wp install <PLUGIN> <GIT_REF>`, plan S4). The message
    /// says what to do (`--trust-fork`, run again). Code `not_approved`.
    NotApproved(String),
    /// apvm failed in a command that has its own code for it: shown as the
    /// error itself. Its code: [`command_code`]. Made by
    /// [`Failure::command`].
    Command {
        /// What failed.
        error: apvm_core::Error,
        /// The command's code for an error without a more precise one
        /// (`cache_failed`).
        fallback: &'static str,
    },
    /// Refused input whose error may repeat a secret (a token in the config
    /// file, or typed to `apvm config`): stderr shows the error, the
    /// `--json` document only `message`, as stdout is what gets logged.
    /// Code `invalid_input`.
    Redacted {
        /// What was refused.
        error: apvm_core::Error,
        /// What the document says: fixed text, so it cannot quote the input.
        message: &'static str,
    },
    /// `apvm container clean` has no engine to clean. `code` is that of the
    /// engine's error ([`apvm_core::container::Error::code`]).
    Container {
        /// Why.
        message: String,
        /// `container_unavailable`.
        code: &'static str,
    },
    /// Two sources install one slug (`wp install --zip` of a plugin the
    /// build installs too): `variant_conflict`, before any site.
    SourceConflict(String),
    /// A change needs confirmation, but stdin (with `--json`, or stderr) is
    /// not a terminal.
    ConfirmationRequired(String),
    /// The confirmation prompt could not be shown or answered.
    Prompt(io::Error),
    /// The inventory changed between the confirmation and the change, so
    /// what was confirmed is no longer what would happen.
    Changed(String),
    /// A `--json` document could not be serialized (not expected).
    Json(serde_json::Error),
    /// A connection test failed (`server test`, `site test`, or the test
    /// `add` runs before saving): its report, `--json` included, is already
    /// printed, so only this summary goes to stderr. `code` is the first
    /// failed test's (plan §4.5).
    TestFailed {
        /// What failed, and what was not done because of it.
        message: String,
        /// The first failed test's stable code.
        code: &'static str,
    },
    /// Some sites of a read (`apvm wp list`) could not be read: the report,
    /// `--json` included, is already printed with every site's result, so
    /// only this summary goes to stderr. `code` is the first failed site's.
    SitesFailed {
        /// Which sites failed.
        message: String,
        /// The first failed site's stable code.
        code: &'static str,
    },
    /// A status query (`apvm wp status`, `is-installed`, `is-active`)
    /// whose expectations are not all met, or not all checked: its report,
    /// `--json` included, is already printed (unless quiet). Exits 1 when
    /// one is not met, else 3 (plan §5.5).
    Unmet {
        /// How many checks were not met or not made.
        message: String,
        /// `expectation_not_met`, or the first undetermined row's code.
        code: &'static str,
        /// The exit code: 1 or 3.
        exit: u8,
        /// `--quiet`: nothing is printed, not even this message.
        quiet: bool,
    },
    /// A lifecycle run (`apvm wp activate`, …) or its dry run in which some
    /// item is not done (blocked, failed, unknown) or some site failed
    /// (also `apvm wp run` on several sites, one not exiting 0):
    /// its report, `--json` included, is already printed with every item's
    /// outcome, so only this summary goes to stderr (exit 1, plan §5.5).
    NotDone {
        /// How many items or sites were not done.
        message: String,
        /// The first such item's or site's stable code.
        code: &'static str,
    },
    /// A status query refused before reaching any site (unknown site or
    /// group, unreadable inventory, invalid input): exits 2, so exit 1
    /// means only "definitively not met" (plan §5.5). Otherwise the inner
    /// failure, as is.
    Refused(Box<Failure>),
    /// `apvm wp run` on one site whose command exited non-zero (plan
    /// §5.5): apvm exits with WP-CLI's status (1 to 254), printing nothing
    /// more (WP-CLI's own output, `--json` included, is already shown).
    Passthrough(u8),
    /// `apvm wp run` on one site that apvm could not run (refused
    /// arguments, unknown site, SSH, probe, lock, no confirmation): exits
    /// 255, so a script tells it from WP-CLI's own status (plan §5.5).
    /// Otherwise the inner failure, as is.
    NotRun(Box<Failure>),
    /// `apvm wp install` ended after its build finished, before its report
    /// (its packages do not fit the plan, nobody to ask the second
    /// question): the inner failure, as is, whose `--json` document has the
    /// build too.
    AfterBuild {
        /// Why it ended.
        failure: Box<Failure>,
        /// The build.
        build: Box<Built>,
    },
    /// A build was refused and a container is recommended: the inner failure,
    /// as is, with the advice a line after it, or as a notice
    /// ([`CONTAINER_ADVICE`]) of the `--json` document.
    Advised {
        /// Why it was refused.
        failure: Box<Failure>,
        /// The advice.
        advice: String,
    },
}

impl Failure {
    /// The stable code (plan §4.5): the library's for [`Failure::Sites`].
    pub fn code(&self) -> &'static str {
        match self {
            Self::Refused(inner)
            | Self::NotRun(inner)
            | Self::AfterBuild { failure: inner, .. }
            | Self::Advised { failure: inner, .. } => inner.code(),
            Self::Passthrough(_) => Code::WpCommandFailed.as_str(),
            Self::Sites(error) | Self::Remedied { error, .. } => error.code().as_str(),
            Self::Usage(_) => Code::InvalidInput.as_str(),
            Self::Core(error) => core_code(error),
            Self::NotApproved(_) => apvm_core::deploy::NOT_APPROVED,
            Self::Command { error, fallback } => command_code(error, fallback),
            Self::Redacted { .. } => Code::InvalidInput.as_str(),
            Self::SourceConflict(_) => Code::VariantConflict.as_str(),
            Self::ConfirmationRequired(_) | Self::Prompt(_) => CONFIRMATION_REQUIRED,
            Self::Changed(_) => Code::InventoryChanged.as_str(),
            Self::Json(_) => INTERNAL_ERROR,
            Self::TestFailed { code, .. }
            | Self::SitesFailed { code, .. }
            | Self::NotDone { code, .. }
            | Self::Container { code, .. }
            | Self::Unmet { code, .. } => code,
        }
    }

    /// The process exit code: [`Failure::Unmet`]'s own (1 or 3), 2 for
    /// [`Failure::Refused`], WP-CLI's for [`Failure::Passthrough`], 255 for
    /// [`Failure::NotRun`], the inner one's for [`Failure::AfterBuild`],
    /// else 1.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Unmet { exit, .. } | Self::Passthrough(exit) => *exit,
            Self::Refused(_) => 2,
            Self::NotRun(_) => 255,
            Self::AfterBuild { failure, .. } | Self::Advised { failure, .. } => failure.exit_code(),
            _ => 1,
        }
    }

    /// Whether nothing at all may be printed about it (`--quiet`, or
    /// WP-CLI's own status passed through).
    pub fn is_silent(&self) -> bool {
        matches!(self, Self::Unmet { quiet: true, .. } | Self::Passthrough(_))
    }

    /// Whether the command already printed its own report of this failure
    /// (so no `--json` error document follows it).
    fn reported(&self) -> bool {
        match self {
            Self::Refused(inner)
            | Self::NotRun(inner)
            | Self::AfterBuild { failure: inner, .. }
            | Self::Advised { failure: inner, .. } => inner.reported(),
            other => matches!(
                other,
                Self::TestFailed { .. }
                    | Self::SitesFailed { .. }
                    | Self::NotDone { .. }
                    | Self::Unmet { .. }
                    | Self::Passthrough(_)
            ),
        }
    }

    /// The located problems: the library's, else none.
    fn problems(&self) -> &[Problem] {
        match self {
            Self::Refused(inner)
            | Self::NotRun(inner)
            | Self::AfterBuild { failure: inner, .. }
            | Self::Advised { failure: inner, .. } => inner.problems(),
            Self::Sites(error) | Self::Remedied { error, .. } => error.problems(),
            _ => &[],
        }
    }

    /// The `--json` document of this failure:
    /// `{"schema": 1, "error": {"code", "message", "problems": [{"location", "message"}]}}`,
    /// and `build` for a [`Failure::AfterBuild`]. `message` is without the
    /// remedies ([`Failure::remedies`]: [`show_failure`] adds them as
    /// notices), and a [`Failure::Redacted`]'s fixed one.
    ///
    /// # Errors
    ///
    /// [`Failure::Json`] when serialization fails (not expected).
    pub fn to_json(&self) -> Result<String, Failure> {
        json_document(&JsonFailure {
            error: self.json_error(),
            build: match self {
                Self::AfterBuild { build, .. } => Some(build),
                _ => None,
            },
        })
    }

    /// The `error` of [`Failure::to_json`]; also that of a document which
    /// tells what was done before the failure (`uninstall`).
    pub fn json_error(&self) -> JsonError<'_> {
        if let Self::Refused(inner)
        | Self::NotRun(inner)
        | Self::AfterBuild { failure: inner, .. }
        | Self::Advised { failure: inner, .. } = self
        {
            return inner.json_error();
        }
        let message = self.message();
        let problems = self
            .problems()
            .iter()
            .map(|problem| JsonProblem {
                location: &problem.location,
                message: &problem.message,
            })
            .collect();
        JsonError {
            code: self.code(),
            message,
            problems,
        }
    }

    /// What a document says of this failure: one line without its problems and
    /// remedies, and the fixed text of a [`Failure::Redacted`], whose error may
    /// repeat a secret.
    pub fn message(&self) -> Cow<'_, str> {
        match self {
            Self::Sites(error) | Self::Remedied { error, .. } => error.to_string().into(),
            Self::Redacted { message, .. } => Cow::Borrowed(*message),
            // Without its remedy.
            Self::Core(error) | Self::Command { error, .. } => error.to_string().into(),
            other => other.to_string().into(),
        }
    }
}

impl std::fmt::Display for Failure {
    /// The human rendering: the library's message with one problem per line
    /// and a remedy when there is one; otherwise the message itself.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(inner)
            | Self::NotRun(inner)
            | Self::AfterBuild { failure: inner, .. } => write!(f, "{inner}"),
            Self::Advised { failure, advice } => write!(f, "{failure}\n{advice}"),
            Self::Passthrough(exit) => write!(f, "the WP-CLI command exited with status {exit}"),
            Self::Redacted { error, .. } => write!(f, "{error}"),
            Self::Core(error) => {
                write!(f, "{error}")?;
                advice(error)
                    .iter()
                    .try_for_each(|line| write!(f, "\n{line}"))
            }
            Self::Command { error, .. } => {
                write!(f, "{error}")?;
                command_remedies(error)
                    .iter()
                    .try_for_each(|remedy| write!(f, "\n  {remedy}"))
            }
            Self::Sites(error) => f.write_str(&render(error)),
            Self::Remedied { error, remedies } => {
                write!(f, "{}\n  {}", render(error), remedies.join("\n  "))
            }
            Self::Usage(message)
            | Self::NotApproved(message)
            | Self::SourceConflict(message)
            | Self::ConfirmationRequired(message)
            | Self::Changed(message)
            | Self::TestFailed { message, .. }
            | Self::SitesFailed { message, .. }
            | Self::NotDone { message, .. }
            | Self::Container { message, .. }
            | Self::Unmet { message, .. } => f.write_str(message),
            Self::Prompt(error) => write!(f, "cannot ask for confirmation: {error}"),
            Self::Json(error) => write!(f, "cannot write the JSON output: {error}"),
        }
    }
}

impl std::error::Error for Failure {}

impl Failure {
    /// An apvm error in a command with its own `fallback` code: the sites
    /// refusal it carries as [`Failure::Sites`] (its problems and remedies
    /// kept, as [`From<apvm_core::Error>`] does), anything else as
    /// [`Failure::Command`].
    ///
    /// # Arguments
    ///
    /// * `error` - What failed
    /// * `fallback` - The command's own code (`cache_failed`)
    pub fn command(error: apvm_core::Error, fallback: &'static str) -> Self {
        match error {
            apvm_core::Error::Sites(error) => Self::Sites(error),
            error => Self::Command { error, fallback },
        }
    }

    /// The failure to read or parse apvm's config file: the parser quotes
    /// the bad value, which may be the token.
    ///
    /// # Arguments
    ///
    /// * `error` - Why it is unusable
    pub fn unusable_config(error: apvm_core::Error) -> Self {
        Self::Redacted {
            error,
            message: UNUSABLE_CONFIG,
        }
    }

    /// This failure with `remedy` shown after it, when it is a library
    /// refusal (after any remedy it already has, on its own line); any
    /// other failure is returned as is.
    ///
    /// # Arguments
    ///
    /// * `remedy` - What the user can do (one line)
    pub fn with_remedy(self, remedy: String) -> Self {
        match self {
            Self::Sites(error) => Self::Remedied {
                error,
                remedies: vec![remedy],
            },
            Self::Remedied {
                error,
                mut remedies,
            } => {
                remedies.push(remedy);
                Self::Remedied { error, remedies }
            }
            other => other,
        }
    }

    /// What the user can do about it, one line each, as shown after the
    /// message: apvm's remedy for the library's error, then the command's
    /// own. Empty for any other failure (its message says it all).
    fn remedies(&self) -> Vec<String> {
        match self {
            Self::Refused(inner)
            | Self::NotRun(inner)
            | Self::AfterBuild { failure: inner, .. }
            | Self::Advised { failure: inner, .. } => inner.remedies(),
            Self::Sites(error) => remedy(error).into_iter().collect(),
            Self::Remedied { error, remedies } => {
                remedy(error).iter().chain(remedies).cloned().collect()
            }
            Self::Core(error) => advice(error).into_iter().map(String::from).collect(),
            Self::Command { error, .. } => command_remedies(error)
                .into_iter()
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        }
    }
}

impl Failure {
    /// This failure as a refusal before any site was reached (exit 2);
    /// one already refused is returned as is.
    pub fn refused(self) -> Self {
        match self {
            Self::Refused(_) => self,
            other => Self::Refused(Box::new(other)),
        }
    }

    /// This failure as `apvm wp run`'s "could not run it" on one site
    /// (exit 255); one already so is returned as is.
    pub fn not_run(self) -> Self {
        match self {
            Self::NotRun(_) => self,
            other => Self::NotRun(Box::new(other)),
        }
    }

    /// This failure with the `advice` to use a container after it.
    ///
    /// # Arguments
    ///
    /// * `advice` - From [`on_refusal`](crate::commands::build::advice::on_refusal)
    pub fn advised(self, advice: String) -> Self {
        Self::Advised {
            failure: Box::new(self),
            advice,
        }
    }

    /// This failure, of an install whose `build` had finished. Wrap last:
    /// what looks at the failure itself ([`Failure::with_remedy`], an
    /// install's advice) does nothing to a wrapped one.
    ///
    /// # Arguments
    ///
    /// * `build` - The build
    pub fn after_build(self, build: Built) -> Self {
        Self::AfterBuild {
            failure: Box::new(self),
            build: Box::new(build),
        }
    }
}

impl From<Error> for Failure {
    /// A library error, as is (see [`name_flags`] for refused input).
    fn from(error: Error) -> Self {
        Self::Sites(error)
    }
}

impl From<apvm_core::Error> for Failure {
    /// An apvm error: the sites refusal it carries as [`Failure::Sites`]
    /// (its code and problems kept), anything else as [`Failure::Core`].
    fn from(error: apvm_core::Error) -> Self {
        match error {
            apvm_core::Error::Sites(error) => Self::Sites(error),
            other => Self::Core(other),
        }
    }
}

impl From<crate::commands::build::BuildFailure> for Failure {
    /// A build under the user's approval: a refusal of untrusted code as
    /// [`Failure::NotApproved`], a core error as [`From<apvm_core::Error>`]
    /// maps it.
    fn from(failure: crate::commands::build::BuildFailure) -> Self {
        use crate::commands::build::BuildFailure;
        match failure {
            BuildFailure::NotApproved(message) => Self::NotApproved(message),
            BuildFailure::Core(error) => error.into(),
            BuildFailure::Advised { failure, advice } => Self::from(*failure).advised(advice),
        }
    }
}

/// An apvm error's stable code (plan §4.5): core's
/// [`apvm_core::deploy::error_code`], shared with napi (the deploy
/// refusal's own, `invalid_input` for what the user can fix,
/// `not_approved` for code not approved, `build_failed` for the rest). A
/// config file that cannot be read is [`Failure::unusable_config`]'s.
///
/// # Arguments
///
/// * `error` - The error
pub fn core_code(error: &apvm_core::Error) -> &'static str {
    apvm_core::deploy::error_code(error)
}

/// The code of an apvm error in a command that is not an install:
/// [`core_code`], except that its catch-all `build_failed` becomes the
/// command's `fallback`, and input the cache refused is `invalid_input`.
///
/// # Arguments
///
/// * `error` - The error
/// * `fallback` - The command's own code (`cache_failed`)
fn command_code(error: &apvm_core::Error, fallback: &'static str) -> &'static str {
    use apvm_storage::Error as Storage;
    match (error, core_code(error)) {
        (apvm_core::Error::Storage(Storage::InvalidInput { .. }), _) => Code::InvalidInput.as_str(),
        (_, apvm_core::deploy::BUILD_FAILED) => fallback,
        (_, code) => code,
    }
}

/// `--json` body of a failure.
#[derive(Serialize)]
struct JsonFailure<'a> {
    /// The failure.
    error: JsonError<'a>,
    /// The build that had finished; left out without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<&'a Built>,
}

/// A failure in `--json` output.
#[derive(Serialize)]
pub struct JsonError<'a> {
    /// Stable code (plan §4.5).
    code: &'static str,
    /// One-line message.
    message: Cow<'a, str>,
    /// Located problems (locations name flags for refused input).
    problems: Vec<JsonProblem<'a>>,
}

/// A located problem in `--json` output.
#[derive(Serialize)]
pub struct JsonProblem<'a> {
    /// Where (`--port`, `servers[1].host`).
    pub location: &'a str,
    /// What is wrong.
    pub message: &'a str,
}

/// The `--json` document of an error:
/// `{"schema": 1, "error": {"code", "message", "problems": [{"location", "message"}]}}`.
///
/// # Arguments
///
/// * `code` - Its stable code
/// * `message` - What went wrong
/// * `problems` - Where, when it can be told
///
/// # Errors
///
/// Those of [`json_document`].
pub fn error_document(
    code: &'static str,
    message: &str,
    problems: Vec<JsonProblem<'_>>,
) -> Result<String, Failure> {
    json_document(&JsonFailure {
        error: JsonError {
            code,
            message: message.into(),
            problems,
        },
        build: None,
    })
}

/// The `--json` document of a declined question (nothing changed, exit 0):
/// `{"schema": 1, "operation", "aborted": true, "ok": true}`.
///
/// # Arguments
///
/// * `operation` - What was not done: the command (`server remove`), or the
///   bare name of `wp run` (`run`), the only `wp` command that uses this one:
///   the others' documents have `dry_run` too
///
/// # Errors
///
/// Those of [`json_document`].
pub fn aborted_document(operation: &str) -> Result<String, Failure> {
    /// The document's fields.
    #[derive(Serialize)]
    struct Aborted<'a> {
        /// What was not done.
        operation: &'a str,
        /// Always true.
        aborted: bool,
        /// Always true: nothing failed.
        ok: bool,
    }
    json_document(&Aborted {
        operation,
        aborted: true,
        ok: true,
    })
}

/// Report a declined question, which changed nothing: [`ABORTED`], or with
/// `json` the [`aborted_document`], and [`ABORTED`] on stderr.
///
/// # Arguments
///
/// * `operation` - As in [`aborted_document`]
/// * `json` - Whether the user asked for JSON output
/// * `console` - Where the report goes
///
/// # Errors
///
/// Those of [`json_document`].
pub fn show_aborted(operation: &str, json: bool, console: &mut Console<'_>) -> Result<(), Failure> {
    if !json {
        console.print(ABORTED);
        return Ok(());
    }
    let document = aborted_document(operation)?;
    (console.err)(ABORTED);
    console.show(&document, true);
    Ok(())
}

/// A library error as shown to a person: problems one per line, then the
/// remedy (`apvm-sites` messages name none: each front end adds its own).
fn render(error: &Error) -> String {
    let mut text = listed(error).unwrap_or_else(|| error.to_string());
    if let Some(hint) = remedy(error) {
        text.push_str("\n  ");
        text.push_str(&hint);
    }
    text
}

/// The message with its problems one per line, when the library's
/// one-line message ends with them (`<head>: <p1>; <p2>`); `None` when it
/// has no problems or another shape (it is then shown as is).
fn listed(error: &Error) -> Option<String> {
    let problems = error.problems();
    if problems.is_empty() {
        return None;
    }
    let joined = problems
        .iter()
        .map(Problem::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    let message = error.to_string();
    let head = message.strip_suffix(&joined)?.strip_suffix(": ")?;
    Some(problems.iter().fold(format!("{head}:"), |text, problem| {
        format!("{text}\n  {problem}")
    }))
}

/// What the user can do about `error`, when apvm knows.
fn remedy(error: &Error) -> Option<String> {
    match error {
        Error::NotFound { kind, .. } => Some(list_remedy(*kind)),
        Error::AlreadyExists { kind, .. } => Some(format!(
            "change it with 'apvm {kind} edit', or choose another id"
        )),
        Error::ServerInUse { .. } => Some("pass --cascade to remove those sites with it".into()),
        Error::InventoryLocked { .. } => Some(
            "edits hold the lock for milliseconds, so that process is likely stuck: \
             stop it, then retry"
                .into(),
        ),
        _ if error.code() == Code::InventoryInvalid => Some(
            "fix the file by hand (apvm never rewrites an inventory it cannot read), \
             or point APVM_INVENTORY at another inventory"
                .into(),
        ),
        _ => None,
    }
}

/// What the user can do about a [`Failure::Command`]'s `error`, when its
/// message does not say it, one line each.
fn command_remedies(error: &apvm_core::Error) -> Vec<&'static str> {
    match error {
        apvm_core::Error::License(LicenseError::Exists { .. }) => {
            vec!["pass --replace to replace it"]
        }
        _ => advice(error),
    }
}

/// Where to see the records of `kind`: `'apvm site list' shows the sites`.
fn list_remedy(kind: EntityKind) -> String {
    format!("'apvm {kind} list' shows the {kind}s")
}

/// A [`Error::NotFound`] for `id` of `kind`, as the library reports one.
///
/// # Arguments
///
/// * `kind` - The kind of record
/// * `id` - The id that is not in the inventory
pub fn not_found(kind: EntityKind, id: &str) -> Failure {
    Failure::Sites(Error::NotFound {
        kind,
        id: id.to_string(),
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Flag names
// ─────────────────────────────────────────────────────────────────────────────

/// Which flag sets each field of a record handed to the library:
/// `(location, flag)`, such as `("ssh.port", "--port")`.
pub type FlagMap = [(&'static str, &'static str)];

/// `error` with the locations of refused input renamed after the flags the
/// user typed (`ssh.port: …` → `--port: …`). A location under a mapped
/// field keeps its tail (`wp_cli[1]` → `--wp-cli[1]`); unmapped locations
/// and other errors are unchanged.
///
/// # Arguments
///
/// * `error` - What the library returned
/// * `flags` - The command's flag of each field
pub fn name_flags(error: Error, flags: &FlagMap) -> Failure {
    rename_locations(error, |location| flag_location(location, flags))
}

/// The flag of each part of a target selection (plan §5.1): `(location,
/// flag)`, the location as `apvm_sites::Targets` names it.
pub const TARGET_FLAGS: &FlagMap = &[
    ("sites", "--site"),
    ("groups", "--group"),
    ("servers", "--server"),
    ("all_sites", "--all-sites"),
];

/// `error` with the locations of a refused target selection renamed after
/// the flags typed ([`TARGET_FLAGS`]): `sites[i]` → `--site`, or `<ID>`
/// for the first `positional` site ids (typed without a flag);
/// `groups[i]` → `--group`; `servers[i]` → `--server`; `all_sites` →
/// `--all-sites`. Unlike [`name_flags`], the index is dropped: it counts
/// the ids of every use of a flag together (`--site a,b --site c`), so
/// the message, which names the id, says more. Other locations and errors
/// are unchanged.
///
/// # Arguments
///
/// * `error` - What `resolve_targets` returned
/// * `positional` - How many site ids were typed as positional arguments
///   (they come first in `Targets::sites`)
pub fn name_target_flags(error: Error, positional: usize) -> Failure {
    rename_locations(error, |location| target_location(location, positional))
}

/// The flag behind a target selection location (see
/// [`name_target_flags`]).
///
/// # Arguments
///
/// * `location` - Such as `sites[1]`, `groups[0]` or `all_sites`
/// * `positional` - How many site ids were typed as positional arguments
fn target_location(location: &str, positional: usize) -> String {
    let indexed = location
        .strip_suffix(']')
        .and_then(|rest| rest.split_once('['))
        .and_then(|(part, index)| Some((part, index.parse::<usize>().ok()?)));
    let part = match indexed {
        Some(("sites", index)) if index < positional => return "<ID>".to_string(),
        Some((part, _)) if part != "all_sites" => part,
        None if location == "all_sites" => location,
        _ => return location.to_string(),
    };
    TARGET_FLAGS
        .iter()
        .find(|(field, _)| *field == part)
        .map_or_else(|| location.to_string(), |(_, flag)| (*flag).to_string())
}

/// `error` with each problem location of refused input passed through
/// `rename`; other errors unchanged.
///
/// # Arguments
///
/// * `error` - What the library returned
/// * `rename` - The new name of a location
fn rename_locations(error: Error, rename: impl Fn(&str) -> String) -> Failure {
    let error = match error {
        Error::InvalidInput { subject, problems } => Error::InvalidInput {
            subject,
            problems: problems
                .into_iter()
                .map(|problem| Problem {
                    location: rename(&problem.location),
                    message: problem.message,
                })
                .collect(),
        },
        other => other,
    };
    Failure::Sites(error)
}

/// `location` with its field renamed after its flag (see [`name_flags`]).
fn flag_location(location: &str, flags: &FlagMap) -> String {
    flags
        .iter()
        .find_map(|(field, flag)| {
            let tail = location.strip_prefix(field)?;
            (tail.is_empty() || tail.starts_with(['.', '['])).then(|| format!("{flag}{tail}"))
        })
        .unwrap_or_else(|| location.to_string())
}

// ─────────────────────────────────────────────────────────────────────────────
// Console
// ─────────────────────────────────────────────────────────────────────────────

/// Where a command's I/O goes: its output (stdout), diagnostics (stderr)
/// and confirmation prompts. Injected so tests can capture and script it.
pub struct Console<'a> {
    /// Receives the command's output.
    pub out: &'a mut dyn FnMut(&str),
    /// Receives warnings and other diagnostics.
    pub err: &'a mut dyn FnMut(&str),
    /// Asks a yes/no question: `None` when nobody can be asked (stdin is
    /// not a terminal), else whether the answer is yes. An error that
    /// [`prompt::is_unseen`] recognizes: with `--json`, nobody would see it.
    pub ask: &'a mut dyn FnMut(&str) -> io::Result<Option<bool>>,
    /// What the `--json` document will hold as `notices`, in order (see
    /// [`Console::notice`] and [`Console::note`]).
    pub notices: Vec<Note>,
}

/// A warning as the `notices` of a `--json` document hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// Stable kind (`relative_path`), for scripts.
    pub kind: &'static str,
    /// The sentence shown on stderr, without its `warn` prefix.
    pub message: String,
}

impl Note {
    /// `{"kind", "message"}`.
    fn to_value(&self) -> Value {
        let fields = [("kind", self.kind), ("message", &self.message)];
        Value::Object(
            fields
                .into_iter()
                .map(|(key, text)| (key.to_string(), Value::from(text)))
                .collect(),
        )
    }
}

/// `document` with `notices` as its last key; its other bytes stay the
/// same, and without notices it is returned as is.
///
/// # Arguments
///
/// * `document` - What [`json_document`] returned: its layout is relied on.
///   Any other text is a bug: a debug build panics, a release build
///   returns it as is, without the notices.
/// * `notices` - What to add
pub fn with_notices<'a>(document: &'a str, notices: &[Note]) -> Cow<'a, str> {
    /// How every [`json_document`] ends: its last field's line, then this.
    const END: &str = "\n}\n";
    debug_assert!(document.ends_with(END), "not a json_document: {document}");
    let Some(fields) = document.strip_suffix(END).filter(|_| !notices.is_empty()) else {
        return Cow::Borrowed(document);
    };
    let list = Value::Array(notices.iter().map(Note::to_value).collect());
    // One level deeper. Newlines inside strings are escaped, so only the
    // layout's are indented.
    let list = format!("{list:#}").replace('\n', "\n  ");
    Cow::Owned(format!("{fields},\n  \"notices\": {list}{END}"))
}

impl Console<'_> {
    /// Run `command` with a console on the real terminal: output to
    /// stdout, diagnostics to stderr (both best effort, so a closed pipe
    /// cannot crash a change that already happened), and prompts only where
    /// [`prompt::confirm_on_terminal`] allows.
    ///
    /// # Arguments
    ///
    /// * `command` - What to run
    pub fn with_terminal<T>(command: impl FnOnce(&mut Console<'_>) -> T) -> T {
        command(&mut Terminal::new().console())
    }

    /// Write `text` to the output.
    pub fn print(&mut self, text: &str) {
        (self.out)(text);
    }

    /// Write a `warn` line to the diagnostics.
    pub fn warn(&mut self, message: &str) {
        (self.err)(&format!("{}\n", warn_line(message)));
    }

    /// [`Console::warn`], and keep the warning for the `--json` document
    /// that [`Console::show`] prints later: call it before `show`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Its stable kind, in `snake_case`
    /// * `message` - The warning
    pub fn notice(&mut self, kind: &'static str, message: &str) {
        self.warn(message);
        self.note(kind, message);
    }

    /// Keep a notice for the `--json` document without printing anything,
    /// when stderr already says it in another form; otherwise
    /// [`Console::notice`]. Call it before [`Console::show`].
    ///
    /// # Arguments
    ///
    /// * `kind` - Its stable kind, in `snake_case`
    /// * `message` - What the document says
    pub fn note(&mut self, kind: &'static str, message: &str) {
        self.notices.push(Note {
            kind,
            message: message.to_string(),
        });
    }

    /// [`Console::note`], unless the same notice is kept already (advice
    /// that several sites or items share is said once).
    ///
    /// # Arguments
    ///
    /// * `kind` - Its stable kind, in `snake_case`
    /// * `message` - What the document says
    pub fn note_once(&mut self, kind: &'static str, message: &str) {
        let known = |note: &Note| note.kind == kind && note.message == message;
        if !self.notices.iter().any(known) {
            self.note(kind, message);
        }
    }

    /// Write a command's result to the output; a `--json` document ends
    /// with the notices told so far, when there are any.
    ///
    /// # Arguments
    ///
    /// * `text` - The text; with `json`, what [`json_document`] returned
    ///   and nothing else (see [`with_notices`])
    /// * `json` - Whether it is a `--json` document
    pub fn show(&mut self, text: &str, json: bool) {
        if json {
            let document = with_notices(text, &self.notices);
            (self.out)(&document);
        } else {
            self.print(text);
        }
    }
}

/// The real terminal's I/O, owned, so an `async` command can hold a
/// [`Console`] on it across `.await`s ([`Console::with_terminal`] runs a
/// closure).
pub struct Terminal {
    /// Writes the command's output.
    out: fn(&str),
    /// Writes diagnostics.
    err: fn(&str),
    /// Asks a yes/no question on the terminal.
    ask: fn(&str) -> io::Result<Option<bool>>,
}

impl Terminal {
    /// The terminal: output to stdout, diagnostics to stderr (both best
    /// effort, so a closed pipe cannot crash a change that already
    /// happened), and prompts only where [`prompt::confirm_on_terminal`]
    /// allows.
    pub fn new() -> Self {
        Self {
            out: |text| {
                let _ = std::io::stdout().write_all(text.as_bytes());
            },
            err: |text| {
                let _ = std::io::stderr().write_all(text.as_bytes());
            },
            ask: |question| {
                prompt::confirm_on_terminal(&format!("{} ", yellow(&format!("? {question}"))))
            },
        }
    }

    /// A console on this terminal.
    pub fn console(&mut self) -> Console<'_> {
        Console {
            out: &mut self.out,
            err: &mut self.err,
            ask: &mut self.ask,
            notices: Vec::new(),
        }
    }
}

/// Ask `question` unless `yes` already confirmed it.
///
/// # Arguments
///
/// * `console` - Where to ask
/// * `yes` - Whether `-y`/`--yes` was passed
/// * `question` - The question, without the `[y/N]` hint
/// * `refusal` - The error message when nobody can be asked
///
/// # Returns
///
/// Whether to go ahead.
///
/// # Errors
///
/// [`Failure::ConfirmationRequired`] when stdin is not a terminal (with
/// `refusal`), or with `--json` when stderr is not ([`unseen_refusal`]);
/// [`Failure::Prompt`] when the prompt fails.
pub fn confirm_change(
    console: &mut Console<'_>,
    yes: bool,
    question: &str,
    refusal: impl FnOnce() -> String,
) -> Result<bool, Failure> {
    if yes {
        return Ok(true);
    }
    match (console.ask)(&format!("{question} [y/N]")) {
        Ok(Some(answer)) => Ok(answer),
        Ok(None) => Err(Failure::ConfirmationRequired(refusal())),
        Err(error) if prompt::is_unseen(&error) => {
            Err(Failure::ConfirmationRequired(unseen_refusal(question)))
        }
        Err(error) => Err(Failure::Prompt(error)),
    }
}

/// Why a change is refused when its question would not be seen.
///
/// # Arguments
///
/// * `question` - The question, without the `[y/N]` hint
fn unseen_refusal(question: &str) -> String {
    format!(
        "this needs a confirmation ({question}), and stderr, where it is asked, is not a \
         terminal; pass -y (--yes) to go ahead without asking"
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Reading and output helpers
// ─────────────────────────────────────────────────────────────────────────────

/// With `--json`, print a failed command's `--json` document
/// ([`show_failure`]), unless the command already printed its own report.
///
/// # Arguments
///
/// * `result` - What the command returned
/// * `json` - Whether the user asked for JSON output
/// * `console` - Where the document goes
pub fn print_json_failure(result: &Result<(), Failure>, json: bool, console: &mut Console<'_>) {
    if let Err(failure) = result
        && json
        && !failure.reported()
    {
        show_failure(failure, console);
    }
}

/// Print the `--json` document of `failure`, with the notices told before it
/// failed, its remedies as [`HINT`]s and a [`Failure::Advised`]'s advice, on the output (stderr still gets
/// the `Error:` line from `main`). A document that cannot be built (not
/// expected) prints nothing: the failure itself is reported.
///
/// # Arguments
///
/// * `failure` - Why the command failed
/// * `console` - Where the document goes
pub fn show_failure(failure: &Failure, console: &mut Console<'_>) {
    let Ok(document) = failure.to_json() else {
        return;
    };
    for remedy in failure.remedies() {
        console.note_once(HINT, &remedy);
    }
    if let Failure::Advised { advice, .. } = failure {
        console.note_once(CONTAINER_ADVICE, advice);
    }
    console.show(&document, true);
}

/// Load the inventory for reading, with a notice when it is read-only
/// (written by a newer apvm: it can be shown but not changed).
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `console` - Where the notice goes
///
/// # Errors
///
/// Those of `inventory_io::load` (an unreadable, invalid or unsupported file).
pub fn load(path: &Path, console: &mut Console<'_>) -> Result<Inventory, Failure> {
    let inventory = inventory_io::load(path)?;
    if inventory.is_read_only() {
        console.notice(
            "inventory_read_only",
            &format!(
                "the inventory has format version {}, newer than this apvm writes ({}); \
                 it is read-only: upgrade apvm to change it",
                inventory.version(),
                INVENTORY_VERSION
            ),
        );
    }
    Ok(inventory)
}

/// A `--json` document: `body`'s fields after `"schema": 1`, pretty-printed,
/// with a trailing newline.
///
/// # Arguments
///
/// * `body` - A value that serializes to a JSON object
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected for apvm's
/// records).
pub fn json_document<T: Serialize>(body: &T) -> Result<String, Failure> {
    /// The document: the schema version, then the body's fields.
    #[derive(Serialize)]
    struct Document<'a, T> {
        /// Always [`JSON_SCHEMA`].
        schema: u32,
        /// The command's fields.
        #[serde(flatten)]
        body: &'a T,
    }
    let document = Document {
        schema: JSON_SCHEMA,
        body,
    };
    let mut text = serde_json::to_string_pretty(&document).map_err(Failure::Json)?;
    text.push('\n');
    Ok(text)
}

/// Rows aligned in columns two spaces apart, one line each (with its
/// newline); the last column is not padded, so no line ends with spaces.
/// Widths count characters.
///
/// # Arguments
///
/// * `indent` - Text in front of every line
/// * `rows` - The cells, row by row
pub fn table(indent: &str, rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            format!("{indent}{}\n", cells.join("  ").trim_end())
        })
        .collect()
}

/// Where ssh connects: `[user@]host[:port]`, with the effective user and
/// port; an IPv6 address is bracketed when a port follows.
///
/// # Arguments
///
/// * `host` - The server's host, as written
/// * `ssh` - The server's effective SSH settings
pub fn destination(host: &str, ssh: &ResolvedSsh) -> String {
    let user = ssh
        .user
        .as_ref()
        .map(|user| format!("{}@", user.value))
        .unwrap_or_default();
    match &ssh.port {
        Some(port) if host.contains(':') => format!("{user}[{host}]:{}", port.value),
        Some(port) => format!("{user}{host}:{}", port.value),
        None => format!("{user}{host}"),
    }
}

/// `n` and `noun`, plural when `n` is not 1: `1 site`, `2 sites`.
///
/// # Arguments
///
/// * `n` - How many
/// * `noun` - The singular noun (plural adds `s`)
pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// Ids quoted and comma-separated: `'shop', 'blog'`. For ids from the
/// inventory, which never hold quotes or control characters.
///
/// # Arguments
///
/// * `ids` - The ids
pub fn quoted_ids<S: AsRef<str>>(ids: &[S]) -> String {
    ids.iter()
        .map(|id| format!("'{}'", id.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A [`Console`] for tests: it records the output, the diagnostics and the
/// questions asked, and answers every question the same way.
#[cfg(test)]
pub(crate) struct Recorder {
    /// Everything printed to the output.
    pub out: String,
    /// Everything printed to the diagnostics.
    pub err: String,
    /// Every question asked, in order.
    pub asked: Vec<String>,
    /// Every notice told, in order.
    pub notices: Vec<Note>,
}

#[cfg(test)]
impl Recorder {
    /// An empty recorder.
    pub fn new() -> Self {
        Self {
            out: String::new(),
            err: String::new(),
            asked: Vec::new(),
            notices: Vec::new(),
        }
    }

    /// Run `f` with a console that answers `answer` (`None`: nobody can
    /// be asked).
    pub fn run<T>(&mut self, answer: Option<bool>, f: impl FnOnce(&mut Console<'_>) -> T) -> T {
        self.run_asking(|_| Ok(answer), f)
    }

    /// Run `f` with a console whose questions `ask` answers.
    pub fn run_asking<T>(
        &mut self,
        mut ask: impl FnMut(&str) -> io::Result<Option<bool>>,
        f: impl FnOnce(&mut Console<'_>) -> T,
    ) -> T {
        let (out, err, asked) = (&mut self.out, &mut self.err, &mut self.asked);
        let mut out = |text: &str| out.push_str(text);
        let mut err = |text: &str| err.push_str(text);
        let mut ask = |question: &str| {
            asked.push(question.to_string());
            ask(question)
        };
        let mut console = Console {
            out: &mut out,
            err: &mut err,
            ask: &mut ask,
            notices: Vec::new(),
        };
        let result = f(&mut console);
        self.notices.append(&mut console.notices);
        result
    }

    /// The one `--json` document on the output: a second one, or text next
    /// to it, does not parse.
    #[track_caller]
    pub fn document(&self) -> Value {
        serde_json::from_str(&self.out)
            .unwrap_or_else(|error| panic!("not one document ({error}):\n{}", self.out))
    }

    /// The kinds of the [`Recorder::document`]'s `notices`, in order.
    #[track_caller]
    pub fn notice_kinds(&self) -> Vec<String> {
        let notices = self.document()["notices"].take();
        let notices = notices.as_array().cloned().unwrap_or_default();
        let kind = |note: &Value| note["kind"].as_str().expect("a kind").to_string();
        notices.iter().map(kind).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apvm_sites::{Server, Site};

    /// A refused server: two problems, with record locations.
    fn refused_server() -> Error {
        let mut server = Server::new("eu-1", "203.0.113.10");
        server.ssh.port = Some(0);
        server.ssh.identity_file = Some("~/my key".into());
        match Inventory::new().add_server(server) {
            Err(error) => error,
            Ok(()) => panic!("port 0 and a key path with a space are refused"),
        }
    }

    #[test]
    fn apvm_errors_have_the_codes_of_their_cause() {
        use apvm_core::Error as E;
        let fixable = [
            E::ProjectNotFound("nope".into()),
            E::RefNotFound("Branch 'x' not found".into()),
            E::Config("invalid JSON".into()),
            E::ReleaseNotFound {
                tag: "v9".into(),
                repo: "o/r".into(),
            },
        ];
        for error in &fixable {
            assert_eq!(core_code(error), "invalid_input", "{error:?}");
        }
        let failed = [
            E::Git("clone failed".into()),
            E::Build("composer failed".into()),
            E::Io(io::Error::other("disk")),
        ];
        for error in &failed {
            assert_eq!(core_code(error), "build_failed", "{error:?}");
        }
        // The message stays the one `apvm build` prints.
        let missing = Failure::from(E::RefNotFound("Branch 'x' not found".into()));
        assert_eq!(missing.to_string(), "Git error: Branch 'x' not found");
    }

    #[test]
    fn unapproved_code_is_not_approved() {
        let fork = apvm_core::Error::ForkNotApproved {
            pr: 7,
            head_repo: Some("someone/r".into()),
            head_label: None,
            commit: None,
            in_container: false,
        };
        assert_eq!(core_code(&fork), "not_approved");
        assert_eq!(Failure::from(fork).code(), "not_approved");
    }

    #[test]
    fn a_build_not_approved_is_not_approved_exit_1_with_its_message() {
        use crate::commands::build::BuildFailure;
        let message = "PR #7 is from a fork; re-run with --trust-fork to build it";
        let failure = Failure::from(BuildFailure::NotApproved(message.into()));
        assert!(matches!(&failure, Failure::NotApproved(_)), "{failure:?}");
        assert_eq!(failure.code(), "not_approved");
        assert_eq!(failure.exit_code(), 1);
        assert!(!failure.is_silent() && !failure.reported());
        assert_eq!(failure.to_string(), message);
        let json: serde_json::Value =
            serde_json::from_str(&failure.to_json().expect("serializes")).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({
                "schema": 1,
                "error": {"code": "not_approved", "message": message, "problems": []}
            })
        );
        // A core error keeps the mapping of `From<apvm_core::Error>`: a
        // sites refusal it carries stays the library's.
        let core = Failure::from(BuildFailure::Core(apvm_core::Error::Build("npm".into())));
        assert!(matches!(&core, Failure::Core(_)), "{core:?}");
        assert_eq!(core.code(), "build_failed");
        let unknown = Error::NotFound {
            kind: EntityKind::Site,
            id: "x".into(),
        };
        let sites = Failure::from(BuildFailure::Core(apvm_core::Error::Sites(unknown)));
        assert!(matches!(&sites, Failure::Sites(_)), "{sites:?}");
        assert_eq!(sites.code(), "invalid_input");
    }

    #[test]
    fn a_failed_container_says_what_helps_after_the_error_and_as_a_hint() {
        use apvm_core::container::Error as Container;
        let failure = |untrusted| {
            Failure::from(apvm_core::Error::Container {
                error: Box::new(Container::NoEngine { wanted: None }),
                untrusted,
            })
        };
        let error = Container::NoEngine { wanted: None }.to_string();
        let way_out = "Or use --no-container: it builds on this machine, with your permissions";
        let trusted = failure(false);
        assert_eq!(trusted.to_string(), format!("{error}\n{way_out}"));
        assert_eq!(trusted.code(), "container_unavailable");
        assert_eq!(trusted.json_error().message, error);
        assert_eq!(trusted.remedies(), [way_out]);
        let untrusted = failure(true);
        assert_eq!(untrusted.to_string(), error);
        assert!(untrusted.remedies().is_empty());
    }

    #[test]
    fn an_unreadable_config_is_invalid_input() {
        let unreadable = Failure::unusable_config(apvm_core::Error::Io(io::Error::from(
            io::ErrorKind::PermissionDenied,
        )));
        assert_eq!(unreadable.code(), "invalid_input");
        assert_eq!(unreadable.exit_code(), 1);
        assert!(
            unreadable.to_string().starts_with("IO error: "),
            "{unreadable}"
        );
    }

    #[test]
    fn a_redacted_failure_shows_its_error_but_its_document_only_the_message() {
        let error = || apvm_core::Error::Config("invalid type: string \"ghp_secret\"".into());
        let failure = Failure::unusable_config(error());
        assert_eq!(failure.to_string(), error().to_string());
        // Wrapped as a status query's refusal too.
        for failure in [failure, Failure::unusable_config(error()).refused()] {
            let document = failure.to_json().expect("serializes");
            assert!(!document.contains("ghp_secret"), "{document}");
            let json: Value = serde_json::from_str(&document).expect("JSON");
            assert_eq!(json["error"]["message"], UNUSABLE_CONFIG);
            assert_eq!(json["error"]["code"], "invalid_input");
        }
    }

    #[test]
    fn a_commands_own_code_replaces_only_the_catch_all_one() {
        use apvm_core::Error as E;
        let failure = Failure::command;
        for fallback in [
            "build_failed",
            "cache_failed",
            "config_failed",
            "skill_failed",
            "update_failed",
            "uninstall_failed",
            INTERNAL_ERROR,
        ] {
            let disk = || E::Io(io::Error::other("disk"));
            assert_eq!(failure(disk(), fallback).code(), fallback);
            // The text is the error's own, and so is the document's.
            assert_eq!(
                failure(disk(), fallback).to_string(),
                disk().to_string(),
                "{fallback}"
            );
            assert_eq!(failure(disk(), fallback).exit_code(), 1);
        }
        let not_approved = E::ForkNotApproved {
            pr: 7,
            head_repo: None,
            head_label: None,
            commit: None,
            in_container: false,
        };
        let refused_by_the_cache = E::Storage(apvm_storage::Error::InvalidInput {
            what: "project",
            value: String::new(),
            reason: "empty".into(),
        });
        for (error, code) in [
            (E::ProjectNotFound("x".into()), "invalid_input"),
            (E::Config("no home".into()), "invalid_input"),
            (not_approved, "not_approved"),
            (refused_by_the_cache, "invalid_input"),
        ] {
            assert_eq!(failure(error, "cache_failed").code(), code);
        }
    }

    #[test]
    fn a_commands_sites_refusal_keeps_its_problems_and_remedies() {
        let refused = Failure::command(refused_server().into(), "cache_failed");
        assert_eq!(refused.code(), "invalid_input");
        assert_eq!(refused.problems(), refused_server().problems());
        assert!(!refused.problems().is_empty());
        let unknown = Error::NotFound {
            kind: EntityKind::Site,
            id: "x".into(),
        };
        let unknown = Failure::command(unknown.into(), "cache_failed");
        assert_eq!(unknown.remedies(), ["'apvm site list' shows the sites"]);
    }

    #[test]
    fn name_flags_renames_mapped_locations_and_keeps_the_rest() {
        let flags: &FlagMap = &[("ssh.port", "--port"), ("wp_cli", "--wp-cli")];
        assert_eq!(flag_location("ssh.port", flags), "--port");
        assert_eq!(flag_location("wp_cli[1]", flags), "--wp-cli[1]");
        assert_eq!(flag_location("wp_cli.x", flags), "--wp-cli.x");
        // A longer field that merely starts like a mapped one is not it.
        assert_eq!(flag_location("ssh.portal", flags), "ssh.portal");
        assert_eq!(flag_location("host", flags), "host");
        assert_eq!(flag_location("", flags), "");
    }

    #[test]
    fn target_locations_name_the_flag_typed() {
        let cases = [
            ("sites[0]", 2, "<ID>"),
            ("sites[1]", 2, "<ID>"),
            ("sites[2]", 2, "--site"),
            ("sites[0]", 0, "--site"),
            ("groups[0]", 1, "--group"),
            ("groups[12]", 0, "--group"),
            ("servers[3]", 0, "--server"),
            ("all_sites", 0, "--all-sites"),
            // Not a selection's location: unchanged.
            ("sites", 0, "sites"),
            ("groups", 0, "groups"),
            ("all_sites[0]", 0, "all_sites[0]"),
            ("sites[x]", 0, "sites[x]"),
            ("sites[-1]", 0, "sites[-1]"),
            ("ssh.port", 0, "ssh.port"),
            ("sitesx[0]", 0, "sitesx[0]"),
            ("", 0, ""),
        ];
        for (location, positional, expected) in cases {
            assert_eq!(
                target_location(location, positional),
                expected,
                "{location} with {positional} positional"
            );
        }
    }

    #[test]
    fn name_target_flags_renames_a_refused_selection() {
        let mut inventory = Inventory::new();
        inventory
            .add_server(Server::new("eu-1", "203.0.113.10"))
            .expect("server");
        let targets = apvm_sites::Targets::new()
            .with_sites(["nope", "gone"])
            .with_groups(["nogroup"])
            .with_servers(["x"]);
        let error = inventory.resolve_targets(&targets).expect_err("refused");
        let Failure::Sites(error) = name_target_flags(error, 1) else {
            panic!("stays a library error");
        };
        let locations: Vec<&str> = error
            .problems()
            .iter()
            .map(|problem| problem.location.as_str())
            .collect();
        assert_eq!(locations, ["<ID>", "--site", "--group", "--server"]);
        let empty = Inventory::new()
            .resolve_targets(&apvm_sites::Targets::all())
            .expect_err("no sites");
        let Failure::Sites(empty) = name_target_flags(empty, 0) else {
            panic!("stays a library error");
        };
        // A summary without a location, then the part that selected nothing.
        let locations: Vec<&str> = empty
            .problems()
            .iter()
            .map(|problem| problem.location.as_str())
            .collect();
        assert_eq!(locations, ["", "--all-sites"]);
        let other = Error::NotFound {
            kind: EntityKind::Site,
            id: "x".into(),
        };
        let Failure::Sites(kept) = name_target_flags(other, 0) else {
            panic!("stays a library error");
        };
        assert_eq!(kept.to_string(), "site 'x' does not exist");
    }

    #[test]
    fn name_flags_rewrites_only_invalid_input() {
        let flags: &FlagMap = &[("ssh.port", "--port"), ("ssh.identity_file", "--key")];
        let Failure::Sites(error) = name_flags(refused_server(), flags) else {
            panic!("stays a library error");
        };
        let locations: Vec<&str> = error
            .problems()
            .iter()
            .map(|p| p.location.as_str())
            .collect();
        assert_eq!(locations, ["--port", "--key"]);
        assert_eq!(error.code(), Code::InvalidInput);

        let other = Error::NotFound {
            kind: EntityKind::Server,
            id: "x".into(),
        };
        let Failure::Sites(kept) = name_flags(other, flags) else {
            panic!("stays a library error");
        };
        assert_eq!(kept.to_string(), "server 'x' does not exist");
    }

    #[test]
    fn invalid_input_lists_one_problem_per_line() {
        let failure = name_flags(refused_server(), &[("ssh.port", "--port")]);
        let text = failure.to_string();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("invalid server 'eu-1':"));
        assert!(
            lines.next().is_some_and(|l| l.starts_with("  --port: ")),
            "{text}"
        );
        assert!(
            lines
                .next()
                .is_some_and(|l| l.starts_with("  ssh.identity_file: ")),
            "{text}"
        );
        assert_eq!(lines.next(), None, "{text}");
    }

    #[test]
    fn errors_without_problems_render_as_is_with_their_remedy() {
        let mut inventory = Inventory::new();
        inventory
            .add_server(Server::new("eu-1", "h"))
            .expect("valid server");
        inventory
            .add_site(Site::new("shop", "eu-1", "/var/www/shop"))
            .expect("valid site");
        let in_use = inventory.remove_server("eu-1", false).expect_err("in use");
        assert_eq!(
            Failure::from(in_use).to_string(),
            "server 'eu-1' is used by 1 site(s): 'shop'\n  \
             pass --cascade to remove those sites with it"
        );
        assert_eq!(
            not_found(EntityKind::Server, "nope").to_string(),
            "server 'nope' does not exist\n  'apvm server list' shows the servers"
        );
        let taken = inventory
            .add_server(Server::new("eu-1", "h"))
            .expect_err("taken");
        assert_eq!(
            Failure::from(taken).to_string(),
            "server 'eu-1' already exists\n  \
             change it with 'apvm server edit', or choose another id"
        );
    }

    #[test]
    fn unknown_ids_name_where_to_find_the_records() {
        assert_eq!(
            not_found(EntityKind::Site, "x").to_string(),
            "site 'x' does not exist\n  'apvm site list' shows the sites"
        );
        assert_eq!(
            not_found(EntityKind::Group, "qa").to_string(),
            "group 'qa' does not exist\n  'apvm group list' shows the groups"
        );
    }

    #[test]
    fn with_remedy_adds_a_line_to_a_remedied_failure() {
        let failure = not_found(EntityKind::Site, "x")
            .with_remedy("first".into())
            .with_remedy("second".into());
        assert!(
            failure.to_string().ends_with("\n  first\n  second"),
            "{failure}"
        );
        let usage = Failure::Usage("u".into()).with_remedy("r".into());
        assert_eq!(usage.to_string(), "u", "only library refusals get one");
    }

    #[test]
    fn an_invalid_file_lists_its_problems_and_says_how_to_fix_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("inventory.json");
        std::fs::write(
            &path,
            r#"{"version": 1, "servers": [{"id": "a", "host": "-x"}, {"id": "a", "host": "h"}]}"#,
        )
        .expect("write");
        let failure = Failure::from(inventory_io::load(&path).expect_err("invalid"));
        assert_eq!(failure.code(), "inventory_invalid");
        let text = failure.to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[0].ends_with("inventory.json: invalid inventory:"),
            "{text}"
        );
        assert!(lines[1].starts_with("  servers[0].host: "), "{text}");
        assert!(
            lines[2].starts_with("  servers[1].id: duplicate id 'a'"),
            "{text}"
        );
        assert!(lines[3].starts_with("  fix the file by hand"), "{text}");
        assert_eq!(lines.len(), 4, "{text}");
    }

    #[test]
    fn listed_falls_back_when_the_message_has_another_shape() {
        // A newer, unreadable inventory: its message holds the problems in
        // the middle, so it is shown on one line, unchanged.
        let text = r#"{"version": 2, "servers": [{"id": "-bad", "host": "h"}]}"#;
        let error = Inventory::from_json(text).expect_err("unsupported");
        assert!(!error.problems().is_empty());
        assert_eq!(listed(&error), None);
        assert_eq!(render(&error), error.to_string());
    }

    #[test]
    fn every_failure_has_a_stable_code() {
        let json_error = match serde_json::from_str::<u8>("x") {
            Err(error) => error,
            Ok(_) => panic!("not JSON"),
        };
        let cases = [
            (Failure::Usage("x".into()), "invalid_input"),
            (
                Failure::ConfirmationRequired("x".into()),
                "confirmation_required",
            ),
            (
                Failure::Prompt(io::Error::other("x")),
                "confirmation_required",
            ),
            (Failure::Changed("x".into()), "inventory_changed"),
            (Failure::Json(json_error), "internal_error"),
            (not_found(EntityKind::Server, "x"), "invalid_input"),
        ];
        for (failure, code) in cases {
            assert_eq!(failure.code(), code, "{failure}");
        }
        assert_eq!(
            Failure::Prompt(io::Error::other("closed")).to_string(),
            "cannot ask for confirmation: closed"
        );
    }

    #[test]
    fn failures_render_as_json_with_code_message_and_problems() {
        let failure = name_flags(refused_server(), &[("ssh.port", "--port")]);
        let json: serde_json::Value =
            serde_json::from_str(&failure.to_json().expect("serializes")).expect("JSON");
        assert_eq!(json["schema"], 1);
        assert_eq!(json["error"]["code"], "invalid_input");
        let message = json["error"]["message"].as_str().expect("message");
        assert!(
            message.starts_with("invalid server 'eu-1': --port: "),
            "{message}"
        );
        assert!(!message.contains('\n'), "one line: {message}");
        assert_eq!(json["error"]["problems"][0]["location"], "--port");
        assert_eq!(
            json["error"]["problems"][1]["location"],
            "ssh.identity_file"
        );

        let usage = Failure::Usage("pass one".into())
            .to_json()
            .expect("serializes");
        let json: serde_json::Value = serde_json::from_str(&usage).expect("JSON");
        assert_eq!(json["error"]["message"], "pass one");
        assert_eq!(json["error"]["problems"], serde_json::json!([]));
    }

    #[test]
    fn a_refusal_exits_2_and_is_otherwise_the_failure_it_wraps() {
        let inner = || name_flags(refused_server(), &[("ssh.port", "--port")]);
        let refused = inner().refused();
        assert_eq!(refused.exit_code(), 2);
        assert!(!refused.is_silent());
        assert_eq!(refused.code(), inner().code());
        assert_eq!(refused.to_string(), inner().to_string());
        assert_eq!(refused.problems(), inner().problems());
        assert_eq!(
            refused.to_json().expect("serializes"),
            inner().to_json().expect("serializes")
        );
        assert!(!refused.reported());
        // Refusing twice does not nest.
        assert!(
            matches!(refused.refused(), Failure::Refused(inner) if matches!(*inner, Failure::Sites(_)))
        );
        assert_eq!(inner().exit_code(), 1);
    }

    #[test]
    fn not_run_exits_255_and_is_otherwise_the_failure_it_wraps() {
        let inner = || name_flags(refused_server(), &[("ssh.port", "--port")]);
        let not_run = inner().not_run();
        assert_eq!(not_run.exit_code(), 255);
        assert!(!not_run.is_silent());
        assert_eq!(not_run.code(), inner().code());
        assert_eq!(not_run.to_string(), inner().to_string());
        assert_eq!(not_run.problems(), inner().problems());
        assert_eq!(
            not_run.to_json().expect("serializes"),
            inner().to_json().expect("serializes")
        );
        assert!(!not_run.reported());
        let reported = Failure::NotDone {
            message: "m".into(),
            code: "ssh_timeout",
        };
        assert!(reported.not_run().reported());
        // Wrapping twice does not nest.
        assert!(
            matches!(not_run.not_run(), Failure::NotRun(inner) if matches!(*inner, Failure::Sites(_)))
        );
    }

    #[test]
    fn a_passthrough_exits_with_wp_clis_status_silently() {
        for exit in [1, 2, 254] {
            let failure = Failure::Passthrough(exit);
            assert_eq!(failure.exit_code(), exit);
            assert!(failure.is_silent() && failure.reported());
            assert_eq!(failure.code(), "wp_command_failed");
            assert!(failure.problems().is_empty());
        }
    }

    #[test]
    fn confirm_change_skips_the_question_with_yes() {
        let mut recorder = Recorder::new();
        let go = recorder.run(Some(false), |console| {
            confirm_change(console, true, "Remove?", || unreachable!("never asked"))
        });
        assert!(go.expect("confirmed"));
        assert!(recorder.asked.is_empty());
    }

    #[test]
    fn confirm_change_asks_and_returns_the_answer() {
        for answer in [true, false] {
            let mut recorder = Recorder::new();
            let go = recorder.run(Some(answer), |console| {
                confirm_change(console, false, "Remove x?", String::new)
            });
            assert_eq!(go.expect("answered"), answer);
            assert_eq!(recorder.asked, ["Remove x? [y/N]"]);
        }
    }

    #[test]
    fn confirm_change_refuses_when_nobody_can_be_asked() {
        let mut recorder = Recorder::new();
        let refused = recorder.run(None, |console| {
            confirm_change(console, false, "Remove?", || "pass -y".to_string())
        });
        match refused {
            Err(Failure::ConfirmationRequired(message)) => assert_eq!(message, "pass -y"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn confirm_change_refuses_when_nobody_would_see_the_question() {
        let mut recorder = Recorder::new();
        let result = recorder.run_asking(
            |_| Err(prompt::unseen()),
            |console| confirm_change(console, false, "Remove x?", || unreachable!("stdin's")),
        );
        let failure = result.expect_err("neither a yes nor a no");
        assert!(matches!(failure, Failure::ConfirmationRequired(_)));
        assert_eq!(
            failure.to_string(),
            "this needs a confirmation (Remove x?), and stderr, where it is asked, is not a \
             terminal; pass -y (--yes) to go ahead without asking"
        );
        assert_eq!((&*recorder.out, &*recorder.err), ("", ""));
    }

    #[test]
    fn confirm_change_reports_a_failed_prompt() {
        let mut recorder = Recorder::new();
        let result = recorder.run_asking(
            |_| Err(io::Error::other("no tty")),
            |console| confirm_change(console, false, "Remove?", String::new),
        );
        assert!(matches!(result, Err(Failure::Prompt(_))));
    }

    #[test]
    fn load_warns_about_a_read_only_inventory_only() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("inventory.json");
        let mut recorder = Recorder::new();
        let empty = recorder.run(None, |console| load(&path, console));
        assert_eq!(empty.expect("missing = empty"), Inventory::new());
        assert_eq!(recorder.err, "");

        std::fs::write(&path, r#"{"version": 7}"#).expect("write");
        let newer = recorder.run(None, |console| load(&path, console));
        assert!(newer.expect("readable").is_read_only());
        assert!(
            recorder
                .err
                .contains("format version 7, newer than this apvm writes (1)"),
            "{}",
            recorder.err
        );
    }

    #[test]
    fn json_document_puts_the_schema_first_and_ends_with_a_newline() {
        #[derive(Serialize)]
        struct Body {
            servers: Vec<u8>,
        }
        let text = json_document(&Body { servers: vec![1] }).expect("serializes");
        assert!(text.ends_with("}\n"), "{text}");
        let json: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(json, serde_json::json!({"schema": 1, "servers": [1]}));
        assert!(text.find("schema") < text.find("servers"), "{text}");
    }

    #[test]
    fn an_aborted_document_names_what_was_not_done() {
        assert_eq!(
            aborted_document("server remove").expect("serializes"),
            "{\n  \"schema\": 1,\n  \"operation\": \"server remove\",\n  \
             \"aborted\": true,\n  \"ok\": true\n}\n"
        );
    }

    #[test]
    fn a_declined_question_is_reported_on_the_output_in_both_modes() {
        for json in [false, true] {
            let mut recorder = Recorder::new();
            recorder
                .run(None, |console| show_aborted("group remove", json, console))
                .expect("serializes");
            if json {
                let document = aborted_document("group remove").expect("serializes");
                assert_eq!((recorder.out, &*recorder.err), (document, ABORTED));
            } else {
                assert_eq!((&*recorder.out, &*recorder.err), (ABORTED, ""));
            }
        }
    }

    #[test]
    fn table_aligns_columns_without_trailing_spaces() {
        let rows = vec![
            vec!["ID".to_string(), "NAME".to_string()],
            vec!["eu-1".to_string(), String::new()],
            vec!["ñ".to_string(), "Ünïcode".to_string()],
        ];
        assert_eq!(
            table("  ", &rows),
            "  ID    NAME\n  eu-1\n  ñ     Ünïcode\n"
        );
        assert_eq!(table("", &[]), "");
    }

    #[test]
    fn count_and_quoted_ids_read_naturally() {
        assert_eq!(count(0, "site"), "0 sites");
        assert_eq!(count(1, "site"), "1 site");
        assert_eq!(count(2, "group"), "2 groups");
        assert_eq!(quoted_ids(&["shop", "blog"]), "'shop', 'blog'");
        assert_eq!(quoted_ids::<&str>(&[]), "");
    }

    #[test]
    fn console_warn_writes_one_warn_line_to_the_diagnostics() {
        let mut recorder = Recorder::new();
        recorder.run(None, |console| {
            console.warn("careful");
            console.print("data\n");
        });
        assert!(recorder.err.ends_with("  careful\n"), "{:?}", recorder.err);
        assert!(recorder.err.contains("warn"), "{:?}", recorder.err);
        assert_eq!(recorder.out, "data\n");
        assert_eq!(recorder.notices, [], "a plain warning is no notice");
    }

    /// A note of `kind` saying `message`.
    fn note(kind: &'static str, message: &str) -> Note {
        Note {
            kind,
            message: message.into(),
        }
    }

    /// A document with a nested last field.
    fn document() -> String {
        #[derive(Serialize)]
        struct Body {
            servers: Vec<u8>,
        }
        json_document(&Body { servers: vec![1] }).expect("serializes")
    }

    #[test]
    fn with_notices_keeps_a_document_without_notices_as_is() {
        assert_eq!(with_notices(&document(), &[]), document());
    }

    #[test]
    fn with_notices_appends_them_after_the_unchanged_fields() {
        let text = with_notices(&document(), &[note("a", "one")]).into_owned();
        assert_eq!(
            text,
            r#"{
  "schema": 1,
  "servers": [
    1
  ],
  "notices": [
    {
      "kind": "a",
      "message": "one"
    }
  ]
}
"#
        );
    }

    #[test]
    fn with_notices_keeps_the_order_and_any_character() {
        let odd = "line\n}\n \"quoted\" \\ ñ \u{1b}[31m";
        let text = with_notices(&document(), &[note("b", odd), note("a", "two")]).into_owned();
        assert!(!text.contains('\u{1b}'), "{text}");
        let json: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({"schema": 1, "servers": [1], "notices": [
                {"kind": "b", "message": odd},
                {"kind": "a", "message": "two"},
            ]})
        );
    }

    #[test]
    fn a_notice_is_a_warn_line_and_only_json_repeats_it() {
        let mut warned = Recorder::new();
        warned.run(None, |console| console.warn("careful"));
        let mut recorder = Recorder::new();
        recorder.run(None, |console| {
            console.notice("a", "careful");
            console.show("text\n", false);
            console.show(&document(), true);
        });
        assert_eq!(recorder.err, warned.err, "the same stderr line");
        assert_eq!(recorder.notices, [note("a", "careful")]);
        let expected = with_notices(&document(), &recorder.notices).into_owned();
        assert_eq!(recorder.out, format!("text\n{expected}"));
    }

    #[test]
    fn a_note_is_kept_without_printing_anything() {
        let mut recorder = Recorder::new();
        recorder.run(None, |console| console.note("a", "told elsewhere"));
        assert_eq!(recorder.notices, [note("a", "told elsewhere")]);
        assert_eq!((recorder.err.as_str(), recorder.out.as_str()), ("", ""));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "not a json_document")]
    fn with_notices_refuses_a_text_in_another_layout() {
        with_notices(r#"{"schema": 1}"#, &[note("a", "lost")]);
    }

    #[test]
    fn a_failure_document_holds_the_notices_told_before_it() {
        let mut recorder = Recorder::new();
        recorder.run(None, |console| {
            console.notice("a", "careful");
            print_json_failure(&Err(Failure::Usage("no".into())), true, console);
        });
        let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
        assert_eq!(json["error"]["code"], "invalid_input");
        assert_eq!(
            json["notices"],
            serde_json::json!([{"kind": "a", "message": "careful"}])
        );
    }

    /// The `notices` of a failed command's `--json` document.
    fn failure_notices(failure: Failure) -> serde_json::Value {
        let mut recorder = Recorder::new();
        recorder.run(None, |console| {
            print_json_failure(&Err(failure), true, console);
        });
        assert_eq!(recorder.err, "", "stderr is main's");
        let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
        json["notices"].clone()
    }

    #[test]
    fn a_failure_document_holds_every_remedy_the_text_shows() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("inventory.json");
        std::fs::write(&path, "{ broken").expect("written");
        let broken = || Recorder::new().run(None, |console| load(&path, console).unwrap_err());
        let remedied = || {
            not_found(EntityKind::Site, "x")
                .with_remedy("first".into())
                .with_remedy("second".into())
        };
        let list = "'apvm site list' shows the sites";
        let fix = "fix the file by hand (apvm never rewrites an inventory it cannot read), \
                   or point APVM_INVENTORY at another inventory";
        let cases = [
            (broken(), vec![fix]),
            (broken().refused(), vec![fix]),
            (broken().not_run(), vec![fix]),
            (remedied(), vec![list, "first", "second"]),
        ];
        for (failure, remedies) in cases {
            let text = failure.to_string();
            let shown = format!("\n  {}", remedies.join("\n  "));
            assert!(text.ends_with(&shown), "{text}");
            let hints: Vec<_> = remedies
                .iter()
                .map(|remedy| serde_json::json!({"kind": "hint", "message": remedy}))
                .collect();
            assert_eq!(failure_notices(failure), serde_json::Value::Array(hints));
        }
    }

    /// A build that finished.
    fn a_build() -> Built {
        let output = apvm_core::BuildOutput {
            result: apvm_core::build::BuildResult::new(vec![], "/w".into(), "1".into(), vec![]),
            resolved_ref: apvm_core::ResolvedRef {
                input: "x".into(),
                source: apvm_core::RefSource::Branch("x".into()),
                git_ref: "x".into(),
                commit_sha: None,
                fork: None,
            },
            commit: "abc".into(),
            commit_short: "abc".into(),
            branch: "x".into(),
            version_override: None,
            local: None,
            from_repo: None,
            license: None,
            container: None,
        };
        Built::new("imagify", &output, |_| false)
    }

    #[test]
    fn a_failure_after_a_build_only_adds_the_build_to_its_document() {
        let failures: [fn() -> Failure; 4] = [
            || not_found(EntityKind::Site, "x"),
            || name_flags(refused_server(), &[]),
            || Failure::ConfirmationRequired("pass -y".into()),
            || Failure::Usage("no".into()).refused(),
        ];
        for failure in failures {
            let (plain, after) = (failure(), failure().after_build(a_build()));
            assert_eq!(after.to_string(), plain.to_string());
            assert_eq!(after.code(), plain.code());
            assert_eq!(after.exit_code(), plain.exit_code());
            assert!(!after.is_silent() && !after.reported());
            let document = |failure: &Failure| -> Value {
                serde_json::from_str(&failure.to_json().expect("JSON")).expect("JSON")
            };
            let (plain_document, mut document) = (document(&plain), document(&after));
            assert_eq!(document["build"]["plugin"], "imagify");
            document.as_object_mut().expect("fields").remove("build");
            assert_eq!(document, plain_document);
            assert_eq!(failure_notices(after), failure_notices(plain));
        }
    }

    #[test]
    fn a_failure_whose_message_says_it_all_has_no_hint() {
        for failure in [
            Failure::Usage("pass one".into()),
            Failure::ConfirmationRequired("pass -y".into()),
            Failure::Changed("run the command again".into()),
            name_flags(refused_server(), &[]),
        ] {
            assert_eq!(failure_notices(failure), serde_json::Value::Null);
        }
    }

    #[test]
    fn note_once_keeps_one_of_each_notice() {
        let mut recorder = Recorder::new();
        recorder.run(None, |console| {
            for (kind, message) in [("a", "x"), ("a", "x"), ("b", "x"), ("a", "y"), ("b", "x")] {
                console.note_once(kind, message);
            }
        });
        assert_eq!(
            recorder.notices,
            [note("a", "x"), note("b", "x"), note("a", "y")]
        );
        assert_eq!((recorder.err.as_str(), recorder.out.as_str()), ("", ""));
    }
}

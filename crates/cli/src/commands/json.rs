//! What a command gives `main` when `--json` was asked for.
//!
//! Every command has one JSON entry point, returning
//! `Result<`[`Reply`]`, `[`Failure`]`>`, and [`finish`] is the one place that
//! prints the document. So a run prints exactly one:
//!
//! | The command returns | On stdout |
//! |---|---|
//! | `Ok(`[`Reply::document`]`)` | its document |
//! | `Ok(`[`Reply::Printed`]`)` | nothing more: the command printed its own |
//! | `Err(failure)` | the failure's document |
//!
//! A run that ends before there is a command (refused arguments, `--help`,
//! `--version`, no async runtime) prints its one document in `main` or
//! [`crate::usage`].
//!
//! Rules for a JSON path:
//!
//! - No `println!`: it panics on a closed stdout.
//! - Warnings go through [`Console::notice`] on the console that prints the
//!   document: `main`'s, given to [`finish`], for a [`Reply::document`] and
//!   for an `Err`; the command's own for [`Reply::Printed`], where a notice on
//!   `main`'s is lost.
//! - What a command that prints its own document returns is always wrapped
//!   (`Ok(Reply::Printed(result))`), never propagated with `?`.

use serde::Serialize;

use super::inventory::{Console, Failure, json_document, show_failure};

/// What a command that ran with `--json` answers.
///
/// The type cannot tell whether a failure's document was printed, so the
/// command must: `Ok(Reply::Printed(Err(failure)))` when it was not gives no
/// document, and `Err(failure)` when it was gives two.
#[derive(Debug)]
pub enum Reply {
    /// The command's document, for [`finish`] to print. Made by
    /// [`Reply::document`].
    Document {
        /// What [`json_document`] returned, nothing else.
        text: String,
        /// The command's result: an error when the document reports
        /// something not done (`"ok": false`); it goes to stderr and gives
        /// the exit status.
        outcome: Result<(), Failure>,
    },
    /// The command printed its document itself, failures included, on its own
    /// console (`main`'s notices are not in it); only its result is left.
    Printed(Result<(), Failure>),
}

impl Reply {
    /// The document of `body`, for a command that ended with `outcome`.
    ///
    /// # Arguments
    ///
    /// * `body` - The document's fields (serializes to a JSON object)
    /// * `outcome` - The command's result, see [`Reply::Document`]
    ///
    /// # Errors
    ///
    /// Those of [`json_document`].
    pub fn document<T: Serialize>(body: &T, outcome: Result<(), Failure>) -> Result<Self, Failure> {
        let text = json_document(body)?;
        Ok(Self::Document { text, outcome })
    }
}

/// Print the run's one document, with the notices `console` holds, unless
/// the command printed it already.
///
/// # Arguments
///
/// * `reply` - What the command returned
/// * `console` - The run's console
///
/// # Returns
///
/// The command's result, for stderr and the exit status.
pub fn finish(reply: Result<Reply, Failure>, console: &mut Console<'_>) -> Result<(), Failure> {
    match reply {
        Ok(Reply::Document { text, outcome }) => {
            console.show(&text, true);
            outcome
        }
        Ok(Reply::Printed(outcome)) => outcome,
        Err(failure) => {
            show_failure(&failure, console);
            Err(failure)
        }
    }
}

/// The refusal of `--json` by a command that has no document yet.
/// Temporary: it goes away with its last caller.
///
/// # Arguments
///
/// * `command` - The command, without `apvm` (`cache`)
pub fn not_yet(command: &str) -> Failure {
    Failure::Usage(format!(
        "this 'apvm {command}' command has no --json output yet: run it without --json"
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::commands::inventory::Recorder;

    /// What [`finish`] prints for `reply` after a notice was told, and the
    /// result it returns.
    fn finished(reply: Result<Reply, Failure>) -> (String, Result<(), Failure>) {
        let mut recorder = Recorder::new();
        let result = recorder.run(None, |console| {
            console.note("kind", "told before");
            finish(reply, console)
        });
        (recorder.out, result)
    }

    /// A failure whose report a command prints itself.
    fn not_done() -> Failure {
        Failure::NotDone {
            message: "1 of 2 not done".into(),
            code: "skill_failed",
        }
    }

    #[test]
    fn a_document_is_printed_once_with_the_notices_whatever_its_outcome() {
        for failed in [false, true] {
            let outcome = if failed { Err(not_done()) } else { Ok(()) };
            let (out, result) = finished(Reply::document(&json!({"ok": !failed}), outcome));
            let document: Value = serde_json::from_str(&out).expect("one document");
            let notices = json!([{"kind": "kind", "message": "told before"}]);
            assert_eq!(
                document,
                json!({"schema": 1, "ok": !failed, "notices": notices})
            );
            assert_eq!(result.is_err(), failed);
        }
    }

    #[test]
    fn nothing_follows_what_the_command_printed() {
        // Not even for a failure that has no report of its own.
        for outcome in [Ok(()), Err(not_done()), Err(not_yet("x"))] {
            let failed = outcome.is_err();
            let (out, result) = finished(Ok(Reply::Printed(outcome)));
            assert_eq!(out, "");
            assert_eq!(result.is_err(), failed);
        }
    }

    #[test]
    fn a_failure_always_has_its_document() {
        // `NotDone` too: only `Printed` says that a report was printed.
        for (failure, code) in [
            (not_yet("cache"), "invalid_input"),
            (not_done(), "skill_failed"),
        ] {
            let message = failure.to_string();
            let (out, result) = finished(Err(failure));
            let document: Value = serde_json::from_str(&out).expect("one document");
            assert_eq!(document["error"]["code"], code);
            assert_eq!(document["error"]["message"], message);
            assert_eq!(document["notices"][0]["message"], "told before");
            assert!(result.is_err());
        }
    }
}

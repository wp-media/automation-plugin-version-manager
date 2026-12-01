//! Site events from Rust to a Node.js callback: the [`SiteReporter`] of
//! `SiteManager`'s methods, a [`ThreadsafeFunction`] as for build progress
//! ([`crate::progress`]).
//!
//! Each library [`SiteEvent`] becomes one flat [`JsSiteEvent`] (a `type`
//! plus the fields that type carries), queued on the event loop without
//! blocking the site work. The callback is best-effort: what it throws or
//! a promise it returns rejects with is discarded, and never fails a run.

use std::time::Duration;

use apvm_sites::progress::CommandEvent;
use apvm_sites::remote::Exit;
use apvm_sites::{SiteEvent, SiteOutcome, SiteReporter};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;

use crate::progress::discard_rejection;

/// Something that happened while `SiteManager` worked on sites.
///
/// `type` says which fields are set:
///
/// | `type` | fields |
/// |---|---|
/// | `run_started` | `sites` (ids, in report order) |
/// | `site_started` | `site` |
/// | `site_step` | `site`, `step` (`probing`, `reading plugins`, `checking variants`, …) |
/// | `site_retrying` | `site`, `code`, `attempt` (2 for the first retry), `attempts`, `delayMs` |
/// | `command` | `site`, `command` |
/// | `site_warning` | `site`, `message` |
/// | `site_finished` | `site`, `ok`, plus `code` and `message` when it failed |
/// | `run_finished` | `done`, `failed` |
///
/// Text from the sites (`message`, command output) is the sites' own:
/// escape it before showing it in a terminal.
///
/// # TypeScript
///
/// ```typescript
/// await manager.listPlugins({ allSites: true }, {}, (err, event) => {
///   if (err) return;
///   if (event.type === 'site_finished' && !event.ok) {
///     console.error(`${event.site}: ${event.code}`);
///   }
/// });
/// ```
#[napi(object)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JsSiteEvent {
    /// The event type (see the table above).
    #[napi(js_name = "type")]
    pub kind: String,
    /// The site ids of the run (`run_started`).
    pub sites: Option<Vec<String>>,
    /// The site id.
    pub site: Option<String>,
    /// What the site does now (`site_step`).
    pub step: Option<String>,
    /// The stable snake_case code (plan §4.5) of the failure retried
    /// (`site_retrying`) or that failed the site (`site_finished`).
    pub code: Option<String>,
    /// The attempt about to start (`site_retrying`).
    pub attempt: Option<u32>,
    /// The attempts the site may make in all (`site_retrying`).
    pub attempts: Option<u32>,
    /// The wait before the retry, in milliseconds (`site_retrying`).
    pub delay_ms: Option<f64>,
    /// The remote command that ran (`command`).
    pub command: Option<JsCommandEvent>,
    /// The warning (`site_warning`), or the failure (`site_finished`).
    pub message: Option<String>,
    /// Whether the site's work succeeded (`site_finished`).
    pub ok: Option<bool>,
    /// Sites whose work succeeded (`run_finished`).
    pub done: Option<u32>,
    /// Sites whose work failed (`run_finished`).
    pub failed: Option<u32>,
}

/// A remote command that ran on a site.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JsCommandEvent {
    /// What ran, for people (`wp plugin list`, `probe`).
    pub command: String,
    /// How it ended, for people (`exit status 0`, `timed out`).
    pub exit: String,
    /// The exit status, when the command returned one (a command's 255
    /// arrives as 254; a failed transport, a kill or a timeout has none).
    pub exit_code: Option<i32>,
    /// Its stdout, at most 4 KiB.
    pub stdout: String,
    /// Whether stdout was cut.
    pub stdout_truncated: bool,
    /// Its stderr, at most 4 KiB.
    pub stderr: String,
    /// Whether stderr was cut.
    pub stderr_truncated: bool,
    /// How long it took, in milliseconds.
    pub elapsed_ms: f64,
}

impl From<&CommandEvent> for JsCommandEvent {
    /// The JS form of a command event.
    fn from(event: &CommandEvent) -> Self {
        Self {
            command: event.command.clone(),
            exit: event.exit.to_string(),
            exit_code: match event.exit {
                Exit::Status(code) => Some(code),
                _ => None,
            },
            stdout: event.stdout.text.clone(),
            stdout_truncated: event.stdout.truncated,
            stderr: event.stderr.text.clone(),
            stderr_truncated: event.stderr.truncated,
            elapsed_ms: millis(event.elapsed),
        }
    }
}

/// A duration in (fractional) milliseconds.
///
/// # Arguments
///
/// * `duration` - The duration
fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// A count as a JS number (saturating; counts of sites never come close).
///
/// # Arguments
///
/// * `count` - The count
pub(crate) fn count(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// An event of `type` with every other field unset.
///
/// # Arguments
///
/// * `kind` - The event type
fn event(kind: &str) -> JsSiteEvent {
    JsSiteEvent {
        kind: kind.to_string(),
        ..JsSiteEvent::default()
    }
}

/// The JS form of a library event: `None` for an event this build does
/// not know (the library's events are `#[non_exhaustive]`).
///
/// # Arguments
///
/// * `library` - The library's event
pub(crate) fn js_event(library: &SiteEvent) -> Option<JsSiteEvent> {
    let site = |kind: &str, id: &str| JsSiteEvent {
        site: Some(id.to_string()),
        ..event(kind)
    };
    Some(match library {
        SiteEvent::RunStarted { sites } => JsSiteEvent {
            sites: Some(sites.clone()),
            ..event("run_started")
        },
        SiteEvent::SiteStarted { site: id } => site("site_started", id),
        SiteEvent::SiteStep { site: id, step } => JsSiteEvent {
            step: Some(step.clone()),
            ..site("site_step", id)
        },
        SiteEvent::SiteRetrying {
            site: id,
            code,
            attempt,
            attempts,
            delay,
        } => JsSiteEvent {
            code: Some(code.as_str().to_string()),
            attempt: Some(*attempt),
            attempts: Some(*attempts),
            delay_ms: Some(millis(*delay)),
            ..site("site_retrying", id)
        },
        SiteEvent::Command { site: id, command } => JsSiteEvent {
            command: Some(JsCommandEvent::from(command)),
            ..site("command", id)
        },
        SiteEvent::SiteWarning { site: id, message } => JsSiteEvent {
            message: Some(message.clone()),
            ..site("site_warning", id)
        },
        SiteEvent::SiteFinished { site: id, outcome } => {
            finished(site("site_finished", id), outcome)
        }
        SiteEvent::RunFinished { done, failed } => JsSiteEvent {
            done: Some(count(*done)),
            failed: Some(count(*failed)),
            ..event("run_finished")
        },
        _ => return None,
    })
}

/// A `site_finished` event with `outcome`'s fields.
///
/// # Arguments
///
/// * `base` - The event with its site
/// * `outcome` - How the site's work ended
fn finished(base: JsSiteEvent, outcome: &SiteOutcome) -> JsSiteEvent {
    match outcome {
        SiteOutcome::Failed { code, message } => JsSiteEvent {
            ok: Some(false),
            code: Some(code.as_str().to_string()),
            message: Some(message.clone()),
            ..base
        },
        // `Done`, and any outcome a later library adds that is not a
        // failure it names.
        _ => JsSiteEvent {
            ok: Some(outcome.is_done()),
            ..base
        },
    }
}

/// A [`SiteReporter`] that forwards events to a JavaScript callback.
pub struct JsSiteReporter {
    /// The callback, callable from any thread.
    callback: ThreadsafeFunction<JsSiteEvent>,
}

impl JsSiteReporter {
    /// A reporter calling `callback` with each event.
    ///
    /// # Arguments
    ///
    /// * `callback` - `(err, event) => void`
    pub fn new(callback: ThreadsafeFunction<JsSiteEvent>) -> Self {
        Self { callback }
    }
}

impl SiteReporter for JsSiteReporter {
    /// Queue the event on the event loop (non-blocking). A throwing
    /// callback, or one whose returned promise rejects, is ignored (see
    /// [`crate::progress::JsProgressReporter`] for why
    /// `call_with_return_value`).
    fn report(&self, event: &SiteEvent) {
        let Some(js) = js_event(event) else {
            return;
        };
        let _ = self.callback.call_with_return_value(
            Ok(js),
            ThreadsafeFunctionCallMode::NonBlocking,
            |outcome, env| {
                if let Ok(returned) = outcome {
                    discard_rejection(&returned, &env);
                }
                Ok(())
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use apvm_sites::Code;

    use super::*;

    #[test]
    fn run_events_carry_their_sites_and_counts() {
        let started = js_event(&SiteEvent::RunStarted {
            sites: vec!["a".into(), "b".into()],
        })
        .unwrap();
        assert_eq!(started.kind, "run_started");
        assert_eq!(started.sites, Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(started.site, None);
        let ended = js_event(&SiteEvent::RunFinished { done: 2, failed: 1 }).unwrap();
        assert_eq!(
            (ended.kind.as_str(), ended.done, ended.failed),
            ("run_finished", Some(2), Some(1))
        );
    }

    #[test]
    fn site_events_carry_their_own_fields_only() {
        let step = js_event(&SiteEvent::SiteStep {
            site: "a".into(),
            step: "probing".into(),
        })
        .unwrap();
        assert_eq!(
            step,
            JsSiteEvent {
                kind: "site_step".into(),
                site: Some("a".into()),
                step: Some("probing".into()),
                ..JsSiteEvent::default()
            }
        );
        let retry = js_event(&SiteEvent::SiteRetrying {
            site: "a".into(),
            code: Code::SshTimeout,
            attempt: 2,
            attempts: 3,
            delay: Duration::from_millis(1500),
        })
        .unwrap();
        assert_eq!(retry.code.as_deref(), Some("ssh_timeout"));
        assert_eq!((retry.attempt, retry.attempts), (Some(2), Some(3)));
        assert_eq!(retry.delay_ms, Some(1500.0));
        let warning = js_event(&SiteEvent::SiteWarning {
            site: "a".into(),
            message: "careful".into(),
        })
        .unwrap();
        assert_eq!(
            (warning.kind.as_str(), warning.message.as_deref()),
            ("site_warning", Some("careful"))
        );
        let started = js_event(&SiteEvent::SiteStarted { site: "a".into() }).unwrap();
        assert_eq!(
            (started.kind.as_str(), started.site.as_deref()),
            ("site_started", Some("a"))
        );
    }

    #[test]
    fn finished_sites_say_whether_they_failed_and_why() {
        let done = js_event(&SiteEvent::SiteFinished {
            site: "a".into(),
            outcome: SiteOutcome::Done,
        })
        .unwrap();
        assert_eq!((done.ok, done.code), (Some(true), None));
        let failed = js_event(&SiteEvent::SiteFinished {
            site: "b".into(),
            outcome: SiteOutcome::Failed {
                code: Code::SshUnreachable,
                message: "no route".into(),
            },
        })
        .unwrap();
        assert_eq!(failed.ok, Some(false));
        assert_eq!(failed.code.as_deref(), Some("ssh_unreachable"));
        assert_eq!(failed.message.as_deref(), Some("no route"));
    }

    #[test]
    fn commands_keep_their_exit_output_and_time() {
        let ran = CommandEvent::new(
            "wp plugin list",
            Exit::Status(254),
            b"[]",
            b"oops",
            Duration::from_millis(12),
        );
        let event = js_event(&SiteEvent::Command {
            site: "a".into(),
            command: ran,
        })
        .unwrap();
        let command = event.command.unwrap();
        assert_eq!(command.command, "wp plugin list");
        assert_eq!(command.exit, "exit status 254");
        assert_eq!(command.exit_code, Some(254));
        assert_eq!(
            (command.stdout.as_str(), command.stderr.as_str()),
            ("[]", "oops")
        );
        assert!(!command.stdout_truncated && !command.stderr_truncated);
        assert_eq!(command.elapsed_ms, 12.0);
        let long = vec![b'x'; 5000];
        let timed_out =
            CommandEvent::new("probe", Exit::TimedOut, &long, b"", Duration::from_secs(1));
        let command = JsCommandEvent::from(&timed_out);
        assert_eq!(command.exit_code, None);
        assert_eq!(command.exit, "timed out");
        assert!(command.stdout_truncated);
        assert_eq!(command.stdout.len(), 4096);
    }

    #[test]
    fn counts_saturate() {
        assert_eq!(count(3), 3);
        assert_eq!(count(usize::MAX), u32::MAX);
    }
}

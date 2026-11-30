//! Progress of work on many sites (plan §6.4, §8): the library emits
//! [`SiteEvent`]s, front ends decide what to do with them.
//!
//! - [`SiteReporter`]: receives every event, synchronously, in the task
//!   doing the work (return quickly; buffer for slow consumers).
//! - [`NullReporter`] drops them, [`ClosureReporter`] hands them to a
//!   closure (Node's callback, a test's recorder), [`Fanout`] passes each
//!   to several reporters in order (a terminal renderer and the run log).
//! - [`LogFileReporter`]: the run log, one private (`0600`) file per run in
//!   a directory the caller names (the CLI's `~/.apvm/logs/sites`), of
//!   which the newest [`LOG_RETENTION`] are kept.
//!
//! Events carry owned, already bounded data: a command's output is cut at
//! [`EVENT_OUTPUT_LIMIT`] bytes, so a reporter never holds megabytes.

mod log_file;
#[cfg(test)]
mod tests;

use std::time::Duration;

use crate::error::{Code, Error};
use crate::remote::Exit;

pub use log_file::{LOG_RETENTION, LogFileReporter};

/// The most bytes of a command's stdout, and of its stderr, an event
/// carries.
pub const EVENT_OUTPUT_LIMIT: usize = 4096;

/// Something that happened while working on sites.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SiteEvent {
    /// A run over these sites (ids, in the order their results come back)
    /// begins.
    RunStarted {
        /// The site ids.
        sites: Vec<String>,
    },
    /// Work on a site began (it got one of the run's slots).
    SiteStarted {
        /// The site id.
        site: String,
    },
    /// A site's work moved to a new step (`probing`, `reading plugins`).
    SiteStep {
        /// The site id.
        site: String,
        /// What it does now, for people.
        step: String,
    },
    /// A site's read failed on the way to the server and is tried again
    /// after `delay` (plan §6.1 item 8).
    SiteRetrying {
        /// The site id.
        site: String,
        /// The failure's code (`ssh_timeout`, …).
        code: Code,
        /// The attempt about to start (2 for the first retry).
        attempt: u32,
        /// How many attempts the site may make in all.
        attempts: u32,
        /// The wait before it.
        delay: Duration,
    },
    /// A remote command ran on a site (plan §6.4: command, exit code,
    /// capped output).
    Command {
        /// The site id.
        site: String,
        /// The command and what it returned.
        command: CommandEvent,
    },
    /// Something on a site worth telling, that does not fail it.
    SiteWarning {
        /// The site id.
        site: String,
        /// The warning, for people.
        message: String,
    },
    /// Work on a site ended.
    SiteFinished {
        /// The site id.
        site: String,
        /// How it ended.
        outcome: SiteOutcome,
    },
    /// The run ended: every site finished.
    RunFinished {
        /// Sites whose work succeeded.
        done: usize,
        /// Sites whose work failed.
        failed: usize,
    },
}

/// How a site's work ended, as events tell it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SiteOutcome {
    /// The work succeeded.
    Done,
    /// The work failed.
    Failed {
        /// The error's stable code.
        code: Code,
        /// The error's message.
        message: String,
    },
}

impl SiteOutcome {
    /// The outcome of a site's work that returned `result`.
    ///
    /// # Arguments
    ///
    /// * `result` - What the work returned
    pub fn of<T>(result: &Result<T, Error>) -> Self {
        match result {
            Ok(_) => Self::Done,
            Err(error) => Self::Failed {
                code: error.code(),
                message: error.to_string(),
            },
        }
    }

    /// Whether the work succeeded.
    pub fn is_done(&self) -> bool {
        matches!(self, Self::Done)
    }
}

/// A remote command that ran, as an event carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CommandEvent {
    /// What ran, for people (`wp plugin list`).
    pub command: String,
    /// How it ended: an exit status (a command's 255 arrives as 254), a
    /// transport failure, a kill or a timeout.
    pub exit: Exit,
    /// Its stdout, cut at [`EVENT_OUTPUT_LIMIT`].
    pub stdout: CappedText,
    /// Its stderr, cut at [`EVENT_OUTPUT_LIMIT`].
    pub stderr: CappedText,
    /// How long it took.
    pub elapsed: Duration,
}

impl CommandEvent {
    /// The event of a command that ran.
    ///
    /// # Arguments
    ///
    /// * `command` - What ran, for people
    /// * `exit` - How it ended
    /// * `stdout` - Its stdout, as captured
    /// * `stderr` - Its stderr, as captured
    /// * `elapsed` - How long it took
    pub fn new(
        command: impl Into<String>,
        exit: Exit,
        stdout: &[u8],
        stderr: &[u8],
        elapsed: Duration,
    ) -> Self {
        Self {
            command: command.into(),
            exit,
            stdout: CappedText::new(stdout),
            stderr: CappedText::new(stderr),
            elapsed,
        }
    }

    /// The same event, its stdout marked as cut by the transport too.
    ///
    /// # Arguments
    ///
    /// * `truncated` - Whether the transport cut stdout at its limit
    pub fn with_stdout_truncated(mut self, truncated: bool) -> Self {
        self.stdout.truncated |= truncated;
        self
    }
}

/// Text of at most [`EVENT_OUTPUT_LIMIT`] bytes once decoded (cut on a
/// character boundary), invalid UTF-8 replaced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CappedText {
    /// The text kept.
    pub text: String,
    /// Whether anything was cut, here or before (the transport's limit).
    pub truncated: bool,
}

impl CappedText {
    /// `bytes` as text of at most [`EVENT_OUTPUT_LIMIT`] bytes: cut before
    /// decoding, then again after it, since each invalid byte becomes a
    /// 3-byte replacement character.
    ///
    /// # Arguments
    ///
    /// * `bytes` - The output
    pub fn new(bytes: &[u8]) -> Self {
        let cut = bytes.len() > EVENT_OUTPUT_LIMIT;
        let kept = &bytes[..bytes.len().min(EVENT_OUTPUT_LIMIT)];
        let kept = if cut { without_split_char(kept) } else { kept };
        let mut text = String::from_utf8_lossy(kept).into_owned();
        let recut = cut_at_boundary(&mut text, EVENT_OUTPUT_LIMIT);
        Self {
            text,
            truncated: cut || recut,
        }
    }
}

/// Cut `text` to at most `limit` bytes, on a character boundary.
///
/// # Arguments
///
/// * `text` - The text
/// * `limit` - The most bytes kept
///
/// # Returns
///
/// Whether anything was cut.
fn cut_at_boundary(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

/// `bytes` without a UTF-8 character the end cuts in two (dropped rather
/// than shown as a replacement character).
///
/// # Arguments
///
/// * `bytes` - Output cut at a byte limit
fn without_split_char(bytes: &[u8]) -> &[u8] {
    // A UTF-8 character is at most 4 bytes: its start is within the last 3.
    let tail = bytes.len().saturating_sub(3);
    for (index, byte) in bytes.iter().enumerate().skip(tail).rev() {
        if byte & 0xC0 == 0x80 {
            continue; // a continuation byte
        }
        let width = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if index + width > bytes.len() {
            &bytes[..index]
        } else {
            bytes
        };
    }
    bytes
}

/// Receives the events of work on sites.
///
/// Called synchronously, in the task doing the work, possibly for several
/// sites at once from one task: return quickly, and use interior
/// mutability for state.
pub trait SiteReporter: Send + Sync {
    /// Called for each event.
    ///
    /// # Arguments
    ///
    /// * `event` - What happened
    fn report(&self, event: &SiteEvent);
}

/// A reporter that drops every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullReporter;

impl SiteReporter for NullReporter {
    #[inline]
    fn report(&self, _event: &SiteEvent) {}
}

/// A reporter that hands each event to a closure.
pub struct ClosureReporter<F>
where
    F: Fn(&SiteEvent) + Send + Sync,
{
    /// Called for each event.
    callback: F,
}

impl<F> ClosureReporter<F>
where
    F: Fn(&SiteEvent) + Send + Sync,
{
    /// A reporter calling `callback` for each event.
    ///
    /// # Arguments
    ///
    /// * `callback` - Called for each event
    pub fn new(callback: F) -> Self {
        Self { callback }
    }
}

impl<F> SiteReporter for ClosureReporter<F>
where
    F: Fn(&SiteEvent) + Send + Sync,
{
    fn report(&self, event: &SiteEvent) {
        (self.callback)(event);
    }
}

/// A reporter that passes each event to several reporters, in order.
#[derive(Default)]
pub struct Fanout<'a> {
    /// The reporters.
    reporters: Vec<&'a dyn SiteReporter>,
}

impl<'a> Fanout<'a> {
    /// A reporter passing each event to `reporters`, in order.
    ///
    /// # Arguments
    ///
    /// * `reporters` - The reporters
    pub fn new(reporters: Vec<&'a dyn SiteReporter>) -> Self {
        Self { reporters }
    }
}

impl SiteReporter for Fanout<'_> {
    fn report(&self, event: &SiteEvent) {
        for reporter in &self.reporters {
            reporter.report(event);
        }
    }
}

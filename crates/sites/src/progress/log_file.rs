//! The run log (plan §5.6, §6.4): one file per run, `<UTC start>-<operation>.log`
//! (`2026-10-09T10-22-31Z-install.log`), one timestamped line per event,
//! remote text escaped so the file is safe to `cat`.
//!
//! Files are `0600` from their creation and new directories `0700` (Unix),
//! since remote output can be sensitive; an existing path (a symbolic link
//! included) is never written through. After creating its file, a run
//! deletes the oldest run logs beyond [`LOG_RETENTION`]: only regular files
//! whose name has the run-log shape, so nothing else in the directory is
//! touched.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{CappedText, CommandEvent, SiteEvent, SiteOutcome, SiteReporter};
use crate::problem::printable;

#[cfg(test)]
mod tests;

/// How many run logs a directory keeps: the newest by the start time in
/// their name (then their same-second number), not by file mtime.
pub const LOG_RETENTION: usize = 50;

/// The most characters of an operation name (`install`, `list`).
const OPERATION_MAX: usize = 32;

/// Names tried for one run before giving up (several runs started in the
/// same second get `-2`, `-3`, …).
const NAME_ATTEMPTS: u32 = 100;

/// The length of a name's time stamp (`2026-10-09T10-22-31Z`).
const STAMP_LEN: usize = 20;

/// Writes the events of a run into its own log file.
#[derive(Debug)]
pub struct LogFileReporter {
    /// The run's log file.
    path: PathBuf,
    /// The open file, and the first write failure.
    state: Mutex<LogState>,
    /// Where line time stamps come from.
    clock: fn() -> SystemTime,
}

/// The mutable part of a [`LogFileReporter`].
#[derive(Debug)]
struct LogState {
    /// The file, `None` once a write failed (nothing more is written).
    file: Option<File>,
    /// The first write failure.
    error: Option<io::Error>,
}

impl LogFileReporter {
    /// Start a run log in `dir` (created `0700` when missing), named after
    /// the current UTC time and `operation`, and delete the oldest run logs
    /// beyond [`LOG_RETENTION`] (best effort: a log that cannot be listed
    /// or deleted stays).
    ///
    /// # Arguments
    ///
    /// * `dir` - The log directory (the CLI's `~/.apvm/logs/sites`)
    /// * `operation` - What the run does: 1 to 32 of `a-z`, `0-9`, `-`, not
    ///   ending in `-<digits>` (that would read as a same-second suffix)
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] for another operation name; the
    /// error creating the directory or the file.
    pub fn create(dir: &Path, operation: &str) -> io::Result<Self> {
        Self::create_at(dir, operation, SystemTime::now(), SystemTime::now)
    }

    /// [`Self::create`] at `start`, with line time stamps from `clock`.
    ///
    /// # Arguments
    ///
    /// * `dir` - The log directory
    /// * `operation` - What the run does
    /// * `start` - The run's start, for the file name
    /// * `clock` - The time of each line
    ///
    /// # Errors
    ///
    /// As [`Self::create`].
    pub(crate) fn create_at(
        dir: &Path,
        operation: &str,
        start: SystemTime,
        clock: fn() -> SystemTime,
    ) -> io::Result<Self> {
        check_operation(operation)?;
        private_dir(dir)?;
        let (path, file) = create_log(dir, &file_stem(start, operation))?;
        prune(dir, LOG_RETENTION, &path);
        Ok(Self {
            path,
            state: Mutex::new(LogState {
                file: Some(file),
                error: None,
            }),
            clock,
        })
    }

    /// The run's log file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write a line of the caller's own (what a run works with, such as
    /// the packages an install uploads), time-stamped like the events and
    /// escaped ([`printable`]), so a control character cannot forge
    /// another line.
    ///
    /// # Arguments
    ///
    /// * `line` - The text, without a time stamp or line end
    pub fn note(&self, line: &str) {
        self.write(&[printable(line)]);
    }

    /// End the run log.
    ///
    /// # Returns
    ///
    /// The log file's path.
    ///
    /// # Errors
    ///
    /// The first failure writing an event (the events after it were not
    /// written), or the failure syncing the file.
    pub fn finish(self) -> io::Result<PathBuf> {
        let state = self
            .state
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(error) = state.error {
            return Err(error);
        }
        if let Some(file) = state.file {
            file.sync_all()?;
        }
        Ok(self.path)
    }

    /// Append `lines`, each with `at`'s time stamp, as one write.
    ///
    /// # Arguments
    ///
    /// * `lines` - The lines, without time stamps or line ends
    fn write(&self, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let stamp = line_stamp((self.clock)());
        let text: String = lines
            .iter()
            .map(|line| format!("{stamp} {line}\n"))
            .collect();
        // A panic while holding the lock cannot leave a half-built state.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(file) = state.file.as_mut() else {
            return;
        };
        if let Err(error) = file.write_all(text.as_bytes()) {
            state.file = None;
            state.error = Some(error);
        }
    }
}

impl SiteReporter for LogFileReporter {
    fn report(&self, event: &SiteEvent) {
        self.write(&describe(event));
    }
}

/// Refuse an operation name that is not 1 to [`OPERATION_MAX`] of `a-z`,
/// `0-9` and `-`.
///
/// # Arguments
///
/// * `operation` - The name
///
/// # Errors
///
/// [`io::ErrorKind::InvalidInput`] naming the rule.
fn check_operation(operation: &str) -> io::Result<()> {
    let valid = (1..=OPERATION_MAX).contains(&operation.len())
        && operation
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && split_attempt(operation).1.is_none();
    if valid {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "run log operation {}: must be 1 to {OPERATION_MAX} of a-z, 0-9 and '-', not \
             ending in '-<digits>'",
            crate::problem::quoted(operation)
        ),
    ))
}

/// Create `dir` and its missing parents (`0700` on Unix; existing ones are
/// left as they are), then check that `dir` keeps the logs private
/// ([`check_dir`]).
///
/// # Arguments
///
/// * `dir` - The directory
///
/// # Errors
///
/// The error creating one; [`io::ErrorKind::PermissionDenied`] for a
/// directory others control.
fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    check_dir(dir)
}

/// Refuse a log directory (links followed) that is not this user's, or
/// that its group or others may write without the sticky bit: they could
/// replace or read the logs (the SSH control directory's rule for its
/// ancestors, plus ownership).
///
/// # Arguments
///
/// * `dir` - The existing log directory
///
/// # Errors
///
/// [`io::ErrorKind::PermissionDenied`] saying why; the error reading it.
#[cfg(unix)]
fn check_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(dir)?;
    let me = rustix::process::geteuid().as_raw();
    log_dir_rule(metadata.uid(), metadata.mode(), me).map_err(|why| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "run log directory {}: {why}",
                crate::problem::quoted_path(&dir.to_string_lossy())
            ),
        )
    })
}

/// No ownership check outside Unix: directories there follow their
/// parent's access rules.
///
/// # Arguments
///
/// * `_dir` - The existing log directory
#[cfg(not(unix))]
fn check_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Whether a log directory with this owner and mode is safe for user
/// `me`: `me`'s, and not writable by its group or others unless sticky.
///
/// # Arguments
///
/// * `owner` - Its owner
/// * `mode` - Its mode bits
/// * `me` - This process's effective user
///
/// # Errors
///
/// Why not, as a clause after the directory.
#[cfg(unix)]
fn log_dir_rule(owner: u32, mode: u32, me: u32) -> Result<(), String> {
    if owner != me {
        return Err(format!("belongs to user {owner}, not to this user ({me})"));
    }
    crate::remote::shared_dir_rule(owner, mode, me)
}

/// Create the run's file: `<stem>.log`, or `<stem>-<n>.log` when a run that
/// started in the same second took the name.
///
/// # Arguments
///
/// * `dir` - The log directory
/// * `stem` - `<stamp>-<operation>`
///
/// # Errors
///
/// The error creating the file; [`io::ErrorKind::AlreadyExists`] when
/// every name tried is taken.
fn create_log(dir: &Path, stem: &str) -> io::Result<(PathBuf, File)> {
    let mut last = None;
    for attempt in 1..=NAME_ATTEMPTS {
        let name = match attempt {
            1 => format!("{stem}.log"),
            n => format!("{stem}-{n}.log"),
        };
        let path = dir.join(name);
        match create_private(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)))
}

/// Create a new file, failing if anything (a symbolic link included) is
/// already at `path`; `0600` on Unix from its creation.
///
/// # Arguments
///
/// * `path` - The file
fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Delete the oldest run logs in `dir` beyond `keep` (by [`LogRank`]),
/// never `current`. Best effort: what cannot be listed or
/// deleted stays.
///
/// # Arguments
///
/// * `dir` - The log directory
/// * `keep` - How many run logs to keep, `current` included
/// * `current` - The log of the run that prunes
fn prune(dir: &Path, keep: usize, current: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<(LogRank, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let rank = LogRank::of(entry.file_name().to_str()?)?;
            Some((rank, entry.path()))
        })
        .collect();
    // Newest first.
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    let keep_others = keep.saturating_sub(1);
    let old = logs
        .into_iter()
        .map(|(_, path)| path)
        .filter(|path| path != current)
        .skip(keep_others);
    for path in old {
        // Best effort: a log someone else removed, or one we may not
        // delete, is left to the next run.
        let _ = fs::remove_file(path);
    }
}

/// A run log's age, read from its name, ordered oldest first: its start
/// second, then its same-second number (`-2`, `-3`, …; none is 1, so
/// `-10` follows `-2`), then its operation. Plain name order gets the
/// second wrong (`-2.log` sorts before `.log`, `-10` before `-2`). The
/// name, not the file's mtime, is the source: mtime is the run's last
/// write (not its start) and changes when a log is copied or edited.
/// Runs of different operations in one second have no recorded order;
/// they rank by operation, so the order is total and stable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LogRank {
    /// The UTC start, `YYYY-MM-DDTHH-MM-SSZ` (fixed width: sorts as time).
    stamp: String,
    /// The same-second number, 1 for the first run.
    attempt: u32,
    /// The operation.
    operation: String,
}

impl LogRank {
    /// The rank of the run log named `name`; `None` for another name.
    ///
    /// # Arguments
    ///
    /// * `name` - A file name
    fn of(name: &str) -> Option<Self> {
        if !is_log_name(name) {
            return None;
        }
        // `is_log_name` checked the shape: `<stamp>-<rest>.log`, ASCII.
        let rest = name.get(STAMP_LEN + 1..name.len() - ".log".len())?;
        let (operation, attempt) = split_attempt(rest);
        Some(Self {
            stamp: name.get(..STAMP_LEN)?.to_string(),
            attempt: attempt.unwrap_or(1),
            operation: operation.to_string(),
        })
    }
}

/// `<operation>-<n>` split into the operation and `n`; `(text, None)` when
/// `text` does not end in `-<digits>` (or the number overflows).
///
/// # Arguments
///
/// * `text` - A name's part after its stamp, without `.log`
fn split_attempt(text: &str) -> (&str, Option<u32>) {
    match text.rsplit_once('-') {
        Some((operation, digits))
            if !operation.is_empty()
                && !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            match digits.parse() {
                Ok(attempt) => (operation, Some(attempt)),
                Err(_) => (text, None),
            }
        }
        _ => (text, None),
    }
}

/// Whether `name` is a run log's: `YYYY-MM-DDTHH-MM-SSZ-<operation>.log`,
/// the operation's characters `a-z`, `0-9`, `-`.
///
/// # Arguments
///
/// * `name` - A file name
fn is_log_name(name: &str) -> bool {
    let Some(rest) = name.strip_suffix(".log") else {
        return false;
    };
    let (Some(stamp), Some(operation)) = (rest.get(..STAMP_LEN), rest.get(STAMP_LEN..)) else {
        return false;
    };
    let stamp_ok = stamp.bytes().enumerate().all(|(index, byte)| match index {
        4 | 7 | 13 | 16 => byte == b'-',
        10 => byte == b'T',
        19 => byte == b'Z',
        _ => byte.is_ascii_digit(),
    });
    let operation = operation.strip_prefix('-').unwrap_or_default();
    stamp_ok
        && !operation.is_empty()
        && operation
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// `<stamp>-<operation>`: the file name of a run started at `start`,
/// without its extension (`2026-10-09T10-22-31Z-install`).
///
/// # Arguments
///
/// * `start` - The run's start
/// * `operation` - What the run does (checked)
fn file_stem(start: SystemTime, operation: &str) -> String {
    let utc = Utc::of(start);
    format!(
        "{:04}-{:02}-{:02}T{:02}-{:02}-{:02}Z-{operation}",
        utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
    )
}

/// A line's time stamp: RFC 3339 UTC with milliseconds
/// (`2026-10-09T10:22:31.123Z`).
///
/// # Arguments
///
/// * `at` - The time
fn line_stamp(at: SystemTime) -> String {
    let utc = Utc::of(at);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second, utc.millis
    )
}

/// A time as UTC calendar fields.
#[derive(Debug, PartialEq, Eq)]
struct Utc {
    /// The year (1970 or later).
    year: i64,
    /// The month, 1–12.
    month: u32,
    /// The day of the month, 1–31.
    day: u32,
    /// The hour, 0–23.
    hour: u64,
    /// The minute, 0–59.
    minute: u64,
    /// The second, 0–59.
    second: u64,
    /// The millisecond, 0–999.
    millis: u32,
}

impl Utc {
    /// `at` in UTC (a time before 1970 reads as 1970-01-01T00:00:00Z).
    ///
    /// # Arguments
    ///
    /// * `at` - The time
    fn of(at: SystemTime) -> Self {
        let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = since.as_secs();
        let (year, month, day) = civil(i64::try_from(secs / 86_400).unwrap_or(i64::MAX));
        let of_day = secs % 86_400;
        Self {
            year,
            month,
            day,
            hour: of_day / 3600,
            minute: of_day % 3600 / 60,
            second: of_day % 60,
            millis: since.subsec_millis(),
        }
    }
}

/// The proleptic Gregorian date `days` days after 1970-01-01 (Howard
/// Hinnant's `civil_from_days`, valid for the whole `i64` day range used
/// here).
///
/// # Arguments
///
/// * `days` - Days since 1970-01-01 (not negative)
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    // Both are in range by construction (1–31, 1–12).
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// The log lines of `event`, without time stamps: `<site>: <what>`, or
/// `pass: <what>` for a run's start and end. An operation runs one or more
/// passes over its sites (probe and plan, then apply), so `pass:`, never
/// `run:`, keeps a planning pass's `1 done` from reading as the whole run's
/// before a `failed: …` note. Every remote or caller text is escaped
/// ([`printable`]).
///
/// # Arguments
///
/// * `event` - The event
pub(super) fn describe(event: &SiteEvent) -> Vec<String> {
    match event {
        SiteEvent::RunStarted { sites } => vec![format!(
            "pass: {} site(s): {}",
            sites.len(),
            printable(&sites.join(", "))
        )],
        SiteEvent::SiteStarted { site } => vec![format!("{}: started", printable(site))],
        SiteEvent::SiteStep { site, step } => {
            vec![format!("{}: {}", printable(site), printable(step))]
        }
        SiteEvent::SiteRetrying {
            site,
            code,
            attempt,
            attempts,
            delay,
        } => vec![format!(
            "{}: {code}; attempt {attempt} of {attempts} in {} ms",
            printable(site),
            delay.as_millis()
        )],
        SiteEvent::Command { site, command } => describe_command(&printable(site), command),
        SiteEvent::SiteWarning { site, message } => vec![format!(
            "{}: warning: {}",
            printable(site),
            printable(message)
        )],
        SiteEvent::SiteFinished { site, outcome } => vec![match outcome {
            SiteOutcome::Done => format!("{}: done", printable(site)),
            SiteOutcome::Failed { code, message } => {
                format!(
                    "{}: failed ({code}): {}",
                    printable(site),
                    printable(message)
                )
            }
        }],
        SiteEvent::RunFinished { done, failed } => {
            vec![format!("pass: {done} done, {failed} failed")]
        }
    }
}

/// The log lines of a command: what ran, its exit status, then its
/// output line by line.
///
/// # Arguments
///
/// * `site` - The site id, escaped
/// * `command` - The command
fn describe_command(site: &str, command: &CommandEvent) -> Vec<String> {
    let mut lines = vec![
        format!("{site}: $ {}", printable(&command.command)),
        format!(
            "{site}: {}, after {} ms",
            command.exit,
            command.elapsed.as_millis()
        ),
    ];
    lines.extend(output_lines(site, "stdout", &command.stdout));
    lines.extend(output_lines(site, "stderr", &command.stderr));
    lines
}

/// `<site>: <stream>| <line>` for each line of `output`, then a note when
/// it was cut.
///
/// # Arguments
///
/// * `site` - The site id, escaped
/// * `stream` - `stdout` or `stderr`
/// * `output` - The output
fn output_lines(site: &str, stream: &str, output: &CappedText) -> Vec<String> {
    let mut lines: Vec<String> = output
        .text
        .lines()
        .map(|line| format!("{site}: {stream}| {}", printable(line)))
        .collect();
    if output.truncated {
        lines.push(format!("{site}: {stream} cut"));
    }
    lines
}

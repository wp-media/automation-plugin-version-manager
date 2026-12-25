//! How a `wp run` report is shown (plan §6.12): one site's output passed
//! through raw, the blocks of several sites (every byte from a site
//! escaped, [`printable`] line by line), the warnings, and the `--json`
//! document (text kept raw: JSON escapes it; bytes that are not UTF-8
//! become U+FFFD).
//!
//! ```text
//! blocks:  ── <site> · exit <n>[ · as <user>]     (or `· not run`)
//!            | <stdout line>
//!            ! <stderr line>
//!            ✗ <code>: <message>  /  diagnose: …  (not run)
//!            warn: <site warning>
//!          warn: <batch warning>
//!          <n> exited 0, <n> exited non-zero, <n> not run. Log: <path>
//! json:    {schema, operation: "run", command: [arg], classification, ok, exit,
//!           sites: [{site, exit, ok, stdout, stderr, truncated, elapsed_ms,
//!           wp_user, error: {code, message}|null, warnings: [{kind, message}]}],
//!           warnings: [{kind, message}], log}
//! aborted: {schema, operation: "run", aborted: true, ok: true}
//! ```

use std::path::Path;

use apvm_sites::ops::model::PlanWarning;
use apvm_sites::ops::report::{SiteError, SiteWarning};
use apvm_sites::ops::run::{RunOutput, RunReport, RunWarning, SiteRunReport};
use apvm_sites::{TargetWarning, printable};
use serde::Serialize;

use super::Raw;
use crate::commands::inventory::{Console, Failure, count, json_document};
use crate::commands::remote::check::WpUserSummary;
use crate::commands::remote::render::resolved_wp_user_text;
use crate::commands::wp::lifecycle::words;
use crate::commands::wp::list::{code_diagnosis, diagnose_line};

/// The `--json` operation name.
const OPERATION: &str = "run";

// ─────────────────────────────────────────────────────────────────────────────
// Words
// ─────────────────────────────────────────────────────────────────────────────

/// A site's `wp run` warning in words (escaped), and its `--json` kind:
/// `wp_user_missing`, `timeout_clamped`, or the site lock's
/// ([`words::site_warning`]).
///
/// # Arguments
///
/// * `warning` - The warning
pub fn run_warning(warning: &RunWarning) -> (&'static str, String) {
    match warning {
        RunWarning::NoWpUser => ("wp_user_missing", warning.to_string()),
        RunWarning::TimeoutClamped { .. } => ("timeout_clamped", warning.to_string()),
        RunWarning::Lock(lock) => {
            let (kind, message) = words::site_warning(&SiteWarning::Lock(lock.clone()));
            (kind, printable(&message))
        }
        // A warning this build does not know (the library grows them).
        _ => ("other", printable(&warning.to_string())),
    }
}

/// Whether a selection warning waits for the run's report: a
/// same-install one, which the probes' `same_install` may repeat
/// ([`notes`]).
///
/// # Arguments
///
/// * `warning` - A selection warning
pub fn deferred(warning: &TargetWarning) -> bool {
    matches!(warning, TargetWarning::SameWordPress { .. })
}

/// Every warning about the run as a whole, as `(kind, message)`: the
/// selection's (`targets`), except a same-install one whose sites a
/// probes' `same_install` names already, then the probes' ([`batch_warning`]).
///
/// # Arguments
///
/// * `targets` - What to know about the selection of sites
/// * `report` - What happened
fn notes(targets: &[TargetWarning], report: &RunReport) -> Vec<(&'static str, String)> {
    let mut all: Vec<(&'static str, String)> = targets
        .iter()
        .filter(|warning| !covered(warning, &report.batch_warnings))
        .map(|warning| ("targets", warning.to_string()))
        .collect();
    all.extend(report.batch_warnings.iter().map(batch_warning));
    all
}

/// Whether a same-install selection warning's sites are all in one of the
/// probes' `same_install` warnings.
///
/// # Arguments
///
/// * `warning` - A selection warning
/// * `batch` - The probes' warnings
fn covered(warning: &TargetWarning, batch: &[PlanWarning]) -> bool {
    let TargetWarning::SameWordPress { sites, .. } = warning else {
        return false;
    };
    batch.iter().any(|plan| match plan {
        PlanWarning::SameInstall { sites: install, .. } => {
            sites.iter().all(|site| install.contains(site))
        }
        _ => false,
    })
}

/// A probes' warning in a run's words, and its `--json` kind:
/// `same_install` says the command runs on those sites one after the
/// other; others as [`words::warning`] words them.
///
/// # Arguments
///
/// * `warning` - The warning
pub fn batch_warning(warning: &PlanWarning) -> (&'static str, String) {
    match warning {
        PlanWarning::SameInstall { sites, plugins_dir } => (
            "same_install",
            format!(
                "{} are one WordPress install ({}): they share its site lock, so the command \
                 runs on them one after the other, once per site",
                sites.join(", "),
                printable(plugins_dir)
            ),
        ),
        other => words::warning(other),
    }
}

/// `<site>: <code>: <message>` (escaped) and where to look next, for a
/// site whose command did not run.
///
/// # Arguments
///
/// * `site` - The site id
/// * `error` - Why
/// * `log` - The run log, if one was written whole
pub fn site_failure(site: &str, error: &SiteError, log: Option<&Path>) -> String {
    let mut text = format!("{site}: {}: {}", error.code, printable(&error.message));
    if let Some(diagnosis) = code_diagnosis(site, error.code, true, log) {
        text.push_str(&format!("\n  {}", diagnose_line(&diagnosis)));
    }
    text
}

/// Where to look next for each site whose command did not run, as
/// [`site_failure`] shows it.
///
/// # Arguments
///
/// * `report` - What happened
/// * `log` - The run log, if one was written whole
pub fn diagnoses(report: &RunReport, log: Option<&Path>) -> impl Iterator<Item = Option<String>> {
    report.sites.iter().filter_map(move |site| {
        let error = site.result.as_ref().err()?;
        Some(code_diagnosis(&site.site, error.code, true, log))
    })
}

/// `bytes` as escaped lines: decoded (invalid UTF-8 as U+FFFD), one final
/// newline dropped, split on `\n`, each line [`printable`] (a `\r` or an
/// escape sequence cannot redraw the terminal) except its tabs, kept for
/// WP-CLI's tab-separated tables. No lines when empty.
///
/// # Arguments
///
/// * `bytes` - A stream's bytes
pub fn escaped_lines(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    text.split('\n')
        .map(|line| {
            line.split('\t')
                .map(printable)
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// One site
// ─────────────────────────────────────────────────────────────────────────────

/// One site's output, passed through: WP-CLI's stdout and stderr raw,
/// then the warnings on stderr (a cut stream, the site's and the batch's).
/// A command that did not run prints nothing here: its failure is the
/// error line.
///
/// # Arguments
///
/// * `report` - What happened (one site)
/// * `console` - Where the warnings go
/// * `raw` - Where WP-CLI's output goes
pub fn pass_through(report: &RunReport, console: &mut Console<'_>, raw: &mut Raw<'_>) {
    for site in &report.sites {
        if let Ok(output) = &site.result {
            (raw.out)(&output.stdout);
            (raw.err)(&output.stderr);
            for stream in cut_streams(output) {
                console.warn(&format!(
                    "{}: {stream} was cut at the transport's limit",
                    site.site
                ));
            }
        }
        for warning in &site.warnings {
            console.warn(&format!("{}: {}", site.site, run_warning(warning).1));
        }
    }
    for (_, warning) in notes(&[], report) {
        console.warn(&warning);
    }
}

/// The streams of `output` cut at the transport's limit.
///
/// # Arguments
///
/// * `output` - What the command printed
fn cut_streams(output: &RunOutput) -> impl Iterator<Item = &'static str> {
    [
        ("stdout", output.stdout_truncated),
        ("stderr", output.stderr_truncated),
    ]
    .into_iter()
    .filter_map(|(name, cut)| cut.then_some(name))
}

// ─────────────────────────────────────────────────────────────────────────────
// Several sites
// ─────────────────────────────────────────────────────────────────────────────

/// The text report of several sites: one block per site in target order,
/// the run's warnings ([`notes`]), the summary.
///
/// # Arguments
///
/// * `report` - What happened
/// * `deferred` - The selection warnings not shown before the run
///   ([`deferred`])
/// * `log` - The run log, if one was written whole
pub fn blocks_text(report: &RunReport, deferred: &[TargetWarning], log: Option<&Path>) -> String {
    let mut text: String = report
        .sites
        .iter()
        .map(|site| site_block(site, log))
        .collect();
    for (_, warning) in notes(deferred, report) {
        text.push_str(&format!("warn: {warning}\n"));
    }
    text.push_str(&summary(report));
    if let Some(log) = log {
        text.push_str(&format!(" Log: {}", printable(&log.display().to_string())));
    }
    text.push('\n');
    text
}

/// A site's block: its header, then its stdout (`  | `) and stderr
/// (`  ! `) lines, or why it did not run; then its warnings.
///
/// # Arguments
///
/// * `site` - The site's run
/// * `log` - The run log, if one was written whole
fn site_block(site: &SiteRunReport, log: Option<&Path>) -> String {
    let mut text = format!("{}\n", header(site));
    match &site.result {
        Ok(output) => {
            for line in escaped_lines(&output.stdout) {
                text.push_str(&format!("  | {line}\n"));
            }
            for line in escaped_lines(&output.stderr) {
                text.push_str(&format!("  ! {line}\n"));
            }
            for stream in cut_streams(output) {
                text.push_str(&format!("  … {stream} was cut at the transport's limit\n"));
            }
        }
        Err(error) => {
            for (index, line) in site_failure(&site.site, error, log).lines().enumerate() {
                let line = if index == 0 {
                    // The header names the site already.
                    format!(
                        "✗ {}",
                        line.strip_prefix(&format!("{}: ", site.site))
                            .unwrap_or(line)
                    )
                } else {
                    line.to_string()
                };
                text.push_str(&format!("  {line}\n"));
            }
        }
    }
    for warning in &site.warnings {
        text.push_str(&format!("  warn: {}\n", run_warning(warning).1));
    }
    text
}

/// `── shop · exit 0 · as admin (#1, picked)`, or `── shop · not run`.
///
/// # Arguments
///
/// * `site` - The site's run
fn header(site: &SiteRunReport) -> String {
    let status = match &site.result {
        Ok(output) => format!("exit {}", output.exit_code),
        Err(_) => "not run".to_string(),
    };
    let user = site
        .wp_user
        .as_ref()
        .map(|user| {
            let summary = WpUserSummary::of(user);
            format!(" · as {}", printable(&resolved_wp_user_text(&summary)))
        })
        .unwrap_or_default();
    format!("── {} · {status}{user}", site.site)
}

/// `2 exited 0, 1 exited non-zero, 1 not run.` (zero tallies left out;
/// `No site ran.` for none).
///
/// # Arguments
///
/// * `report` - What happened
fn summary(report: &RunReport) -> String {
    let tallies = tallies(report);
    let parts: Vec<String> = [
        (tallies.zero, "exited 0"),
        (tallies.non_zero, "exited non-zero"),
        (tallies.not_run, "not run"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    if parts.is_empty() {
        return "No site ran.".into();
    }
    format!("{}.", parts.join(", "))
}

/// How the sites ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Tallies {
    /// Ran and exited 0.
    zero: usize,
    /// Ran and exited non-zero.
    non_zero: usize,
    /// Did not run (or its end was not seen).
    not_run: usize,
}

/// Count how the sites of `report` ended.
///
/// # Arguments
///
/// * `report` - What happened
fn tallies(report: &RunReport) -> Tallies {
    report
        .sites
        .iter()
        .fold(Tallies::default(), |mut tallies, site| {
            match &site.result {
                Ok(output) if output.exit_code == 0 => tallies.zero += 1,
                Ok(_) => tallies.non_zero += 1,
                Err(_) => tallies.not_run += 1,
            }
            tallies
        })
}

/// The failure message of a run on several sites that did not exit 0
/// everywhere: `1 of 3 sites exited non-zero; 1 of 3 sites not run`.
///
/// # Arguments
///
/// * `report` - What happened
pub fn not_ok_summary(report: &RunReport) -> String {
    let tallies = tallies(report);
    let total = count(report.sites.len(), "site");
    let mut parts = Vec::new();
    if tallies.non_zero > 0 {
        parts.push(format!("{} of {total} exited non-zero", tallies.non_zero));
    }
    if tallies.not_run > 0 {
        parts.push(format!("{} of {total} not run", tallies.not_run));
    }
    parts.join("; ")
}

// ─────────────────────────────────────────────────────────────────────────────
// JSON
// ─────────────────────────────────────────────────────────────────────────────

/// The `--json` document of a run.
///
/// # Arguments
///
/// * `report` - What happened
/// * `args` - WP-CLI's arguments, as given
/// * `warnings` - What to know about the selection of sites
/// * `log` - The run log, if one was written whole
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn run_json(
    report: &RunReport,
    args: &[String],
    warnings: &[TargetWarning],
    log: Option<&Path>,
) -> Result<String, Failure> {
    json_document(&RunJson {
        operation: OPERATION,
        command: args,
        classification: report.classification.as_str(),
        ok: report.ok(),
        exit: report.exit_code(),
        sites: report.sites.iter().map(site_json).collect(),
        warnings: notes(warnings, report).into_iter().map(note).collect(),
        log: log.map(|path| path.display().to_string()),
    })
}

/// A declined confirmation's document: nothing ran (exit 0).
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn aborted_json() -> Result<String, Failure> {
    json_document(&AbortedJson {
        operation: OPERATION,
        aborted: true,
        ok: true,
    })
}

/// A site's object.
///
/// # Arguments
///
/// * `site` - The site's run
fn site_json(site: &SiteRunReport) -> SiteJson<'_> {
    let output = site.result.as_ref().ok();
    SiteJson {
        site: &site.site,
        exit: site.exit_code(),
        ok: site.ok(),
        stdout: output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned()),
        stderr: output.map(|output| String::from_utf8_lossy(&output.stderr).into_owned()),
        truncated: output.is_some_and(|output| output.stdout_truncated || output.stderr_truncated),
        elapsed_ms: output
            .map(|output| u64::try_from(output.elapsed.as_millis()).unwrap_or(u64::MAX)),
        wp_user: site.wp_user.as_ref().map(WpUserSummary::of),
        error: site.result.as_ref().err().map(|error| ErrorJson {
            code: error.code.as_str(),
            message: &error.message,
        }),
        warnings: site.warnings.iter().map(|w| note(run_warning(w))).collect(),
    }
}

/// A `(kind, message)` pair as a note.
///
/// # Arguments
///
/// * `pair` - The kind and the words
fn note((kind, message): (&'static str, String)) -> NoteJson {
    NoteJson { kind, message }
}

/// The run's document body.
#[derive(Serialize)]
struct RunJson<'a> {
    /// Always `run`.
    operation: &'static str,
    /// WP-CLI's arguments, as given.
    command: &'a [String],
    /// `read-only` or `may-write`.
    classification: &'static str,
    /// Whether every site ran the command and it exited 0.
    ok: bool,
    /// The exit code apvm returns (plan §5.5).
    exit: i32,
    /// Each site, in target order.
    sites: Vec<SiteJson<'a>>,
    /// The selection's and the probes' warnings.
    warnings: Vec<NoteJson>,
    /// The run log, if one was written whole.
    log: Option<String>,
}

/// A site's run.
#[derive(Serialize)]
struct SiteJson<'a> {
    /// The site id.
    site: &'a str,
    /// WP-CLI's status, or 255 when it did not run.
    exit: i32,
    /// Whether it ran and exited 0.
    ok: bool,
    /// Its stdout (`null` when it did not run).
    stdout: Option<String>,
    /// Its stderr (`null` when it did not run).
    stderr: Option<String>,
    /// Whether stdout or stderr was cut at the transport's limit.
    truncated: bool,
    /// How long the call took (`null` when it did not run).
    elapsed_ms: Option<u64>,
    /// The WordPress user apvm passed, if any.
    wp_user: Option<WpUserSummary>,
    /// Why it did not run.
    error: Option<ErrorJson<'a>>,
    /// The site's warnings.
    warnings: Vec<NoteJson>,
}

/// Why a site did not run the command.
#[derive(Serialize)]
struct ErrorJson<'a> {
    /// The stable code.
    code: &'static str,
    /// The message.
    message: &'a str,
}

/// A warning.
#[derive(Serialize)]
struct NoteJson {
    /// Its stable kind.
    kind: &'static str,
    /// In words.
    message: String,
}

/// A declined confirmation's body.
#[derive(Serialize)]
struct AbortedJson {
    /// Always `run`.
    operation: &'static str,
    /// Always true.
    aborted: bool,
    /// Always true: nothing failed.
    ok: bool,
}

#[cfg(test)]
pub(crate) mod tests;

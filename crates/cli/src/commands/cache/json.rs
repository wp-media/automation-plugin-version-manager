//! The `--json` answers of `apvm cache`.
//!
//! The documents are views built here from the core's reports, so
//! `apvm-storage` knows nothing of JSON. Each view names every field of its
//! report: one added there does not compile until it is dealt with here.
//! Sizes are bytes and times RFC 3339. Without a cache the report is `null`.
//!
//! stderr has the diagnostics of the text output. Advice printed there or on
//! stdout that no field holds becomes a [`HINT`]; the remedy of an error
//! stays in its message.

use std::path::Path;

use serde::Serialize;

use apvm_core::Error;
use apvm_core::maintenance::{
    CacheMaintenance, CleanReport, GcReport, ProjectUsage, RepairReport, UsageReport, VerifyIssue,
    VerifyProblem,
};
use apvm_storage::rfc3339;

use super::{
    CLEAR_ABORTED, CacheAction, CleanArgs, GC_RETRIES, clear_question, depth_name, failures_text,
    hint_with_repair, hint_without_repair, issues_found, issues_text, left_in_place_text,
    orphan_releases_text, remedy_lines, verify_mode,
};
use crate::commands::inventory::{Console, Failure, HINT, aborted_document, confirm_change};
use crate::commands::json::Reply;

/// Code of a failure of the cache itself.
const CACHE_FAILED: &str = "cache_failed";

/// Code of a `verify` that found issues. Never in a document: that of
/// `verify` lists them.
const CACHE_DAMAGED: &str = "cache_damaged";

/// The document of every action but `verify`.
#[derive(Serialize)]
struct Document<T> {
    /// The cache directory, there or not.
    cache_dir: String,
    /// What the action did or found; `null` without a cache.
    report: Option<T>,
}

/// The report of `info`.
#[derive(Serialize)]
struct Usage {
    /// Size of the builds and the releases.
    total_bytes: u64,
    /// Size of the builds.
    builds_bytes: u64,
    /// Size of the releases.
    releases_bytes: u64,
    /// How many builds.
    build_count: u64,
    /// How many releases.
    release_count: u64,
    /// How many files the builds and the releases have.
    file_count: u64,
    /// Size of the cache's database.
    database_bytes: u64,
    /// When the oldest build was made; `null` without builds.
    oldest_build: Option<String>,
    /// When the newest build was made; `null` without builds.
    newest_build: Option<String>,
    /// The same by project, sorted by name.
    projects: Vec<UsageOfProject>,
}

/// What one project has in the cache.
#[derive(Serialize)]
struct UsageOfProject {
    /// Its name.
    project: String,
    /// Size of its builds.
    builds_bytes: u64,
    /// Size of its releases.
    releases_bytes: u64,
    /// How many builds.
    build_count: u64,
    /// How many releases.
    release_count: u64,
}

/// The report of `clean` and `clear`.
#[derive(Serialize)]
struct Cleaned {
    /// Whether nothing was removed, and the rest is what would be.
    dry_run: bool,
    /// How many builds.
    builds_deleted: u64,
    /// How many releases.
    releases_deleted: u64,
    /// Their size.
    bytes_freed: u64,
    /// What could not be removed and why, a sentence each.
    failures: Vec<String>,
}

/// The report of `gc`.
#[derive(Serialize)]
struct Collected {
    /// Build records dropped.
    stale_build_rows: u64,
    /// Release records dropped.
    stale_release_rows: u64,
    /// Directories without a record removed.
    orphan_dirs_removed: u64,
    /// Their size.
    orphan_bytes_removed: u64,
    /// Leftover temporary files removed.
    stale_temp_files_removed: u64,
    /// Records of damaged files dropped.
    damaged_artifacts: u64,
    /// Size of the damaged files removed.
    damaged_bytes_removed: u64,
    /// What was left in place and why, a sentence each.
    failures: Vec<String>,
}

/// The report of `repair`.
#[derive(Serialize)]
struct Repaired {
    /// What was done.
    outcome: Outcome,
    /// The copy kept of the damaged database.
    quarantined_database: Option<String>,
    /// Builds indexed again.
    builds_adopted: u64,
    /// Their files.
    artifacts_adopted: u64,
    /// What was found but could not be indexed.
    entries_skipped: u64,
    /// Releases that could not be indexed again.
    orphan_release_dirs: u64,
}

/// What `repair` did to the database.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    /// Nothing: it is healthy.
    Healthy,
    /// It was missing or incomplete, and made anew.
    Rebuilt,
    /// It was corrupt, and reset.
    Recovered,
}

/// The document of `verify`.
#[derive(Serialize)]
struct Verified {
    /// Whether there is no issue.
    ok: bool,
    /// The cache directory, there or not.
    cache_dir: String,
    /// What was checked: `size` or `checksum`.
    check: &'static str,
    /// The damaged files; `null` without a cache.
    issues: Option<Vec<Issue>>,
    /// What to do about them, a sentence each.
    remedies: Vec<String>,
}

/// A damaged file of the cache.
#[derive(Serialize)]
struct Issue {
    /// The project it is from.
    project: String,
    /// Its name.
    filename: String,
    /// Where it is, or should be.
    path: String,
    /// What is wrong with it.
    problem: Problem,
}

/// What is wrong with a file.
#[derive(Default, Serialize)]
struct Problem {
    /// Stable kind (`size_mismatch`).
    kind: &'static str,
    /// What was recorded, when it can be compared.
    expected: Option<Measure>,
    /// What is on disk, when it can be compared.
    actual: Option<Measure>,
    /// Why the file or its record cannot be read.
    details: Option<String>,
}

/// What a file is compared by.
#[derive(Serialize)]
#[serde(untagged)]
enum Measure {
    /// Its size, a number.
    Bytes(u64),
    /// Its SHA-256, a text.
    Sha256(String),
}

impl From<UsageReport> for Usage {
    /// The view of `report`.
    fn from(report: UsageReport) -> Self {
        let UsageReport {
            total_bytes,
            builds_bytes,
            releases_bytes,
            build_count,
            release_count,
            file_count,
            database_bytes,
            oldest_build,
            newest_build,
            projects,
        } = report;
        Self {
            total_bytes,
            builds_bytes,
            releases_bytes,
            build_count,
            release_count,
            file_count,
            database_bytes,
            oldest_build: oldest_build.map(rfc3339),
            newest_build: newest_build.map(rfc3339),
            projects: projects.into_iter().map(UsageOfProject::from).collect(),
        }
    }
}

impl From<ProjectUsage> for UsageOfProject {
    /// The view of `usage`.
    fn from(usage: ProjectUsage) -> Self {
        let ProjectUsage {
            project,
            builds_bytes,
            releases_bytes,
            build_count,
            release_count,
        } = usage;
        Self {
            project,
            builds_bytes,
            releases_bytes,
            build_count,
            release_count,
        }
    }
}

impl From<CleanReport> for Cleaned {
    /// The view of `report`.
    fn from(report: CleanReport) -> Self {
        let CleanReport {
            builds_deleted,
            releases_deleted,
            bytes_freed,
            dry_run,
            failures,
        } = report;
        Self {
            dry_run,
            builds_deleted,
            releases_deleted,
            bytes_freed,
            failures,
        }
    }
}

impl From<GcReport> for Collected {
    /// The view of `report`.
    fn from(report: GcReport) -> Self {
        let GcReport {
            stale_build_rows,
            stale_release_rows,
            orphan_dirs_removed,
            orphan_bytes_removed,
            stale_temp_files_removed,
            damaged_artifacts,
            damaged_bytes_removed,
            failures,
        } = report;
        Self {
            stale_build_rows,
            stale_release_rows,
            orphan_dirs_removed,
            orphan_bytes_removed,
            stale_temp_files_removed,
            damaged_artifacts,
            damaged_bytes_removed,
            failures,
        }
    }
}

impl From<RepairReport> for Repaired {
    /// The view of `report`; the outcome is told apart as in the text output.
    fn from(report: RepairReport) -> Self {
        let RepairReport {
            quarantined_database,
            rebuilt_missing_database,
            builds_adopted,
            artifacts_adopted,
            entries_skipped,
            orphan_release_dirs,
        } = report;
        let outcome = match (&quarantined_database, rebuilt_missing_database) {
            (Some(_), _) => Outcome::Recovered,
            (None, true) => Outcome::Rebuilt,
            (None, false) => Outcome::Healthy,
        };
        Self {
            outcome,
            quarantined_database: quarantined_database.as_deref().map(shown),
            builds_adopted,
            artifacts_adopted,
            entries_skipped,
            orphan_release_dirs,
        }
    }
}

impl From<VerifyIssue> for Issue {
    /// The view of `issue`. Its build or release is not told, as in the text
    /// output: `path` shows it.
    fn from(issue: VerifyIssue) -> Self {
        let VerifyIssue {
            project,
            context: _,
            filename,
            path,
            problem,
        } = issue;
        Self {
            project,
            filename,
            path: shown(&path),
            problem: problem.into(),
        }
    }
}

impl From<VerifyProblem> for Problem {
    /// The view of `problem`.
    fn from(problem: VerifyProblem) -> Self {
        match problem {
            VerifyProblem::Missing => Self {
                kind: "missing",
                ..Self::default()
            },
            VerifyProblem::SizeMismatch { expected, actual } => Self {
                kind: "size_mismatch",
                expected: Some(Measure::Bytes(expected)),
                actual: Some(Measure::Bytes(actual)),
                ..Self::default()
            },
            VerifyProblem::ChecksumMismatch { expected, actual } => Self {
                kind: "checksum_mismatch",
                expected: Some(Measure::Sha256(expected)),
                actual: Some(Measure::Sha256(actual)),
                ..Self::default()
            },
            VerifyProblem::Unreadable { details } => Self {
                kind: "unreadable",
                details: Some(details),
                ..Self::default()
            },
            VerifyProblem::InvalidRecord { details } => Self {
                kind: "invalid_record",
                details: Some(details),
                ..Self::default()
            },
        }
    }
}

/// The `--json` answer of `cache` with `action`.
///
/// # Arguments
///
/// * `action` - The subcommand
/// * `cache` - The cache
/// * `console` - The run's console: diagnostics, the question of `clear`, and
///   the notices
///
/// # Errors
///
/// - [`Failure::Command`]: the cache cannot be used (`cache_failed`), or
///   `clean` refused a filter (`invalid_input`)
/// - Those of [`confirm_change`], for `clear`
pub fn reply(
    action: &CacheAction,
    cache: &CacheMaintenance,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    match action {
        CacheAction::Info => answer::<_, Usage>(cache, cache.usage().map_err(failed)?),
        CacheAction::Clean(args) => clean(cache, args, console),
        CacheAction::Gc { checksum } => gc(cache, *checksum, console),
        CacheAction::Verify { checksum } => verify(cache, *checksum, console),
        CacheAction::Repair => repair(cache, console),
        CacheAction::Clear { yes } => clear(cache, *yes, console),
    }
}

/// The document of `report`, shown as a `T`.
///
/// # Errors
///
/// Those of [`Reply::document`].
fn answer<R, T: From<R> + Serialize>(
    cache: &CacheMaintenance,
    report: Option<R>,
) -> Result<Reply, Failure> {
    let document = Document {
        cache_dir: shown(cache.dir()),
        report: report.map(T::from),
    };
    Reply::document(&document, Ok(()))
}

/// Remove the entries `args` select.
///
/// # Errors
///
/// Those of [`reply`].
fn clean(
    cache: &CacheMaintenance,
    args: &CleanArgs,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let report = cache.clean(&args.to_request()).map_err(failed)?;
    cleaned(cache, report, console)
}

/// The answer of `clean` and `clear`. What they could not remove does not
/// fail them: it is told, with its remedy.
///
/// # Errors
///
/// Those of [`Reply::document`].
fn cleaned(
    cache: &CacheMaintenance,
    report: Option<CleanReport>,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let failures = report
        .as_ref()
        .map_or(&[][..], |report| report.failures.as_slice());
    if !failures.is_empty() {
        (console.err)(&failures_text(failures, GC_RETRIES));
        console.note(HINT, GC_RETRIES);
    }
    answer::<_, Cleaned>(cache, report)
}

/// Reconcile the database with the disk.
///
/// # Errors
///
/// Those of [`reply`].
fn gc(
    cache: &CacheMaintenance,
    checksum: bool,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let report = cache.gc(verify_mode(checksum)).map_err(failed)?;
    if let Some(report) = &report {
        (console.err)(&left_in_place_text(&report.failures));
    }
    answer::<_, Collected>(cache, report)
}

/// Check the files. With issues the run fails, and the document is the same
/// report with `"ok": false`.
///
/// # Errors
///
/// Those of [`reply`].
fn verify(
    cache: &CacheMaintenance,
    checksum: bool,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let found = cache.verify(verify_mode(checksum)).map_err(failed)?;
    let issues = found.as_deref().unwrap_or_default();
    let remedies = remedy_lines(issues);
    let outcome = if issues.is_empty() {
        Ok(())
    } else {
        (console.err)(&issues_text(issues));
        Err(Failure::NotDone {
            message: issues_found(issues).to_string(),
            code: CACHE_DAMAGED,
        })
    };
    let document = Verified {
        ok: outcome.is_ok(),
        cache_dir: shown(cache.dir()),
        check: depth_name(checksum),
        issues: found.map(|issues| issues.into_iter().map(Issue::from).collect()),
        remedies,
    };
    Reply::document(&document, outcome)
}

/// Recover the cache.
///
/// # Errors
///
/// Those of [`reply`], never offering `repair` itself as the remedy.
fn repair(cache: &CacheMaintenance, console: &mut Console<'_>) -> Result<Reply, Failure> {
    let report = cache
        .repair()
        .map_err(|error| Failure::command(hint_without_repair(error), CACHE_FAILED))?;
    let orphans = report
        .as_ref()
        .map_or(0, |report| report.orphan_release_dirs);
    if let Some(advice) = orphan_releases_text(orphans) {
        console.note(HINT, &advice);
    }
    answer::<_, Repaired>(cache, report)
}

/// Remove everything, once confirmed: by `yes`, or on a terminal. Unlike the
/// text output it takes no piped answer. As there, the cache must open before
/// anything is asked.
///
/// # Errors
///
/// Those of [`reply`].
fn clear(cache: &CacheMaintenance, yes: bool, console: &mut Console<'_>) -> Result<Reply, Failure> {
    if !cache.opens().map_err(failed)? {
        return cleaned(cache, None, console);
    }
    let question = clear_question(cache.dir());
    if !confirm_change(console, yes, &question, || clear_refusal(cache.dir()))? {
        (console.err)(CLEAR_ABORTED);
        return Ok(Reply::Document {
            text: aborted_document("cache clear")?,
            outcome: Ok(()),
        });
    }
    let report = cache.clear().map_err(failed)?;
    cleaned(cache, report, console)
}

/// Why `clear` is refused when nobody can be asked.
fn clear_refusal(dir: &Path) -> String {
    format!(
        "not clearing the cache in {}: it needs a confirmation, and stdin is not a terminal; \
         pass -y (--yes) to clear it without asking",
        dir.display()
    )
}

/// The failure of an action, with the remedy the text output names.
fn failed(error: Error) -> Failure {
    Failure::command(hint_with_repair(error), CACHE_FAILED)
}

/// `path` as documents show it: always text, whatever its bytes.
fn shown(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests;

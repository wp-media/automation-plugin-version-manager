//! What `SiteManager.runWp()` resolves with (plan §6.12, §11, P9.3): the
//! CLI's `apvm wp run --json` document (schema 1) in camelCase, without
//! `schema`. Nullable fields are always present.
//!
//! WP-CLI's `stdout`/`stderr` are the sites' own text, raw (bytes that are
//! not UTF-8 become U+FFFD): escape them before showing them in a
//! terminal. Warnings are `{ kind, message }`: a site's `wp_user_missing`,
//! `timeout_clamped` or the site lock's kinds (`lock_left_in_flight`, …);
//! the run's `targets` (the selection), `same_install` (the probes) and
//! `run_log` (a run log that could not be written whole), their site text
//! escaped.

use apvm_sites::TargetWarning;
use apvm_sites::ops::lock::LockWarning;
use apvm_sites::ops::model::PlanWarning;
use apvm_sites::ops::run::{RunReport, RunWarning, SiteRunReport};
use apvm_sites::printable;
use napi_derive::napi;

use crate::sites_report::{JsSiteError, JsWpUser, LogOutcome};

/// The report's operation.
const OPERATION: &str = "run";

/// The kind of the selection's warnings.
const TARGETS: &str = "targets";

/// The kind of the run log's problems.
const RUN_LOG: &str = "run_log";

/// A warning.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsNote {
    /// Its stable kind (`wp_user_missing`, `timeout_clamped`,
    /// `lock_left_in_flight`, `same_install`, `targets`, `run_log`, …).
    pub kind: String,
    /// In words (site text escaped).
    pub message: String,
}

impl JsNote {
    /// A note of `kind`.
    ///
    /// # Arguments
    ///
    /// * `pair` - Its kind and message
    fn of((kind, message): (&str, String)) -> Self {
        Self {
            kind: kind.to_string(),
            message,
        }
    }
}

/// One site's `runWp()`.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsSiteRun {
    /// The site id.
    pub site: String,
    /// WP-CLI's exit status (its 255 arrives as 254), or 255 when apvm
    /// could not run the command or did not see it end.
    pub exit: i32,
    /// Whether the command ran and exited 0.
    pub ok: bool,
    /// What it printed on stdout; `null` when it did not run.
    pub stdout: Option<String>,
    /// What it printed on stderr (a login shell's noise included); `null`
    /// when it did not run.
    pub stderr: Option<String>,
    /// Whether stdout (8 MiB) or stderr (1 MiB) was cut at the
    /// transport's limit.
    pub truncated: bool,
    /// How long the call took, in whole milliseconds; `null` when it did
    /// not run.
    pub elapsed_ms: Option<u32>,
    /// The WordPress user apvm passed (`--user=<id>`); `null` when the
    /// arguments chose one, the site opts out (`wpUser: false`), none was
    /// resolved (`wp_user_missing` warning) or it did not run.
    pub wp_user: Option<JsWpUser>,
    /// Why apvm could not run it or did not see it end (`site_locked`,
    /// `timeout`, `ssh_unreachable`, …); `null` when it ran.
    pub error: Option<JsSiteError>,
    /// The site's warnings, in order.
    pub warnings: Vec<JsNote>,
}

/// `SiteManager.runWp()`'s result.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsRunReport {
    /// Always `run`.
    #[napi(ts_type = "'run'")]
    pub operation: String,
    /// WP-CLI's arguments, as given.
    pub command: Vec<String>,
    /// What the command may do.
    #[napi(ts_type = "'read-only' | 'may-write'")]
    pub classification: String,
    /// Whether every site ran the command and it exited 0.
    pub ok: bool,
    /// The CLI's exit code: one site, its `exit`; several, 0 when every
    /// one is `ok`, else 1.
    pub exit: i32,
    /// Every site, in target order.
    pub sites: Vec<JsSiteRun>,
    /// About the run as a whole: the selection's (`targets`), the probes'
    /// (`same_install`), the run log's problems (`run_log`).
    pub warnings: Vec<JsNote>,
    /// The run log, when one was written whole.
    pub log: Option<String>,
}

impl JsRunReport {
    /// The JS form of a run.
    ///
    /// # Arguments
    ///
    /// * `report` - The library's report
    /// * `args` - WP-CLI's arguments, as given
    /// * `log` - The run log's outcome
    pub(crate) fn new(report: &RunReport, args: &[String], log: LogOutcome) -> Self {
        let mut warnings: Vec<JsNote> = notes(&report.warnings, &report.batch_warnings)
            .into_iter()
            .map(JsNote::of)
            .collect();
        warnings.extend(
            log.notes
                .into_iter()
                .map(|note| JsNote::of((RUN_LOG, note))),
        );
        Self {
            operation: OPERATION.to_string(),
            command: args.to_vec(),
            classification: report.classification.as_str().to_string(),
            ok: report.ok(),
            exit: report.exit_code(),
            sites: report.sites.iter().map(site_run).collect(),
            warnings,
            log: log.path,
        }
    }
}

/// One site's run as JS.
///
/// # Arguments
///
/// * `site` - The library's site report
fn site_run(site: &SiteRunReport) -> JsSiteRun {
    let output = site.result.as_ref().ok();
    JsSiteRun {
        site: site.site.clone(),
        exit: site.exit_code(),
        ok: site.ok(),
        stdout: output.map(|out| String::from_utf8_lossy(&out.stdout).into_owned()),
        stderr: output.map(|out| String::from_utf8_lossy(&out.stderr).into_owned()),
        truncated: output.is_some_and(|out| out.stdout_truncated || out.stderr_truncated),
        elapsed_ms: output.map(|out| u32::try_from(out.elapsed.as_millis()).unwrap_or(u32::MAX)),
        wp_user: site.wp_user.as_ref().map(JsWpUser::from),
        error: site.result.as_ref().err().map(|error| JsSiteError {
            code: error.code.as_str().to_string(),
            message: error.message.clone(),
        }),
        warnings: site
            .warnings
            .iter()
            .map(|warning| JsNote::of(run_warning(warning)))
            .collect(),
    }
}

/// A site's warning and its kind, as the CLI's `apvm wp run` words it.
///
/// # Arguments
///
/// * `warning` - The warning
fn run_warning(warning: &RunWarning) -> (&'static str, String) {
    match warning {
        RunWarning::NoWpUser => ("wp_user_missing", warning.to_string()),
        RunWarning::TimeoutClamped { .. } => ("timeout_clamped", warning.to_string()),
        RunWarning::Lock(lock) => (lock_kind(lock), printable(&lock.to_string())),
        // A warning this build does not know (the library grows them).
        _ => ("other", printable(&warning.to_string())),
    }
}

/// The stable kind of a site-lock warning (plan §6.13), as the CLI's.
///
/// # Arguments
///
/// * `warning` - The warning
fn lock_kind(warning: &LockWarning) -> &'static str {
    match warning {
        LockWarning::StaleRemoved { .. } => "stale_lock_removed",
        LockWarning::LeftInFlight { .. } => "lock_left_in_flight",
        LockWarning::MayRemain { .. } => "lock_may_remain",
        LockWarning::ReleaseFailed { .. } => "lock_release_failed",
        LockWarning::Vanished { .. } => "lock_vanished",
        LockWarning::Replaced { .. } => "lock_replaced",
        // A kind this build does not know (the library grows them).
        _ => "lock",
    }
}

/// The run's warnings as `(kind, message)`: the selection's, except a
/// same-install one the probes' `same_install` covers, then the probes'.
///
/// # Arguments
///
/// * `targets` - The selection's warnings
/// * `batch` - The probes' warnings
fn notes(targets: &[TargetWarning], batch: &[PlanWarning]) -> Vec<(&'static str, String)> {
    let mut all: Vec<(&'static str, String)> = targets
        .iter()
        .filter(|warning| !covered(warning, batch))
        .map(|warning| (TARGETS, warning.to_string()))
        .collect();
    all.extend(batch.iter().map(batch_warning));
    all
}

/// Whether a same-install selection warning's sites are all in one of the
/// probes' `same_install` warnings (it would say the same twice).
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

/// A probes' warning and its kind: `same_install` says the command runs on
/// those sites one after the other.
///
/// # Arguments
///
/// * `warning` - The warning
fn batch_warning(warning: &PlanWarning) -> (&'static str, String) {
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
        // `run_wp` reports only `SameInstall`; never hide another.
        other => ("other", printable(&format!("{other:?}"))),
    }
}

#[cfg(test)]
mod tests;

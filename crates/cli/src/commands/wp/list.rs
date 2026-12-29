//! `apvm wp list`: the plugins on the selected sites, variants annotated
//! (plan §5.3, §6.9, P5.2). Read-only: no lock, no confirmation.
//!
//! ```text
//! apvm wp list TARGETS [<SLUG>… | --project <NAME>] [--status <STATUS>] [--json] [-j <N>]
//! ```
//!
//! The library lists each site ([`apvm_sites::ops::list`]: probe, `wp
//! plugin list`, marker checks), `-j` at a time and 4 per server, retrying
//! connection failures. Every site's result is shown, in inventory order;
//! a site that could not be listed is reported with its code and where to
//! look next ([`diagnosis`]), and makes the command exit 1, without hiding
//! the others (plan §9 item 8). Each run writes a log
//! (`~/.apvm/logs/sites/<time>-list.log`, newest 50 kept).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use apvm_sites::ops::list::{ListFilter, SiteListing, is_marker_failure, list};
use apvm_sites::ops::lock::HoldingRun;
use apvm_sites::ops::model::SiteVariant;
use apvm_sites::ops::report::SiteError;
use apvm_sites::ops::runner::SiteRun;
use apvm_sites::remote::{HostKeyPolicy, Transport};
use apvm_sites::wp::PluginStatus;
use apvm_sites::{
    Code, Error, Fanout, LogFileReporter, PluginHints, ResolvedServer, SiteReporter, TargetWarning,
    printable,
};
use clap::{Args, ValueEnum};
use serde::Serialize;

use super::args::{self, TargetArgs, default_jobs, jobs_parser};
use super::render::ProgressRenderer;
use crate::commands::inventory::{
    Console, Failure, HINT, Terminal, count, json_document, load, name_target_flags, table,
};
use crate::commands::remote::SshRemote;

/// The run log's operation name.
const OPERATION: &str = "list";

/// Arguments for `apvm wp list`.
#[derive(Args, Debug)]
pub struct ListArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// Only these plugins (WP-CLI slugs: `akismet`, `backwpup-pro`, `hello`)
    #[arg(value_name = "SLUG", conflicts_with = "project")]
    slugs: Vec<String>,
    /// Only the plugins of this apvm project (`backwpup`: `backwpup` and
    /// `backwpup-pro`)
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Only plugins with exactly this status
    #[arg(long, value_enum, value_name = "STATUS")]
    status: Option<StatusArg>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
    /// Sites listed at once (at most 4 per server)
    #[arg(short = 'j', long, value_name = "N", default_value_t = default_jobs(), value_parser = jobs_parser)]
    jobs: std::num::NonZeroUsize,
}

/// `--status`: the statuses `wp plugin list` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StatusArg {
    /// Active on the site
    Active,
    /// Network-activated (multisite)
    ActiveNetwork,
    /// Installed, not active
    Inactive,
    /// A must-use plugin
    MustUse,
    /// A drop-in
    Dropin,
}

impl StatusArg {
    /// The library's status.
    fn status(self) -> PluginStatus {
        match self {
            Self::Active => PluginStatus::Active,
            Self::ActiveNetwork => PluginStatus::ActiveNetwork,
            Self::Inactive => PluginStatus::Inactive,
            Self::MustUse => PluginStatus::MustUse,
            Self::Dropin => PluginStatus::Dropin,
        }
    }
}

/// Where a listing's inputs and outputs live, besides the arguments.
pub struct Context<'a> {
    /// The inventory file.
    pub inventory: &'a Path,
    /// The run-log directory (`~/.apvm/logs/sites`).
    pub log_dir: &'a Path,
    /// What apvm knows about its plugins.
    pub hints: &'a PluginHints,
}

impl ListArgs {
    /// Run `apvm wp list` on the real terminal, over SSH with shared
    /// connections in `control_dir`.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared connections' sockets go
    ///
    /// # Errors
    ///
    /// The command's [`Failure`] (with `--json`, also printed as a JSON
    /// document unless the report already was).
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        let remote = SshRemote::new(control_dir.to_path_buf());
        let transports = |server: &ResolvedServer| -> Arc<dyn Transport> {
            remote.transport(server, HostKeyPolicy::Strict)
        };
        let progress = ProgressRenderer::stderr(false);
        let mut terminal = Terminal::new();
        let console = &mut terminal.console();
        let result = self.run(context, console, &transports, &progress).await;
        crate::commands::inventory::print_json_failure(&result, self.json, console);
        result
    }

    /// List the selected sites, with all I/O through `console` and every
    /// server reached through `transports`.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `console` - Where the report and warnings go
    /// * `transports` - The transport to a server
    /// * `progress` - Shows the run's progress
    ///
    /// # Errors
    ///
    /// Refused input (slugs, project, targets); an unreadable inventory;
    /// [`Failure::SitesFailed`] when any site could not be listed (after
    /// the report).
    async fn run(
        &self,
        context: &Context<'_>,
        console: &mut Console<'_>,
        transports: &dyn Fn(&ResolvedServer) -> Arc<dyn Transport>,
        progress: &dyn SiteReporter,
    ) -> Result<(), Failure> {
        let filter = self.filter(context.hints)?;
        let inventory = load(context.inventory, console)?;
        let selection = inventory
            .resolve_targets(&self.targets.targets())
            .map_err(|error| name_target_flags(error, 0))?;
        warn_targets(&selection.warnings, console);
        let log = start_log(context.log_dir, OPERATION, console);
        let mut reporters: Vec<&dyn SiteReporter> = vec![progress];
        if let Some(log) = &log {
            reporters.push(log);
        }
        let reporter = Fanout::new(reporters);
        let runs = list(
            &selection.sites,
            self.jobs,
            transports,
            context.hints,
            &filter,
            &reporter,
        )
        .await;
        let log = log.and_then(|log| finish_log(log, console));
        let results: Vec<SiteResult<'_>> = runs.iter().map(SiteResult::of).collect();
        if self.json {
            let document = list_json(&results, &selection.warnings, log.as_deref())?;
            let failed = results
                .iter()
                .filter_map(|r| Some((r.id, r.outcome.err()?)));
            note_diagnoses(
                failed.map(|(id, error)| diagnosis(id, error, log.as_deref())),
                console,
            );
            console.show(&document, true);
        } else {
            for (site, warning) in site_warnings(&results) {
                console.warn(&format!("{site}: {warning}"));
            }
            console.print(&list_text(
                &results,
                !filter.slugs().is_empty() || filter.status().is_some(),
                log.as_deref(),
            ));
        }
        failed_sites(&results)
    }

    /// The plugins to show, from `<SLUG>…`, `--project` and `--status`.
    ///
    /// # Arguments
    ///
    /// * `hints` - What apvm knows about its projects
    ///
    /// # Errors
    ///
    /// A refused slug (named as typed) or an unknown project.
    fn filter(&self, hints: &PluginHints) -> Result<ListFilter, Failure> {
        let mut filter = ListFilter::new().with_slugs(args::slugs(&self.slugs)?);
        if let Some(project) = &self.project {
            filter = filter
                .with_project(hints, project)
                .map_err(rename_project)?;
        }
        if let Some(status) = self.status {
            filter = filter.with_status(status.status());
        }
        Ok(filter)
    }
}

/// `error` with its `project` location named after the flag
/// (`--project`).
///
/// # Arguments
///
/// * `error` - The library's refusal
pub(super) fn rename_project(error: Error) -> Failure {
    crate::commands::inventory::name_flags(error, &[("project", "--project")])
}

/// Warn about the selection of sites, with or without `--json` (whose
/// report has the same warnings in its `warnings`).
///
/// # Arguments
///
/// * `warnings` - What to know about the selection
/// * `console` - Where the warnings go
pub(super) fn warn_targets(warnings: &[TargetWarning], console: &mut Console<'_>) {
    for warning in warnings {
        console.warn(&warning.to_string());
    }
}

/// Keep the selection's warnings as `targets` notices, for a `--json`
/// document without a `warnings` field (a failure, a declined question).
/// Nothing is printed: [`warn_targets`] did.
///
/// # Arguments
///
/// * `warnings` - What to know about the selection
/// * `console` - Keeps them
pub(super) fn note_targets(warnings: &[TargetWarning], console: &mut Console<'_>) {
    for warning in warnings {
        console.note("targets", &warning.to_string());
    }
}

/// Start the run log of `operation` in `dir`; a log that cannot be
/// started is a `run_log_unavailable` notice (a read changes nothing, so
/// it goes on without one).
///
/// # Arguments
///
/// * `dir` - The run-log directory
/// * `operation` - The run's name in the log's file name (`list`)
/// * `console` - Where the notice goes
pub(super) fn start_log(
    dir: &Path,
    operation: &str,
    console: &mut Console<'_>,
) -> Option<LogFileReporter> {
    match LogFileReporter::create(dir, operation) {
        Ok(log) => Some(log),
        Err(error) => {
            console.notice(
                "run_log_unavailable",
                &format!(
                    "cannot start the run log in {}: {error}",
                    printable(&dir.display().to_string())
                ),
            );
            None
        }
    }
}

/// End the run log.
///
/// # Arguments
///
/// * `log` - The run log
/// * `console` - Where a failure's notice goes
///
/// # Returns
///
/// Its path, or `None` (and a `run_log_incomplete` notice) when it could not
/// be written whole.
pub(super) fn finish_log(log: LogFileReporter, console: &mut Console<'_>) -> Option<PathBuf> {
    let path = log.path().to_path_buf();
    finished(&path, log.finish(), console)
}

/// What [`finish_log`] returns and says for how the log ended.
///
/// # Arguments
///
/// * `path` - The run log
/// * `ended` - [`LogFileReporter::finish`]'s result
/// * `console` - Where a failure's notice goes
fn finished(
    path: &Path,
    ended: std::io::Result<PathBuf>,
    console: &mut Console<'_>,
) -> Option<PathBuf> {
    match ended {
        Ok(path) => Some(path),
        Err(error) => {
            console.notice(
                "run_log_incomplete",
                &format!(
                    "the run log {} is incomplete: {error}",
                    printable(&path.display().to_string())
                ),
            );
            None
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Report
// ─────────────────────────────────────────────────────────────────────────────

/// One site's result, as the report shows it.
#[derive(Debug, Clone, Copy)]
pub struct SiteResult<'a> {
    /// The site id.
    pub id: &'a str,
    /// How many attempts were made.
    pub attempts: u32,
    /// Its listing, or why it could not be listed.
    pub outcome: Result<&'a SiteListing, &'a Error>,
}

impl<'a> SiteResult<'a> {
    /// The result of a site's run.
    ///
    /// # Arguments
    ///
    /// * `run` - The runner's result
    fn of(run: &'a SiteRun<'a, SiteListing>) -> Self {
        Self {
            id: &run.site.id,
            attempts: run.attempts,
            outcome: run.outcome.as_ref(),
        }
    }
}

/// Every site's warnings, as `(site, warning)`.
///
/// # Arguments
///
/// * `results` - The results, in inventory order
fn site_warnings(results: &[SiteResult<'_>]) -> Vec<(String, String)> {
    results
        .iter()
        .filter_map(|result| Some((result.id, result.outcome.ok()?)))
        .flat_map(|(id, listing)| {
            listing
                .warnings
                .iter()
                .map(move |warning| (id.to_string(), warning.to_string()))
        })
        .collect()
}

/// The text report: one table of every listed site's plugins
/// (`SITE  PLUGIN  STATUS  VERSION  NAME`, the variant after the name; a
/// site without plugins to show gets one row saying so),
/// then one line per site that could not be listed (with its
/// [`diagnosis`] when there is one), then the summary. Text from the sites
/// is escaped.
///
/// # Arguments
///
/// * `results` - The results, in inventory order
/// * `filtered` - Whether a filter applied (an empty site says so)
/// * `log` - The run log, if one was written
pub fn list_text(results: &[SiteResult<'_>], filtered: bool, log: Option<&Path>) -> String {
    let mut rows = vec![vec![
        "SITE".to_string(),
        "PLUGIN".into(),
        "STATUS".into(),
        "VERSION".into(),
        "NAME".into(),
    ]];
    for result in results {
        if let Ok(listing) = result.outcome {
            rows.extend(site_rows(result.id, listing, filtered));
        }
    }
    let mut text = if rows.len() > 1 {
        table("", &rows)
    } else {
        String::new()
    };
    for result in results {
        if let Err(error) = result.outcome {
            text.push_str(&format!(
                "✗ {}: {}: {}\n",
                result.id,
                error.code(),
                printable(&error.to_string()),
            ));
            if let Some(diagnosis) = diagnosis(result.id, error, log) {
                text.push_str(&format!("  {}\n", diagnose_line(&diagnosis)));
            }
        }
    }
    text.push_str(&summary(results, log));
    text
}

/// Where to look next for a site that failed with `error`: `apvm site
/// test <id>` when that command reproduces the failure (the connection,
/// sudo, and the probe's own codes; not the marker checks'
/// `probe_failed`, [`is_marker_failure`], which it never runs); otherwise
/// the run log, which has every command's output (none without a log).
/// Remedies are not used: they name flags `wp list` lacks
/// (`--trust-new-host-key`).
///
/// # Arguments
///
/// * `id` - The site id
/// * `error` - Its failure
/// * `log` - The run log, if one was written
pub(super) fn diagnosis(id: &str, error: &Error, log: Option<&Path>) -> Option<String> {
    code_diagnosis(id, error.code(), !is_marker_failure(error), log)
}

/// [`diagnosis`] by code alone, for failures that arrive as a code and a
/// message (a lifecycle report's site errors).
///
/// # Arguments
///
/// * `id` - The site id
/// * `code` - Its failure's code
/// * `site_test` - Whether `apvm site test` could reproduce it when the
///   code says so (not for the marker checks' `probe_failed`)
/// * `log` - The run log, if one was written
fn code_diagnosis(id: &str, code: Code, site_test: bool, log: Option<&Path>) -> Option<String> {
    if site_test && site_test_diagnoses(code) {
        return Some(format!("apvm site test {id}"));
    }
    log.map(|log| format!("see the run log {}", printable(&log.display().to_string())))
}

/// A [`diagnosis`] as every report shows it: `diagnose: <diagnosis>`.
///
/// # Arguments
///
/// * `diagnosis` - Where to look next
pub(super) fn diagnose_line(diagnosis: &str) -> String {
    format!("diagnose: {diagnosis}")
}

/// What to do next about a site a change or `wp run` could not work on, one
/// line each: its [`diagnose_line`], then its [`unlock_line`].
///
/// # Arguments
///
/// * `id` - The site id
/// * `error` - Its failure
/// * `log` - The run log, if one was written
pub(super) fn failed_site_advice(id: &str, error: &SiteError, log: Option<&Path>) -> Vec<String> {
    let diagnosis = code_diagnosis(id, error.code, true, log);
    let diagnose = diagnosis.as_deref().map(diagnose_line);
    let holding = error.holding_run.as_ref();
    let unlock = holding.map(|run| unlock_line(id, run));
    diagnose.into_iter().chain(unlock).collect()
}

/// How to go on after waiting in vain for the lock `run` holds. apvm cannot
/// tell a run that still works from one that was interrupted, and breaking a
/// working run's lock lets two change the site at once: so what to check
/// comes before the command, and waiting is the other way.
///
/// # Arguments
///
/// * `id` - The site id
/// * `run` - The run that holds its lock
fn unlock_line(id: &str, run: &HoldingRun) -> String {
    let named: Vec<String> = [
        run.pid.map(|pid| format!("pid {pid}")),
        run.by.as_ref().map(|by| format!("of '{by}'")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let named = match named.is_empty() {
        true => String::new(),
        false => format!(" ({})", named.join(" ")),
    };
    format!(
        "unlock: only if that run was interrupted: check that its process{named} has ended and that \
         no WP-CLI command of it still runs on the server, then run: apvm site unlock {id}; \
         otherwise wait (the next run removes a lock not refreshed for 30 minutes)"
    )
}

/// Keep the failed sites' [`diagnose_line`]s as [`HINT`]s for a `--json`
/// document, each once.
///
/// # Arguments
///
/// * `diagnoses` - Each failed site's [`diagnosis`], if any
/// * `console` - Keeps them
pub(super) fn note_diagnoses(
    diagnoses: impl Iterator<Item = Option<String>>,
    console: &mut Console<'_>,
) {
    for diagnosis in diagnoses.flatten() {
        console.note_once(HINT, &diagnose_line(&diagnosis));
    }
}

/// Whether `apvm site test` reports failures of `code`: SSH (`ssh_*`),
/// sudo (`sudo_*`) and the probe's findings.
///
/// # Arguments
///
/// * `code` - A failure's code
fn site_test_diagnoses(code: Code) -> bool {
    let text = code.as_str();
    text.starts_with("ssh_")
        || text.starts_with("sudo_")
        || matches!(
            code,
            Code::OwnerIsRoot
                | Code::PluginsDirMismatch
                | Code::WpCliMissing
                | Code::NotWordpress
                | Code::WpNotInstalled
                | Code::PluginsDirNotWritable
                | Code::ProbeFailed
                | Code::WpUserMissing
                | Code::WpUserInvalid
        )
}

/// A listed site's rows.
///
/// # Arguments
///
/// * `id` - The site id
/// * `listing` - Its plugins
/// * `filtered` - Whether a filter applied
fn site_rows(id: &str, listing: &SiteListing, filtered: bool) -> Vec<Vec<String>> {
    if listing.plugins.is_empty() {
        let none = if filtered {
            "no matching plugins"
        } else {
            "no plugins"
        };
        return vec![vec![
            id.to_string(),
            "—".into(),
            "—".into(),
            "—".into(),
            none.into(),
        ]];
    }
    listing
        .plugins
        .iter()
        .map(|plugin| {
            let title = plugin.title.as_deref().map(printable);
            let name = match (title, &plugin.variant) {
                (Some(title), Some(variant)) => format!("{title} ({})", variant.label),
                (None, Some(variant)) => format!("({})", variant.label),
                (Some(title), None) => title,
                (None, None) => String::new(),
            };
            vec![
                id.to_string(),
                printable(&plugin.name),
                printable(plugin.status.as_str()),
                plugin
                    .version
                    .as_deref()
                    .map_or_else(|| "—".to_string(), printable),
                name,
            ]
        })
        .collect()
}

/// `N of M sites listed; K failed.` (or `1 site listed.`), and the log.
///
/// # Arguments
///
/// * `results` - The results
/// * `log` - The run log, if one was written
fn summary(results: &[SiteResult<'_>], log: Option<&Path>) -> String {
    let listed = results.iter().filter(|r| r.outcome.is_ok()).count();
    let failed = results.len() - listed;
    let mut text = if failed == 0 {
        format!("{} listed.", count(listed, "site"))
    } else {
        format!(
            "{listed} of {} listed; {failed} failed.",
            count(results.len(), "site")
        )
    };
    if let Some(log) = log {
        text.push_str(&format!(" Log: {}", printable(&log.display().to_string())));
    }
    text.push('\n');
    text
}

/// `--json` document of a listing.
#[derive(Serialize)]
struct ListJson<'a> {
    /// Whether every site was listed.
    ok: bool,
    /// Each site, in inventory order.
    sites: Vec<SiteJson<'a>>,
    /// What to know about the selection.
    warnings: Vec<String>,
    /// The run log, if one was written.
    log: Option<String>,
}

/// One site of a [`ListJson`].
#[derive(Serialize)]
struct SiteJson<'a> {
    /// The site id.
    site: &'a str,
    /// Whether it was listed.
    ok: bool,
    /// How many attempts were made.
    attempts: u32,
    /// Its plugins (listed sites only).
    #[serde(skip_serializing_if = "Option::is_none")]
    plugins: Option<Vec<PluginJson<'a>>>,
    /// Plugins WP-CLI listed without a name (listed sites only).
    #[serde(skip_serializing_if = "Option::is_none")]
    unnamed: Option<usize>,
    /// What to know about its list (listed sites only).
    #[serde(skip_serializing_if = "Option::is_none")]
    warnings: Option<Vec<String>>,
    /// Why it could not be listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ErrorJson>,
}

/// One plugin of a [`SiteJson`]: the site's own text, unescaped (JSON
/// escapes it).
#[derive(Serialize)]
struct PluginJson<'a> {
    /// WP-CLI's name.
    name: &'a str,
    /// Its status.
    status: &'a str,
    /// Its version, if any.
    version: Option<&'a str>,
    /// Its main file.
    file: &'a str,
    /// Its `Plugin Name`, if any.
    title: Option<&'a str>,
    /// Its variant (`pro-en`; `pro-?` when undetermined), for plugins of
    /// apvm projects with variants.
    variant: Option<&'a str>,
    /// Whether `variant` names the variant (`false` for `pro-?`); `null`
    /// without a variant.
    variant_known: Option<bool>,
}

/// Why a site could not be listed.
#[derive(Serialize)]
struct ErrorJson {
    /// The stable code (plan §4.5).
    code: &'static str,
    /// The message.
    message: String,
}

/// The `--json` document: `{"schema": 1, "ok", "sites": [{"site", "ok",
/// "attempts", "plugins": [{"name", "status", "version", "file", "title",
/// "variant", "variant_known"}], "unnamed", "warnings"} | {"site", "ok": false, "attempts",
/// "error": {"code", "message"}}], "warnings", "log"}`.
///
/// # Arguments
///
/// * `results` - The results, in inventory order
/// * `warnings` - What to know about the selection
/// * `log` - The run log, if one was written
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn list_json(
    results: &[SiteResult<'_>],
    warnings: &[TargetWarning],
    log: Option<&Path>,
) -> Result<String, Failure> {
    let sites = results.iter().map(site_json).collect();
    json_document(&ListJson {
        ok: results.iter().all(|result| result.outcome.is_ok()),
        sites,
        warnings: warnings.iter().map(ToString::to_string).collect(),
        log: log.map(|path| path.display().to_string()),
    })
}

/// One site's `--json` object.
///
/// # Arguments
///
/// * `result` - The site's result
fn site_json<'a>(result: &SiteResult<'a>) -> SiteJson<'a> {
    let mut json = SiteJson {
        site: result.id,
        ok: result.outcome.is_ok(),
        attempts: result.attempts,
        plugins: None,
        unnamed: None,
        warnings: None,
        error: None,
    };
    match result.outcome {
        Ok(listing) => {
            json.plugins = Some(listing.plugins.iter().map(plugin_json).collect());
            json.unnamed = Some(listing.unnamed);
            json.warnings = Some(listing.warnings.iter().map(ToString::to_string).collect());
        }
        Err(error) => {
            json.error = Some(ErrorJson {
                code: error.code().as_str(),
                message: error.to_string(),
            });
        }
    }
    json
}

/// One plugin's `--json` object.
///
/// # Arguments
///
/// * `plugin` - The plugin
fn plugin_json(plugin: &apvm_sites::ops::list::ListedPlugin) -> PluginJson<'_> {
    PluginJson {
        name: &plugin.name,
        status: plugin.status.as_str(),
        version: plugin.version.as_deref(),
        file: &plugin.file,
        title: plugin.title.as_deref(),
        variant: plugin
            .variant
            .as_ref()
            .map(|variant| variant.label.as_str()),
        variant_known: plugin
            .variant
            .as_ref()
            .map(|variant| matches!(variant.detected, SiteVariant::Known(_))),
    }
}

/// [`Failure::SitesFailed`] when any site could not be listed: `site '<id>'
/// could not be listed (<code>)` for one site, `N of M sites could not be
/// listed` for several, with the first failure's code (plan §4.5, §5.5).
///
/// # Arguments
///
/// * `results` - The results, in inventory order
///
/// # Errors
///
/// [`Failure::SitesFailed`] when any site failed.
fn failed_sites(results: &[SiteResult<'_>]) -> Result<(), Failure> {
    let failures: Vec<(&str, &Error)> = results
        .iter()
        .filter_map(|result| Some((result.id, result.outcome.err()?)))
        .collect();
    let Some((id, error)) = failures.first() else {
        return Ok(());
    };
    let code = error.code().as_str();
    let message = if results.len() == 1 {
        format!("site '{id}' could not be listed ({code})")
    } else {
        format!(
            "{} of {} could not be listed",
            failures.len(),
            count(results.len(), "site")
        )
    };
    Err(Failure::SitesFailed { message, code })
}

#[cfg(test)]
pub(in crate::commands::wp) mod tests;

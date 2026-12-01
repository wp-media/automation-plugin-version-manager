//! `apvm wp status | is-installed | is-active`: is a plugin installed or
//! active, which version and variant, for humans and scripts (plan §5.3,
//! §6.15, P5.3). Read-only: no lock, no confirmation.
//!
//! ```text
//! apvm wp status TARGETS PLUGINS [--expect <STATE>] [--version <VERSION>] [--variant <VARIANT>] [--json] [-j <N>]
//! apvm wp is-installed TARGETS <SLUG>… [--quiet] [--json]
//! apvm wp is-active TARGETS <SLUG>… [--network] [--quiet] [--json]
//! ```
//!
//! The library reads each site ([`apvm_sites::ops::status`]: probe, `wp
//! plugin list`, marker checks) as `wp list` does, and checks one row per
//! site × requested plugin, absent ones included. Exit: 0 every row met,
//! 1 any row not met, else 3 when any row (or site) could not be checked
//! ([`Verdict`], plan §5.5); 2 when refused before connecting. `is-installed` = `status --expect installed`,
//! `is-active` = `status --expect active` (`active-network` with
//! `--network`); with `--quiet` they print nothing (for `&&` in scripts).
//! Each run writes a log (`~/.apvm/logs/sites/<time>-<command>.log`).

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

use apvm_sites::ops::model::{PluginSelection, SiteVariant};
use apvm_sites::ops::runner::SiteRun;
use apvm_sites::ops::status::{
    Check, Expectations, ExpectedState, Observed, Query, SiteStatus, StatusRow, Unselected,
    Verdict, check_query, status,
};
use apvm_sites::remote::{HostKeyPolicy, Transport};
use apvm_sites::wp::Slug;
use apvm_sites::{
    Code, Error, Fanout, ResolvedServer, ResolvedTargets, SiteReporter, TargetWarning, Targets,
    printable,
};
use clap::{Args, ValueEnum};
use serde::Serialize;

use super::args::{PluginArgs, TargetArgs, default_jobs, jobs_parser, slugs};
use super::list::{Context, diagnosis, finish_log, start_log};
use super::render::ProgressRenderer;
use crate::commands::inventory::{
    Console, Failure, Terminal, count, json_document, load, name_flags, name_target_flags, table,
};
use crate::commands::remote::SshRemote;

/// The library's input locations, as the flags that set them.
const FLAGS: &[(&str, &str)] = &[
    ("plugins", "<SLUG>"),
    ("project", "--project"),
    ("expect", "--expect"),
    ("version", "--version"),
    ("variant", "--variant"),
];

/// Arguments for `apvm wp status`.
#[derive(Args, Debug)]
#[command(disable_version_flag = true)]
pub struct StatusArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins
    #[command(flatten)]
    plugins: PluginArgs,
    /// Assert this state (`active` includes network-active)
    #[arg(long, value_enum, value_name = "STATE")]
    expect: Option<ExpectArg>,
    /// Assert this exact version (the plugin's `Version` header)
    #[arg(long = "version", value_name = "VERSION")]
    version: Option<String>,
    /// Assert this variant (`pro-en`); an unknown one (`pro-?`) cannot be
    /// checked (exit 3)
    #[arg(long, value_name = "VARIANT")]
    variant: Option<String>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
    /// Sites read at once (at most 4 per server)
    #[arg(short = 'j', long, value_name = "N", default_value_t = default_jobs(), value_parser = jobs_parser)]
    jobs: NonZeroUsize,
}

/// `--expect`: the states a status query can assert (plan §6.15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExpectArg {
    /// Installed, whatever its status
    Installed,
    /// Not installed
    Absent,
    /// Active, or network-active
    Active,
    /// Network-active (multisite)
    ActiveNetwork,
    /// Installed, not active
    Inactive,
}

impl ExpectArg {
    /// The library's state.
    fn state(self) -> ExpectedState {
        match self {
            Self::Installed => ExpectedState::Installed,
            Self::Absent => ExpectedState::Absent,
            Self::Active => ExpectedState::Active,
            Self::ActiveNetwork => ExpectedState::ActiveNetwork,
            Self::Inactive => ExpectedState::Inactive,
        }
    }
}

/// Arguments for `apvm wp is-installed`.
#[derive(Args, Debug)]
pub struct IsInstalledArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins (WP-CLI slugs)
    #[arg(value_name = "SLUG", required = true)]
    slugs: Vec<String>,
    /// How the answer is given
    #[command(flatten)]
    output: AnswerArgs,
}

/// Arguments for `apvm wp is-active`.
#[derive(Args, Debug)]
pub struct IsActiveArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins (WP-CLI slugs)
    #[arg(value_name = "SLUG", required = true)]
    slugs: Vec<String>,
    /// Network-active only (multisite)
    #[arg(long)]
    network: bool,
    /// How the answer is given
    #[command(flatten)]
    output: AnswerArgs,
}

/// How `is-installed`/`is-active` answer.
#[derive(Args, Debug, Clone, Copy)]
struct AnswerArgs {
    /// Print nothing: the exit code answers (0 yes, 1 no, 2 refused, 3
    /// cannot tell)
    #[arg(long, conflicts_with = "json")]
    quiet: bool,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

/// A status query, from any of the three commands.
#[derive(Debug)]
struct Request {
    /// The run log's name (`status`, `is-installed`, `is-active`).
    operation: &'static str,
    /// The sites.
    targets: Targets,
    /// The plugins.
    plugins: PluginSelection,
    /// What is asserted.
    expectations: Expectations,
    /// `--json`.
    json: bool,
    /// `--quiet`: print nothing.
    quiet: bool,
    /// Sites read at once.
    jobs: NonZeroUsize,
}

impl StatusArgs {
    /// Run `apvm wp status` on the real terminal.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///
    /// # Errors
    ///
    /// The command's [`Failure`].
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        match self.request() {
            Ok(request) => request.execute(context, control_dir).await,
            Err(failure) => Request::refused(failure, self.json),
        }
    }

    /// The query these arguments make.
    ///
    /// # Errors
    ///
    /// A refused slug, named as typed.
    fn request(&self) -> Result<Request, Failure> {
        let mut expectations = Expectations::new();
        if let Some(expect) = self.expect {
            expectations = expectations.with_state(expect.state());
        }
        if let Some(version) = &self.version {
            expectations = expectations.with_version(version.clone());
        }
        if let Some(variant) = &self.variant {
            expectations = expectations.with_variant(variant.clone());
        }
        Ok(Request {
            operation: "status",
            targets: self.targets.targets(),
            plugins: self.plugins.selection()?,
            expectations,
            json: self.json,
            quiet: false,
            jobs: self.jobs,
        })
    }
}

impl IsInstalledArgs {
    /// `--quiet`: nothing is printed.
    pub fn is_quiet(&self) -> bool {
        self.output.quiet
    }

    /// Run `apvm wp is-installed` on the real terminal.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///
    /// # Errors
    ///
    /// The command's [`Failure`].
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        let request = Request::answer(
            "is-installed",
            &self.targets,
            &self.slugs,
            ExpectedState::Installed,
            self.output,
        );
        match request {
            Ok(request) => request.execute(context, control_dir).await,
            Err(failure) => Request::refused(failure, self.output.json),
        }
    }
}

impl IsActiveArgs {
    /// `--quiet`: nothing is printed.
    pub fn is_quiet(&self) -> bool {
        self.output.quiet
    }

    /// Run `apvm wp is-active` on the real terminal.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///
    /// # Errors
    ///
    /// The command's [`Failure`].
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        let request = Request::answer(
            "is-active",
            &self.targets,
            &self.slugs,
            self.state(),
            self.output,
        );
        match request {
            Ok(request) => request.execute(context, control_dir).await,
            Err(failure) => Request::refused(failure, self.output.json),
        }
    }

    /// The state asserted: `active`, or `active-network` with
    /// `--network`.
    fn state(&self) -> ExpectedState {
        if self.network {
            ExpectedState::ActiveNetwork
        } else {
            ExpectedState::Active
        }
    }
}

impl Request {
    /// An `is-*` query: `state` expected of `slugs`.
    ///
    /// # Arguments
    ///
    /// * `operation` - The command's name
    /// * `targets` - The sites
    /// * `typed` - The slugs as typed
    /// * `state` - The state asserted
    /// * `output` - `--quiet`, `--json`
    ///
    /// # Errors
    ///
    /// A refused slug, named as typed.
    fn answer(
        operation: &'static str,
        targets: &TargetArgs,
        typed: &[String],
        state: ExpectedState,
        output: AnswerArgs,
    ) -> Result<Self, Failure> {
        Ok(Self {
            operation,
            targets: targets.targets(),
            plugins: PluginSelection::Slugs(slugs(typed)?),
            expectations: Expectations::new().with_state(state),
            json: output.json,
            quiet: output.quiet,
            jobs: default_jobs(),
        })
    }

    /// `failure` (arguments refused before anything ran) as a refusal
    /// (exit 2), printed as a JSON document with `--json`.
    ///
    /// # Arguments
    ///
    /// * `failure` - The refusal
    /// * `json` - Whether `--json` was passed
    ///
    /// # Errors
    ///
    /// Always `failure`, [refused](Failure::refused).
    fn refused(failure: Failure, json: bool) -> Result<(), Failure> {
        let result = Err(failure.refused());
        crate::commands::inventory::print_json_failure(
            &result,
            json,
            &mut Terminal::new().console(),
        );
        result
    }

    /// Run the query on the real terminal, over SSH with shared
    /// connections in `control_dir` (strict host keys).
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
    async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        let remote = SshRemote::new(control_dir.to_path_buf());
        let transports = |server: &ResolvedServer| -> Arc<dyn Transport> {
            remote.transport(server, HostKeyPolicy::Strict)
        };
        let progress = ProgressRenderer::stderr(self.quiet);
        let mut nothing = |_: &str| {};
        let mut nothing_err = |_: &str| {};
        let mut terminal = Terminal::new();
        let mut console = terminal.console();
        if self.quiet {
            // `--quiet`: neither the report nor warnings (errors that stop
            // the command still reach stderr, from `main`).
            console.out = &mut nothing;
            console.err = &mut nothing_err;
        }
        let result = self
            .run(context, &mut console, &transports, &progress)
            .await;
        crate::commands::inventory::print_json_failure(&result, self.json, &mut console);
        result
    }

    /// Query the selected sites, with all I/O through `console` and every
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
    /// [`Failure::Refused`] (exit 2) before any site is reached: a refused
    /// query (project, expectations), an unreadable inventory, unknown
    /// targets; [`Failure::Unmet`] when the verdict is not met (after the
    /// report).
    async fn run(
        &self,
        context: &Context<'_>,
        console: &mut Console<'_>,
        transports: &dyn Fn(&ResolvedServer) -> Arc<dyn Transport>,
        progress: &dyn SiteReporter,
    ) -> Result<(), Failure> {
        let query = Query {
            plugins: &self.plugins,
            expectations: &self.expectations,
        };
        let selection = self
            .resolve(context, console, query)
            .map_err(Failure::refused)?;
        if !self.json {
            for warning in &selection.warnings {
                console.warn(&warning.to_string());
            }
        }
        let log = start_log(context.log_dir, self.operation, console);
        let mut reporters: Vec<&dyn SiteReporter> = vec![progress];
        if let Some(log) = &log {
            reporters.push(log);
        }
        let reporter = Fanout::new(reporters);
        let runs = status(
            &selection.sites,
            self.jobs,
            transports,
            context.hints,
            query,
            &reporter,
        )
        .await;
        let log = log.and_then(|log| finish_log(log, console));
        let report = Report::new(&runs, &self.plugins, self.expectations.is_assertion());
        if self.json {
            console.print(&report.json(&selection.warnings, log.as_deref())?);
        } else {
            for (site, warning) in report.site_warnings() {
                console.warn(&format!("{site}: {warning}"));
            }
            console.print(&report.text(log.as_deref()));
        }
        report.outcome(self.quiet)
    }
}

impl Request {
    /// Check the query and resolve its sites: everything that may refuse
    /// it before any site is reached.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory and hints
    /// * `console` - Where a read-only inventory's warning goes
    /// * `query` - The plugins and expectations
    ///
    /// # Errors
    ///
    /// The query's refusal (named by flag), the inventory's, or unknown
    /// targets'.
    fn resolve(
        &self,
        context: &Context<'_>,
        console: &mut Console<'_>,
        query: Query<'_>,
    ) -> Result<ResolvedTargets, Failure> {
        check_query(query, context.hints).map_err(|error| name_flags(error, FLAGS))?;
        let inventory = load(context.inventory, console)?;
        inventory
            .resolve_targets(&self.targets)
            .map_err(|error| name_target_flags(error, 0))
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
    /// Its rows, or why it could not be read.
    pub outcome: Result<&'a SiteStatus, &'a Error>,
}

/// One line of the report: a row, a plugin `--all` could not select
/// (under an assertion), or a requested plugin on a site that could not be
/// read.
#[derive(Debug, Clone, Copy)]
pub enum Line<'a> {
    /// A checked row.
    Row(&'a StatusRow),
    /// A plugin `--all` could not select: undetermined, without a slug.
    Unselected(&'a Unselected),
    /// A plugin (`None`: a `--project`/`--all` selection) on a failed site.
    Failed(Option<&'a Slug>, &'a Error),
}

/// A status query's report.
#[derive(Debug)]
pub struct Report<'a> {
    /// Each site, in inventory order.
    sites: Vec<SiteResult<'a>>,
    /// Each line, with its site id, in inventory order.
    lines: Vec<(&'a str, Line<'a>)>,
    /// Whether anything was asserted (the CHECK column).
    assertion: bool,
}

impl<'a> Report<'a> {
    /// The report of `runs`.
    ///
    /// # Arguments
    ///
    /// * `runs` - Every site's run, in inventory order
    /// * `plugins` - The selection (a failed site shows its slugs)
    /// * `assertion` - Whether anything was asserted
    pub fn new(
        runs: &'a [SiteRun<'a, SiteStatus>],
        plugins: &'a PluginSelection,
        assertion: bool,
    ) -> Self {
        let sites = runs
            .iter()
            .map(|run| SiteResult {
                id: &run.site.id,
                attempts: run.attempts,
                outcome: run.outcome.as_ref(),
            })
            .collect();
        Self::of(sites, plugins, assertion)
    }

    /// The report of `sites`.
    ///
    /// # Arguments
    ///
    /// * `sites` - Every site's result, in inventory order
    /// * `plugins` - The selection
    /// * `assertion` - Whether anything was asserted
    pub fn of(sites: Vec<SiteResult<'a>>, plugins: &'a PluginSelection, assertion: bool) -> Self {
        let mut lines = Vec::new();
        for site in &sites {
            match site.outcome {
                Ok(status) => {
                    lines.extend(status.rows.iter().map(|row| (site.id, Line::Row(row))));
                    let unselected = status.unselected.iter().map(Line::Unselected);
                    lines.extend(unselected.map(|line| (site.id, line)));
                }
                Err(error) => match plugins {
                    PluginSelection::Slugs(slugs) => lines.extend(
                        slugs
                            .iter()
                            .map(|slug| (site.id, Line::Failed(Some(slug), error))),
                    ),
                    _ => lines.push((site.id, Line::Failed(None, error))),
                },
            }
        }
        Self {
            sites,
            lines,
            assertion,
        }
    }

    /// The query's verdict: the worst line's (plan §5.5).
    pub fn verdict(&self) -> Verdict {
        Verdict::worst(self.lines.iter().map(|(_, line)| line_verdict(line)))
    }

    /// Every site's warnings, as `(site, warning)`.
    pub fn site_warnings(&self) -> Vec<(String, String)> {
        self.sites
            .iter()
            .filter_map(|site| Some((site.id, site.outcome.ok()?)))
            .flat_map(|(id, status)| {
                status
                    .warnings
                    .iter()
                    .map(move |warning| (id.to_string(), warning.to_string()))
            })
            .collect()
    }

    /// The text report: one table (`SITE  PLUGIN  STATE  VERSION  VARIANT`,
    /// plus `CHECK` when something was asserted or a row could not be
    /// checked), then one line per failed site (with its [`diagnosis`]),
    /// then the summary. Text from the sites is escaped.
    ///
    /// # Arguments
    ///
    /// * `log` - The run log, if one was written
    pub fn text(&self, log: Option<&Path>) -> String {
        let check = self.assertion || self.verdict() != Verdict::Met;
        let mut header = vec!["SITE", "PLUGIN", "STATE", "VERSION", "VARIANT"];
        if check {
            header.push("CHECK");
        }
        let mut rows = vec![header.into_iter().map(String::from).collect::<Vec<_>>()];
        for (site, line) in &self.lines {
            let mut cells = vec![site.to_string()];
            cells.extend(line_cells(line));
            if check {
                cells.push(check_cell(line));
            }
            rows.push(cells);
        }
        let mut text = if rows.len() > 1 {
            table("", &rows)
        } else {
            String::new()
        };
        for site in &self.sites {
            if let Err(error) = site.outcome {
                text.push_str(&format!(
                    "✗ {}: {}: {}\n",
                    site.id,
                    error.code(),
                    printable(&error.to_string())
                ));
                if let Some(diagnosis) = diagnosis(site.id, error, log) {
                    text.push_str(&format!("  diagnose: {diagnosis}\n"));
                }
            }
        }
        text.push_str(&self.summary(log));
        text
    }

    /// `N met, N not met, N undetermined.` (assertions) or `N of M sites
    /// read; K failed.` (plain queries), and the log.
    ///
    /// # Arguments
    ///
    /// * `log` - The run log, if one was written
    fn summary(&self, log: Option<&Path>) -> String {
        let mut text = if self.assertion {
            let tally = |verdict| {
                self.lines
                    .iter()
                    .filter(|(_, line)| line_verdict(line) == verdict)
                    .count()
            };
            format!(
                "{} met, {} not met, {} undetermined.",
                tally(Verdict::Met),
                tally(Verdict::NotMet),
                tally(Verdict::Undetermined)
            )
        } else {
            let failed = self.sites.iter().filter(|s| s.outcome.is_err()).count();
            if failed == 0 {
                format!("{} read.", count(self.sites.len(), "site"))
            } else {
                format!(
                    "{} of {} read; {failed} failed.",
                    self.sites.len() - failed,
                    count(self.sites.len(), "site")
                )
            }
        };
        if let Some(log) = log {
            text.push_str(&format!(" Log: {}", printable(&log.display().to_string())));
        }
        text.push('\n');
        text
    }

    /// The `--json` document: `{"schema": 1, "verdict", "ok", "rows":
    /// [{"site", "plugin", "status", "version", "variant",
    /// "variant_known", "file", "check", "code", "message"}], "sites":
    /// [{"site", "ok", "attempts", "warnings", "error"?}], "warnings",
    /// "log"}`.
    ///
    /// # Arguments
    ///
    /// * `warnings` - What to know about the selection of sites
    /// * `log` - The run log, if one was written
    ///
    /// # Errors
    ///
    /// [`Failure::Json`] when serialization fails (not expected).
    pub fn json(&self, warnings: &[TargetWarning], log: Option<&Path>) -> Result<String, Failure> {
        let verdict = self.verdict();
        json_document(&StatusJson {
            verdict: verdict.as_str(),
            ok: verdict == Verdict::Met,
            rows: self
                .lines
                .iter()
                .map(|(site, line)| row_json(site, line, self.assertion))
                .collect(),
            sites: self.sites.iter().map(site_json).collect(),
            warnings: warnings.iter().map(ToString::to_string).collect(),
            log: log.map(|path| path.display().to_string()),
        })
    }

    /// `Ok` when met; else [`Failure::Unmet`]: exit 1 when a check is
    /// not met (`N of M checks not met`, `expectation_not_met`), else 3
    /// (`N of M checks could not be made`, the first such line's code).
    ///
    /// # Arguments
    ///
    /// * `quiet` - `--quiet`: nothing is printed
    ///
    /// # Errors
    ///
    /// [`Failure::Unmet`] unless every check is met.
    pub fn outcome(&self, quiet: bool) -> Result<(), Failure> {
        let verdict = self.verdict();
        let lines = |wanted| -> Vec<&Line<'_>> {
            self.lines
                .iter()
                .map(|(_, line)| line)
                .filter(|line| line_verdict(line) == wanted)
                .collect()
        };
        let total = count(self.lines.len(), "check");
        let (message, code) = match verdict {
            Verdict::Met => return Ok(()),
            Verdict::NotMet => (
                format!("{} of {total} not met", lines(Verdict::NotMet).len()),
                Code::ExpectationNotMet.as_str(),
            ),
            Verdict::Undetermined => {
                let undetermined = lines(Verdict::Undetermined);
                let code = undetermined
                    .first()
                    .and_then(|line| line_code(line))
                    .map_or(Code::Undetermined.as_str(), Code::as_str);
                (
                    format!("{} of {total} could not be made", undetermined.len()),
                    code,
                )
            }
        };
        Err(Failure::Unmet {
            message,
            code,
            exit: verdict.exit_code(),
            quiet,
        })
    }
}

/// A line's verdict: its check's, or undetermined for a failed site.
///
/// # Arguments
///
/// * `line` - The line
fn line_verdict(line: &Line<'_>) -> Verdict {
    match line {
        Line::Row(row) => row.check.verdict(),
        Line::Unselected(unselected) => unselected.verdict(),
        Line::Failed(..) => Verdict::Undetermined,
    }
}

/// A line's code: its check's, or its site's failure.
///
/// # Arguments
///
/// * `line` - The line
fn line_code(line: &Line<'_>) -> Option<Code> {
    match line {
        Line::Row(row) => row.check.code(),
        Line::Unselected(_) => Some(Code::Undetermined),
        Line::Failed(_, error) => Some(error.code()),
    }
}

/// The `PLUGIN STATE VERSION VARIANT` cells of a line (escaped).
///
/// # Arguments
///
/// * `line` - The line
fn line_cells(line: &Line<'_>) -> Vec<String> {
    let dash = || "—".to_string();
    let unknown = || "?".to_string();
    match line {
        Line::Failed(slug, _) => vec![
            slug.map_or_else(dash, ToString::to_string),
            unknown(),
            unknown(),
            unknown(),
        ],
        Line::Unselected(unselected) => vec![
            dash(),
            printable(unselected.status.as_str()),
            unknown(),
            unknown(),
        ],
        Line::Row(row) => {
            let plugin = row.plugin.to_string();
            match &row.observed {
                Observed::Absent => vec![plugin, "absent".into(), dash(), dash()],
                Observed::Undetermined(_) => vec![plugin, unknown(), unknown(), unknown()],
                Observed::Installed(listed) => vec![
                    plugin,
                    printable(listed.status.as_str()),
                    listed.version.as_deref().map_or_else(dash, printable),
                    listed
                        .variant
                        .as_ref()
                        .map_or_else(dash, |variant| printable(&variant.label)),
                ],
            }
        }
    }
}

/// The CHECK cell: `✓`, `✗ <why>`, `? <why>`, or `? <code>` for a failed
/// site (escaped).
///
/// # Arguments
///
/// * `line` - The line
fn check_cell(line: &Line<'_>) -> String {
    match line {
        Line::Failed(_, error) => format!("? {}", error.code()),
        Line::Unselected(unselected) => format!("? {}", printable(&unselected.to_string())),
        Line::Row(row) => match &row.check {
            Check::Met => "✓".into(),
            Check::NotMet(_) => format!("✗ {}", printable(&row.check.to_string())),
            Check::Undetermined(_) => format!("? {}", printable(&row.check.to_string())),
        },
    }
}

/// `--json` document of a status query.
#[derive(Serialize)]
struct StatusJson<'a> {
    /// `met`, `not_met` or `undetermined`.
    verdict: &'static str,
    /// Whether the verdict is `met`.
    ok: bool,
    /// One per site × plugin.
    rows: Vec<RowJson<'a>>,
    /// Each site, in inventory order.
    sites: Vec<SiteJson<'a>>,
    /// What to know about the selection of sites.
    warnings: Vec<String>,
    /// The run log, if one was written.
    log: Option<String>,
}

/// One row of a [`StatusJson`]: the site's own text, unescaped (JSON
/// escapes it).
#[derive(Serialize)]
struct RowJson<'a> {
    /// The site id.
    site: &'a str,
    /// The slug (`null`: a `--project`/`--all` selection on a failed
    /// site, or a plugin `--all` could not select).
    plugin: Option<&'a str>,
    /// `absent`, WP-CLI's status, or `null` when it cannot be told.
    status: Option<&'a str>,
    /// The `Version` header, if any.
    version: Option<&'a str>,
    /// The variant (`pro-en`, `pro-?`), for plugins with variants.
    variant: Option<&'a str>,
    /// Whether `variant` names the variant; `null` without one.
    variant_known: Option<bool>,
    /// The main file, when installed (or `--all` could not select it and
    /// WP-CLI printed it).
    file: Option<&'a str>,
    /// `met`, `not_met`, `undetermined`; `null` for a told row of a
    /// plain query.
    check: Option<&'static str>,
    /// `expectation_not_met`, `undetermined`, or the site's failure code.
    code: Option<&'static str>,
    /// Why it is not met or undetermined.
    message: Option<String>,
}

/// One site of a [`StatusJson`].
#[derive(Serialize)]
struct SiteJson<'a> {
    /// The site id.
    site: &'a str,
    /// Whether it was read.
    ok: bool,
    /// How many attempts were made.
    attempts: u32,
    /// What to know about its plugins.
    warnings: Vec<String>,
    /// Why it could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ErrorJson>,
}

/// Why a site could not be read.
#[derive(Serialize)]
struct ErrorJson {
    /// The stable code (plan §4.5).
    code: &'static str,
    /// The message.
    message: String,
}

/// One line's `--json` object.
///
/// # Arguments
///
/// * `site` - The site id
/// * `line` - The line
/// * `assertion` - Whether anything was asserted
fn row_json<'a>(site: &'a str, line: &Line<'a>, assertion: bool) -> RowJson<'a> {
    let mut json = RowJson {
        site,
        plugin: None,
        status: None,
        version: None,
        variant: None,
        variant_known: None,
        file: None,
        check: Some(Verdict::Undetermined.as_str()),
        code: None,
        message: None,
    };
    match line {
        Line::Failed(slug, error) => {
            json.plugin = slug.map(Slug::as_str);
            json.code = Some(error.code().as_str());
            json.message = Some(error.to_string());
        }
        Line::Unselected(unselected) => {
            json.status = Some(unselected.status.as_str());
            json.file = unselected.file.as_deref();
            json.code = Some(Code::Undetermined.as_str());
            json.message = Some(unselected.to_string());
        }
        Line::Row(row) => {
            json.plugin = Some(row.plugin.as_str());
            fill_observed(&mut json, &row.observed);
            let verdict = row.check.verdict();
            json.check = (assertion || verdict != Verdict::Met).then_some(verdict.as_str());
            json.code = row.check.code().map(Code::as_str);
            json.message = (verdict != Verdict::Met).then(|| row.check.to_string());
        }
    }
    json
}

/// `observed`'s fields of a row's `--json` object.
///
/// # Arguments
///
/// * `json` - The object
/// * `observed` - What the site shows
fn fill_observed<'a>(json: &mut RowJson<'a>, observed: &'a Observed) {
    match observed {
        Observed::Absent => json.status = Some("absent"),
        Observed::Undetermined(_) => {}
        Observed::Installed(plugin) => {
            json.status = Some(plugin.status.as_str());
            json.version = plugin.version.as_deref();
            json.file = Some(&plugin.file);
            json.variant = plugin.variant.as_ref().map(|v| v.label.as_str());
            json.variant_known = plugin
                .variant
                .as_ref()
                .map(|v| matches!(v.detected, SiteVariant::Known(_)));
        }
    }
}

/// One site's `--json` object.
///
/// # Arguments
///
/// * `site` - The site's result
fn site_json<'a>(site: &SiteResult<'a>) -> SiteJson<'a> {
    SiteJson {
        site: site.id,
        ok: site.outcome.is_ok(),
        attempts: site.attempts,
        warnings: site.outcome.map_or_else(
            |_| Vec::new(),
            |status| status.warnings.iter().map(ToString::to_string).collect(),
        ),
        error: site.outcome.err().map(|error| ErrorJson {
            code: error.code().as_str(),
            message: error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests;

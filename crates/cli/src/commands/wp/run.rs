//! `apvm wp run`: one WP-CLI command on the selected sites, the arguments
//! after `--` taken verbatim (plan §5.3, §6.12, P9.2).
//!
//! ```text
//! apvm wp run TARGETS [--timeout <SECS>] [-y] [--json] [-j <N>] [--lock-wait <SECS>] -- <WP-CLI ARGS>…
//!
//! Resolving ─ inventory, targets, arguments (classified: refused ► exit), --timeout
//! Confirming ─ read-only ─────────────────────────────► run
//!            ─ may-write, -y ──────────────────────────► run
//!            ─ may-write, terminal: ask; declined ─────► "Aborted. Nothing changed." (exit 0)
//!            ─ may-write, no terminal ─────────────────► confirmation_required
//!              (asking, or refusing, warns first of sites that are one install)
//! Running   ─ SiteManager::run_wp: probe all, same-install check, lock, run, release
//! Reported  ─ one site:     WP-CLI's stdout/stderr raw, its exit status
//!           ─ several sites: one block per site (escaped), exit 0 only if all exited 0
//!           ─ --json:        one document (`"schema": 1`), same exit codes
//! ```
//!
//! **Exit codes** (plan §5.5): with one target, WP-CLI's own status (its
//! 255 arrives as 254), or 255 when apvm could not run the command
//! (refused arguments, an unknown site, SSH, probe, lock, a confirmation
//! nobody could give: [`Failure::NotRun`]). With several, 0 when every
//! site exited 0, else 1. A declined confirmation exits 0.
//!
//! Single-target output is raw by design (scripting: `apvm wp run -s shop
//! -- plugin is-active x && …`); in blocks and warnings every byte from a
//! site is escaped ([`output`]). Progress goes to stderr only on a terminal
//! when the output is passed through, so a captured stderr holds WP-CLI's
//! alone. Each run writes a log (`~/.apvm/logs/sites/<time>-run.log`).

pub mod output;

use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Duration;

use apvm_sites::ops::run::{MAX_RUN_TIMEOUT_SECS, NOT_RUN, RunReport, WpRun};
use apvm_sites::wp::classify::runs_php;
use apvm_sites::{Code, Fanout, Inventory, SiteManager, SiteReporter, TargetWarning, Targets};
use clap::Args;

use super::args::{TargetArgs, default_jobs, jobs_parser, lock_wait_parser};
use super::lifecycle::site_manager;
use super::list::{Context, finish_log, note_targets, start_log, warn_targets};
use super::render::ProgressRenderer;
use crate::commands::inventory::{
    ABORTED, Console, Failure, FlagMap, HINT, Terminal, confirm_change, count, load, name_flags,
    name_target_flags, print_json_failure,
};

/// The run log's operation name.
const OPERATION: &str = "run";

/// Where the library places a refused request, as the command's flags.
const RUN_FLAGS: &FlagMap = &[("args", "<WP-CLI ARGS>"), ("timeout", "--timeout")];

/// Arguments for `apvm wp run`.
#[derive(Args, Debug)]
pub struct WpRunArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// Seconds the command may take (1 to 1500; default: each site's
    /// command timeout, at most 1500)
    #[arg(long, value_name = "SECS", value_parser = timeout_parser)]
    timeout: Option<u32>,
    /// Run a command that may write without asking (required when stdin is
    /// not a terminal)
    #[arg(short = 'y', long)]
    yes: bool,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
    /// Sites run at once (at most 4 per server)
    #[arg(short = 'j', long, value_name = "N", default_value_t = default_jobs(), value_parser = jobs_parser)]
    jobs: NonZeroUsize,
    /// Seconds to wait for a site another run is changing (its site lock)
    #[arg(long, value_name = "SECS", default_value = "60", value_parser = lock_wait_parser)]
    lock_wait: Duration,
    /// WP-CLI's command and arguments, after `--`, taken verbatim
    /// (`-- option get siteurl`)
    #[arg(last = true, required = true, value_name = "WP-CLI ARGS")]
    args: Vec<String>,
}

/// Read `--timeout`: whole seconds from 1 to [`MAX_RUN_TIMEOUT_SECS`]
/// (a `wp run` ends before its site lock may be taken over as stale).
///
/// # Arguments
///
/// * `text` - The value typed
///
/// # Errors
///
/// A message clap shows when it is not one (exit 2).
fn timeout_parser(text: &str) -> Result<u32, String> {
    text.parse::<u32>()
        .ok()
        .filter(|secs| (1..=MAX_RUN_TIMEOUT_SECS).contains(secs))
        .ok_or_else(|| {
            format!(
                "must be a whole number of seconds from 1 to {MAX_RUN_TIMEOUT_SECS} (a wp run \
                 ends before its site lock may be taken over as stale)"
            )
        })
}

/// What runs the command: [`SiteManager`] over SSH, a fake in tests.
pub trait Engine {
    /// Run `run` on `targets` ([`SiteManager::run_wp`]).
    ///
    /// # Errors
    ///
    /// The library's refusal (bad targets, writes not allowed); nothing
    /// is reached then.
    async fn run(
        &self,
        targets: &Targets,
        run: WpRun,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<RunReport>;
}

impl Engine for SiteManager {
    async fn run(
        &self,
        targets: &Targets,
        run: WpRun,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<RunReport> {
        self.run_wp(targets, run, reporter).await
    }
}

/// Where raw bytes go: WP-CLI's own stdout and stderr, passed through
/// untouched for one target. Injected so tests capture them.
pub struct Raw<'a> {
    /// Receives WP-CLI's stdout.
    pub out: &'a mut dyn FnMut(&[u8]),
    /// Receives WP-CLI's stderr.
    pub err: &'a mut dyn FnMut(&[u8]),
}

/// How many sites the run is about, which decides the exit codes and the
/// output (plan §5.5, §6.12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// One site: raw output, WP-CLI's status, 255 when not run.
    One,
    /// Any other number: blocks, 0 or 1.
    Several,
}

impl Scope {
    /// The scope of `sites` resolved sites.
    ///
    /// # Arguments
    ///
    /// * `sites` - How many sites were selected
    pub fn of_count(sites: usize) -> Self {
        if sites == 1 { Self::One } else { Self::Several }
    }

    /// The scope the flags name before the inventory is read (a failure
    /// then still needs an exit code): one site id and nothing else.
    ///
    /// # Arguments
    ///
    /// * `targets` - The target flags
    pub fn of_typed(targets: &TargetArgs) -> Self {
        let one = targets.sites.len() == 1
            && targets.groups.is_empty()
            && targets.servers.is_empty()
            && !targets.all_sites;
        if one { Self::One } else { Self::Several }
    }

    /// `failure` as this scope reports it: on one site, apvm could not run
    /// the command (exit 255); otherwise as is.
    ///
    /// # Arguments
    ///
    /// * `failure` - Why the run did not happen
    pub fn fail(self, failure: Failure) -> Failure {
        match self {
            Self::One => failure.not_run(),
            Self::Several => failure,
        }
    }
}

impl WpRunArgs {
    /// `failure`, which stopped the command before it started, as the typed
    /// targets report it ([`Scope::fail`]).
    ///
    /// # Arguments
    ///
    /// * `failure` - Why the command did not start
    pub fn not_started(&self, failure: Failure) -> Failure {
        Scope::of_typed(&self.targets).fail(failure)
    }

    /// Run `apvm wp run` on the real terminal, over SSH.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///
    /// # Errors
    ///
    /// The command's [`Failure`] (with `--json`, also printed as a JSON
    /// document unless the report already was).
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        use std::io::{IsTerminal, Write};
        let mut terminal = Terminal::new();
        let console = &mut terminal.console();
        let mut out = |bytes: &[u8]| {
            let _ = std::io::stdout().write_all(bytes);
        };
        let mut err = |bytes: &[u8]| {
            let _ = std::io::stderr().write_all(bytes);
        };
        let raw = &mut Raw {
            out: &mut out,
            err: &mut err,
        };
        // Passed-through output keeps stderr WP-CLI's own: progress only
        // where it is redrawn and cleared (a terminal).
        let progress = |passthrough: bool| {
            ProgressRenderer::stderr(passthrough && !std::io::stderr().is_terminal())
        };
        let engine =
            |inventory| site_manager(inventory, context, control_dir, self.jobs, self.lock_wait);
        let result = self.run(context, console, raw, progress, engine).await;
        print_json_failure(&result, self.json, console);
        result
    }

    /// Run the command with all I/O through `console` and `raw`.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory and log directory
    /// * `console` - Where text, warnings and the question go
    /// * `raw` - Where one site's output is passed through
    /// * `progress` - Makes the progress reporter (`true`: the output is
    ///   passed through)
    /// * `engine` - Makes the engine from the loaded inventory
    ///
    /// # Errors
    ///
    /// A refusal before any site is reached (inventory, targets,
    /// arguments, `--timeout`, no confirmation); after the report,
    /// [`Failure::Passthrough`] or [`Failure::NotRun`] (one site) or
    /// [`Failure::NotDone`] (several) when the command did not exit 0
    /// everywhere. On one site every refusal is [`Failure::NotRun`].
    pub async fn run<E: Engine, P: SiteReporter>(
        &self,
        context: &Context<'_>,
        console: &mut Console<'_>,
        raw: &mut Raw<'_>,
        progress: impl FnOnce(bool) -> P,
        engine: impl FnOnce(Inventory) -> E,
    ) -> Result<(), Failure> {
        let typed = Scope::of_typed(&self.targets);
        let inventory = load(context.inventory, console).map_err(|f| typed.fail(f))?;
        let targets = self.targets.targets();
        let resolved = inventory
            .resolve_targets(&targets)
            .map_err(|error| typed.fail(name_target_flags(error, 0)))?;
        let scope = Scope::of_count(resolved.sites.len());
        if self.json {
            warn_targets(&resolved.warnings, console);
        } else {
            // Same-install warnings wait for the probes (output::notes).
            for warning in resolved.warnings.iter().filter(|w| !output::deferred(w)) {
                console.warn(&warning.to_string());
            }
        }
        // A failure's document has no `warnings`: its notices hold them.
        let fail = |failure, console: &mut Console<'_>| {
            note_targets(&resolved.warnings, console);
            scope.fail(failure)
        };
        let request = self.request().map_err(|f| fail(f, console))?;
        let ids: Vec<&str> = resolved.sites.iter().map(|site| site.id.as_str()).collect();
        let consent = self
            .confirmed(&request, &ids, &resolved.warnings, console)
            .map_err(|f| fail(f, console))?;
        if consent == Consent::Declined {
            note_targets(&resolved.warnings, console);
            return self.aborted(console);
        }
        let warnings = end_warnings(&resolved.warnings, consent, self.json);
        let engine = engine(inventory);
        let progress = progress(scope == Scope::One && !self.json);
        let log = start_log(context.log_dir, OPERATION, console);
        let report = {
            let mut reporters: Vec<&dyn SiteReporter> = vec![&progress];
            if let Some(log) = &log {
                reporters.push(log);
            }
            let reporter = Fanout::new(reporters);
            let request = request.allow_writes(true);
            engine.run(&targets, request, &reporter).await
        };
        let log = log.and_then(|log| finish_log(log, console));
        let report = report.map_err(|error| fail(name_target_flags(error, 0), console))?;
        self.show(&report, &warnings, scope, log.as_deref(), console, raw)?;
        outcome(&report, scope, log.as_deref())
    }

    /// The request the arguments make: classified (a refused command is
    /// named at `<WP-CLI ARGS>[<i>]`), with `--timeout`.
    ///
    /// # Errors
    ///
    /// The library's refusal, named by flag.
    fn request(&self) -> Result<WpRun, Failure> {
        let run = WpRun::new(&self.args).map_err(|error| name_flags(error, RUN_FLAGS))?;
        match self.timeout {
            Some(secs) => run
                .with_timeout(secs)
                .map_err(|error| name_flags(error, RUN_FLAGS)),
            None => Ok(run),
        }
    }

    /// Whether the command may run: a read-only one always; a may-write
    /// one with `-y`, or when the person at the terminal says yes (the
    /// question names the targets and goes to stderr, so stdout stays the
    /// command's). Before the question (or the refusal without a
    /// terminal), sites that are one WordPress install are warned about:
    /// the command runs once per site there, which the answer must weigh
    /// (with `--json`, [`Self::run`] warned already).
    ///
    /// # Arguments
    ///
    /// * `request` - The command
    /// * `sites` - The selected sites' ids
    /// * `warnings` - What to know about the selection of sites
    /// * `console` - Where to warn and ask
    ///
    /// # Errors
    ///
    /// [`Failure::ConfirmationRequired`] without a terminal;
    /// [`Failure::Prompt`] when the prompt fails.
    fn confirmed(
        &self,
        request: &WpRun,
        sites: &[&str],
        warnings: &[TargetWarning],
        console: &mut Console<'_>,
    ) -> Result<Consent, Failure> {
        if !request.classification().needs_confirmation() || self.yes {
            return Ok(Consent::NotAsked);
        }
        if !self.json {
            for warning in warnings.iter().filter(|w| output::deferred(w)) {
                console.warn(&warning.to_string());
            }
        }
        let question = question(request, sites);
        let given = confirm_change(console, false, &question, || refusal(request))?;
        Ok(if given {
            Consent::Given
        } else {
            Consent::Declined
        })
    }

    /// Report a declined confirmation: nothing ran (exit 0; with `--json`
    /// the aborted document on stdout, the message on stderr).
    ///
    /// # Errors
    ///
    /// [`Failure::Json`] when the document cannot be built.
    fn aborted(&self, console: &mut Console<'_>) -> Result<(), Failure> {
        if self.json {
            (console.err)(ABORTED);
            console.show(&output::aborted_json()?, true);
        } else {
            console.print(ABORTED);
        }
        Ok(())
    }

    /// Print the report: `--json`, one site's raw output, or the blocks.
    ///
    /// # Arguments
    ///
    /// * `report` - What happened
    /// * `warnings` - What to know about the selection of sites
    /// * `scope` - One site or several
    /// * `log` - The run log, if one was written whole
    /// * `console` - Where text and warnings go
    /// * `raw` - Where one site's output is passed through
    ///
    /// # Errors
    ///
    /// [`Failure::Json`] when the document cannot be built.
    fn show(
        &self,
        report: &RunReport,
        warnings: &[TargetWarning],
        scope: Scope,
        log: Option<&Path>,
        console: &mut Console<'_>,
        raw: &mut Raw<'_>,
    ) -> Result<(), Failure> {
        if self.json {
            let document = output::run_json(report, &self.args, warnings, log)?;
            output::advice(report, log).for_each(|line| console.note_once(HINT, &line));
            console.show(&document, true);
            return Ok(());
        }
        match scope {
            Scope::One => output::pass_through(report, console, raw),
            Scope::Several => {
                let deferred: Vec<TargetWarning> = warnings
                    .iter()
                    .filter(|w| output::deferred(w))
                    .cloned()
                    .collect();
                console.print(&output::blocks_text(report, &deferred, log));
            }
        }
        Ok(())
    }
}

/// How the confirmation of a command went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// Nobody was asked: a read-only command, or `-y`.
    NotAsked,
    /// The person at the terminal said yes (after the same-install
    /// warnings were shown).
    Given,
    /// The person at the terminal said no: nothing runs.
    Declined,
}

/// The selection warnings the report shows: all of them, except in text
/// after a question, which already showed the same-install ones
/// ([`output::deferred`]), so they are not said twice. `--json` keeps all:
/// its document is the whole record.
///
/// # Arguments
///
/// * `warnings` - What to know about the selection of sites
/// * `consent` - How the confirmation went
/// * `json` - Whether the report is a `--json` document
pub fn end_warnings(
    warnings: &[TargetWarning],
    consent: Consent,
    json: bool,
) -> Vec<TargetWarning> {
    let shown = consent == Consent::Given && !json;
    warnings
        .iter()
        .filter(|warning| !(shown && output::deferred(warning)))
        .cloned()
        .collect()
}

/// The most site ids a question names before `… and N more`.
const QUESTION_IDS: usize = 10;

/// The question a may-write command asks: `Run `wp cache flush` on 2
/// sites: shop, blog (may write)?`; `eval`/`eval-file` say they run
/// arbitrary PHP.
///
/// # Arguments
///
/// * `request` - The command
/// * `sites` - The ids of the sites it runs on
pub fn question(request: &WpRun, sites: &[&str]) -> String {
    format!(
        "Run `{}` on {}: {} ({})?",
        request.label(),
        count(sites.len(), "site"),
        ids_text(sites),
        why(request)
    )
}

/// Site ids, comma-separated, at most [`QUESTION_IDS`] of them, then
/// `and N more` (ids are allowlisted: nothing to escape).
///
/// # Arguments
///
/// * `ids` - The ids
fn ids_text(ids: &[&str]) -> String {
    let shown = ids[..ids.len().min(QUESTION_IDS)].join(", ");
    match ids.len().saturating_sub(QUESTION_IDS) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// Why nobody could be asked: the error without a terminal.
///
/// # Arguments
///
/// * `request` - The command
pub fn refusal(request: &WpRun) -> String {
    format!(
        "`{}` needs a confirmation ({}), but stdin is not a terminal: pass -y to run it",
        request.label(),
        why(request)
    )
}

/// Why a may-write command asks.
///
/// # Arguments
///
/// * `request` - The command
fn why(request: &WpRun) -> &'static str {
    if runs_php(request.args()) {
        "runs arbitrary PHP as the site's owner: it may change anything"
    } else {
        "may write"
    }
}

/// The run's exit (plan §5.5), after its report is printed.
///
/// # Arguments
///
/// * `report` - What happened
/// * `scope` - One site or several
/// * `log` - The run log, if one was written whole
///
/// # Errors
///
/// One site: [`Failure::Passthrough`] with WP-CLI's non-zero status, or
/// [`Failure::NotRun`] when the command did not run (or its end was not
/// seen). Several: [`Failure::NotDone`] unless every site exited 0.
pub fn outcome(report: &RunReport, scope: Scope, log: Option<&Path>) -> Result<(), Failure> {
    if report.ok() {
        return Ok(());
    }
    let first_error = report
        .sites
        .iter()
        .find_map(|site| site.result.as_ref().err().map(|error| (site, error)));
    match (scope, report.exit_code()) {
        (Scope::One, NOT_RUN) => {
            let (message, code) = match first_error {
                Some((site, error)) => (
                    output::site_failure(&site.site, error, log),
                    error.code.as_str(),
                ),
                None => (
                    "the command did not run".to_string(),
                    Code::OutcomeUnknown.as_str(),
                ),
            };
            Err(Failure::NotDone { message, code }.not_run())
        }
        (Scope::One, exit) => Err(Failure::Passthrough(u8::try_from(exit).unwrap_or(1))),
        (Scope::Several, _) => Err(Failure::NotDone {
            message: output::not_ok_summary(report),
            code: first_error.map_or(Code::WpCommandFailed.as_str(), |(_, error)| {
                error.code.as_str()
            }),
        }),
    }
}

#[cfg(test)]
mod tests;

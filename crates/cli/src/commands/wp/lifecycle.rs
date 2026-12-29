//! The shared plumbing of the commands that change sites (`apvm wp
//! install | activate | deactivate | uninstall | reset | delete |
//! ownership`; each
//! command builds a [`Job`] and calls [`execute`]): plan → show → confirm
//! → apply → report (plan §4.4), with one run log per run.
//!
//! ```text
//! Resolving ─ inventory, targets, request ───────► refused (exit 1, no log)
//! Planned   ─ Engine::plan (preflight + planner) ─► plan shown (text; the JSON plan with --dry-run)
//! Gate      ─ --dry-run ─ "Dry run: nothing changed (applying asks: …)." ► exit 0,
//!                         or 1 when an item is blocked / a site failed
//!           ─ needs confirmation, no -y ─ terminal: ask once; declined ► "Aborted. Nothing changed." (exit 0;
//!                                         --json: the aborted document on stdout)
//!                                       ─ no terminal ───────────────► confirmation_required (exit 1)
//! Applying  ─ build sources, no site runs a step ─ Report::of_plan (nothing built, nothing applied)
//!           ─ Engine::bind (builds `install <PLUGIN> <GIT_REF>`'s packages)
//!           ─ a reason the confirmed plan lacked (unless -y) ─ ask again (same rules)
//!           ─ Engine::apply
//! Reported  ─ result (text or --json) + the OPcache note after file changes
//!           ─ exit 0 when every item is done / no-op / skipped, else 1
//! ```
//!
//! - [`confirm`]: the confirmation rules ([`Gate`]).
//! - [`text`], [`json`]: the plan and result renderers; [`record`]: what
//!   they read of the applied plan (the library's).
//! - [`words`]: how steps, notes and warnings read (the library's, plus
//!   the WordPress user).

pub mod confirm;
pub mod json;
pub mod text;
pub mod words;

pub use apvm_sites::ops::record;

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apvm_sites::ops::model::{OperationRequest, PlanOptions};
use apvm_sites::ops::plan::{BatchPlan, Bound, Unbound, plan};
use apvm_sites::ops::report::Report;
use apvm_sites::remote::SshOptions;
use apvm_sites::{
    Fanout, Inventory, LogFileReporter, SessionOptions, SiteManager, SiteReporter, TargetWarning,
    Targets, printable,
};

use self::confirm::{Confirmation, Gate, reconfirm};
use self::record::PlanRecord;
use self::text::{PlanParts, Users};
use self::words::SiteUser;
use super::args::RunArgs;
use super::install::json::{BuildRecord, InstallFields};
use super::list::{Context, finish_log, note_targets, start_log, warn_targets};
use super::render::ProgressRenderer;
use crate::commands::inventory::{
    ABORTED, Console, Failure, FlagMap, HINT, Terminal, confirm_change, load, name_flags,
    name_target_flags, print_json_failure,
};

/// What a command adds to its run besides the [`Job`] (`install --zip`'s
/// packages): warnings for the `--json` document, already shown on stderr
/// (in the report's top-level `warnings`, after the selection's and the
/// plan's; in the `notices` of a document without that field, see
/// [`note_warnings`]), and lines written at the start of the run log. Empty
/// for the other commands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunNotes {
    /// The warnings.
    pub warnings: Vec<RunWarning>,
    /// The run log's lines (escaped by the log).
    pub log: Vec<String>,
}

/// A warning about the run's input (a package, an ignored `--ver`), as
/// `--json` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunWarning {
    /// Its stable kind (`package_symlinks`, …).
    pub kind: &'static str,
    /// The local file it is about, as given (raw), if any.
    pub file: Option<String>,
    /// In words (escaped).
    pub message: String,
}

impl RunWarning {
    /// One line for a terminal, as a notice has it too: the message, after
    /// the escaped file when it is about one.
    pub fn line(&self) -> String {
        match &self.file {
            Some(file) => format!("{}: {}", printable(file), self.message),
            None => self.message.clone(),
        }
    }
}

/// What a lifecycle command asks for.
#[derive(Debug, Clone)]
pub struct Job<'a> {
    /// The operation.
    pub request: OperationRequest,
    /// Run options that change what is allowed (`--allow-file-mods`).
    pub options: PlanOptions,
    /// The sites.
    pub targets: Targets,
    /// `--dry-run`, `-y`, `--json`, `-j`, `--lock-wait`.
    pub run: RunArgs,
    /// The library's input locations, as the command's flags
    /// ([`name_flags`]: `project` → `--project`).
    pub flags: &'a FlagMap,
}

/// Where the library places refused plugin selections, as the flags of
/// every lifecycle command ([`name_flags`]).
pub const PLUGIN_FLAGS: &FlagMap = &[("plugins", "<SLUG>"), ("project", "--project")];

/// Writes a line to the run log as soon as it is called (nowhere without a
/// log), so that a run interrupted right after it still has the line.
pub type Note<'a> = &'a dyn Fn(&str);

/// What plans and applies: [`SiteManager`] on the real sites, a fake in
/// tests.
pub trait Engine {
    /// Preflight the targets and plan (plan §4.4 Preflight → Planned).
    ///
    /// # Errors
    ///
    /// The library's refusal (bad targets, a request no site can satisfy).
    async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>>;

    /// Give a confirmed plan its packages (plan §4.4 Binding).
    ///
    /// # Arguments
    ///
    /// * `plan` - The confirmed plan
    /// * `note` - Writes a line to the run log at once ([`Note`])
    ///
    /// # Errors
    ///
    /// Why it cannot be bound.
    async fn bind(
        &self,
        plan: BatchPlan<Unbound>,
        note: Note<'_>,
    ) -> Result<BatchPlan<Bound>, Failure>;

    /// Apply a bound plan (plan §4.4 Applying).
    async fn apply(&self, plan: BatchPlan<Bound>, reporter: &dyn SiteReporter) -> Report;

    /// Take what the run's `--json` document tells of its build (`wp
    /// install <PLUGIN> <GIT_REF>`), however far the run went; nothing by
    /// default.
    fn take_build(&self) -> BuildRecord {
        BuildRecord::default()
    }
}

/// The real [`Engine`]: a [`SiteManager`] over SSH. It binds plans without
/// building: the lifecycle verbs have no package sources, and `wp install
/// --zip`'s are inspected before planning (P8.3); `wp install <PLUGIN>
/// <GIT_REF>` wraps it in an engine that builds when binding (P8.6,
/// [`execute_with`]'s `wrap`).
pub struct ManagerEngine(SiteManager);

impl ManagerEngine {
    /// A manager of `inventory`'s sites: strict host keys, shared
    /// connections in `control_dir` (or `/tmp/apvm-mux-<uid>` when too
    /// long for a socket), `jobs` sites at once, waiting up to `lock_wait`
    /// for a busy site lock.
    ///
    /// # Arguments
    ///
    /// * `inventory` - The inventory
    /// * `context` - The plugin hints
    /// * `control_dir` - Where shared connections' sockets go
    /// * `jobs` - Sites at once
    /// * `lock_wait` - How long to wait for a busy site lock
    pub fn new(
        inventory: Inventory,
        context: &Context<'_>,
        control_dir: &Path,
        jobs: NonZeroUsize,
        lock_wait: Duration,
    ) -> Self {
        Self(site_manager(
            inventory,
            context,
            control_dir,
            jobs,
            lock_wait,
        ))
    }
}

/// A manager of `inventory`'s sites over SSH: strict host keys, shared
/// connections in `control_dir` (or `/tmp/apvm-mux-<uid>` when too long
/// for a socket), `jobs` sites at once, waiting up to `lock_wait` for a
/// busy site lock (also `apvm wp run`'s).
///
/// # Arguments
///
/// * `inventory` - The inventory
/// * `context` - The plugin hints
/// * `control_dir` - Where shared connections' sockets go
/// * `jobs` - Sites at once
/// * `lock_wait` - How long to wait for a busy site lock
pub fn site_manager(
    inventory: Inventory,
    context: &Context<'_>,
    control_dir: &Path,
    jobs: NonZeroUsize,
    lock_wait: Duration,
) -> SiteManager {
    let ssh = SshOptions::new()
        .with_control_dir(control_dir)
        .with_tmp_control_fallback();
    let options = SessionOptions::new(ssh)
        .with_jobs(jobs)
        .with_lock_wait(lock_wait);
    SiteManager::new(inventory, context.hints.clone(), options)
}

impl Engine for ManagerEngine {
    async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        self.0.plan(request, options, targets, reporter).await
    }

    async fn bind(
        &self,
        plan: BatchPlan<Unbound>,
        _note: Note<'_>,
    ) -> Result<BatchPlan<Bound>, Failure> {
        Ok(plan.bind(Vec::new())?)
    }

    async fn apply(&self, plan: BatchPlan<Bound>, reporter: &dyn SiteReporter) -> Report {
        self.0.apply(plan, reporter).await
    }
}

/// Run `job` on the real terminal, over SSH.
///
/// # Arguments
///
/// * `job` - What to do
/// * `context` - The inventory, log directory and hints
/// * `control_dir` - Where shared connections' sockets go
///
/// # Errors
///
/// The run's [`Failure`] (with `--json`, also printed as a JSON document
/// unless the report already was).
pub async fn execute(
    job: Job<'_>,
    context: &Context<'_>,
    control_dir: &Path,
) -> Result<(), Failure> {
    let notes = RunNotes::default();
    execute_with(job, &notes, context, control_dir, |engine| engine).await
}

/// [`execute`] with what the command adds to the run ([`RunNotes`]), on
/// the engine `wrap` makes of the real one.
///
/// # Arguments
///
/// * `job` - What to do
/// * `notes` - The run's own warnings and run log lines
/// * `context` - The inventory, log directory and hints
/// * `control_dir` - Where shared connections' sockets go
/// * `wrap` - The engine to run on, made of the real one (the identity,
///   or `wp install`'s building engine)
///
/// # Errors
///
/// [`execute`]'s.
pub async fn execute_with<E: Engine>(
    job: Job<'_>,
    notes: &RunNotes,
    context: &Context<'_>,
    control_dir: &Path,
    wrap: impl FnOnce(ManagerEngine) -> E,
) -> Result<(), Failure> {
    let progress = ProgressRenderer::stderr(false);
    let mut terminal = Terminal::new();
    let console = &mut terminal.console();
    let RunArgs {
        json,
        jobs,
        lock_wait,
        ..
    } = job.run;
    let engine = |inventory| {
        wrap(ManagerEngine::new(
            inventory,
            context,
            control_dir,
            jobs,
            lock_wait,
        ))
    };
    let result = run_with(job, notes, context, console, &progress, engine).await;
    print_json_failure(&result, json, console);
    result
}

/// Run the `job` a command's arguments make, or report why they make none
/// (a refused slug: exit 1, nothing reached; with `--json` also as a JSON
/// document).
///
/// # Arguments
///
/// * `job` - The job, or the arguments' refusal
/// * `json` - `--json`
/// * `context` - The inventory, log directory and hints
/// * `control_dir` - Where shared connections' sockets go
///
/// # Errors
///
/// The refusal, or [`execute`]'s.
pub async fn execute_or_refuse(
    job: Result<Job<'_>, Failure>,
    json: bool,
    context: &Context<'_>,
    control_dir: &Path,
) -> Result<(), Failure> {
    match job {
        Ok(job) => execute(job, context, control_dir).await,
        Err(failure) => refuse(failure, json, &mut Terminal::new().console()),
    }
}

/// [`execute_or_refuse`] for a job with what the command adds to the run
/// ([`RunNotes`]) and the engine to run it on ([`execute_with`]).
///
/// # Arguments
///
/// * `job` - The job, its notes and what makes its engine of the real
///   one, or why there is none
/// * `json` - `--json`
/// * `context` - The inventory, log directory and hints
/// * `control_dir` - Where shared connections' sockets go
///
/// # Errors
///
/// The refusal, or [`execute`]'s.
pub async fn execute_or_refuse_with<E: Engine, W: FnOnce(ManagerEngine) -> E>(
    job: Result<(Job<'_>, RunNotes, W), Failure>,
    json: bool,
    context: &Context<'_>,
    control_dir: &Path,
) -> Result<(), Failure> {
    match job {
        Ok((job, notes, wrap)) => execute_with(job, &notes, context, control_dir, wrap).await,
        Err(failure) => refuse(failure, json, &mut Terminal::new().console()),
    }
}

/// Report a run that ends before its job is made: refused arguments, or a
/// `--repo` clone not opened in time, with what to do about it
/// ([`text::unopened_advice`]).
/// With `--json` also as a JSON document.
///
/// # Arguments
///
/// * `failure` - Why the arguments make no job
/// * `json` - `--json`
/// * `console` - Where the advice and the document go
///
/// # Errors
///
/// Always `failure`.
pub(super) fn refuse(
    failure: Failure,
    json: bool,
    console: &mut Console<'_>,
) -> Result<(), Failure> {
    advise(&text::unopened_advice(&failure), console);
    let result = Err(failure);
    print_json_failure(&result, json, console);
    result
}

/// What a run finds out that its document tells, also when it fails.
#[derive(Default)]
struct Found {
    /// What to know about the selection of sites.
    selection: Vec<TargetWarning>,
    /// The build.
    build: BuildRecord,
}

/// How a run ended before its output.
enum Finish {
    /// `--dry-run`: the plan, its users and why applying it would ask.
    DryRun(BatchPlan<Unbound>, Users, Option<Confirmation>),
    /// The user declined.
    Aborted,
    /// Applied: the report and what it needs of the plan.
    Applied(Report, PlanRecord),
}

/// [`run_with`] without notes (a job alone).
///
/// # Arguments
///
/// * `job` - What to do
/// * `context` - The inventory, log directory and hints
/// * `console` - Where output, warnings and the question go
/// * `progress` - Shows the run's progress
/// * `engine` - Makes the engine from the loaded inventory
///
/// # Errors
///
/// [`run_with`]'s.
#[cfg(test)]
pub async fn run<E: Engine>(
    job: Job<'_>,
    context: &Context<'_>,
    console: &mut Console<'_>,
    progress: &dyn SiteReporter,
    engine: impl FnOnce(Inventory) -> E,
) -> Result<(), Failure> {
    run_with(
        job,
        &RunNotes::default(),
        context,
        console,
        progress,
        engine,
    )
    .await
}

/// Run `job` with all I/O through `console`; what the command adds to the
/// run ([`RunNotes`]): its log lines open the run log, its warnings join
/// the `--json` document, also when the run fails before its report.
///
/// # Arguments
///
/// * `job` - What to do
/// * `notes` - The run's own warnings and run log lines
/// * `context` - The inventory, log directory and hints
/// * `console` - Where output, warnings and the question go
/// * `progress` - Shows the run's progress
/// * `engine` - Makes the engine from the loaded inventory
///
/// # Errors
///
/// A refusal before any site is reached (inventory, targets, request; exit
/// 1); [`Failure::ConfirmationRequired`] without a terminal;
/// [`Failure::NotDone`] when an item is not done (after the report).
pub async fn run_with<E: Engine>(
    job: Job<'_>,
    notes: &RunNotes,
    context: &Context<'_>,
    console: &mut Console<'_>,
    progress: &dyn SiteReporter,
    engine: impl FnOnce(Inventory) -> E,
) -> Result<(), Failure> {
    // Filled by `until_report`, so it survives a failure.
    let mut found = Found::default();
    let ended = until_report(&job, notes, context, console, progress, engine, &mut found).await;
    let Found { selection, build } = found;
    let warnings = (&selection[..], &notes.warnings[..]);
    match ended {
        Ok((finish, log)) => report(finish, &job, warnings, &build, log.as_deref(), console),
        Err(failure) => {
            note_warnings(warnings, console);
            Err(match build.finished {
                Some(finished) => failure.after_build(finished.build),
                None => failure,
            })
        }
    }
}

/// Keep the run's warnings as notices, for a `--json` document that has no
/// `warnings` field (a failure, an aborted run). Nothing is printed: stderr
/// has them already, in the same words ([`RunWarning::line`]) but for a secret
/// that they may not repeat.
///
/// # Arguments
///
/// * `(targets, own)` - What to know about the selection of sites, and the
///   run's own warnings ([`RunNotes::warnings`])
/// * `console` - Keeps them
fn note_warnings((targets, own): (&[TargetWarning], &[RunWarning]), console: &mut Console<'_>) {
    note_targets(targets, console);
    for warning in own {
        console.note(warning.kind, &warning.line());
    }
}

/// Keep the text output's advice as notices for a `--json` document, each
/// once.
///
/// # Arguments
///
/// * `advice` - From [`text::plan_advice`] or [`text::result_advice`]
/// * `console` - Keeps it
fn note_advice(advice: &[text::Advice], console: &mut Console<'_>) {
    for (kind, message) in advice {
        console.note_once(kind, message);
    }
}

/// [`run_with`] up to its report. A run that fails once its log is open
/// ends the log with the failure and names it: `Log: <path>` on stderr, a
/// `run_log` notice for `--json`; what to do about it comes first ([`advise`]).
///
/// # Arguments
///
/// [`run_with`]'s, and `found`, filled as soon as each part is known; the
/// build's notices go to `console`.
///
/// # Returns
///
/// How the run ended, and the run log if one was written whole.
///
/// # Errors
///
/// [`run_with`]'s before the report.
async fn until_report<E: Engine>(
    job: &Job<'_>,
    notes: &RunNotes,
    context: &Context<'_>,
    console: &mut Console<'_>,
    progress: &dyn SiteReporter,
    engine: impl FnOnce(Inventory) -> E,
    found: &mut Found,
) -> Result<(Finish, Option<PathBuf>), Failure> {
    let inventory = load(context.inventory, console)?;
    let resolved = inventory
        .resolve_targets(&job.targets)
        .map_err(|error| name_target_flags(error, 0))?;
    warn_targets(&resolved.warnings, console);
    found.selection = resolved.warnings;
    check_request(job, context)?;
    let engine = engine(inventory);
    let log = start_log(context.log_dir, job.request.kind().as_str(), console);
    if let Some(log) = &log {
        notes.log.iter().for_each(|line| log.note(line));
    }
    let finish = {
        let mut reporters: Vec<&dyn SiteReporter> = vec![progress];
        if let Some(log) = &log {
            reporters.push(log);
        }
        let reporter = Fanout::new(reporters);
        plan_and_apply(job, &engine, console, &reporter, log.as_ref()).await
    };
    found.build = engine.take_build();
    console.notices.append(&mut found.build.notices);
    if let (Some(log), Some(line)) = (&log, end_note(&finish)) {
        log.note(&line);
    }
    if let Err(failure) = &finish {
        advise(&text::failure_advice(failure), console);
    }
    let log = log.and_then(|log| finish_log(log, console));
    if let (Err(_), Some(path)) = (&finish, &log) {
        (console.err)(&failure_log_line(path));
        console.note("run_log", &path.display().to_string());
    }
    Ok((finish?, log))
}

/// Show `advice` on stderr, and keep it for the `--json` document.
///
/// # Arguments
///
/// * `advice` - From [`text::failure_advice`] or [`text::unopened_advice`]
/// * `console` - Shows and keeps it
fn advise(advice: &[text::Advice], console: &mut Console<'_>) {
    for (_, message) in advice {
        (console.err)(&format!("{message}\n"));
    }
    note_advice(advice, console);
}

/// The run log's last line, which tells a run that ended before its apply
/// from one that was interrupted: [`failure_note`], `dry run: nothing
/// changed` or `declined: nothing changed` (at any question about the plan).
///
/// # Arguments
///
/// * `finish` - How the run ended
///
/// # Returns
///
/// `None` for an applied run, whose log ends with its last pass.
fn end_note(finish: &Result<Finish, Failure>) -> Option<String> {
    match finish {
        Err(failure) => Some(failure_note(failure)),
        Ok(Finish::DryRun(..)) => Some("dry run: nothing changed".into()),
        Ok(Finish::Aborted) => Some("declined: nothing changed".into()),
        Ok(Finish::Applied(..)) => None,
    }
}

/// The run log's last line for a run that failed before its report (a
/// refused plan, a failed build, no confirmation): `failed:
/// <code>: <message>` (the log escapes it, so a multi-line message stays
/// one line). The message is the terminal's without what the user can do next,
/// but the fixed one of a [`Failure::Redacted`]: the log is kept, and its error
/// may quote a token.
///
/// # Arguments
///
/// * `failure` - Why the run ended
fn failure_note(failure: &Failure) -> String {
    match failure {
        Failure::Refused(inner)
        | Failure::NotRun(inner)
        | Failure::AfterBuild { failure: inner, .. }
        | Failure::Advised { failure: inner, .. } => failure_note(inner),
        Failure::Redacted { message, .. } => format!("failed: {}: {message}", failure.code()),
        Failure::Core(error) => format!("failed: {}: {error}", failure.code()),
        _ => format!("failed: {}: {failure}", failure.code()),
    }
}

/// Where such a failed run's log is, for stderr: `Log: <path>` (escaped),
/// as the report's summary names it.
///
/// # Arguments
///
/// * `path` - The run log
fn failure_log_line(path: &Path) -> String {
    format!("Log: {}\n", printable(&path.display().to_string()))
}

/// Refuse a request no site can satisfy (an unknown project, no slug)
/// before a run log is opened or any site is reached: the library's pure
/// planner over no sites, its refusal named by the command's flags.
///
/// # Arguments
///
/// * `job` - What to do
/// * `context` - The plugin hints
///
/// # Errors
///
/// The planner's refusal ([`name_flags`]).
fn check_request(job: &Job<'_>, context: &Context<'_>) -> Result<(), Failure> {
    plan(job.request.clone(), job.options, context.hints, &[])
        .map(drop)
        .map_err(|error| name_flags(error, job.flags))
}

/// Plan, show the plan, pass the gate, apply.
///
/// # Arguments
///
/// * `job` - What to do
/// * `engine` - Plans and applies
/// * `console` - Where the plan and the question go
/// * `reporter` - Receives the events
/// * `run_log` - The run log, if one is written ([`Engine::bind`] writes
///   its own lines there)
///
/// # Errors
///
/// The planner's refusal (named by flag); those of [`confirm_change`];
/// [`Engine::bind`]'s.
async fn plan_and_apply<E: Engine>(
    job: &Job<'_>,
    engine: &E,
    console: &mut Console<'_>,
    reporter: &dyn SiteReporter,
    run_log: Option<&LogFileReporter>,
) -> Result<Finish, Failure> {
    let log = run_log.map(LogFileReporter::path);
    let plan = engine
        .plan(job.request.clone(), job.options, &job.targets, reporter)
        .await
        .map_err(|error| name_flags(error, job.flags))?;
    let users = users_of(&plan);
    let confirmation = Confirmation::of(&plan);
    let shown = text::plan_text(PlanParts::of(&plan), &users, log);
    if !job.run.json {
        console.print(&shown);
    }
    let confirmed = match Gate::of(confirmation.clone(), job.run.dry_run, job.run.yes) {
        Gate::DryRun => return Ok(Finish::DryRun(plan, users, confirmation)),
        Gate::Ask(confirmation) => {
            if !ask(console, job.run.json, &shown, &confirmation)? {
                return Ok(Finish::Aborted);
            }
            Some(confirmation)
        }
        Gate::Apply => None,
    };
    if awaits_no_build(&plan) {
        let report = apvm_core::deploy::unapplied(&plan, reporter);
        return Ok(Finish::Applied(report, PlanRecord::of(&plan)));
    }
    let note = |line: &str| {
        if let Some(run_log) = run_log {
            run_log.note(line);
        }
    };
    let bound = engine.bind(plan, &note).await?;
    if !confirm_bound(&bound, confirmed.as_ref(), job, console, log)? {
        return Ok(Finish::Aborted);
    }
    let record = PlanRecord::of(&bound);
    Ok(Finish::Applied(engine.apply(bound, reporter).await, record))
}

/// Whether `plan` waits for a build no site needs: it has build sources
/// (`wp install <PLUGIN> <GIT_REF>`) and no site runs a step (all items
/// skipped or blocked, no site reached). Such a plan is reported as
/// planned, without building, binding or applying (plan P8.5's stepwise
/// recipe; what [`SiteManager::apply`] reports for step-less sites). Plans
/// without build sources bind and apply as always.
///
/// # Arguments
///
/// * `plan` - The confirmed plan
fn awaits_no_build(plan: &BatchPlan<Unbound>) -> bool {
    plan.pending().next().is_some() && !apvm_core::deploy::runs_steps(plan)
}

/// Ask again when binding gave the plan a confirmation reason the
/// confirmed plan lacked ([`reconfirm`]): show the bound plan, then ask
/// (same rules: no terminal → `confirmation_required`).
///
/// # Arguments
///
/// * `bound` - The bound plan
/// * `confirmed` - What the user confirmed before binding, if anything
/// * `job` - What to do (`-y`, `--json`)
/// * `console` - Where the plan and the question go
/// * `log` - The run log's path, if one is written
///
/// # Returns
///
/// Whether to go ahead (`true` when nothing new asks).
///
/// # Errors
///
/// Those of [`confirm_change`].
fn confirm_bound(
    bound: &BatchPlan<Bound>,
    confirmed: Option<&Confirmation>,
    job: &Job<'_>,
    console: &mut Console<'_>,
    log: Option<&Path>,
) -> Result<bool, Failure> {
    let Some(again) = reconfirm(confirmed, Confirmation::of(bound), job.run.yes) else {
        return Ok(true);
    };
    let changed = text::plan_text(PlanParts::of(bound), &users_of(bound), log);
    let shown = format!(
        "\nThe plan changed once its packages were ready ({}):\n{changed}",
        again.reasons_text()
    );
    if !job.run.json {
        console.print(&shown);
    }
    ask(console, job.run.json, &shown, &again)
}

/// Ask whether to apply what `confirmation` describes; with `--json` the
/// plan `shown` goes to stderr first (stdout holds only the JSON
/// document, and the person sees what they confirm where the question
/// goes).
///
/// # Arguments
///
/// * `console` - Where the plan and the question go
/// * `json` - `--json`
/// * `shown` - The plan the question is about, in text
/// * `confirmation` - What applying changes, and why it asks
///
/// # Errors
///
/// Those of [`confirm_change`] (no terminal: `confirmation_required`).
fn ask(
    console: &mut Console<'_>,
    json: bool,
    shown: &str,
    confirmation: &Confirmation,
) -> Result<bool, Failure> {
    if json {
        (console.err)(shown);
    }
    let refusal = || confirmation.refusal();
    confirm_change(console, false, &confirmation.question(), refusal)
}

/// Print how the run ended and decide its exit.
///
/// # Arguments
///
/// * `finish` - How it ended
/// * `job` - What was asked
/// * `warnings` - What to know about the selection of sites, then the
///   run's own ([`RunNotes::warnings`])
/// * `build` - An install's build
/// * `log` - The run log, if one was written whole
/// * `console` - Where it goes
///
/// # Errors
///
/// [`Failure::NotDone`] when an item is blocked (dry run) or not done, or
/// a site failed; [`Failure::Json`] when a document cannot be built.
fn report(
    finish: Finish,
    job: &Job<'_>,
    warnings: (&[TargetWarning], &[RunWarning]),
    build: &BuildRecord,
    log: Option<&Path>,
    console: &mut Console<'_>,
) -> Result<(), Failure> {
    let json = job.run.json;
    let install = || InstallFields::of(&job.request, build);
    match finish {
        Finish::Aborted if json => {
            (console.err)(ABORTED);
            note_warnings(warnings, console);
            let built = build.finished.as_ref().map(|finished| &finished.build);
            console.show(&json::aborted_json(job.request.kind(), built)?, true);
        }
        Finish::Aborted => console.print(ABORTED),
        Finish::DryRun(plan, users, confirmation) => {
            if json {
                let parts = PlanParts::of(&plan);
                let document = json::plan_document(
                    plan.kind(),
                    parts,
                    &users,
                    confirmation.as_ref(),
                    warnings,
                    log,
                    install(),
                )?;
                note_advice(&text::plan_advice(parts, log), console);
                console.show(&document, true);
            } else {
                console.print(&text::dry_run_footer(confirmation.as_ref()));
            }
            if let Some((message, code)) = text::not_plannable(PlanParts::of(&plan)) {
                return Err(Failure::NotDone {
                    message: format!("dry run: {message}"),
                    code: code.as_str(),
                });
            }
        }
        Finish::Applied(report, plan) => {
            let opcache = text::opcache_note(&report);
            if json {
                let document = json::result_document(&report, &plan, warnings, log, install())?;
                note_advice(&text::result_advice(&report, log), console);
                if let Some(note) = opcache {
                    console.note_once(HINT, note.trim_end());
                }
                console.show(&document, true);
            } else {
                console.print(&format!("\n{}", text::result_text(&report, &plan, log)));
                if let Some(note) = opcache {
                    console.print(note);
                }
            }
            if let Some((message, code)) = text::not_done(&report) {
                return Err(Failure::NotDone {
                    message,
                    code: code.as_str(),
                });
            }
        }
    }
    Ok(())
}

/// Each planned site's WordPress user, as the plan's probe found it.
///
/// # Arguments
///
/// * `plan` - The plan
fn users_of<S>(plan: &BatchPlan<S>) -> Users {
    plan.sites()
        .iter()
        .filter_map(|site| {
            let user = plan.wp_user(&site.site).and_then(SiteUser::of)?;
            Some((site.site.clone(), user))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod tests;

//! `apvm wp install <PLUGIN> <GIT_REF>`: install an apvm build (plan §5.3,
//! §6.7, §6.9, P8.6), the stepwise flow of P8.5 inside the lifecycle:
//!
//! ```text
//! declared_packages (variant rules, apvm's registry; before any site)
//!   → plan → confirm
//!   → no site runs a step: reported as planned, nothing built
//!   → apvm instance (config, token, cache) → build_package (spinner;
//!     cache-aware, or never cached from a --repo clone or a --from-repo
//!     repository; private temp dir; code its source does not trust, such
//!     as a fork PR, a clone of another origin or another owner's
//!     repository, asks [y/N] first unless --trust-fork:
//!     [`build_approved`]; in a container with --container or by config) → bind
//!   → a reason binding added: ask again (lifecycle) → apply → temp dir removed
//! ```
//!
//! [`BuildEngine`] wraps the sites' engine: its `bind` builds (only when
//! the plan has build sources, so `--zip` alone never builds) and keeps
//! the built zips until the apply ends. [`Packager`] is the build: apvm's
//! ([`ApvmPackager`], which makes the apvm instance only then) or a fake
//! in tests.
//!
//! The approval question is asked while binding, so after the plan's
//! confirmation and before any site is locked (locks are taken in the
//! apply), only when stdin and stderr are terminals (else the build is
//! refused, `not_approved`, naming `--trust-fork`); `-y` answers the
//! plan's question, never this one.

use std::cell::RefCell;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;

use apvm_core::build::progress::{BuildEvent, ClosureReporter};
use apvm_core::projects::ProjectRegistry;
use apvm_core::{
    Advisor, Apvm, BuildLimits, BuildPackageRequest, BuiltPackages, ForkApproval, License,
    LocalOrigin, LocalSource,
};
use apvm_sites::ops::model::{OperationRequest, PackageSource, PlanOptions};
use apvm_sites::ops::plan::{BatchPlan, Bound, Unbound};
use apvm_sites::ops::report::Report;
use apvm_sites::{SiteReporter, Targets, printable};

use super::json::{BuildRecord, CacheUse, Finished, InContainer, Source, without_directory};
use crate::commands::build::advice;
use crate::commands::build::approval::{self, Ask, Terms};
use crate::commands::build::container::{self, Placed, Recommend};
use crate::commands::build::json::BuildNotes;
use crate::commands::build::{
    OriginArgs, SourceArgs, build_spinner, build_summary, from_repo, local, shows_event,
    spinner_advice, spinner_event, spinner_reference, verbose_advice, verbose_event,
};
use crate::commands::container::ContainerSettings;
use crate::commands::inventory::Failure;
use crate::commands::wp::lifecycle::{Engine, Note, RunWarning};
use crate::status;

/// The run log's line where a build starts. Without it the log of a run
/// interrupted there would end with the planning's `pass: 1 done, 0 failed`,
/// as one interrupted at the plan's question does, though code had run.
const BUILD_STARTED: &str = "build started";

/// Kind of the warning that the config file cannot be read.
const CONFIG_UNREADABLE: &str = "config_unreadable";

/// What it says, before the reason. `--no-container` is named as it is no way
/// out: every build needs the config file ([`Connect`]).
const CONFIG_UNREADABLE_TEXT: &str = "the build will be refused until the config file is \
     repaired, with --no-container too";

/// Makes the apvm instance a build needs (loads the config, resolves the
/// GitHub token, opens the cache): called only once a build runs, so a
/// dry run, a refusal or a plan no site acts on never pays for it.
pub type Connect = Box<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Apvm, Failure>>>>>;

/// Reads the cache directory from the config: called only for a build with
/// `--license`, as a plan needs no config otherwise.
pub type CacheDir = Box<dyn Fn() -> Result<PathBuf, Failure>>;

/// Reads from the config file whether builds run in a container, and with which
/// engine: called before the plan, which shows it, for every build. Its
/// failure stops the build, not the plan ([`ApvmPackager::placed`]).
pub type Containers = Box<dyn Fn() -> Result<ContainerSettings, Failure>>;

/// Where an install's build runs, fixed before the plan.
#[derive(Debug)]
pub struct Place {
    /// Where, as far as it is known.
    pub placed: Placed,
    /// Tells about a build on this system.
    pub advisor: Advisor,
    /// Why the config file, which every build needs, could not be read.
    pub unreadable: Option<Failure>,
    /// Whether that file alone would tell where it is built.
    pub is_unknown: bool,
}

/// What `apvm wp install <PLUGIN> <GIT_REF>` needs besides the sites.
pub struct BuildContext {
    /// The license file, read only for `--license`. A default license beside
    /// it is only looked for, to tell that it is not used.
    pub licenses: PathBuf,
    /// Where builds are cached, which must hold no license.
    pub cache_dir: CacheDir,
    /// What the config file says about containers.
    pub containers: Containers,
    /// Tells whether apvm runs in a container itself, where the config file's
    /// default is not followed ([`BuildContainerArgs::place`]).
    ///
    /// [`BuildContainerArgs::place`]: container::BuildContainerArgs::place
    pub is_inside: fn() -> bool,
    /// Makes what recommends a container for a build without one.
    pub recommend: Recommend,
    /// Makes the apvm instance (its failure is the command's, `--json`
    /// included: [`Failure::unusable_config`] for the config file).
    pub connect: Connect,
    /// `--verbose`: the build's commands and output instead of a spinner.
    pub verbose: bool,
}

/// Makes the packages of a plan's build sources, after the confirmation.
pub trait Packager {
    /// What holds the packages (and their files) until the apply ends.
    type Built;

    /// Build the packages.
    ///
    /// # Arguments
    ///
    /// * `note` - Takes the build's run log lines: an approval given at the
    ///   prompt before anything of that code runs, as a run interrupted
    ///   during the build writes nothing more; its advice once it ended
    ///
    /// # Errors
    ///
    /// Why they could not be built (nothing on a site changed).
    async fn make(&self, note: Note<'_>) -> Result<Self::Built, Failure>;

    /// Bind `built` to the confirmed `plan`'s build sources.
    ///
    /// # Arguments
    ///
    /// * `built` - What [`Self::make`] made
    /// * `plan` - The confirmed plan
    ///
    /// # Errors
    ///
    /// The binding's refusal (a package that matches no source).
    fn bind(built: &Self::Built, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure>;

    /// What the run's `--json` document tells of the build; nothing by
    /// default.
    ///
    /// # Arguments
    ///
    /// * `built` - What [`Self::make`] made; `None` when it failed, or was
    ///   not called
    fn record(&self, _built: Option<&Self::Built>) -> BuildRecord {
        BuildRecord::default()
    }
}

/// The lifecycle [`Engine`] of `wp install`: `sites` plans and applies;
/// binding a plan with build sources builds them first ([`Packager`]) and
/// keeps them until the apply ends. A plan without build sources binds as
/// `sites` binds it.
pub struct BuildEngine<E, P: Packager> {
    /// Plans, binds plans without build sources, applies.
    sites: E,
    /// Builds the packages (`None`: the command has no build source).
    packager: Option<P>,
    /// The built packages, kept from the binding to the end of the apply
    /// (dropping them removes their temporary directory).
    built: RefCell<Option<P::Built>>,
    /// What the run's document tells of the build ([`Packager::record`]):
    /// what was asked for, then how it ended.
    record: RefCell<BuildRecord>,
}

impl<E: Engine, P: Packager> BuildEngine<E, P> {
    /// An engine over `sites` that builds with `packager`.
    ///
    /// # Arguments
    ///
    /// * `sites` - The sites' engine
    /// * `packager` - The build, if the command has a build source
    pub fn new(sites: E, packager: Option<P>) -> Self {
        let record = packager.as_ref().map(|packager| packager.record(None));
        Self {
            sites,
            packager,
            built: RefCell::new(None),
            record: RefCell::new(record.unwrap_or_default()),
        }
    }
}

impl<E: Engine, P: Packager> Engine for BuildEngine<E, P> {
    async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        self.sites.plan(request, options, targets, reporter).await
    }

    async fn bind(
        &self,
        plan: BatchPlan<Unbound>,
        note: Note<'_>,
    ) -> Result<BatchPlan<Bound>, Failure> {
        if plan.pending().next().is_none() {
            return self.sites.bind(plan, note).await;
        }
        let Some(packager) = &self.packager else {
            // Unreachable: only a build source makes a pending source.
            return Err(Failure::Sites(apvm_sites::Error::Internal {
                context: "binding the plan",
                reason: "it waits for a build, but none was asked for".into(),
            }));
        };
        let made = packager.make(note).await;
        // Before `P::bind`, which can fail: a build that finished is told.
        self.record.replace(packager.record(made.as_ref().ok()));
        let built = made?;
        let bound = P::bind(&built, plan)?;
        self.built.replace(Some(built));
        Ok(bound)
    }

    async fn apply(&self, plan: BatchPlan<Bound>, reporter: &dyn SiteReporter) -> Report {
        let report = self.sites.apply(plan, reporter).await;
        // The zips were uploaded during the apply: their directory goes now.
        self.built.take();
        report
    }

    fn take_build(&self) -> BuildRecord {
        self.record.take()
    }
}

/// An apvm build of one `<PLUGIN> <GIT_REF>`, shown as `apvm build` shows
/// one: a header, a spinner (or every command with `--verbose`) on stderr,
/// the resolved reference, then the summary (`Build complete`, commit,
/// version, artifacts, `Source:`). Text goes to stdout, or to stderr with
/// `--json` (stdout holds only the JSON document). The apvm instance is
/// made when the build starts ([`Connect`]).
pub struct ApvmPackager {
    /// Makes the instance.
    connect: Connect,
    /// What to build; its approval ([`approved_request`]) is the one the
    /// build starts with ([`ForkApproval::Any`]: `--trust-fork`).
    request: BuildPackageRequest,
    /// `--verbose`.
    verbose: bool,
    /// `--json`.
    json: bool,
    /// Whether it is built here only because apvm runs in a container itself
    /// ([`Placed::is_nested`]).
    is_nested: bool,
    /// Tells about a build on this system. One for all attempts, so an engine
    /// is looked for once.
    advisor: Advisor,
    /// Why the config file could not be read when the place was chosen
    /// ([`Self::placed`]).
    unreadable: RefCell<Option<Failure>>,
    /// Whether that file alone would tell where it is built.
    is_place_unknown: bool,
    /// What the build tells that no field of the document holds.
    told: BuildNotes,
}

impl ApvmPackager {
    /// The build `source` asks for.
    ///
    /// # Arguments
    ///
    /// * `context` - Makes the instance; `--verbose`
    /// * `source` - `<PLUGIN> <GIT_REF>`, `--variants`, `--ver`,
    ///   `--no-cache`
    /// * `origin` - `--trust-fork`, `--from-repo` (`--repo` is opened
    ///   first and given to [`Self::local`])
    /// * `json` - `--json`
    pub fn new(
        context: BuildContext,
        source: &SourceArgs,
        origin: &OriginArgs,
        json: bool,
    ) -> Self {
        Self {
            connect: context.connect,
            request: approved_request(source, origin),
            verbose: context.verbose,
            json,
            is_nested: false,
            advisor: Advisor::warn_only(),
            unreadable: RefCell::new(None),
            is_place_unknown: false,
            told: BuildNotes::default(),
        }
    }

    /// This packager building from the local clone `local` (`--repo`,
    /// already opened: its absolute root), or from GitHub with `None`.
    ///
    /// # Arguments
    ///
    /// * `local` - The clone, if any
    #[must_use]
    pub fn local(mut self, local: Option<LocalSource>) -> Self {
        self.request = self.request.local(local);
        self
    }

    /// This packager with other time limits for its build than the default
    /// ones.
    ///
    /// # Arguments
    ///
    /// * `limits` - `--build-timeout` and `--build-step-timeout`; each
    ///   attempt has them in full
    #[must_use]
    pub fn limits(mut self, limits: BuildLimits) -> Self {
        self.request = self.request.limits(limits);
        self
    }

    /// This packager putting `license` into the zip (`--license`, already
    /// looked up and [checked](BuildPackageRequest::check_license)), or none
    /// with `None`.
    ///
    /// # Arguments
    ///
    /// * `license` - The license, if any
    #[must_use]
    pub fn license(mut self, license: Option<License>) -> Self {
        self.request = self.request.license(license);
        self
    }

    /// This packager building where `place` says: every attempt at the same
    /// place, as the question about untrusted code was about exactly that.
    ///
    /// # Arguments
    ///
    /// * `place` - Where. With a [`Place::unreadable`] config file
    ///   [`Packager::make`] fails, even if it can be read by then: nothing is
    ///   built where nobody wanted it
    #[must_use]
    pub fn placed(mut self, place: Place) -> Self {
        self.is_place_unknown = place.is_unknown;
        self.request = self.request.container(place.placed.request);
        self.is_nested = place.placed.is_nested;
        self.advisor = place.advisor;
        self.unreadable = RefCell::new(place.unreadable);
        self
    }

    /// What tells about its build on this system.
    pub fn advisor(&self) -> &Advisor {
        &self.advisor
    }

    /// What it builds: the request the plan's `Source` line and the run
    /// log show ([`source_text`], [`Self::log_line`]).
    pub fn request(&self) -> &BuildPackageRequest {
        &self.request
    }

    /// Whether it is built in a container, as far as apvm knows.
    pub fn in_container(&self) -> InContainer {
        match self.is_place_unknown {
            true => InContainer::undecided(&self.request),
            false => InContainer::of(&self.request),
        }
    }

    /// The run log's `build:` line: [`BuildPackageRequest::log_line`], with
    /// ` container unknown` when that is all there is to say.
    pub fn log_line(&self) -> String {
        let line = self.request.log_line();
        match self.in_container() {
            InContainer::Unknown => line + " container unknown",
            _ => line,
        }
    }

    /// The warning that the config file cannot be read, which will stop the
    /// build, if so. Not after [`Packager::make`], whose failure it then was.
    ///
    /// # Returns
    ///
    /// The line for stderr, which says why, and the warning for the document
    /// and nothing else: the reason may quote a secret of that file
    /// ([`Failure::message`]).
    pub fn config_warning(&self) -> Option<(String, RunWarning)> {
        let unreadable = self.unreadable.borrow();
        let failure = unreadable.as_ref()?;
        let warning = RunWarning {
            kind: CONFIG_UNREADABLE,
            file: None,
            message: format!("{CONFIG_UNREADABLE_TEXT}: {}", failure.message()),
        };
        let reason = printable(&failure.to_string());
        Some((format!("{CONFIG_UNREADABLE_TEXT}: {reason}"), warning))
    }

    /// What an attempt does with the build's events.
    ///
    /// # Arguments
    ///
    /// * `show_reference` - As for [`Self::attempt`]
    fn events(&self, show_reference: bool) -> Events {
        Events {
            show_reference,
            suffix: reference_suffix(&self.request),
            told: self.told.clone(),
            plugin: self.request.project.clone(),
            is_nested: self.is_nested,
        }
    }

    /// One attempt at the build under `approval`, with `apvm build`'s
    /// spinner (its own, cleared when the attempt ends, even when dropped,
    /// so a question asked after it starts on a clean line) or `--verbose`
    /// reporter.
    ///
    /// # Arguments
    ///
    /// * `apvm` - The instance
    /// * `approval` - The approval of untrusted code
    /// * `show_reference` - Whether to print the resolved reference (`false`
    ///   on a retry: the first attempt printed it)
    ///
    /// # Errors
    ///
    /// The build's.
    async fn attempt(
        &self,
        apvm: &Apvm,
        approval: ForkApproval,
        show_reference: bool,
    ) -> apvm_core::Result<BuiltPackages> {
        let request = self.request.clone().fork_approval(approval);
        let request = request.advise(Some(self.advisor.clone()));
        let events = self.events(show_reference);
        if self.verbose {
            let reporter = ClosureReporter::new(move |event: &BuildEvent| {
                let show_line = |line: &str| status::print_line(line);
                events.tell(event, &verbose_event, &verbose_advice, &show_line);
            });
            return apvm.build_package(request, &reporter).await;
        }
        let spinner = ClearOnDrop(build_spinner());
        let json = self.json;
        let reporter = ClosureReporter::new({
            let sp = spinner.0.clone();
            move |event: &BuildEvent| {
                let show_event = |event: &BuildEvent, suffix: &str| {
                    let reference = |line: &str| show(json, &spinner_reference(line, suffix));
                    spinner_event(&sp, event, &reference);
                };
                let show_line = |line: &str| sp.suspend(|| status::print_line(line));
                let show_advice = |warning: &BuildEvent| spinner_advice(&sp, warning);
                events.tell(event, &show_event, &show_advice, &show_line);
            }
        });
        apvm.build_package(request, &reporter).await
    }

    /// Print `text` (a line) where this command's text goes.
    ///
    /// # Arguments
    ///
    /// * `text` - The line
    fn show(&self, text: &str) {
        show(self.json, text);
    }
}

/// What one attempt at a build tells of its events, the same whether they are
/// shown with a spinner or by `--verbose`.
struct Events {
    /// Whether the resolved reference is told ([`shows_event`]).
    show_reference: bool,
    /// What follows it ([`reference_suffix`]).
    suffix: String,
    /// Keeps what the document has no field for.
    told: BuildNotes,
    /// The plugin being built.
    plugin: String,
    /// [`Placed::is_nested`].
    is_nested: bool,
}

impl Events {
    /// Show and keep what `event` says, and what apvm has to say about it
    /// ([`advice::tell`], [`container::tell`]).
    ///
    /// # Arguments
    ///
    /// * `event` - The build's event
    /// * `show_event` - Shows an event, given what follows a reference
    /// * `show_advice` - Shows a warning of [`advice::tell`], best effort
    /// * `show_line` - Shows a line
    fn tell(
        &self,
        event: &BuildEvent,
        show_event: &dyn Fn(&BuildEvent, &str),
        show_advice: &dyn Fn(&BuildEvent),
        show_line: &dyn Fn(&str),
    ) {
        if !shows_event(self.show_reference, event) {
            return;
        }
        let told = Some(&self.told);
        self.told.keep(event, &self.suffix);
        show_event(event, &self.suffix);
        // A retry comes after a question, which had the advice
        let is_retry = !self.show_reference;
        advice::tell(&self.plugin, event, is_retry, told, show_advice);
        container::tell(event, self.is_nested, told, show_line);
    }
}

/// Print `text` on stdout, or on stderr with `--json` ([`write_shown`]).
///
/// # Arguments
///
/// * `json` - `--json`
/// * `text` - The line
fn show(json: bool, text: &str) {
    write_shown(json, text, &mut std::io::stdout(), &mut std::io::stderr());
}

/// Write `text` and a line end to `out`, or to `err` with `--json`
/// (stdout holds only the JSON document). Best effort, as `println!`
/// would be without its panic: a closed stream loses the line only.
///
/// # Arguments
///
/// * `json` - `--json`
/// * `text` - The line
/// * `out` - The command's output (stdout)
/// * `err` - The diagnostics (stderr)
fn write_shown(json: bool, text: &str, out: &mut dyn Write, err: &mut dyn Write) {
    let target: &mut dyn Write = if json { err } else { out };
    let _ = writeln!(target, "{text}").and_then(|()| target.flush());
}

/// What follows the resolved reference in a build's `Reference:` line, as
/// `apvm build` shows it ([`build::reference_suffix`]): ` (local:
/// <root>[, + uncommitted changes])` for a request with a local clone,
/// ` (repo: <owner/repo>)` (as typed) for one from another repository,
/// else nothing.
///
/// [`build::reference_suffix`]: crate::commands::build::reference_suffix
///
/// # Arguments
///
/// * `request` - The build
fn reference_suffix(request: &BuildPackageRequest) -> String {
    let local = local_origin(request);
    crate::commands::build::reference_suffix(local.as_ref(), request.from_repo.as_ref())
}

/// The local clone `request` builds from, as the outputs show it; `None`
/// without one.
///
/// # Arguments
///
/// * `request` - The build
pub fn local_origin(request: &BuildPackageRequest) -> Option<LocalOrigin> {
    request.local.as_ref().map(|source| LocalOrigin {
        repo_dir: source.repo_dir.clone(),
        uncommitted: source.uncommitted,
    })
}

/// Clears the spinner when dropped: at the build's end, whether it built
/// or failed.
struct ClearOnDrop(indicatif::ProgressBar);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.finish_and_clear();
    }
}

impl Packager for ApvmPackager {
    type Built = BuiltPackages;

    async fn make(&self, note: Note<'_>) -> Result<BuiltPackages, Failure> {
        if let Some(failure) = self.unreadable.take() {
            return Err(failure);
        }
        let apvm = (self.connect)().await?;
        let project = apvm.registry.get(&self.request.project)?;
        let registry = approval::registry_name(project);
        self.show(&format!("\n{}", build_header(&self.request)));
        note(BUILD_STARTED);
        let terms = Terms {
            trust: self.request.fork_approval == ForkApproval::Any,
            registry: &registry,
            advisor: &self.advisor,
            told: Some(&self.told),
        };
        let built = build_approved(
            terms,
            &mut approval::ask_on_terminal,
            note,
            |approval, first| self.attempt(&apvm, approval, first),
        )
        .await;
        // Logged whether it built or failed.
        (advice::log_lines(&self.told).iter()).for_each(|line| note(line));
        // The text output keeps the library's own words.
        let built = built.map_err(|failure| match self.json {
            true => without_directory(failure),
            false => failure,
        })?;
        self.show(&format!("\n{}", build_summary(built.output()).trim_end()));
        Ok(built)
    }

    fn bind(built: &BuiltPackages, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
        Ok(built.bind(plan)?)
    }

    fn record(&self, built: Option<&BuiltPackages>) -> BuildRecord {
        let plugin = &self.request.project;
        BuildRecord {
            source: Some(Source::new(&self.request, self.in_container())),
            notices: self.told.take(built.is_some()),
            finished: built.map(|built| Finished::new(plugin, built.output(), built.packages())),
        }
    }
}

/// Run `build` under the user's approval of untrusted code, as `apvm
/// build` does ([`approval::run_approved`]): first with
/// [`ForkApproval::Any`] under `--trust-fork` (never asks), else with
/// [`ForkApproval::Deny`]; a fork PR the core refuses is asked about
/// (`ask`) and, on yes, built again bound to the commit shown, `note`
/// getting `build approved: commit <sha7>` for the run log first (plan
/// S15), before that attempt starts. `-y` plays no part: only the answer or
/// `--trust-fork` approves.
///
/// # Arguments
///
/// * `terms` - What to know of the build ([`Terms`])
/// * `ask` - Asks the question ([`Ask`]; `None`: nobody can answer)
/// * `note` - Takes a run log line
/// * `build` - Runs one attempt with an approval; its `bool` is `true` on
///   the first attempt only
///
/// # Returns
///
/// The successful attempt's output.
///
/// # Errors
///
/// [`Failure::NotApproved`] (`not_approved`) when the code was not
/// approved: declined, nobody to ask (the message names `--trust-fork`),
/// no commit to bind, or changed since approved (never asked again); the
/// build's error otherwise ([`Failure::from`]).
pub async fn build_approved<T, F, Fut>(
    terms: Terms<'_>,
    ask: Ask<'_>,
    note: Note<'_>,
    mut build: F,
) -> Result<T, Failure>
where
    F: FnMut(ForkApproval, bool) -> Fut,
    Fut: Future<Output = apvm_core::Result<T>>,
{
    let attempt = |approval: ForkApproval, first: bool| {
        // Only a yes at the prompt makes a `Commit` approval here.
        if let ForkApproval::Commit(commit) = &approval {
            note(&approved_note(commit));
        }
        build(approval, first)
    };
    Ok(approval::run_approved(terms, ask, attempt).await?)
}

/// The run log line of an approval given at the prompt: `build approved:
/// commit <sha7>` (plan S15).
///
/// # Arguments
///
/// * `commit` - The approved commit
fn approved_note(commit: &str) -> String {
    format!("build approved: commit {}", approval::short(commit))
}

/// The core request of `source`: its reference normalized (`#123` →
/// `123`), its variants (none given: none, so a project with several is
/// refused, plan §6.9), version and `--no-cache`.
///
/// # Arguments
///
/// * `source` - The build arguments
pub fn build_request(source: &SourceArgs) -> BuildPackageRequest {
    BuildPackageRequest::new(source.plugin.clone(), source.normalize_ref())
        .variants(source.variants.clone().unwrap_or_default())
        .version(source.version.clone())
        .no_cache(source.no_cache)
}

/// [`build_request`] with the approval a run starts with
/// ([`approval::initial_approval`]: [`ForkApproval::Any`] under
/// `--trust-fork`, else [`ForkApproval::Deny`]), so the run log's `build:`
/// line has ` approval any` with `--trust-fork` (plan S15), and the
/// `--from-repo` repository (the line then has ` repo '<owner/repo>'`).
///
/// # Arguments
///
/// * `source` - The build arguments
/// * `origin` - `--trust-fork`, `--from-repo`
pub fn approved_request(source: &SourceArgs, origin: &OriginArgs) -> BuildPackageRequest {
    build_request(source)
        .fork_approval(approval::initial_approval(origin.trust_fork))
        .from_repo(origin.from_repo.clone())
}

/// Refuse, before any site is reached, a release reference
/// (`release:<tag>`, `release:latest`, …) of a build from another
/// repository ([`from_repo::release_refusal`], plan S11): such a build
/// can only build source, and the core would refuse it only after every
/// site was probed.
///
/// # Arguments
///
/// * `request` - The build
///
/// # Errors
///
/// [`Failure::Usage`] (`invalid_input`) naming the reference and the
/// repository.
pub fn refuse_release_from_repo(request: &BuildPackageRequest) -> Result<(), Failure> {
    let Some(repo) = &request.from_repo else {
        return Ok(());
    };
    match from_repo::release_refusal(&request.git_ref, repo) {
        Some(message) => Err(Failure::Usage(message)),
        None => Ok(()),
    }
}

/// The declared build sources of `source` in `registry`
/// ([`ProjectRegistry::declared_packages`]: the variant rules, before any
/// site is reached and without an apvm instance).
///
/// # Arguments
///
/// * `registry` - apvm's projects
/// * `source` - The build arguments
///
/// # Errors
///
/// The variant rules' refusal (`invalid_input`, `variant_conflict`), an
/// unknown project (`invalid_input`); a `--ver` the build would refuse
/// ([`check_version`], `invalid_input`).
pub fn declared(
    registry: &ProjectRegistry,
    source: &SourceArgs,
) -> Result<Vec<PackageSource>, Failure> {
    let variants = source.variants.clone().unwrap_or_default();
    let declared = registry.declared_packages(&source.plugin, &variants)?;
    check_version(source.version.as_deref())?;
    Ok(declared)
}

/// Refuse a `--ver` the build would refuse ([`apvm_core::version_defect`])
/// before any site is reached, rather than as `build_failed` after every
/// site was probed. `apvm build` keeps its own check (in the build).
///
/// # Arguments
///
/// * `version` - The `--ver` given, if any
///
/// # Errors
///
/// [`Failure::Usage`] (`invalid_input`) naming `--ver` ([`apvm_sites::printable_clipped`]:
/// escaped, cut) and what is wrong with it.
fn check_version(version: Option<&str>) -> Result<(), Failure> {
    let Some(version) = version else {
        return Ok(());
    };
    apvm_core::version_defect(version).map_or(Ok(()), |defect| {
        let version = apvm_sites::printable_clipped(version);
        Err(Failure::Usage(format!("--ver '{version}' {defect}")))
    })
}

/// What a build installs, as the plan's header shows it (plan §5.6):
/// `Source   <plugin> [<variants>] · <ref>[ · version <v>] (built after
/// confirmation; cache used when possible | cache bypassed)`, or from a
/// `--repo` clone `… (local: <root>[, + uncommitted changes]; built after
/// confirmation; not cached)`, or from another repository `… (repo:
/// <owner/repo>; built after confirmation; not cached)` (`--no-cache`
/// changes nothing for either); with a license `; license <name>` follows, and
/// for a build in a container `; in a container` ([`InContainer::text`]). Then
/// a blank line. Everything typed is escaped.
///
/// # Arguments
///
/// * `request` - The build
/// * `in_container` - Whether it is in a container
///   ([`ApvmPackager::in_container`])
pub fn source_text(request: &BuildPackageRequest, in_container: InContainer) -> String {
    let origin = match (&request.local, &request.from_repo) {
        (Some(local), _) => local::description(&local.repo_dir, local.uncommitted) + "; ",
        (None, Some(repo)) => from_repo::description(&repo.full_name()) + "; ",
        (None, None) => String::new(),
    };
    let subject = build_subject(request);
    let cache = CacheUse::of(request).text();
    let license = (request.license.as_ref())
        .map(|license| format!("; license {}", license.name()))
        .unwrap_or_default();
    let container = in_container.text();
    format!(
        "Source   {subject} ({origin}built after confirmation; {cache}{license}{container})\n\n"
    )
}

/// `Building <plugin> [<variants>] · <ref>[ · version <v>]`, the line that
/// opens the build.
///
/// # Arguments
///
/// * `request` - The build
fn build_header(request: &BuildPackageRequest) -> String {
    format!("Building {}", build_subject(request))
}

/// `<plugin> [<variants>] · <ref>[ · version <v>]`, escaped; a PR
/// reference as [`shown_ref`] shows it.
///
/// # Arguments
///
/// * `request` - The build
fn build_subject(request: &BuildPackageRequest) -> String {
    let mut text = printable(&request.project);
    if !request.variants.is_empty() {
        text.push(' ');
        text.push_str(&printable(&request.variants.join(",")));
    }
    text.push_str(&format!(" · {}", shown_ref(&request.git_ref)));
    if let Some(version) = &request.version {
        text.push_str(&format!(" · version {}", printable(version)));
    }
    text
}

/// How the source line shows a normalized reference, read without
/// resolving: `PR #<n>` for `pr:<n>`; `PR #<n> or branch <n>` for a bare
/// number (`<n>`, or `#<n>`, which normalizing makes `<n>`: it names a PR
/// first and a branch of that name only when no such PR exists, which the
/// build's `Reference:` line then shows); else the reference as typed.
/// Every typed part is cut and escaped ([`apvm_core::git::shown_ref`]).
///
/// # Arguments
///
/// * `git_ref` - The normalized reference ([`SourceArgs::normalize_ref`])
fn shown_ref(git_ref: &str) -> String {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let shown = apvm_core::git::shown_ref;
    match git_ref.split_once(':') {
        Some((prefix, number)) if prefix.eq_ignore_ascii_case("pr") && is_number(number) => {
            format!("PR #{}", shown(number))
        }
        None if is_number(git_ref) => {
            let number = shown(git_ref);
            format!("PR #{number} or branch {number}")
        }
        _ => shown(git_ref),
    }
}

#[cfg(test)]
mod tests;

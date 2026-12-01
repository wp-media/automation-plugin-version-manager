//! `apvm wp install <PLUGIN> <GIT_REF>`: install an apvm build (plan §5.3,
//! §6.7, §6.9, P8.6), the stepwise flow of P8.5 inside the lifecycle:
//!
//! ```text
//! declared_packages (variant rules; before any site) → plan → confirm
//!   → no site runs a step: reported as planned, nothing built
//!   → build_package (spinner; cache-aware; private temp dir) → bind
//!   → a reason binding added: ask again (lifecycle) → apply → temp dir removed
//! ```
//!
//! [`BuildEngine`] wraps the sites' engine: its `bind` builds (only when
//! the plan has build sources, so `--zip` alone never builds) and keeps
//! the built zips until the apply ends. [`Packager`] is the build: apvm's
//! ([`ApvmPackager`]) or a fake in tests.

use std::cell::RefCell;

use apvm_core::build::progress::{BuildEvent, ClosureReporter};
use apvm_core::{Apvm, BuildPackageRequest, BuiltPackages};
use apvm_sites::ops::model::{OperationRequest, PackageSource, PlanOptions};
use apvm_sites::ops::plan::{BatchPlan, Bound, Unbound};
use apvm_sites::ops::report::Report;
use apvm_sites::{SiteReporter, Targets, printable};

use crate::commands::build::{
    SourceArgs, build_spinner, build_summary, spinner_event, verbose_event,
};
use crate::commands::inventory::Failure;
use crate::commands::wp::lifecycle::Engine;

/// What `apvm wp install <PLUGIN> <GIT_REF>` needs besides the sites: an
/// apvm instance (config, cache, GitHub token) and `--verbose`.
pub struct BuildContext {
    /// The instance, or why it could not be made (reported as the
    /// command's failure, `--json` included).
    pub apvm: apvm_core::Result<Apvm>,
    /// `--verbose`: the build's commands and output instead of a spinner.
    pub verbose: bool,
}

/// Makes the packages of a plan's build sources, after the confirmation.
pub trait Packager {
    /// What holds the packages (and their files) until the apply ends.
    type Built;

    /// Build the packages.
    ///
    /// # Errors
    ///
    /// Why they could not be built (nothing on a site changed).
    async fn make(&self) -> Result<Self::Built, Failure>;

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
}

impl<E: Engine, P: Packager> BuildEngine<E, P> {
    /// An engine over `sites` that builds with `packager`.
    ///
    /// # Arguments
    ///
    /// * `sites` - The sites' engine
    /// * `packager` - The build, if the command has a build source
    pub fn new(sites: E, packager: Option<P>) -> Self {
        Self {
            sites,
            packager,
            built: RefCell::new(None),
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

    async fn bind(&self, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
        if plan.pending().next().is_none() {
            return self.sites.bind(plan).await;
        }
        let Some(packager) = &self.packager else {
            // Unreachable: only a build source makes a pending source.
            return Err(Failure::Sites(apvm_sites::Error::Internal {
                context: "binding the plan",
                reason: "it waits for a build, but none was asked for".into(),
            }));
        };
        let built = packager.make().await?;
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
}

/// An apvm build of one `<PLUGIN> <GIT_REF>`, shown as `apvm build` shows
/// one: a header, a spinner (or every command with `--verbose`) on stderr,
/// the resolved reference, then the summary (`Build complete`, commit,
/// version, artifacts, `Source:`). Text goes to stdout, or to stderr with
/// `--json` (stdout holds only the JSON document).
pub struct ApvmPackager<'a> {
    /// The instance.
    apvm: &'a Apvm,
    /// What to build.
    request: BuildPackageRequest,
    /// `--verbose`.
    verbose: bool,
    /// `--json`.
    json: bool,
}

impl<'a> ApvmPackager<'a> {
    /// The build `source` asks for.
    ///
    /// # Arguments
    ///
    /// * `apvm` - The instance
    /// * `source` - `<PLUGIN> <GIT_REF>`, `--variants`, `--ver`,
    ///   `--no-cache`
    /// * `verbose` - `--verbose`
    /// * `json` - `--json`
    pub fn new(apvm: &'a Apvm, source: &SourceArgs, verbose: bool, json: bool) -> Self {
        Self {
            apvm,
            request: build_request(source),
            verbose,
            json,
        }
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

/// Print `text` on stdout, or on stderr with `--json`.
///
/// # Arguments
///
/// * `json` - `--json`
/// * `text` - The line
fn show(json: bool, text: &str) {
    if json {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
}

impl Packager for ApvmPackager<'_> {
    type Built = BuiltPackages;

    async fn make(&self) -> Result<BuiltPackages, Failure> {
        self.show(&format!("\n{}", build_header(&self.request)));
        let built = if self.verbose {
            let reporter = ClosureReporter::new(verbose_event);
            self.apvm
                .build_package(self.request.clone(), &reporter)
                .await
        } else {
            let spinner = build_spinner();
            let json = self.json;
            let reporter = ClosureReporter::new({
                let sp = spinner.clone();
                move |event: &BuildEvent| {
                    let reference = |line: &str| show(json, &format!("  Reference: {line}"));
                    spinner_event(&sp, event, &reference);
                }
            });
            let built = self
                .apvm
                .build_package(self.request.clone(), &reporter)
                .await;
            spinner.finish_and_clear();
            built
        }?;
        self.show(&format!("\n{}", build_summary(built.output()).trim_end()));
        Ok(built)
    }

    fn bind(built: &BuiltPackages, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
        Ok(built.bind(plan)?)
    }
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

/// The declared build sources of `source` ([`Apvm::declared_packages`]:
/// the variant rules, before any site is reached).
///
/// # Arguments
///
/// * `apvm` - The instance
/// * `source` - The build arguments
///
/// # Errors
///
/// The variant rules' refusal (`invalid_input`, `variant_conflict`), an
/// unknown project (`invalid_input`).
pub fn declared(apvm: &Apvm, source: &SourceArgs) -> Result<Vec<PackageSource>, Failure> {
    let variants = source.variants.clone().unwrap_or_default();
    Ok(apvm.declared_packages(&source.plugin, &variants)?)
}

/// What a build installs, as the plan's header shows it (plan §5.6):
/// `Source  <plugin> [<variants>] · <ref>[ · version <v>] (built once
/// confirmed; cache used when possible | cache bypassed)`, then a blank
/// line. Everything typed is escaped.
///
/// # Arguments
///
/// * `request` - The build
pub fn source_text(request: &BuildPackageRequest) -> String {
    let cache = if request.no_cache {
        "cache bypassed"
    } else {
        "cache used when possible"
    };
    format!(
        "Source  {} (built once confirmed; {cache})\n\n",
        build_subject(request)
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

/// `<plugin> [<variants>] · <ref>[ · version <v>]`, escaped.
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
    text.push_str(&format!(" · {}", printable(&request.git_ref)));
    if let Some(version) = &request.version {
        text.push_str(&format!(" · version {}", printable(version)));
    }
    text
}

/// The run log's line for the build: `build: project <p> ref '<ref>'
/// variants <v,…|-> version <v|-> no-cache <yes|no>` (the reference
/// quoted, as typed refs may hold spaces).
///
/// # Arguments
///
/// * `request` - The build
pub fn log_line(request: &BuildPackageRequest) -> String {
    let variants = if request.variants.is_empty() {
        "-".to_string()
    } else {
        printable(&request.variants.join(","))
    };
    let version = request.version.as_deref().map_or("-".into(), printable);
    let no_cache = if request.no_cache { "yes" } else { "no" };
    format!(
        "build: project {} ref '{}' variants {variants} version {version} no-cache {no_cache}",
        printable(&request.project),
        printable(&request.git_ref),
    )
}

#[cfg(test)]
mod tests;

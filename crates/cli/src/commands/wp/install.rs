//! `apvm wp install`: install plugin zips and apvm builds on many sites
//! (plan §5.3, §6.6, §6.7, §6.9, §6.10, P8.3, P8.6).
//!
//! ```text
//! apvm wp install TARGETS SOURCES [--if-installed fail|skip|replace|reinstall | --force]
//!                 [--activate [--network] [--keep-siblings]] [--no-health-check]
//!                 [--allow-file-mods] RUN
//! SOURCES (at least one): [<PLUGIN> <GIT_REF> [--variants <V>[,<V>]] [-v|--ver <VERSION>] [--no-cache]]
//!                         [--zip <FILE>]…
//! ```
//!
//! A build (`<PLUGIN> <GIT_REF>`, the source arguments of `apvm build`)
//! is declared first (the variant rules, plan §6.9: a plugin with several
//! variants needs `--variants`), shown as `Source  …`, planned with the
//! slugs its builder declares, and built only once the plan is confirmed
//! and some site runs a step ([`build`]: never with `--dry-run`).
//!
//! Each zip is inspected locally first (plan §6.10: one plugin folder, its
//! headers, its variant; a refused zip stops the command, nothing
//! reached) and listed with its slug, variant and version (text; with
//! `--json` its warnings join the document's `warnings`); the run log
//! records each package (file, slug, variant, version, size, SHA-256). Per site, under
//! its lock, every package is uploaded to a private staging directory and
//! verified (SHA-256, or size with a warning) before the site's first
//! step, then installed with `wp plugin install <staged> [--force]`
//! (never `--activate`), verified (main file and version), owned like the
//! plugins directory, activated with `--activate` (in `Requires Plugins`
//! order, an active sibling switched off first unless `--keep-siblings`)
//! and boot-checked. `--if-installed` (default `fail`) decides what
//! happens where the plugin is installed; `--force` is `replace`. A
//! package whose `Requires PHP` / `Requires at least` the site does not
//! meet is blocked (`requirements_unmet`); a site that sets
//! `DISALLOW_FILE_MODS` is blocked unless `--allow-file-mods`. `replace`,
//! `reinstall` and a switch ask first. The flow is [`super::lifecycle`]'s.

use std::path::{Path, PathBuf};

use apvm_core::Apvm;
use apvm_sites::ops::model::{Activation, IfInstalled, OperationRequest, PackageSource};
use apvm_sites::ops::staging;
use apvm_sites::{PackageWarning, PluginHints, PluginPackage, VariantDetection, printable};
use clap::{Args, ValueEnum};

use self::build::{ApvmPackager, BuildContext, BuildEngine};
use super::args::{FileModArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, RunNotes, RunWarning};
use super::list::Context;
use crate::commands::build::SourceArgs;
use crate::commands::inventory::{Console, Failure, FlagMap, Terminal, table};

pub mod build;

/// Where the library places refused package sources (`sources[i]`), as
/// `wp install`'s flags ([`name_flags`](crate::commands::inventory::name_flags)).
/// The zips come first, so `sources[i]` is the `i`-th `--zip`; a build's
/// sources follow, declared by its builder (the planner never refuses
/// them by location).
pub const INSTALL_FLAGS: &FlagMap = &[("sources", "--zip")];

/// `--if-installed`: what happens where the plugin is already installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Policy {
    /// Blocked (already_installed): nothing is replaced silently
    Fail,
    /// Skipped on purpose
    Skip,
    /// Files replaced, data and active state kept (asks first)
    Replace,
    /// Uninstalled (data and files), then installed fresh; re-activated
    /// when it was active (asks first)
    Reinstall,
}

impl From<Policy> for IfInstalled {
    /// The library's policy.
    fn from(policy: Policy) -> Self {
        match policy {
            Policy::Fail => Self::Fail,
            Policy::Skip => Self::Skip,
            Policy::Replace => Self::Replace,
            Policy::Reinstall => Self::Reinstall,
        }
    }
}

/// Arguments for `apvm wp install`.
#[derive(Args, Debug)]
// The build's arguments are optional here (clap still requires a flattened
// `Option`'s required arguments): <PLUGIN> needs <GIT_REF>, and the build's
// options need <PLUGIN>.
#[command(
    mut_arg("plugin", |arg| arg.required(false).requires("git_ref")),
    mut_arg("git_ref", |arg| arg.required(false).requires("plugin")),
    mut_arg("pkg_version", |arg| arg.requires("plugin")),
    mut_arg("variants", |arg| arg.requires("plugin").help(VARIANTS_HELP).long_help(None)),
    mut_arg("no_cache", |arg| arg.requires("plugin")),
)]
pub struct InstallArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// An apvm build to install: `<PLUGIN> <GIT_REF>` (as `apvm build`),
    /// built once the plan is confirmed
    #[command(flatten)]
    build: Option<SourceArgs>,
    /// A plugin zip to install (repeatable); inspected locally before any
    /// site is reached
    #[arg(long = "zip", value_name = "FILE", required_unless_present = "plugin")]
    zips: Vec<PathBuf>,
    /// Where the plugin is already installed: fail (default), skip,
    /// replace (files; data and active state kept) or reinstall (data and
    /// files)
    #[arg(long, value_name = "POLICY", value_enum, conflicts_with = "force")]
    if_installed: Option<Policy>,
    /// Replace an installed plugin's files (= --if-installed replace)
    #[arg(long)]
    force: bool,
    /// Activate each plugin after installing it (then check that WordPress
    /// boots); an active sibling is switched off first unless
    /// --keep-siblings
    #[arg(long)]
    activate: bool,
    /// With --activate: network-activate (multisite only)
    #[arg(long, requires = "activate")]
    network: bool,
    /// With --activate: keep an active sibling (BackWPup free next to pro)
    /// active instead of switching it off, and allow activating siblings
    /// together
    #[arg(long, requires = "activate")]
    keep_siblings: bool,
    /// Skip the check that WordPress still boots after each activation
    #[arg(long)]
    no_health_check: bool,
    /// `--allow-file-mods`
    #[command(flatten)]
    file_mods: FileModArgs,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

/// `--variants`' help in `wp install` (`apvm build`'s defaults to the
/// builder's variants; an install never chooses silently, plan §6.9).
const VARIANTS_HELP: &str = "With <PLUGIN>: comma-separated variants to install, required for a \
     plugin with several (e.g. --variants free,pro-en)";

impl InstallArgs {
    /// Whether the command installs an apvm build (`<PLUGIN> <GIT_REF>`),
    /// so it needs an apvm instance ([`BuildContext`]).
    pub fn builds(&self) -> bool {
        self.build.is_some()
    }

    /// Run `apvm wp install` on the real terminal: inspect the zips and
    /// declare the build, list them (text only), then plan, confirm, build
    /// (only when some site runs a step) and apply.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    /// * `build` - The apvm instance and `--verbose`, when [`Self::builds`]
    ///
    /// # Errors
    ///
    /// A refused zip (`package_invalid`) or build declaration (the variant
    /// rules), exit 1, nothing reached; a failed build (`build_failed`,
    /// nothing changed); or the run's [`Failure`].
    pub async fn execute(
        &self,
        context: &Context<'_>,
        control_dir: &Path,
        build: Option<BuildContext>,
    ) -> Result<(), Failure> {
        let json = self.run.json;
        let verbose = build.as_ref().is_some_and(|build| build.verbose);
        let (apvm, job) = match self.apvm(build) {
            Ok(apvm) => {
                let job = self.prepare(context, apvm.as_ref()).await;
                (apvm, job)
            }
            Err(failure) => (None, Err(failure)),
        };
        let packager = (self.build.as_ref().zip(apvm.as_ref()))
            .map(|(source, apvm)| ApvmPackager::new(apvm, source, verbose, json));
        let job = job.map(|(job, notes)| {
            let wrap = move |sites| BuildEngine::new(sites, packager);
            (job, notes, wrap)
        });
        lifecycle::execute_or_refuse_with(job, json, context, control_dir).await
    }

    /// The apvm instance a build needs (`None` without one).
    ///
    /// # Arguments
    ///
    /// * `build` - What the caller made for [`Self::builds`]
    ///
    /// # Errors
    ///
    /// Why the instance could not be made (the config file, …); an
    /// internal error when a build has no context (not expected).
    fn apvm(&self, build: Option<BuildContext>) -> Result<Option<Apvm>, Failure> {
        if self.build.is_none() {
            return Ok(None);
        }
        let Some(build) = build else {
            return Err(Failure::Sites(apvm_sites::Error::Internal {
                context: "installing a build",
                reason: "no apvm instance was given".into(),
            }));
        };
        Ok(Some(build.apvm?))
    }

    /// Inspect the zips and declare the build (both refused before any
    /// site is reached), show them (text only; `--ver` that the builder
    /// ignores warns), and make the job and its run notes.
    ///
    /// # Arguments
    ///
    /// * `context` - The plugin hints
    /// * `apvm` - The instance, with a build
    ///
    /// # Errors
    ///
    /// The first refused zip; the build's declaration refused.
    async fn prepare(
        &self,
        context: &Context<'_>,
        apvm: Option<&Apvm>,
    ) -> Result<(Job<'static>, RunNotes), Failure> {
        let packages = inspect_all(&self.zips, context.hints).await?;
        let build = match (&self.build, apvm) {
            (Some(source), Some(apvm)) => Some((source, build::declared(apvm, source)?, apvm)),
            _ => None,
        };
        let mut terminal = Terminal::new();
        let console = &mut terminal.console();
        if !packages.is_empty() {
            show_packages(&packages, self.run.json, console);
        }
        let mut notes = run_notes(&packages);
        let mut builds = Vec::new();
        if let Some((source, declared, apvm)) = build {
            warn_ignored_version(apvm, source, console);
            let request = build::build_request(source);
            if !self.run.json {
                console.print(&build::source_text(&request));
            }
            notes.log.push(build::log_line(&request));
            builds = declared;
        }
        Ok((self.job(packages, builds), notes))
    }

    /// The `--if-installed` policy (`--force` is `replace`; default
    /// `fail`).
    fn policy(&self) -> IfInstalled {
        match (self.force, self.if_installed) {
            (true, _) => IfInstalled::Replace,
            (false, Some(policy)) => policy.into(),
            (false, None) => IfInstalled::Fail,
        }
    }

    /// The activation `--activate` asks for, if it does.
    fn activation(&self) -> Option<Activation> {
        self.activate.then_some(Activation {
            network: self.network,
            keep_siblings: self.keep_siblings,
        })
    }

    /// The job these arguments make with the inspected `packages` and the
    /// build's declared sources (after the zips, see [`INSTALL_FLAGS`]).
    ///
    /// # Arguments
    ///
    /// * `packages` - The zips, inspected, in the order given
    /// * `builds` - The build's sources ([`build::declared`]), if any
    fn job(&self, packages: Vec<PluginPackage>, builds: Vec<PackageSource>) -> Job<'static> {
        let zips = packages.into_iter().map(PackageSource::zip);
        Job {
            request: OperationRequest::Install {
                sources: zips.chain(builds).collect(),
                policy: self.policy(),
                activate: self.activation(),
                health_check: !self.no_health_check,
            },
            options: self.file_mods.options(),
            targets: self.targets.targets(),
            run: self.run,
            flags: INSTALL_FLAGS,
        }
    }
}

/// Warn, as `apvm build` does, when `--ver` is given for a plugin whose
/// builder takes its version from the source only.
///
/// # Arguments
///
/// * `apvm` - The instance (its registry)
/// * `source` - The build arguments
/// * `console` - Where the warning goes
fn warn_ignored_version(apvm: &Apvm, source: &SourceArgs, console: &mut Console<'_>) {
    let Ok(project) = apvm.registry.get(&source.plugin) else {
        return;
    };
    if source.version_ignored(project.builder.as_ref()) {
        console.warn(&format!(
            "--ver ignored for '{}' (version is embedded in source)",
            printable(&source.plugin)
        ));
    }
}

/// Inspect every zip, in order, on the blocking pool
/// ([`staging::inspect`]).
///
/// # Arguments
///
/// * `zips` - The files given with `--zip`
/// * `hints` - Plugin hints, for variant markers
///
/// # Errors
///
/// The first zip refused (`package_invalid`, naming the file and the rule
/// it breaks).
async fn inspect_all(zips: &[PathBuf], hints: &PluginHints) -> Result<Vec<PluginPackage>, Failure> {
    let mut packages = Vec::with_capacity(zips.len());
    for zip in zips {
        packages.push(staging::inspect(zip.clone(), hints.clone()).await?);
    }
    Ok(packages)
}

/// Show the inspected packages: as text ([`packages_text`]) on the output,
/// or with `--json` only their warnings, on the diagnostics (stdout holds
/// only the JSON document, whose `warnings` carry them too:
/// [`run_notes`]).
///
/// # Arguments
///
/// * `packages` - The inspected zips
/// * `json` - `--json`
/// * `console` - Where they go
fn show_packages(packages: &[PluginPackage], json: bool, console: &mut Console<'_>) {
    if !json {
        console.print(&packages_text(packages));
        return;
    }
    for warning in package_warnings(packages) {
        console.warn(&format!("{}: {}", warning.file, warning.message));
    }
}

/// What the packages add to the run: their warnings for `--json`
/// (`package_symlinks`, `package_several_plugin_files`,
/// `package_ambiguous_variant`, with the file) and one run log line per
/// package (`package <n>: --zip '<file>' slug <slug> variant <variant>
/// version <version> size <bytes> sha256 <hex>`).
///
/// # Arguments
///
/// * `packages` - The inspected zips, in the order given
fn run_notes(packages: &[PluginPackage]) -> RunNotes {
    let log = packages
        .iter()
        .enumerate()
        .map(|(index, package)| {
            format!(
                "package {}: --zip {} slug {} variant {} version {} size {} sha256 {}",
                index + 1,
                quoted_file(package),
                printable(package.slug()),
                variant_text(package),
                version_text(package),
                package.size(),
                package.sha256()
            )
        })
        .collect();
    let warnings = package_warnings(packages)
        .into_iter()
        .map(|warning| RunWarning {
            kind: warning.kind,
            file: Some(warning.file),
            message: warning.message,
        })
        .collect();
    RunNotes { warnings, log }
}

/// The packages in text: `Packages`, a `PLUGIN VARIANT VERSION FILE`
/// table with one row per zip, then each package warning (`warn: <file>:
/// …`), then a blank line. Everything read from a zip is escaped.
///
/// # Arguments
///
/// * `packages` - The inspected zips
fn packages_text(packages: &[PluginPackage]) -> String {
    let header = ["PLUGIN", "VARIANT", "VERSION", "FILE"].map(String::from);
    let rows: Vec<Vec<String>> = std::iter::once(header.to_vec())
        .chain(packages.iter().map(|package| {
            vec![
                printable(package.slug()),
                variant_text(package),
                version_text(package),
                file_text(package),
            ]
        }))
        .collect();
    let mut text = format!("Packages\n{}", table("  ", &rows));
    for warning in package_warnings(packages) {
        text.push_str(&format!("  warn: {}: {}\n", warning.file, warning.message));
    }
    text.push('\n');
    text
}

/// A package's variant: its name, `?` when its markers cannot tell, `—`
/// for a plugin without variants (escaped).
///
/// # Arguments
///
/// * `package` - The inspected zip
fn variant_text(package: &PluginPackage) -> String {
    match package.variant() {
        VariantDetection::Detected(name) => printable(name),
        VariantDetection::Undetermined => "?".into(),
        _ => "—".into(),
    }
}

/// A package's `Version` header, or `?` without one (escaped).
///
/// # Arguments
///
/// * `package` - The inspected zip
fn version_text(package: &PluginPackage) -> String {
    package
        .headers()
        .version
        .as_deref()
        .map_or_else(|| "?".to_string(), printable)
}

/// The zip's path as given, escaped.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn file_text(package: &PluginPackage) -> String {
    printable(&package.path().display().to_string())
}

/// The zip's path as given, escaped and in single quotes (as apvm-sites
/// quotes local paths), so a run-log line's fields stay unambiguous when
/// the path holds spaces or words such as ` slug x`.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn quoted_file(package: &PluginPackage) -> String {
    format!("'{}'", file_text(package))
}

/// A package warning, as shown (escaped).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShownWarning {
    /// Its stable kind ([`warning_kind`]).
    kind: &'static str,
    /// The zip's path, as given.
    file: String,
    /// In words (the library quotes and escapes entry names).
    message: String,
}

/// Every package warning, in package order.
///
/// # Arguments
///
/// * `packages` - The inspected zips
fn package_warnings(packages: &[PluginPackage]) -> Vec<ShownWarning> {
    packages
        .iter()
        .flat_map(|package| {
            let file = file_text(package);
            package.warnings().iter().map(move |warning| ShownWarning {
                kind: warning_kind(warning),
                file: file.clone(),
                message: printable(&warning.to_string()),
            })
        })
        .collect()
}

/// A package warning's `--json` kind.
///
/// # Arguments
///
/// * `warning` - The warning
fn warning_kind(warning: &PackageWarning) -> &'static str {
    match warning {
        PackageWarning::Symlinks { .. } => "package_symlinks",
        PackageWarning::SeveralPluginFiles { .. } => "package_several_plugin_files",
        PackageWarning::AmbiguousVariant { .. } => "package_ambiguous_variant",
        // A warning this build does not know (the library grows them).
        _ => "package_warning",
    }
}

#[cfg(test)]
mod tests;

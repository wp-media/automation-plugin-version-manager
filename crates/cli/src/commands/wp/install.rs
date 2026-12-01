//! `apvm wp install --zip`: install plugin zips on many sites (plan §5.3,
//! §6.6, §6.7, §6.9, §6.10, P8.3).
//!
//! ```text
//! apvm wp install TARGETS --zip <FILE>… [--if-installed fail|skip|replace|reinstall | --force]
//!                 [--activate [--network] [--keep-siblings]] [--no-health-check]
//!                 [--allow-file-mods] RUN
//! ```
//!
//! Each zip is inspected locally first (plan §6.10: one plugin folder, its
//! headers, its variant; a refused zip stops the command, nothing
//! reached) and listed with its slug, variant and version. Per site, under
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

use apvm_sites::ops::model::{Activation, IfInstalled, OperationRequest, PackageSource};
use apvm_sites::ops::staging;
use apvm_sites::{PluginHints, PluginPackage, VariantDetection, printable};
use clap::{Args, ValueEnum};

use super::args::{FileModArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job};
use super::list::Context;
use crate::commands::inventory::{Console, Failure, FlagMap, Terminal, table};

/// Where the library places refused package sources (`sources[i]`), as
/// `wp install`'s flags ([`name_flags`](crate::commands::inventory::name_flags)).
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
pub struct InstallArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// A plugin zip to install (repeatable); inspected locally before any
    /// site is reached
    #[arg(long = "zip", value_name = "FILE", required = true)]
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

impl InstallArgs {
    /// Run `apvm wp install` on the real terminal: inspect the zips, list
    /// them (text only), then plan, confirm and apply.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///
    /// # Errors
    ///
    /// A refused zip (`package_invalid`, exit 1, nothing reached), or the
    /// run's [`Failure`].
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        let job = match inspect_all(&self.zips, context.hints).await {
            Ok(packages) => {
                show_packages(&packages, self.run.json, &mut Terminal::new().console());
                Ok(self.job(packages))
            }
            Err(failure) => Err(failure),
        };
        lifecycle::execute_or_refuse(job, self.run.json, context, control_dir).await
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

    /// The job these arguments make with the inspected `packages`.
    ///
    /// # Arguments
    ///
    /// * `packages` - The zips, inspected, in the order given
    fn job(&self, packages: Vec<PluginPackage>) -> Job<'static> {
        Job {
            request: OperationRequest::Install {
                sources: packages.into_iter().map(PackageSource::zip).collect(),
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
/// only the JSON document).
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
    for (file, warning) in package_warnings(packages) {
        console.warn(&format!("{file}: {warning}"));
    }
}

/// The packages in text: `Packages`, one row per zip (`<slug>  <variant>
/// <version>  <file>`), then each package warning (`warn: <file>: …`),
/// then a blank line. Everything read from a zip is escaped.
///
/// # Arguments
///
/// * `packages` - The inspected zips
fn packages_text(packages: &[PluginPackage]) -> String {
    let rows: Vec<Vec<String>> = packages
        .iter()
        .map(|package| {
            vec![
                printable(package.slug()),
                identity_text(package),
                file_text(package),
            ]
        })
        .collect();
    let mut text = format!("Packages\n{}", table("  ", &rows));
    for (file, warning) in package_warnings(packages) {
        text.push_str(&format!("  warn: {file}: {warning}\n"));
    }
    text.push('\n');
    text
}

/// A package's variant and version (`pro-en 5.7.7`, `1.0.0`, `variant ?
/// 5.7.7`; `?` without a `Version` header), escaped.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn identity_text(package: &PluginPackage) -> String {
    let version = package
        .headers()
        .version
        .as_deref()
        .map_or_else(|| "?".to_string(), printable);
    match package.variant() {
        VariantDetection::Detected(name) => format!("{} {version}", printable(name)),
        VariantDetection::Undetermined => format!("variant ? {version}"),
        _ => version,
    }
}

/// The zip's path as given, escaped.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn file_text(package: &PluginPackage) -> String {
    printable(&package.path().display().to_string())
}

/// Every package warning, as `(file, warning)` in package order (the
/// library quotes and escapes entry names).
///
/// # Arguments
///
/// * `packages` - The inspected zips
fn package_warnings(packages: &[PluginPackage]) -> Vec<(String, String)> {
    packages
        .iter()
        .flat_map(|package| {
            let file = file_text(package);
            package
                .warnings()
                .iter()
                .map(move |warning| (file.clone(), printable(&warning.to_string())))
        })
        .collect()
}

#[cfg(test)]
mod tests;

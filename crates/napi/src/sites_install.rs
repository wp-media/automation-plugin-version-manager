//! `install()`'s arguments and packages (plan §11, P8.4): the options are
//! read strictly into the library's [`OperationRequest::Install`] — the
//! request `apvm wp install --zip` builds — after each zip is inspected
//! locally (plan §6.10), so Node and the CLI plan and apply the same way.
//!
//! No confirmation is asked (plan §11 "No prompts"): calling `install()`
//! accepts every reason the CLI would ask about — `replace` (`ifInstalled:
//! 'replace'` replaces files), `uninstall` (`'reinstall'` removes the
//! plugin's data and files first), `switch` (`activate` switches an active
//! sibling off unless `keepSiblings`) and `network_restore` (a reinstall
//! re-activates network-wide a plugin that was active on one site of a
//! multisite). `dryRun: true` returns the plan, which shows each of them.

use std::path::PathBuf;
use std::time::Duration;

use apvm_sites::ops::model::{
    Activation, IfInstalled, OperationRequest, PackageSource, PlanOptions,
};
use apvm_sites::ops::{staging, words};
use apvm_sites::{PluginHints, PluginPackage, VariantDetection, printable};
use napi::bindgen_prelude::Unknown;
use napi_derive::napi;

use crate::sites_input::{Fields, present};
use crate::sites_lifecycle::Operation;
use crate::sites_lifecycle_report::JsNote;
use crate::sites_query::one_of;

/// The method, for messages.
pub const INSTALL: &str = "install()";

/// The keys `install()`'s options may have.
const KEYS: &[&str] = &[
    "zips",
    "ifInstalled",
    "activate",
    "network",
    "keepSiblings",
    "healthCheck",
    "allowFileMods",
    "dryRun",
    "lockWaitSecs",
];

/// What `install()` does where the plugin is already installed (the CLI's
/// `--if-installed`).
#[napi(string_enum = "kebab-case")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsIfInstalled {
    /// Blocked (`already_installed`): nothing is replaced silently (the
    /// default).
    Fail,
    /// Skipped on purpose.
    Skip,
    /// Files replaced (`wp plugin install --force`), data and active state
    /// kept.
    Replace,
    /// Uninstalled (data and files), then installed fresh; re-activated
    /// when it was active.
    Reinstall,
}

impl JsIfInstalled {
    /// Every member, in declaration order.
    const ALL: [Self; 4] = [Self::Fail, Self::Skip, Self::Replace, Self::Reinstall];

    /// The member's string value.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Fail => "fail",
            Self::Skip => "skip",
            Self::Replace => "replace",
            Self::Reinstall => "reinstall",
        }
    }

    /// The library's policy.
    const fn policy(self) -> IfInstalled {
        match self {
            Self::Fail => IfInstalled::Fail,
            Self::Skip => IfInstalled::Skip,
            Self::Replace => IfInstalled::Replace,
            Self::Reinstall => IfInstalled::Reinstall,
        }
    }
}

/// `install()`'s options.
///
/// # TypeScript
///
/// ```typescript
/// await manager.install({ groups: ['qa'] }, {
///   zips: ['./backwpup-pro.zip'],
///   ifInstalled: JsIfInstalled.Replace,
///   activate: true,
/// });
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_install`"
)]
pub struct JsInstallOptions {
    /// The plugin zips (at least one), inspected locally, in order, before
    /// any site is reached; relative paths are resolved against the current
    /// directory at the call.
    pub zips: Vec<String>,
    /// Where the plugin is already installed. Default `fail`.
    pub if_installed: Option<JsIfInstalled>,
    /// Activate each plugin after installing it (in `Requires Plugins`
    /// order), then check that WordPress boots. Default `false`.
    pub activate: Option<bool>,
    /// With `activate`: network-activate (multisite only). Default `false`.
    pub network: Option<bool>,
    /// With `activate`: keep an active sibling (BackWPup free next to pro)
    /// active instead of switching it off first, and allow activating
    /// siblings together. Default `false`.
    pub keep_siblings: Option<bool>,
    /// Check that WordPress still boots after each activation. Default
    /// `true`.
    pub health_check: Option<bool>,
    /// Install on sites that set `DISALLOW_FILE_MODS` (else their items
    /// are blocked, `file_mods_disallowed`). Default `false`.
    pub allow_file_mods: Option<bool>,
    /// Return the plan; change nothing (nothing is uploaded). Default
    /// `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock before
    /// `site_locked`, 0–86400 s (`0`: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// An `install()` call, read: the zips to inspect and how to install them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallCall {
    /// The zips, absolute, in the order given.
    pub zips: Vec<PathBuf>,
    /// `ifInstalled`.
    policy: IfInstalled,
    /// `activate` (with `network`, `keepSiblings`), if asked for.
    activation: Option<Activation>,
    /// `healthCheck`.
    health_check: bool,
    /// `allowFileMods`.
    options: PlanOptions,
    /// `dryRun`.
    dry_run: bool,
    /// `lockWaitSecs` (`None`: the manager's, 60 s).
    lock_wait: Option<Duration>,
}

impl InstallCall {
    /// The operation that installs the inspected `packages`.
    ///
    /// # Arguments
    ///
    /// * `packages` - The zips, inspected, in the order given
    pub fn operation(&self, packages: Vec<PluginPackage>) -> Operation {
        Operation {
            request: OperationRequest::Install {
                sources: packages.into_iter().map(PackageSource::zip).collect(),
                policy: self.policy,
                activate: self.activation,
                health_check: self.health_check,
            },
            options: self.options,
            dry_run: self.dry_run,
            lock_wait: self.lock_wait,
        }
    }
}

/// The options as read: each flag given or not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Flags {
    /// `ifInstalled` (`None`: `fail`).
    policy: Option<IfInstalled>,
    /// `activate`.
    activate: bool,
    /// `network`.
    network: bool,
    /// `keepSiblings`.
    keep_siblings: bool,
    /// `healthCheck` (`None`: not given, so on).
    health_check: Option<bool>,
    /// `allowFileMods`.
    allow_file_mods: bool,
    /// `dryRun`.
    dry_run: bool,
    /// `lockWaitSecs` (`None`: not given).
    lock_wait: Option<Duration>,
}

/// Read `install()`'s options.
///
/// # Arguments
///
/// * `options` - The options argument (required: it holds `zips`)
///
/// # Errors
///
/// A message for missing options, a non-record, an unknown key, a wrong
/// type, no zip or an empty path, an `ifInstalled` outside its values, a
/// bad `lockWaitSecs`, or `network` / `keepSiblings` without `activate`.
pub fn read_install(options: Option<Unknown<'_>>) -> Result<InstallCall, String> {
    let value = present(options)?.ok_or_else(|| format!("{INSTALL}: `options` is required"))?;
    let fields = Fields::read(value, INSTALL, "options.", KEYS)?;
    let zips = zips(fields.string_list("zips")?)?;
    let flag = |key: &str| fields.bool(key).map(|value| value.unwrap_or(false));
    let flags = Flags {
        policy: fields
            .string("ifInstalled")?
            .as_deref()
            .map(policy)
            .transpose()?,
        activate: flag("activate")?,
        network: flag("network")?,
        keep_siblings: flag("keepSiblings")?,
        health_check: fields.bool("healthCheck")?,
        allow_file_mods: flag("allowFileMods")?,
        dry_run: flag("dryRun")?,
        lock_wait: fields.lock_wait()?,
    };
    install_call(zips, flags)
}

/// The zips given, made absolute (so a later `process.chdir()` changes
/// nothing).
///
/// # Arguments
///
/// * `given` - `options.zips`, if given
///
/// # Errors
///
/// A message when it is missing or empty, or a path is empty or cannot be
/// made absolute.
fn zips(given: Option<Vec<String>>) -> Result<Vec<PathBuf>, String> {
    let given = given.unwrap_or_default();
    if given.is_empty() {
        return Err(format!(
            "{INSTALL}: `options.zips` must name at least one plugin zip"
        ));
    }
    given
        .iter()
        .enumerate()
        .map(|(index, text)| {
            if text.is_empty() {
                return Err(format!(
                    "{INSTALL}: `options.zips[{index}]` must not be empty"
                ));
            }
            std::path::absolute(text).map_err(|error| {
                format!("{INSTALL}: `options.zips[{index}]` cannot be made absolute: {error}")
            })
        })
        .collect()
}

/// `text` as an `ifInstalled` policy.
///
/// # Errors
///
/// A message naming the allowed values.
fn policy(text: &str) -> Result<IfInstalled, String> {
    JsIfInstalled::ALL
        .iter()
        .find(|member| member.as_str() == text)
        .map(|member| member.policy())
        .ok_or_else(|| {
            let allowed = JsIfInstalled::ALL.map(JsIfInstalled::as_str);
            one_of(INSTALL, "options.ifInstalled", &allowed, text)
        })
}

/// The call `zips` and `flags` make (pure).
///
/// # Errors
///
/// `network` or `keepSiblings` without `activate` (as the CLI's flags
/// require `--activate`).
fn install_call(zips: Vec<PathBuf>, flags: Flags) -> Result<InstallCall, String> {
    for (given, key) in [
        (flags.network, "network"),
        (flags.keep_siblings, "keepSiblings"),
    ] {
        if given && !flags.activate {
            return Err(format!("{INSTALL}: `options.{key}` needs `activate: true`"));
        }
    }
    Ok(InstallCall {
        zips,
        policy: flags.policy.unwrap_or_default(),
        activation: flags.activate.then_some(Activation {
            network: flags.network,
            keep_siblings: flags.keep_siblings,
        }),
        health_check: flags.health_check.unwrap_or(true),
        options: PlanOptions {
            allow_file_mods: flags.allow_file_mods,
        },
        dry_run: flags.dry_run,
        lock_wait: flags.lock_wait,
    })
}

/// Inspect every zip, in order, on the blocking pool
/// ([`staging::inspect`]).
///
/// # Arguments
///
/// * `zips` - The zips
/// * `hints` - Plugin hints, for variant markers
///
/// # Errors
///
/// The first zip refused (`package_invalid`, naming the file and the rule
/// it breaks).
pub async fn inspect_all(
    zips: &[PathBuf],
    hints: &PluginHints,
) -> apvm_sites::Result<Vec<PluginPackage>> {
    let mut packages = Vec::with_capacity(zips.len());
    for zip in zips {
        packages.push(staging::inspect(zip.clone(), hints.clone()).await?);
    }
    Ok(packages)
}

// =============================================================================
// Packages in the report
// =============================================================================

/// An inspected zip, as an install's report lists it.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsPackage {
    /// The plugin's slug (its folder).
    pub plugin: String,
    /// Its `Plugin Name` header (raw).
    pub name: String,
    /// Its `Version` header (raw), if any.
    pub version: Option<String>,
    /// The variant its markers name (`pro-de`); `null` when they cannot
    /// tell or the plugin has no variants.
    pub variant: Option<String>,
    /// Whether the variant is known; `null` without variants.
    pub variant_known: Option<bool>,
    /// The zip, absolute.
    pub file: String,
    /// Its size in bytes.
    pub size: f64,
    /// Its SHA-256, lowercase hex.
    pub sha256: String,
}

impl From<&PluginPackage> for JsPackage {
    /// The JS form of an inspected zip.
    fn from(package: &PluginPackage) -> Self {
        let (variant, variant_known) = match package.variant() {
            VariantDetection::Detected(name) => (Some(name.clone()), Some(true)),
            VariantDetection::Undetermined => (None, Some(false)),
            _ => (None, None),
        };
        Self {
            plugin: package.slug().to_string(),
            name: package.headers().name.clone(),
            version: package.headers().version.clone(),
            variant,
            variant_known,
            file: package.path().display().to_string(),
            // A zip is at most 256 MiB (plan §6.10): exact as a double.
            size: package.size() as f64,
            sha256: package.sha256().to_string(),
        }
    }
}

/// What a call brings to its run besides the plan: the packages an
/// install inspected, their warnings and the run log's lines about them
/// (empty for the other methods).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunInputs {
    /// The packages, in the order given.
    pub packages: Vec<JsPackage>,
    /// Their warnings (`package_symlinks`, `package_several_plugin_files`,
    /// `package_ambiguous_variant`), each with its `file`.
    pub warnings: Vec<JsNote>,
    /// One run log line per package (`package <n>: zips[<i>] '<file>' slug
    /// … sha256 …`).
    pub log: Vec<String>,
}

impl RunInputs {
    /// What the inspected `packages` bring to the run.
    ///
    /// # Arguments
    ///
    /// * `packages` - The zips, inspected, in the order given
    pub fn of(packages: &[PluginPackage]) -> Self {
        Self {
            packages: packages.iter().map(JsPackage::from).collect(),
            warnings: packages.iter().flat_map(package_warnings).collect(),
            log: packages
                .iter()
                .enumerate()
                .map(|(index, package)| {
                    format!(
                        "package {}: zips[{index}] {}",
                        index + 1,
                        words::package_record(package)
                    )
                })
                .collect(),
        }
    }
}

/// A package's warnings as notes about its file.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn package_warnings(package: &PluginPackage) -> impl Iterator<Item = JsNote> + '_ {
    package.warnings().iter().map(|warning| JsNote {
        kind: words::package_warning_kind(warning).to_string(),
        message: printable(&warning.to_string()),
        file: Some(package.path().display().to_string()),
    })
}

#[cfg(test)]
mod tests;

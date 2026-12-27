//! `install()`'s arguments and packages (plan §11, P8.4): the options are
//! read strictly into the library's [`OperationRequest::Install`] — the
//! request `apvm wp install --zip` builds — after each zip is inspected
//! locally (plan §6.10), so Node and the CLI plan and apply the same way.
//!
//! No confirmation is asked (plan §11 "No prompts"): calling `install()`
//! accepts every reason the CLI would ask about — `replace` (`ifInstalled:
//! 'replace'` replaces files), `uninstall` (`'reinstall'` removes the
//! plugin's data and files first), `switch` (`activate` switches an active
//! sibling off unless `keepSiblings`), `network_switch` (on a multisite, a
//! switch beyond this site: a network-active sibling, or a network
//! activation's sibling on the other sites that activated it) and
//! `network_restore` (a reinstall re-activates network-wide a plugin that
//! was active on one site of a multisite). `dryRun: true` returns the plan,
//! which shows each of them.
//!
//! `apvm.installBuild()` (P8.7, [`crate::sites_install_build`]) reads the
//! same flags ([`read_flags`], [`call_in`]) and installs a build's packages
//! instead of zips.

use std::path::PathBuf;
use std::time::Duration;

use apvm_sites::ops::model::{
    Activation, IfInstalled, OperationRequest, PackageSource, PlanOptions,
};
use apvm_sites::ops::words;
use apvm_sites::{PluginPackage, VariantDetection, printable};
use napi::bindgen_prelude::Unknown;
use napi_derive::napi;

use crate::sites_input::{Fields, present};
use crate::sites_lifecycle::Operation;
use crate::sites_lifecycle_report::JsNote;
use crate::sites_query::one_of;

/// The method, for messages.
pub const INSTALL: &str = "install()";

/// The keys `install()`'s options may have (`apvm.installBuild()` takes
/// them all but `zips`).
pub(crate) const KEYS: &[&str] = &[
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

/// An `install()` call, read: the zips to inspect and how to install them
/// (no zips for `apvm.installBuild()`, which installs a build).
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
        self.operation_of(packages.into_iter().map(PackageSource::zip).collect())
    }

    /// The operation that installs `sources` (zips, or a build's declared
    /// packages) with this call's flags.
    ///
    /// # Arguments
    ///
    /// * `sources` - What to install, in order
    pub fn operation_of(&self, sources: Vec<PackageSource>) -> Operation {
        Operation {
            request: OperationRequest::Install {
                sources,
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
pub(crate) struct Flags {
    /// `ifInstalled` (`None`: `fail`).
    pub(crate) policy: Option<IfInstalled>,
    /// `activate`.
    pub(crate) activate: bool,
    /// `network`.
    pub(crate) network: bool,
    /// `keepSiblings`.
    pub(crate) keep_siblings: bool,
    /// `healthCheck` (`None`: not given, so on).
    pub(crate) health_check: Option<bool>,
    /// `allowFileMods`.
    pub(crate) allow_file_mods: bool,
    /// `dryRun`.
    pub(crate) dry_run: bool,
    /// `lockWaitSecs` (`None`: not given).
    pub(crate) lock_wait: Option<Duration>,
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
    install_call(zips, read_flags(&fields, INSTALL)?)
}

/// Read the install flags of `fields` (every [`KEYS`] but `zips`).
///
/// # Arguments
///
/// * `fields` - The options record, its keys checked
/// * `what` - The call, for messages
///
/// # Errors
///
/// A message for a wrong type, an `ifInstalled` outside its values or a
/// bad `lockWaitSecs`.
pub(crate) fn read_flags(fields: &Fields<'_, '_>, what: &str) -> Result<Flags, String> {
    let flag = |key: &str| fields.bool(key).map(|value| value.unwrap_or(false));
    Ok(Flags {
        policy: fields
            .string("ifInstalled")?
            .as_deref()
            .map(|text| policy_in(text, what))
            .transpose()?,
        activate: flag("activate")?,
        network: flag("network")?,
        keep_siblings: flag("keepSiblings")?,
        health_check: fields.bool("healthCheck")?,
        allow_file_mods: flag("allowFileMods")?,
        dry_run: flag("dryRun")?,
        lock_wait: fields.lock_wait()?,
    })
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

/// `text` as `install()`'s `ifInstalled` policy ([`policy_in`]).
#[cfg(test)]
fn policy(text: &str) -> Result<IfInstalled, String> {
    policy_in(text, INSTALL)
}

/// `text` as an `ifInstalled` policy.
///
/// # Arguments
///
/// * `text` - The value given
/// * `what` - The call, for messages
///
/// # Errors
///
/// A message naming the allowed values.
fn policy_in(text: &str, what: &str) -> Result<IfInstalled, String> {
    JsIfInstalled::ALL
        .iter()
        .find(|member| member.as_str() == text)
        .map(|member| member.policy())
        .ok_or_else(|| {
            let allowed = JsIfInstalled::ALL.map(JsIfInstalled::as_str);
            one_of(what, "options.ifInstalled", &allowed, text)
        })
}

/// The `install()` call `zips` and `flags` make ([`call_in`]).
///
/// # Errors
///
/// As [`call_in`].
fn install_call(zips: Vec<PathBuf>, flags: Flags) -> Result<InstallCall, String> {
    call_in(INSTALL, zips, flags)
}

/// The call `zips` and `flags` make (pure).
///
/// # Arguments
///
/// * `what` - The call, for messages
/// * `zips` - The zips (none for a build)
/// * `flags` - The flags as read
///
/// # Errors
///
/// `network` or `keepSiblings` without `activate` (as the CLI's flags
/// require `--activate`).
pub(crate) fn call_in(what: &str, zips: Vec<PathBuf>, flags: Flags) -> Result<InstallCall, String> {
    for (given, key) in [
        (flags.network, "network"),
        (flags.keep_siblings, "keepSiblings"),
    ] {
        if given && !flags.activate {
            return Err(format!("{what}: `options.{key}` needs `activate: true`"));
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

// =============================================================================
// Packages in the report
// =============================================================================

/// An inspected zip, as an install's report lists it.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsPackage {
    /// The plugin's slug (its folder).
    pub plugin: String,
    /// Its `Plugin Name` header (raw: escape before printing).
    pub name: String,
    /// Its `Version` header (raw: escape before printing), if any.
    pub version: Option<String>,
    /// The variant its markers name (`pro-de`); `null` when they cannot
    /// tell or the plugin has no variants.
    pub variant: Option<String>,
    /// Whether the variant is known; `null` without variants.
    pub variant_known: Option<bool>,
    /// The zip's absolute path as resolved at the call (a relative one
    /// joined to the current directory; `..` and symlinks kept).
    pub file: String,
    /// Its size in bytes.
    pub size: f64,
    /// Its SHA-256, lowercase hex. For a package with a license
    /// (`installBuild()`'s `license`, or a licensed zip given to
    /// `install()`), keep it to yourself: whoever has the license's email
    /// and the same build can guess the key from it.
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
    /// One run log line per package (`package <n>: zips[<i>] <record>`,
    /// [`words::package_record`], which leaves out a licensed one's hash;
    /// the CLI's label is `--zip`).
    pub log: Vec<String>,
}

impl RunInputs {
    /// What the inspected `packages` bring to the run.
    ///
    /// # Arguments
    ///
    /// * `packages` - The zips, inspected, in the order given
    pub fn of(packages: &[PluginPackage]) -> Self {
        Self::labelled(packages, |index| format!("zips[{index}]"))
    }

    /// What a build's `packages` bring to the run (`apvm.installBuild()`):
    /// their log lines say `build` where a zip's say `zips[<i>]`.
    ///
    /// # Arguments
    ///
    /// * `packages` - The built packages, in declaration order
    pub fn built(packages: &[PluginPackage]) -> Self {
        Self::labelled(packages, |_| "build".to_string())
    }

    /// What `packages` bring, each logged as `package <n>: <label> <record>`.
    ///
    /// # Arguments
    ///
    /// * `packages` - The inspected packages, in order
    /// * `label` - Where the package at an index came from
    fn labelled(packages: &[PluginPackage], label: impl Fn(usize) -> String) -> Self {
        Self {
            packages: packages.iter().map(JsPackage::from).collect(),
            warnings: packages.iter().flat_map(package_warnings).collect(),
            log: packages
                .iter()
                .enumerate()
                .map(|(index, package)| {
                    format!(
                        "package {}: {} {}",
                        index + 1,
                        label(index),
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

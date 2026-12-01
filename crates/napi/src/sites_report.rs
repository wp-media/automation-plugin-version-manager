//! The reports `SiteManager`'s methods resolve with, and their conversions
//! from the library's results (plan §11 "Resolve vs reject").
//!
//! Every report lists each targeted site in inventory order: a site that
//! could not be reached or read is that site's `error` (its stable
//! snake_case `code`, plan §4.5), never a rejection, and never hides the
//! others. The shapes follow the CLI's `--json` documents (`apvm site test`,
//! `apvm wp list`, `apvm wp status`) in camelCase. Nullable fields are
//! always present (`null`, never missing). Text from the sites (names,
//! titles, versions, files, messages) is the sites' own, unescaped: escape
//! it before showing it in a terminal.

use std::path::Path;

use apvm_sites::ops::list::{ListedPlugin, SiteListing};
use apvm_sites::ops::model::{PluginSelection, SiteVariant};
use apvm_sites::ops::status::{
    Check, Observed, SiteStatus, StatusReport, StatusRow, Unselected, Verdict,
};
use apvm_sites::remote::{Account, Creation, Identity};
use apvm_sites::wp::probe::{ResolvedWpUser, UpgradeDir};
use apvm_sites::wp::{ProbeWarning, SiteProbe, Slug};
use apvm_sites::{Code, Error, SiteResult, SitesReport, TargetWarning};
use napi_derive::napi;

use crate::sites_progress::count;

// =============================================================================
// Shared
// =============================================================================

/// Why a site could not be reached or read.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsSiteError {
    /// The stable snake_case code (plan §4.5: `ssh_unreachable`,
    /// `sudo_password_required`, `not_wordpress`, …).
    pub code: String,
    /// What happened, for people.
    pub message: String,
}

impl From<&Error> for JsSiteError {
    /// The JS form of a site's failure.
    fn from(error: &Error) -> Self {
        Self {
            code: error.code().as_str().to_string(),
            message: error.to_string(),
        }
    }
}

/// The selection's warnings, as text.
///
/// # Arguments
///
/// * `warnings` - The library's warnings
fn texts(warnings: &[TargetWarning]) -> Vec<String> {
    warnings.iter().map(ToString::to_string).collect()
}

/// A path as JS text (lossy on non-UTF-8 names).
///
/// # Arguments
///
/// * `path` - The path
pub(crate) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A run's notes for the report: the selection's warnings, then the run
/// log's own problems (a log that could not be started or written whole).
///
/// # Arguments
///
/// * `selection` - The selection's warnings
/// * `log_notes` - The run log's problems
fn notes(selection: &[TargetWarning], log_notes: Vec<String>) -> Vec<String> {
    let mut all = texts(selection);
    all.extend(log_notes);
    all
}

/// Where the run log was written, and what went wrong with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LogOutcome {
    /// The log's path, when it was written whole.
    pub path: Option<String>,
    /// Why it was not (a warning each).
    pub notes: Vec<String>,
}

// =============================================================================
// Probe
// =============================================================================

/// A user or group on the server.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsAccount {
    /// The numeric id.
    pub id: u32,
    /// The name, when it has one apvm can use.
    pub name: Option<String>,
}

impl From<&Account> for JsAccount {
    /// The JS form of an account.
    fn from(account: &Account) -> Self {
        Self {
            id: account.id,
            name: account.name.as_ref().map(|name| name.as_str().to_string()),
        }
    }
}

/// The SSH login user and the server's tools.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsLogin {
    /// The login user.
    pub user: JsAccount,
    /// Its primary group.
    pub group: JsAccount,
    /// Every group id it belongs to.
    pub groups: Vec<u32>,
    /// `$SHELL`, when set.
    pub shell: Option<String>,
    /// Where `sudo` is, if installed.
    pub sudo: Option<String>,
    /// Where `runuser` is, if installed.
    pub runuser: Option<String>,
    /// The first checksum tool found (`sha256sum`, `shasum`, `openssl`).
    pub checksum: Option<String>,
    /// Where the login user finds the site's WP-CLI program.
    pub wp_cli: Option<String>,
}

/// The plugins directory the probe measured.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsPluginsDir {
    /// Its physical path.
    pub path: String,
    /// Its owner.
    pub owner: JsAccount,
    /// Its group.
    pub group: JsAccount,
    /// Its mode, four octal digits (`2775`).
    pub mode: String,
    /// Whether only root's `stat` could read it.
    pub read_by_root: bool,
}

/// Who WP-CLI runs as on the site, and the ownership plugin files get.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsIdentity {
    /// How it switches users.
    #[napi(ts_type = "'login' | 'sudo' | 'runuser'")]
    pub switch: String,
    /// The command prefix, as shown (`sudo -u www-data -g www-data`, or
    /// `the login user`).
    pub runs_as: String,
    /// The uid WP-CLI runs with.
    pub uid: u32,
    /// `at_creation` when new files get the owner and group below,
    /// `check_after` when the post-install check repairs them.
    #[napi(ts_type = "'at_creation' | 'check_after'")]
    pub creation: String,
    /// The owner plugin files must have.
    pub owner: JsAccount,
    /// The group plugin files must have.
    pub group: JsAccount,
}

/// WP-CLI on the site.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsWpCli {
    /// Its version (`cli version`).
    pub version: String,
    /// Where the login user finds the program, when it does.
    pub path: Option<String>,
}

/// What WordPress reports (observations, never trusted for the identity).
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsWordPress {
    /// WordPress's version.
    pub version: String,
    /// PHP's version.
    pub php_version: String,
    /// Whether it is a multisite network.
    pub multisite: bool,
    /// The `siteurl` option.
    pub siteurl: String,
    /// The `home` option.
    pub home: String,
    /// Whether `DISALLOW_FILE_MODS` is set.
    pub disallow_file_mods: bool,
}

/// What the identity can do.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsCapabilities {
    /// Whether it can write the plugins directory.
    pub plugins_dir_writable: bool,
    /// WordPress's upgrade directory: `missing` means WordPress creates it
    /// (the content directory is writable), `missing_not_creatable` that
    /// it cannot.
    #[napi(
        ts_type = "'writable' | 'not_writable' | 'missing' | 'missing_not_creatable' | 'unknown'"
    )]
    pub upgrade_dir: String,
    /// Free KiB in the remote temporary directory, when known.
    pub tmp_free_kib: Option<f64>,
    /// Free KiB in the content directory, when known.
    pub content_free_kib: Option<f64>,
}

/// The WordPress user plugin changes act as (plan §6.16).
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsWpUser {
    /// Its ID (what apvm passes as `--user=<id>`).
    pub id: f64,
    /// Its login, when WordPress gave a usable one.
    pub login: Option<String>,
    /// `picked` (the site sets no `wpUser`) or `configured`.
    #[napi(ts_type = "'picked' | 'configured'")]
    pub source: String,
}

impl From<&ResolvedWpUser> for JsWpUser {
    /// The JS form of the probe's user.
    fn from(user: &ResolvedWpUser) -> Self {
        Self {
            // WordPress IDs are far below 2^53: exact as a JS number.
            id: user.id.get() as f64,
            login: user.login.clone(),
            source: user.source.as_str().to_string(),
        }
    }
}

/// A finding of the probe that does not stop reads.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsProbeWarning {
    /// Its stable code, when it has one (`plugins_dir_not_writable`,
    /// `wp_user_missing`).
    pub code: Option<String>,
    /// What it means.
    pub message: String,
}

impl From<&ProbeWarning> for JsProbeWarning {
    /// The JS form of a probe warning.
    fn from(warning: &ProbeWarning) -> Self {
        Self {
            code: warning.code().map(|code| code.as_str().to_string()),
            message: warning.to_string(),
        }
    }
}

/// What a site's probe found (plan §6.2).
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsSiteProbe {
    /// The login user and tools.
    pub login: JsLogin,
    /// The plugins directory.
    pub plugins_dir: JsPluginsDir,
    /// Who WP-CLI runs as.
    pub identity: JsIdentity,
    /// WP-CLI.
    pub wp_cli: JsWpCli,
    /// WordPress.
    pub wordpress: JsWordPress,
    /// What the identity can do.
    pub capabilities: JsCapabilities,
    /// The WordPress user plugin changes act as; `null` when the site's
    /// `wpUser` is `false`, or when no user is eligible (then `warnings`
    /// has `wp_user_missing`).
    pub wp_user: Option<JsWpUser>,
    /// Findings that do not stop reads.
    pub warnings: Vec<JsProbeWarning>,
    /// PHP notices printed around WordPress's facts (escaped excerpts).
    pub php_notices: Vec<String>,
}

impl From<&SiteProbe> for JsSiteProbe {
    /// The JS form of a probe.
    fn from(probe: &SiteProbe) -> Self {
        let host = &probe.host;
        let identity = &probe.identity;
        let facts = &probe.facts;
        let caps = &probe.capabilities;
        Self {
            login: JsLogin {
                user: JsAccount::from(&host.login.user),
                group: JsAccount::from(&host.login.group),
                groups: host.login.groups.clone(),
                shell: host.shell.clone(),
                sudo: host.sudo.clone(),
                runuser: host.runuser.clone(),
                checksum: host.checksum.clone(),
                wp_cli: host.wp_cli_path.clone(),
            },
            plugins_dir: JsPluginsDir {
                path: probe.plugins_dir.path.clone(),
                owner: JsAccount::from(&probe.plugins_dir.ownership.owner),
                group: JsAccount::from(&probe.plugins_dir.ownership.group),
                mode: format!("{:04o}", probe.plugins_dir.ownership.mode.bits()),
                read_by_root: probe.plugins_dir.read_by_root,
            },
            identity: JsIdentity {
                switch: switch_name(&identity.identity).to_string(),
                runs_as: identity_text(&identity.identity),
                uid: identity.uid,
                creation: creation_name(identity.creation).to_string(),
                owner: JsAccount::from(&identity.reference.owner),
                group: JsAccount::from(&identity.reference.group),
            },
            wp_cli: JsWpCli {
                version: probe.wp_cli_version.to_string(),
                path: host.wp_cli_path.clone(),
            },
            wordpress: JsWordPress {
                version: facts.wp_version.clone(),
                php_version: facts.php_version.clone(),
                multisite: facts.multisite,
                siteurl: facts.siteurl.clone(),
                home: facts.home.clone(),
                disallow_file_mods: facts.disallow_file_mods,
            },
            capabilities: JsCapabilities {
                plugins_dir_writable: caps.plugins_dir_writable,
                upgrade_dir: upgrade_dir_name(caps.upgrade_dir).to_string(),
                tmp_free_kib: caps.tmp_free_kib.map(|kib| kib as f64),
                content_free_kib: caps.content_free_kib.map(|kib| kib as f64),
            },
            wp_user: probe.wp_user.as_ref().map(JsWpUser::from),
            warnings: probe.warnings.iter().map(JsProbeWarning::from).collect(),
            php_notices: probe.notices.lines().to_vec(),
        }
    }
}

/// How the identity switches users: `login`, `sudo` or `runuser`.
///
/// # Arguments
///
/// * `identity` - The identity
fn switch_name(identity: &Identity) -> &'static str {
    match identity {
        Identity::Sudo { .. } => "sudo",
        Identity::Runuser { .. } => "runuser",
        // The login user, and any identity a later library adds that
        // switches nothing apvm knows of.
        _ => "login",
    }
}

/// The identity as shown: `the login user`, or its prefix without the
/// flags that never change (`sudo -u www-data -g www-data`).
///
/// # Arguments
///
/// * `identity` - The identity
fn identity_text(identity: &Identity) -> String {
    match identity {
        Identity::Sudo {
            user,
            group: Some(group),
        } => format!("sudo -u {} -g {}", user.as_str(), group.as_str()),
        Identity::Sudo { user, group: None } => format!("sudo -u {}", user.as_str()),
        Identity::Runuser { user, group } => {
            format!("runuser -u {} -g {}", user.as_str(), group.as_str())
        }
        _ => "the login user".to_string(),
    }
}

/// The name of `creation`.
///
/// # Arguments
///
/// * `creation` - Whether new files get the reference owner and group
fn creation_name(creation: Creation) -> &'static str {
    match creation {
        Creation::AtCreation => "at_creation",
        // `CheckAfter`, and whatever a later library adds: the safe
        // reading is that files are checked.
        _ => "check_after",
    }
}

/// The name of the upgrade directory's state.
///
/// # Arguments
///
/// * `dir` - What the probe found
fn upgrade_dir_name(dir: UpgradeDir) -> &'static str {
    match dir {
        UpgradeDir::Writable => "writable",
        UpgradeDir::NotWritable => "not_writable",
        UpgradeDir::Missing {
            content_writable: true,
        } => "missing",
        UpgradeDir::Missing {
            content_writable: false,
        } => "missing_not_creatable",
        _ => "unknown",
    }
}

/// One site's probe.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsSiteProbeResult {
    /// The site id.
    pub site: String,
    /// Whether the probe passed.
    pub ok: bool,
    /// Attempts made (always 1: a probe is never retried).
    pub attempts: u32,
    /// What it found; `null` when it failed.
    pub probe: Option<JsSiteProbe>,
    /// Why it failed; `null` when it passed.
    pub error: Option<JsSiteError>,
}

/// `SiteManager.probe()`'s result.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsProbeReport {
    /// Whether every site's probe passed.
    pub ok: bool,
    /// Every site, in inventory order.
    pub sites: Vec<JsSiteProbeResult>,
    /// What to know about the selection of sites and the run log.
    pub warnings: Vec<String>,
    /// The run log, when one was written.
    pub log: Option<String>,
}

impl JsProbeReport {
    /// The JS form of a probe run.
    ///
    /// # Arguments
    ///
    /// * `report` - The library's report
    /// * `log` - The run log's outcome
    pub(crate) fn new(report: &SitesReport<SiteProbe>, log: LogOutcome) -> Self {
        Self {
            ok: report.ok(),
            sites: report.sites.iter().map(probe_result).collect(),
            warnings: notes(&report.warnings, log.notes),
            log: log.path,
        }
    }
}

/// One site's probe result.
///
/// # Arguments
///
/// * `site` - The library's result
fn probe_result(site: &SiteResult<SiteProbe>) -> JsSiteProbeResult {
    JsSiteProbeResult {
        site: site.site.clone(),
        ok: site.outcome.is_ok(),
        attempts: site.attempts,
        probe: site.outcome.as_ref().ok().map(JsSiteProbe::from),
        error: site.outcome.as_ref().err().map(JsSiteError::from),
    }
}

// =============================================================================
// List
// =============================================================================

/// A plugin on a site.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsListedPlugin {
    /// WP-CLI's name (`akismet`, `hello`, `advanced-cache.php`).
    pub name: String,
    /// WP-CLI's status (`active`, `inactive`, `active-network`,
    /// `must-use`, `dropin`, or one this build does not know).
    pub status: String,
    /// The `Version` header, if any.
    pub version: Option<String>,
    /// The main file (`akismet/akismet.php`).
    pub file: String,
    /// The `Plugin Name` header, if any.
    pub title: Option<String>,
    /// The variant of an apvm plugin with variants: its name (`pro-en`),
    /// or the family's undetermined label (`pro-?`); `null` without
    /// variants.
    pub variant: Option<String>,
    /// Whether `variant` names the variant (`false` for `pro-?`); `null`
    /// without variants.
    pub variant_known: Option<bool>,
}

impl From<&ListedPlugin> for JsListedPlugin {
    /// The JS form of a listed plugin.
    fn from(plugin: &ListedPlugin) -> Self {
        Self {
            name: plugin.name.clone(),
            status: plugin.status.as_str().to_string(),
            version: plugin.version.clone(),
            file: plugin.file.clone(),
            title: plugin.title.clone(),
            variant: plugin.variant.as_ref().map(|v| v.label.clone()),
            variant_known: plugin.variant.as_ref().map(|v| is_known(&v.detected)),
        }
    }
}

/// Whether the markers named the variant.
///
/// # Arguments
///
/// * `variant` - What the markers say
fn is_known(variant: &SiteVariant) -> bool {
    matches!(variant, SiteVariant::Known(_))
}

/// One site's plugins.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsSiteListing {
    /// The site id.
    pub site: String,
    /// Whether it was listed.
    pub ok: bool,
    /// Attempts made (connection failures are tried again, at most 3).
    pub attempts: u32,
    /// The plugins the filter kept, in WP-CLI's order; `null` when the
    /// site failed.
    pub plugins: Option<Vec<JsListedPlugin>>,
    /// Plugins WP-CLI listed without a name (a file name that is not
    /// valid UTF-8): they exist but are not shown; `null` when the site
    /// failed.
    pub unnamed: Option<u32>,
    /// What is worth telling about the site's plugins.
    pub warnings: Vec<String>,
    /// Why it could not be listed; `null` when it was.
    pub error: Option<JsSiteError>,
}

/// `SiteManager.listPlugins()`'s result.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsListReport {
    /// Whether every site was listed.
    pub ok: bool,
    /// Every site, in inventory order.
    pub sites: Vec<JsSiteListing>,
    /// What to know about the selection of sites and the run log.
    pub warnings: Vec<String>,
    /// The run log, when one was written.
    pub log: Option<String>,
}

impl JsListReport {
    /// The JS form of a list run.
    ///
    /// # Arguments
    ///
    /// * `report` - The library's report
    /// * `log` - The run log's outcome
    pub(crate) fn new(report: &SitesReport<SiteListing>, log: LogOutcome) -> Self {
        Self {
            ok: report.ok(),
            sites: report.sites.iter().map(site_listing).collect(),
            warnings: notes(&report.warnings, log.notes),
            log: log.path,
        }
    }
}

/// One site's listing.
///
/// # Arguments
///
/// * `site` - The library's result
fn site_listing(site: &SiteResult<SiteListing>) -> JsSiteListing {
    let listing = site.outcome.as_ref().ok();
    JsSiteListing {
        site: site.site.clone(),
        ok: listing.is_some(),
        attempts: site.attempts,
        plugins: listing.map(|l| l.plugins.iter().map(JsListedPlugin::from).collect()),
        unnamed: listing.map(|l| count(l.unnamed)),
        warnings: listing
            .map(|l| l.warnings.iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        error: site.outcome.as_ref().err().map(JsSiteError::from),
    }
}

// =============================================================================
// Status
// =============================================================================

/// One requested plugin on one site, checked.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsStatusRow {
    /// The site id.
    pub site: String,
    /// The slug; `null` for a `project`/`all` selection on a site that
    /// failed, or a plugin `all` cannot select.
    pub plugin: Option<String>,
    /// `absent`, WP-CLI's status, or `null` when it cannot be told.
    pub status: Option<String>,
    /// The `Version` header, if any.
    pub version: Option<String>,
    /// The variant (`pro-en`, `pro-?`), for plugins with variants.
    pub variant: Option<String>,
    /// Whether `variant` names the variant; `null` without one.
    pub variant_known: Option<bool>,
    /// The main file, when installed (or `all` cannot select it and WP-CLI
    /// printed it).
    pub file: Option<String>,
    /// The row's check; `null` for a row told by a plain query (nothing
    /// asserted).
    #[napi(ts_type = "'met' | 'not_met' | 'undetermined'")]
    pub check: Option<String>,
    /// `expectation_not_met`, `undetermined`, or the site's failure code.
    pub code: Option<String>,
    /// Why it is not met or undetermined.
    pub message: Option<String>,
}

/// One site of a status query.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsSiteStatus {
    /// The site id.
    pub site: String,
    /// Whether it was read.
    pub ok: bool,
    /// Attempts made (connection failures are tried again, at most 3).
    pub attempts: u32,
    /// What is worth telling about its plugins.
    pub warnings: Vec<String>,
    /// Why it could not be read; `null` when it was.
    pub error: Option<JsSiteError>,
}

/// `SiteManager.status()`'s result (plan §6.15).
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsStatusReport {
    /// `met` (every row met, or told), `not_met` (an expectation is
    /// definitively not met), else `undetermined` (something could not be
    /// checked: never reported as absent). The CLI's exit 0 / 1 / 3.
    #[napi(ts_type = "'met' | 'not_met' | 'undetermined'")]
    pub verdict: String,
    /// Whether the verdict is `met`.
    pub ok: bool,
    /// One per site × requested plugin, absent ones included, in
    /// inventory order.
    pub rows: Vec<JsStatusRow>,
    /// Every site, in inventory order.
    pub sites: Vec<JsSiteStatus>,
    /// What to know about the selection of sites and the run log.
    pub warnings: Vec<String>,
    /// The run log, when one was written.
    pub log: Option<String>,
}

/// One row of the report, before conversion: a checked row, a plugin
/// `all` could not select, or a requested plugin on a failed site.
#[derive(Debug, Clone, Copy)]
enum Line<'a> {
    /// A checked row.
    Row(&'a StatusRow),
    /// A plugin `all` could not select: undetermined, without a slug.
    Unselected(&'a Unselected),
    /// A plugin (`None`: a `project`/`all` selection) on a failed site.
    Failed(Option<&'a Slug>, &'a Error),
}

impl Line<'_> {
    /// The line's verdict: its check's, or undetermined.
    fn verdict(&self) -> Verdict {
        match self {
            Self::Row(row) => row.check.verdict(),
            Self::Unselected(unselected) => unselected.verdict(),
            Self::Failed(..) => Verdict::Undetermined,
        }
    }
}

impl JsStatusReport {
    /// The JS form of a status query.
    ///
    /// # Arguments
    ///
    /// * `report` - The library's report
    /// * `plugins` - The selection (a failed site shows one row per slug)
    /// * `assertion` - Whether anything was asserted
    /// * `log` - The run log's outcome
    pub(crate) fn new(
        report: &StatusReport,
        plugins: &PluginSelection,
        assertion: bool,
        log: LogOutcome,
    ) -> Self {
        let lines = status_lines(report, plugins);
        let verdict = Verdict::worst(lines.iter().map(|(_, line)| line.verdict()));
        Self {
            verdict: verdict.as_str().to_string(),
            ok: verdict == Verdict::Met,
            rows: lines
                .iter()
                .map(|(site, line)| status_row(site, line, assertion))
                .collect(),
            sites: report.sites.iter().map(site_status).collect(),
            warnings: notes(&report.warnings, log.notes),
            log: log.path,
        }
    }
}

/// Every line of `report`, with its site id, in inventory order.
///
/// # Arguments
///
/// * `report` - The library's report
/// * `plugins` - The selection
fn status_lines<'a>(
    report: &'a StatusReport,
    plugins: &'a PluginSelection,
) -> Vec<(&'a str, Line<'a>)> {
    let mut lines = Vec::new();
    for site in &report.sites {
        let id = site.site.as_str();
        match &site.outcome {
            Ok(status) => site_lines(id, status, &mut lines),
            Err(error) => match plugins {
                PluginSelection::Slugs(slugs) => {
                    lines.extend(
                        slugs
                            .iter()
                            .map(|slug| (id, Line::Failed(Some(slug), error))),
                    );
                }
                _ => lines.push((id, Line::Failed(None, error))),
            },
        }
    }
    lines
}

/// A read site's lines: its rows, then the plugins `all` could not select.
///
/// # Arguments
///
/// * `id` - The site id
/// * `status` - Its rows
/// * `lines` - Receives the lines
fn site_lines<'a>(id: &'a str, status: &'a SiteStatus, lines: &mut Vec<(&'a str, Line<'a>)>) {
    lines.extend(status.rows.iter().map(|row| (id, Line::Row(row))));
    lines.extend(status.unselected.iter().map(|u| (id, Line::Unselected(u))));
}

/// One line as a JS row.
///
/// # Arguments
///
/// * `site` - The site id
/// * `line` - The line
/// * `assertion` - Whether anything was asserted
fn status_row(site: &str, line: &Line<'_>, assertion: bool) -> JsStatusRow {
    let mut row = JsStatusRow {
        site: site.to_string(),
        plugin: None,
        status: None,
        version: None,
        variant: None,
        variant_known: None,
        file: None,
        check: Some(Verdict::Undetermined.as_str().to_string()),
        code: None,
        message: None,
    };
    match line {
        Line::Failed(slug, error) => {
            row.plugin = slug.map(ToString::to_string);
            row.code = Some(error.code().as_str().to_string());
            row.message = Some(error.to_string());
        }
        Line::Unselected(unselected) => {
            row.status = Some(unselected.status.as_str().to_string());
            row.file = unselected.file.clone();
            row.code = Some(Code::Undetermined.as_str().to_string());
            row.message = Some(unselected.to_string());
        }
        Line::Row(checked) => fill_checked(&mut row, checked, assertion),
    }
    row
}

/// A checked row's fields.
///
/// # Arguments
///
/// * `row` - The JS row
/// * `checked` - The library's row
/// * `assertion` - Whether anything was asserted
fn fill_checked(row: &mut JsStatusRow, checked: &StatusRow, assertion: bool) {
    row.plugin = Some(checked.plugin.to_string());
    fill_observed(row, &checked.observed);
    let verdict = checked.check.verdict();
    let shown = assertion || verdict != Verdict::Met;
    row.check = shown.then(|| verdict.as_str().to_string());
    row.code = checked.check.code().map(|code| code.as_str().to_string());
    row.message = (!matches!(checked.check, Check::Met)).then(|| checked.check.to_string());
}

/// What the site shows for a row.
///
/// # Arguments
///
/// * `row` - The JS row
/// * `observed` - What the site shows
fn fill_observed(row: &mut JsStatusRow, observed: &Observed) {
    match observed {
        Observed::Absent => row.status = Some("absent".to_string()),
        Observed::Installed(plugin) => {
            let listed = JsListedPlugin::from(plugin);
            row.status = Some(listed.status);
            row.version = listed.version;
            row.file = Some(listed.file);
            row.variant = listed.variant;
            row.variant_known = listed.variant_known;
        }
        // Undetermined, and whatever a later library adds: nothing told.
        _ => {}
    }
}

/// One site of a status query.
///
/// # Arguments
///
/// * `site` - The library's result
fn site_status(site: &apvm_sites::ops::status::SiteStatusRun) -> JsSiteStatus {
    let status = site.outcome.as_ref().ok();
    JsSiteStatus {
        site: site.site.clone(),
        ok: status.is_some(),
        attempts: site.attempts,
        warnings: status
            .map(|s| s.warnings.iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        error: site.outcome.as_ref().err().map(JsSiteError::from),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use apvm_sites::ops::list::ListedVariant;
    use apvm_sites::ops::status::{Expectations, ExpectedState, Mismatch, SiteStatusRun};
    use apvm_sites::remote::AccountName;
    use apvm_sites::wp::PluginStatus;

    use super::*;

    /// A slug.
    fn slug(text: &str) -> Slug {
        Slug::new(text).unwrap()
    }

    /// A plugin installed as `status`, version 1.0, with `variant`.
    fn listed(name: &str, status: &str, variant: Option<SiteVariant>) -> ListedPlugin {
        ListedPlugin {
            name: name.into(),
            status: PluginStatus::parse(status),
            version: Some("1.0".into()),
            file: format!("{name}/{name}.php"),
            title: None,
            variant: variant.map(|detected| ListedVariant {
                label: match &detected {
                    SiteVariant::Known(name) => name.clone(),
                    SiteVariant::Unknown => "pro-?".into(),
                },
                detected,
            }),
        }
    }

    /// A site that could not be reached.
    fn unreachable() -> Error {
        Error::Timeout {
            after: Duration::from_secs(10),
            started: false,
        }
    }

    #[test]
    fn accounts_identities_and_states_have_stable_names() {
        let named = JsAccount::from(&Account::new(33, AccountName::new("www-data").ok()));
        assert_eq!((named.id, named.name.as_deref()), (33, Some("www-data")));
        assert_eq!(JsAccount::from(&Account::new(7, None)).name, None);
        let sudo = Identity::sudo("www-data", Some("www-data")).unwrap();
        assert_eq!(identity_text(&sudo), "sudo -u www-data -g www-data");
        assert_eq!(switch_name(&sudo), "sudo");
        let plain = Identity::sudo("ftpuser", None).unwrap();
        assert_eq!(identity_text(&plain), "sudo -u ftpuser");
        let runuser = Identity::runuser("ftpuser", "www-data").unwrap();
        assert_eq!(identity_text(&runuser), "runuser -u ftpuser -g www-data");
        assert_eq!(switch_name(&runuser), "runuser");
        assert_eq!(identity_text(&Identity::Login), "the login user");
        assert_eq!(switch_name(&Identity::Login), "login");
        assert_eq!(creation_name(Creation::AtCreation), "at_creation");
        assert_eq!(creation_name(Creation::CheckAfter), "check_after");
        let dirs = [
            (UpgradeDir::Writable, "writable"),
            (UpgradeDir::NotWritable, "not_writable"),
            (
                UpgradeDir::Missing {
                    content_writable: true,
                },
                "missing",
            ),
            (
                UpgradeDir::Missing {
                    content_writable: false,
                },
                "missing_not_creatable",
            ),
            (UpgradeDir::Unknown, "unknown"),
        ];
        for (dir, name) in dirs {
            assert_eq!(upgrade_dir_name(dir), name);
        }
    }

    #[test]
    fn probe_warnings_keep_their_code_when_they_have_one() {
        let missing = JsProbeWarning::from(&ProbeWarning::WpUserMissing);
        assert_eq!(missing.code.as_deref(), Some("wp_user_missing"));
        assert_eq!(
            JsProbeWarning::from(&ProbeWarning::NoChecksumTool).code,
            None
        );
    }

    #[test]
    fn listed_plugins_say_whether_their_variant_is_known() {
        let plain = JsListedPlugin::from(&listed("akismet", "active", None));
        assert_eq!((plain.variant, plain.variant_known), (None, None));
        assert_eq!(plain.status, "active");
        let known = listed(
            "backwpup-pro",
            "inactive",
            Some(SiteVariant::Known("pro-de".into())),
        );
        let known = JsListedPlugin::from(&known);
        assert_eq!(known.variant.as_deref(), Some("pro-de"));
        assert_eq!(known.variant_known, Some(true));
        let unknown = JsListedPlugin::from(&listed(
            "backwpup-pro",
            "active",
            Some(SiteVariant::Unknown),
        ));
        assert_eq!(unknown.variant.as_deref(), Some("pro-?"));
        assert_eq!(unknown.variant_known, Some(false));
    }

    #[test]
    fn a_listing_report_keeps_each_site_and_its_failure() {
        let report = SitesReport {
            sites: vec![
                SiteResult {
                    site: "a".into(),
                    attempts: 1,
                    outcome: Ok(SiteListing {
                        plugins: vec![listed("akismet", "active", None)],
                        unnamed: 2,
                        warnings: Vec::new(),
                    }),
                },
                SiteResult {
                    site: "b".into(),
                    attempts: 3,
                    outcome: Err(unreachable()),
                },
            ],
            warnings: Vec::new(),
        };
        let log = LogOutcome {
            path: None,
            notes: vec!["cannot start the run log".into()],
        };
        let js = JsListReport::new(&report, log);
        assert!(!js.ok);
        assert_eq!(js.warnings, ["cannot start the run log"]);
        assert_eq!(js.log, None);
        let (a, b) = (&js.sites[0], &js.sites[1]);
        assert!(a.ok && a.error.is_none());
        assert_eq!(a.unnamed, Some(2));
        assert_eq!(a.plugins.as_ref().map(Vec::len), Some(1));
        assert!(!b.ok);
        assert_eq!((b.attempts, b.plugins.as_ref(), b.unnamed), (3, None, None));
        assert_eq!(b.error.as_ref().map(|e| e.code.as_str()), Some("timeout"));
    }

    /// A status report of site `a` with `rows` and site `b` failed.
    fn status_report(rows: Vec<StatusRow>) -> StatusReport {
        StatusReport {
            sites: vec![
                SiteStatusRun {
                    site: "a".into(),
                    attempts: 1,
                    outcome: Ok(SiteStatus {
                        rows,
                        unselected: Vec::new(),
                        warnings: Vec::new(),
                    }),
                },
                SiteStatusRun {
                    site: "b".into(),
                    attempts: 3,
                    outcome: Err(unreachable()),
                },
            ],
            warnings: Vec::new(),
        }
    }

    /// A checked row of `plugin`.
    fn row(plugin: &str, observed: Observed, expectations: &Expectations) -> StatusRow {
        StatusRow {
            plugin: slug(plugin),
            check: expectations.evaluate(&observed),
            observed,
        }
    }

    #[test]
    fn status_rows_show_what_each_site_has_and_failed_sites_as_undetermined() {
        let active = Expectations::new().with_state(ExpectedState::Active);
        let rows = vec![
            row(
                "akismet",
                Observed::Installed(listed("akismet", "active", None)),
                &active,
            ),
            row("hello", Observed::Absent, &active),
        ];
        let report = status_report(rows);
        let plugins = PluginSelection::Slugs(vec![slug("akismet"), slug("hello")]);
        let js = JsStatusReport::new(&report, &plugins, true, LogOutcome::default());
        assert_eq!(js.verdict, "not_met");
        assert!(!js.ok);
        let checks: Vec<_> = js.rows.iter().map(|r| r.check.as_deref()).collect();
        assert_eq!(
            checks,
            [
                Some("met"),
                Some("not_met"),
                Some("undetermined"),
                Some("undetermined")
            ]
        );
        let met = &js.rows[0];
        assert_eq!(met.status.as_deref(), Some("active"));
        assert_eq!(met.file.as_deref(), Some("akismet/akismet.php"));
        assert_eq!((met.code.as_ref(), met.message.as_ref()), (None, None));
        let absent = &js.rows[1];
        assert_eq!(absent.status.as_deref(), Some("absent"));
        assert_eq!(absent.code.as_deref(), Some("expectation_not_met"));
        assert_eq!(
            absent.message.as_deref(),
            Some("expected active, found 'absent'")
        );
        // The failed site: one undetermined row per slug, with its code.
        let failed: Vec<_> = js.rows[2..]
            .iter()
            .map(|r| (r.site.as_str(), r.plugin.as_deref()))
            .collect();
        assert_eq!(failed, [("b", Some("akismet")), ("b", Some("hello"))]);
        assert_eq!(js.rows[2].code.as_deref(), Some("timeout"));
        assert_eq!(js.rows[2].status, None);
        assert_eq!(
            js.sites[1].error.as_ref().map(|e| e.code.as_str()),
            Some("timeout")
        );
        assert!(js.sites[0].ok);
    }

    #[test]
    fn a_plain_query_leaves_told_rows_unchecked_and_a_failed_selection_is_one_row() {
        let plain = Expectations::new();
        let rows = vec![row("akismet", Observed::Absent, &plain)];
        let report = status_report(rows);
        let js = JsStatusReport::new(
            &report,
            &PluginSelection::Project("backwpup".into()),
            false,
            LogOutcome::default(),
        );
        assert_eq!(js.rows.len(), 2);
        assert_eq!(js.rows[0].check, None);
        assert_eq!(js.rows[0].message, None);
        assert_eq!(
            (js.rows[1].site.as_str(), js.rows[1].plugin.as_ref()),
            ("b", None)
        );
        assert_eq!(js.verdict, "undetermined");
    }

    #[test]
    fn a_mismatch_lists_every_reason() {
        let expected = Expectations::new()
            .with_state(ExpectedState::Active)
            .with_version("2.0");
        let observed = Observed::Installed(listed("akismet", "inactive", None));
        let checked = row("akismet", observed, &expected);
        assert!(matches!(&checked.check, Check::NotMet(m) if m.len() == 2
            && matches!(m[1], Mismatch::Version { .. })));
        let js = status_row("a", &Line::Row(&checked), true);
        assert_eq!(js.check.as_deref(), Some("not_met"));
        assert_eq!(
            js.message.as_deref(),
            Some("expected active, found 'inactive'; expected version '2.0', found '1.0'")
        );
        assert_eq!(js.version.as_deref(), Some("1.0"));
    }
}

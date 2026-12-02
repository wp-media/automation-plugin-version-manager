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
use apvm_sites::ops::status::{RowOwnership, StatusLine, StatusReport, Verdict};
use apvm_sites::remote::Account;
use apvm_sites::wp::probe::ResolvedWpUser;
use apvm_sites::wp::{ProbeWarning, SiteProbe};
use apvm_sites::{Code, Error, SiteResult, SitesReport, TargetWarning};
use napi_derive::napi;

use crate::sites_lifecycle_report::JsOwnership;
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
                switch: identity.identity.as_str().to_string(),
                runs_as: identity.identity.to_string(),
                uid: identity.uid,
                creation: identity.creation.as_str().to_string(),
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
                upgrade_dir: caps.upgrade_dir.as_str().to_string(),
                tmp_free_kib: caps.tmp_free_kib.map(|kib| kib as f64),
                content_free_kib: caps.content_free_kib.map(|kib| kib as f64),
            },
            wp_user: probe.wp_user.as_ref().map(JsWpUser::from),
            warnings: probe.warnings.iter().map(JsProbeWarning::from).collect(),
            php_notices: probe.notices.lines().to_vec(),
        }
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
#[derive(Debug, Clone, PartialEq)]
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
    /// Its ownership check (`ownership: true`, an installed regular
    /// plugin's that ran); `null` otherwise (why it did not run is in
    /// `message`).
    pub ownership: Option<JsOwnership>,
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
#[derive(Debug, Clone, PartialEq)]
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
        let lines = report.lines(plugins);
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

/// One line as a JS row.
///
/// # Arguments
///
/// * `site` - The site id
/// * `line` - The line
/// * `assertion` - Whether anything was asserted
fn status_row(site: &str, line: &StatusLine<'_>, assertion: bool) -> JsStatusRow {
    let fields = line.fields(assertion);
    let text = |value: Option<&str>| value.map(str::to_string);
    JsStatusRow {
        site: site.to_string(),
        plugin: text(fields.plugin),
        status: text(fields.status),
        version: text(fields.version),
        variant: text(fields.variant),
        variant_known: fields.variant_known,
        file: text(fields.file),
        check: text(fields.check.map(Verdict::as_str)),
        code: text(fields.code.map(Code::as_str)),
        message: fields.message,
        ownership: match line {
            StatusLine::Row(row) => match &row.ownership {
                Some(RowOwnership::Checked(report)) => Some(JsOwnership::from(report.as_ref())),
                _ => None,
            },
            _ => None,
        },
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
    use apvm_sites::ops::ownership::{Expected, Listing, OwnershipReport};
    use apvm_sites::ops::report::OWNERSHIP_OFF;
    use apvm_sites::ops::status::{
        Check, Expectations, ExpectedState, Mismatch, Observed, SiteStatus, SiteStatusRun,
        StatusRow,
    };
    use apvm_sites::remote::AccountName;
    use apvm_sites::remote::OwnerIds;
    use apvm_sites::wp::PluginStatus;
    use apvm_sites::wp::Slug;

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
    fn accounts_show_their_id_and_usable_name() {
        let named = JsAccount::from(&Account::new(33, AccountName::new("www-data").ok()));
        assert_eq!((named.id, named.name.as_deref()), (33, Some("www-data")));
        assert_eq!(JsAccount::from(&Account::new(7, None)).name, None);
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
            ownership: None,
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
        let js = status_row("a", &StatusLine::Row(&checked), true);
        assert_eq!(js.check.as_deref(), Some("not_met"));
        assert_eq!(
            js.message.as_deref(),
            Some("expected active, found 'inactive'; expected version '2.0', found '1.0'")
        );
        assert_eq!(js.version.as_deref(), Some("1.0"));
    }

    /// `akismet` installed, its ownership `checked` as given.
    fn owned_row(ownership: RowOwnership) -> StatusRow {
        let expectations = Expectations::new().with_ownership(true);
        let observed = Observed::Installed(listed("akismet", "active", None));
        let check = expectations
            .evaluate(&observed)
            .with_ownership(Some(&ownership));
        StatusRow {
            plugin: slug("akismet"),
            check,
            observed,
            ownership: Some(ownership),
        }
    }

    #[test]
    fn an_ownership_check_is_met_not_met_or_undetermined_and_shows_its_findings() {
        let expected = Expected::new(OwnerIds { uid: 501, gid: 20 }, 0o775);
        let clean = OwnershipReport::new("/p/akismet", expected);
        // Met: the findings come with the row.
        let met = owned_row(RowOwnership::Checked(Box::new(clean.clone())));
        let js = status_row("a", &StatusLine::Row(&met), true);
        assert_eq!(js.check.as_deref(), Some("met"));
        let ownership = js.ownership.expect("checked");
        assert_eq!(ownership.entry, "/p/akismet");
        assert_eq!(ownership.expected.dir_bits, "0070");
        assert_eq!((ownership.commands.len(), ownership.precaution), (0, None));
        // Not met: what mismatches, and what an administrator can run.
        let mut mismatched = clean;
        mismatched.findings.dirs = Some(Listing::default());
        if let Some(dirs) = mismatched.findings.dirs.as_mut() {
            dirs.count = 1;
            dirs.entries = vec!["'/p/akismet'".into()];
        }
        mismatched.commands = vec!["chmod g+rwx -- '/p/akismet'".into()];
        let not_met = owned_row(RowOwnership::Checked(Box::new(mismatched)));
        let js = status_row("a", &StatusLine::Row(&not_met), true);
        assert_eq!(js.check.as_deref(), Some("not_met"));
        assert_eq!(js.code.as_deref(), Some("expectation_not_met"));
        assert!(
            js.message
                .as_deref()
                .unwrap_or("")
                .starts_with("ownership: "),
            "{:?}",
            js.message
        );
        let ownership = js.ownership.expect("checked");
        assert_eq!(ownership.findings.dirs.map(|d| d.count), Some(1.0));
        assert!(ownership.precaution.is_some());
        // Undetermined: not checked (the site's policy is off), no findings.
        let off = owned_row(RowOwnership::NotChecked(OWNERSHIP_OFF.into()));
        let js = status_row("a", &StatusLine::Row(&off), true);
        assert_eq!(js.check.as_deref(), Some("undetermined"));
        assert_eq!(js.code.as_deref(), Some("undetermined"));
        assert_eq!(
            js.message,
            Some(format!("ownership not checked: {OWNERSHIP_OFF}"))
        );
        assert_eq!(js.ownership, None);
        let report = status_report(vec![off]);
        let plugins = PluginSelection::Slugs(vec![slug("akismet")]);
        let js = JsStatusReport::new(&report, &plugins, true, LogOutcome::default());
        assert_eq!(js.verdict, "undetermined");
    }
}

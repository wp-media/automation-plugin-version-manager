//! How tests are shown: one block per server or site for people, one
//! `--json` document (`"schema": 1`) for scripts. A failure shows its
//! stable code, the library's message and the CLI's remedies
//! ([`super::remedy`]); host keys ssh recorded on the way, and those it
//! could only trust for this run, are always shown.

use apvm_sites::remote::HostKeyNotices;
use apvm_sites::wp::WpUserSource;
use apvm_sites::{EntityKind, Error, ResolvedServer, TargetWarning};
use serde::Serialize;

use super::TestReport;
use super::check::{Login, ServerCheck, SiteCheck, SiteSummary, WpUserSummary};
use super::remedy::{Context, Subject, remedies, warning_remedies};
use crate::commands::inventory::{Failure, count, destination, json_document, table};

/// One tested server, with what the test found.
pub struct ServerResult<'a> {
    /// The server, with its effective SSH settings.
    pub server: &'a ResolvedServer,
    /// The test's result.
    pub check: &'a ServerCheck,
    /// Whether `server add` is adding it (remedies are flags to pass).
    pub adding: bool,
}

impl ServerResult<'_> {
    /// Whether the test passed.
    pub fn ok(&self) -> bool {
        self.check.outcome.is_ok()
    }

    /// What `server add` tells about this test.
    pub fn report(&self) -> TestReport<'_> {
        let results = std::slice::from_ref(self);
        TestReport {
            kind: EntityKind::Server,
            id: &self.server.id,
            failed: self.check.outcome.as_ref().err(),
            text: servers_text(results),
            hints: servers_hints(results),
            trusted: trusted_keys(&self.check.host_keys, self.server),
        }
    }

    /// The remedies' context.
    fn context(&self) -> Context<'_> {
        Context {
            server: self.server,
            subject: Subject::Server {
                adding: self.adding,
            },
        }
    }
}

/// One tested site, with what the probe found.
pub struct SiteResult<'a> {
    /// The site id.
    pub id: &'a str,
    /// Its server, with its effective SSH settings.
    pub server: &'a ResolvedServer,
    /// The test's result.
    pub check: &'a SiteCheck,
    /// Whether `site add` is adding it (remedies are flags to pass).
    pub adding: bool,
}

impl SiteResult<'_> {
    /// Whether the probe passed.
    pub fn ok(&self) -> bool {
        self.check.outcome.is_ok()
    }

    /// What `site add` tells about this test.
    pub fn report(&self) -> TestReport<'_> {
        let results = std::slice::from_ref(self);
        TestReport {
            kind: EntityKind::Site,
            id: self.id,
            failed: self.check.outcome.as_ref().err(),
            text: sites_text(results),
            hints: sites_hints(results),
            trusted: trusted_keys(&self.check.host_keys, self.server),
        }
    }

    /// The remedies' context.
    fn context(&self) -> Context<'_> {
        Context {
            server: self.server,
            subject: Subject::Site {
                id: self.id,
                adding: self.adding,
            },
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Text
// ─────────────────────────────────────────────────────────────────────────────

/// The text report of server tests: one block each, a blank line between
/// them, and a count when there are several.
///
/// # Arguments
///
/// * `results` - The tests, in the order asked
pub fn servers_text(results: &[ServerResult<'_>]) -> String {
    let blocks: Vec<String> = results.iter().map(server_text).collect();
    let passed = results.iter().filter(|result| result.ok()).count();
    joined(blocks, passed, results.len(), "server", "connected")
}

/// The text report of site tests (see [`servers_text`]).
///
/// # Arguments
///
/// * `results` - The tests, in the order asked
pub fn sites_text(results: &[SiteResult<'_>]) -> String {
    let blocks: Vec<String> = results.iter().map(site_text).collect();
    let passed = results.iter().filter(|result| result.ok()).count();
    joined(blocks, passed, results.len(), "site", "ready")
}

/// Blocks a blank line apart, then `N of M <noun>s <passed>; K failed.`
/// when there is more than one.
///
/// # Arguments
///
/// * `blocks` - The blocks, each ending with a newline
/// * `passed` - How many tests passed
/// * `total` - How many ran
/// * `noun` - `server` or `site`
/// * `state` - What a passed test is (`connected`, `ready`)
fn joined(blocks: Vec<String>, passed: usize, total: usize, noun: &str, state: &str) -> String {
    let mut text = blocks.join("\n");
    if total > 1 {
        text.push_str(&format!(
            "\n{passed} of {} {state}; {} failed.\n",
            count(total, noun),
            total - passed
        ));
    }
    text
}

/// One server's block.
///
/// # Arguments
///
/// * `result` - The test
fn server_text(result: &ServerResult<'_>) -> String {
    let server = result.server;
    let mut text = format!(
        "Server '{}' ({})\n",
        server.id,
        destination(&server.host, &server.ssh)
    );
    text.push_str(&host_keys_text(&result.check.host_keys, server));
    match &result.check.outcome {
        Ok(login) => {
            text.push_str("  ✓ connected\n");
            text.push_str(&table("  ", &login_rows(login, true)));
        }
        Err(error) => text.push_str(&failure_text(error, &result.context())),
    }
    text
}

/// One site's block.
///
/// # Arguments
///
/// * `result` - The test
fn site_text(result: &SiteResult<'_>) -> String {
    let server = result.server;
    let mut text = format!(
        "Site '{}' on server '{}' ({})\n",
        result.id,
        server.id,
        destination(&server.host, &server.ssh)
    );
    text.push_str(&host_keys_text(&result.check.host_keys, server));
    match &result.check.outcome {
        Ok(summary) => {
            text.push_str("  ✓ ready\n");
            text.push_str(&table("  ", &summary_rows(summary)));
            text.push_str(&summary_notes(summary, &result.context()));
        }
        Err(error) => text.push_str(&failure_text(error, &result.context())),
    }
    text
}

/// A failure: `✗ <code>: <message>`, then one remedy per line.
///
/// # Arguments
///
/// * `error` - Why the test failed
/// * `context` - The server and the record tested
fn failure_text(error: &Error, context: &Context<'_>) -> String {
    let mut text = format!("  ✗ {}: {error}\n", error.code());
    for remedy in remedies(error, context) {
        text.push_str(&format!("    {remedy}\n"));
    }
    text
}

/// What ssh said about host keys: each key recorded, a key it could not
/// save, a host certificate it refused before trusting the plain key.
///
/// # Arguments
///
/// * `notices` - The notices
/// * `server` - The server (for the known_hosts file)
fn host_keys_text(notices: &HostKeyNotices, server: &ResolvedServer) -> String {
    let mut text = String::new();
    for host in &notices.recorded {
        text.push_str(&format!(
            "  host key  {}\n",
            recorded_key_text(host, server)
        ));
    }
    for warning in host_key_warnings(notices) {
        text.push_str(&format!("  warn  {warning}\n"));
    }
    text
}

/// What ssh did with a new host key it was told to trust.
///
/// # Arguments
///
/// * `host` - The host, as ssh printed it
/// * `server` - The server (for the known_hosts file)
fn recorded_key_text(host: &str, server: &ResolvedServer) -> String {
    let file = server
        .ssh
        .known_hosts_file
        .as_ref()
        .map_or("~/.ssh/known_hosts", |setting| setting.value.as_str());
    format!("trusted the new key of {host} and recorded it in {file}")
}

/// What ssh did when it could not record a new host key.
const KEY_NOT_SAVED: &str = "a new host key was trusted for this run only: ssh could not save it \
     in the known_hosts file, so it will be unknown again next time";

/// The new host keys ssh trusted, recorded or not, in the words of
/// [`host_keys_text`]: for a document without a test's `host_keys`.
///
/// # Arguments
///
/// * `notices` - The notices
/// * `server` - The server (for the known_hosts file)
fn trusted_keys(notices: &HostKeyNotices, server: &ResolvedServer) -> Vec<String> {
    let recorded = notices.recorded.iter();
    recorded
        .map(|host| recorded_key_text(host, server))
        .chain(notices.not_saved.then(|| KEY_NOT_SAVED.to_string()))
        .collect()
}

/// The host key notices that are warnings, as sentences.
///
/// # Arguments
///
/// * `notices` - The notices
fn host_key_warnings(notices: &HostKeyNotices) -> Vec<String> {
    let mut warnings = Vec::new();
    if notices.not_saved {
        warnings.push(KEY_NOT_SAVED.to_string());
    }
    if let Some(certificate) = &notices.refused_certificate {
        warnings.push(refused_certificate_text(certificate));
    }
    warnings
}

/// What happened, and what to do, when ssh refused a host certificate and
/// trusted the plain key.
///
/// # Arguments
///
/// * `certificate` - The line ssh printed
fn refused_certificate_text(certificate: &str) -> String {
    format!(
        "ssh refused the server's host certificate ({certificate}) and trusted its plain \
         key as a new one, which bypassed your certificate authority: check the \
         certificate, and remove the recorded key if it is not genuine"
    )
}

/// The advice in [`servers_text`] that [`servers_json`] has no field for: a
/// refused host certificate's (a failure's is in its `remedies`).
///
/// # Arguments
///
/// * `results` - The tests, in the order asked
pub fn servers_hints(results: &[ServerResult<'_>]) -> Vec<String> {
    let refused = results
        .iter()
        .filter_map(|result| result.check.host_keys.refused_certificate.as_deref());
    refused.map(refused_certificate_text).collect()
}

/// The advice in [`sites_text`] that [`sites_json`] has no field for: a
/// refused host certificate's, what `DISALLOW_FILE_MODS` calls for, and the
/// remedies of the probe's warnings (a failure's are in its `remedies`).
///
/// # Arguments
///
/// * `results` - The tests, in the order asked
pub fn sites_hints(results: &[SiteResult<'_>]) -> Vec<String> {
    results.iter().flat_map(site_hints).collect()
}

/// One site's part of [`sites_hints`].
///
/// # Arguments
///
/// * `result` - The test
fn site_hints(result: &SiteResult<'_>) -> Vec<String> {
    let certificate = result.check.host_keys.refused_certificate.as_deref();
    let found = result.check.outcome.as_ref().ok();
    let file_mods = found
        .filter(|site| site.wordpress.disallow_file_mods)
        .map(|_| format!("{FILE_MODS} {FILE_MODS_DISALLOWED}"));
    let warnings = found.into_iter().flat_map(|site| &site.warnings);
    certificate
        .map(refused_certificate_text)
        .into_iter()
        .chain(file_mods)
        .chain(warnings.flat_map(|warning| warning_remedies(warning.code, &result.context())))
        .collect()
}

/// The login user and tools as label/value rows.
///
/// # Arguments
///
/// * `login` - The login facts
/// * `tools` - Whether to list the tools (a server's test does)
fn login_rows(login: &Login, tools: bool) -> Vec<Vec<String>> {
    let groups: Vec<String> = login.groups.iter().map(u32::to_string).collect();
    let mut rows = vec![
        row(
            "login",
            format!("{}, group {}", login.user.text(), login.group.text()),
        ),
        row("groups", groups.join(", ")),
    ];
    if tools {
        let found = |path: &Option<String>| path.clone().unwrap_or_else(|| "not found".into());
        rows.extend([
            row("shell", found(&login.shell)),
            row("sudo", found(&login.sudo)),
            row("runuser", found(&login.runuser)),
            row("checksum", found(&login.checksum)),
            row("wp", found(&login.wp_cli)),
        ]);
    }
    rows
}

/// The label of [`FILE_MODS_DISALLOWED`].
const FILE_MODS: &str = "file mods";

/// What a site with `DISALLOW_FILE_MODS` needs.
const FILE_MODS_DISALLOWED: &str =
    "disallowed (DISALLOW_FILE_MODS): installs and removals need --allow-file-mods";

/// A probe's findings as label/value rows.
///
/// # Arguments
///
/// * `summary` - What the probe found
fn summary_rows(summary: &SiteSummary) -> Vec<Vec<String>> {
    let dir = &summary.plugins_dir;
    let identity = &summary.identity;
    let reference = format!("{}:{}", identity.owner.short(), identity.group.short());
    let new_files = if identity.creation == "at_creation" {
        format!("owned by {reference} at creation")
    } else {
        format!("checked for {reference} after creation, and repaired")
    };
    let mut rows = login_rows(&summary.login, false);
    rows.extend([
        row(
            "plugins dir",
            format!(
                "{} ({}:{} {}{})",
                dir.path,
                dir.owner.short(),
                dir.group.short(),
                dir.mode,
                if dir.read_by_root {
                    ", read by root"
                } else {
                    ""
                }
            ),
        ),
        row(
            "runs as",
            format!("{} (uid {})", identity.runs_as, identity.uid),
        ),
        row("new files", new_files),
        row("WP-CLI", wp_cli_text(summary)),
        row("WordPress", wordpress_text(summary)),
        row("WordPress user", wp_user_text(summary)),
        row("site URL", summary.wordpress.siteurl.clone()),
        row("writable", writable_text(summary)),
        row("free space", space_text(summary)),
    ]);
    if summary.wordpress.disallow_file_mods {
        rows.push(row(FILE_MODS, FILE_MODS_DISALLOWED.into()));
    }
    rows
}

/// The probe's warnings, each followed by its remedies, and PHP notices,
/// as lines after the rows.
///
/// # Arguments
///
/// * `summary` - What the probe found
/// * `context` - The server and the record tested
fn summary_notes(summary: &SiteSummary, context: &Context<'_>) -> String {
    let mut text = String::new();
    for warning in &summary.warnings {
        text.push_str(&format!("  warn  {}\n", warning.message));
        for remedy in warning_remedies(warning.code, context) {
            text.push_str(&format!("    {remedy}\n"));
        }
    }
    if !summary.php_notices.is_empty() {
        text.push_str(&format!(
            "  warn  PHP printed notices around WordPress's answer: {}\n",
            summary.php_notices.join(" | ")
        ));
    }
    text
}

/// The WordPress user plugin changes act as (plan §6.16): `admin (#1,
/// picked)`, `ops (#7, wp_user)` (the site's `wp_user`), `#7 (picked)`
/// without a usable login, `none (wp_user: false)`, or `none` (no user is
/// eligible: the `wp_user_missing` warning follows).
///
/// # Arguments
///
/// * `summary` - What the probe found
fn wp_user_text(summary: &SiteSummary) -> String {
    match &summary.wp_user {
        Some(user) => resolved_wp_user_text(user),
        None if summary.wp_user_off => "none (wp_user: false)".into(),
        None => "none".into(),
    }
}

/// A resolved user as [`wp_user_text`] shows it.
///
/// # Arguments
///
/// * `user` - The user
pub(crate) fn resolved_wp_user_text(user: &WpUserSummary) -> String {
    let source = if user.source == WpUserSource::Configured.as_str() {
        "wp_user"
    } else {
        user.source
    };
    match &user.login {
        Some(login) => format!("{login} (#{}, {source})", user.id),
        None => format!("#{} ({source})", user.id),
    }
}

/// `2.12.0 (/usr/local/bin/wp)`.
///
/// # Arguments
///
/// * `summary` - What the probe found
fn wp_cli_text(summary: &SiteSummary) -> String {
    match &summary.wp_cli.path {
        Some(path) => format!("{} ({path})", summary.wp_cli.version),
        None => summary.wp_cli.version.clone(),
    }
}

/// `7.1.3, PHP 8.4.26, single site`.
///
/// # Arguments
///
/// * `summary` - What the probe found
fn wordpress_text(summary: &SiteSummary) -> String {
    let wordpress = &summary.wordpress;
    let kind = if wordpress.multisite {
        "multisite"
    } else {
        "single site"
    };
    format!(
        "{}, PHP {}, {kind}",
        wordpress.version, wordpress.php_version
    )
}

/// `plugins dir yes, upgrade dir yes`.
///
/// # Arguments
///
/// * `summary` - What the probe found
fn writable_text(summary: &SiteSummary) -> String {
    let capabilities = &summary.capabilities;
    let plugins = if capabilities.plugins_dir_writable {
        "yes"
    } else {
        "no"
    };
    let upgrade = match capabilities.upgrade_dir {
        "writable" => "yes",
        "not_writable" => "no",
        "missing" => "missing (WordPress can create it)",
        "missing_not_creatable" => "missing (WordPress cannot create it)",
        _ => "unknown",
    };
    format!("plugins dir {plugins}, upgrade dir {upgrade}")
}

/// `temp dir 71.5 GiB, content 71.5 GiB`.
///
/// # Arguments
///
/// * `summary` - What the probe found
fn space_text(summary: &SiteSummary) -> String {
    let capabilities = &summary.capabilities;
    format!(
        "temp dir {}, content {}",
        size_text(capabilities.tmp_free_kib),
        size_text(capabilities.content_free_kib)
    )
}

/// A size in KiB for people: GiB or MiB with one decimal, `unknown`
/// without a value.
///
/// # Arguments
///
/// * `kib` - The size, if known
pub fn size_text(kib: Option<u64>) -> String {
    const MIB: u64 = 1024;
    const GIB: u64 = 1024 * 1024;
    match kib {
        None => "unknown".into(),
        Some(kib) if kib >= GIB => format!("{:.1} GiB", tenths(kib, GIB)),
        Some(kib) => format!("{:.1} MiB", tenths(kib, MIB)),
    }
}

/// `value / unit`, for display with one decimal (sizes far below 2^53
/// KiB convert to `f64` exactly).
///
/// # Arguments
///
/// * `value` - The size in KiB
/// * `unit` - The unit in KiB
#[expect(
    clippy::cast_precision_loss,
    reason = "display only, one decimal of a disk size"
)]
fn tenths(value: u64, unit: u64) -> f64 {
    value as f64 / unit as f64
}

/// A label/value row.
///
/// # Arguments
///
/// * `label` - The label
/// * `value` - The value
fn row(label: &str, value: String) -> Vec<String> {
    vec![label.to_string(), value]
}

// ─────────────────────────────────────────────────────────────────────────────
// JSON
// ─────────────────────────────────────────────────────────────────────────────

/// `--json` body of `server test`.
#[derive(Serialize)]
struct ServersJson<'a> {
    /// Whether every test passed.
    ok: bool,
    /// The servers, in the order asked.
    servers: Vec<ServerTestJson<'a>>,
}

/// One tested server in `--json` output, made by [`server_json`].
#[derive(Serialize)]
pub struct ServerTestJson<'a> {
    /// Its id.
    server: &'a str,
    /// Where ssh connects (`[user@]host[:port]`).
    destination: String,
    /// Whether its test passed.
    ok: bool,
    /// What ssh said about host keys.
    host_keys: HostKeysJson<'a>,
    /// The login user and tools, when the test passed.
    login: Option<&'a Login>,
    /// Why it failed, when it did.
    error: Option<ErrorJson>,
}

/// `--json` body of `site test`.
#[derive(Serialize)]
struct SitesJson<'a> {
    /// Whether every test passed.
    ok: bool,
    /// What to know about the selection (groups without sites, sites that
    /// are the same WordPress install).
    warnings: Vec<String>,
    /// The sites, in inventory order.
    sites: Vec<SiteTestJson<'a>>,
}

/// One tested site in `--json` output, made by [`site_json`].
#[derive(Serialize)]
pub struct SiteTestJson<'a> {
    /// Its id.
    site: &'a str,
    /// Its server's id.
    server: &'a str,
    /// Where ssh connects (`[user@]host[:port]`).
    destination: String,
    /// Whether its probe passed.
    ok: bool,
    /// What ssh said about host keys.
    host_keys: HostKeysJson<'a>,
    /// What the probe found, when it passed.
    probe: Option<&'a SiteSummary>,
    /// Why it failed, when it did.
    error: Option<ErrorJson>,
}

/// Host key notices in `--json` output.
#[derive(Serialize)]
struct HostKeysJson<'a> {
    /// Hosts whose new key ssh recorded, as it names them.
    recorded: &'a [String],
    /// Whether a new key was trusted without being saved.
    not_saved: bool,
    /// The host certificate ssh refused before trusting the plain key.
    refused_certificate: Option<&'a str>,
}

impl<'a> HostKeysJson<'a> {
    /// The notices as shown.
    ///
    /// # Arguments
    ///
    /// * `notices` - What ssh said
    fn of(notices: &'a HostKeyNotices) -> Self {
        Self {
            recorded: &notices.recorded,
            not_saved: notices.not_saved,
            refused_certificate: notices.refused_certificate.as_deref(),
        }
    }
}

/// A failed test in `--json` output.
#[derive(Serialize)]
struct ErrorJson {
    /// The stable code (plan §4.5).
    code: &'static str,
    /// The library's one-line message.
    message: String,
    /// Located problems (for refused settings).
    problems: Vec<ProblemJson>,
    /// What the user can do, one entry per remedy.
    remedies: Vec<String>,
}

/// A located problem in `--json` output.
#[derive(Serialize)]
struct ProblemJson {
    /// Where.
    location: String,
    /// What is wrong.
    message: String,
}

impl ErrorJson {
    /// `error` as shown, with its remedies.
    ///
    /// # Arguments
    ///
    /// * `error` - Why the test failed
    /// * `context` - The server and the record tested
    fn of(error: &Error, context: &Context<'_>) -> Self {
        Self {
            code: error.code().as_str(),
            message: error.to_string(),
            problems: error
                .problems()
                .iter()
                .map(|problem| ProblemJson {
                    location: problem.location.clone(),
                    message: problem.message.clone(),
                })
                .collect(),
            remedies: remedies(error, context),
        }
    }
}

/// The `--json` document of server tests.
///
/// # Arguments
///
/// * `results` - The tests, in the order asked
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn servers_json(results: &[ServerResult<'_>]) -> Result<String, Failure> {
    json_document(&ServersJson {
        ok: results.iter().all(ServerResult::ok),
        servers: results.iter().map(server_json).collect(),
    })
}

/// One server's item of [`servers_json`], for a document that embeds a
/// test. It has no field for the advice of [`servers_hints`].
///
/// # Arguments
///
/// * `result` - The test
pub fn server_json<'a>(result: &ServerResult<'a>) -> ServerTestJson<'a> {
    let (server, outcome) = (result.server, result.check.outcome.as_ref());
    ServerTestJson {
        server: &server.id,
        destination: destination(&server.host, &server.ssh),
        ok: result.ok(),
        host_keys: HostKeysJson::of(&result.check.host_keys),
        login: outcome.ok(),
        error: outcome
            .err()
            .map(|error| ErrorJson::of(error, &result.context())),
    }
}

/// The `--json` document of site tests.
///
/// # Arguments
///
/// * `results` - The tests, in inventory order
/// * `warnings` - What to know about the selection
///
/// # Errors
///
/// [`Failure::Json`] when serialization fails (not expected).
pub fn sites_json(
    results: &[SiteResult<'_>],
    warnings: &[TargetWarning],
) -> Result<String, Failure> {
    json_document(&SitesJson {
        ok: results.iter().all(SiteResult::ok),
        warnings: warnings.iter().map(ToString::to_string).collect(),
        sites: results.iter().map(site_json).collect(),
    })
}

/// One site's item of [`sites_json`], for a document that embeds a test.
/// It has no field for the advice of [`sites_hints`].
///
/// # Arguments
///
/// * `result` - The test
pub fn site_json<'a>(result: &SiteResult<'a>) -> SiteTestJson<'a> {
    let (server, outcome) = (result.server, result.check.outcome.as_ref());
    SiteTestJson {
        site: result.id,
        server: &server.id,
        destination: destination(&server.host, &server.ssh),
        ok: result.ok(),
        host_keys: HostKeysJson::of(&result.check.host_keys),
        probe: outcome.ok(),
        error: outcome
            .err()
            .map(|error| ErrorJson::of(error, &result.context())),
    }
}

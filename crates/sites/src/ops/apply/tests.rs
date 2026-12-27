//! The executor: its pure decisions as tables, and whole site runs over
//! [`FakeSite`], a stateful fake WordPress behind the [`Transport`] seam
//! (each answer framed by [`FakeTransport`]), with injected faults.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::hints::{FamilyTraits, PluginHint, PluginHints, ProjectHints, VariantHint};
use crate::inventory::OwnershipPolicy;
use crate::ops::model::{
    Activation, OperationRequest, OwnerPrecheck, PlanFacts, PlanOptions, PlanUser, PluginSelection,
    SiteInput,
};
use crate::ops::ownership::Rung;
use crate::ops::plan::{BatchPlan, Bound, plan};

#[cfg(test)]
mod multisite;
use crate::progress::{ClosureReporter, NullReporter};
use crate::remote::fake::{FakeStep, FakeTransport, Reply};
use crate::remote::{BoxFuture, Delivery, Execution, Exit, Request, Transport};
use crate::wp::parse::{Notices, OutputDefect};
use crate::wp::probe::tests::{Host, happy, happy_with_user, site};
use crate::wp::probe::{SiteProbe, probe};
use crate::wp::{ActivationScope, CommandOutput, PluginList, PluginStatus};

/// `wp_user` when nobody may act on plugins (plan §6.16).
pub(crate) const NO_USER: &str =
    r#"{"current":0,"current_login":null,"current_eligible":false,"pick":null,"pick_login":null}"#;

/// The stderr of a connection lost after the script started.
const LOST: &str = "Connection to x closed by remote host.\r\n";

/// A slug.
pub(crate) fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

/// BackWPup (free `backwpup`, pro `backwpup-pro`; conflicts when active,
/// shared data) and single-slug projects.
pub(crate) fn hints() -> PluginHints {
    let single = |name: &str| ProjectHints {
        name: name.into(),
        plugins: vec![PluginHint {
            slug: name.into(),
            variants: Vec::new(),
        }],
        family: None,
    };
    let variant = |name: &str| VariantHint {
        name: name.into(),
        marker: None,
    };
    PluginHints::new(vec![
        ProjectHints {
            name: "backwpup".into(),
            plugins: vec![
                PluginHint {
                    slug: "backwpup".into(),
                    variants: vec![variant("free")],
                },
                PluginHint {
                    slug: "backwpup-pro".into(),
                    variants: vec![variant("pro")],
                },
            ],
            family: Some(FamilyTraits {
                conflicts_when_active: true,
                shared_data: true,
            }),
        },
        single("akismet"),
    ])
    .unwrap()
}

/// `plugin list`'s JSON of `rows` (`(slug, status)`, file `slug/slug.php`,
/// or `slug.php` for a must-use plugin).
///
/// # Arguments
///
/// * `rows` - The plugins
/// * `regular` - Shape it as the `REGULAR_PLUGINS` read (with `file_hex`)
pub(crate) fn list_json(rows: &[(String, String)], regular: bool) -> String {
    list_json_with(rows, regular, &HashMap::new())
}

/// [`list_json`] with each plugin's version from `versions` (`1.0` when
/// absent).
///
/// # Arguments
///
/// * `rows` - The plugins
/// * `regular` - Shape it as the `REGULAR_PLUGINS` read
/// * `versions` - Versions by slug
pub(crate) fn list_json_with(
    rows: &[(String, String)],
    regular: bool,
    versions: &HashMap<String, String>,
) -> String {
    let rows: Vec<String> = rows
        .iter()
        // `REGULAR_PLUGINS` never lists must-use plugins.
        .filter(|(_, status)| !(regular && status == "must-use"))
        .map(|(slug, status)| {
            // A must-use plugin is a top-level file.
            let file = if status == "must-use" {
                format!("{slug}.php")
            } else {
                format!("{slug}/{slug}.php")
            };
            let hex: String = file.bytes().map(|b| format!("{b:02x}")).collect();
            let extra = if regular {
                format!(r#","file_hex":"{hex}""#)
            } else {
                String::new()
            };
            let version = versions.get(slug).map_or("1.0", String::as_str);
            format!(
                r#"{{"name":"{slug}","status":"{status}","version":"{version}","file":"{file}","title":"T"{extra}}}"#
            )
        })
        .collect();
    format!("[{}]", rows.join(","))
}

/// The parsed `plugin list` of `rows`.
///
/// # Arguments
///
/// * `rows` - `(slug, status)` pairs
pub(crate) fn list(rows: &[(&str, &str)]) -> PluginList {
    let rows: Vec<(String, String)> = rows
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    let json = list_json(&rows, false);
    parse::plugin_list(&CommandOutput::new(0, json.as_bytes(), b""))
        .unwrap()
        .value
}

/// What [`FakeSite`] does wrong once, for one command.
#[derive(Debug, Clone)]
pub(crate) enum Fault {
    /// `wp plugin <verb> <slug>` exits `exit` with `stderr`; the change
    /// happens when `applied`.
    Exit {
        /// `activate`, `deactivate`, `uninstall`, `reset`, `delete`.
        verb: &'static str,
        /// The plugin.
        slug: &'static str,
        /// The exit status.
        exit: i32,
        /// Its stderr.
        stderr: &'static str,
        /// Whether the change happens anyway.
        applied: bool,
    },
    /// The connection is lost during `wp plugin <verb> <slug>`; the change
    /// happens when `applied`; the next `reads_fail` reads fail too.
    Lost {
        /// The verb.
        verb: &'static str,
        /// The plugin.
        slug: &'static str,
        /// Whether the change happens anyway.
        applied: bool,
        /// How many reads after it fail.
        reads_fail: usize,
    },
    /// `wp plugin <verb> <slug>` answers without the nonce line (the
    /// server did not run the script as sent; `timeout`: it times out
    /// before the nonce is seen). Nothing changes.
    NotSent {
        /// The verb.
        verb: &'static str,
        /// The plugin.
        slug: &'static str,
        /// A timeout instead of a script the server did not run.
        timeout: bool,
    },
    /// `wp plugin <verb> <slug>` also sets `other` to `status` (something
    /// else changed the site meanwhile).
    Also {
        /// The verb.
        verb: &'static str,
        /// The plugin.
        slug: &'static str,
        /// The other plugin.
        other: &'static str,
        /// Its new status (`absent` removes it).
        status: &'static str,
    },
    /// `wp plugin <verb> <slug>` runs, then subsite `id`'s URL routes to
    /// the main site (its path changed meanwhile).
    Misroute {
        /// The verb.
        verb: &'static str,
        /// The plugin.
        slug: &'static str,
        /// The subsite.
        id: u64,
    },
}

/// The mutable state of a [`FakeSite`].
#[derive(Default)]
pub(crate) struct FakeState {
    /// The plugins, in order: `(slug, status)`.
    pub(crate) plugins: Vec<(String, String)>,
    /// Replies for probes, answered before anything else.
    pub(crate) probes: VecDeque<Reply>,
    /// Faults still to happen.
    pub(crate) faults: Vec<Fault>,
    /// Reads still to fail.
    pub(crate) reads_fail: usize,
    /// Whether the boot check fails.
    pub(crate) boot_fails: bool,
    /// Whether the boot check's connection is lost.
    pub(crate) boot_lost: bool,
    /// Whether `Requires Plugins` reads fail.
    pub(crate) requires_fail: bool,
    /// Whether `REGULAR_PLUGINS` reads fail.
    pub(crate) regular_fails: bool,
    /// How many of the next `REGULAR_PLUGINS` and `Requires Plugins`
    /// reads lose their connection (then they answer).
    pub(crate) pending_lost: usize,
    /// Every WP-CLI script after the probes, in order.
    pub(crate) scripts: Vec<String>,
    /// Every command, as `verb slug` (`list`, `boot`, `regular`,
    /// `requires slug`, `own check`, `own chgrp`, `own chmod`).
    pub(crate) ops: Vec<String>,
    /// The site lock (plan §6.13).
    pub(crate) lock: FakeLock,
    /// How long each lifecycle command takes (tokio's clock).
    pub(crate) slow: Duration,
    /// `plugin list` hides a regular plugin behind a must-use one of the
    /// same name, as WP-CLI does (only `REGULAR_PLUGINS` shows it).
    pub(crate) shadowing: bool,
    /// Replies to the ownership scripts, in order; when empty, a check is
    /// clean and a repair exits 0.
    pub(crate) own: VecDeque<Reply>,
    /// The other sites of the network (`http://single.test/s<id>/`) and
    /// the slugs each activated on its own (`SUBSITE_ACTIVATIONS`; the
    /// current site is 1).
    pub(crate) subsites: Vec<(u64, Vec<String>)>,
    /// The plugins `PLUGIN_HEADERS` reports network-only.
    pub(crate) network_only: Vec<String>,
    /// How many of the next `SUBSITE_ACTIVATIONS` reads lose their
    /// connection (`reads_fail` counts them too).
    pub(crate) subsite_reads_fail: usize,
    /// Subsites whose URL WordPress routes to the main site (1).
    pub(crate) misrouted: Vec<u64>,
    /// The slugs the main site (1) activated on its own as well: a
    /// network deactivation leaves them `active` there.
    pub(crate) main_own: Vec<String>,
    /// Each plugin's version (`1.0` when absent).
    pub(crate) versions: HashMap<String, String>,
    /// Replies to the variant marker scripts, in order; when empty, every
    /// check answers "absent" (exit 3).
    pub(crate) markers: VecDeque<Reply>,
    /// The staging directory and the packages uploaded into it.
    pub(crate) staging: FakeStaging,
}

/// A [`FakeSite`]'s staging (plan §6.6): what was uploaded, and its
/// faults.
#[derive(Default)]
pub(crate) struct FakeStaging {
    /// The uploaded zips by remote path: size, SHA-256, slug, version.
    pub(crate) zips: HashMap<String, (u64, String, String, Option<String>)>,
    /// Whether the directory exists.
    pub(crate) exists: bool,
    /// `mktemp` fails (exit 1).
    pub(crate) create_fails: bool,
    /// The free space `df` reports, in KiB (default plenty).
    pub(crate) free_kib: Option<u64>,
    /// Uploads (1-based) whose remote SHA-256 differs.
    pub(crate) corrupt: Vec<u32>,
    /// The connection is lost during the upload of this package (1-based).
    pub(crate) upload_lost: Option<u32>,
    /// The local zip of this upload (1-based) cannot be read
    /// ([`Error::UploadSource`]).
    pub(crate) unreadable: Option<u32>,
    /// The removal fails (exit 1).
    pub(crate) remove_fails: bool,
    /// An install shows this version instead of the package's.
    pub(crate) installs_version: Option<String>,
    /// The version the running install sets, when it applies.
    pending: Option<(String, Option<String>)>,
}

/// Text only the `SUBSITE_ACTIVATIONS` script has.
pub(crate) const SUBSITES_MARKER: &str = "$wpdb->blogs";

/// A [`FakeSite`]'s site lock: who holds it, and its faults.
#[derive(Default)]
pub(crate) struct FakeLock {
    /// The token of the holder, while held.
    pub(crate) held: Option<String>,
    /// How many of the next takes find another holder's lock.
    pub(crate) busy: usize,
    /// The next take finds a stale lock of the identity, breaks it and
    /// takes the lock.
    pub(crate) stale: bool,
    /// The next take loses its connection after the lock was taken.
    pub(crate) take_lost: bool,
    /// The release fails (exit 1).
    pub(crate) release_fails: bool,
    /// Another run took the lock (broken as stale): the next refresh
    /// finds its holder.
    pub(crate) stolen: bool,
    /// Every lock command, in order (`take`, `refresh`, `release`,
    /// `read`).
    pub(crate) ops: Vec<String>,
}

/// The staging directory [`FakeSite`]'s `mktemp` prints.
pub(crate) const STAGING_DIR: &str = "/tmp/apvm.Ab3dE6gH9k";

/// Another holder's lock, as the lock script describes it.
pub(crate) const OTHER_HOLDER: &str = "lock 33\n| token=0123456789abcdef0123456789abcdef\n| by=other@host\n| pid=7\n| operation=delete\n| started=2026-11-30T10:00:00Z\n";

/// A fake WordPress site: answers probe steps from a queue
/// ([`is_probe_step`]; dropping it with replies left fails the test), and
/// everything else from its state.
#[derive(Default)]
pub(crate) struct FakeSite {
    /// Its state.
    pub(crate) state: Mutex<FakeState>,
}

impl FakeSite {
    /// A site with `plugins` and `probes` probe answers queued.
    ///
    /// # Arguments
    ///
    /// * `plugins` - `(slug, status)` pairs
    /// * `probes` - Probe replies (4 per probe)
    pub(crate) fn new(plugins: &[(&str, &str)], probes: Vec<Reply>) -> Self {
        let state = FakeState {
            plugins: plugins
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            probes: probes.into(),
            ..FakeState::default()
        };
        Self {
            state: Mutex::new(state),
        }
    }

    /// Change the state.
    ///
    /// # Arguments
    ///
    /// * `edit` - The change
    pub(crate) fn with(&self, edit: impl FnOnce(&mut FakeState)) {
        edit(&mut self.state.lock().unwrap());
    }

    /// The commands run so far.
    pub(crate) fn ops(&self) -> Vec<String> {
        self.state.lock().unwrap().ops.clone()
    }

    /// The WP-CLI scripts run so far.
    pub(crate) fn scripts(&self) -> Vec<String> {
        self.state.lock().unwrap().scripts.clone()
    }

    /// The status of `slug` now (`absent` when not installed).
    pub(crate) fn status(&self, slug: &str) -> String {
        let state = self.state.lock().unwrap();
        state
            .plugins
            .iter()
            .find(|(s, _)| s == slug)
            .map_or("absent".into(), |(_, status)| status.clone())
    }

    /// The reply for `script`.
    ///
    /// # Arguments
    ///
    /// * `script` - The WP-CLI script's text
    fn answer(&self, script: &str) -> Reply {
        let mut state = self.state.lock().unwrap();
        if is_probe_step(script)
            && let Some(reply) = state.probes.pop_front()
        {
            return reply;
        }
        if script.contains("'apvm-lock-") {
            return state.lock.answer(script);
        }
        state.scripts.push(script.to_string());
        if script.contains("grep -F -q --") {
            state.ops.push("markers".into());
            if let Some(reply) = state.markers.pop_front() {
                return reply;
            }
            let count = script.matches(r#"%s\n' "$?""#).count();
            return Reply::Steps(vec![FakeStep::status(3, "", ""); count]);
        }
        if let Some(reply) = staging_answer(&mut state, script) {
            return reply;
        }
        if let Some(path) = word_after(script, "'plugin' 'install' '") {
            return install(&mut state, &path, script);
        }
        if let Some(kind) = own_kind(script) {
            state.ops.push(format!("own {kind}"));
            if let Some(reply) = state.own.pop_front() {
                return reply;
            }
            let count = script.matches(r#"%s\n' "$?""#).count();
            return Reply::Steps(vec![FakeStep::ok(""); count]);
        }
        if script.contains(SUBSITES_MARKER) {
            // Read on a subsite's URL: WordPress loads that site, or the
            // main site for a URL it cannot route (`misrouted`).
            let at = subsite_of(script);
            state.ops.push(match at {
                Some(id) => format!("subsites@{id}"),
                None => "subsites".into(),
            });
            if state.subsite_reads_fail > 0 || state.reads_fail > 0 {
                state.subsite_reads_fail = state.subsite_reads_fail.saturating_sub(1);
                state.reads_fail = state.reads_fail.saturating_sub(1);
                return Reply::status(255, "", LOST);
            }
            let current = at.filter(|id| !state.misrouted.contains(id)).unwrap_or(1);
            return Reply::ok(subsites_json(current, &state.subsites, &state.main_own));
        }
        if script.contains("is_network_only_plugin(") {
            state.ops.push("headers".into());
            return Reply::ok(headers_json(&state.plugins, &state.network_only));
        }
        if script.contains("'plugin' 'list'") || script.contains("'eval'") {
            let regular = script.contains("'eval'");
            state
                .ops
                .push(if regular { "regular" } else { "list" }.into());
            if regular && state.pending_lost > 0 {
                state.pending_lost -= 1;
                return Reply::status(255, "", LOST);
            }
            if state.reads_fail > 0 || (regular && state.regular_fails) {
                state.reads_fail = state.reads_fail.saturating_sub(1);
                return Reply::status(255, "", LOST);
            }
            let shown: Vec<(String, String)> = state
                .plugins
                .iter()
                .filter(|(slug, status)| {
                    regular
                        || !state.shadowing
                        || status == "must-use"
                        || !state
                            .plugins
                            .iter()
                            .any(|(s, st)| s == slug && st == "must-use")
                })
                .cloned()
                .collect();
            return Reply::ok(list_json_with(&shown, regular, &state.versions));
        }
        if script.contains("'option' 'get' 'siteurl'") {
            state.ops.push("boot".into());
            if state.boot_lost {
                return Reply::status(255, "", LOST);
            }
            return if state.boot_fails {
                Reply::status(
                    1,
                    "",
                    "Error: There has been a critical error on this website.\n",
                )
            } else {
                Reply::ok("http://single.test\n")
            };
        }
        if let Some(slug) = word_after(script, "'plugin' 'get' '") {
            state.ops.push(format!("requires {slug}"));
            if state.pending_lost > 0 {
                state.pending_lost -= 1;
                return Reply::status(255, "", LOST);
            }
            return if state.requires_fail {
                Reply::status(1, "", "Error: The plugin could not be found.\n")
            } else {
                Reply::ok(format!(r#"{{"name":"{slug}","requires_plugins":""}}"#))
            };
        }
        for verb in ["activate", "deactivate", "uninstall", "delete"] {
            if let Some(slug) = word_after(script, &format!("'plugin' '{verb}' '")) {
                return mutate(&mut state, verb, &slug, script);
            }
        }
        Reply::status(1, "", "Error: unknown command\n")
    }
}

/// Text only a probe step's script has (plan §6.2): H's `id -un`, the
/// primary-group check's and H's `id -g`, I's `cli version`, W's
/// [`SITE_FACTS`](crate::wp::snippets::SITE_FACTS), C's first check
/// (`test -w` of the plugins directory; not `df -Pk`, which staging's
/// space check sends too).
const PROBE_MARKERS: [&str; 5] = [
    "id -un </dev/null",
    "id -g </dev/null",
    "'cli' 'version'",
    "plugin_dir_realpath",
    "test -w '",
];

/// Whether `script` is one of a probe's steps: only those take a queued
/// probe reply, so a queued reply never answers another command.
///
/// # Arguments
///
/// * `script` - The script's text
fn is_probe_step(script: &str) -> bool {
    PROBE_MARKERS.iter().any(|marker| script.contains(marker))
}

impl Drop for FakeSite {
    /// Fail the test that queued probe replies nobody asked for: such a
    /// test assumed a probe that never ran.
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let left = self.state.get_mut().map_or(0, |state| state.probes.len());
        assert_eq!(left, 0, "{left} queued probe replies were never used");
    }
}

impl FakeLock {
    /// The reply to a lock script (`lock`, `refresh`, `remove` or `read`).
    ///
    /// # Arguments
    ///
    /// * `script` - The script's text
    fn answer(&mut self, script: &str) -> Reply {
        use crate::remote::fake::FakeStep;
        let after = |action: &str| {
            let at = script.find(&format!("' {action} '"))? + action.len() + 3;
            let words: Vec<&str> = script[at..].split("' '").collect();
            Some(
                words
                    .get(1)
                    .and_then(|token| token.split('\'').next())
                    .map(str::to_string),
            )
        };
        let step =
            |status: i32, stdout: &str| Reply::Steps(vec![FakeStep::status(status, stdout, "")]);
        if let Some(token) = after("lock") {
            self.ops.push("take".into());
            if self.busy > 0 {
                self.busy -= 1;
                return step(66, OTHER_HOLDER);
            }
            self.held = token;
            if std::mem::take(&mut self.take_lost) {
                return Reply::status(255, "", LOST);
            }
            if std::mem::take(&mut self.stale) {
                let old = "broken\nlock 33\nstale\n| by=old@host\n| pid=1\n";
                return step(0, old);
            }
            return step(0, "");
        }
        if let Some(token) = after("refresh") {
            self.ops.push("refresh".into());
            if std::mem::take(&mut self.stolen) {
                self.held = Some("0123456789abcdef0123456789abcdef".into());
            }
            return match (&self.held, token) {
                (None, _) => step(67, ""),
                (held, token) if *held == token => step(0, ""),
                _ => step(68, OTHER_HOLDER),
            };
        }
        if let Some(token) = after("remove") {
            self.ops.push("release".into());
            if self.release_fails {
                return Reply::Steps(vec![FakeStep::status(1, "", "apvm: cannot remove it\n")]);
            }
            return match (&self.held, token) {
                (None, _) => step(67, ""),
                (held, token) if *held == token => {
                    self.held = None;
                    step(0, "")
                }
                _ => step(68, OTHER_HOLDER),
            };
        }
        self.ops.push("read".into());
        step(67, "")
    }
}

/// Which ownership script `script` is, if it is one.
///
/// # Arguments
///
/// * `script` - The script text
pub(crate) fn own_kind(script: &str) -> Option<&'static str> {
    [
        ("case $k in", "check"),
        (" chgrp -R -h ", "chgrp"),
        ("-exec chmod ", "chmod"),
    ]
    .into_iter()
    .find(|(needle, _)| script.contains(needle))
    .map(|(_, kind)| kind)
}

/// The quoted word right after `prefix` in `script`.
///
/// # Arguments
///
/// * `script` - The script text
/// * `prefix` - What comes before the word, opening quote included
fn word_after(script: &str, prefix: &str) -> Option<String> {
    let start = script.find(prefix)? + prefix.len();
    let end = script[start..].find('\'')?;
    Some(script[start..start + end].to_string())
}

/// The subsite a script runs on (`--url='http://single.test/s<id>/'`).
///
/// # Arguments
///
/// * `script` - The script
fn subsite_of(script: &str) -> Option<u64> {
    word_after(script, "--url='http://single.test/s")
        .and_then(|rest| rest.strip_suffix('/').and_then(|id| id.parse().ok()))
}

/// Run `wp plugin <verb> <slug>` on `state`, with its fault if any.
///
/// # Arguments
///
/// * `state` - The site
/// * `verb` - The verb
/// * `slug` - The plugin
/// * `script` - The script (for `--network`, `--skip-delete`)
fn mutate(state: &mut FakeState, verb: &str, slug: &str, script: &str) -> Reply {
    let subsite = word_after(script, "--url='http://single.test/s")
        .and_then(|rest| rest.strip_suffix('/').map(str::to_string));
    let op = match subsite {
        Some(id) if verb == "deactivate" => format!("deactivate@{id}"),
        _ if verb == "uninstall" && script.contains("'--skip-delete'") => "reset".into(),
        _ => verb.into(),
    };
    let op = op.as_str();
    state.ops.push(format!("{op} {slug}"));
    let fault = state.faults.iter().position(|fault| match fault {
        Fault::Exit {
            verb: v, slug: s, ..
        }
        | Fault::Lost {
            verb: v, slug: s, ..
        }
        | Fault::NotSent {
            verb: v, slug: s, ..
        }
        | Fault::Also {
            verb: v, slug: s, ..
        }
        | Fault::Misroute {
            verb: v, slug: s, ..
        } => *v == op && *s == slug,
    });
    let fault = fault.map(|index| state.faults.remove(index));
    let network = script.contains("'--network'");
    match fault {
        None => {
            change(state, op, slug, network);
            Reply::ok(format!("Success: {op} {slug}.\n"))
        }
        Some(Fault::Exit {
            exit,
            stderr,
            applied,
            ..
        }) => {
            if applied {
                change(state, op, slug, network);
            }
            Reply::status(exit, "", stderr)
        }
        Some(Fault::Lost {
            applied,
            reads_fail,
            ..
        }) => {
            if applied {
                change(state, op, slug, network);
            }
            state.reads_fail = reads_fail;
            Reply::status(255, "", LOST)
        }
        Some(Fault::NotSent { timeout: true, .. }) => {
            Reply::Fails(Box::new(|| crate::Error::Timeout {
                after: Duration::from_secs(300),
                started: false,
            }))
        }
        Some(Fault::NotSent { .. }) => Reply::Unframed {
            exit: Exit::Status(1),
            stdout: Vec::new(),
            stderr: b"This account is currently not available.\n".to_vec(),
        },
        Some(Fault::Also { other, status, .. }) => {
            change(state, op, slug, network);
            set(state, other, status);
            Reply::ok("Success.\n")
        }
        Some(Fault::Misroute { id, .. }) => {
            change(state, op, slug, network);
            state.misrouted.push(id);
            Reply::ok("Success.\n")
        }
    }
}

/// The reply to a staging script (create, space, verify, remove), if
/// `script` is one.
///
/// # Arguments
///
/// * `state` - The site
/// * `script` - The script text
fn staging_answer(state: &mut FakeState, script: &str) -> Option<Reply> {
    let staging = &mut state.staging;
    if script.contains(" mktemp </dev/null") {
        state.ops.push("stage create".into());
        if staging.create_fails {
            let failed = FakeStep::status(1, "", "mktemp: failed\n");
            return Some(Reply::Steps(vec![FakeStep::ok(""), failed]));
        }
        staging.exists = true;
        let made = FakeStep::ok(format!("{STAGING_DIR}\n"));
        return Some(Reply::Steps(vec![FakeStep::ok(""), made]));
    }
    if script.contains(" df -Pk '") {
        state.ops.push("stage space".into());
        let free = staging.free_kib.unwrap_or(10_000_000);
        let df = format!(
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/x 90000000 1 {free} 1% /\n"
        );
        let count = script.matches(" df -Pk '").count();
        return Some(Reply::Steps(vec![FakeStep::ok(df); count]));
    }
    if script.contains(" wc -c -- '") {
        let path = word_after(script, " wc -c -- '")?;
        state.ops.push("stage verify".into());
        let (size, sha, ..) = staging.zips.get(&path)?.clone();
        return Some(Reply::Steps(vec![
            FakeStep::ok(format!("{size} {path}\n")),
            FakeStep::ok(format!("{sha}  {path}\n")),
        ]));
    }
    if script.contains(&format!(" rm -rf -- '{STAGING_DIR}'")) {
        state.ops.push("stage remove".into());
        if staging.remove_fails {
            return Some(Reply::status(1, "", "rm: cannot remove: busy\n"));
        }
        staging.exists = false;
        staging.zips.clear();
        return Some(Reply::ok(""));
    }
    None
}

/// Record an upload into `state`'s staging directory from the local zip
/// at `local`; the reply, or the error of a local zip that cannot be read.
///
/// # Arguments
///
/// * `state` - The site
/// * `upload` - The upload script's text
/// * `local` - The local zip
fn upload(state: &mut FakeState, upload: &str, local: &std::path::Path) -> crate::Result<Reply> {
    let Some(remote) = word_after(upload, "tee -- '") else {
        return Ok(Reply::status(1, "", "tee: no path\n"));
    };
    let number: u32 = remote
        .trim_end_matches(".zip")
        .rsplit('-')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    state.ops.push(format!("stage upload {number}"));
    if state.staging.unreadable == Some(number) {
        return Err(crate::Error::UploadSource {
            path: local.to_path_buf(),
            source: std::io::Error::other("permission denied"),
        });
    }
    if state.staging.upload_lost == Some(number) {
        return Ok(Reply::status(255, "", LOST));
    }
    let package = crate::package::PluginPackage::inspect(local, &PluginHints::default()).unwrap();
    let sha = if state.staging.corrupt.contains(&number) {
        "0".repeat(64)
    } else {
        package.sha256().to_string()
    };
    let version = package.headers().version.clone();
    let entry = (package.size(), sha, package.slug().to_string(), version);
    state.staging.zips.insert(remote, entry);
    Ok(Reply::ok(""))
}

/// Run `wp plugin install <path> [--force]` on `state`: the package's
/// slug, with its fault if any (verb `install`).
///
/// # Arguments
///
/// * `state` - The site
/// * `path` - The staged zip
/// * `script` - The script
fn install(state: &mut FakeState, path: &str, script: &str) -> Reply {
    let Some((_, _, slug, version)) = state.staging.zips.get(path).cloned() else {
        return Reply::status(1, "", "Error: no such file\n");
    };
    let installed = state
        .plugins
        .iter()
        .any(|(s, st)| *s == slug && st != "must-use");
    if installed && !script.contains("'--force'") {
        state.ops.push(format!("install {slug}"));
        return Reply::status(1, "", "Error: Destination folder already exists.\n");
    }
    let version = state.staging.installs_version.clone().or(version);
    state.staging.pending = Some((slug.clone(), version));
    let reply = mutate(state, "install", &slug, script);
    state.staging.pending = None;
    reply
}

/// The effect of `op` on `slug`.
///
/// # Arguments
///
/// * `state` - The site
/// * `op` - `activate`, `deactivate`, `uninstall`, `reset`, `delete`
/// * `slug` - The plugin
/// * `network` - `--network`
fn change(state: &mut FakeState, op: &str, slug: &str, network: bool) {
    if op == "install" {
        if let Some((_, version)) = state.staging.pending.clone() {
            match version {
                Some(version) => state.versions.insert(slug.into(), version),
                None => state.versions.remove(slug),
            };
        }
        let status = state
            .plugins
            .iter()
            .find(|(s, st)| s == slug && st != "must-use")
            .map_or("inactive".to_string(), |(_, st)| st.clone());
        set(state, slug, &status);
        return;
    }
    if let Some(id) = op.strip_prefix("deactivate@") {
        let id: u64 = id.parse().unwrap();
        for (_, active) in state.subsites.iter_mut().filter(|(n, _)| *n == id) {
            active.retain(|s| s != slug);
        }
        return;
    }
    let own = state.main_own.iter().any(|s| s == slug);
    let status = match op {
        "activate" if network => "active-network",
        "activate" => "active",
        // The main site's own activation outlives the network's.
        "deactivate" if network && own => "active",
        "deactivate" | "reset" => "inactive",
        _ => "absent",
    };
    if op == "deactivate" && !network {
        state.main_own.retain(|s| s != slug);
    }
    set(state, slug, status);
}

/// Set `slug`'s status (`absent` removes it).
///
/// # Arguments
///
/// * `state` - The site
/// * `slug` - The plugin
/// * `status` - Its new status
fn set(state: &mut FakeState, slug: &str, status: &str) {
    // A must-use plugin of the same name is never the one changed.
    if status == "absent" {
        state
            .plugins
            .retain(|(s, st)| s != slug || st == "must-use");
    } else if let Some(row) = state
        .plugins
        .iter_mut()
        .find(|(s, st)| s == slug && st != "must-use")
    {
        row.1 = status.into();
    } else {
        state.plugins.push((slug.into(), status.into()));
    }
}

/// `SUBSITE_ACTIVATIONS`' JSON, read on site `current`: the main site 1
/// (its own activations `main`) and `subsites` (`(id, slugs)`, at
/// `http://single.test/s<id>/`).
///
/// # Arguments
///
/// * `current` - The site the read loaded
/// * `subsites` - The other sites
/// * `main` - The slugs the main site activated on its own
fn subsites_json(current: u64, subsites: &[(u64, Vec<String>)], main: &[String]) -> String {
    let hex = |slug: &String| {
        let file = format!("{slug}/{slug}.php");
        format!(
            "\"{}\"",
            file.bytes().map(|b| format!("{b:02x}")).collect::<String>()
        )
    };
    let main: Vec<String> = main.iter().map(hex).collect();
    let mut sites = vec![format!(
        r#"{{"id":1,"url":"http:\/\/single.test\/","active_hex":[{}]}}"#,
        main.join(",")
    )];
    sites.extend(subsites.iter().map(|(id, slugs)| {
        let files: Vec<String> = slugs.iter().map(hex).collect();
        format!(
            r#"{{"id":{id},"url":"http:\/\/single.test\/s{id}\/","active_hex":[{}]}}"#,
            files.join(",")
        )
    }));
    format!(r#"{{"current":{current},"sites":[{}]}}"#, sites.join(","))
}

/// `PLUGIN_HEADERS`' JSON: every plugin of `plugins` but must-use ones
/// (`slug/slug.php`), network-only when in `network_only`.
///
/// # Arguments
///
/// * `plugins` - `(slug, status)` pairs
/// * `network_only` - The network-only slugs
fn headers_json(plugins: &[(String, String)], network_only: &[String]) -> String {
    let rows: Vec<String> = plugins
        .iter()
        .filter(|(_, status)| status != "must-use")
        .map(|(slug, _)| {
            let file = format!("{slug}/{slug}.php");
            let hex: String = file.bytes().map(|b| format!("{b:02x}")).collect();
            let network = network_only.contains(slug);
            format!(r#"{{"file_hex":"{hex}","network":{network}}}"#)
        })
        .collect();
    format!("[{}]", rows.join(","))
}

impl Transport for FakeSite {
    fn execute<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, crate::Result<Execution>> {
        Box::pin(async move {
            let script = match request.delivery() {
                Delivery::Stdin(script) => script.text().to_string(),
                Delivery::Upload {
                    script,
                    payload:
                        crate::remote::Payload::File(local)
                        | crate::remote::Payload::Inspected { path: local, .. },
                } => {
                    let reply = upload(&mut self.state.lock().unwrap(), script.script(), local)?;
                    return FakeTransport::new([reply]).execute(request).await;
                }
                other => panic!("not a stdin script or a file upload: {other:?}"),
            };
            let reply = self.answer(&script);
            let slow = self.state.lock().unwrap().slow;
            let lifecycle = ["activate", "deactivate", "uninstall", "delete"]
                .iter()
                .any(|verb| script.contains(&format!("'plugin' '{verb}' '")));
            if lifecycle && !slow.is_zero() {
                tokio::time::sleep(slow).await;
            }
            FakeTransport::new([reply]).execute(request).await
        })
    }
}

/// The probe of the test site, with step W's `wp_user` (`None`: `admin`
/// picked).
///
/// # Arguments
///
/// * `wp_user` - The `wp_user` JSON
pub(crate) async fn probed(wp_user: Option<&str>) -> SiteProbe {
    let replies = match wp_user {
        Some(user) => happy_with_user(&Host::deploy(), user),
        None => happy(&Host::deploy()),
    };
    probe(&FakeTransport::new(replies), &site(|_| {}))
        .await
        .unwrap()
}

/// The bound plan of `request` on a site whose plugins are `rows`.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - `(slug, status)` pairs
/// * `probe` - The site's probe (its facts)
pub(crate) fn planned(
    request: OperationRequest,
    rows: &[(&str, &str)],
    probe: &SiteProbe,
) -> BatchPlan<Bound> {
    let mut input = SiteInput::new("single", PlanFacts::of(probe), list(rows));
    // Nothing requires anything: the dependency reads are answered.
    for (name, _) in rows {
        input.requires.insert(slug(name), Vec::new());
        // The owner pre-checks found nothing: the executor's own check
        // before a removal is what these tests drive.
        input.owners.insert(slug(name), OwnerPrecheck::Clear);
    }
    let batch = plan(request, PlanOptions::default(), &hints(), &[input]).unwrap();
    assert!(batch.is_complete(), "{:?}", batch.sites()[0].pending_reads);
    batch.bind(Vec::new()).unwrap()
}

/// The events of a run.
#[derive(Default)]
pub(crate) struct Events(pub(crate) Mutex<Vec<SiteEvent>>);

impl Events {
    /// The commands reported with their exits, in order.
    pub(crate) fn exits(&self) -> Vec<(String, Exit)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                SiteEvent::Command { command, .. } => Some((command.command.clone(), command.exit)),
                _ => None,
            })
            .collect()
    }

    /// Every event reported, in order.
    pub(crate) fn all(&self) -> Vec<SiteEvent> {
        self.0.lock().unwrap().clone()
    }

    /// The commands reported, in order.
    pub(crate) fn commands(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                SiteEvent::Command { command, .. } => Some(command.command.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Apply `plan` on `fake` (whose probe is `probe`).
///
/// # Arguments
///
/// * `fake` - The site
/// * `probe` - Its probe
/// * `plan` - The plan
/// * `events` - Receives the events
async fn run_on(
    fake: &FakeSite,
    probe: SiteProbe,
    plan: &BatchPlan<Bound>,
    events: &Events,
) -> SiteReport {
    let session = Session::new(fake, probe, Duration::from_secs(60));
    let reporter = ClosureReporter::new(|event: &SiteEvent| {
        events.0.lock().unwrap().push(event.clone());
    });
    Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &reporter,
        Retries::NONE,
    )
    .run()
    .await
}

/// Apply `request` on a site with `rows`, with `edit` applied to the fake.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - The plugins, as planned and as the site has them
/// * `edit` - Faults and changes after planning
async fn apply_with(
    request: OperationRequest,
    rows: &[(&str, &str)],
    edit: impl FnOnce(&mut FakeState),
) -> (SiteReport, FakeSite, Events) {
    let probe = probed(None).await;
    let plan = planned(request, rows, &probe);
    let fake = FakeSite::new(rows, Vec::new());
    fake.with(edit);
    let events = Events::default();
    let report = run_on(&fake, probe, &plan, &events).await;
    (report, fake, events)
}

/// The selection of `names`.
pub(crate) fn named(names: &[&str]) -> PluginSelection {
    PluginSelection::Slugs(names.iter().map(|n| slug(n)).collect())
}

/// `activate` with the boot check.
pub(crate) fn activate(names: &[&str]) -> OperationRequest {
    OperationRequest::Activate {
        plugins: named(names),
        activation: Activation::default(),
        health_check: true,
    }
}

/// `uninstall`.
fn uninstall(names: &[&str]) -> OperationRequest {
    OperationRequest::Uninstall {
        plugins: named(names),
    }
}

/// `deactivate` (loading the plugin).
fn deactivate(names: &[&str]) -> OperationRequest {
    OperationRequest::Deactivate {
        plugins: named(names),
        no_load: false,
    }
}

/// The item of `slug` in `report`.
pub(crate) fn item<'r>(report: &'r SiteReport, slug: &str) -> &'r ItemReport {
    report
        .items
        .iter()
        .find(|item| item.slug.as_str() == slug)
        .unwrap()
}

/// `(outcome, code)` of `slug`'s item.
pub(crate) fn result(report: &SiteReport, slug: &str) -> (Outcome, Option<Code>) {
    let item = item(report, slug);
    (item.outcome, item.code)
}

/// An `Exit` fault that changes nothing.
///
/// # Arguments
///
/// * `verb` - The verb
/// * `slug` - The plugin
/// * `exit` - The exit status
fn refuses(verb: &'static str, slug: &'static str, exit: i32) -> Fault {
    Fault::Exit {
        verb,
        slug,
        exit,
        stderr: "Error: nope\n",
        applied: false,
    }
}

// ---- Pure decisions -------------------------------------------------------

/// A command that ran.
fn ran(exit_code: i32, lines: &[&str]) -> Sent {
    Sent::Ran {
        command: "wp plugin activate".into(),
        exit_code,
        lines: lines.iter().map(|l| l.to_string()).collect(),
        message: lines.last().map(|l| l.to_string()),
    }
}

/// A command whose connection was lost.
fn lost() -> Sent {
    Sent::Lost {
        command: "wp plugin activate".into(),
        error: SiteError {
            code: Code::SshConnectionLost,
            message: "lost".into(),
        },
    }
}

/// `a` with `status`.
fn seen(status: PluginStatus) -> Observed {
    Observed::Installed {
        status,
        version: None,
        file: "a/a.php".into(),
    }
}

/// A failed re-read.
fn unreadable() -> std::result::Result<Observed, SiteError> {
    Err(SiteError {
        code: Code::SshUnreachable,
        message: "down".into(),
    })
}

/// `(outcome, code, warnings)` of a verdict.
fn summary(verdict: Verdict) -> (Outcome, Option<Code>, usize) {
    match verdict {
        Verdict::Done(done) => (Outcome::Done, None, done.warnings.len()),
        Verdict::Ended(ending) => (ending.outcome, Some(ending.code), 0),
    }
}

/// [`decide`] for an activation (found inactive, must leave active).
///
/// # Arguments
///
/// * `sent` - What the command did
/// * `reread` - The re-read
fn decide_activation(sent: Sent, reread: std::result::Result<Observed, SiteError>) -> Verdict {
    decide(
        3,
        sent,
        reread,
        &seen(PluginStatus::Inactive),
        &Expect::Inactive,
        &Expect::Active(ActivationScope::Site),
    )
}

/// A re-read that cannot tell.
fn undetermined() -> std::result::Result<Observed, SiteError> {
    Ok(Observed::Undetermined(
        crate::ops::model::Undetermined::Ambiguous,
    ))
}

#[test]
fn the_state_decides_the_outcome_whatever_the_exit_code() {
    let active = || Ok(seen(PluginStatus::Active));
    let inactive = || Ok(seen(PluginStatus::Inactive));
    let table = [
        // The expected state: done; a complaint is a warning.
        (ran(0, &[]), active(), (Outcome::Done, None, 0)),
        (ran(1, &["Error: x"]), active(), (Outcome::Done, None, 1)),
        (ran(0, &["Error: x"]), active(), (Outcome::Done, None, 1)),
        (ran(1, &[]), active(), (Outcome::Done, None, 1)),
        // Another state: failed, whatever the exit code.
        (
            ran(0, &[]),
            inactive(),
            (Outcome::Failed, Some(Code::VerificationFailed), 0),
        ),
        (
            ran(1, &["Error: x"]),
            inactive(),
            (Outcome::Failed, Some(Code::WpCommandFailed), 0),
        ),
        // Not re-readable, or the list cannot tell: unknown, never guessed.
        (
            ran(0, &[]),
            unreadable(),
            (Outcome::Unknown, Some(Code::OutcomeUnknown), 0),
        ),
        (
            ran(1, &["Error: x"]),
            undetermined(),
            (Outcome::Unknown, Some(Code::OutcomeUnknown), 0),
        ),
        // A lost connection is re-read: done, or unknown (the command may
        // still be running and change the state later).
        (lost(), active(), (Outcome::Done, None, 1)),
        (
            lost(),
            inactive(),
            (Outcome::Unknown, Some(Code::OutcomeUnknown), 0),
        ),
        (
            lost(),
            undetermined(),
            (Outcome::Unknown, Some(Code::OutcomeUnknown), 0),
        ),
        (
            lost(),
            unreadable(),
            (Outcome::Unknown, Some(Code::OutcomeUnknown), 0),
        ),
    ];
    for (sent, reread, want) in table {
        let label = format!("{sent:?} {reread:?}");
        assert_eq!(summary(decide_activation(sent, reread)), want, "{label}");
    }
}

#[test]
fn a_step_that_leaves_the_state_it_found_needs_a_clean_run() {
    // A reset: inactive before and after, so the re-read cannot tell
    // whether it ran.
    let reset = |sent, reread| {
        summary(decide(
            3,
            sent,
            reread,
            &seen(PluginStatus::Inactive),
            &Expect::Inactive,
            &Expect::Inactive,
        ))
    };
    let inactive = || Ok(seen(PluginStatus::Inactive));
    assert_eq!(reset(ran(0, &[]), inactive()), (Outcome::Done, None, 0));
    let failed = (Outcome::Failed, Some(Code::WpCommandFailed), 0);
    assert_eq!(reset(ran(1, &[]), inactive()), failed);
    assert_eq!(reset(ran(0, &["Error: x"]), inactive()), failed);
    assert_eq!(
        reset(lost(), inactive()),
        (Outcome::Unknown, Some(Code::OutcomeUnknown), 0)
    );
    let found = seen(PluginStatus::Inactive);
    let Verdict::Ended(ending) = decide(
        3,
        lost(),
        inactive(),
        &found,
        &Expect::Inactive,
        &Expect::Inactive,
    ) else {
        panic!("unknown");
    };
    assert!(ending.in_flight);
    assert!(
        ending
            .message
            .ends_with("the site shows inactive ('a/a.php', no version), as before the command, which cannot confirm it"),
        "{}",
        ending.message
    );
}

/// `a` active from the package with `version`.
///
/// # Arguments
///
/// * `version` - Its `Version` header
fn package_active(version: &str) -> Observed {
    Observed::Installed {
        status: PluginStatus::Active,
        version: Some(version.into()),
        file: "a/a.php".into(),
    }
}

/// [`decide`] for a replace of an active `a` with version `2.0`, found as
/// `found`, re-read as the active package.
///
/// # Arguments
///
/// * `sent` - What the command did
/// * `found` - What the precondition read showed
fn decide_replace(sent: Sent, found: &Observed) -> Verdict {
    let expect = Expect::Package {
        scope: Some(ActivationScope::Site),
        file: "a/a.php".into(),
        version: Some("2.0".into()),
    };
    let before = Expect::Active(ActivationScope::Site);
    decide(3, sent, Ok(package_active("2.0")), found, &before, &expect)
}

#[test]
fn a_step_whose_found_state_already_satisfies_its_expectation_needs_a_clean_run() {
    // Replace-shaped: found active with the package's file and version,
    // must leave the package active; the re-read shows what was found, so
    // it cannot tell whether the command ran.
    let same = package_active("2.0");
    let run = |sent| summary(decide_replace(sent, &same));
    assert_eq!(run(ran(0, &[])), (Outcome::Done, None, 0));
    assert_eq!(
        run(ran(1, &["Error: x"])),
        (Outcome::Failed, Some(Code::WpCommandFailed), 0)
    );
    assert_eq!(
        run(lost()),
        (Outcome::Unknown, Some(Code::OutcomeUnknown), 0)
    );
    let Verdict::Ended(ending) = decide_replace(lost(), &same) else {
        panic!("unknown");
    };
    assert!(
        ending
            .message
            .contains(", as before the command, which cannot confirm it"),
        "{}",
        ending.message
    );
    // Found inactive instead: the active package proves the step ran.
    let expect = Expect::Package {
        scope: Some(ActivationScope::Site),
        file: "a/a.php".into(),
        version: Some("2.0".into()),
    };
    let found = seen(PluginStatus::Inactive);
    let confirmed = |sent| {
        summary(decide(
            3,
            sent,
            Ok(package_active("2.0")),
            &found,
            &Expect::Inactive,
            &expect,
        ))
    };
    assert_eq!(confirmed(ran(1, &["Error: x"])), (Outcome::Done, None, 1));
    assert_eq!(confirmed(lost()), (Outcome::Done, None, 1));
}

#[test]
fn a_replace_that_changed_the_version_is_confirmed_whatever_the_exit() {
    // Found active at 1.0, re-read active at the package's 2.0: the
    // change proves the replace ran, though the state still satisfies
    // the precondition (active).
    let old = package_active("1.0");
    assert_eq!(
        summary(decide_replace(ran(0, &[]), &old)),
        (Outcome::Done, None, 0)
    );
    // A non-zero exit is kept as a warning, not a failure.
    let Verdict::Done(done) = decide_replace(ran(1, &["Error: x"]), &old) else {
        panic!("done");
    };
    assert!(!done.in_flight);
    assert_eq!(
        done.warnings,
        vec![ItemWarning::CommandComplained {
            command: "wp plugin activate".into(),
            exit_code: 1,
            lines: vec!["Error: x".into()],
        }]
    );
    // A lost connection: done, still in flight, with its warning.
    let Verdict::Done(done) = decide_replace(lost(), &old) else {
        panic!("done");
    };
    assert!(done.in_flight);
    assert_eq!(
        done.warnings,
        vec![ItemWarning::ConnectionLost {
            command: "wp plugin activate".into(),
            code: Code::SshConnectionLost,
        }]
    );
}

#[test]
fn an_unconfirmed_step_says_as_before_only_for_the_state_it_found() {
    // A reset found inactive at 1.0, re-read inactive at 2.0 (another
    // writer): still unconfirmable (inactive satisfies the precondition
    // and was expected), but not "as before the command".
    let found = Observed::Installed {
        status: PluginStatus::Inactive,
        version: Some("1.0".into()),
        file: "a/a.php".into(),
    };
    let reread = Observed::Installed {
        status: PluginStatus::Inactive,
        version: Some("2.0".into()),
        file: "a/a.php".into(),
    };
    let Verdict::Ended(ending) = decide(
        3,
        lost(),
        Ok(reread),
        &found,
        &Expect::Inactive,
        &Expect::Inactive,
    ) else {
        panic!("unknown");
    };
    assert_eq!(ending.outcome, Outcome::Unknown);
    assert!(!ending.message.contains("as before"), "{}", ending.message);
    assert!(
        ending.message.ends_with(
            "a state the site already satisfied before the command, which cannot confirm it"
        ),
        "{}",
        ending.message
    );
}

#[test]
fn confirmation_needs_the_precondition_gone_or_the_expected_state_new() {
    let inactive = seen(PluginStatus::Inactive);
    let active = seen(PluginStatus::Active);
    let site = Expect::Active(ActivationScope::Site);
    // An activation: the precondition no longer holds.
    assert!(confirms(&active, &inactive, &Expect::Inactive, &site));
    // A reset: inactive found and left.
    assert!(!confirms(
        &inactive,
        &inactive,
        &Expect::Inactive,
        &Expect::Inactive
    ));
    let package = Expect::Package {
        scope: Some(ActivationScope::Site),
        file: "a/a.php".into(),
        version: Some("2.0".into()),
    };
    let new = package_active("2.0");
    // A replace: the version changed to the package's, or did not.
    assert!(confirms(&new, &package_active("1.0"), &site, &package));
    assert!(!confirms(&new, &new, &site, &package));
}

#[test]
fn only_a_lost_command_is_left_in_flight() {
    let flight = |sent, reread| in_flight_command(&decide_activation(sent, reread));
    assert_eq!(flight(ran(0, &[]), unreadable()), None, "it ended");
    assert_eq!(flight(ran(0, &[]), undetermined()), None, "it ended");
    assert_eq!(flight(ran(0, &[]), Ok(seen(PluginStatus::Inactive))), None);
    assert_eq!(flight(ran(0, &[]), Ok(seen(PluginStatus::Active))), None);
    // Done, and still in flight: the remote command may not have ended.
    for reread in [
        Ok(seen(PluginStatus::Active)),
        Ok(seen(PluginStatus::Inactive)),
        undetermined(),
        unreadable(),
    ] {
        assert_eq!(flight(lost(), reread), Some("'wp plugin activate'".into()));
    }
    // What was seen is kept, and the message says it may still run.
    let Verdict::Ended(ending) = decide_activation(lost(), Ok(seen(PluginStatus::Inactive))) else {
        panic!("unknown");
    };
    assert_eq!(
        ending.failure.as_ref().and_then(|f| f.observed.clone()),
        Some(seen(PluginStatus::Inactive))
    );
    assert!(
        ending.message.contains("may still be running"),
        "{}",
        ending.message
    );
    // A boot check that did not complete may still be running too.
    let error = SiteError {
        code: Code::Timeout,
        message: "timed out".into(),
    };
    assert_eq!(
        in_flight_command(&boot_verdict(1, Err(error))),
        Some("'wp option get siteurl'".into())
    );
    // Halted items: blocked if nothing of them ran, else failed.
    let fresh = halted("'wp plugin activate'", false);
    assert_eq!(
        (fresh.outcome, fresh.code),
        (Outcome::Blocked, Code::OutcomeUnknown)
    );
    assert!(
        fresh.message.starts_with("not attempted:"),
        "{}",
        fresh.message
    );
    let started = halted("'wp plugin activate'", true);
    assert_eq!(
        (started.outcome, started.code),
        (Outcome::Failed, Code::OutcomeUnknown)
    );
    assert!(
        started.message.starts_with("stopped:"),
        "{}",
        started.message
    );
}

#[test]
fn a_failed_step_says_where_and_what_was_seen() {
    let Verdict::Ended(ending) = decide(
        2,
        ran(1, &["Error: Plugin 'a' could not be activated."]),
        Ok(seen(PluginStatus::Inactive)),
        &seen(PluginStatus::Inactive),
        &Expect::Inactive,
        &Expect::Active(ActivationScope::Site),
    ) else {
        panic!("a failure");
    };
    let failure = ending.failure.unwrap();
    assert_eq!(failure.step, 2);
    assert_eq!(failure.command, "wp plugin activate");
    assert_eq!(failure.exit_code, Some(1));
    assert_eq!(
        failure.stderr.as_deref(),
        Some("Error: Plugin 'a' could not be activated.")
    );
    assert_eq!(failure.observed, Some(seen(PluginStatus::Inactive)));
    assert_eq!(
        ending.message,
        "'wp plugin activate' exited 1 (Error: Plugin 'a' could not be activated.); the site \
         shows inactive ('a/a.php', no version), not active"
    );
    // A complaint without `Error:` lines shows the best stderr line.
    let Verdict::Done(done) = decide_activation(
        Sent::Ran {
            command: "wp plugin activate".into(),
            exit_code: 254,
            lines: Vec::new(),
            message: Some("PHP Fatal".into()),
        },
        Ok(seen(PluginStatus::Active)),
    ) else {
        panic!("done");
    };
    assert_eq!(done.command.as_deref(), Some("wp plugin activate"));
    assert!(!done.in_flight);
    assert_eq!(
        done.warnings,
        vec![ItemWarning::CommandComplained {
            command: "wp plugin activate".into(),
            exit_code: 254,
            lines: vec!["PHP Fatal".into()],
        }]
    );
}

#[test]
fn the_boot_check_fails_on_anything_but_a_boot() {
    let boots = BootCheck::Boots {
        notices: Notices::default(),
        siteurl_changed: Some("https://x.test".into()),
    };
    assert_eq!(
        boot_verdict(1, Ok(boots)),
        Done::ended(
            Some("wp option get siteurl"),
            vec![ItemWarning::SiteUrlChanged {
                url: "https://x.test".into()
            }]
        )
    );
    let fails = BootCheck::Fails {
        exit_code: 1,
        message: Some("Error: There has been a critical error on this website.".into()),
    };
    assert_eq!(
        summary(boot_verdict(1, Ok(fails))),
        (Outcome::Failed, Some(Code::HealthCheckFailed), 0)
    );
    let no_boot = BootCheck::NoBoot {
        defect: OutputDefect::Empty,
    };
    let Verdict::Ended(ending) = boot_verdict(1, Ok(no_boot)) else {
        panic!("a failure");
    };
    assert_eq!(ending.code, Code::HealthCheckFailed);
    assert!(
        ending.message.ends_with("it printed nothing"),
        "{}",
        ending.message
    );
    let error = SiteError {
        code: Code::SshConnectionLost,
        message: "lost".into(),
    };
    assert_eq!(
        summary(boot_verdict(1, Err(error))),
        (Outcome::Unknown, Some(Code::OutcomeUnknown), 0)
    );
}

#[tokio::test]
async fn guards_block_only_when_a_guarding_step_is_not_done() {
    let probe = probed(None).await;
    let plan = planned(
        uninstall(&["backwpup", "backwpup-pro"]),
        &[("backwpup", "active"), ("backwpup-pro", "active")],
        &probe,
    );
    let site_plan = &plan.sites()[0];
    let (index, guarded) = site_plan
        .steps
        .iter()
        .enumerate()
        .find(|(_, step)| !step.guards.is_empty())
        .unwrap();
    let mut ends = vec![Some(StepEnd::Done); index];
    assert_eq!(guard_block(guarded, site_plan, &ends), None);
    let guard = guarded.guards[0];
    ends[guard] = Some(StepEnd::NotDone(Code::WpCommandFailed));
    let (code, message) = guard_block(guarded, site_plan, &ends).unwrap();
    assert_eq!(code, Code::WpCommandFailed);
    assert!(
        message.contains("was not deactivated (wp_command_failed)"),
        "{message}"
    );
    ends[guard] = None;
    assert_eq!(
        guard_block(guarded, site_plan, &ends).map(|(code, _)| code),
        Some(Code::Undetermined)
    );
    assert_eq!(stop_outcome(false), Outcome::Blocked);
    assert_eq!(stop_outcome(true), Outcome::Failed);
}

// ---- Site runs ------------------------------------------------------------

#[tokio::test]
async fn nothing_is_uninstalled_before_every_deactivation_is_verified() {
    let rows = [("backwpup", "active"), ("akismet", "active")];
    let (report, fake, _) = apply_with(uninstall(&["backwpup", "akismet"]), &rows, |_| {}).await;
    assert_eq!(result(&report, "backwpup"), (Outcome::Done, None));
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    let ops = fake.ops();
    let first_removal = ops
        .iter()
        .position(|op| op.starts_with("uninstall"))
        .unwrap();
    let last_deactivation = ops
        .iter()
        .rposition(|op| op.starts_with("deactivate"))
        .unwrap();
    assert!(last_deactivation < first_removal, "{ops:?}");
    // Each change is followed by its verifying read.
    for (index, op) in ops.iter().enumerate() {
        if op.starts_with("deactivate") || op.starts_with("uninstall") {
            assert_eq!(
                ops.get(index + 1).map(String::as_str),
                Some("list"),
                "{ops:?}"
            );
        }
    }
    assert_eq!(fake.status("backwpup"), "absent");
    assert_eq!(fake.status("akismet"), "absent");
    assert!(report.files_changed);
    // P6.3: each removal's owner/group check runs right before it.
    let checked = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| op.starts_with("uninstall"))
        .all(|(index, _)| index > 0 && ops[index - 1] == "own check");
    assert!(checked, "{ops:?}");
    assert!(item(&report, "akismet").warnings.is_empty());
    assert!(item(&report, "akismet").ownership.is_some());

    // A deactivation that does not take: its uninstall never runs.
    let (report, fake, _) = apply_with(uninstall(&["akismet"]), &[("akismet", "active")], |s| {
        s.faults.push(refuses("deactivate", "akismet", 1));
    })
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    assert_eq!(fake.ops(), ["list", "deactivate akismet", "list"]);
    assert!(!report.files_changed, "no file-changing command was sent");
}

#[tokio::test]
async fn a_variant_switch_deactivates_before_it_activates() {
    let rows = [("backwpup", "active"), ("backwpup-pro", "inactive")];
    let (report, fake, events) = apply_with(activate(&["backwpup-pro"]), &rows, |_| {}).await;
    assert_eq!(result(&report, "backwpup-pro"), (Outcome::Done, None));
    assert_eq!(
        fake.ops(),
        [
            "list",
            "deactivate backwpup",
            "list",
            "activate backwpup-pro",
            "list",
            "boot",
        ]
    );
    assert_eq!(fake.status("backwpup"), "inactive");
    assert!(item(&report, "backwpup-pro").switched_off.is_empty());
    let done: Vec<(usize, &str)> = item(&report, "backwpup-pro")
        .steps_done
        .iter()
        .map(|d| (d.step, d.command.as_str()))
        .collect();
    assert_eq!(
        done,
        [
            (0, "wp plugin deactivate backwpup"),
            (1, "wp plugin activate backwpup-pro"),
            (2, "wp option get siteurl"),
        ]
    );
    assert!(!report.files_changed, "activations change no files");
    // Every command is reported, reads included, named with its plugin.
    assert_eq!(
        events.commands(),
        [
            "wp plugin list",
            "wp plugin deactivate backwpup",
            "wp plugin list",
            "wp plugin activate backwpup-pro",
            "wp plugin list",
            "wp option get siteurl",
        ]
    );
}

#[tokio::test]
async fn a_switch_is_not_undone_when_the_activation_or_boot_fails() {
    let rows = [("backwpup", "active"), ("backwpup-pro", "inactive")];
    // The activation does not take.
    let (report, fake, _) = apply_with(activate(&["backwpup-pro"]), &rows, |s| {
        s.faults.push(refuses("activate", "backwpup-pro", 1));
    })
    .await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!(
        (pro.outcome, pro.code),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    assert_eq!(pro.switched_off, vec![slug("backwpup")]);
    assert_eq!(fake.status("backwpup"), "inactive", "not re-activated");
    assert_eq!(fake.ops().last().map(String::as_str), Some("list"));
    // The boot check fails after the activation.
    let (report, fake, _) = apply_with(activate(&["backwpup-pro"]), &rows, |s| {
        s.boot_fails = true;
    })
    .await;
    let pro = item(&report, "backwpup-pro");
    assert_eq!(
        (pro.outcome, pro.code),
        (Outcome::Failed, Some(Code::HealthCheckFailed))
    );
    assert_eq!(pro.switched_off, vec![slug("backwpup")]);
    assert_eq!(pro.failure.as_ref().unwrap().exit_code, Some(1));
    assert_eq!(fake.status("backwpup"), "inactive");
    assert_eq!(fake.status("backwpup-pro"), "active", "no rollback");
    assert_eq!(fake.ops().last().map(String::as_str), Some("boot"));
}

#[tokio::test]
async fn a_failed_deactivation_blocks_only_its_family_members_removals() {
    let rows = [
        ("backwpup", "active"),
        ("backwpup-pro", "active"),
        ("akismet", "active"),
    ];
    let request = uninstall(&["backwpup", "backwpup-pro", "akismet"]);
    let (report, fake, _) = apply_with(request, &rows, |s| {
        s.faults.push(refuses("deactivate", "backwpup", 1));
    })
    .await;
    assert_eq!(
        result(&report, "backwpup"),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    // Pro was deactivated in pass 1; its uninstall routine assumed free
    // inactive, so it does not run: failed (attempted, not complete) with
    // the guard's code, and its done deactivation reported.
    let pro = item(&report, "backwpup-pro");
    assert_eq!(
        (pro.outcome, pro.code),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    assert_eq!(pro.failure, None, "no step of pro failed");
    let done: Vec<&str> = pro.steps_done.iter().map(|d| d.command.as_str()).collect();
    assert_eq!(done, ["wp plugin deactivate backwpup-pro"]);
    let message = pro.message.as_deref().unwrap();
    assert!(
        message.contains("'backwpup' was not deactivated"),
        "{message}"
    );
    assert_eq!(fake.status("backwpup-pro"), "inactive");
    // Unrelated: done.
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    let removals: Vec<String> = fake
        .ops()
        .into_iter()
        .filter(|op| op.starts_with("uninstall"))
        .collect();
    assert_eq!(removals, ["uninstall akismet"]);
}

#[tokio::test]
async fn a_lost_connection_is_re_read_into_done_or_unknown() {
    let rows = [("akismet", "active")];
    let lost = |applied, reads_fail| {
        move |state: &mut FakeState| {
            state.faults.push(Fault::Lost {
                verb: "deactivate",
                slug: "akismet",
                applied,
                reads_fail,
            });
        }
    };
    let (report, ..) = apply_with(deactivate(&["akismet"]), &rows, lost(true, 0)).await;
    let akismet = item(&report, "akismet");
    assert_eq!(akismet.outcome, Outcome::Done);
    assert_eq!(
        akismet.warnings,
        vec![ItemWarning::ConnectionLost {
            command: "wp plugin deactivate akismet".into(),
            code: Code::SshConnectionLost,
        }]
    );
    // Not applied yet: the command may still be running, so unknown. A
    // command whose transport failed is reported too, and so is a read
    // that failed.
    let (_, _, events) = apply_with(deactivate(&["akismet"]), &rows, lost(true, 1)).await;
    assert_eq!(
        events.exits(),
        [
            ("wp plugin list".to_string(), Exit::Status(0)),
            ("wp plugin deactivate akismet".into(), Exit::TransportFailed),
            ("wp plugin list".into(), Exit::TransportFailed),
        ]
    );
    let (report, ..) = apply_with(deactivate(&["akismet"]), &rows, lost(false, 0)).await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    let (report, ..) = apply_with(deactivate(&["akismet"]), &rows, lost(true, 1)).await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    // The expected state with a non-zero exit and `Error:`: done + warning.
    let (report, ..) = apply_with(deactivate(&["akismet"]), &rows, |s| {
        s.faults.push(Fault::Exit {
            verb: "deactivate",
            slug: "akismet",
            exit: 1,
            stderr: "Error: odd\n",
            applied: true,
        });
    })
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(akismet.outcome, Outcome::Done);
    assert!(matches!(
        akismet.warnings.as_slice(),
        [ItemWarning::CommandComplained { exit_code: 1, .. }]
    ));
    // An unexpected state with exit 0: failed.
    let (report, ..) = apply_with(deactivate(&["akismet"]), &rows, |s| {
        s.faults.push(refuses("deactivate", "akismet", 0));
    })
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Failed, Some(Code::VerificationFailed))
    );
}

#[tokio::test]
async fn a_command_that_may_still_run_stops_every_later_step_of_its_site() {
    // Pass 1 deactivates akismet, then loses backwpup's deactivation:
    // akismet's uninstall and backwpup's do not run. Akismet had started
    // (its deactivation is done): failed, not blocked.
    let rows = [("akismet", "active"), ("backwpup", "active")];
    let (report, fake, _) = apply_with(uninstall(&["akismet", "backwpup"]), &rows, |s| {
        s.faults.push(Fault::Lost {
            verb: "deactivate",
            slug: "backwpup",
            applied: false,
            reads_fail: 0,
        });
    })
    .await;
    assert_eq!(
        result(&report, "backwpup"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::OutcomeUnknown))
    );
    let message = akismet.message.as_deref().unwrap();
    assert!(
        message.starts_with("stopped:")
            && message.contains("'wp plugin deactivate backwpup'")
            && message.contains("may still be running"),
        "{message}"
    );
    assert_eq!(akismet.steps_done.len(), 1);
    assert_eq!(
        akismet.steps_done[0].command,
        "wp plugin deactivate akismet"
    );
    assert!(
        !fake.ops().iter().any(|op| op.starts_with("uninstall")),
        "{:?}",
        fake.ops()
    );
    assert_eq!(fake.status("akismet"), "inactive");
    assert!(!report.files_changed, "no file-changing command was sent");
    // A lost boot check stops the later activations too.
    let rows = [("akismet", "inactive"), ("backwpup", "inactive")];
    let (report, fake, _) = apply_with(activate(&["akismet", "backwpup"]), &rows, |s| {
        s.boot_lost = true;
    })
    .await;
    let ops = fake.ops();
    assert_eq!(
        ops.iter().filter(|op| op.starts_with("activate")).count(),
        1,
        "{ops:?}"
    );
    let outcomes: Vec<(Outcome, Option<Code>)> = ["akismet", "backwpup"]
        .iter()
        .map(|n| result(&report, n))
        .collect();
    assert!(
        outcomes.contains(&(Outcome::Unknown, Some(Code::OutcomeUnknown)))
            && outcomes.contains(&(Outcome::Blocked, Some(Code::OutcomeUnknown))),
        "{outcomes:?}"
    );
}

#[tokio::test]
async fn a_reset_that_complains_is_failed_since_the_re_read_cannot_confirm_it() {
    let reset = || OperationRequest::Reset {
        plugins: named(&["akismet"]),
        reactivate: false,
        keep_siblings: false,
    };
    let rows = [("akismet", "inactive")];
    let (report, ..) = apply_with(reset(), &rows, |s| {
        s.faults.push(Fault::Exit {
            verb: "reset",
            slug: "akismet",
            exit: 1,
            stderr: "Error: odd\n",
            applied: true,
        });
    })
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::WpCommandFailed))
    );
    assert_eq!(akismet.failure.as_ref().and_then(|f| f.exit_code), Some(1));
    assert!(akismet.steps_done.is_empty());
    // A clean run is done.
    let (report, ..) = apply_with(reset(), &rows, |_| {}).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert_eq!(
        item(&report, "akismet").steps_done[0].command,
        "wp plugin uninstall akismet --skip-delete"
    );
}

#[tokio::test]
async fn a_command_whose_start_was_not_seen_is_re_read_and_halts_the_site() {
    // No nonce line (a login shell may have eaten it while the script ran)
    // or a timeout before it: never proof that nothing ran.
    for timeout in [false, true] {
        let rows = [("akismet", "active"), ("backwpup", "active")];
        let (report, fake, _) = apply_with(deactivate(&["akismet", "backwpup"]), &rows, |s| {
            s.faults.push(Fault::NotSent {
                verb: "deactivate",
                slug: "akismet",
                timeout,
            });
        })
        .await;
        assert_eq!(
            result(&report, "akismet"),
            (Outcome::Unknown, Some(Code::OutcomeUnknown)),
            "timeout: {timeout}"
        );
        assert_eq!(
            result(&report, "backwpup"),
            (Outcome::Blocked, Some(Code::OutcomeUnknown))
        );
        assert!(!fake.ops().contains(&"deactivate backwpup".to_string()));
        // The re-read ran: the state decides what is known.
        assert_eq!(fake.ops(), ["list", "deactivate akismet", "list"]);
        // A started item's uninstall: unknown, and files may have changed.
        let (report, _, _) = apply_with(uninstall(&["akismet"]), &rows[..1], |s| {
            s.faults.push(Fault::NotSent {
                verb: "uninstall",
                slug: "akismet",
                timeout,
            });
        })
        .await;
        assert_eq!(
            result(&report, "akismet"),
            (Outcome::Unknown, Some(Code::OutcomeUnknown))
        );
        assert!(report.files_changed, "it may have run");
    }
}

#[test]
fn only_a_session_refusal_proves_nothing_was_sent() {
    let refused = Error::WpUserMissing {
        site: "s".into(),
        command: "plugin activate",
    };
    assert!(not_sent(&refused));
    let unseen = Error::ScriptNotRun {
        exit: Exit::Status(1),
        line: None,
    };
    assert!(!not_sent(&unseen));
    let early = Error::Timeout {
        after: Duration::from_secs(300),
        started: false,
    };
    assert!(!not_sent(&early));
    let invalid = Error::InvalidInput {
        subject: "session command".into(),
        problems: Vec::new(),
    };
    assert!(not_sent(&invalid));
    let killed = Error::Killed {
        exit: Exit::Killed { signal: None },
    };
    assert!(!not_sent(&killed));
    let execution = Execution::new(
        crate::remote::Nonce::random(),
        Exit::TransportFailed,
        crate::remote::Captured::whole(Vec::new()),
        crate::remote::Captured::whole(LOST.as_bytes().to_vec()),
        true,
        Duration::ZERO,
    );
    let ssh = Error::Ssh(crate::remote::classify(&execution).unwrap());
    assert!(!not_sent(&ssh));
}

#[tokio::test]
async fn a_lost_reset_is_unknown_and_stops_the_site() {
    // A reset leaves the state it found: the re-read cannot tell whether
    // it ran, so a lost one is never done, and nothing runs after it.
    let reset = OperationRequest::Reset {
        plugins: named(&["akismet"]),
        reactivate: true,
        keep_siblings: false,
    };
    let (report, fake, _) = apply_with(reset, &[("akismet", "inactive")], |s| {
        s.faults.push(Fault::Lost {
            verb: "reset",
            slug: "akismet",
            applied: false,
            reads_fail: 0,
        });
    })
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    assert!(
        !fake.ops().iter().any(|op| op.starts_with("activate")),
        "{:?}",
        fake.ops()
    );
}

#[tokio::test]
async fn a_lost_command_that_reached_its_state_still_stops_the_site() {
    // The deactivation is seen done, but its remote command may still be
    // running: the next item's command is not sent.
    let rows = [("akismet", "active"), ("backwpup", "active")];
    let (report, fake, _) = apply_with(deactivate(&["akismet", "backwpup"]), &rows, |s| {
        s.faults.push(Fault::Lost {
            verb: "deactivate",
            slug: "akismet",
            applied: true,
            reads_fail: 0,
        });
    })
    .await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert_eq!(
        result(&report, "backwpup"),
        (Outcome::Blocked, Some(Code::OutcomeUnknown))
    );
    assert!(!fake.ops().contains(&"deactivate backwpup".to_string()));
}

#[tokio::test]
async fn drift_stops_the_item_before_its_command() {
    let rows = [("backwpup", "active"), ("akismet", "active")];
    // Changed between the plan and the apply: not attempted.
    let probe = probed(None).await;
    let plan = planned(uninstall(&["akismet"]), &rows, &probe);
    let fake = FakeSite::new(
        &[("backwpup", "active"), ("akismet", "inactive")],
        Vec::new(),
    );
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Blocked, Some(Code::StateDrifted))
    );
    let message = akismet.message.as_deref().unwrap();
    assert!(message.contains("it shows inactive"), "{message}");
    assert_eq!(fake.ops(), ["list"]);
    // Changed mid-run: the read that verified a step is the next one's
    // precondition.
    let (report, fake, _) = apply_with(deactivate(&["backwpup", "akismet"]), &rows, |s| {
        s.faults.push(Fault::Also {
            verb: "deactivate",
            slug: "backwpup",
            other: "akismet",
            status: "absent",
        });
    })
    .await;
    assert_eq!(result(&report, "backwpup"), (Outcome::Done, None));
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::StateDrifted))
    );
    assert!(!fake.ops().contains(&"deactivate akismet".to_string()));
}

#[tokio::test]
async fn a_health_check_failure_fails_its_item_only_and_the_site_is_read_again() {
    let rows = [("akismet", "inactive"), ("backwpup", "inactive")];
    let (report, fake, _) = apply_with(activate(&["akismet", "backwpup"]), &rows, |s| {
        s.boot_fails = true;
    })
    .await;
    for name in ["akismet", "backwpup"] {
        assert_eq!(
            result(&report, name),
            (Outcome::Failed, Some(Code::HealthCheckFailed))
        );
        assert_eq!(fake.status(name), "active", "no rollback");
    }
    // A request with every plugin loaded may change them: read again.
    let ops = fake.ops();
    let boot = ops.iter().position(|op| op == "boot").unwrap();
    assert_eq!(
        ops.get(boot + 1).map(String::as_str),
        Some("list"),
        "{ops:?}"
    );
}

#[tokio::test]
async fn lifecycle_commands_act_as_the_wordpress_user_and_reads_do_not() {
    let rows = [("backwpup", "active"), ("backwpup-pro", "inactive")];
    let (_, fake, _) = apply_with(activate(&["backwpup-pro"]), &rows, |_| {}).await;
    let scripts = fake.scripts();
    assert_eq!(scripts.len(), 6);
    for script in &scripts {
        let mutation = script.contains("'activate'") || script.contains("'deactivate'");
        assert_eq!(script.contains("--user=1"), mutation, "{script}");
    }
}

#[tokio::test]
async fn without_a_wordpress_user_lifecycle_items_are_blocked_and_nothing_runs() {
    let probe = probed(Some(NO_USER)).await;
    let rows = [("akismet", "inactive")];
    let plan = planned(activate(&["akismet"]), &rows, &probe);
    assert_eq!(
        plan.sites()[0].items[0].disposition,
        Disposition::Blocked(crate::ops::model::BlockReason::WpUserMissing)
    );
    // An ownership check runs no WP-CLI command: not blocked.
    let check = OperationRequest::Ownership {
        plugins: named(&["akismet"]),
        fix: false,
    };
    let checked = planned(check, &rows, &probe);
    assert_eq!(checked.sites()[0].items[0].disposition, Disposition::Act);
    let fake = FakeSite::new(&rows, Vec::new());
    let report = run_on(&fake, probe.clone(), &plan, &Events::default()).await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::WpUserMissing))
    );
    assert!(fake.ops().is_empty());
    // Planned while a user existed, gone since: the session refuses the
    // command and nothing runs.
    let with_user = probed(None).await;
    let plan = planned(activate(&["akismet"]), &rows, &with_user);
    let fake = FakeSite::new(&rows, Vec::new());
    let report = run_on(&fake, probe, &plan, &Events::default()).await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::WpUserMissing))
    );
    assert_eq!(fake.ops(), ["list"]);
}

/// `apvm wp ownership` of `names` (`fix`: `--fix`).
///
/// # Arguments
///
/// * `names` - The plugins
/// * `fix` - Repair
fn ownership(names: &[&str], fix: bool) -> OperationRequest {
    OperationRequest::Ownership {
        plugins: named(names),
        fix,
    }
}

/// A check's reply: owner, group, dirs, files, open listings as `LIST`
/// prints them (`""`: nothing found).
///
/// # Arguments
///
/// * `listings` - Each listing's stdout, in kind order
fn check(listings: &[&str]) -> Reply {
    Reply::Steps(listings.iter().map(|out| FakeStep::ok(*out)).collect())
}

/// Apply `request` on a site with `rows` whose `ownership` is `policy`,
/// the ownership scripts answered with `own`.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - The plugins
/// * `policy` - The site's `ownership`
/// * `own` - Replies to the ownership scripts, in order
async fn own_with(
    request: OperationRequest,
    rows: &[(&str, &str)],
    policy: OwnershipPolicy,
    own: Vec<Reply>,
) -> (SiteReport, FakeSite, Events) {
    let probe = probed(None).await;
    let plan = planned(request, rows, &probe);
    let fake = FakeSite::new(rows, Vec::new());
    fake.with(|s| s.own = own.into());
    let events = Events::default();
    let session = Session::new(&fake, probe, Duration::from_secs(60));
    let reporter = ClosureReporter::new(|event: &SiteEvent| {
        events.0.lock().unwrap().push(event.clone());
    });
    let report = Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &reporter,
        Retries::NONE,
    )
    .with_ownership(policy)
    .run()
    .await;
    (report, fake, events)
}

#[tokio::test]
async fn a_clean_tree_is_done_without_repairs_and_open_entries_are_warned() {
    let rows = [("akismet", "active")];
    let replies = vec![check(&["", "", "", "", "/p/akismet/x\n1\n"])];
    let (report, fake, events) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!((akismet.outcome, akismet.code), (Outcome::Done, None));
    assert!(akismet.steps_done.is_empty(), "nothing changed");
    assert_eq!(
        akismet.warnings,
        [ItemWarning::OpenToOthers {
            count: 1,
            entries: vec!["/p/akismet/x".into()]
        }]
    );
    assert_eq!(fake.ops(), ["list", "own check"]);
    // The check runs as the identity, on the plugin's folder, numeric ids.
    let script = fake.scripts().pop().unwrap();
    assert!(
        script.contains(
            "sudo -n -u 'www-data' -g 'www-data' -- env -u BASH_ENV -u ENV -u CDPATH sh -c"
        ),
        "{script}"
    );
    assert!(script.contains("sh owner '/var/www/single/wp-content/plugins/akismet' 33 33 '0000'"));
    assert!(script.contains("sh dirs '/var/www/single/wp-content/plugins/akismet' 33 33 '0050'"));
    assert!(
        events
            .commands()
            .contains(&"find (ownership check of 'akismet')".to_string())
    );
    assert!(report.ok());
}

#[tokio::test]
async fn the_ladder_repairs_group_then_modes_and_re_checks_after_each() {
    let rows = [("akismet", "inactive")];
    let replies = vec![
        check(&["", "/p/a\n1\n", "", "/p/f\n1\n", ""]),
        Reply::Steps(vec![FakeStep::ok("")]),
        check(&["", "", "", "/p/f\n1\n", ""]),
        Reply::Steps(vec![FakeStep::ok("")]),
        check(&["", "", "", "", ""]),
    ];
    let (report, fake, _) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Done, None),
        "{akismet:?}"
    );
    assert_eq!(
        fake.ops(),
        [
            "list",
            "own check",
            "own chgrp",
            "own check",
            "own chmod",
            "own check"
        ]
    );
    let scripts = fake.scripts();
    let path = "'/var/www/single/wp-content/plugins/akismet'";
    assert!(scripts[2].contains(&format!(
        "sudo -n -u 'www-data' -g 'www-data' -- chgrp -R -h -- +33 {path}"
    )));
    // Only the kind that misses bits.
    assert!(!scripts[4].contains("-type d"));
    assert!(scripts[4].contains(&format!("find {path} -type f -exec chmod g+r {{}} +")));
    let owned = akismet.ownership.as_ref().unwrap();
    assert_eq!(
        owned.repairs.iter().map(|r| r.rung).collect::<Vec<_>>(),
        [Rung::Group, Rung::Modes]
    );
    assert_eq!(akismet.steps_done.len(), 1, "one step, its repairs");
    assert!(akismet.steps_done[0].command.contains("chgrp -R -h -- +33"));
    assert!(!report.files_changed, "ownership is not plugin code");
}

#[tokio::test]
async fn a_foreign_owner_is_unfixable_with_reviewed_admin_commands() {
    let rows = [("akismet", "inactive")];
    let foreign = "/p/akismet\n/p/akismet/a.php\n2\n";
    let replies = vec![check(&[foreign, "", "", "", ""])];
    let (report, fake, _) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::OwnershipUnfixable))
    );
    assert_eq!(fake.ops(), ["list", "own check"], "no repair, no root");
    let message = akismet.message.as_deref().unwrap();
    assert!(
        message.contains("2 entries not owned by uid 33: /p/akismet, /p/akismet/a.php"),
        "{message}"
    );
    let path = "'/var/www/single/wp-content/plugins/akismet'";
    assert_eq!(
        akismet.ownership.as_ref().unwrap().commands,
        [format!(
            "l=$(find {path} ! -type d -links +1 -print) && test -z \"$l\" && \
             chown -R -P -h -- +33:+33 {path}"
        )]
    );
    assert!(
        message.contains("apvm never runs this as root"),
        "{message}"
    );
    assert!(
        message.contains(crate::ops::ownership::PRECAUTION),
        "{message}"
    );
}

#[tokio::test]
async fn no_policy_ever_sends_a_root_command_or_a_chown() {
    let rows = [("akismet", "active")];
    // Every mismatch at once: foreign owner, group, bits; then the same
    // before a removal (deactivation, check, uninstall).
    let all = || {
        let mismatch = || check(&["/p/a\n1\n", "/p/b\n1\n", "/p/c\n1\n", "/p/d\n1\n", ""]);
        vec![mismatch(), mismatch(), mismatch()]
    };
    for policy in OwnershipPolicy::ALL {
        for fix in [true, false] {
            let (report, fake, _) =
                own_with(ownership(&["akismet"], fix), &rows, policy, all()).await;
            let scripts = fake.scripts();
            for script in &scripts {
                assert!(!script.contains("-u root"), "{policy} {fix}: {script}");
                assert!(!script.contains("chown"), "{policy} {fix}: {script}");
            }
            if policy != OwnershipPolicy::Off {
                assert_eq!(
                    result(&report, "akismet").1,
                    Some(Code::OwnershipUnfixable),
                    "{policy} {fix}"
                );
                let owned = item(&report, "akismet").ownership.clone().unwrap();
                assert!(owned.repairs.is_empty(), "the identity owns nothing here");
            }
        }
        let (_, fake, _) = own_with(uninstall(&["akismet"]), &rows, policy, all()).await;
        for script in fake.scripts() {
            assert!(
                !script.contains("-u root") && !script.contains("chown"),
                "{script}"
            );
        }
    }
    // `mirror-root` acts as `mirror`, and says so.
    let (report, ..) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::MirrorRoot,
        all(),
    )
    .await;
    let message = item(&report, "akismet").message.clone().unwrap();
    assert!(
        message.contains("'mirror-root' is deprecated and acts as 'mirror'"),
        "{message}"
    );
}

#[tokio::test]
async fn before_a_removal_a_foreign_tree_blocks_the_removal() {
    let rows = [("akismet", "inactive")];
    let replies = vec![check(&["/p/akismet\n1\n", ""])];
    let (report, fake, _) = own_with(
        uninstall(&["akismet"]),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    // Nothing of the item ran or changed: blocked, not failed.
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::OwnershipUnfixable))
    );
    assert!(item(&report, "akismet").failure.is_none());
    assert_eq!(fake.ops(), ["list", "own check"], "never uninstalled");
    assert_eq!(fake.status("akismet"), "inactive");
    // Owner and group only before a removal.
    let script = &fake.scripts()[1];
    for (kind, listed) in [
        ("owner", 1),
        ("group", 1),
        ("dirs", 0),
        ("files", 0),
        ("open", 0),
    ] {
        assert_eq!(
            script.matches(&format!("' sh {kind} '")).count(),
            listed,
            "{kind}"
        );
    }
    // After a deactivation of the same item ran: failed.
    let rows = [("akismet", "active")];
    let replies = vec![check(&["/p/akismet\n1\n", ""])];
    let (report, fake, _) = own_with(
        uninstall(&["akismet"]),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Failed, Some(Code::OwnershipUnfixable))
    );
    assert_eq!(fake.status("akismet"), "inactive");
    assert!(!fake.ops().iter().any(|op| op.starts_with("uninstall")));
}

#[tokio::test]
async fn a_find_without_uid_skips_the_check_before_a_removal_only() {
    let rows = [("akismet", "inactive")];
    let busybox = || {
        vec![Reply::Steps(vec![
            FakeStep::status(65, "", ""),
            FakeStep::status(65, "", ""),
        ])]
    };
    let (report, fake, _) = own_with(
        uninstall(&["akismet"]),
        &rows,
        OwnershipPolicy::Mirror,
        busybox(),
    )
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!((akismet.outcome, akismet.code), (Outcome::Done, None));
    assert_eq!(akismet.warnings, [ItemWarning::OwnershipUnsupported]);
    assert_eq!(
        fake.ops(),
        ["list", "own check", "uninstall akismet", "list"]
    );
    assert_eq!(fake.status("akismet"), "absent");
    // A full check fails closed, with the reason.
    let full = vec![Reply::Steps(vec![
        FakeStep::status(65, "", ""),
        FakeStep::status(65, "", ""),
        FakeStep::ok(""),
        FakeStep::ok(""),
        FakeStep::ok(""),
    ])];
    let (report, ..) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::Mirror,
        full,
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Failed, Some(Code::OwnershipUnfixable))
    );
    let message = item(&report, "akismet").message.clone().unwrap();
    assert!(message.contains("has no -uid/-gid"), "{message}");
    assert!(message.contains("install GNU findutils"), "{message}");
    let owned = item(&report, "akismet").ownership.clone().unwrap();
    assert!(owned.commands.is_empty(), "nothing is known to fix");
    // Before a removal, a group listing that did find entries is a
    // mismatch the server could tell: not skipped.
    let group = vec![Reply::Steps(vec![
        FakeStep::status(65, "", ""),
        FakeStep::ok("/p/akismet/x\n1\n"),
    ])];
    let (report, fake, _) = own_with(
        uninstall(&["akismet"]),
        &rows,
        OwnershipPolicy::Mirror,
        group,
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::OwnershipUnfixable))
    );
    assert_eq!(fake.status("akismet"), "inactive");
    // A `find` that failed outright (exit 70) is never skipped.
    let broken = vec![Reply::Steps(vec![
        FakeStep::status(70, "", ""),
        FakeStep::status(70, "", ""),
    ])];
    let (report, fake, _) = own_with(
        uninstall(&["akismet"]),
        &rows,
        OwnershipPolicy::Mirror,
        broken,
    )
    .await;
    assert_eq!(result(&report, "akismet").1, Some(Code::OwnershipUnfixable));
    assert_eq!(fake.status("akismet"), "inactive");
}

#[tokio::test]
async fn policies_check_off_and_check_only_requests() {
    let rows = [("akismet", "inactive")];
    let group = || vec![check(&["", "/p/a\n1\n", "", "", ""])];
    // `check`: reported, never repaired.
    let (report, fake, _) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::Check,
        group(),
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Failed, Some(Code::OwnershipUnfixable))
    );
    assert_eq!(fake.ops(), ["list", "own check"]);
    // No `--fix`: the same on a `mirror-root` site.
    let (report, fake, _) = own_with(
        ownership(&["akismet"], false),
        &rows,
        OwnershipPolicy::MirrorRoot,
        group(),
    )
    .await;
    assert_eq!(result(&report, "akismet").1, Some(Code::OwnershipUnfixable));
    assert_eq!(fake.ops(), ["list", "own check"]);
    let message = item(&report, "akismet").message.clone().unwrap();
    assert!(message.contains("not repaired"), "{message}");
    // `off`: nothing at all, and the request says so; a removal is silent.
    let (report, fake, _) = own_with(
        ownership(&["akismet"], true),
        &rows,
        OwnershipPolicy::Off,
        Vec::new(),
    )
    .await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert_eq!(
        item(&report, "akismet").warnings,
        [ItemWarning::OwnershipNotChecked]
    );
    assert_eq!(fake.ops(), ["list"]);
    let (report, fake, _) = own_with(
        uninstall(&["akismet"]),
        &rows,
        OwnershipPolicy::Off,
        Vec::new(),
    )
    .await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert!(item(&report, "akismet").warnings.is_empty());
    assert_eq!(fake.ops(), ["list", "uninstall akismet", "list"]);
}

#[tokio::test]
async fn a_check_that_cannot_be_read_stops_the_item_and_a_lost_repair_is_in_flight() {
    let rows = [("akismet", "inactive"), ("backwpup", "inactive")];
    // The check's connection is lost: the item stops with that code,
    // `blocked` since nothing of it ran; the next item runs.
    let replies = vec![Reply::status(255, "", LOST)];
    let (report, fake, _) = own_with(
        ownership(&["akismet", "backwpup"], true),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::SshConnectionLost))
    );
    assert_eq!(result(&report, "backwpup"), (Outcome::Done, None));
    assert_eq!(fake.ops(), ["list", "own check", "own check"]);
    // Output that cannot be split is never read as clean.
    let replies = vec![Reply::ok("garbage")];
    let (report, ..) = own_with(
        ownership(&["akismet"], true),
        &rows[..1],
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::ProbeFailed))
    );
    // A repair whose connection is lost may still run: unknown, and the
    // site's later steps stop.
    let replies = vec![
        check(&["", "/p/a\n1\n", "", "", ""]),
        Reply::status(255, "", LOST),
    ];
    let (report, fake, _) = own_with(
        ownership(&["akismet", "backwpup"], true),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    assert_eq!(
        result(&report, "backwpup"),
        (Outcome::Blocked, Some(Code::OutcomeUnknown))
    );
    assert_eq!(fake.ops(), ["list", "own check", "own chgrp"]);
}

#[tokio::test]
async fn a_re_check_that_cannot_be_read_after_a_repair_is_unknown_not_in_flight() {
    let rows = [("akismet", "inactive"), ("backwpup", "inactive")];
    let replies = vec![
        check(&["", "/p/a\n1\n", "", "", ""]),
        Reply::Steps(vec![FakeStep::ok("")]),
        Reply::status(255, "", LOST),
    ];
    let (report, fake, _) = own_with(
        ownership(&["akismet", "backwpup"], true),
        &rows,
        OwnershipPolicy::Mirror,
        replies,
    )
    .await;
    let akismet = item(&report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    let message = akismet.message.as_deref().unwrap();
    assert!(
        message.contains("was repaired, but the check after 'sudo -n -u 'www-data'"),
        "{message}"
    );
    let failure = akismet.failure.as_ref().unwrap();
    assert!(
        failure.command.contains("chgrp -R -h -- +33"),
        "{failure:?}"
    );
    assert_eq!(failure.exit_code, Some(0));
    // The repair ended: the site's next item still runs.
    assert_eq!(result(&report, "backwpup"), (Outcome::Done, None));
    assert_eq!(
        fake.ops(),
        ["list", "own check", "own chgrp", "own check", "own check"]
    );
}

#[tokio::test]
async fn plan_facts_tell_a_missing_user_from_an_opted_out_site() {
    let picked = probed(None).await;
    assert!(!PlanFacts::of(&picked).wp_user_missing);
    assert!(matches!(PlanUser::of(&picked), PlanUser::User(user) if user.id.get() == 1));
    let missing = probed(Some(NO_USER)).await;
    assert!(PlanFacts::of(&missing).wp_user_missing);
    assert_eq!(PlanUser::of(&missing), PlanUser::Missing);
    // `wp_user: false`: nobody is needed, so nothing is missing.
    let off = site(|site| site.wp_user = Some(crate::inventory::WpUser::None));
    let replies = happy_with_user(&Host::deploy(), NO_USER);
    let probe = probe(&FakeTransport::new(replies), &off).await.unwrap();
    assert!(probe.wp_user_off());
    let facts = PlanFacts::of(&probe);
    assert!(!facts.wp_user_missing);
    assert_eq!(PlanUser::of(&probe), PlanUser::Off);
    assert_eq!(facts.php_version, probe.facts.php_version);
    assert_eq!(facts.multisite, probe.facts.multisite);
}

#[tokio::test]
async fn files_changed_is_set_by_file_changing_commands_only() {
    let delete = OperationRequest::Delete {
        plugins: named(&["akismet"]),
    };
    let (report, ..) = apply_with(delete, &[("akismet", "inactive")], |_| {}).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
    assert!(report.files_changed);
    // A reset whose outcome is unknown was sent: files may have changed.
    let reset = OperationRequest::Reset {
        plugins: named(&["akismet"]),
        reactivate: false,
        keep_siblings: false,
    };
    let (report, ..) = apply_with(reset, &[("akismet", "inactive")], |s| {
        s.faults.push(Fault::Lost {
            verb: "reset",
            slug: "akismet",
            applied: false,
            reads_fail: 1,
        });
    })
    .await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Unknown, Some(Code::OutcomeUnknown))
    );
    assert!(report.files_changed);
    let (report, ..) = apply_with(deactivate(&["akismet"]), &[("akismet", "active")], |_| {}).await;
    assert!(!report.files_changed);
}

#[test]
fn file_changing_items_are_blocked_only_when_the_constant_is_set_and_not_allowed() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let probe = rt.block_on(probed(None));
    // `akismet` is uninstalled (deactivate, uninstall), `basic` too; an
    // activation changes no files.
    let rows = [("akismet", "active"), ("basic", "inactive")];
    let plan = planned(uninstall(&["akismet", "basic"]), &rows, &probe);
    let site = &plan.sites()[0];
    assert_eq!(file_mods_blocked(site, true, false), [0, 1]);
    assert_eq!(file_mods_blocked(site, true, true), Vec::<usize>::new());
    assert_eq!(file_mods_blocked(site, false, false), Vec::<usize>::new());
    let plan = planned(activate(&["basic"]), &rows, &probe);
    assert_eq!(
        file_mods_blocked(&plan.sites()[0], true, false),
        Vec::<usize>::new()
    );
}

#[tokio::test]
async fn disallow_file_mods_set_since_the_plan_blocks_file_changes_before_anything_runs() {
    let probe = probed(None).await;
    let mut now = probe.clone();
    now.facts.disallow_file_mods = true;
    let reset = OperationRequest::Reset {
        plugins: named(&["akismet"]),
        reactivate: false,
        keep_siblings: false,
    };
    let delete = OperationRequest::Delete {
        plugins: named(&["akismet"]),
    };
    // Planned without the constant: the plan acts; the fresh probe has it.
    for (name, request) in [
        ("uninstall", uninstall(&["akismet"])),
        ("reset", reset),
        ("delete", delete),
    ] {
        let rows = [("akismet", "active")];
        let plan = planned(request, &rows, &probe);
        assert!(!plan.sites()[0].steps.is_empty(), "{name}");
        for allowed in [false, true] {
            let fake = FakeSite::new(&rows, Vec::new());
            let session = Session::new(&fake, now.clone(), Duration::from_secs(60));
            let report = Executor::new(
                &session,
                &plan.sites()[0],
                plan.sources(),
                &NullReporter,
                Retries::NONE,
            )
            .with_file_mods(allowed)
            .run()
            .await;
            if allowed {
                assert_eq!(result(&report, "akismet"), (Outcome::Done, None), "{name}");
                continue;
            }
            assert_eq!(
                result(&report, "akismet"),
                (Outcome::Blocked, Some(Code::FileModsDisallowed)),
                "{name}"
            );
            let message = item(&report, "akismet").message.clone().unwrap_or_default();
            assert!(message.contains("DISALLOW_FILE_MODS"), "{message}");
            // Not even its deactivation ran; nothing was read or sent.
            assert!(fake.ops().is_empty(), "{name}: {:?}", fake.ops());
            assert_eq!(fake.status("akismet"), "active");
            assert!(!report.files_changed);
        }
    }
    // Deactivating changes no files: it still runs.
    let rows = [("akismet", "active")];
    let plan = planned(deactivate(&["akismet"]), &rows, &probe);
    let fake = FakeSite::new(&rows, Vec::new());
    let report = run_on(&fake, now, &plan, &Events::default()).await;
    assert_eq!(result(&report, "akismet"), (Outcome::Done, None));
}

#[test]
fn only_a_replace_that_found_its_package_is_unconfirmed() {
    let package = Expect::Package {
        scope: Some(ActivationScope::Site),
        file: "a/a.php".into(),
        version: Some("2.0".into()),
    };
    let found = |version: &str| Observed::Installed {
        status: PluginStatus::Active,
        version: Some(version.into()),
        file: "a/a.php".into(),
    };
    let install = |mode| Action::Install {
        slug: slug("a"),
        source: 0,
        mode,
    };
    let replace = install(InstallMode::Replace);
    assert_eq!(
        unconfirmed_replace(&replace, &found("2.0"), &package),
        Some(ItemWarning::ReplaceUnconfirmed)
    );
    assert_eq!(unconfirmed_replace(&replace, &found("1.0"), &package), None);
    // Found inactive, expected active: the state differs.
    let inactive = Observed::Installed {
        status: PluginStatus::Inactive,
        version: Some("2.0".into()),
        file: "a/a.php".into(),
    };
    assert_eq!(unconfirmed_replace(&replace, &inactive, &package), None);
    assert_eq!(
        unconfirmed_replace(&install(InstallMode::Fresh), &found("2.0"), &package),
        None
    );
    let reset = Action::Reset { slug: slug("a") };
    assert_eq!(unconfirmed_replace(&reset, &found("2.0"), &package), None);
}

#[tokio::test]
async fn planned_outcomes_pass_through_and_a_failed_first_read_blocks() {
    let rows = [("akismet", "active")];
    let (report, fake, _) = apply_with(activate(&["akismet", "missing"]), &rows, |_| {}).await;
    assert_eq!(result(&report, "akismet"), (Outcome::NoOp, None));
    assert_eq!(
        result(&report, "missing"),
        (Outcome::Blocked, Some(Code::NotInstalled))
    );
    assert!(fake.ops().is_empty(), "nothing to run");
    let (report, fake, _) = apply_with(deactivate(&["akismet"]), &rows, |s| s.reads_fail = 1).await;
    assert_eq!(
        result(&report, "akismet"),
        (Outcome::Blocked, Some(Code::SshConnectionLost))
    );
    assert_eq!(fake.ops(), ["list"]);
}

/// A site lock kept in memory: counts its beats and fails from beat
/// `fails_at` on (1-based; `None`: never).
struct MemoryLock {
    /// Beats so far.
    beats: Mutex<usize>,
    /// The first beat that fails.
    fails_at: Option<usize>,
}

impl MemoryLock {
    /// A lock whose beat `fails_at` and later ones fail.
    ///
    /// # Arguments
    ///
    /// * `fails_at` - The first failing beat (`None`: never)
    fn new(fails_at: Option<usize>) -> Self {
        Self {
            beats: Mutex::new(0),
            fails_at,
        }
    }

    /// Beats so far.
    fn beats(&self) -> usize {
        *self.beats.lock().unwrap()
    }
}

impl Heartbeat for MemoryLock {
    /// Count the beat; fail from `fails_at` on.
    fn beat(&self) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move {
            let mut beats = self.beats.lock().unwrap();
            *beats += 1;
            match self.fails_at {
                Some(at) if *beats >= at => Err("the site lock '/tmp/x' is gone".into()),
                _ => Ok(()),
            }
        })
    }
}

/// Apply `request` on a site with `rows`, keeping `lock`: what ran, the
/// site, and how many steps the plan had.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - The plugins
/// * `lock` - The site lock
async fn apply_locked(
    request: OperationRequest,
    rows: &[(&str, &str)],
    lock: &MemoryLock,
) -> (Executed, FakeSite, usize) {
    let probe = probed(None).await;
    let plan = planned(request, rows, &probe);
    let steps = plan.sites()[0].steps.len();
    let fake = FakeSite::new(rows, Vec::new());
    let session = Session::new(&fake, probe, Duration::from_secs(60));
    let executed = Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &crate::progress::NullReporter,
        Retries::NONE,
    )
    .with_heartbeat(lock)
    .execute()
    .await;
    (executed, fake, steps)
}

#[tokio::test]
async fn the_lock_is_kept_before_each_command_and_its_loss_stops_the_site() {
    // Kept: a beat when each step starts, again right before its check or
    // command, before each command's verifying re-read and before each
    // ownership command; nothing reports a lost lock.
    let rows = [("akismet", "active"), ("backwpup", "active")];
    let lock = MemoryLock::new(None);
    let (executed, fake, steps) =
        apply_locked(uninstall(&["akismet", "backwpup"]), &rows, &lock).await;
    assert!(executed.report.ok(), "{:?}", executed.report);
    assert_eq!(executed.lock_lost, None);
    let ops = fake.ops();
    let own = ops.iter().filter(|op| op.starts_with("own ")).count();
    let lifecycle = ops.len() - own - ops.iter().filter(|op| *op == "list").count();
    assert_eq!((lifecycle, own), (4, 2), "{ops:?}");
    // Ownership checks keep the lock before each of their commands too.
    assert_eq!(lock.beats(), 2 * steps + lifecycle + own);
    // Lost between the pre-read and the first command: nothing is sent.
    let lock = MemoryLock::new(Some(2));
    let (executed, fake, _) = apply_locked(uninstall(&["akismet", "backwpup"]), &rows, &lock).await;
    assert_eq!(fake.ops(), ["list"]);
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    // Lost while akismet's deactivation ran: it is still verified (done),
    // then nothing more is sent: akismet failed, backwpup blocked, both
    // `site_locked`.
    let lock = MemoryLock::new(Some(3));
    let (executed, fake, _) = apply_locked(uninstall(&["akismet", "backwpup"]), &rows, &lock).await;
    assert_eq!(lock.beats(), 3, "no beat after the loss");
    assert_eq!(fake.ops(), ["list", "deactivate akismet", "list"]);
    assert_eq!(fake.status("backwpup"), "active");
    let report = &executed.report;
    assert_eq!(
        result(report, "akismet"),
        (Outcome::Failed, Some(Code::SiteLocked))
    );
    assert_eq!(
        result(report, "backwpup"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    assert_eq!(
        item(report, "akismet").message.as_deref(),
        Some(
            "stopped: the site lock '/tmp/x' is gone, so nothing more was changed on the \
             site"
        )
    );
    assert_eq!(
        item(report, "backwpup").message.as_deref(),
        Some(
            "not attempted: the site lock '/tmp/x' is gone, so nothing more was changed on \
             the site"
        )
    );
    assert_eq!(
        executed.lock_lost.as_deref(),
        Some("the site lock '/tmp/x' is gone")
    );
    assert_eq!(executed.in_flight, None);
    // Lost at once: nothing is sent at all.
    let lock = MemoryLock::new(Some(1));
    let (executed, fake, _) =
        apply_locked(activate(&["akismet"]), &[("akismet", "inactive")], &lock).await;
    assert!(fake.ops().is_empty(), "{:?}", fake.ops());
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
}

#[test]
fn a_lost_lock_blocks_untouched_items_and_fails_started_ones() {
    let ending = lock_lost("x", false);
    assert_eq!(
        (ending.outcome, ending.code),
        (Outcome::Blocked, Code::SiteLocked)
    );
    assert_eq!(lock_lost("x", true).outcome, Outcome::Failed);
}

#[tokio::test]
async fn the_lock_is_kept_between_the_list_and_the_regular_read() {
    // akismet is both a must-use file and a regular plugin: the list
    // shadows it, so each observation reads `REGULAR_PLUGINS` after the
    // list, with a keep between the two reads.
    let rows = [("akismet", "must-use"), ("akismet", "inactive")];
    let probe = probed(None).await;
    let shown = list(&[("akismet", "must-use")]);
    let mut input = SiteInput::new("single", PlanFacts::of(&probe), shown);
    input.requires.insert(slug("akismet"), Vec::new());
    let regular = list_json(&[("akismet".into(), "inactive".into())], true);
    input.regular = Some(
        parse::regular_plugins(&CommandOutput::new(0, regular.as_bytes(), b""))
            .unwrap()
            .value,
    );
    let batch = plan(
        activate(&["akismet"]),
        PlanOptions::default(),
        &hints(),
        &[input],
    )
    .unwrap();
    assert!(batch.is_complete());
    let plan = batch.bind(Vec::new()).unwrap();
    let steps = plan.sites()[0].steps.len();
    // Lost at the keep between the pre-read's two reads (or right before
    // the command): nothing is sent, and no keep follows the loss.
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| state.shadowing = true);
    let session = Session::new(&fake, probe.clone(), Duration::from_secs(60));
    let lock = MemoryLock::new(Some(2));
    let run = |lock| {
        Executor::new(
            &session,
            &plan.sites()[0],
            plan.sources(),
            &crate::progress::NullReporter,
            Retries::NONE,
        )
        .with_heartbeat(lock)
    };
    let executed = run(&lock).execute().await;
    assert_eq!(fake.ops(), ["list", "regular"]);
    assert_eq!(lock.beats(), 2, "no beat after the loss");
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    // Kept: one more beat between the two reads of each observation (the
    // pre-read and each command's re-read).
    let fake = FakeSite::new(&rows, Vec::new());
    fake.with(|state| state.shadowing = true);
    let session = Session::new(&fake, probe, Duration::from_secs(60));
    let lock = MemoryLock::new(None);
    let executed = Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &crate::progress::NullReporter,
        Retries::NONE,
    )
    .with_heartbeat(&lock)
    .execute()
    .await;
    assert!(executed.report.ok(), "{:?}", executed.report);
    let pairs = fake.ops().iter().filter(|op| *op == "regular").count();
    // Lifecycle commands are re-read (a keep before each); the boot check
    // is not.
    let reread = fake
        .ops()
        .iter()
        .filter(|op| !["list", "regular", "boot"].contains(&op.as_str()))
        .count();
    assert_eq!((pairs, reread), (2, 1), "{:?}", fake.ops());
    assert_eq!(lock.beats(), 2 * steps + reread + pairs, "{:?}", fake.ops());
}

/// An ownership `request` on a site with `rows` (`mirror` policy), the
/// ownership scripts answered with `own`, keeping `lock`.
///
/// # Arguments
///
/// * `request` - What to do
/// * `rows` - The plugins
/// * `own` - Replies to the ownership scripts, in order
/// * `lock` - The site lock
async fn own_locked(
    request: OperationRequest,
    rows: &[(&str, &str)],
    own: Vec<Reply>,
    lock: &MemoryLock,
) -> (Executed, FakeSite) {
    let probe = probed(None).await;
    let plan = planned(request, rows, &probe);
    let fake = FakeSite::new(rows, Vec::new());
    fake.with(|s| s.own = own.into());
    let session = Session::new(&fake, probe, Duration::from_secs(60));
    let executed = Executor::new(
        &session,
        &plan.sites()[0],
        plan.sources(),
        &crate::progress::NullReporter,
        Retries::NONE,
    )
    .with_ownership(OwnershipPolicy::Mirror)
    .with_heartbeat(lock)
    .execute()
    .await;
    (executed, fake)
}

#[tokio::test]
async fn ownership_checks_and_repairs_keep_the_lock_before_each_command() {
    let rows = [("akismet", "inactive"), ("backwpup", "inactive")];
    let ladder = || {
        vec![
            check(&["", "/p/a\n1\n", "", "", ""]),
            Reply::Steps(vec![FakeStep::ok("")]),
            check(&["", "", "", "", ""]),
        ]
    };
    let request = || ownership(&["akismet", "backwpup"], true);
    // Beats: the step's start (1), before its command (2), before the
    // check (3), before the chgrp (4), before the re-check (5).
    // Lost before the repair: the check ran, nothing was changed.
    let lock = MemoryLock::new(Some(4));
    let (executed, fake) = own_locked(request(), &rows, ladder(), &lock).await;
    assert_eq!(fake.ops(), ["list", "own check"]);
    assert_eq!(lock.beats(), 4, "no beat after the loss");
    assert_eq!(
        result(&executed.report, "akismet"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    assert_eq!(
        result(&executed.report, "backwpup"),
        (Outcome::Blocked, Some(Code::SiteLocked))
    );
    assert_eq!(executed.in_flight, None);
    // Lost before the re-check: the repair changed the item, so failed.
    let lock = MemoryLock::new(Some(5));
    let (executed, fake) = own_locked(request(), &rows, ladder(), &lock).await;
    assert_eq!(fake.ops(), ["list", "own check", "own chgrp"]);
    let akismet = item(&executed.report, "akismet");
    assert_eq!(
        (akismet.outcome, akismet.code),
        (Outcome::Failed, Some(Code::SiteLocked))
    );
    assert_eq!(akismet.ownership.as_ref().unwrap().repairs.len(), 1);
    assert!(executed.lock_lost.is_some());
    // A lost repair is in flight: nothing more is sent, no keep either.
    let lock = MemoryLock::new(None);
    let replies = vec![
        check(&["", "/p/a\n1\n", "", "", ""]),
        Reply::status(255, "", LOST),
    ];
    let (executed, fake) = own_locked(request(), &rows, replies, &lock).await;
    assert_eq!(fake.ops(), ["list", "own check", "own chgrp"]);
    assert_eq!(lock.beats(), 4);
    assert!(executed.in_flight.is_some(), "{executed:?}");
    assert_eq!(executed.lock_lost, None);
    assert_eq!(
        result(&executed.report, "backwpup"),
        (Outcome::Blocked, Some(Code::OutcomeUnknown))
    );
}

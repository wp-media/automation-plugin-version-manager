//! `SiteManager`'s JS arguments: their TypeScript shapes, and their strict
//! reading into the library's targets, filters and queries.
//!
//! Read as the inventory records are ([`crate::sites_input`]): plain
//! objects only, unknown or non-enumerable keys refused, wrong types
//! refused, `undefined`/`null` meaning "unset", every message naming the
//! call and the field (`` status(): `plugins.slugs[1]` … ``). A refusal
//! rejects the call's promise with `InvalidArg`; nothing is reached. The
//! values' own rules (slugs, projects, variants, versions) are the
//! library's.

use apvm_sites::PluginHints;
use apvm_sites::Targets;
use apvm_sites::ops::list::ListFilter;
use apvm_sites::ops::model::PluginSelection;
use apvm_sites::ops::status::{Expectations, ExpectedState};
use apvm_sites::wp::{PluginStatus, Slug};
use napi::bindgen_prelude::Unknown;
use napi_derive::napi;

use crate::sites_input::{Fields, present};

/// Keys of a targets record (`JsTargets`).
const TARGET_KEYS: &[&str] = &["sites", "groups", "servers", "allSites"];
/// Keys of `listPlugins()`'s filter (`JsListFilter`).
const FILTER_KEYS: &[&str] = &["slugs", "project", "status"];
/// Keys of a plugin selection (`JsPluginSelection`).
const SELECTION_KEYS: &[&str] = &["slugs", "project", "all", "exclude"];
/// Keys of `status()`'s options (`JsStatusOptions`).
const STATUS_KEYS: &[&str] = &["expect", "version", "variant", "ownership"];
/// Keys of `isActive()`'s options (`JsIsActiveOptions`).
const IS_ACTIVE_KEYS: &[&str] = &["network"];

/// The sites a call works on: every site named, every site of each group
/// and server named, or every site. At least one must be given; an id the
/// inventory does not have rejects with `InvalidArg`. A site named twice
/// (or also through a group) is worked on once.
///
/// # TypeScript
///
/// ```typescript
/// await manager.probe({ sites: ['shop'], groups: ['qa'] });
/// await manager.listPlugins({ allSites: true });
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_query`"
)]
pub struct JsTargets {
    /// Site ids.
    pub sites: Option<Vec<String>>,
    /// Group ids: every site of each group.
    pub groups: Option<Vec<String>>,
    /// Server ids: every site on each server.
    pub servers: Option<Vec<String>>,
    /// Every site of the inventory.
    pub all_sites: Option<bool>,
}

/// A WP-CLI plugin status, as `listPlugins()` filters by it (exact:
/// `active` does not keep `active-network`).
#[napi(string_enum = "kebab-case")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsPluginStatus {
    /// Active on the site.
    Active,
    /// Network-activated (multisite).
    ActiveNetwork,
    /// Installed, not active.
    Inactive,
    /// A must-use plugin.
    MustUse,
    /// A drop-in.
    Dropin,
}

impl JsPluginStatus {
    /// Every member, in declaration order.
    const ALL: [Self; 5] = [
        Self::Active,
        Self::ActiveNetwork,
        Self::Inactive,
        Self::MustUse,
        Self::Dropin,
    ];

    /// Its value (`active-network`).
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::ActiveNetwork => "active-network",
            Self::Inactive => "inactive",
            Self::MustUse => "must-use",
            Self::Dropin => "dropin",
        }
    }
}

/// Which plugins `listPlugins()` shows on each site. Omitted or empty:
/// every plugin WP-CLI lists (must-use plugins and drop-ins included).
/// `slugs` and `project` add up.
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_query`"
)]
pub struct JsListFilter {
    /// Only these plugins (WP-CLI slugs; a must-use plugin or drop-in that
    /// may hide one is shown too).
    pub slugs: Option<Vec<String>>,
    /// Only the plugins of this apvm project (`backwpup`: `backwpup` and
    /// `backwpup-pro`).
    pub project: Option<String>,
    /// Only plugins with exactly this status.
    pub status: Option<JsPluginStatus>,
}

/// The state `status()` asserts (plan §6.15).
#[napi(string_enum = "kebab-case")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsExpectedState {
    /// Installed, whatever its status.
    Installed,
    /// Not installed.
    Absent,
    /// Active, or network-active.
    Active,
    /// Network-active (multisite).
    ActiveNetwork,
    /// Installed, not active.
    Inactive,
}

impl JsExpectedState {
    /// Every member, in declaration order.
    const ALL: [Self; 5] = [
        Self::Installed,
        Self::Absent,
        Self::Active,
        Self::ActiveNetwork,
        Self::Inactive,
    ];

    /// The library's state.
    fn state(self) -> ExpectedState {
        match self {
            Self::Installed => ExpectedState::Installed,
            Self::Absent => ExpectedState::Absent,
            Self::Active => ExpectedState::Active,
            Self::ActiveNetwork => ExpectedState::ActiveNetwork,
            Self::Inactive => ExpectedState::Inactive,
        }
    }
}

/// Which plugins `status()` checks on each site: exactly one of `slugs`,
/// `project` or `all: true` (`exclude` only with `all`).
///
/// # TypeScript
///
/// ```typescript
/// { slugs: ['backwpup-pro'] }
/// { project: 'backwpup' }          // every slug of the project, absent ones included
/// { all: true, exclude: ['akismet'] } // every regular plugin installed
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_query`"
)]
pub struct JsPluginSelection {
    /// These WP-CLI slugs, in order.
    pub slugs: Option<Vec<String>>,
    /// Every slug of this apvm project.
    pub project: Option<String>,
    /// Every regular plugin installed on each site.
    pub all: Option<bool>,
    /// With `all`: the slugs left out.
    pub exclude: Option<Vec<String>>,
}

/// What `status()` asserts; omitted: nothing (a plain query, whose rows
/// are only told).
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_query`"
)]
pub struct JsStatusOptions {
    /// This state.
    pub expect: Option<JsExpectedState>,
    /// This exact version (the `Version` header).
    pub version: Option<String>,
    /// This variant (`pro-en`); an unknown one (`pro-?`) cannot be
    /// checked: the row is `undetermined`.
    pub variant: Option<String>,
    /// Also check each installed regular plugin's files: owner, group and
    /// group bits (as `apvm wp status --ownership`, plan §6.8; report only,
    /// nothing is repaired). A mismatch is `not_met`; a check that cannot
    /// run (the site's ownership policy is `off`, a must-use plugin, a
    /// failed listing) is `undetermined`. Default `false`.
    pub ownership: Option<bool>,
}

/// `isActive()`'s options.
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_query`"
)]
pub struct JsIsActiveOptions {
    /// Network-active only (multisite). Default `false`: active or
    /// network-active.
    pub network: Option<bool>,
}

/// Read a targets record.
///
/// # Arguments
///
/// * `value` - The argument
/// * `what` - The call, for messages (`probe()`)
///
/// # Errors
///
/// A message for a missing or non-record argument, an unknown key or a
/// wrong type. (Naming no site is the library's refusal.)
pub fn read_targets(value: Option<Unknown<'_>>, what: &str) -> Result<Targets, String> {
    let value = present(value)?.ok_or_else(|| format!("{what}: `targets` is required"))?;
    let fields = Fields::read(value, what, "targets.", TARGET_KEYS)?;
    Ok(Targets::new()
        .with_sites(fields.string_list("sites")?.unwrap_or_default())
        .with_groups(fields.string_list("groups")?.unwrap_or_default())
        .with_servers(fields.string_list("servers")?.unwrap_or_default())
        .with_all_sites(fields.bool("allSites")?.unwrap_or(false)))
}

/// Read `listPlugins()`'s filter.
///
/// # Arguments
///
/// * `value` - The argument (absent, `undefined`, `null`: every plugin)
/// * `hints` - What apvm knows about its projects
///
/// # Errors
///
/// A message for a non-record, an unknown key, a wrong type, a refused
/// slug, an unknown project or status.
pub fn read_list_filter(
    value: Option<Unknown<'_>>,
    hints: &PluginHints,
) -> Result<ListFilter, String> {
    const WHAT: &str = "listPlugins()";
    let Some(value) = present(value)? else {
        return Ok(ListFilter::new());
    };
    let fields = Fields::read(value, WHAT, "filter.", FILTER_KEYS)?;
    let slugs = fields.string_list("slugs")?.unwrap_or_default();
    let mut filter = ListFilter::new().with_slugs(slugs_of(&slugs, WHAT, "filter.slugs")?);
    if let Some(project) = fields.string("project")? {
        filter = filter
            .with_project(hints, &project)
            .map_err(|error| format!("{WHAT}: `filter.project`: {error}"))?;
    }
    if let Some(status) = fields.string("status")? {
        filter = filter.with_status(plugin_status(&status, WHAT, "filter.status")?);
    }
    Ok(filter)
}

/// Read a method's plugin selection (`status()`, the lifecycle methods).
///
/// # Arguments
///
/// * `value` - The argument
/// * `what` - The call, for messages (`status()`)
///
/// # Errors
///
/// A message for a missing or non-record argument, an unknown key, a wrong
/// type, a refused slug, or not exactly one of `slugs`, `project`, `all`
/// (`exclude` without `all`).
pub fn read_selection(value: Option<Unknown<'_>>, what: &str) -> Result<PluginSelection, String> {
    let value = present(value)?.ok_or_else(|| format!("{what}: `plugins` is required"))?;
    let fields = Fields::read(value, what, "plugins.", SELECTION_KEYS)?;
    let slugs = fields.string_list("slugs")?;
    let project = fields.string("project")?;
    let all = fields.bool("all")?.unwrap_or(false);
    let exclude = fields.string_list("exclude")?;
    selection(slugs, project, all, exclude, what)
}

/// The selection the fields name (pure).
///
/// # Arguments
///
/// * `slugs`, `project`, `all`, `exclude` - The fields read
/// * `what` - The call, for messages
///
/// # Errors
///
/// A message for not exactly one of `slugs`, `project`, `all`, `exclude`
/// without `all`, or a refused slug.
pub fn selection(
    slugs: Option<Vec<String>>,
    project: Option<String>,
    all: bool,
    exclude: Option<Vec<String>>,
    what: &str,
) -> Result<PluginSelection, String> {
    let named = usize::from(slugs.is_some()) + usize::from(project.is_some()) + usize::from(all);
    if named != 1 {
        return Err(format!(
            "{what}: `plugins` must have exactly one of `slugs`, `project` or `all: true`"
        ));
    }
    if exclude.is_some() && !all {
        return Err(format!("{what}: `plugins.exclude` needs `all: true`"));
    }
    if all {
        let exclude = slugs_of(&exclude.unwrap_or_default(), what, "plugins.exclude")?;
        return Ok(PluginSelection::All { exclude });
    }
    match project {
        Some(project) => Ok(PluginSelection::Project(project)),
        None => Ok(PluginSelection::Slugs(slugs_of(
            &slugs.unwrap_or_default(),
            what,
            "plugins.slugs",
        )?)),
    }
}

/// Read `status()`'s options.
///
/// # Arguments
///
/// * `value` - The argument (absent, `undefined`, `null`: nothing asserted)
///
/// # Errors
///
/// A message for a non-record, an unknown key, a wrong type or an unknown
/// `expect`. (The version's and variant's own rules are the library's.)
pub fn read_status_options(value: Option<Unknown<'_>>) -> Result<Expectations, String> {
    const WHAT: &str = "status()";
    let Some(value) = present(value)? else {
        return Ok(Expectations::new());
    };
    let fields = Fields::read(value, WHAT, "options.", STATUS_KEYS)?;
    let mut expectations = Expectations::new();
    if let Some(expect) = fields.string("expect")? {
        expectations = expectations.with_state(expected_state(&expect)?);
    }
    if let Some(version) = fields.string("version")? {
        expectations = expectations.with_version(version);
    }
    if let Some(variant) = fields.string("variant")? {
        expectations = expectations.with_variant(variant);
    }
    if let Some(ownership) = fields.bool("ownership")? {
        expectations = expectations.with_ownership(ownership);
    }
    Ok(expectations)
}

/// Read `isActive()`'s options: whether network-active is required.
///
/// # Errors
///
/// A message for a non-record, an unknown key or a wrong type.
pub fn read_is_active_options(value: Option<Unknown<'_>>) -> Result<bool, String> {
    let Some(value) = present(value)? else {
        return Ok(false);
    };
    let fields = Fields::read(value, "isActive()", "options.", IS_ACTIVE_KEYS)?;
    Ok(fields.bool("network")?.unwrap_or(false))
}

/// `typed` as slugs, every refused one named with its index.
///
/// # Arguments
///
/// * `typed` - The slugs as given
/// * `what` - The call, for messages
/// * `label` - The field, for messages (`plugins.slugs`)
///
/// # Errors
///
/// One message listing every refused slug.
pub fn slugs_of(typed: &[String], what: &str, label: &str) -> Result<Vec<Slug>, String> {
    let mut slugs = Vec::with_capacity(typed.len());
    let mut refused = Vec::new();
    for (index, text) in typed.iter().enumerate() {
        match Slug::new(text) {
            Ok(slug) => slugs.push(slug),
            Err(error) => {
                let reasons: Vec<&str> = error
                    .problems()
                    .iter()
                    .map(|p| p.message.as_str())
                    .collect();
                refused.push(format!("`{label}[{index}]` {}", reasons.join("; ")));
            }
        }
    }
    if refused.is_empty() {
        Ok(slugs)
    } else {
        Err(format!("{what}: {}", refused.join(", ")))
    }
}

/// `text` as a status `listPlugins()` filters by.
///
/// # Errors
///
/// A message naming the allowed values.
fn plugin_status(text: &str, what: &str, label: &str) -> Result<PluginStatus, String> {
    JsPluginStatus::ALL
        .iter()
        .find(|status| status.as_str() == text)
        .map(|status| PluginStatus::parse(status.as_str()))
        .ok_or_else(|| {
            let allowed: Vec<&str> = JsPluginStatus::ALL.iter().map(|s| s.as_str()).collect();
            one_of(what, label, &allowed, text)
        })
}

/// `text` as an expected state.
///
/// # Errors
///
/// A message naming the allowed values.
fn expected_state(text: &str) -> Result<ExpectedState, String> {
    JsExpectedState::ALL
        .iter()
        .find(|state| state.state().as_str() == text)
        .map(|state| state.state())
        .ok_or_else(|| {
            let allowed: Vec<&str> = JsExpectedState::ALL
                .iter()
                .map(|s| s.state().as_str())
                .collect();
            one_of("status()", "options.expect", &allowed, text)
        })
}

/// The message for a string outside `allowed`, `got` cut and escaped
/// ([`apvm_sites::printable_clipped`]).
///
/// # Arguments
///
/// * `what`, `label` - The call and the field
/// * `allowed` - The values allowed
/// * `got` - The value given
pub(crate) fn one_of(what: &str, label: &str, allowed: &[&str], got: &str) -> String {
    let allowed: Vec<String> = allowed.iter().map(|value| format!("'{value}'")).collect();
    format!(
        "{what}: `{label}` must be one of {}, got '{}'",
        allowed.join(", "),
        apvm_sites::printable_clipped(got)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Owned strings.
    fn owned(texts: &[&str]) -> Option<Vec<String>> {
        Some(texts.iter().map(|t| (*t).to_string()).collect())
    }

    #[test]
    fn a_selection_names_exactly_one_kind_of_plugins() {
        assert_eq!(
            selection(owned(&["akismet"]), None, false, None, "status()"),
            Ok(PluginSelection::Slugs(vec![Slug::new("akismet").unwrap()]))
        );
        assert_eq!(
            selection(None, Some("backwpup".into()), false, None, "status()"),
            Ok(PluginSelection::Project("backwpup".into()))
        );
        assert_eq!(
            selection(None, None, true, owned(&["hello"]), "status()"),
            Ok(PluginSelection::All {
                exclude: vec![Slug::new("hello").unwrap()]
            })
        );
        let exactly_one =
            "status(): `plugins` must have exactly one of `slugs`, `project` or `all: true`";
        for (slugs, project, all) in [
            (None, None, false),
            (owned(&["a"]), Some("p".to_string()), false),
            (owned(&["a"]), None, true),
            (None, Some("p".to_string()), true),
        ] {
            assert_eq!(
                selection(slugs, project, all, None, "status()"),
                Err(exactly_one.to_string())
            );
        }
        assert_eq!(
            selection(owned(&["a"]), None, false, owned(&[]), "reset()"),
            Err("reset(): `plugins.exclude` needs `all: true`".to_string())
        );
    }

    #[test]
    fn refused_slugs_are_named_with_their_index() {
        let error = slugs_of(&["ok".into(), "Bad Slug".into(), "".into()], "x()", "s").unwrap_err();
        assert!(error.starts_with("x(): `s[1]` "), "{error}");
        assert!(error.contains(", `s[2]` "), "{error}");
        assert!(!error.contains("s[0]"), "{error}");
        assert_eq!(slugs_of(&[], "x()", "s"), Ok(Vec::new()));
    }

    #[test]
    fn statuses_and_states_are_read_exactly() {
        assert_eq!(
            plugin_status("active-network", "x()", "s"),
            Ok(PluginStatus::ActiveNetwork)
        );
        assert_eq!(
            plugin_status("dropin", "x()", "s"),
            Ok(PluginStatus::Dropin)
        );
        assert_eq!(
            plugin_status("Active", "x()", "s"),
            Err(
                "x(): `s` must be one of 'active', 'active-network', 'inactive', 'must-use', \
                 'dropin', got 'Active'"
                    .to_string()
            )
        );
        for state in JsExpectedState::ALL {
            assert_eq!(expected_state(state.state().as_str()), Ok(state.state()));
        }
        let refused = expected_state("on\u{1b}").unwrap_err();
        assert!(refused.contains("'installed', 'absent'"), "{refused}");
        assert!(refused.ends_with(r"got 'on\u{1b}'"), "{refused}");
        let refused = expected_state(&"x".repeat(5_000)).unwrap_err();
        let cut = format!("got '{}…'", "x".repeat(apvm_sites::MAX_PRINTED_CHARS));
        assert!(refused.ends_with(&cut), "{refused}");
    }
}

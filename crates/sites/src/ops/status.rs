//! `status`: is a plugin installed or active, which version and variant
//! (plan §5.3 `wp status`, `wp is-installed`, `wp is-active`, §6.15, P5.3).
//! Read-only: no lock, no confirmation, retried on connection failures
//! ([`Retries::READS`]).
//!
//! Per site, in one [`Session`](crate::Session) (the same read as [`list`](super::list)):
//!
//! 1. the probe and `wp plugin list`;
//! 2. the requested plugins, expanded per site (`--project`, `--all`, as
//!    the planner does), **absent ones included**; a plugin a must-use
//!    plugin or drop-in may hide is resolved by a `REGULAR_PLUGINS` read,
//!    never guessed;
//! 3. the markers of the shown plugins whose variants need them;
//! 4. with [`Expectations::ownership`] (`--ownership`), each installed
//!    regular plugin's ownership check (plan §6.8; report only, as the
//!    identity, never a repair; not run when the site's policy is `off`);
//! 5. each row checked against the [`Expectations`] ([`Expectations::evaluate`]
//!    then [`Check::with_ownership`], pure).
//!
//! Every row is met, not met or undetermined ([`Check`]); the whole query's
//! [`Verdict`] is not met if any row is, else undetermined if any row is or
//! any site could not be read, else met (exit 1 > 3 > 0, plan §5.5). An
//! unreachable site is never reported as "not installed".

use std::num::NonZeroUsize;
use std::sync::Arc;

use super::events::SiteCommands;
use super::list::{ListWarning, ListedPlugin, SiteRead, list_warnings, read_site, report_warnings};
use super::model::{PlanFacts, PlanWarning, PluginSelection, SiteInput, SiteVariant, Undetermined};
use super::ownership::run::{OwnEnd, OwnRequest, Ownership};
use super::ownership::{Allowed, OwnershipReport, entry_of};
use super::plan::{AllPick, Observation, observe, pick_for_all, select};
use super::runner::{Retries, Runner, SiteRun};
use crate::error::{Code, Error, Result};
use crate::hints::PluginHints;
use crate::inventory::{ResolvedServer, ResolvedSite, TargetWarning};
use crate::problem::{Problem, quoted, quoted_clipped};
use crate::progress::{SiteEvent, SiteReporter};
use crate::remote::Transport;
use crate::session::Read;
use crate::wp::{PluginList, PluginRow, PluginStatus, Slug};

#[cfg(test)]
mod tests;

/// The longest `--version` accepted (a version header is short; this only
/// keeps nonsense out of messages).
const MAX_VERSION_LEN: usize = 64;

// ─────────────────────────────────────────────────────────────────────────────
// Expectations (pure)
// ─────────────────────────────────────────────────────────────────────────────

/// The state a status query expects (`--expect`, plan §6.15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExpectedState {
    /// Any status but absent.
    Installed,
    /// Not installed.
    Absent,
    /// `active` or `active-network`.
    Active,
    /// `active-network` only.
    ActiveNetwork,
    /// `inactive` only.
    Inactive,
}

impl ExpectedState {
    /// The name as typed (`active-network`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Absent => "absent",
            Self::Active => "active",
            Self::ActiveNetwork => "active-network",
            Self::Inactive => "inactive",
        }
    }

    /// Whether `status` (`None`: absent) meets this state (plan §6.15
    /// table).
    ///
    /// # Arguments
    ///
    /// * `status` - The observed status, `None` when absent
    pub fn is_met_by(self, status: Option<&PluginStatus>) -> bool {
        let Some(status) = status else {
            return self == Self::Absent;
        };
        match self {
            Self::Installed => true,
            Self::Absent => false,
            Self::Active => matches!(status, PluginStatus::Active | PluginStatus::ActiveNetwork),
            Self::ActiveNetwork => *status == PluginStatus::ActiveNetwork,
            Self::Inactive => *status == PluginStatus::Inactive,
        }
    }
}

impl std::fmt::Display for ExpectedState {
    /// The name as typed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a status query asserts (`--expect`, `--version`, `--variant`).
/// Empty: a plain query, whose determined rows are all met.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Expectations {
    /// The expected state.
    pub state: Option<ExpectedState>,
    /// The exact `Version` header expected.
    pub version: Option<String>,
    /// The variant expected (`pro-en`).
    pub variant: Option<String>,
    /// Every installed plugin's files must have the expected owner, group
    /// and group bits (`--ownership`, plan §6.8).
    pub ownership: bool,
}

impl Expectations {
    /// No expectation (a plain query).
    pub fn new() -> Self {
        Self::default()
    }

    /// The same, expecting `state`.
    ///
    /// # Arguments
    ///
    /// * `state` - The state
    pub fn with_state(mut self, state: ExpectedState) -> Self {
        self.state = Some(state);
        self
    }

    /// The same, expecting the exact version `version`.
    ///
    /// # Arguments
    ///
    /// * `version` - The `Version` header expected
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    /// The same, expecting the variant `variant`.
    ///
    /// # Arguments
    ///
    /// * `variant` - The variant's name (`pro-en`)
    pub fn with_variant(mut self, variant: impl Into<String>) -> Self {
        self.variant = Some(variant.into());
        self
    }

    /// The same, checking (`true`) or not each installed plugin's
    /// ownership.
    ///
    /// # Arguments
    ///
    /// * `ownership` - Whether to check it
    pub fn with_ownership(mut self, ownership: bool) -> Self {
        self.ownership = ownership;
        self
    }

    /// Whether anything is asserted.
    pub fn is_assertion(&self) -> bool {
        self.state.is_some() || self.expects_installed_details()
    }

    /// Whether anything is expected of the plugin's files or headers (a
    /// version, a variant, its ownership): an absent plugin cannot meet
    /// it.
    fn expects_installed_details(&self) -> bool {
        self.version.is_some() || self.variant.is_some() || self.ownership
    }

    /// Check these expectations before any site is reached.
    ///
    /// # Arguments
    ///
    /// * `hints` - What apvm knows about its plugins (the variant names)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] (subject `status expectations`) at
    /// `version` (empty, longer than 64 bytes, or with a control
    /// character), `variant` (no apvm project declares it; the known ones
    /// are named) or `expect` (`absent` with a version, a variant or
    /// `ownership`).
    pub fn check(&self, hints: &PluginHints) -> Result<()> {
        let mut problems = Vec::new();
        if let Some(version) = &self.version
            && let Some(problem) = version_problem(version)
        {
            problems.push(Problem::new("version", problem));
        }
        if let Some(variant) = &self.variant
            && !variant_names(hints).contains(&variant.as_str())
        {
            problems.push(Problem::new("variant", unknown_variant(hints, variant)));
        }
        let absent = self.state == Some(ExpectedState::Absent);
        if absent && (self.version.is_some() || self.variant.is_some()) {
            problems.push(Problem::new(
                "expect",
                "an absent plugin has no version or variant to expect",
            ));
        }
        if absent && self.ownership {
            problems.push(Problem::new(
                "expect",
                "an absent plugin has no files whose ownership to check",
            ));
        }
        if problems.is_empty() {
            return Ok(());
        }
        Err(Error::InvalidInput {
            subject: "status expectations".into(),
            problems,
        })
    }

    /// Check `observed` against these expectations: not met when any
    /// expectation is definitively not met, else undetermined when the
    /// plugin or its variant cannot be told, else met (plan §6.15).
    ///
    /// # Arguments
    ///
    /// * `observed` - What the site shows for the plugin
    pub fn evaluate(&self, observed: &Observed) -> Check {
        match observed {
            Observed::Undetermined(why) => Check::Undetermined(Unknown::Plugin(why.clone())),
            Observed::Absent => self.evaluate_absent(),
            Observed::Installed(plugin) => self.evaluate_installed(plugin),
        }
    }

    /// [`Expectations::evaluate`] for an absent plugin: its state, or
    /// "not installed" when a version, a variant or its ownership was
    /// expected.
    fn evaluate_absent(&self) -> Check {
        if let Some(state) = self.state
            && !state.is_met_by(None)
        {
            return Check::NotMet(vec![Mismatch::State {
                expected: state,
                found: None,
            }]);
        }
        if self.expects_installed_details() {
            return Check::NotMet(vec![Mismatch::NotInstalled]);
        }
        Check::Met
    }

    /// [`Expectations::evaluate`] for an installed plugin: its state,
    /// version and variant, every mismatch listed.
    ///
    /// # Arguments
    ///
    /// * `plugin` - The plugin, as listed
    fn evaluate_installed(&self, plugin: &ListedPlugin) -> Check {
        let mut mismatches = Vec::new();
        if let Some(state) = self.state
            && !state.is_met_by(Some(&plugin.status))
        {
            mismatches.push(Mismatch::State {
                expected: state,
                found: Some(plugin.status.clone()),
            });
        }
        if let Some(version) = &self.version
            && plugin.version.as_ref() != Some(version)
        {
            mismatches.push(Mismatch::Version {
                expected: version.clone(),
                found: plugin.version.clone(),
            });
        }
        let unknown = self.variant.as_ref().and_then(|variant| {
            let (mismatch, unknown) = variant_check(variant, plugin);
            mismatches.extend(mismatch);
            unknown
        });
        match (mismatches.is_empty(), unknown) {
            (false, _) => Check::NotMet(mismatches),
            (true, Some(unknown)) => Check::Undetermined(unknown),
            (true, None) => Check::Met,
        }
    }
}

/// `plugin`'s variant against `expected`: a mismatch (another variant, or
/// none at all), or unknown (`pro-?`), or neither when it matches.
///
/// # Arguments
///
/// * `expected` - The variant expected
/// * `plugin` - The plugin, as listed
fn variant_check(expected: &str, plugin: &ListedPlugin) -> (Option<Mismatch>, Option<Unknown>) {
    let mismatch = |found: Option<String>| Mismatch::Variant {
        expected: expected.to_string(),
        found,
    };
    match &plugin.variant {
        None => (Some(mismatch(None)), None),
        Some(variant) => match &variant.detected {
            SiteVariant::Known(name) if name == expected => (None, None),
            SiteVariant::Known(name) => (Some(mismatch(Some(name.clone()))), None),
            SiteVariant::Unknown => (
                None,
                Some(Unknown::Variant {
                    label: variant.label.clone(),
                }),
            ),
        },
    }
}

/// Why `version` cannot be expected, if it cannot.
///
/// # Arguments
///
/// * `version` - The version typed
fn version_problem(version: &str) -> Option<String> {
    if version.is_empty() {
        return Some("must not be empty".into());
    }
    if version.len() > MAX_VERSION_LEN {
        return Some(format!("must be at most {MAX_VERSION_LEN} bytes"));
    }
    version
        .chars()
        .any(char::is_control)
        .then(|| format!("{} holds a control character", quoted(version)))
}

/// Every variant name `hints` declares, in order, without repeats.
///
/// # Arguments
///
/// * `hints` - What apvm knows about its plugins
fn variant_names(hints: &PluginHints) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    let all = hints
        .projects()
        .iter()
        .flat_map(|project| &project.plugins)
        .flat_map(|plugin| &plugin.variants);
    for variant in all {
        if !names.contains(&variant.name.as_str()) {
            names.push(&variant.name);
        }
    }
    names
}

/// The message of a variant no project declares, naming the known ones.
///
/// # Arguments
///
/// * `hints` - What apvm knows about its plugins
/// * `variant` - The name typed
fn unknown_variant(hints: &PluginHints, variant: &str) -> String {
    let known = variant_names(hints);
    let known = if known.is_empty() {
        "none".to_string()
    } else {
        known.join(", ")
    };
    format!(
        "unknown variant {} (known: {known})",
        quoted_clipped(variant)
    )
}

/// What a site shows for a requested plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    /// Not installed (a fact: the whole list was read).
    Absent,
    /// Installed: the row as listed (a must-use plugin or drop-in named by
    /// the slug included).
    Installed(ListedPlugin),
    /// What the site reports cannot tell (plan §9: never "absent").
    Undetermined(Undetermined),
}

impl Observed {
    /// The observed status: `None` when absent or undetermined.
    pub fn status(&self) -> Option<&PluginStatus> {
        match self {
            Self::Installed(plugin) => Some(&plugin.status),
            _ => None,
        }
    }
}

/// One way a row does not meet its expectations.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mismatch {
    /// Another state.
    State {
        /// The state expected.
        expected: ExpectedState,
        /// The status found (`None`: absent).
        found: Option<PluginStatus>,
    },
    /// Another version (exact comparison).
    Version {
        /// The version expected.
        expected: String,
        /// The version found (`None`: no `Version` header).
        found: Option<String>,
    },
    /// Another variant, or a plugin without variants.
    Variant {
        /// The variant expected.
        expected: String,
        /// The variant found (`None`: the plugin has no variants).
        found: Option<String>,
    },
    /// A version, a variant or its ownership was expected of a plugin
    /// that is not installed.
    NotInstalled,
    /// Its files do not have the expected ownership: what mismatches
    /// ([`OwnershipReport::mismatches`], joined with `; `).
    Ownership(String),
}

impl std::fmt::Display for Mismatch {
    /// The mismatch in words; the site's text quoted and escaped.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::State { expected, found } => {
                let found = found.as_ref().map_or("absent", PluginStatus::as_str);
                write!(f, "expected {expected}, found {}", quoted(found))
            }
            Self::Version { expected, found } => write!(
                f,
                "expected version {}, found {}",
                quoted(expected),
                found.as_deref().map_or_else(|| "none".into(), quoted)
            ),
            Self::Variant {
                expected,
                found: Some(found),
            } => write!(
                f,
                "expected variant {}, found {}",
                quoted(expected),
                quoted(found)
            ),
            Self::Variant {
                expected,
                found: None,
            } => write!(
                f,
                "expected variant {}, but it has no variants",
                quoted(expected)
            ),
            Self::NotInstalled => f.write_str("not installed"),
            Self::Ownership(mismatches) => write!(f, "ownership: {mismatches}"),
        }
    }
}

/// Why a row cannot be checked.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unknown {
    /// The site cannot tell which plugin the slug names, or its status.
    Plugin(Undetermined),
    /// The plugin's variant is unknown (its markers could not tell).
    Variant {
        /// How it is shown (`pro-?`).
        label: String,
    },
    /// Its ownership could not be checked: why.
    Ownership(String),
}

impl std::fmt::Display for Unknown {
    /// Why, in words.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plugin(why) => write!(f, "{why}"),
            Self::Variant { label } => write!(f, "the variant is unknown ({})", quoted(label)),
            Self::Ownership(why) => write!(f, "ownership not checked: {why}"),
        }
    }
}

/// A row's check (plan §6.15 "Per row").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Every expectation is met (or none was given and the row was told).
    Met,
    /// At least one expectation is definitively not met: each, in order
    /// (state, version, variant).
    NotMet(Vec<Mismatch>),
    /// Nothing is definitively not met, but the row cannot be checked.
    Undetermined(Unknown),
}

impl Check {
    /// This check with the row's ownership check added (`None`: not
    /// asked, or the plugin is not installed): a mismatch makes it not met
    /// (listed after the others); a check that could not tell makes a met
    /// row undetermined.
    ///
    /// # Arguments
    ///
    /// * `ownership` - The row's ownership check
    pub fn with_ownership(self, ownership: Option<&RowOwnership>) -> Self {
        let Some(ownership) = ownership else {
            return self;
        };
        match (self, ownership.verdict()) {
            (check, OwnershipVerdict::Owned) => check,
            (Self::NotMet(mut mismatches), OwnershipVerdict::Mismatched(text)) => {
                mismatches.push(Mismatch::Ownership(text));
                Self::NotMet(mismatches)
            }
            (_, OwnershipVerdict::Mismatched(text)) => {
                Self::NotMet(vec![Mismatch::Ownership(text)])
            }
            (Self::Met, OwnershipVerdict::Unknown(why)) => {
                Self::Undetermined(Unknown::Ownership(why))
            }
            (check, OwnershipVerdict::Unknown(_)) => check,
        }
    }

    /// The row's verdict.
    pub fn verdict(&self) -> Verdict {
        match self {
            Self::Met => Verdict::Met,
            Self::NotMet(_) => Verdict::NotMet,
            Self::Undetermined(_) => Verdict::Undetermined,
        }
    }

    /// The stable code of a row that is not met (`expectation_not_met`)
    /// or undetermined (`undetermined`); none when met.
    pub fn code(&self) -> Option<Code> {
        match self {
            Self::Met => None,
            Self::NotMet(_) => Some(Code::ExpectationNotMet),
            Self::Undetermined(_) => Some(Code::Undetermined),
        }
    }
}

impl std::fmt::Display for Check {
    /// `met`, the mismatches joined with `; `, or why it is undetermined.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Met => f.write_str("met"),
            Self::NotMet(mismatches) => {
                let texts: Vec<String> = mismatches.iter().map(ToString::to_string).collect();
                f.write_str(&texts.join("; "))
            }
            Self::Undetermined(why) => write!(f, "{why}"),
        }
    }
}

/// A query's (or a row's) outcome, ordered by precedence: the worst of
/// several is their [`Ord::max`] (plan §5.5: exit 1 > 3 > 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    /// Every expectation met (exit 0).
    Met,
    /// Something could not be checked, and nothing was definitively not
    /// met (exit 3).
    Undetermined,
    /// An expectation is definitively not met (exit 1).
    NotMet,
}

impl Verdict {
    /// The worst of `verdicts` (met when there are none).
    ///
    /// # Arguments
    ///
    /// * `verdicts` - The verdicts
    pub fn worst(verdicts: impl IntoIterator<Item = Verdict>) -> Verdict {
        verdicts.into_iter().max().unwrap_or(Verdict::Met)
    }

    /// The process exit code (plan §5.5): 0 met, 1 not met, 3
    /// undetermined.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Met => 0,
            Self::NotMet => 1,
            Self::Undetermined => 3,
        }
    }

    /// The name used in reports (`met`, `not_met`, `undetermined`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Met => "met",
            Self::NotMet => "not_met",
            Self::Undetermined => "undetermined",
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Rows and reports
// ─────────────────────────────────────────────────────────────────────────────

/// One requested plugin on one site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusRow {
    /// The slug requested (or expanded from `--project`/`--all`).
    pub plugin: Slug,
    /// What the site shows for it.
    pub observed: Observed,
    /// Its check against the expectations (its ownership included).
    pub check: Check,
    /// Its ownership check (`--ownership`; `None` when not asked or not
    /// installed).
    pub ownership: Option<RowOwnership>,
}

/// A row's ownership check (`--ownership`, plan §6.8): report only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowOwnership {
    /// Checked: the findings and, when mismatched, an administrator's
    /// commands (safe only under
    /// [`PRECAUTION`](super::ownership::PRECAUTION)).
    Checked(Box<OwnershipReport>),
    /// Not checked: why (the site's policy is `off`, a must-use plugin or
    /// drop-in, a check that could not be read).
    NotChecked(String),
}

/// What a [`RowOwnership`] means for its row.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnershipVerdict {
    /// Every entry has the expected ownership.
    Owned,
    /// Some entry definitively does not: the mismatches.
    Mismatched(String),
    /// It cannot be told: why.
    Unknown(String),
}

impl RowOwnership {
    /// Mismatched when a listing found entries; else unknown when a
    /// listing failed or could not run (busybox `find`), or nothing was
    /// checked; else owned. `o+w` entries are reported, never a mismatch.
    fn verdict(&self) -> OwnershipVerdict {
        let report = match self {
            Self::NotChecked(why) => return OwnershipVerdict::Unknown(why.clone()),
            Self::Checked(report) => report,
        };
        let findings = &report.findings;
        let listings = [
            Some(&findings.owner),
            Some(&findings.group),
            findings.dirs.as_ref(),
            findings.files.as_ref(),
        ];
        if listings.iter().flatten().any(|listing| listing.count > 0) {
            return OwnershipVerdict::Mismatched(report.mismatches().join("; "));
        }
        if findings.is_clean() {
            return OwnershipVerdict::Owned;
        }
        let mut why = report.mismatches().join("; ");
        if findings.unsupported() {
            why.push_str(
                "; this server's find has no -uid/-gid (busybox?): install GNU findutils and \
                 coreutils",
            );
        }
        OwnershipVerdict::Unknown(why)
    }
}

/// A plugin `--all` cannot select, under an assertion: it is shown as an
/// undetermined row (no slug), so an assertion over `--all` is never met
/// by leaving a plugin out (plan §6.15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unselected {
    /// Its main file (raw text from the site); `None` when WP-CLI could not
    /// print it.
    pub file: Option<String>,
    /// Its status as listed (raw for an unknown one).
    pub status: PluginStatus,
    /// Why `--all` cannot select it.
    pub why: Unselectable,
}

impl Unselected {
    /// Always [`Verdict::Undetermined`]: whether it meets the expectations
    /// cannot be told.
    pub fn verdict(&self) -> Verdict {
        Verdict::Undetermined
    }
}

impl std::fmt::Display for Unselected {
    /// Why it cannot be checked, its file quoted and escaped.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let file = self.file.as_deref().map(quoted);
        match (&self.why, file) {
            (Unselectable::Unreadable, _) | (_, None) => {
                f.write_str("a plugin whose file name is not valid UTF-8; --all cannot check it")
            }
            (Unselectable::UnknownStatus, Some(file)) => write!(
                f,
                "{file} has a status apvm does not know ({}); --all cannot check it",
                quoted(self.status.as_str())
            ),
            (Unselectable::Unnameable, Some(file)) => write!(
                f,
                "{file} cannot be named in a WP-CLI command; --all cannot check it"
            ),
        }
    }
}

/// Why `--all` cannot select a plugin it would otherwise include.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unselectable {
    /// A status this build does not know.
    UnknownStatus,
    /// A regular plugin apvm cannot name in a WP-CLI command.
    Unnameable,
    /// A plugin whose name or file WP-CLI could not print (not valid
    /// UTF-8).
    Unreadable,
}

/// One site's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteStatus {
    /// One row per requested plugin, absent ones included, in the order
    /// requested (`--all`: WP-CLI's order).
    pub rows: Vec<StatusRow>,
    /// `--all` under an assertion: the plugins it cannot select, each
    /// undetermined (empty otherwise: a plain query warns instead).
    pub unselected: Vec<Unselected>,
    /// What is worth telling about the site's plugins.
    pub warnings: Vec<StatusWarning>,
}

impl SiteStatus {
    /// The worst of the rows' verdicts, any [`Unselected`] undetermined
    /// (met without rows).
    pub fn verdict(&self) -> Verdict {
        let rows = self.rows.iter().map(|row| row.check.verdict());
        Verdict::worst(rows.chain(self.unselected.iter().map(Unselected::verdict)))
    }
}

/// Something about a site's status worth telling; it fails nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StatusWarning {
    /// About the plugin list or a variant (as `list` reports it).
    List(ListWarning),
    /// About the `--project`/`--all` selection on the site.
    Selection(PlanWarning),
}

impl std::fmt::Display for StatusWarning {
    /// The warning in words.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::List(warning) => write!(f, "{warning}"),
            Self::Selection(warning) => f.write_str(&selection_text(warning)),
        }
    }
}

/// A selection warning in words (files are already quoted and escaped).
///
/// # Arguments
///
/// * `warning` - A warning of the planner's selection
fn selection_text(warning: &PlanWarning) -> String {
    match warning {
        PlanWarning::Unmanageable { file } => {
            format!("{file} cannot be named in a WP-CLI command; it is not shown")
        }
        PlanWarning::UnreadableRows { count } => {
            format!("{count} plugin(s) have a file name that is not valid UTF-8 and are not shown")
        }
        PlanWarning::UnknownStatus { file, status } => format!(
            "{file} has a status apvm does not know ({}); it is not shown",
            quoted(status)
        ),
        PlanWarning::NothingSelected => "no plugin is selected on this site".into(),
        PlanWarning::ExcludedNotSelected { slug } => {
            format!("excluded {} is not installed here", quoted(slug.as_str()))
        }
        // The selection emits no other warning.
        other => format!("{other:?}"),
    }
}

/// One site's result in a [`StatusReport`].
#[derive(Debug)]
pub struct SiteStatusRun {
    /// The site id.
    pub site: String,
    /// How many attempts were made.
    pub attempts: u32,
    /// Its rows, or why it could not be read.
    pub outcome: Result<SiteStatus>,
}

impl SiteStatusRun {
    /// This site's verdict: its rows', or undetermined when it could not
    /// be read.
    pub fn verdict(&self) -> Verdict {
        self.outcome
            .as_ref()
            .map_or(Verdict::Undetermined, SiteStatus::verdict)
    }
}

impl From<SiteRun<'_, SiteStatus>> for SiteStatusRun {
    /// The owned form of a runner's result.
    fn from(run: SiteRun<'_, SiteStatus>) -> Self {
        Self {
            site: run.site.id.clone(),
            attempts: run.attempts,
            outcome: run.outcome,
        }
    }
}

/// A status query's result ([`SiteManager::status`](crate::SiteManager::status)).
#[derive(Debug)]
pub struct StatusReport {
    /// Every site, in inventory order.
    pub sites: Vec<SiteStatusRun>,
    /// What to know about the selection of sites.
    pub warnings: Vec<TargetWarning>,
}

impl StatusReport {
    /// The query's verdict: the worst of every site's (plan §5.5).
    pub fn verdict(&self) -> Verdict {
        Verdict::worst(self.sites.iter().map(SiteStatusRun::verdict))
    }

    /// Every line, with its site id, in inventory order
    /// ([`StatusLine::of_site`]).
    ///
    /// # Arguments
    ///
    /// * `plugins` - The query's selection
    pub fn lines<'a>(&'a self, plugins: &'a PluginSelection) -> Vec<(&'a str, StatusLine<'a>)> {
        self.sites
            .iter()
            .flat_map(|site| {
                let id = site.site.as_str();
                StatusLine::of_site(site.outcome.as_ref(), plugins)
                    .into_iter()
                    .map(move |line| (id, line))
            })
            .collect()
    }
}

/// One line of a status report, as front ends show it (one table row or
/// JSON object each): a checked row, a plugin `--all` cannot select, or a
/// requested plugin on a site that could not be read.
#[derive(Debug, Clone, Copy)]
pub enum StatusLine<'a> {
    /// A checked row.
    Row(&'a StatusRow),
    /// A plugin `--all` cannot select: undetermined, without a slug.
    Unselected(&'a Unselected),
    /// A requested plugin (`None`: a `--project`/`--all` selection, which
    /// a site that was not read cannot expand) on a failed site:
    /// undetermined, never "absent".
    Failed(Option<&'a Slug>, &'a Error),
}

impl<'a> StatusLine<'a> {
    /// One site's lines: its rows then its [`Unselected`] plugins; a
    /// failed site becomes one undetermined line per requested slug, or a
    /// single one for a `--project`/`--all` selection.
    ///
    /// # Arguments
    ///
    /// * `outcome` - The site's rows, or why it could not be read
    /// * `plugins` - The query's selection
    pub fn of_site(
        outcome: std::result::Result<&'a SiteStatus, &'a Error>,
        plugins: &'a PluginSelection,
    ) -> Vec<Self> {
        match (outcome, plugins) {
            (Ok(status), _) => {
                let rows = status.rows.iter().map(Self::Row);
                rows.chain(status.unselected.iter().map(Self::Unselected))
                    .collect()
            }
            (Err(error), PluginSelection::Slugs(slugs)) => slugs
                .iter()
                .map(|slug| Self::Failed(Some(slug), error))
                .collect(),
            (Err(error), _) => vec![Self::Failed(None, error)],
        }
    }

    /// The line's verdict: its check's, else undetermined.
    pub fn verdict(&self) -> Verdict {
        match self {
            Self::Row(row) => row.check.verdict(),
            Self::Unselected(unselected) => unselected.verdict(),
            Self::Failed(..) => Verdict::Undetermined,
        }
    }

    /// The line's code: its check's, `undetermined`, or its site's
    /// failure; none when met.
    pub fn code(&self) -> Option<Code> {
        match self {
            Self::Row(row) => row.check.code(),
            Self::Unselected(_) => Some(Code::Undetermined),
            Self::Failed(_, error) => Some(error.code()),
        }
    }

    /// The line's fields, as reports show them.
    ///
    /// # Arguments
    ///
    /// * `assertion` - Whether anything was asserted: a met row's check is
    ///   shown only then (a plain query only tells)
    pub fn fields(&self, assertion: bool) -> LineFields<'a> {
        let mut fields = LineFields {
            check: Some(Verdict::Undetermined),
            code: self.code(),
            ..LineFields::default()
        };
        match *self {
            Self::Failed(slug, error) => {
                fields.plugin = slug.map(Slug::as_str);
                fields.message = Some(error.to_string());
            }
            Self::Unselected(unselected) => {
                fields.status = Some(unselected.status.as_str());
                fields.file = unselected.file.as_deref();
                fields.message = Some(unselected.to_string());
            }
            Self::Row(row) => {
                fields.plugin = Some(row.plugin.as_str());
                fields.observe(&row.observed);
                let verdict = row.check.verdict();
                fields.check = (assertion || verdict != Verdict::Met).then_some(verdict);
                fields.message = (verdict != Verdict::Met).then(|| row.check.to_string());
            }
        }
        fields
    }
}

/// A [`StatusLine`]'s fields: the site's own text, unescaped (front ends
/// escape it for terminals).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineFields<'a> {
    /// The slug (`None`: a `--project`/`--all` selection on a failed site,
    /// or a plugin `--all` cannot select).
    pub plugin: Option<&'a str>,
    /// `absent`, WP-CLI's status, or `None` when it cannot be told.
    pub status: Option<&'a str>,
    /// The `Version` header, if any.
    pub version: Option<&'a str>,
    /// The variant (`pro-en`, `pro-?`), for plugins with variants.
    pub variant: Option<&'a str>,
    /// Whether `variant` names the variant; `None` without one.
    pub variant_known: Option<bool>,
    /// The main file, when installed (or `--all` cannot select it and
    /// WP-CLI printed it).
    pub file: Option<&'a str>,
    /// The check; `None` for a told row of a plain query.
    pub check: Option<Verdict>,
    /// `expectation_not_met`, `undetermined`, or the site's failure code.
    pub code: Option<Code>,
    /// Why it is not met or undetermined.
    pub message: Option<String>,
}

impl<'a> LineFields<'a> {
    /// Fill in what the site shows.
    ///
    /// # Arguments
    ///
    /// * `observed` - What the site shows for the row
    fn observe(&mut self, observed: &'a Observed) {
        match observed {
            Observed::Absent => self.status = Some("absent"),
            Observed::Undetermined(_) => {}
            Observed::Installed(plugin) => {
                self.status = Some(plugin.status.as_str());
                self.version = plugin.version.as_deref();
                self.file = Some(&plugin.file);
                self.variant = plugin.variant.as_ref().map(|v| v.label.as_str());
                self.variant_known = plugin
                    .variant
                    .as_ref()
                    .map(|v| matches!(v.detected, SiteVariant::Known(_)));
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Reading sites
// ─────────────────────────────────────────────────────────────────────────────

/// Check a query before any site is reached: a selection that names
/// plugins, a known project, valid expectations.
///
/// # Arguments
///
/// * `query` - The plugins and expectations
/// * `hints` - What apvm knows about its plugins
///
/// # Errors
///
/// [`Error::InvalidInput`]: no slug (at `plugins`), an unknown project (at
/// `project`), or [`Expectations::check`]'s.
pub fn check_query(query: Query<'_>, hints: &PluginHints) -> Result<()> {
    match query.plugins {
        PluginSelection::Slugs(slugs) if slugs.is_empty() => {
            return Err(Error::InvalidInput {
                subject: "plugin selection".into(),
                problems: vec![Problem::new("plugins", "name at least one plugin")],
            });
        }
        PluginSelection::Project(name) if hints.project(name).is_none() => {
            return Err(super::list::unknown_project(hints, name));
        }
        _ => {}
    }
    query.expectations.check(hints)
}

/// Query `sites`, at most `jobs` at once, each through the transport
/// `transports` gives for its server; reads are retried on connection
/// failures ([`Retries::READS`]). Check the query first
/// ([`check_query`]): this does not.
///
/// # Arguments
///
/// * `sites` - The sites, resolved
/// * `jobs` - Sites read at once
/// * `transports` - The transport to a server (shared by its sites)
/// * `hints` - What apvm knows about its plugins
/// * `query` - The plugins and expectations
/// * `reporter` - Receives the events
///
/// # Returns
///
/// One [`SiteRun`] per site, in the order of `sites`.
pub async fn status<'s, P>(
    sites: &'s [ResolvedSite],
    jobs: NonZeroUsize,
    transports: P,
    hints: &PluginHints,
    query: Query<'_>,
    reporter: &dyn SiteReporter,
) -> Vec<SiteRun<'s, SiteStatus>>
where
    P: Fn(&ResolvedServer) -> Arc<dyn Transport>,
{
    run_status(
        sites,
        Runner::new(jobs).with_retries(Retries::READS),
        transports,
        hints,
        query,
        reporter,
    )
    .await
}

/// What a status query asks of every site.
#[derive(Debug, Clone, Copy)]
pub struct Query<'q> {
    /// Which plugins.
    pub plugins: &'q PluginSelection,
    /// What is asserted.
    pub expectations: &'q Expectations,
}

/// [`status`] with `runner`'s jobs and retries.
///
/// # Arguments
///
/// * `sites` - The sites, resolved
/// * `runner` - How many at once, and when reads are tried again
/// * `transports` - The transport to a server
/// * `hints` - What apvm knows about its plugins
/// * `query` - The plugins and expectations
/// * `reporter` - Receives the events
pub(crate) async fn run_status<'s, P>(
    sites: &'s [ResolvedSite],
    runner: Runner,
    transports: P,
    hints: &PluginHints,
    query: Query<'_>,
    reporter: &dyn SiteReporter,
) -> Vec<SiteRun<'s, SiteStatus>>
where
    P: Fn(&ResolvedServer) -> Arc<dyn Transport>,
{
    let transports = &transports;
    runner
        .run(sites, reporter, |site| async move {
            let transport = transports(&site.server);
            status_site(transport.as_ref(), site, hints, query, reporter).await
        })
        .await
}

/// Query one site through `transport` (the module's steps).
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site, resolved
/// * `hints` - What apvm knows about its plugins
/// * `query` - The plugins and expectations
/// * `reporter` - Receives the steps, commands and warnings
///
/// # Errors
///
/// The probe's and `plugin list`'s errors, a failed `REGULAR_PLUGINS`
/// read, the marker checks' `probe_failed` (as `list`).
pub async fn status_site(
    transport: &dyn Transport,
    site: &ResolvedSite,
    hints: &PluginHints,
    query: Query<'_>,
    reporter: &dyn SiteReporter,
) -> Result<SiteStatus> {
    let read = read_site(transport, site, reporter).await?;
    let mut input = SiteInput::new(
        site.id.clone(),
        PlanFacts::of(read.session.probe()),
        read.list.clone(),
    );
    let (slugs, selection) = selected(query.plugins, hints, &input);
    if slugs.iter().any(|slug| is_shadowed(&input, slug)) {
        input.regular = Some(read_regular(&read, reporter).await?);
    }
    let mut list_warns = Vec::new();
    let observed = observe_all(&read, &input, &slugs, hints, &mut list_warns, reporter).await?;
    let unselected = unselected_rows(query, &input.plugins);
    let unnamed = match query.plugins {
        // `--all`'s selection reports them (`UnreadableRows`), or under an
        // assertion each is an `Unselected` row: never twice.
        PluginSelection::Slugs(_) | PluginSelection::All { .. } => 0,
        _ => read.list.unnamed(),
    };
    let mut warnings: Vec<StatusWarning> = list_warnings(&read.notices, unnamed)
        .into_iter()
        .chain(list_warns)
        .map(StatusWarning::List)
        .collect();
    let selection = selection
        .into_iter()
        .filter(|warning| !is_checked_all(query) || !is_unselectable_warning(warning));
    warnings.extend(selection.map(StatusWarning::Selection));
    report_warnings(reporter, site, &warnings);
    let mut ownership = Vec::with_capacity(slugs.len());
    for (slug, seen) in slugs.iter().zip(&observed) {
        let checked = match seen {
            Observed::Installed(_) if query.expectations.ownership => {
                Some(row_ownership(&read, &input, slug, reporter).await)
            }
            _ => None,
        };
        ownership.push(checked);
    }
    let rows = slugs
        .into_iter()
        .zip(observed)
        .zip(ownership)
        .map(|((plugin, observed), ownership)| StatusRow {
            check: query
                .expectations
                .evaluate(&observed)
                .with_ownership(ownership.as_ref()),
            plugin,
            observed,
            ownership,
        })
        .collect();
    Ok(SiteStatus {
        rows,
        unselected,
        warnings,
    })
}

/// The ownership check of installed `slug` (`--ownership`, plan §6.8):
/// its folder or file checked in full as the identity, report only (no
/// repair, whatever the policy), a failed read tried again
/// ([`Retries::READS`]). Not checked: a site whose policy is `off`, a
/// must-use plugin or drop-in (apvm never touches them), a plugin that
/// cannot be named, a check that could not be read.
///
/// # Arguments
///
/// * `read` - The site's read
/// * `input` - What the site reports (its regular plugins included)
/// * `slug` - The plugin, installed
/// * `reporter` - Receives the check's command
async fn row_ownership(
    read: &SiteRead<'_>,
    input: &SiteInput,
    slug: &Slug,
    reporter: &dyn SiteReporter,
) -> RowOwnership {
    let not_checked = |why: &str| RowOwnership::NotChecked(why.to_string());
    let Some(allowed) = Allowed::of(read.site.ownership.value, false) else {
        return not_checked("the site's ownership policy is off");
    };
    let row = match observe(input, slug) {
        Observation::Regular(row) => row,
        Observation::Unmanaged(_) => {
            return not_checked("a must-use plugin or drop-in; apvm never touches those");
        }
        _ => return not_checked("the plugin cannot be named"),
    };
    let entry = match entry_of(&read.session.probe().plugins_dir.path, row) {
        Ok(entry) => entry,
        Err(error) => return RowOwnership::NotChecked(error.to_string()),
    };
    let request = OwnRequest {
        slug,
        entry,
        full: true,
        allowed,
    };
    let commands = SiteCommands::new(reporter, read.site.id.clone());
    match Ownership::new(&read.session, &commands, Retries::READS)
        .run(&request)
        .await
    {
        OwnEnd::Clean(report) | OwnEnd::Unfixable(report) | OwnEnd::Unsupported(report) => {
            RowOwnership::Checked(Box::new(report))
        }
        OwnEnd::Unread { error, .. } => RowOwnership::NotChecked(format!(
            "the check could not be read: {}: {}",
            error.code, error.message
        )),
        // Neither a lock nor a repair is ever involved here.
        OwnEnd::LockLost { reason, .. } => RowOwnership::NotChecked(reason),
        OwnEnd::InFlight { error, .. } => RowOwnership::NotChecked(error.message),
    }
}

/// Whether `query` is `--all` under an assertion: what `--all` cannot
/// select is then shown as undetermined rows, not warnings.
///
/// # Arguments
///
/// * `query` - The plugins and expectations
fn is_checked_all(query: Query<'_>) -> bool {
    matches!(query.plugins, PluginSelection::All { .. }) && query.expectations.is_assertion()
}

/// Whether `warning` tells of a plugin `--all` could not select (each an
/// [`Unselected`] row under an assertion).
///
/// # Arguments
///
/// * `warning` - A selection warning
fn is_unselectable_warning(warning: &PlanWarning) -> bool {
    matches!(
        warning,
        PlanWarning::UnknownStatus { .. }
            | PlanWarning::Unmanageable { .. }
            | PlanWarning::UnreadableRows { .. }
    )
}

/// `--all` under an assertion: every plugin of `list` it cannot select
/// ([`pick_for_all`]), in WP-CLI's order, then each unreadable one. A row
/// is left out only when `--exclude` names it reliably: its WP-CLI name
/// (folder, or file without `.php`) is an excluded slug; an unreadable
/// one has none, so it is always shown. Empty for any other query.
///
/// # Arguments
///
/// * `query` - The plugins and expectations
/// * `list` - The site's `plugin list`
fn unselected_rows(query: Query<'_>, list: &PluginList) -> Vec<Unselected> {
    let PluginSelection::All { exclude } = query.plugins else {
        return Vec::new();
    };
    if !query.expectations.is_assertion() {
        return Vec::new();
    }
    let excluded = |row: &PluginRow| exclude.iter().any(|slug| slug.as_str() == row.fetch_name());
    let mut unselected: Vec<Unselected> = list
        .rows()
        .iter()
        .filter(|row| !excluded(row))
        .filter_map(|row| {
            let why = match pick_for_all(list, row) {
                AllPick::UnknownStatus(_) => Unselectable::UnknownStatus,
                AllPick::Unnameable => Unselectable::Unnameable,
                AllPick::Selected(_) | AllPick::NotRegular => return None,
            };
            Some(Unselected {
                file: Some(row.file().to_string()),
                status: row.status().clone(),
                why,
            })
        })
        .collect();
    unselected.extend(list.unreadable_fetchable().map(|status| Unselected {
        file: None,
        status: status.clone(),
        why: Unselectable::Unreadable,
    }));
    unselected
}

/// The plugins `plugins` names on the site (the planner's per-site
/// expansion, [`select`]), and what to tell about it. A `--project` of
/// which nothing is installed shows each of its slugs as absent, so an
/// expectation is never met by an empty selection.
///
/// # Arguments
///
/// * `plugins` - The selection
/// * `hints` - What apvm knows about its plugins
/// * `input` - What the site reports
fn selected(
    plugins: &PluginSelection,
    hints: &PluginHints,
    input: &SiteInput,
) -> (Vec<Slug>, Vec<PlanWarning>) {
    let (slugs, warnings) = select(plugins, hints, input);
    let PluginSelection::Project(name) = plugins else {
        return (slugs, warnings);
    };
    if !slugs.is_empty() {
        return (slugs, warnings);
    }
    let all = hints
        .project(name)
        .into_iter()
        .flat_map(|project| project.slugs())
        .filter_map(|slug| Slug::new(slug).ok())
        .collect();
    let warnings = warnings
        .into_iter()
        .filter(|warning| *warning != PlanWarning::NothingSelected)
        .collect();
    (all, warnings)
}

/// Whether `slug` is undetermined only because a must-use plugin or
/// drop-in may hide it (a `REGULAR_PLUGINS` read resolves it).
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `slug` - The plugin
fn is_shadowed(input: &SiteInput, slug: &Slug) -> bool {
    matches!(
        observe(input, slug),
        Observation::Undetermined(Undetermined::Shadowed)
    )
}

/// Read the site's `REGULAR_PLUGINS` (step `reading regular plugins`),
/// reported as a command.
///
/// # Arguments
///
/// * `read` - The site's read
/// * `reporter` - Receives the step and the command
///
/// # Errors
///
/// The read's failure: it fails the site (as a failed `plugin list`).
async fn read_regular(read: &SiteRead<'_>, reporter: &dyn SiteReporter) -> Result<PluginList> {
    reporter.report(&SiteEvent::SiteStep {
        site: read.site.id.clone(),
        step: "reading regular plugins".into(),
    });
    let commands = SiteCommands::new(reporter, read.site.id.clone());
    let regular = commands.read(&read.session, Read::Regular).await?;
    Ok(regular.list().clone())
}

/// What the site shows for each of `slugs`, in order: installed rows are
/// described as `list` shows them (variants included), from `plugin list`
/// or, for a plugin a must-use plugin or drop-in hid, `REGULAR_PLUGINS`.
///
/// # Arguments
///
/// * `read` - The site's read
/// * `input` - What the site reports
/// * `slugs` - The plugins
/// * `hints` - What apvm knows about its plugins
/// * `warnings` - Receives ambiguous and unreadable variants
/// * `reporter` - Receives the steps and commands
///
/// # Errors
///
/// The marker checks' failure.
async fn observe_all(
    read: &SiteRead<'_>,
    input: &SiteInput,
    slugs: &[Slug],
    hints: &PluginHints,
    warnings: &mut Vec<ListWarning>,
    reporter: &dyn SiteReporter,
) -> Result<Vec<Observed>> {
    let observations: Vec<Observation<'_>> = slugs.iter().map(|s| observe(input, s)).collect();
    let mut rows = rows_in(&observations, &input.plugins);
    let mut described = read
        .describe(hints, &input.plugins, &rows, warnings, reporter)
        .await?;
    if let Some(regular) = &input.regular {
        let hidden = rows_in(&observations, regular);
        described.extend(
            read.describe(hints, regular, &hidden, warnings, reporter)
                .await?,
        );
        rows.extend(hidden);
    }
    Ok(observations
        .iter()
        .map(|observation| observed(observation, &rows, &described))
        .collect())
}

/// The rows of `list` that `observations` found, in order, each once.
///
/// # Arguments
///
/// * `observations` - What the site reports for each plugin
/// * `list` - A list of the site
fn rows_in<'l>(observations: &[Observation<'l>], list: &PluginList) -> Vec<&'l PluginRow> {
    let mut rows: Vec<&PluginRow> = Vec::new();
    for observation in observations {
        let (Observation::Regular(row) | Observation::Unmanaged(row)) = observation else {
            continue;
        };
        let in_list = list.rows().iter().any(|own| std::ptr::eq(own, *row));
        if in_list && !rows.iter().any(|kept| std::ptr::eq(*kept, *row)) {
            rows.push(row);
        }
    }
    rows
}

/// What a row's observation shows: its described plugin when installed.
///
/// # Arguments
///
/// * `observation` - What the site reports for the plugin
/// * `rows` - The described rows
/// * `described` - Their descriptions, in the same order
fn observed(
    observation: &Observation<'_>,
    rows: &[&PluginRow],
    described: &[ListedPlugin],
) -> Observed {
    match observation {
        Observation::Absent => Observed::Absent,
        Observation::Regular(row) | Observation::Unmanaged(row) => rows
            .iter()
            .position(|kept| std::ptr::eq(*kept, *row))
            .and_then(|index| described.get(index))
            .map_or(
                // Every found row is described; this cannot be reached.
                Observed::Undetermined(Undetermined::Unnameable),
                |plugin| Observed::Installed(plugin.clone()),
            ),
        Observation::Undetermined(why) => Observed::Undetermined(why.clone()),
    }
}

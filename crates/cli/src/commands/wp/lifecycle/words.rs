//! The words plans and results are shown with (plan §5.6, §6.9): what a
//! plugin is now, what each step does (to do, and done), why an item is
//! not acted on, the planner's notes and warnings, an applied item's
//! warnings, and the WordPress user.
//! Pure; every text from a site is escaped ([`printable`]).

use std::num::NonZeroU64;

use apvm_sites::ops::lock::LockWarning;
use apvm_sites::ops::model::{
    Action, Cause, Disposition, Now, PlanNote, PlanUser, PlanWarning, SiteVariant, SkipReason,
};
use apvm_sites::ops::plan::PlannedSource;
use apvm_sites::ops::report::{ItemWarning, SiteWarning};
use apvm_sites::ops::staging::StagingWarning;
use apvm_sites::printable;
use apvm_sites::wp::{ActivationScope, DeactivateMode, InstallMode, Slug};

use crate::commands::remote::check::WpUserSummary;
use crate::commands::remote::render::resolved_wp_user_text;

/// The WordPress user a site's changes act as (plan §6.16), as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteUser {
    /// This user.
    User(WpUserSummary),
    /// None, on purpose (`wp_user: false`).
    Off,
    /// None is eligible (`wp_user_missing`).
    Missing,
}

impl SiteUser {
    /// The user the plan's probe found; `None` for a kind this build does
    /// not know.
    ///
    /// # Arguments
    ///
    /// * `user` - The plan's user
    pub fn of(user: &PlanUser) -> Option<Self> {
        match user {
            PlanUser::User(user) => Some(Self::User(WpUserSummary::of(user))),
            PlanUser::Off => Some(Self::Off),
            PlanUser::Missing => Some(Self::Missing),
            _ => None,
        }
    }

    /// `admin (#1, picked)`, `ops (#7, wp_user)`, `none (wp_user: false)`
    /// or `none (wp_user_missing)` (escaped).
    pub fn text(&self) -> String {
        match self {
            Self::User(user) => printable(&resolved_wp_user_text(user)),
            Self::Off => "none (wp_user: false)".into(),
            Self::Missing => "none (wp_user_missing)".into(),
        }
    }

    /// The `--json` value: the user, or `null` without one.
    pub fn summary(&self) -> Option<&WpUserSummary> {
        match self {
            Self::User(user) => Some(user),
            Self::Off | Self::Missing => None,
        }
    }
}

/// What a plugin is now: `—` (absent), `?` (cannot tell), else
/// `[<variant>] [<version>] · <status>` (`pro-de 5.7.6 · active`).
///
/// # Arguments
///
/// * `now` - The plugin's state before the plan
pub fn now_text(now: &Now) -> String {
    let Now::Installed(installed) = now else {
        return if matches!(now, Now::Absent) {
            "—".into()
        } else {
            "?".into()
        };
    };
    let status = printable(installed.status.as_str());
    match installed_ident(now) {
        Some(ident) => format!("{ident} · {status}"),
        None => status,
    }
}

/// What an installed plugin is, without its status: `[<variant>]
/// [<version>]` (`pro-de 5.7.6`, `variant ? 1.0`, `1.0`), escaped; `None`
/// when not installed or neither is known.
///
/// # Arguments
///
/// * `now` - The plugin's state before the plan
pub fn installed_ident(now: &Now) -> Option<String> {
    let Now::Installed(installed) = now else {
        return None;
    };
    let mut parts = Vec::new();
    match &installed.variant {
        Some(SiteVariant::Known(name)) => parts.push(printable(name)),
        Some(SiteVariant::Unknown) => parts.push("variant ?".into()),
        None => {}
    }
    parts.extend(installed.version.as_deref().map(printable));
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// What an install brings: `[<variant> ]<version>` (`pro-en 5.7.7`,
/// `1.2.0`), escaped; `None` when neither is known (a build not built yet
/// has no version).
///
/// # Arguments
///
/// * `source` - The package source of the install step
pub fn incoming_text(source: &PlannedSource) -> Option<String> {
    let version = source
        .package()
        .and_then(|package| package.headers().version.as_deref());
    let parts: Vec<String> = [source.variant(), version]
        .into_iter()
        .flatten()
        .map(printable)
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// An install step in words, with what it replaces and brings (plan
/// §5.6): to do `install pro-en 5.7.7` / `replace files pro-de 5.7.6 →
/// pro-en 5.7.7`, done `installed pro-en 5.7.7` / `replaced pro-de 5.7.6 →
/// pro-en 5.7.7` (`?` for a side not known; the bare words when neither
/// is).
///
/// # Arguments
///
/// * `mode` - Fresh or `--force`
/// * `from` - What is installed now ([`installed_ident`])
/// * `to` - What the package is ([`incoming_text`])
/// * `done` - Past tense (results) instead of imperative (plans)
pub fn install_text(mode: InstallMode, from: Option<&str>, to: Option<&str>, done: bool) -> String {
    let verb = if done { "installed" } else { "install" };
    if mode != InstallMode::Replace {
        return to.map_or_else(|| verb.to_string(), |to| format!("{verb} {to}"));
    }
    if from.is_none() && to.is_none() {
        return if done {
            "files replaced"
        } else {
            "replace files"
        }
        .into();
    }
    let verb = if done { "replaced" } else { "replace files" };
    format!("{verb} {} → {}", from.unwrap_or("?"), to.unwrap_or("?"))
}

/// What a step will do, for the plan (`switch off backwpup`, `activate`);
/// a step on another plugin than its item's names it.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `item` - The item's plugin
pub fn step_text(action: &Action, item: &Slug) -> String {
    let (verb, slug) = step_words(action, false);
    named(verb, slug, item)
}

/// What a step did, for the result (`backwpup switched off`,
/// `activated`, `boots`).
///
/// # Arguments
///
/// * `action` - The step's action
/// * `item` - The item's plugin
pub fn done_text(action: &Action, item: &Slug) -> String {
    let (verb, slug) = step_words(action, true);
    named(verb, slug, item)
}

/// `verb` with `slug` in front (done) or after (to do) when it is not the
/// item's plugin.
///
/// # Arguments
///
/// * `verb` - The step's words
/// * `slug` - The step's plugin
/// * `item` - The item's plugin
fn named(verb: Words, slug: &Slug, item: &Slug) -> String {
    match (slug == item, verb) {
        (true, Words::ToDo(verb) | Words::Done(verb)) => verb,
        (false, Words::ToDo(verb)) => format!("{verb} {slug}"),
        (false, Words::Done(verb)) => format!("{slug} {verb}"),
    }
}

/// A step's words, and whether the plugin goes before them.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Words {
    /// Imperative: the plugin follows (`switch off backwpup`).
    ToDo(String),
    /// Past: the plugin goes first (`backwpup switched off`).
    Done(String),
}

/// A step's verb (with its qualifiers) and plugin.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `done` - Past tense (results) instead of imperative (plans)
fn step_words(action: &Action, done: bool) -> (Words, &Slug) {
    let pick = |todo: &str, past: &str| if done { past } else { todo }.to_string();
    let verb = match action {
        Action::Deactivate {
            cause: Cause::Switch,
            ..
        } => pick("switch off", "switched off"),
        Action::Deactivate { scope, mode, .. } => {
            let mut verb = pick("deactivate", "deactivated");
            if *mode == DeactivateMode::NoLoad {
                verb.push_str(" (not loaded)");
            }
            if *scope == ActivationScope::Network {
                verb.push_str(" (network)");
            }
            verb
        }
        Action::Own { repair: true, .. } => pick("check/repair ownership", "ownership repaired"),
        Action::Own { .. } => pick("check ownership", "ownership checked"),
        Action::Uninstall { .. } => pick("uninstall", "uninstalled"),
        Action::Reset { .. } => pick("reset data", "data reset"),
        Action::Delete { .. } => pick("delete files", "files deleted"),
        Action::Install {
            mode: InstallMode::Replace,
            ..
        } => pick("replace files", "files replaced"),
        Action::Install { .. } => pick("install", "installed"),
        Action::Activate { scope, cause, .. } => {
            let mut verb = if *cause == Cause::Restore {
                pick("re-activate", "re-activated")
            } else {
                pick("activate", "activated")
            };
            if *scope == ActivationScope::Network {
                verb.push_str(" (network)");
            }
            verb
        }
        Action::HealthCheck { .. } => pick("boot check", "boots"),
        Action::DeactivateSubsite { subsite, .. } => format!(
            "{} on site {} ({})",
            pick("deactivate", "deactivated"),
            subsite.id,
            printable(&subsite.url)
        ),
        // A step this build does not know (the library grows them).
        _ => pick("step", "step done"),
    };
    let words = if done {
        Words::Done(verb)
    } else {
        Words::ToDo(verb)
    };
    (words, action.slug())
}

/// Why an item is not acted on (`nothing to do`, `skip: not installed`,
/// `blocked: <reason> (<code>)`); `None` for an item that acts.
///
/// # Arguments
///
/// * `disposition` - The item's disposition
pub fn disposition_text(disposition: &Disposition) -> Option<String> {
    Some(match disposition {
        Disposition::Act => return None,
        Disposition::NoOp => "nothing to do".into(),
        Disposition::Skipped(reason) => format!("skip: {}", skip_text(*reason)),
        Disposition::Blocked(reason) => {
            format!(
                "blocked: {} ({})",
                printable(&reason.to_string()),
                reason.code()
            )
        }
        _ => "not acted on".into(),
    })
}

/// A skip's reason (`not installed`).
///
/// # Arguments
///
/// * `reason` - Why the item is skipped
pub fn skip_text(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::NotInstalled => "not installed",
        SkipReason::AlreadyInstalled => "already installed",
        SkipReason::OwnershipOff => apvm_sites::ops::report::OWNERSHIP_OFF,
        _ => "on purpose",
    }
}

/// The disposition's `--json` name: `act`, `no-op`, `skipped`, `blocked`.
///
/// # Arguments
///
/// * `disposition` - The item's disposition
pub fn disposition_kind(disposition: &Disposition) -> &'static str {
    match disposition {
        Disposition::Act => "act",
        Disposition::NoOp => "no-op",
        Disposition::Skipped(_) => "skipped",
        Disposition::Blocked(_) => "blocked",
        _ => "other",
    }
}

/// A step's `--json` action name (`switch_off`, `activate`, …).
///
/// # Arguments
///
/// * `action` - The step's action
pub fn action_kind(action: &Action) -> &'static str {
    match action {
        Action::Deactivate {
            cause: Cause::Switch,
            ..
        } => "switch_off",
        Action::Deactivate { .. } => "deactivate",
        Action::Own { repair: true, .. } => "repair_ownership",
        Action::Own { .. } => "check_ownership",
        Action::Uninstall { .. } => "uninstall",
        Action::Reset { .. } => "reset",
        Action::Delete { .. } => "delete",
        Action::Install {
            mode: InstallMode::Replace,
            ..
        } => "replace",
        Action::Install { .. } => "install",
        Action::Activate {
            cause: Cause::Restore,
            ..
        } => "reactivate",
        Action::Activate { .. } => "activate",
        Action::HealthCheck { .. } => "boot_check",
        Action::DeactivateSubsite { .. } => "deactivate_subsite",
        _ => "other",
    }
}

/// Which of two active sibling plugins WordPress loads first, so the one
/// whose shared main-file guard wins (plan §6.9): WordPress sorts
/// `active_plugins` by plugin file at each activation and loads them in
/// that order. Family members are folder plugins (`<slug>/<file>.php`),
/// and two distinct folders sort as `<slug>/` does, whatever the files
/// (`backwpup-pro/` before `backwpup/`: `-` sorts before `/`).
///
/// # Arguments
///
/// * `a`, `b` - The two siblings' slugs
fn loads_first<'a>(a: &'a Slug, b: &'a Slug) -> &'a Slug {
    if format!("{a}/") <= format!("{b}/") {
        a
    } else {
        b
    }
}

/// A plan note (plan §6.9) in words, and its `--json` kind.
///
/// # Arguments
///
/// * `note` - The note
/// * `plugin` - The item it belongs to
pub fn note(note: &PlanNote, plugin: &Slug) -> (&'static str, String) {
    match note {
        PlanNote::Switch { sibling } => (
            "switch",
            format!(
                "{sibling} is switched off first (they conflict when active) and not turned \
                 back on if the activation fails; --keep-siblings keeps both active"
            ),
        ),
        PlanNote::SiblingStaysActive { sibling } => (
            "sibling_stays_active",
            format!(
                "{sibling} stays active too: only one edition runs per request, {} (WordPress \
                 loads it first)",
                loads_first(plugin, sibling)
            ),
        ),
        PlanNote::SharedDataKept { sibling } => (
            "shared_data_kept",
            format!("{sibling} stays active, so the data both use is kept"),
        ),
        PlanNote::SharedDataRemoved { sibling } => (
            "shared_data_removed",
            format!("{sibling} is not active, so the data both use is removed"),
        ),
        PlanNote::SharedDataUnknown { sibling, why } => (
            "shared_data_unknown",
            format!(
                "whether the data shared with {sibling} is kept cannot be told: {}",
                printable(&why.to_string())
            ),
        ),
        PlanNote::VariantReplaced {
            from,
            from_version,
            to,
            to_version,
        } => (
            "variant_replaced",
            format!(
                "replaces {} → {}",
                versioned(&variant_name(from), from_version.as_deref()),
                versioned(&printable(to), to_version.as_deref())
            ),
        ),
        PlanNote::SubsiteActivationsNotRestored { sites } => (
            "subsite_activations_not_restored",
            format!(
                "{plugin} is deactivated on {} of the network, which had activated it on \
                 their own, and not activated there again",
                site_ids(sites)
            ),
        ),
        other => ("other", printable(&format!("{other:?}"))),
    }
}

/// `site 2` or `sites 2, 3`.
///
/// # Arguments
///
/// * `ids` - Blog IDs
fn site_ids(ids: &[NonZeroU64]) -> String {
    let list = ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() == 1 {
        format!("site {list}")
    } else {
        format!("sites {list}")
    }
}

/// A variant's name, or `unknown variant`.
///
/// # Arguments
///
/// * `variant` - The variant on the site
fn variant_name(variant: &SiteVariant) -> String {
    match variant {
        SiteVariant::Known(name) => printable(name),
        SiteVariant::Unknown => "unknown variant".into(),
    }
}

/// `name version`, or `name` without a version (escaped).
///
/// # Arguments
///
/// * `name` - What
/// * `version` - Its version, if known
fn versioned(name: &str, version: Option<&str>) -> String {
    match version {
        Some(version) => format!("{name} {}", printable(version)),
        None => name.to_string(),
    }
}

/// A plan warning in words, and its `--json` kind. Files arrive quoted
/// and escaped by the library.
///
/// # Arguments
///
/// * `warning` - The warning
pub fn warning(warning: &PlanWarning) -> (&'static str, String) {
    match warning {
        PlanWarning::Unmanageable { file } => (
            "unmanageable",
            format!("--all leaves out {file}: apvm cannot name it in a WP-CLI command"),
        ),
        PlanWarning::UnreadableRows { count } => (
            "unreadable_rows",
            format!("--all leaves out {count} plugin(s) whose name WP-CLI could not print"),
        ),
        PlanWarning::UnknownStatus { file, status } => (
            "unknown_status",
            format!(
                "--all leaves out {file}: its status '{}' is unknown to this apvm",
                printable(status)
            ),
        ),
        PlanWarning::NothingSelected => ("nothing_selected", "no plugin is selected".into()),
        PlanWarning::ExcludedNotSelected { slug } => (
            "excluded_not_selected",
            format!("--exclude {slug}: --all does not select it here"),
        ),
        PlanWarning::MissingDependency { plugin, dependency } => (
            "missing_dependency",
            format!(
                "{plugin} requires {dependency}, which is neither active nor activated by this \
                 run: WordPress may refuse the activation"
            ),
        ),
        PlanWarning::DeactivationCycle { members } => (
            "deactivation_cycle",
            format!(
                "{} require each other: deactivated in the order given",
                joined(members)
            ),
        ),
        PlanWarning::DuplicateSource { slug, copies } => (
            "duplicate_source",
            format!(
                "the same {slug} package was given {}: it is installed once",
                times(*copies)
            ),
        ),
        PlanWarning::NoLoadSkipsOthers { slug, name, files } => (
            "no_load_skips_others",
            format!(
                "--no-load skips every plugin named {name}, so {} are not loaded while {slug} \
                 is deactivated either",
                files.join(", ")
            ),
        ),
        PlanWarning::SameInstall { sites, plugins_dir } => (
            "same_install",
            format!(
                "{} are one WordPress install ({}): they share its site lock, so they are \
                 changed one after the other, and the operation runs once per site",
                sites.join(", "),
                printable(plugins_dir)
            ),
        ),
        PlanWarning::NetworkOnlyRestore { slug } => (
            "network_only_restore",
            format!(
                "{slug} was active on this site alone, but it is network-only: it is \
                 re-activated network-wide (WordPress activates it on every site of the network)"
            ),
        ),
        other => ("other", printable(&format!("{other:?}"))),
    }
}

/// An applied site's warning (the site lock, plan §6.13; an install's
/// staging directory, §6.6) in words and its `--json` kind. Remote text
/// arrives quoted and escaped by the library.
///
/// # Arguments
///
/// * `warning` - The warning
pub fn site_warning(warning: &SiteWarning) -> (&'static str, String) {
    let kind = match warning {
        SiteWarning::Lock(lock) => match lock {
            LockWarning::StaleRemoved { .. } => "stale_lock_removed",
            LockWarning::LeftInFlight { .. } => "lock_left_in_flight",
            LockWarning::MayRemain { .. } => "lock_may_remain",
            LockWarning::ReleaseFailed { .. } => "lock_release_failed",
            LockWarning::Vanished { .. } => "lock_vanished",
            LockWarning::Replaced { .. } => "lock_replaced",
            _ => "lock",
        },
        SiteWarning::Staging(staging) => staging_kind(staging),
        _ => "other",
    };
    (kind, warning.to_string())
}

/// A staging warning's `--json` kind (plan §6.6).
///
/// # Arguments
///
/// * `warning` - The warning
fn staging_kind(warning: &StagingWarning) -> &'static str {
    match warning {
        StagingWarning::SweepFailed { .. } => "sweep_failed",
        StagingWarning::SweepSkipped { .. } => "sweep_skipped",
        StagingWarning::SpaceUnknown { .. } => "space_unknown",
        StagingWarning::NoChecksumTool => "no_checksum_tool",
        StagingWarning::CleanupFailed { .. } => "staging_cleanup_failed",
        StagingWarning::LeftInFlight { .. } => "staging_left_in_flight",
        // A warning this build does not know (the library grows them).
        _ => "staging",
    }
}

/// An applied item's warning in words (escaped), and its `--json` kind.
///
/// # Arguments
///
/// * `warning` - The warning
pub fn item_warning(warning: &ItemWarning) -> (&'static str, String) {
    let kind = match warning {
        ItemWarning::CommandComplained { .. } => "command_complained",
        ItemWarning::ConnectionLost { .. } => "connection_lost",
        ItemWarning::BootNotices { .. } => "boot_notices",
        ItemWarning::SiteUrlChanged { .. } => "site_url_changed",
        ItemWarning::OwnershipNotChecked => "ownership_not_checked",
        ItemWarning::OwnershipUnsupported => "ownership_unsupported",
        ItemWarning::OpenToOthers { .. } => "open_to_others",
        ItemWarning::ReplaceUnconfirmed => "replace_unconfirmed",
        // A warning this build does not know (the library grows them).
        _ => "other",
    };
    (kind, printable(&warning.to_string()))
}

/// `twice`, or `<n> times`.
///
/// # Arguments
///
/// * `count` - How many times
fn times(count: usize) -> String {
    match count {
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

/// Slugs, comma-separated.
///
/// # Arguments
///
/// * `slugs` - The slugs
fn joined(slugs: &[Slug]) -> String {
    slugs
        .iter()
        .map(Slug::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests;

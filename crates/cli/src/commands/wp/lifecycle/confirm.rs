//! Confirmation rules (plan §4.4 Confirming, §5.3): which plans ask
//! before applying, and what happens with `--dry-run`, `-y` and without a
//! terminal. Pure: [`Gate::of`] decides, the flow asks.
//!
//! | Plan | `--dry-run` | `-y` | Terminal | Gate |
//! |---|---|---|---|---|
//! | any | yes | any | any | [`Gate::DryRun`]: print the plan, exit 0 (1 when anything is blocked or a site failed) |
//! | no [`Reason`] | no | any | any | [`Gate::Apply`] |
//! | a [`Reason`] | no | yes | any | [`Gate::Apply`] |
//! | a [`Reason`] | no | no | yes | [`Gate::Ask`]: declined → `Aborted. Nothing changed.` (exit 0) |
//! | a [`Reason`] | no | no | no | [`Gate::Ask`], then `confirmation_required` (exit 1): pass `-y` |
//!
//! Binding can change a plan (a built package's headers, plan P8.6): a
//! bound plan with a reason the confirmed plan lacked asks again
//! ([`reconfirm`]), with the same rules.

use apvm_sites::ops::model::{Action, Cause, Disposition, PlanWarning, SitePlan};
use apvm_sites::ops::plan::BatchPlan;
use apvm_sites::wp::{ActivationScope, InstallMode};

use crate::commands::inventory::count;

/// Why a plan asks before it is applied (plan §5.3: removals, replacing
/// files, a variant switch, on a multisite one beyond the current site; a
/// restore widened to the whole network).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// An active sibling is switched off first.
    Switch,
    /// A sibling is switched off beyond the current site (plan §6.9,
    /// §6.11): network-wide (it was network-active), or on other sites of
    /// the network that activated it, before a network activation. The
    /// plan's `switch` notes name the sites.
    NetworkSwitch,
    /// A plugin's data and files are removed (`uninstall`, a reinstall).
    Uninstall,
    /// A plugin's data and translation files are removed, its other files
    /// kept (`reset`: WP-CLI's `uninstall --skip-delete` deletes the
    /// translations, plan rev 15).
    Reset,
    /// A plugin's files are removed, its data kept (`delete`).
    Delete,
    /// A plugin's files are replaced (`install` with `replace`).
    Replace,
    /// A plugin active on one site of a multisite is re-activated
    /// network-wide ([`PlanWarning::NetworkOnlyRestore`]).
    NetworkRestore,
}

impl Reason {
    /// The reason in words.
    pub fn text(self) -> &'static str {
        match self {
            Self::Switch => "switches an active sibling off",
            Self::NetworkSwitch => {
                "switches a sibling off beyond this site (network-wide on every site, or on \
                 other sites of the network)"
            }
            Self::Uninstall => "removes plugin data and files",
            Self::Reset => "removes plugin data and translations (files kept)",
            Self::Delete => "deletes plugin files (data kept)",
            Self::Replace => "replaces plugin files",
            Self::NetworkRestore => "re-activates a plugin network-wide",
        }
    }

    /// The reason's `--json` name.
    pub fn kind(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::NetworkSwitch => "network_switch",
            Self::Uninstall => "uninstall",
            Self::Reset => "reset",
            Self::Delete => "delete",
            Self::Replace => "replace",
            Self::NetworkRestore => "network_restore",
        }
    }

    /// Why `action` asks, if it does.
    ///
    /// An ownership repair never asks: it runs only as the site's identity,
    /// never as root (plan §6.8).
    ///
    /// # Arguments
    ///
    /// * `action` - A step's action
    fn of(action: &Action) -> Option<Self> {
        match action {
            Action::Deactivate {
                cause: Cause::Switch,
                scope: ActivationScope::Network,
                ..
            }
            | Action::DeactivateSubsite {
                cause: Cause::Switch,
                ..
            } => Some(Self::NetworkSwitch),
            Action::Deactivate {
                cause: Cause::Switch,
                ..
            } => Some(Self::Switch),
            Action::Uninstall { .. } => Some(Self::Uninstall),
            Action::Reset { .. } => Some(Self::Reset),
            Action::Delete { .. } => Some(Self::Delete),
            Action::Install {
                mode: InstallMode::Replace,
                ..
            } => Some(Self::Replace),
            _ => None,
        }
    }
}

/// What a plan changes, and why it asks first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    /// Items that change their site.
    pub changes: usize,
    /// Sites that change.
    pub sites: usize,
    /// Why it asks (sorted, each once).
    pub reasons: Vec<Reason>,
}

impl Confirmation {
    /// The changes `plan` makes and why they ask first; `None` when
    /// nothing asks (no reason, or nothing changes).
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan
    pub fn of<S>(plan: &BatchPlan<S>) -> Option<Self> {
        let mut changes = 0;
        let mut sites = 0;
        let mut reasons = Vec::new();
        for site in plan.sites() {
            let changed = changing_items(site);
            changes += changed;
            sites += usize::from(changed > 0);
            reasons.extend(site_reasons(site));
        }
        reasons.sort_unstable();
        reasons.dedup();
        (!reasons.is_empty()).then_some(Self {
            changes,
            sites,
            reasons,
        })
    }

    /// `Apply 3 changes on 2 sites (switches an active sibling off)?`,
    /// without the `[y/N]` hint.
    pub fn question(&self) -> String {
        format!(
            "Apply {} on {} ({})?",
            count(self.changes, "change"),
            count(self.sites, "site"),
            self.reasons_text()
        )
    }

    /// Why nobody could be asked: the error without a terminal.
    pub fn refusal(&self) -> String {
        format!(
            "this run needs a confirmation ({}), but stdin is not a terminal: pass -y to apply \
             it, or --dry-run to see the plan only",
            self.reasons_text()
        )
    }

    /// The reasons, comma-separated (`switches an active sibling off,
    /// deletes plugin files (data kept)`).
    pub fn reasons_text(&self) -> String {
        self.reasons
            .iter()
            .map(|reason| reason.text())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// How many of `site`'s items act with a step that changes the site.
///
/// # Arguments
///
/// * `site` - A site's plan
fn changing_items(site: &SitePlan) -> usize {
    site.items
        .iter()
        .enumerate()
        .filter(|(index, item)| {
            item.disposition == Disposition::Act
                && site.steps_of(*index).any(|step| step.action.mutates())
        })
        .count()
}

/// Why `site`'s steps and warnings ask first.
///
/// # Arguments
///
/// * `site` - A site's plan
fn site_reasons(site: &SitePlan) -> impl Iterator<Item = Reason> + '_ {
    let steps = site
        .steps
        .iter()
        .filter_map(|step| Reason::of(&step.action));
    let warnings = site.warnings.iter().filter_map(|warning| match warning {
        PlanWarning::NetworkOnlyRestore { .. } => Some(Reason::NetworkRestore),
        _ => None,
    });
    steps.chain(warnings)
}

/// What the flow does once the plan is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// `--dry-run`: stop after the plan.
    DryRun,
    /// Apply without asking: nothing asks, or `-y`.
    Apply,
    /// Ask first (refused with `confirmation_required` without a
    /// terminal).
    Ask(Confirmation),
}

impl Gate {
    /// The gate of a plan whose [`Confirmation`] is `confirmation`.
    ///
    /// # Arguments
    ///
    /// * `confirmation` - Why it asks, if it does
    /// * `dry_run` - `--dry-run`
    /// * `yes` - `-y`/`--yes`
    pub fn of(confirmation: Option<Confirmation>, dry_run: bool, yes: bool) -> Self {
        match confirmation {
            _ if dry_run => Self::DryRun,
            Some(confirmation) if !yes => Self::Ask(confirmation),
            _ => Self::Apply,
        }
    }
}

/// What to ask again once the plan is bound (plan P8.3, P8.6): the bound
/// plan's confirmation when it has a reason the confirmed one lacked
/// (`None` confirmed: nothing was asked, as nothing asked or `-y`), unless
/// `-y` (which confirms any reason).
///
/// # Arguments
///
/// * `confirmed` - What the user confirmed before binding, if anything
/// * `bound` - The bound plan's [`Confirmation`]
/// * `yes` - `-y`/`--yes`
pub fn reconfirm(
    confirmed: Option<&Confirmation>,
    bound: Option<Confirmation>,
    yes: bool,
) -> Option<Confirmation> {
    let bound = bound.filter(|_| !yes)?;
    let known = confirmed.map_or(&[][..], |confirmed| confirmed.reasons.as_slice());
    bound
        .reasons
        .iter()
        .any(|reason| !known.contains(reason))
        .then_some(bound)
}

#[cfg(test)]
mod tests;

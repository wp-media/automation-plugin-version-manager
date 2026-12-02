//! The planner (plan §6.3, §6.7 policies, §6.9): a pure function from a
//! request, the sites' reads and [`PluginHints`] to a [`BatchPlan`].
//!
//! Per site and plugin, the observed status picks the steps (plan §6.3's
//! table and §6.7's `--if-installed` table); then, in order:
//!
//! 1. two sources of one slug (`variant_conflict`);
//! 2. site gates: `--network` on a single site (every item, `invalid_input`),
//!    `DISALLOW_FILE_MODS`
//!    (`file_mods_disallowed`), no WordPress user for lifecycle commands
//!    (`wp_user_missing`, plan §6.16);
//! 3. siblings that conflict when active, wanted active in one request
//!    without `--keep-siblings` (activated, or already active and staying
//!    so), at least one activated on request (`variant_conflict`);
//! 4. family rules: a requested activation switches an active conflicting
//!    sibling off (unless `--keep-siblings`): in pass 1 when the
//!    activation is the item's first step, else right before it (install,
//!    reinstall, `reset --activate`: plan §6.3); notes on shared data and
//!    replaced variants;
//! 5. multisite rules (plan §6.11): a network-only plugin (its package's
//!    `Network` header, else the site's `PLUGIN_HEADERS` read) is
//!    activated with `--network` (a restore too, with a warning); before a
//!    removal, every other site of the network that activated the plugin
//!    on its own is deactivated there first (`--url=<subsite>`, pass 1,
//!    verified by `SUBSITE_ACTIVATIONS`), and so is the current site's own
//!    activation of a network-active plugin; a network activation of a
//!    family member switches its conflicting siblings off on the other
//!    sites that activated them on their own, and a switched network-active
//!    sibling off on this site too when it also activated it (plan §6.9);
//! 6. a removal that checks owner and group first (uninstall, delete,
//!    reinstall) whose owner pre-check ([`SiteInput::owners`], plan §6.5
//!    pass 0) found another owner is blocked (`ownership_unfixable`), so
//!    nothing of it runs; a pre-check not read yet is a pending read;
//! 7. packages the site cannot run (`Requires PHP` / `Requires at least`
//!    above the site's: `requirements_unmet`, checked again at bind for
//!    builds);
//! 8. order (`ops/order.rs`): deactivations, removals, installs,
//!    activations in dependency order (a cycle blocks its plugins), with
//!    pass-2 steps guarded by the family's pass-1 steps.
//!
//! What a plugin looks like on a site is never guessed: a lookup that is
//! not a unique regular plugin ([`Lookup`]) blocks it as `undetermined`, a
//! must-use plugin or drop-in as `unmanaged_plugin`, and a switch whose
//! sibling's state is undetermined blocks its item. Missing reads are
//! [`SitePlan::pending_reads`]: the caller reads them and plans again.
//!
//! A [`BatchPlan<Unbound>`] may wait for builds (plan D18); only
//! [`BatchPlan::bind`] makes the [`BatchPlan<Bound>`] that can be applied:
//!
//! ```compile_fail
//! use apvm_sites::ops::plan::{BatchPlan, Bound, Unbound};
//!
//! /// Stands for P6.2's apply, which takes only a bound plan.
//! fn apply(_plan: BatchPlan<Bound>) {}
//!
//! fn apply_unbound(plan: BatchPlan<Unbound>) {
//!     apply(plan); // error: expected `BatchPlan<Bound>`
//! }
//! ```
//!
//! ```
//! use apvm_sites::ops::plan::{BatchPlan, Bound, Unbound};
//!
//! fn apply(_plan: BatchPlan<Bound>) {}
//!
//! fn apply_bound(plan: BatchPlan<Unbound>) -> apvm_sites::Result<()> {
//!     apply(plan.bind(Vec::new())?);
//!     Ok(())
//! }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::num::NonZeroU64;

use super::model::{
    Action, Activation, BlockReason, Cause, Disposition, IfInstalled, Installed, Now,
    OperationKind, OperationRequest, OwnCheck, OwnerPrecheck, PackageSource, PendingReads, Phase,
    PlanFacts, PlanItem, PlanNote, PlanOptions, PlanUser, PlanWarning, PluginSelection,
    Requirement, SiblingReach, SiteInput, SitePlan, SkipReason, Step, SubsiteRef, Undetermined,
    VariantConflict, Verify,
};
use super::order::{self, DepInfo};
use super::report::SiteFailure;
use super::{variants, version};
use crate::error::{Error, Result};
use crate::hints::PluginHints;
use crate::package::{PluginPackage, VariantDetection};
use crate::problem::{Problem, quoted, quoted_clipped};
use crate::wp::{
    ActivationScope, DeactivateMode, InstallMode, Lookup, PluginList, PluginRow, PluginStatus,
    Slug, Subsite, SubsiteActivations,
};

/// A plan whose build sources are not built yet: it can be shown and
/// confirmed, not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unbound;

/// A plan with every package in hand: the only kind that can be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bound;

/// A package source of a plan, with its package once known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSource {
    /// As requested.
    source: PackageSource,
    /// Its slug.
    slug: Slug,
    /// The built package of a build source, once bound.
    built: Option<PluginPackage>,
}

impl PlannedSource {
    /// The source as requested.
    pub fn source(&self) -> &PackageSource {
        &self.source
    }

    /// The slug it installs to.
    pub fn slug(&self) -> &Slug {
        &self.slug
    }

    /// Its variant, if known ([`PackageSource::variant`]).
    pub fn variant(&self) -> Option<&str> {
        self.source.variant()
    }

    /// The package: a zip's, or a build's once bound.
    pub fn package(&self) -> Option<&PluginPackage> {
        match &self.source {
            PackageSource::Zip(package) => Some(package.as_ref()),
            PackageSource::Build { .. } => self.built.as_ref(),
        }
    }

    /// Whether it still waits for its build.
    pub fn is_pending(&self) -> bool {
        self.package().is_none()
    }
}

/// The plan of one operation on every site (plan §6.3); `S` is
/// [`Unbound`] or [`Bound`].
#[derive(Debug, Clone)]
pub struct BatchPlan<S> {
    /// The operation.
    kind: OperationKind,
    /// The install's sources (exact repeats dropped), by index.
    sources: Vec<PlannedSource>,
    /// The run options it was planned with (apply gates on them again).
    options: PlanOptions,
    /// One plan per site, in input order.
    sites: Vec<SitePlan>,
    /// Batch-level warnings.
    warnings: Vec<PlanWarning>,
    /// The hints it was planned with (families, for ordering at bind).
    hints: PluginHints,
    /// What each site's plan was finished from, to finish it again at bind.
    drafts: Vec<SiteDraft>,
    /// The targeted sites that failed their preflight (plan §4.4), so have
    /// no plan, in target order.
    failed: Vec<SiteFailure>,
    /// The WordPress user each planned site acts as, by site id (filled by
    /// [`SiteManager::plan`](crate::SiteManager::plan)).
    wp_users: BTreeMap<String, PlanUser>,
    /// Bound or not.
    state: PhantomData<S>,
}

impl<S> BatchPlan<S> {
    /// The operation.
    pub fn kind(&self) -> OperationKind {
        self.kind
    }

    /// The install's sources, by index ([`Action::Install`]'s `source`).
    pub fn sources(&self) -> &[PlannedSource] {
        &self.sources
    }

    /// The run options it was planned with: apply checks the fresh probe
    /// against them again (`DISALLOW_FILE_MODS`, plan §6.7).
    pub fn options(&self) -> PlanOptions {
        self.options
    }

    /// One plan per site, in input order.
    pub fn sites(&self) -> &[SitePlan] {
        &self.sites
    }

    /// Batch-level warnings.
    pub fn warnings(&self) -> &[PlanWarning] {
        &self.warnings
    }

    /// The targeted sites that failed their preflight (unreachable, a
    /// failed probe or read): they have no plan, and the run's report
    /// counts them as failed.
    pub fn failed(&self) -> &[SiteFailure] {
        &self.failed
    }

    /// The WordPress user `site`'s plugin changes act as, as its preflight
    /// probe found it (plan §6.16); `None` for a plan
    /// [`SiteManager::plan`](crate::SiteManager::plan) did not make, or a
    /// site it did not plan.
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    pub fn wp_user(&self, site: &str) -> Option<&PlanUser> {
        self.wp_users.get(site)
    }

    /// Whether any site's plan changes it (otherwise nothing needs a
    /// confirmation, a lock or an apply).
    pub fn mutates(&self) -> bool {
        self.sites.iter().any(SitePlan::mutates)
    }

    /// Whether every site's plan has all it needs
    /// ([`SitePlan::pending_reads`] empty); only a complete plan binds.
    pub fn is_complete(&self) -> bool {
        self.sites.iter().all(|site| site.pending_reads.is_empty())
    }
}

impl BatchPlan<Unbound> {
    /// The build sources that wait for their package.
    pub fn pending(&self) -> impl Iterator<Item = &PlannedSource> {
        self.sources.iter().filter(|source| source.is_pending())
    }

    /// The same plan, the ownership checks asked for (`apvm wp
    /// ownership`: items whose every step is [`Phase::Ownership`]) on the
    /// sites `off` names skipped ([`SkipReason::OwnershipOff`], their
    /// steps dropped), since those sites' `ownership` policy is `off` (plan
    /// §6.8): a site left without steps is reported with no connection, so
    /// no lock is taken. Run by
    /// [`SiteManager::plan`](crate::SiteManager::plan), which knows the
    /// policies; the executor still treats a policy turned `off` after the
    /// plan as not checked.
    ///
    /// # Arguments
    ///
    /// * `off` - Whether a site (by id) has the policy `off`
    pub(crate) fn skip_unchecked(mut self, off: impl Fn(&str) -> bool) -> Self {
        for draft in self.drafts.iter_mut().filter(|draft| off(&draft.site)) {
            let skipped: Vec<usize> = (0..draft.items.len())
                .filter(|index| only_ownership(draft, *index))
                .collect();
            for index in &skipped {
                if let Some(item) = draft.items.get_mut(*index) {
                    item.disposition = Disposition::Skipped(SkipReason::OwnershipOff);
                    drop_step_notes(&mut item.notes);
                }
            }
            draft.steps.retain(|step| !skipped.contains(&step.item));
        }
        self.sites = self
            .drafts
            .iter()
            .map(|draft| finish(draft, &self.sources, &self.hints))
            .collect();
        self
    }
    /// The same plan with `warnings` added to its batch-level warnings.
    ///
    /// # Arguments
    ///
    /// * `warnings` - Warnings found outside the planner (the preflight's)
    pub(crate) fn with_warnings(mut self, warnings: Vec<PlanWarning>) -> Self {
        self.warnings.extend(warnings);
        self
    }

    /// The same plan, recording the sites that failed their preflight.
    ///
    /// # Arguments
    ///
    /// * `failed` - The sites, in target order
    pub(crate) fn with_failed(mut self, failed: Vec<SiteFailure>) -> Self {
        self.failed = failed;
        self
    }

    /// The same plan, recording the WordPress user of each planned site.
    ///
    /// # Arguments
    ///
    /// * `users` - `(site id, user)` pairs
    pub(crate) fn with_wp_users(
        mut self,
        users: impl IntoIterator<Item = (String, PlanUser)>,
    ) -> Self {
        self.wp_users = users.into_iter().collect();
        self
    }

    /// Bind the built packages to the build sources (plan D18): each
    /// package must have a pending source's slug, and its declared variant
    /// when one was declared. The plans are then finished again with the
    /// packages' headers: activation order (`Requires Plugins`; a new cycle
    /// blocks its plugins) and requirements (a package the site cannot run
    /// blocks its item, `requirements_unmet`). On a multisite, a
    /// network-only package's activation becomes a network activation, with
    /// its `network_only_restore` warning and the switches of conflicting
    /// siblings on other sites it then needs (a sibling site whose URL
    /// cannot be passed blocks the item): a front end that confirmed before
    /// binding asks again for a reason binding added.
    ///
    /// # Arguments
    ///
    /// * `built` - One package per pending source, in any order (none for a
    ///   plan without build sources)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] naming every site with pending reads (the
    /// plan is not complete: read them and plan again), every package that
    /// matches no pending source of its slug and variant, and every source
    /// left without one.
    pub fn bind(mut self, built: Vec<PluginPackage>) -> Result<BatchPlan<Bound>> {
        let mut problems = incomplete_sites(&self.sites);
        if problems.is_empty() {
            problems = fill_sources(&mut self.sources, built);
        }
        if !problems.is_empty() {
            return Err(Error::InvalidInput {
                subject: "built packages".into(),
                problems,
            });
        }
        let mut sites = Vec::with_capacity(self.drafts.len());
        for draft in &mut self.drafts {
            refresh_sources(draft, &self.sources, &self.hints);
            sites.push(finish(draft, &self.sources, &self.hints));
        }
        Ok(BatchPlan {
            kind: self.kind,
            sources: self.sources,
            options: self.options,
            sites,
            warnings: self.warnings,
            hints: self.hints,
            drafts: self.drafts,
            failed: self.failed,
            wp_users: self.wp_users,
            state: PhantomData,
        })
    }
}

impl BatchPlan<Bound> {
    /// The package of source `index`, always present in a bound plan.
    ///
    /// # Arguments
    ///
    /// * `index` - An [`Action::Install`]'s `source`
    pub fn package(&self, index: usize) -> Option<&PluginPackage> {
        self.sources.get(index).and_then(PlannedSource::package)
    }
}

/// Plan `request` on `sites` (plan §6.3).
///
/// # Arguments
///
/// * `request` - What to do
/// * `options` - Run options that change what is allowed
/// * `hints` - What apvm knows about its plugins (families, variants)
/// * `sites` - What each reachable site reports, in target order
///
/// # Errors
///
/// [`Error::InvalidInput`] for a request no site can satisfy: no plugin or
/// source, an unknown `--project`, a build source its project does not
/// declare, a zip whose folder is not a slug.
pub fn plan(
    request: OperationRequest,
    options: PlanOptions,
    hints: &PluginHints,
    sites: &[SiteInput],
) -> Result<BatchPlan<Unbound>> {
    let kind = request.kind();
    let (op, sources) = split(request);
    check_selection(&op, hints)?;
    let check = check_sources(sources, &op, hints)?;
    let planned: Vec<PlannedSource> = check
        .kept
        .into_iter()
        .zip(check.slugs)
        .map(|(source, slug)| PlannedSource {
            source,
            slug,
            built: None,
        })
        .collect();
    let batch = Batch {
        op: &op,
        sources: &planned,
        source_conflicts: &check.conflicts,
        options,
        hints,
    };
    let drafts: Vec<SiteDraft> = sites.iter().map(|site| draft_site(&batch, site)).collect();
    let plans = drafts
        .iter()
        .map(|draft| finish(draft, &planned, hints))
        .collect();
    Ok(BatchPlan {
        kind,
        sources: planned,
        options,
        sites: plans,
        warnings: check.warnings,
        hints: hints.clone(),
        drafts,
        failed: Vec::new(),
        wp_users: BTreeMap::new(),
        state: PhantomData,
    })
}

/// An operation, as the planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    /// An install of the batch's sources.
    Install(InstallOp),
    /// A lifecycle verb on selected plugins.
    Lifecycle {
        /// The verb.
        verb: Verb,
        /// The selection.
        plugins: PluginSelection,
    },
}

/// An install's options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InstallOp {
    /// `--if-installed`.
    policy: IfInstalled,
    /// `--activate`.
    activate: Option<Activation>,
    /// Boot check after each activation.
    health_check: bool,
}

/// A lifecycle verb and its flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    /// `activate`.
    Activate {
        /// How.
        activation: Activation,
        /// Boot check after each activation.
        health_check: bool,
    },
    /// `deactivate`.
    Deactivate {
        /// `--no-load`.
        no_load: bool,
    },
    /// `uninstall`.
    Uninstall,
    /// `reset`.
    Reset {
        /// `--activate`.
        reactivate: bool,
        /// `--keep-siblings`.
        keep_siblings: bool,
    },
    /// `delete`.
    Delete,
    /// `ownership`.
    Ownership {
        /// `--fix`.
        fix: bool,
    },
}

impl Op {
    /// Whether an activation of a conflicting sibling keeps the others
    /// active: `Some(keep_siblings)` for verbs that may activate on request
    /// (`activate`, `install --activate`, `reset --activate`), `None` for
    /// those that never do.
    fn keep_siblings(&self) -> Option<bool> {
        match self {
            Self::Install(install) => install.activate.map(|a| a.keep_siblings),
            Self::Lifecycle {
                verb: Verb::Activate { activation, .. },
                ..
            } => Some(activation.keep_siblings),
            Self::Lifecycle {
                verb:
                    Verb::Reset {
                        reactivate: true,
                        keep_siblings,
                    },
                ..
            } => Some(*keep_siblings),
            Self::Lifecycle { .. } => None,
        }
    }

    /// Whether the request asks for network activation (`--network`).
    fn network(&self) -> bool {
        match self {
            Self::Install(install) => wants_network(install),
            Self::Lifecycle {
                verb: Verb::Activate { activation, .. },
                ..
            } => activation.network,
            Self::Lifecycle { .. } => false,
        }
    }
}

/// The batch-wide inputs of each site's plan.
struct Batch<'a> {
    /// The operation.
    op: &'a Op,
    /// The install's sources.
    sources: &'a [PlannedSource],
    /// Sources that install one slug together.
    source_conflicts: &'a BTreeMap<usize, VariantConflict>,
    /// Run options.
    options: PlanOptions,
    /// Plugin knowledge.
    hints: &'a PluginHints,
}

/// A site's plan before ordering, kept to finish it again at bind.
#[derive(Debug, Clone)]
struct SiteDraft {
    /// The site's id.
    site: String,
    /// The items, steps not ordered.
    items: Vec<PlanItem>,
    /// Every step, grouped by item.
    steps: Vec<Step>,
    /// Selection warnings.
    warnings: Vec<PlanWarning>,
    /// The site's facts.
    facts: PlanFacts,
    /// What each plugin in a step provides and requires.
    deps: BTreeMap<Slug, DepInfo>,
    /// The dependency slugs of the site's active plugins.
    active_provides: BTreeSet<Slug>,
    /// What the plan still needs to read.
    pending_reads: PendingReads,
    /// The data-sharing siblings named in shared-data notes that are
    /// active on the site, to settle the notes from the final steps.
    data_active: BTreeSet<Slug>,
    /// On a multisite with its `SUBSITE_ACTIVATIONS` read: what a network
    /// activation that binding reveals (a network-only build) needs to
    /// switch conflicting siblings off on other sites.
    network: Option<NetworkSiblings>,
}

/// What [`sibling_subsite_switches`] needs at bind: the site's input (its
/// `SUBSITE_ACTIVATIONS` read included) and the request's
/// `--keep-siblings`.
#[derive(Debug, Clone)]
struct NetworkSiblings {
    /// The site's input.
    input: SiteInput,
    /// [`Op::keep_siblings`].
    keep: Option<bool>,
}

/// One item while it is planned.
struct ItemDraft {
    /// The item.
    item: PlanItem,
    /// Its steps: phase, action, predicate.
    steps: Vec<(Phase, Action, Verify)>,
}

impl ItemDraft {
    /// Block the item for `reason` (dropping its steps and the notes that
    /// describe them), unless it is blocked already.
    ///
    /// # Arguments
    ///
    /// * `reason` - Why
    fn block(&mut self, reason: BlockReason) {
        if !matches!(self.item.disposition, Disposition::Blocked(_)) {
            self.block_over(reason);
        }
    }

    /// Block the item for `reason`, replacing any earlier disposition (an
    /// input error outranks what the site reports).
    ///
    /// # Arguments
    ///
    /// * `reason` - Why
    fn block_over(&mut self, reason: BlockReason) {
        self.item.disposition = Disposition::Blocked(reason);
        self.steps.clear();
        drop_step_notes(&mut self.item.notes);
    }

    /// Whether its steps will run.
    fn acts(&self) -> bool {
        self.item.disposition == Disposition::Act
    }

    /// Whether a step removes its plugin's data or files (uninstall,
    /// reset, delete; a reinstall's removal).
    fn removes(&self) -> bool {
        self.steps.iter().any(|(_, action, _)| {
            matches!(
                action,
                Action::Uninstall { .. } | Action::Reset { .. } | Action::Delete { .. }
            )
        })
    }

    /// The plugin whose removal checks owner and group first (uninstall,
    /// delete, a reinstall; plan §6.8), if a step does.
    fn owner_checked(&self) -> Option<&Slug> {
        self.steps.iter().find_map(|(_, action, _)| match action {
            Action::Own {
                slug,
                check: OwnCheck::OwnerGroup,
                ..
            } => Some(slug),
            _ => None,
        })
    }

    /// Its activation step's slug and cause, if any.
    fn activation(&self) -> Option<(&Slug, &Cause)> {
        self.steps.iter().find_map(|(_, action, _)| match action {
            Action::Activate { slug, cause, .. } => Some((slug, cause)),
            _ => None,
        })
    }

    /// Its activation step's slug, cause and scope, if any.
    fn activation_step(&self) -> Option<(Slug, Cause, ActivationScope)> {
        self.steps.iter().find_map(|(_, action, _)| match action {
            Action::Activate { slug, cause, scope } => Some((slug.clone(), cause.clone(), *scope)),
            _ => None,
        })
    }

    /// Whether the request wants its plugin active, and whether on request:
    /// an item that still acts and activates (requested unless it restores
    /// an earlier activation), or an item whose plugin is already active
    /// and stays so (not requested, nothing changes): `activate` of an
    /// active plugin, an install replacing an active one, or skipping or
    /// refusing it as already installed. Only meaningful for a request
    /// that may activate.
    fn wanted_active(&self) -> Option<(&Slug, bool)> {
        if let Some((slug, cause)) = self.activation().filter(|_| self.acts()) {
            return Some((slug, *cause == Cause::Requested));
        }
        let kept = matches!(
            self.item.disposition,
            Disposition::Act
                | Disposition::NoOp
                | Disposition::Skipped(SkipReason::AlreadyInstalled)
                | Disposition::Blocked(BlockReason::AlreadyInstalled)
        );
        let stays = kept
            && matches!(&self.item.now, Now::Installed(now) if now.status.is_active())
            && !self.steps.iter().any(|(_, action, _)| {
                matches!(
                    action,
                    Action::Deactivate { .. }
                        | Action::Uninstall { .. }
                        | Action::Delete { .. }
                        | Action::Reset { .. }
                )
            });
        stays.then_some((&self.item.slug, false))
    }

    /// Switch `sibling` off for this item's activation (plan §6.3, §6.9).
    /// When the activation is not the item's first step (install,
    /// reinstall, `reset --activate`), the switch runs right before it, in
    /// [`Phase::Activate`]: a failed earlier step leaves the sibling
    /// active, and a sibling sharing data stays loaded while the item's
    /// own uninstall routine runs (it keeps the data, as without
    /// `--activate`). A plain activation's switch runs in pass 1.
    ///
    /// # Arguments
    ///
    /// * `sibling` - The active sibling
    /// * `scope` - Where it is active
    fn add_switch(&mut self, sibling: Slug, scope: ActivationScope) {
        let (_, action, verify) = deactivate(&sibling, scope, DeactivateMode::Load, Cause::Switch);
        let activation = self
            .steps
            .iter()
            .position(|(_, action, _)| matches!(action, Action::Activate { .. }));
        match activation {
            Some(at) if at > 0 => self.steps.insert(at, (Phase::Activate, action, verify)),
            _ => self.steps.insert(0, (Phase::Deactivate, action, verify)),
        }
        let reach = SiblingReach::of(scope);
        self.item.notes.push(PlanNote::Switch { sibling, reach });
    }

    /// Whether a must-use plugin or drop-in may hide what it needs to
    /// know: it (blocked), the sibling it would switch off (blocked), or a
    /// sibling whose shared data its removal may take (a note).
    fn is_shadowed(&self) -> bool {
        let shared_data = self.item.notes.iter().any(|note| {
            matches!(
                note,
                PlanNote::SharedDataUnknown {
                    why: Undetermined::Shadowed,
                    ..
                }
            )
        });
        let Disposition::Blocked(BlockReason::Undetermined(why)) = &self.item.disposition else {
            return shared_data;
        };
        match why {
            Undetermined::Shadowed => true,
            Undetermined::Sibling { why, .. } => **why == Undetermined::Shadowed,
            _ => false,
        }
    }
}

/// Drop the notes that describe an item's steps (a switch, a sibling left
/// active next to its activation, what its removal does to shared data):
/// a blocked item runs none, so it carries none. What the site holds
/// ([`PlanNote::VariantReplaced`]) stays.
///
/// # Arguments
///
/// * `notes` - The item's notes
fn drop_step_notes(notes: &mut Vec<PlanNote>) {
    notes.retain(|note| !describes_steps(note));
}

/// Whether item `index` of `draft` acts and every step of it is an
/// ownership check asked for ([`Phase::Ownership`]).
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `index` - The item
fn only_ownership(draft: &SiteDraft, index: usize) -> bool {
    let acts = draft
        .items
        .get(index)
        .is_some_and(|item| item.disposition == Disposition::Act);
    let mut steps = draft.steps.iter().filter(|step| step.item == index);
    acts && steps.clone().next().is_some() && steps.all(|step| step.phase == Phase::Ownership)
}

/// Whether a note describes what an item's steps do, so it only holds
/// while the item acts.
///
/// # Arguments
///
/// * `note` - The note
fn describes_steps(note: &PlanNote) -> bool {
    // Exhaustive on purpose: a new note must decide.
    match note {
        PlanNote::Switch { .. }
        | PlanNote::SiblingStaysActive { .. }
        | PlanNote::SharedDataKept { .. }
        | PlanNote::SharedDataRemoved { .. }
        | PlanNote::SharedDataUnknown { .. }
        | PlanNote::SubsiteActivationsNotRestored { .. } => true,
        PlanNote::VariantReplaced { .. } => false,
    }
}

/// What a site reports for a slug.
#[derive(Debug, Clone)]
pub(crate) enum Observation<'a> {
    /// Not installed.
    Absent,
    /// A regular plugin apvm can name.
    Regular(&'a PluginRow),
    /// A must-use plugin or drop-in.
    Unmanaged(&'a PluginRow),
    /// The report cannot tell.
    Undetermined(Undetermined),
}

/// Split a request into the planner's operation and the install's sources.
///
/// # Arguments
///
/// * `request` - The request
fn split(request: OperationRequest) -> (Op, Vec<PackageSource>) {
    let lifecycle = |verb, plugins| Op::Lifecycle { verb, plugins };
    match request {
        OperationRequest::Install {
            sources,
            policy,
            activate,
            health_check,
        } => {
            let op = InstallOp {
                policy,
                activate,
                health_check,
            };
            (Op::Install(op), sources)
        }
        OperationRequest::Activate {
            plugins,
            activation,
            health_check,
        } => {
            let verb = Verb::Activate {
                activation,
                health_check,
            };
            (lifecycle(verb, plugins), Vec::new())
        }
        OperationRequest::Deactivate { plugins, no_load } => {
            (lifecycle(Verb::Deactivate { no_load }, plugins), Vec::new())
        }
        OperationRequest::Uninstall { plugins } => {
            (lifecycle(Verb::Uninstall, plugins), Vec::new())
        }
        OperationRequest::Reset {
            plugins,
            reactivate,
            keep_siblings,
        } => {
            let verb = Verb::Reset {
                reactivate,
                keep_siblings,
            };
            (lifecycle(verb, plugins), Vec::new())
        }
        OperationRequest::Delete { plugins } => (lifecycle(Verb::Delete, plugins), Vec::new()),
        OperationRequest::Ownership { plugins, fix } => {
            (lifecycle(Verb::Ownership { fix }, plugins), Vec::new())
        }
    }
}

/// Refuse a selection no site can satisfy: no slug, an unknown project.
///
/// # Arguments
///
/// * `op` - The operation
/// * `hints` - Plugin knowledge
fn check_selection(op: &Op, hints: &PluginHints) -> Result<()> {
    let problem = match op {
        Op::Lifecycle {
            plugins: PluginSelection::Slugs(slugs),
            ..
        } if slugs.is_empty() => Problem::new("plugins", "select at least one plugin"),
        Op::Lifecycle {
            plugins: PluginSelection::Project(name),
            ..
        } if hints.project(name).is_none() => Problem::new(
            "project",
            format!("unknown apvm project {}", quoted_clipped(name)),
        ),
        _ => return Ok(()),
    };
    Err(invalid_request(vec![problem]))
}

/// Check an install's sources: at least one; each a slug; each build
/// declared by its project; repeats and conflicts per
/// [`variants::source_check`].
///
/// # Arguments
///
/// * `sources` - The sources
/// * `op` - The operation (only an install has sources)
/// * `hints` - Plugin knowledge
fn check_sources(
    sources: Vec<PackageSource>,
    op: &Op,
    hints: &PluginHints,
) -> Result<variants::SourceCheck> {
    if !matches!(op, Op::Install(_)) {
        return Ok(variants::SourceCheck::default());
    }
    if sources.is_empty() {
        let problem = Problem::new("sources", "give at least one package");
        return Err(invalid_request(vec![problem]));
    }
    let mut problems = Vec::new();
    let mut slugs = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let location = format!("sources[{index}]");
        match source.slug() {
            Ok(slug) => slugs.push(slug),
            Err(error) => problems.push(Problem::new(location.clone(), error.to_string())),
        }
        if let Err(message) = declared_build(source, hints) {
            problems.push(Problem::new(location, message));
        }
    }
    if !problems.is_empty() {
        return Err(invalid_request(problems));
    }
    Ok(variants::source_check(sources, slugs))
}

/// Check that a build source is what its project declares: the project
/// installs the slug, and the variant is one of the slug's (none for a slug
/// without variants). A zip passes.
///
/// # Arguments
///
/// * `source` - The source
/// * `hints` - Plugin knowledge
///
/// # Errors
///
/// Why it is not declared.
fn declared_build(source: &PackageSource, hints: &PluginHints) -> std::result::Result<(), String> {
    let PackageSource::Build {
        project,
        slug,
        variant,
    } = source
    else {
        return Ok(());
    };
    let Some(hint) = hints.project(project) else {
        return Err(format!("unknown apvm project {}", quoted_clipped(project)));
    };
    let Some(plugin) = hint.plugin(slug.as_str()) else {
        return Err(format!(
            "project {} does not install {}",
            quoted(project),
            quoted(slug.as_str())
        ));
    };
    let names: Vec<&str> = plugin.variants.iter().map(|v| v.name.as_str()).collect();
    match variant.as_deref() {
        None if names.is_empty() => Ok(()),
        Some(name) if names.contains(&name) => Ok(()),
        None => Err(format!("needs a variant: one of {}", names.join(", "))),
        Some(name) => Err(format!(
            "{} has no variant {} installing to {}",
            quoted(project),
            quoted_clipped(name),
            quoted(slug.as_str())
        )),
    }
}

/// The error of a request no site can satisfy.
///
/// # Arguments
///
/// * `problems` - What is wrong
fn invalid_request(problems: Vec<Problem>) -> Error {
    Error::InvalidInput {
        subject: "operation request".into(),
        problems,
    }
}

/// Plan one site, up to (not including) ordering.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
fn draft_site(batch: &Batch<'_>, input: &SiteInput) -> SiteDraft {
    let (mut items, mut warnings) = match batch.op {
        Op::Install(install) => (install_items(batch, install, input), Vec::new()),
        Op::Lifecycle { verb, plugins } => {
            let (slugs, warnings) = select(plugins, batch.hints, input);
            let items = slugs
                .into_iter()
                .map(|slug| lifecycle_item(*verb, input, slug))
                .collect();
            (items, warnings)
        }
    };
    block_source_conflicts(batch, &mut items);
    apply_gates(batch, &input.facts, &mut items);
    block_sibling_conflicts(batch, &mut items);
    add_switches(batch, input, &mut items);
    add_shared_data_notes(batch, input, &mut items);
    let (multisite, multisite_warnings) = multisite_rules(batch, input, &mut items);
    warnings.extend(multisite_warnings);
    block_foreign_owners(input, &mut items);
    warnings.extend(no_load_warnings(input, &items));
    let regular = input.regular.is_none() && items.iter().any(ItemDraft::is_shadowed);
    let steps: Vec<Step> = items
        .iter()
        .enumerate()
        .flat_map(|(index, draft)| {
            draft.steps.iter().map(move |(phase, action, verify)| {
                Step::new(index, *phase, action.clone(), *verify)
            })
        })
        .collect();
    let deps = dependencies(batch.sources, input, &items, &steps);
    let data_active = data_siblings_active(input, &items);
    let pending_reads = PendingReads {
        requires: missing_requires(input, &items, &steps),
        regular,
        headers: multisite.headers,
        subsites: multisite.subsites,
        owners: missing_owners(input, &items),
        variants: missing_variants(batch, input, &items),
    };
    SiteDraft {
        site: input.site.clone(),
        items: items.into_iter().map(|draft| draft.item).collect(),
        steps,
        warnings,
        facts: input.facts.clone(),
        deps,
        active_provides: active_provides(&input.plugins),
        pending_reads,
        data_active,
        network: network_siblings_at_bind(batch, input),
    }
}

/// What a multisite draft keeps for [`refresh_sources`]: the site's input
/// once its `SUBSITE_ACTIVATIONS` read is in, and `--keep-siblings`.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
fn network_siblings_at_bind(batch: &Batch<'_>, input: &SiteInput) -> Option<NetworkSiblings> {
    (input.facts.multisite && input.subsites.is_some()).then(|| NetworkSiblings {
        input: input.clone(),
        keep: batch.op.keep_siblings(),
    })
}

/// Block each acting item whose removal the owner pre-check says cannot
/// succeed ([`OwnerPrecheck::Foreign`], plan §6.5 pass 0): nothing of it
/// runs, so an active plugin is not deactivated for a removal that would
/// then fail `ownership_unfixable`.
///
/// # Arguments
///
/// * `input` - What the site reports (its owner pre-checks)
/// * `items` - The site's items
fn block_foreign_owners(input: &SiteInput, items: &mut [ItemDraft]) {
    for item in items.iter_mut().filter(|item| item.acts()) {
        let foreign = match item.owner_checked().and_then(|slug| input.owners.get(slug)) {
            Some(OwnerPrecheck::Foreign(message)) => message.clone(),
            _ => continue,
        };
        item.block(BlockReason::OwnershipUnfixable(foreign));
    }
}

/// The acting items' plugins whose removal checks owner and group first
/// and whose owner pre-check has not been read ([`PendingReads::owners`]),
/// in item order.
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `items` - The site's items
fn missing_owners(input: &SiteInput, items: &[ItemDraft]) -> Vec<Slug> {
    items
        .iter()
        .filter(|item| item.acts())
        .filter_map(ItemDraft::owner_checked)
        .filter(|slug| !input.owners.contains_key(*slug))
        .cloned()
        .collect()
}

/// The installed plugins of an install's items whose hint declares
/// variants and whose variant has not been read
/// ([`PendingReads::variants`]), in item order. Other operations never
/// read them: only an install's plan depends on the variant (the
/// replacement note, plan §6.9), and each read is a round trip per site.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs (the operation, the hints)
/// * `input` - What the site reports
/// * `items` - The site's items
fn missing_variants(batch: &Batch<'_>, input: &SiteInput, items: &[ItemDraft]) -> Vec<Slug> {
    if !matches!(batch.op, Op::Install(_)) {
        return Vec::new();
    }
    let mut slugs: Vec<Slug> = Vec::new();
    for item in items {
        let slug = &item.item.slug;
        let has_variants = batch
            .hints
            .plugin(slug.as_str())
            .is_some_and(|hint| !hint.variants.is_empty());
        let installed = matches!(item.item.now, Now::Installed(_));
        if installed && has_variants && !input.variants.contains_key(slug) && !slugs.contains(slug)
        {
            slugs.push(slug.clone());
        }
    }
    slugs
}

/// A warning for each `--no-load` deactivation of an acting item whose
/// WP-CLI name other plugins share (in the plugin list or the
/// `REGULAR_PLUGINS` read, [`PluginList::sharing_wp_cli_name`]):
/// `--skip-plugins=<name>` skips them too.
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `items` - The site's items
fn no_load_warnings(input: &SiteInput, items: &[ItemDraft]) -> Vec<PlanWarning> {
    let regular = input.regular.as_ref();
    let deactivated = items
        .iter()
        .filter(|item| item.acts())
        .flat_map(|item| &item.steps)
        .filter_map(|(_, action, _)| match action {
            Action::Deactivate {
                slug,
                mode: DeactivateMode::NoLoad,
                ..
            } => Some(slug),
            _ => None,
        });
    let mut warnings = Vec::new();
    for slug in deactivated {
        let Some(target) = input
            .plugins
            .resolve(slug)
            .or_else(|| regular.and_then(|list| list.resolve(slug)))
        else {
            continue;
        };
        let mut files: Vec<String> = [Some(&input.plugins), regular]
            .into_iter()
            .flatten()
            .flat_map(|list| list.sharing_wp_cli_name(&target))
            .map(|row| quoted(row.file()))
            .collect();
        files.sort();
        files.dedup();
        if !files.is_empty() {
            warnings.push(PlanWarning::NoLoadSkipsOthers {
                slug: slug.clone(),
                name: target.wp_cli_name().clone(),
                files,
            });
        }
    }
    warnings
}

/// The siblings named in `SharedDataKept`/`SharedDataRemoved` notes that
/// are active on the site.
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `items` - The site's items
fn data_siblings_active(input: &SiteInput, items: &[ItemDraft]) -> BTreeSet<Slug> {
    items
        .iter()
        .flat_map(|item| item.item.notes.iter())
        .filter_map(|note| match note {
            PlanNote::SharedDataKept { sibling } | PlanNote::SharedDataRemoved { sibling } => {
                Some(sibling)
            }
            _ => None,
        })
        .filter(|sibling| matches!(sibling_state(input, sibling), SiblingState::Active(_)))
        .cloned()
        .collect()
}

/// Settle the shared-data notes from the steps that will run: a sibling
/// stays loaded (data kept) when it is active and no pass-1 step
/// deactivates it, e.g. after a dependency cycle dropped that step.
///
/// # Arguments
///
/// * `items` - The site's items
/// * `steps` - The sequenced steps
/// * `active` - The data-sharing siblings active on the site
fn settle_shared_data_notes(items: &mut [PlanItem], steps: &[Step], active: &BTreeSet<Slug>) {
    let deactivated: BTreeSet<&Slug> = steps
        .iter()
        .filter(|step| step.phase == Phase::Deactivate)
        .map(|step| step.action.slug())
        .collect();
    for note in items.iter_mut().flat_map(|item| item.notes.iter_mut()) {
        let sibling = match note {
            PlanNote::SharedDataKept { sibling } | PlanNote::SharedDataRemoved { sibling } => {
                sibling.clone()
            }
            _ => continue,
        };
        let stays = active.contains(&sibling) && !deactivated.contains(&sibling);
        *note = variants::shared_data_note(sibling, stays);
    }
}

/// The installed plugins whose `Requires Plugins` orders the steps (those
/// activated, and those deactivated in pass 1) and that the site's input
/// lacks; a package's come from its headers.
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `items` - The site's items
/// * `steps` - The site's steps
fn missing_requires(input: &SiteInput, items: &[ItemDraft], steps: &[Step]) -> Vec<Slug> {
    let installs = |item: usize| items.get(item).is_some_and(|i| i.item.source.is_some());
    let slugs: BTreeSet<&Slug> = steps
        .iter()
        .filter(|step| match &step.action {
            Action::Deactivate { .. } => step.phase == Phase::Deactivate,
            Action::Activate { .. } => !installs(step.item),
            _ => false,
        })
        .map(|step| step.action.slug())
        .filter(|slug| !input.requires.contains_key(*slug))
        .collect();
    slugs.into_iter().cloned().collect()
}

/// The plugins a lifecycle selection names on a site, and what the user
/// should know about the selection there (plan §4.3, D11).
///
/// # Arguments
///
/// * `plugins` - The selection
/// * `hints` - Plugin knowledge
/// * `input` - What the site reports
pub(crate) fn select(
    plugins: &PluginSelection,
    hints: &PluginHints,
    input: &SiteInput,
) -> (Vec<Slug>, Vec<PlanWarning>) {
    let mut warnings = Vec::new();
    let slugs = match plugins {
        PluginSelection::Slugs(slugs) => slugs.clone(),
        PluginSelection::Project(name) => hints
            .project(name)
            .into_iter()
            .flat_map(|project| project.slugs())
            .filter_map(|slug| Slug::new(slug).ok())
            .filter(|slug| !matches!(observe(input, slug), Observation::Absent))
            .collect(),
        PluginSelection::All { exclude } => select_all(exclude, input, &mut warnings),
    };
    let slugs = unique(slugs);
    if slugs.is_empty() && !matches!(plugins, PluginSelection::Slugs(_)) {
        warnings.push(PlanWarning::NothingSelected);
    }
    (slugs, warnings)
}

/// `--all [--exclude …]`: every regular plugin apvm can name, reporting the
/// rest instead of skipping them silently.
///
/// # Arguments
///
/// * `exclude` - The slugs left out
/// * `input` - What the site reports
/// * `warnings` - Where to report
fn select_all(exclude: &[Slug], input: &SiteInput, warnings: &mut Vec<PlanWarning>) -> Vec<Slug> {
    let list = &input.plugins;
    let mut all = Vec::new();
    // WP-CLI names of the rows left out: an `--exclude` of one is not
    // "not installed".
    let mut dropped = BTreeSet::new();
    for row in list.rows() {
        match pick_for_all(list, row) {
            AllPick::Selected(slug) => all.push(slug),
            AllPick::NotRegular => {}
            AllPick::UnknownStatus(status) => {
                dropped.insert(row.fetch_name());
                warnings.push(PlanWarning::UnknownStatus {
                    file: quoted(row.file()),
                    status: status.to_string(),
                });
            }
            AllPick::Unnameable => {
                dropped.insert(row.fetch_name());
                warnings.push(PlanWarning::Unmanageable {
                    file: quoted(row.file()),
                });
            }
        }
    }
    if list.unnamed() > 0 {
        warnings.push(PlanWarning::UnreadableRows {
            count: list.unnamed(),
        });
    }
    for slug in unique(exclude.to_vec()) {
        if !all.contains(&slug) && !dropped.contains(slug.as_str()) {
            warnings.push(PlanWarning::ExcludedNotSelected { slug });
        }
    }
    all.retain(|slug| !exclude.contains(slug));
    all
}

/// What `--all` makes of one row of a site's list (plan D11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AllPick<'a> {
    /// A regular plugin apvm names by this slug.
    Selected(Slug),
    /// A must-use plugin or drop-in: never part of `--all`.
    NotRegular,
    /// A status this build does not know (raw): it cannot be selected.
    UnknownStatus(&'a str),
    /// A regular plugin apvm cannot name in a command
    /// ([`PluginList::slug_of`]): it cannot be selected.
    Unnameable,
}

/// What `--all` makes of `row`.
///
/// # Arguments
///
/// * `list` - The site's list
/// * `row` - A row of `list`
pub(crate) fn pick_for_all<'a>(list: &PluginList, row: &'a PluginRow) -> AllPick<'a> {
    match row.status() {
        PluginStatus::Unknown(status) => AllPick::UnknownStatus(status),
        PluginStatus::MustUse | PluginStatus::Dropin => AllPick::NotRegular,
        _ => list
            .slug_of(row)
            .map_or(AllPick::Unnameable, AllPick::Selected),
    }
}

/// `slugs` without repeats, first occurrence kept.
///
/// # Arguments
///
/// * `slugs` - The slugs
fn unique(slugs: Vec<Slug>) -> Vec<Slug> {
    let mut seen = BTreeSet::new();
    slugs
        .into_iter()
        .filter(|slug| seen.insert(slug.clone()))
        .collect()
}

/// What `input` reports for `slug` (plan §9: never "absent" by guess).
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `slug` - The plugin
pub(crate) fn observe<'a>(input: &'a SiteInput, slug: &Slug) -> Observation<'a> {
    match input.plugins.find(slug) {
        Lookup::Absent => Observation::Absent,
        Lookup::Found(row) => classify(&input.plugins, row, slug),
        Lookup::Shadowed { by } => shadowed(input, by, slug),
        Lookup::Unreadable { .. } => Observation::Undetermined(Undetermined::Unreadable),
        _ => Observation::Undetermined(Undetermined::Ambiguous),
    }
}

/// A found row: unmanaged, of an unknown status, a regular plugin apvm can
/// name, or one it cannot.
///
/// # Arguments
///
/// * `list` - The list it was found in
/// * `row` - The row
/// * `slug` - The slug looked up
fn classify<'a>(list: &'a PluginList, row: &'a PluginRow, slug: &Slug) -> Observation<'a> {
    match row.status() {
        PluginStatus::MustUse | PluginStatus::Dropin => Observation::Unmanaged(row),
        PluginStatus::Unknown(status) => {
            Observation::Undetermined(Undetermined::UnknownStatus(status.clone()))
        }
        _ if list.resolve(slug).is_some() => Observation::Regular(row),
        _ => Observation::Undetermined(Undetermined::Unnameable),
    }
}

/// A lookup a must-use plugin or drop-in (`by`) may hide, resolved with the
/// site's `REGULAR_PLUGINS` read when there is one. With nothing regular
/// behind it, a must-use plugin or drop-in of that very name is what the
/// user named (unmanaged).
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `by` - The row that may hide the plugin
/// * `slug` - The slug looked up
fn shadowed<'a>(input: &'a SiteInput, by: &'a PluginRow, slug: &Slug) -> Observation<'a> {
    let Some(regular) = &input.regular else {
        return Observation::Undetermined(Undetermined::Shadowed);
    };
    match regular.find_regular(slug) {
        Lookup::Found(row) => classify(regular, row, slug),
        Lookup::Absent => match by.status() {
            PluginStatus::Unknown(status) => {
                Observation::Undetermined(Undetermined::UnknownStatus(status.clone()))
            }
            _ if by.name() == slug.as_str() => Observation::Unmanaged(by),
            _ => Observation::Absent,
        },
        Lookup::Unreadable { .. } => Observation::Undetermined(Undetermined::Unreadable),
        _ => Observation::Undetermined(Undetermined::Ambiguous),
    }
}

/// What the site has now, for the plan's "NOW" column.
///
/// # Arguments
///
/// * `observation` - What the site reports
/// * `input` - What the site reports (variants)
/// * `slug` - The plugin
fn now_of(observation: &Observation<'_>, input: &SiteInput, slug: &Slug) -> Now {
    match observation {
        Observation::Absent => Now::Absent,
        Observation::Regular(row) | Observation::Unmanaged(row) => Now::Installed(Installed {
            status: row.status().clone(),
            version: row.version().map(str::to_string),
            file: row.file().to_string(),
            variant: input.variants.get(slug).cloned(),
        }),
        Observation::Undetermined(_) => Now::Undetermined,
    }
}

/// A new item for `slug`, before its steps are chosen.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `source` - The package it installs
/// * `now` - What the site has
fn new_item(slug: Slug, source: Option<usize>, now: Now) -> ItemDraft {
    ItemDraft {
        item: PlanItem {
            slug,
            source,
            now,
            disposition: Disposition::Act,
            notes: Vec::new(),
        },
        steps: Vec::new(),
    }
}

/// Settle an item by its observation: unmanaged and undetermined plugins
/// are blocked; otherwise `plan_for` chooses from the status (`None` =
/// absent).
///
/// # Arguments
///
/// * `item` - The item
/// * `observation` - What the site reports
/// * `plan_for` - The verb's table
fn settle(
    mut item: ItemDraft,
    observation: Observation<'_>,
    plan_for: impl FnOnce(Option<&PluginStatus>) -> Outcome,
) -> ItemDraft {
    let outcome = match observation {
        Observation::Unmanaged(row) => {
            Outcome::Blocked(BlockReason::Unmanaged(row.status().clone()))
        }
        Observation::Undetermined(why) => Outcome::Blocked(BlockReason::Undetermined(why)),
        Observation::Absent => plan_for(None),
        Observation::Regular(row) => plan_for(Some(row.status())),
    };
    match outcome {
        Outcome::Steps(steps) => item.steps = steps,
        Outcome::NoOp => item.item.disposition = Disposition::NoOp,
        Outcome::Skipped(reason) => item.item.disposition = Disposition::Skipped(reason),
        Outcome::Blocked(reason) => item.block(reason),
    }
    item
}

/// What a verb's table says for a status.
enum Outcome {
    /// Run these steps.
    Steps(Vec<(Phase, Action, Verify)>),
    /// Already done.
    NoOp,
    /// Skipped on purpose.
    Skipped(SkipReason),
    /// Not attempted.
    Blocked(BlockReason),
}

/// The item of a lifecycle verb on `slug` (plan §6.3's table).
///
/// # Arguments
///
/// * `verb` - The verb
/// * `input` - What the site reports
/// * `slug` - The plugin
fn lifecycle_item(verb: Verb, input: &SiteInput, slug: Slug) -> ItemDraft {
    let observation = observe(input, &slug);
    let item = new_item(slug.clone(), None, now_of(&observation, input, &slug));
    settle(item, observation, |status| match status {
        None => absent_lifecycle(verb),
        Some(status) => installed_lifecycle(verb, &slug, ActivationScope::of(status)),
    })
}

/// A lifecycle verb on a plugin that is not installed.
///
/// # Arguments
///
/// * `verb` - The verb
fn absent_lifecycle(verb: Verb) -> Outcome {
    match verb {
        Verb::Activate { .. } | Verb::Reset { .. } => Outcome::Blocked(BlockReason::NotInstalled),
        Verb::Deactivate { .. } | Verb::Uninstall | Verb::Delete | Verb::Ownership { .. } => {
            Outcome::Skipped(SkipReason::NotInstalled)
        }
    }
}

/// A lifecycle verb on an installed regular plugin.
///
/// # Arguments
///
/// * `verb` - The verb
/// * `slug` - The plugin
/// * `active` - Where it is active (`None`: inactive)
fn installed_lifecycle(verb: Verb, slug: &Slug, active: Option<ActivationScope>) -> Outcome {
    match verb {
        Verb::Activate {
            activation,
            health_check,
        } => match active {
            // `--network` over a site activation widens it (WP-CLI
            // network-activates it, dropping the site's own entry).
            Some(ActivationScope::Site) if activation.network => Outcome::Steps(activate(
                slug,
                ActivationScope::Network,
                Cause::Requested,
                health_check,
            )),
            Some(_) => Outcome::NoOp,
            None => Outcome::Steps(activate(
                slug,
                requested_scope(activation),
                Cause::Requested,
                health_check,
            )),
        },
        Verb::Deactivate { no_load } => match active {
            None => Outcome::NoOp,
            Some(scope) => {
                let mode = if no_load {
                    DeactivateMode::NoLoad
                } else {
                    DeactivateMode::Load
                };
                Outcome::Steps(vec![deactivate(slug, scope, mode, Cause::Requested)])
            }
        },
        Verb::Uninstall => Outcome::Steps(removal(
            slug,
            active,
            Action::Uninstall { slug: slug.clone() },
        )),
        Verb::Delete => {
            Outcome::Steps(removal(slug, active, Action::Delete { slug: slug.clone() }))
        }
        Verb::Reset { reactivate, .. } => Outcome::Steps(reset(slug, active, reactivate)),
        Verb::Ownership { fix } => {
            Outcome::Steps(vec![own(slug, OwnCheck::Full, fix, Phase::Ownership)])
        }
    }
}

/// The steps of a reset: pass 1 if active, `uninstall --skip-delete`, and
/// with `--activate` an activation: in the scope it had, restoring it (no
/// switch) when it was active; else a site activation on request (it may
/// switch a sibling off, plan §6.9).
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `active` - Where it is active
/// * `reactivate` - `--activate`
fn reset(
    slug: &Slug,
    active: Option<ActivationScope>,
    reactivate: bool,
) -> Vec<(Phase, Action, Verify)> {
    let mut steps: Vec<_> = active
        .map(|scope| deactivate(slug, scope, DeactivateMode::Load, Cause::Requested))
        .into_iter()
        .collect();
    steps.push((
        Phase::Remove,
        Action::Reset { slug: slug.clone() },
        Verify::Inactive,
    ));
    if reactivate {
        let (scope, cause) = match active {
            Some(scope) => (scope, Cause::Restore),
            None => (ActivationScope::Site, Cause::Requested),
        };
        steps.extend(activate(slug, scope, cause, true));
    }
    steps
}

/// The steps of a two-phase removal (plan §6.5): pass 1 deactivates an
/// active plugin; pass 2 checks owner and group, then removes.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `active` - Where it is active
/// * `remove` - The removal (`Uninstall` or `Delete`)
fn removal(
    slug: &Slug,
    active: Option<ActivationScope>,
    remove: Action,
) -> Vec<(Phase, Action, Verify)> {
    let mut steps: Vec<_> = active
        .map(|scope| deactivate(slug, scope, DeactivateMode::Load, Cause::Requested))
        .into_iter()
        .collect();
    steps.push(own(slug, OwnCheck::OwnerGroup, true, Phase::Remove));
    steps.push((Phase::Remove, remove, Verify::Absent));
    steps
}

/// The items of an install, one per source (plan §6.7).
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `install` - The install's options
/// * `input` - What the site reports
fn install_items(batch: &Batch<'_>, install: &InstallOp, input: &SiteInput) -> Vec<ItemDraft> {
    batch
        .sources
        .iter()
        .enumerate()
        .map(|(index, source)| install_item(install, input, index, source))
        .collect()
}

/// The item installing source `index`, with a note when it replaces
/// another variant.
///
/// # Arguments
///
/// * `install` - The install's options
/// * `input` - What the site reports
/// * `index` - The source's index
/// * `source` - The source
fn install_item(
    install: &InstallOp,
    input: &SiteInput,
    index: usize,
    source: &PlannedSource,
) -> ItemDraft {
    let slug = source.slug().clone();
    let observation = observe(input, &slug);
    let now = now_of(&observation, input, &slug);
    let mut item = new_item(slug.clone(), Some(index), now);
    if let Now::Installed(installed) = &item.item.now {
        let note = variants::variant_replaced(
            installed.variant.as_ref(),
            installed.version.as_deref(),
            source.variant(),
            package_version(source),
        );
        item.item.notes.extend(note);
    }
    settle(item, observation, |status| {
        install_outcome(install, &slug, index, status)
    })
}

/// The `--if-installed` table (plan §6.7) for a status (`None`: absent).
///
/// # Arguments
///
/// * `install` - The install's options
/// * `slug` - The plugin
/// * `source` - The package's index
/// * `status` - The observed status
fn install_outcome(
    install: &InstallOp,
    slug: &Slug,
    source: usize,
    status: Option<&PluginStatus>,
) -> Outcome {
    let Some(status) = status else {
        let mut steps = fresh_install(slug, source);
        steps.extend(requested_activation(install, slug));
        return Outcome::Steps(steps);
    };
    let active = ActivationScope::of(status);
    match install.policy {
        IfInstalled::Fail => Outcome::Blocked(BlockReason::AlreadyInstalled),
        IfInstalled::Skip => Outcome::Skipped(SkipReason::AlreadyInstalled),
        IfInstalled::Replace => {
            let action = Action::Install {
                slug: slug.clone(),
                source,
                mode: InstallMode::Replace,
            };
            let mut steps = vec![
                (Phase::Install, action, Verify::Installed(active)),
                own(slug, OwnCheck::Full, true, Phase::Install),
            ];
            match active {
                None => steps.extend(requested_activation(install, slug)),
                // `--network` over a site activation widens it, as
                // `activate --network` does (WP-CLI drops the site's entry).
                Some(ActivationScope::Site) if wants_network(install) => {
                    steps.extend(activate(
                        slug,
                        ActivationScope::Network,
                        Cause::Requested,
                        install.health_check,
                    ));
                }
                Some(_) => {}
            }
            Outcome::Steps(steps)
        }
        IfInstalled::Reinstall => Outcome::Steps(reinstall(install, slug, source, active)),
    }
}

/// The steps of a reinstall: pass 1 if active, owner/group check,
/// uninstall, fresh install, and an activation: restored when it was
/// active (in the same scope, no switch), else as `--activate` asks. A
/// site activation with `--network` is widened on request instead (its
/// switches apply, as `activate --network`'s do).
///
/// # Arguments
///
/// * `install` - The install's options
/// * `slug` - The plugin
/// * `source` - The package's index
/// * `active` - Where it is active
fn reinstall(
    install: &InstallOp,
    slug: &Slug,
    source: usize,
    active: Option<ActivationScope>,
) -> Vec<(Phase, Action, Verify)> {
    let mut steps: Vec<_> = active
        .map(|scope| deactivate(slug, scope, DeactivateMode::Load, Cause::Reinstall))
        .into_iter()
        .collect();
    steps.push(own(slug, OwnCheck::OwnerGroup, true, Phase::Remove));
    steps.push((
        Phase::Remove,
        Action::Uninstall { slug: slug.clone() },
        Verify::Absent,
    ));
    steps.extend(fresh_install(slug, source));
    match active {
        Some(ActivationScope::Site) if wants_network(install) => steps.extend(activate(
            slug,
            ActivationScope::Network,
            Cause::Requested,
            install.health_check,
        )),
        Some(scope) => steps.extend(activate(slug, scope, Cause::Restore, install.health_check)),
        None => steps.extend(requested_activation(install, slug)),
    }
    steps
}

/// Whether the install asks for network activation (`--activate --network`).
///
/// # Arguments
///
/// * `install` - The install's options
fn wants_network(install: &InstallOp) -> bool {
    install.activate.is_some_and(|a| a.network)
}

/// A fresh install and its full ownership check.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `source` - The package's index
fn fresh_install(slug: &Slug, source: usize) -> Vec<(Phase, Action, Verify)> {
    let action = Action::Install {
        slug: slug.clone(),
        source,
        mode: InstallMode::Fresh,
    };
    vec![
        (Phase::Install, action, Verify::Installed(None)),
        own(slug, OwnCheck::Full, true, Phase::Install),
    ]
}

/// The activation `--activate` asks for, if it does.
///
/// # Arguments
///
/// * `install` - The install's options
/// * `slug` - The plugin
fn requested_activation(install: &InstallOp, slug: &Slug) -> Vec<(Phase, Action, Verify)> {
    install
        .activate
        .map(|activation| {
            let scope = requested_scope(activation);
            activate(slug, scope, Cause::Requested, install.health_check)
        })
        .unwrap_or_default()
}

/// The scope an activation asks for.
///
/// # Arguments
///
/// * `activation` - The activation flags
fn requested_scope(activation: Activation) -> ActivationScope {
    if activation.network {
        ActivationScope::Network
    } else {
        ActivationScope::Site
    }
}

/// An activation step, followed by a health check when asked.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `scope` - Where
/// * `cause` - Why
/// * `health_check` - Check that WordPress boots afterwards
fn activate(
    slug: &Slug,
    scope: ActivationScope,
    cause: Cause,
    health_check: bool,
) -> Vec<(Phase, Action, Verify)> {
    let action = Action::Activate {
        slug: slug.clone(),
        scope,
        cause,
    };
    let mut steps = vec![(Phase::Activate, action, Verify::Active(scope))];
    if health_check {
        let check = Action::HealthCheck { slug: slug.clone() };
        steps.push((Phase::Activate, check, Verify::Boots));
    }
    steps
}

/// A pass-1 deactivation step.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `scope` - Where it is active
/// * `mode` - Load it or not
/// * `cause` - Why
fn deactivate(
    slug: &Slug,
    scope: ActivationScope,
    mode: DeactivateMode,
    cause: Cause,
) -> (Phase, Action, Verify) {
    let action = Action::Deactivate {
        slug: slug.clone(),
        scope,
        mode,
        cause,
    };
    (Phase::Deactivate, action, Verify::Inactive)
}

/// An ownership step.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `check` - Which check
/// * `repair` - Repair what it finds
/// * `phase` - Its phase
fn own(slug: &Slug, check: OwnCheck, repair: bool, phase: Phase) -> (Phase, Action, Verify) {
    let action = Action::Own {
        slug: slug.clone(),
        check,
        repair,
    };
    (phase, action, Verify::Owned)
}

/// Block the sources that install one slug together (`variant_conflict`).
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `items` - The site's items
fn block_source_conflicts(batch: &Batch<'_>, items: &mut [ItemDraft]) {
    for (index, conflict) in batch.source_conflicts {
        if let Some(item) = items.get_mut(*index) {
            item.block(BlockReason::VariantConflict(conflict.clone()));
        }
    }
}

/// Block siblings that conflict when active and that one request without
/// `--keep-siblings` wants active together (plan §6.9): items that still
/// activate, and targets already active that stay so
/// ([`ItemDraft::wanted_active`]), so a no-op item is never switched off
/// behind its back. A lone requested activation gets the switch instead.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `items` - The site's items
fn block_sibling_conflicts(batch: &Batch<'_>, items: &mut [ItemDraft]) {
    if batch.op.keep_siblings() != Some(false) {
        return;
    }
    let activating: Vec<variants::Activating<'_>> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            item.wanted_active()
                .map(|(slug, requested)| variants::Activating {
                    item: index,
                    slug,
                    requested,
                })
        })
        .collect();
    let conflicts = variants::sibling_conflicts(batch.hints, &activating);
    for (index, conflict) in conflicts {
        if let Some(item) = items.get_mut(index) {
            item.block(BlockReason::VariantConflict(conflict));
        }
    }
}

/// Block items the site does not allow: every item when `--network` is
/// asked on a single site (an input error, whatever the item's state, plan
/// §6.11); file changes under
/// `DISALLOW_FILE_MODS` without `--allow-file-mods`; WP-CLI lifecycle
/// commands without a WordPress user (an ownership check runs).
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `facts` - The site's facts
/// * `items` - The site's items
fn apply_gates(batch: &Batch<'_>, facts: &PlanFacts, items: &mut [ItemDraft]) {
    if batch.op.network() && !facts.multisite {
        for item in items.iter_mut() {
            item.block_over(BlockReason::NetworkOnSingleSite);
        }
        return;
    }
    let file_mods = facts.disallow_file_mods && !batch.options.allow_file_mods;
    for item in items.iter_mut().filter(|item| item.acts()) {
        let any = |test: fn(&Action) -> bool| item.steps.iter().any(|(_, a, _)| test(a));
        let reason = if file_mods && any(Action::changes_files) {
            Some(BlockReason::FileModsDisallowed)
        } else if facts.wp_user_missing && any(Action::needs_wp_user) {
            Some(BlockReason::WpUserMissing)
        } else {
            None
        };
        if let Some(reason) = reason {
            item.block(reason);
        }
    }
}

/// The multisite reads a site's plan still needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct MultisiteReads {
    /// `PLUGIN_HEADERS`.
    headers: bool,
    /// `SUBSITE_ACTIVATIONS`.
    subsites: bool,
}

/// Plan §6.11 on a multisite (nothing on a single site): network-only
/// activations ([`network_only_activations`]), the deactivations on
/// other sites of the network before a removal
/// ([`subsite_deactivations`]), and the network reach of a family's
/// switches ([`network_siblings`]).
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
/// * `items` - The site's items
///
/// # Returns
///
/// The reads still missing, and the warnings the rules add.
fn multisite_rules(
    batch: &Batch<'_>,
    input: &SiteInput,
    items: &mut [ItemDraft],
) -> (MultisiteReads, Vec<PlanWarning>) {
    if !input.facts.multisite {
        return (MultisiteReads::default(), Vec::new());
    }
    let (headers, warnings) = network_only_activations(batch.sources, input, items);
    let removals = subsite_deactivations(input, items);
    let siblings = network_siblings(batch, input, items);
    let reads = MultisiteReads {
        headers,
        subsites: removals || siblings,
    };
    (reads, warnings)
}

/// Make each site activation of a network-only plugin a network
/// activation (`--network`, verified `active-network`): WP-CLI
/// network-activates such a plugin whatever the flag (plan §3.5), so the
/// step says what will happen. A package's `Network` header decides (an
/// unbuilt one at [`BatchPlan::bind`]); an installed plugin's comes from
/// the site's `PLUGIN_HEADERS` read, and a plugin that read does not list
/// is `undetermined`. A restore of a site activation is never widened
/// silently: it becomes `--network` too, with a
/// [`PlanWarning::NetworkOnlyRestore`] (the plugin was active on this
/// site alone).
///
/// # Arguments
///
/// * `sources` - The batch's sources
/// * `input` - What the site reports
/// * `items` - The site's items
///
/// # Returns
///
/// Whether the `PLUGIN_HEADERS` read is still missing, and the warnings.
fn network_only_activations(
    sources: &[PlannedSource],
    input: &SiteInput,
    items: &mut [ItemDraft],
) -> (bool, Vec<PlanWarning>) {
    let mut missing = false;
    let mut warnings = Vec::new();
    for item in items.iter_mut().filter(|item| item.acts()) {
        if !item
            .steps
            .iter()
            .any(|(_, action, _)| site_activation(action))
        {
            continue;
        }
        let network = match item.item.source.and_then(|index| sources.get(index)) {
            Some(source) => source.package().map(|package| package.headers().network),
            None => match (&item.item.now, &input.headers) {
                (Now::Installed(installed), Some(headers)) => {
                    let Some(network) = headers.network_only(&installed.file) else {
                        item.block(BlockReason::Undetermined(Undetermined::NetworkOnlyUnknown));
                        continue;
                    };
                    Some(network)
                }
                (Now::Installed(_), None) => {
                    missing = true;
                    None
                }
                _ => None,
            },
        };
        if network == Some(true) {
            let restored = item
                .steps
                .iter_mut()
                .fold(false, |restored, (_, action, verify)| {
                    to_network(action, verify) | restored
                });
            if restored {
                warnings.push(PlanWarning::NetworkOnlyRestore {
                    slug: item.item.slug.clone(),
                });
            }
        }
    }
    (missing, warnings)
}

/// Whether `action` is a site activation (requested or a restore): the
/// activations a network-only header turns into network activations.
///
/// # Arguments
///
/// * `action` - The step's action
fn site_activation(action: &Action) -> bool {
    matches!(
        action,
        Action::Activate {
            scope: ActivationScope::Site,
            ..
        }
    )
}

/// Turn a site activation ([`site_activation`]) into a network activation;
/// any other step is left as it is.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `verify` - The step's predicate
///
/// # Returns
///
/// Whether it was a restore (the plan must say the scope widens).
fn to_network(action: &mut Action, verify: &mut Verify) -> bool {
    if !site_activation(action) {
        return false;
    }
    let Action::Activate { scope, cause, .. } = action else {
        return false;
    };
    *scope = ActivationScope::Network;
    *verify = Verify::Active(ActivationScope::Network);
    *cause == Cause::Restore
}

/// Before each removal (uninstall, reset, delete, reinstall), deactivate
/// the plugin on every other site of the network that activated it on its
/// own (plan §6.11, D14: never remove the files or data of a plugin a
/// subsite runs): pass-1 steps after the item's own deactivation (a
/// network-active plugin must be network-deactivated before WP-CLI
/// deactivates it on one site), each verified by re-reading
/// `SUBSITE_ACTIVATIONS`. A network-active plugin that the current site
/// also activated on its own is deactivated there too
/// ([`own_site_deactivation`]). A site whose URL apvm cannot pass as
/// `--url` blocks the item (`undetermined`). A reinstall, and an item
/// that activates the plugin again (`reset --activate`), notes the sites
/// whose own activation it does not restore
/// ([`PlanNote::SubsiteActivationsNotRestored`]).
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `items` - The site's items
///
/// # Returns
///
/// Whether the `SUBSITE_ACTIVATIONS` read is still missing.
fn subsite_deactivations(input: &SiteInput, items: &mut [ItemDraft]) -> bool {
    let mut missing = false;
    for item in items
        .iter_mut()
        .filter(|item| item.acts() && item.removes())
    {
        let Now::Installed(installed) = &item.item.now else {
            continue;
        };
        let file = installed.file.clone();
        let Some(network) = &input.subsites else {
            missing = true;
            continue;
        };
        let cause = if item.item.source.is_some() {
            Cause::Reinstall
        } else {
            Cause::Requested
        };
        let steps = match subsite_steps(&item.item.slug, &file, network, &cause) {
            Ok(steps) => steps,
            Err(id) => {
                item.block(BlockReason::Undetermined(
                    Undetermined::SubsiteUnreachable { id },
                ));
                continue;
            }
        };
        let mut dropped: Vec<NonZeroU64> = steps
            .iter()
            .filter_map(|(_, action, _)| match action {
                Action::DeactivateSubsite { subsite, .. } => Some(subsite.id),
                _ => None,
            })
            .collect();
        if own_site_deactivation(item, network, &file) {
            dropped.push(network.current());
        }
        let at = item
            .steps
            .iter()
            .position(|(phase, _, _)| *phase != Phase::Deactivate)
            .unwrap_or(item.steps.len());
        item.steps.splice(at..at, steps);
        // A reinstall, or any item that activates the plugin again
        // (`reset --activate`), does so on this site only.
        let activates = item
            .steps
            .iter()
            .any(|(_, action, _)| matches!(action, Action::Activate { .. }));
        if (cause == Cause::Reinstall || activates) && !dropped.is_empty() {
            dropped.sort_unstable();
            item.item
                .notes
                .push(PlanNote::SubsiteActivationsNotRestored { sites: dropped });
        }
    }
    missing
}

/// When the item network-deactivates its plugin and the current site's
/// own `active_plugins` also names it, WordPress still shows it `active`
/// there afterwards (`is_plugin_active()` reads both lists): the network
/// step then expects `active` (site scope), and a site deactivation on
/// the current site follows it, verified `inactive`.
///
/// # Arguments
///
/// * `item` - The item (its steps are changed)
/// * `network` - The `SUBSITE_ACTIVATIONS` read
/// * `file` - The plugin's main file
///
/// # Returns
///
/// Whether the site deactivation was added.
fn own_site_deactivation(item: &mut ItemDraft, network: &SubsiteActivations, file: &str) -> bool {
    let own = network
        .site(network.current())
        .is_some_and(|site| site.is_active(file));
    if !own {
        return false;
    }
    let slug = item.item.slug.clone();
    let Some(at) = item.steps.iter().position(|(phase, action, _)| {
        *phase == Phase::Deactivate
            && matches!(action, Action::Deactivate { slug: s, scope: ActivationScope::Network, .. } if *s == slug)
    }) else {
        return false;
    };
    also_on_this_site(&mut item.steps, at)
}

/// Make the network deactivation at `at` also end the current site's own
/// activation, which outlives it (`is_plugin_active()` reads both lists):
/// the step then expects `active`, and a site deactivation (same phase,
/// mode and cause) follows it, verified `inactive`.
///
/// # Arguments
///
/// * `steps` - An item's steps
/// * `at` - The network deactivation's index
///
/// # Returns
///
/// Whether the step was one (and the site deactivation was added).
fn also_on_this_site(steps: &mut Vec<(Phase, Action, Verify)>, at: usize) -> bool {
    let Some((phase, action, verify)) = steps.get_mut(at) else {
        return false;
    };
    let Action::Deactivate {
        slug,
        scope: ActivationScope::Network,
        mode,
        cause,
    } = action
    else {
        return false;
    };
    *verify = Verify::Active(ActivationScope::Site);
    let (_, action, verify) = deactivate(slug, ActivationScope::Site, *mode, cause.clone());
    let phase = *phase;
    steps.insert(at + 1, (phase, action, verify));
    true
}

/// The deactivations of `slug` (main file `file`) on the other sites of
/// `network` that activated it on their own, by blog ID.
///
/// # Arguments
///
/// * `slug` - The plugin
/// * `file` - Its main file
/// * `network` - The `SUBSITE_ACTIVATIONS` read
/// * `cause` - Why
///
/// # Errors
///
/// The blog ID of the first such site without a usable URL.
fn subsite_steps(
    slug: &Slug,
    file: &str,
    network: &SubsiteActivations,
    cause: &Cause,
) -> std::result::Result<Vec<(Phase, Action, Verify)>, NonZeroU64> {
    network
        .active_elsewhere(file)
        .map(|site| {
            let url = site.url().ok_or(site.id())?;
            let action = Action::DeactivateSubsite {
                slug: slug.clone(),
                subsite: SubsiteRef {
                    id: site.id(),
                    url: url.to_string(),
                },
                cause: cause.clone(),
            };
            Ok((
                Phase::Deactivate,
                action,
                Verify::InactiveOnSubsite(site.id()),
            ))
        })
        .collect()
}

/// The batch-wide facts a family's network rules read (plan §6.9, §6.11).
struct Family<'a> {
    /// Plugin knowledge (families).
    hints: &'a PluginHints,
    /// [`Op::keep_siblings`].
    keep: Option<bool>,
    /// What the site reports.
    input: &'a SiteInput,
    /// Its `SUBSITE_ACTIVATIONS` read.
    network: &'a SubsiteActivations,
}

/// A family's switches beyond the current site on a multisite (plan §6.9,
/// §6.11), for each acting item that activates a plugin with conflicting
/// siblings: a switched network-active sibling that this site also
/// activated on its own is deactivated here too
/// ([`own_sibling_activations`]), and a network activation switches the
/// siblings off on the other sites that activated them on their own
/// ([`sibling_subsite_switches`]). Each needs `SUBSITE_ACTIVATIONS`, and
/// so does a build that may turn out network-only at bind.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
/// * `items` - The site's items
///
/// # Returns
///
/// Whether the `SUBSITE_ACTIVATIONS` read is still missing.
fn network_siblings(batch: &Batch<'_>, input: &SiteInput, items: &mut [ItemDraft]) -> bool {
    let mut missing = false;
    for item in items.iter_mut().filter(|item| item.acts()) {
        if !needs_network_siblings(batch, item) {
            continue;
        }
        let Some(network) = &input.subsites else {
            missing = true;
            continue;
        };
        let family = Family {
            hints: batch.hints,
            keep: batch.op.keep_siblings(),
            input,
            network,
        };
        own_sibling_activations(item, &family);
        kept_sibling_activations(item, &family);
        sibling_subsite_switches(item, &family);
    }
    missing
}

/// Each switch of a network-active sibling: the other sites that also
/// activated it on their own keep it (a network deactivation leaves their
/// own `active_plugins` as it is), named in its note's
/// [`SiblingReach::kept`]. A network activation then switches them off
/// too ([`sibling_subsite_switches`] empties the list).
///
/// # Arguments
///
/// * `item` - The item (its notes change)
/// * `family` - The network's facts
fn kept_sibling_activations(item: &mut ItemDraft, family: &Family<'_>) {
    let switched: Vec<Slug> = item
        .steps
        .iter()
        .filter_map(|(_, action, _)| match action {
            Action::Deactivate {
                slug,
                cause: Cause::Switch,
                scope: ActivationScope::Network,
                ..
            } => Some(slug.clone()),
            _ => None,
        })
        .collect();
    for sibling in switched {
        let Observation::Regular(row) = observe(family.input, &sibling) else {
            continue;
        };
        let kept: Vec<NonZeroU64> = family
            .network
            .active_elsewhere(row.file())
            .map(Subsite::id)
            .collect();
        if kept.is_empty() {
            continue;
        }
        if let Some(reach) = reach_of(&mut item.item.notes, &sibling, true) {
            reach.kept = kept;
        }
    }
}

/// Whether `item`'s activation needs the network read for its family's
/// rules: it activates a plugin with conflicting siblings network-wide,
/// or from a build not bound yet (it may be network-only), or it switches
/// a network-active sibling off.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `item` - The item
fn needs_network_siblings(batch: &Batch<'_>, item: &ItemDraft) -> bool {
    let Some((slug, _, scope)) = item.activation_step() else {
        return false;
    };
    if variants::conflicting_siblings(batch.hints, &slug).is_empty() {
        return false;
    }
    let unbound = item
        .item
        .source
        .and_then(|index| batch.sources.get(index))
        .is_some_and(PlannedSource::is_pending);
    let network_switch = item.steps.iter().any(|(_, action, _)| {
        matches!(
            action,
            Action::Deactivate {
                cause: Cause::Switch,
                scope: ActivationScope::Network,
                ..
            }
        )
    });
    scope == ActivationScope::Network || unbound || network_switch
}

/// Each switch of a network-active sibling that the current site also
/// activated on its own: switched off on this site too
/// ([`also_on_this_site`]), its note naming this site.
///
/// # Arguments
///
/// * `item` - The item (its steps and notes change)
/// * `family` - The network's facts
fn own_sibling_activations(item: &mut ItemDraft, family: &Family<'_>) {
    let mut at = 0;
    while at < item.steps.len() {
        let sibling = match item.steps.get(at) {
            Some((
                _,
                Action::Deactivate {
                    slug,
                    cause: Cause::Switch,
                    scope: ActivationScope::Network,
                    ..
                },
                Verify::Inactive,
            )) => slug.clone(),
            _ => {
                at += 1;
                continue;
            }
        };
        let own = match observe(family.input, &sibling) {
            Observation::Regular(row) => family
                .network
                .site(family.network.current())
                .is_some_and(|site| site.is_active(row.file())),
            _ => false,
        };
        if own
            && also_on_this_site(&mut item.steps, at)
            && let Some(reach) = reach_of(&mut item.item.notes, &sibling, true)
        {
            reach.here = true;
        }
        at += 1;
    }
}

/// When `item` activates its plugin network-wide, switch each conflicting
/// sibling off on the other sites of the network that activated it on
/// their own (`--url`, verified by `SUBSITE_ACTIVATIONS`; right before the
/// activation, after the item's own switches), unless the activation
/// keeps siblings (`--keep-siblings`, a restore): then the note names the
/// sites where the sibling stays active. A site whose URL apvm cannot pass
/// blocks the item (`undetermined`): never switched off elsewhere, never
/// left conflicting unsaid.
///
/// # Arguments
///
/// * `item` - The item (its steps and notes change)
/// * `family` - The network's facts
fn sibling_subsite_switches(item: &mut ItemDraft, family: &Family<'_>) {
    let Some((slug, cause, ActivationScope::Network)) = item.activation_step() else {
        return;
    };
    let switch = cause == Cause::Requested && family.keep == Some(false);
    for sibling in variants::conflicting_siblings(family.hints, &slug) {
        let Observation::Regular(row) = observe(family.input, &sibling) else {
            continue;
        };
        let elsewhere: Vec<&Subsite> = family.network.active_elsewhere(row.file()).collect();
        if elsewhere.is_empty() {
            continue;
        }
        if switch {
            match subsite_switches(&sibling, &elsewhere) {
                Ok(steps) => insert_before_activation(item, steps),
                Err(id) => {
                    let why = Undetermined::SiblingSubsiteUnreachable { sibling, id };
                    item.block(BlockReason::Undetermined(why));
                    return;
                }
            }
        }
        if let Some(reach) = reach_of(&mut item.item.notes, &sibling, switch) {
            reach.sites = elsewhere.iter().map(|site| site.id()).collect();
            // Switched off there too: no site keeps it.
            reach.kept.clear();
        }
    }
}

/// The deactivations of `sibling` on `sites` (a switch, plan §6.9).
///
/// # Arguments
///
/// * `sibling` - The sibling
/// * `sites` - The other sites that activated it on their own
///
/// # Errors
///
/// The blog ID of the first site without a usable URL.
fn subsite_switches(
    sibling: &Slug,
    sites: &[&Subsite],
) -> std::result::Result<Vec<(Action, Verify)>, NonZeroU64> {
    sites
        .iter()
        .map(|site| {
            let url = site.url().ok_or(site.id())?;
            let action = Action::DeactivateSubsite {
                slug: sibling.clone(),
                subsite: SubsiteRef {
                    id: site.id(),
                    url: url.to_string(),
                },
                cause: Cause::Switch,
            };
            Ok((action, Verify::InactiveOnSubsite(site.id())))
        })
        .collect()
}

/// Insert `steps` right before `item`'s activation: in pass 1 when only
/// pass-1 steps precede it (a plain activation), else in
/// [`Phase::Activate`] (after an install or a removal, as a switch is:
/// plan §6.3).
///
/// # Arguments
///
/// * `item` - The item
/// * `steps` - The actions and their predicates
fn insert_before_activation(item: &mut ItemDraft, steps: Vec<(Action, Verify)>) {
    let Some(at) = item
        .steps
        .iter()
        .position(|(_, action, _)| matches!(action, Action::Activate { .. }))
    else {
        return;
    };
    let first = item
        .steps
        .iter()
        .take(at)
        .all(|(phase, _, _)| *phase == Phase::Deactivate);
    let phase = if first {
        Phase::Deactivate
    } else {
        Phase::Activate
    };
    let steps = steps
        .into_iter()
        .map(|(action, verify)| (phase, action, verify));
    item.steps.splice(at..at, steps);
}

/// The reach of `sibling` in its [`PlanNote::Switch`] (`switch`) or
/// [`PlanNote::SiblingStaysActive`] note, the note added (reaching nowhere
/// yet) when it is not there: the sibling is inactive on this site.
///
/// # Arguments
///
/// * `notes` - The item's notes
/// * `sibling` - The sibling
/// * `switch` - Which note
fn reach_of<'n>(
    notes: &'n mut Vec<PlanNote>,
    sibling: &Slug,
    switch: bool,
) -> Option<&'n mut SiblingReach> {
    let is_it = |note: &PlanNote| match note {
        PlanNote::Switch { sibling: s, .. } => switch && s == sibling,
        PlanNote::SiblingStaysActive { sibling: s, .. } => !switch && s == sibling,
        _ => false,
    };
    if !notes.iter().any(is_it) {
        let (sibling, reach) = (sibling.clone(), SiblingReach::default());
        notes.push(if switch {
            PlanNote::Switch { sibling, reach }
        } else {
            PlanNote::SiblingStaysActive { sibling, reach }
        });
    }
    notes
        .iter_mut()
        .find(|note| is_it(note))
        .and_then(|note| match note {
            PlanNote::Switch { reach, .. } | PlanNote::SiblingStaysActive { reach, .. } => {
                Some(reach)
            }
            _ => None,
        })
}

/// Switch active conflicting siblings off before a requested activation
/// (plan §6.9), or note that they stay active (`--keep-siblings`, or an
/// activation that restores an earlier state). A switch whose sibling's
/// state cannot be told blocks its item (`undetermined`): it is never
/// guessed.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
/// * `items` - The site's items
fn add_switches(batch: &Batch<'_>, input: &SiteInput, items: &mut [ItemDraft]) {
    let keep = batch.op.keep_siblings();
    for item in items.iter_mut().filter(|item| item.acts()) {
        let Some((slug, requested)) = item
            .activation()
            .map(|(slug, cause)| (slug.clone(), *cause == Cause::Requested))
        else {
            continue;
        };
        let switch = requested && keep == Some(false);
        for sibling in variants::conflicting_siblings(batch.hints, &slug) {
            match sibling_state(input, &sibling) {
                SiblingState::Inactive => {}
                SiblingState::Active(scope) if switch => item.add_switch(sibling, scope),
                SiblingState::Active(scope) => {
                    let reach = SiblingReach::of(scope);
                    let note = PlanNote::SiblingStaysActive { sibling, reach };
                    item.item.notes.push(note);
                }
                SiblingState::Undetermined(why) if switch => {
                    let why = Box::new(why);
                    item.block(BlockReason::Undetermined(Undetermined::Sibling {
                        sibling,
                        why,
                    }));
                    break;
                }
                // Nothing to switch: only the note is unknown.
                SiblingState::Undetermined(_) => {}
            }
        }
    }
}

/// Whether a sibling an activation may switch off is active.
enum SiblingState {
    /// Not installed, inactive, or not a regular plugin (nothing to switch).
    Inactive,
    /// Active in this scope.
    Active(ActivationScope),
    /// The site's report cannot tell.
    Undetermined(Undetermined),
}

/// The state of `sibling` on the site.
///
/// # Arguments
///
/// * `input` - What the site reports
/// * `sibling` - The sibling
fn sibling_state(input: &SiteInput, sibling: &Slug) -> SiblingState {
    match observe(input, sibling) {
        Observation::Regular(row) => match ActivationScope::of(row.status()) {
            Some(scope) => SiblingState::Active(scope),
            None => SiblingState::Inactive,
        },
        Observation::Undetermined(why) => SiblingState::Undetermined(why),
        Observation::Absent | Observation::Unmanaged(_) => SiblingState::Inactive,
    }
}

/// Note what a family's shared uninstall routine does when a plugin is
/// uninstalled or reset next to installed siblings (plan §6.9).
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
/// * `items` - The site's items
fn add_shared_data_notes(batch: &Batch<'_>, input: &SiteInput, items: &mut [ItemDraft]) {
    // Only pass-1 deactivations precede the removals; a switch of an item
    // that removes (reinstall, reset) runs after its own removal.
    let deactivated: BTreeSet<Slug> = items
        .iter()
        .filter(|item| item.acts())
        .flat_map(|item| item.steps.iter())
        .filter(|(phase, action, _)| {
            *phase == Phase::Deactivate && matches!(action, Action::Deactivate { .. })
        })
        .map(|(_, action, _)| action.slug().clone())
        .collect();
    for item in items.iter_mut().filter(|item| item.acts()) {
        let removes_data = item.steps.iter().any(|(_, action, _)| {
            matches!(action, Action::Uninstall { .. } | Action::Reset { .. })
        });
        if !removes_data {
            continue;
        }
        for sibling in variants::data_siblings(batch.hints, &item.item.slug) {
            let note = match observe(input, &sibling) {
                Observation::Regular(row) => {
                    let stays = row.status().is_active() && !deactivated.contains(&sibling);
                    variants::shared_data_note(sibling, stays)
                }
                // Never implied kept or removed.
                Observation::Undetermined(why) => PlanNote::SharedDataUnknown { sibling, why },
                Observation::Absent | Observation::Unmanaged(_) => continue,
            };
            item.item.notes.push(note);
        }
    }
}

/// What each plugin named in a step provides and requires: a package's from
/// its headers (nothing while unbuilt), an installed plugin's from its row
/// and the site's `requires` read.
///
/// # Arguments
///
/// * `sources` - The batch's sources
/// * `input` - What the site reports
/// * `items` - The site's items
/// * `steps` - The site's steps
fn dependencies(
    sources: &[PlannedSource],
    input: &SiteInput,
    items: &[ItemDraft],
    steps: &[Step],
) -> BTreeMap<Slug, DepInfo> {
    let mut deps = BTreeMap::new();
    for item in items {
        if let Some(source) = item.item.source.and_then(|index| sources.get(index)) {
            deps.insert(item.item.slug.clone(), source_deps(source));
        }
    }
    for step in steps {
        let slug = step.action.slug();
        if deps.contains_key(slug) {
            continue;
        }
        let provides = match observe(input, slug) {
            Observation::Regular(row) => row.dependency_slug(),
            _ => None,
        };
        let requires = input.requires.get(slug).cloned().unwrap_or_default();
        deps.insert(slug.clone(), DepInfo { provides, requires });
    }
    deps
}

/// What a package provides (its folder) and requires (its headers; nothing
/// while unbuilt).
///
/// # Arguments
///
/// * `source` - The source
fn source_deps(source: &PlannedSource) -> DepInfo {
    let requires = source
        .package()
        .map(|package| {
            package
                .headers()
                .requires_plugins
                .iter()
                .filter_map(|slug| Slug::new(slug).ok())
                .collect()
        })
        .unwrap_or_default();
    DepInfo {
        provides: Some(source.slug().clone()),
        requires,
    }
}

/// The dependency slugs of the active plugins.
///
/// # Arguments
///
/// * `list` - `plugin list`
fn active_provides(list: &PluginList) -> BTreeSet<Slug> {
    list.regular()
        .filter(|row| row.status().is_active())
        .filter_map(PluginRow::dependency_slug)
        .collect()
}

/// Order a site's draft and add the warnings that depend on the order and
/// the packages. Items whose package the site cannot run are blocked
/// first (`requirements_unmet`, [`unmet_requirements`]), so none of their
/// steps is ordered.
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `sources` - The batch's sources
/// * `hints` - Plugin knowledge (families)
fn finish(draft: &SiteDraft, sources: &[PlannedSource], hints: &PluginHints) -> SitePlan {
    let mut items = draft.items.clone();
    let unmet = unmet_requirements(&items, sources, &draft.facts);
    for (index, requirements) in &unmet {
        if let Some(item) = items.get_mut(*index) {
            block_item(item, BlockReason::RequirementsUnmet(requirements.clone()));
        }
    }
    let steps: Vec<Step> = draft
        .steps
        .iter()
        .filter(|step| !unmet.contains_key(&step.item))
        .cloned()
        .collect();
    let family = |slug: &Slug| variants::family(hints, slug).map(|f| f.name().to_string());
    let sequenced = order::sequence(steps, &draft.deps, &family);
    let members: Vec<Slug> = sequenced
        .cycle
        .iter()
        .filter_map(|index| items.get(*index).map(|item| item.slug.clone()))
        .collect();
    for index in &sequenced.cycle {
        if let Some(item) = items.get_mut(*index) {
            let members = members.clone();
            block_item(item, BlockReason::DependencyCycle { members });
        }
    }
    settle_shared_data_notes(&mut items, &sequenced.steps, &draft.data_active);
    let mut warnings = draft.warnings.clone();
    warnings.extend(dependency_warnings(&sequenced.steps, draft));
    if !sequenced.deactivation_cycle.is_empty() {
        warnings.push(PlanWarning::DeactivationCycle {
            members: sequenced.deactivation_cycle,
        });
    }
    SitePlan {
        site: draft.site.clone(),
        items,
        steps: sequenced.steps,
        warnings,
        pending_reads: draft.pending_reads.clone(),
    }
}

/// Block a finished item for `reason`: its steps are left out by the
/// caller, so the notes that describe them go.
///
/// # Arguments
///
/// * `item` - The item
/// * `reason` - Why
fn block_item(item: &mut PlanItem, reason: BlockReason) {
    item.disposition = Disposition::Blocked(reason);
    drop_step_notes(&mut item.notes);
}

/// The acting items whose package's `Requires PHP` / `Requires at least`
/// is above the site's (plan §6.7, WordPress's own checks): WordPress
/// refuses such a package, and a reinstall would remove the plugin and its
/// data before the refusal, so every install of one is blocked. A package
/// not built yet is checked again at bind.
///
/// # Arguments
///
/// * `items` - The site's items
/// * `sources` - The batch's sources
/// * `facts` - The site's facts
///
/// # Returns
///
/// Each such item's index and what it does not meet.
fn unmet_requirements(
    items: &[PlanItem],
    sources: &[PlannedSource],
    facts: &PlanFacts,
) -> BTreeMap<usize, Vec<Requirement>> {
    let mut unmet = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        if item.disposition != Disposition::Act {
            continue;
        }
        let Some(package) = item
            .source
            .and_then(|i| sources.get(i))
            .and_then(PlannedSource::package)
        else {
            continue;
        };
        let requirements = package_requirements(package, facts);
        if !requirements.is_empty() {
            unmet.insert(index, requirements);
        }
    }
    unmet
}

/// What `package` requires that the site in `facts` does not meet.
///
/// # Arguments
///
/// * `package` - The package
/// * `facts` - The site's facts
fn package_requirements(package: &PluginPackage, facts: &PlanFacts) -> Vec<Requirement> {
    let headers = package.headers();
    let php = headers
        .requires_php
        .as_deref()
        .filter(|required| version::php_below(&facts.php_version, required))
        .map(|required| Requirement::Php {
            required: quoted(required),
            site: quoted(&facts.php_version),
        });
    let wordpress = headers
        .requires_wp
        .as_deref()
        .filter(|required| version::wp_below(&facts.wp_version, required))
        .map(|required| Requirement::WordPress {
            required: quoted(required),
            site: quoted(&facts.wp_version),
        });
    php.into_iter().chain(wordpress).collect()
}

/// Activated plugins that require a plugin that is neither active after the
/// batch's deactivations (switches included) nor activated in it.
///
/// # Arguments
///
/// * `steps` - The ordered steps
/// * `draft` - The site's draft
fn dependency_warnings(steps: &[Step], draft: &SiteDraft) -> Vec<PlanWarning> {
    let of_kind = |activate: bool| -> Vec<&Slug> {
        steps
            .iter()
            .filter(|step| match step.action {
                Action::Activate { .. } => activate,
                Action::Deactivate { .. } => !activate,
                _ => false,
            })
            .map(|step| step.action.slug())
            .collect()
    };
    let (activated, deactivated) = (of_kind(true), of_kind(false));
    let provides = |slug: &&Slug| draft.deps.get(*slug).and_then(|d| d.provides.clone());
    let mut provided = draft.active_provides.clone();
    for gone in deactivated.iter().filter_map(provides) {
        provided.remove(&gone);
    }
    provided.extend(activated.iter().filter_map(provides));
    let mut warnings = Vec::new();
    for slug in activated {
        let requires = draft
            .deps
            .get(slug)
            .map(|d| d.requires.as_slice())
            .unwrap_or_default();
        for dependency in requires.iter().filter(|r| !provided.contains(*r)) {
            warnings.push(PlanWarning::MissingDependency {
                plugin: slug.clone(),
                dependency: dependency.clone(),
            });
        }
    }
    warnings
}

/// The problems of a plan that is not complete: one per site with pending
/// reads.
///
/// # Arguments
///
/// * `sites` - The plans
fn incomplete_sites(sites: &[SitePlan]) -> Vec<Problem> {
    sites
        .iter()
        .filter(|site| !site.pending_reads.is_empty())
        .map(|site| {
            let message = "the plan has pending reads: read them and plan again";
            Problem::new(format!("site {}", quoted(&site.site)), message)
        })
        .collect()
}

/// Give each pending build source its built package: the first free one of
/// the package's slug and declared variant (a package matching a source's
/// slug only is reported as the wrong variant).
///
/// # Arguments
///
/// * `sources` - The batch's sources
/// * `built` - The built packages
///
/// # Returns
///
/// Every mismatch; nothing is bound unless there is none.
fn fill_sources(sources: &mut [PlannedSource], built: Vec<PluginPackage>) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut fills: Vec<(usize, PluginPackage)> = Vec::new();
    for (index, package) in built.into_iter().enumerate() {
        let location = format!("packages[{index}]");
        let free = |slot: usize| {
            !fills.iter().any(|(taken, _)| *taken == slot)
                && sources
                    .get(slot)
                    .is_some_and(|s| s.is_pending() && s.slug().as_str() == package.slug())
        };
        let fits = |slot: &usize| {
            free(*slot)
                && sources
                    .get(*slot)
                    .is_some_and(|s| variant_mismatch(s, &package).is_none())
        };
        if let Some(slot) = (0..sources.len()).find(fits) {
            fills.push((slot, package));
            continue;
        }
        let message = (0..sources.len())
            .find(|slot| free(*slot))
            .and_then(|slot| sources.get(slot))
            .and_then(|source| variant_mismatch(source, &package))
            .unwrap_or_else(|| {
                format!(
                    "{} matches no source waiting for a build",
                    quoted(package.slug())
                )
            });
        problems.push(Problem::new(location, message));
    }
    for (index, source) in sources.iter().enumerate() {
        if source.is_pending() && !fills.iter().any(|(slot, _)| *slot == index) {
            let message = format!("no built package for {}", quoted(source.slug().as_str()));
            problems.push(Problem::new(format!("sources[{index}]"), message));
        }
    }
    if problems.is_empty() {
        for (slot, package) in fills {
            if let Some(source) = sources.get_mut(slot) {
                source.built = Some(package);
            }
        }
    }
    problems
}

/// Why a built package is not the declared variant, if it is not.
///
/// # Arguments
///
/// * `source` - The build source
/// * `package` - The built package
fn variant_mismatch(source: &PlannedSource, package: &PluginPackage) -> Option<String> {
    let declared = source.variant()?;
    match package.variant() {
        VariantDetection::Detected(found) if found == declared => None,
        VariantDetection::Detected(found) => Some(format!(
            "is variant {}, not the declared {}",
            quoted(found),
            quoted(declared)
        )),
        _ => Some(format!("is not recognizably variant {}", quoted(declared))),
    }
}

/// Update a draft for the sources bound since it was made: each package's
/// `Requires Plugins`, the version a replaced variant becomes, and on a
/// multisite a network-only package's activation (`--network`: WP-CLI
/// would network-activate it anyway, plan §3.5; a restore of a site
/// activation also gets [`PlanWarning::NetworkOnlyRestore`]) with the
/// switches of conflicting siblings on other sites it then needs
/// ([`sibling_subsite_switches`]). A plan confirmed before `bind` has
/// shown neither: front ends confirm again.
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `sources` - The batch's sources, bound
/// * `hints` - Plugin knowledge (families)
fn refresh_sources(draft: &mut SiteDraft, sources: &[PlannedSource], hints: &PluginHints) {
    for index in 0..draft.items.len() {
        let Some(source) = draft
            .items
            .get(index)
            .and_then(|item| item.source)
            .and_then(|source| sources.get(source))
        else {
            continue;
        };
        let network_only = source.package().is_some_and(|p| p.headers().network);
        if draft.facts.multisite && network_only {
            widen_to_network(draft, index, hints);
        }
        let Some(item) = draft.items.get_mut(index) else {
            continue;
        };
        draft.deps.insert(item.slug.clone(), source_deps(source));
        for note in &mut item.notes {
            if let PlanNote::VariantReplaced { to_version, .. } = note {
                *to_version = package_version(source).map(str::to_string);
            }
        }
    }
}

/// Make item `index`'s site activation a network activation (a
/// network-only package, bound): a restore warns
/// [`PlanWarning::NetworkOnlyRestore`], and the family's siblings are
/// switched off on the other sites that activated them
/// ([`sibling_subsite_switches`], from the read the plan kept).
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `index` - The item
/// * `hints` - Plugin knowledge (families)
fn widen_to_network(draft: &mut SiteDraft, index: usize, hints: &PluginHints) {
    let mut widened = false;
    let mut restored = false;
    for step in draft.steps.iter_mut().filter(|step| step.item == index) {
        widened |= site_activation(&step.action);
        restored |= to_network(&mut step.action, &mut step.verify);
    }
    let Some(item) = draft.items.get(index) else {
        return;
    };
    if restored {
        let slug = item.slug.clone();
        draft
            .warnings
            .push(PlanWarning::NetworkOnlyRestore { slug });
    }
    let Some(network) = draft.network.as_ref().filter(|_| widened) else {
        return;
    };
    let Some(subsites) = &network.input.subsites else {
        return;
    };
    let family = Family {
        hints,
        keep: network.keep,
        input: &network.input,
        network: subsites,
    };
    let mut redrafted = ItemDraft {
        item: item.clone(),
        steps: draft
            .steps
            .iter()
            .filter(|step| step.item == index)
            .map(|step| (step.phase, step.action.clone(), step.verify))
            .collect(),
    };
    sibling_subsite_switches(&mut redrafted, &family);
    replace_item(draft, index, redrafted);
}

/// Put `redrafted` back as item `index` of `draft`: its item, and its steps
/// where the item's steps were (a blocked item has none).
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `index` - The item
/// * `redrafted` - The item and its new steps
fn replace_item(draft: &mut SiteDraft, index: usize, redrafted: ItemDraft) {
    let at = draft
        .steps
        .iter()
        .position(|step| step.item == index)
        .unwrap_or(draft.steps.len());
    draft.steps.retain(|step| step.item != index);
    let steps = redrafted
        .steps
        .into_iter()
        .map(|(phase, action, verify)| Step::new(index, phase, action, verify));
    draft.steps.splice(at..at, steps);
    if let Some(item) = draft.items.get_mut(index) {
        *item = redrafted.item;
    }
}

/// A source's package version (`Version` header), once known.
///
/// # Arguments
///
/// * `source` - The source
fn package_version(source: &PlannedSource) -> Option<&str> {
    source
        .package()
        .and_then(|package| package.headers().version.as_deref())
}

#[cfg(test)]
mod tests;

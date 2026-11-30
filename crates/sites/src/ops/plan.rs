//! The planner (plan §6.3, §6.7 policies, §6.9): a pure function from a
//! request, the sites' reads and [`PluginHints`] to a [`BatchPlan`].
//!
//! Per site and plugin, the observed status picks the steps (plan §6.3's
//! table and §6.7's `--if-installed` table); then, in order:
//!
//! 1. request-level conflicts: two sources of one slug, siblings activated
//!    together without `--keep-siblings` (`variant_conflict`);
//! 2. site gates: multisite (`multisite_unsupported`), `--network` on a
//!    single site, `DISALLOW_FILE_MODS` (`file_mods_disallowed`);
//! 3. family rules: switch an active conflicting sibling off first (unless
//!    `--keep-siblings`), notes on shared data and replaced variants;
//! 4. order (`ops/order.rs`): deactivations, removals, installs,
//!    activations in dependency order (a cycle blocks its plugins), with
//!    pass-2 steps guarded by the family's pass-1 steps.
//!
//! What a plugin looks like on a site is never guessed: a lookup that is
//! not a unique regular plugin ([`Lookup`]) blocks it as `undetermined`, a
//! must-use plugin or drop-in as `unmanaged_plugin`.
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

use super::model::{
    Action, Activation, BlockReason, Cause, Disposition, IfInstalled, Installed, Now,
    OperationKind, OperationRequest, OwnCheck, PackageSource, Phase, PlanFacts, PlanItem, PlanNote,
    PlanOptions, PlanWarning, PluginSelection, SiteInput, SitePlan, SkipReason, Step, Undetermined,
    VariantConflict, Verify,
};
use super::order::{self, DepInfo};
use super::{variants, version};
use crate::error::{Error, Result};
use crate::hints::PluginHints;
use crate::package::{PluginPackage, VariantDetection};
use crate::problem::{Problem, quoted};
use crate::wp::{
    ActivationScope, DeactivateMode, InstallMode, Lookup, PluginList, PluginRow, PluginStatus, Slug,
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
    /// One plan per site, in input order.
    sites: Vec<SitePlan>,
    /// Batch-level warnings.
    warnings: Vec<PlanWarning>,
    /// The hints it was planned with (families, for ordering at bind).
    hints: PluginHints,
    /// What each site's plan was finished from, to finish it again at bind.
    drafts: Vec<SiteDraft>,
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

    /// One plan per site, in input order.
    pub fn sites(&self) -> &[SitePlan] {
        &self.sites
    }

    /// Batch-level warnings.
    pub fn warnings(&self) -> &[PlanWarning] {
        &self.warnings
    }

    /// Whether any site's plan changes it (otherwise nothing needs a
    /// confirmation, a lock or an apply).
    pub fn mutates(&self) -> bool {
        self.sites.iter().any(SitePlan::mutates)
    }
}

impl BatchPlan<Unbound> {
    /// The build sources that wait for their package.
    pub fn pending(&self) -> impl Iterator<Item = &PlannedSource> {
        self.sources.iter().filter(|source| source.is_pending())
    }

    /// Bind the built packages to the build sources (plan D18): each
    /// package must have a pending source's slug, and its declared variant
    /// when one was declared. The plans are then finished again with the
    /// packages' headers: activation order (`Requires Plugins`; a new cycle
    /// blocks its plugins) and requirement warnings. Nothing else changes,
    /// so the confirmed plan cannot drift.
    ///
    /// # Arguments
    ///
    /// * `built` - One package per pending source, in any order (none for a
    ///   plan without build sources)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] naming every package that matches no pending
    /// source or has another variant, and every source left without one.
    pub fn bind(mut self, built: Vec<PluginPackage>) -> Result<BatchPlan<Bound>> {
        let problems = fill_sources(&mut self.sources, built);
        if !problems.is_empty() {
            return Err(Error::InvalidInput {
                subject: "built packages".into(),
                problems,
            });
        }
        let mut sites = Vec::with_capacity(self.drafts.len());
        for draft in &mut self.drafts {
            refresh_source_deps(draft, &self.sources);
            sites.push(finish(draft, &self.sources, &self.hints));
        }
        Ok(BatchPlan {
            kind: self.kind,
            sources: self.sources,
            sites,
            warnings: self.warnings,
            hints: self.hints,
            drafts: self.drafts,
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
        sites: plans,
        warnings: check.warnings,
        hints: hints.clone(),
        drafts,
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
    /// active: `Some(keep_siblings)` for verbs that activate on request,
    /// `None` for those that only restore an earlier activation.
    fn keep_siblings(&self) -> Option<bool> {
        match self {
            Self::Install(install) => install.activate.map(|a| a.keep_siblings),
            Self::Lifecycle {
                verb: Verb::Activate { activation, .. },
                ..
            } => Some(activation.keep_siblings),
            Self::Lifecycle { .. } => None,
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
}

/// One item while it is planned.
struct ItemDraft {
    /// The item.
    item: PlanItem,
    /// Its steps: phase, action, predicate.
    steps: Vec<(Phase, Action, Verify)>,
}

impl ItemDraft {
    /// Block the item for `reason` (dropping its steps and its switch
    /// notes), unless it is blocked already.
    ///
    /// # Arguments
    ///
    /// * `reason` - Why
    fn block(&mut self, reason: BlockReason) {
        if matches!(self.item.disposition, Disposition::Blocked(_)) {
            return;
        }
        self.item.disposition = Disposition::Blocked(reason);
        self.steps.clear();
        self.item
            .notes
            .retain(|note| !matches!(note, PlanNote::Switch { .. }));
    }

    /// Whether its steps will run.
    fn acts(&self) -> bool {
        self.item.disposition == Disposition::Act
    }

    /// Its activation step's slug and cause, if any.
    fn activation(&self) -> Option<(&Slug, &Cause)> {
        self.steps.iter().find_map(|(_, action, _)| match action {
            Action::Activate { slug, cause, .. } => Some((slug, cause)),
            _ => None,
        })
    }
}

/// What a site reports for a slug.
#[derive(Debug, Clone)]
enum Observation<'a> {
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
        } => (lifecycle(Verb::Reset { reactivate }, plugins), Vec::new()),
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
        } if hints.project(name).is_none() => {
            Problem::new("project", format!("unknown apvm project {}", quoted(name)))
        }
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
        return Err(format!("unknown apvm project {}", quoted(project)));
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
            quoted(name),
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
    let (mut items, warnings) = match batch.op {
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
    block_conflicts(batch, &mut items);
    apply_gates(batch, &input.facts, &mut items);
    add_switches(batch, input, &mut items);
    add_shared_data_notes(batch, input, &mut items);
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
    SiteDraft {
        site: input.site.clone(),
        items: items.into_iter().map(|draft| draft.item).collect(),
        steps,
        warnings,
        facts: input.facts.clone(),
        deps,
        active_provides: active_provides(&input.plugins),
    }
}

/// The plugins a lifecycle selection names on a site, and what the user
/// should know about the selection there (plan §4.3, D11).
///
/// # Arguments
///
/// * `plugins` - The selection
/// * `hints` - Plugin knowledge
/// * `input` - What the site reports
fn select(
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
    for row in list.rows() {
        match row.status() {
            PluginStatus::Unknown(status) => warnings.push(PlanWarning::UnknownStatus {
                file: quoted(row.file()),
                status: status.clone(),
            }),
            PluginStatus::MustUse | PluginStatus::Dropin => {}
            _ => match list.slug_of(row) {
                Some(slug) => all.push(slug),
                None => warnings.push(PlanWarning::Unmanageable {
                    file: quoted(row.file()),
                }),
            },
        }
    }
    if list.unnamed() > 0 {
        warnings.push(PlanWarning::UnreadableRows {
            count: list.unnamed(),
        });
    }
    for slug in unique(exclude.to_vec()) {
        if !all.contains(&slug) {
            warnings.push(PlanWarning::ExcludedNotSelected { slug });
        }
    }
    all.retain(|slug| !exclude.contains(slug));
    all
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
fn observe<'a>(input: &'a SiteInput, slug: &Slug) -> Observation<'a> {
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
        Verb::Reset { reactivate } => Outcome::Steps(reset(slug, active, reactivate)),
        Verb::Ownership { fix } => {
            Outcome::Steps(vec![own(slug, OwnCheck::Full, fix, Phase::Ownership)])
        }
    }
}

/// The steps of a reset: pass 1 if active, `uninstall --skip-delete`, and
/// with `--activate` an activation in the scope it had (site when it was
/// inactive). The activation never switches a sibling: it restores.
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
        let scope = active.unwrap_or(ActivationScope::Site);
        steps.extend(activate(slug, scope, Cause::Restore, true));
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
            if active.is_none() {
                steps.extend(requested_activation(install, slug));
            }
            Outcome::Steps(steps)
        }
        IfInstalled::Reinstall => Outcome::Steps(reinstall(install, slug, source, active)),
    }
}

/// The steps of a reinstall: pass 1 if active, owner/group check,
/// uninstall, fresh install, and an activation: restored when it was
/// active (in the same scope, no switch), else as `--activate` asks.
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
        Some(scope) => steps.extend(activate(slug, scope, Cause::Restore, install.health_check)),
        None => steps.extend(requested_activation(install, slug)),
    }
    steps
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

/// Block the request-level conflicts: sources of one slug, and siblings
/// that conflict when active activated together without
/// `--keep-siblings`.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `items` - The site's items
fn block_conflicts(batch: &Batch<'_>, items: &mut [ItemDraft]) {
    for (index, conflict) in batch.source_conflicts {
        if let Some(item) = items.get_mut(*index) {
            item.block(BlockReason::VariantConflict(conflict.clone()));
        }
    }
    if batch.op.keep_siblings() != Some(false) {
        return;
    }
    let targets: Vec<&Slug> = items.iter().map(|item| &item.item.slug).collect();
    let conflicts = variants::sibling_conflicts(batch.hints, &targets);
    for (index, conflict) in conflicts {
        if let Some(item) = items.get_mut(index) {
            item.block(BlockReason::VariantConflict(conflict));
        }
    }
}

/// Block items the site does not allow: any change on a multisite (until
/// P10), `--network` on a single site, file changes under
/// `DISALLOW_FILE_MODS` without `--allow-file-mods`.
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `facts` - The site's facts
/// * `items` - The site's items
fn apply_gates(batch: &Batch<'_>, facts: &PlanFacts, items: &mut [ItemDraft]) {
    for item in items.iter_mut().filter(|item| item.acts()) {
        let any = |test: &dyn Fn(&Action) -> bool| item.steps.iter().any(|(_, a, _)| test(a));
        let network = any(&|a| {
            matches!(
                a,
                Action::Activate {
                    scope: ActivationScope::Network,
                    ..
                }
            )
        });
        let reason = if facts.multisite && any(&Action::mutates) {
            Some(BlockReason::MultisiteUnsupported)
        } else if !facts.multisite && network {
            Some(BlockReason::NetworkOnSingleSite)
        } else if facts.disallow_file_mods
            && !batch.options.allow_file_mods
            && any(&Action::changes_files)
        {
            Some(BlockReason::FileModsDisallowed)
        } else {
            None
        };
        if let Some(reason) = reason {
            item.block(reason);
        }
    }
}

/// Switch active conflicting siblings off before a requested activation
/// (plan §6.9), or note that they stay active (`--keep-siblings`, or an
/// activation that restores an earlier state).
///
/// # Arguments
///
/// * `batch` - The batch-wide inputs
/// * `input` - What the site reports
/// * `items` - The site's items
fn add_switches(batch: &Batch<'_>, input: &SiteInput, items: &mut [ItemDraft]) {
    let keep = batch.op.keep_siblings();
    for item in items.iter_mut().filter(|item| item.acts()) {
        let Some((slug, cause)) = item.activation() else {
            continue;
        };
        let switch = *cause == Cause::Requested && keep == Some(false);
        for sibling in variants::conflicting_siblings(batch.hints, slug) {
            let Observation::Regular(row) = observe(input, &sibling) else {
                continue;
            };
            let Some(scope) = ActivationScope::of(row.status()) else {
                continue;
            };
            if switch {
                item.steps.insert(
                    0,
                    deactivate(&sibling, scope, DeactivateMode::Load, Cause::Switch),
                );
                item.item.notes.push(PlanNote::Switch { sibling });
            } else {
                item.item
                    .notes
                    .push(PlanNote::SiblingStaysActive { sibling });
            }
        }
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
    let deactivated: BTreeSet<Slug> = items
        .iter()
        .filter(|item| item.acts())
        .flat_map(|item| item.steps.iter())
        .filter(|(_, action, _)| matches!(action, Action::Deactivate { .. }))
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
            let Observation::Regular(row) = observe(input, &sibling) else {
                continue;
            };
            let stays_active = row.status().is_active() && !deactivated.contains(&sibling);
            item.item
                .notes
                .push(variants::shared_data_note(sibling, stays_active));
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
/// the packages.
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `sources` - The batch's sources
/// * `hints` - Plugin knowledge (families)
fn finish(draft: &SiteDraft, sources: &[PlannedSource], hints: &PluginHints) -> SitePlan {
    let family = |slug: &Slug| variants::family(hints, slug).map(|f| f.name().to_string());
    let sequenced = order::sequence(draft.steps.clone(), &draft.deps, &family);
    let mut items = draft.items.clone();
    let members: Vec<Slug> = sequenced
        .cycle
        .iter()
        .filter_map(|index| items.get(*index).map(|item| item.slug.clone()))
        .collect();
    for index in &sequenced.cycle {
        if let Some(item) = items.get_mut(*index) {
            item.disposition = Disposition::Blocked(BlockReason::DependencyCycle {
                members: members.clone(),
            });
            item.notes
                .retain(|note| !matches!(note, PlanNote::Switch { .. }));
        }
    }
    let mut warnings = draft.warnings.clone();
    warnings.extend(requirement_warnings(&items, sources, &draft.facts));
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
    }
}

/// `Requires PHP` / `Requires at least` above the site's (plan §6.7), for
/// the packages the plan installs.
///
/// # Arguments
///
/// * `items` - The site's items
/// * `sources` - The batch's sources
/// * `facts` - The site's facts
fn requirement_warnings(
    items: &[PlanItem],
    sources: &[PlannedSource],
    facts: &PlanFacts,
) -> Vec<PlanWarning> {
    let mut warnings = Vec::new();
    for item in items
        .iter()
        .filter(|item| item.disposition == Disposition::Act)
    {
        let Some(package) = item
            .source
            .and_then(|i| sources.get(i))
            .and_then(PlannedSource::package)
        else {
            continue;
        };
        let headers = package.headers();
        if let Some(required) = headers
            .requires_php
            .as_deref()
            .filter(|r| version::is_below(&facts.php_version, r))
        {
            warnings.push(PlanWarning::RequiresPhp {
                slug: item.slug.clone(),
                required: quoted(required),
                site: quoted(&facts.php_version),
            });
        }
        if let Some(required) = headers
            .requires_wp
            .as_deref()
            .filter(|r| version::is_below(&facts.wp_version, r))
        {
            warnings.push(PlanWarning::RequiresWordPress {
                slug: item.slug.clone(),
                required: quoted(required),
                site: quoted(&facts.wp_version),
            });
        }
    }
    warnings
}

/// Activated plugins that require a plugin neither active on the site nor
/// activated in this batch.
///
/// # Arguments
///
/// * `steps` - The ordered steps
/// * `draft` - The site's draft
fn dependency_warnings(steps: &[Step], draft: &SiteDraft) -> Vec<PlanWarning> {
    let activated: Vec<&Slug> = steps
        .iter()
        .filter(|step| matches!(step.action, Action::Activate { .. }))
        .map(|step| step.action.slug())
        .collect();
    let mut provided = draft.active_provides.clone();
    provided.extend(
        activated
            .iter()
            .filter_map(|slug| draft.deps.get(*slug).and_then(|d| d.provides.clone())),
    );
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

/// Give each pending build source its built package.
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
        let waits_for = |slot: &usize| {
            let free = !fills.iter().any(|(taken, _)| taken == slot);
            free && sources
                .get(*slot)
                .is_some_and(|s| s.is_pending() && s.slug().as_str() == package.slug())
        };
        let slot = (0..sources.len()).find(waits_for);
        let Some(slot) = slot else {
            let message = format!(
                "{} matches no source waiting for a build",
                quoted(package.slug())
            );
            problems.push(Problem::new(location, message));
            continue;
        };
        if let Some(message) = sources
            .get(slot)
            .and_then(|source| variant_mismatch(source, &package))
        {
            problems.push(Problem::new(location, message));
            continue;
        }
        fills.push((slot, package));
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

/// Update a draft's dependency info for the sources bound since it was
/// made (a package's `Requires Plugins`).
///
/// # Arguments
///
/// * `draft` - The site's draft
/// * `sources` - The batch's sources, bound
fn refresh_source_deps(draft: &mut SiteDraft, sources: &[PlannedSource]) {
    for item in &draft.items {
        if let Some(source) = item.source.and_then(|index| sources.get(index)) {
            draft.deps.insert(item.slug.clone(), source_deps(source));
        }
    }
}

#[cfg(test)]
mod tests;

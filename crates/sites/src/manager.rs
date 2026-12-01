//! [`SiteManager`]: the library's entry point for lifecycle work on the
//! sites of an inventory (plan §4.4, §8.1): preflight and planning
//! ([`SiteManager::plan`]), then applying a bound plan
//! ([`SiteManager::apply`]); status queries ([`SiteManager::status`],
//! read-only).
//!
//! - **Preflight** (per site, at most `jobs` at once, reads retried on
//!   connection failures): connect, probe ([`Session::open`]), read the
//!   plugins; then the planner's pending reads (`Requires Plugins`,
//!   `REGULAR_PLUGINS`), planning again until the plan is complete
//!   ([`BatchPlan::is_complete`]). A site whose probe or any read fails is
//!   failed ([`BatchPlan::failed`]) and dropped from the inputs; the
//!   others' plans do not change (each site is planned on its own input).
//! - **Apply** (per site in parallel, never retried): a fresh probe (the
//!   WordPress user is never reused from the plan's), then the executor
//!   ([`crate::ops::apply`]); sites whose plan has no step need no
//!   connection.
//!
//! Marker detection of variants (P5.2), the site lock (P6.4) and staging
//! (P8.2) plug in here.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::{Code, Result};
use crate::hints::PluginHints;
use crate::inventory::{Inventory, ResolvedServer, ResolvedSite, Targets};
use crate::ops::apply::Executor;
use crate::ops::events::SiteCommands;
use crate::ops::model::{OperationRequest, PlanFacts, PlanOptions, SiteInput, SitePlan};
use crate::ops::plan::{BatchPlan, Bound, MULTISITE_MUTATIONS, PlannedSource, Unbound, plan_gated};
use crate::ops::report::{ItemReport, Report, SiteError, SiteFailure, SiteReport};
use crate::ops::runner::{DEFAULT_JOBS, Retries, Runner, fan_out};
use crate::ops::status::{Query, SiteStatusRun, StatusReport, check_query, run_status};
use crate::progress::{SiteEvent, SiteReporter};
use crate::remote::{SshOptions, SshTransport, Transport};
use crate::session::{Read, Session, SitePlugins, TargetOp};
use crate::wp::Slug;
use crate::wp::parse;

/// The most planning passes: P6.1's reads only grow, so 3 suffice; one
/// more is a safety margin, never expected.
const MAX_PASSES: usize = 4;

/// How a [`SiteManager`] reaches sites.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// The SSH options every server's transport starts from (host keys,
    /// control directory, per-server limits shared by every transport).
    ssh: SshOptions,
    /// Sites worked on at once.
    jobs: NonZeroUsize,
}

impl SessionOptions {
    /// Options with these SSH settings and [`DEFAULT_JOBS`] sites at once.
    ///
    /// # Arguments
    ///
    /// * `ssh` - The base SSH options (clones share their limits)
    pub fn new(ssh: SshOptions) -> Self {
        Self {
            ssh,
            jobs: NonZeroUsize::new(DEFAULT_JOBS).unwrap_or(NonZeroUsize::MIN),
        }
    }

    /// The same options, working on `jobs` sites at once.
    ///
    /// # Arguments
    ///
    /// * `jobs` - Sites at once ([`crate::ops::runner::jobs`] validates a
    ///   user's number)
    pub fn with_jobs(mut self, jobs: NonZeroUsize) -> Self {
        self.jobs = jobs;
        self
    }
}

/// Where each server's transport comes from (a seam for tests).
pub(crate) trait Transports: Send + Sync {
    /// The transport to `server`, shared by its sites.
    ///
    /// # Arguments
    ///
    /// * `server` - The server
    fn transport(&self, server: &ResolvedServer) -> Arc<dyn Transport>;
}

/// SSH transports, one per server, made on first use.
struct SshTransports {
    /// The options each transport starts from.
    options: SshOptions,
    /// The transports made so far, by server id.
    made: Mutex<HashMap<String, Arc<SshTransport>>>,
}

impl Transports for SshTransports {
    fn transport(&self, server: &ResolvedServer) -> Arc<dyn Transport> {
        // A poisoned lock only means a panic elsewhere; the map is whole.
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        let transport = made
            .entry(server.id.clone())
            .or_insert_with(|| Arc::new(SshTransport::new(server.clone(), self.options.clone())));
        Arc::clone(transport) as Arc<dyn Transport>
    }
}

/// Lifecycle work on the sites of an inventory.
pub struct SiteManager {
    /// The inventory.
    inventory: Inventory,
    /// What apvm knows about its plugins.
    hints: PluginHints,
    /// The transports.
    transports: Box<dyn Transports>,
    /// Sites worked on at once.
    jobs: NonZeroUsize,
    /// When reads are tried again.
    read_retries: Retries,
    /// Whether plans may change a multisite ([`MULTISITE_MUTATIONS`]).
    multisite_mutations: bool,
}

impl std::fmt::Debug for SiteManager {
    /// The inventory's size and the jobs (transports have no `Debug`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SiteManager")
            .field("sites", &self.inventory.sites().len())
            .field("jobs", &self.jobs)
            .finish_non_exhaustive()
    }
}

impl SiteManager {
    /// A manager of `inventory`'s sites.
    ///
    /// # Arguments
    ///
    /// * `inventory` - The inventory
    /// * `hints` - What apvm knows about its plugins (families, variants)
    /// * `options` - How sites are reached
    pub fn new(inventory: Inventory, hints: PluginHints, options: SessionOptions) -> Self {
        let transports = SshTransports {
            options: options.ssh,
            made: Mutex::new(HashMap::new()),
        };
        Self {
            inventory,
            hints,
            transports: Box::new(transports),
            jobs: options.jobs,
            read_retries: Retries::READS,
            multisite_mutations: MULTISITE_MUTATIONS,
        }
    }

    /// A manager over other transports, reads never retried (tests).
    ///
    /// # Arguments
    ///
    /// * `inventory` - The inventory
    /// * `hints` - The hints
    /// * `transports` - Where transports come from
    /// * `jobs` - Sites at once
    #[cfg(test)]
    pub(crate) fn with_transports(
        inventory: Inventory,
        hints: PluginHints,
        transports: Box<dyn Transports>,
        jobs: NonZeroUsize,
    ) -> Self {
        Self {
            inventory,
            hints,
            transports,
            jobs,
            read_retries: Retries::NONE,
            multisite_mutations: MULTISITE_MUTATIONS,
        }
    }

    /// The same manager, its plans allowed to change a multisite (tests of
    /// the multisite rules behind the gate P10.2 removes).
    #[cfg(test)]
    pub(crate) fn with_multisite_mutations(mut self) -> Self {
        self.multisite_mutations = true;
        self
    }

    /// The same manager, its reads tried again as `retries` says (tests).
    ///
    /// # Arguments
    ///
    /// * `retries` - When reads are tried again
    #[cfg(test)]
    pub(crate) fn with_read_retries(mut self, retries: Retries) -> Self {
        self.read_retries = retries;
        self
    }

    /// The inventory.
    pub fn inventory(&self) -> &Inventory {
        &self.inventory
    }

    /// Preflight `targets` and plan `request` on the sites that pass (plan
    /// §4.4 Preflight → Planned): read-only.
    ///
    /// # Arguments
    ///
    /// * `request` - What to do
    /// * `options` - Run options that change what is allowed
    ///   (`--allow-file-mods`)
    /// * `targets` - The sites
    /// * `reporter` - Receives the events
    ///
    /// # Returns
    ///
    /// The plan of every site that passed, complete
    /// ([`BatchPlan::is_complete`]); the others in [`BatchPlan::failed`].
    /// Items that need a step this build cannot run yet (installs) are
    /// blocked
    /// ([`BlockReason::Unavailable`](crate::ops::model::BlockReason::Unavailable)).
    ///
    /// # Errors
    ///
    /// Bad targets ([`Inventory::resolve_targets`]) or a request no site
    /// can satisfy ([`plan`](crate::ops::plan::plan)).
    pub async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> Result<BatchPlan<Unbound>> {
        let resolved = self.inventory.resolve_targets(targets)?;
        let transports = self.transports_for(&resolved.sites);
        let runner = Runner::new(self.jobs).with_retries(self.read_retries);
        let runs = runner
            .run(&resolved.sites, reporter, |site| {
                preflight(transport_of(&transports, site), site, reporter)
            })
            .await;
        let mut failed = Vec::new();
        let mut open = Vec::new();
        for run in runs {
            match run.outcome {
                Ok((session, plugins)) => open.push(OpenSite::new(session, plugins)),
                Err(error) => failed.push(SiteFailure::new(&run.site.id, SiteError::from(&error))),
            }
        }
        let batch = self
            .plan_until_complete(request, options, &mut open, &mut failed, reporter)
            .await?;
        Ok(batch
            .block_unavailable()
            .with_failed(in_target_order(failed, &resolved.sites)))
    }

    /// Query `targets` (plan §6.15): read-only, no lock; reads are tried
    /// again on connection failures. Each site's rows are checked against
    /// the query's expectations ([`StatusReport::verdict`]).
    ///
    /// # Arguments
    ///
    /// * `targets` - The sites
    /// * `query` - The plugins and expectations
    /// * `reporter` - Receives the events
    ///
    /// # Returns
    ///
    /// Every site's rows or failure, in inventory order.
    ///
    /// # Errors
    ///
    /// A refused query ([`check_query`]) or bad targets
    /// ([`Inventory::resolve_targets`]); nothing is reached then.
    pub async fn status(
        &self,
        targets: &Targets,
        query: Query<'_>,
        reporter: &dyn SiteReporter,
    ) -> Result<StatusReport> {
        check_query(query, &self.hints)?;
        let resolved = self.inventory.resolve_targets(targets)?;
        let runner = Runner::new(self.jobs).with_retries(self.read_retries);
        let transports = |server: &ResolvedServer| self.transports.transport(server);
        let runs = run_status(
            &resolved.sites,
            runner,
            transports,
            &self.hints,
            query,
            reporter,
        )
        .await;
        Ok(StatusReport {
            sites: runs.into_iter().map(SiteStatusRun::from).collect(),
            warnings: resolved.warnings,
        })
    }

    /// Apply a bound plan (plan §4.4 Applying → Reported): every site with
    /// steps at once (at most `jobs`), each step verified; never retried.
    ///
    /// # Arguments
    ///
    /// * `plan` - The confirmed, bound plan
    /// * `reporter` - Receives the events
    ///
    /// # Returns
    ///
    /// Every planned site's report in plan order, then the sites that
    /// failed their preflight.
    pub async fn apply(&self, plan: BatchPlan<Bound>, reporter: &dyn SiteReporter) -> Report {
        let mut reports: Vec<Option<SiteReport>> = plan
            .sites()
            .iter()
            .map(|site| (site.steps.is_empty()).then(|| planned_only(site)))
            .collect();
        let (sites, problems) = self.sites_to_apply(&plan, &reports);
        let transports = self.transports_for(&sites);
        let by_id: HashMap<&str, &SitePlan> = plan
            .sites()
            .iter()
            .map(|site| (site.site.as_str(), site))
            .collect();
        let runs = Runner::new(self.jobs)
            .run(&sites, reporter, |site| {
                let site_plan = by_id.get(site.id.as_str()).copied();
                apply_site(
                    transport_of(&transports, site),
                    site,
                    site_plan,
                    plan.sources(),
                    reporter,
                    self.read_retries,
                )
            })
            .await;
        for (index, site, error) in problems {
            reports[index] = Some(SiteReport::failed(&site.site, &site.items, error));
        }
        for run in runs {
            let Some(index) = plan.sites().iter().position(|s| s.site == run.site.id) else {
                continue;
            };
            let site = &plan.sites()[index];
            reports[index] = Some(match run.outcome {
                Ok(report) => report,
                Err(error) => SiteReport::failed(&site.site, &site.items, SiteError::from(&error)),
            });
        }
        let mut sites: Vec<SiteReport> = reports.into_iter().flatten().collect();
        sites.extend(plan.failed().iter().map(|failure| SiteReport {
            site: failure.site.clone(),
            error: Some(failure.error.clone()),
            items: Vec::new(),
            files_changed: false,
        }));
        Report {
            kind: plan.kind(),
            sites,
        }
    }

    /// The sites of `plan` that have steps, resolved again from the
    /// inventory; those that no longer resolve, as failures.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan
    /// * `reports` - The reports made already (sites without steps)
    fn sites_to_apply<'p>(
        &self,
        plan: &'p BatchPlan<Bound>,
        reports: &[Option<SiteReport>],
    ) -> (Vec<ResolvedSite>, Vec<(usize, &'p SitePlan, SiteError)>) {
        let mut sites = Vec::new();
        let mut problems = Vec::new();
        for (index, site) in plan.sites().iter().enumerate() {
            if reports.get(index).is_some_and(Option::is_some) {
                continue;
            }
            match self.inventory.resolve_site(&site.site) {
                Ok(resolved) => sites.push(resolved),
                Err(error) => problems.push((index, site, SiteError::from(&error))),
            }
        }
        (sites, problems)
    }

    /// One transport per distinct server of `sites`.
    ///
    /// # Arguments
    ///
    /// * `sites` - The sites
    fn transports_for(&self, sites: &[ResolvedSite]) -> HashMap<String, Arc<dyn Transport>> {
        let mut map = HashMap::new();
        for site in sites {
            map.entry(site.server.id.clone())
                .or_insert_with(|| self.transports.transport(&site.server));
        }
        map
    }

    /// Plan, read what the plan still needs, and plan again until it is
    /// complete (P6.1: at most 3 passes). A site whose read fails moves to
    /// `failed`.
    ///
    /// # Arguments
    ///
    /// * `request` - What to do
    /// * `options` - Run options
    /// * `open` - The sites that passed the preflight so far
    /// * `failed` - The sites that failed it
    /// * `reporter` - Receives the events
    ///
    /// # Errors
    ///
    /// The planner's input errors.
    async fn plan_until_complete(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        open: &mut Vec<OpenSite<'_>>,
        failed: &mut Vec<SiteFailure>,
        reporter: &dyn SiteReporter,
    ) -> Result<BatchPlan<Unbound>> {
        let mut pass = 1;
        loop {
            let inputs: Vec<SiteInput> = open.iter().map(|site| site.input.clone()).collect();
            let batch = plan_gated(
                request.clone(),
                options,
                &self.hints,
                &inputs,
                self.multisite_mutations,
            )?;
            if batch.is_complete() {
                return Ok(batch);
            }
            if pass == MAX_PASSES {
                drop_incomplete(&batch, open, failed);
                continue;
            }
            pass += 1;
            // A vector, not a lazy `map`: rustc cannot prove a closure in
            // the future general enough for it to be `Send` (as the runner).
            let mut reads = Vec::with_capacity(open.len());
            for (site, planned) in open.iter_mut().zip(batch.sites()) {
                reads.push(site.read_pending(planned, reporter, self.read_retries));
            }
            let results = fan_out(reads, self.jobs).await;
            let mut index = 0;
            open.retain(|_| {
                let keep = match results.get(index) {
                    Some(Err(failure)) => {
                        failed.push(failure.clone());
                        false
                    }
                    _ => true,
                };
                index += 1;
                keep
            });
        }
    }
}

/// Fail the sites of `batch` that still have pending reads after the last
/// pass (never expected: the planner's reads only grow).
///
/// # Arguments
///
/// * `batch` - The last plan
/// * `open` - The open sites (those failed are removed)
/// * `failed` - The failed sites
fn drop_incomplete(
    batch: &BatchPlan<Unbound>,
    open: &mut Vec<OpenSite<'_>>,
    failed: &mut Vec<SiteFailure>,
) {
    let incomplete: Vec<&str> = batch
        .sites()
        .iter()
        .filter(|site| !site.pending_reads.is_empty())
        .map(|site| site.site.as_str())
        .collect();
    open.retain(|site| {
        let keep = !incomplete.contains(&site.input.site.as_str());
        if !keep {
            failed.push(SiteFailure::new(
                site.input.site.clone(),
                SiteError {
                    code: Code::Undetermined,
                    message: format!("the plan still needs reads after {MAX_PASSES} passes"),
                },
            ));
        }
        keep
    });
}

/// `failed` in the order of `sites` (the targets).
///
/// # Arguments
///
/// * `failed` - The failures
/// * `sites` - The targets, in order
fn in_target_order(mut failed: Vec<SiteFailure>, sites: &[ResolvedSite]) -> Vec<SiteFailure> {
    failed.sort_by_key(|failure| sites.iter().position(|site| site.id == failure.site));
    failed
}

/// The transport of `site`'s server.
///
/// # Arguments
///
/// * `transports` - By server id ([`SiteManager::transports_for`])
/// * `site` - The site
fn transport_of<'m>(
    transports: &'m HashMap<String, Arc<dyn Transport>>,
    site: &ResolvedSite,
) -> Option<&'m dyn Transport> {
    transports
        .get(&site.server.id)
        .map(|transport| transport.as_ref())
}

/// The error of a site whose server has no transport (never expected:
/// every target's server gets one).
fn no_transport() -> crate::Error {
    crate::Error::InvalidInput {
        subject: "site manager".into(),
        problems: vec![crate::Problem::new(
            "server",
            "no transport for the site's server",
        )],
    }
}

/// A site's preflight: probe, then `plugin list`.
///
/// # Arguments
///
/// * `transport` - The site's server
/// * `site` - The site
/// * `reporter` - Receives the events
///
/// # Errors
///
/// The probe's or the read's.
async fn preflight<'t>(
    transport: Option<&'t dyn Transport>,
    site: &ResolvedSite,
    reporter: &dyn SiteReporter,
) -> Result<(Session<'t>, SitePlugins)> {
    let transport = transport.ok_or_else(no_transport)?;
    let commands = SiteCommands::new(reporter, site.id.clone());
    step(reporter, site, "probing");
    let session = commands.open(transport, site).await?;
    step(reporter, site, "reading plugins");
    let plugins = commands.read(&session, Read::List).await?;
    Ok((session, plugins))
}

/// Report that `site` moved to `what`.
///
/// # Arguments
///
/// * `reporter` - Receives the event
/// * `site` - The site
/// * `what` - What it does now
fn step(reporter: &dyn SiteReporter, site: &ResolvedSite, what: &str) {
    reporter.report(&SiteEvent::SiteStep {
        site: site.id.clone(),
        step: what.into(),
    });
}

/// Report that site `site` moved to `what` (by id).
///
/// # Arguments
///
/// * `reporter` - Receives the event
/// * `site` - The site's id
/// * `what` - What it does now
fn step_of(reporter: &dyn SiteReporter, site: &str, what: &str) {
    reporter.report(&SiteEvent::SiteStep {
        site: site.to_string(),
        step: what.into(),
    });
}

/// A site that passed its preflight: its session, its reads, and the
/// planner's input built from them.
struct OpenSite<'t> {
    /// The probed site.
    session: Session<'t>,
    /// `plugin list`.
    plugins: SitePlugins,
    /// `REGULAR_PLUGINS`, once read.
    regular: Option<SitePlugins>,
    /// The planner's input.
    input: SiteInput,
}

impl<'t> OpenSite<'t> {
    /// A site with its probe and plugin list.
    ///
    /// # Arguments
    ///
    /// * `session` - The probed site
    /// * `plugins` - Its `plugin list`
    fn new(session: Session<'t>, plugins: SitePlugins) -> Self {
        let input = SiteInput::new(
            session.site_id(),
            PlanFacts::of(session.probe()),
            plugins.list().clone(),
        );
        Self {
            session,
            plugins,
            regular: None,
            input,
        }
    }

    /// Read what `planned` still needs into the input: `REGULAR_PLUGINS`
    /// first (it may resolve plugins the `Requires Plugins` reads name),
    /// then each `Requires Plugins`, then the multisite snippets
    /// (`PLUGIN_HEADERS`, `SUBSITE_ACTIVATIONS`); each read tried again on
    /// a connection failure and reported ([`SiteCommands`]).
    ///
    /// # Arguments
    ///
    /// * `planned` - The site's last plan
    /// * `reporter` - Receives the events
    /// * `retries` - When a read is tried again ([`Retries::READS`])
    ///
    /// # Errors
    ///
    /// The site's failure: a read that failed fails the site (plan §4.4).
    async fn read_pending(
        &mut self,
        planned: &SitePlan,
        reporter: &dyn SiteReporter,
        retries: Retries,
    ) -> std::result::Result<(), SiteFailure> {
        let site = self.input.site.clone();
        let commands = SiteCommands::new(reporter, site.clone());
        let fail = |error: SiteError| SiteFailure::new(site.clone(), error);
        let pending = &planned.pending_reads;
        if pending.regular && self.regular.is_none() {
            reporter.report(&SiteEvent::SiteStep {
                site: site.clone(),
                step: "reading regular plugins".into(),
            });
            let session = &self.session;
            let regular = commands
                .retrying(retries, || commands.read(session, Read::Regular))
                .await
                .map_err(|error| fail(SiteError::from(&error)))?;
            self.input.regular = Some(regular.list().clone());
            self.regular = Some(regular);
        }
        for slug in &pending.requires {
            let requires = self
                .requires(slug, &commands, retries)
                .await
                .map_err(fail)?;
            self.input.requires.insert(slug.clone(), requires);
        }
        let session = &self.session;
        if pending.headers && self.input.headers.is_none() {
            step_of(reporter, &site, "reading plugin headers");
            let headers = commands
                .retrying(retries, || commands.plugin_headers(session))
                .await
                .map_err(|error| fail(SiteError::from(&error)))?;
            self.input.headers = Some(headers);
        }
        if pending.subsites && self.input.subsites.is_none() {
            step_of(reporter, &site, "reading the network's activations");
            let subsites = commands
                .retrying(retries, || commands.subsite_activations(session))
                .await
                .map_err(|error| fail(SiteError::from(&error)))?;
            self.input.subsites = Some(subsites);
        }
        Ok(())
    }

    /// `slug`'s `Requires Plugins` slugs.
    ///
    /// # Arguments
    ///
    /// * `slug` - An installed plugin the plan activates or deactivates
    /// * `commands` - Runs and reports the read
    /// * `retries` - When the read is tried again
    ///
    /// # Errors
    ///
    /// Why it could not be read.
    async fn requires(
        &self,
        slug: &Slug,
        commands: &SiteCommands<'_>,
        retries: Retries,
    ) -> std::result::Result<Vec<Slug>, SiteError> {
        let target = self
            .plugins
            .resolve(slug)
            .or_else(|| self.regular.as_ref().and_then(|r| r.resolve(slug)))
            .ok_or_else(|| SiteError {
                code: Code::Undetermined,
                message: format!("'{slug}' cannot be named to read its Requires Plugins"),
            })?;
        let run = commands
            .retrying(retries, || {
                commands.run_on(&self.session, &target, TargetOp::RequiresPlugins)
            })
            .await
            .map_err(|error| SiteError::from(&error))?;
        let resolved = self
            .session
            .target(&target)
            .map_err(|error| SiteError::from(&error))?;
        parse::requires_plugins(&run.output(), resolved)
            .map(|parsed| parsed.value.slugs)
            .map_err(|error| SiteError::from(&error))
    }
}

/// A site without steps: its items as planned (nothing to connect for).
///
/// # Arguments
///
/// * `site` - Its plan
fn planned_only(site: &SitePlan) -> SiteReport {
    SiteReport {
        site: site.site.clone(),
        error: None,
        items: site
            .items
            .iter()
            .map(|item| ItemReport::planned(item, None))
            .collect(),
        files_changed: false,
    }
}

/// Apply one site's plan: probe again, then run the executor.
///
/// # Arguments
///
/// * `transport` - The site's server
/// * `site` - The site
/// * `plan` - Its plan
/// * `sources` - The batch's sources
/// * `reporter` - Receives the events
/// * `retries` - When reads are tried again
///
/// # Errors
///
/// A failed probe (nothing ran).
async fn apply_site(
    transport: Option<&dyn Transport>,
    site: &ResolvedSite,
    plan: Option<&SitePlan>,
    sources: &[PlannedSource],
    reporter: &dyn SiteReporter,
    retries: Retries,
) -> Result<SiteReport> {
    let (transport, plan) = transport.zip(plan).ok_or_else(no_transport)?;
    step(reporter, site, "probing");
    let session = SiteCommands::new(reporter, site.id.clone())
        .open(transport, site)
        .await?;
    Ok(Executor::new(&session, plan, sources, reporter, retries)
        .with_ownership(site.ownership.value)
        .run()
        .await)
}

#[cfg(test)]
mod tests;

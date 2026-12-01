//! [`SiteManager`]: the library's entry point for lifecycle work on the
//! sites of an inventory (plan §4.4, §8.1): preflight and planning
//! ([`SiteManager::plan`]), then applying a bound plan
//! ([`SiteManager::apply`]); status queries ([`SiteManager::status`],
//! read-only); one WP-CLI command passed through ([`SiteManager::run_wp`],
//! plan §6.12, under the site lock); the probe and the plugin list ([`SiteManager::probe`],
//! [`SiteManager::list`], read-only, in [`reads`]).
//!
//! - **Preflight** (per site, at most `jobs` at once, reads retried on
//!   connection failures): connect, probe ([`Session::open`]), read the
//!   plugins; then the planner's pending reads (`Requires Plugins`,
//!   `REGULAR_PLUGINS`), planning again until the plan is complete
//!   ([`BatchPlan::is_complete`]). A site whose probe or any read fails is
//!   failed ([`BatchPlan::failed`]) and dropped from the inputs; the
//!   others' plans do not change (each site is planned on its own input).
//! - **Apply** (per site in parallel, never retried): a fresh probe (the
//!   WordPress user is never reused from the plan's), the site lock
//!   ([`SiteLock`], plan §6.13: waits up to `lock_wait`, else
//!   `site_locked`), the executor ([`crate::ops::apply`]; the fresh
//!   probe's `DISALLOW_FILE_MODS` is gated again with the plan's
//!   `--allow-file-mods`; an install stages its packages first,
//!   [`crate::ops::install`]), then the lock's
//!   release, except after an in-flight command: then nothing more is
//!   sent to the site, the lock is left to expire and the staging
//!   directory to the 24 h sweep (plan §6.4 Always-run); the site's report
//!   says so ([`SiteWarning`]). Sites whose plan has no step need no
//!   connection.
//! - **Same install:** sites of one server whose probes found the same
//!   plugins directory are one WordPress install. When their lock paths
//!   (`remote_tmp_dir` + the name keyed on that directory) are the same,
//!   they share the lock, so they are changed one after the other: a batch
//!   warning ([`PlanWarning::SameInstall`]). When they differ (another
//!   `remote_tmp_dir`), nothing would keep them from changing the install
//!   at once, so every site of that install fails its preflight
//!   (`invalid_input`) and is not planned.
//!
//! An install's plan reads the variant markers of the installed plugins it
//! replaces (plan §6.9, [`crate::ops::model::PendingReads::variants`]), so
//! it names the variant replaced (`replace pro-de 5.7.6 → pro-en 5.7.7`).

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::error::{Code, Result};
use crate::hints::PluginHints;
use crate::inventory::{Inventory, OwnershipPolicy, ResolvedServer, ResolvedSite, Targets};
use crate::ops::apply::Executor;
use crate::ops::events::{SITE_LOCK, SiteCommands};
use crate::ops::list::plugin_variants;
use crate::ops::lock::{
    DEFAULT_LOCK_WAIT, LockSite, LockWarning, Removal, SiteLock, local_holder, may_remain,
};
use crate::ops::model::{
    OperationKind, OperationRequest, OwnerPrecheck, PlanFacts, PlanOptions, PlanUser, PlanWarning,
    SiteInput, SitePlan, SiteVariant,
};
use crate::ops::ownership::run::Ownership;
use crate::ops::ownership::{Allowed, entry_of};
use crate::ops::plan::{BatchPlan, Bound, MULTISITE_MUTATIONS, PlannedSource, Unbound, plan_gated};
use crate::ops::report::{ItemReport, Report, SiteError, SiteFailure, SiteReport, SiteWarning};
use crate::ops::run::{RunReport, SiteRunReport, WpRun, run_site};
use crate::ops::runner::{DEFAULT_JOBS, Retries, Runner, fan_out};
use crate::ops::staging::StagingSite;
use crate::ops::status::{Query, SiteStatusRun, StatusReport, check_query, run_status};
use crate::problem::quoted;
use crate::progress::{SiteEvent, SiteReporter};
use crate::remote::{LockHolder, SshOptions, SshTransport, Transport};
use crate::session::{Read, Session, SitePlugins, SiteTarget, TargetOp};
use crate::wp::Slug;
use crate::wp::parse;

mod reads;

pub use reads::{ListReport, ProbeReport, SiteResult, SitesReport};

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
    /// How long a site's apply waits for its busy lock.
    lock_wait: Duration,
}

impl SessionOptions {
    /// Options with these SSH settings, [`DEFAULT_JOBS`] sites at once and
    /// a [`DEFAULT_LOCK_WAIT`] wait for a busy site lock.
    ///
    /// # Arguments
    ///
    /// * `ssh` - The base SSH options (clones share their limits)
    pub fn new(ssh: SshOptions) -> Self {
        Self {
            ssh,
            jobs: NonZeroUsize::new(DEFAULT_JOBS).unwrap_or(NonZeroUsize::MIN),
            lock_wait: DEFAULT_LOCK_WAIT,
        }
    }

    /// The same options, waiting up to `wait` for a busy site lock before
    /// `site_locked` (plan §6.13, `--lock-wait`).
    ///
    /// # Arguments
    ///
    /// * `wait` - The wait (`ZERO`: one try)
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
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
    /// How long a site's apply waits for its busy lock.
    lock_wait: Duration,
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
            lock_wait: options.lock_wait,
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
            lock_wait: DEFAULT_LOCK_WAIT,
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

    /// The same manager, waiting up to `wait` for a busy lock (tests).
    ///
    /// # Arguments
    ///
    /// * `wait` - The wait
    #[cfg(test)]
    pub(crate) fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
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
    /// ([`BatchPlan::is_complete`]); the others in [`BatchPlan::failed`]
    /// (with the sites of one install that lock it in different places:
    /// `invalid_input`).
    ///
    /// # Errors
    ///
    /// Bad targets ([`Inventory::resolve_targets`]) or a request no site
    /// can satisfy ([`plan`](crate::ops::plan::plan)); both before any site
    /// is contacted.
    pub async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> Result<BatchPlan<Unbound>> {
        let resolved = self.inventory.resolve_targets(targets)?;
        // The planner refuses such a request (no slug, an unknown project,
        // a bad source) whatever the sites hold: ask it with none first.
        plan_gated(
            request.clone(),
            options,
            &self.hints,
            &[],
            self.multisite_mutations,
        )?;
        let transports = self.transports_for(&resolved.sites);
        let runner = Runner::new(self.jobs).with_retries(self.read_retries);
        let runs = runner
            .run(&resolved.sites, reporter, |site| {
                preflight(transport_of(&transports, site), site, reporter)
            })
            .await;
        let mut failed = Vec::new();
        let mut open = Vec::new();
        let mut installs = Vec::new();
        for run in runs {
            match run.outcome {
                Ok((session, plugins)) => {
                    installs.push(Install::of(run.site, session.probe()));
                    open.push(OpenSite::new(session, plugins, run.site.ownership.value));
                }
                Err(error) => failed.push(SiteFailure::new(&run.site.id, SiteError::from(&error))),
            }
        }
        let (warnings, unsafe_installs) = check_installs(&installs, &resolved.sites);
        open.retain(|site| {
            let id = site.session.site_id();
            !unsafe_installs.iter().any(|failure| failure.site == id)
        });
        failed.extend(unsafe_installs);
        let batch = self
            .plan_until_complete(request, options, &mut open, &mut failed, reporter)
            .await?;
        let users = open
            .iter()
            .map(|site| (site.input.site.clone(), PlanUser::of(site.session.probe())));
        let off = |id: &str| {
            resolved
                .sites
                .iter()
                .any(|site| site.id == id && site.ownership.value == OwnershipPolicy::Off)
        };
        Ok(batch
            .skip_unchecked(off)
            .with_failed(in_target_order(failed, &resolved.sites))
            .with_wp_users(users)
            .with_warnings(warnings))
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

    /// Run one WP-CLI command on `targets` (plan §6.12, `wp run`): probe
    /// every site (reads retried on connection failures), check which are
    /// one install (as [`SiteManager::plan`] does),
    /// then run on each site at once (at most `jobs`), never retried, under
    /// the site lock ([`crate::ops::run`]).
    ///
    /// # Arguments
    ///
    /// * `targets` - The sites
    /// * `run` - The command; a may-write one must allow writes
    /// * `reporter` - Receives the events
    ///
    /// # Returns
    ///
    /// Every site's run, in target order ([`RunReport::exit_code`]); a
    /// site whose probe failed, or that is one install with another site
    /// locking it elsewhere, never runs.
    ///
    /// # Errors
    ///
    /// A may-write command without [`WpRun::allow_writes`]
    /// ([`WpRun::check_allowed`]) or bad targets
    /// ([`Inventory::resolve_targets`]); nothing is reached then.
    pub async fn run_wp(
        &self,
        targets: &Targets,
        run: WpRun,
        reporter: &dyn SiteReporter,
    ) -> Result<RunReport> {
        run.check_allowed()?;
        let resolved = self.inventory.resolve_targets(targets)?;
        let transports = self.transports_for(&resolved.sites);
        let runner = Runner::new(self.jobs).with_retries(self.read_retries);
        let probes = runner
            .run(&resolved.sites, reporter, |site| {
                open_site(transport_of(&transports, site), site, reporter)
            })
            .await;
        let mut reports = Vec::new();
        let mut open = HashMap::new();
        let mut installs = Vec::new();
        for probed in probes {
            match probed.outcome {
                Ok(session) => {
                    installs.push(Install::of(probed.site, session.probe()));
                    open.insert(probed.site.id.clone(), session);
                }
                Err(error) => reports.push(SiteRunReport::failed(
                    &probed.site.id,
                    SiteError::from(&error),
                )),
            }
        }
        let (batch_warnings, unsafe_installs) = check_installs(&installs, &resolved.sites);
        for failure in unsafe_installs {
            open.remove(&failure.site);
            reports.push(SiteRunReport::failed(failure.site, failure.error));
        }
        let ready: Vec<ResolvedSite> = resolved
            .sites
            .iter()
            .filter(|site| open.contains_key(&site.id))
            .cloned()
            .collect();
        let runs = Runner::new(self.jobs)
            .run(&ready, reporter, |site| {
                run_one(open.get(&site.id), site, &run, reporter, self.lock_wait)
            })
            .await;
        reports.extend(runs.into_iter().map(|run| match run.outcome {
            Ok(report) => report,
            Err(error) => SiteRunReport::failed(&run.site.id, SiteError::from(&error)),
        }));
        reports.sort_by_key(|report| resolved.sites.iter().position(|s| s.id == report.site));
        Ok(RunReport {
            classification: run.classification().clone(),
            sites: reports,
            warnings: resolved.warnings,
            batch_warnings,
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
                    Pacing {
                        kind: plan.kind(),
                        retries: self.read_retries,
                        lock_wait: self.lock_wait,
                        allow_file_mods: plan.options().allow_file_mods,
                    },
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
            warnings: Vec::new(),
            wp_user: None,
        }));
        Report {
            kind: plan.kind(),
            sites,
        }
    }

    /// The site lock of `site` (plan §6.13): probe it, then read the lock
    /// (as the identity; nothing is changed).
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `reporter` - Receives the events
    ///
    /// # Returns
    ///
    /// The lock, or `None` when the site has none.
    ///
    /// # Errors
    ///
    /// An unknown site, the probe's errors, [`crate::Error::Lock`], a
    /// transport failure.
    pub async fn lock_holder(
        &self,
        site: &str,
        reporter: &dyn SiteReporter,
    ) -> Result<Option<LockHolder>> {
        let (resolved, transport) = self.one_site(site)?;
        let commands = SiteCommands::new(reporter, site);
        let session = commands.open(transport.as_ref(), &resolved).await?;
        let lock_site = LockSite::new(session.probe(), &resolved)?;
        let recorder = commands.recording(transport.as_ref(), SITE_LOCK);
        crate::ops::lock::read(&recorder, &lock_site).await
    }

    /// Remove `site`'s lock if it is still the one `shown` (its token):
    /// `apvm site unlock` after the confirmation (plan §6.13, P7.4).
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `shown` - The lock [`SiteManager::lock_holder`] returned
    /// * `reporter` - Receives the events
    ///
    /// # Errors
    ///
    /// As [`SiteManager::lock_holder`].
    pub async fn unlock(
        &self,
        site: &str,
        shown: &LockHolder,
        reporter: &dyn SiteReporter,
    ) -> Result<Removal> {
        let (resolved, transport) = self.one_site(site)?;
        let commands = SiteCommands::new(reporter, site);
        let session = commands.open(transport.as_ref(), &resolved).await?;
        let lock_site = LockSite::new(session.probe(), &resolved)?;
        let recorder = commands.recording(transport.as_ref(), SITE_LOCK);
        crate::ops::lock::remove(&recorder, &lock_site, shown.token()).await
    }

    /// `site` resolved, and its server's transport.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    fn one_site(&self, site: &str) -> Result<(ResolvedSite, Arc<dyn Transport>)> {
        let resolved = self.inventory.resolve_site(site)?;
        let transport = self.transports.transport(&resolved.server);
        Ok((resolved, transport))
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
                reads.push(site.read_pending(planned, &self.hints, reporter, self.read_retries));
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

/// Probe `site` for a `wp run`.
///
/// # Arguments
///
/// * `transport` - The site's server
/// * `site` - The site
/// * `reporter` - Receives the events
///
/// # Errors
///
/// The probe's, or no transport (never expected).
async fn open_site<'t>(
    transport: Option<&'t dyn Transport>,
    site: &ResolvedSite,
    reporter: &dyn SiteReporter,
) -> Result<Session<'t>> {
    let transport = transport.ok_or_else(no_transport)?;
    step(reporter, site, "probing");
    SiteCommands::new(reporter, site.id.clone())
        .open(transport, site)
        .await
}

/// One probed site's `wp run` ([`run_site`]).
///
/// # Arguments
///
/// * `session` - The site's session ([`open_site`])
/// * `site` - The site
/// * `run` - The command
/// * `reporter` - Receives the events
/// * `lock_wait` - How long to wait for a busy lock
///
/// # Errors
///
/// [`run_site`]'s, or no session (never expected: only probed sites run).
async fn run_one(
    session: Option<&Session<'_>>,
    site: &ResolvedSite,
    run: &WpRun,
    reporter: &dyn SiteReporter,
    lock_wait: Duration,
) -> Result<SiteRunReport> {
    let session = session.ok_or_else(no_transport)?;
    run_site(session, site, run, reporter, lock_wait).await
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
    /// The site's `ownership` policy (the owner pre-check's).
    policy: OwnershipPolicy,
}

impl<'t> OpenSite<'t> {
    /// A site with its probe and plugin list.
    ///
    /// # Arguments
    ///
    /// * `session` - The probed site
    /// * `plugins` - Its `plugin list`
    /// * `policy` - The site's `ownership` policy
    fn new(session: Session<'t>, plugins: SitePlugins, policy: OwnershipPolicy) -> Self {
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
            policy,
        }
    }

    /// Read what `planned` still needs into the input: `REGULAR_PLUGINS`
    /// first (it may resolve plugins the `Requires Plugins` reads name),
    /// then each `Requires Plugins`, then the multisite snippets
    /// (`PLUGIN_HEADERS`, `SUBSITE_ACTIVATIONS`), the owner pre-checks and
    /// the variant markers; each read tried again on a connection failure
    /// and reported ([`SiteCommands`]).
    ///
    /// # Arguments
    ///
    /// * `planned` - The site's last plan
    /// * `hints` - What apvm knows about its plugins (variant markers)
    /// * `reporter` - Receives the events
    /// * `retries` - When a read is tried again ([`Retries::READS`])
    ///
    /// # Errors
    ///
    /// The site's failure: a read that failed fails the site (plan §4.4).
    async fn read_pending(
        &mut self,
        planned: &SitePlan,
        hints: &PluginHints,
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
                .retrying(retries, || commands.subsite_activations(session, None))
                .await
                .map_err(|error| fail(SiteError::from(&error)))?;
            self.input.subsites = Some(subsites);
        }
        for slug in &pending.owners {
            if self.input.owners.contains_key(slug) {
                continue;
            }
            step_of(reporter, &site, "checking plugin owners");
            let precheck = self
                .owner_precheck(slug, &commands, retries)
                .await
                .map_err(fail)?;
            self.input.owners.insert(slug.clone(), precheck);
        }
        let unread: Vec<Slug> = (pending.variants.iter())
            .filter(|slug| !self.input.variants.contains_key(*slug))
            .cloned()
            .collect();
        if !unread.is_empty() {
            step_of(reporter, &site, "checking variants");
            let variants = self
                .variants(&unread, hints, &commands, retries, reporter)
                .await
                .map_err(fail)?;
            self.input.variants.extend(variants);
        }
        Ok(())
    }

    /// The variants of the installed plugins `slugs` ([`plugin_variants`]):
    /// named by the plugin list, else by the `REGULAR_PLUGINS` read; one
    /// neither names, or whose markers cannot tell, is
    /// [`SiteVariant::Unknown`] (so each slug is read once). Ambiguous or
    /// unreadable markers are reported as site warnings.
    ///
    /// # Arguments
    ///
    /// * `slugs` - Installed plugins whose hints declare variants
    /// * `hints` - What apvm knows about its plugins
    /// * `commands` - Retries and reports the read
    /// * `retries` - When the read is tried again
    /// * `reporter` - Receives the marker command and the warnings
    ///
    /// # Errors
    ///
    /// Why the markers could not be read (a read that failed fails the
    /// site).
    async fn variants(
        &self,
        slugs: &[Slug],
        hints: &PluginHints,
        commands: &SiteCommands<'_>,
        retries: Retries,
        reporter: &dyn SiteReporter,
    ) -> std::result::Result<BTreeMap<Slug, SiteVariant>, SiteError> {
        let lists = [
            Some(self.plugins.list()),
            self.regular.as_ref().map(SitePlugins::list),
        ];
        let mut found = BTreeMap::new();
        for list in lists.into_iter().flatten() {
            let left: Vec<Slug> = (slugs.iter())
                .filter(|slug| !found.contains_key(*slug))
                .cloned()
                .collect();
            if left.is_empty() {
                break;
            }
            let session = &self.session;
            let (variants, warnings) = commands
                .retrying(retries, || {
                    plugin_variants(session, hints, list, &left, reporter)
                })
                .await
                .map_err(|error| SiteError::from(&error))?;
            for warning in warnings {
                reporter.report(&SiteEvent::SiteWarning {
                    site: self.input.site.clone(),
                    message: warning.to_string(),
                });
            }
            found.extend(variants);
        }
        for slug in slugs {
            found.entry(slug.clone()).or_insert(SiteVariant::Unknown);
        }
        Ok(found)
    }

    /// The owner pre-check of `slug` before its removal (plan §6.5 pass
    /// 0): [`OwnerPrecheck::Clear`] without a check under `ownership: off`.
    ///
    /// # Arguments
    ///
    /// * `slug` - An installed plugin the plan removes
    /// * `commands` - Runs and reports the read
    /// * `retries` - When the read is tried again
    ///
    /// # Errors
    ///
    /// Why it could not be checked (a read that failed fails the site).
    async fn owner_precheck(
        &self,
        slug: &Slug,
        commands: &SiteCommands<'_>,
        retries: Retries,
    ) -> std::result::Result<OwnerPrecheck, SiteError> {
        let Some(allowed) = Allowed::of(self.policy, true) else {
            return Ok(OwnerPrecheck::Clear);
        };
        let target = self.target_of(slug, "check its owner")?;
        let row = self
            .session
            .target(&target)
            .map_err(|error| SiteError::from(&error))?
            .row();
        let entry = entry_of(&self.session.probe().plugins_dir.path, row)
            .map_err(|error| SiteError::from(&error))?;
        Ownership::new(&self.session, commands, retries)
            .precheck(slug, &entry, allowed)
            .await
    }

    /// How `slug` is named on the site, from the plugin list or the
    /// `REGULAR_PLUGINS` read.
    ///
    /// # Arguments
    ///
    /// * `slug` - An installed plugin
    /// * `why` - What it is named for (`read its Requires Plugins`)
    ///
    /// # Errors
    ///
    /// `undetermined` when neither read names it.
    fn target_of(&self, slug: &Slug, why: &str) -> std::result::Result<SiteTarget<'_>, SiteError> {
        self.plugins
            .resolve(slug)
            .or_else(|| self.regular.as_ref().and_then(|r| r.resolve(slug)))
            .ok_or_else(|| SiteError {
                code: Code::Undetermined,
                message: format!("'{slug}' cannot be named to {why}"),
            })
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
        let target = self.target_of(slug, "read its Requires Plugins")?;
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
        warnings: Vec::new(),
        wp_user: None,
    }
}

/// How a site's apply runs: the operation (the lock's holder), read
/// retries and the lock's wait.
#[derive(Debug, Clone, Copy)]
struct Pacing {
    /// The operation.
    kind: OperationKind,
    /// When reads are tried again.
    retries: Retries,
    /// How long to wait for a busy lock.
    lock_wait: Duration,
    /// `--allow-file-mods`, as planned (the fresh probe is gated again).
    allow_file_mods: bool,
}

/// Apply one site's plan: probe again, take the site lock, run the
/// executor (which keeps the lock before each step, [`SiteLock::keep`],
/// and stages an install's packages in the site's `remote_tmp_dir` as
/// [`StagingSite`] says), then release the lock (a lock lost meanwhile is
/// left alone and reported by the release), or leave it when a command
/// may still be running there (nothing more is sent, plan §6.4
/// Always-run).
///
/// # Arguments
///
/// * `transport` - The site's server
/// * `site` - The site
/// * `plan` - Its plan
/// * `sources` - The batch's sources
/// * `reporter` - Receives the events
/// * `pacing` - The operation, read retries and lock wait
///
/// # Returns
///
/// The site's report; a lock that could not be taken blocks every acting
/// item with its code (`site_locked`, …), nothing else ran.
///
/// # Errors
///
/// A failed probe (nothing ran), a refused lock path.
async fn apply_site(
    transport: Option<&dyn Transport>,
    site: &ResolvedSite,
    plan: Option<&SitePlan>,
    sources: &[PlannedSource],
    reporter: &dyn SiteReporter,
    pacing: Pacing,
) -> Result<SiteReport> {
    let (transport, plan) = transport.zip(plan).ok_or_else(no_transport)?;
    let commands = SiteCommands::new(reporter, site.id.clone());
    step(reporter, site, "probing");
    let session = commands.open(transport, site).await?;
    let lock_site = LockSite::new(session.probe(), site)?;
    let recorder = commands.recording(transport, SITE_LOCK);
    step(reporter, site, "locking");
    let waiting = |holder: Option<&LockHolder>| step(reporter, site, &waiting_for(holder));
    let holder = local_holder(pacing.kind.as_str());
    let path = lock_site.path().to_string();
    let lock = SiteLock::acquire(&recorder, lock_site, &holder, pacing.lock_wait, &waiting).await;
    let lock = match lock {
        Ok(lock) => lock,
        Err(error) => return Ok(not_locked(plan, &path, &error, reporter)),
    };
    warn_all(reporter, site, lock.warnings());
    let staging = StagingSite::new(session.probe(), site).map_err(|error| SiteError::from(&error));
    let executed = Executor::new(&session, plan, sources, reporter, pacing.retries)
        .with_ownership(site.ownership.value)
        .with_staging(staging)
        .with_file_mods(pacing.allow_file_mods)
        .with_heartbeat(&lock)
        .execute()
        .await;
    let found = lock.warnings().len();
    let warnings = match executed.in_flight {
        Some(command) => lock.leave(command),
        None => lock.release().await,
    };
    warn_all(reporter, site, warnings.get(found..).unwrap_or_default());
    let mut report = executed.report;
    // The user this probe resolved is the one every step acted as.
    report.wp_user = session.probe().wp_user.clone();
    report
        .warnings
        .extend(warnings.into_iter().map(SiteWarning::Lock));
    Ok(report)
}

/// The step shown while a site waits for its lock.
///
/// # Arguments
///
/// * `holder` - The lock's holder, if read
pub(crate) fn waiting_for(holder: Option<&LockHolder>) -> String {
    holder.map_or_else(
        || "waiting for the site lock".into(),
        |holder| format!("waiting for the site lock: {holder}"),
    )
}

/// The report of a site whose lock was not taken: its acting items
/// `blocked` with the error's code; when the lock may be this run's
/// anyway ([`may_remain`]), a warning that it expires.
///
/// # Arguments
///
/// * `plan` - The site's plan
/// * `path` - The lock's path
/// * `error` - Why it was not taken
/// * `reporter` - Receives the warning
fn not_locked(
    plan: &SitePlan,
    path: &str,
    error: &crate::Error,
    reporter: &dyn SiteReporter,
) -> SiteReport {
    let mut report = SiteReport::failed(&plan.site, &plan.items, SiteError::from(error));
    if may_remain(error) {
        let warning = LockWarning::MayRemain {
            path: path.to_string(),
        };
        reporter.report(&SiteEvent::SiteWarning {
            site: plan.site.clone(),
            message: warning.to_string(),
        });
        report.warnings.push(SiteWarning::Lock(warning));
    }
    report
}

/// Report each of `warnings` as a [`SiteEvent::SiteWarning`].
///
/// # Arguments
///
/// * `reporter` - Receives the events
/// * `site` - The site
/// * `warnings` - The warnings
fn warn_all(reporter: &dyn SiteReporter, site: &ResolvedSite, warnings: &[LockWarning]) {
    for warning in warnings {
        reporter.report(&SiteEvent::SiteWarning {
            site: site.id.clone(),
            message: warning.to_string(),
        });
    }
}

/// What makes two probed sites one install (the inventory server and the
/// physical path of the plugins directory), and where each locks it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Install {
    /// The site id.
    site: String,
    /// Its server's id.
    server: String,
    /// The plugins directory, as the probe's walk found it.
    plugins_dir: String,
    /// The site lock's path (`None`: its `remote_tmp_dir` cannot hold
    /// one; its apply fails anyway).
    lock: Option<String>,
}

impl Install {
    /// The install of `site`, as `probe` found it.
    ///
    /// # Arguments
    ///
    /// * `site` - The site
    /// * `probe` - Its probe
    fn of(site: &ResolvedSite, probe: &crate::wp::probe::SiteProbe) -> Self {
        Self {
            site: site.id.clone(),
            server: site.server.id.clone(),
            plugins_dir: probe.plugins_dir.path.clone(),
            lock: LockSite::new(probe, site)
                .ok()
                .map(|lock| lock.path().to_string()),
        }
    }

    /// Whether `other` is the same install.
    ///
    /// # Arguments
    ///
    /// * `other` - Another probed site
    fn same(&self, other: &Self) -> bool {
        self.server == other.server && self.plugins_dir == other.plugins_dir
    }
}

/// Sites that are one install (at least two `installs` of one server with
/// one plugins directory), sites in target order: a
/// [`PlanWarning::SameInstall`] when they share one lock path, else a
/// preflight failure (`invalid_input`) for each of them, since sites
/// locking one install in different places are not serialized. Two
/// spellings of one physical `remote_tmp_dir` count as different (apvm
/// cannot tell them apart before the lock runs); the remedy, one
/// `remote_tmp_dir` for every alias, is safe either way. A lock path
/// shared by different identities still serializes them (another
/// account's lock is waited for, never broken).
///
/// # Arguments
///
/// * `installs` - The probed sites
/// * `sites` - The targets, in order
fn check_installs(
    installs: &[Install],
    sites: &[ResolvedSite],
) -> (Vec<PlanWarning>, Vec<SiteFailure>) {
    let mut ordered: Vec<&Install> = installs.iter().collect();
    ordered.sort_by_key(|install| sites.iter().position(|site| site.id == install.site));
    let mut warnings = Vec::new();
    let mut failures = Vec::new();
    for (index, install) in ordered.iter().enumerate() {
        if ordered[..index].iter().any(|seen| seen.same(install)) {
            continue;
        }
        let group: Vec<&Install> = ordered[index..]
            .iter()
            .copied()
            .filter(|other| other.same(install))
            .collect();
        if group.len() < 2 {
            continue;
        }
        let shared = install.lock.is_some() && group.iter().all(|other| other.lock == install.lock);
        if shared {
            warnings.push(PlanWarning::SameInstall {
                sites: group.iter().map(|other| other.site.clone()).collect(),
                plugins_dir: install.plugins_dir.clone(),
            });
        } else {
            failures.extend(unserialized(&group));
        }
    }
    (warnings, failures)
}

/// The preflight failure of each site of `group`: one install whose sites
/// lock it in different places.
///
/// # Arguments
///
/// * `group` - The sites of one install, at least two, in target order
fn unserialized(group: &[&Install]) -> Vec<SiteFailure> {
    let names: Vec<String> = group.iter().map(|install| quoted(&install.site)).collect();
    let locks: Vec<String> = group
        .iter()
        .map(|install| {
            let lock = install
                .lock
                .as_deref()
                .map_or_else(|| "none".into(), quoted);
            format!("{}: {lock}", quoted(&install.site))
        })
        .collect();
    let message = format!(
        "sites {} are one WordPress install (plugins directory {}) but lock it in different \
         places ({}), so they could change it at the same time; give them the same \
         remote_tmp_dir, or target only one of them",
        names.join(", "),
        quoted(&group[0].plugins_dir),
        locks.join(", ")
    );
    group
        .iter()
        .map(|install| {
            let error = SiteError {
                code: Code::InvalidInput,
                message: message.clone(),
            };
            SiteFailure::new(&install.site, error)
        })
        .collect()
}

#[cfg(test)]
mod tests;

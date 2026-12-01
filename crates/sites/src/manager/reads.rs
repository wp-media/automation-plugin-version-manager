//! The read-only runs of a [`SiteManager`] that plan nothing (plan §8.1):
//! the probe ([`SiteManager::probe`], plan §6.2) and the plugin list
//! ([`SiteManager::list`], plan §5.3 `wp list`). Each resolves its targets
//! first (bad targets reach nothing), then works on at most `jobs` sites at
//! once through the manager's transports, one result per site in
//! inventory order: a site that fails never hides the others.

use crate::error::Result;
use crate::inventory::{ResolvedServer, ResolvedSite, TargetWarning, Targets};
use crate::ops::events::SiteCommands;
use crate::ops::list::{ListFilter, SiteListing, list_site};
use crate::ops::runner::{Runner, SiteRun};
use crate::progress::SiteReporter;
use crate::remote::Transport;
use crate::wp::SiteProbe;

use super::{SiteManager, no_transport, step, transport_of};

#[cfg(test)]
mod tests;

/// One site's result in a [`SitesReport`].
#[derive(Debug)]
pub struct SiteResult<T> {
    /// The site id.
    pub site: String,
    /// How many attempts were made (1 without a retry).
    pub attempts: u32,
    /// What the site gave, or why it could not.
    pub outcome: Result<T>,
}

impl<T> From<SiteRun<'_, T>> for SiteResult<T> {
    /// The owned form of a runner's result.
    fn from(run: SiteRun<'_, T>) -> Self {
        Self {
            site: run.site.id.clone(),
            attempts: run.attempts,
            outcome: run.outcome,
        }
    }
}

/// A read-only run's result: every site's, in inventory order, and what
/// to know about the selection.
#[derive(Debug)]
pub struct SitesReport<T> {
    /// Every site, in inventory order.
    pub sites: Vec<SiteResult<T>>,
    /// What to know about the selection of sites.
    pub warnings: Vec<TargetWarning>,
}

impl<T> SitesReport<T> {
    /// The report of `runs`.
    ///
    /// # Arguments
    ///
    /// * `runs` - The runner's results
    /// * `warnings` - The selection's warnings
    fn of(runs: Vec<SiteRun<'_, T>>, warnings: Vec<TargetWarning>) -> Self {
        Self {
            sites: runs.into_iter().map(SiteResult::from).collect(),
            warnings,
        }
    }

    /// Whether every site succeeded.
    pub fn ok(&self) -> bool {
        self.sites.iter().all(|site| site.outcome.is_ok())
    }
}

/// [`SiteManager::probe`]'s result.
pub type ProbeReport = SitesReport<SiteProbe>;

/// [`SiteManager::list`]'s result.
pub type ListReport = SitesReport<SiteListing>;

impl SiteManager {
    /// Probe `targets` (plan §6.2): who WP-CLI runs as, WordPress's facts,
    /// the WordPress user, what the identity can do. Read-only; never
    /// retried, as `apvm site test`: a diagnostic reports the first
    /// failure at once (plan P4.3).
    ///
    /// # Arguments
    ///
    /// * `targets` - The sites
    /// * `reporter` - Receives the events (step `probing`, each probe
    ///   script as a command)
    ///
    /// # Returns
    ///
    /// Every site's probe or failure, in inventory order.
    ///
    /// # Errors
    ///
    /// Bad targets ([`crate::Inventory::resolve_targets`]); nothing is
    /// reached then.
    pub async fn probe(
        &self,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> Result<ProbeReport> {
        let resolved = self.inventory.resolve_targets(targets)?;
        let transports = self.transports_for(&resolved.sites);
        let runs = Runner::new(self.jobs)
            .run(&resolved.sites, reporter, |site| {
                probe_site(transport_of(&transports, site), site, reporter)
            })
            .await;
        Ok(SitesReport::of(runs, resolved.warnings))
    }

    /// List the plugins of `targets` with their variants
    /// ([`crate::ops::list`]): read-only, no lock; reads are tried again
    /// on connection failures.
    ///
    /// # Arguments
    ///
    /// * `targets` - The sites
    /// * `filter` - Which plugins to show
    /// * `reporter` - Receives the events
    ///
    /// # Returns
    ///
    /// Every site's listing or failure, in inventory order.
    ///
    /// # Errors
    ///
    /// Bad targets; nothing is reached then.
    pub async fn list(
        &self,
        targets: &Targets,
        filter: &ListFilter,
        reporter: &dyn SiteReporter,
    ) -> Result<ListReport> {
        let resolved = self.inventory.resolve_targets(targets)?;
        let runner = Runner::new(self.jobs).with_retries(self.read_retries);
        let transports = |server: &ResolvedServer| self.transports.transport(server);
        let transports = &transports;
        let runs = runner
            .run(&resolved.sites, reporter, |site| async move {
                let transport = transports(&site.server);
                list_site(transport.as_ref(), site, &self.hints, filter, reporter).await
            })
            .await;
        Ok(SitesReport::of(runs, resolved.warnings))
    }
}

/// Probe one site (step `probing`, each probe script reported).
///
/// # Arguments
///
/// * `transport` - The site's server
/// * `site` - The site
/// * `reporter` - Receives the events
///
/// # Errors
///
/// The probe's errors.
async fn probe_site(
    transport: Option<&dyn Transport>,
    site: &ResolvedSite,
    reporter: &dyn SiteReporter,
) -> Result<SiteProbe> {
    let transport = transport.ok_or_else(no_transport)?;
    step(reporter, site, "probing");
    let session = SiteCommands::new(reporter, site.id.clone())
        .open(transport, site)
        .await?;
    Ok(session.probe().clone())
}

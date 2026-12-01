//! Test support for other crates (feature `test-support`, never in release
//! builds): a fake WordPress site behind [`SiteManager`]'s transport seam,
//! so a caller's tests can plan and apply through the real manager without
//! SSH.
//!
//! The fake is the crate's own test site (probe, `plugin list`, the site
//! lock, staging, `plugin install`, the lifecycle commands, ownership
//! checks): it answers as a single site at `/var/www/single`
//! (`http://single.test`) whose identity is `deploy` running WP-CLI as the
//! plugins directory's owner through sudo. Each plan and each apply probes
//! once (an apply probes only sites that run a step): queue one probe per call ([`FakeSite::queue_probes`]). Queued
//! replies answer only the probe's own commands, and a fake dropped with
//! replies left fails the test (it expected a probe that never ran).

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::inventory::{Inventory, ResolvedServer, Server, Site};
pub use crate::manager::Transports;
use crate::ops::apply::tests as fake;
use crate::remote::Transport;
use crate::wp::probe::tests::{Host, happy};
use crate::{PluginHints, Result, SiteManager};

/// The fake site's WordPress path.
const SITE_PATH: &str = "/var/www/single";

/// The fake site's URL.
const SITE_URL: &str = "http://single.test";

/// A fake WordPress site (see the [module docs](self)).
#[derive(Clone)]
pub struct FakeSite(Arc<fake::FakeSite>);

impl std::fmt::Debug for FakeSite {
    /// The commands run so far (the state has no `Debug`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("FakeSite").field(&self.ops()).finish()
    }
}

impl FakeSite {
    /// A site with `plugins` installed (each `<slug>/<slug>.php`, version
    /// `1.0` until an install sets the package's) and no probe queued.
    ///
    /// # Arguments
    ///
    /// * `plugins` - `(slug, status)` pairs (`active`, `inactive`, …)
    pub fn new(plugins: &[(&str, &str)]) -> Self {
        Self(Arc::new(fake::FakeSite::new(plugins, Vec::new())))
    }

    /// Queue `count` successful probes, one per plan and per apply to come
    /// (see the [module docs](self)).
    ///
    /// # Arguments
    ///
    /// * `count` - How many
    pub fn queue_probes(&self, count: usize) {
        let replies: Vec<_> = (0..count).flat_map(|_| happy(&Host::deploy())).collect();
        self.0.with(|state| state.probes.extend(replies));
    }

    /// The status of `slug` now (`absent` when not installed).
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    pub fn status(&self, slug: &str) -> String {
        self.0.status(slug)
    }

    /// The commands run so far after the probes, in order (`list`,
    /// `requires <slug>`, `own check`, `stage create`, `stage upload 1`,
    /// `install <slug>`, `uninstall <slug>`, `activate <slug>`, `boot`, …).
    pub fn ops(&self) -> Vec<String> {
        self.0.ops()
    }
}

/// The fakes' transports, by server id; an unknown server gets an empty
/// fake (no probe queued: its preflight fails).
struct Fakes(HashMap<String, Arc<fake::FakeSite>>);

impl Transports for Fakes {
    fn transport(&self, server: &ResolvedServer) -> Arc<dyn Transport> {
        let site = self.0.get(&server.id).cloned().unwrap_or_default();
        site as Arc<dyn Transport>
    }
}

/// A manager of `sites`: each id a site on its own server
/// (`srv-<id>`), all at the fake site's path and URL, two at a time; reads
/// are never retried.
///
/// # Arguments
///
/// * `sites` - `(site id, fake)` pairs
/// * `hints` - The plugin hints to plan with
///
/// # Errors
///
/// An id the inventory refuses ([`Inventory::add_site`]).
pub fn manager(sites: &[(&str, &FakeSite)], hints: PluginHints) -> Result<SiteManager> {
    let mut inventory = Inventory::new();
    let mut fakes = HashMap::new();
    for (id, site) in sites {
        let server = format!("srv-{id}");
        inventory.add_server(Server::new(&server, "203.0.113.1"))?;
        let mut entry = Site::new(*id, &server, SITE_PATH);
        entry.url = Some(SITE_URL.into());
        inventory.add_site(entry)?;
        fakes.insert(server, Arc::clone(&site.0));
    }
    let jobs = NonZeroUsize::MIN.saturating_add(1);
    Ok(SiteManager::with_transports(
        inventory,
        hints,
        Box::new(Fakes(fakes)),
        jobs,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NullReporter;
    use crate::Targets;
    use crate::error::Code;
    use crate::ops::model::{OperationRequest, PlanOptions};
    use crate::ops::report::{ItemReport, Outcome, Report, SiteReport};
    use crate::wp::Slug;

    /// `deactivate <names>`.
    fn deactivate(names: &[&str]) -> OperationRequest {
        let slugs = names.iter().map(|n| Slug::new(n).unwrap()).collect();
        OperationRequest::Deactivate {
            plugins: crate::ops::model::PluginSelection::Slugs(slugs),
            no_load: false,
        }
    }

    #[tokio::test]
    async fn the_fake_site_plans_and_applies_through_the_real_manager() {
        let site = FakeSite::new(&[("akismet", "active")]);
        site.queue_probes(1);
        let sites = manager(&[("one", &site)], PluginHints::default()).unwrap();
        let targets = Targets::all();
        let plan = sites
            .plan(
                deactivate(&["akismet"]),
                PlanOptions::default(),
                &targets,
                &NullReporter,
            )
            .await
            .unwrap();
        site.queue_probes(1);
        let report = sites
            .apply(plan.bind(Vec::new()).unwrap(), &NullReporter)
            .await;
        assert!(report.ok(), "{report:?}");
        assert_eq!(site.status("akismet"), "inactive");
        assert!(site.ops().contains(&"deactivate akismet".to_string()));
    }

    #[tokio::test]
    async fn a_plan_without_steps_reports_as_its_apply_would() {
        // `one` has nothing to deactivate (skipped, no step); `two` has no
        // probe queued and fails its preflight.
        let one = FakeSite::new(&[]);
        one.queue_probes(1);
        let two = FakeSite::new(&[]);
        let sites = manager(&[("one", &one), ("two", &two)], PluginHints::default()).unwrap();
        let plan = sites
            .plan(
                deactivate(&["akismet"]),
                PlanOptions::default(),
                &Targets::all(),
                &NullReporter,
            )
            .await
            .unwrap();
        assert!(plan.sites().iter().all(|site| site.steps.is_empty()));
        let planned = Report::of_plan(&plan);
        let applied = sites
            .apply(plan.bind(Vec::new()).unwrap(), &NullReporter)
            .await;
        assert_eq!(planned, applied);
        // Pinned field by field: `of_plan` and `apply` share the
        // constructors, so the equality alone cannot catch a change there.
        let [one_report, two_report] = planned.sites.as_slice() else {
            panic!("expected two sites: {planned:?}");
        };
        let expected_one = SiteReport {
            site: "one".into(),
            error: None,
            items: vec![ItemReport {
                slug: Slug::new("akismet").unwrap(),
                outcome: Outcome::Skipped,
                code: None,
                message: Some("not installed".into()),
                failure: None,
                switched_off: Vec::new(),
                steps_done: Vec::new(),
                warnings: Vec::new(),
                ownership: None,
            }],
            files_changed: false,
            warnings: Vec::new(),
            wp_user: None,
        };
        assert_eq!(one_report, &expected_one);
        let error = two_report.error.clone().expect("a preflight error");
        assert_eq!(error.code, Code::ProbeFailed, "{error:?}");
        let expected_two = SiteReport {
            site: "two".into(),
            error: Some(error),
            items: Vec::new(),
            files_changed: false,
            warnings: Vec::new(),
            wp_user: None,
        };
        assert_eq!(two_report, &expected_two);
        assert!(!planned.ok() && !planned.files_changed());
        // Nothing was sent to `one` beyond its preflight.
        let ops = one.ops();
        assert!(
            !ops.iter().any(|op| op.starts_with("deactivate")),
            "{ops:?}"
        );
    }
}

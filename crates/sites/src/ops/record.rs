//! What a result needs of the plan it applied ([`PlanRecord`]): a
//! [`Report`](super::report::Report) names steps by plan index and drops
//! the plan's warnings and notes, so the front ends' renderers look them up
//! here. Take the record before [`SiteManager::apply`](crate::SiteManager::apply)
//! consumes the plan.

use std::collections::HashMap;

use super::model::{Action, PlanItem, PlanNote, PlanWarning, SitePlan};
use super::plan::{BatchPlan, PlannedSource};
use crate::wp::Slug;

/// The applied plan's batch warnings, package sources and each site's
/// plan, by site id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanRecord {
    /// The batch's warnings.
    warnings: Vec<PlanWarning>,
    /// The install's package sources, by index (none for other operations).
    sources: Vec<PlannedSource>,
    /// Each planned site's plan.
    sites: HashMap<String, SitePlan>,
}

impl PlanRecord {
    /// The record of `plan`.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan about to be applied
    pub fn of<S>(plan: &BatchPlan<S>) -> Self {
        Self {
            warnings: plan.warnings().to_vec(),
            sources: plan.sources().to_vec(),
            sites: plan
                .sites()
                .iter()
                .map(|site| (site.site.clone(), site.clone()))
                .collect(),
        }
    }

    /// Step `step` of `site`'s plan; `None` for an unknown site or index.
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    /// * `step` - The step's index
    pub fn action(&self, site: &str, step: usize) -> Option<&Action> {
        let plan = self.sites.get(site)?;
        plan.steps.get(step).map(|step| &step.action)
    }

    /// The install's package sources, by index ([`Action::Install`]'s
    /// `source`; empty for other operations).
    pub fn sources(&self) -> &[PlannedSource] {
        &self.sources
    }

    /// `site`'s item `slug` as planned, with that site's plan and the
    /// item's index (none for an unknown site or plugin).
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    /// * `slug` - The item's plugin
    pub fn item(&self, site: &str, slug: &Slug) -> Option<(&SitePlan, usize, &PlanItem)> {
        let plan = self.sites.get(site)?;
        let (index, item) = (plan.items.iter().enumerate()).find(|(_, item)| &item.slug == slug)?;
        Some((plan, index, item))
    }

    /// The batch's warnings.
    pub fn warnings(&self) -> &[PlanWarning] {
        &self.warnings
    }

    /// `site`'s plan warnings (none for a site not planned).
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    pub fn site_warnings(&self, site: &str) -> &[PlanWarning] {
        self.sites
            .get(site)
            .map_or(&[], |plan| plan.warnings.as_slice())
    }

    /// The notes of `site`'s item `slug` (none for an unknown one).
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    /// * `slug` - The item's plugin
    pub fn notes(&self, site: &str, slug: &Slug) -> &[PlanNote] {
        self.sites
            .get(site)
            .and_then(|plan| plan.items.iter().find(|item| &item.slug == slug))
            .map_or(&[], |item| item.notes.as_slice())
    }
}

#[cfg(test)]
mod tests;

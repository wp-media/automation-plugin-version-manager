//! What a result needs of the plan it applied ([`PlanRecord`]): the
//! report names steps by plan index and drops the plan's warnings and
//! notes, so the renderers look them up here.

use std::collections::HashMap;

use apvm_sites::ops::model::{Action, PlanItem, PlanNote, PlanWarning, SitePlan};
use apvm_sites::ops::plan::{BatchPlan, PlannedSource};
use apvm_sites::wp::Slug;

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
mod tests {
    use apvm_sites::ops::model::{Cause, OperationRequest, PlanWarning, PluginSelection};

    use super::*;
    use crate::commands::wp::lifecycle::fixtures::*;

    #[test]
    fn it_finds_steps_warnings_and_notes_of_the_applied_plan() {
        let plan = plan_of(
            activate(&["backwpup-pro"]),
            &[site_with_pro("shop", &backwpup("inactive"), "pro-de")],
        );
        let record = PlanRecord::of(&plan);
        assert!(matches!(
            record.action("shop", 0),
            Some(Action::Deactivate {
                cause: Cause::Switch,
                ..
            })
        ));
        assert_eq!(record.action("shop", 99), None, "no such step");
        assert_eq!(record.action("blog", 0), None, "no such site");
        assert_eq!(record.notes("shop", &slug("backwpup-pro")).len(), 1);
        assert!(record.notes("shop", &slug("akismet")).is_empty());
        assert!(record.notes("blog", &slug("backwpup-pro")).is_empty());
        assert!(record.site_warnings("blog").is_empty());
        assert!(record.warnings().is_empty());
        // Site warnings come from the site's plan.
        let none = plan_of(
            OperationRequest::Deactivate {
                plugins: PluginSelection::Project("backwpup".into()),
                no_load: false,
            },
            &[site("bare", &[("akismet/akismet.php", "active", "5.3")])],
        );
        let record = PlanRecord::of(&none);
        assert_eq!(record.site_warnings("bare"), [PlanWarning::NothingSelected]);
    }
}

//! Real plans for the lifecycle tests: the library's pure planner over
//! sites described by their `plugin list`, with apvm's own plugin hints
//! (BackWPup free and pro are siblings that conflict when active).

use apvm_sites::PluginHints;
use apvm_sites::ops::model::{
    OperationRequest, OwnerPrecheck, PlanFacts, PlanOptions, PluginSelection, SiteInput,
    SiteVariant,
};
use apvm_sites::ops::plan::{BatchPlan, Unbound, plan};
use apvm_sites::wp::{CommandOutput, PluginList, Slug, parse};

/// apvm's own plugin hints (core builders).
pub(crate) fn hints() -> PluginHints {
    apvm_core::projects::ProjectRegistry::with_known_projects()
        .plugin_hints()
        .expect("valid hints")
}

/// A slug.
pub(crate) fn slug(text: &str) -> Slug {
    Slug::new(text).expect("a slug")
}

/// `<SLUG>…`.
pub(crate) fn slugs(texts: &[&str]) -> PluginSelection {
    PluginSelection::Slugs(texts.iter().map(|text| slug(text)).collect())
}

/// `plugin list` of `rows` (`(file, status, version)`).
pub(crate) fn list(rows: &[(&str, &str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(file, status, version)| {
            let name = file.split_once('/').map_or_else(
                || file.trim_end_matches(".php").to_string(),
                |(folder, _)| folder.to_string(),
            );
            format!(
                r#"{{"name":"{name}","status":"{status}","version":"{version}","file":"{file}","title":"T"}}"#
            )
        })
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::plugin_list(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .expect("a list")
        .value
}

/// A single site's facts, a WordPress user found.
pub(crate) fn facts() -> PlanFacts {
    PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    }
}

/// Site `id` with `rows`, every `Requires Plugins` read answered (nothing
/// required) and every owner pre-check clear, so plans are complete.
pub(crate) fn site(id: &str, rows: &[(&str, &str, &str)]) -> SiteInput {
    let mut input = SiteInput::new(id, facts(), list(rows));
    for row in input.plugins.rows().to_vec() {
        input.requires.insert(slug(row.name()), Vec::new());
        input.owners.insert(slug(row.name()), OwnerPrecheck::Clear);
    }
    input
}

/// Site `id` with `rows`, `backwpup-pro` detected as `variant`.
pub(crate) fn site_with_pro(id: &str, rows: &[(&str, &str, &str)], variant: &str) -> SiteInput {
    let mut input = site(id, rows);
    input.variants.insert(
        slug("backwpup-pro"),
        SiteVariant::Known(variant.to_string()),
    );
    input
}

/// The complete plan of `request` on `sites`.
pub(crate) fn plan_of(request: OperationRequest, sites: &[SiteInput]) -> BatchPlan<Unbound> {
    let batch = plan(request, PlanOptions::default(), &hints(), sites).expect("a plan");
    assert!(batch.is_complete(), "complete plan");
    batch
}

/// `activate <names>` (no `--keep-siblings`, health check on).
pub(crate) fn activate(names: &[&str]) -> OperationRequest {
    OperationRequest::Activate {
        plugins: slugs(names),
        activation: Default::default(),
        health_check: true,
    }
}

/// `deactivate <names>`.
pub(crate) fn deactivate(names: &[&str]) -> OperationRequest {
    OperationRequest::Deactivate {
        plugins: slugs(names),
        no_load: false,
    }
}

/// `uninstall <names>`.
pub(crate) fn uninstall(names: &[&str]) -> OperationRequest {
    OperationRequest::Uninstall {
        plugins: slugs(names),
    }
}

/// `delete <names>`.
pub(crate) fn delete(names: &[&str]) -> OperationRequest {
    OperationRequest::Delete {
        plugins: slugs(names),
    }
}

/// `reset <names>` (no `--activate`).
pub(crate) fn reset(names: &[&str]) -> OperationRequest {
    OperationRequest::Reset {
        plugins: slugs(names),
        reactivate: false,
        keep_siblings: false,
    }
}

/// The free and pro BackWPup rows: free `active` 5.7.6, pro as given.
pub(crate) fn backwpup(pro_status: &str) -> [(&'static str, &'static str, &'static str); 2] {
    let pro = match pro_status {
        "active" => "active",
        "inactive" => "inactive",
        other => panic!("unexpected status {other}"),
    };
    [
        ("backwpup/backwpup.php", "active", "5.7.6"),
        ("backwpup-pro/backwpup.php", pro, "5.7.7"),
    ]
}

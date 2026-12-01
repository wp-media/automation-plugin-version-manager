//! The record finds the applied plan's steps, warnings and notes.

use super::*;
use crate::hints::PluginHints;
use crate::ops::apply::tests::hints as family_hints;
use crate::ops::model::{
    Cause, IfInstalled, OperationRequest, OwnerPrecheck, PackageSource, PlanFacts, PlanOptions,
    PluginSelection, SiteInput, SiteVariant,
};
use crate::ops::plan::plan;
use crate::wp::{CommandOutput, PluginList, parse};

/// A slug.
fn slug(text: &str) -> Slug {
    Slug::new(text).expect("valid slug")
}

/// `plugin list` of `rows` (`(name, status)`, folder plugins, version 1.0).
fn list(rows: &[(&str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(name, status)| {
            format!(
                r#"{{"name":"{name}","status":"{status}","version":"1.0","file":"{name}/{name}.php","title":"T"}}"#
            )
        })
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::plugin_list(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .expect("a plugin list")
        .value
}

/// Site `id` holding `rows`.
fn site(id: &str, rows: &[(&str, &str)]) -> SiteInput {
    let facts = PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    };
    SiteInput::new(id, facts, list(rows))
}

#[test]
fn it_finds_steps_warnings_and_notes_of_the_applied_plan() {
    let request = OperationRequest::Deactivate {
        plugins: PluginSelection::Slugs(vec![slug("a")]),
        no_load: false,
    };
    let sites = [site("s", &[("a", "active")]), site("t", &[("b", "active")])];
    let batch = plan(
        request,
        PlanOptions::default(),
        &PluginHints::default(),
        &sites,
    )
    .expect("a plan");
    let record = PlanRecord::of(&batch);
    assert!(matches!(
        record.action("s", 0),
        Some(Action::Deactivate {
            cause: Cause::Requested,
            ..
        })
    ));
    assert_eq!(record.action("s", 99), None, "no such step");
    assert_eq!(record.action("ghost", 0), None, "no such site");
    assert!(record.notes("s", &slug("a")).is_empty());
    assert!(record.notes("ghost", &slug("a")).is_empty());
    assert!(record.site_warnings("ghost").is_empty());
    assert!(record.warnings().is_empty());
    assert_eq!(record.site_warnings("s"), batch.sites()[0].warnings);
}

#[test]
fn notes_and_site_warnings_come_from_each_site_plan_and_item() {
    let request = OperationRequest::Deactivate {
        plugins: PluginSelection::All {
            exclude: vec![slug("zz")],
        },
        no_load: false,
    };
    let sites = [site("s", &[("a", "active")])];
    let batch = plan(
        request,
        PlanOptions::default(),
        &PluginHints::default(),
        &sites,
    )
    .expect("a plan");
    let record = PlanRecord::of(&batch);
    assert_eq!(
        record.site_warnings("s"),
        [PlanWarning::ExcludedNotSelected { slug: slug("zz") }]
    );
    // An item's notes are its own: another item of the site has none.
    let mut record = record;
    let note = PlanNote::SharedDataKept { sibling: slug("b") };
    if let Some(plan) = record.sites.get_mut("s") {
        plan.items[0].notes.push(note.clone());
    }
    assert_eq!(record.notes("s", &slug("a")), [note]);
    assert!(record.notes("s", &slug("b")).is_empty());
}

#[test]
fn it_finds_a_family_switch_and_its_note() {
    let request = OperationRequest::Activate {
        plugins: PluginSelection::Slugs(vec![slug("backwpup-pro")]),
        activation: Default::default(),
        health_check: true,
    };
    let mut input = site(
        "shop",
        &[("backwpup", "active"), ("backwpup-pro", "inactive")],
    );
    for name in ["backwpup", "backwpup-pro"] {
        input.requires.insert(slug(name), Vec::new());
        input.owners.insert(slug(name), OwnerPrecheck::Clear);
    }
    input
        .variants
        .insert(slug("backwpup-pro"), SiteVariant::Known("pro".into()));
    let batch = plan(request, PlanOptions::default(), &family_hints(), &[input]).expect("a plan");
    assert!(batch.is_complete(), "complete plan");
    let record = PlanRecord::of(&batch);
    assert!(matches!(
        record.action("shop", 0),
        Some(Action::Deactivate {
            cause: Cause::Switch,
            ..
        })
    ));
    assert_eq!(record.notes("shop", &slug("backwpup-pro")).len(), 1);
    assert!(record.notes("shop", &slug("akismet")).is_empty());
    // The item, with its site's plan and index.
    let (site_plan, index, item) = record
        .item("shop", &slug("backwpup-pro"))
        .expect("the item");
    assert_eq!(site_plan.site, "shop");
    assert_eq!(site_plan.items[index], *item);
    assert_eq!(item.slug, slug("backwpup-pro"));
    assert!(record.item("shop", &slug("akismet")).is_none(), "no item");
    assert!(
        record.item("blog", &slug("backwpup-pro")).is_none(),
        "no site"
    );
    // Not an install: no package sources.
    assert!(record.sources().is_empty());
    // A site's warnings come from its plan: a project with no plugin there.
    let request = OperationRequest::Deactivate {
        plugins: PluginSelection::Project("backwpup".into()),
        no_load: false,
    };
    let bare = [site("bare", &[("akismet", "active")])];
    let batch = plan(request, PlanOptions::default(), &family_hints(), &bare).expect("a plan");
    let record = PlanRecord::of(&batch);
    assert_eq!(record.site_warnings("bare"), [PlanWarning::NothingSelected]);
}

#[test]
fn an_install_keeps_its_package_sources_by_index() {
    let source = |name: &str| PackageSource::Build {
        project: name.into(),
        slug: slug(name),
        variant: None,
    };
    let request = OperationRequest::Install {
        sources: vec![source("akismet")],
        policy: IfInstalled::default(),
        activate: None,
        health_check: false,
    };
    let batch = plan(
        request,
        PlanOptions::default(),
        &family_hints(),
        &[site("s", &[])],
    )
    .expect("a plan");
    let record = PlanRecord::of(&batch);
    assert_eq!(record.sources(), batch.sources());
    assert_eq!(record.sources().len(), 1);
    assert!(matches!(
        record.action("s", 0),
        Some(Action::Install { source: 0, .. })
    ));
}

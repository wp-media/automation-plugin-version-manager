//! The record finds the applied plan's steps, warnings and notes.

use super::*;
use crate::hints::PluginHints;
use crate::ops::model::{
    Cause, OperationRequest, PlanFacts, PlanOptions, PluginSelection, SiteInput,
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

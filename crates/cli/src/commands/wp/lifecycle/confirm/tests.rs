//! The confirmation matrix (plan §4.4, §5.3): which plans ask, and what
//! `--dry-run`, `-y` and the terminal make of it.

use super::*;
use crate::commands::wp::lifecycle::fixtures::*;

/// Why `request` on `sites` asks first.
fn asks(
    request: apvm_sites::ops::model::OperationRequest,
    sites: &[apvm_sites::ops::model::SiteInput],
) -> Option<Confirmation> {
    Confirmation::of(&plan_of(request, sites))
}

#[test]
fn removals_and_switches_ask_plain_changes_do_not() {
    let rows = [("akismet/akismet.php", "active", "5.3")];
    // A plain deactivation or activation asks nothing.
    assert_eq!(asks(deactivate(&["akismet"]), &[site("s", &rows)]), None);
    let inactive = [("akismet/akismet.php", "inactive", "5.3")];
    assert_eq!(asks(activate(&["akismet"]), &[site("s", &inactive)]), None);
    // Every removal asks, with its own reason.
    for (request, reason) in [
        (uninstall(&["akismet"]), Reason::Uninstall),
        (reset(&["akismet"]), Reason::Reset),
        (delete(&["akismet"]), Reason::Delete),
    ] {
        let confirmation = asks(request, &[site("s", &rows)]).expect("asks");
        assert_eq!(confirmation.reasons, [reason]);
        assert_eq!((confirmation.changes, confirmation.sites), (1, 1));
    }
    // A removal of an absent plugin is skipped: nothing changes, nothing
    // asks.
    assert_eq!(asks(uninstall(&["missing"]), &[site("s", &rows)]), None);
}

#[test]
fn a_variant_switch_asks_and_keep_siblings_does_not() {
    let rows = backwpup("inactive");
    let switch = asks(
        activate(&["backwpup-pro"]),
        &[site("a", &rows), site("b", &rows)],
    )
    .expect("asks");
    assert_eq!(switch.reasons, [Reason::Switch]);
    assert_eq!((switch.changes, switch.sites), (2, 2));
    let keep = apvm_sites::ops::model::OperationRequest::Activate {
        plugins: slugs(&["backwpup-pro"]),
        activation: apvm_sites::ops::model::Activation {
            network: false,
            keep_siblings: true,
        },
        health_check: true,
    };
    assert_eq!(asks(keep, &[site("a", &rows)]), None);
}

#[test]
fn reasons_are_sorted_once_and_counts_only_take_changing_items() {
    let rows = [
        ("akismet/akismet.php", "active", "5.3"),
        ("hello.php", "inactive", "1.7.2"),
    ];
    // hello is inactive (uninstalled without a deactivation), akismet is
    // deactivated first; a missing plugin is skipped and does not count.
    let confirmation = asks(
        uninstall(&["hello", "akismet", "missing"]),
        &[site("a", &rows), site("b", &[]), site("c", &rows)],
    )
    .expect("asks");
    assert_eq!(confirmation.reasons, [Reason::Uninstall]);
    assert_eq!((confirmation.changes, confirmation.sites), (4, 2));
    assert_eq!(
        confirmation.question(),
        "Apply 4 changes on 2 sites (removes plugin data and files)?"
    );
    let several = Confirmation {
        changes: 1,
        sites: 1,
        reasons: vec![Reason::Switch, Reason::Replace],
    };
    assert_eq!(
        several.question(),
        "Apply 1 change on 1 site (switches an active sibling off, replaces plugin files)?"
    );
    assert_eq!(
        several.refusal(),
        "this run needs a confirmation (switches an active sibling off, replaces plugin \
         files), but stdin is not a terminal: pass -y to apply it, or --dry-run to see the \
         plan only"
    );
}

#[test]
fn every_reason_has_words_and_a_json_kind() {
    let all = [
        (Reason::Switch, "switch", "switches an active sibling off"),
        (
            Reason::NetworkSwitch,
            "network_switch",
            "switches a sibling off beyond this site (network-wide on every site, or on other \
             sites of the network)",
        ),
        (
            Reason::Uninstall,
            "uninstall",
            "removes plugin data and files",
        ),
        (
            Reason::Reset,
            "reset",
            "removes plugin data and translations (files kept)",
        ),
        (Reason::Delete, "delete", "deletes plugin files (data kept)"),
        (Reason::Replace, "replace", "replaces plugin files"),
        (
            Reason::NetworkRestore,
            "network_restore",
            "re-activates a plugin network-wide",
        ),
    ];
    for (reason, kind, text) in all {
        assert_eq!((reason.kind(), reason.text()), (kind, text));
    }
}

#[test]
fn the_gate_matrix() {
    let confirmation = Confirmation {
        changes: 1,
        sites: 1,
        reasons: vec![Reason::Delete],
    };
    // (asks, --dry-run, -y) → gate.
    let cases = [
        (false, false, false, Gate::Apply),
        (false, false, true, Gate::Apply),
        (false, true, false, Gate::DryRun),
        (false, true, true, Gate::DryRun),
        (true, false, false, Gate::Ask(confirmation.clone())),
        (true, false, true, Gate::Apply),
        (true, true, false, Gate::DryRun),
        (true, true, true, Gate::DryRun),
    ];
    for (needed, dry_run, yes, gate) in cases {
        let asked = needed.then(|| confirmation.clone());
        assert_eq!(
            Gate::of(asked, dry_run, yes),
            gate,
            "{needed} {dry_run} {yes}"
        );
    }
}

#[test]
fn a_switch_beyond_this_site_asks_as_a_network_switch() {
    use apvm_sites::ops::model::{Action, Cause, SubsiteRef};
    use apvm_sites::wp::{ActivationScope, DeactivateMode};
    let switch = |scope| Action::Deactivate {
        slug: slug("backwpup"),
        scope,
        mode: DeactivateMode::Load,
        cause: Cause::Switch,
    };
    let on_site_2 = |cause| Action::DeactivateSubsite {
        slug: slug("backwpup"),
        subsite: SubsiteRef {
            id: std::num::NonZeroU64::MIN.saturating_add(1),
            url: "http://n.test/s2/".into(),
        },
        cause,
    };
    assert_eq!(
        Reason::of(&switch(ActivationScope::Site)),
        Some(Reason::Switch)
    );
    assert_eq!(
        Reason::of(&switch(ActivationScope::Network)),
        Some(Reason::NetworkSwitch)
    );
    assert_eq!(
        Reason::of(&on_site_2(Cause::Switch)),
        Some(Reason::NetworkSwitch)
    );
    // A removal's deactivation on another site asks for the removal only.
    assert_eq!(Reason::of(&on_site_2(Cause::Requested)), None);
    // Pro activated on a multisite where free is network-active: free is
    // switched off on every site.
    let mut multi = site("m", &backwpup("inactive"));
    multi.facts.multisite = true;
    multi.plugins = list(&[
        ("backwpup/backwpup.php", "active-network", "5.0"),
        ("backwpup-pro/backwpup.php", "inactive", "5.0"),
    ]);
    // Its reads: neither is network-only; no site activated free alone.
    let hex = |file: &str| -> String { file.bytes().map(|b| format!("{b:02x}")).collect() };
    /// A successful read printing `json`.
    fn output(json: &str) -> apvm_sites::wp::CommandOutput<'_> {
        apvm_sites::wp::CommandOutput::new(0, json.as_bytes(), b"")
    }
    let headers = format!(
        r#"[{{"file_hex":"{}","network":false}},{{"file_hex":"{}","network":false}}]"#,
        hex("backwpup/backwpup.php"),
        hex("backwpup-pro/backwpup.php")
    );
    let network = r#"{"current":1,"sites":[{"id":1,"url":"http://m.test/","active_hex":[]}]}"#;
    let parsed = apvm_sites::wp::parse::plugin_headers(&output(&headers)).expect("headers");
    multi.headers = Some(parsed.value);
    let parsed = apvm_sites::wp::parse::subsite_activations(&output(network)).expect("read");
    multi.subsites = Some(parsed.value);
    let confirmation = asks(activate(&["backwpup-pro"]), &[multi]).expect("asks");
    assert_eq!(confirmation.reasons, [Reason::NetworkSwitch]);
    assert!(
        confirmation
            .question()
            .contains("network-wide on every site")
    );
}

#[test]
fn a_restore_widened_to_the_network_asks() {
    let rows = [("akismet/akismet.php", "inactive", "5.3")];
    let plan = plan_of(activate(&["akismet"]), &[site("s", &rows)]);
    let mut site_plan = plan.sites()[0].clone();
    assert_eq!(site_reasons(&site_plan).count(), 0);
    site_plan
        .warnings
        .push(apvm_sites::ops::model::PlanWarning::NetworkOnlyRestore {
            slug: slug("akismet"),
        });
    let reasons: Vec<Reason> = site_reasons(&site_plan).collect();
    assert_eq!(reasons, [Reason::NetworkRestore]);
}

#[test]
fn a_bound_plan_asks_again_only_for_a_new_reason_and_never_with_yes() {
    let of = |reasons: &[Reason]| Confirmation {
        changes: 2,
        sites: 1,
        reasons: reasons.to_vec(),
    };
    let replace = of(&[Reason::Replace]);
    let both = of(&[Reason::Replace, Reason::NetworkRestore]);
    // Same reasons, or fewer: confirmed already.
    assert_eq!(
        reconfirm(Some(&replace), Some(replace.clone()), false),
        None
    );
    assert_eq!(reconfirm(Some(&both), Some(replace.clone()), false), None);
    assert_eq!(reconfirm(Some(&replace), None, false), None);
    // A new reason asks again, with the bound plan's counts.
    assert_eq!(
        reconfirm(Some(&replace), Some(both.clone()), false),
        Some(both.clone())
    );
    // Nothing was asked (nothing needed it): any reason asks now.
    assert_eq!(
        reconfirm(None, Some(replace.clone()), false),
        Some(replace.clone())
    );
    assert_eq!(reconfirm(None, None, false), None);
    // -y confirms whatever binding adds.
    assert_eq!(reconfirm(None, Some(both.clone()), true), None);
    assert_eq!(reconfirm(Some(&replace), Some(both), true), None);
}

#[test]
fn an_ownership_check_or_repair_never_asks() {
    // apvm repairs only as the site's identity, never as root (plan §6.8).
    let rows = [("akismet/akismet.php", "active", "5.3")];
    for fix in [false, true] {
        let request = apvm_sites::ops::model::OperationRequest::Ownership {
            plugins: slugs(&["akismet"]),
            fix,
        };
        let plan = plan_of(request.clone(), &[site("s", &rows)]);
        assert!(!plan.sites()[0].steps.is_empty(), "fix={fix}: {plan:?}");
        assert_eq!(asks(request, &[site("s", &rows)]), None, "fix={fix}");
    }
}

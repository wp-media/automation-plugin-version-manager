//! Plan §6.11 behind the multisite gate ([`MULTISITE_MUTATIONS`], closed
//! until P10.2): network-only activations, deactivations on the other
//! sites of the network before a removal, and the reads they ask for.

use super::*;

/// `file` in lowercase hexadecimal, as the snippets print it.
fn hex(file: &str) -> String {
    file.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A multisite `s` with `rows` (`plugin list` of its current site).
fn multi(rows: &[(&str, &str)]) -> SiteInput {
    let mut input = site(rows);
    input.facts.multisite = true;
    input
}

/// The `PLUGIN_HEADERS` read of `rows` (`(file, network-only)`).
fn headers(rows: &[(&str, bool)]) -> crate::wp::PluginHeaders {
    let json: Vec<String> = rows
        .iter()
        .map(|(file, network)| format!(r#"{{"file_hex":"{}","network":{network}}}"#, hex(file)))
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::plugin_headers(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .unwrap()
        .value
}

/// A site of the network: its ID, its URL (`None`: `null`) and the files
/// it activated on its own.
type Sub<'a> = (u64, Option<&'a str>, &'a [&'a str]);

/// The `SUBSITE_ACTIVATIONS` read of `sites`, run on site `current`.
fn network(current: u64, sites: &[Sub<'_>]) -> crate::wp::SubsiteActivations {
    let json: Vec<String> = sites
        .iter()
        .map(|(id, url, files)| {
            let url = url.map_or("null".into(), |u| format!("\"{u}\""));
            let files: Vec<String> = files.iter().map(|f| format!("\"{}\"", hex(f))).collect();
            format!(
                r#"{{"id":{id},"url":{url},"active_hex":[{}]}}"#,
                files.join(",")
            )
        })
        .collect();
    let stdout = format!(r#"{{"current":{current},"sites":[{}]}}"#, json.join(","));
    parse::subsite_activations(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .unwrap()
        .value
}

/// The usual network: the current site 1, `x` activated on sites 2 and 3.
fn x_on_2_and_3() -> crate::wp::SubsiteActivations {
    network(
        1,
        &[
            (1, Some("http://n.test/"), &[]),
            (2, Some("http://n.test/two/"), &["x/x.php"]),
            (3, Some("http://n.test/three/"), &["x/x.php", "y/y.php"]),
        ],
    )
}

/// Plan `request` on `input` with the multisite gate open.
fn open(request: OperationRequest, input: SiteInput) -> SitePlan {
    plan_gated(request, PlanOptions::default(), &hints(), &[input], true)
        .unwrap()
        .sites()[0]
        .clone()
}

/// The predicates of a plan's steps.
fn verifies(plan: &SitePlan) -> Vec<Verify> {
    plan.steps.iter().map(|step| step.verify).collect()
}

/// Whether a plan still asks for `PLUGIN_HEADERS` and
/// `SUBSITE_ACTIVATIONS` (the other reads are not this module's).
fn multisite_reads(plan: &SitePlan) -> (bool, bool) {
    (plan.pending_reads.headers, plan.pending_reads.subsites)
}

/// Blog ID `n`.
fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

#[test]
fn the_closed_gate_blocks_before_any_multisite_read_is_asked_for() {
    let input = multi(&[("x/x.php", "active"), ("y/y.php", "inactive")]);
    for request in [
        uninstall_req(named(&["x", "y"])),
        activate_req(named(&["x", "y"]), false),
        OperationRequest::Delete {
            plugins: named(&["x"]),
        },
    ] {
        let plan = plan_on(request, input.clone());
        assert!(plan.steps.is_empty());
        assert!(plan.pending_reads.is_empty(), "{:?}", plan.pending_reads);
    }
    const { assert!(!MULTISITE_MUTATIONS, "P10.2 opens the gate") };
}

#[test]
fn a_single_site_never_asks_for_multisite_reads() {
    let input = site(&[("x/x.php", "inactive")]);
    for request in [
        uninstall_req(named(&["x"])),
        activate_req(named(&["x"]), false),
    ] {
        let plan = open(request, input.clone());
        assert!(!plan.pending_reads.headers && !plan.pending_reads.subsites);
        assert!(!plan.steps.is_empty());
    }
}

// ---- network-only activations ----

#[test]
fn an_installed_activation_waits_for_the_headers_read() {
    let plan = open(
        activate_req(named(&["x"]), false),
        multi(&[("x/x.php", "inactive")]),
    );
    assert!(plan.pending_reads.headers && !plan.pending_reads.subsites);
    // Planned as a site activation until the read says otherwise.
    assert_eq!(steps(&plan), ["activate x", "boots x"]);
}

#[test]
fn network_only_plugins_are_network_activated_and_verified_so() {
    let mut input = multi(&[("x/x.php", "inactive"), ("y/y.php", "inactive")]);
    input.headers = Some(headers(&[("x/x.php", true), ("y/y.php", false)]));
    let plan = open(activate_req(named(&["x", "y"]), false), input);
    assert_eq!(multisite_reads(&plan), (false, false));
    assert_eq!(
        steps(&plan),
        ["activate x --network", "boots x", "activate y", "boots y"]
    );
    assert_eq!(
        verifies(&plan),
        [
            Verify::Active(ActivationScope::Network),
            Verify::Boots,
            Verify::Active(ActivationScope::Site),
            Verify::Boots
        ]
    );
}

#[test]
fn network_asked_for_needs_no_headers_read() {
    let request = OperationRequest::Activate {
        plugins: named(&["x"]),
        activation: Activation {
            network: true,
            keep_siblings: false,
        },
        health_check: false,
    };
    let plan = open(request, multi(&[("x/x.php", "inactive")]));
    assert_eq!(multisite_reads(&plan), (false, false));
    assert_eq!(steps(&plan), ["activate x --network"]);
}

#[test]
fn a_plugin_the_headers_read_does_not_list_is_undetermined() {
    let mut input = multi(&[("x/x.php", "inactive")]);
    input.headers = Some(headers(&[("other/other.php", true)]));
    let plan = open(activate_req(named(&["x"]), false), input);
    assert_eq!(
        *disposition(&plan, "x"),
        Disposition::Blocked(BlockReason::Undetermined(Undetermined::NetworkOnlyUnknown))
    );
    assert!(plan.steps.is_empty());
}

#[test]
fn restoring_a_network_only_plugin_widens_its_scope_only_with_a_warning() {
    // A network-only plugin active on the site only (activated before its
    // header changed): WP-CLI would network-activate it whatever the
    // flag, so the restore says `--network` and the plan warns.
    let mut input = multi(&[("x/x.php", "active")]);
    input.headers = Some(headers(&[("x/x.php", true)]));
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &["x/x.php"])]));
    let plan = open(reset_req(named(&["x"]), true), input);
    assert_eq!(
        steps(&plan),
        [
            "deactivate x",
            "reset x",
            "activate x --network (restore)",
            "boots x"
        ]
    );
    assert_eq!(verifies(&plan)[2], Verify::Active(ActivationScope::Network));
    assert_eq!(
        plan.warnings,
        [PlanWarning::NetworkOnlyRestore { slug: slug("x") }]
    );
    // A plain plugin's restore keeps its site scope, unwarned.
    let mut input = multi(&[("x/x.php", "active")]);
    input.headers = Some(headers(&[("x/x.php", false)]));
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &["x/x.php"])]));
    let plan = open(reset_req(named(&["x"]), true), input);
    assert_eq!(steps(&plan)[2], "activate x (restore)");
    assert!(plan.warnings.is_empty());
    // A network-active one is restored network-wide, as it was: no warning.
    let mut input = multi(&[("x/x.php", "active-network")]);
    input.headers = Some(headers(&[("x/x.php", true)]));
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &[])]));
    let plan = open(reset_req(named(&["x"]), true), input);
    assert_eq!(steps(&plan)[2], "activate x --network (restore)");
    assert!(plan.warnings.is_empty());
    // A restore waits for the headers read like any activation.
    let mut input = multi(&[("x/x.php", "active")]);
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &["x/x.php"])]));
    let plan = open(reset_req(named(&["x"]), true), input);
    assert_eq!(multisite_reads(&plan), (true, false));
    // `reset --activate` of an inactive network-only plugin activates it
    // on request: network-wide.
    let mut input = multi(&[("x/x.php", "inactive")]);
    input.headers = Some(headers(&[("x/x.php", true)]));
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &[])]));
    let plan = open(reset_req(named(&["x"]), true), input);
    assert_eq!(steps(&plan), ["reset x", "activate x --network", "boots x"]);
}

#[test]
fn a_package_decides_network_activation_from_its_header() {
    let zips = Zips::new();
    let network_zip = PackageSource::zip(zips.package("n", " * Network: true\n", &[]));
    let plain_zip = PackageSource::zip(zips.package("p", "", &[]));
    let request = install_req(
        vec![network_zip, plain_zip],
        IfInstalled::Fail,
        activation(false, false),
    );
    let plan = open(request.clone(), multi(&[]));
    assert!(plan.pending_reads.is_empty());
    let activations: Vec<String> = steps(&plan)
        .into_iter()
        .filter(|s| s.starts_with("activate"))
        .collect();
    assert_eq!(activations, ["activate n --network", "activate p"]);
    // On a single site the header changes nothing.
    let plan = open(request, site(&[]));
    assert!(steps(&plan).contains(&"activate n".to_string()));
}

#[test]
fn a_built_network_only_package_is_network_activated_at_bind() {
    let zips = Zips::new();
    let request = install_req(
        vec![build("wp-rocket")],
        IfInstalled::Fail,
        activation(false, false),
    );
    let network_only = || zips.package("wp-rocket", " * Network: true\n", &[]);
    let activation_of = |plan: &SitePlan| {
        steps(plan)
            .into_iter()
            .find(|s| s.starts_with("activate"))
            .unwrap()
    };
    for (input, expected) in [
        (multi(&[]), "activate wp-rocket --network"),
        (site(&[]), "activate wp-rocket"),
    ] {
        let unbound = plan_gated(
            request.clone(),
            PlanOptions::default(),
            &hints(),
            &[input],
            true,
        )
        .unwrap();
        assert_eq!(activation_of(&unbound.sites()[0]), "activate wp-rocket");
        let bound = unbound.bind(vec![network_only()]).unwrap();
        assert_eq!(activation_of(&bound.sites()[0]), expected);
    }
}

// ---- deactivations on the other sites before a removal ----

#[test]
fn removals_wait_for_the_subsite_read_and_deactivations_do_not() {
    let input = multi(&[("x/x.php", "inactive"), ("y/y.php", "active")]);
    for request in [
        uninstall_req(named(&["x"])),
        reset_req(named(&["x"]), false),
        OperationRequest::Delete {
            plugins: named(&["x"]),
        },
    ] {
        let plan = open(request, input.clone());
        assert!(plan.pending_reads.subsites, "{plan:?}");
        assert!(!plan.pending_reads.headers);
    }
    let plan = open(deactivate_req(named(&["y"])), input.clone());
    assert_eq!(multisite_reads(&plan), (false, false));
    assert_eq!(steps(&plan), ["deactivate y"]);
    // Nothing installed, nothing to read.
    let plan = open(uninstall_req(named(&["absent"])), input);
    assert!(plan.pending_reads.is_empty());
}

#[test]
fn every_other_site_that_activated_the_plugin_is_deactivated_first() {
    let table: [(&str, OperationRequest, &[&str]); 3] = [
        (
            "inactive",
            uninstall_req(named(&["x"])),
            &[
                "deactivate x on site 2",
                "deactivate x on site 3",
                "own-owner x",
                "uninstall x",
            ],
        ),
        (
            "active",
            OperationRequest::Delete {
                plugins: named(&["x"]),
            },
            &[
                "deactivate x",
                "deactivate x on site 2",
                "deactivate x on site 3",
                "own-owner x",
                "delete x",
            ],
        ),
        // Network-deactivated first: WP-CLI refuses a site deactivation of
        // a network-active plugin.
        (
            "active-network",
            reset_req(named(&["x"]), false),
            &[
                "deactivate x --network",
                "deactivate x on site 2",
                "deactivate x on site 3",
                "reset x",
            ],
        ),
    ];
    for (status, request, expected) in table {
        let mut input = multi(&[("x/x.php", status)]);
        input.subsites = Some(x_on_2_and_3());
        let plan = open(request, input);
        assert_eq!(multisite_reads(&plan), (false, false), "{status}");
        assert_eq!(steps(&plan), expected, "{status}");
        let subsite_steps: Vec<&Step> = plan
            .steps
            .iter()
            .filter(|s| matches!(s.action, Action::DeactivateSubsite { .. }))
            .collect();
        for (step, (n, url)) in subsite_steps
            .iter()
            .zip([(2, "http://n.test/two/"), (3, "http://n.test/three/")])
        {
            assert_eq!(step.phase, Phase::Deactivate);
            assert_eq!(step.verify, Verify::InactiveOnSubsite(id(n)));
            let Action::DeactivateSubsite { subsite, cause, .. } = &step.action else {
                unreachable!();
            };
            assert_eq!((subsite.id, subsite.url.as_str()), (id(n), url));
            assert_eq!(*cause, Cause::Requested);
            assert!(step.action.needs_wp_user() && step.action.mutates());
            assert!(!step.action.changes_files());
        }
    }
}

#[test]
fn the_current_sites_own_activation_is_plugin_lists() {
    // Run on site 2: its activation shows as `active`, deactivated once.
    let mut input = multi(&[("x/x.php", "active")]);
    input.subsites = Some(network(
        2,
        &[
            (1, Some("http://n.test/"), &[]),
            (2, Some("http://n.test/two/"), &["x/x.php"]),
        ],
    ));
    let plan = open(uninstall_req(named(&["x"])), input);
    assert_eq!(steps(&plan), ["deactivate x", "own-owner x", "uninstall x"]);
}

#[test]
fn a_reinstall_deactivates_the_other_sites_before_its_uninstall() {
    let zips = Zips::new();
    let zip = PackageSource::zip(zips.package("x", "", &[]));
    let mut input = multi(&[("x/x.php", "inactive")]);
    input.subsites = Some(x_on_2_and_3());
    let plan = open(install_req(vec![zip], IfInstalled::Reinstall, None), input);
    assert_eq!(
        steps(&plan),
        [
            "deactivate x on site 2 (reinstall)",
            "deactivate x on site 3 (reinstall)",
            "own-owner x",
            "uninstall x",
            "install x#0",
            "own-full x"
        ]
    );
    // The plan says those activations are not restored.
    assert_eq!(
        item(&plan, "x").notes,
        [PlanNote::SubsiteActivationsNotRestored {
            sites: vec![id(2), id(3)]
        }]
    );
    // `replace` keeps the files' activations: nothing to deactivate.
    let zip = PackageSource::zip(zips.package("x", "", &[]));
    let mut input = multi(&[("x/x.php", "inactive")]);
    input.subsites = Some(x_on_2_and_3());
    let plan = open(install_req(vec![zip], IfInstalled::Replace, None), input);
    assert!(!steps(&plan).iter().any(|s| s.contains("on site")));
    assert!(plan.pending_reads.is_empty());
}

#[test]
fn a_removal_notes_no_restore_and_a_reinstall_without_subsites_notes_nothing() {
    let mut input = multi(&[("x/x.php", "inactive")]);
    input.subsites = Some(x_on_2_and_3());
    let plan = open(uninstall_req(named(&["x"])), input);
    assert!(item(&plan, "x").notes.is_empty());
    let zips = Zips::new();
    let zip = PackageSource::zip(zips.package("x", "", &[]));
    let mut input = multi(&[("x/x.php", "inactive")]);
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &[])]));
    let plan = open(install_req(vec![zip], IfInstalled::Reinstall, None), input);
    assert!(item(&plan, "x").notes.is_empty());
}

#[test]
fn a_network_active_plugin_the_current_site_also_activated_is_deactivated_there_too() {
    // WordPress shows it `active` after the network deactivation (its own
    // `active_plugins` still names it): the network step expects that, and
    // a site deactivation follows before the other sites and the removal.
    let own_too = |current: &[&'static str]| {
        let mut input = multi(&[("x/x.php", "active-network")]);
        input.subsites = Some(network(
            1,
            &[
                (1, Some("http://n.test/"), current),
                (2, Some("http://n.test/two/"), &["x/x.php"]),
            ],
        ));
        input
    };
    let plan = open(uninstall_req(named(&["x"])), own_too(&["x/x.php"]));
    assert_eq!(
        steps(&plan),
        [
            "deactivate x --network",
            "deactivate x",
            "deactivate x on site 2",
            "own-owner x",
            "uninstall x"
        ]
    );
    assert_eq!(
        verifies(&plan)[..3],
        [
            Verify::Active(ActivationScope::Site),
            Verify::Inactive,
            Verify::InactiveOnSubsite(id(2))
        ]
    );
    // Not in its own list: the network step leaves it inactive.
    let plan = open(uninstall_req(named(&["x"])), own_too(&[]));
    assert_eq!(
        steps(&plan)[..2],
        ["deactivate x --network", "deactivate x on site 2"]
    );
    assert_eq!(verifies(&plan)[0], Verify::Inactive);
    // A reinstall notes the current site with the others.
    let zips = Zips::new();
    let zip = PackageSource::zip(zips.package("x", "", &[]));
    let plan = open(
        install_req(vec![zip], IfInstalled::Reinstall, None),
        own_too(&["x/x.php"]),
    );
    assert_eq!(
        steps(&plan)[..3],
        [
            "deactivate x --network (reinstall)",
            "deactivate x (reinstall)",
            "deactivate x on site 2 (reinstall)"
        ]
    );
    assert_eq!(
        item(&plan, "x").notes,
        [PlanNote::SubsiteActivationsNotRestored {
            sites: vec![id(1), id(2)]
        }]
    );
}

#[test]
fn a_reinstalled_build_that_is_network_only_restores_network_wide_with_a_warning() {
    let zips = Zips::new();
    let request = install_req(vec![build("wp-rocket")], IfInstalled::Reinstall, None);
    let mut input = multi(&[("wp-rocket/wp-rocket.php", "active")]);
    input.subsites = Some(network(
        1,
        &[(1, Some("http://n.test/"), &["wp-rocket/wp-rocket.php"])],
    ));
    input.requires.insert(slug("wp-rocket"), Vec::new());
    input.owners.insert(slug("wp-rocket"), OwnerPrecheck::Clear);
    let unbound = plan_gated(request, PlanOptions::default(), &hints(), &[input], true).unwrap();
    let restore = |plan: &SitePlan| {
        steps(plan)
            .into_iter()
            .find(|s| s.starts_with("activate"))
            .unwrap()
    };
    assert_eq!(restore(&unbound.sites()[0]), "activate wp-rocket (restore)");
    assert!(
        unbound.is_complete(),
        "{:?}",
        unbound.sites()[0].pending_reads
    );
    assert!(unbound.sites()[0].warnings.is_empty());
    let package = zips.package("wp-rocket", " * Network: true\n", &[]);
    let bound = unbound.bind(vec![package]).unwrap();
    let site = &bound.sites()[0];
    assert_eq!(restore(site), "activate wp-rocket --network (restore)");
    assert_eq!(
        site.warnings,
        [PlanWarning::NetworkOnlyRestore {
            slug: slug("wp-rocket")
        }]
    );
}

#[test]
fn a_site_whose_url_cannot_be_passed_blocks_the_removal() {
    let mut input = multi(&[("x/x.php", "inactive"), ("y/y.php", "inactive")]);
    input.subsites = Some(network(
        1,
        &[
            (1, Some("http://n.test/"), &[]),
            (2, None, &["x/x.php"]),
            (3, Some("http://n.test/three/"), &["x/x.php", "y/y.php"]),
        ],
    ));
    let plan = open(uninstall_req(named(&["x", "y"])), input);
    assert_eq!(
        *disposition(&plan, "x"),
        Disposition::Blocked(BlockReason::Undetermined(
            Undetermined::SubsiteUnreachable { id: id(2) }
        ))
    );
    assert_eq!(blocked_code(&plan, "x"), Some(Code::Undetermined));
    // Unrelated items go on.
    assert_eq!(
        steps(&plan),
        ["deactivate y on site 3", "own-owner y", "uninstall y"]
    );
}

#[test]
fn a_family_members_subsite_deactivation_guards_the_others_uninstall() {
    let mut input = family_site(Some("inactive"), Some("inactive"));
    input.facts.multisite = true;
    input.subsites = Some(network(
        1,
        &[
            (1, Some("http://n.test/"), &[]),
            (
                2,
                Some("http://n.test/two/"),
                &["backwpup-pro/backwpup.php"],
            ),
        ],
    ));
    let plan = open(uninstall_req(named(&["backwpup", "backwpup-pro"])), input);
    let index = |text: &str| steps(&plan).iter().position(|s| s == text).unwrap();
    let pass1 = index("deactivate backwpup-pro on site 2");
    let free_uninstall = &plan.steps[index("uninstall backwpup")];
    assert!(free_uninstall.guards.contains(&pass1), "{plan:?}");
    assert!(pass1 < index("uninstall backwpup"));
}

#[test]
fn network_on_a_multisite_activates_network_wide_and_on_a_single_site_is_refused() {
    let request = || OperationRequest::Activate {
        plugins: named(&["x"]),
        activation: Activation {
            network: true,
            keep_siblings: false,
        },
        health_check: false,
    };
    let plan = open(request(), multi(&[("x/x.php", "inactive")]));
    assert_eq!(steps(&plan), ["activate x --network"]);
    let plan = open(request(), site(&[("x/x.php", "inactive")]));
    assert_eq!(
        *disposition(&plan, "x"),
        Disposition::Blocked(BlockReason::NetworkOnSingleSite)
    );
    assert_eq!(blocked_code(&plan, "x"), Some(Code::InvalidInput));
}

#[test]
fn multisite_undetermined_reasons_read_as_words() {
    assert_eq!(
        Undetermined::NetworkOnlyUnknown.to_string(),
        "whether it is network-only cannot be read from its headers"
    );
    assert_eq!(
        Undetermined::SubsiteUnreachable { id: id(7) }.to_string(),
        "it is active on site 7 of the network, whose URL apvm cannot pass to WP-CLI"
    );
}

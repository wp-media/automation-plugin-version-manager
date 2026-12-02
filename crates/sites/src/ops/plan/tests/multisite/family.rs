//! Plan §6.9 on a network (§6.11, P10.2 audit fixes): `--network` over a
//! site activation, and a family's switches beyond the current site.

use super::*;

/// BackWPup free's and pro's main files.
const FREE: &str = "backwpup/backwpup.php";
const PRO: &str = "backwpup-pro/backwpup.php";

/// `activate <names> [--network] [--keep-siblings]`, without boot checks.
fn activate_net(names: &[&str], network: bool, keep_siblings: bool) -> OperationRequest {
    OperationRequest::Activate {
        plugins: named(names),
        activation: Activation {
            network,
            keep_siblings,
        },
        health_check: false,
    }
}

/// A multisite whose current site shows free and pro as `free`/`pro`,
/// with a network read run on site 1 where `own` lists the main site's own
/// activations and `others` the other sites' (`(id, files)`, at
/// `http://n.test/s<id>/`).
fn family_net(free: &str, pro: &str, own: &[&str], others: &[(u64, &[&str])]) -> SiteInput {
    let mut input = multi(&[(FREE, free), (PRO, pro)]);
    input
        .variants
        .insert(slug("backwpup-pro"), SiteVariant::Known("pro-de".into()));
    let urls: Vec<String> = others
        .iter()
        .map(|(id, _)| format!("http://n.test/s{id}/"))
        .collect();
    let mut sites: Vec<Sub<'_>> = vec![(1, Some("http://n.test/"), own)];
    for ((id, files), url) in others.iter().zip(&urls) {
        sites.push((*id, Some(url.as_str()), files));
    }
    input.subsites = Some(network(1, &sites));
    input
}

/// The phases of a plan's steps.
fn phases(plan: &SitePlan) -> Vec<Phase> {
    plan.steps.iter().map(|step| step.phase).collect()
}

#[test]
fn network_widens_a_site_activation_and_keeps_others_as_they_are() {
    // `--network` over a site activation: a network activation, which
    // must find the plugin inactive or site-active.
    let plan = open(
        activate_net(&["x"], true, false),
        multi(&[("x/x.php", "active")]),
    );
    assert_eq!(*disposition(&plan, "x"), Disposition::Act);
    assert_eq!(steps(&plan), ["activate x --network"]);
    assert_eq!(verifies(&plan), [Verify::Active(ActivationScope::Network)]);
    assert_eq!(multisite_reads(&plan), (false, false));
    // Already network-active: nothing to do, with or without the flag.
    for network in [true, false] {
        let plan = open(
            activate_net(&["x"], network, false),
            multi(&[("x/x.php", "active-network")]),
        );
        assert_eq!(*disposition(&plan, "x"), Disposition::NoOp, "{network}");
        assert!(plan.steps.is_empty());
    }
    // Site-active without the flag: still nothing to do.
    let mut input = multi(&[("x/x.php", "active")]);
    input.headers = Some(headers(&[("x/x.php", false)]));
    let plan = open(activate_net(&["x"], false, false), input);
    assert_eq!(*disposition(&plan, "x"), Disposition::NoOp);
}

#[test]
fn install_network_widens_a_site_activation_on_replace_and_reinstall() {
    let zips = Zips::new();
    let zip = || PackageSource::zip(zips.package("x", "", &[]));
    let on = |policy| install_req(vec![zip()], policy, activation(true, false));
    let site_active = || {
        let mut input = multi(&[("x/x.php", "active")]);
        input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &["x/x.php"])]));
        input
    };
    // `replace` keeps the files' activations and widens this one.
    let plan = open(on(IfInstalled::Replace), site_active());
    assert_eq!(
        steps(&plan),
        [
            "install --force x#0",
            "own-full x",
            "activate x --network",
            "boots x"
        ]
    );
    assert_eq!(verifies(&plan)[2], Verify::Active(ActivationScope::Network));
    // `reinstall` activates on request instead of restoring site scope.
    let plan = open(on(IfInstalled::Reinstall), site_active());
    assert_eq!(
        steps(&plan),
        [
            "deactivate x (reinstall)",
            "own-owner x",
            "uninstall x",
            "install x#0",
            "own-full x",
            "activate x --network",
            "boots x"
        ]
    );
    // Without `--network` both keep site scope as before.
    let plain = install_req(vec![zip()], IfInstalled::Replace, activation(false, false));
    assert_eq!(
        steps(&open(plain, site_active())),
        ["install --force x#0", "own-full x"]
    );
    let plain = install_req(
        vec![zip()],
        IfInstalled::Reinstall,
        activation(false, false),
    );
    assert!(steps(&open(plain, site_active())).contains(&"activate x (restore)".to_string()));
    // Already network-active: kept (`replace`) or restored (`reinstall`).
    let mut input = multi(&[("x/x.php", "active-network")]);
    input.subsites = Some(network(1, &[(1, Some("http://n.test/"), &[])]));
    let plan = open(on(IfInstalled::Replace), input.clone());
    assert_eq!(steps(&plan), ["install --force x#0", "own-full x"]);
    let plan = open(on(IfInstalled::Reinstall), input);
    assert!(steps(&plan).contains(&"activate x --network (restore)".to_string()));
    // A single site refuses `--network` whatever the policy.
    for policy in [IfInstalled::Replace, IfInstalled::Reinstall] {
        let plan = open(on(policy), site(&[("x/x.php", "active")]));
        assert_eq!(
            *disposition(&plan, "x"),
            Disposition::Blocked(BlockReason::NetworkOnSingleSite)
        );
    }
}

#[test]
fn an_install_widening_a_site_activation_switches_siblings_like_activate() {
    let zips = Zips::new();
    let license = "<?php const URL = 'https://backwpup.de/';";
    let zip = || {
        PackageSource::zip(zips.package("backwpup-pro", " * Version: 2.0\n", &[(LICENSE, license)]))
    };
    // Pro active on this site alone, free on its own on site 2.
    let input = || family_net("inactive", "active", &[PRO], &[(2, &[FREE])]);
    for policy in [IfInstalled::Replace, IfInstalled::Reinstall] {
        let plan = open(
            install_req(vec![zip()], policy, activation(true, false)),
            input(),
        );
        let all = steps(&plan);
        let switch = all
            .iter()
            .position(|s| s == "deactivate backwpup on site 2 (switch)");
        let widen = all
            .iter()
            .position(|s| s == "activate backwpup-pro --network");
        assert!(
            matches!((switch, widen), (Some(a), Some(b)) if a < b),
            "{policy:?}: {all:?}"
        );
        assert!(
            item(&plan, "backwpup-pro")
                .notes
                .contains(&PlanNote::Switch {
                    sibling: slug("backwpup"),
                    reach: SiblingReach {
                        network: false,
                        here: false,
                        sites: vec![id(2)],
                        kept: vec![],
                    },
                }),
            "{policy:?}"
        );
        // `--keep-siblings` keeps free there, and says so.
        let plan = open(
            install_req(vec![zip()], policy, activation(true, true)),
            input(),
        );
        assert!(
            !steps(&plan).iter().any(|s| s.contains("(switch)")),
            "{policy:?}"
        );
        assert!(
            item(&plan, "backwpup-pro")
                .notes
                .iter()
                .any(|note| matches!(
                    note,
                    PlanNote::SiblingStaysActive { reach, .. } if reach.sites == [id(2)]
                ))
        );
    }
}

#[test]
fn reset_activate_notes_the_sites_whose_activation_it_does_not_restore() {
    let mut input = multi(&[("x/x.php", "active")]);
    input.headers = Some(headers(&[("x/x.php", false)]));
    input.subsites = Some(x_on_2_and_3());
    let plan = open(reset_req(named(&["x"]), true), input.clone());
    assert_eq!(
        item(&plan, "x").notes,
        [PlanNote::SubsiteActivationsNotRestored {
            sites: vec![id(2), id(3)]
        }]
    );
    // Without `--activate` nothing is activated again, so nothing to note.
    let plan = open(reset_req(named(&["x"]), false), input);
    assert!(item(&plan, "x").notes.is_empty());
}

#[test]
fn a_network_activation_switches_siblings_off_on_the_sites_that_activated_them() {
    // Free active on its own on sites 2 and 3 (inactive here): pro's
    // network activation would run next to it there.
    let input = family_net("inactive", "inactive", &[], &[(2, &[FREE]), (3, &[FREE])]);
    let plan = open(activate_net(&["backwpup-pro"], true, false), input.clone());
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup on site 2 (switch)",
            "deactivate backwpup on site 3 (switch)",
            "activate backwpup-pro --network"
        ]
    );
    assert_eq!(
        phases(&plan),
        [Phase::Deactivate, Phase::Deactivate, Phase::Activate]
    );
    assert_eq!(
        verifies(&plan)[..2],
        [
            Verify::InactiveOnSubsite(id(2)),
            Verify::InactiveOnSubsite(id(3))
        ]
    );
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::Switch {
            sibling: slug("backwpup"),
            reach: SiblingReach {
                network: false,
                here: false,
                sites: vec![id(2), id(3)],
                kept: vec![],
            },
        }]
    );
    // Without the read the plan waits for it.
    let mut unread = input;
    unread.subsites = None;
    let plan = open(activate_net(&["backwpup-pro"], true, false), unread);
    assert_eq!(multisite_reads(&plan), (false, true));
}

#[test]
fn a_network_only_family_member_switches_too_and_also_here() {
    // Free active here and on site 2; pro network-only (headers).
    let mut input = family_net("active", "inactive", &[FREE], &[(2, &[FREE])]);
    input.headers = Some(headers(&[(FREE, false), (PRO, true)]));
    let plan = open(activate_net(&["backwpup-pro"], false, false), input);
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup (switch)",
            "deactivate backwpup on site 2 (switch)",
            "activate backwpup-pro --network"
        ]
    );
    let Some(PlanNote::Switch { reach, .. }) = item(&plan, "backwpup-pro").notes.first() else {
        panic!("a switch note");
    };
    assert_eq!(
        *reach,
        SiblingReach {
            network: false,
            here: true,
            sites: vec![id(2)],
            kept: vec![],
        }
    );
}

#[test]
fn keep_siblings_and_restores_name_where_the_sibling_stays_active() {
    let input = family_net("inactive", "inactive", &[], &[(2, &[FREE])]);
    let plan = open(activate_net(&["backwpup-pro"], true, true), input);
    assert_eq!(steps(&plan), ["activate backwpup-pro --network"]);
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::SiblingStaysActive {
            sibling: slug("backwpup"),
            reach: SiblingReach {
                network: false,
                here: false,
                sites: vec![id(2)],
                kept: vec![],
            },
        }]
    );
    // A restored network activation never switches (it ran next to the
    // sibling before): the note names the sites.
    let mut input = family_net("inactive", "active-network", &[], &[(2, &[FREE])]);
    input.headers = Some(headers(&[(FREE, false), (PRO, false)]));
    let plan = open(reset_req(named(&["backwpup-pro"]), true), input);
    assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
    assert!(
        item(&plan, "backwpup-pro")
            .notes
            .contains(&PlanNote::SiblingStaysActive {
                sibling: slug("backwpup"),
                reach: SiblingReach {
                    network: false,
                    here: false,
                    sites: vec![id(2)],
                    kept: vec![],
                },
            })
    );
}

#[test]
fn a_sibling_site_whose_url_cannot_be_passed_blocks_the_activation() {
    let mut input = multi(&[(FREE, "inactive"), (PRO, "inactive")]);
    input.subsites = Some(network(
        1,
        &[(1, Some("http://n.test/"), &[]), (4, None, &[FREE])],
    ));
    let plan = open(activate_net(&["backwpup-pro"], true, false), input);
    let why = Undetermined::SiblingSubsiteUnreachable {
        sibling: slug("backwpup"),
        id: id(4),
    };
    assert_eq!(
        *disposition(&plan, "backwpup-pro"),
        Disposition::Blocked(BlockReason::Undetermined(why.clone()))
    );
    assert!(plan.steps.is_empty());
    assert!(item(&plan, "backwpup-pro").notes.is_empty());
    assert_eq!(
        why.to_string(),
        "sibling 'backwpup' is active on site 4 of the network, whose URL apvm cannot pass to \
         WP-CLI to switch it off there"
    );
}

#[test]
fn switching_a_network_active_sibling_reads_the_network_for_its_own_activation_here() {
    // Free network-active; pro activated on this site: free is switched
    // off network-wide.
    let mut input = family_net("active-network", "inactive", &[], &[(2, &[FREE])]);
    input.headers = Some(headers(&[(FREE, false), (PRO, false)]));
    let plan = open(activate_net(&["backwpup-pro"], false, false), input.clone());
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup --network (switch)",
            "activate backwpup-pro"
        ]
    );
    // Site 2's own activation stays (pro runs on this site only): the
    // note says so.
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::Switch {
            sibling: slug("backwpup"),
            reach: SiblingReach {
                kept: vec![id(2)],
                ..SiblingReach::of(ActivationScope::Network)
            },
        }]
    );
    // Pro network-wide instead: free is switched off on site 2 too, so no
    // site keeps it.
    let plan = open(activate_net(&["backwpup-pro"], true, false), input.clone());
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup --network (switch)",
            "deactivate backwpup on site 2 (switch)",
            "activate backwpup-pro --network"
        ]
    );
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::Switch {
            sibling: slug("backwpup"),
            reach: SiblingReach {
                sites: vec![id(2)],
                ..SiblingReach::of(ActivationScope::Network)
            },
        }]
    );
    // This site also activated free on its own: it outlives the network
    // deactivation, so it is switched off here too.
    let mut own = family_net("active-network", "inactive", &[FREE], &[]);
    own.headers = input.headers.clone();
    let plan = open(activate_net(&["backwpup-pro"], false, false), own);
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup --network (switch)",
            "deactivate backwpup (switch)",
            "activate backwpup-pro"
        ]
    );
    assert_eq!(
        verifies(&plan)[..2],
        [Verify::Active(ActivationScope::Site), Verify::Inactive]
    );
    // The read is asked for.
    let mut unread = input;
    unread.subsites = None;
    let plan = open(activate_net(&["backwpup-pro"], false, false), unread);
    assert_eq!(multisite_reads(&plan), (false, true));
}

#[test]
fn an_install_switches_on_other_sites_right_before_its_activation() {
    let zips = Zips::new();
    let license = "<?php const URL = 'https://backwpup.de/';";
    let package = zips.package(
        "backwpup-pro",
        " * Version: 2.0\n * Network: true\n",
        &[(LICENSE, license)],
    );
    let mut input = multi(&[(FREE, "inactive")]);
    input.subsites = Some(network(
        1,
        &[
            (1, Some("http://n.test/"), &[]),
            (2, Some("http://n.test/s2/"), &[FREE]),
        ],
    ));
    let request = install_req(
        vec![PackageSource::zip(package)],
        IfInstalled::Fail,
        activation(false, false),
    );
    let plan = open(request, input);
    assert_eq!(
        steps(&plan),
        [
            "install backwpup-pro#0",
            "own-full backwpup-pro",
            "deactivate backwpup on site 2 (switch)",
            "activate backwpup-pro --network",
            "boots backwpup-pro"
        ]
    );
    assert_eq!(plan.steps[2].phase, Phase::Activate);
}

#[test]
fn a_build_that_binds_network_only_gains_its_sibling_switches_at_bind() {
    let zips = Zips::new();
    let license = "<?php const URL = 'https://backwpup.de/';";
    let network_only = zips.package(
        "backwpup-pro",
        " * Version: 2.0\n * Network: true\n",
        &[(LICENSE, license)],
    );
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-de")],
        IfInstalled::Fail,
        activation(false, false),
    );
    let mut input = multi(&[(FREE, "inactive")]);
    // Unbound, the plan asks for the network read (the build may be
    // network-only).
    let unbound = plan(
        request.clone(),
        PlanOptions::default(),
        &hints(),
        &[input.clone()],
    );
    assert!(unbound.unwrap().sites()[0].pending_reads.subsites);
    input.subsites = Some(network(
        1,
        &[
            (1, Some("http://n.test/"), &[]),
            (2, Some("http://n.test/s2/"), &[FREE]),
        ],
    ));
    let unbound = plan(request, PlanOptions::default(), &hints(), &[input]).unwrap();
    assert!(unbound.is_complete());
    assert!(
        !steps(&unbound.sites()[0])
            .iter()
            .any(|s| s.contains("on site"))
    );
    let bound = unbound.bind(vec![network_only]).unwrap();
    let site = &bound.sites()[0];
    assert_eq!(
        steps(site),
        [
            "install backwpup-pro#0",
            "own-full backwpup-pro",
            "deactivate backwpup on site 2 (switch)",
            "activate backwpup-pro --network",
            "boots backwpup-pro"
        ]
    );
    assert_eq!(
        item(site, "backwpup-pro").notes,
        [PlanNote::Switch {
            sibling: slug("backwpup"),
            reach: SiblingReach {
                network: false,
                here: false,
                sites: vec![id(2)],
                kept: vec![],
            },
        }]
    );
}

#[test]
fn a_bind_that_widens_switches_the_sites_that_kept_a_network_active_sibling() {
    let zips = Zips::new();
    let license = "<?php const URL = 'https://backwpup.de/';";
    let network_only = zips.package("backwpup-pro", " * Network: true\n", &[(LICENSE, license)]);
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-de")],
        IfInstalled::Fail,
        activation(false, false),
    );
    // Free network-active, and on its own on site 2.
    let mut input = multi(&[(FREE, "active-network")]);
    input.subsites = Some(network(
        1,
        &[
            (1, Some("http://n.test/"), &[]),
            (2, Some("http://n.test/s2/"), &[FREE]),
        ],
    ));
    let unbound = plan(request, PlanOptions::default(), &hints(), &[input]).unwrap();
    let reach = |site: &SitePlan| match item(site, "backwpup-pro").notes.first() {
        Some(PlanNote::Switch { reach, .. }) => reach.clone(),
        other => panic!("a switch note: {other:?}"),
    };
    // A site activation: site 2 keeps free.
    assert_eq!(reach(&unbound.sites()[0]).kept, [id(2)]);
    let bound = unbound.bind(vec![network_only]).unwrap();
    let site = &bound.sites()[0];
    assert!(steps(site).contains(&"deactivate backwpup on site 2 (switch)".to_string()));
    // Network-wide: switched there too, kept nowhere.
    let reach = reach(site);
    assert_eq!((reach.sites, reach.kept), (vec![id(2)], vec![]));
}

#[test]
fn a_bind_that_cannot_reach_a_sibling_site_blocks_the_item() {
    let zips = Zips::new();
    let license = "<?php const URL = 'https://backwpup.de/';";
    let network_only = zips.package("backwpup-pro", " * Network: true\n", &[(LICENSE, license)]);
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-de")],
        IfInstalled::Fail,
        activation(false, false),
    );
    let mut input = multi(&[(FREE, "inactive")]);
    input.subsites = Some(network(
        1,
        &[(1, Some("http://n.test/"), &[]), (3, None, &[FREE])],
    ));
    let unbound = plan(request, PlanOptions::default(), &hints(), &[input]).unwrap();
    assert_eq!(
        *disposition(&unbound.sites()[0], "backwpup-pro"),
        Disposition::Act
    );
    let bound = unbound.bind(vec![network_only]).unwrap();
    let site = &bound.sites()[0];
    assert_eq!(blocked_code(site, "backwpup-pro"), Some(Code::Undetermined));
    assert!(site.steps.is_empty());
}

#[test]
fn single_sites_and_plain_plugins_never_ask_for_the_network_read() {
    // A single site: the switch stays a site switch, no read.
    let plan = open(
        activate_net(&["backwpup-pro"], false, false),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(multisite_reads(&plan), (false, false));
    assert_eq!(steps(&plan)[0], "deactivate backwpup (switch)");
    // A plugin without conflicting siblings, network-wide: no read.
    let plan = open(
        activate_net(&["x"], true, false),
        multi(&[("x/x.php", "inactive")]),
    );
    assert_eq!(multisite_reads(&plan), (false, false));
}

/// Plan `request` as the manager does (plan, read what it asks for from
/// `truth`, plan again) starting from `input`.
///
/// # Returns
///
/// The complete plan and how many passes it took.
fn plan_rounds(
    request: &OperationRequest,
    mut input: SiteInput,
    truth: &SiteInput,
) -> (SitePlan, usize) {
    for pass in 1..=10 {
        let batch = plan(
            request.clone(),
            PlanOptions::default(),
            &hints(),
            std::slice::from_ref(&input),
        )
        .unwrap();
        let site = batch.sites()[0].clone();
        let pending = &site.pending_reads;
        if pending.is_empty() {
            return (site, pass);
        }
        if pending.regular {
            input.regular = truth.regular.clone();
        }
        for wanted in &pending.requires {
            let found = truth.requires.get(wanted).cloned().unwrap_or_default();
            input.requires.insert(wanted.clone(), found);
        }
        if pending.headers {
            input.headers = truth.headers.clone();
        }
        if pending.subsites {
            input.subsites = truth.subsites.clone();
        }
    }
    panic!("the plan never completed");
}

#[test]
fn the_longest_read_chain_plans_four_times() {
    // Pro hidden behind a must-use `backwpup-pro.php` (REGULAR_PLUGINS
    // uncovers it), then its activation needs PLUGIN_HEADERS (and its
    // `Requires Plugins`), which say network-only: the network
    // activation then needs SUBSITE_ACTIVATIONS for free on site 2. Three
    // read rounds, four passes: the manager's MAX_PASSES must keep one
    // more as a margin.
    let input = multi(&[("backwpup-pro.php", "must-use"), (FREE, "inactive")]);
    let mut truth = family_net("inactive", "inactive", &[], &[(2, &[FREE])]);
    truth.regular = Some(regular_list(&[(PRO, "inactive"), (FREE, "inactive")]));
    truth.headers = Some(headers(&[(FREE, false), (PRO, true)]));
    let request = activate_net(&["backwpup-pro"], false, false);
    let (plan, passes) = plan_rounds(&request, input, &truth);
    assert_eq!(passes, 4);
    // A site still incomplete at pass MAX_PASSES is failed ("still needs
    // reads"): keep at least one spare pass.
    assert!(
        passes < crate::manager::MAX_PASSES,
        "the longest chain ({passes} passes) leaves no spare pass under MAX_PASSES ({})",
        crate::manager::MAX_PASSES
    );
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup on site 2 (switch)",
            "activate backwpup-pro --network"
        ]
    );
}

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
    // Site 2's own activation stays: pro runs on this site only.
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::Switch {
            sibling: slug("backwpup"),
            reach: SiblingReach::of(ActivationScope::Network),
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
            },
        }]
    );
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

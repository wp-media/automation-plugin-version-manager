//! How plans and results read: every step in both tenses, every
//! disposition, note and warning (site, item and package ones too), and
//! escaping. The WordPress user's words are the CLI's (`SiteUser`).

use super::*;
use crate::ops::apply::tests::hints;
use crate::ops::model::{
    BlockReason, Installed, OperationRequest, OwnCheck, OwnerPrecheck, PlanFacts, PlanOptions,
    PluginSelection, Requirement, SiteInput, SubsiteRef, Undetermined, VariantConflict,
};
use crate::ops::plan::{BatchPlan, Unbound, plan};
use crate::wp::{CommandOutput, PluginList, PluginStatus, parse};

/// A slug.
fn slug(text: &str) -> Slug {
    Slug::new(text).expect("valid slug")
}

/// `plugin list` of `rows` (`(file, status, version)`).
fn list(rows: &[(&str, &str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(file, status, version)| {
            let name = file.split_once('/').map_or(*file, |(folder, _)| folder);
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

/// Site `id` with `rows`, every read answered, so plans are complete.
fn site(id: &str, rows: &[(&str, &str, &str)]) -> SiteInput {
    let facts = PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    };
    let mut input = SiteInput::new(id, facts, list(rows));
    for row in input.plugins.rows().to_vec() {
        input.requires.insert(slug(row.name()), Vec::new());
        input.owners.insert(slug(row.name()), OwnerPrecheck::Clear);
    }
    input
}

/// Site `id` with `rows`, `backwpup-pro` detected as `variant`.
fn site_with_pro(id: &str, rows: &[(&str, &str, &str)], variant: &str) -> SiteInput {
    let mut input = site(id, rows);
    input.variants.insert(
        slug("backwpup-pro"),
        SiteVariant::Known(variant.to_string()),
    );
    input
}

/// The complete plan of `request` on `sites` (BackWPup hints).
fn plan_of(request: OperationRequest, sites: &[SiteInput]) -> BatchPlan<Unbound> {
    let batch = plan(request, PlanOptions::default(), &hints(), sites).expect("a plan");
    assert!(batch.is_complete(), "complete plan");
    batch
}

/// `<SLUG>…`.
fn slugs(texts: &[&str]) -> PluginSelection {
    PluginSelection::Slugs(texts.iter().map(|text| slug(text)).collect())
}

/// `activate <names>` (no `--keep-siblings`, health check on).
fn activate(names: &[&str]) -> OperationRequest {
    OperationRequest::Activate {
        plugins: slugs(names),
        activation: Default::default(),
        health_check: true,
    }
}

/// `deactivate <names>`.
fn deactivate(names: &[&str]) -> OperationRequest {
    OperationRequest::Deactivate {
        plugins: slugs(names),
        no_load: false,
    }
}

/// The free and pro BackWPup rows: free `active` 5.7.6, pro as given.
fn backwpup(pro_status: &'static str) -> [(&'static str, &'static str, &'static str); 2] {
    [
        ("backwpup/backwpup.php", "active", "5.7.6"),
        ("backwpup-pro/backwpup.php", pro_status, "5.7.7"),
    ]
}

/// A deactivation of `name`.
fn deactivation(name: &str, mode: DeactivateMode, cause: Cause) -> Action {
    Action::Deactivate {
        slug: slug(name),
        scope: ActivationScope::Site,
        mode,
        cause,
    }
}

#[test]
fn every_step_reads_as_a_plan_and_as_a_result() {
    let item = slug("a");
    let cases = [
        (
            deactivation("a", DeactivateMode::Load, Cause::Requested),
            "deactivate",
            "deactivated",
            "deactivate",
        ),
        (
            deactivation("a", DeactivateMode::NoLoad, Cause::Requested),
            "deactivate (not loaded)",
            "deactivated (not loaded)",
            "deactivate",
        ),
        (
            Action::Deactivate {
                slug: slug("a"),
                scope: ActivationScope::Network,
                mode: DeactivateMode::Load,
                cause: Cause::Requested,
            },
            "deactivate (network)",
            "deactivated (network)",
            "deactivate",
        ),
        (
            deactivation("b", DeactivateMode::Load, Cause::Switch),
            "switch off b",
            "b switched off",
            "switch_off",
        ),
        (
            Action::Own {
                slug: slug("a"),
                check: OwnCheck::Full,
                repair: false,
            },
            "check ownership",
            "ownership checked",
            "check_ownership",
        ),
        (
            Action::Own {
                slug: slug("a"),
                check: OwnCheck::OwnerGroup,
                repair: true,
            },
            "check/repair ownership",
            "ownership repaired",
            "repair_ownership",
        ),
        (
            Action::Uninstall { slug: slug("a") },
            "uninstall",
            "uninstalled",
            "uninstall",
        ),
        (
            Action::Reset { slug: slug("a") },
            "reset data",
            "data reset",
            "reset",
        ),
        (
            Action::Delete { slug: slug("a") },
            "delete files",
            "files deleted",
            "delete",
        ),
        (
            Action::Install {
                slug: slug("a"),
                source: 0,
                mode: InstallMode::Fresh,
            },
            "install",
            "installed",
            "install",
        ),
        (
            Action::Install {
                slug: slug("a"),
                source: 0,
                mode: InstallMode::Replace,
            },
            "replace files",
            "files replaced",
            "replace",
        ),
        (
            Action::Activate {
                slug: slug("a"),
                scope: ActivationScope::Site,
                cause: Cause::Requested,
            },
            "activate",
            "activated",
            "activate",
        ),
        (
            Action::Activate {
                slug: slug("a"),
                scope: ActivationScope::Network,
                cause: Cause::Restore,
            },
            "re-activate (network)",
            "re-activated (network)",
            "reactivate",
        ),
        (
            Action::HealthCheck { slug: slug("a") },
            "boot check",
            "boots",
            "boot_check",
        ),
    ];
    for (action, todo, done, kind) in cases {
        assert_eq!(step_text(&action, &item), todo, "{action:?}");
        assert_eq!(done_text(&action, &item), done, "{action:?}");
        assert_eq!(action_kind(&action), kind, "{action:?}");
    }
    // A step on another plugin names it: after the verb to do, before it
    // done.
    let other = deactivation("b", DeactivateMode::Load, Cause::Requested);
    assert_eq!(step_text(&other, &item), "deactivate b");
    assert_eq!(done_text(&other, &item), "b deactivated");
}

#[test]
fn dispositions_say_why_an_item_does_not_act() {
    assert_eq!(disposition_text(&Disposition::Act), None);
    assert_eq!(
        disposition_text(&Disposition::NoOp).as_deref(),
        Some("nothing to do")
    );
    assert_eq!(
        disposition_text(&Disposition::Skipped(SkipReason::NotInstalled)).as_deref(),
        Some("skip: not installed")
    );
    assert_eq!(
        disposition_text(&Disposition::Skipped(SkipReason::AlreadyInstalled)).as_deref(),
        Some("skip: already installed")
    );
    assert_eq!(
        disposition_text(&Disposition::Skipped(SkipReason::OwnershipOff)).as_deref(),
        Some("skip: not checked: the site's ownership policy is off")
    );
    let conflict = BlockReason::VariantConflict(VariantConflict::Siblings {
        slugs: vec![slug("backwpup"), slug("backwpup-pro")],
    });
    assert_eq!(
        disposition_text(&Disposition::Blocked(conflict)).as_deref(),
        Some(
            "blocked: siblings that conflict when active would be activated together: \
             backwpup, backwpup-pro (variant_conflict)"
        )
    );
    let unmet = BlockReason::RequirementsUnmet(vec![Requirement::Php {
        required: "'8.5'".into(),
        site: "'8.4.26'".into(),
    }]);
    assert_eq!(
        disposition_text(&Disposition::Blocked(unmet)).as_deref(),
        Some(
            "blocked: the package requires PHP '8.5' (the site runs '8.4.26'), so WordPress \
             would refuse it (requirements_unmet)"
        )
    );
    // The reason's text is escaped: a status comes from the site.
    let unmanaged = BlockReason::Unmanaged(PluginStatus::Unknown("x\u{1b}[2J".into()));
    let text = disposition_text(&Disposition::Blocked(unmanaged)).unwrap();
    assert!(text.contains(r"x\u{1b}[2J"), "{text}");
    for (disposition, kind) in [
        (Disposition::Act, "act"),
        (Disposition::NoOp, "no-op"),
        (Disposition::Skipped(SkipReason::NotInstalled), "skipped"),
        (Disposition::Blocked(BlockReason::NotInstalled), "blocked"),
    ] {
        assert_eq!(disposition_kind(&disposition), kind);
    }
}

#[test]
fn now_shows_variant_version_and_status() {
    let rows = backwpup("inactive");
    let mut input = site_with_pro("s", &rows, "pro-de");
    let known = plan_of(deactivate(&["backwpup-pro", "missing"]), &[input.clone()]);
    let items = &known.sites()[0].items;
    assert_eq!(now_text(&items[0].now), "pro-de 5.7.7 · inactive");
    assert_eq!(now_text(&items[1].now), "—", "absent");
    input
        .variants
        .insert(slug("backwpup-pro"), SiteVariant::Unknown);
    let unknown = plan_of(deactivate(&["backwpup-pro", "backwpup"]), &[input]);
    let items = &unknown.sites()[0].items;
    assert_eq!(now_text(&items[0].now), "variant ? 5.7.7 · inactive");
    assert_eq!(now_text(&items[1].now), "5.7.6 · active", "no variants");
    // A status this build does not know cannot be told.
    let odd = plan_of(
        deactivate(&["akismet"]),
        &[site("s", &[("akismet/akismet.php", "paused", "1.0")])],
    );
    assert_eq!(now_text(&odd.sites()[0].items[0].now), "?");
}

#[test]
fn notes_say_what_the_family_guards_do() {
    let sibling = slug("backwpup");
    let cases = [
        (
            PlanNote::Switch {
                sibling: sibling.clone(),
                reach: here(),
            },
            "switch",
            "backwpup is switched off first (they conflict when active) and not turned back on \
             if the activation fails; --keep-siblings keeps both active",
        ),
        (
            PlanNote::SiblingStaysActive {
                sibling: sibling.clone(),
                reach: here(),
            },
            "sibling_stays_active",
            "backwpup stays active too: only one edition runs per request, backwpup-pro \
             (WordPress loads it first)",
        ),
        (
            PlanNote::SharedDataKept {
                sibling: sibling.clone(),
            },
            "shared_data_kept",
            "backwpup stays active, so the data both use is kept",
        ),
        (
            PlanNote::SharedDataRemoved {
                sibling: sibling.clone(),
            },
            "shared_data_removed",
            "backwpup is not active, so the data both use is removed",
        ),
        (
            PlanNote::SharedDataUnknown {
                sibling: sibling.clone(),
                why: Undetermined::Shadowed,
            },
            "shared_data_unknown",
            "whether the data shared with backwpup is kept cannot be told: a must-use plugin \
             or drop-in may hide it",
        ),
        (
            PlanNote::VariantReplaced {
                from: SiteVariant::Known("pro-de".into()),
                from_version: Some("5.7.6".into()),
                to: "pro-en".into(),
                to_version: None,
            },
            "variant_replaced",
            "replaces pro-de 5.7.6 → pro-en",
        ),
        (
            PlanNote::VariantReplaced {
                from: SiteVariant::Unknown,
                from_version: None,
                to: "pro-en".into(),
                to_version: Some("5.7.7\u{7}".into()),
            },
            "variant_replaced",
            r"replaces unknown variant → pro-en 5.7.7\u{7}",
        ),
    ];
    for (planned, kind, text) in cases {
        assert_eq!(
            note(&planned, &slug("backwpup-pro")),
            (kind, text.to_string())
        );
    }
}

#[test]
fn the_sibling_wordpress_loads_first_is_the_first_folder() {
    let (free, pro) = (slug("backwpup"), slug("backwpup-pro"));
    // `-` sorts before `/`: pro's folder comes first, either way round.
    assert_eq!(loads_first(&free, &pro), &pro);
    assert_eq!(loads_first(&pro, &free), &pro);
    let (a, b) = (slug("a"), slug("b"));
    assert_eq!(loads_first(&b, &a), &a);
    // A folder named like a prefix of the other: `/` sorts before letters.
    let (short, long) = (slug("guard"), slug("guarded"));
    assert_eq!(loads_first(&long, &short), &short);
    let stays = PlanNote::SiblingStaysActive {
        sibling: free,
        reach: here(),
    };
    assert_eq!(
        note(&stays, &pro).1,
        "backwpup stays active too: only one edition runs per request, backwpup-pro \
         (WordPress loads it first)"
    );
}

#[test]
fn warnings_read_well_and_escape_raw_site_text() {
    let cases = [
        (
            PlanWarning::Unmanageable {
                file: "'odd file.php'".into(),
            },
            "unmanageable",
            "--all leaves out 'odd file.php': apvm cannot name it in a WP-CLI command",
        ),
        (
            PlanWarning::UnreadableRows { count: 2 },
            "unreadable_rows",
            "--all leaves out 2 plugin(s) whose name WP-CLI could not print",
        ),
        (
            PlanWarning::UnknownStatus {
                file: "'x/x.php'".into(),
                status: "paused\u{1b}".into(),
            },
            "unknown_status",
            r"--all leaves out 'x/x.php': its status 'paused\u{1b}' is unknown to this apvm",
        ),
        (
            PlanWarning::NothingSelected,
            "nothing_selected",
            "no plugin is selected",
        ),
        (
            PlanWarning::ExcludedNotSelected { slug: slug("y") },
            "excluded_not_selected",
            "--exclude y: --all does not select it here",
        ),
        (
            PlanWarning::MissingDependency {
                plugin: slug("child"),
                dependency: slug("parent"),
            },
            "missing_dependency",
            "child requires parent, which is neither active nor activated by this run: \
             WordPress may refuse the activation",
        ),
        (
            PlanWarning::DeactivationCycle {
                members: vec![slug("a"), slug("b")],
            },
            "deactivation_cycle",
            "a, b require each other: deactivated in the order given",
        ),
        (
            PlanWarning::DuplicateSource {
                slug: slug("a"),
                copies: 2,
            },
            "duplicate_source",
            "the same a package was given twice: it is installed once",
        ),
        (
            PlanWarning::DuplicateSource {
                slug: slug("a"),
                copies: 3,
            },
            "duplicate_source",
            "the same a package was given 3 times: it is installed once",
        ),
        (
            PlanWarning::NoLoadSkipsOthers {
                slug: slug("twofiles"),
                name: slug("twofiles"),
                files: vec!["'twofiles.php'".into()],
            },
            "no_load_skips_others",
            "--no-load skips every plugin named twofiles, so 'twofiles.php' are not loaded \
             while twofiles is deactivated either",
        ),
    ];
    for (planned, kind, text) in cases {
        assert_eq!(warning(&planned), (kind, text.to_string()));
    }
}

#[test]
fn item_warnings_have_a_kind_and_escaped_words() {
    let cases = [
        (
            ItemWarning::CommandComplained {
                command: "wp plugin activate a".into(),
                exit_code: 1,
                lines: vec!["Error: x\u{7}".into(), "Error: y".into()],
            },
            "command_complained",
            r"'wp plugin activate a' exited 1 but the state is as expected: Error: x\u{7} / Error: y",
        ),
        (
            ItemWarning::ConnectionLost {
                command: "wp plugin delete a".into(),
                code: crate::Code::SshConnectionLost,
            },
            "connection_lost",
            "the connection was lost during 'wp plugin delete a' (ssh_connection_lost); \
             re-reading the site shows the expected state",
        ),
        (
            ItemWarning::BootNotices {
                lines: vec!["Deprecated: x".into()],
            },
            "boot_notices",
            "PHP printed notices while booting: Deprecated: x",
        ),
        (
            ItemWarning::SiteUrlChanged {
                url: "http://other.test".into(),
            },
            "site_url_changed",
            "WordPress booted and printed another site URL: http://other.test",
        ),
        (
            ItemWarning::OwnershipNotChecked,
            "ownership_not_checked",
            "ownership was not checked: the site's ownership policy is off",
        ),
        (
            ItemWarning::OwnershipUnsupported,
            "ownership_unsupported",
            "ownership was not checked before the removal: this server's find has no \
             -uid/-gid (busybox find?)",
        ),
        (
            ItemWarning::OpenToOthers {
                count: 2,
                entries: vec!["a/x.php".into(), "a/y\u{1b}.php".into()],
            },
            "open_to_others",
            r"2 entries are writable by others (o+w): a/x.php, a/y\u{1b}.php",
        ),
        (
            ItemWarning::ReplaceUnconfirmed,
            "replace_unconfirmed",
            "the installed file and version are unchanged, so the replacement cannot be \
             confirmed",
        ),
    ];
    for (applied, kind, text) in cases {
        assert_eq!(item_warning(&applied), (kind, text.to_string()));
    }
}

#[test]
fn site_lock_warnings_and_same_install_have_their_kinds() {
    let path = || "/tmp/apvm-lock-0123456789abcdef".to_string();
    let cases = [
        (LockWarning::MayRemain { path: path() }, "lock_may_remain"),
        (LockWarning::Vanished { path: path() }, "lock_vanished"),
        (
            LockWarning::LeftInFlight {
                path: path(),
                command: "'x'".into(),
            },
            "lock_left_in_flight",
        ),
        (
            LockWarning::ReleaseFailed {
                path: path(),
                reason: "r".into(),
            },
            "lock_release_failed",
        ),
        (
            LockWarning::Replaced {
                path: path(),
                holder: None,
            },
            "lock_replaced",
        ),
    ];
    for (lock, kind) in cases {
        let text = lock.to_string();
        assert_eq!(site_warning(&SiteWarning::Lock(lock)), (kind, text));
    }
    let same = PlanWarning::SameInstall {
        sites: vec!["a".into(), "b".into()],
        plugins_dir: "/srv/wp/wp-content/plugins".into(),
    };
    assert_eq!(
        warning(&same),
        (
            "same_install",
            "a, b are one WordPress install (/srv/wp/wp-content/plugins): they share its site \
             lock, so they are changed one after the other, and the operation runs once per \
             site"
                .into()
        )
    );
}

#[test]
fn staging_warnings_have_their_kinds_and_the_librarys_words() {
    let dir = || "/tmp/apvm.AbCdEf0123".to_string();
    let cases = [
        (
            StagingWarning::SweepFailed {
                dir: "/tmp".into(),
                line: Some("rm: x".into()),
            },
            "sweep_failed",
        ),
        (
            StagingWarning::SweepSkipped { dir: "/tmp".into() },
            "sweep_skipped",
        ),
        (StagingWarning::SpaceUnknown { dir: None }, "space_unknown"),
        (StagingWarning::NoChecksumTool, "no_checksum_tool"),
        (
            StagingWarning::CleanupFailed {
                dir: dir(),
                reason: Some("busy".into()),
            },
            "staging_cleanup_failed",
        ),
        (
            StagingWarning::LeftInFlight {
                dir: dir(),
                command: "'wp plugin install'".into(),
            },
            "staging_left_in_flight",
        ),
    ];
    for (staging, kind) in cases {
        let text = staging.to_string();
        assert!(!text.is_empty());
        assert_eq!(site_warning(&SiteWarning::Staging(staging)), (kind, text));
    }
    let (_, text) = site_warning(&SiteWarning::Staging(StagingWarning::NoChecksumTool));
    assert_eq!(
        text,
        "the server has no sha256sum, shasum or openssl: uploads are checked by size only"
    );
}

#[test]
fn multisite_steps_notes_and_warnings_name_the_sites() {
    let subsite = SubsiteRef {
        id: NonZeroU64::new(2).unwrap(),
        url: "http://multi.test/sub\u{1b}1/".into(),
    };
    let action = Action::DeactivateSubsite {
        slug: slug("a"),
        subsite,
        cause: Cause::Requested,
    };
    // The URL comes from the site: escaped.
    assert_eq!(
        step_text(&action, &slug("a")),
        "deactivate on site 2 (http://multi.test/sub\\u{1b}1/)"
    );
    assert_eq!(
        done_text(&action, &slug("a")),
        "deactivated on site 2 (http://multi.test/sub\\u{1b}1/)"
    );
    assert_eq!(action_kind(&action), "deactivate_subsite");
    let ids = |n: &[u64]| n.iter().map(|n| NonZeroU64::new(*n).unwrap()).collect();
    assert_eq!(
        note(
            &PlanNote::SubsiteActivationsNotRestored {
                sites: ids(&[2, 3])
            },
            &slug("a")
        ),
        (
            "subsite_activations_not_restored",
            "a is deactivated on sites 2, 3 of the network, which had activated it on their \
             own, and not activated there again"
                .into()
        )
    );
    assert!(
        note(
            &PlanNote::SubsiteActivationsNotRestored { sites: ids(&[4]) },
            &slug("a")
        )
        .1
        .starts_with("a is deactivated on site 4 of")
    );
    assert_eq!(
        warning(&PlanWarning::NetworkOnlyRestore { slug: slug("a") }),
        (
            "network_only_restore",
            "a was active on this site alone, but it is network-only: it is re-activated \
             network-wide (WordPress activates it on every site of the network)"
                .into()
        )
    );
}

#[test]
fn switches_beyond_this_site_name_where_they_reach() {
    let free = slug("backwpup");
    let pro = slug("backwpup-pro");
    // A sibling switched off on another site of the network.
    let action = Action::DeactivateSubsite {
        slug: free.clone(),
        subsite: SubsiteRef {
            id: NonZeroU64::new(2).unwrap(),
            url: "http://n.test/s2/".into(),
        },
        cause: Cause::Switch,
    };
    assert_eq!(
        step_text(&action, &pro),
        "switch off backwpup on site 2 (http://n.test/s2/)"
    );
    assert_eq!(
        done_text(&action, &pro),
        "backwpup switched off on site 2 (http://n.test/s2/)"
    );
    assert_eq!(action_kind(&action), "deactivate_subsite");
    // A network-active sibling switched off.
    let action = Action::Deactivate {
        slug: free.clone(),
        scope: ActivationScope::Network,
        mode: DeactivateMode::Load,
        cause: Cause::Switch,
    };
    assert_eq!(step_text(&action, &pro), "switch off backwpup (network)");
    assert_eq!(done_text(&action, &pro), "backwpup switched off (network)");
    assert_eq!(action_kind(&action), "switch_off");
    // The notes say where.
    let ids =
        |n: &[u64]| -> Vec<NonZeroU64> { n.iter().map(|n| NonZeroU64::new(*n).unwrap()).collect() };
    let reach = |network, here, sites: &[u64]| SiblingReach {
        network,
        here,
        sites: ids(sites),
        kept: Vec::new(),
    };
    let switch = |reach| PlanNote::Switch {
        sibling: free.clone(),
        reach,
    };
    let tail = " (they conflict when active) and not turned back on if the activation fails; \
                --keep-siblings keeps both active";
    for (reach, place) in [
        (reach(false, true, &[]), ""),
        (reach(true, false, &[]), ", network-wide on every site"),
        (reach(true, true, &[]), ", network-wide on every site"),
        (
            reach(true, false, &[3]),
            ", network-wide on every site, and on site 3 of the network, where it was \
             activated on its own",
        ),
        (
            reach(false, true, &[2, 3]),
            ", on this site and on sites 2, 3 of the network, where it was activated on its \
             own",
        ),
        (
            reach(false, false, &[2]),
            ", on site 2 of the network, where it was activated on its own",
        ),
    ] {
        let expected = format!("backwpup is switched off first{place}{tail}");
        assert_eq!(note(&switch(reach), &pro), ("switch", expected));
    }
    let stays = PlanNote::SiblingStaysActive {
        sibling: free.clone(),
        reach: reach(false, false, &[2]),
    };
    assert_eq!(
        note(&stays, &pro),
        (
            "sibling_stays_active",
            "backwpup stays active too, on site 2 of the network, where it was activated on its \
             own: only one edition runs per request, backwpup-pro (WordPress loads it first)"
                .into()
        )
    );
    // A network-wide switch that other sites outlive names them.
    for (kept, place) in [
        (
            &[2][..],
            ", network-wide but not on site 2 of the network, which activated it on its own and \
             keeps it",
        ),
        (
            &[2, 3][..],
            ", network-wide but not on sites 2, 3 of the network, which activated it on their \
             own and keep it",
        ),
    ] {
        let reach = SiblingReach {
            kept: ids(kept),
            ..reach(true, true, &[])
        };
        let expected = format!("backwpup is switched off first{place}{tail}");
        assert_eq!(note(&switch(reach), &pro), ("switch", expected));
    }
    assert!(reach(false, true, &[]).is_here_only() && !reach(false, true, &[]).beyond_here());
    assert!(reach(true, false, &[]).beyond_here() && reach(false, false, &[2]).beyond_here());
    assert_eq!(
        SiblingReach::of(ActivationScope::Network),
        reach(true, false, &[])
    );
}

#[test]
fn install_steps_name_what_they_replace_and_bring() {
    use InstallMode::{Fresh, Replace};
    let cases = [
        (
            Fresh,
            None,
            Some("1.2.0"),
            "install 1.2.0",
            "installed 1.2.0",
        ),
        (
            Fresh,
            Some("1.0"),
            Some("pro-en 5.7.7"),
            "install pro-en 5.7.7",
            "installed pro-en 5.7.7",
        ),
        (Fresh, None, None, "install", "installed"),
        (
            Replace,
            Some("pro-de 5.7.6"),
            Some("pro-en 5.7.7"),
            "replace files pro-de 5.7.6 → pro-en 5.7.7",
            "replaced pro-de 5.7.6 → pro-en 5.7.7",
        ),
        (
            Replace,
            None,
            Some("2.0"),
            "replace files ? → 2.0",
            "replaced ? → 2.0",
        ),
        (
            Replace,
            Some("1.0"),
            None,
            "replace files 1.0 → ?",
            "replaced 1.0 → ?",
        ),
        (Replace, None, None, "replace files", "files replaced"),
    ];
    for (mode, from, to, todo, done) in cases {
        assert_eq!(install_text(mode, from, to, false), todo);
        assert_eq!(install_text(mode, from, to, true), done);
    }
}

#[test]
fn an_installed_plugin_is_named_by_its_variant_and_version() {
    let plan = plan_of(
        activate(&["backwpup-pro"]),
        &[site_with_pro("shop", &backwpup("inactive"), "pro-de")],
    );
    let pro = |plan: &BatchPlan<_>| {
        let site = &plan.sites()[0];
        let item = site
            .items
            .iter()
            .find(|i| i.slug.as_str() == "backwpup-pro");
        item.expect("pro").now.clone()
    };
    let now = pro(&plan);
    let ident = installed_ident(&now).expect("installed");
    assert!(ident.starts_with("pro-de "), "{ident}");
    assert_eq!(now_text(&now), format!("{ident} · inactive"));
    assert_eq!(installed_ident(&Now::Absent), None);
    assert_eq!(installed_ident(&Now::Undetermined), None);
}

#[test]
fn now_formats_any_installed_state_and_escapes_it() {
    let installed = |status: &str, version: Option<&str>, variant: Option<SiteVariant>| {
        Now::Installed(Installed {
            status: PluginStatus::parse(status),
            version: version.map(str::to_string),
            file: "a/a.php".into(),
            variant,
        })
    };
    let known = installed(
        "inactive",
        Some("5.7.7"),
        Some(SiteVariant::Known("pro-de".into())),
    );
    assert_eq!(now_text(&known), "pro-de 5.7.7 · inactive");
    let unknown = installed("inactive", Some("5.7.7"), Some(SiteVariant::Unknown));
    assert_eq!(now_text(&unknown), "variant ? 5.7.7 · inactive");
    assert_eq!(
        now_text(&installed("active", Some("5.7.6"), None)),
        "5.7.6 · active"
    );
    assert_eq!(now_text(&installed("active", None, None)), "active");
    // Text from the site is escaped.
    let odd = installed("active", Some("1\u{1b}"), None);
    assert_eq!(now_text(&odd), r"1\u{1b} · active");
    assert_eq!(now_text(&Now::Absent), "—");
    assert_eq!(now_text(&Now::Undetermined), "?");
}

#[test]
fn every_package_warning_has_a_stable_kind() {
    let cases = [
        (
            PackageWarning::Symlinks {
                entries: vec!["a/l".into()],
            },
            "package_symlinks",
        ),
        (
            PackageWarning::SeveralPluginFiles {
                main: "a/a.php".into(),
                others: vec!["a/b.php".into()],
            },
            "package_several_plugin_files",
        ),
        (
            PackageWarning::AmbiguousVariant {
                variants: vec!["pro-de".into(), "pro-en".into()],
            },
            "package_ambiguous_variant",
        ),
    ];
    for (warning, kind) in cases {
        assert_eq!(package_warning_kind(&warning), kind, "{warning:?}");
    }
}

#[test]
fn the_ownership_precaution_agrees_with_how_many_commands_there_are() {
    assert_eq!(
        ownership_precaution(1),
        format!("apvm never runs this as root; review it, then run it as root {PRECAUTION}")
    );
    for many in [0, 2, 3] {
        assert_eq!(
            ownership_precaution(many),
            format!(
                "apvm never runs these as root; review them, then run them as root {PRECAUTION}"
            ),
            "{many}"
        );
    }
}

/// The reach of a sibling active on this site alone (every single site).
fn here() -> SiblingReach {
    SiblingReach::of(ActivationScope::Site)
}

/// Inspect a zip at `dir/<name>` holding `<slug>/<slug>.php` with
/// `version_line` in its headers and the `extra` files.
///
/// # Arguments
///
/// * `dir` - Where the zip is written
/// * `name` - The zip's file name
/// * `slug` - The plugin folder
/// * `version_line` - The `Version` header line, or `""` for none
/// * `extra` - More files (`(path in the folder, content)`)
/// * `hints` - Plugin hints, for variant markers
fn package(
    dir: &std::path::Path,
    name: &str,
    (slug, version_line): (&str, &str),
    extra: &[(&str, &str)],
    hints: &crate::PluginHints,
) -> PluginPackage {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let main = format!("<?php\n/*\n * Plugin Name: {slug}\n{version_line} */\n");
    let files = std::iter::once((format!("{slug}.php"), main)).chain(
        extra
            .iter()
            .map(|(p, c)| ((*p).to_string(), (*c).to_string())),
    );
    for (path, content) in files {
        writer
            .start_file(
                format!("{slug}/{path}"),
                zip::write::SimpleFileOptions::default(),
            )
            .expect("entry");
        writer.write_all(content.as_bytes()).expect("content");
    }
    let path = dir.join(name);
    std::fs::write(&path, writer.finish().expect("zip").into_inner()).expect("write");
    PluginPackage::inspect(&path, hints).expect("a valid package")
}

/// Hints with `multi`: two variants told apart by a marker file.
fn marked_hints() -> crate::PluginHints {
    use crate::{PluginHint, ProjectHints, VariantHint, VariantMarker};
    let variant = |name: &str, needle: &str| VariantHint {
        name: name.into(),
        marker: Some(VariantMarker {
            path: "edition.php".into(),
            needle: needle.into(),
        }),
    };
    crate::PluginHints::new(vec![ProjectHints {
        name: "multi".into(),
        plugins: vec![PluginHint {
            slug: "multi".into(),
            variants: vec![variant("de", "edition-de"), variant("en", "edition-en")],
        }],
        family: None,
    }])
    .expect("valid hints")
}

#[test]
fn a_package_names_its_variant_or_says_it_cannot_or_has_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hints = marked_hints();
    let version = " * Version: 2.0\n";
    let de = package(
        dir.path(),
        "de.zip",
        ("multi", version),
        &[("edition.php", "<?php // edition-de\n")],
        &hints,
    );
    assert_eq!(package_variant_text(&de), "de");
    let unmarked = package(dir.path(), "u.zip", ("multi", version), &[], &hints);
    assert_eq!(package_variant_text(&unmarked), "?", "no marker matched");
    let plain = package(dir.path(), "p.zip", ("plain", version), &[], &hints);
    assert_eq!(package_variant_text(&plain), "—", "no variants");
    assert_eq!(package_version_text(&plain), "2.0");
    let bare = package(dir.path(), "b.zip", ("plain", ""), &[], &hints);
    assert_eq!(package_version_text(&bare), "?", "no Version header");
}

#[test]
fn a_package_record_quotes_its_path_and_lists_every_field() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hints = marked_hints();
    let zip = package(
        dir.path(),
        "a slug x.zip",
        ("multi", " * Version: 2.0\n"),
        &[("edition.php", "<?php // edition-en\n")],
        &hints,
    );
    let path = zip.path().display().to_string();
    assert_eq!(
        package_record(&zip),
        format!(
            "'{path}' slug multi variant en version 2.0 size {} sha256 {}",
            zip.size(),
            zip.sha256()
        )
    );
    // The hash of one that holds a secret could give it away.
    let secret = zip.clone().holding_secret();
    assert_eq!(
        format!("{} sha256 {}", package_record(&secret), zip.sha256()),
        package_record(&zip)
    );
    // Escaped: a version header with a control character cannot forge
    // another log field or line.
    let odd = package(
        dir.path(),
        "odd.zip",
        ("plain", " * Version: 1\u{1b}[2J\n"),
        &[],
        &hints,
    );
    let raw = odd.headers().version.as_deref().unwrap_or_default();
    assert!(raw.contains('\u{1b}'), "the header keeps it: {raw:?}");
    assert!(
        !package_record(&odd).contains('\u{1b}'),
        "{}",
        package_record(&odd)
    );
}

#[test]
fn log_quoted_writes_a_quote_as_a_shell_reads_it() {
    assert_eq!(log_quoted("a b"), "'a b'");
    assert_eq!(log_quoted("it's"), "'it'\\''s'");
    assert_eq!(log_quoted("x\ny"), "'x\\u{a}y'");
    assert_eq!(log_quoted(""), "''");
}

#[test]
fn a_package_record_escapes_a_quote_in_its_path() {
    // Unescaped, `'` would close the quotes early: the path would end at
    // `a` and ` slug evil.zip` would read as a field.
    let dir = tempfile::tempdir().expect("tempdir");
    let zip = package(
        dir.path(),
        "a' slug evil.zip",
        ("plain", " * Version: 1.0\n"),
        &[],
        &marked_hints(),
    );
    let quoted = dir
        .path()
        .join("a'\\'' slug evil.zip")
        .display()
        .to_string();
    assert_eq!(
        package_record(&zip),
        format!(
            "'{quoted}' slug plain variant — version 1.0 size {} sha256 {}",
            zip.size(),
            zip.sha256()
        )
    );
}

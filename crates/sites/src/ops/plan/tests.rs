//! The planner's tables and rules (plan §6.3, §6.7, §6.9), on plugin lists
//! parsed from WP-CLI-shaped JSON and packages inspected from generated
//! zips.

use std::io::{Cursor, Write};

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;
use crate::error::Code;
use crate::hints::{FamilyTraits, PluginHint, ProjectHints, VariantHint, VariantMarker};
use crate::ops::model::SiteVariant;
use crate::wp::CommandOutput;
use crate::wp::parse;

mod multisite;

/// BackWPup Pro's marker file (plan §3.1).
const LICENSE: &str = "inc/Pro/License/License.php";

/// A slug.
fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

/// Slugs.
fn slugs(texts: &[&str]) -> Vec<Slug> {
    texts.iter().map(|t| slug(t)).collect()
}

/// A single-slug project without variants.
fn single(name: &str) -> ProjectHints {
    ProjectHints {
        name: name.into(),
        plugins: vec![PluginHint {
            slug: name.into(),
            variants: Vec::new(),
        }],
        family: None,
    }
}

/// BackWPup (free, pro-de, pro-en; conflicts when active, shared data),
/// WP Rocket, and `parent`/`child` single-slug projects.
fn hints() -> PluginHints {
    let marked = |name: &str, needle: &str| VariantHint {
        name: name.into(),
        marker: Some(VariantMarker {
            path: LICENSE.into(),
            needle: needle.into(),
        }),
    };
    PluginHints::new(vec![
        ProjectHints {
            name: "backwpup".into(),
            plugins: vec![
                PluginHint {
                    slug: "backwpup".into(),
                    variants: vec![VariantHint {
                        name: "free".into(),
                        marker: None,
                    }],
                },
                PluginHint {
                    slug: "backwpup-pro".into(),
                    variants: vec![
                        marked("pro-de", "https://backwpup.de/"),
                        marked("pro-en", "https://backwpup.com/"),
                    ],
                },
            ],
            family: Some(FamilyTraits {
                conflicts_when_active: true,
                shared_data: true,
            }),
        },
        single("wp-rocket"),
        single("parent"),
        single("child"),
    ])
    .unwrap()
}

/// The WP-CLI name of a row's file for its status.
fn name_of(file: &str, status: &str) -> String {
    match (file.split_once('/'), status) {
        (Some((folder, _)), _) => folder.to_string(),
        (None, "dropin") => file.to_string(),
        (None, _) => file.trim_end_matches(".php").to_string(),
    }
}

/// A row's JSON, with `extra` fields appended.
fn row_json(file: &str, status: &str, extra: &str) -> String {
    format!(
        r#"{{"name":"{}","status":"{status}","version":"1.0","file":"{file}","title":"T"{extra}}}"#,
        name_of(file, status)
    )
}

/// `plugin list` of `rows` (`(file, status)`, version `1.0`).
fn list(rows: &[(&str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(file, status)| row_json(file, status, ""))
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::plugin_list(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .unwrap()
        .value
}

/// The `REGULAR_PLUGINS` read of `rows`.
fn regular_list(rows: &[(&str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(file, status)| {
            let hex: String = file.bytes().map(|b| format!("{b:02x}")).collect();
            row_json(file, status, &format!(r#","file_hex":"{hex}""#))
        })
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::regular_plugins(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .unwrap()
        .value
}

/// A single site's facts: PHP 8.4.26, WordPress 6.9.
fn facts() -> PlanFacts {
    PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    }
}

/// A site `s` with `rows`.
fn site(rows: &[(&str, &str)]) -> SiteInput {
    SiteInput::new("s", facts(), list(rows))
}

/// Plan `request` on `input`.
fn plan_on(request: OperationRequest, input: SiteInput) -> SitePlan {
    plan_with(request, PlanOptions::default(), input)
}

/// Plan `request` on `input` with `options`.
fn plan_with(request: OperationRequest, options: PlanOptions, input: SiteInput) -> SitePlan {
    let batch = plan(request, options, &hints(), &[input]).unwrap();
    batch.sites()[0].clone()
}

/// The selection of `texts`.
fn named(texts: &[&str]) -> PluginSelection {
    PluginSelection::Slugs(slugs(texts))
}

/// `activate` with health checks.
fn activate_req(plugins: PluginSelection, keep_siblings: bool) -> OperationRequest {
    OperationRequest::Activate {
        plugins,
        activation: Activation {
            network: false,
            keep_siblings,
        },
        health_check: true,
    }
}

/// `deactivate` (loading the plugin).
fn deactivate_req(plugins: PluginSelection) -> OperationRequest {
    OperationRequest::Deactivate {
        plugins,
        no_load: false,
    }
}

/// `uninstall`.
fn uninstall_req(plugins: PluginSelection) -> OperationRequest {
    OperationRequest::Uninstall { plugins }
}

/// `reset`.
fn reset_req(plugins: PluginSelection, reactivate: bool) -> OperationRequest {
    OperationRequest::Reset {
        plugins,
        reactivate,
        keep_siblings: false,
    }
}

/// `ownership`.
fn ownership_req(plugins: PluginSelection, fix: bool) -> OperationRequest {
    OperationRequest::Ownership { plugins, fix }
}

/// An install request of `sources`, with health checks.
fn install_req(
    sources: Vec<PackageSource>,
    policy: IfInstalled,
    activate: Option<Activation>,
) -> OperationRequest {
    OperationRequest::Install {
        sources,
        policy,
        activate,
        health_check: true,
    }
}

/// A build source of BackWPup.
fn bwu(slug_text: &str, variant: &str) -> PackageSource {
    PackageSource::Build {
        project: "backwpup".into(),
        slug: slug(slug_text),
        variant: Some(variant.into()),
    }
}

/// A build source of a single-slug project.
fn build(name: &str) -> PackageSource {
    PackageSource::Build {
        project: name.into(),
        slug: slug(name),
        variant: None,
    }
}

/// A cause, as a suffix.
fn cause_suffix(cause: &Cause) -> &'static str {
    match cause {
        Cause::Requested => "",
        Cause::Switch => " (switch)",
        Cause::Reinstall => " (reinstall)",
        Cause::Restore => " (restore)",
    }
}

/// A scope, as a suffix.
fn scope_suffix(scope: &ActivationScope) -> &'static str {
    match scope {
        ActivationScope::Network => " --network",
        ActivationScope::Site => "",
    }
}

/// An action, in words.
fn render_action(action: &Action) -> String {
    match action {
        Action::Deactivate {
            slug,
            scope,
            mode,
            cause,
        } => {
            let no_load = if *mode == DeactivateMode::NoLoad {
                " --no-load"
            } else {
                ""
            };
            format!(
                "deactivate {slug}{}{no_load}{}",
                scope_suffix(scope),
                cause_suffix(cause)
            )
        }
        Action::Own {
            slug,
            check,
            repair,
        } => {
            let kind = if *check == OwnCheck::Full {
                "full"
            } else {
                "owner"
            };
            let only = if *repair { "" } else { " check-only" };
            format!("own-{kind} {slug}{only}")
        }
        Action::Uninstall { slug } => format!("uninstall {slug}"),
        Action::Reset { slug } => format!("reset {slug}"),
        Action::Delete { slug } => format!("delete {slug}"),
        Action::Install { slug, source, mode } => {
            let force = if *mode == InstallMode::Replace {
                " --force"
            } else {
                ""
            };
            format!("install{force} {slug}#{source}")
        }
        Action::Activate { slug, scope, cause } => {
            format!(
                "activate {slug}{}{}",
                scope_suffix(scope),
                cause_suffix(cause)
            )
        }
        Action::HealthCheck { slug } => format!("boots {slug}"),
        Action::DeactivateSubsite {
            slug,
            subsite,
            cause,
        } => format!(
            "deactivate {slug} on site {}{}",
            subsite.id,
            cause_suffix(cause)
        ),
    }
}

/// Every step of a plan, in words.
fn steps(plan: &SitePlan) -> Vec<String> {
    plan.steps
        .iter()
        .map(|s| render_action(&s.action))
        .collect()
}

/// The steps of an outcome, in words.
fn outcome_steps(outcome: &Outcome) -> Vec<String> {
    match outcome {
        Outcome::Steps(steps) => steps.iter().map(|(_, a, _)| render_action(a)).collect(),
        _ => Vec::new(),
    }
}

/// An outcome's kind, as the item would get it.
fn outcome_kind(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Steps(_) => "act".into(),
        Outcome::NoOp => "no-op".into(),
        Outcome::Skipped(reason) => format!("skipped {reason:?}"),
        Outcome::Blocked(reason) => format!("blocked {}", reason.code()),
    }
}

/// The item for `text`.
fn item<'p>(plan: &'p SitePlan, text: &str) -> &'p PlanItem {
    plan.items
        .iter()
        .find(|item| item.slug.as_str() == text)
        .unwrap_or_else(|| panic!("no item {text}"))
}

/// The disposition of the item for `text`.
fn disposition<'p>(plan: &'p SitePlan, text: &str) -> &'p Disposition {
    &item(plan, text).disposition
}

/// The block code of the item for `text`.
fn blocked_code(plan: &SitePlan, text: &str) -> Option<Code> {
    match disposition(plan, text) {
        Disposition::Blocked(reason) => Some(reason.code()),
        _ => None,
    }
}

/// The item slugs, in order.
fn item_slugs(plan: &SitePlan) -> Vec<&str> {
    plan.items.iter().map(|i| i.slug.as_str()).collect()
}

/// A temporary directory for zips.
struct Zips(tempfile::TempDir);

impl Zips {
    /// A fresh directory.
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    /// Inspect a zip of plugin `folder` whose main file has `headers`
    /// (lines after `Plugin Name`), plus `files` (`(path in folder, text)`).
    fn package(&self, folder: &str, headers: &str, files: &[(&str, &str)]) -> PluginPackage {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        let main = format!("<?php\n/*\n * Plugin Name: {folder}\n{headers}*/\n");
        writer
            .start_file(format!("{folder}/{folder}.php"), options)
            .unwrap();
        writer.write_all(main.as_bytes()).unwrap();
        for (path, text) in files {
            writer
                .start_file(format!("{folder}/{path}"), options)
                .unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        let count = std::fs::read_dir(self.0.path()).unwrap().count();
        let path = self.0.path().join(format!("p{count}.zip"));
        std::fs::write(&path, bytes).unwrap();
        PluginPackage::inspect(&path, &hints()).unwrap()
    }

    /// A BackWPup Pro zip of `variant` (`pro-de`/`pro-en`).
    fn pro(&self, variant: &str, version: &str) -> PluginPackage {
        let needle = if variant == "pro-de" {
            "https://backwpup.de/"
        } else {
            "https://backwpup.com/"
        };
        let license = format!("<?php const URL = '{needle}';");
        self.package(
            "backwpup-pro",
            &format!(" * Version: {version}\n"),
            &[(LICENSE, &license)],
        )
    }
}

// ---- plan §6.3's table: verb × observed status ----

/// Every lifecycle verb, with flags.
fn verbs() -> Vec<(&'static str, Verb)> {
    let activation = Activation::default();
    vec![
        (
            "activate",
            Verb::Activate {
                activation,
                health_check: true,
            },
        ),
        ("deactivate", Verb::Deactivate { no_load: false }),
        ("deactivate --no-load", Verb::Deactivate { no_load: true }),
        ("uninstall", Verb::Uninstall),
        (
            "reset",
            Verb::Reset {
                reactivate: false,
                keep_siblings: false,
            },
        ),
        (
            "reset --activate",
            Verb::Reset {
                reactivate: true,
                keep_siblings: false,
            },
        ),
        ("delete", Verb::Delete),
        ("ownership", Verb::Ownership { fix: false }),
        ("ownership --fix", Verb::Ownership { fix: true }),
    ]
}

#[test]
fn absent_plugins_are_skipped_or_blocked_as_the_table_says() {
    let expected = [
        ("activate", "blocked not_installed"),
        ("deactivate", "skipped NotInstalled"),
        ("deactivate --no-load", "skipped NotInstalled"),
        ("uninstall", "skipped NotInstalled"),
        ("reset", "blocked not_installed"),
        ("reset --activate", "blocked not_installed"),
        ("delete", "skipped NotInstalled"),
        ("ownership", "skipped NotInstalled"),
        ("ownership --fix", "skipped NotInstalled"),
    ];
    for ((name, verb), (expected_name, kind)) in verbs().into_iter().zip(expected) {
        assert_eq!(name, expected_name);
        assert_eq!(outcome_kind(&absent_lifecycle(verb)), kind, "{name}");
    }
}

/// The expected steps of a verb for (inactive, active, active-network).
type Row = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);

#[test]
fn installed_plugins_get_the_tables_steps() {
    let x = slug("x");
    let expected: [Row; 9] = [
        ("activate", &["activate x", "boots x"], &[], &[]),
        (
            "deactivate",
            &[],
            &["deactivate x"],
            &["deactivate x --network"],
        ),
        (
            "deactivate --no-load",
            &[],
            &["deactivate x --no-load"],
            &["deactivate x --network --no-load"],
        ),
        (
            "uninstall",
            &["own-owner x", "uninstall x"],
            &["deactivate x", "own-owner x", "uninstall x"],
            &["deactivate x --network", "own-owner x", "uninstall x"],
        ),
        (
            "reset",
            &["reset x"],
            &["deactivate x", "reset x"],
            &["deactivate x --network", "reset x"],
        ),
        (
            "reset --activate",
            // Inactive before: an activation on request (plan §6.9 switch).
            &["reset x", "activate x", "boots x"],
            &["deactivate x", "reset x", "activate x (restore)", "boots x"],
            &[
                "deactivate x --network",
                "reset x",
                "activate x --network (restore)",
                "boots x",
            ],
        ),
        (
            "delete",
            &["own-owner x", "delete x"],
            &["deactivate x", "own-owner x", "delete x"],
            &["deactivate x --network", "own-owner x", "delete x"],
        ),
        (
            "ownership",
            &["own-full x check-only"],
            &["own-full x check-only"],
            &["own-full x check-only"],
        ),
        (
            "ownership --fix",
            &["own-full x"],
            &["own-full x"],
            &["own-full x"],
        ),
    ];
    let scopes = [
        None,
        Some(ActivationScope::Site),
        Some(ActivationScope::Network),
    ];
    for ((name, verb), (expected_name, inactive, active, network)) in
        verbs().into_iter().zip(expected)
    {
        assert_eq!(name, expected_name);
        for (scope, steps) in scopes.into_iter().zip([inactive, active, network]) {
            let outcome = installed_lifecycle(verb, &x, scope);
            assert_eq!(outcome_steps(&outcome), steps.to_vec(), "{name} {scope:?}");
            let kind = if steps.is_empty() { "no-op" } else { "act" };
            assert_eq!(outcome_kind(&outcome), kind, "{name} {scope:?}");
        }
    }
}

#[test]
fn each_step_carries_the_state_it_must_leave() {
    let plan = plan_on(
        reset_req(named(&["a"]), true),
        site(&[("a/a.php", "active")]),
    );
    let verifies: Vec<Verify> = plan.steps.iter().map(|s| s.verify).collect();
    assert_eq!(
        verifies,
        [
            Verify::Inactive,
            Verify::Inactive,
            Verify::Active(ActivationScope::Site),
            Verify::Boots
        ]
    );
    let plan = plan_on(
        uninstall_req(named(&["a"])),
        site(&[("a/a.php", "inactive")]),
    );
    let verifies: Vec<Verify> = plan.steps.iter().map(|s| s.verify).collect();
    assert_eq!(verifies, [Verify::Owned, Verify::Absent]);
}

#[test]
fn health_checks_follow_activations_only_when_asked() {
    let request = OperationRequest::Activate {
        plugins: named(&["a"]),
        activation: Activation::default(),
        health_check: false,
    };
    let plan = plan_on(request, site(&[("a/a.php", "inactive")]));
    assert_eq!(steps(&plan), ["activate a"]);
}

#[test]
fn repeats_are_idempotent_no_ops_and_change_nothing() {
    let input = site(&[("a/a.php", "active"), ("b/b.php", "inactive")]);
    let plan = plan_on(activate_req(named(&["a"]), false), input.clone());
    assert_eq!(*disposition(&plan, "a"), Disposition::NoOp);
    assert!(plan.steps.is_empty());
    assert!(!plan.mutates());
    let plan = plan_on(deactivate_req(named(&["b"])), input.clone());
    assert_eq!(*disposition(&plan, "b"), Disposition::NoOp);
    for request in [
        uninstall_req(named(&["gone"])),
        OperationRequest::Delete {
            plugins: named(&["gone"]),
        },
        deactivate_req(named(&["gone"])),
        ownership_req(named(&["gone"]), true),
    ] {
        let plan = plan_on(request, input.clone());
        assert_eq!(
            *disposition(&plan, "gone"),
            Disposition::Skipped(SkipReason::NotInstalled)
        );
        assert!(!plan.mutates());
    }
    let batch = super::plan(
        activate_req(named(&["a"]), false),
        PlanOptions::default(),
        &hints(),
        &[input],
    )
    .unwrap();
    assert!(!batch.mutates());
}

#[test]
fn an_ownership_check_does_not_mutate_and_a_fix_does() {
    let input = site(&[("a/a.php", "inactive")]);
    let check = plan_on(ownership_req(named(&["a"]), false), input.clone());
    assert!(!check.mutates());
    assert_eq!(check.steps[0].phase, Phase::Ownership);
    let fix = plan_on(ownership_req(named(&["a"]), true), input);
    assert!(fix.mutates());
}

#[test]
fn only_asked_ownership_checks_on_policy_off_sites_are_skipped_and_stay_so() {
    let input = site(&[("a/a.php", "active"), ("b/b.php", "inactive")]);
    let checks = || {
        plan(
            ownership_req(named(&["a", "b", "ghost"]), true),
            PlanOptions::default(),
            &hints(),
            std::slice::from_ref(&input),
        )
        .unwrap()
    };
    // Another site's policy: nothing changes.
    let kept = checks().skip_unchecked(|id| id == "elsewhere");
    assert_eq!(disposition(&kept.sites()[0], "a"), &Disposition::Act);
    assert_eq!(steps(&kept.sites()[0]), ["own-full a", "own-full b"]);
    let skipped = checks().skip_unchecked(|_| true);
    let off = Disposition::Skipped(SkipReason::OwnershipOff);
    let site_plan = &skipped.sites()[0];
    assert_eq!(disposition(site_plan, "a"), &off);
    assert_eq!(disposition(site_plan, "b"), &off);
    // Not installed stays what it was.
    assert_eq!(
        disposition(site_plan, "ghost"),
        &Disposition::Skipped(SkipReason::NotInstalled)
    );
    assert!(site_plan.steps.is_empty());
    let bound = skipped.bind(Vec::new()).unwrap();
    assert_eq!(disposition(&bound.sites()[0], "a"), &off);
    assert!(bound.sites()[0].steps.is_empty());
    // A removal's own check is not what was asked: it still runs (the
    // executor skips it silently while the policy is off).
    let removal = plan(
        uninstall_req(named(&["a"])),
        PlanOptions::default(),
        &hints(),
        std::slice::from_ref(&input),
    )
    .unwrap()
    .skip_unchecked(|_| true);
    assert_eq!(disposition(&removal.sites()[0], "a"), &Disposition::Act);
    assert!(steps(&removal.sites()[0]).contains(&"own-owner a".to_string()));
}

#[test]
fn a_no_load_deactivation_warns_when_its_wp_cli_name_is_shared() {
    // `hello.php` and `hello/x.php` are both `hello` to WP-CLI, so
    // `--skip-plugins=hello` skips both.
    let input = site(&[
        ("hello.php", "active"),
        ("hello/x.php", "inactive"),
        ("a/a.php", "active"),
    ]);
    let no_load = |names: &[&str]| OperationRequest::Deactivate {
        plugins: named(names),
        no_load: true,
    };
    let plan = plan_on(no_load(&["hello.php", "a"]), input.clone());
    assert_eq!(disposition(&plan, "hello.php"), &Disposition::Act);
    assert_eq!(
        plan.warnings,
        [PlanWarning::NoLoadSkipsOthers {
            slug: slug("hello.php"),
            name: slug("hello"),
            files: vec!["'hello/x.php'".into()],
        }]
    );
    // Loading the plugin skips nothing; an unshared name warns nothing.
    let loaded = plan_on(deactivate_req(named(&["hello.php"])), input.clone());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let alone = plan_on(no_load(&["a"]), input);
    assert!(alone.warnings.is_empty(), "{:?}", alone.warnings);
}

// ---- must-use plugins, drop-ins, undetermined lookups ----

#[test]
fn must_use_plugins_and_drop_ins_are_blocked_when_named() {
    let mut input = site(&[("mu.php", "must-use"), ("advanced-cache.php", "dropin")]);
    input.regular = Some(regular_list(&[]));
    let both = || named(&["mu", "advanced-cache.php"]);
    for request in [
        activate_req(both(), false),
        deactivate_req(both()),
        uninstall_req(both()),
        reset_req(both(), false),
        OperationRequest::Delete { plugins: both() },
        ownership_req(both(), true),
    ] {
        let plan = plan_on(request, input.clone());
        assert_eq!(
            *disposition(&plan, "mu"),
            Disposition::Blocked(BlockReason::Unmanaged(PluginStatus::MustUse))
        );
        assert_eq!(
            *disposition(&plan, "advanced-cache.php"),
            Disposition::Blocked(BlockReason::Unmanaged(PluginStatus::Dropin))
        );
        assert_eq!(blocked_code(&plan, "mu"), Some(Code::UnmanagedPlugin));
        assert!(plan.steps.is_empty());
        let Now::Installed(now) = &item(&plan, "mu").now else {
            panic!("a must-use plugin is installed");
        };
        assert_eq!(now.status, PluginStatus::MustUse);
    }
}

#[test]
fn must_use_plugins_and_drop_ins_are_never_selected() {
    let input = site(&[("mu.php", "must-use"), ("advanced-cache.php", "dropin")]);
    let all = PluginSelection::All {
        exclude: Vec::new(),
    };
    let plan = plan_on(uninstall_req(all), input);
    assert!(plan.items.is_empty());
    assert_eq!(plan.warnings, [PlanWarning::NothingSelected]);
}

#[test]
fn without_the_regular_read_a_shadowed_name_is_undetermined_never_absent() {
    let plan = plan_on(
        uninstall_req(named(&["hello"])),
        site(&[("hello.php", "must-use")]),
    );
    assert_eq!(
        *disposition(&plan, "hello"),
        Disposition::Blocked(BlockReason::Undetermined(Undetermined::Shadowed))
    );
    assert_eq!(blocked_code(&plan, "hello"), Some(Code::Undetermined));
    assert_eq!(item(&plan, "hello").now, Now::Undetermined);
}

#[test]
fn the_regular_read_resolves_a_plugin_hidden_by_a_must_use_plugin() {
    // An active regular hello.php hidden behind a must-use hello.php.
    let mut input = site(&[("hello.php", "must-use")]);
    input.regular = Some(regular_list(&[("hello.php", "active")]));
    let plan = plan_on(deactivate_req(named(&["hello"])), input);
    assert_eq!(steps(&plan), ["deactivate hello"]);
    // With nothing regular behind a drop-in of another name: not installed.
    let mut input = site(&[("advanced-cache.php", "dropin")]);
    input.regular = Some(regular_list(&[]));
    let plan = plan_on(uninstall_req(named(&["advanced-cache"])), input);
    assert_eq!(
        *disposition(&plan, "advanced-cache"),
        Disposition::Skipped(SkipReason::NotInstalled)
    );
}

#[test]
fn unknown_statuses_and_ambiguous_slugs_are_undetermined() {
    let input = site(&[
        ("x/x.php", "paused"),
        ("two/a.php", "active"),
        ("two/b.php", "inactive"),
    ]);
    let plan = plan_on(uninstall_req(named(&["x", "two"])), input);
    assert_eq!(
        *disposition(&plan, "x"),
        Disposition::Blocked(BlockReason::Undetermined(Undetermined::UnknownStatus(
            "paused".into()
        )))
    );
    assert_eq!(
        *disposition(&plan, "two"),
        Disposition::Blocked(BlockReason::Undetermined(Undetermined::Ambiguous))
    );
    assert!(plan.steps.is_empty());
}

// ---- site gates ----

#[test]
fn multisite_mutations_are_planned_like_any_other_site() {
    let mut input = site(&[("a/a.php", "active-network"), ("b/b.php", "inactive")]);
    input.facts.multisite = true;
    let plan = plan_on(uninstall_req(named(&["a", "b"])), input.clone());
    for name in ["a", "b"] {
        assert_eq!(*disposition(&plan, name), Disposition::Act);
    }
    // A removal first reads the other sites' activations (plan §6.11).
    assert!(plan.pending_reads.subsites);
    let check = plan_on(ownership_req(named(&["a"]), false), input.clone());
    assert_eq!(*disposition(&check, "a"), Disposition::Act);
    let fix = plan_on(ownership_req(named(&["a"]), true), input.clone());
    assert_eq!(*disposition(&fix, "a"), Disposition::Act);
    // A no-op stays a no-op.
    let plan = plan_on(activate_req(named(&["a"]), false), input);
    assert_eq!(*disposition(&plan, "a"), Disposition::NoOp);
}

#[test]
fn network_activation_on_a_single_site_is_an_input_error() {
    let request = OperationRequest::Activate {
        plugins: named(&["a"]),
        activation: Activation {
            network: true,
            keep_siblings: false,
        },
        health_check: true,
    };
    let plan = plan_on(request, site(&[("a/a.php", "inactive")]));
    assert_eq!(
        *disposition(&plan, "a"),
        Disposition::Blocked(BlockReason::NetworkOnSingleSite)
    );
    assert_eq!(blocked_code(&plan, "a"), Some(Code::InvalidInput));
}

#[test]
fn disallow_file_mods_blocks_file_changes_unless_allowed() {
    let mut input = site(&[("a/a.php", "active"), ("b/b.php", "inactive")]);
    input.facts.disallow_file_mods = true;
    let zips = Zips::new();
    let zip = PackageSource::zip(zips.package("c", "", &[]));
    let changing = [
        uninstall_req(named(&["a"])),
        reset_req(named(&["a"]), false),
        OperationRequest::Delete {
            plugins: named(&["a"]),
        },
        install_req(vec![zip], IfInstalled::Fail, None),
    ];
    let blocked = Disposition::Blocked(BlockReason::FileModsDisallowed);
    for request in changing {
        let plan = plan_on(request.clone(), input.clone());
        assert_eq!(plan.items.len(), 1, "{request:?}");
        assert_eq!(plan.items[0].disposition, blocked, "{request:?}");
        let allow = PlanOptions {
            allow_file_mods: true,
        };
        let allowed = plan_with(request, allow, input.clone());
        assert_eq!(allowed.items[0].disposition, Disposition::Act);
    }
    for request in [
        activate_req(named(&["b"]), false),
        deactivate_req(named(&["a"])),
        ownership_req(named(&["a"]), true),
    ] {
        let plan = plan_on(request, input.clone());
        assert_eq!(plan.items[0].disposition, Disposition::Act);
    }
}

// ---- plan §6.7: install policies ----

/// A policy's expected (inactive kind, inactive steps, active kind, active
/// steps).
type PolicyRow = (
    IfInstalled,
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static [&'static str],
);

#[test]
fn install_policies_follow_the_table() {
    let x = slug("x");
    let fresh = ["install x#0", "own-full x"];
    // (policy, inactive kind, inactive steps, active kind, active steps)
    let expected: [PolicyRow; 4] = [
        (
            IfInstalled::Fail,
            "blocked already_installed",
            &[],
            "blocked already_installed",
            &[],
        ),
        (
            IfInstalled::Skip,
            "skipped AlreadyInstalled",
            &[],
            "skipped AlreadyInstalled",
            &[],
        ),
        (
            IfInstalled::Replace,
            "act",
            &["install --force x#0", "own-full x"],
            "act",
            &["install --force x#0", "own-full x"],
        ),
        (
            IfInstalled::Reinstall,
            "act",
            &["own-owner x", "uninstall x", "install x#0", "own-full x"],
            "act",
            &[
                "deactivate x (reinstall)",
                "own-owner x",
                "uninstall x",
                "install x#0",
                "own-full x",
                "activate x (restore)",
                "boots x",
            ],
        ),
    ];
    for (policy, inactive_kind, inactive_steps, active_kind, active_steps) in expected {
        let op = InstallOp {
            policy,
            activate: None,
            health_check: true,
        };
        let absent = install_outcome(&op, &x, 0, None);
        assert_eq!(outcome_steps(&absent), fresh, "{policy:?}");
        let outcome = install_outcome(&op, &x, 0, Some(&PluginStatus::Inactive));
        assert_eq!(outcome_kind(&outcome), inactive_kind, "{policy:?}");
        assert_eq!(outcome_steps(&outcome), inactive_steps, "{policy:?}");
        let outcome = install_outcome(&op, &x, 0, Some(&PluginStatus::Active));
        assert_eq!(outcome_kind(&outcome), active_kind, "{policy:?}");
        assert_eq!(outcome_steps(&outcome), active_steps, "{policy:?}");
    }
}

#[test]
fn install_activate_adds_an_activation_unless_the_plugin_stays_active() {
    let x = slug("x");
    let op = |policy| InstallOp {
        policy,
        activate: Some(Activation::default()),
        health_check: true,
    };
    let inactive = PluginStatus::Inactive;
    let active = PluginStatus::Active;
    assert_eq!(
        outcome_steps(&install_outcome(&op(IfInstalled::Fail), &x, 0, None)),
        ["install x#0", "own-full x", "activate x", "boots x"]
    );
    assert_eq!(
        outcome_steps(&install_outcome(
            &op(IfInstalled::Replace),
            &x,
            0,
            Some(&inactive)
        )),
        ["install --force x#0", "own-full x", "activate x", "boots x"]
    );
    // `--force` over an active plugin keeps it active: no activation hook.
    let outcome = install_outcome(&op(IfInstalled::Replace), &x, 0, Some(&active));
    assert_eq!(
        outcome_steps(&outcome),
        ["install --force x#0", "own-full x"]
    );
    let Outcome::Steps(steps) = outcome else {
        panic!("replace acts")
    };
    assert_eq!(steps[0].2, Verify::Installed(Some(ActivationScope::Site)));
    assert_eq!(
        outcome_steps(&install_outcome(
            &op(IfInstalled::Reinstall),
            &x,
            0,
            Some(&inactive)
        )),
        [
            "own-owner x",
            "uninstall x",
            "install x#0",
            "own-full x",
            "activate x",
            "boots x"
        ]
    );
}

#[test]
fn an_install_plan_orders_removals_before_installs_before_activations() {
    let zips = Zips::new();
    let sources = vec![
        PackageSource::zip(zips.package("a", "", &[])),
        PackageSource::zip(zips.package("b", "", &[])),
    ];
    let request = install_req(sources, IfInstalled::Reinstall, Some(Activation::default()));
    let plan = plan_on(request, site(&[("a/a.php", "active")]));
    assert_eq!(
        steps(&plan),
        [
            "deactivate a (reinstall)",
            "own-owner a",
            "uninstall a",
            "install a#0",
            "own-full a",
            "install b#1",
            "own-full b",
            "activate a (restore)",
            "boots a",
            "activate b",
            "boots b",
        ]
    );
    assert_eq!(item(&plan, "b").source, Some(1));
    assert_eq!(item(&plan, "b").now, Now::Absent);
}

#[test]
fn packages_the_site_cannot_run_are_blocked_whatever_the_policy() {
    let zips = Zips::new();
    let needy = zips.package(
        "needy",
        " * Requires PHP: 9.0\n * Requires at least: 7.0\n",
        &[],
    );
    let fine = zips.package(
        "fine",
        " * Requires PHP: 7.4\n * Requires at least: 6.9\n",
        &[],
    );
    let sources = vec![PackageSource::zip(needy.clone()), PackageSource::zip(fine)];
    let plan = plan_on(install_req(sources, IfInstalled::Fail, None), site(&[]));
    let unmet = BlockReason::RequirementsUnmet(vec![
        Requirement::Php {
            required: "'9.0'".into(),
            site: "'8.4.26'".into(),
        },
        Requirement::WordPress {
            required: "'7.0'".into(),
            site: "'6.9'".into(),
        },
    ]);
    assert_eq!(
        unmet.to_string(),
        "the package requires PHP '9.0' (the site runs '8.4.26') and WordPress '7.0' (the \
         site runs '6.9'), so WordPress would refuse it"
    );
    assert_eq!(unmet.code(), Code::RequirementsUnmet);
    assert_eq!(disposition(&plan, "needy"), &Disposition::Blocked(unmet));
    assert_eq!(disposition(&plan, "fine"), &Disposition::Act);
    // Only the runnable package has steps; nothing is a warning.
    assert!(
        steps(&plan).iter().all(|s| !s.contains("needy")),
        "{:?}",
        steps(&plan)
    );
    assert!(steps(&plan).iter().any(|s| s.contains("fine")));
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    // A reinstall or replace would lose the installed plugin (and a
    // reinstall its data) before WordPress refuses: blocked too, none of
    // its steps planned. An installed plugin that is skipped or refused
    // stays as it was.
    let installed = [("needy/needy.php", "active")];
    for policy in [IfInstalled::Reinstall, IfInstalled::Replace] {
        let request = install_req(vec![PackageSource::zip(needy.clone())], policy, None);
        let plan = plan_on(request, site(&installed));
        assert_eq!(
            blocked_code(&plan, "needy"),
            Some(Code::RequirementsUnmet),
            "{policy:?}"
        );
        assert!(plan.steps.is_empty(), "{policy:?}: {:?}", steps(&plan));
    }
    let request = install_req(
        vec![PackageSource::zip(needy.clone())],
        IfInstalled::Fail,
        None,
    );
    let plan = plan_on(request, site(&installed));
    assert_eq!(blocked_code(&plan, "needy"), Some(Code::AlreadyInstalled));
    let request = install_req(vec![PackageSource::zip(needy)], IfInstalled::Skip, None);
    let plan = plan_on(request, site(&installed));
    assert!(matches!(
        disposition(&plan, "needy"),
        Disposition::Skipped(_)
    ));
}

#[test]
fn a_requirement_exactly_met_is_not_blocked() {
    let zips = Zips::new();
    let exact = zips.package(
        "exact",
        " * Requires PHP: 8.4.26\n * Requires at least: 6.9\n",
        &[],
    );
    let plan = plan_on(
        install_req(vec![PackageSource::zip(exact)], IfInstalled::Fail, None),
        site(&[]),
    );
    assert_eq!(disposition(&plan, "exact"), &Disposition::Act);
}

#[test]
fn an_install_request_needs_sources_its_projects_declare() {
    let error = |sources| {
        plan(
            install_req(sources, IfInstalled::Fail, None),
            PlanOptions::default(),
            &hints(),
            &[],
        )
        .unwrap_err()
    };
    let empty = error(Vec::new());
    assert_eq!(empty.code(), Code::InvalidInput);
    assert!(
        empty
            .to_string()
            .contains("sources: give at least one package"),
        "{empty}"
    );
    let no_variant = |project: &str, slug_text: &str| PackageSource::Build {
        project: project.into(),
        slug: slug(slug_text),
        variant: None,
    };
    let cases = [
        (
            bwu("backwpup-pro", "free"),
            "'backwpup' has no variant 'free' installing to 'backwpup-pro'",
        ),
        (
            bwu("wp-rocket", "x"),
            "project 'backwpup' does not install 'wp-rocket'",
        ),
        (no_variant("nope", "nope"), "unknown apvm project 'nope'"),
        (
            no_variant(&"n".repeat(5_000), "nope"),
            "unknown apvm project 'nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn…'",
        ),
        (
            no_variant("backwpup", "backwpup-pro"),
            "needs a variant: one of pro-de, pro-en",
        ),
        (
            PackageSource::Build {
                project: "wp-rocket".into(),
                slug: slug("wp-rocket"),
                variant: Some("x".into()),
            },
            "has no variant 'x'",
        ),
    ];
    for (source, message) in cases {
        let err = error(vec![source]).to_string();
        assert!(err.contains(message), "{err}");
        assert!(err.contains("sources[0]: "), "{err}");
    }
    let ok = plan(
        install_req(vec![build("wp-rocket")], IfInstalled::Fail, None),
        PlanOptions::default(),
        &hints(),
        &[],
    );
    assert!(ok.is_ok());
}

// ---- plan §6.9: families and variants ----

/// A site with BackWPup free in `free` and pro in `pro` status (`None`:
/// absent), pro detected as `pro-de`.
fn family_site(free: Option<&str>, pro: Option<&str>) -> SiteInput {
    let mut rows = Vec::new();
    if let Some(status) = free {
        rows.push(("backwpup/backwpup.php", status));
    }
    if let Some(status) = pro {
        rows.push(("backwpup-pro/backwpup.php", status));
    }
    let mut input = site(&rows);
    if pro.is_some() {
        input
            .variants
            .insert(slug("backwpup-pro"), SiteVariant::Known("pro-de".into()));
    }
    input
}

#[test]
fn activating_pro_next_to_an_active_free_switches_free_off_first() {
    let plan = plan_on(
        activate_req(named(&["backwpup-pro"]), false),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup (switch)",
            "activate backwpup-pro",
            "boots backwpup-pro"
        ]
    );
    assert_eq!(plan.steps[0].phase, Phase::Deactivate);
    assert_eq!(plan.steps[0].item, 0, "the switch belongs to pro's item");
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::Switch {
            sibling: slug("backwpup"),
            reach: here()
        }]
    );
    let Now::Installed(now) = &item(&plan, "backwpup-pro").now else {
        panic!("installed")
    };
    assert_eq!(now.variant, Some(SiteVariant::Known("pro-de".into())));
}

#[test]
fn keep_siblings_keeps_both_active_with_a_note() {
    let plan = plan_on(
        activate_req(named(&["backwpup-pro"]), true),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(
        steps(&plan),
        ["activate backwpup-pro", "boots backwpup-pro"]
    );
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::SiblingStaysActive {
            sibling: slug("backwpup"),
            reach: here()
        }]
    );
}

#[test]
fn no_switch_without_an_active_sibling() {
    for free in [None, Some("inactive")] {
        let plan = plan_on(
            activate_req(named(&["backwpup-pro"]), false),
            family_site(free, Some("inactive")),
        );
        assert_eq!(
            steps(&plan),
            ["activate backwpup-pro", "boots backwpup-pro"]
        );
        assert!(item(&plan, "backwpup-pro").notes.is_empty());
    }
}

#[test]
fn siblings_are_activated_together_only_with_keep_siblings() {
    let input = family_site(Some("inactive"), Some("inactive"));
    let both = || named(&["backwpup-pro", "backwpup"]);
    let plan = plan_on(activate_req(both(), false), input.clone());
    let conflict = BlockReason::VariantConflict(VariantConflict::Siblings {
        slugs: slugs(&["backwpup-pro", "backwpup"]),
    });
    assert_eq!(
        *disposition(&plan, "backwpup"),
        Disposition::Blocked(conflict.clone())
    );
    assert_eq!(
        *disposition(&plan, "backwpup-pro"),
        Disposition::Blocked(conflict)
    );
    assert_eq!(blocked_code(&plan, "backwpup"), Some(Code::VariantConflict));
    assert!(plan.steps.is_empty());
    // Also through --project.
    let project = PluginSelection::Project("backwpup".into());
    let plan = plan_on(activate_req(project, false), input.clone());
    assert_eq!(blocked_code(&plan, "backwpup"), Some(Code::VariantConflict));
    // With --keep-siblings: activated in the given order.
    let plan = plan_on(activate_req(both(), true), input);
    assert_eq!(
        steps(&plan),
        [
            "activate backwpup-pro",
            "boots backwpup-pro",
            "activate backwpup",
            "boots backwpup"
        ]
    );
}

#[test]
fn installing_siblings_with_activate_follows_the_same_two_rules() {
    let free = bwu("backwpup", "free");
    let pro = bwu("backwpup-pro", "pro-en");
    let activation = |keep_siblings| {
        Some(Activation {
            network: false,
            keep_siblings,
        })
    };
    let both = || vec![free.clone(), pro.clone()];
    let plan = plan_on(
        install_req(both(), IfInstalled::Fail, activation(false)),
        site(&[]),
    );
    assert_eq!(blocked_code(&plan, "backwpup"), Some(Code::VariantConflict));
    assert_eq!(
        blocked_code(&plan, "backwpup-pro"),
        Some(Code::VariantConflict)
    );
    let plan = plan_on(
        install_req(both(), IfInstalled::Fail, activation(true)),
        site(&[]),
    );
    assert_eq!(
        steps(&plan),
        [
            "install backwpup#0",
            "own-full backwpup",
            "install backwpup-pro#1",
            "own-full backwpup-pro",
            "activate backwpup",
            "boots backwpup",
            "activate backwpup-pro",
            "boots backwpup-pro",
        ]
    );
    // Without --activate, both are simply installed side by side.
    let plan = plan_on(install_req(both(), IfInstalled::Fail, None), site(&[]));
    assert!(plan.items.iter().all(|i| i.disposition == Disposition::Act));
    // Pro next to an active free: switch by default, both with
    // --keep-siblings.
    let input = family_site(Some("active"), None);
    let plan = plan_on(
        install_req(vec![pro.clone()], IfInstalled::Fail, activation(false)),
        input.clone(),
    );
    // The switch runs right before the activation (plan §6.7): a failed
    // install leaves free active.
    assert_eq!(
        steps(&plan),
        [
            "install backwpup-pro#0",
            "own-full backwpup-pro",
            "deactivate backwpup (switch)",
            "activate backwpup-pro",
            "boots backwpup-pro",
        ]
    );
    let switch = &plan.steps[2];
    assert_eq!((switch.phase, switch.item), (Phase::Activate, 0));
    assert_eq!(switch.verify, Verify::Inactive);
    let plan = plan_on(
        install_req(vec![pro], IfInstalled::Fail, activation(true)),
        input,
    );
    assert_eq!(steps(&plan)[0], "install backwpup-pro#0");
}

#[test]
fn a_reinstall_or_reset_restores_an_activation_without_switching() {
    let input = family_site(Some("active"), Some("active"));
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-en")],
        IfInstalled::Reinstall,
        Some(Activation::default()),
    );
    let plan = plan_on(request, input.clone());
    assert!(
        !steps(&plan).iter().any(|s| s.contains("(switch)")),
        "{:?}",
        steps(&plan)
    );
    assert!(
        item(&plan, "backwpup-pro")
            .notes
            .contains(&PlanNote::SiblingStaysActive {
                sibling: slug("backwpup"),
                reach: here()
            })
    );
    let plan = plan_on(reset_req(named(&["backwpup-pro"]), true), input);
    assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
}

#[test]
fn two_variants_of_one_slug_conflict_on_every_site() {
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-de"), bwu("backwpup-pro", "pro-en")],
        IfInstalled::Replace,
        None,
    );
    let batch = plan(
        request,
        PlanOptions::default(),
        &hints(),
        &[site(&[]), site(&[])],
    )
    .unwrap();
    let conflict = Disposition::Blocked(BlockReason::VariantConflict(VariantConflict::SameSlug {
        variants: vec!["pro-de".into(), "pro-en".into()],
        packages: vec!["backwpup pro-de".into(), "backwpup pro-en".into()],
    }));
    for plan in batch.sites() {
        assert_eq!(plan.items.len(), 2);
        assert!(plan.items.iter().all(|i| i.disposition == conflict));
        assert!(plan.steps.is_empty());
    }
}

#[test]
fn the_same_package_twice_is_installed_once_with_a_warning() {
    let zips = Zips::new();
    let package = zips.package("a", "", &[]);
    let request = install_req(
        vec![
            PackageSource::zip(package.clone()),
            PackageSource::zip(package.clone()),
            PackageSource::zip(package),
        ],
        IfInstalled::Fail,
        None,
    );
    let batch = plan(request, PlanOptions::default(), &hints(), &[site(&[])]).unwrap();
    assert_eq!(batch.sources().len(), 1);
    // One warning for the three copies, not one per dropped copy.
    assert_eq!(
        batch.warnings(),
        [PlanWarning::DuplicateSource {
            slug: slug("a"),
            copies: 3
        }]
    );
    assert_eq!(steps(&batch.sites()[0]), ["install a#0", "own-full a"]);
}

#[test]
fn an_install_asks_for_the_variants_of_installed_plugins_with_variants_once() {
    let zips = Zips::new();
    let en = PackageSource::zip(zips.pro("pro-en", "5.7.7"));
    let mut input = family_site(None, Some("active"));
    input.variants.clear();
    // Unread: the plan asks, and names no variant meanwhile.
    let plan = plan_on(
        install_req(vec![en.clone()], IfInstalled::Replace, None),
        input.clone(),
    );
    assert_eq!(plan.pending_reads.variants, [slug("backwpup-pro")]);
    assert!(!plan.pending_reads.is_empty());
    assert!(item(&plan, "backwpup-pro").notes.is_empty());
    // Read: nothing more to read, and the note appears.
    input
        .variants
        .insert(slug("backwpup-pro"), SiteVariant::Known("pro-de".into()));
    let plan = plan_on(
        install_req(vec![en.clone()], IfInstalled::Replace, None),
        input.clone(),
    );
    assert!(plan.pending_reads.is_empty(), "{:?}", plan.pending_reads);
    assert_eq!(item(&plan, "backwpup-pro").notes.len(), 1);
    // Not installed, or another operation: never asked.
    let plan = plan_on(
        install_req(vec![en], IfInstalled::Replace, None),
        family_site(None, None),
    );
    assert!(plan.pending_reads.variants.is_empty());
    input.variants.clear();
    let plan = plan_on(activate_req(named(&["backwpup-pro"]), false), input);
    assert!(plan.pending_reads.variants.is_empty());
}

#[test]
fn replacing_a_variant_is_noted_and_follows_if_installed() {
    let input = family_site(None, Some("active"));
    let zips = Zips::new();
    let en = PackageSource::zip(zips.pro("pro-en", "5.7.7"));
    let plan = plan_on(
        install_req(vec![en.clone()], IfInstalled::Fail, None),
        input.clone(),
    );
    assert_eq!(
        blocked_code(&plan, "backwpup-pro"),
        Some(Code::AlreadyInstalled)
    );
    let note = PlanNote::VariantReplaced {
        from: SiteVariant::Known("pro-de".into()),
        from_version: Some("1.0".into()),
        to: "pro-en".into(),
        to_version: Some("5.7.7".into()),
    };
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        std::slice::from_ref(&note)
    );
    let plan = plan_on(
        install_req(vec![en], IfInstalled::Replace, None),
        input.clone(),
    );
    assert_eq!(
        steps(&plan),
        ["install --force backwpup-pro#0", "own-full backwpup-pro"]
    );
    assert_eq!(item(&plan, "backwpup-pro").notes, [note]);
    // The same variant again: no note.
    let de = PackageSource::zip(zips.pro("pro-de", "5.7.7"));
    let plan = plan_on(install_req(vec![de], IfInstalled::Replace, None), input);
    assert!(item(&plan, "backwpup-pro").notes.is_empty());
}

#[test]
fn removing_pro_next_to_an_active_free_is_allowed_and_keeps_shared_data() {
    for request in [
        uninstall_req(named(&["backwpup-pro"])),
        reset_req(named(&["backwpup-pro"]), false),
    ] {
        let plan = plan_on(request.clone(), family_site(Some("active"), Some("active")));
        assert_eq!(*disposition(&plan, "backwpup-pro"), Disposition::Act);
        assert!(
            !steps(&plan).contains(&"deactivate backwpup".to_string()),
            "free is not touched"
        );
        assert_eq!(
            item(&plan, "backwpup-pro").notes,
            [PlanNote::SharedDataKept {
                sibling: slug("backwpup")
            }]
        );
        let plan = plan_on(request, family_site(Some("inactive"), Some("active")));
        assert_eq!(
            item(&plan, "backwpup-pro").notes,
            [PlanNote::SharedDataRemoved {
                sibling: slug("backwpup")
            }]
        );
    }
}

#[test]
fn deactivate_and_delete_never_touch_or_depend_on_siblings() {
    let input = family_site(Some("active"), Some("active"));
    let plan = plan_on(deactivate_req(named(&["backwpup-pro"])), input.clone());
    assert_eq!(steps(&plan), ["deactivate backwpup-pro"]);
    assert!(item(&plan, "backwpup-pro").notes.is_empty());
    let plan = plan_on(
        OperationRequest::Delete {
            plugins: named(&["backwpup-pro"]),
        },
        input,
    );
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup-pro",
            "own-owner backwpup-pro",
            "delete backwpup-pro"
        ]
    );
    assert!(item(&plan, "backwpup-pro").notes.is_empty());
    assert!(plan.steps.iter().all(|s| s.guards.is_empty()));
}

#[test]
fn deleting_both_siblings_never_guards_one_by_the_other() {
    // `wp plugin delete` runs no uninstall routine, so a failed pass-1
    // deactivation of one sibling changes nothing for the other's delete.
    let plan = plan_on(
        OperationRequest::Delete {
            plugins: named(&["backwpup", "backwpup-pro"]),
        },
        family_site(Some("active"), Some("active")),
    );
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup",
            "deactivate backwpup-pro",
            "own-owner backwpup",
            "delete backwpup",
            "own-owner backwpup-pro",
            "delete backwpup-pro"
        ]
    );
    assert!(plan.steps.iter().all(|s| s.guards.is_empty()));
    // Uninstalling both stays guarded: each uninstall routine depends on
    // whether the sibling is loaded.
    let plan = plan_on(
        uninstall_req(named(&["backwpup", "backwpup-pro"])),
        family_site(Some("active"), Some("active")),
    );
    assert!(
        plan.steps
            .iter()
            .filter(|s| s.phase == Phase::Remove)
            .all(|s| !s.guards.is_empty())
    );
}

#[test]
fn uninstalling_both_deactivates_every_active_target_first() {
    let plan = plan_on(
        uninstall_req(PluginSelection::Project("backwpup".into())),
        family_site(Some("inactive"), Some("active")),
    );
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup-pro",
            "own-owner backwpup",
            "uninstall backwpup",
            "own-owner backwpup-pro",
            "uninstall backwpup-pro",
        ]
    );
    // Free's pass 2 waits for pro's pass 1 (the plan assumed pro inactive
    // for free's cleanup); pro's own steps stop on its own failure.
    let guards: Vec<Vec<usize>> = plan.steps.iter().map(|s| s.guards.clone()).collect();
    assert_eq!(guards, [vec![], vec![0], vec![0], vec![], vec![]]);
    assert_eq!(
        item(&plan, "backwpup").notes,
        [PlanNote::SharedDataRemoved {
            sibling: slug("backwpup-pro")
        }]
    );
}

#[test]
fn a_family_guard_never_reaches_unrelated_items() {
    let input = site(&[
        ("backwpup/backwpup.php", "active"),
        ("backwpup-pro/backwpup.php", "active"),
        ("akismet/akismet.php", "active"),
    ]);
    let plan = plan_on(
        uninstall_req(named(&["backwpup", "akismet", "backwpup-pro"])),
        input,
    );
    let pass1: Vec<String> = plan
        .steps
        .iter()
        .take(3)
        .map(|s| render_action(&s.action))
        .collect();
    assert_eq!(
        pass1,
        [
            "deactivate backwpup",
            "deactivate akismet",
            "deactivate backwpup-pro"
        ]
    );
    for step in plan.steps.iter().filter(|s| s.phase == Phase::Remove) {
        let expected: Vec<usize> = match step.action.slug().as_str() {
            "backwpup" => vec![2],
            "backwpup-pro" => vec![0],
            _ => vec![],
        };
        assert_eq!(step.guards, expected, "{}", render_action(&step.action));
    }
}

// ---- ordering ----

#[test]
fn all_deactivations_precede_any_removal() {
    let input = site(&[
        ("a/a.php", "active"),
        ("b/b.php", "inactive"),
        ("c/c.php", "active"),
    ]);
    let plan = plan_on(uninstall_req(named(&["a", "b", "c"])), input);
    assert_eq!(
        steps(&plan),
        [
            "deactivate a",
            "deactivate c",
            "own-owner a",
            "uninstall a",
            "own-owner b",
            "uninstall b",
            "own-owner c",
            "uninstall c",
        ]
    );
}

#[test]
fn activations_follow_requires_plugins_and_a_cycle_blocks() {
    let mut input = site(&[
        ("child/child.php", "inactive"),
        ("parent/parent.php", "inactive"),
        ("solo/solo.php", "inactive"),
    ]);
    input.requires.insert(slug("child"), slugs(&["parent"]));
    let all = || named(&["child", "parent", "solo"]);
    let plan = plan_on(activate_req(all(), false), input.clone());
    assert_eq!(
        steps(&plan),
        [
            "activate parent",
            "boots parent",
            "activate child",
            "boots child",
            "activate solo",
            "boots solo"
        ]
    );
    // child's requirement was read; parent's and solo's were not.
    assert_eq!(plan.pending_reads.requires, slugs(&["parent", "solo"]));
    input.requires.insert(slug("parent"), slugs(&["child"]));
    let plan = plan_on(activate_req(all(), false), input);
    let cycle = BlockReason::DependencyCycle {
        members: slugs(&["child", "parent"]),
    };
    assert_eq!(
        *disposition(&plan, "child"),
        Disposition::Blocked(cycle.clone())
    );
    assert_eq!(*disposition(&plan, "parent"), Disposition::Blocked(cycle));
    assert_eq!(blocked_code(&plan, "parent"), Some(Code::DependencyCycle));
    assert_eq!(steps(&plan), ["activate solo", "boots solo"]);
}

#[test]
fn deactivations_run_dependents_first() {
    let mut input = site(&[
        ("parent/parent.php", "active"),
        ("child/child.php", "active"),
    ]);
    input.requires.insert(slug("child"), slugs(&["parent"]));
    let both = || named(&["parent", "child"]);
    let plan = plan_on(deactivate_req(both()), input.clone());
    assert_eq!(steps(&plan), ["deactivate child", "deactivate parent"]);
    input.requires.insert(slug("parent"), slugs(&["child"]));
    let plan = plan_on(deactivate_req(both()), input);
    assert_eq!(steps(&plan), ["deactivate parent", "deactivate child"]);
    assert_eq!(
        plan.warnings,
        [PlanWarning::DeactivationCycle {
            members: slugs(&["parent", "child"])
        }]
    );
}

#[test]
fn a_missing_dependency_is_a_warning() {
    let mut input = site(&[
        ("child/child.php", "inactive"),
        ("other/other.php", "inactive"),
        ("hello.php", "active"),
    ]);
    input
        .requires
        .insert(slug("child"), slugs(&["parent", "hello-dolly"]));
    input.requires.insert(slug("other"), slugs(&["child"]));
    let plan = plan_on(activate_req(named(&["child", "other"]), false), input);
    // hello.php is active (as `hello-dolly`); child is activated in this
    // batch; parent is nowhere.
    assert_eq!(
        plan.warnings,
        [PlanWarning::MissingDependency {
            plugin: slug("child"),
            dependency: slug("parent")
        }]
    );
}

// ---- selection ----

#[test]
fn slugs_are_deduplicated_in_order() {
    let input = site(&[("a/a.php", "active"), ("b/b.php", "active")]);
    let plan = plan_on(deactivate_req(named(&["b", "a", "b"])), input);
    assert_eq!(item_slugs(&plan), ["b", "a"]);
}

#[test]
fn all_selects_every_nameable_regular_plugin_except_the_excluded() {
    let input = site(&[
        ("a/a.php", "active"),
        ("mu.php", "must-use"),
        ("advanced-cache.php", "dropin"),
        ("b/b.php", "inactive"),
        ("odd/odd.php", "paused"),
        ("two/x.php", "inactive"),
        ("two/y.php", "inactive"),
        ("c/c.php", "active"),
    ]);
    let request = deactivate_req(PluginSelection::All {
        exclude: slugs(&["c", "zzz"]),
    });
    let plan = plan_on(request, input);
    assert_eq!(item_slugs(&plan), ["a", "b"]);
    assert_eq!(
        plan.warnings,
        [
            PlanWarning::UnknownStatus {
                file: "'odd/odd.php'".into(),
                status: "paused".into()
            },
            PlanWarning::Unmanageable {
                file: "'two/x.php'".into()
            },
            PlanWarning::Unmanageable {
                file: "'two/y.php'".into()
            },
            PlanWarning::ExcludedNotSelected { slug: slug("zzz") },
        ]
    );
    assert_eq!(steps(&plan), ["deactivate a"]);
}

#[test]
fn excluding_a_plugin_all_cannot_select_is_not_called_not_installed() {
    let input = site(&[
        ("a/a.php", "active"),
        ("odd/odd.php", "paused"),
        ("two/x.php", "inactive"),
        ("two/y.php", "inactive"),
    ]);
    let request = deactivate_req(PluginSelection::All {
        exclude: slugs(&["odd", "two", "zzz"]),
    });
    let plan = plan_on(request, input);
    assert_eq!(item_slugs(&plan), ["a"]);
    let excluded: Vec<&PlanWarning> = plan
        .warnings
        .iter()
        .filter(|w| matches!(w, PlanWarning::ExcludedNotSelected { .. }))
        .collect();
    assert_eq!(
        excluded,
        [&PlanWarning::ExcludedNotSelected { slug: slug("zzz") }]
    );
}

#[test]
fn all_reports_rows_wp_cli_could_not_name() {
    let stdout = br#"[{"name":null,"status":"active","version":"1","file":null,"title":"T"}]"#;
    let list = parse::plugin_list(&CommandOutput::new(0, stdout, b""))
        .unwrap()
        .value;
    let input = SiteInput::new("s", facts(), list);
    let request = uninstall_req(PluginSelection::All {
        exclude: Vec::new(),
    });
    let plan = plan_on(request, input);
    assert_eq!(
        plan.warnings,
        [
            PlanWarning::UnreadableRows { count: 1 },
            PlanWarning::NothingSelected
        ]
    );
}

#[test]
fn project_selects_every_installed_member() {
    let request = || uninstall_req(PluginSelection::Project("backwpup".into()));
    let plan = plan_on(request(), family_site(None, Some("inactive")));
    assert_eq!(item_slugs(&plan), ["backwpup-pro"]);
    let plan = plan_on(request(), family_site(None, None));
    assert!(plan.items.is_empty());
    assert_eq!(plan.warnings, [PlanWarning::NothingSelected]);
}

#[test]
fn selections_no_site_can_satisfy_are_refused() {
    let error = |plugins| {
        plan(
            uninstall_req(plugins),
            PlanOptions::default(),
            &hints(),
            &[],
        )
        .unwrap_err()
        .to_string()
    };
    assert!(
        error(PluginSelection::Slugs(Vec::new())).contains("plugins: select at least one plugin")
    );
    assert!(
        error(PluginSelection::Project("nope".into()))
            .contains("project: unknown apvm project 'nope'")
    );
}

#[test]
fn each_site_gets_its_own_plan() {
    let sites = [
        site(&[("a/a.php", "active")]),
        site(&[]),
        SiteInput::new("t", facts(), list(&[("a/a.php", "inactive")])),
    ];
    let batch = plan(
        uninstall_req(named(&["a"])),
        PlanOptions::default(),
        &hints(),
        &sites,
    )
    .unwrap();
    assert_eq!(batch.kind(), OperationKind::Uninstall);
    let plans = batch.sites();
    assert_eq!(plans.len(), 3);
    assert_eq!(plans[0].steps.len(), 3);
    assert_eq!(
        *disposition(&plans[1], "a"),
        Disposition::Skipped(SkipReason::NotInstalled)
    );
    assert_eq!(plans[2].site, "t");
    assert_eq!(steps(&plans[2]), ["own-owner a", "uninstall a"]);
    assert_eq!(plans[2].steps_of(0).count(), 2);
}

#[test]
fn dropping_a_site_whose_read_failed_leaves_the_other_plans_unchanged() {
    // Both sites ask for `a`'s `Requires Plugins`; "y" gets it, "x" fails
    // it, so the caller drops "x" and plans the rest again (PendingReads).
    let failing = SiteInput::new("x", facts(), list(&[("a/a.php", "inactive")]));
    let mut other = SiteInput::new("y", facts(), list(&[("a/a.php", "inactive")]));
    other.requires.insert(slug("a"), Vec::new());
    let request = || activate_req(named(&["a"]), false);
    let all = plan(
        request(),
        PlanOptions::default(),
        &hints(),
        &[failing, other.clone()],
    )
    .unwrap();
    assert_eq!(all.sites()[0].pending_reads.requires, [slug("a")]);
    assert!(!all.is_complete(), "x waits for its read");
    let rest = plan(request(), PlanOptions::default(), &hints(), &[other]).unwrap();
    assert_eq!(rest.sites(), &all.sites()[1..]);
    assert!(rest.is_complete());
}

// ---- typestate and bind ----

#[test]
fn a_plan_of_zips_binds_without_packages() {
    let zips = Zips::new();
    let request = install_req(
        vec![PackageSource::zip(zips.package("a", "", &[]))],
        IfInstalled::Fail,
        None,
    );
    let batch = plan(request, PlanOptions::default(), &hints(), &[site(&[])]).unwrap();
    assert_eq!(batch.pending().count(), 0);
    let bound = batch.bind(Vec::new()).unwrap();
    assert_eq!(bound.package(0).map(PluginPackage::slug), Some("a"));
    assert!(bound.package(1).is_none());
}

#[test]
fn a_build_source_binds_only_to_its_declared_slug_and_variant() {
    let zips = Zips::new();
    let unbound = || {
        let request = install_req(vec![bwu("backwpup-pro", "pro-en")], IfInstalled::Fail, None);
        plan(request, PlanOptions::default(), &hints(), &[site(&[])]).unwrap()
    };
    let pending: Vec<String> = unbound().pending().map(|s| s.slug().to_string()).collect();
    assert_eq!(pending, ["backwpup-pro"]);
    let bound = unbound().bind(vec![zips.pro("pro-en", "5.7.7")]).unwrap();
    assert_eq!(
        bound
            .package(0)
            .and_then(|p| p.headers().version.as_deref()),
        Some("5.7.7")
    );
    assert!(!bound.sources()[0].is_pending());
    assert_eq!(
        steps(&bound.sites()[0]),
        ["install backwpup-pro#0", "own-full backwpup-pro"]
    );
    let wrong_variant = unbound()
        .bind(vec![zips.pro("pro-de", "5.7.7")])
        .unwrap_err();
    assert_eq!(wrong_variant.code(), Code::InvalidInput);
    assert!(
        wrong_variant
            .to_string()
            .contains("packages[0]: is variant 'pro-de', not the declared 'pro-en'"),
        "{wrong_variant}"
    );
    let wrong_slug = unbound()
        .bind(vec![zips.package("other", "", &[])])
        .unwrap_err()
        .to_string();
    assert!(
        wrong_slug.contains("packages[0]: 'other' matches no source waiting for a build"),
        "{wrong_slug}"
    );
    assert!(
        wrong_slug.contains("sources[0]: no built package for 'backwpup-pro'"),
        "{wrong_slug}"
    );
    let missing = unbound().bind(Vec::new()).unwrap_err().to_string();
    assert!(
        missing.contains("no built package for 'backwpup-pro'"),
        "{missing}"
    );
    let extra = unbound()
        .bind(vec![zips.pro("pro-en", "1"), zips.pro("pro-en", "2")])
        .unwrap_err()
        .to_string();
    assert!(
        extra.contains("packages[1]: 'backwpup-pro' matches no source"),
        "{extra}"
    );
}

#[test]
fn binding_orders_activations_and_blocks_by_the_built_headers() {
    let zips = Zips::new();
    let request = install_req(
        vec![build("child"), build("parent")],
        IfInstalled::Fail,
        Some(Activation::default()),
    );
    let unbound = plan(request, PlanOptions::default(), &hints(), &[site(&[])]).unwrap();
    let activations = |plan: &SitePlan| -> Vec<String> {
        steps(plan)
            .into_iter()
            .filter(|s| s.starts_with("activate"))
            .collect()
    };
    // Unbuilt: source order, no requirement known.
    assert_eq!(
        activations(&unbound.sites()[0]),
        ["activate child", "activate parent"]
    );
    let child = zips.package("child", " * Requires Plugins: parent\n", &[]);
    let parent = zips.package("parent", "", &[]);
    let bound = unbound.clone().bind(vec![parent.clone(), child]).unwrap();
    assert_eq!(
        activations(&bound.sites()[0]),
        ["activate parent", "activate child"]
    );
    assert!(bound.sites()[0].warnings.is_empty());
    // A build the site cannot run is blocked at bind, its steps dropped;
    // the other item still acts.
    let needy = zips.package(
        "child",
        " * Requires Plugins: parent\n * Requires PHP: 99\n",
        &[],
    );
    let bound = unbound.bind(vec![parent, needy]).unwrap();
    let site = &bound.sites()[0];
    assert_eq!(
        disposition(site, "child"),
        &Disposition::Blocked(BlockReason::RequirementsUnmet(vec![Requirement::Php {
            required: "'99'".into(),
            site: "'8.4.26'".into(),
        }]))
    );
    assert_eq!(disposition(site, "parent"), &Disposition::Act);
    assert!(
        steps(site).iter().all(|s| !s.contains("child")),
        "{:?}",
        steps(site)
    );
    assert!(site.warnings.is_empty(), "{:?}", site.warnings);
}

#[test]
fn shared_data_notes_follow_the_steps_left_after_a_cycle() {
    // Free and x require each other: their items are blocked, so free's
    // pass-1 deactivation never runs and pro's reset sees free active.
    let mut input = site(&[
        ("backwpup/backwpup.php", "active"),
        ("backwpup-pro/backwpup.php", "active"),
        ("x/x.php", "active"),
    ]);
    input.requires.insert(slug("backwpup"), slugs(&["x"]));
    input.requires.insert(slug("x"), slugs(&["backwpup"]));
    input.requires.insert(slug("backwpup-pro"), Vec::new());
    let request = OperationRequest::Reset {
        plugins: named(&["backwpup", "x", "backwpup-pro"]),
        reactivate: true,
        keep_siblings: true,
    };
    let plan = plan_on(request, input);
    assert_eq!(blocked_code(&plan, "backwpup"), Some(Code::DependencyCycle));
    assert!(!steps(&plan).contains(&"deactivate backwpup".to_string()));
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [
            PlanNote::SiblingStaysActive {
                sibling: slug("backwpup"),
                reach: here()
            },
            PlanNote::SharedDataKept {
                sibling: slug("backwpup")
            }
        ]
    );
}

#[test]
fn an_item_blocked_by_a_cycle_keeps_no_action_notes() {
    // Same site as above: free's item is blocked by the cycle, so the
    // sibling and shared-data notes its reset would have earned go with
    // its steps, while pro (which still acts) keeps its own.
    let mut input = site(&[
        ("backwpup/backwpup.php", "active"),
        ("backwpup-pro/backwpup.php", "active"),
        ("x/x.php", "active"),
    ]);
    input.requires.insert(slug("backwpup"), slugs(&["x"]));
    input.requires.insert(slug("x"), slugs(&["backwpup"]));
    input.requires.insert(slug("backwpup-pro"), Vec::new());
    let request = OperationRequest::Reset {
        plugins: named(&["backwpup", "x", "backwpup-pro"]),
        reactivate: true,
        keep_siblings: true,
    };
    let plan = plan_on(request, input);
    assert_eq!(blocked_code(&plan, "backwpup"), Some(Code::DependencyCycle));
    assert_eq!(blocked_code(&plan, "x"), Some(Code::DependencyCycle));
    assert_eq!(item(&plan, "backwpup").notes, []);
    assert_eq!(item(&plan, "x").notes, []);
    assert_eq!(disposition(&plan, "backwpup-pro"), &Disposition::Act);
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [
            PlanNote::SiblingStaysActive {
                sibling: slug("backwpup"),
                reach: here()
            },
            PlanNote::SharedDataKept {
                sibling: slug("backwpup")
            }
        ]
    );
}

#[test]
fn blocking_drops_only_the_notes_that_describe_steps() {
    let replaced = PlanNote::VariantReplaced {
        from: SiteVariant::Known("pro-de".into()),
        from_version: Some("5.7.6".into()),
        to: "pro-en".into(),
        to_version: None,
    };
    let mut notes = vec![
        PlanNote::Switch {
            sibling: slug("a"),
            reach: here(),
        },
        replaced.clone(),
        PlanNote::SiblingStaysActive {
            sibling: slug("a"),
            reach: here(),
        },
        PlanNote::SharedDataKept { sibling: slug("b") },
        PlanNote::SharedDataRemoved { sibling: slug("c") },
        PlanNote::SharedDataUnknown {
            sibling: slug("d"),
            why: Undetermined::Ambiguous,
        },
    ];
    drop_step_notes(&mut notes);
    assert_eq!(notes, std::slice::from_ref(&replaced));
    let mut draft = new_item(slug("pro"), None, Now::Absent);
    draft.item.notes = vec![
        PlanNote::SiblingStaysActive {
            sibling: slug("a"),
            reach: here(),
        },
        replaced.clone(),
    ];
    draft.block(BlockReason::AlreadyInstalled);
    assert_eq!(draft.item.notes, [replaced]);
    assert!(draft.steps.is_empty());
}

#[test]
fn shared_data_notes_are_settled_by_the_pass_one_steps() {
    let note_item = |notes: Vec<PlanNote>| PlanItem {
        slug: slug("pro"),
        source: None,
        now: Now::Absent,
        disposition: Disposition::Act,
        notes,
    };
    let kept = |s: &str| PlanNote::SharedDataKept { sibling: slug(s) };
    let removed = |s: &str| PlanNote::SharedDataRemoved { sibling: slug(s) };
    let unknown = PlanNote::SharedDataUnknown {
        sibling: slug("u"),
        why: Undetermined::Ambiguous,
    };
    let mut items = vec![note_item(vec![
        removed("a"),
        kept("b"),
        kept("c"),
        unknown.clone(),
        PlanNote::Switch {
            sibling: slug("a"),
            reach: here(),
        },
    ])];
    // a, b active; b deactivated in pass 1; c inactive.
    let step = Step::new(
        0,
        Phase::Deactivate,
        Action::Deactivate {
            slug: slug("b"),
            scope: ActivationScope::Site,
            mode: DeactivateMode::Load,
            cause: Cause::Requested,
        },
        Verify::Inactive,
    );
    let active = BTreeSet::from([slug("a"), slug("b")]);
    settle_shared_data_notes(&mut items, &[step], &active);
    assert_eq!(
        items[0].notes,
        [
            kept("a"),
            removed("b"),
            removed("c"),
            unknown,
            PlanNote::Switch {
                sibling: slug("a"),
                reach: here()
            }
        ]
    );
}

#[test]
fn a_cycle_found_at_bind_blocks_its_plugins() {
    let zips = Zips::new();
    let request = install_req(
        vec![build("child"), build("parent")],
        IfInstalled::Fail,
        Some(Activation::default()),
    );
    let unbound = plan(request, PlanOptions::default(), &hints(), &[site(&[])]).unwrap();
    let child = zips.package("child", " * Requires Plugins: parent\n", &[]);
    let parent = zips.package("parent", " * Requires Plugins: child\n", &[]);
    let bound = unbound.bind(vec![child, parent]).unwrap();
    let plan = &bound.sites()[0];
    assert_eq!(blocked_code(plan, "child"), Some(Code::DependencyCycle));
    assert_eq!(blocked_code(plan, "parent"), Some(Code::DependencyCycle));
    assert!(plan.steps.is_empty());
}

#[test]
fn block_reasons_have_codes_and_messages() {
    let cases: [(BlockReason, Code, &str); 10] = [
        (
            BlockReason::NotInstalled,
            Code::NotInstalled,
            "not installed",
        ),
        (
            BlockReason::AlreadyInstalled,
            Code::AlreadyInstalled,
            "already installed",
        ),
        (
            BlockReason::Unmanaged(PluginStatus::MustUse),
            Code::UnmanagedPlugin,
            "a must-use plugin, which apvm never changes",
        ),
        (
            BlockReason::Undetermined(Undetermined::UnknownStatus("x'y".into())),
            Code::Undetermined,
            "undetermined: unknown status 'x\\'y'",
        ),
        (
            BlockReason::Undetermined(Undetermined::Sibling {
                sibling: slug("backwpup"),
                why: Box::new(Undetermined::Shadowed),
            }),
            Code::Undetermined,
            "undetermined: cannot tell whether sibling 'backwpup' is active to switch it off \
             (a must-use plugin or drop-in may hide it)",
        ),
        (
            BlockReason::VariantConflict(VariantConflict::SameSlug {
                variants: vec!["pro-de".into(), "pro-en".into()],
                packages: vec!["backwpup pro-de".into(), "backwpup pro-en".into()],
            }),
            Code::VariantConflict,
            "several sources install this slug (variants pro-de, pro-en)",
        ),
        (
            // Variants do not tell them apart: the files and versions do.
            BlockReason::VariantConflict(VariantConflict::SameSlug {
                variants: vec!["?".into(), "?".into()],
                packages: vec!["'a-1.zip' 1.0".into(), "'a-2.zip' 2.0".into()],
            }),
            Code::VariantConflict,
            "several sources install this slug: 'a-1.zip' 1.0, 'a-2.zip' 2.0",
        ),
        (
            BlockReason::FileModsDisallowed,
            Code::FileModsDisallowed,
            "the site sets DISALLOW_FILE_MODS",
        ),
        (
            BlockReason::NetworkOnSingleSite,
            Code::InvalidInput,
            "network activation needs a multisite",
        ),
        (
            BlockReason::DependencyCycle {
                members: slugs(&["a", "b"]),
            },
            Code::DependencyCycle,
            "no activation order: dependency cycle among a, b",
        ),
    ];
    for (reason, code, message) in cases {
        assert_eq!(reason.code(), code);
        assert_eq!(reason.to_string(), message);
    }
}

// ---- switches, sibling conflicts and pending reads (audit of P6.1) ----

/// `activate` of every regular plugin.
fn activate_all() -> OperationRequest {
    activate_req(
        PluginSelection::All {
            exclude: Vec::new(),
        },
        false,
    )
}

/// `--activate` with these flags.
fn activation(network: bool, keep_siblings: bool) -> Option<Activation> {
    Some(Activation {
        network,
        keep_siblings,
    })
}

#[test]
fn reset_activate_of_an_inactive_plugin_switches_an_active_sibling() {
    let plan = plan_on(
        reset_req(named(&["backwpup-pro"]), true),
        family_site(Some("active"), Some("inactive")),
    );
    // The switch runs right before the activation, after the reset: free
    // is still active while pro's uninstall routine runs, so the shared
    // data is kept exactly as a plain `reset` keeps it, and a failed reset
    // leaves free active.
    assert_eq!(
        steps(&plan),
        [
            "reset backwpup-pro",
            "deactivate backwpup (switch)",
            "activate backwpup-pro",
            "boots backwpup-pro"
        ]
    );
    assert_eq!(plan.steps[1].phase, Phase::Activate, "not in pass 1");
    assert!(plan.steps.iter().all(|s| s.guards.is_empty()));
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [
            PlanNote::Switch {
                sibling: slug("backwpup"),
                reach: here()
            },
            PlanNote::SharedDataKept {
                sibling: slug("backwpup")
            }
        ]
    );
    // The same notes as a plain reset's, plus the switch.
    let plain = plan_on(
        reset_req(named(&["backwpup-pro"]), false),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(
        item(&plain, "backwpup-pro").notes,
        [PlanNote::SharedDataKept {
            sibling: slug("backwpup")
        }]
    );
}

#[test]
fn only_an_activation_that_is_its_items_first_step_switches_in_pass_one() {
    // `activate`: the activation is the item's first step, so the switch
    // is pass 1 (ordered with every other deactivation).
    let plan = plan_on(
        activate_req(named(&["backwpup-pro"]), false),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(plan.steps[0].phase, Phase::Deactivate);
    // Every other item with an activation switches right before it.
    let fresh = install_req(
        vec![bwu("backwpup-pro", "pro-en")],
        IfInstalled::Fail,
        activation(false, false),
    );
    let reinstall = install_req(
        vec![bwu("backwpup-pro", "pro-en")],
        IfInstalled::Reinstall,
        activation(false, false),
    );
    let cases = [
        (fresh, family_site(Some("active"), None)),
        (reinstall, family_site(Some("active"), Some("inactive"))),
        (
            reset_req(named(&["backwpup-pro"]), true),
            family_site(Some("active"), Some("inactive")),
        ),
    ];
    for (request, input) in cases {
        let plan = plan_on(request, input);
        let rendered = steps(&plan);
        let at = rendered
            .iter()
            .position(|s| s == "deactivate backwpup (switch)")
            .expect("a switch");
        assert!(at > 0, "{rendered:?}");
        assert_eq!(rendered[at + 1], "activate backwpup-pro", "{rendered:?}");
        assert_eq!(plan.steps[at].phase, Phase::Activate, "{rendered:?}");
    }
}

#[test]
fn reset_activate_of_siblings_with_keep_siblings_activates_both() {
    let request = OperationRequest::Reset {
        plugins: PluginSelection::Project("backwpup".into()),
        reactivate: true,
        keep_siblings: true,
    };
    for (free, pro) in [("inactive", "inactive"), ("active", "inactive")] {
        let plan = plan_on(request.clone(), family_site(Some(free), Some(pro)));
        assert!(
            plan.items.iter().all(|i| i.disposition == Disposition::Act),
            "{free}/{pro}"
        );
        assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
        let activated: Vec<String> = steps(&plan)
            .into_iter()
            .filter(|s| s.starts_with("activate"))
            .collect();
        assert_eq!(activated.len(), 2, "{free}/{pro}: {activated:?}");
    }
    // A lone reset --activate next to an active sibling keeps it, noted.
    let request = OperationRequest::Reset {
        plugins: named(&["backwpup-pro"]),
        reactivate: true,
        keep_siblings: true,
    };
    let plan = plan_on(request, family_site(Some("active"), Some("inactive")));
    assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
    assert!(
        item(&plan, "backwpup-pro")
            .notes
            .contains(&PlanNote::SiblingStaysActive {
                sibling: slug("backwpup"),
                reach: here()
            })
    );
}

#[test]
fn an_undetermined_data_sibling_is_noted_as_unknown_never_kept_or_removed() {
    let mut input = site(&[
        ("backwpup.php", "must-use"),
        ("backwpup-pro/backwpup.php", "inactive"),
    ]);
    let request = || uninstall_req(named(&["backwpup-pro"]));
    let plan = plan_on(request(), input.clone());
    assert_eq!(*disposition(&plan, "backwpup-pro"), Disposition::Act);
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::SharedDataUnknown {
            sibling: slug("backwpup"),
            why: Undetermined::Shadowed
        }]
    );
    assert!(plan.pending_reads.regular, "the read can tell");
    input.regular = Some(regular_list(&[
        ("backwpup/backwpup.php", "active"),
        ("backwpup-pro/backwpup.php", "inactive"),
    ]));
    let plan = plan_on(request(), input);
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::SharedDataKept {
            sibling: slug("backwpup")
        }]
    );
    assert!(!plan.pending_reads.regular);
    // Ambiguous: unknown, and no read can help.
    let input = site(&[
        ("backwpup/a.php", "active"),
        ("backwpup/b.php", "inactive"),
        ("backwpup-pro/backwpup.php", "inactive"),
    ]);
    let plan = plan_on(request(), input);
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::SharedDataUnknown {
            sibling: slug("backwpup"),
            why: Undetermined::Ambiguous
        }]
    );
    assert!(!plan.pending_reads.regular);
}

#[test]
fn reset_activate_of_siblings_conflicts_unless_both_were_active() {
    let both = || reset_req(PluginSelection::Project("backwpup".into()), true);
    // Both restored: they were active together before.
    let plan = plan_on(both(), family_site(Some("active"), Some("active")));
    assert!(plan.items.iter().all(|i| i.disposition == Disposition::Act));
    assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
    // One (or both) activated on request next to the other: a conflict
    // without `--keep-siblings`.
    for (free, pro) in [("inactive", "inactive"), ("active", "inactive")] {
        let plan = plan_on(both(), family_site(Some(free), Some(pro)));
        for name in ["backwpup", "backwpup-pro"] {
            assert_eq!(
                blocked_code(&plan, name),
                Some(Code::VariantConflict),
                "{free}/{pro}: {name}"
            );
        }
        assert!(plan.steps.is_empty());
    }
}

#[test]
fn only_items_that_activate_count_for_the_sibling_conflict() {
    // An active free skipped or refused as already installed still counts
    // (`installing_both_siblings_with_activate_conflicts_under_every_policy`);
    // an inactive one is not wanted active.
    let request = |policy| {
        install_req(
            vec![bwu("backwpup", "free"), bwu("backwpup-pro", "pro-en")],
            policy,
            activation(false, false),
        )
    };
    // Free installed but inactive: skipped, and nothing to switch.
    let plan = plan_on(
        request(IfInstalled::Skip),
        family_site(Some("inactive"), None),
    );
    assert_eq!(
        *disposition(&plan, "backwpup"),
        Disposition::Skipped(SkipReason::AlreadyInstalled)
    );
    assert!(item(&plan, "backwpup-pro").notes.is_empty());
    // `activate --all`: free already active is a no-op, but still wanted
    // active, so activating pro next to it conflicts (never switched off
    // behind a no-op item).
    let plan = plan_on(
        activate_all(),
        family_site(Some("active"), Some("inactive")),
    );
    for name in ["backwpup", "backwpup-pro"] {
        assert_eq!(blocked_code(&plan, name), Some(Code::VariantConflict));
    }
    assert!(plan.steps.is_empty());
}

#[test]
fn an_already_active_target_is_wanted_active_for_the_sibling_conflict() {
    let project = || PluginSelection::Project("backwpup".into());
    let conflict = BlockReason::VariantConflict(VariantConflict::Siblings {
        slugs: slugs(&["backwpup", "backwpup-pro"]),
    });
    // Free active (no-op) + pro inactive (requested): a conflict, so free
    // is never silently switched off while its item says no-op.
    let plan = plan_on(
        activate_req(project(), false),
        family_site(Some("active"), Some("inactive")),
    );
    for name in ["backwpup", "backwpup-pro"] {
        assert_eq!(
            *disposition(&plan, name),
            Disposition::Blocked(conflict.clone())
        );
    }
    assert!(plan.steps.is_empty());
    assert!(
        item(&plan, "backwpup-pro").notes.is_empty(),
        "no switch note"
    );
    // Both already active: nothing requested, nothing conflicts.
    let plan = plan_on(
        activate_req(project(), false),
        family_site(Some("active"), Some("active")),
    );
    assert!(
        plan.items
            .iter()
            .all(|i| i.disposition == Disposition::NoOp)
    );
    assert!(plan.steps.is_empty());
    // A lone activation of pro next to an active free (not selected)
    // still switches it off.
    let plan = plan_on(
        activate_req(named(&["backwpup-pro"]), false),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(steps(&plan)[0], "deactivate backwpup (switch)");
    // An install that replaces an active free (it stays active, no
    // activation step) next to a requested pro activation conflicts too.
    let replace = install_req(
        vec![bwu("backwpup", "free"), bwu("backwpup-pro", "pro-en")],
        IfInstalled::Replace,
        activation(false, false),
    );
    let plan = plan_on(replace, family_site(Some("active"), None));
    for name in ["backwpup", "backwpup-pro"] {
        assert_eq!(blocked_code(&plan, name), Some(Code::VariantConflict));
    }
    assert!(plan.steps.is_empty());
}

#[test]
fn installing_both_siblings_with_activate_conflicts_under_every_policy() {
    // `install free,pro-en --activate`: whatever `--if-installed` says,
    // the request wants both active, so a sibling that is already active
    // (skipped or blocked as already installed included) is never
    // switched off behind its item; `--keep-siblings` is the way.
    let sources = |first: &str| {
        let (free, pro) = (bwu("backwpup", "free"), bwu("backwpup-pro", "pro-en"));
        if first == "backwpup" {
            vec![free, pro]
        } else {
            vec![pro, free]
        }
    };
    let policies = [
        IfInstalled::Fail,
        IfInstalled::Skip,
        IfInstalled::Replace,
        IfInstalled::Reinstall,
    ];
    // (installed sibling, the other one, site): the installed one is
    // absent or active; the mirror case has pro installed instead.
    let cases = [
        ("backwpup", "backwpup-pro", family_site(None, None)),
        (
            "backwpup",
            "backwpup-pro",
            family_site(Some("active"), None),
        ),
        (
            "backwpup-pro",
            "backwpup",
            family_site(None, Some("active")),
        ),
    ];
    for (installed, other, input) in cases {
        for policy in policies {
            let request = install_req(sources(installed), policy, activation(false, false));
            let plan = plan_on(request, input.clone());
            let label = format!("{installed} {:?} {policy:?}", item(&plan, installed).now);
            assert_eq!(
                blocked_code(&plan, other),
                Some(Code::VariantConflict),
                "{label}"
            );
            assert!(
                matches!(disposition(&plan, installed), Disposition::Blocked(_)),
                "{label}"
            );
            assert!(plan.steps.is_empty(), "{label}: {:?}", steps(&plan));
            assert!(
                item(&plan, other)
                    .notes
                    .iter()
                    .all(|n| !matches!(n, PlanNote::Switch { .. })),
                "{label}"
            );
        }
    }
    // With `--keep-siblings`, a skipped active free stays as it is and pro
    // activates next to it.
    let request = install_req(
        sources("backwpup"),
        IfInstalled::Skip,
        activation(false, true),
    );
    let plan = plan_on(request, family_site(Some("active"), None));
    assert_eq!(
        *disposition(&plan, "backwpup"),
        Disposition::Skipped(SkipReason::AlreadyInstalled)
    );
    assert_eq!(*disposition(&plan, "backwpup-pro"), Disposition::Act);
    assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
    assert!(
        item(&plan, "backwpup-pro")
            .notes
            .contains(&PlanNote::SiblingStaysActive {
                sibling: slug("backwpup"),
                reach: here()
            })
    );
}

#[test]
fn keep_siblings_activates_next_to_an_already_active_target_without_a_switch() {
    let request = activate_req(PluginSelection::Project("backwpup".into()), true);
    let plan = plan_on(request, family_site(Some("active"), Some("inactive")));
    assert_eq!(*disposition(&plan, "backwpup"), Disposition::NoOp);
    assert_eq!(*disposition(&plan, "backwpup-pro"), Disposition::Act);
    assert_eq!(
        steps(&plan),
        ["activate backwpup-pro", "boots backwpup-pro"]
    );
    assert_eq!(
        item(&plan, "backwpup-pro").notes,
        [PlanNote::SiblingStaysActive {
            sibling: slug("backwpup"),
            reach: here()
        }]
    );
    // The install counterpart: free replaced and kept active, pro
    // activated next to it.
    let replace = install_req(
        vec![bwu("backwpup", "free"), bwu("backwpup-pro", "pro-en")],
        IfInstalled::Replace,
        activation(false, true),
    );
    let plan = plan_on(replace, family_site(Some("active"), None));
    assert!(plan.items.iter().all(|i| i.disposition == Disposition::Act));
    assert!(!steps(&plan).iter().any(|s| s.contains("(switch)")));
    assert!(steps(&plan).contains(&"activate backwpup-pro".to_string()));
}

#[test]
fn an_undetermined_sibling_blocks_a_switch_until_the_regular_read() {
    // A must-use backwpup.php may hide the regular free plugin.
    let mut input = site(&[
        ("backwpup.php", "must-use"),
        ("backwpup-pro/backwpup.php", "inactive"),
    ]);
    let request = || activate_req(named(&["backwpup-pro"]), false);
    let plan = plan_on(request(), input.clone());
    let why = Undetermined::Sibling {
        sibling: slug("backwpup"),
        why: Box::new(Undetermined::Shadowed),
    };
    assert_eq!(
        *disposition(&plan, "backwpup-pro"),
        Disposition::Blocked(BlockReason::Undetermined(why))
    );
    assert!(plan.steps.is_empty());
    assert!(plan.pending_reads.regular, "the planner asks for the read");
    // With --keep-siblings nothing depends on it: no block, no read.
    let plan = plan_on(activate_req(named(&["backwpup-pro"]), true), input.clone());
    assert_eq!(
        steps(&plan),
        ["activate backwpup-pro", "boots backwpup-pro"]
    );
    assert!(!plan.pending_reads.regular);
    // The read finds an active free behind it: switched off.
    input.regular = Some(regular_list(&[
        ("backwpup/backwpup.php", "active"),
        ("backwpup-pro/backwpup.php", "inactive"),
    ]));
    let plan = plan_on(request(), input.clone());
    assert_eq!(
        steps(&plan),
        [
            "deactivate backwpup (switch)",
            "activate backwpup-pro",
            "boots backwpup-pro"
        ]
    );
    assert!(!plan.pending_reads.regular);
    // A pass-1 switch is ordered by what the plugins require.
    assert_eq!(
        plan.pending_reads.requires,
        slugs(&["backwpup", "backwpup-pro"])
    );
    // Nothing regular behind it: no switch.
    input.regular = Some(regular_list(&[("backwpup-pro/backwpup.php", "inactive")]));
    let plan = plan_on(request(), input);
    assert_eq!(
        steps(&plan),
        ["activate backwpup-pro", "boots backwpup-pro"]
    );
}

#[test]
fn an_ambiguous_sibling_blocks_a_switch() {
    let input = site(&[
        ("backwpup/a.php", "active"),
        ("backwpup/b.php", "inactive"),
        ("backwpup-pro/backwpup.php", "inactive"),
    ]);
    let plan = plan_on(activate_req(named(&["backwpup-pro"]), false), input);
    assert_eq!(
        blocked_code(&plan, "backwpup-pro"),
        Some(Code::Undetermined)
    );
    assert!(!plan.pending_reads.regular, "the regular read cannot help");
}

#[test]
fn a_reinstall_switches_after_its_install_and_deactivates_itself_in_pass_one() {
    let request = |keep| {
        install_req(
            vec![bwu("backwpup-pro", "pro-en")],
            IfInstalled::Reinstall,
            activation(false, keep),
        )
    };
    // Pro inactive, free active: pro's own uninstall runs while free is
    // active (shared data kept), and free is switched off only right
    // before pro's activation.
    let plan = plan_on(
        request(false),
        family_site(Some("active"), Some("inactive")),
    );
    assert_eq!(
        steps(&plan),
        [
            "own-owner backwpup-pro",
            "uninstall backwpup-pro",
            "install backwpup-pro#0",
            "own-full backwpup-pro",
            "deactivate backwpup (switch)",
            "activate backwpup-pro",
            "boots backwpup-pro"
        ]
    );
    assert!(plan.steps.iter().all(|s| s.guards.is_empty()));
    // A switch outside pass 1 orders nothing: no requirement to read
    // (only the removal's owner pre-check is pending).
    assert!(
        plan.pending_reads.requires.is_empty(),
        "{:?}",
        plan.pending_reads
    );
    assert_eq!(plan.pending_reads.owners, [slug("backwpup-pro")]);
    assert!(
        item(&plan, "backwpup-pro")
            .notes
            .contains(&PlanNote::SharedDataKept {
                sibling: slug("backwpup")
            })
    );
    // Pro active: its own deactivation stays in pass 1, its activation
    // restores (no switch).
    let plan = plan_on(request(false), family_site(Some("active"), Some("active")));
    assert_eq!(steps(&plan)[0], "deactivate backwpup-pro (reinstall)");
    assert_eq!(plan.steps[0].phase, Phase::Deactivate);
}

#[test]
fn network_on_a_single_site_is_an_input_error_for_every_item() {
    let network = Activation {
        network: true,
        keep_siblings: false,
    };
    let input = site(&[("a/a.php", "active"), ("b/b.php", "inactive")]);
    let request = OperationRequest::Activate {
        plugins: named(&["a", "b", "absent"]),
        activation: network,
        health_check: true,
    };
    let plan = plan_on(request, input.clone());
    for name in ["a", "b", "absent"] {
        assert_eq!(
            *disposition(&plan, name),
            Disposition::Blocked(BlockReason::NetworkOnSingleSite),
            "{name}"
        );
    }
    assert!(plan.steps.is_empty());
    // An install whose item would not activate (skipped, kept active).
    let zips = Zips::new();
    let zip = || PackageSource::zip(zips.package("a", "", &[]));
    for policy in [IfInstalled::Skip, IfInstalled::Replace, IfInstalled::Fail] {
        let request = install_req(vec![zip()], policy, activation(true, false));
        let plan = plan_on(request, input.clone());
        assert_eq!(
            blocked_code(&plan, "a"),
            Some(Code::InvalidInput),
            "{policy:?}"
        );
    }
    // Without --network nothing changes.
    let plan = plan_on(activate_req(named(&["a"]), false), input);
    assert_eq!(*disposition(&plan, "a"), Disposition::NoOp);
}

#[test]
fn a_dependency_the_batch_switches_off_is_missing() {
    let mut input = site(&[
        ("backwpup/backwpup.php", "active"),
        ("backwpup-pro/backwpup.php", "inactive"),
        ("wp-rocket/wp-rocket.php", "inactive"),
    ]);
    input
        .requires
        .insert(slug("wp-rocket"), slugs(&["backwpup"]));
    let plan = plan_on(
        activate_req(named(&["backwpup-pro", "wp-rocket"]), false),
        input.clone(),
    );
    assert!(steps(&plan).contains(&"deactivate backwpup (switch)".to_string()));
    assert_eq!(
        plan.warnings,
        [PlanWarning::MissingDependency {
            plugin: slug("wp-rocket"),
            dependency: slug("backwpup")
        }]
    );
    // Kept active with --keep-siblings: no warning.
    let plan = plan_on(
        activate_req(named(&["backwpup-pro", "wp-rocket"]), true),
        input,
    );
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
}

#[test]
fn a_requirement_read_as_empty_is_read() {
    let mut input = site(&[("a/a.php", "inactive")]);
    let plan = plan_on(activate_req(named(&["a"]), false), input.clone());
    assert_eq!(plan.pending_reads.requires, slugs(&["a"]));
    input.requires.insert(slug("a"), Vec::new());
    let plan = plan_on(activate_req(named(&["a"]), false), input);
    assert!(plan.pending_reads.is_empty());
}

/// What a site really has: its rows, what a `REGULAR_PLUGINS` read returns,
/// and each plugin's `Requires Plugins`.
struct Truth {
    /// `plugin list`.
    rows: Vec<(&'static str, &'static str)>,
    /// `REGULAR_PLUGINS`.
    regular: Vec<(&'static str, &'static str)>,
    /// `Requires Plugins`, by slug.
    requires: Vec<(&'static str, &'static [&'static str])>,
}

/// Plan as P6.2 must: plan, read what the plan asks for, plan again until
/// it is complete.
///
/// # Returns
///
/// The complete plan and how many passes it took.
fn plan_until_complete(request: &OperationRequest, truth: &Truth) -> (BatchPlan<Unbound>, usize) {
    let mut input = site(&truth.rows);
    for pass in 1..=10 {
        let batch = plan(
            request.clone(),
            PlanOptions::default(),
            &hints(),
            std::slice::from_ref(&input),
        )
        .unwrap();
        if batch.is_complete() {
            return (batch, pass);
        }
        let pending = &batch.sites()[0].pending_reads;
        if pending.regular {
            input.regular = Some(regular_list(&truth.regular));
        }
        for wanted in &pending.requires {
            let found = truth
                .requires
                .iter()
                .find(|(name, _)| *name == wanted.as_str())
                .map(|(_, deps)| slugs(deps))
                .unwrap_or_default();
            input.requires.insert(wanted.clone(), found);
        }
    }
    panic!("the plan never completed");
}

#[test]
fn planning_again_with_the_pending_reads_completes_the_plan() {
    // child is hidden behind a must-use child.php and requires parent.
    let truth = Truth {
        rows: vec![("child.php", "must-use"), ("parent/parent.php", "inactive")],
        regular: vec![
            ("child/child.php", "inactive"),
            ("parent/parent.php", "inactive"),
        ],
        requires: vec![("child", &["parent"])],
    };
    let request = activate_req(named(&["child", "parent"]), false);
    let (batch, passes) = plan_until_complete(&request, &truth);
    assert_eq!(passes, 3, "regular read, then the requirements it uncovers");
    assert_eq!(
        steps(&batch.sites()[0]),
        [
            "activate parent",
            "boots parent",
            "activate child",
            "boots child"
        ]
    );
    assert!(batch.bind(Vec::new()).is_ok());
}

#[test]
fn an_incomplete_plan_does_not_bind() {
    let input = site(&[("a/a.php", "inactive")]);
    let batch = plan(
        activate_req(named(&["a"]), false),
        PlanOptions::default(),
        &hints(),
        &[input],
    )
    .unwrap();
    assert!(!batch.is_complete());
    let error = batch.bind(Vec::new()).unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert!(
        error
            .to_string()
            .contains("site 's': the plan has pending reads: read them and plan again"),
        "{error}"
    );
}

#[test]
fn packages_bind_by_slug_and_variant_in_any_order() {
    let zips = Zips::new();
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-de"), bwu("backwpup-pro", "pro-en")],
        IfInstalled::Fail,
        None,
    );
    let unbound = plan(request, PlanOptions::default(), &hints(), &[site(&[])]).unwrap();
    let bound = unbound
        .bind(vec![zips.pro("pro-en", "2"), zips.pro("pro-de", "1")])
        .unwrap();
    let version = |index| {
        bound
            .package(index)
            .and_then(|p| p.headers().version.clone())
    };
    assert_eq!(version(0).as_deref(), Some("1"), "pro-de");
    assert_eq!(version(1).as_deref(), Some("2"), "pro-en");
}

#[test]
fn a_replaced_variant_note_gets_the_built_version_at_bind() {
    let zips = Zips::new();
    let request = install_req(
        vec![bwu("backwpup-pro", "pro-en")],
        IfInstalled::Replace,
        None,
    );
    let input = family_site(None, Some("inactive"));
    let unbound = plan(request, PlanOptions::default(), &hints(), &[input]).unwrap();
    let note = |to_version: Option<&str>| PlanNote::VariantReplaced {
        from: SiteVariant::Known("pro-de".into()),
        from_version: Some("1.0".into()),
        to: "pro-en".into(),
        to_version: to_version.map(str::to_string),
    };
    assert_eq!(
        item(&unbound.sites()[0], "backwpup-pro").notes,
        [note(None)]
    );
    let bound = unbound.bind(vec![zips.pro("pro-en", "5.7.7")]).unwrap();
    assert_eq!(
        item(&bound.sites()[0], "backwpup-pro").notes,
        [note(Some("5.7.7"))]
    );
}

#[test]
fn a_removal_waits_for_its_owner_precheck_and_a_foreign_owner_blocks_it_up_front() {
    let rows = [("akismet/akismet.php", "active"), ("hello.php", "inactive")];
    let request = || OperationRequest::Delete {
        plugins: named(&["akismet", "hello"]),
    };
    // Not checked yet: both removals ask for their pre-check (item order).
    let plan = plan_on(request(), site(&rows));
    assert_eq!(plan.pending_reads.owners, slugs(&["akismet", "hello"]));
    // A foreign owner on the active one: blocked before anything, so it
    // is not deactivated; the other one acts.
    let mut input = site(&rows);
    let message = "the ownership of 'akismet' does not match: …".to_string();
    input
        .owners
        .insert(slug("akismet"), OwnerPrecheck::Foreign(message.clone()));
    input.owners.insert(slug("hello"), OwnerPrecheck::Clear);
    let plan = plan_on(request(), input);
    assert!(plan.pending_reads.is_empty(), "{:?}", plan.pending_reads);
    assert_eq!(
        disposition(&plan, "akismet"),
        &Disposition::Blocked(BlockReason::OwnershipUnfixable(message.clone()))
    );
    assert_eq!(
        blocked_code(&plan, "akismet"),
        Some(Code::OwnershipUnfixable)
    );
    assert_eq!(steps(&plan), ["own-owner hello", "delete hello"]);
    assert_eq!(
        BlockReason::OwnershipUnfixable(message.clone()).to_string(),
        message
    );
}

#[test]
fn only_removals_that_check_owner_and_group_take_the_precheck() {
    let rows = [("akismet/akismet.php", "active")];
    // Uninstall checks first: pending, then acting once clear.
    let plan = plan_on(uninstall_req(named(&["akismet"])), site(&rows));
    assert_eq!(plan.pending_reads.owners, slugs(&["akismet"]));
    let mut input = site(&rows);
    input.owners.insert(slug("akismet"), OwnerPrecheck::Clear);
    let plan = plan_on(uninstall_req(named(&["akismet"])), input);
    assert_eq!(
        steps(&plan),
        [
            "deactivate akismet",
            "own-owner akismet",
            "uninstall akismet"
        ]
    );
    // Reset, deactivate and ownership never check before a removal; a
    // blocked or skipped item asks nothing either.
    for request in [
        reset_req(named(&["akismet"]), false),
        deactivate_req(named(&["akismet"])),
        ownership_req(named(&["akismet"]), true),
        uninstall_req(named(&["absent"])),
    ] {
        let plan = plan_on(request.clone(), site(&rows));
        assert!(plan.pending_reads.owners.is_empty(), "{request:?}");
    }
    let mut must_use = site(&[("mu.php", "must-use")]);
    must_use.regular = Some(regular_list(&[]));
    let plan = plan_on(uninstall_req(named(&["mu"])), must_use);
    assert!(plan.pending_reads.owners.is_empty());
}

/// The reach of a sibling active on this site alone (every single site).
fn here() -> SiblingReach {
    SiblingReach::of(ActivationScope::Site)
}

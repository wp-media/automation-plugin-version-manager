//! `install()`'s options → the library's request, and what its inspected
//! packages bring to the report and the run log.

use std::io::Write;
use std::path::Path;

use apvm_sites::PluginHints;
use apvm_sites::ops::model::OperationKind;

use super::*;

/// `zips` as given paths.
fn paths(zips: &[&str]) -> Vec<PathBuf> {
    zips.iter().map(PathBuf::from).collect()
}

/// apvm's own plugin knowledge (BackWPup's variants and markers).
fn hints() -> PluginHints {
    apvm_core::projects::ProjectRegistry::with_known_projects()
        .plugin_hints()
        .unwrap()
}

/// Write `dir/<name>`: `<slug>/<slug>.php` at version 1.0 plus `extra`
/// files (`(path in the folder, content)`); its path.
fn zip_file(dir: &Path, name: &str, slug: &str, extra: &[(&str, &str)]) -> PathBuf {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let main = format!("<?php\n/*\n * Plugin Name: {slug}\n * Version: 1.0\n */\n");
    let files = std::iter::once((format!("{slug}.php"), main)).chain(
        extra
            .iter()
            .map(|(p, c)| ((*p).to_string(), (*c).to_string())),
    );
    for (path, content) in files {
        let options = zip::write::SimpleFileOptions::default();
        writer
            .start_file(format!("{slug}/{path}"), options)
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    let path = dir.join(name);
    std::fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();
    path
}

/// Inspect the zip at `path`.
fn inspect(path: &Path) -> PluginPackage {
    PluginPackage::inspect(path, &hints()).unwrap()
}

#[test]
fn defaults_fail_where_installed_never_activate_and_check_boots() {
    let call = install_call(paths(&["/z/a.zip"]), Flags::default()).unwrap();
    assert_eq!(
        call,
        InstallCall {
            zips: paths(&["/z/a.zip"]),
            policy: IfInstalled::Fail,
            activation: None,
            health_check: true,
            options: PlanOptions::default(),
            dry_run: false,
            lock_wait: None,
        }
    );
}

#[test]
fn each_flag_reaches_the_call() {
    let flags = Flags {
        policy: Some(IfInstalled::Reinstall),
        activate: true,
        network: true,
        keep_siblings: true,
        health_check: Some(false),
        allow_file_mods: true,
        dry_run: true,
        lock_wait: Some(Duration::ZERO),
    };
    let call = install_call(paths(&["/z/a.zip"]), flags).unwrap();
    assert_eq!(call.policy, IfInstalled::Reinstall);
    assert_eq!(
        call.activation,
        Some(Activation {
            network: true,
            keep_siblings: true,
        })
    );
    assert!(!call.health_check);
    assert!(call.options.allow_file_mods);
    assert!(call.dry_run);
    assert_eq!(call.lock_wait, Some(Duration::ZERO), "0: one try");
    // `healthCheck` alone is allowed: it only matters with an activation
    // (as the CLI's `--no-health-check`).
    let alone = Flags {
        health_check: Some(false),
        ..Flags::default()
    };
    assert!(
        !install_call(paths(&["/z/a.zip"]), alone)
            .unwrap()
            .health_check
    );
}

#[test]
fn network_and_keep_siblings_need_activate() {
    for (flags, key) in [
        (
            Flags {
                network: true,
                ..Flags::default()
            },
            "network",
        ),
        (
            Flags {
                keep_siblings: true,
                ..Flags::default()
            },
            "keepSiblings",
        ),
    ] {
        assert_eq!(
            install_call(paths(&["/z/a.zip"]), flags),
            Err(format!("install(): `options.{key}` needs `activate: true`"))
        );
    }
}

#[test]
fn if_installed_takes_each_policy_and_names_them_when_refused() {
    let cases = [
        ("fail", IfInstalled::Fail),
        ("skip", IfInstalled::Skip),
        ("replace", IfInstalled::Replace),
        ("reinstall", IfInstalled::Reinstall),
    ];
    for (text, expected) in cases {
        assert_eq!(policy(text), Ok(expected), "{text}");
    }
    assert_eq!(
        policy("Replace"),
        Err(
            "install(): `options.ifInstalled` must be one of 'fail', 'skip', 'replace', \
             'reinstall', got 'Replace'"
                .to_string()
        )
    );
    // A control character in the value is escaped in the message.
    assert!(!policy("x\u{1b}").unwrap_err().contains('\u{1b}'));
}

#[test]
fn zips_are_required_non_empty_and_made_absolute() {
    let none = "install(): `options.zips` must name at least one plugin zip";
    assert_eq!(zips(None), Err(none.to_string()));
    assert_eq!(zips(Some(Vec::new())), Err(none.to_string()));
    assert_eq!(
        zips(Some(vec!["/z/a.zip".into(), String::new()])),
        Err("install(): `options.zips[1]` must not be empty".to_string())
    );
    // An absolute path in this platform's own form (`/…` is not absolute on
    // Windows) is kept as given; a relative one is joined to the cwd.
    let kept = std::env::temp_dir().join("b.zip");
    assert!(kept.is_absolute(), "{}", kept.display());
    let given = vec!["rel/a.zip".into(), kept.to_string_lossy().into_owned()];
    let read = zips(Some(given)).unwrap();
    assert_eq!(read[0], std::env::current_dir().unwrap().join("rel/a.zip"));
    assert_eq!(read[1], kept);
}

#[test]
fn the_operation_installs_every_package_in_order_with_the_calls_options() {
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![
        inspect(&zip_file(dir.path(), "b.zip", "beta", &[])),
        inspect(&zip_file(dir.path(), "a.zip", "alpha", &[])),
    ];
    let flags = Flags {
        policy: Some(IfInstalled::Replace),
        activate: true,
        allow_file_mods: true,
        dry_run: true,
        ..Flags::default()
    };
    let call = install_call(paths(&["/z/b.zip", "/z/a.zip"]), flags).unwrap();
    let operation = call.operation(packages);
    assert_eq!(operation.request.kind(), OperationKind::Install);
    assert!(operation.dry_run);
    assert!(operation.options.allow_file_mods);
    let OperationRequest::Install {
        sources,
        policy,
        activate,
        health_check,
    } = operation.request
    else {
        panic!("an install");
    };
    let slugs: Vec<String> = sources
        .iter()
        .map(|source| source.slug().unwrap().to_string())
        .collect();
    assert_eq!(slugs, ["beta", "alpha"]);
    assert_eq!(policy, IfInstalled::Replace);
    assert_eq!(activate, Some(Activation::default()));
    assert!(health_check);
}

#[test]
fn a_package_lists_its_identity_and_variant() {
    let dir = tempfile::tempdir().unwrap();
    let license = "<?php $u = 'https://backwpup.de/';\n";
    let pro = inspect(&zip_file(
        dir.path(),
        "pro.zip",
        "backwpup-pro",
        &[("inc/Pro/License/License.php", license)],
    ));
    let js = JsPackage::from(&pro);
    assert_eq!(
        js,
        JsPackage {
            plugin: "backwpup-pro".into(),
            name: "backwpup-pro".into(),
            version: Some("1.0".into()),
            variant: Some("pro-de".into()),
            variant_known: Some(true),
            file: pro.path().display().to_string(),
            size: pro.size() as f64,
            sha256: pro.sha256().to_string(),
        }
    );
    // Without a marker the variant cannot be told; without variants there
    // is none.
    let unmarked = inspect(&zip_file(dir.path(), "u.zip", "backwpup-pro", &[]));
    let js = JsPackage::from(&unmarked);
    assert_eq!((js.variant, js.variant_known), (None, Some(false)));
    let plain = inspect(&zip_file(dir.path(), "p.zip", "plain", &[]));
    let js = JsPackage::from(&plain);
    assert_eq!((js.variant, js.variant_known), (None, None));
}

#[test]
fn run_inputs_carry_each_package_its_warnings_with_the_file_and_a_log_line() {
    let dir = tempfile::tempdir().unwrap();
    let plain = inspect(&zip_file(dir.path(), "plain.zip", "plain", &[]));
    let several = inspect(&zip_file(
        dir.path(),
        "several.zip",
        "gamma",
        &[("more.php", "<?php\n/* Plugin Name: More */\n")],
    ));
    let inputs = RunInputs::of(&[plain.clone(), several.clone()]);
    let plugins: Vec<&str> = inputs.packages.iter().map(|p| p.plugin.as_str()).collect();
    assert_eq!(plugins, ["plain", "gamma"]);
    assert_eq!(
        inputs.warnings,
        [JsNote {
            kind: "package_several_plugin_files".into(),
            message: printable(&several.warnings()[0].to_string()),
            file: Some(several.path().display().to_string()),
        }]
    );
    assert_eq!(
        inputs.log,
        [
            format!("package 1: zips[0] {}", words::package_record(&plain)),
            format!("package 2: zips[1] {}", words::package_record(&several)),
        ]
    );
    assert_eq!(RunInputs::of(&[]), RunInputs::default());
}

#[test]
fn install_refuses_another_methods_option_and_an_unknown_key() {
    use crate::sites_input::check_fields;
    let keys = |given: &[&str]| given.iter().map(ToString::to_string).collect::<Vec<_>>();
    let all = keys(KEYS);
    assert_eq!(check_fields(&all, KEYS, INSTALL, "options."), Ok(()));
    // `Fields::read` checks the keys `read_install` is given against
    // `KEYS` (the JS side: sites-install.test.ts's refusals): another
    // method's option and a typo are refused by name, the good ones
    // before them notwithstanding.
    let expected = |key: &str| {
        format!(
            "install(): unknown field `options.{key}` (expected zips, ifInstalled, activate, \
             network, keepSiblings, healthCheck, allowFileMods, dryRun, lockWaitSecs)"
        )
    };
    for other in ["noLoad", "fix", "keepData", "zip", "if_installed"] {
        let given = keys(&["zips", "activate", other]);
        assert_eq!(
            check_fields(&given, KEYS, INSTALL, "options."),
            Err(expected(other)),
            "{other}"
        );
    }
}

#[test]
fn an_install_plan_lists_its_packages_and_their_warnings_before_the_run_log() {
    use apvm_sites::ops::model::{PlanFacts, SiteInput};
    use apvm_sites::ops::plan::plan;
    use apvm_sites::wp::{CommandOutput, parse};
    use apvm_sites::{EntityKind, TargetWarning};

    use crate::sites_lifecycle_report::JsPlanReport;
    use crate::sites_report::LogOutcome;

    let dir = tempfile::tempdir().unwrap();
    let several = inspect(&zip_file(
        dir.path(),
        "several.zip",
        "gamma",
        &[("more.php", "<?php\n/* Plugin Name: More */\n")],
    ));
    let packages = vec![several.clone(), several];
    let inputs = RunInputs::of(&packages);
    let call = install_call(paths(&["/z/s.zip", "/z/s.zip"]), Flags::default()).unwrap();
    let operation = call.operation(packages);
    let empty = parse::plugin_list(&CommandOutput::new(0, b"[]", b""))
        .unwrap()
        .value;
    let facts = PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    };
    let site = SiteInput::new("shop", facts, empty);
    let batch = plan(operation.request, operation.options, &hints(), &[site]).unwrap();
    let targets = [TargetWarning::NoSites {
        kind: EntityKind::Group,
        id: "empty".into(),
    }];
    let log = LogOutcome {
        path: None,
        notes: vec!["cannot start the run log".into()],
    };
    let js = JsPlanReport::new(&batch, &targets, &inputs, log);
    assert_eq!(js.operation, "install");
    assert!(js.ok);
    // The selection's, the plan's (the same zip twice), each package's, the run log's.
    let kinds: Vec<(&str, bool)> = js
        .warnings
        .iter()
        .map(|w| (w.kind.as_str(), w.file.is_some()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("targets", false),
            ("duplicate_source", false),
            ("package_several_plugin_files", true),
            ("package_several_plugin_files", true),
            ("run_log", false),
        ]
    );
    assert_eq!(js.packages, inputs.packages);
    let item = &js.sites[0].items[0];
    assert_eq!(item.plugin, "gamma");
    assert_eq!(item.disposition, "act");
    let actions: Vec<&str> = item.steps.iter().map(|s| s.action.as_str()).collect();
    assert_eq!(actions[0], "install", "{actions:?}");
    // The CLI's `--json` step text (its text plan adds the version).
    assert_eq!(item.steps[0].text, "install");
}

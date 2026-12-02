//! `apvm.installBuild()`'s options → the core build request and the
//! install, the variant rules and their `err.code`s, the
//! `ConfirmationRequired` rejection (hand-built reasons: core tests
//! `BuiltPackages::bind_gated` on a real multisite plan), and a failure's
//! run-log note (`err.log`: `Rejection::with_log`'s test in `sites.rs`).
//! No test builds a `Run`: its JS callback's drop glue needs N-API symbols
//! a test binary cannot link. napi has no hook to inject a build (a real
//! build needs the network: the gated `APVM_E2E_BUILD` vitest covers the
//! flow, `ConfirmationRequired` on a multisite included).

use apvm_core::BindConfirmation;
use apvm_sites::ops::model::{Activation, IfInstalled, OperationKind, OperationRequest};
use apvm_sites::wp::Slug;

use super::*;
use crate::sites_input::check_fields;
use crate::sites_install::Flags;

/// Build fields for `project` at `git_ref`, nothing else given.
fn given(project: &str, git_ref: &str) -> BuildFields {
    BuildFields {
        project: project.into(),
        git_ref: git_ref.into(),
        ..BuildFields::default()
    }
}

/// `project`'s request with `variants`.
fn request(project: &str, variants: &[&str]) -> BuildPackageRequest {
    BuildPackageRequest::new(project, "release:latest")
        .variants(variants.iter().map(|v| (*v).to_string()).collect())
}

/// The rejection's code and message.
fn coded(rejection: Rejection) -> (String, String) {
    match rejection {
        Rejection::Coded { code, message, .. } => (code, message),
        other => panic!("a coded rejection, got {other:?}"),
    }
}

/// A `network_restore` reason of `slug` on `site`.
fn restore(site: &str, slug: &str) -> BindConfirmation {
    BindConfirmation::NetworkRestore {
        site: site.into(),
        slug: Slug::new(slug).expect("slug"),
    }
}

#[test]
fn the_options_are_installs_but_zips_plus_the_builds() {
    let all = keys();
    let owned: Vec<String> = all.iter().map(|key| (*key).to_string()).collect();
    assert_eq!(
        check_fields(&owned, &all, INSTALL_BUILD, "options."),
        Ok(())
    );
    for key in KEYS.iter().filter(|key| **key != "zips") {
        assert!(all.contains(key), "{key}");
    }
    for key in BUILD_KEYS {
        assert!(all.contains(key), "{key}");
    }
    // A zip is install()'s: refused here, naming the call.
    let zips = check_fields(&["zips".to_string()], &all, INSTALL_BUILD, "options.")
        .expect_err("zips refused");
    assert!(zips.starts_with(INSTALL_BUILD), "{zips}");
    assert!(zips.contains("zips"), "{zips}");
}

#[test]
fn the_build_request_carries_every_build_option_as_given() {
    let plain = build_request(given("imagify", "develop")).unwrap();
    assert_eq!(plain, BuildPackageRequest::new("imagify", "develop"));
    let full = BuildFields {
        project: "backwpup".into(),
        git_ref: "pr:12".into(),
        variants: Some(vec!["pro-en".into(), "free".into()]),
        version: Some("5.7.7".into()),
        no_cache: true,
    };
    assert_eq!(
        build_request(full).unwrap(),
        BuildPackageRequest::new("backwpup", "pr:12")
            .variants(vec!["pro-en".into(), "free".into()])
            .version(Some("5.7.7".into()))
            .no_cache(true)
    );
    // The reference is passed as typed (as build() passes it).
    assert_eq!(
        build_request(given("imagify", "#12")).unwrap().git_ref,
        "#12"
    );
}

#[test]
fn an_empty_project_reference_or_version_is_refused() {
    let refused = |fields: BuildFields, key: &str| {
        assert_eq!(
            build_request(fields),
            Err(format!(
                "apvm.installBuild(): `options.{key}` must not be empty"
            ))
        );
    };
    refused(given("", "develop"), "project");
    refused(given("imagify", " "), "gitRef");
    refused(
        BuildFields {
            version: Some(String::new()),
            ..given("imagify", "develop")
        },
        "version",
    );
}

#[test]
fn a_version_the_build_would_refuse_is_refused_before_anything_starts() {
    let with_version = |version: &str| BuildFields {
        version: Some(version.into()),
        ..given("imagify", "develop")
    };
    let long = "9".repeat(65);
    for bad in ["5.1.0\"; touch x; \"", "1 0", long.as_str()] {
        let message = build_request(with_version(bad)).expect_err(bad);
        assert!(
            message.starts_with("apvm.installBuild(): `options.version` must use letters, digits"),
            "{message}"
        );
        assert!(message.contains(apvm_core::SAFE_VERSION_CHARS), "{message}");
    }
    // The typed value is shown, control characters escaped.
    let message = build_request(with_version("1\n\u{1b}")).expect_err("refused");
    assert!(
        !message.contains('\n') && !message.contains('\u{1b}'),
        "{message:?}"
    );
    // A huge value is echoed cut to the first characters, `…` marking the cut.
    let message = build_request(with_version(&"9".repeat(100_000))).expect_err("refused");
    let shown = format!(", got '{}…'", "9".repeat(apvm_sites::MAX_PRINTED_CHARS));
    assert!(message.ends_with(&shown), "{message}");
    assert!(message.len() < 300, "{message}");
    for good in ["5.1.0", "v5.1.0-beta.1+build_2"] {
        assert!(build_request(with_version(good)).is_ok(), "{good}");
    }
}

#[test]
fn install_flags_are_checked_as_install_checks_them_naming_this_call() {
    let flags = Flags {
        network: true,
        ..Flags::default()
    };
    assert_eq!(
        call_in(INSTALL_BUILD, Vec::new(), flags),
        Err("apvm.installBuild(): `options.network` needs `activate: true`".to_string())
    );
}

#[test]
fn the_operation_installs_the_declared_build_sources_with_the_flags() {
    let registry = ProjectRegistry::with_known_projects();
    let sources = declared(&registry, &request("backwpup", &["free", "pro-en"])).unwrap();
    let install = call_in(INSTALL_BUILD, Vec::new(), Flags::default()).unwrap();
    let operation = install.operation_of(sources);
    assert_eq!(operation.request.kind(), OperationKind::Install);
    assert!(!operation.dry_run);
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
    assert_eq!(slugs, ["backwpup", "backwpup-pro"]);
    assert!(
        sources
            .iter()
            .all(|source| matches!(source, PackageSource::Build { .. }))
    );
    assert_eq!(
        (policy, activate, health_check),
        (IfInstalled::Fail, None::<Activation>, true)
    );
}

#[test]
fn the_variant_rules_reject_invalid_arg_but_a_conflict_variant_conflict() {
    let registry = ProjectRegistry::with_known_projects();
    let code = |project: &str, variants: &[&str]| {
        coded(declared(&registry, &request(project, variants)).expect_err("refused"))
    };
    // Several variants, none given: refused, naming them.
    let (status, message) = code("backwpup", &[]);
    assert_eq!(status, "InvalidArg");
    assert!(
        message.contains("free") && message.contains("pro-en"),
        "{message}"
    );
    assert_eq!(code("backwpup", &["gold"]).0, "InvalidArg");
    assert_eq!(code("backwpup", &["free", "free"]).0, "InvalidArg");
    assert_eq!(code("no-such-project", &[]).0, "InvalidArg");
    // Two variants that install to one slug: a site holds one of them.
    let (status, message) = code("backwpup", &["pro-de", "pro-en"]);
    assert_eq!(status, "VariantConflict");
    assert!(message.contains("backwpup-pro"), "{message}");
    // Accepted: one source per variant; a project without variants needs none.
    let one = declared(&registry, &request("backwpup", &["pro-en"])).unwrap();
    assert_eq!(one.len(), 1);
    let rocket = declared(&registry, &request("wp-rocket", &[])).unwrap();
    assert_eq!(rocket.len(), 1);
}

/// A `ConfirmationRequired` core error naming `reasons`.
fn confirmation(reasons: Vec<BindConfirmation>) -> apvm_core::Error {
    DeployError::ConfirmationRequired { reasons }.into()
}

#[test]
fn a_reason_binding_adds_rejects_confirmation_required_naming_the_option() {
    let switch = BindConfirmation::NetworkSwitch {
        site: "blog".into(),
        sibling: Slug::new("b").expect("slug"),
    };
    let (code, message) = coded(core(&confirmation(vec![restore("shop", "a"), switch])));
    assert_eq!(code, "ConfirmationRequired");
    // Every added reason is named, and what applies it.
    assert!(
        message.contains("site 'shop' re-activates 'a' network-wide")
            && message.contains("site 'blog' switches 'b' off beyond itself"),
        "{message}"
    );
    assert!(message.contains("nothing was changed"), "{message}");
    assert!(
        message.ends_with("; nothing was changed. Pass `allowBindConfirmations: true` to apply it"),
        "{message}"
    );
    // Other core errors carry no such hint.
    let (_, message) = coded(core(&apvm_core::Error::Build("broke".into())));
    assert!(!message.contains("allowBindConfirmations"), "{message}");
}

#[test]
fn a_failure_s_log_code_is_the_snake_case_one_and_its_rejection_the_js_one() {
    let cases = [
        (
            Failure::Core(confirmation(vec![restore("shop", "a")])),
            "confirmation_required",
            "ConfirmationRequired",
        ),
        (
            Failure::Core(apvm_core::Error::Build("broke".into())),
            "build_failed",
            "GenericFailure",
        ),
        (
            Failure::Core(apvm_core::Error::ProjectNotFound("x".into())),
            "invalid_input",
            "InvalidArg",
        ),
        (
            Failure::Sites(apvm_sites::Error::InventoryChanged {
                path: "inventory.json".into(),
            }),
            "inventory_changed",
            "InventoryChanged",
        ),
    ];
    for (failure, log_code, js_code) in cases {
        assert_eq!(failure.code(), log_code, "{failure:?}");
        assert_eq!(coded(failure.rejection()).0, js_code, "{log_code}");
    }
}

#[test]
fn a_failure_is_noted_with_its_snake_case_code_and_the_rejection_s_message() {
    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let note = |line: &str| lines.borrow_mut().push(line.to_string());
    let failure = Failure::Core(confirmation(vec![restore("shop", "a")]));
    let (code, message) = coded(noted(failure, note));
    assert_eq!(code, "ConfirmationRequired");
    assert_eq!(
        lines.take(),
        [format!("failed: confirmation_required: {message}")]
    );
    let failure = Failure::Sites(apvm_sites::Error::InventoryChanged {
        path: "inventory.json".into(),
    });
    let (code, message) = coded(noted(failure, note));
    assert_eq!(code, "InventoryChanged");
    assert_eq!(
        lines.take(),
        [format!("failed: inventory_changed: {message}")]
    );
}

#[test]
fn core_errors_keep_their_js_code() {
    let (code, _) = coded(core(&apvm_core::Error::ProjectNotFound("x".into())));
    assert_eq!(code, "InvalidArg");
    let (code, message) = coded(core(&apvm_core::Error::Build("broke".into())));
    assert_eq!(code, "GenericFailure");
    assert!(message.contains("broke"), "{message}");
}

#[test]
fn a_fork_pr_rejects_with_its_code_and_details() {
    // No option approves one here: the caller branches on the same code and
    // properties as `build()`'s, and the run log records a failed build.
    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let note = |line: &str| lines.borrow_mut().push(line.to_string());
    let fork = || apvm_core::Error::ForkNotApproved {
        pr: 7,
        head_repo: Some("someone/r".into()),
        head_label: None,
        commit: None,
    };
    let error = fork();
    let rejection = noted(Failure::Core(fork()), note);
    let Rejection::Coded {
        code,
        message,
        props,
    } = rejection
    else {
        panic!("a coded rejection, got {rejection:?}");
    };
    assert_eq!(code, "ForkNotApproved");
    assert_eq!(message, error.to_string());
    assert_eq!(props, crate::error::core_error_props(&error));
    assert_eq!(lines.take(), [format!("failed: build_failed: {message}")]);
}

#[test]
fn built_packages_are_logged_as_the_build_s() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alpha.zip");
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file("alpha/alpha.php", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(
        &mut writer,
        b"<?php\n/*\n * Plugin Name: alpha\n * Version: 1.0\n */\n",
    )
    .unwrap();
    std::fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();
    let hints = ProjectRegistry::with_known_projects()
        .plugin_hints()
        .unwrap();
    let package = apvm_sites::PluginPackage::inspect(&path, &hints).unwrap();
    let inputs = RunInputs::built(std::slice::from_ref(&package));
    assert_eq!(inputs.packages.len(), 1);
    assert_eq!(inputs.log.len(), 1);
    assert!(
        inputs.log[0].starts_with("package 1: build "),
        "{}",
        inputs.log[0]
    );
    // A zip's line names its index instead.
    let zips = RunInputs::of(std::slice::from_ref(&package));
    assert!(
        zips.log[0].starts_with("package 1: zips[0] "),
        "{}",
        zips.log[0]
    );
}

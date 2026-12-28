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
use apvm_core::build::BuildContext;
use apvm_core::build::plugins::{BuildArtifact, Builder};
use apvm_core::build::progress::BuildStep;
use apvm_core::projects::Project;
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
    let message = build_request(with_version("1+APVM-x")).expect_err("reserved");
    assert_eq!(
        message,
        "apvm.installBuild(): `options.version` is reserved: '+apvm-' marks what apvm itself \
         keeps in its cache, got '1+APVM-x'"
    );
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

/// Cannot be built on this platform, as Imagify on Windows.
struct Elsewhere;

impl Builder for Elsewhere {
    fn plugin_slug(&self, _: Option<&str>) -> Option<&'static str> {
        Some("elsewhere")
    }
    fn ensure_platform_supported(&self) -> apvm_core::Result<()> {
        Err(apvm_core::Error::PlatformUnsupported {
            project: "elsewhere".into(),
            platform: "here".into(),
            reason: "Build it elsewhere.".into(),
        })
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        Vec::new()
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        Vec::new()
    }
    fn artifacts(
        &self,
        _: &BuildContext,
        _: &str,
        _: &[&str],
    ) -> apvm_core::Result<Vec<BuildArtifact>> {
        Ok(Vec::new())
    }
}

/// [`declared`] comes before the first contact with a site.
#[test]
fn a_build_this_platform_cannot_do_is_refused_with_the_declaration() {
    let mut registry = ProjectRegistry::new();
    registry.register(Project {
        name: "elsewhere".into(),
        repo_url: "https://example.test/o/elsewhere.git".into(),
        owner: "o".into(),
        repo: "elsewhere".into(),
        default_branch: "main".into(),
        is_private: false,
        has_releases: true,
        builder: Box::new(Elsewhere),
    });
    let build = |git_ref: &str| BuildPackageRequest::new("elsewhere", git_ref);
    let (status, message) = coded(declared(&registry, &build("main")).expect_err("refused"));
    assert_eq!(status, "GenericFailure");
    assert_eq!(
        message,
        "Building 'elsewhere' is not supported on here.\nBuild it elsewhere."
    );
    let download = declared(&registry, &build("release:v1.0.0"));
    assert_eq!(download.expect("a download").len(), 1);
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
    // The caller branches on the same code and properties as `build()`'s,
    // the message says how to approve it here, and the run log records the
    // refusal.
    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let note = |line: &str| lines.borrow_mut().push(line.to_string());
    let fork = || apvm_core::Error::ForkNotApproved {
        pr: 7,
        head_repo: Some("someone/r".into()),
        head_label: None,
        commit: None,
        in_container: false,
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
    assert_eq!(
        message,
        format!("{error}. Only `trustFork: true` approves it (in `installBuild()`)")
    );
    assert_eq!(props, crate::error::core_error_props(&error));
    assert_eq!(lines.take(), [format!("failed: not_approved: {message}")]);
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
    let hash = format!(" sha256 {}", package.sha256());
    assert!(inputs.log[0].ends_with(&hash), "{}", inputs.log[0]);
    // A licensed one: its key could be guessed from the hash. Only the log
    // leaves it out.
    let licensed = RunInputs::built(&[package.clone().holding_secret()]);
    assert_eq!(format!("{}{hash}", licensed.log[0]), inputs.log[0]);
    assert_eq!(licensed.packages, inputs.packages);
    assert_eq!(licensed.packages[0].sha256, package.sha256());
    // A zip's line names its index instead.
    let zips = RunInputs::of(std::slice::from_ref(&package));
    assert!(
        zips.log[0].starts_with("package 1: zips[0] "),
        "{}",
        zips.log[0]
    );
}

/// Origin options with `approvedForkCommit` and `trustFork` as given.
fn origin(commit: Option<&str>, trust: Option<bool>) -> OriginFields {
    OriginFields {
        approved_fork_commit: commit.map(str::to_string),
        trust_fork: trust,
        ..OriginFields::default()
    }
}

#[test]
fn the_fork_approval_options_map_as_build_s() {
    let sha = "c".repeat(40);
    let base = || {
        BuildPackageRequest::new("wp-rocket", "pr:7")
            .version(Some("3.1".into()))
            .no_cache(true)
    };
    let approval = |fields: OriginFields| fields.apply(base()).map(|r| r.fork_approval);
    assert_eq!(
        approval(OriginFields::default()),
        Ok(apvm_core::ForkApproval::Deny)
    );
    assert_eq!(
        approval(origin(None, Some(false))),
        Ok(apvm_core::ForkApproval::Deny)
    );
    assert_eq!(
        approval(origin(None, Some(true))),
        Ok(apvm_core::ForkApproval::Any)
    );
    assert_eq!(
        approval(origin(Some(&sha), None)),
        Ok(apvm_core::ForkApproval::Commit(sha.clone()))
    );
    assert_eq!(
        approval(origin(Some(&sha), Some(false))),
        Ok(apvm_core::ForkApproval::Commit(sha.clone()))
    );
    // Passed through unchecked (the core matches the full head SHA only).
    assert_eq!(
        approval(origin(Some("abc"), None)),
        Ok(apvm_core::ForkApproval::Commit("abc".into()))
    );
    // Only the approval changes: the rest of the request is kept.
    assert_eq!(
        origin(None, Some(true)).apply(base()),
        Ok(base().fork_approval(apvm_core::ForkApproval::Any))
    );
}

#[test]
fn both_fork_approvals_are_refused_naming_the_call() {
    let message = origin(Some(&"c".repeat(40)), Some(true))
        .apply(BuildPackageRequest::new("wp-rocket", "pr:7"))
        .expect_err("both refused");
    assert!(message.starts_with("apvm.installBuild(): "), "{message}");
    assert!(message.contains("cannot be combined"), "{message}");
    assert!(
        message.contains("approvedForkCommit") && message.contains("trustFork: true"),
        "{message}"
    );
}

#[test]
fn the_approval_options_are_this_call_s_keys() {
    let all = keys();
    assert!(all.contains(&"approvedForkCommit"));
    assert!(all.contains(&"trustFork"));
    // install() has no approval: it installs zips, builds nothing.
    assert!(!KEYS.contains(&"approvedForkCommit") && !KEYS.contains(&"trustFork"));
}

#[test]
fn an_approval_rejection_says_how_to_approve_it_with_this_call() {
    let known = apvm_core::Error::ForkNotApproved {
        pr: 7,
        head_repo: Some("someone/r".into()),
        head_label: Some("someone:x".into()),
        commit: Some("c".repeat(40)),
        in_container: false,
    };
    let rejection = core(&known);
    let Rejection::Coded {
        code,
        message,
        props,
    } = rejection
    else {
        panic!("a coded rejection, got {rejection:?}");
    };
    assert_eq!(code, "ForkNotApproved");
    assert_eq!(
        message,
        format!(
            "{known}. To build it, retry `installBuild()` with `approvedForkCommit` set to \
             `err.commit` (this commit only) or `trustFork: true` (any commit)"
        )
    );
    assert_eq!(props, crate::error::core_error_props(&known));
    // A stale approval keeps its code and properties, and names where the
    // current commit is when known.
    let stale = |current: Option<String>| apvm_core::Error::ForkApprovalStale {
        pr: 7,
        approved: "a".repeat(40),
        current,
    };
    let now = stale(Some("c".repeat(40)));
    let rejection = core(&now);
    let Rejection::Coded {
        code,
        message,
        props,
    } = rejection
    else {
        panic!("a coded rejection, got {rejection:?}");
    };
    assert_eq!(code, "ForkApprovalStale");
    assert_eq!(message, format!("{now} (`err.current`)"));
    assert_eq!(props, crate::error::core_error_props(&now));
    let unknown = stale(None);
    assert_eq!(core(&unknown), Rejection::core(&unknown));
    // Other errors get no approval hint.
    assert_eq!(retry_hint(&apvm_core::Error::Build("broke".into())), None);
}

#[test]
fn a_build_stopped_at_a_limit_says_how_to_give_it_longer() {
    for (step, option) in [
        (Some("npm ci".to_string()), "buildStepTimeoutMs"),
        (None, "buildTimeoutMs"),
    ] {
        let limit = std::time::Duration::from_secs(1800);
        let err = apvm_core::Error::BuildTimedOut { limit, step };
        let told = err.to_string();
        let lines = std::cell::RefCell::new(Vec::new());
        let noted = noted(Failure::Core(err), |line| {
            lines.borrow_mut().push(line.to_string());
        });
        let Rejection::Coded { code, message, .. } = noted else {
            panic!("a coded rejection");
        };
        assert_eq!(code, "BuildTimedOut");
        assert!(
            message.contains("did not finish within 30 min"),
            "{message}"
        );
        assert_eq!(
            message,
            format!(
                "{told}. To give it longer, raise the option `{option}` (milliseconds) of \
                 `installBuild()`"
            )
        );
        assert_eq!(
            lines.into_inner(),
            [format!("failed: build_timed_out: {message}")]
        );
    }
}

#[test]
fn a_build_stopped_at_the_longest_limit_gets_no_advice() {
    for step in [Some("npm ci".to_string()), None] {
        let limit = std::time::Duration::from_secs(24 * 60 * 60);
        let err = apvm_core::Error::BuildTimedOut { limit, step };
        assert_eq!(retry_hint(&err), None);
        assert_eq!(core(&err), Rejection::core(&err));
    }
}

#[test]
fn the_time_limits_are_whole_milliseconds_up_to_a_day_each_its_default_when_absent() {
    let defaults = BuildLimits::default();
    let millis = |ms| Some(std::time::Duration::from_millis(ms));
    assert_eq!(install_limits(None, None), Ok(defaults));
    for (given, limit) in [(1.0, 1), (1_500.0, 1_500), (86_400_000.0, 86_400_000)] {
        assert_eq!(
            install_limits(Some(given), None),
            Ok(BuildLimits {
                build: millis(limit),
                ..defaults
            })
        );
        assert_eq!(
            install_limits(None, Some(given)),
            Ok(BuildLimits {
                step: millis(limit),
                ..defaults
            })
        );
    }
    // Both; a step limit above the build's is fine.
    assert_eq!(
        install_limits(Some(1.0), Some(86_400_000.0)),
        Ok(BuildLimits {
            build: millis(1),
            step: millis(86_400_000),
        })
    );
}

#[test]
fn a_time_limit_out_of_range_is_refused_naming_the_call_and_the_option() {
    for (value, shown) in [
        (0.0, "0"),
        (-1.0, "-1"),
        (1.5, "1.5"),
        (f64::NAN, "NaN"),
        (f64::INFINITY, "Infinity"),
        (86_400_001.0, "86400001"),
        // As a 32-bit integer this would wrap to 1.
        (4_294_967_297.0, "4294967297"),
    ] {
        let refused = |option: &str| {
            Err(format!(
                "apvm.installBuild(): `{option}` must be a whole number of milliseconds from 1 \
                 to 86400000 (24 h), got {shown}"
            ))
        };
        assert_eq!(install_limits(Some(value), None), refused("buildTimeoutMs"));
        assert_eq!(
            install_limits(None, Some(value)),
            refused("buildStepTimeoutMs")
        );
    }
}

#[test]
fn the_time_limits_are_this_call_s_keys() {
    let all = keys();
    for key in [INSTALL_LIMITS.build, INSTALL_LIMITS.step] {
        assert!(all.contains(&key), "{key}");
        // install() builds nothing.
        assert!(!KEYS.contains(&key), "{key}");
    }
    // build()'s names are not this call's: they would read as the install's.
    assert!(!all.contains(&"timeoutMs") && !all.contains(&"stepTimeoutMs"));
}

#[test]
fn a_source_repo_rejection_says_how_to_approve_it_with_this_call() {
    let not_trusted = |commit: Option<String>| apvm_core::Error::SourceRepoNotTrusted {
        repo: "someone/wp-rocket".into(),
        reference: "pr:1".into(),
        commit,
        in_container: false,
    };
    let stale = |current: Option<String>| apvm_core::Error::SourceRepoApprovalStale {
        repo: "someone/wp-rocket".into(),
        approved: "a".repeat(40),
        current,
    };
    let sha = || Some("c".repeat(40));
    let cases = [
        (
            not_trusted(sha()),
            "SourceRepoNotTrusted",
            ": retry `installBuild()` with `approvedForkCommit` set to `err.commit` \
             (this commit only) or `trustFork: true` (any commit)",
        ),
        (
            not_trusted(None),
            "SourceRepoNotTrusted",
            " (`trustFork: true` in `installBuild()`)",
        ),
        (stale(sha()), "SourceRepoApprovalStale", " (`err.current`)"),
        (
            stale(None),
            "SourceRepoApprovalStale",
            " (`trustFork: true` in `installBuild()`)",
        ),
    ];
    for (error, js_code, hint) in cases {
        let rejection = core(&error);
        let Rejection::Coded {
            code,
            message,
            props,
        } = rejection
        else {
            panic!("a coded rejection, got {rejection:?}");
        };
        assert_eq!(code, js_code, "{error}");
        assert_eq!(message, format!("{error}{hint}"));
        assert_eq!(props, crate::error::core_error_props(&error));
        // The run log records it as not approved.
        assert_eq!(Failure::Core(error).code(), "not_approved");
    }
}

/// Origin options with `repoPath` and `includeUncommitted` as given.
fn local(path: Option<&str>, uncommitted: Option<bool>) -> OriginFields {
    OriginFields {
        repo_path: path.map(str::to_string),
        include_uncommitted: uncommitted,
        ..OriginFields::default()
    }
}

/// An absolute path on this platform.
#[cfg(windows)]
const ABS: &str = r"C:\src\wp-rocket";
/// An absolute path on this platform.
#[cfg(not(windows))]
const ABS: &str = "/src/wp-rocket";

#[test]
fn the_local_repository_options_map_as_build_s() {
    let base = || BuildPackageRequest::new("wp-rocket", "HEAD").no_cache(true);
    let source = |fields: OriginFields| fields.apply(base()).map(|r| r.local);
    assert_eq!(source(OriginFields::default()), Ok(None));
    // `includeUncommitted: false` alone is the default, not a refusal.
    assert_eq!(source(local(None, Some(false))), Ok(None));
    assert_eq!(
        source(local(Some(ABS), None)),
        Ok(Some(apvm_core::LocalSource::new(ABS)))
    );
    assert_eq!(
        source(local(Some(ABS), Some(false))),
        Ok(Some(apvm_core::LocalSource::new(ABS)))
    );
    assert_eq!(
        source(local(Some(ABS), Some(true))),
        Ok(Some(apvm_core::LocalSource::new(ABS).uncommitted(true)))
    );
    // Only the source changes: the rest of the request is kept, and the
    // path is not opened (a missing directory passes: the build opens it).
    assert_eq!(
        local(Some(ABS), None).apply(base()),
        Ok(base().local(Some(apvm_core::LocalSource::new(ABS))))
    );
}

#[test]
fn a_local_repository_combines_with_an_approval() {
    let sha = "c".repeat(40);
    let fields = OriginFields {
        approved_fork_commit: Some(sha.clone()),
        ..local(Some(ABS), Some(true))
    };
    let request = fields
        .apply(BuildPackageRequest::new("wp-rocket", "HEAD"))
        .unwrap();
    assert_eq!(request.fork_approval, apvm_core::ForkApproval::Commit(sha));
    assert_eq!(
        request.local,
        Some(apvm_core::LocalSource::new(ABS).uncommitted(true))
    );
}

#[test]
fn a_bad_local_repository_option_is_refused_naming_the_call() {
    let refused = |fields: OriginFields, needle: &str| {
        let message = fields
            .apply(BuildPackageRequest::new("wp-rocket", "HEAD"))
            .expect_err("refused");
        assert!(message.starts_with("apvm.installBuild(): "), "{message}");
        assert!(message.contains(needle), "{message}");
    };
    refused(
        local(Some("wp-rocket"), None),
        "`repoPath` must be an absolute path",
    );
    refused(local(Some(""), None), "`repoPath` must be an absolute path");
    refused(
        local(Some("./x"), Some(true)),
        "`repoPath` must be an absolute path",
    );
    refused(
        local(None, Some(true)),
        "`includeUncommitted: true` requires `repoPath`",
    );
    // The path is the caller's own: never echoed.
    let message = local(Some("secret-dir"), None)
        .apply(BuildPackageRequest::new("wp-rocket", "HEAD"))
        .expect_err("refused");
    assert!(!message.contains("secret-dir"), "{message}");
}

#[test]
fn the_local_repository_options_are_this_call_s_keys() {
    let all = keys();
    assert!(all.contains(&"repoPath"));
    assert!(all.contains(&"includeUncommitted"));
    // install() builds nothing: no local repository.
    assert!(!KEYS.contains(&"repoPath") && !KEYS.contains(&"includeUncommitted"));
}

/// Origin options with `fromRepo` and `repoPath` as given.
fn other(from_repo: &str, path: Option<&str>) -> OriginFields {
    OriginFields {
        from_repo: Some(from_repo.to_string()),
        ..local(path, None)
    }
}

#[test]
fn the_other_repository_option_maps_as_build_s() {
    let base = |git_ref: &str| BuildPackageRequest::new("wp-rocket", git_ref).no_cache(true);
    let request = other("Owner/Repo.git", None).apply(base("pr:7")).unwrap();
    assert_eq!(
        request
            .from_repo
            .as_ref()
            .map(|repo| repo.full_name())
            .as_deref(),
        Some("Owner/Repo")
    );
    // Only the source changes, and the approval applies to it too.
    let parsed = apvm_core::git::GitHubRepo::parse("Owner/Repo").ok();
    assert_eq!(request, base("pr:7").from_repo(parsed));
    let approved = OriginFields {
        trust_fork: Some(true),
        ..other("o/r", None)
    };
    let request = approved.apply(base("branch:x")).unwrap();
    assert_eq!(request.fork_approval, apvm_core::ForkApproval::Any);
    assert!(request.from_repo.is_some());
    assert_eq!(
        OriginFields::default()
            .apply(base("pr:7"))
            .unwrap()
            .from_repo,
        None
    );
}

#[test]
fn a_bad_other_repository_option_is_refused_naming_the_call() {
    let refused = |fields: OriginFields, git_ref: &str, needle: &str| {
        let message = fields
            .apply(BuildPackageRequest::new("wp-rocket", git_ref))
            .expect_err("refused");
        assert!(message.starts_with("apvm.installBuild(): "), "{message}");
        assert!(message.contains(needle), "{message}");
    };
    refused(
        other("o", None),
        "pr:1",
        "`fromRepo`: Invalid repository 'o'",
    );
    refused(
        other("git@github.com:o/r.git", None),
        "pr:1",
        "`fromRepo`: Invalid repository",
    );
    refused(
        other("o/r", Some(ABS)),
        "pr:1",
        "`fromRepo` and `repoPath` cannot be combined",
    );
    // The conflict is reported before the path, as `build()` does: a path
    // relative on every platform.
    refused(
        other("o/r", Some("wp-rocket")),
        "pr:1",
        "`fromRepo` and `repoPath` cannot be combined",
    );
    // The release is refused from the request's reference, before any site.
    refused(
        other("o/r", None),
        "release:latest-stable",
        "can't build a `release:` `gitRef`",
    );
    refused(other("o/r", None), "Release:5.0", "`release:`");
}

#[test]
fn the_other_repository_option_is_this_call_s_key() {
    assert!(keys().contains(&"fromRepo"));
    // install() builds nothing: no other repository.
    assert!(!KEYS.contains(&"fromRepo"));
}

#[test]
fn the_project_s_own_repository_is_refused_naming_the_option() {
    let own = apvm_core::Error::InvalidSourceRepo(format!(
        "Repository 'wp-media/wp-rocket' is the wp-rocket project's own repository: {}",
        apvm_core::DROP_FROM_REPO_ADVICE
    ));
    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let note = |line: &str| lines.borrow_mut().push(line.to_string());
    let rejection = noted(Failure::Core(own), note);
    let Rejection::Coded { code, message, .. } = rejection else {
        panic!("a coded rejection, got {rejection:?}");
    };
    assert_eq!(code, "InvalidArg");
    assert!(
        message.contains("drop `fromRepo` to build from it"),
        "{message}"
    );
    assert!(!message.contains("--from-repo"), "{message}");
    assert_eq!(
        lines.into_inner(),
        [format!("failed: invalid_input: {message}")]
    );
}

#[test]
fn a_local_repository_rejection_keeps_its_code_and_says_how_to_approve() {
    let sha = "c".repeat(40);
    let untrusted = apvm_core::Error::LocalRepoNotTrusted {
        path: std::path::PathBuf::from(ABS),
        origin: None,
        reason: Box::new(apvm_core::git::UntrustedReason::NoOrigin),
        commit: sha.clone(),
        in_container: false,
    };
    let stale = apvm_core::Error::LocalApprovalStale {
        path: std::path::PathBuf::from(ABS),
        approved: "a".repeat(40),
        current: sha,
    };
    let cases = [
        (
            untrusted,
            "LocalRepoNotTrusted",
            ". To build it, retry `installBuild()` with `approvedForkCommit` set to \
             `err.commit` (this commit only) or `trustFork: true` (any commit)",
        ),
        (
            stale,
            "LocalApprovalStale",
            ". To build the new commit, review it and retry `installBuild()` with \
             `approvedForkCommit` set to `err.current`",
        ),
    ];
    for (error, js_code, hint) in cases {
        let rejection = core(&error);
        let Rejection::Coded {
            code,
            message,
            props,
        } = rejection
        else {
            panic!("a coded rejection, got {rejection:?}");
        };
        assert_eq!(code, js_code, "{error}");
        assert_eq!(message, format!("{error}{hint}"));
        assert_eq!(props, crate::error::core_error_props(&error));
        assert_eq!(Failure::Core(error).code(), "not_approved");
    }
}

#[test]
fn an_unusable_local_repository_rejects_invalid_arg_noted_invalid_input() {
    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let note = |line: &str| lines.borrow_mut().push(line.to_string());
    let unusable = || apvm_core::Error::LocalRepo {
        path: std::path::PathBuf::from(ABS),
        reason: "not a directory".into(),
    };
    let (code, message) = coded(noted(Failure::Core(unusable()), note));
    assert_eq!(code, "InvalidArg");
    // No approval hint: approving does not fix a path.
    assert_eq!(message, unusable().to_string());
    assert_eq!(lines.take(), [format!("failed: invalid_input: {message}")]);
}

/// A call that builds `project`.
fn call_of(project: &str) -> InstallBuildCall {
    InstallBuildCall {
        build: BuildPackageRequest::new(project, "develop"),
        install: call_in(INSTALL_BUILD, Vec::new(), Flags::default()).unwrap(),
        allow_bind_confirmations: false,
    }
}

/// An instance whose cache is `cache`, off.
fn instance(cache: &std::path::Path) -> apvm_core::Apvm {
    let config = apvm_config::Config::new(cache.to_path_buf()).set_cache_enabled(false);
    apvm_core::Apvm::new(config).unwrap()
}

/// The license `reseller`, whose key is `fakekey1`.
fn reseller() -> License {
    License::new("reseller", "qa@example.test", "fakekey1").unwrap()
}

// An instance needs a runtime.
#[tokio::test]
async fn a_call_gets_its_license_and_hides_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let apvm = instance(&dir.path().join("cache"));
    let call = licensed(&apvm, call_of("wp-rocket"), Some(reseller())).unwrap();
    assert_eq!(call.build.license, Some(reseller()));
    let shown = format!("{call:?}");
    assert!(!shown.contains("fakekey1"), "{shown}");
    assert!(!shown.contains("example.test"), "{shown}");
    // Without a license, the call as given.
    let plain = call_of("imagify");
    assert_eq!(licensed(&apvm, plain.clone(), None).unwrap(), plain);
}

// An instance needs a runtime.
#[tokio::test]
async fn a_license_the_call_cannot_use_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let refusal = |cache: &std::path::Path, project: &str| {
        coded(licensed(&instance(cache), call_of(project), Some(reseller())).unwrap_err())
    };
    assert_eq!(
        refusal(&dir.path().join("cache"), "imagify"),
        (
            "InvalidArg".to_string(),
            "'imagify' takes no license: only wp-rocket does".to_string()
        )
    );
    // The package is built in the temporary directory: not in the cache.
    let (code, message) = refusal(&std::env::temp_dir(), "wp-rocket");
    assert_eq!(code, "InvalidArg");
    assert!(
        message.contains("a zip with a license must not get into the cache"),
        "{message}"
    );
}

#[test]
fn every_text_beside_the_license_is_checked_but_a_known_project() {
    let registry = ProjectRegistry::with_known_projects();
    let split = |texts: &[(&str, &str)]| {
        let texts = texts
            .iter()
            .map(|(path, text)| (format!("options.{path}"), (*text).to_string()));
        split_license(texts.collect(), &registry)
    };
    assert_eq!(split(&[("project", "wp-rocket"), ("gitRef", "pr:1")]), None);
    let options = [
        ("project", "wp-rocket"),
        ("license", "reseller"),
        ("variants", "a"),
        ("variants", "b"),
    ];
    let variants = [
        Given::option("options.variants", "a"),
        Given::option("options.variants", "b"),
    ];
    assert_eq!(
        split(&options),
        Some(("reseller".to_string(), variants.to_vec()))
    );
    assert_eq!(
        split(&[("project", "nope"), ("license", "")]),
        Some((
            String::new(),
            vec![Given::option("options.project", "nope")]
        ))
    );
}

#[test]
fn the_license_option_is_this_call_s_key() {
    assert!(keys().contains(&"license"));
}

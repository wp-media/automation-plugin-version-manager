//! `apvm wp install`: arguments → request, options and run (zips, a
//! build's source arguments, both); clap's refusals; zip inspection
//! (refusals named by file); how packages are
//! listed (variant, version, warnings, escaping; `--json` keeps stdout
//! clean).

use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;
use std::time::Duration;

use apvm_sites::Targets;
use apvm_sites::ops::model::PlanOptions;
use clap::Parser;
use clap::error::ErrorKind;
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::remote::tests::block_on;
use crate::commands::wp::lifecycle::fixtures::hints;

/// `apvm wp install` alone.
#[derive(Parser, Debug)]
struct Cli {
    /// The command.
    #[command(flatten)]
    args: InstallArgs,
}

/// Parse `args` (after `install`).
pub(super) fn parse(args: &[&str]) -> Result<InstallArgs, clap::Error> {
    let argv = std::iter::once("install").chain(args.iter().copied());
    Cli::try_parse_from(argv).map(|cli| cli.args)
}

/// Write `name` in `dir`: a zip of `files` (`(entry, content)`).
pub(super) fn zip_file(dir: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (entry, content) in files {
        writer
            .start_file(*entry, SimpleFileOptions::default())
            .expect("entry");
        writer.write_all(content.as_bytes()).expect("content");
    }
    let path = dir.join(name);
    std::fs::write(&path, writer.finish().expect("zip").into_inner()).expect("write");
    path
}

/// A zip file name a terminal must not take as is: U+202E (right-to-left
/// override) reorders the text after it; on Unix also ESC, a C0 control
/// that Windows refuses in file names (os error 123).
#[cfg(unix)]
const HOSTILE_ZIP: &str = "odd\u{1b}\u{202e}.zip";
/// See the Unix constant: U+202E alone, which Windows file names accept.
#[cfg(not(unix))]
const HOSTILE_ZIP: &str = "odd\u{202e}.zip";

/// A plugin main file's text with `Version: <version>`.
pub(super) fn main_php(name: &str, version: &str) -> String {
    format!("<?php\n/**\n * Plugin Name: {name}\n * Version: {version}\n */\n")
}

/// `alpha.zip` (alpha 1.0.0) in `dir`.
fn alpha(dir: &Path) -> PathBuf {
    zip_file(
        dir,
        "alpha.zip",
        &[("alpha/alpha.php", &main_php("Alpha", "1.0.0"))],
    )
}

/// The inspected zips at `paths`.
fn inspected(paths: &[PathBuf]) -> Vec<PluginPackage> {
    block_on(staging::inspect_all(paths, &hints())).expect("inspected")
}

/// A build context whose instance is never made: `made` records a try.
fn context_recording(made: &Rc<Cell<bool>>) -> BuildContext {
    let made = Rc::clone(made);
    BuildContext {
        licenses: PathBuf::from("no licenses"),
        // Read only for a license.
        cache_dir: Box::new(|| Err(Failure::Usage("no config in tests".into()))),
        containers: Box::new(|| Ok(ContainerSettings::default())),
        is_inside: || false,
        recommend: |_, _| Advisor::warn_only(),
        connect: Box::new(move || {
            made.set(true);
            Box::pin(async { Err(Failure::Usage("no apvm in tests".into())) })
        }),
        verbose: false,
    }
}

#[test]
fn defaults_install_failing_where_installed_without_activating() {
    let dir = TempDir::new().expect("dir");
    let zip = alpha(dir.path());
    let args = parse(&["-s", "shop", "--zip", zip.to_str().unwrap()]).unwrap();
    let job = args.job(inspected(std::slice::from_ref(&zip)), Vec::new());
    let OperationRequest::Install {
        sources,
        policy,
        activate,
        health_check,
    } = &job.request
    else {
        panic!("an install: {:?}", job.request);
    };
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].slug().unwrap().as_str(), "alpha");
    assert_eq!(*policy, IfInstalled::Fail);
    assert_eq!(*activate, None);
    assert!(*health_check);
    assert_eq!(job.options, PlanOptions::default());
    assert_eq!(job.targets, Targets::new().with_sites(["shop"]));
    assert!(!job.run.dry_run && !job.run.yes && !job.run.json);
    assert_eq!(job.run.lock_wait, Duration::from_secs(60));
    assert_eq!(job.flags, INSTALL_FLAGS);
}

#[test]
fn every_flag_reaches_the_request_options_and_run() {
    let args = parse(&[
        "-g",
        "qa",
        "--zip",
        "a.zip",
        "--zip",
        "b.zip",
        "--if-installed",
        "reinstall",
        "--activate",
        "--network",
        "--keep-siblings",
        "--no-health-check",
        "--allow-file-mods",
        "--dry-run",
        "-y",
        "--json",
        "-j",
        "2",
        "--lock-wait",
        "5",
    ])
    .unwrap();
    assert_eq!(args.zips, [PathBuf::from("a.zip"), PathBuf::from("b.zip")]);
    let job = args.job(Vec::new(), Vec::new());
    assert_eq!(
        job.request,
        OperationRequest::Install {
            sources: Vec::new(),
            policy: IfInstalled::Reinstall,
            activate: Some(Activation {
                network: true,
                keep_siblings: true,
            }),
            health_check: false,
        }
    );
    assert!(job.options.allow_file_mods);
    assert_eq!(job.targets, Targets::new().with_groups(["qa"]));
    assert!(job.run.dry_run && job.run.yes && job.run.json);
    assert_eq!(job.run.jobs.get(), 2);
    assert_eq!(job.run.lock_wait, Duration::from_secs(5));
}

#[test]
fn each_policy_and_force_map_to_the_librarys() {
    let policy = |extra: &[&str]| {
        let args: Vec<&str> = ["-s", "shop", "--zip", "a.zip"]
            .into_iter()
            .chain(extra.iter().copied())
            .collect();
        parse(&args).unwrap().policy()
    };
    assert_eq!(policy(&[]), IfInstalled::Fail);
    assert_eq!(policy(&["--if-installed", "fail"]), IfInstalled::Fail);
    assert_eq!(policy(&["--if-installed", "skip"]), IfInstalled::Skip);
    assert_eq!(policy(&["--if-installed", "replace"]), IfInstalled::Replace);
    assert_eq!(
        policy(&["--if-installed", "reinstall"]),
        IfInstalled::Reinstall
    );
    assert_eq!(policy(&["--force"]), IfInstalled::Replace);
}

#[test]
fn clap_refuses_missing_sources_conflicts_and_other_verbs_flags() {
    let refused = |args: &[&str], kind: ErrorKind| {
        let error = parse(args).unwrap_err();
        assert_eq!(error.kind(), kind, "{args:?}: {error}");
        assert_eq!(error.exit_code(), 2, "{args:?}");
        error.to_string()
    };
    let text = refused(&["-s", "shop"], ErrorKind::MissingRequiredArgument);
    assert!(text.contains("--zip <FILE>"), "{text}");
    refused(&["--zip", "a.zip"], ErrorKind::MissingRequiredArgument);
    refused(
        &[
            "-s",
            "shop",
            "--zip",
            "a.zip",
            "--force",
            "--if-installed",
            "skip",
        ],
        ErrorKind::ArgumentConflict,
    );
    refused(
        &["-s", "shop", "--zip", "a.zip", "--if-installed", "update"],
        ErrorKind::InvalidValue,
    );
    for flag in ["--network", "--keep-siblings"] {
        let text = refused(
            &["-s", "shop", "--zip", "a.zip", flag],
            ErrorKind::MissingRequiredArgument,
        );
        assert!(text.contains("--activate"), "{flag}: {text}");
    }
    // Plugins are chosen by the sources: a lone word is a build's
    // <PLUGIN> (P8.6), so it needs its <GIT_REF>; no --project, no
    // --no-load.
    let text = refused(
        &["-s", "shop", "--zip", "a.zip", "akismet"],
        ErrorKind::MissingRequiredArgument,
    );
    assert!(text.contains("<GIT_REF>"), "{text}");
    for flag in ["--project", "--no-load", "--all"] {
        refused(
            &["-s", "shop", "--zip", "a.zip", flag],
            ErrorKind::UnknownArgument,
        );
    }
}

#[test]
fn zips_are_inspected_in_order_and_a_refused_one_is_named() {
    let dir = TempDir::new().expect("dir");
    let beta = zip_file(
        dir.path(),
        "beta.zip",
        &[("beta/beta.php", &main_php("Beta", "2.0"))],
    );
    let packages = inspected(&[beta.clone(), alpha(dir.path())]);
    let slugs: Vec<&str> = packages.iter().map(PluginPackage::slug).collect();
    assert_eq!(slugs, ["beta", "alpha"]);
    // Two top-level folders: refused, naming the file; nothing else runs.
    let bad = zip_file(
        dir.path(),
        "two.zip",
        &[
            ("a/a.php", &main_php("A", "1")),
            ("b/b.php", &main_php("B", "1")),
        ],
    );
    let failure =
        Failure::from(block_on(staging::inspect_all(&[beta, bad.clone()], &hints())).unwrap_err());
    assert_eq!(
        (failure.exit_code(), failure.code()),
        (1, "package_invalid")
    );
    assert!(
        failure.to_string().contains(bad.to_str().unwrap()),
        "{failure}"
    );
    // A missing file too.
    let missing = dir.path().join("missing.zip");
    let failure = Failure::from(block_on(staging::inspect_all(&[missing], &hints())).unwrap_err());
    assert_eq!(failure.code(), "package_invalid");
}

#[test]
fn packages_are_listed_with_variant_version_file_and_warnings() {
    let dir = TempDir::new().expect("dir");
    let pro_en = zip_file(
        dir.path(),
        "pro.zip",
        &[
            (
                "backwpup-pro/backwpup.php",
                &main_php("BackWPup Pro", "5.7.7"),
            ),
            (
                "backwpup-pro/inc/Pro/License/License.php",
                "<?php $u = 'https://backwpup.com/';\n",
            ),
        ],
    );
    let unmarked = zip_file(
        dir.path(),
        HOSTILE_ZIP,
        &[
            (
                "backwpup-pro/backwpup.php",
                "<?php\n/* Plugin Name: Pro */\n",
            ),
            (
                "backwpup-pro/other.php",
                "<?php\n/* Plugin Name: Other */\n",
            ),
        ],
    );
    let packages = inspected(&[alpha(dir.path()), pro_en.clone(), unmarked.clone()]);
    let text = packages_text(&packages);
    let alpha_file = dir.path().join("alpha.zip").display().to_string();
    let odd_file = printable(&unmarked.display().to_string());
    assert!(odd_file.contains(r"\u{202e}"), "escaped: {odd_file}");
    #[cfg(unix)]
    assert!(odd_file.contains(r"\u{1b}"), "escaped: {odd_file}");
    let pro_file = pro_en.display().to_string();
    // A header row like the plan's; the variant and version in their own
    // columns (`—` without variants, `?` when unknown).
    let row = |cells: [&str; 4]| cells.map(String::from).to_vec();
    let expected_rows = table(
        "  ",
        &[
            row(["PLUGIN", "VARIANT", "VERSION", "FILE"]),
            row(["alpha", "—", "1.0.0", &alpha_file]),
            row(["backwpup-pro", "pro-en", "5.7.7", &pro_file]),
            row(["backwpup-pro", "?", "?", &odd_file]),
        ],
    );
    assert!(
        text.starts_with(&format!("Packages\n{expected_rows}")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "  warn: {odd_file}: several PHP files have a 'Plugin Name' header"
        )),
        "{text}"
    );
    assert!(text.ends_with("\n\n"), "a blank line before the plan");
}

#[test]
fn control_characters_of_a_zip_header_are_escaped_everywhere_they_are_shown() {
    let dir = TempDir::new().expect("dir");
    let zip = zip_file(
        dir.path(),
        "ctl.zip",
        &[(
            "ctl/ctl.php",
            "<?php\n/**\n * Plugin Name: Ctl\n * Version: 1.0\u{1b}[2J\u{7}\n */\n",
        )],
    );
    let packages = inspected(&[zip]);
    let text = packages_text(&packages);
    let notes = run_notes(&packages);
    for shown in [text.as_str(), notes.log[0].as_str()] {
        assert!(
            !shown.contains('\u{1b}') && !shown.contains('\u{7}'),
            "{shown:?}"
        );
        assert!(shown.contains(r"1.0\u{1b}[2J\u{7}"), "{shown}");
    }
    // A variant name never carries one: hints refuse it before any zip is
    // read, so only allowlisted names reach the output.
    use apvm_sites::{PluginHint, PluginHints, ProjectHints, VariantHint};
    let refused = PluginHints::new(vec![ProjectHints {
        name: "p".into(),
        plugins: vec![PluginHint {
            slug: "p".into(),
            variants: vec![VariantHint {
                name: "pro\u{1b}[2J".into(),
                marker: None,
            }],
        }],
        family: None,
    }]);
    assert!(refused.is_err());
}

#[test]
fn packages_add_json_warnings_with_their_file_and_a_run_log_line_each() {
    let dir = TempDir::new().expect("dir");
    let several = zip_file(
        dir.path(),
        "several.zip",
        &[
            ("gamma/gamma.php", &main_php("Gamma", "1")),
            ("gamma/more.php", "<?php\n/* Plugin Name: More */\n"),
        ],
    );
    let packages = inspected(&[alpha(dir.path()), several.clone()]);
    let notes = run_notes(&packages);
    let file = several.display().to_string();
    assert_eq!(notes.warnings.len(), 1, "{notes:?}");
    assert_eq!(notes.warnings[0].kind, "package_several_plugin_files");
    assert_eq!(notes.warnings[0].file.as_deref(), Some(file.as_str()));
    assert!(
        notes.warnings[0].message.starts_with("several PHP files"),
        "{notes:?}"
    );
    let alpha_file = dir.path().join("alpha.zip").display().to_string();
    assert_eq!(
        notes.log,
        [
            format!(
                "package 1: --zip '{alpha_file}' slug alpha variant — version 1.0.0 size {} \
                 sha256 {}",
                packages[0].size(),
                packages[0].sha256()
            ),
            format!(
                "package 2: --zip '{file}' slug gamma variant — version 1 size {} sha256 {}",
                packages[1].size(),
                packages[1].sha256()
            ),
        ]
    );
}

#[test]
fn a_warned_file_is_raw_for_json_and_escaped_in_its_line() {
    let dir = TempDir::new().expect("dir");
    let odd = zip_file(
        dir.path(),
        HOSTILE_ZIP,
        &[
            ("gamma/gamma.php", &main_php("Gamma", "1")),
            ("gamma/more.php", "<?php\n/* Plugin Name: More */\n"),
        ],
    );
    let raw = odd.display().to_string();
    let packages = inspected(&[odd]);
    let warning = &run_notes(&packages).warnings[0];
    assert_eq!(warning.file.as_deref(), Some(raw.as_str()));
    let line = format!("{}: {}", printable(&raw), warning.message);
    assert_ne!(printable(&raw), raw);
    assert_eq!(warning.line(), line);
    let mut console = Recorder::new();
    console.run(None, |console| show_packages(&packages, true, console));
    assert!(console.err.contains(&line), "{}", console.err);
}

#[test]
fn json_runs_list_no_packages_on_stdout_and_warn_on_stderr() {
    let dir = TempDir::new().expect("dir");
    let several = zip_file(
        dir.path(),
        "several.zip",
        &[
            ("gamma/gamma.php", &main_php("Gamma", "1")),
            ("gamma/more.php", "<?php\n/* Plugin Name: More */\n"),
        ],
    );
    let packages = inspected(&[several]);
    let mut console = Recorder::new();
    console.run(None, |console| show_packages(&packages, true, console));
    assert_eq!(console.out, "");
    assert!(
        console.err.contains("several.zip: several PHP files"),
        "{}",
        console.err
    );
    let mut text = Recorder::new();
    text.run(None, |console| show_packages(&packages, false, console));
    assert!(text.out.starts_with("Packages\n"), "{}", text.out);
}

#[test]
fn a_run_log_line_quotes_the_zip_so_its_fields_stay_unambiguous() {
    // A directory whose name holds spaces and a field keyword: unquoted, it
    // would read as `slug x` before the real slug.
    let root = TempDir::new().expect("dir");
    let dir = root.path().join("my zips slug x");
    std::fs::create_dir(&dir).expect("subdir");
    let packages = inspected(&[alpha(&dir)]);
    let notes = run_notes(&packages);
    let file = dir.join("alpha.zip").display().to_string();
    assert_eq!(
        notes.log,
        [format!(
            "package 1: --zip '{file}' slug alpha variant — version 1.0.0 size {} sha256 {}",
            packages[0].size(),
            packages[0].sha256()
        )]
    );
}

#[test]
fn a_build_source_is_plugin_and_reference_with_the_build_options() {
    let args = parse(&[
        "-s",
        "shop",
        "backwpup",
        "#123",
        "--variants",
        "free,pro-en",
        "-v",
        "9.99.99",
        "--no-cache",
    ])
    .unwrap();
    assert!(args.builds());
    assert!(args.zips.is_empty());
    let source = args.build.as_ref().expect("a build");
    assert_eq!(source.plugin, "backwpup");
    assert_eq!(source.normalize_ref(), "123");
    let variants = source.variants.as_deref().expect("variants");
    assert_eq!(variants, ["free", "pro-en"]);
    assert_eq!(source.version.as_deref(), Some("9.99.99"));
    assert!(source.no_cache);
    // `--ver` is the long form; a build and zips combine.
    let args = parse(&[
        "-s", "shop", "imagify", "develop", "--ver", "2.2.7", "--zip", "a.zip",
    ])
    .unwrap();
    assert!(args.builds());
    assert_eq!(args.zips, [PathBuf::from("a.zip")]);
    let source = args.build.as_ref().expect("a build");
    assert_eq!(source.version.as_deref(), Some("2.2.7"));
    assert_eq!(source.variants, None);
    assert!(!source.no_cache);
    // Zips alone: no build.
    let args = parse(&["-s", "shop", "--zip", "a.zip"]).unwrap();
    assert!(!args.builds());
    assert_eq!(args.build, None);
}

#[test]
fn clap_refuses_a_partial_build_source_and_build_options_without_one() {
    let refused = |args: &[&str], kind: ErrorKind| {
        let error = parse(args).unwrap_err();
        assert_eq!(error.kind(), kind, "{args:?}: {error}");
        assert_eq!(error.exit_code(), 2, "{args:?}");
        error.to_string()
    };
    // No source at all names both forms.
    let text = refused(&["-s", "shop"], ErrorKind::MissingRequiredArgument);
    assert!(text.contains("--zip <FILE>"), "{text}");
    // <PLUGIN> without <GIT_REF>.
    let text = refused(
        &["-s", "shop", "backwpup"],
        ErrorKind::MissingRequiredArgument,
    );
    assert!(text.contains("<GIT_REF>"), "{text}");
    // A build's options need <PLUGIN>, even next to a zip.
    for option in [
        &["--variants", "free"][..],
        &["-v", "1.0"],
        &["--ver", "1.0"],
        &["--no-cache"],
        &["--container"],
        &["--no-container"],
    ] {
        let args: Vec<&str> = ["-s", "shop", "--zip", "a.zip"]
            .into_iter()
            .chain(option.iter().copied())
            .collect();
        let text = refused(&args, ErrorKind::MissingRequiredArgument);
        assert!(text.contains("<PLUGIN>"), "{option:?}: {text}");
    }
    // One build per command; targets are still required.
    refused(
        &["-s", "shop", "backwpup", "1", "imagify"],
        ErrorKind::UnknownArgument,
    );
    refused(&["backwpup", "1"], ErrorKind::MissingRequiredArgument);
    // `apvm build`'s own flags are not install's.
    for flag in ["--warm-cache", "--output"] {
        refused(
            &["-s", "shop", "backwpup", "1", flag],
            ErrorKind::UnknownArgument,
        );
    }
    for option in ["--timeout", "--step-timeout"] {
        refused(
            &["-s", "shop", "backwpup", "1", option, "7200"],
            ErrorKind::UnknownArgument,
        );
    }
}

/// The limits of `build` and `step` seconds.
fn limits(build: u64, step: u64) -> BuildLimits {
    BuildLimits {
        build: Some(Duration::from_secs(build)),
        step: Some(Duration::from_secs(step)),
    }
}

#[test]
fn a_builds_time_limits_are_the_defaults_or_those_given() {
    for (options, expected) in [
        (&[][..], BuildLimits::default()),
        (&["--build-timeout", "7200"], limits(7200, 1800)),
        (&["--build-step-timeout", "60"], limits(3600, 60)),
        // The bounds; a step limit above the build limit is allowed.
        (
            &["--build-timeout", "1", "--build-step-timeout", "86400"],
            limits(1, 86_400),
        ),
        // Beside a zip they are the build's.
        (
            &["--zip", "a.zip", "--build-timeout", "60"],
            limits(60, 1800),
        ),
    ] {
        let args = [&["-s", "shop", "imagify", "develop"], options].concat();
        assert_eq!(parse(&args).expect("parses").limits(), expected, "{args:?}");
    }
}

#[test]
fn a_builds_time_limit_is_a_whole_number_of_seconds_up_to_a_day() {
    let huge = "9".repeat(40);
    for option in ["--build-timeout", "--build-step-timeout"] {
        for value in ["0", "86401", &huge, "1.5", "30m", "-1", ""] {
            let typed = format!("{option}={value}");
            let error = parse(&["-s", "shop", "imagify", "develop", &typed]).expect_err(&typed);
            assert_eq!(error.kind(), ErrorKind::ValueValidation, "{typed}");
            let text = error.to_string();
            assert!(text.contains(option), "{typed}: {text}");
            assert!(text.contains("seconds from 1 to 86400 (24 h)"), "{text}");
        }
    }
}

#[test]
fn a_time_limit_needs_a_build_even_at_its_default() {
    let zip = ["-s", "shop", "--zip", "a.zip"];
    for (option, default) in [
        ("--build-timeout", "3600"),
        ("--build-step-timeout", "1800"),
    ] {
        for value in [default, "60"] {
            let error = parse(&[&zip[..], &[option, value]].concat()).expect_err("no build");
            assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
            assert_eq!(error.exit_code(), 2);
            assert!(error.to_string().contains("<PLUGIN>"), "{option}: {error}");
        }
    }
    // The defaults themselves ask for no build.
    assert!(parse(&zip).is_ok());
}

#[test]
fn a_build_follows_the_zips_in_the_request() {
    let dir = TempDir::new().expect("dir");
    let zip = alpha(dir.path());
    let args = parse(&[
        "-s",
        "shop",
        "imagify",
        "develop",
        "--zip",
        zip.to_str().unwrap(),
    ])
    .unwrap();
    let build = PackageSource::Build {
        project: "imagify".into(),
        slug: apvm_sites::wp::Slug::new("imagify").unwrap(),
        variant: None,
    };
    let job = args.job(inspected(std::slice::from_ref(&zip)), vec![build.clone()]);
    let OperationRequest::Install { sources, .. } = &job.request else {
        panic!("an install: {:?}", job.request);
    };
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].slug().unwrap().as_str(), "alpha");
    assert_eq!(sources[1], build);
}

#[test]
fn a_zip_of_a_slug_the_build_installs_is_refused_naming_both() {
    let dir = TempDir::new().expect("dir");
    let imagify = zip_file(
        dir.path(),
        "imagify.zip",
        &[("imagify/imagify.php", &main_php("Imagify", "2.2.7"))],
    );
    let source = parse(&["-s", "shop", "imagify", "develop"])
        .unwrap()
        .build
        .expect("a build");
    let declared = build::declared(&ProjectRegistry::with_known_projects(), &source).unwrap();
    let packages = inspected(&[alpha(dir.path()), imagify.clone()]);
    let failure = refuse_zip_of_built_slug(&packages, &source, &declared).unwrap_err();
    assert_eq!(failure.code(), "variant_conflict");
    assert_eq!(failure.exit_code(), 1);
    assert_eq!(
        failure.to_string(),
        format!(
            "--zip '{}' and the build imagify 'develop' both install plugin imagify: give one \
             of them",
            imagify.display()
        )
    );
    // Other slugs go with the build.
    let alone = inspected(&[alpha(dir.path())]);
    assert!(refuse_zip_of_built_slug(&alone, &source, &declared).is_ok());
}

/// The refusal escapes control characters and quotes a `'` as `'\''`, in
/// the zip's path and in the typed reference alike.
#[cfg(unix)]
#[test]
fn the_refusal_escapes_and_quotes_the_typed_zip_and_reference() {
    let dir = TempDir::new().expect("dir");
    let imagify = zip_file(
        dir.path(),
        "it's\u{1}new.zip",
        &[("imagify/imagify.php", &main_php("Imagify", "2.2.7"))],
    );
    let source = parse(&["-s", "shop", "imagify", "dev'\u{7}x"])
        .unwrap()
        .build
        .expect("a build");
    let declared = build::declared(&ProjectRegistry::with_known_projects(), &source).unwrap();
    let packages = inspected(std::slice::from_ref(&imagify));
    let failure = refuse_zip_of_built_slug(&packages, &source, &declared).unwrap_err();
    assert_eq!(failure.code(), "variant_conflict");
    assert_eq!(
        failure.to_string(),
        format!(
            "--zip '{}/it'\\''s\\u{{1}}new.zip' and the build imagify 'dev'\\''\\u{{7}}x' both \
             install plugin imagify: give one of them",
            dir.path().display()
        )
    );
}

#[test]
fn a_zip_typed_as_the_plugin_hints_at_zip() {
    for typed in ["imagify.zip", "./dist/BackWPup.ZIP"] {
        let error = parse(&["-s", "shop", typed, "develop"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ValueValidation, "{typed}: {error}");
        assert!(
            error.to_string().contains("did you mean --zip <FILE>?"),
            "{error}"
        );
        // Even before <GIT_REF> is missed.
        let error = parse(&["-s", "shop", typed]).unwrap_err();
        assert!(error.to_string().contains("did you mean"), "{error}");
    }
    assert!(parse(&["-s", "shop", "zip", "develop"]).is_ok());
}

#[test]
fn the_version_is_named_version_in_installs_help() {
    use clap::CommandFactory;
    let help = Cli::command().render_long_help().to_string();
    assert!(help.contains("-v, --ver <VERSION>"), "{help}");
}

#[test]
fn trust_fork_needs_a_build_and_is_off_by_default() {
    let args = parse(&["-s", "shop", "imagify", "pr:9172"]).expect("parses");
    assert!(!args.origin.trust_fork, "a fork PR asks by default");
    let args = parse(&["-s", "shop", "imagify", "pr:9172", "--trust-fork", "-y"]).expect("parses");
    assert!(args.origin.trust_fork && args.run.yes);
    // Without <PLUGIN> it would approve nothing: refused, even next to a zip.
    for args in [
        &["-s", "shop", "--zip", "a.zip", "--trust-fork"][..],
        &["-s", "shop", "--trust-fork"],
    ] {
        let error = parse(args).expect_err("refused");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument, "{args:?}");
        assert!(error.to_string().contains("<PLUGIN>"), "{args:?}: {error}");
    }
}

#[test]
fn trust_forks_help_in_install_names_plugin_and_that_yes_never_approves() {
    let mut command = <Cli as clap::CommandFactory>::command();
    let help = command.render_long_help().to_string();
    let at = help.find("--trust-fork").expect("listed");
    let text = &help[at..];
    assert!(text.contains("With <PLUGIN>"), "{text}");
    assert!(
        text.contains("-y answers the plan's question, never this one"),
        "{text}"
    );
    assert!(
        !text[..text.find("\n\n  ").unwrap_or(text.len())].contains("--repo"),
        "{text}"
    );
}

mod container;
mod from_repo;
mod license;
mod local;

/// A builder of plugin `embedded`, whose version comes only from its
/// source (no known project has one).
#[derive(Default)]
struct EmbeddedBuilder {
    /// Whether it refuses this platform, as Imagify does Windows.
    is_elsewhere: bool,
}

impl apvm_core::build::plugins::Builder for EmbeddedBuilder {
    fn version_requirement(&self) -> apvm_core::build::plugins::VersionRequirement {
        apvm_core::build::plugins::VersionRequirement::Embedded
    }
    fn plugin_slug(&self, _: Option<&str>) -> Option<&'static str> {
        Some("embedded")
    }
    fn ensure_platform_supported(&self) -> apvm_core::Result<()> {
        if !self.is_elsewhere {
            return Ok(());
        }
        Err(apvm_core::Error::PlatformUnsupported {
            project: "embedded".into(),
            platform: "here".into(),
            reason: "Build it elsewhere.".into(),
        })
    }
    fn setup_commands(&self) -> Vec<apvm_core::build::progress::BuildStep> {
        Vec::new()
    }
    fn build_commands(
        &self,
        _: &apvm_core::build::BuildContext,
        _: &str,
        _: &[&str],
    ) -> Vec<apvm_core::build::progress::BuildStep> {
        Vec::new()
    }
    fn artifacts(
        &self,
        _: &apvm_core::build::BuildContext,
        _: &str,
        _: &[&str],
    ) -> apvm_core::Result<Vec<apvm_core::build::plugins::BuildArtifact>> {
        Ok(Vec::new())
    }
}

/// The run notes of `install -s shop <args>` and what preparing it printed,
/// with the known projects and `embedded` ([`EmbeddedBuilder`]).
fn notes_of(args: &[&str]) -> (RunNotes, Recorder) {
    let (notes, recorder) = prepare_with(EmbeddedBuilder::default(), args);
    (notes.expect("prepared"), recorder)
}

/// [`notes_of`] with a builder for `embedded`, or why it was refused.
fn prepare_with(builder: EmbeddedBuilder, args: &[&str]) -> (Result<RunNotes, Failure>, Recorder) {
    prepare_advised(builder, args, Advisor::warn_only())
}

/// [`prepare_with`] a build that `advisor` tells about.
fn prepare_advised(
    builder: EmbeddedBuilder,
    args: &[&str],
    advisor: Advisor,
) -> (Result<RunNotes, Failure>, Recorder) {
    let mut registry = ProjectRegistry::with_known_projects();
    registry.register(apvm_core::projects::Project {
        name: "embedded".into(),
        repo_url: "https://example.test/o/embedded.git".into(),
        owner: "o".into(),
        repo: "embedded".into(),
        default_branch: "develop".into(),
        is_private: false,
        has_releases: false,
        builder: Box::new(builder),
    });
    let args = parse(&[&["-s", "shop"], args].concat()).expect("parses");
    let source = args.build.as_ref().expect("a build");
    let context = context_recording(&Rc::default());
    let packager = ApvmPackager::new(context, source, &args.origin, args.run.json);
    let packager = packager.placed(Place {
        placed: Default::default(),
        advisor,
        unreadable: None,
        is_unknown: false,
    });
    let hints = hints();
    let context = Context {
        inventory: Path::new("unused"),
        log_dir: Path::new("unused"),
        hints: &hints,
    };
    let mut recorder = Recorder::new();
    let prepared = recorder.run(None, |console| {
        block_on(args.prepare(
            &context,
            &registry,
            Some((source, &packager)),
            false,
            console,
        ))
    });
    (prepared.map(|(_, notes)| notes), recorder)
}

#[test]
fn a_build_this_platform_cannot_do_is_refused_before_anything_is_shown() {
    for args in [
        &["embedded", "develop"][..],
        &["embedded", "1.2.3", "--dry-run"],
    ] {
        let builder = EmbeddedBuilder { is_elsewhere: true };
        let (refused, recorder) = prepare_with(builder, args);
        let refused = refused.expect_err("refused").to_string();
        assert!(
            refused.contains("Building 'embedded' is not supported on here.\nBuild it elsewhere."),
            "{refused}"
        );
        assert_eq!((recorder.out.as_str(), recorder.err.as_str()), ("", ""));
    }
}

/// Whole, with `--json` too: the program itself can only show it on Windows.
#[test]
fn a_build_this_platform_cannot_do_is_followed_by_how_to_get_a_container() {
    use apvm_core::container::{Kind, Presence};
    let error = "Building 'embedded' is not supported on here.\nBuild it elsewhere.";
    let advice = "Add --container (docker is ready).";
    for json in [false, true] {
        let builder = EmbeddedBuilder { is_elsewhere: true };
        let advisor = Advisor::knowing(Presence::Usable(Kind::Docker));
        let (refused, _) = prepare_advised(builder, &["embedded", "develop"], advisor);
        let refused = refused.expect_err("refused");
        assert_eq!(refused.to_string(), format!("{error}\n{advice}"));
        let mut recorder = Recorder::new();
        let failed = recorder.run(None, |console| lifecycle::refuse(refused, json, console));
        assert_eq!(failed.expect_err("the same").exit_code(), 1);
        assert_eq!(recorder.err, "", "the error's line is main's");
        if !json {
            assert_eq!(recorder.out, "");
            continue;
        }
        let document = recorder.document();
        assert_eq!(document["error"]["code"], "build_failed");
        assert_eq!(document["error"]["message"], error);
        let notice = serde_json::json!([{"kind": "container_advice", "message": advice}]);
        assert_eq!(document["notices"], notice);
    }
}

#[test]
fn an_ignored_version_joins_the_run_warnings() {
    let message = "--ver ignored for 'embedded' (version is embedded in source)";
    for json in [&[][..], &["--json"]] {
        let args = [&["embedded", "develop", "--ver", "1.2.3"], json].concat();
        let (notes, recorder) = notes_of(&args);
        assert_eq!(
            notes.warnings,
            [RunWarning {
                kind: "version_ignored",
                file: None,
                message: message.into(),
            }]
        );
        // Said on stderr too, once.
        assert_eq!(recorder.err.lines().count(), 1, "{}", recorder.err);
        assert!(recorder.err.contains(message), "{}", recorder.err);
        assert_eq!(recorder.out.is_empty(), !json.is_empty(), "{json:?}");
    }
    // Not given, or used by the builder: nothing to say.
    for args in [
        &["embedded", "develop"][..],
        &["wp-rocket", "develop", "--ver", "3.17"],
    ] {
        let (notes, recorder) = notes_of(args);
        assert_eq!(notes.warnings, [], "{args:?}");
        assert_eq!(recorder.err, "", "{args:?}");
    }
}

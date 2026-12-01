//! `apvm wp install --zip`: arguments → request, options and run; clap's
//! refusals; zip inspection (refusals named by file); how packages are
//! listed (variant, version, warnings, escaping; `--json` keeps stdout
//! clean).

use std::io::Write;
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
fn parse(args: &[&str]) -> Result<InstallArgs, clap::Error> {
    let argv = std::iter::once("install").chain(args.iter().copied());
    Cli::try_parse_from(argv).map(|cli| cli.args)
}

/// Write `name` in `dir`: a zip of `files` (`(entry, content)`).
fn zip_file(dir: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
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
fn main_php(name: &str, version: &str) -> String {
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
    block_on(inspect_all(paths, &hints())).expect("inspected")
}

#[test]
fn defaults_install_failing_where_installed_without_activating() {
    let dir = TempDir::new().expect("dir");
    let zip = alpha(dir.path());
    let args = parse(&["-s", "shop", "--zip", zip.to_str().unwrap()]).unwrap();
    let job = args.job(inspected(std::slice::from_ref(&zip)));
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
    let job = args.job(Vec::new());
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
    // Plugins are chosen by the zips: no slugs, no --project, no --no-load.
    refused(
        &["-s", "shop", "--zip", "a.zip", "akismet"],
        ErrorKind::UnknownArgument,
    );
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
    let failure = block_on(inspect_all(&[beta, bad.clone()], &hints())).unwrap_err();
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
    let failure = block_on(inspect_all(&[missing], &hints())).unwrap_err();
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
    use apvm_sites::{PluginHint, ProjectHints, VariantHint};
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
        assert_eq!(warning_kind(&warning), kind, "{warning:?}");
    }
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

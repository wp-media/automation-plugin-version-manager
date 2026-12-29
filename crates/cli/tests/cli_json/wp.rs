//! Samples of `wp`, and what the documents of `wp install` say of a build
//! on every way a run can end.

use std::fs;

use apvm_container::test_support::FakeEngine;
use serde_json::{Value, json};

use crate::build::{
    OTHER_PHP, add_foreign_backwpup, add_licensed, add_repository, needs_php, script_of, told,
    use_other_php,
};
use crate::common::key;
use crate::common::terminal::Terminal;
use crate::common::{assert_exit, git, stderr, stdout};
use crate::lab::{self, Lab};
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};
use crate::site;

/// A site with an active and an inactive plugin.
fn site() -> Option<Scene> {
    Scene::site("akismet active\nhello inactive\n")
}

/// The server of `scene`, one of [`Scene::site`]'s.
fn server(scene: &Scene) -> &Lab {
    match scene {
        Scene::Lab(lab) => lab,
        Scene::Bare(_) => panic!("a scene with a site"),
    }
}

/// [`site`], and the zip of a third plugin.
fn with_zip() -> Option<Scene> {
    let scene = site()?;
    server(&scene).plugin_zip("alpha", "");
    Some(scene)
}

/// [`with_zip`], and a repository that builds Imagify 1.0, the only version
/// the fake WP-CLI installs.
fn with_build() -> Option<Scene> {
    let scene = with_zip()?;
    let zip = server(&scene).zip_of("built.zip", "imagify", "1.0", "", &[]);
    add_repository(&scene, &script_of(&fs::read(zip).expect("the zip")));
    Some(scene)
}

/// [`with_build`], of a plugin for an older PHP than this system builds with.
fn for_older_php() -> Option<Scene> {
    let scene = with_build()?;
    use_other_php(&scene);
    Some(scene)
}

/// [`with_build`], of a plugin for PHP 7.4, and a Docker without images that
/// builds.
fn in_container() -> Option<Scene> {
    let scene = with_build()?;
    needs_php(&scene, "7.4");
    engine(&scene).builds();
    Some(scene)
}

/// [`in_container`], once the cache has a build of it. The Docker is gone.
fn cached_in_container() -> Option<Scene> {
    let scene = in_container()?;
    let args = [&["build"], FROM_GITHUB, &["--container", "--warm-cache"]].concat();
    assert_exit(&scene.run("build", &args, Stderr::Open), 0);
    let docker = scene.sandbox().scratch().join("bin/docker");
    fs::remove_file(docker).expect("the engine");
    Some(scene)
}

/// [`site`], and a BackWPup of others to build in a container.
fn foreign_backwpup() -> Option<Scene> {
    let scene = site()?;
    add_foreign_backwpup(&scene, "1.0");
    Some(scene)
}

/// [`with_build`], with a config file that is no JSON and may ask for a
/// container.
fn with_broken_config() -> Option<Scene> {
    let scene = with_build()?;
    let file = scene.sandbox().config_file();
    fs::create_dir_all(file.parent().expect("a directory")).expect("its directory");
    fs::write(file, r#"{"container": true,}"#).expect("the config file");
    Some(scene)
}

/// [`with_build`], with a Docker that does not run.
fn stopped_engine() -> Option<Scene> {
    let scene = with_build()?;
    engine(&scene).answer("ps", "echo 'Cannot connect to the daemon' >&2; exit 1");
    Some(scene)
}

/// Put a Docker into `scene`.
fn engine(scene: &Scene) -> FakeEngine {
    FakeEngine::install(&scene.sandbox().scratch().join("bin"), "docker")
}

/// [`with_build`], whose packaging fails.
fn with_broken_build() -> Option<Scene> {
    let scene = with_zip()?;
    add_repository(&scene, "echo 'cannot pack' >&2\nexit 3\n");
    Some(scene)
}

/// [`site`], and a WP Rocket 1.0 to build with the license `reseller`.
fn with_licensed_build() -> Option<Scene> {
    let scene = site()?;
    add_licensed(&scene);
    Some(scene)
}

/// [`with_licensed_build`], with its license the default.
fn with_default_license() -> Option<Scene> {
    let scene = with_licensed_build()?;
    key::set_default(scene.sandbox());
    Some(scene)
}

/// Installing that build with that license.
const INSTALL_LICENSED: &[&str] = &[
    "-s",
    "lab",
    "wp-rocket",
    "branch:develop",
    "--ver",
    "1.0",
    "--license",
    "reseller",
];

/// Installing [`FROM_GITHUB`] in a container.
const INSTALL_IN_CONTAINER: &[&str] = &[
    "-s",
    "lab",
    "imagify",
    "branch:develop",
    "--ver",
    "1.0",
    "--container",
];

/// Installing that zip.
const INSTALL: &[&str] = &["-s", "lab", "--zip", "<LAB>/zips/alpha.zip"];

/// Installing that build and that zip.
const INSTALL_BOTH: &[&str] = &[
    "-s",
    "lab",
    "imagify",
    "develop",
    "--repo",
    "<SCRATCH>/repo",
    "--trust-fork",
    "--ver",
    "1.0",
    "--zip",
    "<LAB>/zips/alpha.zip",
];

/// [`site::locked`], and the zip of a plugin to install there.
fn with_zip_and_lock() -> Option<Scene> {
    let scene = site::locked()?;
    server(&scene).plugin_zip("alpha", "");
    Some(scene)
}

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs("wp list", &[sample(site, &["-s", "lab"])]),
    runs("wp status", &[sample(site, &["-s", "lab", "akismet"])]),
    runs("wp is-installed", &[sample(site, &["-s", "lab", "hello"])]),
    runs("wp is-active", &[sample(site, &["-s", "lab", "akismet"])]),
    runs(
        "wp install",
        &[
            sample(with_zip, INSTALL),
            Sample {
                case: "dry-run",
                ..sample(
                    with_zip,
                    &["-s", "lab", "--zip", "<LAB>/zips/alpha.zip", "--dry-run"],
                )
            },
            Sample {
                case: "locked",
                exit: 1,
                ..sample(
                    with_zip_and_lock,
                    &[
                        "-s",
                        "lab",
                        "--zip",
                        "<LAB>/zips/alpha.zip",
                        "--lock-wait",
                        "0",
                    ],
                )
            },
            Sample {
                case: "build",
                ..sample(with_build, INSTALL_BOTH)
            },
            Sample {
                case: "license",
                ..sample(with_licensed_build, INSTALL_LICENSED)
            },
            Sample {
                case: "default-license-not-used",
                ..sample(
                    with_default_license,
                    &["-s", "lab", "wp-rocket", "branch:develop", "--dry-run"],
                )
            },
            Sample {
                case: "php-differs",
                ..sample(for_older_php, INSTALL_BOTH)
            },
            Sample {
                case: "container",
                ..sample(in_container, INSTALL_IN_CONTAINER)
            },
            Sample {
                case: "container-from-cache",
                ..sample(cached_in_container, INSTALL_IN_CONTAINER)
            },
            Sample {
                case: "container-unavailable",
                exit: 1,
                ..sample(stopped_engine, INSTALL_IN_CONTAINER)
            },
            Sample {
                case: "container-private-libraries",
                ..sample(
                    foreign_backwpup,
                    &[
                        "-s",
                        "lab",
                        "backwpup",
                        "develop",
                        "--repo",
                        "<SCRATCH>/repo",
                        "--trust-fork",
                        "--ver",
                        "1.0",
                        "--variants",
                        "pro-en",
                        "--container",
                    ],
                )
            },
            Sample {
                case: "config-unreadable",
                ..sample(
                    with_broken_config,
                    &["-s", "lab", "imagify", "branch:develop", "--dry-run"],
                )
            },
            Sample {
                case: "build-failed",
                exit: 1,
                ..sample(with_broken_build, INSTALL_BOTH)
            },
        ],
    ),
    runs("wp activate", &[sample(site, &["-s", "lab", "hello"])]),
    runs("wp deactivate", &[sample(site, &["-s", "lab", "akismet"])]),
    runs(
        "wp uninstall",
        &[sample(site, &["-s", "lab", "akismet", "-y"])],
    ),
    runs("wp reset", &[sample(site, &["-s", "lab", "akismet", "-y"])]),
    runs("wp delete", &[sample(site, &["-s", "lab", "hello", "-y"])]),
    runs("wp ownership", &[sample(site, &["-s", "lab", "akismet"])]),
    runs(
        "wp run",
        &[sample(site, &["-s", "lab", "--", "plugin", "list"])],
    ),
];

/// Run `apvm wp install -s lab <args> --json` in `scene`: its one document.
fn install(scene: &Scene, args: &[&str], exit: i32) -> Value {
    let args = [&["wp", "install", "-s", "lab"], args, &["--json"]].concat();
    let out = scene.run("wp install", &args, Stderr::Open);
    assert_exit(&out, exit);
    lab::json(&out)
}

/// A build of the plugin's own repository, which needs no approval and may
/// be cached.
const FROM_GITHUB: &[&str] = &["imagify", "branch:develop", "--ver", "1.0"];

#[test]
fn an_install_shows_where_its_build_came_from() {
    let Some(scene) = with_build() else { return };
    let dry_run = [FROM_GITHUB, &["--dry-run"]].concat();
    let planned = install(&scene, &dry_run, 0);
    assert_eq!(planned["build"], Value::Null);
    let source = json!({"plugin": "imagify", "variants": [], "input": "branch:develop",
                        "version": "1.0", "cache": "when_possible", "local": null,
                        "from_repo": null, "license": null, "container": "no"});
    assert_eq!(planned["source"], source);
    let package = json!({"plugin": "imagify", "variant": null, "variant_known": null,
                         "version": null, "file": null, "source": "build"});
    assert_eq!(planned["packages"], json!([package]));

    // Its packages are read from the zips, whether built or cached.
    let size = fs::metadata(server(&scene).path("zips/built.zip")).expect("the zip");
    for (more, origin, cache) in [
        (&[][..], "built", "when_possible"),
        (&["--force", "-y"], "cache", "when_possible"),
        (&["--force", "-y", "--no-cache"], "built", "bypassed"),
    ] {
        let document = install(&scene, &[FROM_GITHUB, more].concat(), 0);
        assert_eq!(document["source"]["cache"], cache);
        let artifact = &document["build"]["artifacts"][0];
        assert_eq!(artifact["origin"], origin, "{more:?}");
        assert_eq!(artifact["path"], Value::Null);
        assert_eq!(artifact["size"], size.len());
        let package = &document["packages"][0];
        assert_eq!(package["version"], "1.0");
        assert_eq!(package["file"], artifact["filename"]);
        assert!(told(&document, "reference").is_empty(), "{document}");
    }

    // Nothing to do: nothing is built.
    let document = install(
        &scene,
        &[FROM_GITHUB, &["--if-installed", "skip"]].concat(),
        0,
    );
    assert_eq!(document["build"], Value::Null);
    assert_eq!(document["packages"], json!([package]));
    let document = install(&scene, FROM_GITHUB, 1);
    assert_eq!(document["ok"], false);
    assert_eq!(document["build"], Value::Null);
}

#[test]
fn an_install_refused_or_failed_has_one_document_with_what_is_known() {
    let Some(scene) = with_build() else { return };

    // Code nobody approved: the reference was resolved, nothing was built.
    let clone = ["imagify", "develop", "--repo", "<SCRATCH>/repo"];
    let document = install(&scene, &clone, 1);
    assert_eq!(document["error"]["code"], "not_approved");
    assert!(document.get("build").is_none(), "{document}");
    let reference = told(&document, "reference");
    assert_eq!(reference.len(), 1, "{document}");
    assert!(reference[0].contains("branch 'develop' @ "), "{document}");
    assert!(reference[0].contains("(local: "), "{document}");

    // A question nobody can answer comes before the build.
    let removal = [FROM_GITHUB, &["--if-installed", "reinstall"]].concat();
    install(&scene, FROM_GITHUB, 0);
    let document = install(&scene, &removal, 1);
    assert_eq!(document["error"]["code"], "confirmation_required");
    assert!(document.get("build").is_none(), "{document}");
    assert!(told(&document, "reference").is_empty(), "{document}");

    // Refused before any site.
    let zip = server(&scene).text("zips/built.zip");
    let document = install(&scene, &[FROM_GITHUB, &["--zip", &zip]].concat(), 1);
    assert_eq!(document["error"]["code"], "variant_conflict");

    // Built, but not a plugin: named without its directory, now removed.
    let repo = scene.sandbox().scratch().join("repo");
    fs::remove_dir_all(repo).expect("the repository");
    add_repository(&scene, &script_of(b"not a zip"));
    let approved = ["--trust-fork", "--force", "-y"];
    let document = install(&scene, &[&clone[..], &approved].concat(), 1);
    assert_eq!(document["error"]["code"], "package_invalid");
    let message = document["error"]["message"].as_str().expect("text");
    let named = "invalid plugin package 'imagify-1.2.3.zip': ";
    assert!(message.starts_with(named), "{message}");
    assert_eq!(told(&document, "reference").len(), 1, "{document}");
}

#[test]
fn the_run_log_tells_of_an_approval_before_any_of_that_code_runs() {
    let clone = ["imagify", "develop", "--repo", "<SCRATCH>/repo"];
    // The answer to the build's question, or the option instead of it.
    for more in [&[][..], &["--trust-fork"]] {
        let Some(scene) = with_zip() else { return };
        // The build itself keeps what an apvm interrupted there leaves.
        let seen = scene.sandbox().scratch().join("seen.log");
        let logs = scene.sandbox().home().join(".apvm/logs/sites");
        let copy = format!("cat '{}'/*.log > '{}'", logs.display(), seen.display());
        add_repository(&scene, &format!("{copy}\nexit 3\n"));
        let args = [&["wp", "install", "-s", "lab"], &clone[..], more].concat();
        let terminal = Terminal::with(b"").then_at("[y/N]", b"y\n");
        let out = terminal.run(scene.command("wp install", &args), true);
        assert_exit(&out, 1);

        let log = fs::read_to_string(&seen).expect("the build ran");
        let count = |text: &str| log.matches(text).count();
        let last = log.lines().last().expect("a line");
        assert_eq!(count(" build started\n"), 1, "{log}");
        if more.is_empty() {
            assert!(last.contains(" build approved: commit "), "{log}");
            assert_eq!(count(" approval any "), 0, "{log}");
        } else {
            assert!(last.ends_with(" build started"), "{log}");
            assert_eq!(count(" approval any "), 1, "{log}");
        }
        // Once: the end of the run does not repeat it.
        let whole = fs::read_to_string(&server(&scene).run_logs()[0]).expect("the run log");
        assert!(whole.starts_with(&log), "{whole}");
        let approvals = usize::from(more.is_empty());
        assert_eq!(
            whole.matches("build approved: ").count(),
            approvals,
            "{whole}"
        );
    }
}

#[test]
fn an_install_whose_build_is_stopped_names_the_option_and_changes_nothing() {
    let Some(scene) = with_zip() else { return };
    add_repository(&scene, "sleep 30\n");
    let lab = server(&scene);
    let before = lab.run_logs();
    let args = [FROM_GITHUB, &["--build-step-timeout", "3"]].concat();
    let document = install(&scene, &args, 1);
    assert_eq!(document["error"]["code"], "build_timed_out");
    let advice = "advice: raise the limit with --build-step-timeout <SECS>";
    assert_eq!(told(&document, "hint"), [advice]);
    let changes = lab.wp_changes();
    assert!(changes.is_empty(), "nothing changed: {changes:?}");
    // Which step it was depends on the machine's speed.
    let log = fs::read_to_string(lab.new_log(&before)).expect("the run log");
    let build = log.lines().find(|line| line.contains("build: "));
    let build = build.expect("a build line");
    assert!(build.ends_with(" build-step-timeout 3 s"), "{log}");
    let last = log.lines().last().expect("a line");
    assert!(last.contains("failed: build_timed_out: "), "{log}");
}

#[test]
fn an_install_tells_and_logs_another_php_whether_it_builds_or_not() {
    let Some(scene) = for_older_php() else { return };
    let logged = |args: &[&str], exit: i32, count: usize| {
        let lab = server(&scene);
        let before = lab.run_logs();
        let args = [&["wp", "install", "-s", "lab", "-y"], FROM_GITHUB, args].concat();
        let out = scene.run("wp install", &args, Stderr::Open);
        assert_exit(&out, exit);
        let errors = stderr(&out);
        let warned = format!("⚠ {OTHER_PHP}");
        let shown = errors.lines().filter(|line| *line == warned).count();
        assert_eq!(shown, count, "{errors}");
        let log = fs::read_to_string(lab.new_log(&before)).expect("the run log");
        let advice = format!(" advice: {OTHER_PHP}");
        let lines = log.lines().filter(|line| line.ends_with(&advice));
        assert_eq!(lines.count(), count, "{log}");
        // Each time with the advice to use a container, the engine being a
        // stand-in that fails
        let advice = "To build with PHP 7.4, add --container (docker is installed, but gave \
            no usable answer in time: check that it runs).";
        assert_eq!(errors.matches(&format!("⚠ {advice}\n")).count(), count);
        let ends = |line: &&str| line.ends_with(&format!(" advice: {advice}"));
        assert_eq!(log.lines().filter(ends).count(), count, "{log}");
        assert_eq!(log.matches("advice: ").count(), 2 * count, "{log}");
    };
    logged(&[], 0, 1);
    logged(&["--force"], 0, 0); // From the cache.

    let repo = scene.sandbox().scratch().join("repo");
    let script = "echo 'cannot pack' >&2\nexit 3\n";
    fs::write(repo.join("bin/build-zip.sh"), script).expect("script");
    git(&repo, &["commit", "-q", "-a", "-m", "Broken"]);
    logged(&["--force"], 1, 1);
}

/// A network whose main site has Imagify active on its own, and a build of
/// Imagify that only a whole network can activate.
fn with_network_build() -> Option<Scene> {
    let scene = Scene::site("imagify active\n")?;
    let lab = server(&scene);
    let facts = lab.path("site/.fake-wp/facts.json");
    let single = fs::read_to_string(&facts).expect("facts");
    let multisite = single.replace(r#""multisite":false"#, r#""multisite":true"#);
    assert_ne!(multisite, single, "the facts name multisite");
    fs::write(facts, multisite).expect("facts");
    let zip = lab.zip_of("built.zip", "imagify", "1.0", " * Network: true\n", &[]);
    add_repository(&scene, &script_of(&fs::read(zip).expect("the zip")));
    Some(scene)
}

#[test]
fn a_build_that_adds_a_question_is_told_when_the_answer_is_no() {
    let Some(scene) = with_network_build() else {
        return;
    };
    let reinstall = ["--if-installed", "reinstall", "--json"];
    let args = [&["wp", "install", "-s", "lab"], FROM_GITHUB, &reinstall].concat();
    // Yes to the plan, no to what the build adds to it.
    let terminal = Terminal::with(b"y\nn\n");
    let out = terminal.run(scene.command("wp install", &args), true);
    let told_there = terminal.told();
    assert_exit(&out, 0);
    let document = lab::json(&out);
    assert_eq!(document["aborted"], true);
    assert_eq!(document["build"]["version"], "1.0", "{document}");
    assert_eq!(document["build"]["artifacts"][0]["path"], Value::Null);
    let changed = "The plan changed once its packages were ready";
    assert!(told_there.contains(changed), "{told_there}");
    assert_eq!(told_there.matches("[y/N]").count(), 2, "{told_there}");
    let changes = server(&scene).wp_changes();
    assert!(changes.is_empty(), "nothing changed: {changes:?}");
}

#[test]
fn an_install_with_a_failed_site_still_has_its_build() {
    let Some(scene) = with_build() else { return };
    let lab = server(&scene);
    let here = lab.site_json("lab", "site");
    let gone = lab.site_json("gone", "nowhere");
    lab.write_inventory("", &format!("{here},{gone}"));
    let document = install(&scene, &[FROM_GITHUB, &["-s", "gone"]].concat(), 1);
    assert_eq!(document["ok"], false);
    assert_eq!(document["build"]["version"], "1.0");
    let sites = document["sites"].as_array().expect("sites");
    let ok: Vec<&Value> = sites.iter().map(|site| &site["ok"]).collect();
    assert_eq!(ok, [true, false], "{document}");
}

#[test]
fn a_build_told_on_stderr_leaves_stdout_to_the_document() {
    for more in [&[][..], &["--verbose"]] {
        let run = |json: &[&str]| {
            let scene = with_build()?;
            let args = [&["wp", "install"], INSTALL_BOTH, more, json].concat();
            let out = scene.run("wp install", &args, Stderr::Open);
            assert_exit(&out, 0);
            Some((scene.named(&stdout(&out)), scene.named(&stderr(&out))))
        };
        let Some((text, _)) = run(&[]) else { return };
        let (document, errors) = run(&["--json"]).expect("the same machine");
        assert!(document.starts_with("{\n  \"schema\": 1,"), "{document}");
        let warned = "\"message\": \"Overrode imagify.php version 1.2.3 → 1.0 ";
        assert_eq!(document.matches(warned).count(), 1, "{document}");
        let build = text.split_once("\nBuilding ").expect("a build").1;
        let build = build.split_once("  Source: ").expect("a summary").0;
        for line in build.lines() {
            assert!(errors.contains(line), "{line:?}:\n{errors}");
        }
    }
}

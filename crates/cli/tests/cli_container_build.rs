//! `apvm build --container` and the config keys behind it, with the real
//! binary. `apvm container` itself: `cli_container.rs`; the `--json` documents:
//! `cli_json/build.rs`.
//!
//! The engine is a fake one whose steps run on this machine, in a folder that
//! stands for `/work` ([`FakeEngine::builds`]). The plugin is a stand-in for WP
//! Rocket ([`common::rocket`]) with stand-ins for its tools, which record where
//! they run ([`Lab::steps`]): so a test sees which kind of build it got. No
//! network: what needs GitHub's answers is tested in core.
#![cfg(unix)]

mod common;
#[path = "common/lab.rs"]
mod lab;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use apvm_container::test_support::FakeEngine;
use apvm_process::test_support::running;

use common::key::{self, KEY, find_key};
use common::placed::{self, COST, WAY_OUT, calls, is_idle, until};
use common::rocket::{self, DEVELOP};
use common::terminal::{Streams, Terminal};
use common::{APVM, Sandbox, assert_exit, git, spawn_retrying_busy, stderr, stdout, unwritable};

/// The name of the zip of [`DEVELOP`].
const ZIP: &str = "wp-rocket-3.23.5.zip";

/// The plugin's repository, its tools and an engine.
struct Lab {
    sandbox: Sandbox,
    repo: PathBuf,
}

impl Lab {
    /// A plugin for PHP 7.4, of which nothing was built yet.
    fn new() -> Self {
        let sandbox = Sandbox::new();
        let license = ("licence-data.php", rocket::EMPTY_LICENSE);
        let main = "<?php\n/*\nPlugin Name: WP Rocket\nVersion: 3.23.5\n*/\n";
        let zip = lab::zip_of("wp-rocket", &[("wp-rocket.php", main), license]);
        let repo = placed::add_build(&sandbox, &zip);
        Self { sandbox, repo }
    }

    /// Install an engine that builds.
    fn engine(&self, name: &str) -> FakeEngine {
        placed::add_engine(&self.sandbox, name)
    }

    /// Make the mark `name` for the stand-in of Composer.
    fn mark(&self, name: &str) -> PathBuf {
        placed::mark(&self.sandbox, name)
    }

    /// `apvm <args>`, ready to run.
    fn command(&self, args: &[&str]) -> Command {
        self.prepared(self.sandbox.command_for(Path::new(APVM)), args)
    }

    /// `apvm`, which finds the tools and engines, with `args`.
    fn prepared(&self, mut apvm: Command, args: &[&str]) -> Command {
        apvm.args(args).env("PATH", placed::path(&self.sandbox));
        apvm
    }

    /// What `apvm <args>` ends with, with nobody to ask.
    fn run(&self, args: &[&str]) -> Output {
        Self::ended(self.command(args))
    }

    /// What `command` ends with, with nobody to ask.
    fn ended(mut command: Command) -> Output {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_retrying_busy(|| command.spawn()).expect("apvm starts");
        child.wait_with_output().expect("apvm ends")
    }

    /// The texts of `apvm <args>`, which must succeed.
    #[track_caller]
    fn told(&self, args: &[&str]) -> (String, String) {
        let out = self.run(args);
        assert_exit(&out, 0);
        (stdout(&out), stderr(&out))
    }

    /// `apvm build` of [`DEVELOP`] into `<scratch>/out`, then `more`.
    #[track_caller]
    fn build(&self, more: &[&str]) -> (String, String) {
        self.told(&self.args(more))
    }

    /// The arguments of [`Self::build`].
    fn args<'a>(&self, more: &[&'a str]) -> Vec<&'a str> {
        let out: &'static str = self.out().display().to_string().leak();
        let args = [&["build"], &DEVELOP[..2], &[out], &DEVELOP[2..]].concat();
        [&args[..], more].concat()
    }

    /// Set `key` in the config file.
    #[track_caller]
    fn set(&self, key: &str, value: &str) {
        self.told(&["config", "set", key, value]);
    }

    /// Where builds deliver.
    fn out(&self) -> PathBuf {
        self.sandbox.scratch().join("out")
    }

    /// The runs of Composer so far: whether each was in a container, and the
    /// files beside it.
    fn steps(&self) -> Vec<(bool, String)> {
        placed::steps(&self.sandbox)
    }

    /// Whether each step so far ran in a container.
    fn places(&self) -> Vec<bool> {
        placed::places(&self.sandbox)
    }
}

#[test]
fn a_first_build_tells_the_image_and_a_second_one_asks_no_engine() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let (text, errors) = lab.build(&["--container"]);
    let version = "  Version: 3.23.5\n  Container: PHP 7.4 (docker)\n  Artifacts:\n";
    assert!(text.contains(version), "{text}");
    assert!(text.ends_with("  Source: all built\n"), "{text}");
    assert_eq!(errors, COST);
    assert!(lab.out().join(ZIP).is_file());
    assert_eq!(lab.places(), [true]);
    assert!(is_idle(&docker), "no container is left");

    // With the engine gone wrong: the cache needs none
    docker.forbid();
    let asked = calls(&docker);
    let (text, errors) = lab.build(&["--container"]);
    let version = "  Version: 3.23.5\n  Container: yes\n  Artifacts:\n";
    assert!(text.contains(version), "{text}");
    assert!(text.ends_with("  Source: all from cache\n"), "{text}");
    assert_eq!(errors, "", "nothing of an image");
    assert_eq!((calls(&docker), lab.places().len()), (asked, 1));
}

#[test]
fn a_build_does_not_depend_on_the_stack_the_system_gives() {
    let lab = Lab::new();
    lab.engine("docker");
    for place in ["--container", "--no-container"] {
        let apvm = lab.sandbox.command_with_small_stack();
        let out = Lab::ended(lab.prepared(apvm, &lab.args(&[place])));
        assert_exit(&out, 0);
    }
    assert_eq!(lab.places(), [true, false]);
}

#[test]
fn an_image_that_is_there_costs_nothing_and_nothing_is_told_of_it() {
    let lab = Lab::new();
    lab.engine("docker");
    lab.build(&["--container"]);
    let (text, errors) = lab.build(&["--container", "--no-cache"]);
    assert!(text.ends_with("  Source: all built\n"), "{text}");
    assert_eq!(errors, "");
    assert_eq!(lab.places(), [true, true], "--no-cache builds again");
}

#[test]
fn a_build_that_is_not_asked_for_in_a_container_is_as_ever() {
    let lab = Lab::new();
    let engines = ["docker", "podman"].map(|name| lab.engine(name));
    // `Output:` is told with links resolved once the folder is there
    fs::create_dir(lab.out()).expect("the output folder");
    let (plain, errors) = lab.build(&[]);
    assert!(!plain.contains("ontainer"), "{plain}");
    assert_eq!(errors, "");
    let more = lab.build(&["--no-container", "--no-cache"]);
    assert_eq!(more, (plain, errors));
    assert_eq!(lab.places(), [false, false]);
    assert!(engines.iter().all(|engine| calls(engine) == 0));

    // Neither kind of build is served to the other
    let (text, _) = lab.build(&["--container"]);
    assert!(text.ends_with("  Source: all built\n"), "{text}");
    let (text, _) = lab.build(&[]);
    assert!(text.ends_with("  Source: all from cache\n"), "{text}");
    assert!(!text.contains("ontainer"), "{text}");
}

#[test]
fn the_config_file_makes_containers_the_default_and_names_the_engine() {
    let lab = Lab::new();
    let (docker, podman) = (lab.engine("docker"), lab.engine("podman"));
    lab.set("container", "true");
    let (text, _) = lab.build(&["--no-cache"]);
    assert!(text.contains("  Container: PHP 7.4 (docker)\n"), "{text}");
    let asked = calls(&docker);

    lab.set("container-engine", "podman");
    let (text, errors) = lab.build(&["--no-cache"]);
    assert!(text.contains("  Container: PHP 7.4 (podman)\n"), "{text}");
    assert!(errors.contains(" kept by podman ("), "{errors}");
    assert_eq!(calls(&docker), asked, "Docker is left alone");

    // Once on the system
    let asked = calls(&podman);
    let (text, _) = lab.build(&["--no-cache", "--no-container"]);
    assert!(!text.contains("ontainer"), "{text}");
    assert_eq!(calls(&podman), asked);

    lab.set("container", "false");
    lab.build(&["--no-cache"]);
    // The engine counts for the option too
    let (text, _) = lab.build(&["--no-cache", "--container"]);
    assert!(text.contains("  Container: PHP 7.4 (podman)\n"), "{text}");
    assert_eq!(lab.places(), [true, true, false, false, true]);
}

#[test]
fn an_engine_that_no_apvm_knows_stops_only_what_needs_one() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let file = lab.sandbox.config_file();
    fs::create_dir_all(file.parent().expect("a directory")).expect("its directory");
    lab.build(&["--container"]);
    let before = calls(&docker);
    fs::write(&file, r#"{"container_engine": "ghp_FAKESECRET"}"#).expect("the file");
    lab.build(&[]);
    // From the cache
    let (cached, _) = lab.build(&["--container"]);
    assert!(cached.contains("  Container: yes\n"), "{cached}");
    for args in [
        lab.args(&["--container", "--no-cache"]),
        vec!["container"],
        vec!["container", "clean"],
    ] {
        for json in [false, true] {
            let args = [&args[..], if json { &["--json"] } else { &[] }].concat();
            let out = lab.run(&args);
            assert_exit(&out, 1);
            let told = format!("{}{}", stdout(&out), stderr(&out));
            assert!(
                told.contains("is neither docker nor podman"),
                "{args:?}: {told}"
            );
            assert!(
                told.contains("apvm config unset container-engine"),
                "{told}"
            );
            assert!(!told.contains("SECRET"), "{told}");
        }
    }
    assert_eq!(calls(&docker), before);
}

#[test]
fn a_chosen_engine_is_the_one_that_is_shown_cleaned_and_named_at_the_end() {
    let lab = Lab::new();
    let (docker, podman) = (lab.engine("docker"), lab.engine("podman"));
    for engine in [&docker, &podman] {
        engine.store(&[], &[]);
    }
    lab.set("container-engine", "podman");
    let note = "  Note: docker is installed too; apvm uses podman, and does not look into docker\n";
    let (status, _) = lab.told(&["container"]);
    assert!(
        status.starts_with("Container engine: podman (ready)\n") && status.contains(note),
        "{status}"
    );
    let (cleaned, _) = lab.told(&["container", "clean"]);
    assert!(
        cleaned.starts_with("Nothing to remove: apvm has nothing in podman.\n"),
        "{cleaned}"
    );
    assert!(cleaned.contains(note), "{cleaned}");
    assert_eq!(calls(&docker), 0);

    // Not installed
    let nowhere = [("PATH", lab.sandbox.cwd().as_os_str())];
    let out = lab.sandbox.run_with_env(&["container", "clean"], &nowhere);
    assert_exit(&out, 1);
    assert_eq!(
        stderr(&out),
        "Error: nothing was removed: the chosen container engine podman is not installed \
         ('podman' is not on PATH; 'apvm config unset container-engine' chooses none)\n"
    );
}

#[test]
fn without_an_engine_nothing_is_built_here_instead() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    docker.answer("ps", "echo 'Cannot connect to the daemon' >&2; exit 1");
    let refused = |args: &[&str]| {
        let out = lab.run(args);
        assert_exit(&out, 1);
        stderr(&out)
    };
    let stopped = "Error: docker is installed but does not answer: Cannot connect to the daemon\n\
                   Start it (";
    let asked = refused(&lab.args(&["--container"]));
    assert!(asked.starts_with(stopped), "{asked}");
    assert!(
        asked.ends_with(&format!(" and try again\n{WAY_OUT}\n")),
        "{asked}"
    );
    // With `--json` too, after the error it is about
    let json = refused(&lab.args(&["--container", "--json"]));
    let error = json.find(stopped).expect("the error");
    assert!(json.find(WAY_OUT).expect("told") > error, "{json}");
    assert_eq!(json.matches(WAY_OUT).count(), 1, "{json}");
    // By default: the same, never silently on the system
    lab.set("container", "true");
    assert_eq!(refused(&lab.args(&[])), asked);
    assert_eq!(lab.places(), Vec::<bool>::new());
    assert!(!lab.out().exists());
}

#[test]
fn a_release_is_downloaded_whatever_engine_is_configured() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let refused = |args: &[&str]| {
        let out = lab.run(&[&["build", "backwpup"], args].concat());
        assert_exit(&out, 1);
        stderr(&out)
    };
    // An engine that nobody knows. `set` makes the file's folder
    lab.set("container", "true");
    let unknown = r#"{"container": true, "container_engine": "nerdctl"}"#;
    fs::write(lab.sandbox.config_file(), unknown).expect("the file");
    // Its repository is private: without a token that is as far as it gets, and
    // farther than the engine. Whether `5.6.8` is a release nobody knows yet
    for args in [
        &["release:v5.6.8"][..],
        &["release:latest", "--container"],
        &["5.6.8"],
        &["branch:develop", "--no-container"],
    ] {
        let told = refused(args);
        assert!(
            told.contains("private") && !told.contains("ontainer"),
            "{told}"
        );
    }
    assert_eq!(calls(&docker), 0);
}

#[test]
fn the_version_the_output_folder_and_a_warm_work_as_on_the_system() {
    let lab = Lab::new();
    lab.engine("docker");
    let out = lab.sandbox.scratch().join("other/place");
    let args = [
        "build",
        "wp-rocket",
        "branch:develop",
        out.to_str().expect("UTF-8"),
        "--container",
        "--ver",
        "9.9.9",
        "--variants",
        "any",
    ];
    let (text, errors) = lab.told(&args);
    assert!(
        text.contains("  Version: 9.9.9\n  Container: PHP 7.4 (docker)\n  Overrode source"),
        "{text}"
    );
    let ignored = "Warning: --variants ignored for 'wp-rocket' (single-variant plugin)\n";
    let rewritten = "⚠ Overrode wp-rocket.php version 3.23.5 → 9.9.9 (Version: header, \
                     WP_ROCKET_VERSION) to match the requested --ver\n";
    assert_eq!(errors, format!("{ignored}{rewritten}{COST}"));
    assert!(out.join("wp-rocket-9.9.9.zip").is_file());

    let warm = [&["build"], &DEVELOP[..], &["--container", "--warm-cache"]].concat();
    let (text, errors) = lab.told(&warm);
    assert!(text.starts_with("Warming cache for wp-rocket"), "{text}");
    assert!(
        text.contains("\nCache warmed: branch 'develop' @ ")
            && text.contains("  Version: 3.23.5\n  Container: PHP 7.4 (docker)\n"),
        "{text}"
    );
    assert_eq!(errors, "");
    let (text, _) = lab.told(&warm);
    assert!(
        text.contains("  Container: yes\n") && text.ends_with("already fully cached\n"),
        "{text}"
    );
    assert_eq!(lab.places(), [true, true]);
}

#[test]
fn a_license_goes_into_the_zip_and_never_into_the_container() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    key::store(&lab.sandbox);
    let (text, errors) = lab.build(&["--container", "--license", "reseller"]);
    let lines = "  Version: 3.23.5\n  Container: PHP 7.4 (docker)\n  License: reseller\n";
    assert!(text.contains(lines), "{text}");
    assert!(errors.starts_with(COST), "{errors}");
    let mut found = Vec::new();
    find_key(lab.sandbox.scratch(), &mut found);
    let licensed = lab.out().join("wp-rocket-3.23.5-licensed-reseller.zip");
    let mut expected = [licensed, lab.sandbox.licenses_file()];
    expected.sort();
    found.sort();
    assert_eq!(
        found, expected,
        "all of the engine is below the same folder"
    );
    for n in 1..=calls(&docker) {
        assert!(!docker.env(n).to_lowercase().contains(KEY));
    }
    // Cached without it, and so served for `--no-license`
    let (text, _) = lab.build(&["--container", "--no-license"]);
    assert!(text.ends_with("  Source: all from cache\n"), "{text}");
}

/// Make the lab's repository one of somebody else's, checked out here, with a
/// change that is not committed.
fn of_others(lab: &Lab) -> &str {
    let origin = "https://github.com/jay/wp-rocket";
    git(&lab.repo, &["remote", "add", "origin", origin]);
    fs::write(lab.repo.join("new.php"), "<?php\n").expect("a file");
    lab.repo.to_str().expect("UTF-8")
}

#[test]
fn a_clone_is_built_in_a_container_with_its_changes_and_never_cached() {
    let lab = Lab::new();
    lab.engine("docker");
    let repo = of_others(&lab);
    let clone = ["build", "wp-rocket", "HEAD", "--container", "--repo", repo];
    let out = lab.out().display().to_string();
    let args = [&clone[..], &["--trust-fork", &out]].concat();
    for more in [&[][..], &["--uncommitted"]] {
        let (text, _) = lab.told(&[&args[..], more].concat());
        assert!(text.contains("  Container: PHP 7.4 (docker)\n"), "{text}");
        assert!(
            text.ends_with("  Source: not cached (local build)\n"),
            "{text}"
        );
    }
    let has_change: Vec<_> = lab
        .steps()
        .iter()
        .map(|(inside, files)| (*inside, files.contains("new.php")))
        .collect();
    assert_eq!(has_change, [(true, false), (true, true)]);
}

#[test]
fn code_of_others_asks_what_is_true_of_a_container_and_is_never_sent_to_the_system() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let repo = of_others(&lab);
    let clone = ["build", "wp-rocket", "HEAD", "--container", "--repo", repo];
    let out = lab.out().display().to_string();
    let clone = [&clone[..], &[&out]].concat();

    // Nobody to ask
    let refused = lab.run(&clone);
    assert_exit(&refused, 1);
    let told = stderr(&refused);
    assert!(told.contains("re-run with --trust-fork"), "{told}");
    assert_eq!(calls(&docker), 0, "no engine before a yes");

    let ask = |answer: &[u8]| {
        let terminal = Terminal::with(b"").then_at("[y/N]", answer);
        let out = terminal.run_on(lab.command(&clone), Streams::ALL);
        (out.status.code(), terminal.told().replace("\r\n", "\n"))
    };
    let question = "   Building it runs that code's npm/composer scripts in a container: they \
        cannot read your files,\n   \
        keys or token, but they can reach the internet, your network and services on this \
        machine.\n   \
        The zip holds this code: continue only if you trust it on the sites you install it on.\n   \
        Commit: ";
    let (exit, told) = ask(b"n\n");
    assert_eq!(exit, Some(1), "{told}");
    assert!(told.contains(question), "{told}");
    assert_eq!(calls(&docker), 0);
    let (exit, told) = ask(b"y\n");
    assert_eq!(exit, Some(0), "{told}");
    assert!(told.contains(question), "{told}");
    assert_eq!(told.matches(COST).count(), 1, "{told}");
    assert!(told.contains("  Container: PHP 7.4 (docker)\n"), "{told}");
    assert_eq!(lab.places(), [true]);

    // Approved up front, and no engine
    docker.answer("ps", "exit 1");
    for json in [&[][..], &["--json"]] {
        let out = lab.run(&[&clone[..], &["--trust-fork"], json].concat());
        assert_exit(&out, 1);
        let told = format!("{}{}", stdout(&out), stderr(&out));
        assert!(
            told.contains("docker is installed but does not answer"),
            "{told}"
        );
        assert!(!told.contains("no-container"), "{told}");
    }
}

/// Make the plugin of `lab` need PHP 8.0, where this system's Composer has 7.4.
fn needing_php_8(lab: &Lab) {
    let main = lab.repo.join("wp-rocket.php");
    let source = fs::read_to_string(&main).expect("the plugin");
    fs::write(
        main,
        source.replace("Requires PHP: 7.4", "Requires PHP: 8.0"),
    )
    .expect("the plugin");
    git(&lab.repo, &["commit", "-q", "-a", "-m", "PHP 8.0"]);
}

/// The warning of a build in [`needing_php_8`].
const OLDER_PHP: &str = "⚠ This system builds with PHP 7.4, but wp-rocket needs PHP 8.0 or later \
    at this commit: the build may fail, or the zip may lack what it needs.\n";

/// What follows `Safer: …` for code of others.
const TAIL: &str = "The scripts then run in a container and cannot read your files, keys or \
    token. They still reach the internet and your network, and the zip still holds this code.";

/// The arguments of a build of code of others.
fn clone_of(lab: &Lab) -> [String; 6] {
    let repo = of_others(lab).to_string();
    let out = lab.out().display().to_string();
    ["build", "wp-rocket", "HEAD", &out, "--repo", &repo].map(String::from)
}

#[test]
fn another_php_is_followed_by_one_advice_and_the_cache_asks_no_engine() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    needing_php_8(&lab);
    let advice = "⚠ To build with PHP 8.0, add --container (docker is ready).\n";
    let (text, errors) = lab.build(&[]);
    assert_eq!(errors, format!("{OLDER_PHP}{advice}"));
    assert!(!text.contains("ontainer"), "{text}");
    let asked = calls(&docker);
    assert!(asked > 0);

    let (_, errors) = lab.build(&[]);
    assert_eq!((errors.as_str(), calls(&docker)), ("", asked), "cached");

    // Declined, and with an engine that nobody knows: the warning alone
    let (_, errors) = lab.build(&["--no-container", "--no-cache"]);
    assert_eq!(errors, OLDER_PHP);
    lab.set("container-engine", "docker");
    let config = lab.sandbox.config_file();
    let unknown = r#"{"container_engine": "nerdctl"}"#;
    assert!(
        fs::read_to_string(&config)
            .expect("config")
            .contains("container_engine")
    );
    fs::write(config, unknown).expect("config");
    let (_, errors) = lab.build(&["--no-cache"]);
    assert_eq!(errors, OLDER_PHP);
    assert_eq!(calls(&docker), asked);
    assert_eq!(lab.places(), [false; 3]);

    // And the advice can be followed
    lab.set("container-engine", "docker");
    let (text, errors) = lab.build(&["--container"]);
    assert!(text.contains("  Container: PHP 8.0 (docker)\n"), "{text}");
    assert!(!errors.contains("This system"), "{errors}");
}

/// For another PHP and for code of others: the lines are lost, the build and the
/// notices are not.
#[test]
fn advice_stops_no_build_whose_stderr_can_not_be_written() {
    let lab = Lab::new();
    lab.engine("docker");
    needing_php_8(&lab);
    let own = lab.args(&["--no-cache"]).into_iter().map(String::from);
    let own: Vec<_> = own.collect();
    let others = [&clone_of(&lab)[..], &["--trust-fork".to_string()]].concat();
    let php = "To build with PHP 8.0, add --container (docker is ready).".to_string();
    let safer = format!("Safer: add --container. {TAIL}");
    for (args, advice) in [(&own[..], php), (&others[..], safer)] {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        for more in [&[][..], &["--json"]] {
            for (what, broken) in unwritable() {
                let mut command = lab.command(&[&args[..], more].concat());
                let ran = command.stdin(Stdio::null()).stderr(broken).output();
                let ran = ran.expect("apvm runs");
                assert_exit(&ran, 0);
                let zip = lab.out().join(ZIP);
                assert!(zip.is_file(), "{what} {args:?} {more:?}");
                fs::remove_file(zip).expect("removed");
                if !more.is_empty() {
                    assert!(stdout(&ran).contains(&advice), "{what} {args:?}");
                }
            }
        }
    }
}

/// With an engine that no build would use, the advice names the way out that
/// there is, also of the choice in the config file.
#[test]
fn advice_without_a_usable_engine_can_be_followed() {
    let lab = Lab::new();
    needing_php_8(&lab);
    let docker = lab.engine("docker");
    docker.answer("version", "echo 'apvm-server Podman Engine;Conmon;Engine;'");
    let podman = lab.engine("podman");
    podman.answer("--version", "echo 'podman version 3.4.4'");
    let unset = "or choose no engine (apvm config unset container-engine),";
    let back = "let docker work with Docker (DOCKER_HOST, docker context),";
    for (chosen, way) in [
        (None, format!("install Podman 4.0 or later, or {back}")),
        (
            Some("podman"),
            format!("install podman 4.0 or later, {unset}"),
        ),
        (Some("docker"), format!("{back} {unset}")),
    ] {
        if let Some(engine) = chosen {
            lab.set("container-engine", engine);
        }
        let (_, errors) = lab.build(&["--no-cache"]);
        let advice = format!("⚠ To build with PHP 8.0, {way} and add --container.\n");
        assert_eq!(errors, format!("{OLDER_PHP}{advice}"), "{chosen:?}");
    }

    // Followed: Docker's program works with Docker again
    docker.answer("version", "echo 'apvm-server Engine;containerd;runc;'");
    let (text, _) = lab.build(&["--container"]);
    assert!(text.contains("  Container: PHP 8.0 (docker)\n"), "{text}");
}

#[test]
fn code_of_others_is_advised_once_before_it_runs_and_the_question_stays() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    needing_php_8(&lab);
    let clone = clone_of(&lab);
    let clone: Vec<&str> = clone.iter().map(String::as_str).collect();
    let safer = format!("Safer: add --container. {TAIL}");

    // Nobody to ask: after the refusal
    let refused = lab.run(&clone);
    assert_exit(&refused, 1);
    let told = stderr(&refused);
    let end = format!("; re-run with --trust-fork to build it\n{safer}\n");
    assert!(told.ends_with(&end), "{told}");
    let first = calls(&docker);

    // Approved up front: before its commands, instead of the advice about PHP
    let (_, errors) = lab.told(&[&clone[..], &["--trust-fork"]].concat());
    assert_eq!(errors, format!("{OLDER_PHP}⚠ {safer}\n"));
    assert_eq!(calls(&docker), 2 * first);

    // Asked: in the question, and not again once it is answered
    let ask = |more: &[&str], answer: &[u8]| {
        let terminal = Terminal::with(b"").then_at("[y/N]", answer);
        let command = lab.command(&[&clone[..], more].concat());
        let out = terminal.run_on(command, Streams::ALL);
        (out.status.code(), terminal.told().replace("\r\n", "\n"))
    };
    let question = "Continue only if you trust this code.\n   \
        Safer: add --container.\n   \
        The scripts then run in a container and cannot read your files, keys or token.\n   \
        They still reach the internet and your network, and the zip still holds this code.\n   \
        Commit: ";
    for (answer, exit) in [(&b"\n"[..], 1), (b"y\n", 0)] {
        let built = lab.places().len();
        let before = calls(&docker);
        let (ended, told) = ask(&[], answer);
        assert_eq!(ended, Some(exit), "{told}");
        assert!(told.contains(question), "{told}");
        assert_eq!(told.matches("--container").count(), 1, "{told}");
        assert_eq!(told.contains(OLDER_PHP), exit == 0, "{told}");
        assert_eq!(lab.places().len() - built, usize::from(exit == 0));
        // One look for both attempts
        assert_eq!(calls(&docker) - before, first);
    }

    // Declined
    let before = calls(&docker);
    let (_, told) = ask(&["--no-container"], b"n\n");
    assert!(told.contains("trust this code.\n   Commit: "), "{told}");
    let refused = stderr(&lab.run(&[&clone[..], &["--no-container"]].concat()));
    let approved = [&clone[..], &["--no-container", "--trust-fork"]].concat();
    let (_, warned) = lab.told(&approved);
    for told in [told, refused, warned] {
        assert!(!told.contains("Safer"), "{told}");
    }
    assert_eq!(calls(&docker), before);
}

/// Whatever stands in for an engine: the build goes on after a second, nothing
/// it started is left, and none of its words is repeated.
#[test]
fn an_engine_that_hangs_or_babbles_is_not_called_ready_and_delays_nothing() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let clone = clone_of(&lab);
    let approved: Vec<&str> = clone.iter().map(String::as_str).collect();
    let approved = [&approved[..], &["--trust-fork"]].concat();
    let advice = format!(
        "⚠ Safer: add --container (docker is installed, but gave no usable answer in time: \
         check that it runs). {TAIL}\n"
    );
    let pids = lab.sandbox.scratch().join("pids");
    let hangs = format!(
        "sleep 120 & echo $! >>'{0}'; echo $$ >>'{0}'; wait",
        pids.display()
    );
    let babbles = "printf '\\033]52;c;ZXZpbA==\\007 EVIL {{'; printf 'EVIL\\033[2J' >&2; exit 3";
    for (call, answer) in [("--version", &*hangs), ("ps", &hangs), ("ps", babbles)] {
        docker.answer("--version", "echo 'Docker version 29.10.2, build 57d3ebd'");
        docker.answer(call, answer);
        let start = Instant::now();
        let (_, errors) = lab.told(&approved);
        // The look is over after 1 s; the rest is for a busy machine
        assert!(start.elapsed() < Duration::from_secs(60), "{call}");
        assert_eq!(errors, advice, "{call}: {answer}");
    }
    let pids = fs::read_to_string(pids).expect("it was started");
    assert_eq!(pids.lines().count(), 4, "{pids}");
    for pid in pids.lines() {
        until("the engine's programs ended", || !running(pid));
    }
}

#[test]
fn a_step_that_fails_or_takes_too_long_ends_the_container() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let fail = lab.mark("fail");
    let out = lab.run(&lab.args(&["--container"]));
    assert_exit(&out, 1);
    let told = stderr(&out);
    assert!(
        told.contains("Error: Build error: ") && told.contains("no such package"),
        "{told}"
    );
    assert!(!told.contains(WAY_OUT), "its own fault: {told}");
    assert!(is_idle(&docker));

    fs::remove_file(fail).expect("the mark");
    lab.mark("stall");
    for (option, stopped) in [
        (
            "--step-timeout",
            "step 'Installing production dependencies'",
        ),
        ("--timeout", "it did not finish within 5 s"),
    ] {
        let out = lab.run(&lab.args(&["--container", option, "5"]));
        assert_exit(&out, 1);
        let told = stderr(&out);
        assert!(told.contains(stopped), "{told}");
        let raise = format!("(raise it with {option} <SECS>)\n");
        assert!(told.ends_with(&raise), "{told}");
        until("the container was let go", || is_idle(&docker));
    }
}

#[test]
fn a_killed_build_leaves_no_container() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    lab.mark("stall");
    let mut command = lab.command(&lab.args(&["--container"]));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut apvm = spawn_retrying_busy(|| command.spawn()).expect("apvm starts");
    until("Composer runs in the container", || lab.places() == [true]);
    assert!(!is_idle(&docker), "the container runs");
    apvm.kill().expect("killed");
    apvm.wait().expect("ended");
    until("the container was let go", || is_idle(&docker));
    fs::remove_file(lab.sandbox.scratch().join("stall")).expect("the mark");
}

#[test]
fn verbose_shows_the_container_and_every_step_in_it() {
    let lab = Lab::new();
    lab.engine("docker");
    let (_, errors) = lab.build(&["--container", "--verbose"]);
    let mut rest = errors.as_str();
    for line in [
        "Preparing the container (docker, PHP 7.4)\n",
        COST,
        "  > Making the container image (docker, PHP 7.4)\n",
        "  > Installing production dependencies (",
        "[Done] Build succeeded\n",
    ] {
        let Some((_, after)) = rest.split_once(line) else {
            panic!("not in this order: {line}: {errors}");
        };
        rest = after;
    }
    assert_eq!(errors.matches(COST).count(), 1, "{errors}");
}

#[test]
fn no_token_of_this_system_reaches_the_engine_or_the_steps() {
    let lab = Lab::new();
    let docker = lab.engine("docker");
    let path = format!(
        "{}/bin:{}",
        lab.sandbox.scratch().display(),
        lab.sandbox.path()
    );
    let environment = [
        ("PATH", OsStr::new(&path)),
        ("GITHUB_TOKEN", OsStr::new("ghp_FAKEFAKEFAKEFAKE1234")),
    ];
    let args = lab.args(&["--container"]);
    assert_exit(&lab.sandbox.run_with_env(&args, &environment), 0);
    assert_eq!(lab.places(), [true]);
    for n in 1..=calls(&docker) {
        assert!(!docker.env(n).contains("ghp_FAKE"));
    }
}

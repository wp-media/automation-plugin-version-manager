//! `apvm wp install --container`, with the real binary: the site gets a zip
//! that was built in a container, or is not touched. `apvm build --container`:
//! `cli_container_build.rs`; the `--json` documents: `cli_json/wp.rs`.
//!
//! The engine, the plugin and its tools are the stand-ins of
//! [`common::placed`], the server is `fake-ssh` ([`lab`]); no network.
#![cfg(unix)]

mod common;
#[path = "common/lab.rs"]
mod lab;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use apvm_container::test_support::FakeEngine;
use serde_json::{Value, json};

use common::placed::{self, COST, WAY_OUT, calls, is_idle, until};
use common::rocket::EMPTY_LICENSE;
use common::terminal::{Streams, Terminal};
use common::{APVM, Sandbox, assert_exit, git, spawn_retrying_busy, stderr, stdout, unwritable};
use lab::Lab;

/// Installing the plugin from GitHub, as git here has it. 1.0 is the only
/// version the fake WP-CLI installs.
const ROCKET: &[&str] = &["wp-rocket", "branch:develop", "--ver", "1.0"];

/// How the `Source` line of a build in a container ends.
const IN_CONTAINER: &str = "; in a container)\n\n";

/// A server with its site `lab`, and the plugin's repository.
struct Shop {
    lab: Lab,
    repo: PathBuf,
}

impl Shop {
    /// `None` when this machine lacks a tool.
    fn new() -> Option<Self> {
        let lab = Lab::new()?;
        lab.lifecycle_site("");
        let main = "<?php\n/*\nPlugin Name: WP Rocket\nVersion: 1.0\n*/\n";
        let files = [("wp-rocket.php", main), ("licence-data.php", EMPTY_LICENSE)];
        let repo = placed::add_build(&lab.sandbox, &lab::zip_of("wp-rocket", &files));
        Some(Self { lab, repo })
    }

    /// Where everything of apvm's is.
    fn sandbox(&self) -> &Sandbox {
        &self.lab.sandbox
    }

    /// Install an engine that builds.
    fn engine(&self, name: &str) -> FakeEngine {
        placed::add_engine(self.sandbox(), name)
    }

    /// Whether each build so far ran in a container.
    fn places(&self) -> Vec<bool> {
        placed::places(self.sandbox())
    }

    /// `apvm wp install -s lab <args>`, ready to run.
    fn command(&self, args: &[&str]) -> Command {
        self.prepared(self.sandbox().command_for(Path::new(APVM)), args)
    }

    /// `apvm`, which finds the tools and engines, with `wp install -s lab` and
    /// `args`.
    fn prepared(&self, mut apvm: Command, args: &[&str]) -> Command {
        apvm.env("PATH", placed::path(self.sandbox()))
            // Nothing listens there: a download fails.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .args(["wp", "install", "-s", "lab"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apvm
    }

    /// What [`Self::command`] ends with, which is `exit`, with nobody to ask.
    #[track_caller]
    fn run(&self, args: &[&str], exit: i32) -> Output {
        Self::ended(self.command(args), exit)
    }

    /// What `command` ends with, which is `exit`, with nobody to ask.
    #[track_caller]
    fn ended(mut command: Command, exit: i32) -> Output {
        let child = spawn_retrying_busy(|| command.spawn()).expect("apvm starts");
        let out = child.wait_with_output().expect("apvm ends");
        assert_exit(&out, exit);
        out
    }

    /// The texts of installing [`ROCKET`], whatever is there, with `more`; and
    /// the run log.
    #[track_caller]
    fn install(&self, more: &[&str]) -> (String, String, String) {
        let before = self.lab.run_logs();
        let out = self.run(&[ROCKET, &["--force", "-y"], more].concat(), 0);
        let log = fs::read_to_string(self.lab.new_log(&before)).expect("the log");
        (stdout(&out), stderr(&out), log)
    }

    /// Set `key` in the config file.
    #[track_caller]
    fn set(&self, key: &str, value: &str) {
        let out = self.sandbox().run(&["config", "set", key, value]);
        assert_exit(&out, 0);
    }

    /// Check that no run changed the site, or left a lock or a file there.
    #[track_caller]
    fn assert_site_untouched(&self) {
        let changes = self.lab.wp_changes();
        assert!(changes.is_empty(), "the site was changed: {changes:?}");
        assert!(!self.lab.lock_dir().exists(), "the site is locked");
        assert_eq!(self.lab.tmp_entries(), [""; 0], "left on the server");
    }
}

/// The `build:` line of a run log.
#[track_caller]
fn build_line(log: &str) -> &str {
    let mut lines = log.lines().filter(|line| line.contains(" build: "));
    let line = lines.next().expect("a build line");
    assert_eq!(lines.next(), None, "{log}");
    line
}

#[test]
fn a_build_in_a_container_is_installed_and_then_one_from_the_cache_without_an_engine() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let (text, errors, log) = shop.install(&["--container"]);
    let source = "Source   wp-rocket · branch:develop · version 1.0 (built after confirmation; \
                  cache used when possible; in a container)\n\n";
    assert!(text.starts_with(source), "{text}");
    assert!(
        text.contains("\n  Version: 1.0\n  Container: PHP 7.4 (docker)\n"),
        "{text}"
    );
    assert_eq!(errors.matches(COST).count(), 1, "{errors}");
    assert!(build_line(&log).ends_with(" container yes"), "{log}");
    assert_eq!(shop.lab.wp_plugins(), "wp-rocket inactive\n");
    assert_eq!(shop.places(), [true]);
    assert!(is_idle(&docker), "no container is left");

    // The cache needs no engine
    docker.forbid();
    let asked = calls(&docker);
    let (text, errors, log) = shop.install(&["--container"]);
    assert!(text.starts_with(source), "{text}");
    assert!(
        text.contains("\n  Version: 1.0\n  Container: yes\n"),
        "{text}"
    );
    assert!(!errors.contains("image"), "{errors}");
    assert!(build_line(&log).ends_with(" container yes"), "{log}");
    assert_eq!((calls(&docker), shop.places().len()), (asked, 1));
}

#[test]
fn an_install_does_not_depend_on_the_stack_the_system_gives() {
    let Some(shop) = Shop::new() else { return };
    shop.engine("docker");
    let apvm = shop.sandbox().command_with_small_stack();
    let args = [ROCKET, &["-y", "--container"]].concat();
    Shop::ended(shop.prepared(apvm, &args), 0);
    assert_eq!(shop.places(), [true]);
    assert_eq!(shop.lab.wp_plugins(), "wp-rocket inactive\n");
}

#[test]
fn the_config_file_makes_containers_the_default_and_an_option_comes_before_it() {
    let Some(shop) = Shop::new() else { return };
    let (docker, podman) = (shop.engine("docker"), shop.engine("podman"));
    // Without either, all is as ever
    let (plain, _, log) = shop.install(&["--no-cache"]);
    assert!(!plain.contains("ontainer"), "{plain}");
    assert!(!log.contains("container"), "{log}");

    shop.set("container", "true");
    let (text, _, log) = shop.install(&["--no-cache"]);
    assert!(text.contains(IN_CONTAINER), "{text}");
    assert!(text.contains("  Container: PHP 7.4 (docker)\n"), "{text}");
    assert!(build_line(&log).ends_with(" container yes"), "{log}");

    shop.set("container-engine", "podman");
    let asked = calls(&docker);
    let (text, errors, _) = shop.install(&["--no-cache"]);
    assert!(text.contains("  Container: PHP 7.4 (podman)\n"), "{text}");
    assert!(errors.contains(" kept by podman ("), "{errors}");

    // Once on the system
    let calls_before = calls(&podman);
    let (text, _, log) = shop.install(&["--no-cache", "--no-container"]);
    assert!(!text.contains("ontainer"), "{text}");
    assert!(!log.contains("container"), "{log}");
    assert_eq!(calls(&podman), calls_before);

    // The engine counts for the option too
    shop.set("container", "false");
    let (text, _, _) = shop.install(&["--no-cache", "--container"]);
    assert!(text.contains("  Container: PHP 7.4 (podman)\n"), "{text}");
    assert_eq!(calls(&docker), asked, "Docker is left alone");
    assert_eq!(shop.places(), [false, true, true, false, true]);
}

#[test]
fn without_an_engine_no_site_is_touched_and_nothing_is_built_here_instead() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    docker.answer("ps", "echo 'Cannot connect to the daemon' >&2; exit 1");
    // The same words as from `apvm build`
    let build = [&["build"], ROCKET, &["--container"]].concat();
    let mut command = shop.sandbox().command_for(Path::new(APVM));
    let path = placed::path(shop.sandbox());
    let built = command.args(build).env("PATH", path).output();
    let built = stderr(&built.expect("apvm runs"));
    let error = &built[built.find("Error: ").expect("an error")..];
    assert!(error.contains("docker is installed but does not answer"));
    assert!(error.ends_with(&format!("\n{WAY_OUT}\n")), "{error}");

    let mut asked = &["--container"][..];
    // By default: the same, never silently on the system
    for _ in 0..2 {
        let before = shop.lab.run_logs();
        let args = [ROCKET, asked].concat();
        let out = shop.run(&args, 1);
        assert!(stderr(&out).ends_with(error), "{}", stderr(&out));
        assert!(stdout(&out).contains(IN_CONTAINER), "{}", stdout(&out));
        let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
        let last = log.lines().last().expect("a line");
        assert!(
            last.contains("failed: container_unavailable: docker is installed but "),
            "{log}"
        );
        assert!(!log.contains("no-container"), "no advice in a log: {log}");

        let out = shop.run(&[&args[..], &["--json"]].concat(), 1);
        assert_eq!(stderr(&out).matches(WAY_OUT).count(), 1);
        let document = lab::json(&out);
        assert_eq!(document["error"]["code"], "container_unavailable");
        let hint = json!({"kind": "hint", "message": WAY_OUT});
        let notices = document["notices"].as_array().expect("notices");
        assert!(notices.contains(&hint), "{document}");

        shop.set("container", "true");
        asked = &[];
    }
    assert_eq!(shop.places(), [false; 0]);
    shop.assert_site_untouched();
}

#[test]
fn a_plan_says_where_it_is_built_if_it_is_no_release() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    shop.set("container", "true");
    let pro = |git_ref| ["backwpup", git_ref, "--variants", "pro-en"];
    // A release is only downloaded, and only the lookup tells what a version is
    let rocket = |git_ref| ["wp-rocket", git_ref, "--ver", "1.0"];
    let version = "; in a container unless it is a release)\n\n";
    for (args, more, source, logged) in [
        (pro("release:v5.6.8"), &[][..], ")\n\n", "no-cache no"),
        (pro("release:latest"), &["--container"], ")\n\n", "no"),
        (pro("5.6.8"), &[], version, " container unless-release"),
        (pro("branch:develop"), &[], IN_CONTAINER, " container yes"),
        // apvm downloads no release of WP Rocket
        (rocket("v3.20.1"), &[], IN_CONTAINER, " container yes"),
    ] {
        let before = shop.lab.run_logs();
        let out = shop.run(&[&args[..], &["--dry-run"], more].concat(), 0);
        let text = stdout(&out);
        let first = text.split_inclusive("\n\n").next().expect("a source");
        assert!(
            first.starts_with("Source ") && first.ends_with(source),
            "{text}"
        );
        let says = first.contains("container");
        assert_eq!(says, source.contains("container"), "{args:?}: {first}");
        let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
        let line = build_line(&log);
        assert!(line.ends_with(logged), "{line}");
        assert_eq!(line.contains("container"), says, "{line}");
    }
    assert_eq!(calls(&docker), 0);
}

#[test]
fn a_config_file_that_can_not_be_read_stops_the_build_and_not_the_plan() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let file = shop.sandbox().config_file();
    fs::create_dir_all(file.parent().expect("a directory")).expect("its directory");
    fs::write(&file, r#"{"container": "ghp_FAKESECRET"}"#).expect("config");
    let warning = "the build will be refused until the config file is repaired, with \
        --no-container too: ";
    // What is said of the place: the end of the `Source` line, of the log's
    // `build:` line, the field
    for (option, source, logged, field) in [
        (
            &[][..],
            "; not known whether in a container)\n\n",
            " container unknown",
            "unknown",
        ),
        (&["--container"], IN_CONTAINER, " container yes", "yes"),
        (
            &["--no-container"],
            "when possible)\n\n",
            "no-cache no",
            "no",
        ),
    ] {
        let dry_run = [ROCKET, &["--dry-run"], option].concat();
        let before = shop.lab.run_logs();
        let out = shop.run(&dry_run, 0);
        let (text, errors) = (stdout(&out), stderr(&out));
        assert!(text.contains(source), "{option:?}: {text}");
        assert_eq!(errors.matches(warning).count(), 1, "{errors}");
        // Why, and where
        let reason = "invalid type: string \"ghp_FAKESECRET\", expected a boolean";
        let is_whole = errors.contains(reason) && errors.contains("config.json");
        assert!(is_whole, "{errors}");
        let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
        assert!(build_line(&log).ends_with(logged), "{option:?}: {log}");

        let planned = lab::json(&shop.run(&[&dry_run[..], &["--json"]].concat(), 0));
        assert_eq!(planned["source"]["container"], field);
        let warnings = planned["warnings"].as_array().expect("warnings");
        assert_eq!(warnings.len(), 1, "{planned}");

        // The build is refused with any of them
        let out = shop.run(&[ROCKET, &["--json"], option].concat(), 1);
        let document = lab::json(&out);
        assert_eq!(document["error"]["code"], "invalid_input", "{option:?}");
        let notices = document["notices"].as_array().expect("notices");
        let told = notices
            .iter()
            .filter(|it| it["kind"] == "config_unreadable");
        assert_eq!(told.count(), 1, "{document}");
        for told in [planned, document] {
            assert!(!told.to_string().contains("SECRET"), "{told}");
        }
    }
    assert_eq!((shop.places(), calls(&docker)), (vec![], 0));
    shop.assert_site_untouched();
}

#[test]
fn code_of_others_is_asked_about_as_for_a_container_and_yes_to_the_plan_is_no_answer() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let origin = "https://github.com/jay/wp-rocket";
    git(&shop.repo, &["remote", "add", "origin", origin]);
    let repo = shop.repo.to_str().expect("UTF-8");
    let clone = ["wp-rocket", "HEAD", "--ver", "1.0", "--repo", repo, "-y"];
    let clone = [&clone[..], &["--container"]].concat();

    // Nobody to ask
    let told = stderr(&shop.run(&clone, 1));
    assert!(told.contains("re-run with --trust-fork"), "{told}");
    let ask = |answer: &[u8]| {
        let terminal = Terminal::with(b"").then_at("[y/N]", answer);
        let out = terminal.run_on(shop.command(&clone), Streams::ALL);
        (out.status.code(), terminal.told().replace("\r\n", "\n"))
    };
    let question = "   Building it runs that code's npm/composer scripts in a container: they \
        cannot read your files,\n";
    let (exit, told) = ask(b"n\n");
    assert_eq!(exit, Some(1), "{told}");
    assert!(told.contains(question), "{told}");
    assert_eq!(calls(&docker), 0, "no engine before a yes");
    shop.assert_site_untouched();

    // Approved up front, and no engine: nobody is sent to the system
    docker.answer("ps", "exit 1");
    for json in [&[][..], &["--json"]] {
        let out = shop.run(&[&clone[..], &["--trust-fork"], json].concat(), 1);
        let told = format!("{}{}", stdout(&out), stderr(&out));
        assert!(told.contains("docker is installed but does not answer"));
        assert!(!told.contains("no-container"), "{told}");
    }
    shop.assert_site_untouched();
    docker.builds();
    docker.answer("ps", "exit 0");

    let (exit, told) = ask(b"y\n");
    assert_eq!(exit, Some(0), "{told}");
    assert!(told.contains(question), "{told}");
    assert_eq!(told.matches(COST).count(), 1, "{told}");
    assert!(told.contains("; not cached; in a container)"), "{told}");
    assert_eq!(shop.places(), [true]);
    assert_eq!(shop.lab.wp_plugins(), "wp-rocket inactive\n");
}

/// The advice of a build on this system: in the question or after the refusal,
/// else before its commands; `-y` changes neither. In the run log and the
/// document too.
#[test]
fn an_install_on_this_system_advises_a_container_once_and_logs_it() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let safer = "Safer: add --container. The scripts then run in a container and cannot read your \
        files, keys or token. They still reach the internet and your network, and the zip still \
        holds this code.";
    let logged = |log: &str| {
        let lines = log.lines().filter_map(|line| line.split_once(" advice: "));
        let lines: Vec<_> = lines.map(|(_, advice)| advice.to_string()).collect();
        lines
    };
    let origin = "https://github.com/jay/wp-rocket";
    git(&shop.repo, &["remote", "add", "origin", origin]);
    let repo = shop.repo.to_str().expect("UTF-8");
    let clone = [
        "wp-rocket",
        "HEAD",
        "--ver",
        "1.0",
        "--repo",
        repo,
        "--force",
    ];

    // Nobody to ask
    for (more, count) in [(&["-y"][..], 1), (&["-y", "--no-container"], 0)] {
        let before = shop.lab.run_logs();
        let args = [&clone[..], more, &["--json"]].concat();
        let out = shop.run(&args, 1);
        let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
        assert_eq!(logged(&log), vec![safer; count], "{log}");
        assert!(log.contains("failed: not_approved: Local repository"));
        let errors = stderr(&out);
        assert_eq!(errors.matches(safer).count(), count, "{errors}");
        let document = lab::json(&out);
        let error = document["error"]["message"].as_str().expect("text");
        assert!(error.ends_with("re-run with --trust-fork to build it"));
        let notice = json!({"kind": "container_advice", "message": safer});
        let notices = document["notices"].as_array().expect("notices");
        let told = notices.iter().filter(|it| **it == notice).count();
        assert_eq!(told, count, "{document}");
    }
    shop.assert_site_untouched();

    // In the question
    let asked = calls(&docker);
    let args = [&clone[..], &["-y"]].concat();
    for (answer, exit) in [(&b"n\n"[..], 1), (b"y\n", 0)] {
        let before = shop.lab.run_logs();
        let terminal = Terminal::with(b"").then_at("[y/N]", answer);
        let out = terminal.run_on(shop.command(&args), Streams::ALL);
        let told = terminal.told().replace("\r\n", "\n");
        assert_eq!(out.status.code(), Some(exit), "{told}");
        let lines = format!("   {}\n   Commit: ", safer.replace(". ", ".\n   "));
        assert!(told.contains(&lines), "{told}");
        assert_eq!(told.matches("--container").count(), 1, "{told}");
        let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
        assert_eq!(logged(&log), [safer], "{log}");
    }
    assert_eq!(calls(&docker), 3 * asked, "one look for each command");

    // Approved up front, then trusted code with another PHP
    let (_, errors, log) = {
        let before = shop.lab.run_logs();
        let out = shop.run(&[&args[..], &["--trust-fork"]].concat(), 0);
        let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
        (stdout(&out), stderr(&out), log)
    };
    assert!(errors.contains(&format!("⚠ {safer}\n")), "{errors}");
    assert_eq!(logged(&log), [safer]);

    let main = shop.repo.join("wp-rocket.php");
    let source = fs::read_to_string(&main).expect("the plugin");
    fs::write(main, source.replace("PHP: 7.4", "PHP: 8.0")).expect("the plugin");
    git(&shop.repo, &["commit", "-q", "-a", "-m", "PHP 8.0"]);
    let advice = "To build with PHP 8.0, add --container (docker is ready).";
    let (_, errors, log) = shop.install(&[]);
    assert!(errors.contains(&format!("⚠ {advice}\n")), "{errors}");
    assert!(!errors.contains("Safer"), "{errors}");
    let logged = logged(&log);
    assert_eq!(logged.len(), 2, "{log}");
    assert!(logged[0].starts_with("This system builds with PHP 7.4"));
    assert_eq!(logged[1], advice);

    // Nothing to build
    let asked = calls(&docker);
    let (_, errors, _) = shop.install(&[]);
    assert!(!errors.contains(advice), "{errors}");
    assert_eq!(calls(&docker), asked);
}

/// The line is lost; the install, its run log and the notice are not.
#[test]
fn advice_stops_no_install_whose_stderr_can_not_be_written() {
    let Some(shop) = Shop::new() else { return };
    shop.engine("docker");
    let main = shop.repo.join("wp-rocket.php");
    let source = fs::read_to_string(&main).expect("the plugin");
    fs::write(main, source.replace("PHP: 7.4", "PHP: 8.0")).expect("the plugin");
    git(&shop.repo, &["commit", "-q", "-a", "-m", "PHP 8.0"]);
    let advice = "To build with PHP 8.0, add --container (docker is ready).";
    for more in [&[][..], &["--json"]] {
        for (what, broken) in unwritable() {
            // Without `--ver`: its warning, one of the build, needs a stderr
            let args = [&ROCKET[..2], &["--force", "-y", "--no-cache"], more].concat();
            let before = shop.lab.run_logs();
            let mut command = shop.command(&args);
            let out = command.stderr(broken).output().expect("apvm runs");
            assert_exit(&out, 0);
            let log = fs::read_to_string(shop.lab.new_log(&before)).expect("the log");
            assert!(log.contains(&format!("advice: {advice}")), "{what}: {log}");
            let is_in_document = stdout(&out).contains(advice);
            assert_eq!(is_in_document, !more.is_empty(), "{what} {more:?}");
        }
    }
}

/// The three private libraries of BackWPup: the question names them (T7), and
/// so does a warning once the code is approved (T8), before they are fetched.
#[test]
fn code_of_others_for_backwpup_is_told_of_as_getting_its_private_libraries() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let main = "<?php\n/*\nPlugin Name: BackWPup\nRequires PHP: 7.4\n*/\n";
    for (name, content) in [
        ("backwpup.php", main),
        ("composer.lock", r#"{"packages":[]}"#),
    ] {
        fs::write(shop.repo.join(name), content).expect("a file");
    }
    git(&shop.repo, &["add", "."]);
    git(&shop.repo, &["commit", "-q", "-m", "BackWPup"]);
    let origin = "https://github.com/jay/backwpup-pro";
    git(&shop.repo, &["remote", "add", "origin", origin]);
    let repo = shop.repo.to_str().expect("UTF-8");
    let clone = ["backwpup", "HEAD", "--variants", "free", "--repo", repo];
    let clone = [&clone[..], &["-y", "--container"]].concat();

    let gets = "gets the 3 private libraries backwpup needs, with their history, and could send \
        them out.";
    let terminal = Terminal::with(b"").then_at("[y/N]", b"n\n");
    let out = terminal.run_on(shop.command(&clone), Streams::ALL);
    let told = terminal.told().replace("\r\n", "\n");
    assert_eq!(out.status.code(), Some(1), "{told}");
    let question = format!("you install it on.\n   It also {gets}\n   Commit: ");
    assert!(told.contains(&question), "{told}");
    assert_eq!(calls(&docker), 0, "no engine before a yes");

    // Without a token none can be fetched
    let out = shop.run(&[&clone[..], &["--trust-fork", "--json"]].concat(), 1);
    let warning = format!("This code {gets}");
    let errors = stderr(&out);
    let warned = errors.find(&format!("⚠ {warning}\n")).expect("a warning");
    let needs = "backwpup needs the private repository wp-media/backwpup-archiver, which apvm's \
        GitHub token cannot read";
    assert!(errors.find(needs).expect("an error") > warned, "{errors}");
    let document = lab::json(&out);
    assert_eq!(document["error"]["code"], "build_failed");
    let notice = json!({"kind": "build", "message": warning});
    let notices = document["notices"].as_array().expect("notices");
    assert!(notices.contains(&notice), "{document}");
    shop.assert_site_untouched();
}

#[test]
fn a_plugin_that_does_not_say_its_php_is_built_with_the_oldest_and_told_so() {
    let Some(shop) = Shop::new() else { return };
    shop.engine("docker");
    let main = shop.repo.join("wp-rocket.php");
    let source = fs::read_to_string(&main).expect("the plugin");
    fs::write(main, source.replace(" * Requires PHP: 7.4\n", "")).expect("the plugin");
    git(&shop.repo, &["commit", "-q", "-a", "-m", "Any PHP"]);
    let warning = "wp-rocket does not say which PHP it needs (no usable 'Requires PHP' in \
        wp-rocket.php): building with PHP 7.4, the oldest a container can have";
    let out = shop.run(&[ROCKET, &["--container", "--json"]].concat(), 0);
    assert_eq!(stderr(&out).matches(&format!("⚠ {warning}\n")).count(), 1);
    let document = lab::json(&out);
    let notices = document["notices"].as_array().expect("notices");
    let count = |kind: &str, message: &str| {
        let notice = json!({"kind": kind, "message": message});
        notices.iter().filter(|it| **it == notice).count()
    };
    assert_eq!(count("build", warning), 1, "{document}");
    assert_eq!(count("container_image", COST.trim_end()), 1, "{document}");
    assert_eq!(document["source"]["container"], "yes");
    let container = json!({"php": "7.4", "engine": "docker"});
    assert_eq!(document["build"]["container"], container);
}

#[test]
fn a_build_that_fails_or_takes_too_long_ends_its_container_and_touches_no_site() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let fail = placed::mark(shop.sandbox(), "fail");
    let container = [ROCKET, &["--container"]].concat();
    let told = stderr(&shop.run(&container, 1));
    assert!(
        told.contains("Error: Build error: ") && told.contains("no such package"),
        "{told}"
    );
    assert!(!told.contains(WAY_OUT), "its own fault: {told}");
    assert!(is_idle(&docker));

    fs::remove_file(fail).expect("the mark");
    placed::mark(shop.sandbox(), "stall");
    let limit = "--build-step-timeout";
    let told = stderr(&shop.run(&[&container[..], &[limit, "5"]].concat(), 1));
    assert!(told.contains(&format!("raise the limit with {limit}")));
    until("the container was let go", || is_idle(&docker));
    shop.assert_site_untouched();
}

#[test]
fn an_interrupted_build_leaves_no_container_and_no_lock() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    let stall = placed::mark(shop.sandbox(), "stall");
    let mut command = shop.command(&[ROCKET, &["--container"]].concat());
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut apvm = spawn_retrying_busy(|| command.spawn()).expect("apvm starts");
    until("Composer runs in the container", || shop.places() == [true]);
    assert!(!is_idle(&docker), "the container runs");
    // What Ctrl-C sends
    let sent = Command::new("kill")
        .args(["-INT", &apvm.id().to_string()])
        .status();
    assert!(sent.expect("kill runs").success());
    let ended = apvm.wait().expect("ended");
    assert!(!ended.success(), "{ended}");
    until("the container was let go", || is_idle(&docker));
    fs::remove_file(stall).expect("the mark");
    shop.assert_site_untouched();
}

#[test]
fn nothing_is_asked_of_an_engine_when_no_site_needs_the_build() {
    let Some(shop) = Shop::new() else { return };
    let docker = shop.engine("docker");
    shop.install(&["--no-container"]);
    docker.forbid();
    let skip = ["--container", "--if-installed", "skip", "--json"];
    let document = lab::json(&shop.run(&[ROCKET, &skip].concat(), 0));
    assert_eq!(document["build"], Value::Null);
    assert_eq!(document["source"]["container"], "yes");
    let planned = [ROCKET, &["--container", "--force", "--dry-run"]].concat();
    shop.run(&planned, 0);
    assert_eq!(calls(&docker), 0);
}

#[test]
fn verbose_tells_the_cost_of_the_image_once_among_the_steps() {
    let Some(shop) = Shop::new() else { return };
    shop.engine("docker");
    let (_, errors, _) = shop.install(&["--container", "--verbose"]);
    let (before, after) = errors.split_once(COST).expect("the cost");
    assert!(before.contains("Preparing the container (docker, PHP 7.4)\n"));
    assert!(after.contains("  > Making the container image (docker, PHP 7.4)\n"));
    assert!(!after.contains(COST), "{errors}");
}

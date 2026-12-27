//! `apvm wp install --license` end to end with the real binary: the zip that
//! reaches the site has the license (issue #1), and the key is nowhere else.
//! A default license never reaches a site.
//!
//! The plugin is a stand-in ([`common::rocket`]) packaged by the real `rsync`
//! and `zip`, the server is `fake-ssh` ([`lab`]); no network. Every run has
//! `--verbose` and `RUST_LOG=trace`, so its output shows all that apvm can
//! tell.
#![cfg(unix)]

mod common;
#[path = "common/lab.rs"]
mod lab;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

use common::key::{self, KEY, assert_no_key, find_key, unzipped};
use common::rocket::{self, EMPTY_LICENSE};
use common::terminal::{Streams, Terminal};
use common::{APVM, assert_exit, spawn_retrying_busy, stderr, stdout, unwritable};
use lab::{Lab, set_mode};

/// Installing the stand-in from GitHub, as git here has it. 1.0 is the only
/// version the fake WP-CLI installs.
const ROCKET: &[&str] = &["-s", "lab", "wp-rocket", "branch:develop", "--ver", "1.0"];

/// The options that put the license into the zip.
const LICENSE: &[&str] = &["--license", "reseller"];

/// The server with its site `lab`, a repository of the stand-in, and the
/// license `reseller` stored.
struct Shop {
    lab: Lab,
}

impl Shop {
    /// `None` when this machine lacks a tool.
    fn new() -> Option<Self> {
        let lab = Lab::new()?;
        lab.lifecycle_site("");
        rocket::add_repository(&lab.sandbox);
        if !rocket::has_tools(&rocket::path(&lab.sandbox), &["rsync", "zip"]) {
            return None;
        }
        // The server checks uploads by their hash, which it prints.
        let sums = ["sha256sum", "shasum"];
        let (name, tool) = sums.iter().find_map(|it| Some((it, lab::which(it)?)))?;
        symlink(tool, lab.path("bin").join(name)).expect("link");
        key::store(&lab.sandbox);
        fs::create_dir(lab.sandbox.scratch().join("tmp")).expect("temporary directory");
        let shop = Self { lab };
        shop.keep_uploads();
        Some(shop)
    }

    /// Make the server's `wp` keep the last zip it installs, as
    /// [`Self::uploaded`]: the fake one unpacks none.
    fn keep_uploads(&self) {
        let wp = self.lab.path("bin/wp");
        fs::remove_file(&wp).expect("the link");
        let script = format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n\tcase $arg in\n\t*/package-*.zip) cat \"$arg\" \
             >'{}' ;;\n\tesac\ndone\nexec '{}' \"$@\"\n",
            self.uploaded().display(),
            lab::fake("fake-wp").display(),
        );
        fs::write(&wp, script).expect("wp");
        set_mode(&wp, 0o755);
    }

    /// The last zip installed on the site.
    fn uploaded(&self) -> PathBuf {
        self.lab.path("uploaded.zip")
    }

    /// The license's file in [`Self::uploaded`].
    #[track_caller]
    fn uploaded_license(&self) -> String {
        let zip = fs::read(self.uploaded()).expect("a zip was installed");
        let files = unzipped(&zip).expect("a zip");
        let file = files
            .into_iter()
            .find(|(name, _)| name == "wp-rocket/licence-data.php");
        String::from_utf8(file.expect("in the zip").1).expect("UTF-8")
    }

    /// `apvm --verbose wp install <args>` that logs everything, ready to run.
    fn command(&self, args: &[&str]) -> Command {
        let sandbox = &self.lab.sandbox;
        let mut command = sandbox.command_for(Path::new(APVM));
        command
            .env("PATH", rocket::path(sandbox))
            .env("TMPDIR", sandbox.scratch().join("tmp"))
            .env("RUST_LOG", "trace")
            // Nothing listens there: a download fails.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .args(["--verbose", "wp", "install"])
            .args(args);
        command
    }

    /// Run `command` with nobody to ask; its output must not hold the key.
    #[track_caller]
    fn output_of(&self, mut command: Command, exit: i32) -> Output {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = spawn_retrying_busy(|| command.spawn())
            .and_then(std::process::Child::wait_with_output)
            .expect("apvm runs");
        assert_no_key(&format!("{}{}", stdout(&out), stderr(&out)));
        assert_exit(&out, exit);
        out
    }

    /// Run [`Self::command`], which must succeed.
    #[track_caller]
    fn install(&self, args: &[&[&str]]) -> Output {
        self.output_of(self.command(&args.concat()), 0)
    }

    /// Every file here and on the server that holds the key, but the license
    /// file and [`Self::uploaded`].
    fn holding_the_key(&self) -> Vec<PathBuf> {
        let sandbox = &self.lab.sandbox;
        let mut found = Vec::new();
        for dir in [
            sandbox.home(),
            sandbox.cwd(),
            sandbox.scratch(),
            &self.lab.base,
        ] {
            find_key(dir, &mut found);
        }
        // Proof that the search finds it.
        let stored = sandbox.licenses_file();
        assert!(found.contains(&stored), "not in the license file");
        found.retain(|file| *file != stored && *file != self.uploaded());
        found
    }

    /// Check that neither side keeps a temporary file of a run.
    #[track_caller]
    fn assert_nothing_left(&self) {
        let left = fs::read_dir(self.lab.sandbox.scratch().join("tmp")).expect("a directory");
        let left = left.map(|entry| entry.expect("entry").file_name().into_string());
        let mut left: Vec<String> = left.map(|name| name.expect("UTF-8")).collect();
        // macOS's `git` is a launcher that keeps a file of its own there.
        left.retain(|name| !name.starts_with("xcrun_db"));
        assert_eq!(left, [""; 0], "left on this machine");
        assert_eq!(self.lab.tmp_entries(), [""; 0], "left on the server");
    }

    /// The text of every run log.
    fn logs(&self) -> String {
        let logs = self.lab.run_logs();
        logs.iter()
            .map(|log| fs::read_to_string(log).expect("a log"))
            .collect()
    }
}

/// The SHA-256 hashes in `text`.
fn hashes_in(text: &str) -> Vec<&str> {
    text.split(|it: char| !it.is_ascii_hexdigit())
        .filter(|word| word.len() == 64)
        .collect()
}

/// `text` without the log lines that `RUST_LOG` adds, for stdout parsed as one
/// document.
#[track_caller]
fn document(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(out)))
}

#[test]
fn the_zip_installed_has_the_license_and_the_key_is_nowhere_else() {
    let Some(shop) = Shop::new() else { return };
    let filled = EMPTY_LICENSE
        .replace("'WP_ROCKET_KEY', ''", "'WP_ROCKET_KEY', 'fakekey1'")
        .replace(
            "'WP_ROCKET_EMAIL', ''",
            "'WP_ROCKET_EMAIL', 'qa@example.test'",
        );

    // A dry run builds nothing.
    let out = shop.install(&[ROCKET, LICENSE, &["--dry-run"]]);
    let source = "Source   wp-rocket · branch:develop · version 1.0 (built after confirmation; \
                  cache used when possible; license reseller)\n\n";
    assert!(stdout(&out).starts_with(source), "{}", stdout(&out));
    assert!(!shop.uploaded().exists());

    let out = shop.install(&[ROCKET, LICENSE, &["--activate"]]);
    let text = stdout(&out);
    assert!(text.starts_with(source), "{text}");
    assert_eq!(text.matches("\n  License: reseller\n").count(), 1, "{text}");
    // The file is temporary: there is nothing to share.
    let told = format!("{text}{}", stderr(&out));
    assert!(!told.contains("do not share"), "{told}");
    assert_eq!(shop.lab.wp_plugins(), "wp-rocket active\n");
    assert_eq!(shop.uploaded_license(), filled);
    shop.assert_nothing_left();
    assert_eq!(shop.holding_the_key(), [""; 0].map(PathBuf::from));
    assert!(
        shop.logs().contains(" license 'reseller'"),
        "{}",
        shop.logs()
    );
    // The key could be guessed from the zip's hash.
    assert_eq!(hashes_in(&shop.logs()), [""; 0]);

    // Once more, from the cache, which has it without the key.
    let again = ["--force", "-y", "--json"];
    let told = document(&shop.install(&[ROCKET, LICENSE, &again]));
    assert_eq!(told["source"]["license"], "reseller");
    assert_eq!(told["build"]["license"], "reseller");
    assert_eq!(told["build"]["artifacts"][0]["origin"], "cache");
    let name = "wp-rocket-1.0-licensed-reseller.zip";
    assert_eq!(told["packages"][0]["file"], name);
    let notices = told["notices"].as_array().cloned().unwrap_or_default();
    assert!(
        notices.iter().all(|it| it["kind"] != "license_in_zip"),
        "{told}"
    );
    assert_eq!(shop.uploaded_license(), filled);
    shop.assert_nothing_left();
    assert_eq!(shop.holding_the_key(), [""; 0].map(PathBuf::from));

    // And without the option: as built.
    let told = document(&shop.install(&[ROCKET, &again]));
    assert_eq!(told["source"]["license"], Value::Null);
    assert_eq!(told["build"]["license"], Value::Null);
    assert_eq!(told["packages"][0]["file"], "wp-rocket-1.0.zip");
    assert_eq!(shop.uploaded_license(), EMPTY_LICENSE);
    // Proof that the search for hashes finds one.
    assert_ne!(hashes_in(&shop.logs()), [""; 0]);
}

/// Run `apvm wp install <args>` with `env`, which must be refused as
/// `invalid_input` with `message` before a site is reached: in text, with
/// `--json` and with `--dry-run`.
#[track_caller]
fn assert_refused(shop: &Shop, args: &[&str], env: &[(&str, &Path)], message: &str) {
    for more in [
        &[][..],
        &["--json"],
        &["--dry-run"],
        &["--dry-run", "--json"],
    ] {
        let mut command = shop.command(&[args, more].concat());
        command.envs(env.iter().copied());
        let out = shop.output_of(command, 1);
        let told = stderr(&out);
        let last = told.lines().last().unwrap_or_default();
        assert!(
            last.starts_with("Error: ") && last.contains(message),
            "{args:?}: {told}"
        );
        if more.contains(&"--json") {
            let error = document(&out)["error"].take();
            assert_eq!(error["code"], "invalid_input", "{args:?}: {error}");
            assert_eq!(json!(last.trim_start_matches("Error: ")), error["message"]);
        } else {
            assert_eq!(stdout(&out), "", "{args:?}");
        }
    }
    assert_eq!(shop.lab.wp_calls(), [""; 0], "{args:?}: a site was reached");
    assert_eq!(shop.logs(), "", "{args:?}: a run was logged");
}

#[test]
fn an_unusable_license_and_a_key_typed_anywhere_are_refused_before_any_site() {
    let Some(shop) = Shop::new() else { return };
    let unknown = "no license has that name (stored: reseller)";
    assert_refused(&shop, &[ROCKET, &["--license", KEY]].concat(), &[], unknown);
    let imagify = [&["-s", "lab", "imagify", "develop"], LICENSE].concat();
    let not_supported = "'imagify' takes no license: only wp-rocket does";
    assert_refused(&shop, &imagify, &[], not_supported);

    let holds = |argument: &str| format!("{argument} contains a stored license key");
    let licensed = [ROCKET, LICENSE].concat();
    for more in [
        ["-s", KEY],
        ["-g", KEY],
        ["--server", KEY],
        ["--zip", "x/FAKEKEY1.zip"],
    ] {
        let argument = match more[0] {
            "-s" => "--site",
            "-g" => "--group",
            other => other,
        };
        assert_refused(
            &shop,
            &[&licensed[..], &more].concat(),
            &[],
            &holds(argument),
        );
    }
    let plugin = [&["-s", "lab", KEY, "develop"], LICENSE].concat();
    assert_refused(&shop, &plugin, &[], &holds("<PLUGIN>"));

    // The package would be built in the cache.
    let cache = shop.lab.sandbox.cache_env_dir();
    let inside = cache.join("tmp");
    fs::create_dir_all(&inside).expect("a folder");
    assert_refused(&shop, &licensed, &[("TMPDIR", &inside)], "cache");
    fs::remove_dir_all(&cache).expect("removed");

    // The config says where the cache is.
    fs::write(shop.lab.sandbox.config_file(), "{ broken").expect("config");
    let out = shop.output_of(shop.command(&[&licensed[..], &["--dry-run"]].concat()), 1);
    assert_eq!(stdout(&out), "");
    assert_eq!(shop.lab.wp_calls(), [""; 0]);
    // Without a license, a plan still needs no config.
    shop.install(&[ROCKET, &["--dry-run"]]);
}

#[test]
fn a_pasted_license_option_is_refused_unrepeated() {
    let Some(shop) = Shop::new() else { return };
    let pasted = "–license=fakekey1";
    for args in [
        // The reference is forgotten: clap takes both for values.
        &["-s", "lab", "wp-rocket", pasted][..],
        // As the value of the option before it.
        &["-s", "–license", KEY, "develop"],
        &["-s", pasted, "wp-rocket", "develop"],
        &["-s", "lab", "--zip", pasted],
        &["-s", "lab", "wp-rocket", "develop", "--ver", pasted],
    ] {
        for more in [&[][..], &["--json"]] {
            let out = shop.output_of(shop.command(&[args, more].concat()), 2);
            let told = stderr(&out);
            assert!(told.contains("the option is '--license <NAME>'"), "{told}");
        }
    }
    assert_eq!(shop.lab.wp_calls(), [""; 0]);
    assert_eq!(shop.logs(), "", "a run was logged");
}

#[test]
fn a_default_license_never_reaches_a_site_and_is_told_so() {
    let Some(shop) = Shop::new() else { return };
    // Without log lines, to compare.
    let unlogged = |args: &[&[&str]]| {
        let mut command = shop.command(&args.concat());
        command.env_remove("RUST_LOG");
        command
    };
    let install = |more: &[&str]| shop.output_of(unlogged(&[ROCKET, more]), 0);
    let before = install(&["--dry-run"]);
    key::set_default(&shop.lab.sandbox);

    let text = "the default license is not used for installs: pass --license <NAME> to put one on \
                the sites, or --no-license";
    let warning = format!("warn  {text}\n");
    let listed = json!([{"kind": "default_license_not_used", "message": text}]);
    // The rest is as without a default, or with `--no-license`.
    let planned = install(&["--dry-run"]);
    assert_eq!(stdout(&planned), stdout(&before));
    assert_eq!(stderr(&planned), format!("{warning}{}", stderr(&before)));
    let silenced = install(&["--dry-run", "--no-license"]);
    assert_eq!(stdout(&silenced), stdout(&before));
    assert_eq!(stderr(&silenced), stderr(&before));
    let document_of = |more: &[&str]| document(&install(more));
    assert_eq!(document_of(&["--dry-run", "--json"])["warnings"], listed);

    // Installed for real, by a program and at a terminal.
    let told = document_of(&["--json"]);
    assert_eq!(told["warnings"], listed);
    assert_eq!(told["source"]["license"], Value::Null);
    assert_eq!(told["build"]["license"], Value::Null);
    assert_eq!(shop.uploaded_license(), EMPTY_LICENSE);
    fs::remove_file(shop.uploaded()).expect("removed");
    let terminal = Terminal::with(b"");
    let out = terminal.run_on(unlogged(&[ROCKET, &["--force", "-y"]]), Streams::ALL);
    let told = terminal.told();
    assert_eq!(out.status.code(), Some(0), "{told}");
    assert_eq!(told.matches(warning.trim_end()).count(), 1, "{told}");
    assert_eq!(shop.uploaded_license(), EMPTY_LICENSE);

    let told = document_of(&["--force", "-y", "--json", "--no-license"]);
    assert_eq!(told["warnings"], json!([]));
    assert_eq!(shop.uploaded_license(), EMPTY_LICENSE);
    assert_eq!(shop.holding_the_key(), [""; 0].map(PathBuf::from));
    assert!(!shop.logs().contains("license"), "{}", shop.logs());
}

#[test]
fn a_default_not_used_stops_no_install_whose_stderr_can_not_be_written() {
    let Some(shop) = Shop::new() else { return };
    key::set_default(&shop.lab.sandbox);
    // A build shown as text ends without a stderr, whatever licenses there are.
    for more in [&["--dry-run"][..], &["--force", "-y", "--json"]] {
        for (what, broken) in unwritable() {
            let sandbox = &shop.lab.sandbox;
            let mut command = sandbox.command_for(Path::new(APVM));
            command
                .env("PATH", rocket::path(sandbox))
                .env("TMPDIR", sandbox.scratch().join("tmp"))
                .args(["wp", "install"])
                .args([ROCKET, more].concat());
            let ran = command.stdin(Stdio::null()).stderr(broken).output();
            assert_exit(&ran.expect("apvm runs"), 0);
            if more[0] != "--dry-run" {
                assert_eq!(shop.uploaded_license(), EMPTY_LICENSE, "{what}");
                fs::remove_file(shop.uploaded()).expect("removed");
            }
        }
    }
}

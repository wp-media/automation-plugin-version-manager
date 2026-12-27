//! `apvm build --license` end to end with the real binary: a zip that WP
//! Rocket reads its license from (issue #1), and the key nowhere else. The
//! default license too: only a build typed at a terminal uses it.
//!
//! The plugin is a stand-in ([`common::rocket`]) packaged by the real `rsync`
//! and `zip`; no network. Every run has `--verbose` and `RUST_LOG=trace`, so
//! its output shows all that apvm can tell. The home, the cache, the
//! temporary files, the repository and what is delivered are all in the
//! sandbox, which is searched whole ([`Lab::holding_the_key`]).
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use apvm_core::{License, LicenseStore};
use serde_json::Value;

use common::key::{self, KEY, assert_no_key, find_key, unzipped};
use common::rocket::{self, DEVELOP, EMPTY_LICENSE};
use common::terminal::{Streams, Terminal};
use common::{APVM, Sandbox, assert_exit, spawn_retrying_busy, stderr, stdout, unwritable};

/// What a build delivers without a license, and with `reseller`.
const PLAIN: &str = "wp-rocket-3.23.5.zip";
const LICENSED: &str = "wp-rocket-3.23.5-licensed-reseller.zip";

/// The options that put the license into the zip.
const LICENSE: [&str; 2] = ["--license", "reseller"];

/// The warning that follows a licensed build.
const WARNING: &str = "The zip holds the key of license 'reseller': do not share it.";

/// What a refusal of an unknown name says.
const UNKNOWN: &str = "no license has that name (stored: reseller)";

// ---- the lab --------------------------------------------------------------

/// A repository of the stand-in, and the license `reseller` stored.
struct Lab {
    sandbox: Sandbox,
    repo: PathBuf,
}

impl Lab {
    /// `None` when this machine lacks a tool of the build.
    fn new() -> Option<Self> {
        let sandbox = Sandbox::new();
        let repo = rocket::add_repository(&sandbox);
        if !rocket::has_tools(&rocket::path(&sandbox), &["rsync", "zip"]) {
            return None;
        }
        fs::create_dir(sandbox.scratch().join("tmp")).expect("temporary directory");
        let lab = Self { sandbox, repo };
        key::store(&lab.sandbox);
        Some(lab)
    }

    /// `apvm <args>`, ready to run.
    fn quiet(&self, args: &[&str]) -> Command {
        let mut command = self.sandbox.command_for(Path::new(APVM));
        command
            .env("PATH", rocket::path(&self.sandbox))
            .env("TMPDIR", self.sandbox.scratch().join("tmp"))
            // Nothing listens there: a download fails.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .args(args);
        command
    }

    /// `apvm --verbose <args>` that logs everything, ready to run.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.quiet(&[&["--verbose"], args].concat());
        command.env("RUST_LOG", "trace");
        command
    }

    /// Run `command` with nobody to ask; its output must not hold the key.
    #[track_caller]
    fn output_of(&self, mut command: Command) -> Output {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = spawn_retrying_busy(|| command.spawn())
            .and_then(std::process::Child::wait_with_output)
            .expect("apvm runs");
        assert_no_key(&format!("{}{}", stdout(&out), stderr(&out)));
        out
    }

    /// Run `apvm build <args>`.
    #[track_caller]
    fn build(&self, args: &[&str]) -> Output {
        self.output_of(self.command(&[&["build"], args].concat()))
    }

    /// Build [`DEVELOP`] into `<scratch>/<out>` with `more` options, which
    /// must succeed.
    ///
    /// # Returns
    ///
    /// The one document, and that directory.
    #[track_caller]
    fn deliver(&self, out: &str, more: &[&str]) -> (Value, PathBuf) {
        let dir = self.sandbox.scratch().join(out);
        let path = dir.to_str().expect("UTF-8");
        let out = self.build(&[&DEVELOP[..], &[path, "--json"], more].concat());
        assert_exit(&out, 0);
        (document(&out), dir)
    }

    /// Every file of the sandbox that holds the key, but the license file.
    fn holding_the_key(&self) -> Vec<PathBuf> {
        let sandbox = &self.sandbox;
        let mut found = Vec::new();
        for dir in [sandbox.home(), sandbox.cwd(), sandbox.scratch()] {
            find_key(dir, &mut found);
        }
        // Proof that the search finds it.
        let stored = sandbox.licenses_file();
        assert!(found.contains(&stored), "not in the license file");
        found.retain(|file| *file != stored);
        found.sort();
        found
    }
}

/// The files of the zip at `path` ([`unzipped`]).
#[track_caller]
fn files_of(path: &Path) -> Vec<(String, Vec<u8>)> {
    unzipped(&fs::read(path).expect("delivered")).expect("a zip")
}

/// The content of the license's file among `files`.
#[track_caller]
fn license_file(files: &[(String, Vec<u8>)]) -> String {
    let file = files
        .iter()
        .find(|(name, _)| name == "wp-rocket/licence-data.php");
    String::from_utf8(file.expect("in the zip").1.clone()).expect("UTF-8")
}

/// The names in the directory `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).expect("a directory");
    let mut names: Vec<String> = entries
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

/// The one document on stdout.
#[track_caller]
fn document(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(out)))
}

/// The messages of the notices of `kind` in `document`.
fn notices(document: &Value, kind: &str) -> Vec<String> {
    let notices = document["notices"].as_array().cloned().unwrap_or_default();
    let of_kind = notices.iter().filter(|notice| notice["kind"] == kind);
    of_kind
        .map(|notice| notice["message"].as_str().expect("text").to_string())
        .collect()
}

// ---- the tests ------------------------------------------------------------

#[test]
fn a_license_is_in_the_delivered_zip_and_the_key_nowhere_else() {
    let Some(lab) = Lab::new() else { return };

    let (built, licensed) = lab.deliver("licensed", &LICENSE);
    assert_eq!(built["license"], "reseller");
    assert_eq!(built["artifacts"][0]["filename"], LICENSED);
    assert_eq!(built["artifacts"][0]["origin"], "built");
    assert_eq!(notices(&built, "license_in_zip"), [WARNING]);
    let delivered = fs::metadata(licensed.join(LICENSED)).expect("delivered");
    assert_eq!(built["artifacts"][0]["size"], delivered.len());

    // The same build once more: from the cache, which has it without the key.
    let (cached, again) = lab.deliver("again", &LICENSE);
    assert_eq!(cached["artifacts"][0]["origin"], "cache");
    assert_eq!(cached["license"], "reseller");
    let (bypassed, fresh) = lab.deliver("fresh", &["--no-cache", LICENSE[0], LICENSE[1]]);
    assert_eq!(bypassed["artifacts"][0]["origin"], "built");

    let (plain, unlicensed) = lab.deliver("plain", &[]);
    assert_eq!(plain["artifacts"][0]["origin"], "cache");
    assert_eq!(plain["license"], Value::Null);
    assert_eq!(notices(&plain, "license_in_zip"), [""; 0]);

    // Only the license's file differs.
    let plain_files = files_of(&unlicensed.join(PLAIN));
    assert_eq!(license_file(&plain_files), EMPTY_LICENSE);
    let filled = EMPTY_LICENSE
        .replace("'WP_ROCKET_KEY', ''", "'WP_ROCKET_KEY', 'fakekey1'")
        .replace(
            "'WP_ROCKET_EMAIL', ''",
            "'WP_ROCKET_EMAIL', 'qa@example.test'",
        );
    for dir in [&licensed, &again, &fresh] {
        assert_eq!(names_in(dir), [LICENSED]);
        let zip = dir.join(LICENSED);
        let mode = fs::metadata(&zip).expect("delivered").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let files = files_of(&zip);
        assert_eq!(license_file(&files), filled);
        let names = |files: &[(String, Vec<u8>)]| -> Vec<String> {
            files.iter().map(|(name, _)| name.clone()).collect()
        };
        assert_eq!(names(&files), names(&plain_files));
        assert!(files.iter().zip(&plain_files).all(|(licensed, plain)| {
            licensed == plain || licensed.0 == "wp-rocket/licence-data.php"
        }));
    }

    let mut expected = [licensed, again, fresh].map(|dir| dir.join(LICENSED));
    expected.sort();
    assert_eq!(lab.holding_the_key(), expected);
    let mut left = names_in(&lab.sandbox.scratch().join("tmp"));
    // macOS's `git` is a launcher that keeps a file of its own there.
    left.retain(|name| !name.starts_with("xcrun_db"));
    assert_eq!(left, [""; 0], "temporary files are left");
}

/// Prints the constants WP Rocket would find, as JSON, once with one already
/// defined by the site.
const READ_LICENSE: &str = r#"
define( 'ABSPATH', '/' );
if ( isset( $argv[2] ) ) { define( 'WP_ROCKET_KEY', $argv[2] ); }
include $argv[1];
echo json_encode( [ WP_ROCKET_KEY, WP_ROCKET_EMAIL ] );
"#;

#[test]
fn php_reads_the_license_from_the_unpacked_zip() {
    let machine = std::env::var("PATH").unwrap_or_default();
    if !rocket::has_tools(&machine, &["php"]) {
        return;
    }
    let Some(lab) = Lab::new() else { return };
    let read = |zip: &Path, more: &[&str]| -> Value {
        let site = zip.with_extension("unpacked");
        for (name, content) in files_of(zip) {
            let file = site.join(name);
            fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
            fs::write(file, content).expect("unpacked");
        }
        let out = Command::new("php")
            .args(["-n", "-r", READ_LICENSE, "--"])
            .arg(site.join("wp-rocket/wp-rocket.php"))
            .args(more)
            .output()
            .expect("php runs");
        assert_exit(&out, 0);
        document(&out)
    };
    let (_, licensed) = lab.deliver("licensed", &LICENSE);
    let zip = licensed.join(LICENSED);
    assert_eq!(read(&zip, &[]), serde_json::json!([KEY, "qa@example.test"]));
    // A constant of the site's own wins.
    let own = read(&zip, &["sitekey1"]);
    assert_eq!(own, serde_json::json!(["sitekey1", "qa@example.test"]));
    let (_, plain) = lab.deliver("plain", &[]);
    assert_eq!(read(&plain.join(PLAIN), &[]), serde_json::json!(["", ""]));
}

#[test]
fn a_licensed_zip_in_a_clone_stays_out_of_its_next_build() {
    let Some(lab) = Lab::new() else { return };
    let build = |more: &[&str]| {
        let args = ["build", "wp-rocket", "HEAD"];
        let local = ["--repo", ".", "--trust-fork"];
        let mut command = lab.command(&[&args[..], more, &local].concat());
        command.current_dir(&lab.repo);
        let out = lab.output_of(command);
        assert_exit(&out, 0);
        out
    };
    // Into the clone's root, the default, and a folder of it.
    build(&LICENSE);
    build(&["./out", LICENSE[0], LICENSE[1]]);
    let licensed = [lab.repo.join("out").join(LICENSED), lab.repo.join(LICENSED)];
    assert_eq!(lab.holding_the_key(), licensed);

    fs::write(lab.repo.join("new.php"), "<?php\n").expect("a change");
    let plain = lab.sandbox.scratch().join("plain");
    let path = plain.to_str().expect("UTF-8");
    let out = document(&build(&[path, "--uncommitted", "--json"]));

    let files = files_of(&plain.join(PLAIN));
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    let expected = ["licence-data.php", "new.php", "wp-rocket.php"];
    assert_eq!(names, expected.map(|name| format!("wp-rocket/{name}")));
    assert_eq!(license_file(&files), EMPTY_LICENSE);
    assert_eq!(lab.holding_the_key(), licensed);
    let told = notices(&out, "build");
    for zip in [LICENSED.to_string(), format!("out/{LICENSED}")] {
        let skipped = format!("Skipped '{zip}' (its name says that it holds a license key");
        let count = told.iter().filter(|it| it.starts_with(&skipped)).count();
        assert_eq!(count, 1, "{told:?}");
    }
}

/// `text` without the lines [`LICENSE`] adds, which must be there.
#[track_caller]
fn without_license_lines(text: &str, count: usize) -> String {
    let (license, rest): (Vec<&str>, Vec<&str>) = text
        .lines()
        .partition(|line| *line == "  License: reseller");
    assert_eq!(license.len(), count, "{text}");
    rest.join("\n")
}

#[test]
fn text_names_the_license_and_is_the_same_without_one() {
    let Some(lab) = Lab::new() else { return };
    let build = |more: &[&str]| {
        let mut command = lab.command(&[&["build"], &DEVELOP[..], more].concat());
        // No log lines. `--verbose` stays, as in every run here.
        command.env_remove("RUST_LOG");
        let out = lab.output_of(command);
        assert_exit(&out, 0);
        out
    };
    // So that both find the build in the cache.
    build(&["warmed"]);
    let licensed = build(&["out", LICENSE[0], LICENSE[1]]);
    let plain = build(&["out"]);

    let text = stdout(&licensed);
    let (header, summary) = text.split_once("\n\nBuild complete").expect("a summary");
    assert!(header.starts_with("Building wp-rocket from "), "{header}");
    assert!(
        header.contains("\n  License: reseller\n  Output: "),
        "{header}"
    );
    assert!(
        summary.contains("\n  Version: 3.23.5\n  License: reseller\n  Artifacts:\n"),
        "{summary}"
    );
    // The header and the summary.
    let same = without_license_lines(&text, 2).replace(LICENSED, PLAIN);
    assert_eq!(same, without_license_lines(&stdout(&plain), 0));
    let told = stderr(&licensed);
    let warning = format!("Warning: {WARNING}");
    assert_eq!(told.lines().last(), Some(&*warning), "{told}");
    assert_eq!(told.matches("do not share it").count(), 1, "{told}");
    assert!(told.contains("✓ Added license 'reseller'"), "{told}");
    assert!(!stderr(&plain).to_lowercase().contains("license"));
}

/// Run `apvm build <args>`, which must be refused with `exit`, `message` and
/// (in the document) `code` before anything is built, in text and `--json`.
#[track_caller]
fn assert_refused(lab: &Lab, args: &[&str], exit: i32, code: &str, message: &str) {
    let out = lab.build(args);
    assert_exit(&out, exit);
    let told = stderr(&out);
    assert!(told.contains(message), "{args:?}: {told}");
    assert_eq!(stdout(&out), "", "{args:?}");

    let out = lab.build(&[&["--json"], args].concat());
    assert_exit(&out, exit);
    let error = document(&out)["error"].take();
    assert_eq!(error["code"], code, "{args:?}: {error}");
    let told = error["message"].as_str().expect("a message");
    assert!(told.contains(message), "{args:?}: {told}");

    let cwd = names_in(lab.sandbox.cwd());
    assert_eq!(cwd, [""; 0], "{args:?}: something is delivered");
    let builds = lab.sandbox.cache_env_dir().join("wp-rocket");
    assert!(!builds.exists(), "{args:?}: something is built");
}

#[test]
fn a_key_typed_for_the_name_is_repeated_nowhere() {
    let Some(lab) = Lab::new() else { return };
    let source = &DEVELOP[..2];
    // `Lab::build` checks that no output holds it.
    for (more, exit, message) in [
        (&["--license", KEY][..], 1, UNKNOWN),
        (&["--license=fakekey1"], 1, UNKNOWN),
        (&["--license", "FAKEKEY1"], 1, UNKNOWN),
        (&["--license", ""], 1, UNKNOWN),
        // clap quotes what it refuses.
        (&["--license", KEY, "--nope"], 2, "unexpected argument"),
        (
            &["out", "--license", "reseller", KEY],
            2,
            "unexpected argument",
        ),
        (&["--license", "--fakekey1"], 2, "error: "),
        (&["--licence=fakekey1"], 2, "unexpected argument"),
        (&["--license-fakekey1"], 2, "unexpected argument"),
        (&["--license", KEY, "--timeout", KEY], 2, "invalid value"),
        (&["--license", KEY, "--warm-cache"], 2, "--warm-cache"),
    ] {
        let out = lab.build(&[source, more].concat());
        assert_exit(&out, exit);
        assert!(stderr(&out).contains(message), "{more:?}: {}", stderr(&out));
        let out = lab.build(&[source, more, &["--json"]].concat());
        assert_exit(&out, exit);
        assert_eq!(document(&out)["error"]["code"], "invalid_input", "{more:?}");
    }
    assert_eq!(lab.holding_the_key(), [""; 0].map(PathBuf::from));
}

#[test]
fn a_key_typed_anywhere_beside_the_license_is_refused() {
    let Some(lab) = Lab::new() else { return };
    let develop = "branch:develop";
    // `Lab::build` checks that no output holds it.
    for (argument, args) in [
        ("<PLUGIN>", &[KEY, develop][..]),
        ("<GIT_REF>", &["wp-rocket", KEY]),
        ("<GIT_REF>", &["wp-rocket", "pr:FAKEkey1"]),
        ("[OUTPUT]", &["wp-rocket", develop, KEY]),
        ("[OUTPUT]", &["wp-rocket", develop, "a/FAKEKEY1/b"]),
        ("--ver", &["wp-rocket", develop, "--ver", KEY]),
        ("--ver", &["wp-rocket", develop, "--ver=3.23.5-fakekey1"]),
        (
            "--variants",
            &["wp-rocket", develop, "--variants", "a,fakekey1"],
        ),
        ("--repo", &["wp-rocket", "HEAD", "--repo", "dir/fakekey1"]),
        (
            "--from-repo",
            &["wp-rocket", develop, "--from-repo", "fakekey1/x"],
        ),
        (
            "--from-repo",
            &["wp-rocket", develop, "--from-repo", "x/fakekey1"],
        ),
    ] {
        let refusal = format!("{argument} contains a stored license key, which is not repeated");
        let args = [args, &LICENSE].concat();
        assert_refused(&lab, &args, 1, "invalid_input", &refusal);
    }
    assert_eq!(lab.holding_the_key(), [""; 0].map(PathBuf::from));
}

#[test]
fn a_pasted_license_option_is_refused_unrepeated() {
    let Some(lab) = Lab::new() else { return };
    for args in [
        // The reference is forgotten: clap takes both for values.
        &["wp-rocket", "–license", KEY][..],
        // As the value of the option before it.
        &["wp-rocket", "develop", "--ver", "–license=fakekey1"],
        &["wp-rocket", "HEAD", "--repo", "–license", KEY],
    ] {
        for more in [&[][..], &["--json"]] {
            let out = lab.build(&[args, more].concat());
            assert_exit(&out, 2);
            let told = stderr(&out);
            assert!(told.contains("the option is '--license <NAME>'"), "{told}");
        }
    }
}

#[test]
fn a_working_directory_named_like_a_key_refuses_nothing() {
    let Some(lab) = Lab::new() else { return };
    let dir = lab.sandbox.scratch().join(KEY);
    fs::create_dir(&dir).expect("a directory");
    let mut command = lab.command(&[&["build"], &DEVELOP[..], &LICENSE].concat());
    // Not `Lab::output_of`: the directory delivered to is shown.
    let out = command.current_dir(&dir).stdin(Stdio::null()).output();
    assert_exit(&out.expect("apvm runs"), 0);
    assert_eq!(names_in(&dir), [LICENSED]);
}

#[test]
fn a_license_that_can_not_be_used_is_refused_before_anything_is_built() {
    let Some(lab) = Lab::new() else { return };
    let imagify = ["imagify", "branch:develop", LICENSE[0], LICENSE[1]];
    let not_supported = "'imagify' takes no license: only wp-rocket does";
    assert_refused(&lab, &imagify, 1, "invalid_input", not_supported);
    let licensed = [&DEVELOP[..], &LICENSE].concat();
    // Before the repository, which there is not.
    let repo = [
        "wp-rocket",
        "HEAD",
        "--repo",
        "nowhere",
        "--license",
        "other",
    ];
    assert_refused(&lab, &repo, 1, "invalid_input", UNKNOWN);

    let file = lab.sandbox.licenses_file();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("chmod");
    let readable = "can be read by other users";
    assert_refused(&lab, &licensed, 1, "invalid_input", readable);
    fs::remove_file(&file).expect("removed");
    let none = "no license has that name (none is stored";
    assert_refused(&lab, &licensed, 1, "invalid_input", none);
}

#[test]
fn a_licensed_zip_is_not_delivered_into_the_cache() {
    let Some(lab) = Lab::new() else { return };
    let cache = lab.sandbox.cache_env_dir();
    let inside = cache.join("wp-rocket/out");
    let inside = inside.to_str().expect("UTF-8");
    let args = [&DEVELOP[..], &[inside], &LICENSE].concat();
    for more in [&[][..], &["--json"]] {
        let out = lab.build(&[&args[..], more].concat());
        assert_exit(&out, 1);
        let told = stderr(&out);
        let last = told.lines().last().expect("an error");
        let reason = "a zip with a license must not get into the cache";
        assert!(
            last.starts_with("Error: ") && last.contains(reason),
            "{told}"
        );
        assert!(last.contains(inside) && last.ends_with("choose another output directory"));
        if !more.is_empty() {
            let error = document(&out)["error"].take();
            assert!(error["message"].as_str().expect("text").contains(reason));
        }
    }
    assert!(!Path::new(inside).exists());
    assert_eq!(lab.holding_the_key(), [""; 0].map(PathBuf::from));
}

// ---- the default license --------------------------------------------------

/// What a build that uses the default license says first.
const USED: &str = "Note: No --license given: the default license 'reseller' is used; \
     --no-license leaves it out.";

/// What it says when the default can't be used, before the error.
const UNUSABLE: &str = "Note: No --license given: a default license, if one is set, can't be \
     used; --no-license builds without one.";

/// What a build says that does not use it, without `--json`.
const NO_TERMINAL: &str = "Note: The default license is used only when stdin, stdout and stderr \
     are all terminals: pass --license <NAME> to put one into the zip, or --no-license.";

/// And with `--json`, there also as a notice.
const NOT_WITH_JSON: &str = "The default license is not used with --json: pass --license <NAME> \
     to put one into the zip, or --no-license.";

/// A run on a terminal: its status, what was read of its streams, and what the
/// terminal showed of the others, as one text.
struct Shown {
    out: Output,
    told: String,
}

impl Shown {
    /// Check that it ended with `exit`.
    #[track_caller]
    fn assert_exit(&self, exit: i32) {
        assert_eq!(self.out.status.code(), Some(exit), "{}", self.told);
    }

    /// Check that `lines` were told in this order, each once.
    #[track_caller]
    fn assert_told(&self, lines: &[&str]) {
        let mut rest = self.told.as_str();
        for line in lines {
            assert_eq!(self.told.matches(line).count(), 1, "{line}: {}", self.told);
            let (_, after) = rest.split_once(line).unwrap_or_else(|| {
                panic!("not in this order: {line}: {}", self.told);
            });
            rest = after;
        }
    }

    /// Check that nothing is told of any license.
    #[track_caller]
    fn assert_no_license_told(&self) {
        assert!(
            !self.told.to_lowercase().contains("license"),
            "{}",
            self.told
        );
    }
}

impl Lab {
    /// `apvm --verbose build <args>` without log lines, which name the
    /// license files.
    fn unlogged(&self, args: &[&str]) -> Command {
        let mut command = self.command(&[&["build"], args].concat());
        command.env_remove("RUST_LOG");
        command
    }

    /// Run `command` on `terminal`.
    #[track_caller]
    fn show_on(&self, terminal: &Terminal, command: Command, streams: Streams) -> Shown {
        let out = terminal.run_on(command, streams);
        let told = format!("{}{}{}", stdout(&out), stderr(&out), terminal.told());
        assert_no_key(&told);
        Shown { out, told }
    }

    /// Run `command` on a terminal nobody types on.
    #[track_caller]
    fn show(&self, command: Command, streams: Streams) -> Shown {
        self.show_on(&Terminal::with(b""), command, streams)
    }

    /// Type `apvm build <args>` at a terminal.
    #[track_caller]
    fn type_build(&self, args: &[&str]) -> Shown {
        self.show(self.unlogged(args), Streams::ALL)
    }

    /// The directory `<scratch>/<name>`, and that as an argument.
    fn out(&self, name: &str) -> (PathBuf, String) {
        let dir = self.sandbox.scratch().join(name);
        let text = dir.to_str().expect("UTF-8").to_string();
        (dir, text)
    }

    /// Whether anything was built.
    fn has_built(&self) -> bool {
        self.sandbox.cache_env_dir().join("wp-rocket").exists()
    }
}

#[test]
fn a_build_typed_at_a_terminal_uses_the_default_license() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let (dir, out) = lab.out("out");
    // With all that apvm logs, and built, not from the cache.
    let logged = lab.command(&[&["build"], &DEVELOP[..], &[&*out]].concat());
    lab.show(logged, Streams::ALL).assert_exit(0);

    let shown = lab.type_build(&[&DEVELOP[..], &[&*out]].concat());
    shown.assert_exit(0);
    shown.assert_told(&[
        USED,
        "Building wp-rocket from ",
        "\n  License: reseller\r\n  Output: ",
        "Build complete",
        "\n  License: reseller\r\n  Artifacts:",
        WARNING,
    ]);
    assert_eq!(names_in(&dir), [LICENSED]);
    let zip = dir.join(LICENSED);
    let mode = fs::metadata(&zip).expect("delivered").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let file = license_file(&files_of(&zip));
    assert!(file.contains("'WP_ROCKET_KEY', 'fakekey1'"), "{file}");
    assert_eq!(lab.holding_the_key(), [zip]);
}

#[test]
fn license_default_decides_what_a_build_at_a_terminal_delivers() {
    let Some(lab) = Lab::new() else { return };
    let (dir, out) = lab.out("out");
    let license = |args: &[&str]| {
        let mut command = lab.quiet(&[&["license", "default"], args].concat());
        command.env_remove("RUST_LOG");
        let shown = lab.show(command, Streams::ALL);
        shown.assert_exit(0);
        shown
    };
    let set = license(&["reseller"]);
    set.assert_told(&[
        "'reseller' (qa@example.test) is now the default license.",
        "On a terminal, apvm build wp-rocket now puts it into the zip",
    ]);
    let build = || lab.type_build(&[&DEVELOP[..], &[&*out]].concat());
    let licensed = build();
    licensed.assert_exit(0);
    licensed.assert_told(&[USED, WARNING]);
    assert_eq!(names_in(&dir), [LICENSED]);
    fs::remove_dir_all(&dir).expect("removed");

    license(&["--unset"]).assert_told(&["There is no default license now."]);
    let plain = build();
    plain.assert_no_license_told();
    assert_plain(&plain, &dir);
}

#[test]
fn both_license_options_win_over_the_default() {
    let Some(lab) = Lab::new() else { return };
    let agency = License::new("agency", "qa@agency.test", "fakekey2").expect("valid");
    let store = LicenseStore::new(lab.sandbox.licenses_file());
    store.add(agency, false).expect("stored");
    let (dir, out) = lab.out("out");
    let build = |more: &[&str]| {
        let shown = lab.type_build(&[&DEVELOP[..], &[&*out], more].concat());
        shown.assert_exit(0);
        shown
    };
    // So that all that follow find it in the cache.
    build(&[]);
    let plain = build(&[]);
    plain.assert_no_license_told();
    let agency = ["--license", "agency"];
    let named = build(&agency);

    key::set_default(&lab.sandbox);
    assert_eq!(build(&agency).told, named.told);
    assert!(!named.told.contains("default"), "{}", named.told);
    let licensed = "wp-rocket-3.23.5-licensed-agency.zip";
    assert_eq!(names_in(&dir), [licensed, PLAIN]);
    let file = license_file(&files_of(&dir.join(licensed)));
    assert!(file.contains("'WP_ROCKET_KEY', 'fakekey2'"), "{file}");

    assert_eq!(build(&["--no-license"]).told, plain.told);
    assert_eq!(names_in(&dir), [licensed, PLAIN]);
    assert_eq!(license_file(&files_of(&dir.join(PLAIN))), EMPTY_LICENSE);
    // Where the default would not count anyway, it silences the note.
    let piped = lab.build(&[&DEVELOP[..], &[&*out, "--no-license"]].concat());
    assert_exit(&piped, 0);
    assert!(!stderr(&piped).contains("default license"));

    // A pasted one would be the output directory, and the default used.
    let pasted = lab.type_build(&[&DEVELOP[..], &["–no-license"]].concat());
    pasted.assert_exit(2);
    assert!(pasted.told.contains("the option is '--no-license'"));
    assert_eq!(names_in(lab.sandbox.cwd()), [""; 0]);
}

/// Check that `shown` delivered to `dir` what a build without any license
/// does, and empty it.
#[track_caller]
fn assert_plain(shown: &Shown, dir: &Path) {
    shown.assert_exit(0);
    assert_eq!(names_in(dir), [PLAIN], "{}", shown.told);
    let files = files_of(&dir.join(PLAIN));
    assert_eq!(license_file(&files), EMPTY_LICENSE);
    fs::remove_file(dir.join(PLAIN)).expect("removed");
}

#[test]
fn a_build_with_any_stream_redirected_does_not_use_the_default() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let (dir, out) = lab.out("out");
    let args = [&DEVELOP[..], &[&*out]].concat();
    let assert_not_used = |shown: Shown, what: &str| {
        shown.assert_told(&[NO_TERMINAL]);
        // Only the note names a license.
        let rest = shown.told.replace(NO_TERMINAL, "").to_lowercase();
        assert!(!rest.contains("license"), "{what}: {rest}");
        assert_plain(&shown, &dir);
    };
    // A program that can't use the default is not stopped by its files.
    for broken in [false, true] {
        if broken {
            fs::write(lab.sandbox.licenses_file(), KEY).expect("file");
            fs::write(key::default_file(&lab.sandbox), "broken").expect("file");
        }
        for streams in Streams::redirected() {
            let shown = lab.show(lab.unlogged(&args), streams);
            assert_not_used(shown, &format!("{streams:?}"));
        }
    }
    // As a shell does it.
    let log = lab.sandbox.scratch().join("log");
    for (line, kept) in [
        ("\"$@\" | cat", None),
        ("shown=$(\"$@\"); echo \"$shown\"", None),
        ("\"$@\" >\"$LOG\"", None),
        ("\"$@\" </dev/null", None),
        ("\"$@\" 2>\"$LOG\"", Some(&log)),
    ] {
        let apvm = lab.unlogged(&args);
        let mut shell = Command::new("/bin/sh");
        shell.env_clear().env("LOG", &log);
        shell.envs(apvm.get_envs().filter_map(|(key, it)| Some((key, it?))));
        shell
            .current_dir(lab.sandbox.cwd())
            .args(["-c", line, "sh"]);
        shell.arg(apvm.get_program()).args(apvm.get_args());
        let mut shown = lab.show(shell, Streams::ALL);
        if let Some(log) = kept {
            shown.told += &fs::read_to_string(log).expect("a log");
        }
        assert_not_used(shown, line);
    }
}

#[test]
fn a_default_not_used_stops_no_build_whose_stderr_can_not_be_written() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let (dir, out) = lab.out("out");
    for more in [&[][..], &["--json"]] {
        for (what, broken) in unwritable() {
            // Without `--verbose`, which needs its stderr.
            let mut command = lab.quiet(&[&["build"], &DEVELOP[..], &[&*out], more].concat());
            let ran = command.stdin(Stdio::null()).stderr(broken).output();
            let ran = ran.expect("apvm runs");
            assert_exit(&ran, 0);
            assert_eq!(names_in(&dir), [PLAIN], "{what} {more:?}");
            fs::remove_file(dir.join(PLAIN)).expect("removed");
            if !more.is_empty() {
                let told = notices(&document(&ran), "default_license_not_used");
                assert_eq!(told, [NOT_WITH_JSON], "{what}");
            }
        }
    }
}

/// The document in `told`, whatever stands around it.
#[track_caller]
fn first_document(told: &str) -> Value {
    let start = told.find("{\r\n").or_else(|| told.find("{\n"));
    let text = &told[start.expect("a document")..];
    let mut documents = serde_json::Deserializer::from_str(text).into_iter();
    documents.next().expect("a document").expect("whole")
}

#[test]
fn a_build_with_json_does_not_use_the_default() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let (dir, out) = lab.out("out");
    let args = [&DEVELOP[..], &[&*out, "--json"]].concat();
    for broken in [false, true] {
        if broken {
            fs::write(lab.sandbox.licenses_file(), "broken").expect("file");
        }
        for streams in Streams::redirected().chain([Streams::ALL]) {
            let shown = lab.show(lab.unlogged(&args), streams);
            let built = first_document(&shown.told);
            assert_eq!(built["license"], Value::Null, "{streams:?}");
            let told = notices(&built, "default_license_not_used");
            assert_eq!(told, [NOT_WITH_JSON], "{streams:?}");
            // On stderr too.
            assert!(shown.told.contains(&format!("Note: {NOT_WITH_JSON}")));
            assert_plain(&shown, &dir);
        }
    }
    // A build that fails has the notice too.
    let nowhere = ["wp-rocket", "HEAD", "--repo", "nowhere", "--json"];
    let failed = lab.build(&nowhere);
    assert_exit(&failed, 1);
    let told = notices(&document(&failed), "default_license_not_used");
    assert_eq!(told, [NOT_WITH_JSON]);
}

#[test]
fn a_default_that_can_not_be_used_is_refused_before_anything_is_built() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let (licenses, default) = (lab.sandbox.licenses_file(), key::default_file(&lab.sandbox));
    let refused = |command: Command, note: &str, message: &str| {
        let shown = lab.show(command, Streams::ALL);
        shown.assert_exit(1);
        shown.assert_told(&[note, "Error: ", message]);
        assert!(!shown.told.contains("Building"), "{}", shown.told);
        assert!(!lab.has_built(), "{message}: something is built");
        assert_eq!(names_in(lab.sandbox.cwd()), [""; 0], "{message}");
    };
    let build = || lab.unlogged(&DEVELOP);

    // A key typed anywhere: the checks are those of `--license`.
    for (argument, args) in [
        ("--ver", &["wp-rocket", "branch:develop", "--ver", KEY][..]),
        ("[OUTPUT]", &["wp-rocket", "branch:develop", "a/FAKEkey1"]),
        ("<GIT_REF>", &["wp-rocket", "pr:fakekey1"]),
    ] {
        let message = format!("{argument} contains a stored license key");
        refused(lab.unlogged(args), USED, &message);
    }

    set_mode(&licenses, 0o644);
    refused(build(), UNUSABLE, "can be read by other users");
    set_mode(&licenses, 0o600);
    set_mode(&default, 0o644);
    refused(build(), UNUSABLE, "can be read by other users");
    set_mode(&default, 0o600);

    // Its folder can't be searched: nobody knows whether there is a default.
    let locked = lab.sandbox.scratch().join("locked");
    fs::create_dir(&locked).expect("a folder");
    set_mode(&locked, 0o000);
    // Not so for root.
    if fs::read_dir(&locked).is_err() {
        let mut command = build();
        command.env("APVM_LICENSES", locked.join("licenses.json"));
        refused(command, UNUSABLE, "Permission denied");
        // Where the default does not count, that stops nothing.
        let mut command = lab.unlogged(&["wp-rocket", "HEAD", "--repo", "nowhere"]);
        command.env("APVM_LICENSES", locked.join("licenses.json"));
        let shown = lab.show(
            command,
            Streams {
                stdout: false,
                ..Streams::ALL
            },
        );
        assert!(shown.told.contains("nowhere"), "{}", shown.told);
        shown.assert_no_license_told();
    }
    set_mode(&locked, 0o700);

    fs::remove_file(&licenses).expect("removed");
    refused(
        build(),
        UNUSABLE,
        "the default license is not stored any more",
    );
    fs::write(&default, "broken").expect("file");
    refused(build(), UNUSABLE, "is not valid");

    // The way out that the note names.
    let shown = lab.type_build(&[&DEVELOP[..], &["--no-license"]].concat());
    shown.assert_no_license_told();
    assert_plain(&shown, lab.sandbox.cwd());
}

/// Set the permissions of `path`.
fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn without_a_default_a_terminal_changes_nothing() {
    let Some(lab) = Lab::new() else { return };
    // Not read.
    fs::write(lab.sandbox.licenses_file(), "broken").expect("file");
    let shown = lab.type_build(&DEVELOP);
    shown.assert_no_license_told();
    assert_plain(&shown, lab.sandbox.cwd());
}

#[test]
fn a_license_path_that_tells_nothing_refuses_only_a_build_at_a_terminal() {
    let Some(lab) = Lab::new() else { return };
    let scratch = lab.sandbox.scratch();
    let file = scratch.join("file");
    fs::write(&file, "").expect("file");
    let long = "x".repeat(300);
    for path in [
        PathBuf::from("/"),
        scratch.join("folder/"),
        file.join("licenses.json"),
        scratch.join(long),
    ] {
        let run = |more: &[&str], streams| {
            let mut command = lab.unlogged(&[&DEVELOP[..], more].concat());
            command.env("APVM_LICENSES", &path);
            lab.show(command, streams)
        };
        let refused = run(&[], Streams::ALL);
        refused.assert_exit(1);
        refused.assert_told(&[UNUSABLE, "Error: "]);
        assert_eq!(names_in(lab.sandbox.cwd()), [""; 0], "{path:?}");

        // The two ways that go on, as without a default.
        let no_terminal = Streams {
            stdin: false,
            ..Streams::ALL
        };
        for (more, streams) in [(&[][..], no_terminal), (&["--no-license"], Streams::ALL)] {
            let shown = run(more, streams);
            shown.assert_no_license_told();
            assert_plain(&shown, lab.sandbox.cwd());
        }
    }
}

#[test]
fn a_cache_warm_leaves_the_default_alone() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let shown = lab.type_build(&[&DEVELOP[..], &["--warm-cache"]].concat());
    shown.assert_exit(0);
    shown.assert_no_license_told();
    assert!(lab.has_built());
    assert_eq!(lab.holding_the_key(), [""; 0].map(PathBuf::from));
}

#[test]
fn a_default_is_told_before_the_question_about_untrusted_code() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let (dir, out) = lab.out("out");
    // The clone has no `origin`.
    let repo = lab.repo.to_str().expect("UTF-8");
    let args = ["wp-rocket", "HEAD", &out, "--repo", repo];
    let answered = |answer: &[u8]| {
        let terminal = Terminal::with(b"").then_at("[y/N]", answer);
        lab.show_on(&terminal, lab.unlogged(&args), Streams::ALL)
    };

    let refused = answered(b"n\n");
    refused.assert_exit(1);
    refused.assert_told(&[USED, "\n  License: reseller\r\n", "[y/N]"]);
    assert!(!dir.exists(), "something is delivered");
    let approved = answered(b"y\n");
    approved.assert_exit(0);
    approved.assert_told(&[
        USED,
        "Building wp-rocket ",
        "[y/N]",
        "Build complete",
        WARNING,
    ]);
    assert_eq!(names_in(&dir), [LICENSED]);
    assert_eq!(lab.holding_the_key(), [dir.join(LICENSED)]);
}

#[test]
fn the_default_license_is_not_delivered_into_the_cache() {
    let Some(lab) = Lab::new() else { return };
    key::set_default(&lab.sandbox);
    let inside = lab.sandbox.cache_env_dir().join("wp-rocket/out");
    let path = inside.to_str().expect("UTF-8");
    let shown = lab.type_build(&[&DEVELOP[..], &[path]].concat());
    shown.assert_exit(1);
    shown.assert_told(&[USED, "a zip with a license must not get into the cache"]);
    assert!(!inside.exists());
    assert_eq!(lab.holding_the_key(), [""; 0].map(PathBuf::from));
}

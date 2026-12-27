//! `apvm build --license` end to end with the real binary: a zip that WP
//! Rocket reads its license from (issue #1), and the key nowhere else.
//!
//! The plugin is a stand-in ([`common::rocket`]) packaged by the real `rsync`
//! and `zip`; no network. Every run has `--verbose` and `RUST_LOG=trace`, so
//! its output shows all that apvm can tell. The home, the cache, the
//! temporary files, the repository and what is delivered are all in the
//! sandbox, which is searched whole ([`Lab::holding_the_key`]).
#![cfg(unix)]

mod common;

use std::fs;
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use zip::ZipArchive;

use common::rocket::{self, DEVELOP, EMPTY_LICENSE};
use common::{APVM, Sandbox, assert_exit, spawn_retrying_busy, stderr, stdout};

/// The key of the license here.
const KEY: &str = "fakekey1";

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
        let add = "license add reseller --email qa@example.test --key-stdin";
        let add: Vec<&str> = add.split(' ').collect();
        let out = lab.sandbox.run_binary(Path::new(APVM), &add, KEY);
        assert_exit(&out, 0);
        Some(lab)
    }

    /// `apvm --verbose <args>` that logs everything, ready to run.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.sandbox.command_for(Path::new(APVM));
        command
            .env("PATH", rocket::path(&self.sandbox))
            .env("TMPDIR", self.sandbox.scratch().join("tmp"))
            .env("RUST_LOG", "trace")
            // Nothing listens there: a download fails.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .arg("--verbose")
            .args(args);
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

/// Fail when `text` holds the key, in any case.
#[track_caller]
fn assert_no_key(text: &str) {
    assert!(!text.to_lowercase().contains(KEY), "{text}");
}

/// Add every file below `dir` that holds the key to `found`.
fn find_key(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("a directory") {
        let path = entry.expect("entry").path();
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            find_key(&path, found);
        } else if holds_key(&fs::read(&path).expect("a file")) {
            found.push(path);
        }
    }
}

/// Whether `bytes` hold the key, also inside a zip, or a zip in it.
fn holds_key(bytes: &[u8]) -> bool {
    let is_key = |part: &[u8]| part.eq_ignore_ascii_case(KEY.as_bytes());
    let mut inside = unzipped(bytes).into_iter().flatten();
    bytes.windows(KEY.len()).any(is_key) || inside.any(|(_, content)| holds_key(&content))
}

/// The names and contents in the zip `bytes`, folders left out; `None` for
/// what is no zip.
fn unzipped(bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut files = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).expect("entry");
        if entry.is_dir() {
            continue;
        }
        let mut content = Vec::new();
        entry.read_to_end(&mut content).expect("content");
        files.push((entry.name().expect("a name").into_owned(), content));
    }
    files.sort();
    Some(files)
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

#[test]
fn an_install_does_not_know_the_option_yet() {
    let sandbox = Sandbox::new();
    let args = ["wp", "install", "-s", "qa", "wp-rocket", "develop"];
    let out = sandbox.run(&[&args[..], &["--license", KEY]].concat());
    assert_exit(&out, 2);
    let told = stderr(&out);
    assert!(
        told.contains("unexpected argument '--license' found"),
        "{told}"
    );
    assert_no_key(&told);
}

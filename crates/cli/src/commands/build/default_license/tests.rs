//! Tests of when the default license counts and which files are looked at.
//! What the lines on stderr are, `tests/cli_license_build.rs` has, with real
//! terminals.

use std::path::PathBuf;

use apvm_core::License;
use clap::Parser;
use tempfile::TempDir;

use super::super::json::BuildNotes;
use super::*;

/// `apvm build`'s arguments.
#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: BuildArgs,
}

/// The arguments of `apvm build <line>`.
fn build(line: &str) -> BuildArgs {
    let words = std::iter::once("build").chain(line.split(' '));
    Cli::try_parse_from(words).expect("valid").args
}

/// A build that takes the default license.
const ROCKET: &str = "wp-rocket develop";

/// The builds that have nothing to do with it.
const NEVER: [&str; 6] = [
    "wp-rocket develop --license reseller",
    "wp-rocket develop --no-license",
    "wp-rocket develop --warm-cache",
    "wp-rocket develop --warm-cache --no-license",
    "imagify develop",
    "nope develop",
];

#[test]
fn the_default_counts_only_with_three_terminals_and_without_json() {
    for (json, all_terminals, expected) in [
        (false, true, DefaultUse::Counts),
        (false, false, DefaultUse::NoTerminal),
        // `--json` is told first: a terminal would not help.
        (true, true, DefaultUse::NotWithJson),
        (true, false, DefaultUse::NotWithJson),
    ] {
        let used = |line: &str, takes| use_of(&build(line), takes, json, all_terminals);
        assert_eq!(used(ROCKET, true), expected, "{json} {all_terminals}");
        // Every source counts alike.
        for source in [
            "--no-cache",
            "--trust-fork",
            "--repo . --uncommitted",
            "--from-repo o/r",
        ] {
            let line = format!("{ROCKET} {source}");
            assert_eq!(used(&line, true), expected, "{source}");
        }
        for line in &NEVER[..4] {
            assert_eq!(used(line, true), DefaultUse::Never, "{line}");
        }
        assert_eq!(used(ROCKET, false), DefaultUse::Never);
    }
}

/// A folder for a license file, and its default's beside it.
struct Files(TempDir);

impl Files {
    fn new() -> Self {
        Self(TempDir::new().expect("temp dir"))
    }

    fn licenses(&self) -> PathBuf {
        self.0.path().join("licenses.json")
    }

    fn default(&self) -> PathBuf {
        self.0.path().join("licenses.json.default")
    }

    /// Store `reseller`, and make it the default.
    fn set_default(&self) {
        let store = LicenseStore::new(self.licenses());
        let license = License::new("reseller", "qa@example.test", "fakekey1").expect("valid");
        store.add(license, false).expect("stored");
        store.set_default("reseller").expect("set");
    }

    /// The name for the build `line` on `all_terminals`, or its error, and the
    /// notices of its document (none without `json`).
    fn name(
        &self,
        line: &str,
        json: bool,
        all_terminals: bool,
    ) -> (Result<Option<String>>, Vec<(&'static str, String)>) {
        let notes = BuildNotes::default();
        let view = View {
            verbose: false,
            notes: json.then(|| notes.clone()),
            all_terminals,
        };
        let registry = ProjectRegistry::with_known_projects();
        let name = name(&build(line), &registry, &self.licenses(), &view);
        let told = notes.take(false).into_iter();
        (name, told.map(|it| (it.kind, it.message)).collect())
    }
}

/// `--json` or not, and three terminals or not.
const WAYS: [(bool, bool); 4] = [(false, true), (false, false), (true, true), (true, false)];

#[test]
fn without_a_default_the_licenses_are_not_read_and_nothing_is_told() {
    let files = Files::new();
    for broken in [false, true] {
        if broken {
            std::fs::write(files.licenses(), "broken").expect("file");
        }
        for (json, terminals) in WAYS {
            let (name, told) = files.name(ROCKET, json, terminals);
            assert_eq!(name.expect("no default"), None);
            assert_eq!(told, []);
        }
    }
}

#[test]
fn a_build_that_the_default_is_not_for_looks_at_no_file() {
    let files = Files::new();
    // Any look at it would be told or be an error.
    std::fs::write(files.default(), "broken").expect("file");
    std::fs::write(files.licenses(), "broken").expect("file");
    for line in NEVER {
        for (json, terminals) in WAYS {
            let (name, told) = files.name(line, json, terminals);
            assert_eq!(name.expect("not read"), None, "{line}");
            assert_eq!(told, [], "{line}");
        }
    }
}

#[test]
fn the_default_is_used_by_its_name_where_it_counts() {
    let files = Files::new();
    files.set_default();
    let (name, told) = files.name(ROCKET, false, true);
    assert_eq!(name.expect("used").as_deref(), Some("reseller"));
    assert_eq!(told, []);
    // Elsewhere not, which the document tells.
    for (json, terminals) in &WAYS[1..] {
        let (name, told) = files.name(ROCKET, *json, *terminals);
        assert_eq!(name.expect("not used"), None);
        let expected = json.then(|| {
            let text = "The default license is not used with --json: pass --license <NAME> to \
                        put one into the zip, or --no-license.";
            ("default_license_not_used", text.to_string())
        });
        assert_eq!(told, Vec::from_iter(expected));
    }
}

#[test]
fn a_default_that_can_not_be_used_is_an_error_only_where_it_counts() {
    let not_stored = "the default license is not stored any more (none is stored";
    let not_valid = "is not valid";
    // Each breaks what the one before it left.
    type Break = fn(&Files);
    let cases: [(Break, &str); 3] = [
        (
            |files| std::fs::write(files.licenses(), "broken").expect("file"),
            not_valid,
        ),
        (
            |files| std::fs::remove_file(files.licenses()).expect("removed"),
            not_stored,
        ),
        (
            |files| std::fs::write(files.default(), "broken").expect("file"),
            not_valid,
        ),
    ];
    let files = Files::new();
    files.set_default();
    for (make_unusable, expected) in cases {
        make_unusable(&files);
        let error = files.name(ROCKET, false, true).0.expect_err("refused");
        let error = error.to_string();
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("reseller"), "{error}");
        for (json, terminals) in &WAYS[1..] {
            let (name, told) = files.name(ROCKET, *json, *terminals);
            assert_eq!(name.expect("not read"), None);
            assert_eq!(told.len(), usize::from(*json));
        }
    }
}

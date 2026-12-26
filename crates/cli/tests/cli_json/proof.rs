//! How each command shows that it has a `--json` document, and the check
//! that every one does.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::scene::Scene;

/// One command and its [`Proof`]: a line of a group file's `ROWS`.
pub struct Row {
    /// The command without `apvm` (`cache info`).
    pub command: &'static str,
    /// What shows that it has a document.
    pub proof: Proof,
}

/// What shows that a command has a `--json` document.
pub enum Proof {
    /// Runs of the real binary. At least one must exit 0.
    Runs(&'static [Sample]),
    /// The command cannot succeed in a test ([`NEEDS_NETWORK`]).
    Exempt {
        /// The unit test that covers its document, as
        /// `src/commands/update/json.rs::the_test`.
        test: &'static str,
        /// Why no sample can run.
        why: &'static str,
    },
    /// The command refuses `--json` until its document is made. Temporary:
    /// none may be left in a release ([`FIRST_COMPLETE_RELEASE`]).
    Pending {
        /// Valid arguments, so that the refusal is `--json`'s.
        args: &'static [&'static str],
    },
}

/// One run of a command and the file with the document it must print.
pub struct Sample {
    /// What tells it from the command's other samples, empty for the main
    /// one: `dry-run` is `samples/<command>--dry-run.json`.
    pub case: &'static str,
    /// Makes the place it runs in, once per run. `None`: this machine lacks
    /// a tool.
    pub setup: fn() -> Option<Scene>,
    /// The arguments after the command, without `--json`. `<LAB>`, `<HOME>`,
    /// `<CWD>`, `<CACHE>` and `<SCRATCH>` stand for the scene's directories.
    pub args: &'static [&'static str],
    /// The exit status.
    pub exit: i32,
}

/// The row of a command shown by `samples`.
pub const fn runs(command: &'static str, samples: &'static [Sample]) -> Row {
    let proof = Proof::Runs(samples);
    Row { command, proof }
}

/// The row of a command without a document yet; `args` as in
/// [`Proof::Pending`].
pub const fn pending(command: &'static str, args: &'static [&'static str]) -> Row {
    let proof = Proof::Pending { args };
    Row { command, proof }
}

/// A command's main sample, which exits 0; the fields of [`Sample`].
pub const fn sample(setup: fn() -> Option<Scene>, args: &'static [&'static str]) -> Sample {
    Sample {
        case: "",
        setup,
        args,
        exit: 0,
    }
}

/// The commands that ask GitHub, so no row ever runs them: a unit test shows
/// their document ([`Proof::Exempt`]), and only these may have one do it.
const NEEDS_NETWORK: [&str; 1] = ["update"];

/// Fields of `references/json.md` that a document shown by [`Proof::Runs`]
/// does not have yet, by command. Temporary, as [`Proof::Pending`]: remove a
/// line when its field appears (the sample fails until then); none may be
/// left in a release.
pub const MISSING_FIELDS: &[(&str, &str)] = &[
    ("wp install", "packages"),
    ("wp install", "source"),
    ("wp install", "build"),
];

/// The first release in which every command has a document.
const FIRST_COMPLETE_RELEASE: (u32, u32) = (3, 6);

/// The sample file of `command`'s `case`, without its directory.
pub fn file_name(command: &str, case: &str) -> String {
    let command = command.replace(' ', "-");
    match case {
        "" => format!("{command}.json"),
        case => format!("{command}--{case}.json"),
    }
}

/// What is missing or left over, one sentence each: every command of the
/// binary needs exactly one row, and every row a command.
///
/// # Arguments
///
/// * `commands` - The commands of the binary that can run
/// * `groups` - The rows, by the file (`cache` for `cache.rs`) they are in
pub fn coverage_problems(commands: &[String], groups: &[(&str, &[Row])]) -> Vec<String> {
    let mut files: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut found = Vec::new();
    for (file, rows) in groups {
        for row in *rows {
            files.entry(row.command).or_default().push(file);
            found.extend(proof_problem(row).map(|problem| {
                format!(
                    "`apvm {}` (tests/cli_json/{file}.rs): {problem}",
                    row.command
                )
            }));
        }
    }
    for command in commands {
        match files.remove(command.as_str()).as_deref() {
            None => found.push(format!(
                "`apvm {command}` has no --json sample: add a `Row` for it to `ROWS` of its \
                 group's file in tests/cli_json/, then {}",
                crate::HOW_TO_WRITE
            )),
            Some([_]) => {}
            Some(files) => found.push(format!(
                "`apvm {command}` has {} rows, in {files:?} of tests/cli_json/: keep one (a row \
                 takes several samples)",
                files.len()
            )),
        }
    }
    found.extend(files.iter().map(|(command, files)| {
        format!(
            "`apvm {command}` is not a command that can run, but {files:?} of tests/cli_json/ \
             have a row for it: remove or rename it, and its sample files"
        )
    }));
    found
}

/// Why `row` proves nothing, if so. Such a row must not be run.
pub fn proof_problem(row: &Row) -> Option<String> {
    let network = NEEDS_NETWORK.contains(&row.command);
    match &row.proof {
        Proof::Runs(_) if network => Some(
            "it asks GitHub, which no test may do: use `Exempt`, naming the unit test of its \
             document"
                .into(),
        ),
        Proof::Pending { .. } if network && !refuses_in_source(row.command) => Some(format!(
            "it is `pending`, but src/commands/{}.rs no longer refuses --json with `not_yet`: use \
             `Exempt`, naming the unit test of its document",
            row.command
        )),
        Proof::Runs(samples) if !samples.iter().any(|sample| sample.exit == 0) => {
            Some("no sample exits 0: an error's document does not show the command's own".into())
        }
        Proof::Runs(samples) => {
            let mut cases: Vec<&str> = samples.iter().map(|sample| sample.case).collect();
            cases.sort_unstable();
            cases
                .windows(2)
                .any(|pair| pair[0] == pair[1])
                .then(|| format!("two samples have the same `case`: {cases:?}"))
        }
        Proof::Exempt { .. } if !network => Some(format!(
            "only {NEEDS_NETWORK:?} may be `Exempt`: use `Runs`"
        )),
        Proof::Exempt { test, why } => (!has_test(test)).then(|| {
            format!("it is `Exempt` ({why}) thanks to the test {test}, which does not exist")
        }),
        Proof::Pending { .. } => None,
    }
}

/// Whether the source of `command` still refuses `--json` for having no
/// document. Read, not run: once it answers, running it would reach GitHub.
fn refuses_in_source(command: &str) -> bool {
    source(&format!("src/commands/{command}.rs")).is_some_and(|text| refuses(&text, command))
}

/// Whether `text`, the source of `command`, calls `not_yet` for it.
fn refuses(text: &str, command: &str) -> bool {
    text.contains(&format!("not_yet(\"{command}\")"))
}

/// Whether `test` (`src/x.rs::name`, from the crate's directory) exists.
fn has_test(test: &str) -> bool {
    test.split_once("::").is_some_and(|(file, name)| {
        source(file).is_some_and(|text| text.contains(&format!("fn {name}()")))
    })
}

/// The text of `file` (from the crate's directory), if it exists.
fn source(file: &str) -> Option<String> {
    std::fs::read_to_string(format!("{}/{file}", env!("CARGO_MANIFEST_DIR"))).ok()
}

/// Whether the run of `row` is needed to know that it is still pending
/// (`false`: [`proof_problem`] read it in the source).
pub fn runs_when_pending(row: &Row) -> bool {
    !NEEDS_NETWORK.contains(&row.command)
}

/// Which of the fields `missing` lists for `command` its `document` has: the
/// list must not name them any more.
///
/// # Arguments
///
/// * `command` - The command
/// * `document` - What it printed
/// * `missing` - [`MISSING_FIELDS`]
pub fn outdated_missing(
    command: &str,
    document: &Value,
    missing: &[(&str, &str)],
) -> Option<String> {
    let there: Vec<&str> = missing
        .iter()
        .filter(|(of, field)| *of == command && document.get(field).is_some())
        .map(|(_, field)| *field)
        .collect();
    (!there.is_empty()).then(|| {
        format!(
            "its document has {there:?} now: remove them from `MISSING_FIELDS` \
             (tests/cli_json/proof.rs), then {}",
            crate::HOW_TO_WRITE
        )
    })
}

/// What `version` may not be released with: the commands still
/// [`Proof::Pending`] and the fields still `missing`; empty before
/// [`FIRST_COMPLETE_RELEASE`].
///
/// # Arguments
///
/// * `version` - apvm's version (`3.6.0`)
/// * `groups` - The rows, by file
/// * `missing` - [`MISSING_FIELDS`]
pub fn overdue(version: &str, groups: &[(&str, &[Row])], missing: &[(&str, &str)]) -> Vec<String> {
    let mut parts = version
        .split('.')
        .map(|part| part.parse().unwrap_or(u32::MAX));
    let release = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    if release < FIRST_COMPLETE_RELEASE {
        return Vec::new();
    }
    let rows = groups.iter().flat_map(|(_, rows)| *rows);
    rows.filter(|row| matches!(row.proof, Proof::Pending { .. }))
        .map(|row| format!("{}: its document", row.command))
        .chain(
            missing
                .iter()
                .map(|(command, field)| format!("{command}: `{field}`")),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one problem of a binary with the command `x` and `rows`, in the
    /// file `file`.
    fn problem(rows: &[Row]) -> String {
        let found = coverage_problems(&["x".into()], &[("file", rows)]);
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].clone()
    }

    /// A sample of `case` that exits with `exit`.
    const fn case(case: &'static str, exit: i32) -> Sample {
        Sample {
            case,
            exit,
            ..sample(Scene::bare, &[])
        }
    }

    #[test]
    fn a_command_with_one_row_is_covered() {
        const SAMPLES: &[Sample] = &[case("", 0), case("damaged", 1)];
        let rows = [runs("x", SAMPLES)];
        let found = coverage_problems(&["x".into()], &[("file", &rows)]);
        assert_eq!(found, [""; 0]);
    }

    #[test]
    fn a_new_a_removed_and_a_repeated_command_are_named() {
        let x = || pending("x", &[]);
        let new = problem(&[]);
        assert!(new.contains("`apvm x` has no --json sample"), "{new}");
        let twice = problem(&[x(), x()]);
        assert!(twice.contains("`apvm x` has 2 rows"), "{twice}");
        let gone = problem(&[x(), pending("gone", &[])]);
        assert!(gone.contains("`apvm gone` is not a command"), "{gone}");
    }

    #[test]
    fn a_proof_that_proves_nothing_is_refused() {
        const FAILS: &[Sample] = &[case("", 1)];
        const SAME: &[Sample] = &[case("", 0), case("", 0)];
        let exempt = Proof::Exempt { test: "", why: "" };
        for (proof, expected) in [
            (Proof::Runs(&[]), "no sample exits 0"),
            (Proof::Runs(FAILS), "no sample exits 0"),
            (Proof::Runs(SAME), "the same `case`"),
            (exempt, "may be `Exempt`"),
        ] {
            let found = problem(&[Row {
                command: "x",
                proof,
            }]);
            assert!(found.contains(expected), "{expected}: {found}");
        }
    }

    #[test]
    fn an_exemption_needs_a_test_that_exists() {
        let exempt = |test| Row {
            command: "update",
            proof: Proof::Exempt { test, why: "w" },
        };
        let real = "tests/cli_json/proof.rs::an_exemption_needs_a_test_that_exists";
        assert_eq!(proof_problem(&exempt(real)), None);
        for missing in ["tests/cli_json/proof.rs::no", "no.rs::x", "x"] {
            let found = proof_problem(&exempt(missing)).expect("refused");
            assert!(found.contains("does not exist"), "{found}");
        }
    }

    #[test]
    fn a_command_that_asks_github_is_never_run() {
        let row = |proof| Row {
            command: "update",
            proof,
        };
        let runs = proof_problem(&row(Proof::Runs(&[]))).expect("refused");
        assert!(runs.contains("use `Exempt`"), "{runs}");
        assert!(!runs_when_pending(&row(Proof::Pending { args: &[] })));
        assert!(runs_when_pending(&pending("x", &[])));
        // Pending is told from the source, and no longer true of `update`.
        assert!(refuses("Err(not_yet(\"x\"))", "x"));
        assert!(!refuses("Err(not_yet(\"y\"))", "x"));
        let pending = proof_problem(&pending("update", &[])).expect("refused");
        assert!(pending.contains("no longer refuses"), "{pending}");
    }

    #[test]
    fn a_missing_field_that_appears_must_leave_the_list() {
        let missing = [("x", "a"), ("x", "b"), ("y", "c")];
        let document = serde_json::json!({"b": null, "c": 1});
        let found = outdated_missing("x", &document, &missing).expect("told");
        assert!(found.contains(r#"has ["b"] now"#), "{found}");
        assert_eq!(outdated_missing("z", &document, &missing), None);
        assert_eq!(
            outdated_missing("x", &serde_json::json!({}), &missing),
            None
        );
    }

    #[test]
    fn what_is_unfinished_blocks_the_release_that_promises_it_all() {
        let rows = [pending("late", &[]), runs("done", &[])];
        let left = |version| overdue(version, &[("f", &rows)], &[("done", "field")]);
        for version in ["3.5.9", "2.9.0"] {
            assert_eq!(left(version), [""; 0], "{version}");
        }
        for version in ["3.6.0", "3.6.0-rc.1", "3.10.0", "4.0.0"] {
            assert_eq!(
                left(version),
                ["late: its document", "done: `field`"],
                "{version}"
            );
        }
    }
}

//! How each command shows that it has a `--json` document, and the check
//! that every one does.

use std::collections::BTreeMap;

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
                "`apvm {command}` has no --json sample. Every command answers --json with one \
                 document (.claude/skills/apvm-cli/references/json.md): add a `Row` for it to \
                 `ROWS` of its group's file in tests/cli_json/, then {}",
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
    }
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
        const SAMPLES: &[Sample] = &[case("", 0)];
        let x = || runs("x", SAMPLES);
        let new = problem(&[]);
        assert!(new.contains("`apvm x` has no --json sample"), "{new}");
        let twice = problem(&[x(), x()]);
        assert!(twice.contains("`apvm x` has 2 rows"), "{twice}");
        let gone = problem(&[x(), runs("gone", SAMPLES)]);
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
        const SAMPLES: &[Sample] = &[case("", 0)];
        let runs = proof_problem(&runs("update", SAMPLES)).expect("refused");
        assert!(runs.contains("use `Exempt`"), "{runs}");
    }
}

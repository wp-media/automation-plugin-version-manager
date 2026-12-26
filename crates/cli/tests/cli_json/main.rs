//! Every command's `--json`: the test walks the real binary's commands and
//! checks the document each one prints (`docs/plans/json-output.md`).
//!
//! - [`every_command_has_a_sample`]: each command that can run has one
//!   [`Row`] in its group's file. A new command fails until it has one.
//! - `samples::<group>`: each sample runs twice from a fresh [`Scene`],
//!   `--json` after the command and before it, the second time with nobody
//!   reading stderr. Both print one document that follows the rules
//!   ([`document`]) and is `samples/<command>.json`.
//! - [`every_command_answers_help_and_bad_flags_with_one_document`].
//!
//! To add or change a document: edit the group's `ROWS`, then
//! [`HOW_TO_WRITE`]. What changes from run to run gets a name instead
//! ([`Scene::named`]).
//!
//! Nothing here needs a network or touches the real home: every run has a
//! throwaway one ([`common::Sandbox`]).
#![cfg(unix)]

#[path = "../common/mod.rs"]
mod common;
#[path = "../common/lab.rs"]
mod lab;

mod document;
mod private;
mod proof;
mod scene;
mod volatile;

mod build;
mod cache;
mod config;
mod group;
mod plugins;
mod server;
mod site;
mod skill;
mod uninstall;
mod update;
mod wp;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;

use common::{stderr, stdout};
use proof::{Proof, Row, Sample};
use scene::{Scene, Stderr};

/// The variable that makes the samples be written instead of compared. A
/// run that writes one always fails, so it can never pass for a check.
const WRITE_SAMPLES: &str = "APVM_WRITE_JSON_SAMPLES";

/// How to write the sample files, for the messages.
const HOW_TO_WRITE: &str = "run `APVM_WRITE_JSON_SAMPLES=1 cargo test -p apvm --test cli_json` and \
                            review the diff of tests/cli_json/samples/";

/// Declares [`GROUPS`] from the group files, and one test for each.
macro_rules! groups {
    ($($file:ident),+ $(,)?) => {
        /// The rows of every group file, by its name.
        const GROUPS: &[(&str, &[Row])] = &[$((stringify!($file), $file::ROWS)),+];

        /// Runs the rows of each group file.
        mod samples {
            $(
                #[test]
                fn $file() {
                    super::check_rows(super::$file::ROWS);
                }
            )+
        }
    };
}

groups!(
    build, cache, config, group, plugins, server, site, skill, uninstall, update, wp
);

/// Fail with `problems`, one per paragraph, if there are any. No message
/// shows a token, wherever it comes from.
#[track_caller]
fn report(problems: &[String]) {
    assert!(
        problems.is_empty(),
        "{} problem(s):\n\n{}\n",
        problems.len(),
        private::without_tokens(&problems.join("\n\n"))
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// The walk
// ─────────────────────────────────────────────────────────────────────────────

/// A command of the binary, as its `--help --json` tells.
struct Command {
    /// Its name without `apvm`, empty for `apvm` itself.
    name: String,
    /// Whether it does something without a subcommand.
    runs: bool,
}

/// Every command of the binary, found from `apvm --help --json` down.
fn commands(scene: &Scene) -> Vec<Command> {
    let mut found = Vec::new();
    let mut left = vec![String::new()];
    while let Some(name) = left.pop() {
        let args = command_line(&name, &["--help"]);
        let out = scene.run(&name, &args, Stderr::Open);
        report(run_problem(&args, &out, 0).as_slice());
        let help = lab::json(&out)["help"].take();
        let subcommands: Vec<String> =
            serde_json::from_value(help["subcommands"].clone()).expect("names");
        left.extend(
            subcommands
                .iter()
                .map(|sub| format!("{name} {sub}").trim_start().to_string()),
        );
        found.push(Command {
            runs: help["requires_subcommand"] == Value::Bool(false),
            name,
        });
    }
    found
}

/// The arguments of `command`, `--json` right after it, then `args`.
fn command_line<'a>(command: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    let command = command.split_whitespace();
    command
        .chain(["--json"])
        .chain(args.iter().copied())
        .collect()
}

/// What is wrong with the run `out` of `apvm <args>`, if anything: its
/// exit status is not `exit`, or its stdout breaks a rule
/// ([`document::problems`]).
fn run_problem(args: &[&str], out: &Output, exit: i32) -> Option<String> {
    let mut problems = document::problems(&out.stdout, out.status.code().unwrap_or(-1));
    if out.status.code() != Some(exit) {
        problems.insert(
            0,
            format!("expected exit status {exit}, got {}", out.status),
        );
    }
    (!problems.is_empty()).then(|| {
        format!(
            "`apvm {}`:\n- {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            problems.join("\n- "),
            stdout(out),
            stderr(out)
        )
    })
}

#[test]
fn every_command_has_a_sample() {
    let scene = Scene::bare().expect("no tool needed");
    let commands: Vec<String> = commands(&scene)
        .into_iter()
        .filter(|command| command.runs)
        .map(|command| command.name)
        .collect();
    let mut problems = proof::coverage_problems(&commands, GROUPS);
    problems.extend(orphans());
    report(&problems);
}

/// The files of `samples/` that belong to no sample.
fn orphans() -> Vec<String> {
    let rows = GROUPS.iter().flat_map(|(_, rows)| *rows);
    let expected: BTreeSet<String> = rows
        .filter_map(|row| match row.proof {
            Proof::Runs(samples) => Some((row.command, samples)),
            _ => None,
        })
        .flat_map(|(command, samples)| {
            samples
                .iter()
                .map(move |sample| proof::file_name(command, sample.case))
        })
        .collect();
    std::fs::read_dir(samples_dir())
        .expect("tests/cli_json/samples")
        .map(|entry| entry.expect("entry").file_name().into_string())
        .map(|name| name.expect("UTF-8 name"))
        .filter(|name| !expected.contains(name))
        .map(|name| format!("tests/cli_json/samples/{name} belongs to no sample: delete it"))
        .collect()
}

#[test]
fn a_release_has_nothing_pending() {
    let overdue = proof::overdue(env!("CARGO_PKG_VERSION"), GROUPS, proof::MISSING_FIELDS);
    assert!(
        overdue.is_empty(),
        "3.6.0 promises the whole of references/json.md. Still `pending`, or in \
         `MISSING_FIELDS`, in tests/cli_json/: {overdue:#?}"
    );
}

#[test]
fn every_command_answers_help_and_bad_flags_with_one_document() {
    let scene = Scene::bare().expect("no tool needed");
    let mut problems = Vec::new();
    // `commands` checks each one's `--help`.
    for Command { name, .. } in commands(&scene) {
        let args = command_line(&name, &["--no-such-flag"]);
        let out = scene.run(&name, &args, Stderr::Open);
        problems.extend(run_problem(&args, &out, 2).or_else(|| {
            let code = lab::json(&out)["error"]["code"].take();
            (code != "invalid_input").then(|| {
                format!("`apvm {name} --json --no-such-flag`: `invalid_input` expected, not {code}")
            })
        }));
    }
    report(&problems);
}

// ─────────────────────────────────────────────────────────────────────────────
// The samples
// ─────────────────────────────────────────────────────────────────────────────

/// Run every sample of `rows`, and check that the pending ones still refuse
/// `--json`; fail with all that is wrong.
#[track_caller]
fn check_rows(rows: &[Row]) {
    let mut problems = Vec::new();
    for row in rows {
        if let Some(problem) = proof::proof_problem(row) {
            problems.push(format!("`apvm {}`: {problem}", row.command));
            continue;
        }
        match row.proof {
            Proof::Runs(samples) => {
                let found = samples
                    .iter()
                    .filter_map(|s| sample_problem(row.command, s));
                problems.extend(found);
            }
            Proof::Pending { args } if proof::runs_when_pending(row) => {
                problems.extend(pending_problem(row.command, args));
            }
            // Checked by `proof_problem`.
            Proof::Pending { .. } | Proof::Exempt { .. } => {}
        }
    }
    report(&problems);
}

/// Why `command` is not pending, if so: with `args`, it must refuse
/// `--json` because it has no document yet, and do nothing.
fn pending_problem(command: &str, args: &[&str]) -> Option<String> {
    let scene = Scene::bare().expect("no tool needed");
    scene.without_gh();
    // Made first: the copy some commands run from is in the scene.
    scene.binary(command);
    let before = scene.files();
    let args = command_line(command, args);
    let out = scene.run(command, &args, Stderr::Open);
    if scene.files() != before {
        return Some(format!(
            "`apvm {}` has no document yet, so it must do nothing, but it changed the files of \
             its home or working directory",
            args.join(" ")
        ));
    }
    let refused = run_problem(&args, &out, 1).is_none() && refuses_for_now(command, &out);
    (!refused).then(|| {
        format!(
            "`apvm {command}` is `pending`, but `apvm {}` is not refused for having no document \
             yet, in the words of `not_yet`. If it has one now, replace `pending` by `runs` in its \
             row, then {HOW_TO_WRITE}. If not, fix the row's arguments.\n--- {} ---\n{}\
             --- stderr ---\n{}",
            args.join(" "),
            out.status,
            stdout(&out),
            stderr(&out)
        )
    })
}

/// Whether `out` refuses `--json` as a command without a document does: its
/// message names the command (`'apvm cache'`, for all of `cache`), and is
/// all there is on stderr.
fn refuses_for_now(command: &str, out: &Output) -> bool {
    let error = lab::json(out)["error"].take();
    let message = error["message"].as_str().unwrap_or_default();
    let group = command.split(' ').next().unwrap_or_default();
    error["code"] == "invalid_input"
        && message.contains(&format!("'apvm {group}'"))
        && message.contains("has no --json output yet")
        && stderr(out) == format!("Error: {message}\n")
}

/// What is wrong with `sample` of `command`, if anything, in the first of
/// its two runs that fails (see the module).
fn sample_problem(command: &str, sample: &Sample) -> Option<String> {
    let after = command_line(command, sample.args);
    let mut before = vec!["--json"];
    before.extend(command.split_whitespace());
    before.extend(sample.args);
    for (args, stderr) in [(after, Stderr::Open), (before, Stderr::Closed)] {
        let Some(scene) = (sample.setup)() else {
            // The scene printed which tool this machine lacks.
            return std::env::var_os("CI")
                .map(|_| format!("`apvm {command}`: its samples cannot be skipped in CI"));
        };
        let out = scene.run(command, &args, stderr);
        let problem = run_problem(&args, &out, sample.exit).or_else(|| {
            let text = scene.named(&stdout(&out));
            private::problem(&text)
                .or_else(|| volatile::time_problem(&text))
                .or_else(|| {
                    let document = lab::json(&out);
                    proof::outdated_missing(command, &document, proof::MISSING_FIELDS)
                })
                .or_else(|| file_problem(&proof::file_name(command, sample.case), &text))
                .map(|problem| format!("`apvm {}`: {problem}", args.join(" ")))
        });
        if let Some(problem) = problem {
            return Some(match stderr {
                Stderr::Open => problem,
                Stderr::Closed => format!("With nobody reading stderr, {problem}"),
            });
        }
    }
    None
}

/// Where the sample files are.
fn samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/cli_json/samples")
}

/// How `text` differs from the sample file `name`, if it does. With
/// [`WRITE_SAMPLES`] the file is written then, and that is the problem told.
fn file_problem(name: &str, text: &str) -> Option<String> {
    let path = samples_dir().join(name);
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    if expected == text {
        return None;
    }
    if std::env::var_os(WRITE_SAMPLES).is_some_and(|value| value == "1") {
        std::fs::write(&path, text).expect("sample file");
        return Some(format!(
            "wrote tests/cli_json/samples/{name}. Review its diff, then run without {WRITE_SAMPLES}"
        ));
    }
    if !path.exists() {
        return Some(format!(
            "tests/cli_json/samples/{name} does not exist: {HOW_TO_WRITE}"
        ));
    }
    Some(format!(
        "its document is not tests/cli_json/samples/{name} (- the file, + apvm now):\n{}\n\
         Schema 1 only gains fields: never rename or remove one. If the change is wanted, \
         {HOW_TO_WRITE}; `references/json.md` must agree.",
        difference(&expected, text)
    ))
}

/// The lines that differ, those of `old` with a `-`, those of `new` with a
/// `+`, each run of them after the line before it.
fn difference(old: &str, new: &str) -> String {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // How many lines `old[i..]` and `new[j..]` have in common, in order.
    let mut common = vec![vec![0; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = if old[i] == new[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut changed) = (0, 0, false);
    let mut shown = Vec::new();
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            (i, j, changed) = (i + 1, j + 1, false);
            continue;
        }
        if !changed && i > 0 {
            shown.push(format!("  {}", old[i - 1]));
        }
        changed = true;
        if j == new.len() || (i < old.len() && common[i + 1][j] >= common[i][j + 1]) {
            shown.push(format!("- {}", old[i]));
            i += 1;
        } else {
            shown.push(format!("+ {}", new[j]));
            j += 1;
        }
    }
    shown.join("\n")
}

#[test]
fn a_difference_shows_only_the_lines_that_changed() {
    assert_eq!(
        difference("a\nb\nc\nd\ne\n", "a\nB\nc\nd\n"),
        "  a\n- b\n+ B\n  d\n- e"
    );
    assert_eq!(difference("b\n", "a\nb\n"), "+ a");
    assert_eq!(difference("", "x\n"), "+ x");
}

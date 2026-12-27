//! Tests of `apvm license` without a terminal: answers and pipes are scripted.

use std::io;
use std::path::PathBuf;

use clap::Parser;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::json::finish;

mod default;
mod edit;

const EMAIL: &str = "qa@example.test";
const KEY: &str = "fakekey1";

/// Answers from a script, noting what was asked.
#[derive(Default)]
struct Script {
    /// The answer to the email question; `None`: no terminal.
    email: Option<&'static str>,
    /// The answer to the key question; `None`: no terminal.
    key: Option<&'static str>,
    /// What is piped in; `None`: stdin is a terminal.
    piped: Option<&'static [u8]>,
    /// Every question and read fails.
    broken: bool,
    /// The answer to every question is not UTF-8.
    not_text: bool,
    /// What was asked or read, in order.
    asked: Vec<&'static str>,
}

impl Script {
    /// `value`, noted as `what`.
    fn answer<T>(&mut self, what: &'static str, value: Option<T>) -> io::Result<Option<T>> {
        self.asked.push(what);
        if self.broken {
            return Err(io::Error::other("gone"));
        }
        if self.not_text {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(value)
    }
}

impl Input for Script {
    fn ask_email(&mut self) -> io::Result<Option<String>> {
        self.answer("email", self.email.map(String::from))
    }

    fn ask_key(&mut self) -> io::Result<Option<String>> {
        self.answer("key", self.key.map(String::from))
    }

    fn piped(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        let bytes = self.piped.map(|all| all[..all.len().min(limit)].to_vec());
        self.answer("pipe", bytes)
    }
}

/// A terminal where the email and the key are answered.
fn terminal() -> Script {
    Script {
        email: Some("qa@example.test\n"),
        key: Some(KEY),
        ..Script::default()
    }
}

/// A script that pipes `bytes`, with nobody to ask.
fn pipe(bytes: &'static [u8]) -> Script {
    Script {
        piped: Some(bytes),
        ..Script::default()
    }
}

/// A license file in a folder of its own.
struct Home {
    dir: TempDir,
}

impl Home {
    /// Nothing stored yet.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        Self { dir }
    }

    /// The license `reseller` stored.
    fn with_one() -> Self {
        let home = Self::new();
        home.store(EMAIL, KEY);
        home
    }

    /// Store `reseller` with these values.
    fn store(&self, email: &str, key: &str) {
        let license = License::new("reseller", email, key).expect("valid");
        LicenseStore::new(self.file())
            .add(license, true)
            .expect("stored");
    }

    /// The license file.
    fn file(&self) -> PathBuf {
        self.dir.path().join("licenses.json")
    }

    /// The stored key of `reseller`.
    fn key(&self) -> String {
        let license = LicenseStore::new(self.file()).get("reseller");
        license.expect("stored").expose_key().to_string()
    }

    /// Run `apvm license <line>`, every confirmation answered `answer`.
    fn run(&self, line: &str, input: &mut Script, answer: Option<bool>) -> Run {
        let args = parsed(line);
        let mut recorder = Recorder::new();
        let outcome = recorder.run(answer, |console| args.run(&self.file(), input, console));
        assert_eq!(recorder.out, "", "`run` reports nothing");
        Run {
            outcome,
            questions: recorder.asked,
        }
    }

    /// The text of [`Home::run`], which must succeed.
    #[track_caller]
    fn text(&self, line: &str, input: &mut Script, answer: Option<bool>) -> String {
        let outcome = self.run(line, input, answer).outcome.expect(line);
        text(&outcome, &self.file())
    }

    /// The document of [`Home::run`], and what went to stderr.
    fn document(&self, line: &str, input: &mut Script, answer: Option<bool>) -> (Value, String) {
        let args = parsed(line);
        let mut recorder = Recorder::new();
        let _ = recorder.run(answer, |console| {
            let outcome = args.run(&self.file(), input, console);
            let answer = outcome.and_then(|outcome| reply(&outcome, &self.file(), console));
            finish(answer, console)
        });
        assert!(!recorder.out.contains(KEY), "{}", recorder.out);
        (recorder.document(), recorder.err)
    }
}

/// How [`Home::run`] ended.
struct Run {
    outcome: Result<Outcome, Failure>,
    questions: Vec<String>,
}

impl Run {
    /// Its code and message, which never hold the key.
    #[track_caller]
    fn refusal(self) -> (&'static str, String) {
        let failure = self.outcome.expect_err("refused");
        let told = format!("{failure} {failure:?} {:?}", failure.to_json());
        assert!(!told.contains(KEY), "{told}");
        (failure.code(), failure.to_string())
    }
}

/// The arguments of `apvm license <line>`.
fn parsed(line: &str) -> LicenseArgs {
    /// Only this command.
    #[derive(Parser)]
    struct Alone {
        #[command(flatten)]
        args: LicenseArgs,
    }
    let words = std::iter::once("license").chain(line.split_whitespace());
    Alone::try_parse_from(words).expect(line).args
}

#[test]
fn add_asks_for_the_email_then_the_key_and_stores_them() {
    let home = Home::new();
    let mut input = terminal();
    let told = home.text("add reseller", &mut input, None);
    assert_eq!(told, "Saved license 'reseller' (qa@example.test).\n");
    assert_eq!(input.asked, ["email", "key"]);
    assert_eq!(home.key(), KEY);
    let told = home.text("add reseller --replace", &mut terminal(), None);
    assert_eq!(told, "Replaced license 'reseller' (qa@example.test).\n");
}

#[test]
fn a_terminal_is_asked_for_the_key_even_with_key_stdin() {
    let mut input = terminal();
    let line = "add reseller --email qa@example.test --key-stdin";
    Home::new().text(line, &mut input, None);
    assert_eq!(input.asked, ["key"]);
}

#[test]
fn a_piped_key_is_read_only_with_key_stdin() {
    let home = Home::new();
    let line = "add reseller --email qa@example.test";
    let mut input = pipe(b"fakekey1\r\n");
    let (code, message) = home.run(line, &mut input, None).refusal();
    assert_eq!(code, "invalid_input");
    assert!(message.contains("--key-stdin"), "{message}");
    assert_eq!(input.asked, ["key"], "the pipe is left alone");

    let mut input = pipe(b"fakekey1\r\n");
    home.text(&format!("{line} --key-stdin"), &mut input, None);
    assert_eq!(input.asked, ["key", "pipe"]);
    assert_eq!(home.key(), KEY);
}

#[test]
fn a_piped_key_that_is_not_one_line_is_refused_and_not_repeated() {
    for piped in [&b""[..], b"\n", b"fakekey1\nfakekey1\n", b"fakekey1\xff"] {
        let home = Home::new();
        let line = "add reseller --email qa@example.test --key-stdin";
        let (code, message) = home.run(line, &mut pipe(piped), None).refusal();
        assert_eq!(code, "invalid_input");
        assert!(message.contains("one line"), "{message}");
        assert!(!home.file().exists());
    }
}

#[test]
fn a_terminal_stdin_without_a_terminal_stderr_is_not_read() {
    // Nobody can be asked, and what is typed would be shown.
    let line = "add reseller --email qa@example.test --key-stdin";
    let (code, message) = Home::new()
        .run(line, &mut Script::default(), None)
        .refusal();
    assert_eq!(code, "invalid_input");
    assert!(message.contains("pipe the key"), "{message}");
}

#[test]
fn nobody_to_ask_for_the_email_names_the_option() {
    let mut input = pipe(b"fakekey1");
    let run = Home::new().run("add reseller --key-stdin", &mut input, None);
    let (code, message) = run.refusal();
    assert_eq!(code, "invalid_input");
    assert!(message.contains("--email"), "{message}");
    assert_eq!(input.asked, ["email"]);
}

#[test]
fn what_can_be_refused_early_is_refused_before_a_question() {
    let home = Home::with_one();
    for (line, expected) in [
        ("add Reseller", "invalid license name"),
        ("add reseller", "'reseller' exists already"),
        ("add other --email fakekey1", "invalid license email"),
    ] {
        let mut input = terminal();
        let (code, message) = home.run(line, &mut input, None).refusal();
        assert_eq!(code, "invalid_input", "{line}");
        assert!(message.contains(expected), "{line}: {message}");
        assert!(input.asked.is_empty(), "{line}");
    }
    // A refused email that was typed: the key is not asked for.
    let mut input = Script {
        email: Some("fakekey1\n"),
        ..terminal()
    };
    let (_, message) = home.run("add other", &mut input, None).refusal();
    assert!(message.contains("invalid license email"), "{message}");
    assert_eq!(input.asked, ["email"]);
}

#[test]
fn the_name_is_checked_before_the_file_and_the_file_before_the_name_is_taken() {
    let home = Home::new();
    std::fs::create_dir(home.file()).expect("a directory in its place");
    for (line, expected) in [
        ("add Reseller", "invalid license name"),
        ("add reseller", "is not a regular file"),
        ("add reseller --replace", "is not a regular file"),
        ("list", "is not a regular file"),
        ("remove reseller -y", "is not a regular file"),
    ] {
        let mut input = terminal();
        let (code, message) = home.run(line, &mut input, None).refusal();
        assert_eq!(code, "invalid_input", "{line}");
        assert!(message.contains(expected), "{line}: {message}");
        assert!(input.asked.is_empty(), "{line}");
    }
}

#[test]
fn a_taken_name_says_how_to_replace_it() {
    let home = Home::with_one();
    let (_, message) = home.run("add reseller", &mut terminal(), None).refusal();
    assert_eq!(
        message,
        "a license named 'reseller' exists already\n  pass --replace to replace it"
    );
    let (document, _) = home.document("add reseller", &mut terminal(), None);
    assert_eq!(
        document,
        json!({
            "schema": 1,
            "error": {
                "code": "invalid_input",
                "message": "a license named 'reseller' exists already",
                "problems": [],
            },
            "notices": [{"kind": "hint", "message": "pass --replace to replace it"}],
        })
    );
}

#[test]
fn a_refused_key_is_not_repeated_and_nothing_is_stored() {
    for (line, key, expected) in [
        ("add reseller", "", "invalid license key"),
        ("add reseller", "fakekey12", "invalid license key"),
        ("add my-fakekey1", KEY, "must not contain the license key"),
    ] {
        let home = Home::new();
        let mut input = Script {
            key: Some(key),
            ..terminal()
        };
        let (code, message) = home.run(line, &mut input, None).refusal();
        assert_eq!(code, "invalid_input");
        assert!(message.contains(expected), "{message}");
        assert!(!home.file().exists());
    }
}

#[test]
fn a_terminal_or_pipe_that_fails_has_the_commands_own_code() {
    for line in [
        "add reseller",
        "add reseller --email qa@example.test",
        "add reseller --email qa@example.test --key-stdin",
    ] {
        let mut input = Script {
            broken: true,
            ..Script::default()
        };
        let (code, message) = Home::new().run(line, &mut input, None).refusal();
        assert_eq!(code, "license_failed", "{line}");
        assert!(message.contains("gone"), "{line}: {message}");
    }
}

#[test]
fn an_answer_that_is_not_text_is_an_invalid_one() {
    for (line, expected) in [
        ("add reseller", LicenseError::InvalidEmail),
        (
            "add reseller --email qa@example.test",
            LicenseError::InvalidKey,
        ),
    ] {
        let mut input = Script {
            not_text: true,
            ..Script::default()
        };
        let (code, message) = Home::new().run(line, &mut input, None).refusal();
        assert_eq!(code, "invalid_input", "{line}");
        assert_eq!(message, expected.to_string(), "{line}");
    }
}

#[test]
fn list_shows_names_and_emails_in_order_then_the_file() {
    let home = Home::with_one();
    let line = "add agency --email a@example.test";
    home.text(line, &mut terminal(), None);
    assert_eq!(
        home.text("list", &mut Script::default(), None),
        format!(
            "  NAME      EMAIL\n  agency    a@example.test\n  reseller  qa@example.test\n\n\
             File: {}\n",
            home.file().display()
        )
    );
}

#[test]
fn an_empty_list_says_how_to_add_one() {
    let home = Home::new();
    let hint = "No licenses stored. Add one: apvm license add <NAME>";
    assert_eq!(
        home.text("list", &mut Script::default(), None),
        format!("{hint}\n")
    );
    let (document, _) = home.document("list", &mut Script::default(), None);
    assert_eq!(
        document,
        json!({
            "schema": 1,
            "file": home.file().display().to_string(),
            "licenses": [],
            "default": null,
            "notices": [{"kind": "hint", "message": hint}],
        })
    );
}

#[test]
fn show_has_all_of_one_license_but_its_key() {
    let home = Home::with_one();
    let none = &mut Script::default();
    let file = home.file().display().to_string();
    assert_eq!(
        home.text("show reseller", none, None),
        format!(
            "License 'reseller'\n  email    qa@example.test\n  key      stored, never shown\n  \
             default  no\n  file     {file}\n"
        )
    );
    assert_eq!(
        home.document("show reseller", none, None).0,
        json!({
            "schema": 1,
            "file": file,
            "license": {"name": "reseller", "email": EMAIL},
            "default": false,
        })
    );
    assert!(none.asked.is_empty());
    let (code, message) = home.run("show fakekey1", none, None).refusal();
    assert_eq!(code, "invalid_input");
    assert_eq!(message, "no license has that name (stored: reseller)");
}

#[test]
fn remove_asks_and_removes_on_yes_only() {
    let home = Home::with_one();
    let question = "Remove license 'reseller' (qa@example.test)? [y/N]";
    let none = &mut Script::default();

    let declined = home.run("remove reseller", none, Some(false));
    assert_eq!(declined.questions, [question]);
    let declined = declined.outcome.expect("declined");
    assert_eq!(text(&declined, &home.file()), "Aborted. Nothing changed.\n");
    assert_eq!(home.key(), KEY);

    let told = home.text("remove reseller", none, Some(true));
    assert_eq!(told, "Removed license 'reseller'.\n");
    assert!(!home.file().exists(), "the last one takes the file with it");
}

/// How `remove reseller` ends when the license file is changed by `change`
/// before the question is answered with yes, and its document.
fn removed_while(home: &Home, change: impl Fn(&LicenseStore)) -> (Result<Outcome, Failure>, Value) {
    let args = parsed("remove reseller");
    let store = LicenseStore::new(home.file());
    let mut recorder = Recorder::new();
    let answer = |_: &str| {
        change(&store);
        Ok(Some(true))
    };
    let mut none = Script::default();
    let outcome = recorder.run_asking(answer, |console| {
        let outcome = args.run(&home.file(), &mut none, console);
        if let Err(failure) = &outcome {
            console.show(&failure.to_json().expect("a document"), true);
        }
        outcome
    });
    let document = outcome.is_err().then(|| recorder.document());
    (outcome, document.unwrap_or_default())
}

/// What another apvm does to the stored licenses.
type Change<'a> = &'a dyn Fn(&LicenseStore);

#[test]
fn remove_refuses_a_license_that_changed_during_the_question() {
    let replaced = |email: &'static str, key: &'static str| {
        move |store: &LicenseStore| {
            let license = License::new("reseller", email, key).expect("valid");
            store.add(license, true).expect("replaced");
        }
    };
    let gone = |store: &LicenseStore| drop(store.remove("reseller").expect("removed"));
    let changes: [(Change<'_>, usize); 3] = [
        (&replaced("new@example.test", KEY), 1),
        (&replaced(EMAIL, "fakekey2"), 1),
        (&gone, 0),
    ];
    for (change, left) in changes {
        let home = Home::with_one();
        let (outcome, document) = removed_while(&home, change);
        let failure = outcome.expect_err("refused");
        let message = "license 'reseller' changed while you were confirming; nothing was \
                       removed: run the command again";
        assert_eq!(failure.to_string(), message);
        assert_eq!(document["error"]["code"], "inventory_changed");
        assert_eq!(document["error"]["message"], message);
        let stored = LicenseStore::new(home.file()).list().expect("readable");
        assert_eq!(stored.len(), left);
    }
}

#[test]
fn remove_ignores_what_happens_to_other_licenses_during_the_question() {
    let home = Home::with_one();
    let (outcome, _) = removed_while(&home, |store| {
        let other = License::new("agency", EMAIL, "fakekey2").expect("valid");
        store.add(other, false).expect("added");
    });
    assert!(matches!(outcome, Ok(Outcome::Removed { .. })));
    let stored = LicenseStore::new(home.file()).list().expect("readable");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].name(), "agency");
}

#[test]
fn remove_with_yes_asks_nothing() {
    let run = Home::with_one().run("remove reseller -y", &mut Script::default(), None);
    assert!(matches!(run.outcome, Ok(Outcome::Removed { .. })));
    assert!(run.questions.is_empty());
}

#[test]
fn remove_with_nobody_to_ask_keeps_the_license() {
    let home = Home::with_one();
    let run = home.run("remove reseller", &mut Script::default(), None);
    let (code, message) = run.refusal();
    assert_eq!(code, "confirmation_required");
    assert!(message.contains("pass -y"), "{message}");
    assert_eq!(home.key(), KEY);
}

#[test]
fn an_unknown_name_is_not_repeated() {
    for (home, stored) in [
        (Home::new(), "none is stored"),
        (Home::with_one(), "stored: reseller"),
    ] {
        let run = home.run("remove fakekey1", &mut Script::default(), Some(true));
        assert!(run.questions.is_empty());
        let (code, message) = run.refusal();
        assert_eq!(code, "invalid_input");
        assert!(message.contains(stored), "{message}");
    }
}

#[test]
fn each_document_has_the_name_and_email_and_no_key() {
    let home = Home::new();
    let shown = json!({"name": "reseller", "email": EMAIL});
    let none = &mut Script::default();
    let add = |line| home.document(line, &mut terminal(), None).0;
    assert_eq!(
        add("add reseller"),
        json!({"schema": 1, "license": shown, "replaced": false})
    );
    assert_eq!(
        add("add reseller --replace"),
        json!({"schema": 1, "license": shown, "replaced": true})
    );
    assert_eq!(
        home.document("list", none, None).0,
        json!({
            "schema": 1,
            "file": home.file().display().to_string(),
            "licenses": [shown],
            "default": null,
        })
    );
    let (declined, told) = home.document("remove reseller", none, Some(false));
    assert_eq!(
        declined,
        json!({"schema": 1, "operation": "license remove", "aborted": true, "ok": true})
    );
    assert_eq!(told, "Aborted. Nothing changed.\n");
    assert_eq!(
        home.document("remove reseller", none, Some(true)).0,
        json!({"schema": 1, "removed": shown, "was_default": false})
    );
}

//! `apvm license` with the real binary: what a terminal shows, where the file
//! goes and who can read it, and that the key is in no output. Every run here
//! has `--verbose` and `RUST_LOG=trace` ([`run`]).
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use common::shell::{PROMPT, Shell, become_shell};
use common::terminal::Terminal;
use common::{APVM, Sandbox, assert_exit, spawn_retrying_busy, stderr, stdout, write_input};

/// The key of every license here.
const KEY: &str = "fakekey1";

/// The arguments that store `reseller`, its key piped.
const ADD: &str = "license add reseller --email qa@example.test --key-stdin";

/// `apvm --verbose <line>` that logs everything, ready to run.
fn command(sandbox: &Sandbox, line: &str) -> Command {
    let mut command = sandbox.command_for(Path::new(APVM));
    command
        .env("RUST_LOG", "trace")
        .arg("--verbose")
        .args(line.split_whitespace());
    command
}

/// Fail when `text` holds the key, in any case.
#[track_caller]
fn assert_no_key(text: &str) {
    assert!(!text.to_lowercase().contains(KEY), "{text}");
}

/// Run [`command`] with `piped` on stdin; its output must not hold the key.
#[track_caller]
fn run_with(sandbox: &Sandbox, line: &str, piped: &str, env: &[(&str, &OsStr)]) -> Output {
    let mut command = command(sandbox, line);
    command
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_retrying_busy(|| command.spawn()).expect("apvm starts");
    write_input(&mut child.stdin.take().expect("stdin"), piped.as_bytes());
    let out = child.wait_with_output().expect("apvm ends");
    assert_no_key(&format!("{}{}", stdout(&out), stderr(&out)));
    out
}

/// [`run_with`] without more variables.
#[track_caller]
fn run(sandbox: &Sandbox, line: &str, piped: &str) -> Output {
    run_with(sandbox, line, piped, &[])
}

/// A sandbox where `reseller` is stored.
fn stored() -> Sandbox {
    let sandbox = Sandbox::new();
    assert_exit(&run(&sandbox, ADD, KEY), 0);
    sandbox
}

/// The one document on stdout.
#[track_caller]
fn document(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(out)))
}

/// The permission bits of `path`.
fn mode(path: &Path) -> u32 {
    let metadata = fs::metadata(path).expect("a file");
    metadata.permissions().mode() & 0o777
}

/// The license file as JSON.
fn content(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("the file")).expect("JSON")
}

#[test]
fn a_key_typed_on_a_terminal_is_stored_and_shown_nowhere() {
    let sandbox = Sandbox::new();
    let terminal = Terminal::with(b"qa@example.test\n").then_unseen(b"fakekey1\n");
    let out = terminal.run(command(&sandbox, "license add reseller"), true);
    assert_exit(&out, 0);
    assert_eq!(
        stdout(&out),
        "Saved license 'reseller' (qa@example.test).\n"
    );
    let told = terminal.told();
    assert_no_key(&told);
    // The line is ended, so what follows does not start after the question.
    assert!(told.contains("License key (not shown): \r\n"), "{told:?}");
    assert!(told.contains("License email: "), "{told:?}");
    assert_eq!(content(&sandbox.licenses_file())["licenses"][0]["key"], KEY);
}

#[test]
fn a_key_typed_with_json_is_shown_nowhere_either() {
    let sandbox = stored();
    let terminal = Terminal::with(b"").then_unseen(b"fakekey1\n");
    let line = format!("{ADD} --replace --json");
    let out = terminal.run(command(&sandbox, &line), true);
    assert_exit(&out, 0);
    assert_eq!(
        document(&out),
        json!({
            "schema": 1,
            "license": {"name": "reseller", "email": "qa@example.test"},
            "replaced": true,
        })
    );
    let told = terminal.told();
    assert_no_key(&told);
    assert!(told.contains("License key (not shown): "), "{told:?}");
}

#[test]
fn nothing_typed_at_the_hidden_question_stores_nothing() {
    // Enter, and Ctrl-D.
    for typed in [b"\n", b"\x04"] {
        let sandbox = Sandbox::new();
        let terminal = Terminal::with(b"").then_unseen(typed);
        let line = "license add reseller --email qa@example.test";
        let out = terminal.run(command(&sandbox, line), true);
        assert_exit(&out, 1);
        let told = terminal.told();
        assert!(told.contains("Error: invalid license key"), "{told}");
        assert!(!sandbox.licenses_file().exists());
    }
}

/// The question for the key.
const QUESTION: &str = "License key (not shown): ";

#[test]
fn the_terminal_is_as_before_after_the_hidden_question() {
    for (typed, exit) in [
        (&b"fakekey1\n"[..], Some(0)),
        (b"no key\n", Some(1)),
        (b"\x04", Some(1)),
        (b"\xff\n", Some(1)),
        (b"\x1a\n", Some(1)),
        (b"\x03", None),
        // What was pasted after it is not shown, nor left for the shell.
        (b"fake\x03key1\nfakekey1\n", None),
    ] {
        let sandbox = Sandbox::new();
        let terminal = Terminal::with(b"").then_unseen(typed);
        let before = terminal.mode();
        let line = "license add reseller --email qa@example.test";
        let out = terminal.run(command(&sandbox, line), true);
        assert_eq!(out.status.code(), exit, "{typed:?}");
        assert_eq!(terminal.mode(), before, "{typed:?}");
        assert_eq!(terminal.unread(), 0, "{typed:?}");
        assert_no_key(&terminal.told());
        assert_eq!(sandbox.licenses_file().exists(), exit == Some(0));
        if exit.is_none() {
            // As after any Ctrl-C.
            assert_eq!(out.status.signal(), Some(2), "{typed:?}");
        }
    }
}

#[test]
fn an_answer_that_is_not_text_is_an_invalid_one() {
    let key = Terminal::with(b"").then_unseen(b"fakekey1\xff\n");
    let email = Terminal::with(b"fakekey1\xff\n");
    for (terminal, line, expected) in [
        (
            key,
            "license add reseller --email qa@example.test --json",
            "invalid license key: ",
        ),
        (
            email,
            "license add reseller --json",
            "invalid license email: ",
        ),
    ] {
        let sandbox = Sandbox::new();
        let out = terminal.run(command(&sandbox, line), true);
        assert_exit(&out, 1);
        let error = document(&out)["error"].take();
        assert_eq!(error["code"], "invalid_input", "{error}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.starts_with(expected), "{message}");
        assert_no_key(message);
        let told = terminal.told();
        assert!(told.contains(&format!("Error: {expected}")), "{told}");
    }
}

/// The command that asks for the key, typed in a [`Shell`].
const TYPED: &str = "$APVM license add reseller --email qa@example.test";

/// Not a test of its own: what [`Shell::start`] runs.
#[test]
fn becomes_a_shell() {
    become_shell();
}

/// Run `test` in each shell this machine has; the key must never be shown.
fn in_each_shell(test: impl Fn(&Sandbox, &mut Shell)) {
    for name in ["bash", "sh"] {
        let sandbox = Sandbox::new();
        let Some(mut shell) = Shell::start(&sandbox, name, "becomes_a_shell") else {
            continue;
        };
        test(&sandbox, &mut shell);
        // The shell works, and shows what is typed.
        let told = shell.types("echo vi''sible\r", PROMPT);
        assert!(told.contains("echo vi''sible"), "{name}: {told}");
        assert!(told.contains("\nvisible"), "{name}: {told}");
        assert_no_key(shell.all_shown());
    }
}

#[test]
fn ctrl_z_at_the_hidden_question_does_not_stop_apvm() {
    in_each_shell(|sandbox, shell| {
        // Nor does Ctrl-\ end it: both make the key an invalid one.
        for key in ["\x1a", "\x1c"] {
            shell.types(&format!("{TYPED}\r"), QUESTION);
            let told = shell.types(&format!("{key}fakekey1\r"), PROMPT);
            assert!(told.contains("Error: invalid license key"), "{told}");
        }
        assert!(!sandbox.licenses_file().exists());
    });
}

#[test]
fn ctrl_c_at_the_hidden_question_interrupts_as_anywhere_else() {
    in_each_shell(|sandbox, shell| {
        shell.types(&format!("{TYPED}\r"), QUESTION);
        shell.types("fakeke\x03", PROMPT);
        let told = shell.types("echo \"status $?\"\r", PROMPT);
        assert!(told.contains("\nstatus 130"), "{told}");
        // A script ends with it, instead of going on.
        shell.types(&format!("sh -c '{TYPED}; echo went on'\r"), QUESTION);
        let told = shell.types("\x03", PROMPT);
        assert!(!told.contains("went on"), "{told}");
        assert!(!sandbox.licenses_file().exists());
    });
}

#[test]
fn the_hidden_question_works_in_a_job_brought_to_the_foreground() {
    in_each_shell(|sandbox, shell| {
        // apvm starts while the shell edits a line, in a mode of its own that
        // must not be taken for the one to put back. On a slow machine it may
        // start later: that passes too, but proves less.
        let job = format!("(sleep 0.2; exec {TYPED}) &\r");
        shell.types(&job, PROMPT);
        std::thread::sleep(Duration::from_millis(600));
        shell.types("fg\r", QUESTION);
        shell.types("fakekey1\r", "Saved license 'reseller'");
        shell.shows(PROMPT);
        assert!(sandbox.licenses_file().exists());
    });
}

#[test]
fn a_job_that_nobody_can_resume_is_told_that_the_terminal_fails() {
    in_each_shell(|sandbox, shell| {
        // Its parent ends at once, so the job belongs to no shell any more.
        // The terminal must be named: a shell gives such a job no input.
        shell.types(&format!("((sleep 0.3; exec {TYPED}) <&2 &)\r"), PROMPT);
        // With its line end: nobody waits for the job, so the rest of the line
        // could come in the middle of what is typed next.
        let told = shell.shows("Input/output error (os error 5)\r\n");
        assert!(
            told.contains("Error: IO error: Failed to read user input: "),
            "{told}"
        );
        assert!(!sandbox.licenses_file().exists());
    });
}

#[test]
fn a_terminal_without_a_visible_stderr_is_not_asked_for_the_key() {
    let sandbox = Sandbox::new();
    // Typed ahead; with stderr elsewhere it would be read and shown.
    let terminal = Terminal::with(b"\n");
    let out = terminal.run(command(&sandbox, ADD), false);
    assert_exit(&out, 1);
    let told = stderr(&out);
    assert!(
        told.contains("the license key can't be asked for"),
        "{told}"
    );
    assert!(!sandbox.licenses_file().exists());
}

#[test]
fn the_default_file_is_private_and_in_the_home() {
    let sandbox = Sandbox::new().without_env("APVM_LICENSES");
    let file = sandbox.home().join(".apvm/licenses.json");
    assert_exit(&run(&sandbox, ADD, "fakekey1\n"), 0);
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().expect("~/.apvm")), 0o700);
    assert_eq!(content(&file)["licenses"][0]["name"], "reseller");

    let out = run(&sandbox, "license list", "");
    assert_exit(&out, 0);
    let expected = format!(
        "  NAME      EMAIL\n  reseller  qa@example.test\n\nFile: {}\n",
        file.display()
    );
    assert_eq!(stdout(&out), expected);
}

#[test]
fn apvm_licenses_names_another_file_unless_it_is_empty() {
    let sandbox = Sandbox::new();
    let other = sandbox.scratch().join("other/l.json");
    let env = [("APVM_LICENSES", other.as_os_str())];
    assert_exit(&run_with(&sandbox, ADD, KEY, &env), 0);
    assert_eq!(mode(&other), 0o600);
    let default = sandbox.home().join(".apvm/licenses.json");
    assert!(!default.exists() && !sandbox.licenses_file().exists());

    let env = [("APVM_LICENSES", OsStr::new(""))];
    assert_exit(&run_with(&sandbox, ADD, KEY, &env), 0);
    assert!(default.exists());
}

#[test]
fn the_default_is_a_private_file_beside_the_licenses_wherever_these_are() {
    let sandbox = Sandbox::new();
    let other = sandbox.scratch().join("other/l.json");
    let env = [("APVM_LICENSES", other.as_os_str())];
    assert_exit(&run_with(&sandbox, ADD, KEY, &env), 0);
    let set = "license default reseller";
    assert_exit(&run_with(&sandbox, set, "", &env), 0);
    let file = other.with_file_name("l.json.default");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(content(&file), json!({"version": 1, "name": "reseller"}));

    let elsewhere = run(&sandbox, "license default --json", "");
    assert_exit(&elsewhere, 0);
    assert_eq!(document(&elsewhere)["default"], Value::Null);
    let there = run_with(&sandbox, "license default", "", &env);
    assert_eq!(
        stdout(&there),
        "Default license: 'reseller' (qa@example.test)\n"
    );
}

/// Every command, refused before it asks anything, with `expected` in its
/// message; the file stays as it is.
#[track_caller]
fn assert_all_refuse(sandbox: &Sandbox, expected: &str) {
    let file = sandbox.licenses_file();
    let before = fs::read(&file).expect("the file");
    for line in [
        ADD,
        "license edit reseller --key-stdin",
        "license list",
        "license show reseller",
        "license remove reseller -y",
        "license default reseller",
    ] {
        let out = run(sandbox, line, KEY);
        assert_exit(&out, 1);
        let told = stderr(&out);
        assert!(told.contains(expected), "{line}: {told}");
        let out = run(sandbox, &format!("{line} --json"), KEY);
        assert_exit(&out, 1);
        let error = document(&out)["error"].take();
        assert_eq!(error["code"], "invalid_input", "{line}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains(expected), "{line}: {message}");
    }
    assert_eq!(fs::read(&file).expect("the file"), before);
}

#[test]
fn a_file_others_can_read_is_refused() {
    let sandbox = stored();
    let mode = fs::Permissions::from_mode(0o644);
    fs::set_permissions(sandbox.licenses_file(), mode).expect("chmod");
    assert_all_refuse(&sandbox, "can be read by other users");
}

#[test]
fn a_linked_file_is_refused() {
    let sandbox = stored();
    let target = sandbox.scratch().join("target.json");
    fs::rename(sandbox.licenses_file(), &target).expect("moved");
    symlink(&target, sandbox.licenses_file()).expect("a link");
    assert_all_refuse(&sandbox, "is a symbolic link");
}

#[test]
fn a_broken_file_is_refused_without_quoting_it() {
    for broken in [
        r#"{"version": 1, "licenses": [{"name": "fakekey1"}]}"#,
        r#"{"version": "fakekey1", "licenses": []}"#,
        "fakekey1",
    ] {
        let sandbox = stored();
        fs::write(sandbox.licenses_file(), broken).expect("written");
        assert_all_refuse(&sandbox, "is not valid");
    }
}

#[test]
fn a_key_typed_in_the_wrong_place_is_repeated_nowhere() {
    let sandbox = stored();
    for (line, exit) in [
        ("license add reseller fakekey1", 2),
        ("license add reseller --key fakekey1", 2),
        ("license add reseller --key=fakekey1", 2),
        ("license add reseller --key-stdin=fakekey1", 2),
        ("license add reseller --fakekey1", 2),
        ("license fakekey1", 2),
        ("licence add reseller --key fakekey1", 2),
        ("license list fakekey1", 2),
        ("license edit fakekey1", 2),
        ("license edit reseller --key fakekey1", 2),
        ("license edit reseller --new-key=fakekey1", 2),
        ("license show reseller fakekey1", 2),
        ("license default reseller fakekey1", 2),
        ("license default fakekey1 --unset", 2),
        ("license default --unset=fakekey1", 2),
        // As the name (alone, and with more), the new name, or the email.
        ("license show fakekey1", 1),
        ("license default fakekey1", 1),
        ("license edit fakekey1 --key-stdin", 1),
        ("license edit reseller --name fakekey1 --key-stdin", 1),
        ("license edit reseller --name FAKEKEY1", 1),
        ("license edit reseller --email fakekey1", 1),
        ("license remove fakekey1", 1),
        ("license remove fakekey1 -y", 1),
        ("license add FAKEKEY1", 1),
        (
            "license add fakekey1 --email qa@example.test --key-stdin",
            1,
        ),
        ("license add other --email fakekey1 --key-stdin", 1),
        ("license add fakekey1 --key-stdin", 1),
    ] {
        let out = run(&sandbox, line, KEY);
        assert_exit(&out, exit);
        assert!(stderr(&out).to_lowercase().contains("error: "), "{line}");
        let out = run(&sandbox, &format!("--json {line}"), KEY);
        assert_exit(&out, exit);
        let error = document(&out)["error"].take();
        assert_eq!(error["code"], "invalid_input", "{line}");
    }
    let licenses = content(&sandbox.licenses_file());
    assert_eq!(licenses["licenses"].as_array().expect("a list").len(), 1);
}

#[test]
fn a_new_key_typed_on_a_terminal_is_stored_and_shown_nowhere() {
    let sandbox = stored();
    for (more, typed) in [("", "fakekey2"), (" --json", "fakekey3")] {
        let terminal = Terminal::with(b"").then_unseen(format!("{typed}\n").as_bytes());
        let line = format!("license edit reseller --new-key{more}");
        let out = terminal.run(command(&sandbox, &line), true);
        assert_exit(&out, 0);
        let told = format!("{}{}", stdout(&out), terminal.told());
        assert!(told.contains("License key (not shown): "), "{told:?}");
        assert!(!told.contains("fakekey"), "{told:?}");
        let licenses = content(&sandbox.licenses_file());
        assert_eq!(licenses["licenses"][0]["key"], typed);
        assert_eq!(mode(&sandbox.licenses_file()), 0o600);
    }
}

#[test]
fn edit_without_a_change_is_refused_by_its_arguments() {
    let out = run(&stored(), "license edit reseller", "");
    assert_exit(&out, 2);
    let told = stderr(&out);
    let usage = "Usage: apvm license edit <NAME> <OPTION>…";
    assert!(told.contains(usage), "{told}");
    assert!(told.contains("--email <EMAIL>|--name <NEW_NAME>"), "{told}");
}

#[test]
fn a_removal_is_asked_about_on_a_terminal() {
    let sandbox = stored();
    let question = "Remove license 'reseller' (qa@example.test)? [y/N]";
    let terminal = Terminal::with(b"n\n");
    let out = terminal.run(command(&sandbox, "license remove reseller --json"), true);
    assert_exit(&out, 0);
    assert_eq!(
        document(&out),
        json!({"schema": 1, "operation": "license remove", "aborted": true, "ok": true})
    );
    let told = terminal.told();
    assert!(told.contains(question), "{told}");
    assert!(told.contains("Aborted. Nothing changed."), "{told}");
    assert!(sandbox.licenses_file().exists());

    let terminal = Terminal::with(b"y\n");
    let out = terminal.run(command(&sandbox, "license remove reseller"), true);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "Removed license 'reseller'.\n");
    assert_no_key(&terminal.told());
    assert!(!sandbox.licenses_file().exists());
}

#[test]
fn the_help_says_that_the_name_is_ones_own_choice() {
    let sandbox = Sandbox::new();
    let out = run(&sandbox, "license add --help", "");
    assert_exit(&out, 0);
    let help = stdout(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for said in [
        "name of your own choice",
        "not a type of license",
        "reseller",
    ] {
        assert!(help.contains(said), "{help}");
    }
}

#[test]
fn the_help_names_both_commands_that_take_a_license() {
    let out = run(&Sandbox::new(), "license --help", "");
    assert_exit(&out, 0);
    let help = stdout(&out);
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in [
        "`apvm build wp-rocket <GIT_REF> --license <NAME>` puts one into the zip it delivers",
        "`apvm wp install … wp-rocket <GIT_REF> --license <NAME>` into the plugin it installs",
    ] {
        assert!(help.contains(part), "{help}");
    }
}

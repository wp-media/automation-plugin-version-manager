//! End-to-end tests of the `apvm` binary: argument parsing, exit codes, and
//! the offline commands (`list`, `info`, `cache`, early `build` failures).
//!
//! Each test runs the real binary inside a hermetic [`common::Sandbox`] — no
//! network, no access to the developer's `~/.apvm` or `~/.claude`.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use common::rocket;
use common::shell::{PROMPT, Shell, become_shell};
use common::{
    NO_GH_HOST, NO_GH_SETTINGS, Sandbox, assert_exit, git_in, spawn_retrying_busy, stderr, stdout,
};

// ─────────────────────────────────────────────────────────────────────────────
// Global flags and parsing
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn version_flag_prints_crate_version_and_author() {
    let out = Sandbox::new().run(&["--version"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some(concat!("apvm ", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(lines.next(), Some(env!("CARGO_PKG_AUTHORS")));
}

#[test]
fn version_flag_is_accepted_on_subcommands() {
    // `propagate_version` — documented as "supported on every subcommand".
    for sub in ["cache", "config", "skill", "build"] {
        let out = Sandbox::new().run(&[sub, "-V"]);
        assert_exit(&out, 0);
        assert!(
            stdout(&out).contains(env!("CARGO_PKG_VERSION")),
            "`apvm {sub} -V` did not print the version: {}",
            stdout(&out)
        );
    }
}

#[test]
fn help_lists_every_top_level_command() {
    let out = Sandbox::new().run(&["--help"]);
    assert_exit(&out, 0);
    let help = stdout(&out);
    for command in [
        "build",
        "list",
        "info",
        "cache",
        "config",
        "skill",
        "update",
        "uninstall",
    ] {
        assert!(
            help.lines()
                .any(|l| l.trim_start().starts_with(&format!("{command} "))),
            "`--help` does not list `{command}`:\n{help}"
        );
    }
}

#[test]
fn usage_errors_exit_with_code_2() {
    // clap's usage-error code; `1` is reserved for command failures, so
    // scripts can tell "wrong invocation" from "the command failed".
    for args in [
        &["no-such-command"][..],
        &[][..],
        &["build"][..],
        &["info"][..],
        &["list", "--no-such-flag"][..],
    ] {
        let out = Sandbox::new().run(args);
        assert_exit(&out, 2);
        assert!(stdout(&out).is_empty(), "usage errors must go to stderr");
    }
}

#[test]
fn verbose_flag_is_global() {
    let out = Sandbox::new().run(&["list", "--verbose"]);
    assert_exit(&out, 0);
}

// ─────────────────────────────────────────────────────────────────────────────
// --json
// ─────────────────────────────────────────────────────────────────────────────

/// Stdout as exactly one JSON document.
#[track_caller]
fn json(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_str(&stdout(out))
        .unwrap_or_else(|e| panic!("not one JSON document ({e}): {}", stdout(out)))
}

#[test]
fn json_is_accepted_before_and_after_the_command() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["list", "--json"]);
    assert_exit(&out, 0);
    assert_eq!(stderr(&out), "");
    let document = json(&out);
    assert_eq!(document["schema"], 1);
    assert_eq!(
        document["plugins"][0],
        serde_json::json!({
            "name": "backwpup", "owner": "wp-media", "repo": "backwpup-pro", "private": true
        })
    );
    assert_eq!(sandbox.run(&["--json", "list"]).stdout, out.stdout);

    // A command that prints its document itself: once.
    let out = sandbox.run(&["server", "list", "--json"]);
    assert_exit(&out, 0);
    assert_eq!(json(&out)["servers"], serde_json::json!([]));
    for args in [
        &["--json", "server", "list"][..],
        &["server", "--json", "list"],
    ] {
        assert_eq!(sandbox.run(args).stdout, out.stdout, "{args:?}");
    }
    let out = sandbox.run(&["--json", "server", "show", "nope"]);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
}

#[test]
fn a_quiet_status_query_with_json_is_refused_with_a_document() {
    // clap refuses the two only when `--json` comes after the command.
    let out = Sandbox::new().run(&["--json", "wp", "is-active", "-s", "a", "x", "--quiet"]);
    assert_exit(&out, 2);
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
}

#[test]
fn refused_arguments_are_one_document_and_claps_text_on_stderr() {
    let sandbox = Sandbox::new();
    for args in [
        &[][..],
        &["cache"],
        &["no-such-command"],
        &["build"],
        &["list", "--no-such-flag"],
        &["config", "set", "token"],
        &["wp", "run", "-s", "a", "plugin", "--", "list"],
    ] {
        let json_first: Vec<&str> = std::iter::once("--json")
            .chain(args.iter().copied())
            .collect();
        let out = sandbox.run(&json_first);
        assert_exit(&out, 2);
        assert_eq!(json(&out)["error"]["code"], "invalid_input", "{args:?}");
        assert!(stderr(&out).contains("Usage: apvm"), "{args:?}");
    }
    // Not apvm's `--json`: text, as without it.
    for args in [
        &["wp", "run", "-s", "a", "plugin", "--", "list", "--json"][..],
        &["list", "--json=true"],
    ] {
        let out = sandbox.run(args);
        assert_exit(&out, 2);
        assert_eq!(stdout(&out), "", "{args:?}");
    }
}

#[test]
fn a_token_in_refused_config_arguments_is_only_on_stderr() {
    let out = Sandbox::new().run(&["config", "set", "token", "a", "ghp_SECRET", "--json"]);
    assert_exit(&out, 2);
    assert!(stderr(&out).contains("ghp_SECRET"), "{}", stderr(&out));
    assert_eq!(
        json(&out)["error"],
        serde_json::json!({
            "code": "invalid_input", "message": "unexpected argument found", "problems": [],
        })
    );
}

#[test]
fn help_and_version_are_documents_with_the_same_content_as_the_text() {
    let sandbox = Sandbox::new();
    for args in [
        &["--help"][..],
        &["-h"],
        &["build", "--help"],
        &["help", "cache"],
    ] {
        let text = sandbox.run(args);
        let args: Vec<&str> = std::iter::once("--json")
            .chain(args.iter().copied())
            .collect();
        let out = sandbox.run(&args);
        assert_exit(&out, 0);
        assert_eq!(stderr(&out), "", "{args:?}");
        let document = json(&out);
        assert_eq!(document["help"]["text"], stdout(&text), "{args:?}");
    }
    let out = sandbox.run(&["--version", "--json"]);
    assert_exit(&out, 0);
    assert_eq!(stderr(&out), "");
    assert_eq!(json(&out)["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn a_closed_stream_does_not_change_how_refused_arguments_and_help_end() {
    let sandbox = Sandbox::new();
    for (args, exit) in [
        (&["--json", "no-such-command"][..], 2),
        (&["--json", "cache"], 2),
        (&["--json", "--help"], 0),
        (&["--json", "--version"], 0),
    ] {
        let (reader, writer) = std::io::pipe().expect("create pipe");
        drop(reader);
        let out = sandbox
            .command_for(Path::new(common::APVM))
            .args(args)
            .stdout(writer)
            .output()
            .expect("run apvm");
        assert_exit(&out, exit);
        let out = run_with_closed_stderr(&sandbox, args, &[]);
        assert_exit(&out, exit);
        assert_eq!(json(&out)["schema"], 1, "{args:?}");
    }
}

#[test]
fn a_config_file_apvm_cannot_use_is_one_document_without_its_values() {
    let sandbox = Sandbox::new();
    let file = sandbox.config_file();
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("~/.apvm");
    std::fs::write(&file, r#"{"cache_enabled": "ghp_SECRET"}"#).expect("config.json");
    let text = sandbox.run(&["list"]);
    assert_exit(&text, 1);
    // stderr quotes the value: the test would prove nothing otherwise.
    assert!(stderr(&text).contains("ghp_SECRET"), "{}", stderr(&text));

    let out = sandbox.run(&["list", "--json"]);
    assert_exit(&out, 1);
    assert_eq!(stderr(&out), stderr(&text));
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
    let shown = stdout(&out).to_lowercase();
    assert!(!shown.contains("ghp_secret"), "{shown}");
}

/// Assert that `out` is the refusal of a token holding `SECRET`, found in
/// `source`: exit 1, one line on stderr and, with `--json`, one document, none
/// of which shows the token.
#[track_caller]
fn assert_token_refused(out: &std::process::Output, source: &str, with_json: bool) {
    assert_exit(out, 1);
    let message = format!(
        "Configuration error: the GitHub token (source: {source}) cannot be used: it contains \
         a line break (does it come from a file with Windows line endings?)"
    );
    let shown = stderr(out);
    // `update` first says what it does.
    let error = shown
        .strip_prefix("info  Checking for updates...\n")
        .unwrap_or(&shown);
    assert_eq!(error, format!("Error: {message}\n"));
    assert!(!stdout(out).contains("SECRET"), "{}", stdout(out));
    if with_json {
        let document = json(out);
        assert_eq!(document["error"]["code"], "invalid_input");
        assert_eq!(document["error"]["message"], message);
    } else {
        assert_eq!(stdout(out), "");
    }
}

/// Run `binary`, a copy of apvm in `sandbox`, with `args` and `env` added:
/// for `update`, which replaces the binary it runs from.
fn run_copy(
    sandbox: &Sandbox,
    binary: &Path,
    args: &[&str],
    env: &[(&str, &OsStr)],
) -> std::process::Output {
    let child = spawn_retrying_busy(|| {
        sandbox
            .command_for(binary)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    });
    let child = child.expect("apvm must be spawnable");
    child.wait_with_output().expect("apvm must finish")
}

#[test]
fn a_token_that_cannot_be_sent_is_an_error_naming_its_source() {
    let token = OsStr::new("ghp_SECRET\r");
    let sandbox = Sandbox::new();
    let copy = sandbox.installed_copy();
    for (variable, source) in [
        ("GITHUB_TOKEN", "GITHUB_TOKEN env"),
        ("GH_TOKEN", "GH_TOKEN env"),
    ] {
        let env = [(variable, token)];
        // Not read by a command that needs no GitHub client.
        assert_exit(&sandbox.run_with_env(&["cache", "info"], &env), 0);
        assert_token_refused(&sandbox.run_with_env(&["list"], &env), source, false);
        assert_token_refused(
            &sandbox.run_with_env(&["info", "imagify"], &env),
            source,
            false,
        );
        // Refused before any request, and never run from the build output.
        for (args, with_json) in [(&["update"][..], false), (&["update", "--json"], true)] {
            assert_token_refused(&run_copy(&sandbox, &copy, args, &env), source, with_json);
        }
        assert_token_refused(
            &sandbox.run_with_env(&["list", "--json"], &env),
            source,
            true,
        );
    }

    // A value that is not UTF-8 is not skipped either.
    let latin1 = OsStr::from_bytes(b"ghp_SECRET\xe9");
    let out = sandbox.run_with_env(&["list"], &[("GITHUB_TOKEN", latin1)]);
    assert_exit(&out, 1);
    assert_eq!(
        stderr(&out),
        "Error: Configuration error: the GitHub token (source: GITHUB_TOKEN env) cannot be used: \
         it contains a non-ASCII character\n"
    );
    assert_eq!(stdout(&out), "");

    // From the config file (edited by hand: `config set` refuses it), which
    // wins over a good variable.
    let file = sandbox.config_file();
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("~/.apvm");
    std::fs::write(&file, r#"{"github_token": "ghp_SECRET\r\n"}"#).expect("config.json");
    let good = [("GITHUB_TOKEN", OsStr::new("ghp_good"))];
    let source = "config file";
    assert_token_refused(&sandbox.run_with_env(&["list"], &good), source, false);
    assert_token_refused(
        &sandbox.run_with_env(&["list", "--json"], &good),
        source,
        true,
    );

    // `config` still works, to look at it and to repair it.
    let shown = sandbox.run(&["config", "get", "token"]);
    assert_exit(&shown, 0);
    assert_eq!(stdout(&shown), "ghp_***\n");
    assert_exit(&sandbox.run(&["config", "unset", "token"]), 0);
    assert_exit(&sandbox.run(&["list"]), 0);
}

#[test]
fn an_empty_token_in_the_config_file_does_not_count_for_a_private_build() {
    let sandbox = Sandbox::new();
    let file = sandbox.config_file();
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("~/.apvm");
    std::fs::write(&file, r#"{"github_token": ""}"#).expect("config.json");
    // Refused before any network or git work.
    let out = sandbox.run(&["build", "backwpup", "branch:develop", "out"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("is private and requires a GitHub token"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn every_command_that_loads_the_config_file_refuses_a_bad_one_without_its_values() {
    let sandbox = Sandbox::new();
    let file = sandbox.config_file();
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("~/.apvm");
    std::fs::write(&file, r#"{"cache_enabled": "ghp_SECRET"}"#).expect("config.json");
    for args in [
        &["build", "imagify", "develop", "--json"][..],
        &["info", "imagify", "--json"],
        &["cache", "info", "--json"],
    ] {
        let out = sandbox.run(args);
        assert_exit(&out, 1);
        let message = json(&out)["error"]["message"].to_string();
        assert!(message.contains("config file"), "{args:?}: {message}");
        let shown = stdout(&out).to_lowercase();
        assert!(!shown.contains("ghp_secret"), "{args:?}: {shown}");
    }
}

#[test]
fn json_as_a_value_after_two_dashes_is_stored_as_text() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["config", "set", "token", "--", "--json"]);
    assert_exit(&out, 0);
    let stored = std::fs::read_to_string(sandbox.config_file()).expect("config.json");
    let stored: serde_json::Value = serde_json::from_str(&stored).expect("JSON");
    assert_eq!(stored["github_token"], "--json");
}

#[test]
fn a_closed_stream_does_not_change_the_exit_status_with_json() {
    // Text mode ends with 141 there (see the closed stdout test below).
    let sandbox = Sandbox::new();
    for (args, exit) in [
        (&["list", "--json"][..], 0),
        (&["info", "no-such-plugin", "--json"], 1),
    ] {
        let (reader, writer) = std::io::pipe().expect("create pipe");
        drop(reader);
        let out = sandbox
            .command_for(Path::new(common::APVM))
            .args(args)
            .stdout(writer)
            .stderr(std::process::Stdio::piped())
            .output()
            .expect("run apvm");
        assert_exit(&out, exit);
        let out = run_with_closed_stderr(&sandbox, args, &[]);
        assert_exit(&out, exit);
        assert_eq!(json(&out)["schema"], 1, "{args:?}");
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// list / info
// ─────────────────────────────────────────────────────────────────────────────

/// Plugin names printed by `apvm list`, in output order.
fn listed_plugins(sandbox: &Sandbox) -> Vec<String> {
    let out = sandbox.run(&["list"]);
    assert_exit(&out, 0);
    stdout(&out)
        .lines()
        .filter(|l| l.ends_with("(public)") || l.ends_with("(private)"))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect()
}

#[test]
fn list_prints_every_registered_plugin_sorted_with_visibility() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["list"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.starts_with("Available plugins:"), "{text}");
    // BackWPup Pro is the one private repository (needs a token).
    assert!(
        text.contains("backwpup       wp-media/backwpup-pro (private)"),
        "{text}"
    );
    assert!(text.contains("wp-media/imagify-plugin (public)"), "{text}");
    assert!(text.contains("wp-media/wp-rocket (public)"), "{text}");

    let names = listed_plugins(&sandbox);
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "plugins must be listed alphabetically");
    assert_eq!(names, ["backwpup", "imagify", "wp-rocket"]);
}

#[test]
fn info_succeeds_for_every_listed_plugin() {
    let sandbox = Sandbox::new();
    for name in listed_plugins(&sandbox) {
        let out = sandbox.run(&["info", &name]);
        assert_exit(&out, 0);
        let text = stdout(&out);
        assert!(text.starts_with(&format!("Plugin: {name}\n")), "{text}");
        for section in [
            "  Repository:  https://github.com/",
            "Version:",
            "Requirement:",
        ] {
            assert!(text.contains(section), "`info {name}` lacks {section:?}");
        }
    }
}

#[test]
fn info_backwpup_shows_privacy_variants_and_defaults() {
    let out = Sandbox::new().run(&["info", "backwpup"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("Private:     yes (requires GITHUB_TOKEN)"));
    assert!(text.contains("Requirement: Required (must be provided via --ver)"));
    assert!(text.contains("Default:     9.99.99"), "{text}");
    for variant in ["free", "pro-de", "pro-en"] {
        assert!(
            text.lines()
                .any(|l| l.trim_start().starts_with(&format!("{variant} "))),
            "variant {variant} missing:\n{text}"
        );
    }
}

#[test]
fn info_single_variant_plugin_reports_no_variants() {
    let out = Sandbox::new().run(&["info", "wp-rocket"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("Private:     no"));
    assert!(text.contains("Variants:      none (single output)"));
    assert!(text.contains("Tool dependencies:"));
}

#[test]
fn info_backwpup_shows_slugs_markers_and_family() {
    // Plan §3.1: free → backwpup; pro-de and pro-en → backwpup-pro, told
    // apart by the license-server URL in License.php.
    let out = Sandbox::new().run(&["info", "backwpup"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(
            "  Private:     yes (requires GITHUB_TOKEN)\n  Slugs:       backwpup, backwpup-pro\n"
        ),
        "{text}"
    );
    let license = "inc/Pro/License/License.php";
    let variants = format!(
        "Variants:\n\
         \x20 free         Free           BackWPup Free version\n\
         \x20              Slug:    backwpup\n\
         \x20 pro-de       Pro (German)   BackWPup Pro German version\n\
         \x20              Slug:    backwpup-pro\n\
         \x20              Marker:  {license} contains \"https://backwpup.de/\"\n\
         \x20 pro-en       Pro (English)  BackWPup Pro English version\n\
         \x20              Slug:    backwpup-pro\n\
         \x20              Marker:  {license} contains \"https://backwpup.com/\"\n\
         \x20 Default:     free, pro-en\n\
         \n\
         Family:\n\
         \x20 Conflicts:   yes (when several are active, only one runs per request)\n\
         \x20 Shared data: yes (each one's uninstall removes data the others use)\n\
         \n\
         Tool dependencies:\n"
    );
    assert!(text.contains(&variants), "{text}");
}

#[test]
fn info_single_output_plugins_show_their_slug_and_no_family() {
    for (name, slug) in [("wp-rocket", "wp-rocket"), ("imagify", "imagify")] {
        let out = Sandbox::new().run(&["info", name]);
        assert_exit(&out, 0);
        let text = stdout(&out);
        assert!(
            text.contains(&format!("  Private:     no\n  Slug:        {slug}\n")),
            "{text}"
        );
        for absent in ["Slugs:", "Marker:", "Family:"] {
            assert!(!text.contains(absent), "`info {name}` shows {absent:?}");
        }
    }
}

#[test]
fn info_unknown_plugin_fails_with_exit_1() {
    let out = Sandbox::new().run(&["info", "no-such-plugin"]);
    assert_exit(&out, 1);
    assert_eq!(stderr(&out), "Error: Project not found: no-such-plugin\n");
    assert!(stdout(&out).is_empty());
}

// ─────────────────────────────────────────────────────────────────────────────
// build — failures that must happen before any network access
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn build_shows_a_typed_project_and_version_escaped_and_cut() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["build", "ab\u{1b}[31mc", "develop", "out"]);
    assert_exit(&out, 1);
    let all = format!("{}{}", stdout(&out), stderr(&out));
    assert!(!all.contains('\u{1b}'), "{all:?}");
    assert!(all.contains(r"Project not found: ab\u{1b}[31mc"), "{all}");
    let huge = format!("1;{}", "9".repeat(5_000));
    let args = [
        "build",
        "wp-rocket",
        "develop",
        "out",
        "--ver",
        huge.as_str(),
    ];
    let out = sandbox.run(&args);
    assert_exit(&out, 1);
    let shown = format!("  Version: 1;{}…\n", "9".repeat(62));
    assert!(stdout(&out).contains(&shown), "{}", stdout(&out));
    let all = format!("{}{}", stdout(&out), stderr(&out));
    assert!(all.contains("unsupported characters"), "{all}");
    assert!(all.len() < 2_000, "{all}");
}

#[test]
fn build_shows_a_typed_ref_and_variants_escaped_and_cut() {
    let sandbox = Sandbox::new();
    let flood = "b".repeat(5_000);
    let cut = format!("{}…", "b".repeat(apvm_core::git::MAX_SHOWN_REF_CHARS));
    // Refused before any network access (`:` is not allowed in a ref, a PR
    // number must be a number); the header and the error both show it.
    for (git_ref, shown) in [
        (
            "x:dev\u{1b}[31mX".to_string(),
            r"x:dev\u{1b}[31mX".to_string(),
        ),
        (
            format!("pr:{flood}"),
            format!(
                "pr:{}…",
                "b".repeat(apvm_core::git::MAX_SHOWN_REF_CHARS - 3)
            ),
        ),
    ] {
        let out = sandbox.run(&["build", "wp-rocket", git_ref.as_str(), "out"]);
        assert_exit(&out, 1);
        let all = format!("{}{}", stdout(&out), stderr(&out));
        assert!(!all.contains('\u{1b}'), "{all:?}");
        assert!(all.len() < 3_000, "{all}");
        let header = format!("Building wp-rocket from {shown}\n");
        assert!(stdout(&out).contains(&header), "{}", stdout(&out));
    }
    let out = sandbox.run(&["build", "wp-rocket", &format!("pr:{flood}"), "out"]);
    let wanted = format!("Invalid PR number: '{cut}'");
    assert!(stderr(&out).contains(&wanted), "{}", stderr(&out));
    let variant = format!("a\u{1b}[31m{}", "z".repeat(5_000));
    let args = [
        "build",
        "backwpup",
        "x:y",
        "out",
        "--variants",
        variant.as_str(),
    ];
    let out = sandbox.run(&args);
    assert_exit(&out, 1);
    let all = format!("{}{}", stdout(&out), stderr(&out));
    assert!(!all.contains('\u{1b}'), "{all:?}");
    assert!(all.len() < 3_000, "{all}");
    let line = format!(
        "  Variants: a\\u{{1b}}[31m{}…\n",
        "z".repeat(apvm_sites::MAX_PRINTED_CHARS - 6)
    );
    assert!(stdout(&out).contains(&line), "{}", stdout(&out));
}

#[test]
fn build_unknown_plugin_fails_before_resolving_the_reference() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["build", "no-such-plugin", "develop", "out"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("Project not found: no-such-plugin"),
        "{}",
        stderr(&out)
    );
    assert!(
        !sandbox.cwd().join("out").exists(),
        "a rejected build must not create its output directory"
    );
}

#[test]
fn build_rejects_warm_cache_combined_with_no_cache() {
    let out = Sandbox::new().run(&["build", "backwpup", "develop", "--warm-cache", "--no-cache"]);
    assert_exit(&out, 2);
    assert!(
        stderr(&out).contains("cannot be used with"),
        "{}",
        stderr(&out)
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// build --repo — local repositories, up to the point a real build would start
// ─────────────────────────────────────────────────────────────────────────────

/// Run `git` with `args` in `dir`, isolated from the developer's repository
/// and git configuration ([`git_in`]), and require success.
fn git(dir: &Path, args: &[&str]) {
    let out = git_in(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
}

/// A repository at `dir` with one commit (a `README` and `sub/f`), and
/// `origin` set to `origin` when given. Not a plugin: it has none of a
/// builder's identity files, so a build that gets that far stops there.
fn scratch_repo(dir: &Path, origin: Option<&str>) {
    std::fs::create_dir_all(dir.join("sub")).expect("repo dirs");
    std::fs::write(dir.join("README"), "fixture\n").expect("README");
    std::fs::write(dir.join("sub").join("f"), "f\n").expect("sub/f");
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
    if let Some(url) = origin {
        git(dir, &["remote", "add", "origin", url]);
    }
}

/// Require that the sandbox's cache holds no build: at most the empty
/// database and lock file `apvm` creates at startup, no artifact.
fn assert_no_cached_builds(sandbox: &Sandbox) {
    let Ok(entries) = std::fs::read_dir(sandbox.cache_env_dir()) else {
        return;
    };
    for entry in entries {
        let name = entry.expect("cache entry").file_name();
        let name = name.to_string_lossy();
        assert!(
            name == ".apvm.lock" || name.starts_with("apvm.db"),
            "local builds are never cached, found {name}"
        );
    }
}

#[test]
fn build_repo_flag_rules_are_usage_errors() {
    for args in [
        &["build", "wp-rocket", "HEAD", "--repo", ".", "--warm-cache"][..],
        &["build", "wp-rocket", "HEAD", "--uncommitted"][..],
    ] {
        let out = Sandbox::new().run(args);
        assert_exit(&out, 2);
        assert!(stdout(&out).is_empty(), "{args:?}: {}", stdout(&out));
    }
}

/// Not a test of its own: what [`Shell::start`] runs.
#[test]
fn becomes_a_shell() {
    become_shell();
}

#[test]
fn what_is_typed_before_the_trust_question_of_a_resumed_job_does_not_answer_it() {
    for name in ["bash", "sh"] {
        let sandbox = Sandbox::new();
        let repo = sandbox.scratch().join("repo");
        scratch_repo(&repo, Some("https://github.com/someone/wp-rocket.git"));
        let Some(mut shell) = Shell::start(&sandbox, name, "becomes_a_shell") else {
            continue;
        };
        let build = format!(
            "$APVM build wp-rocket HEAD out --repo {} &\r",
            repo.display()
        );
        shell.types(&build, PROMPT);
        // Time to stop at the question. On a slow machine it may come to it
        // after `fg`: that passes too, but proves less.
        std::thread::sleep(Duration::from_millis(1500));
        // The `y` waits in the terminal when the job is resumed.
        shell.types("fg\ry\n", "Build it? [y/N] ");
        let told = shell.types("n\r", PROMPT);
        assert!(
            told.contains("was not approved; nothing was built"),
            "{name}: {told}"
        );
    }
}

#[test]
fn build_repo_outside_a_repository_fails_before_anything_runs() {
    let sandbox = Sandbox::new();
    let plain = sandbox.scratch().join("plain");
    std::fs::create_dir(&plain).expect("plain dir");
    let inside = git_in(&plain)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .is_ok_and(|out| out.status.success());
    if inside {
        eprintln!(
            "skipped: the temp dir {} is inside a git work tree",
            plain.display()
        );
        return;
    }
    let plain_arg = plain.to_str().expect("UTF-8 temp path");
    let out = sandbox.run(&["build", "wp-rocket", "HEAD", "out", "--repo", plain_arg]);
    assert_exit(&out, 1);
    let err = stderr(&out);
    assert!(
        err.contains("Local repository") && err.contains(plain_arg),
        "{err}"
    );
    assert!(
        !stdout(&out).contains("Building"),
        "refused before the header: {}",
        stdout(&out)
    );
    assert!(!sandbox.cwd().join("out").exists());
    assert_no_cached_builds(&sandbox);
}

#[test]
fn build_repo_untrusted_without_a_terminal_is_refused_naming_trust_fork() {
    let sandbox = Sandbox::new();
    let repo = sandbox.scratch().join("repo");
    scratch_repo(&repo, Some("https://github.com/jay23606/wp-rocket.git"));
    let repo_arg = repo.to_str().expect("UTF-8 temp path");
    // git reports the root with symlinks resolved (macOS: /var → /private/var).
    let root = repo.canonicalize().expect("root");
    let root = root.to_str().expect("UTF-8 temp path");
    let out = sandbox.run(&["build", "wp-rocket", "HEAD", "out", "--repo", repo_arg]);
    assert_exit(&out, 1);
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "Local repository '{root}' is not a repository of wp-media on github.com \
             (origin: https://github.com/jay23606/wp-rocket.git); re-run with --trust-fork \
             to build it"
        )),
        "{err}"
    );
    assert!(!err.contains("Build it? [y/N]"), "never asked blind: {err}");
    assert!(
        stdout(&out).contains(&format!("(local: {root})")),
        "{}",
        stdout(&out)
    );
    assert!(!sandbox.cwd().join("out").exists(), "nothing was built");
    assert_no_cached_builds(&sandbox);
}

#[test]
fn build_repo_with_trust_fork_builds_without_asking() {
    let sandbox = Sandbox::new();
    let repo = sandbox.scratch().join("repo");
    scratch_repo(&repo, None);
    let repo_arg = repo.to_str().expect("UTF-8 temp path");
    let root = repo.canonicalize().expect("root");
    let root = root.to_str().expect("UTF-8 temp path");
    let out = sandbox.run(&[
        "build",
        "wp-rocket",
        "HEAD",
        "out",
        "--repo",
        repo_arg,
        "--uncommitted",
        "--trust-fork",
    ]);
    // Approved: cloned and checked out, then stopped by the identity check
    // (the fixture is not WP Rocket), so no plugin toolchain is needed.
    assert_exit(&out, 1);
    let err = stderr(&out);
    assert!(err.contains("is not a wp-rocket repository"), "{err}");
    assert!(!err.contains("--trust-fork"), "{err}");
    assert!(
        stdout(&out).contains(&format!("(local: {root}, + uncommitted changes)")),
        "{}",
        stdout(&out)
    );
    assert_no_cached_builds(&sandbox);
}

/// A directory with a `git` that hangs on `clone`, for half a minute at most,
/// and is the real one for everything else.
fn git_hanging_on_clone(sandbox: &Sandbox) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = sandbox.scratch().join("bin");
    std::fs::create_dir(&bin).expect("bin");
    let script = "#!/bin/sh\n\
        case \" $* \" in *' clone '*) sleep 30; exit 1 ;; esac\n\
        PATH=/usr/bin:/bin exec git \"$@\"\n";
    let git = bin.join("git");
    std::fs::write(&git, script).expect("fake git");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    bin
}

#[test]
fn a_build_that_hangs_in_a_step_ends_and_names_the_option() {
    let sandbox = Sandbox::new();
    let repo = sandbox.scratch().join("repo");
    scratch_repo(&repo, None);
    let path = sandbox.path_after(&git_hanging_on_clone(&sandbox));
    let args = [
        "build",
        "wp-rocket",
        "HEAD",
        "--repo",
        repo.to_str().expect("UTF-8"),
        "--trust-fork",
        "--step-timeout",
        "1",
    ];

    let out = sandbox.run_with_env(&args, &[("PATH", OsStr::new(&path))]);

    assert_exit(&out, 1);
    let text = stderr(&out);
    let last = text.lines().last().unwrap_or_default();
    // On a very slow machine an earlier step may be the one that is stopped.
    assert!(
        last.starts_with("Error: The build was stopped: step '"),
        "{text}"
    );
    assert!(
        last.ends_with("did not finish within 1 s (raise it with --step-timeout <SECS>)"),
        "{text}"
    );
}

/// apvm asks `gh` for a login when it has no token: the one of this machine is
/// out of reach for every test, whatever `PATH` it sets.
#[test]
fn no_test_gets_the_gh_login_of_this_machine() {
    let sandbox = Sandbox::new();
    let first = sandbox
        .path()
        .split(':')
        .next()
        .map(Path::new)
        .unwrap()
        .join("gh");
    let status = std::process::Command::new(first).status();
    assert_eq!(status.expect("the stand-in runs").code(), Some(1));

    // A `gh` found first stands for the real one of a test's own `PATH`
    let calls = sandbox.scratch().join("calls");
    let script = format!(
        "echo \"$* $GH_HOST $GH_CONFIG_DIR ${{GH_TOKEN-none}} ${{GITHUB_TOKEN-none}}\" >>'{}'; exit 1",
        calls.display()
    );
    rocket::add_tool(&sandbox, "gh", &script);
    let path = rocket::path(&sandbox);
    let plain = sandbox.cwd().to_str().expect("UTF-8");
    let args = ["build", "wp-rocket", "HEAD", "--repo", plain];
    let out = sandbox.run_with_env(&args, &[("PATH", OsStr::new(&path))]);
    assert_exit(&out, 1);
    let calls = std::fs::read_to_string(calls).expect("gh was asked");
    assert_eq!(
        calls,
        format!("auth token {NO_GH_HOST} {NO_GH_SETTINGS} none none\n")
    );
}

#[test]
fn installs_help_says_what_limits_its_build_and_how_to_change_it() {
    let out = Sandbox::new().run(&["wp", "install", "--help"]);
    assert_exit(&out, 0);
    let help = stdout(&out);
    let words: Vec<&str> = help.split_whitespace().collect();
    let help = words.join(" ");
    for part in [
        "stopped after 1 h in all (--build-timeout), or 30 min in one step (--build-step-timeout), \
         and so is opening the `--repo` clone before it.",
        "Waiting for an identical build counts: at most a quarter of --build-timeout, or \
         --build-step-timeout if shorter (15 min by default).",
        "--build-timeout <SECS> With <PLUGIN>: stop the build",
        "Limits the build only, not the work on the sites",
        "[default: 3600]",
        "--build-step-timeout <SECS> With <PLUGIN>: stop the build",
        "[default: 1800]",
    ] {
        assert!(help.contains(part), "{help}");
    }
}

#[test]
fn build_repo_relative_subdirectory_uses_and_shows_the_repository_root() {
    let sandbox = Sandbox::new();
    let repo = sandbox.cwd().join("repo");
    scratch_repo(&repo, Some("https://github.com/wp-media/wp-rocket.git"));
    let out = sandbox.run(&["build", "wp-rocket", "HEAD", "out", "--repo", "repo/sub"]);
    // Trusted (the registry origin): no question, stopped by the identity
    // check.
    assert_exit(&out, 1);
    let root = repo.canonicalize().expect("root");
    let text = stdout(&out);
    assert!(
        text.contains("  Reference: commit ")
            && text.contains(&format!("(local: {})", root.display())),
        "{text}"
    );
    let err = stderr(&out);
    assert!(err.contains("is not a wp-rocket repository"), "{err}");
    assert!(!err.contains("--trust-fork"), "{err}");
}

// ─────────────────────────────────────────────────────────────────────────────
// cache — location precedence and read-only behavior on a missing cache
// ─────────────────────────────────────────────────────────────────────────────

/// The `Location:` reported by `apvm cache info` in `sandbox`.
fn reported_cache_location(sandbox: &Sandbox) -> String {
    let out = sandbox.run(&["cache", "info"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    text.lines()
        .find_map(|l| l.trim().strip_prefix("Location: ").map(str::to_string))
        .unwrap_or_else(|| panic!("no Location line in:\n{text}"))
}

#[test]
fn cache_info_on_a_missing_cache_reports_empty_and_creates_nothing() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["cache", "info"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("Cache is empty — nothing has been cached yet."),
        "{}",
        stdout(&out)
    );
    assert!(
        !sandbox.cache_env_dir().exists(),
        "inspecting a missing cache must not create it"
    );
}

#[test]
fn cache_dir_precedence_env_over_config_over_default() {
    // Documented order: APVM_CACHE_DIR > config `cache-dir` > ~/.apvm/cache.
    let plain = Sandbox::without_cache_env();
    let default = plain.home().join(".apvm").join("cache");
    assert_eq!(
        reported_cache_location(&plain),
        default.display().to_string()
    );

    let configured = plain.scratch().join("from-config");
    let set = plain.run(&["config", "set", "cache-dir", configured.to_str().unwrap()]);
    assert_exit(&set, 0);
    assert_eq!(
        reported_cache_location(&plain),
        configured.display().to_string()
    );

    let env_dir = plain.scratch().join("from-env");
    let out = plain
        .command_for(std::path::Path::new(common::APVM))
        .args(["cache", "info"])
        .env("APVM_CACHE_DIR", &env_dir)
        .output()
        .expect("run apvm");
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains(&format!("Location: {}", env_dir.display())),
        "APVM_CACHE_DIR must win over the config file:\n{}",
        stdout(&out)
    );
}

#[test]
fn cache_rejects_invalid_flags_even_without_a_cache() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["cache", "clean", "--older-than", "bogus"]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("'bogus'"), "{}", stderr(&out));
    assert!(!sandbox.cache_env_dir().exists());
}

// ─────────────────────────────────────────────────────────────────────────────
// Diagnostics
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn rust_log_diagnostics_go_to_stderr_without_escape_codes() {
    // stdout carries only the command's output, so `RUST_LOG=debug apvm list
    // | grep …` keeps working; the logs go to stderr, plain when piped (even
    // without NO_COLOR).
    let sandbox = Sandbox::new().without_env("NO_COLOR");
    let plain = sandbox.run(&["list"]);
    assert_exit(&plain, 0);

    let logged = sandbox
        .command_for(std::path::Path::new(common::APVM))
        .arg("list")
        .env("RUST_LOG", "debug")
        .output()
        .expect("run apvm");
    assert_exit(&logged, 0);
    assert_eq!(stdout(&logged), stdout(&plain), "logs leaked into stdout");
    let logs = stderr(&logged);
    assert!(
        logs.contains("DEBUG"),
        "expected debug logs on stderr:\n{logs}"
    );
    assert!(
        !logs.contains('\x1b'),
        "escape codes in piped logs:\n{logs:?}"
    );
}

#[test]
fn a_closed_stdout_ends_the_command_quietly_with_the_sigpipe_status() {
    // `apvm list | head -0`: the reader is gone before apvm writes. std's
    // `println!` panics on the broken pipe; apvm must not print a panic
    // message, and must report the cut-off like a process killed by SIGPIPE
    // (128 + 13), so `set -o pipefail` scripts still notice it.
    let sandbox = Sandbox::new();
    let (reader, writer) = std::io::pipe().expect("create pipe");
    drop(reader);
    let out = sandbox
        .command_for(std::path::Path::new(common::APVM))
        .arg("list")
        .stdout(writer)
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("run apvm");
    assert_eq!(out.status.code(), Some(141), "{}", stderr(&out));
    assert_eq!(stderr(&out), "", "no panic message");
}

/// Run the test's `apvm` with `args` in `sandbox`, its stderr a pipe whose
/// reader is already gone (stdout still captured); `env` adds variables.
fn run_with_closed_stderr(
    sandbox: &Sandbox,
    args: &[&str],
    env: &[(&str, &str)],
) -> std::process::Output {
    let (reader, writer) = std::io::pipe().expect("create pipe");
    drop(reader);
    sandbox
        .command_for(std::path::Path::new(common::APVM))
        .args(args)
        .envs(env.iter().copied())
        .stdout(std::process::Stdio::piped())
        .stderr(writer)
        .output()
        .expect("run apvm")
}

#[test]
fn a_failing_command_keeps_its_exit_code_when_stderr_is_closed() {
    // The `Error:` line cannot be printed, but the command did fail: that
    // must stay exit 1, not become the broken-pipe status.
    let out = run_with_closed_stderr(&Sandbox::new(), &["info", "no-such-plugin"], &[]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn rust_log_to_a_closed_stderr_never_stops_the_command() {
    // Log writes that fail are dropped; the command's own stdout output is
    // complete and it succeeds.
    let sandbox = Sandbox::new();
    let expected = stdout(&sandbox.run(&["list"]));
    let out = run_with_closed_stderr(&sandbox, &["list"], &[("RUST_LOG", "debug")]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), expected);
}

#[test]
fn status_output_to_a_closed_stderr_ends_quietly_with_the_sigpipe_status() {
    // `skill install` reports on stderr; with the reader gone it stops at
    // its first status line, like a process killed by SIGPIPE.
    let out = run_with_closed_stderr(&Sandbox::new(), &["skill", "install"], &[]);
    assert_eq!(out.status.code(), Some(141));
}

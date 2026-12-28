//! End-to-end tests of `apvm config` through the real binary: the on-disk
//! file lifecycle, value sanitization, and token masking.
//!
//! Each test runs inside a hermetic [`common::Sandbox`] whose fake `$HOME`
//! holds the config file, so the developer's real config is never touched.
#![cfg(unix)]

mod common;

use std::fs::{self, OpenOptions, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use common::{Sandbox, assert_exit, stderr, stdout};

/// A syntactically valid classic PAT used to check masking. Its last four
/// characters (`WXYZ`) are the only part that may ever be displayed.
const TOKEN: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ";

#[test]
fn path_reports_the_file_under_home_and_whether_it_exists() {
    let sandbox = Sandbox::new();
    let file = sandbox.config_file();

    let out = sandbox.run(&["config", "path"]);
    assert_exit(&out, 0);
    assert_eq!(
        stdout(&out),
        format!(
            "{}\n  (not created yet — will be created on first 'config set')\n",
            file.display()
        )
    );

    assert_exit(&sandbox.run(&["config", "set", "cache", "true"]), 0);
    let out = sandbox.run(&["config", "path"]);
    assert_eq!(stdout(&out), format!("{}\n  (exists)\n", file.display()));
}

#[test]
fn show_on_a_fresh_install_lists_every_key_as_default() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["config"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    let default_cache = sandbox.home().join(".apvm").join("cache");
    for (key, value) in [
        ("token", "(not set)".to_string()),
        ("cache-dir", default_cache.display().to_string()),
        ("cache", "true".to_string()),
        ("container", "false".to_string()),
        ("container-engine", "(not set)".to_string()),
    ] {
        // Compared token-wise: the column padding is presentation only.
        assert!(
            text.lines().any(|l| {
                let words: Vec<&str> = l.split_whitespace().collect();
                words.first() == Some(&key) && l.contains(&format!("{value} (default)"))
            }),
            "`{key}` should show `{value} (default)`:\n{text}"
        );
    }
    assert!(text.contains(&format!("Config file: {}", sandbox.config_file().display())));
    assert!(
        !sandbox.config_file().exists(),
        "showing the config must not create the file"
    );
}

#[test]
fn set_get_round_trip_normalizes_booleans() {
    let sandbox = Sandbox::new();
    for (input, stored) in [("off", "false"), ("YES", "true"), (" 0 ", "false")] {
        let out = sandbox.run(&["config", "set", "cache", input]);
        assert_exit(&out, 0);
        assert_eq!(stdout(&out), format!("Set 'cache' = {stored}\n"));

        let out = sandbox.run(&["config", "get", "cache"]);
        assert_exit(&out, 0);
        assert_eq!(stdout(&out), format!("{stored}\n"));
    }
}

#[test]
fn the_container_settings_are_set_shown_and_unset() {
    let sandbox = Sandbox::new();
    let told = |args: &[&str]| {
        let out = sandbox.run(&[&["config"], args].concat());
        assert_exit(&out, 0);
        stdout(&out)
    };
    assert_eq!(told(&["get", "container"]), "false (default)\n");
    assert_eq!(told(&["get", "container-engine"]), "(not set) (default)\n");
    assert_eq!(
        told(&["set", "container", "ON"]),
        "Set 'container' = true\n"
    );
    let set = told(&["set", "container-engine", " Podman "]);
    assert_eq!(set, "Set 'container-engine' = podman\n");
    let file = fs::read_to_string(sandbox.config_file()).unwrap();
    let file: serde_json::Value = serde_json::from_str(&file).unwrap();
    let expected = serde_json::json!({"container": true, "container_engine": "podman"});
    assert_eq!(file, expected);
    let all = told(&[]);
    for row in [
        "  container        true (from config file)\n",
        "  container-engine podman (from config file)\n",
    ] {
        assert!(all.contains(row), "{all}");
    }
    // Another key's change keeps them
    told(&["set", "cache", "false"]);
    assert_eq!(told(&["get", "container"]), "true\n");
    assert_eq!(
        told(&["unset", "container"]),
        "Unset 'container' (reverted to default: false)\n"
    );
    assert_eq!(
        told(&["unset", "container-engine"]),
        "Unset 'container-engine' (reverted to default: (not set))\n"
    );

    for (key, value, error) in [
        ("container", "docker", "Invalid boolean 'docker'"),
        (
            "container-engine",
            "orbstack",
            "Container engine must be 'docker' or 'podman'",
        ),
    ] {
        let out = sandbox.run(&["config", "set", key, value]);
        assert_exit(&out, 1);
        let message = format!("Error: Configuration error: {error}");
        assert!(stderr(&out).starts_with(&message), "{}", stderr(&out));
    }
}

#[test]
fn token_is_masked_in_every_output_and_stored_verbatim() {
    let sandbox = Sandbox::new();
    let masked = "ghp_***...WXYZ";

    let outputs = [
        sandbox.run(&["config", "set", "token", &format!("  {TOKEN}\n")]),
        sandbox.run(&["config", "get", "token"]),
        sandbox.run(&["config"]),
    ];
    for out in &outputs {
        assert_exit(out, 0);
        let all = format!("{}{}", stdout(out), stderr(out));
        assert!(all.contains(masked), "token not masked as {masked}:\n{all}");
        // The secret part must never reach the terminal (or logs/CI output).
        assert!(!all.contains("ABCDEFGH"), "token leaked:\n{all}");
    }
    assert!(
        stderr(&outputs[0]).is_empty(),
        "a known prefix must not warn"
    );

    // Whitespace is trimmed; the file holds the real token for API use.
    let file = std::fs::read_to_string(sandbox.config_file()).unwrap();
    assert!(file.contains(&format!("\"{TOKEN}\"")), "{file}");
}

#[test]
fn token_with_unknown_prefix_warns_but_is_stored() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["config", "set", "token", "custom-token-1234567890"]);
    assert_exit(&out, 0);
    assert!(
        stderr(&out).starts_with("Warning: Token doesn't start with a known GitHub prefix"),
        "{}",
        stderr(&out)
    );
    assert_eq!(stdout(&out), "Set 'token' = ***...7890\n");
}

#[test]
fn token_that_cannot_be_sent_is_refused_and_not_stored() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["config", "set", "token", "ghp_SECRETé"]);
    assert_exit(&out, 1);
    assert_eq!(
        stderr(&out),
        "Error: Configuration error: Token cannot be used: it contains a non-ASCII character.\n"
    );
    assert_eq!(stdout(&out), "");
    assert!(!sandbox.config_file().exists());
}

#[test]
fn invalid_input_fails_with_exit_1_and_writes_nothing() {
    let sandbox = Sandbox::new();
    for (args, message) in [
        (
            &["config", "set", "cache", "maybe"][..],
            "Error: Configuration error: Invalid boolean 'maybe'. Use 'true' or 'false'.",
        ),
        (
            &["config", "set", "token", "   "][..],
            "Error: Configuration error: Token cannot be empty.",
        ),
        (
            &["config", "set", "cache-dir", ""][..],
            "Error: Configuration error: Path cannot be empty.",
        ),
        (
            &["config", "set", "nope", "x"][..],
            "Error: Configuration error: Unknown config key 'nope'. Valid keys: token, cache-dir, cache, container, container-engine",
        ),
        (
            &["config", "get", "nope"][..],
            "Error: Configuration error: Unknown config key 'nope'",
        ),
        (
            &["config", "unset", "nope"][..],
            "Error: Configuration error: Unknown config key 'nope'",
        ),
    ] {
        let out = sandbox.run(args);
        assert_exit(&out, 1);
        assert!(
            stderr(&out).starts_with(message),
            "`apvm {args:?}` stderr:\n{}",
            stderr(&out)
        );
    }
    assert!(
        !sandbox.config_file().exists(),
        "a rejected value must never create the config file"
    );
}

#[test]
fn cache_dir_is_stored_as_an_absolute_path() {
    let sandbox = Sandbox::new();

    // `~` expands to the (fake) home directory.
    let out = sandbox.run(&["config", "set", "cache-dir", "~/apvm-cache"]);
    assert_exit(&out, 0);
    let expected = sandbox.home().join("apvm-cache");
    assert_eq!(
        stdout(&out),
        format!("Set 'cache-dir' = {}\n", expected.display())
    );

    // A relative path resolves against the working directory.
    let out = sandbox.run(&["config", "set", "cache-dir", "rel/../cache"]);
    assert_exit(&out, 0);
    let out = sandbox.run(&["config", "get", "cache-dir"]);
    let stored = std::path::PathBuf::from(stdout(&out).trim_end());
    assert!(stored.is_absolute(), "{}", stored.display());
    assert!(
        stored.ends_with("cache"),
        "`..` not resolved: {}",
        stored.display()
    );
    assert!(!stored.to_string_lossy().contains(".."));
}

#[test]
fn unset_reverts_and_removes_the_file_with_the_last_key() {
    let sandbox = Sandbox::new();
    assert_exit(&sandbox.run(&["config", "set", "cache", "false"]), 0);
    assert_exit(&sandbox.run(&["config", "set", "token", TOKEN]), 0);

    let out = sandbox.run(&["config", "unset", "cache"]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "Unset 'cache' (reverted to default: true)\n");
    assert!(sandbox.config_file().exists(), "token is still set");

    let out = sandbox.run(&["config", "unset", "token"]);
    assert_exit(&out, 0);
    assert_eq!(
        stdout(&out),
        "Unset 'token' (config file removed, using defaults)\n"
    );
    assert!(
        !sandbox.config_file().exists(),
        "an empty config must be deleted, not written as `{{}}`"
    );

    // Idempotent: unsetting again is a successful no-op.
    let out = sandbox.run(&["config", "unset", "token"]);
    assert_exit(&out, 0);
    assert_eq!(
        stdout(&out),
        "'token' is already unset (using default: (not set))\n"
    );
}

/// Make the sandbox's config file a symlink to `<home>/dotfiles/apvm.json`,
/// which holds only [`TOKEN`]. Returns that target.
fn link_config(sandbox: &Sandbox) -> PathBuf {
    let target = sandbox.home().join("dotfiles").join("apvm.json");
    for file in [&target, &sandbox.config_file()] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
    }
    fs::write(&target, format!(r#"{{"github_token": "{TOKEN}"}}"#)).unwrap();
    symlink(&target, sandbox.config_file()).unwrap();
    target
}

/// Set the permission bits of `path`.
fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// `config unset token` in text and in JSON, and the end of the output when
/// the file is kept.
const UNSET_TOKEN: [(&[&str], &str); 2] = [
    (
        &["config", "unset", "token"],
        "Unset 'token' (reverted to default: (not set))\n",
    ),
    (
        &["config", "unset", "token", "--json"],
        "  \"was_set\": true,\n  \"config_file_removed\": false\n}\n",
    ),
];

#[test]
fn unset_of_the_last_key_empties_the_target_of_a_symlinked_config() {
    // Its directory being read-only changes how the file is written.
    for directory_mode in [0o755, 0o555] {
        for (args, end) in UNSET_TOKEN {
            let sandbox = Sandbox::new();
            let target = link_config(&sandbox);
            chmod(target.parent().unwrap(), directory_mode);
            let out = sandbox.run(args);
            chmod(target.parent().unwrap(), 0o755);

            assert_exit(&out, 0);
            assert!(stdout(&out).ends_with(end), "{}", stdout(&out));
            assert_eq!(stderr(&out), "");
            assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
            assert_eq!(fs::read_link(sandbox.config_file()).unwrap(), target);
        }
    }
}

#[test]
fn unset_fails_when_the_target_of_a_symlinked_config_keeps_the_token() {
    for (args, _) in UNSET_TOKEN {
        let sandbox = Sandbox::new();
        let target = link_config(&sandbox);
        chmod(&target, 0o444);
        chmod(target.parent().unwrap(), 0o555);
        // Root may write it all the same.
        let writable = OpenOptions::new().write(true).open(&target).is_ok();
        let out = sandbox.run(args);
        chmod(target.parent().unwrap(), 0o755);

        let kept = fs::read_to_string(&target).unwrap().contains(TOKEN);
        assert_eq!(kept, !writable);
        assert_exit(&out, i32::from(kept));
        if kept {
            let error = stderr(&out);
            assert!(error.contains("Failed to write config file"), "{error}");
            let json = args.contains(&"--json");
            assert_eq!(stdout(&out).contains(r#""config_failed""#), json);
        }
        assert!(sandbox.config_file().is_symlink());
    }
}

#[test]
fn corrupt_config_file_is_reported_not_overwritten() {
    let sandbox = Sandbox::new();
    let file = sandbox.config_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{ not json").unwrap();

    for args in [
        &["config"][..],
        &["config", "get", "cache"][..],
        &["config", "set", "cache", "true"][..],
        &["list"][..],
    ] {
        let out = sandbox.run(args);
        assert_exit(&out, 1);
        assert!(
            stderr(&out).starts_with("Error: "),
            "`apvm {args:?}`: {}",
            stderr(&out)
        );
    }
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "{ not json",
        "a config that cannot be parsed must be left for the user to fix"
    );
}

#[test]
fn show_aligns_values_in_one_column() {
    // Regression: the key column's `{:<16}` padding was ignored, so values
    // started wherever each key name ended.
    let sandbox = Sandbox::new();
    assert_exit(&sandbox.run(&["config", "set", "cache", "false"]), 0);
    let out = sandbox.run(&["config"]);
    assert_exit(&out, 0);
    let text = stdout(&out);

    let rows: Vec<&str> = text
        .lines()
        .filter(|l| l.ends_with("(default)") || l.ends_with("(from config file)"))
        .collect();
    assert_eq!(rows.len(), 5, "{text}");
    for row in &rows {
        // "  " indent + 16-wide key column (the longest key) + 1 space: every
        // value starts at byte 19 (0-based).
        assert_eq!(&row[..2], "  ", "{row:?}");
        assert_eq!(&row[18..19], " ", "key column not padded: {row:?}");
        assert_ne!(row.as_bytes()[19], b' ', "value not at byte 19: {row:?}");
    }
    assert!(
        text.contains("  cache            false (from config file)\n"),
        "{text}"
    );
    assert!(
        text.contains("  token            (not set) (default)\n"),
        "{text}"
    );
}

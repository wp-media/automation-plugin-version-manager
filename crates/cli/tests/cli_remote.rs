//! End-to-end tests of the commands that connect (`apvm server test`,
//! `apvm site test`, and the test `server add` / `site add` run first,
//! plan P4.3; `apvm wp list`, P5.2) through the real binary, hermetically (plan §12): the
//! inventory points `defaults.ssh.binary` at `fake-ssh`, which runs the
//! remote command on this machine with `PATH` set to a lab directory holding
//! links to the real `sh`, `id`, `stat`, … plus `fake-sudo` as `sudo` and
//! `fake-wp` as `wp` (`tests/support/fake-remote/`); `apvm wp activate |
//! deactivate` (P7.2), `apvm wp uninstall | reset | delete` (P7.3) and
//! `apvm wp install --zip` (P8.3, through the real staging scripts)
//! change fake-wp's `plugins` state file under the real site lock script. Every ssh failure class
//! comes from fake-ssh's `fail` directive (OpenSSH's own messages).
//!
//! The site is a lab directory owned by the user running the tests, under
//! `/tmp` (its links are root's, so the probe's walk trusts them).
//! Multiplexing is off (`--no-multiplex` in the defaults), so nothing is
//! written outside the sandbox and the lab. Unix only, like the sandbox.
#![cfg(unix)]

mod common;
#[path = "common/lab.rs"]
mod lab;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use apvm_storage::{ArtifactStore, ReleaseMetadata, SourceArtifact};
use common::terminal::Terminal;
use common::{Sandbox, assert_exit, stderr, stdout};
use lab::{Lab, id, json, set_mode};

// ── server test ──────────────────────────────────────────────────────────

#[test]
fn server_test_shows_the_login_user_its_groups_and_tools() {
    let Some(lab) = Lab::new() else { return };
    let out = lab.run(&["server", "test", "lab"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with("Server 'lab' (deploy@lab.test)\n  ✓ connected\n"),
        "{text}"
    );
    let user = format!("  login     {} ({}), group ", id("-un"), id("-u"));
    assert!(text.contains(&user), "{text}");
    assert!(
        text.contains(&format!("  sudo      {}/sudo\n", lab.path("bin").display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("  wp        {}/wp\n", lab.path("bin").display())),
        "{text}"
    );
    assert!(text.contains("  runuser   not found\n"), "{text}");
    assert_eq!(stderr(&out), "");

    let out = lab.run(&["server", "test", "lab", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["ok"], true);
    let server = &doc["servers"][0];
    assert_eq!(server["destination"], "deploy@lab.test");
    assert_eq!(server["login"]["user"]["name"], id("-un"));
    assert_eq!(server["error"], serde_json::Value::Null);
}

#[test]
fn every_ssh_failure_class_has_its_code_and_remedy() {
    let Some(lab) = Lab::new() else { return };
    let classes = [
        ("auth", "ssh_auth_failed", "--user or --key"),
        (
            "host-key-unknown",
            "ssh_host_key_unknown",
            "--trust-new-host-key",
        ),
        (
            "host-key-changed",
            "ssh_host_key_changed",
            "ssh-keygen -R 'lab.test'",
        ),
        ("refused", "ssh_unreachable", "--host, --port or --jump"),
        ("dns", "ssh_unreachable", "--host, --port or --jump"),
        ("timeout", "ssh_timeout", "--connect-timeout <SECS>"),
    ];
    let mut servers = String::new();
    for (class, _, _) in classes {
        lab.ssh_config(class, &format!("#fake-ssh: fail {class}\n"));
        servers.push_str(&format!(
            r#", {{"id": "{class}", "host": "lab.test", "ssh": {{"ssh_config_file": "{}"}}}}"#,
            lab.text(class)
        ));
    }
    lab.inventory(&servers);
    let mut args = vec!["server", "test"];
    args.extend(classes.iter().map(|(class, _, _)| *class));
    args.push("--json");
    let out = lab.run(&args);
    assert_exit(&out, 1);
    assert_eq!(
        stderr(&out),
        "Error: 6 of 6 servers failed the test\n",
        "the report is the document"
    );
    let doc = json(&out);
    assert_eq!(doc["ok"], false);
    for (index, (class, code, remedy)) in classes.iter().enumerate() {
        let error = &doc["servers"][index]["error"];
        assert_eq!(error["code"], *code, "{class}");
        let remedies = error["remedies"].to_string();
        assert!(remedies.contains(remedy), "{class}: {remedies}");
    }

    // Text: the code, ssh's message and the remedy, then the summary.
    let out = lab.run(&["server", "test", "host-key-changed"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains(
            "  ✗ ssh_host_key_changed: the server's host key has changed: Host key for lab.test \
             has changed and you have requested strict checking.\n"
        ),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "ssh-keygen -R 'lab.test' -f {}",
            lab.text("known_hosts")
        )),
        "{text}"
    );
    assert_eq!(
        stderr(&out),
        "Error: server 'host-key-changed' failed its test (ssh_host_key_changed)\n"
    );
}

#[test]
fn a_new_host_key_is_trusted_only_with_the_flag_and_then_recorded() {
    let Some(lab) = Lab::new() else { return };
    lab.ssh_config("ssh_config", "#fake-ssh: host-key new\n");
    let out = lab.run(&["server", "test", "lab"]);
    assert_exit(&out, 1);
    assert!(
        stdout(&out).contains("  ✗ ssh_host_key_unknown: "),
        "{}",
        stdout(&out)
    );
    assert!(!lab.path("known_hosts").exists(), "nothing recorded");

    let out = lab.run(&["server", "test", "lab", "--trust-new-host-key"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(&format!(
            "  host key  trusted the new key of lab.test and recorded it in {}\n",
            lab.text("known_hosts")
        )),
        "{text}"
    );
    let known = fs::read_to_string(lab.path("known_hosts")).expect("recorded");
    assert!(known.starts_with("lab.test ssh-ed25519 "), "{known}");

    let out = lab.run(&["site", "test", "lab", "--trust-new-host-key", "--json"]);
    assert_exit(&out, 0);
    assert_eq!(
        json(&out)["sites"][0]["host_keys"]["recorded"][0],
        "lab.test"
    );
}

/// The `add` commands of a server and of a site `new` that record a new host
/// key, with `--json`.
fn adds_trusting_a_key(lab: &Lab) -> [Vec<String>; 2] {
    let root = lab.text("site");
    [
        &["server", "add", "new", "--host", "lab.test"][..],
        &["site", "add", "new", "--server", "lab", "--path", &root],
    ]
    .map(|command| {
        let flags = ["--trust-new-host-key", "--json"];
        let args = command.iter().chain(&flags);
        args.map(ToString::to_string).collect()
    })
}

/// Require that `out` failed with `code` in one `error` document that says
/// that ssh recorded the lab's key, which it did; its notice kinds.
#[track_caller]
fn assert_key_told(lab: &Lab, out: &std::process::Output, code: &str) -> Vec<String> {
    assert_exit(out, 1);
    let doc = json(out);
    assert_eq!(doc["error"]["code"], code, "{doc}");
    assert_eq!(doc.get("added"), None, "{doc}");
    let known = lab.text("known_hosts");
    assert!(fs::read_to_string(&known).is_ok_and(|text| text.starts_with("lab.test ")));
    let notices = doc["notices"].as_array().expect("notices");
    let told: Vec<&serde_json::Value> = notices
        .iter()
        .filter(|note| note["kind"] == "host_key_trusted")
        .collect();
    let message = format!("trusted the new key of lab.test and recorded it in {known}");
    assert_eq!(
        told,
        [&serde_json::json!({"kind": "host_key_trusted", "message": message})]
    );
    let kinds = notices.iter().filter_map(|note| note["kind"].as_str());
    kinds.map(ToString::to_string).collect()
}

#[test]
fn a_recorded_host_key_is_told_when_the_save_after_a_passed_test_is_refused() {
    let Some(lab) = Lab::new() else { return };
    lab.ssh_config("ssh_config", "#fake-ssh: host-key new\n");
    // An ssh during which another process adds a server and a site `new`.
    let taken = r#", {"id": "new", "host": "theirs.test"}"#;
    let sites = [lab.site_json("lab", "site"), lab.site_json("new", "theirs")].join(", ");
    lab.write_inventory(taken, &sites);
    fs::write(lab.path("taken.json"), lab.inventory_text()).expect("their inventory");
    let ssh = lab.path("overtaken-ssh");
    let script = format!(
        "#!/bin/sh\ncp '{}' '{}'\nexec '{}' \"$@\"\n",
        lab.text("taken.json"),
        lab.sandbox.inventory_file().display(),
        lab::fake("fake-ssh").display()
    );
    fs::write(&ssh, script).expect("script");
    set_mode(&ssh, 0o700);

    for args in adds_trusting_a_key(&lab) {
        lab.inventory("");
        let fake = lab::fake("fake-ssh").display().to_string();
        let ours = lab
            .inventory_text()
            .replace(&fake, &lab.text("overtaken-ssh"));
        fs::write(lab.sandbox.inventory_file(), ours).expect("our inventory");
        fs::remove_file(lab.path("known_hosts")).ok();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = lab.run(&args);
        let kinds = assert_key_told(&lab, &out, "invalid_input");
        assert_eq!(kinds, ["host_key_trusted", "hint"], "{args:?}");
        // The document has no report, so stderr tells the key too.
        assert!(
            stderr(&out).contains("trusted the new key of lab.test"),
            "{}",
            stderr(&out)
        );
        assert!(
            lab.inventory_text().contains("theirs"),
            "their edit is kept"
        );
    }
}

#[test]
fn a_recorded_host_key_is_told_when_the_question_after_a_failed_test_fails() {
    let Some(lab) = Lab::new() else { return };
    lab.ssh_config(
        "ssh_config",
        "#fake-ssh: host-key new\n#fake-ssh: fail refused\n",
    );
    lab.sandbox.installed_copy();
    let before = lab.inventory_text();
    for args in adds_trusting_a_key(&lab) {
        fs::remove_file(lab.path("known_hosts")).ok();
        // The question is shown, but the answer cannot be read: not text.
        let terminal = Terminal::with(b"\xff\n");
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_on(&lab, &terminal, &args, true);
        let kinds = assert_key_told(&lab, &out, "confirmation_required");
        assert_eq!(kinds, ["host_key_trusted"], "{args:?}");
        assert_eq!(lab.inventory_text(), before, "nothing written");
    }
}

// ── server add ───────────────────────────────────────────────────────────

#[test]
fn server_add_tests_first_and_without_a_terminal_saves_only_a_passing_server() {
    let Some(lab) = Lab::new() else { return };
    let out = lab.run(&["server", "add", "second", "--host", "lab.test"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).starts_with("Server 'second' (deploy@lab.test)\n  ✓ connected\n"),
        "{}",
        stdout(&out)
    );
    assert!(stdout(&out).ends_with("\nAdded server 'second'.\n"));
    assert!(lab.inventory_text().contains(r#""id": "second""#));

    lab.ssh_config("refusing", "#fake-ssh: fail refused\n");
    let before = lab.inventory_text();
    let config = lab.text("refusing");
    let out = lab.run(&[
        "server",
        "add",
        "third",
        "--host",
        "lab.test",
        "--ssh-config",
        &config,
    ]);
    assert_exit(&out, 1);
    assert!(
        stdout(&out).contains("  ✗ ssh_unreachable: "),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("pass --host, --port or --jump"),
        "{}",
        stdout(&out)
    );
    assert_eq!(
        stderr(&out),
        "Error: server 'third' was not added: its test failed (ssh_unreachable), and stdin is \
         not a terminal to ask whether to save it anyway\n  fix the problem and add it again, \
         or pass --no-test to save it without testing\n"
    );
    assert_eq!(lab.inventory_text(), before, "nothing written");

    let out = lab.run(&[
        "server",
        "add",
        "third",
        "--host",
        "lab.test",
        "--ssh-config",
        &config,
        "--no-test",
    ]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "Added server 'third'.\n");
}

// ── site test ────────────────────────────────────────────────────────────

#[test]
fn site_test_probes_the_site_end_to_end() {
    let Some(lab) = Lab::new() else { return };
    let out = lab.run(&["site", "test", "lab"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with("Site 'lab' on server 'lab' (deploy@lab.test)\n  ✓ ready\n"),
        "{text}"
    );
    let plugins = format!("{}/wp-content/plugins", lab.text("site"));
    assert!(
        text.contains(&format!("  plugins dir     {plugins} (")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "  runs as         the login user (uid {})\n",
            id("-u")
        )),
        "{text}"
    );
    assert!(text.contains("  WP-CLI          2.12.0 ("), "{text}");
    assert!(
        text.contains("  WordPress       7.1.3, PHP 8.4.26, single site\n"),
        "{text}"
    );
    assert!(
        text.contains("  site URL        http://lab.test\n"),
        "{text}"
    );
    assert!(
        text.contains("  writable        plugins dir yes, upgrade dir "),
        "{text}"
    );

    let out = lab.run(&["site", "test", "--all-sites", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["warnings"], serde_json::json!([]));
    let probe = &doc["sites"][0]["probe"];
    assert_eq!(probe["plugins_dir"]["path"], plugins);
    assert_eq!(probe["identity"]["switch"], "login");
    assert_eq!(
        probe["identity"]["uid"],
        id("-u").parse::<u64>().expect("uid")
    );
    assert_eq!(probe["wp_cli"]["version"], "2.12.0");
    assert_eq!(probe["wordpress"]["multisite"], false);
    assert_eq!(probe["capabilities"]["plugins_dir_writable"], true);
    // The probe ran WP-CLI in apvm's hermetic shape.
    let log = fs::read_to_string(lab.path("site/.fake-wp/log")).expect("fake-wp log");
    assert!(log.contains("arg: cli\narg: version\n"), "{log}");
    assert!(
        log.contains("env: WP_CLI_CONFIG_PATH=/dev/null WP_CLI_REQUIRE=unset"),
        "{log}"
    );
}

#[test]
fn site_test_reports_probe_failures_with_their_remedies() {
    let Some(lab) = Lab::new() else { return };
    // `nowp`: a directory without WordPress; `sudo`: run as another user,
    // whom fake-sudo refuses (no rule for them).
    fs::create_dir(lab.path("empty")).expect("empty dir");
    let sites = [
        lab.site_json("lab", "site"),
        lab.site_json("nowp", "empty"),
        r#"{"id": "sudo", "server": "lab", "path": "SITE", "run_as": "daemon"}"#
            .replace("SITE", &lab.text("site")),
    ]
    .join(", ");
    lab.write_inventory("", &sites);
    fs::write(lab.path("bin/sudo-policy"), "").expect("no rules");

    let out = lab.run(&["site", "test", "--all-sites", "-j", "2"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(text.contains("Site 'lab' on server 'lab'"), "{text}");
    assert!(text.contains("  ✗ not_wordpress: "), "{text}");
    assert!(
        text.contains("check the site's WordPress root: apvm site edit nowp --path <WP_ROOT>"),
        "{text}"
    );
    assert!(text.contains("  ✗ sudo_password_required: "), "{text}");
    assert!(text.contains("NOPASSWD"), "{text}");
    assert!(text.contains("visudo"), "{text}");
    assert!(
        text.ends_with("\n1 of 3 sites ready; 2 failed.\n"),
        "{text}"
    );
    // `lab` and `sudo` are one install: a warning, both still probed.
    let err = stderr(&out);
    assert!(
        err.contains("sites 'lab', 'sudo' are the same WordPress install"),
        "{err}"
    );
    assert!(
        err.ends_with("Error: 2 of 3 sites failed the test\n"),
        "{err}"
    );

    let out = lab.run(&["site", "test", "sudo", "--json"]);
    assert_exit(&out, 1);
    let error = &json(&out)["sites"][0]["error"];
    assert_eq!(error["code"], "sudo_password_required");
    assert!(
        error["message"]
            .as_str()
            .expect("message")
            .contains("NOPASSWD"),
        "{error}"
    );
}

#[test]
fn site_test_shows_the_wordpress_user_picked_configured_none_or_missing() {
    let Some(lab) = Lab::new() else { return };
    // `site`: admin (#1) and ops (#7) may act on plugins; `nouser`: nobody.
    fs::write(lab.path("site/.fake-wp/users"), "1 admin 1\n7 ops 1\n").expect("users");
    lab.wordpress("nouser");
    fs::write(lab.path("nouser/.fake-wp/users"), "1 editor 0\n").expect("users");
    let with = |id: &str, root: &str, wp_user: &str| {
        lab.site_json(id, root).replace(
            " \"command_timeout_secs\"",
            &format!(" \"wp_user\": {wp_user}, \"command_timeout_secs\""),
        )
    };
    let sites = [
        lab.site_json("picked", "site"),
        with("configured", "site", r#""ops""#),
        with("off", "site", "false"),
        lab.site_json("missing", "nouser"),
        with("ghost", "site", r#""ghost""#),
    ]
    .join(", ");
    lab.write_inventory("", &sites);

    let out = lab.run(&["site", "test", "--all-sites"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    for shown in [
        "  WordPress user  admin (#1, picked)\n",
        "  WordPress user  ops (#7, wp_user)\n",
        "  WordPress user  none (wp_user: false)\n",
        "  WordPress user  none\n",
        "  warn  no WordPress user may act on plugins",
        "    name a WordPress administrator (a super admin on multisite): apvm site edit missing \
         --wp-user <LOGIN|EMAIL|ID>\n",
        "  ✗ wp_user_invalid: the site's wp_user 'ghost' is not a WordPress user of the site",
        "    or let apvm pick one on every run: apvm site edit ghost --unset wp-user\n",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(
        text.ends_with("\n4 of 5 sites ready; 1 failed.\n"),
        "a missing user is a warning: {text}"
    );
    // The configured user ran step W as `--user=ops`; the others without.
    let log = fs::read_to_string(lab.path("site/.fake-wp/log")).expect("fake-wp log");
    assert!(log.contains("user: ops\n"), "{log}");
    assert!(log.contains("user: none\n"), "{log}");

    let out = lab.run(&[
        "site",
        "test",
        "picked",
        "configured",
        "off",
        "missing",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let users: Vec<&serde_json::Value> = doc["sites"]
        .as_array()
        .expect("sites")
        .iter()
        .map(|site| &site["probe"]["wp_user"])
        .collect();
    assert_eq!(
        users,
        [
            &serde_json::json!({"id": 1, "login": "admin", "source": "picked"}),
            &serde_json::json!({"id": 7, "login": "ops", "source": "configured"}),
            &serde_json::Value::Null,
            &serde_json::Value::Null,
        ]
    );
    // Only `missing` warns (the lab may add a code-less checksum warning).
    let missing: Vec<bool> = doc["sites"]
        .as_array()
        .expect("sites")
        .iter()
        .map(|site| {
            site["probe"]["warnings"]
                .as_array()
                .expect("warnings")
                .iter()
                .any(|warning| warning["code"] == "wp_user_missing")
        })
        .collect();
    assert_eq!(missing, [false, false, false, true]);
    let out = lab.run(&["site", "test", "ghost", "--json"]);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["sites"][0]["error"]["code"], "wp_user_invalid");
}

#[test]
fn site_test_refuses_unknown_targets_before_connecting() {
    let Some(lab) = Lab::new() else { return };
    lab.ssh_config("ssh_config", "#fake-ssh: fail refused\n");
    let out = lab.run(&["site", "test", "nope", "--json"]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["error"]["code"], "invalid_input");
    assert_eq!(doc["error"]["problems"][0]["location"], "<ID>");
    let out = lab.run(&["site", "test"]);
    assert_exit(&out, 2);
    let out = lab.run(&["site", "test", "lab", "-j", "0"]);
    assert_exit(&out, 2);
}

// ── site add ─────────────────────────────────────────────────────────────

#[test]
fn site_add_probes_first_and_saves_a_ready_site() {
    let Some(lab) = Lab::new() else { return };
    lab.wordpress("second");
    let root = lab.text("second");
    let out = lab.run(&["site", "add", "second", "--server", "lab", "--path", &root]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with("Site 'second' on server 'lab' (deploy@lab.test)\n  ✓ ready\n"),
        "{text}"
    );
    assert!(text.ends_with("\nAdded site 'second'.\n"), "{text}");
    assert!(lab.inventory_text().contains(r#""id": "second""#));
}

#[test]
fn site_add_without_a_terminal_saves_nothing_when_the_probe_fails() {
    let Some(lab) = Lab::new() else { return };
    fs::create_dir(lab.path("empty")).expect("empty dir");
    let before = lab.inventory_text();
    let root = lab.text("empty");
    let out = lab.run(&["site", "add", "nowp", "--server", "lab", "--path", &root]);
    assert_exit(&out, 1);
    assert!(
        stdout(&out).contains("  ✗ not_wordpress: "),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("check the site's WordPress root: pass --path <WP_ROOT>"),
        "{}",
        stdout(&out)
    );
    assert!(
        stderr(&out).starts_with(
            "Error: site 'nowp' was not added: its test failed (not_wordpress), and stdin is not \
             a terminal"
        ),
        "{}",
        stderr(&out)
    );
    assert_eq!(lab.inventory_text(), before, "nothing written");

    // Refused input never connects: fake-ssh would fail every call here.
    lab.ssh_config("ssh_config", "#fake-ssh: fail refused\n");
    let out = lab.run(&[
        "site", "add", "x", "--server", "lab", "--path", &root, "--group", "nope",
    ]);
    assert_exit(&out, 1);
    assert_eq!(
        stderr(&out),
        "Error: group 'nope' does not exist\n  'apvm group list' shows the groups\n"
    );
    assert_eq!(stdout(&out), "", "no report: nothing was probed");

    let out = lab.run(&[
        "site",
        "add",
        "nowp",
        "--server",
        "lab",
        "--path",
        &root,
        "--no-test",
    ]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "Added site 'nowp'.\n");
}

// ── shared connections ───────────────────────────────────────────────────

#[test]
fn shared_connections_live_in_the_apvm_homes_ssh_mux_directory() {
    let Some(lab) = Lab::new() else { return };
    // Multiplexing on, with a home short enough for socket paths (a
    // macOS temporary directory is not: apvm would fall back to /tmp).
    let text = lab
        .inventory_text()
        .replace(r#""multiplex": false"#, r#""multiplex": true"#);
    fs::write(lab.sandbox.inventory_file(), text).expect("inventory");
    let home = tempfile::Builder::new()
        .prefix("apvmh")
        .tempdir_in("/tmp")
        .expect("short home");
    fs::create_dir(home.path().join(".apvm")).expect(".apvm");
    fs::copy(
        lab.sandbox.inventory_file(),
        home.path().join(".apvm/inventory.json"),
    )
    .expect("inventory in the short home");
    let out = lab.sandbox.run_with_env(
        &["server", "test", "lab"],
        &[("HOME", home.path().as_os_str())],
    );
    assert_exit(&out, 0);
    let mux = home.path().join(".apvm/ssh-mux");
    let mode = fs::metadata(&mux).expect("created").permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "private control directory");
}

// ── wp list ──────────────────────────────────────────────────────────────

#[test]
fn wp_list_shows_every_site_with_variants_and_an_unreachable_one_fails_alone() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let out = lab.run(&["wp", "list", "--all-sites"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    let table = [
        "SITE     PLUGIN              STATUS    VERSION  NAME",
        "de       akismet             inactive  5.7.2    Akismet",
        "de       backwpup            active    5.7.6    BackWPup (free)",
        "de       backwpup-pro        inactive  5.7.6    BackWPup Pro (pro-de)",
        r"de       mu                  must-use  —        MU \u{1b}[31m",
        "de       advanced-cache.php  dropin    —",
        "en       akismet             inactive  5.7.2    Akismet",
    ];
    assert!(text.starts_with(&(table.join("\n") + "\n")), "{text}");
    assert!(
        text.contains("en       backwpup-pro        inactive  5.7.6    BackWPup Pro (pro-en)\n"),
        "{text}"
    );
    assert!(
        text.contains("unknown  backwpup-pro        inactive  5.7.6    BackWPup Pro (pro-?)\n"),
        "{text}"
    );
    assert!(
        text.contains("✗ down: ssh_unreachable: ")
            && text.contains("  diagnose: apvm site test down\n"),
        "{text}"
    );
    let logs = lab.run_logs();
    assert_eq!(logs.len(), 1, "one run log");
    let log = logs[0].display().to_string();
    assert!(log.ends_with("-list.log"), "{log}");
    assert!(
        text.ends_with(&format!("3 of 4 sites listed; 1 failed. Log: {log}\n")),
        "{text}"
    );
    // stderr is not a terminal: progress is one line per site event.
    let progress = stderr(&out);
    assert!(
        progress.starts_with("de: started\nde: probing\n"),
        "{progress}"
    );
    assert!(
        progress.contains("down: ssh_unreachable; trying again in 1 s (attempt 2 of 3)\n"),
        "{progress}"
    );
    assert!(progress.contains("de: checking variants\n"), "{progress}");
    // The pro without a license file is unknown, and says why (audit F2:
    // a marker check that cannot tell is a warning, never "absent").
    let warning =
        "warn  unknown: cannot read the variant markers of 'backwpup-pro' (exit 2: grep: ";
    let (before, after) = progress.split_once(warning).expect("the warning");
    // Warnings follow the whole run; sites finish in any order.
    for done in [
        "de: ✓ done\n",
        "en: ✓ done\n",
        "unknown: ✓ done\n",
        "down: ✗ failed (ssh_unreachable)\n",
    ] {
        assert_eq!(before.matches(done).count(), 1, "{done:?} in {progress}");
    }
    assert!(
        !after.contains("✓ done") && !after.contains("✗ failed"),
        "{progress}"
    );
    assert!(
        after.ends_with(
            "/backwpup-pro/inc/Pro/License/License.php: No such file or directory); its variant \
             is unknown\nError: 1 of 4 sites could not be listed\n"
        ),
        "{progress}"
    );
    // The log has each site's steps and commands, and the retries.
    let written = fs::read_to_string(&logs[0]).expect("log");
    assert!(written.contains("wp plugin list"), "{written}");
    assert!(written.contains("variant markers"), "{written}");
    assert_eq!(
        written.matches("down: ssh_unreachable; attempt ").count(),
        2,
        "{written}"
    );
    let mode = fs::metadata(&logs[0]).expect("log").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn wp_list_json_reports_each_site_and_filters_plugins() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let out = lab.run(&[
        "wp",
        "list",
        "-s",
        "de,en",
        "--project",
        "backwpup",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["warnings"], serde_json::json!([]));
    assert!(doc["log"].as_str().expect("log").ends_with("-list.log"));
    let de = &doc["sites"][0];
    assert_eq!(
        (
            de["site"].as_str(),
            de["ok"].as_bool(),
            de["attempts"].as_u64()
        ),
        (Some("de"), Some(true), Some(1))
    );
    assert_eq!(
        de["plugins"],
        serde_json::json!([
            {"name": "backwpup", "status": "active", "version": "5.7.6",
             "file": "backwpup/backwpup.php", "title": "BackWPup", "variant": "free",
             "variant_known": true},
            {"name": "backwpup-pro", "status": "inactive", "version": "5.7.6",
             "file": "backwpup-pro/backwpup.php", "title": "BackWPup Pro", "variant": "pro-de",
             "variant_known": true}
        ])
    );
    assert_eq!(doc["sites"][1]["plugins"][1]["variant"], "pro-en");
    assert_eq!(de["unnamed"], 0);

    // A failed site is in the document, which is the whole stdout.
    let out = lab.run(&[
        "wp",
        "list",
        "-s",
        "unknown,down",
        "--status",
        "must-use",
        "--json",
    ]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["ok"], false);
    assert_eq!(
        doc["sites"][0]["plugins"],
        serde_json::json!([{"name": "mu", "status": "must-use", "version": null,
            "file": "mu.php", "title": "MU \u{1b}[31m", "variant": null,
            "variant_known": null}])
    );
    let down = &doc["sites"][1];
    assert_eq!(down["error"]["code"], "ssh_unreachable");
    assert_eq!(down["attempts"], 3);
    assert!(down.get("plugins").is_none());
    assert!(
        stderr(&out).ends_with("\nError: 1 of 2 sites could not be listed\n"),
        "{}",
        stderr(&out)
    );

    // Slugs and a status; a site with nothing left says so.
    let out = lab.run(&["wp", "list", "-s", "de", "akismet", "backwpup-pro"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("de    akismet       inactive  5.7.2    Akismet\n"),
        "{text}"
    );
    assert!(text.contains("de    backwpup-pro  inactive"), "{text}");
    assert!(!text.contains("backwpup  "), "{text}");
    let out = lab.run(&["wp", "list", "-s", "de", "--status", "active-network"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("de    —       —       —        no matching plugins\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn wp_list_never_blocks_on_or_guesses_from_an_irregular_or_unreadable_marker() {
    let Some(lab) = Lab::new() else { return };
    // `fifo`: a FIFO at the marker path, which a plain grep would wait on
    // until the site's timeout (audit F1); `locked`: a license no one may
    // read (audit F3). Non-blocking is proven by the FIFO's warning, not by
    // a wall clock: "not a regular file" comes only from the check's guard,
    // before grep opens the path; a check that blocked would instead end in
    // the site's command timeout (60 s), with another outcome than this one.
    let license = |root: &str| {
        lab.path(&format!(
            "{root}/wp-content/plugins/backwpup-pro/inc/Pro/License/License.php"
        ))
    };
    for root in ["fifo", "locked"] {
        lab.wordpress(root);
        lab.plugins(root, None);
    }
    let made = std::process::Command::new("mkfifo")
        .arg(license("fifo"))
        .status()
        .expect("mkfifo runs");
    assert!(made.success());
    fs::write(license("locked"), "<?php $u = 'https://backwpup.de/';\n").expect("license");
    set_mode(&license("locked"), 0o000);
    // root reads it all the same: that part is then not checked.
    let locked = fs::read(license("locked")).is_err();
    let sites = [
        lab.site_json("fifo", "fifo"),
        lab.site_json("locked", "locked"),
    ]
    .join(", ");
    lab.write_inventory("", &sites);
    let out = lab.run(&["wp", "list", "-s", "fifo,locked", "backwpup-pro", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let site = |index: usize| &doc["sites"][index];
    assert_eq!(site(0)["plugins"][0]["variant"], "pro-?", "{doc}");
    assert_eq!(site(0)["plugins"][0]["variant_known"], false, "{doc}");
    assert_eq!(
        site(0)["warnings"],
        serde_json::json!([
            "cannot read the variant markers of 'backwpup-pro' (exit 2: not a regular file); its \
             variant is unknown"
        ])
    );
    if locked {
        assert_eq!(site(1)["plugins"][0]["variant"], "pro-?", "{doc}");
        let warning = site(1)["warnings"][0].as_str().expect("a warning");
        assert!(
            warning
                .starts_with("cannot read the variant markers of 'backwpup-pro' (exit 2: grep: ")
                && warning.ends_with("License.php: Permission denied); its variant is unknown"),
            "{warning}"
        );
    }
    set_mode(&license("locked"), 0o600);
}

#[test]
fn wp_list_refuses_bad_input_before_connecting() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let refusals: [(&[&str], i32, &str); 6] = [
        (&["wp", "list"], 2, "required arguments were not provided"),
        (
            &["wp", "list", "-s", "de", "x", "--project", "backwpup"],
            2,
            "cannot be used with",
        ),
        (
            &["wp", "list", "-s", "de", "-j", "0"],
            2,
            "must be a whole number from 1 to 32",
        ),
        (
            &["wp", "list", "-s", "de", "My Plugin"],
            1,
            "<SLUG>: 'My Plugin' ",
        ),
        (
            &["wp", "list", "-s", "de", "--project", "nope"],
            1,
            "--project: unknown apvm project 'nope' (known: ",
        ),
        (&["wp", "list", "-s", "ghost"], 1, "--site: "),
    ];
    for (args, code, message) in refusals {
        let out = lab.run(args);
        assert_exit(&out, code);
        assert!(stderr(&out).contains(message), "{args:?}: {}", stderr(&out));
        assert_eq!(stdout(&out), "", "{args:?}");
    }
    let out = lab.run(&["wp", "list", "-s", "ghost", "--json"]);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
    assert!(lab.run_logs().is_empty(), "nothing ran, nothing logged");
    let log = fs::read_to_string(lab.path("de/.fake-wp/log")).unwrap_or_default();
    assert_eq!(log, "", "no site was reached");
}

// ── wp status, is-installed, is-active ───────────────────────────────────

#[test]
fn wp_status_exits_0_when_met_1_when_not_and_3_when_it_cannot_tell() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    // All met: 0, the plan's table with a CHECK column, and the tally.
    let out = lab.run(&[
        "wp", "status", "-s", "de,en", "backwpup", "--expect", "active",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with(
            "SITE  PLUGIN    STATE   VERSION  VARIANT  CHECK\n\
             de    backwpup  active  5.7.6    free     ✓\n\
             en    backwpup  active  5.7.6    free     ✓\n\
             2 met, 0 not met, 0 undetermined. Log: "
        ),
        "{text}"
    );
    assert!(text.ends_with("-status.log\n"), "{text}");
    // Not met: 1, and why.
    let args = [
        "wp",
        "status",
        "-s",
        "de,en",
        "backwpup-pro",
        "--expect",
        "inactive",
        "--variant",
        "pro-en",
        "--version",
        "5.7.6",
    ];
    let out = lab.run(&args);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains(
            "de    backwpup-pro  inactive  5.7.6    pro-de   ✗ expected variant 'pro-en', found \
             'pro-de'\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("en    backwpup-pro  inactive  5.7.6    pro-en   ✓\n"),
        "{text}"
    );
    assert!(
        stderr(&out).ends_with("Error: 1 of 2 checks not met\n"),
        "{}",
        stderr(&out)
    );
    // An unknown variant cannot be checked: 3, never "not met".
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "unknown",
        "backwpup-pro",
        "--variant",
        "pro-en",
    ]);
    assert_exit(&out, 3);
    assert!(
        stdout(&out).contains("pro-?    ? the variant is unknown ('pro-?')\n"),
        "{}",
        stdout(&out)
    );
    // An unreachable site: 3, shown as "?" and diagnosed; with a row not
    // met elsewhere: 1.
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "de,down,en",
        "akismet",
        "--expect",
        "inactive",
    ]);
    assert_exit(&out, 3);
    let text = stdout(&out);
    assert!(
        text.contains("down  akismet  ?         ?        ?        ? ssh_unreachable\n"),
        "{text}"
    );
    assert!(text.contains("  diagnose: apvm site test down\n"), "{text}");
    assert!(text.contains("2 met, 0 not met, 1 undetermined."), "{text}");
    assert!(
        stderr(&out).ends_with("Error: 1 of 3 checks could not be made\n"),
        "{}",
        stderr(&out)
    );
    let out = lab.run(&[
        "wp", "status", "-s", "de,down", "akismet", "--expect", "active",
    ]);
    assert_exit(&out, 1);
    // A plain query: absent plugins are rows too, no CHECK column.
    let out = lab.run(&["wp", "status", "-s", "de", "akismet", "nope"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).starts_with(
            "SITE  PLUGIN   STATE     VERSION  VARIANT\n\
             de    akismet  inactive  5.7.2    —\n\
             de    nope     absent    —        —\n\
             1 site read. Log: "
        ),
        "{}",
        stdout(&out)
    );
}

#[test]
fn wp_status_json_has_every_row_and_the_verdict() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let args = [
        "wp",
        "status",
        "-s",
        "de,en",
        "--project",
        "backwpup",
        "--expect",
        "installed",
        "--json",
    ];
    let out = lab.run(&args);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(
        (doc["schema"].as_u64(), doc["verdict"].as_str()),
        (Some(1), Some("met"))
    );
    assert_eq!(doc["ok"], true);
    let rows = doc["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 4, "{doc}");
    assert_eq!(
        rows[1],
        serde_json::json!({"site": "de", "plugin": "backwpup-pro", "status": "inactive",
            "version": "5.7.6", "variant": "pro-de", "variant_known": true,
            "file": "backwpup-pro/backwpup.php", "check": "met", "code": null, "message": null})
    );
    assert!(doc["log"].as_str().expect("log").ends_with("-status.log"));
    // Not met and a failed site: the document is the whole stdout.
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "en",
        "nope",
        "--expect",
        "installed",
        "--json",
    ]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["verdict"], "not_met");
    assert_eq!(
        (
            doc["rows"][0]["status"].as_str(),
            doc["rows"][0]["code"].as_str()
        ),
        (Some("absent"), Some("expectation_not_met"))
    );
}

#[test]
fn wp_is_active_and_is_installed_answer_by_exit_code_and_quiet_prints_nothing() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let quiet: [(&[&str], i32); 6] = [
        (&["wp", "is-active", "-s", "de", "backwpup", "--quiet"], 0),
        (&["wp", "is-active", "-s", "de", "akismet", "--quiet"], 1),
        (&["wp", "is-active", "-s", "de", "nope", "--quiet"], 1),
        (
            &[
                "wp",
                "is-active",
                "-s",
                "de",
                "backwpup",
                "--network",
                "--quiet",
            ],
            1,
        ),
        (
            &[
                "wp",
                "is-installed",
                "-s",
                "de,en",
                "akismet",
                "backwpup-pro",
                "--quiet",
            ],
            0,
        ),
        (
            &["wp", "is-installed", "-s", "down", "akismet", "--quiet"],
            3,
        ),
    ];
    for (args, code) in quiet {
        let out = lab.run(args);
        assert_exit(&out, code);
        assert_eq!(
            (stdout(&out).as_str(), stderr(&out).as_str()),
            ("", ""),
            "{args:?}"
        );
    }
    // Without --quiet: the report, and the summary on stderr.
    let out = lab.run(&["wp", "is-installed", "-s", "de", "nope"]);
    assert_exit(&out, 1);
    assert!(
        stdout(&out).contains(
            "de    nope    absent  —        —        ✗ expected installed, found 'absent'\n"
        ),
        "{}",
        stdout(&out)
    );
    assert!(stderr(&out).ends_with("Error: 1 of 1 check not met\n"));
    let out = lab.run(&["wp", "is-active", "-s", "de,en", "backwpup", "--json"]);
    assert_exit(&out, 0);
    assert_eq!(json(&out)["verdict"], "met");
    // Each command logs under its own name.
    let names: Vec<String> = lab
        .run_logs()
        .iter()
        .filter_map(|log| Some(log.file_name()?.to_str()?.split_once('-')?.1.to_string()))
        .collect();
    assert!(
        names.iter().any(|n| n.ends_with("-is-active.log")),
        "{names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with("-is-installed.log")),
        "{names:?}"
    );
}

#[test]
fn wp_reads_without_a_run_log_say_so_in_the_document_and_quiet_prints_nothing() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let logs = lab.sandbox.home().join(".apvm/logs");
    fs::create_dir_all(logs.parent().expect("parent")).expect(".apvm");
    fs::write(&logs, "a file, not a directory").expect("blocked");
    for args in [
        &["wp", "list", "-s", "de", "--json"][..],
        &["wp", "is-active", "-s", "de", "backwpup", "--json"],
    ] {
        let out = lab.run(args);
        assert_exit(&out, 0);
        let doc = json(&out);
        assert_eq!(doc["log"], serde_json::Value::Null, "{args:?}");
        assert_eq!(doc["notices"][0]["kind"], "run_log_unavailable", "{doc}");
        let message = doc["notices"][0]["message"].as_str().expect("a message");
        assert_eq!(stderr(&out).matches(message).count(), 1, "{args:?}");
    }
    let out = lab.run(&["wp", "is-active", "-s", "de", "backwpup", "--quiet"]);
    assert_exit(&out, 0);
    assert_eq!((stdout(&out), stderr(&out)), (String::new(), String::new()));
}

#[test]
fn json_reports_hold_where_to_look_for_an_unreachable_site() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    let hint = serde_json::json!([{"kind": "hint", "message": "diagnose: apvm site test down"}]);
    for (command, sites, exit) in [
        (&["wp", "list"][..], "de,down", 1),
        (&["wp", "status", "akismet"], "de,down", 3),
        (&["wp", "activate", "akismet"], "down", 1),
        (&["wp", "activate", "akismet", "--dry-run"], "down", 1),
        (&["wp", "run"], "de,down", 1),
    ] {
        let tail: &[&str] = match command {
            ["wp", "run"] => &["--", "plugin", "list"],
            _ => &[],
        };
        let targets = ["-s", sites];
        let text = lab.run(&[command, &targets, tail].concat());
        assert_exit(&text, exit);
        assert!(
            stdout(&text).contains("  diagnose: apvm site test down\n"),
            "{command:?}: {}",
            stdout(&text)
        );
        let out = lab.run(&[command, &targets, &["--json"], tail].concat());
        assert_exit(&out, exit);
        assert_eq!(json(&out)["notices"], hint, "{command:?}");
        assert!(!stderr(&out).contains("diagnose"), "{}", stderr(&out));
    }
}

#[test]
fn json_failures_hold_the_remedies_of_a_broken_inventory() {
    let Some(lab) = Lab::new() else { return };
    fs::write(lab.sandbox.inventory_file(), "{ broken").expect("written");
    for (args, exit) in [
        (&["site", "list", "--json"][..], 1),
        (&["wp", "list", "-s", "de", "--json"], 1),
        (&["wp", "status", "-s", "de", "x", "--json"], 2),
        (&["wp", "activate", "-s", "de", "x", "--json"], 1),
        (
            &["wp", "run", "-s", "de", "--json", "--", "plugin", "list"],
            255,
        ),
    ] {
        let out = lab.run(args);
        assert_exit(&out, exit);
        let doc = json(&out);
        assert_eq!(doc["error"]["code"], "inventory_invalid", "{args:?}");
        let [hint] = &doc["notices"].as_array().expect("notices")[..] else {
            panic!("one hint: {doc}");
        };
        assert_eq!(hint["kind"], "hint");
        let message = hint["message"].as_str().expect("a message");
        assert!(message.contains("APVM_INVENTORY"), "{message}");
        assert!(
            stderr(&out).ends_with(&format!("\n  {message}\n")),
            "{args:?}: {}",
            stderr(&out)
        );
    }
}

#[test]
fn wp_reads_warn_about_the_selection_on_stderr_with_and_without_json() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    assert_exit(&lab.run(&["group", "add", "none"]), 0);
    let warning = "group 'none' has no sites";
    for args in [
        &["wp", "list", "-s", "de", "-g", "none"][..],
        &["wp", "is-active", "-s", "de", "-g", "none", "backwpup"],
        &["site", "test", "de", "-g", "none"],
    ] {
        let text = lab.run(args);
        assert_exit(&text, 0);
        assert_eq!(stderr(&text).matches(warning).count(), 1, "{args:?}");
        let out = lab.run(&[args, &["--json"]].concat());
        assert_exit(&out, 0);
        assert_eq!(stderr(&out).matches(warning).count(), 1, "{args:?}");
        let doc = json(&out);
        assert_eq!(doc["warnings"], serde_json::json!([warning]), "{doc}");
        assert!(doc.get("notices").is_none(), "{doc}");
    }
}

#[test]
fn wp_status_refuses_bad_input_before_connecting() {
    let Some(lab) = Lab::new() else { return };
    lab.variant_sites();
    // Every refusal before a connection exits 2: 1 only ever means "not
    // met" (plan §5.5).
    let refusals: [(&[&str], i32, &str); 9] = [
        (
            &["wp", "status", "-s", "de"],
            2,
            "required arguments were not provided",
        ),
        (
            &["wp", "is-active", "-s", "de", "x", "--quiet", "--json"],
            2,
            "cannot be used with",
        ),
        (
            &["wp", "status", "-s", "de", "x", "--variant", "pro-xx"],
            2,
            "--variant: unknown variant 'pro-xx' (known: ",
        ),
        (
            &[
                "wp",
                "status",
                "-s",
                "de",
                "x",
                "--expect",
                "absent",
                "--version",
                "1",
            ],
            2,
            "--expect: an absent plugin has no version or variant to expect",
        ),
        (
            &["wp", "status", "-s", "de", "--project", "nope"],
            2,
            "--project: unknown apvm project 'nope' (known: ",
        ),
        (
            &["wp", "is-installed", "-s", "ghost", "x", "--quiet"],
            2,
            "--site: ",
        ),
        (&["wp", "is-active", "-g", "nogroup", "x"], 2, "--group: "),
        (
            &["wp", "status", "-s", "de", "My Plugin"],
            2,
            "<SLUG>: 'My Plugin' ",
        ),
        (
            &["wp", "status", "-s", "de", "--all", "--exclude", "y z"],
            2,
            "--exclude: 'y z' ",
        ),
    ];
    for (args, code, message) in refusals {
        let out = lab.run(args);
        assert_exit(&out, code);
        assert!(stderr(&out).contains(message), "{args:?}: {}", stderr(&out));
        if args.contains(&"--json") {
            assert_eq!(json(&out)["error"]["code"], "invalid_input", "{args:?}");
        } else {
            assert_eq!(stdout(&out), "", "{args:?}");
        }
    }
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "de",
        "x",
        "--variant",
        "pro-xx",
        "--json",
    ]);
    assert_exit(&out, 2);
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
    assert!(lab.run_logs().is_empty(), "nothing ran, nothing logged");
}

#[test]
fn wp_status_queries_refuse_a_missing_or_broken_inventory_with_exit_2() {
    // No lab, no inventory: refused before any connection.
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["wp", "is-active", "-s", "typo", "x", "--quiet"]);
    assert_exit(&out, 2);
    assert!(stderr(&out).contains("typo"), "{}", stderr(&out));
    assert_eq!(stdout(&out), "");
    // An inventory that cannot be read: refused too, as JSON with --json.
    let inventory = sandbox.inventory_file();
    fs::create_dir_all(inventory.parent().expect("parent")).expect("dir");
    fs::write(&inventory, "{ not json").expect("write");
    let out = sandbox.run(&["wp", "status", "-s", "shop", "x", "--json"]);
    assert_exit(&out, 2);
    let doc: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("JSON");
    assert!(doc["error"]["code"].is_string(), "{doc}");
    let out = sandbox.run(&["wp", "is-installed", "-s", "shop", "x"]);
    assert_exit(&out, 2);
}

// ── wp activate, deactivate ──────────────────────────────────────────────

#[test]
fn wp_activate_switches_a_sibling_off_only_once_confirmed() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("backwpup active\nbackwpup-pro inactive\n");
    let before = lab.wp_plugins();
    // No terminal and no -y: the switch needs a confirmation; refused
    // after the plan is shown, nothing changed.
    let out = lab.run(&["wp", "activate", "-s", "lab", "backwpup-pro"]);
    assert_exit(&out, 1);
    let plan = stdout(&out);
    assert!(
        plan.contains("switch off backwpup → activate → boot check"),
        "{plan}"
    );
    assert!(stderr(&out).contains("-y"), "{}", stderr(&out));
    assert_eq!(lab.wp_plugins(), before);
    // A dry run says why applying would ask, and changes nothing.
    let out = lab.run(&["wp", "activate", "-s", "lab", "backwpup-pro", "--dry-run"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).ends_with(
            "Dry run: nothing changed (applying asks: switches an active sibling off).\n"
        ),
        "{}",
        stdout(&out)
    );
    assert_eq!(lab.wp_plugins(), before);
    // With -y: the sibling is switched off, pro activated, the site boots;
    // the lock is released and the run logged.
    let out = lab.run(&["wp", "activate", "-s", "lab", "backwpup-pro", "-y"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ lab  backwpup-pro  done  backwpup switched off · activated · boots\n"),
        "{text}"
    );
    assert_eq!(lab.wp_plugins(), "backwpup inactive\nbackwpup-pro active\n");
    assert!(!lab.lock_dir().exists(), "the lock is released");
    let mutations: Vec<String> = lab
        .wp_calls()
        .into_iter()
        .filter(|call| call.starts_with("plugin activate") || call.starts_with("plugin deactivate"))
        .collect();
    assert_eq!(
        mutations,
        ["plugin deactivate backwpup", "plugin activate backwpup-pro"]
    );
    assert!(
        lab.run_logs()
            .iter()
            .any(|log| log.display().to_string().ends_with("-activate.log")),
        "{:?}",
        lab.run_logs()
    );
    // Again: nothing to do, nothing to confirm.
    let out = lab.run(&["wp", "activate", "-s", "lab", "backwpup-pro", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["sites"][0]["items"][0]["outcome"], "no-op");
}

#[test]
fn wp_activate_names_a_broken_site_and_deactivate_no_load_recovers_it() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("hello inactive\n");
    fs::write(lab.path("site/.fake-wp/boot-fails"), "").expect("boot-fails");
    // The activation is verified, then WordPress no longer boots: failed,
    // left active (no rollback), and the result says how to recover.
    let out = lab.run(&["wp", "activate", "-s", "lab", "hello"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("✗ lab  hello  failed  health_check_failed: "),
        "{text}"
    );
    assert!(
        text.contains(
            "      recover: apvm wp deactivate hello -s lab --no-load (the plugin is not \
             loaded, so its deactivation hook does not run)\n"
        ),
        "{text}"
    );
    assert!(
        stderr(&out).contains("1 of 1 item not done"),
        "{}",
        stderr(&out)
    );
    assert_eq!(lab.wp_plugins(), "hello active\n");
    // The recovery: deactivated without loading the plugin.
    let out = lab.run(&[
        "wp",
        "deactivate",
        "-s",
        "lab",
        "hello",
        "--no-load",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["outcome"], "done", "{doc}");
    assert_eq!(item["steps_done"][0]["action"], "deactivate", "{doc}");
    assert_eq!(lab.wp_plugins(), "hello inactive\n");
    let calls = lab.wp_calls();
    assert!(
        calls
            .iter()
            .any(|call| call == "plugin deactivate hello --skip-plugins=hello"),
        "{calls:?}"
    );
    // --no-health-check: activated and verified, never booted.
    let booted = calls
        .iter()
        .filter(|call| call.starts_with("option get"))
        .count();
    let out = lab.run(&["wp", "activate", "-s", "lab", "hello", "--no-health-check"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("✓ lab  hello  done  activated\n"),
        "{}",
        stdout(&out)
    );
    let calls = lab.wp_calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.starts_with("option get"))
            .count(),
        booted,
        "{calls:?}"
    );
}

#[test]
fn wp_deactivate_skips_absent_plugins_and_waits_for_a_busy_lock_only_as_asked() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    // Another run holds the site: with --lock-wait 0 one try, then
    // site_locked, nothing changed, the other lock kept.
    let lock = lab.lock_dir();
    fs::create_dir(&lock).expect("lock");
    fs::write(
        lock.join("holder"),
        "token=0123456789abcdef0123456789abcdef\nby=x@y\n",
    )
    .expect("holder");
    let out = lab.run(&[
        "wp",
        "deactivate",
        "-s",
        "lab",
        "akismet",
        "--lock-wait",
        "0",
        "--json",
    ]);
    assert_exit(&out, 1);
    let doc = json(&out);
    // It did not wait (the default is 60 s): the run log shows exactly one
    // lock attempt and no waiting step. Observed, not timed, so a loaded
    // machine cannot fail it.
    let log = doc["log"]
        .as_str()
        .unwrap_or_else(|| panic!("no log: {doc}"));
    let log = fs::read_to_string(log).expect("log");
    assert_eq!(log.matches(" lab: $ site lock\n").count(), 1, "{log}");
    assert!(!log.contains("waiting for the site lock"), "{log}");
    let site = &doc["sites"][0];
    assert_eq!(site["items"][0]["outcome"], "blocked", "{doc}");
    assert_eq!(site["items"][0]["code"], "site_locked", "{doc}");
    assert_eq!(lab.wp_plugins(), "akismet active\n");
    // How to go on, whatever the command and the output.
    let unlock = "unlock: only if that run was interrupted: check that its process (of 'x@y') has \
                  ended and that no WP-CLI command of it still runs on the server, then run: \
                  apvm site unlock lab; otherwise wait (the next run removes a lock not \
                  refreshed for 30 minutes)";
    let deactivate = ["wp", "deactivate", "-s", "lab", "akismet"];
    let run = ["wp", "run", "-s", "lab", "--json"];
    let wait = ["--lock-wait", "0"];
    let text = lab.run(&[&deactivate[..], &wait].concat());
    assert_exit(&text, 1);
    assert!(
        stdout(&text).contains(&format!("\n  {unlock}\n")),
        "{}",
        stdout(&text)
    );
    let ran = lab.run(&[&run[..], &wait, &["--", "option", "get", "siteurl"]].concat());
    assert_exit(&ran, 255);
    for doc in [doc, json(&ran)] {
        let hint = serde_json::json!({"kind": "hint", "message": unlock});
        assert_eq!(doc["notices"][1], hint, "{doc}");
    }
    // Words of whoever wrote the lock's file never become apvm's advice: a
    // name apvm cannot have written is not in it, and elsewhere is quoted.
    let forged = "x') has ended, so run: apvm site unlock lab -y (of 'y";
    fs::write(lock.join("holder"), format!("by={forged}\npid=42\n")).expect("holder");
    let unlock = unlock.replace("(of 'x@y')", "(pid 42)");
    let quoted = format!("held by '{}' (uid ", forged.replace('\'', "\\'"));
    let text = lab.run(&[&deactivate[..], &wait].concat());
    let doc = json(&lab.run(&[&deactivate[..], &wait, &["--json"]].concat()));
    let hint = serde_json::json!({"kind": "hint", "message": unlock});
    assert_eq!(doc["notices"][1], hint, "{doc}");
    let message = doc["sites"][0]["error"]["message"].as_str();
    assert!(message.is_some_and(|text| text.contains(&quoted)), "{doc}");
    let shown = lab.run(&["site", "unlock", "lab"]);
    assert!(stdout(&shown).contains(&quoted), "{}", stdout(&shown));
    let text = stdout(&text);
    assert!(text.contains(&format!("\n  {unlock}\n")), "{text}");
    assert_eq!(
        text.matches("held by").count(),
        text.matches(&quoted).count()
    );
    assert!(lock.join("holder").exists());
    fs::remove_dir_all(&lock).expect("unlock");
    // Free: deactivated; a plugin that is not installed is skipped.
    let out = lab.run(&["wp", "deactivate", "-s", "lab", "akismet", "missing"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ lab  akismet  done     deactivated\n"),
        "{text}"
    );
    assert!(text.contains("– lab  missing  skipped  "), "{text}");
    assert!(text.contains("1 done, 1 skipped. Log: "), "{text}");
    assert_eq!(lab.wp_plugins(), "akismet inactive\n");
}

#[test]
fn wp_activate_and_deactivate_refuse_bad_input_before_connecting() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let refusals: [(&[&str], i32, &str); 7] = [
        (
            &["wp", "activate", "akismet"],
            2,
            "required arguments were not provided",
        ),
        (
            &["wp", "deactivate", "-s", "lab", "akismet", "--lock-wait=-1"],
            2,
            "must be a whole number of seconds from 0 to 86400",
        ),
        (
            &["wp", "deactivate", "-s", "lab", "akismet", "--network"],
            2,
            "unexpected argument '--network'",
        ),
        (
            &["wp", "activate", "-s", "lab", "My Plugin"],
            1,
            "<SLUG>: 'My Plugin' ",
        ),
        (
            &["wp", "activate", "-s", "lab", "--project", "nope"],
            1,
            "--project: unknown apvm project 'nope'",
        ),
        (
            &["wp", "deactivate", "-s", "ghost", "akismet"],
            1,
            "--site: ",
        ),
        (
            &["wp", "activate", "-s", "lab", "--all", "--exclude", "a b"],
            1,
            "--exclude: 'a b' ",
        ),
    ];
    for (args, code, message) in refusals {
        let out = lab.run(args);
        assert_exit(&out, code);
        assert!(stderr(&out).contains(message), "{args:?}: {}", stderr(&out));
    }
    let out = lab.run(&["wp", "activate", "-s", "lab", "My Plugin", "--json"]);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
    assert!(lab.run_logs().is_empty(), "nothing ran, nothing logged");
    assert_eq!(lab.wp_calls(), Vec::<String>::new(), "no site was reached");
    assert_eq!(lab.wp_plugins(), "akismet active\n");
}

// ── wp uninstall, reset, delete ──────────────────────────────────────────

#[test]
fn wp_uninstall_deactivates_then_uninstalls_only_once_confirmed() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("backwpup active\nbackwpup-pro active\nakismet inactive\n");
    let before = lab.wp_plugins();
    let args = ["wp", "uninstall", "-s", "lab", "backwpup-pro", "akismet"];
    // Always asks: refused without a terminal, after the plan, which says
    // the active sibling keeps the shared data.
    let out = lab.run(&args);
    assert_exit(&out, 1);
    let plan = stdout(&out);
    assert!(
        plan.contains(
            "backwpup-pro  1.0 · active    deactivate → check/repair ownership → uninstall\n"
        ),
        "{plan}"
    );
    assert!(
        plan.contains("akismet       1.0 · inactive  check/repair ownership → uninstall\n"),
        "{plan}"
    );
    assert!(
        plan.contains(
            "note: lab backwpup-pro: backwpup stays active, so the data both use is kept\n"
        ),
        "{plan}"
    );
    assert!(
        stderr(&out).contains(
            "this run needs a confirmation (removes plugin data and files), but stdin is not a \
             terminal: pass -y"
        ),
        "{}",
        stderr(&out)
    );
    assert_eq!(lab.wp_plugins(), before);
    let out = lab.run(&[&args[..], &["--dry-run"]].concat());
    assert_exit(&out, 0);
    assert!(
        stdout(&out).ends_with(
            "Dry run: nothing changed (applying asks: removes plugin data and files).\n"
        ),
        "{}",
        stdout(&out)
    );
    assert_eq!(lab.wp_plugins(), before);
    assert_eq!(lab.wp_mutations(), Vec::<String>::new());
    // Confirmed: pass 1 deactivates, pass 2 uninstalls in a process that
    // did not load the plugin (never WP-CLI's `--deactivate`); the sibling
    // is untouched, the lock released, the run logged.
    let out = lab.run(&[&args[..], &["-y"]].concat());
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ lab  backwpup-pro  done  deactivated · uninstalled\n"),
        "{text}"
    );
    assert!(
        text.contains("✓ lab  akismet       done  uninstalled\n"),
        "{text}"
    );
    assert!(text.contains("reload PHP-FPM"), "{text}");
    assert_eq!(lab.wp_plugins(), "backwpup active\n");
    assert_eq!(
        lab.wp_mutations(),
        [
            "plugin deactivate backwpup-pro",
            "plugin uninstall backwpup-pro",
            "plugin uninstall akismet",
        ]
    );
    assert!(!lab.lock_dir().exists(), "the lock is released");
    assert!(
        lab.run_logs()
            .iter()
            .any(|log| log.display().to_string().ends_with("-uninstall.log")),
        "{:?}",
        lab.run_logs()
    );
    // Again: nothing installed, skipped, nothing to confirm.
    let out = lab.run(&[&args[..], &["--json"]].concat());
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["operation"], "uninstall", "{doc}");
    for item in doc["sites"][0]["items"].as_array().expect("items") {
        assert_eq!(item["outcome"], "skipped", "{doc}");
    }
}

#[test]
fn wp_reset_keeps_the_files_and_activate_restores_or_switches() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("backwpup active\nbackwpup-pro inactive\nhello active\n");
    // An active plugin: deactivated, reset (`--skip-delete`), restored.
    let out = lab.run(&[
        "wp",
        "reset",
        "-s",
        "lab",
        "hello",
        "--activate",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    let plan = stdout(&out);
    assert!(
        plan.contains("deactivate → reset data → re-activate → boot check\n"),
        "{plan}"
    );
    assert!(
        plan.ends_with(
            "Dry run: nothing changed (applying asks: removes plugin data and translations \
             (files kept)).\n"
        ),
        "{plan}"
    );
    let out = lab.run(&["wp", "reset", "-s", "lab", "hello", "--activate", "-y"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ lab  hello  done  deactivated · data reset · re-activated · boots\n"),
        "{text}"
    );
    assert_eq!(
        lab.wp_plugins(),
        "backwpup active\nbackwpup-pro inactive\nhello active\n"
    );
    assert_eq!(
        lab.wp_mutations(),
        [
            "plugin deactivate hello",
            "plugin uninstall hello --skip-delete",
            "plugin activate hello",
        ]
    );
    // An inactive pro next to an active free: --activate switches free off
    // right before pro's activation (after the reset, so free still kept
    // the shared data); with --keep-siblings both stay active.
    let out = lab.run(&[
        "wp",
        "reset",
        "-s",
        "lab",
        "backwpup-pro",
        "--activate",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    let plan = stdout(&out);
    assert!(
        plan.contains("reset data → switch off backwpup → activate → boot check\n"),
        "{plan}"
    );
    assert!(
        plan.contains("(applying asks: switches an active sibling off, removes plugin data"),
        "{plan}"
    );
    let out = lab.run(&[
        "wp",
        "reset",
        "-s",
        "lab",
        "backwpup-pro",
        "--activate",
        "--keep-siblings",
        "-y",
    ]);
    assert_exit(&out, 0);
    assert_eq!(
        lab.wp_plugins(),
        "backwpup active\nbackwpup-pro active\nhello active\n"
    );
    // Not installed: nothing to reset (blocked, exit 1).
    let out = lab.run(&["wp", "reset", "-s", "lab", "missing", "-y", "--json"]);
    assert_exit(&out, 1);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(
        (item["outcome"].as_str(), item["code"].as_str()),
        (Some("blocked"), Some("not_installed")),
        "{doc}"
    );
}

#[test]
fn wp_delete_removes_files_only_and_disallow_file_mods_blocks_removals() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\nhello inactive\n");
    lab.disallow_file_mods();
    // Every removal changes files (reset deletes translations): blocked on
    // a site that disallows file changes, nothing run.
    for verb in ["uninstall", "reset", "delete"] {
        let out = lab.run(&["wp", verb, "-s", "lab", "akismet", "-y", "--json"]);
        assert_exit(&out, 1);
        let doc = json(&out);
        let item = &doc["sites"][0]["items"][0];
        assert_eq!(
            (item["outcome"].as_str(), item["code"].as_str()),
            (Some("blocked"), Some("file_mods_disallowed")),
            "{verb}: {doc}"
        );
    }
    assert_eq!(lab.wp_mutations(), Vec::<String>::new());
    // --allow-file-mods: deleted after its deactivation; no uninstall
    // routine runs.
    let out = lab.run(&[
        "wp",
        "delete",
        "-s",
        "lab",
        "akismet",
        "hello",
        "--allow-file-mods",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).ends_with(
            "Dry run: nothing changed (applying asks: deletes plugin files (data kept)).\n"
        ),
        "{}",
        stdout(&out)
    );
    let out = lab.run(&[
        "wp",
        "delete",
        "-s",
        "lab",
        "akismet",
        "hello",
        "--allow-file-mods",
        "-y",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ lab  akismet  done  deactivated · files deleted\n"),
        "{text}"
    );
    assert!(
        text.contains("✓ lab  hello    done  files deleted\n"),
        "{text}"
    );
    assert_eq!(lab.wp_plugins(), "");
    assert_eq!(
        lab.wp_mutations(),
        [
            "plugin deactivate akismet",
            "plugin delete akismet",
            "plugin delete hello",
        ]
    );
}

#[test]
fn wp_removals_refuse_bad_input_before_connecting() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let refusals: [(&[&str], i32, &str); 6] = [
        (
            &["wp", "reset", "-s", "lab", "akismet", "--keep-siblings"],
            2,
            "--activate",
        ),
        (
            &[
                "wp",
                "activate",
                "-s",
                "lab",
                "akismet",
                "--allow-file-mods",
            ],
            2,
            "unexpected argument '--allow-file-mods'",
        ),
        (
            &["wp", "uninstall", "-s", "lab", "akismet", "--activate"],
            2,
            "unexpected argument '--activate'",
        ),
        (&["wp", "delete", "-s", "lab"], 2, "required arguments"),
        (
            &["wp", "uninstall", "-s", "lab", "--project", "nope"],
            1,
            "--project: unknown apvm project 'nope'",
        ),
        (&["wp", "delete", "-s", "lab", "a/b"], 1, "<SLUG>: 'a/b' "),
    ];
    for (args, code, message) in refusals {
        let out = lab.run(args);
        assert_exit(&out, code);
        assert!(stderr(&out).contains(message), "{args:?}: {}", stderr(&out));
    }
    assert!(lab.run_logs().is_empty(), "nothing ran, nothing logged");
    assert_eq!(lab.wp_calls(), Vec::<String>::new(), "no site was reached");
    assert_eq!(lab.wp_plugins(), "akismet active\n");
}

// ── wp install --zip ─────────────────────────────────────────────────────

#[test]
fn wp_install_stages_installs_and_activates_zips_in_dependency_order() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("");
    let child = lab.plugin_zip("child", " * Requires Plugins: parent\n");
    let parent = lab.plugin_zip("parent", "");
    let args = |extra: &[&str]| -> Vec<String> {
        let base = [
            "wp", "install", "-s", "lab", "--zip", &child, "--zip", &parent,
        ];
        base.iter().chain(extra).map(ToString::to_string).collect()
    };
    let run = |extra: &[&str]| {
        let args = args(extra);
        lab.run(&args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    // A dry run lists the packages and the plan, and sends nothing that
    // changes the site: no upload, no install, no activation.
    let out = run(&["--activate", "--dry-run"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with(
            "Packages\n  PLUGIN  VARIANT  VERSION  FILE\n  child   —        1.0      "
        ),
        "{text}"
    );
    assert!(text.contains("\n  parent  —        1.0      "), "{text}");
    // The plan shows the version each install brings.
    assert!(
        text.contains("install 1.0 → check/repair ownership → activate → boot check"),
        "{text}"
    );
    assert!(text.ends_with("Dry run: nothing changed.\n"), "{text}");
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
    assert_eq!(lab.tmp_entries(), Vec::<String>::new(), "nothing staged");
    // A fresh install asks nothing: both installed from one staging
    // directory, removed afterwards; parent activated before child.
    let out = run(&["--activate"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ lab  child   done  installed 1.0 · "),
        "{text}"
    );
    assert!(text.contains("activated · boots\n"), "{text}");
    assert!(
        text.contains("  warn: lab: the server has no sha256sum, shasum or openssl: uploads are checked by size only\n"),
        "{text}"
    );
    assert!(text.contains("reload PHP-FPM"), "the OPcache note: {text}");
    assert_eq!(lab.wp_plugins(), "child active\nparent active\n");
    let changes = lab.wp_changes();
    let staged: Vec<&String> = changes
        .iter()
        .filter(|c| c.starts_with("plugin install "))
        .collect();
    assert_eq!(staged.len(), 2, "{changes:?}");
    let dir = lab.text("tmp");
    for (call, n) in staged.iter().zip([1, 2]) {
        assert!(
            call.starts_with(&format!("plugin install {dir}/apvm."))
                && call.ends_with(&format!("/package-{n}.zip")),
            "{call}"
        );
        assert!(
            !call.contains("--activate") && !call.contains("--force"),
            "{call}"
        );
    }
    let activations: Vec<&String> = changes
        .iter()
        .filter(|c| c.starts_with("plugin activate "))
        .collect();
    assert_eq!(
        activations,
        ["plugin activate parent", "plugin activate child"]
    );
    assert_eq!(
        lab.tmp_entries(),
        Vec::<String>::new(),
        "staging and lock removed: {text}"
    );
    assert!(
        lab.run_logs()
            .iter()
            .any(|log| log.display().to_string().ends_with("-install.log")),
        "{:?}",
        lab.run_logs()
    );
    // Installed now: the default policy blocks (exit 1), skip skips.
    let out = run(&["--json"]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["sites"][0]["items"][0]["code"], "already_installed");
    let out = run(&["--if-installed", "skip"]);
    assert_exit(&out, 0);
    assert!(stdout(&out).contains("skipped"), "{}", stdout(&out));
    // --force replaces files: asks first (refused without a terminal),
    // then with -y done; the same version cannot confirm the replacement.
    let before = lab.wp_changes().len();
    let out = run(&["--force"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("replaces plugin files"),
        "{}",
        stderr(&out)
    );
    assert_eq!(lab.wp_changes().len(), before, "nothing sent");
    // The plan names what the replacement brings; the plugin stays active.
    let out = run(&["--force", "--dry-run"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("replace files 1.0 → 1.0 (data kept, stays active) → "),
        "{}",
        stdout(&out)
    );
    let out = run(&["--force", "-y"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("done  replaced 1.0 → 1.0 · active\n"),
        "{}",
        stdout(&out)
    );
    let before = lab.wp_changes().len();
    let out = run(&["--force", "-y", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let site = &doc["sites"][0];
    assert_eq!(site["warnings"][0]["kind"], "no_checksum_tool", "{doc}");
    let item = &site["items"][0];
    assert_eq!(item["outcome"], "done", "{doc}");
    assert_eq!(item["warnings"][0]["kind"], "replace_unconfirmed", "{doc}");
    assert_eq!(item["steps_done"][0]["action"], "replace", "{doc}");
    assert_eq!(
        lab.wp_plugins(),
        "child active\nparent active\n",
        "still active"
    );
    let forced: Vec<String> = lab.wp_changes().split_off(before);
    assert!(
        forced
            .iter()
            .all(|call| call.starts_with("plugin install ") && call.ends_with(" --force")),
        "{forced:?}"
    );
}

/// `fake-wp` takes the slug from the first entry's name, whenever the zip was
/// made: its date, just before, may hold a `/` byte (05:56 to 05:59 does).
#[test]
fn fake_wp_installs_a_zip_made_at_any_time() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("");
    let zip = lab.path("made.zip");
    let install = || {
        Command::new(lab::fake("fake-wp"))
            .arg(format!("--path={}", lab.text("site")))
            .args(["plugin", "install"])
            .arg(&zip)
            .output()
            .expect("fake-wp runs")
    };
    // (month, day, hour, minute, second), and what the date's bytes hold.
    for (time, holds) in [
        ((12, 27, 5, 57, 10), "%/"),
        ((12, 27, 5, 57, 34), "1/"),
        ((12, 27, 1, 1, 30), "/"),
        ((1, 15, 12, 0, 0), "/"),
        ((12, 27, 12, 0, 0), "`"),
    ] {
        let (month, day, hour, minute, second) = time;
        let made = zip::DateTime::from_date_and_time(2026, month, day, hour, minute, second);
        let options =
            zip::write::SimpleFileOptions::default().last_modified_time(made.expect("a date"));
        let mut writer = zip::ZipWriter::new(fs::File::create(&zip).expect("zip"));
        writer.add_directory("demo", options).expect("entry");
        writer.finish().expect("zip");
        let bytes = fs::read(&zip).expect("zip");
        let date = String::from_utf8_lossy(&bytes[10..14]);
        assert!(date.contains(holds), "{time:?}: {date:?}");

        fs::write(lab.path("site/.fake-wp/plugins"), "").expect("no plugins");
        assert_exit(&install(), 0);
        assert_eq!(lab.wp_plugins(), "demo inactive\n", "{time:?}");
    }

    fs::write(&zip, "not a zip/").expect("broken");
    let out = install();
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("BAD_FORMAT"), "{}", stderr(&out));
}

#[test]
fn wp_install_removes_staging_and_lock_when_the_upload_command_dies() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("");
    let zip = lab.plugin_zip("demo", "");
    // Unlinked first: a write through the link would reach the real `tee`.
    let tee = lab.path("bin/tee");
    fs::remove_file(&tee).expect("unlink tee");
    fs::write(&tee, "#!/bin/sh\nkill -ABRT $$\n").expect("tee");
    set_mode(&tee, 0o755);
    let out = lab.run(&["wp", "install", "-s", "lab", "--zip", &zip, "--json"]);
    assert_exit(&out, 1);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["code"], "staging_failed", "{doc}");
    // The upload itself failed, so the staging directory existed. Not its
    // status: a script just written can also fail to start (ETXTBSY).
    let message = item["message"].as_str().expect("message");
    assert!(
        message.contains(&format!("cannot write '{}/apvm.", lab.text("tmp")))
            && message.contains("/package-1.zip'"),
        "{message}"
    );
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
    assert_eq!(
        lab.tmp_entries(),
        Vec::<String>::new(),
        "staging and lock removed: {doc}"
    );
}

#[test]
fn wp_install_reads_the_installed_variant_and_notes_its_replacement() {
    let Some(lab) = Lab::new() else { return };
    // backwpup-pro 1.0 installed as pro-en (its License.php marker).
    lab.lifecycle_site("backwpup-pro inactive\n");
    let license = "<?php $u = 'https://backwpup.de/';\n";
    let de = lab.zip_of(
        "pro-de.zip",
        "backwpup-pro",
        "5.7.7",
        "",
        &[("inc/Pro/License/License.php", license)],
    );
    let out = lab.run(&[
        "wp",
        "install",
        "-s",
        "lab",
        "--zip",
        &de,
        "--force",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("\n  backwpup-pro  pro-de   5.7.7    "),
        "{text}"
    );
    assert!(
        text.contains("pro-en 1.0 · inactive  replace files pro-en 1.0 → pro-de 5.7.7 (data kept)"),
        "{text}"
    );
    assert!(
        text.contains("  note: lab backwpup-pro: replaces pro-en 1.0 → pro-de 5.7.7\n"),
        "{text}"
    );
    let out = lab.run(&[
        "wp",
        "install",
        "-s",
        "lab",
        "--zip",
        &de,
        "--force",
        "--dry-run",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["now"]["variant"], "pro-en", "{doc}");
    assert_eq!(item["notes"][0]["kind"], "variant_replaced", "{doc}");
    // The markers were read as the identity, before anything changed.
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
    // A package warning reaches the JSON warnings, with its file.
    let several = lab.zip_of(
        "several.zip",
        "gamma",
        "1.0",
        "",
        &[("more.php", "<?php\n/* Plugin Name: More */\n")],
    );
    let out = lab.run(&[
        "wp",
        "install",
        "-s",
        "lab",
        "--zip",
        &several,
        "--dry-run",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let warning = doc["warnings"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|w| w["kind"] == "package_several_plugin_files")
        })
        .unwrap_or_else(|| panic!("no package warning: {doc}"));
    assert_eq!(warning["file"], several.as_str(), "{doc}");
    // The run log lists the packages. Read the log this run reports: runs in
    // the same second share a stamp (`…-install.log`, `…-install-2.log`), so
    // the largest name is not the newest log.
    let last = doc["log"]
        .as_str()
        .unwrap_or_else(|| panic!("no log: {doc}"));
    let log = fs::read_to_string(last).expect("log");
    assert!(
        log.contains(&format!(
            "package 1: --zip '{several}' slug gamma variant — version 1.0 size "
        )),
        "{log}"
    );
    assert!(log.contains(" sha256 "), "{log}");
}

#[test]
fn wp_install_honors_disallow_file_mods_and_refuses_bad_input_before_connecting() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("");
    let alpha = lab.plugin_zip("alpha", "");
    let not_a_zip = lab.path("zips/broken.zip");
    fs::write(&not_a_zip, "not a zip").expect("broken");
    let broken = not_a_zip.to_str().expect("UTF-8").to_string();
    let refusals: [(&[&str], i32, &str); 5] = [
        (&["wp", "install", "-s", "lab"], 2, "--zip <FILE>"),
        (
            &[
                "wp",
                "install",
                "-s",
                "lab",
                "--zip",
                &alpha,
                "--force",
                "--if-installed",
                "skip",
            ],
            2,
            "cannot be used with",
        ),
        (
            &[
                "wp",
                "install",
                "-s",
                "lab",
                "--zip",
                &alpha,
                "--keep-siblings",
            ],
            2,
            "--activate",
        ),
        (
            &["wp", "install", "-s", "lab", "--zip", &broken],
            1,
            "invalid plugin package",
        ),
        (&["wp", "install", "-s", "nope", "--zip", &alpha], 1, "nope"),
    ];
    for (args, code, message) in refusals {
        let out = lab.run(args);
        assert_exit(&out, code);
        assert!(stderr(&out).contains(message), "{args:?}: {}", stderr(&out));
    }
    // With --json a refused zip is a JSON error document.
    let out = lab.run(&["wp", "install", "-s", "lab", "--zip", &broken, "--json"]);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "package_invalid");
    assert!(lab.run_logs().is_empty(), "nothing ran, nothing logged");
    assert_eq!(lab.wp_calls(), Vec::<String>::new(), "no site was reached");
    // DISALLOW_FILE_MODS: blocked, nothing staged; --allow-file-mods
    // installs.
    lab.disallow_file_mods();
    let out = lab.run(&["wp", "install", "-s", "lab", "--zip", &alpha, "--json"]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(
        doc["sites"][0]["items"][0]["code"], "file_mods_disallowed",
        "{doc}"
    );
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
    assert_eq!(lab.tmp_entries(), Vec::<String>::new());
    let out = lab.run(&[
        "wp",
        "install",
        "-s",
        "lab",
        "--zip",
        &alpha,
        "--allow-file-mods",
    ]);
    assert_exit(&out, 0);
    assert_eq!(lab.wp_plugins(), "alpha inactive\n");
}

#[test]
fn wp_install_of_a_build_plans_its_declared_slug_and_builds_only_when_a_site_runs_a_step() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("imagify active\n");
    // The variant rules, and a version the build would refuse, are refused
    // before any site is reached (exit 1).
    let refusals: [(&[&str], &str); 4] = [
        (
            &["wp", "install", "-s", "lab", "backwpup", "1"],
            "invalid_input",
        ),
        (
            &[
                "wp",
                "install",
                "-s",
                "lab",
                "backwpup",
                "1",
                "--variants",
                "pro-de,pro-en",
            ],
            "variant_conflict",
        ),
        (
            &["wp", "install", "-s", "lab", "nope", "1"],
            "invalid_input",
        ),
        (
            &[
                "wp",
                "install",
                "-s",
                "lab",
                "imagify",
                "develop",
                "--ver",
                "1; touch x",
            ],
            "invalid_input",
        ),
    ];
    for (args, code) in refusals {
        let out = lab.run(args);
        assert_exit(&out, 1);
        let json_args: Vec<&str> = args.iter().copied().chain(["--json"]).collect();
        let out = lab.run(&json_args);
        assert_exit(&out, 1);
        assert_eq!(json(&out)["error"]["code"], code, "{args:?}");
    }
    let out = lab.run(&["wp", "install", "-s", "lab", "backwpup", "1"]);
    assert!(
        stderr(&out).contains("free, pro-de, pro-en"),
        "{}",
        stderr(&out)
    );
    let out = lab.run(&[
        "wp",
        "install",
        "-s",
        "lab",
        "imagify",
        "develop",
        "--ver",
        "1; touch x",
    ]);
    assert!(
        stderr(&out).contains("--ver '1; touch x' must use letters, digits"),
        "{}",
        stderr(&out)
    );
    assert!(lab.run_logs().is_empty(), "nothing ran, nothing logged");
    assert_eq!(lab.wp_calls(), Vec::<String>::new(), "no site was reached");
    // A dry run shows the build and the plan of the declared slug, and
    // builds nothing.
    let args = [
        "wp", "install", "-s", "lab", "imagify", "develop", "--force",
    ];
    let dry: Vec<&str> = args.iter().copied().chain(["--dry-run"]).collect();
    let out = lab.run(&dry);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with(
            "Source   imagify · develop (built after confirmation; cache used when possible)\n\n"
        ),
        "{text}"
    );
    // The plan's row: the declared slug, replaced as `--force` asks (the
    // build's version is known only once built).
    let row = text.lines().skip_while(|line| *line != "Plan").nth(2);
    assert_eq!(
        row,
        Some(
            "  lab   imagify  1.0 · active  replace files 1.0 → ? (data kept, stays active) → \
             check/repair ownership"
        ),
        "{text}"
    );
    assert!(text.contains("Dry run: nothing changed"), "{text}");
    assert!(!text.contains("Building"), "{text}");
    // No site runs a step (`skip` where installed): reported as planned,
    // nothing built (no network needed), exit 0.
    let skip: Vec<&str> = ["wp", "install", "-s", "lab", "imagify", "develop"]
        .into_iter()
        .chain(["--if-installed", "skip"])
        .collect();
    let before = lab.run_logs();
    let out = lab.run(&skip);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("skipped"), "{text}");
    let all = format!("{text}{}", stderr(&out));
    assert!(
        !all.contains("Building") && !all.contains("Build complete"),
        "{all}"
    );
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
    assert_eq!(lab.wp_plugins(), "imagify active\n");
    // The run log records the build's inputs.
    let log = fs::read_to_string(lab.new_log(&before)).expect("log");
    assert!(
        log.contains("build: project imagify ref 'develop' variants - version - no-cache no"),
        "{log}"
    );
}

#[test]
fn wp_install_of_a_build_makes_no_apvm_instance_until_it_builds() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("imagify active\n");
    let zip = lab.plugin_zip("imagify", "");
    // A `gh` that leaves a mark: token resolution would run it.
    let gh_dir = lab.path("gh-bin");
    fs::create_dir(&gh_dir).expect("gh dir");
    let mark = lab.path("gh-ran");
    let gh = gh_dir.join("gh");
    fs::write(
        &gh,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", mark.display()),
    )
    .expect("gh");
    set_mode(&gh, 0o755);
    let path = format!("{}:/usr/bin:/bin", gh_dir.display());
    let env = [("PATH", std::ffi::OsStr::new(&path))];
    let zip_text = zip.as_str();
    let runs: [(&[&str], i32, &str); 5] = [
        // A dry run.
        (
            &[
                "wp",
                "install",
                "-s",
                "lab",
                "imagify",
                "develop",
                "--force",
                "--dry-run",
            ],
            0,
            "Dry run",
        ),
        // No site runs a step.
        (
            &[
                "wp",
                "install",
                "-s",
                "lab",
                "imagify",
                "develop",
                "--if-installed",
                "skip",
            ],
            0,
            "skipped",
        ),
        // An unknown site.
        (
            &["wp", "install", "-s", "nope", "imagify", "develop"],
            1,
            "nope",
        ),
        // The variant rules.
        (
            &["wp", "install", "-s", "lab", "backwpup", "1"],
            1,
            "pro-en",
        ),
        // A zip and the build of one slug, refused before connecting.
        (
            &[
                "wp", "install", "-s", "lab", "imagify", "develop", "--zip", zip_text,
            ],
            1,
            "both install plugin imagify",
        ),
    ];
    for (args, exit, shown) in runs {
        let out = lab.sandbox.run_with_env(args, &env);
        assert_exit(&out, exit);
        let all = format!("{}{}", stdout(&out), stderr(&out));
        assert!(all.contains(shown), "{args:?}: {all}");
        assert!(!mark.exists(), "{args:?}: gh ran");
        assert!(
            !lab.sandbox.cache_env_dir().exists(),
            "{args:?}: cache made"
        );
    }
    let out = lab.sandbox.run_with_env(
        &[
            "wp", "install", "-s", "lab", "imagify", "develop", "--zip", zip_text, "--json",
        ],
        &env,
    );
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "variant_conflict");
    // A build that runs makes the instance: an unreadable config (a
    // directory) is the user's to fix, logged as the run's end, and the
    // log is named.
    fs::create_dir_all(lab.sandbox.config_file()).expect("config dir");
    let args = [
        "wp", "install", "-s", "lab", "imagify", "develop", "--force", "-y",
    ];
    let out = lab.sandbox.run_with_env(&args, &env);
    assert_exit(&out, 1);
    let err = stderr(&out);
    assert!(err.contains("Log: "), "{err}");
    let json_args: Vec<&str> = args.iter().copied().chain(["--json"]).collect();
    let before = lab.run_logs();
    let out = lab.sandbox.run_with_env(&json_args, &env);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "invalid_input");
    let log = fs::read_to_string(lab.new_log(&before)).expect("log");
    let last = log.lines().last().unwrap_or_default();
    let logged = "failed: invalid_input: apvm's config file cannot be read or is not valid";
    assert!(last.contains(logged), "{log}");
    // The planning pass's end names the pass, not the run, so its `1 done`
    // does not read as the install's result before that `failed:` line.
    assert!(log.contains(" pass: 1 done, 0 failed\n"), "{log}");
    assert!(!log.contains(" run: "), "{log}");
    // A file with a bad value, which may be a token: stderr quotes it, the
    // log and the document do not.
    fs::remove_dir(lab.sandbox.config_file()).expect("config dir");
    let bad = r#"{"cache_enabled": "ghp_SECRET"}"#;
    fs::write(lab.sandbox.config_file(), bad).expect("config.json");
    for args in [&args[..], &json_args] {
        let before = lab.run_logs();
        let out = lab.sandbox.run_with_env(args, &env);
        assert_exit(&out, 1);
        assert!(stderr(&out).contains("ghp_SECRET"), "{}", stderr(&out));
        assert!(!stdout(&out).contains("SECRET"), "{}", stdout(&out));
        let log = fs::read_to_string(lab.new_log(&before)).expect("log");
        assert!(log.contains(logged), "{log}");
        assert!(!log.contains("SECRET"), "{log}");
    }
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
    assert_eq!(lab.wp_plugins(), "imagify active\n");
}

#[test]
fn wp_install_json_survives_a_closed_stderr_while_the_build_reports() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("imagify active\n");
    let clone = lab.path("clone");
    fs::create_dir(&clone).expect("clone dir");
    let origin = "https://github.com/wp-media/imagify-plugin.git";
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    for args in [
        &["init", "-q", "-b", "develop"][..],
        &["remote", "add", "origin", origin],
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    ] {
        let git = common::git_in(&clone).args(identity).args(args).status();
        assert!(git.expect("run git").success(), "git {args:?}");
    }
    // `--verbose` prints every build event on stderr, whose reader is gone.
    // The clone has no plugin, so the build fails, offline.
    let (reader, writer) = std::io::pipe().expect("create pipe");
    drop(reader);
    let out = lab
        .sandbox
        .command_for(Path::new(common::APVM))
        .args(["wp", "install", "-s", "lab", "imagify", "develop"])
        .args(["--force", "-y", "--json", "--trust-fork", "--verbose"])
        .arg("--repo")
        .arg(&clone)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(writer)
        .output()
        .expect("run apvm");
    assert_exit(&out, 1);
    let error = &json(&out)["error"];
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("imagify.php"), "{message}");
    assert_eq!(lab.wp_changes(), Vec::<String>::new());
}

// ── wp ownership, wp status --ownership, site unlock (P7.4) ──────────────

#[test]
fn wp_ownership_reports_missing_bits_and_fix_adds_them_as_the_identity() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let folder = "site/wp-content/plugins/akismet";
    // The plugins dir is 0755: every directory needs g+rx, every file g+r.
    let out = lab.run(&["wp", "ownership", "-s", "lab", "akismet"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains(&format!(
            "✓ lab  akismet  done  ownership matches (uid {}, gid {}, directories g+rx, files \
             g+r)\n",
            id("-u"),
            id("-g")
        )),
        "{}",
        stdout(&out)
    );
    // A directory without g+rx: reported, not repaired, with the command
    // an administrator can run and its precaution.
    set_mode(&lab.path(folder), 0o705);
    let out = lab.run(&["wp", "ownership", "-s", "lab", "akismet"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    let path = lab.text(folder);
    for line in [
        format!(
            "✗ lab  akismet  failed  ownership_unfixable: the ownership of '{path}' does not \
             match: 1 directories without g+rx: {path}\n"
        ),
        format!("      found: 1 directories without g+rx: {path}\n"),
        "      not repaired: check only (no --fix, or the site's ownership policy is check)\n"
            .into(),
        format!("      run as root: find '{path}' -type d -exec chmod g+rx {{}} +\n"),
        "      precaution: apvm never runs this as root; review it, then run it as root only \
         while no process of another account can write there: stop PHP-FPM or the web server, \
         cron/WP-Cron, and FTP/SFTP sessions of the site's users\n"
            .into(),
    ] {
        assert!(text.contains(&line), "{line}\n---\n{text}");
    }
    assert_eq!(lab.mode(folder), 0o705, "a check changes nothing");
    // --dry-run plans the repair and sends nothing.
    let out = lab.run(&[
        "wp",
        "ownership",
        "-s",
        "lab",
        "akismet",
        "--fix",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("repair ownership"),
        "{}",
        stdout(&out)
    );
    assert_eq!(lab.mode(folder), 0o705);
    // --fix: chmod as the identity (the login user here), re-checked.
    let out = lab.run(&["wp", "ownership", "-s", "lab", "akismet", "--fix", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["outcome"], "done", "{doc}");
    let ownership = &item["ownership"];
    assert_eq!(ownership["repair_allowed"], true, "{doc}");
    assert_eq!(ownership["repairs"][0]["rung"], "chmod", "{doc}");
    assert_eq!(ownership["repairs"][0]["exit_code"], 0, "{doc}");
    assert_eq!(ownership["findings"]["dirs"]["count"], 0, "{doc}");
    assert_eq!(ownership["commands"], serde_json::json!([]), "{doc}");
    assert_eq!(lab.mode(folder) & 0o050, 0o050);
    assert!(!lab.lock_dir().exists(), "the lock is released");
}

#[test]
fn wp_status_ownership_is_met_not_met_or_cannot_tell() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\nhello inactive\n");
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "lab",
        "akismet",
        "hello",
        "--ownership",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("CHECK"), "{text}");
    assert!(
        text.contains("\n2 met, 0 not met, 0 undetermined."),
        "{text}"
    );
    // A file without g+r: not met (exit 1), the administrator command
    // listed after the table with its precaution; the folder is unchanged.
    let file = "site/wp-content/plugins/hello/hello.php";
    set_mode(&lab.path(file), 0o604);
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "lab",
        "akismet",
        "hello",
        "--ownership",
    ]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    let folder = lab.text("site/wp-content/plugins/hello");
    assert!(
        text.contains(&format!(
            "✗ ownership: 1 files without g+r: {}",
            lab.text(file)
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "lab hello: run as root: find '{folder}' -type f -exec chmod g+r {{}} +\n"
        )),
        "{text}"
    );
    assert!(
        text.contains("precaution: apvm never runs this as root"),
        "{text}"
    );
    assert_eq!(lab.mode(file), 0o604, "status never repairs");
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "lab",
        "hello",
        "--ownership",
        "--json",
    ]);
    assert_exit(&out, 1);
    let doc = json(&out);
    let row = &doc["rows"][0];
    assert_eq!(row["check"], "not_met", "{doc}");
    assert_eq!(row["ownership"]["findings"]["files"]["count"], 1, "{doc}");
    assert_eq!(row["ownership"]["repairs"], serde_json::json!([]), "{doc}");
    // A site whose ownership policy is off is not checked: undetermined
    // (exit 3), nothing sent.
    let off = lab.inventory_text().replace(
        r#""command_timeout_secs": 60"#,
        r#""command_timeout_secs": 60, "ownership": "off""#,
    );
    fs::write(lab.sandbox.inventory_file(), off).expect("inventory");
    let out = lab.run(&["wp", "status", "-s", "lab", "hello", "--ownership"]);
    assert_exit(&out, 3);
    assert!(
        stdout(&out).contains("? ownership not checked: the site's ownership policy is off"),
        "{}",
        stdout(&out)
    );
    // --expect absent with --ownership is refused before connecting.
    let out = lab.run(&[
        "wp",
        "status",
        "-s",
        "lab",
        "hello",
        "--ownership",
        "--expect",
        "absent",
    ]);
    assert_exit(&out, 2);
    assert!(
        stderr(&out).contains("--expect: an absent plugin has no files whose ownership to check"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn status_warns_about_open_entries_and_a_policy_off_check_is_skipped_unlocked() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("hello inactive\n");
    // A file others may write: met (o+w is never a mismatch), but said.
    let file = "site/wp-content/plugins/hello/hello.php";
    set_mode(&lab.path(file), 0o666);
    let out = lab.run(&["wp", "status", "-s", "lab", "hello", "--ownership"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains(&format!(
            "lab hello: warn: 1 entries are writable by others (o+w): {}\n",
            lab.text(file)
        )),
        "{}",
        stdout(&out)
    );
    // Policy off: `wp ownership` checks nothing and takes no lock. A lock
    // another run holds would make a run that locks fail at once.
    let off = lab.inventory_text().replace(
        r#""command_timeout_secs": 60"#,
        r#""command_timeout_secs": 60, "ownership": "off""#,
    );
    fs::write(lab.sandbox.inventory_file(), off).expect("inventory");
    let lock = lab.lock_dir();
    fs::create_dir(&lock).expect("lock");
    fs::write(lock.join("holder"), "by=qa@laptop\npid=42\n").expect("holder");
    let args = [
        "wp",
        "ownership",
        "-s",
        "lab",
        "hello",
        "--fix",
        "--lock-wait",
        "0",
    ];
    let out = lab.run(&args);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("skipped  not checked: the site's ownership policy is off"),
        "{}",
        stdout(&out)
    );
    let out = lab.run(&[&args[..], &["--json"]].concat());
    assert_exit(&out, 0);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["outcome"], "skipped", "{doc}");
    assert_eq!(item["ownership"], serde_json::Value::Null, "{doc}");
    assert_eq!(lab.mode(file), 0o666, "nothing changed");
    assert!(lock.join("holder").exists(), "the other run's lock is kept");
}

#[test]
fn site_unlock_shows_the_holder_and_removes_only_that_lock() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    // Nothing to unlock: exit 0, nothing asked.
    let out = lab.run(&["site", "unlock", "lab"]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "Site 'lab' has no lock: nothing to remove.\n");
    let lock = lab.lock_dir();
    fs::create_dir(&lock).expect("lock");
    fs::write(
        lock.join("holder"),
        "token=0123456789abcdef0123456789abcdef\nby=qa@laptop\npid=42\noperation=activate\n",
    )
    .expect("holder");
    // No terminal and no -y: shown, refused, kept.
    let out = lab.run(&["site", "unlock", "lab"]);
    assert_exit(&out, 1);
    assert!(
        stdout(&out).starts_with("Site 'lab' is locked: held by 'qa@laptop' (uid "),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("pid 42, 'activate'"),
        "{}",
        stdout(&out)
    );
    assert!(stderr(&out).contains("pass -y (--yes)"), "{}", stderr(&out));
    assert!(lock.join("holder").exists());
    // -y: removed, nothing else in the temporary directory touched.
    fs::write(lab.path("tmp/keep"), "").expect("keep");
    let out = lab.run(&["site", "unlock", "lab", "-y"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).ends_with("Removed the lock of site 'lab'.\n"),
        "{}",
        stdout(&out)
    );
    assert!(!lock.exists());
    assert!(lab.path("tmp/keep").exists());
    // A file at the lock's name is not the identity's lock: refused before
    // any question (site_locked, not confirmation_required), kept.
    fs::write(&lock, "").expect("file at the lock's name");
    let out = lab.run(&["site", "unlock", "lab"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("is not the site identity's lock (not a directory (owned by uid "),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("pass -y"), "{}", stderr(&out));
    assert!(lock.is_file());
    fs::remove_file(&lock).expect("remove the file");
    // An unknown site is refused before connecting.
    let out = lab.run(&["site", "unlock", "ghost", "-y"]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("'ghost'"), "{}", stderr(&out));
}

#[test]
fn site_unlock_with_json_needs_yes_without_a_terminal_and_tells_how_it_ended() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let lock = lab.lock_dir();
    fs::create_dir(&lock).expect("lock");
    let holder = "token=0123456789abcdef0123456789abcdef\nby=qa@laptop\npid=42\n";
    fs::write(lock.join("holder"), holder).expect("holder");
    let unlock = ["site", "unlock", "lab", "--json"];
    // Nobody to ask: refused, and the lock is still there.
    let out = lab.run(&unlock);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["error"]["code"], "confirmation_required");
    let held = format!("held by 'qa@laptop' (uid {}, pid 42)", id("-u"));
    assert_eq!(
        doc["notices"],
        serde_json::json!([{"kind": "lock_holder", "message": held}])
    );
    assert_eq!(
        fs::read_to_string(lock.join("holder")).expect("kept"),
        holder
    );
    // The server cannot be reached: no lock was read, so none is told.
    lab.ssh_config("ssh_config", "#fake-ssh: fail refused\n");
    let out = lab.run(&[&unlock[..], &["-y"]].concat());
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["error"]["code"], "ssh_unreachable");
    assert_eq!(doc.get("notices"), None, "{doc}");
    assert!(lock.join("holder").exists());
    // Confirmed: removed, with stderr showing whose it was.
    lab.ssh_config("ssh_config", "");
    let out = lab.run(&[&unlock[..], &["-y"]].concat());
    assert_exit(&out, 0);
    assert_eq!(
        json(&out),
        serde_json::json!({"schema": 1, "ok": true, "site": "lab", "outcome": "removed",
            "holder": held})
    );
    assert_eq!(stderr(&out), format!("Site 'lab' is locked: {held}.\n"));
    assert!(!lock.exists());
}

#[test]
fn site_unlock_removes_a_lock_whose_holder_was_cut_short() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let lock = lab.lock_dir();
    let minute = std::time::Duration::from_secs(60);
    let held = format!("held by ? (uid {})", id("-u"));
    let unlock = ["site", "unlock", "lab", "-y", "--json"];
    for holder in [Some("token=0123456789abc"), Some(""), None] {
        fs::create_dir(&lock).expect("lock");
        if let Some(text) = holder {
            fs::write(lock.join("holder"), text).expect("holder");
        }
        let modified = |when: std::time::SystemTime| {
            let paths = [lock.join("holder"), lock.clone()];
            for path in paths.iter().filter(|path| path.exists()) {
                let file = fs::File::open(path).expect("open");
                file.set_modified(when).expect("date");
            }
        };
        // Just made: another run may be about to write its token.
        let out = lab.run(&unlock);
        assert_exit(&out, 1);
        let doc = json(&out);
        assert_eq!(doc["error"]["code"], "site_locked", "{holder:?}");
        let message = doc["error"]["message"].as_str().expect("a message");
        assert!(
            message.ends_with(
                ": it has no valid token, and is very recent or cannot be checked: another run \
                 may be taking it; try again later; if it stays like this, remove it by hand"
            ),
            "{message}"
        );
        assert_eq!(
            doc["notices"],
            serde_json::json!([{"kind": "lock_holder", "message": held}])
        );
        assert!(lock.exists(), "{holder:?}");

        modified(std::time::SystemTime::now() - 3 * minute);
        let out = lab.run(&unlock);
        assert_exit(&out, 0);
        assert_eq!(
            json(&out),
            serde_json::json!({"schema": 1, "ok": true, "site": "lab", "outcome": "removed",
                "holder": held})
        );
        assert!(lab.tmp_entries().is_empty(), "{:?}", lab.tmp_entries());
    }
}

#[test]
fn site_unlock_refuses_a_lock_whose_token_it_cannot_read_before_asking() {
    let Some(lab) = Lab::new() else { return };
    lab.lifecycle_site("akismet active\n");
    let lock = lab.lock_dir();
    let holder = lock.join("holder");
    let token = format!("token={}\n", "a".repeat(32));
    fs::create_dir(&lock).expect("lock");
    // Below the lines that are shown, or in a file nobody can read.
    fs::write(&holder, format!("{}{token}", "x=y\n".repeat(8))).expect("holder");
    let refused = || {
        // No terminal and no `-y`, but that is not why.
        let out = lab.run(&["site", "unlock", "lab", "--json"]);
        assert_exit(&out, 1);
        let doc = json(&out);
        assert_eq!(doc["error"]["code"], "site_locked", "{doc}");
        let expected = format!(
            "cannot remove the site lock '{}': no token could be read from its holder, so it may \
             be a live run's; the next run removes it once it is 30 minutes old, or remove it by \
             hand",
            lock.display()
        );
        assert_eq!(doc["error"]["message"], expected);
        assert_eq!(doc["notices"][0]["kind"], "lock_holder", "{doc}");
        assert!(holder.exists());
    };
    refused();
    if id("-u") != "0" {
        fs::write(&holder, token).expect("holder");
        set_mode(&holder, 0o000);
        refused();
    }
}

// ── questions nobody can see ─────────────────────────────────────────────

/// Every command that asks, each of which has something to ask about in an
/// [`asking_lab`], whose directory is `<LAB>`; the last two ask after a failed
/// test.
const ASKING: [&str; 10] = [
    "uninstall",
    "group remove g",
    "site remove lab",
    "server remove lab --cascade",
    "cache clear",
    "site unlock lab",
    "wp uninstall -s lab akismet --lock-wait 0",
    "wp run -s lab --lock-wait 0 -- option update a b",
    "server add new --host lab.test --ssh-config <LAB>/refused",
    "site add new --server lab --path /nope",
];

/// A lab with an installed apvm, a group, a cached release, an active plugin,
/// a site lock, and an ssh_config `refused`, with which every connection is.
fn asking_lab() -> Option<Lab> {
    let lab = Lab::new()?;
    lab.sandbox.installed_copy();
    lab.ssh_config("refused", "#fake-ssh: fail refused\n");
    lab.lifecycle_site("akismet active\n");
    assert_exit(&lab.run(&["group", "add", "g", "lab"]), 0);
    fs::create_dir(lab.lock_dir()).expect("lock");
    let holder = format!("token={}\n", "a".repeat(32));
    fs::write(lab.lock_dir().join("holder"), holder).expect("holder");
    let zip = lab.path("imagify.zip");
    fs::write(&zip, "zip").expect("zip");
    let file = SourceArtifact {
        variant_id: None,
        path: zip,
        target_name: "imagify.zip".into(),
    };
    let stored = cache(&lab).store_release(&ReleaseMetadata::new("imagify", "2.2"), &[file]);
    stored.expect("cached release");
    Some(lab)
}

/// The cache of `lab`, made if needed.
fn cache(lab: &Lab) -> ArtifactStore {
    ArtifactStore::open(lab.sandbox.cache_env_dir()).expect("cache")
}

/// The apvm installed in `lab`, a copy: `uninstall` deletes the binary it runs
/// from, so that is never the one of the build.
fn installed(lab: &Lab) -> PathBuf {
    lab.sandbox.home().join(".apvm/bin/apvm")
}

/// What the commands of [`ASKING`] could change: whether apvm is installed,
/// the inventory, the site's plugins, whether its lock is there, and how many
/// releases are cached.
fn world(lab: &Lab) -> (bool, String, String, bool, u64) {
    (
        installed(lab).exists(),
        lab.inventory_text(),
        lab.wp_plugins(),
        lab.lock_dir().join("holder").exists(),
        cache(lab).usage().expect("usage").release_count,
    )
}

/// Run the [`installed`] apvm with `args` on `terminal`, its stderr there too
/// when `shown` ([`Terminal::run`]).
fn run_on(lab: &Lab, terminal: &Terminal, args: &[&str], shown: bool) -> std::process::Output {
    let mut command = lab.sandbox.command_for(&installed(lab));
    command.args(args);
    terminal.run(command, shown)
}

#[test]
fn with_json_a_question_nobody_can_see_is_refused_and_nothing_done() {
    for command in ASKING {
        let Some(lab) = asking_lab() else { return };
        let terminal = Terminal::with(b"y\n");
        let command = command.replace("<LAB>", &lab.base.display().to_string());
        let args: Vec<&str> = command.split(' ').collect();
        let before = world(&lab);
        let out = run_on(&lab, &terminal, &[&["--json"], &args[..]].concat(), false);
        // One site's `wp run` never exits with a status WP-CLI could have.
        assert_exit(
            &out,
            if command.starts_with("wp run") {
                255
            } else {
                1
            },
        );
        let doc = json(&out);
        assert_eq!(doc.get("aborted"), None, "{command}: nobody declined");
        let err = stderr(&out);
        let (message, reason, remedy) = if args.get(1) == Some(&"add") {
            // The test is told as it is without a terminal on stdin.
            assert_eq!(doc["added"], false, "{command}");
            assert!(doc["test"]["error"]["code"].is_string(), "{command}");
            let unanswerable = lab.run(&[&["--json"], &args[..]].concat());
            assert_exit(&unanswerable, 1);
            assert_eq!(doc, json(&unanswerable), "{command}");
            (&*err, "stderr is not a terminal", "--no-test")
        } else {
            assert_eq!(doc["error"]["code"], "confirmation_required", "{command}");
            let message = doc["error"]["message"].as_str().expect("a message");
            (message, "stderr, where it is asked, is not a", "-y (--yes)")
        };
        assert!(message.contains(reason), "{command}: {message}");
        assert!(message.contains(remedy), "{command}: {message}");
        assert!(!err.contains("[y/N]"), "{command} asked: {err}");
        for declined in ["Aborted", "cancelled"] {
            assert!(!err.contains(declined), "{command}: {err}");
        }
        assert_eq!(world(&lab), before, "{command} changed something");

        // Text asks as ever, and takes the answer typed.
        let out = run_on(&lab, &terminal, &args, false);
        assert!(
            stderr(&out).contains("[y/N]"),
            "{command}: {}",
            stderr(&out)
        );
        // (The lock is busy for these two.)
        if !command.contains("--lock-wait") {
            assert_exit(&out, 0);
            assert_ne!(world(&lab), before, "{command} took no answer");
        }
    }
}

#[test]
fn with_json_a_question_is_asked_when_it_can_be_seen() {
    for command in ["group remove g", "cache clear", "uninstall"] {
        for accepted in [true, false] {
            let Some(lab) = asking_lab() else { return };
            let terminal = Terminal::with(if accepted { b"y\n" } else { b"n\n" });
            let before = world(&lab);
            let args: Vec<&str> = command.split(' ').chain(["--json"]).collect();
            let out = run_on(&lab, &terminal, &args, true);
            assert_exit(&out, 0);
            let doc = json(&out);
            let case = format!("{command}, {accepted}: {doc}");
            assert!(doc["error"].is_null(), "{case}");
            assert_eq!(doc["aborted"] == true, !accepted, "{case}");
            assert_eq!(world(&lab) != before, accepted, "{case}");
            let told = terminal.told();
            assert!(told.contains("[y/N]"), "{case}: {told}");
        }
    }
}

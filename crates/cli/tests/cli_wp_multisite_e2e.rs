//! `apvm wp` on a multisite (plan §6.11, P10.2) against the E2E harness's
//! real subdirectory network `multi` (sites `/` and `/sub1/`, blog 2),
//! through the real binary and the system ssh client, as login `deploy`:
//!
//! - `wp activate` of a network-only plugin (`Network: true`) without
//!   `--network` network-activates it (read from the site's headers);
//! - `wp uninstall` of a plugin active only on `sub1` shows and runs a
//!   deactivation there (`--url`) before the uninstall; the files and
//!   `sub1`'s activation are gone;
//! - `wp activate --network` over a site activation widens it; activating
//!   BackWPup pro's slug while free's is network-active (hand-written
//!   stand-ins under BackWPup's slugs) asks `network_switch` (refused
//!   without a terminal), its note says free goes off network-wide on
//!   every site (or names `sub1` when it activated free on its own and
//!   keeps it), and `-y` applies it;
//! - `wp install --zip … --activate --network` over a plugin active on the
//!   main site alone widens it network-wide, with `replace` and with
//!   `reinstall`;
//! - a reinstall from a network-only build (BackWPup free's latest stable
//!   release, `Network: true`) of a plugin active on the main site alone
//!   asks again once the build is bound: without a terminal it is refused
//!   at the first question (`confirmation_required`, nothing built); on a
//!   terminal (a pty from `script`) the second question names
//!   `re-activates a plugin network-wide`, and `n` changes nothing; `-y`
//!   applies it, the plugin then network-active. Also gated by
//!   `APVM_E2E_BUILD=1` and a `GITHUB_TOKEN` or `GH_TOKEN` (the repository
//!   is private).
//!
//! Gated like `cli_wp_e2e.rs` (`APVM_E2E_SITES=1`, `eval "$(tests/e2e/
//! sites/harness.sh env)"`). Each test resets `multi` before and after
//! (also when it fails). Unix only.
#![cfg(unix)]

mod common;
#[path = "common/harness.rs"]
mod harness;

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Output, Stdio};

use common::{APVM, assert_exit, stderr, stdout};
use harness::{Harness, Lab, json};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// `multi`'s plugins directory.
const PLUGINS: &str = "/var/www/multi/wp-content/plugins";

/// WP-CLI on `multi` as its owner, for setup and checks.
const WP: &str = "cd / && sudo -u www-data wp --path=/var/www/multi --skip-plugins --skip-themes";

/// `sub1`'s URL (blog 2).
const SUB1: &str = "http://multi.test/sub1/";

/// Held by each test for its whole run: they change and reset `multi`.
static MULTI_IN_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take [`MULTI_IN_USE`] (a failed test poisons it; `multi` is reset
/// anyway).
fn multi_lock() -> std::sync::MutexGuard<'static, ()> {
    MULTI_IN_USE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Resets `multi` when dropped, so a failed test does not cascade.
struct Reset;

impl Drop for Reset {
    /// `harness.sh reset multi` (a failure is ignored).
    fn drop(&mut self) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh");
        let _ = std::process::Command::new(script)
            .args(["reset", "multi"])
            .status();
    }
}

/// Run `command` as root on the target; it must succeed. Its trimmed
/// stdout.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `command` - Shell text for root
fn root(harness: &Harness, command: &str) -> String {
    let out = harness.root(command);
    assert!(out.status.success(), "{command}: {}", stderr(&out));
    stdout(&out).trim().to_string()
}

/// Write plugin `slug` (`Version: 1.0.0`, network-only when `network`)
/// into `multi`, owned by `www-data`.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `slug` - The folder and main file name
/// * `network` - Write `Network: true`
fn install(harness: &Harness, slug: &str, network: bool) {
    let header = if network { "Network: true\\n" } else { "" };
    root(
        harness,
        &format!(
            "cd {PLUGINS} && mkdir {slug} && printf '<?php\\n/*\\nPlugin Name: {slug}\\n\
             Version: 1.0.0\\n{header}*/\\n' > {slug}/{slug}.php && chown -R www-data:www-data {slug}"
        ),
    );
}

/// A lab whose inventory also has site `multi` (`http://multi.test`).
///
/// # Arguments
///
/// * `harness` - The harness
fn multi_lab(harness: &Harness) -> Lab {
    let lab = Lab::new(harness, true);
    let out = lab.run(&[
        "site",
        "add",
        "multi",
        "--server",
        "deploy",
        "--path",
        "/var/www/multi",
        "--url",
        "http://multi.test",
        "--no-test",
    ]);
    assert_exit(&out, 0);
    lab
}

#[test]
fn network_only_activation_and_subsite_cleanup_on_a_multisite() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _multi = multi_lock();
    harness.reset(&["multi"]);
    let _reset = Reset;
    install(&harness, "apvm-ms-net", true);
    install(&harness, "apvm-ms-site", false);
    root(
        &harness,
        &format!("{WP} --url={SUB1} plugin activate apvm-ms-site"),
    );
    let lab = multi_lab(&harness);
    // A network-only plugin, no `--network`: activated network-wide.
    let out = lab.run(&["wp", "activate", "apvm-ms-net", "-s", "multi", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["ok"], true, "{doc}\n{}", stderr(&out));
    let network = root(
        &harness,
        &format!("{WP} site option get active_sitewide_plugins --format=json"),
    );
    // JSON escapes the slash.
    assert!(
        network.contains(r"apvm-ms-net\/apvm-ms-net.php"),
        "{network}"
    );
    // A plugin active on sub1 alone: deactivated there first, then removed.
    let args = ["wp", "uninstall", "apvm-ms-site", "-s", "multi"];
    let dry: Vec<&str> = args.iter().copied().chain(["--dry-run"]).collect();
    let out = lab.run(&dry);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(&format!("deactivate on site 2 ({SUB1}) → ")),
        "{text}"
    );
    let applied: Vec<&str> = args.iter().copied().chain(["-y", "--json"]).collect();
    let out = lab.run(&applied);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["ok"], true, "{doc}\n{}", stderr(&out));
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["outcome"], "done", "{doc}");
    let steps = item["steps_done"].as_array().expect("steps_done");
    let index = |action: &str| {
        steps
            .iter()
            .position(|step| step["action"] == action)
            .unwrap_or_else(|| panic!("no {action}: {item}"))
    };
    assert_eq!(
        steps[index("deactivate_subsite")]["command"],
        format!("wp --url={SUB1} plugin deactivate apvm-ms-site"),
        "{item}"
    );
    assert!(index("deactivate_subsite") < index("uninstall"), "{item}");
    // Cleaned up: the files, and sub1's own activation.
    assert_eq!(
        root(
            &harness,
            &format!("test -e {PLUGINS}/apvm-ms-site && echo left || echo gone")
        ),
        "gone"
    );
    let sub1 = root(
        &harness,
        &format!("{WP} --url={SUB1} option get active_plugins --format=json"),
    );
    assert!(!sub1.contains("apvm-ms-site"), "{sub1}");
}

#[test]
fn network_widening_and_a_network_wide_switch_on_a_multisite() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _multi = multi_lock();
    harness.reset(&["multi"]);
    let _reset = Reset;
    install(&harness, "apvm-ms-site", false);
    install(&harness, "backwpup", false);
    install(&harness, "backwpup-pro", false);
    root(
        &harness,
        &format!("{WP} plugin activate apvm-ms-site && {WP} plugin activate backwpup --network"),
    );
    let lab = multi_lab(&harness);
    // `--network` over the main site's activation: network-wide now.
    let out = lab.run(&[
        "wp",
        "activate",
        "apvm-ms-site",
        "-s",
        "multi",
        "--network",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["sites"][0]["items"][0]["outcome"], "done", "{doc}");
    let network = root(
        &harness,
        &format!("{WP} site option get active_sitewide_plugins --format=json"),
    );
    assert!(
        network.contains(r"apvm-ms-site\/apvm-ms-site.php"),
        "{network}"
    );
    // Pro on this site while free is network-active: free goes off on
    // every site, which asks `network_switch`.
    let args = ["wp", "activate", "backwpup-pro", "-s", "multi"];
    let dry: Vec<&str> = args
        .iter()
        .copied()
        .chain(["--dry-run", "--json"])
        .collect();
    let out = lab.run(&dry);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(
        doc["confirmation"],
        serde_json::json!(["network_switch"]),
        "{doc}"
    );
    let item = &doc["sites"][0]["items"][0];
    let note = item["notes"][0]["message"].as_str().unwrap_or_default();
    assert!(
        note.starts_with("backwpup is switched off first, network-wide on every site"),
        "{item}"
    );
    assert_eq!(
        item["steps"][0]["text"], "switch off backwpup (network)",
        "{item}"
    );
    // No terminal, no -y: refused, nothing changed.
    let out = lab.run(&args);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("switches a sibling off beyond this site"),
        "{}",
        stderr(&out)
    );
    let applied: Vec<&str> = args.iter().copied().chain(["-y", "--json"]).collect();
    let out = lab.run(&applied);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["ok"], true, "{doc}\n{}", stderr(&out));
    let plugins = root(
        &harness,
        &format!("{WP} plugin list --fields=name,status --format=csv"),
    );
    assert!(plugins.contains("backwpup,inactive"), "{plugins}");
    assert!(plugins.contains("backwpup-pro,active"), "{plugins}");
    // Free network-active again, and on its own on sub1: the network
    // deactivation leaves sub1's activation, which the note names.
    root(
        &harness,
        &format!(
            "{WP} plugin deactivate backwpup-pro && {WP} --url={SUB1} plugin activate backwpup \
             && {WP} plugin activate backwpup --network"
        ),
    );
    let out = lab.run(&dry);
    assert_exit(&out, 0);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    let note = item["notes"][0]["message"].as_str().unwrap_or_default();
    assert!(
        note.starts_with(
            "backwpup is switched off first, network-wide but not on site 2 of the network, \
             which activated it on its own and keeps it"
        ),
        "{item}"
    );
}

/// A zip of plugin `slug` at `version` in `dir`; its path.
///
/// # Arguments
///
/// * `dir` - Where the zip is written
/// * `slug` - The folder and main file name
/// * `version` - Its `Version` header
fn plugin_zip(dir: &Path, slug: &str, version: &str) -> String {
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let main = format!("<?php\n/*\nPlugin Name: {slug}\nVersion: {version}\n*/\n");
    writer
        .start_file(format!("{slug}/{slug}.php"), SimpleFileOptions::default())
        .expect("entry");
    writer.write_all(main.as_bytes()).expect("content");
    let path = dir.join(format!("{slug}.zip"));
    std::fs::write(&path, writer.finish().expect("zip").into_inner()).expect("write");
    path.display().to_string()
}

#[test]
fn install_network_widens_a_site_activation_on_replace_and_reinstall() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _multi = multi_lock();
    harness.reset(&["multi"]);
    let _reset = Reset;
    install(&harness, "apvm-ms-site", false);
    let lab = multi_lab(&harness);
    let dir = tempfile::tempdir().expect("zips");
    let zip = plugin_zip(dir.path(), "apvm-ms-site", "1.0.1");
    let sitewide = format!("{WP} site option get active_sitewide_plugins --format=json");
    for policy in ["replace", "reinstall"] {
        // Active on the main site alone.
        root(
            &harness,
            &format!(
                "{WP} plugin deactivate apvm-ms-site --network >/dev/null 2>&1; \
                 {WP} plugin activate apvm-ms-site"
            ),
        );
        assert!(
            !root(&harness, &sitewide).contains("apvm-ms-site"),
            "{policy}"
        );
        let args = [
            "wp",
            "install",
            "-s",
            "multi",
            "--zip",
            zip.as_str(),
            "--if-installed",
            policy,
            "--activate",
            "--network",
            "-y",
            "--json",
        ];
        let out = lab.run(&args);
        assert_exit(&out, 0);
        let doc = json(&out);
        assert_eq!(doc["ok"], true, "{policy}: {doc}\n{}", stderr(&out));
        let network = root(&harness, &sitewide);
        assert!(
            network.contains(r"apvm-ms-site\/apvm-ms-site.php"),
            "{policy}: {network}"
        );
    }
}

/// The GitHub token a release download of the private BackWPup repository
/// needs, when the network build E2E is enabled (`APVM_E2E_BUILD=1`).
fn build_token() -> Option<std::ffi::OsString> {
    if std::env::var("APVM_E2E_BUILD").as_deref() != Ok("1") {
        eprintln!("skipped: set APVM_E2E_BUILD=1 for the network build E2E");
        return None;
    }
    let token = std::env::var_os("GITHUB_TOKEN").or_else(|| std::env::var_os("GH_TOKEN"));
    if token.is_none() {
        eprintln!("skipped: the BackWPup release needs GITHUB_TOKEN or GH_TOKEN");
    }
    token
}

/// `text` quoted for a POSIX shell.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Run `apvm <args>` in `lab` on a terminal (a pty from `script`), typing
/// `input`; the pty's output (stdout and stderr together, `\r\n` lines).
///
/// # Arguments
///
/// * `lab` - The lab
/// * `args` - The arguments
/// * `env` - Extra environment
/// * `input` - What is typed
fn run_on_terminal(lab: &Lab, args: &[&str], env: &[(&str, &OsStr)], input: &str) -> Output {
    let mut command = lab.sandbox.command_for(Path::new("/usr/bin/script"));
    if cfg!(target_os = "macos") {
        command.args(["-q", "/dev/null", APVM]).args(args);
    } else {
        let line: Vec<String> = std::iter::once(APVM)
            .chain(args.iter().copied())
            .map(quoted)
            .collect();
        command.args(["-qec", &line.join(" "), "/dev/null"]);
    }
    let mut child = command
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("script runs");
    // Kept open until the program ends: `script` may end the session at
    // the end of its input.
    let mut typed = child.stdin.take().expect("stdin");
    common::write_input(&mut typed, input.as_bytes());
    typed.flush().expect("flush");
    let out = child.wait_with_output().expect("script ends");
    drop(typed);
    out
}

#[test]
fn a_network_only_build_asks_again_once_bound() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let Some(token) = build_token() else {
        return;
    };
    let _multi = multi_lock();
    harness.reset(&["multi"]);
    let _reset = Reset;
    // BackWPup (not network-only here) active on the main site alone.
    install(&harness, "backwpup", false);
    root(&harness, &format!("{WP} plugin activate backwpup"));
    let status = |harness: &Harness| {
        let field = |name: &str| root(harness, &format!("{WP} plugin get backwpup --field={name}"));
        (field("status"), field("version"))
    };
    let before = ("active".to_string(), "1.0.0".to_string());
    assert_eq!(status(&harness), before);
    let lab = multi_lab(&harness);
    let env = [("GITHUB_TOKEN", token.as_os_str())];
    let args = [
        "wp",
        "install",
        "-s",
        "multi",
        "backwpup",
        "release:latest-stable",
        "--variants",
        "free",
        "--if-installed",
        "reinstall",
    ];
    // No terminal: refused at the first question (the reinstall's own
    // reason), before anything is built.
    let json_args: Vec<&str> = args.iter().copied().chain(["--json"]).collect();
    let out = lab.sandbox.run_with_env(&json_args, &env);
    assert_exit(&out, 1);
    assert_eq!(json(&out)["error"]["code"], "confirmation_required");
    assert!(!stdout(&out).contains("Build complete"), "nothing built");
    // A terminal: yes, then the bound plan restores network-wide and asks
    // again; no changes nothing.
    let out = run_on_terminal(&lab, &args, &env, "y\nn\n");
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(out.status.success(), "{text}");
    assert!(text.contains("Build complete: "), "{text}");
    assert!(
        text.contains("The plan changed once its packages were ready ("),
        "{text}"
    );
    assert!(
        text.contains("re-activates a plugin network-wide)? [y/N]"),
        "{text}"
    );
    assert!(text.contains("re-activate (network)"), "{text}");
    assert!(text.contains("Aborted. Nothing changed."), "{text}");
    assert_eq!(status(&harness), before);
    // -y: applied, network-active from the release.
    let yes: Vec<&str> = args.iter().copied().chain(["-y"]).collect();
    let out = lab.sandbox.run_with_env(&yes, &env);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("done"), "{text}\n{}", stderr(&out));
    let (status, version) = status(&harness);
    assert_eq!(status, "active-network");
    assert_ne!(version, "1.0.0", "the release's version");
}

//! `apvm wp run` (plan P9.2) against the E2E harness's real WordPress,
//! WP-CLI, sudo and OpenSSH (`tests/e2e/sites/`), through the real binary
//! and the system ssh client: one site's output and WP-CLI's exit status
//! passed through, a may-write command refused without a terminal and run
//! with `-y` (its PHP arriving verbatim), several sites' blocks and
//! `--json`, refused arguments.
//!
//! Gated like `cli_wp_e2e.rs` (`APVM_E2E_SITES=1`, `eval "$(tests/e2e/
//! sites/harness.sh env)"`). The tests run one at a time; each starts and
//! ends with `harness.sh reset single ftpsite` (also when it fails). Unix
//! only.
#![cfg(unix)]

mod common;
#[path = "common/harness.rs"]
mod harness;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, PoisonError};

use common::{assert_exit, stderr, stdout};
use harness::{Harness, Lab, json};

/// One test at a time: they share the harness's sites.
static SERIAL: Mutex<()> = Mutex::new(());

/// The sites the tests touch.
const SITES: [&str; 2] = ["single", "ftpsite"];

/// The harness and a lab reaching it, its sites reset, for one test;
/// resets them again when dropped.
struct Run {
    /// The harness.
    harness: Harness,
    /// The sandbox and its inventory.
    lab: Lab,
    /// Holds the other tests off.
    _serial: MutexGuard<'static, ()>,
}

impl Run {
    /// The harness with its sites reset, or `None` when the E2E tests are
    /// off.
    fn new() -> Option<Self> {
        let harness = Harness::get()?;
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        harness.reset(&SITES);
        let lab = Lab::new(&harness, true);
        Some(Self {
            harness,
            lab,
            _serial: serial,
        })
    }

    /// Run `apvm wp run <args>` (empty stdin: no terminal).
    fn wp_run(&self, args: &[&str]) -> Output {
        let mut all = vec!["wp", "run"];
        all.extend_from_slice(args);
        self.lab.run(&all)
    }
}

impl Drop for Run {
    /// Reset the sites, ignoring a failure (a failed test must not
    /// cascade).
    fn drop(&mut self) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh");
        let _ = Command::new(script).arg("reset").args(SITES).status();
    }
}

#[test]
fn one_site_passes_wp_clis_output_through_raw() {
    let Some(run) = Run::new() else { return };
    let out = run.wp_run(&["-s", "single", "--", "option", "get", "siteurl"]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "http://single.test\n");
    // Nothing of apvm's on a captured stderr: no progress, no warning.
    assert_eq!(stderr(&out), "", "stderr");
}

#[test]
fn one_site_exits_with_wp_clis_status() {
    let Some(run) = Run::new() else { return };
    let inactive = run.wp_run(&["-s", "single", "--", "plugin", "is-active", "hello"]);
    assert_exit(&inactive, 1);
    assert_eq!(stdout(&inactive), "");
    let activate = run.harness.root(
        "install -d -o www-data -g www-data -m 0700 /tmp/apvm-e2e-wp && \
         runuser -u www-data -g www-data -- env HOME=/tmp/apvm-e2e-wp \
         wp --path=/var/www/single plugin activate hello",
    );
    assert!(activate.status.success(), "{}", stderr(&activate));
    let active = run.wp_run(&["-s", "single", "--", "plugin", "is-active", "hello"]);
    assert_exit(&active, 0);
    // WP-CLI's own error and status, as it printed them.
    let missing = run.wp_run(&["-s", "single", "--", "plugin", "get", "no-such-plugin"]);
    assert_exit(&missing, 1);
    assert!(
        stderr(&missing).starts_with("Error: "),
        "{}",
        stderr(&missing)
    );
    assert!(
        !stderr(&missing).contains("Error: Error"),
        "apvm adds nothing"
    );
}

#[test]
fn eval_needs_yes_without_a_terminal_and_its_php_arrives_verbatim() {
    let Some(run) = Run::new() else { return };
    // A backslash, a newline, quotes and shell syntax: only PHP reads them.
    let php = "echo 'a\\b $(id) `x` ;|&', \"\\n\";\necho \"ok\";";
    let refused = run.wp_run(&["-s", "single", "--", "eval", php]);
    assert_exit(&refused, 255);
    assert_eq!(stdout(&refused), "");
    assert!(
        stderr(&refused).contains("runs arbitrary PHP") && stderr(&refused).contains("pass -y"),
        "{}",
        stderr(&refused)
    );
    let out = run.wp_run(&["-s", "single", "-y", "--", "eval", php]);
    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "a\\b $(id) `x` ;|&\nok");
}

#[test]
fn refused_arguments_exit_255_on_one_site_and_1_on_several() {
    let Some(run) = Run::new() else { return };
    let one = run.wp_run(&[
        "-s",
        "single",
        "--",
        "plugin",
        "list",
        "--require=/tmp/x.php",
    ]);
    assert_exit(&one, 255);
    assert!(
        stderr(&one).contains("<WP-CLI ARGS>[2]"),
        "{}",
        stderr(&one)
    );
    let several = run.wp_run(&["-g", "qa", "--", "shell"]);
    assert_exit(&several, 1);
    // Over Linux's per-argument limit the remote exec would fail (126,
    // read as WP-CLI's): refused instead. The longest allowed one runs.
    let over = "a".repeat(131_072);
    let refused = run.wp_run(&["-s", "single", "--", "option", "get", &over]);
    assert_exit(&refused, 255);
    assert!(stderr(&refused).contains("<WP-CLI ARGS>[2]: argument 2 is 131072 bytes"));
    let longest = "a".repeat(131_071);
    let ran = run.wp_run(&["-s", "single", "--", "option", "get", &longest]);
    assert_exit(&ran, 1);
    assert!(
        stderr(&ran).starts_with("Error: Could not get '"),
        "WP-CLI ran"
    );
}

#[test]
fn several_sites_print_a_block_each_and_json() {
    let Some(run) = Run::new() else { return };
    let text = run.wp_run(&["-g", "qa", "--", "option", "get", "siteurl"]);
    assert_exit(&text, 0);
    let out = stdout(&text);
    assert!(out.contains("── single · exit 0 · as "), "{out}");
    assert!(out.contains("  | http://single.test\n"), "{out}");
    assert!(out.contains("── ftpsite · exit 0"), "{out}");
    assert!(out.contains("  | http://ftpsite.test\n"), "{out}");
    assert!(out.contains("2 exited 0."), "{out}");

    let doc = json(&run.wp_run(&["-g", "qa", "--json", "--", "plugin", "is-active", "hello"]));
    assert_eq!(doc["exit"], 1);
    assert_eq!(doc["classification"], "read-only");
    for (index, site) in SITES.iter().enumerate() {
        assert_eq!(doc["sites"][index]["site"], *site);
        assert_eq!(doc["sites"][index]["exit"], 1);
        assert_eq!(doc["sites"][index]["error"], serde_json::Value::Null);
    }
}

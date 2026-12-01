//! `apvm wp run` (plan P9.2) against the E2E harness's real WordPress,
//! WP-CLI, sudo and OpenSSH (`tests/e2e/sites/`), through the real binary
//! and the system ssh client: one site's output and WP-CLI's exit status
//! passed through, a may-write command refused without a terminal and run
//! with `-y` (its PHP arriving verbatim), several sites' blocks and
//! `--json`, refused arguments, arguments too long for the remote command.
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

    /// How many run logs the sandbox's `~/.apvm/logs/sites` holds (one per
    /// command that reached its sites).
    fn run_logs(&self) -> usize {
        let dir = self.lab.sandbox.home().join(".apvm/logs/sites");
        std::fs::read_dir(dir).map_or(0, Iterator::count)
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
}

/// Arguments too long for the remote command (whose `exec` would fail
/// with 126, read as WP-CLI's status) are refused before any site is
/// reached: 255 on one site, 1 on several, `invalid_input`, no run log.
/// The longest argument the remote command takes reaches WP-CLI.
///
/// Which refusal the local binary can be handed depends on the local
/// kernel: Linux execs no argument of 131072 bytes (`MAX_ARG_STRLEN`) but
/// about 2 MiB in all (`ARG_MAX`, a quarter of the 8 MiB stack); macOS
/// takes any one argument but only 1 MiB in all. Each OS checks the one
/// it can deliver ([`too_long`]); the library's and the CLI's unit tests
/// check both.
#[test]
fn arguments_too_long_for_the_remote_command_reach_no_site() {
    let Some(run) = Run::new() else { return };
    let (args, message) = too_long();
    for (targets, exit) in [(["-s", "single"], 255), (["-g", "qa"], 1)] {
        let mut all = targets.to_vec();
        all.extend(["--json", "--", "option", "get"]);
        all.extend(args.iter().map(String::as_str));
        let refused = run.wp_run(&all);
        assert_exit(&refused, exit);
        let doc = json(&refused);
        assert_eq!(doc["error"]["code"], "invalid_input", "{doc}");
        let text = doc["error"]["message"].as_str().unwrap_or_default();
        assert!(text.contains(message), "{text}");
        assert!(text.len() < 300, "the arguments are not quoted back");
    }
    assert_eq!(run.run_logs(), 0, "no site was reached");
    let longest = "a".repeat(LONGEST_ARG);
    let ran = run.wp_run(&["-s", "single", "--", "option", "get", &longest]);
    assert_exit(&ran, 1);
    assert!(
        stderr(&ran).starts_with("Error: Could not get '"),
        "WP-CLI ran"
    );
    assert_eq!(run.run_logs(), 1, "a run that reaches a site is logged");
}

/// The longest argument a Linux `exec` takes, in bytes
/// (`MAX_ARG_STRLEN` less the final NUL).
const LONGEST_ARG: usize = 131_071;

/// Linux: arguments that each fit one remote argument but together are
/// over the 1 MiB apvm allows one remote command, and the expected
/// message.
#[cfg(target_os = "linux")]
fn too_long() -> (Vec<String>, &'static str) {
    // "option" + "get" + 9 × 131071 bytes.
    let args = vec!["a".repeat(LONGEST_ARG); 9];
    (
        args,
        "<WP-CLI ARGS>: the arguments are 1179648 bytes together",
    )
}

/// Other Unixes (macOS): one argument a byte over the remote limit, and
/// the expected message.
#[cfg(not(target_os = "linux"))]
fn too_long() -> (Vec<String>, &'static str) {
    let args = vec!["a".repeat(LONGEST_ARG + 1)];
    (args, "<WP-CLI ARGS>[2]: argument 2 is 131072 bytes")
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

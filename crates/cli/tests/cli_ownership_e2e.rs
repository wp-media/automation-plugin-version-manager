//! `apvm wp ownership [--fix]`, `apvm wp status --ownership` and `apvm
//! site unlock` (plan P7.4) against the E2E harness's real server
//! (`tests/e2e/sites/`), through the real binary and the system ssh
//! client, as login `deploy` (whose sudoers still grants root `chown`, so
//! the tests prove apvm never uses it: every test reads sudo's log, which
//! must grow, and every root entry must be `stat`):
//!
//! - `ftpsite` (identity `ftpuser`): an FTP-style tree (`umask 0022`) is
//!   reported without `--fix`, then repaired to `ftpuser:www-data` + group
//!   bits + setgid without root; `--dry-run` changes nothing;
//! - `single` (identity `www-data`): a foreign owner is
//!   `ownership_unfixable` whatever `--fix` and the policy (`mirror`,
//!   `mirror-root` said to act as `mirror`), with the gated administrator
//!   command and its precaution, nothing changed;
//! - `wp status --ownership`: owned met, foreign not met (exit 1), policy
//!   `off` undetermined (exit 3), text and `--json`;
//! - `site unlock`: the holder shown, refused without `-y` and a terminal,
//!   then removed by token; another account's entry is left alone, refused
//!   before any question.
//!
//! Gated like `cli_wp_e2e.rs` (`APVM_E2E_SITES=1`, `eval "$(tests/e2e/
//! sites/harness.sh env)"`). Tests run one at a time; each resets the
//! sites it changes before and after (also when it fails). Unix only.
#![cfg(unix)]

mod common;
#[path = "common/harness.rs"]
mod harness;

use std::sync::{Mutex, MutexGuard, PoisonError};

use common::{assert_exit, stderr, stdout};
use harness::{Harness, Lab, json};

/// One test at a time: they change the sites.
static SERIAL: Mutex<()> = Mutex::new(());

/// The test plugin's slug.
const SLUG: &str = "apvm-own";

/// A harness site's plugins directory.
///
/// # Arguments
///
/// * `site` - `single` or `ftpsite`
fn plugins(site: &str) -> &'static str {
    match site {
        "single" => "/var/www/single/wp-content/plugins",
        "ftpsite" => "/home/ftpuser/public_html/wp-content/plugins",
        other => panic!("unknown harness site {other}"),
    }
}

/// Shell text that writes plugin [`SLUG`] (a main file with headers and a
/// data file in `sub/`) in the current directory.
fn make_plugin() -> String {
    format!(
        "mkdir -p {SLUG}/sub && printf '<?php\\n/*\\nPlugin Name: Own\\nVersion: 1.0\\n*/\\n' \
         > {SLUG}/{SLUG}.php && printf 'x\\n' > {SLUG}/sub/data.txt"
    )
}

/// The harness and a lab reaching it, `sites` reset, for one test; resets
/// them again when dropped.
struct Run {
    /// The harness.
    harness: Harness,
    /// The sandbox and its inventory.
    lab: Lab,
    /// The sites to reset.
    sites: &'static [&'static str],
    /// sudo's log length when the test started.
    sudo_before: usize,
    /// Holds the other tests off.
    _serial: MutexGuard<'static, ()>,
}

impl Run {
    /// The run, or `None` when the E2E tests are off.
    ///
    /// # Arguments
    ///
    /// * `sites` - The harness sites the test changes
    fn new(sites: &'static [&'static str]) -> Option<Self> {
        let harness = Harness::get()?;
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        harness.reset(sites);
        let lab = Lab::new(&harness, true);
        let mut run = Self {
            harness,
            lab,
            sites,
            sudo_before: 0,
            _serial: serial,
        };
        run.sudo_before = run.sudo_log().len();
        Some(run)
    }

    /// Run `command` as root on the target; it must succeed.
    ///
    /// # Arguments
    ///
    /// * `command` - Shell text for the target's root shell
    fn root(&self, command: &str) -> String {
        let out = self.harness.root(command);
        assert!(out.status.success(), "{command}: {}", stderr(&out));
        stdout(&out).trim_end().to_string()
    }

    /// `stat -c '%U:%G %a'` of `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - An absolute path without single quotes
    fn owner(&self, path: &str) -> String {
        self.root(&format!("stat -c '%U:%G %a' -- '{path}'"))
    }

    /// sudo's log lines so far (one per entry).
    fn sudo_log(&self) -> Vec<String> {
        let log = self.root("cat /var/log/apvm-e2e-sudo.log 2>/dev/null || true");
        log.lines().map(str::to_string).collect()
    }

    /// sudo's log grew since the test started (apvm went through sudo),
    /// and nothing ran as root but `stat`.
    fn assert_root_ran_only_stat(&self) {
        let log = self.sudo_log();
        let new = log.get(self.sudo_before..).unwrap_or_default();
        assert!(!new.is_empty(), "sudo's log did not grow: is it written?");
        for line in new.iter().filter(|line| line.contains("USER=root")) {
            assert!(line.contains("COMMAND=/usr/bin/stat "), "root ran: {line}");
        }
    }

    /// Run `apvm <args>` in the lab.
    fn apvm(&self, args: &[&str]) -> std::process::Output {
        self.lab.run(args)
    }
}

impl Drop for Run {
    /// Reset the sites again (a failure only reported: a failed test must
    /// not cascade).
    fn drop(&mut self) {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/e2e/sites/harness.sh");
        let _ = std::process::Command::new(script)
            .arg("reset")
            .args(self.sites)
            .status();
    }
}

#[test]
fn an_ftp_style_tree_is_reported_then_repaired_without_root() {
    let Some(run) = Run::new(&["ftpsite"]) else {
        return;
    };
    let dir = plugins("ftpsite");
    let tree = format!("{dir}/{SLUG}");
    let stage = "/home/ftpuser/apvm-e2e-stage";
    // Made by ftpuser outside the setgid tree with umask 0022, moved in:
    // ftpuser:ftpuser, 0755/0644, no setgid.
    run.root(&format!(
        "runuser -u ftpuser -- sh -c \"umask 022 && mkdir -p {stage} && cd {stage} && {} && \
         mv {SLUG} '{dir}/'\" && rm -rf {stage}",
        make_plugin()
    ));
    assert!(run.owner(&tree).starts_with("ftpuser:ftpuser 755"));
    // Report only: group and bits listed, not repaired.
    let out = run.apvm(&["wp", "ownership", "-s", "ftpsite", SLUG]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("ownership_unfixable: the ownership of"),
        "{text}"
    );
    assert!(
        text.contains("      found: 4 entries not in gid "),
        "{text}"
    );
    assert!(text.contains("      not repaired: check only"), "{text}");
    assert!(
        text.contains("      run as root: chgrp -R -h -- +"),
        "{text}"
    );
    assert!(
        text.contains("      precaution: apvm never runs these as root; review them"),
        "{text}"
    );
    assert!(run.owner(&tree).starts_with("ftpuser:ftpuser 755"));
    // A dry run plans the repair and changes nothing.
    let out = run.apvm(&[
        "wp",
        "ownership",
        "-s",
        "ftpsite",
        SLUG,
        "--fix",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("repair ownership"),
        "{}",
        stdout(&out)
    );
    assert!(run.owner(&tree).starts_with("ftpuser:ftpuser 755"));
    // --fix: chgrp, then chmod, as ftpuser.
    let out = run.apvm(&["wp", "ownership", "-s", "ftpsite", SLUG, "--fix"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains(&format!("✓ ftpsite  {SLUG}  done")), "{text}");
    // Each repair as sent: as ftpuser (with the plugins directory's group).
    let sudo = "      repaired: sudo -n -u 'ftpuser' -g 'www-data' -- ";
    assert!(text.contains(&format!("{sudo}chgrp -R -h -- +")), "{text}");
    assert!(
        text.contains(&format!(
            "{sudo}find '{tree}' -type d -exec chmod g+rwxs {{}} +\n"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "{sudo}find '{tree}' -type f -exec chmod g+rw {{}} +\n"
        )),
        "{text}"
    );
    for (entry, mode) in [("", "2775"), ("/sub", "2775"), ("/sub/data.txt", "664")] {
        let path = format!("{tree}{entry}");
        assert_eq!(
            run.owner(&path),
            format!("ftpuser:www-data {mode}"),
            "{path}"
        );
    }
    // Again: nothing to repair.
    let out = run.apvm(&["wp", "ownership", "-s", "ftpsite", SLUG, "--fix", "--json"]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let owned = &doc["sites"][0]["items"][0]["ownership"];
    assert_eq!(owned["repairs"], serde_json::json!([]), "{doc}");
    assert_eq!(owned["commands"], serde_json::json!([]), "{doc}");
    run.assert_root_ran_only_stat();
}

#[test]
fn a_foreign_owner_gets_the_gated_command_and_the_precaution_never_a_root_chown() {
    let Some(run) = Run::new(&["single"]) else {
        return;
    };
    let dir = plugins("single");
    let tree = format!("{dir}/{SLUG}");
    run.root(&format!(
        "cd '{dir}' && {} && chown -R ftpuser:ftpuser {SLUG}",
        make_plugin()
    ));
    let gated = format!(
        "      run as root: l=$(find '{tree}' ! -type d -links +1 -print) && test -z \"$l\" && \
         chown -R -P -h -- +33:+33 '{tree}'\n"
    );
    for fix in [false, true] {
        let mut args = vec!["wp", "ownership", "-s", "single", SLUG];
        if fix {
            args.push("--fix");
        }
        let out = run.apvm(&args);
        assert_exit(&out, 1);
        let text = stdout(&out);
        assert!(
            text.contains(&format!("✗ single  {SLUG}  failed  ownership_unfixable: ")),
            "{text}"
        );
        assert!(
            text.contains("      found: 4 entries not owned by uid 33: "),
            "{text}"
        );
        assert!(text.contains(&gated), "{gated}\n---\n{text}");
        assert!(
            text.contains(
                "      precaution: apvm never runs this as root; review it, then run it as root \
                 only while no process of another account can write there: stop PHP-FPM or the \
                 web server, cron/WP-Cron, and FTP/SFTP sessions of the site's users\n"
            ),
            "{text}"
        );
        assert_eq!(text.contains("not repaired: check only"), !fix, "{text}");
        assert!(
            stderr(&out).contains("1 of 1 item not done"),
            "{}",
            stderr(&out)
        );
    }
    // mirror-root acts as mirror, and says so.
    let out = run.apvm(&["site", "edit", "single", "--ownership", "mirror-root"]);
    assert_exit(&out, 0);
    let out = run.apvm(&["wp", "ownership", "-s", "single", SLUG, "--fix", "--json"]);
    assert_exit(&out, 1);
    let doc = json(&out);
    let item = &doc["sites"][0]["items"][0];
    assert_eq!(item["code"], "ownership_unfixable", "{doc}");
    assert_eq!(item["ownership"]["mirror_root"], true, "{doc}");
    assert_eq!(item["ownership"]["repairs"], serde_json::json!([]), "{doc}");
    assert_eq!(item["ownership"]["findings"]["owner"]["count"], 4, "{doc}");
    assert!(
        item["ownership"]["precaution"]
            .as_str()
            .is_some_and(|text| text.contains("stop PHP-FPM")),
        "{doc}"
    );
    let out = run.apvm(&["wp", "ownership", "-s", "single", SLUG, "--fix"]);
    assert!(
        stdout(&out)
            .contains("      note: ownership 'mirror-root' is deprecated and acts as 'mirror'"),
        "{}",
        stdout(&out)
    );
    for entry in ["", "/sub", "/sub/data.txt"] {
        let path = format!("{tree}{entry}");
        assert!(run.owner(&path).starts_with("ftpuser:ftpuser "), "{path}");
    }
    run.assert_root_ran_only_stat();
}

#[test]
fn status_ownership_rows_are_met_not_met_or_undetermined() {
    let Some(run) = Run::new(&["single"]) else {
        return;
    };
    let dir = plugins("single");
    // A plugin www-data made as WordPress would (the site's own owner,
    // group bits of the plugins directory).
    run.root(&format!(
        "cd '{dir}' && runuser -u www-data -- sh -c \"umask 002 && {}\"",
        make_plugin()
    ));
    let out = run.apvm(&["wp", "status", "-s", "single", SLUG, "--ownership"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(&format!("single  {SLUG}  inactive")),
        "{text}"
    );
    assert!(text.contains("1 met, 0 not met, 0 undetermined."), "{text}");
    // A foreign owner: not met, with the command and its precaution.
    run.root(&format!("chown -R ftpuser:ftpuser '{dir}/{SLUG}'"));
    let out = run.apvm(&["wp", "status", "-s", "single", SLUG, "--ownership"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("✗ ownership: 4 entries not owned by uid 33: "),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "single {SLUG}: run as root: l=$(find '{dir}/{SLUG}' "
        )),
        "{text}"
    );
    assert!(
        text.contains("precaution: apvm never runs this as root"),
        "{text}"
    );
    let out = run.apvm(&[
        "wp",
        "status",
        "-s",
        "single",
        SLUG,
        "--ownership",
        "--json",
    ]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert_eq!(doc["verdict"], "not_met", "{doc}");
    assert_eq!(
        doc["rows"][0]["ownership"]["findings"]["owner"]["count"], 4,
        "{doc}"
    );
    // Policy off: not checked, undetermined.
    let out = run.apvm(&["site", "edit", "single", "--ownership", "off"]);
    assert_exit(&out, 0);
    let out = run.apvm(&["wp", "status", "-s", "single", SLUG, "--ownership"]);
    assert_exit(&out, 3);
    assert!(
        stdout(&out).contains("? ownership not checked: the site's ownership policy is off"),
        "{}",
        stdout(&out)
    );
    assert!(
        run.owner(&format!("{dir}/{SLUG}"))
            .starts_with("ftpuser:ftpuser ")
    );
    run.assert_root_ran_only_stat();
}

#[test]
fn site_unlock_shows_the_holder_and_removes_only_the_identitys_lock() {
    let Some(run) = Run::new(&["single"]) else {
        return;
    };
    let name = apvm_sites::remote::LockName::of(plugins("single"));
    let lock = format!("/tmp/{}", name.as_str());
    // Nothing to remove.
    let out = run.apvm(&["site", "unlock", "single"]);
    assert_exit(&out, 0);
    assert_eq!(
        stdout(&out),
        "Site 'single' has no lock: nothing to remove.\n"
    );
    // Another run's lock, as the identity (www-data).
    run.root(&format!(
        "install -d -o www-data -g www-data -m 0700 {lock} && printf \
         'token=0123456789abcdef0123456789abcdef\\nby=qa@laptop\\npid=42\\noperation=activate\\n' \
         > {lock}/holder && chown www-data:www-data {lock}/holder"
    ));
    let out = run.apvm(&["site", "unlock", "single"]);
    assert_exit(&out, 1);
    assert!(
        stdout(&out).starts_with("Site 'single' is locked: held by 'qa@laptop' (uid 33, pid 42"),
        "{}",
        stdout(&out)
    );
    assert!(stderr(&out).contains("pass -y (--yes)"), "{}", stderr(&out));
    assert!(run.owner(&lock).starts_with("www-data:www-data 700"));
    let out = run.apvm(&["site", "unlock", "single", "-y"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).ends_with("Removed the lock of site 'single'.\n"),
        "{}",
        stdout(&out)
    );
    assert_eq!(
        run.root(&format!("test -e {lock} && echo yes || echo no")),
        "no"
    );
    // Another account's entry at the lock's name: shown, left alone, and
    // refused before any question (no -y, no terminal: site_locked, not
    // confirmation_required).
    run.root(&format!("install -d -o root -g root -m 0755 {lock}"));
    for args in [
        &["site", "unlock", "single"][..],
        &["site", "unlock", "single", "-y"],
    ] {
        let out = run.apvm(args);
        assert_exit(&out, 1);
        assert!(
            stderr(&out)
                .contains("is not the site identity's lock (held by ? (uid 0)); nothing removed"),
            "{}",
            stderr(&out)
        );
        assert!(!stderr(&out).contains("pass -y"), "{}", stderr(&out));
    }
    assert!(run.owner(&lock).starts_with("root:root 755"));
    run.root(&format!("rmdir {lock}"));
    run.assert_root_ran_only_stat();
}

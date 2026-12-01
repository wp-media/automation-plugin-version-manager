//! `apvm wp uninstall | reset | delete` (plan P7.3) against the E2E
//! harness's real WordPress, WP-CLI, sudo and OpenSSH
//! (`tests/e2e/sites/`), through the real binary, on site `single` (as
//! login `deploy`, acting as `www-data`); the shared helpers are
//! `common/single.rs`'s.
//!
//! The BackWPup-like fixtures (`guarded` as `backwpup`, `guarded-pro` as
//! `backwpup-pro`) share data (option `apvm_fx_guarded_shared`, site
//! option `apvm_fx_guarded_version`, written by the loaded edition's
//! install routine) and an uninstall guard: each `uninstall.php` cleans
//! the shared data only when no family member is loaded, and logs
//! `uninstall-cleaned:<edition>` or `uninstall-kept:<edition>` in
//! `apvm_fx_guarded_log` (plan §6.5, §6.9).
//!
//! Gated like `cli_wp_e2e.rs` (`APVM_E2E_SITES=1`, `eval "$(tests/e2e/
//! sites/harness.sh env)"`); one test at a time, `single` reset before and
//! after each. Unix only.
#![cfg(unix)]

mod common;
#[path = "common/harness.rs"]
mod harness;
#[path = "common/single.rs"]
mod single;

use common::{assert_exit, stderr, stdout};
use harness::json;
use serde_json::{Value, json};
use single::{FREE, Fixture, ROOT, Single, expected, outcomes, pro};

/// The family's shared data option.
const SHARED: &str = "apvm_fx_guarded_shared";

/// The family's event log option.
const LOG: &str = "apvm_fx_guarded_log";

impl Single {
    /// Activate `slug` with apvm (its boot check loads it, so its install
    /// routine writes the shared data), asserting it worked.
    fn activate(&self, slug: &str) {
        let out = self.run(&["wp", "activate", "-s", "single", slug, "-y"]);
        assert_exit(&out, 0);
    }

    /// The family's event log (`[]` when there is none).
    fn log(&self) -> Value {
        match self.option(LOG) {
            Value::Null => json!([]),
            log => log,
        }
    }

    /// The regular plugins installed on `single` (must-use plugins and
    /// drop-ins left out, as `--all` leaves them), sorted by name.
    fn installed(&self) -> Vec<String> {
        let rows = self
            .wp("plugin list --fields=name,status --format=json")
            .expect("plugin list runs");
        let rows: Vec<Value> = serde_json::from_str(&rows).expect("plugin list JSON");
        let mut names: Vec<String> = rows
            .iter()
            .filter(|row| !matches!(row["status"].as_str(), Some("must-use" | "dropin")))
            .filter_map(|row| row["name"].as_str().map(str::to_string))
            .collect();
        names.sort();
        names
    }
}

#[test]
fn uninstalling_both_editions_runs_both_cleanups() {
    // D9's regression: free active, pro inactive, both uninstalled. Pass 1
    // deactivates free, pass 2 uninstalls each in a process that loads
    // neither, so both routines clean.
    let Some(single) = Single::new(&[FREE, pro(None)]) else {
        return;
    };
    single.activate("backwpup");
    assert_eq!(single.option(SHARED), "written-by-free");
    let out = single.run(&[
        "wp",
        "uninstall",
        "-s",
        "single",
        "backwpup",
        "backwpup-pro",
        "-y",
        "--json",
    ]);
    assert_exit(&out, 0);
    assert_eq!(
        outcomes(&json(&out)),
        expected(&[("backwpup", "done", ""), ("backwpup-pro", "done", "")])
    );
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("absent".into(), "absent".into())
    );
    assert_eq!(single.option(SHARED), Value::Null);
    assert_eq!(single.option("apvm_fx_guarded_version"), Value::Null);
    let log = single.log();
    for event in ["uninstall-cleaned:free", "uninstall-cleaned:pro"] {
        assert!(
            log.as_array().expect("log").contains(&json!(event)),
            "{log}"
        );
    }
    assert!(single.boots());
}

#[test]
fn wp_clis_own_uninstall_deactivate_leaves_the_data() {
    // Verify only (plan §6.5): why apvm never uses `--deactivate`. One
    // process deactivates the already loaded plugin and runs its
    // uninstall routine, whose guard then keeps the data.
    let Some(single) = Single::new(&[FREE]) else {
        return;
    };
    single.activate("backwpup");
    assert!(
        single
            .loaded("plugin uninstall backwpup --deactivate")
            .is_some()
    );
    assert_eq!(single.status("backwpup"), "absent");
    assert_eq!(single.option(SHARED), "written-by-free");
    assert_eq!(
        single.log().as_array().expect("log").last(),
        Some(&json!("uninstall-kept:free"))
    );
}

#[test]
fn uninstalling_one_edition_keeps_the_shared_data_only_while_the_other_is_active() {
    let Some(single) = Single::new(&[FREE, pro(None)]) else {
        return;
    };
    // Free active: pro's uninstall keeps the shared data (note shown).
    single.activate("backwpup");
    let out = single.run(&["wp", "uninstall", "-s", "single", "backwpup-pro", "-y"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(
            "note: single backwpup-pro: backwpup stays active, so the data both use is kept\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("✓ single  backwpup-pro  done  uninstalled\n"),
        "{text}"
    );
    assert_eq!(single.status("backwpup-pro"), "absent");
    assert_eq!(single.option(SHARED), "written-by-free");
    assert_eq!(
        single.log().as_array().expect("log").last(),
        Some(&json!("uninstall-kept:pro"))
    );
    assert_eq!(single.status("backwpup"), "active");
    assert!(single.boots());
    // Free installed but inactive: pro's uninstall removes the shared data
    // (note shown); free still works, its routine writes the data again.
    single.harness.reset(&["single"]);
    single.install(&[FREE, pro(None)]);
    single.activate("backwpup");
    let out = single.run(&["wp", "deactivate", "-s", "single", "backwpup"]);
    assert_exit(&out, 0);
    let out = single.run(&["wp", "uninstall", "-s", "single", "backwpup-pro", "-y"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(
            "note: single backwpup-pro: backwpup is not active, so the data both use is removed\n"
        ),
        "{text}"
    );
    assert_eq!(single.option(SHARED), Value::Null);
    assert_eq!(
        single.log().as_array().expect("log").last(),
        Some(&json!("uninstall-cleaned:pro"))
    );
    single.activate("backwpup");
    assert!(single.boots());
    assert_eq!(single.option(SHARED), "written-by-free");
}

#[test]
fn reset_clears_data_and_translations_keeps_files_and_activate_restores() {
    let Some(single) = Single::new(&[FREE]) else {
        return;
    };
    single.activate("backwpup");
    // A translation of the plugin: WP-CLI's `uninstall --skip-delete`
    // deletes it (plan rev 15), which is why reset asks and is a file
    // change.
    let languages = format!("{ROOT}/wp-content/languages/plugins");
    let made = single.harness.root(&format!(
        "install -d -o www-data -g www-data {languages} && \
         printf 'msgid \"\"\\nmsgstr \"\"\\n\"Language: de_DE\\\\n\"\\n' > {languages}/backwpup-de_DE.po && \
         printf 'x' > {languages}/backwpup-de_DE.mo && chown www-data:www-data {languages}/backwpup-de_DE.*"
    ));
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let out = single.run(&["wp", "reset", "-s", "single", "backwpup"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("(removes plugin data and translations (files kept))"),
        "{}",
        stderr(&out)
    );
    assert_eq!(single.option(SHARED), "written-by-free");
    // Reset: deactivated, data and translations gone, files kept.
    let out = single.run(&["wp", "reset", "-s", "single", "backwpup", "-y"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("✓ single  backwpup  done  deactivated · data reset\n"),
        "{}",
        stdout(&out)
    );
    assert_eq!(single.status("backwpup"), "inactive");
    assert_eq!(single.option(SHARED), Value::Null);
    let left = single.harness.root(&format!("ls -A {languages}"));
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "");
    // Reset --activate of an active plugin: restored, booted, its install
    // routine wrote the data again.
    single.activate("backwpup");
    let before = single.log().as_array().expect("log").len();
    let out = single.run(&[
        "wp",
        "reset",
        "-s",
        "single",
        "backwpup",
        "--activate",
        "-y",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains(
            "✓ single  backwpup  done  deactivated · data reset · re-activated · boots\n"
        ),
        "{}",
        stdout(&out)
    );
    assert_eq!(single.status("backwpup"), "active");
    assert_eq!(single.option(SHARED), "written-by-free");
    assert_eq!(
        single.log().as_array().expect("log")[before..],
        [
            json!("deactivated:free"),
            json!("uninstall-cleaned:free"),
            json!("installed:free@1.0.0"),
        ]
    );
}

#[test]
fn delete_removes_the_files_and_keeps_the_data() {
    let Some(single) = Single::new(&[FREE]) else {
        return;
    };
    single.activate("backwpup");
    let before = single.log();
    let out = single.run(&["wp", "delete", "-s", "single", "backwpup", "-y"]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("✓ single  backwpup  done  deactivated · files deleted\n"),
        "{}",
        stdout(&out)
    );
    assert_eq!(single.status("backwpup"), "absent");
    let gone = single
        .harness
        .root(&format!("test -e {ROOT}/wp-content/plugins/backwpup"));
    assert!(!gone.status.success(), "the folder is deleted");
    // No uninstall routine ran: the data and the log stay (only the
    // deactivation hook logged).
    assert_eq!(single.option(SHARED), "written-by-free");
    let mut expected_log = before.as_array().expect("log").clone();
    expected_log.push(json!("deactivated:free"));
    assert_eq!(single.log(), Value::Array(expected_log));
}

#[test]
fn reset_activate_switches_an_active_sibling_unless_keep_siblings() {
    let Some(single) = Single::new(&[FREE, pro(None)]) else {
        return;
    };
    single.activate("backwpup");
    // An inactive pro reset with --activate next to an active free: free
    // is switched off right before pro's activation (asks first).
    let out = single.run(&[
        "wp",
        "reset",
        "-s",
        "single",
        "backwpup-pro",
        "--activate",
        "--dry-run",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("reset data → switch off backwpup → activate → boot check\n"),
        "{}",
        stdout(&out)
    );
    let before = single.log().as_array().expect("log").len();
    let out = single.run(&[
        "wp",
        "reset",
        "-s",
        "single",
        "backwpup-pro",
        "--activate",
        "-y",
    ]);
    assert_exit(&out, 0);
    // The executed order: pro's routine ran while free was still loaded
    // (shared data kept), and only then was free switched off.
    let log = single.log();
    let new = &log.as_array().expect("log")[before..];
    assert!(
        new.starts_with(&[json!("uninstall-kept:pro"), json!("deactivated:free")]),
        "{log}"
    );
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("inactive".into(), "active".into())
    );
    assert!(single.boots());
    // Both reset with --activate while one is inactive: variant_conflict
    // without --keep-siblings, nothing changed.
    single.harness.reset(&["single"]);
    single.install(&[FREE, pro(None)]);
    single.activate("backwpup");
    let both = ["wp", "reset", "-s", "single", "backwpup", "backwpup-pro"];
    let out = single.run(&[&both[..], &["--activate", "-y", "--json"]].concat());
    assert_exit(&out, 1);
    let doc = json(&out);
    assert!(
        outcomes(&doc)
            .iter()
            .any(|(_, outcome, code)| outcome == "blocked" && code == "variant_conflict"),
        "{doc}"
    );
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("active".into(), "inactive".into())
    );
    assert_eq!(single.option(SHARED), "written-by-free");
    // With --keep-siblings: both reset and both active.
    let out = single.run(&[&both[..], &["--activate", "--keep-siblings", "-y"]].concat());
    assert_exit(&out, 0);
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("active".into(), "active".into())
    );
    assert!(single.boots());
    // A lone pro next to an active free, kept: both stay active.
    single.harness.reset(&["single"]);
    single.install(&[FREE, pro(None)]);
    single.activate("backwpup");
    let out = single.run(&[
        "wp",
        "reset",
        "-s",
        "single",
        "backwpup-pro",
        "--activate",
        "--keep-siblings",
        "-y",
    ]);
    assert_exit(&out, 0);
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("active".into(), "active".into())
    );
}

#[test]
fn a_foreign_group_is_repaired_before_the_removal_and_a_foreign_owner_blocks_it() {
    let Some(single) = Single::new(&[FREE, pro(None)]) else {
        return;
    };
    let plugins = format!("{ROOT}/wp-content/plugins");
    // Free's folder in another group (owner www-data): rung 1 (`chgrp`,
    // no root) repairs it, then it is uninstalled.
    let made = single
        .harness
        .root(&format!("chgrp -R ftpuser {plugins}/backwpup"));
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let out = single.run(&[
        "wp",
        "uninstall",
        "-s",
        "single",
        "backwpup",
        "-y",
        "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(outcomes(&doc), expected(&[("backwpup", "done", "")]));
    let steps = &doc["sites"][0]["items"][0]["steps_done"];
    assert!(
        steps
            .as_array()
            .expect("steps")
            .iter()
            .any(|step| step["action"] == "repair_ownership"),
        "{doc}"
    );
    assert_eq!(single.status("backwpup"), "absent");
    // An active pro whose folder another account owns: apvm never chowns
    // (no root repair), and the owner pre-check at plan time blocks the
    // removal before its deactivation, so pro stays active.
    single.activate("backwpup-pro");
    let made = single
        .harness
        .root(&format!("chown -R ftpuser {plugins}/backwpup-pro"));
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let uninstall = ["wp", "uninstall", "-s", "single", "backwpup-pro"];
    let out = single.run(&[&uninstall[..], &["--dry-run"]].concat());
    assert_exit(&out, 1);
    let plan = stdout(&out);
    assert!(
        plan.contains("blocked: the ownership of '/var/www/single/wp-content/plugins/backwpup-pro' does not match"),
        "{plan}"
    );
    assert!(!plan.contains("deactivate →"), "{plan}");
    let out = single.run(&[&uninstall[..], &["-y"]].concat());
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("✗ single  backwpup-pro  blocked  ownership_unfixable: "),
        "{text}"
    );
    // The administrator's command is gated on finding no multi-linked file.
    let gate = format!(
        "l=$(find '{plugins}/backwpup-pro' ! -type d -links +1 -print) && test -z \"$l\" && \
         chown -R -P -h -- "
    );
    assert!(text.contains(&gate), "{gate}\n{text}");
    assert!(
        text.contains("found before any step ran, so nothing was changed"),
        "{text}"
    );
    assert_eq!(single.status("backwpup-pro"), "active");
    assert!(single.boots());
}

#[test]
fn all_with_exclude_and_project_select_what_is_removed() {
    let Some(single) = Single::new(&[FREE, pro(None), Fixture::plain("basic")]) else {
        return;
    };
    // --project: every installed member of the family, nothing else.
    let out = single.run(&[
        "wp",
        "uninstall",
        "-s",
        "single",
        "--project",
        "backwpup",
        "-y",
        "--json",
    ]);
    assert_exit(&out, 0);
    assert_eq!(
        outcomes(&json(&out)),
        expected(&[("backwpup", "done", ""), ("backwpup-pro", "done", "")])
    );
    assert!(single.installed().contains(&"basic".to_string()));
    assert!(
        !single
            .installed()
            .iter()
            .any(|name| name.starts_with("backwpup"))
    );
    // --all --exclude: every other regular plugin deleted, the excluded
    // one kept.
    let out = single.run(&[
        "wp",
        "delete",
        "-s",
        "single",
        "--all",
        "--exclude",
        "basic",
        "-y",
    ]);
    assert_exit(&out, 0);
    assert_eq!(single.installed(), ["basic"]);
}

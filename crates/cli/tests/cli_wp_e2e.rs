//! `apvm wp activate | deactivate` (plan P7.2) against the E2E harness's
//! real WordPress, WP-CLI, sudo and OpenSSH (`tests/e2e/sites/`), through
//! the real binary and the system ssh client, on site `single` (as login
//! `deploy`, acting as `www-data`); the shared helpers are
//! `common/single.rs`'s.
//!
//! The fixture plugins (`tests/e2e/sites/fixtures/plugins/`) are copied
//! into `single` as root before each test. apvm knows plugin families only
//! from its own builders, so the BackWPup-like `guarded` / `guarded-pro`
//! pair is installed under BackWPup's slugs (`backwpup`, `backwpup-pro`,
//! with pro-en's license marker): the switch rules apply to them exactly
//! as to BackWPup (plan §6.9).
//!
//! Gated like `cli_remote_e2e.rs` (`APVM_E2E_SITES=1`, `eval "$(tests/e2e/
//! sites/harness.sh env)"`). The tests change `single`, so they run one at
//! a time and each starts and ends with `harness.sh reset single` (also
//! when it fails). Unix only.
#![cfg(unix)]

mod common;
#[path = "common/harness.rs"]
mod harness;
#[path = "common/single.rs"]
mod single;

use common::{assert_exit, stderr, stdout};
use harness::json;
use single::{FREE, Fixture, Single, expected, outcomes, pro};

#[test]
fn activation_runs_the_hook_once_boots_and_follows_requires_plugins() {
    let fixtures = [
        Fixture::plain("basic"),
        Fixture::plain("parent"),
        Fixture::plain("child"),
    ];
    let Some(single) = Single::new(&fixtures) else {
        return;
    };
    // No sibling to switch: nothing to confirm, even without a terminal.
    let out = single.run(&["wp", "activate", "-s", "single", "basic"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ single  basic  done  activated · boots\n"),
        "{text}"
    );
    assert_eq!(single.status("basic"), "active");
    assert_eq!(single.option("apvm_fx_basic_activations"), "1");
    // Again: a no-op, the hook does not run twice.
    let out = single.run(&["wp", "activate", "-s", "single", "basic", "--json"]);
    assert_exit(&out, 0);
    assert_eq!(outcomes(&json(&out)), expected(&[("basic", "no-op", "")]));
    assert_eq!(single.option("apvm_fx_basic_activations"), "1");
    // Named child first: parent is activated (and boots) before child.
    let out = single.run(&[
        "wp", "activate", "-s", "single", "child", "parent", "--json",
    ]);
    assert_exit(&out, 0);
    let doc = json(&out);
    let first_step = |plugin: &str| {
        let items = doc["sites"][0]["items"].as_array().expect("items");
        let item = items
            .iter()
            .find(|item| item["plugin"] == plugin)
            .expect("item");
        item["steps_done"][0]["step"].as_u64().expect("a step")
    };
    assert!(first_step("parent") < first_step("child"), "{doc}");
    assert_eq!(
        (single.status("parent"), single.status("child")),
        ("active".into(), "active".into())
    );
    // Deactivation runs the plugin's hook once; a repeat is a no-op.
    for outcome in ["done", "no-op"] {
        let out = single.run(&["wp", "deactivate", "-s", "single", "basic", "--json"]);
        assert_exit(&out, 0);
        assert_eq!(outcomes(&json(&out)), expected(&[("basic", outcome, "")]));
    }
    assert_eq!(single.status("basic"), "inactive");
    assert_eq!(single.option("apvm_fx_basic_deactivations"), "1");
}

#[test]
fn a_failing_activation_hook_fails_the_item_and_leaves_it_inactive() {
    let Some(single) = Single::new(&[Fixture::plain("fatal-activate")]) else {
        return;
    };
    let out = single.run(&["wp", "activate", "-s", "single", "fatal-activate"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("✗ single  fatal-activate  failed  wp_command_failed: "),
        "{text}"
    );
    // Where it stopped: the command, its exit (PHP's 255, remapped, plan
    // §6.1) and PHP's error excerpt; what the site shows.
    assert!(
        text.contains("      stopped at: wp plugin activate fatal-activate (exit 254): "),
        "{text}"
    );
    assert!(text.contains("fatal-activate.php on line 16"), "{text}");
    assert!(
        text.contains("      site shows: inactive ('fatal-activate/fatal-activate.php'"),
        "{text}"
    );
    assert!(!text.contains("recover:"), "{text}");
    assert!(
        stderr(&out).contains("1 of 1 item not done"),
        "{}",
        stderr(&out)
    );
    assert_eq!(single.status("fatal-activate"), "inactive");
    assert!(single.boots());
}

#[test]
fn a_plugin_that_breaks_the_site_fails_the_boot_check_and_no_load_recovers() {
    let Some(single) = Single::new(&[Fixture::plain("fatal-load")]) else {
        return;
    };
    let out = single.run(&["wp", "activate", "-s", "single", "fatal-load"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("✗ single  fatal-load  failed  health_check_failed: "),
        "{text}"
    );
    assert!(
        text.contains(
            "      recover: apvm wp deactivate fatal-load -s single --no-load (the plugin is \
             not loaded, so its deactivation hook does not run)\n"
        ),
        "{text}"
    );
    // Activated and left so (no rollback): the site is broken.
    assert_eq!(single.status("fatal-load"), "active");
    assert!(!single.boots());
    // A plain deactivation loads the plugin, so it cannot run.
    let out = single.run(&["wp", "deactivate", "-s", "single", "fatal-load", "--json"]);
    assert_exit(&out, 1);
    assert_eq!(single.status("fatal-load"), "active");
    // The recovery the result named: deactivated without loading it, so its
    // deactivation hook did not run (its option is still set).
    let out = single.run(&[
        "wp",
        "deactivate",
        "-s",
        "single",
        "fatal-load",
        "--no-load",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ single  fatal-load  done  deactivated (not loaded)\n"),
        "{text}"
    );
    assert_eq!(single.status("fatal-load"), "inactive");
    assert!(single.boots());
    assert_eq!(single.option("apvm_fx_fatal_load_armed"), "1");
}

#[test]
fn activating_pro_next_to_active_free_switches_only_once_confirmed() {
    // Pro 1.1.0 next to free 1.0.0: pro's install routine runs at its
    // first load, the boot check.
    let Some(single) = Single::new(&[FREE, pro(Some("1.1.0"))]) else {
        return;
    };
    let out = single.run(&["wp", "activate", "-s", "single", "backwpup", "-y"]);
    assert_exit(&out, 0);
    assert_eq!(
        single.option("apvm_fx_guarded_log"),
        serde_json::json!(["installed:free@1.0.0"])
    );
    // A switch needs a confirmation: refused without a terminal.
    let out = single.run(&["wp", "activate", "-s", "single", "backwpup-pro"]);
    assert_exit(&out, 1);
    let text = stdout(&out);
    assert!(
        text.contains("switch off backwpup → activate → boot check"),
        "{text}"
    );
    assert!(
        text.contains("note: single backwpup-pro: backwpup is switched off first"),
        "{text}"
    );
    assert!(stderr(&out).contains("-y"), "{}", stderr(&out));
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("active".into(), "inactive".into())
    );
    // Confirmed: free off, pro on, the site boots, pro's routine ran.
    let out = single.run(&["wp", "activate", "-s", "single", "backwpup-pro", "-y"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("✓ single  backwpup-pro  done  backwpup switched off · activated · boots\n"),
        "{text}"
    );
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("inactive".into(), "active".into())
    );
    assert_eq!(
        single.option("apvm_fx_guarded_log"),
        serde_json::json!([
            "installed:free@1.0.0",
            "deactivated:free",
            "installed:pro@1.1.0"
        ])
    );
}

#[test]
fn keep_siblings_keeps_both_editions_active_and_says_which_one_runs() {
    let Some(single) = Single::new(&[FREE, pro(None)]) else {
        return;
    };
    // Both named: siblings activated together need --keep-siblings.
    let out = single.run(&[
        "wp",
        "activate",
        "-s",
        "single",
        "backwpup",
        "backwpup-pro",
        "--json",
        "-y",
    ]);
    assert_exit(&out, 1);
    let doc = json(&out);
    assert!(
        outcomes(&doc)
            .iter()
            .all(|(_, outcome, code)| outcome == "blocked" && code == "variant_conflict"),
        "{doc}"
    );
    let out = single.run(&[
        "wp",
        "activate",
        "-s",
        "single",
        "backwpup",
        "backwpup-pro",
        "--keep-siblings",
    ]);
    assert_exit(&out, 0);
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("active".into(), "active".into())
    );
    assert!(single.boots());
    // Pro alone next to an active free, keeping it: the plan says which
    // edition runs; nothing to confirm; both stay active.
    single.harness.reset(&["single"]);
    single.install(&[FREE, pro(None)]);
    let out = single.run(&["wp", "activate", "-s", "single", "backwpup"]);
    assert_exit(&out, 0);
    let out = single.run(&[
        "wp",
        "activate",
        "-s",
        "single",
        "backwpup-pro",
        "--keep-siblings",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains(
            "note: single backwpup-pro: backwpup stays active too: only one edition runs per \
             request, backwpup-pro (WordPress loads it first)\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("✓ single  backwpup-pro  done  activated · boots\n"),
        "{text}"
    );
    assert_eq!(
        (single.status("backwpup"), single.status("backwpup-pro")),
        ("active".into(), "active".into())
    );
    assert!(single.boots());
    // The edition the note named is the one that runs.
    assert_eq!(
        single
            .loaded("eval 'echo APVM_FX_GUARDED_LOADED;'")
            .as_deref(),
        Some("pro")
    );
}

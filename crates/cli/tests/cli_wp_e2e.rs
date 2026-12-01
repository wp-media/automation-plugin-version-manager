//! `apvm wp activate | deactivate` (plan P7.2) against the E2E harness's
//! real WordPress, WP-CLI, sudo and OpenSSH (`tests/e2e/sites/`), through
//! the real binary and the system ssh client, on site `single` (as login
//! `deploy`, acting as `www-data`).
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

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use common::{assert_exit, stderr, stdout};
use harness::{Harness, Lab, json};
use serde_json::Value;

/// One test at a time: they all change `single`.
static SERIAL: Mutex<()> = Mutex::new(());

/// `single`'s WordPress root on the target.
const ROOT: &str = "/var/www/single";

/// WP-CLI on `single` as its owner, reading without loading plugins (a
/// broken plugin cannot stop it), with a throwaway home (`reset` removes
/// `/tmp/apvm-e2e-*`).
const WP_READ: &str = "install -d -o www-data -g www-data -m 0700 /tmp/apvm-e2e-wp && \
     runuser -u www-data -g www-data -- env HOME=/tmp/apvm-e2e-wp \
     wp --path=/var/www/single --skip-plugins --skip-themes";

/// A fixture to copy into `single`.
struct Fixture {
    /// Its folder under `tests/e2e/sites/fixtures/plugins/`.
    from: &'static str,
    /// The plugin folder (slug) it gets on the site.
    slug: &'static str,
    /// A `Version` header to write instead of the fixture's.
    version: Option<&'static str>,
}

impl Fixture {
    /// The fixture as is.
    const fn plain(name: &'static str) -> Self {
        Self {
            from: name,
            slug: name,
            version: None,
        }
    }
}

/// `guarded` as BackWPup free (1.0.0).
const FREE: Fixture = Fixture {
    from: "guarded",
    slug: "backwpup",
    version: None,
};

/// `guarded-pro` as BackWPup Pro (pro-en) at `version`.
const fn pro(version: Option<&'static str>) -> Fixture {
    Fixture {
        from: "guarded-pro",
        slug: "backwpup-pro",
        version,
    }
}

/// The harness and a lab reaching it, `single` reset, for one test; resets
/// `single` again when dropped.
struct Single {
    /// The harness.
    harness: Harness,
    /// The sandbox and its inventory.
    lab: Lab,
    /// Holds the other tests off.
    _serial: MutexGuard<'static, ()>,
}

impl Single {
    /// The harness with `single` reset and `fixtures` installed, or `None`
    /// when the E2E tests are off.
    fn new(fixtures: &[Fixture]) -> Option<Self> {
        let harness = Harness::get()?;
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        harness.reset(&["single"]);
        let lab = Lab::new(&harness, true);
        let single = Self {
            harness,
            lab,
            _serial: serial,
        };
        single.install(fixtures);
        Some(single)
    }

    /// Copy `fixtures` into `single`'s plugins directory as root, owned by
    /// `www-data` like the rest of the site.
    fn install(&self, fixtures: &[Fixture]) {
        if fixtures.is_empty() {
            return;
        }
        let stage = tempfile::tempdir().expect("stage");
        for fixture in fixtures {
            stage_fixture(fixture, stage.path());
        }
        let archive = stage.path().join("plugins.tar");
        let slugs: Vec<&str> = fixtures.iter().map(|fixture| fixture.slug).collect();
        let made = Command::new("tar")
            .env("COPYFILE_DISABLE", "1")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(stage.path())
            .args(&slugs)
            .status()
            .expect("tar runs");
        assert!(made.success(), "tar");
        let dirs: Vec<String> = slugs
            .iter()
            .map(|slug| format!("{ROOT}/wp-content/plugins/{slug}"))
            .collect();
        let script = format!(
            "tar -xof - -C {ROOT}/wp-content/plugins && chown -R www-data:www-data {0} && \
             find {0} -type d -exec chmod 755 {{}} + && find {0} -type f -exec chmod 644 {{}} +",
            dirs.join(" ")
        );
        let out = Command::new("ssh")
            .arg("-F")
            .arg(&self.harness.ssh_config)
            .args(["apvm-e2e-root", &script])
            .stdin(Stdio::from(fs::File::open(&archive).expect("archive")))
            .output()
            .expect("ssh runs");
        assert!(
            out.status.success(),
            "install: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Run `apvm <args>`.
    fn run(&self, args: &[&str]) -> Output {
        self.lab.run(args)
    }

    /// `wp <args>` on `single` as its owner, without loading plugins;
    /// its trimmed stdout, or `None` when it fails.
    fn wp(&self, args: &str) -> Option<String> {
        let out = self.harness.root(&format!("{WP_READ} {args}"));
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// `slug`'s status on `single` (`active`, `inactive`), or `absent`.
    fn status(&self, slug: &str) -> String {
        self.wp(&format!("plugin get {slug} --field=status"))
            .unwrap_or_else(|| "absent".into())
    }

    /// Option `name` as JSON, or `Null` when it does not exist (WordPress
    /// stores numbers as strings).
    fn option(&self, name: &str) -> Value {
        self.wp(&format!("option get {name} --format=json"))
            .map_or(Value::Null, |text| {
                serde_json::from_str(&text).expect("option JSON")
            })
    }

    /// Whether WordPress boots with its plugins loaded (apvm's boot check).
    fn boots(&self) -> bool {
        self.loaded("option get siteurl").is_some()
    }

    /// `wp <args>` on `single` as its owner **with plugins loaded**; its
    /// trimmed stdout, or `None` when it fails.
    fn loaded(&self, args: &str) -> Option<String> {
        let out = self.harness.root(&format!(
            "install -d -o www-data -g www-data -m 0700 /tmp/apvm-e2e-wp && \
             runuser -u www-data -g www-data -- env HOME=/tmp/apvm-e2e-wp \
             wp --path=/var/www/single {args}"
        ));
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

impl Drop for Single {
    /// Reset `single`, ignoring a failure (a failed test must not cascade).
    fn drop(&mut self) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh");
        let _ = Command::new(script).args(["reset", "single"]).status();
    }
}

/// Copy `fixture` into `stage/<slug>`, with its version and (for
/// `backwpup-pro`) pro-en's license marker.
fn stage_fixture(fixture: &Fixture, stage: &Path) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/e2e/sites/fixtures/plugins")
        .join(fixture.from);
    let target = stage.join(fixture.slug);
    copy_dir(&source, &target);
    if let Some(version) = fixture.version {
        for main in php_files(&target) {
            let text = fs::read_to_string(&main).expect("main file");
            fs::write(
                &main,
                text.replace(" * Version: 1.0.0\n", &format!(" * Version: {version}\n")),
            )
            .expect("version");
        }
    }
    if fixture.slug == "backwpup-pro" {
        let dir = target.join("inc/Pro/License");
        fs::create_dir_all(&dir).expect("license dir");
        fs::write(
            dir.join("License.php"),
            "<?php\n$apvm_fx_url = 'https://backwpup.com/';\n",
        )
        .expect("license");
    }
}

/// Copy the directory `from` to `to`, recursively.
fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

/// The PHP files directly in `dir`.
fn php_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .expect("read dir")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "php"))
        .collect()
}

/// `--json` result's items on the only site: `(plugin, outcome, code)`.
fn outcomes(doc: &Value) -> Vec<(String, String, String)> {
    doc["sites"][0]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
            (text("plugin"), text("outcome"), text("code"))
        })
        .collect()
}

/// `(plugin, outcome, code)` triples.
fn expected(rows: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    rows.iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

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

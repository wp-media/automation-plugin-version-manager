//! `apvm wp install --zip` (plan P8.3) against the E2E harness's real
//! WordPress, WP-CLI, sudo and OpenSSH (`tests/e2e/sites/`), through the
//! real binary and the system ssh client, on group `qa` (`single` acting
//! as `www-data`, `ftpsite` as `ftpuser:www-data`, both as login
//! `deploy`), with zips built here from the fixture plugins:
//!
//! - `--dry-run` lists the packages and the plan and sends nothing that
//!   changes a site (nothing staged, installed or activated);
//! - three zips (`child` given before `parent`, which it requires, and
//!   `basic`) install on both sites with `--activate`: parent is activated
//!   before child, each boots, the staging directories are gone and
//!   `basic`'s activation hook ran once per site;
//! - a `backwpup-pro` zip of variant pro-de installed, then one of pro-en
//!   with `--force`: the plan reads the installed variant from its marker
//!   as each site's identity (`replaces pro-de 5.7.6 → pro-en 5.7.7`) and
//!   the result says `replaced pro-de 5.7.6 → pro-en 5.7.7`;
//! - `apvm wp install backwpup release:latest-stable --variants free`
//!   (P8.6; also gated by `APVM_E2E_BUILD=1` and a `GITHUB_TOKEN` or
//!   `GH_TOKEN`, as the repository is private): the dry run builds
//!   nothing; applied, the release is downloaded once, shown like `apvm
//!   build` shows it, installed and activated on both sites; a second run
//!   with `--if-installed skip` builds nothing;
//! - `apvm wp install wp-rocket … --license reseller`: a stand-in for WP
//!   Rocket ([`common::rocket`], no network) is active on both sites with the
//!   license's constants, and no output has the key.
//!
//! Gated like `cli_wp_e2e.rs` (`APVM_E2E_SITES=1`, `eval "$(tests/e2e/
//! sites/harness.sh env)"`). The test resets both sites with
//! `harness.sh reset` before and after (also when it fails). Unix only.
#![cfg(unix)]

mod common;
#[path = "common/harness.rs"]
mod harness;

use std::io::Write;
use std::path::{Path, PathBuf};

use common::key::{self, KEY, assert_no_key};
use common::{assert_exit, rocket, stderr, stdout};
use harness::{Harness, Lab, json};
use serde_json::Value;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// The sites the tests change.
const SITES: [&str; 2] = ["single", "ftpsite"];

/// Held by each test for its whole run: they change and reset the same
/// sites, so they must not overlap (the test harness runs tests in
/// parallel).
static SITES_IN_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take [`SITES_IN_USE`] (a test that failed holding it poisons it; the
/// sites are reset anyway).
fn sites_lock() -> std::sync::MutexGuard<'static, ()> {
    SITES_IN_USE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Resets [`SITES`] when dropped, so a failed test does not cascade.
struct Reset;

impl Drop for Reset {
    /// Reset the sites (a failure is ignored).
    fn drop(&mut self) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh");
        let _ = std::process::Command::new(script)
            .arg("reset")
            .args(SITES)
            .status();
    }
}

/// Site `id`'s owner and WordPress root.
fn site_of(id: &str) -> (&'static str, &'static str) {
    match id {
        "single" => ("www-data", "/var/www/single"),
        _ => ("ftpuser", "/home/ftpuser/public_html"),
    }
}

/// `wp <args>` on site `id` as its owner, without loading plugins; its
/// trimmed stdout, or `None` when it fails.
fn wp(harness: &Harness, id: &str, args: &str) -> Option<String> {
    let (owner, path) = site_of(id);
    let out = harness.root(&format!(
        "install -d -o {owner} -m 0700 /tmp/apvm-e2e-wp-{owner} && cd / && \
         runuser -u {owner} -- env HOME=/tmp/apvm-e2e-wp-{owner} wp --path={path} \
         --url=http://{id}.test --skip-plugins --skip-themes {args}"
    ));
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `slug`'s status on site `id`, or `absent`.
fn status(harness: &Harness, id: &str, slug: &str) -> String {
    wp(harness, id, &format!("plugin get {slug} --field=status")).unwrap_or_else(|| "absent".into())
}

/// The staging directories left in the server's `/tmp`.
fn staging_dirs(harness: &Harness) -> String {
    let out = harness.root("find /tmp -maxdepth 1 -name 'apvm.*' -print");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A zip of fixture plugin `slug` in `dir`; its path.
fn fixture_zip(dir: &Path, slug: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/e2e/sites/fixtures/plugins")
        .join(slug);
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .expect("fixture")
        .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    names.sort();
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for name in names {
        let bytes = std::fs::read(root.join(&name)).expect("fixture file");
        writer
            .start_file(format!("{slug}/{name}"), SimpleFileOptions::default())
            .expect("entry");
        writer.write_all(&bytes).expect("content");
    }
    let path = dir.join(format!("{slug}.zip"));
    std::fs::write(&path, writer.finish().expect("zip").into_inner()).expect("write");
    path
}

/// The plan index of the `activate` step among `item`'s done steps.
fn activation_step(item: &Value) -> u64 {
    item["steps_done"]
        .as_array()
        .expect("steps_done")
        .iter()
        .find(|step| step["action"] == "activate")
        .and_then(|step| step["step"].as_u64())
        .unwrap_or_else(|| panic!("no activation: {item}"))
}

#[test]
fn three_zips_install_on_two_sites_with_activate_parent_first() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _sites = sites_lock();
    harness.reset(&SITES);
    let _reset = Reset;
    let lab = Lab::new(&harness, true);
    let dir = tempfile::tempdir().expect("zips");
    let zips: Vec<String> = ["child", "basic", "parent"]
        .iter()
        .map(|slug| fixture_zip(dir.path(), slug).display().to_string())
        .collect();
    let mut args = vec!["wp", "install", "-g", "qa", "--activate"];
    for zip in &zips {
        args.extend(["--zip", zip.as_str()]);
    }
    // --dry-run: the plan, and nothing sent that changes a site.
    let dry: Vec<&str> = args.iter().copied().chain(["--dry-run"]).collect();
    let out = lab.run(&dry);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with(
            "Packages\n  PLUGIN  VARIANT  VERSION  FILE\n  child   —        1.0.0    "
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "ftpsite  parent  —    install 1.0.0 → check/repair ownership → activate → boot check"
        ),
        "{text}"
    );
    assert!(text.ends_with("Dry run: nothing changed.\n"), "{text}");
    for site in SITES {
        for slug in ["child", "basic", "parent"] {
            assert_eq!(status(&harness, site, slug), "absent", "{site} {slug}");
        }
    }
    assert_eq!(staging_dirs(&harness), "", "nothing staged");
    // Applied (a fresh install asks nothing): every item done on both
    // sites, parent activated before child.
    let applied: Vec<&str> = args.iter().copied().chain(["--json"]).collect();
    let out = lab.run(&applied);
    assert_exit(&out, 0);
    let doc = json(&out);
    assert_eq!(doc["ok"], true, "{doc}\n{}", stderr(&out));
    let sites = doc["sites"].as_array().expect("sites");
    assert_eq!(sites.len(), 2, "{doc}");
    for site in sites {
        let items = site["items"].as_array().expect("items");
        let by_slug = |slug: &str| {
            items
                .iter()
                .find(|item| item["plugin"] == slug)
                .unwrap_or_else(|| panic!("{slug}: {site}"))
        };
        for slug in ["child", "basic", "parent"] {
            assert_eq!(by_slug(slug)["outcome"], "done", "{slug}: {site}");
        }
        assert!(
            activation_step(by_slug("parent")) < activation_step(by_slug("child")),
            "parent first: {site}"
        );
    }
    for site in SITES {
        for slug in ["child", "basic", "parent"] {
            assert_eq!(status(&harness, site, slug), "active", "{site} {slug}");
        }
        assert_eq!(
            wp(&harness, site, "option get apvm_fx_basic_activations").as_deref(),
            Some("1"),
            "{site}: basic's hook ran once"
        );
    }
    assert_eq!(staging_dirs(&harness), "", "staging removed");
}

/// A `backwpup-pro` zip at `version` whose license marker names `domain`
/// (`backwpup.de`: pro-de, `backwpup.com`: pro-en) in `dir`; its path.
fn pro_zip(dir: &Path, name: &str, version: &str, domain: &str) -> PathBuf {
    let main = format!("<?php\n/**\n * Plugin Name: BackWPup Pro\n * Version: {version}\n */\n");
    let license = format!("<?php $u = 'https://{domain}/';\n");
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (entry, content) in [
        ("backwpup-pro/backwpup.php", main),
        ("backwpup-pro/inc/Pro/License/License.php", license),
    ] {
        writer
            .start_file(entry, SimpleFileOptions::default())
            .expect("entry");
        writer.write_all(content.as_bytes()).expect("content");
    }
    let path = dir.join(name);
    std::fs::write(&path, writer.finish().expect("zip").into_inner()).expect("write");
    path
}

#[test]
fn replacing_pro_de_with_pro_en_names_both_variants() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _sites = sites_lock();
    harness.reset(&SITES);
    let _reset = Reset;
    let lab = Lab::new(&harness, true);
    let dir = tempfile::tempdir().expect("zips");
    let de = pro_zip(dir.path(), "pro-de.zip", "5.7.6", "backwpup.de");
    let en = pro_zip(dir.path(), "pro-en.zip", "5.7.7", "backwpup.com");
    let (de, en) = (de.display().to_string(), en.display().to_string());
    let out = lab.run(&["wp", "install", "-g", "qa", "--zip", &de]);
    assert_exit(&out, 0);
    // The plan reads the installed variant (as www-data, as ftpuser).
    let replace = ["wp", "install", "-g", "qa", "--zip", en.as_str(), "--force"];
    let dry: Vec<&str> = replace.iter().copied().chain(["--dry-run"]).collect();
    let out = lab.run(&dry);
    assert_exit(&out, 0);
    let text = stdout(&out);
    for site in SITES {
        assert!(
            text.contains(&format!(
                "  note: {site} backwpup-pro: replaces pro-de 5.7.6 → pro-en 5.7.7\n"
            )),
            "{text}"
        );
    }
    assert!(
        text.contains("pro-de 5.7.6 · inactive  replace files pro-de 5.7.6 → pro-en 5.7.7"),
        "{text}"
    );
    let applied: Vec<&str> = replace.iter().copied().chain(["-y"]).collect();
    let out = lab.run(&applied);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert_eq!(
        text.matches("done  replaced pro-de 5.7.6 → pro-en 5.7.7")
            .count(),
        2,
        "{text}\n{}",
        stderr(&out)
    );
    for site in SITES {
        assert_eq!(
            wp(&harness, site, "plugin get backwpup-pro --field=version").as_deref(),
            Some("5.7.7"),
            "{site}"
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

#[test]
fn a_release_build_installs_and_activates_on_both_sites() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let Some(token) = build_token() else {
        return;
    };
    let _sites = sites_lock();
    harness.reset(&SITES);
    let _reset = Reset;
    let lab = Lab::new(&harness, true);
    let env = [("GITHUB_TOKEN", token.as_os_str())];
    let run = |extra: &[&str]| {
        let args: Vec<&str> = [
            "wp",
            "install",
            "-g",
            "qa",
            "backwpup",
            "release:latest-stable",
            "--variants",
            "free",
        ]
        .into_iter()
        .chain(extra.iter().copied())
        .collect();
        lab.sandbox.run_with_env(&args, &env)
    };
    // --dry-run: the source and the plan, nothing built or changed.
    let out = run(&["--activate", "--dry-run"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.starts_with(
            "Source   backwpup free · release:latest-stable (built after confirmation; cache \
             used when possible)\n"
        ),
        "{text}"
    );
    assert!(!text.contains("Build complete"), "{text}");
    assert!(text.ends_with("Dry run: nothing changed.\n"), "{text}");
    for site in SITES {
        assert_eq!(status(&harness, site, "backwpup"), "absent", "{site}");
    }
    // Applied (a fresh install asks nothing): downloaded once, summarized
    // like `apvm build`, installed and activated on both sites.
    let out = run(&["--activate"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(
        text.contains("Building backwpup free · release:latest-stable\n"),
        "{text}"
    );
    assert!(text.contains("  Reference: release '"), "{text}");
    assert_eq!(text.matches("Build complete: ").count(), 1, "{text}");
    assert!(text.contains("  Source: all downloaded\n"), "{text}");
    assert_eq!(text.matches("done  installed ").count(), 2, "{text}");
    for site in SITES {
        assert_eq!(status(&harness, site, "backwpup"), "active", "{site}");
    }
    assert_eq!(staging_dirs(&harness), "", "staging removed");
    // Installed everywhere, `skip`: no site runs a step, nothing built.
    let out = run(&["--if-installed", "skip"]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(!text.contains("Build complete"), "{text}");
    assert_eq!(
        text.matches("skipped  already installed").count(),
        2,
        "{text}"
    );
}

#[test]
fn a_licensed_build_gives_both_sites_the_license() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _sites = sites_lock();
    harness.reset(&SITES);
    let _reset = Reset;
    let lab = Lab::new(&harness, true);
    rocket::add_repository(&lab.sandbox);
    let path = rocket::path(&lab.sandbox);
    if !rocket::has_tools(&path, &["rsync", "zip"]) {
        return;
    }
    key::store(&lab.sandbox);
    let args = ["wp", "install", "-g", "qa", "wp-rocket", "branch:develop"];
    let more = ["--ver", "3.23.5", "--license", "reseller", "--activate"];
    let env = [("PATH", std::ffi::OsStr::new(&path))];
    let out = lab.sandbox.run_with_env(&[&args[..], &more].concat(), &env);
    assert_no_key(&format!("{}{}", stdout(&out), stderr(&out)));
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("  License: reseller\n"), "{text}");
    assert_eq!(text.matches("done  installed ").count(), 2, "{text}");

    for site in SITES {
        assert_eq!(status(&harness, site, "wp-rocket"), "active", "{site}");
        // As WordPress reads it: with its plugins loaded, unlike `wp`.
        let (owner, path) = site_of(site);
        let read = "echo WP_ROCKET_EMAIL, \" \", strlen( WP_ROCKET_KEY );";
        let out = harness.root(&format!(
            "cd / && runuser -u {owner} -- env HOME=/tmp/apvm-e2e-wp-{owner} \
             wp --path={path} --url=http://{site}.test eval '{read}'"
        ));
        let expected = format!("qa@example.test {}", KEY.len());
        assert_eq!(stdout(&out).trim(), expected, "{site}: {}", stderr(&out));
    }
    assert_eq!(staging_dirs(&harness), "", "staging removed");
}

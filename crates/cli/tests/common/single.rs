//! `single` (the E2E harness's site) prepared for the CLI lifecycle E2E
//! tests: [`Single`] (one test at a time, `single` reset before and after,
//! fixture plugins copied in as root, WP-CLI reads as the site's owner),
//! the [`Fixture`]s (`guarded` / `guarded-pro` installed as BackWPup's
//! `backwpup` / `backwpup-pro`, since apvm knows plugin families only from
//! its builders), and `--json` result helpers. Included by path after
//! `mod common;` and `mod harness;` (`#[path = "common/single.rs"] mod
//! single;`).
// Each E2E test binary uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use crate::harness::{Harness, Lab};

/// One test at a time: they all change `single`.
pub static SERIAL: Mutex<()> = Mutex::new(());

/// `single`'s WordPress root on the target.
pub const ROOT: &str = "/var/www/single";

/// WP-CLI on `single` as its owner, reading without loading plugins (a
/// broken plugin cannot stop it), with a throwaway home (`reset` removes
/// `/tmp/apvm-e2e-*`).
pub const WP_READ: &str = "install -d -o www-data -g www-data -m 0700 /tmp/apvm-e2e-wp && \
     runuser -u www-data -g www-data -- env HOME=/tmp/apvm-e2e-wp \
     wp --path=/var/www/single --skip-plugins --skip-themes";

/// A fixture to copy into `single`.
pub struct Fixture {
    /// Its folder under `tests/e2e/sites/fixtures/plugins/`.
    pub from: &'static str,
    /// The plugin folder (slug) it gets on the site.
    pub slug: &'static str,
    /// A `Version` header to write instead of the fixture's.
    pub version: Option<&'static str>,
}

impl Fixture {
    /// The fixture as is.
    pub const fn plain(name: &'static str) -> Self {
        Self {
            from: name,
            slug: name,
            version: None,
        }
    }
}

/// `guarded` as BackWPup free (1.0.0).
pub const FREE: Fixture = Fixture {
    from: "guarded",
    slug: "backwpup",
    version: None,
};

/// `guarded-pro` as BackWPup Pro (pro-en) at `version`.
pub const fn pro(version: Option<&'static str>) -> Fixture {
    Fixture {
        from: "guarded-pro",
        slug: "backwpup-pro",
        version,
    }
}

/// The harness and a lab reaching it, `single` reset, for one test; resets
/// `single` again when dropped.
pub struct Single {
    /// The harness.
    pub harness: Harness,
    /// The sandbox and its inventory.
    pub lab: Lab,
    /// Holds the other tests off.
    _serial: MutexGuard<'static, ()>,
}

impl Single {
    /// The harness with `single` reset and `fixtures` installed, or `None`
    /// when the E2E tests are off.
    pub fn new(fixtures: &[Fixture]) -> Option<Self> {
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
    pub fn install(&self, fixtures: &[Fixture]) {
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
    pub fn run(&self, args: &[&str]) -> Output {
        self.lab.run(args)
    }

    /// `wp <args>` on `single` as its owner, without loading plugins;
    /// its trimmed stdout, or `None` when it fails.
    pub fn wp(&self, args: &str) -> Option<String> {
        let out = self.harness.root(&format!("{WP_READ} {args}"));
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// `slug`'s status on `single` (`active`, `inactive`), or `absent`.
    pub fn status(&self, slug: &str) -> String {
        self.wp(&format!("plugin get {slug} --field=status"))
            .unwrap_or_else(|| "absent".into())
    }

    /// Option `name` as JSON, or `Null` when it does not exist (WordPress
    /// stores numbers as strings).
    pub fn option(&self, name: &str) -> Value {
        self.wp(&format!("option get {name} --format=json"))
            .map_or(Value::Null, |text| {
                serde_json::from_str(&text).expect("option JSON")
            })
    }

    /// Whether WordPress boots with its plugins loaded (apvm's boot check).
    pub fn boots(&self) -> bool {
        self.loaded("option get siteurl").is_some()
    }

    /// `wp <args>` on `single` as its owner **with plugins loaded**; its
    /// trimmed stdout, or `None` when it fails.
    pub fn loaded(&self, args: &str) -> Option<String> {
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
pub fn stage_fixture(fixture: &Fixture, stage: &Path) {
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
pub fn copy_dir(from: &Path, to: &Path) {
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
pub fn php_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .expect("read dir")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "php"))
        .collect()
}

/// `--json` result's items on the only site: `(plugin, outcome, code)`.
pub fn outcomes(doc: &Value) -> Vec<(String, String, String)> {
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
pub fn expected(rows: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    rows.iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

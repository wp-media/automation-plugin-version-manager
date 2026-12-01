//! Install execution (plan §6.7, P8.2) against the E2E harness's real
//! server (`tests/e2e/sites/`), through [`SiteManager`] plan and apply as
//! `deploy` (identities `www-data` on `single`, `ftpuser:www-data` on
//! `ftpsite`), with zips built here from the harness fixtures:
//!
//! - a fresh install lands owned like the plugins directory
//!   (`www-data:www-data` on `single`; `ftpuser:www-data`, group
//!   read/write and setgid directories on `ftpsite`), and the run's staging
//!   directory is gone afterwards;
//! - `--if-installed replace` over an active plugin keeps it active with
//!   the new version (no activation hook runs); `reinstall` wipes its data
//!   (its uninstall routine runs) and restores the activation; `skip` and
//!   `fail` change nothing and stage nothing;
//! - `--activate` next to an active sibling switches it off by default and
//!   keeps both with `--keep-siblings`; two members install side by side
//!   from one staging directory;
//! - the file an activation hook writes (`writes-content`) is owned like
//!   the site's files;
//! - a package that requires a newer PHP is blocked (`requirements_unmet`)
//!   before anything is staged or run: a fresh install installs nothing,
//!   a reinstall or replace keeps the plugin and its data.
//!
//! Gated like `ownership_e2e.rs`: every test returns at once unless
//! `APVM_E2E_SITES=1` and the harness address are set
//! (`eval "$(tests/e2e/sites/harness.sh env)"`). Tests run one at a time;
//! each resets the sites it touches with `harness.sh reset` when it ends,
//! also when it fails.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use apvm_sites::ops::model::{
    Activation, IfInstalled, OperationRequest, PackageSource, PlanOptions, PlanWarning,
};
use apvm_sites::ops::report::{ItemReport, Outcome, Report};
use apvm_sites::remote::{HostKeyPolicy, SshOptions};
use apvm_sites::{
    ClosureReporter, Code, Defaults, FamilyTraits, Inventory, PluginHint, PluginHints,
    PluginPackage, ProjectHints, Server, SessionOptions, Site, SiteEvent, SiteManager, SshSettings,
    Targets, VariantHint,
};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// One test at a time: they share the sites and the server's `/tmp`.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The harness, from `harness.sh env`.
struct Harness {
    /// The target's address as seen from here.
    host: String,
    /// Its SSH port.
    port: u16,
    /// The key every harness user accepts.
    key: PathBuf,
    /// The target's host keys.
    known_hosts: PathBuf,
    /// The harness's own ssh_config (aliases `apvm-e2e-<user>`), for checks.
    ssh_config: PathBuf,
}

impl Harness {
    /// The harness, when the E2E tests are enabled.
    fn get() -> Option<Self> {
        if std::env::var("APVM_E2E_SITES").as_deref() != Ok("1") {
            eprintln!("skipped: set APVM_E2E_SITES=1 (eval \"$(tests/e2e/sites/harness.sh env)\")");
            return None;
        }
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        Some(Self {
            host: var("APVM_E2E_SSH_HOST"),
            port: var("APVM_E2E_SSH_PORT").parse().unwrap(),
            key: var("APVM_E2E_SSH_KEY").into(),
            known_hosts: var("APVM_E2E_KNOWN_HOSTS").into(),
            ssh_config: var("APVM_E2E_SSH_CONFIG").into(),
        })
    }

    /// Run `command` as root on the target; it must succeed. Its stdout.
    ///
    /// # Arguments
    ///
    /// * `command` - Shell text for the target's root shell
    fn root(&self, command: &str) -> String {
        let out = Command::new("ssh")
            .arg("-F")
            .arg(&self.ssh_config)
            .args(["apvm-e2e-root", command])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// WP-CLI as site `id`'s owner, its stdout (`--skip-plugins` unless
    /// `load`).
    ///
    /// # Arguments
    ///
    /// * `id` - `single` or `ftpsite`
    /// * `args` - WP-CLI's arguments (shell text)
    fn wp(&self, id: &str, args: &str) -> String {
        let (owner, path) = site_of(id);
        self.root(&format!(
            "cd / && runuser -u {owner} -- wp --path={path} --url=http://{id}.test \
             --skip-themes {args}"
        ))
    }

    /// `slug`'s status and version on site `id` (`absent` when not
    /// installed).
    ///
    /// # Arguments
    ///
    /// * `id` - The site
    /// * `slug` - The plugin
    fn plugin(&self, id: &str, slug: &str) -> (String, String) {
        let out = self.wp(
            id,
            &format!(
                "--skip-plugins plugin list --name={slug} --fields=status,version \
                 --format=csv"
            ),
        );
        let line = out.lines().nth(1).unwrap_or("absent,").to_string();
        let (status, version) = line.split_once(',').unwrap();
        (status.into(), version.into())
    }

    /// An option's value on site `id` (`-` when it is not set).
    ///
    /// # Arguments
    ///
    /// * `id` - The site
    /// * `name` - The option
    fn option(&self, id: &str, name: &str) -> String {
        let out = self.wp(
            id,
            &format!("--skip-plugins option get {name} 2>/dev/null || echo -"),
        );
        out.trim().to_string()
    }

    /// `stat -c '%U:%G %a'` of every entry under `path` (sorted by path).
    ///
    /// # Arguments
    ///
    /// * `path` - An absolute path without quotes
    fn owners(&self, path: &str) -> Vec<String> {
        let out = self.root(&format!(
            "find '{path}' -exec stat -c '%n %U:%G %a %F' {{}} + | sort"
        ));
        out.lines().map(str::to_string).collect()
    }

    /// The identities' staging directories left in `/tmp`.
    fn staging_dirs(&self) -> String {
        self.root("ls -d /tmp/apvm.* 2>/dev/null || true")
    }

    /// Restore `sites` with `harness.sh reset`.
    ///
    /// # Arguments
    ///
    /// * `sites` - The harness's site ids
    fn reset(&self, sites: &[&str]) {
        let status = Command::new(harness_script())
            .arg("reset")
            .args(sites)
            .status()
            .unwrap();
        assert!(status.success(), "harness.sh reset {sites:?}");
    }
}

/// `tests/e2e/sites/harness.sh`.
fn harness_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh")
}

/// Resets the sites a test touched when it ends, panicking or not.
struct Restore {
    /// The sites.
    sites: &'static [&'static str],
}

impl Drop for Restore {
    /// Reset (a failure is ignored, so a failed test does not cascade).
    fn drop(&mut self) {
        let _ = Command::new(harness_script())
            .arg("reset")
            .args(self.sites)
            .status();
    }
}

/// A harness site's owner and WordPress path.
///
/// # Arguments
///
/// * `id` - `single` or `ftpsite`
fn site_of(id: &str) -> (&'static str, &'static str) {
    match id {
        "single" => ("www-data", "/var/www/single"),
        "ftpsite" => ("ftpuser", "/home/ftpuser/public_html"),
        other => panic!("unknown harness site {other}"),
    }
}

/// The guarded family (`guarded`, `guarded-pro`: one runs per request,
/// shared data), like BackWPup's.
fn hints() -> PluginHints {
    let plugin = |slug: &str, variant: &str| PluginHint {
        slug: slug.into(),
        variants: vec![VariantHint {
            name: variant.into(),
            marker: None,
        }],
    };
    PluginHints::new(vec![ProjectHints {
        name: "guarded".into(),
        plugins: vec![plugin("guarded", "free"), plugin("guarded-pro", "pro")],
        family: Some(FamilyTraits {
            conflicts_when_active: true,
            shared_data: true,
        }),
    }])
    .unwrap()
}

/// A zip of fixture plugin `slug` in `dir`, its main file's `Version`
/// set to `version` and `extra` header lines added; inspected.
///
/// # Arguments
///
/// * `dir` - Where the zip goes
/// * `slug` - The fixture (`tests/e2e/sites/fixtures/plugins/<slug>`)
/// * `version` - The `Version` header
/// * `extra` - More header lines (` * Requires PHP: 99.0`)
fn fixture_zip(dir: &Path, slug: &str, version: &str, extra: &str) -> PluginPackage {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/e2e/sites/fixtures/plugins")
        .join(slug);
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    for relative in files {
        let mut bytes = std::fs::read(root.join(&relative)).unwrap();
        let name = relative.to_str().unwrap();
        if name == format!("{slug}.php") || (slug == "guarded-pro" && name == "guarded.php") {
            let text = String::from_utf8(bytes).unwrap();
            let text = text
                .replace(
                    " * Version: 1.0.0",
                    &format!(" * Version: {version}{extra}"),
                )
                .into_bytes();
            bytes = text;
        }
        writer
            .start_file(format!("{slug}/{name}"), options)
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    let bytes = writer.finish().unwrap().into_inner();
    let path = dir.join(format!("{slug}-{version}.zip"));
    std::fs::write(&path, bytes).unwrap();
    PluginPackage::inspect(&path, &hints()).unwrap()
}

/// Every file under `dir`, relative to `root`.
///
/// # Arguments
///
/// * `root` - The plugin's folder
/// * `dir` - The folder being read
/// * `files` - Receives the paths
fn collect(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, files);
        } else {
            files.push(path.strip_prefix(root).unwrap().to_path_buf());
        }
    }
}

/// An inventory with harness site `id` reached as `deploy`, and the
/// manager over it; the sandbox keeps the transport's files.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `id` - `single` or `ftpsite`
fn manager(harness: &Harness, id: &str) -> (SiteManager, tempfile::TempDir) {
    let sandbox = tempfile::Builder::new()
        .prefix("apvm-install-e2e-")
        .tempdir_in("/tmp")
        .unwrap();
    std::fs::create_dir(sandbox.path().join("home")).unwrap();
    let config = sandbox.path().join("ssh_config");
    std::fs::write(&config, "").unwrap();
    let mut inventory = Inventory::new();
    let defaults = SshSettings {
        ssh_config_file: Some(config.to_str().unwrap().into()),
        connect_timeout_secs: Some(10),
        ..SshSettings::default()
    };
    inventory.set_defaults(Defaults { ssh: defaults }).unwrap();
    let mut server = Server::new("harness", &harness.host);
    server.ssh = SshSettings {
        user: Some("deploy".into()),
        port: Some(harness.port),
        identity_file: Some(harness.key.to_str().unwrap().into()),
        known_hosts_file: Some(harness.known_hosts.to_str().unwrap().into()),
        ..SshSettings::default()
    };
    inventory.add_server(server).unwrap();
    let mut site = Site::new(id, "harness", site_of(id).1);
    site.url = Some(format!("http://{id}.test"));
    site.command_timeout_secs = Some(120);
    inventory.add_site(site).unwrap();
    let options = SshOptions::new()
        .with_host_keys(HostKeyPolicy::Strict)
        .with_home(sandbox.path().join("home"))
        .with_config_dir(sandbox.path());
    let manager = SiteManager::new(inventory, hints(), SessionOptions::new(options));
    (manager, sandbox)
}

/// What one install run did.
struct Installed {
    /// The report.
    report: Report,
    /// The plan's site warnings.
    warnings: Vec<PlanWarning>,
    /// Every command label reported.
    commands: Vec<String>,
}

impl Installed {
    /// The item of `slug`.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    fn item(&self, slug: &str) -> &ItemReport {
        self.report.sites[0]
            .items
            .iter()
            .find(|item| item.slug.as_str() == slug)
            .unwrap()
    }

    /// `(outcome, code)` of `slug`'s item.
    ///
    /// # Arguments
    ///
    /// * `slug` - The plugin
    fn result(&self, slug: &str) -> (Outcome, Option<Code>) {
        let item = self.item(slug);
        (item.outcome, item.code)
    }
}

/// Plan and apply an install of `packages` on site `id`.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `id` - The site
/// * `packages` - The zips
/// * `policy` - `--if-installed`
/// * `activate` - `--activate`
async fn install(
    harness: &Harness,
    id: &str,
    packages: Vec<PluginPackage>,
    policy: IfInstalled,
    activate: Option<Activation>,
) -> Installed {
    let (manager, _sandbox) = manager(harness, id);
    let request = OperationRequest::Install {
        sources: packages.into_iter().map(PackageSource::zip).collect(),
        policy,
        activate,
        health_check: true,
    };
    let targets = Targets::new().with_sites([id]);
    let events = Mutex::new(Vec::new());
    let reporter = ClosureReporter::new(|event: &SiteEvent| {
        if let SiteEvent::Command { command, .. } = event {
            events.lock().unwrap().push(command.command.clone());
        }
    });
    let plan = manager
        .plan(request, PlanOptions::default(), &targets, &reporter)
        .await
        .unwrap();
    assert!(plan.failed().is_empty(), "{:?}", plan.failed());
    let warnings = plan.sites()[0].warnings.clone();
    let report = manager
        .apply(plan.bind(Vec::new()).unwrap(), &reporter)
        .await;
    Installed {
        report,
        warnings,
        commands: events.into_inner().unwrap(),
    }
}

/// `--activate` with `keep_siblings`.
///
/// # Arguments
///
/// * `keep_siblings` - Keep an active sibling active
fn activate(keep_siblings: bool) -> Option<Activation> {
    Some(Activation {
        network: false,
        keep_siblings,
    })
}

#[tokio::test]
async fn a_fresh_install_is_owned_like_the_plugins_dir_and_leaves_no_staging() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore {
        sites: &["single", "ftpsite"],
    };
    harness.reset(&["single", "ftpsite"]);
    let dir = tempfile::tempdir().unwrap();
    for (id, owner) in [
        ("single", "www-data:www-data"),
        ("ftpsite", "ftpuser:www-data"),
    ] {
        let packages = vec![fixture_zip(dir.path(), "basic", "1.0.0", "")];
        let run = install(&harness, id, packages, IfInstalled::Fail, None).await;
        assert_eq!(
            run.result("basic"),
            (Outcome::Done, None),
            "{id}: {:?}",
            run.report
        );
        assert!(run.report.ok() && run.report.files_changed());
        assert!(
            run.report.sites[0].warnings.is_empty(),
            "{:?}",
            run.report.sites[0].warnings
        );
        let staged: Vec<&str> = run
            .commands
            .iter()
            .map(String::as_str)
            .filter(|c| c.starts_with("staging "))
            .collect();
        assert_eq!(
            staged,
            [
                "staging create",
                "staging space",
                "staging upload",
                "staging verify",
                "staging remove"
            ],
            "{:?}",
            run.commands
        );
        assert_eq!(
            harness.plugin(id, "basic"),
            ("inactive".into(), "1.0.0".into())
        );
        let tree = format!("{}/wp-content/plugins/basic", site_of(id).1);
        for line in harness.owners(&tree) {
            assert!(line.contains(&format!(" {owner} ")), "{id}: {line}");
            if id == "ftpsite" {
                // Group read/write, setgid directories (the umask
                // relaxation, plan §6.1 item 5).
                let ok = line.ends_with(" 2775 directory") || line.ends_with(" 664 regular file");
                assert!(ok, "{line}");
            }
        }
        assert_eq!(harness.staging_dirs(), "", "{id}");
    }
}

#[tokio::test]
async fn replace_over_an_active_plugin_keeps_it_active_with_the_new_version() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore { sites: &["single"] };
    harness.reset(&["single"]);
    let dir = tempfile::tempdir().unwrap();
    let first = vec![fixture_zip(dir.path(), "basic", "1.0.0", "")];
    let run = install(
        &harness,
        "single",
        first,
        IfInstalled::Fail,
        activate(false),
    )
    .await;
    assert_eq!(
        run.result("basic"),
        (Outcome::Done, None),
        "{:?}",
        run.report
    );
    assert_eq!(harness.option("single", "apvm_fx_basic_activations"), "1");
    let second = vec![fixture_zip(dir.path(), "basic", "2.0.0", "")];
    let run = install(&harness, "single", second, IfInstalled::Replace, None).await;
    assert_eq!(
        run.result("basic"),
        (Outcome::Done, None),
        "{:?}",
        run.report
    );
    let force = run
        .commands
        .iter()
        .any(|c| c.starts_with("wp plugin install ") && c.ends_with(" --force"));
    assert!(force, "{:?}", run.commands);
    assert_eq!(
        harness.plugin("single", "basic"),
        ("active".into(), "2.0.0".into())
    );
    // Like an update: no activation hook ran, the data stayed.
    assert_eq!(harness.option("single", "apvm_fx_basic_activations"), "1");
    assert_eq!(harness.staging_dirs(), "");
}

#[tokio::test]
async fn reinstall_wipes_the_data_and_restores_the_activation_skip_and_fail_change_nothing() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore { sites: &["single"] };
    harness.reset(&["single"]);
    let dir = tempfile::tempdir().unwrap();
    let zip = |version| vec![fixture_zip(dir.path(), "basic", version, "")];
    let run = install(
        &harness,
        "single",
        zip("1.0.0"),
        IfInstalled::Fail,
        activate(false),
    )
    .await;
    assert_eq!(run.result("basic"), (Outcome::Done, None));
    harness.wp(
        "single",
        "--skip-plugins option update apvm_fx_basic_activations 7",
    );
    // `skip` and `fail`: nothing staged, nothing changed.
    for (policy, want) in [
        (IfInstalled::Skip, (Outcome::Skipped, None)),
        (
            IfInstalled::Fail,
            (Outcome::Blocked, Some(Code::AlreadyInstalled)),
        ),
    ] {
        let run = install(&harness, "single", zip("2.0.0"), policy, None).await;
        assert_eq!(run.result("basic"), want, "{policy:?}");
        assert!(
            !run.commands.iter().any(|c| c.starts_with("staging ")),
            "{:?}",
            run.commands
        );
        assert_eq!(
            harness.plugin("single", "basic"),
            ("active".into(), "1.0.0".into())
        );
    }
    // `reinstall`: deactivated (hook: deactivations 1), uninstalled
    // (uninstall.php deletes both counters), installed, activated again
    // (activations 1).
    let run = install(
        &harness,
        "single",
        zip("2.0.0"),
        IfInstalled::Reinstall,
        None,
    )
    .await;
    assert_eq!(
        run.result("basic"),
        (Outcome::Done, None),
        "{:?}",
        run.report
    );
    assert_eq!(
        harness.plugin("single", "basic"),
        ("active".into(), "2.0.0".into())
    );
    assert_eq!(harness.option("single", "apvm_fx_basic_activations"), "1");
    assert_eq!(harness.option("single", "apvm_fx_basic_deactivations"), "-");
    assert_eq!(harness.staging_dirs(), "");
}

#[tokio::test]
async fn activating_next_to_an_active_sibling_switches_unless_siblings_are_kept() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore { sites: &["single"] };
    let dir = tempfile::tempdir().unwrap();
    for keep_siblings in [false, true] {
        harness.reset(&["single"]);
        let free = vec![fixture_zip(dir.path(), "guarded", "1.0.0", "")];
        let run = install(&harness, "single", free, IfInstalled::Fail, activate(false)).await;
        assert_eq!(
            run.result("guarded"),
            (Outcome::Done, None),
            "{:?}",
            run.report
        );
        let pro = vec![fixture_zip(dir.path(), "guarded-pro", "1.0.0", "")];
        let run = install(
            &harness,
            "single",
            pro,
            IfInstalled::Fail,
            activate(keep_siblings),
        )
        .await;
        let case = format!("keep_siblings {keep_siblings}");
        assert_eq!(
            run.result("guarded-pro"),
            (Outcome::Done, None),
            "{case}: {:?}",
            run.report
        );
        assert_eq!(
            harness.plugin("single", "guarded-pro").0,
            "active",
            "{case}"
        );
        let free_now = if keep_siblings { "active" } else { "inactive" };
        assert_eq!(harness.plugin("single", "guarded").0, free_now, "{case}");
        let switched = run
            .commands
            .contains(&"wp plugin deactivate guarded".to_string());
        assert_eq!(switched, !keep_siblings, "{case}: {:?}", run.commands);
    }
}

#[tokio::test]
async fn two_family_members_install_side_by_side_from_one_staging_directory() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore { sites: &["single"] };
    harness.reset(&["single"]);
    let dir = tempfile::tempdir().unwrap();
    let packages = vec![
        fixture_zip(dir.path(), "guarded", "1.0.0", ""),
        fixture_zip(dir.path(), "guarded-pro", "1.0.0", ""),
    ];
    let run = install(&harness, "single", packages, IfInstalled::Fail, None).await;
    for slug in ["guarded", "guarded-pro"] {
        assert_eq!(
            run.result(slug),
            (Outcome::Done, None),
            "{slug}: {:?}",
            run.report
        );
        assert_eq!(
            harness.plugin("single", slug),
            ("inactive".into(), "1.0.0".into())
        );
    }
    let installs: Vec<&String> = run
        .commands
        .iter()
        .filter(|c| c.starts_with("wp plugin install "))
        .collect();
    assert_eq!(installs.len(), 2, "{:?}", run.commands);
    // Both from one directory: package-1 and package-2.
    let dir_of = |c: &str| c.rsplit_once('/').unwrap().0.to_string();
    assert_eq!(dir_of(installs[0]), dir_of(installs[1]));
    assert!(installs[0].ends_with("/package-1.zip") && installs[1].ends_with("/package-2.zip"));
    // Create, two spaces, two uploads, two verifies, remove.
    let staged = run
        .commands
        .iter()
        .filter(|c| c.starts_with("staging "))
        .count();
    assert_eq!(staged, 8, "{:?}", run.commands);
    assert_eq!(harness.staging_dirs(), "");
}

#[tokio::test]
async fn an_activation_hooks_side_effect_file_is_owned_like_the_site() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore {
        sites: &["single", "ftpsite"],
    };
    harness.reset(&["single", "ftpsite"]);
    let dir = tempfile::tempdir().unwrap();
    for (id, owner, modes) in [
        ("single", "www-data:www-data", None),
        ("ftpsite", "ftpuser:www-data", Some(("2775", "664"))),
    ] {
        let packages = vec![fixture_zip(dir.path(), "writes-content", "1.0.0", "")];
        let run = install(&harness, id, packages, IfInstalled::Fail, activate(false)).await;
        assert_eq!(
            run.result("writes-content"),
            (Outcome::Done, None),
            "{id}: {:?}",
            run.report
        );
        let written = format!("{}/wp-content/apvm-fx-writes-content", site_of(id).1);
        let lines = harness.owners(&written);
        assert_eq!(lines.len(), 2, "{lines:?}");
        for line in lines {
            assert!(line.contains(&format!(" {owner} ")), "{id}: {line}");
            if let Some((dir_mode, file_mode)) = modes {
                let ok = line.ends_with(&format!(" {dir_mode} directory"))
                    || line.ends_with(&format!(" {file_mode} regular file"));
                assert!(ok, "{line}");
            }
        }
    }
}

#[tokio::test]
async fn a_package_requiring_a_newer_php_is_blocked_and_a_reinstall_keeps_the_plugin_and_data() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _restore = Restore { sites: &["single"] };
    harness.reset(&["single"]);
    let dir = tempfile::tempdir().unwrap();
    let needy = |version| {
        vec![fixture_zip(
            dir.path(),
            "basic",
            version,
            "\n * Requires PHP: 99.0",
        )]
    };
    let blocked = |run: &Installed| {
        let item = run.item("basic");
        assert_eq!(
            (item.outcome, item.code),
            (Outcome::Blocked, Some(Code::RequirementsUnmet)),
            "{:?}",
            run.report
        );
        let message = item.message.as_deref().unwrap_or_default();
        assert!(message.contains("PHP '99.0'"), "{message}");
        // Nothing staged or sent: no plugin command, no staging call.
        assert!(
            !run.commands
                .iter()
                .any(|c| c.starts_with("staging ") || c.starts_with("wp plugin install")),
            "{:?}",
            run.commands
        );
        assert!(!run.report.files_changed());
        // The requirement is the block's reason, not a plan warning.
        assert!(run.warnings.is_empty(), "{:?}", run.warnings);
    };
    // Fresh: blocked at plan time (WordPress would refuse it).
    let run = install(&harness, "single", needy("1.0.0"), IfInstalled::Fail, None).await;
    blocked(&run);
    assert_eq!(harness.plugin("single", "basic").0, "absent");
    // Reinstall over an active plugin with data: blocked before its
    // deactivation and uninstall routine, so plugin and data stay.
    let ok = vec![fixture_zip(dir.path(), "basic", "1.0.0", "")];
    let run = install(&harness, "single", ok, IfInstalled::Fail, activate(false)).await;
    assert_eq!(
        run.result("basic"),
        (Outcome::Done, None),
        "{:?}",
        run.report
    );
    harness.wp(
        "single",
        "--skip-plugins option update apvm_fx_basic_activations 7",
    );
    for policy in [IfInstalled::Reinstall, IfInstalled::Replace] {
        let run = install(&harness, "single", needy("2.0.0"), policy, None).await;
        blocked(&run);
        assert_eq!(
            harness.plugin("single", "basic"),
            ("active".into(), "1.0.0".into()),
            "{policy:?}"
        );
        assert_eq!(harness.option("single", "apvm_fx_basic_activations"), "7");
        assert_eq!(harness.option("single", "apvm_fx_basic_deactivations"), "-");
    }
    assert_eq!(harness.staging_dirs(), "");
}

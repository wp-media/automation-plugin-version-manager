//! The ownership step (plan §6.8, P6.3) against the E2E harness's real
//! server (`tests/e2e/sites/`), as `deploy` (sudo: `(www-data)`,
//! `(ftpuser)`, and root only for `chown` and `stat`), through
//! [`SiteManager`] plan and apply of `apvm wp ownership --fix`:
//!
//! - `mirror-root` on `single`: a foreign (`ftpuser`) tree with links to
//!   the harness sentinel and a root-owned file is handed to
//!   `www-data:www-data`; the links' targets and the root-owned file keep
//!   their owners, and the root-owned file is reported;
//! - `mirror-root` on `ftpsite` (which `deploy` cannot reach): repaired
//!   through absolute paths and root's `stat`, then its group bits;
//! - a hardlinked file or a symlinked slug: refused, nothing run as root;
//! - `mirror` (the default): a foreign tree is reported with the commands,
//!   and no root command runs (sudo's log);
//! - an `ftpsite` tree made by `ftpuser` with umask `0022` is repaired to
//!   `ftpuser:www-data` + group bits + setgid without root; one installed
//!   with the `--exec` umask relaxation needs no repair.
//!
//! Gated like `probe_e2e.rs`: every test returns at once unless
//! `APVM_E2E_SITES=1` and the harness address are set
//! (`eval "$(tests/e2e/sites/harness.sh env)"`). Tests run one at a time
//! and remove what they create (also when they fail).
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

use apvm_sites::ops::model::{OperationRequest, PlanOptions, PluginSelection};
use apvm_sites::ops::ownership::Rung;
use apvm_sites::ops::report::{ItemReport, Outcome};
use apvm_sites::remote::{HostKeyPolicy, SshOptions};
use apvm_sites::wp::Slug;
use apvm_sites::{
    Code, Defaults, Inventory, NullReporter, OwnershipPolicy, PluginHints, Server, SessionOptions,
    Site, SiteManager, SshSettings, Targets,
};

/// One test at a time: they share the sites.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The test plugin's slug.
const SLUG: &str = "apvm-own";

/// The harness's root-owned sentinel (plan §3.5 [harness.root-repair-guards]).
const SENTINEL: &str = "/usr/local/share/apvm-e2e/sentinel";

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
    /// The harness's own ssh_config (aliases `apvm-e2e-<user>`), for setup.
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

    /// Run `command` as root on the target; it must succeed.
    ///
    /// # Arguments
    ///
    /// * `command` - Shell text for the target's root shell
    fn root(&self, command: &str) -> String {
        let out = self.root_output(command);
        assert!(
            out.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// Run `command` as root on the target, whatever its status.
    ///
    /// # Arguments
    ///
    /// * `command` - Shell text for the target's root shell
    fn root_output(&self, command: &str) -> std::process::Output {
        Command::new("ssh")
            .arg("-F")
            .arg(&self.ssh_config)
            .args(["apvm-e2e-root", command])
            .output()
            .unwrap()
    }

    /// `stat -c '%U:%G %a'` of `path` (a link itself, never its target).
    ///
    /// # Arguments
    ///
    /// * `path` - An absolute path without single quotes
    fn owner(&self, path: &str) -> String {
        self.root(&format!("stat -c '%U:%G %a' -- '{path}'"))
    }

    /// How many root `chown`s sudo has logged so far.
    fn root_chowns(&self) -> usize {
        let log = self.root("cat /var/log/apvm-e2e-sudo.log 2>/dev/null || true");
        log.lines()
            .filter(|line| line.contains("USER=root") && line.contains("chown"))
            .count()
    }
}

/// Runs a root command when a test ends, panicking or not.
struct Undo<'a> {
    /// The harness.
    harness: &'a Harness,
    /// Idempotent shell text for root.
    command: String,
}

impl Drop for Undo<'_> {
    /// Run the command (its failure ignored: a failed test must not
    /// cascade).
    fn drop(&mut self) {
        let _ = self.harness.root_output(&self.command);
    }
}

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

/// Shell text that writes plugin `slug`'s main file in the current
/// directory's `slug/` folder (root's umask: `0755`/`0644`).
///
/// # Arguments
///
/// * `slug` - The folder and file name
fn make_plugin(slug: &str) -> String {
    format!(
        "mkdir -p {slug}/sub && printf '<?php\\n/*\\nPlugin Name: Own\\nVersion: 1.0\\n*/\\n' \
         > {slug}/{slug}.php && printf 'x\\n' > {slug}/sub/data.txt"
    )
}

/// An inventory with harness site `id` reached as `deploy`, its
/// `ownership` set to `policy`, and the manager over it; the sandbox
/// keeps the transport's files.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `id` - `single` or `ftpsite`
/// * `policy` - The site's `ownership`
fn manager(
    harness: &Harness,
    id: &str,
    policy: OwnershipPolicy,
) -> (SiteManager, tempfile::TempDir) {
    let sandbox = tempfile::Builder::new()
        .prefix("apvm-own-e2e-")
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
    let path = plugins(id).trim_end_matches("/wp-content/plugins");
    let mut site = Site::new(id, "harness", path);
    site.url = Some(format!("http://{id}.test"));
    site.command_timeout_secs = Some(120);
    site.ownership = Some(policy);
    inventory.add_site(site).unwrap();
    let options = SshOptions::new()
        .with_host_keys(HostKeyPolicy::Strict)
        .with_home(sandbox.path().join("home"))
        .with_config_dir(sandbox.path());
    let manager = SiteManager::new(
        inventory,
        PluginHints::default(),
        SessionOptions::new(options),
    );
    (manager, sandbox)
}

/// Plan and apply `apvm wp ownership --fix` of `slug` on site `id`.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `id` - The site
/// * `policy` - The site's `ownership`
/// * `slug` - The plugin
/// * `fix` - Repair
async fn ownership(
    harness: &Harness,
    id: &str,
    policy: OwnershipPolicy,
    slug: &str,
    fix: bool,
) -> ItemReport {
    let (manager, _sandbox) = manager(harness, id, policy);
    let request = OperationRequest::Ownership {
        plugins: PluginSelection::Slugs(vec![Slug::new(slug).unwrap()]),
        fix,
    };
    let targets = Targets::new().with_sites([id]);
    let plan = manager
        .plan(request, PlanOptions::default(), &targets, &NullReporter)
        .await
        .unwrap();
    assert!(plan.failed().is_empty(), "{:?}", plan.failed());
    let report = manager
        .apply(plan.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    report.sites[0].items[0].clone()
}

#[tokio::test]
async fn mirror_root_hands_foreign_entries_over_and_leaves_links_and_root_files() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let dir = plugins("single");
    let tree = format!("{dir}/{SLUG}");
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tree}'"),
    };
    harness.root(&format!(
        "cd '{dir}' && {} && ln -s {SENTINEL} {SLUG}/link && ln -s /usr/local/share/apvm-e2e \
         {SLUG}/dirlink && chown -R -h ftpuser:ftpuser {SLUG} && touch {SLUG}/sub/root-owned",
        make_plugin(SLUG)
    ));
    let chowns = harness.root_chowns();
    let item = ownership(&harness, "single", OwnershipPolicy::MirrorRoot, SLUG, true).await;
    // The root-owned file is never handed over: reported, with commands.
    assert_eq!(
        (item.outcome, item.code),
        (Outcome::Failed, Some(Code::OwnershipUnfixable)),
        "{item:?}"
    );
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(
        owned.findings.owner.entries,
        [format!("{tree}/sub/root-owned")]
    );
    assert_eq!(owned.root_skipped.len(), 1, "{owned:?}");
    assert!(owned.root_skipped[0].starts_with("+0:+0"));
    assert_eq!(
        owned.repairs.iter().map(|r| r.rung).collect::<Vec<_>>(),
        [Rung::Root]
    );
    assert_eq!(owned.repairs[0].exit_code, Some(0), "{owned:?}");
    assert!(owned.repairs[0].command.contains("chown -R -P -h --from=+"));
    assert_eq!(harness.root_chowns(), chowns + 1);
    for entry in ["", "/sub", "/sub/data.txt", "/link", "/dirlink"] {
        let path = format!("{tree}{entry}");
        assert!(
            harness.owner(&path).starts_with("www-data:www-data "),
            "{path}"
        );
    }
    assert!(
        harness
            .owner(&format!("{tree}/sub/root-owned"))
            .starts_with("root:root ")
    );
    assert!(harness.owner(SENTINEL).starts_with("root:root "));
    assert!(
        harness
            .owner("/usr/local/share/apvm-e2e")
            .starts_with("root:root ")
    );
}

#[tokio::test]
async fn mirror_root_reaches_a_site_the_login_user_cannot() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let dir = plugins("ftpsite");
    let tree = format!("{dir}/{SLUG}");
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tree}'"),
    };
    // A tree www-data made (0755/0644, no setgid): foreign on ftpsite.
    harness.root(&format!(
        "cd '{dir}' && {} && chown -R www-data:www-data {SLUG} && chmod -R g-s {SLUG}",
        make_plugin(SLUG)
    ));
    let item = ownership(&harness, "ftpsite", OwnershipPolicy::MirrorRoot, SLUG, true).await;
    assert_eq!((item.outcome, item.code), (Outcome::Done, None), "{item:?}");
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(
        owned.repairs.iter().map(|r| r.rung).collect::<Vec<_>>(),
        [Rung::Root, Rung::Modes, Rung::Modes]
    );
    for (entry, mode) in [("", "2775"), ("/sub", "2775"), ("/sub/data.txt", "664")] {
        let path = format!("{tree}{entry}");
        assert_eq!(
            harness.owner(&path),
            format!("ftpuser:www-data {mode}"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn hardlinks_and_symlinked_slugs_are_refused_and_nothing_runs_as_root() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let dir = plugins("single");
    let tree = format!("{dir}/{SLUG}");
    let real = "/var/www/apvm-e2e-real";
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tree}' '{dir}/apvm-link' '{real}'"),
    };
    // A hardlinked file inside a foreign tree.
    harness.root(&format!(
        "cd '{dir}' && {} && ln {SLUG}/sub/data.txt {SLUG}/hard && chown -R ftpuser:ftpuser {SLUG}",
        make_plugin(SLUG)
    ));
    let chowns = harness.root_chowns();
    let item = ownership(&harness, "single", OwnershipPolicy::MirrorRoot, SLUG, true).await;
    assert_eq!(item.code, Some(Code::OwnershipUnfixable), "{item:?}");
    let owned = item.ownership.as_ref().unwrap();
    let refused = owned.root_refused.as_deref().unwrap();
    assert!(
        refused.starts_with("the plugin has multi-linked files"),
        "{refused}"
    );
    assert!(owned.repairs.is_empty());
    assert!(harness.owner(&tree).starts_with("ftpuser:ftpuser "));
    // A slug that is a link (owned by ftpuser) to a tree elsewhere.
    harness.root(&format!(
        "mkdir -p {real} && cd {real} && {} && chown -R ftpuser:ftpuser {real} && \
         ln -s {real}/apvm-link '{dir}/apvm-link' && chown -h ftpuser:ftpuser '{dir}/apvm-link'",
        make_plugin("apvm-link")
    ));
    let item = ownership(
        &harness,
        "single",
        OwnershipPolicy::MirrorRoot,
        "apvm-link",
        true,
    )
    .await;
    assert_eq!(item.code, Some(Code::OwnershipUnfixable), "{item:?}");
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(
        owned.root_refused.as_deref(),
        Some("root's stat shows a symbolic link, not a directory")
    );
    assert!(
        harness
            .owner(&format!("{real}/apvm-link"))
            .starts_with("ftpuser:ftpuser ")
    );
    assert_eq!(harness.root_chowns(), chowns, "no root chown ran");
}

#[tokio::test]
async fn mirror_reports_a_foreign_tree_with_commands_and_runs_no_root() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let dir = plugins("single");
    let tree = format!("{dir}/{SLUG}");
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tree}'"),
    };
    harness.root(&format!(
        "cd '{dir}' && {} && chown -R ftpuser:ftpuser {SLUG}",
        make_plugin(SLUG)
    ));
    let chowns = harness.root_chowns();
    let item = ownership(&harness, "single", OwnershipPolicy::Mirror, SLUG, true).await;
    assert_eq!(
        (item.outcome, item.code),
        (Outcome::Failed, Some(Code::OwnershipUnfixable)),
        "{item:?}"
    );
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(owned.findings.owner.count, 4, "{owned:?}");
    assert!(owned.repairs.is_empty());
    assert_eq!(
        owned.commands,
        [format!("chown -R -P -h -- +33:+33 '{tree}'")]
    );
    let message = item.message.as_deref().unwrap();
    assert!(
        message.contains("an administrator can run, as root: chown"),
        "{message}"
    );
    assert_eq!(harness.root_chowns(), chowns, "no root chown ran");
    assert!(harness.owner(&tree).starts_with("ftpuser:ftpuser "));
}

#[tokio::test]
async fn an_ftpuser_tree_made_with_umask_0022_is_repaired_without_root() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let dir = plugins("ftpsite");
    let tree = format!("{dir}/{SLUG}");
    let stage = "/home/ftpuser/apvm-e2e-stage";
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tree}' {stage}"),
    };
    // Made outside the setgid tree, then moved in: ftpuser:ftpuser,
    // 0755/0644, no setgid (as WordPress's own install with umask 0022).
    harness.root(&format!(
        "runuser -u ftpuser -- sh -c \"umask 022 && mkdir -p {stage} && cd {stage} && {} && \
         mv {SLUG} '{dir}/'\"",
        make_plugin(SLUG)
    ));
    assert!(harness.owner(&tree).starts_with("ftpuser:ftpuser 755"));
    let chowns = harness.root_chowns();
    let item = ownership(&harness, "ftpsite", OwnershipPolicy::Mirror, SLUG, true).await;
    assert_eq!((item.outcome, item.code), (Outcome::Done, None), "{item:?}");
    let owned = item.ownership.as_ref().unwrap();
    assert_eq!(
        owned.repairs.iter().map(|r| r.rung).collect::<Vec<_>>(),
        [Rung::Group, Rung::Modes, Rung::Modes]
    );
    for (entry, mode) in [("", "2775"), ("/sub", "2775"), ("/sub/data.txt", "664")] {
        let path = format!("{tree}{entry}");
        assert_eq!(
            harness.owner(&path),
            format!("ftpuser:www-data {mode}"),
            "{path}"
        );
    }
    assert_eq!(harness.root_chowns(), chowns, "no root");
}

#[tokio::test]
async fn an_install_with_the_umask_relaxation_needs_no_repair() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let dir = plugins("ftpsite");
    let tree = format!("{dir}/{SLUG}");
    let zip = "/tmp/apvm-e2e-own.zip";
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tree}' {zip}"),
    };
    // A zip of the plugin, installed by WP-CLI as ftpuser (umask 0022,
    // primary group ftpuser) with the relaxation every apvm call carries.
    harness.root(&format!(
        "php -r '$z = new ZipArchive; $z->open(\"{zip}\", ZipArchive::CREATE); \
         $z->addFromString(\"{SLUG}/{SLUG}.php\", \"<?php\\n/*\\nPlugin Name: Own\\nVersion: 1.0\\n*/\\n\"); \
         $z->addFromString(\"{SLUG}/sub/data.txt\", \"x\\n\"); $z->close();' && chmod 644 {zip} && \
         cd / && runuser -u ftpuser -- sh -c \"umask 022 && wp --path=/home/ftpuser/public_html \
         --skip-packages --exec='umask(umask() & ~0070);' plugin install {zip}\""
    ));
    let item = ownership(&harness, "ftpsite", OwnershipPolicy::Mirror, SLUG, false).await;
    assert_eq!((item.outcome, item.code), (Outcome::Done, None), "{item:?}");
    let owned = item.ownership.as_ref().unwrap();
    assert!(owned.repairs.is_empty());
    assert!(owned.findings.is_clean());
    assert!(
        harness
            .owner(&format!("{tree}/sub"))
            .starts_with("ftpuser:www-data 2775")
    );
}

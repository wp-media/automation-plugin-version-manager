//! The ownership step (plan §6.8, P6.3) against the E2E harness's real
//! server (`tests/e2e/sites/`), as `deploy` (sudo: `(www-data)`,
//! `(ftpuser)`, and root for `chown` and `stat`: the harness grants the
//! root `chown` so the tests prove apvm never uses it), through
//! [`SiteManager`] plan and apply of `apvm wp ownership [--fix]` and of
//! an uninstall:
//!
//! - no policy, with or without `--fix`, runs anything as root but `stat`
//!   (every test reads sudo's log, which must grow, one line per entry),
//!   even with a foreign tree holding links to the root-owned sentinel and
//!   a root-owned file; nothing changes there;
//! - `mirror-root` acts as `mirror` on `single` and on `ftpsite` (which
//!   `deploy` cannot reach): a foreign tree is reported with the reviewed
//!   administrator commands, and its report says it acts as `mirror`;
//! - before a removal, a foreign tree blocks the uninstall;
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

    /// sudo's log lines so far (one per entry: `loglinelen=0`).
    fn sudo_log(&self) -> Vec<String> {
        let log = self.root("cat /var/log/apvm-e2e-sudo.log 2>/dev/null || true");
        log.lines().map(str::to_string).collect()
    }

    /// The log lines since `before` (its length then): there must be some
    /// (the test ran through sudo), and every one that ran as root must be
    /// `/usr/bin/stat` (the only root command apvm has).
    ///
    /// # Arguments
    ///
    /// * `before` - `sudo_log().len()` when the test started
    fn assert_root_ran_only_stat(&self, before: usize) {
        let log = self.sudo_log();
        let new = log.get(before..).unwrap_or_default();
        assert!(!new.is_empty(), "sudo's log did not grow: is it written?");
        for line in new.iter().filter(|line| line.contains("USER=root")) {
            assert!(line.contains("COMMAND=/usr/bin/stat "), "root ran: {line}");
        }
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

/// Plan and apply `request` on site `id`: the report of its one item.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `id` - The site
/// * `policy` - The site's `ownership`
/// * `request` - What to do
async fn apply(
    harness: &Harness,
    id: &str,
    policy: OwnershipPolicy,
    request: OperationRequest,
) -> ItemReport {
    let (manager, _sandbox) = manager(harness, id, policy);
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

/// Plan and apply `apvm wp ownership [--fix]` of `slug` on site `id`.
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
    let request = OperationRequest::Ownership {
        plugins: PluginSelection::Slugs(vec![Slug::new(slug).unwrap()]),
        fix,
    };
    apply(harness, id, policy, request).await
}

/// The administrator's gated `chown` of a foreign tree at `tree`: it runs
/// only when no multi-linked file is found.
///
/// # Arguments
///
/// * `tree` - The plugin's folder
/// * `owner` - The expected `+uid:+gid`
fn gated_chown(tree: &str, owner: &str) -> String {
    format!(
        "l=$(find '{tree}' ! -type d -links +1 -print) && test -z \"$l\" && \
         chown -R -P -h -- {owner} '{tree}'"
    )
}

#[tokio::test]
async fn no_policy_runs_a_root_chown_even_with_root_owned_entries_and_links() {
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
    let before = harness.sudo_log().len();
    for policy in OwnershipPolicy::ALL {
        for fix in [true, false] {
            let item = ownership(&harness, "single", policy, SLUG, fix).await;
            if policy == OwnershipPolicy::Off {
                // Skipped at plan time: not checked, no lock, nothing sent.
                assert_eq!(
                    (item.outcome, item.code),
                    (Outcome::Skipped, None),
                    "{item:?}"
                );
                assert_eq!(
                    item.message.as_deref(),
                    Some(apvm_sites::ops::report::OWNERSHIP_OFF)
                );
                assert!(item.ownership.is_none(), "{item:?}");
                continue;
            }
            assert_eq!(
                (item.outcome, item.code),
                (Outcome::Failed, Some(Code::OwnershipUnfixable)),
                "{policy} {fix}: {item:?}"
            );
            let owned = item.ownership.as_ref().unwrap();
            assert!(owned.repairs.is_empty(), "{policy} {fix}: {owned:?}");
            assert_eq!(owned.findings.owner.count, 7, "{owned:?}");
            assert_eq!(owned.commands, [gated_chown(&tree, "+33:+33")]);
        }
    }
    harness.assert_root_ran_only_stat(before);
    for entry in ["", "/sub", "/sub/data.txt", "/link", "/dirlink"] {
        let path = format!("{tree}{entry}");
        assert!(
            harness.owner(&path).starts_with("ftpuser:ftpuser "),
            "{path}"
        );
    }
    assert!(
        harness
            .owner(&format!("{tree}/sub/root-owned"))
            .starts_with("root:root ")
    );
    assert!(harness.owner(SENTINEL).starts_with("root:root "));
}

#[tokio::test]
async fn mirror_root_acts_as_mirror_on_a_site_the_login_user_cannot_reach() {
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
    let before = harness.sudo_log().len();
    let item = ownership(&harness, "ftpsite", OwnershipPolicy::MirrorRoot, SLUG, true).await;
    assert_eq!(
        (item.outcome, item.code),
        (Outcome::Failed, Some(Code::OwnershipUnfixable)),
        "{item:?}"
    );
    let owned = item.ownership.as_ref().unwrap();
    assert!(owned.repairs.is_empty(), "{owned:?}");
    let ftpuser = harness.root("echo +$(id -u ftpuser):+$(getent group www-data | cut -d: -f3)");
    // The reviewed chown, then the group bits the tree lacks.
    assert_eq!(
        owned.commands,
        [
            gated_chown(&tree, &ftpuser),
            format!("find '{tree}' -type d -exec chmod g+rwxs {{}} +"),
            format!("find '{tree}' -type f -exec chmod g+rw {{}} +"),
        ]
    );
    let message = item.message.as_deref().unwrap();
    assert!(
        message.contains("apvm never runs this as root"),
        "{message}"
    );
    assert!(
        message.contains("'mirror-root' is deprecated and acts as 'mirror'"),
        "{message}"
    );
    harness.assert_root_ran_only_stat(before);
    assert!(harness.owner(&tree).starts_with("www-data:www-data 755"));
}

#[tokio::test]
async fn before_a_removal_a_foreign_tree_blocks_the_uninstall() {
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
    let before = harness.sudo_log().len();
    let request = OperationRequest::Uninstall {
        plugins: PluginSelection::Slugs(vec![Slug::new(SLUG).unwrap()]),
    };
    let item = apply(&harness, "single", OwnershipPolicy::MirrorRoot, request).await;
    assert_eq!(
        (item.outcome, item.code),
        (Outcome::Blocked, Some(Code::OwnershipUnfixable)),
        "{item:?}"
    );
    harness.assert_root_ran_only_stat(before);
    assert!(harness.owner(&tree).starts_with("ftpuser:ftpuser "));
    assert!(
        harness
            .owner(&format!("{tree}/sub/data.txt"))
            .starts_with("ftpuser:ftpuser ")
    );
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
    let before = harness.sudo_log().len();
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
    harness.assert_root_ran_only_stat(before);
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
    let before = harness.sudo_log().len();
    let item = ownership(&harness, "ftpsite", OwnershipPolicy::Mirror, SLUG, false).await;
    harness.assert_root_ran_only_stat(before);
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

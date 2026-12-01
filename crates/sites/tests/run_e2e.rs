//! `wp run` (plan §6.12, P9.1) against the E2E harness's real server
//! (`tests/e2e/sites/`), through the system ssh client and
//! [`SiteManager::run_wp`] on `single` as `deploy` (identity `www-data`):
//!
//! - a read-only command prints WP-CLI's output and exit code, takes the
//!   site lock and releases it; another run's lock makes it fail with
//!   `site_locked`, running nothing;
//! - a may-write command changes the site under the lock, which is gone
//!   afterwards; a lock held elsewhere stops it, changing nothing;
//! - the WordPress user: the probed administrator by default
//!   (`--user=1`), the arguments' own `--user=…` instead, none with
//!   `wp_user: false`.
//!
//! Gated like `lock_e2e.rs`: every test returns at once unless
//! `APVM_E2E_SITES=1` and the harness address are set, as
//! `eval "$(tests/e2e/sites/harness.sh env)"` does. Tests run one at a
//! time and undo what they change on the server (also when they fail).
//!
//! Unix only: the harness runs on macOS and Linux clients.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use apvm_sites::ops::lock::{LockSite, SiteLock, local_holder};
use apvm_sites::ops::run::{NOT_RUN, RunOutput, RunReport, WpRun};
use apvm_sites::remote::{HostKeyPolicy, SshOptions, SshTransport};
use apvm_sites::wp::WpClassification;
use apvm_sites::wp::probe::probe;
use apvm_sites::{
    Code, Defaults, Inventory, NullReporter, PluginHints, ResolvedSite, Server, SessionOptions,
    Site, SiteManager, SshSettings, Targets, WpUser,
};

/// One test at a time: they share the site and the server's `/tmp`.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The site's WordPress root.
const ROOT: &str = "/var/www/single";
/// The option the may-write test sets (stored as given: no sanitizing).
const OPTION: &str = "apvm_e2e_run";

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

    /// Run `command` as root on the target, and return its stdout; it must
    /// succeed.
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

    /// WP-CLI as the site's identity, as root runs it (`ARGS` is shell
    /// text).
    ///
    /// # Arguments
    ///
    /// * `args` - WP-CLI's arguments
    fn wp(&self, args: &str) -> String {
        self.root(&format!(
            "cd / && runuser -u www-data -- wp --path={ROOT} --url=http://single.test {args}"
        ))
    }

    /// The test's option, `-` when absent.
    fn value(&self) -> String {
        self.wp(&format!(
            "option get {OPTION} --skip-plugins --skip-themes 2>/dev/null || echo -"
        ))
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
    /// Run the command (its failure ignored, so a failed test does not
    /// cascade).
    fn drop(&mut self) {
        let _ = self.harness.root_output(&self.command);
    }
}

/// `single` as `deploy`: the inventory, the site, and the sandbox that
/// holds the transports' files.
struct Target {
    /// Keeps the transports' files (deleted on drop).
    sandbox: tempfile::TempDir,
    /// The inventory (one server, one site).
    inventory: Inventory,
    /// The site, resolved.
    site: ResolvedSite,
}

impl Target {
    /// `single`, its record changed by `edit`.
    ///
    /// # Arguments
    ///
    /// * `harness` - The harness
    /// * `edit` - Changes to the site record
    fn new(harness: &Harness, edit: impl FnOnce(&mut Site)) -> Self {
        let sandbox = tempfile::Builder::new()
            .prefix("apvm-run-e2e-")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir(sandbox.path().join("home")).unwrap();
        let config = sandbox.path().join("ssh_config");
        std::fs::write(&config, "").unwrap();
        std::fs::set_permissions(&config, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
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
        let mut site = Site::new("single", "harness", ROOT);
        site.url = Some("http://single.test".into());
        site.command_timeout_secs = Some(120);
        edit(&mut site);
        inventory.add_site(site).unwrap();
        let site = inventory.resolve_site("single").unwrap();
        Self {
            sandbox,
            inventory,
            site,
        }
    }

    /// The SSH options of every transport here.
    fn ssh_options(&self) -> SshOptions {
        SshOptions::new()
            .with_host_keys(HostKeyPolicy::Strict)
            .with_home(self.sandbox.path().join("home"))
            .with_config_dir(self.sandbox.path())
    }

    /// `wp run` of `args`, writes allowed, waiting `wait` for a busy lock.
    ///
    /// # Arguments
    ///
    /// * `args` - WP-CLI's arguments
    /// * `wait` - The lock wait
    async fn run(&self, args: &[&str], wait: Duration) -> RunReport {
        let options = SessionOptions::new(self.ssh_options()).with_lock_wait(wait);
        let manager = SiteManager::new(self.inventory.clone(), PluginHints::default(), options);
        let request = WpRun::new(args).unwrap().allow_writes(true);
        manager
            .run_wp(&Targets::all(), request, &NullReporter)
            .await
            .unwrap()
    }

    /// Another run's lock on the site, held until released.
    ///
    /// # Arguments
    ///
    /// * `transport` - A transport to the server, kept by the caller
    async fn hold<'t>(&self, transport: &'t SshTransport) -> SiteLock<'t> {
        let probed = probe(transport, &self.site).await.unwrap();
        let site = LockSite::new(&probed, &self.site).unwrap();
        SiteLock::acquire(
            transport,
            site,
            &local_holder("delete"),
            Duration::ZERO,
            &|_| {},
        )
        .await
        .unwrap()
    }

    /// A transport to the server.
    fn transport(&self) -> SshTransport {
        let server = self.inventory.resolve_server("harness").unwrap();
        SshTransport::new(server, self.ssh_options())
    }
}

/// The only site's output; panics when it did not run.
///
/// # Arguments
///
/// * `report` - The report
fn output(report: &RunReport) -> &RunOutput {
    match &report.sites[0].result {
        Ok(output) => output,
        Err(error) => panic!("{error:?}"),
    }
}

/// The only site's stdout, as text.
///
/// # Arguments
///
/// * `report` - The report
fn stdout(report: &RunReport) -> String {
    String::from_utf8_lossy(&output(report).stdout).into_owned()
}

/// Whether no `apvm-lock-*` is left in the target's `/tmp`.
///
/// # Arguments
///
/// * `harness` - The harness
fn no_lock(harness: &Harness) -> bool {
    harness
        .root("ls -d /tmp/apvm-lock-* 2>/dev/null || true")
        .is_empty()
}

#[tokio::test]
async fn a_read_only_command_prints_and_exits_as_wp_cli_under_the_lock() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _undo = Undo {
        harness: &harness,
        command: "rm -rf /tmp/apvm-lock-*".into(),
    };
    let target = Target::new(&harness, |_| {});
    let report = target
        .run(&["option", "get", "siteurl"], Duration::ZERO)
        .await;
    assert_eq!(report.classification, WpClassification::ReadOnly);
    assert_eq!(stdout(&report), "http://single.test\n");
    assert_eq!(report.exit_code(), 0);
    assert!(report.sites[0].warnings.is_empty(), "{report:?}");
    assert!(no_lock(&harness));
    // WP-CLI's own failure: its exit code and message.
    let report = target
        .run(
            &["option", "get", "apvm_e2e_no_such_option"],
            Duration::ZERO,
        )
        .await;
    assert_eq!(report.exit_code(), 1);
    let stderr = String::from_utf8_lossy(&output(&report).stderr).into_owned();
    assert!(
        stderr.contains("Could not get 'apvm_e2e_no_such_option'"),
        "{stderr}"
    );
    assert!(no_lock(&harness));
    // Another run holds the lock: even a read waits for it, then fails.
    let transport = target.transport();
    let other = target.hold(&transport).await;
    let report = target
        .run(&["option", "get", "siteurl"], Duration::from_secs(2))
        .await;
    let error = report.sites[0].result.as_ref().unwrap_err();
    assert_eq!(error.code, Code::SiteLocked);
    assert!(error.message.contains("'delete'"), "{}", error.message);
    assert_eq!(report.exit_code(), NOT_RUN);
    assert!(other.release().await.is_empty());
    assert!(no_lock(&harness));
}

#[tokio::test]
async fn a_may_write_command_changes_the_site_under_the_lock() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _undo = Undo {
        harness: &harness,
        command: format!(
            "rm -rf /tmp/apvm-lock-*; cd / && runuser -u www-data -- wp --path={ROOT} \
             --url=http://single.test option delete {OPTION} --quiet"
        ),
    };
    let target = Target::new(&harness, |_| {});
    assert_eq!(harness.value(), "-");
    // Quotes, `$()`, a backslash and a newline: data, not shell text.
    let value = "it's \"$(id)\" `id` \\ \nline 2";
    let update = ["option", "update", OPTION, value];
    // Held elsewhere: nothing changes.
    let transport = target.transport();
    let other = target.hold(&transport).await;
    let report = target.run(&update, Duration::ZERO).await;
    assert_eq!(report.classification, WpClassification::MayWrite);
    assert_eq!(
        report.sites[0].result.as_ref().unwrap_err().code,
        Code::SiteLocked
    );
    assert_eq!(harness.value(), "-");
    assert!(other.release().await.is_empty());
    // Free: it runs, the value arrives verbatim, the lock is gone.
    let report = target.run(&update, Duration::ZERO).await;
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(stdout(&report).starts_with("Success:"), "{report:?}");
    assert_eq!(harness.value(), value);
    assert!(no_lock(&harness));
}

#[tokio::test]
async fn the_wordpress_user_is_the_probed_admin_unless_the_arguments_or_the_site_say_otherwise() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _undo = Undo {
        harness: &harness,
        command: format!(
            "rm -rf /tmp/apvm-lock-*; cd / && runuser -u www-data -- wp --path={ROOT} \
             --url=http://single.test user delete apvm-e2e-sub --yes --quiet"
        ),
    };
    let sub = harness
        .wp("user create apvm-e2e-sub apvm-e2e-sub@example.test --role=subscriber --porcelain");
    let current = ["eval", "echo get_current_user_id();"];
    // Default: the probed administrator (#1).
    let target = Target::new(&harness, |_| {});
    let report = target.run(&current, Duration::ZERO).await;
    assert_eq!(stdout(&report), "1");
    let user = report.sites[0].wp_user.as_ref().unwrap();
    assert_eq!((user.id.get(), user.login.as_deref()), (1, Some("admin")));
    // The arguments' own user, never both.
    let explicit = ["eval", "echo get_current_user_id();", "--user=apvm-e2e-sub"];
    let report = target.run(&explicit, Duration::ZERO).await;
    assert_eq!(stdout(&report), sub);
    assert_eq!(report.sites[0].wp_user, None);
    // `wp_user: false`: no user at all, on purpose (no warning).
    let off = Target::new(&harness, |site| site.wp_user = Some(WpUser::None));
    let report = off.run(&current, Duration::ZERO).await;
    assert_eq!(stdout(&report), "0");
    assert!(report.sites[0].warnings.is_empty(), "{report:?}");
    assert!(no_lock(&harness));
}

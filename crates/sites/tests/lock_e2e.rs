//! The site lock (plan §6.13, P6.4) against the E2E harness's real server
//! (`tests/e2e/sites/`), through the system ssh client and
//! [`SiteManager::apply`] on `single` as `deploy` (identity `www-data`):
//!
//! - another run's lock (a real [`SiteLock`]) makes an apply with a short
//!   wait fail with `site_locked`, changing nothing; an apply with a long
//!   wait waits (its event shows the holder) and runs once the lock is
//!   released: applies serialize;
//! - a stale lock of the identity (40 minutes old) is broken with a
//!   warning; an old lock of another account (root) is reported, never
//!   removed;
//! - a held lock's heartbeat ([`SiteLock::keep`], made due by moving
//!   tokio's clock past [`REFRESH_EVERY`]) makes a lock 40 minutes old
//!   young again, so another run finds it busy instead of breaking it; a
//!   lock another run took over is reported lost (`site_locked`) and
//!   left alone by the release;
//! - after an in-flight command (an activation that outlives the site's
//!   command timeout, slowed by a must-use plugin), the lock is left in
//!   place and the report says so.
//!
//! Gated like `staging_e2e.rs`: every test returns at once unless
//! `APVM_E2E_SITES=1` and the harness address are set, as
//! `eval "$(tests/e2e/sites/harness.sh env)"` does. Tests run one at a
//! time and undo what they change on the server (also when they fail).
//!
//! Unix only: the harness runs on macOS and Linux clients.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_sites::ops::lock::{LockSite, LockWarning, REFRESH_EVERY, SiteLock, local_holder};
use apvm_sites::ops::model::{Activation, OperationRequest, PlanOptions, PluginSelection};
use apvm_sites::ops::report::{Outcome, Report, SiteWarning};
use apvm_sites::remote::{HostKeyPolicy, LockName, SshOptions, SshTransport};
use apvm_sites::wp::Slug;
use apvm_sites::wp::probe::probe;
use apvm_sites::{
    ClosureReporter, Code, Defaults, Inventory, PluginHints, ResolvedSite, Server, SessionOptions,
    Site, SiteEvent, SiteManager, SshSettings, Targets,
};

/// One test at a time: they share the site and the server's `/tmp`.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The site's WordPress root.
const ROOT: &str = "/var/www/single";
/// The plugin the tests activate and deactivate (Hello Dolly, on every
/// harness site).
const PLUGIN: &str = "hello";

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

    /// `hello`'s status on `single` (`active` / `inactive`).
    fn status(&self) -> String {
        self.root(&format!(
            "runuser -u www-data -- wp --path={ROOT} --url=http://single.test plugin get {PLUGIN} \
             --field=status --skip-plugins --skip-themes"
        ))
    }

    /// Set `hello`'s status on `single`.
    ///
    /// # Arguments
    ///
    /// * `active` - Active or not
    fn set(&self, active: bool) {
        self.root(&set_command(active));
    }

    /// Whether `path` exists on the target.
    ///
    /// # Arguments
    ///
    /// * `path` - An absolute path without quotes
    fn exists(&self, path: &str) -> bool {
        self.root_output(&format!("test -e '{path}'"))
            .status
            .success()
    }
}

/// Root's shell text that makes `hello` active or inactive on `single`
/// (nothing when it already is).
///
/// # Arguments
///
/// * `active` - Active or not
fn set_command(active: bool) -> String {
    let wp = format!("runuser -u www-data -- wp --path={ROOT} --url=http://single.test");
    let (test, verb) = if active {
        ("!", "activate")
    } else {
        ("", "deactivate")
    };
    format!(
        "if {test} {wp} plugin is-active {PLUGIN}; then {wp} plugin {verb} {PLUGIN} --quiet; fi"
    )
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

/// `single` as `deploy`: the inventory, the site and a transport; the
/// sandbox that holds the transport's files.
struct Target {
    /// Keeps the transport's files (deleted on drop).
    sandbox: tempfile::TempDir,
    /// The inventory (one server, one site).
    inventory: Inventory,
    /// The site, resolved.
    site: ResolvedSite,
}

impl Target {
    /// `single`, each command given `timeout_secs`.
    ///
    /// # Arguments
    ///
    /// * `harness` - The harness
    /// * `timeout_secs` - The site's command timeout
    fn new(harness: &Harness, timeout_secs: u32) -> Self {
        let sandbox = tempfile::Builder::new()
            .prefix("apvm-lock-e2e-")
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
        site.command_timeout_secs = Some(timeout_secs);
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

    /// A transport to the server.
    fn transport(&self) -> SshTransport {
        let server = self.inventory.resolve_server("harness").unwrap();
        SshTransport::new(server, self.ssh_options())
    }

    /// The site's lock, as a probe finds it.
    ///
    /// # Arguments
    ///
    /// * `transport` - A transport to the server
    async fn lock_site(&self, transport: &SshTransport) -> LockSite {
        let probed = probe(transport, &self.site).await.unwrap();
        LockSite::new(&probed, &self.site).unwrap()
    }

    /// Plan and apply `request` with a `wait` for the lock, events passed
    /// to `on_event`.
    ///
    /// # Arguments
    ///
    /// * `request` - What to do
    /// * `wait` - The lock wait
    /// * `on_event` - Receives each event
    async fn apply(
        &self,
        request: OperationRequest,
        wait: Duration,
        on_event: impl Fn(&SiteEvent) + Send + Sync,
    ) -> Report {
        let options = SessionOptions::new(self.ssh_options()).with_lock_wait(wait);
        let manager = SiteManager::new(self.inventory.clone(), PluginHints::default(), options);
        let targets = Targets::all();
        let reporter = ClosureReporter::new(on_event);
        let plan = manager
            .plan(request, PlanOptions::default(), &targets, &reporter)
            .await
            .unwrap();
        assert!(plan.failed().is_empty(), "{:?}", plan.failed());
        manager
            .apply(plan.bind(Vec::new()).unwrap(), &reporter)
            .await
    }
}

/// `activate hello` (no boot check: the tests are about the lock).
fn activate() -> OperationRequest {
    OperationRequest::Activate {
        plugins: PluginSelection::Slugs(vec![Slug::new(PLUGIN).unwrap()]),
        activation: Activation::default(),
        health_check: false,
    }
}

/// `hello`'s outcome and code in `report`.
///
/// # Arguments
///
/// * `report` - The report
fn outcome(report: &Report) -> (Outcome, Option<Code>) {
    let item = &report.sites[0].items[0];
    (item.outcome, item.code)
}

#[tokio::test]
async fn applies_on_one_site_serialize_on_its_lock() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, 120);
    harness.set(false);
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf /tmp/apvm-lock-*; {}", set_command(false)),
    };
    let transport = target.transport();
    let site = target.lock_site(&transport).await;
    let path = site.path().to_string();
    assert_eq!(
        site.name(),
        &LockName::of(&format!("{ROOT}/wp-content/plugins"))
    );
    // Another run holds the lock: a 2 s wait ends in site_locked, nothing
    // changed.
    let other = SiteLock::acquire(
        &transport,
        site,
        &local_holder("delete"),
        Duration::ZERO,
        &|_| {},
    )
    .await
    .unwrap();
    assert_eq!(
        harness.root(&format!("stat -c '%a %U:%G' '{path}'")),
        "700 www-data:www-data"
    );
    let report = target
        .apply(activate(), Duration::from_secs(2), |_| {})
        .await;
    assert_eq!(outcome(&report), (Outcome::Blocked, Some(Code::SiteLocked)));
    let message = &report.sites[0].error.as_ref().unwrap().message;
    assert!(message.contains("'delete'"), "{message}");
    assert_eq!(harness.status(), "inactive");
    // A long wait: the apply waits (its event shows the holder), and runs
    // as soon as the other run releases the lock.
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<String>();
    let seen_tx = Arc::new(Mutex::new(Some(seen_tx)));
    let on_event = move |event: &SiteEvent| {
        if let SiteEvent::SiteStep { step, .. } = event
            && step.starts_with("waiting for the site lock")
            && let Some(tx) = seen_tx.lock().unwrap().take()
        {
            let _ = tx.send(step.clone());
        }
    };
    let waiting = target.apply(activate(), Duration::from_secs(120), on_event);
    let release = async {
        let step = seen_rx.await.unwrap();
        assert!(step.contains("'delete'"), "{step}");
        assert!(other.release().await.is_empty());
    };
    let (report, ()) = tokio::join!(waiting, release);
    assert!(report.ok(), "{report:?}");
    assert!(report.sites[0].warnings.is_empty(), "{report:?}");
    assert_eq!(harness.status(), "active");
    assert!(!harness.exists(&path), "the lock is released");
}

#[tokio::test]
async fn a_stale_lock_is_broken_and_another_accounts_is_not() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, 120);
    harness.set(false);
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf /tmp/apvm-lock-*; {}", set_command(false)),
    };
    let path = target
        .lock_site(&target.transport())
        .await
        .path()
        .to_string();
    // Root's old lock: another account's, reported and kept.
    harness.root(&format!(
        "mkdir -m 700 '{path}' && printf 'by=root@elsewhere\\n' >'{path}/holder' && \
         touch -d '-40 minutes' '{path}'"
    ));
    let report = target.apply(activate(), Duration::ZERO, |_| {}).await;
    assert_eq!(outcome(&report), (Outcome::Blocked, Some(Code::SiteLocked)));
    let message = &report.sites[0].error.as_ref().unwrap().message;
    assert!(message.contains("(uid 0)"), "{message}");
    assert!(harness.exists(&format!("{path}/holder")));
    assert_eq!(harness.status(), "inactive");
    // The identity's lock, 40 minutes old: broken with a warning.
    harness.root(&format!(
        "chown -R www-data:www-data '{path}' && touch -d '-40 minutes' '{path}'"
    ));
    let report = target.apply(activate(), Duration::ZERO, |_| {}).await;
    assert!(report.ok(), "{report:?}");
    let warnings = &report.sites[0].warnings;
    assert!(
        matches!(
            &warnings[..],
            [SiteWarning::Lock(LockWarning::StaleRemoved { holder, .. })]
                if holder.by.as_deref() == Some("root@elsewhere") && holder.stale
        ),
        "{warnings:?}"
    );
    assert_eq!(harness.status(), "active");
    assert!(!harness.exists(&path));
    assert_eq!(
        harness.root("ls -d /tmp/apvm-lock-* 2>/dev/null || true"),
        ""
    );
}

#[tokio::test]
async fn the_lock_is_left_after_an_in_flight_command() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, 8);
    harness.set(false);
    // A must-use plugin makes every `plugin activate` take 20 s: longer
    // than the site's 8 s command timeout, so the activation is in flight.
    let mu = format!("{ROOT}/wp-content/mu-plugins");
    let slow = format!("{mu}/apvm-e2e-slow.php");
    let _undo = Undo {
        harness: &harness,
        command: format!(
            "sleep 21; rm -f '{slow}'; rmdir '{mu}' 2>/dev/null; rm -rf /tmp/apvm-lock-*; {}",
            set_command(false)
        ),
    };
    harness.root(&format!(
        "mkdir -p '{mu}' && printf '%s\\n' '<?php' \
         'if ( defined( \"WP_CLI\" ) && in_array( \"activate\", $_SERVER[\"argv\"] ?? array(), true ) ) {{ sleep( 20 ); }}' \
         >'{slow}' && chown www-data:www-data '{slow}'"
    ));
    let report = target.apply(activate(), Duration::ZERO, |_| {}).await;
    let site = &report.sites[0];
    assert_eq!(outcome(&report).0, Outcome::Unknown, "{report:?}");
    let [SiteWarning::Lock(LockWarning::LeftInFlight { path, command })] = &site.warnings[..]
    else {
        panic!("{:?}", site.warnings);
    };
    assert_eq!(command, "'wp plugin activate hello'");
    // Left in place, as this run's: its holder names the operation.
    let holder = harness.root(&format!("cat '{path}/holder'"));
    assert!(holder.contains("operation=activate"), "{holder}");
    assert!(!report.ok());
}

/// Make a held lock's refresh due: move tokio's clock past
/// [`REFRESH_EVERY`] (no call is in flight; the real clock resumes).
async fn refresh_due() {
    tokio::time::pause();
    tokio::time::advance(REFRESH_EVERY).await;
    tokio::time::resume();
}

#[tokio::test]
async fn a_refreshed_lock_stays_held_past_the_stale_age() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, 120);
    harness.set(false);
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf /tmp/apvm-lock-*; {}", set_command(false)),
    };
    let transport = target.transport();
    let site = target.lock_site(&transport).await;
    let path = site.path().to_string();
    let held = SiteLock::acquire(
        &transport,
        site,
        &local_holder("delete"),
        Duration::ZERO,
        &|_| {},
    )
    .await
    .unwrap();
    // Not due yet: nothing is sent, the age stays.
    harness.root(&format!("touch -d '-40 minutes' '{path}'"));
    held.keep().await.unwrap();
    let old = format!("find '{path}' -prune -mmin +30");
    assert_eq!(harness.root(&old), path);
    // Due: refreshed by the identity, so another run finds it busy, not
    // stale, and changes nothing.
    refresh_due().await;
    held.keep().await.unwrap();
    assert_eq!(harness.root(&old), "");
    assert_eq!(harness.root(&format!("stat -c '%U' '{path}'")), "www-data");
    let report = target.apply(activate(), Duration::ZERO, |_| {}).await;
    assert_eq!(outcome(&report), (Outcome::Blocked, Some(Code::SiteLocked)));
    assert!(report.sites[0].warnings.is_empty(), "{report:?}");
    assert_eq!(harness.status(), "inactive");
    // Taken over (another token in its holder): the heartbeat says so,
    // and the release leaves the other run's lock.
    harness.root(&format!(
        "sed -i 's/^token=.*/token=0123456789abcdef0123456789abcdef/' '{path}/holder'"
    ));
    refresh_due().await;
    let lost = held.keep().await.unwrap_err();
    assert_eq!(lost.code(), Code::SiteLocked);
    assert!(
        lost.to_string()
            .contains("is no longer this run's: it is held by"),
        "{lost}"
    );
    let warnings = held.release().await;
    assert!(
        matches!(
            &warnings[..],
            [LockWarning::Replaced {
                holder: Some(_),
                ..
            }]
        ),
        "{warnings:?}"
    );
    assert!(harness.exists(&format!("{path}/holder")));
}

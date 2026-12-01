//! Multisite facts (plan §6.11, P10.1) against the E2E harness's real
//! subdirectory network `multi` (sites `/` and `/sub1/`), as `deploy`
//! through the system ssh client:
//!
//! - `PLUGIN_HEADERS` reads `Network: true` as WordPress does;
//! - `SUBSITE_ACTIVATIONS` lists each site's own activations with the URL
//!   WordPress routes to it (`domain` + `path`, kept when `home` names
//!   another host), from the main site and from `sub1`; with `--url` it
//!   reports the site that URL loaded (an unknown path: the main site); on
//!   a single site it is an error, never an empty network;
//! - a network deactivation leaves the main site's own activation `active`
//!   (the planner's extra site deactivation);
//! - a deactivation run on `sub1` with `--url` (`Session::run_on_subsite`)
//!   removes the activation there, as the snippet then shows;
//! - a configured WordPress user who is a site administrator but not a
//!   super admin is `wp_user_invalid` (network activation needs a super
//!   admin, plan §6.16, rev 19);
//! - mutations (P10.2): a network-only plugin activated without
//!   `--network` is network-activated and verified so; an uninstall of a
//!   plugin active only on `sub1` deactivates it there first (`--url`),
//!   verified by the network read, then removes it (files and `sub1`'s
//!   activation gone);
//! - P10.2 audit fixes: a site that activates the plugin between plan and
//!   apply stops the removal (`state_drifted`, nothing removed); `--network`
//!   over a site activation widens it; a network activation of a family
//!   member (BackWPup-like hints) switches the sibling off on `sub1` first.
//!
//! Gated like `probe_e2e.rs`: every test returns at once unless
//! `APVM_E2E_SITES=1` and the harness address are set
//! (`eval "$(tests/e2e/sites/harness.sh env)"`). Tests run one at a time
//! and reset `multi` when they end, also when they fail.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use apvm_sites::ops::model::{
    Action, Activation, Disposition, OperationRequest, PlanOptions, PluginSelection, SitePlan,
    Verify,
};
use apvm_sites::ops::report::Outcome;
use apvm_sites::remote::{HostKeyPolicy, SshOptions, SshTransport};
use apvm_sites::session::TargetOp;
use apvm_sites::wp::{ActivationScope, DeactivateMode, Slug, WpCommand, parse};
use apvm_sites::{
    Code, Defaults, FamilyTraits, Inventory, NullReporter, PluginHint, PluginHints, ProjectHints,
    Server, Session, SessionOptions, Site, SiteManager, SshSettings, Targets, VariantHint, WpUser,
};

/// One test at a time: they share the network.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `multi`'s plugins directory.
const PLUGINS: &str = "/var/www/multi/wp-content/plugins";

/// WP-CLI on `multi` as its owner, for setup.
const WP: &str = "sudo -u www-data wp --path=/var/www/multi --skip-plugins --skip-themes";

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
}

/// Resets `multi` when a test ends, panicking or not (failures ignored: a
/// failed test must not cascade).
struct ResetMulti;

impl Drop for ResetMulti {
    /// `harness.sh reset multi`.
    fn drop(&mut self) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh");
        let _ = Command::new(script).args(["reset", "multi"]).status();
    }
}

/// Install plugin `slug` on `multi` (owned by `www-data`), network-only
/// when `network`.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `slug` - The folder and main file name
/// * `network` - Write `Network: true`
fn install(harness: &Harness, slug: &str, network: bool) {
    let header = if network { "Network: true\\n" } else { "" };
    harness.root(&format!(
        "cd {PLUGINS} && mkdir {slug} && printf '<?php\\n/*\\nPlugin Name: {slug}\\n{header}*/\\n' \
         > {slug}/{slug}.php && chown -R www-data:www-data {slug}"
    ));
}

/// A private directory holding the transport's files and an empty
/// ssh_config, so the user's own SSH files stay out.
fn sandbox() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("apvm-ms-e2e-")
        .tempdir_in("/tmp")
        .unwrap();
    std::fs::create_dir(dir.path().join("home")).unwrap();
    std::fs::write(dir.path().join("ssh_config"), "").unwrap();
    dir
}

/// An inventory with harness site `id` (`multi` or `single`, URL
/// `http://<id>.test`) reached as `deploy`, `edit` applied to the site.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `sandbox` - The sandbox ([`sandbox`])
/// * `id` - The site
/// * `edit` - Changes to the site record
fn inventory(
    harness: &Harness,
    sandbox: &Path,
    id: &str,
    edit: impl FnOnce(&mut Site),
) -> Inventory {
    let mut inventory = Inventory::new();
    let config = sandbox.join("ssh_config");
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
    let mut site = Site::new(id, "harness", format!("/var/www/{id}"));
    site.url = Some(format!("http://{id}.test"));
    site.command_timeout_secs = Some(120);
    edit(&mut site);
    inventory.add_site(site).unwrap();
    inventory
}

/// The transport to the harness for `inventory`.
///
/// # Arguments
///
/// * `inventory` - The inventory ([`inventory`])
/// * `sandbox` - The sandbox
fn transport(inventory: &Inventory, sandbox: &Path) -> SshTransport {
    let options = SshOptions::new()
        .with_host_keys(HostKeyPolicy::Strict)
        .with_home(sandbox.join("home"))
        .with_config_dir(sandbox);
    SshTransport::new(inventory.resolve_server("harness").unwrap(), options)
}

/// A slug.
///
/// # Arguments
///
/// * `text` - The slug
fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

#[tokio::test]
async fn the_snippets_read_network_only_plugins_and_each_sites_activations() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-net", true);
    install(&harness, "apvm-ms-site", false);
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin activate apvm-ms-site && \
         {WP} --url=http://multi.test plugin activate apvm-ms-net --network"
    ));
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "multi", |_| {});
    let transport = transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap();
    assert!(session.probe().facts.multisite);
    // Headers: WordPress's own network-only check.
    let run = session.run(&WpCommand::plugin_headers()).await.unwrap();
    let headers = parse::plugin_headers(&run.output()).unwrap().value;
    assert_eq!(
        headers.network_only("apvm-ms-net/apvm-ms-net.php"),
        Some(true)
    );
    assert_eq!(
        headers.network_only("apvm-ms-site/apvm-ms-site.php"),
        Some(false)
    );
    assert_eq!(headers.network_only("akismet/akismet.php"), Some(false));
    // Activations: `apvm-ms-site` on sub1 alone; the network activation is
    // in no site's own list.
    let run = session
        .run(&WpCommand::subsite_activations())
        .await
        .unwrap();
    let network = parse::subsite_activations(&run.output()).unwrap().value;
    assert_eq!(network.current().get(), 1);
    let urls: Vec<(u64, Option<&str>)> = network
        .sites()
        .iter()
        .map(|site| (site.id().get(), site.url()))
        .collect();
    assert_eq!(
        urls,
        [
            (1, Some("http://multi.test/")),
            (2, Some("http://multi.test/sub1/"))
        ]
    );
    let elsewhere: Vec<u64> = network
        .active_elsewhere("apvm-ms-site/apvm-ms-site.php")
        .map(|site| site.id().get())
        .collect();
    assert_eq!(elsewhere, [2]);
    assert_eq!(
        network
            .active_elsewhere("apvm-ms-net/apvm-ms-net.php")
            .count(),
        0
    );
    // The same plugin list status WordPress shows on the main site.
    let plugins = session.plugin_list().await.unwrap();
    let status = |name: &str| {
        plugins
            .list()
            .resolve(&slug(name))
            .map(|r| r.row().status().as_str().to_string())
    };
    assert_eq!(status("apvm-ms-net").as_deref(), Some("active-network"));
    assert_eq!(status("apvm-ms-site").as_deref(), Some("inactive"));
}

#[tokio::test]
async fn a_deactivation_on_a_subsite_runs_there_and_the_snippet_shows_it() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-site", false);
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin activate apvm-ms-site"
    ));
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "multi", |_| {});
    let transport = transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap();
    let plugins = session.plugin_list().await.unwrap();
    let target = plugins.resolve(&slug("apvm-ms-site")).unwrap();
    let op = TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::Load);
    let run = session
        .run_on_subsite(&target, "http://multi.test/sub1/", op)
        .await
        .unwrap();
    assert_eq!(run.exit_code(), 0);
    let run = session
        .run(&WpCommand::subsite_activations())
        .await
        .unwrap();
    let network = parse::subsite_activations(&run.output()).unwrap().value;
    assert_eq!(
        network
            .active_elsewhere("apvm-ms-site/apvm-ms-site.php")
            .count(),
        0
    );
    // WordPress agrees.
    let status = harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin get apvm-ms-site --field=status"
    ));
    assert_eq!(status, "inactive");
    // A URL that breaks the rule never reaches the site.
    let error = session
        .run_on_subsite(&target, "ftp://multi.test/sub1/", op)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput, "{error}");
}

#[tokio::test]
async fn the_network_read_on_a_single_site_is_an_error() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "single", |_| {});
    let transport = transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("single").unwrap())
        .await
        .unwrap();
    let run = session
        .run(&WpCommand::subsite_activations())
        .await
        .unwrap();
    let error = parse::subsite_activations(&run.output()).unwrap_err();
    assert_eq!(error.code(), Code::WpCommandFailed);
    assert!(error.to_string().contains("not a multisite"), "{error}");
}

#[tokio::test]
async fn a_site_administrator_who_is_not_a_super_admin_is_an_invalid_wp_user() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    harness.root(&format!(
        "{WP} --url=http://multi.test user create siteadmin siteadmin@example.com \
         --role=administrator --porcelain"
    ));
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "multi", |site| {
        site.wp_user = Some(WpUser::Named("siteadmin".into()));
    });
    let transport = transport(&inventory, sandbox.path());
    let error = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::WpUserInvalid, "{error}");
    assert!(error.to_string().contains("not a super admin"), "{error}");
    // The super admin is valid.
    let inventory = self::inventory(&harness, sandbox.path(), "multi", |site| {
        site.wp_user = Some(WpUser::Named("admin".into()));
    });
    let transport = self::transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap();
    assert_eq!(
        session.probe().wp_user.as_ref().map(|u| u.id.get()),
        Some(1)
    );
}

/// The manager of harness site `multi`, reached as `deploy`; the sandbox
/// keeps the transport's files.
///
/// # Arguments
///
/// * `harness` - The harness
fn multi_manager(harness: &Harness) -> (SiteManager, tempfile::TempDir) {
    multi_manager_with(harness, PluginHints::default())
}

/// [`multi_manager`] planning with `hints`.
///
/// # Arguments
///
/// * `harness` - The harness
/// * `hints` - The plugin hints
fn multi_manager_with(harness: &Harness, hints: PluginHints) -> (SiteManager, tempfile::TempDir) {
    let sandbox = sandbox();
    let inventory = inventory(harness, sandbox.path(), "multi", |_| {});
    let options = SshOptions::new()
        .with_host_keys(HostKeyPolicy::Strict)
        .with_home(sandbox.path().join("home"))
        .with_config_dir(sandbox.path());
    let manager = SiteManager::new(inventory, hints, SessionOptions::new(options));
    (manager, sandbox)
}

/// BackWPup's family under its slugs (`backwpup`, `backwpup-pro`: they
/// conflict when active), as apvm's builders declare it.
fn family_hints() -> PluginHints {
    let plugin = |slug: &str, variant: &str| PluginHint {
        slug: slug.into(),
        variants: vec![VariantHint {
            name: variant.into(),
            marker: None,
        }],
    };
    PluginHints::new(vec![ProjectHints {
        name: "backwpup".into(),
        plugins: vec![plugin("backwpup", "free"), plugin("backwpup-pro", "pro")],
        family: Some(FamilyTraits {
            conflicts_when_active: true,
            shared_data: true,
        }),
    }])
    .unwrap()
}

/// Plan `request` on `multi` (no site may fail), then apply it; the plan
/// and the report.
///
/// # Arguments
///
/// * `manager` - The manager ([`multi_manager`])
/// * `request` - What to do
async fn plan_and_apply(
    manager: &SiteManager,
    request: OperationRequest,
) -> (SitePlan, apvm_sites::ops::report::Report) {
    let plan = manager
        .plan(
            request,
            PlanOptions::default(),
            &Targets::new().with_sites(["multi"]),
            &NullReporter,
        )
        .await
        .unwrap();
    assert!(plan.failed().is_empty(), "{:?}", plan.failed());
    let site = plan.sites()[0].clone();
    let report = manager
        .apply(plan.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    (site, report)
}

#[tokio::test]
async fn a_network_only_plugin_is_network_activated_without_asking_for_it() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-net", true);
    let (manager, _sandbox) = multi_manager(&harness);
    let request = OperationRequest::Activate {
        plugins: PluginSelection::Slugs(vec![slug("apvm-ms-net")]),
        activation: Activation::default(),
        health_check: true,
    };
    let (site, report) = plan_and_apply(&manager, request).await;
    // The `PLUGIN_HEADERS` read made it a network activation.
    assert!(
        site.steps
            .iter()
            .any(|step| step.verify == Verify::Active(ActivationScope::Network)),
        "{:?}",
        site.steps
    );
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.sites[0].items[0].outcome, Outcome::Done);
    // WordPress agrees: network-active, in no site's own list.
    let network = harness.root(&format!(
        "{WP} site option get active_sitewide_plugins --format=json"
    ));
    // JSON escapes the slash: `apvm-ms-net\/apvm-ms-net.php`.
    assert!(
        network.contains(r"apvm-ms-net\/apvm-ms-net.php"),
        "{network}"
    );
    let own = harness.root(&format!("{WP} option get active_plugins --format=json"));
    assert!(!own.contains("apvm-ms-net"), "{own}");
}

#[tokio::test]
async fn an_uninstall_deactivates_the_plugin_on_each_other_site_first() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-site", false);
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin activate apvm-ms-site"
    ));
    let (manager, _sandbox) = multi_manager(&harness);
    let request = OperationRequest::Uninstall {
        plugins: PluginSelection::Slugs(vec![slug("apvm-ms-site")]),
    };
    let (site, report) = plan_and_apply(&manager, request).await;
    assert_eq!(site.items[0].disposition, Disposition::Act);
    // sub1 (blog 2) deactivates it, verified there, before the uninstall.
    let position = |test: fn(&Action) -> bool| {
        site.steps
            .iter()
            .position(|step| test(&step.action))
            .unwrap_or_else(|| panic!("{:?}", site.steps))
    };
    let on_sub1 = position(|action| {
        matches!(action, Action::DeactivateSubsite { subsite, .. }
            if subsite.id.get() == 2 && subsite.url == "http://multi.test/sub1/")
    });
    assert_eq!(
        site.steps[on_sub1].verify,
        Verify::InactiveOnSubsite(std::num::NonZeroU64::new(2).unwrap())
    );
    assert!(on_sub1 < position(|action| matches!(action, Action::Uninstall { .. })));
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.sites[0].items[0].outcome, Outcome::Done);
    // Cleaned up: the files, and sub1's own activation.
    assert_eq!(
        harness.root(&format!(
            "test -e {PLUGINS}/apvm-ms-site && echo left || echo gone"
        )),
        "gone"
    );
    let sub1 = harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ option get active_plugins --format=json"
    ));
    assert!(!sub1.contains("apvm-ms-site"), "{sub1}");
}

#[tokio::test]
async fn a_subsites_url_is_the_one_wordpress_routes_to_it_whatever_its_home() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    // `home` names another host and path: `--url` with it would not load
    // sub1.
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ option update home http://elsewhere.test/other/"
    ));
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "multi", |_| {});
    let transport = transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap();
    let read = |url: &'static str| {
        let session = &session;
        async move {
            let run = match url {
                "" => session.run(&WpCommand::subsite_activations()).await,
                url => session.run_at(&WpCommand::subsite_activations(), url).await,
            };
            parse::subsite_activations(&run.unwrap().output())
                .unwrap()
                .value
        }
    };
    let network = read("").await;
    let sub1 = network.site(std::num::NonZeroU64::new(2).unwrap()).unwrap();
    assert_eq!(sub1.url(), Some("http://multi.test/sub1/"));
    // That URL loads sub1; an unknown path loads the main site, which the
    // executor's routing check refuses.
    assert_eq!(read("http://multi.test/sub1/").await.current().get(), 2);
    assert_eq!(read("http://multi.test/nosuch/").await.current().get(), 1);
}

#[tokio::test]
async fn a_network_deactivation_leaves_the_current_sites_own_activation() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-site", false);
    // Network-active, and in the main site's own list too (as the
    // dashboard leaves it; WP-CLI's `--network` drops the site's entry, so
    // the option is written directly).
    harness.root(&format!(
        "{WP} --url=http://multi.test plugin activate apvm-ms-site --network && \
         {WP} --url=http://multi.test option update active_plugins \
         '[\"apvm-ms-site/apvm-ms-site.php\"]' --format=json"
    ));
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "multi", |_| {});
    let transport = transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap();
    let status = async || {
        let plugins = session.plugin_list().await.unwrap();
        plugins
            .list()
            .resolve(&slug("apvm-ms-site"))
            .map(|r| r.row().status().as_str().to_string())
            .unwrap()
    };
    assert_eq!(status().await, "active-network");
    // The main site's own list names it (the planner's cue).
    let run = session
        .run(&WpCommand::subsite_activations())
        .await
        .unwrap();
    let network = parse::subsite_activations(&run.output()).unwrap().value;
    let main = network.site(network.current()).unwrap();
    assert!(main.is_active("apvm-ms-site/apvm-ms-site.php"));
    let deactivate = async |scope| {
        let plugins = session.plugin_list().await.unwrap();
        let target = plugins.resolve(&slug("apvm-ms-site")).unwrap();
        let op = TargetOp::Deactivate(scope, DeactivateMode::Load);
        let run = session.run_on(&target, op).await.unwrap();
        assert_eq!(run.exit_code(), 0);
    };
    // Network-deactivated: still `active` on the main site.
    deactivate(ActivationScope::Network).await;
    assert_eq!(status().await, "active");
    // Its own deactivation follows: inactive.
    deactivate(ActivationScope::Site).await;
    assert_eq!(status().await, "inactive");
}

#[tokio::test]
async fn a_subsite_whose_options_cannot_be_read_fails_the_read() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-site", false);
    // sub1 activates it, then its options table goes missing: an empty
    // list would read as "not active" and let a removal proceed.
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin activate apvm-ms-site && \
         {WP} eval 'global $wpdb; $wpdb->query( \"RENAME TABLE \" . $wpdb->get_blog_prefix( 2 ) . \"options TO apvm_hidden_options\" );'"
    ));
    let sandbox = sandbox();
    let inventory = inventory(&harness, sandbox.path(), "multi", |_| {});
    let transport = transport(&inventory, sandbox.path());
    let session = Session::open(&transport, &inventory.resolve_site("multi").unwrap())
        .await
        .unwrap();
    let run = session
        .run(&WpCommand::subsite_activations())
        .await
        .unwrap();
    assert_eq!(run.exit_code(), 1);
    let stderr = String::from_utf8_lossy(run.output().stderr()).to_string();
    assert!(
        stderr.contains("Error: site 2 cannot be read: "),
        "{stderr}"
    );
    let error = parse::subsite_activations(&run.output()).unwrap_err();
    assert_eq!(error.code(), Code::WpCommandFailed, "{error}");
}

#[tokio::test]
async fn a_site_that_activates_the_plugin_after_the_plan_stops_the_removal() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-site", false);
    let (manager, _sandbox) = multi_manager(&harness);
    let request = OperationRequest::Uninstall {
        plugins: PluginSelection::Slugs(vec![slug("apvm-ms-site")]),
    };
    let plan = manager
        .plan(
            request,
            PlanOptions::default(),
            &Targets::new().with_sites(["multi"]),
            &NullReporter,
        )
        .await
        .unwrap();
    // Planned with no other site using it…
    assert!(
        !plan.sites()[0]
            .steps
            .iter()
            .any(|step| matches!(step.action, Action::DeactivateSubsite { .. }))
    );
    // …then sub1 activates it before the apply.
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin activate apvm-ms-site"
    ));
    let report = manager
        .apply(plan.bind(Vec::new()).unwrap(), &NullReporter)
        .await;
    let item = &report.sites[0].items[0];
    assert_eq!(
        (item.outcome, item.code),
        (Outcome::Blocked, Some(Code::StateDrifted)),
        "{report:?}"
    );
    let message = item.message.as_deref().unwrap_or_default();
    assert!(
        message.contains("site 2 of the network activated"),
        "{message}"
    );
    // Nothing removed: the files, and sub1's activation, are there.
    assert_eq!(
        harness.root(&format!(
            "test -e {PLUGINS}/apvm-ms-site && echo left || echo gone"
        )),
        "left"
    );
    let sub1 = harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ option get active_plugins --format=json"
    ));
    assert!(sub1.contains("apvm-ms-site"), "{sub1}");
}

#[tokio::test]
async fn network_over_a_site_activation_widens_it() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "apvm-ms-site", false);
    harness.root(&format!("{WP} plugin activate apvm-ms-site"));
    let (manager, _sandbox) = multi_manager(&harness);
    let request = OperationRequest::Activate {
        plugins: PluginSelection::Slugs(vec![slug("apvm-ms-site")]),
        activation: Activation {
            network: true,
            keep_siblings: false,
        },
        health_check: true,
    };
    let (site, report) = plan_and_apply(&manager, request).await;
    assert_eq!(site.items[0].disposition, Disposition::Act);
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.sites[0].items[0].outcome, Outcome::Done);
    let network = harness.root(&format!(
        "{WP} site option get active_sitewide_plugins --format=json"
    ));
    assert!(
        network.contains(r"apvm-ms-site\/apvm-ms-site.php"),
        "{network}"
    );
}

#[tokio::test]
async fn a_network_activation_switches_a_sibling_off_on_sub1_first() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _reset = ResetMulti;
    install(&harness, "backwpup", false);
    install(&harness, "backwpup-pro", false);
    harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ plugin activate backwpup"
    ));
    let (manager, _sandbox) = multi_manager_with(&harness, family_hints());
    let request = OperationRequest::Activate {
        plugins: PluginSelection::Slugs(vec![slug("backwpup-pro")]),
        activation: Activation {
            network: true,
            keep_siblings: false,
        },
        health_check: true,
    };
    let (site, report) = plan_and_apply(&manager, request).await;
    // Free is switched off on sub1, verified there, before pro's network
    // activation.
    let switch = site
        .steps
        .iter()
        .position(|step| {
            matches!(&step.action, Action::DeactivateSubsite { slug, subsite, cause }
                if slug.as_str() == "backwpup" && subsite.id.get() == 2
                    && *cause == apvm_sites::ops::model::Cause::Switch)
        })
        .unwrap_or_else(|| panic!("{:?}", site.steps));
    let activation = site
        .steps
        .iter()
        .position(|step| matches!(step.action, Action::Activate { .. }))
        .unwrap();
    assert!(switch < activation);
    assert!(report.ok(), "{report:?}");
    let sub1 = harness.root(&format!(
        "{WP} --url=http://multi.test/sub1/ option get active_plugins --format=json"
    ));
    assert!(!sub1.contains("backwpup"), "{sub1}");
    let network = harness.root(&format!(
        "{WP} site option get active_sitewide_plugins --format=json"
    ));
    assert!(network.contains("backwpup-pro"), "{network}");
}

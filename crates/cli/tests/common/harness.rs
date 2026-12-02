//! The E2E harness (`tests/e2e/sites/`) as the CLI's E2E tests reach it:
//! [`Harness`] (from `harness.sh env`, root setup, `harness.sh reset`),
//! [`Undo`] and [`Lab`] (a sandbox whose inventory reaches the harness's
//! sites through the system ssh client), and [`json`]. Included by path
//! from each E2E test file (`#[path = "common/harness.rs"] mod harness;`),
//! after `mod common;`.
// Each E2E test binary uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use crate::common::{Sandbox, stdout};

/// The harness, from `harness.sh env`.
pub struct Harness {
    /// The target's address as seen from here.
    pub host: String,
    /// Its SSH port.
    pub port: String,
    /// The key every harness user accepts.
    pub key: PathBuf,
    /// The target's host keys.
    pub known_hosts: PathBuf,
    /// The harness's own ssh_config (alias `apvm-e2e-root`), for setup.
    pub ssh_config: PathBuf,
}

impl Harness {
    /// The harness, when the E2E tests are enabled.
    pub fn get() -> Option<Self> {
        if std::env::var("APVM_E2E_SITES").as_deref() != Ok("1") {
            eprintln!("skipped: set APVM_E2E_SITES=1 (eval \"$(tests/e2e/sites/harness.sh env)\")");
            return None;
        }
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
        Some(Self {
            host: var("APVM_E2E_SSH_HOST"),
            port: var("APVM_E2E_SSH_PORT"),
            key: var("APVM_E2E_SSH_KEY").into(),
            known_hosts: var("APVM_E2E_KNOWN_HOSTS").into(),
            ssh_config: var("APVM_E2E_SSH_CONFIG").into(),
        })
    }

    /// Run `command` as root on the target (setup), whatever its status.
    ///
    /// # Arguments
    ///
    /// * `command` - Shell text for the target's root shell
    pub fn root(&self, command: &str) -> Output {
        std::process::Command::new("ssh")
            .arg("-F")
            .arg(&self.ssh_config)
            .args(["apvm-e2e-root", command])
            .output()
            .expect("ssh runs")
    }
}

/// Runs a root command when a test ends, panicking or not (its failure
/// ignored, so a failed test does not cascade).
pub struct Undo<'a> {
    /// The harness.
    pub harness: &'a Harness,
    /// Idempotent shell text for root.
    pub command: &'static str,
}

impl Drop for Undo<'_> {
    /// Run the command.
    fn drop(&mut self) {
        let _ = self.harness.root(self.command);
    }
}

/// A sandbox whose inventory reaches the harness: servers `deploy` and
/// `plain` (those login users), sites `single` and `ftpsite` as `deploy`,
/// `plainsite` as `plain`.
pub struct Lab {
    /// The sandbox the binary runs in.
    pub sandbox: Sandbox,
    /// The known_hosts copy the inventory names.
    pub known_hosts: PathBuf,
}

impl Lab {
    /// The lab, with the harness's host keys known (or none, `known`
    /// false).
    pub fn new(harness: &Harness, known: bool) -> Self {
        let sandbox = Sandbox::new();
        let known_hosts = sandbox.scratch().join("known_hosts");
        if known {
            fs::copy(&harness.known_hosts, &known_hosts).expect("copy known_hosts");
        }
        let ssh_config = sandbox.scratch().join("ssh_config");
        fs::write(&ssh_config, "").expect("ssh_config");
        fs::set_permissions(&ssh_config, fs::Permissions::from_mode(0o600)).expect("chmod");
        let server = |id: &str| {
            format!(
                r#"{{"id": "{id}", "host": "{}", "ssh": {{"user": "{id}"}}}}"#,
                harness.host
            )
        };
        let text = format!(
            r#"{{
  "version": 1,
  "defaults": {{"ssh": {{
    "port": {port},
    "identity_file": "{key}",
    "known_hosts_file": "{known}",
    "ssh_config_file": "{config}",
    "multiplex": false
  }}}},
  "servers": [{deploy}, {plain}],
  "sites": [
    {{"id": "single", "server": "deploy", "path": "/var/www/single", "url": "http://single.test"}},
    {{"id": "ftpsite", "server": "deploy", "path": "/home/ftpuser/public_html", "url": "http://ftpsite.test"}},
    {{"id": "plainsite", "server": "plain", "path": "/var/www/single", "url": "http://single.test"}}
  ],
  "groups": [{{"id": "qa", "sites": ["single", "ftpsite"]}}]
}}
"#,
            port = harness.port,
            key = harness.key.display(),
            known = known_hosts.display(),
            config = ssh_config.display(),
            deploy = server("deploy"),
            plain = server("plain"),
        );
        let path = sandbox.inventory_file();
        fs::create_dir_all(path.parent().expect("parent")).expect("~/.apvm");
        fs::write(path, text).expect("inventory");
        Self {
            sandbox,
            known_hosts,
        }
    }

    /// Run `apvm <args>` in the sandbox.
    pub fn run(&self, args: &[&str]) -> Output {
        self.sandbox.run(args)
    }
}

/// stdout parsed as one JSON document.
pub fn json(out: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(out))
        .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}):\n{}", stdout(out)))
}

impl Harness {
    /// Restore `sites` (files, database, `/tmp/apvm*`, WP-CLI configs) to
    /// their post-install snapshot with `harness.sh reset`.
    ///
    /// # Arguments
    ///
    /// * `sites` - The harness's site ids
    pub fn reset(&self, sites: &[&str]) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/e2e/sites/harness.sh");
        let status = std::process::Command::new(script)
            .arg("reset")
            .args(sites)
            .status()
            .expect("harness.sh runs");
        assert!(status.success(), "harness.sh reset {sites:?}");
    }
}

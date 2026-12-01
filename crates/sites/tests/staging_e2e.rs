//! Staging (plan §6.6, P8.1) against the E2E harness's real server
//! (`tests/e2e/sites/`), through the system ssh client: a 20 MB upload
//! whose SHA-256 matches, a `0700` staging directory owned by the site's
//! identity (`www-data:www-data` on `single`, `ftpuser:www-data` on the FTP
//! site), removed after a success and after a failure (a zip changed after
//! inspection is `package_invalid`: what is streamed is hashed, so it is
//! caught during the upload, before the size and digest read on the
//! server, whose `upload_corrupted` is unit-tested), and the stale sweep,
//! which removes only this identity's old directories of the exact name
//! shape, in a temporary directory whose name holds `.` and `+`. A
//! temporary directory another account could change (writable by others
//! without the sticky bit, or owned by another account) is refused before
//! `mktemp`; one the identity owns and others may write is used, but never
//! swept.
//!
//! Gated like `probe_e2e.rs`: every test returns at once unless
//! `APVM_E2E_SITES=1` and the harness address are set, as
//! `eval "$(tests/e2e/sites/harness.sh env)"` does. Tests run one at a
//! time, and remove what they create on the server (also when they fail).
//! Nothing here reads or writes the user's own SSH files.
//!
//! Unix only: the harness runs on macOS and Linux clients.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use apvm_sites::ops::staging::{self, Staging, StagingSite, StagingWarning, Verification};
use apvm_sites::remote::{HostKeyPolicy, SshOptions, SshTransport};
use apvm_sites::wp::probe::probe;
use apvm_sites::{
    Code, Defaults, Error, Inventory, PackageDefect, PluginHints, ResolvedSite, Server, Site,
    SshSettings,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// One test at a time: they share the server's `/tmp`.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A temporary directory whose name holds `.` and `+` (rev 8 audit: found
/// by its literal path, never by a pattern built from it).
const DOTTED_TMP: &str = "/tmp/apvm-e2e-stage.x+y";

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

    /// Run `command` as root on the target (setup and checks), and return
    /// its stdout; it must succeed.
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

/// Runs a root command when a test ends, panicking or not (ignoring its
/// failure, so a failed test does not cascade).
struct Undo<'a> {
    /// The harness.
    harness: &'a Harness,
    /// Idempotent shell text for root.
    command: String,
}

impl Drop for Undo<'_> {
    /// Run the command.
    fn drop(&mut self) {
        let _ = self.harness.root_output(&self.command);
    }
}

/// A private home, an empty ssh_config file, and the zips a test writes.
struct Sandbox {
    /// The directory (deleted on drop).
    dir: tempfile::TempDir,
}

impl Sandbox {
    /// A new sandbox under `/tmp`.
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("apvm-staging-e2e-")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir(dir.path().join("home")).unwrap();
        let config = dir.path().join("ssh_config");
        std::fs::write(&config, "").unwrap();
        std::fs::set_permissions(&config, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        Self { dir }
    }

    /// `name` in the sandbox, as text.
    ///
    /// # Arguments
    ///
    /// * `name` - A relative path
    fn text(&self, name: &str) -> String {
        self.dir.path().join(name).to_str().unwrap().to_string()
    }
}

/// A harness site reached as `deploy`: its record, and the transport.
struct Target {
    /// Keeps the transport's files.
    sandbox: Sandbox,
    /// The site, resolved.
    site: ResolvedSite,
    /// Its server.
    transport: SshTransport,
}

impl Target {
    /// Harness site `id` (`single` or `ftpsite`) as `deploy`, its
    /// `remote_tmp_dir` set to `tmp` when given.
    ///
    /// # Arguments
    ///
    /// * `harness` - The harness
    /// * `id` - The site
    /// * `tmp` - The site's `remote_tmp_dir`, if not the default
    fn new(harness: &Harness, id: &str, tmp: Option<&str>) -> Self {
        let sandbox = Sandbox::new();
        let mut inventory = Inventory::new();
        let defaults = SshSettings {
            ssh_config_file: Some(sandbox.text("ssh_config")),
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
        let path = match id {
            "single" => "/var/www/single",
            "ftpsite" => "/home/ftpuser/public_html",
            other => panic!("unknown harness site {other}"),
        };
        let mut site = Site::new(id, "harness", path);
        site.url = Some(format!("http://{id}.test"));
        site.command_timeout_secs = Some(120);
        site.remote_tmp_dir = tmp.map(str::to_string);
        inventory.add_site(site).unwrap();
        let options = SshOptions::new()
            .with_host_keys(HostKeyPolicy::Strict)
            .with_home(sandbox.dir.path().join("home"))
            .with_config_dir(sandbox.dir.path());
        let transport = SshTransport::new(inventory.resolve_server("harness").unwrap(), options);
        Self {
            site: inventory.resolve_site(id).unwrap(),
            sandbox,
            transport,
        }
    }

    /// The site probed, as staging sees it.
    async fn staging_site(&self) -> StagingSite {
        let probe = probe(&self.transport, &self.site).await.unwrap();
        StagingSite::new(&probe, &self.site).unwrap()
    }

    /// A plugin zip `demo.zip` in the sandbox with a stored (uncompressed)
    /// `data.bin` of `size` noise bytes, inspected on the blocking pool.
    ///
    /// # Arguments
    ///
    /// * `size` - The data file's size
    async fn package(&self, size: usize) -> apvm_sites::PluginPackage {
        let path = write_zip(&self.sandbox.dir.path().join("demo.zip"), size);
        staging::inspect(path, PluginHints::default())
            .await
            .unwrap()
    }
}

/// Write a plugin zip to `path`: `demo/demo.php` and a stored `size`-byte
/// `demo/data.bin` of noise (so the zip is as large as its content).
///
/// # Arguments
///
/// * `path` - The zip file
/// * `size` - The data file's size
fn write_zip(path: &Path, size: usize) -> PathBuf {
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let main = "<?php\n/**\n * Plugin Name: Demo\n * Version: 1.0.0\n */\n";
    writer.start_file("demo/demo.php", stored).unwrap();
    writer.write_all(main.as_bytes()).unwrap();
    writer.start_file("demo/data.bin", stored).unwrap();
    writer.write_all(&noise(size)).unwrap();
    std::fs::write(path, writer.finish().unwrap().into_inner()).unwrap();
    path.to_path_buf()
}

/// `size` bytes of deterministic noise (a linear congruential generator).
///
/// # Arguments
///
/// * `size` - How many bytes
fn noise(size: usize) -> Vec<u8> {
    let mut state: u64 = 0x5EED_F00D;
    (0..size)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8
        })
        .collect()
}

#[tokio::test]
async fn a_20_mb_upload_matches_in_a_private_dir_that_is_removed_after() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, "single", None);
    let site = target.staging_site().await;
    let package = target.package(20_000_000).await;
    assert!(package.size() > 20_000_000);

    let mut staging = Staging::create(&target.transport, site).await.unwrap();
    let dir = staging.dir().path().to_string();
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{dir}'"),
    };
    assert!(dir.starts_with("/tmp/apvm."), "{dir}");
    assert_eq!(
        harness.root(&format!("stat -c '%a %U:%G' '{dir}'")),
        "700 www-data:www-data"
    );

    let staged = staging.upload(&package).await.unwrap();
    assert_eq!(staged.verification, Verification::Sha256);
    assert_eq!(staged.zip.path(), format!("{dir}/package-1.zip"));
    let remote = harness.root(&format!("sha256sum '{}'", staged.zip.path()));
    assert_eq!(remote.split_whitespace().next(), Some(package.sha256()));
    assert_eq!(
        harness.root(&format!("stat -c '%U:%G %s' '{}'", staged.zip.path())),
        format!("www-data:www-data {}", package.size())
    );

    assert_eq!(staging.remove().await, []);
    assert!(!harness.exists(&dir), "{dir} remains");
}

#[tokio::test]
async fn the_ftp_sites_staging_dir_belongs_to_ftpuser_and_www_data() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, "ftpsite", None);
    let site = target.staging_site().await;
    let package = target.package(100_000).await;

    let mut staging = Staging::create(&target.transport, site).await.unwrap();
    let dir = staging.dir().path().to_string();
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{dir}'"),
    };
    assert_eq!(
        harness.root(&format!("stat -c '%a %U:%G' '{dir}'")),
        "700 ftpuser:www-data"
    );
    let staged = staging.upload(&package).await.unwrap();
    assert_eq!(staged.verification, Verification::Sha256);
    assert_eq!(
        harness.root(&format!("stat -c '%U:%G' '{}'", staged.zip.path())),
        "ftpuser:www-data"
    );
    assert_eq!(staging.remove().await, []);
    assert!(!harness.exists(&dir), "{dir} remains");
}

#[tokio::test]
async fn a_zip_changed_after_inspection_is_refused_and_the_dir_still_removed() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let target = Target::new(&harness, "single", None);
    let site = target.staging_site().await;
    let package = target.package(50_000).await;
    // Same size, other bytes: only the digest can tell.
    let mut bytes = std::fs::read(package.path()).unwrap();
    let last = bytes.len() - 100;
    bytes[last] ^= 0xFF;
    std::fs::write(package.path(), bytes).unwrap();

    let mut staging = Staging::create(&target.transport, site).await.unwrap();
    let dir = staging.dir().path().to_string();
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{dir}'"),
    };
    let error = staging.upload(&package).await.unwrap_err();
    // The streamed bytes are hashed: the change is caught by the upload
    // itself, not later by the server-side size and digest check.
    assert_eq!(error.code(), Code::PackageInvalid, "{error}");
    let Error::PackageInvalid {
        defect: PackageDefect::ChangedSinceInspection { inspected, found },
        ..
    } = &error
    else {
        panic!("not a change since inspection: {error:?}");
    };
    assert_eq!(inspected, package.sha256(), "{error}");
    assert_ne!(found, inspected, "{error}");
    assert!(error.to_string().contains("SHA-256"), "{error}");
    assert!(harness.exists(&dir));
    assert_eq!(staging.remove().await, []);
    assert!(!harness.exists(&dir), "{dir} remains");
}

#[tokio::test]
async fn the_stale_sweep_removes_only_this_identitys_old_staging_dirs() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{DOTTED_TMP}' /tmp/apvm-e2e-stageAx+y"),
    };
    // A sticky temporary directory whose name holds `.` and `+`, and a
    // sibling a regex built from that name would also match.
    let old = "touch -d '2 days ago'";
    harness.root(&format!(
        "install -d -m 1777 '{DOTTED_TMP}' /tmp/apvm-e2e-stageAx+y && cd '{DOTTED_TMP}' && \
         install -d -o www-data -g www-data -m 0700 apvm.staleOLD01 apvm.staleNEW01 \
           apvm.stale-x-01 apvm.staleOLD012 /tmp/apvm-e2e-stageAx+y/apvm.staleOLD01 && \
         install -d -o ftpuser -g www-data -m 0700 apvm.staleFTP01 && \
         install -o www-data -g www-data -m 0600 /dev/null apvm.staleFIL01 && \
         {old} apvm.staleOLD01 apvm.stale-x-01 apvm.staleOLD012 apvm.staleFTP01 \
           apvm.staleFIL01 /tmp/apvm-e2e-stageAx+y/apvm.staleOLD01"
    ));
    let target = Target::new(&harness, "single", Some(DOTTED_TMP));
    let site = target.staging_site().await;
    let staging = Staging::create(&target.transport, site).await.unwrap();
    assert_eq!(staging.warnings(), [] as [StagingWarning; 0]);
    let made = staging.dir().path().to_string();
    assert!(made.starts_with(&format!("{DOTTED_TMP}/apvm.")), "{made}");

    let listed = harness.root(&format!("ls -A '{DOTTED_TMP}'"));
    let mut left: Vec<&str> = listed.lines().collect();
    left.sort_unstable();
    let name = made.rsplit('/').next().unwrap_or_default();
    let mut expected = vec![
        "apvm.stale-x-01",
        "apvm.staleFIL01",
        "apvm.staleFTP01",
        "apvm.staleNEW01",
        "apvm.staleOLD012",
        name,
    ];
    expected.sort_unstable();
    assert_eq!(left, expected, "only apvm.staleOLD01 goes");
    assert!(harness.exists("/tmp/apvm-e2e-stageAx+y/apvm.staleOLD01"));
    assert_eq!(staging.remove().await, []);
    assert!(!harness.exists(&made));
}

#[tokio::test]
async fn a_tmp_dir_another_account_can_change_is_refused_before_mktemp() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let open = "/tmp/apvm-e2e-open";
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{open}'"),
    };
    // `open` is writable by everyone without the sticky bit: any account
    // could rename a staging directory in it and put its own in place
    // (P8.1 audit). `open/ftp` is safe by mode but owned by ftpuser, and
    // `open/link` is ftpuser's link to `/tmp`; the unsafe ancestor is
    // what refuses them first.
    harness.root(&format!(
        "install -d -m 0777 '{open}' && install -d -o ftpuser -g www-data -m 0755 '{open}/ftp' \
         && ln -s /tmp '{open}/link' && chown -h ftpuser '{open}/link'"
    ));
    let cases = [
        (
            open.to_string(),
            "others can write /tmp/apvm-e2e-open, which is not sticky",
        ),
        (
            format!("{open}/ftp"),
            "others can write /tmp/apvm-e2e-open, which is not sticky",
        ),
    ];
    for (tmp, reason) in &cases {
        let target = Target::new(&harness, "single", Some(tmp));
        let site = target.staging_site().await;
        let error = Staging::create(&target.transport, site).await.unwrap_err();
        assert_eq!(error.code(), Code::StagingFailed, "{error}");
        assert!(
            error
                .to_string()
                .starts_with(&format!("refusing to stage in '{tmp}': {reason}; ")),
            "{error}"
        );
    }
    // Sticky, the parent no longer lets others swap entries: then the
    // owner of `ftp` and of `link` is what is refused.
    harness.root(&format!("chmod 1777 '{open}'"));
    let cases = [
        (
            format!("{open}/ftp"),
            "/tmp/apvm-e2e-open/ftp is owned by another account",
        ),
        (
            format!("{open}/link"),
            "the link /tmp/apvm-e2e-open/link is owned by another account",
        ),
    ];
    for (tmp, reason) in &cases {
        let target = Target::new(&harness, "single", Some(tmp));
        let site = target.staging_site().await;
        let error = Staging::create(&target.transport, site).await.unwrap_err();
        assert_eq!(error.code(), Code::StagingFailed, "{error}");
        assert!(
            error
                .to_string()
                .starts_with(&format!("refusing to stage in '{tmp}': {reason}; ")),
            "{error}"
        );
    }
    let left = harness.root(&format!("find '{open}' -name 'apvm.*' | wc -l"));
    assert_eq!(left, "0", "nothing was created");
    // The same directory, sticky, is accepted for the identity.
    let target = Target::new(&harness, "single", Some(open));
    let site = target.staging_site().await;
    let staging = Staging::create(&target.transport, site).await.unwrap();
    let made = staging.dir().path().to_string();
    assert!(made.starts_with(&format!("{open}/apvm.")), "{made}");
    assert_eq!(staging.remove().await, []);
    assert!(!harness.exists(&made));
}

#[tokio::test]
async fn no_sweep_in_a_tmp_dir_the_identity_owns_and_others_may_write() {
    let Some(harness) = Harness::get() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let tmp = "/tmp/apvm-e2e-shared";
    let _undo = Undo {
        harness: &harness,
        command: format!("rm -rf -- '{tmp}'"),
    };
    // www-data owns it and everyone may write it (sticky): www-data could
    // rename other accounts' entries there, so nothing is swept.
    harness.root(&format!(
        "install -d -o www-data -g www-data -m 1777 '{tmp}' && \
         install -d -o www-data -g www-data -m 0700 '{tmp}/apvm.staleOLD01' && \
         touch -d '2 days ago' '{tmp}/apvm.staleOLD01'"
    ));
    let target = Target::new(&harness, "single", Some(tmp));
    let site = target.staging_site().await;
    let staging = Staging::create(&target.transport, site).await.unwrap();
    assert_eq!(
        staging.warnings(),
        [StagingWarning::SweepSkipped { dir: tmp.into() }]
    );
    assert!(harness.exists(&format!("{tmp}/apvm.staleOLD01")));
    let made = staging.dir().path().to_string();
    assert_eq!(staging.remove().await.len(), 1, "the warning is kept");
    assert!(!harness.exists(&made));
}

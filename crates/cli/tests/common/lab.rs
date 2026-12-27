//! The hermetic server of the CLI tests: [`Lab`], a sandbox whose inventory
//! reaches `fake-ssh`, which runs the remote commands on this machine over
//! a WordPress root driven by `fake-wp` (`tests/support/fake-remote/`), and
//! [`json`]. Included by path from each test file
//! (`#[path = "common/lab.rs"] mod lab;`), after `mod common;`.
// Each test binary uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use crate::common::{Sandbox, stdout};

/// The real tools the "server" may run.
pub const TOOLS: [&str; 27] = [
    "sh", "id", "stat", "readlink", "printenv", "env", "test", "df", "grep", "cat", "sleep",
    // The site lock's script (`wp activate|deactivate`, plan §6.13).
    "ls", "mkdir", "mv", "rm", "rmdir", "mktemp", "find", "sed", "head", "date", "touch",
    // The ownership step (plan §6.8).
    "chgrp", "chmod",
    // Staging (`wp install`, plan §6.6); no checksum tool, so uploads are
    // checked by size (a warning).
    "tee", "wc", "awk",
];

/// A committed fake program.
///
/// # Arguments
///
/// * `name` - `fake-ssh`, `fake-sudo` or `fake-wp`
pub fn fake(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/support/fake-remote")
        .join(name);
    fs::canonicalize(path).expect("the fake programs are committed")
}

/// Where `program` is on this machine's `PATH`.
pub fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// `id <flag>`'s answer for the user running the tests.
pub fn id(flag: &str) -> String {
    let out = std::process::Command::new("id")
        .arg(flag)
        .output()
        .expect("id runs");
    String::from_utf8(out.stdout)
        .expect("UTF-8")
        .trim()
        .to_string()
}

/// Give `path` exactly `mode`, whatever the umask.
pub fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

/// One hermetic server (fake-ssh) and WordPress root, with an inventory
/// in the sandbox's default location.
pub struct Lab {
    /// The sandbox the binary runs in.
    pub sandbox: Sandbox,
    /// The lab directory (deleted on drop).
    _dir: tempfile::TempDir,
    /// Its canonical path.
    pub base: PathBuf,
}

impl Lab {
    /// A lab with every tool linked, and a WordPress root at `site/`.
    /// `None` when a tool is missing on this machine.
    pub fn new() -> Option<Self> {
        let dir = tempfile::Builder::new()
            .prefix("apvm-cli-remote-")
            .tempdir_in("/tmp")
            .expect("lab dir");
        let base = fs::canonicalize(dir.path()).expect("canonical");
        set_mode(&base, 0o700);
        let bin = base.join("bin");
        fs::create_dir(&bin).expect("bin");
        for tool in TOOLS {
            let Some(real) = which(tool) else {
                eprintln!("skipped: no {tool} on PATH");
                return None;
            };
            std::os::unix::fs::symlink(real, bin.join(tool)).expect("link");
        }
        std::os::unix::fs::symlink(fake("fake-sudo"), bin.join("sudo")).expect("link");
        std::os::unix::fs::symlink(fake("fake-wp"), bin.join("wp")).expect("link");
        fs::write(bin.join("sudo-policy"), format!("allow {}:*\n", id("-un"))).expect("policy");
        let lab = Self {
            sandbox: Sandbox::new(),
            _dir: dir,
            base,
        };
        lab.wordpress("site");
        fs::write(lab.path("id_ed25519"), "not a real key\n").expect("key");
        lab.ssh_config("ssh_config", "");
        lab.inventory("");
        Some(lab)
    }

    /// `name` in the lab.
    pub fn path(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }

    /// `name` in the lab, as a string.
    pub fn text(&self, name: &str) -> String {
        self.path(name).to_str().expect("UTF-8 path").to_string()
    }

    /// A WordPress root at `name`, owned by this user and its group, whose
    /// facts report its own plugins directory.
    pub fn wordpress(&self, name: &str) {
        let root = self.path(name);
        for sub in ["wp-content/plugins", "wp-includes", ".fake-wp"] {
            fs::create_dir_all(root.join(sub)).expect("site dirs");
        }
        fs::write(root.join("wp-includes/version.php"), "<?php\n").expect("version.php");
        // BSD systems give new entries their parent's group (wheel under
        // /tmp): give the site the user's own, as a hosting account has.
        let gid: u32 = id("-g").parse().expect("gid");
        for sub in ["", "wp-content", "wp-content/plugins"] {
            std::os::unix::fs::chown(root.join(sub), None, Some(gid)).expect("chgrp");
            set_mode(&root.join(sub), 0o755);
        }
        let plugins = format!("{}/wp-content/plugins", root.display());
        let content = format!("{}/wp-content", root.display());
        let facts = format!(
            r#"{{"wp_cli_version":"2.12.0","php_version":"8.4.26","wp_version":"7.1.3","multisite":false,"plugin_dir":"{plugins}","plugin_dir_realpath":"{plugins}","content_dir":"{content}","content_dir_realpath":"{content}","siteurl":"http://lab.test","home":"http://lab.test","disallow_file_mods":false}}"#
        );
        fs::write(root.join(".fake-wp/facts.json"), facts).expect("facts");
    }

    /// An ssh_config file `name` (`0600`) with fake-ssh's `path` directive
    /// and `extra` directives (`#fake-ssh: fail auth\n`, …).
    pub fn ssh_config(&self, name: &str, extra: &str) {
        let file = self.path(name);
        let text = format!("#fake-ssh: path {}\n{extra}", self.path("bin").display());
        fs::write(&file, text).expect("ssh_config");
        set_mode(&file, 0o600);
    }

    /// Write the inventory: defaults pointing at fake-ssh, server `lab`,
    /// site `lab` on it, then `extra` JSON members of `servers`/`sites`
    /// (each with a leading comma) before the closing brackets.
    pub fn inventory(&self, extra_servers: &str) {
        self.write_inventory(extra_servers, &self.site_json("lab", "site"));
    }

    /// The inventory text with `servers` added to server `lab` and
    /// `sites` as the sites.
    pub fn write_inventory(&self, extra_servers: &str, sites: &str) {
        let text = format!(
            r#"{{
  "version": 1,
  "defaults": {{"ssh": {{
    "user": "deploy",
    "identity_file": "{key}",
    "known_hosts_file": "{known}",
    "ssh_config_file": "{config}",
    "binary": "{ssh}",
    "multiplex": false
  }}}},
  "servers": [{{"id": "lab", "host": "lab.test"}}{extra_servers}],
  "sites": [{sites}],
  "groups": []
}}
"#,
            key = self.text("id_ed25519"),
            known = self.text("known_hosts"),
            config = self.text("ssh_config"),
            ssh = fake("fake-ssh").display(),
        );
        let path = self.sandbox.inventory_file();
        fs::create_dir_all(path.parent().expect("parent")).expect("~/.apvm");
        fs::write(path, text).expect("inventory");
    }

    /// A site record `id` on server `lab` at the lab's `root`.
    pub fn site_json(&self, id: &str, root: &str) -> String {
        format!(
            r#"{{"id": "{id}", "server": "lab", "path": "{}", "command_timeout_secs": 60}}"#,
            self.text(root)
        )
    }

    /// Run `apvm <args>` in the sandbox.
    pub fn run(&self, args: &[&str]) -> Output {
        self.sandbox.run(args)
    }

    /// The inventory's text.
    pub fn inventory_text(&self) -> String {
        fs::read_to_string(self.sandbox.inventory_file()).expect("inventory")
    }
}

/// stdout parsed as one JSON document.
pub fn json(out: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(out))
        .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}):\n{}", stdout(out)))
}

/// `plugin list`'s rows for a site with BackWPup free and pro, Akismet, a
/// must-use plugin and a drop-in (one line, as WP-CLI prints it).
pub const PLUGINS: &str = concat!(
    r#"[{"name":"akismet","status":"inactive","version":"5.7.2","file":"akismet/akismet.php","title":"Akismet"},"#,
    r#"{"name":"backwpup","status":"active","version":"5.7.6","file":"backwpup/backwpup.php","title":"BackWPup"},"#,
    r#"{"name":"backwpup-pro","status":"inactive","version":"5.7.6","file":"backwpup-pro/backwpup.php","title":"BackWPup Pro"},"#,
    r#"{"name":"mu","status":"must-use","version":"","file":"mu.php","title":"MU \u001b[31m"},"#,
    r#"{"name":"advanced-cache.php","status":"dropin","version":"","file":"advanced-cache.php","title":""}]"#
);

impl Lab {
    /// Give the WordPress root `root` the plugins of [`PLUGINS`], its pro
    /// edition's license file holding `license` (none when `None`).
    pub fn plugins(&self, root: &str, license: Option<&str>) {
        fs::write(self.path(&format!("{root}/.fake-wp/plugins.json")), PLUGINS).expect("list");
        let dir = self.path(&format!(
            "{root}/wp-content/plugins/backwpup-pro/inc/Pro/License"
        ));
        fs::create_dir_all(&dir).expect("pro dir");
        if let Some(text) = license {
            fs::write(dir.join("License.php"), text).expect("license");
        }
    }

    /// Sites `de`, `en` and `unknown` (pro-de, pro-en and no license
    /// file), and `down` on a server ssh cannot reach, in that order.
    pub fn variant_sites(&self) {
        for (root, license) in [
            ("de", Some("<?php $u = 'https://backwpup.de/';\n")),
            ("en", Some("<?php $u = 'https://backwpup.com/';\n")),
            ("unknown", None),
        ] {
            self.wordpress(root);
            self.plugins(root, license);
        }
        self.ssh_config("refused", "#fake-ssh: fail refused\n");
        let down = format!(
            r#", {{"id": "down", "host": "down.test", "ssh": {{"ssh_config_file": "{}"}}}}"#,
            self.text("refused")
        );
        let sites = [
            self.site_json("de", "de"),
            self.site_json("en", "en"),
            self.site_json("unknown", "unknown"),
            self.site_json("down", "site")
                .replace(r#""server": "lab""#, r#""server": "down""#),
        ]
        .join(", ");
        self.write_inventory(&down, &sites);
    }

    /// The run logs in the sandbox's `~/.apvm/logs/sites`, by name. Not
    /// creation order: runs in the same second sort by operation, and a
    /// collision's `-2` sorts before the first log; use [`Lab::new_log`].
    pub fn run_logs(&self) -> Vec<PathBuf> {
        let dir = self.sandbox.home().join(".apvm/logs/sites");
        let mut logs: Vec<PathBuf> = fs::read_dir(dir)
            .map(|entries| entries.filter_map(|e| Some(e.ok()?.path())).collect())
            .unwrap_or_default();
        logs.sort();
        logs
    }

    /// The one run log made since `before` (an earlier [`Lab::run_logs`]).
    ///
    /// # Panics
    ///
    /// Unless exactly one new log exists.
    pub fn new_log(&self, before: &[PathBuf]) -> PathBuf {
        let mut made: Vec<PathBuf> = self
            .run_logs()
            .into_iter()
            .filter(|log| !before.contains(log))
            .collect();
        assert_eq!(made.len(), 1, "one new run log: {made:?}");
        made.remove(0)
    }
}

impl Lab {
    /// Make the lab's site (`site/`) hold `plugins` (fake-wp's `SLUG
    /// STATUS` lines), each a folder with its main file (`0755`/`0644`,
    /// the user's group), with BackWPup Pro's pro-en license marker when
    /// listed; its `remote_tmp_dir` (where the site lock goes) is the
    /// lab's private `tmp/`.
    pub fn lifecycle_site(&self, plugins: &str) {
        let root = self.path("site");
        fs::write(root.join(".fake-wp/plugins"), plugins).expect("plugins");
        let gid: u32 = id("-g").parse().expect("gid");
        for slug in plugins.lines().filter_map(|line| line.split(' ').next()) {
            let folder = root.join("wp-content/plugins").join(slug);
            fs::create_dir(&folder).expect("plugin folder");
            let main = folder.join(format!("{slug}.php"));
            fs::write(&main, "<?php\n").expect("main file");
            for (path, mode) in [(&folder, 0o755), (&main, 0o644)] {
                std::os::unix::fs::chown(path, None, Some(gid)).expect("chgrp");
                set_mode(path, mode);
            }
        }
        if plugins.contains("backwpup-pro ") {
            let dir = root.join("wp-content/plugins/backwpup-pro/inc/Pro/License");
            fs::create_dir_all(&dir).expect("license dir");
            fs::write(
                dir.join("License.php"),
                "<?php $u = 'https://backwpup.com/';\n",
            )
            .expect("license");
        }
        let tmp = self.path("tmp");
        fs::create_dir(&tmp).expect("tmp");
        set_mode(&tmp, 0o700);
        let site = self.site_json("lab", "site").replace(
            r#""command_timeout_secs": 60"#,
            &format!(
                r#""command_timeout_secs": 60, "remote_tmp_dir": "{}""#,
                self.text("tmp")
            ),
        );
        self.write_inventory("", &site);
    }

    /// fake-wp's `plugins` state now.
    pub fn wp_plugins(&self) -> String {
        fs::read_to_string(self.path("site/.fake-wp/plugins")).expect("plugins")
    }

    /// The site lock's directory (named after the site's plugins
    /// directory, plan §6.13).
    pub fn lock_dir(&self) -> PathBuf {
        let plugins = self.text("site/wp-content/plugins");
        let name = apvm_sites::remote::LockName::of(&plugins);
        self.path("tmp").join(name.as_str())
    }

    /// The `wp` calls fake-wp saw on the site, each as its arguments
    /// joined by spaces (lock, probe and read calls included).
    pub fn wp_calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.path("site/.fake-wp/log")).unwrap_or_default();
        log.split("end\n")
            .filter(|call| !call.trim().is_empty())
            .map(|call| {
                call.lines()
                    .filter_map(|line| line.strip_prefix("arg: "))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }
}

impl Lab {
    /// The plugin commands fake-wp ran that change it (`plugin activate|
    /// deactivate|uninstall|delete …`), in order.
    pub fn wp_mutations(&self) -> Vec<String> {
        self.wp_calls()
            .into_iter()
            .filter(|call| {
                ["activate", "deactivate", "uninstall", "delete"]
                    .iter()
                    .any(|verb| call.starts_with(&format!("plugin {verb} ")))
            })
            .collect()
    }

    /// Make the site set `DISALLOW_FILE_MODS`.
    pub fn disallow_file_mods(&self) {
        let path = self.path("site/.fake-wp/facts.json");
        let facts = fs::read_to_string(&path).expect("facts");
        let set = facts.replace(
            r#""disallow_file_mods":false"#,
            r#""disallow_file_mods":true"#,
        );
        assert_ne!(set, facts, "the facts name disallow_file_mods");
        fs::write(path, set).expect("facts");
    }
}

/// A zip of the folder `slug` with `files` (`(path in it, content)`). Stored,
/// not compressed: a sample may have the hash or size of these bytes, which
/// must not change with a compressor's version.
pub fn zip_of(slug: &str, files: &[(&str, &str)]) -> Vec<u8> {
    use std::io::Write;
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (file, content) in files {
        let entry = format!("{slug}/{file}");
        writer.start_file(entry, stored).expect("entry");
        writer.write_all(content.as_bytes()).expect("content");
    }
    writer.finish().expect("zip").into_inner()
}

impl Lab {
    /// `zips/<slug>.zip` in the lab: `<slug>/<slug>.php` at version 1.0
    /// (what fake-wp lists after installing it) with `headers` lines
    /// added; its path.
    pub fn plugin_zip(&self, slug: &str, headers: &str) -> String {
        self.zip_of(&format!("{slug}.zip"), slug, "1.0", headers, &[])
    }

    /// `zips/<name>` in the lab: `<slug>/<slug>.php` at `version` with
    /// `headers` lines added, and the `files` (`(path in the folder,
    /// content)`), made by [`zip_of`]; its path.
    pub fn zip_of(
        &self,
        name: &str,
        slug: &str,
        version: &str,
        headers: &str,
        files: &[(&str, &str)],
    ) -> String {
        let dir = self.path("zips");
        fs::create_dir_all(&dir).expect("zips");
        let main =
            format!("<?php\n/**\n * Plugin Name: {slug}\n * Version: {version}\n{headers} */\n");
        let main_file = format!("{slug}.php");
        let files = [&[(main_file.as_str(), main.as_str())], files].concat();
        let path = dir.join(name);
        fs::write(&path, zip_of(slug, &files)).expect("write");
        path.to_str().expect("UTF-8 path").to_string()
    }

    /// The `wp` calls that change plugins, installs included.
    pub fn wp_changes(&self) -> Vec<String> {
        self.wp_calls()
            .into_iter()
            .filter(|call| {
                ["install", "activate", "deactivate", "uninstall", "delete"]
                    .iter()
                    .any(|verb| call.starts_with(&format!("plugin {verb} ")))
            })
            .collect()
    }

    /// The entries of the site's `remote_tmp_dir` (staging directories,
    /// the lock), sorted.
    pub fn tmp_entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path("tmp"))
            .expect("tmp")
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        names
    }
}

impl Lab {
    /// The mode bits of `name` in the lab.
    pub fn mode(&self, name: &str) -> u32 {
        fs::metadata(self.path(name))
            .expect("stat")
            .permissions()
            .mode()
            & 0o7777
    }
}

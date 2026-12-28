//! Where a sample runs: a throwaway home, its server when it needs one, and
//! the names its paths have in the sample files.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use apvm_container::Php;
use apvm_container::test_support::recipe_hash;

use crate::common::{APVM, Sandbox, assert_exit};
use crate::lab::{Lab, fake, id};
use crate::volatile::{self, Account, Person};

/// Commands that replace or delete the binary they run from: always run
/// from a copy in the throwaway home, never from the build output.
const SELF_CHANGING: [&str; 2] = ["update", "uninstall"];

/// The world one run happens in, made anew for each.
pub enum Scene {
    /// A home, a working directory and a cache, all empty at first.
    Bare(Sandbox),
    /// The same, with an inventory whose site `lab` is on the fake server.
    Lab(Box<Lab>),
}

/// Whether the run's stderr has a reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stderr {
    /// Captured.
    Open,
    /// A pipe whose reader is gone, as in `apvm … 2>&1 >out | true`.
    Closed,
}

impl Scene {
    /// Nothing but an empty home.
    pub fn bare() -> Option<Self> {
        Some(Self::Bare(Sandbox::new()))
    }

    /// An inventory with server `qa`, its sites `shop` and `blog`, and the
    /// group `all` of both. Nothing there can be reached.
    pub fn inventory() -> Option<Self> {
        let sandbox = Sandbox::new();
        for args in [
            "server add qa --host qa.example.test --user deploy --no-test",
            "site add shop --server qa --path /srv/shop --url https://shop.example.test --no-test",
            "site add blog --server qa --path /srv/blog --no-test",
            "group add all shop blog",
        ] {
            let args: Vec<&str> = args.split(' ').collect();
            assert_exit(&sandbox.run(&args), 0);
        }
        Some(Self::Bare(sandbox))
    }

    /// The fake server with its site `lab`, which has `plugins` (one `SLUG
    /// STATUS` line each). `None` when this machine lacks a tool of
    /// [`Lab`].
    pub fn site(plugins: &str) -> Option<Self> {
        let lab = Lab::new()?;
        lab.lifecycle_site(plugins);
        Some(Self::Lab(Box::new(lab)))
    }

    /// The sandbox the commands run in.
    pub fn sandbox(&self) -> &Sandbox {
        match self {
            Self::Bare(sandbox) => sandbox,
            Self::Lab(lab) => &lab.sandbox,
        }
    }

    /// The binary `command` runs from; a copy in the home, made anew, for
    /// [`SELF_CHANGING`] ones.
    pub fn binary(&self, command: &str) -> PathBuf {
        if SELF_CHANGING.contains(&command) {
            self.sandbox().installed_copy()
        } else {
            APVM.into()
        }
    }

    /// Put a `gh` that fails first on the `PATH`: the real one, asked for a
    /// token, leaves files of its own in the home.
    pub fn without_gh(&self) {
        let tools = self.sandbox().scratch().join("bin");
        fs::create_dir_all(&tools).expect("tools directory");
        let gh = tools.join("gh");
        fs::write(&gh, "#!/bin/sh\nexit 1\n").expect("gh");
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("executable");
    }

    /// Everything in the home (config, inventory, installed binary) and the
    /// working directory: each path with its content, `None` for what is not
    /// a file. Not the cache: some commands open it before they start.
    pub fn files(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let sandbox = self.sandbox();
        let mut left = vec![sandbox.home().to_path_buf(), sandbox.cwd().to_path_buf()];
        let mut found = BTreeMap::new();
        while let Some(path) = left.pop() {
            if path.is_dir() && !path.is_symlink() {
                let entries = fs::read_dir(&path).expect("a readable directory");
                left.extend(entries.map(|entry| entry.expect("entry").path()));
            }
            let content = fs::read(&path).ok();
            found.insert(path, content);
        }
        found
    }

    /// `apvm <args>`, ready to run, a [`Self::named`] path in an argument
    /// (`<LAB>/x`) replaced by the real one.
    ///
    /// # Arguments
    ///
    /// * `command` - The command `args` run (`cache info`), which decides
    ///   the binary, see [`SELF_CHANGING`]
    /// * `args` - All the arguments, `command` included
    ///
    /// `<SCRATCH>/bin` comes first on its `PATH`: a scene puts stand-ins for
    /// the tools of a build there. It is all of it after
    /// [`Self::without_system_tools`].
    pub fn command(&self, command: &str, args: &[&str]) -> Command {
        let sandbox = self.sandbox();
        let mut run = sandbox.command_for(&self.binary(command));
        let tools = sandbox.scratch().join("bin");
        let path = if self.no_system_file().exists() {
            tools.display().to_string()
        } else {
            format!("{}:{}", tools.display(), sandbox.path())
        };
        run.env("PATH", path)
            .args(args.iter().map(|arg| self.real(arg)))
            // Nothing listens there, so a download by reqwest fails. Not a
            // guard for all: octocrab (GitHub's API) ignores it, hence
            // `NEEDS_NETWORK` in `proof.rs`.
            .env("HTTPS_PROXY", "http://127.0.0.1:9");
        run
    }

    /// Take the system's programs off the `PATH`: no engine is installed.
    pub fn without_system_tools(&self) {
        fs::write(self.no_system_file(), "").expect("a mark");
    }

    /// The mark of [`Self::without_system_tools`].
    fn no_system_file(&self) -> PathBuf {
        self.sandbox().scratch().join("no-system-tools")
    }

    /// What every run in this scene gets on stdin, `text` (else nothing).
    pub fn pipes(&self, text: &str) {
        fs::write(self.stdin_file(), text).expect("stdin file");
    }

    /// Where [`Self::pipes`] keeps it.
    fn stdin_file(&self) -> PathBuf {
        self.sandbox().scratch().join("stdin")
    }

    /// Run [`Self::command`] with nobody to ask.
    ///
    /// # Arguments
    ///
    /// * `command`, `args` - As there
    /// * `stderr` - Whether stderr has a reader
    pub fn run(&self, command: &str, args: &[&str], stderr: Stderr) -> Output {
        let mut run = self.command(command, args);
        let piped = fs::File::open(self.stdin_file());
        run.stdin(piped.map_or_else(|_| Stdio::null(), Stdio::from))
            .stdout(Stdio::piped())
            .stderr(match stderr {
                Stderr::Open => Stdio::piped(),
                Stderr::Closed => Stdio::from(closed_pipe()),
            });
        crate::common::spawn_retrying_busy(|| run.spawn())
            .and_then(std::process::Child::wait_with_output)
            .expect("apvm runs")
    }

    /// The document `text` with all that depends on the run or the machine
    /// replaced by a name: paths and apvm's version ([`Self::names`]), then
    /// [`volatile::named`].
    pub fn named(&self, text: &str) -> String {
        let text = self
            .names()
            .iter()
            .fold(text.to_string(), |text, (name, real)| {
                text.replace(real, name)
            });
        let person = |number, name| Person {
            id: id(number),
            name: id(name),
        };
        let account = Account {
            user: person("-u", "-un"),
            group: person("-g", "-gn"),
            groups: id("-G"),
        };
        volatile::named(&text, &account)
    }

    /// `arg` with the names of paths replaced by the real ones.
    fn real(&self, arg: &str) -> String {
        self.names()
            .iter()
            .fold(arg.to_string(), |arg, (name, real)| arg.replace(name, real))
    }

    /// Each name with what it stands for, inner paths before those around
    /// them. A path a symlink leads to (macOS's `/var`) comes first, as it
    /// is what apvm prints and holds the other one.
    fn names(&self) -> Vec<(&'static str, String)> {
        let sandbox = self.sandbox();
        let cache = sandbox.cache_env_dir();
        let mut dirs = vec![
            ("<CACHE>", cache.as_path()),
            ("<HOME>", sandbox.home()),
            ("<CWD>", sandbox.cwd()),
            ("<SCRATCH>", sandbox.scratch()),
        ];
        if let Self::Lab(lab) = self {
            dirs.push(("<LAB>", &lab.base));
        }
        let real = dirs
            .iter()
            .filter_map(|(name, dir)| Some((*name, canonical(dir)?)));
        let as_given = dirs.iter().map(|(name, dir)| (*name, dir.to_path_buf()));
        let tools = fake("fake-ssh");
        let tools = tools
            .parent()
            .map(|dir| ("<FAKE-REMOTE>", dir.to_path_buf()));
        real.chain(as_given)
            .chain(tools)
            .map(|(name, path)| (name, path.display().to_string()))
            .chain([
                ("<APVM-VERSION>", env!("CARGO_PKG_VERSION").to_string()),
                ("<RECIPE>", recipe_hash()),
                ("<PHP-7.4>", Php::V7_4.digest().to_string()),
            ])
            .collect()
    }
}

/// `dir` with its symlinks resolved. The last part may be missing: a cache
/// has the same name whether the run made it or not.
fn canonical(dir: &Path) -> Option<PathBuf> {
    let parent = fs::canonicalize(dir.parent()?).ok()?;
    let path = parent.join(dir.file_name()?);
    Some(fs::canonicalize(&path).unwrap_or(path))
}

/// The write end of a pipe nobody reads.
fn closed_pipe() -> std::io::PipeWriter {
    let (_, writer) = std::io::pipe().expect("pipe");
    writer
}

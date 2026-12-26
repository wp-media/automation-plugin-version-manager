//! Where a sample runs: a throwaway home, its server when it needs one, and
//! the names its paths have in the sample files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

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

    /// Run `apvm <args>`, a [`Self::named`] path in an argument (`<LAB>/x`)
    /// replaced by the real one.
    ///
    /// # Arguments
    ///
    /// * `command` - The command `args` run (`cache info`), which decides
    ///   the binary, see [`SELF_CHANGING`]
    /// * `args` - All the arguments, `command` included
    /// * `stderr` - Whether stderr has a reader
    ///
    /// `<SCRATCH>/bin` comes first on its `PATH`: a scene puts stand-ins for
    /// the tools of a build there.
    pub fn run(&self, command: &str, args: &[&str], stderr: Stderr) -> Output {
        let sandbox = self.sandbox();
        let copy = SELF_CHANGING
            .contains(&command)
            .then(|| sandbox.installed_copy());
        let mut run = sandbox.command_for(copy.as_deref().unwrap_or(Path::new(APVM)));
        let tools = sandbox.scratch().join("bin");
        run.env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
            .args(args.iter().map(|arg| self.real(arg)))
            // Nothing listens there, so a download by reqwest fails. Not a
            // guard for all: octocrab (GitHub's API) ignores it, hence
            // `NEEDS_NETWORK` in `proof.rs`.
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .stdin(Stdio::null())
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
            .chain([("<APVM-VERSION>", env!("CARGO_PKG_VERSION").to_string())])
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

//! The fake engine (`tests/support/fake-engine`, a shell script that tells
//! what it can do) for tests of this crate and, with the `test-support`
//! feature, of others.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a Podman without settings of its own tells of the mounts of apvm's
/// containers. A line more is a mount or a device that its settings add.
pub const PODMAN_MOUNTS: &str = include_str!("run/fixtures/podman-5.4-rootless.txt");

/// A `docker` or `podman` that starts no container: it records its calls and
/// answers as told.
#[derive(Debug)]
pub struct FakeEngine {
    /// Where it keeps its calls and answers.
    state: PathBuf,
}

impl FakeEngine {
    /// Puts it into a folder, which then goes on `PATH`.
    ///
    /// # Arguments
    ///
    /// * `folder` - The folder
    /// * `name` - The program's name: `docker` or `podman`
    pub fn install(folder: &Path, name: &str) -> Self {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/support/fake-engine");
        let script = script.canonicalize().expect("the fake engine");
        std::os::unix::fs::symlink(script, folder.join(name)).expect("a link");
        let state = folder.join(format!("{name}.d"));
        fs::create_dir_all(state.join("answers")).expect("its folder");
        Self { state }
    }

    /// Tells it how to answer a call.
    ///
    /// # Arguments
    ///
    /// * `call` - The call, such as `ps`, `image-inspect`, or `run.2` for
    ///   the second `run`
    /// * `script` - What it does then, as shell script
    pub fn answer(&self, call: &str, script: &str) {
        fs::write(self.state.join("answers").join(call), script).expect("an answer");
    }

    /// Makes every call fail. They are still recorded: check
    /// [`Self::calls`].
    pub fn forbid(&self) {
        fs::write(self.state.join("forbidden"), "").expect("a mark");
    }

    /// The arguments of every call so far, in the order they came.
    pub fn calls(&self) -> Vec<Vec<String>> {
        (1..)
            .map_while(|n| fs::read_to_string(self.of_call(n, "args")).ok())
            .map(|args| args.split_terminator('\0').map(String::from).collect())
            .collect()
    }

    /// The environment of the `n`-th call, from 1, one `NAME=value` per line.
    pub fn env(&self, n: usize) -> String {
        let env = fs::read(self.of_call(n, "env")).expect("the call's environment");
        String::from_utf8_lossy(&env).into_owned()
    }

    /// Waits until it was called `n` times. Never gives up: race it with the
    /// work under test (`apvm_process::test_support::during`).
    pub async fn called(&self, n: usize) {
        appears(&self.of_call(n, "args")).await;
    }

    /// Waits until the stdin of the `n`-th call, from 1, was closed. Only for
    /// a call answered with `hold`. Never gives up.
    pub async fn let_go(&self, n: usize) {
        appears(&self.of_call(n, "ended")).await;
    }

    /// A file of the `n`-th call.
    fn of_call(&self, n: usize, file: &str) -> PathBuf {
        self.state.join("calls").join(n.to_string()).join(file)
    }
}

/// Waits until a file is there.
async fn appears(file: &Path) {
    while !file.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

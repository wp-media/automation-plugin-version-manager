//! The fake engine (`tests/support/fake-engine`, a shell script that tells
//! what it can do) for tests of this crate and, with the `test-support`
//! feature, of others.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::image::recipe;

/// The script of `tests/support/fake-engine-store` that answers a call.
macro_rules! store_answer {
    ($call:literal) => {
        include_str!(concat!("../../../tests/support/fake-engine-store/", $call))
    };
}

/// What a Podman without settings of its own tells of the mounts of apvm's
/// containers. A line more is a mount or a device that its settings add.
pub const PODMAN_MOUNTS: &str = include_str!("run/fixtures/podman-5.4-rootless.txt");

/// What the names of this apvm's images have in common: the hash of their
/// recipe.
#[must_use]
pub fn recipe_hash() -> String {
    recipe::hash()
}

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

    /// Makes a `podman` a remote client, as every one on macOS and Windows: it
    /// refuses the options which that does not have, and changes the filters of
    /// `image ls` as one before 5.0 does.
    pub fn work_remotely(&self) {
        fs::write(self.state.join("remote"), "").expect("a mark");
    }

    /// Gives it images and containers, which it lists, inspects and removes as
    /// a real engine does: none that a container uses.
    ///
    /// # Arguments
    ///
    /// * `images` - The images, a row for each: `name|label|age|id|size|layers|tags`.
    ///   `name` is `<none>` for one without a name, `label` is `yes` for one
    ///   with apvm's label; for the user's images without a name that have it
    ///   too it is `copy` (committed from a container of apvm's), `built` (on
    ///   an image of apvm's) or `pulled` (by its digest). `age` is in seconds, `layers` and `tags` are separated by
    ///   commas. One with two names has two rows with the same id
    /// * `containers` - The containers: `id|name|label|state|age|image`, with
    ///   the age in the engine's words and the image's id
    pub fn store(&self, images: &[&str], containers: &[&str]) {
        let write = |file: &str, rows: &[&str]| {
            let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
            fs::write(self.state.join(file), rows).expect("its store");
        };
        write("images", images);
        write("containers", containers);
        write("volumes", &[]);
        for (call, script) in STORE {
            self.answer(call, script);
        }
    }

    /// Makes it an engine that builds: the steps of a build run on this machine,
    /// in a folder that stands for `/work`. It has no image at first, and makes
    /// what is asked for without a download.
    pub fn builds(&self) {
        fs::write(self.state.join("mounts"), PODMAN_MOUNTS).expect("its mounts");
        for (call, script) in BUILDS {
            self.answer(call, script);
        }
    }

    /// The process of each container that an engine of [`Self::builds`]
    /// started so far: as long as it is there, so is the container.
    pub fn containers_processes(&self) -> Vec<String> {
        let pid = |n| fs::read_to_string(self.of_call(n, "pid")).ok();
        let pids = (1..=self.calls().len()).filter_map(pid);
        pids.map(|pid| pid.trim().to_string()).collect()
    }

    /// Adds a volume with apvm's label to a store, which lost its container
    /// long ago.
    pub fn lose_volume(&self, name: &str) {
        fs::write(self.state.join("volumes"), format!("{name} 5\n")).expect("its store");
    }

    /// Makes a store keep its volumes: as an engine whose disk has a fault.
    pub fn refuse_volumes(&self) {
        let script = r#"case $2 in
            ls) cat "$state/volumes" ;;
            rm) shift 2
                for name; do
                    echo "Error response from daemon: remove $name: device or resource busy" >&2
                done
                exit 1 ;;
        esac"#;
        self.answer("volume", script);
    }

    /// Whether the store has a volume left.
    pub fn has_volume(&self) -> bool {
        let rows = fs::read_to_string(self.state.join("volumes")).expect("its store");
        !rows.is_empty()
    }

    /// The names of the images of [`Self::store`] that are left; the id of one
    /// without a name.
    pub fn images(&self) -> Vec<String> {
        let rows = fs::read_to_string(self.state.join("images")).expect("its store");
        let name = |row: &str| {
            let cells: Vec<&str> = row.split('|').collect();
            let name = if cells[0] == "<none>" { 3 } else { 0 };
            cells[name].to_string()
        };
        rows.lines().map(name).collect()
    }

    /// The names of the containers of [`Self::store`] that are left.
    pub fn containers(&self) -> Vec<String> {
        let rows = fs::read_to_string(self.state.join("containers")).expect("its store");
        let name = |row: &str| row.split('|').nth(1).unwrap_or_default().to_string();
        rows.lines().map(name).collect()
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

/// The answers of an engine that builds: [`FakeEngine::builds`]. Its images are
/// those that were committed. In a container that becomes an image nothing
/// happens.
const BUILDS: [(&str, &str); 6] = [
    (
        "image-ls",
        r#"only_label dev.apvm.image "$@" || exit 0
        case "$*" in *dangling*|*until=*) exit 0 ;; esac
        cat "$state/images" 2>/dev/null || :"#,
    ),
    ("image-inspect", "exit 1"),
    ("pull", ":"),
    (
        "commit",
        r#"for name; do :; done; echo "$name" >>"$state/images""#,
    ),
    (
        "run",
        r#"echo $$ >"$CALL/pid"
        case "$*" in *keeper*) hold ready ;; *) hold up ;; esac"#,
    ),
    (
        "exec",
        r##"for last; do :; done
        case "$*" in
            *" apvm-image-"*)
                if [ "$2" = -i ]; then cat >/dev/null; elif [ "$last" != env ]; then echo php; echo 'apvm: 4 bytes' >&2; else echo PATH=/bin; fi
                echo 'apvm: done' >&2
                exit 0 ;;
            *mountinfo*) cat "$state/mounts"; printf 'apvm: done'; exit 113 ;;
        esac
        work=$state/work
        here() { printf '%s' "$1" | sed "s#/work#$work#g"; }
        until [ "$1" = sh ]; do
            if [ "$1" = -e ]; then export "$(here "$2")"; shift; fi
            shift
        done
        left=$#
        while [ "$left" -gt 0 ]; do
            set -- "$@" "$(here "$1")"
            shift
            left=$((left - 1))
        done
        cd /
        case "$*" in *" sh find "*)
            code=0
            "$@" >"$CALL/found" || code=$?
            found=$(tr '\000' '\n' <"$CALL/found" | sed "s#$work#/work#")
            printf '%s' "$found" | tr '\n' '\000'
            exit "$code" ;;
        esac
        exec "$@""##,
    ),
];

/// The answers of an engine with a store: [`FakeEngine::store`]. Files, as the
/// Node.js tests use them too (`__tests__/container-lab.ts`).
const STORE: [(&str, &str); 7] = [
    ("image-ls", store_answer!("image-ls")),
    ("image-inspect", store_answer!("image-inspect")),
    ("image-history", store_answer!("image-history")),
    ("image-rm", store_answer!("image-rm")),
    ("ps", store_answer!("ps")),
    ("volume", store_answer!("volume")),
    ("rm", store_answer!("rm")),
];

/// Waits until a file is there.
async fn appears(file: &Path) {
    while !file.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

//! The fake engine (`tests/support/fake-engine`, a shell script that tells
//! what it can do) for tests of this crate and, with the `test-support`
//! feature, of others.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::image::recipe;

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

    /// Gives it images and containers, which it lists, inspects and removes as
    /// a real engine does: none that a container uses.
    ///
    /// # Arguments
    ///
    /// * `images` - The images, a row for each: `name|label|age|id|size|layers|tags`.
    ///   `name` is `<none>` for one without a name, `label` is `yes` for one
    ///   with apvm's label, `age` is in seconds, `layers` and `tags` are
    ///   separated by commas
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

    /// Adds a volume of apvm's to a store that lost its container long ago.
    pub fn lose_volume(&self, name: &str) {
        fs::write(self.state.join("volumes"), format!("{name} 5\n")).expect("its store");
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

/// The answers of an engine with a store: [`FakeEngine::store`].
const STORE: [(&str, &str); 6] = [
    (
        "image-ls",
        r#"nameless='' least=0
        for arg; do case $arg in
            dangling=true) nameless=yes ;;
            until=*) least=${arg#until=}; least=${least%s} ;;
        esac; done
        while IFS='|' read -r name label age id _; do
            [ "$label" = yes ] && [ "$age" -ge "$least" ] || continue
            case $nameless$name in
                'yes<none>') echo "$id" ;;
                yes*) ;;
                '<none>') echo '<none>:<none>' ;;
                *) echo "$name" ;;
            esac
        done <"$state/images""#,
    ),
    (
        "image-inspect",
        r#"while IFS='|' read -r name _ _ id size layers tags; do
            [ "$5" = "$name" ] || [ "$5" = "$id" ] || continue
            case $4 in
                *RepoTags*) echo "$tags" | tr , '\n' ;;
                *)
                    printf 'id %s\nsize %s\ncreated "2026-12-27T10:20:30.5Z"\n' "$id" "$size"
                    echo "$layers" | tr , '\n' | sed 's/^/layer /' ;;
            esac
            exit 0
        done <"$state/images"
        fail "No such image: $5" 1"#,
    ),
    (
        "image-rm",
        r#"found=''
        while IFS='|' read -r name _ _ id _; do
            [ "$3" = "$name" ] || [ "$3" = "$id" ] || continue
            found=$id
        done <"$state/images"
        [ -n "$found" ] || fail "No such image: $3" 1
        ! grep -q "|$found\$" "$state/containers" || fail "conflict: a container uses $3" 1
        grep -v "|$found|" "$state/images" >"$state/left" || :
        mv "$state/left" "$state/images""#,
    ),
    (
        "ps",
        r#"image='' format=''
        for arg; do case $arg in
            ancestor=*) image=${arg#ancestor=} ;;
            label=dev.apvm.none) exit 0 ;;
            '{{'*) format=$arg ;;
        esac; done
        while IFS='|' read -r id name label status age of; do
            case $image$format in
                '{{.ID}} {{.State}} {{.RunningFor}}') [ "$label" != yes ] || echo "$id $status $age" ;;
                '{{.ID}} {{.State}} {{.Names}}') [ "$label" != yes ] || echo "$id $status $name" ;;
                "$of") echo "$id" ;;
            esac
        done <"$state/containers""#,
    ),
    (
        "volume",
        r#"case $2 in
            ls) cat "$state/volumes" ;;
            rm) : >"$state/volumes" ;;
        esac"#,
    ),
    (
        "rm",
        r#"shift 3
        for id; do
            grep -v "^$id|" "$state/containers" >"$state/left" || :
            mv "$state/left" "$state/containers"
        done"#,
    ),
];

/// Waits until a file is there.
async fn appears(file: &Path) {
    while !file.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

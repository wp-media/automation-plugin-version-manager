//! A fake Docker or Podman with images of apvm's, for the commands that ask
//! an engine.

use apvm_container::Php;
use apvm_container::test_support::{FakeEngine, recipe_hash};

use super::Sandbox;

/// An age, in seconds, at which an image is not young any more.
const OLD: u32 = 3_600;

/// Put a fake engine first on the `PATH` of [`Sandbox::engine_path`] (and of
/// the scenes of `cli_json`), with nothing in it.
pub fn engine(sandbox: &Sandbox, name: &str) -> FakeEngine {
    let tools = sandbox.scratch().join("bin");
    std::fs::create_dir_all(&tools).expect("tools directory");
    let fake = FakeEngine::install(&tools, name);
    fake.store(&[], &[]);
    fake
}

/// [`engine`] for a `PATH` with nothing but `<SCRATCH>/bin`, where no other engine
/// is: with the programs that its script needs.
pub fn the_only_engine(sandbox: &Sandbox, name: &str) -> FakeEngine {
    let fake = engine(sandbox, name);
    for tool in ["env", "mkdir", "mv"] {
        let folders = ["/usr/bin", "/bin"].map(std::path::Path::new);
        let program = folders.iter().map(|folder| folder.join(tool));
        let program = program.into_iter().find(|program| program.exists());
        let link = sandbox.scratch().join("bin").join(tool);
        std::os::unix::fs::symlink(program.expect("a tool"), link).expect("a link");
    }
    fake
}

/// The volume of [`engine_with_images`], named as Docker does.
pub const VOLUME: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9";

/// [`engine`] with this apvm's base and PHP 7.4, the same of another version,
/// a download, two containers and a volume that were left over, and images and a
/// container of the user's.
pub fn engine_with_images(sandbox: &Sandbox, name: &str) -> FakeEngine {
    let fake = engine(sandbox, name);
    fake.store(&images(), &[LEFT[0], LEFT[1], USERS]);
    fake.lose_volume(VOLUME);
    fake
}

/// [`engine_with_images`], with a build running in this apvm's PHP 7.4.
pub fn engine_at_work(sandbox: &Sandbox, name: &str) -> FakeEngine {
    let fake = engine(sandbox, name);
    let running = "0c0c0c0c0c0c|apvm-build-7-abcdef01|yes|running|8 seconds ago|sha256:c2";
    fake.store(&images(), &[LEFT[0], LEFT[1], USERS, running]);
    fake
}

/// [`engine`] with this apvm's base and PHP 7.4, to which the user gave a tag of
/// their own, and a container of the user's that was made of a copy of one of
/// apvm's, so it has apvm's label.
pub fn engine_with_users_copies(sandbox: &Sandbox, name: &str) -> FakeEngine {
    let fake = engine(sandbox, name);
    let mut rows = images();
    rows.retain(|row| row.contains(&recipe_hash()));
    let copy = format!("debug:1|copy|{OLD}|sha256:c3|206000000|x,y,z,m|debug:1");
    rows.push("me/tools:1|yes|3600|sha256:c2|205000000|x,y,z|me/tools:1");
    rows.push(&copy);
    let theirs = "0e0e0e0e0e0e|my-debugging|yes|exited|2 days ago|sha256:c3";
    fake.store(&rows, &[theirs]);
    fake
}

/// Makes a fake Podman work with another machine: with the connection `build`.
/// The environment has to name it, as the sandbox gives Podman an address.
pub fn make_remote(podman: &FakeEngine) {
    podman.work_remotely();
    let own = "echo 'apvm-remote true unix:///run/user/1000/podman/podman.sock'";
    podman.answer("info", own);
    let address = "ssh://qa:pw@build.example.test:22/run/user/1000/podman/podman.sock";
    let connection = format!("echo 'apvm-connection false {address} build'");
    podman.answer("system-connection", &connection);
}

/// Two containers that are left over.
const LEFT: [&str; 2] = [
    "0a0a0a0a0a0a|apvm-build-1-01234567|yes|exited|2 minutes ago|sha256:0f",
    "0b0b0b0b0b0b|apvm-image-2-89abcdef|yes|created|3 hours ago|sha256:0f",
];

/// A container of the user's.
const USERS: &str = "0d0d0d0d0d0d|web|no|running|2 days ago|sha256:d0";

/// The images of [`engine_with_images`], as rows of [`FakeEngine::store`].
fn images() -> Vec<&'static str> {
    let ours = recipe_hash();
    let image = |tag: String, id: &str, bytes: u32, layers: &str| {
        let name = format!("localhost/apvm-build:{tag}");
        format!("{name}|yes|{OLD}|sha256:{id}|{bytes}|{layers}|{name}")
    };
    let download = format!("docker.io/library/php@{}", Php::V7_4.digest());
    let rows = [
        image("0123456789ab-base".into(), "b1", 165_000_000, "p,q"),
        image("0123456789ab-php8.4".into(), "b2", 219_000_000, "p,q,r"),
        image(format!("{ours}-base"), "c1", 168_000_000, "x,y"),
        image(format!("{ours}-php7.4"), "c2", 205_000_000, "x,y,z"),
        format!("{download}|no|30|sha256:e1|96000000|e|"),
        "nginx:1|no|99999|sha256:d0|70000000|n|nginx:1".to_string(),
    ];
    // A handful of short texts for the whole run
    rows.into_iter().map(|row| &*row.leak()).collect()
}

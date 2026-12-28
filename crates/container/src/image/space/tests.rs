//! The room on the engine's disk, with a fake engine.

use apvm_process::test_support::{must_end, runtime};
use tempfile::TempDir;

use super::*;
use crate::test_support::FakeEngine;

/// Docker's address on this machine.
const LOCAL: Option<&str> = Some("unix:///var/run/docker.sock");

/// What the image of a test costs.
const COST: Cost = Cost {
    engine: Kind::Docker,
    download: 1,
    peak: 2,
    kept: 1,
};

/// A fake engine in a folder of its own.
fn setup(kind: Kind) -> (TempDir, FakeEngine, Engine) {
    let folder = tempfile::tempdir().expect("a temporary directory");
    let fake = FakeEngine::install(folder.path(), kind.name());
    let engine = Engine::new(folder.path().join(kind.name()), kind, Vec::new());
    (folder, fake, engine)
}

/// Where the images of an engine are that answers `info` with a script, on a
/// machine named `box`.
fn folder_of(kind: Kind, address: Option<&'static str>, info: &str) -> Option<String> {
    let (_folder, fake, engine) = setup(kind);
    fake.answer("info", info);
    let found = runtime().block_on(images_folder(&engine, address, "box"));
    found.map(|folder| folder.to_string_lossy().into_owned())
}

#[test]
fn the_folder_of_an_engine_on_this_machine_is_known() {
    must_end(|| {
        for (kind, address, info, folder) in [
            // As they answer in the lab
            (
                Kind::Docker,
                LOCAL,
                "box\\n/var/lib/docker\\nextfs true ",
                Some("/var/lib/docker"),
            ),
            (
                Kind::Podman,
                None,
                "false\\nbox\\n/home/qa/storage",
                Some("/home/qa/storage"),
            ),
            // Another machine: Docker Desktop, a socket that is forwarded
            (
                Kind::Docker,
                LOCAL,
                "docker-desktop\\n/var/lib/docker\\n",
                None,
            ),
            (
                Kind::Docker,
                Some("ssh://example.test"),
                "box\\n/var/lib/docker\\n",
                None,
            ),
            (
                Kind::Docker,
                Some("tcp://127.0.0.1:1"),
                "box\\n/var/lib/docker\\n",
                None,
            ),
            (Kind::Docker, None, "box\\n/var/lib/docker\\n", None),
            (Kind::Podman, None, "true\\nbox\\n/home/qa/storage", None),
            (Kind::Podman, None, "false\\nmac\\n/home/qa/storage", None),
            // Half an answer, or none
            (Kind::Docker, LOCAL, "box", None),
            (Kind::Docker, LOCAL, "box\\n\\n\\n", None),
            (Kind::Podman, None, "false", None),
            (Kind::Podman, None, "", None),
        ] {
            let found = folder_of(kind, address, &format!("printf '{info}\\n'"));
            assert_eq!(found.as_deref(), folder, "{info}");
        }
        for (kind, address) in [(Kind::Docker, LOCAL), (Kind::Podman, None)] {
            assert_eq!(folder_of(kind, address, "exit 1"), None);
        }
    });
}

#[test]
fn the_folder_is_containerds_where_that_keeps_the_images() {
    must_end(|| {
        let store = "printf 'box\\n/data/docker\\nio.containerd.snapshotter.v1 \\n'";
        let ask = |address: &str| {
            let info = format!("case $3 in *Address*) echo {address} ;; *) {store} ;; esac");
            folder_of(Kind::Docker, LOCAL, &info)
        };
        // Docker's own containerd has its files in Docker's folder
        let own = ask("/run/user/501/docker/containerd/containerd.sock");
        assert_eq!(own.as_deref(), Some("/data/docker"));
        let systems = containerds_folder(Path::new(CONTAINERDS_SETTINGS));
        let systems = systems.filter(|folder| folder.is_absolute());
        let systems = systems.map(|folder| folder.to_string_lossy().into_owned());
        assert_eq!(ask("/run/containerd/containerd.sock"), systems);
        assert_ne!(systems.as_deref(), Some("/data/docker"));
        // One that does not know the question
        let info = format!("case $3 in *Address*) exit 1 ;; *) {store} ;; esac");
        assert_eq!(folder_of(Kind::Docker, LOCAL, &info), None);
    });
}

#[test]
fn containerd_may_have_another_folder() {
    let folder = tempfile::tempdir().expect("a temporary directory");
    let file = folder.path().join("config.toml");
    let default = Some(PathBuf::from("/var/lib/containerd"));
    assert_eq!(containerds_folder(&file), default);
    for (settings, root) in [
        ("", default.clone()),
        ("#root = \"/data\"\nversion = 2\n", default.clone()),
        ("version = 3\nroot = '/data/c'\n", Some("/data/c".into())),
        ("  root=\"/data/c\" # \"big\"\n", Some("/data/c".into())),
        ("[plugins.x]\nroot = \"/no\"\n", default),
        // Not to be understood
        ("root = \n", None),
    ] {
        std::fs::write(&file, settings).expect("settings");
        assert_eq!(containerds_folder(&file), root, "{settings}");
    }
    // There, but not to be read
    assert_eq!(containerds_folder(folder.path()), None);
}

#[test]
fn an_image_needs_its_peak_and_a_reserve() {
    let folder = Path::new("/var/lib/docker");
    let needed = 2 + 1024 * 1024 * 1024;
    for free in [needed, needed + 1, u64::MAX] {
        assert_eq!(enough(Kind::Docker, COST, free, folder), Ok(()));
    }
    for free in [0, needed - 1] {
        let before = Some(Space {
            free,
            needed,
            reserve: 1024 * 1024 * 1024,
            path: Shown::line("/var/lib/docker"),
        });
        let error = Error::DiskFull {
            engine: Kind::Docker,
            before,
        };
        assert_eq!(enough(Kind::Docker, COST, free, folder), Err(error));
    }
}

#[test]
fn free_space_is_that_of_the_folder() {
    let folder = tempfile::tempdir().expect("a temporary directory");
    assert!(free_in(folder.path()).is_some_and(|free| free > 0));
    assert_eq!(free_in(&folder.path().join("missing")), None);
    // A file system without any
    assert_eq!(free_in(Path::new("/proc")), Some(0));
}

/// Checks the room for an image in an engine of this machine.
fn check_with(folder: &Path, cost: Cost) -> Result<()> {
    let (_folder, fake, engine) = setup(Kind::Podman);
    let host = host_name().expect("a name");
    let info = format!("printf 'false\\n{host}\\n{}\\n'", folder.display());
    fake.answer("info", &info);
    runtime().block_on(check(&engine, cost))
}

#[test]
fn a_full_disk_is_found_and_an_unknown_one_is_no_reason() {
    must_end(|| {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let huge = Cost {
            peak: u64::MAX / 2,
            ..COST
        };
        let error = check_with(folder.path(), huge).expect_err("too little");
        assert_eq!(error.reason(), "diskFull");
        assert!(
            error
                .to_string()
                .contains(&*folder.path().to_string_lossy())
        );
        assert_eq!(check_with(&folder.path().join("missing"), huge), Ok(()));
        // No answer
        let (_folder, _fake, engine) = setup(Kind::Podman);
        assert_eq!(runtime().block_on(check(&engine, huge)), Ok(()));
    });
}

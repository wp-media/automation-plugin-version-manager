//! Samples of `container`, all with a fake engine.

use crate::common::engine::{engine, engine_at_work, engine_with_images, engine_with_users_copies};
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs("container", &[sample(with_images, &[])]),
    runs(
        "container status",
        &[
            sample(with_images, &[]),
            Sample {
                case: "podman",
                ..sample(podman, &[])
            },
            Sample {
                case: "no-engine",
                ..sample(no_engine, &[])
            },
            Sample {
                case: "not-running",
                ..sample(not_running, &[])
            },
        ],
    ),
    runs(
        "container clean",
        &[
            sample(with_images, &[]),
            Sample {
                case: "dry-run",
                ..sample(at_work, &["--dry-run"])
            },
            Sample {
                case: "shared",
                ..sample(with_users_copies, &[])
            },
            Sample {
                case: "nothing",
                ..sample(empty, &[])
            },
            Sample {
                case: "no-engine",
                exit: 1,
                ..sample(no_engine, &[])
            },
        ],
    ),
];

/// A Docker with images of apvm's and leftovers.
fn with_images() -> Option<Scene> {
    let scene = Scene::bare()?;
    engine_with_images(scene.sandbox(), "docker");
    Some(scene)
}

/// The same, with a build that runs.
fn at_work() -> Option<Scene> {
    let scene = Scene::bare()?;
    engine_at_work(scene.sandbox(), "docker");
    Some(scene)
}

/// A Podman without anything of apvm's, beside a Docker that fails.
fn podman() -> Option<Scene> {
    let scene = Scene::bare()?;
    engine(scene.sandbox(), "podman");
    Some(scene)
}

/// A Docker with images of apvm's that the user gave a tag of their own.
fn with_users_copies() -> Option<Scene> {
    let scene = Scene::bare()?;
    engine_with_users_copies(scene.sandbox(), "docker");
    Some(scene)
}

/// A Docker without anything of apvm's.
fn empty() -> Option<Scene> {
    let scene = Scene::bare()?;
    engine(scene.sandbox(), "docker");
    Some(scene)
}

/// Neither engine is installed.
fn no_engine() -> Option<Scene> {
    let scene = Scene::bare()?;
    scene.without_system_tools();
    Some(scene)
}

/// Docker is installed and says why it does not work.
fn not_running() -> Option<Scene> {
    let scene = Scene::bare()?;
    let fake = engine(scene.sandbox(), "docker");
    fake.answer(
        "ps",
        "echo 'Cannot connect to the Docker daemon' >&2; exit 1",
    );
    Some(scene)
}

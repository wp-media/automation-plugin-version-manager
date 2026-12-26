//! Samples of `server`.

use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// A site whose server is reachable.
fn reachable() -> Option<Scene> {
    Scene::site("")
}

/// The same, and an ssh_config `refused`, with which every connection is.
fn unreachable() -> Option<Scene> {
    let scene = reachable()?;
    if let Scene::Lab(lab) = &scene {
        lab.ssh_config("refused", "#fake-ssh: fail refused\n");
    }
    Some(scene)
}

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "server defaults",
        &[
            sample(Scene::inventory, &["--user", "deploy", "--port", "2222"]),
            Sample {
                case: "no-change",
                ..sample(Scene::inventory, &[])
            },
        ],
    ),
    runs(
        "server add",
        &[
            // A relative path, for a notice.
            sample(
                reachable,
                &[
                    "new",
                    "--host",
                    "lab.test",
                    "--name",
                    "New",
                    "--known-hosts",
                    "hosts",
                ],
            ),
            Sample {
                case: "no-test",
                ..sample(
                    Scene::inventory,
                    &["new", "--host", "new.example.test", "--no-test"],
                )
            },
            // Nobody to ask whether to save it anyway.
            Sample {
                case: "failed",
                exit: 1,
                ..sample(
                    unreachable,
                    &["new", "--host", "lab.test", "--ssh-config", "<LAB>/refused"],
                )
            },
        ],
    ),
    runs(
        "server edit",
        &[
            sample(
                Scene::inventory,
                &["qa", "--port", "2222", "--unset", "user"],
            ),
            Sample {
                case: "unchanged",
                ..sample(Scene::inventory, &["qa", "--user", "deploy"])
            },
        ],
    ),
    runs("server list", &[sample(Scene::inventory, &[])]),
    runs("server show", &[sample(Scene::inventory, &["qa"])]),
    runs(
        "server remove",
        &[sample(Scene::inventory, &["qa", "--cascade", "-y"])],
    ),
    runs("server test", &[sample(reachable, &["lab"])]),
];

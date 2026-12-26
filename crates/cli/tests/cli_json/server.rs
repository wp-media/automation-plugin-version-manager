//! Samples of `server`.

use crate::proof::{Row, pending, runs, sample};
use crate::scene::Scene;

/// A site whose server is reachable.
fn reachable() -> Option<Scene> {
    Scene::site("")
}

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "server defaults",
        &[sample(
            Scene::inventory,
            &["--user", "deploy", "--port", "2222"],
        )],
    ),
    pending(
        "server add",
        &["new", "--host", "new.example.test", "--no-test"],
    ),
    pending("server edit", &["qa", "--port", "2222"]),
    runs("server list", &[sample(Scene::inventory, &[])]),
    runs("server show", &[sample(Scene::inventory, &["qa"])]),
    pending("server remove", &["qa", "-y"]),
    runs("server test", &[sample(reachable, &["lab"])]),
];

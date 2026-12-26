//! Samples of `site`.

use crate::proof::{Row, pending, runs, sample};
use crate::scene::Scene;

/// A site that is ready, with one plugin.
fn ready() -> Option<Scene> {
    Scene::site("akismet active\n")
}

/// The commands of this file.
pub const ROWS: &[Row] = &[
    pending(
        "site add",
        &["new", "--server", "qa", "--path", "/srv/new", "--no-test"],
    ),
    pending("site edit", &["shop", "--timeout", "90"]),
    runs("site list", &[sample(Scene::inventory, &[])]),
    runs("site show", &[sample(Scene::inventory, &["shop"])]),
    pending("site remove", &["shop", "-y"]),
    runs("site test", &[sample(ready, &["lab"])]),
    pending("site unlock", &["shop", "-y"]),
];

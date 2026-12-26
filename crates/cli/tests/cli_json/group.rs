//! Samples of `group`.

use crate::proof::{Row, pending, runs, sample};
use crate::scene::Scene;

/// The commands of this file.
pub const ROWS: &[Row] = &[
    pending("group add", &["new", "shop"]),
    pending("group edit", &["all", "--notes", "both"]),
    runs("group list", &[sample(Scene::inventory, &[])]),
    runs("group show", &[sample(Scene::inventory, &["all"])]),
    pending("group remove", &["all", "-y"]),
];

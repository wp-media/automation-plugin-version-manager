//! Samples of `list` and `info`.

use crate::proof::{Row, pending, runs, sample};
use crate::scene::Scene;

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs("list", &[sample(Scene::bare, &[])]),
    pending("info", &["imagify"]),
];

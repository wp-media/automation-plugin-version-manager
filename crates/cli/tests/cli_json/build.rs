//! Samples of `build`.

use crate::proof::{Row, pending};

/// The commands of this file.
pub const ROWS: &[Row] = &[pending("build", &["imagify", "develop"])];

//! Samples of `cache`.

use crate::proof::{Row, pending};

/// The commands of this file.
pub const ROWS: &[Row] = &[
    pending("cache info", &[]),
    pending("cache clean", &[]),
    pending("cache gc", &[]),
    pending("cache verify", &[]),
    pending("cache repair", &[]),
    pending("cache clear", &["-y"]),
];

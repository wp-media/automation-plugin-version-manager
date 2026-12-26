//! Samples of `config`.

use crate::proof::{Row, pending};

/// The commands of this file.
pub const ROWS: &[Row] = &[
    pending("config", &[]),
    pending("config get", &["cache"]),
    pending("config set", &["cache", "false"]),
    pending("config unset", &["cache"]),
    pending("config path", &[]),
];

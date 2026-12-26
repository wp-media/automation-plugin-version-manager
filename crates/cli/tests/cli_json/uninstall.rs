//! Samples of `uninstall`.

use crate::proof::{Row, pending};

/// The commands of this file.
pub const ROWS: &[Row] = &[pending("uninstall", &["-y"])];

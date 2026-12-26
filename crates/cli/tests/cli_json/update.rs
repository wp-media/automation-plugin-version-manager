//! The document of `update`: shown by unit tests, as the command asks GitHub
//! and replaces the binary it runs from.

use crate::proof::{Proof, Row};

/// The commands of this file.
pub const ROWS: &[Row] = &[Row {
    command: "update",
    proof: Proof::Exempt {
        test: "src/commands/update/json.rs::an_update_is_told_whole",
        why: "it asks GitHub; its other ends are shown by the tests next to that one",
    },
}];

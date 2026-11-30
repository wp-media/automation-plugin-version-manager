//! `apvm wp`: plugins on the inventory's sites (plan §5.3).
//!
//! - [`args`]: the argument groups the commands share (targets, `-j`,
//!   slugs).
//! - [`render`]: live progress on stderr (the run log is written beside
//!   it).
//! - [`list`]: `apvm wp list`, read-only.
//!
//! Every command is a thin front end over `apvm_sites` (plan §8.1): this
//! module parses arguments, renders, and picks the default locations
//! (`~/.apvm/inventory.json`, `~/.apvm/ssh-mux`, `~/.apvm/logs/sites`).

pub mod args;
pub mod list;
pub mod render;

use std::path::Path;

use clap::{Args, Subcommand};

use super::inventory::Failure;
pub use list::Context;

/// Arguments for `apvm wp`.
#[derive(Args, Debug)]
pub struct WpArgs {
    /// The command
    #[command(subcommand)]
    action: WpAction,
}

/// The `apvm wp` commands.
#[derive(Subcommand, Debug)]
enum WpAction {
    /// List the plugins of the selected sites, variants annotated
    /// (read-only)
    List(list::ListArgs),
}

impl WpArgs {
    /// Run the command on the real terminal.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and plugin hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///   (`~/.apvm/ssh-mux`)
    ///
    /// # Errors
    ///
    /// The command's [`Failure`].
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        match &self.action {
            WpAction::List(args) => args.execute(context, control_dir).await,
        }
    }
}

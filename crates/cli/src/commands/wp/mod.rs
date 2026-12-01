//! `apvm wp`: plugins on the inventory's sites (plan §5.3).
//!
//! - [`args`]: the argument groups the commands share (targets, `-j`,
//!   slugs).
//! - [`render`]: live progress on stderr (the run log is written beside
//!   it).
//! - [`list`]: `apvm wp list`, read-only.
//! - [`status`]: `apvm wp status`, `is-installed`, `is-active`, read-only
//!   assertions (exit 0 met, 1 not met, 2 refused, 3 undetermined).
//! - [`activate`], [`deactivate`]: `apvm wp activate | deactivate`.
//! - [`ownership`]: `apvm wp ownership [--fix]`, and how ownership reports
//!   read everywhere.
//! - [`lifecycle`]: what the commands that change sites share: plan,
//!   confirmation, apply, plan and result renderers, `--json`.
//!
//! Every command is a thin front end over `apvm_sites` (plan §8.1): this
//! module parses arguments, renders, and picks the default locations
//! (`~/.apvm/inventory.json`, `~/.apvm/ssh-mux`, `~/.apvm/logs/sites`).

pub mod activate;
pub mod args;
pub mod deactivate;
pub mod lifecycle;
pub mod list;
pub mod ownership;
pub mod render;
pub mod status;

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
    /// Show or assert whether plugins are installed or active, which
    /// version and variant, and with --ownership whether their files'
    /// owner, group and group bits match (exit 0 met, 1 not met, 2
    /// refused, 3 cannot tell)
    Status(status::StatusArgs),
    /// Whether plugins are installed (exit 0 yes, 1 no, 2 refused, 3 cannot
    /// tell)
    IsInstalled(status::IsInstalledArgs),
    /// Whether plugins are active (exit 0 yes, 1 no, 2 refused, 3 cannot
    /// tell)
    IsActive(status::IsActiveArgs),
    /// Activate plugins, each verified, then check that WordPress boots (an
    /// active sibling is switched off first unless --keep-siblings)
    Activate(activate::ActivateArgs),
    /// Deactivate plugins, each verified (--no-load for one that breaks
    /// WordPress)
    Deactivate(deactivate::DeactivateArgs),
    /// Check plugin files' owner, group and group bits (--fix repairs as
    /// the site's identity, never as root)
    Ownership(ownership::OwnershipArgs),
}

impl WpArgs {
    /// Whether the command prints nothing at all (`is-installed` or
    /// `is-active` with `--quiet`), so not even the update notice.
    pub fn is_quiet(&self) -> bool {
        match &self.action {
            WpAction::IsInstalled(args) => args.is_quiet(),
            WpAction::IsActive(args) => args.is_quiet(),
            WpAction::List(_)
            | WpAction::Status(_)
            | WpAction::Activate(_)
            | WpAction::Deactivate(_)
            | WpAction::Ownership(_) => false,
        }
    }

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
            WpAction::Status(args) => args.execute(context, control_dir).await,
            WpAction::IsInstalled(args) => args.execute(context, control_dir).await,
            WpAction::IsActive(args) => args.execute(context, control_dir).await,
            WpAction::Activate(args) => args.execute(context, control_dir).await,
            WpAction::Deactivate(args) => args.execute(context, control_dir).await,
            WpAction::Ownership(args) => args.execute(context, control_dir).await,
        }
    }
}

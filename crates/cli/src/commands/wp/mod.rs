//! `apvm wp`: plugins on the inventory's sites (plan §5.3).
//!
//! - [`args`]: the argument groups the commands share (targets, `-j`,
//!   slugs).
//! - [`render`]: live progress on stderr (the run log is written beside
//!   it).
//! - [`list`]: `apvm wp list`, read-only.
//! - [`status`]: `apvm wp status`, `is-installed`, `is-active`, read-only
//!   assertions (exit 0 met, 1 not met, 2 refused, 3 undetermined).
//! - [`install`]: `apvm wp install`, plugin zips and apvm builds.
//! - [`activate`], [`deactivate`]: `apvm wp activate | deactivate`.
//! - [`uninstall`], [`reset`], [`delete`]: `apvm wp uninstall | reset |
//!   delete`, two-phase removals.
//! - [`ownership`]: `apvm wp ownership [--fix]`, and how ownership reports
//!   read everywhere.
//! - [`lifecycle`]: what the commands that change sites share: plan,
//!   confirmation, apply, plan and result renderers, `--json`.
//! - [`run`]: `apvm wp run`, one WP-CLI command passed through (one
//!   site: raw output and WP-CLI's exit status).
//!
//! Every command is a thin front end over `apvm_sites` (plan §8.1): this
//! module parses arguments, renders, and picks the default locations
//! (`~/.apvm/inventory.json`, `~/.apvm/ssh-mux`, `~/.apvm/logs/sites`).

pub mod activate;
pub mod args;
pub mod deactivate;
pub mod delete;
pub mod install;
pub mod lifecycle;
pub mod list;
pub mod ownership;
pub mod render;
pub mod reset;
pub mod run;
pub mod status;
pub mod uninstall;

use std::path::Path;

use apvm_core::projects::ProjectRegistry;
use clap::{Args, Subcommand};

use super::inventory::Failure;
use super::license::Typed;
pub use install::build::{BuildContext, CacheDir, Connect, Containers};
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
    /// Install plugin zips and apvm builds (PLUGIN GIT_REF, built once the
    /// plan is confirmed (or needs no confirmation) and some site acts; never
    /// with --dry-run), each uploaded, verified and owned like the plugins
    /// directory (--activate to activate them; asks before replacing,
    /// reinstalling or switching)
    ///
    /// A build made here is stopped after 1 h in all (--build-timeout), or
    /// 30 min in one step (--build-step-timeout), and so is opening the
    /// `--repo` clone before it. Waiting for an identical build counts: at
    /// most a quarter of --build-timeout, or --build-step-timeout if shorter
    /// (15 min by default).
    Install(install::InstallArgs),
    /// Activate plugins, each verified, then check that WordPress boots (an
    /// active sibling is switched off first unless --keep-siblings)
    Activate(activate::ActivateArgs),
    /// Deactivate plugins, each verified (--no-load for one that breaks
    /// WordPress)
    Deactivate(deactivate::DeactivateArgs),
    /// Remove plugins' data and files: deactivate, then uninstall (asks
    /// first)
    Uninstall(uninstall::UninstallArgs),
    /// Remove plugins' data and translations, keeping their files:
    /// deactivate, then uninstall --skip-delete (--activate to turn them
    /// back on; asks first)
    Reset(reset::ResetArgs),
    /// Remove plugins' files, keeping their data: deactivate, then delete
    /// (asks first)
    Delete(delete::DeleteArgs),
    /// Check plugin files' owner, group and group bits (--fix repairs as
    /// the site's identity, never as root)
    Ownership(ownership::OwnershipArgs),
    /// Run one WP-CLI command on the selected sites, its arguments after
    /// `--` taken verbatim (one site: raw output and WP-CLI's exit status,
    /// 255 when apvm could not run it; commands that may write ask first)
    Run(run::WpRunArgs),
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
            | WpAction::Install(_)
            | WpAction::Activate(_)
            | WpAction::Deactivate(_)
            | WpAction::Uninstall(_)
            | WpAction::Reset(_)
            | WpAction::Delete(_)
            | WpAction::Ownership(_)
            | WpAction::Run(_) => false,
        }
    }

    /// Whether the command installs an apvm build, so it needs an apvm
    /// instance (`wp install <PLUGIN> <GIT_REF>`).
    pub fn builds(&self) -> bool {
        matches!(&self.action, WpAction::Install(args) if args.builds())
    }

    /// What was typed to `wp install`, the only command here that has the
    /// option `--license` ([`install::InstallArgs::typed`]); nothing for the others.
    ///
    /// # Arguments
    ///
    /// * `registry` - The plugins apvm knows
    pub fn typed(&self, registry: &ProjectRegistry) -> Vec<Typed> {
        match &self.action {
            WpAction::Install(args) => args.typed(registry),
            _ => Vec::new(),
        }
    }

    /// `failure`, which stopped the command before it started, as the
    /// command reports it (plan §5.5): a status query refused (exit 2, as 1
    /// means "not met"), `run` as [`run::WpRunArgs::not_started`], the
    /// others as is (exit 1).
    ///
    /// # Arguments
    ///
    /// * `failure` - Why the command did not start
    pub fn not_started(&self, failure: Failure) -> Failure {
        match &self.action {
            WpAction::Status(_) | WpAction::IsInstalled(_) | WpAction::IsActive(_) => {
                failure.refused()
            }
            WpAction::Run(args) => args.not_started(failure),
            WpAction::List(_)
            | WpAction::Install(_)
            | WpAction::Activate(_)
            | WpAction::Deactivate(_)
            | WpAction::Uninstall(_)
            | WpAction::Reset(_)
            | WpAction::Delete(_)
            | WpAction::Ownership(_) => failure,
        }
    }

    /// Run the command on the real terminal.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and plugin hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///   (`~/.apvm/ssh-mux`)
    /// * `build` - The apvm instance and `--verbose` when [`Self::builds`]
    ///
    /// # Errors
    ///
    /// The command's [`Failure`].
    pub async fn execute(
        &self,
        context: &Context<'_>,
        control_dir: &Path,
        build: Option<BuildContext>,
    ) -> Result<(), Failure> {
        match &self.action {
            WpAction::List(args) => args.execute(context, control_dir).await,
            WpAction::Status(args) => args.execute(context, control_dir).await,
            WpAction::IsInstalled(args) => args.execute(context, control_dir).await,
            WpAction::IsActive(args) => args.execute(context, control_dir).await,
            // Boxed, so that the others do not carry the size of a build
            WpAction::Install(args) => Box::pin(args.execute(context, control_dir, build)).await,
            WpAction::Activate(args) => args.execute(context, control_dir).await,
            WpAction::Deactivate(args) => args.execute(context, control_dir).await,
            WpAction::Uninstall(args) => args.execute(context, control_dir).await,
            WpAction::Reset(args) => args.execute(context, control_dir).await,
            WpAction::Delete(args) => args.execute(context, control_dir).await,
            WpAction::Ownership(args) => args.execute(context, control_dir).await,
            WpAction::Run(args) => args.execute(context, control_dir).await,
        }
    }
}

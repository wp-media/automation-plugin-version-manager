//! `apvm wp ownership`: check, and with `--fix` repair, the owner, group
//! and group bits of installed plugins' files (plan §5.3, §6.8, P7.4).
//!
//! ```text
//! apvm wp ownership TARGETS PLUGINS [--fix] RUN
//! ```
//!
//! Every file must be the plugins directory's owner and group, with the
//! group bits it grants. Without `--fix`, or on a site whose `ownership`
//! policy is `check`, apvm only reports; with `--fix` (policy `mirror`),
//! it repairs as the identity WP-CLI runs as: `chgrp` when only the group
//! differs, `chmod g+…` for missing bits, each re-checked. apvm never
//! runs anything as root: a foreign owner is `ownership_unfixable`, with
//! the entries, one gated command an administrator can review and run as
//! root, and the precaution it needs ([`render`]). On a site whose policy
//! is `off` the item is `skipped` (`not checked: …`), with no connection
//! at apply and no lock. Each other run holds the site lock. The flow (plan,
//! apply, report, `--json`) is [`super::lifecycle`]'s; nothing asks for a
//! confirmation.

pub mod render;

use std::path::Path;

use apvm_sites::ops::model::{OperationRequest, PlanOptions};
use clap::Args;

use super::args::{PluginArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, PLUGIN_FLAGS};
use super::list::Context;
use crate::commands::inventory::Failure;

/// `-y`'s help here: accepted like every RUN command's, but nothing asks.
const YES_HELP: &str = "Accepted for scripts shared with other commands; this command never asks \
    for a confirmation";

/// Arguments for `apvm wp ownership`. `-y` comes with the shared
/// [`RunArgs`], but this command never asks, so its help says so.
#[derive(Args, Debug)]
#[command(mut_arg("yes", |arg| arg.help(YES_HELP)))]
pub struct OwnershipArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins
    #[command(flatten)]
    plugins: PluginArgs,
    /// Repair as the site's identity (chgrp, chmod g+…), never as root; a
    /// foreign owner gets the commands an administrator can run
    #[arg(long)]
    fix: bool,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

impl OwnershipArgs {
    /// Run `apvm wp ownership` on the real terminal.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    ///
    /// # Errors
    ///
    /// The command's [`Failure`] (exit 1).
    pub async fn execute(&self, context: &Context<'_>, control_dir: &Path) -> Result<(), Failure> {
        lifecycle::execute_or_refuse(self.job(), self.run.json, context, control_dir).await
    }

    /// The job these arguments make.
    ///
    /// # Errors
    ///
    /// A refused slug, named as typed.
    fn job(&self) -> Result<Job<'static>, Failure> {
        Ok(Job {
            request: OperationRequest::Ownership {
                plugins: self.plugins.selection()?,
                fix: self.fix,
            },
            options: PlanOptions::default(),
            targets: self.targets.targets(),
            run: self.run,
            flags: PLUGIN_FLAGS,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use apvm_sites::Targets;
    use clap::Parser;

    use super::*;
    use crate::commands::wp::lifecycle::fixtures::slugs;

    /// `apvm wp ownership` alone.
    #[derive(Parser, Debug)]
    struct Cli {
        /// The command.
        #[command(flatten)]
        args: OwnershipArgs,
    }

    /// Parse `args` (after `ownership`).
    fn parse(args: &[&str]) -> Result<OwnershipArgs, clap::Error> {
        let argv = std::iter::once("ownership").chain(args.iter().copied());
        Cli::try_parse_from(argv).map(|cli| cli.args)
    }

    #[test]
    fn defaults_only_check() {
        let job = parse(&["-g", "qa", "akismet"]).unwrap().job().unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Ownership {
                plugins: slugs(&["akismet"]),
                fix: false,
            }
        );
        assert_eq!(job.targets, Targets::new().with_groups(["qa"]));
        assert!(!job.run.dry_run && !job.run.yes && !job.run.json);
        assert_eq!(job.run.lock_wait, Duration::from_secs(60));
        assert_eq!(job.options, PlanOptions::default());
        assert_eq!(job.flags, PLUGIN_FLAGS);
    }

    #[test]
    fn fix_and_the_run_flags_reach_the_job() {
        let args = [
            "--all-sites",
            "--project",
            "backwpup",
            "--fix",
            "--dry-run",
            "-y",
            "--json",
            "--lock-wait",
            "5",
        ];
        let job = parse(&args).unwrap().job().unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Ownership {
                plugins: apvm_sites::ops::model::PluginSelection::Project("backwpup".into()),
                fix: true,
            }
        );
        assert_eq!(job.targets, Targets::new().with_all_sites(true));
        assert!(job.run.dry_run && job.run.yes && job.run.json);
        assert_eq!(job.run.lock_wait, Duration::from_secs(5));
    }

    #[test]
    fn targets_and_plugins_are_required_and_other_verbs_flags_refused() {
        let error = parse(&["akismet"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let error = parse(&["-s", "shop"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        for flag in [
            "--network",
            "--keep-siblings",
            "--no-load",
            "--allow-file-mods",
        ] {
            let error = parse(&["-s", "shop", "akismet", flag]).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{flag}"
            );
        }
    }

    #[test]
    fn help_says_nothing_asks_and_names_ownership_in_status() {
        use clap::CommandFactory;
        let help = Cli::command().render_help().to_string();
        assert!(help.contains(YES_HELP), "{help}");
        assert!(!help.contains("Skip the confirmation"), "{help}");
        // The shared flag keeps its help on the verbs that ask.
        let activate = crate::Cli::command()
            .find_subcommand_mut("wp")
            .and_then(|wp| wp.find_subcommand_mut("activate"))
            .map(|activate| activate.render_help().to_string())
            .unwrap_or_default();
        assert!(activate.contains("Skip the confirmation"), "{activate}");
        let wp = crate::Cli::command()
            .find_subcommand_mut("wp")
            .map(|wp| wp.render_help().to_string())
            .unwrap_or_default();
        assert!(wp.contains("with --ownership"), "{wp}");
    }

    #[test]
    fn a_refused_slug_is_named_at_its_flag() {
        let failure = parse(&["-s", "shop", "My Plugin"])
            .unwrap()
            .job()
            .unwrap_err();
        assert_eq!((failure.exit_code(), failure.code()), (1, "invalid_input"));
        assert!(
            failure.to_string().contains("<SLUG>: 'My Plugin' "),
            "{failure}"
        );
    }
}

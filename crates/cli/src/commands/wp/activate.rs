//! `apvm wp activate`: activate plugins, each in its own WP-CLI process,
//! verified, then a boot check (plan §5.3, §6.3, §6.9, P7.2).
//!
//! ```text
//! apvm wp activate TARGETS PLUGINS [--network] [--keep-siblings] [--no-health-check] RUN
//! ```
//!
//! An active sibling of the same family (BackWPup free next to pro) is
//! switched off first unless `--keep-siblings` (a switch asks for
//! confirmation); siblings named together need `--keep-siblings`
//! (`variant_conflict`). Activations follow `Requires Plugins` order. After
//! each activation WordPress must boot with the plugin loaded (`wp option
//! get siteurl`); a failed boot check is `health_check_failed` and the
//! result says how to recover (`wp deactivate --no-load`). `--network`
//! needs a multisite (`invalid_input` on a single site); a network-only
//! plugin is network-activated without it (plan §6.11). The flow (plan,
//! confirmation, apply, report, `--json`) is [`super::lifecycle`]'s.

use std::path::Path;

use apvm_sites::ops::model::{Activation, OperationRequest, PlanOptions};
use clap::Args;

use super::args::{PluginArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, PLUGIN_FLAGS};
use super::list::Context;
use crate::commands::inventory::Failure;

/// Arguments for `apvm wp activate`.
#[derive(Args, Debug)]
pub struct ActivateArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins
    #[command(flatten)]
    plugins: PluginArgs,
    /// Network-activate (multisite only)
    #[arg(long)]
    network: bool,
    /// Keep an active sibling (BackWPup free next to pro) active instead of
    /// switching it off, and allow activating siblings together
    #[arg(long)]
    keep_siblings: bool,
    /// Skip the check that WordPress still boots after each activation
    #[arg(long)]
    no_health_check: bool,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

impl ActivateArgs {
    /// Run `apvm wp activate` on the real terminal.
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
            request: OperationRequest::Activate {
                plugins: self.plugins.selection()?,
                activation: Activation {
                    network: self.network,
                    keep_siblings: self.keep_siblings,
                },
                health_check: !self.no_health_check,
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
    use apvm_sites::ops::model::PluginSelection;
    use clap::Parser;

    use super::*;
    use crate::commands::wp::lifecycle::fixtures::slugs;

    /// `apvm wp activate` alone.
    #[derive(Parser, Debug)]
    struct Cli {
        /// The command.
        #[command(flatten)]
        args: ActivateArgs,
    }

    /// Parse `args` (after `activate`).
    fn parse(args: &[&str]) -> Result<ActivateArgs, clap::Error> {
        let argv = std::iter::once("activate").chain(args.iter().copied());
        Cli::try_parse_from(argv).map(|cli| cli.args)
    }

    #[test]
    fn defaults_activate_with_a_boot_check_and_switch_siblings() {
        let job = parse(&["-s", "shop", "backwpup-pro"])
            .unwrap()
            .job()
            .unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Activate {
                plugins: slugs(&["backwpup-pro"]),
                activation: Activation::default(),
                health_check: true,
            }
        );
        assert_eq!(job.targets, Targets::new().with_sites(["shop"]));
        assert_eq!(job.options, PlanOptions::default());
        assert!(!job.run.dry_run && !job.run.yes && !job.run.json);
        assert_eq!(job.run.lock_wait, Duration::from_secs(60));
        assert_eq!(job.flags, PLUGIN_FLAGS);
    }

    #[test]
    fn every_flag_reaches_the_request_and_the_run() {
        let args = [
            "-g",
            "qa",
            "--project",
            "backwpup",
            "--network",
            "--keep-siblings",
            "--no-health-check",
            "--dry-run",
            "-y",
            "--json",
            "-j",
            "2",
            "--lock-wait",
            "5",
        ];
        let job = parse(&args).unwrap().job().unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Activate {
                plugins: PluginSelection::Project("backwpup".into()),
                activation: Activation {
                    network: true,
                    keep_siblings: true,
                },
                health_check: false,
            }
        );
        assert_eq!(job.targets, Targets::new().with_groups(["qa"]));
        assert!(job.run.dry_run && job.run.yes && job.run.json);
        assert_eq!(job.run.jobs.get(), 2);
        assert_eq!(job.run.lock_wait, Duration::from_secs(5));
    }

    #[test]
    fn targets_and_one_plugin_form_are_required() {
        use clap::error::ErrorKind;
        let cases: [(&[&str], ErrorKind); 4] = [
            (&["akismet"], ErrorKind::MissingRequiredArgument),
            (&["-s", "shop"], ErrorKind::MissingRequiredArgument),
            (
                &["-s", "shop", "akismet", "--all"],
                ErrorKind::ArgumentConflict,
            ),
            (
                &["-s", "shop", "akismet", "--no-load"],
                ErrorKind::UnknownArgument,
            ),
        ];
        for (args, kind) in cases {
            let error = parse(args).unwrap_err();
            assert_eq!(error.kind(), kind, "{args:?}");
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn a_refused_slug_is_named_as_typed() {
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

//! `apvm wp deactivate`: deactivate plugins, each in its own WP-CLI
//! process, verified (plan §5.3, §6.3, P7.2).
//!
//! ```text
//! apvm wp deactivate TARGETS PLUGINS [--no-load] RUN
//! ```
//!
//! `--network` is derived from what each site shows (a network-active
//! plugin is deactivated network-wide; its activations on other sites of
//! the network are left alone: only removals clear them, plan §6.11). A
//! plugin that is not installed is skipped; siblings are
//! never touched. `--no-load` recovers a site a plugin breaks (plan
//! §6.14): WP-CLI runs with `--skip-plugins=<name>`, so the plugin is not
//! loaded and its deactivation hook does not run; every plugin that
//! shares that WP-CLI name is skipped too (the plan warns). The flow is
//! [`super::lifecycle`]'s.

use std::path::Path;

use apvm_sites::ops::model::{OperationRequest, PlanOptions};
use clap::Args;

use super::args::{PluginArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, PLUGIN_FLAGS};
use super::list::Context;
use crate::commands::inventory::Failure;

/// Arguments for `apvm wp deactivate`.
#[derive(Args, Debug)]
pub struct DeactivateArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins
    #[command(flatten)]
    plugins: PluginArgs,
    /// Deactivate without loading the plugin, for one that breaks
    /// WordPress (its deactivation hook does not run)
    #[arg(long)]
    no_load: bool,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

impl DeactivateArgs {
    /// Run `apvm wp deactivate` on the real terminal.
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
            request: OperationRequest::Deactivate {
                plugins: self.plugins.selection()?,
                no_load: self.no_load,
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

    /// `apvm wp deactivate` alone.
    #[derive(Parser, Debug)]
    struct Cli {
        /// The command.
        #[command(flatten)]
        args: DeactivateArgs,
    }

    /// Parse `args` (after `deactivate`).
    fn parse(args: &[&str]) -> Result<DeactivateArgs, clap::Error> {
        let argv = std::iter::once("deactivate").chain(args.iter().copied());
        Cli::try_parse_from(argv).map(|cli| cli.args)
    }

    #[test]
    fn defaults_load_the_plugin_to_deactivate_it() {
        let job = parse(&["--server", "eu", "akismet", "hello"])
            .unwrap()
            .job()
            .unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Deactivate {
                plugins: slugs(&["akismet", "hello"]),
                no_load: false,
            }
        );
        assert_eq!(job.targets, Targets::new().with_servers(["eu"]));
        assert_eq!(job.run.lock_wait, Duration::from_secs(60));
        assert_eq!(job.flags, PLUGIN_FLAGS);
    }

    #[test]
    fn every_flag_reaches_the_request_and_the_run() {
        let args = [
            "--all-sites",
            "--all",
            "--exclude",
            "akismet",
            "--no-load",
            "--dry-run",
            "--json",
            "--lock-wait",
            "0",
        ];
        let job = parse(&args).unwrap().job().unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Deactivate {
                plugins: PluginSelection::All {
                    exclude: match slugs(&["akismet"]) {
                        PluginSelection::Slugs(slugs) => slugs,
                        other => panic!("{other:?}"),
                    },
                },
                no_load: true,
            }
        );
        assert_eq!(job.targets, Targets::new().with_all_sites(true));
        assert!(job.run.dry_run && job.run.json && !job.run.yes);
        assert_eq!(job.run.lock_wait, Duration::ZERO);
    }

    #[test]
    fn activation_flags_are_not_deactivation_flags() {
        // `--network` is derived from the site, never asked for.
        for flag in ["--network", "--keep-siblings", "--no-health-check"] {
            let error = parse(&["-s", "shop", "akismet", flag]).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{flag}"
            );
        }
    }

    #[test]
    fn a_refused_exclusion_is_named_at_its_flag() {
        let failure = parse(&["-s", "shop", "--all", "--exclude", "a b"])
            .unwrap()
            .job()
            .unwrap_err();
        assert_eq!((failure.exit_code(), failure.code()), (1, "invalid_input"));
        assert!(
            failure.to_string().contains("--exclude: 'a b' "),
            "{failure}"
        );
    }
}

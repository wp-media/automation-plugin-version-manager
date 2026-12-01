//! `apvm wp uninstall`: remove plugins' data and files, in two phases
//! (plan §5.3, §6.3, §6.5, §6.8, §6.9, P7.3).
//!
//! ```text
//! apvm wp uninstall TARGETS PLUGINS [--allow-file-mods] RUN
//! ```
//!
//! Pass 1 deactivates every active target (each in its own WP-CLI process,
//! verified); pass 2 checks (and repairs, without root) the plugin
//! folder's owner and group, then runs `wp plugin uninstall`, so the
//! plugin's uninstall routine runs in a process that did not load it
//! (WP-CLI's own `--deactivate` loads it first, and a guard like
//! BackWPup's then skips the cleanup). A sibling sharing data (BackWPup
//! free next to pro) is never touched: the plan notes whether the shared
//! data stays (sibling active) or goes (inactive). A plugin that is not
//! installed is skipped; a site that sets `DISALLOW_FILE_MODS` is blocked
//! unless `--allow-file-mods`. Always asks first (`-y` without a
//! terminal). The flow is [`super::lifecycle`]'s.

use std::path::Path;

use apvm_sites::ops::model::OperationRequest;
use clap::Args;

use super::args::{FileModArgs, PluginArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, PLUGIN_FLAGS};
use super::list::Context;
use crate::commands::inventory::Failure;

/// Arguments for `apvm wp uninstall`.
#[derive(Args, Debug)]
pub struct UninstallArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins
    #[command(flatten)]
    plugins: PluginArgs,
    /// `--allow-file-mods`
    #[command(flatten)]
    file_mods: FileModArgs,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

impl UninstallArgs {
    /// Run `apvm wp uninstall` on the real terminal.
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
            request: OperationRequest::Uninstall {
                plugins: self.plugins.selection()?,
            },
            options: self.file_mods.options(),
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
    use apvm_sites::ops::model::{PlanOptions, PluginSelection};
    use clap::Parser;

    use super::*;
    use crate::commands::wp::lifecycle::fixtures::slugs;

    /// `apvm wp uninstall` alone.
    #[derive(Parser, Debug)]
    struct Cli {
        /// The command.
        #[command(flatten)]
        args: UninstallArgs,
    }

    /// Parse `args` (after `uninstall`).
    fn parse(args: &[&str]) -> Result<UninstallArgs, clap::Error> {
        let argv = std::iter::once("uninstall").chain(args.iter().copied());
        Cli::try_parse_from(argv).map(|cli| cli.args)
    }

    #[test]
    fn defaults_respect_disallow_file_mods() {
        let job = parse(&["-s", "shop", "backwpup", "backwpup-pro"])
            .unwrap()
            .job()
            .unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Uninstall {
                plugins: slugs(&["backwpup", "backwpup-pro"]),
            }
        );
        assert_eq!(job.options, PlanOptions::default());
        assert_eq!(job.targets, Targets::new().with_sites(["shop"]));
        assert!(!job.run.dry_run && !job.run.yes && !job.run.json);
        assert_eq!(job.run.lock_wait, Duration::from_secs(60));
        assert_eq!(job.flags, PLUGIN_FLAGS);
    }

    #[test]
    fn every_flag_reaches_the_request_options_and_run() {
        let args = [
            "-g",
            "qa",
            "--project",
            "backwpup",
            "--allow-file-mods",
            "--dry-run",
            "-y",
            "--json",
            "-j",
            "3",
            "--lock-wait",
            "7",
        ];
        let job = parse(&args).unwrap().job().unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Uninstall {
                plugins: PluginSelection::Project("backwpup".into()),
            }
        );
        assert!(job.options.allow_file_mods);
        assert_eq!(job.targets, Targets::new().with_groups(["qa"]));
        assert!(job.run.dry_run && job.run.yes && job.run.json);
        assert_eq!(job.run.jobs.get(), 3);
        assert_eq!(job.run.lock_wait, Duration::from_secs(7));
    }

    #[test]
    fn other_verbs_flags_are_refused() {
        use clap::error::ErrorKind;
        for flag in ["--activate", "--keep-siblings", "--no-load", "--network"] {
            let error = parse(&["-s", "shop", "akismet", flag]).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::UnknownArgument, "{flag}");
            assert_eq!(error.exit_code(), 2, "{flag}");
        }
        let error = parse(&["-s", "shop"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn a_refused_slug_is_named_as_typed() {
        let failure = parse(&["-s", "shop", "../x"]).unwrap().job().unwrap_err();
        assert_eq!((failure.exit_code(), failure.code()), (1, "invalid_input"));
        assert!(failure.to_string().contains("<SLUG>: '../x' "), "{failure}");
    }
}

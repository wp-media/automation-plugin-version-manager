//! `apvm wp reset`: remove plugins' data, keeping their files, in two
//! phases; optionally activate them again (plan §5.3, §6.3, §6.5, §6.9,
//! P7.3).
//!
//! ```text
//! apvm wp reset TARGETS PLUGINS [--activate [--keep-siblings]] [--allow-file-mods] RUN
//! ```
//!
//! Pass 1 deactivates every active target (verified); pass 2 runs `wp
//! plugin uninstall --skip-delete` (the uninstall routine, in a process
//! that did not load the plugin). WP-CLI deletes the plugin's translation
//! files there too (`languages/plugins/<slug>-*`, plan rev 15), so `reset`
//! changes files: blocked on a site that sets `DISALLOW_FILE_MODS` unless
//! `--allow-file-mods`, and its confirmation says the translations go.
//! The plan notes whether data shared with a sibling stays (sibling
//! active) or goes. `--activate` activates each reset plugin afterwards
//! (with a boot check): an active one is restored; an inactive one next to
//! an active sibling switches the sibling off right before (asks first)
//! unless `--keep-siblings`; resetting both siblings with `--activate`
//! when either was inactive needs `--keep-siblings` (`variant_conflict`).
//! A plugin that is not installed is blocked (nothing to reset). Always
//! asks first (`-y` without a terminal). The flow is
//! [`super::lifecycle`]'s.

use std::path::Path;

use apvm_sites::ops::model::OperationRequest;
use clap::Args;

use super::args::{FileModArgs, PluginArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, PLUGIN_FLAGS};
use super::list::Context;
use crate::commands::inventory::Failure;

/// Arguments for `apvm wp reset`.
#[derive(Args, Debug)]
pub struct ResetArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// The plugins
    #[command(flatten)]
    plugins: PluginArgs,
    /// Activate each plugin again afterwards (then check that WordPress
    /// boots)
    #[arg(long)]
    activate: bool,
    /// With --activate: keep an active sibling (BackWPup free next to pro)
    /// active instead of switching it off, and allow activating siblings
    /// together
    #[arg(long, requires = "activate")]
    keep_siblings: bool,
    /// `--allow-file-mods`
    #[command(flatten)]
    file_mods: FileModArgs,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

impl ResetArgs {
    /// Run `apvm wp reset` on the real terminal.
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
            request: OperationRequest::Reset {
                plugins: self.plugins.selection()?,
                reactivate: self.activate,
                keep_siblings: self.keep_siblings,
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

    /// `apvm wp reset` alone.
    #[derive(Parser, Debug)]
    struct Cli {
        /// The command.
        #[command(flatten)]
        args: ResetArgs,
    }

    /// Parse `args` (after `reset`).
    fn parse(args: &[&str]) -> Result<ResetArgs, clap::Error> {
        let argv = std::iter::once("reset").chain(args.iter().copied());
        Cli::try_parse_from(argv).map(|cli| cli.args)
    }

    #[test]
    fn defaults_reset_without_activating() {
        let job = parse(&["-s", "shop", "backwpup-pro"])
            .unwrap()
            .job()
            .unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Reset {
                plugins: slugs(&["backwpup-pro"]),
                reactivate: false,
                keep_siblings: false,
            }
        );
        assert_eq!(job.options, PlanOptions::default());
        assert_eq!(job.targets, Targets::new().with_sites(["shop"]));
        assert_eq!(job.run.lock_wait, Duration::from_secs(60));
        assert_eq!(job.flags, PLUGIN_FLAGS);
    }

    #[test]
    fn activate_alone_switches_and_with_keep_siblings_keeps() {
        for (flags, keep) in [
            (&["--activate"][..], false),
            (&["--activate", "--keep-siblings"], true),
        ] {
            let args: Vec<&str> = ["-s", "shop", "backwpup"]
                .into_iter()
                .chain(flags.iter().copied())
                .collect();
            let job = parse(&args).unwrap().job().unwrap();
            assert_eq!(
                job.request,
                OperationRequest::Reset {
                    plugins: slugs(&["backwpup"]),
                    reactivate: true,
                    keep_siblings: keep,
                },
                "{flags:?}"
            );
        }
    }

    #[test]
    fn every_flag_reaches_the_request_options_and_run() {
        let args = [
            "--all-sites",
            "--project",
            "backwpup",
            "--activate",
            "--allow-file-mods",
            "--dry-run",
            "--json",
            "-y",
            "--lock-wait",
            "0",
        ];
        let job = parse(&args).unwrap().job().unwrap();
        assert_eq!(
            job.request,
            OperationRequest::Reset {
                plugins: PluginSelection::Project("backwpup".into()),
                reactivate: true,
                keep_siblings: false,
            }
        );
        assert!(job.options.allow_file_mods);
        assert_eq!(job.targets, Targets::new().with_all_sites(true));
        assert!(job.run.dry_run && job.run.json && job.run.yes);
        assert_eq!(job.run.lock_wait, Duration::ZERO);
    }

    #[test]
    fn keep_siblings_needs_activate_and_other_verbs_flags_are_refused() {
        use clap::error::ErrorKind;
        let error = parse(&["-s", "shop", "backwpup", "--keep-siblings"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
        assert_eq!(error.exit_code(), 2);
        assert!(error.to_string().contains("--activate"), "{error}");
        for flag in ["--network", "--no-load", "--no-health-check"] {
            let error = parse(&["-s", "shop", "akismet", flag]).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::UnknownArgument, "{flag}");
        }
    }

    #[test]
    fn a_refused_slug_is_named_as_typed() {
        let failure = parse(&["-s", "shop", "A B"]).unwrap().job().unwrap_err();
        assert_eq!((failure.exit_code(), failure.code()), (1, "invalid_input"));
        assert!(failure.to_string().contains("<SLUG>: 'A B' "), "{failure}");
    }
}

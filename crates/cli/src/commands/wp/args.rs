//! Argument groups shared by the `apvm wp` commands (plan §5.1).
//!
//! - [`TargetArgs`]: which sites (`-s/--site`, `-g/--group`, `--server`,
//!   `--all-sites`), at least one, repeatable, comma lists, a union.
//! - [`jobs_parser`]: `-j/--jobs`, 1 to [`MAX_JOBS`] (the runner's rule).
//! - [`PluginArgs`]: which plugins (`<SLUG>…`, `--project`, `--all
//!   [--exclude]`), exactly one form.
//! - [`RunArgs`]: what every command that changes sites shares
//!   (`--dry-run`, `-y`, `--json`, `-j`, `--lock-wait`).
//! - [`FileModArgs`]: `--allow-file-mods`, on the commands that change
//!   plugin files only.
//! - [`slugs`]: plugin slugs typed on the command line, checked by the
//!   library's rule and named as typed when refused.

use std::num::NonZeroUsize;
use std::time::Duration;

use apvm_sites::ops::lock::MAX_LOCK_WAIT_SECS;
use apvm_sites::ops::model::{PlanOptions, PluginSelection};
use apvm_sites::ops::runner::{self, MAX_JOBS};
use apvm_sites::wp::Slug;
use apvm_sites::{Error, Problem, Targets, printable_clipped};
use clap::Args;

use crate::commands::license::Typed;

/// Which sites a command works on (plan §5.1 TARGETS). clap refuses a
/// command without any of them (exit 2).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
#[group(id = "targets", required = true, multiple = true)]
pub struct TargetArgs {
    /// Sites by id (repeatable, or comma-separated)
    #[arg(short = 's', long = "site", value_name = "ID", value_delimiter = ',')]
    pub sites: Vec<String>,
    /// Every site of these groups (repeatable, or comma-separated)
    #[arg(short = 'g', long = "group", value_name = "ID", value_delimiter = ',')]
    pub groups: Vec<String>,
    /// Every site on these servers (repeatable, or comma-separated)
    #[arg(long = "server", value_name = "ID", value_delimiter = ',')]
    pub servers: Vec<String>,
    /// Every site in the inventory
    #[arg(long)]
    pub all_sites: bool,
}

impl TargetArgs {
    /// The selection the flags make (the library resolves it in inventory
    /// order, each site once).
    pub fn targets(&self) -> Targets {
        Targets::new()
            .with_sites(&self.sites)
            .with_groups(&self.groups)
            .with_servers(&self.servers)
            .with_all_sites(self.all_sites)
    }

    /// What was typed here, for [`license::stored`](crate::commands::license::stored),
    /// which refuses a key among it: ids are shown and logged, unknown ones
    /// too.
    pub fn typed(&self) -> Vec<Typed> {
        // Every field is named, so that a new one is not forgotten.
        let Self {
            sites,
            groups,
            servers,
            all_sites: _,
        } = self;
        let named = |name, ids: &[String]| -> Vec<Typed> {
            ids.iter().map(|id| (name, id.into())).collect()
        };
        [
            named("--site", sites),
            named("--group", groups),
            named("--server", servers),
        ]
        .concat()
    }
}

/// The default of `-j/--jobs` (plan §5.1: 4).
pub fn default_jobs() -> NonZeroUsize {
    NonZeroUsize::new(runner::DEFAULT_JOBS).unwrap_or(NonZeroUsize::MIN)
}

/// Read `-j`: a whole number from 1 to [`MAX_JOBS`] (the runner's rule,
/// [`runner::jobs`]).
///
/// # Arguments
///
/// * `text` - The value typed
///
/// # Errors
///
/// A message clap shows when it is not one (exit 2).
pub fn jobs_parser(text: &str) -> Result<NonZeroUsize, String> {
    text.parse::<usize>()
        .ok()
        .and_then(|jobs| runner::jobs(jobs).ok())
        .ok_or_else(|| format!("must be a whole number from 1 to {MAX_JOBS}"))
}

/// Which plugins on each site (plan §5.1 PLUGINS): exactly one of
/// `<SLUG>…`, `--project <NAME>` or `--all [--exclude <SLUG>…]`; clap
/// refuses none or several (exit 2).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
#[group(skip)]
pub struct PluginArgs {
    /// Plugins by WP-CLI slug (`akismet`, `backwpup-pro`, `hello`)
    #[arg(
        value_name = "SLUG",
        required_unless_present_any = ["project", "all", "exclude"],
        conflicts_with_all = ["project", "all"]
    )]
    pub slugs: Vec<String>,
    /// Every installed plugin of this apvm project (`backwpup`: `backwpup`
    /// and/or `backwpup-pro`)
    #[arg(long, value_name = "NAME", conflicts_with = "all")]
    pub project: Option<String>,
    /// Every regular plugin installed on each site (never must-use plugins
    /// or drop-ins)
    #[arg(long)]
    pub all: bool,
    /// With --all: leave these plugins out (repeatable, or comma-separated)
    // `requires = "all"`: alone, clap names `--all` as the missing argument
    // (exit 2) instead of `<SLUG>`, which `required_unless_present_any`
    // waives for it.
    #[arg(
        long,
        value_name = "SLUG",
        value_delimiter = ',',
        requires = "all",
        conflicts_with_all = ["slugs", "project"]
    )]
    pub exclude: Vec<String>,
}

impl PluginArgs {
    /// The library's selection.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] naming every refused slug as typed, at
    /// `<SLUG>` or `--exclude`. A project is checked by the library.
    pub fn selection(&self) -> Result<PluginSelection, Error> {
        if self.all {
            let exclude = slugs_at(&self.exclude, "--exclude")?;
            return Ok(PluginSelection::All { exclude });
        }
        if let Some(project) = &self.project {
            return Ok(PluginSelection::Project(project.clone()));
        }
        slugs(&self.slugs).map(PluginSelection::Slugs)
    }
}

/// What every command that changes sites shares (plan §5.1 RUN; the
/// confirmation rules are [`lifecycle::confirm`](super::lifecycle::confirm)).
/// `--allow-file-mods` is [`FileModArgs`], on the commands it applies to.
#[derive(Args, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunArgs {
    /// Print the plan; change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Skip the confirmation (required when stdin is not a terminal)
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Print the plan (with --dry-run) or the result as JSON
    #[arg(long)]
    pub json: bool,
    /// Sites processed at once (at most 4 per server)
    #[arg(short = 'j', long, value_name = "N", default_value_t = default_jobs(), value_parser = jobs_parser)]
    pub jobs: NonZeroUsize,
    /// Seconds to wait for a site another run is changing (its site lock)
    // "60" is the library's `DEFAULT_LOCK_WAIT` (a test pins it).
    #[arg(long, value_name = "SECS", default_value = "60", value_parser = lock_wait_parser)]
    pub lock_wait: Duration,
}

/// `--allow-file-mods` (plan §5.1 RUN, §6.7): only on the commands that
/// change plugin files (`uninstall`, `reset`, `delete`, `install`), so the
/// others refuse it (clap, exit 2).
#[derive(Args, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileModArgs {
    /// Change plugin files even on sites that set DISALLOW_FILE_MODS
    /// (otherwise blocked there: file_mods_disallowed)
    #[arg(long)]
    pub allow_file_mods: bool,
}

impl FileModArgs {
    /// The planner options the flag makes.
    pub fn options(self) -> PlanOptions {
        PlanOptions {
            allow_file_mods: self.allow_file_mods,
        }
    }
}

/// Read `--lock-wait`: whole seconds from 0 (one try) to
/// [`MAX_LOCK_WAIT_SECS`].
///
/// # Arguments
///
/// * `text` - The value typed
///
/// # Errors
///
/// A message clap shows when it is not one (exit 2).
pub fn lock_wait_parser(text: &str) -> Result<Duration, String> {
    text.parse::<u64>()
        .ok()
        .filter(|secs| *secs <= u64::from(MAX_LOCK_WAIT_SECS))
        .map(Duration::from_secs)
        .ok_or_else(|| format!("must be a whole number of seconds from 0 to {MAX_LOCK_WAIT_SECS}"))
}

/// `typed` as slugs, in order.
///
/// # Arguments
///
/// * `typed` - The slugs as typed (`<SLUG>…`)
///
/// # Errors
///
/// [`Error::InvalidInput`] naming every refused slug as typed (escaped),
/// located at `<SLUG>`.
pub fn slugs(typed: &[String]) -> Result<Vec<Slug>, Error> {
    slugs_at(typed, "<SLUG>")
}

/// `typed` as slugs, in order, refusals located at `location`.
///
/// # Arguments
///
/// * `typed` - The slugs as typed
/// * `location` - Where they were typed (`<SLUG>`, `--exclude`)
///
/// # Errors
///
/// [`Error::InvalidInput`] naming every refused slug as typed (cut and
/// escaped: [`printable_clipped`]).
fn slugs_at(typed: &[String], location: &str) -> Result<Vec<Slug>, Error> {
    let mut slugs = Vec::with_capacity(typed.len());
    let mut problems = Vec::new();
    for text in typed {
        match Slug::new(text) {
            Ok(slug) => slugs.push(slug),
            Err(error) => problems.extend(error.problems().iter().map(|problem| Problem {
                location: location.into(),
                message: format!("'{}' {}", printable_clipped(text), problem.message),
            })),
        }
    }
    if problems.is_empty() {
        Ok(slugs)
    } else {
        Err(Error::InvalidInput {
            subject: "plugin slug".into(),
            problems,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apvm_sites::Code;
    use apvm_sites::ops::lock::DEFAULT_LOCK_WAIT;
    use clap::Parser;

    /// A command with the target flags only.
    #[derive(Parser, Debug)]
    struct Cli {
        /// The targets.
        #[command(flatten)]
        targets: TargetArgs,
    }

    /// Parse `args` (after the program name).
    fn parse(args: &[&str]) -> Result<TargetArgs, clap::Error> {
        let argv = std::iter::once("apvm").chain(args.iter().copied());
        Cli::try_parse_from(argv).map(|cli| cli.targets)
    }

    #[test]
    fn targets_are_required_repeatable_and_comma_separated() {
        let error = parse(&[]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let args = parse(&["-s", "a,b", "--site", "c", "-g", "qa", "--server", "eu,us"]).unwrap();
        assert_eq!(args.sites, ["a", "b", "c"]);
        assert_eq!(args.groups, ["qa"]);
        assert_eq!(args.servers, ["eu", "us"]);
        assert!(!args.all_sites);
        assert_eq!(
            args.targets(),
            Targets::new()
                .with_sites(["a", "b", "c"])
                .with_groups(["qa"])
                .with_servers(["eu", "us"])
        );
        let all = parse(&["--all-sites"]).unwrap();
        assert_eq!(all.targets(), Targets::new().with_all_sites(true));
    }

    #[test]
    fn every_id_typed_is_searched_for_a_key() {
        let args = parse(&["-s", "a,b", "-g", "qa", "--server", "eu", "--all-sites"]).unwrap();
        assert_eq!(
            args.typed(),
            [
                ("--site", "a"),
                ("--site", "b"),
                ("--group", "qa"),
                ("--server", "eu")
            ]
            .map(|(name, id)| (name, id.into()))
        );
    }

    /// A command with the plugin flags only.
    #[derive(Parser, Debug)]
    struct PluginCli {
        /// The plugins.
        #[command(flatten)]
        plugins: PluginArgs,
    }

    #[test]
    fn exclude_without_all_names_all_as_missing() {
        let error = PluginCli::try_parse_from(["apvm", "--exclude", "y"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert_eq!(error.exit_code(), 2);
        let text = error.to_string();
        assert!(
            text.contains("the following required arguments were not provided:\n  --all\n"),
            "{text}"
        );
        assert!(text.contains("--all --exclude <SLUG>"), "{text}");
        let with_all = PluginCli::try_parse_from(["apvm", "--all", "--exclude", "y,z"]).unwrap();
        assert_eq!(
            with_all.plugins.selection().unwrap(),
            PluginSelection::All {
                exclude: vec![Slug::new("y").unwrap(), Slug::new("z").unwrap()]
            }
        );
        // With slugs or --project, --exclude conflicts instead.
        for args in [
            &["apvm", "x", "--exclude", "y"][..],
            &["apvm", "--project", "p", "--exclude", "y"],
        ] {
            let error = PluginCli::try_parse_from(args).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{args:?}"
            );
        }
    }

    /// A command with the run flags only.
    #[derive(Parser, Debug)]
    struct RunCli {
        /// The run options.
        #[command(flatten)]
        run: RunArgs,
    }

    #[test]
    fn run_flags_default_off_with_four_jobs() {
        let parse = |args: &[&str]| {
            let argv = std::iter::once("apvm").chain(args.iter().copied());
            RunCli::try_parse_from(argv).map(|cli| cli.run)
        };
        let none = parse(&[]).unwrap();
        assert_eq!(
            none,
            RunArgs {
                dry_run: false,
                yes: false,
                json: false,
                jobs: default_jobs(),
                lock_wait: DEFAULT_LOCK_WAIT,
            }
        );
        let all = parse(&["--dry-run", "-y", "--json", "-j", "2", "--lock-wait", "0"]).unwrap();
        assert!(all.dry_run && all.yes && all.json);
        assert_eq!(all.jobs.get(), 2);
        assert_eq!(all.lock_wait, Duration::ZERO);
        assert!(parse(&["--yes"]).unwrap().yes);
        assert!(parse(&["--jobs", "8"]).is_ok());
        let error = parse(&["-j", "0"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
        assert_eq!(error.exit_code(), 2);
    }

    /// A command with the file-mods flag only.
    #[derive(Parser, Debug)]
    struct FileModCli {
        /// The flag.
        #[command(flatten)]
        file_mods: FileModArgs,
    }

    #[test]
    fn allow_file_mods_is_off_by_default_and_reaches_the_plan_options() {
        let parse = |args: &[&str]| {
            let argv = std::iter::once("apvm").chain(args.iter().copied());
            FileModCli::try_parse_from(argv).map(|cli| cli.file_mods.options())
        };
        assert_eq!(parse(&[]).unwrap(), PlanOptions::default());
        assert_eq!(
            parse(&["--allow-file-mods"]).unwrap(),
            PlanOptions {
                allow_file_mods: true
            }
        );
        let error = parse(&["--allow-file-mods=yes"]).unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn lock_wait_is_whole_seconds_up_to_a_day() {
        assert_eq!(lock_wait_parser("0").unwrap(), Duration::ZERO);
        assert_eq!(lock_wait_parser("90").unwrap(), Duration::from_secs(90));
        assert_eq!(
            lock_wait_parser(&MAX_LOCK_WAIT_SECS.to_string()).unwrap(),
            Duration::from_secs(MAX_LOCK_WAIT_SECS.into())
        );
        let too_long = (u64::from(MAX_LOCK_WAIT_SECS) + 1).to_string();
        for bad in [
            "-1",
            "1.5",
            "x",
            "",
            " 5",
            &too_long,
            "18446744073709551616",
        ] {
            assert_eq!(
                lock_wait_parser(bad).unwrap_err(),
                "must be a whole number of seconds from 0 to 86400",
                "{bad}"
            );
        }
        // The default is the library's.
        assert_eq!(DEFAULT_LOCK_WAIT, Duration::from_secs(60));
    }

    #[test]
    fn jobs_are_one_to_the_runners_maximum() {
        assert_eq!(jobs_parser("1").unwrap().get(), 1);
        assert_eq!(jobs_parser(&MAX_JOBS.to_string()).unwrap().get(), MAX_JOBS);
        for bad in ["0", &(MAX_JOBS + 1).to_string(), "-1", "x", ""] {
            assert_eq!(
                jobs_parser(bad).unwrap_err(),
                format!("must be a whole number from 1 to {MAX_JOBS}"),
                "{bad}"
            );
        }
        assert_eq!(default_jobs().get(), runner::DEFAULT_JOBS);
    }

    #[test]
    fn slugs_are_checked_and_refusals_name_what_was_typed() {
        let typed = ["akismet".to_string(), "backwpup-pro".to_string()];
        let checked = slugs(&typed).unwrap();
        assert_eq!(checked[1].as_str(), "backwpup-pro");
        let typed = [
            "ok".to_string(),
            "My Plugin".to_string(),
            "a\u{7}".to_string(),
        ];
        let error = slugs(&typed).unwrap_err();
        assert_eq!(error.code(), Code::InvalidInput);
        let problems = error.problems();
        assert_eq!(problems.len(), 2);
        assert_eq!(problems[0].location, "<SLUG>");
        assert!(
            problems[0].message.starts_with("'My Plugin' "),
            "{problems:?}"
        );
        assert!(
            problems[1].message.starts_with(r"'a\u{7}' "),
            "{problems:?}"
        );
        // A huge refused slug is shown cut, `…` marking the cut.
        let typed = [format!("a!{}", "x".repeat(5_000))];
        let error = slugs(&typed).unwrap_err();
        let shown = format!("'a!{}…' ", "x".repeat(apvm_sites::MAX_PRINTED_CHARS - 2));
        let message = &error.problems()[0].message;
        assert!(message.starts_with(&shown), "{message}");
        assert!(message.len() < 300, "{message}");
    }
}

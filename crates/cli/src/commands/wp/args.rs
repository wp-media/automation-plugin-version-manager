//! Argument groups shared by the `apvm wp` commands (plan §5.1).
//!
//! - [`TargetArgs`]: which sites (`-s/--site`, `-g/--group`, `--server`,
//!   `--all-sites`), at least one, repeatable, comma lists, a union.
//! - [`jobs_parser`]: `-j/--jobs`, 1 to [`MAX_JOBS`] (the runner's rule).
//! - [`slugs`]: plugin slugs typed on the command line, checked by the
//!   library's rule and named as typed when refused.

use std::num::NonZeroUsize;

use apvm_sites::ops::runner::{self, MAX_JOBS};
use apvm_sites::wp::Slug;
use apvm_sites::{Error, Problem, Targets, printable};
use clap::Args;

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
    let mut slugs = Vec::with_capacity(typed.len());
    let mut problems = Vec::new();
    for text in typed {
        match Slug::new(text) {
            Ok(slug) => slugs.push(slug),
            Err(error) => problems.extend(error.problems().iter().map(|problem| Problem {
                location: "<SLUG>".into(),
                message: format!("'{}' {}", printable(text), problem.message),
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
    }
}

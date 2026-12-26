//! Agent skill management: `apvm skill <action>`.
//!
//! APVM ships an [agent skill](https://agentskills.io/specification)
//! (`apvm-cli`) that teaches coding agents the full CLI surface. The skill
//! files are **embedded in the binary at compile time** (see [`embedded`]),
//! so installing them is fully self-contained — no network access, and the
//! installed skill always matches the binary version exactly.
//!
//! `apvm skill install` writes the same files to every requested target
//! ([`SkillTarget`]; `--target all|claude|agents`, default `all`), and
//! `apvm skill uninstall` removes exactly those directories again (never
//! their parents or sibling skills):
//!
//! | Target | Project (default) | Global (`-g`/`--global`) |
//! |---|---|---|
//! | `claude` (Claude Code) | `./.claude/skills/apvm-cli/` | `~/.claude/skills/apvm-cli/` |
//! | `agents` (other agents) | `./.agents/skills/apvm-cli/` | `~/.agents/skills/apvm-cli/` |
//!
//! Every requested target is tried even when an earlier one fails; the
//! command then fails naming each failed target.
//!
//! Both outputs run the same [`install`] and [`uninstall`], which tell their
//! progress on stderr; the `--json` documents are [`json`]'s.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};

use apvm_core::error::{Error, Result};

use super::inventory::{Console, Failure};
use super::json::Reply;
use crate::status::{error, info, print_line, success, warn};

mod embedded;
mod fs_ops;
mod json;

use fs_ops::SKILL_NAME;

pub(crate) use fs_ops::{SkillDirStatus, SkillTarget, UninstallOutcome, skill_dir_status};

// ─────────────────────────────────────────────────────────────────────────────
// Constants
// ─────────────────────────────────────────────────────────────────────────────

/// Current version of this binary, set at compile time.
///
/// Source: <https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-crates>
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

// ─────────────────────────────────────────────────────────────────────────────
// CLI definition
// ─────────────────────────────────────────────────────────────────────────────

/// Arguments for the `skill` command.
#[derive(Args, Debug)]
pub struct SkillArgs {
    /// Skill action.
    #[command(subcommand)]
    pub action: SkillAction,
}

/// Skill subcommands.
#[derive(Subcommand, Debug)]
pub enum SkillAction {
    /// Install the apvm agent skill for the current project (or globally)
    Install {
        /// Install for all projects (~/.claude/skills, ~/.agents/skills)
        /// instead of the current directory (./.claude/skills,
        /// ./.agents/skills)
        #[arg(short = 'g', long = "global")]
        global: bool,
        /// Which agents to install the skill for
        #[arg(long, value_enum, default_value_t = SkillTargetArg::All)]
        target: SkillTargetArg,
    },
    /// Remove the apvm agent skill from the current project (or globally)
    Uninstall {
        /// Remove the all-projects installation (~/.claude/skills,
        /// ~/.agents/skills) instead of the current directory's
        /// (./.claude/skills, ./.agents/skills)
        #[arg(short = 'g', long = "global")]
        global: bool,
        /// Which agents to remove the skill for
        #[arg(long, value_enum, default_value_t = SkillTargetArg::All)]
        target: SkillTargetArg,
    },
}

/// The `--target` value of `apvm skill install|uninstall`: which
/// [`SkillTarget`]s the action applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SkillTargetArg {
    /// Every target: Claude Code and other agents (.agents)
    All,
    /// Claude Code only (.claude/skills)
    Claude,
    /// Other agents only (.agents/skills: Codex, OpenCode, Gemini CLI, GitHub Copilot)
    Agents,
}

impl SkillTargetArg {
    /// The targets this value selects, in [`SkillTarget::ALL`] order.
    pub const fn targets(self) -> &'static [SkillTarget] {
        match self {
            SkillTargetArg::All => &SkillTarget::ALL,
            SkillTargetArg::Claude => &[SkillTarget::Claude],
            SkillTargetArg::Agents => &[SkillTarget::Agents],
        }
    }
}

impl SkillArgs {
    /// The command's `--json` answer, see [`json::reply`].
    ///
    /// # Arguments
    ///
    /// * `verbose` - `--verbose`: list the embedded files on stderr
    /// * `console` - The run's console (`main`'s): notices for the document
    ///
    /// # Errors
    ///
    /// Those of [`json::reply`].
    pub fn reply(
        &self,
        verbose: bool,
        console: &mut Console<'_>,
    ) -> std::result::Result<Reply, Failure> {
        json::reply(&self.action, verbose, console)
    }

    /// Execute the skill command.
    ///
    /// # Arguments
    ///
    /// * `verbose` - Global `--verbose` flag: print the embedded files.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Skill`] when the home/current directory cannot be
    /// resolved, or when any requested target failed (after trying all).
    pub fn execute(&self, verbose: bool) -> Result<()> {
        match self.action {
            SkillAction::Install { global, target } => install(global, target.targets(), verbose)?
                .results
                .into_result(INSTALL),
            SkillAction::Uninstall { global, target } => {
                uninstall(global, target.targets())?.into_result(REMOVE)
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Per-target results
// ─────────────────────────────────────────────────────────────────────────────

/// What `apvm skill install` attempts, as its failure says it.
const INSTALL: &str = "install";

/// What `apvm skill uninstall` attempts, as its failure says it.
const REMOVE: &str = "remove";

/// What one action did to one target.
#[derive(Debug)]
struct TargetResult<T> {
    /// The target.
    target: SkillTarget,
    /// Its skill directory.
    dest: PathBuf,
    /// What the action returned.
    result: Result<T>,
}

/// What one action did to each target it was run for, in the order run.
#[derive(Debug)]
struct TargetResults<T>(Vec<TargetResult<T>>);

impl<T> TargetResults<T> {
    /// Run `action` for **every** `(target, dest)` pair — a failure never
    /// stops the remaining targets (D5) — and collect each result.
    fn run(
        dests: &[(SkillTarget, PathBuf)],
        mut action: impl FnMut(SkillTarget, &Path) -> Result<T>,
    ) -> Self {
        Self(
            dests
                .iter()
                .map(|(target, dest)| TargetResult {
                    target: *target,
                    dest: dest.clone(),
                    result: action(*target, dest),
                })
                .collect(),
        )
    }

    /// The targets whose action failed, in the order run.
    fn failed_targets(&self) -> Vec<SkillTarget> {
        self.0
            .iter()
            .filter(|done| done.result.is_err())
            .map(|done| done.target)
            .collect()
    }

    /// Whether the action succeeded for at least one target.
    fn any_succeeded(&self) -> bool {
        self.0.iter().any(|done| done.result.is_ok())
    }

    /// `Ok` when every target succeeded, else an [`Error::Skill`] naming
    /// each failed target (their own errors were already printed).
    ///
    /// # Arguments
    ///
    /// * `verb` - What was attempted: [`INSTALL`] or [`REMOVE`]
    fn into_result(self, verb: &str) -> Result<()> {
        self.failure(verb).map_or(Ok(()), Err)
    }

    /// The [`Error::Skill`] of [`Self::into_result`], `None` when every
    /// target succeeded.
    ///
    /// # Arguments
    ///
    /// * `verb` - As in [`Self::into_result`]
    fn failure(&self, verb: &str) -> Option<Error> {
        let failed = self.failed_targets();
        if failed.is_empty() {
            return None;
        }
        let labels: Vec<&str> = failed.iter().map(|t| t.label()).collect();
        Some(Error::Skill(format!(
            "Could not {verb} the skill for {} of {} target(s): {}",
            failed.len(),
            self.0.len(),
            labels.join(", ")
        )))
    }
}

/// The error line printed for a target whose action failed.
fn failure_line(target: SkillTarget, dest: &Path, err: &Error) -> String {
    format!("{}: {} — {err}", target.label(), dest.display())
}

// ─────────────────────────────────────────────────────────────────────────────
// install
// ─────────────────────────────────────────────────────────────────────────────

/// What an install says besides the result of each target.
const PICKED_UP: &str = "Agents reading these directories pick up the skill automatically.";

/// What `apvm skill install` did.
#[derive(Debug)]
struct Installed {
    /// The result of each target.
    results: TargetResults<()>,
    /// The warning told about a project outside a git repository, if so.
    outside_git: Option<String>,
}

/// Execute `apvm skill install`.
///
/// # Steps
///
/// 1. Resolve each target's destination (`<cwd|home>/<.claude|.agents>/
///    skills/apvm-cli`); parents are created as needed.
/// 2. For local installs, warn once (without aborting) when the current
///    directory is not inside a git repository.
/// 3. Per target: write the embedded skill files, replacing an existing
///    installation or symlink; a directory without `SKILL.md` there is
///    refused (untouched). Every target is tried; the outcome is printed.
///
/// # Returns
///
/// What was done; a target that failed is in its results.
///
/// # Errors
///
/// Returns [`Error::Skill`] when the destinations cannot be resolved.
fn install(global: bool, targets: &[SkillTarget], verbose: bool) -> Result<Installed> {
    let resolved = resolve_dests(targets, global)?;

    info(&format!(
        "Installing the agent skill '{SKILL_NAME}' {}...",
        scope_text(global)
    ));
    if verbose {
        print_embedded_files();
    }
    let outside_git = resolved.local_cwd.as_deref().and_then(outside_git_warning);
    if let Some(warning) = &outside_git {
        warn(warning);
    }

    let results = TargetResults::run(&resolved.dests, |target, dest| {
        let outcome = fs_ops::install_skill_files(dest, embedded::SKILL_FILES);
        match &outcome {
            Ok(()) => success(&installed_line(target, dest, embedded::SKILL_FILES.len())),
            Err(e) => error(&failure_line(target, dest, e)),
        }
        outcome
    });

    if results.any_succeeded() {
        print_line("");
        info(PICKED_UP);
    }
    Ok(Installed {
        results,
        outside_git,
    })
}

/// The success line printed for a target the skill was installed to.
fn installed_line(target: SkillTarget, dest: &Path, file_count: usize) -> String {
    format!(
        "{}: installed {file_count} file(s) to {} (bundled with apvm {CURRENT_VERSION})",
        target.label(),
        dest.display()
    )
}

/// Print each embedded skill file and its size (`--verbose`).
fn print_embedded_files() {
    for file in embedded::SKILL_FILES {
        info(&format!(
            "Embedded file: {} ({} bytes)",
            file.rel_path,
            file.contents.len()
        ));
    }
}

/// The warning — informational only, never cancelling the install — when
/// `cwd` is not inside a git repository.
fn outside_git_warning(cwd: &Path) -> Option<String> {
    fs_ops::find_git_root(cwd).is_none().then(|| {
        format!(
            "{} does not appear to be inside a git repository — \
             installing the project-local skill anyway.",
            cwd.display()
        )
    })
}

/// `globally` or `for this project`, for the progress line.
fn scope_text(global: bool) -> &'static str {
    if global {
        "globally"
    } else {
        "for this project"
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// uninstall
// ─────────────────────────────────────────────────────────────────────────────

/// Execute `apvm skill uninstall`.
///
/// Removes each target's `apvm-cli` directory for the scope and nothing
/// else — parent directories and other skills are left untouched. A target
/// where the skill is not installed is a no-op that still succeeds (the
/// desired state is already reached). Every target is tried.
///
/// # Returns
///
/// The result of each target; a removal refused or failed is one.
///
/// # Errors
///
/// Returns [`Error::Skill`] when the destinations cannot be resolved.
fn uninstall(global: bool, targets: &[SkillTarget]) -> Result<TargetResults<UninstallOutcome>> {
    let resolved = resolve_dests(targets, global)?;

    info(&format!(
        "Removing the agent skill '{SKILL_NAME}' {}...",
        scope_text(global)
    ));

    Ok(TargetResults::run(&resolved.dests, |target, dest| {
        let outcome = fs_ops::uninstall_skill_dir(dest);
        match &outcome {
            Ok(done @ UninstallOutcome::Removed) => success(&uninstalled_line(target, dest, *done)),
            Ok(done @ UninstallOutcome::NotInstalled) => {
                info(&uninstalled_line(target, dest, *done))
            }
            Err(e) => error(&failure_line(target, dest, e)),
        }
        outcome
    }))
}

/// The line printed for a target after a successful uninstall `outcome`.
fn uninstalled_line(target: SkillTarget, dest: &Path, outcome: UninstallOutcome) -> String {
    match outcome {
        UninstallOutcome::Removed => format!("{}: removed {}", target.label(), dest.display()),
        UninstallOutcome::NotInstalled => format!(
            "{}: the skill is not installed at {} — nothing to do.",
            target.label(),
            dest.display()
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Hooks for `apvm uninstall` (binary self-uninstall)
// ─────────────────────────────────────────────────────────────────────────────

/// Detect the **global** skill installations, one entry per target found
/// (`~/.claude/skills/apvm-cli`, `~/.agents/skills/apvm-cli`), in
/// [`SkillTarget::ALL`] order.
///
/// Empty when none exists or the home directory cannot be resolved. See
/// [`detect_global_installations_in`] for what counts as installed.
pub(crate) fn detect_global_installations() -> Vec<(SkillTarget, PathBuf)> {
    resolve_home_dir()
        .map(|home| detect_global_installations_in(&home))
        .unwrap_or_default()
}

/// [`detect_global_installations`] with an explicit home directory (pure
/// apart from lstat, for unit testing).
///
/// A target counts when *any* entry exists at its path (directory, stray
/// file, or symlink — lstat-based, so dangling symlinks count too), letting
/// the caller show it in a removal plan; [`remove_installation`] then
/// applies the strict safety checks. An entry that cannot be inspected
/// (e.g. permission denied) is not reported.
fn detect_global_installations_in(home: &Path) -> Vec<(SkillTarget, PathBuf)> {
    SkillTarget::ALL
        .into_iter()
        .map(|target| {
            (
                target,
                fs_ops::resolve_dest_dir(target, true, home, Path::new("")),
            )
        })
        .filter(|(_, dir)| std::fs::symlink_metadata(dir).is_ok())
        .collect()
}

/// Remove the skill installation at `dir` (a path previously returned by
/// [`detect_global_installations`]), with all of
/// [`fs_ops::uninstall_skill_dir`]'s safety guards.
pub(crate) fn remove_installation(dir: &Path) -> Result<UninstallOutcome> {
    fs_ops::uninstall_skill_dir(dir)
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Each requested target's skill directory for one scope, plus — for local
/// scope only — the current directory (for the git-repository check).
#[derive(Debug, PartialEq, Eq)]
struct ResolvedDests {
    /// `(target, .../skills/apvm-cli)`, in the requested order.
    dests: Vec<(SkillTarget, PathBuf)>,
    /// The current directory when local, `None` when global.
    local_cwd: Option<PathBuf>,
}

/// Resolve the skill directory of every target in `targets` for the
/// requested scope.
///
/// The current directory is consulted **only** for project-local operations
/// — global installs and uninstalls must keep working even when the working
/// directory has been deleted or is unreadable (e.g. `apvm update` spawning
/// `skill install --global` from an arbitrary cwd).
///
/// # Errors
///
/// Returns [`Error::Skill`] when the home directory cannot be determined,
/// or — for local scope only — when the current directory cannot be read.
fn resolve_dests(targets: &[SkillTarget], global: bool) -> Result<ResolvedDests> {
    resolve_dests_with(targets, global, resolve_home_dir, std::env::current_dir)
}

/// [`resolve_dests`] with injectable home/cwd lookups (for unit testing).
///
/// # Errors
///
/// As [`resolve_dest_with`], for the first target that fails.
fn resolve_dests_with(
    targets: &[SkillTarget],
    global: bool,
    home: impl Fn() -> Result<PathBuf>,
    cwd: impl Fn() -> std::io::Result<PathBuf>,
) -> Result<ResolvedDests> {
    let mut dests = Vec::with_capacity(targets.len());
    let mut local_cwd = None;
    for &target in targets {
        let (dest, target_cwd) = resolve_dest_with(target, global, &home, &cwd)?;
        dests.push((target, dest));
        local_cwd = target_cwd;
    }
    Ok(ResolvedDests { dests, local_cwd })
}

/// The skill directory of one `target` for a scope, with injectable
/// home/cwd lookups. `cwd` is called only when `global` is false, and is
/// returned as `Some(cwd)` then.
///
/// # Errors
///
/// Returns [`Error::Skill`] when `home` fails, or — local scope only — when
/// `cwd` fails.
fn resolve_dest_with(
    target: SkillTarget,
    global: bool,
    home: impl FnOnce() -> Result<PathBuf>,
    cwd: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<(PathBuf, Option<PathBuf>)> {
    let home = home()?;
    if global {
        let dest = fs_ops::resolve_dest_dir(target, true, &home, Path::new(""));
        return Ok((dest, None));
    }

    let cwd = cwd()
        .map_err(|e| Error::Skill(format!("Could not determine the current directory: {e}")))?;
    let dest = fs_ops::resolve_dest_dir(target, false, &home, &cwd);
    Ok((dest, Some(cwd)))
}

/// Resolve the user's home directory (for the global skill location).
///
/// # Errors
///
/// Returns [`Error::Skill`] when no home directory can be determined. No
/// command gets here then: `main` refuses to run one without a home first
/// ([`crate::defaults::require_home`]).
fn resolve_home_dir() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .ok_or_else(|| Error::Skill("Could not determine the home directory".to_string()))
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Minimal parser harness so the clap wiring can be tested without the
    /// full `Cli` struct (which lives in main.rs).
    #[derive(Parser, Debug)]
    struct Harness {
        #[command(flatten)]
        args: SkillArgs,
    }

    #[test]
    fn parses_install_without_flags() {
        let h = Harness::try_parse_from(["skill", "install"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Install { global: false, .. }
        ));
    }

    #[test]
    fn parses_install_with_short_global_flag() {
        let h = Harness::try_parse_from(["skill", "install", "-g"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Install { global: true, .. }
        ));
    }

    #[test]
    fn parses_install_with_long_global_flag() {
        let h = Harness::try_parse_from(["skill", "install", "--global"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Install { global: true, .. }
        ));
    }

    #[test]
    fn parses_uninstall_without_flags() {
        let h = Harness::try_parse_from(["skill", "uninstall"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Uninstall { global: false, .. }
        ));
    }

    #[test]
    fn parses_uninstall_with_short_global_flag() {
        let h = Harness::try_parse_from(["skill", "uninstall", "-g"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Uninstall { global: true, .. }
        ));
    }

    #[test]
    fn parses_uninstall_with_long_global_flag() {
        let h = Harness::try_parse_from(["skill", "uninstall", "--global"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Uninstall { global: true, .. }
        ));
    }

    #[test]
    fn rejects_unknown_action() {
        assert!(Harness::try_parse_from(["skill", "frobnicate"]).is_err());
    }

    #[test]
    fn rejects_removed_vendor_action() {
        // `vendor` existed only during development of this feature; the
        // embedded design removed it. Guard against accidental resurrection
        // in help/dispatch without a deliberate decision.
        assert!(Harness::try_parse_from(["skill", "vendor"]).is_err());
    }

    // ── --target ─────────────────────────────────────────────────────────

    /// The `(global, target)` an install/uninstall command line parses to.
    fn parsed(argv: &[&str]) -> (&'static str, bool, SkillTargetArg) {
        let h = Harness::try_parse_from(argv).unwrap();
        match h.args.action {
            SkillAction::Install { global, target } => ("install", global, target),
            SkillAction::Uninstall { global, target } => ("uninstall", global, target),
        }
    }

    #[test]
    fn target_defaults_to_all_in_both_scopes() {
        for action in ["install", "uninstall"] {
            for scope in [&[][..], &["-g"][..], &["--global"][..]] {
                let argv: Vec<&str> = ["skill", action].iter().chain(scope).copied().collect();
                let (parsed_action, global, target) = parsed(&argv);
                assert_eq!(parsed_action, action);
                assert_eq!(global, !scope.is_empty(), "{argv:?}");
                assert_eq!(target, SkillTargetArg::All, "{argv:?}");
            }
        }
    }

    #[test]
    fn parses_every_target_value_with_and_without_global() {
        let values = [
            ("all", SkillTargetArg::All),
            ("claude", SkillTargetArg::Claude),
            ("agents", SkillTargetArg::Agents),
        ];
        for action in ["install", "uninstall"] {
            for (value, expected) in values {
                let local = parsed(&["skill", action, "--target", value]);
                assert_eq!(local, (action, false, expected));
                // Flag order must not matter, and `=` syntax works too.
                let global = parsed(&["skill", action, &format!("--target={value}"), "-g"]);
                assert_eq!(global, (action, true, expected));
            }
        }
    }

    #[test]
    fn rejects_an_invalid_or_missing_target_value() {
        for action in ["install", "uninstall"] {
            for argv in [
                vec!["skill", action, "--target", "cursor"],
                vec!["skill", action, "-g", "--target", "Claude Code"],
                vec!["skill", action, "--target", ""],
                vec!["skill", action, "--target"],
            ] {
                assert!(Harness::try_parse_from(&argv).is_err(), "{argv:?}");
            }
        }
    }

    #[test]
    fn target_arg_selects_targets_in_install_order() {
        assert_eq!(SkillTargetArg::All.targets(), &SkillTarget::ALL);
        assert_eq!(SkillTargetArg::Claude.targets(), &[SkillTarget::Claude]);
        assert_eq!(SkillTargetArg::Agents.targets(), &[SkillTarget::Agents]);
    }

    // ── TargetResults ────────────────────────────────────────────────────

    /// Both targets with fake destinations.
    fn both_dests() -> Vec<(SkillTarget, PathBuf)> {
        SkillTarget::ALL
            .into_iter()
            .map(|t| {
                (
                    t,
                    PathBuf::from(format!("/x/{}/skills/apvm-cli", t.dir_name())),
                )
            })
            .collect()
    }

    #[test]
    fn target_results_try_every_target_after_a_failure() {
        let mut seen = Vec::new();
        let results = TargetResults::run(&both_dests(), |target, dest| {
            seen.push((target, dest.to_path_buf()));
            match target {
                SkillTarget::Claude => Err(Error::Skill("boom".to_string())),
                SkillTarget::Agents => Ok(()),
            }
        });

        assert_eq!(
            seen,
            both_dests(),
            "every target must be attempted in order"
        );
        assert_eq!(results.failed_targets(), vec![SkillTarget::Claude]);
        let err = results.into_result("install").unwrap_err().to_string();
        assert!(
            err.contains("Could not install the skill for 1 of 2 target(s): Claude Code"),
            "{err}"
        );
        assert!(!err.contains("other agents"), "{err}");
    }

    #[test]
    fn target_results_name_every_failed_target() {
        let results: TargetResults<()> =
            TargetResults::run(&both_dests(), |_, _| Err(Error::Skill("boom".to_string())));
        let err = results.into_result("remove").unwrap_err().to_string();
        assert!(
            err.contains("Could not remove the skill for 2 of 2 target(s): Claude Code, other agents (.agents)"),
            "{err}"
        );
    }

    #[test]
    fn target_results_succeed_when_every_target_succeeds() {
        let results = TargetResults::run(&both_dests(), |_, _| Ok(()));
        assert!(results.failed_targets().is_empty());
        assert!(results.into_result("install").is_ok());
    }

    #[test]
    fn target_results_of_no_targets_succeed() {
        let results: TargetResults<()> = TargetResults::run(&[], |_, _| unreachable!());
        assert!(results.into_result("install").is_ok());
    }

    #[test]
    fn any_target_that_succeeded_counts() {
        let run = |fails: &[SkillTarget]| {
            TargetResults::run(&both_dests(), |target, _| {
                if fails.contains(&target) {
                    return Err(Error::Skill("boom".to_string()));
                }
                Ok(())
            })
        };
        assert!(run(&[]).any_succeeded());
        assert!(run(&[SkillTarget::Claude]).any_succeeded());
        assert!(run(&[SkillTarget::Agents]).any_succeeded());
        assert!(!run(&SkillTarget::ALL).any_succeeded());
    }

    #[test]
    fn a_target_is_named_as_its_flag_value() {
        for (arg, target) in [
            (SkillTargetArg::Claude, SkillTarget::Claude),
            (SkillTargetArg::Agents, SkillTarget::Agents),
        ] {
            let value = arg.to_possible_value().expect("a value");
            assert_eq!(value.get_name(), target.value());
        }
    }

    // ── output lines ─────────────────────────────────────────────────────

    #[test]
    fn output_lines_name_the_target_and_destination() {
        let dest = Path::new("/p/.agents/skills/apvm-cli");
        let target = SkillTarget::Agents;

        assert_eq!(
            installed_line(target, dest, 3),
            format!(
                "other agents (.agents): installed 3 file(s) to {} (bundled with apvm {CURRENT_VERSION})",
                dest.display()
            )
        );
        assert_eq!(
            uninstalled_line(target, dest, UninstallOutcome::Removed),
            "other agents (.agents): removed /p/.agents/skills/apvm-cli"
        );
        assert_eq!(
            uninstalled_line(SkillTarget::Claude, dest, UninstallOutcome::NotInstalled),
            "Claude Code: the skill is not installed at /p/.agents/skills/apvm-cli — nothing to do."
        );
        assert_eq!(
            failure_line(target, dest, &Error::Skill("refused".to_string())),
            "other agents (.agents): /p/.agents/skills/apvm-cli — Skill error: refused"
        );
    }

    #[test]
    fn scope_text_per_scope() {
        assert_eq!(scope_text(true), "globally");
        assert_eq!(scope_text(false), "for this project");
    }

    #[test]
    fn current_version_is_valid_semver() {
        assert!(semver::Version::parse(CURRENT_VERSION).is_ok());
    }

    // ── resolve_dest_with ────────────────────────────────────────────────

    /// A cwd lookup that fails, as when the working directory was deleted.
    fn failing_cwd() -> std::io::Result<PathBuf> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "cwd deleted",
        ))
    }

    #[test]
    fn global_resolution_never_needs_the_cwd() {
        for target in SkillTarget::ALL {
            let (dest, cwd) =
                resolve_dest_with(target, true, || Ok(PathBuf::from("/home/u")), failing_cwd)
                    .unwrap();
            let expected = Path::new("/home/u")
                .join(target.dir_name())
                .join("skills/apvm-cli");
            assert_eq!(dest, expected);
            assert_eq!(cwd, None);
        }
    }

    #[test]
    fn local_resolution_uses_the_cwd_per_target() {
        for target in SkillTarget::ALL {
            let (dest, cwd) = resolve_dest_with(
                target,
                false,
                || Ok(PathBuf::from("/home/u")),
                || Ok(PathBuf::from("/proj")),
            )
            .unwrap();
            let expected = Path::new("/proj")
                .join(target.dir_name())
                .join("skills/apvm-cli");
            assert_eq!(dest, expected);
            assert_eq!(cwd, Some(PathBuf::from("/proj")));
        }
    }

    #[test]
    fn local_resolution_reports_an_unreadable_cwd() {
        let err = resolve_dest_with(
            SkillTarget::Claude,
            false,
            || Ok(PathBuf::from("/home/u")),
            failing_cwd,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("current directory"), "unexpected error: {err}");
    }

    #[test]
    fn resolution_reports_a_missing_home() {
        let no_home = || Err(Error::Skill("no home".to_string()));
        assert!(resolve_dest_with(SkillTarget::Agents, true, no_home, failing_cwd).is_err());
    }

    // ── resolve_dests_with ───────────────────────────────────────────────

    #[test]
    fn resolve_dests_lists_each_target_for_global_scope_without_the_cwd() {
        let resolved = resolve_dests_with(
            &SkillTarget::ALL,
            true,
            || Ok(PathBuf::from("/home/u")),
            failing_cwd,
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedDests {
                dests: vec![
                    (
                        SkillTarget::Claude,
                        PathBuf::from("/home/u/.claude/skills/apvm-cli")
                    ),
                    (
                        SkillTarget::Agents,
                        PathBuf::from("/home/u/.agents/skills/apvm-cli")
                    ),
                ],
                local_cwd: None,
            }
        );
    }

    #[test]
    fn resolve_dests_uses_the_cwd_for_local_scope() {
        let resolved = resolve_dests_with(
            &[SkillTarget::Agents],
            false,
            || Ok(PathBuf::from("/home/u")),
            || Ok(PathBuf::from("/proj")),
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedDests {
                dests: vec![(
                    SkillTarget::Agents,
                    PathBuf::from("/proj/.agents/skills/apvm-cli")
                )],
                local_cwd: Some(PathBuf::from("/proj")),
            }
        );
    }

    #[test]
    fn resolve_dests_fails_on_an_unreadable_cwd_or_missing_home() {
        let home = || Ok(PathBuf::from("/home/u"));
        assert!(resolve_dests_with(&SkillTarget::ALL, false, home, failing_cwd).is_err());
        let no_home = || Err(Error::Skill("no home".to_string()));
        assert!(resolve_dests_with(&SkillTarget::ALL, true, no_home, failing_cwd).is_err());
    }

    // ── detect_global_installations_in ───────────────────────────────────

    /// The global skill directory of `target` under `home`.
    fn global_dir(home: &Path, target: SkillTarget) -> PathBuf {
        home.join(target.dir_name()).join("skills/apvm-cli")
    }

    #[test]
    fn detect_installation_finds_installed_skill() {
        let home = tempfile::tempdir().unwrap();
        let dir = global_dir(home.path(), SkillTarget::Claude);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(
            detect_global_installations_in(home.path()),
            vec![(SkillTarget::Claude, dir)]
        );
    }

    #[test]
    fn detect_installation_none_when_absent() {
        let home = tempfile::tempdir().unwrap();
        assert!(detect_global_installations_in(home.path()).is_empty());
    }

    #[test]
    fn detect_installation_finds_agents_target_alone() {
        let home = tempfile::tempdir().unwrap();
        let dir = global_dir(home.path(), SkillTarget::Agents);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(
            detect_global_installations_in(home.path()),
            vec![(SkillTarget::Agents, dir)]
        );
    }

    #[test]
    fn detect_installation_lists_both_targets_in_order() {
        let home = tempfile::tempdir().unwrap();
        // Created in reverse order: the result follows `SkillTarget::ALL`.
        for target in [SkillTarget::Agents, SkillTarget::Claude] {
            std::fs::create_dir_all(global_dir(home.path(), target)).unwrap();
        }

        let found = detect_global_installations_in(home.path());

        let expected: Vec<_> = SkillTarget::ALL
            .into_iter()
            .map(|t| (t, global_dir(home.path(), t)))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn detect_installation_ignores_project_and_sibling_dirs() {
        // Only `<home>/<dir>/skills/apvm-cli` counts, not other skills.
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".agents/skills/other-skill")).unwrap();
        assert!(detect_global_installations_in(home.path()).is_empty());
    }

    #[test]
    fn detect_installation_reports_stray_entries() {
        // Even a non-directory entry is reported, so the uninstall plan can
        // surface it; remove_installation then refuses it with a manual hint.
        let home = tempfile::tempdir().unwrap();
        let skills = home.path().join(".claude/skills");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::write(skills.join("apvm-cli"), "stray").unwrap();

        assert!(!detect_global_installations_in(home.path()).is_empty());
    }

    #[test]
    fn detect_installation_reports_stray_entries_per_target() {
        let home = tempfile::tempdir().unwrap();
        let dir = global_dir(home.path(), SkillTarget::Agents);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::fs::write(&dir, "stray").unwrap();

        assert_eq!(
            detect_global_installations_in(home.path()),
            vec![(SkillTarget::Agents, dir)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn detect_installation_reports_dangling_symlink() {
        let home = tempfile::tempdir().unwrap();
        let dir = global_dir(home.path(), SkillTarget::Agents);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.path().join("gone"), &dir).unwrap();

        assert_eq!(
            detect_global_installations_in(home.path()),
            vec![(SkillTarget::Agents, dir)]
        );
    }
}

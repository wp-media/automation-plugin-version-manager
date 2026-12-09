//! Claude Code skill management: `apvm skill <action>`.
//!
//! APVM ships a [Claude Code skill](https://code.claude.com/docs/en/skills)
//! (`apvm-cli`) that teaches Claude the full CLI surface. The skill files are
//! **embedded in the binary at compile time** (see [`embedded`]), so
//! installing them is fully self-contained — no network access, and the
//! installed skill always matches the binary version exactly.
//!
//! `apvm skill install` writes the skill where Claude Code looks for it, and
//! `apvm skill uninstall` removes exactly that directory again (never its
//! parents or sibling skills):
//!
//! - **Project** (default): `./.claude/skills/apvm-cli/`
//! - **Global** (`-g`/`--global`): `~/.claude/skills/apvm-cli/`

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};

use apvm_core::error::{Error, Result};

use crate::status::{info, success, warn};

mod embedded;
mod fs_ops;

use fs_ops::SKILL_NAME;

pub(crate) use fs_ops::{SkillTarget, UninstallOutcome};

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
    /// Install the apvm Claude Code skill for the current project (or globally)
    Install {
        /// Install for all projects (~/.claude/skills) instead of the
        /// current directory (./.claude/skills)
        #[arg(short = 'g', long = "global")]
        global: bool,
    },
    /// Remove the apvm Claude Code skill from the current project (or globally)
    Uninstall {
        /// Remove the all-projects installation (~/.claude/skills) instead
        /// of the current directory's (./.claude/skills)
        #[arg(short = 'g', long = "global")]
        global: bool,
    },
}

impl SkillArgs {
    /// Execute the skill command.
    ///
    /// # Arguments
    ///
    /// * `verbose` - Global `--verbose` flag: print the destination and
    ///   per-file detail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Skill`] for skill-specific failures (unresolvable
    /// home/current directory, filesystem errors while writing).
    pub fn execute(&self, verbose: bool) -> Result<()> {
        match self.action {
            SkillAction::Install { global } => install(global, verbose),
            SkillAction::Uninstall { global } => uninstall(global, verbose),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// install
// ─────────────────────────────────────────────────────────────────────────────

/// Execute `apvm skill install`.
///
/// # Steps
///
/// 1. Resolve the destination (`./.claude/skills/apvm-cli` or
///    `~/.claude/skills/apvm-cli`), creating the full path as needed.
/// 2. For local installs, warn (without aborting) when the current directory
///    is not inside a git repository.
/// 3. Write the embedded skill files, replacing an existing installation or
///    symlink; a directory without `SKILL.md` there is refused (untouched).
fn install(global: bool, verbose: bool) -> Result<()> {
    let (dest, local_cwd) = resolve_dest(global)?;

    let scope = if global {
        "globally"
    } else {
        "for this project"
    };
    info(&format!(
        "Installing the Claude Code skill '{SKILL_NAME}' {scope}..."
    ));
    if verbose {
        info(&format!("Destination: {}", dest.display()));
        for file in embedded::SKILL_FILES {
            info(&format!(
                "Embedded file: {} ({} bytes)",
                file.rel_path,
                file.contents.len()
            ));
        }
    }

    // Informational only — a missing repository never cancels the install.
    if let Some(cwd) = &local_cwd
        && fs_ops::find_git_root(cwd).is_none()
    {
        warn(&format!(
            "{} does not appear to be inside a git repository — \
             installing the project-local skill anyway.",
            cwd.display()
        ));
    }

    fs_ops::install_skill_files(&dest, embedded::SKILL_FILES)?;

    success(&format!(
        "Installed {} file(s) to {} (bundled with apvm {CURRENT_VERSION})",
        embedded::SKILL_FILES.len(),
        dest.display()
    ));
    eprintln!();
    info("Claude Code picks up skills from this directory automatically.");
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// uninstall
// ─────────────────────────────────────────────────────────────────────────────

/// Execute `apvm skill uninstall`.
///
/// Removes `./.claude/skills/apvm-cli` (or `~/.claude/skills/apvm-cli` with
/// `--global`) and nothing else — parent directories and other skills are
/// left untouched. Running it when the skill is not installed is a no-op
/// that still succeeds (the desired state is already reached).
fn uninstall(global: bool, verbose: bool) -> Result<()> {
    let (dest, _local_cwd) = resolve_dest(global)?;

    let scope = if global {
        "globally"
    } else {
        "for this project"
    };
    info(&format!(
        "Removing the Claude Code skill '{SKILL_NAME}' {scope}..."
    ));
    if verbose {
        info(&format!("Destination: {}", dest.display()));
    }

    match fs_ops::uninstall_skill_dir(&dest)? {
        fs_ops::UninstallOutcome::Removed => {
            success(&format!("Removed {}", dest.display()));
        }
        fs_ops::UninstallOutcome::NotInstalled => {
            info(&format!(
                "The skill is not installed at {} — nothing to do.",
                dest.display()
            ));
        }
    }
    Ok(())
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

/// Resolve the Claude Code skill directory for the requested scope (the
/// only target `apvm skill` writes until `--target` exists).
///
/// The current directory is consulted **only** for project-local operations
/// (returned as `Some(cwd)` for the git-repository check) — global installs
/// and uninstalls must keep working even when the working directory has been
/// deleted or is unreadable (e.g. `apvm update` spawning
/// `skill install --global` from an arbitrary cwd).
///
/// # Errors
///
/// Returns [`Error::Skill`] when the home directory cannot be determined,
/// or — for local scope only — when the current directory cannot be read.
fn resolve_dest(global: bool) -> Result<(PathBuf, Option<PathBuf>)> {
    resolve_dest_with(
        SkillTarget::Claude,
        global,
        resolve_home_dir,
        std::env::current_dir,
    )
}

/// [`resolve_dest`] for any `target`, with injectable home/cwd lookups (for
/// unit testing). `cwd` is called only when `global` is false.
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
/// Returns [`Error::Skill`] when no home directory can be determined —
/// unlike [`crate::defaults`], this must not panic, because the failure is
/// reachable from a user-facing command.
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
            SkillAction::Install { global: false }
        ));
    }

    #[test]
    fn parses_install_with_short_global_flag() {
        let h = Harness::try_parse_from(["skill", "install", "-g"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Install { global: true }
        ));
    }

    #[test]
    fn parses_install_with_long_global_flag() {
        let h = Harness::try_parse_from(["skill", "install", "--global"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Install { global: true }
        ));
    }

    #[test]
    fn parses_uninstall_without_flags() {
        let h = Harness::try_parse_from(["skill", "uninstall"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Uninstall { global: false }
        ));
    }

    #[test]
    fn parses_uninstall_with_short_global_flag() {
        let h = Harness::try_parse_from(["skill", "uninstall", "-g"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Uninstall { global: true }
        ));
    }

    #[test]
    fn parses_uninstall_with_long_global_flag() {
        let h = Harness::try_parse_from(["skill", "uninstall", "--global"]).unwrap();
        assert!(matches!(
            h.args.action,
            SkillAction::Uninstall { global: true }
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

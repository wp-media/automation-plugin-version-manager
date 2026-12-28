//! Self-uninstall command implementation.
//!
//! Removes the APVM binary from disk, plus every **global** skill copy
//! (`~/.claude/skills/apvm-cli`, `~/.agents/skills/apvm-cli`) installed — a
//! leftover skill would keep steering agents toward a CLI that no longer
//! exists. Project-local skills live in arbitrary repositories and cannot be
//! discovered from here; they are removed per project with
//! `apvm skill uninstall`.
//!
//! Each global copy is removed with the skill module's guards; a refusal or
//! failure only warns, so the binary is still removed. When a parent symlink
//! makes both target paths name one directory (e.g. `~/.agents/skills` →
//! `~/.claude/skills`), the plan lists both paths (the second marked "same
//! directory as above") and the directory is removed once.
//!
//! On Unix the binary file is unlinked immediately; on Windows it is moved out
//! of `bin/`, and a helper process deletes it after the current process exits.
//!
//! Both outputs share the plan ([`plan`], [`show_plan`]) and the removal
//! ([`remove`]), which tell their progress on stderr; the `--json` documents
//! are [`json`]'s. Only the question differs: `--json` takes no piped answer.
//!
//! # Cross-platform binary deletion
//!
//! Uses [`self_replace::self_delete_outside_path`] which internally:
//!
//! - **Unix:** Calls `unlink(2)` on the executable.
//!   The kernel keeps the inode alive until all open file descriptors close,
//!   so the running process is unaffected.
//!   Source: <https://man7.org/linux/man-pages/man2/unlink.2.html>
//!
//! - **Windows:** Renames the running `.exe` aside, spawns a helper process
//!   opened with `FILE_FLAG_DELETE_ON_CLOSE`, then exits. The OS deletes
//!   the file once the last handle closes.
//!   Source: <https://docs.rs/self-replace/1/self_replace/#implementation>
//!
//! The `outside_path` variant is used so that no temporary files are placed
//! inside the `bin/` directory, which lets us remove that directory too.
//! Source: <https://docs.rs/self-replace/1.5.0/self_replace/fn.self_delete_outside_path.html>

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::timeout;

use apvm_core::container::Kind;
use apvm_core::container::upkeep::Stored;
use apvm_core::engine_with_images;
use apvm_core::error::{Error, Result};

use super::inventory::{Console, Failure};
use super::json::Reply;
use super::skill::{SkillTarget, UninstallOutcome};
use crate::color::{Color, Stream, colors_enabled, paint_if};

use crate::prompt::confirm;
// The unit tests below check the shared answer rule this command relies on.
#[cfg(test)]
use crate::prompt::is_affirmative;
use crate::status::{bold, dim, info, print_line, success, warn, yellow};

mod json;

// ─────────────────────────────────────────────────────────────────────────────
// Constants
// ─────────────────────────────────────────────────────────────────────────────

/// Current version of this binary, set at compile time.
///
/// Source: <https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-crates>
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What is asked before anything is removed.
const QUESTION: &str = "Are you sure you want to uninstall apvm?";

/// How long the plan waits for Docker or Podman to tell its images. Without an
/// answer the uninstall goes on, and says nothing of them.
const ENGINE_PATIENCE: Duration = Duration::from_secs(5);

/// What the user can do about the `PATH` entries, which stay: one sentence
/// over the first two lines, one on the last.
const PATH_ADVICE: [&str; 3] = [
    "To clean up PATH entries from your shell config, remove any line",
    "containing \".apvm/bin\" from your shell profile (e.g. ~/.zshrc).",
    "This is optional — leftover entries are completely harmless.",
];

// ─────────────────────────────────────────────────────────────────────────────
// Binary location
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve the path of the currently running executable.
///
/// Returns the full filesystem path. On some platforms this follows symlinks.
///
/// # Sources
///
/// - [`std::env::current_exe`]: returns the full path of the running binary.
///   <https://doc.rust-lang.org/std/env/fn.current_exe.html>
fn resolve_exe_path() -> Result<PathBuf> {
    std::env::current_exe().map_err(|e| {
        Error::Uninstall(format!(
            "Could not determine the path of the running binary: {e}"
        ))
    })
}

/// Derive the `bin/` directory from the executable path.
///
/// The installer places the binary at `~/.apvm/bin/apvm` (or `apvm.exe`),
/// so `parent()` gives us the `bin/` directory.
///
/// # Sources
///
/// - [`std::path::Path::parent`]: returns the parent directory.
///   <https://doc.rust-lang.org/std/path/struct.Path.html#method.parent>
fn resolve_bin_dir(exe_path: &Path) -> Result<PathBuf> {
    exe_path
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| Error::Uninstall("Binary path has no parent directory".into()))
}

// ─────────────────────────────────────────────────────────────────────────────
// Global skill copies
// ─────────────────────────────────────────────────────────────────────────────

/// One physical global skill directory and every target path that reaches it.
///
/// Usually one entry per directory. Two entries share one directory when the
/// user symlinked a **parent** (e.g. `~/.agents/skills` → `~/.claude/skills`):
/// both paths then name the same entry, which is removed once.
///
/// Never empty by construction: `first` always exists, `also` holds the
/// later paths that name the same directory.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GlobalSkill {
    /// The first `(target, path)` detected; its path is the one removed.
    first: (SkillTarget, PathBuf),
    /// Later `(target, path)` pairs naming the same directory, in order.
    also: Vec<(SkillTarget, PathBuf)>,
}

impl GlobalSkill {
    /// A group holding only `target` at `dir`.
    fn new(target: SkillTarget, dir: PathBuf) -> Self {
        Self {
            first: (target, dir),
            also: Vec::new(),
        }
    }

    /// The path removal acts on: the first entry's.
    fn dir(&self) -> &Path {
        &self.first.1
    }

    /// Every `(target, path)` pair, first one first.
    fn entries(&self) -> impl Iterator<Item = &(SkillTarget, PathBuf)> {
        std::iter::once(&self.first).chain(&self.also)
    }

    /// Every target's label, joined with " and " (e.g. `Claude Code and
    /// other agents (.agents)`).
    fn labels(&self) -> String {
        let labels: Vec<&str> = self.entries().map(|(t, _)| t.label()).collect();
        labels.join(" and ")
    }
}

/// Group detected `(target, path)` pairs by the physical entry they name.
///
/// # Arguments
///
/// * `found` - Detected installations, in [`SkillTarget::ALL`] order
/// * `identity` - Maps a path to a key equal for paths naming the same entry;
///   `None` (unresolvable) never merges (see [`entry_identity`])
///
/// # Returns
///
/// One [`GlobalSkill`] per physical entry, in first-seen order.
fn group_by_identity(
    found: Vec<(SkillTarget, PathBuf)>,
    identity: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<GlobalSkill> {
    let mut groups: Vec<(Option<PathBuf>, GlobalSkill)> = Vec::new();
    for (target, dir) in found {
        let key = identity(&dir);
        let existing = groups.iter_mut().find(|(k, _)| key.is_some() && *k == key);
        match existing {
            Some((_, group)) => group.also.push((target, dir)),
            None => groups.push((key, GlobalSkill::new(target, dir))),
        }
    }
    groups.into_iter().map(|(_, group)| group).collect()
}

/// Identity of the entry at `path`: its canonical **parent** joined with its
/// file name.
///
/// Parent symlinks are resolved but the last component is not, so a symlinked
/// skill directory (which removal refuses) never merges with the directory it
/// points to. `None` when the parent cannot be resolved.
fn entry_identity(path: &Path) -> Option<PathBuf> {
    let parent = std::fs::canonicalize(path.parent()?).ok()?;
    Some(parent.join(path.file_name()?))
}

// ─────────────────────────────────────────────────────────────────────────────
// Plan
// ─────────────────────────────────────────────────────────────────────────────

/// What an uninstall removes.
#[derive(Debug)]
struct Plan {
    /// The binary: the running one.
    exe_path: PathBuf,
    /// Its directory, removed too when nothing else is in it.
    bin_dir: PathBuf,
    /// The global skill copies found.
    skills: Vec<GlobalSkill>,
    /// apvm's images in Docker or Podman, which stay ([`images_note`]).
    images: Option<Stored>,
}

/// What there is to remove, and what stays. Changes nothing.
///
/// # Arguments
///
/// * `engine` - The container engine the user chose, if any
///
/// # Errors
///
/// [`Error::Uninstall`] when the running binary or its directory cannot be
/// told.
async fn plan(engine: Option<Kind>) -> Result<Plan> {
    let exe_path = resolve_exe_path()?;
    let bin_dir = resolve_bin_dir(&exe_path)?;
    let skills = group_by_identity(super::skill::detect_global_installations(), entry_identity);
    Ok(Plan {
        exe_path,
        bin_dir,
        skills,
        images: timeout(ENGINE_PATIENCE, engine_with_images(engine))
            .await
            .unwrap_or_default(),
    })
}

/// What is said of apvm's images: how to remove them while apvm is there, and
/// without it, as with `--yes` nobody can do the first any more. The engine's
/// command names each image, so it removes no other, and refuses one that a
/// container uses.
///
/// # Arguments
///
/// * `stored` - The images. Their names are safe in a shell
fn images_note(stored: &Stored) -> String {
    let Stored { engine, images } = stored;
    let names = images.join(" ");
    format!(
        "Build images stay in {engine}: remove them before with 'apvm container clean', \
         or afterwards with '{engine} image rm {names}'"
    )
}

/// Print `plan`: what will be removed and what will be kept.
fn show_plan(plan: &Plan) {
    print_line("");
    info(&format!(
        "This will uninstall {} {}.",
        bold("apvm"),
        bold(CURRENT_VERSION)
    ));
    print_line("");
    for line in plan_lines(&plan.exe_path, &plan.skills, colors_enabled(Stream::Stderr)) {
        print_line(&line);
    }
    if let Some(stored) = &plan.images {
        print_line("");
        info(&images_note(stored));
    }
}

/// The "removed" / "kept" part of the uninstall plan, one string per line.
///
/// # Arguments
///
/// * `exe_path` - The binary to remove
/// * `skills` - The global skill copies found (one `Skill  :` row per path)
/// * `styled` - Whether to emit ANSI styling (stderr is a color TTY)
fn plan_lines(exe_path: &Path, skills: &[GlobalSkill], styled: bool) -> Vec<String> {
    let dim = |text: &str| paint_if(text, Color::Dim, styled);
    let bold = |text: &str| paint_if(text, Color::Bold, styled);

    let mut lines = vec![
        format!("  The following will be {}:", bold("removed")),
        String::new(),
        format!("    {}  {}", dim("Binary :"), exe_path.display()),
    ];
    lines.extend(skills.iter().flat_map(|skill| skill_rows(skill, &dim)));
    lines.extend([
        String::new(),
        format!(
            "  The following will be {} {}:",
            bold("kept"),
            dim("(harmless, safe to leave)")
        ),
        String::new(),
        format!(
            "    {}  Shell PATH entries in rc files (e.g. ~/.zshrc, ~/.bashrc)",
            dim("PATH   :")
        ),
        format!(
            "    {}  Configuration directory (~/.apvm/)",
            dim("Config :")
        ),
        format!(
            "    {}  Project-local agent skills ({PROJECT_SKILL_DIRS})",
            dim("Skills :")
        ),
        String::new(),
    ]);
    lines.extend(KEPT_NOTE.iter().map(|text| format!("  {}", dim(text))));
    lines
}

/// Project-local skill directories, relative to each project (kept).
const PROJECT_SKILL_DIRS: &str = "./.claude/skills/apvm-cli, ./.agents/skills/apvm-cli";

/// Why the kept entries are harmless and how to remove project-local skills.
const KEPT_NOTE: [&str; 4] = [
    "These leftover entries are harmless — shells silently ignore",
    "PATH entries that point to non-existent directories. Project-local",
    "skills can be removed per project with 'apvm skill uninstall'",
    "(both targets by default; run it before uninstalling the binary).",
];

/// The `Skill  :` plan rows of one physical skill directory: one per path,
/// later paths marked as the same directory.
fn skill_rows(skill: &GlobalSkill, dim: &impl Fn(&str) -> String) -> Vec<String> {
    skill
        .entries()
        .enumerate()
        .map(|(i, (target, dir))| {
            let shared = if i > 0 {
                "; same directory as above"
            } else {
                ""
            };
            format!(
                "    {}  {}  {}",
                dim("Skill  :"),
                dir.display(),
                dim(&format!(
                    "(global agent skill for {}{shared})",
                    target.label()
                ))
            )
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// Removal
// ─────────────────────────────────────────────────────────────────────────────

/// What to print after one global skill removal attempt.
#[derive(Debug, PartialEq, Eq)]
enum RemovalMessage {
    /// Removed: a success line.
    Removed(String),
    /// Refused or failed: a warning; the uninstall continues.
    Failed(String),
}

/// The message for one removal `result` of `skill`; `None` when the
/// directory vanished after the plan was shown (nothing to report).
fn removal_message(
    skill: &GlobalSkill,
    result: &Result<UninstallOutcome>,
) -> Option<RemovalMessage> {
    let labels = skill.labels();
    let dir = skill.dir().display();
    match result {
        Ok(UninstallOutcome::Removed) => Some(RemovalMessage::Removed(format!(
            "Removed the global agent skill for {labels}: {dir}"
        ))),
        Ok(UninstallOutcome::NotInstalled) => None,
        Err(e) => Some(RemovalMessage::Failed(format!(
            "Could not remove the global agent skill for {labels}: {e}\n      \
             Continuing with the uninstall."
        ))),
    }
}

/// Try to remove every global skill directory, each once, in order.
///
/// A failure never stops the loop: every group is attempted.
///
/// # Arguments
///
/// * `skills` - The groups to remove
/// * `remove` - Removes one directory (injected for unit testing)
///
/// # Returns
///
/// One message per attempt that has something to report, in order.
fn removal_messages(
    skills: &[GlobalSkill],
    mut remove: impl FnMut(&Path) -> Result<UninstallOutcome>,
) -> Vec<RemovalMessage> {
    skills
        .iter()
        .filter_map(|skill| removal_message(skill, &remove(skill.dir())))
        .collect()
}

/// Remove every global skill copy with the skill module's guards and print
/// each result.
///
/// Never fails: the guarded removal refuses symlinks, stray files, and
/// directories without a `SKILL.md`; such a refusal (or an I/O error) only
/// warns, so the binary is still uninstalled.
///
/// # Returns
///
/// What became of each of `skills`, in order: the outcome, or why it is still
/// there.
fn remove_global_skills(skills: &[GlobalSkill]) -> Vec<SkillRemoval> {
    if !skills.is_empty() {
        print_line("");
    }
    let mut removals = Vec::with_capacity(skills.len());
    let messages = removal_messages(skills, |dir| {
        let result = super::skill::remove_installation(dir);
        removals.push(result.as_ref().copied().map_err(ToString::to_string));
        result
    });
    for message in messages {
        match message {
            RemovalMessage::Removed(msg) => success(&msg),
            RemovalMessage::Failed(msg) => warn(&msg),
        }
    }
    removals
}

/// What became of one global skill directory: the outcome, or why it could
/// not be removed.
type SkillRemoval = std::result::Result<UninstallOutcome, String>;

/// What an uninstall did.
#[derive(Debug)]
struct Uninstalled {
    /// What became of each of [`Plan::skills`], in order.
    skills: Vec<SkillRemoval>,
    /// Whether the binary's directory went with it; or why the binary could
    /// not be removed.
    binary: Result<bool>,
}

/// Remove what `plan` says, telling each step, and at the end what is left
/// to the user.
///
/// The skills go *before* the binary, so that one that failed can still be
/// retried with `apvm skill uninstall -g` if the binary fails too.
///
/// # Arguments
///
/// * `plan` - What to remove
/// * `delete_binary` - Deletes the running binary, given its directory:
///   [`delete_running_binary`], but in unit tests, which run from a binary
///   that must stay
fn remove(plan: &Plan, delete_binary: impl FnOnce(&Path) -> io::Result<()>) -> Uninstalled {
    let skills = remove_global_skills(&plan.skills);
    let binary = remove_binary(&plan.bin_dir, delete_binary);
    if binary.is_ok() {
        show_done();
    }
    Uninstalled { skills, binary }
}

/// Delete the running binary.
///
/// - Unix: `unlink(2)`; the process goes on, thanks to the inode.
/// - Windows: moves the file to the temporary directory or, when that fails
///   (another drive), next to `bin_dir`; a helper process deletes it there
///   once this one has ended.
///
/// The `outside_path` variant leaves no temporary file in `bin_dir`, so that
/// it can be removed afterwards.
///
/// Source: <https://docs.rs/self-replace/1.5.0/self_replace/fn.self_delete_outside_path.html>
///
/// # Arguments
///
/// * `bin_dir` - The binary's directory
///
/// # Errors
///
/// The I/O error that kept the binary where it is.
fn delete_running_binary(bin_dir: &Path) -> io::Result<()> {
    self_replace::self_delete_outside_path(bin_dir)
}

/// Remove the binary with `delete_binary`, then its directory `bin_dir` if
/// that is empty.
///
/// # Returns
///
/// Whether the directory was removed.
///
/// # Errors
///
/// [`Error::Uninstall`], saying what to do, when the binary could not be
/// removed.
fn remove_binary(
    bin_dir: &Path,
    delete_binary: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<bool> {
    print_line("");
    delete_binary(bin_dir).map_err(|e| {
        Error::Uninstall(format!(
            "Failed to remove the apvm binary: {e}\n\
             \n\
             This can happen if:\n\
             - The binary is in a read-only location\n\
             - You don't have write permission to {}\n\
             \n\
             Try running with elevated permissions (e.g. sudo).",
            bin_dir.display()
        ))
    })?;
    success("Binary removed successfully.");
    Ok(remove_empty_dir(bin_dir))
}

/// Remove the binary's directory unless something else is in it, and return
/// whether it is gone. One that stays is no failure, and is told only in the
/// debug log.
///
/// [`std::fs::remove_dir`] removes an *empty* directory only
/// (<https://doc.rust-lang.org/std/fs/fn.remove_dir.html>).
fn remove_empty_dir(bin_dir: &Path) -> bool {
    match std::fs::remove_dir(bin_dir) {
        Ok(()) => {
            success(&format!("Removed empty directory: {}", bin_dir.display()));
            true
        }
        Err(e) => {
            tracing::debug!("Could not remove bin directory {}: {e}", bin_dir.display());
            false
        }
    }
}

/// Say that apvm is gone, and what the user can do about what stays.
fn show_done() {
    print_line("");
    success(&format!("apvm {} has been uninstalled.", CURRENT_VERSION));
    print_line("");
    for line in PATH_ADVICE {
        print_line(&format!("  {}", dim(line)));
    }
    print_line("");
}

/// Say that the user declined, so nothing was removed.
fn show_cancelled() {
    print_line("");
    info("Uninstall cancelled.");
}

// ─────────────────────────────────────────────────────────────────────────────
// Public API
// ─────────────────────────────────────────────────────────────────────────────

/// The command's `--json` answer, see [`json::reply`].
///
/// # Arguments
///
/// * `skip_confirm` - `--yes`: do not ask
/// * `engine` - The container engine the user chose, if any
/// * `console` - The run's console (`main`'s): the question, and notices for
///   the document
///
/// # Errors
///
/// Those of [`json::reply`].
pub async fn reply(
    skip_confirm: bool,
    engine: Option<Kind>,
    console: &mut Console<'_>,
) -> std::result::Result<Reply, Failure> {
    json::reply(skip_confirm, engine, console).await
}

/// Execute the uninstall command.
///
/// # Arguments
///
/// * `skip_confirm` - If `true`, skip the interactive confirmation prompt
///   (equivalent to the `-y` / `--yes` flag).
/// * `engine` - The container engine the user chose, if any
///
/// # Steps
///
/// 1. Find the running binary and the global skill installations, grouped by
///    physical directory, and ask Docker or Podman for apvm's images
///    ([`plan`])
/// 2. Show what will be removed and what will be kept
/// 3. Ask the user for confirmation (unless `--yes`), on a terminal or a pipe
/// 4. Remove each global skill directory once (non-fatal: a refusal —
///    symlink, stray file, no `SKILL.md` — only warns, the uninstall
///    continues), the binary, and its directory when empty ([`remove`])
///
/// # Errors
///
/// Returns `Error::Uninstall` for all uninstall-specific failures.
pub async fn execute(skip_confirm: bool, engine: Option<Kind>) -> Result<()> {
    let plan = plan(engine).await?;
    show_plan(&plan);
    if !skip_confirm && !confirmed()? {
        show_cancelled();
        return Ok(());
    }
    remove(&plan, delete_running_binary).binary.map(drop)
}

/// Ask [`QUESTION`] on stderr and read the answer from stdin, a terminal or
/// not.
///
/// # Errors
///
/// [`Error::Uninstall`] when the question cannot be written or the answer
/// read.
fn confirmed() -> Result<bool> {
    print_line("");
    confirm(&format!("  {} ", yellow(&format!("? {QUESTION} [y/N]"))))
        .map_err(|e| Error::Uninstall(e.to_string()))
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── resolve_exe_path ─────────────────────────────────────────────────

    #[test]
    fn resolve_exe_path_returns_absolute_path() {
        // std::env::current_exe() should always return an absolute path on
        // all supported platforms (even in test runners).
        // Source: https://doc.rust-lang.org/std/env/fn.current_exe.html
        let path = resolve_exe_path().expect("current_exe should succeed in test");
        assert!(
            path.is_absolute(),
            "Expected absolute path, got: {}",
            path.display()
        );
    }

    #[test]
    fn resolve_exe_path_points_to_existing_file() {
        let path = resolve_exe_path().expect("current_exe should succeed in test");
        assert!(
            path.exists(),
            "Executable path should exist: {}",
            path.display()
        );
    }

    // ── resolve_bin_dir ──────────────────────────────────────────────────

    #[test]
    fn resolve_bin_dir_returns_parent() {
        let exe = PathBuf::from("/home/user/.apvm/bin/apvm");
        let bin = resolve_bin_dir(&exe).unwrap();
        assert_eq!(bin, PathBuf::from("/home/user/.apvm/bin"));
    }

    #[test]
    #[cfg(windows)]
    fn resolve_bin_dir_works_with_windows_paths() {
        // On Windows, Path::parent() correctly splits on backslash.
        // This test only compiles and runs on Windows — on Unix, backslash
        // is a valid filename character, not a separator.
        // Source: https://doc.rust-lang.org/std/path/struct.Path.html#method.parent
        let exe = PathBuf::from("C:\\Users\\alice\\.apvm\\bin\\apvm.exe");
        let bin = resolve_bin_dir(&exe).unwrap();
        assert_eq!(bin, PathBuf::from("C:\\Users\\alice\\.apvm\\bin"));
    }

    #[test]
    fn resolve_bin_dir_errors_on_root_path() {
        // A root-only path has no parent.
        // On Unix "/" has parent None; on Windows "C:\" has parent Some("C:\").
        // We use a synthetic edge case:
        #[cfg(unix)]
        {
            let exe = PathBuf::from("/");
            // parent() of "/" is None on Unix
            // Source: https://doc.rust-lang.org/std/path/struct.Path.html#method.parent
            // "Returns None if the path terminates in a root or prefix, or if it's the empty string."
            let result = resolve_bin_dir(&exe);
            assert!(result.is_err(), "Root path should have no parent on Unix");
        }
    }

    // ── current_version ──────────────────────────────────────────────────

    #[test]
    fn current_version_is_valid_semver() {
        // The compile-time version must always be valid semver.
        let result = semver::Version::parse(CURRENT_VERSION);
        assert!(
            result.is_ok(),
            "CARGO_PKG_VERSION '{}' should be valid semver, got: {:?}",
            CURRENT_VERSION,
            result.err()
        );
    }

    // ── confirm (pure logic) ─────────────────────────────────────────────
    //
    // We cannot unit-test the `confirm()` function directly because it reads
    // from stdin. Instead we test the core logic: trimming + lowercasing + matching.

    #[test]
    fn confirm_logic_accepts_y() {
        let input = "y";
        let answer = input.trim().to_lowercase();
        assert!(answer == "y" || answer == "yes");
    }

    #[test]
    fn confirm_logic_accepts_yes() {
        let input = "  YES  \n";
        let answer = input.trim().to_lowercase();
        assert!(answer == "y" || answer == "yes");
    }

    #[test]
    fn confirm_logic_rejects_empty() {
        let input = "\n";
        let answer = input.trim().to_lowercase();
        assert!(answer != "y" && answer != "yes");
    }

    #[test]
    fn confirm_logic_rejects_n() {
        let input = "n";
        let answer = input.trim().to_lowercase();
        assert!(answer != "y" && answer != "yes");
    }

    #[test]
    fn confirm_logic_rejects_random() {
        let input = "maybe";
        let answer = input.trim().to_lowercase();
        assert!(answer != "y" && answer != "yes");
    }

    #[test]
    fn is_affirmative_accepts_only_y_and_yes() {
        for yes in ["y", "Y", "yes", "YES", "  Yes \n", "y\r\n"] {
            assert!(is_affirmative(yes), "{yes:?} must confirm");
        }
        for no in ["", "\n", "n", "no", "ye", "yess", "y es", "maybe", "1"] {
            assert!(!is_affirmative(no), "{no:?} must not confirm");
        }
    }

    // ── group_by_identity / entry_identity ───────────────────────────────

    /// A global skill of one `(target, path)` entry.
    fn one(target: SkillTarget, dir: &str) -> GlobalSkill {
        GlobalSkill::new(target, PathBuf::from(dir))
    }

    /// Both targets merged into one directory (parent-symlink case).
    fn shared() -> GlobalSkill {
        GlobalSkill {
            first: (SkillTarget::Claude, PathBuf::from(CLAUDE_DIR)),
            also: vec![(SkillTarget::Agents, PathBuf::from(AGENTS_DIR))],
        }
    }

    const CLAUDE_DIR: &str = "/h/.claude/skills/apvm-cli";
    const AGENTS_DIR: &str = "/h/.agents/skills/apvm-cli";

    /// Both targets' detected `(target, path)` pairs.
    fn both_found() -> Vec<(SkillTarget, PathBuf)> {
        vec![
            (SkillTarget::Claude, PathBuf::from(CLAUDE_DIR)),
            (SkillTarget::Agents, PathBuf::from(AGENTS_DIR)),
        ]
    }

    #[test]
    fn group_by_identity_keeps_distinct_entries_apart() {
        let groups = group_by_identity(both_found(), |p| Some(p.to_path_buf()));
        assert_eq!(
            groups,
            [
                one(SkillTarget::Claude, CLAUDE_DIR),
                one(SkillTarget::Agents, AGENTS_DIR)
            ]
        );
    }

    #[test]
    fn group_by_identity_merges_paths_naming_the_same_entry() {
        let groups = group_by_identity(both_found(), |_| Some(PathBuf::from("/same")));
        assert_eq!(groups, [shared()]);
        assert_eq!(
            groups[0].entries().cloned().collect::<Vec<_>>(),
            both_found()
        );
        assert_eq!(groups[0].dir(), Path::new(CLAUDE_DIR));
        assert_eq!(groups[0].labels(), "Claude Code and other agents (.agents)");
    }

    #[test]
    fn group_by_identity_never_merges_unresolvable_paths() {
        assert_eq!(group_by_identity(both_found(), |_| None).len(), 2);
        assert!(group_by_identity(Vec::new(), |_| None).is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn entry_identity_resolves_parent_symlinks_only() {
        let home = tempfile::tempdir().unwrap();
        let claude_skills = home.path().join(".claude/skills");
        std::fs::create_dir_all(claude_skills.join("apvm-cli")).unwrap();
        std::fs::create_dir_all(home.path().join(".agents")).unwrap();
        let claude = claude_skills.join("apvm-cli");

        // Parent symlink: `~/.agents/skills` → `~/.claude/skills` merges.
        std::os::unix::fs::symlink(&claude_skills, home.path().join(".agents/skills")).unwrap();
        let via_parent = home.path().join(".agents/skills/apvm-cli");
        assert_eq!(entry_identity(&via_parent), entry_identity(&claude));
        assert!(entry_identity(&claude).is_some());

        // Leaf symlink: a link named `apvm-cli` stays its own entry.
        let other = home.path().join("other/skills");
        std::fs::create_dir_all(&other).unwrap();
        let leaf = other.join("apvm-cli");
        std::os::unix::fs::symlink(&claude, &leaf).unwrap();
        assert_ne!(entry_identity(&leaf), entry_identity(&claude));

        assert_eq!(entry_identity(&home.path().join("missing/apvm-cli")), None);
    }

    // ── plan_lines ───────────────────────────────────────────────────────

    /// The `Skill  :` rows of the plan for `skills`.
    fn skill_rows_of(skills: &[GlobalSkill]) -> Vec<String> {
        plan_lines(Path::new("/h/.apvm/bin/apvm"), skills, false)
            .into_iter()
            .filter(|l| l.contains("Skill  :"))
            .collect()
    }

    #[test]
    fn plan_lines_without_global_skills_list_only_the_binary() {
        let lines = plan_lines(Path::new("/h/.apvm/bin/apvm"), &[], false);
        assert!(lines.contains(&"    Binary :  /h/.apvm/bin/apvm".to_string()));
        assert!(skill_rows_of(&[]).is_empty());
    }

    #[test]
    fn plan_lines_list_each_found_target() {
        let claude = one(SkillTarget::Claude, CLAUDE_DIR);
        let agents = one(SkillTarget::Agents, AGENTS_DIR);
        let claude_row =
            format!("    Skill  :  {CLAUDE_DIR}  (global agent skill for Claude Code)");
        let agents_row =
            format!("    Skill  :  {AGENTS_DIR}  (global agent skill for other agents (.agents))");

        assert_eq!(
            skill_rows_of(std::slice::from_ref(&claude)),
            std::slice::from_ref(&claude_row)
        );
        assert_eq!(
            skill_rows_of(std::slice::from_ref(&agents)),
            std::slice::from_ref(&agents_row)
        );
        assert_eq!(skill_rows_of(&[claude, agents]), [claude_row, agents_row]);
    }

    #[test]
    fn plan_lines_mark_a_shared_directory() {
        let shared = shared();
        let rows = skill_rows_of(&[shared]);
        assert_eq!(rows.len(), 2);
        assert!(
            rows[1].ends_with(
                "(global agent skill for other agents (.agents); same directory as above)"
            )
        );
    }

    #[test]
    fn plan_lines_keep_both_project_local_targets() {
        let lines = plan_lines(Path::new("/b/apvm"), &[], false);
        assert!(
            lines.contains(
                &"    Skills :  Project-local agent skills \
              (./.claude/skills/apvm-cli, ./.agents/skills/apvm-cli)"
                    .to_string()
            )
        );
        let text = lines.join("\n");
        assert!(text.contains("'apvm skill uninstall'"), "{text}");
        assert!(text.contains("both targets by default"), "{text}");
        assert!(!text.contains("Claude Code skill"), "{text}");
    }

    #[test]
    fn plan_lines_are_plain_unless_styled() {
        let skills = [one(SkillTarget::Claude, CLAUDE_DIR)];
        let plain = plan_lines(Path::new("/b/apvm"), &skills, false).join("\n");
        let styled = plan_lines(Path::new("/b/apvm"), &skills, true).join("\n");
        assert!(!plain.contains('\x1b'));
        assert!(styled.contains('\x1b'));
    }

    // ── removal_message ──────────────────────────────────────────────────

    #[test]
    fn removal_message_names_the_target_and_directory() {
        let claude = one(SkillTarget::Claude, CLAUDE_DIR);
        assert_eq!(
            removal_message(&claude, &Ok(UninstallOutcome::Removed)),
            Some(RemovalMessage::Removed(format!(
                "Removed the global agent skill for Claude Code: {CLAUDE_DIR}"
            )))
        );
        let shared = shared();
        assert_eq!(
            removal_message(&shared, &Ok(UninstallOutcome::Removed)),
            Some(RemovalMessage::Removed(format!(
                "Removed the global agent skill for Claude Code and other agents (.agents): \
                 {CLAUDE_DIR}"
            )))
        );
    }

    #[test]
    fn removal_message_is_silent_when_the_skill_vanished() {
        let agents = one(SkillTarget::Agents, AGENTS_DIR);
        assert_eq!(
            removal_message(&agents, &Ok(UninstallOutcome::NotInstalled)),
            None
        );
    }

    #[test]
    fn removal_message_warns_and_continues_on_error() {
        let agents = one(SkillTarget::Agents, AGENTS_DIR);
        let err = Err(Error::Skill("refused".into()));
        let Some(RemovalMessage::Failed(msg)) = removal_message(&agents, &err) else {
            panic!("expected a failure message");
        };
        assert!(
            msg.contains("global agent skill for other agents (.agents)"),
            "{msg}"
        );
        assert!(msg.contains("refused"), "{msg}");
        assert!(msg.contains("Continuing with the uninstall."), "{msg}");
    }

    // ── removal_messages ─────────────────────────────────────────────────

    #[test]
    fn removal_messages_attempt_every_group_after_a_failure() {
        let skills = [
            one(SkillTarget::Claude, CLAUDE_DIR),
            one(SkillTarget::Agents, AGENTS_DIR),
        ];
        let mut attempted = Vec::new();
        let messages = removal_messages(&skills, |dir| {
            attempted.push(dir.to_path_buf());
            if dir == Path::new(CLAUDE_DIR) {
                Err(Error::Skill("refused".into()))
            } else {
                Ok(UninstallOutcome::Removed)
            }
        });

        assert_eq!(
            attempted,
            [PathBuf::from(CLAUDE_DIR), PathBuf::from(AGENTS_DIR)]
        );
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert!(
            matches!(&messages[0], RemovalMessage::Failed(m) if m.contains("Claude Code")),
            "{messages:?}"
        );
        assert_eq!(
            messages[1],
            RemovalMessage::Removed(format!(
                "Removed the global agent skill for other agents (.agents): {AGENTS_DIR}"
            ))
        );
    }

    #[test]
    fn removal_messages_remove_a_shared_directory_once_and_skip_vanished_ones() {
        let skills = [shared()];
        let mut calls = 0;
        let messages = removal_messages(&skills, |_| {
            calls += 1;
            Ok(UninstallOutcome::NotInstalled)
        });
        assert_eq!(calls, 1);
        assert!(messages.is_empty(), "{messages:?}");
        assert!(removal_messages(&[], |_| Ok(UninstallOutcome::Removed)).is_empty());
    }

    #[test]
    fn confirm_logic_rejects_ye() {
        // Only exact "y" or "yes" should be accepted
        let input = "ye";
        let answer = input.trim().to_lowercase();
        assert!(answer != "y" && answer != "yes");
    }
}

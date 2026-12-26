//! Filesystem operations for the `apvm skill` command.
//!
//! All functions here are pure with respect to their path arguments (no
//! hardcoded locations), so every code path is unit-testable against
//! temporary directories.

use std::fs;
use std::path::{Component, Path, PathBuf};

use apvm_core::error::{Error, Result};

use super::embedded::EmbeddedFile;

// ─────────────────────────────────────────────────────────────────────────────
// Constants
// ─────────────────────────────────────────────────────────────────────────────

/// Name of the skill (and of the directory it is installed into).
pub const SKILL_NAME: &str = "apvm-cli";

/// The one file every valid agent skill must contain.
///
/// Sources: the [Agent Skills specification](https://agentskills.io/specification)
/// (a skill is a directory with a `SKILL.md`); Claude Code
/// (<https://code.claude.com/docs/en/skills>): "The `SKILL.md` contains the
/// main instructions and is required. Other files are optional."
pub const SKILL_MANIFEST: &str = "SKILL.md";

// ─────────────────────────────────────────────────────────────────────────────
// Path helpers
// ─────────────────────────────────────────────────────────────────────────────

/// A place the skill is installed to, named after the agents that read it.
///
/// - [`SkillTarget::Claude`]: `.claude/skills/` — the only location Claude Code reads
///   (<https://code.claude.com/docs/en/skills>: "Personal:
///   `~/.claude/skills/<skill-name>/SKILL.md`; Project:
///   `.claude/skills/<skill-name>/SKILL.md`").
/// - [`SkillTarget::Agents`]: `.agents/skills/` — the vendor-neutral
///   directory read by Codex, OpenCode, Gemini CLI and GitHub Copilot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillTarget {
    /// `.claude/skills/apvm-cli` (Claude Code).
    Claude,
    /// `.agents/skills/apvm-cli` (other agents).
    Agents,
}

impl SkillTarget {
    /// Every target, in the order they are installed, detected and reported
    /// (Claude first).
    pub const ALL: [SkillTarget; 2] = [SkillTarget::Claude, SkillTarget::Agents];

    /// The dot-directory holding this target's `skills/` folder.
    pub const fn dir_name(self) -> &'static str {
        match self {
            SkillTarget::Claude => ".claude",
            SkillTarget::Agents => ".agents",
        }
    }

    /// Its name for scripts: the `--target` value that selects it alone, and
    /// what `--json` calls it.
    pub const fn value(self) -> &'static str {
        match self {
            SkillTarget::Claude => "claude",
            SkillTarget::Agents => "agents",
        }
    }

    /// Human-readable name of the agents reading this target, for output.
    pub const fn label(self) -> &'static str {
        match self {
            SkillTarget::Claude => "Claude Code",
            SkillTarget::Agents => "other agents (.agents)",
        }
    }
}

/// Resolve the skill directory of `target` for a scope:
/// `<home>/<dir_name>/skills/apvm-cli` when `global` (all projects), else
/// `<cwd>/<dir_name>/skills/apvm-cli` (this project only).
///
/// Pure: `cwd` is ignored for global scope, so callers may pass any path
/// (e.g. an empty one) there without having read the current directory.
pub fn resolve_dest_dir(target: SkillTarget, global: bool, home: &Path, cwd: &Path) -> PathBuf {
    let base = if global { home } else { cwd };
    base.join(target.dir_name()).join("skills").join(SKILL_NAME)
}

/// Validate a path that will be joined under a destination directory.
///
/// Rejects anything that could escape the destination: absolute paths, empty
/// paths, and any non-normal component (`..`, `.`, root, or Windows prefix).
/// The embedded file list is compile-time data, so this is defense in depth
/// against a bad edit to that list (a unit test also checks it).
///
/// # Errors
///
/// Returns [`Error::Skill`] when the path is empty, absolute, or contains a
/// non-normal component.
pub fn validate_rel_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(Error::Skill("Skill file has an empty path".to_string()));
    }
    if path.is_absolute() {
        return Err(Error::Skill(format!(
            "Skill file path must be relative, got: {}",
            path.display()
        )));
    }
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(Error::Skill(format!(
                "Skill file path contains an unsafe component ('{}'): {}",
                component.as_os_str().to_string_lossy(),
                path.display()
            )));
        }
    }
    Ok(())
}

/// Walk ancestors of `start` (including `start` itself) looking for a git
/// repository root — a directory containing `.git`.
///
/// `.git` may be a directory (normal repository) or a file (worktrees and
/// submodules use a `gitdir:` pointer file), so plain existence is checked.
/// Source: <https://git-scm.com/docs/gitrepository-layout>
pub fn find_git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Guard shared by every operation that deletes `dest`: refuse any path that
/// does not end in the expected skill directory name, so a caller bug can
/// never point a recursive delete at an arbitrary directory.
fn ensure_skill_dir_name(dest: &Path, action: &str) -> Result<()> {
    if dest.file_name().map(|n| n.to_string_lossy().into_owned()) != Some(SKILL_NAME.to_string()) {
        return Err(Error::Skill(format!(
            "Refusing to {action} {}: expected a directory named '{SKILL_NAME}'",
            dest.display()
        )));
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Installing the skill
// ─────────────────────────────────────────────────────────────────────────────

/// Install `files` into `dest` (the `.../skills/apvm-cli` directory),
/// replacing an existing installation.
///
/// The write is staged: files are first written to a sibling staging
/// directory, then the old entry (if any) is removed and the staging
/// directory is renamed into place. A failure mid-write therefore never
/// leaves a half-written skill at `dest` (the previous copy is only removed
/// once the new one is fully staged).
///
/// Fail-closed on what it replaces (see [`ExistingDest`]): a symlink (live
/// or dangling) is removed as a link — never followed — and replaced by a
/// real copy; a real directory without `SKILL.md` is refused before anything
/// is written, since it may hold someone else's data.
///
/// # Errors
///
/// Returns [`Error::Skill`] when:
/// - `dest` does not end in the expected skill directory name (guard against
///   caller bugs, since the existing `dest` is deleted),
/// - `files` is empty or missing `SKILL.md`,
/// - any relative path fails [`validate_rel_path`],
/// - `dest` is a directory without `SKILL.md` (refused, left untouched),
/// - any filesystem operation fails.
pub fn install_skill_files(dest: &Path, files: &[EmbeddedFile]) -> Result<()> {
    // Guard: this function deletes `dest`, so refuse anything that is not a
    // skill directory of the expected name.
    ensure_skill_dir_name(dest, "install into")?;
    if files.is_empty() {
        return Err(Error::Skill(
            "No skill files to install (empty file set)".to_string(),
        ));
    }
    if !files.iter().any(|f| f.rel_path == SKILL_MANIFEST) {
        return Err(Error::Skill(format!(
            "Skill file set is missing its manifest ({SKILL_MANIFEST}) — refusing to install"
        )));
    }
    for file in files {
        validate_rel_path(Path::new(file.rel_path))?;
    }
    // Preflight: refuse a foreign directory before anything is written
    // (no parent created, no staging). `stage_and_swap` re-checks right
    // before deleting, in case `dest` changed while staging.
    ensure_replaceable(dest, inspect_dest(dest)?)?;

    let parent = dest.parent().ok_or_else(|| {
        Error::Skill(format!(
            "Destination {} has no parent directory",
            dest.display()
        ))
    })?;
    fs::create_dir_all(parent)
        .map_err(|e| Error::Skill(format!("Failed to create {}: {e}", parent.display())))?;

    // Fixed (dot-prefixed) staging name, deliberately: a leftover from a
    // crashed run is swept by the next install instead of accumulating.
    // Two *concurrent* installs of the same destination could race on it,
    // but the loser fails loudly (rename of a vanished directory) and a
    // re-run heals — never silent corruption outside this directory.
    let staging = parent.join(format!(".{SKILL_NAME}.staging"));
    let result = stage_and_swap(&staging, dest, files);
    if result.is_err() {
        // Best-effort cleanup of the staging directory on failure.
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Write `files` into `staging`, then swap `staging` into place at `dest`.
fn stage_and_swap(staging: &Path, dest: &Path, files: &[EmbeddedFile]) -> Result<()> {
    remove_leftover_staging(staging)?;

    for file in files {
        let target = staging.join(file.rel_path);
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)
                .map_err(|e| Error::Skill(format!("Failed to create {}: {e}", dir.display())))?;
        }
        fs::write(&target, file.contents)
            .map_err(|e| Error::Skill(format!("Failed to write {}: {e}", target.display())))?;
    }

    // Remove the previous entry only after the new copy is fully staged,
    // classified afresh: the preflight result may be stale by now.
    remove_existing(dest, inspect_dest(dest)?)?;

    fs::rename(staging, dest).map_err(|e| {
        Error::Skill(format!(
            "Failed to move the staged skill into {}: {e}",
            dest.display()
        ))
    })
}

/// Sweep a leftover `staging` entry from a crashed run, seen with lstat.
///
/// `.apvm-cli.staging` is a name reserved by apvm (dot-prefixed, next to its
/// own skill dir), so a real directory there is ours and is removed even
/// without `SKILL.md` (a partial staging may lack it). A symlink — which
/// apvm never creates — is removed as a link; its target is never touched.
///
/// # Errors
///
/// Returns [`Error::Skill`] when `staging` cannot be inspected or removed.
fn remove_leftover_staging(staging: &Path) -> Result<()> {
    let fail = |e: std::io::Error| {
        Error::Skill(format!(
            "Failed to remove leftover staging directory {}: {e}",
            staging.display()
        ))
    };
    let file_type = match fs::symlink_metadata(staging) {
        Ok(meta) => meta.file_type(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(fail(e)),
    };
    let removed = if file_type.is_symlink() && is_dir_link(&file_type) {
        fs::remove_dir(staging)
    } else if file_type.is_dir() {
        fs::remove_dir_all(staging)
    } else {
        fs::remove_file(staging)
    };
    removed.map_err(fail)
}

/// What occupies an install destination, seen with lstat (the final path
/// component is never followed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExistingDest {
    /// Nothing there.
    Absent,
    /// A symbolic link (live or dangling; on Windows also a junction).
    Symlink {
        /// The link points at a directory (Windows needs `remove_dir`).
        dir_link: bool,
    },
    /// A real directory containing `SKILL.md`: an installed skill.
    Skill,
    /// A real directory without `SKILL.md`: not ours, never deleted.
    ForeignDir,
    /// Anything else (regular file, FIFO, …): a stray entry, replaced.
    Other,
}

/// Classify `dest` with [`fs::symlink_metadata`] (lstat).
///
/// # Errors
///
/// Returns [`Error::Skill`] when `dest` cannot be inspected for a reason
/// other than not existing.
fn inspect_dest(dest: &Path) -> Result<ExistingDest> {
    let meta = match fs::symlink_metadata(dest) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ExistingDest::Absent),
        Err(e) => {
            return Err(Error::Skill(format!(
                "Failed to inspect {}: {e}",
                dest.display()
            )));
        }
    };
    let file_type = meta.file_type();
    Ok(if file_type.is_symlink() {
        ExistingDest::Symlink {
            dir_link: is_dir_link(&file_type),
        }
    } else if !file_type.is_dir() {
        ExistingDest::Other
    } else if dest.join(SKILL_MANIFEST).is_file() {
        ExistingDest::Skill
    } else {
        ExistingDest::ForeignDir
    })
}

/// What occupies a skill directory path, for callers outside this module
/// (`apvm update` decides what it may refresh from it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillDirStatus {
    /// A real directory containing `SKILL.md`: an installed skill.
    Installed,
    /// Nothing there.
    Absent,
    /// A symbolic link (live or dangling), never followed.
    Symlink,
    /// A real directory without `SKILL.md`: not apvm's.
    NoManifest,
    /// A regular file or other non-directory entry.
    NotDirectory,
    /// The entry could not be inspected (e.g. permission denied).
    Uninspectable,
}

/// Classify `dir` with lstat (see [`inspect_dest`]); an inspection error
/// is [`SkillDirStatus::Uninspectable`].
pub fn skill_dir_status(dir: &Path) -> SkillDirStatus {
    match inspect_dest(dir) {
        Ok(ExistingDest::Skill) => SkillDirStatus::Installed,
        Ok(ExistingDest::Absent) => SkillDirStatus::Absent,
        Ok(ExistingDest::Symlink { .. }) => SkillDirStatus::Symlink,
        Ok(ExistingDest::ForeignDir) => SkillDirStatus::NoManifest,
        Ok(ExistingDest::Other) => SkillDirStatus::NotDirectory,
        Err(_) => SkillDirStatus::Uninspectable,
    }
}

/// Whether a symlink's file type is a directory link. Only Windows
/// distinguishes them (they must be removed with `remove_dir`).
#[cfg(windows)]
fn is_dir_link(file_type: &fs::FileType) -> bool {
    use std::os::windows::fs::FileTypeExt;
    file_type.is_symlink_dir()
}

/// Whether a symlink's file type is a directory link: never on Unix, where
/// every link is removed with `unlink`.
#[cfg(not(windows))]
fn is_dir_link(_file_type: &fs::FileType) -> bool {
    false
}

/// Refuse to replace a [`ExistingDest::ForeignDir`]; anything else may go.
///
/// # Errors
///
/// Returns [`Error::Skill`] with a manual-removal hint for a directory
/// without `SKILL.md`.
fn ensure_replaceable(dest: &Path, existing: ExistingDest) -> Result<()> {
    match existing {
        ExistingDest::ForeignDir => Err(foreign_dir_error(dest)),
        _ => Ok(()),
    }
}

/// The refusal for a directory without `SKILL.md` at `dest` (worded like
/// [`uninstall_skill_dir`]'s refusals).
fn foreign_dir_error(dest: &Path) -> Error {
    Error::Skill(format!(
        "{} does not look like an installed skill (no {SKILL_MANIFEST}) — \
         refusing to replace it. Move or delete it manually, then install again.",
        dest.display()
    ))
}

/// Remove the entry at `dest` so the staged copy can be renamed there.
/// A symlink is removed as a link (its target is never touched).
///
/// # Errors
///
/// Returns [`Error::Skill`] for a foreign directory ([`foreign_dir_error`]),
/// a `dest` not named like the skill, or a failed removal.
fn remove_existing(dest: &Path, existing: ExistingDest) -> Result<()> {
    ensure_skill_dir_name(dest, "replace")?;
    let removed = match existing {
        ExistingDest::Absent => return Ok(()),
        ExistingDest::ForeignDir => return Err(foreign_dir_error(dest)),
        ExistingDest::Symlink { dir_link: true } => fs::remove_dir(dest),
        ExistingDest::Symlink { dir_link: false } | ExistingDest::Other => fs::remove_file(dest),
        ExistingDest::Skill => fs::remove_dir_all(dest),
    };
    removed.map_err(|e| {
        Error::Skill(format!(
            "Failed to remove the existing entry at {}: {e}",
            dest.display()
        ))
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Uninstalling the skill
// ─────────────────────────────────────────────────────────────────────────────

/// Result of an uninstall attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UninstallOutcome {
    /// The skill directory existed and was removed.
    Removed,
    /// Nothing exists at the destination — already uninstalled.
    NotInstalled,
}

impl UninstallOutcome {
    /// Its name for scripts, in `--json`.
    pub const fn name(self) -> &'static str {
        match self {
            UninstallOutcome::Removed => "removed",
            UninstallOutcome::NotInstalled => "not_installed",
        }
    }
}

/// Remove the skill installation at `dest` (the `.../skills/apvm-cli`
/// directory), and **only** it — parent directories (`skills/`, `.claude/`)
/// and sibling skills are never touched, even when they end up empty.
///
/// Deletion is held to stricter checks than replacement: the path must be a
/// real directory (not a symlink, not a stray file) that actually looks like
/// an installed skill (contains `SKILL.md`). Anything else is refused with a
/// pointer to remove it manually, so a recursive delete can never hit
/// unexpected content.
///
/// # Returns
///
/// - [`UninstallOutcome::Removed`] — the installation was deleted
/// - [`UninstallOutcome::NotInstalled`] — nothing exists at `dest`
///   (idempotent: the desired state is already reached)
///
/// # Errors
///
/// Returns [`Error::Skill`] when:
/// - `dest` does not end in the expected skill directory name (guard against
///   caller bugs),
/// - `dest` is a symlink or not a directory,
/// - `dest` is a directory without a `SKILL.md`,
/// - the removal itself fails.
pub fn uninstall_skill_dir(dest: &Path) -> Result<UninstallOutcome> {
    ensure_skill_dir_name(dest, "remove")?;

    // symlink_metadata (lstat) sees the entry itself: unlike `exists()` it
    // reports dangling symlinks, and unlike `metadata()` it does not follow
    // links — so a symlinked `dest` is detected instead of traversed.
    // Source: https://doc.rust-lang.org/std/fs/fn.symlink_metadata.html
    let meta = match fs::symlink_metadata(dest) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(UninstallOutcome::NotInstalled);
        }
        Err(e) => {
            return Err(Error::Skill(format!(
                "Failed to inspect {}: {e}",
                dest.display()
            )));
        }
    };

    if meta.file_type().is_symlink() {
        return Err(Error::Skill(format!(
            "{} is a symbolic link — refusing to remove it. \
             Delete it manually if it should go away.",
            dest.display()
        )));
    }
    if !meta.is_dir() {
        return Err(Error::Skill(format!(
            "{} exists but is not a directory — refusing to remove it. \
             Delete it manually if it should go away.",
            dest.display()
        )));
    }
    if !dest.join(SKILL_MANIFEST).is_file() {
        return Err(Error::Skill(format!(
            "{} does not look like an installed skill (no {SKILL_MANIFEST}) — \
             refusing to remove it. Delete it manually if it should go away.",
            dest.display()
        )));
    }

    fs::remove_dir_all(dest)
        .map_err(|e| Error::Skill(format!("Failed to remove {}: {e}", dest.display())))?;
    Ok(UninstallOutcome::Removed)
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A small skill file set with a manifest and one nested reference.
    const SAMPLE_FILES: &[EmbeddedFile] = &[
        EmbeddedFile {
            rel_path: "SKILL.md",
            contents: "---\nname: apvm-cli\n---\nbody",
        },
        EmbeddedFile {
            rel_path: "references/git-refs.md",
            contents: "# refs",
        },
    ];

    // ── resolve_dest_dir ─────────────────────────────────────────────────

    #[test]
    fn resolve_dest_dir_global_uses_home() {
        let dest = resolve_dest_dir(
            SkillTarget::Claude,
            true,
            Path::new("/home/u"),
            Path::new("/proj"),
        );
        assert_eq!(dest, PathBuf::from("/home/u/.claude/skills/apvm-cli"));
    }

    #[test]
    fn resolve_dest_dir_local_uses_cwd() {
        let dest = resolve_dest_dir(
            SkillTarget::Claude,
            false,
            Path::new("/home/u"),
            Path::new("/proj"),
        );
        assert_eq!(dest, PathBuf::from("/proj/.claude/skills/apvm-cli"));
    }

    #[test]
    fn resolve_dest_dir_agents_target_per_scope() {
        let home = Path::new("/home/u");
        let cwd = Path::new("/proj");
        assert_eq!(
            resolve_dest_dir(SkillTarget::Agents, true, home, cwd),
            PathBuf::from("/home/u/.agents/skills/apvm-cli")
        );
        assert_eq!(
            resolve_dest_dir(SkillTarget::Agents, false, home, cwd),
            PathBuf::from("/proj/.agents/skills/apvm-cli")
        );
    }

    #[test]
    fn resolve_dest_dir_global_ignores_the_cwd() {
        // Callers pass an empty cwd for global scope (never read).
        for target in SkillTarget::ALL {
            assert_eq!(
                resolve_dest_dir(target, true, Path::new("/home/u"), Path::new("")),
                resolve_dest_dir(target, true, Path::new("/home/u"), Path::new("/proj"))
            );
        }
    }

    // ── SkillTarget ──────────────────────────────────────────────────────

    #[test]
    fn skill_target_all_lists_claude_first_then_agents() {
        assert_eq!(SkillTarget::ALL, [SkillTarget::Claude, SkillTarget::Agents]);
    }

    #[test]
    fn skill_target_dir_names_and_labels() {
        assert_eq!(SkillTarget::Claude.dir_name(), ".claude");
        assert_eq!(SkillTarget::Agents.dir_name(), ".agents");
        assert_eq!(SkillTarget::Claude.label(), "Claude Code");
        assert_eq!(SkillTarget::Agents.label(), "other agents (.agents)");
    }

    // ── validate_rel_path ────────────────────────────────────────────────

    #[test]
    fn validate_rel_path_accepts_plain_file() {
        assert!(validate_rel_path(Path::new("SKILL.md")).is_ok());
    }

    #[test]
    fn validate_rel_path_accepts_nested_file() {
        assert!(validate_rel_path(Path::new("references/git-refs.md")).is_ok());
    }

    #[test]
    fn validate_rel_path_rejects_empty() {
        assert!(validate_rel_path(Path::new("")).is_err());
    }

    #[test]
    fn validate_rel_path_rejects_absolute() {
        #[cfg(unix)]
        assert!(validate_rel_path(Path::new("/etc/passwd")).is_err());
        #[cfg(windows)]
        assert!(validate_rel_path(Path::new("C:\\Windows\\a.md")).is_err());
    }

    #[test]
    fn validate_rel_path_rejects_parent_traversal() {
        assert!(validate_rel_path(Path::new("../escape.md")).is_err());
        assert!(validate_rel_path(Path::new("references/../../escape.md")).is_err());
    }

    #[test]
    fn validate_rel_path_rejects_current_dir_component() {
        assert!(validate_rel_path(Path::new("./SKILL.md")).is_err());
    }

    // ── find_git_root ────────────────────────────────────────────────────

    #[test]
    fn find_git_root_detects_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let nested = repo.join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        let found = find_git_root(&nested).unwrap();
        assert_eq!(found, repo);
    }

    #[test]
    fn find_git_root_detects_git_file() {
        // Worktrees and submodules use a `.git` *file* with a gitdir pointer.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("worktree");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join(".git"), "gitdir: /elsewhere").unwrap();

        let found = find_git_root(&repo).unwrap();
        assert_eq!(found, repo);
    }

    #[test]
    fn find_git_root_none_outside_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plain");
        std::fs::create_dir_all(&dir).unwrap();
        // The temp dir itself lives outside any repo; system temp roots are
        // never git repositories.
        assert!(find_git_root(&dir).is_none());
    }

    // ── install_skill_files ──────────────────────────────────────────────

    #[test]
    fn install_creates_full_path_and_writes_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(".claude/skills").join(SKILL_NAME);

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_eq!(
            std::fs::read_to_string(dest.join(SKILL_MANIFEST)).unwrap(),
            SAMPLE_FILES[0].contents
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("references/git-refs.md")).unwrap(),
            "# refs"
        );
    }

    #[test]
    fn install_replaces_existing_installation() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("stale.md"), "old").unwrap();
        std::fs::write(dest.join(SKILL_MANIFEST), "old manifest").unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        // Stale files are gone, new content is in place.
        assert!(!dest.join("stale.md").exists());
        assert_eq!(
            std::fs::read_to_string(dest.join(SKILL_MANIFEST)).unwrap(),
            SAMPLE_FILES[0].contents
        );
    }

    #[test]
    fn install_removes_leftover_staging_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("skills").join(SKILL_NAME);
        let staging = tmp.path().join("skills").join(".apvm-cli.staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("leftover"), "x").unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert!(!staging.exists());
        assert!(dest.join(SKILL_MANIFEST).exists());
    }

    #[test]
    fn install_rejects_unexpected_directory_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("not-the-skill");
        let result = install_skill_files(&dest, SAMPLE_FILES);
        assert!(result.is_err());
        assert!(!dest.exists());
    }

    #[test]
    fn install_rejects_empty_file_set() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        assert!(install_skill_files(&dest, &[]).is_err());
    }

    #[test]
    fn install_rejects_missing_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        let files = &[EmbeddedFile {
            rel_path: "references/git-refs.md",
            contents: "# refs",
        }];
        assert!(install_skill_files(&dest, files).is_err());
        assert!(!dest.exists());
    }

    #[test]
    fn install_rejects_traversal_paths_and_leaves_no_trace() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("inner").join(SKILL_NAME);
        let files = &[
            SAMPLE_FILES[0],
            SAMPLE_FILES[1],
            EmbeddedFile {
                rel_path: "../escape.md",
                contents: "evil",
            },
        ];

        assert!(install_skill_files(&dest, files).is_err());
        assert!(!dest.exists());
        assert!(!tmp.path().join("inner/escape.md").exists());
        assert!(!tmp.path().join("escape.md").exists());
    }

    #[test]
    fn install_replaces_stray_file_at_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let dest = skills.join(SKILL_NAME);
        std::fs::write(&dest, "a stray file, not a directory").unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();
        assert!(dest.is_dir());
        assert!(dest.join(SKILL_MANIFEST).exists());
    }

    // ── install_skill_files: what it replaces (fail-closed) ─────────────

    /// Staging directory used for an install into `skills/apvm-cli`.
    fn staging_of(dest: &Path) -> PathBuf {
        dest.with_file_name(format!(".{SKILL_NAME}.staging"))
    }

    /// Assert `dest` is a real directory (not a link) holding `SAMPLE_FILES`.
    fn assert_real_sample_copy(dest: &Path) {
        let meta = std::fs::symlink_metadata(dest).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink(), "{dest:?}");
        for file in SAMPLE_FILES {
            assert_eq!(
                std::fs::read_to_string(dest.join(file.rel_path)).unwrap(),
                file.contents
            );
        }
    }

    #[test]
    fn install_refuses_directory_without_manifest_and_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(dest.join("nested")).unwrap();
        std::fs::write(dest.join("notes.md"), "user data").unwrap();
        std::fs::write(dest.join("nested/deep.txt"), "more").unwrap();

        let err = install_skill_files(&dest, SAMPLE_FILES)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("does not look like an installed skill") && err.contains("manually"),
            "unexpected error: {err}"
        );
        // Byte-intact, nothing added, no staging left behind.
        assert_eq!(
            std::fs::read_to_string(dest.join("notes.md")).unwrap(),
            "user data"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("nested/deep.txt")).unwrap(),
            "more"
        );
        let mut entries: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, ["nested", "notes.md"]);
        assert!(!staging_of(&dest).exists());
    }

    #[test]
    fn install_refusal_does_not_sweep_a_leftover_staging_directory() {
        // Refused before staging: not even our own leftover is touched.
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(&dest).unwrap();
        let staging = staging_of(&dest);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("leftover"), "x").unwrap();

        assert!(install_skill_files(&dest, SAMPLE_FILES).is_err());
        assert!(staging.join("leftover").is_file());
    }

    #[test]
    fn install_replaces_directory_with_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(dest.join("references")).unwrap();
        std::fs::write(dest.join(SKILL_MANIFEST), "old").unwrap();
        std::fs::write(dest.join("references/obsolete.md"), "old").unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert!(!dest.join("references/obsolete.md").exists());
        assert!(!staging_of(&dest).exists());
    }

    #[test]
    fn install_both_targets_leaves_no_staging_directory() {
        let home = tempfile::tempdir().unwrap();
        for target in SkillTarget::ALL {
            let dest = resolve_dest_dir(target, true, home.path(), Path::new(""));
            install_skill_files(&dest, SAMPLE_FILES).unwrap();
        }
        for target in SkillTarget::ALL {
            let dest = resolve_dest_dir(target, true, home.path(), Path::new(""));
            assert_real_sample_copy(&dest);
            let skills = dest.parent().unwrap();
            let names: Vec<_> = std::fs::read_dir(skills)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(names, [SKILL_NAME], "only the skill in {skills:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn install_replaces_dangling_symlink_with_real_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let dest = skills.join(SKILL_NAME);
        std::os::unix::fs::symlink(tmp.path().join("gone"), &dest).unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert!(
            !tmp.path().join("gone").exists(),
            "link target never created"
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_replaces_link_to_directory_and_leaves_its_target_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(SKILL_MANIFEST), "theirs").unwrap();
        std::fs::write(target.join("data.txt"), "keep me").unwrap();
        let skills = tmp.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let dest = skills.join(SKILL_NAME);
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert_eq!(
            std::fs::read_to_string(target.join(SKILL_MANIFEST)).unwrap(),
            "theirs"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("data.txt")).unwrap(),
            "keep me"
        );
        assert!(!target.join("references").exists());
    }

    #[cfg(unix)]
    #[test]
    fn install_replaces_link_to_directory_without_manifest() {
        // The link itself is replaced; the foreign-dir refusal applies only
        // to a real directory at `dest`, never to a link's target.
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("data.txt"), "keep me").unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert_eq!(
            std::fs::read_to_string(target.join("data.txt")).unwrap(),
            "keep me"
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_replaces_link_to_file_and_leaves_its_target_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("a-file");
        std::fs::write(&target, "keep me").unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
    }

    #[cfg(unix)]
    #[test]
    fn install_both_targets_through_a_symlinked_agents_skills_dir() {
        // `<home>/.agents/skills` -> `<home>/.claude/skills`: both targets
        // are the same directory; installing one after the other must still
        // end with exactly one valid copy.
        let home = tempfile::tempdir().unwrap();
        let claude_skills = home.path().join(".claude/skills");
        std::fs::create_dir_all(&claude_skills).unwrap();
        std::fs::create_dir_all(home.path().join(".agents")).unwrap();
        std::os::unix::fs::symlink(&claude_skills, home.path().join(".agents/skills")).unwrap();

        for target in SkillTarget::ALL {
            let dest = resolve_dest_dir(target, true, home.path(), Path::new(""));
            install_skill_files(&dest, SAMPLE_FILES).unwrap();
        }

        let dest = resolve_dest_dir(SkillTarget::Claude, true, home.path(), Path::new(""));
        assert_real_sample_copy(&dest);
        let names: Vec<_> = std::fs::read_dir(&claude_skills)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [SKILL_NAME]);
        assert!(
            std::fs::symlink_metadata(home.path().join(".agents/skills"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_removes_a_symlinked_staging_entry_without_following_it() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("elsewhere");
        std::fs::create_dir_all(target.join("sub")).unwrap();
        std::fs::write(target.join("data.txt"), "keep me").unwrap();
        std::fs::write(target.join("sub/more.txt"), "keep too").unwrap();
        let skills = tmp.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let dest = skills.join(SKILL_NAME);
        let staging = staging_of(&dest);
        std::os::unix::fs::symlink(&target, &staging).unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert!(std::fs::symlink_metadata(&staging).is_err(), "link removed");
        assert_eq!(
            std::fs::read_to_string(target.join("data.txt")).unwrap(),
            "keep me"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("sub/more.txt")).unwrap(),
            "keep too"
        );
        assert!(
            !target.join(SKILL_MANIFEST).exists(),
            "nothing staged into the target"
        );
    }

    #[test]
    fn install_removes_a_stray_file_at_the_staging_path() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(staging_of(&dest), "stray").unwrap();

        install_skill_files(&dest, SAMPLE_FILES).unwrap();

        assert_real_sample_copy(&dest);
        assert!(!staging_of(&dest).exists());
    }

    #[test]
    fn inspect_dest_classifies_each_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let absent = tmp.path().join("absent");
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let skill = tmp.path().join("skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join(SKILL_MANIFEST), "m").unwrap();
        let foreign = tmp.path().join("foreign");
        std::fs::create_dir_all(&foreign).unwrap();

        assert_eq!(inspect_dest(&absent).unwrap(), ExistingDest::Absent);
        assert_eq!(inspect_dest(&file).unwrap(), ExistingDest::Other);
        assert_eq!(inspect_dest(&skill).unwrap(), ExistingDest::Skill);
        assert_eq!(inspect_dest(&foreign).unwrap(), ExistingDest::ForeignDir);
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&skill, &link).unwrap();
            assert_eq!(
                inspect_dest(&link).unwrap(),
                ExistingDest::Symlink { dir_link: false }
            );
        }
    }

    #[test]
    fn skill_dir_status_classifies_each_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let skill = tmp.path().join("skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join(SKILL_MANIFEST), "m").unwrap();
        let foreign = tmp.path().join("foreign");
        std::fs::create_dir_all(&foreign).unwrap();
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(skill_dir_status(&skill), SkillDirStatus::Installed);
        assert_eq!(skill_dir_status(&foreign), SkillDirStatus::NoManifest);
        assert_eq!(skill_dir_status(&file), SkillDirStatus::NotDirectory);
        assert_eq!(
            skill_dir_status(&tmp.path().join("absent")),
            SkillDirStatus::Absent
        );
        #[cfg(unix)]
        {
            // A link to a real skill is still a link: never followed.
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&skill, &link).unwrap();
            assert_eq!(skill_dir_status(&link), SkillDirStatus::Symlink);
            let dangling = tmp.path().join("dangling");
            std::os::unix::fs::symlink(tmp.path().join("gone"), &dangling).unwrap();
            assert_eq!(skill_dir_status(&dangling), SkillDirStatus::Symlink);
        }
    }

    #[test]
    fn remove_existing_refuses_foreign_dir_and_wrong_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        std::fs::create_dir_all(&dest).unwrap();
        assert!(remove_existing(&dest, ExistingDest::ForeignDir).is_err());
        assert!(dest.is_dir());

        let other = tmp.path().join("not-the-skill");
        std::fs::write(&other, "x").unwrap();
        assert!(remove_existing(&other, ExistingDest::Other).is_err());
        assert!(other.is_file());
    }

    // ── uninstall_skill_dir ──────────────────────────────────────────────

    /// Create an installed skill at `<root>/.claude/skills/apvm-cli` and
    /// return its path.
    fn install_sample(root: &Path) -> PathBuf {
        let dest = root.join(".claude/skills").join(SKILL_NAME);
        install_skill_files(&dest, SAMPLE_FILES).unwrap();
        dest
    }

    #[test]
    fn uninstall_removes_installed_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = install_sample(tmp.path());

        let outcome = uninstall_skill_dir(&dest).unwrap();

        assert_eq!(outcome, UninstallOutcome::Removed);
        assert!(!dest.exists());
    }

    #[test]
    fn uninstall_keeps_parent_directories() {
        // Only the skill goes — `.claude/` and `skills/` stay, even empty.
        let tmp = tempfile::tempdir().unwrap();
        let dest = install_sample(tmp.path());

        uninstall_skill_dir(&dest).unwrap();

        assert!(tmp.path().join(".claude/skills").is_dir());
        assert!(tmp.path().join(".claude").is_dir());
    }

    #[test]
    fn uninstall_keeps_sibling_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = install_sample(tmp.path());
        let sibling = tmp.path().join(".claude/skills/other-skill");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("SKILL.md"), "other").unwrap();

        uninstall_skill_dir(&dest).unwrap();

        assert!(!dest.exists());
        assert!(sibling.join("SKILL.md").is_file());
    }

    #[test]
    fn uninstall_reports_not_installed_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(".claude/skills").join(SKILL_NAME);

        let outcome = uninstall_skill_dir(&dest).unwrap();

        assert_eq!(outcome, UninstallOutcome::NotInstalled);
    }

    #[test]
    fn uninstall_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = install_sample(tmp.path());

        assert_eq!(
            uninstall_skill_dir(&dest).unwrap(),
            UninstallOutcome::Removed
        );
        assert_eq!(
            uninstall_skill_dir(&dest).unwrap(),
            UninstallOutcome::NotInstalled
        );
    }

    #[test]
    fn uninstall_rejects_unexpected_directory_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("not-the-skill");
        std::fs::create_dir_all(&dest).unwrap();

        assert!(uninstall_skill_dir(&dest).is_err());
        assert!(dest.exists());
    }

    #[test]
    fn uninstall_refuses_stray_file() {
        let tmp = tempfile::tempdir().unwrap();
        let skills = tmp.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let dest = skills.join(SKILL_NAME);
        std::fs::write(&dest, "a stray file, not a directory").unwrap();

        let err = uninstall_skill_dir(&dest).unwrap_err().to_string();
        assert!(err.contains("not a directory"), "unexpected error: {err}");
        assert!(dest.exists());
    }

    #[test]
    fn uninstall_refuses_directory_without_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("something-else.md"), "x").unwrap();

        let err = uninstall_skill_dir(&dest).unwrap_err().to_string();
        assert!(
            err.contains("does not look like an installed skill"),
            "unexpected error: {err}"
        );
        assert!(dest.join("something-else.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_refuses_symlinked_destination() {
        // A symlink at the destination must never be followed and deleted
        // through — the link target stays intact.
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("real-dir");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(SKILL_MANIFEST), "manifest").unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        let err = uninstall_skill_dir(&dest).unwrap_err().to_string();
        assert!(err.contains("symbolic link"), "unexpected error: {err}");
        assert!(target.join(SKILL_MANIFEST).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_refuses_dangling_symlink() {
        // `exists()` would report false for a dangling link; lstat-based
        // detection still refuses instead of claiming "not installed".
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(SKILL_NAME);
        std::os::unix::fs::symlink(tmp.path().join("gone"), &dest).unwrap();

        let err = uninstall_skill_dir(&dest).unwrap_err().to_string();
        assert!(err.contains("symbolic link"), "unexpected error: {err}");
    }

    #[test]
    fn install_accepts_the_real_embedded_skill() {
        // End-to-end over the actual compile-time data.
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join(SKILL_NAME);

        install_skill_files(&dest, super::super::embedded::SKILL_FILES).unwrap();

        assert!(dest.join(SKILL_MANIFEST).is_file());
        for file in super::super::embedded::SKILL_FILES {
            assert_eq!(
                std::fs::read_to_string(dest.join(file.rel_path)).unwrap(),
                file.contents
            );
        }
    }
}

//! `git` commands isolated from the caller's repository.
//!
//! Git exports variables such as `GIT_DIR` to the processes it starts: hooks,
//! `git rebase --exec`, aliases, and every program they run. A `git` spawned
//! by apvm under such a parent would act on the parent's repository instead of
//! the one apvm passes in its working directory. In a linked worktree the
//! exported `GIT_DIR` is absolute, so a clone or commit meant for a temporary
//! repository lands in the caller's repository.
//!
//! Every `git` apvm runs is therefore built here, with the repository-location
//! variables removed; the commands of a build, which may run git, lose them too
//! ([`isolate`]). The list is the location subset of
//! `git rev-parse --local-env-vars`: the variables Git itself drops when it
//! switches to another repository. `GIT_CONFIG_PARAMETERS` and
//! `GIT_CONFIG_COUNT` are kept on purpose: they carry configuration a caller
//! sets deliberately (e.g. CI injecting an `insteadOf` URL rewrite), not a
//! repository location.

/// The variables through which a parent `git` points its children at its own
/// repository; [`command`] removes all of them.
pub const REPOSITORY_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
];

/// Removes [`REPOSITORY_ENV_VARS`] from `cmd`'s environment, whether inherited
/// or set on the command.
///
/// # Arguments
/// * `cmd` - The command to isolate.
///
/// # Returns
/// `cmd`, for chaining.
pub fn isolate(cmd: &mut std::process::Command) -> &mut std::process::Command {
    for var in REPOSITORY_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// A `git` command isolated from the caller's repository (see the module
/// docs). Callers set the repository through `current_dir` or arguments.
///
/// # Returns
/// A `std::process::Command` for `git` with [`REPOSITORY_ENV_VARS`] removed.
pub fn command() -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    isolate(&mut cmd);
    cmd
}

/// The async (tokio) form of [`command`], used by apvm's own git operations.
/// It comes from [`crate::process::command`], so run with
/// [`crate::process::output`] a cancelled operation also stops git's whole
/// process tree.
///
/// # Returns
/// A `tokio::process::Command` for `git` with [`REPOSITORY_ENV_VARS`] removed
/// and `kill_on_drop` set.
pub(crate) fn tokio_command() -> tokio::process::Command {
    let mut cmd = crate::process::command("git");
    isolate(cmd.as_std_mut());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    /// Initializes an empty repository in a fresh temp dir.
    fn init_repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let out = command()
            .args(["init", "--quiet"])
            .current_dir(dir.path())
            .output()
            .expect("git must be runnable in tests");
        assert!(
            out.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        dir
    }

    /// Runs `git rev-parse --absolute-git-dir` in `dir` with `GIT_DIR` set to
    /// `decoy` on the command, isolated or not; returns the reported git dir,
    /// canonicalized so it compares equal to [`std::fs::canonicalize`] output
    /// (git on Windows prints `C:/…/.git`, canonicalize yields `\\?\C:\…\.git`).
    fn git_dir_seen(dir: &Path, decoy: &Path, isolated: bool) -> PathBuf {
        let mut cmd = std::process::Command::new("git");
        cmd.env("GIT_DIR", decoy.join(".git"))
            .env("GIT_INDEX_FILE", decoy.join(".git/index"))
            .args(["rev-parse", "--absolute-git-dir"])
            .current_dir(dir);
        if isolated {
            isolate(&mut cmd);
        }
        let out = cmd.output().expect("git must be runnable in tests");
        assert!(
            out.status.success(),
            "rev-parse failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let reported = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        std::fs::canonicalize(&reported).expect("git reports an existing git dir")
    }

    #[test]
    fn command_removes_every_repository_variable() {
        let cmd = command();
        let removed: Vec<&OsStr> = cmd
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key)
            .collect();
        for var in REPOSITORY_ENV_VARS {
            assert!(removed.contains(&OsStr::new(var)), "{var} is not removed");
        }
        assert_eq!(cmd.get_program(), "git");
    }

    /// A git that names one we do not know has a new way to its caller's
    /// repository: add it to [`REPOSITORY_ENV_VARS`], or here with the reason.
    /// An older git, which names fewer, is fine.
    #[test]
    fn every_variable_git_calls_local_is_removed_or_kept_on_purpose() {
        let kept = [
            // Configuration, see the module docs.
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            // Before git 2.40, for its own submodule commands: text shown
            // before paths, not a place.
            "GIT_INTERNAL_SUPER_PREFIX",
        ];
        let out = command()
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .expect("git must be runnable in tests");
        let names = String::from_utf8_lossy(&out.stdout);
        assert!(names.contains("GIT_DIR"), "no list: {out:?}");
        for name in names.lines().filter(|name| !kept.contains(name)) {
            assert!(REPOSITORY_ENV_VARS.contains(&name), "{name} is unknown");
        }
    }

    #[test]
    fn deliberate_config_injection_is_kept() {
        assert!(!REPOSITORY_ENV_VARS.contains(&"GIT_CONFIG_PARAMETERS"));
        assert!(!REPOSITORY_ENV_VARS.contains(&"GIT_CONFIG_COUNT"));
    }

    #[test]
    fn isolated_git_works_on_its_own_repository_despite_a_foreign_git_dir() {
        let target = init_repo();
        let decoy = init_repo();
        let target_git_dir = std::fs::canonicalize(target.path().join(".git")).expect("canonical");
        let decoy_git_dir = std::fs::canonicalize(decoy.path().join(".git")).expect("canonical");

        // Control: without isolation, the foreign GIT_DIR wins (the bug).
        assert_eq!(
            git_dir_seen(target.path(), decoy.path(), false),
            decoy_git_dir
        );
        // With isolation, git uses the repository of its working directory.
        assert_eq!(
            git_dir_seen(target.path(), decoy.path(), true),
            target_git_dir
        );
    }

    #[tokio::test]
    async fn tokio_command_is_isolated_too() {
        let cmd = tokio_command();
        let removed: Vec<&OsStr> = cmd
            .as_std()
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key)
            .collect();
        for var in REPOSITORY_ENV_VARS {
            assert!(removed.contains(&OsStr::new(var)), "{var} is not removed");
        }
    }

    #[tokio::test]
    async fn tokio_command_is_built_for_cancellable_runs() {
        let cmd = tokio_command();
        assert_eq!(cmd.as_std().get_program(), OsStr::new("git"));
        assert!(
            cmd.get_kill_on_drop(),
            "not built by crate::process::command"
        );
    }
}

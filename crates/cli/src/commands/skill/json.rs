//! The `--json` answers of `apvm skill`.
//!
//! Made from what [`install`] and [`uninstall`] return: they run as for the
//! text output, stderr included. A target that failed does not hide the
//! others: the document lists them all, with `"ok": false`.

use serde::Serialize;

use super::embedded::{self, EmbeddedFile};
use super::{
    CURRENT_VERSION, INSTALL, Installed, PICKED_UP, REMOVE, SkillAction, TargetResult,
    TargetResults, UninstallOutcome, install, uninstall,
};
use crate::commands::inventory::{Console, Failure, HINT};
use crate::commands::json::Reply;

/// Code of a failure of the command, and of a target. The second is never in
/// a document: that of the command lists the targets.
const SKILL_FAILED: &str = "skill_failed";

/// Kind of the notice about a project that is not in a git repository.
const OUTSIDE_GIT: &str = "outside_git";

/// The document of `skill install`.
#[derive(Serialize)]
struct InstallDocument {
    /// Whether every target was installed.
    ok: bool,
    /// Where: [`scope`].
    scope: &'static str,
    /// The version of apvm, and so of the skill.
    version: &'static str,
    /// The files of the skill, the same for every target.
    files: Vec<File>,
    /// What was done, target by target.
    targets: Vec<Target>,
}

/// The document of `skill uninstall`.
#[derive(Serialize)]
struct UninstallDocument {
    /// Whether the skill is gone from every target.
    ok: bool,
    /// Where: [`scope`].
    scope: &'static str,
    /// What was done, target by target.
    targets: Vec<Target>,
}

/// A file of the skill.
#[derive(Serialize)]
struct File {
    /// Its path in the skill's directory, with `/`.
    path: &'static str,
    /// Its size.
    bytes: usize,
}

/// What was done to one target.
#[derive(Serialize)]
struct Target {
    /// Its `--target` value.
    target: &'static str,
    /// The skill's directory.
    path: String,
    /// `failed`, or what the action did.
    outcome: &'static str,
    /// Why it failed; `null` when it did not.
    error: Option<String>,
}

impl From<&EmbeddedFile> for File {
    /// The view of `file`.
    fn from(file: &EmbeddedFile) -> Self {
        Self {
            path: file.rel_path,
            bytes: file.contents.len(),
        }
    }
}

impl Target {
    /// The view of `done`.
    ///
    /// # Arguments
    ///
    /// * `done` - What the action did to a target
    /// * `outcome` - The name of what it did, when it did not fail
    fn new<T>(done: &TargetResult<T>, outcome: impl Fn(&T) -> &'static str) -> Self {
        let TargetResult {
            target,
            dest,
            result,
        } = done;
        Self {
            target: target.value(),
            path: dest.display().to_string(),
            outcome: result.as_ref().map_or("failed", outcome),
            error: result.as_ref().err().map(ToString::to_string),
        }
    }

    /// The views of all of `results`, see [`Self::new`].
    fn all<T>(results: &TargetResults<T>, outcome: impl Fn(&T) -> &'static str) -> Vec<Self> {
        results
            .0
            .iter()
            .map(|done| Self::new(done, &outcome))
            .collect()
    }
}

/// The `--json` answer of `skill` with `action`.
///
/// # Arguments
///
/// * `action` - The subcommand
/// * `verbose` - `--verbose`: list the embedded files on stderr too
/// * `console` - The run's console: the notices
///
/// # Errors
///
/// [`Failure::Command`] (`skill_failed`) when the skill directories cannot
/// be told (the current directory is gone).
pub fn reply(
    action: &SkillAction,
    verbose: bool,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let failed = |error| Failure::command(error, SKILL_FAILED);
    match *action {
        SkillAction::Install { global, target } => {
            let installed = install(global, target.targets(), verbose).map_err(failed)?;
            installed_reply(global, &installed, console)
        }
        SkillAction::Uninstall { global, target } => {
            let results = uninstall(global, target.targets()).map_err(failed)?;
            uninstalled_reply(global, &results)
        }
    }
}

/// The answer of an install, once done. What stderr said besides the
/// document's fields becomes a notice.
///
/// # Errors
///
/// Those of [`Reply::document`].
fn installed_reply(
    global: bool,
    installed: &Installed,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let Installed {
        results,
        outside_git,
    } = installed;
    if let Some(warning) = outside_git {
        console.note(OUTSIDE_GIT, warning);
    }
    if results.any_succeeded() {
        console.note(HINT, PICKED_UP);
    }
    let outcome = outcome(results, INSTALL);
    let document = InstallDocument {
        ok: outcome.is_ok(),
        scope: scope(global),
        version: CURRENT_VERSION,
        files: embedded::SKILL_FILES.iter().map(File::from).collect(),
        targets: Target::all(results, |()| "installed"),
    };
    Reply::document(&document, outcome)
}

/// The answer of an uninstall, once done.
///
/// # Errors
///
/// Those of [`Reply::document`].
fn uninstalled_reply(
    global: bool,
    results: &TargetResults<UninstallOutcome>,
) -> Result<Reply, Failure> {
    let outcome = outcome(results, REMOVE);
    let document = UninstallDocument {
        ok: outcome.is_ok(),
        scope: scope(global),
        targets: Target::all(results, |done| done.name()),
    };
    Reply::document(&document, outcome)
}

/// The command's result: an error when a target failed, as the text output's.
///
/// # Arguments
///
/// * `results` - What was done
/// * `verb` - As in [`TargetResults::into_result`]
fn outcome<T>(results: &TargetResults<T>, verb: &str) -> Result<(), Failure> {
    results.failure(verb).map_or(Ok(()), |error| {
        Err(Failure::NotDone {
            message: error.to_string(),
            code: SKILL_FAILED,
        })
    })
}

/// How documents name the scope of an action.
fn scope(global: bool) -> &'static str {
    if global { "global" } else { "project" }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use apvm_core::Error;
    use serde_json::{Value, json};

    use super::*;
    use crate::commands::inventory::Recorder;
    use crate::commands::json::finish;
    use crate::commands::skill::SkillTarget;

    /// Results of both targets, in `/x/claude` and `/x/agents`.
    fn results<T>(claude: apvm_core::Result<T>, agents: apvm_core::Result<T>) -> TargetResults<T> {
        let done = [(SkillTarget::Claude, claude), (SkillTarget::Agents, agents)];
        let done = done.into_iter().map(|(target, result)| TargetResult {
            target,
            dest: PathBuf::from(format!("/x/{}", target.value())),
            result,
        });
        TargetResults(done.collect())
    }

    /// The refusal of a target.
    fn refused<T>() -> apvm_core::Result<T> {
        Err(Error::Skill("refused".into()))
    }

    /// The one document printed for what `answer` returns, and the
    /// command's result.
    fn printed(
        answer: impl FnOnce(&mut Console<'_>) -> Result<Reply, Failure>,
    ) -> (Value, Result<(), Failure>) {
        let mut recorder = Recorder::new();
        let result = recorder.run(None, |console| {
            let reply = answer(console);
            finish(reply, console)
        });
        let document = serde_json::from_str(&recorder.out).expect("one document");
        (document, result)
    }

    /// [`printed`] for an install.
    fn installed(
        global: bool,
        results: TargetResults<()>,
        outside_git: Option<&str>,
    ) -> (Value, Result<(), Failure>) {
        let installed = Installed {
            results,
            outside_git: outside_git.map(Into::into),
        };
        printed(|console| installed_reply(global, &installed, console))
    }

    #[test]
    fn an_install_tells_every_target_and_file() {
        let (document, result) = installed(true, results(Ok(()), Ok(())), None);
        assert!(result.is_ok());
        let files: Vec<Value> = embedded::SKILL_FILES
            .iter()
            .map(|file| json!({"path": file.rel_path, "bytes": file.contents.len()}))
            .collect();
        assert_eq!(
            document,
            json!({
                "schema": 1,
                "ok": true,
                "scope": "global",
                "version": env!("CARGO_PKG_VERSION"),
                "files": files,
                "targets": [
                    {"target": "claude", "path": "/x/claude", "outcome": "installed", "error": null},
                    {"target": "agents", "path": "/x/agents", "outcome": "installed", "error": null},
                ],
                "notices": [{"kind": "hint", "message": PICKED_UP}],
            })
        );
    }

    #[test]
    fn an_install_that_failed_for_a_target_keeps_the_other() {
        let (document, result) = installed(
            false,
            results(refused(), Ok(())),
            Some("not in a repository"),
        );
        assert_eq!(document["ok"], false);
        assert_eq!(document["scope"], "project");
        assert_eq!(
            document["targets"],
            json!([
                {"target": "claude", "path": "/x/claude", "outcome": "failed",
                 "error": "Skill error: refused"},
                {"target": "agents", "path": "/x/agents", "outcome": "installed", "error": null},
            ])
        );
        assert_eq!(
            document["notices"],
            json!([
                {"kind": "outside_git", "message": "not in a repository"},
                {"kind": "hint", "message": PICKED_UP},
            ])
        );
        let failure = result.expect_err("not done");
        assert_eq!(failure.code(), "skill_failed");
        // The text output's words.
        assert_eq!(
            failure.to_string(),
            "Skill error: Could not install the skill for 1 of 2 target(s): Claude Code"
        );
    }

    #[test]
    fn nothing_is_picked_up_when_every_target_failed() {
        let (document, result) = installed(false, results(refused(), refused()), None);
        assert!(result.is_err());
        assert_eq!(document["ok"], false);
        assert_eq!(document.get("notices"), None);
    }

    #[test]
    fn an_uninstall_tells_what_happened_to_each_target() {
        use UninstallOutcome::{NotInstalled, Removed};
        let done = results(Ok(Removed), Ok(NotInstalled));
        let (document, result) = printed(|_| uninstalled_reply(true, &done));
        assert!(result.is_ok());
        assert_eq!(
            document,
            json!({
                "schema": 1,
                "ok": true,
                "scope": "global",
                "targets": [
                    {"target": "claude", "path": "/x/claude", "outcome": "removed", "error": null},
                    {"target": "agents", "path": "/x/agents", "outcome": "not_installed",
                     "error": null},
                ],
            })
        );

        let done = results(Ok(Removed), refused());
        let (document, result) = printed(|_| uninstalled_reply(false, &done));
        assert_eq!(document["ok"], false);
        assert_eq!(document["targets"][0]["outcome"], "removed");
        assert_eq!(document["targets"][1]["outcome"], "failed");
        assert_eq!(document["targets"][1]["error"], "Skill error: refused");
        assert_eq!(
            result.expect_err("not done").to_string(),
            "Skill error: Could not remove the skill for 1 of 2 target(s): \
             other agents (.agents)"
        );
    }
}

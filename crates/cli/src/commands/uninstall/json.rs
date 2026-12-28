//! The `--json` answers of `apvm uninstall`.
//!
//! The plan and the removal are those of the text output, stderr included.
//! Two differences: a question is asked only on a terminal, and a binary that
//! could not be removed does not hide the skills already gone: the document
//! lists them, with `"ok": false` and the `error`.

use std::io;
use std::path::Path;

use apvm_core::container::Kind;
use serde::Serialize;

use super::{
    CURRENT_VERSION, GlobalSkill, PATH_ADVICE, Plan, QUESTION, SkillRemoval, Uninstalled,
    delete_running_binary, images_note, plan, remove, show_cancelled, show_plan,
};
use crate::commands::inventory::{
    Console, Failure, HINT, JsonError, aborted_document, confirm_change, json_document,
};
use crate::commands::json::Reply;
use crate::commands::skill::UninstallOutcome;
use crate::defaults;
use crate::status::print_line;

/// Code of a failure of the command itself.
const UNINSTALL_FAILED: &str = "uninstall_failed";

/// The document of an uninstall that was not declined.
#[derive(Serialize)]
struct Document<'a> {
    /// Whether the binary is gone; a skill still there does not count.
    ok: bool,
    /// The version uninstalled.
    version: &'static str,
    /// The binary's path.
    binary: String,
    /// Whether its directory, then empty, was removed too.
    bin_dir_removed: bool,
    /// The configuration directory, never removed.
    config_dir_kept: String,
    /// The global skill copies found, one item for each directory.
    skills: Vec<Skill>,
    /// Why the binary is still there; `null` when it is gone.
    error: Option<JsonError<'a>>,
}

/// What became of one global skill directory.
#[derive(Serialize)]
struct Skill {
    /// Every target whose path leads to it, by `--target` value.
    targets: Vec<&'static str>,
    /// The path it was removed by: the first target's.
    path: String,
    /// `removed`, `failed`, or `not_installed` when it went away meanwhile.
    outcome: &'static str,
    /// Why it is still there; `null` when it is not.
    error: Option<String>,
}

impl Skill {
    /// The view of `skill` and its `removal`.
    fn new(skill: &GlobalSkill, removal: &SkillRemoval) -> Self {
        Self {
            targets: skill.entries().map(|(target, _)| target.value()).collect(),
            path: shown(skill.dir()),
            outcome: removal
                .as_ref()
                .map_or("failed", |outcome: &UninstallOutcome| outcome.name()),
            error: removal.as_ref().err().cloned(),
        }
    }
}

/// The `--json` answer of `uninstall`.
///
/// # Arguments
///
/// * `yes` - `--yes`: do not ask
/// * `engine` - The container engine the user chose, if any
/// * `console` - The run's console: the question and the notices
///
/// # Errors
///
/// - [`Failure::Command`] (`uninstall_failed`) when the running binary cannot
///   be found; nothing was removed
/// - Those of [`confirm_change`]
pub async fn reply(
    yes: bool,
    engine: Option<Kind>,
    console: &mut Console<'_>,
) -> Result<Reply, Failure> {
    let plan = plan(engine).await.map_err(failed)?;
    let config_dir = defaults::default_apvm_dir();
    answer(&plan, config_dir, yes, console, delete_running_binary)
}

/// [`reply`] for `plan`.
///
/// # Arguments
///
/// * `plan` - What to remove
/// * `config_dir` - The configuration directory, which stays
/// * `yes`, `console` - As in [`reply`]
/// * `delete_binary` - As in [`remove`]
///
/// # Errors
///
/// Those of [`confirm_change`].
fn answer(
    plan: &Plan,
    config_dir: &Path,
    yes: bool,
    console: &mut Console<'_>,
    delete_binary: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<Reply, Failure> {
    show_plan(plan);
    if let Some(stored) = &plan.images {
        console.note(HINT, &images_note(stored));
    }
    if !yes {
        print_line("");
    }
    if !confirm_change(console, yes, QUESTION, refusal)? {
        show_cancelled();
        return Ok(Reply::Document {
            text: aborted_document("uninstall")?,
            outcome: Ok(()),
        });
    }
    let done = remove(plan, delete_binary);
    if done.binary.is_ok() {
        console.note(HINT, &PATH_ADVICE.join(" "));
    }
    report(plan, config_dir, done)
}

/// The document of what was `done`; the command fails when the binary is
/// still there.
///
/// # Errors
///
/// Those of [`json_document`].
fn report(plan: &Plan, config_dir: &Path, done: Uninstalled) -> Result<Reply, Failure> {
    let Uninstalled { skills, binary } = done;
    let (bin_dir_removed, outcome) = match binary {
        Ok(bin_dir_removed) => (bin_dir_removed, Ok(())),
        Err(error) => (false, Err(failed(error))),
    };
    let skills = plan.skills.iter().zip(&skills);
    let text = json_document(&Document {
        ok: outcome.is_ok(),
        version: CURRENT_VERSION,
        binary: shown(&plan.exe_path),
        bin_dir_removed,
        config_dir_kept: shown(config_dir),
        skills: skills
            .map(|(skill, done)| Skill::new(skill, done))
            .collect(),
        error: outcome.as_ref().err().map(Failure::json_error),
    })?;
    Ok(Reply::Document { text, outcome })
}

/// Why nothing is removed when nobody can be asked.
fn refusal() -> String {
    "not uninstalling apvm: it needs a confirmation, and stdin is not a terminal; \
     pass -y (--yes) to uninstall it without asking"
        .into()
}

/// The failure of the command because of `error`.
fn failed(error: apvm_core::Error) -> Failure {
    Failure::command(error, UNINSTALL_FAILED)
}

/// `path` as documents show it: always text, whatever its bytes.
fn shown(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::commands::inventory::Recorder;
    use crate::commands::json::finish;
    use crate::commands::skill::SkillTarget::{Agents, Claude};

    /// A home with a file for the binary and the skill of both targets.
    /// Nothing here deletes the real running binary, the tests' own.
    struct Home(TempDir);

    /// How a run ended.
    struct Ended {
        /// Its one document.
        document: Value,
        /// The command's result.
        result: Result<(), Failure>,
        /// The questions asked.
        asked: Vec<String>,
    }

    impl Home {
        /// A new one.
        fn new() -> Self {
            let home = Self(TempDir::new().expect("home"));
            fs::create_dir(home.0.path().join("bin")).expect("bin");
            fs::write(home.binary(), "apvm").expect("binary");
            for target in [Claude, Agents] {
                fs::create_dir_all(home.skill(target)).expect("skill");
                fs::write(home.skill(target).join("SKILL.md"), "skill").expect("skill");
            }
            home
        }

        /// The binary.
        fn binary(&self) -> std::path::PathBuf {
            self.0.path().join("bin/apvm")
        }

        /// The skill's directory for `target`.
        fn skill(&self, target: crate::commands::skill::SkillTarget) -> std::path::PathBuf {
            self.0.path().join(target.value()).join("apvm-cli")
        }

        /// The plan to remove all of it.
        fn plan(&self) -> Plan {
            Plan {
                exe_path: self.binary(),
                bin_dir: self.0.path().join("bin"),
                skills: [Claude, Agents]
                    .map(|target| GlobalSkill::new(target, self.skill(target)))
                    .into(),
                images: None,
            }
        }

        /// Run `plan` as [`reply`] does. `delete` is what becomes of the
        /// binary.
        fn run(
            &self,
            plan: &Plan,
            yes: bool,
            answered: Option<bool>,
            delete: impl FnOnce(&Path) -> io::Result<()>,
        ) -> Ended {
            let mut recorder = Recorder::new();
            let result = recorder.run(answered, |console| {
                let reply = answer(plan, Path::new("/h/.apvm"), yes, console, delete);
                finish(reply, console)
            });
            Ended {
                document: serde_json::from_str(&recorder.out).expect("one document"),
                result,
                asked: recorder.asked,
            }
        }

        /// Delete the binary's file.
        fn delete(&self) -> impl FnOnce(&Path) -> io::Result<()> {
            let binary = self.binary();
            move |bin_dir| {
                assert_eq!(binary.parent(), Some(bin_dir));
                fs::remove_file(binary)
            }
        }

        /// Whether all of it is still there.
        fn is_whole(&self) -> bool {
            self.binary().exists() && self.skill(Claude).exists() && self.skill(Agents).exists()
        }
    }

    /// The notice of a finished uninstall.
    fn path_hint() -> Value {
        json!([{
            "kind": "hint",
            "message": "To clean up PATH entries from your shell config, remove any line \
                        containing \".apvm/bin\" from your shell profile (e.g. ~/.zshrc). \
                        This is optional — leftover entries are completely harmless.",
        }])
    }

    #[test]
    fn everything_removed_is_told() {
        for (yes, answered) in [(true, None), (false, Some(true))] {
            let home = Home::new();
            let ended = home.run(&home.plan(), yes, answered, |bin_dir| {
                // The binary goes last: with it, a skill that failed can be
                // tried again.
                assert!(!home.skill(Claude).exists() && !home.skill(Agents).exists());
                home.delete()(bin_dir)
            });
            assert!(ended.result.is_ok());
            assert_eq!(ended.asked.len(), usize::from(!yes));
            assert_eq!(
                ended.document,
                json!({
                    "schema": 1,
                    "ok": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "binary": home.binary(),
                    "bin_dir_removed": true,
                    "config_dir_kept": "/h/.apvm",
                    "skills": [
                        {"targets": ["claude"], "path": home.skill(Claude),
                         "outcome": "removed", "error": null},
                        {"targets": ["agents"], "path": home.skill(Agents),
                         "outcome": "removed", "error": null},
                    ],
                    "error": null,
                    "notices": path_hint(),
                })
            );
        }
    }

    #[test]
    fn a_binary_that_stays_does_not_hide_the_skills_removed() {
        let home = Home::new();
        let ended = home.run(&home.plan(), true, None, |_| {
            Err(io::Error::other("read-only"))
        });
        let document = ended.document;
        assert_eq!(document["ok"], false);
        assert_eq!(document["bin_dir_removed"], false);
        assert_eq!(document["skills"][0]["outcome"], "removed");
        assert_eq!(document["skills"][1]["outcome"], "removed");
        assert_eq!(document["error"]["code"], "uninstall_failed");
        assert_eq!(document["error"]["problems"], json!([]));
        // The entries in PATH are still right.
        assert_eq!(document.get("notices"), None);
        let failure = ended.result.expect_err("the binary is still there");
        assert_eq!(document["error"]["message"], failure.to_string());
        assert!(
            failure
                .to_string()
                .starts_with("Uninstall error: Failed to remove the apvm binary: read-only\n"),
            "{failure}"
        );
        assert!(!home.skill(Claude).exists());
    }

    #[test]
    fn nothing_is_removed_without_a_yes() {
        let delete = |_: &Path| -> io::Result<()> { panic!("the binary was not to be deleted") };

        let home = Home::new();
        let declined = home.run(&home.plan(), false, Some(false), delete);
        assert!(declined.result.is_ok());
        assert_eq!(declined.asked, [format!("{QUESTION} [y/N]")]);
        assert_eq!(
            declined.document,
            json!({"schema": 1, "operation": "uninstall", "aborted": true, "ok": true})
        );
        assert!(home.is_whole());

        let refused = home.run(&home.plan(), false, None, delete);
        let failure = refused.result.expect_err("nobody to ask");
        assert_eq!(failure.exit_code(), 1);
        assert_eq!(refused.document["error"]["code"], "confirmation_required");
        let message = refused.document["error"]["message"].to_string();
        assert!(message.contains("pass -y (--yes)"), "{message}");
        assert!(home.is_whole());
    }

    #[test]
    fn a_skill_that_stays_or_is_gone_already_does_not_fail_the_uninstall() {
        let home = Home::new();
        fs::remove_file(home.skill(Claude).join("SKILL.md")).expect("not a skill any more");
        fs::remove_dir_all(home.skill(Agents)).expect("gone since the plan");
        let ended = home.run(&home.plan(), true, None, home.delete());
        assert!(ended.result.is_ok());
        assert_eq!(ended.document["ok"], true);
        let [refused, gone] = [0, 1].map(|at| &ended.document["skills"][at]);
        assert_eq!(refused["outcome"], "failed");
        let error = refused["error"].as_str().expect("why");
        assert!(error.contains("refusing to remove it"), "{error}");
        assert_eq!(gone["outcome"], "not_installed");
        assert_eq!(gone["error"], Value::Null);
        assert!(home.skill(Claude).exists());
    }

    #[test]
    fn a_directory_of_two_targets_is_one_item() {
        let home = Home::new();
        let mut plan = home.plan();
        let shared = GlobalSkill {
            first: (Claude, home.skill(Claude)),
            also: vec![(Agents, home.skill(Agents))],
        };
        plan.skills = vec![shared];
        let ended = home.run(&plan, true, None, home.delete());
        assert_eq!(
            ended.document["skills"],
            json!([{"targets": ["claude", "agents"], "path": home.skill(Claude),
                    "outcome": "removed", "error": null}])
        );
    }

    #[test]
    fn a_directory_with_something_else_in_it_stays() {
        let home = Home::new();
        fs::write(home.0.path().join("bin/other"), "not ours").expect("other file");
        let mut plan = home.plan();
        plan.skills.clear();
        let ended = home.run(&plan, true, None, home.delete());
        assert!(ended.result.is_ok());
        assert_eq!(ended.document["bin_dir_removed"], false);
        assert_eq!(ended.document["skills"], json!([]));
        assert_eq!(ended.document["notices"], path_hint());
        assert!(home.0.path().join("bin/other").exists());
    }
}

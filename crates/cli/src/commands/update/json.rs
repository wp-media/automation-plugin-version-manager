//! The `--json` answer of `apvm update`.
//!
//! The steps are those of the text output, stderr included. An update that
//! stops half way does not hide what it learned: once the versions are known
//! the document has them, with `"ok": false` and the `error`.

use std::path::PathBuf;

use serde::Serialize;

use super::{Hashes, SkillRefresh, SkippedTarget, Steps, Update, UpdateReport, VERIFY};
use super::{manual_refresh, run};
use crate::commands::inventory::{Console, Failure, HINT, JsonError, json_document};
use crate::commands::json::Reply;
use crate::commands::skill::SkillTarget;

/// Code of a failure of the command itself.
const UPDATE_FAILED: &str = "update_failed";

/// The document of an update that got to know the versions. What it did not
/// reach is `null`.
#[derive(Serialize)]
struct Document<'a> {
    /// Whether nothing failed; a skill that was not refreshed does not count.
    ok: bool,
    /// The version that ran.
    current: String,
    /// The version of the latest release.
    latest: String,
    /// Whether the binary was replaced.
    updated: bool,
    /// The name of the release's binary for this platform.
    artifact: Option<&'static str>,
    /// The size of the downloaded binary.
    bytes: Option<u64>,
    /// The hashes compared.
    sha256: Option<Sha256<'a>>,
    /// What became of the global skill copies.
    skill: Option<Skill<'a>>,
    /// Why it stopped; `null` when nothing failed.
    error: Option<JsonError<'a>>,
}

/// The SHA-256 of the binary, in hexadecimal.
#[derive(Serialize)]
struct Sha256<'a> {
    /// What the release says.
    expected: &'a str,
    /// What was downloaded.
    actual: &'a str,
}

/// What became of the global skill copies.
#[derive(Serialize)]
struct Skill<'a> {
    /// Those refreshed: none when the refresh failed.
    refreshed: Vec<Refreshed>,
    /// Those left alone, as apvm did not install them.
    skipped: Vec<Skipped>,
    /// Why the refresh failed; `null` when it did not, or had nothing to do.
    error: Option<&'a str>,
}

/// A skill copy that was refreshed.
#[derive(Serialize)]
struct Refreshed {
    /// Its `--target` value.
    target: &'static str,
    /// Its directory.
    path: String,
}

/// A skill copy that was left alone.
#[derive(Serialize)]
struct Skipped {
    /// Its `--target` value.
    target: &'static str,
    /// What is there.
    path: String,
    /// Why it is not a skill apvm installed.
    reason: &'static str,
}

impl<'a> Document<'a> {
    /// The document of `report`, for an update that ended with `outcome`.
    fn new(report: &'a UpdateReport, outcome: &'a Result<(), Failure>) -> Self {
        Self {
            ok: outcome.is_ok(),
            current: report.current.to_string(),
            latest: report.latest.to_string(),
            updated: report.updated,
            artifact: report.artifact,
            bytes: report.bytes,
            sha256: report.sha256.as_ref().map(Sha256::from),
            skill: report.skill.as_ref().map(Skill::from),
            error: outcome.as_ref().err().map(Failure::json_error),
        }
    }
}

impl<'a> From<&'a Hashes> for Sha256<'a> {
    /// The view of `hashes`.
    fn from(hashes: &'a Hashes) -> Self {
        Self {
            expected: &hashes.expected,
            actual: &hashes.actual,
        }
    }
}

impl<'a> From<&'a SkillRefresh> for Skill<'a> {
    /// The view of `refresh`.
    fn from(refresh: &'a SkillRefresh) -> Self {
        let SkillRefresh { plan, outcome } = refresh;
        let done = matches!(outcome, Some(Ok(())));
        let refreshed = plan.refresh.iter().filter(|_| done);
        Self {
            refreshed: refreshed.map(Refreshed::from).collect(),
            skipped: plan.skipped.iter().map(Skipped::from).collect(),
            error: failure(refresh),
        }
    }
}

impl From<&(SkillTarget, PathBuf)> for Refreshed {
    /// The view of a target and its directory.
    fn from((target, dir): &(SkillTarget, PathBuf)) -> Self {
        Self {
            target: target.value(),
            path: dir.display().to_string(),
        }
    }
}

impl From<&SkippedTarget> for Skipped {
    /// The view of `skipped`.
    fn from(skipped: &SkippedTarget) -> Self {
        Self {
            target: skipped.target.value(),
            path: skipped.dir.display().to_string(),
            reason: skipped.reason,
        }
    }
}

/// The `--json` answer of `update`.
///
/// # Arguments
///
/// * `steps` - The I/O
/// * `console` - The run's console: the notices
///
/// # Errors
///
/// [`Failure::Command`] (`update_failed`, or `invalid_input` for a token that
/// cannot be used) when the versions could not be told; nothing was changed.
pub(super) async fn reply(steps: &impl Steps, console: &mut Console<'_>) -> Result<Reply, Failure> {
    let Update { report, result } = run(steps).await.map_err(failed)?;
    note_advice(&report, console);
    let outcome = result.map_err(failed);
    let text = json_document(&Document::new(&report, &outcome))?;
    Ok(Reply::Document { text, outcome })
}

/// Keep what stderr said to do next, after an update, as notices: refresh the
/// skill by hand if that failed, install it for the other agents, check the
/// version.
fn note_advice(report: &UpdateReport, console: &mut Console<'_>) {
    let Some(refresh) = &report.skill else {
        return;
    };
    if let (Some(_), Some(args)) = (failure(refresh), refresh.plan.args) {
        console.note(HINT, &manual_refresh(&args));
    }
    if let Some(hint) = &refresh.plan.hint {
        console.note(HINT, hint);
    }
    console.note(HINT, VERIFY);
}

/// Why `refresh` failed, if it did.
fn failure(refresh: &SkillRefresh) -> Option<&str> {
    let outcome = refresh.outcome.as_ref()?;
    outcome.as_ref().err().map(String::as_str)
}

/// The failure of the command because of `error`.
fn failed(error: apvm_core::Error) -> Failure {
    Failure::command(error, UPDATE_FAILED)
}

#[cfg(test)]
mod tests {
    use apvm_core::Error;
    use serde_json::{Value, json};

    use super::*;
    use crate::commands::inventory::Recorder;
    use crate::commands::json::finish;
    use crate::commands::skill::SkillDirStatus::{Installed, NoManifest};
    use crate::commands::skill::SkillTarget::{Agents, Claude};
    use crate::commands::update::CURRENT_VERSION;
    use crate::commands::update::tests::{
        ARTIFACT, BINARY_SHA256, Fake, HELLO_SHA256, NEWER, fake_skill_dir, wait,
    };

    /// The one document of the run of `fake`, checked against its result:
    /// exit 0 with `"ok": true`, or exit 1 with the `error` that stderr
    /// shows.
    #[track_caller]
    fn document(fake: &Fake) -> Value {
        let mut recorder = Recorder::new();
        let result = recorder.run(None, |console| {
            let reply = wait(reply(fake, console));
            finish(reply, console)
        });
        // The steps show their lines themselves, as in text mode.
        assert_eq!(recorder.err, "");
        let document = recorder.document();
        match result {
            Ok(()) => assert_eq!(document["ok"], true),
            Err(failure) => {
                assert_eq!(failure.exit_code(), 1);
                assert_ne!(document["ok"], true);
                assert_eq!(document["error"]["message"], failure.to_string());
                assert_eq!(document["error"]["problems"], json!([]));
            }
        }
        document
    }

    /// `document` without the message of its `error`, which must hold
    /// `message`.
    #[track_caller]
    fn without_message(mut document: Value, message: &str) -> Value {
        let text = document["error"]["message"].take();
        let text = text.as_str().expect("a message");
        assert!(text.contains(message), "{message}: {text}");
        document
    }

    /// The hints `messages`, as notices.
    fn hints(messages: &[&str]) -> Value {
        let hint = |message| json!({"kind": "hint", "message": message});
        messages.iter().map(hint).collect()
    }

    #[test]
    fn an_update_is_told_whole() {
        let fake = Fake::with_skills(&[(Claude, Installed), (Agents, NoManifest)]);
        assert_eq!(
            document(&fake),
            json!({
                "schema": 1,
                "ok": true,
                "current": CURRENT_VERSION,
                "latest": "9999.0.0",
                "updated": true,
                "artifact": ARTIFACT,
                "bytes": 10,
                "sha256": {"expected": BINARY_SHA256, "actual": BINARY_SHA256},
                "skill": {
                    "refreshed": [{"target": "claude", "path": fake_skill_dir(Claude)}],
                    "skipped": [{"target": "agents", "path": fake_skill_dir(Agents),
                                 "reason": "no SKILL.md"}],
                    "error": null,
                },
                "error": null,
                "notices": hints(&[VERIFY]),
            })
        );
        assert!(fake.replaced());
    }

    #[test]
    fn up_to_date_is_told_without_advice() {
        for latest in [CURRENT_VERSION, "0.0.1"] {
            assert_eq!(
                document(&Fake::new(&format!("v{latest}"))),
                json!({
                    "schema": 1,
                    "ok": true,
                    "current": CURRENT_VERSION,
                    "latest": latest,
                    "updated": false,
                    "artifact": null,
                    "bytes": null,
                    "sha256": null,
                    "skill": null,
                    "error": null,
                })
            );
        }
    }

    #[test]
    fn no_skill_and_a_missing_one_are_told_apart() {
        let none = document(&Fake::new(NEWER));
        let empty = json!({"refreshed": [], "skipped": [], "error": null});
        assert_eq!(none["skill"], empty);
        assert_eq!(none["notices"], hints(&[VERIFY]));

        let one = document(&Fake::with_skills(&[(Agents, Installed)]));
        assert_eq!(one["skill"]["refreshed"][0]["target"], "agents");
        let install = "Other agents can use it too: apvm skill install -g --target claude";
        assert_eq!(one["notices"], hints(&[install, VERIFY]));
    }

    #[test]
    fn a_skill_that_cannot_be_refreshed_does_not_fail_the_update() {
        for (located, reason) in [
            (true, "exit status: 1: boom"),
            (false, "could not locate the binary path: gone"),
        ] {
            let fake = Fake {
                located,
                refresh_error: Some("exit status: 1: boom"),
                ..Fake::with_skills(&[(Claude, Installed), (Agents, Installed)])
            };
            let document = document(&fake);
            assert_eq!(document["ok"], true);
            assert_eq!(document["updated"], true);
            assert_eq!(document["error"], Value::Null);
            assert_eq!(
                document["skill"],
                json!({"refreshed": [], "skipped": [], "error": reason})
            );
            let by_hand = "Run 'apvm skill install --global --target all' to refresh it manually.";
            assert_eq!(document["notices"], hints(&[by_hand, VERIFY]));
        }
    }

    #[test]
    fn another_binary_than_the_released_one_is_told_with_both_hashes() {
        let fake = Fake::new(NEWER).with_asset(ARTIFACT, Some(b"hello"));
        assert_eq!(
            without_message(document(&fake), "SHA-256 checksum mismatch"),
            json!({
                "schema": 1,
                "ok": false,
                "current": CURRENT_VERSION,
                "latest": "9999.0.0",
                "updated": false,
                "artifact": ARTIFACT,
                "bytes": 5,
                "sha256": {"expected": BINARY_SHA256, "actual": HELLO_SHA256},
                "skill": null,
                "error": {"code": "update_failed", "message": null, "problems": []},
            })
        );
        assert!(!fake.replaced());
    }

    #[test]
    fn a_binary_that_cannot_be_replaced_keeps_what_was_verified() {
        let fake = Fake {
            skills: vec![(Claude, Installed)],
            ..Fake::failing("replace", || Error::Update("read-only".into()))
        };
        assert_eq!(
            without_message(document(&fake), "read-only"),
            json!({
                "schema": 1,
                "ok": false,
                "current": CURRENT_VERSION,
                "latest": "9999.0.0",
                "updated": false,
                "artifact": ARTIFACT,
                "bytes": 10,
                "sha256": {"expected": BINARY_SHA256, "actual": BINARY_SHA256},
                "skill": null,
                "error": {"code": "update_failed", "message": null, "problems": []},
            })
        );
    }

    #[test]
    fn a_failure_before_the_download_ends_keeps_the_versions() {
        let cut = || Error::Build("cut".into());
        let freebsd = Fake {
            os: "freebsd",
            ..Fake::new(NEWER)
        };
        let with = |name, content| Fake::new(NEWER).with_asset(name, content);
        for (fake, artifact, message) in [
            (freebsd, None, "No pre-built binary available for freebsd"),
            (Fake::failing(ARTIFACT, cut), Some(ARTIFACT), "cut"),
            (Fake::failing("checksums.txt", cut), Some(ARTIFACT), "cut"),
            (with(ARTIFACT, None), Some(ARTIFACT), "not found in release"),
            (
                with("checksums.txt", None),
                Some(ARTIFACT),
                "not found in release",
            ),
            (
                with("checksums.txt", Some(b"")),
                Some(ARTIFACT),
                "No checksum found",
            ),
        ] {
            assert_eq!(
                without_message(document(&fake), message),
                json!({
                    "schema": 1,
                    "ok": false,
                    "current": CURRENT_VERSION,
                    "latest": "9999.0.0",
                    "updated": false,
                    "artifact": artifact,
                    "bytes": null,
                    "sha256": null,
                    "skill": null,
                    "error": {"code": "update_failed", "message": null, "problems": []},
                }),
                "{message}"
            );
            assert!(!fake.replaced(), "{message}");
        }
    }

    #[test]
    fn a_failure_before_the_versions_is_an_error_document() {
        for (fake, code, message) in [
            (
                Fake::failing("lookup", || Error::Build("rate limited".into())),
                "update_failed",
                "rate limited",
            ),
            (
                Fake::failing("lookup", || Error::Config("a bad token".into())),
                "invalid_input",
                "a bad token",
            ),
            (Fake::new("vnonsense"), "update_failed", "vnonsense"),
        ] {
            assert_eq!(
                without_message(document(&fake), message),
                json!({
                    "schema": 1,
                    "error": {"code": code, "message": null, "problems": []},
                })
            );
        }
    }

    #[test]
    fn names_from_github_cannot_break_the_document() {
        const HOSTILE: &str = "\"}\n{\u{1b}[2J\u{202e}";
        let tag = document(&Fake::new(HOSTILE));
        let assets = Fake::new(NEWER)
            .with_asset(ARTIFACT, None)
            .with_asset(HOSTILE, Some(b""));
        for document in [tag, document(&assets)] {
            let message = document["error"]["message"].as_str().expect("a message");
            assert!(message.contains(HOSTILE), "{message:?}");
        }
    }

    #[test]
    fn the_steps_and_their_lines_are_those_of_the_text_output() {
        let mismatch = || Fake::new(NEWER).with_asset(ARTIFACT, Some(b"hello"));
        for fake in [
            || Fake::new("v0.0.1"),
            || Fake::with_skills(&[(Claude, Installed), (Agents, NoManifest)]),
            || Fake::failing("lookup", || Error::Build("x".into())),
            || Fake::failing("replace", || Error::Build("x".into())),
            mismatch,
        ] {
            let (text, json) = (fake(), fake());
            let failed = wait(super::super::text(&text)).is_err();
            assert_eq!(document(&json)["ok"] != true, failed);
            assert_eq!(json.log(), text.log());
        }
    }
}

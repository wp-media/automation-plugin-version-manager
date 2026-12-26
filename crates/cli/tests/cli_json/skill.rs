//! Samples of `skill`, and what its two outputs have in common.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

use crate::common::{APVM, assert_exit, spawn_retrying_busy, stderr, stdout};
use crate::lab::json;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "skill install",
        &[
            sample(Scene::bare, &[]),
            Sample {
                case: "global",
                ..sample(Scene::bare, &["--global"])
            },
            Sample {
                case: "one-target",
                ..sample(repository, &["--target", "agents"])
            },
            Sample {
                case: "refused",
                exit: 1,
                ..sample(foreign, &[])
            },
            Sample {
                case: "every-target-failed",
                exit: 1,
                ..sample(blocked, &[])
            },
        ],
    ),
    runs(
        "skill uninstall",
        &[
            sample(installed, &[]),
            Sample {
                case: "global",
                ..sample(installed, &["--global", "--target", "claude"])
            },
            Sample {
                case: "not-installed",
                ..sample(Scene::bare, &[])
            },
            Sample {
                case: "refused",
                exit: 1,
                ..sample(foreign, &[])
            },
        ],
    ),
];

/// A working directory in a git repository.
fn repository() -> Option<Scene> {
    let scene = Scene::bare()?;
    fs::create_dir(scene.sandbox().cwd().join(".git")).expect("repository");
    Some(scene)
}

/// The skill in both scopes, for every target.
fn installed() -> Option<Scene> {
    let scene = repository()?;
    for args in [&["skill", "install"][..], &["skill", "install", "-g"]] {
        assert_exit(&scene.sandbox().run(args), 0);
    }
    Some(scene)
}

/// [`installed`], with someone else's directory where the project's skill for
/// Claude Code goes: apvm neither replaces nor removes it.
fn foreign() -> Option<Scene> {
    let scene = installed()?;
    let manifest = scene.sandbox().local_skill_dir().join("SKILL.md");
    fs::remove_file(manifest).expect("no manifest");
    Some(scene)
}

/// A working directory with a file where each target's directory goes: the
/// skill can be installed for none, whoever runs the tests (root can write to
/// [`read_only`]).
fn blocked() -> Option<Scene> {
    let scene = Scene::bare()?;
    for name in [".claude", ".agents"] {
        fs::write(scene.sandbox().cwd().join(name), "a file").expect("file");
    }
    Some(scene)
}

/// A working directory nothing can be written to; an empty one, so that it
/// can be deleted.
fn read_only() -> Option<Scene> {
    let scene = Scene::bare()?;
    let mode = fs::Permissions::from_mode(0o555);
    fs::set_permissions(scene.sandbox().cwd(), mode).expect("read-only");
    Some(scene)
}

#[test]
fn stderr_is_that_of_the_text_output() {
    let setups: [fn() -> Option<Scene>; 5] = [Scene::bare, installed, foreign, blocked, read_only];
    for setup in setups {
        for args in [
            &["skill", "install"][..],
            &["skill", "install", "--verbose", "-g", "--target", "claude"],
            &["skill", "uninstall"],
        ] {
            let run = |args: &[&str]| {
                let scene = setup().expect("scene");
                let out = scene.run("skill", args, Stderr::Open);
                (scene.named(&stderr(&out)), stdout(&out), out.status.code())
            };
            let (text, nothing, exit) = run(args);
            let (told, document, same_exit) = run(&[args, &["--json"]].concat());
            assert_eq!(told, text, "{args:?}");
            assert_eq!(same_exit, exit, "{args:?}");
            assert_eq!(nothing, "", "{args:?}");
            assert!(!document.is_empty(), "{args:?}");
        }
    }
}

#[test]
fn a_deleted_working_directory_stops_only_the_projects_skill() {
    for (args, exit) in [("install", 1), ("uninstall", 1), ("install --global", 0)] {
        let scene = Scene::bare().expect("scene");
        let script =
            format!("mkdir gone && cd gone && rmdir ../gone && exec \"$APVM\" skill {args} --json");
        let out = spawn_retrying_busy(|| {
            let mut shell = scene.sandbox().command_for(Path::new("/bin/sh"));
            shell
                .args(["-c", &script])
                .env("APVM", APVM)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .and_then(std::process::Child::wait_with_output)
        .expect("apvm runs");
        assert_exit(&out, exit);
        let document = json(&out);
        if exit == 0 {
            assert_eq!(document["ok"], true);
            continue;
        }
        assert_eq!(document["error"]["code"], "skill_failed", "{document}");
        let message = document["error"]["message"].as_str().expect("a message");
        assert!(message.contains("current directory"), "{message}");
        assert_eq!(stderr(&out), format!("Error: {message}\n"));
    }
}

#[test]
fn agents_pick_up_the_skill_only_where_one_was_installed() {
    for (setup, told) in [(foreign as fn() -> _, true), (blocked, false)] {
        let scene = setup().expect("scene");
        let out = scene.sandbox().run(&["skill", "install"]);
        assert_exit(&out, 1);
        let text = stderr(&out);
        assert_eq!(text.contains("pick up the skill"), told, "{text}");
    }
}

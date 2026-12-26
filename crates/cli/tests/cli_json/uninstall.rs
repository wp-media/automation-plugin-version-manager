//! Samples of `uninstall`, and what must keep apvm installed. Every run is
//! that of a copy of the binary in the scene's home.

use std::fs::{self, File};
use std::io::{IsTerminal, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::{Child, Output, Stdio};

use crate::common::{assert_exit, spawn_retrying_busy, stderr, stdout};
use crate::lab::json;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};

/// The commands of this file.
pub const ROWS: &[Row] = &[runs(
    "uninstall",
    &[
        sample(with_skills, &["-y"]),
        Sample {
            case: "bin-not-empty",
            ..sample(shared_bin, &["-y"])
        },
        Sample {
            case: "shared-skill",
            ..sample(shared_skill, &["-y"])
        },
        Sample {
            case: "refused-skill",
            ..sample(refused_skill, &["-y"])
        },
        Sample {
            case: "not-confirmed",
            exit: 1,
            ..sample(with_skills, &[])
        },
    ],
)];

/// A home with the global skill of every target.
fn with_skills() -> Option<Scene> {
    let scene = Scene::bare()?;
    assert_exit(&scene.sandbox().run(&["skill", "install", "-g"]), 0);
    Some(scene)
}

/// A home without a skill, with another tool next to the binary.
fn shared_bin() -> Option<Scene> {
    let scene = Scene::bare()?;
    let binary = scene.sandbox().installed_copy();
    fs::write(binary.with_file_name("other-tool"), "not ours").expect("other tool");
    Some(scene)
}

/// A home where the paths of both targets lead to one skill.
fn shared_skill() -> Option<Scene> {
    let scene = Scene::bare()?;
    let home = scene.sandbox().home();
    fs::create_dir_all(home.join(".claude/skills")).expect("skills");
    fs::create_dir(home.join(".agents")).expect("agents");
    symlink(home.join(".claude/skills"), home.join(".agents/skills")).expect("symlink");
    assert_exit(&scene.sandbox().run(&["skill", "install", "-g"]), 0);
    Some(scene)
}

/// [`with_skills`], one of them without its manifest: apvm does not remove
/// it.
fn refused_skill() -> Option<Scene> {
    let scene = with_skills()?;
    let manifest = scene.sandbox().global_skill_dir().join("SKILL.md");
    fs::remove_file(manifest).expect("no manifest");
    Some(scene)
}

#[test]
fn a_piped_yes_uninstalls_only_without_json() {
    let scene = with_skills().expect("scene");
    let sandbox = scene.sandbox();
    let binary = sandbox.installed_copy();
    let before = scene.files();

    let refused = sandbox.run_binary(&binary, &["uninstall", "--json"], "y\n");
    assert_exit(&refused, 1);
    let error = json(&refused)["error"].take();
    assert_eq!(error["code"], "confirmation_required");
    let message = error["message"].as_str().expect("a message");
    // The plan, and no question: nobody can answer.
    let told = stderr(&refused);
    assert!(told.contains("The following will be removed:"), "{told}");
    assert!(told.ends_with(&format!("\n\nError: {message}\n")), "{told}");
    assert!(!told.contains("[y/N]"), "{told}");
    assert!(scene.files() == before, "a refused uninstall changed files");

    let done = sandbox.run_binary(&binary, &["uninstall"], "y\n");
    assert_exit(&done, 0);
    assert_eq!(stdout(&done), "");
    assert!(!binary.exists());
}

/// Run `apvm uninstall <args>` where the skills can be removed but the binary
/// cannot: its directory is read-only. `None` as root, who writes there all
/// the same.
fn run_with_read_only_bin(args: &[&str]) -> Option<(Scene, Output)> {
    let scene = with_skills()?;
    let binary = scene.sandbox().installed_copy();
    let bin_dir = binary.parent().expect("bin");
    let mode = |mode| fs::set_permissions(bin_dir, fs::Permissions::from_mode(mode));
    mode(0o555).expect("read-only");
    let is_root = fs::write(bin_dir.join("probe"), "").is_ok();
    let args = [&["uninstall"], args].concat();
    let out = scene.sandbox().run_binary(&binary, &args, "");
    // Before any check, so that the home can be deleted.
    mode(0o755).expect("writable");
    if is_root {
        return None;
    }
    assert_exit(&out, 1);
    assert!(binary.exists());
    Some((scene, out))
}

#[test]
fn a_binary_that_cannot_be_removed_keeps_the_skills_removed_in_the_document() {
    let Some((scene, out)) = run_with_read_only_bin(&["-y", "--json"]) else {
        return;
    };
    let document = json(&out);
    assert_eq!(document["ok"], false);
    assert_eq!(document["bin_dir_removed"], false);
    assert_eq!(document["error"]["code"], "uninstall_failed");
    let message = document["error"]["message"].as_str().expect("a message");
    assert!(message.contains("Failed to remove the apvm binary"));
    let told = stderr(&out);
    assert!(told.ends_with(&format!("Error: {message}\n")), "{told}");
    assert!(!told.contains("has been uninstalled"), "{told}");
    assert_eq!(document.get("notices"), None);
    let sandbox = scene.sandbox();
    let skills = document["skills"].as_array().expect("skills");
    assert_eq!(skills.len(), 2);
    for (skill, dir) in skills.iter().zip([
        sandbox.global_skill_dir(),
        sandbox.global_agents_skill_dir(),
    ]) {
        assert_eq!(skill["path"], dir.display().to_string());
        assert_eq!(skill["outcome"], "removed");
        assert!(!dir.exists());
    }

    // The text output fails too, in the same words.
    let (text_scene, text) = run_with_read_only_bin(&["-y"]).expect("not root");
    assert_eq!(stdout(&text), "");
    assert_eq!(text_scene.named(&stderr(&text)), scene.named(&told));
}

#[test]
fn a_no_on_a_terminal_is_told_there_and_removes_nothing() {
    // Its other end is never opened: what is written into it comes back, so
    // apvm reads the answer, and the test what apvm said.
    let mut terminal = File::options()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .expect("a pseudo-terminal");
    let usable = terminal.is_terminal();
    // On Linux it is one; a skip there would hide that nothing was tested.
    assert!(usable || !cfg!(target_os = "linux"), "not a terminal");
    if !usable {
        eprintln!("skipped: /dev/ptmx is not a terminal here");
        return;
    }
    terminal.write_all(b"n\n").expect("typed");

    let scene = with_skills().expect("scene");
    let binary = scene.sandbox().installed_copy();
    let before = scene.files();
    let out = spawn_retrying_busy(|| {
        let mut run = scene.sandbox().command_for(&binary);
        run.args(["uninstall", "--json"])
            .stdin(terminal.try_clone()?)
            .stdout(Stdio::piped())
            .stderr(terminal.try_clone()?)
            .spawn()
    })
    .and_then(Child::wait_with_output)
    .expect("apvm runs");
    assert_exit(&out, 0);
    let document = json(&out);
    assert_eq!(document["operation"], "uninstall");
    assert_eq!(document["aborted"], true);
    assert!(
        scene.files() == before,
        "a declined uninstall changed files"
    );

    // A line after all apvm said, so that reading ends whatever that was.
    let end = "that was all\r\n";
    terminal.write_all(b"that was all\n").expect("typed");
    let mut told = String::new();
    while !told.ends_with(end) {
        let mut some = [0; 1024];
        let length = terminal.read(&mut some).expect("what apvm said");
        told.push_str(&String::from_utf8_lossy(&some[..length]));
    }
    assert!(told.contains("Uninstall cancelled."), "{told}");
}

#[test]
fn stderr_is_that_of_the_text_output() {
    let setups: [fn() -> Option<Scene>; 4] = [with_skills, shared_bin, shared_skill, refused_skill];
    for setup in setups {
        let run = |args: &[&str]| {
            let scene = setup().expect("scene");
            let out = scene.run("uninstall", args, Stderr::Open);
            assert_exit(&out, 0);
            (scene.named(&stderr(&out)), stdout(&out))
        };
        let (text, nothing) = run(&["uninstall", "-y"]);
        let (told, document) = run(&["uninstall", "-y", "--json"]);
        assert_eq!(told, text);
        assert_eq!(nothing, "");
        assert!(!document.is_empty());
    }
}

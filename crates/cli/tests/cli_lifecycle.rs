//! End-to-end tests of the commands that change the user's machine:
//! `apvm skill install|uninstall`, `apvm uninstall`, and the background
//! update check's opt-outs.
//!
//! Each test runs inside a hermetic [`common::Sandbox`]. `apvm uninstall`
//! only ever runs against a **throwaway copy** of the binary placed in the
//! fake home's `.apvm/bin/` (the installer layout), so even a regression in
//! its confirmation logic can delete nothing but that copy.
#![cfg(unix)]

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use common::{Sandbox, assert_exit, repo_skill_file, stderr};

/// Files the binary embeds and installs, relative to the skill directory.
const SKILL_FILES: [&str; 4] = [
    "SKILL.md",
    "references/git-refs.md",
    "references/json.md",
    "references/sites.md",
];

/// Assert `dir` holds a byte-exact copy of every embedded skill file.
#[track_caller]
fn assert_skill_installed(dir: &Path) {
    for rel in SKILL_FILES {
        let installed = std::fs::read(dir.join(rel))
            .unwrap_or_else(|e| panic!("{} missing: {e}", dir.join(rel).display()));
        assert_eq!(
            installed,
            repo_skill_file(rel),
            "{rel} differs from the repository copy"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// skill install / uninstall
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn skill_install_writes_the_project_local_skill_and_warns_outside_git() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["skill", "install"]);
    assert_exit(&out, 0);

    assert_skill_installed(&sandbox.local_skill_dir());
    assert!(
        !sandbox.global_skill_dir().exists(),
        "a project-local install must not touch ~/.claude"
    );
    let err = stderr(&out);
    assert!(
        err.contains("does not appear to be inside a git repository"),
        "{err}"
    );
    assert!(
        err.contains(&format!("bundled with apvm {}", env!("CARGO_PKG_VERSION"))),
        "{err}"
    );
}

#[test]
fn skill_install_inside_a_git_repository_does_not_warn() {
    let sandbox = Sandbox::new();
    std::fs::create_dir(sandbox.cwd().join(".git")).unwrap();
    let out = sandbox.run(&["skill", "install"]);
    assert_exit(&out, 0);
    assert!(!stderr(&out).contains("git repository"), "{}", stderr(&out));
}

#[test]
fn skill_install_replaces_a_stale_installation() {
    // `apvm update` relies on this to refresh an outdated skill.
    let sandbox = Sandbox::new();
    let dir = sandbox.local_skill_dir();
    std::fs::create_dir_all(dir.join("references")).unwrap();
    std::fs::write(dir.join("SKILL.md"), "stale").unwrap();
    std::fs::write(dir.join("obsolete.md"), "from an older release").unwrap();

    assert_exit(&sandbox.run(&["skill", "install"]), 0);
    assert_skill_installed(&dir);
    assert!(
        !dir.join("obsolete.md").exists(),
        "files dropped from the skill must not linger"
    );
}

#[test]
fn skill_uninstall_removes_only_the_apvm_skill_and_is_idempotent() {
    let sandbox = Sandbox::new();
    assert_exit(&sandbox.run(&["skill", "install"]), 0);
    let sibling = sandbox.cwd().join(".claude/skills/other-skill/SKILL.md");
    std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
    std::fs::write(&sibling, "someone else's skill").unwrap();

    let out = sandbox.run(&["skill", "uninstall"]);
    assert_exit(&out, 0);
    assert!(!sandbox.local_skill_dir().exists());
    assert!(sibling.exists(), "sibling skills must never be removed");

    let out = sandbox.run(&["skill", "uninstall"]);
    assert_exit(&out, 0);
    assert!(stderr(&out).contains("nothing to do"), "{}", stderr(&out));
}

#[test]
fn skill_global_install_and_uninstall_use_the_home_directory() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["skill", "install", "--global"]);
    assert_exit(&out, 0);
    assert_skill_installed(&sandbox.global_skill_dir());
    assert!(
        !sandbox.cwd().join(".claude").exists(),
        "a global install must not touch the working directory"
    );

    let out = sandbox.run(&["skill", "uninstall", "-g"]);
    assert_exit(&out, 0);
    assert!(!sandbox.global_skill_dir().exists());
    assert!(
        sandbox.home().join(".claude/skills").exists(),
        "parent directories must be kept"
    );
}

#[test]
fn skill_uninstall_refuses_a_directory_without_a_manifest() {
    // Guard against deleting a user-made directory that merely shares the
    // skill's name.
    let sandbox = Sandbox::new();
    let dir = sandbox.local_skill_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "mine").unwrap();

    let out = sandbox.run(&["skill", "uninstall"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("does not look like an installed skill (no SKILL.md)"),
        "{}",
        stderr(&out)
    );
    assert!(dir.join("notes.txt").exists());
}

// ─────────────────────────────────────────────────────────────────────────────
// skill --target (Claude Code and other agents)
// ─────────────────────────────────────────────────────────────────────────────

/// Output labels of the targets, in install order.
const CLAUDE_LABEL: &str = "Claude Code";
const AGENTS_LABEL: &str = "other agents (.agents)";

/// `[(--target value, label, skill dir)]` of both targets for a scope.
fn target_dirs(sandbox: &Sandbox, global: bool) -> [(&'static str, &'static str, PathBuf); 2] {
    if global {
        [
            ("claude", CLAUDE_LABEL, sandbox.global_skill_dir()),
            ("agents", AGENTS_LABEL, sandbox.global_agents_skill_dir()),
        ]
    } else {
        [
            ("claude", CLAUDE_LABEL, sandbox.local_skill_dir()),
            ("agents", AGENTS_LABEL, sandbox.local_agents_skill_dir()),
        ]
    }
}

/// `args` plus `-g` when `global`.
fn scoped<'a>(args: &[&'a str], global: bool) -> Vec<&'a str> {
    let mut all = args.to_vec();
    if global {
        all.push("-g");
    }
    all
}

/// Every skill directory of the *other* scope (must stay untouched).
fn other_scope_dirs(sandbox: &Sandbox, global: bool) -> Vec<PathBuf> {
    target_dirs(sandbox, !global)
        .into_iter()
        .map(|(_, _, dir)| dir)
        .collect()
}

/// A user-made directory at `dir` without `SKILL.md`, which install and
/// uninstall must refuse and leave byte-intact (checked by [`assert_foreign_dir_intact`]).
fn make_foreign_dir(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "mine").unwrap();
}

/// Assert `dir` still holds exactly what [`make_foreign_dir`] wrote.
#[track_caller]
fn assert_foreign_dir_intact(dir: &Path) {
    let entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["notes.txt"], "{} was modified", dir.display());
    assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"mine");
}

#[test]
fn skill_default_install_writes_both_targets_in_each_scope() {
    for global in [false, true] {
        let sandbox = Sandbox::new();
        let out = sandbox.run(&scoped(&["skill", "install"], global));
        assert_exit(&out, 0);
        let err = stderr(&out);

        for (_, label, dir) in target_dirs(&sandbox, global) {
            assert_skill_installed(&dir);
            assert!(
                err.contains(&format!(
                    "{label}: installed {} file(s) to {}",
                    SKILL_FILES.len(),
                    dir.display()
                )),
                "global={global}: {err}"
            );
        }
        for dir in other_scope_dirs(&sandbox, global) {
            assert!(!dir.exists(), "global={global} touched {}", dir.display());
        }
        // The git-repository warning is about the cwd, not a target: once.
        let expected_warnings = usize::from(!global);
        assert_eq!(
            err.matches("does not appear to be inside a git repository")
                .count(),
            expected_warnings,
            "global={global}: {err}"
        );
        assert!(err.contains("agent skill 'apvm-cli'"), "{err}");
    }
}

#[test]
fn skill_install_with_a_target_writes_only_that_target() {
    for global in [false, true] {
        for chosen in ["claude", "agents"] {
            let sandbox = Sandbox::new();
            let out = sandbox.run(&scoped(&["skill", "install", "--target", chosen], global));
            assert_exit(&out, 0);

            for (target, label, dir) in target_dirs(&sandbox, global) {
                if target == chosen {
                    assert_skill_installed(&dir);
                } else {
                    assert!(!dir.exists(), "--target {chosen} wrote {}", dir.display());
                    assert!(!stderr(&out).contains(label), "{}", stderr(&out));
                }
            }
            for dir in other_scope_dirs(&sandbox, global) {
                assert!(!dir.exists(), "global={global} touched {}", dir.display());
            }
        }
    }
}

#[test]
fn skill_default_uninstall_removes_both_targets_keeps_siblings_and_is_idempotent() {
    for global in [false, true] {
        let sandbox = Sandbox::new();
        assert_exit(&sandbox.run(&scoped(&["skill", "install"], global)), 0);
        let siblings: Vec<PathBuf> = target_dirs(&sandbox, global)
            .into_iter()
            .map(|(_, _, dir)| dir.with_file_name("other-skill").join("SKILL.md"))
            .collect();
        for sibling in &siblings {
            std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
            std::fs::write(sibling, "someone else's skill").unwrap();
        }

        let out = sandbox.run(&scoped(&["skill", "uninstall"], global));
        assert_exit(&out, 0);
        for (_, label, dir) in target_dirs(&sandbox, global) {
            assert!(!dir.exists(), "global={global}: {} kept", dir.display());
            assert!(
                stderr(&out).contains(&format!("{label}: removed {}", dir.display())),
                "{}",
                stderr(&out)
            );
        }
        for sibling in &siblings {
            assert_eq!(std::fs::read(sibling).unwrap(), b"someone else's skill");
        }

        let out = sandbox.run(&scoped(&["skill", "uninstall"], global));
        assert_exit(&out, 0);
        assert_eq!(
            stderr(&out).matches("nothing to do").count(),
            2,
            "{}",
            stderr(&out)
        );
    }
}

#[test]
fn skill_uninstall_with_a_target_removes_only_that_target() {
    for global in [false, true] {
        for chosen in ["claude", "agents"] {
            let sandbox = Sandbox::new();
            assert_exit(&sandbox.run(&scoped(&["skill", "install"], global)), 0);

            let out = sandbox.run(&scoped(&["skill", "uninstall", "--target", chosen], global));
            assert_exit(&out, 0);
            for (target, _, dir) in target_dirs(&sandbox, global) {
                if target == chosen {
                    assert!(!dir.exists(), "--target {chosen} kept {}", dir.display());
                } else {
                    assert_skill_installed(&dir);
                }
            }
        }
    }
}

#[test]
fn skill_install_refusing_one_target_still_installs_the_other() {
    for global in [false, true] {
        for refused in ["claude", "agents"] {
            let sandbox = Sandbox::new();
            let dirs = target_dirs(&sandbox, global);
            let (_, refused_label, refused_dir) = dirs.iter().find(|d| d.0 == refused).unwrap();
            make_foreign_dir(refused_dir);

            let out = sandbox.run(&scoped(&["skill", "install"], global));
            assert_exit(&out, 1);
            let err = stderr(&out);
            assert!(
                err.contains(&format!(
                    "Could not install the skill for 1 of 2 target(s): {refused_label}"
                )),
                "global={global}, refused={refused}: {err}"
            );
            assert!(
                err.contains(&format!("{refused_label}: {}", refused_dir.display())),
                "the failure line must name the target and its directory: {err}"
            );
            assert_foreign_dir_intact(refused_dir);
            for (target, _, dir) in &dirs {
                if *target != refused {
                    assert_skill_installed(dir);
                }
            }
        }
    }
}

#[test]
fn skill_uninstall_refusing_one_target_still_removes_the_other() {
    for global in [false, true] {
        let sandbox = Sandbox::new();
        assert_exit(
            &sandbox.run(&scoped(&["skill", "install", "--target", "agents"], global)),
            0,
        );
        let [(_, _, claude_dir), (_, _, agents_dir)] = target_dirs(&sandbox, global);
        make_foreign_dir(&claude_dir);

        let out = sandbox.run(&scoped(&["skill", "uninstall"], global));
        assert_exit(&out, 1);
        let err = stderr(&out);
        assert!(
            err.contains("Could not remove the skill for 1 of 2 target(s): Claude Code"),
            "{err}"
        );
        assert!(!agents_dir.exists(), "global={global}: agents copy kept");
        assert_foreign_dir_intact(&claude_dir);
    }
}

#[test]
fn skill_global_install_through_a_symlinked_agents_skills_parent() {
    // `~/.agents/skills` → `~/.claude/skills`: both targets are one
    // directory; installing both must still leave one valid copy.
    let sandbox = Sandbox::new();
    let claude_skills = sandbox.home().join(".claude/skills");
    std::fs::create_dir_all(&claude_skills).unwrap();
    std::fs::create_dir_all(sandbox.home().join(".agents")).unwrap();
    std::os::unix::fs::symlink(&claude_skills, sandbox.home().join(".agents/skills")).unwrap();

    assert_exit(&sandbox.run(&["skill", "install", "-g"]), 0);
    assert_skill_installed(&sandbox.global_skill_dir());
    assert_skill_installed(&sandbox.global_agents_skill_dir());
    assert!(
        std::fs::symlink_metadata(sandbox.home().join(".agents/skills"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the user's parent symlink must be kept"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// uninstall (against a throwaway copy of the binary)
// ─────────────────────────────────────────────────────────────────────────────

/// See [`Sandbox::installed_copy`] for why this matters on macOS.
#[test]
fn an_installed_copy_made_again_is_a_new_file() {
    let sandbox = Sandbox::new();
    // Kept open, so the file system cannot give its inode to the new file.
    let first = std::fs::File::open(sandbox.installed_copy()).expect("first copy");
    let second = std::fs::metadata(sandbox.installed_copy()).expect("second copy");
    assert_ne!(first.metadata().expect("still open").ino(), second.ino());
}

#[test]
fn uninstall_without_a_yes_answer_changes_nothing() {
    // Empty input, plain Enter, and "n" must all cancel.
    for answer in ["", "\n", "n\n", "nope\n"] {
        let sandbox = Sandbox::new();
        let binary = sandbox.installed_copy();
        assert_exit(&sandbox.run(&["skill", "install", "-g"]), 0);

        let out = sandbox.run_binary(&binary, &["uninstall"], answer);
        assert_exit(&out, 0);
        let err = stderr(&out);
        assert!(err.contains("Uninstall cancelled."), "{answer:?}: {err}");
        assert!(binary.exists(), "{answer:?} removed the binary");
        assert_skill_installed(&sandbox.global_skill_dir());
    }
}

#[test]
fn uninstall_plan_lists_the_binary_and_global_skill() {
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_copy();
    assert_exit(&sandbox.run(&["skill", "install", "-g"]), 0);

    let out = sandbox.run_binary(&binary, &["uninstall"], "n\n");
    assert_exit(&out, 0);
    let err = stderr(&out);
    assert!(err.contains(&binary.display().to_string()), "{err}");
    assert!(
        err.contains(&sandbox.global_skill_dir().display().to_string()),
        "{err}"
    );
    assert!(err.contains(env!("CARGO_PKG_VERSION")), "{err}");
}

#[test]
fn uninstall_confirmed_removes_binary_bin_dir_and_global_skill_only() {
    for (args, stdin) in [
        (&["uninstall", "--yes"][..], ""),
        (&["uninstall"][..], "y\n"),
    ] {
        // The default license file, in the home.
        let sandbox = Sandbox::new().without_env("APVM_LICENSES");
        let binary = sandbox.installed_copy();
        assert_exit(&sandbox.run(&["skill", "install", "-g"]), 0);
        assert_exit(&sandbox.run(&["skill", "install"]), 0);
        assert_exit(&sandbox.run(&["config", "set", "cache", "false"]), 0);
        let add = [
            "license",
            "add",
            "reseller",
            "--email",
            "qa@example.test",
            "--key-stdin",
        ];
        assert_exit(&sandbox.run_binary(&binary, &add, "fakekey1\n"), 0);

        let out = sandbox.run_binary(&binary, args, stdin);
        assert_exit(&out, 0);
        assert!(
            stderr(&out).contains("has been uninstalled"),
            "{}",
            stderr(&out)
        );

        assert!(!binary.exists(), "binary must be deleted");
        assert!(
            !binary.parent().unwrap().exists(),
            "empty bin/ must be removed"
        );
        assert!(
            !sandbox.global_skill_dir().exists(),
            "global skill must be removed"
        );
        // Documented as kept: configuration, licenses and project-local skills.
        assert!(sandbox.config_file().exists(), "config must be kept");
        let licenses = sandbox.home().join(".apvm").join("licenses.json");
        assert!(licenses.exists(), "licenses must be kept");
        assert_skill_installed(&sandbox.local_skill_dir());
    }
    assert!(
        Path::new(common::APVM).exists(),
        "the build output must never be touched"
    );
}

#[test]
fn uninstall_keeps_a_non_empty_bin_directory() {
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_copy();
    let neighbour = binary.with_file_name("other-tool");
    std::fs::write(&neighbour, "not ours").unwrap();

    let out = sandbox.run_binary(&binary, &["uninstall", "-y"], "");
    assert_exit(&out, 0);
    assert!(!binary.exists());
    assert!(neighbour.exists(), "unrelated files in bin/ must survive");
}

#[test]
fn uninstall_removes_both_global_targets_keeps_siblings_and_project_copies() {
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_copy();
    assert_exit(&sandbox.run(&["skill", "install", "-g"]), 0);
    assert_exit(&sandbox.run(&["skill", "install"]), 0);
    let siblings: Vec<PathBuf> = target_dirs(&sandbox, true)
        .into_iter()
        .map(|(_, _, dir)| dir.with_file_name("other-skill").join("SKILL.md"))
        .collect();
    for sibling in &siblings {
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        std::fs::write(sibling, "someone else's skill").unwrap();
    }

    let out = sandbox.run_binary(&binary, &["uninstall", "-y"], "");
    assert_exit(&out, 0);
    let err = stderr(&out);

    for (_, label, dir) in target_dirs(&sandbox, true) {
        assert!(!dir.exists(), "{} kept", dir.display());
        let shown = dir.display().to_string();
        assert!(
            err.contains(&format!("{shown}  (global agent skill for {label})")),
            "plan row missing: {err}"
        );
        assert!(
            err.contains(&format!(
                "Removed the global agent skill for {label}: {shown}"
            )),
            "{err}"
        );
    }
    for sibling in &siblings {
        assert_eq!(std::fs::read(sibling).unwrap(), b"someone else's skill");
    }
    // Project-local copies are kept, and the plan says so.
    for (_, _, dir) in target_dirs(&sandbox, false) {
        assert_skill_installed(&dir);
    }
    assert!(
        err.contains("./.claude/skills/apvm-cli, ./.agents/skills/apvm-cli"),
        "{err}"
    );
    assert!(!err.contains("Claude Code skill"), "{err}");
    assert!(!binary.exists(), "binary must be deleted");
}

#[test]
fn uninstall_refusing_a_symlinked_target_still_removes_the_other_and_the_binary() {
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_copy();
    assert_exit(
        &sandbox.run(&["skill", "install", "-g", "--target", "claude"]),
        0,
    );
    // `~/.agents/skills/apvm-cli` → a user's own skill directory elsewhere.
    let linked = sandbox.scratch().join("my-skill");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join("SKILL.md"), "mine").unwrap();
    let link = sandbox.global_agents_skill_dir();
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&linked, &link).unwrap();

    let out = sandbox.run_binary(&binary, &["uninstall", "-y"], "");
    // Current semantics: a skill-removal refusal only warns.
    assert_exit(&out, 0);
    let err = stderr(&out);
    assert!(
        err.contains("Could not remove the global agent skill for other agents (.agents)"),
        "{err}"
    );
    assert!(err.contains("symbolic link"), "{err}");
    assert!(err.contains("Continuing with the uninstall."), "{err}");
    assert!(err.contains("has been uninstalled"), "{err}");

    assert!(!sandbox.global_skill_dir().exists(), "Claude copy kept");
    assert!(!binary.exists(), "binary must be deleted");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the refused link must be left in place"
    );
    assert_eq!(std::fs::read(linked.join("SKILL.md")).unwrap(), b"mine");
}

#[test]
fn uninstall_refusing_the_first_target_still_removes_the_agents_copy_and_the_binary() {
    // Claude comes first in detection order: a refusal there must not stop
    // the removal of the later agents copy.
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_copy();
    assert_exit(
        &sandbox.run(&["skill", "install", "-g", "--target", "agents"]),
        0,
    );
    // `~/.claude/skills/apvm-cli` → a user's own skill directory elsewhere.
    let linked = sandbox.scratch().join("my-skill");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join("SKILL.md"), "mine").unwrap();
    let link = sandbox.global_skill_dir();
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&linked, &link).unwrap();

    let out = sandbox.run_binary(&binary, &["uninstall", "-y"], "");
    assert_exit(&out, 0);
    let err = stderr(&out);
    assert!(
        err.contains("Could not remove the global agent skill for Claude Code:"),
        "{err}"
    );
    assert!(err.contains("symbolic link"), "{err}");
    assert!(
        err.contains(&format!(
            "Removed the global agent skill for other agents (.agents): {}",
            sandbox.global_agents_skill_dir().display()
        )),
        "{err}"
    );
    assert!(err.contains("has been uninstalled"), "{err}");

    assert!(
        !sandbox.global_agents_skill_dir().exists(),
        "agents copy kept"
    );
    assert!(!binary.exists(), "binary must be deleted");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the refused link must be left in place"
    );
    assert_eq!(std::fs::read(linked.join("SKILL.md")).unwrap(), b"mine");
}

#[test]
fn uninstall_through_a_symlinked_agents_skills_parent_removes_the_directory_once() {
    // `~/.agents/skills` → `~/.claude/skills`: both targets name one directory.
    let sandbox = Sandbox::new();
    let binary = sandbox.installed_copy();
    let claude_skills = sandbox.home().join(".claude/skills");
    std::fs::create_dir_all(&claude_skills).unwrap();
    std::fs::create_dir_all(sandbox.home().join(".agents")).unwrap();
    std::os::unix::fs::symlink(&claude_skills, sandbox.home().join(".agents/skills")).unwrap();
    assert_exit(&sandbox.run(&["skill", "install", "-g"]), 0);

    let out = sandbox.run_binary(&binary, &["uninstall", "-y"], "");
    assert_exit(&out, 0);
    let err = stderr(&out);

    assert!(
        err.contains(&format!(
            "{}  (global agent skill for other agents (.agents); same directory as above)",
            sandbox.global_agents_skill_dir().display()
        )),
        "{err}"
    );
    assert_eq!(
        err.matches("Removed the global agent skill").count(),
        1,
        "{err}"
    );
    assert!(
        err.contains(&format!(
            "Removed the global agent skill for Claude Code and other agents (.agents): {}",
            sandbox.global_skill_dir().display()
        )),
        "{err}"
    );
    assert!(!err.contains("Could not remove"), "{err}");
    assert!(!sandbox.global_skill_dir().exists());
    assert!(
        std::fs::symlink_metadata(sandbox.home().join(".agents/skills"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the user's parent symlink must be kept"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Background update check
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn update_check_never_runs_when_stderr_is_not_a_terminal() {
    // CI and pipes must stay silent and offline even without the explicit
    // opt-out: no check means no state file is ever written.
    let sandbox = Sandbox::new();
    let out = sandbox
        .command_for(Path::new(common::APVM))
        .arg("list")
        .env_remove("APVM_NO_UPDATE_CHECK")
        .output()
        .expect("run apvm");
    assert_exit(&out, 0);
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
    assert!(!sandbox.home().join(".apvm/update-check.json").exists());
}

// ─────────────────────────────────────────────────────────────────────────────
// Plain output in pipes
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn stderr_messages_carry_no_escape_codes_when_piped() {
    // Status lines (✓/info/warn), the uninstall plan and its prompt must stay
    // plain in pipes and logs — whether or not NO_COLOR is set — since
    // stderr is not a terminal here.
    for sandbox in [Sandbox::new(), Sandbox::new().without_env("NO_COLOR")] {
        let binary = sandbox.installed_copy();
        let outputs = [
            sandbox.run(&["skill", "install"]),
            sandbox.run(&["skill", "install", "-g"]),
            sandbox.run(&["skill", "uninstall"]),
            sandbox.run_binary(&binary, &["uninstall"], "n\n"),
        ];
        for out in &outputs {
            assert_exit(out, 0);
            let err = stderr(out);
            assert!(!err.is_empty(), "expected status output");
            assert!(
                !err.contains('\x1b'),
                "escape codes in piped stderr:\n{err:?}"
            );
        }
    }
}

//! Samples of `build`, over a throwaway repository of Imagify whose packaging
//! script and tools are stand-ins, and what its documents never lose.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::Value;

use crate::common::{assert_exit, git_in, stderr, stdout};
use crate::lab::json;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};

/// The commands of this file.
pub const ROWS: &[Row] = &[runs(
    "build",
    &[
        sample(
            repository,
            &[
                "imagify",
                "develop",
                "<SCRATCH>/out",
                "--repo",
                "<SCRATCH>/repo",
                "--trust-fork",
                "--ver",
                "2.0.0",
                "--variants",
                "any",
            ],
        ),
        Sample {
            case: "warm-cache",
            ..sample(
                repository,
                &[
                    "imagify",
                    "branch:develop",
                    "<SCRATCH>/out",
                    "--warm-cache",
                    "--ver",
                    "1.2.3",
                ],
            )
        },
        Sample {
            case: "warm-cache-off",
            ..sample(
                uncached,
                &[
                    "imagify",
                    "branch:develop",
                    "--warm-cache",
                    "--ver",
                    "1.2.3",
                ],
            )
        },
        Sample {
            case: "from-cache",
            ..sample(warmed, FROM_CACHE)
        },
        Sample {
            case: "failed",
            exit: 1,
            ..sample(
                broken,
                &[
                    "imagify",
                    "HEAD",
                    "--repo",
                    "<SCRATCH>/repo",
                    "--trust-fork",
                    "--ver",
                    "2.0.0",
                ],
            )
        },
        Sample {
            case: "not-approved",
            exit: 1,
            ..sample(
                repository,
                &["imagify", "develop", "--repo", "<SCRATCH>/repo"],
            )
        },
        Sample {
            case: "refused-version",
            exit: 1,
            ..sample(repository, &["imagify", "develop", "--ver", "2 0"])
        },
    ],
)];

/// A build that needs nothing but [`warmed`]'s cache.
const FROM_CACHE: &[&str] = &[
    "imagify",
    "branch:develop",
    "<SCRATCH>/out",
    "--ver",
    "1.2.3",
];

/// The packaging script of [`repository`]: it writes the zip it is asked for.
const SCRIPT: &str = "echo packing $1\n\
    mkdir -p generatedpackages && printf 'not a zip' > \"generatedpackages/$1\"\n";

/// `<SCRATCH>/repo`: a repository with the branch `develop` of an Imagify
/// 1.2.3, always the same commit. It is GitHub's to git, so a build of
/// `branch:develop` with a version asks nobody else.
fn repository() -> Option<Scene> {
    packaged_by(SCRIPT)
}

/// [`repository`], whose script fails.
fn broken() -> Option<Scene> {
    packaged_by("echo 'cannot pack:\n  no space' >&2\nexit 3\n")
}

/// [`repository`], once the cache has a build of it.
fn warmed() -> Option<Scene> {
    let scene = repository()?;
    let args = ["build", FROM_CACHE[0], FROM_CACHE[1], "--warm-cache"];
    let args = [&args[..], &["--ver", "1.2.3"]].concat();
    assert_exit(&scene.run("build", &args, Stderr::Open), 0);
    Some(scene)
}

/// [`repository`], with the cache off.
fn uncached() -> Option<Scene> {
    let scene = repository()?;
    let args = ["config", "set", "cache", "false"];
    assert_exit(&scene.run("config", &args, Stderr::Open), 0);
    Some(scene)
}

/// [`repository`], with `script` to package it.
fn packaged_by(script: &str) -> Option<Scene> {
    let scene = Scene::bare()?;
    add_repository(&scene, script);
    Some(scene)
}

/// A packaging script that writes the file `zip`. The bytes are in the
/// script, as a test machine may have no tool to make a zip.
pub fn script_of(zip: &[u8]) -> String {
    let bytes: String = zip.iter().map(|byte| format!("\\{byte:03o}")).collect();
    format!("mkdir -p generatedpackages && printf '{bytes}' > \"generatedpackages/$1\"\n")
}

/// Make [`repository`] and the tools of its build in `scene`, with `script`
/// to package it.
pub fn add_repository(scene: &Scene, script: &str) {
    scene.without_gh();
    let tools = scene.sandbox().scratch().join("bin");
    for tool in ["composer", "npm", "curl", "rsync", "zip"] {
        let tool = tools.join(tool);
        fs::write(&tool, "#!/bin/sh\nexit 1\n").expect("tool");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("executable");
    }

    let repo = scene.sandbox().scratch().join("repo");
    fs::create_dir_all(repo.join("bin")).expect("repository");
    let header = "<?php\n/**\n * Plugin Name: Imagify\n * Version: 1.2.3\n */\n\
                  define( 'IMAGIFY_VERSION', '1.2.3' );\n";
    fs::write(repo.join("imagify.php"), header).expect("plugin");
    fs::write(repo.join("bin/build-zip.sh"), script).expect("script");
    git(&repo, &["init", "-q", "-b", "develop"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "Imagify"]);

    let github = "https://github.com/wp-media/imagify-plugin.git";
    let config = format!(
        "[url \"file://{}\"]\n\tinsteadOf = {github}\n",
        repo.display()
    );
    fs::write(scene.sandbox().home().join(".gitconfig"), config).expect("git's config");
}

/// Run `git <args>` in `repo`, at a fixed time and without this machine's
/// settings, so that a commit is always the same.
fn git(repo: &Path, args: &[&str]) {
    let time = "2026-01-02T03:04:05Z";
    let out = git_in(repo)
        .args(args)
        .env("GIT_DEFAULT_HASH", "sha1")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.test")
        .env("GIT_AUTHOR_DATE", time)
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.test")
        .env("GIT_COMMITTER_DATE", time)
        .output()
        .expect("git runs");
    assert_exit(&out, 0);
}

/// The arguments of a trusted build of [`repository`], then `more`.
fn trusted<'a>(more: &[&'a str]) -> Vec<&'a str> {
    let args = [
        "build",
        "imagify",
        "develop",
        "<SCRATCH>/out",
        "--repo",
        "<SCRATCH>/repo",
        "--trust-fork",
    ];
    [&args[..], more].concat()
}

/// The messages of the notices of `kind` in `document`.
pub fn told(document: &Value, kind: &str) -> Vec<String> {
    let notices = document["notices"].as_array().cloned().unwrap_or_default();
    let of_kind = notices.iter().filter(|notice| notice["kind"] == kind);
    of_kind
        .map(|notice| notice["message"].as_str().expect("text").to_string())
        .collect()
}

#[test]
fn stderr_has_what_the_text_output_prints_before_its_summary() {
    for more in [&["--ver", "2.0.0"][..], &["--verbose"]] {
        let run = |more: &[&str]| {
            let scene = repository().expect("scene");
            let out = scene.run("build", &trusted(more), Stderr::Open);
            assert_exit(&out, 0);
            (scene.named(&stdout(&out)), scene.named(&stderr(&out)))
        };
        let (text, text_errors) = run(more);
        let (document, errors) = run(&[more, &["--json"]].concat());
        assert!(document.starts_with("{\n  \"schema\": 1,"), "{document}");
        let (before, _) = text.split_once("\n\nBuild complete").expect("a summary");
        assert!(before.contains("  Output: <SCRATCH>/out"), "{before}");
        for line in before.lines().chain(text_errors.lines()) {
            assert!(errors.lines().any(|it| it == line), "{line:?}:\n{errors}");
        }
        assert!(!errors.contains("Build complete"), "{errors}");
    }
}

#[test]
fn a_build_stopped_at_a_limit_says_how_to_raise_it() {
    let scene = packaged_by("sleep 30\n").expect("scene");
    let args = trusted(&["--step-timeout", "2", "--json"]);
    let out = scene.run("build", &args, Stderr::Open);
    assert_exit(&out, 1);
    let document = json(&out);
    assert_eq!(document["error"]["code"], "build_timed_out");
    let advice = "advice: raise the limit with --step-timeout <SECS>";
    assert_eq!(told(&document, "hint"), [advice]);
    let errors = stderr(&out);
    let last: Vec<&str> = errors.lines().rev().take(2).collect();
    assert!(
        last[0].starts_with("Error: The build was stopped: step '"),
        "{errors}"
    );
    assert_eq!(last[1], advice, "{errors}");
}

/// Prints every token it can find on stderr and fails: those of the
/// environment, alone and as git sends them, and apvm's own configuration.
const LEAKS: &str = "sent() { printf 'x-access-token:%s' \"$1\" | base64 | tr -d '\\n'; }\n\
    echo \"A=$GITHUB_TOKEN B=$GH_TOKEN C=$(sent \"$GITHUB_TOKEN\")\" >&2\n\
    cat \"$HOME/.apvm/config.json\" >&2\n\
    exit 1\n";

#[test]
fn a_token_a_script_prints_is_shown_and_logged_nowhere() {
    let Some(scene) = Scene::site("imagify active") else {
        return;
    };
    add_repository(&scene, LEAKS);
    let sandbox = scene.sandbox();
    // Trusted as the plugin's own repository: its scripts get the tokens.
    let repo = sandbox.scratch().join("repo");
    let origin = "https://github.com/wp-media/imagify-plugin";
    git(&repo, &["remote", "add", "origin", origin]);
    let own = "ghp_FAKEOWNFAKEOWN12";
    assert_exit(&sandbox.run(&["config", "set", "token", own]), 0);

    let tokens = ["ghp_FAKEFAKEFAKEFAKE1234", "gho_FAKEOTHERFAKE5678"];
    // What the base64 of `x-access-token:<token>` starts with.
    let sent = "eC1hY2Nlc3MtdG9rZW46";
    let repo = repo.to_str().expect("UTF-8");
    let path = format!("{}/bin:/usr/bin:/bin", sandbox.scratch().display());
    let source = ["imagify", "HEAD", "--repo", repo];
    let install = [&["wp", "install", "-s", "lab", "-y"], &source[..]].concat();
    let mut shown = Vec::new();
    for command in [
        [&["build"], &source[..]].concat(),
        [&["build", "--json"], &source[..]].concat(),
        [&["build", "--verbose"], &source[..]].concat(),
        install,
    ] {
        let out = sandbox.run_with_env(
            &command,
            &[
                ("GITHUB_TOKEN", tokens[0].as_ref()),
                ("GH_TOKEN", tokens[1].as_ref()),
                ("PATH", path.as_ref()),
            ],
        );
        assert_exit(&out, 1);
        shown.push(format!("{command:?}: {}{}", stdout(&out), stderr(&out)));
    }
    let logs = sandbox.home().join(".apvm/logs");
    let files = scene.files().into_iter();
    let logged = files.filter(|(file, _)| file.starts_with(&logs));
    let logged: Vec<u8> = logged
        .flat_map(|(_, text)| text.unwrap_or_default())
        .collect();
    shown.push(String::from_utf8(logged).expect("a UTF-8 log"));

    for text in shown {
        assert!(
            text.contains("A=[REDACTED] B=[REDACTED] C=[REDACTED]"),
            "{text}"
        );
        assert!(text.contains("github_token"), "{text}");
        for secret in [own, tokens[0], tokens[1], sent] {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
    }
}

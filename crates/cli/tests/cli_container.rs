//! `apvm container` and what `apvm uninstall` says of its images, against a
//! fake Docker or Podman. The `--json` documents: `cli_json/container.rs`.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use apvm_container::Php;
use apvm_container::test_support::{FakeEngine, recipe_hash};

use common::engine::{
    VOLUME, engine, engine_at_work, engine_with_images, engine_with_users_copies, make_remote,
    the_only_engine,
};
use common::{NO_ENGINE, NO_SETTINGS, Sandbox, assert_exit, stderr, stdout};

/// A `PATH` with the sandbox's fake engine first.
fn path(sandbox: &Sandbox) -> String {
    let tools = sandbox.scratch().join("bin");
    format!("{}:{}", tools.display(), sandbox.path())
}

/// What `apvm <args>` ends with, with the sandbox's fake engine.
fn run(sandbox: &Sandbox, args: &[&str]) -> Output {
    sandbox.run_with_env(args, &[("PATH", OsStr::new(&path(sandbox)))])
}

/// The text of a run that succeeds and says nothing on stderr, with the hash
/// of this apvm's images as `<THE-RECIPE>`.
#[track_caller]
fn told(sandbox: &Sandbox, args: &[&str]) -> String {
    let out = run(sandbox, args);
    assert_exit(&out, 0);
    assert_eq!(stderr(&out), "");
    stdout(&out).replace(&recipe_hash(), "<THE-RECIPE>")
}

#[test]
fn status_shows_the_engine_and_every_image() {
    let sandbox = Sandbox::new();
    let fake = engine_with_images(&sandbox, "docker");
    let text = told(&sandbox, &["container", "status"]);
    // As wide as the longest name
    let wide = |name: &str| format!("{name:<41}");
    let image = |tag: &str| wide(&format!("localhost/apvm-build:{tag}"));
    let digest = &Php::V7_4.digest()[.."sha256:".len() + 12];
    let download = format!("docker.io/library/php@{digest}");
    assert_eq!(
        text,
        [
            "Container engine: docker (ready)".to_string(),
            "  Address: unix:///var/run/docker.sock".into(),
            "  Note: podman is installed too; apvm uses docker, and does not look into podman"
                .into(),
            "  Images:".into(),
            format!("    {}  160.2 MiB  2026-12-27", image("<THE-RECIPE>-base")),
            format!(
                "    {}  35.3 MiB   2026-12-27",
                image("<THE-RECIPE>-php7.4")
            ),
            format!(
                "    {}  157.4 MiB  2026-12-27  of another apvm version",
                image("0123456789ab-base")
            ),
            format!(
                "    {}  51.5 MiB   2026-12-27  of another apvm version",
                image("0123456789ab-php8.4")
            ),
            format!(
                "    {}  91.6 MiB   2026-12-27  left over, a download",
                wide(&download)
            ),
            "  Total: 495.9 MiB".into(),
            "  Leftover containers: 2".into(),
            "  Leftover volumes: 1".into(),
            String::new(),
        ]
        .join("\n")
    );
    // The same without the subcommand, and nothing was changed
    assert_eq!(told(&sandbox, &["container"]), text);
    let changing = |call: &Vec<String>| call.iter().any(|word| word == "rm" || word == "pull");
    assert!(!fake.calls().iter().any(changing));
}

#[test]
fn clean_removes_all_that_is_apvms_and_nothing_else() {
    let sandbox = Sandbox::new();
    let fake = engine_with_images(&sandbox, "docker");
    let before = (fake.images(), fake.containers());

    let dry = told(&sandbox, &["container", "clean", "--dry-run"]);
    let first = "Would remove 5 image(s) (495.9 MiB), 2 leftover container(s) and 1 leftover volume(s) from docker.\n";
    assert!(dry.starts_with(first), "{dry}");
    let rest = format!(
        "\n    container apvm-build-1-01234567\n    container apvm-image-2-89abcdef\n    volume {VOLUME}\n"
    );
    assert!(dry.contains(&rest), "{dry}");
    assert!(
        dry.contains("\n  (dry run — nothing was deleted)\n"),
        "{dry}"
    );
    assert_eq!((fake.images(), fake.containers()), before);

    let done = told(&sandbox, &["container", "clean"]);
    let first = "Removed 5 image(s) (495.9 MiB), 2 leftover container(s) and 1 leftover volume(s) from docker.\n";
    assert!(done.starts_with(first) && done.contains(&rest), "{done}");
    assert!(!done.contains("in place"), "{done}");
    assert_eq!(fake.images(), ["nginx:1"]);
    assert_eq!(fake.containers(), ["web"]);

    let again = told(&sandbox, &["container", "clean"]);
    let first = "Nothing to remove: apvm has nothing in docker.\n";
    assert!(again.starts_with(first), "{again}");
    let status = told(&sandbox, &["container"]);
    assert!(status.ends_with("  Images: none\n"), "{status}");
}

#[test]
fn what_the_user_made_of_apvms_images_stays_and_frees_nothing() {
    let sandbox = Sandbox::new();
    let fake = engine_with_users_copies(&sandbox, "docker");
    let text = told(&sandbox, &["container", "clean"]);
    let first = "Removed 2 image(s) (0 B freed), 0 leftover container(s) and 0 leftover volume(s) from docker.\n";
    assert!(text.starts_with(first), "{text}");
    let remark = "2026-12-27  an image of yours has it too: removing it frees nothing\n";
    assert_eq!(text.matches(remark).count(), 2, "{text}");
    assert_eq!(fake.images(), ["me/tools:1", "debug:1"]);
    assert_eq!(fake.containers(), ["my-debugging"]);
}

#[test]
fn a_podman_on_another_machine_is_named_without_its_user() {
    let sandbox = Sandbox::new();
    make_remote(&engine_with_images(&sandbox, "podman"));
    let address =
        "\n  Address: ssh://[REDACTED]@build.example.test:22/run/user/1000/podman/podman.sock\n";
    for args in [&["container"][..], &["container", "clean", "--dry-run"]] {
        let path = path(&sandbox);
        let environment = [
            ("PATH", OsStr::new(&path)),
            ("CONTAINER_CONNECTION", OsStr::new("build")),
        ];
        let out = sandbox.run_with_env(args, &environment);
        assert_exit(&out, 0);
        let text = stdout(&out);
        assert!(text.contains(address), "{text}");
    }
}

/// As a Podman 4 whose environment names an address and a connection.
#[test]
fn a_podman_at_an_unknown_address_is_told_to_be_remote() {
    let sandbox = Sandbox::new();
    let podman = engine_with_images(&sandbox, "podman");
    make_remote(&podman);
    podman.answer("--version", "echo 'podman version 4.9.3'");
    let path = path(&sandbox);
    let environment = [
        ("PATH", OsStr::new(&path)),
        ("CONTAINER_CONNECTION", OsStr::new("build")),
    ];
    let out = sandbox.run_with_env(&["container"], &environment);
    let unknown = "\n  Address: unknown, it may be another machine's\n";
    assert!(stdout(&out).contains(unknown), "{}", stdout(&out));
    let out = sandbox.run_with_env(&["container", "--json"], &environment);
    let document: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("a document");
    let told = &document["container"];
    assert_eq!(
        (&told["address"], &told["remote"]),
        (&serde_json::Value::Null, &true.into())
    );
}

#[test]
fn a_volume_that_the_engine_does_not_remove_is_told_with_its_words() {
    let sandbox = Sandbox::new();
    let fake = engine_with_images(&sandbox, "docker");
    fake.refuse_volumes();
    let text = told(&sandbox, &["container", "clean"]);
    let first = "Removed 5 image(s) (495.9 MiB), 2 leftover container(s) and 0 leftover volume(s) from docker.\n";
    assert!(text.starts_with(first), "{text}");
    let kept = format!(
        "  Left 1 item(s) in place:\n    - volume {VOLUME}: the engine did not remove it: \
         Error response from daemon: remove {VOLUME}: device or resource busy\n"
    );
    assert!(text.ends_with(&kept), "{text}");
    assert!(fake.has_volume());
}

#[test]
fn what_a_running_build_needs_stays_and_is_told_why() {
    let sandbox = Sandbox::new();
    let fake = engine_at_work(&sandbox, "docker");
    let text = told(&sandbox, &["container", "clean"]);
    let kept = "  Left 3 item(s) in place:
    - container apvm-build-7-abcdef01: it is running: an apvm works in it
    - localhost/apvm-build:<THE-RECIPE>-base: an image that stays is built on it
    - localhost/apvm-build:<THE-RECIPE>-php7.4: a container uses it
";
    assert!(text.ends_with(kept), "{text}");
    assert_eq!(fake.containers(), ["web", "apvm-build-7-abcdef01"]);
    assert_eq!(fake.images().len(), 3);
}

#[test]
fn podman_is_used_when_docker_does_not_answer_and_both_are_named() {
    let sandbox = Sandbox::new();
    let podman = engine_with_images(&sandbox, "podman");
    let docker = engine_with_images(&sandbox, "docker");
    docker.answer("ps", "echo stopped >&2; exit 1");
    let note = "  Note: docker is installed too, but cannot be used; \
                apvm uses podman, and does not look into docker\n";
    let status = told(&sandbox, &["container"]);
    assert!(
        status.starts_with("Container engine: podman (ready)\n"),
        "{status}"
    );
    assert!(status.contains(note), "{status}");
    let cleaned = told(&sandbox, &["container", "clean"]);
    assert!(
        cleaned.contains("from podman.\n") && cleaned.contains(note),
        "{cleaned}"
    );
    assert_eq!(podman.images(), ["nginx:1"]);
    assert_eq!(docker.images().len(), 6);
}

#[test]
fn why_docker_cannot_be_used_is_told_unless_podman_was_chosen() {
    let sandbox = Sandbox::new();
    engine(&sandbox, "podman");
    let docker = engine(&sandbox, "docker");
    docker.answer("ps", "echo stopped >&2; exit 1");
    let why = "does not look into docker\n    docker is installed but does not answer: stopped\n    \
               Start it (";
    for args in [&["container"][..], &["container", "clean", "--dry-run"]] {
        let text = told(&sandbox, args);
        assert!(text.contains(why), "{text}");
    }

    let choice = ["config", "set", "container-engine", "podman"];
    assert_exit(&run(&sandbox, &choice), 0);
    let asked = docker.calls().len();
    let note = "  Note: docker is installed too; apvm uses podman, and does not look into docker\n";
    let text = told(&sandbox, &["container"]);
    assert!(text.contains(note) && !text.contains("stopped"), "{text}");
    let text = told(&sandbox, &["container", "--json"]);
    let document: serde_json::Value = serde_json::from_str(&text).expect("a document");
    assert_eq!(document["container"]["other_engine"], "docker");
    assert_eq!(
        document["container"]["other_problem"],
        serde_json::Value::Null
    );
    assert_eq!(docker.calls().len(), asked);
}

#[test]
fn without_a_usable_engine_status_tells_why_and_clean_fails() {
    // None at all
    let sandbox = Sandbox::new();
    let nowhere = [("PATH", sandbox.cwd().as_os_str())];
    let status = sandbox.run_with_env(&["container"], &nowhere);
    assert_exit(&status, 0);
    let text = stdout(&status);
    let first = "Container engine: none\n  a container build needs Docker or Podman, and neither is installed";
    assert!(text.starts_with(first), "{text}");
    let clean = sandbox.run_with_env(&["container", "clean"], &nowhere);
    assert_exit(&clean, 1);
    assert_eq!(stdout(&clean), "");
    assert_eq!(
        stderr(&clean),
        "Error: nothing was removed: neither Docker nor Podman is installed \
         (looked for 'docker' and 'podman' on PATH)\n"
    );

    // Stopped
    let fake = engine(&sandbox, "docker");
    fake.answer(
        "ps",
        "echo 'Cannot connect to the \u{1b}[2J daemon' >&2; exit 1",
    );
    let text = told(&sandbox, &["container"]);
    let first = "Container engine: docker (not usable)\n  \
                 docker is installed but does not answer: Cannot connect to the \\u{1b}[2J daemon\n  \
                 Start it (";
    assert!(text.starts_with(first), "{text}");
    let clean = run(&sandbox, &["container", "clean"]);
    assert_exit(&clean, 1);
    let told = stderr(&clean);
    assert!(
        told.starts_with("Error: docker is installed but does not answer: "),
        "{told}"
    );
}

#[test]
fn an_engine_that_a_build_would_not_use_is_told_with_the_way_out() {
    for (name, call, answer, problem) in [
        (
            "docker",
            "version",
            "echo 'apvm-server Podman Engine;Conmon;Engine;'",
            "docker works with Podman here, not with Docker, and ",
        ),
        (
            "podman",
            "--version",
            "echo 'podman version 3.4.4'",
            "podman 3.4.4 is too old: container builds need Podman 4.0 or newer, or Docker",
        ),
    ] {
        let sandbox = Sandbox::new();
        let fake = the_only_engine(&sandbox, name);
        fake.answer(call, answer);
        let path = sandbox.scratch().join("bin");
        let environment = [("PATH", path.as_os_str())];
        let status = sandbox.run_with_env(&["container"], &environment);
        assert_exit(&status, 0);
        let first = format!("Container engine: {name} (not usable)\n  {problem}");
        assert!(stdout(&status).starts_with(&first), "{}", stdout(&status));
        let clean = sandbox.run_with_env(&["container", "clean"], &environment);
        assert_exit(&clean, 1);
        let told = stderr(&clean);
        assert!(told.starts_with(&format!("Error: {problem}")), "{told}");
        let changing = |call: &Vec<String>| call.iter().any(|arg| arg == "rm");
        assert!(!fake.calls().iter().any(changing));
    }
}

/// Whatever `PATH` a test sets, a real engine of this machine is out of reach.
#[test]
fn no_test_reaches_a_real_engine() {
    let sandbox = Sandbox::new();
    let status = sandbox.run(&["container", "--json"]);
    assert_exit(&status, 0);
    let text = stdout(&status);
    assert!(
        text.contains("this test forbids calls of an engine"),
        "{text}"
    );

    let system = [(
        "PATH",
        OsStr::new("/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin"),
    )];
    let status = sandbox.run_with_env(&["container", "--json"], &system);
    let document: serde_json::Value = serde_json::from_slice(&status.stdout).expect("a document");
    let problem = &document["container"]["problem"];
    let Some(reason) = problem["reason"].as_str() else {
        panic!("a real engine answered: {document}");
    };
    let message = problem["message"].as_str().expect("a message");
    let is_stopped = [NO_ENGINE, NO_SETTINGS]
        .iter()
        .any(|it| message.contains(it));
    // A Podman before 4.0 is asked for its version only
    let is_unasked = ["noEngine", "tooOld"].contains(&reason);
    assert!(is_unasked || is_stopped, "{message}");
}

/// The barrier itself, also where no engine is installed.
#[test]
fn every_call_of_an_engine_is_led_to_nowhere() {
    let sandbox = Sandbox::new();
    for name in ["docker", "podman"] {
        let fake = engine(&sandbox, name);
        // So that the other one is asked too
        fake.answer("ps", "exit 1");
        assert_exit(&run(&sandbox, &["container"]), 0);
        let calls = fake.calls().len();
        assert!(calls >= 2, "{name}: {calls}");
        for n in 1..=calls {
            let env = fake.env(n);
            for barrier in [
                format!("DOCKER_HOST={NO_ENGINE}"),
                format!("CONTAINER_HOST={NO_ENGINE}"),
                format!("CONTAINERS_CONF={NO_SETTINGS}"),
            ] {
                assert!(env.lines().any(|line| line == barrier), "{name}: {env}");
            }
        }
    }
    assert!(!Path::new("/nonexistent").exists());
}

/// Run `apvm uninstall -y` of a copy in the sandbox.
fn uninstall(sandbox: &Sandbox) -> Output {
    uninstall_with(sandbox, &[])
}

/// [`uninstall`] with `more` arguments.
fn uninstall_with(sandbox: &Sandbox, more: &[&str]) -> Output {
    let binary = sandbox.installed_copy();
    let mut command = sandbox.command_for(&binary);
    command.args(["uninstall", "-y"]).args(more);
    command.env("PATH", path(sandbox));
    let out = common::spawn_retrying_busy(|| {
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    });
    let out = out
        .expect("apvm starts")
        .wait_with_output()
        .expect("apvm ends");
    assert_exit(&out, 0);
    assert!(!Path::new(&binary).exists());
    out
}

#[test]
fn uninstall_tells_of_images_that_stay_and_removes_none() {
    // The images of this apvm and of others, each before its base
    let image = |tag: &str| format!("localhost/apvm-build:{tag}");
    let ours = |end: &str| image(&format!("{}-{end}", recipe_hash()));
    let names = [
        image("0123456789ab-php8.4"),
        ours("php7.4"),
        image("0123456789ab-base"),
        ours("base"),
    ];
    let command = format!("docker image rm {}", names.join(" "));
    let note = format!(
        "Build images stay in docker: remove them before with 'apvm container clean', \
         or afterwards with '{command}'"
    );
    let sandbox = Sandbox::new();
    let fake = engine_with_images(&sandbox, "docker");
    let before = fake.images();
    let text = stderr(&uninstall(&sandbox));
    assert_eq!(text.matches(&note).count(), 1, "{text}");
    let removed = text.find("Binary removed").expect("it was");
    assert!(text.find(&note).expect("told") < removed, "told in time");
    assert_eq!(fake.images(), before);

    // Nothing to say without images, or without an engine
    let sandbox = Sandbox::new();
    engine(&sandbox, "docker");
    assert!(!stderr(&uninstall(&sandbox)).contains("Build images"));
    assert!(!stderr(&uninstall(&Sandbox::new())).contains("Build images"));
}

#[test]
fn uninstall_looks_into_the_engine_that_the_user_chose() {
    for more in [&[][..], &["--json"]] {
        let sandbox = Sandbox::new();
        let docker = engine_with_images(&sandbox, "docker");
        engine_with_images(&sandbox, "podman");
        assert_exit(
            &run(&sandbox, &["config", "set", "container-engine", "podman"]),
            0,
        );
        let out = uninstall_with(&sandbox, more);
        let text = format!("{}{}", stdout(&out), stderr(&out));
        assert!(text.contains("Build images stay in podman: "), "{text}");
        assert!(!text.contains("docker"), "{text}");
        assert!(docker.calls().is_empty(), "{:?}", docker.calls());
    }
}

#[test]
fn an_engine_that_hangs_holds_up_no_uninstall() {
    let sandbox = Sandbox::new();
    let hanging: Vec<FakeEngine> = ["docker", "podman"]
        .map(|name| engine_with_images(&sandbox, name))
        .into();
    for fake in &hanging {
        fake.answer("--version", "exec sleep 60");
    }
    let started = Instant::now();
    let text = stderr(&uninstall(&sandbox));
    assert!(!text.contains("Build images"), "{text}");
    // 5 s, with room for a busy machine; to give up both engines takes 20 s
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

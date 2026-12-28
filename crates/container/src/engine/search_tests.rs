//! Finding engines, with fake ones.

use std::path::Path;

use apvm_process::test_support::{
    assert_all_gone, during, exists, jump, lines_written, must_end, recorded_pids, runtime,
};
use tempfile::TempDir;

use super::*;
use crate::test_support::FakeEngine;

const DOCKER: Kind = Kind::Docker;
const PODMAN: Kind = Kind::Podman;

/// Docker's answer when its daemon is stopped.
const STOPPED: &str = "echo 'Cannot connect to the Docker daemon at tcp://127.0.0.1:1. Is the docker daemon running?' >&2; exit 1";

/// Docker's answer to a user who may not use its socket.
const REFUSED: &str = "echo 'permission denied while trying to connect to the docker API at unix:///var/run/docker.sock' >&2; exit 1";

/// The calls of a search that finds Docker.
const DOCKERS_CALLS: [&[&str]; 4] = [&["--version"], &CONTEXT, &ANSWERS, &SERVER];

/// The calls of a search that finds Podman.
const PODMANS_CALLS: [&[&str]; 3] = [&["--version"], &ANSWERS, &CLIENT];

/// None is installed that could be used, and the user chose none.
const NONE: Presence = Presence::Absent { wanted: None };

/// How long advice may take here: long enough for a busy machine. The tests of
/// time move the clock.
const PATIENT: Duration = Duration::from_secs(60);

/// An empty folder for engines.
fn folder() -> TempDir {
    tempfile::tempdir().expect("a temporary directory")
}

/// A search in one folder only.
fn search(folder: &Path) -> Search<'static> {
    Search {
        path: Some(folder.into()),
        podman_address: None,
        podman_connection: None,
        credentials: &["GITHUB_TOKEN"],
        presence_limit: PATIENT,
    }
}

/// Finds an engine in a folder.
fn find(folder: &TempDir, wanted: Option<Kind>) -> Result<Engine> {
    runtime().block_on(search(folder.path()).find(wanted))
}

/// Asks for an engine in a folder.
fn presence(folder: &TempDir, wanted: Option<Kind>) -> Presence {
    runtime().block_on(search(folder.path()).presence(wanted))
}

/// Makes an engine hang at a call, with a child of its own; both write their
/// process id to `pids`.
fn hang(engine: &FakeEngine, call: &str, pids: &Path) {
    let pids = pids.display();
    let script = format!("echo $$ >>'{pids}'; sleep 60 & echo $! >>'{pids}'; wait");
    engine.answer(call, &script);
}

#[test]
fn docker_is_taken_first_and_podman_not_even_asked() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "docker");
    let podman = FakeEngine::install(folder.path(), "podman");
    let engine = find(&folder, None).expect("an engine");
    assert_eq!(engine.kind(), DOCKER);
    assert_eq!(engine.context(), None);
    let address = engine.address().map(Shown::as_str);
    assert_eq!(address, Some("unix:///var/run/docker.sock"));
    assert_eq!(docker.calls(), DOCKERS_CALLS);

    assert_eq!(presence(&folder, None), Presence::Usable(DOCKER));
    assert_eq!(podman.calls(), Vec::<Vec<String>>::new());
}

#[test]
fn podman_is_taken_when_docker_is_down_or_missing() {
    let folder = folder();
    let podman = FakeEngine::install(folder.path(), "podman");
    let engine = find(&folder, None).expect("an engine");
    assert_eq!((engine.kind(), engine.address()), (PODMAN, None));
    assert_eq!(podman.calls(), PODMANS_CALLS);

    let docker = FakeEngine::install(folder.path(), "docker");
    docker.answer("ps", STOPPED);
    let engine = find(&folder, None).expect("an engine");
    assert_eq!(engine.kind(), PODMAN);
    // One that does not answer is not asked who it is
    assert_eq!(docker.calls(), DOCKERS_CALLS[..3]);
    assert_eq!(presence(&folder, None), Presence::Usable(PODMAN));
}

#[test]
fn podman_knows_why_docker_was_not_taken_and_only_if_it_was_asked() {
    let folder = folder();
    let passed_over = |wanted| {
        let engine = find(&folder, wanted).expect("an engine");
        engine.passed_over().cloned()
    };
    FakeEngine::install(folder.path(), "podman");
    assert_eq!(passed_over(None), None);

    let docker = FakeEngine::install(folder.path(), "docker");
    assert_eq!(passed_over(None), None, "Docker itself");
    docker.answer("version", PODMAN_SERVICE);
    assert_eq!(passed_over(None), Some(at_podman()));
    docker.answer("ps", REFUSED);
    let error = passed_over(None).expect("a reason");
    assert_eq!(
        (error.reason(), error.engine()),
        ("noPermission", Some(DOCKER))
    );
    assert_eq!(passed_over(Some(PODMAN)), None);
}

#[test]
fn a_chosen_engine_is_the_only_one_tried() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "docker");
    let error = find(&folder, Some(PODMAN)).expect_err("no podman");
    assert_eq!(
        error,
        Error::NoEngine {
            wanted: Some(PODMAN)
        }
    );
    let wanted = Some(PODMAN);
    assert_eq!(presence(&folder, wanted), Presence::Absent { wanted });
    assert_eq!(docker.calls(), Vec::<Vec<String>>::new());

    FakeEngine::install(folder.path(), "podman");
    docker.answer("ps", STOPPED);
    let error = find(&folder, Some(DOCKER)).expect_err("docker is down");
    assert_eq!(
        (error.reason(), error.engine()),
        ("notRunning", Some(DOCKER))
    );
    assert_eq!(presence(&folder, Some(DOCKER)), Presence::Silent(DOCKER));
}

#[test]
fn without_any_engine_there_is_none() {
    let folder = folder();
    let missing = Error::NoEngine { wanted: None };
    assert_eq!(find(&folder, None).expect_err("none"), missing);
    assert_eq!(presence(&folder, None), NONE);
    // Not even a `PATH`
    let nowhere = Search {
        path: None,
        ..search(folder.path())
    };
    let found = runtime().block_on(nowhere.find(None));
    assert_eq!(found.expect_err("none"), missing);
}

#[test]
fn when_none_can_be_used_the_error_is_about_the_first() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "docker");
    docker.answer("ps", REFUSED);
    let podman = FakeEngine::install(folder.path(), "podman");
    podman.answer("ps", "echo 'Error: broken' >&2; exit 125");
    let error = find(&folder, None).expect_err("both fail");
    assert_eq!(error.reason(), "noPermission");
    assert_eq!(podman.calls(), PODMANS_CALLS[..2]);
    assert_eq!(presence(&folder, None), Presence::Silent(DOCKER));
}

#[test]
fn podman_called_docker_is_podman() {
    let folder = folder();
    let shim = FakeEngine::install(folder.path(), "docker");
    shim.answer(
        "--version",
        "echo 'Emulate Docker CLI using podman.' >&2; echo podman version 5.4.2",
    );
    let engine = find(&folder, Some(DOCKER)).expect("an engine");
    assert_eq!(engine.kind(), PODMAN);
    assert_eq!(shim.calls(), PODMANS_CALLS);
    assert_eq!(presence(&folder, None), Presence::Usable(PODMAN));

    // Its errors name it too
    shim.answer("ps", "echo 'Error: broken' >&2; exit 125");
    let error = find(&folder, None).expect_err("it is broken");
    let detail = Shown::text("Error: broken");
    assert_eq!(
        error,
        Error::NotRunning {
            engine: PODMAN,
            detail
        }
    );
    assert_eq!(presence(&folder, None), Presence::Silent(PODMAN));
}

#[test]
fn a_failure_is_told_with_whatever_the_engine_said() {
    for (script, detail) in [
        ("echo why >&2; echo other; exit 1", "why"),
        // Docker's stand-in in a WSL distribution
        (
            "echo 'could not be found in this WSL 2 distro'; exit 1",
            "could not be found in this WSL 2 distro",
        ),
        ("exit 3", "exit status: 3"),
        ("printf '\\033[2J' >&2; exit 1", "\\u{1b}[2J"),
    ] {
        let folder = folder();
        FakeEngine::install(folder.path(), "docker").answer("ps", script);
        let error = find(&folder, None).expect_err(script);
        let Error::NotRunning { detail: said, .. } = error else {
            panic!("{error:?}");
        };
        assert_eq!(said.as_str(), detail);
    }
}

#[test]
fn an_engine_that_prints_without_end_does_not_fill_memory() {
    let folder = folder();
    let flood = "head -c 3000000 /dev/zero | tr '\\0' x >&2; echo >&2; echo end >&2; exit 1";
    FakeEngine::install(folder.path(), "docker").answer("ps", flood);
    let engine = Engine::new(folder.path().join("docker"), DOCKER, Vec::new());
    let answer = runtime().block_on(engine.ask(&["ps"], Instant::now() + PATIENT));
    assert_eq!(answer.expect("an answer").stderr.len(), KEPT);
    let error = find(&folder, None).expect_err("it failed").to_string();
    assert!(error.contains("xx\nend\nStart it"), "{error}");
}

#[test]
fn a_program_that_cannot_run_is_an_engine_that_does_not_answer() {
    use std::os::unix::fs::PermissionsExt;

    let folder = folder();
    let program = folder.path().join("docker");
    std::fs::write(&program, b"\x7fELF, but not really").expect("the file");
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&program, mode).expect("its mode");
    let error = find(&folder, None).expect_err("not a program");
    assert_eq!(
        (error.reason(), error.engine()),
        ("notRunning", Some(DOCKER))
    );
    assert_eq!(presence(&folder, None), Presence::Silent(DOCKER));
}

#[test]
fn a_context_that_cannot_be_read_is_left_to_the_next_question() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "docker");
    docker.answer("context-inspect", "echo apvm-context half; exit 1");
    let engine = find(&folder, None).expect("an engine");
    assert_eq!((engine.context(), engine.address()), (None, None));
}

#[test]
fn podmans_address_comes_from_the_environment() {
    let folder = folder();
    let podman = FakeEngine::install(folder.path(), "podman");
    // As any with an address is
    podman.work_remotely();
    let search = Search {
        podman_address: Some("ssh://qa@example.test/run/podman.sock".into()),
        ..search(folder.path())
    };
    let engine = runtime().block_on(search.find(None)).expect("an engine");
    assert!(engine.is_reached_by_ssh());
}

/// What Docker's program prints for [`SERVER`] at the service of a Podman (5.4,
/// recorded): the last part is its own addition.
const PODMAN_SERVICE: &str = "echo 'apvm-server Podman Engine;Conmon;OCI Runtime (crun);Engine;'";

/// The error for Docker's program at the service of a Podman.
fn at_podman() -> Error {
    let server = Some(Shown::line("Podman Engine"));
    Error::NotDocker { server }
}

/// Podman's settings would get into every container, and nobody look for them.
#[test]
fn dockers_program_at_a_podman_is_left_for_podmans_own() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "docker");
    docker.answer("version", PODMAN_SERVICE);
    for wanted in [None, Some(DOCKER)] {
        assert_eq!(find(&folder, wanted).expect_err("a Podman"), at_podman());
        assert_eq!(presence(&folder, wanted), Presence::Foreign { wanted });
    }
    assert_eq!(docker.calls()[..4], DOCKERS_CALLS);

    let podman = FakeEngine::install(folder.path(), "podman");
    assert_eq!(find(&folder, None).expect("podman").kind(), PODMAN);
    assert_eq!(presence(&folder, None), Presence::Usable(PODMAN));
    assert_eq!(
        find(&folder, Some(DOCKER)).expect_err("chosen"),
        at_podman()
    );

    // One that is too old is no way out: Docker's program still is the matter
    podman.answer("--version", "echo 'podman version 3.4.4'");
    assert_eq!(presence(&folder, None), Presence::Foreign { wanted: None });
    podman.answer("--version", "echo 'podman version 5.4.2'");

    // Its own program is the way out, so what is wrong with that is told
    podman.answer("ps", "echo 'Error: broken' >&2; exit 125");
    let error = find(&folder, None).expect_err("it is broken");
    assert_eq!(
        (error.reason(), error.engine()),
        ("notRunning", Some(PODMAN))
    );
    assert_eq!(presence(&folder, None), Presence::Silent(PODMAN));
}

#[test]
fn a_docker_that_does_not_tell_its_engine_is_not_used() {
    let other = |name| Error::NotDocker {
        server: Some(Shown::line(name)),
    };
    let unknown = Error::NotDocker { server: None };
    let failed = |detail| Error::NotRunning {
        engine: DOCKER,
        detail: Shown::text(detail),
    };
    for (answer, error) in [
        // nerdctl under Docker's name
        ("echo 'apvm-server containerd;runc;'", other("containerd")),
        (
            "printf 'apvm-server a\\033[2J;Engine;'",
            other("a\u{1b}[2J"),
        ),
        // Only what Docker's program adds itself
        ("echo 'apvm-server Engine;'", unknown.clone()),
        ("echo 'apvm-server '", unknown.clone()),
        ("echo 'Engine;containerd;'", unknown.clone()),
        ("exit 0", unknown),
        // Podman by a wrapper that hides it
        (
            "echo \"can't evaluate field Components\" >&2; exit 125",
            failed("can't evaluate field Components"),
        ),
    ] {
        let folder = folder();
        FakeEngine::install(folder.path(), "docker").answer("version", answer);
        assert_eq!(find(&folder, None).expect_err(answer), error, "{answer}");
    }
}

/// Also when the program is called `podman`.
#[test]
fn a_real_docker_is_used_whatever_wraps_it() {
    for name in ["docker", "podman"] {
        let folder = folder();
        let docker = FakeEngine::install(folder.path(), name);
        docker.answer("--version", "echo 'Docker version 29.10.2, build 57d3ebd'");
        // Rootless, recorded
        let parts = "Engine;containerd;runc;docker-init;rootlesskit;slirp4netns;";
        docker.answer(
            "version",
            &format!("echo hello; echo '  apvm-server {parts}'"),
        );
        assert_eq!(find(&folder, None).expect(name).kind(), DOCKER);
        assert_eq!(docker.calls(), DOCKERS_CALLS);
    }
}

/// Every Podman on macOS and Windows is one, and none takes all the options.
#[test]
fn a_podman_tells_whether_it_only_passes_its_work_on() {
    let folder = folder();
    let podman = FakeEngine::install(folder.path(), "podman");
    let local = find(&folder, None).expect("an engine");
    podman.work_remotely();
    let remote = find(&folder, None).expect("an engine");
    assert_eq!((local.is_remote, remote.is_remote), (false, true));
    assert_eq!(presence(&folder, None), Presence::Usable(PODMAN));

    // The one is without what the other has against its settings
    let args = ["-i", "--env-host=false", "--unsetenv-all", "img"];
    let run = |engine: &Engine| -> Vec<String> {
        let run = engine.run(args);
        let args = run.as_std().get_args();
        args.map(|arg| arg.to_string_lossy().into_owned()).collect()
    };
    assert_eq!(run(&local), [&["run"], &args[..]].concat());
    let known = ["--remote", "run", "-i", "--unsetenv-all", "img"];
    assert_eq!(run(&remote), known);

    podman.answer("version", "echo a wrapper; echo ' apvm-client remote '");
    assert!(find(&folder, None).expect("an engine").is_remote);
}

#[test]
fn a_podman_that_does_not_tell_whether_it_is_remote_is_not_ready() {
    let unknown = "it does not tell whether it works with another machine";
    for (script, detail) in [
        ("exit 0", unknown),
        ("echo 'apvm-client '", unknown),
        ("echo remote", unknown),
        ("echo 'no service' >&2; exit 125", "no service"),
    ] {
        let folder = folder();
        FakeEngine::install(folder.path(), "podman").answer("version", script);
        let (engine, detail) = (PODMAN, Shown::text(detail));
        let error = find(&folder, None).expect_err(script);
        assert_eq!(error, Error::NotRunning { engine, detail });
        assert_eq!(presence(&folder, None), Presence::Silent(PODMAN));
    }
}

/// It has not all options that a build needs, and takes no notice of a Podman
/// that the environment names.
#[test]
fn a_podman_before_4_is_never_used() {
    let too_old = |version| Error::TooOld {
        version: Shown::line(version),
    };
    for name in ["docker", "podman"] {
        let folder = folder();
        let podman = FakeEngine::install(folder.path(), name);
        for version in ["3.4.4", "1.6.4", "3.0.0-dev"] {
            // The number of the wrapper is not Podman's
            let script = format!("echo 'wrapper version 9.1'; echo 'podman version {version}'");
            podman.answer("--version", &script);
            for address in [None, Some("ssh://example.test/podman.sock".to_string())] {
                let search = Search {
                    podman_address: address,
                    ..search(folder.path())
                };
                let found = runtime().block_on(search.find(None));
                assert_eq!(found.expect_err(version), too_old(version));
            }
            assert_eq!(presence(&folder, None), NONE);
            let wanted = Kind::ALL.into_iter().find(|kind| kind.name() == name);
            assert_eq!(presence(&folder, wanted), Presence::Absent { wanted });
        }
        // Under Docker's name, advice asks for its context before it is known
        let harmless = ["--version", "context"];
        let asked = podman.calls();
        assert!(asked.iter().all(|call| harmless.contains(&&*call[0])));
        for version in ["4.0.0", "4.0.0-dev", "10.1"] {
            podman.answer("--version", &format!("echo 'podman version {version}'"));
            assert_eq!(find(&folder, None).expect(version).kind(), PODMAN);
        }
    }
}

#[test]
fn a_podman_too_old_leaves_docker_and_docker_a_newer_podman() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "docker");
    let podman = FakeEngine::install(folder.path(), "podman");
    podman.answer("--version", "echo 'podman version 3.4.4'");
    assert_eq!(find(&folder, None).expect("docker").kind(), DOCKER);
    // Docker's own failure can be mended without another Podman
    docker.answer("ps", STOPPED);
    let error = find(&folder, None).expect_err("both fail");
    assert_eq!(error.engine(), Some(DOCKER));
    assert_eq!(presence(&folder, None), Presence::Silent(DOCKER));

    // `podman-docker` of an old Podman, beside a new one
    docker.answer("--version", "echo 'podman version 3.4.4'");
    podman.answer("--version", "echo 'podman version 5.4.2'");
    assert_eq!(find(&folder, None).expect("podman").kind(), PODMAN);
    assert_eq!(presence(&folder, None), Presence::Usable(PODMAN));
}

#[test]
fn a_podman_that_does_not_tell_its_version_is_not_used() {
    for (script, said) in [
        ("echo 'podman version x'", "podman version x"),
        ("echo 'pod 5.4.2'", "pod 5.4.2"),
        ("echo 'no libgpgme' >&2; exit 127", "no libgpgme"),
    ] {
        let folder = folder();
        FakeEngine::install(folder.path(), "podman").answer("--version", script);
        let detail = Shown::text(&format!("its version is not known: {said}"));
        let engine = PODMAN;
        let error = find(&folder, None).expect_err(script);
        assert_eq!(error, Error::NotRunning { engine, detail });
    }
}

#[test]
fn an_engine_that_hangs_is_given_up_after_ten_seconds() {
    for call in ["--version", "context-inspect", "ps", "version"] {
        must_end(move || {
            let folder = folder();
            let pids = folder.path().join("pids");
            let docker = FakeEngine::install(folder.path(), "docker");
            hang(&docker, call, &pids);
            runtime().block_on(async {
                let search = search(folder.path());
                let clock = async {
                    lines_written(&pids, 2).await;
                    jump(FIND_LIMIT);
                };
                let found = during(search.find(None), clock).await;
                let detail = Shown::text("no answer within 10 s");
                let error = Error::NotRunning {
                    engine: DOCKER,
                    detail,
                };
                assert_eq!(found.expect_err("it hangs"), error, "{call}");
                assert_all_gone(recorded_pids(&pids), call).await;
            });
        });
    }
}

#[test]
fn a_hanging_docker_does_not_keep_podman_from_being_found() {
    must_end(|| {
        let folder = folder();
        let pids = folder.path().join("pids");
        hang(&FakeEngine::install(folder.path(), "docker"), "ps", &pids);
        FakeEngine::install(folder.path(), "podman");
        runtime().block_on(async {
            let search = search(folder.path());
            let clock = async {
                lines_written(&pids, 2).await;
                jump(FIND_LIMIT);
            };
            let engine = during(search.find(None), clock).await;
            assert_eq!(engine.expect("podman").kind(), PODMAN);
        });
    });
}

#[test]
fn an_answer_just_before_the_limit_counts() {
    must_end(|| {
        let folder = folder();
        let docker = FakeEngine::install(folder.path(), "docker");
        let go = folder.path().join("go");
        let script = format!("until [ -e '{}' ]; do sleep 0.02; done", go.display());
        docker.answer("ps", &script);
        runtime().block_on(async {
            let search = search(folder.path());
            let clock = async {
                docker.called(3).await;
                jump(FIND_LIMIT / 2);
                std::fs::write(&go, "").expect("the file");
            };
            during(search.find(None), clock).await.expect("an engine");
        });
    });
}

#[test]
fn advice_waits_a_second_at_most() {
    assert_eq!(PRESENCE_LIMIT, Duration::from_secs(1));
    let search = Search::from_env(&[]);
    assert_eq!(search.presence_limit, PRESENCE_LIMIT);
}

#[test]
fn two_hanging_engines_delay_advice_by_its_limit_together() {
    must_end(|| {
        let folder = folder();
        let pids = folder.path().join("pids");
        let docker = FakeEngine::install(folder.path(), "docker");
        let podman = FakeEngine::install(folder.path(), "podman");
        hang(&docker, "--version", &pids);
        hang(&podman, "--version", &pids);
        runtime().block_on(async {
            let search = search(folder.path());
            let started = Instant::now();
            let mut elapsed = Duration::ZERO;
            let clock = async {
                docker.called(1).await;
                jump(PATIENT / 2);
                // Now Podman is asked too, within the same time
                lines_written(&pids, 4).await;
                elapsed = started.elapsed();
                jump(PATIENT / 2);
            };
            let presence = during(search.presence(None), clock).await;
            assert_eq!(presence, Presence::Silent(DOCKER));
            assert!(elapsed < PATIENT, "{elapsed:?}");
            assert_all_gone(recorded_pids(&pids), "an engine").await;
        });
    });
}

/// Each program of a pair ends only once the other one was started: one after
/// the other they would take all the time there is. So a machine where each
/// needs a quarter of a second has a usable engine.
#[test]
fn advice_asks_at_once_what_does_not_depend_on_each_other() {
    must_end(|| {
        let folder = folder();
        let docker = FakeEngine::install(folder.path(), "docker");
        let meet = |call: &str, other: &str, answer: &str| {
            let at = folder.path().display();
            let wait = format!("until [ -e '{at}/{other}' ]; do sleep 0.02; done");
            docker.answer(call, &format!("touch '{at}/{call}'; {wait}; {answer}"));
        };
        let version = "echo 'Docker version 29.10.2, build 57d3ebd'";
        let context = "echo 'apvm-context default unix:///var/run/docker.sock'";
        let server = "echo 'apvm-server Engine;containerd;runc;'";
        meet("--version", "context-inspect", version);
        meet("context-inspect", "--version", context);
        meet("ps", "version", ":");
        meet("version", "ps", server);
        assert_eq!(presence(&folder, None), Presence::Usable(DOCKER));
        let mut calls = docker.calls();
        let mut expected = DOCKERS_CALLS.map(|call| call.join(" "));
        // In which order those of a pair come is open
        calls.sort();
        expected.sort();
        let calls: Vec<String> = calls.iter().map(|call| call.join(" ")).collect();
        assert_eq!(calls, expected);
    });
}

#[test]
fn an_engine_that_hangs_at_two_questions_leaves_nothing_behind() {
    must_end(|| {
        let folder = folder();
        let pids = folder.path().join("pids");
        let docker = FakeEngine::install(folder.path(), "docker");
        hang(&docker, "ps", &pids);
        hang(&docker, "version", &pids);
        runtime().block_on(async {
            let search = search(folder.path());
            let clock = async {
                lines_written(&pids, 4).await;
                jump(PATIENT);
            };
            let presence = during(search.presence(None), clock).await;
            assert_eq!(presence, Presence::Silent(DOCKER));
            assert_all_gone(recorded_pids(&pids), "an engine").await;
        });
    });
}

/// Its name does not tell that it has one, so it is asked for it afterwards.
#[test]
fn a_program_called_podman_that_is_docker_is_asked_for_its_context_too() {
    let folder = folder();
    let docker = FakeEngine::install(folder.path(), "podman");
    docker.answer("--version", "echo 'Docker version 29.10.2, build 57d3ebd'");
    assert_eq!(presence(&folder, None), Presence::Usable(DOCKER));
    assert_eq!(docker.calls()[..2], DOCKERS_CALLS[..2]);
    docker.answer("version", PODMAN_SERVICE);
    let wanted = Some(PODMAN);
    assert_eq!(presence(&folder, wanted), Presence::Foreign { wanted });
}

#[test]
fn a_hanging_docker_leaves_the_advice_about_podman() {
    must_end(|| {
        let folder = folder();
        let docker = FakeEngine::install(folder.path(), "docker");
        docker.answer("ps", "exec sleep 60");
        let pids = folder.path().join("pids");
        let podman = FakeEngine::install(folder.path(), "podman");
        podman.answer("ps", &format!("echo $$ >>'{}'", pids.display()));
        runtime().block_on(async {
            let search = search(folder.path());
            let clock = async {
                docker.called(3).await;
                jump(PATIENT / 2);
                lines_written(&pids, 1).await;
                // Gone once its end was seen; what is left takes no other
                // process, only turns. Docker may answer until the last
                while exists(recorded_pids(&pids)[0]) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                jump(PATIENT / 2);
            };
            let presence = during(search.presence(None), clock).await;
            assert_eq!(presence, Presence::Usable(PODMAN));
        });
    });
}

#[test]
fn a_dropped_search_kills_the_engines_program() {
    must_end(|| {
        let folder = folder();
        let pids = folder.path().join("pids");
        hang(&FakeEngine::install(folder.path(), "docker"), "ps", &pids);
        runtime().block_on(async {
            let search = search(folder.path());
            tokio::select! {
                _ = search.find(None) => panic!("it hangs"),
                () = lines_written(&pids, 2) => {}
            }
            assert_all_gone(recorded_pids(&pids), "the engine").await;
        });
    });
}

/// Set in the child process that
/// [`the_environment_of_an_engine_has_no_credentials`] starts: this test
/// binary itself, as only a new process can have another environment.
const CHILD: &str = "APVM_TEST_ENGINE_CHILD";

/// Through the public functions, with everything read from the environment.
#[test]
fn the_environment_of_an_engine_has_no_credentials() {
    let credentials = ["GITHUB_TOKEN", "SSH_AUTH_SOCK"];
    if std::env::var_os(CHILD).is_some() {
        runtime().block_on(async {
            let engine = Engine::find(None, &credentials).await.expect("an engine");
            let usable = Presence::Usable(engine.kind());
            // A busy machine may need more than its second
            while super::presence(None, &credentials).await != usable {}
        });
        return;
    }
    for (address, agent) in [("unix:///x.sock", false), ("ssh://qa@example.test", true)] {
        let folder = folder();
        let docker = FakeEngine::install(folder.path(), "docker");
        docker.answer(
            "context-inspect",
            &format!("echo 'apvm-context prod {address}'"),
        );
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths =
            std::iter::once(folder.path().to_path_buf()).chain(std::env::split_paths(&path));
        let name = "engine::search_tests::the_environment_of_an_engine_has_no_credentials";
        let child = std::process::Command::new(std::env::current_exe().expect("this program"))
            .args([name, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .env("PATH", std::env::join_paths(paths).expect("a PATH"))
            .env("GITHUB_TOKEN", "faketoken1")
            .env("SSH_AUTH_SOCK", "/fake/agent")
            .env("DOCKER_DEFAULT_PLATFORM", "linux/amd64")
            .env("DOCKER_HOST", address)
            .output()
            .expect("the child");
        assert!(child.status.success(), "{child:?}");

        let calls = docker.calls();
        assert!(calls.len() >= 8, "{calls:?}");
        for (n, call) in calls.iter().enumerate() {
            let env = docker.env(n + 1);
            assert!(!env.contains("faketoken1"), "{env}");
            assert!(!env.contains("DOCKER_DEFAULT_PLATFORM"), "{env}");
            assert!(env.contains(&format!("DOCKER_HOST={address}")), "{env}");
            // Only the questions the engine itself answers need the agent
            let answers = ["ps", "version"].contains(&call[0].as_str());
            assert_eq!(env.contains("SSH_AUTH_SOCK"), agent && answers, "{env}");
        }
    }
}

/// Podman with two connections, the second one the default.
const CONNECTED: &str = "echo 'some wrapper'
    echo 'apvm-connection false ssh://core@10.0.0.7:22/run/podman.sock other'
    echo 'apvm-connection true ssh://qa:pw@example.test:22/run/podman.sock my machine'";

/// Podman 5 with connections of which none is the default.
const NO_DEFAULT: &str = "echo 'apvm-connection false ssh://h/run/podman.sock other'";

/// The answer to [`REMOTE`] of a remote Podman.
const OWN_SOCKET: &str = "echo 'apvm-remote true unix:///run/podman.sock'";

/// A Podman that was found, in an environment that names `address` and
/// `connection` for it, and the questions about where it is.
///
/// # Arguments
///
/// * `version` - Its version
/// * `connections` - Its answer to [`CONNECTIONS`]
fn located(
    version: &str,
    connections: &str,
    address: Option<&str>,
    connection: Option<&str>,
) -> (Engine, Vec<String>) {
    let folder = folder();
    let fake = FakeEngine::install(folder.path(), "podman");
    fake.work_remotely();
    fake.answer("--version", &format!("echo 'podman version {version}'"));
    fake.answer("info", OWN_SOCKET);
    fake.answer("system-connection", connections);
    let search = Search {
        podman_address: address.map(String::from),
        podman_connection: connection.map(String::from),
        ..search(folder.path())
    };
    let engine = runtime().block_on(search.find(None)).expect("an engine");
    let calls = fake.calls().into_iter().skip(3);
    (engine, calls.map(|call| call[0].clone()).collect())
}

/// In Podman's own order, which 4.4 and 4.9 do not share: rather no address than
/// a wrong one.
#[test]
fn a_remote_podman_is_told_with_the_address_it_works_with() {
    const LIST: &[&str] = &["system"];
    let default = Some("ssh://[REDACTED]@example.test:22/run/podman.sock");
    let other = Some("ssh://[REDACTED]@10.0.0.7:22/run/podman.sock");
    let own = Some("unix:///run/podman.sock");
    let host = Some("tcp://example.test:8080");
    for (version, connections, address, connection, told, calls) in [
        ("5.4.2", CONNECTED, None, None, default, LIST),
        ("4.4.4", CONNECTED, None, None, default, LIST),
        ("5.4.2", CONNECTED, None, Some("other"), other, LIST),
        ("4.4.4", CONNECTED, None, Some("other"), other, LIST),
        ("5.4.2", CONNECTED, None, Some("my machine"), default, LIST),
        ("5.4.2", CONNECTED, host, None, host, &[]),
        ("5.4.2", CONNECTED, host, Some("other"), other, LIST),
        ("10.0.0", CONNECTED, host, Some("other"), other, LIST),
        ("4.9.3", CONNECTED, host, Some("other"), None, &[]),
        // Its usual socket on this machine
        ("5.4.2", ":", None, None, own, &["system", "info"]),
        (
            "5.4.2",
            "echo wrapped",
            None,
            None,
            own,
            &["system", "info"],
        ),
        // Not known
        ("5.4.2", CONNECTED, None, Some("gone"), None, LIST),
        ("5.4.2", ":", None, Some("gone"), None, LIST),
        ("5.4.2", NO_DEFAULT, None, None, None, LIST),
        ("5.4.2", "exit 1", None, None, None, LIST),
    ] {
        let (engine, asked) = located(version, connections, address, connection);
        let case = format!("{version} {address:?} {connection:?} {connections}");
        assert_eq!(engine.address().map(Shown::as_str), told, "{case}");
        assert_eq!(asked, calls, "{case}");
        assert_eq!(engine.is_elsewhere(), told != own, "{case}");
    }
}

/// It would look like one of this machine.
#[test]
fn a_socket_that_a_remote_podman_does_not_tell_well_is_no_address() {
    for told in ["false unix:///run/p.sock", "true", "true /run/p.sock", "x"] {
        assert_eq!(remote_socket(&format!("apvm-remote {told}")), None);
    }
}

/// With a wrapper that takes the variable away.
#[test]
fn a_podman_that_is_no_remote_one_is_nowhere_else() {
    let folder = folder();
    let fake = FakeEngine::install(folder.path(), "podman");
    let search = Search {
        podman_address: Some("ssh://qa@example.test/run/podman.sock".into()),
        podman_connection: Some("other".into()),
        ..search(folder.path())
    };
    let engine = runtime().block_on(search.find(None)).expect("an engine");
    assert_eq!(engine.address(), None);
    assert!(!engine.is_elsewhere() && !engine.is_reached_by_ssh());
    assert_eq!(fake.calls().len(), 3);
}

/// The connection may be another one than the address, and need it.
#[test]
fn the_agent_stays_while_it_is_not_known_where_podman_is() {
    let ssh = Some("ssh://qa@example.test/run/podman.sock");
    for (version, connection, needs_agent) in [
        ("4.9.3", Some("other"), true),
        ("5.4.2", Some("here"), false),
        ("5.4.2", None, true),
    ] {
        let here = "echo 'apvm-connection false unix:///run/podman.sock here'";
        let (engine, _) = located(version, here, ssh, connection);
        assert_eq!(engine.is_reached_by_ssh(), needs_agent, "{version}");
    }
}

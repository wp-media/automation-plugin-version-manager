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
const DOCKERS_CALLS: [&[&str]; 3] = [&["--version"], &CONTEXT, &ANSWERS];

/// The calls of a search that finds Podman.
const PODMANS_CALLS: [&[&str]; 2] = [&["--version"], &ANSWERS];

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
        podman: Named::default(),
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
    assert_eq!(docker.calls(), DOCKERS_CALLS);
    assert_eq!(presence(&folder, None), Presence::Usable(PODMAN));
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
    assert_eq!(presence(&folder, Some(PODMAN)), Presence::Absent);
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
    assert_eq!(presence(&folder, None), Presence::Absent);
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
    assert_eq!(podman.calls(), PODMANS_CALLS);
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
    FakeEngine::install(folder.path(), "podman");
    let search = Search {
        podman: Named {
            address: Some("ssh://qa@example.test/run/podman.sock".into()),
            connection: None,
        },
        ..search(folder.path())
    };
    let engine = runtime().block_on(search.find(None)).expect("an engine");
    assert!(engine.is_reached_by_ssh());
}

/// It would use this machine's engine, and apvm name the other one.
#[test]
fn a_podman_that_ignores_the_environment_is_not_used_instead() {
    let found = |version: &str, address: Option<&str>, connection: Option<&str>| {
        let folder = folder();
        let podman = FakeEngine::install(folder.path(), "podman");
        podman.answer("--version", &format!("echo a wrapper; echo '{version}'"));
        let search = Search {
            podman: Named {
                address: address.map(String::from),
                connection: connection.map(String::from),
            },
            ..search(folder.path())
        };
        let found = runtime().block_on(search.find(None));
        (found.map(drop), podman.calls().len())
    };
    let old = "podman version 3.4.4";
    let address = Some("ssh://example.test/podman.sock");
    for (address, connection, name) in [
        (address, None, PODMAN_ADDRESS),
        (None, Some("far"), PODMAN_CONNECTION),
        (address, Some("far"), PODMAN_CONNECTION),
    ] {
        let told = "which names another one: that needs Podman 4";
        let detail = Shown::line(&format!("Podman 3.4.4 ignores {name}, {told}"));
        let engine = PODMAN;
        let refused = Err(Error::NotRunning { engine, detail });
        assert_eq!(found(old, address, connection), (refused, 1));
        for new in [
            "podman version 4.0.0",
            "podman version 10.1",
            "podman version x",
        ] {
            assert_eq!(found(new, address, connection).0, Ok(()), "{new}");
        }
    }
    // Nothing is named
    assert_eq!(found(old, None, None).0, Ok(()));
    assert_eq!(found(old, Some(""), Some("")).0, Ok(()));
}

#[test]
fn an_engine_that_hangs_is_given_up_after_ten_seconds() {
    for call in ["--version", "context-inspect", "ps"] {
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
        assert!(calls.len() >= 6, "{calls:?}");
        for (n, call) in calls.iter().enumerate() {
            let env = docker.env(n + 1);
            assert!(!env.contains("faketoken1"), "{env}");
            assert!(!env.contains("DOCKER_DEFAULT_PLATFORM"), "{env}");
            assert!(env.contains(&format!("DOCKER_HOST={address}")), "{env}");
            // Only the question the engine itself answers needs the agent
            let answers = call[0] == "ps";
            assert_eq!(env.contains("SSH_AUTH_SOCK"), agent && answers, "{env}");
        }
    }
}

/// Podman with two connections, the first one the default.
const CONNECTED: &str = "echo 'some wrapper'
    echo 'apvm-connection false ssh://core@10.0.0.7:22/run/podman.sock other'
    echo 'apvm-connection true ssh://qa:pw@example.test:22/run/podman.sock my machine'";

/// The address of a Podman after [`Engine::locate`], and the number of
/// questions that took.
///
/// # Arguments
///
/// * `remote` - Its answer to [`REMOTE`]
/// * `connections` - Its answer to [`CONNECTIONS`]
/// * `known` - The address the environment gives
/// * `connection` - The connection the environment names
async fn located(
    remote: &str,
    connections: &str,
    known: Option<&str>,
    connection: Option<&str>,
) -> (Option<String>, usize) {
    let folder = folder();
    let fake = FakeEngine::install(folder.path(), "podman");
    fake.answer("info", remote);
    fake.answer("system-connection", connections);
    let mut engine = Engine::new(folder.path().join("podman"), PODMAN, Vec::new());
    engine.address = known.map(Shown::line);
    engine.locate(connection).await;
    let address = engine.address().map(ToString::to_string);
    (address, fake.calls().len())
}

#[test]
fn a_remote_podman_is_told_with_the_address_of_its_connection() {
    must_end(|| {
        runtime().block_on(async {
            let remote = "echo 'apvm-remote true unix:///run/podman.sock'";
            let local = "echo 'apvm-remote false /run/user/1/podman.sock'";
            let default = "ssh://[REDACTED]@example.test:22/run/podman.sock";
            let other = "ssh://[REDACTED]@10.0.0.7:22/run/podman.sock";
            let own = "unix:///run/podman.sock";
            let host = "tcp://example.test:8080";
            for (remote, connections, known, named, address, calls) in [
                (remote, CONNECTED, None, None, Some(default), 2),
                (remote, CONNECTED, None, Some(""), Some(default), 2),
                (remote, CONNECTED, None, Some("other"), Some(other), 2),
                (
                    remote,
                    CONNECTED,
                    None,
                    Some("my machine"),
                    Some(default),
                    2,
                ),
                // Podman takes the connection before the address
                (remote, CONNECTED, Some(host), Some("other"), Some(other), 2),
                (remote, CONNECTED, Some(host), None, Some(host), 0),
                // Without connections, or an old one that does not tell them
                (remote, "", None, None, Some(own), 2),
                (remote, "exit 1", None, None, Some(own), 2),
                (local, CONNECTED, None, None, None, 1),
                ("exit 1", CONNECTED, None, None, None, 1),
                ("echo nothing", CONNECTED, None, None, None, 1),
            ] {
                let found = located(remote, connections, known, named).await;
                let expected = (address.map(String::from), calls);
                assert_eq!(found, expected, "{known:?} {named:?}");
            }
        });
    });
}

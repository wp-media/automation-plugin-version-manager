//! Finding a real engine and holding a real container. Ignored: they run in
//! CI and in the lab, never with the engine of a development machine:
//!
//! ```text
//! APVM_E2E_CONTAINER=docker cargo test -p apvm-container --test engine_e2e -- --ignored
//! ```
//!
//! - `APVM_E2E_CONTAINER`: `docker` or `podman`; without it nothing runs.
//! - `APVM_E2E_IMAGE`: an image with a shell, downloaded if it is missing.
//! - `APVM_E2E_REASON`: for an engine that cannot be used, the expected
//!   `err.reason` (`notRunning`, `noPermission`, `tooOld`, or `notDocker` with
//!   `DOCKER_HOST` at `podman system service`); then only that is checked.

use std::time::{Duration, Instant};

use apvm_container::{Engine, Error, Kind, Presence, held::Held, presence};

/// How long a container may take to start.
const WAIT: Duration = Duration::from_secs(60);

/// What a container runs that ends with its stdin.
const HOLD: &str = "echo up; cat >/dev/null";

/// The engine to test with, if any is named.
fn wanted() -> Option<Kind> {
    let name = std::env::var("APVM_E2E_CONTAINER").ok()?;
    let kind = Kind::ALL.into_iter().find(|kind| kind.name() == name);
    Some(kind.expect("APVM_E2E_CONTAINER is docker or podman"))
}

/// The usable engine of a test, with the image; `None` to skip the test.
async fn engine() -> Option<Engine> {
    if std::env::var_os("APVM_E2E_REASON").is_some() {
        return None;
    }
    let engine = Engine::find(Some(wanted()?), &[]).await.expect("an engine");
    if run(&engine, &["image", "inspect", &image()]).await.is_err() {
        run(&engine, &["pull", "-q", &image()])
            .await
            .expect("the image");
    }
    Some(engine)
}

/// The image of the containers.
fn image() -> String {
    std::env::var("APVM_E2E_IMAGE").unwrap_or("docker.io/library/alpine:3.23".into())
}

/// Runs an engine command to its end.
///
/// # Returns
///
/// Its stdout, or its stderr if it failed.
async fn run(engine: &Engine, args: &[&str]) -> Result<String, String> {
    let mut command = engine.command();
    let output = apvm_process::output(command.args(args)).await;
    let output = output.expect("the engine's program");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    if output.status.success() {
        Ok(text(&output.stdout))
    } else {
        Err(text(&output.stderr))
    }
}

/// Starts a container with a volume that runs a shell script.
async fn start(engine: &Engine, script: &str) -> Result<Held, Error> {
    let image = image();
    let args = ["-v", "/work", &image, "sh", "-c", script].map(String::from);
    Held::start(engine, "test", &args, "up", WAIT).await
}

/// apvm's containers in any state, and all volumes.
async fn left(engine: &Engine) -> (String, String) {
    let ours = "label=dev.apvm.container=1";
    let format = "{{.Names}} {{.Status}}";
    let containers = ["ps", "-a", "--filter", ours, "--format", format];
    let containers = run(engine, &containers).await.expect("the containers");
    let volumes = run(engine, &["volume", "ls", "-q"]).await;
    (containers, volumes.expect("the volumes"))
}

/// How long an engine may take until all is gone: a busy one has been seen to
/// need more than 10 s for 40 containers at once.
const GONE: Duration = Duration::from_secs(90);

/// Waits until no container and no volume is left.
async fn nothing_is_left(engine: &Engine, after: &str) {
    let started = Instant::now();
    loop {
        let left = left(engine).await;
        if left == (String::new(), String::new()) {
            println!("{after}: gone after {:?}", started.elapsed());
            return;
        }
        assert!(started.elapsed() < GONE, "{after}: {left:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn the_state_of_the_engine_is_told() {
    let Some(kind) = wanted() else { return };
    let started = Instant::now();
    let present = presence(Some(kind), &[]).await;
    println!("{present:?} after {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_millis(1500));
    let found = Engine::find(Some(kind), &[]).await;
    match std::env::var("APVM_E2E_REASON") {
        Ok(reason) => {
            let error = found.expect_err("it is not usable");
            println!("{error}");
            assert_eq!(error.reason(), reason);
            // Starting one that no build would use helps nobody
            let wanted = Some(kind);
            let expected = match error.reason() {
                "notDocker" => Some(Presence::Foreign { wanted }),
                "tooOld" => Some(Presence::Absent { wanted }),
                _ => error.engine().map(Presence::Silent),
            };
            assert_eq!(expected, Some(present));
        }
        Err(_) => {
            let engine = found.expect("a usable engine");
            println!("{engine:?}");
            assert_eq!(present, Presence::Usable(engine.kind()));
        }
    }
}

/// One after the other: each looks at everything that is left.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_held_container_is_gone_when_it_is_let_go() {
    let Some(engine) = engine().await else { return };
    nothing_is_left(&engine, "before").await;

    let held = start(&engine, HOLD).await.expect("a container");
    let mut inside = held.exec(&["-w", "/work"], &["pwd"]);
    let output = apvm_process::output(&mut inside).await.expect("pwd");
    assert_eq!(output.stdout, b"/work\n");
    held.finish().await;
    // `run` waits for the removal, and so does `finish`
    assert_eq!(left(&engine).await, (String::new(), String::new()));

    let held = start(&engine, HOLD).await.expect("a container");
    drop(held);
    nothing_is_left(&engine, "dropped").await;

    let mut held = start(&engine, "echo up; sleep 1; echo deadline; exit 3")
        .await
        .expect("a container");
    assert_eq!(held.ended(Duration::from_millis(100)).await, None);
    let exit = held.ended(WAIT).await.expect("its end");
    assert_eq!((exit.code, exit.last_line.as_str()), (Some(3), "deadline"));
    nothing_is_left(&engine, "ended").await;

    let error = start(&engine, "echo no >&2; exit 1")
        .await
        .expect_err("it ends");
    // `podman-docker` says first that it is not Docker
    let error = error.to_string();
    assert!(
        error.starts_with("the container could not be started: "),
        "{error}"
    );
    assert!(error.ends_with("no"), "{error}");
    let args = ["localhost/apvm-none:1".to_string()];
    let error = Held::start(&engine, "test", &args, "up", WAIT).await;
    println!("{}", error.expect_err("no such image"));
    nothing_is_left(&engine, "failed").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_start_that_is_given_up_at_any_moment_leaves_no_container() {
    let Some(engine) = engine().await else { return };
    for delay in (0..400).step_by(10) {
        let limit = Duration::from_millis(delay);
        let _ = tokio::time::timeout(limit, start(&engine, HOLD)).await;
    }
    nothing_is_left(&engine, "given up").await;
}

/// Set for the process that stands in for apvm: how it ends, and after how
/// many milliseconds.
const APVM: &str = "APVM_TEST_ENDING";

/// apvm may end in the middle of a start: the CLI after a time limit (its
/// runtime waits 2 s for blocking tasks), Node.js with `process.exit()` (the
/// scope is killed, nothing is dropped).
#[test]
#[ignore = "needs a real engine"]
fn an_apvm_that_ends_at_any_moment_leaves_no_container() {
    let runtime = || {
        let mut builder = tokio::runtime::Builder::new_current_thread();
        builder.enable_all().build().expect("a runtime")
    };
    if let Ok(ending) = std::env::var(APVM) {
        let (how, delay) = ending.split_once(' ').expect("how and when");
        let delay = Duration::from_millis(delay.parse().expect("a number"));
        let apvm = runtime();
        let engine = apvm.block_on(engine()).expect("an engine");
        let scope = apvm_process::ProcessScope::new();
        let work = scope.run(start(&engine, HOLD));
        apvm.block_on(async {
            let work = tokio::time::timeout(delay, work);
            tokio::pin!(work);
            let _ = work.as_mut().await;
            if how == "node" {
                scope.kill_all();
                std::process::exit(0);
            }
        });
        apvm.shutdown_timeout(Duration::from_secs(2));
        std::process::exit(0);
    }
    let Some(engine) = runtime().block_on(engine()) else {
        return;
    };
    let mut slowest = Duration::ZERO;
    for how in ["cli", "node"] {
        for delay in (0..300).step_by(10) {
            let started = Instant::now();
            let name = "an_apvm_that_ends_at_any_moment_leaves_no_container";
            let ended = std::process::Command::new(std::env::current_exe().expect("this program"))
                .args([name, "--exact", "--ignored"])
                .env(APVM, format!("{how} {delay}"))
                .output()
                .expect("it runs");
            assert!(ended.status.success(), "{ended:?}");
            slowest = slowest.max(started.elapsed());
        }
        runtime().block_on(nothing_is_left(&engine, how));
    }
    println!("the slowest ended after {slowest:?}");
}

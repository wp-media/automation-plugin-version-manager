//! Holding a container, with a fake engine.

use std::path::Path;

use apvm_process::test_support::{
    assert_all_gone, during, exists, jump, lines_written, must_end, recorded_pids, runtime,
};
use tempfile::TempDir;

use super::*;
use crate::Kind;
use crate::test_support::FakeEngine;

/// How long the tests let a container start.
const WAIT: Duration = Duration::from_secs(60);

/// A fake Docker in a folder of its own, found by apvm.
struct Setup {
    /// The folder; removed at the end.
    folder: TempDir,
    /// The fake.
    fake: FakeEngine,
    /// The engine.
    engine: Engine,
}

impl Setup {
    /// A Docker whose `run` does what `script` says.
    fn new(script: &str) -> Self {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let fake = FakeEngine::install(folder.path(), "docker");
        fake.answer("run", script);
        let engine = Engine::new(folder.path().join("docker"), Kind::Docker, Vec::new());
        Self {
            folder,
            fake,
            engine,
        }
    }

    /// A path in the folder.
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.folder.path().join(name)
    }

    /// Starts a container.
    async fn start(&self) -> Result<Held> {
        let args = ["img", "sh"].map(String::from);
        Held::start(&self.engine, "build", &args, "ready", WAIT).await
    }

    /// Starts a container that must become ready.
    async fn held(&self) -> Held {
        self.start().await.expect("a container")
    }
}

/// Runs a test that must not hang.
fn test<F: Future<Output = ()>>(run: impl FnOnce() -> F + Send + 'static) {
    must_end(|| runtime().block_on(run()));
}

/// Shell script that hands stdin on to a process outside the tree that
/// apvm kills, as an engine's daemon is. It writes `let go` to `file` when
/// stdin is closed.
fn daemon(file: &Path) -> String {
    let file = file.display();
    format!("sh -c '(cat >/dev/null; echo let go >>\"{file}\") <&3 3<&- >/dev/null 2>&1 &' 3<&0")
}

#[test]
fn a_container_gets_a_name_and_a_label_and_no_rights() {
    test(|| async {
        let setup = Setup::new("hold ready");
        let held = setup.held().await;
        let pid = std::process::id();
        let start = format!("apvm-build-{pid}-");
        let random = held.name().strip_prefix(&start).expect("its name");
        assert_eq!(random.len(), 8);
        assert!(
            random
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
        let run = [
            "run",
            "-i",
            "--rm",
            "--pull=never",
            "--privileged=false",
            "--name",
            held.name(),
            "--label",
            "dev.apvm.container=1",
            "img",
            "sh",
        ];
        assert_eq!(setup.fake.calls(), [run]);
        let other = setup.held().await;
        assert_ne!(held.name(), other.name());
    });
}

#[test]
fn a_command_in_the_container_goes_through_the_engine() {
    test(|| async {
        let setup = Setup::new("hold ready");
        setup.fake.answer("exec", "echo done");
        let held = setup.held().await;
        let mut command = held.exec(
            &["--user", "1000:1000", "-w", "/work"],
            &["sh", "-c", "npm ci"],
        );
        let output = apvm_process::output(&mut command).await.expect("it runs");
        assert_eq!(output.stdout, b"done\n");
        let exec = [
            "exec",
            "--user",
            "1000:1000",
            "-w",
            "/work",
            held.name(),
            "sh",
            "-c",
            "npm ci",
        ];
        assert_eq!(setup.fake.calls()[1], exec);
        // Made by the one function for engine commands
        let without_agent = |(name, value): (&std::ffi::OsStr, Option<_>)| {
            name == "SSH_AUTH_SOCK" && value.is_none()
        };
        assert!(command.as_std().get_envs().any(without_agent));
    });
}

#[test]
fn it_is_ready_when_the_word_is_a_line_of_its_own() {
    test(|| async {
        // Late, in pieces, with a Windows line end and more after it
        let script = "echo not ready; printf 'rea'; sleep 0.05; printf 'dy\\r\\nmore\\n'; hold ''";
        let mut held = Setup::new(script).held().await;
        assert_eq!(held.ended(Duration::ZERO).await, None);
    });
}

#[test]
fn one_that_ends_before_it_is_ready_tells_why() {
    for (script, detail) in [
        (
            "echo 'No such image: img' >&2; exit 125",
            "No such image: img",
        ),
        ("echo not ready; exit 1", "not ready"),
        ("echo ready soon; exit 1", "ready soon"),
        ("exit 7", "it ended at once (exit status 7)"),
        ("exit 0", "it ended at once (exit status 0)"),
        ("kill -9 $$", "it ended at once (exit status unknown)"),
        ("printf 'a\\033[2J' >&2; exit 1", "a\\u{1b}[2J"),
    ] {
        test(move || async move {
            let error = Setup::new(script).start().await.expect_err(script);
            let detail = Shown::line(detail);
            let engine = Kind::Docker;
            assert_eq!(error, Error::Start { engine, detail });
        });
    }
}

#[test]
fn one_that_is_ready_and_ends_at_once_was_started() {
    test(|| async {
        let mut held = Setup::new("echo ready; echo deadline; exit 3").held().await;
        let exit = held.ended(WAIT).await.expect("it ended");
        assert_eq!(exit.last_line.as_str(), "deadline");
        assert_eq!(exit.code, Some(3));
    });
}

#[test]
fn one_that_never_gets_ready_is_given_up_and_killed_later() {
    test(|| async {
        let setup = Setup::new("");
        let (pids, let_go) = (setup.path("pids"), setup.path("let-go"));
        let script = format!(
            "{}; echo slow >&2; echo $$ >>'{}'; exec sleep 60",
            daemon(&let_go),
            pids.display()
        );
        setup.fake.answer("run", &script);
        let clock = async {
            lines_written(&pids, 1).await;
            // Its message, written before, is read meanwhile
            tokio::time::sleep(Duration::from_millis(50)).await;
            jump(WAIT);
        };
        let error = during(setup.start(), clock).await.expect_err("never ready");
        let detail = Shown::text("it was not ready within 60 s\nslow");
        let engine = Kind::Docker;
        assert_eq!(error, Error::Start { engine, detail });

        lines_written(&let_go, 1).await;
        assert!(recorded_pids(&pids).iter().all(|&pid| exists(pid)));
        jump(FINISH_LIMIT);
        assert_all_gone(recorded_pids(&pids), "the engine's program").await;
    });
}

#[test]
fn an_engine_that_cannot_run_starts_nothing() {
    test(|| async {
        let engine = Engine::new("/nowhere/docker".into(), Kind::Podman, Vec::new());
        let error = Held::start(&engine, "build", &[], "ready", WAIT).await;
        let error = error.expect_err("no such program");
        assert_eq!(
            (error.reason(), error.engine()),
            ("start", Some(Kind::Podman))
        );
    });
}

#[test]
fn an_end_is_told_with_its_status_and_last_line_as_often_as_asked() {
    test(|| async {
        let setup = Setup::new("");
        let go = setup.path("go");
        let script = format!(
            "echo ready; until [ -e '{}' ]; do sleep 0.02; done; echo; echo 'disk\t9 KiB'; echo; exit 4",
            go.display()
        );
        setup.fake.answer("run", &script);
        let mut held = setup.held().await;
        assert_eq!(held.ended(Duration::from_millis(50)).await, None);
        std::fs::write(&go, "").expect("the file");
        for wait in [WAIT, Duration::ZERO] {
            let exit = held.ended(wait).await.expect("it ended");
            assert_eq!(exit.last_line, Shown::line("disk\t9 KiB"));
            assert_eq!(exit.code, Some(4));
        }
    });
}

#[test]
fn any_amount_of_output_neither_blocks_nor_fills_memory() {
    test(|| async {
        // 1 MB on each stream, stdout as one line, and no newline at the end
        let flood = "head -c 1000000 /dev/zero | tr '\\0' x";
        let script = format!("echo ready; {flood} >&2; {flood}; echo; printf last; exit 5");
        let mut held = Setup::new(&script).held().await;
        let exit = held.ended(WAIT).await.expect("it ended");
        assert_eq!((exit.code, exit.last_line.as_str()), (Some(5), "last"));
        assert_eq!(held.printed.messages.len(), KEPT);
        assert!(held.printed.line.len() <= KEPT);
    });
}

#[test]
fn what_an_ended_program_left_behind_does_not_hold_the_answer() {
    test(|| async {
        let setup = Setup::new("");
        let pids = setup.path("pids");
        // It keeps stdout and stderr open
        let left = format!("sh -c 'sleep 60 & echo $! >>\"{}\"'", pids.display());
        setup
            .fake
            .answer("run", &format!("{left}; echo ready; exit 3"));
        let mut held = setup.held().await;
        held.end().await;
        let clock = async {
            tokio::task::yield_now().await;
            jump(SETTLE);
        };
        let exit = during(held.ended(WAIT), clock).await.expect("it ended");
        assert_eq!(exit.code, Some(3));
        for pid in recorded_pids(&pids) {
            assert!(exists(pid), "it was to hold the pipes");
            let _ = kill(pid.as_raw_nonzero().get());
        }
    });
}

/// Ends a process a test left behind on purpose.
fn kill(pid: i32) -> std::io::Result<std::process::ExitStatus> {
    std::process::Command::new("kill")
        .arg(pid.to_string())
        .status()
}

#[test]
fn finish_lets_go_of_stdin_and_waits_for_the_end() {
    test(|| async {
        let setup = Setup::new("");
        let gone = setup.path("gone");
        let script = format!("hold ready; sleep 0.1; echo gone >'{}'", gone.display());
        setup.fake.answer("run", &script);
        setup.held().await.finish().await;
        // No waiting here: it was over when `finish` returned
        assert!(gone.exists());
    });
}

#[test]
fn finish_gives_up_after_ten_seconds() {
    test(|| async {
        let setup = Setup::new("");
        let pids = setup.path("pids");
        let script = format!("echo $$ >>'{}'; hold ready; exec sleep 60", pids.display());
        setup.fake.answer("run", &script);
        let held = setup.held().await;
        let clock = async {
            setup.fake.let_go(1).await;
            jump(FINISH_LIMIT);
        };
        during(held.finish(), clock).await;
        assert_all_gone(recorded_pids(&pids), "the engine's program").await;
    });
}

#[test]
fn dropped_it_kills_the_program_and_lets_go_of_stdin() {
    test(|| async {
        let setup = Setup::new("");
        let (pids, let_go) = (setup.path("pids"), setup.path("let-go"));
        let script = format!(
            "{}; echo $$ >>'{}'; echo ready; exec sleep 60",
            daemon(&let_go),
            pids.display()
        );
        setup.fake.answer("run", &script);
        let held = setup.held().await;
        assert!(!let_go.exists());
        drop(held);
        assert_all_gone(recorded_pids(&pids), "the engine's program").await;
        lines_written(&let_go, 1).await;
    });
}

#[test]
fn dropped_while_it_starts_it_may_undo_what_it_began() {
    test(|| async {
        // The engine's program made the container and is about to start it:
        // it must live to see it end and be removed
        let setup = Setup::new("");
        let (begun, gone) = (setup.path("begun"), setup.path("gone"));
        let script = format!(
            "echo x >>'{}'; hold up; sleep 0.2; echo gone >>'{}'",
            begun.display(),
            gone.display()
        );
        setup.fake.answer("run", &script);
        tokio::select! {
            _ = setup.start() => panic!("it is never ready"),
            () = lines_written(&begun, 1) => {}
        }
        lines_written(&gone, 1).await;
    });
}

#[test]
fn dropped_while_it_starts_a_program_that_hangs_is_killed() {
    test(|| async {
        let setup = Setup::new("");
        let pids = setup.path("pids");
        let script = format!("echo $$ >>'{}'; exec sleep 60", pids.display());
        setup.fake.answer("run", &script);
        tokio::select! {
            _ = setup.start() => panic!("it is never ready"),
            () = lines_written(&pids, 1) => {}
        }
        // The background work has to begin before its time can pass
        tokio::time::sleep(Duration::from_millis(50)).await;
        jump(FINISH_LIMIT);
        assert_all_gone(recorded_pids(&pids), "the engine's program").await;
    });
}

#[test]
fn a_runtime_that_ends_kills_what_was_given_up() {
    must_end(|| {
        let setup = Setup::new("");
        let pids = setup.path("pids");
        let script = format!("echo $$ >>'{}'; exec sleep 60", pids.display());
        setup.fake.answer("run", &script);
        runtime().block_on(async {
            tokio::select! {
                _ = setup.start() => panic!("it is never ready"),
                () = lines_written(&pids, 1) => {}
            }
        });
        // Killed, but nobody is left to reap it
        let pid = recorded_pids(&pids)[0].as_raw_nonzero().to_string();
        assert!(apvm_process::test_support::stops_soon(&pid));
    });
}

#[test]
fn a_terminals_interrupt_does_not_reach_it() {
    test(|| async {
        let setup = Setup::new("");
        let ids = setup.path("ids");
        // A terminal signals its foreground group: apvm's, not this one
        let script = format!(
            "echo $$ >>'{0}'; ps -o pgid= -p $$ >>'{0}'; hold ready",
            ids.display()
        );
        setup.fake.answer("run", &script);
        let _held = setup.held().await;
        let ids = recorded_pids(&ids);
        assert_eq!(ids.len(), 2, "its process and its group");
        assert_eq!(ids[0], ids[1]);
    });
}

#[test]
fn a_scope_that_is_killed_ends_it() {
    test(|| async {
        let setup = Setup::new("");
        let pids = setup.path("pids");
        let script = format!("echo $$ >>'{}'; echo ready; exec sleep 60", pids.display());
        setup.fake.answer("run", &script);
        let scope = apvm_process::ProcessScope::new();
        let mut held = scope.run(setup.held()).await;
        // What Node.js does at `process.exit()`
        scope.kill_all();
        assert_eq!(held.ended(WAIT).await.expect("it ended").code, None);
        assert_all_gone(recorded_pids(&pids), "the engine's program").await;
    });
}

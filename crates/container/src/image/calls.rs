//! Two ways to run the engine's program besides those of `apvm-process`: a
//! question it answers soon, and work that must not be stopped half-way.

use std::io;
use std::pin::pin;
use std::process::Output;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::Engine;
use crate::engine::message;
use crate::held::shield_from_interrupt;
use crate::shown::Shown;

/// How long an engine may take for a question, or to remove something.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);

/// How long [`to_its_end`] goes on for nobody. A runtime that shuts down
/// waits for it.
const ALONE_LIMIT: Duration = Duration::from_secs(60);

/// How much is kept of what the engine and the scripts print.
pub(super) const KEPT: usize = 64 * 1024;

/// Asks the engine something it answers soon.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `args` - The arguments of its program
///
/// # Returns
///
/// What it printed.
///
/// # Errors
///
/// Why it failed, or that it gave no answer in time.
pub(crate) async fn answer(engine: &Engine, args: &[&str]) -> Result<String, Shown> {
    match output(engine, args, KEPT).await? {
        output if output.status.success() => Ok(text(&output)),
        output => Err(message(&output)),
    }
}

/// Asks for facts about several things, of which some may not be there: the
/// engine tells the others, and fails.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `args` - The arguments of its program
///
/// # Returns
///
/// What it printed, and why it failed if it did.
pub(crate) async fn facts(engine: &Engine, args: &[&str]) -> (String, Result<(), Shown>) {
    /// Many images with many layers each.
    const MOST: usize = 4 * 1024 * 1024;
    match output(engine, args, MOST).await {
        Ok(output) if output.status.success() => (text(&output), Ok(())),
        Ok(output) => (text(&output), Err(message(&output))),
        Err(said) => (String::new(), Err(said)),
    }
}

/// What a program printed on stdout.
fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Runs the engine's program to its end, within [`ANSWER_LIMIT`].
///
/// # Arguments
///
/// * `engine` - The engine
/// * `args` - The arguments
/// * `kept` - How much is kept of what it prints
///
/// # Errors
///
/// That it did not run, or not in time.
async fn output(engine: &Engine, args: &[&str], kept: usize) -> Result<Output, Shown> {
    let mut command = engine.command();
    let running = apvm_process::output_tail(command.args(args), kept);
    match timeout(ANSWER_LIMIT, running).await {
        Ok(Ok(tail)) => Ok(tail.output),
        Ok(Err(error)) => Err(Shown::text(&error.to_string())),
        Err(_) => {
            let seconds = ANSWER_LIMIT.as_secs();
            Err(Shown::text(&format!("no answer within {seconds} s")))
        }
    }
}

/// Runs a download or a commit. Stopped half-way, engines keep up to 170 MB
/// that no command shows: Podman until somebody finds the files, Docker for 8
/// hours. Whole, it is an image that the next clean-up removes.
///
/// So neither a Ctrl-C nor a [`ProcessScope`](apvm_process::ProcessScope)
/// reaches it, and it outlives an apvm that is killed. When the future is
/// dropped, it has a minute more in the background; then it is killed, as its
/// engine or the network hangs. Once apvm was killed nobody does that: it ends
/// with the engine's own limits (a stalled download ran for over 400 s).
///
/// # Arguments
///
/// * `command` - From [`Engine::command`]
///
/// # Returns
///
/// How it ended, and the last of what it printed.
///
/// # Errors
///
/// As [`apvm_process::output_tail`].
pub(super) async fn to_its_end(command: Command) -> io::Result<Output> {
    to_its_end_within(command, ALONE_LIMIT).await
}

/// [`to_its_end`] with its limit.
async fn to_its_end_within(mut command: Command, alone: Duration) -> io::Result<Output> {
    shield_from_interrupt(&mut command);
    // Dropped with this future, which ends the wait of `given_up`
    let (_waiting, given_up) = oneshot::channel::<()>();
    let work = move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let mut running = pin!(apvm_process::output_tail(&mut command, KEPT));
            tokio::select! {
                ended = &mut running => return ended,
                _ = given_up => {}
            }
            timeout(alone, running).await?
        })
    };
    // A blocking task, as only that outlives the end of the caller's work in
    // a runtime. It does not run in the caller's `ProcessScope`
    let ended = tokio::task::spawn_blocking(work).await;
    Ok(ended.map_err(io::Error::from)??.output)
}

#[cfg(all(test, unix))]
mod tests {
    use apvm_process::test_support::{
        assert_all_gone, lines_written, must_end, recorded_pids, runtime,
    };

    use super::*;

    /// A shell that runs a script.
    fn shell(script: &str) -> Command {
        let mut command = apvm_process::command("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn work_that_is_waited_for_has_no_limit() {
        must_end(|| {
            let slow = shell("sleep 0.5; echo out; echo err >&2; exit 3");
            let ended = to_its_end_within(slow, Duration::ZERO);
            let ended = runtime().block_on(ended).expect("it ran");
            assert_eq!(ended.status.code(), Some(3));
            assert_eq!(ended.stdout, b"out\n");
            assert_eq!(ended.stderr, b"err\n");
            let missing = to_its_end(apvm_process::command("/no/such/program"));
            let error = runtime().block_on(missing).expect_err("no program");
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        });
    }

    /// A terminal sends Ctrl-C to its foreground process group.
    #[test]
    fn a_ctrl_c_does_not_reach_it() {
        must_end(|| {
            let ended = to_its_end(shell("echo $$; ps -o pgid= -p $$"));
            let ended = runtime().block_on(ended).expect("it ran");
            let ids = String::from_utf8_lossy(&ended.stdout).into_owned();
            let ids: Vec<_> = ids.split_whitespace().collect();
            assert!(matches!(ids[..], [id, group] if id == group), "{ids:?}");
        });
    }

    #[test]
    fn work_for_nobody_that_hangs_is_killed() {
        must_end(|| {
            let folder = tempfile::tempdir().expect("a temporary directory");
            let pids = folder.path().join("pids");
            let file = pids.display();
            let hangs = format!("echo $$ >>'{file}'; sleep 60 & echo $! >>'{file}'; wait");
            runtime().block_on(async {
                tokio::select! {
                    _ = to_its_end_within(shell(&hangs), Duration::from_millis(100)) => {}
                    () = lines_written(&pids, 2) => {}
                }
                assert_all_gone(recorded_pids(&pids), "it was given up").await;
            });
        });
    }
}

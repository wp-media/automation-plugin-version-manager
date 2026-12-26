//! The step limit ([`BuildLimits::step`]) over the whole pipeline. With only
//! that limit set, every pause of [`BuildCommand::produce`] must be inside a
//! limited step, but for the cache lookups, which only count for the build
//! limit, and the wait for another build, which has its own bound
//! ([`limited_steps`]). Steps that really stall are stopped by moving
//! tokio's clock. Hermetic: GitHub and the git server are local fakes.

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_config::Config;
use apvm_storage::{BuildClaim, BuildKey};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio::task::JoinSet;

use super::delivery_tests::{Fixture, RELEASE};
use super::from_repo_tests::{pr_json, repo_json};
use super::{BuildCommand, BuildOutput, BuildRequest, receive_assets};
use crate::BuildLimits;
use crate::build::progress::{BuildEvent, BuildPhase, ClosureReporter, NullReporter};
use crate::commands::deadline::{WaitClock, armed};
use crate::commands::{ForkApproval, LocalSource};
use crate::error::{Error, Result};
use crate::git::GitHubRepo;
use crate::git::testutil::{file_url, git_stdout};
use crate::github::GitHubClient;
use crate::github::fake::client_routes;
use crate::process::test_support::{during, jump, must_end, runtime};

const HOUR: Duration = Duration::from_secs(3600);

/// An hour for each step, nothing for the build.
const STEP_HOUR: BuildLimits = BuildLimits {
    build: None,
    step: Some(HOUR),
};

/// Run `test` on a runtime whose clock [`jump`] moves; a hanging test fails.
fn on_a_clock(test: impl AsyncFnOnce() + Send + 'static) {
    must_end(|| runtime().block_on(async { test().await }));
}

/// The error of a build that must fail.
fn failure(result: Result<BuildOutput>) -> Error {
    match result {
        Err(error) => error,
        Ok(output) => panic!("it built {}", output.commit),
    }
}

/// Check that `error` is the step limit of an hour, reached in `step`.
fn assert_stopped_in(step: &str, error: &Error) {
    let Error::BuildTimedOut { limit, step: named } = error else {
        panic!("not timed out: {error:?}");
    };
    assert_eq!((*limit, named.as_deref()), (HOUR, Some(step)));
}

// ---- every pause ------------------------------------------------------------

/// Run a build of `fixture` with a step limit, checking that each of its
/// pauses is in a limited step, looks something up in the cache or waits for
/// another build.
///
/// # Returns
///
/// The limited steps, in order, without repetitions.
async fn limited_steps(
    fixture: &Fixture,
    github: &GitHubClient,
    request: BuildRequest,
    warm: bool,
) -> Vec<String> {
    let phase = Mutex::new(String::from("before any phase"));
    let reporter = ClosureReporter::new(|event: &BuildEvent| {
        let now = match event {
            BuildEvent::PhaseStarted {
                phase: BuildPhase::Cache,
                ..
            } => "cache".to_string(),
            BuildEvent::PhaseStarted {
                phase: BuildPhase::WaitForBuild,
                ..
            } => "another build".to_string(),
            event => format!("{event:?}"),
        };
        *phase.lock().unwrap() = now;
    });
    let config = Config::new(fixture.cache.path().to_path_buf());
    let store = Some(Arc::clone(&fixture.store));
    let command = BuildCommand::new(github, &fixture.registry, &config, store)
        .with_target_url(file_url(&fixture.origin));
    let clock = WaitClock::default();
    let mut work = pin!(command.produce(request.limits(STEP_HOUR), &reporter, warm, &clock));
    armed::take_started();
    let produced = std::future::poll_fn(|context| {
        let polled = work.as_mut().poll(context);
        if polled.is_pending() && !armed::is_armed() {
            let phase = phase.lock().unwrap();
            let unlimited = ["cache", "another build"].contains(&phase.as_str());
            assert!(unlimited, "a pause without a step limit: {phase}");
        }
        polled
    });
    produced.await.map(|_| ()).unwrap();
    assert!(!armed::is_armed(), "every limit ended");
    armed::take_started()
}

/// A request for `git_ref` into `out`.
fn request(git_ref: &str, out: &TempDir) -> BuildRequest {
    BuildRequest::new("test", git_ref, out.path())
}

#[test]
fn every_pause_of_a_registry_build_and_a_warm_is_in_a_limited_step() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::new(), TempDir::new().unwrap());
        let github = client_routes(&[]);
        let of_a_build = ["resolve the reference", "clone", "check out", "package"];

        let build = request("branch:main", &out).no_cache(true);
        let steps = limited_steps(&fixture, &github, build, false).await;
        assert_eq!(steps, of_a_build);

        let warm = request("branch:main", &out);
        let steps = limited_steps(&fixture, &github, warm, true).await;
        assert_eq!(steps[..4], of_a_build);
        assert_eq!(steps[4..], ["write the cache"]);

        // Now cached: looked up after the checkout, nothing is built.
        let build = request("branch:main", &out);
        let steps = limited_steps(&fixture, &github, build, false).await;
        assert_eq!(steps, of_a_build[..3]);
    });
}

#[test]
fn every_pause_of_a_build_that_takes_its_turn_is_in_a_limited_step() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::new(), TempDir::new().unwrap());
        let github = client_routes(&[]);
        let commit = git_stdout(fixture.origin.path(), &["rev-parse", "main"]);
        let key = BuildKey::new("test", "1.0.0", &commit).unwrap();
        let BuildClaim::Mine(other) = fixture.store.claim_build(&key, &[None]).unwrap() else {
            panic!("free");
        };
        let build = request("branch:main", &out).version(Some("1.0.0".to_string()));
        // It waits for the other build, which ends without a result.
        let steps = limited_steps(&fixture, &github, build, false);
        let ends = async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            drop(other);
        };
        let expected = [
            "resolve the reference",
            "look for another build",
            "clone",
            "check out",
            "package",
        ];
        assert_eq!(during(steps, ends).await, expected);
    });
}

#[test]
fn every_pause_of_a_local_build_is_in_a_limited_step() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::new(), TempDir::new().unwrap());
        let repo = fixture.origin.path();
        std::fs::write(repo.join("f"), "changed").unwrap();
        std::fs::write(repo.join("untracked"), "new").unwrap();
        for uncommitted in [false, true] {
            let source = LocalSource::new(repo).uncommitted(uncommitted);
            let build = request("HEAD", &out)
                .local(Some(source))
                .fork_approval(ForkApproval::Any);
            let steps = limited_steps(&fixture, &client_routes(&[]), build, false).await;
            assert_eq!(
                steps,
                ["resolve the reference", "clone", "check out", "package"]
            );
        }
    });
}

#[test]
fn every_pause_of_a_build_from_another_repository_is_in_a_limited_step() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::new(), TempDir::new().unwrap());
        let found = repo_json("other/repo", false, "main");
        let github = client_routes(&[("/repos/other/repo", 200, &found)]);
        let build = request("branch:main", &out)
            .from_repo(Some(GitHubRepo::parse("other/repo").unwrap()))
            .fork_approval(ForkApproval::Any);
        let steps = limited_steps(&fixture, &github, build, false).await;
        assert_eq!(
            steps,
            ["resolve the reference", "clone", "check out", "package"]
        );
    });
}

#[test]
fn every_pause_of_a_cached_release_download_is_in_a_limited_step() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::new(), TempDir::new().unwrap());
        fixture.cache_release();
        let route = "/repos/test/repo/releases/tags/v1.0.0";
        let github = client_routes(&[(route, 200, RELEASE)]);
        for (git_ref, warm) in [("release:v1.0.0", false), ("1.0.0", true)] {
            let download = request(git_ref, &out);
            let steps = limited_steps(&fixture, &github, download, warm).await;
            let expected = ["resolve the reference", "write the cache"];
            assert_eq!(steps, expected[..if warm { 2 } else { 1 }]);
        }
    });
}

// ---- steps that stall -------------------------------------------------------

/// A server that accepts a connection and never answers.
struct Stalled {
    listener: TcpListener,
}

impl Stalled {
    /// Listening on a local port.
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { listener }
    }

    /// Its address, as a URL ending in `/`.
    fn url(&self) -> String {
        format!("http://{}/", self.listener.local_addr().unwrap())
    }

    /// A client whose GitHub never answers.
    fn github(&self) -> GitHubClient {
        GitHubClient::anonymous_at(&self.url()).unwrap()
    }

    /// Wait for a client to connect, without blocking the runtime.
    async fn connected(&self) -> TcpStream {
        loop {
            if let Ok((client, _)) = self.listener.accept() {
                return client;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Build `git_ref` of `fixture`, letting an hour pass once this server
    /// has a client.
    ///
    /// # Returns
    ///
    /// The result, and that client's connection.
    async fn stall(
        &self,
        fixture: &Fixture,
        github: &GitHubClient,
        request: BuildRequest,
    ) -> (Result<BuildOutput>, Option<TcpStream>) {
        let config = Config::new(fixture.cache.path().to_path_buf());
        let store = Some(Arc::clone(&fixture.store));
        let command = BuildCommand::new(github, &fixture.registry, &config, store);
        let mut client = None;
        let hour_passes = async {
            client = Some(self.connected().await);
            jump(HOUR);
        };
        let request = request.limits(STEP_HOUR);
        let result = during(command.execute(request, &NullReporter, false), hour_passes).await;
        (result, client)
    }
}

/// Check that the other end of `connection` is closed or closing: the process
/// that held it is gone.
fn assert_hung_up(connection: Option<TcpStream>) {
    let mut connection = connection.expect("nobody connected");
    connection.set_nonblocking(false).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    // The end, or a reset; a timeout means the client still waits.
    if let Err(error) = connection.read_to_end(&mut Vec::new()) {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
}

#[test]
fn a_git_server_that_never_answers_ends_the_lookup_or_the_clone() {
    on_a_clock(async || {
        let (server, out) = (Stalled::new(), TempDir::new().unwrap());
        let fixture = Fixture::cloning(Some(server.url() + "repo.git"), vec![]);
        let pr = pr_json("test/repo", "test/repo", &"a".repeat(40));
        let github = client_routes(&[("/repos/test/repo/pulls/7", 200, &pr)]);
        for (git_ref, step) in [("branch:main", "resolve the reference"), ("pr:7", "clone")] {
            let build = request(git_ref, &out);
            let (result, client) = server.stall(&fixture, &github, build).await;
            assert_stopped_in(step, &failure(result));
            assert_hung_up(client);
        }
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
    });
}

#[test]
fn a_github_that_never_answers_ends_each_lookup() {
    on_a_clock(async || {
        let (server, out) = (Stalled::new(), TempDir::new().unwrap());
        let fixture = Fixture::new();
        let from_other = |request: BuildRequest| {
            let other = GitHubRepo::parse("other/repo").unwrap();
            request.from_repo(Some(other))
        };
        for request in [
            // Explicit or not, a lookup without an answer is not "not found".
            request("pr:1", &out),
            request("1", &out),
            request("v1.0.0", &out),
            request("release:latest", &out),
            request("release:v1.0.0", &out),
            from_other(request("branch:main", &out)),
        ] {
            let github = server.github();
            let (result, _) = server.stall(&fixture, &github, request).await;
            assert_stopped_in("resolve the reference", &failure(result));
        }
    });
}

/// Build `branch:main` of `fixture` into `out` with `command`, letting an
/// hour pass once it waits after the start of the `phase` whose message
/// starts with `message`.
async fn an_hour_passes_in(
    phase: BuildPhase,
    message: &str,
    command: BuildCommand<'_>,
    out: &TempDir,
) -> Result<BuildOutput> {
    let started = Notify::new();
    let reporter = ClosureReporter::new(|event: &BuildEvent| match event {
        BuildEvent::PhaseStarted {
            phase: now,
            message: text,
        } if *now == phase && text.starts_with(message) => started.notify_one(),
        _ => {}
    });
    let hour_passes = async {
        started.notified().await;
        jump(HOUR);
    };
    let build = request("branch:main", out).limits(STEP_HOUR);
    let start = tokio::time::Instant::now();
    let result = during(command.execute(build, &reporter, false), hour_passes).await;
    assert!(start.elapsed() >= HOUR, "control: the hour passed");
    result
}

#[test]
fn a_version_lookup_that_never_ends_only_skips_the_early_cache_hit() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::cloning(None, vec!["f"]), TempDir::new().unwrap());
        let github = client_routes(&[]);
        let config = Config::new(fixture.cache.path().to_path_buf());
        let store = Some(Arc::clone(&fixture.store));
        let command = BuildCommand::new(&github, &fixture.registry, &config, store)
            .with_stalled_version_lookup();
        let built = an_hour_passes_in(BuildPhase::Preflight, "Detecting", command, &out).await;
        assert!(built.unwrap().result.artifacts[0].path.is_file());
    });
}

#[test]
fn a_checkout_that_takes_too_long_is_stopped() {
    on_a_clock(async || {
        let (fixture, out) = (Fixture::new(), TempDir::new().unwrap());
        let github = client_routes(&[]);
        let config = Config::new(fixture.cache.path().to_path_buf());
        let command = BuildCommand::new(&github, &fixture.registry, &config, None);
        // Its first git command runs then, and more follow: it can't be done.
        let stopped = an_hour_passes_in(BuildPhase::Checkout, "", command, &out).await;
        assert_stopped_in("check out", &failure(stopped));
    });
}

// ---- the release download ---------------------------------------------------

/// The names and contents handed out by [`receive_assets`] for `downloads`,
/// letting an hour pass once it waits, and how it ended.
async fn received(
    downloads: JoinSet<Result<(String, Vec<u8>)>>,
) -> (Vec<(String, Vec<u8>)>, Result<()>) {
    let mut assets = Vec::new();
    let work = receive_assets(Some(HOUR), downloads, |name, bytes| {
        assets.push((name, bytes));
        Ok(())
    });
    let hour_passes = async {
        // Lets the finished downloads be received first.
        tokio::time::sleep(Duration::from_millis(50)).await;
        jump(HOUR);
    };
    let ended = during(work, hour_passes).await;
    (assets, ended)
}

#[test]
fn a_download_that_never_ends_is_stopped_and_dropped() {
    on_a_clock(async || {
        let held = Arc::new(());
        let holds = Arc::clone(&held);
        let mut downloads = JoinSet::new();
        downloads.spawn(async { Ok(("one.zip".to_string(), vec![1])) });
        downloads.spawn(async move {
            std::future::pending::<()>().await;
            drop(holds);
            Ok(("two.zip".to_string(), vec![2]))
        });

        let (assets, ended) = received(downloads).await;

        assert_eq!(assets, [("one.zip".to_string(), vec![1])]);
        assert_stopped_in("download the release", &ended.unwrap_err());
        while Arc::strong_count(&held) > 1 {
            tokio::task::yield_now().await;
        }
    });
}

#[test]
fn downloads_that_end_are_all_received_and_the_first_failure_stops_the_rest() {
    on_a_clock(async || {
        let mut downloads = JoinSet::new();
        for name in ["one.zip", "two.zip"] {
            downloads.spawn(async move { Ok((name.to_string(), vec![])) });
        }
        let (mut assets, ended) = received(downloads).await;
        ended.unwrap();
        assets.sort();
        assert_eq!(assets.len(), 2, "{assets:?}");

        let mut downloads = JoinSet::new();
        downloads.spawn(async { Err(Error::Build("HTTP 500".into())) });
        downloads.spawn(std::future::pending());
        let (_, ended) = received(downloads).await;
        assert!(matches!(ended, Err(Error::Build(reason)) if reason == "HTTP 500"));
    });
}

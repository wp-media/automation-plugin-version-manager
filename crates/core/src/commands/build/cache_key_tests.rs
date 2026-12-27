//! The cache key before a clone: found once per build
//! ([`BuildCommand::cache_key`]) and looked up as often as needed
//! ([`BuildCommand::serve_from_cache`]), each without the other and without a
//! clone; and the order in which a whole build reports both. Hermetic: the
//! repository is a `file://` one, GitHub a fake.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_config::Config;
use apvm_storage::{ArtifactStore, BuildMetadata, BuildSource, SourceArtifact, Timestamp};
use tempfile::TempDir;

use super::delivery_tests::Fixture;
use super::{BuildCommand, BuildRequest, VersionLookup};
use crate::build::ArtifactOrigin;
use crate::build::progress::{BuildEvent, ClosureReporter, NullReporter};
use crate::commands::build_target::{BuildTarget, OtherRepo};
use crate::commands::cache::CacheKey;
use crate::git::testutil::{file_url, git_stdout};
use crate::git::{RefSource, ResolvedRef};
use crate::github::GitHubClient;
use crate::github::fake::client_routes;

/// A full commit SHA that no repository has: nothing here may need it.
const COMMIT: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

/// GitHub's file tells version 1.0.0.
const FOUND: VersionLookup = VersionLookup::Ends(Some("1.0.0"));

/// The version cannot be read from GitHub.
const FAILED: VersionLookup = VersionLookup::Ends(None);

// ---- the two halves ---------------------------------------------------------

/// A command over the `test` project of a [`Fixture`], and what it needs.
struct Setup {
    fixture: Fixture,
    config: Config,
    github: GitHubClient,
    out: TempDir,
    /// The events reported so far, in words.
    events: Mutex<Vec<String>>,
}

impl Setup {
    /// An empty cache; the version is looked up on GitHub before a clone.
    fn new() -> Self {
        let fixture = Fixture::cloning(None, vec!["f"]);
        Self {
            config: Config::new(fixture.cache.path().to_path_buf()),
            fixture,
            github: client_routes(&[]),
            out: TempDir::new().unwrap(),
            events: Mutex::default(),
        }
    }

    /// The command, over `store`, whose version lookup goes as `lookup` says.
    fn command(
        &self,
        store: Option<&Arc<ArtifactStore>>,
        lookup: VersionLookup,
    ) -> BuildCommand<'_> {
        let store = store.map(Arc::clone);
        BuildCommand::new(&self.github, &self.fixture.registry, &self.config, store)
            .with_version_lookup(lookup)
    }

    /// The command over the fixture's cache.
    fn cached(&self, lookup: VersionLookup) -> BuildCommand<'_> {
        self.command(Some(&self.fixture.store), lookup)
    }

    /// A request into the output directory.
    fn request(&self) -> BuildRequest {
        BuildRequest::new("test", "branch:main", self.out.path())
    }

    /// The registry's target of the project.
    fn target(&self) -> BuildTarget {
        BuildTarget::registry(self.fixture.registry.get("test").unwrap())
    }

    /// [`BuildCommand::cache_key`] of `command`.
    async fn key(
        &self,
        command: &BuildCommand<'_>,
        request: &BuildRequest,
        target: &BuildTarget,
        resolved: &ResolvedRef,
    ) -> Option<CacheKey> {
        let project = self.fixture.registry.get("test").unwrap();
        let reporter = ClosureReporter::new(|event: &BuildEvent| self.keep(event));
        command
            .cache_key(request, project, target, resolved, &reporter)
            .await
    }

    /// Keep `event`.
    fn keep(&self, event: &BuildEvent) {
        self.events.lock().unwrap().extend(in_words(event));
    }

    /// The events since the last call.
    fn take_events(&self) -> Vec<String> {
        std::mem::take(&mut self.events.lock().unwrap())
    }

    /// When the cache's only build was last used.
    fn last_used(&self) -> Timestamp {
        let builds = self.fixture.store.list_builds(None, None).unwrap();
        let [build] = &builds[..] else {
            panic!("one build expected: {builds:?}");
        };
        build.last_used_at
    }

    /// Put a build of [`COMMIT`] at version 1.0.0 in the cache.
    fn cache_the_build(&self) {
        let file = self.fixture.origin.path().join("plugin.zip");
        std::fs::write(&file, "cached").unwrap();
        let source = BuildSource::Commit(COMMIT.to_string());
        let metadata = BuildMetadata::new("test", "1.0.0", source, COMMIT, None);
        let artifact = SourceArtifact {
            variant_id: None,
            path: file,
            target_name: "plugin.zip".to_string(),
        };
        self.fixture.store.store(&metadata, &[artifact]).unwrap();
    }
}

/// `main`, resolved to `commit`.
fn main_at(commit: Option<&str>) -> ResolvedRef {
    ResolvedRef {
        input: "branch:main".to_string(),
        source: RefSource::Branch("main".to_string()),
        git_ref: "main".to_string(),
        commit_sha: commit.map(str::to_string),
        fork: None,
    }
}

/// `event` in a few words; `None` for what the steps print.
pub(super) fn in_words(event: &BuildEvent) -> Option<String> {
    Some(match event {
        BuildEvent::PhaseStarted { phase, message } => format!("start {phase:?}: {message}"),
        BuildEvent::PhaseCompleted { phase } => format!("end {phase:?}"),
        BuildEvent::ReferenceResolved { .. } => "resolved".to_string(),
        BuildEvent::StepStarted { step } => format!("start step {}", step.label),
        BuildEvent::StepCompleted { step } => format!("end step {}", step.label),
        BuildEvent::CommandOutput { .. } => return None,
        BuildEvent::Warning(text) => format!("warning: {text}"),
        BuildEvent::SystemBuild(system) => format!("system: {system:?}"),
        BuildEvent::ContainerImage(cost) => format!("image: {cost}"),
        BuildEvent::BuildSucceeded { artifacts } => format!("{} delivered", artifacts.len()),
        BuildEvent::BuildFailed { reason } => format!("failed: {reason}"),
    })
}

#[tokio::test]
async fn a_pinned_version_gives_the_key_without_asking_or_reporting() {
    let setup = Setup::new();
    let request = setup
        .request()
        .version(Some("2.0.0".to_string()))
        .variants(vec!["pro".to_string(), "free".to_string()]);
    let command = setup.cached(FOUND);
    let key = setup
        .key(&command, &request, &setup.target(), &main_at(Some(COMMIT)))
        .await;
    let expected = CacheKey {
        commit: COMMIT.to_string(),
        version: "2.0.0".to_string(),
        variants: vec![Some("pro".to_string()), Some("free".to_string())],
    };
    assert_eq!(key, Some(expected));
    assert_eq!(setup.take_events(), [""; 0]);
}

#[tokio::test]
async fn a_version_from_github_is_looked_up_once() {
    let detecting = [
        "start Preflight: Detecting version at a1b2c3d",
        "end Preflight",
    ];
    let setup = Setup::new();
    let (request, target, main) = (setup.request(), setup.target(), main_at(Some(COMMIT)));

    let key = setup
        .key(&setup.cached(FOUND), &request, &target, &main)
        .await;
    let expected = CacheKey {
        commit: COMMIT.to_string(),
        version: "1.0.0".to_string(),
        variants: vec![None],
    };
    assert_eq!(key, Some(expected));
    assert_eq!(setup.take_events(), detecting);

    let key = setup
        .key(&setup.cached(FAILED), &request, &target, &main)
        .await;
    assert_eq!(key, None, "the version is unknown");
    assert_eq!(setup.take_events(), detecting);
}

#[tokio::test]
async fn finding_the_key_does_not_look_in_the_cache() {
    let setup = Setup::new();
    let (request, main) = (setup.request(), main_at(Some(COMMIT)));
    let command = setup.cached(FOUND);
    setup.cache_the_build();
    let stored = setup.last_used();
    // Kept in milliseconds: a later use must get a later time.
    std::thread::sleep(Duration::from_millis(5));

    let key = setup.key(&command, &request, &setup.target(), &main).await;
    assert_eq!(setup.last_used(), stored, "a lookup would count as a use");

    let served = command
        .serve_from_cache(&key.unwrap(), &request, &main, &NullReporter, false)
        .await;
    assert!(served.is_some());
    assert!(setup.last_used() > stored, "control: a lookup does count");
}

#[tokio::test]
async fn a_build_that_may_not_read_the_cache_has_no_key_and_asks_nothing() {
    let setup = Setup::new();
    let (target, main) = (setup.target(), main_at(Some(COMMIT)));
    let cached = setup.cached(FOUND);
    let request = setup.request();

    let no_store = setup.command(None, FOUND);
    let key = setup.key(&no_store, &request, &target, &main).await;
    assert_eq!(key, None, "no cache");

    let fresh = setup.request().no_cache(true);
    let key = setup.key(&cached, &fresh, &target, &main).await;
    assert_eq!(key, None, "--no-cache");

    let key = setup.key(&cached, &request, &target, &main_at(None)).await;
    assert_eq!(key, None, "no commit yet");

    let mut other = setup.target();
    other.other_repo = Some(OtherRepo {
        full_name: "test/other".to_string(),
        trusted: true,
    });
    let key = setup.key(&cached, &request, &other, &main).await;
    assert_eq!(key, None, "another repository");

    assert_eq!(setup.take_events(), [""; 0]);
    let key = setup.key(&cached, &request, &target, &main).await;
    assert!(key.is_some(), "control: else it has one");
}

#[tokio::test]
async fn one_key_can_be_looked_up_again_after_a_miss() {
    let setup = Setup::new();
    let looked_up = [
        "start Cache: Checking cache for commit a1b2c3d",
        "end Cache",
    ];
    let key = CacheKey {
        commit: COMMIT.to_string(),
        version: "1.0.0".to_string(),
        variants: vec![None],
    };
    let (request, main) = (setup.request(), main_at(Some(COMMIT)));
    let command = setup.cached(FOUND);
    let reporter = ClosureReporter::new(|event: &BuildEvent| setup.keep(event));

    let missed = command
        .serve_from_cache(&key, &request, &main, &reporter, false)
        .await;
    assert!(missed.is_none());
    assert_eq!(setup.take_events(), looked_up);

    // Meanwhile, another build stores it.
    setup.cache_the_build();
    let served = command
        .serve_from_cache(&key, &request, &main, &reporter, false)
        .await
        .expect("cached by now");
    let delivered = [looked_up[0], looked_up[1], "1 delivered"];
    assert_eq!(setup.take_events(), delivered);
    assert_eq!(served.result.artifacts[0].origin, ArtifactOrigin::Cache);
    assert_eq!(served.result.version, "1.0.0");
    assert_eq!(
        (served.commit.as_str(), served.commit_short.as_str()),
        (COMMIT, "a1b2c3d")
    );
    assert_eq!(served.branch, "main");
    assert_eq!(served.result.build_dir, setup.out.path());
    let delivered = std::fs::read(setup.out.path().join("plugin.zip")).unwrap();
    assert_eq!(delivered, b"cached");
}

// ---- a whole build ----------------------------------------------------------

/// Build `branch:main` over `setup`'s cache.
///
/// # Returns
///
/// What it reported, up to the first tool check if it built.
async fn events_until_it_builds(setup: &Setup, lookup: VersionLookup) -> Vec<String> {
    let reporter = ClosureReporter::new(|event: &BuildEvent| setup.keep(event));
    let command = setup.cached(lookup);
    let request = setup.request();
    command.execute(request, &reporter, false).await.unwrap();
    let mut events = setup.take_events();
    if let Some(built) = events.iter().position(|e| e.contains("DependencyCheck")) {
        events.truncate(built);
    }
    events
}

/// What a build of `setup`'s `branch:main` reports, in order.
struct Expected {
    /// Resolving the reference and finding the version.
    detected: Vec<String>,
    /// Looking the key up.
    looked_up: Vec<String>,
    /// The clone, the checkout and the second look at the cache.
    cloned: Vec<String>,
}

impl Expected {
    /// For the commit `main` is at.
    fn of(setup: &Setup) -> Self {
        let head = git_stdout(setup.fixture.origin.path(), &["rev-parse", "main"]);
        let (short, url) = (&head[..7], file_url(&setup.fixture.origin));
        Self {
            detected: vec![
                "start Preflight: Resolving 'branch:main' against remote".to_string(),
                "end Preflight".to_string(),
                "resolved".to_string(),
                format!("start Preflight: Detecting version at {short}"),
                "end Preflight".to_string(),
            ],
            looked_up: vec![
                format!("start Cache: Checking cache for commit {short}"),
                "end Cache".to_string(),
            ],
            cloned: vec![
                format!("start Clone: Cloning {url}"),
                "end Clone".to_string(),
                "start Checkout: Checking out branch 'main'".to_string(),
                "end Checkout".to_string(),
                format!("start Cache: Checking cache for v1.0.0 @ {short}"),
                "end Cache".to_string(),
            ],
        }
    }
}

#[tokio::test]
async fn a_build_detects_its_version_once_and_reports_in_this_order() {
    let setup = Setup::new();
    let expected = Expected::of(&setup);
    let Expected {
        detected,
        looked_up,
        cloned,
    } = &expected;

    let missed = events_until_it_builds(&setup, FOUND).await;
    assert_eq!(missed, [&detected[..], looked_up, cloned].concat());

    let hit = events_until_it_builds(&setup, FOUND).await;
    let delivered = ["1 delivered".to_string()];
    assert_eq!(hit, [&detected[..], looked_up, &delivered].concat());
}

#[tokio::test]
async fn a_build_whose_version_lookup_fails_looks_in_the_cache_after_the_checkout_only() {
    let setup = Setup::new();
    let expected = Expected::of(&setup);
    let events = events_until_it_builds(&setup, FAILED).await;
    assert_eq!(events, [expected.detected, expected.cloned].concat());
}

#[tokio::test]
async fn a_warm_of_a_cached_build_is_served_before_the_clone_and_delivers_nothing() {
    let setup = Setup::new();
    let expected = Expected::of(&setup);
    let command = setup.cached(FOUND);
    let reporter = ClosureReporter::new(|event: &BuildEvent| setup.keep(event));

    let built = command.execute(setup.request(), &NullReporter, true).await;
    assert!(!built.unwrap().from_cache(), "control: not cached yet");

    let warmed = command.execute(setup.request(), &reporter, true).await;
    let warmed = warmed.unwrap();
    let served = ["1 delivered".to_string()];
    assert_eq!(
        setup.take_events(),
        [&expected.detected[..], &expected.looked_up, &served].concat()
    );
    let [artifact] = &warmed.result.artifacts[..] else {
        panic!("one artifact expected: {:?}", warmed.result);
    };
    assert_eq!(artifact.origin, ArtifactOrigin::Cache);
    assert!(artifact.path.is_file());
    assert!(
        artifact.path.starts_with(setup.fixture.cache.path()),
        "outside the cache: {:?}",
        artifact.path
    );
    let delivered = std::fs::read_dir(setup.out.path()).unwrap().count();
    assert_eq!(delivered, 0, "a warm delivers nothing");
}

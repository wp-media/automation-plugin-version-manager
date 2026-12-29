//! Whole builds with a [`ContainerRequest`] beside builds on the system, over
//! one cache: neither is ever served, reused or waited for in place of the
//! other, and an engine is asked only when there is something to build.
//!
//! The Docker is a fake one whose steps run on this machine
//! ([`working_docker`]), so each test runs in a process of its own. The two
//! kinds of builds leave different files, so that every test sees which one
//! it got. Hermetic: the repository is a `file://` one, GitHub a fake.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_config::Config;
use apvm_container::test_support::FakeEngine;
use apvm_container::{Kind, Php};
use apvm_storage::{
    ArtifactStore, BuildClaim, BuildKey, BuildLocks, BuildMetadata, BuildSource, SourceArtifact,
    VerifyMode,
};
use tempfile::TempDir;

use super::cache_key_tests::in_words;
use super::delivery_tests::RELEASE;
use super::from_repo_tests::{pr_json, repo_json};
use super::{BuildCommand, BuildOutput, BuildRequest, VersionLookup};
use crate::build::container::tests::{LOCK, main_file, working_docker, zip_of};
use crate::build::plugins::{
    BuildArtifact, BuildVariant, Builder, ContainerArtifact, PrivateLibrary, VersionRequirement,
};
use crate::build::progress::{BuildEvent, BuildStep, ClosureReporter};
use crate::build::stand_ins::in_child;
use crate::build::{ArtifactOrigin, BuildContext};
use crate::commands::{ContainerOrigin, ContainerRequest, ForkApproval, LocalSource};
use crate::error::{Error, Result};
use crate::git::GitHubRepo;
use crate::git::testutil::{
    commit_change, file_url, git, git_stdout, make_remote_repo, set_pull_head,
};
use crate::github::fake::client_routes;
use crate::process::test_support::{during, jump, must_end, runtime};
use crate::projects::{Project, ProjectRegistry};

use ArtifactOrigin::{Built, Cache, Downloaded};

const HOUR: Duration = Duration::from_secs(3600);

/// The version of the plugin.
const VERSION: &str = "1.0.0";

/// How the cache names a build of it in a container. Written out: it must stay
/// the same, or every cached one is lost.
pub(super) const IN_CONTAINER: &str = "1.0.0+apvm-container";

// ---- the stage --------------------------------------------------------------

/// Builds the variants `a` and `b`: on the system the file `f`, in a container
/// the committed zip.
#[derive(Default)]
pub(super) struct BothBuilder {
    /// The container's step waits for a file that never comes.
    stalls: bool,
    /// It has no container build.
    system_only: bool,
    /// It cannot be built on this platform.
    container_only: bool,
    /// The private libraries it needs in a container.
    libraries: &'static [PrivateLibrary],
}

impl BothBuilder {
    /// One that builds both ways and needs `libraries` in a container.
    pub(super) fn needing(libraries: &'static [PrivateLibrary]) -> Self {
        Self {
            libraries,
            ..Self::default()
        }
    }
}

/// The variants to build for a request of `variants`.
fn chosen(variants: &[&str]) -> impl Iterator<Item = &'static str> {
    let all = ["a", "b"].into_iter();
    all.filter(move |id| variants.is_empty() || variants.contains(id))
}

/// A step that copies `file` for each of `variants` into `folder`.
fn copying(file: &str, folder: &str, variants: &[&str]) -> Vec<BuildStep> {
    let copy = |id| format!("cp {file} {folder}/{id}.zip");
    let copies: Vec<_> = chosen(variants).map(copy).collect();
    let script = format!("mkdir -p {folder} && {}", copies.join(" && "));
    vec![BuildStep::new("package", script)]
}

impl Builder for BothBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Optional
    }
    fn detect_version(&self, _: &Path) -> Result<Option<String>> {
        Ok(Some(VERSION.to_string()))
    }
    fn version_source_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn main_file(&self) -> Option<&'static str> {
        Some("f")
    }
    fn variants(&self) -> Vec<BuildVariant> {
        let variant = |id| BuildVariant {
            id,
            name: id,
            description: "",
        };
        chosen(&[]).map(variant).collect()
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, variants: &[&str]) -> Vec<BuildStep> {
        copying("f", ".", variants)
    }
    fn artifacts(
        &self,
        _: &BuildContext,
        _: &str,
        variants: &[&str],
    ) -> Result<Vec<BuildArtifact>> {
        let artifact = |id: &str| BuildArtifact {
            variant_id: Some(id.to_string()),
            source_path: format!("{id}.zip"),
            target_name: format!("{id}.zip"),
        };
        Ok(chosen(variants).map(artifact).collect())
    }
    fn matches_release_asset(&self, asset_name: &str) -> bool {
        asset_name.starts_with("plugin")
    }
    fn ensure_platform_supported(&self) -> Result<()> {
        if self.container_only {
            return Err(Error::Build("not on this platform".into()));
        }
        Ok(())
    }
    fn supports_container(&self) -> bool {
        !self.system_only
    }
    fn private_libraries(&self) -> &'static [PrivateLibrary] {
        self.libraries
    }
    fn container_commands(&self, _: &BuildContext, _: &str, variants: &[&str]) -> Vec<BuildStep> {
        if self.stalls {
            // Ends after two minutes, should its test be killed
            let script =
                "touch ../stalls; i=0; while [ $i -lt 6000 ]; do i=$((i + 1)); sleep 0.02; done";
            return vec![BuildStep::new("stall", script)];
        }
        copying("made.zip", "../out", variants)
    }
    fn container_artifacts(
        &self,
        context: &BuildContext,
        _: &str,
        variants: &[&str],
    ) -> Vec<ContainerArtifact> {
        let artifact = |id: &str| ContainerArtifact {
            variant_id: Some(id.to_string()),
            dir: format!("{}/out", context.workspace_dir().display()),
            glob: format!("{id}.zip"),
        };
        chosen(variants).map(artifact).collect()
    }
}

/// The project `test` over a scratch repository, a cache and an engine, as a
/// rule a Docker.
pub(super) struct Stage {
    pub(super) origin: TempDir,
    cache: TempDir,
    store: Arc<ArtifactStore>,
    registry: ProjectRegistry,
    pub(super) docker: FakeEngine,
    /// The Docker's folder.
    pub(super) docker_dir: PathBuf,
    /// Where the last build delivered.
    pub(super) out: TempDir,
    /// What it reported, in words.
    told: Mutex<Vec<String>>,
    /// How the version lookup before a clone goes.
    lookup: VersionLookup,
    /// What GitHub answers before its usual answers: a path and the JSON.
    pub(super) github: Vec<(String, String)>,
    /// Apvm runs in a container.
    pub(super) inside: bool,
    /// Apvm's GitHub token.
    pub(super) token: Option<String>,
}

/// Which variants, by name, from where.
pub(super) type Origins = Vec<(String, ArtifactOrigin)>;

/// `Origins` of `a` and `b`.
pub(super) fn both(from: ArtifactOrigin) -> Origins {
    vec![("a".into(), from), ("b".into(), from)]
}

/// All that is known of a container of a build just made.
pub(super) const DOCKER: Option<ContainerOrigin> = Some(ContainerOrigin {
    php: Some(Php::V8_1),
    engine: Some(Kind::Docker),
});

/// All that the cache tells of one.
const UNKNOWN: Option<ContainerOrigin> = Some(ContainerOrigin {
    php: None,
    engine: None,
});

impl Stage {
    /// An empty cache, a healthy Docker, and a plugin for PHP 8.1 whose version
    /// is known after the checkout only, unless a request pins it.
    pub(super) fn new(docker: (FakeEngine, PathBuf), builder: BothBuilder) -> Self {
        const DATE: &str = "2025-02-01T10:00:00";
        let origin = make_remote_repo();
        let zip = zip_of(&[("p/p.php", &main_file("Version: 1.0.0"))]);
        std::fs::write(origin.path().join("made.zip"), zip).unwrap();
        std::fs::write(origin.path().join("composer.lock"), LOCK).unwrap();
        git(origin.path(), &["add", "made.zip", "composer.lock"], DATE);
        commit_change(origin.path(), &main_file("Requires PHP: 8.1"), DATE);
        set_pull_head(origin.path(), 7, "of a fork");
        for tag in ["v3.0.0", "v4.0.0"] {
            git(origin.path(), &["tag", tag], DATE);
        }
        let cache = TempDir::new().unwrap();
        let mut registry = ProjectRegistry::new();
        registry.register(Project {
            name: "test".to_string(),
            repo_url: file_url(&origin),
            owner: "test".to_string(),
            repo: "repo".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: true,
            builder: Box::new(builder),
        });
        Self {
            store: Arc::new(ArtifactStore::open(cache.path()).unwrap()),
            origin,
            cache,
            registry,
            docker: docker.0,
            docker_dir: docker.1,
            out: TempDir::new().unwrap(),
            told: Mutex::default(),
            lookup: VersionLookup::Ends(None),
            github: Vec::new(),
            inside: false,
            token: None,
        }
    }

    /// Run `request`, a warm with `is_warm`, into an empty directory.
    pub(super) async fn run(
        &mut self,
        request: BuildRequest,
        is_warm: bool,
    ) -> Result<BuildOutput> {
        self.out = TempDir::new().unwrap();
        self.told.lock().unwrap().clear();
        self.go(request, is_warm).await
    }

    /// The same, over what is there of an earlier one.
    async fn go(&self, mut request: BuildRequest, is_warm: bool) -> Result<BuildOutput> {
        request.output_dir = self.out.path().to_path_buf();
        let head = git_stdout(self.origin.path(), &["rev-parse", "refs/pull/7/head"]);
        let fork = pr_json("test/repo", "jay/fork", &head);
        let plugin = repo_json("jay/plugin", false, "main");
        // The first that fits is the answer
        let mut routes: Vec<_> = self
            .github
            .iter()
            .map(|(path, answer)| (path.as_str(), 200, answer.as_str()))
            .collect();
        routes.extend([
            ("/repos/test/repo/releases/tags/v1.0.0", 200, RELEASE),
            ("/repos/test/repo/releases/tags/v4.0.0", 403, "{}"),
            ("/repos/test/repo/pulls/7", 200, &fork),
            ("/repos/jay/plugin", 200, &plugin),
        ]);
        let github = client_routes(&routes);
        let mut config = Config::new(self.cache.path().to_path_buf());
        config.github_token = self.token.clone();
        let store = Some(Arc::clone(&self.store));
        let mut command = BuildCommand::new(&github, &self.registry, &config, store)
            .with_target_url(file_url(&self.origin))
            .with_version_lookup(self.lookup)
            .with_asset_download(|asset| {
                let name = asset.name.clone();
                Box::pin(async { Ok((name, b"asset".to_vec())) })
            });
        if self.inside {
            command = command.inside_a_container();
        }
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            self.told.lock().unwrap().extend(in_words(event));
        });
        command.execute(request, &reporter, is_warm).await
    }

    /// Run `request`, which must succeed and deliver files of its own kind.
    pub(super) async fn build(&mut self, request: BuildRequest) -> BuildOutput {
        let in_container = request.container.is_some();
        let output = self.run(request, false).await.unwrap();
        for artifact in &output.result.artifacts {
            assert!(artifact.path.starts_with(self.out.path()), "{artifact:?}");
            assert_kind(&artifact.path, in_container);
        }
        output
    }

    /// How often it was asked whether the Docker can be used.
    fn asked(&self) -> usize {
        let is_question = |call: &Vec<String>| call.contains(&"label=dev.apvm.none".to_string());
        self.docker
            .calls()
            .iter()
            .filter(|c| is_question(c))
            .count()
    }

    /// What was reported and contains `text`.
    pub(super) fn told(&self, text: &str) -> Vec<String> {
        let told = self.told.lock().unwrap();
        let found = told.iter().filter(|event| event.contains(text));
        found.cloned().collect()
    }

    /// The versions of the cached builds, sorted.
    pub(super) fn cached(&self) -> Vec<String> {
        let builds = self.store.list_builds(None, None).unwrap();
        let mut versions: Vec<_> = builds.into_iter().map(|build| build.version).collect();
        versions.sort();
        versions
    }

    /// The commit `main` is at.
    pub(super) fn commit(&self) -> String {
        git_stdout(self.origin.path(), &["rev-parse", "main"])
    }

    /// Be another build of all variants, which the cache names `version`.
    fn hold(&self, version: &str) -> BuildLocks {
        let commit = self.commit();
        let key = BuildKey::new("test", version, &commit).unwrap();
        let variants = ["a", "b"].map(|id| Some(id.to_string()));
        match self.store.claim_build(&key, &variants).unwrap() {
            BuildClaim::Mine(locks) => locks,
            other => panic!("not free: {other:?}"),
        }
    }
}

/// Check that the file at `path` was built in a container, or that it was not.
fn assert_kind(path: &Path, in_container: bool) {
    let is_zip = std::fs::read(path).unwrap().starts_with(b"PK");
    assert_eq!(
        is_zip,
        in_container,
        "{} is of the other kind",
        path.display()
    );
}

/// `main`, built on the system.
pub(super) fn on_system() -> BuildRequest {
    BuildRequest::new("test", "branch:main", "")
}

/// `main`, built in a container of Docker.
pub(super) fn in_container() -> BuildRequest {
    on_system().container(Some(ContainerRequest::new().engine(Some(Kind::Docker))))
}

/// The same request for another reference.
pub(super) fn at(git_ref: &str, request: BuildRequest) -> BuildRequest {
    BuildRequest {
        git_ref: git_ref.to_string(),
        ..request
    }
}

/// The same request with its version known before the clone.
pub(super) fn pinned(request: BuildRequest) -> BuildRequest {
    request.version(Some(VERSION.to_string()))
}

/// The same request for some variants only.
fn only(request: BuildRequest, variants: &[&str]) -> BuildRequest {
    request.variants(variants.iter().map(|id| id.to_string()).collect())
}

/// Where the artifacts of `output` came from.
pub(super) fn origins(output: &BuildOutput) -> Origins {
    let artifacts = output.result.artifacts.iter();
    let mut origins: Vec<_> = artifacts
        .map(|artifact| (artifact.variant_id.clone().unwrap(), artifact.origin))
        .collect();
    origins.sort_by(|one, other| one.0.cmp(&other.0));
    origins
}

/// Run the test `name` with a [`Stage`] for `builder`, in a process of its own;
/// a hanging one fails.
fn test_with(
    name: &str,
    builder: BothBuilder,
    check: impl AsyncFnOnce(&mut Stage) + Send + 'static,
) {
    in_child(module_path!(), name, |tools| {
        must_end(move || {
            let runtime = runtime();
            let mut stage = Stage::new(working_docker(&tools), builder);
            runtime.block_on(async { check(&mut stage).await });
            drop(runtime);
        });
    });
}

/// [`test_with`] a builder that builds both ways.
fn test(name: &str, check: impl AsyncFnOnce(&mut Stage) + Send + 'static) {
    test_with(name, BothBuilder::default(), check);
}

// ---- side by side -----------------------------------------------------------

/// Build `main` both ways, a container first with `container_first`, then
/// again. `prepare` completes each request; with `before_clone` the cache is to
/// answer before the clone.
async fn assert_side_by_side(
    stage: &mut Stage,
    prepare: fn(BuildRequest) -> BuildRequest,
    before_clone: bool,
    container_first: bool,
) {
    for in_a_container in [container_first, !container_first] {
        let (request, container) = match in_a_container {
            true => (in_container(), DOCKER),
            false => (on_system(), None),
        };
        let built = stage.build(prepare(request)).await;
        assert_eq!(origins(&built), both(Built));
        assert_eq!(built.container, container);
        assert_eq!(built.result.version, VERSION);
    }
    assert_eq!(stage.asked(), 1, "once, for the container");
    assert_eq!(stage.cached(), [VERSION, IN_CONTAINER]);

    let calls = stage.docker.calls().len();
    for (request, container) in [(in_container(), UNKNOWN), (on_system(), None)] {
        let served = stage.build(prepare(request)).await;
        assert_eq!(origins(&served), both(Cache));
        assert_eq!(served.container, container);
        assert_eq!(served.result.version, VERSION);
        assert_eq!(stage.told("start Clone").is_empty(), before_clone);
    }
    assert_eq!(stage.docker.calls().len(), calls, "a hit asks no engine");
}

#[test]
fn both_kinds_are_cached_side_by_side_and_each_is_found_before_the_clone() {
    let name = "both_kinds_are_cached_side_by_side_and_each_is_found_before_the_clone";
    test(name, async |stage: &mut Stage| {
        assert_side_by_side(stage, pinned, true, true).await;
    });
}

#[test]
fn both_kinds_are_cached_side_by_side_and_each_is_found_after_the_checkout() {
    let name = "both_kinds_are_cached_side_by_side_and_each_is_found_after_the_checkout";
    test(name, async |stage: &mut Stage| {
        assert_side_by_side(stage, |request| request, false, false).await;
    });
}

#[test]
fn an_entry_of_an_older_apvm_serves_the_system_only() {
    let name = "an_entry_of_an_older_apvm_serves_the_system_only";
    test(name, async |stage: &mut Stage| {
        // What 3.9.0 stored: the plain version, whatever made it
        let commit = stage.commit();
        let files = TempDir::new().unwrap();
        let artifact = |id: &str| {
            let path = files.path().join(id);
            std::fs::write(&path, format!("old {id}")).unwrap();
            SourceArtifact {
                variant_id: Some(id.to_string()),
                path,
                target_name: format!("{id}.zip"),
            }
        };
        let source = BuildSource::Branch("main".to_string());
        let metadata = BuildMetadata::new("test", VERSION, source, &commit, None);
        let stored = stage.store.store(&metadata, &["a", "b"].map(artifact));
        let old = stored.unwrap().build;

        let served = stage.build(on_system()).await;
        assert_eq!(origins(&served), both(Cache));
        let content = std::fs::read(stage.out.path().join("a.zip")).unwrap();
        assert_eq!(content, b"old a");

        let built = stage.build(in_container()).await;
        assert_eq!(origins(&built), both(Built));

        // The old one is as it was, and new ones are where it put its own
        let builds = stage.store.list_builds(None, None).unwrap();
        let find = |version| builds.iter().find(|build| build.version == version);
        let folder = |version: &str| {
            let commits = stage.store.base_dir().join("test/commits");
            commits.join(version).join(&commit[..7]).join("a.zip")
        };
        let after = find(VERSION).unwrap();
        assert_eq!((after.id, &after.commit), (old.id, &commit));
        assert_eq!(after.artifacts[0].path, folder(VERSION));
        let new = find(IN_CONTAINER).unwrap();
        assert_eq!(new.commit, commit);
        assert_eq!(new.artifacts[0].path, folder(IN_CONTAINER));
        assert_eq!(builds.len(), 2);
    });
}

#[test]
fn only_variants_of_the_same_kind_are_reused() {
    let name = "only_variants_of_the_same_kind_are_reused";
    test(name, async |stage: &mut Stage| {
        stage.build(only(on_system(), &["b"])).await;
        stage.build(only(in_container(), &["a"])).await;

        let mixed = stage.build(in_container()).await;
        let expected = [("a".to_string(), Cache), ("b".to_string(), Built)];
        assert_eq!(origins(&mixed), expected);
        assert_eq!(mixed.container, DOCKER, "of the one that was built");
        assert_eq!(stage.asked(), 2);

        let mixed = stage.build(on_system()).await;
        let expected = [("a".to_string(), Built), ("b".to_string(), Cache)];
        assert_eq!(origins(&mixed), expected);
        assert_eq!(mixed.container, None);
        assert_eq!(stage.asked(), 2);
    });
}

#[test]
fn without_reading_the_cache_a_build_still_writes_under_its_own_kind() {
    let name = "without_reading_the_cache_a_build_still_writes_under_its_own_kind";
    test(name, async |stage: &mut Stage| {
        for round in 1..=2 {
            let built = stage.build(in_container().no_cache(true)).await;
            assert_eq!(origins(&built), both(Built));
            assert_eq!(stage.asked(), round);
            assert_eq!(stage.cached(), [IN_CONTAINER]);
        }
        assert_eq!(origins(&stage.build(in_container()).await), both(Cache));
        assert_eq!(origins(&stage.build(on_system()).await), both(Built));
    });
}

#[test]
fn a_warm_prepares_builds_of_its_own_kind_only() {
    let name = "a_warm_prepares_builds_of_its_own_kind_only";
    test(name, async |stage: &mut Stage| {
        for (origin, container, asked) in [(Built, DOCKER, 1), (Cache, UNKNOWN, 1)] {
            let warmed = stage.run(pinned(in_container()), true).await.unwrap();
            assert_eq!(origins(&warmed), both(origin));
            assert_eq!(warmed.container, container);
            assert_eq!(stage.asked(), asked);
            for artifact in &warmed.result.artifacts {
                assert!(artifact.path.starts_with(stage.store.base_dir()));
                assert_kind(&artifact.path, true);
            }
            assert_eq!(std::fs::read_dir(stage.out.path()).unwrap().count(), 0);
        }
        stage.docker.forbid();
        let served = stage.build(pinned(in_container())).await;
        assert_eq!(origins(&served), both(Cache));
        let built = stage.build(pinned(on_system())).await;
        assert_eq!(origins(&built), both(Built));
    });
}

#[test]
fn the_assets_of_a_release_are_the_same_for_both_and_need_no_engine() {
    let name = "the_assets_of_a_release_are_the_same_for_both_and_need_no_engine";
    test(name, async |stage: &mut Stage| {
        stage.docker.forbid();
        assert_downloads(stage).await;
    });
}

/// Check that release 1.0.0 is downloaded, by each of its names, whatever was
/// asked for: into the one entry it has in the cache, without an engine.
pub(super) async fn assert_downloads(stage: &mut Stage) {
    for (git_ref, request, is_warm, origin) in [
        ("release:v1.0.0", in_container(), true, Downloaded),
        ("release:v1.0.0", in_container(), false, Cache),
        ("1.0.0", in_container(), false, Cache),
        ("v1.0.0", in_container(), true, Cache),
        ("release:v1.0.0", on_system(), false, Cache),
        ("1.0.0", in_container().no_cache(true), false, Downloaded),
    ] {
        let output = stage.run(at(git_ref, request), is_warm).await.unwrap();
        assert_eq!(output.result.artifacts[0].origin, origin, "{git_ref}");
        assert_eq!(output.container, None, "{git_ref}: nobody built it here");
    }
    assert_eq!(stage.store.list_releases("test").unwrap().len(), 1);
    assert_eq!(stage.cached(), [""; 0]);
    assert!(stage.docker.calls().is_empty());
}

#[test]
fn a_release_is_downloaded_inside_a_container_too() {
    let name = "a_release_is_downloaded_inside_a_container_too";
    test(name, async |stage: &mut Stage| {
        stage.inside = true;
        assert_downloads(stage).await;
    });
}

#[test]
fn a_release_of_a_plugin_without_a_container_build_is_downloaded() {
    let name = "a_release_of_a_plugin_without_a_container_build_is_downloaded";
    let builder = BothBuilder {
        system_only: true,
        ..BothBuilder::default()
    };
    test_with(name, builder, async |stage: &mut Stage| {
        assert_downloads(stage).await;
    });
}

#[test]
fn a_version_without_a_release_is_a_build_like_any_other() {
    let name = "a_version_without_a_release_is_a_build_like_any_other";
    test(name, async |stage: &mut Stage| {
        // GitHub knows no such release, or does not tell
        for version in ["v3.0.0", "v4.0.0"] {
            stage.store.clear_all().unwrap();
            let built = stage.build(at(version, in_container())).await;
            assert_eq!(origins(&built), both(Built), "{version}");
            assert_eq!(built.container, DOCKER, "{version}");
        }
        stage.inside = true;
        for version in ["v3.0.0", "v4.0.0"] {
            let refused = stage.run(at(version, in_container()), false).await;
            assert_eq!(reason(refused), "insideContainer", "{version}");
            let looked = format!("start Preflight: Checking for release matching '{version}'");
            assert_eq!(stage.told(""), [&looked, "end Preflight"], "nothing else");
        }
        // Never a download
        assert_refused(stage, at("tag:v1.0.0", in_container()), "insideContainer").await;
    });
}

#[test]
fn a_local_repository_builds_in_a_container_and_is_never_cached() {
    let name = "a_local_repository_builds_in_a_container_and_is_never_cached";
    test(name, async |stage: &mut Stage| {
        let source = LocalSource::new(stage.origin.path());
        assert_never_cached(stage, at("HEAD", in_container()).local(Some(source))).await;
    });
}

/// Check that `request`, for code of others, needs an approval before an engine
/// is asked, and is then built in a container each time.
async fn assert_never_cached(stage: &mut Stage, request: BuildRequest) {
    let refused = stage.run(request.clone(), false).await.unwrap_err();
    assert_eq!(crate::deploy::error_code(&refused), "not_approved");
    assert!(stage.docker.calls().is_empty());
    let request = request.fork_approval(ForkApproval::Any);
    for asked in 1..=2 {
        let built = stage.build(request.clone()).await;
        assert_eq!(origins(&built), both(Built));
        assert_eq!(built.container, DOCKER);
        assert_eq!(stage.asked(), asked);
    }
    assert_eq!(stage.cached(), [""; 0]);
}

#[test]
fn changes_that_are_not_committed_get_into_the_container() {
    let name = "changes_that_are_not_committed_get_into_the_container";
    test(name, async |stage: &mut Stage| {
        let changed = zip_of(&[("p/p.php", &main_file("Version: 1.0.0-changed"))]);
        std::fs::write(stage.origin.path().join("made.zip"), &changed).unwrap();
        let source = LocalSource::new(stage.origin.path());
        for uncommitted in [false, true] {
            let source = source.clone().uncommitted(uncommitted);
            let request = at("HEAD", in_container()).local(Some(source));
            let request = request.fork_approval(ForkApproval::Any);
            stage.build(request).await;
            let zip = std::fs::read(stage.out.path().join("a.zip")).unwrap();
            assert_eq!(zip == changed, uncommitted);
        }
        assert_eq!(stage.cached(), [""; 0]);
    });
}

#[test]
fn a_fork_pr_builds_in_a_container_and_is_never_cached() {
    let name = "a_fork_pr_builds_in_a_container_and_is_never_cached";
    test(name, async |stage: &mut Stage| {
        assert_never_cached(stage, at("pr:7", in_container())).await;
    });
}

#[test]
fn another_repository_builds_in_a_container_and_is_never_cached() {
    let name = "another_repository_builds_in_a_container_and_is_never_cached";
    test(name, async |stage: &mut Stage| {
        let repo = GitHubRepo::parse("jay/plugin").unwrap();
        assert_never_cached(stage, in_container().from_repo(Some(repo))).await;
    });
}

// ---- the cache's upkeep -----------------------------------------------------

#[test]
fn a_repaired_cache_still_keeps_the_kinds_apart() {
    let name = "a_repaired_cache_still_keeps_the_kinds_apart";
    test(name, async |stage: &mut Stage| {
        stage.build(on_system()).await;
        stage.build(in_container()).await;
        let issues = stage.store.verify(VerifyMode::Checksum).unwrap();
        assert!(issues.is_empty(), "{issues:?}");

        // Without a database only the folders tell what is there
        let db = std::fs::read_dir(stage.cache.path()).unwrap();
        for file in db.map(|file| file.unwrap().path()) {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("apvm.db") {
                std::fs::remove_file(file).unwrap();
            }
        }
        let (repaired, _) = ArtifactStore::repair(stage.cache.path()).unwrap();
        stage.store = Arc::new(repaired);
        assert_eq!(stage.cached(), [VERSION, IN_CONTAINER]);

        // Each checks what it gets
        for request in [in_container(), on_system(), in_container(), on_system()] {
            stage.build(request).await;
        }
        assert_eq!(stage.cached(), [VERSION, IN_CONTAINER]);
    });
}

// ---- locks ------------------------------------------------------------------

#[test]
fn a_build_waits_for_one_of_its_own_kind_only_and_names_the_plain_version() {
    let name = "a_build_waits_for_one_of_its_own_kind_only_and_names_the_plain_version";
    test(name, async |stage: &mut Stage| {
        for (request, own, other) in [
            (in_container(), IN_CONTAINER, VERSION),
            (on_system(), VERSION, IN_CONTAINER),
        ] {
            let others = stage.hold(other);
            let built = stage.build(pinned(request.clone())).await;
            assert_eq!(origins(&built), both(Built));
            assert_eq!(stage.told("WaitForBuild"), [""; 0], "{own}: it waited");
            drop(others);
            stage.store.clear_all().unwrap();

            let same = stage.hold(own);
            stage.out = TempDir::new().unwrap();
            let lets_go = async {
                while stage.told("start WaitForBuild").is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                drop(same);
            };
            let build = stage.go(pinned(request), false);
            assert_eq!(origins(&during(build, lets_go).await.unwrap()), both(Built));
            let short = &stage.commit()[..7];
            assert_eq!(
                stage.told("WaitForBuild"),
                [
                    format!(
                        "start WaitForBuild: Waiting for another build of test v1.0.0 @ {short}"
                    ),
                    "end WaitForBuild".to_string()
                ]
            );
            stage.store.clear_all().unwrap();
        }
    });
}

// ---- versions ---------------------------------------------------------------

#[test]
fn no_version_a_user_or_a_plugin_names_reaches_an_entry_of_a_container() {
    let name = "no_version_a_user_or_a_plugin_names_reaches_an_entry_of_a_container";
    test(name, async |stage: &mut Stage| {
        stage.build(in_container()).await;
        let calls = stage.docker.calls().len();

        // Upper case is the same folder on macOS and Windows
        for typed in [IN_CONTAINER, "1.0.0+APVM-Container", "2+apvm-x", "+apvm-"] {
            for request in [on_system(), in_container()] {
                let request = request.version(Some(typed.to_string()));
                let error = stage.run(request, false).await.unwrap_err();
                assert_eq!(
                    error.to_string(),
                    format!(
                        "Build error: Version '{typed}' for project 'test' is reserved: \
                         '+apvm-' marks what apvm itself keeps in its cache. Use another version."
                    )
                );
                assert_eq!(stage.told(""), [""; 0], "refused before any work");
            }
        }
        assert_eq!(stage.docker.calls().len(), calls);

        // GitHub's file says so, before the clone
        stage.lookup = VersionLookup::Ends(Some(IN_CONTAINER));
        let built = stage.build(on_system()).await;
        assert_eq!(origins(&built), both(Built));
        assert_eq!(stage.told("Checking cache for commit"), [""; 0]);
        assert_eq!(stage.cached(), [VERSION, IN_CONTAINER]);
    });
}

/// Build a version of `length` characters twice in a container, and check
/// whether the second comes from the cache.
async fn assert_cached(stage: &mut Stage, length: usize, is_cached: bool) {
    let version = "1".repeat(length);
    for origin in [Built, if is_cached { Cache } else { Built }] {
        let request = in_container().version(Some(version.clone()));
        let output = stage.build(request).await;
        assert_eq!(output.result.version, version);
        assert_eq!(origins(&output), both(origin));
        let warned = stage.told("warning: ");
        assert_eq!(warned.is_empty(), is_cached, "{warned:?}");
    }
    assert_eq!(stage.cached().len(), usize::from(is_cached));
}

#[test]
fn a_version_with_just_room_for_the_mark_is_cached() {
    let name = "a_version_with_just_room_for_the_mark_is_cached";
    test(name, async |stage: &mut Stage| {
        assert_cached(stage, 49, true).await;
    });
}

#[test]
fn a_version_with_no_room_for_the_mark_is_built_but_not_cached() {
    let name = "a_version_with_no_room_for_the_mark_is_built_but_not_cached";
    test(name, async |stage: &mut Stage| {
        assert_cached(stage, 50, false).await;
        // On the system it is, as always
        let request = on_system().version(Some("1".repeat(50)));
        stage.build(request.clone()).await;
        assert_eq!(stage.told("warning: "), [""; 0]);
        assert_eq!(origins(&stage.build(request).await), both(Cache));
    });
}

// ---- what is not possible ---------------------------------------------------

/// Why a build in a container was refused.
pub(super) fn reason(refused: Result<BuildOutput>) -> &'static str {
    match refused {
        Err(Error::Container { error, .. }) => error.reason(),
        other => panic!("not about the container: {other:?}"),
    }
}

/// Check that `request` is refused for `reason` before any work, though the
/// cache has all of it, and that no engine is asked.
async fn assert_refused(stage: &mut Stage, request: BuildRequest, reason: &str) {
    let calls = stage.docker.calls().len();
    let refused = stage.run(request, false).await;
    assert_eq!(self::reason(refused), reason);
    assert_eq!(stage.told(""), [""; 0]);
    assert_eq!(stage.docker.calls().len(), calls);
}

#[test]
fn inside_a_container_only_a_build_in_another_one_is_refused() {
    let name = "inside_a_container_only_a_build_in_another_one_is_refused";
    test(name, async |stage: &mut Stage| {
        stage.build(in_container()).await;
        stage.inside = true;
        assert_refused(stage, in_container(), "insideContainer").await;
        assert_eq!(origins(&stage.build(on_system()).await), both(Built));
    });
}

#[test]
fn a_plugin_without_a_container_build_is_refused_before_any_work() {
    let name = "a_plugin_without_a_container_build_is_refused_before_any_work";
    let builder = BothBuilder {
        system_only: true,
        ..BothBuilder::default()
    };
    test_with(name, builder, async |stage: &mut Stage| {
        assert_refused(stage, in_container(), "notSupported").await;
        assert_eq!(origins(&stage.build(on_system()).await), both(Built));
    });
}

#[test]
fn a_container_needs_nothing_of_the_platform() {
    let name = "a_container_needs_nothing_of_the_platform";
    let builder = BothBuilder {
        container_only: true,
        ..BothBuilder::default()
    };
    test_with(name, builder, async |stage: &mut Stage| {
        let refused = stage.run(on_system(), false).await.unwrap_err();
        assert_eq!(refused.to_string(), "Build error: not on this platform");
        assert_eq!(origins(&stage.build(in_container()).await), both(Built));
    });
}

#[test]
fn without_a_usable_engine_nothing_is_built_on_the_system_instead() {
    let name = "without_a_usable_engine_nothing_is_built_on_the_system_instead";
    test(name, async |stage: &mut Stage| {
        stage.docker.forbid();
        let refused = stage.run(in_container(), false).await;
        assert_eq!(reason(refused), "notRunning");
        assert_eq!(std::fs::read_dir(stage.out.path()).unwrap().count(), 0);
        assert_eq!(stage.cached(), [""; 0]);
    });
}

/// What a relay between Docker's program and the engine does: the command goes
/// on, and the program ends with 0. Here all of it was even done, which nobody
/// can know.
#[test]
fn nothing_of_a_build_that_was_cut_off_is_delivered_or_cached() {
    let name = "nothing_of_a_build_that_was_cut_off_is_delivered_or_cached";
    test(name, async |stage: &mut Stage| {
        let answer = stage.docker_dir.join("answers/exec");
        let whole = std::fs::read_to_string(&answer).unwrap();
        for (call, step) in [
            ("cp made.zip", "package"),
            (" sh find ", "looking for the zip"),
            (" sh cat ", "copying the zip out"),
        ] {
            let cut = format!("case \"$*\" in *'{call}'*) (\n{whole}\n) || :; exit 0 ;; esac");
            std::fs::write(&answer, format!("{cut}\n{whole}")).unwrap();
            let error = stage.run(in_container(), false).await.unwrap_err();
            let text = format!("'{step}' was cut off: the connection to the engine ended");
            assert!(error.to_string().starts_with(&text), "{error}");
            assert_eq!(reason(Err(error)), "cutOff");
            assert_eq!(std::fs::read_dir(stage.out.path()).unwrap().count(), 0);
            assert_eq!(stage.cached(), [""; 0]);
        }
        std::fs::write(&answer, whole).unwrap();
        assert_eq!(origins(&stage.build(in_container()).await), both(Built));
    });
}

#[test]
fn the_limit_of_a_build_ends_one_in_a_container_and_nothing_is_cached() {
    let name = "the_limit_of_a_build_ends_one_in_a_container_and_nothing_is_cached";
    let builder = BothBuilder {
        stalls: true,
        ..BothBuilder::default()
    };
    test_with(name, builder, async |stage: &mut Stage| {
        let request = pinned(in_container()).limits(crate::BuildLimits {
            build: Some(HOUR),
            step: None,
        });
        let time_passes = async {
            while !stage.docker_dir.join("work/stalls").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            jump(HOUR);
        };
        let ended = during(stage.go(request, false), time_passes).await;
        let error = ended.unwrap_err();
        let Error::BuildTimedOut { limit, step } = &error else {
            panic!("not the limit: {error:?}");
        };
        assert_eq!((*limit, step), (HOUR, &None));
        assert_eq!(stage.cached(), [""; 0]);
        // Whoever builds it next need not wait
        drop(stage.hold(IN_CONTAINER));
    });
}

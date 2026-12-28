//! Delivery is the last thing [`BuildCommand::produce`] does: nothing is
//! awaited after it. The build limit is applied around `produce`, so an
//! `await` added there would let a delivered build be reported as timed out.
//! Checked for every way to deliver but a real asset download (its URL is
//! GitHub's own). Hermetic: the repository is a `file://` one, GitHub a fake.

use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};

use apvm_config::Config;
use apvm_storage::{ArtifactStore, ReleaseMetadata, SourceArtifact};
use tempfile::TempDir;

use super::{AssetDownloading, BuildCommand, BuildOutput, BuildRequest};
use crate::build::fs::testutil::mode_of;
use crate::build::plugins::{BuildArtifact, Builder, VersionRequirement};
use crate::build::progress::{BuildEvent, BuildStep, ClosureReporter, NullReporter};
use crate::build::{ArtifactOrigin, BuildContext};
use crate::commands::{ForkApproval, LocalSource};
use crate::error::{Error, Result};
use crate::git::testutil::{file_url, make_remote_repo};
use crate::github::ReleaseAsset;
use crate::license::{License, LicenseFile};
use crate::projects::{Project, ProjectRegistry};

pub(super) use crate::github::fake::RELEASE;

/// Packages the checked-out `f` file. Its version is only known after a
/// checkout (always `1.0.0`), unless the caller pins one.
#[derive(Default)]
pub(super) struct SourceBuilder {
    /// The files its version could be looked up in before a clone.
    pub(super) version_files: Vec<&'static str>,
    /// Shell code run first by its setup step (`None`: it has no such step).
    pub(super) setup: Option<String>,
    /// Shell code run first by its build step.
    pub(super) before_package: String,
    /// The plugin zip its build step copies, in place of packaging `f`.
    pub(super) plugin_zip: Option<PathBuf>,
    /// Whether it takes a license, as WP Rocket does.
    pub(super) license_file: bool,
    /// The file with the plugin's headers.
    pub(super) main_file: Option<&'static str>,
    /// The slug its plugin installs to, for installs.
    pub(super) slug: Option<&'static str>,
}

impl Builder for SourceBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Optional
    }
    fn detect_version(&self, _: &Path) -> Result<Option<String>> {
        Ok(Some("1.0.0".to_string()))
    }
    fn version_source_files(&self) -> Vec<&'static str> {
        self.version_files.clone()
    }
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn main_file(&self) -> Option<&'static str> {
        self.main_file
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        let setup = self.setup.as_ref();
        setup
            .map(|script| BuildStep::new("set up", script.as_str()))
            .into_iter()
            .collect()
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        let packaged = self.plugin_zip.as_deref().unwrap_or(Path::new("f"));
        let script = format!(
            "{}\ncp '{}' plugin.zip",
            self.before_package,
            packaged.display()
        );
        vec![BuildStep::new("package", script)]
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(vec![BuildArtifact {
            variant_id: None,
            source_path: "plugin.zip".to_string(),
            target_name: "plugin.zip".to_string(),
        }])
    }
    fn plugin_slug(&self, _: Option<&str>) -> Option<&'static str> {
        self.slug
    }
    fn matches_release_asset(&self, asset_name: &str) -> bool {
        asset_name.starts_with("plugin")
    }
    fn license_file(&self, license: &License) -> Option<LicenseFile> {
        self.license_file.then(|| LicenseFile {
            name: "licence-data.php",
            content: format!("<?php // {} {}", license.email(), license.expose_key()),
        })
    }
}

/// The `test` project over a scratch repository, and an open cache.
pub(super) struct Fixture {
    pub(super) origin: TempDir,
    pub(super) cache: TempDir,
    pub(super) store: Arc<ArtifactStore>,
    pub(super) registry: ProjectRegistry,
}

impl Fixture {
    /// The repository and an empty cache.
    pub(super) fn new() -> Self {
        Self::cloning(None, vec![])
    }

    /// The same, the project cloned from `url` instead (`None`: from the
    /// repository) and its version looked up in `version_files` first.
    pub(super) fn cloning(url: Option<String>, version_files: Vec<&'static str>) -> Self {
        let builder = SourceBuilder {
            version_files,
            ..SourceBuilder::default()
        };
        Self::building(url, builder)
    }

    /// The same, built by `builder`.
    pub(super) fn building(url: Option<String>, builder: SourceBuilder) -> Self {
        let origin = make_remote_repo();
        let cache = TempDir::new().unwrap();
        let mut registry = ProjectRegistry::new();
        registry.register(Project {
            name: "test".to_string(),
            repo_url: url.unwrap_or_else(|| file_url(&origin)),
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
        }
    }

    /// Build `git_ref` (`refine`: the request's other options) into an empty
    /// directory and write it to the cache. Fails if [`BuildCommand::produce`]
    /// waits for anything once a file is delivered.
    ///
    /// # Returns
    ///
    /// Where the delivered file came from.
    async fn deliver(
        &self,
        git_ref: &str,
        refine: impl FnOnce(BuildRequest) -> BuildRequest,
    ) -> ArtifactOrigin {
        let out = TempDir::new().unwrap();
        let route = "/repos/test/repo/releases/tags/v1.0.0";
        let github = crate::github::fake::client_routes(&[(route, 200, RELEASE)]);
        let config = Config::new(self.cache.path().to_path_buf());
        let store = Some(Arc::clone(&self.store));
        let command = BuildCommand::new(&github, &self.registry, &config, store);
        let request = refine(BuildRequest::new("test", git_ref, out.path()));

        let work = command.produce(request, &NullReporter, false);
        let produced = never_waits_after_delivery(out.path(), work).await.unwrap();
        let output: BuildOutput = produced.finish(&NullReporter).await;

        let [artifact] = &output.result.artifacts[..] else {
            panic!("one artifact expected: {:?}", output.result);
        };
        assert_eq!(artifact.path, out.path().join("plugin.zip"));
        assert!(artifact.path.is_file(), "delivered");
        artifact.origin
    }

    /// Put release `v1.0.0` ([`RELEASE`]) in the cache.
    pub(super) fn cache_release(&self) {
        let asset = self.origin.path().join("plugin.zip");
        std::fs::write(&asset, "asset").unwrap();
        let source = SourceArtifact {
            variant_id: None,
            path: asset,
            target_name: "plugin.zip".to_string(),
        };
        let metadata = ReleaseMetadata::new("test", "v1.0.0");
        self.store.store_release(&metadata, &[source]).unwrap();
    }
}

/// Run `work`, checking at each of its pauses that `out` is still empty.
pub(super) async fn never_waits_after_delivery<T>(out: &Path, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    std::future::poll_fn(|context| {
        let polled = work.as_mut().poll(context);
        if polled.is_pending() {
            let delivered = std::fs::read_dir(out).unwrap().count();
            assert_eq!(delivered, 0, "something is awaited after delivery");
        }
        polled
    })
    .await
}

#[tokio::test]
async fn a_build_ends_with_its_delivery_fresh_or_reused() {
    let fixture = Fixture::new();
    let unpinned = |request: BuildRequest| request;
    let pinned = |request: BuildRequest| request.version(Some("1.0.0".to_string()));

    let built = fixture.deliver("branch:main", unpinned).await;
    assert_eq!(built, ArtifactOrigin::Built);
    // Its version is only known after the checkout: reused there.
    let reused = fixture.deliver("branch:main", unpinned).await;
    assert_eq!(reused, ArtifactOrigin::Cache);
    // With the version known up front: served before cloning.
    let served = fixture.deliver("branch:main", pinned).await;
    assert_eq!(served, ArtifactOrigin::Cache);
}

#[tokio::test]
async fn a_build_that_holds_build_locks_ends_with_its_delivery() {
    let fixture = Fixture::new();
    // Its version is known before the clone, so it takes its turn.
    let pinned = |request: BuildRequest| request.version(Some("1.0.0".to_string()));
    let built = fixture.deliver("branch:main", pinned).await;
    assert_eq!(built, ArtifactOrigin::Built);
    assert!(fixture.cache.path().join(".apvm-locks").is_dir(), "control");
}

#[tokio::test]
async fn a_local_build_ends_with_its_delivery() {
    let fixture = Fixture::new();
    let source = LocalSource::new(fixture.origin.path());
    let local =
        |request: BuildRequest| request.local(Some(source)).fork_approval(ForkApproval::Any);
    assert_eq!(fixture.deliver("HEAD", local).await, ArtifactOrigin::Built);
}

#[tokio::test]
async fn a_cached_release_ends_with_its_delivery() {
    let fixture = Fixture::new();
    fixture.cache_release();

    let origin = fixture.deliver("release:v1.0.0", |request| request).await;

    assert_eq!(origin, ArtifactOrigin::Cache);
}

/// Stands for the download of `asset`.
fn download(asset: &ReleaseAsset) -> AssetDownloading {
    let name = asset.name.clone();
    Box::pin(async { Ok((name, b"asset".to_vec())) })
}

/// What [`download_of_a_warm`] downloads: nothing else has it.
const WARMED: &[u8] = b"warm!";

/// Stands for the download of `asset` in the test of a warm's folder.
fn download_of_a_warm(asset: &ReleaseAsset) -> AssetDownloading {
    let name = asset.name.clone();
    Box::pin(async { Ok((name, WARMED.to_vec())) })
}

/// The modes of the folders of warms in the system's temporary directory that
/// hold `plugin.zip` as [`download_of_a_warm`] gives it.
fn modes_of_warm_folders() -> Vec<u32> {
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("apvm-warm-"))
        .map(|e| e.path())
        .filter(|dir| std::fs::read(dir.join("plugin.zip")).is_ok_and(|zip| zip == WARMED))
        .map(|dir| mode_of(&dir))
        .collect()
}

#[tokio::test]
async fn only_the_owner_can_enter_the_folder_a_warm_downloads_to() {
    let fixture = Fixture::new();
    let route = "/repos/test/repo/releases/tags/v1.0.0";
    let github = crate::github::fake::client_routes(&[(route, 200, RELEASE)]);
    let config = Config::new(fixture.cache.path().to_path_buf());
    let store = Some(Arc::clone(&fixture.store));
    let command = BuildCommand::new(&github, &fixture.registry, &config, store)
        .with_asset_download(download_of_a_warm);
    let modes = Mutex::new(Vec::new());
    let reporter = ClosureReporter::new(|event: &BuildEvent| {
        // The asset was just written there
        if matches!(event, BuildEvent::StepCompleted { .. }) {
            modes.lock().unwrap().extend(modes_of_warm_folders());
        }
    });
    let out = TempDir::new().unwrap();
    let request = BuildRequest::new("test", "release:v1.0.0", out.path());

    command.execute(request, &reporter, true).await.unwrap();

    assert_eq!(*modes.lock().unwrap(), [0o700]);
}

/// The error of downloading release `v1.0.0` ([`RELEASE`]) into `out`.
async fn refused_download(fixture: &Fixture, out: &Path) -> Error {
    let route = "/repos/test/repo/releases/tags/v1.0.0";
    let github = crate::github::fake::client_routes(&[(route, 200, RELEASE)]);
    let config = Config::new(fixture.cache.path().to_path_buf());
    let command =
        BuildCommand::new(&github, &fixture.registry, &config, None).with_asset_download(download);
    let request = BuildRequest::new("test", "release:v1.0.0", out);
    let result = command.execute(request, &NullReporter, false).await;
    result.expect_err("an unusable output directory")
}

#[tokio::test]
async fn a_download_names_the_path_it_cannot_use_escaped() {
    let fixture = Fixture::new();
    let base = TempDir::new().unwrap();
    let shown = |name: &str| format!("{}/{name}", base.path().display());

    let file = base.path().join("a\nfile");
    std::fs::write(&file, "").unwrap();
    let system = std::fs::create_dir_all(&file).unwrap_err();
    let error = refused_download(&fixture, &file).await;
    let dir = shown("a\\u{a}file");
    assert_eq!(
        error.to_string(),
        format!("Build error: Failed to create output directory '{dir}': {system}")
    );

    let out = base.path().join("an\nout");
    std::fs::create_dir_all(out.join("plugin.zip")).unwrap();
    let system = std::fs::write(out.join("plugin.zip"), "").unwrap_err();
    let error = refused_download(&fixture, &out).await;
    let asset = shown("an\\u{a}out/plugin.zip");
    assert_eq!(
        error.to_string(),
        format!("Build error: Failed to write asset '{asset}': {system}")
    );
}

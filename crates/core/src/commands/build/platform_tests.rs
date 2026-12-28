//! A plugin that cannot be built on this platform, as Imagify on Windows: every
//! build of it is refused before the clone, a release is downloaded all the
//! same. On every system: the builder refuses each. Hermetic: GitHub is a fake,
//! and the repository's URL names nothing.

use std::sync::{Arc, Mutex};

use apvm_config::Config;
use apvm_storage::ArtifactStore;
use tempfile::TempDir;

use super::{AssetDownloading, BuildCommand, BuildOutput, BuildRequest};
use crate::build::plugins::{BuildArtifact, Builder, VersionRequirement};
use crate::build::progress::{BuildEvent, BuildStep, ClosureReporter};
use crate::build::{ArtifactOrigin, BuildContext};
use crate::commands::{ContainerRequest, LocalSource};
use crate::error::{Error, Result};
use crate::git::GitHubRepo;
use crate::github::ReleaseAsset;
use crate::github::fake::{RELEASE, client_routes};
use crate::projects::{Project, ProjectRegistry};

/// Refuses its platform, and would fail in any step of a build.
struct Elsewhere;

impl Builder for Elsewhere {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn ensure_platform_supported(&self) -> Result<()> {
        Err(Error::PlatformUnsupported {
            project: "test".to_string(),
            platform: "here".to_string(),
            reason: "Build it elsewhere.".to_string(),
        })
    }
    fn matches_release_asset(&self, asset_name: &str) -> bool {
        asset_name == "plugin.zip"
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![BuildStep::new("never", "exit 1")]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        vec![BuildStep::new("never", "exit 1")]
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Err(Error::Build("it was built".to_string()))
    }
}

/// The plugin `test`, a cache, and what the last request reported.
struct Setup {
    registry: ProjectRegistry,
    cache: TempDir,
    out: TempDir,
    /// The phases that started, each with its message.
    told: Mutex<Vec<String>>,
}

impl Setup {
    /// An empty cache.
    ///
    /// # Arguments
    ///
    /// * `has_releases` - Whether the project has releases to download
    fn new(has_releases: bool) -> Self {
        let mut registry = ProjectRegistry::new();
        registry.register(Project {
            name: "test".to_string(),
            repo_url: "file:///nonexistent/apvm-registry-repo".to_string(),
            owner: "test".to_string(),
            repo: "repo".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases,
            builder: Box::new(Elsewhere),
        });
        Self {
            registry,
            cache: TempDir::new().unwrap(),
            out: TempDir::new().unwrap(),
            told: Mutex::default(),
        }
    }

    /// A request for `git_ref` of the plugin.
    fn at(&self, git_ref: &str) -> BuildRequest {
        BuildRequest::new("test", git_ref, self.out.path())
    }

    /// Run `request`. GitHub has the release `v1.0.0` ([`RELEASE`]), refuses to
    /// tell about `v4.0.0`, and knows nothing else.
    async fn run(&self, request: BuildRequest, is_warm: bool) -> Result<BuildOutput> {
        self.told.lock().unwrap().clear();
        let github = client_routes(&[
            ("/repos/test/repo/releases/tags/v1.0.0", 200, RELEASE),
            ("/repos/test/repo/releases/tags/v4.0.0", 403, "{}"),
        ]);
        let config = Config::new(self.cache.path().to_path_buf());
        let store = Arc::new(ArtifactStore::open(self.cache.path()).unwrap());
        let command = BuildCommand::new(&github, &self.registry, &config, Some(store))
            .with_asset_download(download);
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            if let BuildEvent::PhaseStarted { phase, message } = event {
                let told = format!("{phase:?}: {message}");
                self.told.lock().unwrap().push(told);
            }
        });
        command.execute(request, &reporter, is_warm).await
    }

    /// Check that `request` is refused for the platform, and that before that
    /// only `told` was done.
    async fn assert_refused(&self, request: BuildRequest, told: &[&str]) {
        let git_ref = request.git_ref.clone();
        let refused = self.run(request, false).await;
        assert!(
            matches!(refused, Err(Error::PlatformUnsupported { .. })),
            "{git_ref}: {refused:?}"
        );
        assert_eq!(*self.told.lock().unwrap(), told, "{git_ref}");
    }
}

/// Stands for the download of `asset`.
fn download(asset: &ReleaseAsset) -> AssetDownloading {
    let name = asset.name.clone();
    Box::pin(async { Ok((name, b"asset".to_vec())) })
}

#[tokio::test]
async fn a_release_is_downloaded_whatever_the_platform() {
    let setup = Setup::new(true);
    for (git_ref, is_warm, origin) in [
        ("release:v1.0.0", false, ArtifactOrigin::Downloaded),
        ("release:v1.0.0", true, ArtifactOrigin::Cache),
        ("1.0.0", false, ArtifactOrigin::Cache),
    ] {
        let output = setup.run(setup.at(git_ref), is_warm).await.unwrap();
        assert_eq!(output.result.artifacts[0].origin, origin, "{git_ref}");
    }
    let request = setup.at("v1.0.0").no_cache(true);
    let output = setup.run(request, false).await.unwrap();
    let artifact = &output.result.artifacts[0];
    assert_eq!(artifact.origin, ArtifactOrigin::Downloaded);
    assert_eq!(std::fs::read(&artifact.path).unwrap(), b"asset");
}

#[tokio::test]
async fn a_version_without_a_release_is_refused_right_after_the_lookup() {
    let setup = Setup::new(true);
    // GitHub knows no such release, or does not tell
    for version in ["v3.0.0", "v4.0.0"] {
        let looked = format!("Preflight: Checking for release matching '{version}'");
        setup.assert_refused(setup.at(version), &[&looked]).await;
    }
}

#[tokio::test]
async fn what_is_never_a_download_is_refused_before_any_work() {
    let setup = Setup::new(true);
    for git_ref in ["main", "branch:main", "tag:v1.0.0", "pr:7"] {
        setup.assert_refused(setup.at(git_ref), &[]).await;
    }
    let local = LocalSource::new(setup.out.path());
    let request = setup.at("1.0.0").local(Some(local));
    setup.assert_refused(request, &[]).await;
    let other = GitHubRepo::parse("jay/plugin").unwrap();
    let request = setup.at("1.0.0").from_repo(Some(other));
    setup.assert_refused(request, &[]).await;
}

#[tokio::test]
async fn a_project_without_releases_has_nothing_to_download() {
    let setup = Setup::new(false);
    setup.assert_refused(setup.at("1.0.0"), &[]).await;
    let refused = setup.run(setup.at("release:v1.0.0"), false).await;
    assert!(
        matches!(refused, Err(Error::ReleasesNotAvailable { .. })),
        "{refused:?}"
    );
    // The advice is for where it can be built
    let text = refused.unwrap_err().to_string();
    let elsewhere = "Building 'test' is not supported on here.\nBuild it elsewhere.\n\nThere, use";
    assert!(text.contains(elsewhere), "{text}");
    // A container needs nothing of the platform
    let request = setup
        .at("release:v1.0.0")
        .container(Some(ContainerRequest::new()));
    let text = setup.run(request, false).await.unwrap_err().to_string();
    assert!(text.contains("'test'.\n\nUse a git reference"), "{text}");
}

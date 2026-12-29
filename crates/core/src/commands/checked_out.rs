//! The build steps shared by every pipeline that has a checked-out tree:
//! resolving the version from the checkout, then rewriting a pinned
//! version into the source, running the builder and collecting its
//! artifacts. Used by the registry clone build (`run_clone_build`) and the
//! local-repository build (`run_local_build`), which differ only in how the
//! tree is obtained and in cache handling.

use std::path::Path;
use std::time::Duration;

use apvm_container::{Error as Failure, Kind};

use crate::build::container::InContainer;
use crate::build::plugins::{Builder, VersionOverride, VersionRequirement};
use crate::build::progress::{BuildEvent, ProgressReporter, SystemBuild};
use crate::build::{BuildRunner, PhpDiffers, ProducedArtifact, lowest_php, pinned_php};
use crate::commands::BuildRequest;
use crate::commands::advisor::Advisor;
use crate::commands::container::ContainerOrigin;
use crate::commands::trust;
use crate::error::{Error, Result};
use crate::git::BuildWorkspace;
use crate::projects::Project;

/// A checked-out workspace, ready to build.
pub(crate) struct CheckedOut<'a> {
    /// The workspace holding the checkout (artifacts are built inside it).
    pub(crate) workspace: &'a BuildWorkspace,
    /// The project's builder.
    pub(crate) builder: &'a dyn Builder,
    /// The resolved version ([`resolve_version`]).
    pub(crate) version: &'a str,
    /// Whether the caller pinned the version (enables the source rewrite).
    pub(crate) pinned: bool,
    /// Run the build commands without [`trust::CREDENTIAL_ENV_VARS`]
    /// (untrusted code).
    pub(crate) strip_credentials: bool,
    /// The longest time for each build command
    /// ([`BuildLimits::step`](crate::BuildLimits::step)).
    pub(crate) step_limit: Option<Duration>,
    /// apvm's GitHub token, if any: kept out of errors
    /// ([`BuildRunner::hide_token`]) and used to fetch the plugin's private
    /// libraries for a build in a container ([`Builder::private_libraries`]).
    pub(crate) token: Option<&'a str>,
    /// Tell what is to know about a build on this system
    /// ([`BuildRequest::advisor`](crate::BuildRequest::advisor)). Nothing is
    /// told of a build in a container.
    pub(crate) advisor: Option<&'a Advisor>,
    /// Where the build commands run.
    pub(crate) place: Place<'a>,
}

/// Where the build commands run.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Place<'a> {
    /// On this system, with the user's rights and tools.
    System,
    /// Nowhere: in a container of an engine this apvm does not know.
    UnknownEngine,
    /// In a container that lives as long as the build ([`InContainer`]).
    Container {
        /// The project's name, for messages.
        plugin: &'a str,
        /// The engine the user chose; `None`: the first that can be used.
        wanted: Option<Kind>,
        /// The time limit of the whole build
        /// ([`BuildLimits::build`](crate::BuildLimits::build)).
        limit: Option<Duration>,
    },
}

impl<'a> Place<'a> {
    /// Where `request` wants its build commands to run.
    pub(crate) fn of(request: &'a BuildRequest) -> Self {
        match &request.container {
            None => Self::System,
            Some(container) if container.is_engine_unknown => Self::UnknownEngine,
            Some(container) => Self::Container {
                plugin: &request.project,
                wanted: container.engine,
                limit: request.limits.build,
            },
        }
    }
}

/// Where freshly built artifacts go.
#[derive(Clone, Copy)]
pub(crate) enum Delivery<'a> {
    /// Moved into this output directory; the returned paths point there.
    Output(&'a Path),
    /// Left in the (still live) workspace, for a cache warm to store.
    KeepInWorkspace,
}

/// What [`build_checked_out`] produced.
pub(crate) struct Built {
    /// The built artifacts (origin `Built`), at their delivered paths.
    pub(crate) artifacts: Vec<ProducedArtifact>,
    /// Set when the pinned version was rewritten into the source.
    pub(crate) version_override: Option<VersionOverride>,
    /// The container they were built in; `None` on this system.
    pub(crate) container: Option<ContainerOrigin>,
}

/// Build `variants` in a checked-out workspace and deliver the artifacts.
///
/// When the version is pinned, it is first rewritten into the source (a
/// no-op for builders without an override or when it already matches;
/// reported as a [`BuildEvent::Warning`]). The runner then builds (without
/// the credential variables for untrusted code), and the artifacts are
/// delivered per `delivery`. With a `spec.advisor`, what is to know about this
/// system is told right before the runner ([`tell_system`]). In a container
/// ([`Place::Container`]) all of that but the rewrite and the delivery is
/// [`InContainer::run`]'s.
///
/// # Arguments
///
/// * `spec` - The checked-out workspace and how to build it
/// * `variants` - Variant ids to build (empty: a single-output builder's
///   one output)
/// * `delivery` - Where the artifacts go
/// * `reporter` - Receives the override warning, what is to know about the
///   system and the runner's events
///
/// # Errors
///
/// A failed version override (never ship a mislabeled artifact), build or
/// artifact collection; [`Error::BuildTimedOut`] when a build command
/// reached `spec.step_limit`; [`Error::Container`] for a build in a container
/// that could not start or gave no usable zip.
pub(crate) async fn build_checked_out(
    spec: &CheckedOut<'_>,
    variants: &[&str],
    delivery: Delivery<'_>,
    reporter: &dyn ProgressReporter,
) -> Result<Built> {
    let version_override = override_pinned_version(spec, reporter)?;
    let mut runner = BuildRunner::with_reporter(spec.workspace.to_build_context(), reporter)
        .step_limit(spec.step_limit)
        .hide_token(spec.token);
    if spec.strip_credentials {
        // Untrusted code: keep well-known credentials out of its scripts.
        runner = runner.without_env(trust::CREDENTIAL_ENV_VARS);
    }
    let (built, container) = match spec.place {
        Place::System => {
            if let Some(advisor) = spec.advisor {
                // Boxed, as the container's below: no build carries its size
                Box::pin(tell_system(spec, advisor, &runner, reporter)).await;
            }
            let built = runner.execute_build(spec.builder, spec.version, variants);
            (built.await?.artifacts, None)
        }
        Place::UnknownEngine => {
            return Err(Error::Container {
                error: Box::new(Failure::UnknownEngine),
                untrusted: spec.strip_credentials,
            });
        }
        Place::Container {
            plugin,
            wanted,
            limit,
        } => {
            let build = InContainer {
                runner: &runner,
                builder: spec.builder,
                plugin,
                version: spec.version,
                variants,
                wanted,
                limit,
                untrusted: spec.strip_credentials,
                token: spec.token,
            };
            // Boxed, so that builds on the system do not carry its size
            let (zips, origin) = Box::pin(build.run()).await?;
            (zips, Some(origin))
        }
    };
    let artifacts = deliver(spec.workspace, built, delivery)?;
    Ok(Built {
        artifacts,
        version_override,
        container,
    })
}

/// Report a [`BuildEvent::SystemBuild`] when there is something to know about
/// a build on this system: another PHP than the plugin's lowest one
/// ([`other_php`]), code of others, or that a container can be recommended.
/// An engine is only asked if one of these is a reason to recommend it, or on
/// Windows, where a container is recommended for every plugin. Nothing here
/// fails the build.
///
/// # Arguments
///
/// * `spec` - The checked-out workspace
/// * `advisor` - Knows whether a container may be recommended, and its engine
/// * `runner` - Runs the build's commands, so it knows their PHP
/// * `reporter` - Receives the event
async fn tell_system(
    spec: &CheckedOut<'_>,
    advisor: &Advisor,
    runner: &BuildRunner<'_>,
    reporter: &dyn ProgressReporter,
) {
    let php = other_php(spec, runner).await;
    let untrusted = spec.strip_credentials;
    let on_windows = advisor.is_on_windows();
    let windows_way = on_windows && spec.builder.has_windows_way();
    let is_reason = untrusted || on_windows || php.is_some_and(|php| php.container.is_some());
    let presence = match is_reason {
        true => advisor.presence().await,
        false => None,
    };
    if php.is_some() || untrusted || presence.is_some() {
        reporter.report(&BuildEvent::SystemBuild(SystemBuild {
            php,
            untrusted,
            windows_way,
            presence,
        }));
    }
}

/// The PHP of this system against the lowest one the plugin supports at the
/// commit checked out.
///
/// # Arguments
///
/// * `spec` - The checked-out workspace
/// * `runner` - Runs the build's commands, so it knows their PHP
///
/// # Returns
///
/// `None` when they are the same, when that they differ does not matter
/// ([`PhpDiffers::between`]), or when one is not known; no process is started
/// if the plugin names none.
async fn other_php(spec: &CheckedOut<'_>, runner: &BuildRunner<'_>) -> Option<PhpDiffers> {
    let checkout = spec.workspace.repo_path();
    let lowest = lowest_php(spec.builder, &checkout)?;
    let used = runner.used_php().await?;
    PhpDiffers::between(used, lowest, pinned_php(spec.builder, &checkout))
}

/// When the caller pinned the version, rewrite it into the checked-out
/// source before packaging, so the artifact carries the requested version.
///
/// # Returns
///
/// The applied override (also reported as a [`BuildEvent::Warning`]), or
/// `None` when not pinned or nothing changed.
///
/// # Errors
///
/// The builder's error when the override was needed but could not be
/// applied.
fn override_pinned_version(
    spec: &CheckedOut<'_>,
    reporter: &dyn ProgressReporter,
) -> Result<Option<VersionOverride>> {
    if !spec.pinned {
        return Ok(None);
    }
    let Some(applied) = spec
        .builder
        .apply_version_override(&spec.workspace.repo_path(), spec.version)?
    else {
        return Ok(None);
    };
    reporter.report(&BuildEvent::Warning(format!(
        "Overrode {} version {} → {} ({}) to match the requested --ver",
        applied.file,
        applied.from,
        applied.to,
        applied.sites.join(", ")
    )));
    Ok(Some(applied))
}

/// Deliver freshly built `artifacts` per `delivery`.
///
/// # Returns
///
/// The artifacts, re-pointed at the output directory for
/// [`Delivery::Output`] (moved there before the workspace is dropped);
/// unchanged for [`Delivery::KeepInWorkspace`].
///
/// # Errors
///
/// [`Error::Io`] / [`Error::Build`] when collecting fails.
pub(crate) fn deliver(
    workspace: &BuildWorkspace,
    artifacts: Vec<ProducedArtifact>,
    delivery: Delivery<'_>,
) -> Result<Vec<ProducedArtifact>> {
    let Delivery::Output(output_dir) = delivery else {
        return Ok(artifacts);
    };
    let paths: Vec<_> = artifacts.iter().map(|a| a.path.clone()).collect();
    workspace.collect_artifacts(&paths, output_dir)?;
    Ok(artifacts
        .into_iter()
        .map(|mut artifact| {
            artifact.path = output_dir.join(&artifact.filename);
            artifact
        })
        .collect())
}

/// Check that the checkout at `checkout` holds `project`'s identity files
/// ([`Builder::identity_files`]), so another plugin's code is never built
/// as `project`. Runs after checkout, before any build step: used by local
/// builds and by builds from another GitHub repository.
///
/// # Arguments
///
/// * `project` - The registered project being built
/// * `checkout` - The checked-out repository root
/// * `at` - Where the files were looked for, ending the "missing" reason
///   (e.g. a short commit SHA)
/// * `error` - Builds the caller's error from the reason, a phrase that
///   follows the repository's name (`is not a <project> repository: …`)
///
/// # Errors
///
/// `error`'s value when the builder declares no identity files (a builder
/// can't silently skip the check) or one is missing (not a regular file).
pub(crate) fn ensure_identity(
    project: &Project,
    checkout: &Path,
    at: &str,
    error: impl FnOnce(String) -> Error,
) -> Result<()> {
    let files = project.builder.identity_files();
    if files.is_empty() {
        return Err(error(format!(
            "can't be checked: the '{}' builder declares no identity files",
            project.name
        )));
    }
    let missing = missing_files(checkout, &files);
    if missing.is_empty() {
        return Ok(());
    }
    Err(error(format!(
        "is not a {} repository: {} missing at {at}",
        project.name,
        missing.join(", ")
    )))
}

/// The entries of `files` (repo-relative) that are not regular files under
/// `root` (symlinks followed).
///
/// # Arguments
///
/// * `root` - The checked-out repository root
/// * `files` - Repo-relative paths
pub(crate) fn missing_files<'f>(root: &Path, files: &[&'f str]) -> Vec<&'f str> {
    files
        .iter()
        .copied()
        .filter(|file| !root.join(file).is_file())
        .collect()
}

/// Resolve the version to build from the builder's [`VersionRequirement`],
/// the caller's `version` and the checkout at `working_dir`.
///
/// | Requirement | Pinned | Unpinned |
/// |---|---|---|
/// | `Required` | the pin | the builder default, else an error |
/// | `Embedded` | detected (the pin is ignored, logged) | detected |
/// | `Optional` | the pin | detected |
///
/// # Arguments
///
/// * `project` - Project name, for messages
/// * `version` - The caller's version, if pinned
/// * `builder` - The project's builder
/// * `working_dir` - The checked-out repository root
///
/// # Errors
///
/// [`Error::Build`] when the version is required but missing, cannot be
/// detected, or holds characters builders can't safely splice into shell
/// commands.
pub(crate) fn resolve_version(
    project: &str,
    version: Option<&str>,
    builder: &dyn Builder,
    working_dir: &Path,
) -> Result<String> {
    let resolved = match (builder.version_requirement(), version) {
        (VersionRequirement::Required, None) => default_or_error(project, builder),
        (VersionRequirement::Required, Some(v)) => {
            tracing::debug!("Using required version: {}", v);
            Ok(v.to_string())
        }
        (VersionRequirement::Embedded, Some(v)) => {
            tracing::warn!(
                "Project '{}' has embedded version; ignoring provided '{}' and detecting from source",
                project,
                v
            );
            detect_or_error(project, builder, working_dir)
        }
        (VersionRequirement::Embedded, None) => {
            tracing::debug!("Detecting embedded version for '{}'", project);
            detect_or_error(project, builder, working_dir)
        }
        (VersionRequirement::Optional, Some(v)) => {
            tracing::debug!("Using provided version: {}", v);
            Ok(v.to_string())
        }
        (VersionRequirement::Optional, None) => {
            tracing::debug!("Auto-detecting version for '{}'", project);
            detect_or_error(project, builder, working_dir)
        }
    }?;

    // Builders interpolate this value into shell-executed build commands, so
    // refuse anything outside the store's charset before that point. Covers
    // every source — caller-supplied, builder default, and detected.
    super::build::ensure_safe_version(project, &resolved)?;
    Ok(resolved)
}

/// The builder's default version for a `Required` builder given none.
///
/// This covers builders like BackWPup that define a development version
/// (e.g., "9.99.99") so CLI users don't have to pass --ver every time for
/// clone-build flows, while `download_release()` still sees `None` and
/// correctly skips the "ignoring provided version" warning.
///
/// # Errors
///
/// [`Error::Build`] when the builder has no default.
fn default_or_error(project: &str, builder: &dyn Builder) -> Result<String> {
    let Some(default) = builder.default_version() else {
        return Err(Error::Build(format!(
            "Project '{}' requires a version. Use: build(\"{}\", Some(\"X.Y.Z\"), ...)",
            project, project
        )));
    };
    tracing::debug!(
        "Using builder default version '{}' for '{}'",
        default,
        project
    );
    Ok(default.to_string())
}

/// Detect the version from the checkout at `working_dir`.
///
/// # Errors
///
/// [`Error::Build`] when the builder finds no version or detection fails,
/// asking for an explicit one.
fn detect_or_error(project: &str, builder: &dyn Builder, working_dir: &Path) -> Result<String> {
    match builder.detect_version(working_dir) {
        Ok(Some(detected)) => {
            tracing::info!("Auto-detected version: {}", detected);
            Ok(detected)
        }
        Ok(None) => Err(Error::Build(format!(
            "Could not auto-detect version for '{}'.\n\n\
                 The builder does not implement version detection, or the \
                 version was not found in the expected location.\n\n\
                 Please provide a version explicitly: build(\"{}\", Some(\"X.Y.Z\"), ...)",
            project, project
        ))),
        Err(e) => Err(Error::Build(format!(
            "Version detection failed for '{}': {}\n\n\
                 Please provide a version explicitly: build(\"{}\", Some(\"X.Y.Z\"), ...)",
            project, e, project
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::BuildContext;
    use crate::build::plugins::{BuildArtifact, BuildVariant};
    use crate::build::progress::BuildStep;
    use std::sync::Mutex;

    /// A builder whose requirement, default, detected version and override
    /// are set per test; it builds `plugin.zip` from `f`.
    struct FakeBuilder {
        requirement: VersionRequirement,
        default: Option<&'static str>,
        detected: Option<&'static str>,
        overrides: bool,
        windows_way: bool,
        variants: Vec<BuildVariant>,
    }

    impl FakeBuilder {
        fn new(requirement: VersionRequirement) -> Self {
            Self {
                requirement,
                default: None,
                detected: None,
                overrides: false,
                windows_way: false,
                variants: vec![],
            }
        }
    }

    impl Builder for FakeBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            self.requirement
        }
        fn default_version(&self) -> Option<&'static str> {
            self.default
        }
        fn detect_version(&self, _: &Path) -> Result<Option<String>> {
            Ok(self.detected.map(str::to_string))
        }
        fn apply_version_override(
            &self,
            _: &Path,
            version: &str,
        ) -> Result<Option<VersionOverride>> {
            Ok(self.overrides.then(|| VersionOverride {
                file: "p.php".into(),
                from: "1.0".into(),
                to: version.into(),
                sites: vec!["Version: header".into()],
            }))
        }
        fn main_file(&self) -> Option<&'static str> {
            Some("f")
        }
        fn has_windows_way(&self) -> bool {
            self.windows_way
        }
        fn variants(&self) -> Vec<BuildVariant> {
            self.variants.clone()
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![BuildStep::new("package", "cp f plugin.zip")]
        }
        fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
            Ok(vec![BuildArtifact {
                variant_id: None,
                source_path: "plugin.zip".into(),
                target_name: "plugin.zip".into(),
            }])
        }
    }

    /// Keeps every warning.
    #[derive(Default)]
    struct Warnings(Mutex<Vec<String>>);

    impl ProgressReporter for Warnings {
        fn report(&self, event: &BuildEvent) {
            if let BuildEvent::Warning(text) = event {
                self.0.lock().unwrap().push(text.clone());
            }
        }
    }

    fn resolve(builder: &FakeBuilder, version: Option<&str>) -> Result<String> {
        resolve_version("p", version, builder, Path::new("/nonexistent"))
    }

    #[test]
    fn required_uses_the_pin_then_the_default() {
        let mut builder = FakeBuilder::new(VersionRequirement::Required);
        assert_eq!(resolve(&builder, Some("2.0.0")).unwrap(), "2.0.0");
        let err = resolve(&builder, None).unwrap_err().to_string();
        assert!(err.contains("requires a version"), "{err}");
        builder.default = Some("9.99.99");
        assert_eq!(resolve(&builder, None).unwrap(), "9.99.99");
    }

    #[test]
    fn embedded_always_detects_and_optional_detects_without_a_pin() {
        let mut embedded = FakeBuilder::new(VersionRequirement::Embedded);
        embedded.detected = Some("3.1.0");
        assert_eq!(resolve(&embedded, Some("9.0.0")).unwrap(), "3.1.0");
        assert_eq!(resolve(&embedded, None).unwrap(), "3.1.0");

        let mut optional = FakeBuilder::new(VersionRequirement::Optional);
        assert_eq!(resolve(&optional, Some("2.0.0")).unwrap(), "2.0.0");
        let err = resolve(&optional, None).unwrap_err().to_string();
        assert!(err.contains("Could not auto-detect"), "{err}");
        optional.detected = Some("3.2.0");
        assert_eq!(resolve(&optional, None).unwrap(), "3.2.0");
    }

    #[test]
    fn every_version_source_is_checked_for_shell_safety() {
        let mut builder = FakeBuilder::new(VersionRequirement::Optional);
        builder.detected = Some("1.0;rm -rf /");
        let err = resolve(&builder, None).unwrap_err().to_string();
        assert!(err.contains("unsupported characters"), "{err}");
        let err = resolve(&builder, Some("$(id)")).unwrap_err().to_string();
        assert!(err.contains("unsupported characters"), "{err}");
    }

    /// A workspace whose clone dir holds `f`.
    fn workspace_with_source() -> BuildWorkspace {
        let workspace = BuildWorkspace::with_repo_name("t", "/src", "repo", None).unwrap();
        std::fs::create_dir_all(workspace.repo_path()).unwrap();
        std::fs::write(workspace.repo_path().join("f"), "bytes").unwrap();
        workspace
    }

    fn spec<'a>(
        workspace: &'a BuildWorkspace,
        builder: &'a FakeBuilder,
        pinned: bool,
    ) -> CheckedOut<'a> {
        CheckedOut {
            workspace,
            builder,
            version: "2.0.0",
            pinned,
            strip_credentials: false,
            step_limit: None,
            token: None,
            advisor: None,
            place: Place::System,
        }
    }

    #[test]
    fn a_container_gets_the_engine_and_the_limit_of_its_request() {
        let request = BuildRequest::new("p", "main", "/out");
        assert!(matches!(Place::of(&request), Place::System));
        let unknown = crate::ContainerRequest::new().unknown_engine();
        let unknown = BuildRequest::new("p", "main", "/out").container(Some(unknown));
        assert!(matches!(Place::of(&unknown), Place::UnknownEngine));

        let limits = crate::BuildLimits {
            build: Some(Duration::from_secs(7)),
            step: Some(Duration::from_secs(5)),
        };
        let podman = crate::ContainerRequest::new().engine(Some(Kind::Podman));
        let request = request.limits(limits).container(Some(podman));
        let Place::Container {
            plugin,
            wanted,
            limit,
        } = Place::of(&request)
        else {
            panic!("on the system");
        };
        assert_eq!(
            (plugin, wanted, limit),
            ("p", Some(Kind::Podman), limits.build)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn builds_and_delivers_to_the_output_directory() {
        let workspace = workspace_with_source();
        let builder = FakeBuilder::new(VersionRequirement::Required);
        let out = tempfile::tempdir().unwrap();

        let built = build_checked_out(
            &spec(&workspace, &builder, false),
            &[],
            Delivery::Output(out.path()),
            &Warnings::default(),
        )
        .await
        .unwrap();

        assert_eq!(built.artifacts.len(), 1);
        assert_eq!(built.artifacts[0].path, out.path().join("plugin.zip"));
        assert_eq!(
            std::fs::read_to_string(out.path().join("plugin.zip")).unwrap(),
            "bytes"
        );
        assert!(built.version_override.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn keep_in_workspace_leaves_the_artifacts_where_they_were_built() {
        let workspace = workspace_with_source();
        let builder = FakeBuilder::new(VersionRequirement::Required);

        let built = build_checked_out(
            &spec(&workspace, &builder, false),
            &[],
            Delivery::KeepInWorkspace,
            &Warnings::default(),
        )
        .await
        .unwrap();

        assert!(built.artifacts[0].path.starts_with(workspace.path()));
        assert!(built.artifacts[0].path.exists());
    }

    /// The variants of a build are made with one PHP: it is told once.
    #[cfg(unix)]
    #[test]
    fn another_php_is_told_once_whatever_the_number_of_variants() {
        use crate::build::PhpVersion;
        use crate::build::progress::ClosureReporter;
        use crate::build::stand_ins::in_child;

        let name = "another_php_is_told_once_whatever_the_number_of_variants";
        in_child(module_path!(), name, |tools| {
            tools.composer_with_php("8.3.38");
            let workspace = workspace_with_source();
            let main_file = "<?php\n/*\nPlugin Name: P\nRequires PHP: 8.0\n*/\n";
            std::fs::write(workspace.repo_path().join("f"), main_file).unwrap();
            let mut builder = FakeBuilder::new(VersionRequirement::Required);
            builder.variants = ["free", "pro"]
                .map(|id| BuildVariant {
                    id,
                    name: id,
                    description: id,
                })
                .to_vec();
            let advisor = Advisor::warn_only();
            let mut spec = spec(&workspace, &builder, false);
            spec.advisor = Some(&advisor);
            let told = Mutex::new(Vec::new());
            let reporter = ClosureReporter::new(|event: &BuildEvent| {
                if let BuildEvent::SystemBuild(system) = event {
                    told.lock().unwrap().push(system.php);
                }
            });

            let work = build_checked_out(
                &spec,
                &["free", "pro"],
                Delivery::KeepInWorkspace,
                &reporter,
            );
            let built = crate::process::test_support::runtime().block_on(work);

            built.unwrap();
            let php = |major, minor| PhpVersion { major, minor };
            let differs = PhpDiffers::between(php(8, 3), php(8, 0), None);
            assert!(differs.is_some());
            assert_eq!(*told.lock().unwrap(), [differs]);
            assert_eq!(tools.runs("composer").len(), 1);
        });
    }

    /// Every reason to tell something, on Windows and elsewhere, with and
    /// without an engine to recommend.
    #[cfg(unix)]
    #[test]
    fn a_system_build_tells_what_there_is_to_know_and_asks_for_an_engine_with_a_reason() {
        use crate::build::PhpVersion;
        use crate::build::progress::ClosureReporter;
        use crate::build::stand_ins::in_child;
        use apvm_container::Presence;

        let name =
            "a_system_build_tells_what_there_is_to_know_and_asks_for_an_engine_with_a_reason";
        in_child(module_path!(), name, |tools| {
            let php = |major, minor| PhpVersion { major, minor };
            let run = |used: &str, untrusted: bool, has_way: bool, advisor: &Advisor| {
                tools.composer_with_php(used);
                let workspace = workspace_with_source();
                let main_file = "<?php\n/*\nPlugin Name: P\nRequires PHP: 7.2\n*/\n";
                std::fs::write(workspace.repo_path().join("f"), main_file).unwrap();
                let mut builder = FakeBuilder::new(VersionRequirement::Required);
                builder.windows_way = has_way;
                let mut spec = spec(&workspace, &builder, false);
                spec.strip_credentials = untrusted;
                spec.advisor = Some(advisor);
                let told = Mutex::new(Vec::new());
                let reporter = ClosureReporter::new(|event: &BuildEvent| {
                    if let BuildEvent::SystemBuild(system) = event {
                        told.lock().unwrap().push(*system);
                    }
                });
                let work = build_checked_out(&spec, &[], Delivery::KeepInWorkspace, &reporter);
                crate::process::test_support::runtime()
                    .block_on(work)
                    .unwrap();
                told.into_inner().unwrap()
            };
            let usable = Presence::Usable(Kind::Podman);
            // Windows is a reason for every plugin, with a way of its own there or not
            for (on_windows, has_way) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let windows_way = on_windows && has_way;
                for untrusted in [false, true] {
                    // The lowest PHP, one that a container has too, another
                    for (used, minor) in [("7.2.1", 2), ("7.4.1", 4), ("7.3.1", 3)] {
                        let php = PhpDiffers::between(php(7, minor), php(7, 2), None);
                        let is_reason = untrusted || on_windows || minor == 3;
                        for presence in [Some(usable), None] {
                            let advisor =
                                presence.map_or_else(Advisor::warn_only, Advisor::knowing);
                            let told =
                                run(used, untrusted, has_way, &advisor.on_windows(on_windows));
                            let presence = presence.filter(|_| is_reason);
                            let is_told = php.is_some() || untrusted || presence.is_some();
                            let expected = is_told.then_some(SystemBuild {
                                php,
                                untrusted,
                                windows_way,
                                presence,
                            });
                            let case =
                                format!("{on_windows} {has_way} {untrusted} {used} {presence:?}");
                            assert_eq!(told, Vec::from_iter(expected), "{case}");
                        }
                    }
                }
            }
        });
    }

    /// Declares `identity` as its identity files.
    struct IdentityBuilder(Vec<&'static str>);

    impl Builder for IdentityBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            VersionRequirement::Required
        }
        fn identity_files(&self) -> Vec<&'static str> {
            self.0.clone()
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    /// `ensure_identity` of a project `p` declaring `identity`, over a
    /// checkout holding `plugin.php` and a `dir.php` directory; the error
    /// is the reason, wrapped.
    fn identity(identity: Vec<&'static str>) -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("plugin.php"), "x").unwrap();
        std::fs::create_dir(dir.path().join("dir.php")).unwrap();
        let project = Project {
            name: "p".to_string(),
            repo_url: "https://github.com/o/r.git".to_string(),
            owner: "o".to_string(),
            repo: "r".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: false,
            builder: Box::new(IdentityBuilder(identity)),
        };
        ensure_identity(&project, dir.path(), "abc1234", |reason| {
            Error::Build(format!("<{reason}>"))
        })
    }

    #[test]
    fn the_identity_files_must_all_be_regular_files() {
        assert!(identity(vec!["plugin.php"]).is_ok());
        let err = identity(vec!["plugin.php", "dir.php", "gone.php"]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Build error: <is not a p repository: dir.php, gone.php missing at abc1234>"
        );
    }

    #[test]
    fn a_builder_without_identity_files_is_never_checked_as_passed() {
        let err = identity(vec![]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Build error: <can't be checked: the 'p' builder declares no identity files>"
        );
    }

    #[test]
    fn missing_files_lists_what_is_not_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("plugin.php"), "x").unwrap();
        std::fs::create_dir(dir.path().join("dir.php")).unwrap();

        let missing = missing_files(dir.path(), &["plugin.php", "dir.php", "gone.php"]);

        assert_eq!(missing, ["dir.php", "gone.php"]);
        assert!(missing_files(dir.path(), &["plugin.php"]).is_empty());
    }

    #[test]
    fn a_pinned_version_is_rewritten_and_reported() {
        let workspace = workspace_with_source();
        let mut builder = FakeBuilder::new(VersionRequirement::Optional);
        builder.overrides = true;
        let warnings = Warnings::default();

        let unpinned = override_pinned_version(&spec(&workspace, &builder, false), &warnings);
        assert!(unpinned.unwrap().is_none(), "no rewrite without a pin");
        let applied = override_pinned_version(&spec(&workspace, &builder, true), &warnings)
            .unwrap()
            .expect("rewritten");

        assert_eq!(applied.to, "2.0.0");
        let warnings = warnings.0.lock().unwrap().clone();
        assert_eq!(
            warnings,
            ["Overrode p.php version 1.0 → 2.0.0 (Version: header) to match the requested --ver"]
        );
    }
}

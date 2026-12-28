//! Asking for a build in a container, and what is known of one that was.
//!
//! A front end asks [`Placement::choose`] where to build. Only for
//! [`Placement::Container`] it puts a [`ContainerRequest`] into its request
//! ([`BuildRequest::container`](crate::BuildRequest::container)); without one a
//! build runs on the system. What cannot be built that way is refused, never
//! built on the system instead ([`container_possible`]). A release that is
//! downloaded is not built at all, so none of this is for it
//! ([`may_download_release`]).

use apvm_container::shown::Shown;
use apvm_container::{Error as Failure, Kind, Php, inside_container};

use crate::build::container::has_container_build;
use crate::commands::LocalSource;
use crate::commands::build::looks_like_version_tag;
use crate::commands::from_repo::is_release_ref;
use crate::error::{Error, Result};
use crate::git::GitHubRepo;
use crate::projects::Project;

/// Asks for a build in a container.
///
/// ```ignore
/// let in_container = ContainerRequest::new().engine(Some(Kind::Podman));
/// let request = BuildRequest::new("wp-rocket", "pr:456", "/output")
///     .container(Some(in_container));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ContainerRequest {
    /// The only engine to use; `None` (the default): the first that can be
    /// used, Docker before Podman.
    pub engine: Option<Kind>,
    /// Whether the user chose an engine that this apvm does not know
    /// ([`unknown_engine`](Self::unknown_engine)).
    pub is_engine_unknown: bool,
}

impl ContainerRequest {
    /// One for whichever engine can be used.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Use this engine only (`None`: any).
    #[must_use]
    pub fn engine(mut self, engine: Option<Kind>) -> Self {
        self.engine = engine;
        self
    }

    /// The user chose an engine that this apvm does not know, maybe for a newer
    /// one. The build is refused once it needs an engine
    /// ([`UnknownEngine`](Failure::UnknownEngine)); a release that is
    /// downloaded and a build from the cache need none.
    #[must_use]
    pub fn unknown_engine(mut self) -> Self {
        self.is_engine_unknown = true;
        self
    }
}

/// What is known of the container that artifacts were built in
/// ([`BuildOutput::container`](crate::BuildOutput::container)).
///
/// The cache only records that there was one. So both are `None` when all
/// artifacts come from it, and else they are about the artifacts built now
/// ([`ArtifactOrigin::Built`](crate::ArtifactOrigin::Built)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContainerOrigin {
    /// The PHP in it.
    pub php: Option<Php>,
    /// The engine that ran it.
    pub engine: Option<Kind>,
}

/// Where to build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// On this system.
    System,
    /// In a container, or not at all.
    Container,
    /// On this system although containers are the default, as apvm runs in one
    /// itself: worth a note.
    SystemInsideContainer,
}

impl Placement {
    /// The rule that all front ends share.
    ///
    /// # Arguments
    ///
    /// * `asked` - What the user wants for this build, if they said it. It
    ///   always decides: a container asked for inside of one is refused later
    ///   ([`Error::Container`]), not ignored
    /// * `default` - Whether containers are the default
    /// * `inside` - Whether apvm runs in a container
    ///   ([`inside_container`](crate::container::inside_container))
    #[must_use]
    pub fn choose(asked: Option<bool>, default: bool, inside: bool) -> Self {
        match (asked, default, inside) {
            (Some(true), ..) | (None, true, false) => Self::Container,
            (None, true, true) => Self::SystemInsideContainer,
            (Some(false), ..) | (None, false, _) => Self::System,
        }
    }
}

/// Whether a reference may turn out to be a release whose files are downloaded:
/// then nothing is built, and neither what is asked or refused for a container
/// nor the platform counts
/// ([`ensure_platform_supported`]). Known without the network, so `true` is a
/// maybe:
///
/// | Reference | Then |
/// |---|---|
/// | `release:…` | always a download ([`is_release_ref`]) |
/// | `5.6.8`, `v5.6.8`, `release-5.6.8` | a download if the project has that release, else a build |
///
/// [`BuildEvent::ReferenceResolved`](crate::BuildEvent::ReferenceResolved)
/// tells which it is, before anything is built.
///
/// # Arguments
///
/// * `project` - The project
/// * `git_ref` - The reference as typed
/// * `local` - The request's local repository; it has no releases
/// * `from_repo` - The request's other repository; its releases are never used
///
/// [`ensure_platform_supported`]: crate::build::plugins::Builder::ensure_platform_supported
#[must_use]
pub fn may_download_release(
    project: &Project,
    git_ref: &str,
    local: Option<&LocalSource>,
    from_repo: Option<&GitHubRepo>,
) -> bool {
    may_be_release(project.has_releases, git_ref, local, from_repo)
}

/// [`may_download_release`], given whether the project `has_releases`.
pub(crate) fn may_be_release(
    has_releases: bool,
    git_ref: &str,
    local: Option<&LocalSource>,
    from_repo: Option<&GitHubRepo>,
) -> bool {
    let is_version = has_releases && looks_like_version_tag(git_ref.trim());
    local.is_none() && from_repo.is_none() && (is_release_ref(git_ref) || is_version)
}

/// Whether a build runs in a container, as far as that is known before its
/// reference is resolved
/// ([`BuildPackageRequest::container_use`](crate::BuildPackageRequest::container_use)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerUse {
    /// It does not: none was asked for, or a release is downloaded.
    No,
    /// It does, if it is built and not served from the cache.
    Yes,
    /// The same, unless the version named turns out to be a release, which is
    /// downloaded ([`may_download_release`]).
    UnlessRelease,
}

/// Check that a project can be built in a container here. Asks no engine: that
/// happens when the build has something to run. Not for what is downloaded
/// ([`may_download_release`]); a front end asks
/// [`BuildPackageRequest::check_possible`](crate::BuildPackageRequest::check_possible),
/// which knows.
///
/// # Arguments
///
/// * `project` - The project
///
/// # Errors
///
/// [`Error::Container`] when apvm runs in a container itself, or when the
/// project has no container build. Whose code it is is not known yet, so it is
/// marked as `untrusted`: nobody is to be sent to a build on the system.
pub(crate) fn container_possible(project: &Project) -> Result<()> {
    possible(project, inside_container())
}

/// [`container_possible`], given whether apvm runs `inside` a container.
pub(crate) fn possible(project: &Project, inside: bool) -> Result<()> {
    let refused = if inside {
        Failure::InsideContainer
    } else if has_container_build(project.builder.as_ref()) {
        return Ok(());
    } else {
        Failure::NotSupported {
            plugin: Shown::line(&project.name),
        }
    };
    Err(Error::Container {
        error: Box::new(refused),
        untrusted: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::plugins::{BuildArtifact, Builder, WpRocketBuilder};
    use crate::build::{BuildContext, BuildStep};
    use crate::projects::ProjectRegistry;

    #[test]
    fn what_was_asked_decides_and_else_the_default_but_inside_a_container() {
        use Placement::{Container, System, SystemInsideContainer};
        for (asked, default, inside, expected) in [
            (None, false, false, System),
            (None, false, true, System),
            (None, true, false, Container),
            (None, true, true, SystemInsideContainer),
            (Some(false), false, false, System),
            (Some(false), false, true, System),
            (Some(false), true, false, System),
            (Some(false), true, true, System),
            (Some(true), false, false, Container),
            (Some(true), false, true, Container),
            (Some(true), true, false, Container),
            (Some(true), true, true, Container),
        ] {
            let chosen = Placement::choose(asked, default, inside);
            assert_eq!(chosen, expected, "{asked:?}, {default}, {inside}");
        }
    }

    /// A builder that says nothing about a container. All that apvm knows have
    /// a container build.
    struct Plain;

    impl Builder for Plain {
        fn setup_commands(&self) -> Vec<BuildStep> {
            Vec::new()
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            Vec::new()
        }
        fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_plugin_without_a_container_build_and_any_inside_a_container_is_refused() {
        let mut registry = ProjectRegistry::with_known_projects();
        registry.register(Project {
            name: "plain".to_string(),
            repo_url: "https://github.com/o/plain.git".to_string(),
            owner: "o".to_string(),
            repo: "plain".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: false,
            builder: Box::new(Plain),
        });
        let outcome = |name, inside| match possible(registry.get(name).unwrap(), inside) {
            Ok(()) => "possible",
            Err(Error::Container { error, untrusted }) => {
                assert!(untrusted, "no way out to the system may be named");
                error.reason()
            }
            Err(other) => panic!("not about the container: {other:?}"),
        };
        for (name, outside) in [
            ("wp-rocket", "possible"),
            ("imagify", "possible"),
            ("backwpup", "possible"),
            ("plain", "notSupported"),
        ] {
            assert_eq!(outcome(name, false), outside, "{name}");
            assert_eq!(outcome(name, true), "insideContainer", "{name}");
        }
    }

    #[test]
    fn a_release_or_a_version_of_the_registry_may_be_a_download() {
        let mut project = Project {
            name: "p".to_string(),
            repo_url: "https://github.com/o/p.git".to_string(),
            owner: "o".to_string(),
            repo: "p".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: true,
            builder: Box::new(WpRocketBuilder),
        };
        let local = LocalSource::new("/src");
        let other = GitHubRepo::parse("jay/plugin").unwrap();
        for (git_ref, with_releases, without) in [
            ("release:v5.6.8", true, true),
            (" RELEASE:latest ", true, true),
            ("5.6.8", true, false),
            (" v5.6.8 ", true, false),
            ("release-5.6.8", true, false),
            ("tag:v5.6.8", false, false),
            ("v5.6.8-beta1", false, false),
            ("568", false, false),
            ("pr:5", false, false),
            ("develop", false, false),
        ] {
            for (has_releases, expected) in [(true, with_releases), (false, without)] {
                project.has_releases = has_releases;
                let may = |local, other| may_download_release(&project, git_ref, local, other);
                assert_eq!(may(None, None), expected, "{git_ref}, {has_releases}");
                assert!(!may(Some(&local), None), "{git_ref}: a local repository");
                assert!(!may(None, Some(&other)), "{git_ref}: another repository");
            }
        }
    }

    #[test]
    fn a_request_names_no_engine_unless_told() {
        assert_eq!(ContainerRequest::new().engine, None);
        let podman = ContainerRequest::new().engine(Some(Kind::Podman));
        assert_eq!(podman.engine, Some(Kind::Podman));
        assert_eq!(podman.engine(None), ContainerRequest::new());
    }
}

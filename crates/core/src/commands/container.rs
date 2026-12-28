//! Asking for a build in a container, and what is known of one that was.
//!
//! A front end asks [`Placement::choose`] where to build. Only for
//! [`Placement::Container`] it puts a [`ContainerRequest`] into its request
//! ([`BuildRequest::container`](crate::BuildRequest::container)); without one a
//! build runs on the system. What cannot be built that way is refused, never
//! built on the system instead ([`container_possible`]).

use apvm_container::shown::Shown;
use apvm_container::{Error as Failure, Kind, Php, inside_container};

use crate::build::container::has_container_build;
use crate::error::{Error, Result};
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
    ///   ([`container_possible`]), not ignored
    /// * `default` - Whether containers are the default
    /// * `inside` - Whether apvm runs in a container
    ///   ([`inside_container`])
    #[must_use]
    pub fn choose(asked: Option<bool>, default: bool, inside: bool) -> Self {
        match (asked, default, inside) {
            (Some(true), ..) | (None, true, false) => Self::Container,
            (None, true, true) => Self::SystemInsideContainer,
            (Some(false), ..) | (None, false, _) => Self::System,
        }
    }
}

/// Check that a project can be built in a container here. Asks no engine: that
/// happens when the build has something to run. Every build with a
/// [`ContainerRequest`] checks it first; a front end with work before the build
/// (sites, questions) calls it before that.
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
pub fn container_possible(project: &Project) -> Result<()> {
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

    #[test]
    fn a_plugin_without_a_container_build_and_any_inside_a_container_is_refused() {
        let registry = ProjectRegistry::with_known_projects();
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
            ("backwpup", "notSupported"),
        ] {
            assert_eq!(outcome(name, false), outside, "{name}");
            assert_eq!(outcome(name, true), "insideContainer", "{name}");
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

//! Whether a container can be recommended for a build on this system.
//!
//! A front end that tells its user about such a build gives the request an
//! [`Advisor`] ([`BuildRequest::advise`](crate::BuildRequest::advise)) and gets
//! the facts as a [`SystemBuild`](crate::SystemBuild); the words are its own.
//! Without one nothing is asked or told.

use std::sync::Arc;

use apvm_container::{Kind, Presence, presence};
use tokio::sync::OnceCell;

use crate::build::container::has_container_build;
use crate::commands::trust::CREDENTIAL_ENV_VARS;
use crate::projects::Project;

/// Looks for an engine that a recommended container could use: once for all its
/// clones, and only when there is something to recommend it for.
///
/// Make one for each command, so that a build repeated after an approval does
/// not look again.
#[derive(Debug, Clone)]
pub struct Advisor {
    /// The look; `None`: nothing may be recommended, so none is made.
    look: Option<Arc<Look>>,
    /// Whether this system is Windows: a parameter, so that every system tests
    /// both.
    on_windows: bool,
}

/// One look for an engine.
#[derive(Debug)]
struct Look {
    /// The only engine to look for, if the user chose one.
    wanted: Option<Kind>,
    /// What was found.
    found: OnceCell<Presence>,
}

impl Advisor {
    /// One that may recommend to build `project` in a container, if the project
    /// has such a build; else as [`Self::warn_only`].
    ///
    /// Only for a user who can follow it: not where apvm runs in a container
    /// ([`inside_container`](crate::container::inside_container)), nor after
    /// they declined it.
    ///
    /// # Arguments
    ///
    /// * `project` - The project
    /// * `wanted` - The engine the user chose; `None`: Docker, else Podman
    #[must_use]
    pub fn recommend(project: &Project, wanted: Option<Kind>) -> Self {
        if has_container_build(project.builder.as_ref()) {
            Self::of(wanted, OnceCell::new())
        } else {
            Self::warn_only()
        }
    }

    /// One that recommends no container, and so never looks for an engine. What
    /// else there is to know about the build is still told.
    #[must_use]
    pub const fn warn_only() -> Self {
        Self {
            look: None,
            on_windows: cfg!(windows),
        }
    }

    /// [`Self::recommend`] for who knows already what there is, such as a test:
    /// it asks no engine.
    ///
    /// # Arguments
    ///
    /// * `presence` - What there is
    #[must_use]
    pub fn knowing(presence: Presence) -> Self {
        Self::of(None, OnceCell::new_with(Some(presence)))
    }

    /// One that looks for `wanted`, unless `found` has the answer.
    fn of(wanted: Option<Kind>, found: OnceCell<Presence>) -> Self {
        Self {
            look: Some(Arc::new(Look { wanted, found })),
            ..Self::warn_only()
        }
    }

    /// This one as if on Windows, or not.
    #[cfg(test)]
    pub(crate) fn on_windows(mut self, on_windows: bool) -> Self {
        self.on_windows = on_windows;
        self
    }

    /// Whether it takes this system for Windows.
    pub(crate) const fn is_on_windows(&self) -> bool {
        self.on_windows
    }

    /// The engine a container could use. The first call that may recommend one
    /// looks for it, for a second at most ([`presence()`]); every program it
    /// starts for that ends with it.
    ///
    /// # Returns
    ///
    /// `None` when no container may be recommended.
    pub async fn presence(&self) -> Option<Presence> {
        let look = self.look.as_ref()?;
        let find = || presence(look.wanted, &CREDENTIAL_ENV_VARS);
        Some(*look.found.get_or_init(find).await)
    }
}

/// Two are equal when they share one look, or make none.
impl PartialEq for Advisor {
    fn eq(&self, other: &Self) -> bool {
        let is_same_look = match (&self.look, &other.look) {
            (Some(one), Some(other)) => Arc::ptr_eq(one, other),
            (None, None) => true,
            _ => false,
        };
        is_same_look && self.on_windows == other.on_windows
    }
}

impl Eq for Advisor {}

#[cfg(test)]
mod tests;

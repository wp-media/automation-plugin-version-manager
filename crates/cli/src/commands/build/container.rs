//! A build in a container, as `apvm build` and `apvm wp install` ask for it and
//! tell of it.
//!
//! The options ([`BuildContainerArgs`]) and the config file's settings decide
//! where a build runs ([`BuildContainerArgs::place`]), and whether one may
//! be recommended for a build that does not use it
//! ([`BuildContainerArgs::advisor`]); the core does the rest.
//! What only the CLI can say of it is here: the notes of a build ([`tell`]),
//! the way out that is an option of the CLI ([`system_advice`]), and the line of
//! the summary ([`summary_line`]).

use clap::Args;

use apvm_core::build::progress::BuildEvent;
use apvm_core::container::Kind;
use apvm_core::container::image::Cost;
use apvm_core::git::RefSource;
use apvm_core::projects::Project;
use apvm_core::{Advisor, ContainerOrigin, ContainerRequest, Error, Placement};

use super::json::BuildNotes;
use crate::commands::container::{ContainerSettings, engine_advice};

/// Kind of the notice about the image that is made first, and its cost.
const CONTAINER_IMAGE: &str = "container_image";

/// Kind of the note that a container is the default, but not used in one.
const NOT_NESTED: &str = "container_not_nested";

/// What such a note says.
const NOT_NESTED_TEXT: &str = "apvm runs in a container itself, so it builds here";

/// The way out of a container that does not work. Only for trusted code
/// ([`system_advice`]).
const BUILD_HERE: &str = "Or use --no-container: it builds on this machine, with your permissions";

/// Where a build's commands run: the options `--container` and
/// `--no-container` of `apvm build` and `apvm wp install`, which has a help of
/// its own for both.
#[derive(Args, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildContainerArgs {
    /// Run the plugin's build commands in a throwaway container (Docker or
    /// Podman)
    ///
    /// The plugin is built with the lowest PHP it supports, and needs no PHP,
    /// Composer or npm on this system. Its npm/composer scripts cannot read
    /// your files, keys or token, and nothing of this system is mounted. They
    /// can reach the internet, your network and services on this machine, and
    /// the zip holds what they made: untrusted code still asks first (see
    /// `--trust-fork`).
    ///
    /// All other options work as without it. The first build makes an image,
    /// and tells what that costs before (`apvm container` shows and removes
    /// it). Cached apart from builds on this system; a cached one needs no
    /// Docker or Podman. A release is only downloaded, so it uses no container.
    /// Not where apvm runs in a container itself.
    ///
    /// Make it the default with `apvm config set container true` (recommended
    /// on Windows), and choose one of two engines with `apvm config set
    /// container-engine podman`.
    // `--no-container` names no conflict: clap reports it once.
    #[arg(long, conflicts_with = "no_container")]
    pub container: bool,

    /// Build on this system, though `container` is true in config
    #[arg(long)]
    pub no_container: bool,
}

/// Makes an advisor that recommends a container for a project, with the engine
/// the user chose: [`Advisor::recommend`], but in tests, which ask no engine of
/// this machine.
pub type Recommend = fn(&Project, Option<Kind>) -> Advisor;

/// Where a build runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placed {
    /// Asks the core for a container; `None`: on this system.
    pub request: Option<ContainerRequest>,
    /// Whether it runs on this system only because that is a container itself:
    /// told once it is known that there is something to build ([`tell`]).
    pub is_nested: bool,
}

impl BuildContainerArgs {
    /// What was typed: `None` without either option.
    pub fn asked(self) -> Option<bool> {
        (self.container || self.no_container).then_some(self.container)
    }

    /// Decide where the build runs: the option, else the config file, else this
    /// system. Asks no engine, leaves it to the core to refuse one that nobody
    /// knows (a release or a cached build needs none), and looks for a container
    /// around apvm only when that decides something.
    ///
    /// # Arguments
    ///
    /// * `settings` - The config file's
    /// * `is_inside` - Tells whether apvm runs in a container
    pub fn place(self, settings: &ContainerSettings, is_inside: impl FnOnce() -> bool) -> Placed {
        let asked = self.asked();
        let is_inside = asked.is_none() && settings.is_default && is_inside();
        let placement = Placement::choose(asked, settings.is_default, is_inside);
        let request = match placement {
            Placement::Container => Some(match settings.engine() {
                Ok(engine) => ContainerRequest::new().engine(engine),
                Err(_) => ContainerRequest::new().unknown_engine(),
            }),
            Placement::System | Placement::SystemInsideContainer => None,
        };
        Placed {
            request,
            is_nested: placement == Placement::SystemInsideContainer,
        }
    }

    /// What tells about a build on this system. It recommends a container only
    /// to who can use one and did not decline it: not after `--no-container`,
    /// not where apvm runs in a container, nor with an engine in the config
    /// file that nobody knows, which would stop such a build. Asks no engine.
    ///
    /// # Arguments
    ///
    /// * `placed` - Where the build runs ([`Self::place`]); in a container there
    ///   is nothing to tell
    /// * `project` - The project
    /// * `settings`, `is_inside` - As for [`Self::place`]
    /// * `recommend` - Makes the one that recommends a container
    pub fn advisor(
        self,
        placed: &Placed,
        project: &Project,
        settings: &ContainerSettings,
        is_inside: impl FnOnce() -> bool,
        recommend: Recommend,
    ) -> Advisor {
        let is_settled = self.no_container || placed.request.is_some() || placed.is_nested;
        match settings.engine() {
            Ok(engine) if !is_settled && !is_inside() => recommend(project, engine),
            _ => Advisor::warn_only(),
        }
    }
}

/// Tell what `event` means for the container of a build, if anything: that
/// there is none although it is the default, or the cost of its image. One
/// line, kept with its own kind too.
///
/// # Arguments
///
/// * `event` - The build's event
/// * `is_nested` - [`Placed::is_nested`]
/// * `told` - Keeps it for the document; `None`: nobody needs it
/// * `show` - Shows the line
pub fn tell(event: &BuildEvent, is_nested: bool, told: Option<&BuildNotes>, show: &dyn Fn(&str)) {
    let (kind, message, line) = match event {
        // The first moment that nobody can download a release any more
        BuildEvent::ReferenceResolved { resolved }
            if is_nested && !matches!(resolved.source, RefSource::Release(_)) =>
        {
            let line = format!("Note: {NOT_NESTED_TEXT}");
            (NOT_NESTED, NOT_NESTED_TEXT.to_string(), line)
        }
        BuildEvent::ContainerImage(cost) => {
            let text = image_text(cost);
            (CONTAINER_IMAGE, text.clone(), text)
        }
        _ => return,
    };
    if let Some(told) = told {
        told.add(kind, &message);
    }
    show(&line);
}

/// What making the image costs, before it is made.
///
/// # Arguments
///
/// * `cost` - The cost
fn image_text(cost: &Cost) -> String {
    format!(
        "Making the build image, once: {cost} by {} (apvm container clean removes it)",
        cost.engine
    )
}

/// What the user can do with apvm about a build that could not run in a
/// container, a line each: set another engine ([`engine_advice`]), build here
/// ([`system_advice`]).
///
/// # Arguments
///
/// * `error` - Why the build failed
pub fn advice(error: &Error) -> Vec<&'static str> {
    let engine = match error {
        Error::Container { error, .. } => engine_advice(error),
        _ => None,
    };
    engine.into_iter().chain(system_advice(error)).collect()
}

/// The way out of a build that could not run in a container: this system.
///
/// # Arguments
///
/// * `error` - Why the build failed
///
/// # Returns
///
/// `None` for any other failure, and whenever the code is not trusted: nobody
/// is sent from a container to a build of such code on this system.
fn system_advice(error: &Error) -> Option<&'static str> {
    let is_trusted = matches!(
        error,
        Error::Container {
            untrusted: false,
            ..
        }
    );
    is_trusted.then_some(BUILD_HERE)
}

/// The line of a build's summary: `  Container: PHP 7.4 (docker)`, or
/// `  Container: yes` when all came from the cache, which knows no more.
///
/// # Arguments
///
/// * `container` - What is known of the container; `None`: built on this system
///
/// # Returns
///
/// The line with its end; empty for a build on this system.
pub fn summary_line(container: Option<&ContainerOrigin>) -> String {
    match container {
        None => String::new(),
        Some(ContainerOrigin {
            php: Some(php),
            engine: Some(engine),
        }) => format!("  Container: PHP {php} ({engine})\n"),
        Some(_) => "  Container: yes\n".to_string(),
    }
}

#[cfg(test)]
mod tests;

//! Build system.
//!
//! This module provides the build infrastructure for APVM:
//!
//! - [`plugins`] - Project-specific builders (BackWPup, WP Rocket, Imagify, etc.)
//! - [`BuildRunner`] - Executes build commands and collects artifacts
//! - `container` - The same with the commands in a container
//! - [`BuildResult`] - Output from a build operation
//!
//! # Version Handling
//!
//! The [`plugins::VersionRequirement`] enum controls how version is handled:
//!
//! - [`plugins::VersionRequirement::Required`] - Build needs a version: the caller's, else the builder's default
//! - [`plugins::VersionRequirement::Embedded`] - Version must NOT be provided (will be ignored)
//! - [`plugins::VersionRequirement::Optional`] - Version can be provided or auto-detected
//!
//! # Version Detection
//!
//! The [`plugins`] module includes helpers for auto-detecting versions:
//!
//! - [`plugins::detect_wordpress_plugin_version`] - Parse PHP plugin headers
//! - [`plugins::detect_wordpress_readme_version`] - Parse readme.txt stable tag

pub(crate) mod container;
mod context;
pub mod fs;
mod php;
pub mod plugins;
pub mod progress;
mod result;
mod runner;
mod sources;
#[cfg(all(test, unix))]
pub(crate) mod stand_ins;

pub use context::BuildContext;
pub use php::{PhpDiffers, PhpVersion};
pub(crate) use php::{lowest_php, pinned_php};
pub use progress::{
    BuildEvent, BuildPhase, BuildStep, ClosureReporter, NullReporter, ProgressReporter, SystemBuild,
};
pub use result::{ArtifactOrigin, BuildResult, ProducedArtifact};
pub use runner::{BuildOutput, BuildRunner};

// Re-export version detection + override helpers for convenience
pub use plugins::{
    detect_wordpress_plugin_version, detect_wordpress_readme_version,
    rewrite_wordpress_plugin_version,
};

// Re-export VersionRequirement and VersionOverride for consumers
pub use plugins::{VersionOverride, VersionRequirement};

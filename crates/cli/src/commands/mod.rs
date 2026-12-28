//! CLI command implementations.
//!
//! Each subcommand is implemented in its own module and exported here.

mod build;
mod cache;
mod config;
mod container;
mod group;
mod info;
mod inventory;
pub mod json;
pub mod license;
pub mod list;
mod remote;
mod server;
mod site;
mod skill;
pub mod uninstall;
pub mod update;
pub mod wp;

pub use build::{BuildArgs, BuildSetup};
pub use cache::CacheArgs;
pub use config::ConfigArgs;
pub use container::{ContainerArgs, ContainerSettings, engine_named};
pub use group::GroupArgs;
pub use info::InfoArgs;
#[cfg(test)]
pub(crate) use inventory::Recorder;
pub use inventory::{
    Console, Failure, HINT, INTERNAL_ERROR, JsonProblem, Note, Terminal, error_document,
    json_document, show_failure, with_notices,
};
pub use license::LicenseArgs;
pub use server::ServerArgs;
pub use site::SiteArgs;
pub use skill::SkillArgs;
pub use wp::WpArgs;

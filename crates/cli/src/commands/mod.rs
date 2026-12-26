//! CLI command implementations.
//!
//! Each subcommand is implemented in its own module and exported here.

mod build;
mod cache;
mod config;
mod group;
mod info;
mod inventory;
pub mod json;
pub mod list;
mod remote;
mod server;
mod site;
mod skill;
pub mod uninstall;
pub mod update;
pub mod wp;

pub use build::BuildArgs;
pub use cache::CacheArgs;
pub use config::ConfigArgs;
pub use group::GroupArgs;
pub use info::InfoArgs;
#[cfg(test)]
pub(crate) use inventory::Recorder;
pub use inventory::{
    Console, Failure, INTERNAL_ERROR, JsonProblem, Terminal, error_document, json_document,
    show_failure,
};
pub use server::ServerArgs;
pub use site::SiteArgs;
pub use skill::SkillArgs;
pub use wp::WpArgs;

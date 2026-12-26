//! GitHub API integration.

pub mod client;
#[cfg(test)]
pub(crate) mod fake;
mod models;

pub use client::{GitHubClient, token_problem};
pub use models::{PullRequest, Release, ReleaseAsset, RepoMeta};

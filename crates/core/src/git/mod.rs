//! Git operations.

mod auth;
mod command;
mod local;
mod remote;
mod repository;
mod resolver;
#[cfg(test)]
pub(crate) mod testutil;
pub mod token;
mod workspace;

pub(crate) use command::tokio_command;
pub use command::{REPOSITORY_ENV_VARS, command, isolate};
pub use local::{
    LARGE_UNTRACKED_BYTES, LARGE_UNTRACKED_FILES, LocalRef, LocalRepo, LocalTrust, Overlay,
    OverlayStats, OverlayWarning, UntrustedReason, UntrustedRepo, safe_relative,
};
pub use remote::{RemoteGit, RemoteRefs};
pub use repository::Repository;
pub use resolver::{ForkInfo, RefResolver, RefSource, ResolvedRef, is_prerelease_tag};
pub(crate) use resolver::{expand_commit, expand_commit_with};
pub use token::{
    KNOWN_TOKEN_PREFIXES, ResolvedToken, TokenSource, is_valid_token_format, resolve_github_token,
};
pub use workspace::BuildWorkspace;

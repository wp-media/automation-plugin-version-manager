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

/// Whether `value` is a full commit SHA (object name): 40 (SHA-1) or 64
/// (SHA-256) ASCII hex digits, either case.
///
/// # Arguments
///
/// * `value` - The candidate
pub(crate) fn is_full_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod is_full_sha_tests {
    use super::is_full_sha;

    #[test]
    fn only_40_or_64_hex_digits_are_a_full_sha() {
        for yes in [
            "a".repeat(40),
            "A".repeat(40),
            "0f".repeat(32),
            "aB".repeat(20),
        ] {
            assert!(is_full_sha(&yes), "{yes}");
        }
        for no in [
            String::new(),
            "a".repeat(39),
            "a".repeat(41),
            "a".repeat(63),
            "a".repeat(65),
            "g".repeat(40),
            format!("{} ", "a".repeat(39)),
            "é".repeat(20),
            "HEAD".to_string(),
        ] {
            assert!(!is_full_sha(&no), "{no:?}");
        }
    }
}

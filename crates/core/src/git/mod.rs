//! Git operations.

mod auth;
mod command;
mod github_repo;
mod local;
pub(crate) mod private;
mod remote;
mod repository;
mod resolver;
mod scratch;
#[cfg(test)]
pub(crate) mod testutil;
pub mod token;
mod workspace;

#[cfg(test)]
pub(crate) use auth::credential;
pub(crate) use auth::{redact_credentials, redact_credentials_in_tail};
pub(crate) use command::tokio_command;
pub use command::{REPOSITORY_ENV_VARS, command, isolate};
pub use github_repo::{GitHubRepo, InvalidGitHubRepo};
pub(crate) use local::is_ref_name;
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

/// The most characters of a typed git reference that messages show. git
/// allows longer names, but real branch and tag names are far shorter, so
/// they show whole while a flood is cut.
pub const MAX_SHOWN_REF_CHARS: usize = 256;

/// A typed git reference for messages: cut to [`MAX_SHOWN_REF_CHARS`]
/// characters (`…` marks a cut), then escaped
/// ([`apvm_sites::printable_clipped_to`]), so it cannot drive the terminal
/// or flood a line. git refuses ASCII control characters in reference
/// names; other control and invisible characters (C1 such as U+0085,
/// U+200E, U+202E) are valid there and escaped here on purpose.
///
/// # Arguments
///
/// * `reference` - The reference as typed, of any length
pub fn shown_ref(reference: &str) -> String {
    apvm_sites::printable_clipped_to(reference, MAX_SHOWN_REF_CHARS)
}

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
mod shown_ref_tests {
    use super::*;

    #[test]
    fn shown_ref_keeps_valid_refs_and_cuts_and_escapes_others() {
        assert_eq!(shown_ref("feature/x-1.2"), "feature/x-1.2");
        let long_valid = "b".repeat(MAX_SHOWN_REF_CHARS);
        assert_eq!(shown_ref(&long_valid), long_valid);
        assert_eq!(shown_ref("dev\u{1b}[31mX"), "dev\\u{1b}[31mX");
        let flood = "b".repeat(5_000);
        assert_eq!(shown_ref(&flood), format!("{long_valid}…"));
    }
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

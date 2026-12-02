//! Token authentication for git over HTTPS that never exposes the token.
//!
//! The token never goes into a URL, a command argument (world-readable through
//! `ps`) or a file (`.git/config`, a credential store). It reaches git only
//! through the environment of the one command that needs it, as configuration
//! passed by `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>`
//! (git ≥ 2.31; an older git ignores them and the request fails
//! unauthenticated):
//!
//! - `http.<scheme>://<host>[:<port>]/.extraheader` =
//!   `Authorization: Basic <base64(x-access-token:<token>)>`, the header
//!   `actions/checkout` uses. Git matches it against the URL it really
//!   requests, after any `url.*.insteadOf` rewrite, so a rewrite to another
//!   host never receives it.
//! - `credential.helper` = empty, which clears the helper list: no configured
//!   helper is asked for, or offered, a credential.
//! - `GIT_TERMINAL_PROMPT=0` and an empty `GIT_ASKPASS` (which also hides
//!   `core.askPass` and `SSH_ASKPASS`): a rejected token fails at once instead
//!   of prompting on the terminal or in a GUI.
//!
//! A process's environment is readable only by its own user and root. Git
//! passes it on to the hooks and programs it runs, which are the user's own
//! configuration; apvm's build commands are separate processes that never see
//! it.
//!
//! Configuration a caller already passes through `GIT_CONFIG_COUNT` (e.g. CI
//! injecting an `insteadOf` rewrite) is kept: these entries are appended after
//! it, so they win over it. `git -c` options of a parent git
//! (`GIT_CONFIG_PARAMETERS`) are read after all of them and can still
//! override them.

use std::ffi::OsStr;

use crate::error::{Error, Result};

/// User name GitHub accepts with every token type for git over HTTPS.
const TOKEN_USER: &str = "x-access-token";

/// What a secret is replaced with in messages.
const REDACTED: &str = "[REDACTED]";

/// Environment variable holding the number of `GIT_CONFIG_KEY_<n>` pairs.
const CONFIG_COUNT: &str = "GIT_CONFIG_COUNT";

/// Highest count git accepts in `GIT_CONFIG_COUNT` (larger: "too many
/// entries").
const MAX_CONFIG_COUNT: u64 = i32::MAX as u64;

/// The environment that authenticates one git command with a token.
///
/// Deliberately not `Debug`: it holds the secret.
pub(crate) struct TokenAuth {
    /// Variables to set on the git command, in order.
    env: Vec<(String, String)>,
    /// The base64 credential and the token, longest first so neither is
    /// left half-replaced: never allowed in a message.
    secrets: [String; 2],
}

impl TokenAuth {
    /// The authentication for git operations on `url`, appended to the
    /// `GIT_CONFIG_COUNT` entries of this process's environment.
    ///
    /// # Arguments
    ///
    /// * `url` - The remote's `https://` URL
    /// * `token` - GitHub token
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `url` is not `https://` with a host, or this
    /// process's `GIT_CONFIG_COUNT` is not a count git accepts.
    pub(crate) fn for_https_url(url: &str, token: &str) -> Result<Self> {
        let scope = https_scope(url).ok_or_else(|| {
            Error::Git("Token authentication requires an HTTPS URL with a host".to_string())
        })?;
        Self::new(&scope, token, std::env::var_os(CONFIG_COUNT).as_deref())
    }

    /// The authentication sending `token` to URLs under `scope` (pure).
    ///
    /// # Arguments
    ///
    /// * `scope` - URL prefix the header is limited to, e.g.
    ///   `https://github.com/`
    /// * `token` - GitHub token
    /// * `parent_count` - The inherited `GIT_CONFIG_COUNT`, if any; these
    ///   entries are numbered after it
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `parent_count` is not a count git accepts.
    pub(crate) fn new(scope: &str, token: &str, parent_count: Option<&OsStr>) -> Result<Self> {
        let first = parse_config_count(parent_count)?;
        let credential = credential(token);
        let entries = [
            (
                format!("http.{scope}.extraheader"),
                format!("Authorization: Basic {credential}"),
            ),
            ("credential.helper".to_string(), String::new()),
        ];
        Ok(Self {
            env: config_env(first, entries),
            secrets: [credential, token.to_string()],
        })
    }

    /// Sets the authentication on `cmd`, which must run git.
    ///
    /// # Returns
    ///
    /// `cmd`, for chaining.
    pub(crate) fn apply<'c>(
        &self,
        cmd: &'c mut tokio::process::Command,
    ) -> &'c mut tokio::process::Command {
        cmd.envs(self.env.iter().map(|(k, v)| (k, v)))
    }

    /// The variables [`apply`](Self::apply) sets, in order.
    #[cfg(test)]
    pub(crate) fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// Replaces the token and its base64 credential in `text` with
    /// `[REDACTED]` (an empty token is left alone).
    pub(crate) fn redact(&self, text: &str) -> String {
        redact_secrets(text, &self.secrets)
    }

    /// [`redact`](Self::redact) applied to an [`Error::Git`] message, plus
    /// [`with_rejection_hint`]; other errors never carry git output and pass
    /// unchanged.
    pub(crate) fn redact_error(&self, err: Error) -> Error {
        match err {
            Error::Git(msg) => Error::Git(with_rejection_hint(self.redact(&msg))),
            other => other,
        }
    }
}

/// Git's message when the server refused the token: with prompts disabled
/// and no helper, git cannot ask for another credential.
const PROMPT_REFUSED: &str = "terminal prompts disabled";

/// `text` with a hint appended when it shows the server refused the token
/// (git then only says it could not prompt for a user name).
pub(crate) fn with_rejection_hint(text: String) -> String {
    if !text.contains(PROMPT_REFUSED) {
        return text;
    }
    format!(
        "{}\nhint: the GitHub token was rejected (invalid or expired)",
        text.trim_end()
    )
}

/// Replaces `token` and its base64 credential in `text` with `[REDACTED]`
/// (an empty token is left alone, never spliced between every char).
pub(crate) fn redact_token(text: &str, token: &str) -> String {
    // The credential is always longer than the token: replace it first.
    redact_secrets(text, &[credential(token), token.to_string()])
}

/// Replaces each non-empty secret of `secrets` in `text` with `[REDACTED]`.
fn redact_secrets(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_string(), |acc, secret| {
            acc.replace(secret, REDACTED)
        })
}

/// The Basic credential for `token`: `base64(x-access-token:<token>)`.
pub(crate) fn credential(token: &str) -> String {
    base64(format!("{TOKEN_USER}:{token}").as_bytes())
}

/// The `scheme://host[:port]/` prefix of an `https://` URL, without user
/// info, path, query or fragment: what the auth header is limited to.
///
/// # Returns
///
/// `None` for a non-`https://` URL or one without a host.
pub(crate) fn https_scope(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // User info ends at the authority's last `@`.
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(format!("https://{host}/"))
}

/// Parses an inherited `GIT_CONFIG_COUNT` as git does: unset or empty is 0,
/// surrounding whitespace is ignored.
///
/// # Errors
///
/// [`Error::Git`] when it is not a number from 0 to `i32::MAX - 2` (two
/// entries are added to it).
fn parse_config_count(raw: Option<&OsStr>) -> Result<u64> {
    let Some(raw) = raw else { return Ok(0) };
    let invalid = || {
        Error::Git(format!(
            "{CONFIG_COUNT} in the environment is not a valid count"
        ))
    };
    let text = raw.to_str().ok_or_else(invalid)?.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let count: u64 = text.parse().map_err(|_| invalid())?;
    if count > MAX_CONFIG_COUNT - 2 {
        return Err(invalid());
    }
    Ok(count)
}

/// The `GIT_CONFIG_*` variables adding `entries` after the first `first`.
///
/// # Arguments
///
/// * `first` - Index of the first new pair (the inherited count)
/// * `entries` - `(key, value)` pairs, in order
///
/// # Returns
///
/// The variables, with prompts disabled (see the module docs).
fn config_env<const N: usize>(first: u64, entries: [(String, String); N]) -> Vec<(String, String)> {
    let mut env = vec![(CONFIG_COUNT.to_string(), (first + N as u64).to_string())];
    for (index, (key, value)) in (first..).zip(entries) {
        env.push((format!("GIT_CONFIG_KEY_{index}"), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}"), value));
    }
    env.push(("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()));
    env.push(("GIT_ASKPASS".to_string(), String::new()));
    env
}

/// Standard base64 (RFC 4648 §4, padded) of `input`.
fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let group = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        // A chunk of n bytes yields n + 1 symbols, padded to 4 with `=`.
        for i in 0..4 {
            if i <= chunk.len() {
                let sextet = (group >> (18 - 6 * i)) & 0x3f;
                out.push(char::from(ALPHABET[sextet as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "ghp_TESTTOKEN_must_never_leak";

    /// The value of `key` in `auth`'s environment.
    fn env_value<'a>(auth: &'a TokenAuth, key: &str) -> Option<&'a str> {
        auth.env()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected, "{input:?}");
        }
        // High bytes and the last two alphabet symbols.
        assert_eq!(base64(&[0xfb, 0xff, 0xfe]), "+//+");
    }

    #[test]
    fn credential_is_base64_of_the_github_user_and_token() {
        // `printf 'x-access-token:abc' | base64`
        assert_eq!(credential("abc"), "eC1hY2Nlc3MtdG9rZW46YWJj");
    }

    #[test]
    fn https_scope_keeps_only_scheme_host_and_port() {
        for (url, scope) in [
            ("https://github.com/o/r.git", "https://github.com/"),
            ("https://github.com", "https://github.com/"),
            ("https://user@github.com/o/r", "https://github.com/"),
            (
                "https://u:p@w@ghe.example:8443/o/r",
                "https://ghe.example:8443/",
            ),
            ("https://[::1]:8443/o/r", "https://[::1]:8443/"),
            ("https://h?x=1", "https://h/"),
            ("https://h#frag", "https://h/"),
        ] {
            assert_eq!(https_scope(url).as_deref(), Some(scope), "{url}");
        }
    }

    #[test]
    fn https_scope_rejects_other_schemes_and_missing_hosts() {
        for url in [
            "http://github.com/o/r",
            "HTTPS://github.com/o/r",
            "git@github.com:o/r.git",
            "file:///tmp/r",
            "https://",
            "https:///o/r",
            "https://user@/o/r",
            "https://a b/o/r",
            "https://h\n/o/r",
        ] {
            assert_eq!(https_scope(url), None, "{url:?}");
        }
    }

    #[test]
    fn env_carries_the_header_scoped_to_the_host_and_clears_helpers() {
        let auth = TokenAuth::new("https://github.com/", TOKEN, None).unwrap();
        let header = format!("Authorization: Basic {}", credential(TOKEN));
        let expected: Vec<(String, String)> = [
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader"),
            ("GIT_CONFIG_VALUE_0", header.as_str()),
            ("GIT_CONFIG_KEY_1", "credential.helper"),
            ("GIT_CONFIG_VALUE_1", ""),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_ASKPASS", ""),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
        assert_eq!(auth.env(), expected.as_slice());
    }

    #[test]
    fn env_never_holds_the_raw_token() {
        let auth = TokenAuth::new("https://github.com/", TOKEN, None).unwrap();
        for (key, value) in auth.env() {
            assert!(!key.contains(TOKEN) && !value.contains(TOKEN), "{key}");
        }
    }

    #[test]
    fn inherited_config_entries_are_kept_and_followed() {
        let auth = TokenAuth::new("https://h/", TOKEN, Some(OsStr::new(" 3 "))).unwrap();
        assert_eq!(env_value(&auth, "GIT_CONFIG_COUNT"), Some("5"));
        assert_eq!(
            env_value(&auth, "GIT_CONFIG_KEY_3"),
            Some("http.https://h/.extraheader")
        );
        assert_eq!(
            env_value(&auth, "GIT_CONFIG_KEY_4"),
            Some("credential.helper")
        );
        // The caller's own pairs 0..3 are not touched.
        assert_eq!(env_value(&auth, "GIT_CONFIG_KEY_0"), None);

        let empty = TokenAuth::new("https://h/", TOKEN, Some(OsStr::new(""))).unwrap();
        assert_eq!(env_value(&empty, "GIT_CONFIG_COUNT"), Some("2"));
    }

    #[test]
    fn an_inherited_count_git_would_reject_is_an_error() {
        let max_ok = (MAX_CONFIG_COUNT - 2).to_string();
        assert!(TokenAuth::new("https://h/", TOKEN, Some(OsStr::new(&max_ok))).is_ok());
        let too_big = (MAX_CONFIG_COUNT - 1).to_string();
        for raw in ["abc", "10a", "-1", "1.5", too_big.as_str()] {
            let err = TokenAuth::new("https://h/", TOKEN, Some(OsStr::new(raw)))
                .err()
                .expect("must fail");
            assert!(err.to_string().contains("GIT_CONFIG_COUNT"), "{raw}: {err}");
        }
    }

    #[test]
    fn for_https_url_rejects_urls_without_scope() {
        for url in ["git@github.com:o/r.git", "https:///o/r"] {
            let err = TokenAuth::for_https_url(url, TOKEN)
                .err()
                .expect("must fail");
            assert!(
                err.to_string().contains("requires an HTTPS URL"),
                "{url}: {err}"
            );
        }
    }

    #[test]
    fn redact_hides_the_raw_and_base64_token() {
        let auth = TokenAuth::new("https://h/", TOKEN, None).unwrap();
        let text = format!("a {TOKEN} b Basic {} c {TOKEN}", credential(TOKEN));
        assert_eq!(
            auth.redact(&text),
            "a [REDACTED] b Basic [REDACTED] c [REDACTED]"
        );
    }

    #[test]
    fn redact_leaves_text_alone_for_an_empty_token() {
        // An empty token must not splice `[REDACTED]` between every char.
        let auth = TokenAuth::new("https://h/", "", None).unwrap();
        assert_eq!(auth.redact("abc"), "abc");
    }

    #[test]
    fn redact_error_cleans_git_errors_only() {
        let auth = TokenAuth::new("https://h/", TOKEN, None).unwrap();
        let redacted = auth.redact_error(Error::Git(format!("a {TOKEN} b")));
        assert_eq!(redacted.to_string(), "Git error: a [REDACTED] b");

        let other = auth.redact_error(Error::RepositoryNotFound("/x".into()));
        assert!(matches!(other, Error::RepositoryNotFound(_)), "{other}");
    }

    #[test]
    fn a_refused_token_gets_a_hint_other_errors_do_not() {
        let refused = "fatal: could not read Username for 'https://h': terminal prompts disabled\n";
        assert_eq!(
            with_rejection_hint(refused.to_string()),
            "fatal: could not read Username for 'https://h': terminal prompts disabled\n\
             hint: the GitHub token was rejected (invalid or expired)"
        );
        let other = "fatal: repository not found\n";
        assert_eq!(with_rejection_hint(other.to_string()), other);

        let auth = TokenAuth::new("https://h/", TOKEN, None).unwrap();
        let err = auth.redact_error(Error::Git(refused.to_string()));
        assert!(err.to_string().ends_with("(invalid or expired)"), "{err}");
    }

    #[tokio::test]
    async fn apply_sets_the_environment_and_no_argument() {
        let auth = TokenAuth::new("https://h/", TOKEN, None).unwrap();
        let mut cmd = crate::git::tokio_command();
        auth.apply(&mut cmd);
        let std = cmd.as_std();
        assert_eq!(std.get_args().count(), 0);
        for (key, value) in auth.env() {
            let set = std
                .get_envs()
                .find(|(k, _)| *k == OsStr::new(key))
                .and_then(|(_, v)| v);
            assert_eq!(set, Some(OsStr::new(value)), "{key}");
        }
    }
}

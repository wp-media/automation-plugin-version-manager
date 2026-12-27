//! Token authentication for git over HTTPS that never exposes the token.
//!
//! The token never goes into a URL, a command argument (world-readable through
//! `ps`) or a file (`.git/config`, a credential store). It reaches git only
//! through the environment of the one command that needs it, as configuration
//! passed by `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>`.
//! Git ≥ 2.31 reads them; an older git would ignore them, so
//! [`TokenAuth::for_https_url`] probes the system git once and refuses to run
//! authenticated operations on an older one.
//!
//! - `http.<scheme>://<host>[:<port>]/.extraheader` =
//!   `Authorization: Basic <base64(x-access-token:<token>)>`, the header
//!   `actions/checkout` uses. Git matches it against the URL it first
//!   requests, after any `url.*.insteadOf` rewrite, so a rewrite to another
//!   host does not receive it.
//! - `http.<same scope>.followRedirects` = `false`: git would otherwise follow
//!   the first request's redirect and keep sending the header to the new
//!   host. A redirected remote (e.g. a renamed repository) then fails instead.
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

/// The fewest characters of a value that [`redact_credentials`] hides: no
/// real credential is shorter, and hiding `1` or `test` would ruin the text.
const MIN_CREDENTIAL_CHARS: usize = 8;

/// Environment variable holding the number of `GIT_CONFIG_KEY_<n>` pairs.
const CONFIG_COUNT: &str = "GIT_CONFIG_COUNT";

/// Highest count git accepts in `GIT_CONFIG_COUNT` (larger: "too many
/// entries").
const MAX_CONFIG_COUNT: u64 = i32::MAX as u64;

/// Config key the support probe sets through `GIT_CONFIG_COUNT`.
const PROBE_KEY: &str = "apvm.probe";

/// The refusal for a git that ignores `GIT_CONFIG_COUNT`.
const OLD_GIT: &str = "Private repositories need git >= 2.31: the installed git ignores \
                       GIT_CONFIG_COUNT, through which apvm passes the GitHub token";

/// Whether the system git reads `GIT_CONFIG_COUNT`, probed once per process.
static CONFIG_ENV_SUPPORT: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();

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
    /// `GIT_CONFIG_COUNT` entries of this process's environment, after
    /// checking (once per process) that the system git reads them.
    ///
    /// # Arguments
    ///
    /// * `url` - The remote's `https://` URL
    /// * `token` - GitHub token
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when `url` is not `https://` with a host, this
    /// process's `GIT_CONFIG_COUNT` is not a count git accepts, git cannot be
    /// started, or it is older than 2.31.
    pub(crate) async fn for_https_url(url: &str, token: &str) -> Result<Self> {
        let scope = https_scope(url).ok_or_else(|| {
            Error::Git("Token authentication requires an HTTPS URL with a host".to_string())
        })?;
        let auth = Self::new(&scope, token, std::env::var_os(CONFIG_COUNT).as_deref())?;
        ensure_git_reads_config_env().await?;
        Ok(auth)
    }

    /// The authentication sending `token` to URLs under `scope` (pure).
    ///
    /// # Arguments
    ///
    /// * `scope` - URL prefix the header (and the redirect ban) applies to, e.g.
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
            (format!("http.{scope}.followRedirects"), "false".to_string()),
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

/// [`redact_token`] for several credentials, also inside other base64
/// ([`inside_base64`]): what a program that had them printed, made fit for
/// messages and logs. Cut a text only after this: a credential cut short is
/// not found (but see [`redact_credentials_in_tail`]).
///
/// # Arguments
///
/// * `text` - What was printed
/// * `credentials` - The credentials, in any order; spaces around one do not
///   count, and one shorter than [`MIN_CREDENTIAL_CHARS`] is left alone
pub(crate) fn redact_credentials(text: &str, credentials: &[String]) -> String {
    let mut credentials: Vec<&str> = worth_hiding(credentials).collect();
    // Longest first: one that holds another (`COMPOSER_AUTH` often has the
    // GitHub token) would no longer be found once the other is replaced.
    credentials.sort_by_key(|credential| std::cmp::Reverse(credential.len()));
    credentials
        .iter()
        .fold(text.to_string(), |text, credential| {
            // The base64 of the credential alone first: it is longer.
            redact_secrets(&redact_token(&text, credential), &inside_base64(credential))
        })
}

/// [`redact_credentials`] for a text whose start was cut off: also removes
/// the rest of a credential that was cut in two there.
///
/// # Arguments
///
/// * `text` - The end of what was printed
/// * `credentials` - As for `redact_credentials`
pub(crate) fn redact_credentials_in_tail(text: &str, credentials: &[String]) -> String {
    // What decoding leaves of a character that was cut in two.
    let text = text.trim_start_matches(char::REPLACEMENT_CHARACTER);
    let rest = worth_hiding(credentials)
        .flat_map(|secret| {
            let [a, b, c] = inside_base64(secret);
            [secret.to_string(), credential(secret), a, b, c]
        })
        .map(|secret| leading_rest(text, &secret))
        .max()
        .unwrap_or_default();
    redact_credentials(&text[rest..], credentials)
}

/// The length of the longest end of `secret` (all of it included) that
/// `text` starts with; 0 for none.
fn leading_rest(text: &str, secret: &str) -> usize {
    secret
        .char_indices()
        .map(|(start, _)| &secret[start..])
        .find(|rest| text.starts_with(rest))
        .map_or(0, str::len)
}

/// Those of `credentials` that [`redact_credentials`] hides, without the
/// spaces around them.
fn worth_hiding(credentials: &[String]) -> impl Iterator<Item = &str> {
    credentials
        .iter()
        .map(|credential| credential.trim())
        .filter(|credential| credential.chars().count() >= MIN_CREDENTIAL_CHARS)
}

/// What the base64 of any text with `secret` in it contains, such as the
/// `Authorization: Basic …` of `curl -v -u me:<secret>`.
///
/// Base64 turns each 3 bytes into 4 symbols, so the symbols of `secret` depend
/// only on where in such a group it starts: one result per case, of the groups
/// that `secret` fills alone. At most 2 of its bytes on either side share a
/// group with other text, and stay as they are.
fn inside_base64(secret: &str) -> [String; 3] {
    [0, 1, 2].map(|shared| {
        let rest = secret.as_bytes().get(shared..).unwrap_or_default();
        base64(&rest[..rest.len() - rest.len() % 3])
    })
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
/// info, path, query or fragment: what the auth config is scoped to.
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

/// Parses an inherited `GIT_CONFIG_COUNT` exactly as git does (C `strtoul`,
/// base 10, nothing after the digits): unset or empty is 0; leading
/// whitespace and a `+` are allowed, trailing characters are not, and a
/// negative value other than `-0` is out of range.
///
/// # Errors
///
/// [`Error::Git`] when git would reject it, or it is above `i32::MAX - 3`
/// (three entries are added to it).
fn parse_config_count(raw: Option<&OsStr>) -> Result<u64> {
    let invalid = || {
        Error::Git(format!(
            "{CONFIG_COUNT} in the environment is not a valid count"
        ))
    };
    let Some(raw) = raw else { return Ok(0) };
    let text = raw.to_str().ok_or_else(invalid)?;
    if text.is_empty() {
        return Ok(0);
    }
    // C `isspace`: space, \t, \n, \v, \f, \r.
    let text = text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let count: u64 = digits.parse().map_err(|_| invalid())?;
    if (negative && count != 0) || count > MAX_CONFIG_COUNT - 3 {
        return Err(invalid());
    }
    Ok(count)
}

/// Fails unless the system git reads `GIT_CONFIG_COUNT` (git ≥ 2.31); the
/// probe runs once per process and only a conclusive answer is remembered
/// (a probe that failed for another reason runs again next time).
///
/// # Errors
///
/// [`Error::Git`] when git cannot be started or is too old.
async fn ensure_git_reads_config_env() -> Result<()> {
    let supported = *CONFIG_ENV_SUPPORT.get_or_try_init(probe_config_env).await?;
    if supported {
        return Ok(());
    }
    Err(Error::Git(OLD_GIT.to_string()))
}

/// Runs `git config --get apvm.probe` with that key set through
/// `GIT_CONFIG_COUNT` (outside any repository).
///
/// # Errors
///
/// [`Error::Git`] when git cannot be started or the probe is inconclusive
/// (see [`probe_verdict`]).
async fn probe_config_env() -> Result<bool> {
    let mut cmd = super::tokio_command();
    cmd.args(["config", "--get", PROBE_KEY])
        .env(CONFIG_COUNT, "1")
        .env("GIT_CONFIG_KEY_0", PROBE_KEY)
        .env("GIT_CONFIG_VALUE_0", "1")
        .current_dir(std::env::temp_dir());
    let output = crate::process::output(&mut cmd)
        .await
        .map_err(|e| Error::Git(format!("Failed to execute git: {e}")))?;
    probe_verdict(output.status.code(), &output.stdout, &output.stderr)
}

/// Reads the probe's outcome: exit 0 printing `1` means git read the
/// `GIT_CONFIG_COUNT` pair; exit 1 with no output means the key is unset, so
/// git ignored the variables (git < 2.31).
///
/// # Arguments
///
/// * `code` - The probe's exit code (`None`: killed by a signal)
/// * `stdout`, `stderr` - Its output
///
/// # Errors
///
/// [`Error::Git`] with git's stderr (escaped) for any other outcome, e.g. a
/// broken `~/.gitconfig` (exit 128): no conclusion about the version.
fn probe_verdict(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<bool> {
    let stdout = stdout.trim_ascii();
    match code {
        Some(0) if stdout == b"1" => Ok(true),
        Some(1) if stdout.is_empty() => Ok(false),
        _ => {
            let status = code.map_or_else(|| "a signal".to_string(), |c| format!("exit {c}"));
            let stderr = String::from_utf8_lossy(stderr);
            Err(Error::Git(format!(
                "Could not check whether git reads GIT_CONFIG_COUNT ({status}): {}",
                stderr.trim().escape_debug()
            )))
        }
    }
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
            ("GIT_CONFIG_COUNT", "3"),
            ("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader"),
            ("GIT_CONFIG_VALUE_0", header.as_str()),
            (
                "GIT_CONFIG_KEY_1",
                "http.https://github.com/.followRedirects",
            ),
            ("GIT_CONFIG_VALUE_1", "false"),
            ("GIT_CONFIG_KEY_2", "credential.helper"),
            ("GIT_CONFIG_VALUE_2", ""),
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
        let auth = TokenAuth::new("https://h/", TOKEN, Some(OsStr::new("3"))).unwrap();
        assert_eq!(env_value(&auth, "GIT_CONFIG_COUNT"), Some("6"));
        assert_eq!(
            env_value(&auth, "GIT_CONFIG_KEY_3"),
            Some("http.https://h/.extraheader")
        );
        assert_eq!(
            env_value(&auth, "GIT_CONFIG_KEY_4"),
            Some("http.https://h/.followRedirects")
        );
        assert_eq!(
            env_value(&auth, "GIT_CONFIG_KEY_5"),
            Some("credential.helper")
        );
        // The caller's own pairs 0..3 are not touched.
        assert_eq!(env_value(&auth, "GIT_CONFIG_KEY_0"), None);
    }

    #[test]
    fn inherited_counts_parse_exactly_as_git_does() {
        // Each case was checked against git 2.53 (`GIT_CONFIG_COUNT=<raw> git
        // config --get x.y`).
        let max_ok = (MAX_CONFIG_COUNT - 3).to_string();
        for (raw, count) in [
            ("", 0),
            ("0", 0),
            ("-0", 0),
            ("01", 1),
            ("+1", 1),
            (" 1", 1),
            ("\t\n1", 1),
            (max_ok.as_str(), MAX_CONFIG_COUNT - 3),
        ] {
            assert_eq!(
                parse_config_count(Some(OsStr::new(raw))).unwrap(),
                count,
                "{raw:?}"
            );
        }
        assert_eq!(parse_config_count(None).unwrap(), 0);
    }

    #[test]
    fn an_inherited_count_git_would_reject_is_an_error() {
        let too_big = (MAX_CONFIG_COUNT - 2).to_string();
        for raw in [
            "abc",
            "10a",
            "1 ",
            "  ",
            "+",
            "-1",
            "1.5",
            "0x1",
            too_big.as_str(),
        ] {
            let err = TokenAuth::new("https://h/", TOKEN, Some(OsStr::new(raw)))
                .err()
                .expect("must fail");
            assert!(
                err.to_string().contains("GIT_CONFIG_COUNT"),
                "{raw:?}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn for_https_url_rejects_urls_without_scope() {
        for url in ["git@github.com:o/r.git", "https:///o/r"] {
            let err = TokenAuth::for_https_url(url, TOKEN)
                .await
                .err()
                .expect("must fail");
            assert!(
                err.to_string().contains("requires an HTTPS URL"),
                "{url}: {err}"
            );
        }
    }

    #[test]
    fn the_probe_concludes_only_on_a_clear_answer() {
        assert!(probe_verdict(Some(0), b"1\n", b"").unwrap());
        // git < 2.31: the key is unset, `config --get` exits 1 silently.
        assert!(!probe_verdict(Some(1), b"", b"").unwrap());
    }

    #[test]
    fn an_inconclusive_probe_is_an_error_with_escaped_stderr() {
        // A broken ~/.gitconfig: exit 128, nothing about the version.
        let err = probe_verdict(Some(128), b"", b"fatal: bad config line 1\x1b[0m\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("(exit 128): fatal: bad config line 1\\u{1b}[0m"),
            "{err}"
        );
        for (code, stdout) in [
            (Some(0), &b""[..]),
            (Some(0), b"0\n"),
            (Some(1), b"x"),
            (None, b""),
        ] {
            assert!(
                probe_verdict(code, stdout, b"").is_err(),
                "{code:?} {stdout:?}"
            );
        }
        assert!(
            probe_verdict(None, b"", b"")
                .unwrap_err()
                .to_string()
                .contains("a signal")
        );
    }

    #[tokio::test]
    async fn the_installed_git_reads_config_env_and_the_refusal_names_the_minimum() {
        // The test machines run git >= 2.31; the refusal is what older git gets.
        ensure_git_reads_config_env().await.unwrap();
        assert!(
            TokenAuth::for_https_url("https://h/o/r", TOKEN)
                .await
                .is_ok()
        );
        assert!(OLD_GIT.contains("git >= 2.31"), "{OLD_GIT}");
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
    fn redact_credentials_hides_each_in_both_forms() {
        let other = "npm_FAKEFAKE";
        let credentials = [format!(" {TOKEN}\n"), other.to_string()];
        let text = format!("{other} {TOKEN}, {} {}", credential(TOKEN), &TOKEN[1..]);
        assert_eq!(
            redact_credentials(&text, &credentials),
            format!("[REDACTED] [REDACTED], [REDACTED] {}", &TOKEN[1..])
        );
    }

    #[test]
    fn redact_credentials_hides_one_that_holds_another_whole() {
        let auth = format!(r#"{{"github-oauth":{{"h":"{TOKEN}"}},"bearer":{{"p":"FAKEFAKE"}}}}"#);
        for credentials in [
            [TOKEN.to_string(), auth.clone()],
            [auth.clone(), TOKEN.into()],
        ] {
            let clean = redact_credentials(&format!("{auth} {TOKEN}"), &credentials);
            assert_eq!(clean, "[REDACTED] [REDACTED]");
        }
    }

    #[test]
    fn redact_credentials_hides_one_encoded_together_with_other_text() {
        for user in ["", "m", "me", "wp-media"] {
            for after in ["", "\n", ":x", "::x"] {
                let sent = base64(format!("{user}:{TOKEN}{after}").as_bytes());
                let clean = redact_credentials(&format!("Basic {sent}."), &[TOKEN.into()]);
                let (before, rest) = clean.split_once("[REDACTED]").expect("hidden");
                // What is left encodes the text around, and 2 bytes of the token
                // at most on each side.
                assert!(sent.starts_with(&before["Basic ".len()..]), "{clean}");
                assert!(before.len() - "Basic ".len() <= (user.len() + 3).div_ceil(3) * 4);
                assert!(
                    rest.len() - 1 <= (after.len() + 2).div_ceil(3) * 4,
                    "{clean}"
                );
            }
        }
        // The user alone is no secret.
        let user = base64(b"wp-media:");
        assert_eq!(redact_credentials(&user, &[TOKEN.into()]), user);
    }

    /// Wherever the start of a text was cut off, nothing of a credential is
    /// left of it, in any form it is found in when whole.
    #[test]
    fn redact_credentials_in_tail_hides_one_cut_in_two() {
        let holds_it = format!(r#"{{"h": "{TOKEN}", "p": "pässwörd-é"}}"#);
        let credentials = [TOKEN.to_string(), holds_it.clone(), "pässwörd-é".into()];
        let [inside, ..] = inside_base64(TOKEN);
        for secret in [TOKEN, &holds_it, &credential(TOKEN), &inside, "pässwörd-é"] {
            let printed = format!("{secret} failed {TOKEN}");
            for cut in 0..=secret.len() {
                let tail = String::from_utf8_lossy(&printed.as_bytes()[cut..]);
                let clean = redact_credentials_in_tail(&tail, &credentials);
                assert_eq!(clean, " failed [REDACTED]", "{secret} cut at {cut}");
            }
        }
    }

    #[test]
    fn redact_credentials_in_tail_leaves_ordinary_text_alone() {
        let text = "npm ERR! 1 test failed: a.b.c.d";
        for credentials in [vec![], vec!["test".into()], vec![TOKEN.to_string()]] {
            assert_eq!(redact_credentials_in_tail(text, &credentials), text);
        }
        assert_eq!(redact_credentials_in_tail("", &[TOKEN.into()]), "");
    }

    #[test]
    fn redact_credentials_leaves_ordinary_text_alone() {
        let text = "npm ERR! 1 test failed: a.b.c.d";
        let short = ["", " ", "1", "test", "a.b.c.d"].map(String::from);
        assert_eq!(redact_credentials(text, &short), text);
        assert_eq!(redact_credentials(text, &[]), text);
        // The shortest that counts.
        let clean = redact_credentials("a.b.c.d. x", &["a.b.c.d.".into()]);
        assert_eq!(clean, "[REDACTED] x");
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

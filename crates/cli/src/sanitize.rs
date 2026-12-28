//! Input sanitization for CLI configuration values.
//!
//! Ensures user-provided values are safe and normalized before being stored
//! in the configuration file. Each config key has its own validation rules.

use std::path::{Path, PathBuf};

use apvm_config::ConfigKey;
use apvm_core::git::{KNOWN_TOKEN_PREFIXES, is_valid_token_format};
use apvm_core::github::token_problem;

use crate::commands::engine_named;
use crate::usual_path;

/// Result of sanitizing a config value.
#[derive(Debug)]
pub enum SanitizeResult {
    /// Value accepted (possibly transformed) with the clean value.
    Ok(String),
    /// Value accepted but the user should be warned about something.
    Warning { value: String, message: String },
    /// Value rejected with an error explanation.
    Error(String),
}

/// Sanitize a config value based on its key.
///
/// Dispatches to key-specific sanitization logic:
/// - [`ConfigKey::Token`] → [`sanitize_token`]
/// - [`ConfigKey::CacheDir`] → [`sanitize_path`]
/// - [`ConfigKey::Cache`], [`ConfigKey::Container`] → [`sanitize_bool`]
/// - [`ConfigKey::ContainerEngine`] → [`sanitize_engine`]
pub fn sanitize_value(key: ConfigKey, value: &str) -> SanitizeResult {
    match key {
        ConfigKey::Token => sanitize_token(value),
        ConfigKey::CacheDir => sanitize_path(value),
        ConfigKey::Cache | ConfigKey::Container => sanitize_bool(value),
        ConfigKey::ContainerEngine => sanitize_engine(value),
    }
}

/// Sanitize the name of a container engine: `docker` or `podman`, trimmed and
/// in any case. Anything else is rejected, as no build would find it.
///
/// The value is not repeated: it may be anything, a token included.
fn sanitize_engine(value: &str) -> SanitizeResult {
    let name = value.trim().to_ascii_lowercase();
    match engine_named(&name) {
        Some(engine) => SanitizeResult::Ok(engine.name().to_string()),
        None => SanitizeResult::Error(
            "Container engine must be 'docker' or 'podman'. Use 'apvm config unset \
             container-engine' to take whichever answers."
                .to_string(),
        ),
    }
}

/// Sanitize a boolean config value.
///
/// Accepts common truthy/falsy spellings (case-insensitive) and normalizes
/// them to the canonical `"true"` / `"false"` the config store expects:
/// - true:  `true`, `1`, `yes`, `on`
/// - false: `false`, `0`, `no`, `off`
///
/// Anything else (including an empty string) is rejected so a typo never
/// silently disables or enables the cache or containers.
fn sanitize_bool(value: &str) -> SanitizeResult {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => SanitizeResult::Ok("true".to_string()),
        "false" | "0" | "no" | "off" => SanitizeResult::Ok("false".to_string()),
        "" => SanitizeResult::Error("Value cannot be empty. Use 'true' or 'false'.".to_string()),
        other => {
            SanitizeResult::Error(format!("Invalid boolean '{other}'. Use 'true' or 'false'."))
        }
    }
}

/// Sanitize a GitHub token value.
///
/// Rules:
/// - Trim leading/trailing whitespace
/// - Reject empty strings
/// - Reject what cannot be sent to GitHub ([`token_problem`]): every command
///   that uses the token would fail
/// - Warn on unrecognized prefixes (formats change over time)
///
/// The known prefixes are core's [`KNOWN_TOKEN_PREFIXES`] — the same list
/// the token lookup uses, so the two can never disagree.
fn sanitize_token(value: &str) -> SanitizeResult {
    let trimmed = value.trim();

    if trimmed.is_empty() {
        return SanitizeResult::Error(
            "Token cannot be empty. Use 'apvm config unset token' to remove it.".to_string(),
        );
    }

    if let Some(problem) = token_problem(trimmed) {
        return SanitizeResult::Error(format!("Token cannot be used: {problem}."));
    }

    if is_valid_token_format(trimmed) {
        SanitizeResult::Ok(trimmed.to_string())
    } else {
        SanitizeResult::Warning {
            value: trimmed.to_string(),
            message: format!(
                "Token doesn't start with a known GitHub prefix ({}). \
                 It will be stored as-is, but verify it's correct.",
                KNOWN_TOKEN_PREFIXES.join(", ")
            ),
        }
    }
}

/// Sanitize a path value for use as a directory.
///
/// Rules:
/// - Trim leading/trailing whitespace
/// - Reject empty strings
/// - Expand `~` to home directory
/// - Resolve `.` and `..` to produce an absolute path
/// - Reject paths that are still relative after resolution
/// - The stored path is always absolute
fn sanitize_path(value: &str) -> SanitizeResult {
    let trimmed = value.trim();

    if trimmed.is_empty() {
        return SanitizeResult::Error(
            "Path cannot be empty. Use 'apvm config unset cache-dir' to reset to default."
                .to_string(),
        );
    }

    let expanded = expand_tilde(trimmed);
    let resolved = resolve_path(&expanded);

    if !resolved.is_absolute() {
        return SanitizeResult::Error(format!(
            "Path must be absolute. '{}' resolved to '{}' which is not absolute.",
            trimmed,
            resolved.display()
        ));
    }

    SanitizeResult::Ok(resolved.display().to_string())
}

/// Expand `~` at the start of a path to the user's home directory.
///
/// Only expands a leading `~` followed by `/` or end-of-string.
/// Does not expand `~user` — only the current user's home.
fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir();
    }

    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest);
    }

    PathBuf::from(path)
}

/// Resolve a path to an absolute path.
///
/// Uses [`usual_path::canonicalize`] if the path exists (resolves symlinks, `.`, `..`).
/// Falls back to manual resolution against `$PWD` if the path doesn't exist yet.
fn resolve_path(path: &Path) -> PathBuf {
    // If the path already exists, canonicalize resolves everything
    if let Ok(canonical) = usual_path::canonicalize(path) {
        return canonical;
    }

    // Path doesn't exist yet — resolve manually
    if path.is_relative()
        && let Ok(cwd) = std::env::current_dir()
    {
        return normalize_components(&cwd.join(path));
    }

    normalize_components(path)
}

/// Normalize path components by resolving `.` and `..` without touching the
/// filesystem.
///
/// This is a pure string operation — it doesn't check if directories exist
/// or follow symlinks.
fn normalize_components(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();

    for component in path.components() {
        match component {
            std::path::Component::CurDir => {
                // `.` — skip
            }
            std::path::Component::ParentDir => {
                // `..` — pop the last component
                result.pop();
            }
            other => {
                result.push(other);
            }
        }
    }

    result
}

/// Get the current user's home directory.
///
/// # Panics
///
/// Panics if the home directory cannot be determined, which cannot happen in
/// a command: `main` calls [`crate::defaults::require_home`] first.
fn home_dir() -> PathBuf {
    directories::BaseDirs::new()
        .expect("Failed to determine home directory")
        .home_dir()
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Token sanitization
    // =========================================================================

    #[test]
    fn token_valid_ghp_prefix() {
        let result = sanitize_token("ghp_abc123");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "ghp_abc123"));
    }

    #[test]
    fn token_valid_github_pat_prefix() {
        let result = sanitize_token("github_pat_abc123");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "github_pat_abc123"));
    }

    #[test]
    fn token_trims_whitespace() {
        let result = sanitize_token("  ghp_abc123  ");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "ghp_abc123"));
    }

    #[test]
    fn token_empty_is_error() {
        let result = sanitize_token("");
        assert!(matches!(result, SanitizeResult::Error(_)));
    }

    #[test]
    fn token_whitespace_only_is_error() {
        let result = sanitize_token("   ");
        assert!(matches!(result, SanitizeResult::Error(_)));
    }

    #[test]
    fn token_that_cannot_be_sent_is_an_error_that_does_not_quote_it() {
        // Line breaks at the ends are trimmed; these are inside.
        for token in ["ghp_SECRET\nx", "ghp_SECRET\u{1b}", "ghp_SECRETé"] {
            let SanitizeResult::Error(message) = sanitize_token(token) else {
                panic!("{token:?} must be refused");
            };
            assert!(message.starts_with("Token cannot be used: "), "{message}");
            assert!(!message.contains("SECRET"), "{message}");
        }
        let trimmed = sanitize_token("ghp_abc123\r\n");
        assert!(matches!(trimmed, SanitizeResult::Ok(v) if v == "ghp_abc123"));
    }

    #[test]
    fn token_unknown_prefix_warns() {
        let result = sanitize_token("some_random_token");
        assert!(matches!(result, SanitizeResult::Warning { .. }));
    }

    #[test]
    fn token_all_known_prefixes_accepted() {
        for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"] {
            let token = format!("{prefix}test123");
            let result = sanitize_token(&token);
            assert!(
                matches!(result, SanitizeResult::Ok(_)),
                "Expected Ok for prefix '{prefix}'"
            );
        }
    }

    // =========================================================================
    // Path sanitization
    // =========================================================================

    #[test]
    #[cfg(unix)]
    fn path_absolute_stays_absolute() {
        let result = sanitize_path("/var/lib/builds");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "/var/lib/builds"));
    }

    #[test]
    #[cfg(windows)]
    fn path_absolute_stays_absolute() {
        let result = sanitize_path(r"C:\var\lib\builds");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == r"C:\var\lib\builds"));
    }

    #[test]
    fn path_dot_resolves_to_cwd() {
        let result = sanitize_path(".");
        if let SanitizeResult::Ok(v) = result {
            let resolved = PathBuf::from(&v);
            assert!(resolved.is_absolute(), "Expected absolute, got: {v}");
        } else {
            panic!("Expected Ok, got: {result:?}");
        }
    }

    #[test]
    fn path_has_the_same_form_whether_it_exists_or_not() {
        let dir = tempfile::tempdir().expect("a folder");
        let base = usual_path::canonicalize(dir.path()).expect("its real path");
        let cache = base.join("cache");
        let typed = cache.to_str().expect("a path in UTF-8");
        assert!(matches!(sanitize_path(typed), SanitizeResult::Ok(v) if v == typed));
        std::fs::create_dir(&cache).expect("cache");
        assert!(matches!(sanitize_path(typed), SanitizeResult::Ok(v) if v == typed));
    }

    #[test]
    #[cfg(unix)]
    fn path_dotdot_resolves() {
        let result = sanitize_path("/var/lib/../cache/builds");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "/var/cache/builds"));
    }

    #[test]
    #[cfg(windows)]
    fn path_dotdot_resolves() {
        let result = sanitize_path(r"C:\var\lib\..\cache\builds");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == r"C:\var\cache\builds"));
    }

    #[test]
    fn path_tilde_expands_to_home() {
        let result = sanitize_path("~/my-builds");
        if let SanitizeResult::Ok(v) = result {
            let resolved = PathBuf::from(&v);
            assert!(resolved.is_absolute(), "Expected absolute, got: {v}");
            assert!(
                resolved.ends_with("my-builds"),
                "Expected to end with 'my-builds', got: {v}"
            );
            assert!(!v.contains('~'), "Expected ~ to be expanded, got: {v}");
        } else {
            panic!("Expected Ok, got: {result:?}");
        }
    }

    #[test]
    fn path_empty_is_error() {
        let result = sanitize_path("");
        assert!(matches!(result, SanitizeResult::Error(_)));
    }

    #[test]
    fn path_whitespace_only_is_error() {
        let result = sanitize_path("   ");
        assert!(matches!(result, SanitizeResult::Error(_)));
    }

    #[test]
    #[cfg(unix)]
    fn path_trims_whitespace() {
        let result = sanitize_path("  /var/lib/builds  ");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "/var/lib/builds"));
    }

    #[test]
    #[cfg(windows)]
    fn path_trims_whitespace() {
        let result = sanitize_path(r"  C:\var\lib\builds  ");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == r"C:\var\lib\builds"));
    }

    #[test]
    fn path_relative_resolves_to_absolute() {
        let result = sanitize_path("some/relative/path");
        if let SanitizeResult::Ok(v) = result {
            let resolved = PathBuf::from(&v);
            assert!(resolved.is_absolute(), "Expected absolute path, got: {v}");
        } else {
            panic!("Expected Ok, got: {result:?}");
        }
    }

    // =========================================================================
    // Component helpers
    // =========================================================================

    #[test]
    fn expand_tilde_bare() {
        let result = expand_tilde("~");
        assert!(result.is_absolute());
    }

    #[test]
    fn expand_tilde_with_subpath() {
        let result = expand_tilde("~/foo/bar");
        assert!(result.is_absolute());
        assert!(result.ends_with("foo/bar"));
    }

    #[test]
    fn expand_tilde_not_at_start() {
        let result = expand_tilde("/home/~user");
        assert_eq!(result, PathBuf::from("/home/~user"));
    }

    #[test]
    fn normalize_removes_dots() {
        let result = normalize_components(Path::new("/a/./b/../c"));
        assert_eq!(result, PathBuf::from("/a/c"));
    }

    // =========================================================================
    // sanitize_value dispatch
    // =========================================================================

    #[test]
    fn sanitize_value_dispatches_token() {
        let result = sanitize_value(ConfigKey::Token, "ghp_test");
        assert!(matches!(result, SanitizeResult::Ok(_)));
    }

    #[test]
    fn sanitize_value_dispatches_path() {
        let result = sanitize_value(ConfigKey::CacheDir, "/my/cache");
        assert!(matches!(result, SanitizeResult::Ok(_)));
    }

    #[test]
    fn sanitize_value_dispatches_bool() {
        let result = sanitize_value(ConfigKey::Cache, "true");
        assert!(matches!(result, SanitizeResult::Ok(v) if v == "true"));
    }

    // =========================================================================
    // Bool sanitization
    // =========================================================================

    #[test]
    fn bool_true_aliases_normalize_to_true() {
        for input in ["true", "TRUE", "  True  ", "1", "yes", "on", "ON"] {
            assert!(
                matches!(sanitize_bool(input), SanitizeResult::Ok(v) if v == "true"),
                "expected '{input}' -> true"
            );
        }
    }

    #[test]
    fn bool_false_aliases_normalize_to_false() {
        for input in ["false", "FALSE", "  False ", "0", "no", "off", "OFF"] {
            assert!(
                matches!(sanitize_bool(input), SanitizeResult::Ok(v) if v == "false"),
                "expected '{input}' -> false"
            );
        }
    }

    #[test]
    fn bool_empty_is_error() {
        assert!(matches!(sanitize_bool(""), SanitizeResult::Error(_)));
        assert!(matches!(sanitize_bool("   "), SanitizeResult::Error(_)));
    }

    #[test]
    fn bool_invalid_is_error() {
        assert!(matches!(sanitize_bool("maybe"), SanitizeResult::Error(_)));
        assert!(matches!(sanitize_bool("2"), SanitizeResult::Error(_)));
    }

    #[test]
    fn a_container_is_on_or_off_like_the_cache() {
        for (typed, stored) in [("true", "true"), (" ON ", "true"), ("0", "false")] {
            match sanitize_value(ConfigKey::Container, typed) {
                SanitizeResult::Ok(value) => assert_eq!(value, stored, "{typed:?}"),
                other => panic!("{typed:?}: {other:?}"),
            }
        }
        let refused = sanitize_value(ConfigKey::Container, "docker");
        assert!(matches!(refused, SanitizeResult::Error(_)), "{refused:?}");
    }

    #[test]
    fn a_container_engine_is_docker_or_podman() {
        for (typed, stored) in [
            ("docker", "docker"),
            (" Podman\n", "podman"),
            ("DOCKER", "docker"),
        ] {
            match sanitize_value(ConfigKey::ContainerEngine, typed) {
                SanitizeResult::Ok(value) => assert_eq!(value, stored, "{typed:?}"),
                other => panic!("{typed:?}: {other:?}"),
            }
        }
        for typed in [
            "",
            "  ",
            "orbstack",
            "/usr/bin/docker",
            "true",
            "ghp_SECRET",
        ] {
            match sanitize_value(ConfigKey::ContainerEngine, typed) {
                SanitizeResult::Error(why) => {
                    assert!(why.starts_with("Container engine must be"), "{why}");
                    assert!(!why.contains("SECRET"), "{why}");
                }
                other => panic!("{typed:?}: {other:?}"),
            }
        }
    }
}

//! Default paths for APVM CLI.
//!
//! This module defines the default directory locations for the CLI.
//! Libraries do not have defaults - they are provided here.
//!
//! # Default Locations
//!
//! - **APVM directory**: `~/.apvm` (stores config and the artifact cache)
//! - **Cache directory**: `~/.apvm/cache` (the artifact cache store)

use std::path::PathBuf;
use std::sync::LazyLock;

use apvm_core::{Error, Result};
use directories::BaseDirs;

/// User's home directory.
///
/// Lazily initialized on first access. The `expect` cannot fail in a
/// command: `main` calls [`require_home`] before anything uses this.
static HOME_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    BaseDirs::new()
        .expect("Failed to determine home directory")
        .home_dir()
        .to_path_buf()
});

/// Default APVM directory: `~/.apvm`
///
/// Contains the configuration file and the artifact cache.
static DEFAULT_APVM_DIR: LazyLock<PathBuf> = LazyLock::new(|| HOME_DIR.join(".apvm"));

/// Default cache directory: `~/.apvm/cache`
///
/// Base directory of the artifact cache (the `apvm-storage` store), kept
/// inside the APVM directory alongside the config file.
static DEFAULT_CACHE_DIR: LazyLock<PathBuf> = LazyLock::new(|| DEFAULT_APVM_DIR.join("cache"));

/// Check that the user's home directory is known. `main` calls it once,
/// before running a command, so the code behind it can rely on a home.
///
/// # Errors
///
/// [`Error::Config`] when there is none: `HOME` is unset or empty and the
/// user has no home in the system's user database.
pub fn require_home() -> Result<()> {
    check_home(BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
}

/// The decision of [`require_home`], without reading the environment.
///
/// # Arguments
///
/// * `home` - The home directory, if one was found
///
/// # Errors
///
/// [`Error::Config`] when `home` is `None`.
fn check_home(home: Option<PathBuf>) -> Result<()> {
    match home {
        Some(_) => Ok(()),
        None => Err(Error::Config(
            "could not determine the home directory: set HOME".to_string(),
        )),
    }
}

/// Get the default APVM directory (`~/.apvm`).
pub fn default_apvm_dir() -> &'static PathBuf {
    &DEFAULT_APVM_DIR
}

/// Get the default cache directory (`~/.apvm/cache`).
pub fn default_cache_dir() -> &'static PathBuf {
    &DEFAULT_CACHE_DIR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_home_is_an_error_that_says_what_to_set() {
        let error = check_home(None).expect_err("no home is refused");
        assert!(matches!(error, Error::Config(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            "Configuration error: could not determine the home directory: set HOME"
        );
    }

    #[test]
    fn a_known_home_is_accepted() {
        assert!(check_home(Some(PathBuf::from("/home/user"))).is_ok());
    }

    #[test]
    fn apvm_dir_is_absolute() {
        let apvm = default_apvm_dir();
        assert!(apvm.is_absolute());
        assert!(apvm.ends_with(".apvm"));
    }

    #[test]
    fn cache_dir_is_absolute() {
        let cache = default_cache_dir();
        assert!(cache.is_absolute());
        assert!(cache.ends_with("cache"));
    }

    #[test]
    fn cache_dir_lives_inside_apvm_dir() {
        let apvm = default_apvm_dir();
        let cache = default_cache_dir();
        // The cache directory is nested directly under the APVM directory.
        assert_eq!(cache.parent(), Some(apvm.as_path()));
    }
}

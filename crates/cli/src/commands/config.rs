//! Config command implementation.
//!
//! Manages APVM configuration through CLI subcommands:
//!
//! ```text
//! apvm config                     # Show all current settings
//! apvm config get <key>           # Get a specific value
//! apvm config set <key> <value>   # Set a value
//! apvm config unset <key>         # Remove a value (revert to default)
//! apvm config path                # Show config file path
//! ```

mod json;
mod setting;

use std::path::Path;

use clap::{Args, Subcommand};

use apvm_config::{ConfigFile, ConfigKey};
use apvm_core::config_io::{load_config_file_raw, save_config_file};

use super::inventory::{Console, Failure};
use super::json::Reply;
use crate::defaults;
use crate::paths::Paths;
use crate::sanitize::{SanitizeResult, sanitize_value};
use crate::status;
use setting::Setting;

/// What the text output shows for a setting without a value.
const NOT_SET: &str = "(not set)";

/// Arguments for the config command.
#[derive(Args, Debug)]
pub struct ConfigArgs {
    /// Config action to perform (omit to show all settings)
    #[command(subcommand)]
    pub action: Option<ConfigAction>,
}

/// Config subcommands.
#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Get a configuration value
    Get {
        /// Configuration key: "token", "cache-dir", "cache", "container", or
        /// "container-engine"
        key: String,
    },
    /// Set a configuration value
    Set {
        /// Configuration key: "token", "cache-dir", "cache", "container", or
        /// "container-engine"
        key: String,
        /// Value to set
        value: String,
    },
    /// Remove a configuration value (reverts to default)
    Unset {
        /// Configuration key: "token", "cache-dir", "cache", "container", or
        /// "container-engine"
        key: String,
    },
    /// Show the config file path
    Path,
}

impl ConfigArgs {
    /// The command's `--json` answer ([`json::reply`]).
    ///
    /// # Arguments
    ///
    /// * `paths` - The APVM home's paths
    /// * `console` - The run's console (`main`'s): notices for the document
    ///
    /// # Errors
    ///
    /// Those of [`json::reply`].
    pub fn reply(&self, paths: &Paths, console: &mut Console<'_>) -> Result<Reply, Failure> {
        json::reply(self.action.as_ref(), paths, console, exposure_warning)
    }

    /// Execute the config command.
    pub fn execute(&self, paths: &Paths) -> apvm_core::Result<()> {
        if let Some(message) = self.run(paths, exposure_warning)? {
            status::warn(&message);
        }
        Ok(())
    }

    /// Run the command, its text printed on stdout.
    ///
    /// # Arguments
    ///
    /// * `paths` - The APVM home's paths
    /// * `check` - The check due after a save
    ///
    /// # Returns
    ///
    /// The warning of `check`, to be printed after the text.
    ///
    /// # Errors
    ///
    /// An unknown key, a refused value, or a config file that cannot be read
    /// or changed.
    fn run(&self, paths: &Paths, check: ExposureCheck) -> apvm_core::Result<Option<String>> {
        match &self.action {
            None => show_all(paths).map(|()| None),
            Some(ConfigAction::Get { key }) => get_value(key, paths).map(|()| None),
            Some(ConfigAction::Set { key, value }) => set_value(key, value, paths, check),
            Some(ConfigAction::Unset { key }) => unset_value(key, paths, check),
            Some(ConfigAction::Path) => show_path(paths).map(|()| None),
        }
    }
}

/// [`exposure_warning`], or a stand-in for it: a file that apvm cannot make
/// private needs another user or a special file system to happen for real.
type ExposureCheck = fn(&ConfigFile, &Path) -> Option<String>;

/// Parse a user-supplied key string into a [`ConfigKey`].
fn parse_key(key: &str) -> apvm_core::Result<ConfigKey> {
    key.parse::<ConfigKey>()
        .map_err(apvm_core::error::Error::Config)
}

/// Set `key` to `value` in `file` and save it, creating what is missing.
///
/// # Arguments
///
/// * `key` - The setting
/// * `value` - Its value, as [`sanitize_value`] returned it
/// * `file` - What the config file holds; updated
/// * `path` - Where the config file is
///
/// # Errors
///
/// The file or its directory cannot be written.
fn store(
    key: ConfigKey,
    value: String,
    file: &mut ConfigFile,
    path: &Path,
) -> apvm_core::Result<()> {
    file.set(key, value);
    save_config_file(file, path).map(drop)
}

/// What [`remove`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    /// Nothing: the file does not set the key.
    NotSet,
    /// The file no longer sets the key; it holds `{}` when that was the last
    /// one and its path is a symlink.
    Saved,
    /// It was the last key: the file is deleted instead of left as `{}`.
    FileDeleted,
}

/// Remove `key` from `file` and save it, or delete the file when that was its
/// last key.
///
/// A symlink is never deleted: that would leave the file it leads to, token
/// included. The empty config is saved through it instead, as any other.
///
/// # Arguments
///
/// * `key` - The setting
/// * `file` - What the config file holds; updated
/// * `path` - Where the config file is
///
/// # Errors
///
/// The file cannot be written or deleted.
fn remove(key: ConfigKey, file: &mut ConfigFile, path: &Path) -> apvm_core::Result<Removal> {
    if file.get(key).is_none() {
        return Ok(Removal::NotSet);
    }
    file.unset(key);
    if !file.is_empty() || path.is_symlink() {
        return save_config_file(file, path).map(|_| Removal::Saved);
    }
    // Deleted by someone else since it was read: nothing left to do.
    if !path.exists() {
        return Ok(Removal::Saved);
    }
    std::fs::remove_file(path).map_err(|e| {
        apvm_core::error::Error::Io(std::io::Error::new(
            e.kind(),
            format!("Failed to remove empty config file: {}", e),
        ))
    })?;
    Ok(Removal::FileDeleted)
}

/// Show all current configuration values with their source.
fn show_all(paths: &Paths) -> apvm_core::Result<()> {
    let config_file = load_config_file_raw(paths.config_file())?;

    println!("APVM Configuration");
    println!();

    for key in ConfigKey::all() {
        let setting = Setting::of(*key, &config_file);
        let source = if setting.is_default() {
            "default"
        } else {
            "from config file"
        };
        println!("  {:<16} {} ({})", key, setting, source);
    }

    println!();
    println!("Config file: {}", paths.config_file().display());

    Ok(())
}

/// Get a specific configuration value.
fn get_value(key: &str, paths: &Paths) -> apvm_core::Result<()> {
    let key = parse_key(key)?;
    let setting = Setting::of(key, &load_config_file_raw(paths.config_file())?);

    if setting.is_default() {
        println!("{} (default)", setting);
    } else {
        println!("{}", setting);
    }

    Ok(())
}

/// Set a configuration value (sanitized). Returns the warning of `check`.
fn set_value(
    key: &str,
    value: &str,
    paths: &Paths,
    check: ExposureCheck,
) -> apvm_core::Result<Option<String>> {
    let key = parse_key(key)?;

    // Sanitize the value
    let clean_value = match sanitize_value(key, value) {
        SanitizeResult::Ok(v) => v,
        SanitizeResult::Warning { value, message } => {
            status::print_line(&format!("Warning: {}", message));
            value
        }
        SanitizeResult::Error(msg) => {
            return Err(apvm_core::error::Error::Config(msg));
        }
    };

    let mut config_file = load_config_file_raw(paths.config_file())?;
    store(key, clean_value, &mut config_file, paths.config_file())?;
    println!("Set '{}' = {}", key, Setting::of(key, &config_file));

    Ok(check(&config_file, paths.config_file()))
}

/// Unset a configuration value (revert to default). Returns the warning of
/// `check`, `None` when nothing was saved.
fn unset_value(
    key: &str,
    paths: &Paths,
    check: ExposureCheck,
) -> apvm_core::Result<Option<String>> {
    let key = parse_key(key)?;
    let mut config_file = load_config_file_raw(paths.config_file())?;

    match remove(key, &mut config_file, paths.config_file())? {
        Removal::NotSet => println!(
            "'{}' is already unset (using default: {})",
            key,
            default_for_key(key)
        ),
        Removal::FileDeleted => {
            println!("Unset '{}' (config file removed, using defaults)", key);
        }
        Removal::Saved => {
            println!(
                "Unset '{}' (reverted to default: {})",
                key,
                default_for_key(key)
            );
            return Ok(check(&config_file, paths.config_file()));
        }
    }

    Ok(None)
}

/// The warning due after a save that could not make the file private: it
/// belongs to another user, or its file system ignores modes.
///
/// # Arguments
///
/// * `saved` - What was saved
/// * `path` - Where; its real mode is read
///
/// # Returns
///
/// The message, which never holds the token. `None` when no token is stored,
/// only the owner has access, or the mode is unknown (always on Windows).
fn exposure_warning(saved: &ConfigFile, path: &Path) -> Option<String> {
    saved.get(ConfigKey::Token)?;
    let mode = file_mode(path).filter(|mode| is_shared(*mode))?;
    Some(format!(
        "Other users may be able to read the GitHub token in '{}': apvm could not make the file private (mode {mode:04o})",
        path.display()
    ))
}

/// Whether a Unix mode gives the group or others any access.
fn is_shared(mode: u32) -> bool {
    mode & 0o077 != 0
}

/// Permission bits of the regular file at `path`, symlinks followed; `None` if
/// it is something else or cannot be read.
#[cfg(unix)]
fn file_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path).ok()?;
    metadata
        .is_file()
        .then(|| metadata.permissions().mode() & 0o777)
}

/// Windows and others have no Unix mode.
#[cfg(not(unix))]
fn file_mode(_path: &Path) -> Option<u32> {
    None
}

/// Show the config file path.
fn show_path(paths: &Paths) -> apvm_core::Result<()> {
    let path = paths.config_file();
    println!("{}", path.display());

    if path.exists() {
        println!("  (exists)");
    } else {
        println!("  (not created yet — will be created on first 'config set')");
    }

    Ok(())
}

/// Validate that a key is recognized.
///
/// Deprecated: Use `parse_key()` instead, which delegates to `ConfigKey::from_str`.
/// Kept only for test backward compatibility.
#[cfg(test)]
fn validate_key(key: &str) -> apvm_core::Result<()> {
    parse_key(key).map(|_| ())
}

/// The value a key has when the config file does not set it; `None` for the
/// token and the container engine, which have none (any engine that answers is
/// used, Docker first).
fn default_value(key: ConfigKey) -> Option<String> {
    match key {
        ConfigKey::Token => None,
        ConfigKey::CacheDir => Some(defaults::default_cache_dir().display().to_string()),
        ConfigKey::Cache => Some("true".to_string()),
        ConfigKey::Container => Some("false".to_string()),
        ConfigKey::ContainerEngine => None,
    }
}

/// Get the default display value for a key.
fn default_for_key(key: ConfigKey) -> String {
    default_value(key).unwrap_or_else(|| NOT_SET.to_string())
}

/// Mask a token for display, showing only the prefix and last 4 characters.
///
/// Only reveals a suffix when enough secret characters remain after the prefix
/// to avoid leaking the entire value.
///
/// # Rules
///
/// 1. Tokens ≤ 8 chars → `"***"` (too short to mask meaningfully)
/// 2. Known prefix + secret ≥ 8 chars → `"ghp_***...last4"`
/// 3. Known prefix + secret < 8 chars → `"ghp_***"` (suffix omitted)
/// 4. No known prefix + secret ≥ 8 chars → `"***...last4"`
/// 5. No known prefix + secret < 8 chars → `"***"`
///
/// The suffix is also omitted for a token that is not plain visible ASCII (a
/// hand-edited file): it cannot be cut anywhere, nor printed as it is.
fn mask_token(token: &str) -> String {
    const MIN_SECRET_FOR_SUFFIX: usize = 8;
    const SUFFIX_LEN: usize = 4;

    if token.len() <= 8 {
        return "***".to_string();
    }

    let known_prefixes = ["github_pat_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_"];

    let prefix = known_prefixes
        .iter()
        .find(|p| token.starts_with(*p))
        .copied()
        .unwrap_or("");

    let secret_len = token.len() - prefix.len();

    // Not enough secret chars to safely show a suffix, or none can be shown
    let visible = token.bytes().all(|b| b.is_ascii_graphic());
    if secret_len < MIN_SECRET_FOR_SUFFIX || !visible {
        if prefix.is_empty() {
            return "***".to_string();
        }
        return format!("{}***", prefix);
    }

    let suffix = &token[token.len() - SUFFIX_LEN..];

    if prefix.is_empty() {
        format!("***...{}", suffix)
    } else {
        format!("{}***...{}", prefix, suffix)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn mask_token_with_prefix() {
        assert_eq!(mask_token("ghp_abcdefghijklmnop"), "ghp_***...mnop");
    }

    #[test]
    fn mask_token_fine_grained() {
        assert_eq!(
            mask_token("github_pat_abcdefghijklmnop"),
            "github_pat_***...mnop"
        );
    }

    #[test]
    fn mask_token_short() {
        assert_eq!(mask_token("short"), "***");
    }

    #[test]
    fn mask_token_no_known_prefix() {
        assert_eq!(mask_token("sometokenvalue1234"), "***...1234");
    }

    #[test]
    fn mask_token_short_secret_omits_suffix() {
        // "ghp_" (4) + "abcde" (5) = 9 chars, secret < 8 → no suffix
        assert_eq!(mask_token("ghp_abcde"), "ghp_***");
    }

    #[test]
    fn mask_token_fine_grained_short_secret() {
        // "github_pat_" (11) + "x" (1) = 12 chars, secret < 8 → no suffix
        assert_eq!(mask_token("github_pat_x"), "github_pat_***");
    }

    #[test]
    fn mask_token_prefix_with_enough_secret() {
        // "ghp_" (4) + 8 secret chars = 12 → suffix shown
        assert_eq!(mask_token("ghp_12345678"), "ghp_***...5678");
    }

    #[test]
    fn mask_token_omits_a_suffix_that_is_not_visible_ascii() {
        // Four bytes from the end is inside a character.
        assert_eq!(mask_token("ghp_abcdefghé€"), "ghp_***");
        assert_eq!(mask_token("abcdefghijkl\u{1b}[2J"), "***");
        assert_eq!(mask_token("ghp_abcdefghijkl\r"), "ghp_***");
    }

    #[test]
    fn default_for_key_token() {
        assert_eq!(default_for_key(ConfigKey::Token), "(not set)");
    }

    #[test]
    fn default_for_key_cache_dir_is_absolute() {
        let default = default_for_key(ConfigKey::CacheDir);
        let path = PathBuf::from(&default);
        assert!(path.is_absolute());
    }

    #[test]
    fn default_for_key_cache_is_true() {
        assert_eq!(default_for_key(ConfigKey::Cache), "true");
    }

    #[test]
    fn builds_use_no_container_and_no_chosen_engine_by_default() {
        assert_eq!(default_for_key(ConfigKey::Container), "false");
        assert_eq!(default_for_key(ConfigKey::ContainerEngine), "(not set)");
    }

    #[test]
    fn validate_key_known() {
        assert!(validate_key("token").is_ok());
        assert!(validate_key("cache-dir").is_ok());
        assert!(validate_key("cache").is_ok());
    }

    #[test]
    fn validate_key_unknown() {
        assert!(validate_key("bad-key").is_err());
    }

    #[test]
    fn remove_deletes_the_file_only_with_its_last_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("config.json");
        let mut file = ConfigFile::default();
        store(ConfigKey::Cache, "false".into(), &mut file, &path).unwrap();
        store(ConfigKey::CacheDir, "/x".into(), &mut file, &path).unwrap();

        let token = remove(ConfigKey::Token, &mut file, &path);
        assert_eq!(token.unwrap(), Removal::NotSet);
        let cache = remove(ConfigKey::Cache, &mut file, &path);
        assert_eq!(cache.unwrap(), Removal::Saved);
        assert!(load_config_file_raw(&path).unwrap().cache_enabled.is_none());

        // Someone else deleted the file since it was read.
        std::fs::remove_file(&path).unwrap();
        let gone = remove(ConfigKey::CacheDir, &mut file.clone(), &path);
        assert_eq!(gone.unwrap(), Removal::Saved);
        save_config_file(&file, &path).unwrap();
        let last = remove(ConfigKey::CacheDir, &mut file, &path);
        assert_eq!(last.unwrap(), Removal::FileDeleted);
        assert!(!path.exists());
    }

    #[test]
    fn a_mode_is_shared_when_the_group_or_others_have_any_access() {
        for private in [0o600, 0o400, 0o700] {
            assert!(!is_shared(private), "{private:o}");
        }
        for shared in [0o640, 0o604, 0o644, 0o620, 0o777] {
            assert!(is_shared(shared), "{shared:o}");
        }
    }

    #[test]
    fn a_change_returns_the_warning_of_what_it_saved_and_nothing_else_does() {
        let dir = tempfile::TempDir::new().unwrap();
        let paths = Paths::new(dir.path().to_path_buf());
        let run = |action| {
            // Tells what it was asked about.
            let check: ExposureCheck =
                |saved, path| Some(format!("{saved:?} in {}", path.display()));
            let args = ConfigArgs { action };
            args.run(&paths, check).unwrap()
        };
        let set = |key: &str, value: &str| {
            let (key, value) = (key.to_string(), value.to_string());
            Some(ConfigAction::Set { key, value })
        };
        let unset = |key: &str| Some(ConfigAction::Unset { key: key.into() });
        let saved = |file: &ConfigFile| {
            let path = paths.config_file().display();
            Some(format!("{file:?} in {path}"))
        };

        let mut file = ConfigFile::default();
        file.set(ConfigKey::Cache, "false".into());
        assert_eq!(run(set("cache", "off")), saved(&file));
        file.set(ConfigKey::Token, "ghp_ABCDEFGHIJKLMNOP".into());
        assert_eq!(run(set("token", "ghp_ABCDEFGHIJKLMNOP")), saved(&file));
        file.unset(ConfigKey::Cache);
        assert_eq!(run(unset("cache")), saved(&file));

        // Nothing saved: already unset, and the file deleted.
        for action in [
            None,
            Some(ConfigAction::Path),
            unset("cache"),
            unset("token"),
        ] {
            assert_eq!(run(action), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_stored_token_in_a_shared_file_is_warned_about() {
        use std::os::unix::fs::PermissionsExt;

        let file = tempfile::NamedTempFile::new().unwrap();
        let set_mode = |mode| {
            std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let mut with_token = ConfigFile::default();
        with_token.set(ConfigKey::Token, "ghp_ABCDEFGHIJKLMNOP".to_string());
        let mut without_token = ConfigFile::default();
        without_token.set(ConfigKey::Cache, "false".to_string());

        set_mode(0o644);
        assert_eq!(exposure_warning(&without_token, file.path()), None);
        assert_eq!(
            exposure_warning(&with_token, file.path()),
            Some(format!(
                "Other users may be able to read the GitHub token in '{}': apvm could not make the file private (mode 0644)",
                file.path().display()
            ))
        );

        set_mode(0o600);
        assert_eq!(exposure_warning(&with_token, file.path()), None);
        // Not a regular file, or no file at all: nothing to say.
        assert_eq!(exposure_warning(&with_token, Path::new("/dev/null")), None);
        assert_eq!(exposure_warning(&with_token, Path::new("/no/such")), None);
    }
}

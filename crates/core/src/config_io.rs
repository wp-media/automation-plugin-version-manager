//! Configuration file I/O helpers.
//!
//! Provides functions for loading and saving APVM configuration.
//! These are thin wrappers around filesystem operations with proper error handling.
//!
//! # Design Philosophy
//!
//! The `apvm-config` crate intentionally omits file I/O to remain pure and
//! allow consumers full control. This module provides the "batteries included"
//! option for consumers who want simple load/save functionality.
//!
//! **Note:** This module does NOT provide default paths. Callers must provide
//! explicit paths for all operations.
//!
//! # Example
//!
//! ```ignore
//! use apvm_core::config_io::{load_config, save_config};
//! use std::path::PathBuf;
//!
//! let config_path = PathBuf::from("/etc/myapp/config.json");
//!
//! // Load from explicit path
//! let config = load_config(&config_path)?;
//!
//! // Save after modifications
//! config.github_token = Some("ghp_xxx".to_string());
//! save_config(&config, &config_path)?;
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use apvm_config::{Config, ConfigFile};
use serde::de::DeserializeOwned;
use serde_json::error::Category;
use tempfile::NamedTempFile;

use crate::error::{Error, Result};

/// Load configuration from a file.
///
/// If the file doesn't exist, returns an error. Use `load_config_or_default`
/// if you want to fall back to defaults.
///
/// # Arguments
///
/// * `path` - Path to config file
///
/// # Returns
///
/// * `Ok(Config)` - Loaded configuration
/// * `Err(Error::Config)` - File exists but couldn't be parsed
/// * `Err(Error::Io)` - File not found or other I/O error
///
/// # Example
///
/// ```ignore
/// use std::path::PathBuf;
///
/// let path = PathBuf::from("/etc/myapp/config.json");
/// let config = load_config(&path)?;
/// ```
pub fn load_config<P: AsRef<Path>>(path: P) -> Result<Config> {
    load_config_from_path(path.as_ref())
}

/// Load configuration from a file, or create a default if the file doesn't exist.
///
/// This is a convenience function for CLI applications that want to use
/// defaults when no config file exists.
///
/// # Arguments
///
/// * `path` - Path to config file
/// * `default_config` - Config to use if file doesn't exist
///
/// # Returns
///
/// * `Ok(Config)` - Loaded or default configuration
/// * `Err(Error::Config)` - File exists but couldn't be parsed
/// * `Err(Error::Io)` - Other I/O error (permissions, etc.)
///
/// # Example
///
/// ```ignore
/// use std::path::PathBuf;
/// use apvm_config::Config;
///
/// let path = PathBuf::from("/etc/myapp/config.json");
/// let default = Config::new(PathBuf::from("/var/lib/myapp/builds"));
/// let config = load_config_or_default(&path, default)?;
/// ```
pub fn load_config_or_default<P: AsRef<Path>>(path: P, default_config: Config) -> Result<Config> {
    load_config_from_path_with_default(path.as_ref(), default_config)
}

/// Load a sparse [`ConfigFile`] from disk and merge it with defaults.
///
/// - If the file doesn't exist or is empty, returns the defaults unchanged.
/// - If the file exists, only the fields it contains override the defaults.
///
/// # Arguments
///
/// * `path` - Path to config file
/// * `defaults` - Fallback configuration for fields absent from the file
///
/// # Returns
///
/// * `Ok(Config)` - Resolved configuration with file overrides applied
/// * `Err(Error::Config)` - File exists but has invalid JSON
/// * `Err(Error::Io)` - Other I/O error (permissions, etc.)
pub fn load_config_file<P: AsRef<Path>>(path: P, defaults: &Config) -> Result<Config> {
    let path = path.as_ref();

    match read_config_text(path) {
        Ok(content) => {
            if content.trim().is_empty() {
                tracing::debug!("Config file is empty, using defaults");
                return Ok(defaults.clone());
            }

            let config_file: ConfigFile = parse_config(path, &content)?;

            tracing::debug!("Loaded config file from {:?}", path);
            Ok(config_file.merge(defaults))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            tracing::debug!("Config file not found, using defaults");
            Ok(defaults.clone())
        }
        Err(e) => Err(read_failure(path, e)),
    }
}

// =============================================================================
// Environment overrides
// =============================================================================

/// Environment variable that overrides the resolved artifact-cache directory.
///
/// When set to a non-empty value it takes precedence over the cache directory
/// from the config file, the Node bindings' `cacheDir`, and the built-in
/// default. Consumers apply it via [`apply_env_overrides`] when they resolve
/// their effective configuration.
///
/// Its primary purpose is isolation: pointing a run (tests, CI, a quick local
/// experiment) at a throwaway directory so it never warms a developer's real
/// `~/.apvm/cache`.
pub const CACHE_DIR_ENV: &str = "APVM_CACHE_DIR";

/// The cache-directory override from [`CACHE_DIR_ENV`], if set to a non-empty
/// value.
///
/// An unset **or empty** variable yields `None` — an accidental
/// `APVM_CACHE_DIR=` must not silently redirect the cache to the process's
/// current directory.
pub fn cache_dir_env_override() -> Option<PathBuf> {
    match std::env::var_os(CACHE_DIR_ENV) {
        Some(value) if !value.is_empty() => Some(PathBuf::from(value)),
        _ => None,
    }
}

/// Apply environment-variable overrides to an already-resolved [`Config`].
///
/// Currently honors [`CACHE_DIR_ENV`]: when set, it replaces
/// [`Config::cache_dir`]; all other fields are left untouched. Consumers call
/// this at the point they finalize configuration (the CLI after loading the
/// config file, the Node bindings after converting the JS config), so one
/// environment variable redirects the cache everywhere it is used — including
/// the CLI `cache` command, which operates on the directory directly rather
/// than through an [`crate::Apvm`] instance.
///
/// The [`crate::Apvm`] constructors intentionally do NOT call this: a caller
/// that hands the library an explicit [`Config`] gets exactly that config.
/// Apply this yourself first if you want the same environment behavior.
pub fn apply_env_overrides(config: Config) -> Config {
    override_cache_dir(config, cache_dir_env_override())
}

/// `config` with [`Config::cache_dir`] made absolute against the current
/// directory (lexically: symlinks and `..` are kept, nothing is read from
/// disk), so a later change of directory cannot move the cache.
///
/// An empty path is kept as is — it cannot be made absolute, and keeping it
/// lets the cache report it as an error instead of using the current
/// directory. Likewise when the current directory cannot be determined.
pub fn pin_cache_dir(mut config: Config) -> Config {
    if let Ok(dir) = std::path::absolute(&config.cache_dir) {
        config.cache_dir = dir;
    }
    config
}

/// Pure core of [`apply_env_overrides`]: replace the cache directory when an
/// override is provided. Separated from the environment read so the precedence
/// logic is testable without mutating process-global state — here and by
/// front ends that resolve their own config the same way.
pub fn override_cache_dir(mut config: Config, cache_dir: Option<PathBuf>) -> Config {
    if let Some(dir) = cache_dir {
        config.cache_dir = dir;
    }
    config
}

/// Load a raw [`ConfigFile`] from disk without merging with defaults.
///
/// Returns `Ok(ConfigFile::default())` if the file doesn't exist or is empty.
/// This is useful when you need to inspect or modify the file-level values
/// (e.g., for `config set` / `config unset` commands).
///
/// # Arguments
///
/// * `path` - Path to config file
///
/// # Returns
///
/// * `Ok(ConfigFile)` - Parsed file config, or empty default if file is absent
/// * `Err(Error::Config)` - File exists but has invalid JSON
/// * `Err(Error::Io)` - Other I/O error (permissions, etc.)
pub fn load_config_file_raw<P: AsRef<Path>>(path: P) -> Result<ConfigFile> {
    let path = path.as_ref();

    match read_config_text(path) {
        Ok(content) => {
            if content.trim().is_empty() {
                return Ok(ConfigFile::default());
            }

            parse_config(path, &content)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(ConfigFile::default()),
        Err(e) => Err(read_failure(path, e)),
    }
}

/// Save a sparse [`ConfigFile`] to disk.
///
/// Creates parent directories if needed. Only fields that are `Some` will
/// appear in the output JSON.
///
/// # Arguments
///
/// * `config_file` - Sparse configuration to save
/// * `path` - Path to config file
///
/// # Returns
///
/// * `Ok(PathBuf)` - Path where config was saved
/// * `Err(Error::Io)` - Failed to write file
pub fn save_config_file<P: AsRef<Path>>(config_file: &ConfigFile, path: P) -> Result<PathBuf> {
    let config_path = path.as_ref().to_path_buf();
    save_to_path_impl(config_file, &config_path)?;
    Ok(config_path)
}

/// The error for a config file that exists but cannot be read as text.
///
/// Text that is not UTF-8 (typically UTF-16, which Windows PowerShell 5.1
/// writes by default) gets an actionable [`Error::Config`]; anything else
/// (permissions, a directory in the way, ...) stays an [`Error::Io`].
///
/// # Arguments
///
/// * `path` - The config file
/// * `e` - The read failure
fn read_failure(path: &Path, e: io::Error) -> Error {
    if e.kind() == ErrorKind::InvalidData {
        return Error::Config(format!(
            "Config file '{}' is not UTF-8 text (it may have been saved as UTF-16). \
             Re-save it as UTF-8, or delete it to reset to defaults.",
            path.display()
        ));
    }
    Error::Io(io::Error::new(
        e.kind(),
        format!("Failed to read config file '{}': {e}", path.display()),
    ))
}

/// Read a config file as text, dropping a leading UTF-8 byte-order mark.
///
/// Some Windows editors (e.g. Notepad) save JSON with a BOM, which is not
/// part of the content and which serde_json would reject as invalid JSON.
///
/// # Arguments
///
/// * `path` - The config file
///
/// # Errors
///
/// Whatever [`fs::read_to_string`] reports (missing file, not UTF-8, ...).
fn read_config_text(path: &Path) -> io::Result<String> {
    let mut content = fs::read_to_string(path)?;
    if content.starts_with('\u{feff}') {
        content.drain(..'\u{feff}'.len_utf8());
    }
    Ok(content)
}

/// Parse config-file JSON, mapping a failure to an actionable
/// [`Error::Config`] that names the file.
///
/// The hint follows serde's error category: malformed JSON (syntax, or a
/// truncated document) asks to fix the syntax, while well-formed JSON with a
/// bad setting — a wrong type (`"cache_enabled": "yes"`), a missing or a
/// duplicated key, all named by serde's message — asks to fix that setting.
///
/// # Arguments
///
/// * `path` - The file the JSON was read from (named in the message)
/// * `content` - The file's contents
///
/// # Returns
///
/// The parsed value.
///
/// # Errors
///
/// [`Error::Config`] naming the file, serde's reason and the hint.
fn parse_config<T: DeserializeOwned>(path: &Path, content: &str) -> Result<T> {
    serde_json::from_str(content).map_err(|e| {
        let fix = match e.classify() {
            Category::Data => "that setting",
            Category::Syntax | Category::Eof | Category::Io => "the JSON syntax",
        };
        Error::Config(format!(
            "Invalid config file '{}': {e}. Delete the file to reset to defaults, or fix {fix}.",
            path.display()
        ))
    })
}

/// Load configuration from a specific path.
///
/// Internal implementation that handles all edge cases.
fn load_config_from_path(path: &Path) -> Result<Config> {
    match read_config_text(path) {
        Ok(content) => {
            // File exists, try to parse it
            if content.trim().is_empty() {
                return Err(Error::Config(format!(
                    "Config file '{}' is empty. Delete it or add valid JSON.",
                    path.display()
                )));
            }

            parse_config(path, &content)
        }
        Err(e) => {
            // File doesn't exist or I/O error
            Err(read_failure(path, e))
        }
    }
}

/// Load configuration from a specific path with default fallback.
fn load_config_from_path_with_default(path: &Path, default_config: Config) -> Result<Config> {
    match read_config_text(path) {
        Ok(content) => {
            // File exists, try to parse it
            if content.trim().is_empty() {
                // Empty file = use defaults
                tracing::debug!("Config file is empty, using defaults");
                return Ok(default_config);
            }

            parse_config(path, &content)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // File doesn't exist = use defaults (not an error)
            tracing::debug!("Config file not found, using defaults");
            Ok(default_config)
        }
        Err(e) => {
            // Other I/O error (permissions, etc.)
            Err(read_failure(path, e))
        }
    }
}

/// Save configuration to a file.
///
/// Creates the parent directory if it doesn't exist.
/// Writes with pretty-printed JSON for human readability.
///
/// The file can hold a token, so on Unix it becomes `0600`, whatever its mode
/// was, wherever the system allows it (not for another user's file, or on a
/// file system without modes; the save then still succeeds). It is replaced
/// atomically where possible, else written in place. A symlink is kept and its
/// target written; the other names of a hard-linked file keep the old content.
/// A file the user cannot write is refused.
///
/// # Arguments
///
/// * `config` - Configuration to save
/// * `path` - Path to config file
///
/// # Returns
///
/// * `Ok(PathBuf)` - Path where config was saved
/// * `Err(Error::Io)` - Failed to write file
///
/// # Example
///
/// ```ignore
/// use std::path::PathBuf;
/// use apvm_config::Config;
///
/// let config = Config::new(PathBuf::from("/builds"))
///     .set_token("ghp_xxx");
///
/// save_config(&config, PathBuf::from("/etc/myapp/config.json"))?;
/// ```
pub fn save_config<P: AsRef<Path>>(config: &Config, path: P) -> Result<PathBuf> {
    let config_path = path.as_ref().to_path_buf();
    save_to_path_impl(config, &config_path)?;
    Ok(config_path)
}

/// Save a serializable value to a specific path.
///
/// Internal implementation shared by [`save_config`] and [`save_config_file`]:
/// parent directory, pretty-printing, private write.
fn save_to_path_impl<T: serde::Serialize>(value: &T, path: &Path) -> Result<()> {
    ensure_parent(path)?;

    let content = serde_json::to_string_pretty(value)
        .map_err(|e| Error::Config(format!("Failed to serialize config: {}", e)))?;

    write_private(path, content.as_bytes(), &SystemSteps).map_err(|e| {
        Error::Io(io::Error::new(
            e.kind(),
            format!("Failed to write config file '{}': {}", path.display(), e),
        ))
    })?;

    tracing::debug!("Saved config to: {}", path.display());
    Ok(())
}

/// Create the parent directory of `path` if it doesn't exist.
///
/// # Errors
///
/// [`Error::Io`] naming the directory that could not be created.
fn ensure_parent(path: &Path) -> Result<()> {
    let Some(parent) = path.parent().filter(|parent| !parent.exists()) else {
        return Ok(());
    };
    fs::create_dir_all(parent).map_err(|e| {
        Error::Io(io::Error::new(
            e.kind(),
            format!(
                "Failed to create config directory '{}': {}",
                parent.display(),
                e
            ),
        ))
    })?;
    tracing::debug!("Created config directory: {}", parent.display());
    Ok(())
}

/// The steps of a save whose failures need root or a special file system to
/// happen for real. The defaults are the real ones; tests override them.
trait SaveSteps {
    /// See [`ensure_same_owner`].
    fn ensure_same_owner(&self, target: &Path, replacement: &File) -> io::Result<()> {
        ensure_same_owner(target, replacement)
    }

    /// Flush the temp file to disk; its error goes through [`tolerate_no_sync`].
    fn sync(&self, file: &File) -> io::Result<()> {
        file.sync_all()
    }

    /// Move the finished temp file over `target`; it is deleted if that fails.
    fn persist(&self, temp: NamedTempFile, target: &Path) -> io::Result<()> {
        temp.persist(target).map(drop).map_err(|e| e.error)
    }

    /// See [`make_private`].
    fn make_private(&self, file: &File) -> io::Result<()> {
        make_private(file)
    }
}

/// The real steps, used by every save.
struct SystemSteps;

impl SaveSteps for SystemSteps {}

/// Start of the name of the temp file a save writes next to the config file.
const TEMP_PREFIX: &str = ".apvm-config-";

/// How [`write_private`] must write a path.
enum WriteTarget {
    /// A device or pipe, already open: only written to, never replaced and its
    /// mode never changed (think of root and `/dev/null`).
    Special(File),
    /// A regular or missing file, replaceable at this symlink-free path.
    Replace(PathBuf),
    /// Only reachable through the path itself, e.g. a dangling symlink.
    InPlace,
}

/// Write `content` to `path` so that only its owner can read it (on Unix),
/// wherever the system allows it.
///
/// # Errors
///
/// The I/O error of the step that failed. A failed replacement leaves the old
/// file intact and no temp file behind.
fn write_private(path: &Path, content: &[u8], steps: &impl SaveSteps) -> io::Result<()> {
    match locate_target(path)? {
        WriteTarget::Special(mut file) => file.write_all(content),
        WriteTarget::InPlace => write_in_place(path, content, steps),
        WriteTarget::Replace(target) => match replace_file(&target, content, steps) {
            Err(e) if needs_in_place_write(e.kind()) => {
                tracing::debug!("Cannot replace the config file ({e}), writing in place");
                write_in_place(&target, content, steps)
            }
            result => result,
        },
    }
}

/// Decide how `path` must be written, without changing anything.
///
/// # Errors
///
/// Why an existing `path` cannot be written (read-only, a directory, …). A
/// rename would not notice: it only needs write access to the directory.
fn locate_target(path: &Path) -> io::Result<WriteTarget> {
    match OpenOptions::new().write(true).open(path) {
        Ok(file) if !file.metadata()?.is_file() => Ok(WriteTarget::Special(file)),
        Ok(_) => Ok(fs::canonicalize(path).map_or(WriteTarget::InPlace, WriteTarget::Replace)),
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        Err(_) if path.is_symlink() => Ok(WriteTarget::InPlace),
        Err(_) => Ok(WriteTarget::Replace(path.to_path_buf())),
    }
}

/// Whether a failed replacement can still succeed as an in-place write: the
/// directory is not writable, or the file is a mount point (`EBUSY`).
///
/// Anything else (such as a full disk) must not truncate the old file.
fn needs_in_place_write(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem | ErrorKind::ResourceBusy
    )
}

/// Atomically replace `target` with a new private file holding `content`.
///
/// # Errors
///
/// The I/O error of the failed step; `PermissionDenied` when the replacement
/// would change the file's owner.
fn replace_file(target: &Path, content: &[u8], steps: &impl SaveSteps) -> io::Result<()> {
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    // Created `0600` on Unix, and deleted on drop if a later step fails. Only a
    // kill can leave it behind, hence the recognizable name.
    let mut temp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(dir)?;
    steps.ensure_same_owner(target, temp.as_file())?;
    temp.write_all(content)?;
    tolerate_no_sync(steps.sync(temp.as_file()))?;
    steps.persist(temp, target)
}

/// Accept a sync that the file system does not offer (some network shares):
/// the save is then only less safe against a power cut. Any other failure may
/// mean lost data and stays an error.
fn tolerate_no_sync(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            tracing::debug!("The file system cannot sync the config file ({e})");
            Ok(())
        }
        result => result,
    }
}

/// Refuse a replacement that would give `target` another owner: after
/// `sudo apvm config set …` a user could no longer read their own config.
///
/// # Errors
///
/// `PermissionDenied` when the owners differ, or the error of reading them.
#[cfg(unix)]
fn ensure_same_owner(target: &Path, replacement: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let current = match fs::metadata(target) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if current.uid() == replacement.metadata()?.uid() {
        return Ok(());
    }
    Err(io::Error::new(
        ErrorKind::PermissionDenied,
        "the file belongs to another user",
    ))
}

/// Windows and others: ownership does not decide who can read the file.
#[cfg(not(unix))]
fn ensure_same_owner(_target: &Path, _replacement: &File) -> io::Result<()> {
    Ok(())
}

/// Write `content` through `path` itself, creating the file if needed.
///
/// A new file is created `0600`; an existing one is emptied and made `0600`
/// before `content` goes in, so others cannot open it from then on. A process
/// that already had the file open can still read the new content.
///
/// # Errors
///
/// Opening or writing failed. A mode that cannot be changed (the file belongs
/// to another user) is only logged as a warning.
fn write_in_place(path: &Path, content: &[u8], steps: &impl SaveSteps) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    let mut file = options.open(path)?;
    if let Err(e) = steps.make_private(&file) {
        tracing::warn!(
            "Could not make config file '{}' private, other users may be able to read it: {e}",
            path.display()
        );
    }
    file.write_all(content)
}

/// Let only the owner read and write an open file.
///
/// # Errors
///
/// The mode could not be changed, e.g. the file belongs to another user.
#[cfg(unix)]
fn make_private(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    file.set_permissions(fs::Permissions::from_mode(0o600))
}

/// Windows and others: access is inherited from the directory.
#[cfg(not(unix))]
fn make_private(_file: &File) -> io::Result<()> {
    Ok(())
}

/// Ensure a list of directories exist.
///
/// Creates all directories in the provided list if they don't exist.
///
/// # Arguments
///
/// * `directories` - List of directories to create
///
/// # Returns
///
/// * `Ok(())` - Directories created or already exist
/// * `Err(Error::Io)` - Failed to create directories
///
/// # Example
///
/// ```ignore
/// use apvm_core::config_io::ensure_directories;
/// use std::path::PathBuf;
///
/// let dirs = [
///     PathBuf::from("/var/lib/myapp"),
///     PathBuf::from("/var/cache/myapp"),
///     PathBuf::from("/var/lib/myapp/builds"),
/// ];
/// ensure_directories(&dirs)?;
/// ```
pub fn ensure_directories<P: AsRef<Path>>(directories: &[P]) -> Result<()> {
    for dir in directories {
        let dir = dir.as_ref();
        if !dir.exists() {
            fs::create_dir_all(dir).map_err(|e| {
                Error::Io(io::Error::new(
                    e.kind(),
                    format!("Failed to create directory '{}': {}", dir.display(), e),
                ))
            })?;
            tracing::debug!("Created directory: {}", dir.display());
        }
    }

    Ok(())
}

/// Check if a configuration file exists.
///
/// # Arguments
///
/// * `path` - Path to check
///
/// # Example
///
/// ```ignore
/// use std::path::PathBuf;
///
/// let path = PathBuf::from("/etc/myapp/config.json");
/// if !config_exists(&path) {
///     println!("No config file found, will use defaults");
/// }
/// ```
pub fn config_exists<P: AsRef<Path>>(path: P) -> bool {
    path.as_ref().exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use apvm_config::ConfigKey;
    use tempfile::TempDir;

    #[test]
    fn pin_cache_dir_makes_a_relative_dir_absolute() {
        let config = pin_cache_dir(Config::new(PathBuf::from("rel/cache")));
        assert!(config.cache_dir.is_absolute());
        assert_eq!(
            config.cache_dir,
            std::env::current_dir().unwrap().join("rel").join("cache")
        );
    }

    #[test]
    fn pin_cache_dir_keeps_absolute_and_empty_dirs() {
        let absolute = std::env::temp_dir().join("apvm-cache");
        assert_eq!(
            pin_cache_dir(Config::new(absolute.clone())).cache_dir,
            absolute
        );
        assert_eq!(
            pin_cache_dir(Config::new(PathBuf::new())).cache_dir,
            PathBuf::new()
        );
    }

    #[test]
    fn pin_cache_dir_touches_only_the_dir() {
        let config = pin_cache_dir(
            Config::new(PathBuf::from("rel"))
                .set_token("ghp_x".to_string())
                .set_cache_enabled(false),
        );
        assert_eq!(config.github_token.as_deref(), Some("ghp_x"));
        assert!(!config.cache_enabled);
    }

    fn test_config(cache: PathBuf) -> Config {
        Config::new(cache)
    }

    #[test]
    fn test_load_nonexistent_returns_error() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("nonexistent.json");

        let result = load_config(&path);
        assert!(result.is_err());
    }

    #[test]
    fn test_load_or_default_nonexistent_returns_default() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("nonexistent.json");
        let default = test_config(PathBuf::from("/default/cache"));

        let config = load_config_or_default(&path, default).unwrap();
        assert!(config.github_token.is_none());
        assert_eq!(config.cache_dir, PathBuf::from("/default/cache"));
    }

    #[test]
    fn test_load_or_default_empty_file_returns_default() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("empty.json");
        fs::write(&path, "").unwrap();

        let default = test_config(PathBuf::from("/default/cache"));

        let config = load_config_or_default(&path, default).unwrap();
        assert!(config.github_token.is_none());
        assert_eq!(config.cache_dir, PathBuf::from("/default/cache"));
    }

    #[test]
    fn test_load_valid_config() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(
            &path,
            r#"{"github_token": "test-token", "cache_dir": "/test/cache"}"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.github_token, Some("test-token".to_string()));
    }

    #[test]
    fn test_load_invalid_json_returns_error() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("invalid.json");
        fs::write(&path, "{ invalid json }").unwrap();

        let result = load_config(&path);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), Error::Config(_)));
    }

    #[test]
    fn test_save_creates_parent_dir() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("subdir").join("config.json");

        let config = Config::with_token("my-token", PathBuf::from("/cache"));
        save_config(&config, &path).unwrap();

        assert!(path.exists());
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.github_token, Some("my-token".to_string()));
    }

    #[test]
    fn test_save_and_load_roundtrip() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");

        let original = test_config(PathBuf::from("/original/cache"))
            .set_token("roundtrip-token")
            .set_cache_dir("/custom/cache");

        save_config(&original, &path).unwrap();
        let loaded = load_config(&path).unwrap();

        assert_eq!(loaded.github_token, original.github_token);
        assert_eq!(loaded.cache_dir, original.cache_dir);
    }

    #[test]
    fn test_ensure_directories_creates_all() {
        let temp = TempDir::new().unwrap();
        let dirs = [
            temp.path().join("apvm"),
            temp.path().join("apvm/cache"),
            temp.path().join("builds"),
        ];

        ensure_directories(&dirs).unwrap();

        assert!(dirs[0].exists());
        assert!(dirs[1].exists());
        assert!(dirs[2].exists());
    }

    #[test]
    fn test_config_exists_false_for_nonexistent() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("nope.json");
        assert!(!config_exists(&path));
    }

    #[test]
    fn test_config_exists_true_for_existing() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("exists.json");
        fs::write(&path, "{}").unwrap();
        assert!(config_exists(&path));
    }

    // =========================================================================
    // ConfigFile I/O tests
    // =========================================================================

    #[test]
    fn test_load_config_file_nonexistent_returns_defaults() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("nonexistent.json");
        let defaults = test_config(PathBuf::from("/default/cache"));

        let config = load_config_file(&path, &defaults).unwrap();
        assert!(config.github_token.is_none());
        assert_eq!(config.cache_dir, PathBuf::from("/default/cache"));
    }

    #[test]
    fn test_load_config_file_sparse_merges_with_defaults() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        // File only has token, no cache_dir
        fs::write(&path, r#"{"github_token": "ghp_test"}"#).unwrap();

        let defaults = test_config(PathBuf::from("/default/cache"));
        let config = load_config_file(&path, &defaults).unwrap();

        assert_eq!(config.github_token, Some("ghp_test".to_string()));
        assert_eq!(config.cache_dir, PathBuf::from("/default/cache"));
    }

    #[test]
    fn test_load_config_file_raw_nonexistent_returns_empty() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("nonexistent.json");

        let cf = load_config_file_raw(&path).unwrap();
        assert!(cf.is_empty());
    }

    #[test]
    fn test_load_config_file_raw_returns_only_set_values() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, r#"{"github_token": "ghp_test"}"#).unwrap();

        let cf = load_config_file_raw(&path).unwrap();
        assert_eq!(cf.github_token, Some("ghp_test".to_string()));
        assert!(cf.cache_dir.is_none());
    }

    #[test]
    fn test_save_config_file_sparse() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");

        let mut cf = ConfigFile::default();
        cf.set(ConfigKey::Token, "ghp_sparse".to_string());

        save_config_file(&cf, &path).unwrap();

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("github_token"));
        assert!(!content.contains("cache_dir"));
    }

    #[test]
    fn test_save_and_load_config_file_roundtrip() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");

        let mut cf = ConfigFile::default();
        cf.set(ConfigKey::Token, "ghp_roundtrip".to_string());
        cf.set(ConfigKey::CacheDir, "/custom/cache".to_string());

        save_config_file(&cf, &path).unwrap();
        let loaded = load_config_file_raw(&path).unwrap();

        assert_eq!(loaded.github_token, Some("ghp_roundtrip".to_string()));
        assert_eq!(loaded.cache_dir, Some(PathBuf::from("/custom/cache")));
    }

    // =========================================================================
    // Edge Cases
    // =========================================================================

    #[test]
    fn test_ensure_directories_already_exist() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("existing");
        fs::create_dir(&dir).unwrap();

        // Should not error if directories already exist
        ensure_directories(&[&dir]).unwrap();
        assert!(dir.exists());
    }

    #[test]
    fn test_load_config_or_default_with_invalid_json_returns_error() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("bad.json");
        fs::write(&path, "not json at all {{{").unwrap();

        let default = test_config(PathBuf::from("/builds"));
        let result = load_config_or_default(&path, default);
        assert!(result.is_err());
    }

    #[test]
    fn test_save_config_overwrites_existing() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");

        // First save
        let config1 = Config::with_token("token-1", PathBuf::from("/builds"));
        save_config(&config1, &path).unwrap();

        // Second save overwrites
        let config2 = Config::with_token("token-2", PathBuf::from("/builds"));
        save_config(&config2, &path).unwrap();

        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.github_token, Some("token-2".to_string()));
    }

    // =========================================================================
    // Environment overrides (pure precedence logic; no process-env mutation)
    // =========================================================================

    #[test]
    fn override_cache_dir_replaces_when_present() {
        let config =
            Config::with_token("ghp_x", PathBuf::from("/from/config")).set_cache_enabled(false);
        let overridden = override_cache_dir(config, Some(PathBuf::from("/from/env")));

        // cache_dir is overridden...
        assert_eq!(overridden.cache_dir, PathBuf::from("/from/env"));
        // ...while every other field is preserved untouched.
        assert_eq!(overridden.github_token.as_deref(), Some("ghp_x"));
        assert!(!overridden.cache_enabled);
    }

    #[test]
    fn override_cache_dir_noop_when_absent() {
        let config = Config::new(PathBuf::from("/from/config"));
        let unchanged = override_cache_dir(config, None);
        assert_eq!(unchanged.cache_dir, PathBuf::from("/from/config"));
    }

    // =========================================================================
    // Error paths: every loader distinguishes "absent" from "broken"
    // =========================================================================

    /// Unwrap an [`Error::Io`] message, failing on any other outcome.
    fn io_message<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Io(e)) => e.to_string(),
            other => panic!("expected Error::Io, got {other:?}"),
        }
    }

    /// Unwrap an [`Error::Config`] message, failing on any other outcome.
    fn config_message<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Config(message)) => message,
            other => panic!("expected Error::Config, got {other:?}"),
        }
    }

    /// A temp dir with an `invalid.json` holding malformed JSON.
    fn invalid_json_file() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("invalid.json");
        fs::write(&path, "{ not json").unwrap();
        (temp, path)
    }

    #[test]
    fn load_config_file_treats_a_blank_file_as_defaults() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, "  \n\t").unwrap();
        let defaults = test_config(PathBuf::from("/default/cache"));

        let config = load_config_file(&path, &defaults).unwrap();

        assert_eq!(config.cache_dir, defaults.cache_dir);
        assert!(config.github_token.is_none());
    }

    #[test]
    fn load_config_file_rejects_invalid_json_with_a_fix_hint() {
        let (_temp, path) = invalid_json_file();

        let message = config_message(load_config_file(&path, &test_config(PathBuf::new())));

        // Users must learn which file is broken and how to recover.
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("Delete the file to reset"), "{message}");
    }

    #[test]
    fn load_config_file_raw_treats_a_blank_file_as_empty() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, "\n").unwrap();

        assert!(load_config_file_raw(&path).unwrap().is_empty());
    }

    #[test]
    fn load_config_file_raw_rejects_invalid_json() {
        let (_temp, path) = invalid_json_file();

        let message = config_message(load_config_file_raw(&path));

        assert!(message.contains("Invalid config file"), "{message}");
    }

    #[test]
    fn invalid_values_get_a_value_hint_not_a_syntax_hint() {
        // Well-formed JSON with a wrong value type: telling the user to "fix
        // the JSON syntax" sends them looking for a problem that isn't there.
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, r#"{"cache_enabled": "yes"}"#).unwrap();
        let defaults = test_config(PathBuf::from("/default/cache"));

        for message in [
            config_message(load_config_file(&path, &defaults)),
            config_message(load_config_file_raw(&path)),
            config_message(load_config_or_default(&path, defaults.clone())),
        ] {
            assert!(message.contains("invalid type"), "{message}");
            assert!(message.ends_with("or fix that setting."), "{message}");
            assert!(!message.contains("syntax"), "{message}");
        }
    }

    #[test]
    fn a_utf8_byte_order_mark_is_ignored_by_every_loader() {
        // Windows editors (e.g. Notepad) may save JSON with a BOM, which
        // serde_json rejects as "expected value at line 1 column 1".
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(
            &path,
            "\u{feff}{\"cache_dir\": \"/bom\", \"cache_enabled\": false}",
        )
        .unwrap();
        let defaults = test_config(PathBuf::from("/default/cache"));

        assert_eq!(load_config(&path).unwrap().cache_dir, PathBuf::from("/bom"));
        assert_eq!(
            load_config_or_default(&path, defaults.clone())
                .unwrap()
                .cache_dir,
            PathBuf::from("/bom")
        );
        assert!(!load_config_file(&path, &defaults).unwrap().cache_enabled);
        assert_eq!(
            load_config_file_raw(&path).unwrap().cache_dir,
            Some(PathBuf::from("/bom"))
        );
    }

    #[test]
    fn a_config_that_is_not_utf8_gets_an_actionable_config_error() {
        // Windows PowerShell 5.1 writes UTF-16 by default (`>`, `Out-File`).
        // Every loader must say how to recover, not just "invalid UTF-8".
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("{}".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        fs::write(&path, utf16).unwrap();
        let defaults = test_config(PathBuf::from("/default/cache"));

        for message in [
            config_message(load_config(&path)),
            config_message(load_config_or_default(&path, defaults.clone())),
            config_message(load_config_file(&path, &defaults)),
            config_message(load_config_file_raw(&path)),
        ] {
            assert!(message.contains(&path.display().to_string()), "{message}");
            assert!(message.contains("not UTF-8 text"), "{message}");
            assert!(
                message.ends_with("Re-save it as UTF-8, or delete it to reset to defaults."),
                "{message}"
            );
        }
    }

    #[test]
    fn a_file_holding_only_a_byte_order_mark_counts_as_blank() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, "\u{feff}\n").unwrap();
        let defaults = test_config(PathBuf::from("/default/cache"));

        assert_eq!(
            load_config_file(&path, &defaults).unwrap().cache_dir,
            defaults.cache_dir
        );
        assert!(load_config_file_raw(&path).unwrap().is_empty());
        assert!(
            config_message(load_config(&path)).ends_with("is empty. Delete it or add valid JSON.")
        );
    }

    #[test]
    fn missing_or_duplicate_settings_get_the_setting_hint() {
        // Well-formed JSON again: the problem is a setting, which serde's
        // message names ("missing field", "duplicate field").
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        let defaults = test_config(PathBuf::from("/default/cache"));

        fs::write(&path, "{}").unwrap();
        let message = config_message(load_config(&path));
        assert!(message.contains("missing field `cache_dir`"), "{message}");
        assert!(message.ends_with("or fix that setting."), "{message}");

        fs::write(&path, r#"{"cache_dir": "/a", "cache_dir": "/b"}"#).unwrap();
        let message = config_message(load_config_file(&path, &defaults));
        assert!(message.contains("duplicate field `cache_dir`"), "{message}");
        assert!(message.ends_with("or fix that setting."), "{message}");
    }

    #[test]
    fn malformed_json_gets_a_syntax_hint() {
        let (_temp, path) = invalid_json_file();
        let defaults = test_config(PathBuf::from("/default/cache"));

        for message in [
            config_message(load_config(&path)),
            config_message(load_config_file(&path, &defaults)),
            config_message(load_config_file_raw(&path)),
            config_message(load_config_or_default(&path, defaults.clone())),
        ] {
            assert!(message.ends_with("or fix the JSON syntax."), "{message}");
        }
    }

    #[test]
    fn a_file_holding_both_cache_dir_keys_loads() {
        // Regression: a leftover legacy `builds_dir` next to `cache_dir` used
        // to fail as a "duplicate field" with a misleading syntax hint.
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, r#"{"builds_dir": "/old", "cache_dir": "/new"}"#).unwrap();

        let config = load_config_file(&path, &test_config(PathBuf::from("/default"))).unwrap();

        assert_eq!(config.cache_dir, PathBuf::from("/new"));
    }

    #[test]
    fn load_config_rejects_a_blank_file() {
        // The strict loader has no defaults to fall back on.
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, " ").unwrap();

        let message = config_message(load_config(&path));

        assert!(
            message.ends_with("is empty. Delete it or add valid JSON."),
            "{message}"
        );
    }

    #[test]
    fn unreadable_config_is_an_io_error_not_silent_defaults() {
        // A directory where the file should be: present but unreadable, so it
        // must NOT be mistaken for "missing" and replaced by defaults.
        let temp = TempDir::new().unwrap();
        let path = temp.path().to_path_buf();
        let defaults = test_config(PathBuf::from("/default/cache"));

        for message in [
            io_message(load_config(&path)),
            io_message(load_config_or_default(&path, defaults.clone())),
            io_message(load_config_file(&path, &defaults)),
            io_message(load_config_file_raw(&path)),
        ] {
            assert!(
                message.starts_with("Failed to read config file"),
                "{message}"
            );
        }
    }

    #[test]
    fn save_reports_an_uncreatable_config_directory() {
        let blocker = tempfile::NamedTempFile::new().unwrap();
        let path = blocker.path().join("sub").join("config.json");

        let message = io_message(save_config_file(&ConfigFile::default(), &path));

        assert!(
            message.starts_with("Failed to create config directory"),
            "{message}"
        );
    }

    #[test]
    fn save_reports_an_unwritable_config_path() {
        // The target path is an existing directory, so the write itself fails.
        let temp = TempDir::new().unwrap();

        let message = io_message(save_config(&test_config(PathBuf::new()), temp.path()));

        assert!(
            message.starts_with("Failed to write config file"),
            "{message}"
        );
    }

    #[test]
    fn ensure_directories_reports_the_directory_it_could_not_create() {
        let blocker = tempfile::NamedTempFile::new().unwrap();
        let bad = blocker.path().join("child");

        let message = io_message(ensure_directories(std::slice::from_ref(&bad)));

        assert!(
            message.starts_with(&format!("Failed to create directory '{}'", bad.display())),
            "{message}"
        );
    }

    /// Names of the entries of `dir`, sorted, to spot leftover temp files.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Real steps, except that moving the temp file fails with this kind.
    struct PersistFails(ErrorKind);

    impl SaveSteps for PersistFails {
        fn persist(&self, _temp: NamedTempFile, _target: &Path) -> io::Result<()> {
            Err(self.0.into())
        }
    }

    /// Real steps, except that syncing the temp file fails with this kind.
    struct SyncFails(ErrorKind);

    impl SaveSteps for SyncFails {
        fn sync(&self, _file: &File) -> io::Result<()> {
            Err(self.0.into())
        }
    }

    /// Hands the finished temp file's path to a check instead of moving it.
    struct InspectTemp<F: Fn(&Path)>(F);

    impl<F: Fn(&Path)> SaveSteps for InspectTemp<F> {
        fn persist(&self, temp: NamedTempFile, _target: &Path) -> io::Result<()> {
            (self.0)(temp.path());
            Ok(())
        }
    }

    /// A directory with a `config.json` holding `old and longer`: longer than
    /// what the tests write, so a missing truncation shows.
    fn dir_with_old_file() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, "old and longer").unwrap();
        (temp, path)
    }

    #[test]
    fn a_failed_replacement_keeps_the_old_file_and_leaves_no_temp_file() {
        let (temp, path) = dir_with_old_file();

        let error =
            write_private(&path, b"new", &PersistFails(ErrorKind::StorageFull)).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&path).unwrap(), "old and longer");
        assert_eq!(entries(temp.path()), ["config.json"]);
    }

    #[test]
    fn a_file_that_cannot_be_replaced_is_written_in_place() {
        for kind in [
            ErrorKind::ResourceBusy,
            ErrorKind::PermissionDenied,
            ErrorKind::ReadOnlyFilesystem,
        ] {
            let (temp, path) = dir_with_old_file();

            write_private(&path, b"new", &PersistFails(kind)).unwrap();

            assert_eq!(fs::read_to_string(&path).unwrap(), "new", "{kind}");
            assert_eq!(entries(temp.path()), ["config.json"], "{kind}");
        }
    }

    #[test]
    fn a_save_replaces_the_file_and_leaves_no_temp_file() {
        let (temp, path) = dir_with_old_file();

        write_private(&path, b"new", &SystemSteps).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(entries(temp.path()), ["config.json"]);
    }

    #[test]
    fn a_file_system_without_sync_still_saves() {
        let (temp, path) = dir_with_old_file();

        write_private(&path, b"new", &SyncFails(ErrorKind::Unsupported)).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(entries(temp.path()), ["config.json"]);
    }

    #[test]
    fn any_other_sync_failure_keeps_the_old_file() {
        for kind in [ErrorKind::StorageFull, ErrorKind::Other] {
            let (temp, path) = dir_with_old_file();

            let error = write_private(&path, b"new", &SyncFails(kind)).unwrap_err();

            assert_eq!(error.kind(), kind);
            assert_eq!(fs::read_to_string(&path).unwrap(), "old and longer");
            assert_eq!(entries(temp.path()), ["config.json"], "{kind}");
        }
    }

    #[test]
    fn a_bare_file_name_gets_a_recognizable_temp_file_in_the_current_directory() {
        // Never moved, so nothing is left in the crate's directory.
        let check = InspectTemp(|temp| {
            let name = temp.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(".apvm-config-"), "{name}");
            assert_eq!(
                fs::canonicalize(temp.parent().unwrap()).unwrap(),
                fs::canonicalize(".").unwrap()
            );
        });
        write_private(Path::new("apvm-no-such-config.json"), b"new", &check).unwrap();
    }

    /// Modes, symlinks and ownership, as Unix has them.
    #[cfg(unix)]
    mod unix {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        use super::*;

        /// Permission bits of `path` (symlinks followed).
        fn mode(path: &Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        /// Set the permission bits of `path`.
        fn set_mode(path: &Path, mode: u32) {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }

        /// Create `path` holding `old`, with `mode`.
        fn old_file(path: &Path, mode: u32) {
            fs::write(path, "old").unwrap();
            set_mode(path, mode);
        }

        /// Save a token to `path` through the public API.
        fn save_token(path: &Path) -> Result<PathBuf> {
            save_config(&test_config(PathBuf::new()).set_token("ghp_secret"), path)
        }

        /// Assert that `path` holds the token of [`save_token`] and is private.
        fn assert_saved_private(path: &Path) {
            let saved = load_config(path).unwrap();
            assert_eq!(saved.github_token.as_deref(), Some("ghp_secret"));
            assert_eq!(mode(path), 0o600);
        }

        #[test]
        fn a_new_file_is_private() {
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("config.json");

            save_token(&path).unwrap();

            assert_saved_private(&path);
        }

        #[test]
        fn a_shared_file_becomes_private_in_a_new_file() {
            for old_mode in [0o644, 0o640] {
                let temp = TempDir::new().unwrap();
                let path = temp.path().join("config.json");
                old_file(&path, old_mode);
                let old_inode = fs::metadata(&path).unwrap().ino();

                save_token(&path).unwrap();

                assert_saved_private(&path);
                assert_ne!(fs::metadata(&path).unwrap().ino(), old_inode);
            }
        }

        #[test]
        fn the_temp_file_is_complete_and_private_before_it_is_moved() {
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("config.json");
            let seen = std::cell::RefCell::new(None);

            let record = InspectTemp(|temp| {
                *seen.borrow_mut() = Some((mode(temp), fs::read_to_string(temp).unwrap()));
            });
            write_private(&path, b"new", &record).unwrap();

            assert_eq!(seen.into_inner(), Some((0o600, "new".to_string())));
        }

        #[test]
        fn an_in_place_write_makes_a_shared_file_private() {
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("config.json");
            old_file(&path, 0o644);

            /// Real steps, checking that the token is not in the file yet.
            struct EmptyWhenMadePrivate;
            impl SaveSteps for EmptyWhenMadePrivate {
                fn make_private(&self, file: &File) -> io::Result<()> {
                    assert_eq!(file.metadata()?.len(), 0, "written before it was private");
                    make_private(file)
                }
            }
            write_in_place(&path, b"new", &EmptyWhenMadePrivate).unwrap();

            assert_eq!(fs::read_to_string(&path).unwrap(), "new");
            assert_eq!(mode(&path), 0o600);
        }

        #[test]
        fn a_mode_that_cannot_be_changed_does_not_fail_the_save() {
            /// Changing the mode fails, as for a file of another user.
            struct ChmodFails;
            impl SaveSteps for ChmodFails {
                fn make_private(&self, _file: &File) -> io::Result<()> {
                    Err(ErrorKind::PermissionDenied.into())
                }
            }
            let temp = TempDir::new().unwrap();
            let shared = temp.path().join("shared.json");
            old_file(&shared, 0o644);
            let new = temp.path().join("new.json");

            write_in_place(&shared, b"new", &ChmodFails).unwrap();
            write_in_place(&new, b"new", &ChmodFails).unwrap();

            assert_eq!(fs::read_to_string(&shared).unwrap(), "new");
            assert_eq!(mode(&shared), 0o644);
            // Private from its creation on, not only after the chmod.
            assert_eq!(mode(&new), 0o600);
        }

        #[test]
        fn a_file_of_another_user_is_written_in_place_and_keeps_its_owner() {
            /// The file belongs to another user; it must never be replaced.
            struct OtherOwner;
            impl SaveSteps for OtherOwner {
                fn ensure_same_owner(&self, _: &Path, _: &File) -> io::Result<()> {
                    Err(ErrorKind::PermissionDenied.into())
                }
                fn persist(&self, _temp: NamedTempFile, _target: &Path) -> io::Result<()> {
                    Err(io::Error::other("must not be replaced"))
                }
            }
            let (temp, path) = dir_with_old_file();
            let inode = fs::metadata(&path).unwrap().ino();

            write_private(&path, b"new", &OtherOwner).unwrap();

            assert_eq!(fs::read_to_string(&path).unwrap(), "new");
            assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
            assert_eq!(entries(temp.path()), ["config.json"]);
        }

        #[test]
        fn a_read_only_file_is_refused_and_unchanged() {
            // Root can write a read-only file.
            if rustix::process::geteuid().is_root() {
                return;
            }
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("config.json");
            old_file(&path, 0o444);

            let message = io_message(save_token(&path));

            assert!(
                message.starts_with("Failed to write config file"),
                "{message}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), "old");
            assert_eq!(mode(&path), 0o444);
            assert_eq!(entries(temp.path()), ["config.json"]);
        }

        #[test]
        fn a_symlink_is_kept_and_its_target_replaced() {
            let temp = TempDir::new().unwrap();
            let link = temp.path().join("config.json");
            let dotfiles = temp.path().join("dotfiles");
            fs::create_dir(&dotfiles).unwrap();
            let target = dotfiles.join("apvm.json");
            old_file(&target, 0o644);
            let old_inode = fs::metadata(&target).unwrap().ino();
            symlink("dotfiles/apvm.json", &link).unwrap();

            save_token(&link).unwrap();

            assert!(link.is_symlink());
            assert!(!target.is_symlink());
            assert_saved_private(&target);
            assert_ne!(fs::metadata(&target).unwrap().ino(), old_inode);
            assert_eq!(entries(&dotfiles), ["apvm.json"]);
        }

        #[test]
        fn a_two_hop_dangling_symlink_creates_its_final_target() {
            let temp = TempDir::new().unwrap();
            let link = temp.path().join("config.json");
            let hop = temp.path().join("hop.json");
            let target = temp.path().join("target.json");
            symlink(&hop, &link).unwrap();
            symlink(&target, &hop).unwrap();

            save_token(&link).unwrap();

            assert!(link.is_symlink());
            assert!(hop.is_symlink());
            assert_saved_private(&target);
        }

        #[test]
        fn a_file_in_an_unwritable_directory_is_still_saved() {
            // Root can write any directory.
            if rustix::process::geteuid().is_root() {
                return;
            }
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("config.json");
            old_file(&path, 0o644);
            set_mode(temp.path(), 0o500);

            let result = save_token(&path);
            // Before any assertion, so the directory can always be removed.
            set_mode(temp.path(), 0o700);

            result.unwrap();
            assert_saved_private(&path);
        }

        #[test]
        fn a_replacement_must_not_change_the_owner() {
            let temp = NamedTempFile::new().unwrap();
            let missing = temp.path().with_extension("missing");

            ensure_same_owner(temp.path(), temp.as_file()).unwrap();
            ensure_same_owner(&missing, temp.as_file()).unwrap();

            // `/` belongs to root, so only another user's file differs.
            if !rustix::process::geteuid().is_root() {
                let error = ensure_same_owner(Path::new("/"), temp.as_file()).unwrap_err();
                assert!(needs_in_place_write(error.kind()), "{error}");
            }
        }

        #[test]
        fn a_pipe_is_written_to_and_never_replaced_or_made_private() {
            use std::os::unix::fs::FileTypeExt;

            let temp = TempDir::new().unwrap();
            let path = temp.path().join("config.json");
            let made = std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .expect("mkfifo must be runnable");
            assert!(made.success());
            set_mode(&path, 0o644);
            let reader = std::thread::spawn({
                let path = path.clone();
                move || fs::read_to_string(path).unwrap()
            });

            write_private(&path, b"new", &SystemSteps).unwrap();

            assert!(fs::metadata(&path).unwrap().file_type().is_fifo());
            assert_eq!(mode(&path), 0o644);
            assert_eq!(reader.join().unwrap(), "new");
        }
    }
}

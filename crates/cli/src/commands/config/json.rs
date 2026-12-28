//! The `--json` answers of `apvm config`.
//!
//! What is typed here may be a token, wherever it stands, and so may a bad
//! value in the config file, which its parser quotes. stdout is what gets
//! logged, so a document only says of them what is fixed text
//! ([`Failure::Redacted`]) and shows stored values as [`Setting`]s. stderr
//! has the same lines as without `--json`.

use std::path::Path;

use serde::Serialize;

use apvm_config::{ConfigFile, ConfigKey};
use apvm_core::Error;
use apvm_core::config_io::load_config_file_raw;

use super::setting::Setting;
use super::{ConfigAction, ExposureCheck, Removal, parse_key, remove, store};
use crate::commands::inventory::{Console, Failure};
use crate::commands::json::Reply;
use crate::paths::Paths;
use crate::sanitize::{SanitizeResult, sanitize_value};

/// Code of a config file that could not be changed.
const CONFIG_FAILED: &str = "config_failed";

/// What the document says of a key apvm does not know.
const UNKNOWN_KEY: &str =
    "unknown config key: use token, cache-dir, cache, container or container-engine";

/// Where the config file is: the document of `config path`.
#[derive(Serialize)]
struct Location {
    /// Its path.
    config_file: String,
    /// Whether it exists; without it every setting has its default.
    exists: bool,
}

impl Location {
    /// The location `path`, checked on disk.
    fn of(path: &Path) -> Self {
        Self {
            config_file: path.display().to_string(),
            exists: path.exists(),
        }
    }
}

/// The document of `config`.
#[derive(Serialize)]
struct Show {
    /// The config file.
    #[serde(flatten)]
    location: Location,
    /// Every setting, in the order of the text output.
    settings: Vec<Setting>,
}

/// The document of `config unset`.
#[derive(Serialize)]
struct Unset {
    /// The setting, now the default one.
    #[serde(flatten)]
    setting: Setting,
    /// Whether the config file set it.
    was_set: bool,
    /// Whether the file was deleted, as it set nothing else.
    config_file_removed: bool,
}

/// The `--json` answer of `config` with `action`.
///
/// # Arguments
///
/// * `action` - The subcommand, `None` to show every setting
/// * `paths` - The APVM home's paths
/// * `console` - The run's console, for the notices
/// * `check` - The check due after a save
///
/// # Errors
///
/// - [`Failure::Redacted`]: an unknown key, a refused value, or a config
///   file that cannot be read or parsed
/// - [`Failure::Command`]: the file could not be written or deleted
pub fn reply(
    action: Option<&ConfigAction>,
    paths: &Paths,
    console: &mut Console<'_>,
    check: ExposureCheck,
) -> Result<Reply, Failure> {
    let path = paths.config_file();
    match action {
        None => show(path),
        Some(ConfigAction::Get { key }) => get(key, path),
        Some(ConfigAction::Set { key, value }) => set(key, value, path, console, check),
        Some(ConfigAction::Unset { key }) => unset(key, path, console, check),
        Some(ConfigAction::Path) => Reply::document(&Location::of(path), Ok(())),
    }
}

/// Every setting, and where the file is.
///
/// # Errors
///
/// [`Failure::Redacted`]: the file cannot be read or parsed.
fn show(path: &Path) -> Result<Reply, Failure> {
    let file = read(path)?;
    let settings = ConfigKey::all()
        .iter()
        .map(|key| Setting::of(*key, &file))
        .collect();
    let location = Location::of(path);
    Reply::document(&Show { location, settings }, Ok(()))
}

/// The setting `key`.
///
/// # Errors
///
/// [`Failure::Redacted`]: an unknown key, or an unusable file.
fn get(key: &str, path: &Path) -> Result<Reply, Failure> {
    let key = known(key)?;
    Reply::document(&Setting::of(key, &read(path)?), Ok(()))
}

/// Save `value` as the setting `key`, and show it as stored.
///
/// # Errors
///
/// [`Failure::Redacted`]: an unknown key, a refused value, or an unusable
/// file. [`Failure::Command`]: the file could not be written.
fn set(
    key: &str,
    value: &str,
    path: &Path,
    console: &mut Console<'_>,
    check: ExposureCheck,
) -> Result<Reply, Failure> {
    let key = known(key)?;
    let value = accepted(key, value, console)?;
    let mut file = read(path)?;
    store(key, value, &mut file, path).map_err(not_changed)?;
    tell_exposure(check(&file, path), console);
    Reply::document(&Setting::of(key, &file), Ok(()))
}

/// Go back to the default of the setting `key`, and show it.
///
/// # Errors
///
/// [`Failure::Redacted`]: an unknown key, or an unusable file.
/// [`Failure::Command`]: the file could not be written or deleted.
fn unset(
    key: &str,
    path: &Path,
    console: &mut Console<'_>,
    check: ExposureCheck,
) -> Result<Reply, Failure> {
    let key = known(key)?;
    let mut file = read(path)?;
    let removal = remove(key, &mut file, path).map_err(not_changed)?;
    if removal == Removal::Saved {
        tell_exposure(check(&file, path), console);
    }
    let document = Unset {
        setting: Setting::of(key, &file),
        was_set: removal != Removal::NotSet,
        config_file_removed: removal == Removal::FileDeleted,
    };
    Reply::document(&document, Ok(()))
}

/// The key typed as `key`.
///
/// # Errors
///
/// [`Failure::Redacted`] when there is no such key.
fn known(key: &str) -> Result<ConfigKey, Failure> {
    parse_key(key).map_err(|error| Failure::Redacted {
        error,
        message: UNKNOWN_KEY,
    })
}

/// `value` as it is saved for `key`, with a notice when it is doubtful.
///
/// # Errors
///
/// [`Failure::Redacted`] when it is refused.
fn accepted(key: ConfigKey, value: &str, console: &mut Console<'_>) -> Result<String, Failure> {
    match sanitize_value(key, value) {
        SanitizeResult::Ok(value) => Ok(value),
        // Only a token has one, and it is fixed text.
        SanitizeResult::Warning { value, message } => {
            (console.err)(&format!("Warning: {message}\n"));
            console.note("unknown_token_prefix", &message);
            Ok(value)
        }
        SanitizeResult::Error(reason) => Err(Failure::Redacted {
            error: Error::Config(reason),
            message: valid_values(key),
        }),
    }
}

/// What the document says of a value refused for `key`: the valid ones.
fn valid_values(key: ConfigKey) -> &'static str {
    match key {
        ConfigKey::Token => {
            "refused value for token: it must not be empty nor have line breaks, control or \
             non-ASCII characters ('apvm config unset token' removes a stored one)"
        }
        ConfigKey::CacheDir => {
            "refused value for cache-dir: it must be the path of a directory \
             ('apvm config unset cache-dir' goes back to the default one)"
        }
        ConfigKey::Cache => "refused value for cache: use true or false",
        ConfigKey::Container => "refused value for container: use true or false",
        ConfigKey::ContainerEngine => {
            "refused value for container-engine: use docker or podman \
             ('apvm config unset container-engine' goes back to whichever answers)"
        }
    }
}

/// What the config file holds.
///
/// # Errors
///
/// [`Failure::unusable_config`]'s, which does not quote the file.
fn read(path: &Path) -> Result<ConfigFile, Failure> {
    load_config_file_raw(path).map_err(Failure::unusable_config)
}

/// The failure of a change that could not be saved. The `error` of a write or
/// deletion names the file, never its content.
fn not_changed(error: Error) -> Failure {
    Failure::command(error, CONFIG_FAILED)
}

/// Tell the `warning` of an [`ExposureCheck`], if it has one.
fn tell_exposure(warning: Option<String>, console: &mut Console<'_>) {
    if let Some(message) = warning {
        console.notice("config_exposed", &message);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::super::exposure_warning;
    use super::*;
    use crate::commands::inventory::{Note, Recorder};
    use crate::commands::json::finish;
    use crate::defaults;

    /// An APVM home that is deleted with it.
    struct Home {
        /// Keeps the directory.
        _dir: TempDir,
        /// Its paths.
        paths: Paths,
    }

    /// What a run printed.
    struct Ran {
        /// The document.
        document: Value,
        /// The diagnostics.
        err: String,
        /// The notices of the document.
        notices: Vec<Note>,
        /// The failure.
        failure: Option<Failure>,
    }

    impl Home {
        /// A home whose config file holds `config`, or without one.
        fn new(config: Option<&str>) -> Self {
            let dir = TempDir::new().expect("temp dir");
            let paths = Paths::new(dir.path().to_path_buf());
            if let Some(config) = config {
                std::fs::write(paths.config_file(), config).expect("config file");
            }
            Self { _dir: dir, paths }
        }

        /// Run `config` with `action`, document printed.
        fn run(&self, action: Option<ConfigAction>) -> Ran {
            self.run_checking(action, exposure_warning)
        }

        /// [`Self::run`] with another check after a save.
        fn run_checking(&self, action: Option<ConfigAction>, check: ExposureCheck) -> Ran {
            let mut recorder = Recorder::new();
            let result = recorder.run(None, |console| {
                let reply = reply(action.as_ref(), &self.paths, console, check);
                finish(reply, console)
            });
            Ran {
                document: serde_json::from_str(&recorder.out).expect("one document"),
                err: recorder.err,
                notices: recorder.notices,
                failure: result.err(),
            }
        }

        /// What the config file holds, `None` without one.
        fn config(&self) -> Option<String> {
            std::fs::read_to_string(self.paths.config_file()).ok()
        }
    }

    /// `config set <key> <value>`.
    fn set_to(key: &str, value: &str) -> Option<ConfigAction> {
        let (key, value) = (key.to_string(), value.to_string());
        Some(ConfigAction::Set { key, value })
    }

    /// `config get <key>`.
    fn get_of(key: &str) -> Option<ConfigAction> {
        Some(ConfigAction::Get { key: key.into() })
    }

    /// `config unset <key>`.
    fn unset_of(key: &str) -> Option<ConfigAction> {
        Some(ConfigAction::Unset { key: key.into() })
    }

    #[test]
    fn show_has_the_file_and_every_setting() {
        let home = Home::new(Some(r#"{"github_token": "ghp_ABCDEFGHIJKLMNOP"}"#));
        let path = home.paths.config_file().display().to_string();
        let setting = |key: &str, value: &str, source: &str, masked: bool| json!({"key": key, "value": value, "source": source, "masked": masked});
        let cache_dir = defaults::default_cache_dir().display().to_string();
        assert_eq!(
            home.run(None).document,
            json!({"schema": 1, "config_file": path, "exists": true, "settings": [
                setting("token", "ghp_***...MNOP", "file", true),
                setting("cache-dir", &cache_dir, "default", false),
                setting("cache", "true", "default", false),
                setting("container", "false", "default", false),
                {"key": "container-engine", "value": null, "source": "default", "masked": false},
            ]})
        );
    }

    #[test]
    fn path_tells_whether_the_file_exists_even_a_corrupt_one() {
        for (config, exists) in [(None, false), (Some("{ not json"), true)] {
            let home = Home::new(config);
            let path = home.paths.config_file().display().to_string();
            assert_eq!(
                home.run(Some(ConfigAction::Path)).document,
                json!({"schema": 1, "config_file": path, "exists": exists})
            );
        }
    }

    #[test]
    fn set_shows_the_value_as_stored() {
        let home = Home::new(None);
        let ran = home.run(set_to("cache", " OFF "));
        assert_eq!(
            ran.document,
            json!({"schema": 1, "key": "cache", "value": "false", "source": "file", "masked": false})
        );
        assert_eq!(home.run(get_of("cache")).document, ran.document);
        assert_eq!(ran.err, "");
    }

    #[test]
    fn a_doubtful_token_is_saved_with_a_notice_and_the_texts_warning() {
        let home = Home::new(None);
        let ran = home.run(set_to("token", "custom-token-1234567890"));
        assert_eq!(ran.document["value"], "***...7890");
        assert_eq!(ran.document["notices"][0]["kind"], "unknown_token_prefix");
        let message = &ran.notices[0].message;
        assert!(message.starts_with("Token doesn't start with"), "{message}");
        assert_eq!(ran.err, format!("Warning: {message}\n"));
        assert!(home.config().expect("saved").contains("1234567890"));
    }

    #[test]
    fn unset_shows_the_default_and_what_became_of_the_file() {
        let home = Home::new(Some(
            r#"{"github_token": "ghp_ABCDEFGHIJKLMNOP", "cache_enabled": false}"#,
        ));
        let token = |was_set: bool, removed: bool| {
            json!({"schema": 1, "key": "token", "value": null, "source": "default",
                   "masked": false, "was_set": was_set, "config_file_removed": removed})
        };
        assert_eq!(home.run(unset_of("token")).document, token(true, false));
        assert_eq!(home.run(unset_of("token")).document, token(false, false));

        let ran = home.run(unset_of("cache"));
        assert_eq!(ran.document["value"], "true");
        assert_eq!(ran.document["config_file_removed"], true);
        assert_eq!(home.config(), None);

        let ran = home.run(unset_of("token"));
        assert_eq!(ran.document, token(false, false));
        assert!(ran.failure.is_none());
    }

    #[test]
    fn a_refused_command_never_repeats_what_was_typed() {
        const TYPED: &str = "gHp_Secret";
        let home = Home::new(None);
        for (action, message) in [
            (get_of(TYPED), UNKNOWN_KEY),
            (unset_of(TYPED), UNKNOWN_KEY),
            (set_to(TYPED, "token"), UNKNOWN_KEY),
            (set_to("cache", TYPED), valid_values(ConfigKey::Cache)),
            (
                set_to("token", "gHp_Secret\u{e9}"),
                valid_values(ConfigKey::Token),
            ),
            (set_to("token", "  "), valid_values(ConfigKey::Token)),
            (set_to("cache-dir", ""), valid_values(ConfigKey::CacheDir)),
            (
                set_to("container", TYPED),
                valid_values(ConfigKey::Container),
            ),
            (
                set_to("container-engine", TYPED),
                valid_values(ConfigKey::ContainerEngine),
            ),
        ] {
            let ran = home.run(action);
            let error = json!({"code": "invalid_input", "message": message, "problems": []});
            assert_eq!(ran.document, json!({"schema": 1, "error": error}));
            assert!(matches!(ran.failure, Some(Failure::Redacted { .. })));
            assert_eq!(home.config(), None, "{message}");
        }
    }

    #[test]
    fn the_fixed_messages_name_every_key() {
        for key in ConfigKey::all() {
            assert!(UNKNOWN_KEY.contains(key.as_str()), "{key}");
            let start = format!("refused value for {key}:");
            assert!(valid_values(*key).starts_with(&start), "{key}");
        }
    }

    #[test]
    fn an_unusable_file_is_not_quoted_nor_changed() {
        for config in [
            r#"{"cache_enabled": "gHp_Secret"}"#,
            r#"{"github_token": "gHp_Secret"#,
            r#""gHp_Secret""#,
        ] {
            let home = Home::new(Some(config));
            for action in [
                None,
                get_of("token"),
                set_to("cache", "true"),
                unset_of("token"),
            ] {
                let ran = home.run(action);
                assert_eq!(ran.document["error"]["code"], "invalid_input");
                let text = ran.document.to_string().to_lowercase();
                assert!(!text.contains("secret"), "{text}");
                assert_eq!(home.config().as_deref(), Some(config));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_change_that_cannot_be_saved_is_config_failed() {
        let home = Home::new(None);
        // Reads as no file, and cannot be written: its directory is missing.
        let missing = home
            .paths
            .config_file()
            .with_file_name("missing/config.json");
        std::os::unix::fs::symlink(missing, home.paths.config_file()).expect("symlink");
        let ran = home.run(set_to("token", "custom-token-1234567890"));
        assert_eq!(ran.document["error"]["code"], "config_failed");
        // Told before the failure.
        assert_eq!(ran.document["notices"][0]["kind"], "unknown_token_prefix");
        assert!(!ran.document.to_string().contains("1234567890"));
        let failure = ran.failure.expect("a failure").to_string();
        assert!(failure.contains("Failed to write config file"), "{failure}");
    }

    #[test]
    fn set_and_unset_tell_that_others_can_read_the_token_they_saved() {
        let home = Home::new(Some(r#"{"cache_enabled": false}"#));
        let check: ExposureCheck = |saved, path| {
            assert!(path.exists(), "asked after the save");
            saved.get(ConfigKey::Token).map(|_| "exposed".to_string())
        };
        let notices = json!([{"kind": "config_exposed", "message": "exposed"}]);
        for action in [
            set_to("token", "ghp_ABCDEFGHIJKLMNOP"),
            unset_of("cache"),
            set_to("cache", "true"),
        ] {
            let ran = home.run_checking(action, check);
            assert_eq!(ran.document["notices"], notices);
            assert!(ran.err.ends_with("exposed\n"), "{}", ran.err);
        }
        // Nothing saved that others could read.
        for action in [
            None,
            get_of("token"),
            unset_of("cache-dir"),
            unset_of("token"),
        ] {
            let ran = home.run_checking(action, check);
            assert_eq!(ran.document["notices"], Value::Null);
        }
    }
}

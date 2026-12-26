//! A setting as `apvm config` shows it, in text and in `--json`.
//!
//! The only place that turns a stored value into something shown. The fields
//! are private to this module, so a [`Setting`] is always made by
//! [`Setting::of`], which masks a secret.

use std::fmt;

use serde::{Serialize, Serializer};

use apvm_config::{ConfigFile, ConfigKey};

use super::{NOT_SET, default_value, mask_token};

/// A setting that is safe to show: never holds a stored secret.
#[derive(Debug, Serialize)]
pub struct Setting {
    /// The setting.
    #[serde(serialize_with = "key_name")]
    key: ConfigKey,
    /// Its value, or the default one; `None` when there is neither (token).
    value: Option<String>,
    /// Where the value comes from.
    source: Source,
    /// Whether `value` is a secret's mask instead of the value.
    masked: bool,
}

/// Where the value of a [`Setting`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    /// The config file.
    File,
    /// The file does not set it.
    Default,
}

impl Setting {
    /// The setting `key` as `file` has it, masked when it is a secret.
    /// Environment variables are not taken into account.
    ///
    /// # Arguments
    ///
    /// * `key` - The setting
    /// * `file` - What the config file holds
    pub fn of(key: ConfigKey, file: &ConfigFile) -> Self {
        match file.get(key) {
            Some(secret) if key.is_sensitive() => Self {
                key,
                value: Some(mask_token(&secret)),
                source: Source::File,
                masked: true,
            },
            Some(value) => Self {
                key,
                value: Some(value),
                source: Source::File,
                masked: false,
            },
            None => Self {
                key,
                value: default_value(key),
                source: Source::Default,
                masked: false,
            },
        }
    }

    /// Whether the config file does not set it.
    pub fn is_default(&self) -> bool {
        self.source == Source::Default
    }
}

impl fmt::Display for Setting {
    /// The value as the text output shows it, [`NOT_SET`] when there is none.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.value.as_deref().unwrap_or(NOT_SET))
    }
}

/// Serialize a key as the name typed on the command line.
///
/// # Errors
///
/// The serializer's.
fn key_name<S: Serializer>(key: &ConfigKey, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(key.as_str())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_secret_is_masked_however_it_is_shown() {
        let mut file = ConfigFile::default();
        file.set(ConfigKey::Token, "ghp_ABCDEFGHIJKLMNOP".to_string());
        let setting = Setting::of(ConfigKey::Token, &file);
        assert_eq!(
            json!(setting),
            json!({"key": "token", "value": "ghp_***...MNOP", "source": "file", "masked": true})
        );
        assert_eq!(setting.to_string(), "ghp_***...MNOP");
        assert!(!format!("{setting:?}").contains("ABCDEFGH"));
        assert!(!setting.is_default());
    }

    #[test]
    fn every_sensitive_key_is_masked_and_no_other() {
        for key in ConfigKey::all() {
            let mut file = ConfigFile::default();
            file.set(*key, "true".to_string());
            let setting = Setting::of(*key, &file);
            assert_eq!(setting.masked, key.is_sensitive(), "{key}");
            let expected = if key.is_sensitive() { "***" } else { "true" };
            assert_eq!(setting.to_string(), expected, "{key}");
        }
    }

    #[test]
    fn a_token_that_is_not_set_has_no_value() {
        let setting = Setting::of(ConfigKey::Token, &ConfigFile::default());
        assert_eq!(
            json!(setting),
            json!({"key": "token", "value": null, "source": "default", "masked": false})
        );
        assert_eq!(setting.to_string(), "(not set)");
        assert!(setting.is_default());
    }

    #[test]
    fn other_keys_have_their_default() {
        let setting = Setting::of(ConfigKey::Cache, &ConfigFile::default());
        assert_eq!(
            json!(setting),
            json!({"key": "cache", "value": "true", "source": "default", "masked": false})
        );
    }
}

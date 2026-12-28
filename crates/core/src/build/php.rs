//! The PHP a build on this system runs with, against the lowest one its
//! plugin supports.
//!
//! Composer picks libraries for the PHP it runs with: a zip built with a newer
//! PHP than the plugin's lowest one may not work on sites that have the lowest
//! one. Unless the plugin's `composer.json` names the PHP to pick for
//! (`config.platform.php`): then that one counts, whatever runs Composer. All
//! versions are read, never assumed; when one of the first two is not known,
//! there is nothing to say.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use apvm_container::Php;
use apvm_sites::PluginHeaders;
use apvm_sites::package::HEADER_BYTES;
use serde_json::Value;

use super::plugins::Builder;

/// The most read of a `composer.json`, whose author may not be trusted. Real
/// ones have a few KiB.
const COMPOSER_JSON_BYTES: usize = 1024 * 1024;

/// A PHP version, as far as it decides what runs: `8.3` of `8.3.38`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhpVersion {
    /// 8 of `8.3`.
    pub major: u32,
    /// 3 of `8.3`.
    pub minor: u32,
}

impl From<Php> for PhpVersion {
    /// The version of a container's PHP.
    fn from(php: Php) -> Self {
        let (major, minor) = php.number();
        Self { major, minor }
    }
}

/// `8.3`
impl fmt::Display for PhpVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A build runs with another PHP than the lowest one its plugin supports, and
/// that can matter to the zip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PhpDiffers {
    /// The PHP Composer runs with on this system.
    pub used: PhpVersion,
    /// The lowest PHP the plugin supports at the commit built: its header
    /// `Requires PHP`.
    pub lowest: PhpVersion,
    /// The PHP Composer picks libraries for in place of [`Self::used`], when
    /// the plugin's `composer.json` names one (`config.platform.php`).
    pub pinned: Option<PhpVersion>,
    /// The PHP of a container, where one is a way out: `None` when it would
    /// have this system's PHP too, when no container has one for the plugin,
    /// and when Composer picks for a newer PHP than the lowest because of
    /// [`Self::pinned`], which holds in a container too.
    pub container: Option<Php>,
}

impl PhpDiffers {
    /// Compare them. A PHP newer than the lowest one does nothing to the
    /// libraries of a plugin that pins the lowest one, or one before it. An
    /// older PHP still matters then: it runs the build's scripts.
    ///
    /// # Arguments
    ///
    /// * `used` - The PHP of the build
    /// * `lowest` - The plugin's lowest one
    /// * `pinned` - The one its `composer.json` names, if any
    ///
    /// # Returns
    ///
    /// `None` when `used` is the lowest one, or a newer one that does not
    /// matter.
    #[must_use]
    pub fn between(
        used: PhpVersion,
        lowest: PhpVersion,
        pinned: Option<PhpVersion>,
    ) -> Option<Self> {
        let is_pinned_low = pinned.is_some_and(|pinned| pinned <= lowest);
        let matters = used < lowest || (used > lowest && !is_pinned_low);
        // A newer PHP that matters with a pin: the pin is what matters
        let is_pin_to_blame = used > lowest && pinned.is_some();
        let container = Php::at_least(lowest.major, lowest.minor)
            .filter(|&php| !is_pin_to_blame && PhpVersion::from(php) != used);
        matters.then_some(Self {
            used,
            lowest,
            pinned,
            container,
        })
    }
}

/// The lowest PHP the checked-out plugin supports: the header `Requires PHP`
/// of its main file, read as WordPress reads it.
///
/// # Arguments
///
/// * `builder` - The plugin's builder, which names the file
///   ([`Builder::main_file`])
/// * `checkout` - The checked-out repository root
///
/// # Returns
///
/// `None` when the file or the header is missing or unreadable, or the header
/// asks for none ([`parse_header`]).
pub(crate) fn lowest_php(builder: &dyn Builder, checkout: &Path) -> Option<PhpVersion> {
    let file = checkout.join(builder.main_file()?);
    let headers = PluginHeaders::parse(&start_of(&file, HEADER_BYTES)?)?;
    parse_header(&headers.requires_php?)
}

/// The PHP the checked-out plugin makes Composer pick libraries for:
/// `config.platform.php` of the `composer.json` in the directory the build
/// commands run in. Only read, as Composer would run code of the checkout.
///
/// # Arguments
///
/// * `builder` - The plugin's builder ([`Builder::build_subdirectory`])
/// * `checkout` - The checked-out repository root
///
/// # Returns
///
/// `None` when the file names none, or can't be read as [`start_of`] does.
pub(crate) fn pinned_php(builder: &dyn Builder, checkout: &Path) -> Option<PhpVersion> {
    let dir = checkout.join(builder.build_subdirectory().unwrap_or_default());
    parse_composer_json(&start_of(&dir.join("composer.json"), COMPOSER_JSON_BYTES)?)
}

/// The first `most` bytes of `file`; `None` when it can't be read or is no
/// regular file. A link is not followed, as it could lead out of the checkout,
/// and a pipe could block forever.
pub(super) fn start_of(file: &Path, most: usize) -> Option<Vec<u8>> {
    if !file.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut start = Vec::new();
    let file = File::open(file).ok()?;
    file.take(most as u64).read_to_end(&mut start).ok()?;
    Some(start)
}

/// The lowest PHP that WordPress takes for a `Requires PHP` header. It gives
/// the value to PHP's `version_compare`: `8` is 8.0, `8.1+` and `8.1 or later`
/// are 8.1, and one that does not start with a digit, such as `>=8.1`, lets
/// every PHP pass. Only numbers are taken, so nothing else a plugin may write
/// there is ever repeated.
///
/// Source: <https://developer.wordpress.org/reference/functions/is_php_version_compatible/>,
/// <https://www.php.net/version_compare>
///
/// # Arguments
///
/// * `value` - The header's value, without space around it
///
/// # Returns
///
/// `None` when every PHP passes, or a number is absurd.
fn parse_header(value: &str) -> Option<PhpVersion> {
    /// What `version_compare` takes for a dot.
    const DOTS: [char; 4] = ['.', '-', '_', '+'];
    let (major, rest) = split_digits(value);
    let (minor, _) = split_digits(rest.trim_start_matches(DOTS));
    let major = major.parse().ok().filter(|&major| major > 0)?;
    let minor = if minor.is_empty() {
        0
    } else {
        minor.parse().ok()?
    };
    Some(PhpVersion { major, minor })
}

/// The digits that `text` starts with, and the rest.
fn split_digits(text: &str) -> (&str, &str) {
    let end = text.find(|c: char| !c.is_ascii_digit());
    text.split_at(end.unwrap_or(text.len()))
}

/// A plain version, `7.4` or `7.4.33`, and nothing else.
///
/// # Arguments
///
/// * `value` - The text
fn parse_plain(value: &str) -> Option<PhpVersion> {
    let mut parts = value.split('.');
    let version = major_minor(&mut parts)?;
    let has_patch_or_ends = parts.next().is_none_or(|patch| number(patch).is_some());
    (has_patch_or_ends && parts.next().is_none()).then_some(version)
}

/// `config.platform.php` of a `composer.json`. Composer takes `7` for `7.0`,
/// and ignores or refuses anything but text.
///
/// # Arguments
///
/// * `json` - The file's bytes
///
/// # Returns
///
/// `None` when it is missing, no version, or the bytes are no JSON.
fn parse_composer_json(json: &[u8]) -> Option<PhpVersion> {
    let json: Value = serde_json::from_slice(json).ok()?;
    let pinned = json.pointer("/config/platform/php")?.as_str()?;
    let only_major = number(pinned).map(|major| PhpVersion { major, minor: 0 });
    only_major.or_else(|| parse_plain(pinned))
}

/// The PHP named by what `composer --version` or `php --version` printed: the
/// first line that starts `PHP version 8.3.38` (Composer) or `PHP 8.3.38`.
/// Others, such as a `PHP Warning:` before it, are passed over.
///
/// # Arguments
///
/// * `printed` - What the command printed
pub(super) fn parse_printed(printed: &str) -> Option<PhpVersion> {
    printed.lines().find_map(|line| {
        let version = line.strip_prefix("PHP ")?;
        let version = version.strip_prefix("version ").unwrap_or(version);
        major_minor(&mut version.split('.'))
    })
}

/// The first two of the `.`-separated `parts` of a version.
fn major_minor<'t>(parts: &mut impl Iterator<Item = &'t str>) -> Option<PhpVersion> {
    Some(PhpVersion {
        major: number(parts.next()?)?,
        minor: number(parts.next()?)?,
    })
}

/// `text` as a number, if it is digits only (`parse` alone takes `+7`).
fn number(text: &str) -> Option<u32> {
    let is_digits = text.bytes().all(|byte| byte.is_ascii_digit());
    is_digits.then(|| text.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::plugins::{BackWPupBuilder, ImagifyBuilder, WpRocketBuilder};

    /// The version `major.minor`.
    fn php(major: u32, minor: u32) -> PhpVersion {
        PhpVersion { major, minor }
    }

    #[test]
    fn a_header_asks_for_what_wordpress_makes_of_it() {
        // The lowest PHP that `version_compare` of PHP 8.3 lets pass, but for
        // the absurd numbers
        for (value, expected) in [
            ("7.4", Some(php(7, 4))),
            ("7.4.33", Some(php(7, 4))),
            ("8.0", Some(php(8, 0))),
            ("10.12", Some(php(10, 12))),
            ("08.01", Some(php(8, 1))),
            ("8", Some(php(8, 0))),
            ("8.", Some(php(8, 0))),
            ("8.x", Some(php(8, 0))),
            ("8x1", Some(php(8, 0))),
            ("8 or 9", Some(php(8, 0))),
            ("8,1", Some(php(8, 0))),
            ("8.1.", Some(php(8, 1))),
            ("8.1+", Some(php(8, 1))),
            ("8-1", Some(php(8, 1))),
            ("8..1", Some(php(8, 1))),
            ("8.1.x", Some(php(8, 1))),
            ("8.1RC1", Some(php(8, 1))),
            ("7.4.1.2", Some(php(7, 4))),
            ("7.4 or later", Some(php(7, 4))),
            ("7.4; rm -rf /", Some(php(7, 4))),
            // Every PHP passes
            (">=8.1", None),
            ("^8.1", None),
            ("+7.4", None),
            ("v8.1", None),
            ("PHP 8.1", None),
            (".4", None),
            ("$(id).4", None),
            ("\u{0667}.4", None),
            ("new", None),
            ("0", None),
            ("", None),
            ("99999999999.4", None),
            ("8.99999999999", None),
        ] {
            assert_eq!(parse_header(value), expected, "{value:?}");
        }
    }

    #[test]
    fn the_php_is_found_in_what_composer_and_php_print() {
        for (printed, expected) in [
            (
                "Composer version 2.11.3 2026-11-24 10:14:18\n\
                 PHP version 8.3.38 (/usr/bin/php8.3)\n",
                Some(php(8, 3)),
            ),
            ("PHP version 7.4.33 (C:\\php\\php.exe)\r\n", Some(php(7, 4))),
            (
                "PHP 8.1.2-1ubuntu2.22 (cli) (built: Jul 15 2025) (NTS)\nCopyright (c) The PHP \
                 Group\n",
                Some(php(8, 1)),
            ),
            (
                "PHP Warning:  Module \"zip\" is already loaded in Unknown on line 0\n\
                 PHP 8.5.0RC1 (cli)\n",
                Some(php(8, 5)),
            ),
            // Before Composer 2.7.
            ("Composer version 2.2.24 2024-06-10 22:51:52\n", None),
            ("Your PHP version 8.3.38 is old\n", None),
            ("PHP version unknown\n", None),
            ("", None),
        ] {
            assert_eq!(parse_printed(printed), expected, "{printed:?}");
        }
    }

    #[test]
    fn a_newer_php_matters_unless_the_plugin_pins_its_lowest_one() {
        let lowest = php(8, 0);
        let in_container = Some(Php::V8_0);
        for (used, pinned, matters) in [
            (php(8, 0), None, false),
            (php(8, 0), Some(php(8, 2)), false),
            (php(8, 3), None, true),
            (php(9, 0), None, true),
            (php(8, 3), Some(php(8, 0)), false),
            (php(8, 3), Some(php(7, 4)), false),
            (php(8, 3), Some(php(8, 1)), true),
            (php(8, 3), Some(php(8, 4)), true),
            // An older one runs the scripts, whatever is pinned.
            (php(7, 4), None, true),
            (php(7, 4), Some(php(8, 0)), true),
            (php(7, 4), Some(php(7, 4)), true),
        ] {
            let is_pinned_high = used > lowest && pinned.is_some();
            let differs = matters.then_some(PhpDiffers {
                used,
                lowest,
                pinned,
                container: in_container.filter(|_| !is_pinned_high),
            });
            let found = PhpDiffers::between(used, lowest, pinned);
            assert_eq!(found, differs, "{used} {pinned:?}");
        }
        assert_eq!(php(8, 10).to_string(), "8.10");
    }

    #[test]
    fn a_container_is_a_way_out_only_with_another_php_than_the_systems() {
        for (used, lowest, pinned, container) in [
            (php(8, 3), php(7, 4), None, Some(Php::V7_4)),
            (php(7, 4), php(8, 1), None, Some(Php::V8_1)),
            // It has none before 7.4
            (php(8, 3), php(7, 2), None, Some(Php::V7_4)),
            (php(7, 4), php(7, 2), None, None),
            (php(5, 6), php(7, 2), Some(php(7, 2)), Some(Php::V7_4)),
            // Nor one that new
            (php(8, 3), php(8, 9), None, None),
            // The pin holds there too, but does not run the scripts
            (php(8, 3), php(7, 4), Some(php(8, 2)), None),
            (php(8, 1), php(7, 4), Some(php(8, 2)), None),
            (php(7, 4), php(8, 0), Some(php(8, 2)), Some(Php::V8_0)),
        ] {
            let found = PhpDiffers::between(used, lowest, pinned).expect("they differ");
            assert_eq!(found.container, container, "{used} {lowest} {pinned:?}");
        }
    }

    #[test]
    fn the_pinned_php_is_text_with_a_version_or_it_is_absent() {
        for (json, expected) in [
            (r#"{"config":{"platform":{"php":"7.4"}}}"#, Some(php(7, 4))),
            (
                r#"{"config":{"platform":{"php":"8.2.5"}}}"#,
                Some(php(8, 2)),
            ),
            (r#"{"config":{"platform":{"php":"7"}}}"#, Some(php(7, 0))),
            (r#"{"config":{"platform":{"php":7.4}}}"#, None),
            (r#"{"config":{"platform":{"php":false}}}"#, None),
            (r#"{"config":{"platform":{"php":["7.4"]}}}"#, None),
            (r#"{"config":{"platform":{"php":""}}}"#, None),
            (r#"{"config":{"platform":{"php":"7.4.*"}}}"#, None),
            (r#"{"config":{"platform":{"php":"8.1+"}}}"#, None),
            (r#"{"config":{"platform":{"php":">=7.4"}}}"#, None),
            (r#"{"config":{"platform":{"ext-zip":"7.4"}}}"#, None),
            (r#"{"config":{"platform":"7.4"}}"#, None),
            (r#"{"config":[]}"#, None),
            // What the plugin needs is not what Composer picks for.
            (r#"{"require":{"php":">=7.4"}}"#, None),
            (r#"{"config":{"platform":{"php":"7.4"}}"#, None),
            ("[]", None),
            ("", None),
        ] {
            assert_eq!(parse_composer_json(json.as_bytes()), expected, "{json}");
        }
        assert_eq!(parse_composer_json(b"\xff\xfe"), None);
        let deep = "[".repeat(100_000);
        assert_eq!(parse_composer_json(deep.as_bytes()), None);
    }

    /// A `composer.json` that pins PHP 7.4.
    const PINS_7_4: &str = r#"{"config":{"platform":{"php":"7.4"}}}"#;

    #[test]
    fn every_plugin_pins_in_the_composer_json_beside_its_build() {
        for builder in [
            &WpRocketBuilder as &dyn Builder,
            &ImagifyBuilder,
            &BackWPupBuilder,
        ] {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(pinned_php(builder, dir.path()), None, "no file");
            std::fs::write(dir.path().join("composer.json"), PINS_7_4).unwrap();
            assert_eq!(pinned_php(builder, dir.path()), Some(php(7, 4)));
        }
    }

    #[test]
    fn a_huge_composer_json_pins_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("composer.json");
        for (spaces, expected) in [
            (COMPOSER_JSON_BYTES - PINS_7_4.len(), Some(php(7, 4))),
            (COMPOSER_JSON_BYTES, None),
        ] {
            std::fs::write(&file, " ".repeat(spaces) + PINS_7_4).unwrap();
            let pinned = pinned_php(&BackWPupBuilder, dir.path());
            assert_eq!(pinned, expected, "{spaces}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = |name: &str, content: &str| {
            let target = outside.path().join(name);
            std::fs::write(&target, content).unwrap();
            std::os::unix::fs::symlink(target, dir.path().join(name)).unwrap();
        };
        link("composer.json", PINS_7_4);
        link("imagify.php", &plugin(" * Requires PHP: 7.4\n"));
        assert_eq!(pinned_php(&ImagifyBuilder, dir.path()), None);
        assert_eq!(lowest_php(&ImagifyBuilder, dir.path()), None);
    }

    /// The main file of a plugin whose header has `line`.
    fn plugin(line: &str) -> String {
        format!("<?php\n/**\n * Plugin Name: X\n{line} * Version: 1.0\n */\n")
    }

    #[test]
    fn every_plugin_has_the_lowest_php_of_its_own_main_file() {
        for (builder, file) in [
            (&WpRocketBuilder as &dyn Builder, "wp-rocket.php"),
            (&ImagifyBuilder, "imagify.php"),
            (&BackWPupBuilder, "backwpup.php"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(lowest_php(builder, dir.path()), None, "no {file}");
            for (line, expected) in [
                (" * Requires PHP: 7.4\n", Some(php(7, 4))),
                (" * Requires PHP: 8.2\r\n", Some(php(8, 2))),
                (" * Requires PHP: 8 \n", Some(php(8, 0))),
                (" * Requires PHP: new\n", None),
                ("", None),
            ] {
                std::fs::write(dir.path().join(file), plugin(line)).unwrap();
                assert_eq!(lowest_php(builder, dir.path()), expected, "{file} {line:?}");
            }
        }
    }

    #[test]
    fn a_main_file_that_is_no_file_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("imagify.php")).unwrap();
        assert_eq!(lowest_php(&ImagifyBuilder, dir.path()), None);
    }

    /// Read, it would block until somebody writes into it.
    #[cfg(unix)]
    #[test]
    fn a_main_file_that_is_a_pipe_blocks_nothing() {
        crate::process::test_support::must_end(|| {
            let dir = tempfile::tempdir().unwrap();
            let pipe = dir.path().join("imagify.php");
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
            assert_eq!(lowest_php(&ImagifyBuilder, dir.path()), None);
        });
    }
}

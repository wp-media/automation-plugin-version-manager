//! The PHP a build on this system runs with, against the lowest one its
//! plugin supports.
//!
//! Composer picks libraries for the PHP it runs with: a zip built with a newer
//! PHP than the plugin's lowest one may not work on sites that have the lowest
//! one. Both versions are read, never assumed; when one is not known, there is
//! nothing to say.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use apvm_sites::PluginHeaders;
use apvm_sites::package::HEADER_BYTES;

use super::plugins::Builder;

/// A PHP version, as far as it decides what runs: `8.3` of `8.3.38`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhpVersion {
    /// 8 of `8.3`.
    pub major: u32,
    /// 3 of `8.3`.
    pub minor: u32,
}

/// `8.3`
impl fmt::Display for PhpVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A build runs with another PHP than the lowest one its plugin supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PhpDiffers {
    /// The PHP Composer runs with on this system.
    pub used: PhpVersion,
    /// The lowest PHP the plugin supports at the commit built: its header
    /// `Requires PHP`.
    pub lowest: PhpVersion,
}

impl PhpDiffers {
    /// Compare the two.
    ///
    /// # Arguments
    ///
    /// * `used` - The PHP of the build
    /// * `lowest` - The plugin's lowest one
    ///
    /// # Returns
    ///
    /// `None` when they are the same.
    #[must_use]
    pub fn between(used: PhpVersion, lowest: PhpVersion) -> Option<Self> {
        (used != lowest).then_some(Self { used, lowest })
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
/// is no version such as `7.4`.
pub(crate) fn lowest_php(builder: &dyn Builder, checkout: &Path) -> Option<PhpVersion> {
    let file = checkout.join(builder.main_file()?);
    let headers = PluginHeaders::parse(&head_of(&file)?)?;
    parse_header(&headers.requires_php?)
}

/// The start of `file`, as much as WordPress reads for the headers; `None`
/// when it can't be read or is no regular file (a pipe could block forever).
fn head_of(file: &Path) -> Option<Vec<u8>> {
    if !file.is_file() {
        return None;
    }
    let mut head = Vec::new();
    let file = File::open(file).ok()?;
    file.take(HEADER_BYTES as u64).read_to_end(&mut head).ok()?;
    Some(head)
}

/// The version a `Requires PHP` header names: only `7.4` and `7.4.33` count,
/// so anything else a plugin may write there is never repeated as a version.
///
/// # Arguments
///
/// * `value` - The header's value
fn parse_header(value: &str) -> Option<PhpVersion> {
    let mut parts = value.split('.');
    let version = major_minor(&mut parts)?;
    let has_patch_or_ends = parts.next().is_none_or(|patch| number(patch).is_some());
    (has_patch_or_ends && parts.next().is_none()).then_some(version)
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
    fn a_header_counts_only_when_it_is_a_plain_version() {
        for (value, expected) in [
            ("7.4", Some(php(7, 4))),
            ("7.4.33", Some(php(7, 4))),
            ("8.0", Some(php(8, 0))),
            ("10.12", Some(php(10, 12))),
            ("7", None),
            ("7.", None),
            (".4", None),
            ("7.4.", None),
            ("7.4.x", None),
            ("7.4.1.2", None),
            (">=7.4", None),
            ("+7.4", None),
            ("7.4 or later", None),
            ("7.4; rm -rf /", None),
            ("$(id).4", None),
            ("\u{0667}.4", None),
            ("99999999999.4", None),
            ("", None),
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
    fn only_another_major_or_minor_version_differs() {
        assert_eq!(PhpDiffers::between(php(7, 4), php(7, 4)), None);
        for (used, lowest) in [((8, 3), (7, 4)), ((7, 4), (8, 0)), ((8, 1), (8, 0))] {
            let (used, lowest) = (php(used.0, used.1), php(lowest.0, lowest.1));
            let differs = PhpDiffers::between(used, lowest);
            assert_eq!(differs, Some(PhpDiffers { used, lowest }));
        }
        assert_eq!(php(8, 10).to_string(), "8.10");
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

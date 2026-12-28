//! Real paths in the form people and other programs use.
//!
//! On Windows [`std::fs::canonicalize`] answers `\\?\C:\out`, which many
//! programs do not take. [`canonicalize`] answers `C:\out` where that names
//! the same place, for paths that are shown or stored.
//!
//! Not the crate `dunce`: it leaves network shares (`\\?\UNC\…`, what a
//! mapped drive resolves to) as they are, and does nothing off Windows, where
//! it could not be tested.

use std::io;
use std::path::{Path, PathBuf};

/// From this many UTF-16 units on, old programs do not take a path without
/// its `\\?\` (Windows' `MAX_PATH`, which counts the closing NUL).
const MAX_PATH: usize = 260;

/// `path` as [`std::fs::canonicalize`] resolves it, on Windows without the
/// `\\?\` where the path means the same without it.
///
/// # Arguments
///
/// * `path` - An existing path
///
/// # Errors
///
/// Those of [`std::fs::canonicalize`].
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    // No case for the system: elsewhere a canonical path starts with `/`
    let real = std::fs::canonicalize(path)?;
    let usual = real.to_str().and_then(usual_form).map(PathBuf::from);
    Ok(usual.unwrap_or(real))
}

/// The usual form of a Windows path that starts with `\\?\`: `\\?\C:\out` is
/// `C:\out`, and `\\?\UNC\server\share` is `\\server\share`.
///
/// # Arguments
///
/// * `path` - A canonical path, in Windows' notation
///
/// # Returns
///
/// `None` when there is none: any other path, and one that Windows would
/// read differently, or not at all, without its `\\?\`.
fn usual_form(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let (usual, names) = match rest.strip_prefix(r"UNC\") {
        Some(share) if names_share(share) => (format!(r"\\{share}"), share),
        Some(_) => return None,
        None => (rest.to_string(), after_drive(rest)?),
    };
    // The root of a drive or share ends with a `\`
    let names = names.strip_suffix('\\').unwrap_or(names);
    let is_same = names.is_empty() || names.split('\\').all(is_plain_name);
    (is_same && usual.encode_utf16().count() < MAX_PATH).then_some(usual)
}

/// Whether `path` starts with a server and a share: `server\share`.
fn names_share(path: &str) -> bool {
    path.split_once('\\')
        .is_some_and(|(_, share)| !share.is_empty())
}

/// What follows the `C:\` that `path` starts with; `None` without one.
fn after_drive(path: &str) -> Option<&str> {
    let names = path.strip_prefix(|drive: char| drive.is_ascii_alphabetic())?;
    names.strip_prefix(r":\")
}

/// Whether `name`, a part of a path, means itself without `\\?\`: Windows
/// drops dots and spaces at its end, and takes some names for devices.
fn is_plain_name(name: &str) -> bool {
    let is_special = |c: char| c.is_control() || r#"<>:"/|?*"#.contains(c);
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.contains(is_special)
        && !is_device_name(name)
}

/// Whether Windows takes `name` for a device, whatever its case and
/// extension: `NUL`, `con.txt`, `COM1`.
///
/// <https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file>
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || port.is_some_and(is_port_number)
}

/// Whether `text` is the one digit of a port's name; `¹`, `²` and `³` count.
fn is_port_number(text: &str) -> bool {
    let mut chars = text.chars();
    let digit = chars.next();
    digit.is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c)) && chars.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that `path` has no usual form.
    fn assert_kept(path: &str) {
        assert_eq!(usual_form(path), None, "{path}");
    }

    #[test]
    fn a_drive_and_a_share_lose_the_prefix() {
        for (path, usual) in [
            (r"\\?\C:\Users\qa\out", r"C:\Users\qa\out"),
            (r"\\?\d:\out", r"d:\out"),
            (r"\\?\C:\", r"C:\"),
            (r"\\?\C:\Mis cosas\año 😀", r"C:\Mis cosas\año 😀"),
            (r"\\?\C:\.apvm\v1.2..3", r"C:\.apvm\v1.2..3"),
            (r"\\?\UNC\server\share", r"\\server\share"),
            (r"\\?\UNC\server\share\", r"\\server\share\"),
            (r"\\?\UNC\10.0.0.1\c$\out", r"\\10.0.0.1\c$\out"),
        ] {
            assert_eq!(usual_form(path).as_deref(), Some(usual), "{path}");
        }
    }

    #[test]
    fn other_paths_are_kept() {
        for path in [
            "",
            r"C:\out",
            r"\\server\share",
            "/home/qa/out",
            r"\\.\C:\out",
            r"\\?\",
            r"\\?\C:",
            r"\\?\C:out",
            r"\\?\CC:\out",
            r"\\?\UNC\",
            r"\\?\UNC\server",
            r"\\?\UNC\server\",
            r"\\?\Volume{b75e2c83-0000-0000-0000-602f00000000}\out",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\out",
        ] {
            assert_kept(path);
        }
    }

    #[test]
    fn names_that_mean_something_else_without_the_prefix_keep_it() {
        for name in [
            "out.", "out ", ".", "..", "", "a/b", "a:b", "a?", "a*", "a|b", "<a>", "a\"b",
            "a\u{1}b",
        ] {
            assert_kept(&format!(r"\\?\C:\{name}\x"));
            assert_kept(&format!(r"\\?\UNC\server\share\{name}\x"));
            assert_kept(&format!(r"\\?\UNC\{name}\share"));
        }
        assert_kept(r"\\?\C:\out.");
        assert_kept(r"\\?\C:\out ");
    }

    #[test]
    fn device_names_keep_the_prefix() {
        for name in [
            "CON",
            "con",
            "Prn",
            "aux",
            "NUL",
            "nul.txt",
            "nul.tar.gz",
            "con .txt",
            "COM1",
            "lpt9.log",
            "COM¹",
            "LPT³",
            "CONIN$",
            "conout$",
        ] {
            assert_kept(&format!(r"\\?\C:\{name}"));
            assert_kept(&format!(r"\\?\C:\{name}\out"));
        }
        for name in ["console", "COM", "COM10", "COMx", "my.con", " CON", "nulls"] {
            let path = format!(r"\\?\C:\{name}");
            assert_eq!(usual_form(&path), Some(format!(r"C:\{name}")));
        }
    }

    #[test]
    fn a_long_path_keeps_the_prefix() {
        // Two UTF-16 units, four bytes
        let of_units = |units: usize| format!(r"C:\x{}", "😀".repeat((units - 4) / 2));
        let fits = of_units(258);
        assert_eq!(usual_form(&format!(r"\\?\{fits}")), Some(fits.clone()));
        assert_eq!(
            usual_form(&format!(r"\\?\{fits}y")),
            Some(format!("{fits}y"))
        );
        assert_kept(&format!(r"\\?\{fits}yz"));
        // The share's form counts, not the longer one with the prefix
        let share = format!(r"\\server\{}", "x".repeat(250));
        let verbatim = |share: &str| format!(r"\\?\UNC{}", &share[1..]);
        assert_eq!(usual_form(&verbatim(&share)), Some(share.clone()));
        assert_kept(&verbatim(&format!("{share}x")));
    }

    #[test]
    fn an_existing_folder_is_resolved_without_the_prefix() {
        let dir = tempfile::tempdir().expect("a folder");
        std::fs::create_dir(dir.path().join("out")).expect("out");
        let real = canonicalize(&dir.path().join("out").join("..").join("out")).expect("real");
        assert!(real.is_absolute() && real.ends_with("out"), "{real:?}");
        assert!(!real.to_string_lossy().starts_with(r"\\?\"), "{real:?}");
        // The same place
        let expected = std::fs::canonicalize(dir.path().join("out")).expect("expected");
        assert_eq!(std::fs::canonicalize(&real).expect("again"), expected);
    }

    #[test]
    fn a_missing_path_is_an_error() {
        let dir = tempfile::tempdir().expect("a folder");
        let error = canonicalize(&dir.path().join("none")).expect_err("missing");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    /// Only with `\\?\` can such a folder be made, and found again.
    #[test]
    #[cfg(windows)]
    fn a_folder_that_needs_the_prefix_keeps_it() {
        let dir = tempfile::tempdir().expect("a folder");
        let odd = std::fs::canonicalize(dir.path())
            .expect("real")
            .join("odd.");
        std::fs::create_dir(&odd).expect("odd.");
        assert_eq!(canonicalize(&odd).expect("real"), odd);
        // Also what removes the folder may not find it without the prefix
        std::fs::remove_dir(&odd).expect("removed");
    }
}

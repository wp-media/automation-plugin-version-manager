//! The names of zips that hold a license key, in one place: what writes them
//! and what keeps them out of builds must never drift apart.

use std::ffi::OsStr;

/// What stands between a zip's own name and its license's.
const MARK: &str = "-licensed-";
/// The extension of every zip apvm delivers.
const ZIP_SUFFIX: &str = ".zip";

/// How the temporary file of a licensed zip being written starts.
pub(crate) const TEMP_PREFIX: &str = ".apvm-licensed-";
/// How it ends.
pub(crate) const TEMP_SUFFIX: &str = ".tmp";

/// The name of the zip `filename` once it holds a license:
/// `wp-rocket-3.23.5.zip` with `reseller` →
/// `wp-rocket-3.23.5-licensed-reseller.zip`.
///
/// # Arguments
///
/// * `filename` - The zip's name without a license
/// * `license` - The license's name ([`License::name`](super::License::name))
///
/// # Returns
///
/// A name that always ends in `.zip`, so [`may_hold_license`] knows it.
pub(crate) fn licensed_name(filename: &str, license: &str) -> String {
    let stem = filename.strip_suffix(ZIP_SUFFIX).unwrap_or(filename);
    format!("{stem}{MARK}{license}{ZIP_SUFFIX}")
}

/// Whether a file's name says that it may hold a license key:
/// `*-licensed-*.zip` or `.apvm-licensed-*.tmp`, ASCII case ignored. Wider
/// than the names apvm gives, so a renamed copy such as `… (1).zip` counts.
///
/// # Arguments
///
/// * `file_name` - The last component of a path; it need not be UTF-8
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "called once `--uncommitted` leaves licensed zips out"
    )
)]
pub(crate) fn may_hold_license(file_name: &OsStr) -> bool {
    // ASCII stands for itself in this encoding, on every platform.
    let name = file_name.as_encoded_bytes().to_ascii_lowercase();
    let licensed_zip = name
        .strip_suffix(ZIP_SUFFIX.as_bytes())
        .is_some_and(|stem| stem.windows(MARK.len()).any(|part| part == MARK.as_bytes()));
    let temporary =
        name.starts_with(TEMP_PREFIX.as_bytes()) && name.ends_with(TEMP_SUFFIX.as_bytes());
    licensed_zip || temporary
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`may_hold_license`] of a UTF-8 name.
    fn held(name: &str) -> bool {
        may_hold_license(OsStr::new(name))
    }

    #[test]
    fn licensed_name_adds_the_license_before_the_extension() {
        assert_eq!(
            licensed_name("wp-rocket-3.23.5.zip", "reseller"),
            "wp-rocket-3.23.5-licensed-reseller.zip"
        );
        // Only the extension is taken off, once; without one, one is added.
        assert_eq!(licensed_name("a.zip.zip", "x"), "a.zip-licensed-x.zip");
        assert_eq!(licensed_name("a", "x"), "a-licensed-x.zip");
    }

    #[test]
    fn every_licensed_name_is_recognized_and_fits_a_file_name() {
        // The longest version builds accept, and license names at both limits.
        for version in ["1", "3.23.5-beta1+x", &"9".repeat(64)] {
            for license in ["a", "a.zip", "0._-", &"z".repeat(64)] {
                let name = licensed_name(&format!("wp-rocket-{version}.zip"), license);
                assert!(held(&name), "{name}");
                assert!(name.len() <= 255, "{name}");
            }
        }
    }

    #[test]
    fn copies_other_cases_and_temporary_files_are_recognized() {
        for name in [
            "wp-rocket-3.23.5-licensed-reseller (1).zip",
            "Copy of wp-rocket-3.23.5-licensed-reseller.zip",
            "WP-ROCKET-3.23.5-LICENSED-RESELLER.ZIP",
            "wp-rocket-3.23.5-Licensed-é.zip",
            "-licensed-.zip",
            ".apvm-licensed-Ab3dEf.tmp",
            ".APVM-LICENSED-x.TMP",
            &format!("{TEMP_PREFIX}{TEMP_SUFFIX}"),
        ] {
            assert!(held(name), "{name}");
        }
    }

    #[test]
    fn other_names_are_not_recognized() {
        for name in [
            "",
            "wp-rocket-3.23.5.zip",
            "licensed.zip",
            "wp-licensed.zip",
            "licensed-x.zip",
            "a-licensed-b.txt",
            "a-licensed-b.zip.txt",
            "a-licensed-bzip",
            ".apvm-config-x.tmp",
            ".apvm-licensed-x",
            "x.apvm-licensed-x.tmp",
        ] {
            assert!(!held(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_is_recognized() {
        use std::os::unix::ffi::OsStrExt;
        assert!(may_hold_license(OsStr::from_bytes(
            b"caf\xe9-licensed-\xff.ZIP"
        )));
        assert!(!may_hold_license(OsStr::from_bytes(b"caf\xe9.zip")));
    }
}

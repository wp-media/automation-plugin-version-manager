//! The `license` option of `build()` and `installBuild()`: the name of a
//! license stored with `apvm license add`, never a key. This is the one place
//! that reads licenses for JavaScript.
//!
//! The option is taken on the JS thread ([`StoredLicense::named`]) and the
//! file read off it ([`read`]). Until then the name may be a key given by
//! mistake, so nothing shows it: not `Debug`, not an error.

use std::fmt;
use std::io;
use std::path::PathBuf;

use apvm_core::license::{LICENSES_ENV, LICENSES_FILE_NAME, env_override};
use apvm_core::{License, LicenseStore};
use napi::Env;

use crate::config::{home_dir, path_override};

/// A license named by a caller, and the file to look for it in.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredLicense {
    /// The name as given: possibly a key.
    name: String,
    /// The license file; `None` when the home directory is unknown.
    file: Option<PathBuf>,
}

impl fmt::Debug for StoredLicense {
    /// Everything but the name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredLicense")
            .field("name", &"***")
            .field("file", &self.file)
            .finish()
    }
}

impl StoredLicense {
    /// The license `name` in the file the variable `APVM_LICENSES` of the
    /// calling thread's `process.env` names, else in
    /// `~/.apvm/licenses.json`. Reads no file.
    ///
    /// # Arguments
    ///
    /// * `env` - The calling env
    /// * `name` - The option as given
    pub(crate) fn named(env: &Env, name: String) -> Self {
        let file = path_override(env, LICENSES_ENV, env_override);
        Self::in_file(name, file.or_else(|| default_file(home_dir())))
    }

    /// The license `name` in `file`, a relative one made absolute, so that a
    /// later `process.chdir()` changes nothing.
    ///
    /// # Arguments
    ///
    /// * `name` - The option as given
    /// * `file` - The license file (`None`: unknown)
    pub(crate) fn in_file(name: impl Into<String>, file: Option<PathBuf>) -> Self {
        Self {
            name: name.into(),
            file: file.map(|file| std::path::absolute(&file).unwrap_or(file)),
        }
    }

    /// Read the license. Blocks.
    ///
    /// # Errors
    ///
    /// Those of [`read`].
    fn load(&self) -> apvm_core::Result<License> {
        let file = self.file.as_ref().ok_or_else(|| {
            apvm_core::Error::Config(format!(
                "the license file cannot be located: the home directory is unknown; set \
                 {LICENSES_ENV}"
            ))
        })?;
        Ok(LicenseStore::new(file).get(&self.name)?)
    }
}

/// The CLI's license file under `home`: `<home>/.apvm/licenses.json`.
fn default_file(home: Option<PathBuf>) -> Option<PathBuf> {
    home.map(|home| home.join(".apvm").join(LICENSES_FILE_NAME))
}

/// Read a call's license from its file, off the async threads.
///
/// # Arguments
///
/// * `license` - The license named; `None` reads nothing
///
/// # Errors
///
/// None holds the name given, or anything the file holds but the names of
/// its licenses: [`apvm_core::Error::License`] for a name that is not stored
/// or a file that is refused or cannot be read,
/// [`apvm_core::Error::Config`] when the home directory is unknown,
/// [`apvm_core::Error::Io`] when the read did not complete.
pub(crate) async fn read(license: Option<StoredLicense>) -> apvm_core::Result<Option<License>> {
    let Some(license) = license else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || license.load())
        .await
        // Without the join error, which would quote a panic's message.
        .map_err(|_| io::Error::other("reading the license file did not complete"))?
        .map(Some)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// The key no output may hold.
    const KEY: &str = "fakekey1";

    /// A license file in `dir` with the licenses `names`, all with [`KEY`].
    fn file_with(dir: &Path, names: &[&str]) -> PathBuf {
        let store = LicenseStore::new(dir.join(LICENSES_FILE_NAME));
        for name in names {
            let license = License::new(name, "qa@example.test", KEY).unwrap();
            store.add(license, false).unwrap();
        }
        store.path().to_path_buf()
    }

    /// The error of reading `name` from `file`, checked to hold no key.
    async fn refusal(name: &str, file: Option<PathBuf>) -> apvm_core::Error {
        let error = read(Some(StoredLicense::in_file(name, file)))
            .await
            .unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(KEY), "{shown}");
        error
    }

    #[tokio::test]
    async fn a_stored_license_is_read_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_with(dir.path(), &["agency", "reseller"]);
        let license = read(Some(StoredLicense::in_file("reseller", Some(file))))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((license.name(), license.expose_key()), ("reseller", KEY));
    }

    #[tokio::test]
    async fn no_license_reads_nothing() {
        assert_eq!(read(None).await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_unknown_name_is_not_repeated() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join(LICENSES_FILE_NAME);
        assert_eq!(
            refusal(KEY, Some(missing)).await.to_string(),
            "no license has that name (none is stored; add one with 'apvm license add')"
        );
        let file = file_with(dir.path(), &["agency", "reseller"]);
        for name in [KEY, ""] {
            assert_eq!(
                refusal(name, Some(file.clone())).await.to_string(),
                "no license has that name (stored: agency, reseller)"
            );
        }
    }

    #[tokio::test]
    async fn a_broken_file_is_refused_without_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_with(dir.path(), &["reseller"]);
        // Truncated in place, so that it stays private.
        std::fs::write(&file, format!("{{\"version\": 1, \"key\": \"{KEY}\"")).unwrap();
        let error = refusal("reseller", Some(file.clone())).await;
        assert!(error.to_string().contains("is not valid"), "{error}");
    }

    #[tokio::test]
    async fn an_unknown_home_names_the_variable() {
        assert_eq!(
            refusal(KEY, None).await.to_string(),
            "Configuration error: the license file cannot be located: the home directory is \
             unknown; set APVM_LICENSES"
        );
    }

    #[test]
    fn the_name_is_not_in_the_debug_output() {
        let license = StoredLicense::in_file(KEY, Some(PathBuf::from("/x/licenses.json")));
        assert!(!format!("{license:?}").contains(KEY));
    }

    #[test]
    fn a_relative_file_is_pinned_to_the_current_directory() {
        let license = StoredLicense::in_file("reseller", Some(PathBuf::from("rel/l.json")));
        let expected = std::env::current_dir().unwrap().join("rel").join("l.json");
        assert_eq!(license.file, Some(expected));
    }

    #[test]
    fn the_default_file_is_the_cli_s() {
        assert_eq!(
            default_file(Some(PathBuf::from("/home/me"))),
            Some(PathBuf::from("/home/me/.apvm/licenses.json"))
        );
        assert_eq!(default_file(None), None);
    }
}

//! The `license` option of `build()` and `installBuild()`: the name of a
//! license stored with `apvm license add`, never a key. This is the one place
//! that reads licenses for JavaScript.
//!
//! The option is taken on the JS thread ([`StoredLicense::named`]), with every
//! other text of the call ([`Given`]), and the file read off it ([`read`]).
//! Until then each of them may be a key given by mistake, so nothing shows
//! them: not `Debug`, not an error. A call with a license therefore reads it
//! first, even when its other arguments are refused.
//!
//! The CLI's default license never counts here, and must not: a caller gets a
//! key into a zip only by naming the license. Nothing here reads that file.

use std::fmt;
use std::io;
use std::path::PathBuf;

use apvm_core::license::{LICENSES_ENV, LICENSES_FILE_NAME, env_override};
use apvm_core::{License, LicenseStore};
use napi::bindgen_prelude::{FromNapiValue, JsObjectValue, Object, Unknown};
use napi::{Env, ValueType};

use crate::config::{home_dir, path_override};

/// A text of a call that may hold a key given in the wrong place.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Given {
    /// Where it was given, for messages: the option (`` `version` ``).
    argument: String,
    /// The text as given.
    text: String,
}

impl Given {
    /// The text of an option.
    ///
    /// # Arguments
    ///
    /// * `option` - The option's name or path (`version`, `options.version`)
    /// * `text` - Its value as given; a path not made absolute, as the current
    ///   directory was not given
    pub(crate) fn option(option: &str, text: impl Into<String>) -> Self {
        Self {
            argument: format!("`{option}`"),
            text: text.into(),
        }
    }

    /// Why the call's arguments were refused, which may quote any of them,
    /// also the name of an unknown field.
    ///
    /// # Arguments
    ///
    /// * `message` - The refusal
    pub(crate) fn refusal(message: impl Into<String>) -> Self {
        Self {
            argument: "an argument".to_string(),
            text: message.into(),
        }
    }
}

impl fmt::Debug for Given {
    /// Where it was given, not the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ***", self.argument)
    }
}

/// A license named by a caller, and the file to look for it in.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredLicense {
    /// The name as given: possibly a key.
    name: String,
    /// The license file; `None` when the home directory is unknown.
    file: Option<PathBuf>,
    /// What else the call was given: refused where it holds a stored key.
    beside: Vec<Given>,
}

impl fmt::Debug for StoredLicense {
    /// Everything but the name and the texts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredLicense")
            .field("name", &"***")
            .field("file", &self.file)
            .field("beside", &self.beside)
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
    /// * `beside` - Every other text the call may show, log or use
    pub(crate) fn named(env: &Env, name: String, beside: Vec<Given>) -> Self {
        let file = path_override(env, LICENSES_ENV, env_override);
        Self::in_file(name, file.or_else(|| default_file(home_dir()))).beside(beside)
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
            beside: Vec::new(),
        }
    }

    /// This license, refused when one of `given` too holds a stored key.
    ///
    /// # Arguments
    ///
    /// * `given` - More of what the call was given
    #[must_use]
    pub(crate) fn beside(mut self, given: impl IntoIterator<Item = Given>) -> Self {
        self.beside.extend(given);
        self
    }

    /// Read the license, and check what was given beside it. Blocks.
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
        let beside: Vec<_> = self
            .beside
            .iter()
            .map(|given| (given.argument.as_str(), &given.text))
            .collect();
        Ok(LicenseStore::new(file).get_unless_typed(&self.name, &beside)?)
    }
}

/// Options `T` that napi reads itself, whose refusal does not quote a value
/// when they have a `license`: napi quotes an object or a list given for a
/// string (`version: ['…']`), and that may hold the key.
pub struct Unquoted<T>(pub T);

impl<T: FromNapiValue> FromNapiValue for Unquoted<T> {
    /// As `T`'s, but for the message of a refusal.
    ///
    /// # Safety
    ///
    /// As `T`'s: `env` and `value` are live, on `env`'s JS thread.
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        // SAFETY: the caller's promise, passed on.
        let read = unsafe { T::from_napi_value(env, value) };
        read.map(Self).map_err(|error| {
            // SAFETY: as above.
            let options = unsafe { Object::from_napi_value(env, value) };
            match options {
                Ok(options) if has_license(&options) => {
                    napi::Error::new(error.status, unquoted(&error.reason))
                }
                _ => error,
            }
        })
    }
}

/// Whether `options` have a `license` that is not absent, whatever its type.
fn has_license(options: &Object<'_>) -> bool {
    options
        .get_named_property::<Unknown<'_>>("license")
        .and_then(|license| license.get_type())
        .is_ok_and(|kind| !matches!(kind, ValueType::Undefined | ValueType::Null))
}

/// napi's refusal of a value that is no string without the value it quotes
/// (pure): the type and the option's name stay. Any other message as it is.
///
/// # Arguments
///
/// * `message` - napi's message
fn unquoted(message: &str) -> String {
    const VALUE: &str = "Failed to convert JavaScript value `";
    let Some(quoting) = message.strip_prefix(VALUE) else {
        return message.to_string();
    };
    // The last one: the value may hold the same words.
    let expected = quoting
        .rfind("` into rust type `")
        .map_or("", |at| &quoting[at + 1..]);
    format!("Failed to convert JavaScript value{expected}")
}

/// The CLI's license file under `home`: `<home>/.apvm/licenses.json`.
fn default_file(home: Option<PathBuf>) -> Option<PathBuf> {
    home.map(|home| home.join(".apvm").join(LICENSES_FILE_NAME))
}

/// Read a call's license from its file, off the async threads. To be awaited
/// before anything the call was given is used, shown or logged, a refusal of
/// its other arguments included.
///
/// # Arguments
///
/// * `license` - The license named; `None` reads nothing
///
/// # Errors
///
/// None holds the name or a text given, or anything the file holds but the
/// names of its licenses: [`apvm_core::Error::License`] for a name that is not
/// stored, a text beside it that holds a stored key, or a file that is refused
/// or cannot be read,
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
    async fn the_default_license_never_stands_in_for_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_with(dir.path(), &["agency", "reseller"]);
        let store = LicenseStore::new(&file);
        store.set_default("agency").unwrap();
        let named = |name| read(Some(StoredLicense::in_file(name, Some(file.clone()))));
        for broken in [false, true] {
            if broken {
                std::fs::write(dir.path().join("licenses.json.default"), "broken").unwrap();
            }
            assert_eq!(store.default_license().is_err(), broken);
            assert_eq!(named("reseller").await.unwrap().unwrap().name(), "reseller");
            for name in ["", "unknown"] {
                assert_eq!(
                    refusal(name, Some(file.clone())).await.to_string(),
                    "no license has that name (stored: agency, reseller)"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_unknown_home_names_the_variable() {
        assert_eq!(
            refusal(KEY, None).await.to_string(),
            "Configuration error: the license file cannot be located: the home directory is \
             unknown; set APVM_LICENSES"
        );
    }

    #[tokio::test]
    async fn a_stored_key_beside_the_name_is_refused_by_its_argument() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_with(dir.path(), &["agency", "reseller"]);
        let beside = |given: Given| {
            StoredLicense::in_file("reseller", Some(file.clone()))
                .beside([Given::option("gitRef", "pr:7"), given])
        };
        let holding = |text: &str| Given::option("version", text);
        for (given, argument) in [
            (holding(KEY), "`version`"),
            (holding("1.0-FakeKey1.2"), "`version`"),
            (
                Given::refusal(format!("unknown field `{KEY}`")),
                "an argument",
            ),
        ] {
            let error = read(Some(beside(given))).await.unwrap_err();
            let shown = format!("{error} {error:?}");
            assert!(!shown.to_lowercase().contains(KEY), "{shown}");
            let start = format!("{argument} contains a stored license key, ");
            assert!(shown.starts_with(&start), "{shown}");
        }
        let read = read(Some(beside(holding("1.0")))).await.unwrap().unwrap();
        assert_eq!(read.name(), "reseller");
    }

    #[test]
    fn neither_the_name_nor_a_text_is_in_the_debug_output() {
        let license = StoredLicense::in_file(KEY, Some(PathBuf::from("/x/licenses.json")))
            .beside([Given::option("version", KEY), Given::refusal(KEY)]);
        let shown = format!("{license:?}");
        assert!(!shown.contains(KEY), "{shown}");
        assert!(shown.contains("`version`"), "{shown}");
    }

    #[test]
    fn a_wrong_type_is_refused_without_the_value() {
        let unquoted_of = |value: &str| {
            unquoted(&format!(
                "Failed to convert JavaScript value `{value}` into rust type `String` on \
                 BuildOptions.version"
            ))
        };
        for value in [
            r#"Object ["fakekey1"]"#,
            "Object fakekey1` into rust type `fakekey1",
        ] {
            assert_eq!(
                unquoted_of(value),
                "Failed to convert JavaScript value into rust type `String` on \
                 BuildOptions.version"
            );
        }
        // Not the end this knows: nothing of the rest is shown.
        assert_eq!(
            unquoted("Failed to convert JavaScript value `fakekey1`"),
            "Failed to convert JavaScript value"
        );
        assert_eq!(
            unquoted("Missing field `project`"),
            "Missing field `project`"
        );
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

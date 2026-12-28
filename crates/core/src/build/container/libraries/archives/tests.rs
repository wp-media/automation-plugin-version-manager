//! Which archives are made, from which commit, and under which name. The real
//! git, and no network.

use std::collections::BTreeMap;
use std::io::Read;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::git::testutil::{git, git_stdout};

/// The date of what the tests commit.
const DATE: &str = "2026-01-02T03:04:05";

/// Two, of which the second is not in every `composer.lock` here.
const LIBRARIES: &[PrivateLibrary] = &[
    PrivateLibrary {
        package: "inpsyde/lib",
        repo: "apvm-stand-in/lib",
    },
    PrivateLibrary {
        package: "inpsyde/lib-more",
        repo: "apvm-stand-in/lib-more",
    },
];

/// Any commit.
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// A package of a `composer.lock`, as Composer writes it.
fn package(name: &str, repo: &str, commit: &str) -> Value {
    json!({
        "name": name,
        "version": "1.0",
        "source": {"type": "git", "url": format!("git@github.com:{repo}.git"), "reference": commit},
        "dist": {
            "type": "zip",
            "url": format!("https://api.github.com/repos/{repo}/zipball/{commit}"),
            "reference": commit,
            "shasum": "",
        },
    })
}

/// The packages whose archive a `composer.lock` with `packages` names.
fn named(packages: &Value) -> Vec<&'static str> {
    let lock = json!({ "packages": packages }).to_string();
    let named = named_in(lock.as_bytes(), LIBRARIES);
    assert!(named.iter().all(|archive| archive.commit == SHA));
    named
        .iter()
        .map(|archive| archive.library.package)
        .collect()
}

#[test]
fn each_library_of_the_lock_file_is_named_and_no_other_package() {
    let lib = package("inpsyde/lib", "apvm-stand-in/lib", SHA);
    let more = package("inpsyde/lib-more", "apvm-stand-in/lib-more", SHA);
    let other = package("inpsyde/other", "apvm-stand-in/other", SHA);
    assert_eq!(
        named(&json!([other, more, lib])),
        ["inpsyde/lib-more", "inpsyde/lib"]
    );
    assert_eq!(named(&json!([other])), [""; 0]);
}

#[test]
fn what_composer_would_not_take_from_its_cache_is_not_made() {
    let lib = package("inpsyde/lib", "apvm-stand-in/lib", SHA);
    let with = |path: &str, value: Value| {
        let mut lib = lib.clone();
        *lib.pointer_mut(path).unwrap() = value;
        named(&json!([lib]))
    };
    assert_eq!(with("/version", json!("2.0")), ["inpsyde/lib"], "control");
    // As without a token, when the lock file was made
    assert_eq!(with("/dist", Value::Null), [""; 0]);
    assert_eq!(with("/dist/type", json!("tar")), [""; 0]);
    assert_eq!(with("/dist/url", json!("https://e.test/x.zip")), [""; 0]);
    // Of another repository: its archive must not come from this one
    let other = format!("https://api.github.com/repos/a/lib/zipball/{SHA}");
    assert_eq!(with("/dist/url", json!(other)), [""; 0]);
    // Never an option of git, nor a branch
    for commit in ["--output=/x", "main", "", &SHA[1..]] {
        let mut lib = lib.clone();
        lib["dist"]["reference"] = json!(commit);
        let url = format!("https://api.github.com/repos/apvm-stand-in/lib/zipball/{commit}");
        lib["dist"]["url"] = json!(url);
        assert_eq!(named(&json!([lib])), [""; 0], "{commit}");
    }
}

#[test]
fn a_lock_file_that_is_none_names_nothing() {
    for lock in [
        "",
        "{",
        "[]",
        "{}",
        r#"{"packages":{}}"#,
        r#"{"packages":[1,{}]}"#,
    ] {
        assert_eq!(named_in(lock.as_bytes(), LIBRARIES), [], "{lock}");
    }
}

/// The name is what Composer 2.11 looks for: seen in the cache of a real one.
/// It is the SHA-1 of `https://api.github.com/repos/…/zipball/<commit>`.
#[test]
fn an_archive_has_the_name_composer_looks_for() {
    let archive = Archive {
        library: &LIBRARIES[0],
        commit: SHA.into(),
    };
    assert_eq!(
        archive.cached(),
        "composer/cache/files/inpsyde/lib/94377b3fdfd7c162dbfa3696bfb6f56ef61a9582.zip"
    );
}

/// The files of a zip and their content.
fn files(zip: &Path) -> BTreeMap<String, String> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    (0..zip.len())
        .map(|n| {
            let mut file = zip.by_index(n).unwrap();
            let mut content = String::new();
            file.read_to_string(&mut content).unwrap();
            (file.name().unwrap().into_owned(), content)
        })
        .filter(|(name, _)| !name.ends_with('/'))
        .collect()
}

/// A folder that stands for `/work`, with the first library in it, and a
/// checkout whose `composer.lock` wants `commit` of it.
struct Setup {
    root: TempDir,
    checkout: TempDir,
}

impl Setup {
    /// The library has two commits; the first is the one wanted.
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let work = root.path().join("private/lib");
        fs::create_dir_all(work.join("src")).unwrap();
        for (name, content) in [
            ("src/lib.php", "one\n"),
            ("notes", "not published\n"),
            (".gitattributes", "notes export-ignore\n* text=auto\n"),
        ] {
            fs::write(work.join(name), content).unwrap();
        }
        git(&work, &["init", "-q", "--initial-branch=main"], DATE);
        git(&work, &["add", "."], DATE);
        git(&work, &["commit", "-qm", "one"], DATE);
        let commit = git_stdout(&work, &["rev-parse", "HEAD"]);
        fs::write(work.join("src/lib.php"), "two\n").unwrap();
        git(&work, &["commit", "-qam", "two"], DATE);
        fs::rename(work.join(".git"), root.path().join("private/lib.git")).unwrap();
        let checkout = TempDir::new().unwrap();
        let setup = Self { root, checkout };
        setup.wants(&commit);
        setup
    }

    /// Write a `composer.lock` that wants `commit`.
    fn wants(&self, commit: &str) {
        let lib = package("inpsyde/lib", "apvm-stand-in/lib", commit);
        let lock = json!({ "packages": [lib] }).to_string();
        fs::write(self.checkout.path().join("composer.lock"), lock).unwrap();
    }

    /// Make the archives.
    async fn make(&self) -> Result<()> {
        make(LIBRARIES, "p", self.checkout.path(), self.root.path()).await
    }

    /// The folder with the archives of the library.
    fn made(&self) -> Vec<std::path::PathBuf> {
        let folder = self.root.path().join("composer/cache/files/inpsyde/lib");
        let Ok(entries) = fs::read_dir(folder) else {
            return Vec::new();
        };
        entries.map(|entry| entry.unwrap().path()).collect()
    }
}

#[tokio::test]
async fn the_archive_is_that_of_the_commit_without_what_is_not_published() {
    let setup = Setup::new();
    setup.make().await.unwrap();
    let made = setup.made();
    assert_eq!(made.len(), 1);
    // One folder, as Composer expects of an archive of GitHub
    let expected = [
        (
            "library/.gitattributes",
            "notes export-ignore\n* text=auto\n",
        ),
        ("library/src/lib.php", "one\n"),
    ];
    let expected = expected.map(|(name, content)| (name.to_string(), content.to_string()));
    assert_eq!(files(&made[0]), BTreeMap::from(expected));
}

/// As a user's own, which on Windows is even the default.
#[tokio::test]
async fn no_configured_line_ends_or_attributes_change_the_archive() {
    let setup = Setup::new();
    let copy = setup.root.path().join("private/lib.git");
    let attributes = setup.root.path().join("attributes");
    fs::write(&attributes, "*.php export-ignore\n").unwrap();
    let attributes = attributes.display().to_string();
    for (key, value) in [
        ("core.autocrlf", "true"),
        ("core.eol", "crlf"),
        ("core.attributesFile", &attributes),
    ] {
        git(&copy, &["config", key, value], DATE);
    }
    setup.make().await.unwrap();
    let files = files(&setup.made()[0]);
    assert_eq!(files["library/src/lib.php"], "one\n");
}

#[tokio::test]
async fn a_commit_that_the_copy_does_not_have_is_an_error_that_names_it() {
    let setup = Setup::new();
    setup.wants(SHA);
    let error = setup.make().await.unwrap_err().to_string();
    let text = format!(
        "Build error: p needs the commit {SHA} of the private repository apvm-stand-in/lib \
         (composer.lock), and no branch or tag that this build gets has it: fatal: "
    );
    assert!(error.starts_with(&text), "{error}");
}

#[tokio::test]
async fn without_a_lock_file_nothing_is_made() {
    let setup = Setup::new();
    fs::remove_file(setup.checkout.path().join("composer.lock")).unwrap();
    setup.make().await.unwrap();
    assert!(setup.made().is_empty());
}

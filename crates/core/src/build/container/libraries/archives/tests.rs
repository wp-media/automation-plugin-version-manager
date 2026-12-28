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

/// [`named_by`] for a checkout that `prepare` makes.
fn named_after(prepare: impl FnOnce(&Path)) -> Result<Vec<Archive<'static>>> {
    let checkout = TempDir::new().unwrap();
    prepare(&checkout.path().join("composer.lock"));
    named_by(LIBRARIES, "p", checkout.path())
}

/// [`named_by`] for a `composer.lock` with `packages`.
fn named(packages: &Value) -> Result<Vec<Archive<'static>>> {
    let lock = json!({ "packages": packages }).to_string();
    named_after(|file| fs::write(file, lock).unwrap())
}

/// The error of a refused `composer.lock`.
fn refusal(named: Result<Vec<Archive<'static>>>) -> String {
    named.unwrap_err().to_string()
}

#[test]
fn each_library_of_the_lock_file_is_named_and_no_other_package() {
    let lib = package("inpsyde/lib", "apvm-stand-in/lib", SHA);
    // Composer takes a name in any case
    let more = package("Inpsyde/Lib-More", "apvm-stand-in/lib-more", SHA);
    // Needs nothing of GitHub, so whatever it has is fine
    let other = json!({"name": "inpsyde/other", "source": {"type": "git"}});
    let packages = |packages: Value| {
        let named = named(&packages).unwrap();
        assert!(named.iter().all(|archive| archive.commit == SHA));
        let names = named.iter().map(|archive| archive.library.package);
        names.collect::<Vec<_>>()
    };
    assert_eq!(
        packages(json!([other, more, 1, {}, lib])),
        ["inpsyde/lib", "inpsyde/lib-more"]
    );
    // One that is not there is not installed
    assert_eq!(packages(json!([other, lib])), ["inpsyde/lib"]);
    assert_eq!(packages(json!([])), [""; 0]);
    // Nor is one for development only
    let lock = json!({"packages": [], "packages-dev": [{"name": "inpsyde/lib"}]}).to_string();
    let named = named_after(|file| fs::write(file, lock).unwrap());
    assert_eq!(named.unwrap(), []);
}

#[test]
fn a_library_without_an_archive_that_composer_takes_from_its_cache_is_refused() {
    let text = "Build error: p's composer.lock does not name GitHub's archive of inpsyde/lib \
                (dist, https://api.github.com/repos/apvm-stand-in/lib/zipball/<commit>), so a \
                build in a container cannot install it: update the library with a Composer that \
                has a GitHub token, and commit composer.lock";
    let lib = package("inpsyde/lib", "apvm-stand-in/lib", SHA);
    let with = |path: &str, value: Value| {
        let mut lib = lib.clone();
        *lib.pointer_mut(path).unwrap() = value;
        named(&json!([lib]))
    };
    assert_eq!(with("/version", json!("2.0")).unwrap().len(), 1, "control");
    assert_eq!(with("/dist/shasum", Value::Null).unwrap().len(), 1);
    // As without a token, when the lock file was made
    assert_eq!(refusal(with("/dist", Value::Null)), text);
    assert_eq!(refusal(with("/dist/type", json!("tar"))), text);
    assert_eq!(refusal(with("/dist/shasum", json!("a1"))), text);
    // Of another repository: its archive must not come from this one
    let other = format!("https://api.github.com/repos/a/lib/zipball/{SHA}");
    for url in ["https://e.test/x.zip", &other] {
        assert_eq!(refusal(with("/dist/url", json!(url))), text);
    }
    // Never an option of git, nor a branch
    for commit in ["--output=/x", "main", "", &SHA[1..]] {
        let mut lib = lib.clone();
        lib["dist"]["reference"] = json!(commit);
        let url = format!("https://api.github.com/repos/apvm-stand-in/lib/zipball/{commit}");
        lib["dist"]["url"] = json!(url);
        assert_eq!(refusal(named(&json!([lib]))), text, "{commit}");
    }
}

/// So there are never more archives than libraries, whatever the file says.
#[test]
fn a_library_that_is_there_twice_is_refused() {
    let lib = package("inpsyde/lib", "apvm-stand-in/lib", SHA);
    let other = package("INPSYDE/lib", "apvm-stand-in/lib", &SHA.replace('0', "1"));
    for second in [&lib, &other] {
        assert_eq!(
            refusal(named(&json!([lib, second]))),
            "Build error: p's composer.lock has inpsyde/lib more than once, so a build in a \
             container cannot install it: update the library with a Composer that has a GitHub \
             token, and commit composer.lock"
        );
    }
}

/// The error for a `composer.lock` with this problem.
fn unusable(problem: &str) -> String {
    format!(
        "Build error: p needs its composer.lock for a build in a container, as that names the \
         archives of its private libraries, but {problem}: commit the one that Composer writes"
    )
}

#[test]
fn without_a_file_that_is_a_lock_file_the_build_is_refused() {
    assert_eq!(refusal(named_after(|_| ())), unusable("there is none"));
    let folder = named_after(|file| fs::create_dir(file).unwrap());
    assert_eq!(refusal(folder), unusable("it is not a regular file"));
    let too_large = format!("{{\"packages\":[]{}}}", " ".repeat(COMPOSER_LOCK_BYTES));
    for lock in ["", "{", "[]", "{}", r#"{"packages":{}}"#, &too_large] {
        let named = named_after(|file| fs::write(file, lock).unwrap());
        let text = unusable("it is no list of packages, or larger than 16 MiB");
        assert_eq!(refusal(named), text, "{:.20}", lock);
    }
}

#[cfg(unix)]
#[test]
fn a_link_is_not_followed_and_a_file_that_cannot_be_read_is_refused() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let elsewhere = TempDir::new().unwrap();
    let real = elsewhere.path().join("real.lock");
    fs::write(&real, r#"{"packages":[]}"#).unwrap();
    let link = named_after(|file| symlink(&real, file).unwrap());
    assert_eq!(refusal(link), unusable("it is not a regular file"));

    let unreadable = named_after(|file| {
        fs::copy(&real, file).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o0)).unwrap();
    });
    // Root reads it all the same
    if let Err(error) = unreadable {
        assert_eq!(error.to_string(), unusable("it cannot be read"));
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
        let archives = named_by(LIBRARIES, "p", self.checkout.path())?;
        make(&archives, "p", self.root.path()).await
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

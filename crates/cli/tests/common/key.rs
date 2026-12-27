//! The license the tests store, and the search for its key: in what apvm
//! prints, and in every file it leaves, zips included.

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use apvm_core::LicenseStore;

use super::{APVM, Sandbox, assert_exit};

/// The key of the license, which is none.
pub const KEY: &str = "fakekey1";

/// Store the license `reseller` of `qa@example.test` in `sandbox`.
pub fn store(sandbox: &Sandbox) {
    let add = "license add reseller --email qa@example.test --key-stdin";
    let add: Vec<&str> = add.split(' ').collect();
    assert_exit(&sandbox.run_binary(Path::new(APVM), &add, KEY), 0);
}

/// The file of the default license in `sandbox`.
pub fn default_file(sandbox: &Sandbox) -> PathBuf {
    let mut path = sandbox.licenses_file().into_os_string();
    path.push(".default");
    path.into()
}

/// Make that license the default in `sandbox`.
pub fn set_default(sandbox: &Sandbox) {
    let store = LicenseStore::new(sandbox.licenses_file());
    assert!(store.set_default("reseller").expect("set"));
}

/// Fail when `text` holds the key, in any case.
#[track_caller]
pub fn assert_no_key(text: &str) {
    assert!(!text.to_lowercase().contains(KEY), "{text}");
}

/// Add every file below `dir` that holds the key to `found`.
pub fn find_key(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("a directory") {
        let path = entry.expect("entry").path();
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            find_key(&path, found);
        } else if holds_key(&fs::read(&path).expect("a file")) {
            found.push(path);
        }
    }
}

/// Whether `bytes` hold the key, also inside a zip, or a zip in it.
pub fn holds_key(bytes: &[u8]) -> bool {
    let is_key = |part: &[u8]| part.eq_ignore_ascii_case(KEY.as_bytes());
    let mut inside = unzipped(bytes).into_iter().flatten();
    bytes.windows(KEY.len()).any(is_key) || inside.any(|(_, content)| holds_key(&content))
}

/// The names and contents in the zip `bytes`, folders left out; `None` for
/// what is no zip.
pub fn unzipped(bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut files = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).expect("entry");
        if entry.is_dir() {
            continue;
        }
        let mut content = Vec::new();
        entry.read_to_end(&mut content).expect("content");
        files.push((entry.name().expect("a name").into_owned(), content));
    }
    files.sort();
    Some(files)
}

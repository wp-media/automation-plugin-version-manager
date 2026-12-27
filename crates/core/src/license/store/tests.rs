//! Tests of the license store: what it keeps, what it refuses, and that no
//! refusal holds a key.

use std::fs;

use tempfile::TempDir;

use super::*;

mod default;

const KEY: &str = "Zq7-Xk_9";

/// A store in a fresh folder, removed on drop.
fn store() -> (TempDir, LicenseStore) {
    let dir = TempDir::new().unwrap();
    let store = LicenseStore::new(dir.path().join(LICENSES_FILE_NAME));
    (dir, store)
}

/// A license called `name`.
fn license(name: &str) -> License {
    License::new(name, "qa@example.test", KEY).unwrap()
}

/// The names in the folder, sorted.
fn entries(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The names of the stored licenses, in the order of `list`.
fn stored(store: &LicenseStore) -> Vec<String> {
    let licenses = store.list().unwrap();
    licenses.iter().map(|l| l.name().to_string()).collect()
}

/// Writes `content` as the license file, private.
fn write_file(store: &LicenseStore, content: impl AsRef<[u8]>) {
    fs::write(store.path(), content).unwrap();
    set_mode(store.path(), 0o600);
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The reason of a [`LicenseError::File`] about the store's file, whose text
/// is checked too.
fn reason(store: &LicenseStore, error: LicenseError) -> String {
    let text = error.to_string();
    let LicenseError::File { path, reason } = error else {
        panic!("expected File, got {error:?}");
    };
    assert_eq!(path, store.path());
    let path = path.display();
    assert_eq!(text, format!("license file '{path}' {reason}"));
    reason
}

/// Asserts that no four characters in a row of the key are in `error`.
fn assert_no_key(error: &LicenseError) {
    let shown = format!("{error} {error:?} {error:#?}").to_lowercase();
    let key = KEY.to_lowercase();
    for start in 0..=key.len() - 4 {
        let part = &key[start..start + 4];
        assert!(!shown.contains(part), "{part} in {shown}");
    }
}

// ---- what it keeps ----

#[test]
fn a_license_comes_back_as_it_was_stored() {
    let (dir, store) = store();
    assert!(store.list().unwrap().is_empty());
    assert_eq!(entries(&dir), Vec::<String>::new());

    assert!(!store.add(license("reseller"), false).unwrap());
    assert_eq!(store.get(" reseller\n").unwrap(), license("reseller"));
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
    // The format, which older and newer builds share.
    let expected = r#"{"version":1,"licenses":[{"name":"reseller","email":"qa@example.test","key":"Zq7-Xk_9"}]}"#;
    let text = fs::read_to_string(store.path()).unwrap();
    assert_eq!(text.split_whitespace().collect::<String>(), expected);
}

#[test]
fn licenses_are_listed_and_written_by_name() {
    let (_dir, store) = store();
    for name in ["b", "c", "a"] {
        store.add(license(name), false).unwrap();
    }
    assert_eq!(stored(&store), ["a", "b", "c"]);
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.find(r#""a""#) < text.find(r#""b""#));

    write_file(
        &store,
        r#"{"licenses":[{"key":"fakekey1","name":"z","email":"a@b.c"},
            {"key":"fakekey1","name":"y","email":"a@b.c"}],"version":1}"#,
    );
    assert_eq!(stored(&store), ["y", "z"]);
}

#[test]
fn a_taken_name_is_replaced_only_when_asked() {
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    store.add(license("b"), false).unwrap();
    let other = License::new("a", "new@example.test", "fakekey2").unwrap();

    let error = store.add(other.clone(), false).unwrap_err();
    assert_eq!(error.to_string(), "a license named 'a' exists already");
    assert_eq!(store.get("a").unwrap(), license("a"));

    assert!(store.add(other.clone(), true).unwrap());
    assert_eq!(store.list().unwrap(), [other, license("b")]);
    // Asked, but there is none to replace.
    assert!(!store.add(license("c"), true).unwrap());
}

#[test]
fn removing_the_last_license_deletes_the_file_but_not_the_lock() {
    let (dir, store) = store();
    store.add(license("a"), false).unwrap();
    store.add(license("b"), false).unwrap();
    assert_eq!(store.remove(" a ").unwrap(), license("a"));
    assert_eq!(stored(&store), ["b"]);
    assert_eq!(store.remove("b").unwrap(), license("b"));
    assert_eq!(entries(&dir), ["licenses.json.lock"]);
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn a_license_is_removed_as_it_was_seen_or_not_at_all() {
    let (dir, store) = store();
    // Not stored: nothing is created either.
    assert!(!store.remove_unchanged(&license("a")).unwrap());
    assert_eq!(entries(&dir), Vec::<String>::new());

    for now in [
        License::new("a", "new@example.test", KEY).unwrap(),
        License::new("a", "qa@example.test", "fakekey2").unwrap(),
    ] {
        store.add(now.clone(), true).unwrap();
        assert!(!store.remove_unchanged(&license("a")).unwrap());
        assert_eq!(store.list().unwrap(), [now]);
    }
    store.add(license("a"), true).unwrap();
    store.add(license("b"), false).unwrap();
    assert!(store.remove_unchanged(&license("a")).unwrap());
    assert_eq!(stored(&store), ["b"]);
}

#[test]
fn a_license_replaced_while_the_lock_is_awaited_stays() {
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    let replaced = License::new("a", "new@example.test", KEY).unwrap();

    let calls = std::cell::Cell::new(0);
    let removed = store.remove_at(|licenses| {
        // Another apvm replaces it after the first look, before the lock.
        if calls.replace(calls.get() + 1) == 0 {
            store.add(replaced.clone(), true).unwrap();
        }
        index_of(licenses, |stored| *stored == license("a"))
    });
    assert!(matches!(removed, Err(LicenseError::NotFound { .. })));
    assert_eq!(calls.get(), 2);
    assert_eq!(store.list().unwrap(), [replaced]);
}

#[test]
fn a_license_is_updated_in_each_of_its_values() {
    let changes = [
        ("b", "new@example.test", KEY),
        ("b", "qa@example.test", "fakekey2"),
        ("z", "qa@example.test", KEY),
        ("z", "new@example.test", "fakekey2"),
        // Nothing new is no error either.
        ("b", "qa@example.test", KEY),
    ];
    for (name, email, key) in changes {
        let (dir, store) = store();
        for name in ["a", "b", "c"] {
            store.add(license(name), false).unwrap();
        }
        let new = License::new(name, email, key).unwrap();
        assert!(store.update_unchanged(&license("b"), new.clone()).unwrap());

        // The others are as they were, and the order is by the new name.
        let mut expected = [license("a"), new, license("c")];
        expected.sort_by(|a, b| a.name().cmp(b.name()));
        assert_eq!(store.list().unwrap(), expected);
        assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
        #[cfg(unix)]
        assert_eq!(mode_of(store.path()), 0o600);
    }
}

#[test]
fn an_update_never_takes_another_licenses_name() {
    let (dir, store) = store();
    store.add(license("a"), false).unwrap();
    store.add(license("b"), false).unwrap();
    fs::remove_file(dir.path().join("licenses.json.lock")).unwrap();
    let before = fs::read(store.path()).unwrap();

    let new = License::new("b", "new@example.test", "fakekey2").unwrap();
    let error = store.update_unchanged(&license("a"), new).unwrap_err();
    assert!(
        matches!(&error, LicenseError::Exists { name } if name == "b"),
        "{error:?}"
    );
    assert_eq!(fs::read(store.path()).unwrap(), before);
    // Told by the look without the lock.
    assert_eq!(entries(&dir), ["licenses.json"]);
}

#[test]
fn a_license_is_updated_as_it_was_seen_or_not_at_all() {
    let (dir, store) = store();
    let new = License::new("b", "new@example.test", "fakekey2").unwrap();
    assert!(!store.update_unchanged(&license("a"), new.clone()).unwrap());
    assert_eq!(entries(&dir), Vec::<String>::new());

    // Gone, or stored with another email or key. That the new name is taken
    // does not matter then.
    let entry = |name: &str, email: &str, key: &str| {
        format!(r#"{{"name":"{name}","email":"{email}","key":"{key}"}}"#)
    };
    let taken = entry("b", "qa@example.test", KEY);
    for licenses in [
        taken.clone(),
        format!("{},{taken}", entry("a", "new@example.test", KEY)),
        format!("{},{taken}", entry("a", "qa@example.test", "fakekey2")),
    ] {
        let text = format!(r#"{{"version":1,"licenses":[{licenses}]}}"#);
        write_file(&store, &text);
        assert!(!store.update_unchanged(&license("a"), new.clone()).unwrap());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), text);
        assert_eq!(entries(&dir), ["licenses.json"]);
    }
}

#[test]
fn what_changes_while_the_lock_is_awaited_stops_an_update() {
    let replaced = License::new("a", "new@example.test", KEY).unwrap();
    // Meanwhile another apvm changes the license, or takes the new name.
    for (meanwhile, exists) in [(replaced, false), (license("b"), true)] {
        let (_dir, store) = store();
        store.add(license("a"), false).unwrap();
        let calls = std::cell::Cell::new(0);
        let updated = store.edit_at(
            |licenses| {
                let found = index_to_update(licenses, &license("a"), "b");
                // After the first look, before the lock.
                if calls.replace(calls.get() + 1) == 0 {
                    assert!(found.is_ok());
                    store.add(meanwhile.clone(), true).unwrap();
                }
                found
            },
            |licenses, index| licenses[index] = license("b"),
        );
        match updated.unwrap_err() {
            LicenseError::Exists { name } if exists => assert_eq!(name, "b"),
            LicenseError::NotFound { .. } if !exists => {}
            error => panic!("{error:?}"),
        }
        assert_eq!(calls.get(), 2);
        assert_eq!(store.get(meanwhile.name()).unwrap(), meanwhile);
        assert_eq!(store.list().unwrap().len(), if exists { 2 } else { 1 });
    }
}

#[test]
fn of_many_updates_of_one_license_only_the_first_lands() {
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    let start = std::sync::Barrier::new(8);
    let updated: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (store, start) = (&store, &start);
                scope.spawn(move || {
                    let name = format!("t{n}");
                    start.wait();
                    let done = store.update_unchanged(&license("a"), license(&name));
                    done.unwrap().then_some(name)
                })
            })
            .collect();
        threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap())
            .collect()
    });
    assert_eq!(updated.len(), 1);
    assert_eq!(stored(&store), updated);
}

#[test]
fn an_update_of_a_broken_file_is_refused_without_the_key() {
    let (dir, store) = store();
    write_file(&store, KEY);
    let error = store
        .update_unchanged(&license("a"), license("b"))
        .unwrap_err();
    assert_no_key(&error);
    assert!(reason(&store, error).starts_with("is not valid (line 1, column 1)"));
    assert_eq!(fs::read_to_string(store.path()).unwrap(), KEY);
    assert_eq!(entries(&dir), ["licenses.json"]);
}

#[test]
fn an_unknown_name_is_never_repeated_and_creates_nothing() {
    let (dir, store) = store();
    for error in [store.get(KEY).unwrap_err(), store.remove(KEY).unwrap_err()] {
        assert_eq!(
            error.to_string(),
            "no license has that name (none is stored; add one with 'apvm license add')"
        );
        assert_no_key(&error);
    }
    assert_eq!(entries(&dir), Vec::<String>::new());

    store.add(license("b"), false).unwrap();
    store.add(license("a"), false).unwrap();
    for error in [store.get(KEY).unwrap_err(), store.remove(KEY).unwrap_err()] {
        assert_eq!(error.to_string(), "no license has that name (stored: a, b)");
        assert_no_key(&error);
    }
    assert_eq!(stored(&store), ["a", "b"]);
}

#[test]
fn a_license_is_not_given_beside_any_stored_key() {
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    let other = License::new("b", "qa@example.test", "otherkey").unwrap();
    store.add(other, false).unwrap();

    let found = store.get_unless_typed(" a ", &[("--ver", "3.23.5")]);
    assert_eq!(found.unwrap(), license("a"));
    // Its own key, and that of a license nobody asked for.
    for value in [KEY, "x/OTHERKEY"] {
        let error = store
            .get_unless_typed("a", &[("--ver", value)])
            .unwrap_err();
        assert!(matches!(error, LicenseError::KeyTyped { .. }), "{error:?}");
        assert_eq!(error.code(), Some("invalid_input"));
        assert_no_key(&error);
    }
    // An unknown name comes first: it tells which names there are.
    let error = store.get_unless_typed(KEY, &[("--ver", KEY)]).unwrap_err();
    assert!(matches!(error, LicenseError::NotFound { .. }), "{error:?}");
    assert_no_key(&error);
}

#[test]
fn missing_folders_are_created() {
    let (dir, _) = store();
    let store = LicenseStore::new(dir.path().join("a/b/licenses.json"));
    assert!(store.list().unwrap().is_empty());
    assert_eq!(entries(&dir), Vec::<String>::new());
    store.add(license("a"), false).unwrap();
    assert_eq!(stored(&store), ["a"]);
    #[cfg(unix)]
    assert_eq!(mode_of(&dir.path().join("a")), 0o700);
}

#[test]
fn an_override_counts_unless_unset_or_empty() {
    assert_eq!(non_empty_path(None), None);
    assert_eq!(non_empty_path(Some("".into())), None);
    assert_eq!(non_empty_path(Some("x".into())), Some("x".into()));
    assert_eq!(LICENSES_ENV, "APVM_LICENSES");
}

// ---- content it refuses ----

#[test]
fn broken_content_is_refused_with_its_place_and_without_the_key() {
    let entry = |name: &str, email: &str, key: &str| {
        format!(r#"{{"name":"{name}","email":"{email}","key":"{key}"}}"#)
    };
    let document = |entries: &str| format!(r#"{{"version":1,"licenses":[{entries}]}}"#);
    let good = entry("a", "a@b.c", KEY);
    let utf16: Vec<u8> = format!("\u{feff}{}", document(&good))
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (b"".into(), "line 1, column 0"),
        (KEY.into(), "line 1, column 1"),
        (format!("\"{KEY}\"").into(), "line 1, column 10"),
        (document(&good)[..40].into(), "line 1, column 40"),
        (
            format!("{}\n{KEY}", document(&good)).into(),
            "line 2, column 1",
        ),
        (utf16.clone(), "not UTF-8 text"),
        (utf16[2..].into(), "line 1, column 2"), // no byte order mark
        (br#"{"licenses":[]}"#.into(), "line 1, column 15"),
        (br#"{"version":1}"#.into(), "line 1, column 13"),
        (br#"{"version":0,"licenses":[]}"#.into(), "version"),
        (
            format!(r#"{{"version":"{KEY}"}}"#).into(),
            "line 1, column 21",
        ),
        // The key as a field, in the wrong field or of a wrong type.
        (
            format!(r#"{{"version":1,"licenses":[],"{KEY}":1}}"#).into(),
            "line 1, column 37",
        ),
        (
            document(&format!(r#"{{"name":"a","{KEY}":""}}"#)).into(),
            "line 1, column 47",
        ),
        (document(&format!("\"{KEY}\"")).into(), "line 1, column 35"),
        (
            document(r#"{"name":"a","email":"a@b.c","key":12345678}"#).into(),
            "line 1, column 67",
        ),
        (
            document(&entry(KEY, "a@b.c", KEY)).into(),
            "licenses[0].name",
        ),
        (
            document(&entry("zq7-xk_9", "a@b.c", KEY)).into(),
            "licenses[0].name",
        ),
        (document(&entry("a", KEY, KEY)).into(), "licenses[0].email"),
        (
            document(&format!(
                "{good},{}",
                entry("b", "a@b.c", &format!("{KEY}0"))
            ))
            .into(),
            "licenses[1].key",
        ),
        (
            document(&format!("{good},{}", entry("a ", "x@y.z", KEY))).into(),
            "licenses[1].name",
        ),
    ];
    for (content, place) in cases {
        let (dir, store) = store();
        write_file(&store, &content);
        let shown = String::from_utf8_lossy(&content);
        for error in [
            store.list().unwrap_err(),
            store.get("a").unwrap_err(),
            store.remove("a").unwrap_err(),
            store.add(license("new"), true).unwrap_err(),
        ] {
            assert_no_key(&error);
            assert_eq!(
                reason(&store, error),
                format!("is not valid ({place}): fix it, or delete it and add the licenses again"),
                "{shown}"
            );
        }
        // Never repaired.
        assert_eq!(fs::read(store.path()).unwrap(), content, "{shown}");
        assert!(!entries(&dir).iter().any(|name| name.ends_with(".tmp")));
    }
}

#[test]
fn a_byte_order_mark_and_no_licenses_are_fine() {
    let (_dir, store) = store();
    write_file(&store, "\u{feff}{\"version\": 1, \"licenses\": []}\r\n");
    assert!(store.list().unwrap().is_empty());
    store.add(license("a"), false).unwrap();
    assert_eq!(stored(&store), ["a"]);
}

#[test]
fn a_newer_file_is_recognized_before_its_unknown_fields() {
    let (_dir, store) = store();
    let newer = r#"{"version": 2, "licences": {"a": true}, "more": []}"#;
    write_file(&store, newer);
    for error in [
        store.list().unwrap_err(),
        store.add(license("a"), true).unwrap_err(),
    ] {
        assert_eq!(
            reason(&store, error),
            "was written by a newer apvm (version 2): update apvm"
        );
    }
    assert_eq!(fs::read_to_string(store.path()).unwrap(), newer);
}

/// A key of digits only, typed as the version, is a "newer" one.
#[test]
fn a_version_that_may_be_a_key_is_not_repeated() {
    let (_dir, store) = store();
    for (version, text) in [
        ("999", " (version 999)"),
        ("1000", ""),
        ("12345678", ""),
        ("18446744073709551615", ""),
    ] {
        write_file(&store, format!(r#"{{"version": {version}}}"#));
        let error = store.list().unwrap_err();
        assert_eq!(
            reason(&store, error),
            format!("was written by a newer apvm{text}: update apvm")
        );
    }
}

#[test]
fn a_file_may_have_one_mebibyte_and_no_more() {
    let (_dir, store) = store();
    let mut text = r#"{"version": 1, "licenses": []}"#.to_string();
    text.push_str(&" ".repeat(MAX_BYTES - text.len()));
    write_file(&store, &text);
    assert!(store.list().unwrap().is_empty());
    text.push(' ');
    write_file(&store, &text);
    let error = store.list().unwrap_err();
    assert_eq!(reason(&store, error), "is larger than 1 MiB");
}

#[test]
fn a_file_too_large_to_be_read_again_is_not_written() {
    let (dir, store) = store();
    store.add(license("kept"), false).unwrap();
    let many = (0..12_000).map(|n| license(&format!("n{n}"))).collect();
    let error = store.save(many, &SystemAccess).unwrap_err();
    assert_eq!(reason(&store, error), "would be larger than 1 MiB");
    assert_eq!(stored(&store), ["kept"]);
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
}

// ---- files it refuses ----

#[test]
fn a_folder_in_the_files_place_is_refused() {
    let (dir, store) = store();
    fs::create_dir(store.path()).unwrap();
    for error in [
        store.list().unwrap_err(),
        store.add(license("a"), true).unwrap_err(),
        store.remove("a").unwrap_err(),
    ] {
        assert_eq!(reason(&store, error), "is not a regular file");
    }
    assert_eq!(entries(&dir), ["licenses.json"]);
}

#[test]
fn a_path_that_names_no_file_is_refused() {
    let error = LicenseStore::new("").list().unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid license file path '': the path names no file"
    );
    assert_eq!(error.code(), None);
}

#[cfg(unix)]
#[test]
fn links_and_special_files_are_refused_and_left_alone() {
    use std::os::unix::{fs::symlink, net::UnixListener};
    let link = "is a symbolic link, which apvm does not follow";
    let (dir, store) = store();
    let target = dir.path().join("target");
    let all = |store: &LicenseStore| {
        [
            store.list().unwrap_err(),
            store.add(license("a"), true).unwrap_err(),
            store.remove("a").unwrap_err(),
        ]
    };

    // Dangling, then to a good file.
    symlink(&target, store.path()).unwrap();
    for _ in 0..2 {
        for error in all(&store) {
            assert_eq!(reason(&store, error), link);
        }
        LicenseStore::new(&target).add(license("a"), true).unwrap();
    }
    assert_eq!(entries(&dir), ["licenses.json", "target", "target.lock"]);

    fs::remove_file(store.path()).unwrap();
    let _socket = UnixListener::bind(store.path()).unwrap();
    for error in all(&store) {
        assert_eq!(reason(&store, error), "is not a regular file");
    }

    // The lock file: named itself, and its target stays empty.
    fs::remove_file(store.path()).unwrap();
    let lock = dir.path().join("licenses.json.lock");
    let theirs = dir.path().join("theirs");
    symlink(&theirs, &lock).unwrap();
    let error = store.add(license("a"), false).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("license file '{}' {link}", lock.display())
    );
    assert!(!theirs.exists() && !store.path().exists());
}

#[cfg(unix)]
#[test]
fn a_file_open_to_others_is_refused_unread() {
    let (dir, store) = store();
    // Broken too: the mode is told, so the content was not looked at.
    write_file(&store, KEY);
    for mode in [0o644, 0o640, 0o604] {
        set_mode(store.path(), mode);
        for error in [
            store.list().unwrap_err(),
            store.add(license("a"), true).unwrap_err(),
            store.remove("a").unwrap_err(),
        ] {
            assert_eq!(
                reason(&store, error),
                format!(
                    "can be read by other users (mode 0{mode:o}): run chmod 600 on it, or, \
                         if that has no effect, point APVM_LICENSES at a file on another file system"
                )
            );
        }
        assert_eq!(mode_of(store.path()), mode);
    }
    // Refused before the lock file was made.
    assert_eq!(entries(&dir), ["licenses.json"]);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_an_io_error() {
    if rustix::process::geteuid().is_root() {
        return; // root reads it all the same
    }
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    set_mode(store.path(), 0o000);
    let error = store.list().unwrap_err();
    let start = format!(
        "cannot read the license file '{}': ",
        store.path().display()
    );
    assert!(error.to_string().starts_with(&start), "{error}");
    assert_eq!(error.code(), None);
}

#[test]
fn what_the_user_can_fix_is_invalid_input() {
    for error in [
        LicenseError::InvalidKey,
        LicenseError::NotFound { known: vec![] },
        LicenseError::Exists { name: "a".into() },
        LicenseStore::new("x").refused("is odd"),
    ] {
        assert_eq!(error.code(), Some("invalid_input"), "{error:?}");
    }
}

#[test]
fn control_characters_in_the_path_are_escaped() {
    let error = LicenseStore::new("a\u{1b}[2J").refused("is odd");
    assert!(!error.to_string().contains('\u{1b}'), "{error}");
}

// ---- other users, other file systems ----

/// `sudo apvm`: the stored file belongs to the user.
struct FileOfAnother;
impl Access for FileOfAnother {
    fn refusal(&self, _file: &fs::File, _purpose: Purpose) -> io::Result<Option<String>> {
        Ok(Some("is not yours".to_string()))
    }
}

/// `sudo apvm`: there is no file yet, and its folder belongs to the user.
struct FolderOfAnother;
impl Access for FolderOfAnother {
    fn foreign_folder(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        Ok(path.parent().map(Path::to_path_buf))
    }
}

/// Root, for a user's private file: reads it, but does not change it.
struct RootReads;
impl Access for RootReads {
    fn refusal(&self, _file: &fs::File, purpose: Purpose) -> io::Result<Option<String>> {
        Ok((purpose == Purpose::Change).then(|| "is not yours".to_string()))
    }
}

#[test]
fn root_reads_a_users_file_but_does_not_change_it() {
    let (dir, store) = store();
    write_file(&store, r#"{"version":1,"licenses":[]}"#);
    assert!(store.list_with(&RootReads).unwrap().is_empty());
    for error in [
        store.add_with(license("a"), true, &RootReads).unwrap_err(),
        store.check_writable_with(&RootReads).unwrap_err(),
        // Under the lock, too.
        store.load(&RootReads, Purpose::Change).unwrap_err(),
    ] {
        assert_eq!(reason(&store, error), "is not yours");
    }
    assert_eq!(entries(&dir), ["licenses.json"]);
}

#[test]
fn whether_a_change_is_possible_is_told_without_making_one() {
    let (dir, store) = store();
    store.check_writable().unwrap();
    let error = store.check_writable_with(&FolderOfAnother).unwrap_err();
    assert!(reason(&store, error).starts_with("cannot be created: the folder"));
    assert_eq!(entries(&dir), Vec::<String>::new());

    write_file(&store, KEY);
    let error = store.check_writable().unwrap_err();
    assert_no_key(&error);
    assert!(reason(&store, error).starts_with("is not valid (line 1, column 1)"));
    write_file(&store, r#"{"version":1,"licenses":[]}"#);
    store.check_writable().unwrap();
    // The folder does not matter once there is a file.
    store.check_writable_with(&FolderOfAnother).unwrap();
    assert_eq!(entries(&dir), ["licenses.json"]);

    fs::remove_file(store.path()).unwrap();
    fs::create_dir(store.path()).unwrap();
    let error = store.check_writable().unwrap_err();
    assert_eq!(reason(&store, error), "is not a regular file");
}

/// A file system without modes: a new, still empty file is not private.
struct NoModes;
impl Access for NoModes {
    fn refusal(&self, file: &fs::File, _purpose: Purpose) -> io::Result<Option<String>> {
        let empty = file.metadata()?.len() == 0;
        Ok(empty.then(|| "can be read".to_string()))
    }
}

/// Never waits for the lock.
struct NoWait;
impl Access for NoWait {
    fn lock_wait(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

/// Notes, at each look at a file, whether the lock is held.
struct SeesLock<'a> {
    store: &'a LicenseStore,
    held: std::cell::RefCell<Vec<bool>>,
}
impl Access for SeesLock<'_> {
    fn refusal(&self, _file: &fs::File, _purpose: Purpose) -> io::Result<Option<String>> {
        let lock = FileLock::acquire(self.store.path(), std::time::Duration::ZERO, &CONTEXTS);
        self.held.borrow_mut().push(lock.is_err());
        Ok(None)
    }
}

#[test]
fn a_change_reads_and_writes_under_the_lock() {
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    let access = SeesLock {
        store: &store,
        held: Default::default(),
    };
    store.add_with(license("b"), false, &access).unwrap();
    // The first look, the file read again, the new file about to be written.
    assert_eq!(access.held.into_inner(), [false, true, true]);
}

#[test]
fn the_owner_is_checked_before_the_lock_file_is_made() {
    let (dir, store) = store();
    let error = store
        .add_with(license("a"), false, &FolderOfAnother)
        .unwrap_err();
    assert_eq!(
        reason(&store, error),
        format!(
            "cannot be created: the folder '{}' belongs to another user; \
             run apvm as that user, or point APVM_LICENSES at a file elsewhere",
            dir.path().display()
        )
    );
    assert_eq!(entries(&dir), Vec::<String>::new());

    let text = r#"{"version":1,"licenses":[]}"#;
    write_file(&store, text);
    let error = store
        .add_with(license("a"), false, &FileOfAnother)
        .unwrap_err();
    assert_eq!(reason(&store, error), "is not yours");
    assert_eq!(entries(&dir), ["licenses.json"]);
    assert_eq!(fs::read_to_string(store.path()).unwrap(), text);
    // With a file, the folder does not matter.
    store
        .add_with(license("a"), false, &FolderOfAnother)
        .unwrap();
}

#[test]
fn no_key_is_written_to_a_file_that_is_not_private() {
    let (dir, store) = store();
    let not_private = "cannot be made private on this file system: \
                       point APVM_LICENSES at a file on another one";
    let error = store.add_with(license("a"), false, &NoModes).unwrap_err();
    assert_eq!(reason(&store, error), not_private);
    assert_eq!(entries(&dir), ["licenses.json.lock"]);

    store.add(license("a"), false).unwrap();
    let error = store.add_with(license("b"), false, &NoModes).unwrap_err();
    assert_eq!(reason(&store, error), not_private);
    assert_eq!(stored(&store), ["a"]);
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
}

#[test]
fn a_held_lock_stops_a_change_but_no_reader() {
    let (_dir, store) = store();
    store.add(license("a"), false).unwrap();
    let held = FileLock::acquire(store.path(), std::time::Duration::ZERO, &CONTEXTS).unwrap();
    let error = store.add_with(license("b"), false, &NoWait).unwrap_err();
    let path = store.path().display();
    assert_eq!(
        error.to_string(),
        format!("license file '{path}' is locked: another apvm held it for 0 s")
    );
    assert_eq!(error.code(), None);
    assert_eq!(stored(&store), ["a"]);
    drop(held);
    assert_eq!(SystemAccess.lock_wait().as_secs(), 10);
}

/// A killed apvm leaves its temp file, key included.
#[test]
fn every_change_deletes_what_a_killed_one_left() {
    let (dir, store) = store();
    let leftover = dir.path().join(".licenses.json.1.2.tmp");
    let plant = || fs::write(&leftover, KEY).unwrap();
    let theirs = dir.path().join(".licenses.json.old.1.2.tmp");
    fs::write(&theirs, "theirs").unwrap();

    plant();
    store.add(license("a"), false).unwrap();
    assert!(!leftover.exists());
    plant();
    assert!(store.add(license("a"), false).is_err()); // taken
    assert!(!leftover.exists());
    plant();
    store.list().unwrap();
    assert!(leftover.exists(), "a read holds no lock");
    store.remove("a").unwrap();
    assert_eq!(
        entries(&dir),
        [".licenses.json.old.1.2.tmp", "licenses.json.lock"]
    );
}

#[test]
fn a_folder_named_as_a_leftover_does_not_fail_a_change() {
    let (dir, store) = store();
    fs::create_dir(dir.path().join(".licenses.json.1.2.tmp")).unwrap();
    store.add(license("a"), false).unwrap();
    assert_eq!(stored(&store), ["a"]);
}

/// Deleted only under the lock: its owner may be writing that very file.
#[test]
fn a_writers_temp_file_is_left_alone() {
    let (dir, store) = store();
    let _held = FileLock::acquire(store.path(), std::time::Duration::ZERO, &CONTEXTS).unwrap();
    let temp = dir.path().join(".licenses.json.1.2.tmp");
    fs::write(&temp, "").unwrap();
    assert!(store.add_with(license("a"), false, &NoWait).is_err());
    assert!(temp.exists());
}

#[cfg(unix)]
#[test]
fn a_failed_write_keeps_the_old_file() {
    if rustix::process::geteuid().is_root() {
        return; // root writes there all the same
    }
    let (dir, store) = store();
    store.add(license("a"), false).unwrap();
    set_mode(dir.path(), 0o500);
    let added = store.add(license("b"), false);
    let removed = store.remove("a");
    set_mode(dir.path(), 0o700);
    let start = format!(
        "cannot write the license file '{}': ",
        store.path().display()
    );
    for error in [added.unwrap_err(), removed.unwrap_err()] {
        assert!(error.to_string().starts_with(&start), "{error}");
        assert_no_key(&error);
    }
    assert_eq!(stored(&store), ["a"]);
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
}

// ---- processes and threads ----

#[test]
fn changes_of_many_threads_all_land() {
    let (_dir, store) = store();
    std::thread::scope(|scope| {
        for n in 0..8 {
            let store = &store;
            scope.spawn(move || store.add(license(&format!("t{n}")), false).unwrap());
        }
    });
    assert_eq!(stored(&store).len(), 8);
}

/// In a child process of the tests, the license file to change.
const CHILD_FILE: &str = "APVM_TEST_LICENSE_CHILD_FILE";
/// In a child process of the tests, how its licenses' names start.
const CHILD_NAME: &str = "APVM_TEST_LICENSE_CHILD_NAME";

/// Not a test of its own: what the child processes below run. Adds five
/// licenses and checks the file's mode after each.
#[test]
fn child_adds_licenses() {
    let (Some(file), Ok(name)) = (std::env::var_os(CHILD_FILE), std::env::var(CHILD_NAME)) else {
        return;
    };
    let store = LicenseStore::new(file);
    for n in 0..5 {
        store.add(license(&format!("{name}{n}")), false).unwrap();
        #[cfg(unix)]
        assert_eq!(mode_of(store.path()), 0o600);
    }
}

/// Runs [`child_adds_licenses`] through `command`, which must run the test
/// binary with the arguments added here.
fn start_child(
    mut command: std::process::Command,
    store: &LicenseStore,
    name: &str,
) -> std::process::Child {
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    command
        .args(["--exact", &format!("{module}::child_adds_licenses")])
        .env(CHILD_FILE, store.path())
        .env(CHILD_NAME, name)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

/// Asserts that the child ran its one test and passed.
fn assert_passed(child: std::process::Child) {
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

#[test]
fn changes_of_two_processes_all_land() {
    let (_dir, store) = store();
    let children = ["x", "y"].map(|name| {
        let command = std::process::Command::new(std::env::current_exe().unwrap());
        start_child(command, &store, name)
    });
    children.into_iter().for_each(assert_passed);
    assert_eq!(stored(&store).len(), 10);
}

/// The umask is the whole process's, hence a child.
#[cfg(unix)]
#[test]
fn the_file_is_private_whatever_the_umask() {
    let (dir, _) = store();
    let store = LicenseStore::new(dir.path().join("new/licenses.json"));
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", r#"umask 0; exec "$0" "$@""#])
        .arg(std::env::current_exe().unwrap());
    assert_passed(start_child(command, &store, "u"));
    assert_eq!(mode_of(store.path()), 0o600);
    assert_eq!(mode_of(&dir.path().join("new")), 0o700);
    assert_eq!(mode_of(&dir.path().join("new/licenses.json.lock")), 0o600);
}

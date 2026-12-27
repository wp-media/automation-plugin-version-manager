//! Tests of the default license: its file, what keeps it right, and what
//! refuses it.

use std::cell::RefCell;
use std::time::Duration;

use super::*;

/// The key as a license name: what a key typed in the wrong place looks like.
const KEY_AS_NAME: &str = "zq7-xk_9";

/// What a default that is not valid says after its place.
const FIX: &str = "set the default again with 'apvm license default <NAME>', \
                   or clear it with 'apvm license default --unset'";

/// Where the default of `store` is kept.
fn default_file(store: &LicenseStore) -> PathBuf {
    store.path().with_file_name("licenses.json.default")
}

/// Writes `content` as the default's file, private.
fn write_default(store: &LicenseStore, content: impl AsRef<[u8]>) {
    fs::write(default_file(store), content).unwrap();
    set_mode(&default_file(store), 0o600);
}

/// The content of a default's file that names `name`, on one line: the store
/// writes it on several.
fn naming(name: &str) -> String {
    format!(r#"{{"version":1,"name":"{name}"}}"#)
}

/// A store with the licenses `a` and `b`, and no lock file yet.
fn store_of_two() -> (TempDir, LicenseStore) {
    let (dir, store) = store();
    store.add(license("a"), false).unwrap();
    store.add(license("b"), false).unwrap();
    fs::remove_file(dir.path().join("licenses.json.lock")).unwrap();
    (dir, store)
}

/// The name of the default license.
fn default_of(store: &LicenseStore) -> Option<String> {
    let license = store.default_license().unwrap();
    license.map(|license| license.name().to_string())
}

/// The reason of a [`LicenseError::File`] about the default's file.
fn default_reason(store: &LicenseStore, error: LicenseError) -> String {
    match error {
        LicenseError::File { path, reason } if path == default_file(store) => reason,
        error => panic!("expected File about the default, got {error:?}"),
    }
}

/// Makes every change of the licenses once: an added, a renamed and a removed
/// one. `a` and `b` are as before.
fn change_all(store: &LicenseStore) {
    assert!(!store.add(license("c"), false).unwrap());
    assert!(store.update_unchanged(&license("c"), license("d")).unwrap());
    assert_eq!(store.remove("d").unwrap(), license("d"));
    assert_eq!(stored(store), ["a", "b"]);
}

/// Refuses one look at a file, counted from 1, and notes the default's file
/// at each.
struct RefusesLook<'a> {
    store: &'a LicenseStore,
    look: usize,
    defaults: RefCell<Vec<Option<String>>>,
}
impl<'a> RefusesLook<'a> {
    fn new(store: &'a LicenseStore, look: usize) -> Self {
        Self {
            store,
            look,
            defaults: RefCell::default(),
        }
    }
}
impl Access for RefusesLook<'_> {
    fn refusal(&self, _file: &fs::File, _purpose: Purpose) -> io::Result<Option<String>> {
        let mut defaults = self.defaults.borrow_mut();
        defaults.push(fs::read_to_string(default_file(self.store)).ok());
        Ok((defaults.len() == self.look).then(|| "is not yours".to_string()))
    }
}

/// Runs what another apvm does after the first look, before the lock.
struct Meanwhile<F: Fn()>(F);
impl<F: Fn()> Access for Meanwhile<F> {
    fn lock_wait(&self) -> Duration {
        (self.0)();
        SystemAccess.lock_wait()
    }
}

// ---- set, read, clear ----

#[test]
fn a_default_is_set_read_and_cleared() {
    let (dir, store) = store_of_two();
    let licenses = fs::read(store.path()).unwrap();
    assert_eq!(store.default_license().unwrap(), None);
    assert!(!store.has_default());

    assert!(store.set_default(" a\n").unwrap());
    assert_eq!(store.default_license().unwrap(), Some(license("a")));
    assert!(store.has_default());
    // The format, which later builds must read.
    assert_eq!(
        fs::read_to_string(default_file(&store)).unwrap(),
        "{\n  \"version\": 1,\n  \"name\": \"a\"\n}\n"
    );
    #[cfg(unix)]
    assert_eq!(mode_of(&default_file(&store)), 0o600);
    let files = [
        "licenses.json",
        "licenses.json.default",
        "licenses.json.lock",
    ];
    assert_eq!(entries(&dir), files);

    assert!(store.set_default("b").unwrap());
    assert_eq!(default_of(&store).as_deref(), Some("b"));

    assert!(store.clear_default().unwrap());
    assert!(!store.clear_default().unwrap());
    assert_eq!(store.default_license().unwrap(), None);
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
    // The licenses were never written.
    assert_eq!(fs::read(store.path()).unwrap(), licenses);
}

#[test]
fn setting_the_same_default_again_writes_nothing() {
    let (_dir, store) = store_of_two();
    // Not as the store writes it: writing would show.
    write_default(&store, naming("a"));
    assert!(!store.set_default("a").unwrap());
    let text = fs::read_to_string(default_file(&store)).unwrap();
    assert_eq!(text, naming("a"));
}

#[test]
fn only_a_stored_license_becomes_the_default() {
    let (dir, empty) = store();
    let error = empty.set_default(KEY_AS_NAME).unwrap_err();
    assert!(matches!(error, LicenseError::NotFound { .. }), "{error:?}");
    assert_no_key(&error);
    assert_eq!(entries(&dir), Vec::<String>::new());

    let (dir, store) = store_of_two();
    let error = store.set_default(KEY_AS_NAME).unwrap_err();
    assert_eq!(error.to_string(), "no license has that name (stored: a, b)");
    assert_eq!(entries(&dir), ["licenses.json"]);
}

#[test]
fn a_store_without_a_default_has_no_file_of_one() {
    let (dir, store) = store_of_two();
    change_all(&store);
    store.get("a").unwrap();
    assert!(!store.clear_default().unwrap());
    assert_eq!(store.default_license().unwrap(), None);
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
}

#[test]
fn clearing_no_default_creates_nothing() {
    let (dir, store) = store();
    assert!(!store.clear_default().unwrap());
    assert_eq!(entries(&dir), Vec::<String>::new());
    let store = LicenseStore::new(dir.path().join("a/licenses.json"));
    assert!(!store.clear_default().unwrap());
    assert_eq!(store.default_license().unwrap(), None);
    assert_eq!(entries(&dir), Vec::<String>::new());
}

#[test]
fn a_path_that_names_no_file_has_no_default() {
    let (dir, _) = store();
    for path in [PathBuf::new(), dir.path().join("..")] {
        let store = LicenseStore::new(path);
        assert!(!store.has_default());
        for error in [
            store.default_license().unwrap_err(),
            store.set_default("a").unwrap_err(),
            store.clear_default().unwrap_err(),
        ] {
            let text = error.to_string();
            assert!(text.starts_with("invalid license file path"), "{text}");
        }
    }
    assert_eq!(entries(&dir), Vec::<String>::new());
}

// ---- changes of the licenses ----

#[test]
fn the_default_follows_its_license() {
    let (dir, store) = store_of_two();
    store.set_default("a").unwrap();
    change_all(&store);
    assert_eq!(default_of(&store).as_deref(), Some("a"));

    // Replaced: the default gives the new values.
    let replaced = License::new("a", "new@example.test", "fakekey2").unwrap();
    assert!(store.add(replaced.clone(), true).unwrap());
    assert_eq!(store.default_license().unwrap(), Some(replaced.clone()));
    // Renamed, to a name that sorts behind the other.
    assert!(store.update_unchanged(&replaced, license("z")).unwrap());
    assert_eq!(store.default_license().unwrap(), Some(license("z")));
    // Changed under its name.
    let edited = License::new("z", "new@example.test", KEY).unwrap();
    assert!(
        store
            .update_unchanged(&license("z"), edited.clone())
            .unwrap()
    );
    assert_eq!(store.default_license().unwrap(), Some(edited));

    // Removed, with others left and as the last one.
    store.remove("z").unwrap();
    assert_eq!(store.default_license().unwrap(), None);
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
    store.set_default("b").unwrap();
    assert!(store.remove_unchanged(&license("b")).unwrap());
    assert_eq!(entries(&dir), ["licenses.json.lock"]);
}

#[test]
fn a_change_that_is_refused_keeps_the_default() {
    let (_dir, store) = store_of_two();
    store.set_default("a").unwrap();
    assert!(store.add(license("a"), false).is_err());
    assert!(store.update_unchanged(&license("a"), license("b")).is_err());
    assert!(store.remove("c").is_err());
    assert!(!store.remove_unchanged(&license("c")).unwrap());
    assert_eq!(default_of(&store).as_deref(), Some("a"));
}

/// Left by apvm 3.8.0, which removes a license but not the default.
#[test]
fn a_default_that_is_not_stored_is_refused_without_its_name() {
    let (_dir, store) = store();
    write_default(&store, naming(KEY_AS_NAME));
    let fix = "set one with 'apvm license default <NAME>', \
               or clear it with 'apvm license default --unset'";
    let refused = |known: &str| {
        let error = store.default_license().unwrap_err();
        assert_no_key(&error);
        assert_eq!(error.code(), Some("invalid_input"));
        assert!(matches!(error, LicenseError::DefaultNotStored { .. }));
        let expected = format!("the default license is not stored any more ({known}): {fix}");
        assert_eq!(error.to_string(), expected);
    };
    refused("none is stored; add one with 'apvm license add'");
    write_file(&store, r#"{"version":1,"licenses":[]}"#);
    refused("none is stored; add one with 'apvm license add'");
    let entry = |name: &str| format!(r#"{{"name":"{name}","email":"a@b.c","key":"{KEY}"}}"#);
    let licenses = format!("{},{}", entry("b"), entry("a"));
    write_file(
        &store,
        format!(r#"{{"version":1,"licenses":[{licenses}]}}"#),
    );
    refused("stored: a, b");
    assert!(store.has_default());
}

#[test]
fn a_default_that_is_not_stored_goes_with_the_next_change() {
    let returned = License::new(KEY_AS_NAME, "qa@example.test", "fakekey2").unwrap();
    let changes: [&dyn Fn(&LicenseStore); 5] = [
        // A license of that very name does not become the default.
        &|store| assert!(!store.add(returned.clone(), false).unwrap()),
        &|store| {
            let done = store.update_unchanged(&license("a"), returned.clone());
            assert!(done.unwrap());
        },
        &|store| assert!(!store.add(license("c"), false).unwrap()),
        &|store| assert!(store.update_unchanged(&license("a"), license("c")).unwrap()),
        &|store| drop(store.remove("b").unwrap()),
    ];
    for (index, change) in changes.iter().enumerate() {
        let (dir, store) = store_of_two();
        write_default(&store, naming(KEY_AS_NAME));
        change(&store);
        assert_eq!(store.default_license().unwrap(), None, "{index}");
        let files = ["licenses.json", "licenses.json.lock"];
        assert_eq!(entries(&dir), files, "{index}");
    }
}

#[test]
fn a_refused_change_keeps_even_a_default_that_is_not_stored() {
    let (_dir, store) = store_of_two();
    write_default(&store, naming("x"));
    assert!(store.add(license("a"), false).is_err());
    let text = fs::read_to_string(default_file(&store)).unwrap();
    assert_eq!(text, naming("x"));
}

// ---- files it refuses ----

#[test]
fn a_broken_default_is_refused_with_its_place_and_can_be_set_or_cleared() {
    let not_valid = |place: &str| format!("is not valid ({place}): {FIX}");
    let newer = r#"{"version": 2, "names": ["a"]}"#;
    let cases: Vec<(Vec<u8>, String)> = vec![
        (b"".into(), not_valid("line 1, column 0")),
        (KEY.into(), not_valid("line 1, column 1")),
        (vec![0xff, 0xfe], not_valid("not UTF-8 text")),
        (br#"{"version":1}"#.into(), not_valid("line 1, column 13")),
        (br#"{"name":"a"}"#.into(), not_valid("line 1, column 12")),
        (br#"{"version":0,"name":"a"}"#.into(), not_valid("version")),
        (
            format!(r#"{{"version":1,"name":"a","{KEY}":1}}"#).into(),
            not_valid("line 1, column 34"),
        ),
        // An uppercase letter is in no name.
        (naming(KEY).into(), not_valid("name")),
        (
            newer.into(),
            "was written by a newer apvm (version 2): update apvm".to_string(),
        ),
        (
            vec![b' '; MAX_BYTES + 1],
            "is larger than 1 MiB".to_string(),
        ),
    ];
    for (content, expected) in cases {
        let (dir, store) = store_of_two();
        let put = || write_default(&store, &content);
        put();
        assert!(store.has_default());
        let error = store.default_license().unwrap_err();
        assert_no_key(&error);
        assert_eq!(default_reason(&store, error), expected);

        // It stops no change of the licenses, and is never repaired silently.
        change_all(&store);
        assert_eq!(fs::read(default_file(&store)).unwrap(), content);

        assert!(store.set_default("a").unwrap(), "{expected}");
        assert_eq!(default_of(&store).as_deref(), Some("a"));
        put();
        assert!(store.clear_default().unwrap(), "{expected}");
        assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
    }
}

#[test]
fn a_byte_order_mark_and_white_space_are_fine() {
    let (_dir, store) = store_of_two();
    write_default(&store, format!("\u{feff}{}\r\n", naming(" a ")));
    assert_eq!(default_of(&store).as_deref(), Some("a"));
    assert!(!store.set_default("a").unwrap());
}

/// Asserts that the default's file, which is refused with `expected`, is
/// neither read, set nor cleared, stops no change of the licenses and stays.
fn assert_refused_and_left_alone(dir: &TempDir, store: &LicenseStore, expected: &str) {
    assert!(store.has_default());
    let before = entries(dir);
    for error in [
        store.default_license().unwrap_err(),
        store.set_default("a").unwrap_err(),
        store.clear_default().unwrap_err(),
    ] {
        assert_eq!(default_reason(store, error), expected);
    }
    // Refused before the lock file was made.
    assert_eq!(entries(dir), before);
    change_all(store);
    let error = store.default_license().unwrap_err();
    assert_eq!(default_reason(store, error), expected);
}

#[test]
fn a_folder_in_the_defaults_place_is_refused() {
    let (dir, store) = store_of_two();
    fs::create_dir(default_file(&store)).unwrap();
    assert_refused_and_left_alone(&dir, &store, "is not a regular file");
}

#[cfg(unix)]
#[test]
fn a_link_in_the_defaults_place_is_refused() {
    let (dir, store) = store_of_two();
    let target = dir.path().join("target");
    std::os::unix::fs::symlink(&target, default_file(&store)).unwrap();
    let link = "is a symbolic link, which apvm does not follow";
    // Dangling, then to a good file.
    assert_refused_and_left_alone(&dir, &store, link);
    assert!(!target.exists());
    fs::write(&target, naming("b")).unwrap();
    set_mode(&target, 0o600);
    fs::remove_file(dir.path().join("licenses.json.lock")).unwrap();
    assert_refused_and_left_alone(&dir, &store, link);
    assert_eq!(fs::read_to_string(&target).unwrap(), naming("b"));
}

#[cfg(unix)]
#[test]
fn a_default_open_to_others_is_refused() {
    let (dir, store) = store_of_two();
    write_default(&store, naming("b"));
    set_mode(&default_file(&store), 0o644);
    let expected = "can be read by other users (mode 0644): run chmod 600 on it, or, \
                    if that has no effect, point APVM_LICENSES at a file on another file system";
    assert_refused_and_left_alone(&dir, &store, expected);
    assert_eq!(mode_of(&default_file(&store)), 0o644);
}

/// It may be another user's, so it must not stop the removal of a license.
#[cfg(unix)]
#[test]
fn a_default_that_may_not_be_read_stops_no_change() {
    if rustix::process::geteuid().is_root() {
        return; // root reads it all the same
    }
    let (_dir, store) = store_of_two();
    write_default(&store, naming("a"));
    set_mode(&default_file(&store), 0o000);
    change_all(&store);
    store.remove("a").unwrap();
    let error = store.default_license().unwrap_err();
    assert!(matches!(error, LicenseError::Io { .. }), "{error:?}");
    set_mode(&default_file(&store), 0o600);
    let text = fs::read_to_string(default_file(&store)).unwrap();
    assert_eq!(text, naming("a"));
}

/// Fails one look at a file, counted from 1, as a disk would.
struct FailsLook {
    look: usize,
    looks: std::cell::Cell<usize>,
}
impl Access for FailsLook {
    fn refusal(&self, _file: &fs::File, _purpose: Purpose) -> io::Result<Option<String>> {
        self.looks.set(self.looks.get() + 1);
        if self.looks.get() == self.look {
            return Err(io::Error::other("disk trouble"));
        }
        Ok(None)
    }
}

/// Otherwise the good file would still name the license that is gone.
#[test]
fn a_default_that_fails_to_be_read_stops_a_change() {
    let (_dir, store) = store_of_two();
    store.set_default("a").unwrap();
    // The license file twice, then the default's.
    let access = FailsLook {
        look: 3,
        looks: Default::default(),
    };
    let error = rename_a(&store, &access).unwrap_err();
    let path = default_file(&store).display().to_string();
    assert_eq!(
        error.to_string(),
        format!("cannot read the license file '{path}': disk trouble")
    );
    assert_eq!(stored(&store), ["a", "b"]);
    assert_eq!(default_of(&store).as_deref(), Some("a"));
}

#[cfg(unix)]
#[test]
fn a_folder_without_access_is_an_error_and_not_no_default() {
    if rustix::process::geteuid().is_root() {
        return; // root enters it all the same
    }
    let (dir, store) = store_of_two();
    set_mode(dir.path(), 0o000);
    let read = store.default_license();
    let cleared = store.clear_default();
    let has_default = store.has_default();
    set_mode(dir.path(), 0o700);
    for error in [read.unwrap_err(), cleared.unwrap_err()] {
        assert!(matches!(error, LicenseError::Io { .. }), "{error:?}");
    }
    assert!(!has_default);
}

#[test]
fn an_unusable_license_file_stops_the_default_but_not_clearing_it() {
    // What can be wrong with it.
    let breaks: &[fn(&LicenseStore)] = &[
        |store| write_file(store, KEY),
        |store| fs::remove_file(store.path()).unwrap(),
        |store| {
            fs::remove_file(store.path()).unwrap();
            fs::create_dir(store.path()).unwrap();
        },
        #[cfg(unix)]
        |store| set_mode(store.path(), 0o644),
        #[cfg(unix)]
        |store| {
            let target = store.path().with_file_name("target");
            fs::rename(store.path(), &target).unwrap();
            std::os::unix::fs::symlink(target, store.path()).unwrap();
        },
    ];
    for (index, break_it) in breaks.iter().enumerate() {
        let (dir, store) = store_of_two();
        write_default(&store, naming("a"));
        break_it(&store);
        let before = entries(&dir);
        for error in [
            store.default_license().unwrap_err(),
            store.set_default("b").unwrap_err(),
        ] {
            assert_no_key(&error);
            assert_eq!(error.code(), Some("invalid_input"), "{index}: {error:?}");
        }
        assert_eq!(entries(&dir), before, "{index}");
        let text = fs::read_to_string(default_file(&store)).unwrap();
        assert_eq!(text, naming("a"), "{index}");

        assert!(store.clear_default().unwrap(), "{index}");
        assert!(!store.has_default(), "{index}");
    }
}

// ---- other users, other file systems ----

#[test]
fn root_reads_a_users_default_but_does_not_change_it() {
    let (dir, store) = store_of_two();
    write_default(&store, naming("a"));
    let license = store
        .default_license_with(&RootReads, Purpose::Read)
        .unwrap();
    assert_eq!(license.unwrap().name(), "a");
    let error = store.clear_default_with(&RootReads).unwrap_err();
    assert_eq!(default_reason(&store, error), "is not yours");
    let error = store.set_default_with("b", &RootReads).unwrap_err();
    assert_eq!(reason(&store, error), "is not yours");
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.default"]);
}

/// Root with a license file of its own beside a default's file of another
/// user's: may read that one, but not change it.
struct RootBesideAnother<'a>(&'a LicenseStore);
impl Access for RootBesideAnother<'_> {
    fn refusal(&self, file: &fs::File, purpose: Purpose) -> io::Result<Option<String>> {
        // An open file has no name: its length tells the short one.
        let is_default = file.metadata()?.len() == default_file(self.0).metadata()?.len();
        Ok((is_default && purpose == Purpose::Change).then(|| "is not yours".to_string()))
    }
}

#[test]
fn a_default_that_changes_leave_alone_is_refused_when_read_to_change() {
    let (_dir, store) = store_of_two();
    write_default(&store, naming("a"));
    let access = RootBesideAnother(&store);
    let read = store.default_license_with(&access, Purpose::Read).unwrap();
    assert_eq!(read.unwrap().name(), "a");
    let to_change = || store.default_license_with(&access, Purpose::Change);
    let error = to_change().unwrap_err();
    assert_eq!(default_reason(&store, error), "is not yours");

    // That is what a change does: here a rename, which it does not follow.
    rename_a(&store, &access).unwrap();
    let text = fs::read_to_string(default_file(&store)).unwrap();
    assert_eq!(text, naming("a"));
    let error = to_change().unwrap_err();
    assert_eq!(default_reason(&store, error), "is not yours");
}

#[test]
fn ones_own_default_is_the_same_read_to_change() {
    let (_dir, store) = store_of_two();
    assert_eq!(store.default_license_to_change().unwrap(), None);
    store.set_default("a").unwrap();
    let found = store.default_license_to_change().unwrap();
    assert_eq!(found, Some(license("a")));
    write_default(&store, naming("gone"));
    let error = store.default_license_to_change().unwrap_err();
    assert!(matches!(error, LicenseError::DefaultNotStored { .. }));
}

#[test]
fn a_file_of_another_user_stops_setting_at_every_look() {
    // The license file twice and the default's, all again under the lock, and
    // the new default's.
    for look in 1..=6 {
        let (dir, store) = store_of_two();
        write_default(&store, naming("a"));
        let access = RefusesLook::new(&store, look);
        let error = store.set_default_with("b", &access).unwrap_err();
        match look {
            1 | 2 | 4 => assert_eq!(reason(&store, error), "is not yours"),
            3 | 5 => assert_eq!(default_reason(&store, error), "is not yours"),
            _ => assert_eq!(
                default_reason(&store, error),
                "cannot be made private on this file system: \
                 point APVM_LICENSES at a file on another one"
            ),
        }
        let text = fs::read_to_string(default_file(&store)).unwrap();
        assert_eq!(text, naming("a"));
        let locked = dir.path().join("licenses.json.lock").exists();
        assert_eq!(locked, look > 3, "{look}");
    }
}

#[test]
fn a_file_or_folder_of_another_user_stops_clearing() {
    for look in 1..=2 {
        let (dir, store) = store_of_two();
        write_default(&store, naming("a"));
        let access = RefusesLook::new(&store, look);
        let error = store.clear_default_with(&access).unwrap_err();
        assert_eq!(default_reason(&store, error), "is not yours");
        assert!(store.has_default());
        let locked = dir.path().join("licenses.json.lock").exists();
        assert_eq!(locked, look > 1, "{look}");
    }

    let (dir, store) = store_of_two();
    // With nothing to clear, the folder does not matter.
    assert!(!store.clear_default_with(&FolderOfAnother).unwrap());
    write_default(&store, naming("a"));
    let error = store.clear_default_with(&FolderOfAnother).unwrap_err();
    assert_eq!(
        default_reason(&store, error),
        format!(
            "cannot be deleted: the folder '{}' belongs to another user; \
             run apvm as that user, or point APVM_LICENSES at a file elsewhere",
            dir.path().display()
        )
    );
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.default"]);
}

/// Root's own license file in a user's folder: no new lock file is made.
#[test]
fn in_a_folder_of_another_user_what_was_set_can_be_cleared() {
    let (dir, store) = store_of_two();
    assert!(store.set_default_with("a", &FolderOfAnother).unwrap());
    assert!(store.clear_default_with(&FolderOfAnother).unwrap());
    assert_eq!(entries(&dir), ["licenses.json", "licenses.json.lock"]);
}

#[test]
fn no_default_is_set_in_a_folder_of_another_user() {
    let (dir, store) = store();
    let error = store.set_default_with("a", &FolderOfAnother).unwrap_err();
    assert!(reason(&store, error).starts_with("cannot be created: the folder"));
    assert_eq!(entries(&dir), Vec::<String>::new());
}

// ---- two files, one change ----

/// Renames `a` to `z`, as [`LicenseStore::update_unchanged`] does.
fn rename_a(store: &LicenseStore, access: &impl Access) -> Result<(), LicenseError> {
    store.edit(access, |stored| {
        stored.change_at(0, |licenses, index| licenses[index] = license("z"));
        Ok(())
    })
}

#[test]
fn the_default_is_written_first_and_put_back_if_the_licenses_are_not() {
    let (_dir, store) = store_of_two();
    store.set_default("a").unwrap();
    let before = fs::read_to_string(default_file(&store)).unwrap();
    // The license file twice, the default's, the new default's (4) and the new
    // license file (5).
    for look in [4, 5] {
        let access = RefusesLook::new(&store, look);
        let error = rename_a(&store, &access).unwrap_err();
        assert!(matches!(error, LicenseError::File { .. }), "{error:?}");
        assert_eq!(stored(&store), ["a", "b"]);
        let text = fs::read_to_string(default_file(&store)).unwrap();
        assert_eq!(text, before, "{look}");
        // Between the two writes the default named the new license, not stored
        // yet: a crash there leaves a default that is refused.
        if look == 5 {
            let defaults = access.defaults.into_inner();
            assert!(defaults[4].as_ref().unwrap().contains(r#""z""#));
        }
    }
    rename_a(&store, &SystemAccess).unwrap();
    assert_eq!(default_of(&store).as_deref(), Some("z"));
}

#[test]
fn a_dropped_default_is_put_back_if_the_licenses_are_not_written() {
    let (_dir, store) = store_of_two();
    store.set_default("a").unwrap();
    // The license file twice, the default's, then the new license file.
    let access = RefusesLook::new(&store, 4);
    let removed = store.edit(&access, |stored| {
        Ok(stored.change_at(0, |licenses, index| licenses.remove(index)))
    });
    assert!(removed.is_err());
    assert_eq!(access.defaults.borrow()[3], None, "deleted first");
    assert_eq!(store.default_license().unwrap(), Some(license("a")));

    write_default(&store, naming("x"));
    let access = RefusesLook::new(&store, 4);
    assert!(store.add_with(license("x"), false, &access).is_err());
    assert_eq!(access.defaults.borrow()[3], None, "deleted first");
    let error = store.default_license().unwrap_err();
    assert!(matches!(error, LicenseError::DefaultNotStored { .. }));
}

#[test]
fn what_changes_while_the_lock_is_awaited_counts() {
    // The license is removed before it becomes the default.
    let (_dir, store) = store_of_two();
    let access = Meanwhile(|| drop(store.remove("a").unwrap()));
    let error = store.set_default_with("a", &access).unwrap_err();
    assert!(matches!(error, LicenseError::NotFound { .. }), "{error:?}");
    assert!(!store.has_default());

    // The license becomes the default before it is renamed.
    let (_dir, store) = store_of_two();
    let access = Meanwhile(|| assert!(store.set_default("a").unwrap()));
    rename_a(&store, &access).unwrap();
    assert_eq!(default_of(&store).as_deref(), Some("z"));

    // The default is cleared, or a folder takes its place.
    let access = Meanwhile(|| assert!(store.clear_default().unwrap()));
    assert!(!store.clear_default_with(&access).unwrap());
    store.set_default("b").unwrap();
    let access = Meanwhile(|| {
        fs::remove_file(default_file(&store)).unwrap();
        fs::create_dir(default_file(&store)).unwrap();
    });
    let error = store.clear_default_with(&access).unwrap_err();
    assert_eq!(default_reason(&store, error), "is not a regular file");
}

#[test]
fn a_default_set_beside_a_removal_never_outlives_the_license() {
    let (_dir, store) = store_of_two();
    for _ in 0..20 {
        store.add(license("a"), true).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                match store.set_default("a") {
                    Ok(true) | Err(LicenseError::NotFound { .. }) => {}
                    other => panic!("{other:?}"),
                }
            });
            start.wait();
            store.remove("a").unwrap();
        });
        assert!(!store.has_default());
    }
}

#[test]
fn a_held_lock_stops_setting_and_clearing_but_not_reading() {
    let (_dir, store) = store_of_two();
    store.set_default("a").unwrap();
    let held = FileLock::acquire(store.path(), Duration::ZERO, &CONTEXTS).unwrap();
    for error in [
        store.set_default_with("b", &NoWait).unwrap_err(),
        store.clear_default_with(&NoWait).unwrap_err(),
    ] {
        assert!(matches!(error, LicenseError::Locked { .. }), "{error:?}");
    }
    assert_eq!(default_of(&store).as_deref(), Some("a"));
    drop(held);
}

#[test]
fn leftovers_of_a_killed_apvm_are_deleted() {
    let (dir, store) = store_of_two();
    let license_temp = dir.path().join(".licenses.json.1.2.tmp");
    let default_temp = dir.path().join(".licenses.json.default.1.2.tmp");
    let left_after = |change: &dyn Fn()| {
        fs::write(&license_temp, KEY).unwrap();
        fs::write(&default_temp, "").unwrap();
        change();
        [license_temp.exists(), default_temp.exists()]
    };
    let add = || assert!(!store.add(license("c"), true).unwrap());
    assert_eq!(left_after(&add), [false, false]);
    let set = || assert!(store.set_default("a").unwrap());
    assert_eq!(left_after(&set), [false, false]);
    // Clearing leaves everything of the license file alone.
    let clear = || assert!(store.clear_default().unwrap());
    assert_eq!(left_after(&clear), [true, false]);
}

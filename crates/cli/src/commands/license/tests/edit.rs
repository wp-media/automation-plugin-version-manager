//! Tests of `apvm license edit`.

use std::fs;

use super::*;

/// What [`Input`] answers while another apvm changes the licenses: the key is
/// typed after `change`.
pub(super) struct Meanwhile<'a> {
    /// The license file.
    pub(super) store: LicenseStore,
    /// What the other apvm does.
    pub(super) change: Change<'a>,
}

impl Input for Meanwhile<'_> {
    fn ask_email(&mut self) -> io::Result<Option<String>> {
        panic!("the email is given, or not needed");
    }

    fn ask_key(&mut self) -> io::Result<Option<String>> {
        (self.change)(&self.store);
        Ok(Some("fakekey9".into()))
    }

    fn piped(&mut self, _: usize) -> io::Result<Option<Vec<u8>>> {
        panic!("a terminal is asked instead");
    }
}

/// `reseller` ([`EMAIL`], [`KEY`]) and `agency` (`fakekey2`) stored.
fn two_stored() -> Home {
    let home = Home::with_one();
    let agency = License::new("agency", "agency@example.test", "fakekey2").expect("valid");
    let store = LicenseStore::new(home.file());
    store.add(agency, false).expect("stored");
    home
}

/// Every stored license as `(name, email, key)`.
fn stored(home: &Home) -> Vec<(String, String, String)> {
    let licenses = LicenseStore::new(home.file()).list().expect("readable");
    let values = |license: &License| {
        (
            license.name().to_string(),
            license.email().to_string(),
            license.expose_key().to_string(),
        )
    };
    licenses.iter().map(values).collect()
}

/// A terminal where the new key `fakekey9` is typed.
fn new_key() -> Script {
    Script {
        key: Some("fakekey9"),
        ..Script::default()
    }
}

/// The arguments of `line`, run while `change` happens during its question.
fn edited_while(home: &Home, line: &str, change: Change<'_>) -> Result<Outcome, Failure> {
    let store = LicenseStore::new(home.file());
    let mut input = Meanwhile { store, change };
    let mut recorder = Recorder::new();
    recorder.run(None, |console| {
        parsed(line).run(&home.file(), &mut input, console)
    })
}

#[test]
fn each_option_changes_its_value_and_keeps_the_others() {
    for (options, asked, told, expected) in [
        (
            "--email new@example.test",
            &[][..],
            "Updated license 'reseller': email.\n",
            ("reseller", "new@example.test", KEY),
        ),
        (
            "--name shop",
            &[],
            "Updated license 'shop' (was 'reseller'): name.\n",
            ("shop", EMAIL, KEY),
        ),
        (
            "--new-key",
            &["key"],
            "Updated license 'reseller': key.\n",
            ("reseller", EMAIL, "fakekey9"),
        ),
        // On a terminal it is asked for, as in `add`.
        (
            "--key-stdin",
            &["key"],
            "Updated license 'reseller': key.\n",
            ("reseller", EMAIL, "fakekey9"),
        ),
        (
            "--key-stdin --new-key --name shop --email new@example.test",
            &["key"],
            "Updated license 'shop' (was 'reseller'): name, email, key.\n",
            ("shop", "new@example.test", "fakekey9"),
        ),
    ] {
        let home = two_stored();
        let mut input = new_key();
        let line = format!("edit reseller {options}");
        assert_eq!(home.text(&line, &mut input, None), told, "{line}");
        assert_eq!(input.asked, asked, "{line}");
        let (name, email, key) = expected;
        let agency = ("agency", "agency@example.test", "fakekey2");
        let expected = [agency, (name, email, key)]
            .map(|(name, email, key)| (name.into(), email.into(), key.into()));
        assert_eq!(stored(&home), expected, "{line}");
    }
}

#[test]
fn a_piped_key_is_read_only_with_key_stdin() {
    let home = Home::with_one();
    let mut input = pipe(b"fakekey9\r\n");
    let refused = home.run("edit reseller --new-key", &mut input, None);
    let (code, message) = refused.refusal();
    assert_eq!(code, "invalid_input");
    assert!(message.contains("pass --key-stdin"), "{message}");
    assert_eq!(input.asked, ["key"], "the pipe is left alone");
    assert_eq!(home.key(), KEY);

    let mut input = pipe(b"fakekey9\r\n");
    home.text("edit reseller --key-stdin", &mut input, None);
    assert_eq!(input.asked, ["key", "pipe"]);
    assert_eq!(home.key(), "fakekey9");
}

#[test]
fn a_new_key_that_is_refused_changes_nothing() {
    for (line, piped, expected) in [
        ("", &b"fakekey1\nfakekey1\n"[..], "one line of text"),
        ("", b"fakekey1x", "invalid license key"),
        // The new key in the new name, and in the one that is kept.
        (
            "--name my-newkey99",
            b"NEWKEY99",
            "must not contain the license key",
        ),
        ("", b"reseller", "must not contain the license key"),
    ] {
        let home = Home::with_one();
        let line = format!("edit reseller --email new@example.test --key-stdin {line}");
        let (code, message) = home.run(&line, &mut pipe(piped), None).refusal();
        assert_eq!(code, "invalid_input", "{line}");
        assert!(message.contains(expected), "{line}: {message}");
        let kept = ("reseller".into(), EMAIL.into(), KEY.into());
        assert_eq!(stored(&home), [kept], "{line}");
    }
}

#[test]
fn the_same_values_again_write_nothing() {
    let home = Home::with_one();
    // Not as apvm writes it, so writing would show; no lock is taken either.
    let text = fs::read_to_string(home.file()).expect("the file") + "\n\n";
    fs::write(home.file(), &text).expect("written");
    let lock = home.dir.path().join("licenses.json.lock");
    fs::remove_file(&lock).expect("the lock file");
    let line = "edit reseller --name reseller --email qa@example.test --new-key";
    assert_eq!(
        home.text(line, &mut terminal(), None),
        "License 'reseller' is unchanged.\n"
    );
    assert_eq!(fs::read_to_string(home.file()).expect("the file"), text);
    assert!(!lock.exists());
}

#[test]
fn what_can_be_refused_early_is_refused_before_the_question() {
    let home = two_stored();
    let before = stored(&home);
    let taken = "a license named 'agency' exists already: choose another name, or remove that \
                 one first";
    for (line, expected) in [
        ("edit reseller --name Shop", "invalid license name"),
        ("edit reseller --name fakekey1", "--name contains a stored"),
        ("edit reseller --name FAKEKEY1", "invalid license name"),
        // Another license's key is as secret.
        ("edit reseller --name x-fakekey2", "--name contains a store"),
        ("edit reseller --email fakekey1", "invalid license email"),
        ("edit reseller --email=", "invalid license email"),
        ("edit fakekey1", "no license has that name (stored: agency"),
        ("edit nobody --name agency", "no license has that name"),
        ("edit reseller --name agency", taken),
    ] {
        let mut input = new_key();
        let line = format!("{line} --new-key");
        let (code, message) = home.run(&line, &mut input, None).refusal();
        assert_eq!(code, "invalid_input", "{line}");
        assert!(message.contains(expected), "{line}: {message}");
        assert!(!message.contains("fakekey"), "{line}: {message}");
        assert!(!message.contains("--replace"), "{line}: {message}");
        assert!(input.asked.is_empty(), "{line}");
        assert_eq!(stored(&home), before, "{line}");
    }
}

#[test]
fn the_values_are_checked_before_the_file_and_the_file_before_the_question() {
    let home = Home::new();
    std::fs::create_dir(home.file()).expect("a directory in its place");
    for (line, expected) in [
        ("edit reseller --name Shop", "invalid license name"),
        ("edit reseller --email no", "invalid license email"),
        ("edit reseller --new-key", "is not a regular file"),
        ("show reseller", "is not a regular file"),
    ] {
        let mut input = new_key();
        let (_, message) = home.run(line, &mut input, None).refusal();
        assert!(message.contains(expected), "{line}: {message}");
        assert!(input.asked.is_empty(), "{line}");
    }
}

#[test]
fn nothing_stored_creates_nothing() {
    let home = Home::new();
    for line in ["edit reseller --new-key", "show reseller"] {
        let (_, message) = home.run(line, &mut new_key(), None).refusal();
        assert!(message.contains("none is stored"), "{line}: {message}");
    }
    let left = fs::read_dir(home.dir.path()).expect("the folder").count();
    assert_eq!(left, 0);
}

#[test]
fn a_license_that_changed_during_the_question_is_left_alone() {
    let replaced = |email: &'static str, key: &'static str| {
        move |store: &LicenseStore| {
            let license = License::new("reseller", email, key).expect("valid");
            store.add(license, true).expect("replaced");
        }
    };
    let gone = |store: &LicenseStore| drop(store.remove("reseller").expect("removed"));
    let changes: [Change<'_>; 3] = [
        &replaced("other@example.test", KEY),
        &replaced(EMAIL, "fakekey3"),
        &gone,
    ];
    for change in changes {
        let (home, twin) = (two_stored(), two_stored());
        change(&LicenseStore::new(twin.file()));
        let line = "edit reseller --name shop --new-key";
        let failure = edited_while(&home, line, change).expect_err("refused");
        assert_eq!(failure.code(), "inventory_changed");
        assert_eq!(
            failure.to_string(),
            "license 'reseller' changed meanwhile; nothing was changed: run the command again"
        );
        assert_eq!(stored(&home), stored(&twin), "only the other's change");
    }
}

#[test]
fn a_name_taken_during_the_question_is_refused_like_one_taken_before() {
    let home = Home::with_one();
    let take = |store: &LicenseStore| {
        let shop = License::new("shop", EMAIL, "fakekey3").expect("valid");
        store.add(shop, false).expect("added");
    };
    let line = "edit reseller --name shop --new-key";
    let failure = edited_while(&home, line, &take).expect_err("refused");
    assert_eq!(failure.code(), "invalid_input");
    assert_eq!(
        failure.to_string(),
        "a license named 'shop' exists already: choose another name, or remove that one first"
    );
    assert_eq!(home.key(), KEY);
}

#[test]
fn what_happens_to_other_licenses_during_the_question_is_kept() {
    let home = two_stored();
    let remove = |store: &LicenseStore| drop(store.remove("agency").expect("removed"));
    let outcome = edited_while(&home, "edit reseller --new-key", &remove);
    assert!(matches!(outcome, Ok(Outcome::Edited { .. })));
    let left = ("reseller".into(), EMAIL.into(), "fakekey9".into());
    assert_eq!(stored(&home), [left]);
}

#[test]
fn a_license_may_be_called_default() {
    let home = Home::with_one();
    let none = &mut Script::default();
    let told = home.text("edit reseller --name default", none, None);
    assert_eq!(told, "Updated license 'default' (was 'reseller'): name.\n");
    let shown = home.text("show default", none, None);
    assert!(shown.starts_with("License 'default'\n"), "{shown}");
    let told = home.text("edit default --email new@example.test", none, None);
    assert_eq!(told, "Updated license 'default': email.\n");
}

#[test]
fn each_document_says_what_changed_and_has_no_key() {
    let home = two_stored();
    let document = |line| home.document(line, &mut new_key(), None).0;
    assert_eq!(
        document("edit reseller --new-key --name shop"),
        json!({
            "schema": 1,
            "license": {"name": "shop", "email": EMAIL},
            "changed": ["name", "key"],
            "default": false,
        })
    );
    assert_eq!(
        document("edit shop --email qa@example.test"),
        json!({
            "schema": 1,
            "license": {"name": "shop", "email": EMAIL},
            "changed": [],
            "default": false,
        })
    );
    // No hint: `--replace`, the remedy of `add`, does not exist here.
    let refused = document("edit shop --name agency");
    assert_eq!(refused["error"]["code"], "invalid_input");
    assert_eq!(refused.get("notices"), None, "{refused}");
}

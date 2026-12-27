//! Tests of [`License`], and the hostile values other modules' tests use.

use super::*;
use crate::Error;

/// Values that would be harmful in PHP, a shell or a terminal. Each holds
/// at least one character no part of a license may have.
pub(crate) const HOSTILE: &[&str] = &[
    "a');system('id');//",
    "\\",
    "\\'",
    "'",
    "\"",
    "$x",
    "${x}",
    "<?php",
    "?>",
    "\n",
    "\r",
    "\0",
    "\u{1b}[2J",
    "\u{200f}",
    "\u{ff41}\u{ff42}",
];

const NAME: &str = "reseller";
const EMAIL: &str = "qa@example.test";
const KEY: &str = "fakekey1";

/// Whether `name` is accepted beside valid values; a refusal is the name's.
fn accepts_name(name: &str) -> bool {
    match License::new(name, EMAIL, KEY) {
        Ok(_) => true,
        Err(LicenseError::InvalidName) => false,
        Err(other) => panic!("{name:?}: {other}"),
    }
}

/// Whether `email` is accepted beside valid values; a refusal is the email's.
fn accepts_email(email: &str) -> bool {
    match License::new(NAME, email, KEY) {
        Ok(_) => true,
        Err(LicenseError::InvalidEmail) => false,
        Err(other) => panic!("{email:?}: {other}"),
    }
}

/// Whether `key` is accepted beside valid values; a refusal is the key's.
fn accepts_key(key: &str) -> bool {
    match License::new(NAME, EMAIL, key) {
        Ok(_) => true,
        Err(LicenseError::InvalidKey) => false,
        Err(other) => panic!("{key:?}: {other}"),
    }
}

/// A valid address of exactly `len` characters.
fn email_of(len: usize) -> String {
    let domain = "example.test";
    let filler = "d".repeat(len - "qa@.".len() - domain.len());
    format!("qa@{filler}.{domain}")
}

#[test]
fn values_are_kept_as_typed_but_for_the_white_space_around_them() {
    let license = License::new(" reseller\t", "\u{a0}Qa.X@Example.test ", " FakeKey1\r\n").unwrap();
    assert_eq!(license.name(), "reseller");
    assert_eq!(license.email(), "Qa.X@Example.test");
    assert_eq!(license.expose_key(), "FakeKey1");
}

#[test]
fn the_placeholder_is_a_valid_license() {
    let placeholder = License::placeholder();
    let License { name, email, key } = &placeholder;
    assert_eq!(License::new(name, email, key).unwrap(), placeholder);
}

#[test]
fn names_follow_their_rule_at_its_limits() {
    for name in ["a", "0", "a.b_c-d", "a-", "reseller", &"a".repeat(64)] {
        assert!(accepts_name(name), "{name:?}");
    }
    for name in [
        "",
        " ",
        ".a",
        "_a",
        "-a",
        "A",
        "aB",
        "a b",
        "a/b",
        "é",
        &"a".repeat(65),
    ] {
        assert!(!accepts_name(name), "{name:?}");
    }
}

#[test]
fn keys_follow_their_rule_at_its_limits() {
    for key in ["fakekey1", "FAKEKEY1", "fake_ke1", "-fake_1-", "00000000"] {
        assert!(accepts_key(key), "{key:?}");
    }
    for key in [
        "",
        "fakekey",
        "fakekey12",
        "fake.ey1",
        "fake ey1",
        "fake\u{e9}ey",
        "fake\u{e9}ey1",
    ] {
        assert!(!accepts_key(key), "{key:?}");
    }
}

#[test]
fn emails_follow_their_rule_at_its_limits() {
    for email in [
        "a@b.c",
        "a..b@x.yz",
        "A.b_c%d+e-f@sub.ex-ample.test",
        &format!("{}@example.test", "a".repeat(64)),
        &email_of(254),
    ] {
        assert!(accepts_email(email), "{email:?}");
    }
    for email in [
        "",
        "@",
        "qa",
        "qa@",
        "@example.test",
        "qa@example",
        "qa@@example.test",
        "qa@example.test@example.test",
        "qa@.example.test",
        "qa@example..test",
        "qa@example.test.",
        "qa@-example.test",
        "qa@example-.test",
        "qa@example.-test",
        "qa@exa_mple.test",
        "q a@example.test",
        "o'brien@example.test",
        "q\u{e9}@example.test",
        "qa@ex\u{e9}mple.test",
        "QA <qa@example.test>",
        &format!("{}@example.test", "a".repeat(65)),
        &email_of(255),
    ] {
        assert!(!accepts_email(email), "{email:?}");
    }
}

#[test]
fn hostile_values_are_refused_in_every_field() {
    for hostile in HOSTILE {
        assert!(!accepts_name(hostile), "{hostile:?}");
        assert!(!accepts_name(&format!("a{hostile}b")), "{hostile:?}");
        assert!(!accepts_email(hostile), "{hostile:?}");
        assert!(
            !accepts_email(&format!("a{hostile}b@example.test")),
            "{hostile:?}"
        );
        assert!(
            !accepts_email(&format!("qa@exam{hostile}ple.test")),
            "{hostile:?}"
        );
        assert!(!accepts_key(hostile), "{hostile:?}");
        // At the right length too, in characters and in bytes, so that it
        // is the characters that refuse it.
        for length in [hostile.chars().count(), hostile.len()] {
            if let Some(missing) = 7usize.checked_sub(length) {
                let key = format!("a{hostile}{}", "b".repeat(missing));
                assert!(!accepts_key(&key), "{key:?}");
            }
        }
    }
}

#[test]
fn debug_shows_no_key_and_no_email() {
    let license = License::new(NAME, EMAIL, KEY).unwrap();
    assert_eq!(
        format!("{license:?}"),
        r#"License { name: "reseller", email: "***", key: "***" }"#
    );
    let pretty = format!("{license:#?}");
    assert!(!pretty.contains(KEY) && !pretty.contains(EMAIL), "{pretty}");

    let file = LicenseFile {
        name: "licence-data.php",
        content: format!("define( 'WP_ROCKET_KEY', '{KEY}' );"),
    };
    assert_eq!(
        format!("{file:?}"),
        r#"LicenseFile { name: "licence-data.php", content: "***" }"#
    );
    assert!(!format!("{file:#?}").contains(KEY));
}

/// A key typed as the name or the email, and a key too long: neither the
/// message nor `Debug` repeats it, also not once it is an apvm error.
#[test]
fn errors_have_their_text_and_never_repeat_a_value() {
    let refused = |name: &str, email: &str, key: &str| {
        Error::from(License::new(name, email, key).expect_err("refused"))
    };
    for (error, text) in [
        (
            refused("FAKEkey1", EMAIL, KEY),
            "invalid license name: use 1 to 64 lowercase letters, digits, '.', '_' or '-', \
             starting with a letter or digit",
        ),
        (
            refused(NAME, "FAKEkey1", KEY),
            "invalid license email: use a plain address such as name@example.com",
        ),
        (
            refused(NAME, EMAIL, "FAKEkey1x"),
            "invalid license key: a WP Rocket key has exactly 8 characters \
             (letters, digits, '_' or '-')",
        ),
    ] {
        assert_eq!(error.to_string(), text);
        let debug = format!("{error:?}").to_lowercase();
        assert!(!debug.contains(KEY), "{debug}");
    }
}

/// A key typed as the name too would be shown wherever the name is (file
/// name, lists, `--json`, logs). The refusal repeats neither.
#[test]
fn a_name_holding_the_key_is_refused_whatever_the_case() {
    for (name, key) in [
        ("fakekey1", "fakekey1"),
        ("fakekey1", "FakeKEY1"),
        ("my-fakekey1.old", "FAKEKEY1"),
        (" fakekey1 ", " fakekey1\n"),
    ] {
        let error = License::new(name, EMAIL, key).unwrap_err();
        assert!(matches!(error, LicenseError::NameHoldsKey), "{error:?}");
        assert_eq!(
            error.to_string(),
            "invalid license name: it must not contain the license key"
        );
        assert!(!format!("{error:?}").to_lowercase().contains(KEY));
    }
    // Only the whole key counts, and only a valid one is compared.
    assert!(License::new("fakekey", EMAIL, KEY).is_ok());
    assert!(matches!(
        License::new("fakekey", EMAIL, "fakekey"),
        Err(LicenseError::InvalidKey)
    ));
}

/// A key typed as the email is no address, so it is refused before anything
/// shows it; an address chosen to contain the key is the user's own doing.
#[test]
fn a_key_alone_is_never_an_email() {
    assert!(!accepts_email(KEY));
    assert!(accepts_email(&format!("{KEY}@example.test")));
}

/// What a front end asks before it asks for the key: the rules of `new`,
/// white space around the value removed as there.
#[test]
fn name_and_email_can_be_checked_before_the_key_is_known() {
    for name in [" reseller\n", "0", "", "A", "a b", &"a".repeat(65)] {
        assert_eq!(License::check_name(name).is_ok(), accepts_name(name));
    }
    for email in ["\tqa@example.test ", "", "qa", "o'brien@example.test"] {
        assert_eq!(License::check_email(email).is_ok(), accepts_email(email));
    }
    assert!(License::check_name(" reseller\n").is_ok());
    assert!(License::check_email("\tqa@example.test ").is_ok());
    assert!(matches!(
        License::check_name("FAKEkey1"),
        Err(LicenseError::InvalidName)
    ));
    assert!(matches!(
        License::check_email("fakekey1"),
        Err(LicenseError::InvalidEmail)
    ));
}

/// The argument [`refuse_typed_keys`] refuses among `typed`, whose keys are
/// [`KEY`] and one of a word's letters. The error never holds a key.
fn refused_argument(typed: &[(&str, &OsStr)]) -> Option<String> {
    let license = |name, key| License::new(name, EMAIL, key).expect("valid");
    let licenses = [license("a", "Features"), license(NAME, KEY)];
    let error = refuse_typed_keys(&licenses, typed).err()?;
    let told = format!("{error} {error:?}").to_lowercase();
    assert!(!told.contains(KEY) && !told.contains("features"), "{told}");
    match error {
        LicenseError::KeyTyped { argument } => Some(argument),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_stored_key_is_found_wherever_it_is_typed() {
    for value in [
        "fakekey1",
        "FakeKEY1",
        "pr:fakekey1",
        " fakekey1 ",
        "dir/fakekey1/x",
        "3.23.5-fakekey1",
        "xfakekey1x",
        "ffakekey1",
        // The other license's, also where a word was meant.
        "branch:features/new",
    ] {
        let typed = [("--repo", OsStr::new("x")), ("--ver", OsStr::new(value))];
        assert_eq!(
            refused_argument(&typed).as_deref(),
            Some("--ver"),
            "{value}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let typed = [("[OUTPUT]", OsStr::from_bytes(b"\xfffakekey1"))];
        assert_eq!(refused_argument(&typed).as_deref(), Some("[OUTPUT]"));
    }
}

#[test]
fn a_value_without_a_whole_stored_key_is_fine() {
    for value in [
        "",
        ".",
        "fakekey",
        "akekey1",
        "fake-key1",
        "feature/x",
        "develop",
    ] {
        assert_eq!(
            refused_argument(&[("x", OsStr::new(value))]),
            None,
            "{value}"
        );
    }
    assert_eq!(refused_argument(&[]), None);
    assert!(refuse_typed_keys(&[], &[("x", KEY)]).is_ok());
}

#[test]
fn a_key_typed_in_the_wrong_place_is_refused_with_what_to_do() {
    let argument = "--ver".to_string();
    let error = Error::from(LicenseError::KeyTyped { argument });
    assert_eq!(
        error.to_string(),
        "--ver contains a stored license key, which is not repeated here: a license is given \
         by its name, and its key only to 'apvm license add' or 'apvm license edit'. If the value \
         is meant as it is, pass it another way (a commit instead of a branch, a group instead of a site) or rename it"
    );
}

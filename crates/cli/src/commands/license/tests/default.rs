//! Tests of `apvm license default`, and of what the other commands tell about
//! the default license.

use std::fs;
use std::path::PathBuf;

use clap::CommandFactory;

use super::edit::Meanwhile;
use super::*;
use crate::status::warn_line;

/// Kind of the warning about the default.
const KIND: &str = "default_license_unusable";

/// What a change says that dropped a default which named no license.
const DROPPED: &str = "the default license was not stored any more, so there is none now";

/// `reseller` ([`EMAIL`], [`KEY`]) and `agency` (`fakekey2`) stored, `reseller`
/// the default.
fn with_default() -> Home {
    let home = Home::with_one();
    let agency = License::new("agency", EMAIL, "fakekey2").expect("valid");
    store(&home).add(agency, false).expect("stored");
    assert!(store(&home).set_default("reseller").expect("set"));
    home
}

/// [`with_default`], but the default names a license that is not stored, as
/// after apvm 3.8.0 removed it.
fn with_leftover() -> Home {
    let home = with_default();
    fs::write(default_file(&home), r#"{"version": 1, "name": "gone"}"#).expect("written");
    home
}

/// [`with_default`], but the default's file is not valid.
fn with_broken() -> Home {
    let home = with_default();
    fs::write(default_file(&home), "fakekey1").expect("written");
    home
}

/// The licenses of `home`.
fn store(home: &Home) -> LicenseStore {
    LicenseStore::new(home.file())
}

/// The default's file.
fn default_file(home: &Home) -> PathBuf {
    home.dir.path().join("licenses.json.default")
}

/// The default license's name.
fn default_of(home: &Home) -> Option<String> {
    let license = store(home).default_license().expect("usable");
    license.map(|license| license.name().to_string())
}

/// The document of `line`, confirmed and its key typed, and its warnings
/// about the default, each also on stderr.
#[track_caller]
fn told(home: &Home, line: &str) -> (Value, Vec<String>) {
    let mut input = Script {
        key: Some("fakekey9"),
        ..terminal()
    };
    let (mut document, err) = home.document(line, &mut input, Some(true));
    assert_eq!(document.get("error"), None, "{line}: {document}");
    let notices = document["notices"].take();
    let warnings: Vec<String> = notices
        .as_array()
        .into_iter()
        .flatten()
        .filter(|notice| notice["kind"] == KIND)
        .map(|notice| notice["message"].as_str().expect("text").to_string())
        .collect();
    let lines: String = warnings.iter().map(|it| warn_line(it) + "\n").collect();
    assert_eq!(err, lines, "{line}");
    (document, warnings)
}

/// The text of `line`, confirmed.
#[track_caller]
fn text_of(home: &Home, line: &str) -> String {
    home.text(line, &mut terminal(), Some(true))
}

#[test]
fn the_default_is_set_shown_and_cleared() {
    let home = Home::with_one();
    let reseller = json!({"name": "reseller", "email": EMAIL});
    let none = "No default license. Set one: apvm license default <NAME>";
    assert_eq!(text_of(&home, "default"), format!("{none}\n"));
    assert_eq!(
        home.document("default", &mut terminal(), None).0,
        json!({
            "schema": 1,
            "default": null,
            "notices": [{"kind": "hint", "message": none}],
        })
    );
    assert_eq!(
        text_of(&home, "default reseller"),
        format!("'reseller' (qa@example.test) is now the default license.\n\n{WHERE_IT_COUNTS}\n")
    );
    assert_eq!(
        text_of(&home, "default reseller"),
        "'reseller' (qa@example.test) is the default license already.\n"
    );
    assert_eq!(
        text_of(&home, "default"),
        "Default license: 'reseller' (qa@example.test)\n"
    );
    let document = |line| home.document(line, &mut terminal(), None).0;
    assert_eq!(
        document("default"),
        json!({"schema": 1, "default": reseller})
    );
    assert_eq!(
        document("default reseller"),
        json!({"schema": 1, "default": reseller, "changed": false})
    );
    assert_eq!(
        document("default --unset"),
        json!({"schema": 1, "default": null, "changed": true})
    );
    assert_eq!(
        document("default --unset"),
        json!({"schema": 1, "default": null, "changed": false})
    );
    assert_eq!(
        document("default reseller"),
        json!({
            "schema": 1,
            "default": reseller,
            "changed": true,
            "notices": [{"kind": "hint", "message": WHERE_IT_COUNTS}],
        })
    );
    assert_eq!(
        text_of(&home, "default --unset"),
        "There is no default license now.\n"
    );
    assert_eq!(
        text_of(&home, "default --unset"),
        "There was no default license.\n"
    );
}

#[test]
fn an_unknown_default_is_refused_unrepeated_and_the_old_one_stays() {
    let home = with_default();
    for name in ["nobody", KEY, "FAKEKEY2"] {
        let line = format!("default {name}");
        let (code, message) = home.run(&line, &mut terminal(), None).refusal();
        assert_eq!(code, "invalid_input");
        assert_eq!(
            message,
            "no license has that name (stored: agency, reseller)"
        );
    }
    assert_eq!(default_of(&home).as_deref(), Some("reseller"));
}

#[test]
fn a_default_that_can_not_be_used_is_an_error_only_for_default_itself() {
    for (home, expected) in [
        (with_broken(), "is not valid (line 1, column 3)"),
        (with_leftover(), "is not stored any more (stored: agency"),
    ] {
        let (code, message) = home.run("default", &mut terminal(), None).refusal();
        assert_eq!(code, "invalid_input");
        assert!(message.contains(expected), "{message}");
        // Both ways out that the message names.
        for way in ["default <NAME>'", "default --unset'"] {
            assert!(message.contains(way), "{message}");
        }
        let set = text_of(&home, "default reseller");
        assert!(set.contains("is now the default"), "{set}");
        assert_eq!(default_of(&home).as_deref(), Some("reseller"));
    }
}

#[test]
fn unset_works_whatever_the_files_say() {
    for home in [with_broken(), with_leftover(), with_default()] {
        fs::write(home.file(), "broken").expect("written");
        let told = text_of(&home, "default --unset");
        assert_eq!(told, "There is no default license now.\n");
        assert!(!default_file(&home).exists());
    }
}

#[test]
fn list_and_show_tell_the_default() {
    let home = with_default();
    let listed = text_of(&home, "list");
    let file = home.file().display().to_string();
    assert!(
        listed.ends_with(&format!(
            "  reseller  qa@example.test\n\nDefault: reseller\nFile: {file}\n"
        )),
        "{listed}"
    );
    let (list, warnings) = told(&home, "list");
    assert_eq!(list["default"], "reseller");
    assert_eq!(warnings, [""; 0]);
    for (name, text, is_default) in [("reseller", "yes", true), ("agency", "no", false)] {
        let line = format!("show {name}");
        let shown = text_of(&home, &line);
        assert!(shown.contains(&format!("\n  default  {text}\n")), "{shown}");
        assert_eq!(told(&home, &line).0["default"], is_default);
    }
}

#[test]
fn the_default_follows_a_rename_and_that_is_told() {
    let home = with_default();
    assert_eq!(
        text_of(&home, "edit reseller --name shop"),
        "Updated license 'shop' (was 'reseller'): name.\nIt stays the default license.\n"
    );
    assert_eq!(default_of(&home).as_deref(), Some("shop"));
    // Only after a rename one could wonder.
    assert_eq!(
        text_of(&home, "edit shop --email new@example.test"),
        "Updated license 'shop': email.\n"
    );
    assert_eq!(told(&home, "edit shop --name reseller").0["default"], true);
    assert_eq!(
        told(&home, "edit reseller --name reseller").0["default"],
        true
    );
    assert_eq!(
        text_of(&home, "edit agency --name other"),
        "Updated license 'other' (was 'agency'): name.\n"
    );
    assert_eq!(told(&home, "edit other --name agency").0["default"], false);
    assert_eq!(default_of(&home).as_deref(), Some("reseller"));
}

#[test]
fn add_replace_keeps_the_default_and_add_never_sets_one() {
    let home = with_default();
    let (_, warnings) = told(&home, "add reseller --replace");
    assert_eq!(warnings, [""; 0]);
    assert_eq!(home.key(), "fakekey9");
    assert_eq!(default_of(&home).as_deref(), Some("reseller"));
    let home = Home::new();
    told(&home, "add reseller");
    assert_eq!(default_of(&home), None);
}

#[test]
fn removing_the_default_says_so_in_the_question_and_after_it() {
    let removed = "Removed license 'reseller'. It was the default license; there is none now.\n";
    let home = with_default();
    let run = home.run("remove reseller", &mut terminal(), Some(false));
    let question = "Remove license 'reseller' (qa@example.test), the default license? [y/N]";
    assert_eq!(run.questions, [question]);
    assert_eq!(default_of(&home).as_deref(), Some("reseller"));
    assert_eq!(text_of(&home, "remove reseller"), removed);
    assert!(!default_file(&home).exists());

    let home = with_default();
    assert_eq!(text_of(&home, "remove reseller -y"), removed);
    let home = with_default();
    assert_eq!(told(&home, "remove reseller").0["was_default"], true);

    // Another one: the default stays, and is not mentioned.
    let home = with_default();
    let run = home.run("remove agency", &mut terminal(), Some(true));
    let question = "Remove license 'agency' (qa@example.test)? [y/N]";
    assert_eq!(run.questions, [question]);
    let outcome = run.outcome.expect("removed");
    assert_eq!(text(&outcome, &home.file()), "Removed license 'agency'.\n");
    assert_eq!(default_of(&home).as_deref(), Some("reseller"));
}

#[test]
fn a_license_made_the_default_during_the_question_is_told_as_such() {
    let home = Home::with_one();
    let (outcome, _) = removed_while(&home, |store| {
        assert!(store.set_default("reseller").expect("set"));
    });
    let was_default = Some(true);
    assert!(matches!(outcome, Ok(Outcome::Removed { was_default: it, .. }) if it == was_default));
}

/// What `line` did and what it told on stderr, when another apvm does `change`
/// while the key is asked for.
fn told_while(home: &Home, line: &str, change: Change<'_>) -> (Outcome, String) {
    let store = store(home);
    let mut input = Meanwhile { store, change };
    let mut recorder = Recorder::new();
    let outcome = recorder.run(None, |console| {
        parsed(line).run(&home.file(), &mut input, console)
    });
    (outcome.expect(line), recorder.err)
}

/// The commands that ask for a key.
const ASKING: [&str; 2] = [
    "edit reseller --new-key",
    "add reseller --replace --email qa@example.test",
];

#[test]
fn edit_tells_the_default_as_it_is_after_the_question() {
    let set = |store: &LicenseStore| assert!(store.set_default("reseller").expect("set"));
    let clear = |store: &LicenseStore| assert!(store.clear_default().expect("cleared"));
    let changes: [(Home, Change<'_>, bool); 2] = [
        (Home::with_one(), &set, true),
        (with_default(), &clear, false),
    ];
    for (home, change, expected) in changes {
        let (outcome, err) = told_while(&home, ASKING[0], change);
        let Outcome::Edited { is_default, .. } = outcome else {
            panic!("not edited: {outcome:?}");
        };
        assert_eq!(is_default, Some(expected));
        assert_eq!(err, "");
    }
}

#[test]
fn a_default_spoiled_or_repaired_during_the_question_is_told_as_it_is_after_it() {
    let spoil = |store: &LicenseStore| {
        let file = store.path().with_file_name("licenses.json.default");
        fs::write(file, "broken").expect("written");
    };
    let repair = |store: &LicenseStore| assert!(store.set_default("reseller").expect("set"));
    for line in ASKING {
        let home = with_default();
        let (_, err) = told_while(&home, line, &spoil);
        let start = "the default license cannot be used: ";
        assert!(err.contains(start), "{line}: {err}");
        for home in [with_broken(), with_leftover()] {
            let (_, err) = told_while(&home, line, &repair);
            assert_eq!(err, "", "{line}");
            assert_eq!(default_of(&home).as_deref(), Some("reseller"));
        }
    }
}

/// Commands that look at or change the licenses of [`with_default`], with the
/// field of their document that tells the default, and whether they write.
const COMMANDS: [(&str, Option<&str>, bool); 7] = [
    ("list", Some("default"), false),
    ("show reseller", Some("default"), false),
    ("add other", None, true),
    ("add reseller --replace", None, true),
    ("edit reseller --new-key", Some("default"), true),
    ("edit reseller --name reseller", Some("default"), false),
    ("remove reseller", Some("was_default"), true),
];

#[test]
fn a_default_file_that_can_not_be_used_is_told_and_left_alone() {
    type Spoil = fn(&Home);
    let mut spoiled: Vec<(Spoil, &str)> = vec![(
        |home| fs::write(default_file(home), "fakekey1").expect("written"),
        "is not valid (line 1, column 3)",
    )];
    #[cfg(unix)]
    spoiled.push((
        |home| {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::Permissions::from_mode(0o644);
            fs::set_permissions(default_file(home), mode).expect("chmod");
        },
        "can be read by other users (mode 0644)",
    ));
    for (spoil, reason) in spoiled {
        for (line, field, writes) in COMMANDS {
            let home = with_default();
            spoil(&home);
            let licenses = fs::read(home.file()).expect("the licenses");
            let default = fs::read(default_file(&home)).expect("the default");
            let (document, warnings) = told(&home, line);
            assert_eq!(warnings.len(), 1, "{line}: {warnings:?}");
            let start = "the default license cannot be used: license file '";
            assert!(warnings[0].starts_with(start), "{line}: {warnings:?}");
            assert!(warnings[0].contains(reason), "{line}: {warnings:?}");
            match field {
                Some(field) => assert_eq!(document.get(field), Some(&Value::Null), "{line}"),
                None => assert_eq!(document.get("default"), None, "{line}"),
            }
            assert_eq!(fs::read(default_file(&home)).expect("left"), default);
            let changed = fs::read(home.file()).expect("the licenses") != licenses;
            assert_eq!(changed, writes, "{line}");
        }
        let home = with_default();
        spoil(&home);
        let shown = text_of(&home, "show reseller");
        assert!(shown.contains("\n  default  unknown\n"), "{shown}");
        assert!(!text_of(&home, "list").contains("Default:"));
        let run = home.run("remove reseller", &mut terminal(), Some(true));
        let question = "Remove license 'reseller' (qa@example.test)? [y/N]";
        assert_eq!(run.questions, [question]);
        let outcome = run.outcome.expect("removed");
        let removed = "Removed license 'reseller'.\n";
        assert_eq!(text(&outcome, &home.file()), removed);
    }
}

#[test]
fn a_default_that_names_no_license_is_dropped_by_a_change_and_told() {
    let unusable = "the default license cannot be used: the default license is not stored any \
                    more (stored: agency, reseller): set one with 'apvm license default <NAME>', \
                    or clear it with 'apvm license default --unset'";
    // The name that is left over must not make `gone` the default.
    let commands = COMMANDS.into_iter().chain([("add gone", None, true)]);
    for (line, field, writes) in commands {
        let home = with_leftover();
        let (document, warnings) = told(&home, line);
        let expected = if writes { DROPPED } else { unusable };
        assert_eq!(warnings, [expected], "{line}");
        assert_eq!(default_file(&home).exists(), !writes, "{line}");
        if let Some(field) = field {
            let none = if line == "list" {
                Value::Null
            } else {
                json!(false)
            };
            assert_eq!(document.get(field), Some(&none), "{line}");
        }
        if writes {
            assert_eq!(default_of(&home), None, "{line}");
        }
    }
    let shown = text_of(&with_leftover(), "show reseller");
    assert!(shown.contains("\n  default  no\n"), "{shown}");
}

#[test]
fn a_change_that_fails_does_not_say_that_the_default_was_dropped() {
    let home = with_leftover();
    for line in ["add reseller", "edit reseller --name agency"] {
        let (document, err) = home.document(line, &mut terminal(), None);
        assert_eq!(document["error"]["code"], "invalid_input", "{line}");
        assert!(!err.contains("default license"), "{line}: {err}");
    }
    let (_, err) = home.document("remove reseller", &mut terminal(), Some(false));
    assert_eq!(err, "Aborted. Nothing changed.\n");
    assert!(default_file(&home).exists());
}

#[test]
fn a_default_seen_in_the_middle_of_another_rename_is_not_told_as_dropped() {
    let known = Known::read(&store(&with_leftover()));
    assert!(matches!(known, Known::NotStored(_)));
    let told = |home: &Home| {
        let mut recorder = Recorder::new();
        recorder.run(None, |console| {
            known.tell_after_change(&store(home), console);
        });
        recorder.err
    };
    assert_eq!(told(&with_default()), "", "the other apvm is done");
    assert_eq!(told(&Home::with_one()), warn_line(DROPPED) + "\n");
}

#[test]
fn a_license_called_default_is_one_like_any_other() {
    let home = Home::with_one();
    text_of(&home, "edit reseller --name default");
    assert!(text_of(&home, "default default").starts_with("'default' (qa@example.test) is now"));
    assert_eq!(
        text_of(&home, "default"),
        "Default license: 'default' (qa@example.test)\n"
    );
    assert!(text_of(&home, "show default").contains("\n  default  yes\n"));
    assert_eq!(
        text_of(&home, "remove default"),
        "Removed license 'default'. It was the default license; there is none now.\n"
    );
}

#[test]
fn the_help_says_where_the_default_counts_in_the_same_words() {
    /// Only this command.
    #[derive(Parser)]
    struct Alone {
        #[command(flatten)]
        args: LicenseArgs,
    }
    let mut command = Alone::command();
    let default = command.find_subcommand_mut("default").expect("it");
    let help = default.render_long_help().to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    // Told once the default is set, which the help can't say.
    let told = WHERE_IT_COUNTS.replace("now puts it", "puts it");
    assert_ne!(told, WHERE_IT_COUNTS);
    assert!(help.contains(&told), "{help}");
}

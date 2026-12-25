//! Tests of the ownership report's lines and `--json` object.

use apvm_sites::ops::ownership::{Expected, Listing, OwnershipReport, Repair, Rung};
use apvm_sites::remote::OwnerIds;

use super::*;

/// A listing of `count` entries `e0…`.
///
/// # Arguments
///
/// * `count` - How many
pub(crate) fn listing(count: u64) -> Listing {
    let mut listing = Listing::default();
    listing.count = count;
    listing.entries = (0..count).map(|n| format!("e{n}")).collect();
    listing
}

/// A full check of `/p/akismet` (33:33, plugins dir `2775`) that found
/// `owner` foreign entries, nothing else; with the gated command when it
/// found any.
///
/// # Arguments
///
/// * `owner` - Entries of another owner
pub(crate) fn report(owner: u64) -> OwnershipReport {
    let expected = Expected::new(OwnerIds { uid: 33, gid: 33 }, 0o2775);
    let mut report = OwnershipReport::new("/p/akismet", expected);
    report.findings.owner = listing(owner);
    report.findings.dirs = Some(listing(0));
    report.findings.files = Some(listing(0));
    report.findings.open = Some(listing(0));
    if owner > 0 {
        report.commands = vec![
            "l=$(find '/p/akismet' ! -type d -links +1 -print) && test -z \"$l\" && chown -R -P \
             -h -- +33:+33 '/p/akismet'"
                .into(),
        ];
    }
    report
}

/// The lines as `label: text`.
///
/// # Arguments
///
/// * `report` - The report
fn texts(report: &OwnershipReport) -> Vec<String> {
    lines(report)
        .into_iter()
        .map(|(label, text)| format!("{label}: {text}"))
        .collect()
}

#[test]
fn a_clean_check_has_no_lines() {
    assert_eq!(texts(&report(0)), Vec::<String>::new());
}

#[test]
fn a_foreign_owner_shows_the_entries_the_gated_command_and_the_precaution() {
    let report = report(2);
    assert_eq!(
        texts(&report),
        [
            "found: 2 entries not owned by uid 33: e0, e1",
            "not repaired: check only (no --fix, or the site's ownership policy is check)",
            "run as root: l=$(find '/p/akismet' ! -type d -links +1 -print) && test -z \"$l\" && \
             chown -R -P -h -- +33:+33 '/p/akismet'",
            "precaution: apvm never runs this as root; review it, then run it as root only while \
             no process of another account can write there: stop PHP-FPM or the web server, \
             cron/WP-Cron, and FTP/SFTP sessions of the site's users",
        ]
    );
}

#[test]
fn repairs_show_first_and_allowed_repairs_say_nothing_about_check_only() {
    let mut report = report(0);
    report.repair_allowed = true;
    report.findings.group = listing(1);
    report.repairs = vec![
        Repair::new(
            Rung::Group,
            "chgrp -R -h -- +33 '/p/akismet'",
            Some(0),
            None,
        ),
        Repair::new(
            Rung::Modes,
            "find '/p/akismet' -type d -exec chmod g+rwxs {} +",
            Some(1),
            Some("exit 1: denied\u{1b}".into()),
        ),
    ];
    report.commands = vec!["chgrp -R -h -- +33 '/p/akismet'".into(), "find x".into()];
    let texts = texts(&report);
    assert_eq!(
        texts[..3],
        [
            "repaired: chgrp -R -h -- +33 '/p/akismet'",
            r"repair failed: find '/p/akismet' -type d -exec chmod g+rwxs {} +: exit 1: denied\u{1b}",
            "found: 1 entries not in gid 33: e0",
        ]
    );
    assert!(
        !texts.iter().any(|t| t.starts_with("not repaired")),
        "{texts:?}"
    );
    assert!(
        texts[5]
            .starts_with("precaution: apvm never runs these as root; review them, then run them"),
        "{texts:?}"
    );
}

#[test]
fn the_precaution_agrees_with_how_many_commands_there_are() {
    assert!(precaution(1).starts_with("apvm never runs this as root; review it, then run it "));
    for many in [2, 3] {
        assert!(
            precaution(many)
                .starts_with("apvm never runs these as root; review them, then run them "),
            "{many}"
        );
    }
}

#[test]
fn open_entries_are_a_warn_line_under_a_mismatch_and_escaped() {
    let mut found = report(1);
    let mut open = listing(2);
    open.entries[1] = "/p/akismet/x\u{1b}.php".into();
    found.findings.open = Some(open);
    let warn = "warn: 2 entries are writable by others (o+w): e0, /p/akismet/x\\u{1b}.php";
    let shown = texts(&found);
    assert_eq!(shown[2], warn, "{shown:?}");
    assert_eq!(
        open_to_others(&found).as_deref(),
        warn.strip_prefix("warn: ")
    );
    // A clean check: the item's open_to_others warning says it instead.
    let mut clean = report(0);
    clean.findings.open = Some(listing(1));
    assert_eq!(texts(&clean), Vec::<String>::new());
    assert!(open_to_others(&clean).is_some());
    // None found, or not checked (an owner/group check): nothing.
    assert_eq!(open_to_others(&report(0)), None);
    clean.findings.open = None;
    assert_eq!(open_to_others(&clean), None);
}

#[test]
fn busybox_gets_advice_and_mirror_root_its_note() {
    let mut report = report(0);
    report.findings.owner.error = Some("exit 65: no -uid".into());
    report.findings.owner.unsupported = true;
    report.repair_allowed = true;
    report.mirror_root = true;
    assert_eq!(
        texts(&report),
        [
            "found: entries not owned by uid 33 (the check failed: exit 65: no -uid)",
            "advice: this server's find has no -uid/-gid (busybox?): install GNU findutils and \
             coreutils so apvm can check ownership",
            format!("note: {MIRROR_ROOT_WARNING}").as_str(),
        ]
    );
}

#[test]
fn the_json_object_has_every_listing_repair_and_the_precaution() {
    let mut report = report(1);
    report.findings.group = listing(0);
    report.findings.owner.error = Some("exit 1: x".into());
    report.repairs = vec![Repair::new(Rung::Modes, "chmod", None, Some("lost".into()))];
    let value = serde_json::to_value(json(&report)).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "entry": "/p/akismet",
            "expected": {"uid": 33, "gid": 33, "dir_bits": "2070", "file_bits": "0060"},
            "findings": {
                "owner": {"count": 1, "entries": ["e0"], "error": "exit 1: x", "unsupported": false},
                "group": {"count": 0, "entries": [], "error": null, "unsupported": false},
                "dirs": {"count": 0, "entries": [], "error": null, "unsupported": false},
                "files": {"count": 0, "entries": [], "error": null, "unsupported": false},
                "open": {"count": 0, "entries": [], "error": null, "unsupported": false},
            },
            "repairs": [{"rung": "chmod", "command": "chmod", "exit_code": null, "error": "lost"}],
            "repair_allowed": false,
            "mirror_root": false,
            "commands": report.commands,
            "precaution": precaution(1),
        })
    );
    // An owner/group check: no bits listings; no commands, no precaution.
    let mut owner_only = super::tests::report(0);
    owner_only.findings.dirs = None;
    owner_only.findings.files = None;
    owner_only.findings.open = None;
    let value = serde_json::to_value(json(&owner_only)).unwrap();
    assert_eq!(value["findings"]["dirs"], serde_json::Value::Null);
    assert_eq!(value["findings"]["open"], serde_json::Value::Null);
    assert_eq!(value["precaution"], serde_json::Value::Null);
    assert_eq!(value["commands"], serde_json::json!([]));
}

#[test]
fn a_clean_check_says_what_matches() {
    assert_eq!(
        matched(&report(0)),
        "ownership matches (uid 33, gid 33, directories g+rwxs, files g+rw)"
    );
    let mut bare = report(0);
    bare.expected = Expected::new(OwnerIds { uid: 1, gid: 2 }, 0o700);
    assert_eq!(
        matched(&bare),
        "ownership matches (uid 1, gid 2, directories as they are, files as they are)"
    );
}

#[test]
fn advice_is_what_the_object_only_implies_and_the_message_does_not_say() {
    // A clean check, and commands with their precaution (fields): nothing.
    assert_eq!(advice(&report(0), None), []);
    assert_eq!(advice(&report(2), Some("2 entries")), []);
    let mut report = report(0);
    report.findings.owner.unsupported = true;
    report.mirror_root = true;
    let busybox = (HINT, format!("advice: {BUSYBOX}"));
    let mirror = ("mirror_root_deprecated", MIRROR_ROOT_WARNING.to_string());
    assert!(texts(&report).contains(&busybox.1), "as the text says");
    assert_eq!(advice(&report, Some("why")), [busybox, mirror.clone()]);
    let said = format!("cannot check; {BUSYBOX}");
    assert_eq!(advice(&report, Some(&said)), [mirror]);
}

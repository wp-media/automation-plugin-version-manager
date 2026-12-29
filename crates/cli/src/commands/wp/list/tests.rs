//! `apvm wp list`'s pure parts: arguments, the filter, the text and
//! `--json` reports and the exit decision. The command end to end (SSH,
//! retries, the run log) is in `tests/cli_remote.rs`.

use std::time::Duration;

use apvm_sites::ops::list::{ListWarning, ListedPlugin, ListedVariant};
use apvm_sites::ops::model::SiteVariant;
use apvm_sites::wp::probe::ProbeFailure;
use apvm_sites::{Code, EntityKind, PluginHint, ProjectHints, VariantHint};
use clap::{Parser, ValueEnum};

use super::*;
use crate::commands::inventory::Recorder;

/// `apvm wp list` alone, for parsing.
#[derive(Parser, Debug)]
struct Cli {
    /// The command's arguments.
    #[command(flatten)]
    args: ListArgs,
}

/// Parse `apvm wp list <args>`.
fn parse(args: &[&str]) -> Result<ListArgs, clap::Error> {
    let argv = std::iter::once("list").chain(args.iter().copied());
    Cli::try_parse_from(argv).map(|cli| cli.args)
}

/// Hints with a `backwpup` project (`backwpup`, `backwpup-pro`).
fn hints() -> PluginHints {
    let plugin = |slug: &str| PluginHint {
        slug: slug.into(),
        variants: vec![VariantHint {
            name: format!("{slug}-v"),
            marker: None,
        }],
    };
    PluginHints::new(vec![ProjectHints {
        name: "backwpup".into(),
        plugins: vec![plugin("backwpup"), plugin("backwpup-pro")],
        family: None,
    }])
    .unwrap()
}

/// A plugin row.
fn plugin(name: &str, status: PluginStatus, variant: Option<&str>) -> ListedPlugin {
    ListedPlugin {
        name: name.into(),
        status,
        version: Some("1.0".into()),
        file: format!("{name}/{name}.php"),
        title: Some(format!("{name} title")),
        variant: variant.map(|label| ListedVariant {
            detected: if label.ends_with('?') {
                SiteVariant::Unknown
            } else {
                SiteVariant::Known(label.into())
            },
            label: label.into(),
        }),
    }
}

/// A site's listing of `plugins`.
fn listing(plugins: Vec<ListedPlugin>) -> SiteListing {
    SiteListing {
        plugins,
        unnamed: 0,
        warnings: Vec::new(),
    }
}

/// A command timeout before the script started.
fn timeout() -> Error {
    Error::Timeout {
        after: Duration::from_secs(15),
        started: false,
    }
}

/// A site's result.
fn result<'a>(
    id: &'a str,
    attempts: u32,
    outcome: Result<&'a SiteListing, &'a Error>,
) -> SiteResult<'a> {
    SiteResult {
        id,
        attempts,
        outcome,
    }
}

#[test]
fn arguments_parse_slugs_or_a_project_a_status_and_jobs() {
    let args = parse(&[
        "-s",
        "shop",
        "akismet",
        "hello",
        "--status",
        "active-network",
    ])
    .unwrap();
    assert_eq!(args.slugs, ["akismet", "hello"]);
    assert_eq!(args.status, Some(StatusArg::ActiveNetwork));
    assert_eq!(args.jobs.get(), 4);
    assert!(!args.json);
    let args = parse(&["--all-sites", "--project", "backwpup", "-j", "8", "--json"]).unwrap();
    assert_eq!(args.project.as_deref(), Some("backwpup"));
    assert_eq!((args.jobs.get(), args.json), (8, true));
    for refused in [
        &["akismet"][..],
        &["-s", "a", "x", "--project", "p"],
        &["-s", "a", "--status", "broken"],
        &["-s", "a", "-j", "33"],
    ] {
        assert!(parse(refused).is_err(), "{refused:?}");
    }
}

#[test]
fn every_status_flag_is_the_librarys_status() {
    let pairs = [
        (StatusArg::Active, "active"),
        (StatusArg::ActiveNetwork, "active-network"),
        (StatusArg::Inactive, "inactive"),
        (StatusArg::MustUse, "must-use"),
        (StatusArg::Dropin, "dropin"),
    ];
    for (flag, text) in pairs {
        assert_eq!(flag.status().as_str(), text);
        assert_eq!(
            flag.to_possible_value().map(|v| v.get_name().to_string()),
            Some(text.to_string())
        );
    }
}

#[test]
fn the_filter_takes_slugs_a_project_and_a_status() {
    let args = parse(&["-s", "a", "akismet", "--status", "inactive"]).unwrap();
    let filter = args.filter(&hints()).unwrap();
    assert_eq!(filter.slugs().len(), 1);
    assert_eq!(filter.status(), Some(&PluginStatus::Inactive));
    let args = parse(&["-s", "a", "--project", "backwpup"]).unwrap();
    let slugs: Vec<String> = args
        .filter(&hints())
        .unwrap()
        .slugs()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(slugs, ["backwpup", "backwpup-pro"]);
    let failure = parse(&["-s", "a", "--project", "nope"])
        .unwrap()
        .filter(&hints())
        .unwrap_err();
    assert_eq!(failure.code(), "invalid_input");
    assert!(
        failure
            .to_string()
            .contains("--project: unknown apvm project 'nope' (known: backwpup)"),
        "{failure}"
    );
    let failure = parse(&["-s", "a", "Bad Slug"])
        .unwrap()
        .filter(&hints())
        .unwrap_err();
    assert!(
        failure.to_string().contains("<SLUG>: 'Bad Slug' "),
        "{failure}"
    );
}

#[test]
fn the_text_report_is_one_table_then_failures_then_the_summary() {
    let shop = listing(vec![
        plugin("akismet", PluginStatus::Inactive, None),
        plugin("backwpup-pro", PluginStatus::Active, Some("pro-en")),
    ]);
    let mut blog = listing(vec![plugin(
        "backwpup-pro",
        PluginStatus::Inactive,
        Some("pro-?"),
    )]);
    blog.plugins[0].title = None;
    blog.plugins[0].version = None;
    let empty = listing(Vec::new());
    let error = timeout();
    let results = [
        result("shop", 1, Ok(&shop)),
        result("ftp", 3, Err(&error)),
        result("blog", 1, Ok(&blog)),
        result("empty", 1, Ok(&empty)),
    ];
    let log = Path::new("/home/u/.apvm/logs/sites/2026-11-30T10-00-00Z-list.log");
    let expected = [
        "SITE   PLUGIN        STATUS    VERSION  NAME",
        "shop   akismet       inactive  1.0      akismet title",
        "shop   backwpup-pro  active    1.0      backwpup-pro title (pro-en)",
        "blog   backwpup-pro  inactive  —        (pro-?)",
        "empty  —             —         —        no plugins",
        &format!("✗ ftp: timeout: {error}"),
        // `site test` cannot tell why a command timed out: the log can.
        "  diagnose: see the run log /home/u/.apvm/logs/sites/2026-11-30T10-00-00Z-list.log",
        "3 of 4 sites listed; 1 failed. Log: /home/u/.apvm/logs/sites/2026-11-30T10-00-00Z-list.log",
    ];
    assert_eq!(
        list_text(&results, false, Some(log)),
        expected.join("\n") + "\n"
    );
    // Filtered: an empty site says nothing matched; one site, no log.
    let only = [result("empty", 1, Ok(&empty))];
    assert_eq!(
        list_text(&only, true, None),
        "SITE   PLUGIN  STATUS  VERSION  NAME\n\
         empty  —       —       —        no matching plugins\n\
         1 site listed.\n"
    );
    // Nothing listed: no table at all.
    let down = [result("ftp", 3, Err(&error))];
    let text = list_text(&down, false, None);
    assert!(text.starts_with("✗ ftp: timeout: "), "{text}");
    assert!(
        !text.contains("diagnose"),
        "no log, nowhere to point: {text}"
    );
    assert!(text.ends_with("0 of 1 site listed; 1 failed.\n"), "{text}");
}

#[test]
fn failures_point_to_site_test_only_when_it_reproduces_them() {
    for code in [
        Code::SshMissing,
        Code::SshAuthFailed,
        Code::SshHostKeyUnknown,
        Code::SshHostKeyChanged,
        Code::SshUnreachable,
        Code::SshTimeout,
        Code::SshConnectionLost,
        Code::SshFailed,
        Code::SudoMissing,
        Code::SudoPasswordRequired,
        Code::SudoNotAllowed,
        Code::SudoRequiretty,
        Code::OwnerIsRoot,
        Code::PluginsDirMismatch,
        Code::WpCliMissing,
        Code::NotWordpress,
        Code::WpNotInstalled,
        Code::PluginsDirNotWritable,
        Code::ProbeFailed,
        Code::WpUserMissing,
        Code::WpUserInvalid,
    ] {
        assert!(site_test_diagnoses(code), "{code:?}");
    }
    for code in [
        Code::Timeout,
        Code::WpCommandFailed,
        Code::ProcessFailed,
        Code::InternalError,
        Code::InvalidInput,
    ] {
        assert!(!site_test_diagnoses(code), "{code:?}");
    }
    let log = Path::new("/l/x-list.log");
    let unreadable = |step: &'static str| {
        Error::Probe(Box::new(ProbeFailure::Unreadable {
            step,
            reason: "cut".into(),
        }))
    };
    // The probe's probe_failed: `site test` runs the probe again.
    let probe = unreadable("I (WP-CLI)");
    assert_eq!(
        diagnosis("ftp", &probe, Some(log)).as_deref(),
        Some("apvm site test ftp")
    );
    // The marker checks' probe_failed and a timeout: only the log says why.
    let markers = marker_failure();
    assert_eq!(markers.code(), Code::ProbeFailed);
    for error in [&markers, &timeout()] {
        assert_eq!(
            diagnosis("ftp", error, Some(log)).as_deref(),
            Some("see the run log /l/x-list.log"),
            "{error}"
        );
        assert_eq!(diagnosis("ftp", error, None), None, "{error}");
    }
    // The log path is escaped like any other text.
    let odd = Path::new("/l/\u{1b}x.log");
    assert_eq!(
        diagnosis("ftp", &timeout(), Some(odd)).as_deref(),
        Some(r"see the run log /l/\u{1b}x.log")
    );
}

/// The marker checks' `probe_failed`, as the library reports it.
fn marker_failure() -> Error {
    let error = Error::Probe(Box::new(ProbeFailure::Unreadable {
        step: "variant markers",
        reason: "the output of step 0 is incomplete".into(),
    }));
    assert!(is_marker_failure(&error), "the library's own step name");
    error
}

#[test]
fn site_text_is_escaped() {
    let mut hostile = listing(vec![plugin(
        "x",
        PluginStatus::Unknown("odd\u{1b}".into()),
        None,
    )]);
    hostile.plugins[0].name = "x\u{1b}[2J".into();
    hostile.plugins[0].title = Some("T\u{7}".into());
    hostile.plugins[0].version = Some("1\n2".into());
    let results = [result("shop", 1, Ok(&hostile))];
    let text = list_text(&results, false, None);
    assert!(
        !text.contains('\u{1b}') && !text.contains('\u{7}'),
        "{text:?}"
    );
    for shown in [r"x\u{1b}[2J", r"odd\u{1b}", r"T\u{7}", r"1\u{a}2"] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
}

#[test]
fn the_json_report_has_every_site_and_its_plugins_unescaped() {
    let mut shop = listing(vec![plugin(
        "backwpup-pro",
        PluginStatus::Active,
        Some("pro-?"),
    )]);
    shop.plugins[0].title = Some("T\u{1b}".into());
    shop.plugins
        .push(plugin("akismet", PluginStatus::Inactive, None));
    shop.plugins
        .push(plugin("backwpup", PluginStatus::Active, Some("free")));
    shop.unnamed = 2;
    shop.warnings = vec![ListWarning::UnnamedPlugins { count: 2 }];
    let error = timeout();
    let results = [result("shop", 2, Ok(&shop)), result("ftp", 3, Err(&error))];
    let warnings = [TargetWarning::NoSites {
        kind: EntityKind::Group,
        id: "qa".into(),
    }];
    let log = Path::new("/l/x-list.log");
    let doc: serde_json::Value =
        serde_json::from_str(&list_json(&results, &warnings, Some(log)).unwrap()).unwrap();
    assert_eq!(
        doc,
        serde_json::json!({
            "schema": 1,
            "ok": false,
            "sites": [
                {
                    "site": "shop", "ok": true, "attempts": 2,
                    "plugins": [{
                        "name": "backwpup-pro", "status": "active", "version": "1.0",
                        "file": "backwpup-pro/backwpup-pro.php", "title": "T\u{1b}",
                        "variant": "pro-?", "variant_known": false
                    }, {
                        "name": "akismet", "status": "inactive", "version": "1.0",
                        "file": "akismet/akismet.php", "title": "akismet title",
                        "variant": null, "variant_known": null
                    }, {
                        "name": "backwpup", "status": "active", "version": "1.0",
                        "file": "backwpup/backwpup.php", "title": "backwpup title",
                        "variant": "free", "variant_known": true
                    }],
                    "unnamed": 2,
                    "warnings": [
                        "2 plugin(s) have a file name that is not valid UTF-8 and are not shown"
                    ]
                },
                {
                    "site": "ftp", "ok": false, "attempts": 3,
                    "error": {"code": "timeout", "message": error.to_string()}
                }
            ],
            "warnings": [warnings[0].to_string()],
            "log": "/l/x-list.log"
        })
    );
    let ok = [result("shop", 1, Ok(&shop))];
    let doc: serde_json::Value = serde_json::from_str(&list_json(&ok, &[], None).unwrap()).unwrap();
    assert_eq!(
        (doc["ok"].as_bool(), doc["log"].is_null()),
        (Some(true), true)
    );
}

#[test]
fn any_failed_site_fails_the_command_with_the_first_code() {
    let shop = listing(Vec::new());
    let timeout = timeout();
    let refused = Error::InvalidInput {
        subject: "x".into(),
        problems: Vec::new(),
    };
    assert!(failed_sites(&[result("shop", 1, Ok(&shop))]).is_ok());
    assert!(failed_sites(&[]).is_ok());
    let failure = failed_sites(&[result("ftp", 3, Err(&timeout))]).unwrap_err();
    assert_eq!(failure.code(), Code::Timeout.as_str());
    assert_eq!(
        failure.to_string(),
        "site 'ftp' could not be listed (timeout)"
    );
    let several = [
        result("shop", 1, Ok(&shop)),
        result("a", 1, Err(&refused)),
        result("b", 1, Err(&timeout)),
    ];
    let failure = failed_sites(&several).unwrap_err();
    assert_eq!(failure.code(), "invalid_input");
    assert_eq!(failure.to_string(), "2 of 3 sites could not be listed");
    assert!(matches!(failure, Failure::SitesFailed { .. }));
}

#[test]
fn site_warnings_are_named_by_site() {
    let mut shop = listing(Vec::new());
    shop.warnings = vec![
        ListWarning::UnnamedPlugins { count: 1 },
        ListWarning::AmbiguousVariant {
            slug: apvm_sites::wp::Slug::new("pro").unwrap(),
            variants: vec!["a".into(), "b".into()],
        },
    ];
    let error = timeout();
    let results = [result("shop", 1, Ok(&shop)), result("ftp", 1, Err(&error))];
    assert_eq!(
        site_warnings(&results),
        [
            (
                "shop".to_string(),
                "1 plugin(s) have a file name that is not valid UTF-8 and are not shown"
                    .to_string()
            ),
            (
                "shop".to_string(),
                "the markers of several variants of 'pro' match: a, b".to_string()
            ),
        ]
    );
}

/// The `notices` a `--json` document printed now would hold.
fn notices_of(console: &mut Console<'_>) -> Vec<(&'static str, String)> {
    let notices = std::mem::take(&mut console.notices).into_iter();
    notices.map(|note| (note.kind, note.message)).collect()
}

#[test]
fn a_run_log_that_cannot_start_is_a_warning_and_a_notice() {
    let dir = tempfile::TempDir::new().expect("dir");
    let blocked = dir.path().join("logs");
    std::fs::write(&blocked, "a file, not a directory").expect("file");
    let mut recorder = Recorder::new();
    let (log, notices) = recorder.run(None, |console| {
        let log = start_log(&blocked, OPERATION, console);
        (log.is_some(), notices_of(console))
    });
    assert!(!log);
    let [(kind, message)] = &notices[..] else {
        panic!("one notice: {notices:?}");
    };
    assert_eq!(*kind, "run_log_unavailable");
    assert!(
        message.starts_with("cannot start the run log in "),
        "{message}"
    );
    assert!(recorder.err.contains(message.as_str()), "{}", recorder.err);
    assert_eq!(recorder.out, "");
}

#[test]
fn a_run_log_not_written_whole_is_a_warning_and_a_notice() {
    let path = Path::new("/l/x-list.log");
    let mut recorder = Recorder::new();
    let (log, notices) = recorder.run(None, |console| {
        let ended = Err(std::io::Error::other("disk full"));
        (finished(path, ended, console), notices_of(console))
    });
    assert_eq!(log, None);
    let message = "the run log /l/x-list.log is incomplete: disk full";
    assert_eq!(notices, [("run_log_incomplete", message.to_string())]);
    assert!(recorder.err.contains(message), "{}", recorder.err);

    // Written whole: its path, and nothing to say.
    let mut recorder = Recorder::new();
    let (log, notices) = recorder.run(None, |console| {
        let ended = Ok(path.to_path_buf());
        (finished(path, ended, console), notices_of(console))
    });
    assert_eq!((log.as_deref(), notices.len()), (Some(path), 0));
    assert_eq!(recorder.err, "");
}

#[test]
fn sites_that_share_a_diagnosis_get_one_hint() {
    let log = Some("see the run log /l/r.log".to_string());
    let test = Some("apvm site test blog".to_string());
    let mut recorder = Recorder::new();
    let notices = recorder.run(None, |console| {
        note_diagnoses([log.clone(), None, test, log].into_iter(), console);
        notices_of(console)
    });
    assert_eq!(
        notices,
        [
            (HINT, "diagnose: see the run log /l/r.log".to_string()),
            (HINT, "diagnose: apvm site test blog".to_string()),
        ]
    );
    assert_eq!((recorder.out.as_str(), recorder.err.as_str()), ("", ""));
}

/// The error of a site whose lock `run` held for the whole wait.
pub(in crate::commands::wp) fn locked_by(run: HoldingRun) -> SiteError {
    let mut error = SiteError::new(Code::SiteLocked, "busy");
    error.holding_run = Some(run);
    error
}

#[test]
fn a_lock_waited_for_in_vain_tells_what_to_check_before_it_is_removed() {
    let advice = |by: Option<&str>, pid| {
        let error = locked_by(HoldingRun::new(by.map(str::to_string), pid));
        let mut lines = failed_site_advice("shop", &error, Some(Path::new("/l/r.log")));
        assert_eq!(lines.remove(0), "diagnose: see the run log /l/r.log");
        assert_eq!(failed_site_advice("shop", &error, None), lines, "no log");
        assert_eq!(lines.len(), 1, "{lines:?}");
        lines.remove(0)
    };
    assert_eq!(
        advice(Some("qa@laptop"), Some(42)),
        "unlock: only if that run was interrupted: check that its process (pid 42 of 'qa@laptop') \
         has ended and that no WP-CLI command of it still runs on the server, then run: apvm \
         site unlock shop; otherwise wait (the next run removes a lock not refreshed for 30 \
         minutes)"
    );
    // A holder that says less, or nothing.
    for (by, pid, named) in [
        (Some("qa@laptop"), None, "its process (of 'qa@laptop') has"),
        (None, Some(42), "its process (pid 42) has"),
        (None, None, "its process has"),
    ] {
        let line = advice(by, pid);
        assert!(line.contains(named), "{line}");
    }
    // Any other failure of the lock: nothing to unlock.
    let lost = SiteError::new(Code::SiteLocked, "no longer this run's");
    assert!(failed_site_advice("shop", &lost, None).is_empty());
}

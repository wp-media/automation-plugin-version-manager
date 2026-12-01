//! `apvm wp status | is-installed | is-active`'s pure parts: arguments,
//! the request each command makes, the text and `--json` reports, and the
//! exit decision (1 > 3 > 0). The commands end to end (SSH, the run log,
//! `--quiet`) are in `tests/cli_remote.rs`.

use std::time::Duration;

use apvm_sites::ops::list::{ListedPlugin, ListedVariant};
use apvm_sites::ops::model::Undetermined;
use apvm_sites::ops::status::{
    Mismatch, StatusRow, StatusWarning, Unknown, Unselectable, Unselected,
};
use apvm_sites::wp::{PluginStatus, Slug};
use clap::{Parser, Subcommand};

use super::*;

/// The three commands, for parsing.
#[derive(Parser, Debug)]
struct Cli {
    /// The command.
    #[command(subcommand)]
    command: Command,
}

/// The commands under test.
#[derive(Subcommand, Debug)]
enum Command {
    /// `status`.
    Status(StatusArgs),
    /// `is-installed`.
    IsInstalled(IsInstalledArgs),
    /// `is-active`.
    IsActive(IsActiveArgs),
}

/// Parse `apvm wp <args>`.
fn parse(args: &[&str]) -> Result<Command, clap::Error> {
    let argv = std::iter::once("wp").chain(args.iter().copied());
    Cli::try_parse_from(argv).map(|cli| cli.command)
}

/// The request `apvm wp <args>` makes.
fn request(args: &[&str]) -> Request {
    match parse(args).unwrap() {
        Command::Status(args) => args.request().unwrap(),
        Command::IsInstalled(args) => Request::answer(
            "is-installed",
            &args.targets,
            &args.slugs,
            ExpectedState::Installed,
            args.output,
        )
        .unwrap(),
        Command::IsActive(args) => Request::answer(
            "is-active",
            &args.targets,
            &args.slugs,
            args.state(),
            args.output,
        )
        .unwrap(),
    }
}

/// A slug.
fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

#[test]
fn status_takes_targets_plugins_and_expectations() {
    let made = request(&[
        "status",
        "-g",
        "qa",
        "backwpup-pro",
        "--expect",
        "active",
        "--version",
        "5.7.7",
        "--variant",
        "pro-en",
        "--json",
        "-j",
        "2",
    ]);
    assert_eq!(made.operation, "status");
    assert_eq!(made.targets, Targets::new().with_groups(["qa"]));
    assert_eq!(
        made.plugins,
        PluginSelection::Slugs(vec![slug("backwpup-pro")])
    );
    assert_eq!(
        made.expectations,
        Expectations::new()
            .with_state(ExpectedState::Active)
            .with_version("5.7.7")
            .with_variant("pro-en")
    );
    assert!(made.json && !made.quiet);
    assert_eq!(made.jobs.get(), 2);
    // A plain query asserts nothing; --project and --all [--exclude].
    let plain = request(&["status", "--all-sites", "--project", "backwpup"]);
    assert!(!plain.expectations.is_assertion());
    assert_eq!(plain.plugins, PluginSelection::Project("backwpup".into()));
    let all = request(&["status", "-s", "a", "--all", "--exclude", "x,y"]);
    assert_eq!(
        all.plugins,
        PluginSelection::All {
            exclude: vec![slug("x"), slug("y")]
        }
    );
}

#[test]
fn every_expect_value_is_the_librarys_state() {
    for (arg, state) in [
        (ExpectArg::Installed, ExpectedState::Installed),
        (ExpectArg::Absent, ExpectedState::Absent),
        (ExpectArg::Active, ExpectedState::Active),
        (ExpectArg::ActiveNetwork, ExpectedState::ActiveNetwork),
        (ExpectArg::Inactive, ExpectedState::Inactive),
    ] {
        assert_eq!(arg.state(), state);
        let name = arg.to_possible_value().unwrap();
        assert_eq!(name.get_name(), state.as_str());
    }
}

#[test]
fn the_shortcuts_assert_installed_or_active_and_may_be_quiet() {
    let installed = request(&["is-installed", "-s", "shop", "akismet", "hello"]);
    assert_eq!(installed.operation, "is-installed");
    assert_eq!(
        installed.expectations,
        Expectations::new().with_state(ExpectedState::Installed)
    );
    assert_eq!(
        installed.plugins,
        PluginSelection::Slugs(vec![slug("akismet"), slug("hello")])
    );
    assert_eq!(installed.jobs, default_jobs());
    let active = request(&["is-active", "-s", "shop", "akismet", "--quiet"]);
    assert_eq!(
        active.expectations,
        Expectations::new().with_state(ExpectedState::Active)
    );
    assert!(active.quiet && !active.json);
    let network = request(&["is-active", "-s", "shop", "akismet", "--network", "--json"]);
    assert_eq!(
        network.expectations,
        Expectations::new().with_state(ExpectedState::ActiveNetwork)
    );
}

#[test]
fn clap_refuses_missing_or_conflicting_arguments() {
    use clap::error::ErrorKind;
    let refusals: [(&[&str], ErrorKind); 9] = [
        (
            &["status", "-s", "a", "--exclude", "y"],
            ErrorKind::MissingRequiredArgument,
        ),
        (&["status", "akismet"], ErrorKind::MissingRequiredArgument),
        (&["status", "-s", "a"], ErrorKind::MissingRequiredArgument),
        (
            &["status", "-s", "a", "x", "--project", "p"],
            ErrorKind::ArgumentConflict,
        ),
        (
            &["status", "-s", "a", "--project", "p", "--all"],
            ErrorKind::ArgumentConflict,
        ),
        (
            &["status", "-s", "a", "x", "--exclude", "y"],
            ErrorKind::ArgumentConflict,
        ),
        (
            &["status", "-s", "a", "x", "--expect", "running"],
            ErrorKind::InvalidValue,
        ),
        (
            &["is-active", "-s", "a"],
            ErrorKind::MissingRequiredArgument,
        ),
        (
            &["is-installed", "-s", "a", "x", "--quiet", "--json"],
            ErrorKind::ArgumentConflict,
        ),
    ];
    for (args, kind) in refusals {
        assert_eq!(parse(args).unwrap_err().kind(), kind, "{args:?}");
    }
    // `--project` and `--all` are not shortcuts' flags.
    assert!(parse(&["is-active", "-s", "a", "--all"]).is_err());
}

#[test]
fn refused_slugs_are_named_as_typed_where_they_were_typed() {
    let Command::Status(args) = parse(&["status", "-s", "a", "--all", "--exclude", "a b"]).unwrap()
    else {
        unreachable!()
    };
    let error = args.request().unwrap_err();
    assert!(error.to_string().contains("--exclude: 'a b' "), "{error}");
    let Command::IsActive(args) = parse(&["is-active", "-s", "a", "My Plugin"]).unwrap() else {
        unreachable!()
    };
    let error = Request::answer(
        "is-active",
        &args.targets,
        &args.slugs,
        args.state(),
        args.output,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("<SLUG>: 'My Plugin' "),
        "{error}"
    );
}

// ── Report ──────────────────────────────────────────────────────────────

/// An installed plugin.
fn listed(status: PluginStatus, version: Option<&str>, variant: Option<&str>) -> Observed {
    Observed::Installed(ListedPlugin {
        name: "backwpup-pro".into(),
        status,
        version: version.map(str::to_string),
        file: "backwpup-pro/backwpup.php".into(),
        title: Some("BackWPup Pro".into()),
        variant: variant.map(|label| ListedVariant {
            detected: if label.ends_with('?') {
                apvm_sites::ops::model::SiteVariant::Unknown
            } else {
                apvm_sites::ops::model::SiteVariant::Known(label.into())
            },
            label: label.into(),
        }),
    })
}

/// A row of `plugin`, checked against `expectations`.
fn row(plugin: &str, observed: Observed, expectations: &Expectations) -> StatusRow {
    StatusRow {
        plugin: slug(plugin),
        check: expectations.evaluate(&observed),
        observed,
        ownership: None,
    }
}

/// A site's rows.
fn site(rows: Vec<StatusRow>) -> SiteStatus {
    SiteStatus {
        rows,
        unselected: Vec::new(),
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

/// The plan §5.6 example: met, not met, unreachable.
struct Example {
    /// What is asserted.
    expectations: Expectations,
    /// `shop`'s rows.
    shop: SiteStatus,
    /// `blog`'s rows.
    blog: SiteStatus,
    /// `ftpsite`'s failure.
    down: Error,
    /// The selection.
    plugins: PluginSelection,
}

impl Example {
    /// The example's data.
    fn new() -> Self {
        let expectations = Expectations::new()
            .with_state(ExpectedState::Active)
            .with_variant("pro-en")
            .with_version("5.7.7");
        let active = listed(PluginStatus::Active, Some("5.7.7"), Some("pro-en"));
        let inactive = listed(PluginStatus::Inactive, Some("5.7.7"), Some("pro-en"));
        Self {
            shop: site(vec![row("backwpup-pro", active, &expectations)]),
            blog: site(vec![row("backwpup-pro", inactive, &expectations)]),
            expectations,
            down: timeout(),
            plugins: PluginSelection::Slugs(vec![slug("backwpup-pro")]),
        }
    }

    /// The report of `sites` (`shop`, `blog`, `ftpsite` in that order;
    /// `None` leaves a site out).
    fn report(&self, shop: bool, blog: bool, down: bool) -> Report<'_> {
        let mut sites = Vec::new();
        let result = |id, attempts, outcome| SiteResult {
            id,
            attempts,
            outcome,
        };
        if shop {
            sites.push(result("shop", 1, Ok(&self.shop)));
        }
        if blog {
            sites.push(result("blog", 1, Ok(&self.blog)));
        }
        if down {
            sites.push(result("ftpsite", 3, Err(&self.down)));
        }
        Report::of(sites, &self.plugins, self.expectations.is_assertion())
    }
}

#[test]
fn the_text_report_is_the_plans_table_then_failures_then_the_tally() {
    let example = Example::new();
    let log = Path::new("/home/u/.apvm/logs/sites/x-status.log");
    let text = example.report(true, true, true).text(Some(log));
    let expected = [
        "SITE     PLUGIN        STATE     VERSION  VARIANT  CHECK",
        "shop     backwpup-pro  active    5.7.7    pro-en   ✓",
        "blog     backwpup-pro  inactive  5.7.7    pro-en   ✗ expected active, found 'inactive'",
        "ftpsite  backwpup-pro  ?         ?        ?        ? timeout",
        &format!("✗ ftpsite: timeout: {}", example.down),
        &format!("  diagnose: see the run log {}", log.display()),
        &format!("1 met, 1 not met, 1 undetermined. Log: {}", log.display()),
    ]
    .join("\n");
    assert_eq!(text, expected + "\n");
}

#[test]
fn a_plain_query_shows_no_check_column_unless_a_row_cannot_be_told() {
    let none = Expectations::new();
    let plugins = PluginSelection::Slugs(vec![slug("akismet"), slug("nope")]);
    let rows = site(vec![
        row("akismet", listed(PluginStatus::Inactive, None, None), &none),
        row("nope", Observed::Absent, &none),
    ]);
    let ok = SiteResult {
        id: "shop",
        attempts: 1,
        outcome: Ok(&rows),
    };
    let report = Report::of(vec![ok], &plugins, false);
    assert_eq!(report.verdict(), Verdict::Met);
    assert_eq!(
        report.text(None),
        "SITE  PLUGIN   STATE     VERSION  VARIANT\n\
         shop  akismet  inactive  —        —\n\
         shop  nope     absent    —        —\n\
         1 site read.\n"
    );
    assert!(report.outcome(false).is_ok());
    // A row it cannot tell: the column says why, and the query exits 3.
    let undetermined = site(vec![row(
        "hello",
        Observed::Undetermined(Undetermined::Ambiguous),
        &none,
    )]);
    let unknown = SiteResult {
        id: "shop",
        attempts: 1,
        outcome: Ok(&undetermined),
    };
    let report = Report::of(vec![unknown], &plugins, false);
    assert!(
        report
            .text(None)
            .contains("shop  hello   ?      ?        ?        ? several plugins match the slug\n"),
        "{}",
        report.text(None)
    );
    let Err(Failure::Unmet { exit, code, .. }) = report.outcome(false) else {
        panic!("not unmet")
    };
    assert_eq!((exit, code), (3, "undetermined"));
}

#[test]
fn the_exit_is_not_met_over_undetermined_over_met() {
    let example = Example::new();
    let unmet = |report: Report<'_>, quiet| match report.outcome(quiet) {
        Ok(()) => None,
        Err(Failure::Unmet {
            message,
            code,
            exit,
            quiet,
        }) => Some((message, code, exit, quiet)),
        Err(other) => panic!("{other}"),
    };
    assert_eq!(unmet(example.report(true, false, false), false), None);
    assert_eq!(
        unmet(example.report(true, true, true), false),
        Some((
            "1 of 3 checks not met".into(),
            "expectation_not_met",
            1,
            false
        ))
    );
    // Undetermined only: the first such line's code (the site's failure).
    assert_eq!(
        unmet(example.report(true, false, true), true),
        Some(("1 of 2 checks could not be made".into(), "timeout", 3, true))
    );
    let failure = example
        .report(false, false, true)
        .outcome(true)
        .unwrap_err();
    assert_eq!((failure.exit_code(), failure.is_silent()), (3, true));
    let failure = example
        .report(false, true, false)
        .outcome(false)
        .unwrap_err();
    assert_eq!((failure.exit_code(), failure.is_silent()), (1, false));
    assert_eq!(failure.to_string(), "1 of 1 check not met");
}

#[test]
fn a_failed_site_of_a_project_or_all_query_is_one_row_without_a_plugin() {
    let error = timeout();
    let plugins = PluginSelection::Project("backwpup".into());
    let failed = SiteResult {
        id: "down",
        attempts: 3,
        outcome: Err(&error),
    };
    let report = Report::of(vec![failed], &plugins, false);
    let text = report.text(None);
    assert!(
        text.starts_with(
            "SITE  PLUGIN  STATE  VERSION  VARIANT  CHECK\n\
             down  —       ?      ?        ?        ? timeout\n"
        ),
        "{text}"
    );
    assert!(text.ends_with("0 of 1 site read; 1 failed.\n"), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&report.json(&[], None).unwrap()).unwrap();
    assert_eq!(doc["rows"][0]["plugin"], serde_json::Value::Null);
    assert_eq!(doc["rows"][0]["code"], "timeout");
}

#[test]
fn plugins_all_could_not_select_are_undetermined_rows_without_a_slug() {
    let expect = Expectations::new().with_state(ExpectedState::Active);
    let mut status = site(vec![row(
        "akismet",
        listed(PluginStatus::Active, Some("5"), None),
        &expect,
    )]);
    status.unselected = vec![
        Unselected {
            file: Some("odd/o\u{1b}.php".into()),
            status: PluginStatus::Unknown("paused".into()),
            why: Unselectable::UnknownStatus,
        },
        Unselected {
            file: None,
            status: PluginStatus::Inactive,
            why: Unselectable::Unreadable,
        },
    ];
    let plugins = PluginSelection::All {
        exclude: Vec::new(),
    };
    let ok = SiteResult {
        id: "s",
        attempts: 1,
        outcome: Ok(&status),
    };
    let report = Report::of(vec![ok], &plugins, true);
    assert_eq!(report.verdict(), Verdict::Undetermined);
    let text = report.text(None);
    assert!(!text.contains('\u{1b}'), "{text}");
    let expected = [
        "SITE  PLUGIN   STATE     VERSION  VARIANT  CHECK",
        "s     akismet  active    5        —        ✓",
        r"s     —        paused    ?        ?        ? 'odd/o\u{1b}.php' has a status apvm does not know ('paused'); --all cannot check it",
        "s     —        inactive  ?        ?        ? a plugin whose file name is not valid UTF-8; --all cannot check it",
        "1 met, 0 not met, 2 undetermined.",
    ]
    .join("\n");
    assert_eq!(text, expected + "\n");
    let Err(Failure::Unmet { exit, code, .. }) = report.outcome(false) else {
        panic!("not unmet")
    };
    assert_eq!((exit, code), (3, "undetermined"));
    let doc: serde_json::Value = serde_json::from_str(&report.json(&[], None).unwrap()).unwrap();
    assert_eq!(doc["verdict"], "undetermined");
    assert_eq!(
        doc["rows"][1],
        serde_json::json!({"site": "s", "plugin": null, "status": "paused", "version": null,
            "variant": null, "variant_known": null, "file": "odd/o\u{1b}.php",
            "check": "undetermined", "code": "undetermined",
            "message": r"'odd/o\u{1b}.php' has a status apvm does not know ('paused'); --all cannot check it"})
    );
    assert_eq!(doc["rows"][2]["file"], serde_json::Value::Null);
    assert_eq!(doc["rows"][2]["plugin"], serde_json::Value::Null);
}

#[test]
fn the_json_report_has_every_row_and_site_unescaped() {
    let mut example = Example::new();
    example.shop.warnings.push(StatusWarning::List(
        apvm_sites::ops::list::ListWarning::UnnamedPlugins { count: 1 },
    ));
    let report = example.report(true, true, true);
    let doc: serde_json::Value =
        serde_json::from_str(&report.json(&[], Some(Path::new("/l.log"))).unwrap()).unwrap();
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["verdict"], "not_met");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["log"], "/l.log");
    assert_eq!(
        doc["rows"][0],
        serde_json::json!({"site": "shop", "plugin": "backwpup-pro", "status": "active",
            "version": "5.7.7", "variant": "pro-en", "variant_known": true,
            "file": "backwpup-pro/backwpup.php", "check": "met", "code": null,
            "message": null})
    );
    assert_eq!(doc["rows"][1]["check"], "not_met");
    assert_eq!(doc["rows"][1]["code"], "expectation_not_met");
    assert_eq!(
        doc["rows"][1]["message"],
        "expected active, found 'inactive'"
    );
    let down = &doc["rows"][2];
    assert_eq!(
        (down["site"].as_str(), down["status"].as_null()),
        (Some("ftpsite"), Some(()))
    );
    assert_eq!(
        (down["check"].as_str(), down["code"].as_str()),
        (Some("undetermined"), Some("timeout"))
    );
    assert_eq!(
        doc["sites"][0],
        serde_json::json!({"site": "shop", "ok": true, "attempts": 1, "warnings":
            ["1 plugin(s) have a file name that is not valid UTF-8 and are not shown"]})
    );
    assert_eq!(doc["sites"][2]["error"]["code"], "timeout");
    assert_eq!(doc["sites"][2]["attempts"], 3);
    // A plain query: told rows have no check; absent is a status.
    let none = Expectations::new();
    let rows = site(vec![row("nope", Observed::Absent, &none)]);
    let plugins = PluginSelection::Slugs(vec![slug("nope")]);
    let ok = SiteResult {
        id: "s",
        attempts: 1,
        outcome: Ok(&rows),
    };
    let doc: serde_json::Value = serde_json::from_str(
        &Report::of(vec![ok], &plugins, false)
            .json(&[], None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(doc["verdict"], "met");
    assert_eq!(
        doc["rows"][0],
        serde_json::json!({"site": "s", "plugin": "nope", "status": "absent", "version": null,
            "variant": null, "variant_known": null, "file": null, "check": null,
            "code": null, "message": null})
    );
}

#[test]
fn site_text_is_escaped_in_the_table() {
    let expect = Expectations::new().with_version("1");
    let rows = site(vec![row(
        "backwpup-pro",
        listed(PluginStatus::Active, Some("2\u{1b}[31m"), Some("pro-?")),
        &expect,
    )]);
    let plugins = PluginSelection::Slugs(vec![slug("backwpup-pro")]);
    let ok = SiteResult {
        id: "s",
        attempts: 1,
        outcome: Ok(&rows),
    };
    let text = Report::of(vec![ok], &plugins, true).text(None);
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.contains(r"2\u{1b}[31m"), "{text}");
    assert!(
        text.contains(r"✗ expected version '1', found '2\u{1b}[31m'"),
        "{text}"
    );
    // The mismatch and unknown types are the library's.
    let _ = (
        Mismatch::NotInstalled,
        Unknown::Variant { label: "x".into() },
    );
}

// ── --ownership ─────────────────────────────────────────────────────────

#[test]
fn ownership_is_asserted_only_with_its_flag() {
    let plain = request(&["status", "-s", "shop", "akismet"]);
    assert!(!plain.expectations.ownership);
    let owned = request(&["status", "-s", "shop", "akismet", "--ownership"]);
    assert!(owned.expectations.ownership && owned.expectations.is_assertion());
    assert!(parse(&["is-active", "-s", "shop", "akismet", "--ownership"]).is_err());
}

#[test]
fn ownership_rows_show_their_check_open_entries_the_commands_and_one_precaution() {
    use crate::commands::wp::ownership::render::{self, tests::report};
    let expectations = Expectations::new().with_ownership(true);
    let checked = |plugin: &str, ownership: RowOwnership| {
        let observed = listed(PluginStatus::Active, Some("1.0"), None);
        StatusRow {
            plugin: slug(plugin),
            check: expectations
                .evaluate(&observed)
                .with_ownership(Some(&ownership)),
            observed,
            ownership: Some(ownership),
        }
    };
    let mut foreign = report(2);
    foreign
        .commands
        .push("find '/p/akismet' -type f -exec chmod g+rw {} +".into());
    // o+w entries are a warning, on a clean check too (met).
    let mut open = report(0);
    let mut listing = render::tests::listing(1);
    listing.entries = vec!["/p/akismet/x\u{1b}.php".into()];
    open.findings.open = Some(listing);
    let shop = site(vec![
        checked("akismet", RowOwnership::Checked(Box::new(open))),
        checked("hello", RowOwnership::Checked(Box::new(foreign.clone()))),
        checked(
            "mu",
            RowOwnership::NotChecked("the site's ownership policy is off".into()),
        ),
    ]);
    let plugins = PluginSelection::Slugs(vec![slug("akismet")]);
    let sites = vec![SiteResult {
        id: "shop",
        attempts: 1,
        outcome: Ok(&shop),
    }];
    let report = Report::of(sites, &plugins, expectations.is_assertion());
    let text = report.text(None);
    let expected = format!(
        "\
SITE  PLUGIN   STATE   VERSION  VARIANT  CHECK
shop  akismet  active  1.0      —        ✓
shop  hello    active  1.0      —        ✗ ownership: 2 entries not owned by uid 33: e0, e1
shop  mu       active  1.0      —        ? ownership not checked: the site's ownership policy is off
shop akismet: warn: 1 entries are writable by others (o+w): /p/akismet/x\\u{{1b}}.php
shop hello: run as root: {}
shop hello: run as root: {}
precaution: {}
1 met, 1 not met, 1 undetermined.
",
        foreign.commands[0],
        foreign.commands[1],
        render::precaution(2)
    );
    assert!(text.contains("apvm never runs these as root"), "{text}");
    assert_eq!(text, expected);
    assert_eq!(report.verdict(), Verdict::NotMet);
    let document: serde_json::Value =
        serde_json::from_str(&report.json(&[], None).unwrap()).unwrap();
    let rows = &document["rows"];
    assert_eq!(
        rows[1]["ownership"],
        serde_json::to_value(render::json(&foreign)).unwrap()
    );
    assert_eq!(rows[0]["ownership"]["findings"]["owner"]["count"], 0);
    assert!(rows[2].get("ownership").is_none(), "{document}");
    assert_eq!(
        rows[2]["message"],
        "ownership not checked: the site's ownership policy is off"
    );
}

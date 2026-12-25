//! `apvm wp run` end to end over a fake [`Engine`], a recording console
//! and captured raw streams: clap's trailing arguments, refusals before
//! anything is reached, the confirmation matrix, exit-code passthrough,
//! and where each output goes.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use apvm_sites::inventory::io;
use apvm_sites::ops::run::{RunReport, SiteRunReport};
use apvm_sites::wp::WpClassification;
use apvm_sites::{Code, NullReporter, PluginHints, Server, Site};
use clap::Parser;
use clap::error::ErrorKind;
use serde_json::Value;
use tempfile::TempDir;

use super::output::tests::{not_run, ran, report};
use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::remote::tests::block_on;

/// `apvm wp run` alone.
#[derive(Parser, Debug)]
struct Cli {
    /// The command.
    #[command(flatten)]
    args: WpRunArgs,
}

/// Parse `args` (after `run`).
fn parse(args: &[&str]) -> Result<WpRunArgs, clap::Error> {
    let argv = std::iter::once("run").chain(args.iter().copied());
    Cli::try_parse_from(argv).map(|cli| cli.args)
}

/// What the fake engine was asked: each request's arguments, whether
/// writes were allowed, and its timeout.
type Call = (Vec<String>, bool, Option<Duration>);

/// The calls, shared with the fake engine.
type Calls = Rc<RefCell<Vec<Call>>>;

/// An [`Engine`] that returns a canned report.
struct FakeEngine {
    /// The report `run` returns.
    report: RunReport,
    /// What was asked.
    calls: Calls,
}

impl Engine for FakeEngine {
    async fn run(
        &self,
        _targets: &Targets,
        run: WpRun,
        _reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<RunReport> {
        let allowed = run.check_allowed().is_ok();
        self.calls
            .borrow_mut()
            .push((run.args().to_vec(), allowed, run.timeout()));
        Ok(self.report.clone())
    }
}

/// An inventory with sites `shop` and `blog` (group `qa` has both), and a
/// log directory.
struct Fixture {
    /// Keeps the directory alive.
    _dir: TempDir,
    /// The inventory file.
    inventory: PathBuf,
    /// The run-log directory.
    logs: PathBuf,
    /// The hints (unused by `wp run`).
    hints: PluginHints,
}

impl Fixture {
    /// The fixture.
    fn new() -> Self {
        Self::with(|_| {})
    }

    /// The fixture plus `shop-copy`, a second site on `shop`'s install
    /// (same server and path), and group `dup` of both.
    fn with_same_install() -> Self {
        Self::with(|sites| {
            sites
                .add_site(Site::new("shop-copy", "srv", "/var/www/shop"))
                .expect("site");
            sites
                .add_group(apvm_sites::Group::new(
                    "dup",
                    vec!["shop".into(), "shop-copy".into()],
                ))
                .expect("group");
        })
    }

    /// The fixture, `extra` adding to the inventory before it is saved.
    fn with(extra: impl FnOnce(&mut Inventory)) -> Self {
        let dir = TempDir::new().expect("temp dir");
        let inventory = dir.path().join("inventory.json");
        let mut sites = Inventory::new();
        sites
            .add_server(Server::new("srv", "203.0.113.1"))
            .expect("server");
        for id in ["shop", "blog"] {
            sites
                .add_site(Site::new(id, "srv", format!("/var/www/{id}")))
                .expect("site");
        }
        sites
            .add_group(apvm_sites::Group::new(
                "qa",
                vec!["shop".into(), "blog".into()],
            ))
            .expect("group");
        extra(&mut sites);
        io::save(&inventory, &sites).expect("save");
        let logs = dir.path().join("logs");
        Self {
            _dir: dir,
            inventory,
            logs,
            hints: PluginHints::default(),
        }
    }

    /// The command's context.
    fn context(&self) -> Context<'_> {
        Context {
            inventory: &self.inventory,
            log_dir: &self.logs,
            hints: &self.hints,
        }
    }
}

/// What a run printed, wrote raw and returned.
struct Ran {
    /// Its result.
    result: Result<(), Failure>,
    /// The recorded console.
    console: Recorder,
    /// The raw stdout.
    out: Vec<u8>,
    /// The raw stderr.
    err: Vec<u8>,
    /// What the engine was asked (`None`: it was never made).
    calls: Option<Vec<Call>>,
    /// Whether progress was made for passed-through output.
    passthrough: Option<bool>,
}

impl Ran {
    /// The process exit code: 0 on success, else the failure's.
    fn exit(&self) -> u8 {
        self.result.as_ref().map_or_else(Failure::exit_code, |()| 0)
    }
}

/// Run `apvm wp run <args>` on the fixture, the engine answering
/// `report`, the terminal answering `answer` (`None`: no terminal).
fn run_with(fixture: &Fixture, args: &[&str], report: RunReport, answer: Option<bool>) -> Ran {
    let parsed = parse(args).expect("parses");
    let calls: Calls = Rc::default();
    let made = Rc::new(RefCell::new(false));
    let passthrough = RefCell::new(None);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Recorder::new();
    let result = console.run(answer, |console| {
        let mut o = |bytes: &[u8]| out.extend_from_slice(bytes);
        let mut e = |bytes: &[u8]| err.extend_from_slice(bytes);
        let raw = &mut Raw {
            out: &mut o,
            err: &mut e,
        };
        let progress = |flag: bool| {
            *passthrough.borrow_mut() = Some(flag);
            NullReporter
        };
        let engine = |_inventory| {
            *made.borrow_mut() = true;
            FakeEngine {
                report,
                calls: calls.clone(),
            }
        };
        block_on(parsed.run(&fixture.context(), console, raw, progress, engine))
    });
    let made = *made.borrow();
    Ran {
        result,
        console,
        out,
        err,
        calls: made.then(|| calls.borrow().clone()),
        passthrough: passthrough.into_inner(),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Arguments
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn everything_after_the_double_dash_is_wp_clis_verbatim() {
    let args = parse(&[
        "-s",
        "shop",
        "--",
        "plugin",
        "list",
        "--format=json",
        "-y",
        "--json",
        "--timeout",
        "9",
        "--",
        "-s",
        "a b\\c\n",
    ])
    .unwrap();
    assert_eq!(
        args.args,
        [
            "plugin",
            "list",
            "--format=json",
            "-y",
            "--json",
            "--timeout",
            "9",
            "--",
            "-s",
            "a b\\c\n"
        ]
    );
    // Flags in the trailing arguments are not apvm's.
    assert!(!args.yes && !args.json);
    assert_eq!(args.timeout, None);
    assert_eq!(args.targets.sites, ["shop"]);
}

#[test]
fn apvms_own_flags_come_before_the_double_dash() {
    let args = parse(&[
        "-g",
        "qa",
        "--timeout",
        "1500",
        "-y",
        "--json",
        "-j",
        "2",
        "--lock-wait",
        "5",
        "--",
        "cache",
        "flush",
    ])
    .unwrap();
    assert_eq!(args.args, ["cache", "flush"]);
    assert!(args.yes && args.json);
    assert_eq!(args.timeout, Some(1500));
    assert_eq!(args.jobs.get(), 2);
    assert_eq!(args.lock_wait, Duration::from_secs(5));
    let defaults = parse(&["-s", "shop", "--", "help"]).unwrap();
    assert_eq!(defaults.lock_wait, Duration::from_secs(60));
    assert_eq!(defaults.jobs, default_jobs());
    assert!(!defaults.yes && !defaults.json);
}

#[test]
fn clap_refuses_a_command_without_targets_double_dash_or_arguments() {
    let cases: [(&[&str], ErrorKind); 7] = [
        (&["--", "help"], ErrorKind::MissingRequiredArgument),
        (&["-s", "shop"], ErrorKind::MissingRequiredArgument),
        (&["-s", "shop", "--"], ErrorKind::MissingRequiredArgument),
        // WP-CLI's arguments only after `--`.
        (&["-s", "shop", "option", "get"], ErrorKind::UnknownArgument),
        (
            &["-s", "shop", "--timeout", "0", "--", "help"],
            ErrorKind::ValueValidation,
        ),
        (
            &["-s", "shop", "--timeout", "1501", "--", "help"],
            ErrorKind::ValueValidation,
        ),
        (
            &["-s", "shop", "--timeout", "x", "--", "help"],
            ErrorKind::ValueValidation,
        ),
    ];
    for (args, kind) in cases {
        let error = parse(args).unwrap_err();
        assert_eq!(error.kind(), kind, "{args:?}");
        assert_eq!(error.exit_code(), 2, "{args:?}");
    }
}

#[test]
fn timeout_parser_takes_1_to_1500() {
    assert_eq!(timeout_parser("1"), Ok(1));
    assert_eq!(timeout_parser("1500"), Ok(1500));
    for bad in ["0", "1501", "-1", "", "1.5", "60s"] {
        assert!(timeout_parser(bad).is_err(), "{bad}");
    }
}

#[test]
fn scope_is_one_site_or_several() {
    assert_eq!(Scope::of_count(1), Scope::One);
    assert_eq!(Scope::of_count(0), Scope::Several);
    assert_eq!(Scope::of_count(2), Scope::Several);
    let typed = |args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--", "help"]);
        Scope::of_typed(&parse(&all).unwrap().targets)
    };
    assert_eq!(typed(&["-s", "shop"]), Scope::One);
    assert_eq!(typed(&["-s", "shop,blog"]), Scope::Several);
    assert_eq!(typed(&["-s", "shop", "-g", "qa"]), Scope::Several);
    assert_eq!(typed(&["--server", "srv"]), Scope::Several);
    assert_eq!(typed(&["--all-sites"]), Scope::Several);
    let failure = Failure::Usage("x".into());
    assert_eq!(Scope::One.fail(failure).exit_code(), 255);
    assert_eq!(
        Scope::Several.fail(Failure::Usage("x".into())).exit_code(),
        1
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// One site: passthrough
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn one_site_passes_output_and_exit_code_through() {
    let fixture = Fixture::new();
    for exit in [0, 1, 2, 254] {
        let report = report(vec![ran("shop", exit, b"out\n", b"err\n")]);
        let ran = run_with(
            &fixture,
            &["-s", "shop", "--", "plugin", "is-active", "x"],
            report,
            None,
        );
        assert_eq!(ran.exit(), u8::try_from(exit).unwrap(), "{exit}");
        assert_eq!(ran.out, b"out\n");
        assert_eq!(ran.err, b"err\n");
        assert!(ran.console.out.is_empty(), "{}", ran.console.out);
        // Read-only: never asks.
        assert!(ran.console.asked.is_empty());
        if let Err(failure) = &ran.result {
            assert!(matches!(failure, Failure::Passthrough(_)) && failure.is_silent());
        }
        let calls = ran.calls.expect("ran");
        assert_eq!(calls[0].0, ["plugin", "is-active", "x"]);
        assert_eq!(ran.passthrough, Some(true));
    }
}

#[test]
fn one_site_that_did_not_run_exits_255_with_its_code() {
    let fixture = Fixture::new();
    let report = report(vec![not_run("shop", Code::SshUnreachable)]);
    let ran = run_with(
        &fixture,
        &["-s", "shop", "--", "option", "get", "siteurl"],
        report,
        None,
    );
    assert_eq!(ran.exit(), 255);
    let failure = ran.result.unwrap_err();
    assert_eq!(failure.code(), "ssh_unreachable");
    let message = failure.to_string();
    assert!(message.starts_with("shop: ssh_unreachable: "), "{message}");
    assert!(
        message.contains("diagnose: apvm site test shop"),
        "{message}"
    );
    assert!(ran.out.is_empty() && ran.err.is_empty());
}

#[test]
fn one_site_with_json_prints_the_document_and_keeps_the_exit_code() {
    let fixture = Fixture::new();
    let report = report(vec![ran("shop", 1, b"raw\n", b"")]);
    let ran = run_with(
        &fixture,
        &["-s", "shop", "--json", "--", "plugin", "is-active", "x"],
        report,
        None,
    );
    assert_eq!(ran.exit(), 1);
    assert!(ran.out.is_empty() && ran.err.is_empty());
    let json: Value = serde_json::from_str(&ran.console.out).expect("one document");
    assert_eq!(json["exit"], 1);
    assert_eq!(json["sites"][0]["stdout"], "raw\n");
    assert!(json["log"].is_string(), "{json}");
    // Progress may show: the output is not passed through.
    assert_eq!(ran.passthrough, Some(false));
}

// ─────────────────────────────────────────────────────────────────────────────
// Refusals before anything is reached
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn refused_arguments_exit_before_the_engine_is_made() {
    let fixture = Fixture::new();
    for (targets, exit) in [(&["-s", "shop"][..], 255), (&["-g", "qa"][..], 1)] {
        let mut args = targets.to_vec();
        args.extend(["--", "plugin", "list", "--exec=phpinfo();"]);
        let ran = run_with(&fixture, &args, report(Vec::new()), Some(true));
        assert_eq!(ran.exit(), exit, "{targets:?}");
        assert!(ran.calls.is_none(), "{targets:?}: the engine was made");
        assert!(ran.console.asked.is_empty());
        let failure = ran.result.unwrap_err();
        assert_eq!(failure.code(), "invalid_input");
        assert!(
            failure.to_string().contains("<WP-CLI ARGS>[2]: "),
            "{failure}"
        );
        // No run log for a run that never started.
        assert!(!fixture.logs.exists());
    }
}

#[test]
fn refused_commands_and_selection_errors_follow_the_scope() {
    let fixture = Fixture::new();
    let shell = run_with(
        &fixture,
        &["-s", "shop", "--", "shell"],
        report(Vec::new()),
        None,
    );
    assert_eq!(shell.exit(), 255);
    assert!(shell.calls.is_none());
    let unknown = run_with(
        &fixture,
        &["-s", "nope", "--", "help"],
        report(Vec::new()),
        None,
    );
    assert_eq!(unknown.exit(), 255);
    let failure = unknown.result.unwrap_err();
    assert_eq!(failure.code(), "invalid_input");
    assert!(failure.to_string().contains("--site"), "{failure}");
    let unknown_group = run_with(
        &fixture,
        &["-g", "nope", "--", "help"],
        report(Vec::new()),
        None,
    );
    assert_eq!(unknown_group.exit(), 1);
}

#[test]
fn a_missing_inventory_on_one_typed_site_exits_255() {
    let fixture = Fixture::new();
    std::fs::remove_file(&fixture.inventory).expect("remove");
    let one = run_with(
        &fixture,
        &["-s", "shop", "--", "help"],
        report(Vec::new()),
        None,
    );
    let several = run_with(
        &fixture,
        &["--all-sites", "--", "help"],
        report(Vec::new()),
        None,
    );
    assert_eq!(
        one.result.as_ref().unwrap_err().code(),
        several.result.as_ref().unwrap_err().code()
    );
    assert_eq!((one.exit(), several.exit()), (255, 1));
}

#[test]
fn a_timeout_reaches_the_request() {
    let fixture = Fixture::new();
    let ran = run_with(
        &fixture,
        &["-s", "shop", "--timeout", "30", "--", "help"],
        report(vec![ran("shop", 0, b"", b"")]),
        None,
    );
    assert_eq!(ran.exit(), 0);
    assert_eq!(ran.calls.unwrap()[0].2, Some(Duration::from_secs(30)));
}

// ─────────────────────────────────────────────────────────────────────────────
// Confirmation
// ─────────────────────────────────────────────────────────────────────────────

/// A may-write report on `shop` and `blog`, both exiting 0.
fn written() -> RunReport {
    let mut written = report(vec![ran("shop", 0, b"", b""), ran("blog", 0, b"", b"")]);
    written.classification = WpClassification::MayWrite;
    written
}

#[test]
fn may_write_without_a_terminal_needs_yes() {
    let fixture = Fixture::new();
    for (targets, exit) in [(&["-s", "shop"][..], 255), (&["-g", "qa"][..], 1)] {
        let mut args = targets.to_vec();
        args.extend(["--", "cache", "flush"]);
        let ran = run_with(&fixture, &args, written(), None);
        assert_eq!(ran.exit(), exit, "{targets:?}");
        assert!(ran.calls.is_none());
        let failure = ran.result.unwrap_err();
        assert_eq!(failure.code(), "confirmation_required");
        assert!(failure.to_string().contains("pass -y"), "{failure}");
        // Nobody was asked, so nothing about the question was printed.
        assert!(ran.console.err.is_empty(), "{}", ran.console.err);
    }
    let json = run_with(
        &fixture,
        &["-g", "qa", "--json", "--", "cache", "flush"],
        written(),
        None,
    );
    assert_eq!(json.exit(), 1);
    assert!(json.console.err.is_empty(), "{}", json.console.err);
    // `execute` prints the failure's document (print_json_failure).
    assert_eq!(json.result.unwrap_err().code(), "confirmation_required");
}

#[test]
fn a_question_names_at_most_ten_sites() {
    assert_eq!(ids_text(&["a"]), "a");
    let ten: Vec<String> = (1..=10).map(|n| format!("s{n}")).collect();
    let ten: Vec<&str> = ten.iter().map(String::as_str).collect();
    assert_eq!(ids_text(&ten), ten.join(", "));
    let mut twelve = ten.clone();
    twelve.extend(["s11", "s12"]);
    assert_eq!(ids_text(&twelve), format!("{} and 2 more", ten.join(", ")));
    let request = WpRun::new(&["cache", "flush"]).unwrap();
    assert_eq!(
        question(&request, &["shop"]),
        "Run `wp cache flush` on 1 site: shop (may write)?"
    );
}

#[test]
fn an_argument_too_long_for_the_remote_command_is_refused_before_connecting() {
    let fixture = Fixture::new();
    let long = "a".repeat(140_000);
    let ran = run_with(
        &fixture,
        &["-s", "shop", "--", "option", "get", &long],
        report(Vec::new()),
        None,
    );
    assert_eq!(ran.exit(), 255);
    assert!(ran.calls.is_none());
    let failure = ran.result.unwrap_err();
    assert_eq!(failure.code(), "invalid_input");
    let message = failure.to_string();
    assert!(
        message.contains("<WP-CLI ARGS>[2]: argument 2 is 140000 bytes"),
        "{message}"
    );
    assert!(message.len() < 300, "the argument is not quoted back");
}

#[test]
fn may_write_runs_with_yes_or_a_yes_at_the_terminal() {
    let fixture = Fixture::new();
    let yes = run_with(
        &fixture,
        &["-g", "qa", "-y", "--", "cache", "flush"],
        written(),
        None,
    );
    assert_eq!(yes.exit(), 0);
    assert!(yes.console.asked.is_empty());
    assert_eq!(
        yes.calls.unwrap(),
        [(vec!["cache".into(), "flush".into()], true, None)]
    );

    let asked = run_with(
        &fixture,
        &["-g", "qa", "--", "cache", "flush"],
        written(),
        Some(true),
    );
    assert_eq!(asked.exit(), 0);
    // The question names the targets; nothing else goes to stderr.
    assert_eq!(
        asked.console.asked,
        ["Run `wp cache flush` on 2 sites: shop, blog (may write)? [y/N]"]
    );
    assert!(!asked.console.err.contains("shop"), "{}", asked.console.err);
    assert!(asked.calls.unwrap()[0].1, "writes allowed once confirmed");
    // The blocks go to stdout.
    assert!(
        asked.console.out.contains("── shop · exit 0\n"),
        "{}",
        asked.console.out
    );
}

#[test]
fn a_declined_confirmation_runs_nothing_and_exits_0() {
    let fixture = Fixture::new();
    let text = run_with(
        &fixture,
        &["-s", "shop", "--", "cache", "flush"],
        written(),
        Some(false),
    );
    assert_eq!(text.exit(), 0);
    assert!(text.calls.is_none());
    assert_eq!(text.console.out, ABORTED);

    let json = run_with(
        &fixture,
        &["-s", "shop", "--json", "--", "cache", "flush"],
        written(),
        Some(false),
    );
    assert_eq!(json.exit(), 0);
    let document: Value = serde_json::from_str(&json.console.out).expect("one document");
    assert_eq!(document["aborted"], true);
    assert!(json.console.err.contains(ABORTED), "{}", json.console.err);
}

/// What a same-install selection warning says (`TargetWarning`'s words).
const SAME_INSTALL: &str = "are the same WordPress install";

/// A may-write report from `shop` and `shop-copy`.
fn written_twice() -> RunReport {
    let mut written = report(vec![ran_ok("shop"), ran_ok("shop-copy")]);
    written.classification = WpClassification::MayWrite;
    written
}

#[test]
fn a_question_is_preceded_by_the_same_install_warning_said_once() {
    let fixture = Fixture::with_same_install();
    let ran = run_with(
        &fixture,
        &["-g", "dup", "--", "cache", "flush"],
        written_twice(),
        Some(true),
    );
    assert_eq!(ran.exit(), 0);
    assert_eq!(ran.console.asked.len(), 1);
    assert_eq!(
        ran.console.err.matches(SAME_INSTALL).count(),
        1,
        "{}",
        ran.console.err
    );
    assert!(ran.console.err.contains("apvm works on it once per site"));
    // Already said before the question: not repeated under the blocks.
    assert!(
        !ran.console.out.contains(SAME_INSTALL),
        "{}",
        ran.console.out
    );
    assert!(ran.console.out.contains("── shop-copy · exit 0\n"));
}

#[test]
fn the_same_install_warning_is_said_when_nobody_can_answer_or_the_answer_is_no() {
    let fixture = Fixture::with_same_install();
    let args = ["-g", "dup", "--", "cache", "flush"];
    let refused = run_with(&fixture, &args, written_twice(), None);
    assert_eq!(
        refused.result.as_ref().unwrap_err().code(),
        "confirmation_required"
    );
    assert!(refused.calls.is_none());
    assert_eq!(refused.console.err.matches(SAME_INSTALL).count(), 1);

    let declined = run_with(&fixture, &args, written_twice(), Some(false));
    assert_eq!(declined.exit(), 0);
    assert!(declined.calls.is_none());
    assert_eq!(declined.console.out, ABORTED);
    assert_eq!(declined.console.err.matches(SAME_INSTALL).count(), 1);

    // With --json the warning still precedes the question (stderr), and
    // the aborted document stays the only output.
    let json = run_with(
        &fixture,
        &["-g", "dup", "--json", "--", "cache", "flush"],
        written_twice(),
        Some(false),
    );
    assert_eq!(json.console.err.matches(SAME_INSTALL).count(), 1);
    let document: Value = serde_json::from_str(&json.console.out).expect("one document");
    assert_eq!(document["aborted"], true);
}

#[test]
fn without_a_question_the_same_install_warning_waits_for_the_report() {
    let fixture = Fixture::with_same_install();
    for args in [
        &["-g", "dup", "-y", "--", "cache", "flush"][..],
        &["-g", "dup", "--", "option", "get", "x"][..],
    ] {
        let ran = run_with(&fixture, args, written_twice(), Some(true));
        assert!(ran.console.asked.is_empty(), "{args:?}");
        assert!(
            !ran.console.err.contains(SAME_INSTALL),
            "{}",
            ran.console.err
        );
        assert_eq!(
            ran.console.out.matches(SAME_INSTALL).count(),
            1,
            "{}",
            ran.console.out
        );
    }
}

#[test]
fn the_warning_is_printed_before_the_question_is_asked() {
    let parsed = parse(&["-g", "dup", "--", "cache", "flush"]).expect("parses");
    let request = parsed.request().expect("request");
    let warning = TargetWarning::SameWordPress {
        sites: vec!["shop".into(), "shop-copy".into()],
        host: "h".into(),
        port: None,
        user: None,
        proxy_jump: None,
        ssh_config_file: None,
        path: "/var/www/shop".into(),
    };
    let events = RefCell::new(Vec::new());
    let mut out = |text: &str| events.borrow_mut().push(format!("out {text}"));
    let mut err = |text: &str| events.borrow_mut().push(format!("err {text}"));
    let mut ask = |question: &str| {
        events.borrow_mut().push(format!("ask {question}"));
        Ok(Some(true))
    };
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        ask: &mut ask,
        notices: Vec::new(),
    };
    let consent = parsed.confirmed(
        &request,
        &["shop", "shop-copy"],
        std::slice::from_ref(&warning),
        &mut console,
    );
    assert_eq!(consent.expect("asked"), Consent::Given);
    let events = events.into_inner();
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events[0].starts_with("err ") && events[0].contains(SAME_INSTALL));
    assert!(events[1].starts_with("ask Run `wp cache flush` on 2 sites"));
}

#[test]
fn end_warnings_drop_same_install_only_after_a_text_question() {
    let same = TargetWarning::SameWordPress {
        sites: vec!["a".into(), "b".into()],
        host: "h".into(),
        port: None,
        user: None,
        proxy_jump: None,
        ssh_config_file: None,
        path: "/p".into(),
    };
    let empty = TargetWarning::NoSites {
        kind: apvm_sites::EntityKind::Group,
        id: "none".into(),
    };
    let all = [same.clone(), empty.clone()];
    assert_eq!(end_warnings(&all, Consent::Given, false), [empty]);
    for (consent, json) in [
        (Consent::Given, true),
        (Consent::NotAsked, false),
        (Consent::NotAsked, true),
    ] {
        assert_eq!(end_warnings(&all, consent, json), all, "{consent:?} {json}");
    }
}

#[test]
fn eval_says_it_runs_arbitrary_php() {
    let fixture = Fixture::new();
    let ran = run_with(
        &fixture,
        &["-s", "shop", "--", "eval", "echo 1;\nexit;"],
        written(),
        Some(false),
    );
    assert_eq!(
        ran.console.asked,
        [
            "Run `wp eval 'echo 1;\\u{a}exit;'` on 1 site: shop (runs arbitrary PHP as the site's \
             owner: it may change anything)? [y/N]"
        ]
    );
    let request = WpRun::new(&["eval-file", "x.php"]).unwrap();
    assert!(refusal(&request).contains("runs arbitrary PHP"));
    let plain = WpRun::new(&["option", "update", "a", "b"]).unwrap();
    assert_eq!(
        refusal(&plain),
        "`wp option update a b` needs a confirmation (may write), but stdin is not a terminal: \
         pass -y to run it"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Several sites
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn several_sites_exit_1_unless_every_one_exited_0() {
    let fixture = Fixture::new();
    let mixed = report(vec![
        ran("shop", 0, b"a\n", b""),
        ran("blog", 3, b"", b"no\n"),
    ]);
    let ran = run_with(
        &fixture,
        &["-g", "qa", "--", "option", "get", "x"],
        mixed,
        None,
    );
    assert_eq!(ran.exit(), 1);
    let failure = ran.result.unwrap_err();
    assert_eq!(failure.code(), "wp_command_failed");
    assert_eq!(failure.to_string(), "1 of 2 sites exited non-zero");
    assert!(
        ran.out.is_empty() && ran.err.is_empty(),
        "nothing passed through"
    );
    assert!(ran.console.out.contains("  ! no\n"), "{}", ran.console.out);
    assert_eq!(ran.passthrough, Some(false));

    let unreachable = report(vec![ran_ok("shop"), not_run("blog", Code::SshTimeout)]);
    let ran = run_with(&fixture, &["-g", "qa", "--", "help"], unreachable, None);
    assert_eq!(ran.exit(), 1);
    assert_eq!(ran.result.unwrap_err().code(), "ssh_timeout");

    let fine = report(vec![ran_ok("shop"), ran_ok("blog")]);
    let ran = run_with(&fixture, &["-g", "qa", "--", "help"], fine, None);
    assert_eq!(ran.exit(), 0);
}

/// A site that exited 0 without output.
fn ran_ok(site: &str) -> SiteRunReport {
    ran(site, 0, b"", b"")
}

#[test]
fn outcome_of_one_site_without_a_site_is_not_run() {
    // A report the engine could not fill: still 255, never a panic.
    let empty = report(vec![not_run("shop", Code::SiteLocked)]);
    let failure = outcome(&empty, Scope::One, None).unwrap_err();
    assert_eq!((failure.exit_code(), failure.code()), (255, "site_locked"));
    assert!(outcome(&report(vec![ran_ok("a")]), Scope::One, None).is_ok());
}

#[test]
fn a_run_without_its_log_says_so_in_the_document() {
    let fixture = Fixture::new();
    std::fs::write(&fixture.logs, "a file, not a directory").expect("file");
    let args = ["-s", "shop", "--json", "--", "plugin", "list"];
    let result = report(vec![ran("shop", 0, b"", b"")]);
    let ran = run_with(&fixture, &args, result, None);
    assert_eq!(ran.exit(), 0);
    let document: Value = serde_json::from_str(&ran.console.out).expect("one JSON document");
    assert_eq!(document["log"], Value::Null);
    assert_eq!(document["notices"][0]["kind"], "run_log_unavailable");
}

/// An [`Engine`] that cannot run.
struct RefusingEngine;

impl Engine for RefusingEngine {
    async fn run(
        &self,
        _targets: &Targets,
        _run: WpRun,
        _reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<RunReport> {
        Err(apvm_sites::Error::Internal {
            context: "running",
            reason: "refused".into(),
        })
    }
}

/// The document of `apvm wp run <args>` on `fixture` and engine, a
/// failure's as [`WpRunArgs::execute`] prints it, and the stderr.
fn document_of<E: Engine>(
    fixture: &Fixture,
    args: &[&str],
    engine: E,
    answer: Option<bool>,
) -> (Value, String) {
    let parsed = parse(args).expect("parses");
    let mut recorder = Recorder::new();
    recorder.run(answer, |console| {
        let raw = &mut Raw {
            out: &mut |_: &[u8]| {},
            err: &mut |_: &[u8]| {},
        };
        let context = fixture.context();
        let run = parsed.run(&context, console, raw, |_| NullReporter, |_| engine);
        print_json_failure(&block_on(run), parsed.json, console);
    });
    let document = serde_json::from_str(&recorder.out).expect("one JSON document");
    (document, recorder.err)
}

/// The messages of `document`'s `list` (`warnings` or `notices`) of kind
/// `targets`.
fn target_messages<'a>(document: &'a Value, list: &str) -> Vec<&'a str> {
    let notes = document[list].as_array().map_or(&[][..], Vec::as_slice);
    notes
        .iter()
        .filter(|note| note["kind"] == "targets")
        .filter_map(|note| note["message"].as_str())
        .collect()
}

#[test]
fn json_holds_the_selections_warnings_once_whatever_the_end() {
    let fixture = Fixture::with(|sites| {
        let twin = Site::new("shop-copy", "srv", "/var/www/shop");
        sites.add_site(twin).expect("site");
        let empty = apvm_sites::Group::new("none", Vec::new());
        sites.add_group(empty).expect("group");
    });
    let targets = ["-s", "shop,shop-copy", "-g", "none", "--json"];
    let long = "a".repeat(140_000);
    let write = ["--", "cache", "flush"];
    let too_long = ["--", "option", "get", long.as_str()];
    let confirmed = ["-y", "--", "cache", "flush"];
    let engine = || FakeEngine {
        report: written_twice(),
        calls: Calls::default(),
    };
    let documents = [
        // No terminal, declined, a refused argument.
        ("notices", &write[..], None),
        ("notices", &write, Some(false)),
        ("notices", &too_long, None),
        // Run, with and without a question.
        ("warnings", &write, Some(true)),
        ("warnings", &confirmed, None),
    ]
    .map(|(list, command, answer)| {
        let args = [&targets, command].concat();
        (list, document_of(&fixture, &args, engine(), answer))
    });
    let args = [&targets, &confirmed[..]].concat();
    let failed = document_of(&fixture, &args, RefusingEngine, None);
    for (list, (document, err)) in documents.into_iter().chain([("notices", failed)]) {
        let other = ["notices", "warnings"].into_iter().find(|key| *key != list);
        assert_eq!(target_messages(&document, other.unwrap()).len(), 0);
        let messages = target_messages(&document, list);
        assert_eq!(messages.len(), 2, "{document}");
        for message in messages {
            assert_eq!(err.matches(message).count(), 1, "{document}\n{err}");
        }
    }
}

#[test]
fn every_document_of_a_newer_inventory_holds_its_notice() {
    let fixture = Fixture::new();
    let text = std::fs::read_to_string(&fixture.inventory).expect("inventory");
    let newer = text.replacen("\"version\": 1", "\"version\": 9", 1);
    assert_ne!(newer, text);
    std::fs::write(&fixture.inventory, newer).expect("write");
    let args = ["-g", "qa", "--json", "--", "cache", "flush"];
    for answer in [None, Some(false), Some(true)] {
        let engine = FakeEngine {
            report: written(),
            calls: Calls::default(),
        };
        let (document, _) = document_of(&fixture, &args, engine, answer);
        assert_eq!(
            document["notices"][0]["kind"], "inventory_read_only",
            "{document}"
        );
    }
}

#[test]
fn json_holds_where_to_look_for_each_site_that_did_not_run() {
    let fixture = Fixture::new();
    let args = ["-g", "qa", "--json", "--", "plugin", "list"];
    let engine = |sites| FakeEngine {
        report: report(sites),
        calls: Calls::default(),
    };
    let sites = vec![ran_ok("shop"), not_run("blog", Code::SshUnreachable)];
    let (document, _) = document_of(&fixture, &args, engine(sites), None);
    assert_eq!(
        document["notices"],
        serde_json::json!([{"kind": "hint", "message": "diagnose: apvm site test blog"}])
    );
    // One site: `main` prints the failure with the same line.
    let one = ["-s", "blog", "--json", "--", "plugin", "list"];
    let sites = vec![not_run("blog", Code::SiteLocked)];
    let (document, _) = document_of(&fixture, &one, engine(sites), None);
    let log = document["log"].as_str().expect("a log");
    assert_eq!(
        document["notices"],
        serde_json::json!([
            {"kind": "hint", "message": format!("diagnose: see the run log {log}")}
        ])
    );
    let sites = vec![ran_ok("shop"), ran("blog", 1, b"", b"")];
    let (document, _) = document_of(&fixture, &args, engine(sites), None);
    assert!(document.get("notices").is_none(), "{document}");
}

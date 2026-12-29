//! The lifecycle flow end to end over a fake [`Engine`] and a recording
//! console: the confirmation matrix as the user meets it (dry run, `-y`,
//! terminal or not, declined), what is printed where (text, `--json`, the
//! OPcache note), the exit decisions, and the `--json` documents' shape.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use apvm_sites::inventory::io;
use apvm_sites::ops::model::{OperationKind, SiteInput};
use apvm_sites::ops::report::{
    ItemReport, ItemWarning, Outcome, SiteError, SiteReport, StepDone, StepFailure,
};
use apvm_sites::wp::probe::{ResolvedWpUser, WpUserSource};
use apvm_sites::{Code, NullReporter, PluginHints, Server, Site};
use serde_json::Value;
use tempfile::TempDir;

use super::text::OPCACHE_NOTE;
use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::remote::tests::block_on;
use crate::commands::wp::args::default_jobs;
use crate::commands::wp::lifecycle::fixtures::*;

/// What the fake engine was asked, in order.
type Calls = Rc<RefCell<Vec<&'static str>>>;

/// An [`Engine`] that returns a canned plan and report.
struct FakeEngine {
    /// The plan `plan` returns.
    plan: BatchPlan<Unbound>,
    /// The report `apply` returns.
    report: Report,
    /// What was asked.
    calls: Calls,
}

impl Engine for FakeEngine {
    async fn plan(
        &self,
        _request: OperationRequest,
        _options: PlanOptions,
        _targets: &Targets,
        _reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        self.calls.borrow_mut().push("plan");
        Ok(self.plan.clone())
    }

    async fn bind(
        &self,
        plan: BatchPlan<Unbound>,
        _note: Note<'_>,
    ) -> Result<BatchPlan<Bound>, Failure> {
        self.calls.borrow_mut().push("bind");
        Ok(plan.bind(Vec::new())?)
    }

    async fn apply(&self, _plan: BatchPlan<Bound>, _reporter: &dyn SiteReporter) -> Report {
        self.calls.borrow_mut().push("apply");
        self.report.clone()
    }
}

/// An inventory file with sites `shop` and `blog`, and a log directory.
struct Fixture {
    /// Keeps the directory alive.
    _dir: TempDir,
    /// The inventory file.
    inventory: PathBuf,
    /// The run-log directory (made by the first run log).
    logs: PathBuf,
    /// The hints.
    hints: PluginHints,
}

impl Fixture {
    /// The fixture.
    fn new() -> Self {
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
        io::save(&inventory, &sites).expect("save");
        let logs = dir.path().join("logs");
        Self {
            _dir: dir,
            inventory,
            logs,
            hints: hints(),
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

/// `--dry-run`, `-y`, `--json` as given.
fn run_args(dry_run: bool, yes: bool, json: bool) -> RunArgs {
    RunArgs {
        dry_run,
        yes,
        json,
        jobs: default_jobs(),
        lock_wait: apvm_sites::ops::lock::DEFAULT_LOCK_WAIT,
    }
}

/// The library's locations, as flags.
const FLAGS: &FlagMap = &[("project", "--project")];

/// What a run printed and returned.
struct Ran {
    /// Its result.
    result: Result<(), Failure>,
    /// The recorded console.
    console: Recorder,
    /// What the engine was asked.
    calls: Vec<&'static str>,
    /// The last line of its run log, without the time (empty: no line).
    log_end: String,
}

/// The last line of the one run log in `dir`, without its time.
fn log_end(dir: &Path) -> String {
    let entry = std::fs::read_dir(dir).ok().and_then(|mut logs| logs.next());
    let log = entry.map(|log| std::fs::read_to_string(log.expect("entry").path()).expect("log"));
    let last = log.as_deref().and_then(|log| log.lines().last());
    let text = last.and_then(|line| line.split_once(' '));
    text.map_or_else(String::new, |(_, text)| text.to_string())
}

/// Run `request` (planned on `sites`, reported as `report`) on `shop`
/// with `run`, the terminal answering `answer` (`None`: no terminal).
fn run_with(
    request: OperationRequest,
    sites: &[SiteInput],
    report: Report,
    run: RunArgs,
    answer: Option<bool>,
) -> Ran {
    let fixture = Fixture::new();
    let calls = Calls::default();
    let engine = FakeEngine {
        plan: plan_of(request.clone(), sites),
        report,
        calls: Rc::clone(&calls),
    };
    let job = Job {
        request,
        options: PlanOptions::default(),
        targets: Targets::new().with_sites(["shop"]),
        run,
        flags: FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let result = console.run(answer, |console| {
        block_on(super::run(job, &context, console, &NullReporter, |_| {
            engine
        }))
    });
    let calls = calls.borrow().clone();
    Ran {
        result,
        console,
        calls,
        log_end: log_end(&fixture.logs),
    }
}

/// `shop`: pro inactive next to an active free.
fn shop() -> Vec<SiteInput> {
    vec![site_with_pro("shop", &backwpup("inactive"), "pro-de")]
}

/// `shop`, its item `slug` ending as `outcome`, files changed or not.
fn report_of(kind: OperationKind, slug_text: &str, outcome: Outcome, files: bool) -> Report {
    let mut item = ItemReport::new(slug(slug_text), outcome);
    if outcome == Outcome::Done {
        item.steps_done = vec![StepDone::new(0, "wp plugin deactivate backwpup")];
    } else {
        item.code = Some(Code::WpCommandFailed);
    }
    let mut site = SiteReport::new("shop");
    site.items = vec![item];
    site.files_changed = files;
    Report::new(kind, vec![site])
}

/// A switch: `activate backwpup-pro` (asks first).
fn switch() -> (OperationRequest, Report) {
    let report = report_of(
        OperationKind::Activate,
        "backwpup-pro",
        Outcome::Done,
        false,
    );
    (activate(&["backwpup-pro"]), report)
}

#[test]
fn a_dry_run_prints_the_plan_and_never_asks_or_applies() {
    let (request, report) = switch();
    for yes in [false, true] {
        let ran = run_with(
            request.clone(),
            &shop(),
            report.clone(),
            run_args(true, yes, false),
            None,
        );
        assert!(ran.result.is_ok(), "{:?}", ran.result);
        assert_eq!(ran.calls, ["plan"]);
        assert!(ran.console.asked.is_empty());
        assert!(
            ran.console.out.starts_with("Sites\n"),
            "{}",
            ran.console.out
        );
        assert!(
            ran.console
                .out
                .contains("switch off backwpup → activate → boot check")
        );
        assert!(!ran.console.out.contains("Results"));
    }
}

#[test]
fn a_text_dry_run_ends_saying_nothing_changed_and_what_applying_asks() {
    let (request, report) = switch();
    let ran = run_with(request, &shop(), report, run_args(true, false, false), None);
    assert!(
        ran.console.out.ends_with(
            "Dry run: nothing changed (applying asks: switches an active sibling off).\n"
        ),
        "{}",
        ran.console.out
    );
    // Nothing would ask: no parenthesis.
    let rows = [("akismet/akismet.php", "active", "5.3")];
    let report = report_of(OperationKind::Deactivate, "akismet", Outcome::Done, false);
    let ran = run_with(
        deactivate(&["akismet"]),
        &[site("shop", &rows)],
        report,
        run_args(true, false, false),
        None,
    );
    assert!(ran.console.out.ends_with("\nDry run: nothing changed.\n"));
    // With --json, stdout is the document alone.
    let (request, report) = switch();
    let ran = run_with(request, &shop(), report, run_args(true, false, true), None);
    assert!(!ran.console.out.contains("Dry run:"));
    assert!(!ran.console.err.contains("Dry run:"));
}

#[test]
fn a_dry_run_with_a_blocked_item_exits_1_after_the_plan() {
    let report = report_of(OperationKind::Activate, "missing", Outcome::Blocked, false);
    let ran = run_with(
        activate(&["missing"]),
        &shop(),
        report,
        run_args(true, false, false),
        None,
    );
    let failure = ran.result.expect_err("blocked");
    assert!(matches!(failure, Failure::NotDone { .. }), "{failure:?}");
    assert_eq!((failure.exit_code(), failure.code()), (1, "not_installed"));
    assert_eq!(failure.to_string(), "dry run: 1 of 1 item blocked");
    assert!(
        ran.console
            .out
            .contains("blocked: not installed (not_installed)")
    );
    assert!(ran.console.out.ends_with("Dry run: nothing changed.\n"));
    // The report is the output: with --json no error document follows it.
    let mut json = Recorder::new();
    json.run(None, |console| {
        crate::commands::inventory::print_json_failure(&Err(failure), true, console)
    });
    assert_eq!(json.out, "");
}

#[test]
fn a_confirmation_without_a_terminal_is_refused_before_anything_changes() {
    let (request, report) = switch();
    let ran = run_with(
        request,
        &shop(),
        report,
        run_args(false, false, false),
        None,
    );
    let failure = ran.result.expect_err("refused");
    assert!(
        matches!(failure, Failure::ConfirmationRequired(_)),
        "{failure:?}"
    );
    assert_eq!(
        (failure.exit_code(), failure.code()),
        (1, "confirmation_required")
    );
    assert!(
        failure.to_string().contains("pass -y to apply it"),
        "{failure}"
    );
    assert_eq!(ran.calls, ["plan"], "never bound or applied");
    assert_eq!(
        ran.console.asked,
        ["Apply 1 change on 1 site (switches an active sibling off)? [y/N]"]
    );
    // The plan was shown first, so the refusal can be understood.
    assert!(ran.console.out.contains("switch off backwpup"));
}

#[test]
fn a_declined_confirmation_changes_nothing_and_exits_0() {
    let (request, report) = switch();
    let ran = run_with(
        request,
        &shop(),
        report,
        run_args(false, false, false),
        Some(false),
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan"]);
    assert_eq!(ran.console.asked.len(), 1);
    assert!(ran.console.out.ends_with("Aborted. Nothing changed.\n"));
    assert!(!ran.console.out.contains("Results"));
}

#[test]
fn the_run_log_ends_with_how_a_run_ended_before_its_apply() {
    for (dry_run, answer, end) in [
        (true, None, "dry run: nothing changed"),
        (false, Some(false), "declined: nothing changed"),
        (false, None, "failed: confirmation_required: "),
        (false, Some(true), ""),
    ] {
        for json in [false, true] {
            let (request, report) = switch();
            let run = run_args(dry_run, false, json);
            let ran = run_with(request, &shop(), report, run, answer);
            assert!(ran.log_end.starts_with(end), "{end}: {}", ran.log_end);
            assert_eq!(ran.log_end.is_empty(), end.is_empty(), "{}", ran.log_end);
        }
    }
    // Declined once the packages were ready.
    let ran = run_rebound(run_args(false, false, false), Some(false));
    assert_eq!(ran.log_end, "declined: nothing changed");
}

#[test]
fn a_confirmed_or_yes_run_applies_and_reports() {
    let (request, report) = switch();
    for (yes, answer, questions) in [(false, Some(true), 1), (true, None, 0)] {
        let ran = run_with(
            request.clone(),
            &shop(),
            report.clone(),
            run_args(false, yes, false),
            answer,
        );
        assert!(ran.result.is_ok(), "{:?}", ran.result);
        assert_eq!(ran.calls, ["plan", "bind", "apply"]);
        assert_eq!(ran.console.asked.len(), questions);
        let out = &ran.console.out;
        assert!(
            out.contains("\nResults\n  ✓ shop  backwpup-pro  done  backwpup switched off\n"),
            "{out}"
        );
        assert!(out.contains("1 done. Log: "), "{out}");
        assert!(!out.contains("OPcache"), "no file changed");
    }
}

#[test]
fn a_plan_that_needs_no_confirmation_is_applied_without_asking() {
    let rows = [("akismet/akismet.php", "active", "5.3")];
    let report = report_of(OperationKind::Deactivate, "akismet", Outcome::Done, false);
    let ran = run_with(
        deactivate(&["akismet"]),
        &[site("shop", &rows)],
        report,
        run_args(false, false, false),
        None,
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(ran.console.asked.is_empty());
    assert_eq!(ran.calls, ["plan", "bind", "apply"]);
}

#[test]
fn the_opcache_note_follows_a_run_that_changed_files_once() {
    let rows = [("akismet/akismet.php", "inactive", "5.3")];
    let report = report_of(OperationKind::Delete, "akismet", Outcome::Done, true);
    let ran = run_with(
        delete(&["akismet"]),
        &[site("shop", &rows)],
        report.clone(),
        run_args(false, true, false),
        None,
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.console.out.matches(OPCACHE_NOTE).count(), 1);
    assert!(ran.console.out.ends_with(OPCACHE_NOTE), "last");
    // --json: a hint in the document, and like its other hints not on stderr.
    let json = ran_json(delete(&["akismet"]), &[site("shop", &rows)], report);
    assert!(!json.console.err.contains("OPcache"));
    let document = document_of(&json);
    assert_eq!(document["files_changed"], true);
    assert_eq!(
        document["notices"],
        serde_json::json!([{"kind": "hint", "message": OPCACHE_NOTE.trim_end()}])
    );
}

#[test]
fn json_has_the_opcache_note_exactly_when_the_text_does() {
    let two_sites = || {
        let mut report = report_of(OperationKind::Delete, "akismet", Outcome::Done, true);
        let mut blog = report.sites[0].clone();
        blog.site = "blog".into();
        report.sites.push(blog);
        report
    };
    let of_one = |outcome, files| report_of(OperationKind::Delete, "akismet", outcome, files);
    let rows = [("akismet/akismet.php", "inactive", "5.3")];
    let hint = serde_json::json!({"kind": "hint", "message": OPCACHE_NOTE.trim_end()});
    for (dry_run, report, notes) in [
        (false, of_one(Outcome::Done, true), 1),
        (false, of_one(Outcome::Failed, true), 1),
        (false, of_one(Outcome::Failed, false), 0),
        (false, of_one(Outcome::Done, false), 0),
        (false, two_sites(), 1),
        (true, of_one(Outcome::Done, true), 0),
    ] {
        let run = |json| {
            run_with(
                delete(&["akismet"]),
                &[site("shop", &rows)],
                report.clone(),
                run_args(dry_run, true, json),
                None,
            )
        };
        let case = format!("dry run {dry_run}: {report:?}");
        let text = run(false).console.out;
        assert_eq!(text.matches(OPCACHE_NOTE).count(), notes, "{case}");
        let document = document_of(&run(true));
        let notices = document["notices"].as_array().cloned().unwrap_or_default();
        let hints = notices.iter().filter(|note| **note == hint);
        assert_eq!(hints.count(), notes, "{case}");
    }
}

/// Run `request` with `-y --json`.
fn ran_json(request: OperationRequest, sites: &[SiteInput], report: Report) -> Ran {
    run_with(request, sites, report, run_args(false, true, true), None)
}

#[test]
fn a_run_with_an_item_not_done_exits_1_after_its_report() {
    let rows = [("akismet/akismet.php", "inactive", "5.3")];
    let report = report_of(OperationKind::Delete, "akismet", Outcome::Failed, true);
    let ran = run_with(
        delete(&["akismet"]),
        &[site("shop", &rows)],
        report,
        run_args(false, true, false),
        None,
    );
    let failure = ran.result.expect_err("not done");
    assert_eq!(
        (failure.exit_code(), failure.code()),
        (1, "wp_command_failed")
    );
    assert_eq!(failure.to_string(), "1 of 1 item not done");
    assert!(
        ran.console
            .out
            .contains("✗ shop  akismet  failed  wp_command_failed")
    );
    // A failed delete may have changed files: the note still follows.
    assert!(ran.console.out.ends_with(OPCACHE_NOTE));
}

#[test]
fn json_keeps_stdout_to_one_document_and_asks_on_stderr() {
    let (request, report) = switch();
    let ran = run_with(
        request,
        &shop(),
        report,
        run_args(false, false, true),
        Some(true),
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    // The plan the person confirms is on stderr, with the question.
    assert!(ran.console.err.contains("switch off backwpup → activate"));
    assert_eq!(ran.console.asked.len(), 1);
    let document: Value = serde_json::from_str(&ran.console.out).expect("one JSON document");
    assert_eq!(document["schema"], 1);
    assert_eq!(document["operation"], "activate");
    assert_eq!(document["dry_run"], false);
    assert_eq!(document["ok"], true);
    assert_eq!(document["files_changed"], false);
    let site = &document["sites"][0];
    assert_eq!(site["site"], "shop");
    assert_eq!(site["ok"], true);
    assert_eq!(site["error"], Value::Null);
    let item = &site["items"][0];
    assert_eq!(item["plugin"], "backwpup-pro");
    assert_eq!(item["outcome"], "done");
    assert_eq!(item["code"], Value::Null);
    assert_eq!(
        item["steps_done"],
        serde_json::json!([{
            "step": 0,
            "action": "switch_off",
            "plugin": "backwpup",
            "command": "wp plugin deactivate backwpup"
        }])
    );
    assert_eq!(item["failure"], Value::Null);
    assert_eq!(item["switched_off"], Value::Array(Vec::new()));
    // The plan's note on the switch, as the dry run showed it.
    assert_eq!(item["notes"][0]["kind"], "switch");
    assert_eq!(item["warnings"], Value::Array(Vec::new()));
    assert_eq!(site["warnings"], Value::Array(Vec::new()));
    assert_eq!(site["wp_user"], Value::Null, "the fake report names none");
}

#[test]
fn a_declined_json_run_prints_the_aborted_document() {
    let (request, report) = switch();
    let declined = run_with(
        request,
        &shop(),
        report,
        run_args(false, false, true),
        Some(false),
    );
    assert!(declined.result.is_ok(), "exit 0");
    assert_eq!(declined.calls, ["plan"]);
    let document: Value = serde_json::from_str(&declined.console.out).expect("one JSON document");
    assert_eq!(
        document,
        serde_json::json!({
            "schema": 1,
            "operation": "activate",
            "dry_run": false,
            "aborted": true,
            "ok": true
        })
    );
    // The person still reads the notice, on stderr.
    assert!(
        declined
            .console
            .err
            .ends_with("Aborted. Nothing changed.\n")
    );
}

#[test]
fn a_json_dry_run_prints_the_plan_document() {
    let (request, report) = switch();
    let ran = run_with(request, &shop(), report, run_args(true, false, true), None);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan"]);
    let document: Value = serde_json::from_str(&ran.console.out).expect("one JSON document");
    assert_eq!(document["schema"], 1);
    assert_eq!(document["operation"], "activate");
    assert_eq!(document["dry_run"], true);
    assert_eq!(document["ok"], true);
    assert_eq!(document["confirmation"], serde_json::json!(["switch"]));
    assert_eq!(document["failed"], Value::Array(Vec::new()));
    assert!(
        document["log"]
            .as_str()
            .is_some_and(|log| log.ends_with("-activate.log"))
    );
    let site = &document["sites"][0];
    assert_eq!(site["site"], "shop");
    // A plan the manager did not make has no user (the manager's plan
    // names it, see `the_wordpress_user_reads_as_in_site_test`).
    assert_eq!(site["wp_user"], Value::Null);
    let item = &site["items"][0];
    assert_eq!(item["plugin"], "backwpup-pro");
    assert_eq!(
        item["now"],
        serde_json::json!({"status": "inactive", "version": "5.7.7", "variant": "pro-de", "variant_known": true})
    );
    assert_eq!(item["disposition"], "act");
    let steps: Vec<&str> = item["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter_map(|step| step["action"].as_str())
        .collect();
    assert_eq!(steps, ["switch_off", "activate", "boot_check"]);
    assert_eq!(item["steps"][0]["plugin"], "backwpup");
    assert_eq!(item["steps"][0]["network"], false);
    assert_eq!(item["steps"][0]["text"], "switch off backwpup");
    assert_eq!(item["notes"][0]["kind"], "switch");
}

#[test]
fn the_json_plan_names_users_blocks_failures_and_warnings() {
    let [free, pro] = backwpup("inactive");
    let plan = plan_of(
        activate(&["missing", "backwpup-pro"]),
        &[site_with_pro("shop", &[free, pro], "pro-en")],
    );
    let users = Users::from([("shop".to_string(), SiteUser::Missing)]);
    let failed = [apvm_sites::ops::report::SiteFailure::new(
        "blog",
        apvm_sites::ops::report::SiteError::new(Code::SshTimeout, "late"),
    )];
    let parts = PlanParts {
        failed: &failed,
        ..PlanParts::of(&plan)
    };
    let text = json::plan_json(
        OperationKind::Activate,
        parts,
        &users,
        None,
        (&[], &[]),
        None,
    )
    .expect("a document");
    let document: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(document["ok"], false);
    assert_eq!(document["confirmation"], Value::Null);
    assert_eq!(document["log"], Value::Null);
    assert_eq!(
        document["failed"],
        serde_json::json!([{"site": "blog", "code": "ssh_timeout", "message": "late"}])
    );
    let item = &document["sites"][0]["items"][0];
    assert_eq!(item["disposition"], "blocked");
    assert_eq!(item["code"], "not_installed");
    assert_eq!(item["message"], "not installed");
    assert_eq!(item["now"]["status"], "absent");
    assert_eq!(item["steps"], Value::Array(Vec::new()));
}

/// The index of `site`'s first step whose action is `kind` on `plugin`.
fn step_index(plan: &BatchPlan<Unbound>, site: &str, kind: &str, plugin: &str) -> usize {
    let site = plan.sites().iter().find(|s| s.site == site).expect("site");
    site.steps
        .iter()
        .position(|step| {
            words::action_kind(&step.action) == kind && step.action.slug().as_str() == plugin
        })
        .expect("step")
}

#[test]
fn the_json_result_carries_plan_notes_warnings_steps_and_the_acting_user() {
    // `shop`: the pro switch (a note) and akismet, which requires an
    // absent plugin (a site warning).
    let [free, pro] = backwpup("inactive");
    let mut shop = site_with_pro(
        "shop",
        &[free, pro, ("akismet/akismet.php", "inactive", "5.3")],
        "pro-de",
    );
    shop.requires.insert(slug("akismet"), vec![slug("jetpack")]);
    let plan = plan_of(activate(&["backwpup-pro", "akismet"]), &[shop]);
    let activate_akismet = step_index(&plan, "shop", "activate", "akismet");
    let mut pro = ItemReport::new(slug("backwpup-pro"), Outcome::Done);
    pro.steps_done = vec![StepDone::new(0, "wp plugin deactivate backwpup")];
    pro.warnings = vec![ItemWarning::BootNotices {
        lines: vec!["Deprecated: x\u{7}".into()],
    }];
    let mut akismet = ItemReport::new(slug("akismet"), Outcome::Failed);
    akismet.code = Some(Code::WpCommandFailed);
    let mut failure = StepFailure::new(activate_akismet, "wp plugin activate akismet");
    failure.exit_code = Some(1);
    akismet.failure = Some(failure);
    // A step the plan does not describe (not expected) still serializes.
    akismet.steps_done = vec![StepDone::new(99, "wp something")];
    let mut site = SiteReport::new("shop");
    site.items = vec![pro, akismet];
    site.warnings = vec![apvm_sites::ops::report::SiteWarning::Lock(
        apvm_sites::ops::lock::LockWarning::Vanished {
            path: "/tmp/apvm-lock-0123456789abcdef".into(),
        },
    )];
    site.wp_user = Some(ResolvedWpUser::new(
        std::num::NonZeroU64::MIN.saturating_add(6),
        Some("ops".into()),
        WpUserSource::Configured,
    ));
    let mut unreached = SiteReport::new("blog");
    unreached.error = Some(apvm_sites::ops::report::SiteError::new(
        Code::SshTimeout,
        "late",
    ));
    let report = Report::new(OperationKind::Activate, vec![site, unreached]);
    let text = json::result_json(&report, &PlanRecord::of(&plan), (&[], &[]), None).expect("JSON");
    let document: Value = serde_json::from_str(&text).expect("JSON");
    let shop = &document["sites"][0];
    assert_eq!(
        shop["wp_user"],
        serde_json::json!({"id": 7, "login": "ops", "source": "configured"})
    );
    assert_eq!(
        shop["warnings"],
        serde_json::json!([{
            "kind": "missing_dependency",
            "message": "akismet requires jetpack, which is neither active nor activated by \
                        this run: WordPress may refuse the activation"
        }, {
            "kind": "lock_vanished",
            "message": "the site lock '/tmp/apvm-lock-0123456789abcdef' was gone before its \
                        release"
        }])
    );
    let pro = &shop["items"][0];
    assert_eq!(pro["notes"][0]["kind"], "switch");
    assert_eq!(
        pro["warnings"],
        serde_json::json!([{
            "kind": "boot_notices",
            "message": "PHP printed notices while booting: Deprecated: x\\u{7}"
        }])
    );
    let akismet = &shop["items"][1];
    assert_eq!(akismet["notes"], Value::Array(Vec::new()));
    assert_eq!(
        akismet["failure"],
        serde_json::json!({
            "step": activate_akismet,
            "action": "activate",
            "plugin": "akismet",
            "command": "wp plugin activate akismet",
            "exit_code": 1,
            "stderr": null,
            "observed": null
        })
    );
    assert_eq!(
        akismet["steps_done"],
        serde_json::json!([{"step": 99, "action": null, "plugin": null, "command": "wp something"}])
    );
    // A site that was not planned: no user, no warnings, its error.
    let blog = &document["sites"][1];
    assert_eq!(blog["wp_user"], Value::Null);
    assert_eq!(blog["warnings"], Value::Array(Vec::new()));
    assert_eq!(
        blog["error"],
        serde_json::json!({"code": "ssh_timeout", "message": "late"})
    );
    assert_eq!(document["warnings"], Value::Array(Vec::new()));
    assert_eq!(document["ok"], false);
}

#[test]
fn unknown_targets_are_refused_before_the_engine_is_made() {
    let fixture = Fixture::new();
    let made = RefCell::new(false);
    let job = Job {
        request: deactivate(&["akismet"]),
        options: PlanOptions::default(),
        targets: Targets::new().with_sites(["nope"]),
        run: run_args(false, true, false),
        flags: FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let result = console.run(None, |console| {
        block_on(super::run(job, &context, console, &NullReporter, |_| {
            *made.borrow_mut() = true;
            FakeEngine {
                plan: plan_of(deactivate(&["akismet"]), &[]),
                report: Report::new(OperationKind::Deactivate, Vec::new()),
                calls: Calls::default(),
            }
        }))
    });
    let failure = result.expect_err("refused");
    assert_eq!((failure.exit_code(), failure.code()), (1, "invalid_input"));
    assert!(failure.to_string().contains("--site"), "{failure}");
    assert!(!*made.borrow(), "no engine, no connection");
    assert!(!fixture.logs.exists(), "no run log either");
}

#[test]
fn a_request_no_site_can_satisfy_is_refused_before_the_engine_or_log() {
    let fixture = Fixture::new();
    let made = RefCell::new(false);
    let job = Job {
        request: OperationRequest::Deactivate {
            plugins: apvm_sites::ops::model::PluginSelection::Project("nope".into()),
            no_load: false,
        },
        options: PlanOptions::default(),
        targets: Targets::new().with_sites(["shop"]),
        run: run_args(false, true, false),
        flags: FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let result = console.run(None, |console| {
        block_on(super::run(job, &context, console, &NullReporter, |_| {
            *made.borrow_mut() = true;
            FakeEngine {
                plan: plan_of(deactivate(&["akismet"]), &[]),
                report: Report::new(OperationKind::Deactivate, Vec::new()),
                calls: Calls::default(),
            }
        }))
    });
    let failure = result.expect_err("refused");
    assert_eq!((failure.exit_code(), failure.code()), (1, "invalid_input"));
    assert!(
        failure
            .to_string()
            .contains("--project: unknown apvm project 'nope'"),
        "{failure}"
    );
    assert!(!*made.borrow(), "no engine, no connection");
    assert!(!fixture.logs.exists(), "no run log either");
}

#[test]
fn the_real_engine_and_terminal_refuse_unknown_sites_without_connecting() {
    let fixture = Fixture::new();
    let context = fixture.context();
    let control = fixture.logs.join("mux");
    let inventory = io::load(&fixture.inventory).expect("load");
    let engine = ManagerEngine::new(
        inventory,
        &context,
        &control,
        default_jobs(),
        apvm_sites::ops::lock::DEFAULT_LOCK_WAIT,
    );
    // The manager resolves targets before it connects.
    let unknown = Targets::new().with_sites(["nope"]);
    let planned = block_on(engine.plan(
        deactivate(&["akismet"]),
        PlanOptions::default(),
        &unknown,
        &NullReporter,
    ));
    assert!(planned.is_err(), "unknown site");
    // A plan without package sources binds as is.
    let plan = plan_of(deactivate(&["akismet"]), &[]);
    let bound = block_on(engine.bind(plan, &|_| ())).expect("bound");
    assert!(bound.sites().is_empty());
    // The terminal entry point refuses before any engine or log exists.
    let job = Job {
        request: deactivate(&["akismet"]),
        options: PlanOptions::default(),
        targets: unknown,
        run: run_args(false, true, false),
        flags: FLAGS,
    };
    let failure = block_on(execute(job, &context, &control)).expect_err("refused");
    assert_eq!(failure.exit_code(), 1);
    assert!(!fixture.logs.exists(), "nothing started");
}

/// An [`Engine`] whose binding changes the plan (as a built package's
/// headers can, plan P8.6): `plan` returns `plan`, `bind` returns `bound`.
struct RebindEngine {
    /// The plan `plan` returns.
    plan: BatchPlan<Unbound>,
    /// The plan `bind` returns.
    bound: BatchPlan<Bound>,
    /// What was asked.
    calls: Calls,
}

impl Engine for RebindEngine {
    async fn plan(
        &self,
        _request: OperationRequest,
        _options: PlanOptions,
        _targets: &Targets,
        _reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        self.calls.borrow_mut().push("plan");
        Ok(self.plan.clone())
    }

    async fn bind(
        &self,
        _plan: BatchPlan<Unbound>,
        _note: Note<'_>,
    ) -> Result<BatchPlan<Bound>, Failure> {
        self.calls.borrow_mut().push("bind");
        Ok(self.bound.clone())
    }

    async fn apply(&self, _plan: BatchPlan<Bound>, _reporter: &dyn SiteReporter) -> Report {
        self.calls.borrow_mut().push("apply");
        report_of(OperationKind::Uninstall, "akismet", Outcome::Done, true)
    }
}

/// Run a plan that asks nothing (deactivate `akismet`) whose binding adds
/// a reason (it binds to uninstalling it), with `run` and `answer`.
fn run_rebound(run: RunArgs, answer: Option<bool>) -> Ran {
    let rows = [("akismet/akismet.php", "active", "5.3")];
    let sites = [site("shop", &rows)];
    let fixture = Fixture::new();
    let calls = Calls::default();
    let engine = RebindEngine {
        plan: plan_of(deactivate(&["akismet"]), &sites),
        bound: plan_of(uninstall(&["akismet"]), &sites)
            .bind(Vec::new())
            .expect("bound"),
        calls: Rc::clone(&calls),
    };
    let job = Job {
        request: deactivate(&["akismet"]),
        options: PlanOptions::default(),
        targets: Targets::new().with_sites(["shop"]),
        run,
        flags: FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let result = console.run(answer, |console| {
        block_on(super::run(job, &context, console, &NullReporter, |_| {
            engine
        }))
    });
    let calls = calls.borrow().clone();
    Ran {
        result,
        console,
        calls,
        log_end: log_end(&fixture.logs),
    }
}

#[test]
fn a_reason_binding_adds_is_asked_again_and_without_a_terminal_refused() {
    const QUESTION: &str = "Apply 1 change on 1 site (removes plugin data and files)? [y/N]";
    // Confirmed on the terminal: the changed plan is shown, then applied.
    let ran = run_rebound(run_args(false, false, false), Some(true));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "bind", "apply"]);
    assert_eq!(ran.console.asked, [QUESTION]);
    let out = &ran.console.out;
    assert!(
        out.contains(
            "\nThe plan changed once its packages were ready (removes plugin data and files):\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("deactivate → check/repair ownership → uninstall"),
        "{out}"
    );
    // Declined: nothing applied.
    let ran = run_rebound(run_args(false, false, false), Some(false));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "bind"]);
    assert!(ran.console.out.ends_with("Aborted. Nothing changed.\n"));
    // No terminal: refused after the binding, before applying.
    let ran = run_rebound(run_args(false, false, false), None);
    let failure = ran.result.expect_err("refused");
    assert_eq!(failure.code(), "confirmation_required");
    assert_eq!(ran.calls, ["plan", "bind"]);
    // -y: applied without asking.
    let ran = run_rebound(run_args(false, true, false), None);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(ran.console.asked.is_empty());
    assert_eq!(ran.calls, ["plan", "bind", "apply"]);
    // --json: the changed plan goes to stderr with the question; stdout is
    // the result document alone.
    let ran = run_rebound(run_args(false, false, true), Some(true));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(
        ran.console.err.contains("The plan changed once"),
        "{}",
        ran.console.err
    );
    let document: Value = serde_json::from_str(&ran.console.out).expect("one JSON document");
    assert_eq!(document["operation"], "uninstall");
}

#[test]
fn a_json_result_says_what_each_plugin_was_before() {
    let [free, pro] = backwpup("active");
    let shop = site_with_pro("shop", &[free, pro], "pro-de");
    let plan = plan_of(deactivate(&["backwpup", "akismet"]), &[shop]);
    let mut site = SiteReport::new("shop");
    // `hello` is no item of the plan (not expected).
    site.items = ["backwpup", "akismet", "hello"]
        .map(|name| ItemReport::new(slug(name), Outcome::NoOp))
        .into();
    let report = Report::new(OperationKind::Deactivate, vec![site]);
    let text = json::result_json(&report, &PlanRecord::of(&plan), (&[], &[]), None).expect("JSON");
    let document: Value = serde_json::from_str(&text).expect("JSON");
    let items = &document["sites"][0]["items"];
    let planned = json::plan_json(
        OperationKind::Deactivate,
        PlanParts::of(&plan),
        &users_of(&plan),
        None,
        (&[], &[]),
        None,
    )
    .expect("JSON");
    let planned: Value = serde_json::from_str(&planned).expect("JSON");
    assert_eq!(items[0]["before"]["status"], "active");
    assert_eq!(items[1]["before"]["status"], "absent");
    for index in [0, 1] {
        let now = &planned["sites"][0]["items"][index]["now"];
        assert_eq!(&items[index]["before"], now);
    }
    assert_eq!(items[2]["before"], Value::Null);
}

#[test]
fn json_items_carry_their_ownership_report_only_when_they_have_one() {
    use crate::commands::wp::ownership::render::{self, tests::report};
    let owned = report(1);
    let mut checked = ItemReport::new(slug("akismet"), Outcome::Failed);
    checked.code = Some(Code::OwnershipUnfixable);
    checked.ownership = Some(owned.clone());
    let mut site = SiteReport::new("shop");
    site.items = vec![checked, ItemReport::new(slug("hello"), Outcome::NoOp)];
    let report = Report::new(OperationKind::Ownership, vec![site]);
    let text = json::result_json(&report, &PlanRecord::default(), (&[], &[]), None).expect("JSON");
    let document: Value = serde_json::from_str(&text).expect("JSON");
    let items = &document["sites"][0]["items"];
    assert_eq!(
        items[0]["ownership"],
        serde_json::to_value(render::json(&owned)).expect("JSON")
    );
    assert_eq!(items[0]["ownership"]["commands"][0], owned.commands[0]);
    assert!(items[1].get("ownership").is_none(), "{document}");
    assert_eq!(document["operation"], "ownership");
}

#[test]
fn run_notes_open_the_run_log_and_join_the_json_warnings() {
    let fixture = Fixture::new();
    let (request, report) = switch();
    for dry_run in [true, false] {
        let engine = FakeEngine {
            plan: plan_of(request.clone(), &shop()),
            report: report.clone(),
            calls: Calls::default(),
        };
        let job = Job {
            request: request.clone(),
            options: PlanOptions::default(),
            targets: Targets::new().with_sites(["shop"]),
            run: run_args(dry_run, true, true),
            flags: FLAGS,
        };
        let notes = RunNotes {
            warnings: vec![RunWarning {
                kind: "package_symlinks",
                file: Some("/z/a.zip".into()),
                message: "entries stored as symbolic links".into(),
            }],
            log: vec!["package 1: --zip /z/a.zip slug a".into()],
        };
        let mut console = Recorder::new();
        let context = fixture.context();
        let result = console.run(None, |console| {
            block_on(super::run_with(
                job,
                &notes,
                &context,
                console,
                &NullReporter,
                |_| engine,
            ))
        });
        assert!(result.is_ok(), "{result:?}");
        let document: Value = serde_json::from_str(&console.out).expect("one JSON document");
        let warnings = document["warnings"].as_array().expect("warnings");
        let last = warnings.last().expect("the run's warning");
        assert_eq!(last["kind"], "package_symlinks", "{document}");
        assert_eq!(last["file"], "/z/a.zip", "{document}");
        assert_eq!(last["message"], "entries stored as symbolic links");
        // Other warnings carry no `file` (additive field).
        assert!(
            warnings
                .iter()
                .rev()
                .skip(1)
                .all(|w| w.get("file").is_none())
        );
    }
    let logs: Vec<String> = std::fs::read_dir(&fixture.logs)
        .expect("logs")
        .map(|entry| std::fs::read_to_string(entry.expect("entry").path()).expect("log"))
        .collect();
    assert_eq!(logs.len(), 2, "one log per run");
    for log in logs {
        let first = log.lines().next().expect("a first line");
        assert!(
            first.ends_with(" package 1: --zip /z/a.zip slug a"),
            "{log}"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Notices
// ─────────────────────────────────────────────────────────────────────────────

/// The notes of an install: a package warning and an ignored `--ver`.
fn install_notes() -> RunNotes {
    RunNotes {
        warnings: vec![
            RunWarning {
                kind: "package_symlinks",
                file: Some("/z/a.zip".into()),
                message: "entries stored as symbolic links".into(),
            },
            RunWarning {
                kind: "version_ignored",
                file: None,
                message: "--ver ignored".into(),
            },
        ],
        log: Vec::new(),
    }
}

/// [`install_notes`] as the notices of a document without `warnings`.
fn install_notices() -> Vec<Value> {
    vec![
        serde_json::json!({
            "kind": "package_symlinks",
            "message": "/z/a.zip: entries stored as symbolic links"
        }),
        serde_json::json!({"kind": "version_ignored", "message": "--ver ignored"}),
    ]
}

/// [`run_noted_on`] one site.
fn run_noted(fixture: &Fixture, site: &str, run: RunArgs, answer: Option<bool>) -> Ran {
    let (request, _) = switch();
    let targets = Targets::new().with_sites([site]);
    run_noted_on(fixture, request, targets, run, answer)
}

/// Run `request` (planned and reported as a switch) with [`install_notes`]
/// on `targets` of `fixture`, printing a failure's document as
/// [`execute_with`] does.
fn run_noted_on(
    fixture: &Fixture,
    request: OperationRequest,
    targets: Targets,
    run: RunArgs,
    answer: Option<bool>,
) -> Ran {
    let (switched, report) = switch();
    let calls = Calls::default();
    let engine = FakeEngine {
        plan: plan_of(switched, &shop()),
        report,
        calls: Rc::clone(&calls),
    };
    let job = Job {
        request,
        options: PlanOptions::default(),
        targets,
        run,
        flags: FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let notes = install_notes();
    let result = console.run(answer, |console| {
        let run_it = super::run_with(job, &notes, &context, console, &NullReporter, |_| engine);
        let result = block_on(run_it);
        print_json_failure(&result, run.json, console);
        result
    });
    let calls = calls.borrow().clone();
    Ran {
        result,
        console,
        calls,
        log_end: log_end(&fixture.logs),
    }
}

/// The one document `ran` printed.
fn document_of(ran: &Ran) -> Value {
    serde_json::from_str(&ran.console.out).expect("one JSON document")
}

#[test]
fn a_run_refused_before_its_report_names_its_log_and_warnings_in_the_document() {
    let fixture = Fixture::new();
    let ran = run_noted(&fixture, "shop", run_args(false, false, true), None);
    assert!(ran.result.is_err(), "nobody to ask");
    let log = std::fs::read_dir(&fixture.logs)
        .expect("logs")
        .next()
        .expect("a log")
        .expect("entry")
        .path();
    let document = document_of(&ran);
    assert_eq!(document["error"]["code"], "confirmation_required");
    let run_log = serde_json::json!({"kind": "run_log", "message": log.display().to_string()});
    let expected: Vec<Value> = std::iter::once(run_log).chain(install_notices()).collect();
    assert_eq!(document["notices"], Value::Array(expected));
    // Stderr names the log once, as in text.
    let line = failure_log_line(&log);
    assert_eq!(ran.console.err.matches(&line).count(), 1);
    assert!(ran.console.err.ends_with(&line), "{}", ran.console.err);
    let text = run_noted(&Fixture::new(), "shop", run_args(false, false, false), None);
    assert!(!text.console.err.contains("symbolic links"));
    assert!(!text.console.out.contains("notices"));
}

#[test]
fn a_warning_has_the_raw_file_and_a_notice_the_escaped_one() {
    let odd = RunWarning {
        kind: "package_symlinks",
        file: Some("/z/a\u{1b}[2J.zip".into()),
        message: "links".into(),
    };
    let warnings = (&[][..], std::slice::from_ref(&odd));
    let report = Report::new(OperationKind::Install, Vec::new());
    let text = json::result_json(&report, &PlanRecord::default(), warnings, None).expect("JSON");
    let document: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(document["warnings"][0]["file"], "/z/a\u{1b}[2J.zip");
    let mut console = Recorder::new();
    console.run(None, |console| note_warnings(warnings, console));
    assert_eq!(console.notices[0].message, "/z/a\\u{1b}[2J.zip: links");
}

#[test]
fn a_run_refused_before_its_log_still_holds_its_warnings() {
    let ran = run_noted(&Fixture::new(), "nope", run_args(false, true, true), None);
    assert!(ran.calls.is_empty(), "{:?}", ran.calls);
    let document = document_of(&ran);
    assert_eq!(document["error"]["code"], "invalid_input");
    assert_eq!(document["notices"], Value::Array(install_notices()));
}

#[test]
fn a_declined_run_holds_its_warnings_as_notices() {
    let fixture = Fixture::new();
    let ran = run_noted(&fixture, "shop", run_args(false, false, true), Some(false));
    let document = document_of(&ran);
    assert_eq!(document["aborted"], true);
    assert_eq!(document["notices"], Value::Array(install_notices()));
}

#[test]
fn a_reported_run_holds_its_warnings_once_and_no_notices() {
    for dry_run in [true, false] {
        let fixture = Fixture::new();
        let ran = run_noted(&fixture, "shop", run_args(dry_run, true, true), None);
        let document = document_of(&ran);
        assert!(document.get("notices").is_none(), "{document}");
        let warnings = document["warnings"].as_array().expect("warnings");
        let last = warnings.last().expect("a warning");
        assert_eq!(
            *last,
            serde_json::json!({"kind": "version_ignored", "message": "--ver ignored"})
        );
    }
}

#[test]
fn a_change_without_its_log_says_so_in_the_document() {
    for (yes, applied) in [(true, true), (false, false)] {
        let fixture = Fixture::new();
        std::fs::write(&fixture.logs, "a file, not a directory").expect("file");
        let ran = run_noted(&fixture, "shop", run_args(false, yes, true), None);
        assert_eq!(ran.calls.contains(&"apply"), applied, "the run goes on");
        let document = document_of(&ran);
        let notices = document["notices"].as_array().expect("notices");
        assert_eq!(notices[0]["kind"], "run_log_unavailable", "{document}");
        assert!(
            notices.iter().all(|note| note["kind"] != "run_log"),
            "no log to name: {document}"
        );
        let message = notices[0]["message"].as_str().expect("a message");
        assert_eq!(ran.console.err.matches(message).count(), 1);
    }
}

/// What the empty group `none` of [`with_empty_group`] is warned with.
const EMPTY_GROUP: &str = "group 'none' has no sites";

/// The fixture, plus group `none` without sites.
fn with_empty_group() -> Fixture {
    let fixture = Fixture::new();
    let mut sites = io::load(&fixture.inventory).expect("inventory");
    sites
        .add_group(apvm_sites::Group::new("none", Vec::new()))
        .expect("group");
    io::save(&fixture.inventory, &sites).expect("save");
    fixture
}

/// `-s shop -g none`.
fn shop_and_empty_group() -> Targets {
    Targets::new().with_sites(["shop"]).with_groups(["none"])
}

/// The selection's warning, then [`install_notices`].
fn selection_and_install_notices() -> Vec<Value> {
    let selection = serde_json::json!({"kind": "targets", "message": EMPTY_GROUP});
    std::iter::once(selection)
        .chain(install_notices())
        .collect()
}

#[test]
fn a_document_without_warnings_holds_the_selections_as_notices() {
    let (request, _) = switch();
    let unknown_project = OperationRequest::Deactivate {
        plugins: apvm_sites::ops::model::PluginSelection::Project("nope".into()),
        no_load: false,
    };
    let json = run_args(false, false, true);
    for (request, answer, code) in [
        (request.clone(), None, Some("confirmation_required")),
        (request, Some(false), None),
        (unknown_project, None, Some("invalid_input")),
    ] {
        let fixture = with_empty_group();
        let ran = run_noted_on(&fixture, request, shop_and_empty_group(), json, answer);
        let document = document_of(&ran);
        assert_eq!(document["error"]["code"].as_str(), code, "{document}");
        let mut notices = document["notices"].as_array().expect("notices").clone();
        notices.retain(|note| note["kind"] != "run_log");
        assert_eq!(notices, selection_and_install_notices(), "{document}");
        assert_eq!(ran.console.err.matches(EMPTY_GROUP).count(), 1);
    }
}

#[test]
fn a_report_holds_the_selections_warnings_once() {
    for json in [true, false] {
        let (request, _) = switch();
        let run = run_args(false, true, json);
        let targets = shop_and_empty_group();
        let ran = run_noted_on(&with_empty_group(), request, targets, run, None);
        assert!(ran.result.is_ok(), "{:?}", ran.result);
        assert_eq!(ran.console.err.matches(EMPTY_GROUP).count(), 1);
        let in_document = usize::from(json);
        assert_eq!(ran.console.out.matches(EMPTY_GROUP).count(), in_document);
        assert!(!ran.console.out.contains("notices"), "{}", ran.console.out);
    }
}

#[test]
fn every_document_of_a_newer_inventory_holds_its_notice() {
    let fixture = Fixture::new();
    let text = std::fs::read_to_string(&fixture.inventory).expect("inventory");
    let newer = text.replacen("\"version\": 1", "\"version\": 9", 1);
    assert_ne!(newer, text);
    std::fs::write(&fixture.inventory, newer).expect("write");
    // Planned, applied, aborted, refused.
    for (dry_run, yes, answer) in [
        (true, false, None),
        (false, true, None),
        (false, false, Some(false)),
        (false, false, None),
    ] {
        let ran = run_noted(&fixture, "shop", run_args(dry_run, yes, true), answer);
        let document = document_of(&ran);
        assert_eq!(
            document["notices"][0]["kind"], "inventory_read_only",
            "{document}"
        );
    }
}

#[test]
fn the_run_log_notice_has_the_path_unescaped() {
    let mut fixture = Fixture::new();
    // U+202E reorders the text after it: a terminal gets it escaped.
    fixture.logs = fixture.logs.with_file_name("logs\u{202e}");
    let ran = run_noted(&fixture, "shop", run_args(false, false, true), None);
    let document = document_of(&ran);
    let note = &document["notices"][0];
    assert_eq!(note["kind"], "run_log", "{document}");
    let path = note["message"].as_str().expect("a path");
    assert!(Path::new(path).is_file(), "{path:?} can be opened as is");
    assert!(ran.console.err.contains(r"logs\u{202e}"));
    assert!(!ran.console.err.contains('\u{202e}'));
}

#[test]
fn a_json_result_holds_each_distinct_hint_once_and_the_text_none() {
    let site_with = |id: &str, slugs: &[&str]| {
        let mut site = SiteReport::new(id);
        site.items = slugs
            .iter()
            .map(|name| {
                let mut item = ItemReport::new(slug(name), Outcome::Failed);
                item.code = Some(Code::HealthCheckFailed);
                item
            })
            .collect();
        site
    };
    let locked = |id: &str| {
        let mut site = SiteReport::new(id);
        site.error = Some(SiteError::new(Code::SiteLocked, "busy"));
        site
    };
    let report = Report::new(
        OperationKind::Activate,
        vec![site_with("shop", &["a", "b"]), locked("x"), locked("y")],
    );
    let (request, _) = switch();
    let ran = ran_json(request.clone(), &shop(), report.clone());
    let document = document_of(&ran);
    let messages: Vec<&str> = document["notices"]
        .as_array()
        .expect("notices")
        .iter()
        .map(|note| {
            assert_eq!(note["kind"], "hint");
            note["message"].as_str().expect("a message")
        })
        .collect();
    let log = document["log"].as_str().expect("a log");
    assert_eq!(messages.len(), 3, "{document}");
    assert!(messages[0].starts_with("recover: apvm wp deactivate a -s shop --no-load"));
    assert!(messages[1].starts_with("recover: apvm wp deactivate b -s shop --no-load"));
    assert_eq!(messages[2], format!("diagnose: see the run log {log}"));
    assert!(!ran.console.err.contains("recover"), "{}", ran.console.err);
    let text = run_with(request, &shop(), report, run_args(false, true, false), None);
    assert_eq!(text.console.out.matches("diagnose: see").count(), 2);
    assert!(!text.console.out.contains("notices"));
}

#[test]
fn a_json_result_holds_the_ownership_advice_its_fields_only_imply() {
    use crate::commands::wp::ownership::render::{lines, tests::report};
    let mut checked = report(0);
    checked.findings.owner.unsupported = true;
    checked.mirror_root = true;
    let advice = |wanted: &str| {
        let shown = lines(&checked)
            .into_iter()
            .find(|(label, _)| *label == wanted);
        shown.expect("a line of the text").1
    };
    let expected = serde_json::json!([
        {"kind": "hint", "message": format!("advice: {}", advice("advice"))},
        {"kind": "mirror_root_deprecated", "message": advice("note")},
    ]);
    let mut item = ItemReport::new(slug("akismet"), Outcome::Done);
    item.ownership = Some(checked);
    let mut site = SiteReport::new("shop");
    site.items = vec![item];
    let report = Report::new(OperationKind::Activate, vec![site]);
    let document = document_of(&ran_json(switch().0, &shop(), report));
    assert_eq!(document["notices"], expected, "{document}");
}

#[test]
fn a_clone_not_opened_in_time_is_told_with_what_to_check() {
    let refused = |failure: Failure, json: bool| {
        let mut recorder = Recorder::new();
        let result = recorder.run(None, |console| refuse(failure, json, console));
        (result.expect_err("always"), recorder)
    };
    let late = || {
        Failure::Core(apvm_core::Error::BuildTimedOut {
            limit: apvm_core::BuildLimits::DEFAULT_STEP,
            step: Some("resolve the reference".into()),
        })
    };
    // The disk first: at the default limit it is the likely cause.
    let advice = [
        "advice: the --repo directory did not answer in time; check its disk or network mount",
        "advice: raise the limit with --build-step-timeout <SECS>",
    ];

    let (failure, text) = refused(late(), false);
    assert_eq!(failure.exit_code(), 1);
    assert_eq!(text.out, "");
    assert_eq!(text.err, format!("{}\n{}\n", advice[0], advice[1]));

    let (_, json) = refused(late(), true);
    assert_eq!(json.err, text.err);
    let document = json.document();
    assert_eq!(document["error"]["code"], "build_timed_out");
    let hints = advice.map(|line| serde_json::json!({ "kind": "hint", "message": line }));
    assert_eq!(document["notices"], serde_json::json!(hints));

    // Any other refusal says what to do itself.
    let (_, other) = refused(Failure::Usage("no such plugin".into()), false);
    assert_eq!(other.err, "");
}

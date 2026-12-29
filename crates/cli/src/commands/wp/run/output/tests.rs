//! How `wp run` reports read: escaping, blocks, warnings, `--json`.

use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

use apvm_sites::ops::lock::{HoldingRun, LockWarning};
use apvm_sites::ops::model::PlanWarning;
use apvm_sites::ops::run::{NOT_RUN, RunOutput, RunReport, RunWarning, SiteRunReport};
use apvm_sites::wp::WpClassification;
use apvm_sites::wp::probe::{ResolvedWpUser, WpUserSource};
use apvm_sites::{Code, EntityKind, TargetWarning};
use serde_json::{Value, json};

use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::wp::list::tests::locked_by;

/// A site that ran and exited `exit` with these streams.
pub(crate) fn ran(site: &str, exit: i32, stdout: &[u8], stderr: &[u8]) -> SiteRunReport {
    SiteRunReport {
        site: site.into(),
        result: Ok(RunOutput {
            exit_code: exit,
            stdout: stdout.to_vec(),
            stdout_truncated: false,
            stderr: stderr.to_vec(),
            stderr_truncated: false,
            elapsed: Duration::from_millis(1234),
        }),
        wp_user: None,
        warnings: Vec::new(),
    }
}

/// A site whose command did not run, for `code`.
pub(crate) fn not_run(site: &str, code: Code) -> SiteRunReport {
    SiteRunReport::failed(site, SiteError::new(code, "cannot reach\nthe host"))
}

/// A read-only report of `sites`.
pub(crate) fn report(sites: Vec<SiteRunReport>) -> RunReport {
    RunReport {
        classification: WpClassification::ReadOnly,
        sites,
        warnings: Vec::new(),
        batch_warnings: Vec::new(),
    }
}

/// The picked user `admin` (#1).
fn admin() -> ResolvedWpUser {
    ResolvedWpUser::new(
        NonZeroU64::new(1).expect("non-zero"),
        Some("admin".into()),
        WpUserSource::Picked,
    )
}

/// Run [`pass_through`] on `report`: the raw stdout, raw stderr, and the
/// console's record.
fn passed(report: &RunReport) -> (Vec<u8>, Vec<u8>, Recorder) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut recorder = Recorder::new();
    recorder.run(None, |console| {
        let mut o = |bytes: &[u8]| out.extend_from_slice(bytes);
        let mut e = |bytes: &[u8]| err.extend_from_slice(bytes);
        let raw = &mut Raw {
            out: &mut o,
            err: &mut e,
        };
        pass_through(report, console, raw);
    });
    (out, err, recorder)
}

#[test]
fn escaped_lines_keep_lines_and_escape_everything_else() {
    assert!(escaped_lines(b"").is_empty());
    assert_eq!(escaped_lines(b"a\n"), ["a"]);
    assert_eq!(escaped_lines(b"a\nb"), ["a", "b"]);
    // Only one final newline is dropped: an empty last line stays.
    assert_eq!(escaped_lines(b"a\n\n"), ["a", ""]);
    assert_eq!(escaped_lines(b"\n"), [""]);
    // A carriage return or an escape sequence cannot redraw the terminal.
    assert_eq!(escaped_lines(b"a\rb\x1b[2J"), ["a\\u{d}b\\u{1b}[2J"]);
    // Tabs stay (WP-CLI's tables); other control characters do not.
    assert_eq!(escaped_lines(b"name\tstatus\x0b\n"), ["name\tstatus\\u{b}"]);
    // Invalid UTF-8 becomes U+FFFD; valid text stays as is.
    assert_eq!(escaped_lines(b"\xffok \xc3\xa9"), ["\u{fffd}ok é"]);
}

#[test]
fn run_warnings_have_stable_kinds() {
    assert_eq!(run_warning(&RunWarning::NoWpUser).0, "wp_user_missing");
    let clamped = RunWarning::TimeoutClamped {
        configured: 3600,
        used: 1500,
    };
    let (kind, message) = run_warning(&clamped);
    assert_eq!(kind, "timeout_clamped");
    assert!(
        message.contains("(3600 s)") && message.contains("1500 s was used"),
        "{message}"
    );
    let lock = RunWarning::Lock(LockWarning::LeftInFlight {
        path: "/tmp/apvm-lock-x".into(),
        command: "'wp eval'".into(),
    });
    let (kind, message) = run_warning(&lock);
    assert_eq!(kind, "lock_left_in_flight");
    assert!(message.contains("left in place"), "{message}");
}

#[test]
fn blocks_show_each_site_its_streams_and_why_it_did_not_run() {
    let mut shop = ran("shop", 0, b"https://shop.test\n", b"");
    shop.wp_user = Some(admin());
    shop.warnings.push(RunWarning::NoWpUser);
    let blog = ran("blog", 1, b"| fake\n", b"Error: no\n\x1b[31mred\n");
    let mut all = report(vec![shop, blog, not_run("ftp", Code::SshUnreachable)]);
    all.batch_warnings.push(PlanWarning::SameInstall {
        sites: vec!["shop".into(), "blog".into()],
        plugins_dir: "/var/www/p".into(),
    });
    let text = blocks_text(&all, &[], Some(Path::new("/logs/run.log")));
    let expected = format!(
        "── shop · exit 0 · as admin (#1, picked)\n\
         \x20 | https://shop.test\n\
         \x20 warn: {}\n\
         ── blog · exit 1\n\
         \x20 | | fake\n\
         \x20 ! Error: no\n\
         \x20 ! \\u{{1b}}[31mred\n\
         ── ftp · not run\n\
         \x20 ✗ ssh_unreachable: cannot reach\\u{{a}}the host\n\
         \x20   diagnose: apvm site test ftp\n\
         warn: shop, blog are one WordPress install (/var/www/p): they share its site lock, so \
         the command runs on them one after the other, once per site\n\
         1 exited 0, 1 exited non-zero, 1 not run. Log: /logs/run.log\n",
        RunWarning::NoWpUser
    );
    assert_eq!(text, expected);
}

#[test]
fn a_cut_stream_is_said_in_its_block() {
    let mut site = ran("shop", 0, b"x", b"y");
    if let Ok(output) = &mut site.result {
        output.stdout_truncated = true;
        output.stderr_truncated = true;
    }
    let text = blocks_text(&report(vec![site, ran("blog", 0, b"", b"")]), &[], None);
    assert!(
        text.contains("  … stdout was cut at the transport's limit\n"),
        "{text}"
    );
    assert!(
        text.contains("  … stderr was cut at the transport's limit\n"),
        "{text}"
    );
    assert!(text.ends_with("2 exited 0.\n"), "{text}");
    assert_eq!(summary(&report(Vec::new())), "No site ran.");
}

#[test]
fn json_warns_of_each_cut_stream_before_the_sites_own_warnings() {
    let mut site = ran("shop", 0, b"x", b"y");
    if let Ok(output) = &mut site.result {
        output.stderr_truncated = true;
    }
    site.warnings.push(RunWarning::NoWpUser);
    let text = run_json(&report(vec![site]), &[], &[], None).expect("JSON");
    let document: Value = serde_json::from_str(&text).expect("parses");
    let site = &document["sites"][0];
    assert_eq!(site["truncated"], true);
    let cut = serde_json::json!({
        "kind": "output_cut", "message": "stderr was cut at the transport's limit"
    });
    assert_eq!(site["warnings"][0], cut);
    assert_eq!(site["warnings"][1]["kind"], "wp_user_missing");
}

#[test]
fn not_ok_summary_counts_what_failed() {
    let all = report(vec![
        ran("a", 0, b"", b""),
        ran("b", 2, b"", b""),
        not_run("c", Code::SshTimeout),
    ]);
    assert_eq!(
        not_ok_summary(&all),
        "1 of 3 sites exited non-zero; 1 of 3 sites not run"
    );
    let one_bad = report(vec![ran("a", 0, b"", b""), ran("b", 1, b"", b"")]);
    assert_eq!(not_ok_summary(&one_bad), "1 of 2 sites exited non-zero");
}

#[test]
fn pass_through_writes_raw_bytes_and_warns_on_stderr() {
    let mut site = ran("shop", 3, b"raw \x1b[0m\xff\n", b"Error: x\n");
    if let Ok(output) = &mut site.result {
        output.stdout_truncated = true;
    }
    site.warnings.push(RunWarning::NoWpUser);
    let (out, err, recorder) = passed(&report(vec![site]));
    // Byte for byte: nothing escaped, nothing added.
    assert_eq!(out, b"raw \x1b[0m\xff\n");
    assert_eq!(err, b"Error: x\n");
    assert!(recorder.out.is_empty(), "{}", recorder.out);
    assert!(
        recorder
            .err
            .contains("shop: stdout was cut at the transport's limit"),
        "{}",
        recorder.err
    );
    assert!(
        recorder.err.contains("shop: no WordPress user"),
        "{}",
        recorder.err
    );
}

#[test]
fn pass_through_of_a_site_that_did_not_run_prints_nothing() {
    let (out, err, recorder) = passed(&report(vec![not_run("shop", Code::SshTimeout)]));
    assert!(out.is_empty() && err.is_empty());
    assert!(recorder.out.is_empty() && recorder.err.is_empty());
}

#[test]
fn json_has_every_site_raw_and_the_exit() {
    let clamped = RunWarning::TimeoutClamped {
        configured: 2000,
        used: 1500,
    };
    let mut shop = ran("shop", 0, b"a\x1b\n", b"");
    shop.wp_user = Some(admin());
    shop.warnings.push(clamped.clone());
    let mut all = report(vec![shop, not_run("blog", Code::SiteLocked)]);
    all.classification = WpClassification::MayWrite;
    let targets = [TargetWarning::NoSites {
        kind: EntityKind::Group,
        id: "empty".into(),
    }];
    let args = vec!["eval".to_string(), "echo 1;".to_string()];
    let document = run_json(&all, &args, &targets, Some(Path::new("/l/run.log"))).expect("JSON");
    let value: Value = serde_json::from_str(&document).expect("parses");
    assert_eq!(
        value,
        json!({
            "schema": 1,
            "operation": "run",
            "command": ["eval", "echo 1;"],
            "classification": "may-write",
            "ok": false,
            "exit": 1,
            "sites": [
                {
                    "site": "shop", "exit": 0, "ok": true,
                    "stdout": "a\u{1b}\n", "stderr": "", "truncated": false,
                    "elapsed_ms": 1234,
                    "wp_user": {"id": 1, "login": "admin", "source": "picked"},
                    "error": null,
                    "warnings": [{"kind": "timeout_clamped", "message": clamped.to_string()}]
                },
                {
                    "site": "blog", "exit": NOT_RUN, "ok": false,
                    "stdout": null, "stderr": null, "truncated": false,
                    "elapsed_ms": null, "wp_user": null,
                    "error": {"code": "site_locked", "message": "cannot reach\nthe host"},
                    "warnings": []
                }
            ],
            "warnings": [{"kind": "targets", "message": targets[0].to_string()}],
            "log": "/l/run.log"
        })
    );
}

#[test]
fn aborted_json_says_nothing_ran() {
    let value: Value = serde_json::from_str(&aborted_json().expect("JSON")).expect("parses");
    assert_eq!(
        value,
        json!({"schema": 1, "operation": "run", "aborted": true, "ok": true})
    );
}

#[test]
fn site_failure_names_the_site_code_and_where_to_look() {
    let error = SiteError::new(Code::SshUnreachable, "no route");
    assert_eq!(
        site_failure("shop", &error, None),
        "shop: ssh_unreachable: no route\n  diagnose: apvm site test shop"
    );
    let locked = SiteError::new(Code::SiteLocked, "busy");
    assert_eq!(
        site_failure("shop", &locked, Some(Path::new("/l/r.log"))),
        "shop: site_locked: busy\n  diagnose: see the run log /l/r.log"
    );
    assert_eq!(
        site_failure("shop", &locked, None),
        "shop: site_locked: busy"
    );
    // Another run held the lock for the whole wait.
    let error = locked_by(HoldingRun::new(None, Some(42)));
    let text = site_failure("shop", &error, None);
    let mut report = report(vec![not_run("shop", Code::SiteLocked)]);
    report.sites[0].result = Err(error);
    let hints: Vec<String> = advice(&report, None).collect();
    assert!(hints[0].starts_with("unlock: only if "), "{hints:?}");
    assert_eq!(text, format!("shop: site_locked: busy\n  {}", hints[0]));
}

/// A selection warning: `sites` name the same install.
fn same_wordpress(sites: &[&str]) -> TargetWarning {
    TargetWarning::SameWordPress {
        sites: sites.iter().map(|site| site.to_string()).collect(),
        host: "h".into(),
        port: None,
        user: None,
        proxy_jump: None,
        ssh_config_file: None,
        path: "/var/www/p".into(),
    }
}

#[test]
fn same_install_is_said_once_when_the_probes_confirm_it() {
    let selection = same_wordpress(&["shop", "blog"]);
    let empty = TargetWarning::NoSites {
        kind: EntityKind::Group,
        id: "none".into(),
    };
    assert!(deferred(&selection) && !deferred(&empty));
    let mut both = report(vec![ran("shop", 0, b"", b""), ran("blog", 0, b"", b"")]);
    both.batch_warnings.push(PlanWarning::SameInstall {
        sites: vec!["shop".into(), "blog".into()],
        plugins_dir: "/var/www/p/wp-content/plugins".into(),
    });
    let said = notes(&[selection.clone(), empty.clone()], &both);
    let kinds: Vec<&str> = said.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, ["targets", "same_install"], "{said:?}");
    assert_eq!(said[0].1, empty.to_string());
    let text = blocks_text(&both, std::slice::from_ref(&selection), None);
    assert_eq!(text.matches("warn: ").count(), 1, "{text}");
    // Without the probes' warning (a probe failed), the selection's stays.
    let unprobed = report(vec![
        ran("shop", 0, b"", b""),
        not_run("blog", Code::SshTimeout),
    ]);
    assert_eq!(
        notes(std::slice::from_ref(&selection), &unprobed),
        [("targets", selection.to_string())]
    );
    // Covered only when every site of the selection's warning is named.
    let wider = same_wordpress(&["shop", "blog", "ftp"]);
    assert_eq!(notes(std::slice::from_ref(&wider), &both).len(), 2);
}

#[test]
fn batch_warnings_other_than_same_install_read_as_the_plans() {
    let other = PlanWarning::NothingSelected;
    assert_eq!(batch_warning(&other), words::warning(&other));
}

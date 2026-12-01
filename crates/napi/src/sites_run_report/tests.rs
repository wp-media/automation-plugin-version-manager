//! The `runWp()` report's mapping from the library's.

use std::num::NonZeroU64;
use std::time::Duration;

use apvm_sites::Code;
use apvm_sites::ops::lock::LockWarning;
use apvm_sites::ops::report::SiteError;
use apvm_sites::ops::run::RunOutput;
use apvm_sites::wp::{ResolvedWpUser, WpClassification, WpUserSource};

use super::*;

/// A site that ran and exited `exit_code`, printing `stdout`.
fn ran(site: &str, exit_code: i32, stdout: &[u8]) -> SiteRunReport {
    SiteRunReport {
        site: site.into(),
        result: Ok(RunOutput {
            exit_code,
            stdout: stdout.to_vec(),
            stdout_truncated: false,
            stderr: b"warn\n".to_vec(),
            stderr_truncated: false,
            elapsed: Duration::from_micros(12_345_678),
        }),
        wp_user: None,
        warnings: Vec::new(),
    }
}

/// A report of `sites`, may-write, no warnings.
fn report(sites: Vec<SiteRunReport>) -> RunReport {
    RunReport {
        classification: WpClassification::MayWrite,
        sites,
        warnings: Vec::new(),
        batch_warnings: Vec::new(),
    }
}

/// A same-install selection warning of `sites`.
fn same_wordpress(sites: &[&str]) -> TargetWarning {
    TargetWarning::SameWordPress {
        sites: sites.iter().map(|s| (*s).to_string()).collect(),
        host: "web".into(),
        port: None,
        user: None,
        proxy_jump: None,
        ssh_config_file: None,
        path: "/var/www".into(),
    }
}

#[test]
fn a_site_that_ran_carries_its_output_user_and_warnings() {
    let mut site = ran("shop", 0, b"http://lab.test\n");
    site.wp_user = Some(ResolvedWpUser::new(
        NonZeroU64::new(7).unwrap(),
        Some("admin".into()),
        WpUserSource::Picked,
    ));
    site.warnings = vec![
        RunWarning::TimeoutClamped {
            configured: 3600,
            used: 1500,
        },
        RunWarning::Lock(LockWarning::LeftInFlight {
            path: "/tmp/apvm-lock-1".into(),
            command: "'wp x\u{1b}'".into(),
        }),
    ];
    let js = JsRunReport::new(
        &report(vec![site]),
        &["option".into(), "get".into()],
        LogOutcome {
            path: Some("/l/run.log".into()),
            notes: Vec::new(),
        },
    );
    assert_eq!(
        (js.operation.as_str(), js.classification.as_str()),
        ("run", "may-write")
    );
    assert_eq!(js.command, vec!["option", "get"]);
    assert!(js.ok);
    assert_eq!(js.exit, 0);
    assert_eq!(js.log.as_deref(), Some("/l/run.log"));
    let shop = &js.sites[0];
    assert_eq!(shop.stdout.as_deref(), Some("http://lab.test\n"));
    assert_eq!(shop.stderr.as_deref(), Some("warn\n"));
    assert_eq!(shop.elapsed_ms, Some(12_345));
    assert!(!shop.truncated && shop.error.is_none());
    let user = shop.wp_user.as_ref().unwrap();
    assert_eq!(
        (user.id, user.login.as_deref(), user.source.as_str()),
        (7.0, Some("admin"), "picked")
    );
    let kinds: Vec<&str> = shop.warnings.iter().map(|w| w.kind.as_str()).collect();
    assert_eq!(kinds, ["timeout_clamped", "lock_left_in_flight"]);
    // Remote text is escaped: no raw escape character reaches a terminal.
    assert!(
        !shop.warnings[1].message.contains('\u{1b}'),
        "{:?}",
        shop.warnings[1]
    );
}

#[test]
fn a_site_that_did_not_run_has_nulls_exit_255_and_its_error() {
    let site = SiteRunReport::failed(
        "down",
        SiteError::new(Code::SshUnreachable, "cannot reach 'down'"),
    );
    let js = JsRunReport::new(&report(vec![site]), &[], LogOutcome::default());
    let down = &js.sites[0];
    assert_eq!((down.exit, down.ok), (255, false));
    assert_eq!(
        (&down.stdout, &down.stderr, down.elapsed_ms),
        (&None, &None, None)
    );
    let error = down.error.as_ref().unwrap();
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("ssh_unreachable", "cannot reach 'down'")
    );
    assert_eq!((js.exit, js.ok, js.log), (255, false, None));
}

#[test]
fn exit_codes_pass_through_for_one_site_and_summarize_several() {
    let one = JsRunReport::new(&report(vec![ran("a", 3, b"")]), &[], LogOutcome::default());
    assert_eq!((one.exit, one.ok, one.sites[0].exit), (3, false, 3));
    let several = JsRunReport::new(
        &report(vec![ran("a", 0, b""), ran("b", 3, b"")]),
        &[],
        LogOutcome::default(),
    );
    assert_eq!((several.exit, several.ok), (1, false));
}

#[test]
fn output_that_is_not_utf8_is_lossy_and_cut_streams_are_flagged() {
    let mut site = ran("a", 0, b"caf\xe9\n");
    if let Ok(output) = &mut site.result {
        output.stderr_truncated = true;
    }
    let js = JsRunReport::new(&report(vec![site]), &[], LogOutcome::default());
    assert_eq!(js.sites[0].stdout.as_deref(), Some("caf\u{fffd}\n"));
    assert!(js.sites[0].truncated);
}

#[test]
fn site_warnings_have_the_clis_kinds() {
    assert_eq!(run_warning(&RunWarning::NoWpUser).0, "wp_user_missing");
    let kinds = [
        (
            LockWarning::MayRemain {
                path: "/t/l".into(),
            },
            "lock_may_remain",
        ),
        (
            LockWarning::LeftInFlight {
                path: "/t/l".into(),
                command: "c".into(),
            },
            "lock_left_in_flight",
        ),
    ];
    for (warning, kind) in kinds {
        assert_eq!(run_warning(&RunWarning::Lock(warning)).0, kind);
    }
}

#[test]
fn run_warnings_list_the_selection_then_the_probes_then_the_log() {
    let mut run = report(vec![ran("a", 0, b""), ran("b", 0, b"")]);
    run.warnings = vec![
        same_wordpress(&["a", "b"]),
        TargetWarning::NoSites {
            kind: apvm_sites::EntityKind::Group,
            id: "empty".into(),
        },
    ];
    run.batch_warnings = vec![PlanWarning::SameInstall {
        sites: vec!["a".into(), "b".into()],
        plugins_dir: "/var/www/wp-content/plugins\u{7}".into(),
    }];
    let log = LogOutcome {
        path: None,
        notes: vec!["cannot start the run log in /x: denied".into()],
    };
    let js = JsRunReport::new(&run, &[], log);
    let kinds: Vec<&str> = js.warnings.iter().map(|w| w.kind.as_str()).collect();
    // The selection's same-install warning is covered by the probes'.
    assert_eq!(kinds, ["targets", "same_install", "run_log"]);
    assert_eq!(js.warnings[0].message, "group 'empty' has no sites");
    assert_eq!(
        js.warnings[1].message,
        "a, b are one WordPress install (/var/www/wp-content/plugins\\u{7}): they share its \
         site lock, so the command runs on them one after the other, once per site"
    );
    assert_eq!(
        js.warnings[2].message,
        "cannot start the run log in /x: denied"
    );
}

#[test]
fn a_same_install_selection_warning_stays_unless_the_probes_cover_all_its_sites() {
    let install = PlanWarning::SameInstall {
        sites: vec!["a".into(), "b".into()],
        plugins_dir: "/p".into(),
    };
    assert!(covered(
        &same_wordpress(&["a", "b"]),
        std::slice::from_ref(&install)
    ));
    assert!(!covered(
        &same_wordpress(&["a", "c"]),
        std::slice::from_ref(&install)
    ));
    assert!(!covered(&same_wordpress(&["a", "b"]), &[]));
    let no_sites = TargetWarning::NoSites {
        kind: apvm_sites::EntityKind::Server,
        id: "s".into(),
    };
    assert!(!covered(&no_sites, &[install]));
}

#[test]
fn other_probe_warnings_keep_the_lifecycles_kind_and_words() {
    assert_eq!(
        batch_warning(&PlanWarning::NothingSelected),
        words::warning(&PlanWarning::NothingSelected)
    );
    assert_eq!(
        batch_warning(&PlanWarning::NothingSelected).0,
        "nothing_selected"
    );
}

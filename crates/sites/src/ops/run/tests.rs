//! `wp run`: its pure decisions as tables, and whole runs through
//! [`SiteManager::run_wp`] over fake sites (probes and the site lock from
//! [`FakeSite`], the command's answers scripted).

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use super::*;
use crate::inventory::{Inventory, ResolvedServer, Server, Site, Targets, WpUser};
use crate::manager::Transports;
use crate::ops::apply::tests::{FakeSite, NO_USER, hints};
use crate::ops::model::PlanWarning;
use crate::progress::{ClosureReporter, NullReporter};
use crate::remote::fake::{FakeTransport, Reply};
use crate::remote::{BoxFuture, Delivery, Request, Transport};
use crate::wp::Refusal;
use crate::wp::probe::tests::{Host, happy, happy_with_user};
use crate::{SiteEvent, SiteManager};

/// The stderr of a connection lost after the script started.
const LOST: &str = "Connection to x closed by remote host.\r\n";

/// A site that answers probes and lock scripts as [`FakeSite`] does, and
/// `wp run` commands from a queue.
#[derive(Default)]
struct RunSite {
    /// Probes and the site lock.
    site: FakeSite,
    /// Answers to the commands, in order (none left: exit 0, no output).
    replies: Mutex<VecDeque<Reply>>,
    /// The commands' scripts, in order.
    runs: Mutex<Vec<String>>,
}

impl RunSite {
    /// A site with `probes` probe answers and these command answers.
    ///
    /// # Arguments
    ///
    /// * `probes` - Probe replies (4 per probe)
    /// * `replies` - The commands' replies
    fn new(probes: Vec<Reply>, replies: Vec<Reply>) -> Arc<Self> {
        Arc::new(Self {
            site: FakeSite::new(&[], probes),
            replies: Mutex::new(replies.into()),
            runs: Mutex::default(),
        })
    }

    /// The commands' scripts so far.
    fn runs(&self) -> Vec<String> {
        self.runs.lock().unwrap().clone()
    }

    /// The lock commands so far (`take`, `release`, …).
    fn lock_ops(&self) -> Vec<String> {
        self.site.state.lock().unwrap().lock.ops.clone()
    }

    /// Whether the lock is held now.
    fn locked(&self) -> bool {
        self.site.state.lock().unwrap().lock.held.is_some()
    }
}

impl Transport for RunSite {
    fn execute<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, crate::Result<Execution>> {
        Box::pin(async move {
            let Delivery::Stdin(script) = request.delivery() else {
                panic!("not a stdin script");
            };
            let probing = !self.site.state.lock().unwrap().probes.is_empty();
            if probing || script.text().contains("'apvm-lock-") {
                return self.site.execute(request).await;
            }
            self.runs.lock().unwrap().push(script.text().to_string());
            let reply = self.replies.lock().unwrap().pop_front();
            FakeTransport::new([reply.unwrap_or_else(|| Reply::ok(""))])
                .execute(request)
                .await
        })
    }
}

/// Transports to [`RunSite`]s, by server id.
struct Fakes(HashMap<String, Arc<RunSite>>);

impl Transports for Fakes {
    fn transport(&self, server: &ResolvedServer) -> Arc<dyn Transport> {
        let fake = self.0.get(&server.id).cloned().unwrap_or_default();
        fake as Arc<dyn Transport>
    }
}

/// A manager of `sites` (`(id, fake)`, each on its own server at
/// `/var/www/single`), the sites' records changed by `edit`.
///
/// # Arguments
///
/// * `sites` - The sites and their fakes
/// * `edit` - Changes to every site record
fn manager_with(sites: &[(&str, &Arc<RunSite>)], edit: impl Fn(&mut Site)) -> SiteManager {
    let mut inventory = Inventory::new();
    let mut fakes = HashMap::new();
    for (id, fake) in sites {
        let server = format!("srv-{id}");
        inventory
            .add_server(Server::new(&server, "203.0.113.1"))
            .unwrap();
        let mut site = Site::new(*id, &server, "/var/www/single");
        site.url = Some("http://single.test".into());
        edit(&mut site);
        inventory.add_site(site).unwrap();
        fakes.insert(server, Arc::clone(fake));
    }
    let jobs = NonZeroUsize::MIN.saturating_add(1);
    SiteManager::with_transports(inventory, hints(), Box::new(Fakes(fakes)), jobs)
        .with_lock_wait(Duration::ZERO)
}

/// [`manager_with`], the records unchanged.
///
/// # Arguments
///
/// * `sites` - The sites and their fakes
fn manager(sites: &[(&str, &Arc<RunSite>)]) -> SiteManager {
    manager_with(sites, |_| {})
}

/// `wp run` of `args` on every site, writes allowed.
///
/// # Arguments
///
/// * `manager` - The manager
/// * `args` - The arguments
async fn run(manager: &SiteManager, args: &[&str]) -> RunReport {
    let request = WpRun::new(args).unwrap().allow_writes(true);
    manager
        .run_wp(&Targets::all(), request, &NullReporter)
        .await
        .unwrap()
}

/// A probe that resolves `admin` (1).
fn probed() -> Vec<Reply> {
    happy(&Host::deploy())
}

/// The only site's output; panics on an error.
///
/// # Arguments
///
/// * `report` - The report
fn output(report: &RunReport) -> &RunOutput {
    match &report.sites[0].result {
        Ok(output) => output,
        Err(error) => panic!("{error:?}"),
    }
}

/// The only site's error code; panics when it ran.
///
/// # Arguments
///
/// * `report` - The report
fn error_code(report: &RunReport) -> Code {
    match &report.sites[0].result {
        Ok(output) => panic!("ran: {output:?}"),
        Err(error) => error.code,
    }
}

#[test]
fn the_wordpress_user_comes_from_the_arguments_the_site_or_the_probe() {
    let id = NonZeroU64::new(7).unwrap();
    // (arguments carry --user=…, probed user, wp_user false) → user.
    let cases = [
        ((true, Some(id), false), RunUser::Arguments),
        ((true, None, false), RunUser::Arguments),
        ((true, None, true), RunUser::Arguments),
        ((false, None, true), RunUser::Off),
        ((false, Some(id), true), RunUser::Off),
        ((false, Some(id), false), RunUser::Probe(id)),
        ((false, None, false), RunUser::Missing),
    ];
    for ((in_args, probed, off), expected) in cases {
        assert_eq!(run_user(in_args, probed, off), expected, "{in_args} {off}");
    }
}

#[test]
fn only_a_lost_command_leaves_the_lock() {
    let lost = Error::Timeout {
        after: Duration::from_secs(1),
        started: true,
    };
    let unstarted = Error::Timeout {
        after: Duration::from_secs(1),
        started: false,
    };
    let not_run = Error::ScriptNotRun {
        exit: Exit::Status(1),
        line: None,
    };
    let refused = Error::InvalidInput {
        subject: "x".into(),
        problems: Vec::new(),
    };
    assert!(!leaves_lock(None));
    for error in [&lost, &unstarted, &not_run] {
        // A start not seen does not prove it never runs (plan §6.1 item 2).
        assert!(leaves_lock(Some(error)), "{error:?}");
    }
    // Refused before anything was sent.
    assert!(!leaves_lock(Some(&refused)));
}

#[test]
fn exit_codes_of_one_site_and_of_several() {
    let ran = |code: i32| SiteRunReport {
        site: "s".into(),
        result: Ok(RunOutput {
            exit_code: code,
            stdout: Vec::new(),
            stdout_truncated: false,
            stderr: Vec::new(),
            stderr_truncated: false,
            elapsed: Duration::ZERO,
        }),
        wp_user: None,
        warnings: Vec::new(),
    };
    let failed = SiteRunReport::failed("s", SiteError::new(Code::SshUnreachable, "x"));
    let report = |sites: Vec<SiteRunReport>| RunReport {
        classification: WpClassification::ReadOnly,
        sites,
        warnings: Vec::new(),
        batch_warnings: Vec::new(),
    };
    // One site: WP-CLI's own status, 255 only when it did not run.
    for code in [0, 1, 3, 254] {
        assert_eq!(report(vec![ran(code)]).exit_code(), code);
    }
    assert_eq!(report(vec![failed.clone()]).exit_code(), NOT_RUN);
    assert!(!report(vec![ran(1)]).ok());
    // Several: 0 only when all exited 0.
    assert_eq!(report(vec![ran(0), ran(0)]).exit_code(), 0);
    assert_eq!(report(vec![ran(0), ran(254)]).exit_code(), 1);
    assert_eq!(report(vec![ran(0), failed]).exit_code(), 1);
    assert!(report(vec![ran(0), ran(0)]).ok());
}

#[test]
fn requests_are_classified_and_checked() {
    let refused = WpRun::new(&["option", "get", "--exec=x"]).unwrap_err();
    assert_eq!(refused.code(), Code::InvalidInput);
    assert_eq!(refused.problems()[0].location, "args[2]");
    let shell = WpRun::new(&["shell"]).unwrap_err();
    assert_eq!(shell.problems()[0].location, "args");
    assert!(
        shell.problems()[0].message.contains(
            &Refusal::Interactive {
                command: "shell".into()
            }
            .to_string()
        ),
        "{shell}"
    );
    assert!(WpRun::new::<&str>(&[]).is_err());
    // A read-only command needs no confirmation; a may-write one does.
    let read = WpRun::new(&["option", "get", "siteurl"]).unwrap();
    assert_eq!(read.classification(), &WpClassification::ReadOnly);
    read.check_allowed().unwrap();
    let write = WpRun::new(&["cache", "flush"]).unwrap();
    let error = write.check_allowed().unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert!(
        error
            .to_string()
            .contains("'wp cache flush' may write to the site"),
        "{error}"
    );
    write.allow_writes(true).check_allowed().unwrap();
}

#[test]
fn timeouts_and_labels() {
    let run = WpRun::new(&["option", "get", "siteurl"]).unwrap();
    assert_eq!(run.timeout(), None);
    let timed = run.clone().with_timeout(42).unwrap();
    assert_eq!(timed.timeout(), Some(Duration::from_secs(42)));
    assert!(run.clone().with_timeout(MAX_RUN_TIMEOUT_SECS).is_ok());
    for secs in [0, MAX_RUN_TIMEOUT_SECS + 1, 86_400] {
        let error = run.clone().with_timeout(secs).unwrap_err();
        assert_eq!(error.problems()[0].location, "timeout");
        assert!(
            error
                .to_string()
                .contains("before its site lock may be taken over"),
            "{error}"
        );
    }
    // Control characters are escaped: a label is one line (the word holds
    // a space, so it is quoted).
    let eval = WpRun::new(&["eval", "echo 1;\nexit(3);"]).unwrap();
    assert_eq!(eval.label(), "wp eval 'echo 1;\\u{a}exit(3);'");
    assert_eq!(eval.args(), ["eval", "echo 1;\nexit(3);"]);
}

#[test]
fn labels_show_word_boundaries() {
    let label = |args: &[&str]| WpRun::new(args).unwrap().label();
    assert_eq!(
        label(&["option", "update", "blogname", "My Blog", ""]),
        "wp option update blogname 'My Blog' ''"
    );
    // Two words and one word with a space read differently.
    assert_ne!(label(&["eval", "a", "b"]), label(&["eval", "a b"]));
    assert_eq!(label(&["eval", "echo 'x';"]), "wp eval 'echo '\\''x'\\'';'");
    assert_eq!(label(&["eval", "echo \"x\";"]), "wp eval 'echo \"x\";'");
    // Plain words stay bare.
    assert_eq!(
        label(&["option", "get", "siteurl"]),
        "wp option get siteurl"
    );
}

#[test]
fn labels_tell_look_alike_words_apart() {
    let label = |args: &[&str]| WpRun::new(args).unwrap().label();
    // A no-break space (and other Unicode whitespace) is escaped and
    // quoted, so it never reads as a space or a word boundary.
    assert_eq!(label(&["eval", "a\u{a0}b"]), "wp eval 'a\\u{a0}b'");
    assert_ne!(label(&["eval", "a\u{a0}b"]), label(&["eval", "a b"]));
    assert_eq!(label(&["eval", "a\u{3000}b"]), "wp eval 'a\\u{3000}b'");
    assert_eq!(label(&["eval", "a\u{2003}"]), "wp eval 'a\\u{2003}'");
    assert_eq!(label(&["eval", "a\tb"]), "wp eval 'a\\u{9}b'");
    // A typed backslash is doubled, so a literal `\u{a}` differs from a
    // real newline.
    assert_eq!(label(&["eval", "a\\u{a}b"]), "wp eval 'a\\\\u{a}b'");
    assert_eq!(label(&["eval", "a\nb"]), "wp eval 'a\\u{a}b'");
    assert_eq!(label(&["eval", "C:\\x"]), "wp eval 'C:\\\\x'");
    // An empty argument shows as ''; a quote next to escapes stays POSIX.
    assert_eq!(label(&["option", "get", ""]), "wp option get ''");
    assert_eq!(label(&["eval", "'\u{a0}"]), "wp eval ''\\''\\u{a0}'");
    // Non-whitespace Unicode stays as typed.
    assert_eq!(label(&["option", "get", "café"]), "wp option get café");
}

#[test]
fn the_run_timeout_never_outlives_the_lock() {
    let secs = |s: u64| Duration::from_secs(s);
    // The request's own (already bounded) wins.
    assert_eq!(run_timeout(Some(secs(9)), Some(3000)), (secs(9), None));
    // The site's, up to the cap; above it, clamped with a warning.
    assert_eq!(run_timeout(None, Some(77)), (secs(77), None));
    assert_eq!(run_timeout(None, Some(1500)), (secs(1500), None));
    assert_eq!(
        run_timeout(None, Some(1501)),
        (
            secs(1500),
            Some(RunWarning::TimeoutClamped {
                configured: 1501,
                used: 1500
            })
        )
    );
    assert_eq!(run_timeout(None, None), (probe::DEFAULT_TIMEOUT, None));
    // With the remote guard's margin, the call ends before the lock is
    // stale.
    let guard = crate::remote::RemoteDeadline::for_timeout(secs(MAX_RUN_TIMEOUT_SECS.into()));
    assert!(Duration::from_secs(guard.secs()) < crate::ops::lock::STALE_AFTER);
}

#[tokio::test]
async fn a_read_only_command_runs_under_the_lock_as_the_probed_user() {
    let site = RunSite::new(probed(), vec![Reply::ok("http://single.test\n")]);
    let report = run(&manager(&[("one", &site)]), &["option", "get", "siteurl"]).await;
    assert_eq!(report.classification, WpClassification::ReadOnly);
    let out = output(&report);
    assert_eq!(out.exit_code, 0);
    assert_eq!(out.stdout, b"http://single.test\n");
    assert_eq!(report.exit_code(), 0);
    assert!(report.ok());
    // Locked first, released after.
    assert_eq!(site.lock_ops(), ["take", "release"]);
    assert!(!site.locked());
    let runs = site.runs();
    assert_eq!(runs.len(), 1);
    assert!(
        runs[0].contains("--url='http://single.test' --user=1 'option' 'get' 'siteurl'"),
        "{}",
        runs[0]
    );
    let user = report.sites[0].wp_user.as_ref().unwrap();
    assert_eq!(user.id.get(), 1);
    assert!(report.sites[0].warnings.is_empty());
}

#[tokio::test]
async fn an_explicit_user_replaces_the_probed_one_never_both() {
    let site = RunSite::new(probed(), Vec::new());
    let report = run(
        &manager(&[("one", &site)]),
        &["--user=editor", "post", "list"],
    )
    .await;
    assert_eq!(output(&report).exit_code, 0);
    let script = &site.runs()[0];
    assert_eq!(script.matches("--user=").count(), 1, "{script}");
    assert!(
        script.contains("--url='http://single.test' '--user=editor' 'post' 'list'"),
        "{script}"
    );
    assert_eq!(report.sites[0].wp_user, None);
}

#[tokio::test]
async fn without_a_user_the_command_runs_without_one_and_says_so() {
    let site = RunSite::new(happy_with_user(&Host::deploy(), NO_USER), Vec::new());
    let report = run(&manager(&[("one", &site)]), &["option", "get", "home"]).await;
    assert_eq!(output(&report).exit_code, 0);
    assert!(!site.runs()[0].contains("--user="));
    let warnings = &report.sites[0].warnings;
    assert_eq!(warnings, &[RunWarning::NoWpUser]);
    assert_eq!(warnings[0].code(), Some(Code::WpUserMissing));
    // `wp_user: false`: none, on purpose, and no warning.
    let off = RunSite::new(probed(), Vec::new());
    let manager = manager_with(&[("one", &off)], |site| site.wp_user = Some(WpUser::None));
    let report = run(&manager, &["option", "get", "home"]).await;
    assert_eq!(output(&report).exit_code, 0);
    assert!(!off.runs()[0].contains("--user="));
    assert!(report.sites[0].warnings.is_empty());
    assert_eq!(report.sites[0].wp_user, None);
}

#[tokio::test]
async fn single_site_exit_codes_pass_through() {
    for (reply, code) in [
        (
            Reply::status(1, "", "Error: Could not get 'x' option.\n"),
            1,
        ),
        (Reply::status(3, "", ""), 3),
        // WP-CLI's own 255 arrives as 254 (the frame's epilogue).
        (Reply::status(254, "", "PHP Fatal error\n"), 254),
    ] {
        let site = RunSite::new(probed(), vec![reply]);
        let report = run(&manager(&[("one", &site)]), &["option", "get", "x"]).await;
        assert_eq!(report.exit_code(), code);
        // The command ended: the lock is released, whatever its status.
        assert_eq!(site.lock_ops(), ["take", "release"], "{code}");
    }
    // A real 255 is ssh's: apvm did not see the command end.
    let site = RunSite::new(probed(), vec![Reply::status(255, "", LOST)]);
    let report = run(&manager(&[("one", &site)]), &["option", "get", "x"]).await;
    assert_eq!(report.exit_code(), NOT_RUN);
}

#[tokio::test]
async fn a_lost_command_leaves_the_lock_read_only_or_not() {
    for args in [
        &["option", "update", "blogname", "x"][..],
        &["option", "get", "blogname"][..],
    ] {
        for reply in [Reply::timed_out(""), Reply::status(255, "", LOST)] {
            let site = RunSite::new(probed(), vec![reply]);
            let report = run(&manager(&[("one", &site)]), args).await;
            assert_eq!(report.exit_code(), NOT_RUN);
            assert!(matches!(
                error_code(&report),
                Code::Timeout | Code::SshConnectionLost
            ));
            // Nothing more is sent: no release.
            assert_eq!(site.lock_ops(), ["take"], "{args:?}");
            assert!(site.locked());
            let label = format!("'wp {}'", args.join(" "));
            let warnings = &report.sites[0].warnings;
            assert!(
                matches!(
                    &warnings[..],
                    [RunWarning::Lock(LockWarning::LeftInFlight { command, .. })]
                        if *command == label
                ),
                "{warnings:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_busy_lock_is_waited_for_then_site_locked_and_nothing_runs() {
    tokio::time::pause();
    let site = RunSite::new(probed(), Vec::new());
    site.site.with(|state| state.lock.busy = 1000);
    let steps = Mutex::new(Vec::new());
    let reporter = ClosureReporter::new(|event: &SiteEvent| {
        if let SiteEvent::SiteStep { step, .. } = event {
            steps.lock().unwrap().push(step.clone());
        }
    });
    let waiting = manager(&[("one", &site)]).with_lock_wait(Duration::from_secs(10));
    let request = WpRun::new(&["option", "get", "siteurl"]).unwrap();
    let report = waiting
        .run_wp(&Targets::all(), request, &reporter)
        .await
        .unwrap();
    assert_eq!(error_code(&report), Code::SiteLocked);
    assert_eq!(report.exit_code(), NOT_RUN);
    assert!(site.runs().is_empty());
    assert!(site.lock_ops().len() > 1, "{:?}", site.lock_ops());
    assert!(site.lock_ops().iter().all(|op| op == "take"));
    let steps = steps.into_inner().unwrap();
    assert!(
        steps
            .iter()
            .any(|step| step.starts_with("waiting for the site lock: ")),
        "{steps:?}"
    );
    assert!(!steps.contains(&"running".to_string()));
    // Freed while waiting: the command runs.
    let site = RunSite::new(probed(), Vec::new());
    site.site.with(|state| state.lock.busy = 2);
    let freed = manager(&[("one", &site)]).with_lock_wait(Duration::from_secs(60));
    let report = run(&freed, &["option", "get", "siteurl"]).await;
    assert_eq!(report.exit_code(), 0);
    assert_eq!(site.lock_ops(), ["take", "take", "take", "release"]);
}

#[tokio::test]
async fn release_problems_and_stale_locks_are_warnings() {
    let site = RunSite::new(probed(), Vec::new());
    site.site.with(|state| {
        state.lock.stale = true;
        state.lock.release_fails = true;
    });
    let report = run(&manager(&[("one", &site)]), &["cache", "flush"]).await;
    assert_eq!(report.exit_code(), 0);
    let warnings = &report.sites[0].warnings;
    assert!(
        matches!(
            &warnings[..],
            [
                RunWarning::Lock(LockWarning::StaleRemoved { .. }),
                RunWarning::Lock(LockWarning::ReleaseFailed { .. })
            ]
        ),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn a_lock_take_that_lost_its_connection_may_remain() {
    let site = RunSite::new(probed(), Vec::new());
    site.site.with(|state| state.lock.take_lost = true);
    let report = run(&manager(&[("one", &site)]), &["option", "get", "x"]).await;
    assert_eq!(error_code(&report), Code::SshConnectionLost);
    assert!(site.runs().is_empty());
    assert!(matches!(
        &report.sites[0].warnings[..],
        [RunWarning::Lock(LockWarning::MayRemain { .. })]
    ));
}

#[tokio::test]
async fn a_failed_probe_takes_no_lock_and_the_other_sites_run() {
    let one = RunSite::new(probed(), vec![Reply::ok("a\n")]);
    let unreachable = vec![Reply::Fails(Box::new(|| Error::Timeout {
        after: Duration::from_secs(10),
        started: false,
    }))];
    let two = RunSite::new(unreachable, Vec::new());
    let three = RunSite::new(probed(), vec![Reply::status(1, "", "Error: x\n")]);
    let manager = manager(&[("one", &one), ("two", &two), ("three", &three)]);
    let report = run(&manager, &["option", "get", "x"]).await;
    let sites: Vec<(&str, i32)> = report
        .sites
        .iter()
        .map(|site| (site.site.as_str(), site.exit_code()))
        .collect();
    assert_eq!(sites, [("one", 0), ("two", NOT_RUN), ("three", 1)]);
    assert_eq!(report.exit_code(), 1);
    assert!(two.lock_ops().is_empty());
    assert!(two.runs().is_empty());
    assert_eq!(output(&report).stdout, b"a\n");
}

#[tokio::test]
async fn a_may_write_command_needs_writes_allowed_before_anything_is_reached() {
    let site = RunSite::new(probed(), Vec::new());
    let manager = manager(&[("one", &site)]);
    let request = WpRun::new(&["plugin", "delete", "akismet"]).unwrap();
    let error = manager
        .run_wp(&Targets::all(), request, &NullReporter)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert!(site.runs().is_empty());
    assert!(site.lock_ops().is_empty());
    assert_eq!(site.site.state.lock().unwrap().probes.len(), 4);
    // Allowed: it runs, under the lock.
    let report = run(&manager, &["plugin", "delete", "akismet"]).await;
    assert_eq!(report.classification, WpClassification::MayWrite);
    assert_eq!(site.lock_ops(), ["take", "release"]);
}

#[tokio::test]
async fn the_timeout_is_the_requests_or_the_sites() {
    let site = RunSite::new(probed(), Vec::new());
    let manager = manager_with(&[("one", &site)], |site| {
        site.command_timeout_secs = Some(77);
    });
    let request = WpRun::new(&["option", "get", "x"])
        .unwrap()
        .with_timeout(5)
        .unwrap();
    manager
        .run_wp(&Targets::all(), request, &NullReporter)
        .await
        .unwrap();
    // The remote guard's deadline is the timeout + 5 s (plan §6.1 item 7).
    assert!(
        site.runs()[0].contains("exec sleep 10;"),
        "{}",
        site.runs()[0]
    );
    site.site.with(|state| state.probes.extend(probed()));
    let report = run(&manager, &["option", "get", "x"]).await;
    assert!(
        site.runs()[1].contains("exec sleep 82;"),
        "{}",
        site.runs()[1]
    );
    assert!(report.sites[0].warnings.is_empty());
    // A site setting past the cap is clamped, with a warning.
    let long = RunSite::new(probed(), Vec::new());
    let manager = manager_with(&[("one", &long)], |site| {
        site.command_timeout_secs = Some(3600);
    });
    let report = run(&manager, &["option", "get", "x"]).await;
    assert!(
        long.runs()[0].contains("exec sleep 1505;"),
        "{}",
        long.runs()[0]
    );
    assert_eq!(
        report.sites[0].warnings,
        [RunWarning::TimeoutClamped {
            configured: 3600,
            used: 1500
        }]
    );
}

/// A manager of sites `ids`, all on server `srv` (one fake), each record
/// changed by `edit`, one site at a time.
///
/// # Arguments
///
/// * `ids` - The site ids
/// * `fake` - The server
/// * `edit` - Changes to a site record, by id
fn one_server(ids: &[&str], fake: &Arc<RunSite>, edit: impl Fn(&str, &mut Site)) -> SiteManager {
    let mut inventory = Inventory::new();
    inventory
        .add_server(Server::new("srv", "203.0.113.1"))
        .unwrap();
    for id in ids {
        let mut site = Site::new(*id, "srv", "/var/www/single");
        site.url = Some(format!("http://{id}.test"));
        edit(id, &mut site);
        inventory.add_site(site).unwrap();
    }
    let fakes = HashMap::from([("srv".to_string(), Arc::clone(fake))]);
    // One site at a time: the fake answers probes from one queue.
    SiteManager::with_transports(
        inventory,
        hints(),
        Box::new(Fakes(fakes)),
        NonZeroUsize::MIN,
    )
    .with_lock_wait(Duration::ZERO)
}

#[tokio::test]
async fn sites_of_one_install_share_its_lock_with_a_warning() {
    let fake = RunSite::new(probed().into_iter().chain(probed()).collect(), Vec::new());
    let manager = one_server(&["a", "b"], &fake, |_, _| {});
    let report = run(&manager, &["option", "get", "x"]).await;
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(fake.runs().len(), 2);
    assert!(
        matches!(
            &report.batch_warnings[..],
            [PlanWarning::SameInstall { sites, plugins_dir }]
                if *sites == ["a", "b"] && plugins_dir == "/var/www/single/wp-content/plugins"
        ),
        "{:?}",
        report.batch_warnings
    );
}

#[tokio::test]
async fn sites_of_one_install_locking_it_in_different_places_never_run() {
    let fake = RunSite::new(probed().into_iter().chain(probed()).collect(), Vec::new());
    let manager = one_server(&["a", "b"], &fake, |id, site| {
        if id == "b" {
            site.remote_tmp_dir = Some("/var/tmp".into());
        }
    });
    let report = run(&manager, &["option", "get", "x"]).await;
    let codes: Vec<(&str, Code)> = report
        .sites
        .iter()
        .map(|site| (site.site.as_str(), site.result.as_ref().unwrap_err().code))
        .collect();
    assert_eq!(
        codes,
        [("a", Code::InvalidInput), ("b", Code::InvalidInput)]
    );
    let message = &report.sites[0].result.as_ref().unwrap_err().message;
    assert!(message.contains("lock it in different places"), "{message}");
    assert!(fake.runs().is_empty());
    assert!(fake.lock_ops().is_empty());
    assert!(report.batch_warnings.is_empty());
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn the_command_and_its_output_are_reported() {
    let site = RunSite::new(probed(), vec![Reply::status(2, "out\n", "err\n")]);
    let events = Mutex::new(Vec::new());
    let reporter = ClosureReporter::new(|event: &SiteEvent| {
        if let SiteEvent::Command { command, .. } = event
            && command.command.starts_with("wp ")
        {
            events.lock().unwrap().push(command.clone());
        }
    });
    let request = WpRun::new(&["eval", "echo 1;"]).unwrap().allow_writes(true);
    manager(&[("one", &site)])
        .run_wp(&Targets::all(), request, &reporter)
        .await
        .unwrap();
    let events = events.into_inner().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].command, "wp eval 'echo 1;'");
    assert_eq!(events[0].exit, Exit::Status(2));
    // stdout after the frame, without the nonce line.
    assert_eq!(events[0].stdout.text, "out\n");
}

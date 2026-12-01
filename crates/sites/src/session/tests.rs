//! Sessions over [`FakeTransport`]: commands run as the probed identity,
//! the transport's truncation reaches the parsers, plugin lists are bound
//! to their session, and transport failures keep their codes.

use super::*;
use crate::error::Code;
use crate::remote::fake::{FakeTransport, Reply};
use crate::remote::{BoxFuture, Captured, Delivery, Execution, Request, STDOUT_LIMIT};
use crate::wp::OutputDefect;
use crate::wp::probe::tests::{Host, happy, happy_with_user, site};

/// `plugin list`'s output on the harness's `single` site.
const LIST: &str = include_str!("../../tests/fixtures/wp/plugin-list-single.json");

/// A session opened against the fake, with `more` replies after the
/// probe's.
///
/// # Arguments
///
/// * `fake` - The transport (its replies start with the probe's)
async fn open(fake: &FakeTransport) -> Session<'_> {
    Session::open(fake, &site(|_| {})).await.unwrap()
}

/// The fake's replies: a probe, then `more`.
///
/// # Arguments
///
/// * `more` - The replies after the probe
fn replies(more: impl IntoIterator<Item = Reply>) -> Vec<Reply> {
    let mut replies = happy(&Host::deploy());
    replies.extend(more);
    replies
}

/// The script text of the fake's last call.
///
/// # Arguments
///
/// * `fake` - The transport
fn last_script(fake: &FakeTransport) -> String {
    match fake.calls().last().map(Request::delivery) {
        Some(Delivery::Stdin(script)) => script.text().to_string(),
        other => panic!("no stdin script: {other:?}"),
    }
}

#[tokio::test]
async fn commands_run_as_the_probed_identity() {
    let fake = FakeTransport::new(replies([Reply::status(1, "", "Error: nope\n")]));
    let session = open(&fake).await;
    assert_eq!(session.site_id(), "single");
    assert_eq!(
        session.identity(),
        &Identity::sudo("www-data", Some("www-data")).unwrap()
    );
    let run = session.run(&WpCommand::boot_check()).await.unwrap();
    // A non-zero exit is a result: the parser decides.
    assert_eq!((run.kind(), run.exit_code()), (CommandKind::BootCheck, 1));
    assert_eq!(run.output().stderr(), b"Error: nope\n");
    let script = last_script(&fake);
    assert!(script.contains("sudo -n -u 'www-data' -g 'www-data' -- env -u EDITOR"));
    assert!(script.contains("--url='http://single.test' 'option' 'get' 'siteurl'"));
    assert_eq!(
        fake.calls().last().unwrap().timeout(),
        crate::wp::probe::DEFAULT_TIMEOUT
    );
    assert!(format!("{session:?}").contains("single"));
}

#[tokio::test]
async fn plugin_lists_are_bound_to_their_session() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST)]));
    let session = open(&fake).await;
    let plugins = session.plugin_list().await.unwrap();
    assert_eq!(plugins.site_id(), "single");
    assert!(plugins.notices().is_empty());
    let akismet = Slug::new("akismet").unwrap();
    let target = plugins.resolve(&akismet).unwrap();
    assert_eq!(target.slug(), &akismet);
    let resolved = session.target(&target).unwrap();
    assert_eq!(resolved.row().version(), Some("5.7.2"));
    // Must-use rows never resolve for a command.
    assert!(
        plugins
            .resolve(&Slug::new("apvm-e2e-mu").unwrap())
            .is_none()
    );
    assert!(plugins.list().rows().len() >= 4);

    // Another session (another probe of the same site) refuses it.
    let other_fake = FakeTransport::new(happy(&Host::deploy()));
    let other = open(&other_fake).await;
    let error = other.target(&target).unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(
        error.to_string(),
        "invalid plugin target: target: 'akismet' was resolved in a plugin list of another \
         session, not site 'single''s"
    );
}

#[tokio::test]
async fn regular_plugins_are_bound_too() {
    let regular = include_str!("../../tests/fixtures/wp/regular-plugins-single.json");
    let fake = FakeTransport::new(replies([Reply::ok(regular)]));
    let session = open(&fake).await;
    let plugins = session.regular_plugins().await.unwrap();
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    assert!(session.target(&target).is_ok());
    assert!(last_script(&fake).contains("'eval'"));
}

#[tokio::test]
async fn unreadable_lists_and_transport_failures_are_errors() {
    let fake = FakeTransport::new(replies([
        Reply::ok("<html>maintenance</html>"),
        Reply::status(255, "", "Connection to x closed by remote host.\r\n"),
        Reply::timed_out(""),
    ]));
    let session = open(&fake).await;
    assert_eq!(
        session.plugin_list().await.unwrap_err().code(),
        Code::WpCommandFailed
    );
    assert_eq!(
        session.plugin_list().await.unwrap_err().code(),
        Code::SshConnectionLost
    );
    assert_eq!(
        session.plugin_list().await.unwrap_err().code(),
        Code::Timeout
    );
}

/// A transport that answers every call with a stdout cut at its limit
/// (after a complete-looking list).
struct CutStdout;

impl Transport for CutStdout {
    /// The nonce line and a list, flagged truncated.
    fn execute<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, crate::Result<Execution>> {
        let mut stdout = format!("\n{}\n", request.nonce()).into_bytes();
        stdout.extend(LIST.as_bytes());
        Box::pin(async move {
            Ok(Execution::new(
                request.nonce().clone(),
                Exit::Status(0),
                Captured::new(stdout, true),
                Captured::default(),
                true,
                Duration::from_millis(1),
            ))
        })
    }
}

#[tokio::test]
async fn a_cut_stdout_reaches_the_parser_as_truncated() {
    let fake = FakeTransport::new(happy(&Host::deploy()));
    let probe = probe::probe(&fake, &site(|_| {})).await.unwrap();
    let session = Session::new(&CutStdout, probe, Duration::from_secs(5));
    let run = session.run(&WpCommand::plugin_list()).await.unwrap();
    assert!(run.output().stdout_truncated());
    assert!(run.output().stdout().starts_with(b"[{"));
    assert!(STDOUT_LIMIT > LIST.len());
    let error = session.plugin_list().await.unwrap_err();
    assert!(
        matches!(
            error,
            Error::WpOutput {
                defect: OutputDefect::Truncated { .. },
                ..
            }
        ),
        "{error}"
    );
}

#[tokio::test]
async fn commands_naming_a_plugin_run_only_on_a_bound_target() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), Reply::ok("")]));
    let session = open(&fake).await;
    let plugins = session.plugin_list().await.unwrap();
    let akismet = Slug::new("akismet").unwrap();
    let target = plugins.resolve(&akismet).unwrap();
    let calls = fake.calls().len();

    // A list parsed outside the session cannot drive a mutation.
    let foreign = crate::wp::parse::plugin_list(&CommandOutput::new(0, LIST.as_bytes(), b""))
        .unwrap()
        .value;
    let unbound = foreign.resolve(&akismet).unwrap();
    let error = session
        .run(&WpCommand::activate(&unbound, ActivationScope::Site))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert!(
        error
            .to_string()
            .contains("'wp plugin activate' names a plugin"),
        "{error}"
    );
    assert_eq!(fake.calls().len(), calls, "nothing ran");

    // The bound target runs.
    let run = session
        .run_on(&target, TargetOp::Activate(ActivationScope::Site))
        .await
        .unwrap();
    assert_eq!(run.kind(), CommandKind::Activate);
    assert!(last_script(&fake).contains("'plugin' 'activate' 'akismet'"));

    // Another session's target is refused before anything runs.
    let other_fake = FakeTransport::new(happy(&Host::deploy()));
    let other = open(&other_fake).await;
    let error = other.run_on(&target, TargetOp::Delete).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(other_fake.remaining(), 0);
}

#[test]
fn every_target_op_builds_its_command() {
    let list = crate::wp::parse::plugin_list(&CommandOutput::new(0, LIST.as_bytes(), b""))
        .unwrap()
        .value;
    let target = list.resolve(&Slug::new("akismet").unwrap()).unwrap();
    let cases = [
        (TargetOp::RequiresPlugins, CommandKind::RequiresPlugins),
        (
            TargetOp::Activate(ActivationScope::Site),
            CommandKind::Activate,
        ),
        (
            TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::Load),
            CommandKind::Deactivate,
        ),
        (TargetOp::Uninstall, CommandKind::Uninstall),
        (TargetOp::Reset, CommandKind::Reset),
        (TargetOp::Delete, CommandKind::Delete),
    ];
    for (op, kind) in cases {
        let command = op.command(&target);
        assert_eq!(command.kind(), kind);
        assert!(kind.targets_plugin());
    }
    for kind in [
        CommandKind::PluginList,
        CommandKind::BootCheck,
        CommandKind::Install,
    ] {
        assert!(!kind.targets_plugin());
    }
}

/// Step W's `wp_user` when nobody may act on plugins.
const NOBODY: &str =
    r#"{"current":0,"current_login":null,"current_eligible":false,"pick":null,"pick_login":null}"#;

/// A session on `site` whose probe reported `wp_user`, with `more`
/// replies after the probe's.
///
/// # Arguments
///
/// * `site` - The site
/// * `wp_user` - Step W's `wp_user` object
/// * `more` - The replies after the probe
async fn user_session(
    site: &crate::inventory::ResolvedSite,
    wp_user: &str,
    more: impl IntoIterator<Item = Reply>,
) -> (FakeTransport, SiteProbe) {
    let mut replies = happy_with_user(&Host::deploy(), wp_user);
    replies.extend(more);
    let fake = FakeTransport::new(replies);
    let probe = probe::probe(&fake, site).await.unwrap();
    (fake, probe)
}

/// A staged package for `install`.
fn staged() -> crate::wp::StagedZip {
    crate::wp::StagedZip::new("/tmp", "apvm.Ab3dE6gH9k", 1).unwrap()
}

#[tokio::test]
async fn changes_act_as_the_wordpress_user_and_reads_do_not() {
    let fake = FakeTransport::new(replies([
        Reply::ok(LIST),
        Reply::ok(""),
        Reply::ok(""),
        Reply::ok("{}"),
        Reply::ok("http://single.test\n"),
        Reply::ok("WP-CLI 2.12.0\n"),
    ]));
    let session = open(&fake).await;
    // A read: no user.
    let plugins = session.plugin_list().await.unwrap();
    assert!(!last_script(&fake).contains("--user"));
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    // A change: the picked admin, by ID, right after --url.
    session
        .run_on(&target, TargetOp::Activate(ActivationScope::Site))
        .await
        .unwrap();
    assert!(
        last_script(&fake)
            .contains("--url='http://single.test' --user=1 'plugin' 'activate' 'akismet'"),
        "{}",
        last_script(&fake)
    );
    session
        .run(&WpCommand::install(
            &staged(),
            crate::wp::InstallMode::Fresh,
        ))
        .await
        .unwrap();
    assert!(last_script(&fake).contains("--user=1 'plugin' 'install'"));
    // Reads of a target, the boot check and `cli version`: no user.
    session
        .run_on(&target, TargetOp::RequiresPlugins)
        .await
        .unwrap();
    assert!(!last_script(&fake).contains("--user"));
    session.run(&WpCommand::boot_check()).await.unwrap();
    assert!(!last_script(&fake).contains("--user"));
    session.run(&WpCommand::cli_version()).await.unwrap();
    assert!(!last_script(&fake).contains("--user"));
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn a_configured_user_is_passed_by_its_id() {
    let site = site(|site| {
        site.wp_user = Some(crate::inventory::WpUser::Named("bob@example.com".into()));
    });
    let bob = r#"{"current":7,"current_login":"bob","current_eligible":true,"pick":1,"pick_login":"admin"}"#;
    let (fake, probe) = user_session(&site, bob, [Reply::ok(LIST), Reply::ok("")]).await;
    let session = Session::new(&fake, probe, Duration::from_secs(5));
    let plugins = session.plugin_list().await.unwrap();
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    session.run_on(&target, TargetOp::Delete).await.unwrap();
    let script = last_script(&fake);
    assert!(
        script.contains("--user=7 'plugin' 'delete' 'akismet'"),
        "{script}"
    );
    assert!(!script.contains("bob"), "the ID, never the name: {script}");
}

#[tokio::test]
async fn changes_without_a_wordpress_user_are_refused_before_anything_runs() {
    let (fake, probe) = user_session(&site(|_| {}), NOBODY, [Reply::ok(LIST)]).await;
    assert_eq!(probe.warnings, [crate::wp::ProbeWarning::WpUserMissing]);
    let session = Session::new(&fake, probe, Duration::from_secs(5));
    // Reads still work.
    let plugins = session.plugin_list().await.unwrap();
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    let calls = fake.calls().len();
    let ops = [
        TargetOp::Activate(ActivationScope::Site),
        TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::Load),
        TargetOp::Uninstall,
        TargetOp::Reset,
        TargetOp::Delete,
    ];
    for op in ops {
        let error = session.run_on(&target, op).await.unwrap_err();
        assert_eq!(error.code(), Code::WpUserMissing, "{op:?}");
    }
    let error = session
        .run(&WpCommand::install(
            &staged(),
            crate::wp::InstallMode::Fresh,
        ))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::WpUserMissing);
    assert_eq!(
        error.to_string(),
        "site 'single' has no WordPress user to run 'wp plugin install' as: no user may act on \
         plugins; set the site's wp_user to an administrator (a super admin on multisite), or \
         to false to run without a user"
    );
    assert_eq!(fake.calls().len(), calls, "nothing ran");
}

#[tokio::test]
async fn wp_user_false_runs_changes_without_a_user() {
    let site = site(|site| site.wp_user = Some(crate::inventory::WpUser::None));
    let (fake, probe) = user_session(&site, NOBODY, [Reply::ok(LIST), Reply::ok("")]).await;
    assert_eq!(probe.warnings, []);
    let session = Session::new(&fake, probe, Duration::from_secs(5));
    let plugins = session.plugin_list().await.unwrap();
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    session.run_on(&target, TargetOp::Uninstall).await.unwrap();
    let script = last_script(&fake);
    assert!(
        script.contains("'plugin' 'uninstall' 'akismet'"),
        "{script}"
    );
    assert!(!script.contains("--user"), "{script}");
}

#[test]
fn only_changes_carry_a_user() {
    let id = NonZeroU64::new(5).unwrap();
    let kinds = [
        (CommandKind::PluginList, false),
        (CommandKind::CliVersion, false),
        (CommandKind::SiteFacts, false),
        (CommandKind::RequiresPlugins, false),
        (CommandKind::RegularPlugins, false),
        (CommandKind::BootCheck, false),
        (CommandKind::Activate, true),
        (CommandKind::Deactivate, true),
        (CommandKind::Uninstall, true),
        (CommandKind::Reset, true),
        (CommandKind::Delete, true),
        (CommandKind::Install, true),
    ];
    for (kind, change) in kinds {
        // With a user: changes carry it, nothing else does.
        let expected = change.then_some(id);
        assert_eq!(
            command_user(kind, Some(id), false),
            Ok(expected),
            "{kind:?}"
        );
        assert_eq!(command_user(kind, Some(id), true), Ok(expected), "{kind:?}");
        // Without one: changes are refused unless the site opts out.
        let missing = if change { Err(()) } else { Ok(None) };
        assert_eq!(command_user(kind, None, false), missing, "{kind:?}");
        assert_eq!(command_user(kind, None, true), Ok(None), "{kind:?}");
    }
}

#[tokio::test]
async fn a_command_may_be_given_its_own_timeout_and_plugin_commands_still_need_run_on() {
    let site = site(|_| {});
    let (fake, probe) = user_session(&site, NOBODY, [Reply::ok(""), Reply::ok("")]).await;
    let probes = fake.calls().len();
    let session = Session::new(&fake, probe, Duration::from_secs(5));
    let long = Duration::from_secs(900);
    session
        .run_with_timeout(&WpCommand::cli_version(), long)
        .await
        .unwrap();
    session.run(&WpCommand::cli_version()).await.unwrap();
    let timeouts: Vec<Duration> = fake.calls()[probes..]
        .iter()
        .map(crate::remote::Request::timeout)
        .collect();
    assert_eq!(timeouts, [long, Duration::from_secs(5)]);
    // A plugin command is refused there as by `run`: nothing is sent.
    let plugins =
        crate::wp::parse::plugin_list(&crate::wp::CommandOutput::new(0, LIST.as_bytes(), b""))
            .unwrap()
            .value;
    let row = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    let error = session
        .run_with_timeout(&WpCommand::delete(&row), long)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(fake.calls().len(), probes + 2);
}

#[tokio::test]
async fn a_subsite_command_replaces_the_sites_url_and_keeps_its_guards() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), Reply::ok("")]));
    let session = open(&fake).await;
    let plugins = session.plugin_list().await.unwrap();
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    let op = TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::Load);
    let run = session
        .run_on_subsite(&target, "http://single.test/sub1/", op)
        .await
        .unwrap();
    assert_eq!(run.kind(), CommandKind::Deactivate);
    let script = last_script(&fake);
    // One `--url`, the subsite's, and the WordPress user as for any change.
    assert_eq!(script.matches("--url=").count(), 1, "{script}");
    assert!(
        script
            .contains("--url='http://single.test/sub1/' --user=1 'plugin' 'deactivate' 'akismet'"),
        "{script}"
    );
    let calls = fake.calls().len();
    // A URL that breaks the rule, and another session's target: refused
    // before anything runs.
    let error = session
        .run_on_subsite(&target, "ftp://single.test/", op)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    let other_fake = FakeTransport::new(happy(&Host::deploy()));
    let other = open(&other_fake).await;
    let error = other
        .run_on_subsite(&target, "http://single.test/sub1/", op)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!((fake.calls().len(), other_fake.remaining()), (calls, 0));
}

#[tokio::test]
async fn a_read_on_a_subsite_replaces_the_sites_url_and_names_no_user() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), Reply::ok("{}")]));
    let session = open(&fake).await;
    let plugins = session.plugin_list().await.unwrap();
    let command = WpCommand::subsite_activations();
    let run = session
        .run_at(&command, "http://single.test/sub1/")
        .await
        .unwrap();
    assert_eq!(run.kind(), CommandKind::SubsiteActivations);
    let script = last_script(&fake);
    assert_eq!(script.matches("--url=").count(), 1, "{script}");
    assert!(
        script.contains("--url='http://single.test/sub1/' 'eval'"),
        "{script}"
    );
    assert!(!script.contains("--user="), "{script}");
    let calls = fake.calls().len();
    // A URL that breaks the rule, and a command that names a plugin:
    // refused before anything runs.
    let error = session
        .run_at(&command, "ftp://single.test/")
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    let target = plugins.resolve(&Slug::new("akismet").unwrap()).unwrap();
    let resolved = session.target(&target).unwrap();
    let error = session
        .run_at(
            &WpCommand::requires_plugins(resolved),
            "http://single.test/sub1/",
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(fake.calls().len(), calls);
}

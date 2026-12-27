//! Command events: labels, and which failures are reported.

use std::sync::Mutex;

use super::*;
use crate::ops::apply::tests::slug;
use crate::remote::fake::{FakeTransport, Reply};
use crate::remote::{FileMode, Identity, WpCli};
use crate::wp::{ActivationScope, DeactivateMode};

/// The events of a test.
#[derive(Default)]
struct Events(Mutex<Vec<SiteEvent>>);

impl SiteReporter for Events {
    fn report(&self, event: &SiteEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

#[test]
fn labels_name_the_command_and_its_plugin() {
    let akismet = slug("akismet");
    let table = [
        (TargetOp::RequiresPlugins, "wp plugin get akismet"),
        (
            TargetOp::Activate(ActivationScope::Network),
            "wp plugin activate akismet",
        ),
        (
            TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::NoLoad),
            "wp plugin deactivate akismet",
        ),
        (TargetOp::Uninstall, "wp plugin uninstall akismet"),
        (TargetOp::Reset, "wp plugin uninstall akismet --skip-delete"),
        (TargetOp::Delete, "wp plugin delete akismet"),
    ];
    for (op, want) in table {
        assert_eq!(target_label(op, &akismet), want, "{op:?}");
    }
    assert_eq!(read_label(Read::List), "wp plugin list");
    assert_eq!(read_label(Read::Regular), "wp eval REGULAR_PLUGINS");
}

#[test]
fn subsite_labels_name_the_other_sites_url() {
    let op = TargetOp::Deactivate(ActivationScope::Site, DeactivateMode::Load);
    assert_eq!(
        subsite_label(op, &slug("akismet"), "http://n.test/two/"),
        "wp --url=http://n.test/two/ plugin deactivate akismet"
    );
    assert_eq!(PLUGIN_HEADERS, "wp eval PLUGIN_HEADERS");
    assert_eq!(SUBSITE_ACTIVATIONS, "wp eval SUBSITE_ACTIVATIONS");
}

#[test]
fn a_failed_call_is_reported_with_its_exit_and_a_local_failure_is_not() {
    let events = Events::default();
    let commands = SiteCommands::new(&events, "one");
    let timeout = Error::Timeout {
        after: Duration::from_secs(300),
        started: true,
    };
    let result: Result<()> = commands.reported("wp plugin delete akismet", Err(timeout));
    assert_eq!(result.map_err(|e| e.code()), Err(crate::Code::Timeout));
    // Nothing was sent: no command event.
    let refused = Error::WpUserMissing {
        site: "one".into(),
        command: "plugin delete",
    };
    let _ = commands.reported::<()>("wp plugin delete akismet", Err(refused));
    let _ = commands.reported("wp plugin list", Ok(()));
    let events = events.0.lock().unwrap();
    let [SiteEvent::Command { site, command }] = events.as_slice() else {
        panic!("one event: {events:?}");
    };
    assert_eq!(site, "one");
    assert_eq!(command.command, "wp plugin delete akismet");
    assert_eq!(command.exit, Exit::TimedOut);
    assert!(command.stderr.text.contains("may have run in part"));
    assert!(command.stdout.text.is_empty());
}

#[test]
fn an_install_is_labelled_with_its_staged_zip() {
    let zip = crate::remote::StagedZip::new("/tmp", "apvm.Ab3dE6gH9k", 2).unwrap();
    assert_eq!(
        install_label(&zip, InstallMode::Fresh),
        "wp plugin install /tmp/apvm.Ab3dE6gH9k/package-2.zip"
    );
    assert_eq!(
        install_label(&zip, InstallMode::Replace),
        "wp plugin install /tmp/apvm.Ab3dE6gH9k/package-2.zip --force"
    );
}

/// The event of a call through a [`Recorder`] that `hides` its output, whose
/// command prints `stderr` and fails.
async fn recorded(hides: bool, stderr: &str) -> CommandEvent {
    let transport = FakeTransport::new([Reply::status(1, "out", stderr)]);
    let events = Events::default();
    let commands = SiteCommands::new(&events, "one");
    let recorder = commands.recording(&transport, SITE_LOCK);
    recorder.set("staging verify", hides);
    let wp = WpCli::new(&["wp".into()], FileMode::new(0o755).unwrap(), "/srv/wp").unwrap();
    let script = Script::wp(Nonce::random(), &Identity::Login, &wp);
    let _ = call(&recorder, script, Duration::from_secs(1)).await;
    let mut events = events.0.lock().unwrap();
    match events.pop() {
        Some(SiteEvent::Command { command, .. }) if events.is_empty() => command,
        other => panic!("one command event: {other:?}, {events:?}"),
    }
}

#[tokio::test]
async fn a_hidden_output_is_neither_in_the_stdout_nor_in_the_stderr() {
    let hidden = recorded(true, "a hash").await;
    assert_eq!(hidden.command, "staging verify");
    assert_eq!(hidden.exit, Exit::Status(1));
    assert_eq!(hidden.stdout.text, HIDDEN_OUTPUT);
    assert_eq!(hidden.stderr.text, HIDDEN_OUTPUT);
    // Nothing to hide: an event must not claim that there was something.
    assert_eq!(recorded(true, "").await.stderr.text, "");
    let told = recorded(false, "a hash").await;
    assert!(told.stdout.text.ends_with("out"), "{told:?}");
    assert_eq!(told.stderr.text, "a hash");
}

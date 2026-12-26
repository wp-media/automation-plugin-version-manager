//! Tests of `apvm site unlock` over a fake lock reader.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use apvm_sites::inventory::io;
use apvm_sites::{Error, Server, Site};
use clap::Parser;
use tempfile::TempDir;

use super::*;
use crate::commands::inventory::{ABORTED, Recorder};
use crate::commands::remote::tests::{FakeRemote, block_on};

/// What a [`FakeLocks`] answers, and what it was asked.
#[derive(Debug)]
struct Script {
    /// The lock `holder` shows (`None`: no lock).
    holder: Option<String>,
    /// Whether that lock is the identity's own directory.
    mine: bool,
    /// Why its removal would be refused, if it would.
    refusal: Option<LockFailure>,
    /// What `unlock` ends with.
    removal: Unlocked,
    /// Fail `holder` with this (unreachable) instead.
    unreachable: bool,
    /// Fail `unlock` with this (the connection lost) instead.
    lost: bool,
    /// The calls, in order (`holder:<site>`, `unlock:<site>:<key>`).
    calls: Vec<String>,
}

/// A [`SiteLocks`] that answers from a script shared with the test.
#[derive(Debug, Clone)]
pub(crate) struct FakeLocks(Rc<RefCell<Script>>);

impl Default for FakeLocks {
    /// No lock anywhere.
    fn default() -> Self {
        Self(Rc::new(RefCell::new(Script {
            holder: None,
            mine: true,
            refusal: None,
            removal: Unlocked::Absent,
            unreachable: false,
            lost: false,
            calls: Vec::new(),
        })))
    }
}

impl FakeLocks {
    /// A lock described as `text`, whose removal ends as `removal`.
    ///
    /// # Arguments
    ///
    /// * `text` - Its description
    /// * `removal` - How removing it ends
    pub(crate) fn held(text: &str, removal: Unlocked) -> Self {
        let locks = Self::default();
        {
            let mut script = locks.0.borrow_mut();
            script.holder = Some(text.into());
            script.removal = removal;
        }
        locks
    }

    /// The calls so far.
    pub(crate) fn calls(&self) -> Vec<String> {
        self.0.borrow().calls.clone()
    }
}

impl SiteLocks for FakeLocks {
    fn holder<'a>(
        &'a self,
        site: &'a str,
    ) -> LocalFuture<'a, apvm_sites::Result<Option<ShownLock>>> {
        let mut script = self.0.borrow_mut();
        script.calls.push(format!("holder:{site}"));
        let answer = if script.unreachable {
            Err(timeout())
        } else {
            Ok(script.holder.clone().map(|text| ShownLock {
                text,
                mine: script.mine,
                refusal: script.refusal.clone(),
                key: 7,
            }))
        };
        Box::pin(async move { answer })
    }

    fn unlock<'a>(
        &'a self,
        site: &'a str,
        shown: &'a ShownLock,
    ) -> LocalFuture<'a, apvm_sites::Result<Unlocked>> {
        let mut script = self.0.borrow_mut();
        script.calls.push(format!("unlock:{site}:{}", shown.key));
        let removal = script.removal.clone();
        let answer = if script.lost {
            Err(timeout())
        } else {
            Ok(removal)
        };
        Box::pin(async move { answer })
    }
}

/// A command that did not end in time.
fn timeout() -> Error {
    Error::Timeout {
        after: std::time::Duration::from_secs(1),
        started: false,
    }
}

/// An inventory file with site `shop` on server `eu`.
struct Fixture {
    /// Keeps the directory alive.
    _dir: TempDir,
    /// The inventory file.
    path: PathBuf,
}

impl Fixture {
    /// The fixture.
    fn new() -> Self {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("inventory.json");
        let mut inventory = Inventory::new();
        inventory
            .add_server(Server::new("eu", "203.0.113.10"))
            .expect("server");
        inventory
            .add_site(Site::new("shop", "eu", "/var/www/shop"))
            .expect("site");
        io::save(&path, &inventory).expect("save");
        Self { _dir: dir, path }
    }

    /// `apvm site unlock <id>` (with `-y` when `yes`) over `locks`,
    /// answering a question with `answer`.
    fn run(
        &self,
        id: &str,
        yes: bool,
        answer: Option<bool>,
        locks: &FakeLocks,
    ) -> (Result<(), Failure>, Recorder) {
        let args = UnlockArgs {
            id: id.into(),
            yes,
            json: false,
        };
        let mut recorder = Recorder::new();
        let result = recorder.run(answer, |console| {
            let reader = locks.clone();
            block_on(unlock(&self.path, &args, console, move |_| {
                Ok(Box::new(reader) as Box<dyn SiteLocks>)
            }))
        });
        (result, recorder)
    }

    /// `apvm site unlock <args> --json` over `locks`, as `main` runs it (the
    /// document of a failure included), its question answered by `ask`.
    fn json(
        &self,
        args: &[&str],
        ask: impl FnMut(&str) -> std::io::Result<Option<bool>>,
        locks: &FakeLocks,
    ) -> (Result<(), Failure>, Recorder) {
        let args = [&["apvm", "site", "unlock"], args, &["--json"]].concat();
        let crate::Commands::Site(command) =
            crate::Cli::try_parse_from(args).expect("it parses").command
        else {
            panic!("a site command");
        };
        let remote = FakeRemote::healthy().with_locks(locks.clone());
        let mut recorder = Recorder::new();
        let result = recorder.run_asking(ask, |console| {
            block_on(command.run(&self.path, console, &remote))
        });
        (result, recorder)
    }
}

/// The lock every test shows.
const HOLDER: &str = "held by 'qa@laptop' (uid 33, pid 42, activate) since 2026-11-30T10:00:00Z";

#[test]
fn a_held_lock_is_shown_asked_about_and_only_that_lock_removed() {
    let fixture = Fixture::new();
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    let (result, recorder) = fixture.run("shop", false, Some(true), &locks);
    result.expect("removed");
    assert_eq!(
        recorder.out,
        format!("Site 'shop' is locked: {HOLDER}.\nRemoved the lock of site 'shop'.\n")
    );
    assert_eq!(recorder.asked, ["Remove this lock of site 'shop'? [y/N]"]);
    // The removal names the lock that was shown.
    assert_eq!(locks.calls(), ["holder:shop", "unlock:shop:7"]);
}

#[test]
fn yes_removes_without_asking_and_a_lock_gone_meanwhile_is_fine() {
    let fixture = Fixture::new();
    let locks = FakeLocks::held(HOLDER, Unlocked::Absent);
    let (result, recorder) = fixture.run("shop", true, None, &locks);
    result.expect("nothing to remove");
    assert!(recorder.asked.is_empty());
    assert!(
        recorder
            .out
            .ends_with("The lock of site 'shop' was already gone: nothing removed.\n"),
        "{}",
        recorder.out
    );
}

#[test]
fn no_lock_means_nothing_to_ask_or_remove() {
    let fixture = Fixture::new();
    let locks = FakeLocks::default();
    let (result, recorder) = fixture.run("shop", false, None, &locks);
    result.expect("exit 0");
    assert_eq!(
        recorder.out,
        "Site 'shop' has no lock: nothing to remove.\n"
    );
    assert!(recorder.asked.is_empty());
    assert_eq!(locks.calls(), ["holder:shop"]);
}

#[test]
fn declined_or_without_a_terminal_nothing_is_removed() {
    let fixture = Fixture::new();
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    let (result, recorder) = fixture.run("shop", false, Some(false), &locks);
    result.expect("declined: exit 0");
    assert!(recorder.out.ends_with(ABORTED), "{}", recorder.out);
    assert_eq!(locks.calls(), ["holder:shop"]);
    // No terminal: refused with how to go ahead.
    let (result, _) = fixture.run("shop", false, None, &locks);
    let failure = result.unwrap_err();
    assert_eq!(failure.code(), "confirmation_required");
    assert!(failure.to_string().contains("pass -y (--yes)"), "{failure}");
    assert_eq!(locks.calls(), ["holder:shop", "holder:shop"]);
}

#[test]
fn a_replaced_or_foreign_lock_is_left_alone_with_site_locked() {
    let fixture = Fixture::new();
    let cases = [
        (
            Unlocked::Changed(Some("held by 'other@host' (uid 33)".into())),
            "changed since it was shown (now held by 'other@host' (uid 33)); nothing removed",
        ),
        (
            Unlocked::Changed(None),
            "changed since it was shown (now held by another run); nothing removed",
        ),
        (
            Unlocked::NotOurs("not a directory (owned by uid 0)".into()),
            "is not the site identity's lock (not a directory (owned by uid 0)); nothing removed",
        ),
    ];
    for (removal, message) in cases {
        let locks = FakeLocks::held(HOLDER, removal);
        let (result, _) = fixture.run("shop", true, None, &locks);
        let failure = result.unwrap_err();
        assert_eq!((failure.exit_code(), failure.code()), (1, "site_locked"));
        assert!(failure.to_string().contains(message), "{failure}");
    }
}

#[test]
fn an_entry_not_the_identity_s_is_refused_before_asking_even_without_a_terminal() {
    let fixture = Fixture::new();
    let foreign = "held by ? (uid 0)";
    let locks = FakeLocks::held(foreign, Unlocked::Removed);
    locks.0.borrow_mut().mine = false;
    for yes in [false, true] {
        let (result, recorder) = fixture.run("shop", yes, None, &locks);
        let failure = result.unwrap_err();
        assert_eq!((failure.exit_code(), failure.code()), (1, "site_locked"));
        assert!(
            failure
                .to_string()
                .contains("is not the site identity's lock (held by ? (uid 0)); nothing removed"),
            "{failure}"
        );
        assert_eq!(recorder.out, format!("Site 'shop' is locked: {foreign}.\n"));
        assert!(recorder.asked.is_empty(), "nothing is asked");
    }
    // Never sent to the removal.
    assert_eq!(locks.calls(), ["holder:shop", "holder:shop"]);
}

#[test]
fn a_lock_whose_token_cannot_be_read_is_refused_before_asking() {
    let fixture = Fixture::new();
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    let failure = LockFailure::Unidentified {
        path: "/tmp/apvm-lock-x".into(),
    };
    locks.0.borrow_mut().refusal = Some(failure.clone());
    for yes in [false, true] {
        let (result, recorder) = fixture.run("shop", yes, Some(true), &locks);
        let refused = result.unwrap_err();
        assert_eq!((refused.exit_code(), refused.code()), (1, "site_locked"));
        assert_eq!(refused.to_string(), failure.to_string());
        assert_eq!(recorder.out, shown_line());
        assert!(recorder.asked.is_empty(), "nothing is asked");
    }
    let (_, recorder) = fixture.json(&["shop"], |_| Ok(Some(true)), &locks);
    let document = recorder.document();
    assert_eq!(document["error"]["code"], "site_locked");
    assert_eq!(document["error"]["message"], failure.to_string());
    assert_eq!(document["notices"], serde_json::json!([holder_notice()]));
    assert!(recorder.asked.is_empty());
    // Never sent to the removal.
    assert_eq!(locks.calls(), ["holder:shop"; 3]);
}

#[test]
fn an_unknown_site_is_refused_before_connecting_and_a_failed_read_fails() {
    let fixture = Fixture::new();
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    let (result, _) = fixture.run("ghost", true, None, &locks);
    let failure = result.unwrap_err();
    assert_eq!(failure.code(), "invalid_input");
    assert!(failure.to_string().contains("'ghost'"), "{failure}");
    assert!(locks.calls().is_empty(), "nothing was reached");
    locks.0.borrow_mut().unreachable = true;
    let (result, recorder) = fixture.run("shop", true, None, &locks);
    assert_eq!(result.unwrap_err().code(), "timeout");
    assert!(recorder.out.is_empty());
}

#[test]
fn removals_read_as_holders_text() {
    assert_eq!(Unlocked::from(Removal::Removed), Unlocked::Removed);
    assert_eq!(Unlocked::from(Removal::Absent), Unlocked::Absent);
    assert_eq!(
        Unlocked::from(Removal::Changed(None)),
        Unlocked::Changed(None)
    );
}

#[test]
fn a_lock_left_alone_keeps_what_to_do_as_a_hint() {
    let fixture = Fixture::new();
    for (removal, hint) in [
        (Unlocked::Changed(None), Some(CHANGED_HINT)),
        (Unlocked::NotOurs("x".into()), Some(NOT_OURS_HINT)),
        (Unlocked::Removed, None),
        (Unlocked::Absent, None),
    ] {
        let locks = FakeLocks::held(HOLDER, removal);
        let (result, recorder) = fixture.run("shop", true, None, &locks);
        let kept: Vec<&str> = recorder.notices.iter().map(|n| &*n.message).collect();
        assert_eq!(kept, Vec::from_iter(hint));
        if let Some(hint) = hint {
            assert!(result.unwrap_err().to_string().ends_with(hint));
        }
    }
}

// ── the `--json` documents ───────────────────────────────────────────────

/// Nobody can be asked.
fn no_terminal(_: &str) -> std::io::Result<Option<bool>> {
    Ok(None)
}

/// What stderr shows of the lock [`HOLDER`] holds.
fn shown_line() -> String {
    format!("Site 'shop' is locked: {HOLDER}.\n")
}

/// The `lock_holder` notice of the lock [`HOLDER`] holds.
fn holder_notice() -> serde_json::Value {
    serde_json::json!({"kind": "lock_holder", "message": HOLDER})
}

#[test]
fn json_has_one_document_for_each_end_of_a_removal() {
    let fixture = Fixture::new();
    let other = "held by 'other@host' (uid 33)";
    for (removal, ok, outcome, holder, hint) in [
        (Unlocked::Removed, true, "removed", Some(HOLDER), None),
        (Unlocked::Absent, true, "already_gone", Some(HOLDER), None),
        (
            Unlocked::Changed(Some(other.into())),
            false,
            "changed",
            Some(other),
            Some(CHANGED_HINT),
        ),
        (
            Unlocked::Changed(None),
            false,
            "changed",
            None,
            Some(CHANGED_HINT),
        ),
        // Replaced by an entry of another account since it was shown.
        (
            Unlocked::NotOurs("held by ? (uid 0)".into()),
            false,
            "not_ours",
            Some("held by ? (uid 0)"),
            Some(NOT_OURS_HINT),
        ),
    ] {
        let locks = FakeLocks::held(HOLDER, removal);
        let (result, recorder) = fixture.json(&["shop", "-y"], no_terminal, &locks);
        let mut expected = serde_json::json!({"schema": 1, "ok": ok, "site": "shop",
            "outcome": outcome, "holder": holder});
        // `holder` is not the lock shown.
        if let Some(hint) = hint {
            expected["notices"] =
                serde_json::json!([holder_notice(), {"kind": "hint", "message": hint}]);
        }
        assert_eq!(recorder.document(), expected);
        let failed = result.map_err(|failure| (failure.exit_code(), failure.code()));
        assert_eq!(failed.err(), (!ok).then_some((1, "site_locked")));
        assert_eq!(recorder.err, shown_line());
        assert!(recorder.asked.is_empty());
        assert_eq!(locks.calls(), ["holder:shop", "unlock:shop:7"]);
    }
}

#[test]
fn json_without_a_lock_or_with_anothers_asks_and_removes_nothing() {
    let fixture = Fixture::new();
    let locks = FakeLocks::default();
    let (result, recorder) = fixture.json(&["shop"], no_terminal, &locks);
    result.expect("exit 0");
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "ok": true, "site": "shop", "outcome": "no_lock",
            "holder": null})
    );
    assert_eq!(recorder.err, "");
    let foreign = "held by ? (uid 0)";
    let locks = FakeLocks::held(foreign, Unlocked::Removed);
    locks.0.borrow_mut().mine = false;
    let (result, recorder) = fixture.json(&["shop"], no_terminal, &locks);
    assert_eq!(result.map_err(|f| f.code()), Err("site_locked"));
    // `holder` says who holds the lock shown.
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "ok": false, "site": "shop", "outcome": "not_ours",
            "holder": foreign, "notices": [{"kind": "hint", "message": NOT_OURS_HINT}]})
    );
    assert!(recorder.asked.is_empty());
    assert_eq!(locks.calls(), ["holder:shop"]);
}

#[test]
fn json_shows_the_holder_on_stderr_before_it_asks() {
    let fixture = Fixture::new();
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    let args = UnlockArgs {
        id: "shop".into(),
        yes: false,
        json: true,
    };
    let told = RefCell::new(String::new());
    let mut out = |text: &str| told.borrow_mut().push_str(&format!("OUT {text}"));
    let mut err = |text: &str| told.borrow_mut().push_str(text);
    let mut ask = |question: &str| {
        told.borrow_mut().push_str(&format!("{question}\n"));
        Ok(Some(true))
    };
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        ask: &mut ask,
        notices: Vec::new(),
    };
    let reader = locks.clone();
    let result = block_on(unlock(&fixture.path, &args, &mut console, move |_| {
        Ok(Box::new(reader) as Box<dyn SiteLocks>)
    }));
    result.expect("removed");
    let told = told.into_inner();
    let question = "Remove this lock of site 'shop'? [y/N]\n";
    assert!(
        told.starts_with(&format!("{}{question}OUT {{\n", shown_line())),
        "{told}"
    );
}

#[test]
fn json_removes_nothing_unless_it_is_confirmed() {
    let fixture = Fixture::new();
    // Declined.
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    let (result, recorder) = fixture.json(&["shop"], |_| Ok(Some(false)), &locks);
    result.expect("declined: exit 0");
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "operation": "site unlock", "aborted": true, "ok": true,
            "notices": [holder_notice()]})
    );
    assert_eq!(recorder.err, format!("{}{ABORTED}", shown_line()));
    assert_eq!(locks.calls(), ["holder:shop"]);
    // Nobody to ask, or a question that fails.
    let broken = |_: &str| Err(std::io::Error::other("closed"));
    for ask in [
        no_terminal as fn(&str) -> std::io::Result<Option<bool>>,
        broken,
    ] {
        let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
        let (result, recorder) = fixture.json(&["shop"], ask, &locks);
        assert_eq!(result.map_err(|f| f.code()), Err("confirmation_required"));
        let doc = recorder.document();
        assert_eq!(doc["error"]["code"], "confirmation_required");
        assert_eq!(doc["notices"], serde_json::json!([holder_notice()]));
        assert_eq!(recorder.err, shown_line());
        assert_eq!(locks.calls(), ["holder:shop"]);
    }
}

#[test]
fn json_of_a_failed_command_is_one_error_document() {
    let fixture = Fixture::new();
    // The removal fails: the document says which lock it was about.
    let locks = FakeLocks::held(HOLDER, Unlocked::Removed);
    locks.0.borrow_mut().lost = true;
    let (result, recorder) = fixture.json(&["shop", "-y"], no_terminal, &locks);
    assert_eq!(result.map_err(|f| f.code()), Err("timeout"));
    let doc = recorder.document();
    assert_eq!(doc["error"]["code"], "timeout");
    assert_eq!(doc["notices"], serde_json::json!([holder_notice()]));
    // The lock could not be read, or the site is unknown: there is none to
    // tell.
    locks.0.borrow_mut().unreachable = true;
    for (id, code, kinds) in [
        ("shop", "timeout", &[][..]),
        ("ghost", "invalid_input", &[HINT]),
    ] {
        let (_, recorder) = fixture.json(&[id, "-y"], no_terminal, &locks);
        assert_eq!(recorder.document()["error"]["code"], code);
        assert_eq!(recorder.notice_kinds(), kinds);
        assert_eq!(recorder.err, "");
    }
}

//! Tests of `apvm site unlock` over a fake lock reader.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use apvm_sites::inventory::io;
use apvm_sites::{Error, Server, Site};
use tempfile::TempDir;

use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::remote::tests::block_on;

/// What a [`FakeLocks`] answers, and what it was asked.
#[derive(Debug)]
struct Script {
    /// The lock `holder` shows (`None`: no lock).
    holder: Option<String>,
    /// Whether that lock is the identity's own directory.
    mine: bool,
    /// What `unlock` ends with.
    removal: Unlocked,
    /// Fail `holder` with this (unreachable) instead.
    unreachable: bool,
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
            removal: Unlocked::Absent,
            unreachable: false,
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
            Err(Error::Timeout {
                after: std::time::Duration::from_secs(1),
                started: false,
            })
        } else {
            let mine = script.mine;
            Ok(script
                .holder
                .clone()
                .map(|text| ShownLock { text, mine, key: 7 }))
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
        Box::pin(async move { Ok(removal) })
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
        let args = UnlockArgs { id: id.into(), yes };
        let mut recorder = Recorder::new();
        let result = recorder.run(answer, |console| {
            let reader = locks.clone();
            block_on(unlock(&self.path, &args, console, move |_| {
                Ok(Box::new(reader) as Box<dyn SiteLocks>)
            }))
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

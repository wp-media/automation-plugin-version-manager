//! The site lock over [`FakeTransport`]: the wait (tokio's paused clock,
//! so delays are exact and never real), a stale lock broken, every
//! failure's code and whether the lock may remain, release outcomes,
//! leaving a lock after an in-flight command, reading and removing.

use std::sync::Mutex;

use super::*;
use crate::error::Code;
use crate::remote::Delivery;
use crate::remote::fake::{FakeStep, FakeTransport, Reply};
use crate::wp::probe::tests::{Host, happy, site};

/// Another holder's lock, as the script describes it.
const OTHER: &str = "lock 33\n| token=0123456789abcdef0123456789abcdef\n| by=other@host\n\
                     | pid=7\n| operation=delete\n| started=2026-11-30T10:00:00Z\n";
/// The lock's path in these tests.
const PATH: &str = "/tmp/apvm-lock-3b45ea6d50e5c651";

/// The site `www-data` (uid 33) locks, in `/tmp`.
fn lock_site() -> LockSite {
    LockSite {
        identity: Identity::sudo("www-data", Some("www-data")).unwrap(),
        uid: 33,
        tmp: "/tmp".into(),
        name: LockName::of("/var/www/single/wp-content/plugins"),
        path: PATH.into(),
        timeout: Duration::from_secs(30),
    }
}

/// One lock command's answer.
///
/// # Arguments
///
/// * `status` - Its exit status
/// * `stdout` - What it printed
fn answer(status: i32, stdout: &str) -> Reply {
    Reply::Steps(vec![FakeStep::status(status, stdout, "")])
}

/// One lock command's answer with a message.
///
/// # Arguments
///
/// * `status` - Its exit status
/// * `stderr` - Its messages
fn complained(status: i32, stderr: &str) -> Reply {
    Reply::Steps(vec![FakeStep::status(status, "", stderr)])
}

/// The holder these tests take the lock as.
fn holder() -> HolderInfo {
    HolderInfo::new("me@host", 4242, "activate")
}

/// The stdin script of `request`.
///
/// # Arguments
///
/// * `request` - A call
fn script_text(request: &crate::remote::Request) -> String {
    match request.delivery() {
        Delivery::Stdin(script) => script.text().to_string(),
        other => panic!("not a stdin script: {other:?}"),
    }
}

/// Take the lock on `fake`, waiting up to `wait`, recording each holder
/// passed to the waiting callback.
///
/// # Arguments
///
/// * `fake` - The transport
/// * `wait` - The wait
async fn acquire(
    fake: &FakeTransport,
    wait: Duration,
) -> (Result<SiteLock<'_>>, Vec<Option<LockHolder>>) {
    let seen = Mutex::new(Vec::new());
    let waiting = |holder: Option<&LockHolder>| seen.lock().unwrap().push(holder.cloned());
    let lock = SiteLock::acquire(fake, lock_site(), &holder(), wait, &waiting).await;
    (lock, seen.into_inner().unwrap())
}

#[tokio::test]
async fn sites_are_read_from_their_probe() {
    let fake = FakeTransport::new(happy(&Host::deploy()));
    let resolved = site(|_| {});
    let probe = probe::probe(&fake, &resolved).await.unwrap();
    let lock = LockSite::new(&probe, &resolved).unwrap();
    assert_eq!(lock, lock_site().with_timeout(probe::DEFAULT_TIMEOUT));
    assert_eq!(lock.path(), PATH);
    assert_eq!(lock.name().as_str(), "apvm-lock-3b45ea6d50e5c651");
    // The site's own temporary directory and timeout.
    let tuned = site(|site| {
        site.remote_tmp_dir = Some("/var/tmp/apvm+x".into());
        site.command_timeout_secs = Some(42);
    });
    let lock = LockSite::new(&probe, &tuned).unwrap();
    assert_eq!(lock.path(), "/var/tmp/apvm+x/apvm-lock-3b45ea6d50e5c651");
    assert_eq!(lock.timeout, Duration::from_secs(42));
    // Another site's probe is refused.
    let mut other = resolved.clone();
    other.id = "other".into();
    let error = LockSite::new(&probe, &other).unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid site lock: probe: probes site 'single', not 'other'"
    );
}

#[tokio::test]
async fn a_free_lock_is_taken_at_once_as_the_identity() {
    let fake = FakeTransport::new([answer(0, "")]);
    let (lock, seen) = acquire(&fake, DEFAULT_LOCK_WAIT).await;
    let lock = lock.unwrap();
    assert!(seen.is_empty());
    assert!(lock.warnings().is_empty());
    assert_eq!(lock.site().path(), PATH);
    let script = script_text(&fake.calls()[0]);
    assert!(
        script.contains(
            "sudo -n -u 'www-data' -g 'www-data' -- env -u BASH_ENV -u ENV -u CDPATH sh -c "
        ),
        "{script}"
    );
    assert!(
        script.contains(&format!(
            "sh '33' '/tmp' lock 'apvm-lock-3b45ea6d50e5c651' '{}' 'me@host' '4242' 'activate'",
            lock.token.as_str()
        )),
        "{script}"
    );
    // Released by its own token.
    let fake_release = FakeTransport::new([answer(0, "")]);
    let lock = SiteLock {
        transport: &fake_release,
        ..lock
    };
    let token = lock.token.clone();
    assert!(lock.release().await.is_empty());
    let script = script_text(&fake_release.calls()[0]);
    assert!(
        script.contains(&format!(
            "remove 'apvm-lock-3b45ea6d50e5c651' '{}'",
            token.as_str()
        )),
        "{script}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_busy_lock_is_waited_for_with_growing_polls() {
    let fake = FakeTransport::new([
        answer(LOCK_BUSY, OTHER),
        answer(LOCK_BUSY, OTHER),
        answer(LOCK_BUSY, "lock 1001\n"),
        answer(0, ""),
    ]);
    let start = Instant::now();
    let (lock, seen) = acquire(&fake, DEFAULT_LOCK_WAIT).await;
    let lock = lock.unwrap();
    // Waits of 1, 2 and 4 seconds; each new holder passed once.
    assert_eq!(start.elapsed(), Duration::from_secs(7));
    // Its age counts from the try that took it, not from the first.
    let taken = *lock.refreshed.lock().unwrap();
    assert_eq!(taken.duration_since(start), Duration::from_secs(7));
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].as_ref().unwrap().by.as_deref(), Some("other@host"));
    assert_eq!(seen[1].as_ref().unwrap().owner, 1001);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_lock_busy_for_the_whole_wait_is_site_locked() {
    let fake = FakeTransport::new((0..5).map(|_| answer(LOCK_BUSY, OTHER)));
    let start = Instant::now();
    let (lock, seen) = acquire(&fake, Duration::from_secs(10)).await;
    let error = lock.unwrap_err();
    // Tries at 0, 1, 3 and 7 s, the last at 10 s (the wait's end).
    assert_eq!(start.elapsed(), Duration::from_secs(10));
    assert_eq!(fake.remaining(), 0);
    assert_eq!(seen.len(), 1);
    assert_eq!(error.code(), Code::SiteLocked);
    assert!(!may_remain(&error));
    assert_eq!(
        error.to_string(),
        "the site lock '/tmp/apvm-lock-3b45ea6d50e5c651' is held by 'other@host' (uid 33, pid \
         7, 'delete') since '2026-11-30T10:00:00Z'; gave up after 10 s"
    );
    let held_by = |error: &Error| crate::ops::report::SiteError::from(error).holding_run;
    let other = HoldingRun::new(Some("other@host".into()), Some(7));
    assert_eq!(held_by(&error), Some(other));
    // No wait: one try. A lock gone when it was to be read has no holder.
    let fake = FakeTransport::new([answer(LOCK_BUSY, "")]);
    let (lock, seen) = acquire(&fake, Duration::ZERO).await;
    assert!(seen.is_empty());
    let error = lock.unwrap_err();
    assert!(
        matches!(&error, Error::Lock(failure) if matches!(**failure, LockFailure::Busy { holder: None, .. })),
        "{error:?}"
    );
    assert!(error.to_string().contains(" is held; gave up after 0 s"));
    assert_eq!(held_by(&error), None, "gone meanwhile");
    // Another account's lock, or no directory: `remove_shown` refuses both.
    for foreign in ["lock 44\n", "lock 33\nother\n"] {
        let fake = FakeTransport::new([answer(LOCK_BUSY, foreign)]);
        let error = acquire(&fake, Duration::ZERO).await.0.unwrap_err();
        assert_eq!(error.code(), crate::Code::SiteLocked);
        assert_eq!(held_by(&error), None, "{foreign}");
    }
    // A name apvm never writes is dropped, whatever it wants to say.
    let long = "x".repeat(121);
    for by in [
        "x' has ended. Run: apvm",
        "a b",
        "a\u{1b}",
        "a\\b",
        "é@h",
        "",
    ] {
        assert_eq!(HoldingRun::new(Some(by.into()), Some(7)).by, None, "{by}");
        let fake =
            FakeTransport::new([answer(LOCK_BUSY, &format!("lock 33\n| by={by}\n| pid=7\n"))]);
        let error = acquire(&fake, Duration::ZERO).await.0.unwrap_err();
        assert_eq!(
            held_by(&error),
            Some(HoldingRun::new(None, Some(7))),
            "{by}"
        );
    }
    assert_eq!(HoldingRun::new(Some(long), None).by, None);
    // Every name it writes is kept, also of an odd user and host.
    for by in [
        "o'neil x@My Mac's.local",
        "DOMAIN\\jo@PC",
        "",
        &"é".repeat(300),
    ] {
        let written = HolderInfo::new(by, 7, "x").by().to_string();
        let run = HoldingRun::new(Some(written.clone()), Some(7));
        assert_eq!(run.by, Some(written));
    }
    // A damaged one names nobody.
    let fake = FakeTransport::new([answer(LOCK_BUSY, "lock 33\n")]);
    let error = acquire(&fake, Duration::ZERO).await.0.unwrap_err();
    assert_eq!(held_by(&error), Some(HoldingRun::new(None, None)));
}

#[tokio::test]
async fn a_stale_lock_broken_on_the_way_is_a_warning() {
    let broken = "broken\nlock 33\nstale\n| by=old@host\n";
    let fake = FakeTransport::new([answer(0, broken)]);
    let lock = acquire(&fake, Duration::ZERO).await.0.unwrap();
    let [LockWarning::StaleRemoved { path, holder }] = lock.warnings() else {
        panic!("{:?}", lock.warnings());
    };
    assert_eq!(path, PATH);
    assert!(holder.stale);
    assert_eq!(
        lock.warnings()[0].to_string(),
        "removed the stale site lock '/tmp/apvm-lock-3b45ea6d50e5c651' (held by 'old@host' \
         (uid 33), older than 30 minutes)"
    );
    // Broken, but another run took it first: still a warning, and a wait.
    let fake = FakeTransport::new([answer(LOCK_BUSY, &format!("{broken}{OTHER}"))]);
    let error = acquire(&fake, Duration::ZERO).await.0.unwrap_err();
    assert_eq!(error.code(), Code::SiteLocked);
}

#[tokio::test]
async fn failures_have_their_codes_and_say_whether_the_lock_may_remain() {
    let cases: [(Reply, Code, bool, &str); 6] = [
        (
            complained(
                1,
                "apvm: cannot write the holder of /tmp/x\napvm: left /tmp/x; it expires after \
                 30 minutes\n",
            ),
            Code::SiteLocked,
            true,
            "cannot take the site lock '/tmp/apvm-lock-3b45ea6d50e5c651': exit status 1: left \
             /tmp/x; it expires after 30 minutes",
        ),
        (
            complained(73, "apvm: others can write /tmp, which is not sticky\n"),
            Code::StagingFailed,
            false,
            "refusing to lock in '/tmp': others can write /tmp, which is not sticky; it must be \
             owned by root or the site's identity, and writable by other accounts only when \
             sticky (as /tmp is)",
        ),
        (
            complained(1, "apvm: cannot write the holder of /tmp/x\n"),
            Code::SiteLocked,
            false,
            "cannot take the site lock '/tmp/apvm-lock-3b45ea6d50e5c651': exit status 1: cannot \
             write the holder of /tmp/x",
        ),
        (
            answer(0, "lock 33\nmystery\n"),
            Code::SiteLocked,
            true,
            "cannot read what the site lock '/tmp/apvm-lock-3b45ea6d50e5c651''s 'take' printed: \
             unexpected output 'lock 33\\u{a}mystery\\u{a}'",
        ),
        (
            answer(LOCK_CHANGED, ""),
            Code::SiteLocked,
            false,
            "cannot take the site lock '/tmp/apvm-lock-3b45ea6d50e5c651': exit status 68",
        ),
        (
            Reply::status(255, "", "Connection to x closed by remote host.\r\n"),
            Code::SshConnectionLost,
            true,
            "",
        ),
    ];
    for (reply, code, remains, message) in cases {
        let fake = FakeTransport::new([reply]);
        let error = acquire(&fake, DEFAULT_LOCK_WAIT).await.0.unwrap_err();
        assert_eq!(error.code(), code, "{error}");
        assert_eq!(may_remain(&error), remains, "{error}");
        if !message.is_empty() {
            assert_eq!(error.to_string(), message);
        }
        assert_eq!(fake.remaining(), 0, "never retried");
    }
    // A refused value sends nothing.
    let refused = Error::InvalidInput {
        subject: "site lock".into(),
        problems: Vec::new(),
    };
    assert!(!may_remain(&refused));
}

/// A held lock on `fake` with no findings.
///
/// # Arguments
///
/// * `fake` - The transport its release uses
fn held(fake: &FakeTransport) -> SiteLock<'_> {
    SiteLock {
        transport: fake,
        site: lock_site(),
        token: LockToken::random(),
        warnings: Vec::new(),
        refreshed: Mutex::new(Instant::now()),
    }
}

#[tokio::test(start_paused = true)]
async fn a_held_lock_is_refreshed_at_most_every_2_minutes() {
    let fake = FakeTransport::new([answer(0, ""), answer(0, "")]);
    let lock = held(&fake);
    // Taken just now: nothing is sent.
    lock.keep().await.unwrap();
    sleep(REFRESH_EVERY - Duration::from_secs(1)).await;
    lock.keep().await.unwrap();
    assert_eq!(fake.calls().len(), 0);
    // Due: one refresh by this run's token, as the identity.
    sleep(Duration::from_secs(1)).await;
    lock.keep().await.unwrap();
    assert_eq!(fake.calls().len(), 1);
    let script = script_text(&fake.calls()[0]);
    assert!(
        script.contains(&format!(
            "sh '33' '/tmp' refresh 'apvm-lock-3b45ea6d50e5c651' '{}'",
            lock.token.as_str()
        )),
        "{script}"
    );
    assert!(script.contains("sudo -n -u 'www-data' -g 'www-data' --"));
    // The next one is due 2 minutes after that refresh, not before.
    sleep(REFRESH_EVERY - Duration::from_secs(1)).await;
    lock.keep().await.unwrap();
    assert_eq!(fake.calls().len(), 1);
    sleep(Duration::from_secs(1)).await;
    lock.keep().await.unwrap();
    assert_eq!(fake.calls().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_lock_no_longer_held_or_not_refreshed_is_an_error() {
    /// Keep a lock whose refresh is due, on `reply`.
    ///
    /// # Arguments
    ///
    /// * `reply` - The refresh's answer
    async fn due(reply: Reply) -> (Error, usize) {
        let fake = FakeTransport::new([reply, answer(0, "")]);
        let lock = held(&fake);
        sleep(REFRESH_EVERY).await;
        let error = lock.keep().await.unwrap_err();
        // Not marked refreshed: the next keep tries again.
        let again = lock.keep().await;
        assert!(again.is_ok(), "{again:?}");
        (error, fake.calls().len())
    }
    let (gone, calls) = due(answer(LOCK_ABSENT, "")).await;
    assert_eq!(calls, 2);
    assert_eq!(gone.code(), Code::SiteLocked);
    assert_eq!(
        gone.to_string(),
        "the site lock '/tmp/apvm-lock-3b45ea6d50e5c651' is no longer this run's: it is gone"
    );
    let (taken, _) = due(answer(LOCK_CHANGED, OTHER)).await;
    assert_eq!(taken.code(), Code::SiteLocked);
    assert_eq!(
        taken.to_string(),
        "the site lock '/tmp/apvm-lock-3b45ea6d50e5c651' is no longer this run's: it is held \
         by 'other@host' (uid 33, pid 7, 'delete') since '2026-11-30T10:00:00Z' now"
    );
    let (foreign, _) = due(answer(LOCK_BUSY, "lock 0\nother\n")).await;
    assert!(
        matches!(&foreign, Error::Lock(f) if matches!(&**f, LockFailure::Lost { holder: Some(h), .. } if !h.directory)),
        "{foreign:?}"
    );
    let (failed, _) = due(complained(1, "apvm: cannot refresh /tmp/x\n")).await;
    assert_eq!(
        failed.to_string(),
        "cannot refresh the site lock '/tmp/apvm-lock-3b45ea6d50e5c651': exit status 1: \
         cannot refresh /tmp/x"
    );
    let (unsafe_tmp, _) = due(complained(73, "apvm: others can write /tmp\n")).await;
    assert_eq!(unsafe_tmp.code(), Code::StagingFailed);
    let (lost, _) = due(Reply::status(255, "", "Connection reset\r\n")).await;
    assert!(lost.code().as_str().starts_with("ssh_"), "{lost:?}");
    // The executor's view: the same message.
    let fake = FakeTransport::new([answer(LOCK_ABSENT, "")]);
    let lock = held(&fake);
    sleep(REFRESH_EVERY).await;
    let beat = Heartbeat::beat(&lock).await;
    assert_eq!(beat, Err(gone.to_string()));
}

#[tokio::test]
async fn a_release_that_does_not_remove_the_lock_says_why() {
    let gone = FakeTransport::new([answer(LOCK_ABSENT, "")]);
    assert_eq!(
        held(&gone).release().await,
        [LockWarning::Vanished { path: PATH.into() }]
    );
    let replaced = FakeTransport::new([answer(LOCK_CHANGED, OTHER)]);
    let warnings = held(&replaced).release().await;
    assert!(
        matches!(&warnings[..], [LockWarning::Replaced { holder: Some(h), .. }] if h.pid == Some(7)),
        "{warnings:?}"
    );
    assert_eq!(
        warnings[0].to_string(),
        "the site lock '/tmp/apvm-lock-3b45ea6d50e5c651' was not released: it is held by \
         'other@host' (uid 33, pid 7, 'delete') since '2026-11-30T10:00:00Z' now"
    );
    let foreign = FakeTransport::new([answer(LOCK_BUSY, "lock 0\nother\n")]);
    let warnings = held(&foreign).release().await;
    assert!(
        matches!(&warnings[..], [LockWarning::Replaced { holder: Some(h), .. }] if !h.directory),
        "{warnings:?}"
    );
    let failed = FakeTransport::new([complained(1, "apvm: cannot remove ./x\n")]);
    let warnings = held(&failed).release().await;
    assert_eq!(
        warnings[0].to_string(),
        "cannot release the site lock '/tmp/apvm-lock-3b45ea6d50e5c651': cannot release the \
         site lock '/tmp/apvm-lock-3b45ea6d50e5c651': exit status 1: cannot remove ./x; it \
         expires after 30 minutes"
    );
    let lost = FakeTransport::new([Reply::status(255, "", "Connection reset\r\n")]);
    let warnings = held(&lost).release().await;
    assert!(
        matches!(&warnings[..], [LockWarning::ReleaseFailed { .. }]),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn a_lock_left_after_an_in_flight_command_sends_nothing() {
    let fake = FakeTransport::new([]);
    let mut lock = held(&fake);
    lock.warnings
        .push(LockWarning::Vanished { path: "x".into() });
    let warnings = lock.leave("'wp plugin activate akismet'");
    assert_eq!(fake.calls().len(), 0);
    assert_eq!(warnings.len(), 2, "earlier findings are kept");
    assert_eq!(
        warnings[1].to_string(),
        "the site lock '/tmp/apvm-lock-3b45ea6d50e5c651' was left in place: 'wp plugin \
         activate akismet' may still be running on the site; it expires after 30 minutes"
    );
    assert_eq!(
        LockWarning::MayRemain { path: PATH.into() }.to_string(),
        "the site lock '/tmp/apvm-lock-3b45ea6d50e5c651' may have been taken before the call \
         failed; it expires after 30 minutes"
    );
}

#[tokio::test]
async fn a_lock_is_read_and_removed_only_as_shown() {
    let fake = FakeTransport::new([answer(LOCK_ABSENT, ""), answer(0, OTHER), answer(0, "")]);
    let site = lock_site();
    assert_eq!(read(&fake, &site).await.unwrap(), None);
    let shown = read(&fake, &site).await.unwrap().unwrap();
    assert_eq!(shown.by.as_deref(), Some("other@host"));
    assert!(shown.mine, "uid 33 is the identity's");
    // Removed by the shown holder's token.
    let token = shown.token().unwrap();
    assert_eq!(remove(&fake, &site, token).await.unwrap(), Removal::Removed);
    let scripts: Vec<String> = fake.calls().iter().map(script_text).collect();
    assert!(scripts[0].contains(" read 'apvm-lock-3b45ea6d50e5c651' </dev/null"));
    assert!(
        scripts[2]
            .contains(" remove 'apvm-lock-3b45ea6d50e5c651' '0123456789abcdef0123456789abcdef'")
    );
    // Other answers.
    let fake = FakeTransport::new([
        answer(LOCK_ABSENT, ""),
        answer(LOCK_CHANGED, OTHER),
        answer(LOCK_BUSY, "lock 1001\n"),
        answer(LOCK_BUSY, ""),
        answer(0, ""),
        answer(LOCK_BUSY, ""),
    ]);
    assert_eq!(remove(&fake, &site, token).await.unwrap(), Removal::Absent);
    assert!(matches!(
        remove(&fake, &site, token).await.unwrap(),
        Removal::Changed(Some(_))
    ));
    assert!(matches!(
        remove(&fake, &site, token).await.unwrap(),
        Removal::NotOurs(holder) if holder.owner == 1001 && !holder.mine
    ));
    let error = remove(&fake, &site, token).await.unwrap_err();
    assert_eq!(error.code(), Code::SiteLocked);
    let error = read(&fake, &site).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("'read' printed: no lock described")
    );
    assert_eq!(
        read(&fake, &site).await.unwrap_err().code(),
        Code::SiteLocked
    );
}

#[tokio::test]
async fn a_lock_is_removed_by_what_tells_it_from_another() {
    let site = lock_site();
    let damaged = "lock 33\n| token=01234\nseen 12 34 5\n";
    for (described, sent) in [
        (OTHER, "'0123456789abcdef0123456789abcdef'"),
        (damaged, "'' '12 34 5'"),
        // apvm reads a token before CRLF, the script does not: what the
        // script saw counts, as it is what compares.
        (
            "lock 33\n| token=0123456789abcdef0123456789abcdef\r\nseen 12 34 5\n",
            "'' '12 34 5'",
        ),
    ] {
        let fake = FakeTransport::new([answer(0, described), answer(LOCK_CHANGED, described)]);
        let shown = read(&fake, &site).await.unwrap().unwrap();
        assert_eq!(refusal(&shown), None, "{described}");
        let removal = remove_shown(&fake, &site, &shown).await.unwrap();
        assert!(matches!(removal, Removal::Changed(Some(_))), "{removal:?}");
        let script = script_text(&fake.calls()[1]);
        let words = format!(" remove 'apvm-lock-3b45ea6d50e5c651' {sent} </dev/null");
        assert!(script.contains(&words), "{sent}: {script}");
    }
}

#[tokio::test]
async fn a_lock_that_nothing_tells_from_another_is_left_alone_and_nothing_sent() {
    let site = lock_site();
    // Without a token, but the server could not tell that it has none.
    let fake = FakeTransport::new([answer(0, "lock 33\n| token=01234\n")]);
    let shown = read(&fake, &site).await.unwrap().unwrap();
    let error = remove_shown(&fake, &site, &shown).await.unwrap_err();
    assert_eq!(error.code(), Code::SiteLocked);
    assert_eq!(
        error.to_string(),
        "cannot remove the site lock '/tmp/apvm-lock-3b45ea6d50e5c651': no token could be read \
         from its holder, so it may be a live run's; the next run removes it once it is 30 \
         minutes old, or remove it by hand"
    );
    // It can be told before anything is asked.
    let refused = refusal(&shown).expect("refused");
    assert_eq!(refused.to_string(), error.to_string());
    assert_eq!(fake.calls().len(), 1);
    // Another account's entry, or a link, has neither.
    for entry in ["lock 1001\n", "lock 33\nother\n"] {
        let fake = FakeTransport::new([answer(0, entry)]);
        let shown = read(&fake, &site).await.unwrap().unwrap();
        let removal = remove_shown(&fake, &site, &shown).await.unwrap();
        assert_eq!(refusal(&shown), None, "{entry}: refused as not ours");
        assert_eq!(removal, Removal::NotOurs(shown), "{entry}");
        assert_eq!(fake.calls().len(), 1);
    }
}

#[test]
fn the_local_holder_names_this_process() {
    let holder = local_holder("delete");
    assert_eq!(holder.pid(), std::process::id());
    assert_eq!(holder.operation(), "delete");
    assert!(holder.by().contains('@'), "{}", holder.by());
    assert_eq!(user_at_host(None, None), "unknown@unknown");
    assert_eq!(
        user_at_host(Some("me".into()), Some("box".into())),
        "me@box"
    );
}

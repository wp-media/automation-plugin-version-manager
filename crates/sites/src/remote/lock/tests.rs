//! The lock's typed values and command goldens, its output grammar, and
//! [`LOCK`] through a real `sh` on this machine ([`LocalShell`], as the
//! user running the tests): take, busy, release by token, stale breaking,
//! a lock retaken while it was broken, a link or a file at the name, an
//! unsafe directory.
//!
//! [`LocalShell`]: crate::remote::local::LocalShell

use super::*;
use crate::error::Code;

/// The probe fixtures' plugins directory.
const PLUGINS: &str = "/var/www/single/wp-content/plugins";
/// A valid token.
const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A token from `text` (which must have the token shape).
///
/// # Arguments
///
/// * `text` - 32 lowercase hexadecimal digits
fn token(text: &str) -> LockToken {
    LockToken::parse(text).unwrap()
}

#[test]
fn names_are_the_first_16_hex_digits_of_the_keys_sha256() {
    // `printf %s /var/www/single/wp-content/plugins | shasum -a 256`
    let name = LockName::of(PLUGINS);
    assert_eq!(name.as_str(), "apvm-lock-3b45ea6d50e5c651");
    assert_eq!(name.to_string(), name.as_str());
    // Another spelling is another key: only the probe's physical path is
    // ever used, so one install has one name.
    assert_ne!(LockName::of("/var/www/single/wp-content/plugins/"), name);
    let odd = LockName::of("/srv/it's $(x)\n");
    let hex = odd.as_str().strip_prefix(LOCK_PREFIX).unwrap();
    assert_eq!(hex.len(), KEY_HEX_DIGITS);
    assert!(
        hex.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
}

#[test]
fn tokens_are_random_32_hex_digits() {
    let (one, two) = (LockToken::random(), LockToken::random());
    assert_ne!(one, two);
    assert_eq!(LockToken::parse(one.as_str()), Some(one.clone()));
    assert_eq!(token(TOKEN).as_str(), TOKEN);
    for bad in [
        "",
        "0123456789abcdef",
        "0123456789ABCDEF0123456789ABCDEF",
        "0123456789abcdef0123456789abcdeg",
        "0123456789abcdef0123456789abcdef0",
    ] {
        assert_eq!(LockToken::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn holder_fields_keep_a_safe_charset() {
    let holder = HolderInfo::new("sandy@Mac-Book.local", 42, "activate");
    assert_eq!(
        (holder.by(), holder.pid(), holder.operation()),
        ("sandy@Mac-Book.local", 42, "activate")
    );
    assert_eq!(HolderInfo::new("a b\n=c'$", 1, "x").by(), "a_b__c__");
    assert_eq!(HolderInfo::new("", 1, "x").by(), "unknown");
    assert_eq!(HolderInfo::new(&"x".repeat(500), 1, "x").by().len(), 120);
}

#[test]
fn command_goldens() {
    let name = LockName::of(PLUGINS);
    let holder = HolderInfo::new("me@host", 4242, "activate");
    let token = token(TOKEN);
    let prefix = |action: &str| {
        format!("env -u BASH_ENV -u ENV -u CDPATH sh -c {LOCK} sh '33' '/var/tmp/a+b' {action}")
    };
    let cases = [
        (
            LockCommand::Acquire {
                token: &token,
                holder: &holder,
            },
            format!(
                "{} 'apvm-lock-3b45ea6d50e5c651' '{TOKEN}' 'me@host' '4242' 'activate'",
                prefix("lock")
            ),
        ),
        (
            LockCommand::Remove {
                token: Some(&token),
            },
            format!(
                "{} 'apvm-lock-3b45ea6d50e5c651' '{TOKEN}'",
                prefix("remove")
            ),
        ),
        (
            LockCommand::Remove { token: None },
            format!("{} 'apvm-lock-3b45ea6d50e5c651' ''", prefix("remove")),
        ),
        (
            LockCommand::Read,
            format!("{} 'apvm-lock-3b45ea6d50e5c651'", prefix("read")),
        ),
    ];
    let sudo = Identity::sudo("www-data", Some("www-data")).unwrap();
    for (command, expected) in cases {
        let login = command
            .statement(&Identity::Login, 33, "/var/tmp/a+b", &name)
            .unwrap();
        assert_eq!(login.render(), expected);
        let switched = command.statement(&sudo, 33, "/var/tmp/a+b", &name).unwrap();
        assert_eq!(
            switched.render(),
            format!("sudo -n -u 'www-data' -g 'www-data' -- {expected}")
        );
    }
}

#[test]
fn the_script_is_one_constant_word_with_the_30_minute_rule() {
    assert!(LOCK.starts_with('\'') && LOCK.ends_with('\''));
    assert_eq!(LOCK.matches('\'').count(), 2);
    // Staleness is the directory's age: 30 minutes (STALE_AFTER).
    assert_eq!(LOCK.matches("-prune -mmin +30").count(), 2);
    // Recursive removal: only the directory this script's own `mktemp -d`
    // holds, and a lock it just made whose holder it could not write.
    assert!(LOCK.contains("w=$(mktemp -d \"./apvm-lock-brk.XXXXXXXXXX\") || return 1"));
    assert!(LOCK.contains("rm -rf -- \"$w\" && return 0"));
    assert_eq!(LOCK.matches("rm -rf").count(), 2);
    // Holder lines are marked, so none can pass for a marker.
    assert!(LOCK.contains("head -n 8 \"$L/holder\" | sed \"s/^/| /\""));
    // The lock is a private directory.
    assert!(LOCK.contains("mkdir -m 700 -- \"$L\""));
}

#[test]
fn lock_paths_follow_the_temporary_directory_rule() {
    let name = LockName::of(PLUGINS);
    assert_eq!(
        lock_path("/tmp", &name).unwrap(),
        "/tmp/apvm-lock-3b45ea6d50e5c651"
    );
    for tmp in ["tmp", "/tmp/", "/tmp/a b", "/"] {
        let error = lock_path(tmp, &name).unwrap_err();
        assert_eq!(error.code(), Code::InvalidInput);
        assert!(
            error
                .to_string()
                .starts_with("invalid site lock: remote_tmp_dir: "),
            "{tmp:?}: {error}"
        );
        let command = LockCommand::Read.statement(&Identity::Login, 1, tmp, &name);
        assert!(command.is_err(), "{tmp:?}");
    }
}

/// A description of the identity's lock with `lines` from its holder.
///
/// # Arguments
///
/// * `lines` - Holder lines, each with its `| ` marker
fn described(lines: &str) -> String {
    format!("lock 33\n{lines}")
}

#[test]
fn a_holder_is_read_from_its_description() {
    assert_eq!(parse(b""), Some(LockOutput::default()));
    let busy = described(&format!(
        "| token={TOKEN}\n| by=me@host\n| pid=42\n| operation=activate\n\
         | started=2026-11-30T10:00:00Z\n| by=second@ignored\n| other=x\n| junk\n"
    ));
    let output = parse(busy.as_bytes()).unwrap();
    assert_eq!(output.broken, None);
    let holder = output.current.unwrap();
    assert_eq!(holder.owner, 33);
    assert!(holder.directory && !holder.stale);
    assert_eq!(holder.token(), Some(&token(TOKEN)));
    assert_eq!(holder.by.as_deref(), Some("me@host"));
    assert_eq!(holder.pid, Some(42));
    assert_eq!(holder.operation.as_deref(), Some("activate"));
    assert_eq!(holder.started.as_deref(), Some("2026-11-30T10:00:00Z"));
    assert_eq!(
        holder.to_string(),
        "held by 'me@host' (uid 33, pid 42, 'activate') since '2026-11-30T10:00:00Z'"
    );
}

#[test]
fn broken_and_foreign_locks_are_told_apart() {
    // A broken stale lock, then the lock that won the race.
    let raced = "broken\nlock 33\nstale\n| by=old\nlock 1001\n";
    let output = parse(raced.as_bytes()).unwrap();
    let broken = output.broken.unwrap();
    assert!(broken.stale);
    assert_eq!(broken.by.as_deref(), Some("old"));
    assert_eq!(
        broken.to_string(),
        "held by 'old' (uid 33), older than 30 minutes"
    );
    let current = output.current.unwrap();
    assert_eq!((current.owner, current.by.clone()), (1001, None));
    assert_eq!(current.to_string(), "held by ? (uid 1001)");
    // Something else at the name.
    let other = parse(b"lock 0\nother\n").unwrap().current.unwrap();
    assert!(!other.directory);
    assert_eq!(other.to_string(), "not a directory (owned by uid 0)");
}

#[test]
fn remote_text_is_escaped_and_bad_values_dropped() {
    let odd = parse(b"lock 33\n| by=\x1b[31mx\n| pid=-1\n| token=XYZ\n").unwrap();
    let odd = odd.current.unwrap();
    assert_eq!(odd.by.as_deref(), Some("\\u{1b}[31mx"));
    assert_eq!((odd.pid, odd.token), (None, None));
    let long = format!("lock 33\n| operation={}\n", "o".repeat(500));
    let long = parse(long.as_bytes()).unwrap().current.unwrap();
    assert_eq!(long.operation.map(|o| o.len()), Some(120));
    for bad in [
        &b"lock x\n"[..],
        b"lock -1\n",
        b"| by=x\n",
        b"stale\n",
        b"lock 1\nmystery\n",
        b"broken\n",
        b"broken\nbroken\nlock 1\n",
        b"broken\nlock 1\nbroken\nlock 2\n",
        b"lock 1\n\xff\n",
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
}

/// [`LOCK`] through a real `sh`, as the user running the tests.
#[cfg(unix)]
mod script {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::remote::call::call_steps;
    use crate::remote::local::LocalShell;
    use crate::remote::steps::{StepOutput, Steps};
    use crate::remote::tests::{safe_tempdir, text};
    use crate::remote::tmp_guard::GUARD_REFUSED;

    /// The uid of the user running the tests.
    fn my_uid() -> u32 {
        let out = Command::new("id").arg("-u").output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// The lock every test here uses.
    fn name() -> LockName {
        LockName::of("/srv/site/wp-content/plugins")
    }

    /// Run `command` in `tmp` through `sh`, as this user.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The temporary directory
    /// * `command` - The lock command
    async fn run(tmp: &Path, command: LockCommand<'_>) -> StepOutput {
        let statement = command
            .statement(&Identity::Login, my_uid(), text(tmp), &name())
            .unwrap();
        let shell = LocalShell::new("sh");
        let steps = Steps::new(statement, []);
        let mut outputs = call_steps(&shell, steps, Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        outputs.remove(0)
    }

    /// Take the lock in `tmp` with `token`.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The temporary directory
    /// * `token` - The holder's token
    async fn take(tmp: &Path, token: &LockToken) -> StepOutput {
        let holder = HolderInfo::new("me@host", 4242, "activate");
        run(
            tmp,
            LockCommand::Acquire {
                token,
                holder: &holder,
            },
        )
        .await
    }

    /// The current lock `output` describes.
    ///
    /// # Arguments
    ///
    /// * `output` - A lock command's output
    fn current(output: &StepOutput) -> LockHolder {
        parse(&output.stdout).unwrap().current.unwrap()
    }

    /// Make `path` `minutes` old.
    ///
    /// # Arguments
    ///
    /// * `path` - A directory
    /// * `minutes` - Its age
    fn age(path: &Path, minutes: u64) {
        let when = SystemTime::now() - Duration::from_secs(minutes * 60);
        std::fs::File::open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    /// The names in `dir`, sorted.
    ///
    /// # Arguments
    ///
    /// * `dir` - A directory
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    #[tokio::test]
    async fn a_lock_is_taken_once_and_released_only_by_its_token() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let mine = LockToken::random();
        let taken = take(tmp, &mine).await;
        assert!(taken.success(), "{taken:?}");
        assert!(taken.stdout.is_empty(), "{taken:?}");
        let meta = std::fs::metadata(&lock).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o700);
        let file = std::fs::read_to_string(lock.join("holder")).unwrap();
        let lines: Vec<&str> = file.lines().collect();
        let first = format!("token={}", mine.as_str());
        assert_eq!(
            lines[..4],
            [
                first.as_str(),
                "by=me@host",
                "pid=4242",
                "operation=activate"
            ]
        );
        let started = lines[4].strip_prefix("started=").unwrap();
        assert_eq!(started.len(), "2026-11-30T10:00:00Z".len(), "{started}");
        assert!(started.ends_with('Z') && started.as_bytes()[10] == b'T');
        // A second holder finds it busy, with its holder.
        let other = LockToken::random();
        let busy = take(tmp, &other).await;
        assert_eq!(busy.status, LOCK_BUSY, "{busy:?}");
        let holder = current(&busy);
        assert_eq!(holder.token(), Some(&mine));
        assert_eq!(holder.owner, my_uid());
        assert!(!holder.stale);
        assert_eq!(holder.started.as_deref(), Some(started));
        // Read shows the same; removing with another token changes nothing.
        let read = run(tmp, LockCommand::Read).await;
        assert_eq!((read.status, current(&read)), (0, holder.clone()));
        let wrong = run(
            tmp,
            LockCommand::Remove {
                token: Some(&other),
            },
        )
        .await;
        assert_eq!(wrong.status, LOCK_CHANGED, "{wrong:?}");
        assert_eq!(current(&wrong).token(), Some(&mine));
        assert!(lock.join("holder").exists());
        assert_eq!(names(tmp), [name().as_str()]);
        // Its own token removes it, and nothing else is left.
        let removed = run(tmp, LockCommand::Remove { token: Some(&mine) }).await;
        assert!(removed.success(), "{removed:?}");
        assert!(names(tmp).is_empty());
        let absent = run(tmp, LockCommand::Remove { token: Some(&mine) }).await;
        assert_eq!(absent.status, LOCK_ABSENT);
        assert_eq!(run(tmp, LockCommand::Read).await.status, LOCK_ABSENT);
    }

    #[tokio::test]
    async fn a_stale_lock_is_broken_and_taken_a_fresh_one_is_not() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let old = LockToken::random();
        assert!(take(tmp, &old).await.success());
        // 29 minutes: still held.
        age(&lock, 29);
        let new = LockToken::random();
        assert_eq!(take(tmp, &new).await.status, LOCK_BUSY);
        // 31 minutes: broken, described after `broken`, and taken.
        age(&lock, 31);
        let taken = take(tmp, &new).await;
        assert!(taken.success(), "{taken:?}");
        let output = parse(&taken.stdout).unwrap();
        let broken = output.broken.unwrap();
        assert!(broken.stale);
        assert_eq!(broken.token(), Some(&old));
        assert_eq!(output.current, None);
        let read = current(&run(tmp, LockCommand::Read).await);
        assert_eq!(read.token(), Some(&new));
        assert_eq!(names(tmp), [name().as_str()], "no break directory left");
        // A stale lock without a holder file (a run killed between its
        // `mkdir` and the holder) is broken too.
        std::fs::remove_file(lock.join("holder")).unwrap();
        age(&lock, 40);
        let taken = take(tmp, &old).await;
        assert!(taken.success(), "{taken:?}");
        assert_eq!(parse(&taken.stdout).unwrap().broken.unwrap().token(), None);
    }

    #[tokio::test]
    async fn a_lock_retaken_while_it_was_broken_is_put_back() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let old = LockToken::random();
        assert!(take(tmp, &old).await.success());
        age(&lock, 31);
        // Between the token read and the move, another run retakes the
        // lock (a shimmed `mktemp`): the moved lock has another token, so
        // it goes back, and the take reports it busy.
        let other = "fedcba9876543210fedcba9876543210";
        let shim = format!(
            "mktemp() {{ printf 'token={other}\\n' >\"$L/holder\"; command mktemp \"$@\"; }}"
        );
        let body = LOCK.trim_matches('\'');
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("{shim}\n{body}"))
            .args(["sh", &my_uid().to_string(), text(tmp), "lock"])
            .args([name().as_str(), TOKEN, "me@host", "1", "activate"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(LOCK_BUSY), "{out:?}");
        let output = parse(&out.stdout).unwrap();
        assert_eq!(output.broken, None);
        assert_eq!(output.current.unwrap().token(), Some(&token(other)));
        assert_eq!(names(tmp), [name().as_str()], "the lock is back, alone");
        let file = std::fs::read_to_string(lock.join("holder")).unwrap();
        assert_eq!(file, format!("token={other}\n"));
    }

    #[tokio::test]
    async fn a_link_or_a_file_at_the_name_is_never_taken_or_removed() {
        let root = safe_tempdir();
        let tmp = root.path().join("t");
        std::fs::create_dir(&tmp).unwrap();
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let lock = tmp.join(name().as_str());
        symlink(&elsewhere, &lock).unwrap();
        age(&elsewhere, 60);
        let mine = LockToken::random();
        let busy = take(&tmp, &mine).await;
        assert_eq!(busy.status, LOCK_BUSY, "{busy:?}");
        assert!(!current(&busy).directory);
        let kept = run(&tmp, LockCommand::Remove { token: None }).await;
        assert_eq!(kept.status, LOCK_BUSY, "{kept:?}");
        assert!(std::fs::symlink_metadata(&lock).unwrap().is_symlink());
        assert!(
            names(&elsewhere).is_empty(),
            "nothing made through the link"
        );
        std::fs::remove_file(&lock).unwrap();
        std::fs::write(&lock, "").unwrap();
        assert_eq!(take(&tmp, &mine).await.status, LOCK_BUSY);
        assert_eq!(
            run(&tmp, LockCommand::Remove { token: None }).await.status,
            LOCK_BUSY
        );
        assert!(lock.is_file());
    }

    #[tokio::test]
    async fn an_unsafe_temporary_directory_is_refused_before_anything() {
        let root = safe_tempdir();
        let tmp = root.path().join("open");
        std::fs::create_dir(&tmp).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o777)).unwrap();
        let refused = take(&tmp, &LockToken::random()).await;
        assert_eq!(refused.status, GUARD_REFUSED, "{refused:?}");
        assert!(refused.stderr_has("which is not sticky"), "{refused:?}");
        assert!(names(&tmp).is_empty());
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A missing directory is a failure, not a lock.
        let missing = take(&root.path().join("missing"), &LockToken::random()).await;
        assert_eq!(missing.status, 70, "{missing:?}");
    }

    #[tokio::test]
    async fn a_lock_that_cannot_be_made_is_a_failure_with_the_reason() {
        if my_uid() == 0 {
            // Root writes a read-only directory: nothing to check.
            return;
        }
        let root = safe_tempdir();
        let tmp = root.path().join("ro");
        std::fs::create_dir(&tmp).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = take(&tmp, &LockToken::random()).await;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(failed.status, 1, "{failed:?}");
        assert!(failed.stderr_has("apvm: "), "{failed:?}");
        assert!(names(&tmp).is_empty());
    }
}

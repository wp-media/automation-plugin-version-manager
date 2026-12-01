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
            LockCommand::Refresh { token: &token },
            format!(
                "{} 'apvm-lock-3b45ea6d50e5c651' '{TOKEN}'",
                prefix("refresh")
            ),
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
    // Staleness is the directory's age: 30 minutes (STALE_AFTER), in one
    // place (`old`), used by the description, the break and its recheck.
    assert_eq!(LOCK.matches("-prune -mmin +30").count(), 1);
    assert!(LOCK.contains("{ [ -z \"$2\" ] || old \"$w/l\"; }"));
    // A put-back never clobbers: `-n`, checked by where the lock is.
    assert!(LOCK.contains("mv -n -T -- \"$w/l\" \"$L\""));
    assert!(!LOCK.contains("mv -T"));
    // Recursive removal: only the directory this script's own `mktemp -d`
    // holds; a lock whose holder it could not write is only `rmdir`ed
    // (it may be another run's by then).
    assert!(LOCK.contains("w=$(mktemp -d \"./apvm-lock-brk.XXXXXXXXXX\") || return 1"));
    assert!(LOCK.contains("rm -rf -- \"$w\" && return 0"));
    assert_eq!(LOCK.matches("rm -rf").count(), 1);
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
fn only_a_directory_of_the_identity_s_uid_is_marked_mine() {
    let raced = parse(b"broken\nlock 33\nstale\nlock 1001\n").unwrap();
    assert!(!raced.current.as_ref().unwrap().mine, "unknown before");
    let raced = raced.identified(33);
    assert!(raced.broken.unwrap().mine);
    assert!(!raced.current.unwrap().mine, "another uid");
    // uid 33's name, but not a directory: never removable.
    let file = parse(b"lock 33\nother\n").unwrap().identified(33);
    assert!(!file.current.unwrap().mine);
    assert_eq!(LockOutput::default().identified(33), LockOutput::default());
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

    /// Run [`LOCK`]'s `action` in `tmp` with `shim` (shell functions that
    /// stand in for a tool, to pause the script at one point and act as
    /// another run there) defined first, as this user.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The temporary directory
    /// * `shim` - Shell function definitions
    /// * `action` - The action and its parameters after the lock's name
    fn shimmed(tmp: &Path, shim: &str, action: &[&str]) -> std::process::Output {
        let body = LOCK.trim_matches('\'');
        Command::new("sh")
            .arg("-c")
            .arg(format!("{shim}\n{body}"))
            .args(["sh", &my_uid().to_string(), text(tmp), action[0]])
            .arg(name().as_str())
            .args(&action[1..])
            .output()
            .unwrap()
    }

    /// The `lock` action's parameters after the action, with `TOKEN`.
    const TAKE: [&str; 5] = ["lock", TOKEN, "me@host", "1", "activate"];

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
        let out = shimmed(tmp, &shim, &TAKE);
        assert_eq!(out.status.code(), Some(LOCK_BUSY), "{out:?}");
        let output = parse(&out.stdout).unwrap();
        assert_eq!(output.broken, None);
        assert_eq!(output.current.unwrap().token(), Some(&token(other)));
        assert_eq!(names(tmp), [name().as_str()], "the lock is back, alone");
        let file = std::fs::read_to_string(lock.join("holder")).unwrap();
        assert_eq!(file, format!("token={other}\n"));
    }

    #[tokio::test]
    async fn a_fresh_holderless_lock_is_never_broken_for_a_stale_one() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        // A stale lock without a holder (a run killed before writing it).
        std::fs::create_dir(&lock).unwrap();
        age(&lock, 40);
        // Between its token read (none) and the move, another run breaks
        // it and takes the name: its new lock has no holder yet either, so
        // only its age tells it from the stale one.
        let shim = "mktemp() { rmdir \"$L\"; mkdir -m 700 \"$L\"; command mktemp \"$@\"; }";
        let out = shimmed(tmp, shim, &TAKE);
        assert_eq!(out.status.code(), Some(LOCK_BUSY), "{out:?}");
        let output = parse(&out.stdout).unwrap();
        assert_eq!(output.broken, None, "{out:?}");
        let current = output.current.unwrap();
        assert!(!current.stale && current.token().is_none(), "{current:?}");
        assert_eq!(names(tmp), [name().as_str()], "the new lock is back, alone");
        assert!(names(&lock).is_empty());
    }

    #[tokio::test]
    async fn a_lock_put_back_never_replaces_one_made_meanwhile() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let mine = LockToken::random();
        assert!(take(tmp, &mine).await.success());
        // A removal with another token moves the lock aside, then puts it
        // back; just before the put-back (any `mv` to the name) another
        // run makes a new, empty lock there. GNU `mv -T` replaces an empty
        // directory: the moved lock must stay where it is instead.
        let shim = "mv() { for a; do :; done; \
                    if [ \"$a\" = \"$L\" ] && ! [ -e \"$L\" ]; then mkdir -m 700 \"$L\"; fi; \
                    command mv \"$@\"; }";
        let out = shimmed(tmp, shim, &["remove", "fedcba9876543210fedcba9876543210"]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("apvm: left a lock in "), "{stderr}");
        // The new lock is untouched (empty), the moved one kept aside.
        assert!(names(&lock).is_empty(), "{:?}", names(&lock));
        let aside: Vec<String> = names(tmp)
            .into_iter()
            .filter(|n| n.starts_with("apvm-lock-brk."))
            .collect();
        assert_eq!(aside.len(), 1, "{:?}", names(tmp));
        let kept = tmp.join(&aside[0]).join("l/holder");
        let file = std::fs::read_to_string(kept).unwrap();
        assert!(file.starts_with(&format!("token={}\n", mine.as_str())));
    }

    /// Whether this machine's `mv` has `-T` (GNU, busybox; not BSD).
    fn mv_has_t() -> bool {
        let root = safe_tempdir();
        let from = root.path().join("a");
        std::fs::create_dir(&from).unwrap();
        Command::new("mv")
            .args(["-n", "-T", "--"])
            .arg(&from)
            .arg(root.path().join("b"))
            .output()
            .unwrap()
            .status
            .success()
    }

    #[tokio::test]
    async fn a_put_back_without_t_reports_a_lock_moved_into_a_new_one() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let mine = LockToken::random();
        assert!(take(tmp, &mine).await.success());
        // Another run makes a lock at the name just before the plain `mv`
        // (no `-T`) of a put-back: `mv` moves the lock into it.
        let shim = "mv() { case $2 in -T) ;; *) for a; do :; done; \
                    if [ \"$a\" = \"$L\" ] && ! [ -e \"$L\" ]; then mkdir -m 700 \"$L\"; fi ;; esac; \
                    command mv \"$@\"; }";
        let out = shimmed(tmp, shim, &["remove", "fedcba9876543210fedcba9876543210"]);
        if mv_has_t() {
            // `mv -n -T` put it back at once: the shimmed `mv` never ran.
            assert_eq!(out.status.code(), Some(LOCK_CHANGED), "{out:?}");
            assert_eq!(names(tmp), [name().as_str()]);
            return;
        }
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let at = format!("apvm: left a lock in {}/{}/l", text(tmp), name());
        let physical = format!(
            "apvm: left a lock in {}/{}/l",
            text(&tmp.canonicalize().unwrap()),
            name()
        );
        assert!(
            stderr.contains(&at) || stderr.contains(&physical),
            "{stderr}"
        );
        assert_eq!(names(&lock), ["l"]);
        assert_eq!(names(tmp), [name().as_str()], "no private directory left");
    }

    #[tokio::test]
    async fn a_lock_released_before_it_was_seen_is_taken() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let other = LockToken::random();
        assert!(take(tmp, &other).await.success());
        // The holder releases its lock right after this run's `mkdir`
        // failed on it: the name is free when the script looks.
        let once = root.path().join("released");
        let shim = format!(
            "mkdir() {{ command mkdir \"$@\"; s=$?; if ! [ -e '{}' ]; then : >'{}'; rm -rf \"$L\"; fi; return $s; }}",
            once.display(),
            once.display()
        );
        let out = shimmed(tmp, &shim, &TAKE);
        assert!(out.status.success(), "{out:?}");
        let file = std::fs::read_to_string(lock.join("holder")).unwrap();
        assert!(file.starts_with(&format!("token={TOKEN}\n")), "{file}");
    }

    /// The age `path` has, in whole minutes.
    ///
    /// # Arguments
    ///
    /// * `path` - A directory
    fn minutes_old(path: &Path) -> u64 {
        let modified = std::fs::metadata(path).unwrap().modified().unwrap();
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default()
            .as_secs()
            / 60
    }

    #[tokio::test]
    async fn a_refresh_keeps_only_its_own_lock_alive() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let mine = LockToken::random();
        let refresh = |token| LockCommand::Refresh { token };
        // No lock: absent.
        assert_eq!(run(tmp, refresh(&mine)).await.status, LOCK_ABSENT);
        assert!(take(tmp, &mine).await.success());
        // 29 minutes without a refresh, then one: young again, so another
        // run past the 30 minutes still finds it busy, not stale.
        age(&lock, 29);
        let done = run(tmp, refresh(&mine)).await;
        assert!(done.success() && done.stdout.is_empty(), "{done:?}");
        assert_eq!(minutes_old(&lock), 0);
        age(&lock, 29);
        assert!(run(tmp, refresh(&mine)).await.success());
        let other = LockToken::random();
        let busy = take(tmp, &other).await;
        assert_eq!(busy.status, LOCK_BUSY, "{busy:?}");
        assert!(!current(&busy).stale);
        // Its own lock past 30 minutes is still its own: refreshed.
        age(&lock, 45);
        assert!(run(tmp, refresh(&mine)).await.success());
        assert_eq!(minutes_old(&lock), 0);
        // Another token's lock is described and left as it is.
        age(&lock, 10);
        let changed = run(tmp, refresh(&other)).await;
        assert_eq!(changed.status, LOCK_CHANGED, "{changed:?}");
        assert_eq!(current(&changed).token(), Some(&mine));
        assert_eq!(minutes_old(&lock), 10);
        // A holder-less lock is nobody's to refresh.
        std::fs::remove_file(lock.join("holder")).unwrap();
        age(&lock, 10);
        assert_eq!(run(tmp, refresh(&mine)).await.status, LOCK_CHANGED);
        assert_eq!(minutes_old(&lock), 10);
        // Something else at the name: busy, untouched.
        std::fs::remove_dir(&lock).unwrap();
        std::fs::write(&lock, "").unwrap();
        let foreign = run(tmp, refresh(&mine)).await;
        assert_eq!(foreign.status, LOCK_BUSY, "{foreign:?}");
        assert!(!current(&foreign).directory);
    }

    #[tokio::test]
    async fn a_refresh_never_claims_a_lock_that_changed_under_its_touch() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        let mine = token(TOKEN);
        let refresh = ["refresh", TOKEN];
        // A stale break moves the lock aside between the token check and
        // the touch: `touch -c` on the missing name succeeds, but the lock
        // is gone.
        assert!(take(tmp, &mine).await.success());
        let aside = root.path().join("aside");
        let shim = format!(
            "touch() {{ command mv \"$L\" '{}'; command touch \"$@\"; }}",
            aside.display()
        );
        let out = shimmed(tmp, &shim, &refresh);
        assert_eq!(out.status.code(), Some(LOCK_ABSENT), "{out:?}");
        assert!(!lock.exists());
        std::fs::remove_dir_all(&aside).unwrap();
        // ... and another run takes the name before the touch: its lock is
        // described, never claimed.
        assert!(take(tmp, &mine).await.success());
        let other = "fedcba9876543210fedcba9876543210";
        let shim = format!(
            "touch() {{ command rm -rf \"$L\"; command mkdir \"$L\"; \
             printf 'token={other}\\n' >\"$L/holder\"; command touch \"$@\"; }}"
        );
        let out = shimmed(tmp, &shim, &refresh);
        assert_eq!(out.status.code(), Some(LOCK_CHANGED), "{out:?}");
        let current = parse(&out.stdout).unwrap().current.unwrap();
        assert_eq!(current.token(), Some(&token(other)));
    }

    #[tokio::test]
    async fn a_holder_that_cannot_be_written_removes_only_a_lock_proven_its_own() {
        let root = safe_tempdir();
        let tmp = root.path();
        // The write fails after the token line (a failing `date`): the
        // lock is this run's by its token, so it is removed, nothing left.
        let out = shimmed(tmp, "date() { return 1; }", &TAKE);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("apvm: cannot write the holder of "),
            "{stderr}"
        );
        assert!(!stderr.contains("expires"), "{stderr}");
        assert!(names(tmp).is_empty(), "{:?}", names(tmp));
        // The holder lost its token (an empty file): nothing proves the
        // lock this run's, so it is left to expire, and said so.
        let shim = "date() { : >\"$L/holder\"; return 1; }";
        let out = shimmed(tmp, shim, &TAKE);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("; it expires after 30 minutes"), "{stderr}");
        assert_eq!(names(tmp), [name().as_str()]);
    }

    #[tokio::test]
    async fn a_holder_that_cannot_be_written_never_removes_another_runs_lock() {
        let root = safe_tempdir();
        let tmp = root.path();
        let lock = tmp.join(name().as_str());
        // The holder's write fails (a shimmed `date`), and by then the new
        // lock was moved away and another run took the name.
        let away = root.path().join("away");
        let other = "fedcba9876543210fedcba9876543210";
        let shim = format!(
            "date() {{ command mv \"$L\" '{}'; command mkdir -m 700 \"$L\"; \
             printf 'token={other}\\n' >\"$L/holder\"; return 1; }}",
            away.display()
        );
        let out = shimmed(tmp, &shim, &TAKE);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let file = std::fs::read_to_string(lock.join("holder")).unwrap();
        assert_eq!(
            file,
            format!("token={other}\n"),
            "the other run's lock stays"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("apvm: cannot write the holder of "),
            "{stderr}"
        );
        assert!(stderr.contains("; it expires after 30 minutes"), "{stderr}");
        // Nothing at the name: nothing removed, nothing said to be left.
        std::fs::remove_dir_all(&lock).unwrap();
        std::fs::remove_dir_all(&away).unwrap();
        let shim = format!(
            "mkdir() {{ command mkdir \"$@\"; s=$?; [ $s = 0 ] && command mv \"$L\" '{}'; \
             return $s; }}",
            away.display()
        );
        let out = shimmed(tmp, &shim, &TAKE);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("expires"),
            "{out:?}"
        );
        assert!(away.exists() && !lock.exists());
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

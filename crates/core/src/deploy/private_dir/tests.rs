//! Private directories: [`create_in`] makes a locked `0700` directory and
//! sweeps beside it; the sweep removes only this user's old `0700`
//! directories named as `create_in` names them whose lock is free. Young,
//! locked, foreign-owned, wrongly named or moded entries, files and
//! symbolic links (and what they point to) stay.

use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;

use super::*;

/// Older than [`STALE_AFTER`].
const OLD: Duration = Duration::from_secs(25 * 60 * 60);

/// Set `path`'s modification time to `age` ago (a directory's changes
/// when entries are added, so this comes last).
fn age(path: &Path, age: Duration) {
    let time = SystemTime::now()
        .checked_sub(age)
        .expect("a time in the past");
    File::open(path)
        .expect("open")
        .set_modified(time)
        .expect("set mtime");
}

/// A directory `name` in `root` with `mode`, holding a file, modified
/// `ago`.
fn dir(root: &Path, name: &str, mode: u32, ago: Duration) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = root.join(name);
    fs::create_dir(&path).expect("mkdir");
    fs::write(path.join("imagify.zip"), b"zip").expect("write");
    fs::set_permissions(&path, Permissions::from_mode(mode)).expect("chmod");
    age(&path, ago);
    path
}

/// This process's uid, as the files it makes carry it.
fn my_uid(root: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt;

    fs::metadata(root).expect("stat").uid()
}

#[test]
fn only_the_exact_private_name_matches() {
    for name in [
        "apvm-deploy-a1B2c3",
        "apvm-deploy-000000",
        "apvm-deploy-ZZZZZZ",
    ] {
        assert!(is_private_name(OsStr::new(name)), "{name}");
    }
    for name in [
        "apvm-deploy-",
        "apvm-deploy-abc",
        "apvm-deploy-abcdefg",
        "apvm-deploy-abc.ef",
        "apvm-deploy-abc-ef",
        "apvm-deploy-ábcde",
        "xapvm-deploy-abcdef",
        "APVM-DEPLOY-abcdef",
        "other-abcdef",
    ] {
        assert!(!is_private_name(OsStr::new(name)), "{name}");
    }
}

#[test]
fn an_old_private_directory_of_this_user_is_removed() {
    let root = TempDir::new().expect("root");
    let old = dir(root.path(), "apvm-deploy-old111", 0o700, OLD);
    let removed = sweep(
        root.path(),
        my_uid(root.path()),
        SystemTime::now(),
        STALE_AFTER,
    );
    assert_eq!(removed, 1);
    assert!(!old.exists());
}

#[test]
fn young_foreign_or_unexpected_entries_are_kept() {
    let root = TempDir::new().expect("root");
    let uid = my_uid(root.path());
    let young = dir(root.path(), "apvm-deploy-young1", 0o700, Duration::ZERO);
    let just_young = dir(
        root.path(),
        "apvm-deploy-young2",
        0o700,
        STALE_AFTER - Duration::from_secs(60),
    );
    let open_mode = dir(root.path(), "apvm-deploy-mode01", 0o755, OLD);
    let setgid = dir(root.path(), "apvm-deploy-mode02", 0o2700, OLD);
    let misnamed = dir(root.path(), "apvm-deploy-toolong", 0o700, OLD);
    let other = dir(root.path(), "build-abcdef", 0o700, OLD);
    let future = dir(root.path(), "apvm-deploy-future", 0o700, Duration::ZERO);
    File::open(&future)
        .expect("open")
        .set_modified(SystemTime::now() + OLD)
        .expect("set mtime");
    let file = root.path().join("apvm-deploy-file01");
    fs::write(&file, b"x").expect("write");
    age(&file, OLD);
    let kept = [
        young, just_young, open_mode, setgid, misnamed, other, future, file,
    ];

    assert_eq!(sweep(root.path(), uid, SystemTime::now(), STALE_AFTER), 0);
    for path in &kept {
        assert!(path.exists(), "{} kept", path.display());
    }
}

#[test]
fn a_directory_of_another_user_is_kept() {
    let root = TempDir::new().expect("root");
    let old = dir(root.path(), "apvm-deploy-other1", 0o700, OLD);
    // Owned by this user, so foreign to any other uid.
    let other_uid = my_uid(root.path()).wrapping_add(1);
    assert_eq!(
        sweep(root.path(), other_uid, SystemTime::now(), STALE_AFTER),
        0
    );
    assert!(old.exists());
}

#[test]
fn symbolic_links_are_never_followed() {
    let root = TempDir::new().expect("root");
    let elsewhere = TempDir::new().expect("elsewhere");
    let uid = my_uid(root.path());
    // An old private-looking directory reached only through links: a link
    // named as a private directory, and a link inside a swept one.
    let target = dir(elsewhere.path(), "target", 0o700, OLD);
    let link = root.path().join("apvm-deploy-link01");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let swept = root.path().join("apvm-deploy-swept1");
    fs::create_dir(&swept).expect("mkdir");
    std::os::unix::fs::symlink(&target, swept.join("inner")).expect("symlink");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&swept, Permissions::from_mode(0o700)).expect("chmod");
    }
    age(&swept, OLD);

    assert_eq!(sweep(root.path(), uid, SystemTime::now(), STALE_AFTER), 1);
    assert!(!swept.exists(), "the real stale directory goes");
    assert!(fs::symlink_metadata(&link).is_ok(), "the link stays");
    assert!(
        target.join("imagify.zip").exists(),
        "the target is untouched"
    );
}

#[test]
fn sweeping_beside_a_fresh_directory_keeps_it_and_removes_the_old() {
    let root = TempDir::new().expect("root");
    let fresh = dir(root.path(), "apvm-deploy-fresh1", 0o700, Duration::ZERO);
    let old = dir(root.path(), "apvm-deploy-old222", 0o700, OLD);
    assert_eq!(sweep_beside(&fresh), 1);
    assert!(fresh.exists());
    assert!(!old.exists());
}

#[test]
fn a_missing_root_sweeps_nothing() {
    let root = TempDir::new().expect("root");
    let missing = root.path().join("missing");
    assert_eq!(sweep(&missing, 0, SystemTime::now(), STALE_AFTER), 0);
    assert_eq!(sweep_beside(&missing.join("apvm-deploy-abcdef")), 0);
}

#[test]
fn a_regular_0700_file_named_as_a_private_dir_is_kept() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().expect("root");
    let file = root.path().join("apvm-deploy-file02");
    fs::write(&file, b"x").expect("write");
    fs::set_permissions(&file, Permissions::from_mode(0o700)).expect("chmod");
    age(&file, OLD);
    let uid = my_uid(root.path());
    // Only the kind differs from a stale directory with the same owner,
    // mode and age.
    let twin = dir(root.path(), "apvm-deploy-twin01", 0o700, OLD);
    let stale = |path: &Path| {
        let meta = fs::symlink_metadata(path).expect("stat");
        is_stale(&meta, uid, SystemTime::now(), STALE_AFTER)
    };
    assert!(stale(&twin));
    assert!(!stale(&file));
    assert_eq!(sweep(root.path(), uid, SystemTime::now(), STALE_AFTER), 1);
    assert!(file.is_file());
    assert!(!twin.exists());
}

/// Set (to `1`) only in the child process that
/// [`a_locked_old_directory_is_kept_until_its_lock_is_free`] re-runs
/// itself in.
const LOCK_CHILD_ENV: &str = "APVM_TEST_PRIVATE_DIR_LOCK_CHILD";

/// A `flock` belongs to the open file description, and every child that
/// another test of this (multi-threaded) binary spawns shares `held`'s
/// until its `exec` closes it (`O_CLOEXEC`). The lock can so outlive
/// `drop(held)` for a moment, and the sweep right after it fail its
/// `try_lock` (seen on macOS CI). The test therefore re-runs itself alone
/// in a child of the test binary, where nothing else spawns, and that
/// child does the checks ([`kept_while_locked_then_removed`]).
#[test]
fn a_locked_old_directory_is_kept_until_its_lock_is_free() {
    if std::env::var_os(LOCK_CHILD_ENV).is_some() {
        kept_while_locked_then_removed();
        return;
    }
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let name = format!("{module}::a_locked_old_directory_is_kept_until_its_lock_is_free");
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env(LOCK_CHILD_ENV, "1")
        .output()
        .expect("run the child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    // Guards against a filter that matched nothing (0 tests also passes).
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

/// The checks of [`a_locked_old_directory_is_kept_until_its_lock_is_free`]:
/// an old private directory is kept while another open file description
/// holds its lock, and the first sweep after that lock is released
/// removes it.
fn kept_while_locked_then_removed() {
    let root = TempDir::new().expect("root");
    let uid = my_uid(root.path());
    let old = root.path().join("apvm-deploy-locked");
    fs::create_dir(&old).expect("mkdir");
    // A live run's lock: another open file description holds it.
    let held = open_lock(&old).expect("lock file");
    held.lock().expect("lock");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&old, Permissions::from_mode(0o700)).expect("chmod");
    }
    age(&old, OLD);

    assert_eq!(sweep(root.path(), uid, SystemTime::now(), STALE_AFTER), 0);
    assert!(old.join(LOCK_FILE).exists(), "the in-use directory stays");

    drop(held);
    assert_eq!(sweep(root.path(), uid, SystemTime::now(), STALE_AFTER), 1);
    assert!(!old.exists(), "unlocked, it goes");
}

#[test]
fn a_lock_path_that_is_a_link_keeps_the_directory() {
    let root = TempDir::new().expect("root");
    let elsewhere = TempDir::new().expect("elsewhere");
    let target = elsewhere.path().join("target");
    fs::write(&target, b"keep").expect("write");
    let old = dir(root.path(), "apvm-deploy-linked", 0o700, Duration::ZERO);
    std::os::unix::fs::symlink(&target, old.join(LOCK_FILE)).expect("symlink");
    age(&old, OLD);

    assert_eq!(
        sweep(
            root.path(),
            my_uid(root.path()),
            SystemTime::now(),
            STALE_AFTER
        ),
        0
    );
    assert!(old.exists());
    assert_eq!(fs::read(&target).expect("read"), b"keep");
}

/// The helper every build uses: a private, locked directory in `root`,
/// made before the abandoned ones beside it are swept (a locked one is
/// kept); dropping it removes it.
#[test]
fn create_in_makes_a_locked_private_dir_and_sweeps_beside_it() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().expect("root");
    let abandoned = dir(root.path(), "apvm-deploy-old333", 0o700, OLD);
    let in_use = root.path().join("apvm-deploy-inuse1");
    fs::create_dir(&in_use).expect("mkdir");
    let held = open_lock(&in_use).expect("lock file");
    held.lock().expect("lock");
    fs::set_permissions(&in_use, Permissions::from_mode(0o700)).expect("chmod");
    age(&in_use, OLD);

    let made = create_in(root.path()).expect("made");
    let path = made.path().to_path_buf();
    assert_eq!(path.parent(), Some(root.path()));
    assert!(is_private_name(path.file_name().expect("name")));
    let mode = fs::metadata(&path).expect("stat").permissions().mode();
    assert_eq!(mode & 0o7777, 0o700);
    assert!(!abandoned.exists(), "swept");
    assert!(in_use.exists(), "a locked one is kept");
    // Held while `made` lives.
    let probe = open_lock(&path).expect("open");
    assert!(probe.try_lock().is_err(), "the new directory is locked");

    drop(made);
    assert!(!path.exists(), "dropping it removes it");
    drop(held);
}

/// Dropping a [`PrivateDir`] frees its lock even while another copy of
/// its open file description lives on (as one a spawned child inherits
/// until its `exec` does): closing a copy alone would not release a
/// `flock`. A hard link outside the directory reaches the lock file after
/// the directory is removed, through a new open file description.
#[test]
fn dropping_a_private_dir_unlocks_even_while_a_copy_stays_open() {
    let root = TempDir::new().expect("root");
    let made = create_in(root.path()).expect("made");
    let link = root.path().join("lock-link");
    fs::hard_link(made.path().join(LOCK_FILE), &link).expect("hard link");
    let copy = made.lock.try_clone().expect("clone");
    let probe = File::options()
        .read(true)
        .write(true)
        .open(&link)
        .expect("probe");
    assert!(probe.try_lock().is_err(), "locked while it lives");

    drop(made);
    assert!(probe.try_lock().is_ok(), "free although `copy` is open");
    drop(copy);
}

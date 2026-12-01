//! The sweep of abandoned private build directories: only this user's
//! old `0700` directories named as `private_dir` names them go; young,
//! foreign-owned, wrongly named or moded entries, files and symbolic links
//! (and what they point to) stay.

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

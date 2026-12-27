//! Tests of the shared private file handling: opening, the lock, atomic
//! replacement, refused entries and paths, and that errors speak in the
//! caller's words. [`crate::inventory::io`]'s tests cover it further, with
//! links and files swapped while they are opened, and concurrent writers.

use std::io::{Read, Write};

use super::*;

/// Words of a caller other than the inventory, each different.
const CONTEXTS: Contexts = Contexts {
    path: "test: path",
    dir: "test: dir",
    read: "test: read",
    write: "test: write",
    open_lock: "test: open lock",
    lock: "test: lock",
};

/// A fresh temp directory (its path), removed on drop.
struct TempDir(
    PathBuf,
    #[expect(dead_code, reason = "removes the directory on drop")] tempfile::TempDir,
);

impl TempDir {
    /// Create a unique directory under the system temp dir.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self(dir.path().to_path_buf(), dir)
    }

    /// The path of the file under test inside it.
    fn inventory(&self) -> PathBuf {
        self.0.join("inventory.json")
    }

    /// The names in the directory, sorted.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// Take the lock of `path` without waiting.
fn try_acquire(path: &Path) -> Result<FileLock, FileError> {
    FileLock::acquire(path, Duration::ZERO, &CONTEXTS)
}

/// Replace `path` with `text`.
fn write_text(path: &Path, text: &str) -> Result<(), FileError> {
    replace(path, &CONTEXTS, |file| file.write_all(text.as_bytes()))
}

/// The context and path of an [`FileError::Io`].
fn context_of(error: &FileError) -> (&'static str, &Path) {
    match error {
        FileError::Io { context, path, .. } => (context, path),
        other => panic!("expected Io, got {other:?}"),
    }
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

// ---- names, temp files, polling ----

#[test]
fn temp_names_are_hidden_and_unique() {
    let a = temp_name(OsStr::new("inventory.json"));
    let b = temp_name(OsStr::new("inventory.json"));
    assert_ne!(a, b);
    let a = a.to_string_lossy().into_owned();
    let prefix = format!(".inventory.json.{}.", std::process::id());
    assert!(a.starts_with(&prefix) && a.ends_with(".tmp"), "{a}");
}

#[test]
fn only_names_made_for_the_very_file_are_its_temp_names() {
    let name = OsStr::new("inventory.json");
    assert!(is_temp_name(&temp_name(name), name));
    let max = format!(".inventory.json.{}.{}.tmp", u32::MAX, u64::MAX);
    for temp in [".inventory.json.1.0.tmp", &max] {
        assert!(is_temp_name(OsStr::new(temp), name), "{temp}");
    }
    for other in LOOK_ALIKES {
        assert!(!is_temp_name(OsStr::new(other), name), "{other}");
    }
    // A file whose name goes on with a number has temp files of its own.
    let numbered = OsStr::new("inventory.json.7");
    assert!(is_temp_name(&temp_name(numbered), numbered));
    assert!(!is_temp_name(&temp_name(numbered), name));
    assert!(!is_temp_name(&temp_name(name), numbered));
}

/// Names close to a temp file's of `inventory.json`, but not one.
const LOOK_ALIKES: &[&str] = &[
    "inventory.json.1.2.tmp",
    ".inventory.json.tmp",
    ".inventory.json.1.tmp",
    ".inventory.json.1.2",
    ".inventory.json.1.2.tmp.bak",
    ".inventory.json.1.2.3.tmp",
    ".inventory.json..2.tmp",
    ".inventory.json.1..tmp",
    ".inventory.json.01.2.tmp",
    ".inventory.json.+1.2.tmp",
    ".inventory.json.1a.2.tmp",
    ".inventory.json.old.1.2.tmp",
    ".other.json.1.2.tmp",
];

#[test]
fn a_leftover_temp_file_is_skipped_never_overwritten() {
    let dir = TempDir::new();
    let path = dir.inventory();
    let stale = dir.0.join(".stale.tmp");
    fs::write(&stale, "stale").unwrap();
    let mut names = [".stale.tmp", ".fresh.tmp"].into_iter().map(OsString::from);
    let (temp, file) =
        TempPath::create_named(&path, CONTEXTS.write, || names.next().unwrap_or_default()).unwrap();
    assert_eq!(temp.path, dir.0.join(".fresh.tmp"));
    assert_eq!(fs::read_to_string(&stale).unwrap(), "stale");
    drop(file);
    drop(temp);
    // Dropped without a rename: the temp file is gone, the leftover stays.
    assert_eq!(dir.names(), [".stale.tmp"]);

    // Every name taken: an error naming the target.
    let err =
        TempPath::create_named(&path, CONTEXTS.write, || OsString::from(".stale.tmp")).unwrap_err();
    assert!(
        matches!(&err, FileError::Io { context: "test: write", path: at, source }
            if at == &path && source.kind() == io::ErrorKind::AlreadyExists),
        "{err:?}"
    );
}

#[test]
fn lock_and_parent_names() {
    assert_eq!(
        sibling(Path::new("/x/inventory.json"), LOCK_SUFFIX).unwrap(),
        Path::new("/x/inventory.json.lock")
    );
    assert_eq!(
        sibling(Path::new("inventory.json"), LOCK_SUFFIX).unwrap(),
        Path::new("inventory.json.lock")
    );
    assert_eq!(parent_dir(Path::new("inventory.json")), Path::new("."));
    assert_eq!(parent_dir(Path::new("/x/inventory.json")), Path::new("/x"));
    assert!(sibling(Path::new("/"), LOCK_SUFFIX).is_err());
    // A name is accepted only as the path's last text.
    assert_eq!(
        file_name(Path::new("a/inventory.json")).unwrap(),
        "inventory.json"
    );
    for path in ["", "/", "..", "a/..", "a/b/", "a/b/.", "a/b//"] {
        assert!(file_name(Path::new(path)).is_err(), "{path:?}");
    }
}

#[test]
fn a_zero_wait_polls_a_busy_lock_exactly_once() {
    // Counted, not timed: a loaded machine cannot fail it.
    let mut attempts = 0;
    let err = poll_lock(
        || {
            attempts += 1;
            Err(TryLockError::WouldBlock)
        },
        Path::new("inventory.json.lock"),
        Duration::ZERO,
        CONTEXTS.lock,
    )
    .unwrap_err();
    assert!(matches!(err, FileError::Busy { .. }), "{err:?}");
    assert_eq!(attempts, 1);
}

#[test]
fn a_busy_lock_is_polled_again_until_free_within_the_wait() {
    let mut attempts = 0;
    poll_lock(
        || {
            attempts += 1;
            if attempts < 3 {
                Err(TryLockError::WouldBlock)
            } else {
                Ok(())
            }
        },
        Path::new("inventory.json.lock"),
        Duration::from_secs(600),
        CONTEXTS.lock,
    )
    .unwrap();
    assert_eq!(attempts, 3);
}

#[cfg(unix)]
#[test]
fn same_entry_tells_files_apart() {
    let dir = TempDir::new();
    let (a, b) = (dir.0.join("a"), dir.0.join("b"));
    fs::write(&a, "").unwrap();
    fs::write(&b, "").unwrap();
    let meta = |p: &Path| fs::symlink_metadata(p).unwrap();
    let opened = |p: &Path| File::open(p).unwrap().metadata().unwrap();
    assert!(same_entry(&meta(&a), &opened(&a)));
    assert!(!same_entry(&meta(&a), &opened(&b)));
    // A directory is never "the same regular file".
    assert!(!same_entry(&meta(&dir.0), &opened(&dir.0)));
}

// ---- the caller's words ----

#[test]
fn every_operation_refuses_a_path_naming_no_file_in_the_callers_words() {
    for path in ["", "/", "..", "a/b/", "a/.", "inventory.json."] {
        let path = Path::new(path);
        for err in [
            check_path(path, &CONTEXTS).unwrap_err(),
            check_target(path, &CONTEXTS).unwrap_err(),
            open(path, &CONTEXTS).unwrap_err(),
            try_acquire(path).unwrap_err(),
        ] {
            assert_eq!(context_of(&err), (CONTEXTS.path, path));
        }
    }
    // `replace` looks at the entry first, so only a missing one gets there.
    let dir = TempDir::new();
    let path = dir.0.join("inventory.json.");
    let err = write_text(&path, "x").unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.path, path.as_path()));
    assert_eq!(dir.names(), Vec::<String>::new());
}

#[test]
fn a_directory_that_cannot_be_created_is_named() {
    let dir = TempDir::new();
    let blocker = dir.0.join("blocker");
    fs::write(&blocker, "").unwrap();
    let err = try_acquire(&blocker.join("inventory.json")).unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.dir, blocker.as_path()));
}

// Windows reports a file in place of a directory as "path not found", which
// reads as missing.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_opened_is_an_error_not_missing() {
    let dir = TempDir::new();
    let blocker = dir.0.join("blocker");
    fs::write(&blocker, "").unwrap();
    let path = blocker.join("inventory.json");
    let err = open(&path, &CONTEXTS).unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.read, path.as_path()));
}

#[cfg(unix)]
#[test]
fn a_lock_file_that_cannot_be_opened_is_named() {
    let dir = TempDir::new();
    // The name fits the 255-byte limit; with `.lock` it no longer does.
    let path = dir.0.join("n".repeat(252));
    let lock = sibling(&path, LOCK_SUFFIX).unwrap();
    let err = try_acquire(&path).unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.open_lock, lock.as_path()));
}

#[test]
fn a_lock_that_cannot_be_taken_is_an_error_at_once() {
    let lock = Path::new("inventory.json.lock");
    let mut attempts = 0;
    let err = poll_lock(
        || {
            attempts += 1;
            Err(TryLockError::Error(io::Error::other("no locks here")))
        },
        lock,
        Duration::from_secs(600),
        CONTEXTS.lock,
    )
    .unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.lock, lock));
    assert_eq!(attempts, 1);
}

#[test]
fn errors_say_what_happened_and_where() {
    let path = PathBuf::from("/x/a\u{1b}b");
    let shown = "/x/a\\u{1b}b";
    let error = FileError::Io {
        context: CONTEXTS.read,
        path: path.clone(),
        source: io::Error::other("boom"),
    };
    assert_eq!(error.to_string(), format!("test: read {shown}: boom"));
    let error = FileError::NotAFile {
        path: path.clone(),
        found: FileKind::Symlink,
    };
    assert_eq!(
        error.to_string(),
        format!("refusing {shown}: it is a symbolic link, not a regular file")
    );
    let error = FileError::Busy {
        path,
        waited: LOCK_WAIT,
    };
    assert_eq!(
        error.to_string(),
        format!("cannot lock {shown}: another process held it for 10 s")
    );
}

// ---- open ----

#[test]
fn open_reads_a_file_and_creates_nothing_for_a_missing_one() {
    let dir = TempDir::new();
    let path = dir.inventory();
    assert!(open(&path, &CONTEXTS).unwrap().is_none());
    assert!(open(&dir.0.join("a/b"), &CONTEXTS).unwrap().is_none());
    assert_eq!(dir.names(), Vec::<String>::new());

    fs::write(&path, "content").unwrap();
    let mut file = open(&path, &CONTEXTS).unwrap().unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "content");
    // Opened for reading only.
    assert!(file.write_all(b"x").is_err());
}

// ---- entries that are no regular file ----

/// Assert that everything but [`check_path`] refuses `path` as `found`.
fn assert_refused(path: &Path, expected: FileKind) {
    check_path(path, &CONTEXTS).unwrap();
    for err in [
        check_target(path, &CONTEXTS).unwrap_err(),
        open(path, &CONTEXTS).unwrap_err(),
        write_text(path, "x").unwrap_err(),
    ] {
        assert!(
            matches!(&err, FileError::NotAFile { path: at, found } if at == path && *found == expected),
            "{err:?}"
        );
    }
}

#[test]
fn a_directory_is_refused_as_the_file_and_as_the_lock_file() {
    let dir = TempDir::new();
    let path = dir.inventory();
    fs::create_dir(&path).unwrap();
    assert_refused(&path, FileKind::Directory);
    assert_eq!(dir.names(), ["inventory.json"]);

    let err = {
        let locked = dir.0.join("other");
        fs::create_dir(dir.0.join("other.lock")).unwrap();
        try_acquire(&locked).unwrap_err()
    };
    assert!(
        matches!(&err, FileError::NotAFile { path, found: FileKind::Directory } if *path == dir.0.join("other.lock")),
        "{err:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_is_refused_and_its_target_untouched() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new();
    let target = dir.0.join("target");
    fs::write(&target, "theirs").unwrap();
    let path = dir.inventory();
    symlink(&target, &path).unwrap();
    assert_refused(&path, FileKind::Symlink);
    assert_eq!(fs::read_to_string(&target).unwrap(), "theirs");
    // A dangling one is refused too, not read as missing.
    fs::remove_file(&target).unwrap();
    assert_refused(&path, FileKind::Symlink);
    assert_eq!(dir.names(), ["inventory.json"]);
}

// ---- the lock ----

#[test]
fn a_held_lock_is_busy_until_dropped() {
    let dir = TempDir::new();
    let path = dir.inventory();
    let held = try_acquire(&path).unwrap();
    let wait = Duration::from_millis(20);
    let err = FileLock::acquire(&path, wait, &CONTEXTS).unwrap_err();
    assert!(
        matches!(&err, FileError::Busy { path, waited } if *path == dir.0.join("inventory.json.lock") && *waited == wait),
        "{err:?}"
    );
    // Another file's lock is free.
    drop(try_acquire(&dir.0.join("other")).unwrap());
    drop(held);
    drop(try_acquire(&path).unwrap());
    // The file itself is never created by its lock.
    assert_eq!(dir.names(), ["inventory.json.lock", "other.lock"]);
}

#[test]
fn whether_a_lock_file_exists_is_told_without_making_one() {
    let dir = TempDir::new();
    let path = dir.inventory();
    write_text(&path, "text").unwrap();
    assert!(!FileLock::file_exists(&path));
    assert!(!FileLock::file_exists(Path::new("")));
    assert_eq!(dir.names(), ["inventory.json"]);

    let held = try_acquire(&path).unwrap();
    assert!(FileLock::file_exists(&path));
    drop(held);
    assert!(FileLock::file_exists(&path));
    // What `acquire` refuses is there too, and makes it create nothing.
    fs::create_dir(dir.0.join("other.lock")).unwrap();
    assert!(FileLock::file_exists(&dir.0.join("other")));
}

// ---- replace ----

#[test]
fn replace_writes_the_whole_content_and_leaves_no_temp_file() {
    let dir = TempDir::new();
    let path = dir.inventory();
    for text in ["first, longer", "second"] {
        write_text(&path, text).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    assert_eq!(dir.names(), ["inventory.json"]);
}

#[test]
fn a_failed_write_keeps_the_old_file_and_leaves_no_temp_file() {
    let dir = TempDir::new();
    let path = dir.inventory();
    write_text(&path, "old").unwrap();
    let err = replace(&path, &CONTEXTS, |file| {
        file.write_all(b"half")?;
        Err(io::Error::other("disk full"))
    })
    .unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.write, path.as_path()));
    assert!(err.to_string().ends_with(": disk full"), "{err}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(dir.names(), ["inventory.json"]);
}

#[test]
fn a_failed_rename_is_a_write_error_and_leaves_no_temp_file() {
    let dir = TempDir::new();
    let path = dir.inventory();
    // A directory appears at the path after it was checked.
    let err = replace(&path, &CONTEXTS, |_| fs::create_dir(&path)).unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.write, path.as_path()));
    assert!(path.is_dir());
    assert_eq!(dir.names(), ["inventory.json"]);
}

// ---- remove ----

#[test]
fn remove_deletes_the_file_only_and_accepts_a_missing_one() {
    let dir = TempDir::new();
    let path = dir.inventory();
    let _lock = try_acquire(&path).unwrap();
    write_text(&path, "x").unwrap();
    for _ in 0..2 {
        remove(&path, &CONTEXTS).unwrap();
        assert_eq!(dir.names(), ["inventory.json.lock"]);
    }
    remove(&dir.0.join("a/b"), &CONTEXTS).unwrap();
}

// ---- leftovers ----

#[test]
fn leftovers_are_deleted_and_look_alikes_stay() {
    let dir = TempDir::new();
    let path = dir.inventory();
    write_text(&path, "x").unwrap();
    for name in LOOK_ALIKES {
        fs::write(dir.0.join(name), "theirs").unwrap();
    }
    let folder = ".inventory.json.9.9.tmp";
    fs::create_dir(dir.0.join(folder)).unwrap();
    let mut kept = dir.names();
    for name in [".inventory.json.1.2.tmp", ".inventory.json.34567.0.tmp"] {
        fs::write(dir.0.join(name), "secret").unwrap();
    }
    remove_leftovers(&path);
    kept.sort();
    assert_eq!(dir.names(), kept);
    assert_eq!(fs::read_to_string(&path).unwrap(), "x");

    // Nothing to list, or no file named: no panic, nothing done.
    remove_leftovers(&dir.0.join("missing/inventory.json"));
    remove_leftovers(Path::new(""));
}

#[cfg(unix)]
#[test]
fn a_link_named_as_a_leftover_stays_with_its_target() {
    let dir = TempDir::new();
    let target = dir.0.join("target");
    fs::write(&target, "theirs").unwrap();
    std::os::unix::fs::symlink(&target, dir.0.join(".inventory.json.1.2.tmp")).unwrap();
    remove_leftovers(&dir.inventory());
    assert_eq!(dir.names(), [".inventory.json.1.2.tmp", "target"]);
}

/// The site inventory's writes keep doing only what they did.
#[test]
fn replace_and_remove_leave_leftovers_alone() {
    let dir = TempDir::new();
    let path = dir.inventory();
    let leftover = ".inventory.json.1.2.tmp";
    fs::write(dir.0.join(leftover), "").unwrap();
    write_text(&path, "x").unwrap();
    remove(&path, &CONTEXTS).unwrap();
    assert_eq!(dir.names(), [leftover]);
}

#[test]
fn remove_refuses_what_is_no_regular_file() {
    let dir = TempDir::new();
    let path = dir.inventory();
    fs::create_dir(&path).unwrap();
    let err = remove(&path, &CONTEXTS).unwrap_err();
    assert!(
        matches!(&err, FileError::NotAFile { path: at, found: FileKind::Directory } if *at == path),
        "{err:?}"
    );
    assert!(path.is_dir());
}

#[cfg(unix)]
#[test]
fn remove_refuses_a_link_and_keeps_its_target() {
    let dir = TempDir::new();
    let (path, target) = (dir.inventory(), dir.0.join("target"));
    fs::write(&target, "theirs").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let err = remove(&path, &CONTEXTS).unwrap_err();
    assert!(
        matches!(
            &err,
            FileError::NotAFile {
                found: FileKind::Symlink,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(dir.names(), ["inventory.json", "target"]);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_removed_is_a_write_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let path = dir.inventory();
    write_text(&path, "x").unwrap();
    let set = |mode| fs::set_permissions(&dir.0, fs::Permissions::from_mode(mode)).unwrap();
    set(0o500);
    let result = remove(&path, &CONTEXTS);
    set(0o700);
    if rustix::process::geteuid().is_root() {
        return; // root may remove it all the same
    }
    let err = result.unwrap_err();
    assert_eq!(context_of(&err), (CONTEXTS.write, path.as_path()));
    assert_eq!(dir.names(), ["inventory.json"]);
}

#[cfg(unix)]
#[test]
fn files_and_created_directories_are_private_from_their_creation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let path = dir.0.join("a").join("b").join("inventory.json");
    let _lock = try_acquire(&path).unwrap();
    assert_eq!(mode_of(&dir.0.join("a")), 0o700);
    assert_eq!(mode_of(&dir.0.join("a/b")), 0o700);
    assert_eq!(mode_of(&dir.0.join("a/b/inventory.json.lock")), 0o600);

    // A readable file is replaced by a private one, which is private
    // before anything is written to it.
    fs::write(&path, "old").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    replace(&path, &CONTEXTS, |file| {
        assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        file.write_all(b"new")
    })
    .unwrap();
    assert_eq!(mode_of(&path), 0o600);
}

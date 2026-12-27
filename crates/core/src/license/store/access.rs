//! Who may use the license file. On Unix its mode must keep other users out,
//! and only its owner changes it: a file root leaves in a user's place would
//! lock that user out. Root may read a user's private file, as in a container
//! that mounts the host's `~/.apvm`. Elsewhere access comes from the folder,
//! and nothing is checked.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apvm_sites::private_file::LOCK_WAIT;

/// What the license file is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    /// Only to read it.
    Read,
    /// To write it, or to replace or delete it afterwards.
    Change,
}

/// What a test cannot make happen for real: other users, a file system
/// without modes, a wait worth waiting for. The defaults are the real ones.
pub(super) trait Access {
    /// See [`refusal`].
    fn refusal(&self, file: &File, purpose: Purpose) -> io::Result<Option<String>> {
        refusal(file, purpose)
    }

    /// See [`foreign_folder`].
    fn foreign_folder(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        foreign_folder(path)
    }

    /// How long a change waits for another's lock.
    fn lock_wait(&self) -> Duration {
        LOCK_WAIT
    }
}

/// The real rules.
pub(super) struct SystemAccess;

impl Access for SystemAccess {}

/// Why the open `file` must not hold or give a key ([`refusal_of`]).
///
/// # Returns
///
/// `None` when it may.
///
/// # Errors
///
/// The file could not be inspected.
#[cfg(unix)]
fn refusal(file: &File, purpose: Purpose) -> io::Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    let (mode, owner) = (metadata.mode(), metadata.uid());
    Ok(refusal_of(mode, owner, my_uid(), purpose))
}

/// Elsewhere: never refused.
#[cfg(not(unix))]
fn refusal(_file: &File, _purpose: Purpose) -> io::Result<Option<String>> {
    Ok(None)
}

/// The folder in which `path`, which does not exist, must not be created
/// because it belongs to another user ([`is_foreign`]).
///
/// # Errors
///
/// A folder could not be inspected.
#[cfg(unix)]
fn foreign_folder(path: &Path) -> io::Result<Option<PathBuf>> {
    foreign_folder_for(path, my_uid())
}

/// [`foreign_folder`] for the user `me`. Looks at the folder of `path`, or at
/// the nearest one above it that exists: the missing ones are created there.
///
/// # Errors
///
/// A folder could not be inspected.
#[cfg(unix)]
fn foreign_folder_for(path: &Path, me: u32) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    for folder in path.ancestors().skip(1) {
        // The last ancestor of a relative path is empty.
        let folder = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        match std::fs::metadata(folder) {
            Ok(metadata) => {
                let foreign = is_foreign(metadata.uid(), me);
                return Ok(foreign.then(|| folder.to_path_buf()));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Elsewhere: none is.
#[cfg(not(unix))]
fn foreign_folder(_path: &Path) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

/// The user apvm runs as, who owns the files it creates.
#[cfg(unix)]
fn my_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Pure core of [`refusal`].
///
/// # Arguments
///
/// * `mode` - The file's mode (its type bits are ignored)
/// * `owner` - The file's owner
/// * `me` - The user apvm runs as; root (0) may read any owner's file
/// * `purpose` - What the file is opened for
#[cfg(unix)]
fn refusal_of(mode: u32, owner: u32, me: u32, purpose: Purpose) -> Option<String> {
    let root_reads = me == 0 && purpose == Purpose::Read;
    if owner != me && !root_reads {
        return Some(
            "belongs to another user: run apvm as that user, \
             or point APVM_LICENSES at another file"
                .to_string(),
        );
    }
    if mode & 0o077 == 0 {
        return None;
    }
    let access = if mode & 0o044 == 0 { "used" } else { "read" };
    let mode = mode & 0o7777;
    Some(format!(
        "can be {access} by other users (mode {mode:04o}): run chmod 600 on it, or, \
         if that has no effect, point APVM_LICENSES at a file on another file system"
    ))
}

/// Whether a new file of `me` does not belong in a folder of `owner`: root
/// in anybody else's (`sudo apvm`), whose files there the owner could not
/// use. Other users may share a folder such as `/tmp`.
#[cfg(unix)]
fn is_foreign(owner: u32, me: u32) -> bool {
    me == 0 && owner != me
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use Purpose::{Change, Read};

    const FOREIGN: &str = "belongs to another user: run apvm as that user, \
                           or point APVM_LICENSES at another file";

    #[test]
    fn a_file_open_to_others_is_refused_for_everyone() {
        for (mode, text) in [
            (0o100_644, "can be read by other users (mode 0644)"),
            (0o640, "can be read by other users (mode 0640)"),
            (0o604, "can be read by other users (mode 0604)"),
            (0o620, "can be used by other users (mode 0620)"),
            (0o601, "can be used by other users (mode 0601)"),
            (0o4777, "can be read by other users (mode 4777)"),
        ] {
            let expected = format!(
                "{text}: run chmod 600 on it, or, if that has no effect, \
                 point APVM_LICENSES at a file on another file system"
            );
            for (owner, me, purpose) in [(7, 7, Read), (7, 7, Change), (7, 0, Read)] {
                let refusal = refusal_of(mode, owner, me, purpose);
                assert_eq!(refusal.as_deref(), Some(expected.as_str()));
            }
        }
    }

    #[test]
    fn a_private_file_is_its_owners_to_change_and_roots_to_read() {
        for mode in [0o600, 0o400, 0o700, 0o100_600] {
            for (owner, me, purpose, refused) in [
                (7, 7, Read, false),
                (7, 7, Change, false),
                (0, 0, Change, false),
                (7, 0, Read, false),
                (7, 0, Change, true),
                (7, 8, Read, true),
                (7, 8, Change, true),
                (0, 8, Read, true),
            ] {
                let refusal = refusal_of(mode, owner, me, purpose);
                let expected = refused.then_some(FOREIGN);
                assert_eq!(refusal.as_deref(), expected, "{owner} {me} {purpose:?}");
            }
        }
    }

    /// Fails when the file's owner is compared with itself.
    #[test]
    fn a_real_file_of_root_is_refused_and_ones_own_is_not() {
        let own = tempfile::NamedTempFile::new().unwrap();
        for purpose in [Read, Change] {
            assert_eq!(refusal(own.as_file(), purpose).unwrap(), None);
        }
        if my_uid() == 0 {
            return; // the file below is one's own then
        }
        let theirs = File::open("/etc/passwd").unwrap();
        for purpose in [Read, Change] {
            assert_eq!(refusal(&theirs, purpose).unwrap().as_deref(), Some(FOREIGN));
        }
    }

    #[test]
    fn only_root_has_foreign_folders() {
        assert!(is_foreign(501, 0));
        assert!(!is_foreign(0, 0));
        assert!(!is_foreign(0, 501)); // /tmp
        assert!(!is_foreign(501, 501));
        assert!(!is_foreign(502, 501));
    }

    #[test]
    fn the_nearest_existing_folder_decides() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let owner = dir.path().metadata().unwrap().uid();
        for path in ["licenses.json", "a/b/licenses.json"] {
            let path = dir.path().join(path);
            assert_eq!(foreign_folder_for(&path, owner).unwrap(), None);
            // Root, unless the tests run as root and the folder is its own.
            let expected = (owner != 0).then(|| dir.path().to_path_buf());
            assert_eq!(foreign_folder_for(&path, 0).unwrap(), expected);
        }
        // A bare name is in the current folder, which exists.
        let me = Path::new(".").metadata().unwrap().uid();
        let expected = (me != 0).then(|| PathBuf::from("."));
        for path in ["licenses.json", "no-such-folder/licenses.json"] {
            assert_eq!(
                foreign_folder_for(Path::new(path), 0).unwrap(),
                expected,
                "{path}"
            );
        }
    }

    #[test]
    fn a_folder_that_cannot_be_inspected_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        assert!(foreign_folder(&blocker.join("a/licenses.json")).is_err());
    }
}

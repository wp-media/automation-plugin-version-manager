//! Tests of both ways to read a folder.

use std::ffi::OsStr;
use std::fs;
use std::io::Read;

use tempfile::TempDir;

use super::*;

/// What `kind` is, in words: a file with its content, a link with its target.
fn shown<F>(kind: Kind<F>) -> String {
    match kind {
        Kind::Folder(_) => "folder".to_string(),
        Kind::File(mut file) => {
            let mut content = String::new();
            file.read_to_string(&mut content).unwrap();
            format!("file {content}")
        }
        Kind::Link(target) => format!("link {}", String::from_utf8_lossy(&target)),
    }
}

/// A folder with `b`, `B`-like names and a folder `sub`.
fn sample() -> TempDir {
    let holder = TempDir::new().unwrap();
    fs::write(holder.path().join("b"), "1").unwrap();
    fs::write(holder.path().join("A"), "2").unwrap();
    fs::create_dir(holder.path().join("sub")).unwrap();
    holder
}

/// Both implementations read the same.
macro_rules! reads_a_folder {
    ($test:ident, $folder:ty) => {
        #[test]
        fn $test() {
            let holder = sample();
            let folder = <$folder>::open(holder.path()).unwrap();
            assert_eq!(folder.names().unwrap(), ["A", "b", "sub"]);
            assert!(folder.modified().unwrap() > 1_600_000_000);
            let kind = |name: &str| shown(folder.entry(OsStr::new(name)).unwrap().kind);
            assert_eq!(kind("A"), "file 2");
            assert_eq!(kind("sub"), "folder");
            assert!(folder.entry(OsStr::new("gone")).is_err());
            assert!(<$folder>::open(&holder.path().join("b")).is_err());

            #[cfg(unix)]
            {
                let link = |target: &str, name: &str| {
                    std::os::unix::fs::symlink(target, holder.path().join(name)).unwrap();
                };
                link("b", "to-file");
                link("sub//", "to-folder");
                assert_eq!(kind("to-file"), "link b");
                assert_eq!(kind("to-folder"), "link sub//");
                let _socket =
                    std::os::unix::net::UnixListener::bind(holder.path().join("s")).unwrap();
                assert!(folder.entry(OsStr::new("s")).is_err());
            }
        }
    };
}

#[cfg(unix)]
reads_a_folder!(by_handle_reads_a_folder, by_handle::Folder);
reads_a_folder!(by_path_reads_a_folder, by_path::Folder);

/// The moment between looking at an entry and opening it: what is opened then
/// must not be a link's target.
#[cfg(unix)]
#[test]
fn an_entry_exchanged_for_a_link_is_not_opened() {
    let holder = sample();
    let folder = by_handle::Folder::open(holder.path()).unwrap();
    std::os::unix::fs::symlink("b", holder.path().join("file")).unwrap();
    std::os::unix::fs::symlink("sub", holder.path().join("folder")).unwrap();

    assert!(folder.file(OsStr::new("b")).is_ok());
    assert!(folder.file(OsStr::new("file")).is_err());
    assert!(folder.file(OsStr::new("sub")).is_err());
    assert!(folder.folder(OsStr::new("sub")).is_ok());
    assert!(folder.folder(OsStr::new("folder")).is_err());
}

/// Opening a pipe waits for a writer, unless it is asked not to.
#[cfg(unix)]
#[test]
fn a_file_exchanged_for_a_pipe_does_not_block() {
    let holder = sample();
    let path = holder.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&path).status();
    assert!(made.unwrap().success());
    let folder = by_handle::Folder::open(holder.path()).unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || tell.send(folder.file(OsStr::new("pipe")).is_err()));

    let refused = told.recv_timeout(std::time::Duration::from_secs(10));

    // Frees a reader that waits, so that the test ends.
    let _writer = File::options().read(true).write(true).open(&path).unwrap();
    reader.join().unwrap().unwrap();
    assert_eq!(refused, Ok(true));
}

#[cfg(unix)]
#[test]
fn a_folder_exchanged_for_a_link_is_still_read_itself() {
    let holder = sample();
    let secret = TempDir::new().unwrap();
    fs::write(secret.path().join("file"), "secret").unwrap();
    let sub = holder.path().join("sub");
    fs::write(sub.join("file"), "own").unwrap();
    let folder = by_handle::Folder::open(holder.path()).unwrap();
    let Kind::Folder(opened) = folder.entry(OsStr::new("sub")).unwrap().kind else {
        panic!("no folder");
    };

    fs::rename(&sub, holder.path().join("moved")).unwrap();
    std::os::unix::fs::symlink(secret.path(), &sub).unwrap();

    let file = opened.entry(OsStr::new("file")).unwrap();
    assert_eq!(shown(file.kind), "file own");
}

#[test]
fn a_time_before_1970_counts_as_1970() {
    let holder = sample();
    let file = File::options()
        .write(true)
        .open(holder.path().join("b"))
        .unwrap();
    let early = UNIX_EPOCH - std::time::Duration::from_secs(1000);
    file.set_modified(early).unwrap();
    assert_eq!(modified(&file.metadata().unwrap()), 0);
}

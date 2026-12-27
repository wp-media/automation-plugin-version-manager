//! Process 1 of a build container, run by this machine's bash with a `stat`
//! that says what a test wants.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use apvm_process::test_support::must_end;
use tempfile::TempDir;

use super::*;

/// What `stat` says about a disk with plenty of room: btrfs, whose number of
/// inodes is not fixed.
const ROOM: &str = "99999999 4096 0 0";

/// Puts a `stat` into a folder that says `answer` and records its arguments.
///
/// # Arguments
///
/// * `folder` - The folder, to be put on `PATH`
/// * `answer` - What it prints
pub(super) fn install_stat(folder: &Path, answer: &str) {
    let script = format!("#!/bin/sh\necho \"$@\" >>\"$0.args\"\necho '{answer}'\n");
    let stat = folder.join("stat");
    std::fs::write(&stat, script).expect("a program");
    std::fs::set_permissions(&stat, PermissionsExt::from_mode(0o755)).expect("its mode");
}

/// Whether this machine's bash is like the image's: macOS has one from 2007,
/// whose `read -t` tells an end and a time limit with the same status.
pub(super) fn bash_is_recent() -> bool {
    let recent = Command::new("bash")
        .args(["-c", "[ ${BASH_VERSINFO[0]} -ge 5 ]"])
        .status()
        .is_ok_and(|status| status.success());
    if !recent {
        eprintln!("skipped: no bash 5 here");
    }
    recent
}

/// Starts process 1 with a `stat`.
///
/// # Arguments
///
/// * `disk` - What `stat` says
/// * `limits` - The limits
fn start(disk: &str, limits: Limits) -> (Child, TempDir) {
    let folder = tempfile::tempdir().expect("a temporary directory");
    install_stat(folder.path(), disk);
    let path = std::env::var("PATH").unwrap_or_default();
    let child = Command::new("bash")
        .args(["-c", KEEPER, "keeper"])
        .args(limits.arguments())
        .arg(folder.path())
        .env("PATH", format!("{}:{path}", folder.path().display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("bash");
    (child, folder)
}

/// A build's limits but for the time, in seconds.
fn limits(seconds: u64) -> Limits {
    Limits {
        time: Duration::from_secs(seconds),
        ..Limits::of(None)
    }
}

/// How process 1 ends while its stdin stays open: its status and output.
fn ends(disk: &str, limits: Limits) -> (Option<i32>, String) {
    let (mut child, _folder) = start(disk, limits);
    let _held = child.stdin.take();
    let output = child.wait_with_output().expect("its end");
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    (output.status.code(), said)
}

#[test]
fn it_ends_when_apvm_lets_go() {
    must_end(|| {
        if !bash_is_recent() {
            return;
        }
        let (mut child, folder) = start(ROOM, limits(3600));
        let mut stdin = child.stdin.take().expect("its stdin");
        // Not at the first line: only at the end
        stdin.write_all(b"\n").expect("a line");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(child.try_wait().expect("its state"), None);
        drop(stdin);
        let output = child.wait_with_output().expect("its end");
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stdout, b"ready\n");
        let asked = std::fs::read_to_string(folder.path().join("stat.args")).expect("a call");
        let wanted = format!("-f -c %a %S %c %d {}", folder.path().display());
        assert_eq!(asked.lines().next(), Some(wanted.as_str()));
    });
}

#[test]
fn it_ends_when_time_is_up() {
    must_end(|| {
        if bash_is_recent() {
            let end = ends(ROOM, limits(1));
            assert_eq!(end, (Some(3), "ready\ndeadline\n".to_string()));
        }
    });
}

#[test]
fn it_ends_when_the_disk_is_nearly_full() {
    must_end(|| {
        if !bash_is_recent() {
            return;
        }
        let (stopped, goes_on) = (Some(4), Some(3));
        for (disk, code, word) in [
            // 1 GiB in blocks of 4 KiB, and one less
            ("262144 4096 0 0", goes_on, "deadline"),
            ("262143 4096 0 0", stopped, "disk 1048572 KiB"),
            ("0 4096 0 0", stopped, "disk 0 KiB"),
            ("99999999 4096 900000 20000", goes_on, "deadline"),
            ("99999999 4096 900000 19999", stopped, "disk 19999 inodes"),
        ] {
            // Long enough for at least one look at the disk before the end
            let end = ends(disk, limits(3));
            assert_eq!(end, (code, format!("ready\n{word}\n")), "{disk}");
        }
    });
}

#[test]
fn it_ends_when_it_cannot_watch_the_disk() {
    must_end(|| {
        if bash_is_recent() {
            let end = ends("", limits(3600));
            assert_eq!(end, (Some(5), "ready\nunwatched\n".to_string()));
        }
    });
}

#[test]
fn it_ends_when_nobody_brings_the_sources() {
    must_end(|| {
        if bash_is_recent() {
            let limits = Limits {
                idle: Duration::from_secs(1),
                ..limits(3600)
            };
            let end = ends(ROOM, limits);
            assert_eq!(end, (Some(5), "ready\nunused\n".to_string()));
        }
    });
}

#[test]
fn it_goes_on_once_the_sources_came() {
    must_end(|| {
        if !bash_is_recent() {
            return;
        }
        let limits = Limits {
            idle: Duration::from_secs(2),
            ..limits(4)
        };
        let (mut child, folder) = start(ROOM, limits);
        let _held = child.stdin.take();
        // What `put` makes; that a step removes it later is no matter
        let home = folder.path().join("home");
        std::fs::create_dir(&home).expect("a folder");
        std::thread::sleep(Duration::from_millis(1500));
        std::fs::remove_dir(&home).expect("it goes");
        let output = child.wait_with_output().expect("its end");
        assert_eq!(output.stdout, b"ready\ndeadline\n");
    });
}

#[test]
fn it_does_not_look_at_a_clock() {
    // One that is set, or a machine that slept, would end a build
    for clock in ["SECONDS", "EPOCH", "date", "uptime"] {
        assert!(!KEEPER.contains(clock), "{clock}");
    }
}

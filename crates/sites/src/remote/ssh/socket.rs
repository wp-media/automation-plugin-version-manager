//! A shared connection's control socket, seen directly (P3.4, audit round
//! 5): is a master behind it, live or stuck, and which sockets apvm may
//! remove.
//!
//! A live master writes its hello as soon as it accepts a connection to
//! its socket (`MUX_MSG_HELLO`; verified on 10.3p1: 25 bytes at once); a
//! stopped or wedged one accepts nothing, so a connection waits in the
//! listen queue and no byte comes; a socket nobody listens on refuses the
//! connection. apvm connects and reads, rather than running `ssh -O check`,
//! which first reads the whole ssh_config (a slow `Match exec` or a DNS
//! lookup for `CanonicalizeHostname` made a live master look stuck,
//! verified by audit round 5 on 10.3p1 and 8.9p1). Connecting and closing
//! does a master no harm (it drops the client).

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a live master may take to send its hello.
const HELLO_WAIT: Duration = Duration::from_secs(3);

/// What is behind a control socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(unix),
    expect(
        dead_code,
        reason = "Windows does not multiplex: nothing is ever behind a socket"
    )
)]
pub(super) enum Probe {
    /// A live master: it sent its hello.
    Live,
    /// No master: no socket, or one nobody listens on (a stale socket),
    /// or one that closed without a word.
    Absent,
    /// A stuck master: the connection was accepted (queued), and nothing
    /// came within [`HELLO_WAIT`].
    Stuck,
}

/// Look behind `socket` (blocking at most [`HELLO_WAIT`], off the async
/// runtime's threads).
///
/// # Arguments
///
/// * `socket` - The expanded control path
pub(super) async fn probe(socket: &Path) -> Probe {
    let socket = socket.to_path_buf();
    tokio::task::spawn_blocking(move || probe_now(&socket, HELLO_WAIT))
        .await
        .unwrap_or(Probe::Absent)
}

/// Connect to `socket` and wait up to `wait` for a byte.
///
/// # Arguments
///
/// * `socket` - The expanded control path
/// * `wait` - How long to wait for the hello
#[cfg(unix)]
fn probe_now(socket: &Path, wait: Duration) -> Probe {
    match std::os::unix::net::UnixStream::connect(socket) {
        Ok(stream) => probe_stream(stream, wait),
        Err(_) => Probe::Absent,
    }
}

/// Wait up to `wait` for a byte on a connected `stream`.
///
/// macOS refuses `SO_RCVTIMEO` (`EINVAL`) on a socket whose peer already
/// closed, even when the hello is buffered: then whatever is buffered is
/// read without blocking ([`buffered_hello`]) instead of calling the
/// master absent.
///
/// # Arguments
///
/// * `stream` - The connection to the master's socket
/// * `wait` - How long to wait for the hello
#[cfg(unix)]
fn probe_stream(mut stream: std::os::unix::net::UnixStream, wait: Duration) -> Probe {
    use std::io::Read;
    let mut byte = [0u8; 1];
    let waited = wait_for_hello(wait, |left| {
        stream.set_read_timeout(Some(left)).ok()?;
        Some(stream.read(&mut byte))
    });
    waited.unwrap_or_else(|| buffered_hello(stream))
}

/// Read a hello within `wait`, reading again when a signal interrupts.
///
/// A read with `SO_RCVTIMEO` set is never restarted after a signal
/// handler, even with `SA_RESTART` (signal(7); verified on Linux): any
/// signal the process handles (tokio's `SIGCHLD` when a child ends) cut
/// the wait short and made a stuck or live master look absent.
///
/// # Arguments
///
/// * `wait` - How long the hello may take in all
/// * `read` - Sets the read timeout to the time left and reads one byte;
///   `None` when the timeout cannot be set
///
/// # Returns
///
/// The probe's result, or `None` when `read` could not set a timeout.
#[cfg(unix)]
fn wait_for_hello(
    wait: Duration,
    mut read: impl FnMut(Duration) -> Option<std::io::Result<usize>>,
) -> Option<Probe> {
    let deadline = std::time::Instant::now() + wait;
    let mut left = wait;
    loop {
        if let Some(probe) = classify(read(left)?) {
            return Some(probe);
        }
        // Interrupted: read again for the time left, if any.
        left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Some(Probe::Stuck);
        }
    }
}

/// What one hello read says about the master; `None` when a signal
/// interrupted it (read again).
///
/// # Arguments
///
/// * `read` - The read's result: bytes read, or its error
#[cfg(unix)]
fn classify(read: std::io::Result<usize>) -> Option<Probe> {
    use std::io::ErrorKind;
    match read {
        Ok(1..) => Some(Probe::Live),
        Ok(0) => Some(Probe::Absent),
        Err(error) => match error.kind() {
            ErrorKind::Interrupted => None,
            ErrorKind::WouldBlock | ErrorKind::TimedOut => Some(Probe::Stuck),
            _ => Some(Probe::Absent),
        },
    }
}

/// What a non-blocking read of `stream` finds: a byte is a hello (the
/// master spoke, then closed), anything else (end of stream, nothing
/// buffered, an error) no master.
///
/// # Arguments
///
/// * `stream` - The connection, whose read timeout could not be set
#[cfg(unix)]
fn buffered_hello(mut stream: std::os::unix::net::UnixStream) -> Probe {
    use std::io::Read;
    let mut byte = [0u8; 1];
    let read = stream
        .set_nonblocking(true)
        .and_then(|()| stream.read(&mut byte));
    match read {
        Ok(1..) => Probe::Live,
        _ => Probe::Absent,
    }
}

/// No master on Windows (it does not multiplex).
///
/// # Arguments
///
/// * `_socket` - The expanded control path
/// * `_wait` - How long to wait
#[cfg(not(unix))]
fn probe_now(_socket: &Path, _wait: Duration) -> Probe {
    Probe::Absent
}

/// Whether `path` names one of this configuration's sockets: directly in
/// `control_dir`, named `<tag>` and 40 lowercase hex digits (`%C`: a SHA-1
/// in hex on every client checked, 7.6p1 to 10.3p1; with another form,
/// multiplexing is off).
///
/// # Arguments
///
/// * `path` - The expanded control path
/// * `control_dir` - The checked control directory
/// * `tag` - The configuration's tag
pub(super) fn ours(path: &Path, control_dir: &Path, tag: &str) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(hash) = name.strip_prefix(tag) else {
        return false;
    };
    let hex = hash.len() == 40
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let trimmed = |p: &Path| p.to_string_lossy().trim_end_matches('/').to_string();
    hex && path.parent().map(trimmed) == Some(trimmed(control_dir))
}

/// Remove `path` when it is a Unix socket (links not followed). Best
/// effort.
///
/// # Arguments
///
/// * `path` - One of this configuration's sockets ([`ours`])
pub(super) fn remove(path: &PathBuf) {
    if is_socket(path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether `path` is a Unix socket (links not followed).
///
/// # Arguments
///
/// * `path` - The path
#[cfg(unix)]
pub(super) fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
}

/// Never: Windows does not multiplex.
///
/// # Arguments
///
/// * `_path` - The path
#[cfg(not(unix))]
pub(super) fn is_socket(_path: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    use super::*;

    /// A tag and a `%C` as ssh expands it.
    const NAME: &str = "abcdefgh24b95b452d45b637cea6bcd02cba7dce6b61a64e";

    #[test]
    fn a_master_that_says_hello_is_live_one_that_does_not_is_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let answering = std::thread::spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            client.write_all(b"\0\0\0\x15").unwrap();
            // Kept open until the probe ends: a peer that closes first is
            // `buffered_hello_of_a_closed_peer_is_still_live`'s case.
            (listener, client)
        });
        assert_eq!(probe_now(&path, Duration::from_secs(5)), Probe::Live);
        // The same socket, nobody accepting: queued, silent.
        let (_listener, _client) = answering.join().unwrap();
        assert_eq!(probe_now(&path, Duration::from_millis(300)), Probe::Stuck);
    }

    #[test]
    fn buffered_hello_of_a_closed_peer_is_still_live() {
        // The peer spoke, then closed before the probe set its timeout
        // (macOS then refuses SO_RCVTIMEO with EINVAL).
        let (probe_end, mut master) = std::os::unix::net::UnixStream::pair().unwrap();
        master.write_all(b"\0\0\0\x15").unwrap();
        drop(master);
        assert_eq!(probe_stream(probe_end, Duration::from_secs(5)), Probe::Live);
        // The fallback itself: a byte is a hello; nothing buffered, or the
        // end of the stream, is no master.
        let (probe_end, mut master) = std::os::unix::net::UnixStream::pair().unwrap();
        master.write_all(b"\0").unwrap();
        drop(master);
        assert_eq!(buffered_hello(probe_end), Probe::Live);
        let (probe_end, master) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(buffered_hello(probe_end), Probe::Absent, "nothing buffered");
        drop(master);
        let (probe_end, master) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(master);
        assert_eq!(buffered_hello(probe_end), Probe::Absent, "closed silently");
    }

    /// An error of `kind`, as a read returns it.
    fn failed(kind: std::io::ErrorKind) -> Option<std::io::Result<usize>> {
        Some(Err(kind.into()))
    }

    #[test]
    fn each_read_result_says_what_is_behind_or_to_read_again() {
        use std::io::ErrorKind;
        assert_eq!(classify(Ok(1)), Some(Probe::Live));
        assert_eq!(classify(Ok(0)), Some(Probe::Absent));
        assert_eq!(classify(Err(ErrorKind::Interrupted.into())), None);
        assert_eq!(
            classify(Err(ErrorKind::WouldBlock.into())),
            Some(Probe::Stuck)
        );
        assert_eq!(
            classify(Err(ErrorKind::TimedOut.into())),
            Some(Probe::Stuck)
        );
        assert_eq!(
            classify(Err(ErrorKind::ConnectionReset.into())),
            Some(Probe::Absent)
        );
    }

    #[test]
    fn a_signal_during_the_wait_reads_again_for_the_time_left() {
        let wait = Duration::from_secs(5);
        let mut timeouts = Vec::new();
        let mut reads = [failed(std::io::ErrorKind::Interrupted), Some(Ok(1))].into_iter();
        let probe = wait_for_hello(wait, |left| {
            timeouts.push(left);
            reads.next().flatten()
        });
        assert_eq!(probe, Some(Probe::Live));
        assert_eq!(timeouts.len(), 2);
        assert_eq!(timeouts[0], wait);
        assert!(timeouts[1] <= wait && !timeouts[1].is_zero());
        // A master that stays silent after the signal is stuck, not absent.
        let mut reads = [
            failed(std::io::ErrorKind::Interrupted),
            failed(std::io::ErrorKind::WouldBlock),
        ]
        .into_iter();
        let probe = wait_for_hello(wait, |_| reads.next().flatten());
        assert_eq!(probe, Some(Probe::Stuck));
    }

    #[test]
    fn signals_until_the_deadline_end_the_wait_as_stuck() {
        // The first signal comes at once; the second at the end of the time
        // left (the read sleeps all of it), so the deadline has passed and
        // no third read happens, however slow the machine. (A machine that
        // stalls the whole wait after the first read ends it there: also
        // stuck. Reading again is shown by the test above.)
        let mut timeouts = Vec::new();
        let probe = wait_for_hello(Duration::from_millis(500), |left| {
            if !timeouts.is_empty() {
                std::thread::sleep(left);
            }
            timeouts.push(left);
            failed(std::io::ErrorKind::Interrupted)
        });
        assert_eq!(probe, Some(Probe::Stuck));
        assert!((1..=2).contains(&timeouts.len()), "{timeouts:?}");
        assert!(timeouts.windows(2).all(|pair| pair[1] <= pair[0]));
    }

    #[test]
    fn a_timeout_that_cannot_be_set_falls_back_at_once_or_after_a_signal() {
        let probe = wait_for_hello(Duration::from_secs(5), |_| None);
        assert_eq!(probe, None);
        let mut reads = [failed(std::io::ErrorKind::Interrupted), None].into_iter();
        let probe = wait_for_hello(Duration::from_secs(5), |_| reads.next().flatten());
        assert_eq!(probe, None);
    }

    #[test]
    fn a_peer_that_closes_without_a_word_is_no_master() {
        let (probe_end, master) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(master);
        assert_eq!(
            probe_stream(probe_end, Duration::from_secs(5)),
            Probe::Absent
        );
    }

    #[test]
    fn no_socket_or_nobody_listening_is_no_master() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        assert_eq!(probe_now(&path, Duration::from_millis(300)), Probe::Absent);
        drop(UnixListener::bind(&path).unwrap());
        // A stale socket file: the connection is refused.
        assert!(is_socket(&path));
        assert_eq!(probe_now(&path, Duration::from_millis(300)), Probe::Absent);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "").unwrap();
        assert_eq!(probe_now(&path, Duration::from_millis(300)), Probe::Absent);
    }

    #[tokio::test]
    async fn probing_runs_off_the_runtime() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(probe(&dir.path().join("none")).await, Probe::Absent);
    }

    #[test]
    fn only_this_configurations_sockets_in_the_control_directory_are_ours() {
        let dir = Path::new("/home/u/.apvm/ssh-mux");
        let socket = dir.join(NAME);
        assert!(ours(&socket, dir, "abcdefgh"));
        assert!(ours(
            &socket,
            Path::new("/home/u/.apvm/ssh-mux/"),
            "abcdefgh"
        ));
        // Another tag, another directory, a name that is not `%C`.
        assert!(!ours(&socket, dir, "zzzzzzzz"));
        assert!(!ours(&Path::new("/tmp").join(NAME), dir, "abcdefgh"));
        assert!(!ours(&dir.join("sub").join(NAME), dir, "abcdefgh"));
        assert!(!ours(&dir.join("abcdefghx"), dir, "abcdefgh"));
        let upper = format!("abcdefgh{}", "A".repeat(40));
        assert!(!ours(&dir.join(upper), dir, "abcdefgh"));
        assert!(!ours(&dir.join(format!("{NAME}0")), dir, "abcdefgh"));
        // Not expanded.
        assert!(!ours(&dir.join("abcdefgh%C"), dir, "abcdefgh"));
    }

    #[test]
    fn only_a_socket_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let _listener = UnixListener::bind(&socket).unwrap();
        assert!(is_socket(&socket));
        let file = dir.path().join("f");
        std::fs::write(&file, "").unwrap();
        remove(&file);
        assert!(file.exists());
        let link = dir.path().join("l");
        std::os::unix::fs::symlink(&socket, &link).unwrap();
        assert!(!is_socket(&link));
        remove(&link);
        assert!(link.exists());
        remove(&socket);
        assert!(!socket.exists());
        assert!(!is_socket(&dir.path().join("missing")));
    }
}

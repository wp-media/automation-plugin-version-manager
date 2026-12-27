//! Runs of a program to completion whose output cannot fill memory or disk:
//! the last of what it prints ([`output_tail`]), a file as its input
//! ([`feed`]), its stdout into a file up to a size ([`save`]).
//!
//! All follow [`output`](crate::output): a dropped future kills the tree, a
//! [`ProcessScope`](crate::ProcessScope) records it, and a process it left
//! behind that holds a pipe open keeps the call waiting.
//!
//! Files are read and written in the call's own task, piece by piece, not by
//! `tokio::fs`: its blocking tasks outlive a dropped future, and would go on
//! using a file whose directory is being removed.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::{ExitStatus, Output, Stdio};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};

use crate::spawn;

/// How much is read or written at once: what a pipe holds on Linux.
const PIECE: usize = 64 * 1024;

/// How much [`feed`] and [`save`] keep of the messages a program prints.
const MESSAGES: usize = 64 * 1024;

/// How a program ended and the last of what it printed ([`output_tail`]).
#[derive(Debug)]
pub struct Tail {
    /// Its exit status, and the end of its stdout and stderr.
    pub output: Output,
    /// Whether the start of its stdout is missing.
    pub stdout_cut: bool,
    /// Whether the start of its stderr is missing. A secret may be cut in
    /// two there, so that looking for the whole one no longer finds it.
    pub stderr_cut: bool,
}

/// How a program ended whose stdout went into a file ([`save`]).
#[derive(Debug)]
pub struct Saved {
    /// Its exit status: when it failed, the file may hold only a part.
    pub status: ExitStatus,
    /// How many bytes were written to the file.
    pub size: u64,
    /// The last 64 KiB of its stderr.
    pub stderr: Vec<u8>,
}

/// [`output`](crate::output) for a program that may print any amount: all of
/// it is read, so the program never blocks, and the last `most` bytes of
/// each stream are kept.
///
/// # Arguments
///
/// * `command` - A command from [`command`](crate::command)
/// * `most` - The most bytes to keep of stdout, and of stderr
///
/// # Returns
///
/// The exit status and what was kept.
///
/// # Errors
///
/// As [`output`](crate::output).
pub async fn output_tail(command: &mut Command, most: usize) -> io::Result<Tail> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Pipes before the guard: dropped after it (see `spawn`).
    let (mut pipes, mut running) = spawn(command)?;
    let (mut out, mut err) = (Last::new(most), Last::new(most));
    let (status, (), ()) = tokio::try_join!(
        running.wait(),
        drain(pipes.stdout.as_mut(), |piece| out.push(piece)),
        drain(pipes.stderr.as_mut(), |piece| err.push(piece)),
    )?;
    Ok(Tail {
        stdout_cut: out.cut,
        stderr_cut: err.cut,
        output: Output {
            status,
            stdout: out.kept.into(),
            stderr: err.kept.into(),
        },
    })
}

/// Run `command` to completion with `input` as its stdin, closed after it.
///
/// A program that ends, or closes its stdin, before it read everything is no
/// error: its exit status tells what that meant. When `input` cannot be read
/// to its end, the tree is killed **before** stdin closes, so the program
/// never takes a part for the whole.
///
/// # Arguments
///
/// * `command` - A command from [`command`](crate::command)
/// * `input` - A regular file, sent from its current position (rewind one
///   just written)
///
/// # Returns
///
/// The exit status, and the last 64 KiB of stdout and of stderr.
///
/// # Errors
///
/// As [`output`](crate::output), and when `input` cannot be read.
pub async fn feed(command: &mut Command, mut input: File) -> io::Result<Output> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Pipes before the guard: dropped after it (see `spawn`).
    let (mut pipes, mut running) = spawn(command)?;
    let (mut out, mut err) = (Last::new(MESSAGES), Last::new(MESSAGES));
    let (status, (), (), ()) = tokio::try_join!(
        running.wait(),
        // Lent, not taken: it must outlive the guard if this fails.
        pour(&mut input, &mut pipes.stdin),
        drain(pipes.stdout.as_mut(), |piece| out.push(piece)),
        drain(pipes.stderr.as_mut(), |piece| err.push(piece)),
    )?;
    Ok(Output {
        status,
        stdout: out.kept.into(),
        stderr: err.kept.into(),
    })
}

/// Run `command` to completion, with its stdin closed and its stdout written
/// to `to`. A program that prints more than `most` bytes is killed with
/// everything it started.
///
/// # Arguments
///
/// * `command` - A command from [`command`](crate::command)
/// * `to` - A regular file, written from its current position
/// * `most` - The most bytes to write
///
/// # Returns
///
/// The exit status (to be checked before the file is used), the size and the
/// end of stderr.
///
/// # Errors
///
/// [`io::ErrorKind::FileTooLarge`] for more than `most` bytes; as
/// [`output`](crate::output), and when `to` cannot be written. The file then
/// holds a part, never more than `most` bytes. A file system with a lower
/// limit gives the same kind, but as an error of the system: only then
/// [`io::Error::raw_os_error`] is `Some`.
pub async fn save(command: &mut Command, mut to: File, most: u64) -> io::Result<Saved> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Pipes before the guard: dropped after it (see `spawn`), which is what
    // kills the tree when writing fails.
    let (mut pipes, mut running) = spawn(command)?;
    let (mut size, mut err) = (0, Last::new(MESSAGES));
    let (status, (), ()) = tokio::try_join!(
        running.wait(),
        drain(pipes.stdout.as_mut(), |piece| {
            size = grown(size, piece.len(), most)?;
            to.write_all(piece)
        }),
        drain(pipes.stderr.as_mut(), |piece| err.push(piece)),
    )?;
    Ok(Saved {
        status,
        size,
        stderr: err.kept.into(),
    })
}

/// The size of a file of `size` bytes with `more` added.
///
/// # Errors
///
/// [`io::ErrorKind::FileTooLarge`] when that is over `most`.
fn grown(size: u64, more: usize, most: u64) -> io::Result<u64> {
    u64::try_from(more)
        .ok()
        .and_then(|more| size.checked_add(more))
        .filter(|size| *size <= most)
        .ok_or_else(|| {
            let message = format!("the program printed more than {most} bytes");
            io::Error::new(io::ErrorKind::FileTooLarge, message)
        })
}

/// Read a captured stream to its end, handing on each piece (nothing when it
/// was not captured).
///
/// # Arguments
///
/// * `stream` - The child's stdout or stderr
/// * `take` - Gets the pieces, in order
///
/// # Errors
///
/// When reading the pipe fails, or `take` does.
async fn drain(
    stream: Option<impl AsyncRead + Unpin>,
    mut take: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let Some(mut stream) = stream else {
        return Ok(());
    };
    let mut piece = vec![0; PIECE];
    loop {
        let read = stream.read(&mut piece).await?;
        if read == 0 {
            return Ok(());
        }
        take(&piece[..read])?;
    }
}

/// Write the rest of `input` to a child's stdin, then close it.
///
/// Cancelled or failed, it leaves the pipe open in `stdin`: the guard kills
/// the child first, which so never sees the end of a part (see [`feed`]).
///
/// # Arguments
///
/// * `input` - The file
/// * `stdin` - The child's stdin; `None` afterwards
///
/// # Errors
///
/// When reading `input` fails, or writing for another reason than a child
/// that stopped reading.
async fn pour(input: &mut File, stdin: &mut Option<ChildStdin>) -> io::Result<()> {
    if let Some(pipe) = stdin.as_mut() {
        let mut piece = Vec::with_capacity(PIECE);
        loop {
            piece.clear();
            input.take(PIECE as u64).read_to_end(&mut piece)?;
            if !write_piece(pipe, &piece).await? || piece.is_empty() {
                break;
            }
        }
    }
    *stdin = None;
    Ok(())
}

/// Write `piece` to a child's stdin.
///
/// Flushed because tokio's pipes on Windows report a write as done before it
/// is, and its error only later.
///
/// # Returns
///
/// Whether the child still reads.
///
/// # Errors
///
/// When writing fails for another reason than that.
async fn write_piece(pipe: &mut ChildStdin, piece: &[u8]) -> io::Result<bool> {
    let written = match pipe.write_all(piece).await {
        Ok(()) => pipe.flush().await,
        failed => failed,
    };
    match written {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(error),
    }
}

/// The last bytes of a stream.
#[derive(Debug)]
struct Last {
    /// The most bytes kept.
    most: usize,
    /// The bytes.
    kept: VecDeque<u8>,
    /// Whether earlier bytes were dropped.
    cut: bool,
}

impl Last {
    /// Nothing yet, and at most `most` bytes ever.
    fn new(most: usize) -> Self {
        Self {
            most,
            kept: VecDeque::new(),
            cut: false,
        }
    }

    /// Add `piece`, dropping the oldest bytes over the limit. Never fails: a
    /// `Result` only because that is what [`drain`] calls.
    fn push(&mut self, piece: &[u8]) -> io::Result<()> {
        let fits = &piece[piece.len().saturating_sub(self.most)..];
        let excess = (self.kept.len() + fits.len()).saturating_sub(self.most);
        self.cut |= excess > 0 || fits.len() < piece.len();
        self.kept.drain(..excess);
        self.kept.extend(fits);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is kept of `pieces` with the limit `most`, and whether it is cut.
    fn last(most: usize, pieces: &[&str]) -> (String, bool) {
        let mut last = Last::new(most);
        for piece in pieces {
            last.push(piece.as_bytes()).unwrap();
        }
        (String::from_utf8(last.kept.into()).unwrap(), last.cut)
    }

    #[test]
    fn the_last_bytes_are_kept_and_a_cut_is_told() {
        for (most, pieces, kept, cut) in [
            (4, &[][..], "", false),
            (4, &["ab", "c"], "abc", false),
            (4, &["ab", "cd"], "abcd", false),
            (4, &["abcd"], "abcd", false),
            (4, &["abcd", ""], "abcd", false),
            (4, &["ab", "cde"], "bcde", true),
            (4, &["abcde"], "bcde", true),
            (4, &["ab", "cdefgh"], "efgh", true),
            (4, &["abcde", "f", "g"], "defg", true),
            (0, &[""], "", false),
            (0, &["a"], "", true),
        ] {
            let expected = (kept.to_string(), cut);
            assert_eq!(last(most, pieces), expected, "{most} of {pieces:?}");
        }
    }

    #[test]
    fn a_file_grows_up_to_the_limit() {
        assert_eq!(grown(3, 2, 5).unwrap(), 5);
        assert_eq!(grown(0, 0, 0).unwrap(), 0);
        for (size, more, most) in [(3, 3, 5), (0, 1, 0), (u64::MAX, 1, u64::MAX)] {
            let error = grown(size, more, most).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
            assert_eq!(error.raw_os_error(), None, "not the file system's limit");
        }
    }

    /// With real programs.
    #[cfg(unix)]
    mod unix {
        use std::future::Future;
        use std::io::Seek;
        use std::path::{Path, PathBuf};

        use super::super::*;
        use crate::test_support::{self, lines_written, must_end, runtime};
        use crate::{ProcessScope, command};

        /// `sh -c <code>`.
        fn sh(code: &str) -> Command {
            let mut command = command("sh");
            command.args(["-c", code]);
            command
        }

        /// A new file `name` in `dir` that holds `bytes`, at its start.
        fn file(dir: &Path, name: &str, bytes: &[u8]) -> File {
            let mut options = File::options();
            options.read(true).write(true).create_new(true);
            let mut file = options.open(dir.join(name)).unwrap();
            file.write_all(bytes).unwrap();
            file.rewind().unwrap();
            file
        }

        /// Run `test` with a temporary directory; one that hangs fails.
        fn in_dir<F: Future<Output = ()>>(test: impl FnOnce(PathBuf) -> F + Send + 'static) {
            must_end(|| {
                let dir = tempfile::tempdir().unwrap();
                runtime().block_on(test(dir.path().to_path_buf()));
            });
        }

        /// Drop `work`, which runs [`endless`] in `dir`, once its processes
        /// run: all must disappear.
        async fn dropped_kills_the_tree<T: std::fmt::Debug>(
            dir: &Path,
            work: impl Future<Output = io::Result<T>>,
        ) {
            if !test_support::tree_visible() {
                return;
            }
            let pids = dir.join("pids");
            tokio::select! {
                ended = work => panic!("it ended: {ended:?}"),
                () = async {
                    lines_written(&pids, 2).await;
                    lines_written(&dir.join("beats"), 2).await;
                } => {}
            }
            let pids = test_support::recorded_pids(&pids);
            assert_eq!(pids.len(), 2, "the shell and its heartbeat");
            test_support::assert_all_gone(pids, "a process").await;
        }

        /// A program that runs for a minute, with another one.
        fn endless(dir: &Path) -> Command {
            let (beats, pids) = (dir.join("beats"), dir.join("pids"));
            sh(&test_support::heartbeat(&beats, &pids))
        }

        #[test]
        fn a_tail_holds_all_up_to_the_limit_and_the_last_of_more() {
            in_dir(|_| async {
                let prints = "printf 12345; printf 123456 >&2; exit 3";
                let tail = output_tail(&mut sh(prints), 5).await.unwrap();
                assert_eq!(tail.output.status.code(), Some(3));
                assert_eq!(
                    (&tail.output.stdout[..], tail.stdout_cut),
                    (&b"12345"[..], false)
                );
                assert_eq!(
                    (&tail.output.stderr[..], tail.stderr_cut),
                    (&b"23456"[..], true)
                );
            });
        }

        #[test]
        fn a_tail_reads_both_streams_at_once() {
            in_dir(|_| async {
                let much = "head -c 1048576 /dev/zero; head -c 1048576 /dev/zero >&2; \
                            head -c 1048576 /dev/zero; printf end; printf END >&2";
                let tail = output_tail(&mut sh(much), 100_000).await.unwrap();
                assert!(tail.output.status.success());
                assert!(tail.stdout_cut && tail.stderr_cut);
                for (kept, end) in [(tail.output.stdout, "end"), (tail.output.stderr, "END")] {
                    assert_eq!(kept.len(), 100_000);
                    assert!(kept.ends_with(end.as_bytes()));
                }
            });
        }

        /// Not even an open pipe the caller asked for is left as stdin: `cat`
        /// would wait for its end.
        #[test]
        fn a_tail_and_a_save_close_stdin() {
            in_dir(|dir| async move {
                let reads = || {
                    let mut reads = sh("cat; echo done");
                    reads.stdin(Stdio::piped());
                    reads
                };
                let tail = output_tail(&mut reads(), 10).await.unwrap();
                assert_eq!(tail.output.stdout, b"done\n");
                let to = file(&dir, "out", b"");
                assert_eq!(save(&mut reads(), to, 10).await.unwrap().size, 5);
            });
        }

        #[test]
        fn a_dropped_tail_kills_the_tree() {
            in_dir(|dir| async move {
                dropped_kills_the_tree(&dir, output_tail(&mut endless(&dir), 10)).await;
            });
        }

        #[test]
        fn a_file_is_fed_whole_from_its_position_while_output_is_read() {
            in_dir(|dir| async move {
                let bytes: Vec<u8> = (0..1_000_003_u32).map(|i| (i % 251) as u8).collect();
                let input = || {
                    let mut input = File::open(dir.join("in")).unwrap();
                    input.seek(io::SeekFrom::Start(3)).unwrap();
                    input
                };
                drop(file(&dir, "in", &bytes));
                let mut keeps = sh(r#"cat > "$0""#);
                let fed = feed(keeps.arg(dir.join("got")), input()).await.unwrap();
                assert!(fed.status.success());
                assert!(std::fs::read(dir.join("got")).unwrap() == bytes[3..]);
                // Printed while it is read: more than the pipes hold.
                for echo in ["cat", "cat >&2"] {
                    let fed = feed(&mut sh(echo), input()).await.unwrap();
                    let printed = [fed.stdout, fed.stderr].concat();
                    assert!(printed == bytes[bytes.len() - MESSAGES..], "{echo}");
                }
            });
        }

        #[test]
        fn an_empty_file_is_an_empty_stdin() {
            in_dir(|dir| async move {
                let input = file(&dir, "in", b"");
                let fed = feed(&mut sh("cat; echo done"), input).await.unwrap();
                assert_eq!(fed.stdout, b"done\n");
            });
        }

        #[test]
        fn a_program_that_does_not_read_its_input_only_has_its_status() {
            in_dir(|dir| async move {
                let much = vec![b'x'; 1 << 20];
                for (name, code, status) in [
                    ("a", "exit 7", 7),
                    ("b", "exec <&-; sleep 0.2; exit 8", 8),
                    ("c", "head -c 10 >&2", 0),
                    ("d", "sleep 0.2", 0),
                ] {
                    let fed = feed(&mut sh(code), file(&dir, name, &much)).await;
                    assert_eq!(fed.unwrap().status.code(), Some(status), "{code}");
                }
            });
        }

        #[test]
        fn an_input_that_cannot_be_read_fails_the_call() {
            in_dir(|dir| async move {
                // A directory opens, and cannot be read.
                let input = File::open(&dir).unwrap();
                let fed = feed(&mut sh("cat; exec sleep 90"), input).await;
                assert_eq!(fed.unwrap_err().kind(), io::ErrorKind::IsADirectory);
            });
        }

        /// The program would take the part it got for the whole.
        #[test]
        fn stdin_closes_after_a_whole_input_only() {
            in_dir(|dir| async move {
                for (mut input, whole) in [
                    (File::open(&dir).unwrap(), false),
                    (file(&dir, "in", b"x"), true),
                ] {
                    let (mut pipes, _running) = spawn(sh("cat").stdin(Stdio::piped())).unwrap();
                    let poured = pour(&mut input, &mut pipes.stdin).await;
                    assert_eq!(poured.is_ok(), whole);
                    assert_eq!(pipes.stdin.is_none(), whole);
                }
            });
        }

        #[test]
        fn a_dropped_feed_kills_the_tree() {
            in_dir(|dir| async move {
                // Not read: the call is in the middle of writing it.
                let input = file(&dir, "in", &vec![b'x'; 1 << 20]);
                dropped_kills_the_tree(&dir, feed(&mut endless(&dir), input)).await;
            });
        }

        #[test]
        fn stdout_is_saved_up_to_exactly_the_limit() {
            in_dir(|dir| async move {
                let prints = "head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2; exit 4";
                let to = file(&dir, "out", b"");
                let saved = save(&mut sh(prints), to, 200_000).await.unwrap();
                assert_eq!((saved.status.code(), saved.size), (Some(4), 200_000));
                assert_eq!(saved.stderr.len(), MESSAGES);
                assert!(std::fs::read(dir.join("out")).unwrap() == vec![0; 200_000]);
            });
        }

        #[test]
        fn one_byte_over_the_limit_is_refused_although_the_program_ended() {
            in_dir(|dir| async move {
                let to = file(&dir, "out", b"");
                let refused = save(&mut sh("head -c 200001 /dev/zero"), to, 200_000).await;
                assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::FileTooLarge);
                let size = std::fs::metadata(dir.join("out")).unwrap().len();
                assert!(size <= 200_000, "{size}");
            });
        }

        #[test]
        fn a_program_that_prints_too_much_is_killed_with_its_tree() {
            in_dir(|dir| async move {
                if !test_support::tree_visible() {
                    return;
                }
                let pids = dir.join("pids");
                // It ends by the kill only: it ignores the closed pipe.
                let floods = "trap '' PIPE; echo $$ >> \"$0\"; sleep 60 & echo $! >> \"$0\"; \
                              head -c 1000 /dev/zero; wait";
                let scope = ProcessScope::new();
                let mut floods = sh(floods);
                let work = save(floods.arg(&pids), file(&dir, "out", b""), 999);
                let refused = scope.run(work).await;
                assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::FileTooLarge);
                assert_eq!(scope.running_count(), 0);
                let pids = test_support::recorded_pids(&pids);
                assert_eq!(pids.len(), 2, "the shell and its sleep");
                test_support::assert_all_gone(pids, "a process").await;
            });
        }

        #[test]
        fn a_file_that_cannot_be_written_stops_the_program() {
            in_dir(|dir| async move {
                drop(file(&dir, "out", b""));
                let read_only = File::open(dir.join("out")).unwrap();
                // `must_end` does not wait that long: it was killed.
                let mut prints = sh("echo x; exec sleep 90");
                let failed = save(&mut prints, read_only, 10).await.unwrap_err();
                assert_ne!(failed.kind(), io::ErrorKind::FileTooLarge);
            });
        }

        #[test]
        fn a_dropped_save_kills_the_tree() {
            in_dir(|dir| async move {
                let to = file(&dir, "out", b"");
                dropped_kills_the_tree(&dir, save(&mut endless(&dir), to, 10)).await;
            });
        }

        #[test]
        fn a_program_that_cannot_start_is_an_error() {
            in_dir(|dir| async move {
                let missing = || command("apvm-no-such-program-xyz");
                let to = file(&dir, "a", b"");
                let errors = [
                    output_tail(&mut missing(), 1).await.unwrap_err(),
                    feed(&mut missing(), to.try_clone().unwrap())
                        .await
                        .unwrap_err(),
                    save(&mut missing(), to, 1).await.unwrap_err(),
                ];
                assert!(errors.iter().all(|e| e.kind() == io::ErrorKind::NotFound));
            });
        }
    }
}

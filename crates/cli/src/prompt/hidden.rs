//! The hidden question on Unix: the terminal on stdin neither shows what is
//! typed nor acts on the keys that would stop or end apvm there, as whoever
//! gets the terminal then may find it in the wrong mode:
//!
//! - After Ctrl-Z and `fg`, bash resumes a job with the echo on, and the rest
//!   of the secret would be shown. Here Ctrl-Z is a character like any other,
//!   and so is Ctrl-\, which could also leave a core file with the secret.
//! - After Ctrl-C, dash leaves the terminal as it is. Here Ctrl-C ends the
//!   line; the mode is put back first, then apvm interrupts itself.
//!
//! A signal sent from elsewhere is not caught: SIGTERM, SIGHUP or SIGKILL can
//! leave the echo off, and SIGSTOP then `fg` can turn it on.

use std::io::{self, BufRead, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::thread;
use std::time::Duration;

use rustix::io::retry_on_intr;
use rustix::process::{Signal, getpgrp, getpid, kill_current_process_group, kill_process};
use rustix::termios::{
    LocalModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios, tcflush, tcgetattr,
    tcgetpgrp, tcsetattr,
};

use super::{WORDING, with_context};

/// What Ctrl-C types.
const INTERRUPT: u8 = 0x03;

/// What was typed at a hidden question.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    /// A line, without its end; unfinished at end of input (Ctrl-D).
    Line(Vec<u8>),
    /// Ctrl-C, whatever was typed before it.
    Interrupted,
}

/// Write `prompt` to stderr and read a line from the terminal on stdin
/// without showing it. What was typed before is dropped. Afterwards the
/// terminal is as it was, also after Ctrl-C, which then interrupts apvm.
///
/// # Arguments
///
/// * `prompt` - The question, with the space after it
///
/// # Returns
///
/// The line typed, without its line end.
///
/// # Errors
///
/// Those of [`super::hidden_line`]; `Interrupted` after a Ctrl-C when the
/// signal is ignored, and so does not end apvm.
pub fn read_hidden(prompt: &str) -> io::Result<String> {
    let stdin = io::stdin();
    let mode = HiddenMode::start(stdin.as_fd()).map_err(|e| with_context(WORDING.read, e))?;
    let typed = ask(prompt, &mut stdin.lock(), &mut io::stderr());
    // Before anything is written, and before a signal ends apvm.
    drop(mode);
    if matches!(typed, Ok(Typed::Interrupted)) {
        interrupt(stdin.as_fd());
    }
    // The Enter was not shown. Best effort: the answer is what counts.
    let _ = io::stderr().write_all(b"\n");
    text(typed?).map_err(|e| with_context(WORDING.read, e))
}

/// Write `prompt` to `output`, then read what is typed on `input`.
///
/// # Errors
///
/// Writing or reading failed, worded by [`WORDING`].
fn ask(prompt: &str, input: &mut impl BufRead, output: &mut impl Write) -> io::Result<Typed> {
    output
        .write_all(prompt.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|e| with_context(WORDING.write, e))?;
    read_typed(input).map_err(|e| with_context(WORDING.read, e))
}

/// Read up to the end of the line, the end of the input or a Ctrl-C.
///
/// # Errors
///
/// `input`'s.
fn read_typed(input: &mut impl BufRead) -> io::Result<Typed> {
    let mut line = Vec::new();
    loop {
        let typed = match input.fill_buf() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            typed => typed?,
        };
        let end = typed.iter().position(|b| matches!(*b, b'\n' | INTERRUPT));
        let ended_by = end.map(|at| typed[at]);
        let is_over = typed.is_empty() || end.is_some();
        line.extend_from_slice(&typed[..end.unwrap_or(typed.len())]);
        let used = end.map_or(typed.len(), |at| at + 1);
        input.consume(used);
        if ended_by == Some(INTERRUPT) {
            return Ok(Typed::Interrupted);
        }
        if is_over {
            return Ok(Typed::Line(line));
        }
    }
}

/// The text of `typed`.
///
/// # Errors
///
/// `InvalidData` for what is not UTF-8, without quoting it; `Interrupted`.
fn text(typed: Typed) -> io::Result<String> {
    match typed {
        Typed::Line(line) => String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData.into()),
        Typed::Interrupted => Err(io::ErrorKind::Interrupted.into()),
    }
}

/// How long to wait for the end by a signal: a system may deliver it to another
/// thread of apvm, while this one would go on and report an error.
const DELIVERY: Duration = Duration::from_millis(100);

/// End apvm as a Ctrl-C on `terminal` does when the terminal handles it: the
/// signal goes to all of its foreground job, so that a script does not go on
/// with its next command. When `terminal` is not the one that controls apvm,
/// only to apvm: its process group may hold whoever started it. Returns when
/// the signal is ignored, after [`DELIVERY`].
fn interrupt(terminal: BorrowedFd<'_>) {
    let is_job = tcgetpgrp(terminal).is_ok_and(|foreground| foreground == getpgrp());
    // Best effort: the caller then fails with an error of its own.
    let _ = if is_job {
        kill_current_process_group(Signal::INT)
    } else {
        kill_process(getpid(), Signal::INT)
    };
    thread::sleep(DELIVERY);
}

/// What [`HiddenMode`] asks of a terminal: a trait only for the tests, which
/// interrupt it.
trait Terminal {
    /// Drop what was typed but not read yet.
    fn drop_typed(&self) -> rustix::io::Result<()>;

    /// The terminal's mode.
    fn mode(&self) -> rustix::io::Result<Termios>;

    /// Change the terminal's mode to `mode`, as `when` says.
    fn set_mode(&self, when: OptionalActions, mode: &Termios) -> rustix::io::Result<()>;
}

impl Terminal for BorrowedFd<'_> {
    fn drop_typed(&self) -> rustix::io::Result<()> {
        tcflush(self, QueueSelector::IFlush)
    }

    fn mode(&self) -> rustix::io::Result<Termios> {
        tcgetattr(self)
    }

    fn set_mode(&self, when: OptionalActions, mode: &Termios) -> rustix::io::Result<()> {
        tcsetattr(self, when, mode)
    }
}

/// The terminal in the mode for a hidden line (see the module docs), put
/// back as it was on drop, whatever ends the question.
///
/// A background job that drops input or sets the mode is stopped until it is
/// resumed. Linux then repeats the call, macOS fails it with `EINTR`
/// (`ttioctl_locked` of XNU's `bsd/kern/tty.c`), so each call is repeated
/// here. Never without end: a job still in the background is stopped again,
/// and one that no shell can resume gets `EIO`.
struct HiddenMode<T: Terminal> {
    /// The terminal typed on.
    terminal: T,
    /// Its mode before.
    before: Termios,
}

impl<T: Terminal> HiddenMode<T> {
    /// Drop what was typed on `terminal` already, then hide what is typed.
    ///
    /// # Errors
    ///
    /// The terminal's mode cannot be read or changed.
    fn start(terminal: T) -> io::Result<Self> {
        // First, as a background job is stopped here until it is resumed: the
        // mode read before would be the one of the shell's own line editor.
        retry_on_intr(|| terminal.drop_typed())?;
        let before = retry_on_intr(|| terminal.mode())?;
        let mut hidden = before.clone();
        hidden.local_modes -= LocalModes::ECHO | LocalModes::ISIG;
        hidden.special_codes[SpecialCodeIndex::VEOL] = INTERRUPT;
        // `Flush` drops what was typed since, which was shown.
        retry_on_intr(|| terminal.set_mode(OptionalActions::Flush, &hidden))?;
        Ok(Self { terminal, before })
    }
}

impl<T: Terminal> Drop for HiddenMode<T> {
    /// Put the mode back. Input not read (the rest of a pasted text) is
    /// dropped first: it may be the secret, and would be shown.
    fn drop(&mut self) {
        // Best effort. `Now` rather than `Flush`, which waits for the output:
        // it may be stopped by a Ctrl-S.
        let _ = retry_on_intr(|| self.terminal.drop_typed());
        let _ = retry_on_intr(|| self.terminal.set_mode(OptionalActions::Now, &self.before));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs::File;

    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

    use super::*;

    /// Input that comes in these pieces, each `Err` failing one read.
    struct Pieces(Vec<io::Result<&'static [u8]>>);

    impl io::Read for Pieces {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let piece = self.0.remove(0)?;
            buffer[..piece.len()].copy_from_slice(piece);
            Ok(piece.len())
        }
    }

    /// What [`read_typed`] makes of `pieces`.
    fn typed(pieces: Vec<io::Result<&'static [u8]>>) -> io::Result<Typed> {
        read_typed(&mut io::BufReader::new(Pieces(pieces)))
    }

    /// A line of these bytes.
    fn line(bytes: &[u8]) -> Typed {
        Typed::Line(bytes.to_vec())
    }

    #[test]
    fn a_line_ends_at_enter_or_at_the_end_of_the_input() {
        for (pieces, expected) in [
            (vec![&b"ab\n"[..]], &b"ab"[..]),
            (vec![b"\n"], b""),
            (vec![b"ab\ncd\n"], b"ab"),
            (vec![b"ab", b"cd\n"], b"abcd"),
            // Ctrl-D: alone, and twice after typing.
            (vec![], b""),
            (vec![b"ab"], b"ab"),
            // Ctrl-Z and Ctrl-\ are characters.
            (vec![b"a\x1a\x1cb\n"], b"a\x1a\x1cb"),
        ] {
            let pieces = pieces.into_iter().map(Ok).collect();
            assert_eq!(typed(pieces).expect("read"), line(expected));
        }
    }

    #[test]
    fn ctrl_c_interrupts_wherever_it_is_typed() {
        for pieces in [
            vec![&b"\x03"[..]],
            vec![b"ab\x03"],
            vec![b"ab", b"\x03"],
            // As text, after a Ctrl-V.
            vec![b"a\x03b\n"],
        ] {
            let pieces = pieces.into_iter().map(Ok).collect();
            assert_eq!(typed(pieces).expect("read"), Typed::Interrupted);
        }
        // On the line after, it is not for this question.
        let pieces = vec![Ok(&b"ab\n\x03"[..])];
        assert_eq!(typed(pieces).expect("read"), line(b"ab"));
    }

    #[test]
    fn a_read_is_repeated_after_a_signal_and_fails_otherwise() {
        let signal = || Err(io::ErrorKind::Interrupted.into());
        let pieces = vec![signal(), Ok(&b"ab"[..]), signal(), Ok(b"\n")];
        assert_eq!(typed(pieces).expect("read"), line(b"ab"));
        let error = typed(vec![Ok(b"ab"), Err(io::Error::other("gone"))]);
        assert_eq!(error.expect_err("fails").to_string(), "gone");
    }

    #[test]
    fn what_is_not_text_is_an_error_that_does_not_quote_it() {
        assert_eq!(text(line("\u{20ac}".as_bytes())).expect("text"), "\u{20ac}");
        let error = text(line(b"fakekey1\xff")).expect_err("not text");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!format!("{error} {error:?}").contains("fakekey1"));
        let error = text(Typed::Interrupted).expect_err("no line");
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn the_question_is_written_before_the_answer_is_read() {
        let mut output = Vec::new();
        let answer = ask("Key: ", &mut &b"ab\n"[..], &mut output);
        assert_eq!(answer.expect("read"), line(b"ab"));
        assert_eq!(output, b"Key: ");
    }

    #[test]
    fn a_failed_question_says_what_failed() {
        let mut full = &mut [0_u8; 1][..];
        let error = ask("Key: ", &mut &b"ab\n"[..], &mut full).expect_err("not written");
        let told = error.to_string();
        assert!(told.starts_with("Failed to flush stderr: "), "{told}");

        let gone = Pieces(vec![Err(io::Error::other("gone"))]);
        let mut input = io::BufReader::new(gone);
        let error = ask("Key: ", &mut input, &mut Vec::new()).expect_err("not read");
        assert_eq!(error.to_string(), "Failed to read user input: gone");
    }

    /// A terminal that fails calls before it does them, and notes each call.
    struct Failing<'a> {
        /// The terminal that does the calls.
        terminal: BorrowedFd<'a>,
        /// The error of each call to come, by turns with doing it.
        error: Errno,
        /// The calls so far, a failed one with a `!`.
        calls: &'a RefCell<Vec<String>>,
    }

    impl Failing<'_> {
        /// Fail `call` when it was not the last one to fail, else let it be
        /// done.
        fn attempt(&self, call: &str) -> rustix::io::Result<()> {
            let mut calls = self.calls.borrow_mut();
            let failed = format!("{call}!");
            if calls.last() == Some(&failed) {
                calls.push(call.to_string());
                return Ok(());
            }
            calls.push(failed);
            Err(self.error)
        }
    }

    impl Terminal for Failing<'_> {
        fn drop_typed(&self) -> rustix::io::Result<()> {
            self.attempt("drop")?;
            self.terminal.drop_typed()
        }

        fn mode(&self) -> rustix::io::Result<Termios> {
            self.attempt("mode")?;
            self.terminal.mode()
        }

        fn set_mode(&self, when: OptionalActions, mode: &Termios) -> rustix::io::Result<()> {
            let shown = mode.local_modes.contains(LocalModes::ECHO);
            self.attempt(if shown { "show" } else { "hide" })?;
            self.terminal.set_mode(when, mode)
        }
    }

    /// A pseudo-terminal: its master, to keep open, and its slave.
    fn pseudo_terminal() -> (impl AsFd, File) {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a terminal");
        grantpt(&master).expect("access to the slave");
        unlockpt(&master).expect("an unlocked slave");
        let name = ptsname(&master, Vec::new()).expect("the slave's name");
        let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
        let slave = rustix::fs::open(name, flags, Mode::empty()).expect("the slave");
        (master, slave.into())
    }

    #[test]
    fn each_call_to_the_terminal_is_repeated_after_a_signal() {
        let (_master, slave) = pseudo_terminal();
        let calls = RefCell::new(Vec::new());
        let modes = || tcgetattr(&slave).expect("the mode").local_modes;
        let before = modes();
        assert!(before.contains(LocalModes::ECHO | LocalModes::ISIG));

        let mode = HiddenMode::start(Failing {
            terminal: slave.as_fd(),
            error: Errno::INTR,
            calls: &calls,
        });
        assert!(!modes().intersects(LocalModes::ECHO | LocalModes::ISIG));
        // The mode is read only once the input is dropped: see `start`.
        assert_eq!(
            calls.take(),
            ["drop!", "drop", "mode!", "mode", "hide!", "hide"]
        );
        drop(mode.expect("hidden"));
        assert_eq!(modes(), before);
        assert_eq!(calls.take(), ["drop!", "drop", "show!", "show"]);
    }

    #[test]
    fn a_job_that_nobody_can_resume_is_refused_at_once() {
        let (_master, slave) = pseudo_terminal();
        let calls = RefCell::new(Vec::new());
        let started = HiddenMode::start(Failing {
            terminal: slave.as_fd(),
            error: Errno::IO,
            calls: &calls,
        });
        let error = started.err().expect("refused");
        assert_eq!(error.raw_os_error(), Some(Errno::IO.raw_os_error()));
        assert_eq!(calls.take(), ["drop!"]);
    }

    #[test]
    fn what_is_no_terminal_is_refused() {
        let file = tempfile::tempfile().expect("a file");
        assert!(HiddenMode::start(file.as_fd()).is_err());
    }
}

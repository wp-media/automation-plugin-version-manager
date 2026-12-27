//! Yes/no confirmation prompts, shared by every command that asks before it
//! changes something (`uninstall`, `cache clear`, `server remove`, …), and
//! the questions for a value of `license add` ([`shown_line`],
//! [`hidden_line`]).
//!
//! The prompt goes to stderr, so stdout keeps only the command's output.
//! Only `y` or `yes` (any case, surrounding whitespace ignored) confirms:
//! an empty line, end of input or anything else is a refusal, so a stray
//! Enter never confirms.
//!
//! With `--json` ([`require_visible`]) a question is asked only where it can
//! be seen: `2>/dev/null` hides it and what it is about, and the answer
//! would confirm something nobody read.

use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(windows, test))]
use console::Key;
use console::Term;

/// Whether stderr must be a terminal to ask ([`require_visible`]).
static MUST_BE_SEEN: AtomicBool = AtomicBool::new(false);

/// From now on, and for the whole process, [`confirm_on_terminal`] asks only
/// when stderr is a terminal too: `main` calls it for `--json`, so the rule
/// holds for every command.
pub fn require_visible() {
    MUST_BE_SEEN.store(true, Ordering::Relaxed);
}

/// Why nothing was asked although there is a terminal to answer on: the
/// question would go to a stderr that is not one. An error, never a
/// refusal by the user.
#[derive(Debug)]
struct Unseen;

impl std::fmt::Display for Unseen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stderr is not a terminal, so nobody would see the question")
    }
}

impl std::error::Error for Unseen {}

/// Whether `error` says that nothing was asked because the question would
/// not be seen ([`confirm_on_terminal`]), not that a prompt failed.
///
/// # Arguments
///
/// * `error` - What asking returned
pub fn is_unseen(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<Unseen>())
}

/// The error of [`is_unseen`].
pub(crate) fn unseen() -> io::Error {
    io::Error::other(Unseen)
}

/// How a prompt words its I/O failures: what failed, in front of the cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wording {
    /// Writing the question failed (`Failed to flush stderr`).
    pub write: &'static str,
    /// Reading the answer failed (`Failed to read user input`).
    pub read: &'static str,
}

/// The wording of [`confirm`] (`uninstall` and the inventory commands).
pub const WORDING: Wording = Wording {
    write: "Failed to flush stderr",
    read: "Failed to read user input",
};

/// Ask `prompt` on stderr and read the answer from stdin, whatever stdin
/// is (a terminal or a pipe).
///
/// # Arguments
///
/// * `prompt` - The question, including its `[y/N]` hint
///
/// # Returns
///
/// Whether the answer is `y` or `yes`.
///
/// # Errors
///
/// An I/O error when the prompt cannot be written or the answer read; its
/// message says which ([`WORDING`]: `Failed to flush stderr: …`,
/// `Failed to read user input: …`).
pub fn confirm(prompt: &str) -> io::Result<bool> {
    confirm_worded(prompt, WORDING)
}

/// [`confirm`] with the I/O failures worded by `wording` (for a command
/// whose messages predate [`WORDING`]).
///
/// # Arguments
///
/// * `prompt` - The question, including its `[y/N]` hint
/// * `wording` - What the error messages start with
///
/// # Errors
///
/// As [`confirm`], worded by `wording`.
pub fn confirm_worded(prompt: &str, wording: Wording) -> io::Result<bool> {
    let line = ask(prompt, &mut io::stdin().lock(), &mut io::stderr(), wording)?;
    Ok(is_affirmative(&line))
}

/// [`confirm`], but only when stdin is a terminal: a script or a pipe
/// cannot be asked, so it must confirm up front (`-y`). After
/// [`require_visible`], only when stderr is one too.
///
/// When the answer ends without a newline (Ctrl-D), a newline is written
/// after it, so what follows starts on its own line rather than after the
/// prompt.
///
/// # Arguments
///
/// * `prompt` - The question, including its `[y/N]` hint
///
/// # Returns
///
/// `None` when stdin is not a terminal (nothing was asked), else whether
/// the answer is `y` or `yes`.
///
/// # Errors
///
/// Those of [`confirm`]; one that [`is_unseen`] recognizes when only stderr
/// is missing (nothing was asked).
pub fn confirm_on_terminal(prompt: &str) -> io::Result<Option<bool>> {
    let must_be_seen = MUST_BE_SEEN.load(Ordering::Relaxed);
    let (stdin, stderr) = (io::stdin().is_terminal(), io::stderr().is_terminal());
    if !can_ask(stdin, stderr, must_be_seen)? {
        return Ok(None);
    }
    let answer = ask_ending_line(prompt, &mut io::stdin().lock(), &mut io::stderr())?;
    Ok(Some(answer))
}

/// Ask for a value that may be seen while it is typed.
///
/// # Arguments
///
/// * `prompt` - The question, with the space after it
///
/// # Returns
///
/// The line typed, with its line end if it has one; `None` when stdin and
/// stderr are not both terminals (nothing was asked).
///
/// # Errors
///
/// Those of [`confirm`].
pub fn shown_line(prompt: &str) -> io::Result<Option<String>> {
    if terminal().is_none() {
        return Ok(None);
    }
    line_ending_it(prompt, &mut io::stdin().lock(), &mut io::stderr()).map(Some)
}

/// Ask for a secret: nothing of what is typed is shown, nor how long it is.
/// What was typed before the question is dropped (Unix).
///
/// # Arguments
///
/// * `prompt` - The question, with the space after it
///
/// # Returns
///
/// The line typed, without its line end; `None` when stdin and stderr are
/// not both terminals (nothing was asked).
///
/// # Errors
///
/// The prompt cannot be written or the answer read. Never quotes the answer.
pub fn hidden_line(prompt: &str) -> io::Result<Option<String>> {
    let Some(term) = terminal() else {
        return Ok(None);
    };
    term.write_str(prompt)
        .map_err(|e| with_context(WORDING.write, e))?;
    read_hidden(&term)
        .map(Some)
        .map_err(|e| with_context(WORDING.read, e))
}

/// The terminal on stderr, when stdin is one too. Checked before anything is
/// read: without a terminal, `console` answers with nothing, at once.
fn terminal() -> Option<Term> {
    let term = Term::stderr();
    (io::stdin().is_terminal() && term.is_term()).then_some(term)
}

/// A line typed on `term` without showing it, the line then ended.
#[cfg(not(windows))]
fn read_hidden(term: &Term) -> io::Result<String> {
    term.read_secure_line().inspect_err(|_| {
        // Only a line that was read is ended by `console`. Best effort: the
        // error is what counts.
        let _ = term.write_line("");
    })
}

/// A line typed on `term` without showing it, the line then ended.
///
/// Not `read_secure_line`: on Windows that of console 0.16.8 ignores
/// Backspace. `read_key` shows nothing there.
#[cfg(windows)]
fn read_hidden(term: &Term) -> io::Result<String> {
    let line = edit_hidden(|| term.read_key());
    let _ = term.write_line("");
    line
}

/// The line that `next`'s keys type: Enter ends it, Backspace takes back the
/// last character, and keys that type nothing are ignored.
///
/// # Arguments
///
/// * `next` - Waits for the next key
///
/// # Errors
///
/// `next`'s.
#[cfg(any(windows, test))]
fn edit_hidden(mut next: impl FnMut() -> io::Result<Key>) -> io::Result<String> {
    let mut line = String::new();
    loop {
        match next()? {
            Key::Enter => return Ok(line),
            Key::Backspace => {
                line.pop();
            }
            Key::Char(typed) => line.push(typed),
            _ => {}
        }
    }
}

/// Whether a question can be asked and answered.
///
/// # Arguments
///
/// * `stdin` - Whether stdin is a terminal
/// * `stderr` - Whether stderr is one
/// * `must_be_seen` - Whether stderr must be one ([`require_visible`])
///
/// # Returns
///
/// `false` without a terminal to answer on, whatever stderr is.
///
/// # Errors
///
/// [`unseen`] when only the terminal to show it on is missing.
fn can_ask(stdin: bool, stderr: bool, must_be_seen: bool) -> io::Result<bool> {
    if stdin && must_be_seen && !stderr {
        return Err(unseen());
    }
    Ok(stdin)
}

/// [`ask`] with [`WORDING`], then end the line when the answer did not
/// (end of input): the core of [`confirm_on_terminal`], for tests (here
/// and of the commands that inject their prompt, such as `apvm build`'s).
///
/// # Arguments
///
/// * `prompt` - The question
/// * `input` - Where the answer is read from
/// * `output` - Where the question (and the closing newline) is written
///
/// # Returns
///
/// Whether the answer is `y` or `yes`.
///
/// # Errors
///
/// Those of [`ask`]. Writing the closing newline is best effort: the
/// answer is already known, and a refusal must stay one.
pub(crate) fn ask_ending_line(
    prompt: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<bool> {
    line_ending_it(prompt, input, output).map(|line| is_affirmative(&line))
}

/// [`ask`] with [`WORDING`], then end the line when the answer did not (end
/// of input), best effort: what follows starts on a line of its own.
///
/// # Arguments
///
/// * `prompt` - The question
/// * `input` - Where the answer is read from
/// * `output` - Where the question (and the closing newline) is written
///
/// # Returns
///
/// The line read, as [`ask`] returns it.
///
/// # Errors
///
/// Those of [`ask`].
fn line_ending_it(
    prompt: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<String> {
    let line = ask(prompt, input, output, WORDING)?;
    if !line.ends_with('\n') {
        let _ = output.write_all(b"\n").and_then(|()| output.flush());
    }
    Ok(line)
}

/// Write `prompt` to `output`, then read one line from `input`. The pure
/// core of every prompt, for tests.
///
/// # Arguments
///
/// * `prompt` - The question
/// * `input` - Where the answer is read from
/// * `output` - Where the question is written
/// * `wording` - What the error messages start with
///
/// # Returns
///
/// The line read, with its newline; without one at end of input (empty
/// when nothing was typed).
///
/// # Errors
///
/// An I/O error, with `wording` in front, when writing, flushing or
/// reading fails.
fn ask(
    prompt: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
    wording: Wording,
) -> io::Result<String> {
    output
        .write_all(prompt.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|e| with_context(wording.write, e))?;
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| with_context(wording.read, e))?;
    Ok(answer)
}

/// `error` with `context` in front of its message, keeping its kind.
fn with_context(context: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{context}: {error}"))
}

/// Whether a raw confirmation answer means "yes": exactly `y` or `yes`,
/// ignoring surrounding whitespace and case. Anything else — including an
/// empty line — is a refusal.
///
/// # Arguments
///
/// * `input` - The line the user typed, newline included or not
pub fn is_affirmative(input: &str) -> bool {
    let answer = input.trim().to_lowercase();
    answer == "y" || answer == "yes"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose every write fails.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A reader whose every read fails.
    struct Unreadable;

    impl io::Read for Unreadable {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::InvalidData, "bad bytes"))
        }
    }

    /// Run [`ask`] on `answer`, returning whether it confirms and what was
    /// written.
    fn ask_with(answer: &str) -> (io::Result<bool>, String) {
        let mut output = Vec::new();
        let result = ask("Go? [y/N] ", &mut answer.as_bytes(), &mut output, WORDING);
        let confirmed = result.map(|line| is_affirmative(&line));
        (confirmed, String::from_utf8_lossy(&output).into_owned())
    }

    /// Run [`ask_ending_line`] on `answer`, returning the result and what
    /// was written.
    fn ask_ending_line_with(answer: &str) -> (io::Result<bool>, String) {
        let mut output = Vec::new();
        let result = ask_ending_line("Go? ", &mut answer.as_bytes(), &mut output);
        (result, String::from_utf8_lossy(&output).into_owned())
    }

    #[test]
    fn ask_writes_the_prompt_and_reads_one_line() {
        let (result, written) = ask_with("yes\nno\n");
        assert!(result.expect("answers"));
        assert_eq!(written, "Go? [y/N] ");
    }

    #[test]
    fn ask_refuses_anything_but_yes_and_end_of_input() {
        for answer in ["", "\n", "n\n", "nope\ny\n", " maybe "] {
            let (result, _) = ask_with(answer);
            assert!(!result.expect("answers"), "{answer:?} must not confirm");
        }
    }

    #[test]
    fn ask_reports_a_failed_prompt_with_context() {
        let err = ask("Go?", &mut "y\n".as_bytes(), &mut Broken, WORDING).expect_err("write fails");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(err.to_string(), "Failed to flush stderr: closed");
    }

    #[test]
    fn ask_reports_a_failed_read_with_context() {
        let mut input = io::BufReader::new(Unreadable);
        let err = ask("Go?", &mut input, &mut Vec::new(), WORDING).expect_err("read fails");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(err.to_string(), "Failed to read user input: bad bytes");
    }

    #[test]
    fn ask_words_failures_as_the_caller_asks() {
        let wording = Wording {
            write: "failed to flush stderr",
            read: "failed to read input",
        };
        let err = ask("Go?", &mut "y\n".as_bytes(), &mut Broken, wording).expect_err("write");
        assert_eq!(err.to_string(), "failed to flush stderr: closed");
        let mut input = io::BufReader::new(Unreadable);
        let err = ask("Go?", &mut input, &mut Vec::new(), wording).expect_err("read");
        assert_eq!(err.to_string(), "failed to read input: bad bytes");
    }

    #[test]
    fn ask_ending_line_ends_the_line_only_at_end_of_input() {
        // Ctrl-D on an empty line, or after typing: the terminal echoes no
        // newline, so the prompt's line is ended for what follows.
        for (answer, confirmed) in [("", false), ("y", true), ("n", false)] {
            let (result, written) = ask_ending_line_with(answer);
            assert_eq!(result.expect("answers"), confirmed, "{answer:?}");
            assert_eq!(written, "Go? \n", "{answer:?}");
        }
        // A typed line already ended it (the terminal echoed the Enter).
        for (answer, confirmed) in [("y\n", true), ("\n", false)] {
            let (result, written) = ask_ending_line_with(answer);
            assert_eq!(result.expect("answers"), confirmed, "{answer:?}");
            assert_eq!(written, "Go? ", "{answer:?}");
        }
    }

    #[test]
    fn ask_ending_line_keeps_the_refusal_when_the_newline_cannot_be_written() {
        /// Accepts the prompt, then fails every later write.
        struct FailsAfterPrompt(bool);
        impl Write for FailsAfterPrompt {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(io::Error::other("closed"));
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut output = FailsAfterPrompt(false);
        let result = ask_ending_line("Go? ", &mut "".as_bytes(), &mut output);
        assert!(!result.expect("a refusal, not an error"));
    }

    #[test]
    fn is_affirmative_accepts_only_y_and_yes() {
        for yes in ["y", "Y", "yes", "YES", "  Yes \n", "y\r\n"] {
            assert!(is_affirmative(yes), "{yes:?} must confirm");
        }
        for no in ["", "\n", "n", "no", "ye", "yess", "y es", "maybe", "1"] {
            assert!(!is_affirmative(no), "{no:?} must not confirm");
        }
    }

    #[test]
    fn a_question_needs_a_stderr_terminal_only_when_it_must_be_seen() {
        for (stdin, stderr, must_be_seen, asks) in [
            (true, true, false, Some(true)),
            (true, false, false, Some(true)),
            (true, true, true, Some(true)),
            (true, false, true, None),
            // Without an answer to read, that is what is missing.
            (false, true, true, Some(false)),
            (false, false, true, Some(false)),
            (false, false, false, Some(false)),
        ] {
            let result = can_ask(stdin, stderr, must_be_seen);
            let case = format!("{stdin} {stderr} {must_be_seen}: {result:?}");
            match asks {
                Some(asks) => assert_eq!(result.ok(), Some(asks), "{case}"),
                None => assert!(result.is_err_and(|error| is_unseen(&error)), "{case}"),
            }
        }
    }

    #[test]
    fn an_unseen_question_is_told_from_a_failed_prompt() {
        assert!(is_unseen(&unseen()));
        assert!(unseen().to_string().starts_with("stderr is not a terminal"));
        for failed in [
            io::Error::other("closed"),
            with_context("Failed to flush stderr", io::ErrorKind::BrokenPipe.into()),
        ] {
            assert!(!is_unseen(&failed), "{failed}");
        }
    }

    #[test]
    fn confirm_on_terminal_never_reads_a_pipe() {
        // `cargo test` runs with stdin redirected (not a terminal) in CI and
        // under the harness, so nothing is asked and nothing blocks.
        if io::stdin().is_terminal() {
            return;
        }
        assert!(matches!(confirm_on_terminal("Go? "), Ok(None)));
        assert!(matches!(shown_line("Email: "), Ok(None)));
        assert!(matches!(hidden_line("Key: "), Ok(None)));
    }

    /// What [`edit_hidden`] makes of `keys`, which must all be read.
    fn edited(keys: Vec<Key>) -> String {
        let mut keys = keys.into_iter();
        let line = edit_hidden(|| Ok(keys.next().expect("a key left"))).expect("a line");
        assert_eq!(
            keys.next(),
            None,
            "a key after Enter was read, or one was not"
        );
        line
    }

    #[test]
    fn a_hidden_line_is_what_the_keys_type() {
        use Key::{Backspace, Char, Enter};
        assert_eq!(edited(vec![Enter]), "");
        assert_eq!(edited(vec![Char('a'), Char('b'), Enter]), "ab");
        // On an empty line Backspace does nothing, and later keys count.
        let keys = vec![Backspace, Char('a'), Backspace, Backspace, Char('b'), Enter];
        assert_eq!(edited(keys), "b");
        // A character, not a byte.
        let keys = vec![Char('a'), Char('\u{20ac}'), Backspace, Enter];
        assert_eq!(edited(keys), "a");
        let ignored = [Key::ArrowLeft, Key::Del, Key::Tab, Key::Shift, Key::Unknown];
        let mut keys = vec![Char('a')];
        keys.extend(ignored);
        keys.extend([Char('b'), Enter]);
        assert_eq!(edited(keys), "ab");
    }

    #[test]
    fn a_hidden_line_that_cannot_be_read_is_an_error() {
        let mut keys = vec![Err(io::Error::other("gone")), Ok(Key::Char('a'))];
        let error = edit_hidden(|| keys.pop().expect("a key")).expect_err("not read");
        assert_eq!(error.to_string(), "gone");
    }
}

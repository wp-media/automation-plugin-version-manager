//! Where `apvm license add` and `edit` get the email and the key: options, the
//! terminal, or a pipe. No error repeats what was read.

use std::io::{self, IsTerminal, Read};

use apvm_core::LicenseError;

use super::{LICENSE_FAILED, failure};
use crate::commands::inventory::Failure;
use crate::prompt;

/// The most bytes read from a pipe: far more than a key and its line end.
const MAX_PIPED: usize = 1024;

/// Why the email is missing.
const NO_EMAIL: &str = "the license email can't be asked for: stdin and stderr are not both \
     terminals; pass --email <EMAIL>";

/// Why the key is missing.
const NO_KEY: &str = "the license key can't be asked for: stdin and stderr are not both \
     terminals; pass --key-stdin and pipe the key";

/// Why what was piped is not taken for a key.
const NOT_ONE_LINE: &str = "--key-stdin needs the license key on stdin: one line of text, \
     nothing else";

/// What the user answers or pipes; scripted in tests.
pub trait Input {
    /// Ask for the email. `None`: nobody can be asked.
    ///
    /// # Errors
    ///
    /// The terminal failed; `InvalidData`: the answer is not UTF-8.
    fn ask_email(&mut self) -> io::Result<Option<String>>;

    /// Ask for the key without showing it. `None`: nobody can be asked.
    ///
    /// # Errors
    ///
    /// The terminal failed; `InvalidData`: the answer is not UTF-8.
    fn ask_key(&mut self) -> io::Result<Option<String>>;

    /// Up to `limit` bytes of what is piped in. `None`: stdin is a terminal,
    /// which would show what is typed.
    ///
    /// # Errors
    ///
    /// Stdin cannot be read.
    fn piped(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>>;
}

/// This process's terminal and stdin.
pub struct TerminalInput;

impl Input for TerminalInput {
    fn ask_email(&mut self) -> io::Result<Option<String>> {
        prompt::shown_line("License email: ")
    }

    fn ask_key(&mut self) -> io::Result<Option<String>> {
        prompt::hidden_line("License key (not shown): ")
    }

    fn piped(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        stdin.lock().take(limit as u64).read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }
}

/// The email: `given` with `--email`, else asked for.
///
/// # Errors
///
/// [`Failure::Usage`] when nobody can be asked, [`Failure::Command`] for an
/// answer that is not text or when the terminal fails.
pub fn email(given: Option<&str>, input: &mut impl Input) -> Result<String, Failure> {
    if let Some(email) = given {
        return Ok(email.to_string());
    }
    let answer = input
        .ask_email()
        .map_err(|error| unanswered(error, LicenseError::InvalidEmail))?;
    answer.ok_or_else(|| Failure::Usage(NO_EMAIL.into()))
}

/// The key, not yet checked: asked for on a terminal, whatever the options;
/// else read from the pipe when `from_stdin` (`--key-stdin`) allows it.
///
/// # Errors
///
/// [`Failure::Usage`] when there is neither, or what was piped is not one
/// line; [`Failure::Command`] for an answer that is not text or when reading
/// fails.
pub fn key(from_stdin: bool, input: &mut impl Input) -> Result<String, Failure> {
    let answer = input
        .ask_key()
        .map_err(|error| unanswered(error, LicenseError::InvalidKey))?;
    if let Some(key) = answer {
        return Ok(key);
    }
    let piped = match from_stdin {
        // One byte more than allowed tells a longer input.
        true => input.piped(MAX_PIPED + 1).map_err(failed)?,
        false => None,
    };
    let bytes = piped.ok_or_else(|| Failure::Usage(NO_KEY.into()))?;
    one_line(&bytes)
        .map(String::from)
        .ok_or_else(|| Failure::Usage(NOT_ONE_LINE.into()))
}

/// The one line of `bytes`, white space around it removed.
///
/// # Returns
///
/// `None` for no text, a second line, more than [`MAX_PIPED`] bytes, or what
/// is not UTF-8.
fn one_line(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    // PowerShell can send a byte order mark first.
    let line = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    let is_one = !line.is_empty() && !line.contains(['\n', '\r']);
    (is_one && bytes.len() <= MAX_PIPED).then_some(line)
}

/// The failure of a question: `invalid` when the answer is not UTF-8, as every
/// email and key is, else that of the terminal.
fn unanswered(error: io::Error, invalid: LicenseError) -> Failure {
    match error.kind() {
        io::ErrorKind::InvalidData => failure(invalid),
        _ => failed(error),
    }
}

/// The failure to read an answer or the pipe.
fn failed(error: io::Error) -> Failure {
    Failure::command(error.into(), LICENSE_FAILED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_is_taken_whatever_ends_it() {
        for piped in [
            "fakekey1",
            "fakekey1\n",
            "fakekey1\r\n",
            "  fakekey1\t\n",
            "\nfakekey1\n\n",
            "\u{feff}fakekey1\r\n",
        ] {
            assert_eq!(one_line(piped.as_bytes()), Some("fakekey1"), "{piped:?}");
        }
        // Whether it is a key is `License::new`'s to say.
        assert_eq!(one_line(b"two words"), Some("two words"));
    }

    #[test]
    fn anything_but_one_line_is_refused() {
        let long = [b"fakekey1".as_slice(), &[b' '; MAX_PIPED]].concat();
        for piped in [
            &b""[..],
            b"\n",
            b"  \r\n",
            b"fakekey1\nfakekey2",
            b"fakekey1\rfakekey2",
            b"fakekey1\xff",
            &long,
        ] {
            assert_eq!(one_line(piped), None, "{piped:?}");
        }
        assert_eq!(one_line(&long[..MAX_PIPED]), Some("fakekey1"));
    }

    #[test]
    fn stdin_is_read_only_when_it_is_no_terminal() {
        // `cargo test` runs with stdin redirected in CI and under the
        // harness; from a terminal, it must not be read at all.
        let piped = TerminalInput.piped(0).expect("readable");
        assert_eq!(piped.is_none(), io::stdin().is_terminal());
    }
}

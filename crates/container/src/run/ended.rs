//! How a command in the container ended: never told by the engine's word alone.
//!
//! Docker's program gives the exit status 0 for a command that still runs when
//! the connection to the engine ends too early ([`CUT_OFF`]). So here no command
//! that ran to its end has that status: a shell around it ([`wrapped`]) ends
//! with [`DONE`] in its place, and [`Ended`] reads it. What a command says is
//! cut off with the connection too, although it may still get to its end; where
//! that matters, the shell adds a last word for it ([`Proof`]).
//!
//! A step can lie about its own end here, as it always could with an `exit 0`,
//! and about nothing else.

use std::process::Output;

use apvm_process::{Saved, Tail};

#[cfg(doc)]
use crate::engine::CUT_OFF;

/// The exit status that means "ran to its end, and well".
const DONE: i32 = 113;

/// The exit status in the place of a command's own [`DONE`], with [`OWN_DONE`].
const NOT_DONE: i32 = 114;

/// What the shell prints on stderr before it ends with [`NOT_DONE`]: a command
/// may end with that itself.
const OWN_DONE: &[u8] = b"apvm: its own exit status is 113\n";

/// The last word of an answer on stdout ([`Proof::Word`]).
const LAST_WORD: &str = "apvm: done";

/// What the shell of [`wrapped`] does after the command. The command is an
/// argument and no part of the script: an `exit`, `exec`, `set -e`, open quote
/// or heredoc of a step ends in the step's own shell.
const END: &str = "
status=$?
case $status in
0) exit 113 ;;
113) echo 'apvm: its own exit status is 113' >&2; exit 114 ;;
esac
exit $status";

/// What shows that the output of a command that ended well came whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Proof {
    /// Nothing: the output does not matter.
    None,
    /// [`LAST_WORD`] at the end of stdout, for [`answered`].
    Word,
    /// For `cat <file>`: the file's size on stderr, for [`copied`].
    Size,
}

/// A command in the shell that makes [`Ended`] sure.
///
/// # Arguments
///
/// * `command` - The program and its arguments
/// * `proof` - What the shell adds to its output
pub(super) fn wrapped(command: &[&str], proof: Proof) -> Vec<String> {
    let run = match proof {
        Proof::None => r#""$@""#,
        Proof::Word => r#""$@" && printf 'apvm: done'"#,
        Proof::Size => r#""$@" && wc -c <"$2" >&2"#,
    };
    let shell = ["sh", "-c", &[run, END].concat(), "sh"].map(String::from);
    let command = command.iter().copied().map(String::from);
    shell.into_iter().chain(command).collect()
}

/// How a command with [`Proof::Word`] ended. Its last word is taken off stdout.
///
/// # Arguments
///
/// * `output` - What the engine's program gave
///
/// # Returns
///
/// [`Ended::CutOff`] too when the end of its output is missing.
pub(super) fn answered(output: &mut Output) -> Ended {
    let ended = Ended::of(output.status.code(), &mut output.stderr);
    if ended != Ended::Done {
        return ended;
    }
    match output.stdout.strip_suffix(LAST_WORD.as_bytes()) {
        Some(answer) => {
            let whole = answer.len();
            output.stdout.truncate(whole);
            Ended::Done
        }
        None => Ended::CutOff,
    }
}

/// How a `cat` with [`Proof::Size`] ended.
///
/// # Arguments
///
/// * `saved` - What the engine's program gave
///
/// # Returns
///
/// [`Ended::CutOff`] too when not all of the file came.
pub(super) fn copied(saved: &mut Saved) -> Ended {
    let ended = Ended::of(saved.status.code(), &mut saved.stderr);
    let said = String::from_utf8_lossy(&saved.stderr);
    let size = said
        .lines()
        .next_back()
        .and_then(|line| line.trim().parse().ok());
    match ended {
        Ended::Done if size != Some(saved.size) => Ended::CutOff,
        ended => ended,
    }
}

/// How a command in the container ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Ended {
    /// It ran to its end, with the exit status 0.
    Done,
    /// It failed, or the engine's program did, with that exit status; `None` if
    /// a signal ended that program.
    Failed(Option<i32>),
    /// Nobody knows: the connection to the engine ended first. The command may
    /// still run.
    CutOff,
}

impl Ended {
    /// Its exit status; `None` if nobody knows one.
    #[must_use]
    pub const fn code(self) -> Option<i32> {
        match self {
            Self::Done => Some(0),
            Self::Failed(code) => code,
            Self::CutOff => None,
        }
    }

    /// Reads the exit status of a command from [`wrapped`].
    ///
    /// # Arguments
    ///
    /// * `code` - The exit status of the engine's program
    /// * `stderr` - What came on stderr. What only the shell said is taken out
    pub(super) fn of(code: Option<i32>, stderr: &mut Vec<u8>) -> Self {
        match code {
            Some(DONE) => Self::Done,
            Some(0) => Self::CutOff,
            Some(NOT_DONE) => {
                // Not always the last line: a process that the command left
                // behind may still print
                let at = stderr
                    .windows(OWN_DONE.len())
                    .rposition(|said| said == OWN_DONE);
                let Some(at) = at else {
                    return Self::Failed(code);
                };
                stderr.drain(at..at + OWN_DONE.len());
                Self::Failed(Some(DONE))
            }
            code => Self::Failed(code),
        }
    }
}

/// How a step ended, and what it said ([`Container::exec`](super::Container::exec)).
#[derive(Debug)]
#[must_use]
pub struct Ran {
    /// How it ended.
    pub ended: Ended,
    /// The end of its stdout.
    pub stdout: Vec<u8>,
    /// The end of its stderr.
    pub stderr: Vec<u8>,
    /// Whether the start of its stderr is missing. A secret may be cut in two
    /// there, so that looking for the whole one no longer finds it.
    pub stderr_cut: bool,
}

impl Ran {
    /// Reads what became of a command from [`wrapped`].
    ///
    /// # Arguments
    ///
    /// * `tail` - How the engine's program ended
    pub(super) fn of(tail: Tail) -> Self {
        let output = tail.output;
        let mut stderr = output.stderr;
        Self {
            ended: Ended::of(output.status.code(), &mut stderr),
            stdout: output.stdout,
            stderr,
            stderr_cut: tail.stderr_cut,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::Command;

    use super::*;

    /// Runs a step here as the container does.
    fn ran(step: &str, proof: Proof) -> (Ended, String, String) {
        let wrapped = wrapped(&["sh", "-c", step], proof);
        let output = Command::new(&wrapped[0])
            .args(&wrapped[1..])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("a shell");
        let mut stderr = output.stderr;
        let ended = Ended::of(output.status.code(), &mut stderr);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (ended, text(&output.stdout), text(&stderr))
    }

    #[test]
    fn every_exit_status_is_the_commands_own() {
        assert_eq!(ran("exit 0", Proof::None).0, Ended::Done);
        for code in 1..=255 {
            let (ended, _, said) = ran(&format!("printf a >&2; exit {code}"), Proof::None);
            assert_eq!(ended, Ended::Failed(Some(code)));
            assert_eq!(said, "a", "{code}");
        }
    }

    #[test]
    fn no_step_gets_out_of_its_own_shell() {
        for (step, ended) in [
            ("true # a comment", Ended::Done),
            ("cat <<E\n) ; exit 0\nE", Ended::Done),
            ("exec true", Ended::Done),
            ("set -e; false; exit 0", Ended::Failed(Some(1))),
            ("false; true", Ended::Done),
            ("sleep 0.1 & exit 5", Ended::Failed(Some(5))),
            ("trap 'exit 9' EXIT; exit 0", Ended::Failed(Some(9))),
            ("kill -9 $$", Ended::Failed(Some(137))),
            ("kill -15 $$", Ended::Failed(Some(143))),
            ("status=0; exit 4", Ended::Failed(Some(4))),
        ] {
            assert_eq!(ran(step, Proof::None).0, ended, "{step}");
        }
        for open in ["echo 'open", "echo \"open", "echo $(", "( true", "if true"] {
            let ended = ran(open, Proof::None).0;
            assert!(matches!(ended, Ended::Failed(Some(_))), "{open}: {ended:?}");
        }
    }

    #[test]
    fn the_engines_0_and_a_signal_are_no_end() {
        let of = |code, said: &str| Ended::of(code, &mut said.as_bytes().to_vec());
        assert_eq!(of(Some(0), ""), Ended::CutOff);
        assert_eq!(
            of(Some(0), "apvm: its own exit status is 113\n"),
            Ended::CutOff
        );
        assert_eq!(of(None, ""), Ended::Failed(None));
    }

    #[test]
    fn its_own_113_is_found_among_the_words_of_others() {
        let mut said = b"half apvm: its own exit status is 113\nlate\n".to_vec();
        assert_eq!(Ended::of(Some(114), &mut said), Ended::Failed(Some(113)));
        assert_eq!(said, b"half late\n");
        // The step itself printed that line too: only the shell's goes, the last
        let mut said = [OWN_DONE, b"mine\n", OWN_DONE, b"late\n"].concat();
        assert_eq!(Ended::of(Some(114), &mut said), Ended::Failed(Some(113)));
        assert_eq!(said, [OWN_DONE, b"mine\nlate\n"].concat());
    }

    #[test]
    fn an_exit_status_is_told_as_far_as_it_is_known() {
        assert_eq!(Ended::Done.code(), Some(0));
        assert_eq!(Ended::Failed(Some(7)).code(), Some(7));
        assert_eq!(Ended::Failed(None).code(), None);
        assert_eq!(Ended::CutOff.code(), None);
    }

    /// What a command gives that prints `script`'s output and ends with a status.
    fn output(script: &str) -> Output {
        Command::new("sh")
            .args(["-c", script])
            .output()
            .expect("a shell")
    }

    #[test]
    fn an_answer_is_whole_with_its_last_word_only() {
        for (said, ended, answer) in [
            ("printf 'a\napvm: done'; exit 113", Ended::Done, "a\n"),
            ("printf 'apvm: done'; exit 113", Ended::Done, ""),
            (
                "printf 'a\napvm: don'; exit 113",
                Ended::CutOff,
                "a\napvm: don",
            ),
            ("exit 113", Ended::CutOff, ""),
            // The word came, the exit status did not
            ("printf 'a\napvm: done'", Ended::CutOff, "a\napvm: done"),
            ("echo a; exit 3", Ended::Failed(Some(3)), "a\n"),
        ] {
            let mut output = output(said);
            assert_eq!(answered(&mut output), ended, "{said}");
            assert_eq!(output.stdout, answer.as_bytes(), "{said}");
        }
        assert_eq!(ran("echo a", Proof::Word).1, "a\napvm: done");
        assert_eq!(ran("echo a; exit 3", Proof::Word).1, "a\n");
    }

    #[test]
    fn a_copy_is_whole_with_the_files_size_only() {
        let copy = |path: &str, lost: u64| {
            let wrapped = wrapped(&["cat", path], Proof::Size);
            let mut shell = Command::new(&wrapped[0]);
            let output = shell.args(&wrapped[1..]).output().expect("a shell");
            let mut saved = Saved {
                status: output.status,
                size: output.stdout.len() as u64 - lost,
                stderr: output.stderr,
            };
            copied(&mut saved)
        };
        let folder = tempfile::tempdir().expect("a folder");
        let file = folder.path().join("a 'b' $c");
        std::fs::write(&file, "12345").expect("a file");
        let file = file.to_string_lossy();
        assert_eq!(copy(&file, 0), Ended::Done);
        assert_eq!(copy(&file, 1), Ended::CutOff);
        assert_eq!(copy("/no/such/file", 0), Ended::Failed(Some(1)));

        for (said, ended) in [
            ("printf 'WARNING: 1\n 77\n' >&2; exit 113", Ended::Done),
            ("echo 77 >&2", Ended::CutOff),
            ("exit 113", Ended::CutOff),
            ("echo 76 >&2; exit 113", Ended::CutOff),
        ] {
            let output = output(said);
            let mut saved = Saved {
                status: output.status,
                size: 77,
                stderr: output.stderr,
            };
            assert_eq!(copied(&mut saved), ended, "{said}");
        }
    }
}

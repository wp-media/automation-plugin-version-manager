//! Status lines and inline styles for human-facing messages on stderr.
//!
//! `skill`, `update` and `uninstall` report progress on stderr (stdout stays
//! for data). Styling follows [`crate::color`] for stderr: plain when
//! `NO_COLOR` is set or stderr is not a terminal (pipes, CI logs).

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::color::{self, Color, Stream};

/// Whether a failed write to stderr is ignored ([`set_best_effort`]).
static BEST_EFFORT: AtomicBool = AtomicBool::new(false);

/// From now on, and for the whole process, [`print_line`] ignores a write
/// that fails: with `--json` the exit status is the command's outcome,
/// whatever became of stderr.
pub fn set_best_effort() {
    BEST_EFFORT.store(true, Ordering::Relaxed);
}

/// Kind of status line; decides its prefix and color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `  ✓  message` — a step that completed.
    Success,
    /// `info  message`
    Info,
    /// `warn  message`
    Warn,
    /// `error message`
    Error,
}

/// Render one status line, without the trailing newline. The `info`, `warn`
/// and `error` prefixes are padded so their messages line up; a success line
/// is an indented check mark.
///
/// # Arguments
///
/// * `kind` - Which prefix to use
/// * `msg` - The message text (never styled)
/// * `styled` - Whether to color the prefix
fn line(kind: Kind, msg: &str, styled: bool) -> String {
    let paint = |text: &str, color: Color| color::paint_if(text, color, styled);
    match kind {
        Kind::Success => format!("  {}  {msg}", paint("✓", Color::Green)),
        Kind::Info => format!("{}  {msg}", paint("info", Color::Blue)),
        Kind::Warn => format!("{}  {msg}", paint("warn", Color::Yellow)),
        Kind::Error => format!("{} {msg}", paint("error", Color::Red)),
    }
}

/// Print `text` and a newline to stderr. The only `eprintln!` of the CLI, so
/// that what a failed write means is decided here.
///
/// # Arguments
///
/// * `text` - The line, without its end (empty for a blank line)
///
/// # Panics
///
/// When the write fails, as `eprintln!` does, unless [`set_best_effort`] was
/// called. A closed stderr is caught by [`crate::broken_pipe::run`], which
/// ends the command with exit status 141.
#[expect(clippy::print_stderr, reason = "the one allowed `eprintln!`")]
pub fn print_line(text: &str) {
    if BEST_EFFORT.load(Ordering::Relaxed) {
        try_print_line(text);
    } else {
        eprintln!("{text}");
    }
}

/// Print `text` and a newline to stderr, ignoring a write that fails: for a
/// line that must not change how the command ends.
///
/// # Arguments
///
/// * `text` - The line, without its end
pub fn try_print_line(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// Print a status line of `kind` to stderr.
fn emit(kind: Kind, msg: &str) {
    print_line(&line(kind, msg, color::colors_enabled(Stream::Stderr)));
}

/// Print a success line (`  ✓  msg`) to stderr.
pub fn success(msg: &str) {
    emit(Kind::Success, msg);
}

/// Print an informational line (`info  msg`) to stderr.
pub fn info(msg: &str) {
    emit(Kind::Info, msg);
}

/// Print a warning line (`warn  msg`) to stderr.
pub fn warn(msg: &str) {
    emit(Kind::Warn, msg);
}

/// A warning line (`warn  msg`) exactly as [`warn`] prints it, without the
/// trailing newline, for output that goes through an injected writer.
///
/// # Arguments
///
/// * `msg` - The message text (never styled)
pub fn warn_line(msg: &str) -> String {
    line(Kind::Warn, msg, color::colors_enabled(Stream::Stderr))
}

/// Print an error line (`error msg`) to stderr.
pub fn error(msg: &str) {
    emit(Kind::Error, msg);
}

/// `text` dimmed, for inline use in a stderr message.
pub fn dim(text: &str) -> String {
    color::paint_stderr(text, Color::Dim)
}

/// `text` in bold, for inline use in a stderr message.
pub fn bold(text: &str) -> String {
    color::paint_stderr(text, Color::Bold)
}

/// `text` in yellow, for inline use in a stderr message (e.g. a prompt).
pub fn yellow(text: &str) -> String {
    color::paint_stderr(text, Color::Yellow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_lines_keep_their_prefixes_aligned() {
        // Without styling, the text is exactly what scripts and logs see.
        assert_eq!(line(Kind::Success, "done", false), "  ✓  done");
        assert_eq!(line(Kind::Info, "note", false), "info  note");
        assert_eq!(line(Kind::Warn, "careful", false), "warn  careful");
        assert_eq!(line(Kind::Error, "failed", false), "error failed");
        // The word prefixes line up: their messages start at column 6.
        for kind in [Kind::Info, Kind::Warn, Kind::Error] {
            let rendered = line(kind, "X", false);
            assert_eq!(rendered.chars().position(|c| c == 'X'), Some(6), "{kind:?}");
        }
    }

    #[test]
    fn styled_lines_color_only_the_prefix() {
        assert_eq!(
            line(Kind::Success, "done", true),
            "  \x1b[32m✓\x1b[0m  done"
        );
        assert_eq!(line(Kind::Info, "note", true), "\x1b[34minfo\x1b[0m  note");
        assert_eq!(
            line(Kind::Warn, "careful", true),
            "\x1b[33mwarn\x1b[0m  careful"
        );
        assert_eq!(
            line(Kind::Error, "failed", true),
            "\x1b[31merror\x1b[0m failed"
        );
    }

    #[test]
    fn warn_line_keeps_the_message_and_prefix() {
        let rendered = warn_line("careful");
        assert!(rendered.contains("warn"), "{rendered:?}");
        assert!(rendered.ends_with("  careful"), "{rendered:?}");
    }

    /// Set in the child process of the test below.
    const CHILD: &str = "APVM_TEST_PRINT_LINE_CHILD";

    #[test]
    fn a_line_to_a_closed_stderr_is_ignored_only_when_best_effort() {
        // In a child process of its own: stderr and the switch are the
        // whole process's.
        if std::env::var_os(CHILD).is_some() {
            let print = || std::panic::catch_unwind(|| print_line("lost")).is_ok();
            assert!(!print(), "text mode notices the closed stream");
            set_best_effort();
            assert!(print(), "--json goes on");
            return;
        }
        let (reader, writer) = io::pipe().expect("a pipe");
        drop(reader);
        let name = "status::tests::a_line_to_a_closed_stderr_is_ignored_only_when_best_effort";
        let child = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            // `--nocapture`: else the harness, not stderr, takes the line.
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .stderr(writer)
            .output()
            .expect("run the child");
        let out = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{out}");
        assert!(out.contains("1 passed"), "the child ran no test: {out}");
    }

    #[test]
    fn plain_lines_never_contain_escape_codes() {
        for kind in [Kind::Success, Kind::Info, Kind::Warn, Kind::Error] {
            assert!(!line(kind, "msg", false).contains('\x1b'), "{kind:?}");
        }
    }
}

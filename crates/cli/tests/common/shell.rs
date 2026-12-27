//! A shell with a [`Terminal`] of its own, as in a terminal window: for what
//! apvm does with the keys that stop or interrupt a command, and how it
//! leaves the terminal to the shell.
//!
//! Such a shell must lead a session that the terminal belongs to, which only
//! the process itself can arrange. So the test binary starts itself again,
//! and that process becomes the shell ([`become_shell`]).

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};

use rustix::process::{ioctl_tiocsctty, setsid};

use super::terminal::Terminal;
use super::{APVM, Sandbox, spawn_retrying_busy};

/// What the shell shows when it waits for a command.
pub const PROMPT: &str = "ready> ";

/// In the process that becomes a shell, its path.
const SHELL: &str = "APVM_TEST_SHELL";

/// A running shell. `$APVM` is the apvm to test. Killed on drop.
pub struct Shell {
    /// The shell's terminal.
    terminal: Terminal,
    /// The shell.
    child: Child,
    /// All that was shown.
    shown: String,
    /// How much of `shown` was returned already.
    seen: usize,
}

impl Shell {
    /// The shell `name` in `sandbox`, waiting for a command. `None`, with a
    /// message, on a machine without it.
    ///
    /// # Arguments
    ///
    /// * `sandbox` - Its home, folder and environment
    /// * `name` - `bash` or `sh`
    /// * `become_shell_test` - The name of the calling binary's test that is
    ///   nothing but [`become_shell`]
    pub fn start(sandbox: &Sandbox, name: &str, become_shell_test: &str) -> Option<Self> {
        let Some(program) = ["/bin", "/usr/bin"]
            .map(|folder| Path::new(folder).join(name))
            .into_iter()
            .find(|program| program.exists())
        else {
            eprintln!("skipped: this machine has no {name}");
            return None;
        };
        let terminal = Terminal::with(b"");
        let mut command = sandbox.command_for(&std::env::current_exe().expect("this binary"));
        command
            .args(["--exact", become_shell_test])
            .env(SHELL, program)
            .env("APVM", APVM)
            .env("PS1", PROMPT)
            // No escape sequences around what is shown.
            .env("TERM", "dumb")
            .stdin(terminal.slave())
            .stdout(terminal.slave())
            .stderr(terminal.slave());
        let child = spawn_retrying_busy(|| command.spawn()).expect("the shell starts");
        let mut shell = Self {
            terminal,
            child,
            shown: String::new(),
            seen: 0,
        };
        shell.shows(PROMPT);
        Some(shell)
    }

    /// Type `typed`, then wait until `text` is shown. The Enter key is `\r`, which a
    /// terminal in its usual mode makes a line end.
    ///
    /// # Returns
    ///
    /// As [`Shell::shows`].
    #[track_caller]
    pub fn types(&mut self, typed: &str, text: &str) -> String {
        self.terminal.type_now(typed.as_bytes());
        self.shows(text)
    }

    /// Wait until `text` is shown.
    ///
    /// # Returns
    ///
    /// What was shown since the last call, up to the end of `text`.
    ///
    /// # Panics
    ///
    /// When it is not shown within the terminal's limit.
    #[track_caller]
    pub fn shows(&mut self, text: &str) -> String {
        loop {
            let new = &self.shown[self.seen..];
            if let Some(at) = new.find(text) {
                let told = new[..at + text.len()].to_string();
                self.seen += told.len();
                return told;
            }
            match self.terminal.shown_next() {
                Some(more) => self.shown.push_str(&more),
                None => panic!("never shown: {text:?}, only:\n{}", self.shown),
            }
        }
    }

    /// All that was shown so far.
    pub fn all_shown(&self) -> &str {
        &self.shown
    }
}

impl Drop for Shell {
    /// Kill the shell; what still runs in its terminal gets a SIGHUP.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The body of the test that [`Shell::start`] runs in a process of its own:
/// become that shell, with stdin as its terminal. In a normal run of the
/// tests it does nothing.
pub fn become_shell() {
    let Some(shell) = std::env::var_os(SHELL) else {
        return;
    };
    setsid().expect("a session");
    ioctl_tiocsctty(std::io::stdin()).expect("its terminal");
    let mut command = Command::new(&shell);
    if Path::new(&shell).ends_with("bash") {
        command.args(["--noprofile", "--norc"]);
    }
    let error = command.arg("-i").env_remove(SHELL).exec();
    panic!("{}: {error}", shell.display());
}

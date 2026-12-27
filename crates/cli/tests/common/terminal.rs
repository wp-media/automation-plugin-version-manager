//! A terminal for tests of what apvm asks: a pseudo-terminal pair, whose
//! master the test types on and reads, and whose slave is apvm's terminal.
//!
//! Written for Linux and macOS, which differ in what they do without an open
//! slave: macOS blocks both a write to the master and a read of it, and
//! drops what nobody read yet when the last slave closes (`ptcwrite`,
//! `ptcread` and `ptsclose` of XNU's `bsd/kern/tty_dev.c`). So a [`Terminal`]
//! opens the slave before it types and keeps it open. What was shown then has
//! no end of file: [`Terminal::told`] writes a last line of its own instead.
//!
//! Nothing here waits longer than [`LIMIT`]: a test that would hang fails, and
//! says what it waited for.

use std::fs::File;
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{Mode, OFlags};
use rustix::io::{FdFlags, fcntl_setfd, ioctl_fionread};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Action, LocalModes, tcflow, tcgetattr};

use super::spawn_retrying_busy;

/// The longest wait for one run of apvm, or for the terminal: far more than
/// either takes on a busy machine.
const LIMIT: Duration = Duration::from_secs(60);

/// How long what a killed apvm left behind is read, for the failure message.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// The line [`Terminal::told`] writes after all that was shown.
const END: &str = "--- the test read up to here ---";

/// A terminal on which something was typed already (see the module docs).
pub struct Terminal {
    /// The side apvm gets, held open for as long as this terminal is used.
    slave: File,
    /// The side the test types on.
    master: File,
    /// What the terminal shows, the echo of what was typed included.
    shown: Receiver<Vec<u8>>,
    /// The longest wait: [`LIMIT`], but for the tests of this very limit.
    limit: Duration,
}

/// Which of a program's streams are the [`Terminal`] it is started on. Another
/// one is `/dev/null` (stdin) or a pipe (as good as a file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Streams {
    pub stdin: bool,
    pub stdout: bool,
    pub stderr: bool,
}

impl Streams {
    /// A command typed at the terminal, nothing redirected.
    pub const ALL: Self = Self {
        stdin: true,
        stdout: true,
        stderr: true,
    };

    /// Every way to redirect at least one of the three.
    pub fn redirected() -> impl Iterator<Item = Self> {
        (0..7).map(|kept| Self {
            stdin: kept & 1 != 0,
            stdout: kept & 2 != 0,
            stderr: kept & 4 != 0,
        })
    }
}

impl Terminal {
    /// A new terminal on which `typed` was typed: a line per answer.
    ///
    /// # Panics
    ///
    /// When there is none that takes it within [`LIMIT`].
    pub fn with(typed: &[u8]) -> Self {
        let typed = typed.to_vec();
        let (done, opened) = channel();
        // Apart, as opening a terminal and typing on it can block.
        thread::spawn(move || done.send(open_and_type(&typed)));
        let (master, slave) = opened
            .recv_timeout(LIMIT)
            .unwrap_or_else(|e| panic!("no terminal to type on after {LIMIT:?}: {e}"));
        Self {
            slave,
            shown: read_apart(master.try_clone().expect("the terminal")),
            master,
            limit: LIMIT,
        }
    }

    /// This terminal, but `typed` is typed on it once it no longer shows what
    /// is typed: the answer to a hidden question, which drops what was typed
    /// before it. Never typed if that does not happen within [`LIMIT`].
    pub fn then_unseen(self, typed: &[u8]) -> Self {
        let slave = self.slave.try_clone().expect("the terminal");
        let mut master = self.master.try_clone().expect("the terminal");
        let typed = typed.to_vec();
        let deadline = Instant::now() + LIMIT;
        thread::spawn(move || {
            let echoes = || {
                let modes = tcgetattr(&slave).expect("the terminal's modes");
                modes.local_modes.contains(LocalModes::ECHO)
            };
            while echoes() {
                if Instant::now() >= deadline {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            master.write_all(&typed).expect("typed");
        });
        self
    }

    /// This terminal, but `typed` is typed on it once it shows `question`: the
    /// answer to a question that drops what was typed before it.
    pub fn then_at(self, question: &str, typed: &[u8]) -> Self {
        let mut master = self.master.try_clone().expect("the terminal");
        let (question, typed) = (question.to_string(), typed.to_vec());
        let (send, shown) = channel();
        let source = self.shown;
        thread::spawn(move || {
            let mut seen = Vec::new();
            let mut is_asked = false;
            for more in source {
                seen.extend_from_slice(&more);
                if !is_asked && lossy(&seen).contains(&question) {
                    is_asked = true;
                    master.write_all(&typed).expect("typed");
                }
                if send.send(more).is_err() {
                    break;
                }
            }
        });
        Self { shown, ..self }
    }

    /// Type `typed` now.
    pub fn type_now(&self, typed: &[u8]) {
        (&self.master).write_all(typed).expect("typed");
    }

    /// The side a program gets, as its stdin, stdout or stderr.
    pub fn slave(&self) -> Stdio {
        self.slave.try_clone().expect("the terminal").into()
    }

    /// What is shown next, or `None` when nothing is within the limit. Not
    /// for a terminal that shows characters of several bytes.
    pub fn shown_next(&self) -> Option<String> {
        let more = self.shown.recv_timeout(self.limit).ok()?;
        Some(lossy(&more))
    }

    /// The terminal's mode, to compare: whether it shows what is typed, and
    /// what each key does.
    pub fn mode(&self) -> String {
        format!("{:?}", tcgetattr(&self.slave).expect("the terminal's mode"))
    }

    /// How many bytes were typed that no program has read, up to the last
    /// whole line.
    pub fn unread(&self) -> u64 {
        ioctl_fionread(&self.slave).expect("the terminal's input")
    }

    /// This terminal, but nothing waits longer than `limit`.
    pub fn waiting_at_most(self, limit: Duration) -> Self {
        Self { limit, ..self }
    }

    /// This terminal, but its output is stopped and stays so, as by Ctrl-S.
    ///
    /// Asked of the slave, which stops at once: a Ctrl-S typed on the master
    /// can take effect after what is written next (macOS: `tcflow` is the
    /// `TIOCSTOP` of XNU's `bsd/kern/tty.c`, and `ptcread` then gives nothing).
    pub fn stopped(self) -> Self {
        tcflow(&self.slave, Action::OOff).expect("a stopped output");
        self
    }

    /// Run `command` (apvm, its arguments set) with this terminal as stdin and
    /// its stdout read.
    ///
    /// # Arguments
    ///
    /// * `command` - What to run
    /// * `shown` - Whether stderr is this terminal too, or else a pipe (as
    ///   good as a file, or `/dev/null`)
    ///
    /// # Returns, Panics
    ///
    /// As [`Self::run_on`].
    pub fn run(&self, command: Command, shown: bool) -> Output {
        let streams = Streams {
            stdout: false,
            stderr: shown,
            ..Streams::ALL
        };
        self.run_on(command, streams)
    }

    /// Run `command` (apvm, its arguments set) on this terminal.
    ///
    /// # Arguments
    ///
    /// * `command` - What to run
    /// * `streams` - Which of its streams are this terminal
    ///
    /// # Returns
    ///
    /// Its status and output, without what went to the terminal
    /// ([`Terminal::told`]).
    ///
    /// # Panics
    ///
    /// When it still runs at the limit: it is killed first.
    pub fn run_on(&self, mut command: Command, streams: Streams) -> Output {
        let stream = |is_this: bool, other: fn() -> Stdio| {
            if is_this { self.slave() } else { other() }
        };
        command
            .stdin(stream(streams.stdin, Stdio::null))
            .stdout(stream(streams.stdout, Stdio::piped))
            .stderr(stream(streams.stderr, Stdio::piped));
        let mut child = spawn_retrying_busy(|| command.spawn()).expect("apvm starts");
        let deadline = Instant::now() + self.limit;
        let stdout = child.stdout.take().map(read_apart);
        let stderr = child.stderr.take().map(read_apart);
        let status = exit_by(&mut child, deadline);
        let rest = deadline.max(Instant::now() + LAST_WORDS);
        let (stdout, stderr) = (all_by(stdout, rest), all_by(stderr, rest));
        if let (Some(status), Ok(stdout), Ok(stderr)) = (status, &stdout, &stderr) {
            return Output {
                status,
                stdout: stdout.clone(),
                stderr: stderr.clone(),
            };
        }
        let what = match status {
            None => "did not end, so it was killed",
            Some(_) => "ended, but not what it started, which holds its output",
        };
        let said = |out: Result<Vec<u8>, Vec<u8>>| lossy(&out.unwrap_or_else(|part| part));
        panic!(
            "waited {:?} for {command:?}: it {what}\n--- stdout ---\n{}\n--- stderr ---\n{}\n\
             --- terminal ---\n{}",
            self.limit,
            said(stdout),
            said(stderr),
            self.read_for(LAST_WORDS).unwrap_or_else(|part| part),
        );
    }

    /// All that was shown since the last call, the echo of what was typed
    /// included. Lines end with `\r\n`, as a terminal's do.
    ///
    /// # Panics
    ///
    /// When the terminal does not show, before the limit, the last line
    /// written to it here.
    pub fn told(&self) -> String {
        self.read_for(self.limit).unwrap_or_else(|part| {
            panic!(
                "waited {:?} for the terminal to show what was written to it; it showed:\n{part}",
                self.limit
            )
        })
    }

    /// [`Terminal::told`], with its own `limit`.
    ///
    /// # Errors
    ///
    /// What was shown until then, when [`END`] is not by the limit.
    fn read_for(&self, limit: Duration) -> Result<String, String> {
        let mut slave = self.slave.try_clone().expect("the terminal");
        // Apart, as this blocks on a terminal that shows nothing.
        thread::spawn(move || slave.write_all(END.as_bytes()));
        let deadline = Instant::now() + limit;
        let mut shown = Vec::new();
        loop {
            let text = lossy(&shown);
            if let Some((told, _)) = text.split_once(END) {
                return Ok(told.to_string());
            }
            match self.shown.recv_timeout(until(deadline)) {
                Ok(more) => shown.extend(more),
                Err(_) => return Err(text),
            }
        }
    }
}

/// Open a pair and type `typed` on it: the master, and its slave.
fn open_and_type(typed: &[u8]) -> (File, File) {
    // `NOCTTY`: never the controlling terminal of the tests.
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pseudo-terminal");
    // Not a flag of `openpt` on macOS.
    fcntl_setfd(&master, FdFlags::CLOEXEC).expect("close-on-exec");
    grantpt(&master).expect("access to the slave");
    unlockpt(&master).expect("an unlocked slave");
    let name = ptsname(&master, Vec::new()).expect("the slave's name");
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let slave = rustix::fs::open(name, flags, Mode::empty()).expect("the slave");
    let mut master = File::from(master);
    master.write_all(typed).expect("typed");
    (master, slave.into())
}

/// What a thread of its own reads from `source`, as it comes, until its end
/// (which Linux reports as an error on the master of a closed terminal).
fn read_apart(mut source: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (send, chunks) = channel();
    thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(length @ 1..) = source.read(&mut buffer) {
            if send.send(buffer[..length].to_vec()).is_err() {
                break;
            }
        }
    });
    chunks
}

/// All `chunks` up to their end; none without a source.
///
/// # Errors
///
/// Those that came until `deadline`, when the end did not.
fn all_by(chunks: Option<Receiver<Vec<u8>>>, deadline: Instant) -> Result<Vec<u8>, Vec<u8>> {
    let mut all = Vec::new();
    let Some(chunks) = chunks else { return Ok(all) };
    loop {
        match chunks.recv_timeout(until(deadline)) {
            Ok(more) => all.extend(more),
            Err(RecvTimeoutError::Disconnected) => return Ok(all),
            Err(RecvTimeoutError::Timeout) => return Err(all),
        }
    }
}

/// The status `child` exits with, or `None` when it still runs at `deadline`:
/// it is then killed.
fn exit_by(child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    loop {
        if let Some(status) = child.try_wait().expect("apvm's status") {
            return Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().expect("apvm killed");
            child.wait().expect("apvm's end");
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// The time left until `deadline`.
fn until(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// `bytes` as text.
fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

//! A container that lives as long as apvm holds its stdin.
//!
//! Its first process reads stdin and ends with it. The pipe closes when apvm
//! lets go of it, is stopped or is killed, so no clean-up has to run for the
//! container to be gone: the engine removes it (`--rm`), with its volumes.
//!
//! ```text
//! start ── the process printed its word ──▶ held ── finish, drop ──▶ gone
//!   └─ it ended, or took too long ─▶ Error::Start   └─ ended by itself ─┘
//! ```
//!
//! `run` creates the container, then starts it. Its program stopped in
//! between leaves a container that nobody starts or removes, or one that runs
//! on for good (both seen in tests). So nothing stops it while it starts:
//!
//! - A start that is given up goes on in the background until the container
//!   runs, and only then its stdin closes: Docker under load can miss an end
//!   of stdin that comes before the start, and the container then never sees
//!   it.
//! - A Ctrl-C does not reach it (`shield_from_interrupt`), and Node.js's
//!   `process.exit()` does not kill it (it is in no
//!   [`ProcessScope`](apvm_process::ProcessScope)).
//! - It outlives an apvm that ends meanwhile, and ends by itself. Two things
//!   can remain then, as nobody is left to act: the program, if the engine
//!   hangs, until that answers or stops; and on a busy Docker a container that
//!   missed the end of stdin. So a container's command needs a time limit of
//!   its own.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use apvm_process::Running;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::shown::Shown;

/// The label of every container apvm starts. It does not make one apvm's: an
/// image that somebody made of such a container hands it on. See `purpose_of`.
pub const LABEL: &str = "dev.apvm.container=1";

/// The purpose of a container that a build runs in.
pub(crate) const BUILD: &str = "build";

/// The purpose of a container that an image is made in.
pub(crate) const IMAGE: &str = "image";

/// How long [`Held::finish`] waits for the container's end.
const FINISH_LIMIT: Duration = Duration::from_secs(10);

/// How long a start that was given up may take to undo itself while apvm goes
/// on. A busy engine needs more than [`FINISH_LIMIT`]; nobody waits for it.
const UNDO_LIMIT: Duration = Duration::from_secs(60);

/// How long [`Held::remove`] waits for an engine to come back before it asks
/// again.
const REMOVE_PAUSE: Duration = Duration::from_millis(500);

/// How often [`undo`] looks.
const UNDO_PAUSE: Duration = Duration::from_millis(20);

/// How long output is still read after the engine's program ended: something
/// it left behind may hold the pipe open.
const SETTLE: Duration = Duration::from_secs(2);

/// How much is read at once.
const PIECE: usize = 4 * 1024;

/// How much is kept of a line, and of the engine's messages.
const KEPT: usize = 16 * 1024;

/// How a container's first process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// Its exit status; `None` if it is not known.
    pub code: Option<i32>,
    /// The last line it printed that is not blank.
    pub last_line: Shown,
}

/// A running container. Dropped, it ends: the engine's program is killed and
/// the container's stdin closes.
#[derive(Debug)]
pub struct Held {
    /// The engine's `run`. First, so that it is killed before its pipes close
    /// (see [`apvm_process::spawn`]).
    running: Running,
    /// What keeps the container alive.
    stdin: Option<ChildStdin>,
    /// What `run` prints.
    printed: Printed,
    /// How it ended, once it did; within, its exit status if known.
    ended: Option<Option<i32>>,
    /// The engine it runs in.
    engine: Engine,
    /// Its name.
    name: String,
}

impl Held {
    /// Starts a container and waits until its first process is ready.
    ///
    /// It gets a name of its own, [`LABEL`], no more rights than others even
    /// if the engine's settings say so (`--privileged=false`), and is removed
    /// with its volumes when it ends. Its image must be there: nothing is
    /// downloaded.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `purpose` - What it is for, a part of its name: `build` gives
    ///   `apvm-build-<process id>-<random>`. What a crash leaves is found
    ///   later only for `build` and `image`
    /// * `args` - The other options of `run`, the image, and the command,
    ///   which must end when its stdin does, and after some time even if not
    ///   (see the module's documentation)
    /// * `ready` - The line the command prints when it is ready
    /// * `wait` - How long that may take
    ///
    /// # Errors
    ///
    /// [`Error::Start`] when the engine refuses, or the command ends or stays
    /// silent instead.
    ///
    /// One that took too long gets 10 s more to be ready and end; then the
    /// engine's program is killed, as its engine hangs.
    ///
    /// When the future is dropped, that happens in the background, within
    /// 60 s. A runtime that shuts down waits for it as for any blocking task.
    pub async fn start(
        engine: &Engine,
        purpose: &str,
        args: &[String],
        ready: &str,
        wait: Duration,
    ) -> Result<Self> {
        let failed = |detail| Error::Start {
            engine: engine.kind(),
            detail,
        };
        let name = unique_name(purpose);
        let ours = ["-i", "--rm", "--pull=never", "--privileged=false"];
        let ours = [&ours[..], &["--name", &name, "--label", LABEL]].concat();
        let mut command = engine.run(ours.into_iter().chain(args.iter().map(String::as_str)));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        shield_from_interrupt(&mut command);
        let (pipes, mut running) =
            apvm_process::spawn(&mut command).map_err(|e| failed(Shown::text(&e.to_string())))?;
        running.leave_scope();
        let mut starting = Starting(Some(Self {
            running,
            stdin: pipes.stdin,
            printed: Printed::new(pipes.stdout, pipes.stderr, ready),
            ended: None,
            engine: engine.clone(),
            name,
        }));
        if let Some(held) = &mut starting.0 {
            held.ready_within(wait).await.map_err(failed)?;
        }
        // Always there: nothing else but its drop takes it
        starting
            .0
            .take()
            .ok_or_else(|| failed(Shown::text("given up")))
    }

    /// Its name, for the engine's other commands.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// A command that runs `command` in the container, to be run with a
    /// function of `apvm-process`. Killing it does not stop what it runs in
    /// there: only the container's end does.
    ///
    /// # Arguments
    ///
    /// * `options` - Options of the engine's `exec`: `-i` to feed it, the
    ///   user, the folder
    /// * `command` - The program and its arguments
    #[must_use]
    pub fn exec(&self, options: &[&str], command: &[&str]) -> Command {
        let mut exec = self.engine.command();
        exec.arg("exec").args(options).arg(&self.name).args(command);
        exec
    }

    /// Waits for the container to end by itself. Asked again, it gives the
    /// same answer; given up, it loses nothing.
    ///
    /// # Arguments
    ///
    /// * `wait` - How long
    ///
    /// # Returns
    ///
    /// How it ended; `None` if it still runs.
    pub async fn ended(&mut self, wait: Duration) -> Option<Exit> {
        // Too late or not: what matters is whether it ended
        let _ = timeout(wait, self.end()).await;
        let code = self.ended?;
        self.settle().await;
        Some(Exit {
            code,
            last_line: self.printed.last_line(),
        })
    }

    /// As [`Self::ended`], but a line that its first process prints after it was
    /// ready is its end too: the engine may need long to remove the container,
    /// and tells the exit status only then.
    ///
    /// # Arguments
    ///
    /// * `wait` - How long
    ///
    /// # Returns
    ///
    /// How it ended, with the status only if the engine told it already.
    pub async fn said_or_ended(&mut self, wait: Duration) -> Option<Exit> {
        let last = async {
            while self.ended.is_none() && !self.printed.said_more {
                self.next().await;
            }
        };
        let _ = timeout(wait, last).await;
        if self.ended.is_some() {
            return self.ended(Duration::ZERO).await;
        }
        self.printed.said_more.then(|| Exit {
            code: None,
            last_line: self.printed.last_line(),
        })
    }

    /// Removes the container by force, by its name: for one whose `run` ended
    /// although it may still be there. Docker with `live-restore` keeps its
    /// containers when it is started anew, and nobody holds them any more.
    ///
    /// Best effort, at most 10 s, in which an engine may come back.
    pub async fn remove(&self) {
        let removed = async {
            loop {
                let mut remove = self.engine.command();
                remove.args(["rm", "-f", "-v", &self.name]);
                let tail = apvm_process::output_tail(&mut remove, KEPT).await;
                let away = tail.is_ok_and(|tail| {
                    let said = String::from_utf8_lossy(&tail.output.stderr).to_lowercase();
                    !tail.output.status.success() && said.contains("connect")
                });
                if !away {
                    return;
                }
                tokio::time::sleep(REMOVE_PAUSE).await;
            }
        };
        let _ = timeout(FINISH_LIMIT, removed).await;
    }

    /// Ends the container and waits until it is gone, at most 10 s.
    pub async fn finish(mut self) {
        self.stdin = None;
        let _ = timeout(FINISH_LIMIT, self.end()).await;
    }

    /// Gives a container that is not ready in time a little more, as its stdin
    /// is best closed when it runs ([`undo`]), and ends it. What takes longer
    /// is killed, and nobody waits for that.
    async fn end_a_late_one(&mut self) {
        let end = async {
            self.is_ready().await;
            self.stdin = None;
            self.end().await;
        };
        if timeout(FINISH_LIMIT, end).await.is_err() {
            self.running.kill();
            self.stdin = None;
            self.ended = Some(None);
        }
    }

    /// Waits until it is ready.
    ///
    /// # Arguments
    ///
    /// * `wait` - How long that may take
    ///
    /// # Errors
    ///
    /// Why it is not.
    async fn ready_within(&mut self, wait: Duration) -> std::result::Result<(), Shown> {
        match timeout(wait, self.is_ready()).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(self.why_it_ended()),
            Err(_) => {
                self.end_a_late_one().await;
                let late = format!("it was not ready within {} s", wait.as_secs());
                let said = [late.as_bytes(), &self.printed.messages].join(&b'\n');
                Err(Shown::text(&String::from_utf8_lossy(&said)))
            }
        }
    }

    /// Waits until the first process printed its word.
    ///
    /// # Returns
    ///
    /// `false` if it ended without it.
    async fn is_ready(&mut self) -> bool {
        while !self.printed.ready && self.ended.is_none() {
            self.next().await;
        }
        if !self.printed.ready {
            self.settle().await;
        }
        self.printed.ready
    }

    /// Waits until the engine's program ended.
    async fn end(&mut self) {
        while self.ended.is_none() {
            self.next().await;
        }
    }

    /// Reads what is left of the output of a program that ended.
    async fn settle(&mut self) {
        let rest = async {
            while self.printed.is_open() {
                self.printed.read().await;
            }
        };
        let _ = timeout(SETTLE, rest).await;
    }

    /// Waits for the next thing to happen: output, which must be read or the
    /// container would block one day, or the end. Loses nothing when dropped.
    async fn next(&mut self) {
        tokio::select! {
            () = self.printed.read(), if self.printed.is_open() => {}
            ended = self.running.wait() => {
                self.ended = Some(ended.ok().and_then(|status| status.code()));
            }
        }
    }

    /// Why it ended before it was ready: the engine's messages, else the last
    /// line of its first process, else its exit status.
    fn why_it_ended(&self) -> Shown {
        let messages = Shown::text(&String::from_utf8_lossy(&self.printed.messages));
        [messages, self.printed.last_line()]
            .into_iter()
            .find(|said| !said.as_str().is_empty())
            .unwrap_or_else(|| {
                let code = self.ended.flatten();
                let code = code.map_or("unknown".to_string(), |code| code.to_string());
                Shown::text(&format!("it ended at once (exit status {code})"))
            })
    }
}

/// A container that is not ready yet. Dropped, it is let go of but not
/// killed ([`undo`]).
struct Starting(Option<Held>);

impl Drop for Starting {
    /// A blocking task, as only that outlives the end of the caller's work in
    /// a runtime: a task of its own would be dropped, and the program killed.
    /// Without a runtime it is killed at once.
    fn drop(&mut self) {
        if let Some(held) = self.0.take()
            && held.ended.is_none()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || undo(held, UNDO_LIMIT));
        }
    }
}

/// Ends a container that nobody waits for any more: waits until it runs, lets
/// go of its stdin, and waits until the engine's program has removed it.
///
/// Blocks, and needs no runtime. An apvm that ends meanwhile ends only this
/// waiting: the program goes on by itself.
///
/// # Arguments
///
/// * `held` - The container
/// * `limit` - When the program is killed
fn undo(mut held: Held, limit: Duration) {
    let given_up = std::time::Instant::now() + limit;
    let started = held.printed.read_on();
    // Also when it ended instead, or its output cannot be read
    let _ = started.recv_timeout(limit);
    held.stdin = None;
    while matches!(held.running.try_wait(), Ok(None)) && std::time::Instant::now() < given_up {
        std::thread::sleep(UNDO_PAUSE);
    }
}

/// What the engine's `run` prints: the container's stdout as lines, of which
/// only the last one is kept, and the end of the messages.
#[derive(Debug)]
struct Printed {
    /// The container's stdout, until it ends.
    stdout: Option<ChildStdout>,
    /// The engine's and the container's messages, until they end.
    stderr: Option<ChildStderr>,
    /// The line that says it is ready.
    word: String,
    /// Whether that line was printed.
    ready: bool,
    /// Whether another line came after it.
    said_more: bool,
    /// The last whole line that is not blank.
    line: Vec<u8>,
    /// What came after it.
    partial: Vec<u8>,
    /// The end of stderr.
    messages: Vec<u8>,
}

impl Printed {
    /// Nothing read yet.
    ///
    /// # Arguments
    ///
    /// * `stdout`, `stderr` - The program's pipes
    /// * `word` - The line that says it is ready
    fn new(stdout: Option<ChildStdout>, stderr: Option<ChildStderr>, word: &str) -> Self {
        Self {
            stdout,
            stderr,
            word: word.to_string(),
            ready: false,
            said_more: false,
            line: Vec::new(),
            partial: Vec::new(),
            messages: Vec::new(),
        }
    }

    /// Whether more may come.
    fn is_open(&self) -> bool {
        self.stdout.is_some() || self.stderr.is_some()
    }

    /// Waits for the next piece of either stream; forever if both ended.
    /// Loses nothing when dropped.
    async fn read(&mut self) {
        // On the heap: every future above carries what this one holds, and
        // threads with a small stack (Windows, Node's workers) run them
        let (mut out, mut err) = (vec![0; PIECE], vec![0; PIECE]);
        tokio::select! {
            read = next_piece(&mut self.stdout, &mut out) => self.take(&out[..read]),
            read = next_piece(&mut self.stderr, &mut err) => {
                self.messages.extend(&err[..read]);
                let excess = self.messages.len().saturating_sub(KEPT);
                self.messages.drain(..excess);
            }
        }
    }

    /// Reads on in a thread, without a runtime, until stdout ends: that is
    /// when the container does, or the engine's program is killed.
    ///
    /// # Returns
    ///
    /// Gets a message, or loses its sender, when the first process printed its
    /// word or stdout ended.
    fn read_on(&mut self) -> mpsc::Receiver<()> {
        let (tell, told) = mpsc::channel();
        let mut lines = Self::new(None, None, &self.word);
        lines.ready = self.ready;
        lines.partial = std::mem::take(&mut self.partial);
        if let Some(mut next) = self.stdout.take().and_then(blocking) {
            let read = move || {
                let mut piece = [0; PIECE];
                while let read @ 1.. = next(&mut piece) {
                    lines.take(&piece[..read]);
                    if lines.ready {
                        // Nobody may be listening any more
                        let _ = tell.send(());
                    }
                }
            };
            // Without the thread its sender is gone: nothing is waited for
            let _ = std::thread::Builder::new().spawn(read);
        }
        told
    }

    /// Takes a piece of stdout.
    fn take(&mut self, piece: &[u8]) {
        for &byte in piece {
            if byte == b'\n' {
                self.end_line();
            } else if self.partial.len() < KEPT {
                self.partial.push(byte);
            }
        }
    }

    /// Ends the current line.
    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.partial);
        let text = line.trim_ascii();
        self.said_more |= self.ready && !text.is_empty();
        self.ready |= text == self.word.as_bytes();
        if !text.is_empty() {
            self.line = line;
        }
    }

    /// The last line that is not blank, whole or not.
    fn last_line(&self) -> Shown {
        let partial = Shown::line(&String::from_utf8_lossy(&self.partial));
        if partial.as_str().is_empty() {
            Shown::line(&String::from_utf8_lossy(&self.line))
        } else {
            partial
        }
    }
}

/// A way to read a child's stdout in a thread that is no part of a runtime.
///
/// # Arguments
///
/// * `stdout` - The child's stdout
///
/// # Returns
///
/// Reads the next piece and tells its size: 0 at the end. `None` if the system
/// refuses.
#[cfg(unix)]
fn blocking(stdout: ChildStdout) -> Option<impl FnMut(&mut [u8]) -> usize + Send + 'static> {
    use std::io::Read;

    let mut stdout = std::fs::File::from(stdout.into_owned_fd().ok()?);
    Some(move |piece: &mut [u8]| stdout.read(piece).unwrap_or(0))
}

/// See the variant for Unix. Here tokio reads a pipe in a thread of its own,
/// and one such read may be under way: what it gets would be lost with the
/// [`ChildStdout`], even the word that says the container is ready.
#[cfg(windows)]
fn blocking(stdout: ChildStdout) -> Option<impl FnMut(&mut [u8]) -> usize + Send + 'static> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    Some(through_runtime(runtime, stdout))
}

/// Reads a stream that tokio reads in threads of its own, from any thread. It
/// needs no part of the runtime that drives time or sockets, and tells the end
/// when the runtime is gone.
///
/// # Arguments
///
/// * `runtime` - The runtime
/// * `stream` - The stream
///
/// # Returns
///
/// As `blocking`.
#[cfg(any(windows, test))]
fn through_runtime(
    runtime: tokio::runtime::Handle,
    mut stream: impl AsyncRead + Unpin + Send + 'static,
) -> impl FnMut(&mut [u8]) -> usize + Send + 'static {
    move |piece: &mut [u8]| runtime.block_on(stream.read(piece)).unwrap_or(0)
}

/// Reads the next piece of a stream, and lets go of one that ended or cannot
/// be read. Loses nothing when dropped.
///
/// # Arguments
///
/// * `stream` - The stream; `None` once it ended: then this waits forever
/// * `piece` - Where the bytes go
///
/// # Returns
///
/// How many bytes came: 0 at the end.
async fn next_piece(stream: &mut Option<impl AsyncRead + Unpin>, piece: &mut [u8]) -> usize {
    let Some(open) = stream else {
        return std::future::pending().await;
    };
    let read = open.read(piece).await.unwrap_or(0);
    if read == 0 {
        *stream = None;
    }
    read
}

/// Keeps a terminal's Ctrl-C from a command: it ends apvm, and the closed pipe
/// then ends the container. A process group of its own is still part of the
/// tree that apvm kills.
///
/// # Arguments
///
/// * `command` - The engine's `run`
pub(crate) fn shield_from_interrupt(command: &mut Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        /// `CREATE_NEW_PROCESS_GROUP`: also turns Ctrl-C off for it.
        const NEW_GROUP: u32 = 0x0000_0200;
        command.creation_flags(NEW_GROUP);
    }
}

/// A name no other container has: `apvm-<purpose>-<process id>-<8 random
/// hexadecimal digits>`.
///
/// # Arguments
///
/// * `purpose` - What the container is for
fn unique_name(purpose: &str) -> String {
    format!("apvm-{purpose}-{}-{:08x}", std::process::id(), random_u32())
}

/// Whose a container with [`LABEL`] is, by its name: the one rule for what
/// apvm may remove. A container of the user's can have the label
/// (`docker commit` of apvm's, then `docker run`), but not such a name.
///
/// # Arguments
///
/// * `name` - The container's name
///
/// # Returns
///
/// [`BUILD`] or [`IMAGE`]; `None` if [`unique_name`] did not make the name for
/// one of them.
pub(crate) fn purpose_of(name: &str) -> Option<&'static str> {
    let (rest, random) = name.strip_prefix("apvm-")?.rsplit_once('-')?;
    let (purpose, process) = rest.rsplit_once('-')?;
    let is_random = random.len() == 8 && random.bytes().all(is_hex);
    let is_process = !process.is_empty() && process.bytes().all(|b| b.is_ascii_digit());
    let known = [BUILD, IMAGE].into_iter().find(|known| *known == purpose);
    known.filter(|_| is_random && is_process)
}

/// Whether `b` is a hexadecimal digit as apvm and the engines write them.
pub(crate) const fn is_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

/// 32 random bits: a fresh [`RandomState`], keyed from the system's random
/// source, over a counter, the clock and the process id. As `apvm-sites`
/// makes its nonces.
fn random_u32() -> u32 {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(CALLS.fetch_add(1, Ordering::Relaxed));
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    hasher.write_u128(since.map_or(0, |since| since.as_nanos()));
    hasher.write_u32(std::process::id());
    // The upper half: which one does not matter
    (hasher.finish() >> 32) as u32
}

#[cfg(all(test, unix))]
mod tests;

//! The container one build runs in: sources in, commands, zips out.
//!
//! ```text
//! Engine::start ─▶ put ─▶ exec, once per step ─▶ find, get ─▶ finish
//!                          └ failed ─▶ failure: was it the container's end?
//! ```
//!
//! What runs in there may be hostile. So:
//!
//! - A step is an unprivileged user without any capability, on a read-only
//!   system, with limits. It cannot touch process 1 (`keeper.sh`), which ends
//!   the container. Podman's own settings (`containers.conf`) could undo most
//!   of that, so every one of it is said on the command line (`isolation`).
//! - Nothing of this machine goes in but the tar of [`Container::put`]. Two
//!   things the engine adds by itself, and no option stops it: a proxy's
//!   address, and folders and devices named in `containers.conf`.
//! - All that comes out is somebody else's claim: names, sizes and messages
//!   are bounded and checked here, on this side.
//! - No value is put into a shell's text; all are arguments of their own.
//!
//! The network is open.

use std::fs::File;
use std::io;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::timeout;

use crate::engine::{Engine, Kind, message};
use crate::error::{Error, Result};
use crate::held::{Exit, Held, LABEL};
use crate::shown::Shown;

/// Process 1: holds the container until apvm lets go, time is up or the disk
/// is nearly full. A part of apvm, not of the image.
const KEEPER: &str = include_str!("keeper.sh");

/// What [`KEEPER`] prints when it is ready.
const READY: &str = "ready";

/// How long a container may take to be ready.
const READY_LIMIT: Duration = Duration::from_secs(60);

/// How long [`Container::ended`] waits: process 1 looks once a second.
const END_LIMIT: Duration = Duration::from_secs(3);

/// How long [`Engine::start`] spends on what others left behind.
const LEFTOVERS_LIMIT: Duration = Duration::from_secs(10);

/// How long [`Container::find`] may take.
const FIND_LIMIT: Duration = Duration::from_secs(60);

/// How long [`Container::get`] may take: enough for a zip over a slow line to
/// a remote engine, and an end when a script put a pipe in the zip's place.
const GET_LIMIT: Duration = Duration::from_secs(10 * 60);

/// How much is kept of a list that the engine or the container gives.
const LIST_KEPT: usize = 64 * 1024;

/// The free space on the engine's disk below which a build is stopped.
pub const LEAST_FREE: u64 = 1 << 30;

/// Every `exec` is the steps' user, never root. Podman takes `privileged` from
/// its settings for an `exec` too, whatever the container was started with.
const AS_BUILD_USER: [&str; 3] = ["--privileged=false", "--user", "1000:1000"];

/// The programs of the image, as `--unsetenv-all` drops the image's own.
const IMAGE_PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Makes the `HOME` and `TMPDIR` of the steps, then unpacks the sources.
const UNPACK: &str = "umask 022; mkdir -p /work/home /work/tmp && exec tar -xf - -C /work";

/// When process 1 ends a container that apvm did not end itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// After this time. For an engine that does not notice that apvm is gone:
    /// a remote one whose line is dead.
    pub time: Duration,
    /// With fewer free bytes on the engine's disk.
    pub free: u64,
    /// After this time without the sources ([`Container::put`]). For an engine
    /// that missed, under load, that apvm was gone before the container ran
    /// ([`crate::held`]).
    pub idle: Duration,
}

impl Limits {
    /// The limits of a build: [`LEAST_FREE`], a minute more than its own time
    /// limit, which is to come first (without one, a day), and 10 minutes for
    /// the sources to come.
    ///
    /// # Arguments
    ///
    /// * `build` - The build's time limit
    #[must_use]
    pub fn of(build: Option<Duration>) -> Self {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        const MINUTE: Duration = Duration::from_secs(60);
        Self {
            time: build.map_or(DAY, |limit| limit.saturating_add(MINUTE)),
            free: LEAST_FREE,
            idle: MINUTE * 10,
        }
    }

    /// The arguments of [`KEEPER`]: seconds, KiB, seconds. Seconds stay in
    /// what its arithmetic can add up.
    fn arguments(self) -> [String; 3] {
        let seconds = |time: Duration| time.as_secs().min(u64::from(u32::MAX));
        [seconds(self.time), self.free / 1024, seconds(self.idle)].map(|number| number.to_string())
    }
}

/// Why a container ended by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// [`Limits::time`] is over.
    Deadline,
    /// Less than [`Limits::free`] was left on the disk, or hardly an inode.
    DiskFull,
    /// Something else, such as the engine or its machine being stopped, all
    /// processes used up by a step, or [`Limits::idle`]; with the exit status
    /// if it is known.
    Other(Option<i32>),
}

impl End {
    /// What an exit of the engine's `run` means. The status alone does not
    /// tell, as the engine has some of its own; no step can print the word, as
    /// process 1's output is closed to them.
    ///
    /// # Arguments
    ///
    /// * `exit` - The exit
    fn of(exit: &Exit) -> Self {
        let word = exit.last_line.as_str();
        match exit.code {
            Some(3) if word == "deadline" => Self::Deadline,
            Some(4) if word.starts_with("disk ") => Self::DiskFull,
            code => Self::Other(code),
        }
    }
}

/// The container of one build. Dropped, it ends and is gone, with all that
/// runs in it.
#[derive(Debug)]
pub struct Container {
    /// The container.
    held: Held,
    /// The engine it runs in.
    engine: Kind,
}

impl Engine {
    /// Starts the container of a build. First it removes what is left of
    /// earlier ones, as after a crash of the engine.
    ///
    /// # Arguments
    ///
    /// * `image` - The image: with `bash`, `tar`, a user 1000 and a `/work`
    ///   that belongs to it. It must be there
    /// * `limits` - When it ends by itself
    ///
    /// # Errors
    ///
    /// [`Error::Start`], as from [`Held::start`].
    pub async fn start(&self, image: &str, limits: Limits) -> Result<Container> {
        // Best effort: another apvm may be doing the same
        let _ = timeout(LEFTOVERS_LIMIT, self.remove_leftovers()).await;
        let args = run_args(self.kind(), image, limits);
        let held = Held::start(self, "build", &args, READY, READY_LIMIT).await?;
        Ok(Container {
            held,
            engine: self.kind(),
        })
    }

    /// Removes what is left of apvm's containers, with their volumes. Never
    /// fails: what cannot be removed stays.
    pub(crate) async fn remove_leftovers(&self) {
        let ids = self.leftovers().await;
        if !ids.is_empty() {
            let mut rm = self.command();
            rm.args(["rm", "-f", "-v"]).args(ids);
            let _ = apvm_process::output_tail(&mut rm, LIST_KEPT).await;
        }
    }

    /// The ids of apvm's containers that nobody uses any more
    /// ([`is_left_over`]); none if the engine does not tell.
    pub(crate) async fn leftovers(&self) -> Vec<String> {
        let mut ps = self.command();
        ps.args(["ps", "-a", "--filter"])
            .arg(format!("label={LABEL}"))
            .args(["--format", "{{.ID}} {{.State}} {{.RunningFor}}"]);
        match apvm_process::output_tail(&mut ps, LIST_KEPT).await {
            Ok(listed) if listed.output.status.success() => {
                let lines = String::from_utf8_lossy(&listed.output.stdout);
                lines.lines().filter_map(is_left_over).collect()
            }
            _ => Vec::new(),
        }
    }
}

impl Container {
    /// A step's command, to be run with a function of `apvm-process`: its exit
    /// status, stdout and stderr are the command's own. After a failure ask
    /// [`Self::failure`] first.
    ///
    /// It runs as the user 1000, with `HOME`, `TMPDIR` and `CI` set and
    /// nothing of apvm's environment. Stopping it does not stop the command:
    /// that ends with the container, which must not be used any more then.
    ///
    /// # Arguments
    ///
    /// * `dir` - The folder it runs in
    /// * `command` - The command, a piece of shell script
    #[must_use]
    pub fn exec(&self, dir: &str, command: &str) -> Command {
        // The folder may be a link by now, made by an earlier step. `cd` as
        // that user follows it within the container; the engine's `-w`, with
        // more rights, has followed one out of it (CVE-2024-21626)
        let script = format!("umask 022; cd -- \"$1\" || exit 1; shift; {command}");
        let environment = [
            "-e",
            "HOME=/work/home",
            "-e",
            "TMPDIR=/work/tmp",
            "-e",
            "CI=1",
        ];
        let options = [&AS_BUILD_USER[..], &environment].concat();
        self.held.exec(&options, &["sh", "-c", &script, "sh", dir])
    }

    /// Unpacks the sources in `/work` and makes the folders of the steps. Call
    /// it before the first step, and within [`Limits::idle`].
    ///
    /// # Arguments
    ///
    /// * `tar` - The tar, from its current position. It is closed when this
    ///   ends, so on Windows its folder can then be removed
    ///
    /// # Errors
    ///
    /// As [`Self::failure`], or [`Error::Start`] when the tar cannot be read
    /// or unpacked.
    pub async fn put(&mut self, tar: File) -> Result<()> {
        let options = [&["-i"][..], &AS_BUILD_USER].concat();
        let mut unpack = self.held.exec(&options, &["sh", "-c", UNPACK]);
        let (code, said) = match apvm_process::feed(&mut unpack, tar).await {
            Ok(done) if done.status.success() => return Ok(()),
            Ok(done) => (done.status.code(), message(&done)),
            Err(error) => (None, Shown::text(&error.to_string())),
        };
        let ended = self.failure("copying the sources in", code).await;
        Err(ended.unwrap_or_else(|| Error::Start {
            engine: self.engine,
            detail: Shown::text(&format!("the sources could not be copied in: {said}")),
        }))
    }

    /// The one file in a folder whose name matches a pattern.
    ///
    /// # Arguments
    ///
    /// * `dir` - The folder, from `/` on. Not searched below it
    /// * `glob` - The pattern; only `*` has a meaning
    ///
    /// # Returns
    ///
    /// Its name: 1 to 200 characters of `A-Z a-z 0-9 . _ + -`, not starting
    /// with a dot or a dash. A safe file name on this machine as well.
    ///
    /// # Errors
    ///
    /// As [`Self::failure`], or [`Error::BadResult`] when there is no such
    /// file, more than one, or one with another name; links and folders do
    /// not count.
    pub async fn find(&mut self, dir: &str, glob: &str) -> Result<String> {
        let wanted = [
            "find",
            dir,
            "-maxdepth",
            "1",
            "-type",
            "f",
            "-name",
            glob,
            "-print0",
        ];
        let mut find = self.held.exec(&AS_BUILD_USER, &wanted);
        let found = apvm_process::output_tail(&mut find, LIST_KEPT);
        let (code, why) = match timeout(FIND_LIMIT, found).await {
            Ok(Ok(found)) if found.output.status.success() => {
                return the_only_one(&found.output.stdout, dir, glob).map_err(|why| self.bad(&why));
            }
            Ok(Ok(found)) => (
                found.output.status.code(),
                message(&found.output).to_string(),
            ),
            Ok(Err(error)) => (None, error.to_string()),
            Err(_) => (None, too_slow("looking for it", FIND_LIMIT)),
        };
        let ended = self.failure("looking for the zip", code).await;
        Err(ended.unwrap_or_else(|| self.bad(&why)))
    }

    /// Copies a file out. Whatever is there under that name by now, a link, a
    /// device or a file that grows: only bytes come, and not more than `most`.
    ///
    /// # Arguments
    ///
    /// * `path` - The file in the container, from `/` on
    /// * `to` - A new file of this machine
    /// * `most` - The most bytes
    ///
    /// # Returns
    ///
    /// The number of bytes.
    ///
    /// # Errors
    ///
    /// As [`Self::failure`], or [`Error::BadResult`] when it is larger, cannot
    /// be read, takes more than 10 minutes, or `to` cannot be written. `to`
    /// then holds a part of it at most.
    pub async fn get(&mut self, path: &str, to: File, most: u64) -> Result<u64> {
        let mut cat = self.held.exec(&AS_BUILD_USER, &["cat", path]);
        let copied = timeout(GET_LIMIT, apvm_process::save(&mut cat, to, most)).await;
        let (code, why) = match copied {
            Ok(Ok(saved)) if saved.status.success() => return Ok(saved.size),
            Ok(Ok(saved)) => {
                let said = String::from_utf8_lossy(&saved.stderr).into_owned();
                (saved.status.code(), said)
            }
            Ok(Err(error)) if is_over_limit(&error) => {
                let most = most >> 20;
                return Err(self.bad(&format!("{path} is larger than {most} MiB")));
            }
            Ok(Err(error)) => (None, error.to_string()),
            Err(_) => (None, too_slow("copying it", GET_LIMIT)),
        };
        let ended = self.failure("copying the zip out", code).await;
        Err(ended.unwrap_or_else(|| self.bad(&format!("{path}: {}", why.trim()))))
    }

    /// Whether the container ended by itself, and why. Waits up to 3 s for it:
    /// a step that dies with it is told first.
    ///
    /// # Returns
    ///
    /// `None` if it still runs.
    pub async fn ended(&mut self) -> Option<End> {
        self.held.ended(END_LIMIT).await.as_ref().map(End::of)
    }

    /// Why a step failed, if it was not the step's own doing: to be asked
    /// after every failure, before the step's messages are blamed. As
    /// [`Self::ended`], it takes up to 3 s.
    ///
    /// # Arguments
    ///
    /// * `step` - The step's name
    /// * `code` - Its exit status; `None` if there is none
    ///
    /// # Returns
    ///
    /// [`Error::DiskFull`] or [`Error::Died`] when the container ended;
    /// [`Error::Died`] too when the step was killed (exit status 137), as for
    /// too much memory. `None`: the step failed by itself.
    pub async fn failure(&mut self, step: &str, code: Option<i32>) -> Option<Error> {
        /// 128 and the number of `SIGKILL`.
        const KILLED: i32 = 137;
        let engine = self.engine;
        let died = |killed| Error::Died {
            engine,
            step: Shown::line(step),
            killed,
        };
        match self.ended().await {
            Some(End::DiskFull) => Some(Error::DiskFull {
                engine,
                before: None,
            }),
            Some(End::Deadline | End::Other(_)) => Some(died(false)),
            None => (code == Some(KILLED)).then(|| died(true)),
        }
    }

    /// Ends the container and waits until it is gone, at most 10 s. Whatever
    /// happens then is no failure of the build.
    pub async fn finish(self) {
        self.held.finish().await;
    }

    /// The error for a result that cannot be used.
    ///
    /// # Arguments
    ///
    /// * `why` - What is wrong with it
    fn bad(&self, why: &str) -> Error {
        Error::BadResult {
            engine: self.engine,
            why: Shown::line(why),
        }
    }
}

/// The id in a line `<id> <state> <age>` of `ps` if that container is left over:
/// it has ended, or was made more than an hour ago and never started, as its
/// engine's program was killed in between. A younger one may be about to start.
///
/// Both engines word the age alike, `5 minutes ago`, `About an hour ago`. It is
/// the engine's own clock, which may be another machine's.
///
/// # Arguments
///
/// * `line` - The line; a wrapper around the engine may print others
fn is_left_over(line: &str) -> Option<String> {
    const LONG: [&str; 5] = ["hour", "day", "week", "month", "year"];
    let mut words = line.split_whitespace();
    let (id, state) = (words.next()?, words.next()?);
    let is_old = words.any(|word| LONG.contains(&word.trim_end_matches('s')));
    let left = match state {
        "exited" | "stopped" | "dead" => true,
        "created" | "initialized" => is_old,
        _ => false,
    };
    let is_id = id.len() >= 12 && id.bytes().all(|b| b.is_ascii_hexdigit());
    (left && is_id).then(|| id.to_string())
}

/// The options that keep apart what the engine's own settings may join.
///
/// Docker has no such settings on this side. For Podman each one undoes a line
/// of `containers.conf` or `mounts.conf`, and has been tried against it:
/// `netns`, `ipcns`, `pidns`, `utsns`, `cgroupns`, `cgroups` (`disabled` there
/// drops every limit), `env_host`, `env`. `--no-hosts` keeps the names in this
/// machine's `/etc/hosts` out, and the empty `/run/secrets` what distributions
/// mount there, such as Red Hat's subscription. Needs Podman 4.
///
/// # Arguments
///
/// * `kind` - The engine
const fn isolation(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Docker => &["--network", "bridge", "--ipc", "private"],
        Kind::Podman => &[
            "--network",
            "private",
            "--ipc",
            "private",
            "--pid",
            "private",
            "--uts",
            "private",
            "--cgroupns",
            "private",
            "--cgroups",
            "enabled",
            "--env-host=false",
            "--unsetenv-all",
            "-e",
            IMAGE_PATH,
            "--no-hosts",
            "--tmpfs",
            "/run/secrets:ro,size=4k",
        ],
    }
}

/// The arguments of `run` that [`Held::start`] does not add itself.
///
/// The limits of memory, without swap, and of processes are for accidents, and
/// real. There is none for the disk: engines have none for a volume.
///
/// # Arguments
///
/// * `kind` - The engine
/// * `image` - The image
/// * `limits` - When the container ends by itself
fn run_args(kind: Kind, image: &str, limits: Limits) -> Vec<String> {
    const FOR_BOTH: [&str; 17] = [
        "--user",
        "0:0",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--read-only",
        "--tmpfs",
        "/tmp:size=64m,mode=1777",
        "-v",
        "/work",
        "--pids-limit",
        "2048",
        "--memory",
        "4g",
        "--memory-swap",
        "4g",
    ];
    let mut args: Vec<String> = [isolation(kind), &FOR_BOTH]
        .concat()
        .into_iter()
        .chain([image, "bash", "-c", KEEPER, "keeper"])
        .map(String::from)
        .collect();
    args.extend(limits.arguments());
    args
}

/// The name in the answer of `find -print0`, if it is a single one that can be
/// used. Checked here once more, as a script may have a hand in the answer.
///
/// # Arguments
///
/// * `answer` - The paths, each ended by a NUL
/// * `dir` - The folder that was searched
/// * `glob` - The pattern they must match
///
/// # Errors
///
/// What is wrong with the answer.
fn the_only_one(answer: &[u8], dir: &str, glob: &str) -> std::result::Result<String, String> {
    let paths = answer.strip_suffix(b"\0").unwrap_or(answer);
    if paths.is_empty() {
        return Err(format!("there is no file '{glob}' in {dir}"));
    }
    if paths.contains(&0) {
        return Err(format!("more than one file matches '{glob}' in {dir}"));
    }
    let path = String::from_utf8_lossy(paths);
    let name = path
        .strip_prefix(dir)
        .and_then(|rest| rest.strip_prefix('/'));
    match name {
        Some(name) if is_plain(name) && matches(glob, name) => Ok(name.to_string()),
        _ => Err(format!("its name cannot be used: {path}")),
    }
}

/// Whether a file name is safe on every system: see [`Container::find`].
///
/// # Arguments
///
/// * `name` - The name
fn is_plain(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-');
    (1..=200).contains(&name.len()) && !name.starts_with(['.', '-']) && name.bytes().all(plain)
}

/// Whether a name matches a pattern in which `*` stands for any text and
/// everything else for itself.
///
/// # Arguments
///
/// * `glob` - The pattern
/// * `name` - The name
fn matches(glob: &str, name: &str) -> bool {
    let Some((start, rest)) = glob.split_once('*') else {
        return glob == name;
    };
    let Some(mut name) = name.strip_prefix(start) else {
        return false;
    };
    let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
    // The first place for each part leaves the most for those after it
    for part in middle.split('*') {
        match name.find(part) {
            Some(at) => name = &name[at + part.len()..],
            None => return false,
        }
    }
    name.ends_with(end)
}

/// Whether [`apvm_process::save`] failed for its own limit, and not for one of
/// the system it writes to.
///
/// # Arguments
///
/// * `error` - Its error
fn is_over_limit(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::FileTooLarge && error.raw_os_error().is_none()
}

/// What is said when something took too long.
///
/// # Arguments
///
/// * `what` - What took too long
/// * `limit` - The time it had
fn too_slow(what: &str, limit: Duration) -> String {
    format!("{what} took longer than {} s", limit.as_secs())
}

#[cfg(all(test, unix))]
mod keeper_tests;
#[cfg(all(test, unix))]
mod tests;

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
//!   system, with limits where the engine can set them ([`Unlimited`]: they
//!   are for accidents), and cannot get any in a user namespace of its own
//!   (the filter of `image/recipe/base.sh`). It cannot touch process 1
//!   (`keeper.sh`), which ends the container. Podman's own settings
//!   (`containers.conf`) could undo most of that, so every one of it is said
//!   on the command line (`isolation`).
//! - Nothing of this machine goes in but the tar of [`Container::put`]. Two
//!   things the engine adds by itself, and no option stops it: a proxy's
//!   address, and what Podman's settings name, which [`Container::added_mounts`]
//!   tells before the sources go in.
//! - Not hidden: where the engine keeps the container. `/proc/self/mountinfo`
//!   has the path, with a rootless engine below the user's home, and so the
//!   user's name.
//! - All that comes out is somebody else's claim: names, sizes and messages
//!   are bounded and checked here, on this side.
//! - No value is put into a shell's text; all are arguments of their own.
//!
//! Nor is the engine's word taken for the end of a command: `run/ended.rs`.
//!
//! The network is open.

mod ended;
mod mounts;
mod unlimited;
mod volumes;

use std::fs::File;
use std::io::{self, Seek};
use std::time::Duration;

use tokio::process::Command;
use tokio::time::timeout;

use crate::engine::{CUT_OFF, Engine, Kind, message};
use crate::error::{Error, Result};
use crate::held::{self, Exit, Held, LABEL};
use crate::image::calls::answer;
use crate::shown::Shown;

use self::ended::{Proof, answered, copied, wrapped};

pub use self::ended::{Ended, Ran};
pub use self::unlimited::Unlimited;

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

/// How much of the container's mounts and devices is read: some have hundreds.
const REPORT_KEPT: usize = 1024 * 1024;

/// How much is kept of a list that the engine or the container gives.
const LIST_KEPT: usize = 64 * 1024;

/// The free space on the engine's disk below which a build is stopped.
pub const LEAST_FREE: u64 = 1 << 30;

/// Every `exec` is the steps' user, never root. Podman takes `privileged` from
/// its settings for an `exec` too, whatever the container was started with.
const AS_BUILD_USER: [&str; 3] = ["--privileged=false", "--user", "1000:1000"];

/// Starts every `exec`, also apvm's own: a step may be running beside it, as
/// the same user, and could use it for what it may not do itself. The filter
/// takes away user namespaces (see `image/recipe/base.sh`), on top of what the
/// engine forbids.
const WITHOUT_NAMESPACES: [&str; 3] = [
    "setpriv",
    "--seccomp-filter",
    "/usr/local/lib/apvm/no-userns.bpf",
];

/// The programs of the image, as `--unsetenv-all` drops the image's own.
const IMAGE_PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Makes the `HOME` and `TMPDIR` of the steps and unpacks the sources; its
/// argument is their size.
///
/// `tar` takes a tar that ends between two files for whole, so `dd` counts what
/// comes; its report is caught, and what `tar` says goes to stderr. Too little
/// ends with [`TOO_SHORT`], also when `tar` noticed it, unless `dd` got rid of
/// less than came, or was killed for it: then `tar` failed by itself.
///
/// The pause: also a small tar is still at work when the engine's program has
/// passed on the end of its stdin, so a relay that then ends the connection
/// ([`CUT_OFF`]) is noticed before the first step.
const UNPACK: &str = r#"umask 022; mkdir -p /work/home /work/tmp || exit
came=$({ LC_ALL=C dd bs=65536 | tar -xf - -C /work 2>&3; } 3>&2 2>&1)
status=$?
case $came in
*" out
$1 byte"*) [ $status != 0 ] || exec sleep 0.1 ;;
*"dd: "*) ;;
*" out
"*) status=0 ;;
esac
[ $status = 0 ] || exit $status
exit 97"#;

/// How [`UNPACK`] ends when not all of the sources came. No program in it has
/// this exit status.
const TOO_SHORT: i32 = 97;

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
    /// What the last word of process 1 means. No step can print it, as that
    /// output is closed to them. The status does not count: the engine has some
    /// of its own, and tells it only after it has removed the container, which
    /// takes long with many files.
    ///
    /// # Arguments
    ///
    /// * `exit` - The exit
    fn of(exit: &Exit) -> Self {
        match exit.last_line.as_str() {
            "deadline" => Self::Deadline,
            word if word.starts_with("disk ") => Self::DiskFull,
            _ => Self::Other(exit.code),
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
    /// What the engine's settings added to it.
    added_mounts: Vec<Shown>,
    /// The limits it does not have.
    unlimited: Unlimited,
}

impl Engine {
    /// Starts the container of a build. First it removes what is left of
    /// earlier ones, as after a crash of the engine.
    ///
    /// # Arguments
    ///
    /// * `image` - The image, [`Image::name`](crate::image::Image::name): with
    ///   `bash`, `tar`, `setpriv` and its filter, a user 1000 and a `/work` that
    ///   belongs to it. It must be there
    /// * `limits` - When it ends by itself
    ///
    /// # Errors
    ///
    /// [`Error::Start`], as from [`Held::start`].
    pub async fn start(&self, image: &str, limits: Limits) -> Result<Container> {
        // Best effort: another apvm may be doing the same
        let _ = timeout(LEFTOVERS_LIMIT, self.remove_leftovers()).await;
        let (held, refused) = self.hold(image, limits).await?;
        let mut container = Container {
            held,
            engine: self.kind(),
            added_mounts: Vec::new(),
            unlimited: refused,
        };
        let more = match self.kind() {
            Kind::Docker => self.docker_leaves_out().await,
            Kind::Podman => {
                let (added, unlimited) = container.look_around().await?;
                container.added_mounts = added;
                unlimited
            }
        };
        container.unlimited = refused.and(more);
        Ok(container)
    }

    /// Starts the container and waits until process 1 is ready. What an engine
    /// refuses although a build can do without it is left out: nothing but a
    /// try tells what a runtime can do.
    ///
    /// # Arguments
    ///
    /// * `image`, `limits` - As for [`Self::start`]
    ///
    /// # Returns
    ///
    /// The container, and the limits that were left out.
    ///
    /// # Errors
    ///
    /// [`Error::Start`].
    async fn hold(&self, image: &str, limits: Limits) -> Result<(Held, Unlimited)> {
        /// How Docker refuses [`CGROUPNS`] for an engine older than 20.10.
        const TOO_OLD: &str = "\"--cgroupns\" requires API version";
        let mut unlimited = Unlimited::default();
        let mut has_own_groups = true;
        loop {
            let mut args = run_args(self.kind(), image, limits, unlimited, volumes::now());
            args.retain(|arg| has_own_groups || arg != CGROUPNS);
            let started = Held::start(self, held::BUILD, &args, READY, READY_LIMIT).await;
            let error = match started {
                Ok(held) => return Ok((held, unlimited)),
                Err(error) => error,
            };
            let Error::Start { detail, .. } = &error else {
                return Err(error);
            };
            let refused = unlimited.and(Unlimited::refused(detail.as_str()));
            if has_own_groups && detail.as_str().contains(TOO_OLD) {
                // Without it the container sees the names of the engine's groups
                has_own_groups = false;
            } else if refused != unlimited {
                unlimited = refused;
            } else {
                return Err(error);
            }
        }
    }

    /// The limits that Docker leaves out, with a warning, as its kernel has
    /// none. Not known: none.
    async fn docker_leaves_out(&self) -> Unlimited {
        let told = answer(self, &["info", "--format", unlimited::DOCKER]).await;
        told.map_or_else(|_| Unlimited::default(), |told| Unlimited::told(&told))
    }

    /// Removes what is left of apvm's containers, with their volumes, and
    /// volumes that lost their container. Never fails: what cannot be removed
    /// stays.
    ///
    /// # Returns
    ///
    /// The volumes that the engine did not remove, and why.
    pub(crate) async fn remove_leftovers(&self) -> Vec<(String, Shown)> {
        let mut listed = self.containers().await.unwrap_or_default();
        listed.retain(|it| it.state == State::LeftOver);
        if !listed.is_empty() {
            let mut rm = self.command();
            rm.args(["rm", "-f", "-v"])
                .args(listed.into_iter().map(|it| it.id));
            let _ = apvm_process::output_tail(&mut rm, LIST_KEPT).await;
        }
        volumes::remove_lost(self).await
    }

    /// The names of apvm's volumes that lost their container; none if the
    /// engine does not tell.
    pub(crate) async fn lost_volumes(&self) -> Vec<String> {
        volumes::lost(self).await
    }

    /// apvm's containers: those with its label and a name that only apvm
    /// gives ([`held::purpose_of`]).
    ///
    /// # Errors
    ///
    /// What the engine said instead.
    pub(crate) async fn containers(&self) -> std::result::Result<Vec<Listed>, Shown> {
        let label = format!("label={LABEL}");
        let format = "{{.ID}} {{.Names}} {{.State}} {{.RunningFor}}";
        let lines = answer(self, &["ps", "-a", "--filter", &label, "--format", format]).await?;
        Ok(lines.lines().filter_map(Listed::of).collect())
    }
}

/// One of apvm's containers, as the engine lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    /// Its id.
    pub(crate) id: String,
    /// Its name.
    pub(crate) name: String,
    /// What it does.
    pub(crate) state: State,
}

/// What a container does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// Nobody uses it any more: it has ended, or was made more than an hour
    /// ago and never started, as its engine's program was killed in between.
    LeftOver,
    /// It did not start yet, and may be about to.
    Starting,
    /// It runs, or is on its way out.
    Running,
}

impl Listed {
    /// The container in a line `<id> <name> <state> <age>` of `ps`, if it is
    /// apvm's.
    ///
    /// Both engines word the age alike, `5 minutes ago`, `About an hour ago`.
    /// It is the engine's own clock, which may be another machine's.
    ///
    /// # Arguments
    ///
    /// * `line` - The line; a wrapper around the engine may print others
    fn of(line: &str) -> Option<Self> {
        const LONG: [&str; 5] = ["hour", "day", "week", "month", "year"];
        let mut words = line.split_whitespace();
        let (id, name, state) = (words.next()?, words.next()?, words.next()?);
        let is_id = id.len() >= 12 && id.bytes().all(held::is_hex);
        if !is_id || held::purpose_of(name).is_none() {
            return None;
        }
        let is_old = words.any(|word| LONG.contains(&word.trim_end_matches('s')));
        let state = match state {
            "exited" | "stopped" | "dead" => State::LeftOver,
            "created" | "initialized" if is_old => State::LeftOver,
            "created" | "initialized" => State::Starting,
            _ => State::Running,
        };
        Some(Self {
            id: id.to_string(),
            name: name.to_string(),
            state,
        })
    }
}

impl Container {
    /// The engine it runs in.
    #[must_use]
    pub const fn engine(&self) -> Kind {
        self.engine
    }

    /// Folders, files and devices of this machine that the engine's own
    /// settings put into the container, as paths in there: `volumes`, `mounts`
    /// and `devices` of Podman's `containers.conf`, and `mounts.conf`. Always
    /// empty for Docker, which has no such settings.
    ///
    /// With a remote Podman they are of the machine it runs on. That may still
    /// be this one's: a Podman machine shares the user's home folder with its
    /// Mac or Windows.
    ///
    /// Look at it before [`Self::put`]. A step can read what is there, and
    /// maybe change it: for code of others that is a reason to stop
    /// ([`Error::HostMounts`]).
    #[must_use]
    pub fn added_mounts(&self) -> &[Shown] {
        &self.added_mounts
    }

    /// The limits of memory and processes it does not have: then a step can use
    /// up what the engine's machine has. To be told.
    #[must_use]
    pub const fn unlimited(&self) -> Unlimited {
        self.unlimited
    }

    /// Asks a new container of Podman's for [`Self::added_mounts`] and
    /// [`Self::unlimited`].
    ///
    /// # Errors
    ///
    /// [`Error::Start`] when it does not tell: then nobody knows what a step
    /// could reach.
    async fn look_around(&self) -> Result<(Vec<Shown>, Unlimited)> {
        let script = [
            mounts::REPORT,
            mounts::OTHERS,
            unlimited::REPORT,
            "\nexit 0",
        ]
        .concat();
        let mut report = self.command(&[], &["sh", "-c", &script], Proof::Word);
        let report = apvm_process::output_tail(&mut report, REPORT_KEPT);
        let said = match timeout(READY_LIMIT, report).await {
            Ok(Ok(mut tail)) => {
                let ended = answered(&mut tail.output);
                let report = String::from_utf8_lossy(&tail.output.stdout);
                match mounts::added(&report) {
                    Some(added) if ended == Ended::Done && !tail.stdout_cut => {
                        return Ok((added, Unlimited::seen(&report)));
                    }
                    _ if ended == Ended::CutOff => CUT_OFF.to_string(),
                    _ => message(&tail.output).to_string(),
                }
            }
            Ok(Err(error)) => error.to_string(),
            Err(_) => too_slow("asking for them", READY_LIMIT),
        };
        Err(Error::Start {
            engine: self.engine,
            detail: Shown::text(&format!("its mounts are not known: {said}")),
        })
    }

    /// A command in the container, as the steps' user and with less than the
    /// engine allows. The one way to run anything in there. Its exit status is
    /// for [`Ended`], [`answered`] and [`copied`] only.
    ///
    /// # Arguments
    ///
    /// * `options` - More options of the engine's `exec`
    /// * `command` - The program and its arguments
    /// * `proof` - What shows that its output came whole
    fn command(&self, options: &[&str], command: &[&str], proof: Proof) -> Command {
        let options = [&AS_BUILD_USER, options].concat();
        let wrapped = wrapped(command, proof);
        let command: Vec<&str> = WITHOUT_NAMESPACES
            .into_iter()
            .chain(wrapped.iter().map(String::as_str))
            .collect();
        self.held.exec(&options, &command)
    }

    /// Runs a step's command. When it is not [`Ended::Done`], ask
    /// [`Self::failure`] first.
    ///
    /// It runs as the user 1000, with `HOME`, `TMPDIR` and `CI` set and
    /// nothing of apvm's environment. Dropping this does not stop the command:
    /// that ends with the container, which must not be used any more then.
    ///
    /// # Arguments
    ///
    /// * `dir` - The folder it runs in
    /// * `command` - The command, a piece of shell script
    /// * `most` - How many bytes are kept of the end of stdout, and of stderr
    ///
    /// # Errors
    ///
    /// As [`apvm_process::output_tail`]: the engine's program could not be run.
    pub async fn exec(&self, dir: &str, command: &str, most: usize) -> io::Result<Ran> {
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
        let step = ["sh", "-c", &script, "sh", dir];
        let mut step = self.command(&environment, &step, Proof::None);
        apvm_process::output_tail(&mut step, most)
            .await
            .map(Ran::of)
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
    pub async fn put(&mut self, mut tar: File) -> Result<()> {
        let unknown = Ended::Failed(None);
        let fed = match left_in(&mut tar) {
            Ok(size) => {
                let unpack = ["sh", "-c", UNPACK, "sh", &size.to_string()];
                let mut unpack = self.command(&["-i"], &unpack, Proof::Word);
                apvm_process::feed(&mut unpack, tar).await
            }
            Err(error) => Err(error),
        };
        let (ended, said) = match fed {
            Ok(mut done) => match answered(&mut done) {
                Ended::Done => return Ok(()),
                // Told with the words of this error
                Ended::CutOff | Ended::Failed(Some(TOO_SHORT)) => (unknown, Shown::text(CUT_OFF)),
                ended => (ended, message(&done)),
            },
            Err(error) => (unknown, Shown::text(&error.to_string())),
        };
        let reason = self.failure("copying the sources in", ended).await;
        Err(reason.unwrap_or_else(|| Error::Start {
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
        let mut find = self.command(&[], &wanted, Proof::Word);
        let found = apvm_process::output_tail(&mut find, LIST_KEPT);
        let unknown = Ended::Failed(None);
        let (ended, why) = match timeout(FIND_LIMIT, found).await {
            Ok(Ok(mut found)) => match answered(&mut found.output) {
                Ended::Done => {
                    let name = the_only_one(&found.output.stdout, dir, glob);
                    return name.map_err(|why| self.bad(&why));
                }
                ended => (ended, message(&found.output).to_string()),
            },
            Ok(Err(error)) => (unknown, error.to_string()),
            Err(_) => (unknown, too_slow("looking for it", FIND_LIMIT)),
        };
        let reason = self.failure("looking for the zip", ended).await;
        Err(reason.unwrap_or_else(|| self.bad(&why)))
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
        let mut cat = self.command(&[], &["cat", path], Proof::Size);
        let saved = timeout(GET_LIMIT, apvm_process::save(&mut cat, to, most)).await;
        let unknown = Ended::Failed(None);
        let (ended, why) = match saved {
            Ok(Ok(mut saved)) => match copied(&mut saved) {
                Ended::Done => return Ok(saved.size),
                ended => (ended, String::from_utf8_lossy(&saved.stderr).into_owned()),
            },
            Ok(Err(error)) if is_over_limit(&error) => {
                let most = most >> 20;
                return Err(self.bad(&format!("{path} is larger than {most} MiB")));
            }
            Ok(Err(error)) => (unknown, error.to_string()),
            Err(_) => (unknown, too_slow("copying it", GET_LIMIT)),
        };
        let reason = self.failure("copying the zip out", ended).await;
        Err(reason.unwrap_or_else(|| self.bad(&format!("{path}: {}", why.trim()))))
    }

    /// Whether the container ended by itself, and why. Waits up to 3 s for it:
    /// a step that dies with it is told first. It may still be on its way out.
    ///
    /// When the engine let go of it without a word of its own, it is removed by
    /// force, which may take 10 s more.
    ///
    /// # Returns
    ///
    /// `None` if it still runs.
    pub async fn ended(&mut self) -> Option<End> {
        let exit = self.held.said_or_ended(END_LIMIT).await?;
        if exit.last_line.as_str() == READY {
            self.held.remove().await;
        }
        Some(End::of(&exit))
    }

    /// Why a step failed, if it was not the step's own doing: to be asked
    /// after every one that is not [`Ended::Done`], before the step's messages
    /// are blamed. As [`Self::ended`], it takes up to 3 s.
    ///
    /// # Arguments
    ///
    /// * `step` - The step's name
    /// * `ended` - How it ended
    ///
    /// # Returns
    ///
    /// [`Error::DiskFull`] or [`Error::Died`] when the container ended;
    /// [`Error::Died`] too when the step was killed (exit status 137), as for
    /// too much memory; [`Error::CutOff`]. `None`: the step failed by itself.
    pub async fn failure(&mut self, step: &str, ended: Ended) -> Option<Error> {
        /// 128 and the number of `SIGKILL`.
        const KILLED: i32 = 137;
        let engine = self.engine;
        let limited = !self.unlimited.memory;
        let died = |killed| Error::Died {
            engine,
            step: Shown::line(step),
            killed,
            limited,
        };
        match self.ended().await {
            Some(End::DiskFull) => Some(Error::DiskFull {
                engine,
                before: None,
            }),
            Some(End::Deadline | End::Other(_)) => Some(died(false)),
            None => match ended {
                Ended::Failed(Some(KILLED)) => Some(died(true)),
                Ended::CutOff => Some(Error::CutOff {
                    engine,
                    step: Shown::line(step),
                }),
                Ended::Done | Ended::Failed(_) => None,
            },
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

/// The option for a view of its own of the control groups. Else the container
/// sees the names of all others, if the engine is set up that way (Docker's
/// `default-cgroupns-mode`).
const CGROUPNS: &str = "--cgroupns=private";

/// The options that keep apart what the engine's own settings may join.
///
/// Docker has no such settings on this side. For Podman each one undoes a line
/// of `containers.conf`, and has been tried against it:
/// `netns`, `ipcns`, `pidns`, `utsns`, `cgroupns`, `cgroups` (`disabled` there
/// drops every limit), `env_host`, `env`. `--no-hosts` keeps the names in this
/// machine's `/etc/hosts` out, and the empty `/run/secrets` what distributions
/// mount there with `mounts.conf`, such as Red Hat's subscription. The other
/// mounts are where Podman has empty ones of its own: a folder of this machine
/// that is in memory too, as its `/dev/shm`, looks the same there. With an
/// option of ours Podman ignores `volumes` for that place, and refuses to start
/// with `mounts` ("duplicate mount destination"). For what no
/// option undoes: [`Container::added_mounts`]. Needs Podman 4, and Podman's own
/// program: [`Engine::find`] refuses everything else.
///
/// A remote Podman has two such files. The one beside its program gives the
/// options their defaults, as here; the service's holds for what the program
/// leaves out, and for `volumes`, `devices` and `mounts.conf`. The options stand
/// against both, but for one: a program of Podman 4 does not pass on
/// `--privileged=false`, so with `privileged = true` at the service the container
/// has that machine's devices, which [`Container::added_mounts`] tells.
///
/// # Arguments
///
/// * `kind` - The engine
const fn isolation(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Docker => &["--network", "bridge", "--ipc", "private", CGROUPNS],
        Kind::Podman => &[
            "--network",
            "private",
            "--ipc",
            "private",
            "--pid",
            "private",
            "--uts",
            "private",
            CGROUPNS,
            "--cgroups",
            "enabled",
            "--env-host=false",
            "--unsetenv-all",
            "-e",
            IMAGE_PATH,
            "--no-hosts",
            "--tmpfs",
            "/run/secrets:ro,size=4k",
            "--tmpfs",
            "/dev/shm:noexec,size=64m,mode=1777",
            "--tmpfs",
            "/dev/mqueue:ro,size=4k",
            "--tmpfs",
            "/run:mode=755",
            "--tmpfs",
            "/var/tmp:mode=1777",
        ],
    }
}

/// The arguments of `run` that [`Held::start`] does not add itself.
///
/// The limits of memory, without swap, and of processes are for accidents, and
/// real, but for those the engine cannot set ([`Unlimited`]). There is none for
/// the disk: engines have none for a volume.
///
/// # Arguments
///
/// * `kind` - The engine
/// * `image` - The image
/// * `limits` - When the container ends by itself
/// * `unlimited` - The limits to leave out
/// * `now` - The time, for the label of its volume
fn run_args(
    kind: Kind,
    image: &str,
    limits: Limits,
    unlimited: Unlimited,
    now: u64,
) -> Vec<String> {
    const FOR_BOTH: [&str; 9] = [
        "--user",
        "0:0",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--read-only",
        "--tmpfs",
        "/tmp:size=64m,mode=1777",
    ];
    let options = [isolation(kind), &FOR_BOTH].concat();
    let command = [image, "bash", "-c", KEEPER, "keeper"];
    options
        .into_iter()
        .chain(unlimited.options())
        .map(String::from)
        .chain(volumes::options(kind, now))
        .chain(command.map(String::from))
        .chain(limits.arguments())
        .chain([String::from("/work")])
        .collect()
}

/// How many bytes a file has from its current position on.
///
/// # Arguments
///
/// * `file` - The file
///
/// # Errors
///
/// When it cannot tell.
fn left_in(file: &mut File) -> io::Result<u64> {
    Ok(file
        .metadata()?
        .len()
        .saturating_sub(file.stream_position()?))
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

#[cfg(test)]
mod filter_tests;
#[cfg(all(test, unix))]
mod keeper_tests;
#[cfg(all(test, unix))]
mod tests;

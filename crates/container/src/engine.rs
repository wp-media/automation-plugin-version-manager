//! Finding the engine that runs containers.
//!
//! apvm only ever talks to the engine's own program, `docker` or `podman`: it
//! knows contexts, Docker Desktop, OrbStack, Colima, remote engines and
//! rootless setups, so apvm has no socket path and no client of its own.
//!
//! An engine can hang (a stopped virtual machine, a remote one behind a dead
//! network), so every question here has a time limit, after which the program
//! and all it started are killed.

use std::ffi::OsString;
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::pin::pin;
use std::process::Output;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::{Instant, timeout, timeout_at};

use crate::error::{Error, Result};
use crate::shown::Shown;

/// How long [`Engine::find`] waits for one engine.
const FIND_LIMIT: Duration = Duration::from_secs(10);

/// How long [`presence`] takes at most, for both engines together.
const PRESENCE_LIMIT: Duration = Duration::from_secs(1);

/// How much is kept of what an engine's program prints: whatever stands in
/// for it, it cannot fill apvm's memory.
const KEPT: usize = 64 * 1024;

/// Which platform's images Docker takes. Often `linux/amd64` on Macs, where
/// it would make a build run in a slow emulation.
const PLATFORM: &str = "DOCKER_DEFAULT_PLATFORM";

/// Where the SSH agent listens: only an engine at an `ssh://` address needs it.
const SSH_AGENT: &str = "SSH_AUTH_SOCK";

/// The address of a remote Podman. Docker's (`DOCKER_HOST`, `DOCKER_CONTEXT`)
/// is asked for with [`CONTEXT`].
const PODMAN_ADDRESS: &str = "CONTAINER_HOST";

/// The name of a connection of Podman's. Which of the two counts:
/// [`CONNECTION_FIRST`].
const PODMAN_CONNECTION: &str = "CONTAINER_CONNECTION";

/// From this Podman on [`PODMAN_CONNECTION`] comes before [`PODMAN_ADDRESS`], for
/// sure: 4.4 does it the other way round, 4.9 already like this.
const CONNECTION_FIRST: u32 = 5;

/// Asks a remote Podman for its socket: as the machine it is on names it, not
/// how it is reached.
const REMOTE: [&str; 3] = [
    "info",
    "--format",
    "apvm-remote {{.Host.ServiceIsRemote}} {{.Host.RemoteSocket.Path}}",
];

/// Asks Podman for its connections to other machines: whether it is the
/// default, its address and its name.
const CONNECTIONS: [&str; 5] = [
    "system",
    "connection",
    "list",
    "--format",
    "apvm-connection {{.Default}} {{.URI}} {{.Name}}",
];

/// Starts each line of the answer to [`CONNECTIONS`] that counts.
const CONNECTION_MARK: &str = "apvm-connection ";

/// Asks Docker for its context's name and address, without the engine itself.
/// With `DOCKER_HOST` set these are `default` and that address, which
/// `docker context show` would not tell.
const CONTEXT: [&str; 4] = [
    "context",
    "inspect",
    "--format",
    "apvm-context {{.Name}} {{.Endpoints.docker.Host}}",
];

/// Starts the one line of the answer to [`CONTEXT`] that counts: a wrapper
/// around Docker may print others.
const CONTEXT_MARK: &str = "apvm-context ";

/// Asks Docker's program which engine it works with, by the names of its parts:
/// `Engine;containerd;runc;docker-init;`, but `Podman Engine;Conmon;…` for the
/// service of a Podman, which `--version` does not show.
const SERVER: [&str; 3] = [
    "version",
    "--format",
    "apvm-server {{range .Server.Components}}{{.Name}};{{end}}",
];

/// Starts the one line of the answer to [`SERVER`] that counts.
const SERVER_MARK: &str = "apvm-server ";

/// Asks Podman's program whether it only passes its work on to a Podman
/// elsewhere: always on macOS and Windows, and on Linux with an address or a
/// connection. Then, and only then, it tells a server.
const CLIENT: [&str; 3] = [
    "version",
    "--format",
    "apvm-client {{if .Server}}remote{{else}}local{{end}}",
];

/// Starts the one line of the answer to [`CLIENT`] that counts.
const CLIENT_MARK: &str = "apvm-client ";

/// The options apvm uses that a remote Podman's program does not have, and
/// refuses with `unknown flag`; compared for 4.0, 4.4, 4.9, 5.4 and 5.8.
///
/// `--env-host=false` undoes `env_host = true` in `containers.conf`: with that a
/// container gets the environment of Podman's process, tokens included. A
/// remote one needs no such option: its program ignores the line, and so does
/// the service, which does it only for a program that asks.
const LOCAL_ONLY: [&str; 1] = ["--env-host=false"];

/// The first Podman with all options of `isolation` in [`crate::run`].
const OLDEST_PODMAN: u32 = 4;

/// The cheapest question only a running engine that this user may use can
/// answer: no container has this label.
const ANSWERS: [&str; 4] = ["ps", "-q", "--filter", "label=dev.apvm.none"];

/// Why a command counts as failed although the engine's program ended with 0:
/// what shows that it ran to its end did not come (`run/ended.rs`, and
/// `DONE` of the image's scripts).
///
/// Docker's program tells the engine the end of a command's stdin by closing
/// its half of the connection, at once for a command without any. A relay that
/// then closes the other half too ends the output while the command still runs,
/// and the program takes the exit status that is not there yet for 0. Seen with
/// `DOCKER_HOST=tcp://127.0.0.1:…` from Windows to a Docker in WSL 2, with socat
/// after half a second, and with a proxy that ends a connection without traffic.
pub(crate) const CUT_OFF: &str = "the connection to the engine ended before the command did. \
     A relay or proxy in between does that, such as the one of Windows from 127.0.0.1 to WSL 2: \
     connect without it (an ssh:// address), or run apvm where the engine runs";

/// The two engines apvm works with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Docker, and what serves its program: Docker Desktop, OrbStack, Colima.
    Docker,
    /// Podman by its own program, also when that is called `docker` (package
    /// `podman-docker`). Never by Docker's: see [`Error::NotDocker`].
    Podman,
}

impl Kind {
    /// Both, in the order they are looked for.
    pub const ALL: [Self; 2] = [Self::Docker, Self::Podman];

    /// Its name, which is also its program's: `docker`, `podman`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    /// The engine behind a program, from the first line of its `--version`
    /// that is `Docker version 29.…` or `podman version 5.…`. The program's
    /// name only decides when none is.
    ///
    /// # Arguments
    ///
    /// * `name` - The engine the program is named after
    /// * `version` - Its stdout
    fn of(name: Self, version: &[u8]) -> Self {
        Self::told(version).map_or(name, |(kind, _)| kind)
    }

    /// The engine and the version in the answer to `--version`: see
    /// [`Self::of`].
    ///
    /// # Arguments
    ///
    /// * `version` - Its stdout
    ///
    /// # Returns
    ///
    /// `None` if no line has them.
    fn told(version: &[u8]) -> Option<(Self, String)> {
        let version = String::from_utf8_lossy(version).to_lowercase();
        version.lines().find_map(|line| {
            let (program, number) = line.trim().split_once(" version ")?;
            // `podman-remote` too
            let named = |kind: &Self| program.split('-').next() == Some(kind.name());
            let kind = Self::ALL.into_iter().find(named)?;
            Some((kind, number.to_string()))
        })
    }
}

/// [`Kind::name`].
impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What advice about containers has to know ([`presence`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// This engine can be used now.
    Usable(Kind),
    /// This one is installed, but gave no usable answer in time: it is stopped,
    /// slow, hangs, is broken, or this user may not use it.
    Silent(Kind),
    /// None is installed that a build could use: also when there is only a
    /// Podman that is too old.
    Absent {
        /// The engine the user chose: then only that one is missing or too old.
        wanted: Option<Kind>,
    },
    /// Docker's program is there, but works with another engine
    /// ([`Error::NotDocker`]), and there is no Podman that a build could use.
    Foreign {
        /// As for [`Self::Absent`]: then Podman was not looked for.
        wanted: Option<Kind>,
    },
}

impl Presence {
    /// Whether there is nothing to start or to wait for: another engine is
    /// needed, or other settings.
    const fn is_useless(self) -> bool {
        matches!(self, Self::Absent { .. } | Self::Foreign { .. })
    }
}

/// Whether there is an engine, for advice only: it takes at most a second and
/// never fails.
///
/// Drop it, and every program it started is killed.
///
/// # Arguments
///
/// * `wanted` - The engine the user chose; `None`: Docker, else Podman
/// * `credentials` - As for [`Engine::find`]
///
/// # Returns
///
/// The engine [`Engine::find`] would take if it is usable, else the first one
/// that is installed.
pub async fn presence(wanted: Option<Kind>, credentials: &[&str]) -> Presence {
    Search::from_env(credentials).presence(wanted).await
}

/// An engine that answered, and how to run its program.
#[derive(Debug, Clone)]
pub struct Engine {
    /// Its program.
    program: PathBuf,
    /// Which one it is.
    kind: Kind,
    /// Docker's context, unless it is `default`.
    context: Option<Shown>,
    /// Where it listens, if known.
    address: Option<Shown>,
    /// Whether it is a Podman whose program only passes its work on
    /// ([`CLIENT`]).
    is_remote: bool,
    /// Whether it is reached by SSH although [`Self::address`] does not tell.
    is_maybe_by_ssh: bool,
    /// Why the search did not take the engine that comes before it.
    passed_over: Option<Error>,
    /// Environment variables its program does not get.
    credentials: Vec<String>,
}

impl Engine {
    /// The first engine that can be used: Docker, else Podman. An engine that
    /// gives no answer is given up after 10 s.
    ///
    /// Drop it, and every program it started is killed.
    ///
    /// # Arguments
    ///
    /// * `wanted` - The engine the user chose: then the only one tried
    /// * `credentials` - Names of the environment variables with apvm's
    ///   credentials, which no program of an engine ever gets. `SSH_AUTH_SOCK`
    ///   is always one of them, but for an engine at an `ssh://` address
    ///
    /// # Errors
    ///
    /// [`Error::NoEngine`] when none is installed. When none can be used,
    /// [`Error::NoPermission`], [`Error::NotRunning`], [`Error::NotDocker`] or
    /// [`Error::TooOld`] about the first one that is installed. But when
    /// Docker's program works with another engine, about Podman if that is
    /// installed: its own program is the way out then.
    pub async fn find(wanted: Option<Kind>, credentials: &[&str]) -> Result<Self> {
        Search::from_env(credentials).find(wanted).await
    }

    /// An engine that was not asked anything yet.
    ///
    /// # Arguments
    ///
    /// * `program` - Its program
    /// * `kind` - Which one it is, as far as its name tells
    /// * `credentials` - Names of variables it does not get
    pub(crate) const fn new(program: PathBuf, kind: Kind, credentials: Vec<String>) -> Self {
        Self {
            program,
            kind,
            context: None,
            address: None,
            is_remote: false,
            is_maybe_by_ssh: false,
            passed_over: None,
            credentials,
        }
    }

    /// The same as a remote Podman, for tests that do not look for it.
    #[cfg(all(test, unix))]
    pub(crate) fn into_remote(mut self) -> Self {
        self.is_remote = true;
        self
    }

    /// Which engine it is.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// The name of Docker's context if it is not `default`, for the user: it
    /// may be another machine, which then gets the sources.
    #[must_use]
    pub const fn context(&self) -> Option<&Shown> {
        self.context.as_ref()
    }

    /// Where it listens, such as `unix:///var/run/docker.sock` or
    /// `ssh://[REDACTED]@example.test`, always without the user. `None` if
    /// that is not known for sure, and for a Podman that is no remote one.
    #[must_use]
    pub const fn address(&self) -> Option<&Shown> {
        self.address.as_ref()
    }

    /// Whether it is, or may be, on another machine, which then gets the
    /// sources: also when its [`Self::address`] is not known.
    ///
    /// Podman's virtual machine is a part of this one. A `tcp://` address of
    /// this machine counts as another one, as a tunnel may start there.
    #[must_use]
    pub fn is_elsewhere(&self) -> bool {
        match &self.address {
            Some(address) => !is_here(self.kind, address.as_str()),
            None => self.is_remote,
        }
    }

    /// Why [`Self::find`] did not take the engine that it looks for before this
    /// one; `None` if there was no such engine or it was not asked.
    pub(crate) const fn passed_over(&self) -> Option<&Error> {
        self.passed_over.as_ref()
    }

    /// Finds out where a Podman is that was found to be usable: for one that is
    /// no remote one nowhere, whatever the environment names.
    ///
    /// Two questions at most; without an answer the address is not known.
    ///
    /// # Arguments
    ///
    /// * `named` - What the environment names
    /// * `major` - Its version
    /// * `deadline` - When a question is given up
    async fn locate(&mut self, named: Named<'_>, major: u32, deadline: Instant) {
        let was_by_ssh = self.is_reached_by_ssh();
        self.address = match self.is_remote {
            true => self.destination(named, major, deadline).await,
            false => None,
        };
        self.is_maybe_by_ssh = was_by_ssh && self.is_remote && self.address.is_none();
    }

    /// The address a remote Podman's program works with, in Podman's own order
    /// (`setupRemoteConnection`); `None` rather than one that may be wrong.
    ///
    /// # Arguments
    ///
    /// As for [`Self::locate`]
    async fn destination(&self, named: Named<'_>, major: u32, deadline: Instant) -> Option<Shown> {
        let ask = async |args| {
            let answer = self.ask(args, deadline).await.ok()?;
            let told = String::from_utf8_lossy(&answer.stdout).into_owned();
            answer.status.success().then_some(told)
        };
        match (named.connection, named.address) {
            (None, Some(address)) => return Some(Shown::line(address)),
            (Some(_), Some(_)) if major < CONNECTION_FIRST => return None,
            _ => {}
        }
        let connections = ask(&CONNECTIONS).await?;
        if named.connection.is_none() && !connections.contains(CONNECTION_MARK) {
            // Then it works with the usual socket of this machine
            return remote_socket(&ask(&REMOTE).await?);
        }
        address_of(&connections, named.connection)
    }

    /// The one way to run the engine's program: without credentials and
    /// without `DOCKER_DEFAULT_PLATFORM`. The rest of the environment stays,
    /// as the program finds its engine and its settings with it.
    ///
    /// Run it with [`apvm_process::spawn`] or a function on top of it, so
    /// that it ends with the work it is for.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut command = apvm_process::command(&self.program);
        command.env_remove(PLATFORM);
        for name in &self.credentials {
            if name != SSH_AGENT {
                command.env_remove(name);
            }
        }
        if !self.is_reached_by_ssh() {
            command.env_remove(SSH_AGENT);
        }
        command
    }

    /// The engine's `run`, the one way to start a container.
    ///
    /// A remote Podman does not get what its program does not know
    /// ([`LOCAL_ONLY`]), but `--remote` before `run`: minutes may have passed
    /// since it was asked, and a program that meanwhile works with this machine
    /// would start a container without those options. With `--remote` it takes
    /// the same connection as before, or fails.
    ///
    /// # Arguments
    ///
    /// * `args` - The options of `run`, the image, and the command
    pub(crate) fn run<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> Command {
        let mut run = self.command();
        if self.is_remote {
            run.arg("--remote");
        }
        let is_known = |arg: &&str| !(self.is_remote && LOCAL_ONLY.contains(arg));
        run.arg("run").args(args.into_iter().filter(is_known));
        run
    }

    /// Whether its program connects with SSH, and may need the agent.
    fn is_reached_by_ssh(&self) -> bool {
        let scheme = self
            .address
            .as_ref()
            .and_then(|it| it.as_str().split_once("://"));
        self.is_maybe_by_ssh || scheme.is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("ssh"))
    }

    /// Finds out which engine the program is, where it listens, whether it can
    /// be used, for Docker's which engine answers it, and for Podman's whether
    /// it is a remote one, and where.
    ///
    /// # Arguments
    ///
    /// * `named` - What the environment names for Podman
    /// * `deadline` - When it is given up
    ///
    /// # Errors
    ///
    /// [`Error::NoPermission`], [`Error::NotRunning`], [`Error::NotDocker`],
    /// [`Error::TooOld`].
    async fn probe(mut self, named: Named<'_>, deadline: Instant) -> Result<Self> {
        let version = self.ask(&["--version"], deadline).await?;
        self.kind = Kind::of(self.kind, &version.stdout);
        if self.kind == Kind::Docker {
            self.set_context(&self.ask(&CONTEXT, deadline).await?);
            self.answer(&ANSWERS, deadline).await?;
            refuse_other_server(&self.answer(&SERVER, deadline).await?)?;
            return Ok(self);
        }
        let major = self.set_podman(&version, named.address)?;
        self.answer(&ANSWERS, deadline).await?;
        self.is_remote = is_remote(&self.answer(&CLIENT, deadline).await?)?;
        self.locate(named, major, deadline).await;
        Ok(self)
    }

    /// [`Self::probe`] for who cannot wait: the same questions in two rounds
    /// instead of four, as each may take long to start (Windows with a virus
    /// scanner). The second one needs the first: which engine it is, and whether
    /// it may get the SSH agent. Where a remote Podman is stays open.
    ///
    /// # Arguments
    ///
    /// * `podman_address` - The address the environment gives Podman
    /// * `deadline` - When it is given up
    ///
    /// # Errors
    ///
    /// As for [`Self::probe`]
    async fn probe_at_once(
        mut self,
        podman_address: Option<&str>,
        deadline: Instant,
    ) -> Result<Self> {
        // Only Docker has a context: a program named after it most likely is
        let context = async {
            match self.kind {
                Kind::Docker => Some(self.ask(&CONTEXT, deadline).await),
                Kind::Podman => None,
            }
        };
        let (version, context) = tokio::join!(self.ask(&["--version"], deadline), context);
        let version = version?;
        self.kind = Kind::of(self.kind, &version.stdout);
        if self.kind == Kind::Podman {
            self.set_podman(&version, podman_address)?;
            let (_, client) = tokio::try_join!(
                self.answer(&ANSWERS, deadline),
                self.answer(&CLIENT, deadline)
            )?;
            self.is_remote = is_remote(&client)?;
            return Ok(self);
        }
        let context = match context {
            Some(context) => context?,
            None => self.ask(&CONTEXT, deadline).await?,
        };
        self.set_context(&context);
        let (_, server) = tokio::try_join!(
            self.answer(&ANSWERS, deadline),
            self.answer(&SERVER, deadline)
        )?;
        refuse_other_server(&server)?;
        Ok(self)
    }

    /// Takes Docker's context and address from its answer to [`CONTEXT`]. If
    /// that failed, so will the next question, which tells why.
    fn set_context(&mut self, answer: &Output) {
        if answer.status.success() {
            let answer = String::from_utf8_lossy(&answer.stdout);
            (self.context, self.address) = parse_context(&answer);
        }
    }

    /// Takes the address the environment gives Podman, for the first questions
    /// ([`Self::locate`]).
    ///
    /// # Arguments
    ///
    /// * `version` - Its answer to `--version`
    /// * `address` - The address
    ///
    /// # Returns
    ///
    /// Its version, as [`refuse_old_podman`].
    ///
    /// # Errors
    ///
    /// Those of [`refuse_old_podman`].
    fn set_podman(&mut self, version: &Output, address: Option<&str>) -> Result<u32> {
        let major = refuse_old_podman(version)?;
        self.address = address.map(Shown::line);
        Ok(major)
    }

    /// The stdout of a question that only a running engine can answer.
    ///
    /// # Arguments
    ///
    /// * `args`, `deadline` - As for [`Self::ask`]
    ///
    /// # Errors
    ///
    /// [`Error::NoPermission`], [`Error::NotRunning`].
    async fn answer(&self, args: &[&str], deadline: Instant) -> Result<String> {
        let answer = self.ask(args, deadline).await?;
        if !answer.status.success() {
            return Err(refused(self.kind, message(&answer)));
        }
        Ok(String::from_utf8_lossy(&answer.stdout).into_owned())
    }

    /// Runs the program with `args` to its end.
    ///
    /// # Arguments
    ///
    /// * `args` - The arguments
    /// * `deadline` - When it is given up and killed
    ///
    /// # Errors
    ///
    /// [`Error::NotRunning`] when it cannot be started or does not end in
    /// time. How it ended is for the caller to judge.
    async fn ask(&self, args: &[&str], deadline: Instant) -> Result<Output> {
        let mut command = self.command();
        let running = apvm_process::output_tail(command.args(args), KEPT);
        let detail = match timeout_at(deadline, running).await {
            Ok(Ok(tail)) => return Ok(tail.output),
            Ok(Err(error)) => Shown::text(&error.to_string()),
            Err(_) => Shown::text(&format!("no answer within {} s", FIND_LIMIT.as_secs())),
        };
        Err(Error::NotRunning {
            engine: self.kind,
            detail,
        })
    }
}

/// What the environment names for Podman, if anything.
#[derive(Clone, Copy)]
struct Named<'a> {
    /// The address of an engine ([`PODMAN_ADDRESS`]).
    address: Option<&'a str>,
    /// A connection ([`PODMAN_CONNECTION`]).
    connection: Option<&'a str>,
}

/// Where engines are looked for, and what of the environment matters to them.
/// Read in one place, so that tests need not change their own environment.
struct Search<'a> {
    /// The folders with programs (`PATH`).
    path: Option<OsString>,
    /// Podman's address ([`PODMAN_ADDRESS`]).
    podman_address: Option<String>,
    /// The name of Podman's connection ([`PODMAN_CONNECTION`]).
    podman_connection: Option<String>,
    /// Names of variables no engine gets.
    credentials: &'a [&'a str],
    /// How long [`Self::presence`] may take: [`PRESENCE_LIMIT`] but in tests.
    presence_limit: Duration,
}

impl<'a> Search<'a> {
    /// The search in apvm's own environment.
    ///
    /// # Arguments
    ///
    /// * `credentials` - Names of variables no engine gets
    fn from_env(credentials: &'a [&'a str]) -> Self {
        // Podman takes an empty one for none
        let filled = |name| std::env::var(name).ok().filter(|it| !it.is_empty());
        Self {
            path: std::env::var_os("PATH"),
            podman_address: filled(PODMAN_ADDRESS),
            podman_connection: filled(PODMAN_CONNECTION),
            credentials,
            presence_limit: PRESENCE_LIMIT,
        }
    }

    /// The program of an engine, not asked anything yet.
    ///
    /// # Arguments
    ///
    /// * `name` - The engine whose program is looked for
    ///
    /// # Returns
    ///
    /// `None` if it is not installed.
    fn installed(&self, name: Kind) -> Option<Engine> {
        // Only for relative folders in `PATH`
        let here = std::env::current_dir().unwrap_or_default();
        let program = which::which_in(name.name(), self.path.as_ref(), here).ok()?;
        let credentials = self.credentials.iter().map(ToString::to_string).collect();
        Some(Engine::new(program, name, credentials))
    }

    /// The installed ones of the engines that may be used, in their order.
    ///
    /// # Arguments
    ///
    /// * `wanted` - The only one that may be used, if any
    fn candidates(&self, wanted: Option<Kind>) -> impl Iterator<Item = Engine> {
        Kind::ALL
            .into_iter()
            .filter(move |&kind| wanted.is_none_or(|wanted| wanted == kind))
            .filter_map(|kind| self.installed(kind))
    }

    /// [`Engine::find`]: one after the other. The engine found knows why the one
    /// before it was not taken.
    async fn find(&self, wanted: Option<Kind>) -> Result<Engine> {
        let named = Named {
            address: self.podman_address.as_deref(),
            connection: self.podman_connection.as_deref(),
        };
        let mut reason = None;
        for engine in self.candidates(wanted) {
            let deadline = Instant::now() + FIND_LIMIT;
            match engine.probe(named, deadline).await {
                Ok(engine) => {
                    return Ok(Engine {
                        passed_over: reason,
                        ..engine
                    });
                }
                // The first one counts, unless the next one is its way out
                Err(error) => match reason {
                    None | Some(Error::NotDocker { .. }) => reason = Some(error),
                    Some(_) => {}
                },
            }
        }
        Err(reason.unwrap_or(Error::NoEngine { wanted }))
    }

    /// [`presence()`]: the second engine is asked when the first one failed or
    /// took half of the time, all before one deadline. A healthy Docker is
    /// sooner, and Podman is left alone.
    async fn presence(&self, wanted: Option<Kind>) -> Presence {
        let deadline = Instant::now() + self.presence_limit;
        let ask = async |engine: Engine| {
            let named = engine.kind;
            let address = self.podman_address.as_deref();
            match engine.probe_at_once(address, deadline).await {
                Ok(engine) => Presence::Usable(engine.kind),
                Err(Error::NotDocker { .. }) => Presence::Foreign { wanted },
                Err(Error::TooOld { .. }) => Presence::Absent { wanted },
                Err(error) => Presence::Silent(error.engine().unwrap_or(named)),
            }
        };
        let mut candidates = self.candidates(wanted);
        let Some(first) = candidates.next() else {
            return Presence::Absent { wanted };
        };
        let Some(second) = candidates.next() else {
            return ask(first).await;
        };
        let mut first = pin!(ask(first));
        let (first, second) = match timeout(self.presence_limit / 2, first.as_mut()).await {
            Ok(usable @ Presence::Usable(_)) => return usable,
            Ok(silent) => (silent, ask(second).await),
            Err(_) => tokio::join!(first, ask(second)),
        };
        match (first, second) {
            (Presence::Usable(_), _) => first,
            (_, Presence::Usable(_)) => second,
            _ if first.is_useless() && !second.is_useless() => second,
            _ => first,
        }
    }
}

/// The context and the address in the answer to [`CONTEXT`].
///
/// # Arguments
///
/// * `answer` - What Docker printed
///
/// # Returns
///
/// The context only if it is not `default`, and what was not told as `None`.
fn parse_context(answer: &str) -> (Option<Shown>, Option<Shown>) {
    let line = answer
        .lines()
        .find_map(|line| line.strip_prefix(CONTEXT_MARK));
    let answer = line.unwrap_or_default().trim();
    let (name, address) = answer.split_once(' ').unwrap_or((answer, ""));
    let filled = |text: &str| (!text.is_empty()).then(|| Shown::line(text));
    (
        filled(name).filter(|name| name.as_str() != "default"),
        filled(address),
    )
}

/// The socket in the answer to [`REMOTE`], if that Podman is a remote one.
///
/// # Arguments
///
/// * `answer` - What Podman printed
fn remote_socket(answer: &str) -> Option<Shown> {
    let told = |line: &str| {
        let socket = line.strip_prefix("apvm-remote true ")?.trim();
        socket.starts_with("unix://").then(|| Shown::line(socket))
    };
    answer.lines().find_map(told)
}

/// Whether an address is one of this machine: a socket, a pipe or a
/// descriptor, and for Podman also its virtual machine, which macOS and Windows
/// have: it is reached by SSH at a port of this machine.
///
/// # Arguments
///
/// * `kind` - The engine
/// * `address` - Its address
fn is_here(kind: Kind, address: &str) -> bool {
    let Some((scheme, rest)) = address.split_once("://") else {
        return false;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "unix" | "npipe" | "fd" => true,
        "ssh" => kind == Kind::Podman && is_loopback(rest),
        _ => false,
    }
}

/// Whether the host of an address is this machine by its name or number.
///
/// # Arguments
///
/// * `rest` - The address after its scheme: `user@host:port/path`
fn is_loopback(rest: &str) -> bool {
    let start = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = start.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    host.eq_ignore_ascii_case("localhost") || host.parse().is_ok_and(|ip: IpAddr| ip.is_loopback())
}

/// The address in the answer to [`CONNECTIONS`] that Podman uses.
///
/// # Arguments
///
/// * `answer` - What Podman printed
/// * `wanted` - The connection's name; `None`: the default one
fn address_of(answer: &str, wanted: Option<&str>) -> Option<Shown> {
    let address = |line: &str| {
        let line = line.strip_prefix(CONNECTION_MARK)?;
        let (is_default, line) = line.split_once(' ')?;
        let (address, name) = line.split_once(' ')?;
        let is_it = wanted.map_or(is_default == "true", |wanted| wanted == name.trim_end());
        is_it.then(|| Shown::line(address))
    };
    answer.lines().find_map(address)
}

/// Refuses a Podman before 4.0, whoever named it: it lacks options that keep a
/// container apart from its machine (`--unsetenv-all`), and works with this
/// machine even if the environment names another one.
///
/// # Arguments
///
/// * `version` - Its answer to `--version`
///
/// # Returns
///
/// The first number of its version.
///
/// # Errors
///
/// [`Error::TooOld`]; [`Error::NotRunning`] when it does not tell its version.
fn refuse_old_podman(version: &Output) -> Result<u32> {
    let told = Kind::told(&version.stdout).map(|(_, number)| number);
    let major = told
        .as_deref()
        .and_then(|number| number.split('.').next()?.parse::<u32>().ok());
    match (told, major) {
        (_, Some(major)) if major >= OLDEST_PODMAN => Ok(major),
        (Some(number), Some(_)) => Err(Error::TooOld {
            version: Shown::line(&number),
        }),
        _ => Err(Error::NotRunning {
            engine: Kind::Podman,
            detail: Shown::text(&format!("its version is not known: {}", message(version))),
        }),
    }
}

/// Whether Podman's program is a remote one.
///
/// # Arguments
///
/// * `answer` - What it printed for [`CLIENT`]
///
/// # Errors
///
/// [`Error::NotRunning`] when it does not tell: taken for a local one, no
/// container might start; for a remote one, this machine's environment might
/// get into every container.
fn is_remote(answer: &str) -> Result<bool> {
    let mut lines = answer.lines();
    match lines.find_map(|line| line.trim().strip_prefix(CLIENT_MARK)) {
        Some("remote") => Ok(true),
        Some("local") => Ok(false),
        _ => Err(Error::NotRunning {
            engine: Kind::Podman,
            detail: Shown::text("it does not tell whether it works with another machine"),
        }),
    }
}

/// Refuses Docker's program when it works with another engine, such as the
/// service of a Podman (`DOCKER_HOST`, Podman Desktop's "Docker compatibility"):
/// that has settings of its own which only Podman's program has options against,
/// and Docker's cannot even tell that they are there.
///
/// # Arguments
///
/// * `answer` - What it printed for [`SERVER`]
///
/// # Errors
///
/// [`Error::NotDocker`], also when it does not tell.
fn refuse_other_server(answer: &str) -> Result<()> {
    let line = answer
        .lines()
        .find_map(|line| line.trim().strip_prefix(SERVER_MARK));
    let parts: Vec<&str> = line
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let server = match parts[..] {
        ["Engine", _, ..] => return Ok(()),
        // For a server that names no parts Docker's program adds this one
        ["Engine"] | [] => None,
        [other, ..] => Some(Shown::line(other)),
    };
    Err(Error::NotDocker { server })
}

/// The error for an engine that answered with a failure.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `detail` - What it said
fn refused(engine: Kind, detail: Shown) -> Error {
    // Docker's own words, before and since 29, for a socket that refuses the
    // user. "permission denied" alone may be about any file, and the advice
    // for this error is to join a group as powerful as root
    const REFUSED: &str = "permission denied while trying to connect to the docker ";
    if engine == Kind::Docker && detail.as_str().to_lowercase().contains(REFUSED) {
        return Error::NoPermission { detail };
    }
    Error::NotRunning { engine, detail }
}

/// What a program that failed said: its stderr, else its stdout (as Docker's
/// stand-in in a WSL distribution without Docker), else its exit status.
///
/// # Arguments
///
/// * `answer` - How it ended
pub(crate) fn message(answer: &Output) -> Shown {
    [&answer.stderr, &answer.stdout]
        .into_iter()
        .map(|said| Shown::text(&String::from_utf8_lossy(said)))
        .find(|said| !said.as_str().is_empty())
        .unwrap_or_else(|| Shown::text(&answer.status.to_string()))
}

#[cfg(all(test, unix))]
mod search_tests;
#[cfg(test)]
mod tests;

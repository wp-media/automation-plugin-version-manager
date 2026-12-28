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

/// The name of a connection of Podman's: comes before [`PODMAN_ADDRESS`].
pub(crate) const PODMAN_CONNECTION: &str = "CONTAINER_CONNECTION";

/// Asks Podman whether it works with another machine, and for its socket
/// there: as that machine names it, not how it is reached.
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

/// The cheapest question only a running engine that this user may use can
/// answer: no container has this label.
const ANSWERS: [&str; 4] = ["ps", "-q", "--filter", "label=dev.apvm.none"];

/// The two engines apvm works with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Docker, and what serves its program: Docker Desktop, OrbStack, Colima.
    Docker,
    /// Podman, also when its program is called `docker` (package
    /// `podman-docker`).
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
        let version = String::from_utf8_lossy(version).to_lowercase();
        let said = |line: &str| {
            let (program, _) = line.trim_start().split_once(" version ")?;
            // `podman-remote` too
            let named = |kind: &Self| program.split('-').next() == Some(kind.name());
            Self::ALL.into_iter().find(named)
        };
        version.lines().find_map(said).unwrap_or(name)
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
    /// This one is installed, but not usable now: it is stopped, hangs, is
    /// broken, or this user may not use it.
    Silent(Kind),
    /// None is installed.
    Absent,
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
    /// [`Error::NoPermission`] or [`Error::NotRunning`] about the first one
    /// that is installed.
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
            credentials,
        }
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
    /// `ssh://[REDACTED]@example.test`, always without the user; `None` if
    /// that is not known, which for Podman is the usual case: a remote one is
    /// asked by `locate` only.
    #[must_use]
    pub const fn address(&self) -> Option<&Shown> {
        self.address.as_ref()
    }

    /// Finds out where a remote Podman is that the user made the default (on
    /// macOS and Windows: its virtual machine), which nothing else tells. Two
    /// questions, 10 s at most; without an answer nothing changes.
    ///
    /// # Arguments
    ///
    /// * `connection` - The connection the environment names
    ///   ([`PODMAN_CONNECTION`])
    pub(crate) async fn locate(&mut self, connection: Option<&str>) {
        let connection = connection.filter(|name| !name.is_empty());
        if self.kind == Kind::Docker || (self.address.is_some() && connection.is_none()) {
            return;
        }
        let deadline = Instant::now() + FIND_LIMIT;
        let ask = async |args| {
            let answer = self.ask(args, deadline).await.ok()?;
            let told = String::from_utf8_lossy(&answer.stdout).into_owned();
            answer.status.success().then_some(told)
        };
        let Some(socket) = ask(&REMOTE).await.as_deref().and_then(remote_socket) else {
            return;
        };
        let connections = ask(&CONNECTIONS).await.unwrap_or_default();
        self.address = Some(address_of(&connections, connection).unwrap_or(socket));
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

    /// Whether its program connects with SSH, and may need the agent.
    fn is_reached_by_ssh(&self) -> bool {
        const SCHEME: &str = "ssh://";
        let address = self.address.as_ref().map_or("", Shown::as_str);
        let scheme = address.get(..SCHEME.len());
        scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
    }

    /// Finds out which engine the program is, where it listens, and whether
    /// it can be used.
    ///
    /// # Arguments
    ///
    /// * `named` - Which Podman the environment names, if any
    /// * `deadline` - When it is given up
    ///
    /// # Errors
    ///
    /// [`Error::NoPermission`], [`Error::NotRunning`].
    async fn probe(mut self, named: &Named, deadline: Instant) -> Result<Self> {
        let version = self.ask(&["--version"], deadline).await?;
        self.kind = Kind::of(self.kind, &version.stdout);
        match self.kind {
            Kind::Docker => {
                // If it fails, so will the next question, which tells why
                let context = self.ask(&CONTEXT, deadline).await?;
                if context.status.success() {
                    let answer = String::from_utf8_lossy(&context.stdout);
                    (self.context, self.address) = parse_context(&answer);
                }
            }
            Kind::Podman => {
                // It would work with another engine than the user named
                if let Some(detail) = named.is_ignored_by(&version.stdout) {
                    let engine = self.kind;
                    return Err(Error::NotRunning { engine, detail });
                }
                self.address = named.address.as_deref().map(Shown::line);
            }
        }
        let answer = self.ask(&ANSWERS, deadline).await?;
        if answer.status.success() {
            Ok(self)
        } else {
            Err(refused(self.kind, message(&answer)))
        }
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

/// The Podman that the environment names: as a rule on another machine.
#[derive(Debug, Default)]
struct Named {
    /// Its address ([`PODMAN_ADDRESS`]).
    address: Option<String>,
    /// The name of its connection ([`PODMAN_CONNECTION`]).
    connection: Option<String>,
}

impl Named {
    /// Whether the installed Podman takes no notice of this: before 4.0 it
    /// works with this machine all the same.
    ///
    /// # Arguments
    ///
    /// * `version` - The stdout of its `--version`
    ///
    /// # Returns
    ///
    /// What to tell the user then.
    fn is_ignored_by(&self, version: &[u8]) -> Option<Shown> {
        let names = [
            (PODMAN_CONNECTION, &self.connection),
            (PODMAN_ADDRESS, &self.address),
        ];
        let is_set = |value: &str| !value.is_empty();
        let mut set = names
            .iter()
            .filter(|(_, value)| value.as_deref().is_some_and(is_set));
        let (name, _) = set.next()?;
        let version = String::from_utf8_lossy(version);
        let number = |line: &str| Some(line.split_once(" version ")?.1.trim().to_string());
        let number = version.lines().find_map(number)?;
        let major: u32 = number.split('.').next()?.parse().ok()?;
        (major < 4).then(|| {
            Shown::line(&format!(
                "Podman {number} ignores {name}, which names another one: that needs Podman 4"
            ))
        })
    }
}

/// Where engines are looked for, and what of the environment matters to them.
/// Read in one place, so that tests need not change their own environment.
struct Search<'a> {
    /// The folders with programs (`PATH`).
    path: Option<OsString>,
    /// Which Podman the environment names.
    podman: Named,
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
        Self {
            path: std::env::var_os("PATH"),
            podman: Named {
                address: std::env::var(PODMAN_ADDRESS).ok(),
                connection: std::env::var(PODMAN_CONNECTION).ok(),
            },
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

    /// [`Engine::find`]: one after the other.
    async fn find(&self, wanted: Option<Kind>) -> Result<Engine> {
        let mut first_error = None;
        for engine in self.candidates(wanted) {
            let deadline = Instant::now() + FIND_LIMIT;
            match engine.probe(&self.podman, deadline).await {
                Ok(engine) => return Ok(engine),
                Err(error) => _ = first_error.get_or_insert(error),
            }
        }
        Err(first_error.unwrap_or(Error::NoEngine { wanted }))
    }

    /// [`presence()`]: the second engine is asked when the first one failed or
    /// took half of the time, all before one deadline. A healthy Docker is
    /// sooner, and Podman is left alone.
    async fn presence(&self, wanted: Option<Kind>) -> Presence {
        let deadline = Instant::now() + self.presence_limit;
        let ask = async |engine: Engine| {
            let named = engine.kind;
            match engine.probe(&self.podman, deadline).await {
                Ok(engine) => Presence::Usable(engine.kind),
                Err(error) => Presence::Silent(error.engine().unwrap_or(named)),
            }
        };
        let mut candidates = self.candidates(wanted);
        let Some(first) = candidates.next() else {
            return Presence::Absent;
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
            (Presence::Silent(_), Presence::Usable(_)) => second,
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
    let told = |line: &str| line.strip_prefix("apvm-remote true ").map(Shown::line);
    answer.lines().find_map(told)
}

/// The address in the answer to [`CONNECTIONS`] that Podman uses.
///
/// # Arguments
///
/// * `answer` - What Podman printed
/// * `wanted` - The connection's name; `None`: the default one
fn address_of(answer: &str, wanted: Option<&str>) -> Option<Shown> {
    let address = |line: &str| {
        let line = line.strip_prefix("apvm-connection ")?;
        let (is_default, line) = line.split_once(' ')?;
        let (address, name) = line.split_once(' ')?;
        let is_it = wanted.map_or(is_default == "true", |wanted| wanted == name.trim_end());
        is_it.then(|| Shown::line(address))
    };
    answer.lines().find_map(address)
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

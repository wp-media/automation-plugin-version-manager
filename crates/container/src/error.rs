//! Why there is no container build. All texts are here: what a user reads is
//! written once, the same for the CLI and Node.js, and so names no option of
//! either.
//!
//! None of them sends anybody from a container to building untrusted code on
//! the system: where that is the way out, the text tells what it means.

use crate::{Kind, Php, engine::CUT_OFF, shown::Shown};

/// The result of this crate's functions.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a build cannot run in a container, or did not end well there. A
/// command of the build that fails is none of these.
///
/// Every text of others in it is a [`Shown`], safe to print. Not
/// `non_exhaustive`: the front ends list every [`reason`](Self::reason), and
/// must not miss a new one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// apvm itself runs in a container ([`crate::inside_container`]).
    #[error(
        "apvm runs inside a container, where it does not start another one: \
         build here, without asking for a container"
    )]
    InsideContainer,

    /// Neither engine is installed, or not the chosen one.
    #[error("{}", no_engine(*wanted))]
    NoEngine {
        /// The engine the user chose, if any.
        wanted: Option<Kind>,
    },

    /// The user chose an engine that this apvm does not know. For the caller,
    /// who read the choice; the text does not repeat it.
    #[error(
        "the chosen container engine is neither docker nor podman: \
         choose one of them, or no engine"
    )]
    UnknownEngine,

    /// An engine is installed, but fails or does not answer in time.
    #[error(
        "{engine} is installed but does not answer: {detail}\n\
         Start it (Docker Desktop, OrbStack or Colima: open or start it; \
         Linux: sudo systemctl start docker; \
         Podman on macOS or Windows: podman machine start) and try again"
    )]
    NotRunning {
        /// The engine.
        engine: Kind,
        /// What it said.
        detail: Shown,
    },

    /// Docker runs, and this user may not use it.
    #[error(
        "your user may not use Docker (no access to its socket): {detail}\n{}",
        access_advice(std::env::consts::OS)
    )]
    NoPermission {
        /// What Docker said.
        detail: Shown,
    },

    /// Docker's program works with another engine, or does not tell with which:
    /// then nobody knows what a container gets of the machine.
    #[error("{}", not_docker(server.as_ref()))]
    NotDocker {
        /// What the engine calls itself, such as `Podman Engine`.
        server: Option<Shown>,
    },

    /// A Podman without all options that a build needs.
    #[error("podman {version} is too old: container builds need Podman 4.0 or newer, or Docker")]
    TooOld {
        /// Its version.
        version: Shown,
    },

    /// An image could not be made.
    #[error(
        "the build image could not be made ({engine}, PHP {php}): {detail}{}",
        cause.advice(*engine)
    )]
    Image {
        /// The engine.
        engine: Kind,
        /// The PHP of the image.
        php: Php,
        /// What the engine, or a program in the container, said.
        detail: Shown,
        /// What that means, as far as it is known.
        cause: ImageCause,
    },

    /// A container did not start.
    #[error("the container could not be started: {detail}{}", start_advice(detail))]
    Start {
        /// The engine.
        engine: Kind,
        /// What it said.
        detail: Shown,
    },

    /// The engine's own settings give a container something of this machine,
    /// and the code to build is not to be trusted with it. For the caller,
    /// who knows whose code it is: [`Container::added_mounts`](crate::run::Container::added_mounts).
    #[error(
        "{engine} gives every container something of this machine: {}. A build of code \
         of others does not start with that: take it out of 'volumes', 'mounts' and 'devices' \
         in containers.conf, or out of mounts.conf, and try again",
        listed(paths)
    )]
    HostMounts {
        /// The engine.
        engine: Kind,
        /// Where it is in the container.
        paths: Vec<Shown>,
    },

    /// The engine's disk is too full for the build.
    #[error("{}", disk_full(*engine, before.as_ref()))]
    DiskFull {
        /// The engine.
        engine: Kind,
        /// What was found before anything was made; `None` when the build
        /// was stopped for it.
        before: Option<Space>,
    },

    /// The container, or a step in it, was ended by something else than the
    /// build.
    #[error("{}", died(step, *killed, *limited))]
    Died {
        /// The engine.
        engine: Kind,
        /// The step's name.
        step: Shown,
        /// Whether only the step was killed (exit status 137), and not the
        /// container.
        killed: bool,
        /// Whether its memory had apvm's limit
        /// ([`Unlimited`](crate::run::Unlimited)).
        limited: bool,
    },

    /// The connection to the engine ended before a step did: nobody knows what
    /// became of it, and nothing of the build is used.
    #[error("'{step}' was cut off: {CUT_OFF}")]
    CutOff {
        /// The engine.
        engine: Kind,
        /// The step's name.
        step: Shown,
    },

    /// The plugin needs a newer PHP than any image has.
    #[error(
        "{plugin} needs PHP {}.{} at this commit, and this apvm has containers \
         for {} to {}: update apvm",
        needs.0, needs.1, Php::ALL[0], Php::ALL[Php::ALL.len() - 1]
    )]
    PhpUnknown {
        /// The plugin.
        plugin: Shown,
        /// The PHP it needs, as major and minor.
        needs: (u32, u32),
    },

    /// The build ended, but without a zip that can be used.
    #[error("the build did not deliver a usable zip: {why}")]
    BadResult {
        /// The engine.
        engine: Kind,
        /// What is wrong with it.
        why: Shown,
    },

    /// apvm has no container build for this plugin.
    #[error(
        "{plugin} cannot be built in a container yet. Leaving out the container builds it on \
         this machine, with your permissions: only for code you trust"
    )]
    NotSupported {
        /// The plugin.
        plugin: Shown,
    },
}

impl Error {
    /// Whether a container did not start because its image is not there, in the
    /// words of Docker 29 and Podman 5.4. Making it again helps then.
    #[must_use]
    pub fn is_missing_image(&self) -> bool {
        const WORDS: [&str; 2] = ["no such image", "image not known"];
        let Self::Start { detail, .. } = self else {
            return false;
        };
        let detail = detail.as_str().to_lowercase();
        WORDS.iter().any(|words| detail.contains(words))
    }

    /// The kind of the failure, for programs: `err.reason` in Node.js.
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        match self {
            Self::InsideContainer => "insideContainer",
            Self::NoEngine { .. } => "noEngine",
            Self::UnknownEngine => "unknownEngine",
            Self::NotRunning { .. } => "notRunning",
            Self::NoPermission { .. } => "noPermission",
            Self::NotDocker { .. } => "notDocker",
            Self::TooOld { .. } => "tooOld",
            Self::Image { .. } => "image",
            Self::Start { .. } => "start",
            Self::HostMounts { .. } => "hostMounts",
            Self::DiskFull { .. } => "diskFull",
            Self::Died { .. } => "died",
            Self::CutOff { .. } => "cutOff",
            Self::PhpUnknown { .. } => "phpUnknown",
            Self::BadResult { .. } => "badResult",
            Self::NotSupported { .. } => "notSupported",
        }
    }

    /// The code in the CLI's JSON: `container_unavailable` when there is no
    /// engine to build with, `container_failed` for everything else.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InsideContainer
            | Self::NoEngine { .. }
            | Self::UnknownEngine
            | Self::NotRunning { .. }
            | Self::NoPermission { .. }
            | Self::NotDocker { .. }
            | Self::TooOld { .. } => "container_unavailable",
            _ => "container_failed",
        }
    }

    /// The engine it is about: the one that failed, or the chosen one that is
    /// not installed. `None` for what was found before any engine was asked.
    #[must_use]
    pub const fn engine(&self) -> Option<Kind> {
        match self {
            Self::NoEngine { wanted } => *wanted,
            Self::NoPermission { .. } | Self::NotDocker { .. } => Some(Kind::Docker),
            Self::TooOld { .. } => Some(Kind::Podman),
            Self::NotRunning { engine, .. }
            | Self::Image { engine, .. }
            | Self::Start { engine, .. }
            | Self::HostMounts { engine, .. }
            | Self::DiskFull { engine, .. }
            | Self::Died { engine, .. }
            | Self::CutOff { engine, .. }
            | Self::BadResult { engine, .. } => Some(*engine),
            Self::InsideContainer
            | Self::UnknownEngine
            | Self::PhpUnknown { .. }
            | Self::NotSupported { .. } => None,
        }
    }
}

/// Why an image could not be made, where the user can do something about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageCause {
    /// Docker Hub's limit of downloads.
    DownloadLimit,
    /// The internet, or a part of it, cannot be reached.
    Network,
    /// A certificate the container does not trust.
    Certificate,
    /// No space left on the engine's disk.
    Disk,
    /// Anything else: the engine's message has to do.
    Other,
}

impl ImageCause {
    /// The line that follows the engine's message, with the newline before
    /// it; empty when there is nothing to advise.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    fn advice(self, engine: Kind) -> String {
        match self {
            Self::DownloadLimit => format!(
                "\nDocker Hub limits downloads per network: try again later, \
                 or log in ({engine} login)"
            ),
            Self::Network => "\nIt needs the internet once, for docker.io, \
                              dl-cdn.alpinelinux.org and getcomposer.org"
                .to_string(),
            Self::Certificate => "\nYour network replaces TLS certificates, \
                                  which the container does not trust"
                .to_string(),
            Self::Disk => format!("\nFree some space ({engine} system df shows what uses it)"),
            Self::Other => String::new(),
        }
    }
}

/// The free space of the engine's disk against what a build needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Space {
    /// The free bytes.
    pub free: u64,
    /// The bytes needed, with the reserve.
    pub needed: u64,
    /// The part of them that has to stay free for the build.
    pub reserve: u64,
    /// The engine's data folder.
    pub path: Shown,
}

/// The text of [`Error::NoEngine`].
///
/// # Arguments
///
/// * `wanted` - The engine the user chose
fn no_engine(wanted: Option<Kind>) -> String {
    match wanted {
        None => "a container build needs Docker or Podman, and neither is installed \
                 (looked for 'docker' and 'podman' on PATH). \
                 Install one (Docker Desktop, OrbStack, Docker Engine, Podman) and try again"
            .to_string(),
        Some(engine) => format!(
            "the chosen container engine {engine} is not installed \
             ('{engine}' is not on PATH): install it, or choose no engine"
        ),
    }
}

/// The text of [`Error::NotDocker`].
///
/// # Arguments
///
/// * `server` - What the engine calls itself
fn not_docker(server: Option<&Shown>) -> String {
    const LEAD_BACK: &str = "let docker work with Docker (DOCKER_HOST, docker context)";
    match server {
        Some(name) if name.as_str().starts_with("Podman") => format!(
            "docker works with Podman here, not with Docker, and a container build would lack a \
             part of what keeps it apart from this machine: use Podman's own program (install \
             'podman', or choose it), or {LEAD_BACK}"
        ),
        Some(name) => format!(
            "docker works with another engine here, not with Docker ({name}), and a container \
             build needs Docker or Podman: install one of them, or {LEAD_BACK}"
        ),
        None => format!(
            "docker does not tell which engine it works with (one for Windows containers does \
             not either), and a container build needs Docker or Podman: install one of them, \
             or {LEAD_BACK}"
        ),
    }
}

/// What to do about [`Error::NoPermission`].
///
/// # Arguments
///
/// * `system` - The operating system, as in [`std::env::consts::OS`]
fn access_advice(system: &str) -> &'static str {
    match system {
        "windows" => {
            "Ask an administrator to add you to the 'docker-users' group, \
             then log in again, or use Podman"
        }
        "macos" => {
            "Docker Desktop, OrbStack and Colima serve the user who started them: \
             start yours, or use Podman"
        }
        _ => {
            "Add yourself to the 'docker' group (sudo usermod -aG docker \"$USER\", \
             then log in again; members of it can become root), \
             or use rootless Docker or Podman"
        }
    }
}

/// The line that follows the engine's message in [`Error::Start`], with the
/// newline before it; empty when there is nothing to advise.
///
/// Podman refuses its own setting `mounts` where apvm mounts something itself
/// (`isolation` in `run.rs`), and names neither.
///
/// # Arguments
///
/// * `detail` - What the engine said
fn start_advice(detail: &Shown) -> &'static str {
    if detail.as_str().contains("duplicate mount destination") {
        "\nA line of 'mounts' in containers.conf puts something in a place where apvm has a \
         folder of the container's own: take it out, and try again"
    } else {
        ""
    }
}

/// Paths with commas between them; of more than five the first ones and their
/// number.
///
/// # Arguments
///
/// * `paths` - The paths
fn listed(paths: &[Shown]) -> String {
    const MOST: usize = 5;
    let shown: Vec<&str> = paths.iter().take(MOST).map(Shown::as_str).collect();
    let rest = paths.len().saturating_sub(MOST);
    let more = if rest > 0 {
        format!(" and {rest} more")
    } else {
        String::new()
    };
    format!("{}{more}", shown.join(", "))
}

/// The text of [`Error::DiskFull`].
///
/// # Arguments
///
/// * `engine` - The engine
/// * `before` - What was found before the build
fn disk_full(engine: Kind, before: Option<&Space>) -> String {
    match before {
        Some(Space {
            free,
            needed,
            reserve,
            path,
        }) => {
            // Rounded up, so it is never the number that is free
            let up = |bytes: u64| size(bytes.saturating_add(step_of(bytes) - 1));
            format!(
                "the engine's disk has {} free ({path}), and making the build image needs {}: \
                 {} for the image, and {} that stay free for the build. \
                 Free some space ({engine} system df shows what uses it)",
                size(*free),
                up(*needed),
                up(needed.saturating_sub(*reserve)),
                up(*reserve),
            )
        }
        None => "the build was stopped: less than 1 GiB is free on the engine's disk".to_string(),
    }
}

/// The text of [`Error::Died`].
///
/// # Arguments
///
/// * `step` - The step's name
/// * `killed` - Whether only the step was killed
/// * `limited` - Whether its memory had apvm's limit
fn died(step: &Shown, killed: bool, limited: bool) -> String {
    if !killed {
        return format!("the container ended during '{step}'");
    }
    let memory = if limited {
        "limit 4 GiB, or less in the engine's virtual machine"
    } else {
        "the engine cannot limit it here, so its machine had none left"
    };
    format!("'{step}' was killed, most likely for memory ({memory})")
}

/// 10⁶ bytes.
const MB: u64 = 1_000_000;
/// 10⁹ bytes.
const GB: u64 = 1_000_000_000;

/// The smallest difference [`size`] shows for that many bytes.
const fn step_of(bytes: u64) -> u64 {
    if bytes < GB { MB } else { GB / 10 }
}

/// `470 MB`, or `1.4 GB` from 1 GB on, rounded down.
///
/// # Arguments
///
/// * `bytes` - The number of bytes
fn size(bytes: u64) -> String {
    if bytes < GB {
        return format!("{} MB", bytes / MB);
    }
    let tenths = bytes / step_of(bytes);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an engine says, as it came.
    fn detail() -> Shown {
        Shown::text("it\u{1b}[2J says\nno\n")
    }

    /// The first part of a text and `detail()` as shown, and the rest.
    fn with_detail(before: &str, after: &str) -> String {
        format!("{before}it\\u{{1b}}[2J says\nno{after}")
    }

    /// Podman's words do not tell where the other mount comes from.
    #[test]
    fn a_setting_in_the_place_of_a_folder_of_apvms_is_named() {
        let start = |said| Error::Start {
            engine: Kind::Podman,
            detail: Shown::text(said),
        };
        assert_eq!(
            start("Error: /dev/shm: duplicate mount destination").to_string(),
            "the container could not be started: Error: /dev/shm: duplicate mount destination\n\
             A line of 'mounts' in containers.conf puts something in a place where apvm has a \
             folder of the container's own: take it out, and try again"
        );
        let other = start("Error: /mnt: no such mount").to_string();
        assert!(!other.contains("containers.conf"), "{other}");
    }

    #[test]
    fn a_missing_image_is_told_from_other_failures_of_a_start() {
        let start = |said| Error::Start {
            engine: Kind::Docker,
            detail: Shown::text(said),
        };
        for (said, is_missing) in [
            (
                "docker: Error response from daemon: No such image: localhost/apvm-build:a-php7.4",
                true,
            ),
            (
                "Error: localhost/apvm-build:a-php7.4: image not known",
                true,
            ),
            (
                "docker: Error response from daemon: No such container: a",
                false,
            ),
            ("Error: crun: /bin/bash: not found", false),
        ] {
            assert_eq!(start(said).is_missing_image(), is_missing, "{said}");
        }
        let other = Error::BadResult {
            engine: Kind::Docker,
            why: Shown::line("no such image"),
        };
        assert!(!other.is_missing_image());
    }

    /// `Error::Image` for a cause.
    fn image(engine: Kind, cause: ImageCause) -> Error {
        Error::Image {
            engine,
            php: Php::V7_4,
            detail: detail(),
            cause,
        }
    }

    /// Every error with its reason, its engine and its exact text (§2.4 of
    /// `docs/plans/container-builds.md`).
    fn every_error() -> Vec<(Error, &'static str, Option<Kind>, String)> {
        let (docker, podman) = (Kind::Docker, Kind::Podman);
        let image_text = "the build image could not be made (docker, PHP 7.4): ";
        let space = |free, needed| Space {
            free,
            needed,
            reserve: 1_073_741_824,
            path: Shown::line("/var/lib/docker\n"),
        };
        vec![
            (
                Error::UnknownEngine,
                "unknownEngine",
                None,
                "the chosen container engine is neither docker nor podman: choose one of them, or no engine".into(),
            ),
            (
                Error::InsideContainer,
                "insideContainer",
                None,
                "apvm runs inside a container, where it does not start another one: build here, without asking for a container".into(),
            ),
            (
                Error::NoEngine { wanted: None },
                "noEngine",
                None,
                "a container build needs Docker or Podman, and neither is installed (looked for 'docker' and 'podman' on PATH). Install one (Docker Desktop, OrbStack, Docker Engine, Podman) and try again".into(),
            ),
            (
                Error::NoEngine { wanted: Some(podman) },
                "noEngine",
                Some(podman),
                "the chosen container engine podman is not installed ('podman' is not on PATH): install it, or choose no engine".into(),
            ),
            (
                Error::NotRunning { engine: podman, detail: detail() },
                "notRunning",
                Some(podman),
                with_detail(
                    "podman is installed but does not answer: ",
                    "\nStart it (Docker Desktop, OrbStack or Colima: open or start it; Linux: sudo systemctl start docker; Podman on macOS or Windows: podman machine start) and try again",
                ),
            ),
            (
                Error::NoPermission { detail: detail() },
                "noPermission",
                Some(docker),
                with_detail(
                    "your user may not use Docker (no access to its socket): ",
                    &format!("\n{}", access_advice(std::env::consts::OS)),
                ),
            ),
            (
                Error::NotDocker { server: Some(Shown::line("Podman Engine")) },
                "notDocker",
                Some(docker),
                "docker works with Podman here, not with Docker, and a container build would lack a part of what keeps it apart from this machine: use Podman's own program (install 'podman', or choose it), or let docker work with Docker (DOCKER_HOST, docker context)".into(),
            ),
            (
                Error::NotDocker { server: Some(Shown::line("contain\u{7}erd")) },
                "notDocker",
                Some(docker),
                "docker works with another engine here, not with Docker (contain\\u{7}erd), and a container build needs Docker or Podman: install one of them, or let docker work with Docker (DOCKER_HOST, docker context)".into(),
            ),
            (
                Error::NotDocker { server: None },
                "notDocker",
                Some(docker),
                "docker does not tell which engine it works with (one for Windows containers does not either), and a container build needs Docker or Podman: install one of them, or let docker work with Docker (DOCKER_HOST, docker context)".into(),
            ),
            (
                Error::TooOld { version: Shown::line("3.4.4") },
                "tooOld",
                Some(podman),
                "podman 3.4.4 is too old: container builds need Podman 4.0 or newer, or Docker".into(),
            ),
            (
                image(docker, ImageCause::DownloadLimit),
                "image",
                Some(docker),
                with_detail(
                    image_text,
                    "\nDocker Hub limits downloads per network: try again later, or log in (docker login)",
                ),
            ),
            (
                image(docker, ImageCause::Network),
                "image",
                Some(docker),
                with_detail(
                    image_text,
                    "\nIt needs the internet once, for docker.io, dl-cdn.alpinelinux.org and getcomposer.org",
                ),
            ),
            (
                image(docker, ImageCause::Certificate),
                "image",
                Some(docker),
                with_detail(
                    image_text,
                    "\nYour network replaces TLS certificates, which the container does not trust",
                ),
            ),
            (
                image(docker, ImageCause::Disk),
                "image",
                Some(docker),
                with_detail(
                    image_text,
                    "\nFree some space (docker system df shows what uses it)",
                ),
            ),
            (
                image(podman, ImageCause::Other),
                "image",
                Some(podman),
                with_detail("the build image could not be made (podman, PHP 7.4): ", ""),
            ),
            (
                Error::Start { engine: docker, detail: detail() },
                "start",
                Some(docker),
                with_detail("the container could not be started: ", ""),
            ),
            (
                Error::HostMounts { engine: podman, paths: vec![Shown::line("/home/a\n"), Shown::line("/dev/f\u{7}")] },
                "hostMounts",
                Some(podman),
                "podman gives every container something of this machine: /home/a, /dev/f\\u{7}. A build of code of others does not start with that: take it out of 'volumes', 'mounts' and 'devices' in containers.conf, or out of mounts.conf, and try again".into(),
            ),
            (
                Error::DiskFull { engine: podman, before: Some(space(987_654_321, 1_450_000_001)) },
                "diskFull",
                Some(podman),
                "the engine's disk has 987 MB free (/var/lib/docker), and making the build image needs 1.5 GB: 377 MB for the image, and 1.1 GB that stay free for the build. Free some space (podman system df shows what uses it)".into(),
            ),
            (
                Error::DiskFull { engine: docker, before: None },
                "diskFull",
                Some(docker),
                "the build was stopped: less than 1 GiB is free on the engine's disk".into(),
            ),
            (
                Error::Died { engine: docker, step: Shown::line("npm\u{7} ci"), killed: false, limited: true },
                "died",
                Some(docker),
                "the container ended during 'npm\\u{7} ci'".into(),
            ),
            (
                Error::Died { engine: docker, step: Shown::line("npm ci"), killed: true, limited: true },
                "died",
                Some(docker),
                "'npm ci' was killed, most likely for memory (limit 4 GiB, or less in the engine's virtual machine)".into(),
            ),
            (
                Error::Died { engine: podman, step: Shown::line("npm ci"), killed: true, limited: false },
                "died",
                Some(podman),
                "'npm ci' was killed, most likely for memory (the engine cannot limit it here, so its machine had none left)".into(),
            ),
            (
                Error::CutOff { engine: docker, step: Shown::line("npm\u{7} ci") },
                "cutOff",
                Some(docker),
                "'npm\\u{7} ci' was cut off: the connection to the engine ended before the command did. A relay or proxy in between does that, such as the one of Windows from 127.0.0.1 to WSL 2: connect without it (an ssh:// address), or run apvm where the engine runs".into(),
            ),
            (
                Error::PhpUnknown { plugin: Shown::line("wp-rocket"), needs: (8, 6) },
                "phpUnknown",
                None,
                "wp-rocket needs PHP 8.6 at this commit, and this apvm has containers for 7.4 to 8.5: update apvm".into(),
            ),
            (
                Error::BadResult { engine: docker, why: Shown::line("two for '*.zip': a\n, b") },
                "badResult",
                Some(docker),
                "the build did not deliver a usable zip: two for '*.zip': a\\u{a}, b".into(),
            ),
            (
                Error::NotSupported { plugin: Shown::line("backwpup") },
                "notSupported",
                None,
                "backwpup cannot be built in a container yet. Leaving out the container builds it on this machine, with your permissions: only for code you trust".into(),
            ),
        ]
    }

    #[test]
    fn every_text_is_as_planned() {
        for (error, reason, engine, text) in every_error() {
            assert_eq!(error.to_string(), text);
            assert_eq!(error.reason(), reason, "{error}");
            assert_eq!(error.engine(), engine, "{error}");
        }
    }

    #[test]
    fn the_advice_about_dockers_socket_fits_the_system() {
        for (system, advice) in [
            (
                "linux",
                "Add yourself to the 'docker' group (sudo usermod -aG docker \"$USER\", then log in again; members of it can become root), or use rootless Docker or Podman",
            ),
            (
                "macos",
                "Docker Desktop, OrbStack and Colima serve the user who started them: start yours, or use Podman",
            ),
            (
                "windows",
                "Ask an administrator to add you to the 'docker-users' group, then log in again, or use Podman",
            ),
        ] {
            assert_eq!(access_advice(system), advice);
        }
    }

    #[test]
    fn of_many_paths_the_first_five_are_listed() {
        let paths: Vec<Shown> = (1..=7).map(|n| Shown::line(&format!("/{n}"))).collect();
        assert_eq!(listed(&paths[..1]), "/1");
        assert_eq!(listed(&paths[..5]), "/1, /2, /3, /4, /5");
        assert_eq!(listed(&paths), "/1, /2, /3, /4, /5 and 2 more");
    }

    #[test]
    fn only_a_missing_engine_is_unavailable() {
        for (error, reason, ..) in every_error() {
            let unavailable = [
                "insideContainer",
                "noEngine",
                "notRunning",
                "noPermission",
                "notDocker",
                "tooOld",
                "unknownEngine",
            ]
            .contains(&reason);
            let code = if unavailable {
                "container_unavailable"
            } else {
                "container_failed"
            };
            assert_eq!(error.code(), code, "{error}");
        }
    }

    #[test]
    fn what_is_free_is_rounded_down_and_what_is_needed_up() {
        for (free, needed, shown) in [
            (0, 1, ("0 MB", "1 MB")),
            (299_999_999, 300_000_000, ("299 MB", "300 MB")),
            (1_549_999_999, 1_550_000_000, ("1.5 GB", "1.6 GB")),
            (999_999_999, 999_000_001, ("999 MB", "1.0 GB")),
            (12_000_000_000, u64::MAX, ("12.0 GB", "18446744073.7 GB")),
        ] {
            let path = Shown::line("/d");
            let text = disk_full(
                Kind::Docker,
                Some(&Space {
                    free,
                    needed,
                    reserve: 0,
                    path,
                }),
            );
            assert!(text.contains(&format!("has {} free", shown.0)), "{text}");
            assert!(text.contains(&format!("needs {}:", shown.1)), "{text}");
        }
    }
}

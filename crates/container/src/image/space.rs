//! Whether the engine's disk has room for an image, before anything is
//! downloaded.
//!
//! Only where it can be known: on Linux, with an engine of this very machine
//! that says where its images are. Everything else (virtual machines, remote
//! engines, a folder that is not here, a question that fails) is no reason to
//! refuse a build: nothing is checked then, and nothing guessed.

use std::path::{Path, PathBuf};

use super::Cost;
use super::calls::answer;
use crate::error::Space;
use crate::shown::Shown;
use crate::{Engine, Error, Kind, Result};

/// What has to stay free on top: a build is stopped below it.
const RESERVE: u64 = 1024 * 1024 * 1024;

/// Asks Docker for the name of its machine, its folder, and how it stores
/// images.
const DOCKER: &str = "{{.Name}}\n{{.DockerRootDir}}\n{{range .DriverStatus}}{{index . 1}} {{end}}";

/// How Docker calls its store when containerd keeps the images: the default
/// of new installations since Docker 29.
const CONTAINERD_STORE: &str = "io.containerd.snapshotter.v1";

/// Asks such a Docker where its containerd listens. Only such a one, as older
/// ones do not know the question.
const CONTAINERD: &str = "{{.Containerd.Address}}";

/// Where the system's containerd listens. Any other address is that of one
/// that Docker started itself, with its files in Docker's folder.
const SYSTEMS_CONTAINERD: &str = "/run/containerd/containerd.sock";

/// The settings of the system's containerd.
const CONTAINERDS_SETTINGS: &str = "/etc/containerd/config.toml";

/// Asks Podman the same, and first whether it is a remote one.
const PODMAN: &str = "{{.Host.ServiceIsRemote}}\n{{.Host.Hostname}}\n{{.Store.GraphRoot}}";

/// Refuses to make an image without the room for it.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `cost` - What it costs
///
/// # Errors
///
/// [`Error::DiskFull`].
pub(super) async fn check(engine: &Engine, cost: Cost) -> Result<()> {
    let Some(this_machine) = host_name() else {
        return Ok(());
    };
    let address = engine.address().map(Shown::as_str);
    let Some(folder) = images_folder(engine, address, &this_machine).await else {
        return Ok(());
    };
    let Some(free) = free_in(&folder) else {
        return Ok(());
    };
    enough(engine.kind(), cost, free, &folder)
}

/// [`check`], once everything is known.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `cost` - What it costs
/// * `free` - The free bytes
/// * `folder` - Where they are
///
/// # Errors
///
/// [`Error::DiskFull`].
fn enough(engine: Kind, cost: Cost, free: u64, folder: &Path) -> Result<()> {
    let needed = cost.peak + RESERVE;
    if free >= needed {
        return Ok(());
    }
    let before = Space {
        free,
        needed,
        reserve: RESERVE,
        path: Shown::line(&folder.to_string_lossy()),
    };
    Err(Error::DiskFull {
        engine,
        before: Some(before),
    })
}

/// The folder on this machine with the engine's images.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `address` - Where Docker listens; Podman tells itself if it is a remote
///   one
/// * `this_machine` - The name of this machine
///
/// # Returns
///
/// `None` if the engine is elsewhere, or does not tell.
async fn images_folder(
    engine: &Engine,
    address: Option<&str>,
    this_machine: &str,
) -> Option<PathBuf> {
    let ask = async |format| answer(engine, &["info", "--format", format]).await.ok();
    let folder = match engine.kind() {
        Kind::Docker => {
            address?.strip_prefix("unix://")?;
            let info = ask(DOCKER).await?;
            let (folder, store) = here(&info, this_machine)?.split_once('\n')?;
            if store.contains(CONTAINERD_STORE)
                && ask(CONTAINERD).await?.trim() == SYSTEMS_CONTAINERD
            {
                containerds_folder(Path::new(CONTAINERDS_SETTINGS))?
            } else {
                PathBuf::from(folder.trim())
            }
        }
        Kind::Podman => {
            let info = ask(PODMAN).await?;
            let info = info.strip_prefix("false")?.trim_start();
            PathBuf::from(here(info, this_machine)?.trim())
        }
    };
    folder.is_absolute().then_some(folder)
}

/// What an engine says after the name of its machine.
///
/// # Arguments
///
/// * `info` - What it says; the first line is that name
/// * `this_machine` - The name of this machine
///
/// # Returns
///
/// `None` if it is another machine.
fn here<'a>(info: &'a str, this_machine: &str) -> Option<&'a str> {
    let (name, rest) = info.split_once('\n')?;
    (name.trim() == this_machine).then_some(rest)
}

/// The folder of the system's containerd: `root` in its settings, else its
/// default.
///
/// # Arguments
///
/// * `settings` - The file with its settings
///
/// # Returns
///
/// `None` if the settings are there but cannot be read.
fn containerds_folder(settings: &Path) -> Option<PathBuf> {
    let settings = match std::fs::read_to_string(settings) {
        Ok(settings) => settings,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    let root = settings
        .lines()
        .map(str::trim)
        // The settings of its parts follow, each under a `[name]`
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == "root").then(|| value.trim())
        });
    match root {
        None => Some(PathBuf::from("/var/lib/containerd")),
        // A text in quotes, maybe with a comment after it
        Some(root) => root.split(['"', '\'']).nth(1).map(PathBuf::from),
    }
}

/// The name of this machine, as an engine on it tells it.
///
/// # Returns
///
/// `None` where nothing is checked: anywhere but on Linux.
fn host_name() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let system = rustix::system::uname();
        Some(system.nodename().to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// The bytes a user may still write in a folder's file system.
///
/// # Arguments
///
/// * `folder` - The folder
///
/// # Returns
///
/// `None` if it cannot be asked, most likely as it is not there.
fn free_in(folder: &Path) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let system = rustix::fs::statvfs(folder).ok()?;
        system.f_bavail.checked_mul(system.f_frsize)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = folder;
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

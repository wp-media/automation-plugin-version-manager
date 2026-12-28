//! What apvm keeps in Docker or Podman for builds in a container, for the CLI
//! and Node.js: [`apvm_container::upkeep`], with apvm's credentials kept out
//! of the engine's program.

use apvm_container::upkeep::{self, Cleaned, Status, Stored};
use apvm_container::{Kind, Result};

use crate::commands::trust::CREDENTIAL_ENV_VARS;

/// The engine apvm builds with here, and apvm's images in it: see
/// [`upkeep::status`]. Never fails and changes nothing.
///
/// # Arguments
///
/// * `wanted` - The engine the user chose; `None`: Docker, else Podman
pub async fn container_status(wanted: Option<Kind>) -> Status {
    upkeep::status(wanted, &CREDENTIAL_ENV_VARS).await
}

/// The names of apvm's images in that engine, if it has any: see
/// [`upkeep::engine_with_images`]. Limit the time it may take.
///
/// # Arguments
///
/// * `wanted` - As for [`container_status`]
pub async fn engine_with_images(wanted: Option<Kind>) -> Option<Stored> {
    upkeep::engine_with_images(wanted, &CREDENTIAL_ENV_VARS).await
}

/// Removes apvm's images and leftover containers from that engine: see
/// [`upkeep::clean`].
///
/// # Arguments
///
/// * `wanted` - As for [`container_status`]
/// * `dry_run` - Remove nothing, only tell
///
/// # Errors
///
/// As [`upkeep::clean`].
pub async fn clean_containers(wanted: Option<Kind>, dry_run: bool) -> Result<Cleaned> {
    upkeep::clean(wanted, &CREDENTIAL_ENV_VARS, dry_run).await
}

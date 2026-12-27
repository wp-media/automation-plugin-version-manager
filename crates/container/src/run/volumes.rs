//! The volume of a build's container, `/work`.
//!
//! An engine removes it with the container. A Docker that is stopped in the
//! middle of a build forgets it: once it is back, the container is gone and
//! the volume stays, and nothing tells whose it was. So it gets a label with
//! the time, and a later build removes it.
//!
//! Podman has no labels for such volumes, and no service that could stop in
//! between: a program beside each container removes both, and after a restart
//! of the machine the next `podman` command does.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::{Engine, Kind};

/// The label of a volume; its value is when it was made, in seconds since 1970.
const LABEL: &str = "dev.apvm.volume";

/// How old a volume that no container uses is when it is removed: one that is
/// just being made has no container for a moment.
const OLD: u64 = 60 * 60;

/// How much is kept of the list.
const LIST_KEPT: usize = 64 * 1024;

/// The time, in seconds since 1970.
pub(super) fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// The options of `run` that make the volume.
///
/// # Arguments
///
/// * `kind` - The engine
/// * `now` - The time, from [`now`]
pub(super) fn options(kind: Kind, now: u64) -> [String; 2] {
    match kind {
        Kind::Docker => [
            "--mount".into(),
            format!("type=volume,dst=/work,volume-label={LABEL}={now}"),
        ],
        Kind::Podman => ["-v".into(), "/work".into()],
    }
}

/// Removes volumes that lost their container over an hour ago. Never fails:
/// what cannot be removed stays.
///
/// # Arguments
///
/// * `engine` - The engine; nothing to do for Podman
pub(super) async fn remove_lost(engine: &Engine) {
    let lost = lost(engine).await;
    if !lost.is_empty() {
        let mut remove = engine.command();
        // Without force: one that a container uses stays
        remove.args(["volume", "rm"]).args(lost);
        let _ = apvm_process::output_tail(&mut remove, LIST_KEPT).await;
    }
}

/// The names of the volumes that lost their container over an hour ago; none
/// if the engine does not tell.
///
/// # Arguments
///
/// * `engine` - The engine; Podman has none
pub(super) async fn lost(engine: &Engine) -> Vec<String> {
    if engine.kind() == Kind::Podman {
        return Vec::new();
    }
    let mut list = engine.command();
    list.args(["volume", "ls", "--filter", "dangling=true", "--filter"])
        .arg(format!("label={LABEL}"))
        .args([
            "--format",
            &format!("{{{{.Name}}}} {{{{.Label \"{LABEL}\"}}}}"),
        ]);
    match apvm_process::output_tail(&mut list, LIST_KEPT).await {
        Ok(listed) if listed.output.status.success() => {
            let lines = String::from_utf8_lossy(&listed.output.stdout);
            let now = now();
            let lost = lines.lines().filter_map(|line| is_lost(line, now));
            lost.map(str::to_string).collect()
        }
        _ => Vec::new(),
    }
}

/// The name in a line `<name> <seconds>` if that volume is old.
///
/// # Arguments
///
/// * `line` - The line; a wrapper around the engine may print others
/// * `now` - The time
fn is_lost(line: &str, now: u64) -> Option<&str> {
    let (name, made) = line.trim().split_once(' ')?;
    let made: u64 = made.parse().ok()?;
    let is_name = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric());
    (is_name && now.saturating_sub(made) >= OLD).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_volume_of_an_hour_or_more_is_lost() {
        const NOW: u64 = 1_800_000_000;
        for (line, lost) in [
            ("0a1b 1799996400", Some("0a1b")),
            (" 0a1b 5 ", Some("0a1b")),
            ("0a1b 1799996401", None),
            ("0a1b 1800000000", None),
            // A clock that is ahead: not now
            ("0a1b 1800009999", None),
            ("0a1b", None),
            ("0a1b x", None),
            ("--force 5", None),
            ("", None),
        ] {
            assert_eq!(is_lost(line, NOW), lost, "{line}");
        }
    }

    #[test]
    fn the_clock_is_read() {
        assert!(now() > 1_700_000_000);
    }
}

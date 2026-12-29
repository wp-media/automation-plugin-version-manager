//! The limits a container does not have, which the engine then shares with all
//! that runs on its machine: a rootless Podman has them only where the system
//! hands it control groups (cgroups(7)). A Podman machine on WSL 2 has none,
//! nor has a user without a systemd session.
//!
//! What an engine does with a limit it cannot set differs, so nothing is asked
//! before: `podman info` lists controllers that the user cannot use, and none
//! where the limits work. Its runtime refuses the container
//! ([`Unlimited::refused`]: then it is started without that limit) or starts it
//! without a word ([`Unlimited::seen`]: the container knows). Docker leaves a
//! limit out with a warning, and tells which ([`Unlimited::told`]).

use std::fmt;

/// Asks Docker for its limits of memory and processes: `true true`.
pub(super) const DOCKER: &str = "apvm-limits {{.MemoryLimit}} {{.PidsLimit}}";

/// Starts the one line of the answer to [`DOCKER`] that counts: a wrapper
/// around it may print others.
const MARK: &str = "apvm-limits ";

/// The limit of the memory, in bytes: the 4 GiB of [`Unlimited::options`].
const MEMORY: u64 = 4 << 30;

/// The limit of the processes.
const PROCESSES: u64 = 2048;

/// Shell script that prints the container's limits, for control groups of
/// version 2 and 1: `limit memory.max 4294967296`. What is not there says
/// nothing.
pub(super) const REPORT: &str = "
for file in memory.max memory/memory.limit_in_bytes pids.max pids/pids.max; do
  read -r limit <\"/sys/fs/cgroup/$file\" && echo \"limit $file $limit\"
done 2>/dev/null";

/// Which limits a container does not have. They are for accidents and no part
/// of what keeps a build apart from its machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unlimited {
    /// That of the memory.
    pub memory: bool,
    /// That of the processes.
    pub processes: bool,
}

/// What has no limit: `memory and processes`; empty if all have theirs.
impl fmt::Display for Unlimited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match (self.memory, self.processes) {
            (true, true) => "memory and processes",
            (true, false) => "memory",
            (false, true) => "processes",
            (false, false) => "",
        })
    }
}

impl Unlimited {
    /// Whether every limit is there.
    #[must_use]
    pub const fn is_none(self) -> bool {
        !self.memory && !self.processes
    }

    /// The limits that a runtime names when it refuses a container, in the
    /// words of crun and runc: the file it cannot write, or the controller that
    /// is missing.
    ///
    /// # Arguments
    ///
    /// * `said` - Why the container did not start
    pub(super) fn refused(said: &str) -> Self {
        let has = |words: &[&str]| words.iter().any(|word| said.contains(word));
        Self {
            memory: has(&["memory.max", "memory.swap.max", "controller `memory`"]),
            processes: has(&["pids.max", "controller `pids`"]),
        }
    }

    /// What Docker says it cannot limit. What it does not tell counts as
    /// limited.
    ///
    /// # Arguments
    ///
    /// * `answer` - What it printed for [`DOCKER`]
    pub(super) fn told(answer: &str) -> Self {
        let mut lines = answer.lines();
        let told = lines.find_map(|line| line.trim().strip_prefix(MARK));
        match told.unwrap_or_default().split_once(' ') {
            Some((memory, processes)) => Self {
                memory: memory == "false",
                processes: processes == "false",
            },
            None => Self::default(),
        }
    }

    /// What a container sees no limit for.
    ///
    /// # Arguments
    ///
    /// * `report` - What [`REPORT`] printed, among other lines
    pub(super) fn seen(report: &str) -> Self {
        // Version 1 has a large number where there is no limit, version 2 `max`
        let is_limited = |controller: &str, most: u64| {
            let mut limits = report.lines().filter_map(|line| {
                let (file, limit) = line.strip_prefix("limit ")?.split_once(' ')?;
                file.starts_with(controller).then_some(limit)
            });
            limits.any(|limit| limit.parse().is_ok_and(|limit: u64| limit <= most))
        };
        Self {
            memory: !is_limited("memory", MEMORY),
            processes: !is_limited("pids", PROCESSES),
        }
    }

    /// Those of both.
    pub(super) const fn and(self, other: Self) -> Self {
        Self {
            memory: self.memory || other.memory,
            processes: self.processes || other.processes,
        }
    }

    /// The options of `run` for the other limits. Memory without swap.
    pub(super) fn options(self) -> impl Iterator<Item = &'static str> {
        const OF_MEMORY: &[&str] = &["--memory", "4g", "--memory-swap", "4g"];
        const OF_PROCESSES: &[&str] = &["--pids-limit", "2048"];
        let processes = if self.processes { &[] } else { OF_PROCESSES };
        let memory = if self.memory { &[] } else { OF_MEMORY };
        processes.iter().chain(memory).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: &str = "memory and processes";

    #[test]
    fn a_refusal_names_the_limit() {
        for (said, unlimited) in [
            // crun 1.30, a Podman machine on WSL 2 and the lab
            (
                "crun: open `memory.max` for writing: No such file or directory",
                "memory",
            ),
            // crun 1.21, the lab
            (
                "crun: opening file `memory.max` for writing: No such file",
                "memory",
            ),
            (
                "crun: controller `pids` is not available under /sys/fs/cgroup/a/cgroup.controllers",
                "processes",
            ),
            (
                "crun: controller `memory` is not available under /x",
                "memory",
            ),
            // runc
            (
                "openat2 /sys/fs/cgroup/a/pids.max: no such file or directory",
                "processes",
            ),
            (
                "crun: opening file `memory.swap.max` for writing: No such file",
                "memory",
            ),
            ("open memory.max: x; open pids.max: x", BOTH),
            ("no such image", ""),
            ("unknown flag: --memory", ""),
            ("cannot allocate memory", ""),
        ] {
            assert_eq!(Unlimited::refused(said).to_string(), unlimited, "{said}");
        }
    }

    #[test]
    fn docker_tells_what_it_leaves_out() {
        for (told, unlimited) in [
            ("apvm-limits true true", ""),
            ("a wrapper's\n apvm-limits false true\r\n", "memory"),
            ("apvm-limits true false", "processes"),
            ("apvm-limits false false", BOTH),
            ("apvm-limits <no value> <no value>", ""),
            ("apvm-limits", ""),
            ("false false", ""),
            ("", ""),
        ] {
            let found = Unlimited::told(told);
            assert_eq!(found.to_string(), unlimited, "{told}");
            assert_eq!(found.is_none(), unlimited.is_empty(), "{told}");
        }
    }

    #[test]
    fn the_container_knows_its_limits() {
        for (report, unlimited) in [
            ("limit memory.max 4294967296\nlimit pids.max 2048", ""),
            ("limit memory.max max\nlimit pids.max max", BOTH),
            ("limit memory.max 4294967296", "processes"),
            ("limit pids.max 2048\n", "memory"),
            ("", BOTH),
            // Version 1, limited and not
            (
                "limit memory/memory.limit_in_bytes 4294967296\nlimit pids/pids.max 2048",
                "",
            ),
            (
                "limit memory/memory.limit_in_bytes 9223372036854771712\nlimit pids/pids.max max",
                BOTH,
            ),
            // That of the machine around it holds too, if it is no larger
            ("limit memory.max 1024\nlimit pids.max 4096", "processes"),
        ] {
            assert_eq!(Unlimited::seen(report).to_string(), unlimited, "{report}");
        }
    }

    #[test]
    fn only_what_is_impossible_is_left_out() {
        let options = |memory, processes| {
            let unlimited = Unlimited { memory, processes };
            unlimited.options().collect::<Vec<_>>().join(" ")
        };
        let all = "--pids-limit 2048 --memory 4g --memory-swap 4g";
        assert_eq!(options(false, false), all);
        assert_eq!(options(true, false), "--pids-limit 2048");
        assert_eq!(options(false, true), "--memory 4g --memory-swap 4g");
        assert_eq!(options(true, true), "");
        // What is asked for is what is looked for
        assert_eq!((MEMORY, PROCESSES), (4 * 1024 * 1024 * 1024, 2048));
    }
}

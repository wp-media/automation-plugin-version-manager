//! What Podman's own settings add to a container: `volumes`, `mounts` and
//! `devices` of `containers.conf`, and `mounts.conf`. No option of `run` stops
//! them, so they are looked for in the container, which knows best:
//! `podman inspect` leaves out what comes from `mounts.conf`.

use crate::shown::Shown;

/// Shell script that prints the container's mounts, then its devices, and what
/// of `/dev` cannot be looked into: under SELinux (Fedora, RHEL, a Podman
/// machine) no container may open its own `/dev/mqueue`. The names in `/dev`
/// are known without that, and [`added`] judges each by itself.
pub(super) const REPORT: &str = "cat /proc/self/mountinfo || exit
for entry in /dev/* /dev/.[!.]* /dev/..?*; do
  # Two patterns that matched nothing
  case $entry in '/dev/.[!.]*' | '/dev/..?*') continue ;; esac
  find \"$entry\" '(' -type b -o -type c ')' -print 2>/dev/null || echo \"$entry\"
done";

/// Where a container's queues are, unless an option of ours covers them. Their
/// file system cannot hold a device or a folder, so it is all the same whether it
/// can be looked into.
const QUEUES: &str = "/dev/mqueue";

/// Where Podman itself, or an option of ours, mounts a new, empty file system
/// kept in memory. A folder of this machine that is in memory too would look the
/// same: for every place that a setting can have, an option of ours goes first
/// (`isolation`).
const EMPTY: [&str; 8] = [
    "/dev",
    "/dev/shm",
    "/dev/mqueue",
    "/dev/pts",
    "/run",
    "/run/secrets",
    "/tmp",
    "/var/tmp",
];

/// Files Podman writes for the container, in a folder of the container's own.
const WRITTEN: [&str; 8] = [
    "/etc/group",
    "/etc/hostname",
    "/etc/hosts",
    "/etc/localtime",
    "/etc/passwd",
    "/etc/resolv.conf",
    "/run/.containerenv",
    "/run/notify",
];

/// The end of the path of the empty folder that crun mounts over parts of
/// `/proc` and `/sys` (`get_shared_empty_directory_path`).
const CRUNS_EMPTY: &str = "/crun/.empty-directory";

/// The devices every container has.
const DEVICES: [&str; 8] = [
    "/dev/console",
    "/dev/full",
    "/dev/null",
    "/dev/ptmx",
    "/dev/random",
    "/dev/tty",
    "/dev/urandom",
    "/dev/zero",
];

/// One mount: a line of `/proc/self/mountinfo` (proc_pid_mountinfo(5)).
struct Mount<'a> {
    /// The folder or file of the file system that is mounted.
    root: &'a str,
    /// Where it is in the container.
    at: &'a str,
    /// The file system's type.
    kind: &'a str,
}

impl<'a> Mount<'a> {
    /// Reads a line; `None` if it is none of that kind.
    ///
    /// # Arguments
    ///
    /// * `line` - The line
    fn of(line: &'a str) -> Option<Self> {
        let (mount, system) = line.split_once(" - ")?;
        let mut words = mount.split(' ');
        Some(Self {
            root: words.nth(3)?,
            at: words.next()?,
            kind: system.split(' ').next()?,
        })
    }

    /// Whether every container has it.
    fn is_usual(&self) -> bool {
        let below = |folder: &str| {
            self.at
                .strip_prefix(folder)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        if below("/proc") || below("/sys") {
            // The kernel's own, and what hides parts of them: with crun an empty
            // folder of its own, which without a user session is on a disk
            return IN_MEMORY.contains(&self.kind) || self.root.ends_with(CRUNS_EMPTY);
        }
        if EMPTY.contains(&self.at) {
            return IN_MEMORY.contains(&self.kind) && self.root == "/";
        }
        // `/work` is the container's own volume: an option of ours goes first
        matches!(self.at, "/" | "/work")
            || DEVICES.contains(&self.at)
            || WRITTEN.contains(&self.at) && self.root.contains("/userdata/")
    }
}

/// File systems without a disk, or the kernel's own: no folder of this machine
/// is one, but for what its user keeps in memory.
const IN_MEMORY: [&str; 8] = [
    "cgroup", "cgroup2", "devpts", "devtmpfs", "mqueue", "proc", "sysfs", "tmpfs",
];

/// What the settings added.
///
/// # Arguments
///
/// * `report` - What [`REPORT`] printed
///
/// # Returns
///
/// The paths in the container, in its order, each once; also what is in `/dev`
/// and cannot be looked into, but for its queues. `None` when the report
/// is not whole: every container has a root and `/dev/null`.
pub(super) fn added(report: &str) -> Option<Vec<Shown>> {
    let (devices, mounts): (Vec<&str>, Vec<&str>) =
        report.lines().partition(|line| line.starts_with('/'));
    let mounts: Vec<Mount<'_>> = mounts.into_iter().filter_map(Mount::of).collect();
    if !devices.contains(&"/dev/null") || !mounts.iter().any(|mount| mount.at == "/") {
        return None;
    }
    let unusual = mounts.iter().filter(|mount| !mount.is_usual());
    let mut at_queues = mounts.iter().filter(|mount| mount.at == QUEUES);
    let has_queues = at_queues.clone().count() > 0 && at_queues.all(|mount| mount.kind == "mqueue");
    let is_usual = |device: &&str| {
        DEVICES.contains(device)
            || device.starts_with("/dev/pts/")
            || *device == QUEUES && has_queues
    };
    let mut paths: Vec<&str> = unusual.map(|mount| mount.at).collect();
    paths.extend(devices.into_iter().filter(|device| !is_usual(device)));
    let mut seen = std::collections::BTreeSet::new();
    paths.retain(|path| seen.insert(*path));
    Some(paths.into_iter().map(Shown::line).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The report of a container of apvm's in a rootless Podman 5.4 that nobody
    /// has set up.
    const ROOTLESS: &str = include_str!("fixtures/podman-5.4-rootless.txt");

    /// The same for root, who can make devices and need not mount them. Not
    /// recorded but derived: the test machine refuses a rootful Podman.
    fn rootful() -> String {
        let is_device = |line: &&str| {
            line.split(' ')
                .nth(4)
                .is_some_and(|at| DEVICES.contains(&at))
        };
        let lines = ROOTLESS
            .split_inclusive('\n')
            .filter(|line| !is_device(line));
        lines.collect::<String>().replace(
            "/containers/overlay-containers/",
            "/containers/storage/overlay-containers/",
        )
    }

    /// The added paths of a report that is whole.
    fn paths(report: &str) -> Vec<String> {
        let added = added(report).expect("a whole report");
        added.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_podman_without_settings_adds_nothing() {
        assert_eq!(paths(ROOTLESS), Vec::<String>::new());
        assert_eq!(paths(&rootful()), Vec::<String>::new());
    }

    #[test]
    fn whatever_else_is_mounted_is_told_once() {
        for (mount, path) in [
            ("/home/qa /mnt/vol rw - ext4 /dev/sda1 rw", "/mnt/vol"),
            // From `mounts.conf`: a copy, in the container's own folder
            ("/x/userdata/etc/s /etc/s rw - tmpfs tmpfs rw", "/etc/s"),
            ("/secret /etc/passwd rw - ext4 /dev/sda1 rw", "/etc/passwd"),
            ("/home/qa /var/tmp rw - ext4 /dev/sda1 rw", "/var/tmp"),
            ("/user/501 /tmp rw - tmpfs tmpfs rw", "/tmp"),
            ("/home/qa /proc/acpi rw - btrfs /dev/sda1 rw", "/proc/acpi"),
            ("/ /process rw - tmpfs tmpfs rw", "/process"),
            ("/home /a\\040b rw - ext4 /dev/sda1 rw", "/a\\040b"),
            ("/fuse /dev/fuse rw - devtmpfs devtmpfs rw", "/dev/fuse"),
            ("/home /etc/\u{1b}[2J rw - ext4 a rw", "/etc/\\u{1b}[2J"),
        ] {
            let more = format!("{ROOTLESS}99 98 0:1 {mount}\n/dev/fuse\n");
            let mut wanted = vec![path, "/dev/fuse"];
            wanted.dedup();
            assert_eq!(paths(&more), wanted, "{mount}");
        }
    }

    #[test]
    fn a_device_is_told_even_if_it_is_not_mounted() {
        assert_eq!(
            paths(&format!("{}/dev/sda\n/dev/pts/0\n", rootful())),
            ["/dev/sda"]
        );
    }

    /// Fedora, RHEL, a Podman machine: no container may open its own queues.
    #[test]
    fn queues_that_cannot_be_looked_into_are_no_device() {
        assert_eq!(
            paths(&format!("{ROOTLESS}/dev/mqueue\n")),
            Vec::<String>::new()
        );
        // Anything else in that place could hold a device
        let kept = |line: &&str| !line.contains(" /dev/mqueue ");
        let without: String = ROOTLESS.split_inclusive('\n').filter(kept).collect();
        for mount in [
            "",
            "99 98 0:1 / /dev/mqueue rw - tmpfs tmpfs rw\n",
            "99 98 0:1 / /dev/mqueue rw - mqueue mqueue rw\n\
             99 98 0:1 /x /dev/mqueue rw - ext4 /dev/sda1 rw\n",
        ] {
            let report = format!("{without}{mount}/dev/mqueue\n");
            assert_eq!(paths(&report), ["/dev/mqueue"], "{mount}");
        }
        // Whatever else is closed is told by its name
        let report = format!("{ROOTLESS}/dev/mqueue\n/dev/shm\n/dev/closed\n");
        assert_eq!(paths(&report), ["/dev/shm", "/dev/closed"]);
    }

    /// Without a session of the user it is in `/tmp`, on a disk.
    #[test]
    fn cruns_empty_folder_hides_and_adds_nothing() {
        let mount = |root: &str, at: &str| {
            let line = format!("99 98 0:1 {root} {at} ro - ext4 /dev/sda1 rw\n");
            paths(&format!("{ROOTLESS}{line}"))
        };
        let empty = "/tmp/podman-run-1000/crun/.empty-directory";
        assert_eq!(mount(empty, "/proc/acpi"), Vec::<String>::new());
        assert_eq!(mount(empty, "/sys/firmware"), Vec::<String>::new());
        assert_eq!(mount(empty, "/mnt"), ["/mnt"]);
        // Only that very folder: nothing below it, nothing of a like name
        for root in [
            "/home/qa",
            "/home/qa/empty",
            "/home/qa/.empty-directory",
            "/tmp/podman-run-1000/crun/.empty-directory/x",
        ] {
            assert_eq!(mount(root, "/proc/acpi"), ["/proc/acpi"], "{root}");
        }
    }

    /// The script itself, with a folder of this machine in the place of `/dev`:
    /// a folder that cannot be opened, as under SELinux, stands for itself, and
    /// the rest is still told.
    #[cfg(unix)]
    #[test]
    fn the_script_goes_on_after_what_is_closed_to_it() {
        use std::os::unix::fs::PermissionsExt;
        let dev = tempfile::tempdir().expect("a temporary directory");
        let at = |name: &str| dev.path().join(name);
        for folder in ["mqueue", "open", ".hidden"] {
            std::fs::create_dir(at(folder)).expect("a folder");
        }
        for file in ["a file", "open/within", ".hidden/x"] {
            std::fs::write(at(file), "").expect("a file");
        }
        let close = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(at("mqueue"), mode).expect("its rights");
        };
        close(0);
        let is_root = std::fs::read_dir(at("mqueue")).is_ok();
        // A file stands for a device, which only root can make
        let script = REPORT
            .replace("/dev/", &format!("{}/", dev.path().display()))
            .replace("cat /proc/self/mountinfo", "echo mounts")
            .replace("-type b -o -type c", "-type f");
        let mut shell = std::process::Command::new("sh");
        let done = shell.args(["-c", &script]).output().expect("a shell");
        close(0o700);
        if is_root {
            return;
        }
        assert!(done.status.success());
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        let mut said: Vec<&str> = said.lines().collect();
        said.sort_unstable();
        let wanted = [".hidden/x", "a file", "mqueue", "open/within"];
        let wanted = wanted.map(|name| at(name).display().to_string());
        assert_eq!(said[..said.len() - 1], wanted);
        assert_eq!(said[said.len() - 1], "mounts");
    }

    #[test]
    fn half_a_report_is_none() {
        let mounts: String = ROOTLESS
            .split_inclusive('\n')
            .filter(|line| !line.starts_with('/'))
            .collect();
        for report in ["", "/dev/null\n", "cat: no\n", &mounts] {
            assert_eq!(added(report), None, "{report}");
        }
    }
}

//! What Podman's own settings add to a container: `volumes`, `mounts` and
//! `devices` of `containers.conf`, and `mounts.conf`. No option of `run` stops
//! them, so they are looked for in the container, which knows best:
//! `podman inspect` leaves out what comes from `mounts.conf`.
//!
//! What looks like the container's own is not told. That is, of this machine:
//!
//! - its `/sys`, with the names of its network devices;
//! - its `/dev/pts`, if it is mounted with `ptmxmode=666` (on NixOS, or where
//!   that machine is itself a container; usual is `000`) and no terminal is
//!   open when the build starts. One that is opened later appears in it;
//! - below `/proc` and `/sys`, a file system in memory with room for one file at
//!   most, or read-only in a place that Podman hides; and a file or folder with
//!   the name `null` at the top of one, as `/dev/shm/null`: it looks like the
//!   `/dev/null` that runtimes put there.

use crate::shown::Shown;

/// Shell script that prints the container's mounts, then its devices, and what
/// of `/dev` cannot be looked into: under SELinux (Fedora, RHEL, a Podman
/// machine) no container may open its own `/dev/mqueue`. The names in `/dev`
/// are known without that, and [`added`] judges each by itself.
///
/// A rootful Podman makes the devices of its settings (`mknod`) wherever they
/// name a place, and no mount tells of them. So the image and the file systems
/// of the container's own ([`run_args`](super::run_args)) are searched too:
/// 3 000 files, and no device among them. What else is mounted is told anyway.
pub(super) const REPORT: &str = "cat /proc/self/mountinfo || exit
find / /run /run/secrets /tmp /var/tmp /work -xdev '(' -type b -o -type c ')' -print 2>/dev/null
for entry in /dev/* /dev/.[!.]* /dev/..?*; do
  # Two patterns that matched nothing
  case $entry in '/dev/.[!.]*' | '/dev/..?*') continue ;; esac
  find \"$entry\" '(' -type b -o -type c ')' -print 2>/dev/null || echo \"$entry\"
done";

/// Shell script that prints what its place and type do not tell: this machine's
/// `/proc`, which has another number for this very process, and a device that
/// has the name of one that every container has, but not its numbers
/// (`Documentation/admin-guide/devices.txt` of Linux).
pub(super) const OTHERS: &str = r#"
read -r pid _ </proc/self/stat
[ "$pid" = "$$" ] || echo 'other /proc'
for is in null=1:3 zero=1:5 full=1:7 random=1:8 urandom=1:9 tty=5:0; do
  at=/dev/${is%=*}
  [ -c "$at" ] && [ "$(stat -c %t:%T "$at")" = "${is#*=}" ] || echo "other $at"
done"#;

/// Where a container's queues are, unless an option of ours covers them. Their
/// file system cannot hold a device or a folder, so it is all the same whether it
/// can be looked into.
const QUEUES: &str = "/dev/mqueue";

/// Where Podman itself, or an option of ours, mounts a new, empty file system
/// kept in memory. A folder of this machine that is in memory too would look the
/// same: for every place that a setting can have, an option of ours goes first
/// (`isolation`).
const EMPTY: [&str; 6] = [
    "/dev/shm",
    QUEUES,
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

/// The folders below `/proc` and `/sys` that Podman 4.3 to 6 hides
/// (`BlockAccessToKernelFilesystems`), and each processor's
/// `thermal_throttle`. Older runtimes put a file system there that tells only
/// by its place and its options that it is empty ([`Mount::hides`]).
const HIDDEN: [&str; 6] = [
    "/proc/acpi",
    "/proc/scsi",
    "/sys/dev/block",
    "/sys/devices/virtual/powercap",
    "/sys/firmware",
    "/sys/fs/selinux",
];

/// The devices every container has. `/dev/console` is none of them: only one
/// with a terminal has it, and none of apvm's has one.
const DEVICES: [&str; 6] = [
    "/dev/full",
    "/dev/null",
    "/dev/random",
    "/dev/tty",
    "/dev/urandom",
    "/dev/zero",
];

/// What makes new terminals, the only device in a `/dev/pts` without one.
const NEW_TERMINAL: &str = "/dev/pts/ptmx";

/// Where the control groups are.
const GROUPS: &str = "/sys/fs/cgroup";

/// One mount: a line of `/proc/self/mountinfo` (proc_pid_mountinfo(5)).
struct Mount<'a> {
    /// Its number.
    id: &'a str,
    /// The number of the mount it is on.
    on: &'a str,
    /// The number of the file system, the same for all its mounts.
    system: &'a str,
    /// The folder or file of the file system that is mounted.
    root: &'a str,
    /// Where it is in the container.
    at: &'a str,
    /// The file system's type.
    kind: &'a str,
    /// The file system's own options, which no single mount changes.
    options: &'a str,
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
        let mut systems = system.split(' ');
        Some(Self {
            id: words.next()?,
            on: words.next()?,
            system: words.next()?,
            root: words.next()?,
            at: words.next()?,
            kind: systems.next()?,
            options: systems.nth(1)?,
        })
    }

    /// Whether the file system has one of these options.
    ///
    /// # Arguments
    ///
    /// * `wanted` - The options, each as the kernel prints it
    fn has(&self, wanted: &[&str]) -> bool {
        self.options.split(',').any(|it| wanted.contains(&it))
    }

    /// Whether all of a file system of that type is mounted, not a part of it.
    ///
    /// # Arguments
    ///
    /// * `kinds` - The types
    fn is_all_of(&self, kinds: &[&str]) -> bool {
        self.root == "/" && kinds.contains(&self.kind)
    }

    /// Whether another mount covers it, so that nobody gets to it: a runtime
    /// puts its own devices, and what hides parts of `/proc` and `/sys`, on top
    /// of what the settings mount there.
    ///
    /// # Arguments
    ///
    /// * `all` - All mounts
    fn is_covered(&self, all: &[Self]) -> bool {
        all.iter().any(|it| it.on == self.id && it.at == self.at)
    }

    /// Whether every container has it.
    ///
    /// # Arguments
    ///
    /// * `all` - All mounts
    fn is_usual(&self, all: &[Self]) -> bool {
        match self.at {
            // `/work` is the container's own volume: an option of ours goes first
            "/" | "/work" => true,
            "/proc" => self.is_all_of(&["proc"]),
            "/sys" => self.is_all_of(&["sysfs"]),
            // Made with these options since Podman 4.3 at least, by every runtime
            "/dev" => {
                self.is_all_of(&["tmpfs"]) && self.has(&["size=65536k"]) && self.has(&["mode=755"])
            }
            // This machine's mostly has 000 there; the module tells where not
            "/dev/pts" => self.is_all_of(&["devpts"]) && self.has(&["ptmxmode=666"]),
            QUEUES => self.is_all_of(&["mqueue", "tmpfs"]),
            at if EMPTY.contains(&at) => self.is_all_of(&["tmpfs"]),
            at if DEVICES.contains(&at) => {
                at.strip_prefix("/dev") == Some(self.root) && self.is_in_dev()
            }
            at if WRITTEN.contains(&at) => self.root.contains("/userdata/"),
            GROUPS => self.is_groups(all),
            at if at.starts_with("/proc/") => self.is_part_of("/proc", all) || self.hides(),
            at if at.starts_with("/sys/") => {
                self.is_part_of("/sys", all)
                    || self.hides()
                    // Each controller of the old control groups
                    || at.starts_with("/sys/fs/cgroup/") && self.is_all_of(&CONTROL)
            }
            _ => false,
        }
    }

    /// Whether it is on the file system of a `/dev`, which may be this
    /// machine's: there are devices mounted from it.
    fn is_in_dev(&self) -> bool {
        // The second one where this machine is itself a container
        ["devtmpfs", "tmpfs"].contains(&self.kind)
    }

    /// Whether these are the container's own control groups. Those of this
    /// machine are above them, which their root tells (`/../..`,
    /// cgroup_namespaces(7)). The old ones are in a folder in memory.
    ///
    /// # Arguments
    ///
    /// * `all` - All mounts
    fn is_groups(&self, all: &[Self]) -> bool {
        let has_controllers = || all.iter().any(|it| it.on == self.id && it.kind == "cgroup");
        self.is_all_of(&["cgroup2"]) || self.is_all_of(&["tmpfs"]) && has_controllers()
    }

    /// Whether it is a part of the container's own `/proc` or `/sys`, mounted
    /// once more in its own place: so runtimes make it read-only.
    ///
    /// # Arguments
    ///
    /// * `whole` - `/proc` or `/sys`
    /// * `all` - All mounts
    fn is_part_of(&self, whole: &str, all: &[Self]) -> bool {
        let is_whole = |it: &Self| it.at == whole && it.system == self.system;
        self.at.strip_prefix(whole) == Some(self.root) && all.iter().any(is_whole)
    }

    /// Whether it hides a part of `/proc` or `/sys`: `/dev/null` a file, and an
    /// empty folder a folder. That is one of crun's own, which without a user
    /// session is on a disk, or a file system that has no room for a file, or
    /// with older runtimes one that is read-only (runc) or has no size (crun).
    fn hides(&self) -> bool {
        let is_hidden = HIDDEN.contains(&self.at) || self.at.ends_with("/thermal_throttle");
        self.root == "/null" && self.is_in_dev()
            || self.root.ends_with(CRUNS_EMPTY)
            || self.is_all_of(&["tmpfs"])
                && (self.has(&["nr_inodes=1", "nr_inodes=2"])
                    || is_hidden && self.has(&["ro", "size=0k"]))
    }
}

/// The types of the control groups' file systems, the old and the new.
const CONTROL: [&str; 2] = ["cgroup", "cgroup2"];

/// What the settings added.
///
/// # Arguments
///
/// * `report` - What [`REPORT`] and [`OTHERS`] printed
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
    let unusual = mounts
        .iter()
        .filter(|mount| !mount.is_covered(&mounts) && !mount.is_usual(&mounts));
    let mut at_queues = mounts.iter().filter(|mount| mount.at == QUEUES);
    let has_queues = at_queues.clone().count() > 0 && at_queues.all(|mount| mount.kind == "mqueue");
    let is_usual = |device: &&str| {
        DEVICES.contains(device) || *device == NEW_TERMINAL || *device == QUEUES && has_queues
    };
    let mut paths: Vec<&str> = unusual.map(|mount| mount.at).collect();
    paths.extend(devices.into_iter().filter(|device| !is_usual(device)));
    paths.extend(
        report
            .lines()
            .filter_map(|line| line.strip_prefix("other ")),
    );
    let mut seen = std::collections::BTreeSet::new();
    paths.retain(|path| seen.insert(*path));
    Some(paths.into_iter().map(Shown::line).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;
    use crate::run::Unlimited;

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
        // No container of apvm's has a terminal: one there is this machine's
        assert_eq!(
            paths(&format!("{}/dev/sda\n/dev/pts/0\n", rootful())),
            ["/dev/sda", "/dev/pts/0"]
        );
    }

    /// Recorded in Debian 12 and 13 and Fedora 43 (SELinux), in virtual
    /// machines, and on GitHub's runners in Ubuntu and in the Podman machines of
    /// macOS (SELinux) and Windows (WSL 2), with apvm's options: `== <system, Podman, user, runtime>`.
    const RECORDED: &str = include_str!("fixtures/podmans.txt");

    #[test]
    fn no_podman_without_settings_adds_anything() {
        let reports = RECORDED.split("== ").skip(1);
        let reports: Vec<_> = reports.filter_map(|it| it.split_once('\n')).collect();
        assert_eq!(reports.len(), 11);
        for (name, report) in reports {
            assert_eq!(paths(report), Vec::<String>::new(), "{name}");
        }
    }

    /// The lines were recorded, each with a setting that names the place.
    #[test]
    fn what_is_put_over_a_place_of_the_containers_own_is_told() {
        let kept = |at: &str| {
            let is_other = |line: &&str| line.split(' ').nth(4) != Some(at);
            let lines = ROOTLESS.split_inclusive('\n').filter(is_other);
            lines.collect::<String>()
        };
        for (at, mount) in [
            (
                "/proc/fs",
                "0:27 / /proc/fs ro - tmpfs tmpfs rw,seclabel,inode64",
            ),
            ("/proc/fs", "0:79 /fs /proc/fs ro - proc none rw"),
            ("/proc/fs", "0:131 / /proc/fs ro - proc proc rw"),
            ("/sys", "0:88 / /sys rw - tmpfs none rw"),
            ("/sys", "0:80 /class /sys rw - sysfs none rw"),
            ("/sys/block", "0:88 / /sys/block rw - tmpfs none rw"),
            ("/sys/block", "0:88 / /sys/block rw - tmpfs none ro"),
            (
                "/sys/class/net",
                "0:80 /class/net /sys/class/net ro - sysfs none rw",
            ),
            // Its options tell that nothing hides it, in a place that has that
            ("/sys/firmware", "0:88 / /sys/firmware rw - tmpfs none rw"),
            ("/sys/firmware", "0:88 /ro /sys/firmware rw - tmpfs none ro"),
            ("/proc/kcore", "0:88 /secret /proc/kcore rw - tmpfs none rw"),
            ("/proc/kcore", "0:88 /null /proc/kcore rw - ext4 none rw"),
            ("/dev", "0:6 / /dev rw - devtmpfs udev rw,size=1k,mode=755"),
            ("/dev", "0:88 / /dev rw - tmpfs none rw"),
            ("/dev", "0:88 / /dev rw - tmpfs none rw,size=65536k"),
            ("/dev", "0:88 / /dev rw - tmpfs none rw,mode=755"),
            (
                "/dev/console",
                "0:88 /secret /dev/console rw - tmpfs none rw",
            ),
            ("/dev/null", "0:77 /tty /dev/null rw - tmpfs none rw"),
            ("/dev/zero", "0:88 /zero /dev/zero rw - ext4 none rw"),
            ("/dev/shm", "0:88 /sub /dev/shm rw - tmpfs none rw"),
            (
                "/dev/pts",
                "0:28 / /dev/pts rw - devpts devpts rw,gid=5,mode=600,ptmxmode=000",
            ),
            (
                "/sys/fs/cgroup",
                "0:35 /../../.. /sys/fs/cgroup rw - cgroup2 none rw,nsdelegate",
            ),
            ("/sys/fs/cgroup", "0:88 / /sys/fs/cgroup rw - tmpfs none rw"),
        ] {
            let report = format!("{}2 1 {mount}\n", kept(at));
            assert_eq!(paths(&report), [at], "{mount}");
        }
        // The old control groups, one of them this machine's
        let own = " / /sys/fs/cgroup/cpuset ";
        let foreign = RECORDED.replacen(own, &own.replacen('/', "/../..", 1), 1);
        let (_, report) = foreign.split_once('\n').expect("a report");
        let report = report.split("== ").next().expect("the first one");
        assert_eq!(paths(report), ["/sys/fs/cgroup/cpuset"]);
    }

    /// Recorded: runtimes put their own on top of what the settings name.
    #[test]
    fn what_nobody_gets_to_is_not_told() {
        let below = "2 1 0:88 / /sys/firmware rw - tmpfs none rw\n";
        let on_top = "3 2 0:120 / /sys/firmware ro - tmpfs tmpfs rw,size=0k\n";
        let plain: Vec<String> = Vec::new();
        assert_eq!(paths(&format!("{ROOTLESS}{below}{on_top}")), plain);
        // Alone, or beside it
        for both in [[below, ""], [below, &on_top.replacen("3 2", "3 1", 1)]] {
            let report = format!("{ROOTLESS}{}", both.concat());
            assert_eq!(paths(&report), ["/sys/firmware"], "{both:?}");
        }
        // Something on a folder within does not cover the rest
        let within = "3 2 0:120 / /sys/firmware/a ro - tmpfs tmpfs rw,nr_inodes=1\n";
        let report = format!("{ROOTLESS}{below}{within}");
        assert_eq!(paths(&report), ["/sys/firmware"]);
    }

    /// Newer runtimes hide more, and say so: with a file system without room.
    #[test]
    fn a_new_hidden_place_is_known_by_what_hides_it() {
        for mount in [
            "0:78 / /proc/new ro - tmpfs tmpfs ro,context=\"a:b:c1,c2\",size=4k,nr_inodes=1",
            "0:78 / /sys/new ro - tmpfs tmpfs rw,size=4k,nr_inodes=2,inode64",
            "0:6 /null /proc/new ro - devtmpfs udev rw",
            "0:7 / /sys/devices/system/cpu/cpu0/thermal_throttle ro - tmpfs tmpfs ro",
        ] {
            let report = format!("{ROOTLESS}2 1 {mount}\n");
            assert_eq!(paths(&report), Vec::<String>::new(), "{mount}");
        }
        for mount in [
            "0:7 / /sys/new ro - tmpfs tmpfs ro,nr_inodes=20",
            "0:7 / /sys/thermal_throttled ro - tmpfs tmpfs ro",
        ] {
            let report = format!("{ROOTLESS}2 1 {mount}\n");
            assert_eq!(paths(&report).len(), 1, "{mount}");
        }
    }

    #[test]
    fn what_only_the_script_knows_is_told() {
        let report = format!("{ROOTLESS}other /proc\nother /dev/zero\n");
        assert_eq!(paths(&report), ["/proc", "/dev/zero"]);
    }

    /// The script itself: here all is as it should be, and with another number,
    /// or a file in a device's place, it is not.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_script_knows_devices_and_its_own_proc() {
        let says = |script: &str| {
            let mut shell = std::process::Command::new("sh");
            let done = shell.args(["-c", script]).output().expect("a shell");
            String::from_utf8_lossy(&done.stdout).into_owned()
        };
        assert_eq!(says(OTHERS), "");
        assert_eq!(says(&OTHERS.replace("1:9", "1:8")), "other /dev/urandom\n");
        let elsewhere = OTHERS.replace("/dev/${", "/etc/host${");
        assert_eq!(says(&elsewhere).lines().count(), 6);
        let foreign = OTHERS.replace("/proc/self/stat", "/proc/1/stat");
        assert_eq!(says(&foreign), "other /proc\n");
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
        // Never the search from `/`: that would be all of this machine
        let lines = REPORT.lines().filter(|line| !line.starts_with("find / "));
        let script = lines
            .collect::<Vec<_>>()
            .join("\n")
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

    /// The places that [`REPORT`] searches, but for `/dev`.
    const SEARCHED: &str = "find / /run /run/secrets /tmp /var/tmp /work -xdev";

    /// The script itself, with a folder of this machine in the place of `/`:
    /// what is in none of the mounts is found, also in a folder below.
    #[cfg(unix)]
    #[test]
    fn a_device_outside_of_dev_is_told() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let at = |name: &str| root.path().join(name).display().to_string();
        std::fs::create_dir_all(at("some/where")).expect("a folder");
        std::fs::write(at("some/where/disk"), "").expect("a file");
        let line = REPORT.lines().find(|line| line.starts_with(SEARCHED));
        // A file stands for a device, which only root can make
        let script = line
            .expect("the search")
            .replace(
                SEARCHED,
                &format!("find {}/ /none -xdev", root.path().display()),
            )
            .replace("-type b -o -type c", "-type f");
        let mut shell = std::process::Command::new("sh");
        let done = shell.args(["-c", &script]).output().expect("a shell");
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert_eq!(said, format!("{}\n", at("some/where/disk")));
        let report = format!("{ROOTLESS}{said}");
        assert_eq!(paths(&report), [at("some/where/disk")]);
    }

    /// A device can be made in each file system of the container's own.
    #[test]
    fn every_place_of_the_containers_own_is_searched() {
        let limits = crate::run::Limits::of(None);
        let all = crate::run::run_args(Kind::Podman, "img", limits, Unlimited::default(), 0);
        let places = all.windows(2).filter(|two| two[0] == "--tmpfs");
        let places: Vec<_> = places.filter_map(|two| two[1].split(':').next()).collect();
        assert_eq!(places.len(), 6);
        for place in places.into_iter().filter(|it| !it.starts_with("/dev/")) {
            assert!(SEARCHED.split(' ').any(|it| it == place), "{place}");
        }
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

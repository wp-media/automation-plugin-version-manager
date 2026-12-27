//! Whether apvm itself runs in a container.
//!
//! In doubt the answer is no: a wrong yes would keep a user from container
//! builds, after a wrong no the search for an engine fails with its own
//! message. So only what the engines themselves do to a container counts, and
//! nothing without a mount of [`ENGINE_FILES`]. What looks like a sign but is
//! not:
//!
//! - `/.dockerenv` and `/run/.containerenv` alone: a machine made from a
//!   container's export (WSL, LXC, a chroot) keeps them.
//! - The variable `container`: a user can set it, and no engine needs it.
//! - `containers` in a cgroup or in the root's mount, and
//!   `/run/systemd/container`: machines that are used like a computer of
//!   their own have them too (OrbStack, LXC).

use std::path::Path;

/// The files every container gets from its engine, as mounts: on them the
/// engine shows where it keeps the originals.
const ENGINE_FILES: [&str; 3] = ["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"];

/// Parts of the paths where engines keep [`ENGINE_FILES`].
const ENGINE_FOLDERS: [&str; 5] = [
    // Docker, rootful and rootless
    "/docker/containers/",
    // Podman
    "/overlay-containers/",
    // containerd's nerdctl
    "/etchosts/",
    // Kubernetes
    "/kubelet/pods/",
    // BuildKit, a `RUN` of `docker build`, which has no other sign:
    // `…/buildkit/executor/` in Docker, `…/runc-overlayfs/executor/` in a
    // builder of its own (`docker buildx create`, GitHub's
    // `setup-buildx-action`)
    "/executor/",
];

/// Whether apvm runs in a container (Docker, Podman, Kubernetes, a step of an
/// image build), where it must not start another one.
///
/// Always `false` but on Linux, and in what is used like a computer of its
/// own: a virtual machine, WSL, LXC, an OrbStack machine. What cannot be read
/// counts as absent.
#[must_use]
pub fn inside_container() -> bool {
    cfg!(target_os = "linux")
        && Facts::read(Path::new("/"), |name| std::env::var(name).ok()).inside()
}

/// What this machine shows of being a container.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Facts {
    /// An engine's marker file exists: Docker's `/.dockerenv` or Podman's
    /// `/run/.containerenv`.
    marker: bool,
    /// WSL's `/run/WSL` exists. A container that runs under WSL lacks it.
    wsl: bool,
    /// `KUBERNETES_SERVICE_HOST` is set, and not to nothing.
    kubernetes: bool,
    /// The text of `/proc/self/mountinfo`.
    mounts: String,
}

impl Facts {
    /// Collects the facts.
    ///
    /// # Arguments
    ///
    /// * `root` - Where the file system starts: `/` but in tests
    /// * `variable` - Reads an environment variable
    fn read(root: &Path, variable: impl Fn(&str) -> Option<String>) -> Self {
        let exists = |path| root.join(path).exists();
        let mounts = std::fs::read(root.join("proc/self/mountinfo")).unwrap_or_default();
        Self {
            marker: exists(".dockerenv") || exists("run/.containerenv"),
            wsl: exists("run/WSL"),
            kubernetes: variable("KUBERNETES_SERVICE_HOST").is_some_and(|host| !host.is_empty()),
            // A path may hold any bytes
            mounts: String::from_utf8_lossy(&mounts).into_owned(),
        }
    }

    /// Whether they are the facts of a container: one of [`ENGINE_FILES`] is
    /// a mount, and either it comes from an engine's folder, or a marker file
    /// (but under WSL) or Kubernetes' variable is there too.
    fn inside(&self) -> bool {
        let mut sources = self.mounts.lines().filter_map(engine_file_source);
        if (self.marker && !self.wsl) || self.kubernetes {
            return sources.next().is_some();
        }
        sources.any(|source| ENGINE_FOLDERS.iter().any(|folder| source.contains(folder)))
    }
}

/// Where the mount of one of [`ENGINE_FILES`] comes from: its path within the
/// file system that holds it.
///
/// # Arguments
///
/// * `line` - A line of `/proc/self/mountinfo`: ID, parent, device, the path
///   within the mounted file system, where it is mounted, and more
///
/// # Returns
///
/// `None` for every other mount, and for a line that is not whole.
fn engine_file_source(line: &str) -> Option<&str> {
    let mut fields = line.split(' ').skip(3);
    let (source, target) = (fields.next()?, fields.next()?);
    ENGINE_FILES.contains(&target).then_some(source)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// An OrbStack machine, whose own root lies in a folder `containers`.
    const ORBSTACK_MACHINE: &str = "\
106 65 0:40 /scon/containers/01M8S9RZ1N/rootfs / rw,noatime shared:6 - btrfs /dev/vdb1 rw,ssd,subvol=/scon/containers/01M8S9RZ1N
74 112 0:22 /opt/orbstack-guest/etc/resolv.conf /run/orbstack/resolv.conf ro,noatime shared:61 - overlay orbstack rw,lowerdir=/
430 172 0:40 /scon/containers/01MAW5H7B7/rootfs /mnt/machines/lab rw,noatime shared:333 - btrfs /dev/vdb1 rw,ssd,subvol=/scon/containers/01MAW5H7B7
";

    /// Containers and image builds, each as seen from inside.
    const CONTAINERS: [(&str, &str); 8] = [
        (
            "Docker",
            "\
776 725 0:108 / / rw,relatime - overlay overlay rw,lowerdir=/var/lib/docker/overlay2/l/A
785 776 0:40 /var/lib/docker/containers/2b44e6/hostname /etc/hostname rw,noatime - btrfs /dev/vdb1 rw",
        ),
        (
            "Docker on an OrbStack machine",
            "786 776 0:40 /scon/containers/01MAW5H7B7/rootfs/var/lib/docker/containers/2b44e6/hosts /etc/hosts rw,noatime - btrfs /dev/vdb1 rw",
        ),
        (
            "rootless Docker",
            "797 786 0:40 /home/qa/.local/share/docker/containers/2ff202/resolv.conf /etc/resolv.conf rw,noatime - btrfs /dev/vdb1 rw",
        ),
        (
            "rootless Podman",
            "788 789 0:101 /containers/overlay-containers/422cb1/userdata/resolv.conf /etc/resolv.conf rw,nosuid,nodev,relatime - tmpfs tmpfs rw",
        ),
        (
            "Docker's own BuildKit",
            "788 779 0:40 /var/lib/docker/buildkit/executor/hosts.y2e7lx /etc/hosts ro,nosuid,nodev,noexec,noatime master:284 - btrfs /dev/vdb1 rw",
        ),
        (
            "a BuildKit builder in a container",
            "836 828 0:40 /var/lib/docker/volumes/buildx_buildkit_b0_state/_data/runc-overlayfs/executor/hosts.00wury /etc/hosts ro,noatime master:284 - btrfs /dev/vdb1 rw",
        ),
        (
            "nerdctl",
            "912 900 8:1 /var/lib/nerdctl/1935db59/etchosts/default/5c1e/hosts /etc/hosts rw,relatime - ext4 /dev/sda1 rw",
        ),
        (
            "Kubernetes",
            "1290 1270 259:1 /var/lib/kubelet/pods/6f1c/etc-hosts /etc/hosts rw,relatime - ext4 /dev/nvme0n1p1 rw",
        ),
    ];

    /// `/etc/hosts` as a mount whose source names no engine: Docker's folder
    /// on a disk of its own.
    const UNNAMED: &str =
        "786 776 8:17 /containers/2b44e6/hosts /etc/hosts rw,relatime - ext4 /dev/sdb1 rw";

    /// The facts of a machine that shows nothing but these mounts.
    fn with_mounts(mounts: &str) -> Facts {
        Facts {
            mounts: mounts.to_string(),
            ..Facts::default()
        }
    }

    #[test]
    fn a_machine_without_a_sign_is_no_container() {
        assert!(!Facts::default().inside());
        for mounts in [ORBSTACK_MACHINE, UNNAMED] {
            assert!(!with_mounts(mounts).inside(), "{mounts}");
        }
    }

    #[test]
    fn an_engines_file_from_an_engines_folder_is_enough() {
        for (engine, mounts) in CONTAINERS {
            assert!(with_mounts(mounts).inside(), "{engine}");
        }
    }

    #[test]
    fn a_marker_or_kubernetes_needs_the_mount_of_an_engines_file() {
        for (marker, kubernetes) in [(true, false), (false, true)] {
            for (mounts, expected) in [("", false), (ORBSTACK_MACHINE, false), (UNNAMED, true)] {
                let facts = Facts {
                    marker,
                    kubernetes,
                    ..with_mounts(mounts)
                };
                assert_eq!(facts.inside(), expected, "{facts:?}");
            }
        }
    }

    #[test]
    fn under_wsl_the_marker_is_no_sign_but_the_others_are() {
        let wsl = Facts {
            marker: true,
            wsl: true,
            ..with_mounts(UNNAMED)
        };
        assert!(!wsl.inside());
        let kubernetes = Facts {
            kubernetes: true,
            ..wsl.clone()
        };
        assert!(kubernetes.inside());
        let docker = Facts {
            mounts: CONTAINERS[0].1.to_string(),
            ..wsl
        };
        assert!(docker.inside());
    }

    #[test]
    fn only_a_whole_line_about_an_engines_file_has_a_source() {
        for file in ENGINE_FILES {
            let line = format!("52 25 8:1 /home/qa/f {file} rw - ext4 /dev/sda1 rw");
            assert_eq!(engine_file_source(&line), Some("/home/qa/f"));
        }
        for line in [
            // Seen on an engine's host
            "51 25 8:1 /var/lib/docker/containers/2b44e6/hosts /srv/hosts rw - ext4 /dev/sda1 rw",
            // A similar name
            "54 25 8:1 /var/lib/docker/containers/2b44e6/hosts /etc/hosts.allow rw - ext4 /dev/sda1 rw",
            "",
            "56 25 8:1",
            "56 25 8:1 /var/lib/docker/containers/2b44e6/hosts",
        ] {
            assert_eq!(engine_file_source(line), None, "{line}");
        }
    }

    #[test]
    fn a_users_own_mount_of_the_file_is_no_sign() {
        for line in [
            "52 25 8:1 /home/qa/hosts /etc/hosts rw - ext4 /dev/sda1 rw",
            // On an OrbStack machine every path holds `/containers/`
            "52 25 0:40 /scon/containers/01M8S9RZ1N/rootfs/home/qa/hosts /etc/hosts rw - btrfs /dev/vdb1 rw",
            // An engine's folder in the options only
            "53 25 0:40 /etc/hosts /etc/hosts rw - overlay overlay rw,upperdir=/var/lib/docker/containers/x",
            // A similar name
            "55 25 8:1 /srv/mydocker/containersx/hosts /etc/hosts rw - ext4 /dev/sda1 rw",
        ] {
            assert!(!with_mounts(line).inside(), "{line}");
        }
    }

    #[test]
    fn nothing_there_reads_as_no_facts() {
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(Facts::read(root.path(), |_| None), Facts::default());
        // Set to nothing is as good as not set
        let facts = Facts::read(root.path(), |_| Some(String::new()));
        assert_eq!(facts, Facts::default());
    }

    #[test]
    fn each_fact_is_read_from_its_own_place() {
        let wsl = Facts {
            wsl: true,
            ..Facts::default()
        };
        let marker = Facts {
            marker: true,
            ..Facts::default()
        };
        // Bytes that are not UTF-8 lose nothing else
        let mounts = with_mounts("1 /\u{fffd} /srv\n2");
        for (file, expected) in [
            ("run/WSL", wsl),
            (".dockerenv", marker.clone()),
            ("run/.containerenv", marker),
            ("proc/self/mountinfo", mounts),
        ] {
            let root = tempfile::tempdir().expect("a temporary directory");
            let path = root.path().join(file);
            let folder = path.parent().expect("a file has a folder");
            fs::create_dir_all(folder).expect("the folder");
            fs::write(&path, b"1 /\xff /srv\n2").expect("the file");
            assert_eq!(Facts::read(root.path(), |_| None), expected, "{file}");
        }
    }

    #[test]
    fn of_the_variables_only_kubernetes_own_is_a_fact() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let facts = Facts::read(root.path(), |name| {
            (name == "KUBERNETES_SERVICE_HOST").then(|| "10.0.0.1".to_string())
        });
        let kubernetes = Facts {
            kubernetes: true,
            ..Facts::default()
        };
        assert_eq!(facts, kubernetes);
        let facts = Facts::read(root.path(), |name| {
            (name != "KUBERNETES_SERVICE_HOST").then(|| "docker".to_string())
        });
        assert_eq!(facts, Facts::default());
    }

    /// Judges the real machine where the answer is known: told by
    /// `APVM_TEST_INSIDE_CONTAINER` (`true` or `false`), on GitHub's runners
    /// (virtual machines; this repository has no container jobs), and on
    /// systems without containers of their own.
    #[test]
    fn this_machine_is_judged_right() {
        let told = std::env::var("APVM_TEST_INSIDE_CONTAINER").ok();
        let runner = std::env::var("RUNNER_ENVIRONMENT").ok();
        let expected = match (told.as_deref(), runner.as_deref()) {
            (Some("true"), _) => true,
            (Some(_), _) | (None, Some("github-hosted")) => false,
            _ if cfg!(not(target_os = "linux")) => false,
            _ => {
                eprintln!("skipped: APVM_TEST_INSIDE_CONTAINER is not set");
                return;
            }
        };
        assert_eq!(inside_container(), expected);
    }
}

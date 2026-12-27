//! Whether apvm itself runs in a container.
//!
//! Only signs that the common engines leave themselves count. What looks like
//! one but is not: a cgroup or a root mount with `containers` in its path, and
//! `/run/systemd/container`, are also there on machines that are used like a
//! computer of their own (an OrbStack machine, LXC, WSL).

use std::path::Path;

/// The files every container gets from its engine, as mounted: on them the
/// engine shows where it keeps the originals.
const ENGINE_FILES: [&str; 3] = ["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"];

/// Parts of the paths where engines keep [`ENGINE_FILES`].
const ENGINE_FOLDERS: [&str; 4] = [
    // Docker, rootful and rootless
    "/docker/containers/",
    // Podman
    "/overlay-containers/",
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
/// own: a virtual machine, WSL, LXC, an OrbStack machine. A sign that cannot
/// be read counts as absent.
#[must_use]
pub fn inside_container() -> bool {
    // Elsewhere a variable such as KUBERNETES_SERVICE_HOST says nothing.
    cfg!(target_os = "linux")
        && Facts::read(Path::new("/"), |name| std::env::var(name).ok()).inside()
}

/// What this machine shows of being a container.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Facts {
    /// Docker's `/.dockerenv` exists.
    docker_file: bool,
    /// Podman's `/run/.containerenv` exists.
    podman_file: bool,
    /// `WSL_DISTRO_NAME` is set.
    wsl_name: bool,
    /// WSL's `/run/WSL` exists.
    wsl_folder: bool,
    /// `KUBERNETES_SERVICE_HOST` is set.
    kubernetes: bool,
    /// The variable `container`, which names the kind of container.
    kind: Option<String>,
    /// The text of `/proc/self/mountinfo`.
    mounts: String,
}

impl Facts {
    /// Collects the facts.
    ///
    /// # Arguments
    ///
    /// * `root` - Where the file system starts: `/` but in tests
    /// * `variable` - Reads an environment variable; empty counts as not set
    fn read(root: &Path, variable: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name| variable(name).filter(|value| !value.is_empty());
        let mounts = std::fs::read(root.join("proc/self/mountinfo")).unwrap_or_default();
        Self {
            docker_file: root.join(".dockerenv").exists(),
            podman_file: root.join("run/.containerenv").exists(),
            wsl_name: set("WSL_DISTRO_NAME").is_some(),
            wsl_folder: root.join("run/WSL").exists(),
            kubernetes: set("KUBERNETES_SERVICE_HOST").is_some(),
            kind: set("container"),
            // A path may hold any bytes
            mounts: String::from_utf8_lossy(&mounts).into_owned(),
        }
    }

    /// Whether they are the facts of a container.
    fn inside(&self) -> bool {
        // A WSL distribution imported from a container's export still has
        // Docker's file. A container that runs under WSL lacks `/run/WSL`.
        let wsl = self.wsl_name && self.wsl_folder;
        (self.docker_file && !wsl)
            || self.podman_file
            || self.kubernetes
            // Not `lxc` or `systemd-nspawn`: those are machines
            || matches!(self.kind.as_deref(), Some("docker" | "podman" | "oci"))
            || self.mounts.lines().any(is_engine_mount)
    }
}

/// Whether a mount puts one of [`ENGINE_FILES`] in place from an engine's
/// folder.
///
/// # Arguments
///
/// * `line` - A line of `/proc/self/mountinfo`: ID, parent, device, the path
///   within the mounted file system, where it is mounted, and more
fn is_engine_mount(line: &str) -> bool {
    let mut fields = line.split(' ').skip(3);
    let (Some(source), Some(target)) = (fields.next(), fields.next()) else {
        return false;
    };
    ENGINE_FILES.contains(&target) && ENGINE_FOLDERS.iter().any(|folder| source.contains(folder))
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
    const CONTAINERS: [(&str, &str); 7] = [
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
            "Kubernetes",
            "1290 1270 259:1 /var/lib/kubelet/pods/6f1c/etc-hosts /etc/hosts rw,relatime - ext4 /dev/nvme0n1p1 rw",
        ),
    ];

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
        assert!(!with_mounts(ORBSTACK_MACHINE).inside());
    }

    #[test]
    fn each_sign_alone_is_enough() {
        let none = Facts::default;
        for facts in [
            Facts {
                docker_file: true,
                ..none()
            },
            Facts {
                podman_file: true,
                ..none()
            },
            Facts {
                kubernetes: true,
                ..none()
            },
        ] {
            assert!(facts.inside(), "{facts:?}");
        }
    }

    #[test]
    fn the_variable_counts_only_for_an_engine_not_for_a_machine() {
        for (kind, expected) in [
            ("docker", true),
            ("podman", true),
            ("oci", true),
            ("lxc", false),
            ("systemd-nspawn", false),
            ("wsl", false),
            ("Docker", false),
        ] {
            let facts = Facts {
                kind: Some(kind.to_string()),
                ..Facts::default()
            };
            assert_eq!(facts.inside(), expected, "{kind}");
        }
    }

    #[test]
    fn an_engines_file_mounts_are_enough() {
        for (engine, mounts) in CONTAINERS {
            assert!(with_mounts(mounts).inside(), "{engine}");
        }
    }

    #[test]
    fn a_wsl_distribution_made_from_a_container_is_no_container() {
        let wsl = Facts {
            docker_file: true,
            wsl_name: true,
            wsl_folder: true,
            ..Facts::default()
        };
        assert!(!wsl.inside());
        // Both signs of WSL are needed: a container can be given the variable
        // or have such a folder
        for facts in [
            Facts {
                wsl_name: false,
                ..wsl.clone()
            },
            Facts {
                wsl_folder: false,
                ..wsl.clone()
            },
        ] {
            assert!(facts.inside(), "{facts:?}");
        }
        // They only excuse Docker's file
        let podman = Facts {
            podman_file: true,
            ..wsl
        };
        assert!(podman.inside());
    }

    #[test]
    fn a_mount_counts_only_with_an_engines_folder_and_an_engines_file() {
        for line in [
            // An engine's folder mounted elsewhere: seen on its host
            "50 25 8:1 /var/lib/docker/containers/2b44e6/mounts/shm /var/lib/docker/containers/2b44e6/mounts/shm rw - tmpfs shm rw",
            "51 25 8:1 /var/lib/docker/containers/2b44e6/hosts /srv/hosts rw - ext4 /dev/sda1 rw",
            // The file mounted from elsewhere
            "52 25 8:1 /home/qa/hosts /etc/hosts rw - ext4 /dev/sda1 rw",
            // … on an OrbStack machine, where every path holds `/containers/`
            "52 25 0:40 /scon/containers/01M8S9RZ1N/rootfs/home/qa/hosts /etc/hosts rw - btrfs /dev/vdb1 rw",
            // The folder only after the target, in the options
            "53 25 0:40 /etc/hosts /etc/hosts rw - overlay overlay rw,upperdir=/var/lib/docker/containers/x",
            // Similar names
            "54 25 8:1 /var/lib/docker/containers/2b44e6/hosts /etc/hosts.allow rw - ext4 /dev/sda1 rw",
            "55 25 8:1 /srv/mydocker/containersx/hosts /etc/hosts rw - ext4 /dev/sda1 rw",
            // Not whole lines
            "",
            "56 25 8:1",
            "56 25 8:1 /var/lib/docker/containers/2b44e6/hosts",
        ] {
            assert!(!is_engine_mount(line), "{line}");
        }
    }

    #[test]
    fn nothing_there_reads_as_no_facts() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let facts = Facts::read(root.path(), |_| None);
        assert_eq!(facts, Facts::default());
        // A variable set to nothing is as good as none
        let facts = Facts::read(root.path(), |_| Some(String::new()));
        assert_eq!(facts, Facts::default());
    }

    #[test]
    fn each_fact_is_read_from_its_own_place() {
        let root = tempfile::tempdir().expect("a temporary directory");
        for folder in ["proc/self", "run/WSL"] {
            fs::create_dir_all(root.path().join(folder)).expect("a folder");
        }
        let read = |name: &'static str, value: &'static str| {
            Facts::read(root.path(), move |asked| {
                (asked == name).then(|| value.to_string())
            })
        };
        let folder = Facts {
            wsl_folder: true,
            ..Facts::default()
        };
        assert_eq!(read("PATH", "/bin"), folder);
        assert_eq!(
            read("WSL_DISTRO_NAME", "Debian"),
            Facts {
                wsl_name: true,
                ..folder.clone()
            }
        );
        assert_eq!(
            read("KUBERNETES_SERVICE_HOST", "10.0.0.1"),
            Facts {
                kubernetes: true,
                ..folder.clone()
            }
        );
        assert_eq!(
            read("container", "podman"),
            Facts {
                kind: Some("podman".to_string()),
                ..folder.clone()
            }
        );

        fs::write(root.path().join(".dockerenv"), "").expect("Docker's file");
        let docker = Facts {
            docker_file: true,
            ..folder
        };
        assert_eq!(read("PATH", "/bin"), docker);
        fs::write(root.path().join("run/.containerenv"), "").expect("Podman's file");
        let podman = Facts {
            podman_file: true,
            ..docker
        };
        assert_eq!(read("PATH", "/bin"), podman);
        // Bytes that are not UTF-8 lose nothing else
        fs::write(root.path().join("proc/self/mountinfo"), b"1 /\xff /srv\n2").expect("the mounts");
        assert_eq!(
            read("PATH", "/bin"),
            Facts {
                mounts: "1 /\u{fffd} /srv\n2".to_string(),
                ..podman
            }
        );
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

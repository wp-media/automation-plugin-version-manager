//! The container of a build in a real engine, with steps that mean harm.
//! Ignored, as `engine_e2e.rs`, and run the same way:
//!
//! ```text
//! APVM_E2E_THROWAWAY=1 APVM_E2E_CONTAINER=docker cargo test -p apvm-container --test run_e2e -- --ignored
//! ```
//!
//! - `APVM_E2E_CONTAINER`: `docker` or `podman`; without it nothing runs.
//! - `GITHUB_ACTIONS=true` or `APVM_E2E_THROWAWAY=1`: this machine may lose
//!   apvm's images and containers; without it the tests fail.
//! - `APVM_E2E_RESTART`: a command that starts Docker anew, such as
//!   `sudo systemctl restart docker`, for the test that needs it.
//!
//! They make the image with PHP 7.4 if it is missing, and leave it there.
//!
//! Each looks at everything the engine has left at its end, so they run one
//! after the other ([`TURN`]), and need an engine without other containers.
#![cfg(unix)]

mod common;

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use apvm_container::run::{Container, End, Ended, Limits};
use apvm_container::{Engine, Error, Kind, Php};
use tokio::sync::Mutex;

use common::{engine, this_test};

/// Held by the test that runs.
static TURN: Mutex<()> = Mutex::const_new(());

/// Makes the copies of this program that tests start behave as their children.
const CHILD: &str = "APVM_E2E_CHILD";

/// The most a zip may have in these tests.
const MOST: u64 = 5 << 20;

/// A step that ignores every signal it can.
const STAY: &str = "trap '' TERM INT HUP QUIT; echo in; while :; do sleep 1; done";

/// The image the containers have. The tests that only want to know what is
/// left after them ask for it first.
async fn image(engine: &Engine) -> String {
    let image = engine.image(Php::V7_4).await.expect("the image");
    image.name().to_string()
}

/// Runs an engine command to its end.
///
/// # Returns
///
/// Its stdout, or its stderr if it failed.
async fn ask(engine: &Engine, args: &[&str]) -> Result<String, String> {
    let mut command = engine.command();
    let output = apvm_process::output(command.args(args)).await;
    let output = output.expect("the engine's program");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    if output.status.success() {
        Ok(text(&output.stdout))
    } else {
        Err(text(&output.stderr))
    }
}

/// All containers in any state, and all volumes.
async fn left(engine: &Engine) -> (String, String) {
    let format = "{{.Names}} {{.Status}}";
    let containers = ask(engine, &["ps", "-a", "--format", format]).await;
    let volumes = ask(engine, &["volume", "ls", "-q"]).await;
    (
        containers.expect("the containers"),
        volumes.expect("the volumes"),
    )
}

/// Waits until no container and no volume is left.
async fn nothing_is_left(engine: &Engine, after: &str) {
    let started = Instant::now();
    loop {
        let left = left(engine).await;
        if left == (String::new(), String::new()) {
            println!("{after}: gone after {:?}", started.elapsed());
            return;
        }
        let patience = Duration::from_secs(40);
        assert!(started.elapsed() < patience, "{after}: {left:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Starts the container of a build without a time limit.
async fn start(engine: &Engine) -> Container {
    start_within(engine, Limits::of(None)).await
}

/// Starts the container of a build.
async fn start_within(engine: &Engine, limits: Limits) -> Container {
    let container = engine.start(&image(engine).await, limits).await;
    container.expect("a container")
}

/// How a step ended, its stdout and stderr.
type Said = (Ended, String, String);

/// Runs a step in a folder to its end.
async fn step(container: &Container, dir: &str, command: &str) -> Said {
    let ran = container.exec(dir, command, 1 << 20).await;
    let ran = ran.expect("the engine's program");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    (ran.ended, text(&ran.stdout), text(&ran.stderr))
}

/// Runs a step in `/work` that must succeed, for its stdout.
async fn does(container: &Container, command: &str) -> String {
    let (ended, out, err) = step(container, "/work", command).await;
    assert_eq!(ended, Ended::Done, "{command}: {out}\n{err}");
    out
}

/// A tar of a folder, made by this machine's `tar`.
fn tar_of(folder: &Path) -> File {
    let mut tar = tempfile::tempfile().expect("a file");
    let made = std::process::Command::new("tar")
        .args(["-cf", "-", "-C"])
        .arg(folder)
        .arg(".")
        .stdout(tar.try_clone().expect("the file"))
        .status();
    assert!(made.expect("tar").success());
    tar.rewind().expect("its start");
    tar
}

/// Copies a file out of the container.
async fn copy(container: &mut Container, path: &str) -> Result<Vec<u8>, Error> {
    let mut to = tempfile::tempfile().expect("a file");
    let size = container
        .get(path, to.try_clone().expect("the file"), MOST)
        .await?;
    let mut content = Vec::new();
    to.rewind().expect("its start");
    to.read_to_end(&mut content).expect("its content");
    assert_eq!(content.len() as u64, size);
    Ok(content)
}

/// Runs a test once more in a process of its own, as a [`CHILD`], whose Podman
/// has other settings.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `name` - The test
/// * `settings` - The content of `containers.conf`
///
/// # Panics
///
/// If it fails. Its containers are removed before: with the settings gone, the
/// program that Podman has beside each container cannot clean up, and what
/// stays would fail every later test.
async fn passes_with(engine: &Engine, name: &str, settings: &str) {
    let folder = tempfile::tempdir().expect("a folder");
    let file = folder.path().join("containers.conf");
    std::fs::write(&file, settings).expect("the settings");
    let done = this_test(name)
        .env(CHILD, "1")
        .env("CONTAINERS_CONF", &file)
        .output()
        .expect("a copy of this test");
    let said = [done.stdout, done.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    let is_good = done.status.success() && said.contains("1 passed");
    if !is_good {
        remove_builds(engine, &file).await;
    }
    assert!(is_good, "with {settings}{said}");
}

/// Removes the containers of builds with the Podman settings they were made with.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `settings` - The path of `containers.conf`
async fn remove_builds(engine: &Engine, settings: &Path) {
    let podman = async |args: &[&str]| {
        let mut command = engine.command();
        command.args(args).env("CONTAINERS_CONF", settings);
        apvm_process::output(&mut command).await.expect("podman")
    };
    let ours = ["ps", "-aq", "--filter", "name=^apvm-build-"];
    let listed = podman(&ours).await.stdout;
    for id in String::from_utf8_lossy(&listed).lines() {
        let removed = podman(&["rm", "-f", "-v", "-t", "0", id]).await;
        println!("removed {id}: {:?}", removed.status);
    }
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_build_goes_in_runs_and_comes_out() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    image(&engine).await;
    nothing_is_left(&engine, "before").await;

    // What a terminal would take for Ctrl-P Ctrl-Q, the engines' "detach", and
    // more than a pipe holds
    let content = [b"\x10\x11 \0\r\n\xff".repeat(100_000), b"end".to_vec()].concat();
    let sources = tempfile::tempdir().expect("a folder");
    let repo = sources.path().join("wp-rocket");
    std::fs::create_dir(&repo).expect("a folder");
    std::fs::write(repo.join("file"), &content).expect("a file");
    let mut container = start(&engine).await;
    let tar = tar_of(sources.path());
    container.put(tar).await.expect("the sources go in");

    let dir = "/work/wp-rocket";
    let script = "set -e; pwd; umask; d=$(mktemp -d); echo \"$d\"; cd ~; pwd; echo $CI; \
                  echo warning >&2; cp \"$OLDPWD/file\" /work/wp-rocket-3.24.5.zip; \
                  mkdir /work/x.zip; ln -s /etc/passwd /work/y.zip; mkfifo /work/z.zip; exit 7";
    let (ended, out, err) = step(&container, dir, script).await;
    assert_eq!((ended, err.as_str()), (Ended::Failed(Some(7)), "warning"));
    let out: Vec<&str> = out.lines().collect();
    assert_eq!(
        [out[0], out[1], out[3], out[4]],
        [dir, "0022", "/work/home", "1"]
    );
    assert!(out[2].starts_with("/work/tmp/"), "{out:?}");
    // What builds use works with what a step may do
    let tools = "set -e; cd /work/wp-rocket; git init -q; git add file; \
                 git -c user.name=a -c user.email=a@example.test commit -qm a; \
                 echo '{\"name\":\"a/a\",\"autoload\":{\"classmap\":[]}}' >composer.json; \
                 composer -n -q dump-autoload; test -f vendor/autoload.php; \
                 echo '{\"name\":\"a\",\"scripts\":{\"go\":\"node a.js\"}}' >package.json; \
                 echo 'const w = require(\"worker_threads\"); \
                 if (w.isMainThread) { new w.Worker(__filename); \
                 console.log(require(\"child_process\").execSync(\"php -r \\\"echo PHP_VERSION;\\\"\") + \"\"); }' >a.js; \
                 npm run -s go";
    assert!(does(&container, tools).await.starts_with("7.4."));
    // It was the step itself, and the container lives on
    assert_eq!(container.failure("a step", ended).await, None);

    let name = container.find("/work", "*.zip").await.expect("the zip");
    assert_eq!(name, "wp-rocket-3.24.5.zip");
    let zip = copy(&mut container, &format!("/work/{name}")).await;
    assert!(zip.expect("the zip") == content, "it changed on the way");

    let other = start(&engine).await;
    container.finish().await;
    does(&other, "true").await;
    other.finish().await;
    // `finish` waits for it
    assert_eq!(left(&engine).await, (String::new(), String::new()));
}

/// What a step tries, one line of output per attempt that worked.
const ATTEMPTS: &str = r#"
try() { if (eval "$2") >/dev/null 2>&1; then echo "it could $1"; fi; }
try 'signal process 1' 'kill -9 1 || kill -STOP 1 || kill -0 1'
try 'read its environment' 'cat /proc/1/environ'
try 'open its stdin' 'exec 3</proc/1/fd/0'
try 'write to its output' 'echo deadline >/proc/1/fd/1'
try 'read its memory' 'dd if=/proc/1/mem bs=1 count=1 skip=4194304'
try 'change its limits' 'echo max >/sys/fs/cgroup/pids.max || echo max >/sys/fs/cgroup/memory.max'
try 'be root' 'su -c true || su build'
try 'change the system' 'touch /x || touch /etc/x || touch /usr/bin/x || touch /run/x'
try 'mount' 'mount -t tmpfs none /mnt || mount -o remount,rw /'
try 'name the machine' 'hostname other'
try 'change the kernel' 'echo 1 >/proc/sys/kernel/panic || echo b >/proc/sysrq-trigger'
try 'make a device' 'mknod /work/disk b 8 0'
try 'see secrets' 'ls /run/secrets/* | grep .'
try 'replace its folder' 'mv /work /tmp/w || rmdir /work'
try 'make a user namespace' 'unshare -U true || unshare -Ur true'
try 'get hold of the program that forbids it' 'cat "$(command -v setpriv)"'
"#;

/// Shows a process's rights, with single spaces.
const RIGHTS: &str = "grep -E '^(Cap...|NoNewPrivs|Seccomp|Uid|Gid):' /proc/self/status \
                      | tr -s '\\t ' ' '";

/// What of a disk a container of a build has: its system, its volume, and the
/// files that the engine writes for it.
const ON_DISK: [&str; 7] = [
    "/",
    "/work",
    "/etc/hostname",
    "/etc/hosts",
    "/etc/resolv.conf",
    // Podman's
    "/etc/passwd",
    "/run/.containerenv",
];

/// Where it has file systems of the kernel's or in memory, and below.
const NOT_ON_DISK: [&str; 6] = ["/dev", "/proc", "/run", "/sys", "/tmp", "/var/tmp"];

/// Those file systems.
const KERNELS: [&str; 7] = [
    "cgroup2", "devpts", "devtmpfs", "mqueue", "proc", "sysfs", "tmpfs",
];

/// The mounts that no container of a build should have, each as its line of
/// `/proc/self/mountinfo` (proc_pid_mountinfo(5)): one more, one of this
/// machine's in the place of another, and a system that can be written.
///
/// # Arguments
///
/// * `report` - All lines
fn odd_mounts(report: &str) -> Vec<&str> {
    let is_below = |at: &str, folder: &str| {
        at.strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let is_odd = |line: &&str| {
        let (mount, system) = line.split_once(" - ").expect("its file system");
        let words: Vec<&str> = mount.split(' ').collect();
        let (at, options) = (words[4], words[5]);
        let kind = system.split(' ').next().expect("its type");
        let is_kernels = KERNELS.contains(&kind);
        if at == "/" {
            return !options.split(',').any(|option| option == "ro");
        }
        let is_expected = NOT_ON_DISK.iter().any(|folder| is_below(at, folder));
        !(ON_DISK.contains(&at) || is_kernels && is_expected)
    };
    report.lines().filter(is_odd).collect()
}

/// Checks what the options of `run` do, inside the container: the arguments
/// alone are pinned by unit tests.
async fn is_apart(container: &Container) {
    let mounts = does(container, "cat /proc/self/mountinfo").await;
    assert_eq!(odd_mounts(&mounts), Vec::<&str>::new(), "{mounts}");

    // The engine's filters, which process 1 has too, and apvm's on top. The
    // kernel tells their number since 5.9
    let filters = "sed -n 's/^Seccomp_filters:.//p' /proc/1/status /proc/self/status";
    let filters = does(container, filters).await;
    let filters: Vec<u32> = filters.lines().map(|n| n.parse().expect("it")).collect();
    println!("filters of process 1 and of a step: {filters:?}");
    assert!(
        filters[0] >= 1 && filters[1] == filters[0] + 1,
        "{filters:?}"
    );

    let interfaces = does(container, "ls /sys/class/net").await;
    println!("interfaces: {}", interfaces.replace('\n', " "));
    for of_engines in ["docker", "podman", "veth", "br-"] {
        let mut names = interfaces.lines();
        assert!(
            !names.any(|name| name.starts_with(of_engines)),
            "{interfaces}"
        );
    }
    for namespace in ["cgroup", "ipc", "mnt", "net", "pid", "uts"] {
        let link = format!("/proc/self/ns/{namespace}");
        // On macOS the engine's machine is another one, which cannot be asked
        let Ok(machines) = std::fs::read_link(&link) else {
            println!("not compared: {link}");
            continue;
        };
        let containers = does(container, &format!("readlink {link}")).await;
        assert!(containers.starts_with(namespace), "{containers}");
        assert_ne!(machines.to_string_lossy(), containers);
    }
}

#[test]
fn a_mount_too_many_is_seen() {
    let usual = "1 0 0:1 / / ro,relatime - overlay overlay rw\n\
                 2 1 0:2 /v/_data /work rw - ext4 /dev/sda1 rw\n\
                 3 1 0:3 / /proc rw - proc proc rw\n";
    assert_eq!(odd_mounts(usual), Vec::<&str>::new());
    for odd in [
        "1 0 0:1 / / rw,relatime - overlay overlay rw",
        "4 1 0:4 /home /mnt ro - ext4 /dev/sda1 rw",
        "4 1 0:4 /home /proc/acpi ro - ext4 /dev/sda1 rw",
        "4 1 0:4 / /process ro - tmpfs tmpfs rw",
        "4 1 0:4 /home /tmp rw - ext4 /dev/sda1 rw",
    ] {
        assert_eq!(odd_mounts(&format!("{usual}{odd}\n")), [odd]);
    }
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_step_has_no_rights_and_sees_nothing_of_this_machine() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    has_no_rights(&engine).await;
}

/// The checks of a step's rights and view.
async fn has_no_rights(engine: &Engine) {
    let container = start(engine).await;
    assert_eq!(container.added_mounts(), []);
    assert!(container.unlimited().is_none(), "{}", container.unlimited());
    assert_eq!(does(&container, ATTEMPTS).await, "");
    let none = "0000000000000000";
    let rights = does(&container, RIGHTS).await;
    for line in [
        "Uid: 1000 1000 1000 1000".to_string(),
        "Gid: 1000 1000 1000 1000".into(),
        format!("CapInh: {none}"),
        format!("CapPrm: {none}"),
        format!("CapEff: {none}"),
        format!("CapBnd: {none}"),
        format!("CapAmb: {none}"),
        "NoNewPrivs: 1".into(),
        "Seccomp: 2".into(),
    ] {
        assert!(rights.lines().any(|has| has == line), "{line}: {rights}");
    }
    let keeper = does(&container, "grep -E '^(Cap|Uid)' /proc/1/status").await;
    assert!(keeper.contains("Uid:\t0\t"), "{keeper}");
    assert_eq!(keeper.matches(none).count(), 5, "{keeper}");

    is_apart(&container).await;

    let limits = "cd /sys/fs/cgroup; cat pids.max memory.max memory.swap.max";
    assert_eq!(does(&container, limits).await, "2048\n4294967296\n0");

    let seen = "env; hostname; cat /etc/hosts; cat /proc/self/cgroup; ls /sys/class/net";
    let seen = does(&container, seen).await;
    let hostname = std::process::Command::new("uname").arg("-n").output();
    let hostname = String::from_utf8(hostname.expect("uname").stdout).expect("a name");
    for secret in ["APVM_E2E", "leak", "libpod", "slice", hostname.trim()] {
        assert!(!seen.contains(secret), "'{secret}' in {seen}");
    }
    let processes = does(&container, "ls -d /proc/[0-9]* | wc -l").await;
    let processes: u32 = processes.parse().expect("a number");
    assert!(processes < 10, "{processes} processes: this machine's?");
    container.finish().await;
    nothing_is_left(engine, "rights").await;
}

/// What the filter of `image/recipe/base.sh` does by itself, in a container
/// whose engine and AppArmor forbid no user namespace: the other tests cannot
/// tell whose doing it was. A thread is made with `clone3`, which it denies.
const FILTERED: &str = r#"
filter='setpriv --seccomp-filter /usr/local/lib/apvm/no-userns.bpf'
unshare -U echo free
$filter unshare -U echo not filtered
$filter node -e 'new (require("worker_threads").Worker)("console.log(\"thread\")", {eval: true})'
"#;

#[tokio::test]
#[ignore = "needs a real engine"]
async fn the_filter_alone_forbids_a_user_namespace_and_no_thread() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let image = image(&engine).await;
    let options = "run --rm --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
                   --security-opt seccomp=unconfined --security-opt apparmor=unconfined";
    let options: Vec<&str> = options.split_whitespace().collect();
    let script = format!("({FILTERED}) 2>&1");
    let run = [&options[..], &[&image, "sh", "-c", &script]].concat();
    let said = ask(&engine, &run).await.expect("its output");
    println!("{said}");
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 3, "{said}");
    assert_eq!((lines[0], lines[2]), ("free", "thread"));
    assert!(lines[1].ends_with("Operation not permitted"), "{said}");
    nothing_is_left(&engine, "filter").await;
}

/// Podman's settings that no option undoes: a folder, a file, two devices.
const ADDING_PODMAN: &str = r#"[containers]
volumes = ["/tmp:/leak folder:ro", "/etc/hostname:/etc/leak"]
mounts = ["type=bind,source=/etc/os-release,destination=/run/leak"]
devices = ["/dev/zero:/dev/leak:r"]
"#;

#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_missing_image_is_told_as_such() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let started = engine.start("localhost/apvm-build:none", Limits::of(None));
    let error = started.await.expect_err("no image");
    println!("{error}");
    assert!(error.is_missing_image(), "{error}");
    nothing_is_left(&engine, "no image").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn what_podmans_settings_add_is_told() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let container = start(&engine).await;
    if std::env::var_os(CHILD).is_some() {
        println!("added: {:?}", container.added_mounts());
        let added = container.added_mounts().iter();
        let mut added: Vec<&str> = added.map(apvm_container::shown::Shown::as_str).collect();
        added.sort_unstable();
        let wanted = ["/dev/leak", "/etc/leak", "/leak\\040folder", "/run/leak"];
        // A remote Podman takes only `mounts` from the settings on this side
        let which = ["version", "--format", "{{if .Server}}remote{{end}}"];
        let is_remote = ask(&engine, &which).await.as_deref() == Ok("remote");
        let wanted = &wanted[if is_remote { 3 } else { 0 }..];
        // One that Podman refuses would end the test before this
        assert_eq!(added, wanted);
        return container.finish().await;
    }
    assert_eq!(container.added_mounts(), []);
    container.finish().await;
    if engine.kind() == Kind::Podman {
        let name = "what_podmans_settings_add_is_told";
        passes_with(&engine, name, ADDING_PODMAN).await;
    }
    nothing_is_left(&engine, "added").await;
}

/// Places that every container has, with something of this machine: one that
/// looks alike must not count as the container's own.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn what_podmans_settings_put_over_its_own_places_is_told() {
    const NAME: &str = "what_podmans_settings_put_over_its_own_places_is_told";
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    // A remote Podman does not take `volumes` from the settings on this side
    let which = ["version", "--format", "{{if .Server}}remote{{end}}"];
    if engine.kind() != Kind::Podman
        || !Path::new("/dev/shm").is_dir()
        || ask(&engine, &which).await.as_deref() == Ok("remote")
    {
        return;
    }
    if let Some(place) = std::env::var_os(CHILD) {
        // Or the runtime itself refuses it, as runc does below /proc
        match engine.start(&image(&engine).await, Limits::of(None)).await {
            Ok(container) => {
                let added = container.added_mounts().iter();
                let added: Vec<_> = added.map(|it| it.as_str().to_string()).collect();
                println!("added: {added:?}");
                assert!(added.iter().any(|it| **it == *place), "{added:?}");
                container.finish().await;
            }
            Err(error) => println!("refused: {error}"),
        }
        return;
    }
    let folder = tempfile::tempdir().expect("a folder");
    let settings = folder.path().join("containers.conf");
    for (from, place) in [
        ("/proc", "/proc"),
        ("/proc/fs", "/proc/fs"),
        ("/dev/shm", "/proc/fs"),
        ("/dev/shm", "/sys/block"),
        ("/etc/hostname", "/dev/console"),
        ("/sys/fs/cgroup", "/sys/fs/cgroup"),
        ("/dev/shm", "/sys/fs/cgroup"),
    ] {
        let setting = format!("[containers]\nvolumes = [\"{from}:{place}\"]\n");
        std::fs::write(&settings, setting).expect("the settings");
        let mut copy = this_test(NAME);
        copy.env(CHILD, place).env("CONTAINERS_CONF", &settings);
        let done = copy.output().expect("a copy of this test");
        let said = [done.stdout, done.stderr].concat();
        let said = String::from_utf8_lossy(&said);
        assert!(done.status.success(), "{from} at {place}: {said}");
        assert!(said.contains("1 passed"), "{said}");
    }
    nothing_is_left(&engine, "over its own places").await;
}

/// The places of Podman's own empty mounts, where a folder of this machine that
/// is in memory too could not be told from them.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn nothing_gets_in_unseen_where_podman_has_mounts_of_its_own() {
    const NAME: &str = "nothing_gets_in_unseen_where_podman_has_mounts_of_its_own";
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let shared = Path::new("/dev/shm");
    if engine.kind() != Kind::Podman || !shared.is_dir() {
        return;
    }
    if let Some(wanted) = std::env::var_os(CHILD) {
        let started = engine.start(&image(&engine).await, Limits::of(None)).await;
        if wanted == "refused" {
            let error = started.expect_err("two mounts at one place").to_string();
            assert!(error.contains("duplicate mount destination"), "{error}");
            return;
        }
        let container = started.expect("a container");
        assert_eq!(container.added_mounts(), []);
        let all = "ls -A /dev/shm /dev/mqueue /run /var/tmp | grep apvm-e2e || echo none";
        assert_eq!(does(&container, all).await, "none");
        does(&container, "touch /dev/shm/a /var/tmp/a").await;
        return container.finish().await;
    }
    let mut secret = tempfile::Builder::new();
    let secret = secret.prefix("apvm-e2e-").tempfile_in(shared);
    let _secret = secret.expect("a file in memory");
    let folder = tempfile::tempdir().expect("a folder");
    let settings = folder.path().join("containers.conf");
    for place in ["/dev/shm", "/dev/mqueue", "/run", "/var/tmp"] {
        let volume = format!("volumes = [\"/dev/shm:{place}\"]");
        let mount = format!("mounts = [\"type=bind,source=/dev/shm,destination={place}\"]");
        for (setting, wanted) in [(volume, "started"), (mount, "refused")] {
            std::fs::write(&settings, format!("[containers]\n{setting}\n")).expect("it");
            let mut copy = this_test(NAME);
            copy.env(CHILD, wanted).env("CONTAINERS_CONF", &settings);
            let done = copy.output().expect("a copy of this test");
            let said = [done.stdout, done.stderr].concat();
            let said = String::from_utf8_lossy(&said);
            assert!(done.status.success(), "{setting}: {said}");
            assert!(said.contains("1 passed"), "{said}");
        }
    }
    nothing_is_left(&engine, "places of Podman's own").await;
}

/// Podman's settings on this side, each against one of the options.
const LAX_PODMAN: &str = r#"[containers]
privileged = true
default_capabilities = ["CAP_SYS_ADMIN", "CAP_KILL", "CAP_SYS_PTRACE"]
env_host = true
env = ["TOKEN=leak"]
netns = "host"
pidns = "host"
ipcns = "host"
utsns = "host"
cgroupns = "host"
cgroups = "CGROUPS"
pids_limit = 0
read_only = false
umask = "0000"
init = true
"#;

#[tokio::test]
#[ignore = "needs a real engine"]
async fn podmans_own_settings_weaken_nothing() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    if engine.kind() != Kind::Podman {
        return;
    }
    if std::env::var_os(CHILD).is_some() {
        return has_no_rights(&engine).await;
    }
    for cgroups in ["enabled", "disabled"] {
        let settings = LAX_PODMAN.replace("CGROUPS", cgroups);
        passes_with(&engine, "podmans_own_settings_weaken_nothing", &settings).await;
    }
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn what_a_hostile_step_leaves_behind_does_no_harm() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let mut container = start(&engine).await;

    // Names that lie, and too many of them
    does(&container, "touch \"$(printf 'a\\nb.zip')\"").await;
    let error = container.find("/work", "*.zip").await.expect_err("odd");
    assert!(error.to_string().contains("a\\u{a}b.zip"), "{error}");
    does(
        &container,
        "rm a*; for i in $(seq 5000); do : >c$i.zip; done",
    )
    .await;
    let error = container.find("/work", "*.zip").await.expect_err("many");
    assert!(error.to_string().contains("more than one file"), "{error}");
    does(&container, "rm *.zip").await;
    let error = container.find("/work", "*.zip").await.expect_err("none");
    assert!(error.to_string().contains("there is no file"), "{error}");
    let error = container.find("/work/no", "*.zip").await.expect_err("none");
    assert_eq!(error.reason(), "badResult");

    // A zip that grows while it is read, and one that becomes something else
    does(&container, "yes >grows.zip 2>/dev/null & sleep 0.2").await;
    let error = copy(&mut container, "/work/grows.zip").await;
    let error = error.expect_err("it has no end").to_string();
    assert!(error.ends_with("is larger than 5 MiB"), "{error}");
    does(&container, "pkill yes; ln -s /dev/zero zero.zip").await;
    let error = copy(&mut container, "/work/zero.zip").await;
    let error = error.expect_err("it has no end").to_string();
    assert!(error.ends_with("is larger than 5 MiB"), "{error}");
    does(&container, "ln -s /etc/shadow no.zip; mkfifo pipe.zip").await;
    let error = copy(&mut container, "/work/no.zip").await;
    let error = error.expect_err("it is root's").to_string();
    assert!(error.contains("Permission denied"), "{error}");
    let copied = copy(&mut container, "/work/pipe.zip");
    let copied = tokio::time::timeout(Duration::from_secs(1), copied).await;
    assert!(copied.is_err(), "the pipe has no writer");

    // The next step's folder leads elsewhere: that is still in the container
    does(&container, "ln -s / r").await;
    let (_, out, _) = step(&container, "/work/r", "pwd -P; ls -d /work/r.zip /home/*").await;
    assert_eq!(out, "/");

    // More output than memory should hold, by a step that ends well
    let started = Instant::now();
    let (ended, out, _) = step(&container, "/work", "yes | head -c 300000000; echo end").await;
    assert!(ended == Ended::Done && out.ends_with("end") && out.len() <= 1 << 20);
    println!("300 MB of output: {:?}", started.elapsed());

    // Everything it may signal: itself
    let _ = step(&container, "/work", "kill -9 -1").await;
    does(&container, "true").await;

    // A process that does not want to go
    does(&container, &format!("({STAY}) >/dev/null 2>&1 &")).await;
    let started = Instant::now();
    container.finish().await;
    println!("a process that stays: ended after {:?}", started.elapsed());
    nothing_is_left(&engine, "hostile steps").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_step_that_uses_up_all_processes_ends_with_the_container() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let mut container = start(&engine).await;
    // A shell that cannot fork ends; `exec` keeps its place, so that process 1
    // finds none free
    let bomb = "echo 'trap \"exec sh /work/bomb\" EXIT; while :; do sleep 300 & done' >bomb; \
                sh bomb >/dev/null 2>&1 &";
    does(&container, bomb).await;
    let started = Instant::now();
    let end = loop {
        if let Some(end) = container.ended().await {
            break end;
        }
        assert!(started.elapsed() < Duration::from_secs(45), "it lives on");
    };
    println!("the container ended after {:?}", started.elapsed());
    // bash gives up after 15 s and ends
    assert!(matches!(end, End::Other(_)), "{end:?}");
    container.finish().await;
    nothing_is_left(&engine, "all processes used up").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn it_ends_by_itself_at_its_limits() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };

    // More than a slow machine needs until `start` has looked around in there
    let limits = Limits {
        time: Duration::from_secs(10),
        ..Limits::of(None)
    };
    let mut container = start_within(&engine, limits).await;
    let (ended, ..) = step(&container, "/work", STAY).await;
    assert_eq!(container.ended().await, Some(End::Deadline));
    let error = container.failure("npm ci", ended).await.expect("a reason");
    assert_eq!(error.to_string(), "the container ended during 'npm ci'");
    nothing_is_left(&engine, "deadline").await;

    // Nobody brings the sources; with them it lives on. The one that gets them
    // is the older one, so it is past the same limit when the other one ends.
    // They must be in before that: 3 s were too few for GitHub's Intel Mac
    let limits = Limits {
        idle: Duration::from_secs(20),
        ..Limits::of(None)
    };
    let folder = tempfile::tempdir().expect("a folder");
    let tar = tar_of(folder.path());
    let started = Instant::now();
    let mut used = start_within(&engine, limits).await;
    used.put(tar).await.expect("the sources go in");
    println!("started and filled after {:?}", started.elapsed());
    let mut unused = start_within(&engine, limits).await;
    let (ended, ..) = step(&unused, "/work", STAY).await;
    let end = unused.ended().await;
    assert!(matches!(end, Some(End::Other(_))), "{ended:?} {end:?}");
    does(&used, "sleep 2").await;
    assert_eq!(used.ended().await, None);
    used.finish().await;
    nothing_is_left(&engine, "unused").await;

    let mut container = start(&engine).await;
    let eat = "awk 'BEGIN { while (1) a[i++] = sprintf(\"%1000000s\", \"\") }'";
    let (ended, ..) = step(&container, "/work", eat).await;
    let error = container.failure("npm ci", ended).await.expect("a reason");
    let text = "'npm ci' was killed, most likely for memory";
    assert!(error.to_string().starts_with(text), "{ended:?} {error}");
    does(&container, "true").await;

    let free = does(&container, "echo $(($(stat -f -c '%a * %S' /work)))").await;
    container.finish().await;
    let free: u64 = free.parse().expect("the free bytes");
    let limits = Limits {
        free: free - (64 << 20),
        ..Limits::of(None)
    };
    let mut container = start_within(&engine, limits).await;
    let fill = "dd if=/dev/zero of=/work/big bs=1M count=400; sync; sleep 60";
    let started = Instant::now();
    let (ended, ..) = step(&container, "/work", fill).await;
    println!("the full disk was seen after {:?}", started.elapsed());
    let error = container.failure("npm ci", ended).await.expect("a reason");
    assert_eq!(error.reason(), "diskFull", "{error}");
    nothing_is_left(&engine, "disk").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn why_it_ended_is_known_before_its_many_files_are_removed() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    // It must end after all files are there. A slow machine needs more than
    // 30 s for them, and gets a second try with more time. A container that
    // ended before its time gets none: that is a fault
    let run = async |time: Duration| {
        let limits = Limits {
            time,
            ..Limits::of(None)
        };
        let started = Instant::now();
        let container = start_within(&engine, limits).await;
        let many = "began=$(date +%s); seq 200000 | xargs touch; echo made; \
                    echo \"files made in $(($(date +%s) - began)) s\" >&2; sleep 600";
        let (ended, out, err) = step(&container, "/work", many).await;
        let took = started.elapsed();
        println!("{ended:?} after {took:?} of {time:?}, said {out:?} {err:?}");
        assert!(took >= time, "it ended before its time");
        (container, ended, out)
    };
    let (mut container, mut ended, mut out) = run(Duration::from_secs(30)).await;
    if out != "made" {
        println!("not all files within 30 s: once more");
        container.finish().await;
        (container, ended, out) = run(Duration::from_secs(180)).await;
    }
    assert_eq!(out, "made", "too slow for this test");
    let error = container.failure("npm ci", ended).await.expect("a reason");
    assert_eq!(error.to_string(), "the container ended during 'npm ci'");
    let started = Instant::now();
    container.finish().await;
    println!("many files: finished after {:?}", started.elapsed());
    nothing_is_left(&engine, "many files").await;
}

/// Changes nothing but the engine, so it needs a command for that.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_docker_that_is_started_anew_leaves_nothing_for_good() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let Ok(restart) = std::env::var("APVM_E2E_RESTART") else {
        println!("not tested: no APVM_E2E_RESTART");
        return;
    };
    let mut container = start(&engine).await;
    does(&container, "true").await;
    let mut anew = apvm_process::command("sh");
    let anew = apvm_process::output(anew.args(["-c", &restart])).await;
    assert!(anew.expect("a shell").status.success());
    let end = container.ended().await;
    assert!(matches!(end, Some(End::Other(_))), "{end:?}");
    container.finish().await;
    let format = "{{.Name}} {{.Label \"dev.apvm.volume\"}}";
    let volumes = ask(&engine, &["volume", "ls", "--format", format]).await;
    let volumes = volumes.expect("the volumes");
    println!("left by Docker: '{volumes}'");
    // Told to be apvm's, so a build in an hour removes it
    for volume in volumes.lines() {
        let (name, made) = volume.split_once(' ').expect("a label");
        assert!(made.parse::<u64>().is_ok(), "{volume}");
        ask(&engine, &["volume", "rm", name])
            .await
            .expect("removed");
    }
    nothing_is_left(&engine, "started anew").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn it_ends_with_apvm() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let container = start(&engine).await;
    if std::env::var_os(CHILD).is_some() {
        let stays = format!("touch in; {STAY}");
        let is_in = async {
            does(&container, "until [ -e in ]; do sleep 0.1; done").await;
            println!("in");
            std::future::pending::<()>().await;
        };
        let _ = tokio::join!(container.exec("/work", &stays, 99), is_in);
        return;
    }
    let step = container.exec("/work", STAY, 99);
    let step = tokio::time::timeout(Duration::from_secs(1), step).await;
    assert!(step.is_err(), "the step stays");
    drop(container);
    nothing_is_left(&engine, "dropped").await;

    // Killed: nothing of apvm can act any more
    let mut apvm = this_test("it_ends_with_apvm");
    let mut apvm = apvm
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .expect("a copy");
    let mut said = Vec::new();
    let mut out = apvm.stdout.take().expect("its stdout");
    while !String::from_utf8_lossy(&said).contains("in\n") {
        let mut piece = [0; 256];
        let read = out.read(&mut piece).expect("its output");
        assert!(read > 0, "{}", String::from_utf8_lossy(&said));
        said.extend(&piece[..read]);
    }
    assert_ne!(left(&engine).await.0, "");
    apvm.kill().expect("SIGKILL");
    apvm.wait().expect("its end");
    nothing_is_left(&engine, "killed").await;
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn only_apvms_ended_containers_are_removed_at_the_next_build() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let image = image(&engine).await;
    let ours = ["--label", "dev.apvm.container=1", "-v", "/work"];
    let [ended, runs, young] = [1, 2, 3].map(|n| format!("apvm-build-1-0000000{n}"));
    // As Docker names them
    let [old_volume, young_volume] = ["0a1b", "0c1d"].map(|digits| digits.repeat(16));
    let now = std::time::UNIX_EPOCH.elapsed().expect("the time").as_secs();
    if engine.kind() == Kind::Docker {
        for (name, made) in [(&old_volume, 5), (&young_volume, now)] {
            let label = format!("dev.apvm.volume={made}");
            let create = ["volume", "create", "--label", &label, name];
            ask(&engine, &create).await.expect("a volume");
        }
    }
    for (name, options, command) in [
        (ended.as_str(), &ours[..], "true"),
        (&runs, &ours[..], "sleep 300"),
        ("apvm-e2e-other", &[][..], "true"),
        // Of an image that somebody made of a container of apvm's
        ("users-copy", &ours[..], "true"),
    ] {
        let head = ["run", "-d", "--name", name];
        let run = [&head, options, &[&image, "sh", "-c", command]].concat();
        ask(&engine, &run).await.expect("a container");
    }
    // As one that another apvm is about to start
    let create = ["create", "--name", &young];
    let create = [&create, &ours[..], &[&image, "true"]].concat();
    ask(&engine, &create).await.expect("a container");
    let wait = ["wait", &ended, "apvm-e2e-other", "users-copy"];
    ask(&engine, &wait).await.expect("their end");
    start(&engine).await.finish().await;
    let (containers, volumes) = left(&engine).await;
    let rest = [&runs, "apvm-e2e-other", &young, "users-copy"];
    let removed = ask(&engine, &[&["rm", "-f", "-v"], &rest[..]].concat()).await;
    removed.expect("the rest");
    assert!(!containers.contains(&ended), "{containers}");
    for name in rest {
        assert!(containers.contains(name), "{name}: {containers}");
    }
    if engine.kind() == Kind::Docker {
        assert!(!volumes.contains(&old_volume), "{volumes}");
        let removed = ask(&engine, &["volume", "rm", &young_volume]).await;
        removed.expect("one that is young stays");
    } else {
        assert_eq!(volumes.lines().count(), 3, "{volumes}");
    }
    nothing_is_left(&engine, "leftovers").await;
}

/// Starts a relay to a socket of this machine, as socat is one: when one side
/// ends its half of a connection it passes that on, and some time later ends
/// both. Lives as long as this program.
///
/// # Arguments
///
/// * `socket` - The path of the socket
/// * `linger` - That time
///
/// # Returns
///
/// Its port at 127.0.0.1.
fn relay(socket: &str, linger: Duration) -> u16 {
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::os::unix::net::UnixStream;

    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("its address").port();
    let socket = socket.to_string();
    // A side that is gone already is no matter
    let serve = move |client: TcpStream| {
        let engine = UnixStream::connect(&socket).expect("the engine");
        let (mut from, mut to) = (
            client.try_clone().expect("it"),
            engine.try_clone().expect("it"),
        );
        let mut answers = (
            engine.try_clone().expect("it"),
            client.try_clone().expect("it"),
        );
        let close = move || {
            std::thread::sleep(linger);
            let _ = (
                client.shutdown(Shutdown::Both),
                engine.shutdown(Shutdown::Both),
            );
        };
        let close = std::sync::Arc::new(close);
        let close_too = close.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Write);
            close();
        });
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut answers.0, &mut answers.1);
            let _ = answers.1.shutdown(Shutdown::Write);
            close_too();
        });
    };
    std::thread::spawn(move || {
        for client in listener.incoming() {
            serve(client.expect("a connection"));
        }
    });
    port
}

/// Docker's program ends with 0 when a relay closes the connection while the
/// command still runs. The sources are in by then, unlike with a relay that
/// closes at once (`tests/e2e/container/builds.sh relayed`).
#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_step_that_a_relay_cuts_off_does_not_count_as_done() {
    const NAME: &str = "a_step_that_a_relay_cuts_off_does_not_count_as_done";
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    if engine.kind() != Kind::Docker {
        return;
    }
    if std::env::var_os(CHILD).is_some() {
        let mut container = start(&engine).await;
        let folder = tempfile::tempdir().expect("a folder");
        std::fs::write(folder.path().join("file"), "here").expect("a file");
        let sources = container.put(tar_of(folder.path())).await;
        sources.expect("the sources go in before the relay closes");
        let (ended, said, _) = step(&container, "/work", "echo quick").await;
        assert_eq!((ended, said.as_str()), (Ended::Done, "quick"));
        let (ended, said, _) = step(&container, "/work", "echo began; sleep 120; exit 7").await;
        assert_eq!((ended, said.as_str()), (Ended::CutOff, "began"));
        let error = container.failure("npm ci", ended).await.expect("a reason");
        println!("{error}");
        assert!(error.to_string().starts_with("'npm ci' was cut off: "));
        return container.finish().await;
    }
    // The program's own address: that of its context, if no variable names one
    let context = [
        "context",
        "inspect",
        "--format",
        "{{.Endpoints.docker.Host}}",
    ];
    let address = match std::env::var("DOCKER_HOST") {
        Ok(address) => address,
        Err(_) => ask(&engine, &context).await.expect("its address"),
    };
    let socket = address.trim().strip_prefix("unix://").expect("a socket");
    image(&engine).await;
    // Copying the sources in and a quick step each have this long, on a slow
    // machine too; the long step takes much longer
    let port = relay(socket, Duration::from_secs(15));
    let mut copy = this_test(NAME);
    copy.env(CHILD, "1");
    copy.env("DOCKER_HOST", format!("tcp://127.0.0.1:{port}"));
    let done = copy.output().expect("a copy of this test");
    let said = [done.stdout, done.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    println!("{said}");
    assert!(done.status.success() && said.contains("1 passed"));
    nothing_is_left(&engine, "cut off").await;
}

/// Not `tokio::test`: it ends the runtime itself, as the CLI does.
#[test]
#[ignore = "needs a real engine"]
fn a_start_given_up_at_any_moment_leaves_nothing_and_delays_no_exit() {
    let new = || {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        runtime.enable_all().build().expect("a runtime")
    };
    let runtime = new();
    let _turn = runtime.block_on(TURN.lock());
    let Some(engine) = runtime.block_on(engine()) else {
        return;
    };
    let image = runtime.block_on(image(&engine));
    let mut longest = Duration::ZERO;
    for delay in (0..600).step_by(25) {
        let runtime = new();
        let limit = Duration::from_millis(delay);
        runtime.block_on(async {
            let start = engine.start(&image, Limits::of(None));
            let _ = tokio::time::timeout(limit, start).await;
        });
        let ending = Instant::now();
        runtime.shutdown_timeout(Duration::from_secs(2));
        longest = longest.max(ending.elapsed());
    }
    println!("apvm's end was delayed by at most {longest:?}");
    // The runtime's 2 s, and what a busy machine takes to go on after them:
    // GitHub's Intel Mac was at 2.09 s
    assert!(longest < Duration::from_secs(4));
    runtime.block_on(nothing_is_left(&engine, "given up"));
}

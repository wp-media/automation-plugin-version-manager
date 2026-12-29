//! The container of a build, with a fake engine.

use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use apvm_process::test_support::{
    assert_all_gone, during, jump, lines_written, must_end, recorded_pids, runtime,
};
use tempfile::TempDir;

use super::*;
use crate::test_support::FakeEngine;

/// A fake engine in a folder of its own.
struct Setup {
    /// The folder; removed at the end.
    folder: TempDir,
    /// The fake.
    fake: FakeEngine,
    /// The engine.
    engine: Engine,
}

impl Setup {
    /// An engine whose containers hold, and whose `exec` does what `script`
    /// says: all of it, with the exit status and the last word that this then
    /// has ([`ran`]).
    fn new(kind: Kind, script: &str) -> Self {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let fake = FakeEngine::install(folder.path(), kind.name());
        let (mounts, script) = (report(""), ran(script));
        let script = format!("case $* in *mountinfo*)\n{mounts}\n;; *) {script}\n;; esac");
        fake.answer("exec", &script);
        let program = folder.path().join(kind.name());
        Self {
            engine: Engine::new(program, kind, Vec::new()),
            folder,
            fake,
        }
    }

    /// A Docker, as [`Self::new`].
    fn docker(script: &str) -> Self {
        Self::new(Kind::Docker, script)
    }

    /// Makes `run` start the real process 1 with this machine's bash, for a
    /// disk about which `stat` says `disk`.
    fn keep_for_real(&self, disk: &str) {
        keeper_tests::install_stat(self.folder.path(), disk);
        let folder = self.folder.path().display();
        let bash = "until [ \"$1\" = bash ]; do shift; done";
        let run = format!("{bash}; PATH=\"{folder}:$PATH\" exec \"$@\"");
        self.fake.answer("run", &run);
    }

    /// A path in the folder.
    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// The container of a build without a time limit.
    async fn container(&self) -> Container {
        self.within(Limits::of(None)).await
    }

    /// The container of a build.
    async fn within(&self, limits: Limits) -> Container {
        self.engine.start("img", limits).await.expect("a container")
    }

    /// The last call's arguments, without the container's name.
    fn last_call(&self) -> Vec<String> {
        let mut call = self.fake.calls().pop().expect("a call");
        call.retain(|arg| !arg.starts_with("apvm-build-"));
        call
    }
}

/// An `exec` that answers as a Podman without settings when it is asked for a
/// container's mounts.
///
/// # Arguments
///
/// * `more` - More lines of the answer
fn report(more: &str) -> String {
    let plain = include_str!("fixtures/podman-5.4-rootless.txt");
    ran(&format!("cat <<'E'\n{plain}{more}\nE"))
}

/// An `exec` whose command runs to its end: with what the shell around it adds
/// (`run/ended.rs`) after an exit status 0.
///
/// # Arguments
///
/// * `script` - What the command does
fn ran(script: &str) -> String {
    format!(
        "code=0\n(\n:\n{script}\n) || code=$?\n[ $code = 0 ] || exit $code\n\
         case $* in *'apvm: done'*) printf 'apvm: done' ;; esac\nexit 113"
    )
}

/// The start of every `exec`'s command, with what its shell does after a
/// command that ended well.
fn shell(then: &str) -> String {
    let end = "\nstatus=$?\ncase $status in\n0) exit 113 ;;\n\
               113) echo 'apvm: its own exit status is 113' >&2; exit 114 ;;\nesac\nexit $status";
    format!("\"$@\"{then}{end}")
}

/// The same after an answer.
fn answering() -> String {
    shell(" && printf 'apvm: done'")
}

/// Runs a test that must not hang.
fn test<F: Future<Output = ()>>(run: impl FnOnce() -> F + Send + 'static) {
    must_end(|| runtime().block_on(run()));
}

/// A file without a name that holds `content`, at its start.
fn file(content: &[u8]) -> File {
    let mut file = tempfile::tempfile().expect("a file");
    file.write_all(content).expect("its content");
    file.rewind().expect("its start");
    file
}

/// The text of the error for a result that cannot be used.
fn bad(why: &str) -> String {
    format!("the build did not deliver a usable zip: {why}")
}

#[test]
fn the_time_is_the_builds_and_a_minute_else_a_day() {
    for (build, seconds) in [
        (None, "86400"),
        (Some(Duration::from_secs(90)), "150"),
        (Some(Duration::from_millis(1)), "60"),
        (Some(Duration::MAX), "4294967295"),
    ] {
        let kib = "1048576";
        let arguments = [seconds, kib, "600"];
        assert_eq!(Limits::of(build).arguments(), arguments, "{build:?}");
    }
}

/// The arguments of `run`.
#[test]
fn a_container_starts_with_exactly_these_options() {
    let docker = "--network bridge --ipc private --cgroupns=private";
    let podman = "--network private --ipc private --pid private --uts private \
                  --cgroupns=private --cgroups enabled --env-host=false --unsetenv-all \
                  -e PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
                  --no-hosts --tmpfs /run/secrets:ro,size=4k \
                  --tmpfs /dev/shm:noexec,size=64m,mode=1777 --tmpfs /dev/mqueue:ro,size=4k \
                  --tmpfs /run:mode=755 --tmpfs /var/tmp:mode=1777";
    for (kind, own, call) in [(Kind::Docker, docker, 2), (Kind::Podman, podman, 1)] {
        test(move || async move {
            let setup = Setup::new(kind, "");
            let before = volumes::now();
            let limits = Limits::of(Some(Duration::from_secs(60)));
            let container = setup.within(limits).await;
            let run = format!(
                "run -i --rm --pull=never --privileged=false --name {} \
                 --label dev.apvm.container=1 {own} --user 0:0 --cap-drop ALL \
                 --security-opt no-new-privileges --read-only \
                 --tmpfs /tmp:size=64m,mode=1777 \
                 --pids-limit 2048 --memory 4g --memory-swap 4g VOLUME img bash -c",
                container.held.name()
            );
            let mut calls = setup.fake.calls();
            let run_call = calls.swap_remove(call);
            // The time in the volume's label is now
            let label = "type=volume,dst=/work,volume-label=dev.apvm.volume=";
            let made = run_call.iter().find_map(|arg| arg.strip_prefix(label));
            if let Some(made) = made {
                let made: u64 = made.parse().expect("a time");
                assert!((before..=volumes::now()).contains(&made));
            }
            let volume = match kind {
                Kind::Docker => format!("--mount {label}{}", made.expect("a label")),
                Kind::Podman => "-v /work".to_string(),
            };
            let run = run.replace("VOLUME", &volume);
            let mut wanted: Vec<&str> = run.split(' ').filter(|word| !word.is_empty()).collect();
            wanted.extend([KEEPER, "keeper", "120", "1048576", "600", "/work"]);
            assert_eq!(run_call, wanted);
            assert!(container.held.name().starts_with("apvm-build-"));
            let other = setup.container().await;
            assert_ne!(container.held.name(), other.held.name());
        });
    }
}

/// The fake one refuses what a real one does not know.
#[test]
fn a_remote_podman_gets_all_options_but_the_one_it_does_not_know() {
    test(|| async {
        let mut setup = Setup::new(Kind::Podman, "");
        let options = |setup: &Setup| {
            let mut calls = setup.fake.calls().into_iter().rev();
            let run = calls.find(|call| call.contains(&"run".into()));
            let mut run = run.expect("a run");
            run.retain(|arg| !arg.starts_with("apvm-build-"));
            run
        };
        setup.container().await.finish().await;
        let mut local = options(&setup);
        setup.fake.work_remotely();
        assert!(setup.engine.start("img", Limits::of(None)).await.is_err());

        setup.engine = setup.engine.into_remote();
        setup.container().await.finish().await;
        let at = local.iter().position(|arg| arg == "--env-host=false");
        local.remove(at.expect("the option"));
        local.insert(0, "--remote".into());
        assert_eq!(options(&setup), local);

        // It became a local one: nothing starts without the option
        std::fs::remove_file(setup.path("podman.d/remote")).expect("the mark");
        let error = setup.engine.start("img", Limits::of(None)).await;
        let error = error.expect_err("a local one").to_string();
        assert!(error.contains("Cannot connect to Podman"), "{error}");
    });
}

#[test]
fn what_is_left_over_is_removed_first() {
    test(|| async {
        let setup = Setup::docker("");
        let ps = "cat <<'E'\nEmulating Docker\n\
                  0a1b2c3d4e5f apvm-build-1-01234567 exited 2 minutes ago\n\n\
                  aaaaaaaaaaaa apvm-build-2-01234567 running 2 days ago\n\
                  bbbbbbbbbbbb my-debugging exited 2 days ago\n\
                  ff00ff00ff00 apvm-image-3-01234567 created 3 hours ago\nE";
        setup.fake.answer("ps", ps);
        // That it fails is no matter
        setup.fake.answer("rm", "exit 1");
        let _container = setup.container().await;
        let calls: Vec<String> = setup.fake.calls().iter().map(|c| c.join(" ")).collect();
        let ps = "ps -a --filter label=dev.apvm.container=1 \
                  --format {{.ID}} {{.Names}} {{.State}} {{.RunningFor}}";
        assert_eq!(calls[0], ps);
        assert_eq!(calls[1], "rm -f -v 0a1b2c3d4e5f ff00ff00ff00");
        assert!(calls[2].starts_with("volume "), "{calls:?}");
        assert!(calls[3].starts_with("run "), "{calls:?}");
    });
}

#[test]
fn volumes_that_lost_their_container_are_removed_first() {
    test(|| async {
        let setup = Setup::docker("");
        let [old, new, older] = ["0a1b", "ff00", "cc33"].map(|digits| digits.repeat(16));
        let now = volumes::now();
        let volumes = format!("echo {old} 77; echo {new} {now}; echo {older} 5; echo mine 5");
        setup.fake.answer("volume.1", &volumes);
        let _container = setup.container().await;
        let calls: Vec<String> = setup.fake.calls().iter().map(|c| c.join(" ")).collect();
        let ls = "volume ls --filter dangling=true --filter label=dev.apvm.volume \
                  --format {{.Name}} {{.Label \"dev.apvm.volume\"}}";
        assert_eq!(calls[1], ls);
        assert_eq!(calls[2], format!("volume rm {old} {older}"));
        assert!(calls[3].starts_with("run "), "{calls:?}");
    });
    test(|| async {
        let setup = Setup::docker("");
        setup.fake.answer("volume", "printf '%064d 5\n' 1; exit 1");
        let _container = setup.container().await;
        assert_eq!(setup.fake.calls().len(), 4, "ps, volume ls, run, info");
    });
}

#[test]
fn an_engine_too_old_for_groups_of_its_own_still_builds() {
    test(|| async {
        let setup = Setup::docker("");
        // Docker's words
        let refusal = "echo '\"--cgroupns\" requires API version 1.41, but the Docker daemon \
                       API version is 1.40' >&2; exit 1";
        setup.fake.answer("run.1", refusal);
        let _container = setup.container().await;
        let calls = setup.fake.calls();
        let has = |call: &Vec<String>| call.iter().any(|arg| arg == CGROUPNS);
        assert!(has(&calls[2]) && !has(&calls[3]), "{calls:?}");
        assert_eq!(calls[2].len(), calls[3].len() + 1);
    });
    test(|| async {
        // Any other refusal is final
        let setup = Setup::docker("");
        setup
            .fake
            .answer("run", "echo 'no: --cgroupns' >&2; exit 1");
        let refused = setup.engine.start("img", Limits::of(None)).await;
        assert!(refused.is_err());
        assert_eq!(setup.fake.calls().len(), 3);
    });
}

#[test]
fn what_podmans_settings_added_is_known_from_the_start() {
    test(|| async {
        let setup = Setup::new(Kind::Podman, "");
        let more = "9 8 0:1 /home /leak rw - ext4 /dev/sda1 rw\n/dev/fuse";
        setup.fake.answer("exec.1", &report(more));
        let container = setup.container().await;
        let added: Vec<&str> = container.added_mounts().iter().map(Shown::as_str).collect();
        assert_eq!(added, ["/leak", "/dev/fuse"]);
        let exec = "exec --privileged=false --user 1000:1000 setpriv --seccomp-filter \
                    /usr/local/lib/apvm/no-userns.bpf sh -c";
        let mut call = setup.last_call();
        call.pop();
        assert_eq!(call.join(" "), format!("{exec} {} sh sh -c", answering()));
    });
    for kind in Kind::ALL {
        test(move || async move {
            let setup = Setup::new(kind, "");
            assert_eq!(setup.container().await.added_mounts(), []);
            let execs = setup.fake.calls().iter().filter(|c| c[0] == "exec").count();
            assert_eq!(execs, usize::from(kind == Kind::Podman));
        });
    }
}

#[test]
fn a_podman_is_asked_for_all_that_its_settings_can_add() {
    test(|| async {
        let setup = Setup::new(Kind::Podman, "");
        let asked = report("other /dev/zero\n");
        setup.fake.answer("exec.1", &asked);
        let container = setup.container().await;
        assert_eq!(container.added_mounts(), [Shown::line("/dev/zero")]);
        let script = setup.last_call().pop().expect("the script");
        for part in [mounts::REPORT, mounts::OTHERS] {
            assert!(script.contains(part), "{script}");
        }
    });
}

/// A mount of the settings may be in the part that apvm did not keep.
#[test]
fn a_podman_that_tells_more_than_is_read_starts_no_build() {
    test(|| async {
        let setup = Setup::new(Kind::Podman, "");
        let whole = report("");
        let long = "head -c 1100000 /dev/zero | tr '\\000' x; echo";
        let exec = whole.replacen("\n:\n", &format!("\n{long}\n"), 1);
        assert_ne!(exec, whole);
        setup.fake.answer("exec.1", &exec);
        let error = setup.engine.start("img", Limits::of(None)).await;
        assert_eq!(error.expect_err("not known").reason(), "start");
    });
}

#[test]
fn a_podman_that_does_not_tell_its_mounts_starts_no_build() {
    let whole = report("");
    for (exec, said) in [
        (
            "echo 'no such container' >&2; exit 125",
            "no such container",
        ),
        (&ran("echo 9 8"), "9 8"),
        (&format!("({whole}) || :\necho half >&2; exit 1"), "half"),
        // The end of it is missing, and with it maybe a device
        (&whole.replace("printf 'apvm: done'", ":"), CUT_OFF),
        (&whole.replace("exit 113", "exit 0"), CUT_OFF),
    ] {
        let exec = exec.to_string();
        test(move || async move {
            let setup = Setup::new(Kind::Podman, "");
            setup.fake.answer("exec.1", &exec);
            let error = setup.engine.start("img", Limits::of(None)).await;
            let error = error.expect_err("not known").to_string();
            let start = "the container could not be started: its mounts are not known: ";
            assert_eq!(error, format!("{start}{said}"));
        });
    }
}

#[test]
fn left_over_is_what_ended_or_never_started_for_an_hour() {
    use State::{LeftOver, Running, Starting};
    let name = "apvm-build-7-0a1b2c3d";
    for (told, state) in [
        ("exited Less than a second ago", LeftOver),
        ("dead 3 seconds ago", LeftOver),
        ("stopped 3 seconds ago", LeftOver),
        ("created About a minute ago", Starting),
        ("created 59 minutes ago", Starting),
        ("created About an hour ago", LeftOver),
        ("initialized 2 days ago", LeftOver),
        ("created 5 weeks ago", LeftOver),
        ("created", Starting),
        ("running 2 years ago", Running),
        ("paused 2 months ago", Running),
        ("removing 2 hours ago", Running),
    ] {
        let id = "0a1b2c3d4e5f";
        let listed = Listed::of(&format!("{id} {name} {told}"));
        let (id, name) = (id.to_string(), name.to_string());
        assert_eq!(listed, Some(Listed { id, name, state }), "{told}");
    }
    for id in ["--all", "deadbeef", "0a1b2c3d4e5g", "Emulating"] {
        assert_eq!(Listed::of(&format!("{id} {name} exited 1 day ago")), None);
    }
    for name in ["my-debugging", "", "apvm-build-7-0a1b2c3d,other/link"] {
        let line = format!("0a1b2c3d4e5f {name} exited 1 day ago");
        assert_eq!(Listed::of(&line), None, "{name}");
    }
}

#[test]
fn nothing_is_removed_when_the_engine_does_not_know() {
    for ps in [
        "",
        "echo 0a1b2c3d4e5f apvm-build-1-01234567 exited; exit 1",
        "echo unknown",
    ] {
        test(move || async move {
            let setup = Setup::docker("");
            setup.fake.answer("ps", ps);
            let _container = setup.container().await;
            assert_eq!(setup.fake.calls().len(), 4, "ps, volume ls, run, info");
        });
    }
}

#[test]
fn an_engine_that_hangs_over_leftovers_does_not_stop_the_build() {
    test(|| async {
        let setup = Setup::docker("");
        let pids = setup.path("pids");
        let hang = format!("echo $$ >>'{}'; exec sleep 60", pids.display());
        setup.fake.answer("ps", &hang);
        let clock = async {
            lines_written(&pids, 1).await;
            jump(LEFTOVERS_LIMIT);
        };
        let container = during(setup.container(), clock).await;
        assert_all_gone(recorded_pids(&pids), "ps").await;
        container.finish().await;
    });
}

#[test]
fn a_container_that_does_not_start_is_told_with_the_engines_words() {
    test(|| async {
        let setup = Setup::docker("");
        let refusal = "echo 'unknown flag: --memory' >&2; exit 125";
        setup.fake.answer("run", refusal);
        let error = setup.engine.start("img", Limits::of(None)).await;
        assert_eq!(
            error.expect_err("it is refused").to_string(),
            "the container could not be started: unknown flag: --memory"
        );
    });
}

#[test]
fn a_step_runs_as_the_build_user_with_its_own_environment() {
    for kind in Kind::ALL {
        test(move || async move {
            let setup = Setup::new(kind, "echo out; echo err >&2; exit 7");
            let container = setup.container().await;
            let command = "npm ci && echo \"$HOME\" 'a b'";
            let step = container.exec("/work/wp rocket", command, 99).await;
            let step = step.expect("it runs");
            assert_eq!(step.ended, Ended::Failed(Some(7)));
            assert_eq!(step.stdout, b"out\n");
            assert_eq!(step.stderr, b"err\n");
            let script = format!("umask 022; cd -- \"$1\" || exit 1; shift; {command}");
            let exec = [
                "exec",
                "--privileged=false",
                "--user",
                "1000:1000",
                "-e",
                "HOME=/work/home",
                "-e",
                "TMPDIR=/work/tmp",
                "-e",
                "CI=1",
                "setpriv",
                "--seccomp-filter",
                "/usr/local/lib/apvm/no-userns.bpf",
                "sh",
                "-c",
                &shell(""),
                "sh",
                "sh",
                "-c",
                &script,
                "sh",
                "/work/wp rocket",
            ];
            assert_eq!(setup.last_call(), exec);
            let name = container.held.name();
            let step = setup.fake.calls().pop().expect("a call");
            assert_eq!(step[10], name);
        });
    }
}

/// `exec` that runs its command on this machine.
const EXEC_HERE: &str = "until [ \"$1\" = sh ]; do shift; done; cd /; exec \"$@\"";

#[test]
fn a_step_sees_its_folder_and_mask_but_not_apvms_arguments() {
    test(|| async {
        let setup = Setup::docker(EXEC_HERE);
        let odd = setup.path("-a 'b' $(c)");
        std::fs::create_dir(&odd).expect("a folder");
        let container = setup.container().await;
        let command = "pwd -P; umask; echo $# $0; echo last # a comment";
        let step = container.exec(&odd.to_string_lossy(), command, 999).await;
        let step = step.expect("it runs");
        assert_eq!(step.ended, Ended::Done);
        let said = String::from_utf8_lossy(&step.stdout).into_owned();
        let odd = odd.canonicalize().expect("its path");
        assert_eq!(said, format!("{}\n0022\n0 sh\nlast\n", odd.display()));

        // Nothing runs in another folder than the one that was meant
        let step = container.exec("/nowhere/at/all", "echo ran", 999).await;
        let step = step.expect("it runs");
        assert_eq!(step.ended, Ended::Failed(Some(1)));
        assert_eq!(step.stdout, b"");
    });
}

#[test]
fn the_sources_go_in_through_stdin_after_the_folders_of_the_steps_are_made() {
    test(|| async {
        let setup = Setup::docker("");
        let got = setup.path("got");
        let take = format!("cat >'{}'", got.display());
        setup.fake.answer("exec", &ran(&take));
        let mut container = setup.container().await;
        let mut tar = file(b"skipped\x10\x11the tar\0");
        tar.seek(std::io::SeekFrom::Start(7)).expect("a position");
        container.put(tar).await.expect("it goes in");
        assert_eq!(std::fs::read(&got).expect("it"), b"\x10\x11the tar\0");
        let exec = [
            "exec",
            "--privileged=false",
            "--user",
            "1000:1000",
            "-i",
            "setpriv",
            "--seccomp-filter",
            "/usr/local/lib/apvm/no-userns.bpf",
            "sh",
            "-c",
            &answering(),
            "sh",
            "sh",
            "-c",
            UNPACK,
            "sh",
            // From the tar's position on
            "10",
        ];
        assert_eq!(setup.last_call(), exec);
    });
}

/// How [`UNPACK`] ends here, with a folder in the place of `/work`.
///
/// # Arguments
///
/// * `work` - The folder
/// * `tar` - What comes on stdin
/// * `size` - What should have come
///
/// # Returns
///
/// Its exit status, and what it said on stderr.
fn unpacked(work: &Path, tar: &[u8], size: usize) -> (Option<i32>, String) {
    let mut from = tempfile::tempfile().expect("a file");
    from.write_all(tar).expect("written");
    from.rewind().expect("its start");
    let script = UNPACK.replace("/work", &work.display().to_string());
    let output = std::process::Command::new("sh")
        .args(["-c", &script, "sh", &size.to_string()])
        .stdin(from)
        .output()
        .expect("a shell");
    assert_eq!(output.stdout, b"");
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.code(), said)
}

/// `tar` alone takes such a tar for whole when it ends between two files.
#[test]
fn sources_whose_end_is_missing_are_not_taken_for_whole() {
    let from = tempfile::tempdir().expect("a folder");
    for name in ["a", "b"] {
        std::fs::write(from.path().join(name), "x").expect("a file");
    }
    let tar = std::process::Command::new("tar")
        .args(["--format=ustar", "-cf", "-", "a", "b"])
        .current_dir(from.path())
        .output()
        .expect("tar")
        .stdout;
    let work = tempfile::tempdir().expect("a folder");
    let whole = unpacked(work.path(), &tar, tar.len());
    assert_eq!(whole, (Some(0), String::new()));
    assert!(work.path().join("b").exists() && work.path().join("tmp").exists());

    // Each file has a header and its content, 512 bytes each
    let cut = tempfile::tempdir().expect("a folder");
    assert_eq!(
        unpacked(cut.path(), &tar[..1024], tar.len()),
        (Some(TOO_SHORT), String::new())
    );
    assert!(!cut.path().join("b").exists());
    // Without the end of the tar only, and without anything
    for size in [2048, 0] {
        let (code, _) = unpacked(cut.path(), &tar[..size], tar.len());
        assert_eq!(code, Some(TOO_SHORT), "{size}");
    }
    // What tar itself finds is told in its own words
    let (code, said) = unpacked(cut.path(), &[b'x'; 2048], 2048);
    assert!(!matches!(code, Some(0 | TOO_SHORT)) && !said.is_empty());
    // The size is no part of another number
    assert_eq!(unpacked(cut.path(), &tar, 1).0, Some(TOO_SHORT));
}

#[test]
fn sources_that_cannot_be_unpacked_are_told() {
    test(|| async {
        let setup = Setup::docker("echo 'tar: short\u{1b}[2J read' >&2; exit 2");
        let mut container = setup.container().await;
        let error = container.put(file(b"x")).await.expect_err("tar failed");
        assert_eq!(
            error.to_string(),
            "the container could not be started: the sources could not be copied in: \
             tar: short\\u{1b}[2J read"
        );
        // A folder cannot be read as a file: nothing half goes in
        let folder = File::open(setup.folder.path()).expect("the folder");
        let error = container.put(folder).await.expect_err("no file");
        assert_eq!(error.reason(), "start");
    });
}

/// Docker's program takes the exit status of a command that still runs for 0.
#[test]
fn an_exec_that_ends_well_without_its_last_word_was_cut_off() {
    for exec in [
        "cat >/dev/null",
        "cat >/dev/null; echo unpack",
        "cat >/dev/null; printf 'apvm: done'",
        "cat >/dev/null; exit 113",
        // Less came than was sent
        "cat >/dev/null; exit 97",
    ] {
        test(move || async move {
            let setup = Setup::docker("");
            setup.fake.answer("exec", exec);
            let mut container = setup.container().await;
            let error = container.put(file(b"x")).await.expect_err("cut off");
            let start = "the container could not be started: the sources could not be copied in: ";
            assert_eq!(error.to_string(), format!("{start}{CUT_OFF}"));
        });
    }
}

#[test]
fn a_step_that_was_cut_off_is_not_done() {
    test(|| async {
        let setup = Setup::docker("");
        setup.fake.answer("exec", "echo half");
        let mut container = setup.container().await;
        let step = container.exec("/work", "npm ci", 99).await;
        let step = step.expect("it runs");
        assert_eq!(step.ended, Ended::CutOff);
        let error = container.failure("npm\u{7} ci", step.ended).await;
        let error = error.expect("a reason");
        assert_eq!(error.reason(), "cutOff");
        let text = format!("'npm\\u{{7}} ci' was cut off: {CUT_OFF}");
        assert_eq!(error.to_string(), text);
    });
}

#[test]
fn an_answer_that_was_cut_off_is_no_answer() {
    const NAME: &str = "printf '/work/a.zip\\0'";
    for exec in [
        ":",
        NAME,
        &format!("{NAME}; printf 'apvm: done'"),
        // It ran to its end, and not all of it came
        "exit 113",
        &format!("{NAME}; exit 113"),
    ] {
        let exec = exec.to_string();
        test(move || async move {
            let setup = Setup::docker("");
            setup.fake.answer("exec", &exec);
            let mut container = setup.container().await;
            let error = container.find("/work", "a.zip").await;
            let text = format!("'looking for the zip' was cut off: {CUT_OFF}");
            assert_eq!(error.expect_err(&exec).to_string(), text);
        });
    }
}

#[test]
fn a_part_of_a_zip_is_no_zip() {
    for exec in [
        ":",
        "printf half",
        "printf whole; echo 5 >&2",
        "printf half; echo 5 >&2; exit 113",
        "printf whole; exit 113",
    ] {
        test(move || async move {
            let setup = Setup::docker("");
            setup.fake.answer("exec", exec);
            let mut container = setup.container().await;
            let error = container.get("/work/a.zip", file(b""), 99).await;
            let text = format!("'copying the zip out' was cut off: {CUT_OFF}");
            assert_eq!(error.expect_err(exec).to_string(), text);
        });
    }
}

/// The limits among the options of each `run`.
fn limits_asked_for(setup: &Setup) -> Vec<String> {
    let calls = setup.fake.calls().into_iter();
    let limits = |run: Vec<String>| {
        let options = ["--pids-limit", "--memory", "--memory-swap"];
        let asked = run
            .into_iter()
            .filter(|arg| options.contains(&arg.as_str()));
        asked.collect::<Vec<_>>().join(" ")
    };
    calls.filter(|call| call[0] == "run").map(limits).collect()
}

/// A rootless Podman on WSL 2 refuses what it cannot limit, one at a time.
#[test]
fn only_a_limit_the_engine_refuses_is_left_out() {
    const NO_MEMORY: &str =
        "echo 'Error: crun: open `memory.max` for writing: No such file' >&2; exit 126";
    const NO_PIDS: &str = "echo 'crun: controller `pids` is not available under /x' >&2; exit 126";
    const ALL: &str = "--pids-limit --memory --memory-swap";
    const MAX: &str = "limit memory.max max\nlimit pids.max max";
    for (refusals, seen, left, asked) in [
        (
            &[NO_MEMORY, NO_PIDS][..],
            MAX,
            "memory and processes",
            &[ALL, "--pids-limit", ""][..],
        ),
        (
            &[NO_PIDS],
            MAX,
            "memory and processes",
            &[ALL, "--memory --memory-swap"],
        ),
        (
            &[NO_PIDS],
            "",
            "processes",
            &[ALL, "--memory --memory-swap"],
        ),
        // Started without a word, as with a group of somebody else
        (&[], MAX, "memory and processes", &[ALL]),
        (&[], "", "", &[ALL]),
    ] {
        test(move || async move {
            let setup = Setup::new(Kind::Podman, "");
            for (n, refusal) in (1..).zip(refusals) {
                setup.fake.answer(&format!("run.{n}"), refusal);
            }
            if !seen.is_empty() {
                let whole = report("");
                let mounts =
                    whole.replace("limit memory.max 4294967296\nlimit pids.max 2048", seen);
                assert_ne!(mounts, whole);
                setup.fake.answer("exec", &mounts);
            }
            let container = setup.container().await;
            assert_eq!(container.unlimited().to_string(), left);
            assert_eq!(limits_asked_for(&setup), asked);
        });
    }
}

#[test]
fn a_limit_that_is_refused_although_it_was_left_out_is_an_error() {
    test(|| async {
        let setup = Setup::new(Kind::Podman, "");
        let refusal = "echo 'crun: open `memory.max` for writing: Permission denied' >&2; exit 126";
        setup.fake.answer("run", refusal);
        let error = setup.engine.start("img", Limits::of(None)).await;
        let error = error.expect_err("refused twice").to_string();
        assert!(error.contains("memory.max"), "{error}");
        assert_eq!(limits_asked_for(&setup).len(), 2);
    });
}

#[test]
fn docker_is_asked_what_it_left_out() {
    for (info, left) in [
        ("echo apvm-limits false true", "memory"),
        ("echo apvm-limits true true", ""),
        ("echo apvm-limits false false; exit 1", ""),
    ] {
        test(move || async move {
            let setup = Setup::docker("");
            setup.fake.answer("info", info);
            assert_eq!(setup.container().await.unlimited().to_string(), left);
            // It leaves them out itself
            let all = "--pids-limit --memory --memory-swap";
            assert_eq!(limits_asked_for(&setup), [all]);
        });
    }
}

/// An `exec` that answers as `find -print0` does.
fn found(paths: &str) -> String {
    format!("printf '{paths}'")
}

#[test]
fn the_one_file_that_matches_is_found() {
    for (dir, glob, name) in [
        ("/work", "wp-rocket-3.24.5.zip", "wp-rocket-3.24.5.zip"),
        ("/work/wp rocket", "a-*.zip", "a-1_0+b-C.zip"),
    ] {
        test(move || async move {
            let setup = Setup::docker(&found(&format!("{dir}/{name}\\0")));
            let mut container = setup.container().await;
            assert_eq!(container.find(dir, glob).await, Ok(name.to_string()));
            let exec = [
                "exec",
                "--privileged=false",
                "--user",
                "1000:1000",
                "setpriv",
                "--seccomp-filter",
                "/usr/local/lib/apvm/no-userns.bpf",
                "sh",
                "-c",
                &answering(),
                "sh",
                "find",
                dir,
                "-maxdepth",
                "1",
                "-type",
                "f",
                "-name",
                glob,
                "-print0",
            ];
            assert_eq!(setup.last_call(), exec);
        });
    }
}

#[test]
fn an_answer_with_no_single_good_name_is_refused() {
    let long = format!("/work/a{}.zip\0", "b".repeat(196));
    for (answer, why) in [
        ("", "there is no file 'a*.zip' in /work"),
        ("\0", "there is no file 'a*.zip' in /work"),
        (
            "/work/a.zip\0/work/ab.zip\0",
            "more than one file matches 'a*.zip' in /work",
        ),
        (
            "/work/a\n/work/b.zip\0",
            "its name cannot be used: /work/a\\u{a}/work/b.zip",
        ),
        (
            "/work/a\u{1b}]52;.zip\0",
            "its name cannot be used: /work/a\\u{1b}]52;.zip",
        ),
        (
            "/work/a/../../x.zip\0",
            "its name cannot be used: /work/a/../../x.zip",
        ),
        ("/work/a b.zip\0", "its name cannot be used: /work/a b.zip"),
        ("/etc/a.zip\0", "its name cannot be used: /etc/a.zip"),
        ("/worka.zip\0", "its name cannot be used: /worka.zip"),
        ("/work/b.zip\0", "its name cannot be used: /work/b.zip"),
        ("/work/a.txt\0", "its name cannot be used: /work/a.txt"),
        (&long, &format!("its name cannot be used: {}", &long[..207])),
    ] {
        let refused = the_only_one(answer.as_bytes(), "/work", "a*.zip");
        assert_eq!(
            refused.map_err(|why| Shown::line(&why).to_string()),
            Err(why.to_string())
        );
    }
    let longest = format!("/work/a{}.zip", "b".repeat(195));
    assert!(the_only_one(longest.as_bytes(), "/work", "a*.zip").is_ok());
    assert!(the_only_one(b"/work/a\xff.zip\0", "/work", "a*.zip").is_err());
    // Not even if the pattern would let them pass
    for name in ["..", ".", ".a", "-a", ""] {
        let answer = format!("/work/{name}\0");
        assert!(the_only_one(answer.as_bytes(), "/work", "*").is_err());
    }
}

#[test]
fn a_star_is_any_text_and_all_else_itself() {
    for (glob, name, fits) in [
        ("a.zip", "a.zip", true),
        ("a.zip", "a-zip", false),
        ("a*", "a", true),
        ("*", "", true),
        ("a*.zip", "a.zip", true),
        ("a*a", "a", false),
        ("*b*b", "ab", false),
        ("*b*b", "bab", true),
        ("a*b*c*d", "a-b-b-c-d", true),
        ("a*b*c*d", "a-c-b-d", false),
        ("a[b]", "ab", false),
        ("a?", "ab", false),
        ("**.zip", "x.zip", true),
    ] {
        assert_eq!(matches(glob, name), fits, "{glob} {name}");
    }
}

#[test]
fn a_flood_of_names_is_refused() {
    test(|| async {
        let flood = "yes /work/a.zip | head -c 3000000 | tr '\\n' '\\0'";
        let setup = Setup::docker(flood);
        let mut container = setup.container().await;
        let error = container.find("/work", "a.zip").await.expect_err("many");
        let why = "more than one file matches 'a.zip' in /work";
        assert_eq!(error.to_string(), bad(why));
    });
}

#[test]
fn a_file_comes_out_byte_by_byte_up_to_the_limit() {
    test(|| async {
        let setup = Setup::docker("printf 'PK\\0\\377\\r\\n\\020\\021'; echo 8 >&2");
        let mut container = setup.container().await;
        let mut copy = file(b"");
        let to = copy.try_clone().expect("the file");
        let size = container.get("/work/a.zip", to, 8).await;
        assert_eq!(size, Ok(8));
        let mut got = Vec::new();
        copy.rewind().expect("its start");
        copy.read_to_end(&mut got).expect("its content");
        assert_eq!(got, b"PK\0\xff\r\n\x10\x11");
        let exec = [
            "exec",
            "--privileged=false",
            "--user",
            "1000:1000",
            "setpriv",
            "--seccomp-filter",
            "/usr/local/lib/apvm/no-userns.bpf",
            "sh",
            "-c",
            &shell(" && wc -c <\"$2\" >&2"),
            "sh",
            "cat",
            "/work/a.zip",
        ];
        assert_eq!(setup.last_call(), exec);
    });
}

#[test]
fn a_file_without_an_end_is_stopped_at_the_limit() {
    test(|| async {
        let setup = Setup::docker("");
        let pids = setup.path("pids");
        let endless = format!("echo $$ >>'{}'; exec cat /dev/zero", pids.display());
        setup.fake.answer("exec", &endless);
        let mut container = setup.container().await;
        let copy = file(b"");
        let to = copy.try_clone().expect("the file");
        let started = Instant::now();
        let error = container.get("/work/a.zip", to, 3 << 20).await;
        let why = "/work/a.zip is larger than 3 MiB";
        assert_eq!(error.expect_err("too large").to_string(), bad(why));
        assert!(copy.metadata().expect("its size").len() <= 3 << 20);
        // The container is well: nobody is asked what became of it
        assert!(started.elapsed() < END_LIMIT);
        assert_all_gone(recorded_pids(&pids), "cat").await;
    });
}

#[test]
fn a_file_that_cannot_be_read_or_written_is_told() {
    test(|| async {
        let setup = Setup::docker("echo part; echo \"cat: can't open '/work/a.zip'\" >&2; exit 1");
        let mut container = setup.container().await;
        let error = container.get("/work/a.zip", file(b""), 99).await;
        let why = "/work/a.zip: cat: can't open '/work/a.zip'";
        assert_eq!(error.expect_err("no such file").to_string(), bad(why));

        // Open for reading only
        let to = File::open(setup.path("docker")).expect("a file");
        let error = container.get("/work/a.zip", to, 99).await;
        assert_eq!(error.expect_err("not writable").reason(), "badResult");
        // A file system with a lower limit is not a file that is too large
        const EFBIG: i32 = 27;
        assert!(!is_over_limit(&io::Error::from_raw_os_error(EFBIG)));
    });
}

#[test]
fn a_pipe_in_the_zips_place_does_not_hold_apvm_for_good() {
    for (limit, why) in [
        (FIND_LIMIT, "looking for it took longer than 60 s"),
        (GET_LIMIT, "/work/a.zip: copying it took longer than 600 s"),
    ] {
        test(move || async move {
            let setup = Setup::docker("");
            let pids = setup.path("pids");
            let hang = format!("echo $$ >>'{}'; exec sleep 60", pids.display());
            setup.fake.answer("exec", &hang);
            let mut container = setup.container().await;
            let clock = async {
                lines_written(&pids, 1).await;
                jump(limit);
            };
            let work = async {
                if limit == FIND_LIMIT {
                    container.find("/work", "a.zip").await.map(|_| ())
                } else {
                    let copy = container.get("/work/a.zip", file(b""), 99).await;
                    copy.map(|_| ())
                }
            };
            let error = during(work, clock).await.expect_err("it hangs");
            assert_eq!(error.to_string(), bad(why));
            assert_all_gone(recorded_pids(&pids), "the engine's exec").await;
        });
    }
}

#[test]
fn a_failure_of_the_step_itself_is_nobody_elses() {
    test(|| async {
        let setup = Setup::docker("");
        let mut container = setup.container().await;
        assert_eq!(
            container.failure("npm ci", Ended::Failed(Some(1))).await,
            None
        );
        assert_eq!(container.failure("npm ci", Ended::Failed(None)).await, None);
        let killed = container
            .failure("npm\u{7} ci", Ended::Failed(Some(137)))
            .await;
        let text = "'npm\\u{7} ci' was killed, most likely for memory \
                    (limit 4 GiB, or less in the engine's virtual machine)";
        assert_eq!(killed.expect("a reason").to_string(), text);
    });
}

/// A step has what the engine's machine has: there is no 4 GiB to name.
#[test]
fn a_step_killed_without_a_limit_of_memory_hears_of_none() {
    test(|| async {
        let setup = Setup::docker("");
        setup.fake.answer("info", "echo apvm-limits false true");
        let mut container = setup.container().await;
        let killed = container.failure("npm ci", Ended::Failed(Some(137))).await;
        let text = "'npm ci' was killed, most likely for memory (the engine cannot limit it \
                    here, so its machine had none left)";
        assert_eq!(killed.expect("a reason").to_string(), text);
    });
}

/// How a build's container ends whose process 1 sees that disk.
async fn ends(disk: &str, limits: Limits) -> (Option<End>, Option<Error>) {
    // As an engine does: the step ends when the container has
    let setup = Setup::docker("echo 'exec failed' >&2; exit 137");
    setup.keep_for_real(disk);
    let mut container = setup.within(limits).await;
    let error = container.get("/work/a.zip", file(b""), 99).await;
    (container.ended().await, error.err())
}

#[test]
fn a_full_disk_is_the_reason_and_not_the_engines_words() {
    test(|| async {
        if !keeper_tests::bash_is_recent() {
            return;
        }
        let (end, error) = ends("9 4096 0 0", Limits::of(None)).await;
        assert_eq!(end, Some(End::DiskFull));
        let text = "the build was stopped: less than 1 GiB is free on the engine's disk";
        assert_eq!(error.expect("a reason").to_string(), text);
    });
}

#[test]
fn a_deadline_and_any_other_end_name_the_step() {
    let now = Limits {
        time: Duration::ZERO,
        ..Limits::of(None)
    };
    let unused = Limits {
        idle: Duration::ZERO,
        ..Limits::of(None)
    };
    for (disk, limits, is_deadline) in [
        ("99999999 4096 0 0", now, true),
        ("", Limits::of(None), false),
        ("99999999 4096 0 0", unused, false),
    ] {
        test(move || async move {
            if !keeper_tests::bash_is_recent() {
                return;
            }
            let (end, error) = ends(disk, limits).await;
            let other = matches!(end, Some(End::Other(_)));
            assert!(end == Some(End::Deadline) && is_deadline || other && !is_deadline);
            let text = "the container ended during 'copying the zip out'";
            assert_eq!(error.expect("a reason").to_string(), text);
        });
    }
}

#[test]
fn only_process_1s_own_words_are_a_reason() {
    let exit = |code, line| Exit {
        code,
        last_line: Shown::line(line),
    };
    for (code, line, end) in [
        (Some(3), "deadline", End::Deadline),
        // The engine did not tell yet, or was killed meanwhile
        (None, "deadline", End::Deadline),
        (Some(137), "deadline", End::Deadline),
        (Some(4), "disk 12 KiB", End::DiskFull),
        (None, "disk 12 inodes", End::DiskFull),
        (Some(3), "ready", End::Other(Some(3))),
        (Some(125), "ready", End::Other(Some(125))),
        (Some(5), "unwatched", End::Other(Some(5))),
        (None, "ready", End::Other(None)),
    ] {
        assert_eq!(End::of(&exit(code, line)), end, "{code:?} {line}");
    }
}

#[test]
fn the_reason_counts_before_the_engine_has_removed_the_container() {
    test(|| async {
        // Removing many files takes the engine longer than anybody waits
        let setup = Setup::docker("exit 137");
        setup
            .fake
            .answer("run", "echo ready; echo 'disk 5 KiB'; exec sleep 60");
        let mut container = setup.container().await;
        let started = Instant::now();
        let reason = container.failure("npm ci", Ended::Failed(Some(137))).await;
        assert_eq!(reason.expect("a reason").reason(), "diskFull");
        assert!(started.elapsed() < END_LIMIT);
    });
}

#[test]
fn a_container_the_engine_let_go_of_is_removed_by_force() {
    test(|| async {
        // Docker is started anew: `run` ends at once, the container goes on
        let setup = Setup::docker("");
        setup.fake.answer("run", "echo ready; exit 125");
        let away = "echo 'failed to connect to the docker API at unix:///x' >&2; exit 1";
        setup.fake.answer("rm.1", away);
        setup.fake.answer("rm", "");
        let mut container = setup.container().await;
        assert_eq!(container.ended().await, Some(End::Other(Some(125))));
        let calls = setup.fake.calls();
        let rm = ["rm", "-f", "-v", container.held.name()];
        assert_eq!(calls[calls.len() - 2..], [rm, rm]);
    });
    test(|| async {
        // One that ended for a reason of its own is on its way out
        let setup = Setup::docker("");
        setup
            .fake
            .answer("run", "echo ready; echo deadline; exit 3");
        let mut container = setup.container().await;
        assert_eq!(container.ended().await, Some(End::Deadline));
        let forced = setup.fake.calls().iter().any(|call| call[0] == "rm");
        assert!(!forced);
    });
}

#[test]
fn finished_or_dropped_it_lets_go_of_stdin() {
    test(|| async {
        let setup = Setup::docker("");
        let gone = setup.path("gone");
        let run = format!("hold ready; echo x >>'{}'", gone.display());
        setup.fake.answer("run", &run);
        setup.container().await.finish().await;
        assert!(gone.exists(), "`finish` waits for the end");
    });
    test(|| async {
        let setup = Setup::docker("");
        let pids = setup.path("pids");
        let run = format!("echo $$ >>'{}'; echo ready; exec sleep 60", pids.display());
        setup.fake.answer("run", &run);
        drop(setup.container().await);
        assert_all_gone(recorded_pids(&pids), "the engine's run").await;
    });
}

/// apvm ends its runtime with a limit (the CLI 2 s, Node.js 0.1 s): only that
/// is waited for, however long the engine takes to undo a start.
#[test]
fn a_start_that_is_given_up_does_not_keep_apvm_from_ending() {
    const PATIENCE: Duration = Duration::from_millis(200);
    must_end(|| {
        let setup = Setup::docker("");
        let (pids, go) = (setup.path("pids"), setup.path("go"));
        let slow = format!(
            "echo $$ >>'{}'; until [ -e '{}' ]; do sleep 0.02; done",
            pids.display(),
            go.display()
        );
        setup.fake.answer("run", &slow);
        let runtime = runtime();
        runtime.block_on(async {
            tokio::select! {
                _ = setup.container() => panic!("it is never ready"),
                () = lines_written(&pids, 1) => {}
            }
        });
        let ending = Instant::now();
        runtime.shutdown_timeout(PATIENCE);
        assert!(ending.elapsed() < PATIENCE + Duration::from_secs(5));
        // Not killed: it is to undo what it began, also without apvm
        let pid = recorded_pids(&pids)[0].as_raw_nonzero().to_string();
        assert!(apvm_process::test_support::running(&pid));
        std::fs::write(&go, "").expect("the file");
        assert!(apvm_process::test_support::stops_soon(&pid));
    });
}

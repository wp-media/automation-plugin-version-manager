//! The container of a build, with a fake engine.

use std::io::{Read, Seek, Write};
use std::path::PathBuf;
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
    /// says.
    fn new(kind: Kind, script: &str) -> Self {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let fake = FakeEngine::install(folder.path(), kind.name());
        fake.answer("exec", script);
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

/// The arguments of `run`, as `docs/plans/container-builds.md` §3.4 has them.
#[test]
fn a_container_starts_with_exactly_these_options() {
    let docker = "--network bridge --ipc private";
    let podman = "--network private --ipc private --pid private --uts private \
                  --cgroupns private --cgroups enabled --env-host=false --unsetenv-all \
                  -e PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
                  --no-hosts --tmpfs /run/secrets:ro,size=4k";
    for (kind, own) in [(Kind::Docker, docker), (Kind::Podman, podman)] {
        test(move || async move {
            let setup = Setup::new(kind, "");
            let limits = Limits::of(Some(Duration::from_secs(60)));
            let container = setup.within(limits).await;
            let run = format!(
                "run -i --rm --pull=never --privileged=false --name {} \
                 --label dev.apvm.container=1 {own} --user 0:0 --cap-drop ALL \
                 --security-opt no-new-privileges --read-only \
                 --tmpfs /tmp:size=64m,mode=1777 -v /work \
                 --pids-limit 2048 --memory 4g --memory-swap 4g img bash -c",
                container.held.name()
            );
            let mut wanted: Vec<&str> = run.split(' ').filter(|word| !word.is_empty()).collect();
            wanted.extend([KEEPER, "keeper", "120", "1048576", "600"]);
            assert_eq!(setup.fake.calls()[1], wanted);
            assert!(container.held.name().starts_with("apvm-build-"));
            let other = setup.container().await;
            assert_ne!(container.held.name(), other.held.name());
        });
    }
}

#[test]
fn what_is_left_over_is_removed_first() {
    test(|| async {
        let setup = Setup::docker("");
        let ps = "cat <<'E'\nEmulating Docker\n0a1b2c3d4e5f exited 2 minutes ago\n\n\
                  aaaaaaaaaaaa running 2 days ago\nff00ff00ff00 created 3 hours ago\nE";
        setup.fake.answer("ps", ps);
        // That it fails is no matter
        setup.fake.answer("rm", "exit 1");
        let _container = setup.container().await;
        let calls: Vec<String> = setup.fake.calls().iter().map(|c| c.join(" ")).collect();
        let ps = "ps -a --filter label=dev.apvm.container=1 \
                  --format {{.ID}} {{.State}} {{.RunningFor}}";
        assert_eq!(calls[0], ps);
        assert_eq!(calls[1], "rm -f -v 0a1b2c3d4e5f ff00ff00ff00");
        assert!(calls[2].starts_with("run "), "{calls:?}");
    });
}

#[test]
fn left_over_is_what_ended_or_never_started_for_an_hour() {
    for (state, left) in [
        ("exited Less than a second ago", true),
        ("dead 3 seconds ago", true),
        ("stopped 3 seconds ago", true),
        ("created About a minute ago", false),
        ("created 59 minutes ago", false),
        ("created About an hour ago", true),
        ("initialized 2 days ago", true),
        ("created 5 weeks ago", true),
        ("created", false),
        ("running 2 years ago", false),
        ("paused 2 months ago", false),
        ("removing 2 hours ago", false),
        ("", false),
    ] {
        let id = "0a1b2c3d4e5f";
        let found = is_left_over(&format!("{id} {state}"));
        assert_eq!(found.as_deref(), left.then_some(id), "{state}");
    }
    for id in ["--all", "deadbeef", "0a1b2c3d4e5g", "Emulating"] {
        assert_eq!(is_left_over(&format!("{id} exited 1 day ago")), None);
    }
}

#[test]
fn nothing_is_removed_when_the_engine_does_not_know() {
    for ps in ["", "echo 0a1b2c3d4e5f exited; exit 1", "echo unknown"] {
        test(move || async move {
            let setup = Setup::docker("");
            setup.fake.answer("ps", ps);
            let _container = setup.container().await;
            assert_eq!(setup.fake.calls().len(), 2, "ps and run");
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
            let mut step = container.exec("/work/wp rocket", command);
            let output = apvm_process::output(&mut step).await.expect("it runs");
            assert_eq!(output.status.code(), Some(7));
            assert_eq!(output.stdout, b"out\n");
            assert_eq!(output.stderr, b"err\n");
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
                "sh",
                "-c",
                &script,
                "sh",
                "/work/wp rocket",
            ];
            assert_eq!(setup.last_call(), exec);
            let name = container.held.name();
            assert_eq!(setup.fake.calls()[2][10], name);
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
        let mut step = container.exec(&odd.to_string_lossy(), command);
        let output = apvm_process::output(&mut step).await.expect("it runs");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        let odd = odd.canonicalize().expect("its path");
        assert_eq!(said, format!("{}\n0022\n0 sh\nlast\n", odd.display()));

        // Nothing runs in another folder than the one that was meant
        let mut step = container.exec("/nowhere/at/all", "echo ran");
        let output = apvm_process::output(&mut step).await.expect("it runs");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, b"");
    });
}

#[test]
fn the_sources_go_in_through_stdin_after_the_folders_of_the_steps_are_made() {
    test(|| async {
        let setup = Setup::docker("");
        let got = setup.path("got");
        let take = format!("cat >'{}'", got.display());
        setup.fake.answer("exec", &take);
        let mut container = setup.container().await;
        let mut tar = file(b"skipped\x10\x11the tar\0");
        tar.seek(std::io::SeekFrom::Start(7)).expect("a position");
        container.put(tar).await.expect("it goes in");
        assert_eq!(std::fs::read(&got).expect("it"), b"\x10\x11the tar\0");
        let unpack = "umask 022; mkdir -p /work/home /work/tmp && exec tar -xf - -C /work";
        let exec = [
            "exec",
            "-i",
            "--privileged=false",
            "--user",
            "1000:1000",
            "sh",
            "-c",
            unpack,
        ];
        assert_eq!(setup.last_call(), exec);
    });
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
        let setup = Setup::docker("printf 'PK\\0\\377\\r\\n\\020\\021'");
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
        assert_eq!(container.failure("npm ci", Some(1)).await, None);
        assert_eq!(container.failure("npm ci", None).await, None);
        let killed = container.failure("npm\u{7} ci", Some(137)).await;
        let text = "'npm\\u{7} ci' was killed, most likely for memory \
                    (limit 4 GiB, or less in the engine's virtual machine)";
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
    for (disk, limits, wanted) in [
        ("99999999 4096 0 0", now, End::Deadline),
        ("", Limits::of(None), End::Other(Some(5))),
        ("99999999 4096 0 0", unused, End::Other(Some(5))),
    ] {
        test(move || async move {
            if !keeper_tests::bash_is_recent() {
                return;
            }
            let (end, error) = ends(disk, limits).await;
            assert_eq!(end, Some(wanted));
            let text = "the container ended during 'copying the zip out'";
            assert_eq!(error.expect("a reason").to_string(), text);
        });
    }
}

#[test]
fn only_process_1s_own_words_and_status_are_a_reason() {
    let exit = |code, line| Exit {
        code,
        last_line: Shown::line(line),
    };
    for (code, line, end) in [
        (Some(3), "deadline", End::Deadline),
        (Some(4), "disk 12 KiB", End::DiskFull),
        (Some(4), "disk 12 inodes", End::DiskFull),
        (Some(3), "ready", End::Other(Some(3))),
        (Some(4), "deadline", End::Other(Some(4))),
        (Some(3), "disk 12 KiB", End::Other(Some(3))),
        (Some(137), "ready", End::Other(Some(137))),
        (None, "deadline", End::Other(None)),
    ] {
        assert_eq!(End::of(&exit(code, line)), end, "{code:?} {line}");
    }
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

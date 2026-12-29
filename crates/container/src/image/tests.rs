//! Making images, with a fake engine that knows which images it has.

use std::path::PathBuf;

use apvm_process::test_support::{during, jump, must_end, runtime};
use tempfile::TempDir;

use super::*;
use crate::Kind;
use crate::test_support::FakeEngine;

/// The digest of the pinned Alpine, as the engine is asked for it.
const ALPINE: &str = "docker.io/library/alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

/// The question for the tags of an image.
const TAGS: &str = "{{range .RepoTags}}{{println .}}{{end}}";

/// Whether a call runs the script that takes the PHP, with its size after it.
///
/// # Arguments
///
/// * `call` - The arguments of the call
fn is_php_in(call: &[String]) -> bool {
    call.len() > 2 && call[call.len() - 3] == PHP_IN
}

/// A fake engine in a folder of its own, with these files in its own folder:
/// `images`, the names of apvm's images; `env`, what containers get; `pulled`, the pinned ones;
/// `running`, there while a container runs.
struct Setup {
    /// The folder; removed at the end.
    folder: TempDir,
    /// The fake.
    fake: FakeEngine,
    /// The engine.
    engine: Engine,
}

impl Setup {
    /// A healthy engine without images.
    fn new() -> Self {
        Self::of(Kind::Docker)
    }

    /// A healthy engine of a kind, without images.
    fn of(kind: Kind) -> Self {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let fake = FakeEngine::install(folder.path(), kind.name());
        let engine = Engine::new(folder.path().join(kind.name()), kind, Vec::new());
        for (call, script) in [
            // Those without a name, or all
            (
                "image-ls",
                r#"only_label dev.apvm.image "$@" || exit 0
                case "$*" in *dangling*) list=nameless ;; *) list=images ;; esac
                cat "$state/$list" 2>/dev/null || :"#,
            ),
            ("pull", r#"echo "$3" >>"$state/pulled""#),
            (
                "run",
                r#": >"$state/running"; hold up; rm "$state/running""#,
            ),
            // Only `php-in.sh` reads; `php-out.sh` prints
            (
                "exec",
                r#"for last; do :; done
                if [ "$2" = -i ]; then cat >"$CALL/stdin"
                elif [ "$last" = env ]; then echo PATH=/bin; cat "$state/env" 2>/dev/null || :
                else head -c 300000 /dev/zero | tr '\000' p; echo 'apvm: 300000 bytes' >&2; fi
                echo 'apvm: done' >&2"#,
            ),
            (
                "commit",
                r#"for name; do :; done; echo "$name" >>"$state/images""#,
            ),
            (
                "image-inspect",
                r#"case $4 in *apvm.container*)
                    shift 4
                    for id; do
                        value=''
                        ! grep -qxF "$id" "$state/copies" 2>/dev/null || value=1
                        echo "$id 0 0 4 [$value]"
                    done
                    exit 0 ;;
                esac
                grep -qxF "$5" "$state/pulled" 2>/dev/null || fail "No such image: $5" 1; echo "$5""#,
            ),
            (
                "image-history",
                "for step in 1 2 3 4; do echo \"apvm-step $step\"; done",
            ),
            (
                "image-rm",
                r#"[ ! -e "$state/running" ] || fail "conflict: the image is in use" 1
                grep -vxF "$3" "$state/pulled" >"$state/left" || :; mv "$state/left" "$state/pulled""#,
            ),
        ] {
            fake.answer(call, script);
        }
        Self {
            folder,
            fake,
            engine,
        }
    }

    /// A file the fake engine keeps.
    fn file(&self, name: &str) -> PathBuf {
        let state = format!("{}.d", self.engine.kind());
        self.folder.path().join(state).join(name)
    }

    /// The lines of such a file.
    fn lines(&self, name: &str) -> Vec<String> {
        let text = std::fs::read_to_string(self.file(name)).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    /// Gives it an image of apvm's.
    fn has(&self, part: Part) {
        let mut images = self.lines("images");
        images.push(part.name());
        std::fs::write(self.file("images"), images.join("\n") + "\n").expect("written");
    }

    /// The calls, each as its first words: the options of `run` and `commit`,
    /// the scripts and the names of containers are left out.
    fn steps(&self) -> Vec<String> {
        let short = |call: Vec<String>| {
            let last = call.last().cloned().unwrap_or_default();
            match call[0].as_str() {
                "run" => format!("run {}", call[call.len() - 4]),
                "exec" if last == "env" => "exec env".into(),
                "exec" if last.ends_with(BASE) => "exec base.sh".into(),
                "exec" if last == PHP_OUT => "exec php-out.sh".into(),
                "exec" if is_php_in(&call) && call[1] == "-i" => "exec -i php-in.sh".into(),
                "commit" => format!("commit {last}"),
                "image" if last == "dangling=true" => NAMELESS.into(),
                "image" if call[1] == "ls" => "image ls".into(),
                "image" if call[1] == "inspect" => format!("image inspect {last}"),
                _ => call.join(" "),
            }
        };
        self.fake.calls().into_iter().map(short).collect()
    }

    /// Those of [`Self::steps`] that do more than ask.
    fn changes(&self) -> Vec<String> {
        let mut steps = self.steps();
        steps.retain(|step| step == NAMELESS || !step.starts_with("image ls"));
        let asks = ["image inspect", "image history", "exec env"];
        steps.retain(|step| !asks.iter().any(|ask| step.starts_with(ask)));
        steps
    }

    /// Makes the image with PHP 7.4.
    async fn image(&self) -> Result<Image> {
        self.engine.image(Php::V7_4).await
    }
}

/// The image with PHP 7.4.
const PHP: Part = Part::Php(Php::V7_4);

/// The question for apvm's images without a name, the first step of every
/// clean-up.
const NAMELESS: &str = "image ls dangling";

/// Runs a test that must not hang.
fn test<F: Future<Output = ()>>(run: impl FnOnce() -> F + Send + 'static) {
    must_end(|| runtime().block_on(run()));
}

/// The parts of an [`Error::Image`].
fn parts(error: Error) -> (Php, String, ImageCause) {
    match error {
        Error::Image {
            php, detail, cause, ..
        } => (php, detail.to_string(), cause),
        other => panic!("another error: {other:?}"),
    }
}

#[test]
fn both_images_are_made_step_by_step_and_nothing_else_stays() {
    test(|| async {
        let setup = Setup::new();
        let image = setup.image().await.expect("an image");
        assert_eq!(image.name(), PHP.name());
        assert_eq!(image.to_string(), PHP.name());

        let (base, php) = (Part::Base.name(), PHP.name());
        let pinned = PHP.source();
        assert_eq!(ALPINE, Part::Base.source());
        let mut steps = vec![
            "image ls".to_string(),
            format!("pull -q {ALPINE}"),
            format!("run {ALPINE}"),
            "exec env".into(),
            "exec base.sh".into(),
            "image ls".into(),
            format!("commit {base}"),
            "image ls".into(),
            format!("image inspect {ALPINE}"),
            format!("image rm {ALPINE}"),
            format!("pull -q {pinned}"),
            format!("run {pinned}"),
            "exec php-out.sh".into(),
            // Before the last image is there: nobody would look for it then
            format!("image inspect {pinned}"),
            format!("image rm {pinned}"),
            format!("run {base}"),
            "exec -i php-in.sh".into(),
            "image ls".into(),
            format!("commit {php}"),
            "image ls".into(),
            NAMELESS.into(),
        ];
        // What an earlier, killed one may have left
        steps.extend(recipe::sources().map(|source| format!("image inspect {source}")));
        assert_eq!(setup.steps(), steps);
        assert_eq!(setup.lines("images"), [base, php]);
        assert_eq!(setup.lines("pulled"), Vec::<String>::new());
    });
}

#[test]
fn every_argument_is_as_planned() {
    test(|| async {
        let setup = Setup::new();
        setup.image().await.expect("an image");
        let calls = setup.fake.calls();
        let label = "label=dev.apvm.image";
        let format = "{{.Repository}}:{{.Tag}}";
        assert_eq!(
            calls[0],
            ["image", "ls", "--filter", label, "--format", format]
        );
        let (run, exec, commit) = (&calls[2], &calls[4], &calls[6]);
        let name = &run[6];
        let start = format!("apvm-image-{}-", std::process::id());
        assert!(name.starts_with(&start), "{name}");
        let options = ["run", "-i", "--rm", "--pull=never", "--privileged=false"];
        let options = [&options[..], &["--name", name]].concat();
        let label = ["--label", "dev.apvm.container=1", "--user", "0:0"];
        let hold = [ALPINE, "sh", "-c", "echo up; read -t 3600 -r _"];
        assert_eq!(*run, [&options[..], &label, &hold].concat());
        assert_eq!(calls[3], ["exec", name, "env"]);
        assert_eq!(*exec, ["exec", name, "sh", "-c", BASE]);
        assert_eq!(*commit, recipe::commit(Kind::Docker, name, Part::Base));
        assert_eq!(
            calls[8],
            ["image", "inspect", "--format", TAGS, ALPINE],
            "{calls:?}"
        );
        let php_in = calls.iter().find(|call| is_php_in(call));
        let php_in = php_in.expect("the last script");
        assert_eq!(php_in[..2], ["exec", "-i"]);
        assert_eq!(php_in[3..], ["sh", "-c", PHP_IN, "sh", "300000"]);
    });
}

#[test]
fn the_php_goes_whole_from_one_container_to_the_next() {
    test(|| async {
        let setup = Setup::new();
        setup.image().await.expect("an image");
        let calls = setup.fake.calls();
        let at = calls.iter().position(|call| is_php_in(call));
        let stdin = format!("calls/{}/stdin", at.expect("the last script") + 1);
        let tar = std::fs::read(setup.file(&stdin)).expect("the tar");
        assert_eq!(tar.len(), 300_000);
        assert!(tar.iter().all(|byte| *byte == b'p'));
    });
}

#[test]
fn an_image_that_is_there_costs_nothing_and_is_not_touched() {
    test(|| async {
        let setup = Setup::new();
        setup.has(PHP);
        assert_eq!(setup.engine.missing(Php::V7_4).await, Ok(None));
        let image = setup.image().await.expect("the image");
        assert_eq!(image.name(), PHP.name());
        assert_eq!(setup.steps(), ["image ls", "image ls"]);
    });
}

/// The fake one refuses what a real one does not know.
#[test]
fn a_remote_podman_makes_the_images_too() {
    test(|| async {
        let mut setup = Setup::of(Kind::Podman);
        setup.fake.work_remotely();
        let (.., detail, _) = parts(setup.image().await.expect_err("a local one"));
        assert!(detail.contains("unknown flag: --env-host"), "{detail}");

        setup.engine = setup.engine.into_remote();
        setup.image().await.expect("an image");
        assert_eq!(setup.lines("images"), [Part::Base.name(), PHP.name()]);
        // Its settings still give the images nothing
        let mut calls = setup.fake.calls().into_iter().rev();
        let run = calls.find(|call| call.contains(&"run".into()));
        let run = run.expect("a run");
        assert_eq!(run[..2], ["--remote", "run"]);
        assert!(run.contains(&"--unsetenv-all".to_string()));

        // They are found again
        assert_eq!(setup.engine.missing(Php::V7_4).await, Ok(None));
        let count = setup.fake.calls().len();
        setup.image().await.expect("the image");
        assert_eq!(setup.fake.calls().len(), count + 1);
    });
}

/// Minutes may pass between the question and the container.
#[test]
fn a_remote_podman_that_became_a_local_one_starts_nothing() {
    test(|| async {
        let mut setup = Setup::of(Kind::Podman);
        setup.engine = setup.engine.into_remote();
        let (.., detail, _) = parts(setup.image().await.expect_err("a local one"));
        assert!(detail.contains("Cannot connect to Podman"), "{detail}");
        assert!(!setup.file("running").exists());
    });
}

#[test]
fn only_what_is_missing_is_told_and_made() {
    test(|| async {
        let setup = Setup::new();
        let all = Cost::of_all(setup.engine.kind(), &[Part::Base, PHP]);
        assert_eq!(setup.engine.missing(Php::V7_4).await, Ok(all));

        setup.has(Part::Base);
        setup.has(Part::Php(Php::V8_4));
        let only = Cost::of_all(setup.engine.kind(), &[PHP]);
        assert_eq!(setup.engine.missing(Php::V7_4).await, Ok(only));
        assert_eq!(setup.steps(), ["image ls", "image ls"]);

        setup.image().await.expect("an image");
        let pinned = PHP.source();
        assert_eq!(
            setup.changes(),
            [
                format!("pull -q {pinned}"),
                format!("run {pinned}"),
                "exec php-out.sh".into(),
                format!("image rm {pinned}"),
                format!("run {}", Part::Base.name()),
                "exec -i php-in.sh".into(),
                format!("commit {}", PHP.name()),
                NAMELESS.into(),
            ]
        );
    });
}

#[test]
fn an_engine_that_cannot_list_its_images_does_not_answer() {
    test(|| async {
        let setup = Setup::new();
        setup.fake.answer("image-ls", "echo gone >&2; exit 1");
        let detail = Shown::text("gone");
        let error = Error::NotRunning {
            engine: Kind::Docker,
            detail,
        };
        let missing = setup.engine.missing(Php::V7_4).await;
        assert_eq!(missing, Err(error.clone()));
        assert_eq!(setup.image().await, Err(error));
        assert_eq!(setup.steps(), ["image ls", "image ls"]);
    });
}

#[test]
fn an_engine_that_hangs_is_given_up() {
    test(|| async {
        let setup = Setup::new();
        setup.fake.answer("image-ls", "exec sleep 60");
        let asked = during(setup.engine.missing(Php::V7_4), async {
            setup.fake.called(1).await;
            jump(Duration::from_secs(30));
        });
        let error = asked.await.expect_err("no answer").to_string();
        assert!(error.contains("no answer within 30 s"), "{error}");
    });
}

#[test]
fn a_container_that_does_not_start_after_a_download_is_tried_once_more() {
    test(|| async {
        // Another apvm's clean-up came in between
        let gone = "echo 'docker: Error response from daemon: No such image: php' >&2; exit 125";
        for (failures, made) in [(1, true), (2, false)] {
            let setup = Setup::new();
            setup.has(Part::Base);
            for n in 1..=failures {
                setup.fake.answer(&format!("run.{n}"), gone);
            }
            let result = setup.image().await;
            let pinned = PHP.source();
            let twice = [format!("pull -q {pinned}"), format!("run {pinned}")];
            assert_eq!(setup.changes()[..4], [twice.clone(), twice].concat());
            let pulls = setup
                .steps()
                .iter()
                .filter(|s| s.starts_with("pull"))
                .count();
            assert_eq!((result.is_ok(), pulls), (made, 2));
            if let Err(error) = result {
                let (php, detail, cause) = parts(error);
                assert_eq!((php, cause), (Php::V7_4, ImageCause::Other));
                assert!(detail.ends_with("No such image: php"), "{detail}");
            }
            assert_eq!(setup.lines("pulled"), Vec::<String>::new());
        }
    });
}

#[test]
fn a_download_that_fails_is_not_tried_again() {
    test(|| async {
        let setup = Setup::new();
        let limit = "echo 'toomanyrequests: You have reached your unauthenticated pull rate limit.' >&2; exit 1";
        setup.fake.answer("pull", limit);
        let (php, detail, cause) = parts(setup.image().await.expect_err("no image"));
        assert_eq!((php, cause), (Php::V7_4, ImageCause::DownloadLimit));
        assert!(detail.starts_with("toomanyrequests"), "{detail}");
        assert_eq!(
            setup.changes(),
            [format!("pull -q {ALPINE}"), NAMELESS.to_string()]
        );
    });
}

#[test]
fn whatever_step_fails_its_container_ends_and_the_download_goes() {
    test(|| async {
        for (call, committed) in [
            ("exec.1", 0),
            ("exec.2", 0),
            ("commit.1", 0),
            ("exec.3", 1),
            ("exec.4", 1),
            ("commit.2", 1),
        ] {
            let setup = Setup::new();
            setup.fake.answer(call, "echo \"no $1\" >&2; exit 7");
            let (php, detail, cause) = parts(setup.image().await.expect_err("no image"));
            assert_eq!((php, cause), (Php::V7_4, ImageCause::Other), "{call}");
            let name = call.split('.').next().expect("its name");
            assert_eq!(detail, format!("no {name}"));
            // The fake refuses to remove an image while a container runs
            assert!(!setup.file("running").exists(), "{call}");
            assert_eq!(setup.lines("pulled"), Vec::<String>::new(), "{call}");
            assert_eq!(setup.lines("images").len(), committed, "{call}");
            assert!(setup.changes().contains(&NAMELESS.to_string()), "{call}");
        }
    });
}

#[test]
fn a_php_without_an_end_is_not_taken() {
    test(|| async {
        let setup = Setup::new();
        setup.has(Part::Base);
        setup.fake.answer("exec", "exec cat /dev/zero");
        let making = Making::new(&setup.engine, Php::V7_4);
        let held = making.start("img", true).await.expect("a container");
        let error = making.take_php(&held, 1_000_000).await;
        let (_, detail, cause) = parts(error.expect_err("too large"));
        assert_eq!(cause, ImageCause::Other);
        assert_eq!(
            detail,
            "on this machine: the program printed more than 1000000 bytes"
        );
    });
}

#[test]
fn an_image_another_apvm_made_meanwhile_is_taken() {
    test(|| async {
        let setup = Setup::new();
        // The other one is done with the base while this one works on it
        let done = format!(
            "echo {} >\"$state/images\"; echo '{DONE}' >&2",
            Part::Base.name()
        );
        setup.fake.answer("exec.2", &done);
        setup.image().await.expect("an image");
        let commits = setup.changes();
        let commits: Vec<_> = commits.iter().filter(|s| s.starts_with("commit")).collect();
        assert_eq!(commits, [&format!("commit {}", PHP.name())]);
    });
}

/// Docker's program takes the exit status of a command that still runs for 0.
/// What such a script left must not become an image that all later builds use.
#[test]
fn a_script_that_was_cut_off_makes_no_image() {
    // `env`, then each script; the third one, that takes PHP, has the tar on stdout
    for (exec, script, made) in [
        ("exec.1", ":", 0),
        ("exec.2", ":", 0),
        ("exec.2", "echo 'apvm: done'; echo 'OK: 9 MiB' >&2", 0),
        ("exec.3", "echo half; echo 'apvm: do' >&2", 1),
        // The last word came, the end of the tar did not: another stream
        (
            "exec.3",
            "echo half; echo 'apvm: 6 bytes' >&2; echo 'apvm: done' >&2",
            1,
        ),
        ("exec.3", "echo whole; echo 'apvm: done' >&2", 1),
        ("exec.4", "cat >/dev/null", 1),
    ] {
        test(move || async move {
            let setup = Setup::new();
            setup.fake.answer(exec, script);
            let (_, detail, cause) = parts(setup.image().await.expect_err("cut off"));
            assert_eq!(
                (detail.as_str(), cause),
                (CUT_OFF, ImageCause::Other),
                "{exec}"
            );
            assert_eq!(setup.lines("images").len(), made, "{exec} {script}");
        });
    }
}

#[test]
fn a_commit_that_loses_against_another_apvms_is_no_failure() {
    test(|| async {
        let setup = Setup::new();
        let lost =
            r#"for name; do :; done; echo "$name" >>"$state/images"; fail "already exists" 1"#;
        setup.fake.answer("commit", lost);
        setup.image().await.expect("an image");
        assert_eq!(setup.lines("images"), [Part::Base.name(), PHP.name()]);
    });
}

#[test]
fn an_image_that_somebody_removed_at_once_is_a_failure() {
    test(|| async {
        for commit in ["commit.1", "commit.2"] {
            let setup = Setup::new();
            setup.fake.answer(commit, ":");
            let (_, said, cause) = parts(setup.image().await.expect_err("no image"));
            assert_eq!(said, "the image was removed by somebody else at once");
            assert_eq!(cause, ImageCause::Other);
        }
    });
}

/// A Podman on this machine whose images are on a full disk (`/proc` has no
/// free byte) as often as told, and then on another machine.
///
/// # Arguments
///
/// * `times` - How often
#[cfg(target_os = "linux")]
fn with_full_disk(times: usize) -> Setup {
    let setup = Setup::of(Kind::Podman);
    setup.fake.answer("info", "echo true");
    let system = rustix::system::uname();
    let host = system.nodename().to_string_lossy();
    for n in 1..=times {
        let full = format!("printf 'false\\n{host}\\n/proc\\n'");
        setup.fake.answer(&format!("info.{n}"), &full);
    }
    setup
}

/// [`Setup::changes`] with `info` without its format.
#[cfg(target_os = "linux")]
fn changes_and_info(setup: &Setup) -> Vec<String> {
    let mut steps = setup.changes();
    for step in &mut steps {
        if step.starts_with("info ") {
            "info".clone_into(step);
        }
    }
    steps
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_is_told_before_anything_is_downloaded() {
    test(|| async {
        let setup = with_full_disk(2);
        let error = setup.image().await.expect_err("no room");
        assert_eq!(error.reason(), "diskFull");
        assert!(error.to_string().contains("(/proc)"), "{error}");
        // Told only after apvm's own leftovers went
        let steps = ["info", NAMELESS, NAMELESS, "info"];
        assert_eq!(changes_and_info(&setup), steps);

        // Nor is anybody told what it would cost
        let setup = with_full_disk(2);
        let missing = setup.engine.missing(Php::V7_4).await;
        assert_eq!(missing.expect_err("no room").reason(), "diskFull");
        assert_eq!(changes_and_info(&setup), steps);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn what_apvm_left_behind_is_no_reason_to_refuse() {
    test(|| async {
        let setup = with_full_disk(1);
        let old = "localhost/apvm-build:aaaaaaaaaaaa-base";
        std::fs::write(setup.file("pulled"), PHP.source() + "\n").expect("written");
        std::fs::write(setup.file("images"), format!("{old}\n")).expect("written");
        setup.image().await.expect("an image");
        let steps = [
            "info".to_string(),
            NAMELESS.into(),
            format!("image rm {}", PHP.source()),
            NAMELESS.into(),
            format!("image rm {old}"),
            "info".into(),
            format!("pull -q {ALPINE}"),
        ];
        assert_eq!(changes_and_info(&setup)[..steps.len()], steps);
    });
}

/// A proxy as an engine gives it; the password is no real one.
const PROXY: &str = "http://qa:fakesecret1@proxy.example.test:3128";

#[test]
fn a_proxy_gets_into_no_image_and_no_argument() {
    test(|| async {
        let setup = Setup::new();
        let env = format!("PATH=/bin\nhttps_proxy={PROXY}\nHTTP_PROXY=\n");
        std::fs::write(setup.file("env"), env).expect("written");
        setup.image().await.expect("an image");
        let calls = setup.fake.calls();
        let mut args = calls.iter().flatten();
        assert!(!args.any(|arg| arg.contains("fakesecret1")));

        // The container that was asked becomes no image
        let alpines = format!("run {ALPINE}");
        let steps = [&alpines, "exec env", &alpines, "exec base.sh"];
        assert_eq!(setup.steps()[2..6], steps);
        let empty = "https_proxy=".to_string();
        assert!(!calls[2].contains(&empty) && calls[4].contains(&empty));
        let name = &calls[4][6];
        let script = format!("export https_proxy=\"$APVM_PROXY_3\"\n{BASE}");
        let exec = ["exec", "--env", "APVM_PROXY_3", name, "sh", "-c", &script];
        assert_eq!(calls[5], exec);
        assert_eq!(calls[7], recipe::commit(Kind::Docker, name, Part::Base));
        let passed = format!("APVM_PROXY_3={PROXY}");
        assert!(setup.fake.env(6).lines().any(|line| line == passed));

        // Nor does the one that becomes the image with PHP have it
        let last = calls.iter().rfind(|call| call[0] == "run").expect("a run");
        assert!(last.contains(&empty));
    });
}

#[test]
fn a_second_container_that_does_not_start_leaves_nothing() {
    test(|| async {
        let setup = Setup::new();
        let env = format!("http_proxy={PROXY}\n");
        std::fs::write(setup.file("env"), env).expect("written");
        setup.fake.answer("run.2", "echo refused >&2; exit 125");
        let (_, detail, _) = parts(setup.image().await.expect_err("no image"));
        assert_eq!(detail, "refused");
        assert!(!setup.file("running").exists());
        assert_eq!(setup.lines("pulled"), Vec::<String>::new());
    });
}

#[test]
fn a_clean_up_that_fails_or_hangs_fails_no_build() {
    test(|| async {
        let setup = Setup::new();
        setup.fake.answer("image-ls.6", "exit 1");
        setup.fake.answer("image-rm", "echo in use >&2; exit 1");
        assert!(setup.image().await.is_ok());
        assert!(setup.steps().contains(&NAMELESS.to_string()));

        let setup = Setup::new();
        setup.has(Part::Base);
        // Missing? Made by another one? Made? Then the clean-up
        setup.fake.answer("image-ls.4", "exec sleep 60");
        let clean_up = 12;
        let made = during(setup.image(), async {
            setup.fake.called(clean_up).await;
            jump(Duration::from_secs(60));
        });
        assert!(made.await.is_ok());
        assert_eq!(setup.steps()[clean_up - 1], NAMELESS);
        // One more may have begun before the minute was over
        assert!(setup.steps().len() <= clean_up + 1, "{:?}", setup.steps());
    });
}

#[test]
fn an_image_whose_name_another_apvm_took_goes_at_once() {
    test(|| async {
        let setup = Setup::new();
        // Both of this apvm's lose their names, and the engine answers so
        for (commit, id) in [("commit.1", "sha256:aa"), ("commit.2", "sha256:bb")] {
            let script = format!(
                "for name; do :; done; echo \"$name\" >>\"$state/images\"
                echo {id} >>\"$state/pulled\"; echo; echo {id}"
            );
            setup.fake.answer(commit, &script);
        }
        let untagged = r#"grep -qxF "$5" "$state/pulled""#;
        setup.fake.answer("image-inspect", untagged);
        setup.image().await.expect("an image");
        let changes = setup.changes();
        let at = changes.iter().position(|step| step == "image rm sha256:bb");
        let at = at.expect("the image with PHP goes");
        assert_eq!(changes[at + 1], "image rm sha256:aa");
        assert_eq!(setup.lines("pulled"), Vec::<String>::new());
    });
}

#[test]
fn images_that_lost_their_name_go_one_by_one() {
    test(|| async {
        let setup = Setup::new();
        std::fs::write(setup.file("nameless"), "sha256:aa\nsha256:bb\n").expect("written");
        setup.fake.answer("image-rm.1", "echo in use >&2; exit 1");
        tidy::tidy(&setup.engine, &[]).await;
        // Not one that is just being committed
        let list = "image ls -q --no-trunc --filter label=dev.apvm.image --filter until=600s --filter dangling=true";
        assert_eq!(setup.fake.calls()[0].join(" "), list);
        let removed = [NAMELESS, "image rm sha256:aa", "image rm sha256:bb"];
        assert_eq!(setup.changes(), removed);
        // So it takes a later clean-up, also when no image is made any more
        setup.engine.remove_old_images().await;
        assert_eq!(setup.changes(), [removed, removed].concat());
    });
}

/// Only the length of its history tells an image that was built on apvm's, so
/// one of another length, or of an unknown one, stays.
#[test]
fn an_image_without_a_name_with_another_history_stays() {
    test(|| async {
        let steps = |count| "echo apvm-step x;".repeat(count);
        for (history, goes) in [
            (steps(4), true),
            (format!("echo a wrapper; {}", steps(4)), true),
            (steps(5), false),
            (steps(3), false),
            ("exit 1".to_string(), false),
        ] {
            let setup = Setup::new();
            std::fs::write(setup.file("nameless"), "sha256:aa\n").expect("written");
            setup.fake.answer("image-history", &history);
            tidy::tidy(&setup.engine, &[]).await;
            let removed = [NAMELESS, "image rm sha256:aa"];
            assert_eq!(
                setup.changes(),
                removed[..1 + usize::from(goes)],
                "{history}"
            );
        }
    });
}

/// `docker commit` of a container of apvm's, without a name.
#[test]
fn a_copy_of_a_container_without_a_name_is_the_users() {
    test(|| async {
        let setup = Setup::new();
        std::fs::write(setup.file("nameless"), "sha256:aa\nsha256:bb\n").expect("written");
        std::fs::write(setup.file("copies"), "sha256:aa\n").expect("written");
        tidy::tidy(&setup.engine, &[]).await;
        assert_eq!(setup.changes(), [NAMELESS, "image rm sha256:bb"]);
        let whose = r#"image inspect --format {{.ID}} {{len .RepoTags}} {{len .RepoDigests}} {{index .Config.Labels "dev.apvm.history"}} [{{index .Config.Labels "dev.apvm.container"}}] sha256:aa sha256:bb"#;
        assert_eq!(setup.fake.calls()[1].join(" "), whose);
        let history = "image history --format apvm-step {{.ID}} sha256:bb";
        assert_eq!(setup.fake.calls()[2].join(" "), history);
        // Not known which are copies: none goes
        setup.fake.answer("image-inspect", "exit 1");
        tidy::tidy(&setup.engine, &[]).await;
        assert_eq!(setup.changes().last().map(String::as_str), Some(NAMELESS));
    });
}

#[test]
fn given_up_at_a_script_the_container_ends() {
    test(|| async {
        let setup = Setup::new();
        // The engine's daemon sees the end of stdin, outside of what apvm kills
        let daemon = r#"sh -c '(cat >/dev/null; echo let go >"$0") <&3 3<&- >/dev/null 2>&1 &' "$state/ended" 3<&0
            hold up"#;
        setup.fake.answer("run", daemon);
        setup.fake.answer("exec", "exec sleep 60");
        tokio::select! {
            made = setup.image() => panic!("it was made: {made:?}"),
            // ls, pull, run, exec
            () = setup.fake.called(4) => {}
        }
        while setup.lines("ended") != ["let go"] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(setup.steps().len(), 4);
    });
}

#[test]
fn a_download_or_a_commit_that_was_given_up_goes_on() {
    test(|| async {
        // ls, pull, run, exec, exec, ls, commit
        for (call, number) in [("pull", 2), ("commit", 7)] {
            let setup = Setup::new();
            let slow =
                "until [ -e \"$state/go\" ]; do sleep 0.01; done; echo done >\"$state/done\"";
            setup.fake.answer(call, slow);
            let scope = apvm_process::ProcessScope::new();
            tokio::select! {
                made = scope.run(setup.image()) => panic!("it was made: {made:?}"),
                () = setup.fake.called(number) => {}
            }
            // As at `process.exit()` in Node.js
            scope.kill_all();
            std::fs::write(setup.file("go"), "").expect("written");
            while setup.lines("done") != ["done"] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(setup.steps().len(), number, "{call}");
        }
    });
}

#[test]
fn a_download_goes_on_when_the_runtime_ends() {
    must_end(|| {
        let setup = Setup::new();
        setup
            .fake
            .answer("pull", "sleep 1; echo done >\"$state/done\"");
        runtime().block_on(async {
            tokio::select! {
                made = setup.image() => panic!("it was made: {made:?}"),
                () = setup.fake.called(2) => {}
            }
        });
        // Dropping the runtime waited for it
        assert_eq!(setup.lines("done"), ["done"]);
    });
}

#[test]
fn only_pinned_images_without_a_tag_are_removed() {
    test(|| async {
        for (tags, removed) in [
            // Docker 29, Podman, `null`
            ("echo \"$5\"", true),
            ("echo", true),
            (":", true),
            // The user's
            ("echo \"$5\"; echo alpine:3.23", false),
            ("echo docker.io/library/php:7.4-cli-alpine", false),
            // Not there
            ("exit 1", false),
        ] {
            let setup = Setup::new();
            setup.fake.answer("image-inspect", tags);
            tidy::tidy(&setup.engine, &[]).await;
            let mut expected = vec![NAMELESS.to_string()];
            if removed {
                expected.extend(recipe::sources().map(|source| format!("image rm {source}")));
            }
            assert_eq!(setup.changes(), expected, "{tags}");
        }
    });
}

/// Names of images of two other recipes, as the engine lists them, with one
/// of this one.
fn old_images() -> String {
    let name = |tag: &str| format!("localhost/apvm-build:{tag}");
    [
        name("aaaaaaaaaaaa-base"),
        name("bbbbbbbbbbbb-base"),
        PHP.name(),
        name("aaaaaaaaaaaa-php7.4"),
        name("bbbbbbbbbbbb-php8.4"),
    ]
    .join("\n")
}

#[test]
fn old_images_go_the_base_last() {
    test(|| async {
        let setup = Setup::new();
        std::fs::write(setup.file("images"), old_images()).expect("written");
        setup.engine.remove_old_images().await;
        let list = "image ls --filter label=dev.apvm.image --filter until=86400s \
                    --format {{.Repository}}:{{.Tag}}";
        let calls = setup.fake.calls();
        assert_eq!(setup.steps()[0], NAMELESS);
        assert_eq!(calls[1].join(" "), list);
        let removed: Vec<_> = calls[2..].iter().map(|call| call.join(" ")).collect();
        assert_eq!(
            removed,
            [
                "image rm localhost/apvm-build:aaaaaaaaaaaa-php7.4",
                "image rm localhost/apvm-build:bbbbbbbbbbbb-php8.4",
                "image rm localhost/apvm-build:aaaaaaaaaaaa-base",
                "image rm localhost/apvm-build:bbbbbbbbbbbb-base",
            ]
        );
    });
}

#[test]
fn an_old_image_in_use_stays_with_its_base() {
    test(|| async {
        let setup = Setup::new();
        std::fs::write(setup.file("images"), old_images()).expect("written");
        let in_use = r#"case $3 in *:aaaaaaaaaaaa-php*) fail "in use" 1 ;; esac"#;
        setup.fake.answer("image-rm", in_use);
        setup.engine.remove_old_images().await;
        let removed = setup.changes();
        assert_eq!(removed.len(), 1 + 3, "{removed:?}");
        assert!(
            !removed
                .iter()
                .any(|step| step.ends_with("aaaaaaaaaaaa-base"))
        );
    });
}

#[test]
fn old_images_that_cannot_be_listed_stay() {
    test(|| async {
        let setup = Setup::new();
        let refused = "echo \"$state/images\"; echo invalid filter >&2; exit 1";
        setup.fake.answer("image-ls", refused);
        setup.engine.remove_old_images().await;
        assert_eq!(setup.steps(), [NAMELESS, "image ls"]);
    });
}

#[test]
fn podman_is_asked_the_same_with_its_own_options() {
    test(|| async {
        let setup = Setup::of(Kind::Podman);
        setup.has(Part::Base);
        setup.image().await.expect("an image");
        let calls = setup.fake.calls();
        // Where its images are; it does not tell, so nothing is checked. Only
        // on Linux can they be on this machine
        let asked = calls.iter().any(|call| call[0] == "info");
        assert_eq!(asked, cfg!(target_os = "linux"));
        let run = calls.iter().find(|call| call[0] == "run").expect("a run");
        assert!(run.contains(&"--unsetenv-all".to_string()));
        assert!(run.contains(&"--env-host=false".to_string()));
    });
}

#[test]
fn it_can_be_awaited_on_any_thread() {
    fn check<T: Send>(_: T) {}
    let setup = Setup::new();
    check(setup.engine.missing(Php::V7_4));
    check(setup.engine.image(Php::V7_4));
    check(setup.engine.remove_old_images());
}

#[test]
fn a_failure_of_this_machine_is_not_the_engines_full_disk() {
    let setup = Setup::new();
    let making = Making::new(&setup.engine, Php::V8_1);
    let full = std::io::Error::other("No space left on device");
    let (php, detail, cause) = parts(making.failed_here(&full));
    assert_eq!((php, cause), (Php::V8_1, ImageCause::Other));
    assert_eq!(detail, "on this machine: No space left on device");
}

#[test]
fn the_cause_of_a_failure_is_found_in_real_messages() {
    use ImageCause::{Certificate, Disk, Network, Other};
    for (said, cause) in [
        // A server's limit, but not Docker Hub's
        ("curl: (22) The requested URL returned error: 429", Other),
        (
            "write /var/lib/docker/tmp/x: no space left on device: x509",
            Disk,
        ),
        (
            "ERROR: patchelf-0.18.0-r3: failed to extract usr/bin/patchelf: No space left on device",
            Disk,
        ),
        (
            "Error response from daemon: failed to resolve reference \"docker.io/library/alpine:3\": failed to do request: Head \"https://registry-1.docker.io/v2/library/alpine/manifests/3\": tls: failed to verify certificate: x509: certificate signed by unknown authority",
            Certificate,
        ),
        (
            "WARNING: fetching https://dl-cdn.alpinelinux.org/alpine/v3.23/main/aarch64/APKINDEX.tar.gz: TLS: server certificate not trusted",
            Certificate,
        ),
        (
            "281472865467464:error:1416F086:SSL routines:tls_process_server_certificate:certificate verify failed:ssl/statem/statem_clnt.c:1919:\nWARNING: Ignoring https://dl-cdn.alpinelinux.org/alpine/v3.16/main: Permission denied",
            Certificate,
        ),
        (
            "curl: (60) SSL: certificate subject name 'proxy.example.test' does not match target hostname 'getcomposer.org'",
            Certificate,
        ),
        // Offline: the name of a package is not about certificates
        (
            "WARNING: fetching https://dl-cdn.alpinelinux.org/alpine/v3.23/main/aarch64/APKINDEX.tar.gz: DNS: transient error (try again later)\nERROR: unable to select packages:\n  ca-certificates (no such package):\n    required by: world[ca-certificates]",
            Network,
        ),
        (
            "WARNING: Ignoring https://dl-cdn.alpinelinux.org/alpine/v3.16/main: temporary error (try again later)",
            Network,
        ),
        (
            "WARNING: Ignoring https://dl-cdn.alpinelinux.org/alpine/v3.16/main: could not connect to server (check repositories file)",
            Network,
        ),
        (
            "WARNING: fetching https://dl-cdn.alpinelinux.org/alpine/v3.23/main/aarch64/APKINDEX.tar.gz: Connection refused",
            Network,
        ),
        (
            "failed to resolve reference: failed to do request: Head \"https://registry-1.docker.io/v2/\": dial tcp: lookup registry-1.docker.io on 127.0.0.53:53: no such host",
            Network,
        ),
        (
            "Error: initializing source docker://alpine: pinging container registry registry-1.docker.io: Get \"https://registry-1.docker.io/v2/\": dial tcp 192.0.2.1:443: i/o timeout",
            Network,
        ),
        // Docker's older store
        (
            "Error response from daemon: Get \"https://registry-1.docker.io/v2/\": net/http: request canceled while waiting for connection (Client.Timeout exceeded while awaiting headers)",
            Network,
        ),
        (
            "Error response from daemon: Get \"https://registry-1.docker.io/v2/\": net/http: TLS handshake timeout",
            Network,
        ),
        (
            "Error response from daemon: Get \"https://registry-1.docker.io/v2/\": context deadline exceeded",
            Network,
        ),
        ("curl: (6) Could not resolve host: getcomposer.org", Network),
        (
            "curl: (7) Failed to connect to getcomposer.org:443 after 0 ms: Could not connect to server",
            Network,
        ),
        (
            "curl: (28) Connection timed out after 1000 milliseconds",
            Network,
        ),
        (
            "/usr/local/bin/composer: FAILED\nsha256sum: WARNING: 1 of 1 computed checksums did NOT match",
            Other,
        ),
        ("", Other),
    ] {
        assert_eq!(cause_of(said), cause, "{said}");
    }
}

#[test]
fn docker_hubs_limit_is_found_in_real_messages() {
    for (said, limited) in [
        // As Docker and Podman pass it on
        (
            "Error response from daemon: error from registry: You have reached your unauthenticated pull rate limit. https://www.docker.com/increase-rate-limit",
            true,
        ),
        (
            "Error response from daemon: toomanyrequests: You have reached your unauthenticated pull limit",
            true,
        ),
        (
            "failed to copy: httpReadSeeker: failed open: unexpected status code https://registry-1.docker.io/v2/library/php/manifests/sha256:0d67: 429 Too Many Requests",
            true,
        ),
        // Digits of a digest are no status
        (
            "manifest for docker.io/library/alpine@sha256:469c429a not found: 4290, a429",
            false,
        ),
        ("dial tcp: no such host", false),
        ("", false),
    ] {
        assert_eq!(is_limited(said), limited, "{said}");
    }
}

#[test]
fn only_a_download_from_docker_hub_hits_its_limit() {
    test(|| async {
        let limit = "echo 'curl: (22) The requested URL returned error: 429' >&2; exit 22";
        for (call, expected) in [
            ("pull", ImageCause::DownloadLimit),
            ("exec.2", ImageCause::Other),
        ] {
            let setup = Setup::new();
            setup.fake.answer(call, limit);
            let (_, _, cause) = parts(setup.image().await.expect_err("no image"));
            assert_eq!(cause, expected, "{call}");
        }
    });
}

#[test]
fn a_cause_before_the_shown_part_of_a_message_counts() {
    let setup = Setup::new();
    let making = Making::new(&setup.engine, Php::V7_4);
    let stderr = format!("no space left on device\n{}", "x".repeat(5_000));
    let failed = |stdout: &str, stderr: &str| Output {
        status: std::os::unix::process::ExitStatusExt::from_raw(256),
        stdout: stdout.into(),
        stderr: stderr.into(),
    };
    let error = making.succeeded(&failed("", &stderr)).expect_err("failed");
    let (_, detail, cause) = parts(error);
    assert_eq!((detail.len(), cause), (2_000, ImageCause::Disk));
    // Only on stdout
    let error = making
        .succeeded(&failed("Connection refused", ""))
        .expect_err("failed");
    let (_, detail, cause) = parts(error);
    assert_eq!(
        (detail.as_str(), cause),
        ("Connection refused", ImageCause::Network)
    );
}

//! Builds in a container, with a fake engine whose `exec` runs on this machine
//! in a folder that stands for `/work`. Each runs in a process of its own
//! ([`in_child`]), as the engine is looked for on `PATH`.

use std::io::Write;
use std::sync::Mutex;

use apvm_container::Presence;
use apvm_container::test_support::{FakeEngine, PODMAN_MOUNTS, recipe_hash};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

use super::*;
use crate::build::plugins::{
    BackWPupBuilder, BuildArtifact, BuildVariant, ImagifyBuilder, PrivateLibrary, ToolDependency,
    VersionOverride, WpRocketBuilder,
};
use crate::build::progress::{ClosureReporter, ProgressReporter};
use crate::build::stand_ins::{StandIns, in_child, in_child_with};
use crate::commands::Advisor;
use crate::commands::checked_out::{CheckedOut, Delivery, Place, build_checked_out};
use crate::deploy::error_code;
use crate::git::BuildWorkspace;
use crate::git::testutil::git;
use crate::process::test_support::{
    assert_all_gone, during, jump, lines, lines_written, must_end, recorded_pids, runtime,
};

pub(crate) mod private_libraries;

/// The date of the commits.
const DATE: &str = "2026-01-02T03:04:05";

/// A `composer.lock` without any package: enough for a plugin with private
/// libraries.
pub(crate) const LOCK: &str = r#"{"packages":[]}"#;

const HOUR: Duration = Duration::from_secs(3600);

/// The label of every container: in the `run` of a build's.
const KEEPER: &str = "keeper";

/// Answers a listing of images: all of them if the file `complete` is there,
/// else those that were committed. `HASH` stands for that of the recipe.
const IMAGES: &str = r#"
only_label dev.apvm.image "$@" || exit 0
case "$*" in *dangling*) exit 0 ;; *until=*) cat "$state/old" 2>/dev/null || :; exit 0 ;; esac
if [ -e "$state/complete" ]; then
	for tag in base php7.4 php8.0 php8.1; do echo "localhost/apvm-build:HASH-$tag"; done
fi
cat "$state/images" 2>/dev/null || :"#;

/// `exec`: in a container that becomes an image nothing happens; in one of a
/// build the command runs here, with `/work` a folder of the fake's. The
/// question for a container's mounts is answered from the file `mounts`.
const EXEC: &str = r##"
for last; do :; done
case "$*" in *" apvm-image-"*)
	if [ "$2" = -i ]; then cat >/dev/null; elif [ "$last" != env ]; then echo php; echo 'apvm: 4 bytes' >&2; else echo PATH=/bin; fi
	echo 'apvm: done' >&2
	exit 0 ;;
*mountinfo*) cat "$state/mounts"; printf 'apvm: done'; exit 113 ;;
esac
work=$state/work
here() { printf '%s' "$1" | sed "s#/work#$work#g"; }
until [ "$1" = sh ]; do
	if [ "$1" = -e ]; then export "$(here "$2")"; shift; fi
	shift
done
left=$#
while [ "$left" -gt 0 ]; do
	set -- "$@" "$(here "$1")"
	shift
	left=$((left - 1))
done
cd /
case "$*" in *" sh find "*)
	code=0
	"$@" >"$CALL/found" || code=$?
	found=$(tr '\000' '\n' <"$CALL/found" | sed "s#$work#/work#")
	printf '%s' "$found" | tr '\n' '\000'
	exit "$code" ;;
esac
exec "$@""##;

/// A plugin whose container build is scripted. All that belongs to a build on
/// the system fails.
struct Scripted {
    /// The commands, each its own label.
    steps: Vec<&'static str>,
    /// The variants and the pattern of each one's zip, in `/work/out`.
    zips: Vec<(Option<&'static str>, &'static str)>,
    /// [`Builder::build_subdirectory`].
    subdirectory: Option<&'static str>,
    /// [`Builder::supports_container`].
    supported: bool,
    /// [`Builder::private_libraries`].
    libraries: &'static [PrivateLibrary],
}

impl Scripted {
    /// One that runs `steps` and leaves one zip.
    fn new(steps: impl Into<Vec<&'static str>>) -> Self {
        Self {
            steps: steps.into(),
            zips: vec![(None, "p-1.2.zip")],
            subdirectory: None,
            supported: true,
            libraries: &[],
        }
    }

    /// One that packs the zip of the repository.
    fn packing() -> Self {
        Self::new([PACK])
    }
}

/// Leaves the repository's zip where [`Scripted::new`] says.
const PACK: &str = "mkdir ../out && cp made.zip ../out/p-1.2.zip";

/// The error of what must not be called.
fn never<T>() -> Result<T> {
    Err(Error::Build("a hook ran".into()))
}

impl Builder for Scripted {
    fn main_file(&self) -> Option<&'static str> {
        Some("p.php")
    }
    fn plugin_slug(&self, _: Option<&str>) -> Option<&'static str> {
        Some("p")
    }
    fn apply_version_override(&self, dir: &Path, version: &str) -> Result<Option<VersionOverride>> {
        std::fs::write(dir.join("version"), version)?;
        Ok(None)
    }
    fn tool_dependencies(&self) -> Vec<ToolDependency> {
        vec![ToolDependency::required("apvm-no-such-tool")]
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![BuildStep::new("system", "exit 9")]
    }
    fn pre_build_hook(
        &self,
        _: &BuildContext,
        _: &str,
        _: &[&str],
        _: &dyn ProgressReporter,
    ) -> Result<()> {
        never()
    }
    fn build_hook(
        &self,
        _: &BuildContext,
        _: &str,
        _: &[&str],
        _: &dyn ProgressReporter,
    ) -> Result<()> {
        never()
    }
    fn post_build_hook(
        &self,
        _: &BuildContext,
        _: &str,
        _: &[&str],
        _: &dyn ProgressReporter,
    ) -> Result<()> {
        never()
    }
    fn variants(&self) -> Vec<BuildVariant> {
        let ids = self.zips.iter().filter_map(|(id, _)| *id);
        let variant = |id| BuildVariant {
            id,
            name: id,
            description: id,
        };
        ids.map(variant).collect()
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        vec![BuildStep::new("system", "exit 9")]
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        never()
    }
    fn build_subdirectory(&self) -> Option<&'static str> {
        self.subdirectory
    }
    fn supports_container(&self) -> bool {
        self.supported
    }
    fn private_libraries(&self) -> &'static [PrivateLibrary] {
        self.libraries
    }
    fn container_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        let step = |command: &&'static str| BuildStep::new(*command, *command);
        self.steps.iter().map(step).collect()
    }
    fn container_artifacts(
        &self,
        context: &BuildContext,
        _: &str,
        variants: &[&str],
    ) -> Vec<ContainerArtifact> {
        let is_wanted = |id: &Option<&str>| id.is_none_or(|id| variants.contains(&id));
        let zips = self.zips.iter().filter(|(id, _)| is_wanted(id));
        zips.map(|(id, glob)| ContainerArtifact {
            variant_id: id.map(String::from),
            dir: format!("{}/out", context.workspace_dir().display()),
            glob: (*glob).to_string(),
        })
        .collect()
    }
}

/// A zip with these files.
pub(crate) fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The main file of a plugin, with a line among its headers.
pub(crate) fn main_file(header: &str) -> String {
    format!("<?php\n/*\nPlugin Name: P\n{header}\n*/\n")
}

/// The zip a build of the plugin makes.
fn good_zip() -> Vec<u8> {
    zip_of(&[("p/p.php", &main_file("Version: 1.2"))])
}

/// A Docker that has all images and runs steps here, and its folder: there
/// `work` stands for `/work`, and without `complete` it has no image.
pub(crate) fn working_docker(tools: &StandIns) -> (FakeEngine, PathBuf) {
    working_engine(tools, Kind::Docker)
}

/// The same for either engine. A Podman has no settings of its own, until lines
/// are added to `mounts`.
pub(crate) fn working_engine(tools: &StandIns, kind: Kind) -> (FakeEngine, PathBuf) {
    let engine = FakeEngine::install(tools.dir(), kind.name());
    let state = tools.dir().join(format!("{kind}.d"));
    std::fs::write(state.join("complete"), "").unwrap();
    std::fs::write(state.join("mounts"), PODMAN_MOUNTS).unwrap();
    engine.answer("image-ls", &IMAGES.replace("HASH", &recipe_hash()));
    engine.answer("exec", EXEC);
    engine.answer(
        "run",
        r#"case "$*" in *keeper*) hold ready ;; *) hold up ;; esac"#,
    );
    engine.answer("pull", ":");
    engine.answer(
        "commit",
        r#"for n; do :; done; echo "$n" >>"$state/images""#,
    );
    engine.answer("image-inspect", "exit 1");
    (engine, state)
}

/// A checkout, an engine, and what a build reports.
struct Setup {
    /// The build's workspace, with a committed plugin for PHP 7.4 in `repo`.
    workspace: BuildWorkspace,
    /// A Docker that has all images.
    docker: FakeEngine,
    /// Its folder.
    state: PathBuf,
    /// Has something to tell, but not of a build in a container.
    advisor: Advisor,
    /// Where zips are delivered.
    out: TempDir,
    /// The events, in words.
    told: Mutex<Vec<String>>,
}

impl Setup {
    /// A healthy one.
    fn new(tools: &StandIns) -> Self {
        let (docker, state) = working_docker(tools);
        let workspace = BuildWorkspace::with_repo_name("t", "/src", "repo", None).unwrap();
        std::fs::create_dir(workspace.repo_path()).unwrap();
        let setup = Self {
            workspace,
            advisor: Advisor::knowing(Presence::Usable(Kind::Docker)),
            docker,
            state,
            out: TempDir::new().unwrap(),
            told: Mutex::default(),
        };
        setup.write("p.php", main_file("Requires PHP: 7.4"));
        setup.write("made.zip", good_zip());
        setup.write("composer.lock", LOCK);
        let repo = setup.workspace.repo_path();
        git(&repo, &["init", "--quiet", "--initial-branch=main"], DATE);
        git(&repo, &["add", "."], DATE);
        git(&repo, &["commit", "-qm", "c"], DATE);
        setup
    }

    /// Changes a file of the checkout.
    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.workspace.repo_path().join(name), content).unwrap();
    }

    /// The plugin's build in Docker, at version 1.2.
    fn spec<'a>(&'a self, builder: &'a dyn Builder) -> CheckedOut<'a> {
        CheckedOut {
            workspace: &self.workspace,
            builder,
            version: "1.2",
            pinned: false,
            strip_credentials: false,
            step_limit: None,
            token: None,
            advisor: Some(&self.advisor),
            place: Place::Container {
                plugin: "p",
                wanted: Some(Kind::Docker),
                limit: None,
            },
        }
    }

    /// Builds `variants` and delivers the zips.
    async fn build(
        &self,
        spec: &CheckedOut<'_>,
        variants: &[&str],
    ) -> Result<Vec<ProducedArtifact>> {
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            let word = match event {
                BuildEvent::PhaseStarted { phase, message } => format!("{phase:?}: {message}"),
                BuildEvent::PhaseCompleted { phase } => format!("{phase:?} done"),
                BuildEvent::StepStarted { step } => format!("> {} ({})", step.label, step.command),
                BuildEvent::StepCompleted { step } => format!("< {}", step.label),
                BuildEvent::ContainerImage(cost) => {
                    let calls = self.docker.calls();
                    assert!(calls.iter().all(|call| call[0] != "pull"), "{calls:?}");
                    format!("image: {cost}")
                }
                BuildEvent::Warning(text) => format!("warning: {text}"),
                BuildEvent::BuildSucceeded { artifacts } => format!("{} zips", artifacts.len()),
                other => format!("{other:?}"),
            };
            self.told.lock().unwrap().push(word);
        });
        let to = Delivery::Output(self.out.path());
        let built = build_checked_out(spec, variants, to, &reporter).await?;
        Ok(built.artifacts)
    }

    /// Builds what `builder` says, which must fail, and gives the error. Then
    /// nothing was delivered, and no container is left.
    async fn refusal(&self, builder: &Scripted) -> Error {
        let error = self.build(&self.spec(builder), &[]).await.unwrap_err();
        assert_eq!(self.delivered(), Vec::<String>::new(), "{error}");
        self.all_let_go();
        error
    }

    /// The names of the delivered files.
    fn delivered(&self) -> Vec<String> {
        let files = std::fs::read_dir(self.out.path()).unwrap();
        let name = |file: std::io::Result<std::fs::DirEntry>| file.unwrap().file_name();
        let mut names: Vec<_> = files
            .map(|file| name(file).into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The engine's calls, each in a few words.
    fn calls(&self) -> Vec<String> {
        let short = |call: Vec<String>| match call[0].as_str() {
            "run" => {
                let is_image = |arg: &&String| arg.contains("apvm-build:") || arg.contains('@');
                let image = call.iter().find(is_image).unwrap();
                let tag = image.rsplit('-').next().unwrap();
                format!("run {tag}")
            }
            "exec" if call.iter().any(|arg| arg == "-i") => "put".into(),
            "exec" if call.contains(&"find".to_string()) => "find".into(),
            "exec" if call.contains(&"cat".to_string()) => format!("cat {}", call.last().unwrap()),
            "exec" => {
                let script = call.iter().find(|arg| arg.contains("shift; ")).unwrap();
                format!("step {}", script.split("shift; ").nth(1).unwrap())
            }
            "image" => format!("image {}", call[1]),
            other => other.to_string(),
        };
        self.docker.calls().into_iter().map(short).collect()
    }

    /// Checks that the engine saw the end of every container's stdin.
    fn all_let_go(&self) {
        for (n, call) in self.docker.calls().iter().enumerate() {
            let ended = self.state.join(format!("calls/{}/ended", n + 1));
            assert!(call[0] != "run" || ended.exists(), "{call:?}");
        }
    }

    /// The path in the folder that stands for `/work`.
    fn work(&self, name: &str) -> PathBuf {
        self.state.join("work").join(name)
    }

    /// The events so far.
    fn told(&self) -> Vec<String> {
        self.told.lock().unwrap().clone()
    }
}

/// Runs the test `name` with a [`Setup`], in a process of its own; a hanging
/// one fails.
fn test(name: &str, check: impl AsyncFnOnce(Setup) + Send + 'static) {
    in_child(module_path!(), name, |tools| check_with(&tools, check));
}

/// The part of [`test`] in that process.
fn check_with(tools: &StandIns, check: impl AsyncFnOnce(Setup) + Send + 'static) {
    let setup = Setup::new(tools);
    must_end(move || runtime().block_on(async { check(setup).await }));
}

/// The error of the container that a build ended with.
fn failure(error: Error) -> Failure {
    match error {
        Error::Container { error, .. } => *error,
        other => panic!("not about the container: {other:?}"),
    }
}

#[test]
fn a_whole_build_runs_in_order_and_delivers_the_zip() {
    test(
        "a_whole_build_runs_in_order_and_delivers_the_zip",
        async |setup: Setup| {
            let builder = Scripted::new(["cat p.php > ../seen", PACK]);

            let zips = setup.build(&setup.spec(&builder), &[]).await.unwrap();

            assert_eq!(setup.delivered(), ["p-1.2.zip"]);
            let zip = &zips[0];
            assert_eq!(zip.path, setup.out.path().join("p-1.2.zip"));
            assert_eq!(std::fs::read(&zip.path).unwrap(), good_zip());
            assert_eq!(zip.size, good_zip().len() as u64);
            assert_eq!(zip.variant_id, None);
            let main = std::fs::read_to_string(setup.work("seen")).unwrap();
            assert_eq!(main, main_file("Requires PHP: 7.4"));
            assert_eq!(
                setup.told(),
                [
                    "PrepareContainer: Preparing the container (docker, PHP 7.4)",
                    "PrepareContainer done",
                    "Build: Running build commands",
                    "> cat p.php > ../seen (cat p.php > ../seen)",
                    "< cat p.php > ../seen",
                    &format!("> {PACK} ({PACK})"),
                    &format!("< {PACK}"),
                    "Build done",
                    "CollectArtifacts: Collecting build artifacts",
                    "CollectArtifacts done",
                    "1 zips",
                ]
            );
            assert_eq!(
                setup.calls(),
                [
                    "--version",
                    "context",
                    "ps",
                    "version",
                    "image ls",
                    "image ls",
                    // The old images
                    "image ls",
                    "image ls",
                    "ps",
                    "volume",
                    "run php7.4",
                    // Which limits it left out
                    "info",
                    "put",
                    "step cat p.php > ../seen",
                    &format!("step {PACK}"),
                    "find",
                    "cat /work/out/p-1.2.zip",
                    // And no more: a finished build waits for nothing
                ]
            );
            setup.all_let_go();
        },
    );
}

#[test]
fn a_missing_image_is_made_after_its_cost_was_told() {
    test(
        "a_missing_image_is_made_after_its_cost_was_told",
        async |setup: Setup| {
            std::fs::remove_file(setup.state.join("complete")).unwrap();
            let builder = Scripted::packing();

            setup.build(&setup.spec(&builder), &[]).await.unwrap();

            // That nothing was downloaded before the cost checks `build`
            let told = setup.told();
            let cost = "image: about 90 MB to download, 370 MB of disk while it is made, \
                        210 MB kept";
            assert_eq!(
                told[..5],
                [
                    "PrepareContainer: Preparing the container (docker, PHP 7.4)",
                    cost,
                    "> Making the container image (docker, PHP 7.4)",
                    "< Making the container image",
                    "PrepareContainer done",
                ]
            );
            let is_pull = |call: &Vec<String>| call[0] == "pull";
            assert_eq!(
                setup.docker.calls().iter().filter(|c| is_pull(c)).count(),
                2
            );

            setup.told.lock().unwrap().clear();
            let again = Setup {
                out: TempDir::new().unwrap(),
                ..setup
            };
            std::fs::remove_dir_all(again.work("")).unwrap();
            again.build(&again.spec(&builder), &[]).await.unwrap();
            assert!(!again.told().contains(&cost.to_string()), "told again");
        },
    );
}

#[test]
fn a_failing_step_ends_the_build_with_its_messages_made_harmless() {
    test(
        "a_failing_step_ends_the_build_with_its_messages_made_harmless",
        async |setup: Setup| {
            let step =
                r"printf 'a\tb\r\nc\rd \033]52;c;QUJD\007 fake-token-1 \033[2J\n' >&2; exit 3";
            let builder = Scripted::new([step, "touch ../after"]);
            let mut spec = setup.spec(&builder);
            spec.token = Some("fake-token-1");

            let error = setup.build(&spec, &[]).await.unwrap_err();

            assert_eq!(
                error.to_string(),
                format!(
                    "Build error: Command '{step}' failed with exit code Some(3): \
                     a\tb\nd \\u{{1b}}]52;c;QUJD\\u{{7}} [REDACTED] \\u{{1b}}[2J\n"
                )
            );
            assert_eq!(error_code(&error), "build_failed");
            assert!(!setup.work("after").exists(), "it went on");
            assert_eq!(setup.delivered(), Vec::<String>::new());
            setup.all_let_go();
        },
    );
}

#[test]
fn a_failing_steps_messages_can_be_read() {
    test(
        "a_failing_steps_messages_can_be_read",
        async |setup: Setup| {
            let step = "printf '\\r  0  0\\r100 12\\n404 GET https://r.test/@acme%%2fnope\\n\
                        no access to https://qa:s3cret@h.test/x\\n' >&2; exit 1";
            let error = setup.refusal(&Scripted::new([step])).await.to_string();
            let said = "Some(1): 100 12\n404 GET https://r.test/@acme%2fnope\n\
                        no access to https://[REDACTED]@h.test/x\n";
            assert!(error.ends_with(said), "{error}");
        },
    );
}

/// Nothing stops apvm while it makes the messages harmless: no time limit, no
/// Ctrl-C. [`test`] fails after a minute.
#[test]
fn a_failing_step_with_megabytes_of_messages_ends_the_build_soon() {
    test(
        "a_failing_step_with_megabytes_of_messages_ends_the_build_soon",
        async |setup: Setup| {
            for (unit, step) in [
                (
                    "://",
                    r"yes '://' | tr -d '\n' | head -c 5000000 >&2; exit 1",
                ),
                (
                    r":\/\/",
                    r"yes ':\/\/' | tr -d '\n' | head -c 5000000 >&2; exit 1",
                ),
            ] {
                let error = setup.refusal(&Scripted::new([step])).await.to_string();
                // The last 4 MiB of it
                assert!((4_194_304..4_194_600).contains(&error.len()), "{unit}");
                assert!(error[error.len() - 100..].contains(unit));
                std::fs::remove_dir_all(setup.work("")).unwrap();
            }
        },
    );
}

#[test]
fn a_step_that_was_killed_is_the_containers_failure() {
    test(
        "a_step_that_was_killed_is_the_containers_failure",
        async |setup: Setup| {
            let builder = Scripted::new(["exit 137"]);
            let mut spec = setup.spec(&builder);
            for untrusted in [false, true] {
                spec.strip_credentials = untrusted;
                let _ = std::fs::remove_dir_all(setup.work(""));
                let error = setup.build(&spec, &[]).await.unwrap_err();
                assert_eq!(error_code(&error), "container_failed");
                let told = "'exit 137' was killed, most likely for memory \
                            (limit 4 GiB, or less in the engine's virtual machine)";
                assert_eq!(error.to_string(), told);
                assert!(matches!(error, Error::Container { untrusted: u, .. } if u == untrusted));
            }
        },
    );
}

/// Runs for a minute with a process of its own; their ids are in `../pids`.
const ENDLESS: &str = "echo $$ >>../pids; sleep 60 & echo $! >>../pids; wait";

#[test]
fn a_step_is_stopped_at_its_limit_and_the_container_ends() {
    test(
        "a_step_is_stopped_at_its_limit_and_the_container_ends",
        async |setup: Setup| {
            let builder = Scripted::new([ENDLESS, "touch ../after"]);
            let mut spec = setup.spec(&builder);
            spec.step_limit = Some(HOUR);
            let pids = setup.work("pids");
            let hour_passes = async {
                lines_written(&pids, 2).await;
                jump(HOUR);
            };

            let error = during(setup.build(&spec, &[]), hour_passes).await;

            match error.unwrap_err() {
                Error::BuildTimedOut { limit, step } => {
                    assert_eq!((limit, step.as_deref()), (HOUR, Some(ENDLESS)));
                }
                other => panic!("not stopped at the limit: {other:?}"),
            }
            assert_all_gone(recorded_pids(&pids), "the step").await;
            assert!(!setup.work("after").exists(), "it went on");
            setup.all_let_go();
        },
    );
}

#[test]
fn a_slow_image_is_stopped_at_the_step_limit() {
    test(
        "a_slow_image_is_stopped_at_the_step_limit",
        async |setup: Setup| {
            std::fs::remove_file(setup.state.join("complete")).unwrap();
            let pids = setup.state.join("pids");
            setup
                .docker
                .answer("exec", r#"echo $$ >>"$state/pids"; exec sleep 60"#);
            let builder = Scripted::packing();
            let mut spec = setup.spec(&builder);
            spec.step_limit = Some(HOUR);
            let hour_passes = async {
                lines_written(&pids, 1).await;
                jump(HOUR);
            };

            let error = during(setup.build(&spec, &[]), hour_passes).await;

            assert_eq!(
                error.unwrap_err().to_string(),
                "The build was stopped: step 'Making the container image' did not finish within 1 h"
            );
            assert_all_gone(recorded_pids(&pids), "the image's script").await;
        },
    );
}

#[test]
fn a_dropped_build_leaves_neither_container_nor_files() {
    test(
        "a_dropped_build_leaves_neither_container_nor_files",
        async |setup: Setup| {
            setup
                .docker
                .answer("run", r#"echo $$ >>"$state/run-pids"; hold ready"#);
            let builder = Scripted::new([ENDLESS]);
            let spec = setup.spec(&builder);
            let pids = setup.work("pids");

            tokio::select! {
                ended = setup.build(&spec, &[]) => panic!("it ended: {ended:?}"),
                () = lines_written(&pids, 2) => {}
            }

            let mut all = recorded_pids(&pids);
            all.extend(recorded_pids(&setup.state.join("run-pids")));
            assert_eq!(all.len(), 3);
            assert_all_gone(all, "the step and the container").await;
            let folder = setup.workspace.path().to_path_buf();
            drop(setup);
            assert!(!folder.exists());
        },
    );
}

#[test]
fn an_engine_that_hangs_while_it_removes_does_not_fail_a_good_build() {
    test(
        "an_engine_that_hangs_while_it_removes_does_not_fail_a_good_build",
        async |setup: Setup| {
            // No image is removed, the container does not see the end of stdin
            let run = r#"echo $$ >>"$state/pids"; echo ready; exec sleep 60"#;
            setup.docker.answer("run", run);
            setup.docker.answer(
                "image-ls.3",
                "echo $$ >>\"$state/pids\"; echo ready; exec sleep 60",
            );
            setup.docker.answer("image-ls.4", "exit 1");
            let builder = Scripted::packing();
            let pids = setup.state.join("pids");
            let clock = async {
                lines_written(&pids, 1).await;
                assert!(setup.calls().iter().all(|call| !call.starts_with("run")));
                jump(Duration::from_secs(60));
                // Copying the zip out: the last call before the end
                while !setup.calls().iter().any(|call| call.starts_with("cat ")) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                while !setup.told().contains(&"Build done".to_string()) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                loop {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    jump(Duration::from_secs(5));
                }
            };

            let zips = during(setup.build(&setup.spec(&builder), &[]), clock).await;

            assert_eq!(zips.unwrap().len(), 1);
            assert_eq!(setup.delivered(), ["p-1.2.zip"]);
            assert_eq!(lines(&pids).len(), 2, "control: both hung");
            assert_all_gone(recorded_pids(&pids), "the engine").await;
        },
    );
}

#[test]
fn each_variant_gets_its_own_zip() {
    test("each_variant_gets_its_own_zip", async |setup: Setup| {
        let mut builder = Scripted::new([
            "mkdir ../out; cp made.zip ../out/free-1.zip; cp made.zip ../out/pro-1.zip",
        ]);
        builder.zips = vec![(Some("free"), "free-*.zip"), (Some("pro"), "pro-*.zip")];

        let spec = setup.spec(&builder);
        let zips = setup.build(&spec, &["free", "pro"]).await.unwrap();
        let made: Vec<_> = zips
            .iter()
            .map(|zip| (zip.variant_id.as_deref(), zip.filename.as_str()))
            .collect();
        assert_eq!(
            made,
            [(Some("free"), "free-1.zip"), (Some("pro"), "pro-1.zip")]
        );
        assert_eq!(setup.delivered(), ["free-1.zip", "pro-1.zip"]);

        let unknown = setup.build(&spec, &["gold"]).await.unwrap_err();
        assert!(matches!(unknown, Error::Build(_)), "{unknown}");
    });
}

#[test]
fn a_pinned_version_is_in_the_sources() {
    test(
        "a_pinned_version_is_in_the_sources",
        async |setup: Setup| {
            let builder = Scripted::new(["cp version ../version", PACK]);
            let mut spec = setup.spec(&builder);
            spec.pinned = true;
            setup.build(&spec, &[]).await.unwrap();
            let version = std::fs::read_to_string(setup.work("version")).unwrap();
            assert_eq!(version, "1.2");
        },
    );
}

/// A build whose zip is refused: `made.zip` in the checkout, the step, the
/// pattern of the zip, and why.
type Refused = (Vec<u8>, &'static str, &'static str, &'static str);

/// Checks that these builds end without a usable zip. Two at most in a test:
/// each takes seconds, and a test has a time limit.
async fn assert_refused(setup: &Setup, cases: [Refused; 2]) {
    for (zip, step, glob, why) in cases {
        setup.write("made.zip", zip);
        let _ = std::fs::remove_dir_all(setup.work(""));
        let mut builder = Scripted::new([step]);
        builder.zips = vec![(None, glob)];

        let error = setup.refusal(&builder).await;

        assert_eq!(error_code(&error), "container_failed");
        let told = error.to_string();
        let wanted = format!("the build did not deliver a usable zip: {why}");
        assert!(told.starts_with(&wanted), "{told}\n{wanted}");
        let folder = setup.workspace.path().to_string_lossy().into_owned();
        assert!(!told.contains(&folder), "{told}");
    }
}

#[test]
fn no_zip_and_more_than_one_are_refused() {
    test(
        "no_zip_and_more_than_one_are_refused",
        async |setup: Setup| {
            let several = "mkdir ../out; cp made.zip ../out/p-1.zip; cp made.zip ../out/p-2.zip";
            let cases = [
                (
                    good_zip(),
                    "mkdir ../out",
                    "p-*.zip",
                    "there is no file 'p-*.zip' in /work/out",
                ),
                (
                    good_zip(),
                    several,
                    "p-*.zip",
                    "more than one file matches 'p-*.zip' in /work/out",
                ),
            ];
            assert_refused(&setup, cases).await;
        },
    );
}

#[test]
fn a_link_in_the_zips_place_and_one_in_the_zip_are_refused() {
    test(
        "a_link_in_the_zips_place_and_one_in_the_zip_are_refused",
        async |setup: Setup| {
            let plugin = main_file("Version: 1.2");
            let mut linked = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let options = SimpleFileOptions::default();
            linked.start_file("p/p.php", options).unwrap();
            linked.write_all(plugin.as_bytes()).unwrap();
            linked
                .add_symlink("p/key\u{1b}", "/etc/passwd", options)
                .unwrap();
            let linked = linked.finish().unwrap().into_inner();
            let cases = [
                (
                    good_zip(),
                    "mkdir ../out; ln -s /etc/passwd ../out/p-1.2.zip",
                    "p-1.2.zip",
                    "there is no file 'p-1.2.zip' in /work/out",
                ),
                (
                    linked,
                    PACK,
                    "p-1.2.zip",
                    "p-1.2.zip holds a symbolic link: p/key\\u{1b}",
                ),
            ];
            assert_refused(&setup, cases).await;
        },
    );
}

#[test]
fn a_zip_that_no_site_could_take_is_refused() {
    test(
        "a_zip_that_no_site_could_take_is_refused",
        async |setup: Setup| {
            let other = zip_of(&[("other/p.php", &main_file("Version: 1.2"))]);
            let cases = [
                (
                    other,
                    PACK,
                    "p-1.2.zip",
                    "p-1.2.zip unpacks to 'other', not to 'p'",
                ),
                (
                    b"no zip".to_vec(),
                    PACK,
                    "p-1.2.zip",
                    "p-1.2.zip is not a readable zip archive",
                ),
            ];
            assert_refused(&setup, cases).await;
        },
    );
}

/// Checks the image of the plugin with each header, and whether the build
/// warns that it names no PHP. Two at most, as in [`assert_refused`].
async fn assert_images(setup: &Setup, cases: [(&str, &str, bool); 2]) {
    let builder = Scripted::packing();
    for (header, tag, warned) in cases {
        setup.write("p.php", main_file(header));
        let _ = std::fs::remove_dir_all(setup.work(""));
        setup.told.lock().unwrap().clear();
        setup.build(&setup.spec(&builder), &[]).await.unwrap();
        let calls = setup.calls();
        let run = calls.iter().rfind(|call| call.starts_with("run"));
        assert_eq!(run.map(String::as_str), Some(tag), "{header}");
        let warning = "warning: p does not say which PHP it needs (no usable 'Requires PHP' in \
                       p.php): building with PHP 7.4, the oldest a container can have";
        assert_eq!(setup.told()[0] == warning, warned, "{header}");
    }
}

#[test]
fn the_image_has_the_plugins_lowest_php() {
    test(
        "the_image_has_the_plugins_lowest_php",
        async |setup: Setup| {
            let cases = [
                ("Requires PHP: 8.1", "run php8.1", false),
                ("Requires PHP: 8", "run php8.0", false),
            ];
            assert_images(&setup, cases).await;
        },
    );
}

#[test]
fn the_image_has_the_oldest_php_for_an_older_or_unknown_one() {
    test(
        "the_image_has_the_oldest_php_for_an_older_or_unknown_one",
        async |setup: Setup| {
            let cases = [
                ("Requires PHP: 5.6", "run php7.4", false),
                ("Requires PHP: new", "run php7.4", true),
            ];
            assert_images(&setup, cases).await;
        },
    );
}

#[test]
fn a_plugin_without_a_container_build_asks_no_engine() {
    test(
        "a_plugin_without_a_container_build_asks_no_engine",
        async |setup: Setup| {
            setup.docker.forbid();
            let not_supported = "p cannot be built in a container yet.";
            let mut no_support = Scripted::packing();
            no_support.supported = false;
            let mut subdirectory = Scripted::packing();
            subdirectory.subdirectory = Some("src");
            let mut no_zip = Scripted::packing();
            no_zip.zips.clear();
            for builder in [no_support, subdirectory, no_zip] {
                let error = setup.refusal(&builder).await;
                assert!(error.to_string().starts_with(not_supported), "{error}");
            }
            assert_eq!(setup.calls(), Vec::<String>::new());
            assert_eq!(setup.told(), Vec::<String>::new());
        },
    );
}

#[test]
fn a_checkout_that_cannot_be_built_asks_no_engine() {
    test(
        "a_checkout_that_cannot_be_built_asks_no_engine",
        async |setup: Setup| {
            setup.docker.forbid();
            setup.write("p.php", main_file("Requires PHP: 8.6"));
            let error = setup.refusal(&Scripted::packing()).await;
            let too_new = "p needs PHP 8.6 at this commit, and this apvm has containers for \
                           7.4 to 8.5: update apvm";
            assert_eq!(error.to_string(), too_new);

            setup.write("p.php", main_file("Requires PHP: 7.4"));
            std::fs::remove_dir_all(setup.workspace.repo_path().join(".git")).unwrap();
            setup.refusal(&Scripted::packing()).await;
            assert_eq!(setup.calls(), Vec::<String>::new());
            assert_eq!(setup.told(), Vec::<String>::new());
        },
    );
}

#[test]
fn only_the_chosen_engine_is_asked() {
    test("only_the_chosen_engine_is_asked", async |setup: Setup| {
        let podman = FakeEngine::install(setup.state.parent().unwrap(), "podman");
        podman.answer("ps", "echo 'no machine' >&2; exit 125");
        let builder = Scripted::packing();
        let mut spec = setup.spec(&builder);
        spec.place = Place::Container {
            plugin: "p",
            wanted: Some(Kind::Podman),
            limit: None,
        };
        let error = setup.build(&spec, &[]).await.unwrap_err();
        let engine = Kind::Podman;
        let detail = Shown::text("no machine");
        assert_eq!(failure(error), Failure::NotRunning { engine, detail });
        assert_eq!(setup.calls(), Vec::<String>::new());
    });
}

#[test]
fn the_container_outlives_the_limit_of_the_build_by_a_minute() {
    test(
        "the_container_outlives_the_limit_of_the_build_by_a_minute",
        async |setup: Setup| {
            let builder = Scripted::packing();
            let mut spec = setup.spec(&builder);
            for (limit, seconds) in [(Some(HOUR), "3660"), (None, "86400")] {
                let _ = std::fs::remove_dir_all(setup.work(""));
                spec.place = Place::Container {
                    plugin: "p",
                    wanted: Some(Kind::Docker),
                    limit,
                };
                setup.build(&spec, &[]).await.unwrap();
                let calls = setup.docker.calls();
                let run = calls.iter().rfind(|call| call[0] == "run").unwrap();
                // Then the free KiB, the seconds without sources, the folder
                let last = &run[run.len() - 4..];
                assert_eq!(last, [seconds, "1048576", "600", "/work"]);
            }
        },
    );
}

/// A `run` that finds no image, as another apvm removed it since it was seen.
const REMOVED: &str = r#"rm -f "$state/complete" "$state/images"
echo 'docker: Error response from daemon: No such image: localhost/apvm-build:x' >&2; exit 125"#;

#[test]
fn a_limit_the_engine_cannot_set_is_told() {
    test(
        "a_limit_the_engine_cannot_set_is_told",
        async |setup: Setup| {
            let builder = Scripted::packing();
            let mut spec = setup.spec(&builder);
            let of_build = " of a build where it runs its containers (it has no control groups \
                            for that). ";
            let wild = "A build step that runs wild can use up all of that machine's.";
            let others = "This code could use up all of that machine's, by mistake or on purpose.";
            for (told, untrusted, what, who) in [
                ("true true", true, "", ""),
                ("false false", false, "memory and processes", wild),
                ("false false", true, "memory and processes", others),
                ("false true", false, "memory", wild),
            ] {
                let info = format!("echo apvm-limits {told}");
                setup.docker.answer("info", &info);
                spec.strip_credentials = untrusted;
                setup.told.lock().unwrap().clear();
                let _ = std::fs::remove_dir_all(setup.work(""));

                setup.build(&spec, &[]).await.unwrap();

                let warnings = setup.told();
                let warnings: Vec<_> = warnings
                    .iter()
                    .filter(|line| line.contains("cannot limit"))
                    .collect();
                let wanted = format!("docker cannot limit {what}{of_build}{who}");
                assert_eq!(warnings.len(), usize::from(!what.is_empty()), "{told}");
                assert!(
                    warnings.iter().all(|line| line.ends_with(&wanted)),
                    "{warnings:?}"
                );
            }
        },
    );
}

#[test]
fn an_image_that_was_just_removed_is_made_once_more() {
    test(
        "an_image_that_was_just_removed_is_made_once_more",
        async |setup: Setup| {
            setup.docker.answer("run.1", REMOVED);

            let builder = Scripted::packing();
            setup.build(&setup.spec(&builder), &[]).await.unwrap();

            assert_eq!(setup.delivered(), ["p-1.2.zip"]);
            let told = setup.told();
            // Its cost is told before the download, which `build` checks
            assert!(told[1].starts_with("image: about 90 MB"), "{told:?}");
            assert_eq!(
                told[2..4],
                [
                    "> Making the container image (docker, PHP 7.4)",
                    "< Making the container image"
                ]
            );
        },
    );
}

#[test]
fn an_image_that_is_removed_again_and_again_is_an_error() {
    test(
        "an_image_that_is_removed_again_and_again_is_an_error",
        async |setup: Setup| {
            // Those that become an image start; no container of a build does
            let run = format!("case \"$*\" in *keeper*) {REMOVED} ;; *) hold up ;; esac");
            setup.docker.answer("run", &run);

            let builder = Scripted::packing();
            let built = setup.build(&setup.spec(&builder), &[]).await;
            let error = built.unwrap_err();

            assert!(failure(error).is_missing_image());
            assert_eq!(builds_started(&setup), 2);
        },
    );
}

#[test]
fn a_start_that_fails_for_another_reason_is_not_repeated() {
    test(
        "a_start_that_fails_for_another_reason_is_not_repeated",
        async |setup: Setup| {
            setup
                .docker
                .answer("run", "echo 'no cgroups' >&2; exit 125");
            let builder = Scripted::packing();
            let built = setup.build(&setup.spec(&builder), &[]).await;
            let error = built.unwrap_err();
            let engine = Kind::Docker;
            let detail = Shown::text("no cgroups");
            assert_eq!(failure(error), Failure::Start { engine, detail });
            assert_eq!(builds_started(&setup), 1);
        },
    );
}

/// How often the container of a build was started, or tried to.
fn builds_started(setup: &Setup) -> usize {
    let calls = setup.docker.calls();
    let is_build = |call: &&Vec<String>| call[0] == "run" && call.join(" ").contains(KEEPER);
    calls.iter().filter(is_build).count()
}

#[test]
fn an_engine_that_does_not_answer_is_told() {
    test(
        "an_engine_that_does_not_answer_is_told",
        async |setup: Setup| {
            setup
                .docker
                .answer("ps", "echo 'Cannot connect to the daemon' >&2; exit 1");
            let error = setup.refusal(&Scripted::packing()).await;
            assert_eq!(error_code(&error), "container_unavailable");
            let engine = Kind::Docker;
            let detail = Shown::text("Cannot connect to the daemon");
            assert_eq!(failure(error), Failure::NotRunning { engine, detail });
        },
    );
}

/// The container gets the sources and the builder's commands. Everything else
/// of this machine stays out of the arguments of the engine's program, which
/// all users can read, and so out of the container.
#[test]
fn nothing_of_this_machine_is_in_an_argument() {
    let credentials = CREDENTIAL_ENV_VARS.map(|name| (name, "fake-credential"));
    let name = "nothing_of_this_machine_is_in_an_argument";
    in_child_with(module_path!(), name, &credentials, |tools| {
        check_with(&tools, async |setup: Setup| {
            let builder = Scripted::new(["env > ../env", PACK]);
            let mut spec = setup.spec(&builder);
            spec.token = Some("fake-token-1");
            std::fs::remove_file(setup.state.join("complete")).unwrap();
            setup.build(&spec, &[]).await.unwrap();

            let calls = setup.docker.calls();
            let args: Vec<&String> = calls.iter().flatten().collect();
            let home = std::env::var("HOME").unwrap_or("/home/nobody".into());
            let hidden = [
                "fake-token-1".to_string(),
                "fake-credential".to_string(),
                home,
                setup.workspace.path().display().to_string(),
                setup.out.path().display().to_string(),
                std::env::current_dir().unwrap().display().to_string(),
            ];
            for value in &hidden {
                let shown = args.iter().find(|arg| arg.contains(value));
                assert_eq!(shown, None, "{value}");
            }
            // Of the steps, not of the image's containers, whose variables
            // `recipe.rs` tests
            for call in calls.iter().filter(|call| call[0] == "exec") {
                let names = call.windows(2).filter(|pair| pair[0] == "-e");
                let names: Vec<&str> = names.map(|pair| pair[1].as_str()).collect();
                let of_steps = ["HOME=/work/home", "TMPDIR=/work/tmp", "CI=1"];
                assert!(names.is_empty() || names == of_steps, "{names:?}");
            }
            let run = calls.iter().rfind(|call| call.contains(&KEEPER.into()));
            assert!(!run.unwrap().contains(&"-e".to_string()));
            // Nor does the engine's program get apvm's credentials
            for n in 1..=calls.len() {
                let env = setup.docker.env(n);
                assert!(env.contains("PATH="), "control: {env}");
                for name in CREDENTIAL_ENV_VARS {
                    let value = std::env::var(name);
                    assert_eq!(value.as_deref(), Ok("fake-credential"), "control: {name}");
                }
                assert!(!env.contains("fake-credential"), "{env}");
            }
        });
    });
}

/// Each plugin's own header decides, whatever its builder.
#[test]
fn every_plugin_gets_the_php_of_its_own_header() {
    let php = |builder: &dyn Builder, plugin: &str, header: &str| {
        let folder = TempDir::new().unwrap();
        let repo = folder.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let file = repo.join(builder.main_file().unwrap());
        std::fs::write(file, main_file(header)).unwrap();
        let warned = Mutex::new(None);
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            if let BuildEvent::Warning(text) = event {
                *warned.lock().unwrap() = Some(text.clone());
            }
        });
        let context = BuildContext::new(repo, folder.path().into());
        let build = InContainer {
            runner: &BuildRunner::with_reporter(context, &reporter),
            builder,
            plugin,
            version: "1.2",
            variants: &[],
            wanted: None,
            limit: None,
            untrusted: false,
            token: None,
        };
        let php = build.php().map_err(|error| failure(error).to_string());
        (php, warned.lock().unwrap().take())
    };
    let rocket = (&WpRocketBuilder as &dyn Builder, "wp-rocket");
    let imagify = (&ImagifyBuilder as &dyn Builder, "imagify");
    let backwpup = (&BackWPupBuilder as &dyn Builder, "backwpup");
    let asked = |(builder, name), header| php(builder, name, header);
    assert_eq!(asked(rocket, "Requires PHP: 7.4"), (Ok(Php::V7_4), None));
    assert_eq!(asked(imagify, "Requires PHP: 8.1"), (Ok(Php::V8_1), None));
    let too_new = "backwpup needs PHP 8.6 at this commit, and this apvm has containers for 7.4 \
                   to 8.5: update apvm";
    assert_eq!(
        asked(backwpup, "Requires PHP: 8.6"),
        (Err(too_new.into()), None)
    );
    assert_eq!(asked(rocket, "Requires PHP: 5.6"), (Ok(Php::V7_4), None));
    let unknown = "wp-rocket does not say which PHP it needs (no usable 'Requires PHP' in \
                   wp-rocket.php): building with PHP 7.4, the oldest a container can have";
    assert_eq!(
        asked(rocket, "Version: 1.2"),
        (Ok(Php::V7_4), Some(unknown.into()))
    );
}

#[test]
fn another_machine_that_gets_the_sources_is_named() {
    let (here, elsewhere) = (false, true);
    for (kind, context, address, is_elsewhere, told) in [
        (Kind::Podman, None, None, here, "podman"),
        (
            Kind::Podman,
            None,
            None,
            elsewhere,
            "podman, remote, address unknown",
        ),
        (
            Kind::Docker,
            None,
            Some("unix:///run/docker.sock"),
            here,
            "docker",
        ),
        (
            Kind::Docker,
            Some("prod"),
            Some("ssh://h"),
            elsewhere,
            "docker, context prod",
        ),
        (
            Kind::Docker,
            Some("desktop-linux"),
            Some("unix:///d.sock"),
            here,
            "docker, context desktop-linux",
        ),
        (
            Kind::Docker,
            None,
            Some("tcp://h:2376"),
            elsewhere,
            "docker at tcp://h:2376",
        ),
        (
            Kind::Podman,
            None,
            Some("ssh://h"),
            elsewhere,
            "podman at ssh://h",
        ),
    ] {
        assert_eq!(place(kind, context, address, is_elsewhere), told);
    }
}

#[test]
fn a_context_is_in_the_message_of_the_phase() {
    test(
        "a_context_is_in_the_message_of_the_phase",
        async |setup: Setup| {
            let context = "echo 'apvm-context prod ssh://me@h.example.test'";
            setup.docker.answer("context-inspect", context);
            setup
                .build(&setup.spec(&Scripted::packing()), &[])
                .await
                .unwrap();
            assert_eq!(
                setup.told()[0],
                "PrepareContainer: Preparing the container (docker, context prod, PHP 7.4)"
            );
        },
    );
}

/// Its program is asked for the connection it uses, as nothing in the
/// environment names it.
#[test]
fn a_remote_podman_is_named_in_the_message_of_the_phase() {
    let name = "a_remote_podman_is_named_in_the_message_of_the_phase";
    // Podman takes empty ones for none
    let env = [("CONTAINER_HOST", ""), ("CONTAINER_CONNECTION", "")];
    in_child_with(module_path!(), name, &env, |tools| {
        let (podman, state) = working_engine(&tools, Kind::Podman);
        podman.work_remotely();
        check_with(&tools, async move |setup: Setup| {
            let builder = Scripted::packing();
            let machine = "ssh://core@127.0.0.1:52345/run/user/501/podman/podman.sock";
            for (address, place) in [
                (
                    Some("ssh://qa:pw@h.example.test/run/podman.sock"),
                    "podman at ssh://[REDACTED]@h.example.test/run/podman.sock",
                ),
                // Of macOS and Windows
                (Some(machine), "podman"),
                (None, "podman, remote, address unknown"),
            ] {
                let answer = address.map_or("exit 1".into(), |address| {
                    format!("echo 'apvm-connection true {address} build'")
                });
                podman.answer("system-connection", &answer);
                let mut spec = setup.spec(&builder);
                spec.place = Place::Container {
                    plugin: "p",
                    wanted: Some(Kind::Podman),
                    limit: None,
                };
                setup.told.lock().unwrap().clear();
                let _ = std::fs::remove_dir_all(state.join("work"));
                setup.build(&spec, &[]).await.unwrap();
                let phase = format!("PrepareContainer: Preparing the container ({place}, PHP 7.4)");
                assert_eq!(setup.told()[0], phase);
            }
        });
    });
}

#[test]
fn a_builder_without_a_main_file_is_warned_about_too() {
    let text = unknown_php_text("p", None);
    assert!(
        text.contains("(no usable 'Requires PHP' in its main file)"),
        "{text}"
    );
}

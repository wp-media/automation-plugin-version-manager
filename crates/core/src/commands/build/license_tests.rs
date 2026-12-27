//! Licensed builds ([`BuildRequest::license`]) end to end: what is delivered
//! has the license, and nothing else ever holds the key. Hermetic: the
//! repository is a `file://` one, GitHub a fake, the plugin a stand-in.

use std::io::{Cursor, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_config::Config;
use apvm_storage::ArtifactStore;
use tempfile::TempDir;
use tokio::sync::Notify;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::delivery_tests::{Fixture, SourceBuilder, never_waits_after_delivery};
use super::from_repo_tests::{pr_json, repo_json};
use super::step_limit_tests::limited_steps;
use super::stop_tests::{Reached, in_own_temp_of, stop_when};
use super::{BuildCommand, BuildOutput, BuildRequest};
use crate::BuildLimits;
use crate::build::ArtifactOrigin;
use crate::build::progress::{
    BuildEvent, BuildPhase, ClosureReporter, NullReporter, ProgressReporter,
};
use crate::commands::{ForkApproval, LocalSource, licensed};
use crate::error::{Error, Result};
use crate::git::GitHubRepo;
use crate::git::testutil::{file_url, set_pull_head};
use crate::github::GitHubClient;
use crate::github::fake::client_routes;
use crate::license::{License, LicenseError};
use crate::process::test_support::{during, lines, lines_written, must_end, runtime};
use crate::projects::ProjectRegistry;

pub(super) const KEY: &str = "fakekey1";
const OTHER_KEY: &str = "fakekey2";
pub(super) const EMAIL: &str = "qa@example.test";

/// What a build delivers without a license, and with that named `reseller`.
const PLAIN: &str = "plugin.zip";
pub(super) const LICENSED: &str = "plugin-licensed-reseller.zip";

/// The license's file in the zip.
const ENTRY: &str = "wp-rocket/licence-data.php";

/// The license `reseller`, with [`KEY`].
pub(super) fn reseller() -> License {
    License::new("reseller", EMAIL, KEY).unwrap()
}

/// The files of the stand-in for WP Rocket.
pub(super) const FILES: [(&str, &str); 3] = [
    (
        "wp-rocket/wp-rocket.php",
        "<?php\n/* Plugin Name: WP Rocket */\n",
    ),
    (ENTRY, "<?php // empty"),
    ("wp-rocket/inc/z.php", "<?php"),
];

/// A zip of `files`.
pub(super) fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The names and contents in the zip `bytes`, sorted; `None` for no zip.
fn unzipped(bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut files = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).unwrap();
        let mut content = Vec::new();
        entry.read_to_end(&mut content).unwrap();
        files.push((entry.name().unwrap().into_owned(), content));
    }
    files.sort();
    Some(files)
}

/// Whether `bytes` hold `needle`, also inside a zip, or a zip in it.
pub(super) fn holds(bytes: &[u8], needle: &str) -> bool {
    let needle_bytes = needle.as_bytes();
    bytes.windows(needle.len()).any(|part| part == needle_bytes)
        || unzipped(bytes).is_some_and(|files| {
            let mut contents = files.iter().map(|(_, content)| content);
            contents.any(|content| holds(content, needle))
        })
}

/// The files under `dir` that hold `needle` ([`holds`]); one that goes
/// meanwhile is skipped.
pub(super) fn files_holding(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            found.extend(files_holding(&path, needle));
        } else if std::fs::read(&path).is_ok_and(|bytes| holds(&bytes, needle)) {
            found.push(path);
        }
    }
    found
}

/// The sorted names in the folder `dir`.
pub(super) fn names_in(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The project `test`, which takes a license, its cache, and an output
/// directory.
pub(super) struct Lab {
    pub(super) fixture: Fixture,
    out: TempDir,
    /// The zip builds deliver, and files their scripts read and write.
    pub(super) marks: TempDir,
}

/// The file in [`Lab::marks`] with a line for each run of the builder.
const RUNS: &str = "runs";

/// While this file is in [`Lab::marks`], builds stall in their build step.
pub(super) const STALL: &str = "stall";

impl Lab {
    /// One that builds the stand-in for WP Rocket.
    fn new() -> Self {
        Self::packaging(&zip_of(&FILES))
    }

    /// One whose builds make a zip of these `bytes`. Their script leaves its
    /// environment in the workspace. A stall fails after some 2 minutes, so
    /// that it does not outlive a killed test run.
    pub(super) fn packaging(bytes: &[u8]) -> Self {
        let marks = TempDir::new().unwrap();
        let zip = marks.path().join("source.zip");
        std::fs::write(&zip, bytes).unwrap();
        let at = marks.path().display();
        let builder = SourceBuilder {
            before_package: format!(
                "echo run >> '{at}/{RUNS}'\nenv > environment\n\
                 i=0; while [ -e '{at}/{STALL}' ]; do\n\
                 i=$((i + 1)); [ $i -lt 6000 ] || exit 9; sleep 0.02; done"
            ),
            plugin_zip: Some(zip),
            license_file: true,
            slug: Some("wp-rocket"),
            ..SourceBuilder::default()
        };
        Self {
            fixture: Fixture::building(None, builder),
            out: TempDir::new().unwrap(),
            marks,
        }
    }

    /// A build of `main` at a version known before the clone, so that it is
    /// looked up in the cache first and takes its turn.
    fn request(&self) -> BuildRequest {
        BuildRequest::new("test", "branch:main", self.out.path()).version(Some("1.0.0".into()))
    }

    /// The same with [`reseller`]'s license.
    fn licensed(&self) -> BuildRequest {
        self.request().license(Some(reseller()))
    }

    /// GitHub, with the fork PR 7 and the repository `other/repo`.
    pub(super) fn github(&self) -> GitHubClient {
        let head = set_pull_head(self.fixture.origin.path(), 7, "pr work");
        let pr = pr_json("test/repo", "jay/fork", &head);
        let other = repo_json("other/repo", false, "main");
        client_routes(&[
            ("/repos/test/repo/pulls/7", 200, &pr),
            ("/repos/other/repo", 200, &other),
        ])
    }

    /// Give `test` the command that builds with this lab's cache.
    async fn with_command<T>(&self, test: impl AsyncFnOnce(BuildCommand<'_>) -> T) -> T {
        let github = self.github();
        let config = Config::new(self.fixture.cache.path().to_path_buf());
        let store = Some(Arc::clone(&self.fixture.store));
        let command = BuildCommand::new(&github, &self.fixture.registry, &config, store)
            .with_target_url(file_url(&self.fixture.origin));
        test(command).await
    }

    /// Run `request`.
    async fn build(
        &self,
        request: BuildRequest,
        reporter: &dyn ProgressReporter,
    ) -> Result<BuildOutput> {
        self.with_command(async |command| command.execute(request, reporter, false).await)
            .await
    }

    /// How often the builder ran.
    fn runs(&self) -> usize {
        lines(&self.marks.path().join(RUNS)).len()
    }

    /// The bytes of every zip in the cache.
    fn cached(&self) -> Vec<Vec<u8>> {
        let builds = self.fixture.store.list_builds(None, None).unwrap();
        let files = builds.into_iter().flat_map(|build| build.artifacts);
        files
            .map(|file| std::fs::read(file.path).unwrap())
            .collect()
    }

    /// The bytes of the zip that builds make.
    fn built(&self) -> Vec<u8> {
        std::fs::read(self.marks.path().join("source.zip")).unwrap()
    }

    /// Check that `name` in the output directory is the built zip but for the
    /// license's file, which holds `key`, and is private.
    fn assert_licensed(&self, name: &str, key: &str) {
        let path = self.out.path().join(name);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
        let mut expected = unzipped(&self.built()).unwrap();
        for (entry, content) in &mut expected {
            if entry == ENTRY {
                *content = format!("<?php // {EMAIL} {key}").into_bytes();
            }
        }
        let delivered = std::fs::read(path).unwrap();
        assert_eq!(unzipped(&delivered), Some(expected), "{name}");
    }
}

/// Keeps what is reported, checking that no path it names is missing.
#[derive(Default)]
struct Recorder(Mutex<Vec<BuildEvent>>);

impl ProgressReporter for Recorder {
    fn report(&self, event: &BuildEvent) {
        if let BuildEvent::BuildSucceeded { artifacts } = event {
            assert!(artifacts.iter().all(|path| path.is_file()), "{artifacts:?}");
        }
        self.0.lock().unwrap().push(event.clone());
    }
}

impl Recorder {
    /// The paths of each reported success.
    fn successes(&self) -> Vec<Vec<PathBuf>> {
        let events = self.0.lock().unwrap();
        let paths = events.iter().filter_map(|event| match event {
            BuildEvent::BuildSucceeded { artifacts } => Some(artifacts.clone()),
            _ => None,
        });
        paths.collect()
    }

    /// Everything reported, as `Debug` shows it.
    fn text(&self) -> String {
        format!("{:?}", self.0.lock().unwrap())
    }
}

/// The error of a build that must fail.
fn failure(result: Result<BuildOutput>) -> Error {
    match result {
        Err(error) => error,
        Ok(output) => panic!("it built {:?}", output.result),
    }
}

// ---- what is delivered ------------------------------------------------------

/// The ways to build `main` or a PR of [`Lab`], what they are called, and
/// where the plugin comes from when they run in this order.
fn sources(lab: &Lab) -> Vec<(&'static str, BuildRequest, ArtifactOrigin)> {
    let (built, cache) = (ArtifactOrigin::Built, ArtifactOrigin::Cache);
    let approved = || lab.licensed().fork_approval(ForkApproval::Any);
    let local = Some(LocalSource::new(lab.fixture.origin.path()));
    let mut in_repo = approved().local(local);
    in_repo.git_ref = "HEAD".into();
    let mut fork = approved();
    fork.git_ref = "pr:7".into();
    vec![
        ("fresh", lab.licensed(), built),
        ("cached", lab.licensed(), cache),
        // Its version is only known after the checkout: reused there.
        ("cached, cloned", lab.licensed().version(None), cache),
        ("no cache", lab.licensed().no_cache(true), built),
        ("--repo", in_repo, built),
        (
            "--from-repo",
            approved().from_repo(Some(GitHubRepo::parse("other/repo").unwrap())),
            built,
        ),
        ("fork", fork, built),
    ]
}

#[tokio::test]
async fn every_source_delivers_one_licensed_zip_and_tells_it_last() {
    let lab = Lab::new();
    for (source, request, origin) in sources(&lab) {
        let recorder = Recorder::default();
        let output = lab.build(request, &recorder).await.expect(source);

        assert_eq!(names_in(lab.out.path()), [LICENSED], "{source}");
        lab.assert_licensed(LICENSED, KEY);
        let path = lab.out.path().join(LICENSED);
        let [artifact] = &output.result.artifacts[..] else {
            panic!("{source}: {:?}", output.result);
        };
        assert_eq!(artifact.origin, origin, "{source}");
        assert_eq!((&artifact.path, &artifact.filename[..]), (&path, LICENSED));
        assert_eq!(artifact.size, std::fs::metadata(&path).unwrap().len());
        assert_eq!(output.result.build_dir, lab.out.path(), "{source}");
        assert_eq!(output.license.as_deref(), Some("reseller"), "{source}");
        assert!(output.to_source_artifacts().is_empty(), "{source}");

        assert_eq!(recorder.successes(), [vec![path.clone()]], "{source}");
        let events = recorder.0.lock().unwrap();
        let [
            ..,
            BuildEvent::StepCompleted { step },
            BuildEvent::BuildSucceeded { .. },
        ] = &events[..]
        else {
            panic!("{source}: {events:?}");
        };
        assert_eq!(step.label, "Added license 'reseller'");
        assert_eq!(step.command, "licence-data.php");
        drop(events);
        for text in [recorder.text(), format!("{output:?}")] {
            assert!(!text.contains(KEY), "{source}: {text}");
            assert!(!text.contains(licensed::PREFIX), "{source}: {text}");
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[tokio::test]
async fn licenses_share_the_cached_build_and_their_zips_lie_side_by_side() {
    let lab = Lab::new();
    let other = License::new("other", EMAIL, OTHER_KEY).unwrap();
    for license in [Some(reseller()), None, Some(other)] {
        let plain = license.is_none();
        let output = lab.build(lab.request().license(license), &NullReporter);
        let output = output.await.unwrap();
        assert_eq!(output.license.is_none(), plain);
        assert_eq!(output.to_source_artifacts().is_empty(), !plain);
        let stored = &lab.fixture.store;
        let left = output.to_source_artifacts_filtered(stored, "never-stored");
        assert_eq!(left.unwrap().is_empty(), !plain);
    }
    assert_eq!(lab.runs(), 1);
    let names = ["plugin-licensed-other.zip", LICENSED, PLAIN];
    assert_eq!(names_in(lab.out.path()), names);
    lab.assert_licensed(LICENSED, KEY);
    lab.assert_licensed("plugin-licensed-other.zip", OTHER_KEY);
    let plain = std::fs::read(lab.out.path().join(PLAIN)).unwrap();
    assert_eq!(plain, lab.built());
    assert_eq!(lab.cached(), [lab.built()], "stored as it was built");
}

#[test]
fn a_plain_and_a_licensed_build_at_the_same_time_run_once() {
    must_end(|| {
        for licensed_first in [true, false] {
            let runtime = runtime();
            let context = runtime.enter();
            let lab = Lab::new();
            drop(context);
            let stall = lab.marks.path().join(STALL);
            std::fs::write(&stall, "").unwrap();
            let (mut first, mut second) = (lab.licensed(), lab.request());
            if !licensed_first {
                std::mem::swap(&mut first, &mut second);
            }
            let waits = Notify::new();
            let reporter = ClosureReporter::new(|event: &BuildEvent| {
                if let BuildEvent::PhaseStarted {
                    phase: BuildPhase::WaitForBuild,
                    ..
                } = event
                {
                    waits.notify_one();
                }
            });
            runtime.block_on(async {
                let second = async {
                    lines_written(&lab.marks.path().join(RUNS), 1).await;
                    let release = async {
                        waits.notified().await;
                        std::fs::remove_file(&stall).unwrap();
                    };
                    during(lab.build(second, &reporter), release).await
                };
                let (first, second) = tokio::join!(lab.build(first, &NullReporter), second);
                assert!(!first.unwrap().from_cache());
                assert!(second.unwrap().from_cache());
            });
            assert_eq!(lab.runs(), 1);
            assert_eq!(names_in(lab.out.path()), [LICENSED, PLAIN]);
            lab.assert_licensed(LICENSED, KEY);
            let plain = std::fs::read(lab.out.path().join(PLAIN)).unwrap();
            assert_eq!(plain, lab.built());
        }
    });
}

// ---- where the key is -------------------------------------------------------

#[test]
fn the_key_is_never_anywhere_but_in_the_delivered_zip() {
    let name = "the_key_is_never_anywhere_but_in_the_delivered_zip";
    in_own_temp_of(module_path!(), name, || {
        let runtime = runtime();
        let context = runtime.enter();
        let lab = Lab::new();
        drop(context);
        let temp = std::env::temp_dir();
        // The cache, the workspace with the script's environment, the private
        // copies, the stage: all are in this process's temp directory. The
        // delivered zip and nothing else has the key, at any event.
        let environments = Mutex::new(0);
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            let path = lab.out.path().join(LICENSED);
            let delivered: Vec<_> = path.exists().then_some(path).into_iter().collect();
            assert_eq!(files_holding(&temp, KEY), delivered, "{event:?}");
            let seen = files_holding(&temp, "TMPDIR=");
            *environments.lock().unwrap() += seen.len();
            assert!(!format!("{event:?}").contains(KEY), "{event:?}");
        });
        for (source, request, _) in sources(&lab) {
            runtime
                .block_on(lab.build(request, &reporter))
                .expect(source);
            let path = lab.out.path().join(LICENSED);
            let found = files_holding(&temp, KEY);
            assert_eq!(found, std::slice::from_ref(&path), "{source}");
            std::fs::remove_file(path).unwrap();
        }
        assert!(
            *environments.lock().unwrap() > 0,
            "control: it was looked at"
        );
        assert_eq!(lab.cached(), [lab.built()]);
        let left = names_in(&temp).into_iter();
        let left: Vec<_> = left.filter(|name| name.starts_with("apvm-")).collect();
        assert!(left.is_empty(), "{left:?}");
    });
}

/// Shell code that packs the whole checkout into the plugin zip `target`, as
/// WP Rocket's build does. With git alone, so that it runs everywhere.
fn pack_checkout_into(target: &Path) -> String {
    format!(
        "git add --all --force && git archive --format=zip --prefix=wp-rocket/ \
         --output='{}' \"$(git write-tree)\"",
        target.display()
    )
}

#[test]
fn a_licensed_zip_in_the_clone_stays_out_of_its_next_uncommitted_build() {
    let name = "a_licensed_zip_in_the_clone_stays_out_of_its_next_uncommitted_build";
    in_own_temp_of(module_path!(), name, || {
        let runtime = runtime();
        for folder in ["", "out"] {
            let context = runtime.enter();
            let marks = TempDir::new().unwrap();
            let packed = marks.path().join("packed.zip");
            let builder = SourceBuilder {
                before_package: pack_checkout_into(&packed),
                plugin_zip: Some(packed),
                license_file: true,
                ..SourceBuilder::default()
            };
            let lab = Lab {
                fixture: Fixture::building(None, builder),
                out: TempDir::new().unwrap(),
                marks,
            };
            drop(context);
            let clone = lab.fixture.origin.path();
            std::fs::write(clone.join("wp-rocket.php"), FILES[0].1).unwrap();
            let source = LocalSource::new(clone).uncommitted(true);
            let build_into = |out: &Path| {
                BuildRequest::new("test", "HEAD", out)
                    .fork_approval(ForkApproval::Any)
                    .local(Some(source.clone()))
            };

            let out = clone.join(folder);
            let licensed = build_into(&out).license(Some(reseller()));
            runtime
                .block_on(lab.build(licensed, &NullReporter))
                .unwrap();
            let trap = out.join(LICENSED);
            assert!(holds(&std::fs::read(&trap).unwrap(), KEY), "control");
            // A zip without a key beside it is packed, as any file.
            std::fs::write(out.join("nested.zip"), zip_of(&FILES)).unwrap();

            // The clone made for the build, the copied changes and the zip are
            // all in this process's temp directory.
            let temp = std::env::temp_dir();
            let warnings = Mutex::new(Vec::new());
            let reporter = ClosureReporter::new(|event: &BuildEvent| {
                let holding = files_holding(&temp, KEY);
                assert_eq!(holding, std::slice::from_ref(&trap), "{event:?}");
                if let BuildEvent::Warning(warning) = event {
                    warnings.lock().unwrap().push(warning.clone());
                }
            });
            runtime
                .block_on(lab.build(build_into(lab.out.path()), &reporter))
                .unwrap();

            let plain = std::fs::read(lab.out.path().join(PLAIN)).unwrap();
            assert!(!holds(&plain, KEY));
            let entries = unzipped(&plain).unwrap();
            let zips = entries.iter().filter(|(name, _)| name.ends_with(".zip"));
            let zips: Vec<_> = zips.map(|(name, _)| Path::new(name)).collect();
            let nested = Path::new("wp-rocket").join(folder).join("nested.zip");
            assert_eq!(zips, [nested], "control: the checkout was packed");
            let skipped = Path::new(folder).join(LICENSED);
            let told = format!("Skipped '{}' (its name says", skipped.display());
            let warnings = warnings.lock().unwrap();
            let telling = warnings.iter().filter(|text| text.contains(&told));
            assert_eq!(telling.count(), 1, "{warnings:?}");
        }
    });
}

#[test]
fn neither_requests_nor_outputs_show_the_key() {
    let request = BuildRequest::new("wp-rocket", "main", "out");
    assert!(request.license.is_none(), "none by default");
    let request = request.license(Some(reseller()));
    let shown = format!("{request:?}");
    assert!(
        shown.contains("reseller") && !shown.contains(KEY),
        "{shown}"
    );
}

// ---- stopped ----------------------------------------------------------------

#[tokio::test]
async fn nothing_is_awaited_once_the_licensed_zip_is_delivered() {
    let lab = Lab::new();
    for (source, request, _) in sources(&lab) {
        lab.with_command(async |command| {
            let work = command.produce(request, &NullReporter, false);
            let produced = never_waits_after_delivery(lab.out.path(), work).await;
            produced.expect(source).finish(&NullReporter).await;
        })
        .await;
        assert_eq!(names_in(lab.out.path()), [LICENSED], "{source}");
        std::fs::remove_file(lab.out.path().join(LICENSED)).unwrap();
    }
}

#[test]
fn every_pause_of_a_licensed_build_is_in_a_limited_step() {
    must_end(|| {
        let runtime = runtime();
        runtime.block_on(async {
            let lab = Lab::new();
            let build = lab.licensed().no_cache(true);
            let steps = limited_steps(&lab.fixture, &lab.github(), build, false).await;
            let expected = [
                "resolve the reference",
                "clone",
                "check out",
                "package",
                "add the license",
            ];
            assert_eq!(steps, expected);
        });
    });
}

#[test]
fn stopped_at_any_pause_a_licensed_build_leaves_nothing_or_the_licensed_zip() {
    let name = "stopped_at_any_pause_a_licensed_build_leaves_nothing_or_the_licensed_zip";
    in_own_temp_of(module_path!(), name, || {
        let lab = {
            let runtime = runtime();
            let _context = runtime.enter();
            Lab::new()
        };
        let before = names_in(&std::env::temp_dir());
        // A build that is stored, and one that is found in the cache.
        for request in [lab.licensed().no_cache(true), lab.licensed()] {
            let stopped_at = |stop: &dyn Fn(&Reached) -> bool, place: &str| {
                let run = lab.build(request.clone(), &NullReporter);
                let ended = stop_when(stop, run);
                assert_eq!(names_in(&std::env::temp_dir()), before, "{place}");
                let delivered = names_in(lab.out.path());
                if delivered == [LICENSED] {
                    lab.assert_licensed(LICENSED, KEY);
                    std::fs::remove_file(lab.out.path().join(LICENSED)).unwrap();
                } else {
                    assert!(delivered.is_empty(), "{place}: {delivered:?}");
                    assert!(ended.is_none(), "{place}: ended without a zip");
                }
                assert!(
                    lab.cached().iter().all(|zip| *zip == lab.built()),
                    "{place}"
                );
                ended.map(Result::unwrap).is_none()
            };
            let mut pause = 1;
            while stopped_at(&|at| at.pauses == pause, &format!("pause {pause}")) {
                pause += 1;
            }
            let mut task = 1;
            while stopped_at(&|at| at.blocking == task, &format!("task {task}")) {
                task += 1;
            }
            assert!(task > 1, "control: it waited for the inspection");
        }
    });
}

#[tokio::test]
async fn a_licensed_build_stopped_at_its_build_limit_delivers_nothing() {
    let lab = Lab::new();
    // Stalls for good, so only the limit ends it, on any machine.
    std::fs::write(lab.marks.path().join(STALL), "").unwrap();
    let limits = BuildLimits {
        build: Some(Duration::from_millis(500)),
        step: None,
    };
    let recorder = Recorder::default();
    let stopped = lab.build(lab.licensed().limits(limits), &recorder).await;
    let error = failure(stopped);
    assert!(
        matches!(error, Error::BuildTimedOut { step: None, .. }),
        "{error:?}"
    );
    assert!(names_in(lab.out.path()).is_empty());
    assert!(recorder.successes().is_empty());
}

// ---- refused ----------------------------------------------------------------

/// The error of building `git_ref` of the real `project` with or without a
/// license, and all that was reported. GitHub answers nothing.
async fn refused(project: &str, git_ref: &str, license: Option<License>) -> (String, String) {
    let (cache, base) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let out = base.path().join("out");
    let registry = ProjectRegistry::with_known_projects();
    let config = Config::new(cache.path().to_path_buf());
    let github = client_routes(&[]);
    let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
    let command = BuildCommand::new(&github, &registry, &config, Some(store));
    let recorder = Recorder::default();
    let request = BuildRequest::new(project, git_ref, &out).license(license);
    let error = failure(command.execute(request, &recorder, false).await);
    assert!(!out.exists(), "nothing is delivered");
    (error.to_string(), recorder.text())
}

#[tokio::test]
async fn projects_without_a_license_are_refused_before_any_work() {
    for project in ["imagify", "backwpup"] {
        let (error, told) = refused(project, "branch:develop", Some(reseller())).await;
        let expected = LicenseError::NotSupported {
            project: project.into(),
        };
        assert_eq!(error, expected.to_string());
        assert_eq!(told, "[]");
    }
}

#[tokio::test]
async fn other_refusals_are_the_same_with_and_without_a_license() {
    // An unknown project, and one whose repository has no releases.
    for (project, git_ref) in [("nope", "branch:main"), ("wp-rocket", "release:3.17.4")] {
        let plain = refused(project, git_ref, None).await;
        let licensed = refused(project, git_ref, Some(reseller())).await;
        assert_eq!(licensed, plain, "{project}");
    }
}

#[tokio::test]
async fn a_warm_never_takes_a_license() {
    let lab = Lab::new();
    let result = lab
        .with_command(async |command| {
            let request = lab.licensed();
            command.execute(request, &NullReporter, true).await
        })
        .await;
    let error = failure(result);
    assert!(matches!(error, Error::Cache(_)), "{error:?}");
    assert_eq!(lab.runs(), 0);
}

/// Every way to say "in the cache", before any work, also with the cache off.
/// A zip in a build's own folder would be stored by `ArtifactStore::repair`
/// after the database is lost, and then served, key included.
#[tokio::test]
async fn a_licensed_build_into_the_cache_is_refused_before_any_work() {
    let lab = Lab::new();
    lab.build(lab.request(), &NullReporter).await.unwrap();
    let cache = lab.fixture.cache.path();
    let builds = lab.fixture.store.list_builds(None, None).unwrap();
    let stored = builds[0].artifacts[0].path.parent().unwrap();
    let base = TempDir::new().unwrap();
    let link = base.path().join("link");
    std::os::unix::fs::symlink(cache, &link).unwrap();
    let up = base.path().join("missing/../..");
    let cache_name = cache.file_name().unwrap();
    for out in [
        cache.to_path_buf(),
        stored.to_path_buf(),
        cache.join("a/new/folder"),
        link.clone(),
        link.join("new"),
        up.join(cache_name),
    ] {
        for no_cache in [false, true] {
            let mut request = lab.licensed().no_cache(no_cache);
            request.output_dir = out.clone();
            let recorder = Recorder::default();
            let error = failure(lab.build(request, &recorder).await);
            assert!(matches!(error, Error::Cache(_)), "{error:?}");
            let error = error.to_string();
            assert!(error.contains(&format!("'{}'", out.display())), "{error}");
            assert_eq!(recorder.text(), "[]");
        }
    }
    assert_eq!(lab.runs(), 1, "only the build that filled the cache");
    assert!(files_holding(cache, KEY).is_empty());
    assert_eq!(names_in(stored), [PLAIN]);
    assert!(!cache.join("a").exists() && !base.path().join("missing").exists());

    // Without a license it goes there as ever.
    let mut request = lab.request();
    request.output_dir = cache.join("out");
    lab.build(request, &NullReporter).await.unwrap();
}

#[tokio::test]
async fn a_zip_that_can_not_take_the_license_is_not_delivered() {
    let folder = [
        FILES[0],
        ("wp-rocket/licence-data.php/x", "a folder in its place"),
    ];
    for (zip, expected) in [
        (b"no zip".to_vec(), "invalid plugin package 'plugin.zip'"),
        (zip_of(&[("a/b.txt", "")]), "no PHP file directly in"),
        (zip_of(&folder), "is a folder in the built zip"),
    ] {
        let lab = Lab::packaging(&zip);
        let recorder = Recorder::default();
        let result = lab.build(lab.licensed(), &recorder).await;
        let error = failure(result).to_string();
        assert!(error.contains(expected), "{error}");
        for text in [&error, &recorder.text()] {
            assert!(
                !text.contains(KEY) && !text.contains(licensed::PREFIX),
                "{text}"
            );
        }
        assert!(names_in(lab.out.path()).is_empty(), "{expected}");
        assert!(recorder.successes().is_empty(), "{expected}");
    }
}

#[tokio::test]
async fn an_unusable_output_directory_is_named_and_gets_nothing() {
    let lab = Lab::new();
    let file = lab.out.path().join("file");
    std::fs::write(&file, "mine").unwrap();
    let taken = lab.out.path().join("dir");
    std::fs::create_dir_all(taken.join(LICENSED)).unwrap();
    for (out, named) in [(&file, file.clone()), (&taken, taken.join(LICENSED))] {
        let mut request = lab.licensed();
        request.output_dir = out.clone();
        let recorder = Recorder::default();
        let error = failure(lab.build(request, &recorder).await).to_string();
        assert!(error.contains(&format!("'{}'", named.display())), "{error}");
        assert!(!error.contains(KEY) && !error.contains(licensed::PREFIX));
        assert!(recorder.successes().is_empty());
    }
    assert_eq!(std::fs::read(&file).unwrap(), b"mine");
    assert_eq!(names_in(&taken), [LICENSED], "the folder that was there");
    assert!(names_in(&taken.join(LICENSED)).is_empty());
}

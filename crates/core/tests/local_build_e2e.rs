//! End-to-end tests of local-repository builds ([`BuildRequest::local`])
//! through the public `Apvm::build`, against real scratch repositories:
//! real `git` (open, resolve, trust, clone, checkout, overlay) and real
//! builder commands, no network.
//!
//! The artifact's bytes come from the checked-out tree, so they prove what
//! was built. Each test also guards the contract around it: the trust
//! check runs before anything is cloned or run, nothing reaches the cache,
//! and the user's repository is never written.
//!
//! Requires `git` and `sh` in `PATH`, so the file is Unix-gated.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use apvm_core::build::plugins::{BuildArtifact, Builder, VersionRequirement};
use apvm_core::build::progress::{BuildPhase, BuildStep};
use apvm_core::git::UntrustedReason;
use apvm_core::projects::Project;
use apvm_core::{
    Apvm, BuildContext, BuildEvent, BuildOutput, BuildPackageRequest, BuildRequest, Config, Error,
    ForkApproval, LocalOrigin, LocalSource, ProgressReporter, RefSource,
};

/// The registry identity of the test project (`github.com/test/fixture`).
const OWNER: &str = "test";
const REPO: &str = "fixture";
/// An `origin` URL that makes a fixture repository trusted.
const REGISTRY_URL: &str = "https://github.com/test/fixture.git";
const DATE: &str = "2025-01-01T10:00:00";

// ─────────────────────────────────────────────────────────────────────────────
// Test builders
// ─────────────────────────────────────────────────────────────────────────────

/// Packages `f` (and `u`, when present) as `plugin.zip`, so the bytes
/// reveal the built tree. Identified by `f`.
struct SourceBuilder;

/// Packages the build's working directory name (`basename "$PWD"`).
struct PwdBuilder;

/// Packages the credential variables its commands see (`unset` when
/// removed).
struct EnvBuilder;

/// Packages the names of all files in the checkout but `plugin.zip`, which
/// `find` may or may not see being made.
struct TreeBuilder;

/// Declares no identity files (as a builder without version files would).
struct AnonymousBuilder;

/// The `Builder` methods every test builder shares: one `package` command
/// (`script`), one `plugin.zip` artifact, a required version.
macro_rules! test_builder {
    ($name:ty, $script:expr, $identity:expr) => {
        impl Builder for $name {
            fn version_requirement(&self) -> VersionRequirement {
                VersionRequirement::Required
            }
            fn identity_files(&self) -> Vec<&'static str> {
                $identity
            }
            fn setup_commands(&self) -> Vec<BuildStep> {
                vec![]
            }
            fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
                vec![BuildStep::new("package", $script)]
            }
            fn artifacts(
                &self,
                _: &BuildContext,
                _: &str,
                _: &[&str],
            ) -> apvm_core::Result<Vec<BuildArtifact>> {
                Ok(vec![BuildArtifact {
                    variant_id: None,
                    source_path: "plugin.zip".to_string(),
                    target_name: "plugin.zip".to_string(),
                }])
            }
        }
    };
}

test_builder!(
    SourceBuilder,
    "cat f > plugin.zip; if [ -f u ]; then cat u >> plugin.zip; fi",
    vec!["f"]
);
test_builder!(PwdBuilder, "basename \"$PWD\" > plugin.zip", vec!["f"]);
test_builder!(
    EnvBuilder,
    "printf '%s|%s|%s' \"${GITHUB_TOKEN-unset}\" \"${NPM_TOKEN-unset}\" \"${SSH_AUTH_SOCK-unset}\" > plugin.zip",
    vec!["f"]
);
test_builder!(
    TreeBuilder,
    "find . -path ./.git -prune -o -type f ! -name plugin.zip -print | sort > plugin.zip",
    vec!["f"]
);
test_builder!(AnonymousBuilder, "cat f > plugin.zip", vec![]);
test_builder!(
    EolBuilder,
    "cat f g > plugin.zip; if [ -f u ]; then cat u >> plugin.zip; fi",
    vec!["f"]
);

/// Packages `f`, then `g`, then `u` (when present), to compare their line
/// endings.
struct EolBuilder;
test_builder!(
    CommittingBuilder,
    // The tests may run for another repository (in a git hook): git must see
    // the clone, and `--git-dir` keeps the commit out of the other all the same.
    "cat f > plugin.zip && test \"$(git rev-parse --git-dir)\" = .git && \
     git --git-dir=.git -c user.email=b@b -c user.name=b commit -q --allow-empty -m moved",
    vec!["f"]
);

/// Commits in the clone while building, so a HEAD read afterwards would
/// report that commit instead of the one checked out.
struct CommittingBuilder;

/// Delivers `f` as `plugin.zip` and declares the WordPress plugin `src`,
/// so `Apvm::build_package` can inspect and bind it.
struct PluginBuilder;

impl Builder for PluginBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        vec![BuildStep::new("package", "cat f > plugin.zip")]
    }
    fn artifacts(
        &self,
        _: &BuildContext,
        _: &str,
        _: &[&str],
    ) -> apvm_core::Result<Vec<BuildArtifact>> {
        Ok(vec![BuildArtifact {
            variant_id: None,
            source_path: "plugin.zip".to_string(),
            target_name: "plugin.zip".to_string(),
        }])
    }
    fn plugin_slug(&self, _: Option<&str>) -> Option<&'static str> {
        Some("src")
    }
}

/// Reporter that keeps every event, for timeline assertions.
#[derive(Default)]
struct Recorder(Mutex<Vec<BuildEvent>>);

impl ProgressReporter for Recorder {
    fn report(&self, event: &BuildEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

impl Recorder {
    /// Snapshot of every event received so far.
    fn events(&self) -> Vec<BuildEvent> {
        self.0.lock().unwrap().clone()
    }

    /// Whether `phase` was ever started.
    fn started(&self, phase: BuildPhase) -> bool {
        self.events()
            .iter()
            .any(|e| matches!(e, BuildEvent::PhaseStarted { phase: p, .. } if *p == phase))
    }

    /// Whether any build step started (a command ran).
    fn ran_a_step(&self) -> bool {
        self.events()
            .iter()
            .any(|e| matches!(e, BuildEvent::StepStarted { .. }))
    }

    /// Every warning's text.
    fn warnings(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                BuildEvent::Warning(text) => Some(text),
                _ => None,
            })
            .collect()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Fixtures
// ─────────────────────────────────────────────────────────────────────────────

/// Run git in `dir` with a fixed identity and date; returns trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = apvm_core::git::command()
        .args([
            "-c",
            "user.email=test@apvm.dev",
            "-c",
            "user.name=apvm-test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .env("GIT_COMMITTER_DATE", DATE)
        .env("GIT_AUTHOR_DATE", DATE)
        .current_dir(dir)
        .output()
        .expect("failed to spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Commit `f` = `content`.
fn commit(dir: &Path, content: &str) {
    std::fs::write(dir.join("f"), content).unwrap();
    git(dir, &["add", "f"]);
    git(dir, &["commit", "-qm", content]);
}

/// A repository in `parent/name` on `main`: `one` (annotated tag
/// `v1.0.0`), `two` (branch `feature`), `three` (`main`, HEAD). With
/// `trusted`, `origin` is the registry repository; otherwise there is no
/// `origin`.
fn repo_in(parent: &Path, name: &str, trusted: bool) -> PathBuf {
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "--quiet", "--initial-branch=main"]);
    commit(&dir, "one");
    git(&dir, &["tag", "-a", "v1.0.0", "-m", "v1"]);
    commit(&dir, "two");
    git(&dir, &["branch", "feature"]);
    commit(&dir, "three");
    if trusted {
        git(&dir, &["remote", "add", "origin", REGISTRY_URL]);
    }
    dir
}

/// Holds a fixture's temporary directories alive.
struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    cache: PathBuf,
    out: PathBuf,
}

/// A fixture with a repository named `name` and paths for the cache (set
/// up by `Apvm`) and the output directory (not created yet).
fn fixture(name: &str, trusted: bool) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = repo_in(tmp.path(), name, trusted);
    let cache = tmp.path().join("cache");
    let out = tmp.path().join("out");
    Fixture {
        _tmp: tmp,
        repo,
        cache,
        out,
    }
}

/// An `Apvm` with one project `src` (`github.com/test/fixture`) built by
/// `builder`, caching into `cache`.
fn apvm_for(cache: &Path, builder: Box<dyn Builder>, is_private: bool) -> Apvm {
    let mut apvm = Apvm::new_empty(Config::new(cache.to_path_buf())).unwrap();
    apvm.register_project(Project {
        name: "src".to_string(),
        repo_url: REGISTRY_URL.to_string(),
        owner: OWNER.to_string(),
        repo: REPO.to_string(),
        default_branch: "main".to_string(),
        is_private,
        has_releases: false,
        builder,
    });
    apvm
}

/// A local build request of `git_ref` from `fx`'s repository.
fn request(fx: &Fixture, git_ref: &str, uncommitted: bool) -> BuildRequest {
    BuildRequest::new("src", git_ref, &fx.out)
        .version(Some("1.0.0".to_string()))
        .local(Some(LocalSource::new(&fx.repo).uncommitted(uncommitted)))
}

/// Build `request` from `fx` with `builder` (public project), and require
/// the build to leave the cache exactly as the `Apvm` set it up, whatever
/// the outcome ([`cache_state`]).
async fn build(
    fx: &Fixture,
    builder: Box<dyn Builder>,
    request: BuildRequest,
    reporter: &Recorder,
) -> apvm_core::Result<BuildOutput> {
    let apvm = apvm_for(&fx.cache, builder, false);
    let before = cache_state(&fx.cache);
    let outcome = apvm.build(request, reporter).await;
    assert_eq!(
        cache_state(&fx.cache),
        before,
        "the build touched the cache"
    );
    outcome
}

/// Every entry under `cache` with its bytes and mtime (empty when it does
/// not exist), sorted: equal snapshots mean nothing was written.
fn cache_state(cache: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut entries = Vec::new();
    let Ok(dir) = std::fs::read_dir(cache) else {
        return entries;
    };
    for entry in dir {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.extend(cache_state(&path));
            continue;
        }
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        entries.push((path.clone(), std::fs::read(&path).unwrap(), modified));
    }
    entries.sort();
    entries
}

/// The single delivered artifact's contents.
fn delivered(output: &BuildOutput) -> String {
    assert_eq!(output.result.artifacts.len(), 1, "{:?}", output.result);
    std::fs::read_to_string(&output.result.artifacts[0].path).unwrap()
}

/// The full SHA `rev` names in `repo`.
fn sha_of(repo: &Path, rev: &str) -> String {
    git(repo, &["rev-parse", &format!("{rev}^{{commit}}")])
}

/// The work-tree root git reports (`/tmp` may be a symlink).
fn root_of(repo: &Path) -> PathBuf {
    PathBuf::from(git(repo, &["rev-parse", "--show-toplevel"]))
}

/// What a test can observe of the user's repository: index bytes and
/// mtime, `status` (read without refreshing the index), and every ref.
fn source_state(repo: &Path) -> (Vec<u8>, std::time::SystemTime, String, String) {
    let index = repo.join(".git/index");
    let status = apvm_core::git::command()
        .args(["status", "--porcelain", "--untracked-files=all"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(status.status.success());
    (
        std::fs::read(&index).unwrap(),
        std::fs::metadata(&index).unwrap().modified().unwrap(),
        String::from_utf8_lossy(&status.stdout).into_owned(),
        git(repo, &["for-each-ref"]),
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// What gets built
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn builds_head_a_branch_a_tag_and_a_sha_exactly() {
    let fx = fixture("repo", true);
    let two = sha_of(&fx.repo, "feature");
    let cases = [
        (
            "HEAD",
            "three",
            RefSource::Commit(sha_of(&fx.repo, "HEAD")),
            "main",
        ),
        (
            "feature",
            "two",
            RefSource::Branch("feature".into()),
            "feature",
        ),
        ("v1.0.0", "one", RefSource::Tag("v1.0.0".into()), "v1.0.0"),
        (&two[..10], "two", RefSource::Commit(two.clone()), "feature"),
    ];
    for (git_ref, content, source, rev) in cases {
        let _ = std::fs::remove_dir_all(&fx.out);
        let rec = Recorder::default();
        let output = build(
            &fx,
            Box::new(SourceBuilder),
            request(&fx, git_ref, false),
            &rec,
        )
        .await
        .unwrap_or_else(|e| panic!("{git_ref}: {e}"));

        assert_eq!(delivered(&output), content, "{git_ref}");
        assert_eq!(*output.source(), source, "{git_ref}");
        assert_eq!(output.commit, sha_of(&fx.repo, rev), "{git_ref}");
        assert_eq!(output.commit_short, output.commit[..7]);
        assert_eq!(output.result.artifacts[0].path, fx.out.join("plugin.zip"));
        assert!(!output.from_cache());
        assert_eq!(
            output.local,
            Some(LocalOrigin {
                repo_dir: root_of(&fx.repo),
                uncommitted: false,
            })
        );
    }
}

#[tokio::test]
async fn labels_follow_the_local_ref_kind() {
    let fx = fixture("repo", true);
    let rec = Recorder::default();
    let branch = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "branch:feature", false),
        &rec,
    )
    .await
    .unwrap();
    assert_eq!(branch.branch, "feature");
    assert_eq!(
        branch.description(),
        format!("branch 'feature' @ {}", branch.commit_short)
    );
    let tag = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "tag:v1.0.0", false),
        &rec,
    )
    .await
    .unwrap();
    assert_eq!(tag.branch, "tag/v1.0.0");
}

#[tokio::test]
async fn a_subdirectory_builds_its_repository() {
    let fx = fixture("repo", true);
    std::fs::create_dir(fx.repo.join("sub")).unwrap();
    let req = BuildRequest::new("src", "HEAD", &fx.out)
        .version(Some("1.0.0".to_string()))
        .local(Some(LocalSource::new(fx.repo.join("sub"))));

    let output = build(&fx, Box::new(SourceBuilder), req, &Recorder::default())
        .await
        .unwrap();

    assert_eq!(delivered(&output), "three");
    assert_eq!(output.local.unwrap().repo_dir, root_of(&fx.repo));
}

#[tokio::test]
async fn uncommitted_changes_include_edits_and_untracked_files_on_head() {
    let fx = fixture("repo", true);
    std::fs::write(fx.repo.join("f"), "edited").unwrap();
    std::fs::write(fx.repo.join("u"), "+untracked").unwrap();
    std::fs::write(fx.repo.join(".gitignore"), "ignored\n").unwrap();
    std::fs::write(fx.repo.join("ignored"), "never").unwrap();
    let before = source_state(&fx.repo);
    let rec = Recorder::default();

    let output = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", true),
        &rec,
    )
    .await
    .unwrap();

    assert_eq!(delivered(&output), "edited+untracked");
    // The commit is still HEAD's: the edits ride on top of it.
    assert_eq!(output.commit, sha_of(&fx.repo, "HEAD"));
    assert!(output.local.as_ref().unwrap().uncommitted);
    let summary = rec
        .warnings()
        .into_iter()
        .find(|w| w.starts_with("Building with uncommitted changes"))
        .expect("the overlay summary is reported");
    assert!(summary.contains("1 modified"), "{summary}");
    assert!(summary.contains("2 untracked files"), "{summary}");
    assert_eq!(
        source_state(&fx.repo),
        before,
        "the source repository changed"
    );
}

/// A zip with a license key, lying in the clone (`apvm build` delivers to
/// the current directory), must not be packed by the next build.
#[tokio::test]
async fn licensed_zips_in_the_repository_never_reach_the_build() {
    let fx = fixture("repo", true);
    let zips = ["staged-licensed-qa.zip", "out/untracked-licensed-qa.zip"];
    std::fs::create_dir(fx.repo.join("out")).unwrap();
    for zip in zips {
        std::fs::write(fx.repo.join(zip), "fakekey1").unwrap();
    }
    std::fs::write(fx.repo.join("out/u.zip"), "plain").unwrap();
    git(&fx.repo, &["add", zips[0]]);
    let rec = Recorder::default();

    let builder = Box::new(TreeBuilder);
    let output = build(&fx, builder, request(&fx, "HEAD", true), &rec)
        .await
        .unwrap();

    assert_eq!(delivered(&output), "./f\n./out/u.zip\n");
    let expected = zips.map(|zip| {
        format!(
            "Skipped '{zip}' (its name says that it holds a license key, which must not end \
             up in a build)"
        )
    });
    assert_eq!(rec.warnings()[..2], expected);
}

#[tokio::test]
async fn uncommitted_on_a_ref_that_is_not_head_is_refused_before_cloning() {
    let fx = fixture("repo", true);
    std::fs::write(fx.repo.join("f"), "edited").unwrap();
    let rec = Recorder::default();

    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "feature", true),
        &rec,
    )
    .await
    .expect_err("uncommitted changes apply to HEAD only");

    let Error::LocalRepo { reason, .. } = &err else {
        panic!("expected LocalRepo, got {err:?}");
    };
    assert!(
        reason.contains("can build uncommitted changes only on top of HEAD's commit"),
        "{reason}"
    );
    assert!(!rec.started(BuildPhase::Clone), "nothing may be cloned");
    assert!(!fx.out.exists());
}

#[tokio::test]
async fn another_projects_repository_is_refused() {
    let fx = fixture("repo", true);
    git(&fx.repo, &["rm", "-q", "f"]);
    std::fs::write(fx.repo.join("other.php"), "x").unwrap();
    git(&fx.repo, &["add", "other.php"]);
    git(&fx.repo, &["commit", "-qm", "not this plugin"]);
    let rec = Recorder::default();

    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &rec,
    )
    .await
    .expect_err("identity file missing");

    let Error::LocalRepo { reason, .. } = &err else {
        panic!("expected LocalRepo, got {err:?}");
    };
    assert!(reason.contains("is not a src repository"), "{reason}");
    assert!(reason.contains('f'), "{reason}");
    assert!(!rec.ran_a_step(), "no build command may run");
}

#[tokio::test]
async fn a_builder_without_identity_files_is_refused() {
    let fx = fixture("repo", true);
    let rec = Recorder::default();

    let err = build(
        &fx,
        Box::new(AnonymousBuilder),
        request(&fx, "HEAD", false),
        &rec,
    )
    .await
    .expect_err("no identity files");

    assert!(
        matches!(&err, Error::LocalRepo { reason, .. } if reason.contains("declares no identity files")),
        "{err:?}"
    );
    assert!(!rec.ran_a_step());
}

#[tokio::test]
async fn a_directory_name_with_shell_metacharacters_builds_in_a_registry_named_clone() {
    let fx = fixture("my repo;x", true);

    let output = build(
        &fx,
        Box::new(PwdBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .unwrap();

    assert_eq!(delivered(&output).trim(), REPO);
}

#[tokio::test]
async fn a_private_project_without_a_token_still_builds_locally() {
    let fx = fixture("repo", true);
    let apvm = apvm_for(&fx.cache, Box::new(SourceBuilder), true);

    let output = apvm
        .build(request(&fx, "HEAD", false), &Recorder::default())
        .await
        .expect("no token is needed: nothing is fetched from GitHub");

    assert_eq!(delivered(&output), "three");
}

#[tokio::test]
async fn the_timeline_reports_the_ref_then_clone_checkout_and_build() {
    let fx = fixture("repo", true);
    let rec = Recorder::default();

    build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &rec,
    )
    .await
    .unwrap();

    let events = rec.events();
    let position = |want: &dyn Fn(&BuildEvent) -> bool| {
        events
            .iter()
            .position(want)
            .unwrap_or_else(|| panic!("missing event in {events:?}"))
    };
    let resolved = position(&|e| matches!(e, BuildEvent::ReferenceResolved { .. }));
    let clone = position(&|e| {
        matches!(
            e,
            BuildEvent::PhaseStarted {
                phase: BuildPhase::Clone,
                ..
            }
        )
    });
    let checkout = position(&|e| {
        matches!(
            e,
            BuildEvent::PhaseStarted {
                phase: BuildPhase::Checkout,
                ..
            }
        )
    });
    let step = position(&|e| matches!(e, BuildEvent::StepStarted { .. }));
    let done = position(&|e| matches!(e, BuildEvent::BuildSucceeded { .. }));
    assert!(resolved < clone && clone < checkout && checkout < step && step < done);
    // Never the cache, never GitHub.
    assert!(!rec.started(BuildPhase::Cache));
    assert!(!rec.started(BuildPhase::Preflight));
    let message = events.iter().find_map(|e| match e {
        BuildEvent::PhaseStarted {
            phase: BuildPhase::Clone,
            message,
        } => Some(message.clone()),
        _ => None,
    });
    assert!(
        message.is_some_and(|m| m.contains("Cloning local repository")),
        "{events:?}"
    );
}

#[tokio::test]
async fn control_characters_in_the_path_are_escaped_in_messages() {
    let fx = fixture("repo\u{1b}[31m", true);
    let rec = Recorder::default();

    build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &rec,
    )
    .await
    .unwrap();

    for event in rec.events() {
        if let BuildEvent::PhaseStarted { message, .. } = event {
            assert!(!message.contains('\u{1b}'), "raw escape in {message:?}");
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Trust
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_untrusted_repository_is_refused_before_anything_is_cloned_or_run() {
    let fx = fixture("repo", false);
    let rec = Recorder::default();

    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &rec,
    )
    .await
    .expect_err("no origin: untrusted");

    let Error::LocalRepoNotTrusted {
        path,
        origin,
        reason,
        commit,
        ..
    } = &err
    else {
        panic!("expected LocalRepoNotTrusted, got {err:?}");
    };
    assert_eq!(*path, root_of(&fx.repo));
    assert_eq!(*origin, None);
    assert_eq!(**reason, UntrustedReason::NoOrigin);
    assert_eq!(*commit, sha_of(&fx.repo, "HEAD"));
    assert!(!rec.started(BuildPhase::Clone), "nothing may be cloned");
    assert!(!rec.ran_a_step(), "nothing may run");
    assert!(!fx.out.exists());
}

#[tokio::test]
async fn an_untrusted_repository_is_refused_before_the_uncommitted_snapshot() {
    let fx = fixture("repo", false);
    // A symlink escaping the repository: a snapshot would refuse it, so the
    // trust refusal proves the snapshot never ran.
    std::os::unix::fs::symlink("/etc/passwd", fx.repo.join("leak")).unwrap();
    git(&fx.repo, &["add", "leak"]);

    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", true),
        &Recorder::default(),
    )
    .await
    .expect_err("untrusted");

    assert!(matches!(err, Error::LocalRepoNotTrusted { .. }), "{err:?}");
}

#[tokio::test]
async fn an_approval_of_another_commit_is_refused_trusted_or_not() {
    // The approved commit is no longer the ref's (e.g. HEAD moved between
    // the question and the answer): refused, even when the repository is
    // trusted now, so a commit the caller never saw is never built.
    for trusted in [false, true] {
        let fx = fixture("repo", trusted);
        let approved = sha_of(&fx.repo, "feature");
        let req = request(&fx, "HEAD", false).fork_approval(ForkApproval::Commit(approved));
        let rec = Recorder::default();

        let err = build(&fx, Box::new(SourceBuilder), req, &rec)
            .await
            .expect_err("stale approval");

        let Error::LocalApprovalStale {
            path,
            approved,
            current,
        } = &err
        else {
            panic!("trusted={trusted}: expected LocalApprovalStale, got {err:?}");
        };
        let root = root_of(&fx.repo);
        assert_eq!(*path, root);
        let head = sha_of(&fx.repo, "HEAD");
        let feature = sha_of(&fx.repo, "feature");
        assert_eq!(*approved, feature, "as given");
        assert_eq!(*current, head);
        assert_eq!(
            err.to_string(),
            format!(
                "Local repository '{}' changed since you approved it ({} → {}); run the \
                 command again",
                root.display(),
                &feature[..7],
                &head[..7]
            ),
            "trusted={trusted}"
        );
        assert!(!rec.started(BuildPhase::Clone), "nothing may be cloned");
        assert!(!fx.out.exists());
    }
}

#[tokio::test]
async fn an_approval_of_the_built_commit_builds_a_trusted_repository() {
    let fx = fixture("repo", true);
    let req =
        request(&fx, "HEAD", false).fork_approval(ForkApproval::Commit(sha_of(&fx.repo, "HEAD")));
    let output = build(&fx, Box::new(SourceBuilder), req, &Recorder::default())
        .await
        .expect("the approval names the built commit");
    assert_eq!(delivered(&output), "three");
}

#[tokio::test]
async fn uncommitted_on_a_ref_that_is_not_head_is_refused_before_the_trust_check() {
    // Untrusted (no origin) and not HEAD: the HEAD rule answers first, so
    // nobody is asked to approve a build that could not run anyway.
    let fx = fixture("repo", false);
    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD~1", true),
        &Recorder::default(),
    )
    .await
    .expect_err("uncommitted changes apply to HEAD only");

    let Error::LocalRepo { reason, .. } = &err else {
        panic!("expected LocalRepo before LocalRepoNotTrusted, got {err:?}");
    };
    assert!(reason.contains("only on top of HEAD's commit"), "{reason}");
}

#[tokio::test]
async fn an_approved_untrusted_repository_builds() {
    let fx = fixture("repo", false);
    for approval in [
        ForkApproval::Commit(sha_of(&fx.repo, "HEAD").to_uppercase()),
        ForkApproval::Any,
    ] {
        let req = request(&fx, "HEAD", false).fork_approval(approval.clone());
        let output = build(&fx, Box::new(SourceBuilder), req, &Recorder::default())
            .await
            .unwrap_or_else(|e| panic!("{approval:?}: {e}"));
        assert_eq!(delivered(&output), "three");
    }
}

/// Runs in a child process ([`credentials_in_a_child_process`]) whose
/// environment holds credentials: an approved untrusted repository builds
/// without them, a trusted one keeps them. A no-op in a normal run.
#[tokio::test]
async fn credentials_child() {
    if std::env::var_os("APVM_LOCAL_E2E_CHILD").is_none() {
        return;
    }
    let untrusted = fixture("repo", false);
    let req = request(&untrusted, "HEAD", false).fork_approval(ForkApproval::Any);
    let stripped = build(&untrusted, Box::new(EnvBuilder), req, &Recorder::default())
        .await
        .unwrap();
    assert_eq!(delivered(&stripped), "unset|unset|unset");

    let trusted = fixture("repo", true);
    let kept = build(
        &trusted,
        Box::new(EnvBuilder),
        request(&trusted, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .unwrap();
    assert_eq!(delivered(&kept), "ghp_marker|npm_marker|/tmp/agent.sock");
}

#[test]
fn credentials_in_a_child_process() {
    // A child process: setting variables in this one would race the other
    // tests (and is `unsafe`).
    run_child(
        "credentials_child",
        "APVM_LOCAL_E2E_CHILD",
        ChildGit {
            env: &[
                ("GITHUB_TOKEN", "ghp_marker"),
                ("NPM_TOKEN", "npm_marker"),
                ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
            ],
            ..ChildGit::default()
        },
    );
}

/// Runs in a child process ([`a_global_default_remote_name_in_a_child_process`])
/// whose global git config renames the clone's default remote. A no-op in
/// a normal run.
#[tokio::test]
async fn default_remote_name_child() {
    if std::env::var_os("APVM_LOCAL_E2E_REMOTE_CHILD").is_none() {
        return;
    }
    let fx = fixture("repo", true);
    let output = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .expect("a renamed default remote must not break local builds");
    assert_eq!(delivered(&output), "three");
}

#[test]
fn a_global_default_remote_name_in_a_child_process() {
    run_child(
        "default_remote_name_child",
        "APVM_LOCAL_E2E_REMOTE_CHILD",
        ChildGit {
            config: "[clone]\n\tdefaultRemoteName = upstream\n",
            ..ChildGit::default()
        },
    );
}

/// What a child process's git sees ([`run_child`]); the default is no
/// global config, no global attributes and no extra variables.
#[derive(Default)]
struct ChildGit<'a> {
    /// The global git config's content (`GIT_CONFIG_GLOBAL`).
    config: &'a str,
    /// The global attributes file at its default place
    /// (`$XDG_CONFIG_HOME/git/attributes`), if any.
    attributes: Option<&'a str>,
    /// Extra environment variables.
    env: &'a [(&'a str, &'a str)],
}

/// Runs the test `child` (a no-op unless `flag` is set) in a child process
/// with `flag` set and git isolated from this machine (`GIT_CONFIG_NOSYSTEM`,
/// a temp `HOME` and `XDG_CONFIG_HOME`) apart from `git`, and requires it to
/// run and pass: "1 passed", so a renamed child fails instead of running
/// nothing. A child process, as setting variables in this one would race
/// the other tests. The child is this test binary, which needs no
/// `RUSTUP_HOME`/`CARGO_HOME`.
fn run_child(child: &str, flag: &str, git: ChildGit) {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("gitconfig");
    std::fs::write(&config, git.config).unwrap();
    let (home, xdg) = (tmp.path().join("home"), tmp.path().join("xdg"));
    std::fs::create_dir_all(xdg.join("git")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    if let Some(attributes) = git.attributes {
        std::fs::write(xdg.join("git/attributes"), attributes).unwrap();
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", child, "--test-threads=1"])
        .env(flag, "1")
        .env("GIT_CONFIG_GLOBAL", &config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .envs(git.env.iter().copied())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{child} failed or did not run:\n{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs in a child process ([`a_global_reject_shallow_in_a_child_process`])
/// whose global git config sets `clone.rejectShallow`: a shallow source
/// still builds a branch. A no-op in a normal run.
#[tokio::test]
async fn reject_shallow_child() {
    if std::env::var_os("APVM_LOCAL_E2E_SHALLOW_CHILD").is_none() {
        return;
    }
    let fx = fixture("upstream", false);
    let parent = fx.repo.parent().unwrap();
    let url = format!("file://{}", fx.repo.display());
    git(parent, &["clone", "-q", "--depth", "1", &url, "shallow"]);
    let shallow = parent.join("shallow");
    git(&shallow, &["remote", "set-url", "origin", REGISTRY_URL]);
    let fx = Fixture {
        repo: shallow,
        ..fx
    };
    let output = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "main", false),
        &Recorder::default(),
    )
    .await
    .expect("a global clone.rejectShallow must not refuse a shallow source");
    assert_eq!(delivered(&output), "three");
}

#[test]
fn a_global_reject_shallow_in_a_child_process() {
    run_child(
        "reject_shallow_child",
        "APVM_LOCAL_E2E_SHALLOW_CHILD",
        ChildGit {
            config: "[clone]\n\trejectShallow = true\n",
            ..ChildGit::default()
        },
    );
}

/// Runs in a child process ([`a_global_autocrlf_in_a_child_process`])
/// whose global git config sets `core.autocrlf=true` and `core.eol=crlf`,
/// and whose global attributes file sets `* text eol=crlf`: committed LF
/// text (`f`, and `g` marked `text=auto`) is built with LF,
/// and so are uncommitted edits of a CRLF work tree (the patch is
/// normalized) and an LF untracked file. A no-op in a normal run.
#[tokio::test]
async fn autocrlf_child() {
    if std::env::var_os("APVM_LOCAL_E2E_AUTOCRLF_CHILD").is_none() {
        return;
    }
    let fx = fixture("repo", true);
    std::fs::write(fx.repo.join(".gitattributes"), "g text=auto\n").unwrap();
    std::fs::write(fx.repo.join("g"), "x\ny\n").unwrap();
    std::fs::write(fx.repo.join("f"), "a\nb\n").unwrap();
    git(&fx.repo, &["add", ".gitattributes", "f", "g"]);
    git(&fx.repo, &["commit", "-qm", "lf"]);
    let committed = build(
        &fx,
        Box::new(EolBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .expect("committed build");
    assert_eq!(delivered(&committed), "a\nb\nx\ny\n");

    // A work tree as autocrlf checks it out, plus an added line.
    std::fs::write(fx.repo.join("f"), "a\r\nb\r\nc\r\n").unwrap();
    std::fs::write(fx.repo.join("u"), "u\n").unwrap();
    std::fs::remove_dir_all(&fx.out).unwrap();
    let uncommitted = build(
        &fx,
        Box::new(EolBuilder),
        request(&fx, "HEAD", true),
        &Recorder::default(),
    )
    .await
    .expect("uncommitted build");
    assert_eq!(delivered(&uncommitted), "a\nb\nc\nx\ny\nu\n");
}

#[test]
fn a_global_autocrlf_in_a_child_process() {
    run_child(
        "autocrlf_child",
        "APVM_LOCAL_E2E_AUTOCRLF_CHILD",
        ChildGit {
            config: "[core]\n\tautocrlf = true\n\teol = crlf\n",
            attributes: Some("* text eol=crlf\n"),
            ..ChildGit::default()
        },
    );
}

#[tokio::test]
async fn the_reported_commit_is_the_checked_out_one_whatever_the_build_does() {
    let fx = fixture("repo", true);

    let output = build(
        &fx,
        Box::new(CommittingBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .unwrap();

    assert_eq!(output.commit, sha_of(&fx.repo, "HEAD"));
}

#[tokio::test]
async fn a_trusted_origin_needs_no_approval() {
    let fx = fixture("repo", true);
    // Default approval: Deny.
    let output = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .expect("the registry repository is trusted");
    assert_eq!(delivered(&output), "three");
}

#[tokio::test]
async fn a_foreign_origin_is_untrusted() {
    let fx = fixture("repo", false);
    git(
        &fx.repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/someone/fixture.git",
        ],
    );

    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .expect_err("foreign origin");

    let Error::LocalRepoNotTrusted { origin, .. } = &err else {
        panic!("expected LocalRepoNotTrusted, got {err:?}");
    };
    assert_eq!(
        origin.as_deref(),
        Some("https://github.com/someone/fixture.git")
    );
}

/// A fixture whose `origin` is `origin` (instead of the registry URL).
fn fixture_with_origin(origin: &str) -> Fixture {
    let fx = fixture("repo", false);
    git(&fx.repo, &["remote", "add", "origin", origin]);
    fx
}

#[tokio::test]
async fn another_repository_of_the_owner_needs_no_approval() {
    // S16: any github.com repository of the registry owner, any URL form.
    for origin in [
        "git@github.com:test/fixture-ghsa-fork.git",
        "ssh://git@github.com/TEST/other.git",
        "https://github.com/test/other",
    ] {
        let fx = fixture_with_origin(origin);
        let output = build(
            &fx,
            Box::new(SourceBuilder),
            request(&fx, "HEAD", false),
            &Recorder::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{origin}: {e}"));
        assert_eq!(delivered(&output), "three", "{origin}");
    }
}

#[tokio::test]
async fn a_branch_tracking_another_repository_of_the_owner_needs_no_approval() {
    let fx = fixture("repo", true);
    git(
        &fx.repo,
        &[
            "remote",
            "add",
            "adv",
            "https://github.com/test/fixture-ghsa-fork.git",
        ],
    );
    git(&fx.repo, &["config", "branch.main.remote", "adv"]);
    git(&fx.repo, &["config", "branch.main.merge", "refs/heads/fix"]);

    let output = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &Recorder::default(),
    )
    .await
    .expect("tracking an owner's repository is trusted");
    assert_eq!(delivered(&output), "three");
}

#[tokio::test]
async fn a_pr_checkout_of_another_repository_of_the_owner_is_untrusted() {
    // The owner's repository may serve a PR head written in an outside fork.
    let fx = fixture_with_origin("git@github.com:test/other.git");
    git(&fx.repo, &["config", "branch.main.remote", "origin"]);
    git(
        &fx.repo,
        &["config", "branch.main.merge", "refs/pull/7/head"],
    );
    let rec = Recorder::default();

    let err = build(
        &fx,
        Box::new(SourceBuilder),
        request(&fx, "HEAD", false),
        &rec,
    )
    .await
    .expect_err("a PR checkout");

    let Error::LocalRepoNotTrusted { reason, .. } = &err else {
        panic!("expected LocalRepoNotTrusted, got {err:?}");
    };
    assert_eq!(
        **reason,
        UntrustedReason::PullRequestCheckout {
            branch: "main".to_string(),
            pr: 7
        }
    );
    assert!(!rec.started(BuildPhase::Clone), "nothing may be cloned");
    assert!(!rec.ran_a_step(), "nothing may run");
}

#[tokio::test]
async fn a_lookalike_owner_is_untrusted() {
    for origin in [
        "https://github.com/test-x/fixture.git",
        "https://github.com/testx/fixture.git",
        "https://www.github.com/test/fixture.git",
    ] {
        let fx = fixture_with_origin(origin);
        let err = build(
            &fx,
            Box::new(SourceBuilder),
            request(&fx, "HEAD", false),
            &Recorder::default(),
        )
        .await
        .expect_err(origin);
        assert!(
            matches!(&err, Error::LocalRepoNotTrusted { reason, .. }
                if matches!(**reason, UntrustedReason::ForeignOrigin { .. })),
            "{origin}: {err:?}"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The user's repository and the cache
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_source_repository_and_the_cache_are_never_touched() {
    let fx = fixture("repo", true);
    // A stat-dirty tracked file: what an index refresh would rewrite.
    std::fs::write(fx.repo.join("f"), "three").unwrap();
    let before = source_state(&fx.repo);

    for (git_ref, uncommitted) in [("HEAD", false), ("feature", false), ("HEAD", true)] {
        let _ = std::fs::remove_dir_all(&fx.out);
        build(
            &fx,
            Box::new(SourceBuilder),
            request(&fx, git_ref, uncommitted),
            &Recorder::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{git_ref}: {e}"));
    }

    assert_eq!(source_state(&fx.repo), before);
}

#[tokio::test]
async fn a_local_build_never_opens_the_cache() {
    let fx = fixture("repo", true);
    let apvm = apvm_for(&fx.cache, Box::new(SourceBuilder), false);
    // Opening the cache (as every registry build does) would create it again.
    std::fs::remove_dir_all(&fx.cache).unwrap();

    apvm.build(request(&fx, "HEAD", false), &Recorder::default())
        .await
        .unwrap();

    assert!(!fx.cache.exists(), "the build opened the cache");
}

#[tokio::test]
async fn a_non_repository_directory_is_a_local_repo_error() {
    let tmp = tempfile::tempdir().unwrap();
    let req = BuildRequest::new("src", "HEAD", tmp.path().join("out"))
        .local(Some(LocalSource::new(tmp.path())));

    let err = apvm_for(&tmp.path().join("cache"), Box::new(SourceBuilder), false)
        .build(req, &Recorder::default())
        .await
        .expect_err("not a repository");

    assert!(
        matches!(&err, Error::LocalRepo { reason, .. } if reason.contains("not in a git repository")),
        "{err:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Install builds (`Apvm::build_package` with `BuildPackageRequest::local`)
// ─────────────────────────────────────────────────────────────────────────────

/// The bytes of a WordPress plugin zip `src/src.php` (version 1.0.0).
fn plugin_zip() -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("src/src.php", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"<?php\n/**\n * Plugin Name: Src\n * Version: 1.0.0\n */\n")
        .unwrap();
    zip.finish().unwrap().into_inner()
}

/// Commit [`plugin_zip`] as `f` in `fx`'s repository (so [`PluginBuilder`]
/// delivers it); returns its bytes.
fn commit_plugin_zip(fx: &Fixture) -> Vec<u8> {
    let bytes = plugin_zip();
    std::fs::write(fx.repo.join("f"), &bytes).unwrap();
    git(&fx.repo, &["add", "f"]);
    git(&fx.repo, &["commit", "-qm", "plugin"]);
    bytes
}

/// An install build of `HEAD` from `fx`'s repository.
fn package_request(fx: &Fixture) -> BuildPackageRequest {
    BuildPackageRequest::new("src", "HEAD")
        .version(Some("1.0.0".to_string()))
        .local(Some(LocalSource::new(&fx.repo)))
}

#[tokio::test]
async fn an_install_build_packages_a_local_repository_without_the_cache() {
    let fx = fixture("repo", true);
    let zip = commit_plugin_zip(&fx);
    let apvm = apvm_for(&fx.cache, Box::new(PluginBuilder), false);
    let before = cache_state(&fx.cache);

    let built = apvm
        .build_package(package_request(&fx), &Recorder::default())
        .await
        .expect("a trusted local repository builds");

    // The artifact is inspected and bound to the declared plugin.
    let [package] = built.packages() else {
        panic!("one package expected: {:?}", built.packages());
    };
    assert_eq!(package.slug(), "src");
    assert!(package.path().starts_with(built.dir()));
    assert_eq!(std::fs::read(package.path()).unwrap(), zip);
    let output = built.output();
    assert_eq!(output.commit, sha_of(&fx.repo, "HEAD"));
    assert!(!output.from_cache());
    assert_eq!(
        output.local,
        Some(LocalOrigin {
            repo_dir: root_of(&fx.repo),
            uncommitted: false,
        })
    );
    assert_eq!(
        cache_state(&fx.cache),
        before,
        "the build touched the cache"
    );
}

#[tokio::test]
async fn an_install_build_of_an_untrusted_repository_is_not_approved() {
    let fx = fixture("repo", false);
    commit_plugin_zip(&fx);
    // Another owner's repository: untrusted, whatever the owner rule.
    let foreign = "https://github.com/someone-else/fixture.git";
    git(&fx.repo, &["remote", "add", "origin", foreign]);
    let apvm = apvm_for(&fx.cache, Box::new(PluginBuilder), false);
    let before = cache_state(&fx.cache);
    let head = sha_of(&fx.repo, "HEAD");
    let rec = Recorder::default();

    let request = package_request(&fx).fork_approval(ForkApproval::Deny);
    let err = apvm
        .build_package(request, &rec)
        .await
        .expect_err("untrusted without approval");

    let Error::LocalRepoNotTrusted {
        origin,
        reason,
        commit,
        ..
    } = &err
    else {
        panic!("expected LocalRepoNotTrusted, got {err:?}");
    };
    assert_eq!(origin.as_deref(), Some(foreign));
    assert!(
        matches!(**reason, UntrustedReason::ForeignOrigin { .. }),
        "{reason:?}"
    );
    assert_eq!(*commit, head);
    assert_eq!(apvm_core::deploy::error_code(&err), "not_approved");
    assert!(!rec.started(BuildPhase::Clone), "nothing may be cloned");
    assert!(!rec.ran_a_step(), "nothing may run");
    assert_eq!(
        cache_state(&fx.cache),
        before,
        "the refusal touched the cache"
    );

    // An approval of another commit is stale: refused the same way.
    let other = sha_of(&fx.repo, "feature");
    let stale = package_request(&fx).fork_approval(ForkApproval::Commit(other));
    let rec = Recorder::default();
    let err = apvm
        .build_package(stale, &rec)
        .await
        .expect_err("approved another commit");
    assert!(matches!(err, Error::LocalApprovalStale { .. }), "{err:?}");
    assert_eq!(apvm_core::deploy::error_code(&err), "not_approved");
    assert!(!rec.started(BuildPhase::Clone), "nothing may be cloned");
    assert!(!rec.ran_a_step(), "nothing may run");
    assert_eq!(
        cache_state(&fx.cache),
        before,
        "the refusal touched the cache"
    );

    // The request's approval of the built commit reaches the build.
    let approved = package_request(&fx).fork_approval(ForkApproval::Commit(head));
    let built = apvm
        .build_package(approved, &Recorder::default())
        .await
        .expect("approved at its commit");
    assert_eq!(built.packages().len(), 1);
    assert_eq!(
        cache_state(&fx.cache),
        before,
        "the build touched the cache"
    );
}

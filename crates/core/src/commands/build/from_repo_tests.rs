//! Builds from another GitHub repository ([`BuildRequest::from_repo`],
//! plan S7–S13) through [`BuildCommand::execute`]. Hermetic: GitHub is a
//! local fake answering by route ([`crate::github::fake::client_routes`]),
//! the target is a `file://` bare repository ([`BuildCommand::with_target_url`])
//! and the registry repository a path that does not exist (cloning it
//! fails the test).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use apvm_config::Config;
use apvm_storage::{ArtifactStore, BuildMetadata, BuildSource, SourceArtifact};
use tempfile::TempDir;

use super::{BuildCommand, BuildRequest};
use crate::build::plugins::{BuildArtifact, Builder, VersionRequirement};
use crate::build::progress::{BuildEvent, BuildPhase, BuildStep, ProgressReporter};
use crate::build::{ArtifactOrigin, BuildContext};
use crate::commands::build_target::{BuildTarget, OtherRepo};
use crate::commands::checkout::{PrPin, checkout_resolved_on, pinned_sha};
use crate::commands::trust::ForkApproval;
use crate::error::{Error, Result};
use crate::git::testutil::{file_url, git, git_stdout, make_bare_remote_repo, set_pull_head};
use crate::git::{BuildWorkspace, GitHubRepo, RefSource, ResolvedRef};
use crate::projects::{Project, ProjectRegistry};
use crate::{BuildOutput, github};

/// Set (to `1`) only in the child process that
/// [`credentials_reach_only_trusted_repository_builds`] re-runs itself in.
const CHILD_ENV: &str = "APVM_TEST_FROM_REPO_CHILD";

/// The credential variable the child gets, and its marker value.
const MARKER: (&str, &str) = ("GITHUB_TOKEN", "ghp_from_repo_marker");

/// Packages the checked-out `f` and the `GITHUB_TOKEN` its commands see
/// (`unset` when removed); identified by `f`, or by `identity`.
struct SourceBuilder {
    /// The identity files declared.
    identity: Vec<&'static str>,
}

impl Builder for SourceBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn identity_files(&self) -> Vec<&'static str> {
        self.identity.clone()
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        let script = r#"printf '%s|%s' "$(cat f)" "${GITHUB_TOKEN-unset}" > plugin.zip"#;
        vec![BuildStep::new("package", script)]
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(vec![BuildArtifact {
            variant_id: None,
            source_path: "plugin.zip".to_string(),
            target_name: "plugin.zip".to_string(),
        }])
    }
}

/// Keeps every reported event.
#[derive(Default)]
struct Recorder(Mutex<Vec<BuildEvent>>);

impl ProgressReporter for Recorder {
    fn report(&self, event: &BuildEvent) {
        if let Ok(mut events) = self.0.lock() {
            events.push(event.clone());
        }
    }
}

impl Recorder {
    /// Whether the clone phase ever started.
    fn cloned(&self) -> bool {
        self.0.lock().unwrap().iter().any(|event| {
            matches!(
                event,
                BuildEvent::PhaseStarted {
                    phase: BuildPhase::Clone,
                    ..
                }
            )
        })
    }

    /// Whether any build step started (a command ran).
    fn ran_a_step(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, BuildEvent::StepStarted { .. }))
    }

    /// Whether any cache phase started.
    fn checked_the_cache(&self) -> bool {
        self.0.lock().unwrap().iter().any(|event| {
            matches!(
                event,
                BuildEvent::PhaseStarted {
                    phase: BuildPhase::Cache,
                    ..
                }
            )
        })
    }

    /// The reference reported as resolved, if any.
    fn resolved(&self) -> Option<ResolvedRef> {
        self.0.lock().unwrap().iter().find_map(|event| match event {
            BuildEvent::ReferenceResolved { resolved } => Some(resolved.clone()),
            _ => None,
        })
    }
}

/// GitHub's metadata answer for `full_name`.
pub(super) fn repo_json(full_name: &str, private: bool, default_branch: &str) -> String {
    serde_json::json!({
        "id": 30,
        "name": full_name.rsplit('/').next(),
        "full_name": full_name,
        "url": format!("https://api.github.com/repos/{full_name}"),
        "private": private,
        "default_branch": default_branch,
    })
    .to_string()
}

/// GitHub's answer for PR 7 of `base` at `head`, whose head lives in
/// `head_repo` (a fork when it differs from `base`).
pub(super) fn pr_json(base: &str, head_repo: &str, head: &str) -> String {
    let repo = |full_name: &str| {
        serde_json::json!({
            "id": if full_name == base { 30 } else { 40 },
            "name": full_name.rsplit('/').next(),
            "full_name": full_name,
            "url": format!("https://api.github.com/repos/{full_name}"),
        })
    };
    let owner = head_repo.split('/').next().unwrap_or(head_repo);
    serde_json::json!({
        "id": 1,
        "number": 7,
        "url": format!("https://api.github.com/repos/{base}/pulls/7"),
        "title": "Fix",
        "head": { "label": format!("{owner}:feature"), "ref": "feature", "sha": head, "repo": repo(head_repo) },
        "base": { "label": "x:main", "ref": "main", "sha": head, "repo": repo(base) },
    })
    .to_string()
}

/// One hermetic build from another repository: what is asked, and what
/// GitHub and the target serve.
struct Case {
    /// `--from-repo` as typed.
    typed: &'static str,
    /// GitHub's canonical name (`None`: the repository is not found).
    canonical: Option<&'static str>,
    /// Whether GitHub says the target is private.
    private: bool,
    /// The reference to build.
    git_ref: String,
    /// The request's approval.
    approval: ForkApproval,
    /// The configured GitHub token.
    token: Option<&'static str>,
    /// Whether the registry project is private.
    project_private: bool,
    /// The builder's identity files.
    identity: Vec<&'static str>,
    /// PR 7's head repository, when the reference is a PR.
    pr_head_repo: Option<&'static str>,
    /// Seed the cache with a build of the target's `main` at version
    /// 1.0.0 first.
    seed: bool,
    /// Force-push PR 7 after GitHub's answer was taken: GitHub reports the
    /// first head, `refs/pull/7/head` serves another.
    pr_moved: bool,
    /// Build from this bare repository instead of a fresh
    /// `make_bare_remote_repo` (it must have a `main` branch).
    origin: Option<PathBuf>,
}

impl Case {
    /// `develop`-less defaults: build `branch:main` of `jay/fork` (public,
    /// untrusted) with no approval, no token, a public registry project.
    fn new(git_ref: &str) -> Self {
        Self {
            typed: "jay/fork",
            canonical: Some("jay/fork"),
            private: false,
            git_ref: git_ref.to_string(),
            approval: ForkApproval::Deny,
            token: None,
            project_private: false,
            identity: vec!["f"],
            pr_head_repo: None,
            seed: false,
            pr_moved: false,
            origin: None,
        }
    }
}

/// What one case left behind.
struct Run {
    /// The build's outcome.
    result: Result<BuildOutput>,
    /// Every reported event.
    recorder: Recorder,
    /// The cache the build used.
    store: Arc<ArtifactStore>,
    /// The target's `main` commit.
    main: String,
    /// PR 7's head commit.
    pr_head: String,
    /// What the build handed git.
    seen: super::GitSeen,
    /// Keeps the origin, cache and output directories alive.
    _dirs: [TempDir; 3],
}

impl Run {
    /// The single delivered artifact's contents.
    fn delivered(&self) -> String {
        let output = self.result.as_ref().expect("built");
        assert_eq!(output.result.artifacts.len(), 1, "{:?}", output.result);
        std::fs::read_to_string(&output.result.artifacts[0].path).unwrap()
    }

    /// Every build the cache holds.
    fn cached_builds(&self) -> usize {
        self.store.list_builds(None, None).unwrap().len()
    }
}

/// The registry project `test/repo` (never cloned: its URL is missing).
fn project(private: bool, identity: Vec<&'static str>) -> Project {
    Project {
        name: "test".to_string(),
        repo_url: "file:///nonexistent/apvm-registry-repo".to_string(),
        owner: "test".to_string(),
        repo: "repo".to_string(),
        // Unlike the target's: a project field read by mistake fails.
        default_branch: "trunk".to_string(),
        is_private: private,
        has_releases: true,
        builder: Box::new(SourceBuilder { identity }),
    }
}

/// Store a build of `commit` at version 1.0.0 (`plugin.zip` = `cached`).
fn seed(store: &ArtifactStore, commit: &str) {
    let src = TempDir::new().unwrap();
    let file = src.path().join("plugin.zip");
    std::fs::write(&file, b"cached").unwrap();
    let metadata = BuildMetadata::new(
        "test",
        "1.0.0",
        BuildSource::Commit(commit.into()),
        commit,
        None,
    );
    let artifact = SourceArtifact {
        variant_id: None,
        path: file,
        target_name: "plugin.zip".to_string(),
    };
    store.store(&metadata, &[artifact]).unwrap();
}

/// Run `case` through [`BuildCommand::execute`] (a build, not a warm).
async fn run(case: Case) -> Run {
    let origin = make_bare_remote_repo();
    let origin_path = case.origin.clone().unwrap_or(origin.path().to_path_buf());
    let main = git_stdout(&origin_path, &["rev-parse", "main"]);
    let pr_head = set_pull_head(&origin_path, 7, "pr work");
    if case.pr_moved {
        set_pull_head(&origin_path, 7, "pushed after resolving");
    }
    let cache = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
    if case.seed {
        seed(&store, &main);
    }
    let mut registry = ProjectRegistry::new();
    registry.register(project(case.project_private, case.identity));
    let mut config = Config::new(cache.path().to_path_buf());
    config.github_token = case.token.map(str::to_string);
    let mut routes = Vec::new();
    if let Some(canonical) = case.canonical {
        let route = format!("/repos/{}", case.typed);
        routes.push((route, repo_json(canonical, case.private, "main")));
    }
    if let (Some(head_repo), Some(base)) = (case.pr_head_repo, case.canonical) {
        routes.push((
            format!("/repos/{base}/pulls/7"),
            pr_json(base, head_repo, &pr_head),
        ));
    }
    let routes: Vec<_> = routes
        .iter()
        .map(|(r, b)| (r.as_str(), 200, b.as_str()))
        .collect();
    let github = github::fake::client_routes(&routes);
    let cmd =
        BuildCommand::new(&github, &registry, &config, Some(Arc::clone(&store))).with_target_url(
            crate::git::testutil::file_url_for(&origin_path.to_string_lossy(), cfg!(windows)),
        );
    let request = BuildRequest::new("test", case.git_ref, out.path())
        .version(Some("1.0.0".to_string()))
        .fork_approval(case.approval)
        .from_repo(Some(GitHubRepo::parse(case.typed).unwrap()));
    let recorder = Recorder::default();
    let result = cmd.execute(request, &recorder, false).await;
    Run {
        result,
        recorder,
        store,
        main,
        pr_head,
        seen: cmd.git_seen(),
        _dirs: [origin, cache, out],
    }
}

/// Assert `run` was refused with nothing cloned, run or cached.
fn assert_nothing_done(run: &Run) {
    assert!(!run.recorder.cloned(), "nothing cloned");
    assert!(!run.recorder.ran_a_step(), "nothing run");
    assert_eq!(run.cached_builds(), 0, "nothing cached");
}

#[tokio::test]
async fn an_untrusted_repository_is_refused_before_anything_is_cloned() {
    let run = run(Case::new("branch:main")).await;

    let err = run.result.as_ref().expect_err("not approved");
    assert!(
        matches!(err, Error::SourceRepoNotTrusted { repo, reference, commit: Some(c), .. }
            if repo == "jay/fork" && reference == "branch:main" && *c == run.main),
        "{err:?}"
    );
    assert_nothing_done(&run);
    assert!(run.recorder.resolved().is_some(), "reported first");
}

#[tokio::test]
async fn a_stale_approval_is_refused_before_anything_is_cloned() {
    let mut case = Case::new("branch:main");
    case.approval = ForkApproval::Commit("b".repeat(40));
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("stale");
    assert!(
        matches!(err, Error::SourceRepoApprovalStale { current: Some(c), .. } if *c == run.main),
        "{err:?}"
    );
    assert_nothing_done(&run);
}

#[tokio::test]
async fn an_approved_repository_builds_its_default_branch_never_cached_without_credentials() {
    // `main` is the target's default branch; the project's is `trunk`.
    let mut case = Case::new("branch:main");
    case.approval = ForkApproval::Any;
    case.seed = true;
    let run = run(case).await;

    let output = run.result.as_ref().expect("approved");
    assert_eq!(output.commit, run.main);
    assert_eq!(output.from_repo.as_deref(), Some("jay/fork"));
    assert_eq!(
        output.description(),
        format!("branch 'main' @ {} (repo: jay/fork)", &run.main[..7])
    );
    let origins: Vec<_> = output.result.artifacts.iter().map(|a| a.origin).collect();
    assert_eq!(
        origins,
        [ArtifactOrigin::Built],
        "the seeded row is not served"
    );
    assert!(run.delivered().starts_with("three|"), "{}", run.delivered());
    assert!(!run.recorder.checked_the_cache(), "never read");
    assert_eq!(
        run.cached_builds(),
        1,
        "only the seeded row: nothing stored"
    );
}

#[tokio::test]
async fn a_repository_of_the_registry_owner_builds_without_an_approval() {
    let mut case = Case::new("branch:main");
    case.typed = "test/repo-ghsa-fork";
    case.canonical = Some("TEST/repo-ghsa-fork");
    let run = run(case).await;

    let output = run.result.as_ref().expect("trusted: no approval");
    assert_eq!(output.from_repo.as_deref(), Some("TEST/repo-ghsa-fork"));
    assert_eq!(run.cached_builds(), 0, "trusted, still never cached");
}

#[tokio::test]
async fn trust_comes_from_the_canonical_name_not_the_typed_one() {
    // Typed as a repository of the registry owner, but GitHub names it
    // another owner's (transferred out): untrusted.
    let mut case = Case::new("branch:main");
    case.typed = "test/moved";
    case.canonical = Some("evil/moved");
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("untrusted");
    assert!(
        matches!(err, Error::SourceRepoNotTrusted { repo, .. } if repo == "evil/moved"),
        "{err:?}"
    );
    assert_nothing_done(&run);
}

#[tokio::test]
async fn the_registry_repository_itself_is_refused() {
    let mut case = Case::new("branch:main");
    case.typed = "Test/Repo";
    case.canonical = Some("test/repo");
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("the registry");
    assert!(
        matches!(err, Error::InvalidSourceRepo(m) if m.contains("drop --from-repo")),
        "{err:?}"
    );
    assert!(run.recorder.resolved().is_none(), "nothing resolved");
    assert_nothing_done(&run);
}

#[tokio::test]
async fn a_missing_repository_is_not_found() {
    let mut case = Case::new("branch:main");
    case.canonical = None;
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("404");
    assert!(
        matches!(err, Error::SourceRepoNotFound { repo } if repo == "jay/fork"),
        "{err:?}"
    );
    assert_nothing_done(&run);
}

#[tokio::test]
async fn a_release_is_refused_before_github_is_asked() {
    // No route at all: a lookup would be `SourceRepoNotFound`.
    for git_ref in ["release:1.0.0", "release:latest-stable"] {
        let mut case = Case::new(git_ref);
        case.canonical = None;
        let run = run(case).await;

        let err = run.result.as_ref().expect_err("release");
        assert!(
            matches!(err, Error::InvalidSourceRepo(m) if m.contains("is a release")),
            "{git_ref}: {err:?}"
        );
        assert_nothing_done(&run);
        assert!(run.recorder.resolved().is_none(), "nothing resolved");
    }
}

#[tokio::test]
async fn a_private_registry_project_and_a_public_target_need_no_token() {
    let mut case = Case::new("branch:main");
    case.project_private = true;
    case.approval = ForkApproval::Any;
    let run = run(case).await;

    assert!(run.result.is_ok(), "{:?}", run.result);
}

#[tokio::test]
async fn a_private_target_needs_a_token() {
    let mut case = Case::new("branch:main");
    case.private = true;
    case.approval = ForkApproval::Any;
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("no token");
    assert!(
        matches!(err, Error::PrivateRepoNoToken { repo } if repo == "jay/fork"),
        "{err:?}"
    );
    assert_nothing_done(&run);
}

#[tokio::test]
async fn a_checkout_that_is_not_the_project_is_refused_before_anything_runs() {
    let mut case = Case::new("branch:main");
    case.approval = ForkApproval::Any;
    case.identity = vec!["f", "plugin.php"];
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("not the project");
    let message = err.to_string();
    assert!(matches!(err, Error::InvalidSourceRepo(_)), "{err:?}");
    assert_eq!(
        message,
        format!(
            "Repository 'jay/fork' is not a test repository: plugin.php missing at {}",
            &run.main[..7]
        )
    );
    assert!(!run.recorder.ran_a_step(), "nothing run");
    assert_eq!(run.cached_builds(), 0);
}

#[tokio::test]
async fn a_fork_pr_inside_the_repository_passes_both_gates_with_one_commit_approval() {
    let mut case = Case::new("pr:7");
    case.pr_head_repo = Some("other/fork");
    // The head is known only once the fixture exists: approve any first
    // to learn it, then approve exactly that commit.
    case.approval = ForkApproval::Deny;
    let refused = run(case).await;
    assert!(
        matches!(&refused.result, Err(Error::SourceRepoNotTrusted { .. })),
        "the repository's gate first: {:?}",
        refused.result
    );
    assert_nothing_done(&refused);

    // Each fixture commit is deterministic (fixed dates and messages).
    let mut case = Case::new("pr:7");
    case.pr_head_repo = Some("other/fork");
    case.approval = ForkApproval::Commit(refused.pr_head.clone());
    let run = run(case).await;

    let output = run.result.as_ref().expect("one approval for both gates");
    assert_eq!(output.commit, run.pr_head);
    let fork = run.recorder.resolved().and_then(|r| r.fork);
    assert!(
        fork.is_some_and(|f| !f.trusted_owner),
        "an untrusted fork PR"
    );
    assert_eq!(run.cached_builds(), 0);
}

#[tokio::test]
async fn a_fork_pr_of_another_owner_stays_gated_in_a_trusted_repository() {
    let mut case = Case::new("pr:7");
    case.typed = "test/ghsa";
    case.canonical = Some("test/ghsa");
    case.pr_head_repo = Some("jay/fork");
    let run = run(case).await;

    let err = run.result.as_ref().expect_err("the fork gate");
    assert!(
        matches!(err, Error::ForkNotApproved { pr: 7, .. }),
        "{err:?}"
    );
    assert_nothing_done(&run);
}

#[tokio::test]
async fn a_same_repo_pr_of_a_trusted_repository_builds_its_resolved_head() {
    let mut case = Case::new("pr:7");
    case.typed = "test/ghsa";
    case.canonical = Some("test/ghsa");
    case.pr_head_repo = Some("test/ghsa");
    let run = run(case).await;

    let output = run.result.as_ref().expect("trusted same-repo PR");
    assert_eq!(output.commit, run.pr_head);
    assert!(run.recorder.resolved().is_some_and(|r| r.fork.is_none()));
}

// ---------------------------------------------------------------------------
// Pinned checkouts (plan S11), past the gates
// ---------------------------------------------------------------------------

/// The other repository `o/r` (untrusted) a pinned checkout builds.
fn other_repo() -> OtherRepo {
    OtherRepo {
        full_name: "o/r".to_string(),
        trusted: false,
    }
}

/// A fetched workspace of `origin`, cloned as another repository's target
/// is in production: without a checkout (nothing of its code is on disk
/// before the pinned checkout).
async fn cloned(origin: &TempDir) -> BuildWorkspace {
    let workspace = BuildWorkspace::new("test", &file_url(origin), None).unwrap();
    workspace.clone_repo_without_checkout().await.unwrap();
    workspace.fetch().await.unwrap();
    workspace
}

/// A fetched workspace of `origin`, cloned as a registry build's is: with
/// its default branch checked out.
async fn cloned_checked_out(origin: &TempDir) -> BuildWorkspace {
    let workspace = BuildWorkspace::new("test", &file_url(origin), None).unwrap();
    workspace.clone_repo().await.unwrap();
    workspace.fetch().await.unwrap();
    workspace
}

/// `source` resolved at `commit` (named `name`).
fn resolved(source: RefSource, name: &str, commit: Option<&str>) -> ResolvedRef {
    ResolvedRef {
        input: name.to_string(),
        source,
        git_ref: name.to_string(),
        commit_sha: commit.map(str::to_string),
        fork: None,
    }
}

/// Push a new commit to branch `main` of the bare `origin` (on no other
/// ref), then force-push `main` to a new root commit that shares nothing
/// with it, as a rewritten branch.
///
/// # Returns
///
/// The pushed-then-dropped commit and the new tip.
fn push_then_force_push_main(origin: &TempDir) -> (String, String) {
    let date = "2025-04-01T10:00:00";
    let url = file_url(origin);
    let work = TempDir::new().unwrap();
    git(work.path(), &["clone", "--quiet", &url, "."], date);
    std::fs::write(work.path().join("f"), "approved").unwrap();
    git(work.path(), &["commit", "-qam", "approved"], date);
    git(work.path(), &["push", "--quiet", &url, "main"], date);
    let approved = git_stdout(work.path(), &["rev-parse", "HEAD"]);
    git(
        work.path(),
        &["checkout", "--quiet", "--orphan", "rewritten"],
        date,
    );
    std::fs::write(work.path().join("f"), "rewritten").unwrap();
    git(work.path(), &["commit", "-qam", "rewritten"], date);
    git(
        work.path(),
        &["push", "--quiet", "--force", &url, "rewritten:main"],
        date,
    );
    (approved, git_stdout(work.path(), &["rev-parse", "HEAD"]))
}

#[tokio::test]
async fn a_branch_that_moved_after_it_was_resolved_is_refused() {
    let origin = make_bare_remote_repo();
    let (approved, moved) = push_then_force_push_main(&origin);
    let workspace = cloned(&origin).await;
    let branch = resolved(RefSource::Branch("main".into()), "main", Some(&approved));

    let err = checkout_resolved_on(
        &workspace,
        &branch,
        Some(&other_repo()),
        &Recorder::default(),
    )
    .await
    .expect_err("pinned");

    assert_eq!(
        err.to_string(),
        format!(
            "Git error: branch 'main' moved since it was resolved: the clone doesn't contain \
             resolved commit {}; a build from another repository builds only the commit it \
             was resolved (and approved) at: re-run to resolve it again",
            &approved[..7]
        )
    );
    // Control: unpinned, in a registry build's checked-out clone, the moved
    // tip is checked out.
    let registry = cloned_checked_out(&origin).await;
    checkout_resolved_on(&registry, &branch, None, &Recorder::default())
        .await
        .unwrap();
    let head = registry.repository().get_head_commit().await.unwrap();
    assert_eq!(head, moved);
}

#[tokio::test]
async fn a_pinned_branch_or_tag_builds_its_resolved_commit_even_behind_the_tip() {
    // `v1.0.0` and `main~2` are the same, older commit: the clone has it.
    let origin = make_bare_remote_repo();
    let old = git_stdout(origin.path(), &["rev-parse", "v1.0.0^{commit}"]);
    let workspace = cloned(&origin).await;
    for source in [
        RefSource::Branch("main".into()),
        RefSource::Tag("v2.0.0".into()),
    ] {
        let reference = resolved(source.clone(), "x", Some(&old));

        checkout_resolved_on(
            &workspace,
            &reference,
            Some(&other_repo()),
            &Recorder::default(),
        )
        .await
        .unwrap();

        let repo = workspace.repository();
        assert_eq!(repo.get_head_commit().await.unwrap(), old, "{source:?}");
        assert_eq!(repo.current_branch().await.unwrap(), "HEAD", "detached");
    }
}

#[tokio::test]
async fn a_same_repo_pr_force_pushed_after_approval_is_refused_when_pinned() {
    let origin = make_bare_remote_repo();
    let approved = set_pull_head(origin.path(), 7, "first push");
    set_pull_head(origin.path(), 7, "force push");
    let workspace = cloned(&origin).await;
    let pr = resolved(RefSource::PullRequest(7), "feature", Some(&approved));
    let reporter = Recorder::default();

    let err = checkout_resolved_on(&workspace, &pr, Some(&other_repo()), &reporter)
        .await
        .expect_err("pinned");

    let message = err.to_string();
    assert!(
        message.contains(&format!(
            "doesn't contain resolved commit {}",
            &approved[..7]
        )),
        "{message}"
    );
    assert!(
        message.contains("a PR of another repository builds only the commit"),
        "{message}"
    );
    assert!(
        reporter.0.lock().unwrap().is_empty(),
        "no moved-tip warning"
    );
}

#[tokio::test]
async fn a_pinned_pr_or_ref_without_a_commit_is_never_checked_out() {
    let origin = make_bare_remote_repo();
    set_pull_head(origin.path(), 7, "work");
    let workspace = cloned(&origin).await;
    let before = workspace.repository().get_head_commit().await.unwrap();

    let pr = resolved(RefSource::PullRequest(7), "feature", None);
    let err = checkout_resolved_on(&workspace, &pr, Some(&other_repo()), &Recorder::default())
        .await
        .expect_err("unknown head");
    assert!(
        err.to_string()
            .contains("PR #7 of o/r resolved to no full commit SHA"),
        "{err}"
    );
    for commit in [None, Some("abc1234")] {
        let branch = resolved(RefSource::Branch("main".into()), "main", commit);
        let err = checkout_resolved_on(
            &workspace,
            &branch,
            Some(&other_repo()),
            &Recorder::default(),
        )
        .await
        .expect_err("unknown commit");
        assert!(
            err.to_string()
                .contains("branch 'main' of o/r resolved to no full commit SHA"),
            "{err}"
        );
    }
    let release = resolved(RefSource::Release("v1".into()), "v1", None);
    assert!(
        pinned_sha(&release, &other_repo()).is_err(),
        "a release is never pinned"
    );
    assert_eq!(
        workspace.repository().get_head_commit().await.unwrap(),
        before,
        "nothing checked out"
    );
}

#[test]
fn prs_are_pinned_for_forks_and_other_repositories() {
    let other = other_repo();
    assert_eq!(PrPin::of(false, None), None);
    assert_eq!(PrPin::of(true, None), Some(PrPin::Fork));
    assert_eq!(PrPin::of(true, Some(&other)), Some(PrPin::Fork));
    assert_eq!(
        PrPin::of(false, Some(&other)),
        Some(PrPin::OtherRepo(&other))
    );
}

#[tokio::test]
async fn a_target_without_a_store_or_with_one_reads_no_cache_before_cloning() {
    // `BuildCommand::cache_key` gives none for another repository, even with
    // a full hit at the resolved commit (asked through the test adapter
    // `try_cache_fast_path_on`).
    let cache = TempDir::new().unwrap();
    let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
    let commit = "a".repeat(40);
    seed(&store, &commit);
    let mut registry = ProjectRegistry::new();
    registry.register(project(false, vec!["f"]));
    let project_info = registry.get("test").unwrap();
    let config = Config::new(cache.path().to_path_buf());
    let github = crate::github::GitHubClient::anonymous().unwrap();
    let cmd = BuildCommand::new(&github, &registry, &config, Some(store));
    let out = TempDir::new().unwrap();
    let request = BuildRequest::new("test", "x", out.path()).version(Some("1.0.0".into()));
    let reference = resolved(RefSource::Commit(commit.clone()), &commit, Some(&commit));
    let mut target = BuildTarget::registry(project_info);
    let reporter = Recorder::default();
    let hit = |target: BuildTarget| {
        let (cmd, request, reference, reporter) = (&cmd, &request, &reference, &reporter);
        async move {
            cmd.try_cache_fast_path_on(request, project_info, &target, reference, reporter, false)
                .await
                .is_some()
        }
    };
    assert!(hit(target.clone()).await, "control: the registry hits");
    target.other_repo = Some(OtherRepo {
        full_name: "test/ghsa".to_string(),
        trusted: true,
    });
    assert!(
        !hit(target).await,
        "another repository never reads the cache"
    );
}

/// Runs in the child process
/// [`credentials_reach_only_trusted_repository_builds`] starts with
/// [`MARKER`] set; a no-op in a normal run.
#[tokio::test]
async fn credentials_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let mut trusted = Case::new("branch:main");
    trusted.typed = "test/ghsa";
    trusted.canonical = Some("test/ghsa");
    let trusted = run(trusted).await;
    assert_eq!(trusted.delivered(), format!("three|{}", MARKER.1));

    let mut untrusted = Case::new("branch:main");
    untrusted.approval = ForkApproval::Any;
    let untrusted = run(untrusted).await;
    assert_eq!(untrusted.delivered(), "three|unset");
}

#[test]
fn credentials_reach_only_trusted_repository_builds() {
    // Setting variables in this (multi-threaded) test process is unsound:
    // re-run the child test as a child process with them set.
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let name = format!("{module}::credentials_child");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .env(MARKER.0, MARKER.1)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    // Guards against a filter that matched nothing (0 tests also passes).
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

#[tokio::test]
async fn a_warm_or_a_local_source_is_refused_before_github_is_asked() {
    let mut registry = ProjectRegistry::new();
    registry.register(project(false, vec!["f"]));
    let cache = TempDir::new().unwrap();
    let config = Config::new(cache.path().to_path_buf());
    // Any request to this GitHub would fail with a 500.
    let github = github::fake::client_answering(500);
    let cmd = BuildCommand::new(&github, &registry, &config, None);
    let request = || {
        BuildRequest::new("test", "branch:main", PathBuf::new())
            .from_repo(Some(GitHubRepo::parse("jay/fork").unwrap()))
    };

    let warm = cmd.execute(request(), &Recorder::default(), true).await;
    assert!(
        matches!(&warm, Err(Error::Cache(m)) if m.contains("never cached")),
        "{warm:?}"
    );
    let local = request().local(Some(crate::LocalSource::new(cache.path())));
    let reporter = Recorder::default();
    let both = cmd.execute(local, &reporter, false).await;
    assert!(
        matches!(&both, Err(Error::InvalidSourceRepo(m)) if m.contains("not both")),
        "{both:?}"
    );
    assert!(reporter.0.lock().unwrap().is_empty(), "nothing started");
}

#[test]
fn requests_build_from_the_registry_unless_given_another_repository() {
    let request = BuildRequest::new("p", "develop", PathBuf::from("/out"));
    assert_eq!(request.from_repo, None);
    let repo = GitHubRepo::parse("o/r").unwrap();
    let other = request.from_repo(Some(repo.clone()));
    assert_eq!(other.from_repo, Some(repo));
    let warm = super::WarmRequest::new("p", "develop").into_build_request();
    assert_eq!(warm.from_repo, None, "a warm can't name another repository");
}

#[tokio::test]
async fn a_pr_that_moved_after_it_was_resolved_is_refused_end_to_end() {
    // GitHub resolved (and the trusted owner needs no approval for) the
    // first head; `refs/pull/7/head` serves a later push. Unpinned, the
    // build would take the moved tip with a warning.
    let mut case = Case::new("pr:7");
    case.typed = "test/ghsa";
    case.canonical = Some("test/ghsa");
    case.pr_head_repo = Some("test/ghsa");
    case.pr_moved = true;
    let run = run(case).await;

    let message = run.result.as_ref().expect_err("pinned").to_string();
    assert!(
        message.contains(&format!(
            "doesn't contain resolved commit {}",
            &run.pr_head[..7]
        )),
        "{message}"
    );
    assert!(message.contains("a PR of another repository"), "{message}");
    assert!(run.recorder.cloned(), "refused at checkout");
    assert!(!run.recorder.ran_a_step(), "nothing run");
    assert_eq!(run.cached_builds(), 0);
}

#[tokio::test]
async fn git_gets_the_token_only_for_a_private_target_at_every_call_site() {
    for private in [false, true] {
        let mut case = Case::new("branch:main");
        case.private = private;
        case.token = Some("ghp_from_repo_seam");
        case.approval = ForkApproval::Any;
        let run = run(case).await;

        assert!(run.result.is_ok(), "{private}: {:?}", run.result);
        let expected = private.then(|| "ghp_from_repo_seam".to_string());
        assert_eq!(
            run.seen.remote_tokens,
            std::slice::from_ref(&expected),
            "ls-remote"
        );
        assert_eq!(run.seen.workspace_tokens, [expected], "clone and fetch");
        // Named after the registry repository, private to its owner.
        assert_eq!(run.seen.clone_dirs, [("repo".to_string(), 0o700)]);
    }
}

/// Set only in the child process
/// [`the_default_branch_tip_is_never_checked_out`] re-runs itself in: the
/// bare repository to build from.
const SPY_ORIGIN_ENV: &str = "APVM_TEST_FROM_REPO_SPY_ORIGIN";

/// A bare repository whose tag `v1` holds `f`, `spied` and a
/// `.gitattributes` putting `spied` and `marker` through the `spy`
/// filter, and whose `main` (the default branch) adds `marker` on top.
/// Built without any checkout, so no filter ever ran on it.
fn spy_origin() -> TempDir {
    let date = "2025-05-01T10:00:00";
    let work = TempDir::new().unwrap();
    let w = work.path();
    git(w, &["init", "--quiet", "--initial-branch=main"], date);
    std::fs::write(w.join("f"), "approved").unwrap();
    std::fs::write(w.join("spied"), "spied").unwrap();
    std::fs::write(
        w.join(".gitattributes"),
        "spied filter=spy\nmarker filter=spy\n",
    )
    .unwrap();
    git(w, &["add", "."], date);
    git(w, &["commit", "-qm", "approved"], date);
    git(w, &["tag", "v1"], date);
    std::fs::write(w.join("marker"), "unapproved").unwrap();
    git(w, &["add", "marker"], date);
    git(w, &["commit", "-qm", "default branch tip"], date);
    let bare = TempDir::new().unwrap();
    git(
        bare.path(),
        &["clone", "--quiet", "--bare", &file_url(&work), "."],
        date,
    );
    bare
}

/// Runs in the child process [`the_default_branch_tip_is_never_checked_out`]
/// starts (a `spy` smudge filter configured through git's environment); a
/// no-op in a normal run.
#[tokio::test]
async fn spy_child() {
    let Some(origin) = std::env::var_os(SPY_ORIGIN_ENV) else {
        return;
    };
    let mut case = Case::new("tag:v1");
    case.approval = ForkApproval::Any;
    case.origin = Some(PathBuf::from(origin));
    let run = run(case).await;
    assert!(
        run.delivered().starts_with("approved|"),
        "{}",
        run.delivered()
    );
}

#[test]
fn the_default_branch_tip_is_never_checked_out() {
    // A user's checkout filter (here `spy`, standing in for git-lfs'
    // smudge) runs on every file git checks out. Building tag `v1` must
    // check out only `v1`: `marker`, on the default branch's unapproved
    // tip only, must never be smudged. `spied` proves the filter works.
    let origin = spy_origin();
    let scratch = TempDir::new().unwrap();
    let log = scratch.path().join("spy.log");
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let name = format!("{module}::spy_child");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env(SPY_ORIGIN_ENV, origin.path())
        .env("APVM_TEST_SPY_LOG", &log)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "filter.spy.smudge")
        .env(
            "GIT_CONFIG_VALUE_0",
            r#"sh -c 'printf "%s\n" "$1" >> "$APVM_TEST_SPY_LOG"; cat' spy %f"#,
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");

    let smudged = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(smudged.lines().collect::<Vec<_>>(), ["spied"], "{smudged}");
}

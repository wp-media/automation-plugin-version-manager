//! Owner trust (plan S16) through [`BuildCommand::execute`]: a fork PR whose
//! head repository belongs to the registry repository's owner builds like a
//! same-repo PR (no approval, credential variables kept, cached), while
//! another owner's fork PR stays gated. Hermetic: GitHub is a local fake
//! answering only the PR's route ([`crate::github::fake::client_routes`]) and
//! the repository a `file://` bare clone serving `refs/pull/7/head`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use apvm_config::Config;
use apvm_storage::ArtifactStore;
use tempfile::TempDir;

use super::{BuildCommand, BuildRequest, refuse_fork_warm, refuse_unpinned_fork};
use crate::build::BuildContext;
use crate::build::plugins::{BuildArtifact, Builder, VersionRequirement};
use crate::build::progress::{BuildEvent, BuildPhase, BuildStep, ProgressReporter};
use crate::commands::trust::ForkApproval;
use crate::error::{Error, Result};
use crate::git::testutil::{file_url, make_bare_remote_repo, set_pull_head};
use crate::git::{ForkInfo, RefSource, ResolvedRef};
use crate::projects::{Project, ProjectRegistry};
use crate::{BuildOutput, github};

/// The registry identity of the test project: `github.com/test/repo`.
const OWNER: &str = "test";
const REPO: &str = "repo";

/// Set (to `1`) only in the child process that
/// [`credentials_reach_only_trusted_fork_builds`] re-runs itself in.
const CHILD_ENV: &str = "APVM_TEST_OWNER_TRUST_CHILD";

/// Credential variables the child gets, with their marker values.
const MARKERS: [(&str, &str); 2] = [
    ("GITHUB_TOKEN", "ghp_owner_trust_marker"),
    ("SSH_AUTH_SOCK", "/tmp/owner-trust-agent.sock"),
];

/// Packages the credential variables its commands see (`unset` when
/// removed), so the artifact's bytes prove what the build saw.
struct EnvBuilder;

impl Builder for EnvBuilder {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        let script =
            r#"printf '%s|%s' "${GITHUB_TOKEN-unset}" "${SSH_AUTH_SOCK-unset}" > plugin.zip"#;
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

    /// The reference reported as resolved, if any.
    fn resolved(&self) -> Option<ResolvedRef> {
        self.0.lock().unwrap().iter().find_map(|event| match event {
            BuildEvent::ReferenceResolved { resolved } => Some(resolved.clone()),
            _ => None,
        })
    }
}

/// GitHub's answer for PR 7 of `test/repo` from head repository
/// `head_repo` (`None`: deleted) at `head`: a cross-repository PR.
fn pr_payload(head_repo: Option<&str>, head: &str) -> serde_json::Value {
    let repo = |id: u64, full_name: &str| {
        serde_json::json!({
            "id": id,
            "name": full_name.rsplit('/').next(),
            "full_name": full_name,
            "url": format!("https://api.github.com/repos/{full_name}"),
        })
    };
    let label = head_repo.map(|r| format!("{}:feature", r.split('/').next().unwrap_or(r)));
    serde_json::json!({
        "id": 1,
        "number": 7,
        "url": "https://api.github.com/repos/test/repo/pulls/7",
        "title": "Fix",
        "head": { "label": label, "ref": "feature", "sha": head, "repo": head_repo.map(|r| repo(20, r)) },
        "base": { "label": "test:main", "ref": "main", "sha": head, "repo": repo(10, "test/repo") },
    })
}

/// What one hermetic `pr:7` build left behind.
struct Run {
    /// The build's outcome.
    result: Result<BuildOutput>,
    /// Every reported event.
    recorder: Recorder,
    /// The cache the build used.
    store: Arc<ArtifactStore>,
    /// PR 7's head commit.
    head: String,
    /// Keeps the origin, cache and output directories alive.
    _dirs: [TempDir; 3],
}

/// Build (or, with `warm`, only warm the cache with) `pr:7` of the
/// `test/repo` project through [`BuildCommand::execute`], GitHub answering
/// that the PR's head lives in `head_repo`, with `approval`, a store, and
/// the `file://` origin serving the PR's head.
async fn build_fork_pr(head_repo: Option<&str>, approval: ForkApproval, warm: bool) -> Run {
    build_pr_claiming(head_repo, approval, warm, None).await
}

/// [`build_fork_pr`], GitHub reporting `claimed` as the PR's head commit
/// instead of the one `refs/pull/7/head` serves (`None`: that one).
async fn build_pr_claiming(
    head_repo: Option<&str>,
    approval: ForkApproval,
    warm: bool,
    claimed: Option<&str>,
) -> Run {
    let origin = make_bare_remote_repo();
    let head = set_pull_head(origin.path(), 7, "fork work");
    let claimed = claimed.unwrap_or(&head);
    let cache = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
    let mut registry = ProjectRegistry::new();
    registry.register(Project {
        name: "test".to_string(),
        repo_url: file_url(&origin),
        owner: OWNER.to_string(),
        repo: REPO.to_string(),
        default_branch: "main".to_string(),
        is_private: false,
        has_releases: false,
        builder: Box::new(EnvBuilder),
    });
    let config = Config::new(cache.path().to_path_buf());
    let payload = pr_payload(head_repo, claimed).to_string();
    let github = github::fake::client_routes(&[("/repos/test/repo/pulls/7", 200, &payload)]);
    let cmd = BuildCommand::new(&github, &registry, &config, Some(Arc::clone(&store)));
    // A warm delivers nothing: its request carries no output directory.
    let output_dir = if warm {
        PathBuf::new()
    } else {
        out.path().to_path_buf()
    };
    let request = BuildRequest::new("test", "pr:7", output_dir)
        .version(Some("1.0.0".to_string()))
        .fork_approval(approval);
    let recorder = Recorder::default();
    let result = cmd.execute(request, &recorder, warm).await;
    Run {
        result,
        recorder,
        store,
        head,
        _dirs: [origin, cache, out],
    }
}

/// The single delivered artifact's contents.
fn delivered(output: &BuildOutput) -> String {
    assert_eq!(output.result.artifacts.len(), 1, "{:?}", output.result);
    std::fs::read_to_string(&output.result.artifacts[0].path).unwrap()
}

/// Whether `run`'s store holds a build of its head.
fn cached(run: &Run) -> bool {
    run.store
        .find_by_commit("test", "1.0.0", &run.head)
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn a_fork_pr_of_the_registry_owner_builds_unapproved_and_is_cached() {
    // Another repository of the owner, its login in another case.
    let run = build_fork_pr(Some("TEST/repo-ghsa-fork"), ForkApproval::Deny, false).await;

    let output = run.result.as_ref().expect("trusted: no approval needed");
    assert_eq!(output.commit, run.head, "the pinned PR head");
    assert!(cached(&run), "stored like a same-repo PR");
    let resolved = run.recorder.resolved().expect("reported");
    let fork = resolved.fork.expect("still reported as a fork");
    assert!(fork.trusted_owner, "{fork:?}");
    assert_eq!(fork.head_repo.as_deref(), Some("TEST/repo-ghsa-fork"));
}

#[tokio::test]
async fn a_fork_pr_of_the_registry_owner_can_warm_the_cache() {
    let run = build_fork_pr(Some("test/other"), ForkApproval::Deny, true).await;

    assert!(run.result.is_ok(), "{:?}", run.result);
    assert!(cached(&run));
}

#[tokio::test]
async fn a_fork_pr_of_the_registry_owner_is_still_checked_out_strictly() {
    // GitHub reports a head the fetched PR ref doesn't contain: a trusted
    // fork never falls back to the ref's tip (as a same-repo PR would).
    let moved = "b".repeat(40);
    let run = build_pr_claiming(Some("test/other"), ForkApproval::Deny, false, Some(&moved)).await;

    let err = run
        .result
        .as_ref()
        .expect_err("pinned to the resolved head");
    assert!(
        err.to_string()
            .contains("doesn't contain resolved commit bbbbbbb"),
        "{err}"
    );
    assert!(!run.recorder.ran_a_step(), "nothing run");
    assert!(!cached(&run));
}

#[tokio::test]
async fn a_fork_pr_with_an_unknown_head_is_refused_before_anything_is_cloned() {
    // Whatever the owner and the approval: a fork builds only a pinned head.
    for head_repo in [Some("test/other"), Some("jay/repo")] {
        for claimed in ["", "a219de9"] {
            let run = build_pr_claiming(head_repo, ForkApproval::Any, false, Some(claimed)).await;

            let err = run.result.as_ref().expect_err("unpinned");
            assert!(
                matches!(err, Error::Git(m) if m.contains("PR #7 comes from a fork and its head commit is unknown")),
                "{head_repo:?} {claimed:?}: {err:?}"
            );
            assert!(
                !run.recorder.cloned(),
                "{head_repo:?} {claimed:?}: nothing cloned"
            );
            assert!(
                !run.recorder.ran_a_step(),
                "{head_repo:?} {claimed:?}: nothing run"
            );
            assert!(
                run.recorder.resolved().is_none(),
                "refused before it is reported"
            );
            assert!(!cached(&run));
        }
    }
}

#[test]
fn refuse_unpinned_fork_needs_a_full_head_sha_for_forks_only() {
    let resolved = |fork: bool, commit: Option<&str>| ResolvedRef {
        input: "pr:7".to_string(),
        source: RefSource::PullRequest(7),
        git_ref: "me:feature".to_string(),
        commit_sha: commit.map(str::to_string),
        fork: fork.then(|| ForkInfo {
            head_repo: Some("me/repo".to_string()),
            head_label: Some("me:feature".to_string()),
            trusted_owner: true,
        }),
    };
    let full = "a".repeat(40);
    assert!(refuse_unpinned_fork(&resolved(true, Some(&full))).is_ok());
    for commit in [None, Some(""), Some("aaaaaaa"), Some("not-a-sha")] {
        let err = refuse_unpinned_fork(&resolved(true, commit)).unwrap_err();
        assert!(matches!(err, Error::Git(_)), "{commit:?}: {err:?}");
    }
    // A same-repo PR may still build its fetched tip (with a warning).
    assert!(refuse_unpinned_fork(&resolved(false, None)).is_ok());
}

#[tokio::test]
async fn another_owners_fork_pr_is_refused_before_anything_is_cloned() {
    for head_repo in [Some("test-x/repo"), Some("jay/repo"), None] {
        let run = build_fork_pr(head_repo, ForkApproval::Deny, false).await;

        assert!(
            matches!(&run.result, Err(Error::ForkNotApproved { pr: 7, commit: Some(c), .. }) if *c == run.head),
            "{head_repo:?}: {:?}",
            run.result
        );
        assert!(!run.recorder.cloned(), "{head_repo:?}: nothing cloned");
        assert!(!run.recorder.ran_a_step(), "{head_repo:?}: nothing run");
        assert!(!cached(&run), "{head_repo:?}");
        let fork = run.recorder.resolved().and_then(|r| r.fork);
        assert!(fork.is_some_and(|f| !f.trusted_owner), "{head_repo:?}");
    }
}

#[tokio::test]
async fn an_approved_fork_pr_of_another_owner_is_still_never_cached() {
    let run = build_fork_pr(Some("jay/repo"), ForkApproval::Any, false).await;

    let output = run.result.as_ref().expect("approved");
    assert_eq!(output.commit, run.head);
    assert!(!cached(&run));
}

/// Runs in the child process [`credentials_reach_only_trusted_fork_builds`]
/// starts with the [`MARKERS`] set; a no-op in a normal run.
#[tokio::test]
async fn credentials_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let markers = MARKERS.map(|(_, value)| value).join("|");
    let trusted = build_fork_pr(Some("test/other"), ForkApproval::Deny, false).await;
    assert_eq!(delivered(trusted.result.as_ref().unwrap()), markers);

    let untrusted = build_fork_pr(Some("jay/repo"), ForkApproval::Any, false).await;
    assert_eq!(delivered(untrusted.result.as_ref().unwrap()), "unset|unset");
}

#[test]
fn credentials_reach_only_trusted_fork_builds() {
    // Setting variables in this (multi-threaded) test process is unsound:
    // re-run the child test as a child process with them set.
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let name = format!("{module}::credentials_child");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1");
    for (var, value) in MARKERS {
        child.env(var, value);
    }
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    // Guards against a filter that matched nothing (0 tests also passes).
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

#[test]
fn warming_is_refused_for_untrusted_fork_prs_only() {
    let fork = |trusted_owner: bool| ResolvedRef {
        input: "pr:7".to_string(),
        source: RefSource::PullRequest(7),
        git_ref: "me:feature".to_string(),
        commit_sha: Some("a".repeat(40)),
        fork: Some(ForkInfo {
            head_repo: Some("me/repo".to_string()),
            head_label: Some("me:feature".to_string()),
            trusted_owner,
        }),
    };
    assert!(refuse_fork_warm(&fork(true), true).is_ok(), "owner's fork");
    assert!(matches!(
        refuse_fork_warm(&fork(false), true),
        Err(Error::Cache(_))
    ));
}

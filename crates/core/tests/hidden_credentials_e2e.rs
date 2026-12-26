//! End-to-end test of the credentials a build's commands print: apvm's
//! GitHub token never reaches the build's error or its events, whichever
//! pipeline built. The credentials of the environment are tested in
//! `build/runner.rs`.
//!
//! Requires `git` and `sh` in `PATH`, so the file is Unix-gated.
#![cfg(unix)]

use std::path::Path;
use std::sync::Mutex;

use apvm_core::build::plugins::{BuildArtifact, Builder, ToolDependency, VersionRequirement};
use apvm_core::build::progress::BuildStep;
use apvm_core::projects::Project;
use apvm_core::{
    Apvm, BuildContext, BuildEvent, BuildRequest, ClosureReporter, Config, ForkApproval,
    LocalSource, Result,
};

/// apvm's token, which the repository's file `f` holds.
const TOKEN: &str = "ghp_FAKEFAKEFAKEFAKE";

/// Prints `f` on stderr and fails, as the install of an optional tool and as
/// its only step.
struct Leaky;

impl Builder for Leaky {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["f"]
    }
    fn tool_dependencies(&self) -> Vec<ToolDependency> {
        let install = vec!["cat f >&2; exit 1"];
        vec![ToolDependency::optional_with_install(
            "apvm-test-missing-tool",
            install,
        )]
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        vec![BuildStep::new("package", "cat f >&2; exit 1")]
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(vec![])
    }
}

/// Run git in `dir`.
fn git(dir: &Path, args: &[&str]) {
    let settings = ["user.email=t@t", "user.name=t", "commit.gpgsign=false"];
    let out = apvm_core::git::command()
        .args(settings.iter().flat_map(|setting| ["-c", setting]))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {stderr}");
}

#[tokio::test]
async fn a_build_never_shows_the_token_its_commands_print() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("f"), format!("T={TOKEN}.")).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["add", "f"]);
    git(&repo, &["commit", "-qm", "one"]);

    let config = Config::with_token(TOKEN, root.path().join("cache"));
    let mut apvm = Apvm::new_empty(config).unwrap();
    apvm.register_project(Project {
        name: "src".to_string(),
        repo_url: repo.to_string_lossy().to_string(),
        owner: "test".to_string(),
        repo: "fixture".to_string(),
        default_branch: "main".to_string(),
        is_private: false,
        has_releases: false,
        builder: Box::new(Leaky),
    });

    for local in [None, Some(LocalSource::new(&repo))] {
        let warnings = Mutex::new(Vec::new());
        let reporter = ClosureReporter::new(|event: &BuildEvent| {
            if let BuildEvent::Warning(text) = event {
                warnings.lock().unwrap().push(text.clone());
            }
        });
        let git_ref = if local.is_some() {
            "main"
        } else {
            "branch:main"
        };
        let request = BuildRequest::new("src", git_ref, root.path().join("out"))
            .version(Some("1.0.0".to_string()))
            .local(local)
            .fork_approval(ForkApproval::Any);
        let error = apvm.build(request, &reporter).await.unwrap_err();
        let failed = "Build error: Command 'cat f >&2; exit 1' failed with exit code Some(1): \
                      T=[REDACTED].";
        assert_eq!(error.to_string(), failed, "{git_ref}");
        let warning = format!("Failed to install optional tool 'apvm-test-missing-tool': {failed}");
        assert_eq!(*warnings.lock().unwrap(), [warning], "{git_ref}");
    }
}

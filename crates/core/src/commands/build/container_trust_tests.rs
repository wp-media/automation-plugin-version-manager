//! Code of others in a container: asked about as on the system, never cached,
//! and let into no container that has something of this machine. Whole builds
//! over the [`Stage`] of [`super::container_tests`], each in a process of its
//! own.

use apvm_container::test_support::PODMAN_MOUNTS;
use apvm_container::{Error as Failure, Kind, Php};

use super::BuildRequest;
use super::container_tests::{BothBuilder, IN_CONTAINER, Stage, at, both, on_system, origins};
use super::from_repo_tests::{pr_json, repo_json};
use crate::build::ArtifactOrigin::Built;
use crate::build::container::tests::working_engine;
use crate::build::stand_ins::in_child;
use crate::commands::{ContainerOrigin, ContainerRequest, ForkApproval, LocalSource};
use crate::deploy::error_code;
use crate::error::Error;
use crate::git::GitHubRepo;
use crate::git::testutil::{git, set_pull_head};
use crate::process::test_support::{must_end, runtime};

/// The ways to code that is not in the project's repository.
#[derive(Debug, Clone, Copy)]
pub(super) enum From {
    /// A PR whose head is in another repository.
    Fork,
    /// `--repo`.
    LocalRepo,
    /// `--from-repo`.
    OtherRepo,
}

/// All of them.
pub(super) const EVERY: [From; 3] = [From::Fork, From::LocalRepo, From::OtherRepo];

/// A build of `main`, or of PR 7 on top of it.
pub(super) struct Asked {
    /// The request, on the system and without an approval.
    pub(super) request: BuildRequest,
    /// The commit it builds.
    pub(super) commit: String,
}

impl From {
    /// Prepares `stage` for a build of such code.
    ///
    /// # Arguments
    ///
    /// * `stage` - Its GitHub and its repository are changed
    /// * `owner` - Whose code it is: `test` is the project's owner, whom a
    ///   build trusts
    pub(super) fn asked(self, stage: &mut Stage, owner: &str) -> Asked {
        const DATE: &str = "2025-04-01T10:00:00";
        let origin = stage.origin.path().to_path_buf();
        let commit = stage.commit();
        match self {
            Self::Fork => {
                let commit = set_pull_head(&origin, 7, "their work");
                let pr = pr_json("test/repo", &format!("{owner}/fork"), &commit);
                stage.github = vec![("/repos/test/repo/pulls/7".to_string(), pr)];
                let request = at("pr:7", on_system());
                Asked { request, commit }
            }
            Self::LocalRepo => {
                let url = format!("https://github.com/{owner}/repo.git");
                git(&origin, &["config", "remote.origin.url", &url], DATE);
                let request = at("HEAD", on_system()).local(Some(LocalSource::new(origin)));
                Asked { request, commit }
            }
            Self::OtherRepo => {
                let name = format!("{owner}/other");
                let repo = repo_json(&name, false, "main");
                stage.github = vec![(format!("/repos/{name}"), repo)];
                let repo = GitHubRepo::parse(&name).unwrap();
                let request = on_system().from_repo(Some(repo));
                Asked { request, commit }
            }
        }
    }

    /// The refusal of `jay`'s code, up to where its scripts would run, and
    /// after that.
    fn refusal(self, stage: &Stage, commit: &str) -> (String, String) {
        let origin = stage.origin.path().canonicalize().unwrap();
        match self {
            Self::Fork => (
                "PR #7 comes from a fork (jay:feature), not from the project's repository, and \
                 was not approved: building it would run that fork's own scripts (npm, composer)"
                    .to_string(),
                format!("Commit: {commit}"),
            ),
            Self::LocalRepo => (
                format!(
                    "Local repository '{}' is not a repository of the project's owner on \
                     github.com (origin: https://github.com/jay/repo.git), and was not approved: \
                     building it would run that code's own scripts (npm, composer)",
                    origin.display()
                ),
                format!("Commit: {commit}"),
            ),
            Self::OtherRepo => (
                "'branch:main' of jay/other is not from the project's repository and was not \
                 approved: building it would run that repository's own scripts (npm, composer)"
                    .to_string(),
                format!("Approve commit {commit} to build it"),
            ),
        }
    }
}

/// `request` in a container of Podman.
pub(super) fn in_podman(request: BuildRequest) -> BuildRequest {
    request.container(Some(ContainerRequest::new().engine(Some(Kind::Podman))))
}

/// Every approval that a build of `commit` can carry.
fn approvals(commit: &str) -> [ForkApproval; 2] {
    [ForkApproval::Any, ForkApproval::Commit(commit.to_string())]
}

/// Run the test `name` with a [`Stage`] over a healthy Podman, in a process of
/// its own; a hanging one fails.
fn test(name: &str, check: impl AsyncFnOnce(&mut Stage) + Send + 'static) {
    in_child(module_path!(), name, |tools| {
        must_end(move || {
            let runtime = runtime();
            let podman = working_engine(&tools, Kind::Podman);
            let mut stage = Stage::new(podman, BothBuilder::default());
            runtime.block_on(async { check(&mut stage).await });
            drop(runtime);
        });
    });
}

/// Lets the user's settings add a folder and a device to every container.
pub(super) fn add_mounts(stage: &Stage) {
    let more = "9 8 0:1 /home/me /mine rw - ext4 /dev/sda1 rw\n/dev/fuse\n";
    let mounts = format!("{}\n{more}", PODMAN_MOUNTS.trim_end());
    std::fs::write(stage.docker_dir.join("mounts"), mounts).unwrap();
}

/// Check that nothing of a build was delivered or cached.
fn assert_nothing_made(stage: &Stage) {
    assert_eq!(std::fs::read_dir(stage.out.path()).unwrap().count(), 0);
    assert_eq!(stage.cached(), [""; 0]);
}

#[test]
fn code_of_others_is_asked_about_before_the_clone_and_before_any_engine() {
    let name = "code_of_others_is_asked_about_before_the_clone_and_before_any_engine";
    test(name, async |stage: &mut Stage| {
        const ON_SYSTEM: &str = "on this machine with your permissions";
        const IN_CONTAINER: &str = "in a container, where they cannot read your files, keys or \
                                    token but reach the internet and your network";
        stage.docker.forbid();
        for from in EVERY {
            let Asked { request, commit } = from.asked(stage, "jay");
            let (before, after) = from.refusal(stage, &commit);
            let stale = ForkApproval::Commit("b".repeat(40));
            let mut stale_texts = Vec::new();
            for (request, place) in [
                (request.clone(), ON_SYSTEM),
                (in_podman(request), IN_CONTAINER),
            ] {
                let refused = stage.run(request.clone(), false).await.unwrap_err();
                assert_eq!(refused.to_string(), format!("{before} {place}. {after}"));
                assert_eq!(error_code(&refused), crate::deploy::NOT_APPROVED);
                assert_eq!(stage.told("start Clone"), [""; 0], "{from:?}");

                let request = request.fork_approval(stale.clone());
                let refused = stage.run(request, false).await.unwrap_err();
                assert_eq!(error_code(&refused), crate::deploy::NOT_APPROVED);
                assert_eq!(stage.told("start Clone"), [""; 0], "{from:?}");
                stale_texts.push(refused.to_string());
                assert_nothing_made(stage);
            }
            assert_eq!(stale_texts[0], stale_texts[1], "names no place");
        }
        assert!(stage.docker.calls().is_empty());
    });
}

/// Check that approved code of others is built each time and never cached, in a
/// Podman whose user added nothing.
async fn assert_never_cached(stage: &mut Stage, from: From) {
    let podman = ContainerOrigin {
        php: Some(Php::V8_1),
        engine: Some(Kind::Podman),
    };
    let Asked { request, commit } = from.asked(stage, "jay");
    for approval in approvals(&commit) {
        let request = in_podman(request.clone()).fork_approval(approval);
        let built = stage.build(request).await;
        assert_eq!(built.commit, commit);
        assert_eq!(origins(&built), both(Built));
        assert_eq!(built.container, Some(podman));
        assert_eq!(stage.cached(), [""; 0]);
    }
}

#[test]
fn an_approved_fork_is_built_each_time_and_never_cached() {
    let name = "an_approved_fork_is_built_each_time_and_never_cached";
    test(name, async |stage: &mut Stage| {
        assert_never_cached(stage, From::Fork).await;
    });
}

#[test]
fn an_approved_local_repository_is_built_each_time_and_never_cached() {
    let name = "an_approved_local_repository_is_built_each_time_and_never_cached";
    test(name, async |stage: &mut Stage| {
        assert_never_cached(stage, From::LocalRepo).await;
    });
}

#[test]
fn an_approved_other_repository_is_built_each_time_and_never_cached() {
    let name = "an_approved_other_repository_is_built_each_time_and_never_cached";
    test(name, async |stage: &mut Stage| {
        assert_never_cached(stage, From::OtherRepo).await;
    });
}

#[test]
fn a_trusted_build_gets_nothing_of_an_untrusted_one_of_its_commit() {
    let name = "a_trusted_build_gets_nothing_of_an_untrusted_one_of_its_commit";
    test(name, async |stage: &mut Stage| {
        for (owner, cached) in [("jay", &[][..]), ("test", &[IN_CONTAINER][..])] {
            // The same commit each time
            let Asked { request, commit } = From::Fork.asked(stage, owner);
            let approval = match owner {
                "jay" => ForkApproval::Any,
                _ => ForkApproval::Deny,
            };
            let request = in_podman(request).fork_approval(approval);
            let built = stage.build(request).await;
            assert_eq!(built.commit, commit);
            assert_eq!(origins(&built), both(Built), "{owner}");
            assert_eq!(stage.cached(), cached, "{owner}");
        }
    });
}

/// Check that approved code of others does not get into a container to which
/// the user's settings add something, and that this container ends.
async fn assert_kept_out(stage: &mut Stage, from: From) {
    add_mounts(stage);
    let Asked { request, commit } = from.asked(stage, "jay");
    for approval in approvals(&commit) {
        let calls_before = stage.docker.calls().len();
        let request = in_podman(request.clone()).fork_approval(approval);
        let refused = stage.run(request, false).await.unwrap_err();

        assert_eq!(
            refused.to_string(),
            "podman gives every container something of this machine: /mine, /dev/fuse. A build \
             of code of others does not start with that: take it out of 'volumes', 'mounts' and \
             'devices' in containers.conf, or out of mounts.conf, and try again"
        );
        assert_eq!(error_code(&refused), "container_failed");
        let Error::Container { error, untrusted } = refused else {
            panic!("not about the container: {refused:?}");
        };
        assert!(matches!(*error, Failure::HostMounts { .. }));
        assert!(untrusted);

        // One container, asked for its mounts, with nothing put in, and ended
        let calls = stage.docker.calls();
        let of = |name: &str| {
            let calls = calls.iter().enumerate().skip(calls_before);
            // A remote Podman's `run` has an option before it
            let is_it = |call: &[String]| {
                let at = usize::from(call[0] == "--remote");
                call[at] == name
            };
            calls.filter(|(_, call)| is_it(call)).collect::<Vec<_>>()
        };
        let (runs, execs) = (of("run"), of("exec"));
        assert_eq!((runs.len(), execs.len()), (1, 1));
        let ended = format!("calls/{}/ended", runs[0].0 + 1);
        assert!(stage.docker_dir.join(ended).exists(), "it runs on");
        let asks = execs[0].1.iter().any(|arg| arg.contains("mountinfo"));
        assert!(asks, "{:?}", execs[0].1);
        assert!(!stage.docker_dir.join("work").exists());
        assert_eq!(stage.told("start Build"), [""; 0]);
        assert_nothing_made(stage);
    }
}

#[test]
fn a_fork_gets_into_no_container_with_something_of_this_machine() {
    let name = "a_fork_gets_into_no_container_with_something_of_this_machine";
    test(name, async |stage: &mut Stage| {
        assert_kept_out(stage, From::Fork).await;
    });
}

#[test]
fn a_local_repository_of_others_gets_into_no_such_container() {
    let name = "a_local_repository_of_others_gets_into_no_such_container";
    test(name, async |stage: &mut Stage| {
        assert_kept_out(stage, From::LocalRepo).await;
    });
}

#[test]
fn another_owners_repository_gets_into_no_such_container() {
    let name = "another_owners_repository_gets_into_no_such_container";
    test(name, async |stage: &mut Stage| {
        assert_kept_out(stage, From::OtherRepo).await;
    });
}

/// Check that a trusted `request` is built beside what the user's settings add.
async fn assert_built_beside(stage: &mut Stage, request: BuildRequest) {
    add_mounts(stage);
    let built = stage.build(in_podman(request)).await;
    assert_eq!(origins(&built), both(Built));
}

#[test]
fn the_projects_own_code_is_built_beside_what_the_user_adds() {
    let name = "the_projects_own_code_is_built_beside_what_the_user_adds";
    test(name, async |stage: &mut Stage| {
        assert_built_beside(stage, on_system()).await;
        let asked = From::Fork.asked(stage, "test");
        assert_built_beside(stage, asked.request).await;
    });
}

#[test]
fn its_owners_other_repositories_are_built_beside_it_too() {
    let name = "its_owners_other_repositories_are_built_beside_it_too";
    test(name, async |stage: &mut Stage| {
        for from in [From::LocalRepo, From::OtherRepo] {
            let asked = from.asked(stage, "test");
            assert_built_beside(stage, asked.request).await;
        }
    });
}

/// As every Podman on macOS and Windows: the fake one refuses what such a
/// program does not know, also while the images are made.
#[test]
fn a_podman_on_another_machine_builds_and_keeps_code_of_others_out_too() {
    let name = "a_podman_on_another_machine_builds_and_keeps_code_of_others_out_too";
    test(name, async |stage: &mut Stage| {
        stage.docker.work_remotely();
        assert_kept_out(stage, From::Fork).await;
        std::fs::remove_file(stage.docker_dir.join("complete")).unwrap();
        let built = stage.build(in_podman(on_system())).await;
        assert_eq!(origins(&built), both(Built));
        let commits = stage.docker.calls().into_iter();
        assert_eq!(commits.filter(|call| call[0] == "commit").count(), 2);
    });
}

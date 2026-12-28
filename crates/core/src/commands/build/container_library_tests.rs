//! When a plugin's private libraries are fetched for a build in a container,
//! and for whose code. Whole builds over the [`Stage`] of
//! [`super::container_tests`], each in a process of its own.

use apvm_container::Kind;

use super::container_tests::{
    BothBuilder, DOCKER, IN_CONTAINER, Stage, assert_downloads, at, both, in_container, on_system,
    origins, pinned, reason,
};
use super::container_trust_tests::{Asked, EVERY, From, add_mounts, in_podman};
use crate::build::ArtifactOrigin::{Built, Cache};
use crate::build::container::tests::private_libraries::{GitHubStandIn, LIBRARIES, TOKEN};
use crate::build::container::tests::working_engine;
use crate::build::stand_ins::in_child;
use crate::commands::ForkApproval;
use crate::deploy::{NOT_APPROVED, error_code};
use crate::process::test_support::{must_end, runtime};

/// The warning that code of others gets them.
const WARNING: &str = "warning: This code gets the 2 private libraries test needs, with their \
                       history, and could send them out.";

/// Run the test `name` with a [`Stage`] over an engine of `kind`, for a plugin
/// that needs [`LIBRARIES`], with a token and a github.com that has them.
fn test(
    name: &str,
    kind: Kind,
    check: impl AsyncFnOnce(&mut Stage, &GitHubStandIn) + Send + 'static,
) {
    in_child(module_path!(), name, |tools| {
        let github = GitHubStandIn::new(&tools);
        must_end(move || {
            let runtime = runtime();
            let builder = BothBuilder::needing(LIBRARIES);
            let mut stage = Stage::new(working_engine(&tools, kind), builder);
            stage.token = Some(TOKEN.into());
            runtime.block_on(async { check(&mut stage, &github).await });
            drop(runtime);
        });
    });
}

#[test]
fn only_a_build_in_a_container_fetches_them_and_only_when_it_builds() {
    let name = "only_a_build_in_a_container_fetches_them_and_only_when_it_builds";
    test(
        name,
        Kind::Docker,
        async |stage: &mut Stage, github: &GitHubStandIn| {
            assert_downloads(stage).await;
            stage.build(on_system()).await;
            assert_eq!(github.asked(), [""; 0]);

            let built = stage.build(in_container()).await;
            assert_eq!((origins(&built), built.container), (both(Built), DOCKER));
            assert_eq!(github.asked(), GitHubStandIn::ALL);
            assert_eq!(stage.told("private libraries"), {
                let step = "step Fetching the private libraries";
                [format!("start {step}"), format!("end {step}")]
            });

            // Found before the clone, and after the checkout
            for request in [pinned(in_container()), in_container()] {
                let served = stage.build(request).await;
                assert_eq!(origins(&served), both(Cache));
            }
            stage.inside = true;
            let refused = stage.run(in_container(), false).await;
            assert_eq!(reason(refused), "insideContainer");
            assert_eq!(github.asked(), GitHubStandIn::ALL, "no more than before");
            assert!(stage.cached().contains(&IN_CONTAINER.to_string()));
        },
    );
}

/// Check that code of others gets them only once it is approved, and is warned
/// about each time, before they are fetched.
async fn assert_approval_first(stage: &mut Stage, github: &GitHubStandIn, from: From) {
    let Asked { request, commit } = from.asked(stage, "jay");
    let request = in_podman(request);
    let refused = stage.run(request.clone(), false).await.unwrap_err();
    assert_eq!(error_code(&refused), NOT_APPROVED);
    assert_eq!(github.asked(), [""; 0]);
    assert_eq!(stage.told(WARNING), [""; 0]);

    let approval = ForkApproval::Commit(commit);
    let built = stage.build(request.fork_approval(approval)).await;
    assert_eq!(origins(&built), both(Built));
    assert_eq!(github.asked(), GitHubStandIn::ALL);
    let told = stage.told("private libraries");
    assert_eq!(told.len(), 3, "{told:?}");
    assert_eq!(told[0], WARNING);
    assert_eq!(told[1], "start step Fetching the private libraries");
}

#[test]
fn an_approved_fork_gets_them() {
    test(
        "an_approved_fork_gets_them",
        Kind::Podman,
        async |stage: &mut Stage, github: &GitHubStandIn| {
            assert_approval_first(stage, github, From::Fork).await;
        },
    );
}

#[test]
fn an_approved_local_repository_gets_them() {
    test(
        "an_approved_local_repository_gets_them",
        Kind::Podman,
        async |stage: &mut Stage, github: &GitHubStandIn| {
            assert_approval_first(stage, github, From::LocalRepo).await;
        },
    );
}

#[test]
fn an_approved_other_repository_gets_them() {
    test(
        "an_approved_other_repository_gets_them",
        Kind::Podman,
        async |stage: &mut Stage, github: &GitHubStandIn| {
            assert_approval_first(stage, github, From::OtherRepo).await;
        },
    );
}

#[test]
fn code_of_the_projects_owner_gets_them_without_a_warning() {
    test(
        "code_of_the_projects_owner_gets_them_without_a_warning",
        Kind::Podman,
        async |stage: &mut Stage, github: &GitHubStandIn| {
            for (n, from) in EVERY.into_iter().enumerate() {
                let Asked { request, .. } = from.asked(stage, "test");
                stage.build(in_podman(request)).await;
                assert_eq!(github.asked().len(), 4 * (n + 1), "{from:?}");
                assert_eq!(stage.told("warning: "), [""; 0], "{from:?}");
            }
        },
    );
}

#[test]
fn they_get_into_no_container_with_something_of_this_machine() {
    test(
        "they_get_into_no_container_with_something_of_this_machine",
        Kind::Podman,
        async |stage: &mut Stage, _: &GitHubStandIn| {
            add_mounts(stage);
            let Asked { request, .. } = From::Fork.asked(stage, "jay");
            let request = in_podman(request).fork_approval(ForkApproval::Any);
            let refused = stage.run(request, false).await;
            assert_eq!(reason(refused), "hostMounts");
            assert!(!stage.docker_dir.join("work").exists());
        },
    );
}

#[test]
fn without_a_token_a_system_build_still_works() {
    test(
        "without_a_token_a_system_build_still_works",
        Kind::Docker,
        async |stage: &mut Stage, github: &GitHubStandIn| {
            stage.token = None;
            stage.build(on_system()).await;
            let refused = stage.run(at("branch:main", in_container()), false).await;
            let error = refused.unwrap_err();
            assert_eq!(error_code(&error), "build_failed");
            let text = "which apvm's GitHub token cannot read: use a token that can";
            assert!(error.to_string().ends_with(text), "{error}");
            assert_eq!(github.asked(), [""; 0]);
        },
    );
}

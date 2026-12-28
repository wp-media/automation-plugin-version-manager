use apvm_container::Kind::{Docker, Podman};

use super::*;
use crate::build::plugins::{BuildArtifact, Builder};
use crate::build::{BuildContext, BuildStep};
use crate::error::Result;
use crate::projects::ProjectRegistry;

/// A builder without a container build. All that apvm knows have one.
struct Plain;

impl Builder for Plain {
    fn setup_commands(&self) -> Vec<BuildStep> {
        Vec::new()
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        Vec::new()
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(Vec::new())
    }
}

/// A project that cannot be built in a container.
fn plain() -> Project {
    Project {
        name: "plain".to_string(),
        repo_url: "https://github.com/o/plain.git".to_string(),
        owner: "o".to_string(),
        repo: "plain".to_string(),
        default_branch: "main".to_string(),
        is_private: false,
        has_releases: false,
        builder: Box::new(Plain),
    }
}

/// A single-threaded runtime. Not the one of `process::test_support`, which is
/// for Unix only: most tests here run on Windows too.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// What `advisor` finds.
fn found(advisor: &Advisor) -> Option<Presence> {
    runtime().block_on(advisor.presence())
}

#[test]
fn a_container_is_recommended_for_every_plugin_of_apvm_but_for_no_other() {
    let known = ProjectRegistry::with_known_projects();
    for project in known.list() {
        let advisor = Advisor::recommend(project, None);
        assert!(advisor.look.is_some(), "{}", project.name);
    }
    assert_eq!(Advisor::recommend(&plain(), None), Advisor::warn_only());
    assert_eq!(found(&Advisor::warn_only()), None);
}

#[test]
fn what_is_known_already_is_told_as_it_is() {
    for presence in [
        Presence::Usable(Podman),
        Presence::Silent(Docker),
        Presence::Absent { wanted: None },
        Presence::Foreign {
            wanted: Some(Docker),
        },
    ] {
        assert_eq!(found(&Advisor::knowing(presence)), Some(presence));
    }
}

#[test]
fn only_one_with_the_same_look_is_equal() {
    let absent = Presence::Absent { wanted: None };
    let one = Advisor::knowing(absent);
    assert_eq!(one, one.clone());
    assert_ne!(one, Advisor::knowing(absent));
    assert_ne!(one, Advisor::warn_only());
    assert_eq!(Advisor::warn_only(), Advisor::warn_only());
    let elsewhere = one.clone().on_windows(!cfg!(windows));
    assert_ne!(one, elsewhere);
    assert_eq!(one.is_on_windows(), cfg!(windows));
}

/// The engine is looked for once, whoever asks first, and is the one the user
/// chose.
#[cfg(unix)]
#[test]
fn all_clones_share_one_look_for_the_engine_the_user_chose() {
    use crate::build::stand_ins::in_child;
    use apvm_container::test_support::FakeEngine;

    let name = "all_clones_share_one_look_for_the_engine_the_user_chose";
    in_child(module_path!(), name, |tools| {
        let docker = FakeEngine::install(tools.dir(), "docker");
        let podman = FakeEngine::install(tools.dir(), "podman");
        let known = ProjectRegistry::with_known_projects();
        let rocket = known.get("wp-rocket").unwrap();

        let advisor = Advisor::recommend(rocket, Some(Podman));
        assert!(
            podman.calls().is_empty(),
            "asked before anybody wants to know"
        );
        let clone = advisor.clone();
        let both = runtime().block_on(async { tokio::join!(advisor.presence(), clone.presence()) });
        let usable = Some(Presence::Usable(Podman));
        assert_eq!(both, (usable, usable));
        let calls = podman.calls().len();
        assert_eq!(found(&advisor), usable);
        assert_eq!(podman.calls().len(), calls, "asked again");
        assert!(docker.calls().is_empty(), "not the chosen one");

        assert_eq!(found(&Advisor::recommend(&plain(), Some(Docker))), None);
        assert!(docker.calls().is_empty());
        let any = Advisor::recommend(rocket, None);
        assert_eq!(found(&any), Some(Presence::Usable(Docker)));
    });
}

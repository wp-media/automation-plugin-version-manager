//! When a build tells what is to know about this system, such as a PHP that is
//! not the plugin's lowest one ([`BuildRequest::advisor`]): once, right before its commands, and never
//! when nothing is built or nobody asked. `composer` and the engine are stand-ins.

use std::sync::Mutex;

use apvm_config::Config;
use apvm_container::test_support::FakeEngine;
use apvm_container::{Kind, Presence};
use tempfile::TempDir;

use super::delivery_tests::{Fixture, RELEASE, SourceBuilder};
use super::{BuildCommand, BuildOutput, BuildRequest, WarmRequest};
use crate::build::progress::{BuildEvent, BuildPhase, ClosureReporter, SystemBuild};
use crate::build::stand_ins::{StandIns, in_child};
use crate::build::{ArtifactOrigin, PhpDiffers, PhpVersion};
use crate::commands::Advisor;
use crate::error::Result;
use crate::git::testutil::{commit_change, git_stdout};
use crate::process::test_support;
use crate::projects::ProjectRegistry;

/// The plugin's main file, with `header` among its headers.
fn main_file(header: &str) -> String {
    format!("<?php\n/**\n * Plugin Name: Test\n{header} */\n")
}

/// The header of a plugin for PHP 7.4 or later.
const FROM_7_4: &str = " * Requires PHP: 7.4\n";

/// The `test` project, whose main file has `header`, and an empty cache.
fn fixture(header: &str) -> Fixture {
    let builder = SourceBuilder {
        main_file: Some("f"),
        ..SourceBuilder::default()
    };
    let fixture = Fixture::building(None, builder);
    let origin = fixture.origin.path();
    commit_change(origin, &main_file(header), "2025-02-01T10:00:00");
    fixture
}

/// Run `request` (a warm with `is_warm`) over `fixture`'s cache.
///
/// # Returns
///
/// Its outcome and its events.
fn run(
    fixture: &Fixture,
    request: BuildRequest,
    is_warm: bool,
) -> (Result<BuildOutput>, Vec<BuildEvent>) {
    let config = Config::new(fixture.cache.path().to_path_buf());
    let store = Some(std::sync::Arc::clone(&fixture.store));
    let events = Mutex::new(Vec::new());
    let reporter = ClosureReporter::new(|event: &BuildEvent| {
        events.lock().unwrap().push(event.clone());
    });
    let output = test_support::runtime().block_on(async {
        let route = "/repos/test/repo/releases/tags/v1.0.0";
        let github = crate::github::fake::client_routes(&[(route, 200, RELEASE)]);
        let command = BuildCommand::new(&github, &fixture.registry, &config, store);
        command.execute(request, &reporter, is_warm).await
    });
    (output, events.into_inner().unwrap())
}

/// A build of `git_ref` that checks the PHP, delivering to `out`.
fn build(git_ref: &str, out: &TempDir) -> BuildRequest {
    BuildRequest::new("test", git_ref, out.path()).advise(Some(Advisor::warn_only()))
}

/// What the events tell about the system, checking that it comes right before
/// the first look at the build's tools.
fn told(events: &[BuildEvent]) -> Vec<SystemBuild> {
    let is_tool_check = |event: &BuildEvent| {
        matches!(
            event,
            BuildEvent::PhaseStarted {
                phase: BuildPhase::DependencyCheck,
                ..
            }
        )
    };
    let mut found = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if let BuildEvent::SystemBuild(system) = event {
            assert!(is_tool_check(&events[index + 1]), "{events:?}");
            found.push(*system);
        }
    }
    found
}

/// PHP `used` in place of 7.4.
fn instead_of_7_4(used: (u32, u32)) -> [SystemBuild; 1] {
    let php = |(major, minor)| PhpVersion { major, minor };
    [SystemBuild {
        php: PhpDiffers::between(php(used), php((7, 4)), None),
        ..SystemBuild::default()
    }]
}

/// Where the one artifact of a build came from.
fn origin_of(output: Result<BuildOutput>) -> ArtifactOrigin {
    let artifacts = output.unwrap().result.artifacts;
    assert_eq!(artifacts.len(), 1, "{artifacts:?}");
    artifacts[0].origin
}

#[test]
fn a_build_tells_it_once_and_what_the_cache_or_a_release_has_never() {
    let name = "a_build_tells_it_once_and_what_the_cache_or_a_release_has_never";
    in_child(module_path!(), name, |tools| {
        tools.composer_with_php("8.3.38");
        let differs = instead_of_7_4((8, 3));
        let fixture = fixture(FROM_7_4);
        let out = TempDir::new().unwrap();
        let main = || build("branch:main", &out);

        let (output, events) = run(&fixture, main(), false);
        assert_eq!(origin_of(output), ArtifactOrigin::Built);
        assert_eq!(told(&events), differs);
        assert_eq!(tools.runs("composer").len(), 1);

        fixture.cache_release();
        let pinned = main().version(Some("1.0.0".to_string()));
        for (request, is_warm, what) in [
            // The version is only known after the checkout: reused there.
            (main(), false, "after the checkout"),
            (pinned.clone(), false, "before the clone"),
            (pinned, true, "a warm"),
            (build("release:v1.0.0", &out), false, "a release"),
        ] {
            let (output, events) = run(&fixture, request, is_warm);
            assert_eq!(origin_of(output), ArtifactOrigin::Cache, "{what}");
            assert!(told(&events).is_empty(), "{what}");
            assert!(tools.runs("composer").is_empty(), "{what}: asked");
        }

        let (output, events) = run(&fixture, main().no_cache(true), false);
        assert_eq!(origin_of(output), ArtifactOrigin::Built);
        assert_eq!(told(&events), differs, "built again, told again");
    });
}

#[test]
fn a_newer_php_is_told_only_if_composer_picks_for_a_newer_one() {
    let name = "a_newer_php_is_told_only_if_composer_picks_for_a_newer_one";
    in_child(module_path!(), name, |tools| {
        let out = TempDir::new().unwrap();
        for (used, pin, expected) in [
            ("8.3.38", "7.4", None),
            ("8.3.38", "8.1", Some(((8, 3), Some((8, 1))))),
            ("5.6.40", "7.4", Some(((5, 6), Some((7, 4))))),
        ] {
            tools.composer_with_php(used);
            let fixture = fixture(FROM_7_4);
            let origin = fixture.origin.path();
            let json = format!(r#"{{"config":{{"platform":{{"php":"{pin}"}}}}}}"#);
            std::fs::write(origin.join("composer.json"), json).unwrap();
            git_stdout(origin, &["add", "composer.json"]);
            commit_change(origin, &main_file(FROM_7_4), "2025-03-01T10:00:00");

            let (output, events) = run(&fixture, build("branch:main", &out), false);

            assert_eq!(origin_of(output), ArtifactOrigin::Built);
            let php = |(major, minor)| PhpVersion { major, minor };
            let expected = expected.map(|(used, pinned)| SystemBuild {
                php: PhpDiffers::between(php(used), php((7, 4)), pinned.map(php)),
                ..SystemBuild::default()
            });
            assert_eq!(told(&events), Vec::from_iter(expected), "{used} {pin}");
            // No process is started in the checkout for it.
            assert_eq!(tools.runs("composer").len(), 1);
        }
    });
}

#[test]
fn a_warm_that_builds_tells_it_too() {
    let name = "a_warm_that_builds_tells_it_too";
    in_child(module_path!(), name, |tools| {
        tools.composer_with_php("5.6.40");
        let warm = WarmRequest::new("test", "branch:main").advise(Some(Advisor::warn_only()));
        let (output, events) = run(&fixture(FROM_7_4), warm.into_build_request(), true);
        assert_eq!(origin_of(output), ArtifactOrigin::Built);
        assert_eq!(told(&events), instead_of_7_4((5, 6)));
    });
}

#[test]
fn a_build_nobody_asked_about_its_php_starts_no_process_for_it() {
    let name = "a_build_nobody_asked_about_its_php_starts_no_process_for_it";
    in_child(module_path!(), name, |tools| {
        tools.composer_with_php("8.3.38");
        tools.put("php", "echo 'PHP 8.3.38 (cli)'");
        let out = TempDir::new().unwrap();
        let unasked = BuildRequest::new("test", "branch:main", out.path());
        // Asked, but the plugin names no PHP it could be compared with.
        for (header, request) in [
            (FROM_7_4, unasked),
            ("", build("branch:main", &out)),
            (" * Requires PHP: >=7.4\n", build("branch:main", &out)),
        ] {
            let (output, events) = run(&fixture(header), request, false);
            assert_eq!(origin_of(output), ArtifactOrigin::Built);
            assert!(told(&events).is_empty(), "{header:?}");
            for tool in ["composer", "php"] {
                assert!(tools.runs(tool).is_empty(), "{header:?}: {tool}");
            }
        }
    });
}

#[test]
fn nothing_is_told_of_the_lowest_php_or_an_unknown_one_and_the_build_goes_on() {
    let name = "nothing_is_told_of_the_lowest_php_or_an_unknown_one_and_the_build_goes_on";
    in_child(module_path!(), name, |tools: StandIns| {
        let out = TempDir::new().unwrap();
        tools.composer_with_php("7.4.3");
        let patch = fixture(" * Requires PHP: 7.4.33\n");
        let (output, events) = run(&patch, build("branch:main", &out), false);
        assert_eq!(origin_of(output), ArtifactOrigin::Built);
        assert!(told(&events).is_empty(), "only another patch version");
        assert_eq!(tools.runs("composer").len(), 1, "asked");

        tools.put("composer", "exit 1");
        let (output, events) = run(&fixture(FROM_7_4), build("branch:main", &out), false);
        assert_eq!(origin_of(output), ArtifactOrigin::Built);
        assert!(told(&events).is_empty(), "a broken composer");
        assert_eq!(tools.runs("composer").len(), 1, "asked");
    });
}

/// An advisor for a plugin with a container build, which looks for Docker.
fn looking() -> Advisor {
    let known = ProjectRegistry::with_known_projects();
    Advisor::recommend(known.get("wp-rocket").unwrap(), Some(Kind::Docker))
}

#[test]
fn an_engine_is_asked_once_and_only_when_there_is_a_reason_and_something_to_build() {
    let name = "an_engine_is_asked_once_and_only_when_there_is_a_reason_and_something_to_build";
    in_child(module_path!(), name, |tools| {
        let docker = FakeEngine::install(tools.dir(), "docker");
        let out = TempDir::new().unwrap();
        let build = |git_ref: &str| build(git_ref, &out).advise(Some(looking()));

        // The lowest PHP, one it is pinned for, and a pinned higher one, which
        // holds in a container too
        for (used, pin) in [
            ("7.4.3", None),
            ("8.3.1", Some("7.4")),
            ("8.3.1", Some("8.1")),
        ] {
            tools.composer_with_php(used);
            let fixture = fixture(FROM_7_4);
            if let Some(pin) = pin {
                let origin = fixture.origin.path();
                let json = format!(r#"{{"config":{{"platform":{{"php":"{pin}"}}}}}}"#);
                std::fs::write(origin.join("composer.json"), json).unwrap();
                git_stdout(origin, &["add", "composer.json"]);
                commit_change(origin, &main_file(FROM_7_4), "2025-03-01T10:00:00");
            }
            let (output, events) = run(&fixture, build("branch:main"), false);
            assert_eq!(origin_of(output), ArtifactOrigin::Built);
            let presence = told(&events).iter().find_map(|system| system.presence);
            assert_eq!(presence, None, "{used} {pin:?}");
            assert!(docker.calls().is_empty(), "{used} {pin:?}: asked");
        }

        tools.composer_with_php("8.3.38");
        let fixture = fixture(FROM_7_4);
        fixture.cache_release();
        let release = build("release:v1.0.0");
        let (output, events) = run(&fixture, release, false);
        assert_eq!(origin_of(output), ArtifactOrigin::Cache);
        assert!(told(&events).is_empty() && docker.calls().is_empty());

        // Two attempts of one command share its advisor
        let request = build("branch:main").no_cache(true);
        let mut asked = Vec::new();
        for _ in 0..2 {
            let (output, events) = run(&fixture, request.clone(), false);
            assert_eq!(origin_of(output), ArtifactOrigin::Built);
            let mut expected = instead_of_7_4((8, 3));
            expected[0].presence = Some(Presence::Usable(Kind::Docker));
            assert_eq!(told(&events), expected);
            asked.push(docker.calls().len());
        }
        assert!(asked[0] > 0 && asked[0] == asked[1], "{asked:?}");

        // Now it is in the cache
        let (output, events) = run(&fixture, build("branch:main"), false);
        assert_eq!(origin_of(output), ArtifactOrigin::Cache);
        assert!(told(&events).is_empty());
        assert_eq!(docker.calls().len(), asked[0], "asked for a cache hit");
    });
}

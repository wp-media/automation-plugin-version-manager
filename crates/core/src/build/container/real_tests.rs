//! Real plugins in a real engine, against the same commit built on the system.
//! Ignored, and never for the engine of a development machine:
//!
//! ```text
//! APVM_E2E_CONTAINER=docker APVM_E2E_THROWAWAY=1 cargo test -p apvm-core --lib real_tests -- --ignored --nocapture
//! ```
//!
//! - `APVM_E2E_CONTAINER`: `docker` or `podman`; without it nothing runs.
//! - `APVM_E2E_THROWAWAY=1`, elsewhere than in GitHub Actions: apvm makes its
//!   images in that engine and removes older ones of its own.
//! - `APVM_E2E_SYSTEM`: set to build on the system too, which needs the
//!   plugins' tools, and to print each file that differs.
//! - `APVM_E2E_PHP`: the lowest PHP the plugins are to need, such as the
//!   system's `8.4`: another PHP gives other libraries.
//!
//! It clones the public repositories from GitHub, without a token.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::Instant;

use super::*;
use crate::build::progress::ClosureReporter;
use crate::commands::checked_out::{CheckedOut, Delivery, Place, build_checked_out};
use crate::git::BuildWorkspace;
use crate::projects::{Project, ProjectRegistry};

/// The files of a zip and their content.
fn files(zip: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut zip = zip::ZipArchive::new(File::open(zip).unwrap()).unwrap();
    (0..zip.len())
        .map(|n| {
            let mut file = zip.by_index(n).unwrap();
            let mut content = Vec::new();
            file.read_to_end(&mut content).unwrap();
            (file.name().unwrap().into_owned(), content)
        })
        .collect()
}

/// Prints what differs between the zip of a container and that of the system.
fn print_differences(container: &Path, system: &Path) {
    let (container, system) = (files(container), files(system));
    let names = container.keys().chain(system.keys());
    let names: std::collections::BTreeSet<_> = names.collect();
    for name in &names {
        match (container.get(*name), system.get(*name)) {
            (Some(one), Some(other)) if one == other => {}
            (Some(one), Some(other)) => {
                let (one, other) = (String::from_utf8_lossy(one), String::from_utf8_lossy(other));
                let first = one
                    .lines()
                    .zip(other.lines())
                    .find(|(one, other)| one != other);
                println!("  differs: {name}: {first:?}");
            }
            (one, _) => println!(
                "  only {}: {name}",
                if one.is_some() { "container" } else { "system" }
            ),
        }
    }
    println!("  {} files compared", names.len());
}

/// The engine to test with, if any is named.
///
/// # Panics
///
/// If the variable has another value, or this is no throwaway machine: the same
/// rule as in `crates/container/tests/common/mod.rs`.
pub(super) fn wanted() -> Option<Kind> {
    let name = std::env::var("APVM_E2E_CONTAINER").ok()?;
    let is = |variable, value| std::env::var(variable).is_ok_and(|has| has == value);
    assert!(
        is("GITHUB_ACTIONS", "true") || is("APVM_E2E_THROWAWAY", "1"),
        "not a throwaway machine: this makes and removes apvm's images"
    );
    let kind = Kind::ALL.into_iter().find(|kind| kind.name() == name);
    Some(kind.expect("APVM_E2E_CONTAINER is docker or podman"))
}

/// A clone of a plugin, at its default branch.
async fn cloned(project: &Project) -> BuildWorkspace {
    let (url, repo) = (&project.repo_url, &project.repo);
    let workspace = BuildWorkspace::with_repo_name("e2e", url, repo, None).unwrap();
    workspace.clone_repo().await.unwrap();
    workspace
}

/// Builds the default branch of a plugin both ways.
async fn build(plugin: &str, kind: Kind) {
    let registry = ProjectRegistry::with_known_projects();
    let project = registry.get(plugin).unwrap();
    let workspace = cloned(project).await;
    let builder = project.builder.as_ref();
    let php = std::env::var("APVM_E2E_PHP").unwrap_or("7.4".into());
    if php != "7.4" {
        let file = workspace.repo_path().join(builder.main_file().unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        let (before, after) = text.split_once("Requires PHP:").unwrap();
        let (_, after) = after.split_once('\n').unwrap();
        let text = format!("{before}Requires PHP: {php}\n{after}");
        std::fs::write(&file, text).unwrap();
    }
    let version = builder
        .detect_version(&workspace.repo_path())
        .unwrap()
        .unwrap();
    let reporter = ClosureReporter::new(|event: &BuildEvent| match event {
        BuildEvent::PhaseStarted { message, .. } => println!("  {message}"),
        BuildEvent::StepStarted { step } => println!("  > {}", step.label),
        BuildEvent::ContainerImage(cost) => println!("  {cost}"),
        BuildEvent::Warning(text) => println!("  warning: {text}"),
        _ => {}
    });
    let mut spec = CheckedOut {
        workspace: &workspace,
        builder,
        version: &version,
        pinned: false,
        strip_credentials: true,
        step_limit: None,
        token: None,
        advisor: None,
        place: Place::Container {
            plugin,
            wanted: Some(kind),
            limit: Some(Duration::from_secs(1800)),
        },
    };
    let out = tempfile::tempdir().unwrap();
    let mut zips = Vec::new();
    let is_system_too = std::env::var_os("APVM_E2E_SYSTEM").is_some();
    for (place, folder) in [(spec.place, "container"), (Place::System, "system")] {
        if folder == "system" && !is_system_too {
            continue;
        }
        spec.place = place;
        println!("{plugin} {version}, {folder} ({kind})");
        let (started, to) = (Instant::now(), out.path().join(folder));
        let built = build_checked_out(&spec, &[], Delivery::Output(&to), &reporter).await;
        println!("  took {:?}", started.elapsed());
        zips.push(built.unwrap().artifacts.remove(0).path);
    }
    if php == "7.4" {
        // Composer's own test of the PHP on a site
        let mut check = files(&zips[0]).into_iter();
        let check = check.find(|(name, _)| name.ends_with("vendor/composer/platform_check.php"));
        let check = String::from_utf8_lossy(&check.unwrap().1).into_owned();
        assert!(check.contains("70400"), "{check}");
    }
    if let [container, system] = &zips[..] {
        print_differences(container, system);
    }
}

#[tokio::test]
#[ignore = "needs APVM_E2E_CONTAINER, an engine and the internet"]
async fn wp_rocket_and_imagify_are_built_with_their_lowest_php() {
    let Some(kind) = wanted() else { return };
    for plugin in ["wp-rocket", "imagify"] {
        build(plugin, kind).await;
    }
}

#[tokio::test]
#[ignore = "needs APVM_E2E_CONTAINER, an engine and the internet"]
async fn a_package_that_does_not_exist_is_told_by_its_name() {
    let Some(kind) = wanted() else { return };
    let registry = ProjectRegistry::with_known_projects();
    let project = registry.get("imagify").unwrap();
    let workspace = cloned(project).await;
    let file = workspace.repo_path().join("package.json");
    let mut package: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    package["devDependencies"]["@apvm-no-such-scope/nope"] = "1.0.0".into();
    std::fs::write(&file, package.to_string()).unwrap();
    // Else npm only says that the two do not match
    let _ = std::fs::remove_file(workspace.repo_path().join("package-lock.json"));
    let spec = CheckedOut {
        workspace: &workspace,
        builder: project.builder.as_ref(),
        version: "1.0",
        pinned: false,
        strip_credentials: true,
        step_limit: None,
        token: None,
        advisor: None,
        place: Place::Container {
            plugin: "imagify",
            wanted: Some(kind),
            limit: Some(Duration::from_secs(1800)),
        },
    };
    let out = tempfile::tempdir().unwrap();
    let reporter = crate::build::progress::NullReporter;
    let built = build_checked_out(&spec, &[], Delivery::Output(out.path()), &reporter).await;
    let error = built.err().expect("no such package").to_string();
    println!("{error}");
    assert!(error.contains("@apvm-no-such-scope%2fnope"), "{error}");
    assert!(!error.contains("\\u{d}"), "{error}");
}

//! What an install's documents say of its packages, its build's source and
//! its build. The real runs are `tests/cli_json/wp.rs`'s.

use std::path::{Path, PathBuf};

use apvm_core::build::BuildResult;
use apvm_core::git::GitHubRepo;
use apvm_core::{
    ArtifactOrigin, ContainerRequest, LocalSource, ProducedArtifact, RefSource, ResolvedRef,
};
use apvm_sites::ops::model::IfInstalled;
use apvm_sites::ops::staging;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::commands::remote::tests::block_on;
use crate::commands::wp::install::tests::{main_php, zip_file};
use crate::commands::wp::lifecycle::fixtures::{activate, hints, slug};

/// The commit of the builds here.
const SHA: &str = "3fb4102e5967d1a088916fc8f70e8034765b8455";

/// A build of imagify's branch `develop`, its zip at `path`.
pub(in crate::commands::wp::install) fn build_of(path: &Path) -> BuildOutput {
    let name = path.file_name().expect("a file").to_string_lossy();
    let artifact = ProducedArtifact::new(None, path.into(), name.into_owned(), 7)
        .with_origin(ArtifactOrigin::Built);
    BuildOutput {
        result: BuildResult::new(vec![artifact], "/tmp/work".into(), "2.2.7".into(), vec![]),
        resolved_ref: ResolvedRef {
            input: "develop".into(),
            source: RefSource::Branch("develop".into()),
            git_ref: "develop".into(),
            commit_sha: Some(SHA.into()),
            fork: None,
        },
        commit: SHA.into(),
        commit_short: "3fb4102".into(),
        branch: "develop".into(),
        version_override: None,
        local: None,
        from_repo: None,
        license: None,
        container: None,
    }
}

/// The inspected zip `name` of `files`, in `dir`.
fn package(dir: &Path, name: &str, files: &[(&str, &str)]) -> PluginPackage {
    let path = zip_file(dir, name, files);
    block_on(staging::inspect(path, hints())).expect("inspected")
}

/// `backwpup-pro` 5.7.7, of the variant `pro-en` when it has its `marker`.
fn pro(dir: &Path, name: &str, marker: bool) -> PluginPackage {
    let main = main_php("BackWPup Pro", "5.7.7");
    let license = match marker {
        true => "<?php $u = 'https://backwpup.com/';\n",
        false => "<?php\n",
    };
    let files = [
        ("backwpup-pro/backwpup.php", main.as_str()),
        ("backwpup-pro/inc/Pro/License/License.php", license),
    ];
    package(dir, name, &files)
}

/// The declared build of `slug`'s `variant`.
fn declared(name: &str, variant: Option<&str>) -> PackageSource {
    PackageSource::Build {
        project: "p".into(),
        slug: slug(name),
        variant: variant.map(Into::into),
    }
}

/// The fields of an install of `sources` with `record`.
fn fields(sources: Vec<PackageSource>, record: &BuildRecord) -> Value {
    let request = OperationRequest::Install {
        sources,
        policy: IfInstalled::Fail,
        activate: None,
        health_check: true,
    };
    let fields = InstallFields::of(&request, record).expect("an install");
    serde_json::to_value(fields).expect("serializes")
}

#[test]
fn a_zip_is_shown_with_what_is_known_of_it() {
    let dir = TempDir::new().expect("dir");
    let zips = [
        pro(dir.path(), "pro.zip", true),
        pro(dir.path(), "unknown.zip", false),
        package(
            dir.path(),
            "none.zip",
            &[("alpha/alpha.php", "<?php\n/* Plugin Name: Alpha */\n")],
        ),
    ];
    let file = |name: &str| dir.path().join(name).display().to_string();
    let sources = zips.into_iter().map(PackageSource::zip).collect();
    assert_eq!(
        fields(sources, &BuildRecord::default()),
        json!({
            "packages": [
                {"plugin": "backwpup-pro", "variant": "pro-en", "variant_known": true,
                 "version": "5.7.7", "file": file("pro.zip"), "source": "zip"},
                {"plugin": "backwpup-pro", "variant": null, "variant_known": false,
                 "version": "5.7.7", "file": file("unknown.zip"), "source": "zip"},
                {"plugin": "alpha", "variant": null, "variant_known": null,
                 "version": null, "file": file("none.zip"), "source": "zip"},
            ],
            "source": null,
            "build": null,
        })
    );
}

#[cfg(unix)]
#[test]
fn a_zips_path_and_version_are_raw() {
    let dir = TempDir::new().expect("dir");
    let main = main_php("Odd", "1\u{1b}[2J");
    let odd = package(
        dir.path(),
        "odd\u{1b}\u{202e}.zip",
        &[("odd/odd.php", &main)],
    );
    let path = odd.path().display().to_string();
    assert!(path.contains('\u{1b}'));
    let fields = fields(vec![PackageSource::zip(odd)], &BuildRecord::default());
    assert_eq!(fields["packages"][0]["file"], path);
    assert_eq!(fields["packages"][0]["version"], "1\u{1b}[2J");
}

#[test]
fn a_build_is_what_was_declared_until_it_finished() {
    let dir = TempDir::new().expect("dir");
    let alpha = package(
        dir.path(),
        "alpha.zip",
        &[("alpha/alpha.php", &main_php("Alpha", "1"))],
    );
    let sources = || {
        vec![
            PackageSource::zip(alpha.clone()),
            declared("backwpup", Some("free")),
            declared("backwpup-pro", Some("pro-en")),
        ]
    };
    let before = fields(sources(), &BuildRecord::default());
    assert_eq!(before["packages"][0]["plugin"], "alpha");
    let expected = |plugin: &str, variant: &str, version: Value, file: Value| {
        json!({"plugin": plugin, "variant": variant, "variant_known": true,
               "version": version, "file": file, "source": "build"})
    };
    let null = || Value::Null;
    assert_eq!(
        before["packages"][1],
        expected("backwpup", "free", null(), null())
    );
    assert_eq!(
        before["packages"][2],
        expected("backwpup-pro", "pro-en", null(), null())
    );
    assert_eq!(before["build"], Value::Null);

    let free = main_php("BackWPup", "5.7.6");
    let built = [
        package(dir.path(), "free.zip", &[("backwpup/backwpup.php", &free)]),
        pro(dir.path(), "pro.zip", true),
    ];
    let record = BuildRecord {
        finished: Some(Finished::new(
            "backwpup",
            &build_of(built[0].path()),
            &built,
        )),
        ..BuildRecord::default()
    };
    let after = fields(sources(), &record);
    assert_eq!(after["packages"][0], before["packages"][0]);
    assert_eq!(
        after["packages"][1],
        expected("backwpup", "free", json!("5.7.6"), json!("free.zip"))
    );
    assert_eq!(
        after["packages"][2],
        expected("backwpup-pro", "pro-en", json!("5.7.7"), json!("pro.zip"))
    );
    // The build is `apvm build`'s, but its zips are temporary.
    let build = &after["build"];
    assert_eq!(build["plugin"], "backwpup");
    assert_eq!(build["commit"], SHA);
    assert_eq!(
        build["artifacts"],
        json!([{"variant": null, "filename": "free.zip", "path": null, "size": 7,
                "origin": "built"}])
    );
    let text = after["build"].to_string() + &after["packages"][1].to_string();
    let temporary = dir.path().display().to_string();
    assert!(!text.contains(&temporary), "{text}");
    for key in ["operation", "output_dir"] {
        assert!(build.get(key).is_none(), "{key}: {build}");
    }
}

#[test]
fn a_plugin_without_variants_has_none_whether_built_or_not() {
    let fields = fields(vec![declared("imagify", None)], &BuildRecord::default());
    let package = &fields["packages"][0];
    assert_eq!(package["variant"], Value::Null);
    assert_eq!(package["variant_known"], Value::Null);
}

#[test]
fn only_an_install_has_them() {
    let record = BuildRecord::default();
    assert!(InstallFields::of(&activate(&["alpha"]), &record).is_none());
}

#[test]
fn a_built_zip_that_is_no_package_is_named_without_its_directory() {
    let invalid = |path: &str| {
        let defect = apvm_sites::PackageDefect::NotAFile;
        let path = path.to_string();
        Failure::Sites(Error::PackageInvalid { path, defect })
    };
    let shown = without_directory(invalid("/tmp/apvm-deploy-x/a.zip"));
    assert_eq!(shown.code(), "package_invalid");
    assert_eq!(shown.to_string(), invalid("a.zip").to_string());
    let other = Failure::Usage("/tmp/x/a.zip".into());
    assert_eq!(without_directory(other).to_string(), "/tmp/x/a.zip");
}

/// A build of `backwpup`'s PR 123, and how the outputs show it.
fn request() -> BuildPackageRequest {
    BuildPackageRequest::new("backwpup", "123")
}

#[test]
fn the_source_is_what_was_asked_for() {
    let source = |request: &BuildPackageRequest| {
        serde_json::to_value(Source::new(request, InContainer::of(request))).expect("serializes")
    };
    let expected = |cache: &str| {
        json!({"plugin": "backwpup", "variants": [], "input": "123", "version": null,
               "cache": cache, "local": null, "from_repo": null, "license": null,
               "container": "no"})
    };
    assert_eq!(source(&request()), expected("when_possible"));

    let full = request()
        .variants(vec!["free".into(), "pro-en".into()])
        .version(Some("5.7.7".into()))
        .no_cache(true);
    let mut bypassed = expected("bypassed");
    bypassed["variants"] = json!(["free", "pro-en"]);
    bypassed["version"] = json!("5.7.7");
    assert_eq!(source(&full), bypassed);

    // `--no-cache` changes nothing for a build that is never cached.
    for no_cache in [false, true] {
        let clone = LocalSource {
            repo_dir: PathBuf::from("/src/it's\u{1b}"),
            uncommitted: true,
        };
        let mut local = expected("never");
        local["local"] = json!({"repo_dir": "/src/it's\u{1b}", "uncommitted": true});
        let request_of = request().no_cache(no_cache);
        assert_eq!(source(&request_of.clone().local(Some(clone))), local);

        let repo = GitHubRepo::parse("someone/backwpup").expect("a repository");
        let mut other = expected("never");
        other["from_repo"] = json!("someone/backwpup");
        assert_eq!(source(&request_of.from_repo(Some(repo))), other);
    }
}

#[test]
fn a_container_is_said_as_far_as_the_reference_tells() {
    let in_container = ContainerRequest::new();
    for (plugin, git_ref, name, text) in [
        ("wp-rocket", "develop", "yes", "; in a container"),
        (
            "backwpup",
            "5.6.8",
            "unless_release",
            "; in a container unless it is a release",
        ),
        ("wp-rocket", "release:latest", "no", ""),
        // apvm downloads no release of it
        ("wp-rocket", "3.20.1", "yes", "; in a container"),
    ] {
        let request = BuildPackageRequest::new(plugin, git_ref);
        assert_eq!(InContainer::of(&request), InContainer::No, "{git_ref}");
        let request = request.container(Some(in_container.clone()));
        let in_container = InContainer::of(&request);
        assert_eq!(in_container.text(), text, "{git_ref}");
        let source = Source::new(&request, in_container);
        let source = serde_json::to_value(source).expect("serializes");
        assert_eq!(source["container"], name, "{git_ref}");
    }
}

#[test]
fn a_place_nobody_knows_is_said_so_but_for_a_release_that_needs_none() {
    for (plugin, git_ref, name, text) in [
        (
            "wp-rocket",
            "develop",
            "unknown",
            "; not known whether in a container",
        ),
        (
            "backwpup",
            "5.6.8",
            "unknown",
            "; not known whether in a container",
        ),
        ("backwpup", "release:latest", "no", ""),
    ] {
        let request = BuildPackageRequest::new(plugin, git_ref);
        let in_container = InContainer::undecided(&request);
        assert_eq!(in_container.text(), text, "{git_ref}");
        let name_of = serde_json::to_value(in_container).expect("serializes");
        assert_eq!(name_of, name, "{git_ref}");
    }
}

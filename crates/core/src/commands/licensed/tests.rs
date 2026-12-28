//! The parts of a licensed build on their own; whole builds are in
//! `commands::build::license_tests`.

use std::path::Path;
use std::sync::Mutex;

use apvm_sites::PackageDefect;

use super::*;
use crate::build::BuildResult;
use crate::build::progress::ClosureReporter;
use crate::git::{RefSource, ResolvedRef};
use crate::projects::ProjectRegistry;

/// A finished build whose artifacts are files of these `names` in `dir`.
fn output(dir: &Path, names: &[&str]) -> BuildOutput {
    let artifact = |name: &&str| {
        std::fs::write(dir.join(name), "no zip").unwrap();
        ProducedArtifact::new(None, dir.join(name), name.to_string(), 6)
    };
    BuildOutput {
        result: BuildResult::new(
            names.iter().map(artifact).collect(),
            dir.to_path_buf(),
            "1.0.0".into(),
            vec![],
        ),
        resolved_ref: ResolvedRef {
            input: "main".into(),
            source: RefSource::Branch("main".into()),
            git_ref: "main".into(),
            commit_sha: None,
            fork: None,
        },
        commit: "a".repeat(40),
        commit_short: "a".repeat(7),
        branch: "main".into(),
        version_override: None,
        local: None,
        from_repo: None,
        license: None,
        container: None,
    }
}

/// A stage for builds into `out`, and the request that now builds into it.
fn stage(out: &Path) -> (Stage, BuildRequest) {
    let mut request = BuildRequest::new("wp-rocket", "main", out);
    let stage = Stage::replacing_output_of(&mut request, Path::new("no-cache")).unwrap();
    (stage, request)
}

#[test]
fn a_stage_takes_the_place_of_the_output_directory_and_goes_when_dropped() {
    let (stage, request) = stage(Path::new("out"));
    let dir = request.output_dir.clone();
    assert_eq!(dir, stage._dir.path());
    assert_eq!(stage.output_dir, Path::new("out"), "the caller's is kept");
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with(PREFIX), "{name}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    std::fs::write(dir.join("plugin.zip"), "").unwrap();
    drop(stage);
    assert!(!dir.exists());
}

#[tokio::test]
async fn anything_but_one_zip_is_refused_and_nothing_delivered() {
    let base = TempDir::new().unwrap();
    let out = base.path().join("out");
    let hints = || {
        let registry = ProjectRegistry::with_known_projects();
        registry.plugin_hints().unwrap()
    };
    for names in [&[][..], &["a.zip", "b.zip"]] {
        let (stage, request) = stage(&out);
        let output = output(&request.output_dir, names);
        let error = stage.inspect(&output, hints()).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "Build error: a license goes into exactly one zip, but the build made {}",
                names.len()
            )
        );
        assert!(!out.exists());
    }
}

#[test]
fn an_output_directory_in_the_cache_is_refused_and_the_request_unchanged() {
    let base = TempDir::new().unwrap();
    // Neither exists: a cache that is off, or was never used.
    let cache = base.path().join("cache");
    for out in [
        cache.clone(),
        cache.join("a\nb"),
        base.path().join("x/../cache/y"),
    ] {
        let mut request = BuildRequest::new("wp-rocket", "main", &out);
        let refused = Stage::replacing_output_of(&mut request, &cache);
        let error = refused.err().expect("refused").to_string();
        let shown = out.display().to_string().replace('\n', "\\u{a}");
        assert!(
            error.contains(&format!("directory '{shown}' is")),
            "{error}"
        );
        assert!(error.contains(&format!("directory '{}';", cache.display())));
        assert_eq!(request.output_dir, out);
    }
    // Beside it, or around it.
    for out in [base.path().join("cache-2"), base.path().to_path_buf()] {
        assert!(refuse_in_cache(&out, &cache).is_ok(), "{out:?}");
    }
}

#[test]
fn an_install_with_its_temporary_directory_in_the_cache_is_refused() {
    let base = TempDir::new().unwrap();
    let cache = base.path().join("cache");
    for temp in [
        cache.clone(),
        cache.join("a\nb"),
        base.path().join("x/../cache/y"),
    ] {
        let error = refuse_install_in_cache(&temp, &cache).unwrap_err();
        assert!(matches!(error, Error::Config(_)), "{error:?}");
        let error = error.to_string();
        let shown = temp.display().to_string().replace('\n', "\\u{a}");
        // Both directories, and what to change: an install has no output
        // directory.
        let variable = if cfg!(windows) { "TMP" } else { "TMPDIR" };
        for part in [
            format!("temporary directory '{shown}',"),
            format!("cache directory '{}';", cache.display()),
            format!("set APVM_CACHE_DIR or {variable} to"),
        ] {
            assert!(error.contains(&part), "{part}: {error}");
        }
        assert!(!error.contains("output directory"), "{error}");
    }
    // Beside it, or around it, as the cache of a test run is.
    for temp in [base.path().join("cache-2"), base.path().to_path_buf()] {
        assert!(refuse_install_in_cache(&temp, &cache).is_ok(), "{temp:?}");
    }
    #[cfg(unix)]
    {
        std::fs::create_dir(&cache).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&cache, &link).unwrap();
        assert!(refuse_install_in_cache(&link, &cache).is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_output_directory_that_becomes_one_of_the_cache_gets_nothing() {
    use std::io::Write;

    let base = TempDir::new().unwrap();
    let [out, cache] = ["out", "cache"].map(|name| base.path().join(name));
    std::fs::create_dir(&cache).unwrap();
    let mut request = BuildRequest::new("wp-rocket", "main", &out);
    let stage = Stage::replacing_output_of(&mut request, &cache).unwrap();
    let mut output = output(&request.output_dir, &["plugin.zip"]);
    let mut zip =
        zip::ZipWriter::new(std::fs::File::create(stage._dir.path().join("plugin.zip")).unwrap());
    zip.start_file(
        "wp-rocket/wp-rocket.php",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(b"<?php\n/* Plugin Name: WP Rocket */\n")
        .unwrap();
    zip.finish().unwrap();
    let registry = ProjectRegistry::with_known_projects();
    let hints = registry.plugin_hints().unwrap();
    let package = stage.inspect(&output, hints).await.unwrap();
    let license = License::new("reseller", "qa@example.test", "fakekey1").unwrap();
    let file = registry.license_file("wp-rocket", &license).unwrap();

    std::os::unix::fs::symlink(&cache, &out).unwrap();
    let reporter = ClosureReporter::new(|event: &BuildEvent| panic!("{event:?}"));
    let error = stage
        .deliver(&mut output, &package, &license, &file, &reporter)
        .unwrap_err();
    assert!(matches!(error, Error::Cache(_)), "{error:?}");
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
    assert!(output.license.is_none());
}

#[tokio::test]
async fn a_zip_that_is_no_plugin_is_refused_by_its_name_alone() {
    let (stage, request) = stage(Path::new("out"));
    let output = output(&request.output_dir, &["plugin-1.zip"]);
    let hints = ProjectRegistry::with_known_projects()
        .plugin_hints()
        .unwrap();
    let error = stage.inspect(&output, hints).await.unwrap_err();
    assert!(
        matches!(&error, Error::Sites(apvm_sites::Error::PackageInvalid { path, defect: PackageDefect::NotZip(_) }) if path == "plugin-1.zip"),
        "{error:?}"
    );
    assert!(!format!("{error} {error:?}").contains(PREFIX), "{error:?}");
}

#[test]
fn only_the_error_of_a_package_gets_another_name() {
    let other = apvm_sites::Error::Internal {
        context: "the package inspection did not finish",
        reason: "why".into(),
    };
    let text = other.to_string();
    assert_eq!(naming_file(other, "x.zip").to_string(), text);
}

#[test]
fn success_is_held_back_and_everything_else_passed_on() {
    let told = Mutex::new(Vec::new());
    let reporter = ClosureReporter::new(|event: &BuildEvent| {
        told.lock().unwrap().push(format!("{event:?}"));
    });
    let held = HoldSuccess(&reporter);
    held.report(&BuildEvent::Warning("one".into()));
    held.report(&BuildEvent::BuildSucceeded { artifacts: vec![] });
    held.report(&BuildEvent::BuildFailed {
        reason: "two".into(),
    });
    let told = told.lock().unwrap();
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].contains("one") && told[1].contains("two"));
}

#[test]
fn a_warm_is_refused_and_a_build_is_not() {
    assert!(refuse_warm(false).is_ok());
    let error = refuse_warm(true).unwrap_err();
    assert!(matches!(&error, Error::Cache(why) if why.contains("delivers none")));
}

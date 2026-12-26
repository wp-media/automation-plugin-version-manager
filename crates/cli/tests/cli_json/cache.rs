//! Samples of `cache`, and `cache clear` answered through a pipe.

use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use apvm_storage::{ArtifactStore, BuildMetadata, BuildSource, ReleaseMetadata, SourceArtifact};

use crate::common::{APVM, assert_exit, stderr, stdout};
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "cache info",
        &[
            sample(filled, &[]),
            Sample {
                case: "no-cache",
                ..sample(Scene::bare, &[])
            },
            Sample {
                case: "corrupt",
                exit: 1,
                ..sample(corrupt, &[])
            },
        ],
    ),
    runs(
        "cache clean",
        &[
            sample(filled, &["--project", "backwpup"]),
            Sample {
                case: "dry-run",
                ..sample(filled, &["--dry-run"])
            },
            Sample {
                case: "failures",
                ..sample(linked, &[])
            },
            Sample {
                case: "refused-filter",
                exit: 1,
                ..sample(Scene::bare, &["--older-than", "30y"])
            },
        ],
    ),
    runs(
        "cache gc",
        &[
            sample(damaged, &["--checksum"]),
            Sample {
                case: "no-cache",
                ..sample(Scene::bare, &[])
            },
        ],
    ),
    runs(
        "cache verify",
        &[
            Sample {
                exit: 1,
                ..sample(damaged, &["--checksum"])
            },
            Sample {
                case: "healthy",
                ..sample(filled, &[])
            },
            Sample {
                case: "no-cache",
                ..sample(Scene::bare, &[])
            },
        ],
    ),
    runs(
        "cache repair",
        &[
            sample(corrupt, &[]),
            Sample {
                case: "healthy",
                ..sample(filled, &[])
            },
        ],
    ),
    runs(
        "cache clear",
        &[
            sample(filled, &["-y"]),
            Sample {
                case: "not-confirmed",
                exit: 1,
                ..sample(filled, &[])
            },
            Sample {
                case: "no-cache",
                ..sample(Scene::bare, &[])
            },
        ],
    ),
];

/// A cache with a build of `backwpup` in two variants, one of `wp-rocket`,
/// and a release of each.
fn filled() -> Option<Scene> {
    let scene = Scene::bare()?;
    let backwpup = [
        file(&scene, Some("free"), "backwpup.5.7.0.zip"),
        file(&scene, Some("pro-en"), "backwpup-pro-en.5.7.0.zip"),
    ];
    add_build(&scene, "backwpup", "5.7.0", "a", &backwpup);
    let rocket = file(&scene, None, "wp-rocket-3.20.0.zip");
    add_build(&scene, "wp-rocket", "3.20.0", "b", &[rocket]);
    add_release(&scene, "backwpup", "5.6.2", "backwpup.5.6.2.zip");
    add_release(&scene, "wp-rocket", "v3.19.4", "wp-rocket_3.19.4.zip");
    Some(scene)
}

/// [`filled`], with every kind of damage `verify` tells, and what else `gc`
/// removes: a build and a release whose directories are gone, a directory
/// without a record, and an old temporary file.
fn damaged() -> Option<Scene> {
    let scene = filled()?;
    let imagify = file(&scene, None, "imagify.zip");
    add_build(&scene, "imagify", "2.3", "d", &[imagify]);
    add_release(&scene, "imagify", "2.2", "imagify.zip");
    fs::remove_dir_all(cache(&scene).join("imagify")).expect("no directories");

    let dir = damaged_build(&scene);
    let orphan = dir.with_file_name("e".repeat(40));
    fs::create_dir(&orphan).expect("orphan");
    fs::write(orphan.join("orphan.zip"), "orphan").expect("orphan");
    let temporary = File::create(dir.join(".apvm-tmp-1")).expect("temporary file");
    let old = SystemTime::now() - Duration::from_secs(2 * 3600);
    temporary.set_modified(old).expect("old");
    Some(scene)
}

/// Add a build whose files are each damaged in the way their name says, and
/// return its directory.
fn damaged_build(scene: &Scene) -> PathBuf {
    let names = [
        "checksum.zip",
        "missing.zip",
        "record.zip",
        "size.zip",
        "unreadable.zip",
    ];
    let files = names.map(|name| file(scene, None, name));
    let dir = add_build(scene, "wp-rocket", "3.21.0", "c", &files);
    let [checksum, missing, _, size, unreadable] = names.map(|name| dir.join(name));

    let same_size = fs::read(&checksum).expect("file").to_ascii_uppercase();
    fs::write(checksum, same_size).expect("damage");
    fs::remove_file(missing).expect("damage");
    rusqlite::Connection::open(cache(scene).join("apvm.db"))
        .expect("database")
        .execute(
            "UPDATE build_artifacts SET size_bytes = -1 WHERE filename = 'record.zip'",
            [],
        )
        .expect("damage");
    fs::write(size, "cut").expect("damage");
    fs::set_permissions(unreadable, fs::Permissions::from_mode(0o000)).expect("damage");
    dir
}

/// [`filled`], with the versions of `wp-rocket` behind a symlink: apvm
/// removes nothing there.
fn linked() -> Option<Scene> {
    let scene = filled()?;
    let version = cache(&scene).join("wp-rocket/commits/3.20.0");
    let elsewhere = scene.sandbox().scratch().join("elsewhere");
    fs::rename(&version, &elsewhere).expect("moved");
    symlink(&elsewhere, &version).expect("symlink");
    Some(scene)
}

/// [`filled`], with a database that is none, and a directory no build is in.
fn corrupt() -> Option<Scene> {
    let scene = filled()?;
    let cache = cache(&scene);
    fs::write(cache.join("apvm.db"), "not a database").expect("database");
    let empty = cache.join(format!("backwpup/commits/5.8.0/{}", "f".repeat(40)));
    fs::create_dir_all(empty).expect("empty build");
    Some(scene)
}

/// Where the cache of `scene` is.
fn cache(scene: &Scene) -> PathBuf {
    scene.sandbox().cache_env_dir()
}

/// The store of `scene`'s cache, made if needed.
fn store(scene: &Scene) -> ArtifactStore {
    ArtifactStore::open(cache(scene)).expect("store")
}

/// A file to store as `name`, whose content is known, for `variant`.
fn file(scene: &Scene, variant: Option<&str>, name: &str) -> SourceArtifact {
    let path = scene.sandbox().scratch().join(name);
    fs::write(&path, format!("content of {name}")).expect("file");
    SourceArtifact {
        variant_id: variant.map(Into::into),
        path,
        target_name: name.into(),
    }
}

/// Store the build of `version` of `project` with `files`, its commit made of
/// `digit` only, and return its directory.
fn add_build(
    scene: &Scene,
    project: &str,
    version: &str,
    digit: &str,
    files: &[SourceArtifact],
) -> PathBuf {
    let source = BuildSource::Branch("develop".into());
    let commit = digit.repeat(40);
    let build = BuildMetadata::new(project, version, source, commit, None);
    let stored = store(scene).store(&build, files).expect("build");
    stored.build.dir
}

/// Store the release `tag` of `project`, with one file, `name`.
fn add_release(scene: &Scene, project: &str, tag: &str, name: &str) {
    let release = ReleaseMetadata::new(project, tag);
    let stored = store(scene).store_release(&release, &[file(scene, None, name)]);
    stored.expect("release");
}

#[test]
fn a_piped_yes_clears_the_cache_only_without_json() {
    let scene = filled().expect("scene");
    let entries = || {
        let usage = store(&scene).usage().expect("usage");
        usage.build_count + usage.release_count
    };
    let clear = |args: &[&str]| {
        scene.sandbox().run_binary(
            Path::new(APVM),
            &[&["cache", "clear"], args].concat(),
            "y\n",
        )
    };
    let refused = clear(&["--json"]);
    assert_exit(&refused, 1);
    let error = crate::lab::json(&refused)["error"].take();
    assert_eq!(error["code"], "confirmation_required");
    // Nothing asked, as nobody can answer.
    let message = error["message"].as_str().expect("a message");
    assert_eq!(stderr(&refused), format!("Error: {message}\n"));
    assert_eq!(entries(), 4);

    let cleared = clear(&[]);
    assert_exit(&cleared, 0);
    assert!(
        stdout(&cleared).starts_with("Cleared the cache: removed 2 build(s) and 2 release(s)"),
        "{}",
        stdout(&cleared)
    );
    assert_eq!(entries(), 0);
}

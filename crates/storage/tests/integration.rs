//! End-to-end tests exercising the store through its public API against
//! real temporary directories — the closest thing to "how it is meant to
//! be used".

use std::path::{Path, PathBuf};
use std::time::Duration;

use apvm_storage::{
    ArtifactStore, BuildMetadata, BuildSource, CleanOptions, CleanTarget, Error, LookupKey,
    LookupRequest, LookupResult, MissReason, ReleaseMetadata, SourceArtifact, StoreState,
    Timestamp, VerifyMode, VerifyProblem,
};

// ============================================================================
// Helpers
// ============================================================================

/// A store in a fresh temp directory, plus a scratch dir for source files.
fn make_store() -> (tempfile::TempDir, ArtifactStore, PathBuf) {
    let root = tempfile::tempdir().expect("tempdir");
    let scratch = root.path().join("scratch-sources");
    std::fs::create_dir_all(&scratch).expect("scratch dir");
    let store = ArtifactStore::open(root.path().join("store")).expect("open store");
    (root, store, scratch)
}

/// Write a source file and describe it as an artifact.
fn artifact(scratch: &Path, name: &str, content: &[u8], variant: Option<&str>) -> SourceArtifact {
    let path = scratch.join(name);
    std::fs::write(&path, content).expect("write source file");
    SourceArtifact {
        variant_id: variant.map(str::to_string),
        path,
        target_name: name.to_string(),
    }
}

const COMMIT_A: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

fn metadata(project: &str, version: &str, commit: &str) -> BuildMetadata {
    BuildMetadata::new(
        project,
        version,
        BuildSource::Branch("develop".to_string()),
        commit,
        "develop".to_string(),
    )
}

// ============================================================================
// Store / find round trips
// ============================================================================

#[test]
fn store_and_find_round_trip_with_variants() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![
        artifact(
            &scratch,
            "backwpup-free-5.6.0.zip",
            b"free-bytes",
            Some("free"),
        ),
        artifact(
            &scratch,
            "backwpup-pro-en-5.6.0.zip",
            b"pro-en-bytes!",
            Some("pro-en"),
        ),
    ];

    let result = store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();
    assert_eq!(result.newly_stored.len(), 2);
    assert!(result.reused.is_empty());
    assert_eq!(result.build.commit, COMMIT_A);
    assert_eq!(result.build.sources.len(), 1);

    // Find by short, mixed-case, and full commit.
    for commit in ["a1b2c3d", "A1B2C3D", COMMIT_A] {
        let found = store
            .find_by_commit("backwpup", "5.6.0", commit)
            .unwrap()
            .unwrap_or_else(|| panic!("expected hit for {commit}"));
        assert_eq!(found.artifacts.len(), 2);
        for stored in &found.artifacts {
            assert_eq!(
                std::fs::metadata(&stored.path).unwrap().len(),
                stored.size_bytes,
                "artifact file must exist with recorded size"
            );
            assert_eq!(stored.sha256.len(), 64);
        }
    }

    // Variant bookkeeping matches what was stored.
    let variants = store
        .get_existing_variants("backwpup", "5.6.0", "a1b2c3d")
        .unwrap();
    assert_eq!(
        variants,
        vec![Some("free".to_string()), Some("pro-en".to_string())]
    );
    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", "deadbee")
            .unwrap()
            .is_none()
    );
}

#[test]
fn restore_reuses_healthy_files_and_heals_damaged_ones() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(
        &scratch,
        "wp-rocket-3.18.1.zip",
        b"rocket-bytes",
        None,
    )];
    let meta = metadata("wp-rocket", "3.18.1", COMMIT_A);

    let first = store.store(&meta, &artifacts).unwrap();
    assert_eq!(first.newly_stored, vec!["wp-rocket-3.18.1.zip".to_string()]);

    // Second store: nothing to copy.
    let second = store.store(&meta, &artifacts).unwrap();
    assert!(second.newly_stored.is_empty());
    assert_eq!(second.reused, vec!["wp-rocket-3.18.1.zip".to_string()]);

    // Damage the stored file (size change) → find misses, re-store heals.
    let stored_path = &second.build.artifacts[0].path;
    std::fs::write(stored_path, b"truncated").unwrap();
    assert!(
        store
            .find_by_commit("wp-rocket", "3.18.1", "a1b2c3d")
            .unwrap()
            .is_none()
    );

    let healed = store.store(&meta, &artifacts).unwrap();
    assert_eq!(
        healed.newly_stored,
        vec!["wp-rocket-3.18.1.zip".to_string()]
    );
    assert!(
        store
            .find_by_commit("wp-rocket", "3.18.1", "a1b2c3d")
            .unwrap()
            .is_some()
    );
}

#[test]
fn storing_full_hash_upgrades_a_short_hash_record() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", b"bytes", None)];

    store
        .store(&metadata("backwpup", "5.6.0", "a1b2c3d"), &artifacts)
        .unwrap();
    store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();

    // Same build, not a duplicate; the recorded hash is now the full one.
    let builds = store.list_builds(Some("backwpup"), None).unwrap();
    assert_eq!(builds.len(), 1);
    assert_eq!(builds[0].commit, COMMIT_A);
    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
            .unwrap()
            .is_some()
    );
}

#[test]
fn short_prefix_collisions_get_distinct_directories() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", b"bytes", None)];
    let commit_1 = format!("aaaaaaa{}", "1".repeat(33));
    let commit_2 = format!("aaaaaaa{}", "2".repeat(33));

    store
        .store(&metadata("backwpup", "5.6.0", &commit_1), &artifacts)
        .unwrap();
    store
        .store(&metadata("backwpup", "5.6.0", &commit_2), &artifacts)
        .unwrap();

    let build_1 = store
        .find_by_commit("backwpup", "5.6.0", &commit_1)
        .unwrap()
        .unwrap();
    let build_2 = store
        .find_by_commit("backwpup", "5.6.0", &commit_2)
        .unwrap()
        .unwrap();
    assert_eq!(build_1.commit, commit_1);
    assert_eq!(build_2.commit, commit_2);
    assert_ne!(
        build_1.dir, build_2.dir,
        "colliding prefixes must not share a directory"
    );
}

#[test]
fn sources_link_and_relink_correctly() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", b"bytes", None)];
    let branch = BuildSource::Branch("develop".to_string());
    let commit_old = format!("0000000{}", "a".repeat(33));
    let commit_new = format!("1111111{}", "b".repeat(33));

    // The branch built twice at different commits; a PR points at the newer.
    store
        .store(&metadata("backwpup", "5.6.0", &commit_old), &artifacts)
        .unwrap();
    store
        .store(&metadata("backwpup", "5.6.0", &commit_new), &artifacts)
        .unwrap();
    let mut pr_meta = metadata("backwpup", "5.6.0", &commit_new);
    pr_meta.source = BuildSource::PullRequest(123);
    store.store(&pr_meta, &artifacts).unwrap();

    let by_branch = store.find_by_source("backwpup", &branch).unwrap();
    assert_eq!(by_branch.len(), 2);
    assert_eq!(
        by_branch[0].commit, commit_new,
        "most recently linked first"
    );

    let latest = store
        .find_latest_by_source("backwpup", &branch)
        .unwrap()
        .unwrap();
    assert_eq!(latest.commit, commit_new);
    assert_eq!(
        latest.sources.len(),
        2,
        "branch + PR links on the same build"
    );

    let by_pr = store
        .find_by_source("backwpup", &BuildSource::PullRequest(123))
        .unwrap();
    assert_eq!(by_pr.len(), 1);
    assert!(
        store
            .find_by_source("backwpup", &BuildSource::PullRequest(999))
            .unwrap()
            .is_empty()
    );
}

// ============================================================================
// Lookup semantics (exact version matching)
// ============================================================================

#[test]
fn lookup_requires_exact_version_match() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![
        artifact(&scratch, "free.zip", b"free", Some("free")),
        artifact(&scratch, "pro-en.zip", b"pro-en", Some("pro-en")),
    ];
    store
        .store(&metadata("backwpup", "5.5.9", COMMIT_A), &artifacts)
        .unwrap();

    // Wrong version → miss (never served in place of the requested version),
    // listing what exists so the caller knows to rebuild.
    let wrong = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d")).version("5.6.0");
    match store.lookup_build(&wrong).unwrap() {
        LookupResult::Miss(MissReason::VersionMismatch { available }) => {
            assert_eq!(available, vec!["5.5.9".to_string()]);
        }
        other => panic!("expected VersionMismatch, got {other:?}"),
    }

    // Right version → clean hit.
    let exact = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d")).version("5.5.9");
    let hit = store
        .lookup_build(&exact)
        .unwrap()
        .hit()
        .expect("exact hit");
    assert_eq!(hit.build.version, "5.5.9");

    // No version requested → any healthy build of the key is accepted.
    let any = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d"));
    let hit = store
        .lookup_build(&any)
        .unwrap()
        .hit()
        .expect("unpinned hit");
    assert_eq!(hit.build.version, "5.5.9");

    // Source keys work the same way.
    let branch = BuildSource::Branch("develop".to_string());
    let by_source = LookupRequest::new("backwpup", LookupKey::Source(&branch));
    assert!(store.lookup_build(&by_source).unwrap().is_hit());
}

#[test]
fn lookup_reports_missing_variants_not_cached_and_incomplete() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "free.zip", b"free", Some("free"))];
    store
        .store(&metadata("backwpup", "5.5.9", COMMIT_A), &artifacts)
        .unwrap();

    // Unknown commit → NotCached.
    let unknown = LookupRequest::new("backwpup", LookupKey::Commit("deadbee"));
    assert!(matches!(
        store.lookup_build(&unknown).unwrap(),
        LookupResult::Miss(MissReason::NotCached)
    ));

    // Required variant absent → MissingVariants names exactly what to build.
    let required = vec![Some("free".to_string()), Some("pro-de".to_string())];
    let request =
        LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d")).require_variants(&required);
    match store.lookup_build(&request).unwrap() {
        LookupResult::Miss(MissReason::MissingVariants { missing }) => {
            assert_eq!(missing, vec![Some("pro-de".to_string())]);
        }
        other => panic!("expected MissingVariants, got {other:?}"),
    }

    // Damaged files → Incomplete.
    let build = store
        .find_commit_in_versions("backwpup", "a1b2c3d")
        .unwrap()
        .unwrap();
    std::fs::remove_file(&build.artifacts[0].path).unwrap();
    let request = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d"));
    assert!(matches!(
        store.lookup_build(&request).unwrap(),
        LookupResult::Miss(MissReason::Incomplete)
    ));
}

// ============================================================================
// Releases
// ============================================================================

#[test]
fn release_cache_lifecycle_with_awkward_tag() {
    let (_root, store, scratch) = make_store();
    let tag = "release/5.3 β"; // slash + space + non-ASCII: unsafe as a dir name
    let assets = vec![artifact(
        &scratch,
        "backwpup-pro-5.3.zip",
        b"release-bytes",
        None,
    )];

    let mut meta = ReleaseMetadata::new("backwpup", tag);
    meta.version = Some("5.3.0".to_string());
    meta.draft = true;
    let first = store.store_release(&meta, &assets).unwrap();
    assert_eq!(first.newly_stored.len(), 1);
    assert!(first.release.draft);
    assert!(first.release.dir.exists());

    // Exact-tag lookup, health-checked.
    let found = store
        .find_release("backwpup", tag)
        .unwrap()
        .expect("release hit");
    assert_eq!(found.tag, tag);
    assert_eq!(found.assets.len(), 1);
    assert!(store.has_release("backwpup", tag).unwrap());
    assert!(store.find_release("backwpup", "v9.9.9").unwrap().is_none());

    // Re-store refreshes GitHub-reported flags and reuses the asset files.
    meta.draft = false;
    meta.published_at = Some(Timestamp::now());
    let second = store.store_release(&meta, &assets).unwrap();
    assert!(second.newly_stored.is_empty());
    assert_eq!(second.reused.len(), 1);
    assert!(!second.release.draft);
    assert!(second.release.published_at.is_some());
    assert_eq!(second.release.dir, first.release.dir);

    assert_eq!(store.list_releases("backwpup").unwrap().len(), 1);
    assert!(store.delete_release("backwpup", tag).unwrap());
    assert!(!store.delete_release("backwpup", tag).unwrap());
    assert!(store.find_release("backwpup", tag).unwrap().is_none());
    assert!(!first.release.dir.exists());
}

/// `path`, spelled through its parent's parent.
fn respelled(path: &Path) -> PathBuf {
    let dir = path.parent().expect("parent");
    dir.join("..")
        .join(dir.file_name().expect("directory name"))
        .join(path.file_name().expect("file name"))
}

#[test]
fn a_damaged_file_is_never_stored_from_itself() {
    let (_root, store, scratch) = make_store();
    let source = artifact(&scratch, "free.zip", b"free-bytes", Some("free"));
    let meta = metadata("backwpup", "5.6.0", COMMIT_A);
    let stored = store.store(&meta, std::slice::from_ref(&source)).unwrap();
    let cached = stored.build.artifacts[0].path.clone();
    let from = |path: &Path| SourceArtifact {
        path: path.to_path_buf(),
        ..source.clone()
    };

    // Healthy: recognized, nothing is copied.
    let again = store.store(&meta, &[from(&cached)]).unwrap();
    assert_eq!(again.reused, ["free.zip"]);

    std::fs::write(&cached, b"cut").unwrap();
    for path in [cached.clone(), respelled(&cached)] {
        assert!(matches!(
            store.store(&meta, &[from(&path)]),
            Err(Error::SourceFileMissing { path: refused }) if refused == path
        ));
        let found = store.find_by_commit("backwpup", "5.6.0", COMMIT_A).unwrap();
        assert!(found.is_none(), "still known as damaged");
    }

    // A real source still heals it.
    let healed = store.store(&meta, &[source]).unwrap();
    assert_eq!(healed.newly_stored, ["free.zip"]);
}

#[test]
fn a_damaged_release_asset_is_never_stored_from_itself() {
    let (_root, store, scratch) = make_store();
    let source = artifact(&scratch, "plugin.zip", b"release-bytes", None);
    let meta = ReleaseMetadata::new("backwpup", "v5.6.0");
    let stored = store
        .store_release(&meta, std::slice::from_ref(&source))
        .unwrap();
    let cached = stored.release.assets[0].path.clone();
    let from = |path: &Path| SourceArtifact {
        path: path.to_path_buf(),
        ..source.clone()
    };

    let again = store.store_release(&meta, &[from(&cached)]).unwrap();
    assert_eq!(again.reused, ["plugin.zip"]);

    std::fs::write(&cached, b"cut").unwrap();
    for path in [cached.clone(), respelled(&cached)] {
        assert!(matches!(
            store.store_release(&meta, &[from(&path)]),
            Err(Error::SourceFileMissing { path: refused }) if refused == path
        ));
        assert!(!store.has_release("backwpup", "v5.6.0").unwrap());
    }

    let healed = store.store_release(&meta, &[source]).unwrap();
    assert_eq!(healed.newly_stored, ["plugin.zip"]);
}

// ============================================================================
// Usage + cleaning
// ============================================================================

#[test]
fn usage_reports_recorded_bytes_and_counts() {
    let (_root, store, scratch) = make_store();
    store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", &[0u8; 1000], Some("free"))],
        )
        .unwrap();
    store
        .store_release(
            &ReleaseMetadata::new("wp-rocket", "v3.18.1"),
            &[artifact(&scratch, "r.zip", &[0u8; 500], None)],
        )
        .unwrap();

    let usage = store.usage().unwrap();
    assert_eq!(usage.build_count, 1);
    assert_eq!(usage.release_count, 1);
    assert_eq!(usage.builds_bytes, 1000);
    assert_eq!(usage.releases_bytes, 500);
    assert_eq!(usage.total_bytes, 1500);
    assert_eq!(usage.file_count, 2);
    assert!(
        usage.database_bytes > 0,
        "database file sizes must be counted"
    );
    assert!(usage.oldest_build.is_some());

    assert_eq!(usage.projects.len(), 2);
    assert_eq!(usage.projects[0].project, "backwpup");
    assert_eq!(usage.projects[0].builds_bytes, 1000);
    assert_eq!(usage.projects[1].project, "wp-rocket");
    assert_eq!(usage.projects[1].releases_bytes, 500);
}

#[test]
fn clean_by_age_respects_last_use_and_dry_run() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", &[0u8; 100], None)];
    let old_commit = format!("0000000{}", "a".repeat(33));
    let new_commit = format!("1111111{}", "b".repeat(33));

    let old_meta = metadata("backwpup", "5.5.0", &old_commit)
        .with_built_at(Timestamp::now() - Duration::from_hours(24 * 30));
    store.store(&old_meta, &artifacts).unwrap();
    store
        .store(&metadata("backwpup", "5.6.0", &new_commit), &artifacts)
        .unwrap();

    let cutoff = Timestamp::now() - Duration::from_hours(24 * 7);

    // Dry run: reports the old build, deletes nothing.
    let preview = store
        .clean(&CleanOptions::default().older_than(cutoff).dry_run(true))
        .unwrap();
    assert!(preview.dry_run);
    assert_eq!(preview.builds_deleted, 1);
    assert_eq!(preview.bytes_freed, 100);
    assert_eq!(store.list_builds(None, None).unwrap().len(), 2);

    // A cache hit refreshes last-used and shields the entry from cleaning.
    store
        .find_by_commit("backwpup", "5.5.0", &old_commit)
        .unwrap()
        .unwrap();
    let after_touch = store.clear_older_than(cutoff).unwrap();
    assert_eq!(after_touch.builds_deleted, 0);

    // Backdate again via re-store? No — verify the aged path with a fresh
    // store entry instead: a second old build that nobody touches.
    let stale_commit = format!("2222222{}", "c".repeat(33));
    let stale_meta = metadata("backwpup", "5.4.0", &stale_commit)
        .with_built_at(Timestamp::now() - Duration::from_hours(24 * 30));
    store.store(&stale_meta, &artifacts).unwrap();
    let report = store.clear_older_than(cutoff).unwrap();
    assert_eq!(report.builds_deleted, 1);
    assert_eq!(report.bytes_freed, 100);
    assert!(report.failures.is_empty());
    assert!(
        store
            .find_by_commit("backwpup", "5.4.0", &stale_commit)
            .unwrap()
            .is_none()
    );
}

#[test]
fn clean_scopes_by_project_and_target() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", &[0u8; 10], None)];
    store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();
    store
        .store(&metadata("wp-rocket", "3.18.1", COMMIT_A), &artifacts)
        .unwrap();
    store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.2"),
            &[artifact(&scratch, "r.zip", &[0u8; 10], None)],
        )
        .unwrap();

    // Builds-only clean scoped to one project.
    let report = store
        .clean(
            &CleanOptions::default()
                .project("backwpup")
                .target(CleanTarget::Builds),
        )
        .unwrap();
    assert_eq!((report.builds_deleted, report.releases_deleted), (1, 0));
    assert!(
        store
            .find_by_commit("wp-rocket", "3.18.1", "a1b2c3d")
            .unwrap()
            .is_some()
    );
    assert!(store.has_release("backwpup", "v5.3.2").unwrap());

    // clear_all wipes the rest and empties the directory tree.
    let report = store.clear_all().unwrap();
    assert_eq!((report.builds_deleted, report.releases_deleted), (1, 1));
    let usage = store.usage().unwrap();
    assert_eq!(usage.total_bytes, 0);
    assert_eq!(usage.build_count + usage.release_count, 0);
    assert!(
        !store.base_dir().join("backwpup").exists(),
        "empty project dirs are pruned"
    );
}

#[test]
fn clean_options_validate_checks_filters_without_a_store() {
    // No store is opened anywhere in this test: validation is pure.
    assert!(CleanOptions::default().validate().is_ok());
    assert!(
        CleanOptions::default()
            .project("wp-rocket")
            .validate()
            .is_ok()
    );
    for bad in ["Bad/Name", "", "../escape", "UPPER"] {
        let err = CleanOptions::default()
            .project(bad)
            .validate()
            .expect_err("an invalid project filter must be rejected");
        assert!(
            matches!(
                err,
                Error::InvalidInput {
                    what: "project",
                    ..
                }
            ),
            "unexpected error for {bad:?}: {err}"
        );
    }
}

#[test]
fn clean_rejects_an_invalid_project_through_validate() {
    let (_root, store, _scratch) = make_store();
    let err = store
        .clean(&CleanOptions::default().project("Bad/Name").dry_run(true))
        .expect_err("clean must validate its filters");
    assert!(matches!(
        err,
        Error::InvalidInput {
            what: "project",
            ..
        }
    ));
}

// ============================================================================
// gc / verify
// ============================================================================

#[test]
fn gc_reconciles_both_directions() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", &[0u8; 64], None)];
    let result = store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();

    // Direction 1: directory vanishes behind the store's back → row dropped.
    std::fs::remove_dir_all(&result.build.dir).unwrap();

    // Direction 2: an unrecorded directory in a managed location → removed.
    let orphan = store.base_dir().join("backwpup/commits/9.9.9/deadbee");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("stray.zip"), [0u8; 32]).unwrap();

    // Fresh temp files must survive (they may belong to a live writer).
    let fresh_temp = store.base_dir().join(".apvm-tmp-fresh");
    std::fs::write(&fresh_temp, b"x").unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.stale_build_rows, 1);
    assert_eq!(report.orphan_dirs_removed, 1);
    assert_eq!(report.orphan_bytes_removed, 32);
    assert_eq!(report.stale_temp_files_removed, 0);
    assert!(!orphan.exists());
    assert!(fresh_temp.exists());
    assert!(store.list_builds(None, None).unwrap().is_empty());

    // Idempotent: a second gc finds nothing.
    let report = store.gc().unwrap();
    assert_eq!(report.stale_build_rows + report.orphan_dirs_removed, 0);
}

#[test]
fn verify_detects_missing_resized_and_tampered_files() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![
        artifact(&scratch, "ok.zip", b"pristine", None),
        artifact(&scratch, "gone.zip", b"disappears", None),
        artifact(&scratch, "resized.zip", b"shrinks", None),
        artifact(&scratch, "tampered.zip", b"12345678", None),
    ];
    let result = store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());

    let dir = &result.build.dir;
    std::fs::remove_file(dir.join("gone.zip")).unwrap();
    std::fs::write(dir.join("resized.zip"), b"x").unwrap();
    std::fs::write(dir.join("tampered.zip"), b"87654321").unwrap(); // same size

    // Size mode: sees the missing and resized files, not the tampering.
    let issues = store.verify(VerifyMode::Size).unwrap();
    assert_eq!(issues.len(), 2);

    // Checksum mode: sees all three, with precise problems.
    let issues = store.verify(VerifyMode::Checksum).unwrap();
    assert_eq!(issues.len(), 3);
    let problem_for = |name: &str| {
        issues
            .iter()
            .find(|issue| issue.filename == name)
            .unwrap_or_else(|| panic!("expected issue for {name}"))
    };
    assert_eq!(problem_for("gone.zip").problem, VerifyProblem::Missing);
    assert!(matches!(
        problem_for("resized.zip").problem,
        VerifyProblem::SizeMismatch { .. }
    ));
    assert!(matches!(
        problem_for("tampered.zip").problem,
        VerifyProblem::ChecksumMismatch { .. }
    ));

    assert!(store.integrity_check().is_ok());
}

// ============================================================================
// Corruption, repair, relocation, schema
// ============================================================================

#[test]
fn corrupt_database_fails_open_and_repair_readopts_builds() {
    let (root, store, scratch) = make_store();
    let base = store.base_dir().to_path_buf();
    let artifacts = vec![artifact(&scratch, "a.zip", b"survives-corruption", None)];
    let original = store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();
    let original_sha = original.build.artifacts[0].sha256.clone();
    drop(store);

    // Clobber the database (and stale WAL sidecars) with garbage.
    std::fs::write(base.join("apvm.db"), b"garbage, not a sqlite file").unwrap();
    let _ = std::fs::remove_file(base.join("apvm.db-wal"));
    let _ = std::fs::remove_file(base.join("apvm.db-shm"));

    let err = ArtifactStore::open(&base).unwrap_err();
    assert!(
        matches!(err, Error::DatabaseCorrupted { .. }),
        "got: {err:?}"
    );

    // Repair: quarantine + fresh index + adopt files found on disk.
    let (store, report) = ArtifactStore::repair(&base).unwrap();
    let quarantined = report
        .quarantined_database
        .clone()
        .expect("quarantine path");
    assert!(quarantined.exists());
    assert_eq!(report.builds_adopted, 1);
    assert_eq!(report.artifacts_adopted, 1);

    // The adopted build is findable again; content hash was recomputed and
    // matches (same bytes). Source links are gone by design.
    let found = store
        .find_by_commit("backwpup", "5.6.0", COMMIT_A)
        .unwrap()
        .expect("adopted build must be findable");
    assert_eq!(found.artifacts[0].sha256, original_sha);
    assert!(found.sources.is_empty());

    // Repairing a healthy store is a no-op.
    drop(store);
    let (_store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.quarantined_database.is_none());
    assert_eq!(report.builds_adopted, 0);
    drop(root);
}

#[test]
fn store_survives_relocation() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let old_base = root.path().join("store-old");
    let new_base = root.path().join("store-new");

    {
        let store = ArtifactStore::open(&old_base).unwrap();
        store
            .store(
                &metadata("backwpup", "5.6.0", COMMIT_A),
                &[artifact(&scratch, "a.zip", b"movable", None)],
            )
            .unwrap();
    }
    std::fs::rename(&old_base, &new_base).unwrap();

    let store = ArtifactStore::open(&new_base).unwrap();
    let found = store
        .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
        .unwrap()
        .unwrap();
    assert!(
        found.dir.starts_with(&new_base),
        "paths must resolve inside the new base"
    );
    assert!(found.artifacts[0].path.exists());
}

#[test]
fn database_from_a_newer_apvm_is_refused_not_mangled() {
    let (_root, store, _scratch) = make_store();
    let db_path = store.db_path().to_path_buf();
    let base = store.base_dir().to_path_buf();
    drop(store);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.pragma_update(None, "user_version", 999).unwrap();
    drop(conn);

    let err = ArtifactStore::open(&base).unwrap_err();
    assert!(
        matches!(err, Error::UnsupportedSchema { found: 999, .. }),
        "got: {err:?}"
    );
}

// ============================================================================
// Concurrency + input validation
// ============================================================================

#[test]
fn concurrent_stores_from_multiple_threads_all_land() {
    let (_root, store, scratch) = make_store();
    let sources: Vec<SourceArtifact> = (0..4)
        .map(|i| {
            artifact(
                &scratch,
                &format!("t{i}.zip"),
                format!("bytes-{i}").as_bytes(),
                None,
            )
        })
        .collect();

    std::thread::scope(|scope| {
        for (i, source) in sources.iter().enumerate() {
            let store = &store;
            scope.spawn(move || {
                let commit = format!("{i}{i}{i}{i}{i}{i}{i}{}", "f".repeat(33));
                store
                    .store(
                        &metadata("backwpup", "5.6.0", &commit),
                        std::slice::from_ref(source),
                    )
                    .expect("concurrent store");
            });
        }
    });

    assert_eq!(store.list_builds(Some("backwpup"), None).unwrap().len(), 4);
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[test]
fn invalid_inputs_are_rejected_up_front() {
    let (_root, store, scratch) = make_store();
    let good = vec![artifact(&scratch, "a.zip", b"x", None)];

    let cases = [
        metadata("WP-Rocket", "3.18.1", COMMIT_A), // uppercase project
        metadata("apvm.db", "3.18.1", COMMIT_A),   // reserved project
        metadata("backwpup", "beta", COMMIT_A),    // version without digit
        metadata("backwpup", "5.6.0", "a1b2c3"),   // commit too short
        metadata("backwpup", "5.6.0", "zzzzzzz"),  // commit not hex
    ];
    for meta in &cases {
        assert!(
            matches!(store.store(meta, &good), Err(Error::InvalidInput { .. })),
            "expected InvalidInput for {meta:?}"
        );
    }

    // Duplicate target names collide even across case (case-insensitive fs).
    let duplicate = vec![
        artifact(&scratch, "Same.zip", b"x", None),
        SourceArtifact {
            variant_id: None,
            path: scratch.join("Same.zip"),
            target_name: "same.zip".to_string(),
        },
    ];
    assert!(matches!(
        store.store(&metadata("backwpup", "5.6.0", COMMIT_A), &duplicate),
        Err(Error::InvalidInput { .. })
    ));

    // Missing source file has its own error.
    let ghost = vec![SourceArtifact {
        variant_id: None,
        path: scratch.join("does-not-exist.zip"),
        target_name: "ghost.zip".to_string(),
    }];
    assert!(matches!(
        store.store(&metadata("backwpup", "5.6.0", COMMIT_A), &ghost),
        Err(Error::SourceFileMissing { .. })
    ));

    // Empty artifact list is meaningless for a cache.
    assert!(matches!(
        store.store(&metadata("backwpup", "5.6.0", COMMIT_A), &[]),
        Err(Error::InvalidInput { .. })
    ));
}

#[test]
fn store_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ArtifactStore>();
}

// ============================================================================
// Destructive-op safety against a logically-tampered database
// ============================================================================

/// A `dir_path` that points outside the store (only reachable by tampering
/// with the database, which `quick_check` cannot catch) must never cause a
/// destructive operation to remove files outside the store — or the store
/// root itself.
#[test]
fn tampered_dir_path_cannot_escape_on_delete_or_clean() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let base = root.path().join("store");

    // A precious directory OUTSIDE the store that a traversal would hit.
    let victim = root.path().join("precious-outside");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keepme.txt"), b"do not delete").unwrap();

    let store = ArtifactStore::open(&base).unwrap();
    store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"real", None)],
        )
        .unwrap();

    // Tamper: rewrite the build's dir_path to a traversal that escapes to
    // the precious directory. WAL lets a second connection write; the
    // store's connection sees the committed change on its next query.
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute(
            "UPDATE builds SET dir_path = ?1 WHERE project = 'backwpup'",
            ["../../precious-outside"],
        )
        .unwrap();
    }

    // delete_build must drop the row WITHOUT following the escape.
    assert!(store.delete_build("backwpup", "5.6.0", COMMIT_A).unwrap());
    assert!(
        victim.join("keepme.txt").exists(),
        "delete_build escaped the store and removed external files"
    );
    assert!(base.exists(), "store root must survive");

    // Same protection for clean(): tamper a fresh row, then clear_all.
    store
        .store(
            &metadata("backwpup", "5.7.0", COMMIT_A),
            &[artifact(&scratch, "b.zip", b"real2", None)],
        )
        .unwrap();
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute(
            "UPDATE builds SET dir_path = ?1 WHERE version = '5.7.0'",
            ["../../precious-outside"],
        )
        .unwrap();
    }
    let report = store.clear_all().unwrap();
    assert_eq!(report.builds_deleted, 1);
    assert_eq!(
        report.bytes_freed, 0,
        "nothing real was freed (escape refused)"
    );
    assert_eq!(report.failures.len(), 1);
    assert!(
        victim.join("keepme.txt").exists(),
        "clean escaped the store and removed external files"
    );
    assert!(base.exists(), "store root must survive clean");
}

// ============================================================================
// gc safety: foreign data inside the store directory
// ============================================================================

#[test]
fn gc_never_touches_foreign_trees_that_mimic_the_layout() {
    let (_root, store, scratch) = make_store();
    store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"real", None)],
        )
        .unwrap();

    // A hand-placed tree whose name could never come from the store
    // (uppercase project) but whose shape mimics the managed layout.
    let foreign = store.base_dir().join("My-Backups/commits/1.0/abc1234");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("precious.txt"), b"user data").unwrap();

    // Same for an invalid version name under a real project.
    let bad_version = store
        .base_dir()
        .join("backwpup/commits/not-a-version/abc1234");
    std::fs::create_dir_all(&bad_version).unwrap();
    std::fs::write(bad_version.join("precious2.txt"), b"more user data").unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.orphan_dirs_removed, 0);
    assert!(
        foreign.join("precious.txt").exists(),
        "foreign project tree must survive gc"
    );
    assert!(
        bad_version.join("precious2.txt").exists(),
        "foreign version tree must survive gc"
    );

    // The genuine build is untouched too.
    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
            .unwrap()
            .is_some()
    );
}

#[test]
fn gc_sweeps_temp_files_at_every_managed_depth() {
    let (_root, store, scratch) = make_store();
    let result = store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"x", None)],
        )
        .unwrap();

    // Plant stale temp files at every level gc sweeps, then backdate them.
    let locations = [
        store.base_dir().join(".apvm-tmp-root"),
        store.base_dir().join("backwpup/.apvm-tmp-project"),
        store
            .base_dir()
            .join("backwpup/commits/5.6.0/.apvm-tmp-version"),
        result.build.dir.join(".apvm-tmp-leaf"),
    ];
    for path in &locations {
        std::fs::write(path, b"leftover").unwrap();
        // Backdate the mtime beyond the staleness threshold (1h).
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(old).unwrap();
    }

    let report = store.gc().unwrap();
    assert_eq!(report.stale_temp_files_removed, locations.len() as u64);
    for path in &locations {
        assert!(!path.exists(), "{} must be swept", path.display());
    }
    // The build itself is untouched.
    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
            .unwrap()
            .is_some()
    );
}

// ============================================================================
// clean: honest byte accounting when a directory cannot be removed
// ============================================================================

#[cfg(unix)]
#[test]
fn clean_subtracts_bytes_for_directories_it_could_not_remove() {
    use std::os::unix::fs::PermissionsExt;

    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", &[0u8; 100], None)];
    let commit_1 = format!("aaaaaaa{}", "1".repeat(33));
    let commit_2 = format!("bbbbbbb{}", "2".repeat(33));
    let kept = store
        .store(&metadata("backwpup", "5.5.0", &commit_1), &artifacts)
        .unwrap();
    store
        .store(&metadata("backwpup", "5.6.0", &commit_2), &artifacts)
        .unwrap();

    // Make one victim directory undeletable: strip write permission from its
    // parent so the directory entry cannot be unlinked.
    let parent = kept.build.dir.parent().unwrap().to_path_buf();
    let mut perms = std::fs::metadata(&parent).unwrap().permissions();
    let original_mode = perms.mode();
    perms.set_mode(0o555);
    std::fs::set_permissions(&parent, perms).unwrap();

    let report = store.clear_all().unwrap();

    // Restore permissions before asserting so cleanup always succeeds.
    let mut restore = std::fs::metadata(&parent).unwrap().permissions();
    restore.set_mode(original_mode);
    std::fs::set_permissions(&parent, restore).unwrap();

    assert_eq!(report.builds_deleted, 2);
    assert_eq!(report.failures.len(), 1, "one dir removal must fail");
    assert_eq!(
        report.bytes_freed, 100,
        "bytes of the failed removal must not be counted as freed"
    );

    // The metadata is gone either way; gc reclaims the leftover files now
    // that permissions are restored.
    assert!(store.list_builds(None, None).unwrap().is_empty());
    let gc = store.gc().unwrap();
    assert_eq!(gc.orphan_dirs_removed, 1);
}

// ============================================================================
// Lock: mutating operations exclude each other across handles
// ============================================================================

#[test]
fn store_and_clean_serialize_across_store_handles() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let base = root.path().join("store");

    // Two independent handles to the same store (as two processes would).
    let store_a = ArtifactStore::open(&base).unwrap();
    let store_b = ArtifactStore::open(&base).unwrap();

    let commits: Vec<String> = (0..6)
        .map(|i| format!("{i}{i}{i}{i}{i}{i}{i}{}", "e".repeat(33)))
        .collect();

    // Interleave stores (handle A) with full cleans (handle B) from many
    // threads. The advisory lock must keep every operation atomic: no store
    // may ever observe a half-deleted state, no clean a half-stored one.
    std::thread::scope(|scope| {
        for commit in &commits {
            let store_a = &store_a;
            let scratch = scratch.clone();
            scope.spawn(move || {
                let name = format!("{}.zip", &commit[..7]);
                let file = artifact(&scratch, &name, b"payload", None);
                store_a
                    .store(&metadata("backwpup", "5.6.0", commit), &[file])
                    .expect("store during concurrent cleans");
            });
        }
        for _ in 0..3 {
            let store_b = &store_b;
            scope.spawn(move || {
                store_b.clear_all().expect("clean during concurrent stores");
            });
        }
    });

    // Whatever survived must be fully consistent: every recorded build
    // passes a checksum audit and gc finds nothing to reconcile.
    assert!(store_a.verify(VerifyMode::Checksum).unwrap().is_empty());
    let gc = store_a.gc().unwrap();
    assert_eq!(gc.stale_build_rows, 0, "no row may point at missing files");
}

// ============================================================================
// Additional lookup / listing / helper coverage
// ============================================================================

#[test]
fn find_commit_in_versions_prefers_newest_build() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![artifact(&scratch, "a.zip", b"x", None)];

    store
        .store(
            &metadata("backwpup", "5.5.0", COMMIT_A)
                .with_built_at(Timestamp::now() - Duration::from_hours(24 * 10)),
            &artifacts,
        )
        .unwrap();
    store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();

    let found = store
        .find_commit_in_versions("backwpup", "a1b2c3d")
        .unwrap()
        .unwrap();
    assert_eq!(found.version, "5.6.0", "newest build wins");

    let versions = store.list_versions("backwpup").unwrap();
    assert_eq!(versions, vec!["5.6.0".to_string(), "5.5.0".to_string()]);
}

#[test]
fn has_release_does_not_count_as_usage_but_find_does() {
    let (_root, store, scratch) = make_store();
    store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.2"),
            &[artifact(&scratch, "r.zip", b"bytes", None)],
        )
        .unwrap();

    let before = store.list_releases("backwpup").unwrap()[0].last_used_at;

    // has_release: no usage bump.
    assert!(store.has_release("backwpup", "v5.3.2").unwrap());
    let after_has = store.list_releases("backwpup").unwrap()[0].last_used_at;
    assert_eq!(before, after_has);

    // find_release: bumps last-used (feeds age-based cleaning).
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.find_release("backwpup", "v5.3.2").unwrap().unwrap();
    let after_find = store.list_releases("backwpup").unwrap()[0].last_used_at;
    assert!(after_find > before);
}

#[test]
fn stored_build_variant_helpers() {
    let (_root, store, scratch) = make_store();
    let artifacts = vec![
        artifact(&scratch, "free.zip", b"free", Some("free")),
        artifact(&scratch, "plain.zip", b"plain", None),
    ];
    let result = store
        .store(&metadata("backwpup", "5.6.0", COMMIT_A), &artifacts)
        .unwrap();

    let build = &result.build;
    assert!(build.has_variant(Some("free")));
    assert!(build.has_variant(None));
    assert!(!build.has_variant(Some("pro")));
    assert_eq!(
        build.artifact(Some("free")).map(|a| a.filename.as_str()),
        Some("free.zip")
    );
    assert_eq!(
        build.artifact(None).map(|a| a.filename.as_str()),
        Some("plain.zip")
    );
    assert!(build.artifact(Some("pro")).is_none());
}

#[test]
fn verify_covers_release_assets_too() {
    let (_root, store, scratch) = make_store();
    let result = store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.2"),
            &[artifact(&scratch, "r.zip", b"release-bytes", None)],
        )
        .unwrap();

    std::fs::remove_file(&result.release.assets[0].path).unwrap();

    let issues = store.verify(VerifyMode::Presence).unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].filename, "r.zip");
    assert!(matches!(issues[0].problem, VerifyProblem::Missing));
    assert!(matches!(
        &issues[0].context,
        apvm_storage::IssueContext::Release { tag } if tag == "v5.3.2"
    ));
}

#[test]
fn traversal_shaped_release_tags_stay_inside_the_store() {
    let (_root, store, scratch) = make_store();
    let tag = "../../../etc/evil";

    let result = store
        .store_release(
            &ReleaseMetadata::new("backwpup", tag),
            &[artifact(&scratch, "r.zip", b"contained", None)],
        )
        .unwrap();

    // The asset directory must live inside the store's base directory.
    assert!(
        result.release.dir.starts_with(store.base_dir()),
        "sanitized tag dir must stay inside the store, got {}",
        result.release.dir.display()
    );
    // And the exact hostile tag round-trips through the database.
    let found = store.find_release("backwpup", tag).unwrap().unwrap();
    assert_eq!(found.tag, tag);
}

#[test]
fn zero_byte_artifacts_are_stored_and_verified() {
    let (_root, store, scratch) = make_store();
    let result = store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "empty.zip", b"", None)],
        )
        .unwrap();
    assert_eq!(result.build.artifacts[0].size_bytes, 0);

    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
            .unwrap()
            .is_some(),
        "zero-byte artifacts are legitimate and healthy"
    );
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());

    // Re-store reuses the (zero-byte) file rather than copying again.
    let again = store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "empty.zip", b"", None)],
        )
        .unwrap();
    assert_eq!(again.reused, vec!["empty.zip".to_string()]);
}

#[test]
fn repair_skips_unadoptable_entries_and_counts_release_dirs() {
    let (_root, store, scratch) = make_store();
    let base = store.base_dir().to_path_buf();
    store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"adoptable", None)],
        )
        .unwrap();
    store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.2"),
            &[artifact(&scratch, "r.zip", b"asset", None)],
        )
        .unwrap();
    drop(store);

    // Plant an unadoptable commit dir (name is not hex) next to the real one.
    std::fs::create_dir_all(base.join("backwpup/commits/5.6.0/not-hex")).unwrap();
    std::fs::write(
        base.join("backwpup/commits/5.6.0/not-hex/file.zip"),
        b"skip me",
    )
    .unwrap();

    std::fs::write(base.join("apvm.db"), b"corrupt").unwrap();
    let _ = std::fs::remove_file(base.join("apvm.db-wal"));
    let _ = std::fs::remove_file(base.join("apvm.db-shm"));

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert_eq!(report.builds_adopted, 1);
    assert!(report.entries_skipped >= 1, "not-hex dir must be skipped");
    assert_eq!(
        report.orphan_release_dirs, 1,
        "release dirs are counted, not adopted"
    );

    // The skipped dir is still on disk (repair never deletes).
    assert!(
        base.join("backwpup/commits/5.6.0/not-hex/file.zip")
            .exists()
    );
    // The adopted build works.
    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", COMMIT_A)
            .unwrap()
            .is_some()
    );
}

// ============================================================================
// Incremental variants: adding a variant to an existing build in a *later*
// store call (same project + version + commit) must add it without touching
// the variants already stored.
// ============================================================================

#[test]
fn storing_a_second_variant_later_preserves_the_first() {
    let (_root, store, scratch) = make_store();

    // Day 0: only the pro-en variant is built and cached.
    let first = store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(
                &scratch,
                "backwpup-pro-en.zip",
                b"pro-en-bytes",
                Some("pro-en"),
            )],
        )
        .unwrap();
    assert_eq!(first.newly_stored, vec!["backwpup-pro-en.zip".to_string()]);
    let build_id = first.build.id;
    let build_dir = first.build.dir.clone();
    let pro_en_path = first.build.artifacts[0].path.clone();
    assert_eq!(std::fs::read(&pro_en_path).unwrap(), b"pro-en-bytes");

    // Days later: the free variant is built for the SAME commit + version.
    let second = store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(
                &scratch,
                "backwpup-free.zip",
                b"free-bytes",
                Some("free"),
            )],
        )
        .unwrap();

    // Only the new variant is copied; the old one is not re-copied or reused
    // (it was not part of this call at all).
    assert_eq!(second.newly_stored, vec!["backwpup-free.zip".to_string()]);
    assert!(second.reused.is_empty());

    // Same build row and directory — not a duplicate build.
    assert_eq!(second.build.id, build_id);
    assert_eq!(second.build.dir, build_dir);
    assert_eq!(store.list_builds(Some("backwpup"), None).unwrap().len(), 1);

    // The build now carries BOTH variants, and the pre-existing file is intact.
    let mut names: Vec<&str> = second
        .build
        .artifacts
        .iter()
        .map(|a| a.filename.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["backwpup-free.zip", "backwpup-pro-en.zip"]);
    assert_eq!(
        std::fs::read(&pro_en_path).unwrap(),
        b"pro-en-bytes",
        "the previously stored artifact file must be untouched"
    );

    // Both variants report as present and healthy.
    let variants = store
        .get_existing_variants("backwpup", "5.6.0", "a1b2c3d")
        .unwrap();
    assert!(variants.contains(&Some("pro-en".to_string())));
    assert!(variants.contains(&Some("free".to_string())));

    // A lookup requiring both variants is now satisfied.
    let both = vec![Some("pro-en".to_string()), Some("free".to_string())];
    let request = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d"))
        .version("5.6.0")
        .require_variants(&both);
    assert!(store.lookup_build(&request).unwrap().is_hit());

    // A checksum audit of the whole store passes (both files match records).
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

// ============================================================================
// Same commit, different versions: a strict rebuild of another version must
// coexist with the original as an independent build/directory.
// ============================================================================

#[test]
fn rebuild_of_another_version_coexists_with_the_original() {
    let (_root, store, scratch) = make_store();

    // Cached: the commit built as 5.6.0.
    let v56 = store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"bytes", None)],
        )
        .unwrap();
    // Directory layout is {project}/commits/{version}/{commit}.
    assert!(
        v56.build.dir.ends_with("backwpup/commits/5.6.0/a1b2c3d"),
        "unexpected layout: {}",
        v56.build.dir.display()
    );

    // Lookup for the same commit at 5.7.0: miss, telling the caller which
    // versions ARE cached (so it knows to rebuild).
    let miss_57 = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d")).version("5.7.0");
    match store.lookup_build(&miss_57).unwrap() {
        LookupResult::Miss(MissReason::VersionMismatch { available }) => {
            assert_eq!(available, vec!["5.6.0".to_string()]);
        }
        other => panic!("expected VersionMismatch, got {other:?}"),
    }

    // The caller rebuilds and stores 5.7.0 of the same commit.
    let v57 = store
        .store(
            &metadata("backwpup", "5.7.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"bytes", None)],
        )
        .unwrap();

    // Two independent builds/directories now coexist for one commit.
    assert_ne!(v56.build.dir, v57.build.dir);
    assert!(v56.build.dir.exists() && v57.build.dir.exists());
    assert!(v57.build.dir.ends_with("backwpup/commits/5.7.0/a1b2c3d"));
    assert_eq!(store.list_builds(Some("backwpup"), None).unwrap().len(), 2);

    // Each version is findable independently at its own version.
    assert_eq!(
        store
            .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
            .unwrap()
            .unwrap()
            .version,
        "5.6.0"
    );
    assert_eq!(
        store
            .find_by_commit("backwpup", "5.7.0", "a1b2c3d")
            .unwrap()
            .unwrap()
            .version,
        "5.7.0"
    );

    // With both cached, a lookup at each version hits its own build cleanly.
    for version in ["5.6.0", "5.7.0"] {
        let exact = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d")).version(version);
        let hit = store
            .lookup_build(&exact)
            .unwrap()
            .hit()
            .unwrap_or_else(|| panic!("exact hit expected for {version}"));
        assert_eq!(hit.build.version, version);
    }

    // A miss for a THIRD, uncached version lists both cached versions,
    // newest first.
    let miss_58 = LookupRequest::new("backwpup", LookupKey::Commit("a1b2c3d")).version("5.8.0");
    match store.lookup_build(&miss_58).unwrap() {
        LookupResult::Miss(MissReason::VersionMismatch { available }) => {
            assert_eq!(available, vec!["5.7.0".to_string(), "5.6.0".to_string()]);
        }
        other => panic!("expected VersionMismatch listing both versions, got {other:?}"),
    }
}

// ============================================================================
// Ownership: what a directory holds, and never touching what the store did
// not create (audit findings: gc on foreign/symlinked data, races, repair)
// ============================================================================

/// Every entry under `dir`, relative and sorted — to prove an operation left
/// a directory exactly as it found it.
fn tree(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).unwrap().flatten() {
            let path = entry.path();
            out.push(
                path.strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            if entry.file_type().unwrap().is_dir() {
                stack.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Write `body` at `rel` below `dir`, creating parents.
fn put(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// A user's directory with data at store-shaped paths and no database.
fn user_dir(root: &Path) -> PathBuf {
    let dir = root.join("user");
    put(&dir, "my-plugin/releases/1.0/important.txt", "important");
    put(&dir, "tools/commits/2024/q1/report.md", "report");
    put(&dir, "Docs/readme.md", "docs");
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    dir
}

/// Store one build and close the store, returning its base directory.
fn closed_store_with_a_build(root: &Path) -> PathBuf {
    let base = root.join("store");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let store = ArtifactStore::open(&base).unwrap();
    store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"artifact", None)],
        )
        .unwrap();
    base
}

/// Delete the database file (and any sidecars), as a user might by hand.
fn delete_database(base: &Path) {
    for name in ["apvm.db", "apvm.db-wal", "apvm.db-shm"] {
        let _ = std::fs::remove_file(base.join(name));
    }
}

#[test]
fn inspect_classifies_each_directory_state() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(
        ArtifactStore::inspect(root.path().join("missing")).unwrap(),
        StoreState::Missing
    );

    // Root files and non-project directories never make a store.
    let empty = root.path().join("empty");
    put(&empty, ".DS_Store", "x");
    put(&empty, "Docs/readme.md", "docs");
    assert_eq!(ArtifactStore::inspect(&empty).unwrap(), StoreState::Empty);

    let base = closed_store_with_a_build(root.path());
    assert_eq!(ArtifactStore::inspect(&base).unwrap(), StoreState::Present);
    delete_database(&base);
    assert_eq!(
        ArtifactStore::inspect(&base).unwrap(),
        StoreState::Orphaned {
            adoptable_builds: 1
        }
    );

    // Only a cached release left (not adoptable), plus the store's lock file.
    let releases_only = root.path().join("releases-only");
    put(&releases_only, "backwpup/releases/5.7.6/a.zip", "zip");
    put(&releases_only, ".apvm.lock", "");
    assert_eq!(
        ArtifactStore::inspect(&releases_only).unwrap(),
        StoreState::Orphaned {
            adoptable_builds: 0
        }
    );

    assert_eq!(
        ArtifactStore::inspect(user_dir(root.path())).unwrap(),
        StoreState::Foreign {
            entry: "my-plugin".to_string()
        }
    );

    let file = root.path().join("a-file");
    std::fs::write(&file, b"x").unwrap();
    assert!(matches!(
        ArtifactStore::inspect(&file),
        Err(Error::Io { .. })
    ));
}

#[test]
fn a_foreign_directory_is_refused_and_left_untouched() {
    let root = tempfile::tempdir().unwrap();
    let user = user_dir(root.path());
    let before = tree(&user);

    let err = ArtifactStore::open(&user).map(|_| ()).unwrap_err();
    assert!(
        matches!(&err, Error::ForeignDirectory { entry, .. } if entry == "my-plugin"),
        "{err}"
    );
    assert!(matches!(
        ArtifactStore::repair(&user).map(|_| ()),
        Err(Error::ForeignDirectory { .. })
    ));
    assert!(ArtifactStore::open_existing(&user).unwrap().is_none());
    assert_eq!(tree(&user), before, "no database or lock file may appear");
}

#[test]
fn a_store_with_a_lost_database_is_refused_until_repaired() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    delete_database(&base);

    assert!(matches!(
        ArtifactStore::open(&base).map(|_| ()),
        Err(Error::MissingDatabase {
            adoptable_builds: 1,
            ..
        })
    ));
    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.rebuilt_missing_database);
    assert!(report.quarantined_database.is_none());
    assert_eq!((report.builds_adopted, report.artifacts_adopted), (1, 1));
    assert_eq!(store.usage().unwrap().build_count, 1);
    assert_eq!(ArtifactStore::inspect(&base).unwrap(), StoreState::Present);
}

#[test]
fn open_existing_never_creates_anything() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    assert!(ArtifactStore::open_existing(&missing).unwrap().is_none());
    assert!(!missing.exists());

    let empty = root.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(ArtifactStore::open_existing(&empty).unwrap().is_none());
    assert!(
        tree(&empty).is_empty(),
        "no database or lock file may appear"
    );

    let base = closed_store_with_a_build(root.path());
    let store = ArtifactStore::open_existing(&base).unwrap().unwrap();
    assert_eq!(store.usage().unwrap().build_count, 1);
}

#[test]
fn gc_removes_only_what_the_store_could_have_created() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    let user_shaped = [
        "tools/commits/2024/q1/report.md",
        "my-plugin/releases/has space/x.txt",
        "backwpup/commits/5.6.0/not-hex/x.txt",
    ];
    for rel in user_shaped {
        put(&base, rel, "keep");
    }
    std::fs::create_dir_all(base.join("notes")).unwrap();
    // A genuine orphan the store could have produced: still reclaimed.
    put(&base, "backwpup/commits/5.6.0/bbbbbbb/b.zip", "orphan");

    let report = ArtifactStore::open(&base).unwrap().gc().unwrap();
    assert_eq!(report.orphan_dirs_removed, 1);
    assert!(!base.join("backwpup/commits/5.6.0/bbbbbbb").exists());
    for rel in user_shaped.iter().copied().chain(["notes"]) {
        assert!(base.join(rel).exists(), "gc removed {rel}");
    }
}

#[cfg(unix)]
#[test]
fn gc_never_follows_symlinks_out_of_the_store() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    let outside = root.path().join("outside");
    // Store-shaped names, so only the symlink rule protects them.
    put(&outside, "v1.0/keep.txt", "keep");
    put(&outside, "3.17.4/aaaaaaa/keep.txt", "keep");
    put(&outside, "leaf/keep.txt", "keep");
    let before = tree(&outside);

    std::fs::create_dir_all(base.join("imagify/commits")).unwrap();
    symlink(&outside, base.join("imagify/releases")).unwrap();
    symlink(&outside, base.join("wp-rocket")).unwrap();
    std::fs::create_dir_all(base.join("backwpup/releases")).unwrap();
    symlink(&outside, base.join("backwpup/commits/5.6.0/ccccccc")).unwrap();
    symlink(&outside, base.join("backwpup/releases/v9.9.9")).unwrap();

    ArtifactStore::open(&base).unwrap().gc().unwrap();
    assert_eq!(tree(&outside), before, "gc reached outside the store");
}

#[test]
fn repair_recovers_a_database_whose_rows_cannot_be_read() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute("UPDATE builds SET built_at_ms = 9000000000000000000", [])
            .unwrap();
    }
    // A long-lived handle (an `Apvm`, a running build) stays open throughout.
    let holder = ArtifactStore::open(&base).unwrap();
    assert!(matches!(holder.usage(), Err(Error::Data { .. })));

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(!report.rebuilt_missing_database);
    assert_eq!(report.builds_adopted, 1);
    assert_eq!(store.usage().unwrap().build_count, 1);
    // The unreadable index is kept, as it was, for inspection.
    let copy = rusqlite::Connection::open(report.quarantined_database.unwrap()).unwrap();
    let kept: i64 = copy
        .query_row("SELECT built_at_ms FROM builds", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, 9_000_000_000_000_000_000);

    // Regression: repair renamed the file, leaving the holder on the copy,
    // where its reads stayed broken and its writes were lost.
    assert_eq!(holder.usage().unwrap().build_count, 1);
    let scratch = root.path().join("scratch");
    holder
        .store(
            &metadata("backwpup", "5.6.1", COMMIT_A),
            &[artifact(&scratch, "b.zip", b"later", None)],
        )
        .unwrap();
    drop((holder, store));
    let reopened = ArtifactStore::open(&base).unwrap();
    assert_eq!(reopened.usage().unwrap().build_count, 2);
}

#[test]
fn repair_recovers_unreadable_release_rows_too() {
    let (_root, store, scratch) = make_store();
    let base = store.base_dir().to_path_buf();
    let meta = ReleaseMetadata::new("backwpup", "v5.3.0");
    let assets = [artifact(&scratch, "backwpup-5.3.0.zip", b"release", None)];
    store.store_release(&meta, &assets).unwrap();
    drop(store);
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute("UPDATE releases SET cached_at_ms = 9000000000000000000", [])
            .unwrap();
    }

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.quarantined_database.is_some());
    assert_eq!(report.orphan_release_dirs, 1);
    // The unreadable record is gone, so lookups work again.
    assert!(store.find_release("backwpup", "v5.3.0").unwrap().is_none());
    drop(store);
    let (_, again) = ArtifactStore::repair(&base).unwrap();
    assert!(again.quarantined_database.is_none(), "still unreadable");
}

#[test]
fn repair_racing_concurrent_opens_indexes_every_build() {
    // Regression: a concurrent open could create a database between repair's
    // quarantine and its rebuild, failing the repair and leaving the builds
    // unindexed.
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    for round in 0..50 {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("store");
        for commit in ["aaaaaaa", "bbbbbbb", "ccccccc"] {
            put(
                &base,
                &format!("wp-rocket/commits/3.17.4/{commit}/a.zip"),
                "zip",
            );
        }
        std::fs::write(base.join("apvm.db"), b"not a sqlite database").unwrap();
        // A store: without its lock file, this would be someone else's data.
        std::fs::write(base.join(".apvm.lock"), b"").unwrap();

        let barrier = Arc::new(Barrier::new(4));
        let done = Arc::new(AtomicBool::new(false));
        let openers: Vec<_> = (0..3)
            .map(|_| {
                let (base, barrier, done) = (base.clone(), barrier.clone(), done.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    while !done.load(Ordering::SeqCst) {
                        let _ = ArtifactStore::open(&base).and_then(|s| s.usage());
                    }
                })
            })
            .collect();
        barrier.wait();
        let repaired = ArtifactStore::repair(&base).map(|(_, report)| report);
        done.store(true, Ordering::SeqCst);
        for opener in openers {
            opener.join().unwrap();
        }
        let report = repaired.unwrap_or_else(|err| panic!("round {round}: {err}"));
        assert_eq!(report.builds_adopted, 3, "round {round}");
        let usage = ArtifactStore::open(&base).unwrap().usage().unwrap();
        assert_eq!(usage.build_count, 3, "round {round}");
    }
}

// ============================================================================
// gc removes what verify reports (F12): per-file damage, at the same depth
// ============================================================================

/// The recorded `(builds, releases)`.
fn recorded(store: &ArtifactStore) -> (u64, u64) {
    let usage = store.usage().unwrap();
    (usage.build_count, usage.release_count)
}

/// Store `files` (name, content) as one build of `wp-rocket` 3.17.4.
fn store_files(
    store: &ArtifactStore,
    scratch: &Path,
    files: &[(&str, &[u8])],
) -> apvm_storage::StoredBuild {
    let artifacts: Vec<_> = files
        .iter()
        .map(|(name, content)| artifact(scratch, name, content, None))
        .collect();
    store
        .store(&metadata("wp-rocket", "3.17.4", COMMIT_A), &artifacts)
        .unwrap()
        .build
}

/// After gc: a checksum audit is clean, and storing the build again copies
/// `name` back in (re-cached, not reused) and serves it.
fn assert_healed_by_restore(store: &ArtifactStore, scratch: &Path, name: &str) {
    assert!(
        store.verify(VerifyMode::Checksum).unwrap().is_empty(),
        "verify still reports issues after gc"
    );
    let result = store
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(scratch, name, b"fresh-bytes", None)],
        )
        .unwrap();
    assert_eq!(result.newly_stored, [name.to_string()]);
    assert!(
        store
            .find_by_commit("wp-rocket", "3.17.4", "a1b2c3d")
            .unwrap()
            .is_some()
    );
}

#[test]
fn gc_drops_a_missing_file_and_its_emptied_build() {
    let (_root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    std::fs::remove_file(&build.artifacts[0].path).unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(report.damaged_bytes_removed, 0, "nothing was on disk");
    assert_eq!(
        report.stale_build_rows, 1,
        "no file left: the build goes too"
    );
    assert_eq!(report.orphan_dirs_removed, 1, "its directory is swept");
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(!build.dir.exists());
    assert_eq!(recorded(&store), (0, 0));
    assert_healed_by_restore(&store, &scratch, "a.zip");
}

#[test]
fn gc_drops_a_resized_file_but_keeps_the_rest_of_its_build() {
    let (_root, store, scratch) = make_store();
    let build = store_files(
        &store,
        &scratch,
        &[("ok.zip", b"pristine"), ("bad.zip", b"original")],
    );
    let bad = build.dir.join("bad.zip");
    std::fs::write(&bad, b"resized!!").unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(report.damaged_bytes_removed, 9);
    assert_eq!(
        (report.stale_build_rows, report.orphan_dirs_removed),
        (0, 0)
    );
    assert!(!bad.exists(), "the damaged file is deleted");
    assert!(build.dir.join("ok.zip").exists(), "intact files stay");
    let kept = store.list_builds(None, None).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].artifacts.len(), 1);
    assert_eq!(kept[0].artifacts[0].filename, "ok.zip");
    assert_healed_by_restore(&store, &scratch, "bad.zip");
}

#[test]
fn only_a_checksum_gc_removes_same_size_corruption() {
    let (_root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"12345678")]);
    let path = &build.artifacts[0].path;
    std::fs::write(path, b"87654321").unwrap(); // same size, other content

    // A size-depth gc cannot see it: the entry is still served (F12).
    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 0);
    assert!(path.exists());
    assert!(
        store
            .find_by_commit("wp-rocket", "3.17.4", "a1b2c3d")
            .unwrap()
            .is_some()
    );
    assert_eq!(store.verify(VerifyMode::Checksum).unwrap().len(), 1);

    let report = store.gc_with(VerifyMode::Checksum).unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(report.damaged_bytes_removed, 8);
    assert_eq!(report.stale_build_rows, 1);
    assert!(!path.exists());
    assert_healed_by_restore(&store, &scratch, "a.zip");
}

#[test]
fn gc_is_gc_with_size() {
    // The same damaged cache, collected both ways, ends up the same.
    let collect = |with_mode: bool| {
        let (_root, store, scratch) = make_store();
        let build = store_files(
            &store,
            &scratch,
            &[
                ("gone.zip", b"gone"),
                ("resized.zip", b"resized"),
                ("tampered.zip", b"12345678"),
            ],
        );
        std::fs::remove_file(build.dir.join("gone.zip")).unwrap();
        std::fs::write(build.dir.join("resized.zip"), b"x").unwrap();
        std::fs::write(build.dir.join("tampered.zip"), b"87654321").unwrap();
        let report = if with_mode {
            store.gc_with(VerifyMode::Size).unwrap()
        } else {
            store.gc().unwrap()
        };
        let left: Vec<String> = store.list_builds(None, None).unwrap()[0]
            .artifacts
            .iter()
            .map(|a| a.filename.clone())
            .collect();
        (format!("{report:?}"), left)
    };
    let (default, left) = collect(false);
    assert_eq!(default, collect(true).0);
    assert_eq!(left, ["tampered.zip"], "size depth keeps the tampered file");
}

#[test]
fn gc_with_presence_drops_only_missing_files() {
    let (_root, store, scratch) = make_store();
    let build = store_files(
        &store,
        &scratch,
        &[("gone.zip", b"gone"), ("resized.zip", b"resized")],
    );
    std::fs::remove_file(build.dir.join("gone.zip")).unwrap();
    std::fs::write(build.dir.join("resized.zip"), b"x").unwrap();

    let report = store.gc_with(VerifyMode::Presence).unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert!(build.dir.join("resized.zip").exists());
    assert!(store.verify(VerifyMode::Presence).unwrap().is_empty());
    assert_eq!(store.verify(VerifyMode::Size).unwrap().len(), 1);
}

#[test]
fn gc_drops_damaged_release_assets_and_emptied_releases() {
    let (_root, store, scratch) = make_store();
    let release = store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.0"),
            &[artifact(&scratch, "backwpup.zip", b"release-bytes", None)],
        )
        .unwrap()
        .release;
    std::fs::write(&release.assets[0].path, b"x").unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(report.damaged_bytes_removed, 1);
    assert_eq!(report.stale_release_rows, 1);
    assert!(!release.dir.exists());
    assert_eq!(recorded(&store), (0, 0));
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[test]
fn gc_drops_a_record_whose_size_cannot_be_read_back() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute("UPDATE build_artifacts SET size_bytes = -1", [])
            .unwrap();
    }
    let store = ArtifactStore::open(&base).unwrap();
    // At every depth: even a presence check cannot trust the record.
    for mode in [VerifyMode::Presence, VerifyMode::Size, VerifyMode::Checksum] {
        assert!(matches!(
            store.verify(mode).unwrap()[0].problem,
            VerifyProblem::InvalidRecord { .. }
        ));
    }

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(report.damaged_bytes_removed, 8, "its file is deleted too");
    assert_eq!(report.stale_build_rows, 1);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(recorded(&store), (0, 0));
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[test]
fn gc_never_deletes_through_a_record_pointing_outside_the_layout() {
    let (root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    // A tampered filename that climbs out of the build directory, naming a
    // file of another size: damaged, yet never to be deleted.
    let outside = root.path().join("outside.zip");
    std::fs::write(&outside, b"precious user data").unwrap();
    let climb = format!(
        "{}outside.zip",
        "../".repeat(build.dir.strip_prefix(root.path()).unwrap().iter().count())
    );
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute("UPDATE build_artifacts SET filename = ?1", [&climb])
            .unwrap();
    }

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1, "the record is dropped");
    assert_eq!(report.damaged_bytes_removed, 0);
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(report.failures[0].contains("outside the store layout"));
    assert_eq!(std::fs::read(&outside).unwrap(), b"precious user data");
}

/// Set the Unix permission bits of `path`.
#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Whether permission bits bind this user — not when running as root, so
/// the permission tests skip there.
#[cfg(unix)]
fn permissions_enforced() -> bool {
    let probe = tempfile::NamedTempFile::new().unwrap();
    chmod(probe.path(), 0o000);
    let enforced = std::fs::File::open(probe.path()).is_err();
    if !enforced {
        eprintln!("skipped: permissions are not enforced for this user");
    }
    enforced
}

#[cfg(unix)]
#[test]
fn gc_keeps_and_reports_files_it_cannot_read() {
    if !permissions_enforced() {
        return;
    }
    let (_root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    let file = &build.artifacts[0].path;
    chmod(file, 0o000);
    let report = store.gc_with(VerifyMode::Checksum);
    let issues = store.verify(VerifyMode::Checksum);
    chmod(file, 0o644);

    let report = report.unwrap();
    assert_eq!(report.damaged_artifacts, 0);
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(
        report.failures[0].contains("Permission denied"),
        "the cause is kept: {:?}",
        report.failures
    );
    let named = report.failures[0]
        .matches(&file.display().to_string())
        .count();
    assert_eq!(named, 1, "names the file once: {:?}", report.failures);
    assert!(file.exists());
    assert_eq!(recorded(&store), (1, 0), "the record is kept");
    assert!(matches!(
        issues.unwrap()[0].problem,
        VerifyProblem::Unreadable { .. }
    ));
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_inspected_is_unreadable_not_missing() {
    // Regression: a permission error used to read as "missing", so gc would
    // have dropped a record whose file was still there.
    if !permissions_enforced() {
        return;
    }
    let (_root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    chmod(&build.dir, 0o000);
    let issues = store.verify(VerifyMode::Size);
    let report = store.gc();
    chmod(&build.dir, 0o755);

    let issues = issues.unwrap();
    assert!(
        matches!(&issues[0].problem, VerifyProblem::Unreadable { details } if details.contains("cannot inspect")),
        "{issues:?}"
    );
    let report = report.unwrap();
    assert_eq!(report.damaged_artifacts, 0);
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert_eq!(recorded(&store), (1, 0));
    assert!(build.artifacts[0].path.exists());
}

#[cfg(unix)]
#[test]
fn gc_reports_an_orphan_directory_it_cannot_remove() {
    if !permissions_enforced() {
        return;
    }
    let (_root, store, _scratch) = make_store();
    let version = store.base_dir().join("backwpup/commits/9.9.9");
    put(&version, "deadbee/stray.zip", "stray");
    chmod(&version, 0o555); // listable, but its entries cannot be removed
    let report = store.gc();
    chmod(&version, 0o755);

    let report = report.unwrap();
    assert_eq!(report.orphan_dirs_removed, 0);
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(
        report.failures[0].contains("deadbee"),
        "{:?}",
        report.failures
    );
}

// ============================================================================
// is_current: a long-lived handle can tell its database was swapped out
// ============================================================================

#[test]
fn a_handle_is_current_until_its_database_file_goes_away() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    let holder = ArtifactStore::open(&base).unwrap();
    assert!(holder.is_current());

    // A repair of a healthy database replaces nothing.
    ArtifactStore::repair(&base).unwrap();
    assert!(holder.is_current());

    // Unix only: Windows cannot delete or rename an open database.
    #[cfg(unix)]
    {
        delete_database(&base);
        assert!(!holder.is_current(), "deleted under the handle");
        let fresh = ArtifactStore::open(&base);
        // The build directory is still there: the lost database is refused.
        assert!(matches!(fresh, Err(Error::MissingDatabase { .. })));
        let (fresh, _) = ArtifactStore::repair(&base).unwrap();
        assert!(fresh.is_current());
        assert!(!holder.is_current(), "a new file is not the old one");
    }
}

#[cfg(unix)]
#[test]
fn a_handle_on_a_quarantined_database_is_not_current() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    let holder = ArtifactStore::open(&base).unwrap();

    // Rows that cannot be read are repaired in place: the handle stays.
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute("UPDATE builds SET built_at_ms = 9000000000000000000", [])
            .unwrap();
    }
    ArtifactStore::repair(&base).unwrap();
    assert!(holder.is_current());

    // A corrupt file is renamed aside with its sidecars, the way repair
    // quarantines it: the handle is left on the old file.
    for suffix in ["", "-wal", "-shm"] {
        let from = base.join(format!("apvm.db{suffix}"));
        if from.exists() {
            std::fs::rename(&from, base.join(format!("apvm.db.corrupt-1{suffix}"))).unwrap();
        }
    }
    assert!(!holder.is_current());
}

// ============================================================================
// Phase 2 audit: deletion safety, case-insensitive filesystems, stale handles
// ============================================================================

/// Whether `dir`'s filesystem ignores letter case (macOS, Windows defaults).
fn case_insensitive_fs(dir: &Path) -> bool {
    let probe = dir.join("CaseProbe");
    std::fs::write(&probe, b"x").unwrap();
    let insensitive = dir.join("caseprobe").exists();
    std::fs::remove_file(probe).unwrap();
    insensitive
}

#[cfg(unix)]
#[test]
fn gc_never_deletes_through_a_symlinked_build_directory() {
    // Audit N1: a damaged file was deleted through a symlinked leaf.
    let (root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("a.zip"), b"PRECIOUS, another size").unwrap();
    std::fs::remove_dir_all(&build.dir).unwrap();
    std::os::unix::fs::symlink(&outside, &build.dir).unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1, "the record is dropped");
    assert_eq!(report.damaged_bytes_removed, 0);
    assert!(
        report.failures[0].contains("behind a symlink"),
        "{:?}",
        report.failures
    );
    assert_eq!(
        std::fs::read(outside.join("a.zip")).unwrap(),
        b"PRECIOUS, another size"
    );
}

/// A store with one build whose project directory was moved outside and
/// symlinked back; returns the artifact's real path (outside the store).
#[cfg(unix)]
fn store_behind_a_symlinked_project() -> (tempfile::TempDir, ArtifactStore, PathBuf) {
    let (root, store, scratch) = make_store();
    store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    let project = store.base_dir().join("wp-rocket");
    let moved = root.path().join("elsewhere");
    std::fs::rename(&project, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &project).unwrap();
    let file = moved.join("commits/3.17.4/a1b2c3d/a.zip");
    (root, store, file)
}

#[cfg(unix)]
#[test]
fn gc_never_deletes_through_a_symlinked_project() {
    let (_root, store, file) = store_behind_a_symlinked_project();
    std::fs::write(&file, b"resized user data").unwrap();
    store.gc().unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"resized user data");
}

#[cfg(unix)]
#[test]
fn clean_never_deletes_through_a_symlinked_project() {
    // Same class as audit N1, in clean (and delete_build/delete_release,
    // which share `remove_record_dir`).
    let (_root, store, file) = store_behind_a_symlinked_project();
    let report = store.clear_all().unwrap();
    assert_eq!(report.builds_deleted, 1, "the record goes");
    assert_eq!(report.bytes_freed, 0, "nothing was freed");
    assert!(
        report.failures[0].contains("behind a symlink"),
        "{:?}",
        report.failures
    );
    assert!(file.exists(), "clean deleted through the symlink");
}

#[test]
fn gc_deletes_only_inside_store_shaped_directories() {
    // Audit N3: a tampered record under base_dir but outside the layout.
    let (_root, store, scratch) = make_store();
    store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    let notes = store.base_dir().join("My-Notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("todo.txt"), b"keep me").unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute_batch(
            "UPDATE builds SET dir_path = 'My-Notes'; UPDATE build_artifacts SET filename = 'todo.txt';",
        )
        .unwrap();
    }

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert!(
        report.failures[0].contains("outside the store layout"),
        "{:?}",
        report.failures
    );
    assert_eq!(std::fs::read(notes.join("todo.txt")).unwrap(), b"keep me");
}

#[test]
fn versions_differing_only_in_case_get_their_own_build_directories() {
    // Audit N2: `1.0-RC1` and `1.0-rc1` shared one directory on a
    // case-insensitive filesystem; gc emptying one wiped the other.
    let (_root, store, scratch) = make_store();
    let a = store
        .store(
            &metadata("wp-rocket", "1.0-RC1", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"build-a", None)],
        )
        .unwrap()
        .build;
    let b = store
        .store(
            &metadata("wp-rocket", "1.0-rc1", COMMIT_A),
            &[artifact(&scratch, "b.zip", b"build-b-bytes", None)],
        )
        .unwrap()
        .build;
    let leaf = |dir: &Path| dir.file_name().unwrap().to_string_lossy().into_owned();
    assert_ne!(
        leaf(&a.dir),
        leaf(&b.dir),
        "distinct leaves, whatever the case"
    );

    std::fs::remove_file(a.dir.join("a.zip")).unwrap();
    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert!(b.dir.join("b.zip").exists(), "the healthy build was wiped");
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
    assert!(
        store
            .find_by_commit("wp-rocket", "1.0-rc1", COMMIT_A)
            .unwrap()
            .is_some()
    );
    let again = store.gc().unwrap();
    assert_eq!(again.orphan_dirs_removed + again.damaged_artifacts, 0);
}

#[test]
fn tags_differing_only_in_case_get_their_own_release_directories() {
    let (_root, store, scratch) = make_store();
    let cache = |tag: &str, body: &[u8]| {
        store
            .store_release(
                &ReleaseMetadata::new("backwpup", tag),
                &[artifact(&scratch, "backwpup.zip", body, None)],
            )
            .unwrap()
            .release
    };
    let lower = cache("v1.0", b"lower-bytes");
    let upper = cache("V1.0", b"UPPER-BYTES-longer");
    assert_ne!(
        lower.dir.to_string_lossy().to_lowercase(),
        upper.dir.to_string_lossy().to_lowercase()
    );

    std::fs::remove_file(&lower.assets[0].path).unwrap();
    store.gc().unwrap();
    assert!(upper.assets[0].path.exists(), "the other release was wiped");
    assert!(store.find_release("backwpup", "V1.0").unwrap().is_some());
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[test]
fn restoring_a_filename_in_another_case_replaces_its_record() {
    // Audit P6: two records ended up naming one file.
    let (_root, store, scratch) = make_store();
    let meta = metadata("wp-rocket", "3.17.4", COMMIT_A);
    store
        .store(&meta, &[artifact(&scratch, "plugin.zip", b"first", None)])
        .unwrap();
    let second = store
        .store(
            &meta,
            &[artifact(&scratch, "Plugin.zip", b"second-longer", None)],
        )
        .unwrap();
    let names: Vec<&str> = second
        .build
        .artifacts
        .iter()
        .map(|a| a.filename.as_str())
        .collect();
    assert_eq!(names, ["Plugin.zip"]);
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
    assert_eq!(store.gc().unwrap().damaged_artifacts, 0);
}

/// Legacy state from before case-insensitive allocation: build `3.17.5`'s
/// record names `3.17.4-beta`'s directory with the version in another case
/// (a spelling the store could have written), and its file lives there.
/// `3.17.4-beta` was last used 10 days ago. Returns that directory, or
/// `None` on a case-sensitive filesystem, where two spellings are two
/// directories and nothing can be shared.
fn shared_directory_store(store: &ArtifactStore, scratch: &Path) -> Option<PathBuf> {
    if !case_insensitive_fs(store.base_dir()) {
        return None;
    }
    let old = metadata("wp-rocket", "3.17.4-beta", COMMIT_A)
        .with_built_at(Timestamp::now() - Duration::from_hours(24 * 10));
    let a = store
        .store(&old, &[artifact(scratch, "a.zip", b"artifact-a", None)])
        .unwrap()
        .build;
    store
        .store(
            &metadata("wp-rocket", "3.17.5", COMMIT_A),
            &[artifact(scratch, "b.zip", b"artifact-b", None)],
        )
        .unwrap();
    std::fs::write(a.dir.join("b.zip"), b"artifact-b").unwrap();
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE builds SET dir_path = 'wp-rocket/commits/3.17.4-BETA/a1b2c3d' \
         WHERE version = '3.17.5'",
        [],
    )
    .unwrap();
    Some(a.dir)
}

#[test]
fn gc_keeps_a_directory_another_record_still_uses() {
    let (_root, store, scratch) = make_store();
    let Some(shared) = shared_directory_store(&store, &scratch) else {
        return;
    };
    std::fs::remove_file(shared.join("a.zip")).unwrap();
    store.gc().unwrap();
    assert!(
        shared.join("b.zip").exists(),
        "gc wiped the shared directory"
    );
    assert!(store.verify(VerifyMode::Size).unwrap().is_empty());
}

#[test]
fn clean_and_delete_keep_a_directory_another_record_still_uses() {
    let (_root, store, scratch) = make_store();
    let Some(shared) = shared_directory_store(&store, &scratch) else {
        return;
    };
    let report = store
        .clean(&CleanOptions::default().older_than(Timestamp::now() - Duration::from_hours(24)))
        .unwrap();
    assert_eq!(report.builds_deleted, 1, "only the old build");
    assert_eq!(
        report.bytes_freed, 0,
        "its files stay with the other record"
    );
    assert!(
        shared.join("b.zip").exists(),
        "clean wiped the shared directory"
    );
    assert!(store.verify(VerifyMode::Size).unwrap().is_empty());

    // Re-share, then delete the other way round.
    let (_root2, store2, scratch2) = make_store();
    let shared2 = shared_directory_store(&store2, &scratch2).unwrap();
    assert!(
        store2
            .delete_build("wp-rocket", "3.17.4-beta", COMMIT_A)
            .unwrap()
    );
    assert!(shared2.join("b.zip").exists(), "delete_build wiped it");
}

#[test]
fn gc_never_deletes_a_file_a_healthy_record_also_names() {
    // Legacy state: two records name one file up to case; one is damaged.
    let (_root, store, scratch) = make_store();
    if !case_insensitive_fs(store.base_dir()) {
        return;
    }
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "INSERT INTO build_artifacts (build_id, variant, filename, size_bytes, sha256)
             SELECT build_id, NULL, 'A.zip', 999, sha256 FROM build_artifacts",
            [],
        )
        .unwrap();
    }
    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1, "the wrong record is dropped");
    assert_eq!(report.damaged_bytes_removed, 0);
    assert!(
        build.dir.join("a.zip").exists(),
        "the healthy record's file stays"
    );
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_stale_handle_refuses_to_mutate() {
    // Audit N4: gc through a handle left on a replaced database swept the
    // live store's builds as orphans.
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    let holder = ArtifactStore::open(&base).unwrap();
    delete_database(&base);
    let (fresh, _) = ArtifactStore::repair(&base).unwrap();
    let scratch = root.path().join("scratch");
    let newer = fresh
        .store(
            &metadata("backwpup", "7.0.0", COMMIT_A),
            &[artifact(&scratch, "n.zip", b"new", None)],
        )
        .unwrap()
        .build;

    let stale = |result: Result<(), Error>| matches!(result, Err(Error::StaleHandle { .. }));
    assert!(stale(holder.gc().map(|_| ())));
    assert!(stale(holder.clear_all().map(|_| ())));
    assert!(stale(
        holder
            .store(
                &metadata("backwpup", "8.0.0", COMMIT_A),
                &[artifact(&scratch, "x.zip", b"x", None)],
            )
            .map(|_| ())
    ));
    assert!(stale(
        holder
            .store_release(
                &ReleaseMetadata::new("backwpup", "v1"),
                &[artifact(&scratch, "r.zip", b"r", None)],
            )
            .map(|_| ())
    ));
    assert!(stale(
        holder
            .delete_build("backwpup", "7.0.0", COMMIT_A)
            .map(|_| ())
    ));
    assert!(newer.artifacts[0].path.exists());
    assert_eq!(fresh.usage().unwrap().build_count, 2);
    // Reads keep working; a dry run is a read.
    assert!(holder.clean(&CleanOptions::default().dry_run(true)).is_ok());
}

#[cfg(unix)]
#[test]
fn gc_keeps_records_whose_directory_it_cannot_inspect() {
    // Audit N5: a permission error read as "directory vanished".
    if !permissions_enforced() {
        return;
    }
    let (_root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    let version = build.dir.parent().unwrap().to_path_buf();
    chmod(&version, 0o000);
    let report = store.gc();
    chmod(&version, 0o755);

    let report = report.unwrap();
    assert_eq!((report.stale_build_rows, report.damaged_artifacts), (0, 0));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(report.failures[0].starts_with("cannot inspect"));
    assert_eq!(recorded(&store), (1, 0));
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_damaged_file_gc_cannot_delete_keeps_its_record() {
    // Audit N6: the record went first, so the undeleted file became
    // invisible to every later verify and gc.
    if !permissions_enforced() {
        return;
    }
    let (_root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    std::fs::write(build.dir.join("a.zip"), b"resized!!").unwrap();
    chmod(&build.dir, 0o555);
    let first = store.gc();
    chmod(&build.dir, 0o755);

    let first = first.unwrap();
    assert_eq!(first.damaged_artifacts, 0);
    assert!(
        first.failures[0].contains("failed to delete"),
        "{:?}",
        first.failures
    );
    assert_eq!(
        store.verify(VerifyMode::Size).unwrap().len(),
        1,
        "still visible"
    );
    let second = store.gc().unwrap();
    assert_eq!(second.damaged_artifacts, 1);
    assert!(!build.dir.join("a.zip").exists());
}

#[cfg(unix)]
#[test]
fn a_damaged_symlink_counts_no_target_bytes() {
    let (root, store, scratch) = make_store();
    let build = store_files(&store, &scratch, &[("a.zip", b"artifact")]);
    let big = root.path().join("big.bin");
    std::fs::write(&big, vec![0u8; 100_000]).unwrap();
    let link = build.dir.join("a.zip");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&big, &link).unwrap();

    let report = store.gc().unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(report.damaged_bytes_removed, 0);
    assert!(big.exists(), "only the link goes");
}

#[test]
fn repair_recovers_a_database_with_a_negative_schema_version() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    rusqlite::Connection::open(base.join("apvm.db"))
        .unwrap()
        .pragma_update(None, "user_version", -1)
        .unwrap();
    assert!(matches!(
        ArtifactStore::open(&base),
        Err(Error::DatabaseCorrupted { .. })
    ));
    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.quarantined_database.is_some());
    assert_eq!(report.builds_adopted, 1);
    assert_eq!(store.usage().unwrap().build_count, 1);
}

#[test]
fn clean_report_saturates_hostile_recorded_sizes() {
    let (_root, store, scratch) = make_store();
    for (version, commit) in [
        ("3.17.4", COMMIT_A),
        ("3.17.5", "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678"),
    ] {
        store
            .store(
                &metadata("wp-rocket", version, commit),
                &[artifact(&scratch, "a.zip", b"artifact", None)],
            )
            .unwrap();
    }
    store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.0"),
            &[artifact(&scratch, "backwpup.zip", b"release-bytes", None)],
        )
        .unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute("UPDATE build_artifacts SET size_bytes = ?1", [i64::MAX])
            .unwrap();
        conn.execute("UPDATE release_assets SET size_bytes = ?1", [i64::MAX])
            .unwrap();
    }
    // The builds sum to 2 × i64::MAX (= u64::MAX − 1) and the release adds
    // i64::MAX more: the total must saturate, not overflow (a panic in
    // debug builds, a wrapped total in release builds).
    let report = store.clean(&CleanOptions::default().dry_run(true)).unwrap();
    assert_eq!((report.builds_deleted, report.releases_deleted), (2, 1));
    assert_eq!(report.bytes_freed, u64::MAX);
}

#[test]
fn reports_and_repair_survive_sizes_summing_past_i64_max() {
    // Audit: SQLite's SUM fails with "integer overflow" once recorded sizes
    // add up past i64::MAX (a tampered database). That broke `usage` — and
    // with it repair's own check, so the documented remedy failed too.
    let (_root, store, scratch) = make_store();
    for (version, commit) in [
        ("3.17.4", COMMIT_A),
        ("3.17.5", "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678"),
    ] {
        store
            .store(
                &metadata("wp-rocket", version, commit),
                &[
                    artifact(&scratch, "a.zip", b"artifact", None),
                    artifact(&scratch, "b.zip", b"artifact", None),
                ],
            )
            .unwrap();
    }
    for tag in ["v5.3.0", "v5.3.1"] {
        store
            .store_release(
                &ReleaseMetadata::new("backwpup", tag),
                &[artifact(&scratch, "backwpup.zip", b"release-bytes", None)],
            )
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute("UPDATE build_artifacts SET size_bytes = ?1", [i64::MAX])
            .unwrap();
        conn.execute("UPDATE release_assets SET size_bytes = ?1", [i64::MAX])
            .unwrap();
    }

    // Within one build, one project and in total, the sums saturate.
    let usage = store.usage().unwrap();
    assert_eq!((usage.build_count, usage.release_count), (2, 2));
    assert_eq!(
        (usage.builds_bytes, usage.releases_bytes, usage.total_bytes),
        (u64::MAX, u64::MAX, u64::MAX)
    );
    let report = store
        .clean(
            &CleanOptions::default()
                .target(CleanTarget::Builds)
                .dry_run(true),
        )
        .unwrap();
    assert_eq!((report.builds_deleted, report.bytes_freed), (2, u64::MAX));

    // The rows read back, so repair has nothing to rebuild…
    let base = store.base_dir().to_path_buf();
    drop(store);
    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.quarantined_database.is_none());
    assert_eq!(report.builds_adopted, 0);
    // …and gc removes the records whose size no longer matches their file.
    let gc = store.gc().unwrap();
    assert_eq!(gc.damaged_artifacts, 6);
    assert_eq!(recorded(&store), (0, 0));
    assert_eq!(store.usage().unwrap().total_bytes, 0);
}

#[test]
fn a_negative_recorded_size_counts_as_nothing_in_reports() {
    let (_root, store, scratch) = make_store();
    for (version, commit) in [
        ("3.17.4", COMMIT_A),
        ("3.17.5", "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678"),
    ] {
        store
            .store(
                &metadata("wp-rocket", version, commit),
                &[artifact(&scratch, "a.zip", b"artifact", None)],
            )
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE build_artifacts SET size_bytes = -5 WHERE build_id = \
             (SELECT id FROM builds WHERE version = '3.17.4')",
            [],
        )
        .unwrap();
    }
    // The healthy build's 8 bytes, not 8 − 5.
    assert_eq!(store.usage().unwrap().builds_bytes, 8);
    let report = store.clean(&CleanOptions::default().dry_run(true)).unwrap();
    assert_eq!(report.bytes_freed, 8);
}

/// A closed store at `<root>/store` holding two builds; returns its base.
fn closed_store_with_two_builds(root: &Path) -> PathBuf {
    let base = root.join("store");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let store = ArtifactStore::open(&base).unwrap();
    for (version, commit) in [
        ("5.6.0", COMMIT_A),
        ("5.6.1", "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678"),
    ] {
        store
            .store(
                &metadata("backwpup", version, commit),
                &[artifact(&scratch, "a.zip", b"kept-bytes", None)],
            )
            .unwrap();
    }
    base
}

/// Remove `<base>/apvm.db` and its sidecars.
fn remove_database(base: &Path) {
    for name in ["apvm.db", "apvm.db-wal", "apvm.db-shm"] {
        let _ = std::fs::remove_file(base.join(name));
    }
}

/// Identity of a file (device, inode) — to prove repair works in place.
#[cfg(unix)]
fn file_identity(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

#[cfg(unix)]
#[test]
fn repair_resets_a_corrupt_database_in_place_and_keeps_a_copy() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    let db = base.join("apvm.db");
    std::fs::write(&db, b"garbage, not a database").unwrap();
    let _ = std::fs::remove_file(base.join("apvm.db-wal"));
    let identity = file_identity(&db);

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    let copy = report.quarantined_database.clone().expect("copy kept");
    assert_eq!(std::fs::read(&copy).unwrap(), b"garbage, not a database");
    assert_eq!(report.builds_adopted, 2);
    assert!(!report.rebuilt_missing_database);
    assert_eq!(file_identity(&db), identity, "the database was replaced");
    assert!(!base.join("apvm.db.repairing").exists());
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(recorded(&store), (2, 0));
}

#[test]
fn repair_refuses_a_corrupt_database_another_connection_holds() {
    // Resetting it would pull it from under that connection; renaming it
    // could crash that connection's process (shared-memory SIGBUS).
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    let db = base.join("apvm.db");
    let holder = rusqlite::Connection::open(&db).unwrap();
    let _: i64 = holder
        .query_row("SELECT count(*) FROM builds", [], |row| row.get(0))
        .unwrap();
    holder
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new().write(true).open(&db).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(b"damaged header, in place").unwrap();
    }
    let damaged = std::fs::read(&db).unwrap();

    let err = ArtifactStore::repair(&base).unwrap_err();
    assert!(matches!(err, Error::DatabaseInUse { .. }), "{err:?}");
    let copies = std::fs::read_dir(&base)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .count();
    assert_eq!(copies, 0, "a refused repair keeps no copy");
    assert!(std::fs::read(&db).unwrap() == damaged, "nothing changed");
    assert!(!base.join("apvm.db.repairing").exists());

    // Once the other user is gone, repair succeeds.
    drop(holder);
    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert_eq!(report.builds_adopted, 2);
    assert_eq!(recorded(&store), (2, 0));
}

#[test]
fn interrupted_repair_stays_orphaned_until_repaired() {
    // A repair killed after it reset the database: the marker remains, the
    // index holds only part of the builds. Nothing may trust that index —
    // gc would delete the builds it does not list.
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute("DELETE FROM builds WHERE version = '5.6.1'", [])
            .unwrap();
    }
    std::fs::write(base.join("apvm.db.repairing"), b"").unwrap();

    assert_eq!(
        ArtifactStore::inspect(&base).unwrap(),
        StoreState::Orphaned {
            adoptable_builds: 2
        }
    );
    assert!(matches!(
        ArtifactStore::open(&base),
        Err(Error::MissingDatabase { .. })
    ));
    assert!(matches!(ArtifactStore::open_existing(&base), Ok(None)));

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.rebuilt_missing_database);
    assert_eq!(report.builds_adopted, 2);
    assert!(!base.join("apvm.db.repairing").exists());
    assert_eq!(recorded(&store), (2, 0));
}

#[test]
fn a_foreign_sqlite_database_is_never_migrated() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    std::fs::create_dir_all(&base).unwrap();
    let db = base.join("apvm.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('mine');")
            .unwrap();
    }
    let before = std::fs::read(&db).unwrap();
    assert!(matches!(
        ArtifactStore::open(&base),
        Err(Error::ForeignDatabase { .. })
    ));
    assert!(matches!(
        ArtifactStore::open_existing(&base),
        Err(Error::ForeignDatabase { .. })
    ));
    assert!(matches!(
        ArtifactStore::repair(&base),
        Err(Error::ForeignDatabase { .. })
    ));
    assert!(
        std::fs::read(&db).unwrap() == before,
        "the file was written to"
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_database_is_never_followed() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    let elsewhere = root.path().join("elsewhere.db");
    {
        let conn = rusqlite::Connection::open(&elsewhere).unwrap();
        conn.execute_batch("CREATE TABLE t (x);").unwrap();
    }
    let before = std::fs::read(&elsewhere).unwrap();
    remove_database(&base);
    std::os::unix::fs::symlink(&elsewhere, base.join("apvm.db")).unwrap();
    assert!(matches!(
        ArtifactStore::inspect(&base),
        Err(Error::Io { .. })
    ));
    assert!(matches!(
        ArtifactStore::open_existing(&base),
        Err(Error::Io { .. })
    ));
    assert!(matches!(
        ArtifactStore::repair(&base),
        Err(Error::Io { .. })
    ));
    assert!(
        std::fs::read(&elsewhere).unwrap() == before,
        "the target was written to"
    );
}

#[test]
fn blank_database_beside_builds_is_a_lost_database() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    remove_database(&base);
    std::fs::write(base.join("apvm.db"), b"").unwrap();

    assert_eq!(
        ArtifactStore::inspect(&base).unwrap(),
        StoreState::Orphaned {
            adoptable_builds: 2
        }
    );
    assert!(matches!(
        ArtifactStore::open(&base),
        Err(Error::MissingDatabase { .. })
    ));
    // Read-only access finds no store and leaves the blank file untouched.
    assert!(matches!(ArtifactStore::open_existing(&base), Ok(None)));
    assert_eq!(std::fs::metadata(base.join("apvm.db")).unwrap().len(), 0);

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.rebuilt_missing_database);
    assert_eq!(report.builds_adopted, 2);
    assert_eq!(recorded(&store), (2, 0));
}

#[test]
fn blank_database_alone_is_initialized_on_open() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("apvm.db"), b"").unwrap();
    assert_eq!(ArtifactStore::inspect(&base).unwrap(), StoreState::Present);
    let store = ArtifactStore::open(&base).unwrap();
    assert_eq!(recorded(&store), (0, 0));
}

#[test]
fn blank_database_file_with_wal_content_is_present() {
    // A fresh WAL database may hold everything in its WAL.
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    remove_database(&base);
    std::fs::write(base.join("apvm.db"), b"").unwrap();
    std::fs::write(base.join("apvm.db-wal"), b"frames").unwrap();
    assert_eq!(ArtifactStore::inspect(&base).unwrap(), StoreState::Present);
}

// ============================================================================
// Audit of phases 1–3.1: ownership, foreign data, tampered records
// ============================================================================

/// Someone else's directory: release-shaped data, a non-adoptable
/// commit-shaped tree and a stray `apvm.db`, but no `.apvm.lock`.
fn foreign_dir_with_database(root: &Path, database: &[u8]) -> PathBuf {
    let dir = root.join("foreign");
    put(&dir, "mysite/releases/v1.0/notes.txt", "notes");
    put(&dir, "tools/commits/2024/deadbeef/nested/keep.txt", "keep");
    std::fs::write(dir.join("apvm.db"), database).unwrap();
    dir
}

#[test]
fn a_stray_database_never_makes_someone_elses_directory_a_store() {
    // Audit: a blank or garbage `apvm.db` was `Present`, so read-only `info`
    // wrote a schema into it, repair re-indexed the data and gc deleted it.
    let root = tempfile::tempdir().unwrap();
    for (label, database) in [
        ("blank", &b""[..]),
        ("garbage", &b"not a sqlite database"[..]),
    ] {
        let dir = foreign_dir_with_database(&root.path().join(label), database);
        let before = tree(&dir);
        let bytes = std::fs::read(dir.join("apvm.db")).unwrap();
        assert!(
            matches!(
                ArtifactStore::inspect(&dir).unwrap(),
                StoreState::Foreign { ref entry } if entry == "mysite"
            ),
            "{label}"
        );
        for outcome in [
            ArtifactStore::open(&dir).map(|_| ()),
            ArtifactStore::repair(&dir).map(|_| ()),
        ] {
            assert!(
                matches!(outcome, Err(Error::ForeignDirectory { .. })),
                "{label}: {outcome:?}"
            );
        }
        // Read-only access finds no store.
        assert!(
            ArtifactStore::open_existing(&dir).unwrap().is_none(),
            "{label}"
        );
        assert_eq!(tree(&dir), before, "{label}: nothing created or deleted");
        assert_eq!(
            std::fs::read(dir.join("apvm.db")).unwrap(),
            bytes,
            "{label}"
        );
    }
}

#[test]
fn a_refused_repair_leaves_no_lock_file_behind() {
    // Audit: `.apvm.lock` proves a directory is a store; a refused repair
    // created it, so the directory later counted as one.
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    std::fs::create_dir_all(&base).unwrap();
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute_batch("CREATE TABLE notes (body TEXT);")
            .unwrap();
    }
    let before = tree(&base);
    assert!(matches!(
        ArtifactStore::repair(&base),
        Err(Error::ForeignDatabase { .. })
    ));
    assert_eq!(tree(&base), before);
}

#[test]
fn a_foreign_database_at_a_known_schema_version_is_never_written() {
    // Audit: only version-0 databases were refused; this one was switched
    // to WAL (written) by a read-only open, then failed on a missing table.
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    std::fs::create_dir_all(&base).unwrap();
    let db = base.join("apvm.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE notes (body TEXT); PRAGMA user_version = 1;")
            .unwrap();
    }
    let before = std::fs::read(&db).unwrap();
    for outcome in [
        ArtifactStore::open(&base).map(|_| ()),
        ArtifactStore::open_existing(&base).map(|_| ()),
        ArtifactStore::repair(&base).map(|_| ()),
    ] {
        assert!(
            matches!(outcome, Err(Error::ForeignDatabase { .. })),
            "{outcome:?}"
        );
    }
    assert!(
        std::fs::read(&db).unwrap() == before,
        "the file was written"
    );
    assert!(!base.join("apvm.db-wal").exists());
}

#[test]
fn a_store_is_only_created_in_a_vacant_directory() {
    // Audit: a store was created among a user's files; gc later deleted
    // store-shaped data the user put there.
    let root = tempfile::tempdir().unwrap();
    for (label, entry) in [
        ("file", "notes.txt"),
        ("dir", "Desktop/x"),
        ("dotdir", ".ssh/config"),
    ] {
        let dir = root.path().join(label);
        put(&dir, entry, "mine");
        assert_eq!(ArtifactStore::inspect(&dir).unwrap(), StoreState::Empty);
        let before = tree(&dir);
        for outcome in [
            ArtifactStore::open(&dir).map(|_| ()),
            ArtifactStore::repair(&dir).map(|_| ()),
        ] {
            assert!(
                matches!(&outcome, Err(Error::ForeignDirectory { entry, .. })
                    if entry.as_str() == entry_root(entry)),
                "{label}: {outcome:?}"
            );
        }
        assert_eq!(tree(&dir), before, "{label}");
    }

    // A blank `apvm.db` among user files does not make it a store either.
    let blank = root.path().join("blank");
    put(&blank, "notes.txt", "mine");
    std::fs::write(blank.join("apvm.db"), b"").unwrap();
    assert_eq!(ArtifactStore::inspect(&blank).unwrap(), StoreState::Empty);
    assert!(matches!(
        ArtifactStore::open(&blank),
        Err(Error::ForeignDirectory { .. })
    ));
    assert_eq!(std::fs::metadata(blank.join("apvm.db")).unwrap().len(), 0);

    // Operating-system metadata and the store's own files leave it vacant.
    let vacant = root.path().join("vacant");
    for name in [".DS_Store", "Thumbs.db", "desktop.ini", ".apvm.lock"] {
        put(&vacant, name, "");
    }
    ArtifactStore::open(&vacant).unwrap();
    assert!(vacant.join("apvm.db").exists());
}

/// The first component of a relative `entry` path.
fn entry_root(entry: &str) -> &str {
    entry.split('/').next().unwrap_or(entry)
}

#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_listed_is_an_error_not_empty() {
    // Audit: `read_dir` errors were swallowed, so an unlistable store with
    // a lost database read as `Empty` and got a fresh database — whose gc
    // then deleted the builds once the directory was readable again.
    if !permissions_enforced() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    delete_database(&base);
    chmod(&base, 0o333);
    let inspected = ArtifactStore::inspect(&base);
    let opened = ArtifactStore::open(&base).map(|_| ());
    chmod(&base, 0o755);
    assert!(matches!(inspected, Err(Error::Io { .. })), "{inspected:?}");
    assert!(matches!(opened, Err(Error::Io { .. })), "{opened:?}");
    assert!(!base.join("apvm.db").exists());
}

#[cfg(unix)]
#[test]
fn ownership_files_are_never_followed_or_faked_by_links() {
    // Audit: a dangling `.apvm.lock` / repair-marker symlink made apvm
    // create its target outside the store; a symlinked or directory lock
    // file must not prove ownership either.
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();

    let base = closed_store_with_a_build(root.path());
    let store = ArtifactStore::open(&base).unwrap();
    std::fs::remove_file(base.join(".apvm.lock")).unwrap();
    std::os::unix::fs::symlink(outside.join("lock"), base.join(".apvm.lock")).unwrap();
    assert!(matches!(store.gc(), Err(Error::Io { .. })));
    drop(store);
    assert!(
        !outside.join("lock").exists(),
        "the lock target was created"
    );

    // Not a lock file: the store's data reads as someone else's.
    delete_database(&base);
    assert!(matches!(
        ArtifactStore::inspect(&base).unwrap(),
        StoreState::Foreign { .. }
    ));
    std::fs::remove_file(base.join(".apvm.lock")).unwrap();
    std::fs::create_dir(base.join(".apvm.lock")).unwrap();
    assert!(matches!(
        ArtifactStore::inspect(&base).unwrap(),
        StoreState::Foreign { .. }
    ));

    // A marker symlink: the store needs repair, which refuses to follow it.
    let store = closed_store_with_two_builds(&root.path().join("two"));
    std::os::unix::fs::symlink(outside.join("marker"), store.join("apvm.db.repairing")).unwrap();
    assert!(matches!(
        ArtifactStore::inspect(&store).unwrap(),
        StoreState::Orphaned { .. }
    ));
    assert!(matches!(
        ArtifactStore::repair(&store),
        Err(Error::Io { .. })
    ));
    assert!(
        !outside.join("marker").exists(),
        "the marker target was created"
    );
}

#[test]
fn a_repair_marker_without_the_lock_file_proves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let user = user_dir(root.path());
    put(&user, "apvm.db.repairing", "");
    assert!(matches!(
        ArtifactStore::inspect(&user).unwrap(),
        StoreState::Foreign { .. }
    ));
}

#[test]
fn a_marker_repair_cannot_remove_is_refused_before_anything_changes() {
    // Audit: a directory named like the marker made every repair rebuild
    // the index, then fail to remove it, forever.
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    std::fs::create_dir(base.join("apvm.db.repairing")).unwrap();
    let before = std::fs::read(base.join("apvm.db")).unwrap();
    let err = ArtifactStore::repair(&base).map(|_| ()).unwrap_err();
    assert!(err.to_string().contains("not a regular file"), "{err}");
    assert!(std::fs::read(base.join("apvm.db")).unwrap() == before);
}

#[test]
fn repair_adopts_build_output_but_never_os_metadata_files() {
    // Audit: `.DS_Store` was adopted as an artifact and, sorting first,
    // served as the build's file.
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    let build = "wp-rocket/commits/3.17.4/a1b2c3d";
    put(&base, &format!("{build}/wp-rocket.zip"), "zip");
    for junk in [".DS_Store", "._wp-rocket.zip", "Thumbs.db", "desktop.ini"] {
        put(&base, &format!("{build}/{junk}"), "junk");
    }
    std::fs::write(base.join("apvm.db"), b"not a sqlite database").unwrap();
    std::fs::write(base.join(".apvm.lock"), b"").unwrap();

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert_eq!((report.builds_adopted, report.artifacts_adopted), (1, 1));
    let found = store
        .find_by_commit("wp-rocket", "3.17.4", "a1b2c3d")
        .unwrap()
        .unwrap();
    assert_eq!(found.artifact(None).unwrap().filename, "wp-rocket.zip");
}

#[test]
fn tampered_record_paths_never_reach_outside_the_store() {
    // Audit: filenames and directories read back from the database were
    // trusted: an absolute filename made a hit point outside the store, and
    // a store into a redirected directory wrote outside it.
    let (root, store, scratch) = make_store();
    let victim = root.path().join("victim.txt");
    std::fs::write(&victim, b"precious").unwrap();
    let build = store
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"artifact", None)],
        )
        .unwrap()
        .build;
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute(
            "UPDATE build_artifacts SET filename = ?1",
            [victim.to_string_lossy()],
        )
        .unwrap();
    }
    // A miss, never a hit on the victim.
    assert!(
        store
            .find_by_commit("wp-rocket", "3.17.4", COMMIT_A)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.verify(VerifyMode::Checksum).unwrap()[0].problem,
        VerifyProblem::InvalidRecord { .. }
    ));
    let report = store.gc_with(VerifyMode::Checksum).unwrap();
    assert_eq!(report.damaged_artifacts, 1);
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
    let _ = build;

    // A recorded directory that is not store-shaped is never written into.
    let (_root2, store2, scratch2) = make_store();
    store2
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(&scratch2, "a.zip", b"artifact", None)],
        )
        .unwrap();
    {
        let conn = rusqlite::Connection::open(store2.db_path()).unwrap();
        conn.execute("UPDATE builds SET dir_path = 'escape'", [])
            .unwrap();
    }
    let err = store2
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(&scratch2, "new.zip", b"new", None)],
        )
        .unwrap_err();
    assert!(matches!(err, Error::Data { .. }), "{err:?}");
    assert!(!store2.base_dir().join("escape").exists());
}

#[test]
fn a_record_spelled_unlike_the_store_is_invalid_and_gc_stays_consistent() {
    // Audit: a trailing slash made gc delete a live build's directory while
    // keeping its record.
    let (_root, store, scratch) = make_store();
    store
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"artifact", None)],
        )
        .unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute("UPDATE builds SET dir_path = dir_path || '/'", [])
            .unwrap();
    }
    assert!(matches!(
        store.verify(VerifyMode::Size).unwrap()[0].problem,
        VerifyProblem::InvalidRecord { .. }
    ));
    store.gc().unwrap();
    // No record survives without its directory, nor the other way round.
    assert_eq!(recorded(&store), (0, 0));
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
    assert!(
        store.gc().unwrap().orphan_dirs_removed == 0,
        "gc is idempotent"
    );
}

#[test]
fn names_gc_or_windows_reserve_are_refused() {
    let (_root, store, scratch) = make_store();
    let file = |name: &str| [artifact(&scratch, name, b"x", None)];
    // gc sweeps `.apvm-tmp-*` files as crash leftovers.
    assert!(matches!(
        store.store(
            &metadata("wp-rocket", "1.0", COMMIT_A),
            &file(".apvm-tmp-a.zip")
        ),
        Err(Error::InvalidInput { .. })
    ));
    for (project, version) in [
        ("nul", "1.0"),
        ("wp-rocket", "COM1"),
        ("wp-rocket", "lpt1.2"),
    ] {
        assert!(
            matches!(
                store.store(&metadata(project, version, COMMIT_A), &file("a.zip")),
                Err(Error::InvalidInput { .. })
            ),
            "{project} {version}"
        );
    }
}

#[test]
fn a_release_directory_fallback_that_is_taken_is_skipped() {
    // Audit: the tag `v1.0-29e1a996` takes `V1.0`'s fallback name, so
    // storing `V1.0` then `v1.0` failed with "collides".
    let (_root, store, scratch) = make_store();
    for tag in ["v1.0-29e1a996", "V1.0", "v1.0"] {
        store
            .store_release(
                &ReleaseMetadata::new("backwpup", tag),
                &[artifact(&scratch, "a.zip", tag.as_bytes(), None)],
            )
            .unwrap_or_else(|err| panic!("{tag}: {err}"));
    }
    for tag in ["v1.0-29e1a996", "V1.0", "v1.0"] {
        let release = store.find_release("backwpup", tag).unwrap().unwrap();
        assert_eq!(
            std::fs::read(&release.assets[0].path).unwrap(),
            tag.as_bytes()
        );
    }
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn clean_reports_a_directory_it_cannot_inspect_as_such() {
    // Audit: a permission error was reported as "outside the store layout
    // or behind a symlink … remove it by hand".
    if !permissions_enforced() {
        return;
    }
    let (_root, store, scratch) = make_store();
    store
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"artifact", None)],
        )
        .unwrap();
    let commits = store.base_dir().join("wp-rocket/commits");
    chmod(&commits, 0o000);
    let report = store.clean(&CleanOptions::default());
    chmod(&commits, 0o755);
    let report = report.unwrap();
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    assert!(
        report.failures[0].starts_with("cannot inspect wp-rocket/commits/3.17.4/"),
        "{:?}",
        report.failures
    );
    // The orphaned files go with the next gc.
    assert_eq!(store.gc().unwrap().orphan_dirs_removed, 1);
}

#[test]
fn a_handle_opened_before_an_interrupted_repair_never_mutates() {
    // Audit: repair resets in place, so a handle opened before a repair
    // that was killed stayed current, and its gc deleted every build the
    // half-filled index did not list.
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    let holder = ArtifactStore::open(&base).unwrap();
    // What a repair killed between writing its marker and committing leaves.
    std::fs::write(base.join("apvm.db.repairing"), b"").unwrap();
    let before = tree(&base);
    assert!(matches!(
        holder.gc(),
        Err(Error::MissingDatabase {
            adoptable_builds: 2,
            ..
        })
    ));
    assert!(matches!(
        holder.clean(&CleanOptions::default()),
        Err(Error::MissingDatabase { .. })
    ));
    assert_eq!(tree(&base), before, "nothing deleted");
    drop(holder);
    let (_, report) = ArtifactStore::repair(&base).unwrap();
    assert_eq!(report.builds_adopted, 2);
}

/// Change one byte of the `idx_builds_project` index in place, after
/// moving the database's content out of its WAL: the index then disagrees
/// with its table, which only the full integrity check notices.
fn damage_the_project_index(db: &Path) {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let root_page: i64 = conn
        .query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = 'idx_builds_project'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    drop(conn);
    let mut bytes = std::fs::read(db).unwrap();
    let start = usize::try_from((root_page - 1) * page_size).unwrap();
    let end = start + usize::try_from(page_size).unwrap();
    let at = bytes[start..end]
        .windows(9)
        .position(|window| window == b"wp-rocket")
        .expect("the index page holds the project key");
    bytes[start + at] = b'x';
    std::fs::write(db, bytes).unwrap();
}

#[test]
fn repair_rebuilds_a_database_only_the_full_integrity_check_finds_damaged() {
    // Audit: a damaged index passes the quick check of every open, so
    // repair said "healthy" while writes failed as corrupt — and the
    // documented "corrupt → repair → retry" recipe never converged.
    let (_root, store, scratch) = make_store();
    store
        .store(
            &metadata("wp-rocket", "3.17.4", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"artifact", None)],
        )
        .unwrap();
    let base = store.base_dir().to_path_buf();
    drop(store);
    damage_the_project_index(&base.join("apvm.db"));
    let store = ArtifactStore::open(&base).expect("the quick check passes");
    assert!(matches!(
        store.integrity_check(),
        Err(Error::DatabaseCorrupted { .. })
    ));
    drop(store);

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.quarantined_database.is_some(), "it was repaired");
    assert_eq!(report.builds_adopted, 1);
    store.integrity_check().unwrap();
    assert_eq!(recorded(&store), (1, 0));
    drop(store);
    let (_, again) = ArtifactStore::repair(&base).unwrap();
    assert!(again.quarantined_database.is_none(), "now healthy");
}

#[test]
fn repair_rebuilds_a_database_with_text_that_is_not_utf8() {
    // Audit: a bit flip in a text column failed every read with "invalid
    // utf-8" — repair included, which did not count it as damage.
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_two_builds(root.path());
    {
        let conn = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        conn.execute(
            "UPDATE builds SET version = CAST(x'35c32e36' AS TEXT) WHERE version = '5.6.0'",
            [],
        )
        .unwrap();
    }
    let store = ArtifactStore::open(&base).unwrap();
    let err = store.verify(VerifyMode::Size).map(|_| ()).unwrap_err();
    assert!(err.is_corruption(), "{err:?}");
    drop(store);

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert!(report.quarantined_database.is_some());
    assert_eq!(report.builds_adopted, 2);
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
}

#[test]
fn repair_adopts_exactly_the_build_directories_gc_keeps() {
    // Audit: repair skipped the `{7 hex}-{8 hex}` directories the store
    // creates (gc then deleted them) and adopted upper-case hex ones (which
    // gc and clean refuse to touch).
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    put(
        &base,
        "wp-rocket/commits/3.0-beta/a1b2c3d-0f1e2d3c/a.zip",
        "zip",
    );
    put(&base, "wp-rocket/commits/3.0-beta/A1B2C3E/b.zip", "zip");
    std::fs::write(base.join("apvm.db"), b"not a sqlite database").unwrap();
    std::fs::write(base.join(".apvm.lock"), b"").unwrap();

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert_eq!(report.builds_adopted, 1);
    assert_eq!(report.entries_skipped, 1, "the upper-case directory");
    let found = store
        .find_by_commit("wp-rocket", "3.0-beta", "a1b2c3d")
        .unwrap()
        .expect("the disambiguated build is served");
    assert!(found.dir.ends_with("a1b2c3d-0f1e2d3c"));
    assert_eq!(store.gc().unwrap().orphan_dirs_removed, 0);
    assert!(found.dir.join("a.zip").exists());
}

// ============================================================================
// Releases: health, gc reconciliation, case variants
// ============================================================================

#[test]
fn a_release_with_a_missing_asset_is_a_miss_until_restored() {
    let (_root, store, scratch) = make_store();
    let assets = [
        artifact(&scratch, "a.zip", b"asset-a", None),
        artifact(&scratch, "b.zip", b"asset-b", None),
    ];
    let meta = ReleaseMetadata::new("backwpup", "v5.3.2");
    let stored = store.store_release(&meta, &assets).unwrap().release;
    std::fs::remove_file(stored.dir.join("b.zip")).unwrap();
    let used_before = store.list_releases("backwpup").unwrap()[0].last_used_at;

    // One missing asset makes the whole release a miss, so the caller
    // re-downloads instead of delivering a partial release...
    assert!(store.find_release("backwpup", "v5.3.2").unwrap().is_none());
    assert!(!store.has_release("backwpup", "v5.3.2").unwrap());
    // ...while the inventory still lists it, and the miss is not usage.
    let listed = store.list_releases("backwpup").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].last_used_at, used_before);

    // Re-storing heals: only the missing asset is copied again.
    let healed = store.store_release(&meta, &assets).unwrap();
    assert_eq!(healed.newly_stored, ["b.zip"]);
    assert_eq!(healed.reused, ["a.zip"]);
    assert!(store.find_release("backwpup", "v5.3.2").unwrap().is_some());
}

#[test]
fn gc_drops_a_release_whose_directory_vanished() {
    let (_root, store, scratch) = make_store();
    let release = store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.2"),
            &[artifact(&scratch, "r.zip", b"asset", None)],
        )
        .unwrap()
        .release;
    std::fs::remove_dir_all(&release.dir).unwrap();

    let report = store.gc().unwrap();
    assert_eq!((report.stale_release_rows, report.stale_build_rows), (1, 0));
    assert!(store.list_releases("backwpup").unwrap().is_empty());
    assert!(store.list_projects().unwrap().is_empty());
    // Idempotent: nothing left to reconcile.
    assert_eq!(store.gc().unwrap().stale_release_rows, 0);
}

#[test]
fn restoring_a_release_asset_in_another_case_replaces_its_record() {
    // Release counterpart of the build audit P6: on a case-insensitive
    // filesystem `asset.zip` and `Asset.zip` are one file, so keeping both
    // records would leave one pointing at it with a stale size and hash.
    let (_root, store, scratch) = make_store();
    let meta = ReleaseMetadata::new("backwpup", "v5.3.2");
    store
        .store_release(&meta, &[artifact(&scratch, "asset.zip", b"first", None)])
        .unwrap();
    let second = store
        .store_release(
            &meta,
            &[artifact(&scratch, "Asset.zip", b"second-longer", None)],
        )
        .unwrap();
    let names: Vec<&str> = second
        .release
        .assets
        .iter()
        .map(|a| a.filename.as_str())
        .collect();
    assert_eq!(names, ["Asset.zip"]);
    assert!(store.verify(VerifyMode::Checksum).unwrap().is_empty());
    assert!(store.find_release("backwpup", "v5.3.2").unwrap().is_some());
}

// ============================================================================
// Unreadable rows degrade to misses; repair skips what it cannot adopt
// ============================================================================

#[test]
fn unreadable_rows_are_misses_and_left_out_of_listings() {
    // A row the store cannot represent (here: a directory it never writes)
    // must turn a cache decision into a miss — so the caller rebuilds or
    // re-downloads — and be skipped by listings, never fail them.
    let (_root, store, scratch) = make_store();
    store
        .store(
            &metadata("backwpup", "5.6.0", COMMIT_A),
            &[artifact(&scratch, "a.zip", b"artifact", None)],
        )
        .unwrap();
    store
        .store_release(
            &ReleaseMetadata::new("backwpup", "v5.3.2"),
            &[artifact(&scratch, "r.zip", b"asset", None)],
        )
        .unwrap();
    {
        let conn = rusqlite::Connection::open(store.db_path()).unwrap();
        conn.execute("UPDATE builds SET dir_path = 'escape'", [])
            .unwrap();
        conn.execute("UPDATE releases SET dir_path = 'escape'", [])
            .unwrap();
    }

    let request = LookupRequest::new("backwpup", LookupKey::Commit(COMMIT_A)).version("5.6.0");
    let result = store.lookup_build(&request).unwrap();
    assert!(
        matches!(result, LookupResult::Miss(MissReason::Incomplete)),
        "{result:?}"
    );
    assert!(result.hit().is_none());
    assert!(
        store
            .find_by_commit("backwpup", "5.6.0", COMMIT_A)
            .unwrap()
            .is_none()
    );
    assert!(store.list_builds(None, None).unwrap().is_empty());
    assert!(store.list_releases("backwpup").unwrap().is_empty());
}

#[test]
fn repair_skips_build_directories_with_nothing_adoptable() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    let adoptable = "wp-rocket/commits/3.17.4/a1b2c3d/a.zip";
    // Only OS metadata: adopting it would create a build with no artifact.
    let junk_only = "wp-rocket/commits/3.17.5/b2c3d4e/.DS_Store";
    // Not a version the store could have written (no digit).
    let bad_version = "wp-rocket/commits/beta/c3d4e5f/c.zip";
    for rel in [adoptable, junk_only, bad_version] {
        put(&base, rel, "zip");
    }
    std::fs::write(base.join("apvm.db"), b"not a sqlite database").unwrap();
    std::fs::write(base.join(".apvm.lock"), b"").unwrap();

    let (store, report) = ArtifactStore::repair(&base).unwrap();
    assert_eq!((report.builds_adopted, report.artifacts_adopted), (1, 1));
    assert_eq!(report.entries_skipped, 2, "{report:?}");
    assert_eq!(store.list_builds(None, None).unwrap().len(), 1);
    // Repair never deletes what it skips.
    for rel in [junk_only, bad_version] {
        assert!(base.join(rel).exists(), "{rel}");
    }
}

#[cfg(unix)]
#[test]
fn repair_never_adopts_part_of_a_build_it_cannot_fully_read() {
    // Adopting only the readable files would index a build that is
    // silently missing an artifact.
    if !permissions_enforced() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("store");
    let build = "wp-rocket/commits/3.17.4/a1b2c3d";
    put(&base, &format!("{build}/a.zip"), "readable");
    put(&base, &format!("{build}/b.zip"), "unreadable");
    let locked = base.join(build).join("b.zip");
    chmod(&locked, 0o000);
    std::fs::write(base.join("apvm.db"), b"not a sqlite database").unwrap();
    std::fs::write(base.join(".apvm.lock"), b"").unwrap();

    let outcome = ArtifactStore::repair(&base);
    chmod(&locked, 0o644);
    let (store, report) = outcome.unwrap();
    assert_eq!(report.builds_adopted, 0);
    assert_eq!(report.entries_skipped, 1);
    assert!(
        store
            .find_by_commit("wp-rocket", "3.17.4", "a1b2c3d")
            .unwrap()
            .is_none()
    );
    assert!(base.join(build).join("a.zip").exists());
    assert!(locked.exists());
}

// ============================================================================
// Stored times: range and rounding
// ============================================================================

#[test]
fn a_stored_time_out_of_range_is_corrupt_metadata_that_names_the_value() {
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    rusqlite::Connection::open(base.join("apvm.db"))
        .unwrap()
        .execute("UPDATE builds SET built_at_ms = ?1", [i64::MAX])
        .unwrap();

    let err = ArtifactStore::open(&base).unwrap().usage().unwrap_err();
    assert!(matches!(err, Error::Data { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("stored timestamp 9223372036854775807ms is out of range"),
        "{text}"
    );
}

/// Set the modification time of the directory `dir`. `false` when the file
/// system cannot keep `time` exactly, so there is nothing to test on it;
/// those of Linux must, so the test never skips itself there.
#[cfg(unix)]
fn set_dir_modified(dir: &Path, time: std::time::SystemTime) -> bool {
    let handle = std::fs::File::open(dir).unwrap();
    let set = handle.set_modified(time);
    let kept = set.is_ok() && handle.metadata().unwrap().modified().unwrap() == time;
    assert!(kept || !cfg!(target_os = "linux"), "{time:?}: {set:?}");
    if !kept {
        eprintln!("skipped: the file system cannot keep {time:?}");
    }
    kept
}

#[cfg(unix)]
#[test]
fn repair_rounds_the_time_of_a_build_directory_down_to_the_millisecond() {
    use std::time::{Duration, UNIX_EPOCH};
    let times = [
        // Not to the nearest millisecond...
        (
            UNIX_EPOCH + Duration::new(1_791_541_351, 123_999_999),
            1_791_541_351_123_i64,
        ),
        // ...and, before 1970, not towards zero: -1.0005 s.
        (UNIX_EPOCH - Duration::new(1, 500_000), -1001),
    ];
    for (modified, expected_ms) in times {
        let root = tempfile::tempdir().unwrap();
        let base = closed_store_with_a_build(root.path());
        delete_database(&base);
        if !set_dir_modified(&base.join("backwpup/commits/5.6.0/a1b2c3d"), modified) {
            continue;
        }

        let (store, report) = ArtifactStore::repair(&base).unwrap();
        assert_eq!(report.builds_adopted, 1);
        let built_at_ms: i64 = rusqlite::Connection::open(store.db_path())
            .unwrap()
            .query_row("SELECT built_at_ms FROM builds", [], |row| row.get(0))
            .unwrap();
        assert_eq!(built_at_ms, expected_ms, "{modified:?}");
    }
}

#[test]
fn the_copy_of_a_corrupt_database_is_named_after_the_time_in_milliseconds() {
    /// The current time in Unix milliseconds.
    fn now_ms() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    }
    let root = tempfile::tempdir().unwrap();
    let base = closed_store_with_a_build(root.path());
    delete_database(&base);
    std::fs::write(base.join("apvm.db"), b"garbage, not a database").unwrap();

    let before = now_ms();
    let (_store, report) = ArtifactStore::repair(&base).unwrap();
    let after = now_ms();

    let copy = report.quarantined_database.expect("copy kept");
    assert_eq!(copy.parent(), Some(base.as_path()));
    let name = copy.file_name().unwrap().to_str().unwrap();
    let stamp = name
        .strip_prefix("apvm.db.corrupt-")
        .and_then(|stamp| stamp.parse::<u128>().ok())
        .unwrap_or_else(|| panic!("no plain number after the prefix: {name}"));
    assert!((before..=after).contains(&stamp), "{before} {name} {after}");
}

//! Tests of the parts that the public API does not show: names, the pure
//! decisions, the lock directory, and a cache that changes during a claim.
//! What callers see is tested in `tests/build_locks.rs`.

use std::sync::Barrier;

use super::*;
use crate::types::{BuildMetadata, BuildSource, SourceArtifact};

const COMMIT: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

/// The key of the build all tests here use.
fn key() -> BuildKey<'static> {
    BuildKey::new("backwpup", "5.6.0", COMMIT).unwrap()
}

/// Variant ids from their names.
fn variants(names: &[&str]) -> Vec<Option<String>> {
    names.iter().map(|name| Some(name.to_string())).collect()
}

/// A store with an empty cache, in its own temp directory.
fn empty_store() -> (tempfile::TempDir, ArtifactStore) {
    let root = tempfile::tempdir().unwrap();
    let store = ArtifactStore::open(root.path().join("store")).unwrap();
    (root, store)
}

/// Cache the variant `name` of [`key`]'s build, from a source file in `dir`.
fn cache_variant(store: &ArtifactStore, dir: &Path, name: &str) {
    let path = dir.join(name);
    fs::write(&path, name).unwrap();
    let source = BuildSource::Branch("develop".to_string());
    let metadata = BuildMetadata::new("backwpup", "5.6.0", source, COMMIT, "develop".to_string());
    let artifact = SourceArtifact {
        variant_id: Some(name.to_string()),
        path,
        target_name: format!("{name}.zip"),
    };
    store.store(&metadata, &[artifact]).unwrap();
}

/// The variants whose locks a claim holds; `None` unless it is `Mine`.
fn held_by(claim: &BuildClaim) -> Option<Vec<Option<String>>> {
    match claim {
        BuildClaim::Mine(locks) => Some(locks.held.iter().map(|l| l.variant.clone()).collect()),
        _ => None,
    }
}

#[test]
fn lock_names_are_the_same_in_every_version_of_apvm() {
    // Computed outside Rust. A change here means that two versions of apvm
    // no longer see each other's locks.
    let key = key();
    assert_eq!(
        key.lock_name(Some("free")),
        "cbf104b4068cce5bef4946b59d9ded1a.lock"
    );
    assert_eq!(key.lock_name(None), "2e18f9fe617304178078482812d7e982.lock");
    assert_eq!(key.gate_name(), "dc32dd61f0b4ebc822ece3519fce03a5.lock");
}

#[test]
fn different_builds_have_different_lock_names() {
    let commit64 = "a".repeat(64);
    let of = |project, version, commit| BuildKey::new(project, version, commit).unwrap();
    let names = [
        key().lock_name(None),
        key().lock_name(Some("")),
        key().lock_name(Some("gate")),
        key().lock_name(Some("pro-en")),
        key().gate_name(),
        of("backwpup5", "6.0", COMMIT).lock_name(None),
        of("backwpup", "5.6.01", COMMIT).lock_name(None),
        of("backwpup", "5.6.0", &commit64).lock_name(None),
    ];
    let distinct: std::collections::BTreeSet<_> = names.iter().collect();
    assert_eq!(distinct.len(), names.len());
    // Parts are separated, not just joined.
    assert_ne!(lock_file_name(["ab", "c"]), lock_file_name(["a", "bc"]));
    assert_ne!(lock_file_name(["a", ""]), lock_file_name(["a"]));
}

#[test]
fn a_key_takes_only_what_the_store_does_and_a_full_commit() {
    let upper = BuildKey::new("backwpup", "5.6.0", &COMMIT.to_uppercase()).unwrap();
    assert_eq!(upper, key());
    for (project, version, commit) in [
        ("../x", "5.6.0", COMMIT),
        ("backwpup", "../5", COMMIT),
        ("backwpup", "5.6.0", "a1b2c3d"),
        ("backwpup", "5.6.0", &COMMIT[..39]),
        ("backwpup", "5.6.0", &format!("{COMMIT}a")),
        ("backwpup", "5.6.0", &"g".repeat(40)),
    ] {
        let refused = BuildKey::new(project, version, commit);
        assert!(
            matches!(refused, Err(Error::InvalidInput { .. })),
            "{refused:?}"
        );
    }
}

#[test]
fn a_stored_build_is_judged_file_by_file() {
    let file = |variant: &str, intact| (Some(variant.to_string()), intact);
    let missing = |names: &[&str]| Stored::Missing(variants(names));
    let wanted = variants(&["free", "pro"]);
    for (files, expected) in [
        (vec![], missing(&["free", "pro"])),
        (vec![file("free", true), file("pro", true)], Stored::Served),
        (vec![file("free", true)], missing(&["pro"])),
        (
            vec![file("free", false), file("pro", true)],
            missing(&["free"]),
        ),
        // One intact file of several does not make a variant.
        (
            vec![file("free", true), file("free", false), file("pro", true)],
            missing(&["free"]),
        ),
        // Files of other variants matter only when they are damaged.
        (
            vec![file("free", true), file("pro", true), file("de", true)],
            Stored::Served,
        ),
        (
            vec![file("free", true), file("pro", true), file("de", false)],
            Stored::Damaged,
        ),
        (vec![file("de", false)], Stored::Damaged),
        (vec![(None, false)], Stored::Damaged),
    ] {
        assert_eq!(judge(&files, &wanted), expected, "{files:?}");
    }
    assert_eq!(judge(&[(None, true)], &[None]), Stored::Served);
}

#[test]
fn only_a_changed_time_of_a_shared_lock_means_a_new_holder() {
    let at = |secs| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
    let busy = |locks: &[(&str, Option<SystemTime>)]| {
        BusyBuilds::new(locks.iter().map(|(n, t)| (n.to_string(), *t)).collect())
    };
    let first = busy(&[("a", at(1)), ("b", at(2))]);
    assert_eq!(first, busy(&[("b", at(2)), ("a", at(1))]));
    for (later, replaced) in [
        (first.clone(), false),
        (busy(&[("b", at(2))]), false),
        (busy(&[("a", at(1)), ("b", at(2)), ("c", at(3))]), false),
        (busy(&[("c", at(3))]), false),
        (busy(&[("a", at(1)), ("b", at(5))]), true),
        // Clocks do not matter: an earlier time is a change too.
        (busy(&[("a", at(0))]), true),
    ] {
        assert_eq!(later.has_new_holder_since(&first), replaced, "{later:?}");
    }
}

#[test]
fn a_build_stored_during_the_claim_is_cached_and_its_lock_freed() {
    let (root, store) = empty_store();
    let wanted = variants(&["free"]);
    let claim = store
        .claim_build_with(&key(), &wanted, &mut || {
            cache_variant(&store, root.path(), "free");
        })
        .unwrap();
    assert!(matches!(claim, BuildClaim::Cached), "{claim:?}");

    // Nobody holds the lock, although the claim took it.
    store.clear_all().unwrap();
    let again = store.claim_build(&key(), &wanted).unwrap();
    assert_eq!(held_by(&again), Some(wanted));
}

#[test]
fn a_variant_stored_during_the_claim_leaves_only_the_others_locked() {
    let (root, store) = empty_store();
    let both = variants(&["free", "pro"]);
    let claim = store
        .claim_build_with(&key(), &both, &mut || {
            cache_variant(&store, root.path(), "free");
        })
        .unwrap();
    assert_eq!(held_by(&claim), Some(variants(&["pro"])));
    store.clear_all().unwrap();
    let free = store.claim_build(&key(), &variants(&["free"])).unwrap();
    assert!(held_by(&free).is_some(), "{free:?}");
}

#[test]
fn a_claim_left_without_a_lock_is_busy_not_mine() {
    // `pro` is being built by someone else; `free`, the only one this claim
    // could lock, is stored meanwhile.
    let (root, store) = empty_store();
    let other = store.claim_build(&key(), &variants(&["pro"])).unwrap();
    let claim = store
        .claim_build_with(&key(), &variants(&["free", "pro"]), &mut || {
            cache_variant(&store, root.path(), "free");
        })
        .unwrap();
    assert!(matches!(claim, BuildClaim::Busy(_)), "{claim:?}");
    drop(other);
}

#[test]
fn a_variant_removed_during_the_claim_is_locked_too() {
    let (root, store) = empty_store();
    cache_variant(&store, root.path(), "free");
    let both = variants(&["free", "pro"]);
    let claim = store
        .claim_build_with(&key(), &both, &mut || {
            store.clear_all().unwrap();
        })
        .unwrap();
    assert_eq!(held_by(&claim), Some(variants(&["pro", "free"])));
}

#[test]
fn damage_that_shows_up_during_the_claim_frees_its_locks() {
    let (root, store) = empty_store();
    cache_variant(&store, root.path(), "free");
    let stored = store.find_by_commit("backwpup", "5.6.0", COMMIT).unwrap();
    let file = stored.unwrap().artifacts[0].path.clone();
    let wanted = variants(&["pro"]);
    let claim = store
        .claim_build_with(&key(), &wanted, &mut || {
            fs::write(&file, "resized by someone").unwrap();
        })
        .unwrap();
    assert!(matches!(claim, BuildClaim::Unusable), "{claim:?}");
    store.clear_all().unwrap();
    let again = store.claim_build(&key(), &wanted).unwrap();
    assert_eq!(held_by(&again), Some(wanted));
}

#[test]
fn a_claim_that_fails_halfway_frees_what_it_took() {
    let (_root, store) = empty_store();
    let dir = LockDir::open(store.base_dir()).unwrap();
    // A directory in the place of the second lock file.
    let blocked = dir.path.join(key().lock_name(Some("pro")));
    fs::create_dir(blocked).unwrap();
    let failed = store.claim_build(&key(), &variants(&["free", "pro"]));
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    for name in [key().lock_name(Some("free")), key().gate_name()] {
        assert!(matches!(dir.try_lock(&name).unwrap(), Try::Locked(_)));
    }
}

#[test]
fn a_claim_keeps_the_gate_until_it_is_decided() {
    let (_root, store) = empty_store();
    let dir = LockDir::open(store.base_dir()).unwrap();
    let gate = || dir.try_lock(&key().gate_name()).unwrap();
    // For one variant too: others must not see its lock before its new time.
    for wanted in [variants(&["free"]), variants(&["free", "pro"])] {
        let mut rounds = 0;
        let claim = store
            .claim_build_with(&key(), &wanted, &mut || {
                rounds += 1;
                assert!(matches!(gate(), Try::Busy(_)), "{wanted:?}");
            })
            .unwrap();
        assert_eq!(rounds, 1);
        // Decided: the locks stay, the gate is open.
        assert_eq!(held_by(&claim), Some(wanted));
        assert!(matches!(gate(), Try::Locked(_)));
    }
}

#[test]
fn a_gate_that_stays_busy_is_given_up() {
    let (_root, store) = empty_store();
    let dir = LockDir::open(store.base_dir()).unwrap();
    let name = key().gate_name();
    let held = dir.enter(&name, Duration::ZERO).unwrap();
    assert!(held.is_some());
    assert!(dir.enter(&name, Duration::ZERO).unwrap().is_none());
    // A claim waits for it, then goes on without. The upper bound is what
    // core allows a claim to take; far more than needed on a slow machine.
    let wanted = variants(&["free", "pro"]);
    let start = Instant::now();
    let claim = store.claim_build(&key(), &wanted).unwrap();
    let waited = start.elapsed();
    assert_eq!(held_by(&claim), Some(wanted));
    assert!(waited >= GATE_PATIENCE, "{waited:?}");
    assert!(waited < Duration::from_secs(10), "{waited:?}");
}

#[test]
fn the_lock_directory_can_be_created_by_many_at_once() {
    let root = tempfile::tempdir().unwrap();
    let start = Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                start.wait();
                // Not `LockDir::open`: its look before would hide the race.
                create_private_dir(&root.path().join(paths::BUILD_LOCKS_DIR)).unwrap();
            });
        }
    });
    LockDir::open(root.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn the_lock_directory_is_private_and_an_existing_one_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let dir = LockDir::open(root.path()).unwrap().path;
    let mode = || fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(), 0o700);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
    LockDir::open(root.path()).unwrap();
    assert_eq!(mode(), 0o750);
}

#[test]
fn the_age_of_a_lock_file_is_judged_under_its_lock() {
    // What gc meets when a build used the file after gc first looked at it.
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let file = fs::File::create(&path).unwrap();
    remove_if_unused(&path).unwrap();
    assert!(path.exists());
    file.try_lock().expect("gc freed the lock");
    file.unlock().unwrap();

    file.set_modified(SystemTime::now() - UNUSED_AGE).unwrap();
    remove_if_unused(&path).unwrap();
    drop(file);
    assert!(!path.exists());
}

#[test]
fn gc_never_creates_a_lock_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    let gone = remove_if_unused(&path).unwrap_err();
    assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    assert!(!path.exists());
}

#[test]
fn gc_does_not_open_a_young_lock_file() {
    // Opening it means locking it, and a claim would find it busy.
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(key().lock_name(None));
    let file = fs::File::create(&path).unwrap();
    assert!(!looks_unused(&path));
    file.set_modified(SystemTime::now() - UNUSED_AGE).unwrap();
    assert!(looks_unused(&path));
}

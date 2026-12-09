//! On-disk compatibility: stores written by an older apvm must keep working.
//!
//! `tests/fixtures/store-rusqlite-0.40/` holds two real stores written by
//! apvm-storage on rusqlite 0.40.2 / libsqlite3-sys 0.38.2 (bundled SQLite
//! 3.53.2, recorded in each `apvm.db` header), each with the same content:
//!
//! - `backwpup` 5.6.0 @ `a1b2c3d…`: variants `free` + `pro-en`, linked to
//!   branch `develop` and PR #123, built 2026-11-01T12:00:00Z;
//! - `wp-rocket` 3.18.1 @ `0123456…`: one unvariant artifact, commit source;
//! - release `imagify` `v2.2.6`: one asset, version `2.2.6`, published
//!   2026-11-01T12:00:00Z, targeting `main`.
//!
//! `clean/` was closed normally (everything checkpointed into `apvm.db`);
//! `crashed/` was copied while its connection was still open, so nearly all
//! of its data sits in an uncheckpointed `apvm.db-wal` (no `-shm`), as after
//! a crash or power loss. Each test opens a temp copy so the committed
//! fixtures are never modified.

use std::path::{Path, PathBuf};

use apvm_storage::{
    ArtifactStore, BuildMetadata, BuildSource, SourceArtifact, StoredBuild, VerifyMode,
};
use chrono::{DateTime, TimeZone, Utc};

/// Full commit of the fixture's `backwpup` build.
const BACKWPUP_COMMIT: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

/// The fixed `built_at` / `published_at` every fixture record carries.
fn fixture_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0)
        .single()
        .expect("valid fixture timestamp")
}

/// Absolute path of the committed fixture store `name` (`clean`/`crashed`).
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/store-rusqlite-0.40")
        .join(name)
}

/// Recursively copy `from` into the new directory `to`.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create copy dir");
    for entry in std::fs::read_dir(from).expect("read fixture dir") {
        let entry = entry.expect("fixture entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("entry type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

/// `SQLITE_VERSION_NUMBER` of SQLite 3.53.2, bundled by libsqlite3-sys
/// 0.38.2 (rusqlite 0.40.2): the old writer the fixtures must come from.
const OLD_WRITER: u32 = 3_053_002;

/// WAL file header length; each frame then has a 24-byte header + a page.
const WAL_HEADER_LEN: usize = 32;

/// WAL frame header length (page number, commit size, salts, checksums).
const WAL_FRAME_HEADER_LEN: usize = 24;

/// The "SQLite version that last wrote this file" stamp a database page 1
/// carries at bytes 96..100 (big-endian); `None` if `page1` is too short.
fn writer_stamp(page1: &[u8]) -> Option<u32> {
    let bytes: [u8; 4] = page1.get(96..100)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// Big-endian `u32` at `offset` of `bytes`; `None` if out of range.
fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

/// Every page-1 image in the WAL file `wal`, oldest first (a reader uses
/// the newest committed one). Stops at the first incomplete frame.
fn wal_page1_images(wal: &[u8]) -> Vec<&[u8]> {
    let Some(page_size) = be_u32(wal, 8).and_then(|size| usize::try_from(size).ok()) else {
        return Vec::new();
    };
    let frame_len = WAL_FRAME_HEADER_LEN + page_size;
    let frames = wal.get(WAL_HEADER_LEN..).unwrap_or_default();
    frames
        .chunks_exact(frame_len)
        .filter(|frame| be_u32(frame, 0) == Some(1))
        .map(|frame| &frame[WAL_FRAME_HEADER_LEN..])
        .collect()
}

/// Assert committed fixture `dir` was written by [`OLD_WRITER`]: the
/// `apvm.db` header and, when a `-wal` exists, every page-1 image in it
/// (the live header a reader sees). Guards against a regenerated fixture
/// silently testing the new code against itself.
fn assert_written_by_old_sqlite(dir: &Path) {
    let db = std::fs::read(dir.join("apvm.db")).expect("read fixture db");
    assert_eq!(writer_stamp(&db), Some(OLD_WRITER), "apvm.db writer");
    let Ok(wal) = std::fs::read(dir.join("apvm.db-wal")) else {
        return;
    };
    let pages = wal_page1_images(&wal);
    assert!(!pages.is_empty(), "fixture WAL carries page 1");
    for page in pages {
        assert_eq!(writer_stamp(page), Some(OLD_WRITER), "WAL page 1 writer");
    }
}

/// A temp copy of fixture `name` (checked to come from [`OLD_WRITER`]);
/// returns the guard and the store dir.
fn copy_of(name: &str) -> (tempfile::TempDir, PathBuf) {
    assert_written_by_old_sqlite(&fixture(name));
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("store");
    copy_dir(&fixture(name), &dir);
    (root, dir)
}

/// Open an existing store, failing the test if it is missing or refused.
fn open(dir: &Path) -> ArtifactStore {
    ArtifactStore::open_existing(dir)
        .expect("old store opens without error")
        .expect("old store is found")
}

/// Assert the fixture's `backwpup` build reads back intact.
fn assert_backwpup(build: &StoredBuild) {
    assert_eq!(build.commit, BACKWPUP_COMMIT);
    assert_eq!(build.built_at, fixture_time());
    let mut variants: Vec<_> = build
        .artifacts
        .iter()
        .map(|a| (a.variant_id.as_deref(), a.filename.as_str(), a.size_bytes))
        .collect();
    variants.sort_unstable();
    assert_eq!(
        variants,
        vec![
            (Some("free"), "backwpup-free-5.6.0.zip", 10),
            (Some("pro-en"), "backwpup-pro-en-5.6.0.zip", 13),
        ]
    );
    let mut sources: Vec<_> = build.sources.iter().map(|s| s.source.to_string()).collect();
    sources.sort_unstable();
    let mut expected = vec![
        BuildSource::Branch("develop".into()).to_string(),
        BuildSource::PullRequest(123).to_string(),
    ];
    expected.sort_unstable();
    assert_eq!(sources, expected);
}

/// Every read path a cache hit uses returns the old store's records.
fn assert_old_data_reads(store: &ArtifactStore) {
    store
        .integrity_check()
        .expect("old database passes integrity_check");
    let build = store
        .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
        .expect("lookup succeeds")
        .expect("old build is a cache hit");
    assert_backwpup(&build);

    let rocket = store
        .find_by_source("wp-rocket", &BuildSource::Commit("0123456".into()))
        .expect("source lookup succeeds");
    assert_eq!(rocket.len(), 1);
    assert_eq!(rocket[0].artifacts[0].variant_id, None);
    assert_eq!(rocket[0].artifacts[0].size_bytes, 12);

    let release = store
        .find_release("imagify", "v2.2.6")
        .expect("release lookup succeeds")
        .expect("old release is a cache hit");
    assert_eq!(release.version.as_deref(), Some("2.2.6"));
    assert_eq!(release.published_at, Some(fixture_time()));
    assert_eq!(release.target_commitish.as_deref(), Some("main"));
    assert!(!release.prerelease && !release.draft);

    let issues = store.verify(VerifyMode::Checksum).expect("verify runs");
    assert!(issues.is_empty(), "old artifacts verify clean: {issues:?}");
}

/// The old store accepts a new build and keeps everything across a reopen.
fn assert_writable_and_durable(dir: &Path) {
    let store = open(dir);
    let source = dir
        .parent()
        .expect("store dir has a parent")
        .join("new.zip");
    std::fs::write(&source, b"new-bytes").expect("write source");
    let meta = BuildMetadata::new(
        "imagify",
        "2.3.0",
        BuildSource::Tag("v2.3.0".into()),
        "fedcba9876543210fedcba9876543210fedcba98",
        None,
    );
    let artifact = SourceArtifact {
        variant_id: None,
        path: source,
        target_name: "imagify-2.3.0.zip".into(),
    };
    store.store(&meta, &[artifact]).expect("store into old db");
    drop(store);

    let reopened = open(dir);
    assert_old_data_reads(&reopened);
    let added = reopened
        .find_by_commit("imagify", "2.3.0", "fedcba9")
        .expect("lookup succeeds");
    assert!(added.is_some(), "new build survives a reopen");
}

#[test]
fn writer_stamp_reads_the_big_endian_version_at_offset_96() {
    let mut page = vec![0_u8; 100];
    page[96..100].copy_from_slice(&OLD_WRITER.to_be_bytes());
    assert_eq!(writer_stamp(&page), Some(OLD_WRITER));
    assert_eq!(writer_stamp(&page[..99]), None, "truncated header");
}

#[test]
fn wal_page1_images_keeps_only_complete_page1_frames() {
    let page_size = 128_usize;
    let mut wal = vec![0_u8; WAL_HEADER_LEN];
    wal[8..12].copy_from_slice(&u32::try_from(page_size).expect("small").to_be_bytes());
    for (number, fill) in [(1_u32, 0xA1_u8), (2, 0xB2), (1, 0xC3)] {
        let mut frame = vec![0_u8; WAL_FRAME_HEADER_LEN];
        frame[0..4].copy_from_slice(&number.to_be_bytes());
        wal.extend(frame);
        wal.extend(vec![fill; page_size]);
    }
    let images = wal_page1_images(&wal);
    assert_eq!(images.len(), 2);
    assert!(images[0].iter().all(|&b| b == 0xA1));
    assert!(images[1].iter().all(|&b| b == 0xC3));
    // A torn trailing frame is ignored, as SQLite ignores it.
    wal.extend([0, 0, 0, 1]);
    assert_eq!(wal_page1_images(&wal).len(), 2);
    assert!(wal_page1_images(&wal[..8]).is_empty(), "no page size");
}

#[test]
fn cleanly_closed_old_store_reads_and_writes() {
    let (_root, dir) = copy_of("clean");
    assert!(!dir.join("apvm.db-wal").exists(), "fixture has no WAL");
    assert_old_data_reads(&open(&dir));
    assert_writable_and_durable(&dir);
}

#[test]
fn crashed_old_store_recovers_its_wal_and_reads_and_writes() {
    let (_root, dir) = copy_of("crashed");
    // Guard the fixture's premise: the data must live in the old WAL.
    let wal = std::fs::metadata(dir.join("apvm.db-wal")).expect("fixture WAL exists");
    let db = std::fs::metadata(dir.join("apvm.db")).expect("fixture db exists");
    assert!(wal.len() > db.len(), "fixture data is uncheckpointed");
    assert_old_data_reads(&open(&dir));
    assert_writable_and_durable(&dir);
}

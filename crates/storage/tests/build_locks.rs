//! Build locks through the public API: several stores, threads and processes
//! on one cache, damaged files, and things in the way of the locks.
//!
//! Every wait here has an end, and nothing relies on a sleep being long
//! enough.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Barrier;
use std::time::{Duration, Instant, SystemTime};

use apvm_storage::{
    ArtifactStore, BuildClaim, BuildKey, BuildLocks, BuildMetadata, BuildSource, BusyBuilds,
    CleanOptions, Error, GcReport, LookupKey, LookupRequest, SourceArtifact, StoreState,
    VerifyMode,
};

const PROJECT: &str = "backwpup";
const VERSION: &str = "5.6.0";
const COMMIT: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const LOCKS_DIR: &str = ".apvm-locks";

// ---- helpers ----------------------------------------------------------------

/// A cache in its own temp directory.
struct Cache {
    root: tempfile::TempDir,
    store: ArtifactStore,
}

impl Cache {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(root.path().join("store")).unwrap();
        Self { root, store }
    }

    /// Another handle on the same cache, as another process has one.
    fn another_handle(&self) -> ArtifactStore {
        ArtifactStore::open(self.store.base_dir()).unwrap()
    }

    /// Store `names` as variants of the build; the file of `free` is
    /// `free.zip`.
    fn put(&self, names: &[&str]) {
        let artifacts: Vec<_> = names.iter().map(|name| self.artifact(name)).collect();
        let source = BuildSource::Branch("develop".to_string());
        let branch = "develop".to_string();
        let metadata = BuildMetadata::new(PROJECT, VERSION, source, COMMIT, branch);
        self.store.store(&metadata, &artifacts).unwrap();
    }

    fn artifact(&self, name: &str) -> SourceArtifact {
        let path = self.root.path().join(name);
        std::fs::write(&path, name).unwrap();
        SourceArtifact {
            variant_id: Some(name.to_string()),
            path,
            target_name: format!("{name}.zip"),
        }
    }

    /// Change the size of the cached file of `name`.
    fn damage(&self, name: &str) {
        let builds = self.store.list_builds(None, None).unwrap();
        let path = builds[0].dir.join(format!("{name}.zip"));
        std::fs::write(path, "not what was stored").unwrap();
    }

    /// Whether a lookup serves the variants `names`.
    fn serves(&self, names: &[&str]) -> bool {
        let required = variants(names);
        let request = LookupRequest::new(PROJECT, LookupKey::Commit(COMMIT))
            .version(VERSION)
            .require_variants(&required);
        self.store.lookup_build(&request).unwrap().is_hit()
    }

    fn locks_dir(&self) -> PathBuf {
        self.store.base_dir().join(LOCKS_DIR)
    }
}

fn variants(names: &[&str]) -> Vec<Option<String>> {
    names.iter().map(|name| Some(name.to_string())).collect()
}

fn claim(store: &ArtifactStore, names: &[&str]) -> BuildClaim {
    try_claim(store, names).unwrap()
}

fn try_claim(store: &ArtifactStore, names: &[&str]) -> Result<BuildClaim, Error> {
    let key = BuildKey::new(PROJECT, VERSION, COMMIT).unwrap();
    store.claim_build(&key, &variants(names))
}

#[track_caller]
fn mine(claim: BuildClaim) -> BuildLocks {
    match claim {
        BuildClaim::Mine(locks) => locks,
        other => panic!("expected Mine, got {other:?}"),
    }
}

#[track_caller]
fn busy(claim: BuildClaim) -> BusyBuilds {
    match claim {
        BuildClaim::Busy(busy) => busy,
        other => panic!("expected Busy, got {other:?}"),
    }
}

/// Ask `question` until it answers; fails after a minute.
#[track_caller]
fn eventually<T>(what: &str, mut question: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(answer) = question() {
            return answer;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---- who builds -------------------------------------------------------------

#[test]
fn one_handle_builds_and_the_other_waits_until_it_is_done() {
    let cache = Cache::new();
    let other = cache.another_handle();
    let locks = mine(claim(&cache.store, &["free"]));
    assert_eq!(
        busy(claim(&other, &["free"])),
        busy(claim(&other, &["free"]))
    );
    // The same handle is refused too: napi callers share one.
    busy(claim(&cache.store, &["free"]));

    // Stored but still held: the result counts, not the lock.
    cache.put(&["free"]);
    assert!(matches!(claim(&other, &["free"]), BuildClaim::Cached));
    drop(locks);
    assert!(matches!(claim(&other, &["free"]), BuildClaim::Cached));
}

#[test]
fn a_dropped_lock_is_free_and_the_next_holder_is_seen() {
    let cache = Cache::new();
    let first = mine(claim(&cache.store, &["free"]));
    let before = busy(claim(&cache.store, &["free"]));
    drop(first);
    let _second = mine(claim(&cache.store, &["free"]));
    let after = busy(claim(&cache.store, &["free"]));
    assert_ne!(before, after);
    assert!(after.has_new_holder_since(&before));
}

#[test]
fn only_a_claim_with_nothing_left_to_lock_waits() {
    let cache = Cache::new();
    let free = mine(claim(&cache.store, &["free"]));
    // `pro` is free: build, and lock it for others.
    let pro = mine(claim(&cache.store, &["free", "pro"]));
    busy(claim(&cache.store, &["pro"]));
    busy(claim(&cache.store, &["pro", "free"]));
    // It never held `free`, so dropping it frees `pro` alone.
    drop(pro);
    busy(claim(&cache.store, &["free"]));
    drop(mine(claim(&cache.store, &["pro"])));

    // Cached variants need no lock: here only the busy one is missing.
    cache.put(&["pro"]);
    busy(claim(&cache.store, &["free", "pro"]));
    drop(free);
    drop(mine(claim(&cache.store, &["free", "pro"])));
}

#[test]
fn other_builds_do_not_wait() {
    let cache = Cache::new();
    let _locks = mine(claim(&cache.store, &["free"]));
    let commit = COMMIT.replace('a', "b");
    for (project, version, commit) in [
        ("imagify", VERSION, COMMIT),
        (PROJECT, "5.6.1", COMMIT),
        (PROJECT, VERSION, commit.as_str()),
    ] {
        let key = BuildKey::new(project, version, commit).unwrap();
        drop(mine(
            cache.store.claim_build(&key, &variants(&["free"])).unwrap(),
        ));
    }
    let key = BuildKey::new(PROJECT, VERSION, COMMIT).unwrap();
    drop(mine(cache.store.claim_build(&key, &[None]).unwrap()));
}

#[test]
fn a_variant_named_twice_is_one_variant() {
    let cache = Cache::new();
    let locks = mine(claim(&cache.store, &["free", "free"]));
    assert_eq!(
        busy(claim(&cache.store, &["free", "free"])),
        busy(claim(&cache.store, &["free"]))
    );
    drop(locks);
    drop(mine(claim(&cache.store, &["free"])));
}

#[test]
fn malformed_variants_are_refused() {
    let cache = Cache::new();
    for bad in [&[][..], &[""][..], &["free", "a\nb"][..]] {
        let refused = try_claim(&cache.store, bad);
        assert!(
            matches!(refused, Err(Error::InvalidInput { .. })),
            "{refused:?}"
        );
    }
    assert!(!cache.locks_dir().exists());
}

#[test]
fn identical_claims_at_once_have_one_winner() {
    // Without the gate, two of them now and then got some locks each, and
    // both would have built all variants. Nobody frees a lock meanwhile.
    const CALLERS: usize = 4;
    let cache = Cache::new();
    let stores: Vec<_> = (0..CALLERS).map(|_| cache.another_handle()).collect();
    for round in 0..50 {
        let start = Barrier::new(CALLERS);
        let claims: Vec<_> = std::thread::scope(|scope| {
            let callers: Vec<_> = stores
                .iter()
                .map(|store| {
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        claim(store, &["free", "pro-de", "pro-en"])
                    })
                })
                .collect();
            callers.into_iter().map(|c| c.join().unwrap()).collect()
        });
        let winners = claims.iter().filter(|c| matches!(c, BuildClaim::Mine(_)));
        assert_eq!(winners.count(), 1, "round {round}: {claims:?}");
    }
}

// ---- agreement with the lookup ----------------------------------------------

#[test]
fn cached_means_that_a_lookup_serves_it() {
    let cache = Cache::new();
    cache.put(&["free", "pro"]);
    let last_used = || cache.store.list_builds(None, None).unwrap()[0].last_used_at;
    let before = last_used();
    for wanted in [&["free"][..], &["pro"][..], &["pro", "free"][..]] {
        assert!(matches!(claim(&cache.store, wanted), BuildClaim::Cached));
    }
    assert_eq!(last_used(), before, "asking is no use of the build");
    assert!(cache.serves(&["free", "pro"]));
    // Answered without locks, so also in a cache that cannot be written.
    assert!(!cache.locks_dir().exists());
}

#[test]
fn a_damaged_requested_variant_is_built_again() {
    let cache = Cache::new();
    cache.put(&["free", "pro"]);
    cache.damage("free");
    let locks = mine(claim(&cache.store, &["free", "pro"]));
    assert!(!cache.serves(&["free", "pro"]));
    // Only the damaged one was locked, and storing it heals the build.
    cache.put(&["free"]);
    drop(locks);
    assert!(matches!(
        claim(&cache.store, &["free", "pro"]),
        BuildClaim::Cached
    ));
    assert!(cache.serves(&["free", "pro"]));
}

#[test]
fn damage_outside_the_request_means_no_lock() {
    let cache = Cache::new();
    cache.put(&["free", "pro"]);
    cache.damage("free");
    // `pro` is intact, but a lookup refuses the whole build (E9), and would
    // also after `de` was built.
    for wanted in [&["pro"][..], &["de"][..], &["pro", "de"][..]] {
        assert!(matches!(claim(&cache.store, wanted), BuildClaim::Unusable));
    }
    cache.put(&["de"]);
    assert!(!cache.serves(&["de"]));
    assert!(!cache.serves(&["pro"]));
    assert!(!cache.locks_dir().exists());
}

/// Run `sql` on the cache's database, behind the store's back.
fn sql(cache: &Cache, sql: &str) {
    let conn = rusqlite::Connection::open(cache.store.db_path()).unwrap();
    conn.execute_batch(sql).unwrap();
}

#[test]
fn an_unreadable_record_means_no_lock() {
    let cache = Cache::new();
    cache.put(&["free"]);
    sql(&cache, "UPDATE builds SET dir_path = '../elsewhere'");
    assert!(!cache.serves(&["free"]));
    assert!(matches!(
        claim(&cache.store, &["free"]),
        BuildClaim::Unusable
    ));
}

#[test]
fn any_of_several_records_of_a_commit_can_serve() {
    // Repair takes commits from directory names, so one commit can have two
    // records, both short. A lookup serves from either; a store adds to the
    // newest.
    let cache = Cache::new();
    cache.put(&["free"]);
    let older = cache.store.list_builds(None, None).unwrap()[0].dir.clone();
    sql(
        &cache,
        "UPDATE builds SET commit_hash = substr(commit_hash, 1, 7);
         INSERT INTO builds (project, version, commit_hash, dir_path, built_at_ms, last_used_at_ms)
         SELECT project, version, 'a1b2c3d4e5f6',
                'backwpup/commits/5.6.0/a1b2c3d4e5f6', built_at_ms + 1000, last_used_at_ms
         FROM builds",
    );
    assert!(cache.serves(&["free"]));
    assert!(matches!(claim(&cache.store, &["free"]), BuildClaim::Cached));

    // `pro` goes to the newest, which has no `free`: not served, so missing.
    cache.put(&["pro"]);
    assert!(!cache.serves(&["free", "pro"]));
    let locks = mine(claim(&cache.store, &["free", "pro"]));
    cache.put(&["free"]);
    assert!(cache.serves(&["free", "pro"]));
    drop(locks);

    // Damage in the older record does not matter: `de` goes to the newest,
    // which then serves.
    std::fs::write(older.join("free.zip"), "not what was stored").unwrap();
    let locks = mine(claim(&cache.store, &["pro", "de"]));
    cache.put(&["de"]);
    assert!(cache.serves(&["pro", "de"]));
    drop(locks);
}

// ---- processes --------------------------------------------------------------

/// Set for the process that [`hold_in_another_process`] starts: the cache.
const HOLDER_ENV: &str = "APVM_TEST_BUILD_LOCK_HOLDER";

/// A child process, killed at the latest when the test ends.
struct Holder(Child);

impl Holder {
    /// Kill it without giving it a chance to clean up.
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Start this test binary again as a process that runs `test`, there takes
/// the lock of `free` and keeps it; returns once it has it.
fn hold_in_another_process(cache: &Cache, test: &str) -> Holder {
    let ready = ready_file(cache.store.base_dir());
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(HOLDER_ENV, cache.store.base_dir())
        .spawn()
        .unwrap();
    let mut holder = Holder(child);
    eventually("the other process holds the lock", || {
        let ended = holder.0.try_wait().unwrap();
        assert!(ended.is_none(), "the holder ended: {ended:?}");
        ready.exists().then_some(())
    });
    holder
}

/// Where the holder says that it has the lock: beside the cache.
fn ready_file(base_dir: &Path) -> PathBuf {
    base_dir.with_file_name("ready")
}

/// The body of the other process: hold the lock until killed, for two
/// minutes at most.
fn hold(base_dir: &Path) {
    let store = ArtifactStore::open(base_dir).unwrap();
    let _locks = mine(claim(&store, &["free"]));
    std::fs::write(ready_file(base_dir), "").unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

#[test]
fn a_killed_process_frees_its_locks() {
    if let Some(base_dir) = std::env::var_os(HOLDER_ENV) {
        return hold(Path::new(&base_dir));
    }
    let cache = Cache::new();
    let mut holder = hold_in_another_process(&cache, "a_killed_process_frees_its_locks");
    let before = busy(claim(&cache.store, &["free"]));
    holder.kill();
    // Asked repeatedly: Windows frees the locks of a dead process soon, not
    // necessarily at once.
    let _locks = eventually("the lock of the killed process is free", || {
        match claim(&cache.store, &["free"]) {
            BuildClaim::Mine(locks) => Some(locks),
            BuildClaim::Busy(_) => None,
            other => panic!("{other:?}"),
        }
    });
    assert!(busy(claim(&cache.store, &["free"])).has_new_holder_since(&before));
}

// ---- things in the way ------------------------------------------------------

#[test]
fn a_file_in_place_of_the_directory_is_an_error() {
    let cache = Cache::new();
    std::fs::write(cache.locks_dir(), "mine").unwrap();
    let failed = try_claim(&cache.store, &["free"]);
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    assert_eq!(std::fs::read(cache.locks_dir()).unwrap(), b"mine");
}

/// The lock files there are now.
fn lock_files(cache: &Cache) -> BTreeSet<PathBuf> {
    let entries = std::fs::read_dir(cache.locks_dir()).unwrap();
    entries.map(|entry| entry.unwrap().path()).collect()
}

/// Take and free the lock of `free`; returns its file. The other file, the
/// gate, is the one that a claim of another variant uses too.
fn lock_file(cache: &Cache) -> PathBuf {
    drop(mine(claim(&cache.store, &["pro"])));
    let others = lock_files(cache);
    drop(mine(claim(&cache.store, &["free"])));
    let all = lock_files(cache);
    let own: Vec<_> = all.difference(&others).collect();
    assert_eq!((others.len(), own.len()), (2, 1), "the gate, one a variant");
    own[0].clone()
}

#[test]
fn a_directory_in_place_of_a_lock_file_is_an_error() {
    let cache = Cache::new();
    let file = lock_file(&cache);
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let failed = try_claim(&cache.store, &["free"]);
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
}

// Unix only: Windows has no FIFOs in directories.
#[cfg(unix)]
#[test]
fn a_fifo_in_place_of_a_lock_file_is_an_error_at_once() {
    let cache = Cache::new();
    let file = lock_file(&cache);
    std::fs::remove_file(&file).unwrap();
    let made = Command::new("mkfifo").arg(&file).status().unwrap();
    assert!(made.success());
    // On a thread of its own: opening a FIFO can block for ever.
    let store = cache.another_handle();
    let (answer, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || answer.send(try_claim(&store, &["free"])));
    let failed = answered
        .recv_timeout(Duration::from_secs(60))
        .expect("the claim blocks on the FIFO");
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
}

// Unix only: creating a symlink needs a privilege on Windows.
#[cfg(unix)]
#[test]
fn symlinks_are_never_followed() {
    use std::os::unix::fs::symlink;
    let cache = Cache::new();
    let outside = cache.root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let file = lock_file(&cache);

    // As a lock file: dangling, then to an existing file.
    std::fs::remove_file(&file).unwrap();
    symlink(outside.join("target"), &file).unwrap();
    assert!(matches!(
        try_claim(&cache.store, &["free"]),
        Err(Error::Io { .. })
    ));
    assert!(!outside.join("target").exists());
    std::fs::write(outside.join("target"), "").unwrap();
    assert!(matches!(
        try_claim(&cache.store, &["free"]),
        Err(Error::Io { .. })
    ));
    std::fs::remove_file(outside.join("target")).unwrap();

    // As the directory: to an existing one, then dangling.
    std::fs::remove_dir_all(cache.locks_dir()).unwrap();
    for target in [outside.clone(), outside.join("missing")] {
        symlink(&target, cache.locks_dir()).unwrap();
        let failed = try_claim(&cache.store, &["free"]);
        assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
        std::fs::remove_file(cache.locks_dir()).unwrap();
    }
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

// Unix only: as above.
#[cfg(unix)]
#[test]
fn a_cache_reached_through_a_symlink_has_the_same_locks() {
    let cache = Cache::new();
    let link = cache.root.path().join("link");
    std::os::unix::fs::symlink(cache.store.base_dir(), &link).unwrap();
    let _locks = mine(claim(&cache.store, &["free"]));
    busy(claim(&ArtifactStore::open(&link).unwrap(), &["free"]));
}

// Unix only: Windows ignores the read-only attribute of a directory.
#[cfg(unix)]
#[test]
fn a_cache_that_cannot_be_written_serves_but_gives_no_locks() {
    use std::os::unix::fs::PermissionsExt;
    let cache = Cache::new();
    cache.put(&["free"]);
    let mode = |mode| {
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(cache.store.base_dir(), permissions).unwrap();
    };
    mode(0o555);
    let cached = try_claim(&cache.store, &["free"]);
    let refused = try_claim(&cache.store, &["pro"]);
    // Root writes through any permission bits.
    let enforced = std::fs::write(cache.store.base_dir().join("probe"), "").is_err();
    mode(0o755);
    assert!(matches!(cached, Ok(BuildClaim::Cached)), "{cached:?}");
    if enforced {
        assert!(matches!(refused, Err(Error::Io { .. })), "{refused:?}");
    }
}

// ---- the rest of the store --------------------------------------------------

#[test]
fn maintenance_ignores_held_locks() {
    let cache = Cache::new();
    cache.put(&["pro"]);
    let _locks = mine(claim(&cache.store, &["free"]));

    // While the lock is held, on this thread: none of these may wait for it.
    assert!(cache.store.verify(VerifyMode::Checksum).unwrap().is_empty());
    cache.store.gc().unwrap();
    ArtifactStore::repair(cache.store.base_dir()).unwrap();
    assert!(cache.serves(&["pro"]));
    cache.store.clear_all().unwrap();
    assert!(!cache.serves(&["pro"]));

    busy(claim(&cache.store, &["free"]));
}

/// Repair the closed store at `base` after its database was replaced by
/// `database` (`None`: deleted), and return how many entries it skipped. The
/// one stored build must have been adopted.
#[track_caller]
fn skipped_by_repair(base: &Path, database: Option<&str>) -> u64 {
    for name in ["apvm.db", "apvm.db-wal", "apvm.db-shm"] {
        let _ = std::fs::remove_file(base.join(name));
    }
    if let Some(content) = database {
        std::fs::write(base.join("apvm.db"), content).unwrap();
    }
    let (_store, report) = ArtifactStore::repair(base).unwrap();
    assert_eq!(report.builds_adopted, 1, "{report:?}");
    report.entries_skipped
}

#[test]
fn repair_does_not_count_the_lock_directory_as_skipped() {
    let cache = Cache::new();
    cache.put(&["pro"]);
    let build_dir = cache.store.list_builds(None, None).unwrap()[0].dir.clone();
    drop(mine(claim(&cache.store, &["free"])));
    assert!(cache.locks_dir().is_dir(), "control");
    let Cache { root: _root, store } = cache;
    let base = store.base_dir().to_path_buf();
    drop(store);

    for database in [Some("not a database"), None] {
        assert_eq!(skipped_by_repair(&base, database), 0, "{database:?}");
    }

    // Only that directory: a similar name, or the same one elsewhere, is still
    // something repair cannot adopt.
    std::fs::create_dir(base.join(".apvm-locks-old")).unwrap();
    std::fs::create_dir(build_dir.with_file_name(LOCKS_DIR)).unwrap();
    assert_eq!(skipped_by_repair(&base, None), 2);
}

#[test]
fn the_lock_directory_does_not_make_a_cache_someone_elses() {
    let Cache { root, store } = Cache::new();
    let base = store.base_dir().to_path_buf();
    drop(mine(claim(&store, &["free"])));
    drop(store);
    for name in ["apvm.db", "apvm.db-wal", "apvm.db-shm"] {
        let _ = std::fs::remove_file(base.join(name));
    }
    assert_eq!(ArtifactStore::inspect(&base).unwrap(), StoreState::Empty);
    // The user deleted the database by hand: a new cache, not a refusal.
    let store = ArtifactStore::open(&base).unwrap();
    drop(mine(claim(&store, &["free"])));

    // Beside someone else's data it changes nothing.
    let foreign = root.path().join("foreign");
    std::fs::create_dir_all(foreign.join("my-plugin")).unwrap();
    std::fs::create_dir(foreign.join(LOCKS_DIR)).unwrap();
    assert!(matches!(
        ArtifactStore::inspect(&foreign).unwrap(),
        StoreState::Foreign { entry } if entry == "my-plugin"
    ));
}

// ---- gc ---------------------------------------------------------------------

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Set the modification time of the file `path`.
fn set_time(path: &Path, time: SystemTime) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// Make the file `path` as old as `age`.
fn set_age(path: &Path, age: Duration) {
    set_time(path, SystemTime::now() - age);
}

/// Run `gc` at every depth; the lock files must not show in its report.
#[track_caller]
fn gc_unreported(cache: &Cache) {
    for mode in [VerifyMode::Presence, VerifyMode::Size, VerifyMode::Checksum] {
        let report = cache.store.gc_with(mode).unwrap();
        assert_eq!(format!("{report:?}"), format!("{:?}", GcReport::default()));
    }
}

#[test]
fn gc_deletes_old_lock_files_and_the_next_claim_works() {
    let cache = Cache::new();
    drop(mine(claim(&cache.store, &["free", "pro"])));
    let files = lock_files(&cache);
    assert_eq!(files.len(), 3, "the gate, one a variant");
    files.iter().for_each(|file| set_age(file, 8 * DAY));
    gc_unreported(&cache);
    assert_eq!(lock_files(&cache), BTreeSet::new());

    let locks = mine(claim(&cache.store, &["free", "pro"]));
    assert_eq!(lock_files(&cache), files);
    busy(claim(&cache.another_handle(), &["free", "pro"]));
    drop(locks);
}

#[test]
fn gc_keeps_lock_files_that_are_young_or_from_the_future() {
    let cache = Cache::new();
    let file = lock_file(&cache);
    let files = lock_files(&cache);
    gc_unreported(&cache);
    set_age(&file, 7 * DAY - Duration::from_secs(60 * 60));
    gc_unreported(&cache);
    set_time(&file, SystemTime::now() + 30 * DAY);
    gc_unreported(&cache);
    assert_eq!(lock_files(&cache), files);
}

#[test]
fn gc_keeps_a_held_lock_file_however_old_and_does_not_wait() {
    let cache = Cache::new();
    let file = lock_file(&cache);
    let locks = mine(claim(&cache.store, &["free"]));
    set_age(&file, 30 * DAY);
    // On a thread of its own: waiting for the lock would never end.
    let store = cache.another_handle();
    let (answer, answered) = std::sync::mpsc::channel();
    std::thread::spawn(move || answer.send(store.gc().map(|_| ())));
    answered
        .recv_timeout(Duration::from_secs(60))
        .expect("gc waits for a build lock")
        .unwrap();
    assert!(file.exists());
    busy(claim(&cache.store, &["free"]));

    drop(locks);
    gc_unreported(&cache);
    assert!(!file.exists());
}

#[test]
fn gc_keeps_what_is_not_a_lock_file() {
    let cache = Cache::new();
    let hash = "0123456789abcdef0123456789abcdef";
    drop(mine(claim(&cache.store, &["free"])));
    std::fs::remove_dir_all(cache.locks_dir()).unwrap();
    std::fs::create_dir(cache.locks_dir()).unwrap();
    let foreign = [
        "notes.txt".to_string(),
        hash.to_string(),
        format!("{hash}.lock.bak"),
        format!("{hash}0.lock"),
        format!("{}.lock", &hash[1..]),
        format!("{}g.lock", &hash[1..]),
        format!("{}A.lock", &hash[1..]),
    ];
    for name in &foreign {
        let path = cache.locks_dir().join(name);
        std::fs::write(&path, "").unwrap();
        set_age(&path, 30 * DAY);
    }
    // Shaped like a lock file, but a directory.
    std::fs::create_dir(cache.locks_dir().join(format!("{hash}.lock"))).unwrap();
    let before = lock_files(&cache);
    assert_eq!(before.len(), foreign.len() + 1);
    gc_unreported(&cache);
    assert_eq!(lock_files(&cache), before);
}

#[test]
fn gc_creates_no_lock_directory_and_keeps_an_empty_one() {
    let cache = Cache::new();
    gc_unreported(&cache);
    assert!(!cache.locks_dir().exists());
    std::fs::create_dir(cache.locks_dir()).unwrap();
    gc_unreported(&cache);
    assert!(cache.locks_dir().is_dir());
}

#[test]
fn clean_ignores_lock_files_dry_run_or_not() {
    let cache = Cache::new();
    let file = lock_file(&cache);
    set_age(&file, 30 * DAY);
    for dry_run in [true, false] {
        let options = CleanOptions::default().dry_run(dry_run);
        cache.store.clean(&options).unwrap();
        assert!(file.exists(), "dry run: {dry_run}");
    }
}

// Unix only: creating a symlink needs a privilege on Windows.
#[cfg(unix)]
#[test]
fn gc_follows_no_symlink_to_a_lock_file() {
    use std::os::unix::fs::symlink;
    let cache = Cache::new();
    let file = lock_file(&cache);
    let name = file.file_name().unwrap();
    let outside = cache.root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let target = outside.join(name);
    std::fs::write(&target, "").unwrap();
    set_age(&target, 30 * DAY);

    // As a lock file.
    std::fs::remove_file(&file).unwrap();
    symlink(&target, &file).unwrap();
    gc_unreported(&cache);
    assert!(std::fs::symlink_metadata(&file).unwrap().is_symlink());
    assert!(target.exists());

    // As the directory.
    std::fs::remove_dir_all(cache.locks_dir()).unwrap();
    symlink(&outside, cache.locks_dir()).unwrap();
    gc_unreported(&cache);
    assert!(target.exists());
}

// Unix only: Windows has no FIFOs in directories.
#[cfg(unix)]
#[test]
fn gc_keeps_an_old_special_file_named_like_a_lock_file() {
    let cache = Cache::new();
    let file = lock_file(&cache);
    std::fs::remove_file(&file).unwrap();
    let made = Command::new("mkfifo").arg(&file).status().unwrap();
    assert!(made.success());
    // `touch` sets the time by path: opening a FIFO can block.
    let aged = Command::new("touch")
        .args(["-t", "202001010000"])
        .arg(&file)
        .status()
        .unwrap();
    assert!(aged.success());
    gc_unreported(&cache);
    assert!(std::fs::symlink_metadata(&file).is_ok());
}

// Unix only: there, a file can be opened but not deleted.
#[cfg(unix)]
#[test]
fn a_lock_file_gc_cannot_delete_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let cache = Cache::new();
    let file = lock_file(&cache);
    set_age(&file, 30 * DAY);
    let set_mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(cache.locks_dir(), mode).unwrap();
    };
    // 0500: files open, but cannot be deleted. 0000: not even listed.
    for mode in [0o500, 0o000] {
        set_mode(mode);
        gc_unreported(&cache);
    }
    set_mode(0o700);
    // Now it can (as root, whom the mode does not stop, it already did).
    gc_unreported(&cache);
    assert!(!file.exists());
}

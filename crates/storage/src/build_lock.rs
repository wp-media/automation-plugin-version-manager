//! Build locks: who builds what, so that identical builds run once.
//!
//! One empty file per artifact (project, version, commit, variant) under
//! `{base_dir}/.apvm-locks/`, locked by whoever builds that artifact. The
//! operating system frees the lock when its process dies, so there is nothing
//! stale to clean up. The files are never read or written: Windows forbids
//! reading a locked one. What others can see is its modification time, which
//! every holder renews right after locking; `gc` deletes files that nobody
//! locked for a week.
//!
//! These locks save work; they guard nothing. The cache stays correct without
//! them (that is [`StoreLock`](crate::lock::StoreLock)'s job), so a caller
//! that cannot lock simply builds. **Order:** build lock first, then
//! `StoreLock`; nothing that holds `StoreLock` may wait for a build lock.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, Metadata, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};

use crate::db;
use crate::error::{Error, IoContext, Result};
use crate::fsx;
use crate::layout;
use crate::lock::{LockedFile, open_lock_file};
use crate::paths;
use crate::store::ArtifactStore;
use crate::types::StoredBuild;

/// How long a claim waits for another claim of the same commit to finish.
/// Claims take far less than a millisecond, so only a suspended process uses
/// this up.
const GATE_PATIENCE: Duration = Duration::from_secs(1);

/// Pause between two tries to enter the gate.
const GATE_PAUSE: Duration = Duration::from_millis(1);

/// What follows the hash in the name of a lock file.
const LOCK_SUFFIX: &str = ".lock";

/// `gc` deletes a lock file that nobody locked for this long. Deleting one
/// that another process is just opening lets two builds run at once, so it
/// must be far longer than a file in use goes without being locked.
const UNUSED_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The build a claim is about; its variants are given separately. The same
/// identity as in the cache, so whoever waits for it can use the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildKey<'a> {
    project: &'a str,
    version: &'a str,
    commit: String,
}

impl<'a> BuildKey<'a> {
    /// Check and combine the parts of a key. The commit is lowercased.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] for a project, version or commit the store
    /// would refuse, and for a commit that is not a full SHA (40 or 64
    /// hexadecimal characters): a short one could name two builds.
    pub fn new(project: &'a str, version: &'a str, commit: &str) -> Result<Self> {
        paths::validate_project(project)?;
        paths::validate_version(version)?;
        let commit = paths::validate_commit(commit)?;
        if !matches!(commit.len(), 40 | 64) {
            return Err(Error::invalid(
                "commit",
                commit,
                "a build lock needs the full SHA (40 or 64 characters)",
            ));
        }
        Ok(Self {
            project,
            version,
            commit,
        })
    }

    /// The name of the lock file of `variant` (`None`: the plugin has none).
    fn lock_name(&self, variant: Option<&str>) -> String {
        lock_file_name(self.parts().into_iter().chain(variant))
    }

    /// The name of this commit's gate (see [`LockDir::enter`]). It has one
    /// part more than any variant's, so it can never be one of those.
    fn gate_name(&self) -> String {
        lock_file_name(self.parts().into_iter().chain(["", "gate"]))
    }

    /// The parts every lock of this build has in common.
    fn parts(&self) -> [&str; 3] {
        [self.project, self.version, &self.commit]
    }
}

/// `<32 hex>.lock`: the start of a SHA-256 over `parts`, each preceded by its
/// length, so different lists never hash the same bytes. Every apvm version
/// must derive the same name, or they would not see each other's locks.
fn lock_file_name<'p>(parts: impl IntoIterator<Item = &'p str>) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{}{LOCK_SUFFIX}", fsx::to_hex(&hasher.finalize()[..16]))
}

/// Whether `name` is one that [`lock_file_name`] can produce.
fn is_lock_file_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_suffix(LOCK_SUFFIX))
        .is_some_and(|hash| {
            hash.len() == 32 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The answer of [`ArtifactStore::claim_build`].
#[derive(Debug)]
#[non_exhaustive]
pub enum BuildClaim {
    /// Every requested variant is cached:
    /// [`lookup_build`](ArtifactStore::lookup_build) serves them.
    Cached,
    /// The caller builds. It holds the lock of at least one missing variant;
    /// others may be locked by someone else, who builds them too.
    Mine(BuildLocks),
    /// Every missing variant is being built by others: wait and ask again.
    Busy(BusyBuilds),
    /// The stored build cannot be read, or has a damaged file not recorded as
    /// one of the requested variants, so waiting for others may be pointless:
    /// `lookup_build` serves nothing of it until that file is replaced. Build
    /// without a lock. (After `repair` a file's variant may be unknown;
    /// storing this build can then still replace it.)
    Unusable,
}

/// The build locks a caller holds. Dropping them frees them; so does the end
/// of the process, however it ends.
#[derive(Debug, Default)]
#[must_use = "dropping the locks frees them at once"]
pub struct BuildLocks {
    held: Vec<HeldLock>,
}

/// One held lock.
#[derive(Debug)]
struct HeldLock {
    /// The variant it stands for.
    variant: Option<String>,
    /// Never read: held for its drop.
    _file: LockedFile,
}

impl BuildLocks {
    /// Whether the lock of `variant` is among them.
    fn holds(&self, variant: &Option<String>) -> bool {
        self.held.iter().any(|lock| lock.variant == *variant)
    }

    /// Free the locks of all variants but `variants`.
    fn keep_only(&mut self, variants: &[Option<String>]) {
        self.held.retain(|lock| variants.contains(&lock.variant));
    }
}

/// The locks others hold, each with the time its holder took it. Equal while
/// the same holders keep the same locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyBuilds {
    /// Lock name and modification time, sorted. `None`: it cannot be read.
    locks: Vec<(String, Option<SystemTime>)>,
}

impl BusyBuilds {
    /// Sort `locks`, so that the order of the request does not matter.
    fn new(mut locks: Vec<(String, Option<SystemTime>)>) -> Self {
        locks.sort();
        Self { locks }
    }

    /// Whether some variant, busy in both answers, has another holder now
    /// than in `earlier`: that build ended without a result. A variant that
    /// is only in one of them says nothing — it was cached or cleaned.
    pub fn has_new_holder_since(&self, earlier: &Self) -> bool {
        self.locks.iter().any(|(name, time)| {
            earlier
                .locks
                .iter()
                .any(|(other, before)| other == name && before != time)
        })
    }
}

/// What the cache holds of a requested build.
#[derive(Debug, PartialEq, Eq)]
enum Stored {
    /// All of it, and a lookup serves it.
    Served,
    /// Something a build of the requested variants would not repair.
    Damaged,
    /// These variants are absent, or a build of them repairs their files.
    Missing(Vec<Option<String>>),
}

/// Judge one stored build from its `files`, each given as its variant and
/// whether it is intact, against the `wanted` variants (at least one).
fn judge(files: &[(Option<String>, bool)], wanted: &[Option<String>]) -> Stored {
    if files
        .iter()
        .any(|(variant, intact)| !intact && !wanted.contains(variant))
    {
        return Stored::Damaged;
    }
    let is_missing = |variant: &Option<String>| {
        let mut own = files.iter().filter(|(of, _)| of == variant).peekable();
        own.peek().is_none() || own.any(|(_, intact)| !intact)
    };
    let missing: Vec<_> = wanted.iter().filter(|v| is_missing(v)).cloned().collect();
    if missing.is_empty() {
        Stored::Served
    } else {
        Stored::Missing(missing)
    }
}

/// The files of `build` as [`judge`] takes them, by the test of health that
/// lookups use.
fn file_states(build: &StoredBuild) -> Vec<(Option<String>, bool)> {
    build
        .artifacts
        .iter()
        .map(|artifact| {
            let intact = fsx::file_size(&artifact.path) == Some(artifact.size_bytes);
            (artifact.variant_id.clone(), intact)
        })
        .collect()
}

impl ArtifactStore {
    /// Ask for the right to build `variants` of `key` (`None`: the
    /// variant-less artifact; duplicates count once). Never waits for a
    /// build, so a caller that is told [`BuildClaim::Busy`] asks again later;
    /// it holds no lock meanwhile. Does not count as a use of the build.
    ///
    /// A variant is missing when it is not cached or one of its files is
    /// damaged. As long as one missing variant is free, the answer is
    /// [`BuildClaim::Mine`]. The cache is read again under the locks, so a
    /// build that ended just before is [`BuildClaim::Cached`].
    ///
    /// # Errors
    ///
    /// Any error means "build without a lock", never "do not build":
    /// [`Error::InvalidInput`] for no variants or an invalid one,
    /// [`Error::Io`] when the locks cannot be used (cache not writable, no
    /// locking on this file system, a symlink or special file in the way),
    /// [`Error::Database`] for SQLite failures. No lock stays held.
    pub fn claim_build(
        &self,
        key: &BuildKey<'_>,
        variants: &[Option<String>],
    ) -> Result<BuildClaim> {
        self.claim_build_with(key, variants, &mut || {})
    }

    /// [`claim_build`](Self::claim_build); `after_locking` runs after each
    /// round that got a lock, before the cache is read again. Tests use it to
    /// change the cache in between.
    fn claim_build_with(
        &self,
        key: &BuildKey<'_>,
        variants: &[Option<String>],
        after_locking: &mut dyn FnMut(),
    ) -> Result<BuildClaim> {
        let wanted = distinct_variants(variants)?;
        let mut attempt: Option<Attempt<'_>> = None;
        // Ends unless others store and remove this very build in every round:
        // a round either gets a lock it did not hold, or is the last.
        loop {
            let missing = match self.stored(key, &wanted)? {
                Stored::Served => return Ok(BuildClaim::Cached),
                Stored::Damaged => return Ok(BuildClaim::Unusable),
                Stored::Missing(missing) => missing,
            };
            let current = match attempt.take() {
                Some(attempt) => attempt,
                None => Attempt::begin(&self.base_dir, key)?,
            };
            match current.lock_free_ones(&missing)? {
                Round::Gained(next) => attempt = Some(next),
                Round::Done(claim) => return Ok(claim),
            }
            after_locking();
        }
    }

    /// What the cache holds of `wanted`, judged as
    /// [`lookup_build`](Self::lookup_build) will: any stored build of the key
    /// may serve it. Otherwise the newest decides, as
    /// [`store`](Self::store) adds the missing files to that one.
    fn stored(&self, key: &BuildKey<'_>, wanted: &[Option<String>]) -> Result<Stored> {
        let conn = self.conn();
        let rows = db::builds::by_commit(&conn, key.project, &key.commit, Some(key.version))?;
        let mut newest = None;
        for row in &rows {
            let state = match self.build_from_row(&conn, row) {
                Ok(build) => judge(&file_states(&build), wanted),
                Err(err) => {
                    tracing::debug!(error = %err, "unreadable build row: no build lock");
                    Stored::Damaged
                }
            };
            if state == Stored::Served {
                return Ok(state);
            }
            newest.get_or_insert(state);
        }
        Ok(newest.unwrap_or_else(|| Stored::Missing(wanted.to_vec())))
    }
}

/// `variants` checked and without duplicates, so that naming one twice changes
/// no answer.
///
/// # Errors
///
/// [`Error::InvalidInput`] for an empty list or an invalid variant.
fn distinct_variants(variants: &[Option<String>]) -> Result<Vec<Option<String>>> {
    if variants.is_empty() {
        return Err(Error::invalid("variants", "", "at least one is needed"));
    }
    let mut distinct = Vec::with_capacity(variants.len());
    for variant in variants {
        if let Some(name) = variant {
            paths::validate_variant(name)?;
        }
        if !distinct.contains(variant) {
            distinct.push(variant.clone());
        }
    }
    Ok(distinct)
}

/// A claim in progress: the locks taken so far. Dropping it frees them.
struct Attempt<'a> {
    key: &'a BuildKey<'a>,
    dir: LockDir,
    held: BuildLocks,
    /// Never read: keeps other claims of the same commit out until this one is
    /// decided.
    _gate: Option<LockedFile>,
}

/// What a round of [`Attempt::lock_free_ones`] led to.
enum Round<'a> {
    /// It got locks: the cache must be read again under them.
    Gained(Attempt<'a>),
    /// Nothing more to get, and the cache was read under all locks held.
    Done(BuildClaim),
}

impl<'a> Attempt<'a> {
    /// Prepare to lock variants of `key`: enter its gate, so that claims of
    /// one commit are decided one after another. Without it,
    ///
    /// - two identical claims at once could get some of the locks each, and
    ///   both would build everything. (Still possible while a holder that
    ///   stored nothing is freeing its locks one after another.)
    /// - a claim could find a lock taken but its time not yet renewed, and
    ///   the next one would report a new holder that does not exist.
    fn begin(base_dir: &Path, key: &'a BuildKey<'a>) -> Result<Self> {
        let dir = LockDir::open(base_dir)?;
        let gate = dir.enter(&key.gate_name(), GATE_PATIENCE)?;
        Ok(Self {
            key,
            dir,
            held: BuildLocks::default(),
            _gate: gate,
        })
    }

    /// Free the locks of variants that are no longer `missing`, then try to
    /// lock those of the others.
    fn lock_free_ones(mut self, missing: &[Option<String>]) -> Result<Round<'a>> {
        self.held.keep_only(missing);
        let mut busy = Vec::new();
        let mut gained = false;
        for variant in missing {
            if self.held.holds(variant) {
                continue;
            }
            let name = self.key.lock_name(variant.as_deref());
            match self.dir.try_lock(&name)? {
                Try::Locked(file) => {
                    gained = true;
                    self.held.held.push(HeldLock {
                        variant: variant.clone(),
                        _file: file,
                    });
                }
                Try::Busy(since) => busy.push((name, since)),
            }
        }
        Ok(if gained {
            Round::Gained(self)
        } else if self.held.held.is_empty() {
            Round::Done(BuildClaim::Busy(BusyBuilds::new(busy)))
        } else {
            Round::Done(BuildClaim::Mine(self.held))
        })
    }
}

/// The directory of the lock files.
struct LockDir {
    path: PathBuf,
}

/// The outcome of trying one lock.
enum Try {
    /// Locked by this handle, and its time renewed.
    Locked(LockedFile),
    /// Someone else holds it, since this time if that can be read.
    Busy(Option<SystemTime>),
}

impl LockDir {
    /// The lock directory of the store at `base_dir`, created if needed: for
    /// this user alone (`0700`) on Unix, as whoever can open a lock file can
    /// hold it. An existing one keeps its mode.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when it cannot be created, or something else (a symlink
    /// too: never followed) has its name.
    fn open(base_dir: &Path) -> Result<Self> {
        let path = base_dir.join(paths::BUILD_LOCKS_DIR);
        if layout::managed_dir(&path).is_none() {
            create_private_dir(&path)
                .io_ctx(|| format!("failed to create build lock directory {}", path.display()))?;
        }
        Ok(Self { path })
    }

    /// Try the lock `name`, creating its file if needed.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file cannot be opened or locked, or is not a
    /// regular file (a symlink is never followed).
    fn try_lock(&self, name: &str) -> Result<Try> {
        let path = self.path.join(name);
        let file = open_lock_file(&path, "build lock file")?;
        let is_file = file
            .metadata()
            .io_ctx(|| format!("cannot inspect build lock file {}", path.display()))?
            .is_file();
        if !is_file {
            return Err(Error::Io {
                context: format!("build lock file {} is not a regular file", path.display()),
                source: io::Error::from(io::ErrorKind::InvalidInput),
            });
        }
        match file.try_lock() {
            Ok(()) => {
                // Tells waiters of a new holder, and gc that the file is in
                // use. Best effort: without it a wait only ends later.
                let _ = file.set_modified(SystemTime::now());
                Ok(Try::Locked(LockedFile::new(file)))
            }
            Err(TryLockError::WouldBlock) => {
                Ok(Try::Busy(file.metadata().and_then(|m| m.modified()).ok()))
            }
            Err(TryLockError::Error(source)) => Err(Error::Io {
                context: format!("failed to lock build lock file {}", path.display()),
                source,
            }),
        }
    }

    /// Enter the gate `name`: wait up to `patience` for its lock. `None` when
    /// it stays busy; claims then still work, at worst with a duplicate build.
    ///
    /// # Errors
    ///
    /// As for [`try_lock`](Self::try_lock).
    fn enter(&self, name: &str, patience: Duration) -> Result<Option<LockedFile>> {
        let start = Instant::now();
        loop {
            if let Try::Locked(file) = self.try_lock(name)? {
                return Ok(Some(file));
            }
            if start.elapsed() >= patience {
                return Ok(None);
            }
            std::thread::sleep(GATE_PAUSE);
        }
    }
}

/// Create the directory `path` (`0700` on Unix); fine if another process was
/// faster.
///
/// # Errors
///
/// The I/O error when it cannot be created, or when what has its name is not
/// a real directory.
fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                Ok(())
            } else {
                Err(err)
            }
        }
        created => created,
    }
}

/// Delete the lock files of the store at `base_dir` that nobody locked for
/// [`UNUSED_AGE`]. Never waits for a lock, follows no symlink, and leaves
/// everything else, the directory too, in place. Best effort: a file that
/// cannot be examined or deleted stays, and only the debug log says so.
///
/// The caller must hold [`StoreLock`](crate::lock::StoreLock), so that no two
/// sweeps overlap. A file is judged through its handle but deleted by its
/// path: a second sweep that opened the file before the first deleted it
/// would find it free and old, and delete the new file that a claim has
/// created there and holds.
pub(crate) fn remove_unused_lock_files(base_dir: &Path) {
    let Some(dir) = layout::managed_dir(&base_dir.join(paths::BUILD_LOCKS_DIR)) else {
        return;
    };
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::debug!(dir = %dir.display(), error = %err, "gc: cannot list build locks");
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !looks_unused(&path) {
            continue;
        }
        if let Err(err) = remove_if_unused(&path) {
            tracing::debug!(path = %path.display(), error = %err, "gc: build lock file stays");
        }
    }
}

/// Whether `path` is a lock file that seems unused. Judged without opening it,
/// so that files in use are not locked for nothing, and a symlink is not
/// followed.
fn looks_unused(path: &Path) -> bool {
    path.file_name().is_some_and(is_lock_file_name)
        && fs::symlink_metadata(path).is_ok_and(|meta| is_unused(&meta))
}

/// Delete the lock file `path` if its lock is free and, judged while holding
/// it, it is unused: whoever had the lock just before renewed its time.
///
/// # Errors
///
/// The I/O error when the file cannot be opened (it is never created),
/// locked, inspected or deleted.
fn remove_if_unused(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(err)) => return Err(err),
    }
    let meta = file.metadata();
    // Held until after the deletion, which Windows allows too: std opens
    // files with `FILE_SHARE_DELETE`.
    let _locked = LockedFile::new(file);
    if is_unused(&meta?) {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Whether `meta` is of a regular file not modified for [`UNUSED_AGE`]. Not
/// so if its time cannot be read or lies in the future.
fn is_unused(meta: &Metadata) -> bool {
    let age = meta
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok());
    meta.is_file() && age.is_some_and(|age| age >= UNUSED_AGE)
}

#[cfg(test)]
mod tests;

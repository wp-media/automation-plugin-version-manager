//! Artifact-cache maintenance — the single implementation of the
//! `apvm cache` actions. The CLI and the Node bindings (`ApvmCache`) are
//! thin adapters over it, and any other front end is meant to wrap it the
//! same way.
//!
//! [`CacheMaintenance`] wraps one cache directory and exposes every action:
//! [`usage`](CacheMaintenance::usage), [`clean`](CacheMaintenance::clean),
//! [`clear`](CacheMaintenance::clear), [`gc`](CacheMaintenance::gc),
//! [`verify`](CacheMaintenance::verify) and
//! [`repair`](CacheMaintenance::repair). It owns every *decision*, so front
//! ends only map input and render output — and cannot drift apart:
//!
//! - **Validate first.** Input is checked before the disk is touched, so bad
//!   input fails the same way whether or not the cache exists yet.
//! - **Only real caches.** A directory is a cache only when it holds the
//!   cache database. A missing directory, or one holding nothing a cache
//!   would own, means nothing was cached: every action returns `Ok(None)`
//!   and creates nothing. Anything else is an error, never reported as
//!   empty: someone else's data ([`apvm_storage::Error::ForeignDirectory`]),
//!   a cache whose database was lost ([`apvm_storage::Error::MissingDatabase`]
//!   — `repair` rebuilds it), or a path that cannot be inspected.
//! - **Surface, don't swallow.** Unlike the build path, errors propagate —
//!   the caller asked for the operation. A corrupt database
//!   ([`apvm_storage::Error::DatabaseCorrupted`], or unreadable rows:
//!   [`apvm_storage::Error::Data`]) comes back untouched inside
//!   [`Error::Storage`], so each front end can add its own recovery hint;
//!   [`CacheMaintenance::repair`] is the remedy.
//!
//! Each action opens its own store and drops it before returning. All I/O is
//! blocking — from async code, run it on `tokio::task::spawn_blocking`. The
//! actions ignore [`Config::cache_enabled`](crate::Config::cache_enabled): a
//! cache that is turned off can still be inspected and cleaned.
//!
//! ```no_run
//! use apvm_core::maintenance::{CacheMaintenance, CleanRequest, CleanTarget};
//!
//! # fn main() -> apvm_core::Result<()> {
//! let cache = CacheMaintenance::new("/home/me/.apvm/cache");
//! let request = CleanRequest::default()
//!     .older_than(Some("30d".to_string()))
//!     .target(CleanTarget::Builds);
//! match cache.clean(&request)? {
//!     Some(report) => println!("removed {} build(s)", report.builds_deleted),
//!     None => println!("nothing has been cached yet"),
//! }
//! # Ok(())
//! # }
//! ```

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apvm_storage::{ArtifactStore, CleanOptions};

use crate::error::{Error, Result};

/// The storage types this API takes and returns, so callers need no direct
/// `apvm-storage` dependency.
pub use apvm_storage::{
    CleanReport, CleanTarget, GcReport, IssueContext, ProjectUsage, RepairReport, StoreState,
    Timestamp, UsageReport, VerifyIssue, VerifyMode, VerifyProblem,
};

// ============================================================================
// CacheMaintenance
// ============================================================================

/// Maintenance handle for the artifact cache in one directory.
///
/// Cheap to create and holds no open store; see the [module docs](self) for
/// the rules every action follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheMaintenance {
    dir: PathBuf,
}

impl CacheMaintenance {
    /// Create a handle for the cache at `dir`. Touches nothing on disk.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The cache directory this handle operates on.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether a cache is here: `Ok(true)` only when the directory holds the
    /// cache database, `Ok(false)` when it is missing or holds nothing a
    /// cache would own. Never creates anything.
    ///
    /// # Errors
    ///
    /// - [`Error::Config`] — the path is empty (the store would resolve it
    ///   to the current directory).
    /// - [`Error::Io`] — the path cannot be inspected (on Unix: a component
    ///   is a regular file, or a parent is not searchable; other platforms
    ///   may report such paths as not found instead), or it is a symbolic
    ///   link to a missing target.
    /// - [`Error::Storage`] — the path is not a directory
    ///   ([`apvm_storage::Error::Io`]), holds someone else's data
    ///   ([`apvm_storage::Error::ForeignDirectory`]), or is a cache whose
    ///   database was lost ([`apvm_storage::Error::MissingDatabase`]).
    pub fn exists(&self) -> Result<bool> {
        match self.state()? {
            StoreState::Present => Ok(true),
            StoreState::Orphaned { adoptable_builds } => {
                Err(Error::Storage(apvm_storage::Error::MissingDatabase {
                    path: self.dir.clone(),
                    adoptable_builds,
                }))
            }
            StoreState::Foreign { entry } => {
                Err(Error::Storage(apvm_storage::Error::ForeignDirectory {
                    path: self.dir.clone(),
                    entry,
                }))
            }
            // Missing, Empty — and any future state: never operate on it.
            _ => Ok(false),
        }
    }

    /// Whether a cache is here and opens — its database passes the quick
    /// integrity check every open runs — without reading its records: what
    /// a front end checks before asking to [`clear`](CacheMaintenance::clear)
    /// it, since a cache whose rows cannot be read back is still cleared.
    /// `Ok(false)` when there is no cache; never creates anything.
    ///
    /// # Errors
    ///
    /// Those of [`CacheMaintenance::exists`], and of opening the store — a
    /// corrupt database included — as [`Error::Storage`].
    pub fn opens(&self) -> Result<bool> {
        Ok(self.with_store(|_| Ok(()))?.is_some())
    }

    /// Usage totals and per-project breakdown (`apvm cache info`).
    ///
    /// Returns `Ok(None)` when there is no cache (see
    /// [`CacheMaintenance::exists`]).
    ///
    /// # Errors
    ///
    /// Those of [`CacheMaintenance::exists`]; storage failures — notably a
    /// corrupt database — as [`Error::Storage`].
    pub fn usage(&self) -> Result<Option<UsageReport>> {
        self.with_store(ArtifactStore::usage)
    }

    /// Remove the entries `request` selects (`apvm cache clean`), or with
    /// `dry_run` only report them. Returns `Ok(None)` when there is no
    /// cache — but only after validating the request, so invalid input
    /// fails either way.
    ///
    /// # Errors
    ///
    /// Those of [`CleanRequest::to_options`], then as for
    /// [`CacheMaintenance::usage`].
    pub fn clean(&self, request: &CleanRequest) -> Result<Option<CleanReport>> {
        let options = request.to_options(Timestamp::now())?;
        self.with_store(|store| store.clean(&options))
    }

    /// Remove every build and cached release (`apvm cache clear`). Asks for
    /// no confirmation — prompting is the front end's job.
    ///
    /// Returns `Ok(None)` when there is no cache.
    ///
    /// # Errors
    ///
    /// As for [`CacheMaintenance::usage`].
    pub fn clear(&self) -> Result<Option<CleanReport>> {
        self.with_store(ArtifactStore::clear_all)
    }

    /// Reconcile the database with disk (`apvm cache gc [--checksum]`):
    /// remove what [`verify`](CacheMaintenance::verify) at the same `mode`
    /// reports — records whose files are missing or damaged, with the bad
    /// files — plus orphan directories, stale temp files and (not reported)
    /// build lock files unused for a week. The next build caches a removed
    /// entry again. Removes only what the store could have
    /// created, never follows symlinks, and keeps files it cannot read
    /// (listed in [`GcReport::failures`]).
    ///
    /// Returns `Ok(None)` when there is no cache.
    ///
    /// # Errors
    ///
    /// As for [`CacheMaintenance::usage`].
    pub fn gc(&self, mode: VerifyMode) -> Result<Option<GcReport>> {
        self.with_store(|store| store.gc_with(mode))
    }

    /// Check stored files at the depth `mode` selects (`apvm cache verify`).
    /// An empty list means healthy. Reports only: nothing is fixed or
    /// deleted — [`gc`](CacheMaintenance::gc) at the same `mode` removes
    /// what it reports.
    ///
    /// Returns `Ok(None)` when there is no cache.
    ///
    /// # Errors
    ///
    /// As for [`CacheMaintenance::usage`].
    pub fn verify(&self, mode: VerifyMode) -> Result<Option<Vec<VerifyIssue>>> {
        self.with_store(|store| store.verify(mode))
    }

    /// Recover the cache (`apvm cache repair`): reset a corrupt database in
    /// place, or clear an unreadable one (keeping a copy of either), or
    /// rebuild a missing, blank or half-repaired one; then re-index the
    /// builds found on disk. A no-op on a healthy database (the report
    /// records nothing done). Crash-safe and never renames the database —
    /// see [`ArtifactStore::repair`]. [`Apvm`](crate::Apvm) instances hold
    /// the cache open only while they build, so an idle one never stands in
    /// the way of a repair from any process.
    ///
    /// Returns `Ok(None)` when there is no cache — and then creates nothing.
    ///
    /// # Errors
    ///
    /// Those of [`CacheMaintenance::exists`], except that a lost database is
    /// what repair fixes; [`Error::Storage`] wrapping
    /// [`apvm_storage::Error::DatabaseInUse`] when another process (or a
    /// build running in this one) holds open a database file SQLite can no
    /// longer read — nothing is changed; retry once it is done (a readable
    /// but damaged database is reset under its users) — and otherwise when
    /// copying, resetting or re-filling fails, or the schema is newer than
    /// this build.
    pub fn repair(&self) -> Result<Option<RepairReport>> {
        match self.state()? {
            // Storage itself refuses a foreign directory.
            StoreState::Present | StoreState::Orphaned { .. } | StoreState::Foreign { .. } => {
                let (_store, report) = ArtifactStore::repair(&self.dir)?;
                Ok(Some(report))
            }
            // Missing, Empty — and any future state: never operate on it,
            // as `exists` decides.
            _ => Ok(None),
        }
    }

    /// Classify the directory — the checks every action starts with.
    fn state(&self) -> Result<StoreState> {
        if self.dir.as_os_str().is_empty() {
            return Err(Error::Config(
                "the cache directory path is empty".to_string(),
            ));
        }
        // Surfaced as `Error::Io` with its kind, so callers can classify it.
        let exists = self.dir.try_exists().map_err(|e| {
            Error::Io(io::Error::new(
                e.kind(),
                format!(
                    "cannot access cache directory '{}': {e}",
                    self.dir.display()
                ),
            ))
        })?;
        if !exists {
            // A symlink to nothing would be reported as "no cache", while
            // every build fails to create the cache there.
            if std::fs::symlink_metadata(&self.dir).is_ok() {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "the cache directory '{}' is a symbolic link to a missing target",
                        self.dir.display()
                    ),
                )));
            }
            return Ok(StoreState::Missing);
        }
        Ok(ArtifactStore::inspect(&self.dir)?)
    }

    /// Run `op` on the cache's store, or return `Ok(None)` — creating
    /// nothing — when there is no cache (including one removed meanwhile).
    ///
    /// # Errors
    ///
    /// Those of [`CacheMaintenance::exists`], of opening the store, and of
    /// `op`, all wrapped as [`Error::Storage`] where they come from storage.
    fn with_store<T>(
        &self,
        op: impl FnOnce(&ArtifactStore) -> apvm_storage::Result<T>,
    ) -> Result<Option<T>> {
        let opened = open_checked(
            || self.exists(),
            || Ok(ArtifactStore::open_existing(&self.dir)?),
        )?;
        match opened {
            Some(store) => Ok(Some(op(&store)?)),
            None => Ok(None),
        }
    }
}

/// Check that a cache exists, then open it — and when it is gone by then,
/// check again rather than report "no cache": it may have changed in
/// between (a repair began, leaving its marker; the database was removed),
/// and a cache needing repair must surface as the error `exists` returns.
/// Two rounds at most; `Ok(None)` when there is no cache.
///
/// # Errors
///
/// Those of `exists` and `open`.
fn open_checked<S>(
    mut exists: impl FnMut() -> Result<bool>,
    mut open: impl FnMut() -> Result<Option<S>>,
) -> Result<Option<S>> {
    for _round in 0..2 {
        if !exists()? {
            return Ok(None);
        }
        if let Some(store) = open()? {
            return Ok(Some(store));
        }
    }
    Ok(None)
}

// ============================================================================
// CleanRequest
// ============================================================================

/// What [`CacheMaintenance::clean`] removes — the `apvm cache clean` flags,
/// one field each. The default (no filters) removes everything.
///
/// Build it with [`CleanRequest::default`] and the chainable setters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanRequest {
    /// Only entries not used within this window, as a [`parse_duration`]
    /// spec such as `30d`. `None` = any age.
    pub older_than: Option<String>,
    /// Only this project's entries. `None` = every project.
    pub project: Option<String>,
    /// Which record kinds to remove: builds, releases, or both.
    pub target: CleanTarget,
    /// Report what would be removed without deleting anything.
    pub dry_run: bool,
}

impl CleanRequest {
    /// Set the age filter: a [`parse_duration`] spec, or `None` for any age.
    #[must_use]
    pub fn older_than(mut self, spec: Option<String>) -> Self {
        self.older_than = spec;
        self
    }

    /// Set the project filter, or `None` for every project.
    #[must_use]
    pub fn project(mut self, project: Option<String>) -> Self {
        self.project = project;
        self
    }

    /// Choose which record kinds to remove.
    #[must_use]
    pub fn target(mut self, target: CleanTarget) -> Self {
        self.target = target;
        self
    }

    /// Toggle dry-run mode.
    #[must_use]
    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// Resolve into validated storage [`CleanOptions`], measuring
    /// `older_than` back from `now`.
    ///
    /// Touches nothing on disk — which is what lets a bad request fail the
    /// same way whether or not the cache exists.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a malformed or out-of-range `older_than`
    /// (checked first); [`Error::Storage`] wrapping
    /// [`apvm_storage::Error::InvalidInput`] for an invalid `project`.
    pub fn to_options(&self, now: Timestamp) -> Result<CleanOptions> {
        let mut options = CleanOptions::default()
            .target(self.target)
            .dry_run(self.dry_run);
        if let Some(spec) = &self.older_than {
            options = options.older_than(cutoff(spec, now)?);
        }
        if let Some(project) = &self.project {
            options = options.project(project.clone());
        }
        options.validate()?;
        Ok(options)
    }
}

// ============================================================================
// Durations
// ============================================================================

/// The longest age [`parse_duration`] accepts, in seconds: as many as fit
/// into an `i64` of milliseconds, the unit of the times in the cache.
const MAX_AGE_SECS: u64 = i64::MAX.unsigned_abs() / 1000;

/// The earliest instant an age may reach back to, in Unix milliseconds:
/// -262143-01-01T00:00:00Z. Far before [`Timestamp::MIN`]; it only decides
/// which ages are "out of range", as in every released version.
const EARLIEST_MS: i64 = -8_334_601_228_800_000;

/// Parse a human duration like `30d`, `12h`, `2w`, `45m`. Units: `m`
/// minutes, `h` hours, `d` days, `w` weeks (`min`/`hr`/`day`/`wk` and their
/// plurals work too); surrounding whitespace is ignored.
///
/// # Errors
///
/// A human-readable message for a missing unit, an invalid amount, an
/// unknown unit, or an amount too large (more than `i64::MAX` milliseconds).
pub fn parse_duration(spec: &str) -> std::result::Result<Duration, String> {
    let spec = spec.trim();
    let split = spec
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("'{spec}' is missing a unit — use m, h, d, or w (e.g. 30d)"))?;
    let (number, unit) = spec.split_at(split);
    // Digits only, so never negative. `i64` decides which amounts are
    // "invalid" and which merely "out of range".
    let amount = number
        .parse::<i64>()
        .map_err(|_| format!("'{spec}' has an invalid amount"))?
        .unsigned_abs();
    let unit_secs = match unit {
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hrs" => 3_600,
        "d" | "day" | "days" => 86_400,
        "w" | "wk" | "wks" => 604_800,
        other => {
            return Err(format!(
                "unknown time unit '{other}' in '{spec}' — use m, h, d, or w"
            ));
        }
    };
    amount
        .checked_mul(unit_secs)
        .filter(|secs| *secs <= MAX_AGE_SECS)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("'{spec}' is out of range"))
}

/// `now − parse_duration(spec)`: entries last used before this instant are
/// "older than" the spec. [`Timestamp::MIN`], which nothing in the cache is
/// older than, when the duration reaches back further than that.
///
/// # Errors
///
/// [`Error::Config`] with [`parse_duration`]'s message, or the same "out of
/// range" message when the duration reaches past [`EARLIEST_MS`] — one
/// message for any duration that is too large.
fn cutoff(spec: &str, now: Timestamp) -> Result<Timestamp> {
    let age = parse_duration(spec).map_err(Error::Config)?;
    let within_reach = i64::try_from(age.as_millis())
        .ok()
        .and_then(|age_ms| now.as_millisecond().checked_sub(age_ms))
        .is_some_and(|reached_ms| reached_ms >= EARLIEST_MS);
    if !within_reach {
        return Err(Error::Config(format!("'{}' is out of range", spec.trim())));
    }
    Ok(now.checked_sub(age).unwrap_or(Timestamp::MIN))
}

#[cfg(test)]
mod tests {
    use super::*;
    use apvm_storage::{BuildMetadata, BuildSource, ReleaseMetadata, SourceArtifact};

    const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // ---- helpers ------------------------------------------------------------

    /// A temp root plus the path of a cache directory inside it that does
    /// not exist yet.
    fn temp_cache() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("cache");
        (root, dir)
    }

    /// A source file to copy into the store.
    fn source(name: &str) -> (tempfile::TempDir, SourceArtifact) {
        let src = tempfile::tempdir().unwrap();
        let path = src.path().join(name);
        std::fs::write(&path, b"artifact-bytes").unwrap();
        let artifact = SourceArtifact {
            variant_id: None,
            path,
            target_name: name.to_string(),
        };
        (src, artifact)
    }

    /// The metadata of version 1.0.0 of `project`, built now.
    fn build_metadata(project: &str, commit: &str) -> BuildMetadata {
        BuildMetadata::new(
            project,
            "1.0.0",
            BuildSource::PullRequest(1),
            commit,
            "develop".to_string(),
        )
    }

    /// Store a single-artifact build; returns the path of the stored
    /// artifact.
    fn store_build(dir: &Path, metadata: &BuildMetadata) -> PathBuf {
        let store = ArtifactStore::open(dir).unwrap();
        let (_src, artifact) = source(&format!("{}-1.0.0.zip", metadata.project));
        let stored = store.store(metadata, &[artifact]).unwrap();
        stored.build.artifacts[0].path.clone()
    }

    /// Store a single-artifact build last used `age` ago; returns the path
    /// of the stored artifact.
    fn seed_build(dir: &Path, project: &str, commit: &str, age: Duration) -> PathBuf {
        let metadata = build_metadata(project, commit).with_built_at(Timestamp::now() - age);
        store_build(dir, &metadata)
    }

    /// A cache with one build, last used eight days ago. The time goes into
    /// the database as a number: no date library is involved.
    fn cache_unused_for_eight_days() -> (tempfile::TempDir, CacheMaintenance) {
        let (root, dir) = temp_cache();
        store_build(&dir, &build_metadata("wp-rocket", COMMIT_A));
        let eight_days_ago = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            - std::time::Duration::from_secs(8 * 86_400);
        let changed = rusqlite::Connection::open(dir.join("apvm.db"))
            .unwrap()
            .execute(
                "UPDATE builds SET last_used_at_ms = ?1",
                [i64::try_from(eight_days_ago.as_millis()).unwrap()],
            )
            .unwrap();
        assert_eq!(changed, 1);
        let cache = CacheMaintenance::new(&dir);
        (root, cache)
    }

    /// How many builds a dry run finds unused for longer than `age`.
    fn builds_older_than(cache: &CacheMaintenance, age: &str) -> Result<u64> {
        let request = CleanRequest::default()
            .older_than(Some(age.to_string()))
            .dry_run(true);
        let report = cache.clean(&request)?.expect("cache exists");
        Ok(report.builds_deleted)
    }

    /// Cache a single-asset release.
    fn seed_release(dir: &Path, project: &str, tag: &str) {
        let store = ArtifactStore::open(dir).unwrap();
        let (_src, asset) = source(&format!("{project}-{tag}.zip"));
        store
            .store_release(&ReleaseMetadata::new(project, tag), &[asset])
            .unwrap();
    }

    /// Put a file SQLite rejects where the database belongs.
    fn corrupt_database(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("apvm.db"), b"not a sqlite database").unwrap();
    }

    /// Whether `err` is a corrupt-database storage error.
    fn is_corrupt(err: &Error) -> bool {
        matches!(
            err,
            Error::Storage(apvm_storage::Error::DatabaseCorrupted { .. })
        )
    }

    /// `(builds, releases)` currently recorded.
    fn counts(cache: &CacheMaintenance) -> (u64, u64) {
        let usage = cache.usage().unwrap().expect("cache exists");
        (usage.build_count, usage.release_count)
    }

    /// Every entry below `dir`, relative and sorted.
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

    /// Run every action; `exists`, then usage, clean, clear, gc, both verify
    /// modes and repair, each reduced to `Ok(is_some)` or its error.
    fn every_action(cache: &CacheMaintenance) -> Vec<(&'static str, Result<bool>)> {
        vec![
            ("exists", cache.exists()),
            ("usage", cache.usage().map(|r| r.is_some())),
            (
                "clean",
                cache.clean(&CleanRequest::default()).map(|r| r.is_some()),
            ),
            ("clear", cache.clear().map(|r| r.is_some())),
            ("gc", cache.gc(VerifyMode::Size).map(|r| r.is_some())),
            (
                "gc --checksum",
                cache.gc(VerifyMode::Checksum).map(|r| r.is_some()),
            ),
            (
                "verify",
                cache.verify(VerifyMode::Size).map(|r| r.is_some()),
            ),
            (
                "verify --checksum",
                cache.verify(VerifyMode::Checksum).map(|r| r.is_some()),
            ),
            ("repair", cache.repair().map(|r| r.is_some())),
        ]
    }

    // ---- parse_duration (moved from the CLI) ----------------------------------

    #[test]
    fn parse_duration_units() {
        assert_eq!(parse_duration("45m").unwrap(), Duration::from_mins(45));
        assert_eq!(parse_duration("12h").unwrap(), Duration::from_hours(12));
        assert_eq!(
            parse_duration("30d").unwrap(),
            Duration::from_secs(30 * 86_400)
        );
        assert_eq!(
            parse_duration("2w").unwrap(),
            Duration::from_secs(14 * 86_400)
        );
        assert_eq!(
            parse_duration(" 7d ").unwrap(),
            Duration::from_secs(7 * 86_400)
        );
    }

    #[test]
    fn parse_duration_rejects_bad_input() {
        assert!(parse_duration("30").is_err(), "missing unit");
        assert!(parse_duration("d").is_err(), "missing amount");
        assert!(parse_duration("30y").is_err(), "unknown unit");
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("").is_err());
        assert!(parse_duration("-5d").is_err(), "negative amount");
        // Absurd amounts must error, never panic.
        assert!(
            parse_duration("9223372036854775807m").is_err(),
            "overflowing amount"
        );
    }

    #[test]
    fn parse_duration_accepts_up_to_the_longest_age_and_no_more() {
        assert_eq!(parse_duration("0m").unwrap(), Duration::ZERO);
        // The largest amount of each unit within `i64::MAX` milliseconds.
        for (unit, unit_secs, most) in [
            ("m", 60, 153_722_867_280_912_u64),
            ("h", 3_600, 2_562_047_788_015),
            ("d", 86_400, 106_751_991_167),
            ("w", 604_800, 15_250_284_452),
        ] {
            assert_eq!(
                parse_duration(&format!("{most}{unit}")).unwrap(),
                Duration::from_secs(most * unit_secs)
            );
            let spec = format!("{}{unit}", most + 1);
            assert_eq!(
                parse_duration(&spec).unwrap_err(),
                format!("'{spec}' is out of range")
            );
        }
    }

    #[test]
    fn parse_duration_error_messages_are_exact() {
        // These messages are the shared CLI/library contract for bad input.
        let cases = [
            (
                "30",
                "'30' is missing a unit — use m, h, d, or w (e.g. 30d)",
            ),
            ("d", "'d' has an invalid amount"),
            ("30y", "unknown time unit 'y' in '30y' — use m, h, d, or w"),
            (
                "9223372036854775807m",
                "'9223372036854775807m' is out of range",
            ),
            (
                "9223372036854775808m",
                "'9223372036854775808m' has an invalid amount",
            ),
        ];
        for (spec, message) in cases {
            assert_eq!(parse_duration(spec).unwrap_err(), message, "{spec}");
        }
    }

    // ---- CleanRequest::to_options (pure) ------------------------------------

    #[test]
    fn to_options_maps_every_field() {
        let now = Timestamp::now();
        let options = CleanRequest::default()
            .older_than(Some("30d".to_string()))
            .project(Some("backwpup".to_string()))
            .target(CleanTarget::Releases)
            .dry_run(true)
            .to_options(now)
            .unwrap();
        assert_eq!(
            options.older_than,
            Some(now - Duration::from_hours(24 * 30))
        );
        assert_eq!(options.project.as_deref(), Some("backwpup"));
        assert_eq!(options.target, CleanTarget::Releases);
        assert!(options.dry_run);
    }

    #[test]
    fn default_request_is_an_unfiltered_clean() {
        let options = CleanRequest::default()
            .to_options(Timestamp::now())
            .unwrap();
        assert_eq!(options.older_than, None);
        assert_eq!(options.project, None);
        assert_eq!(options.target, CleanTarget::All);
        assert!(!options.dry_run);
    }

    #[test]
    fn to_options_reports_the_duration_error_before_the_project_error() {
        let err = CleanRequest::default()
            .older_than(Some("30y".to_string()))
            .project(Some("Bad/Name".to_string()))
            .to_options(Timestamp::now())
            .unwrap_err();
        assert!(
            matches!(&err, Error::Config(message) if message.contains("unknown time unit")),
            "{err}"
        );
    }

    #[test]
    fn to_options_rejects_an_age_reaching_past_the_earliest_instant() {
        // Parses, but lands before the earliest instant — reported like any
        // other too-large duration.
        let err = CleanRequest::default()
            .older_than(Some(" 100000000w ".to_string()))
            .to_options(Timestamp::now())
            .unwrap_err();
        assert!(
            matches!(&err, Error::Config(message) if message == "'100000000w' is out of range"),
            "{err}"
        );
    }

    // ---- cutoff (pure) -------------------------------------------------------

    #[test]
    fn cutoff_goes_back_from_now_by_the_exact_age() {
        let now = "2026-12-27T10:22:31.123456789Z".parse().unwrap();
        for (spec, expected) in [
            ("0m", "2026-12-27T10:22:31.123456789Z"),
            ("30d", "2026-11-27T10:22:31.123456789Z"),
            (" 2w ", "2026-12-13T10:22:31.123456789Z"),
            // Before 1970.
            ("20820d", "1969-12-26T10:22:31.123456789Z"),
        ] {
            let expected: Timestamp = expected.parse().unwrap();
            assert_eq!(cutoff(spec, now).unwrap(), expected, "{spec}");
        }
    }

    #[test]
    fn cutoff_reaches_back_to_the_earliest_instant_and_no_further() {
        // 2,316,000,000 hours before this instant is -262143-01-01T00:00:00Z.
        let spec = "2316000000h";
        let now: Timestamp = "2065-01-10T00:00:00Z".parse().unwrap();
        assert_eq!(cutoff(spec, now).unwrap(), Timestamp::MIN);

        let err = cutoff(spec, now - Duration::from_millis(1)).unwrap_err();
        assert!(
            matches!(&err, Error::Config(message) if message == "'2316000000h' is out of range"),
            "{err}"
        );
    }

    // ---- no cache: nothing created, invalid input still rejected --------------

    #[test]
    fn every_action_on_a_missing_cache_is_none_and_creates_nothing() {
        let (_root, dir) = temp_cache();
        let cache = CacheMaintenance::new(&dir);
        assert_eq!(cache.dir(), dir.as_path());
        for (action, outcome) in every_action(&cache) {
            assert!(matches!(outcome, Ok(false)), "{action}: {outcome:?}");
        }
        assert!(!dir.exists(), "no action may create the cache directory");
    }

    #[test]
    fn an_empty_directory_is_not_a_cache_and_stays_empty() {
        // Audit finding: read-only actions used to create a database here.
        let (_root, dir) = temp_cache();
        std::fs::create_dir_all(&dir).unwrap();
        let cache = CacheMaintenance::new(&dir);
        for (action, outcome) in every_action(&cache) {
            assert!(matches!(outcome, Ok(false)), "{action}: {outcome:?}");
        }
        assert!(tree(&dir).is_empty(), "no action may write into it");
    }

    #[test]
    fn invalid_clean_input_fails_even_without_a_cache() {
        let (_root, dir) = temp_cache();
        let cache = CacheMaintenance::new(&dir);

        let bad_age = CleanRequest::default().older_than(Some("30y".to_string()));
        let err = cache.clean(&bad_age).unwrap_err();
        assert!(matches!(err, Error::Config(_)), "{err}");

        let bad_project = CleanRequest::default().project(Some("Bad/Name".to_string()));
        let err = cache.clean(&bad_project).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Storage(apvm_storage::Error::InvalidInput {
                    what: "project",
                    ..
                })
            ),
            "{err}"
        );
        assert!(
            !dir.exists(),
            "validation must not create the cache directory"
        );
    }

    #[test]
    fn an_empty_path_is_rejected_rather_than_meaning_the_current_directory() {
        // The store would resolve "" to the working directory.
        let cache = CacheMaintenance::new("");
        for (action, outcome) in every_action(&cache) {
            assert!(
                matches!(&outcome, Err(Error::Config(message)) if message.contains("empty")),
                "{action}: {outcome:?}"
            );
        }
    }

    // Unix only: ENOTDIR for a path below a regular file is POSIX behavior;
    // other platforms may report such a path as not found.
    #[cfg(unix)]
    #[test]
    fn an_inaccessible_path_is_an_error_for_every_action() {
        let (root, _) = temp_cache();
        let file = root.path().join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let cache = CacheMaintenance::new(file.join("cache"));

        for (action, outcome) in every_action(&cache) {
            match outcome {
                Err(Error::Io(err)) => {
                    assert_eq!(err.kind(), io::ErrorKind::NotADirectory, "{action}");
                    assert!(
                        err.to_string().contains("cannot access cache directory"),
                        "{action}: {err}"
                    );
                }
                other => panic!("{action}: expected an I/O error, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_regular_file_is_not_a_cache() {
        let (root, _) = temp_cache();
        let file = root.path().join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let cache = CacheMaintenance::new(&file);
        for (action, outcome) in every_action(&cache) {
            assert!(
                matches!(outcome, Err(Error::Storage(apvm_storage::Error::Io { .. }))),
                "{action}: {outcome:?}"
            );
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
    }

    #[test]
    fn a_foreign_directory_is_refused_by_every_action_and_left_untouched() {
        // Audit finding: gc used to delete such data.
        let (_root, dir) = temp_cache();
        for rel in [
            "my-plugin/releases/1.0/important.txt",
            "tools/commits/2024/q1/r.md",
        ] {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"user data").unwrap();
        }
        let before = tree(&dir);
        let cache = CacheMaintenance::new(&dir);

        for (action, outcome) in every_action(&cache) {
            assert!(
                matches!(
                    &outcome,
                    Err(Error::Storage(apvm_storage::Error::ForeignDirectory { entry, .. }))
                        if entry == "my-plugin"
                ),
                "{action}: {outcome:?}"
            );
        }
        assert_eq!(tree(&dir), before, "nothing may be created or deleted");
    }

    #[test]
    fn a_lost_database_is_reported_and_repair_rebuilds_it() {
        let (_root, dir) = temp_cache();
        seed_build(&dir, "wp-rocket", COMMIT_A, Duration::ZERO);
        for name in ["apvm.db", "apvm.db-wal", "apvm.db-shm"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
        let cache = CacheMaintenance::new(&dir);

        let missing = |outcome: &Result<bool>| {
            matches!(
                outcome,
                Err(Error::Storage(apvm_storage::Error::MissingDatabase {
                    adoptable_builds: 1,
                    ..
                }))
            )
        };
        // `repair` runs last: every action before it must report the lost
        // database; repair itself rebuilds it.
        for (action, outcome) in every_action(&cache) {
            let expected = if action == "repair" {
                matches!(outcome, Ok(true))
            } else {
                missing(&outcome)
            };
            assert!(expected, "{action}: {outcome:?}");
        }
        assert_eq!(counts(&cache), (1, 0), "repair re-indexed the build");
    }

    // ---- actions on a seeded cache -----------------------------------------

    #[test]
    fn usage_counts_builds_and_releases_per_project() {
        let (_root, dir) = temp_cache();
        seed_build(&dir, "backwpup", COMMIT_A, Duration::ZERO);
        seed_release(&dir, "wp-rocket", "v3.17.4");

        let usage = CacheMaintenance::new(&dir).usage().unwrap().unwrap();
        assert_eq!((usage.build_count, usage.release_count), (1, 1));
        let projects: Vec<&str> = usage.projects.iter().map(|p| p.project.as_str()).collect();
        assert_eq!(projects, ["backwpup", "wp-rocket"]);
    }

    #[test]
    fn clean_honors_dry_run_age_project_and_target() {
        let (_root, dir) = temp_cache();
        seed_build(&dir, "backwpup", COMMIT_A, Duration::from_hours(24 * 30));
        seed_build(&dir, "wp-rocket", COMMIT_B, Duration::ZERO);
        seed_release(&dir, "wp-rocket", "v3.17.4");
        seed_release(&dir, "backwpup", "v5.7.6");
        let cache = CacheMaintenance::new(&dir);

        // A dry run selects everything but deletes nothing.
        let preview = cache
            .clean(&CleanRequest::default().dry_run(true))
            .unwrap()
            .unwrap();
        assert_eq!((preview.builds_deleted, preview.releases_deleted), (2, 2));
        assert!(preview.dry_run);
        assert_eq!(counts(&cache), (2, 2));

        // Age: only the build unused for 30 days goes.
        let aged = CleanRequest::default().older_than(Some("7d".to_string()));
        let report = cache.clean(&aged).unwrap().unwrap();
        assert_eq!((report.builds_deleted, report.releases_deleted), (1, 0));

        // Project + target: only wp-rocket's release goes — backwpup's stays.
        let scoped = CleanRequest::default()
            .project(Some("wp-rocket".to_string()))
            .target(CleanTarget::Releases);
        let report = cache.clean(&scoped).unwrap().unwrap();
        assert_eq!((report.builds_deleted, report.releases_deleted), (0, 1));
        assert_eq!(counts(&cache), (1, 1));

        // Project alone: the rest of wp-rocket goes, backwpup is untouched.
        let project = CleanRequest::default().project(Some("wp-rocket".to_string()));
        let report = cache.clean(&project).unwrap().unwrap();
        assert_eq!((report.builds_deleted, report.releases_deleted), (1, 0));
        assert_eq!(counts(&cache), (0, 1));
    }

    #[test]
    fn an_age_finds_exactly_the_builds_unused_for_longer() {
        let (_root, cache) = cache_unused_for_eight_days();
        for (age, found) in [
            ("0m", 1),
            // Each unit on both sides of eight days; an hour of margin.
            ("11460m", 1),
            ("11580m", 0),
            ("191h", 1),
            ("193h", 0),
            ("7d", 1),
            ("9d", 0),
            ("1w", 1),
            ("2w", 0),
        ] {
            assert_eq!(builds_older_than(&cache, age).unwrap(), found, "{age}");
        }
    }

    #[test]
    fn an_age_may_reach_back_to_the_earliest_instant_and_no_further() {
        // The earliest instant is the start of the year -262143. The limit
        // moves with the clock: 13783000w is accepted since 2013, 13785000w
        // is refused until 2051.
        let (_root, cache) = cache_unused_for_eight_days();
        for age in ["626000w", "999999w", "13783000w"] {
            assert_eq!(builds_older_than(&cache, age).unwrap(), 0, "{age}");
        }
        for age in [
            "13785000w",
            "100000000w",
            // The last amount of minutes `parse_duration` can represent, and
            // the next: the same message on both sides.
            "153722867280912m",
            "153722867280913m",
            "9223372036854775807m",
        ] {
            let err = builds_older_than(&cache, age).unwrap_err();
            let expected = format!("'{age}' is out of range");
            assert!(
                matches!(&err, Error::Config(message) if *message == expected),
                "{err}"
            );
        }
        let err = builds_older_than(&cache, "99999999999999999999d").unwrap_err();
        assert!(
            matches!(&err, Error::Config(message)
                if message == "'99999999999999999999d' has an invalid amount"),
            "{err}"
        );
    }

    #[test]
    fn clear_removes_everything() {
        let (_root, dir) = temp_cache();
        seed_build(&dir, "backwpup", COMMIT_A, Duration::ZERO);
        seed_release(&dir, "backwpup", "v5.7.6");
        let cache = CacheMaintenance::new(&dir);

        let report = cache.clear().unwrap().unwrap();
        assert_eq!((report.builds_deleted, report.releases_deleted), (1, 1));
        assert_eq!(counts(&cache), (0, 0));
    }

    #[test]
    fn gc_drops_records_whose_directory_vanished() {
        let (_root, dir) = temp_cache();
        let artifact = seed_build(&dir, "wp-rocket", COMMIT_A, Duration::ZERO);
        std::fs::remove_dir_all(artifact.parent().unwrap()).unwrap();
        let cache = CacheMaintenance::new(&dir);

        let report = cache.gc(VerifyMode::Size).unwrap().unwrap();
        assert_eq!(report.stale_build_rows, 1);
        assert_eq!(counts(&cache), (0, 0));
    }

    #[test]
    fn gc_removes_what_verify_reports_at_the_same_depth() {
        let (_root, dir) = temp_cache();
        let artifact = seed_build(&dir, "wp-rocket", COMMIT_A, Duration::ZERO);
        let mut bytes = std::fs::read(&artifact).unwrap();
        bytes[0] ^= 0xFF; // same size: only a checksum pass sees it
        std::fs::write(&artifact, &bytes).unwrap();
        let cache = CacheMaintenance::new(&dir);

        let report = cache.gc(VerifyMode::Size).unwrap().unwrap();
        assert_eq!(report.damaged_artifacts, 0);
        assert_eq!(
            cache.verify(VerifyMode::Checksum).unwrap().unwrap().len(),
            1
        );

        let report = cache.gc(VerifyMode::Checksum).unwrap().unwrap();
        assert_eq!(report.damaged_artifacts, 1);
        assert!(!artifact.exists());
        assert!(
            cache
                .verify(VerifyMode::Checksum)
                .unwrap()
                .unwrap()
                .is_empty()
        );
        assert_eq!(counts(&cache), (0, 0));
    }

    #[test]
    fn verify_depth_follows_the_mode() {
        let (_root, dir) = temp_cache();
        let artifact = seed_build(&dir, "wp-rocket", COMMIT_A, Duration::ZERO);
        // Same-size corruption: invisible to a size check, caught by checksums.
        let mut bytes = std::fs::read(&artifact).unwrap();
        bytes[0] ^= 0xFF;
        std::fs::write(&artifact, &bytes).unwrap();
        let cache = CacheMaintenance::new(&dir);

        assert!(cache.verify(VerifyMode::Size).unwrap().unwrap().is_empty());
        let issues = cache.verify(VerifyMode::Checksum).unwrap().unwrap();
        assert_eq!(issues.len(), 1);
        assert!(matches!(
            issues[0].problem,
            VerifyProblem::ChecksumMismatch { .. }
        ));
    }

    // ---- corruption and repair ----------------------------------------------

    #[test]
    fn a_corrupt_database_is_returned_untouched_until_repaired() {
        let (_root, dir) = temp_cache();
        corrupt_database(&dir);
        let cache = CacheMaintenance::new(&dir);

        assert!(is_corrupt(&cache.usage().unwrap_err()));
        assert!(is_corrupt(
            &cache.clean(&CleanRequest::default()).unwrap_err()
        ));
        assert!(is_corrupt(&cache.clear().unwrap_err()));
        assert!(is_corrupt(&cache.gc(VerifyMode::Size).unwrap_err()));
        assert!(is_corrupt(&cache.verify(VerifyMode::Size).unwrap_err()));
        assert_eq!(
            std::fs::read(dir.join("apvm.db")).unwrap(),
            b"not a sqlite database",
            "the corrupt file must be left exactly as it was"
        );

        let report = cache.repair().unwrap().unwrap();
        assert!(report.quarantined_database.is_some());
        assert_eq!(counts(&cache), (0, 0), "the cache is usable again");
    }

    #[test]
    fn repair_adopts_builds_left_on_disk() {
        // The offline seeding path the Node tests rely on: a garbage database
        // next to a build directory, in a directory marked as a cache by its
        // lock file, makes repair re-index that build.
        let (_root, dir) = temp_cache();
        let build_dir = dir.join("wp-rocket/commits/3.17.4/aaaaaaa");
        std::fs::create_dir_all(&build_dir).unwrap();
        std::fs::write(build_dir.join("wp-rocket-3.17.4.zip"), b"zip-bytes").unwrap();
        corrupt_database(&dir);
        std::fs::write(dir.join(".apvm.lock"), b"").unwrap();
        let cache = CacheMaintenance::new(&dir);

        let report = cache.repair().unwrap().unwrap();
        assert_eq!((report.builds_adopted, report.artifacts_adopted), (1, 1));
        assert_eq!(counts(&cache), (1, 0));
    }

    #[test]
    fn repair_never_adopts_builds_without_the_lock_file() {
        // Audit: the same layout without `.apvm.lock` is someone else's
        // directory with a stray `apvm.db`; adopting it let gc delete the
        // rest of that directory.
        let (_root, dir) = temp_cache();
        let build_dir = dir.join("wp-rocket/commits/3.17.4/aaaaaaa");
        std::fs::create_dir_all(&build_dir).unwrap();
        std::fs::write(build_dir.join("wp-rocket-3.17.4.zip"), b"zip-bytes").unwrap();
        corrupt_database(&dir);
        let cache = CacheMaintenance::new(&dir);

        let err = cache.repair().unwrap_err();
        assert!(
            matches!(
                err,
                Error::Storage(apvm_storage::Error::ForeignDirectory { .. })
            ),
            "{err:?}"
        );
        assert!(!dir.join(".apvm.lock").exists());
        assert_eq!(
            std::fs::read(dir.join("apvm.db")).unwrap(),
            b"not a sqlite database"
        );
    }

    #[test]
    fn repair_leaves_a_healthy_cache_alone() {
        let (_root, dir) = temp_cache();
        seed_build(&dir, "wp-rocket", COMMIT_A, Duration::ZERO);
        let cache = CacheMaintenance::new(&dir);

        let report = cache.repair().unwrap().unwrap();
        assert!(report.quarantined_database.is_none());
        assert!(!report.rebuilt_missing_database);
        assert_eq!(counts(&cache), (1, 0));
    }

    /// Scripted `exists` / `open` outcomes for [`open_checked`], in order.
    fn scripted<T>(outcomes: Vec<T>) -> impl FnMut() -> T {
        let mut outcomes = outcomes.into_iter();
        move || outcomes.next().expect("called more often than scripted")
    }

    #[test]
    fn a_cache_that_changes_before_it_opens_is_checked_again() {
        // Audit C2: a repair starting between the check and the open (its
        // marker makes the open find no database) was reported as "no
        // cache" — `exists: false` to Node — instead of "needs repair".
        let missing = || {
            Error::Storage(apvm_storage::Error::MissingDatabase {
                path: PathBuf::from("/c"),
                adoptable_builds: 1,
            })
        };
        let opened = open_checked(
            scripted(vec![Ok(true), Err(missing())]),
            scripted(vec![Ok(None::<()>)]),
        );
        assert!(
            matches!(
                opened,
                Err(Error::Storage(apvm_storage::Error::MissingDatabase { .. }))
            ),
            "{opened:?}"
        );
        // Opened on the second round, or gone for good.
        assert_eq!(
            open_checked(
                scripted(vec![Ok(true), Ok(true)]),
                scripted(vec![Ok(None), Ok(Some(7))])
            )
            .unwrap(),
            Some(7)
        );
        assert_eq!(
            open_checked(
                scripted(vec![Ok(true), Ok(false)]),
                scripted(vec![Ok(None::<()>)])
            )
            .unwrap(),
            None
        );
        // A cache that keeps vanishing is no cache after two rounds.
        assert_eq!(
            open_checked(
                scripted(vec![Ok(true), Ok(true)]),
                scripted(vec![Ok(None::<()>), Ok(None)])
            )
            .unwrap(),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_an_error_not_an_empty_cache() {
        // Audit N3: it read as "no cache", while every build failed to
        // create the cache there.
        let (root, dir) = temp_cache();
        std::os::unix::fs::symlink(root.path().join("gone"), &dir).unwrap();
        let cache = CacheMaintenance::new(&dir);
        for outcome in [cache.exists().map(|_| ()), cache.repair().map(|_| ())] {
            assert!(
                matches!(&outcome, Err(Error::Io(err)) if err.kind() == io::ErrorKind::NotFound
                    && err.to_string().contains("symbolic link to a missing target")),
                "{outcome:?}"
            );
        }
        assert!(!root.path().join("gone").exists());
    }

    #[test]
    fn opens_checks_the_database_without_reading_its_rows() {
        let (_root, dir) = temp_cache();
        let cache = CacheMaintenance::new(&dir);
        assert!(!cache.opens().unwrap(), "no cache");
        assert!(!dir.exists(), "nothing is created");

        seed_build(&dir, "wp-rocket", COMMIT_A, Duration::ZERO);
        assert!(cache.opens().unwrap());
        // Rows that cannot be read back (`usage` fails) still open.
        rusqlite::Connection::open(dir.join("apvm.db"))
            .unwrap()
            .execute("UPDATE builds SET built_at_ms = ?1", [i64::MAX])
            .unwrap();
        assert!(cache.usage().is_err());
        assert!(cache.opens().unwrap());

        corrupt_database(&dir);
        assert!(matches!(
            cache.opens(),
            Err(Error::Storage(
                apvm_storage::Error::DatabaseCorrupted { .. }
            ))
        ));
    }

    #[test]
    fn the_handle_is_send_and_sync() {
        // The Node bindings run actions inside `spawn_blocking`.
        /// Compiles only for `Send + Sync + 'static` types.
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<CacheMaintenance>();
        assert_send_sync::<CleanRequest>();
    }
}

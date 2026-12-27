//! The [`ArtifactStore`]: open the store, put builds in, get builds out.
//!
//! # Consistency model
//!
//! The invariant is **"database row ⇒ files on disk"**:
//!
//! - `store()` copies files first (atomically) and commits metadata last —
//!   a crash mid-store leaves at most invisible files, never a dangling
//!   record.
//! - deletes remove metadata first and files second — a crash mid-delete
//!   leaves at most orphan files, never a record pointing at nothing.
//!
//! Orphans from either direction are reclaimed by
//! [`ArtifactStore::gc`](crate::ArtifactStore::gc). Read paths additionally
//! verify presence + size of every file before reporting a cache hit, so
//! even externally deleted files degrade to a clean cache miss.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::Connection;

use crate::db::{self, OpenMode};
use crate::error::{Error, IoContext, Result};
use crate::fsx::{self, FileDigest};
use crate::layout::{self, StoreState};
use crate::lock::StoreLock;
use crate::paths;
use crate::types::{
    BuildMetadata, BuildSource, SourceArtifact, SourceLink, StoreResult, StoredArtifact,
    StoredBuild,
};

/// Tuning knobs for [`ArtifactStore::open_with`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct StoreOptions {
    /// How long concurrent processes wait on a busy database before failing
    /// (SQLite `busy_timeout`). Default: 5 seconds. Capped at `i32::MAX`
    /// milliseconds (about 24.8 days), the most SQLite accepts.
    pub busy_timeout: Duration,
    /// `true` fsyncs the database on every commit (`synchronous = FULL`);
    /// the default `false` uses `NORMAL`, which in WAL mode still guarantees
    /// integrity across power loss and can at worst roll back the very last
    /// transaction — the right trade-off for a rebuildable cache.
    pub full_durability: bool,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            busy_timeout: Duration::from_secs(5),
            full_durability: false,
        }
    }
}

impl StoreOptions {
    /// SQLite `busy_timeout` in milliseconds, saturating at `i32::MAX`:
    /// SQLite silently treats any larger value as 0, which disables waiting.
    pub(crate) fn busy_timeout_ms(&self) -> u64 {
        let max = u64::from(i32::MAX.unsigned_abs());
        u64::try_from(self.busy_timeout.as_millis()).map_or(max, |ms| ms.min(max))
    }
}

/// SQLite-backed store for build artifacts and cached release assets.
///
/// All metadata lives in `{base_dir}/apvm.db`; artifact files live under
/// `{base_dir}/{project}/commits/{version}/{commit}/` and
/// `{base_dir}/{project}/releases/{tag}/`. Directory paths are recorded
/// relative to `base_dir`, so the store survives being moved.
///
/// The store is `Send + Sync`; methods take `&self` and serialize database
/// access internally. All I/O is blocking — from async code, wrap calls in
/// `tokio::task::spawn_blocking`.
#[derive(Debug)]
pub struct ArtifactStore {
    pub(crate) base_dir: PathBuf,
    pub(crate) db_path: PathBuf,
    pub(crate) conn: Mutex<Connection>,
    /// Identity of the database file `conn` is bound to (see
    /// [`ArtifactStore::is_current`]).
    db_file: db::FileId,
}

impl ArtifactStore {
    /// Open (creating if needed) the store at `base_dir` with default
    /// [`StoreOptions`].
    ///
    /// A store is only ever created in a missing directory or a vacant one —
    /// holding nothing but operating-system metadata files (`.DS_Store`,
    /// `Thumbs.db`, `desktop.ini`) and the store's own files — never over or
    /// beside content it does not own: `gc` could later delete store-shaped
    /// data someone else puts in a shared directory.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the directory cannot be inspected or created,
    /// [`Error::ForeignDirectory`] if it holds someone else's data — or
    /// anything at all, when a store would be created there,
    /// [`Error::MissingDatabase`] if its database was lost (see
    /// [`ArtifactStore::repair`]), [`Error::DatabaseCorrupted`] if the
    /// database file is damaged (see [`ArtifactStore::repair`]),
    /// [`Error::UnsupportedSchema`] if it was written by a newer apvm.
    pub fn open(base_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with(base_dir, StoreOptions::default())
    }

    /// Open (creating if needed) the store at `base_dir` with explicit
    /// options. See [`ArtifactStore::open`] for the error contract.
    pub fn open_with(base_dir: impl Into<PathBuf>, options: StoreOptions) -> Result<Self> {
        let base_dir = absolute(base_dir.into())?;
        if let Some(store) = Self::open_present(&base_dir, &options)? {
            return Ok(store);
        }
        Self::create(base_dir, &options, &mut || {})
    }

    /// Open the store at `base_dir` only if one exists — never creating a
    /// directory or a database file. `Ok(None)` unless
    /// [`ArtifactStore::inspect`] reports [`StoreState::Present`], or when
    /// the database disappears between that check and the open.
    ///
    /// # Errors
    ///
    /// As for [`ArtifactStore::open`], except that it never refuses: a
    /// directory that is not a present store is simply `Ok(None)`.
    pub fn open_existing(base_dir: impl Into<PathBuf>) -> Result<Option<Self>> {
        Self::open_present(&absolute(base_dir.into())?, &StoreOptions::default())
    }

    /// Open the database if one is present, never creating it. `Ok(None)`
    /// when there is none — including one removed between the check and the
    /// open.
    fn open_present(base_dir: &Path, options: &StoreOptions) -> Result<Option<Self>> {
        if layout::inspect(base_dir)? != StoreState::Present {
            return Ok(None);
        }
        let db_path = base_dir.join(paths::DB_FILE_NAME);
        let opened = db::open(
            &db_path,
            options.busy_timeout_ms(),
            options.full_durability,
            OpenMode::ExistingOnly,
        );
        match opened {
            Ok((conn, file)) => Ok(Some(Self::from_parts(base_dir, db_path, conn, file))),
            Err(_) if matches!(db_path.try_exists(), Ok(false)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Initialize the store in a missing or vacant directory. The database
    /// is only ever created under the store lock, after re-checking there,
    /// so creation races neither another creator nor a repair (which holds
    /// the lock while it rebuilds). `before_vacancy_check` runs between the
    /// first classification and the vacancy check; tests use it to create a
    /// store there meanwhile.
    fn create(
        base_dir: PathBuf,
        options: &StoreOptions,
        before_vacancy_check: &mut dyn FnMut(),
    ) -> Result<Self> {
        // Before touching anything: even the lock file would make someone
        // else's directory look like a store. A lost database (`Orphaned`) is
        // ours, and may only be a repair in progress (its marker, or a lost
        // database it is about to create): decide that under the lock, which
        // repair holds.
        match layout::inspect(&base_dir)? {
            StoreState::Orphaned { .. } => {}
            state => {
                refuse_unowned(&base_dir, state)?;
                before_vacancy_check();
                if let Err(occupied) = refuse_occupied(&base_dir) {
                    // Another process may have created the store — and
                    // stored a build in it — since the check above: that
                    // occupant is a store's, so open it.
                    return Self::open_present(&base_dir, options)?.ok_or(occupied);
                }
            }
        }
        std::fs::create_dir_all(&base_dir)
            .io_ctx(|| format!("failed to create store directory {}", base_dir.display()))?;
        let _lock = StoreLock::acquire(&base_dir)?;
        refuse_unowned(&base_dir, layout::inspect(&base_dir)?)?;
        let db_path = base_dir.join(paths::DB_FILE_NAME);
        let (conn, file) = db::open(
            &db_path,
            options.busy_timeout_ms(),
            options.full_durability,
            OpenMode::CreateIfMissing,
        )?;
        Ok(Self::from_parts(&base_dir, db_path, conn, file))
    }

    /// Assemble a store around an opened connection bound to `file`.
    pub(crate) fn from_parts(
        base_dir: &Path,
        db_path: PathBuf,
        conn: Connection,
        file: db::FileId,
    ) -> Self {
        Self {
            base_dir: base_dir.to_path_buf(),
            db_path,
            conn: Mutex::new(conn),
            db_file: file,
        }
    }

    /// Classify `base_dir` without touching it: missing, empty, a store, a
    /// store whose database was lost, or someone else's directory. See
    /// [`StoreState`].
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when `base_dir` cannot be inspected or is not a
    /// directory.
    pub fn inspect(base_dir: impl AsRef<Path>) -> Result<StoreState> {
        layout::inspect(base_dir.as_ref())
    }

    /// The store's base directory.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Path of the metadata database file.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Whether the database file at [`db_path`](Self::db_path) is still the
    /// one this handle opened.
    ///
    /// `false` once that file was renamed aside (as older apvm versions'
    /// repair did), deleted, or replaced: the handle then reads and writes a
    /// file the store no longer uses, so open the store again. A
    /// [`repair`] keeps it `true`: it resets the file in place. Long-lived
    /// holders check this before relying on the handle. On Windows an open
    /// database cannot be renamed or deleted, so there it only reports
    /// whether the file still exists.
    ///
    /// [`repair`]: ArtifactStore::repair
    pub fn is_current(&self) -> bool {
        db::file_id(&self.db_path) == Some(self.db_file)
    }

    /// Refuse to mutate through a handle that is not
    /// [current](Self::is_current) — its writes would land in a database the
    /// store no longer uses — or while an interrupted repair's marker says
    /// the index is incomplete: repair resets the file in place, so a handle
    /// opened before it stays current, and its gc would delete every build
    /// the half-filled index does not list. Called with the store lock held,
    /// so no repair runs meanwhile.
    ///
    /// # Errors
    ///
    /// [`Error::StaleHandle`] when the handle is not current;
    /// [`Error::MissingDatabase`] while a repair marker remains.
    pub(crate) fn ensure_current(&self) -> Result<()> {
        if !self.is_current() {
            return Err(Error::StaleHandle {
                path: self.db_path.clone(),
            });
        }
        if std::fs::symlink_metadata(self.base_dir.join(paths::REPAIR_MARKER_NAME)).is_ok() {
            return Err(Error::MissingDatabase {
                path: self.base_dir.clone(),
                adoptable_builds: layout::count_adoptable_builds(&self.base_dir),
            });
        }
        Ok(())
    }

    /// Lock the connection. A poisoned mutex is recovered rather than
    /// propagated: SQLite transactions guarantee the database itself is
    /// consistent even if a previous holder panicked mid-operation.
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ========================================================================
    // Storing builds
    // ========================================================================

    /// Store a build's artifacts and link its source, idempotently.
    ///
    /// Re-storing the same build (same project + version + prefix-compatible
    /// commit) is cheap: files already present with the recorded size are
    /// reused, damaged or missing ones are re-copied (self-healing), and the
    /// source link is refreshed. Storing a longer commit hash than before
    /// upgrades the recorded hash.
    ///
    /// Files are copied before metadata is committed, so a crash can never
    /// produce a record without its files.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] for malformed metadata or duplicate/unsafe
    /// filenames, [`Error::SourceFileMissing`] if an input file does not
    /// exist or is the store's own damaged copy, [`Error::StaleHandle`] if
    /// this handle's database was replaced,
    /// [`Error::Io`]/[`Error::Database`] for I/O and SQLite failures.
    /// A stored filename that differs only in case from a recorded one
    /// replaces that record (one file on a case-insensitive filesystem).
    pub fn store(
        &self,
        metadata: &BuildMetadata,
        artifacts: &[SourceArtifact],
    ) -> Result<StoreResult> {
        let commit = validate_build_metadata(metadata)?;
        validate_artifact_inputs(artifacts)?;

        let _lock = StoreLock::acquire(&self.base_dir)?;
        self.ensure_current()?;
        let now = Timestamp::now();

        // Resolve identity and any already-recorded artifacts (short borrow).
        let (existing, known_artifacts, dir_rel) = {
            let conn = self.conn();
            match find_compatible_row(&conn, &metadata.project, &metadata.version, &commit)? {
                Some(row) => {
                    let known = db::builds::artifacts_for(&conn, row.id)?;
                    let dir_rel = row.dir_rel.clone();
                    (Some(row), known, dir_rel)
                }
                None => {
                    let dir_rel =
                        pick_build_dir(&conn, &metadata.project, &metadata.version, &commit)?;
                    (None, Vec::new(), dir_rel)
                }
            }
        };
        let dir_abs = write_dir(&self.base_dir, &dir_rel)?;

        // Copy phase — the database stays unlocked while files stream in.
        let (records, newly_stored, reused) =
            copy_artifacts(artifacts, &dir_abs, &known_artifacts)?;
        let names: Vec<&str> = records.iter().map(|(_, name, _)| name.as_str()).collect();
        let replaced = case_variants(&known_artifacts, &names);

        // Metadata phase — one transaction covers row + artifacts + source.
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let build_id = match &existing {
            Some(row) => {
                if commit.len() > row.commit.len() {
                    db::builds::update_commit_hash(&tx, row.id, &commit)?;
                }
                db::builds::touch(&tx, row.id, db::to_ms(now))?;
                row.id
            }
            None => {
                let built_at_ms = db::to_ms(metadata.built_at.unwrap_or(now));
                db::builds::insert(
                    &tx,
                    &metadata.project,
                    &metadata.version,
                    &commit,
                    &dir_rel,
                    built_at_ms,
                )?
            }
        };
        for filename in &replaced {
            db::builds::delete_artifact(&tx, build_id, filename)?;
        }
        for (variant, filename, digest) in &records {
            db::builds::upsert_artifact(
                &tx,
                build_id,
                variant.as_deref(),
                filename,
                db::size_to_db(digest.size_bytes)?,
                &digest.sha256,
            )?;
        }
        db::builds::upsert_source(
            &tx,
            build_id,
            metadata.source.kind(),
            &metadata.source.reference(),
            metadata.branch.as_deref(),
            db::to_ms(now),
        )?;
        tx.commit()?;

        let build = self.assemble_build(&conn, build_id)?;
        Ok(StoreResult {
            build,
            newly_stored,
            reused,
        })
    }

    // ========================================================================
    // Finding builds (cache decisions: health-checked, usage-touching)
    // ========================================================================

    /// Find a healthy build by commit (short or full SHA) at an exact
    /// version. Returns `None` when nothing is cached **or** when the cached
    /// files are damaged — either way the caller should rebuild, and the
    /// next [`ArtifactStore::store`] heals the entry.
    pub fn find_by_commit(
        &self,
        project: &str,
        version: &str,
        commit: &str,
    ) -> Result<Option<StoredBuild>> {
        paths::validate_project(project)?;
        paths::validate_version(version)?;
        let commit = paths::validate_commit(commit)?;
        let conn = self.conn();
        let rows = db::builds::by_commit(&conn, project, &commit, Some(version))?;
        self.first_healthy(&conn, rows)
    }

    /// Find a healthy build by commit across **all** versions of a project,
    /// newest first. Useful when the caller does not care which version the
    /// commit was built as.
    pub fn find_commit_in_versions(
        &self,
        project: &str,
        commit: &str,
    ) -> Result<Option<StoredBuild>> {
        paths::validate_project(project)?;
        let commit = paths::validate_commit(commit)?;
        let conn = self.conn();
        let rows = db::builds::by_commit(&conn, project, &commit, None)?;
        self.first_healthy(&conn, rows)
    }

    /// All healthy builds a source has been linked to, most recently linked
    /// first. Damaged builds are skipped with a warning.
    pub fn find_by_source(&self, project: &str, source: &BuildSource) -> Result<Vec<StoredBuild>> {
        paths::validate_project(project)?;
        let conn = self.conn();
        let rows = db::builds::by_source(&conn, project, source.kind(), &source.reference())?;
        let now_ms = db::to_ms(Timestamp::now());
        let mut builds = Vec::new();
        for row in rows {
            match self.build_from_row(&conn, &row) {
                Ok(build) if artifacts_healthy(&build) => {
                    touch_build_quiet(&conn, row.id, now_ms);
                    builds.push(build);
                }
                Ok(build) => {
                    tracing::warn!(
                        project,
                        commit = %build.commit,
                        "cached build failed health check; skipping"
                    );
                }
                Err(err) => tracing::warn!(project, error = %err, "skipping unreadable build row"),
            }
        }
        Ok(builds)
    }

    /// The most recently linked healthy build for a source, if any.
    pub fn find_latest_by_source(
        &self,
        project: &str,
        source: &BuildSource,
    ) -> Result<Option<StoredBuild>> {
        paths::validate_project(project)?;
        let conn = self.conn();
        let rows = db::builds::by_source(&conn, project, source.kind(), &source.reference())?;
        self.first_healthy(&conn, rows)
    }

    /// Variant ids already stored **and healthy on disk** for a build
    /// (`None` = the variant-less artifact of single-output plugins).
    /// Returns an empty vector when the build is not cached at all.
    pub fn get_existing_variants(
        &self,
        project: &str,
        version: &str,
        commit: &str,
    ) -> Result<Vec<Option<String>>> {
        paths::validate_project(project)?;
        paths::validate_version(version)?;
        let commit = paths::validate_commit(commit)?;
        let conn = self.conn();
        let Some(row) = find_compatible_row(&conn, project, version, &commit)? else {
            return Ok(Vec::new());
        };
        let build = self.build_from_row(&conn, &row)?;
        let mut variants: Vec<Option<String>> = Vec::new();
        for artifact in &build.artifacts {
            let healthy = fsx::file_size(&artifact.path) == Some(artifact.size_bytes);
            if healthy && !variants.contains(&artifact.variant_id) {
                variants.push(artifact.variant_id.clone());
            }
        }
        Ok(variants)
    }

    // ========================================================================
    // Listing (inventory: no health filtering, no usage touching)
    // ========================================================================

    /// Every project with at least one build or cached release, sorted.
    pub fn list_projects(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        Ok(db::maintenance::projects(&conn)?)
    }

    /// Versions a project has builds for, newest first.
    pub fn list_versions(&self, project: &str) -> Result<Vec<String>> {
        paths::validate_project(project)?;
        let conn = self.conn();
        let mut versions = db::builds::distinct_versions(&conn, project)?;
        versions.sort_by(|a, b| paths::cmp_versions(b, a));
        Ok(versions)
    }

    /// Inventory of stored builds, optionally filtered by project and
    /// version, newest first. Unreadable rows are skipped with a warning so
    /// one corrupt record cannot hide the rest of the inventory.
    pub fn list_builds(
        &self,
        project: Option<&str>,
        version: Option<&str>,
    ) -> Result<Vec<StoredBuild>> {
        if let Some(project) = project {
            paths::validate_project(project)?;
        }
        if let Some(version) = version {
            paths::validate_version(version)?;
        }
        let conn = self.conn();
        let rows = db::builds::list(&conn, project, version)?;
        let mut builds = Vec::with_capacity(rows.len());
        for row in rows {
            match self.build_from_row(&conn, &row) {
                Ok(build) => builds.push(build),
                Err(err) => tracing::warn!(error = %err, "skipping unreadable build row"),
            }
        }
        Ok(builds)
    }

    // ========================================================================
    // Deleting builds
    // ========================================================================

    /// Delete one build (metadata first, then files). Returns `false` when
    /// no matching build exists.
    ///
    /// # Errors
    ///
    /// [`Error::StaleHandle`] if this handle's database was replaced.
    /// [`Error::Io`] if the artifact directory could not be removed — the
    /// metadata is already gone by then, so the files are orphans and the
    /// next [`ArtifactStore::gc`](crate::ArtifactStore::gc) reclaims them.
    /// A directory outside the store layout, behind a symlink, or still
    /// named by another record is left on disk.
    pub fn delete_build(&self, project: &str, version: &str, commit: &str) -> Result<bool> {
        paths::validate_project(project)?;
        paths::validate_version(version)?;
        let commit = paths::validate_commit(commit)?;

        let _lock = StoreLock::acquire(&self.base_dir)?;
        self.ensure_current()?;
        let (row, shared) = {
            let conn = self.conn();
            let Some(row) = find_compatible_row(&conn, project, version, &commit)? else {
                return Ok(false);
            };
            db::builds::delete(&conn, row.id)?;
            let shared = db::maintenance::dir_in_use(&conn, &row.dir_rel)?;
            (row, shared)
        };
        if !shared {
            self.remove_record_dir(&row.dir_rel)?;
        }
        Ok(true)
    }

    /// Remove the directory of a record that was just dropped, then its
    /// emptied parents. Only a store-produced directory reached without
    /// symlinks is removed ([`layout::owned_dir`]); a tampered or redirected
    /// one is left on disk (the record is gone either way).
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the directory cannot be inspected or removed.
    pub(crate) fn remove_record_dir(&self, dir_rel: &str) -> Result<()> {
        let owned = layout::owned_dir(&self.base_dir, dir_rel)
            .io_ctx(|| format!("cannot inspect record directory {dir_rel}"))?;
        let Some(dir_abs) = owned else {
            tracing::warn!(
                dir_rel,
                "record directory is outside the store layout or behind a symlink; left on disk"
            );
            return Ok(());
        };
        fsx::remove_dir_all_if_exists(&dir_abs)?;
        if let Some(parent) = dir_abs.parent() {
            fsx::remove_empty_parents(parent, &self.base_dir);
        }
        Ok(())
    }

    // ========================================================================
    // Internal assembly helpers
    // ========================================================================

    /// Load a full [`StoredBuild`] by row id.
    pub(crate) fn assemble_build(&self, conn: &Connection, id: i64) -> Result<StoredBuild> {
        let row = db::builds::get(conn, id)?.ok_or_else(|| Error::Data {
            details: format!("build row {id} disappeared mid-operation"),
        })?;
        self.build_from_row(conn, &row)
    }

    /// Convert a database row (plus its artifacts and sources) into the
    /// public [`StoredBuild`] with absolute paths and UTC timestamps.
    ///
    /// # Errors
    ///
    /// [`Error::Data`] for a row the store could not have written — e.g. a
    /// tampered directory or filename that would lead outside the store —
    /// and for out-of-range values; [`Error::Database`] for SQLite failures.
    pub(crate) fn build_from_row(
        &self,
        conn: &Connection,
        row: &db::BuildRow,
    ) -> Result<StoredBuild> {
        let dir = record_dir(&self.base_dir, &row.dir_rel)?;

        let mut artifacts = Vec::new();
        for artifact in db::builds::artifacts_for(conn, row.id)? {
            check_record_filename(&artifact.filename)?;
            artifacts.push(StoredArtifact {
                path: dir.join(&artifact.filename),
                variant_id: artifact.variant,
                size_bytes: db::size_from_db(artifact.size_bytes)?,
                sha256: artifact.sha256,
                filename: artifact.filename,
            });
        }

        let mut sources = Vec::new();
        for link in db::builds::sources_for(conn, row.id)? {
            match BuildSource::from_kind_reference(&link.kind, &link.reference) {
                Some(source) => sources.push(SourceLink {
                    source,
                    branch: link.branch,
                    linked_at: db::from_ms(link.linked_at_ms)?,
                }),
                None => tracing::warn!(
                    kind = %link.kind,
                    reference = %link.reference,
                    "skipping unrepresentable source link"
                ),
            }
        }

        Ok(StoredBuild {
            id: row.id,
            project: row.project.clone(),
            version: row.version.clone(),
            commit: row.commit.clone(),
            built_at: db::from_ms(row.built_at_ms)?,
            last_used_at: db::from_ms(row.last_used_at_ms)?,
            dir,
            artifacts,
            sources,
        })
    }

    /// Walk candidate rows newest-first and return the first healthy build,
    /// touching its usage timestamp. Damaged candidates are skipped with a
    /// warning (they will be healed by the next store).
    fn first_healthy(
        &self,
        conn: &Connection,
        rows: Vec<db::BuildRow>,
    ) -> Result<Option<StoredBuild>> {
        let now_ms = db::to_ms(Timestamp::now());
        for row in rows {
            match self.build_from_row(conn, &row) {
                Ok(build) if artifacts_healthy(&build) => {
                    touch_build_quiet(conn, row.id, now_ms);
                    return Ok(Some(build));
                }
                Ok(build) => tracing::warn!(
                    project = %build.project,
                    commit = %build.commit,
                    "cached build failed health check; treating as cache miss"
                ),
                Err(err) => tracing::warn!(error = %err, "skipping unreadable build row"),
            }
        }
        Ok(None)
    }
}

impl Drop for ArtifactStore {
    fn drop(&mut self) {
        // SQLite's recommended pre-close hook: refresh planner statistics.
        // Purely an optimization — failure is irrelevant.
        let conn = self.conn.get_mut().unwrap_or_else(PoisonError::into_inner);
        let _ = conn.execute_batch("PRAGMA optimize;");
    }
}

// ============================================================================
// Free helpers (also used by release/lookup/maintenance modules)
// ============================================================================

/// A recorded directory as an absolute path, once checked to be spelled as
/// the store spells it ([`layout::is_store_rel`]).
///
/// # Errors
///
/// [`Error::Data`] for any other path: the record was tampered with.
pub(crate) fn record_dir(base_dir: &Path, dir_rel: &str) -> Result<PathBuf> {
    if !layout::is_store_rel(dir_rel) {
        return Err(Error::Data {
            details: format!("recorded directory '{dir_rel}' is not one the store writes"),
        });
    }
    Ok(paths::rel_to_abs(base_dir, dir_rel))
}

/// Check a recorded filename the way stored ones are checked, so a
/// tampered one can never name a file elsewhere.
///
/// # Errors
///
/// [`Error::Data`] when it is not a valid filename.
pub(crate) fn check_record_filename(filename: &str) -> Result<()> {
    paths::validate_filename(filename).map_err(|err| Error::Data {
        details: format!("recorded filename is not one the store writes: {err}"),
    })
}

/// The directory a store writes `dir_rel`'s files into: a store-produced
/// path reached without symlinks ([`layout::owned_dir`]), so a tampered
/// record cannot redirect the write.
///
/// # Errors
///
/// [`Error::Data`] for a path outside the store layout or behind a
/// symlink; [`Error::Io`] when it cannot be inspected.
pub(crate) fn write_dir(base_dir: &Path, dir_rel: &str) -> Result<PathBuf> {
    layout::owned_dir(base_dir, dir_rel)
        .io_ctx(|| format!("cannot inspect record directory {dir_rel}"))?
        .ok_or_else(|| Error::Data {
            details: format!(
                "recorded directory '{dir_rel}' is outside the store layout or behind a symlink"
            ),
        })
}

/// Whether every recorded artifact exists on disk with its recorded size.
/// (Checksums are only verified by [`crate::ArtifactStore::verify`] — a
/// size probe per file keeps cache hits cheap.)
pub(crate) fn artifacts_healthy(build: &StoredBuild) -> bool {
    !build.artifacts.is_empty()
        && build
            .artifacts
            .iter()
            .all(|artifact| fsx::file_size(&artifact.path) == Some(artifact.size_bytes))
}

/// Best-effort usage-timestamp bump; failure to touch must never turn a
/// cache hit into an error.
pub(crate) fn touch_build_quiet(conn: &Connection, id: i64, now_ms: i64) {
    if let Err(err) = db::builds::touch(conn, id, now_ms) {
        tracing::warn!(build_id = id, error = %err, "failed to update last-used timestamp");
    }
}

/// `path` made absolute against the current directory (symlinks kept), so a
/// handle keeps naming the same store if the process changes directory.
pub(crate) fn absolute(path: PathBuf) -> Result<PathBuf> {
    std::path::absolute(&path)
        .io_ctx(|| format!("cannot resolve store directory {}", path.display()))
}

/// Refuse to initialize a store over content it does not own: another
/// party's data ([`StoreState::Foreign`]) or a store whose database was
/// lost ([`StoreState::Orphaned`] — opening would orphan its files).
pub(crate) fn refuse_unowned(base_dir: &Path, state: StoreState) -> Result<()> {
    match state {
        StoreState::Foreign { entry } => Err(Error::ForeignDirectory {
            path: base_dir.to_path_buf(),
            entry,
        }),
        StoreState::Orphaned { adoptable_builds } => Err(Error::MissingDatabase {
            path: base_dir.to_path_buf(),
            adoptable_builds,
        }),
        _ => Ok(()),
    }
}

/// Refuse to create a store in a directory that is not vacant (see
/// [`layout::first_occupant`]).
///
/// # Errors
///
/// [`Error::ForeignDirectory`] naming the first occupant; [`Error::Io`]
/// when the directory cannot be listed.
pub(crate) fn refuse_occupied(base_dir: &Path) -> Result<()> {
    match layout::first_occupant(base_dir)? {
        Some(entry) => Err(Error::ForeignDirectory {
            path: base_dir.to_path_buf(),
            entry,
        }),
        None => Ok(()),
    }
}

/// Find the row this (project, version, commit) belongs to, treating two
/// commits as the same build when one is a prefix of the other (short vs
/// full SHA of the same commit).
pub(crate) fn find_compatible_row(
    conn: &Connection,
    project: &str,
    version: &str,
    commit: &str,
) -> Result<Option<db::BuildRow>> {
    let rows = db::builds::by_project_version(conn, project, version)?;
    Ok(rows
        .into_iter()
        .find(|row| commit.starts_with(&row.commit) || row.commit.starts_with(commit)))
}

/// Choose the on-disk directory name for a new build: the 7-char short
/// commit, lengthened to 12 or the full hash if another commit already owns
/// that prefix within the same project + version, with a hashed fallback
/// for the pathological case.
fn pick_build_dir(conn: &Connection, project: &str, version: &str, commit: &str) -> Result<String> {
    let mut lengths: Vec<usize> = vec![7, 12, commit.len()];
    lengths.retain(|&len| len <= commit.len());
    lengths.dedup();

    for len in lengths {
        let candidate = paths::build_dir_rel(project, version, &commit[..len]);
        if !db::builds::dir_taken(conn, &candidate)? {
            return Ok(candidate);
        }
    }
    let disambiguator = paths::hash8(&format!("{project}/{version}/{commit}"));
    Ok(paths::build_dir_rel(
        project,
        version,
        &format!("{}-{disambiguator}", &commit[..7]),
    ))
}

/// Validate build metadata and return the normalized (lowercase) commit.
fn validate_build_metadata(metadata: &BuildMetadata) -> Result<String> {
    paths::validate_project(&metadata.project)?;
    paths::validate_version(&metadata.version)?;
    let commit = paths::validate_commit(&metadata.commit)?;
    paths::validate_reference("source reference", &metadata.source.reference())?;
    if let Some(branch) = &metadata.branch {
        paths::validate_reference("branch", branch)?;
    }
    Ok(commit)
}

/// Validate artifact inputs: safe unique filenames (case-insensitively, for
/// case-insensitive filesystems), valid variants, existing source files.
pub(crate) fn validate_artifact_inputs(artifacts: &[SourceArtifact]) -> Result<()> {
    if artifacts.is_empty() {
        return Err(Error::invalid(
            "artifacts",
            "[]",
            "at least one artifact is required",
        ));
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(artifacts.len());
    for artifact in artifacts {
        paths::validate_filename(&artifact.target_name)?;
        if let Some(variant) = &artifact.variant_id {
            paths::validate_variant(variant)?;
        }
        if !seen.insert(artifact.target_name.to_ascii_lowercase()) {
            return Err(Error::invalid(
                "filename",
                &artifact.target_name,
                "duplicate target filename within one store call",
            ));
        }
        if !artifact.path.is_file() {
            return Err(Error::SourceFileMissing {
                path: artifact.path.clone(),
            });
        }
    }
    Ok(())
}

/// Known filenames that differ only in case from a name being stored: on a
/// case-insensitive filesystem they are the same file, so their records are
/// replaced rather than left pointing at it with stale size and hash.
pub(crate) fn case_variants(known: &[db::ArtifactRow], names: &[&str]) -> Vec<String> {
    known
        .iter()
        .filter(|row| {
            names.iter().any(|name| {
                *name != row.filename && name.to_lowercase() == row.filename.to_lowercase()
            })
        })
        .map(|row| row.filename.clone())
        .collect()
}

/// Copy `source` to `dest`, a file of the store that is missing or damaged.
///
/// # Errors
///
/// [`Error::SourceFileMissing`] when `source` is `dest` itself, however it is
/// spelled: copying it would record the damaged content as healthy. Otherwise
/// any error of [`fsx::copy_file_hashed`].
pub(crate) fn copy_into_store(source: &Path, dest: &Path) -> Result<FileDigest> {
    let same_file = source == dest
        || matches!(
            (source.canonicalize(), dest.canonicalize()),
            (Ok(source), Ok(dest)) if source == dest
        );
    if same_file {
        return Err(Error::SourceFileMissing {
            path: source.to_path_buf(),
        });
    }
    fsx::copy_file_hashed(source, dest)
}

/// Copy artifacts into `dir_abs`, reusing files that are already present
/// with their recorded size. Returns `(variant, filename, digest)` records
/// for the metadata transaction plus the newly-stored / reused filename
/// lists.
type CopyOutcome = (
    Vec<(Option<String>, String, FileDigest)>,
    Vec<String>,
    Vec<String>,
);

fn copy_artifacts(
    artifacts: &[SourceArtifact],
    dir_abs: &Path,
    known: &[db::ArtifactRow],
) -> Result<CopyOutcome> {
    let mut records = Vec::with_capacity(artifacts.len());
    let mut newly_stored = Vec::new();
    let mut reused = Vec::new();

    for artifact in artifacts {
        let dest = dir_abs.join(&artifact.target_name);
        let recorded = known
            .iter()
            .find(|row| row.filename == artifact.target_name);
        let intact = recorded.and_then(|row| {
            let expected = u64::try_from(row.size_bytes).ok()?;
            (fsx::file_size(&dest) == Some(expected)).then_some((expected, row.sha256.clone()))
        });

        match intact {
            Some((size_bytes, sha256)) => {
                reused.push(artifact.target_name.clone());
                records.push((
                    artifact.variant_id.clone(),
                    artifact.target_name.clone(),
                    FileDigest { size_bytes, sha256 },
                ));
            }
            None => {
                let digest = copy_into_store(&artifact.path, &dest)?;
                newly_stored.push(artifact.target_name.clone());
                records.push((
                    artifact.variant_id.clone(),
                    artifact.target_name.clone(),
                    digest,
                ));
            }
        }
    }
    Ok((records, newly_stored, reused))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_timeout_saturates_where_sqlite_would_stop_waiting() {
        // Regression: a huge timeout became u64::MAX ms, which SQLite reads
        // as 0, so a store opened with Duration::MAX never waited.
        let ms = |busy_timeout| {
            StoreOptions {
                busy_timeout,
                ..StoreOptions::default()
            }
            .busy_timeout_ms()
        };
        assert_eq!(ms(Duration::from_secs(5)), 5_000);
        assert_eq!(ms(Duration::from_millis(2_147_483_648)), 2_147_483_647);
        assert_eq!(ms(Duration::MAX), 2_147_483_647);

        let dir = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            busy_timeout: Duration::MAX,
            ..StoreOptions::default()
        };
        let store = ArtifactStore::open_with(dir.path().join("store"), options).unwrap();
        let applied: i64 = store
            .conn()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(applied, 2_147_483_647);
    }

    #[test]
    fn a_lost_database_is_rechecked_under_the_lock_repair_holds() {
        // Audit: an open landing while a repair (re)creates the database
        // saw `Orphaned` and reported "needs repair" mid-repair.
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("store");
        let build = base.join("wp-rocket/commits/3.17.4/a1b2c3d");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join("a.zip"), b"zip").unwrap();
        std::fs::write(base.join(paths::LOCK_FILE_NAME), b"").unwrap();
        let repairing = StoreLock::acquire(&base).unwrap();

        let opener = {
            let base = base.clone();
            std::thread::spawn(move || ArtifactStore::open(&base).map(|_| ()))
        };
        std::thread::sleep(Duration::from_millis(200));
        // What repair does while it holds the lock: the new database appears.
        db::open(
            &base.join(paths::DB_FILE_NAME),
            1_000,
            false,
            OpenMode::CreateIfMissing,
        )
        .unwrap();
        drop(repairing);
        let opened = opener.join().expect("opener thread panicked");
        assert!(opened.is_ok(), "{opened:?}");
    }

    #[test]
    fn a_lost_database_is_still_refused_when_no_repair_runs() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("store");
        let build = base.join("wp-rocket/commits/3.17.4/a1b2c3d");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join("a.zip"), b"zip").unwrap();
        std::fs::write(base.join(paths::LOCK_FILE_NAME), b"").unwrap();
        assert!(matches!(
            ArtifactStore::open(&base),
            Err(Error::MissingDatabase { .. })
        ));
        assert!(!base.join(paths::DB_FILE_NAME).exists());
    }

    #[test]
    fn store_shaped_data_without_the_lock_file_is_foreign() {
        // Audit: one store-shaped build in someone else's directory made it
        // a "lost" store, which repair adopted and gc then trimmed.
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("store");
        let build = base.join("wp-rocket/commits/3.17.4/a1b2c3d");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join("a.zip"), b"zip").unwrap();
        assert!(matches!(
            ArtifactStore::open(&base),
            Err(Error::ForeignDirectory { .. })
        ));
        assert!(matches!(
            ArtifactStore::repair(&base),
            Err(Error::ForeignDirectory { .. })
        ));
        assert!(!base.join(paths::DB_FILE_NAME).exists());
        assert!(!base.join(paths::LOCK_FILE_NAME).exists());
    }

    #[test]
    fn store_paths_are_made_absolute_once() {
        // Audit: a relative base dir broke `is_current` and the lock after
        // the process changed directory.
        let rel = absolute(PathBuf::from("some/cache")).unwrap();
        assert!(rel.is_absolute() && rel.ends_with("some/cache"));
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(dir.path().join("store")).unwrap();
        assert!(store.base_dir().is_absolute());
        assert!(
            absolute(PathBuf::new()).is_err(),
            "an empty path is refused"
        );
    }

    #[test]
    fn a_store_created_meanwhile_is_opened_not_refused_as_occupied() {
        // A concurrent creator made the store, then stored a build, between
        // this opener's first look (empty) and its vacancy check.
        let dir = tempfile::tempdir().unwrap();
        let base = absolute(dir.path().join("store")).unwrap();
        std::fs::create_dir_all(&base).unwrap();
        let mut created = None;
        let store = ArtifactStore::create(base.clone(), &StoreOptions::default(), &mut || {
            let rival = ArtifactStore::open(&base).unwrap();
            std::fs::create_dir_all(base.join("wp-rocket/commits/3.17.4/a1b2c3d")).unwrap();
            created = Some(rival);
        })
        .expect("the store made meanwhile is opened");
        assert!(created.is_some());
        assert_eq!(store.base_dir(), base);

        // Someone else's file appearing meanwhile is still refused.
        let other = absolute(dir.path().join("other")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let refused = ArtifactStore::create(other.clone(), &StoreOptions::default(), &mut || {
            std::fs::write(other.join("notes.txt"), b"mine").unwrap();
        });
        assert!(
            matches!(&refused, Err(Error::ForeignDirectory { entry, .. }) if entry == "notes.txt"),
            "{refused:?}"
        );
        assert!(!other.join(paths::DB_FILE_NAME).exists());
    }

    #[test]
    fn creating_a_store_waits_for_the_store_lock() {
        // Creation must not race a repair, which holds this lock while it
        // resets and rebuilds the database.
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("store");
        std::fs::create_dir_all(&base).unwrap();
        let held = StoreLock::acquire(&base).unwrap();

        let opener = {
            let base = base.clone();
            std::thread::spawn(move || ArtifactStore::open(&base).map(|_| ()))
        };
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !base.join(paths::DB_FILE_NAME).exists(),
            "a database was created while another holder had the store lock"
        );

        drop(held);
        let opened = opener.join().expect("opener thread panicked");
        assert!(opened.is_ok(), "{opened:?}");
        assert!(base.join(paths::DB_FILE_NAME).exists());
    }
}

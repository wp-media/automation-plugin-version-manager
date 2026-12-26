//! Artifact-cache decisions for the build command.
//!
//! This module isolates every interaction with the [`ArtifactStore`] so the
//! build command reads as orchestration and the cache logic stays independently
//! testable (with a temp store, no git/GitHub). Two kinds of helpers live here:
//!
//! - **Pure planners** — [`variant_keys`] and [`predicted_version`] — decide
//!   *what* to look up, from the builder and request alone.
//! - **Best-effort store operations** — [`fast_path_lookup_and_copy`],
//!   [`reuse_and_copy`], [`store_build`] for builds,
//!   [`reuse_release_assets`], [`store_release`] for release downloads, and
//!   [`StoreJob`] for the write that follows a delivery — run the blocking
//!   SQLite + file I/O on [`tokio::task::spawn_blocking`] and treat **every**
//!   failure as a cache miss (or a skipped warm). A cache problem must never
//!   fail a build whose artifacts are otherwise fine.
//!
//! # Detached work
//!
//! A blocking task outlives a dropped build, so it never gets a path the
//! caller can write to: lookups return paths inside the cache and the build's
//! own future copies them out, and a store reads [`FilesToStore`], which never
//! come from the output directory. So a stopped or parallel build can neither
//! overwrite another build's output late nor cache it under its own commit.
//!
//! A write [`StoreJob`] gave up on loses its private copies at once: the
//! process may be about to exit, and nobody would remove them after that.
//! Should the write go on, it finds those files missing and records nothing.
//!
//! # `deliver` (build) vs. warm-only
//!
//! The reuse helpers take a `deliver` flag. When `true` (a normal build) a
//! cached artifact is copied into the output directory and the returned
//! artifact points there. When `false` (cache warming) nothing is copied and
//! the output directory is never touched — the returned artifact references
//! the file already in the cache. This is what lets `warm_cache` run the exact
//! same pipeline as `build` while delivering nothing to an output directory.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use apvm_storage::{
    ArtifactStore, BuildMetadata, LookupKey, LookupRequest, LookupResult, ReleaseMetadata,
    SourceArtifact, StoredArtifact, StoredBuild, StoredRelease,
};
use tempfile::TempDir;

use crate::build::plugins::Builder;
use crate::build::progress::{BuildEvent, ProgressReporter};
use crate::build::{ArtifactOrigin, ProducedArtifact};

/// How long a delivered build waits for its cache write (which may wait for
/// another process's lock) before it ends without it.
const CACHE_WRITE_WAIT: Duration = Duration::from_secs(60);

/// How long a write that was given up is held up by the removal of its
/// private copies.
const WITHDRAW_WAIT: Duration = Duration::from_secs(10);

/// What identifies a build in the cache, next to its project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheKey {
    /// The commit as resolved: the full SHA, except for a `commit:` reference
    /// GitHub could not be asked about, which stays as typed (maybe
    /// abbreviated). Check it with `is_full_sha` where only a full one will do.
    pub commit: String,
    /// The version built.
    pub version: String,
    /// The variants asked for ([`variant_keys`]).
    pub variants: Vec<Option<String>>,
}

/// The concrete variant keys a build request will deliver.
///
/// - Explicit `requested` variants map 1:1 to `Some(id)`.
/// - An empty request on a multi-variant builder expands to **all** of the
///   builder's [`variants`](Builder::variants) — matching what those builders
///   produce when handed no variants.
/// - An empty request on a single-output builder is the lone variant-less
///   artifact, `None`.
///
/// These keys are what the cache lookup requires and what a partial build
/// reuses/builds against, so they must mirror the builder's own output exactly.
pub(crate) fn variant_keys(builder: &dyn Builder, requested: &[&str]) -> Vec<Option<String>> {
    if !requested.is_empty() {
        return requested.iter().map(|v| Some((*v).to_string())).collect();
    }
    let all = builder.variants();
    if all.is_empty() {
        vec![None]
    } else {
        all.iter().map(|v| Some(v.id.to_string())).collect()
    }
}

/// The version a build can be predicted to produce **before** checkout, for the
/// pre-clone cache lookup.
///
/// Mirrors [`resolve_version`](crate::commands::build) so the predicted key
/// matches what the build will actually produce:
///
/// - an explicit `version` (`--ver`) is always what will be built;
/// - otherwise only [`Required`](crate::build::plugins::VersionRequirement::Required)
///   builders fall back to their default (that is the version their build uses);
/// - [`Optional`](crate::build::plugins::VersionRequirement::Optional) and
///   [`Embedded`](crate::build::plugins::VersionRequirement::Embedded) builders
///   derive the version from source, which cannot be known here — so they return
///   `None`. The caller can still learn it pre-clone by fetching the source
///   version file(s) (see `version_source_files`), or otherwise falls back to a
///   post-checkout lookup.
pub(crate) fn predicted_version(builder: &dyn Builder, version: Option<&str>) -> Option<String> {
    let requirement = builder.version_requirement();

    // Embedded ignores `--ver` entirely and derives the version from source,
    // so nothing is predictable here regardless of what the caller passed.
    if requirement.is_embedded() {
        return None;
    }

    // Required/Optional honor an explicit `--ver`.
    if let Some(v) = version {
        return Some(v.to_string());
    }

    // No `--ver`: only a `Required` builder falls back to its default (that is
    // the version its build uses); an `Optional` builder detects from source
    // and is not predictable statically.
    if requirement.is_required() {
        return builder.default_version().map(str::to_string);
    }
    None
}

/// A successful pre-clone cache hit whose artifacts are already in the output
/// directory.
pub(crate) struct FastPathHit {
    /// Full commit SHA of the cached build that was delivered.
    pub commit: String,
    /// Version of the cached build delivered. Equals the requested version
    /// (a hit requires an exact version match, or no version was requested).
    pub version: String,
    /// The artifacts copied into the output directory (origin = `Cache`).
    pub artifacts: Vec<ProducedArtifact>,
}

/// Pre-clone fast path (behavior-matrix cases A/B): look the commit up and,
/// on a full hit, materialize the requested variants.
///
/// A hit requires the cached build to match `version` exactly (when one is
/// supplied); a build of the same commit at a different version is a miss, so
/// the caller rebuilds/downloads at the requested version.
///
/// With `deliver = true` the variants are copied into `output_dir`; with
/// `deliver = false` (cache warming) nothing is copied and `output_dir` is
/// ignored — the returned artifacts reference the files already in the cache,
/// which is all a warm needs since the commit is already fully cached.
///
/// Returns `None` on a miss, on any storage/copy error (treated as a miss), or
/// if the blocking task panics — in every case the caller proceeds to build
/// normally, so the cache is never able to break a build.
pub(crate) async fn fast_path_lookup_and_copy(
    store: Arc<ArtifactStore>,
    project: String,
    commit: String,
    version: Option<String>,
    keys: Vec<Option<String>>,
    output_dir: PathBuf,
    deliver: bool,
) -> Option<FastPathHit> {
    let required = keys.clone();
    let task = tokio::task::spawn_blocking(move || {
        let mut request = LookupRequest::new(&project, LookupKey::Commit(&commit));
        if let Some(v) = &version {
            request = request.version(v);
        }
        request = request.require_variants(&required);

        match store.lookup_build(&request) {
            Ok(LookupResult::Hit(hit)) => Some(hit.build),
            Ok(LookupResult::Miss(reason)) => {
                tracing::debug!(commit = %commit, ?reason, "cache miss (fast path)");
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "cache lookup failed; treating as miss");
                None
            }
        }
    });

    let build = task.await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "cache task failed; rebuilding");
        None
    })?;
    // Copied here, not in the task above: see the module's "Detached work".
    match collect_variants(&build, &keys, &output_dir, deliver) {
        Ok(artifacts) => Some(FastPathHit {
            commit: build.commit,
            version: build.version,
            artifacts,
        }),
        Err(e) => {
            tracing::warn!(error = %e, "failed to copy cached artifacts; rebuilding");
            None
        }
    }
}

/// Outcome of post-checkout partial-reuse planning + copy.
#[derive(Default)]
pub(crate) struct ReuseOutcome {
    /// Cache-origin artifacts already copied into the output directory.
    pub reused: Vec<ProducedArtifact>,
    /// The same artifacts as the cache holds them.
    pub in_cache: Vec<StoredArtifact>,
    /// Variant keys still needing a build.
    pub to_build: Vec<Option<String>>,
}

/// Post-checkout partial reuse (behavior-matrix cases D/E/F): for the
/// authoritative `(version, commit)`, find whichever requested variants are
/// already cached and healthy, and report the rest as needing a build.
///
/// With `deliver = true` the cached variants are copied into `output_dir`;
/// with `deliver = false` (cache warming) nothing is copied and `output_dir`
/// is ignored — the reused artifacts reference the files already in the cache.
///
/// Any storage failure, or a per-variant copy failure, degrades safely: the
/// affected variants are simply added to `to_build` (a copy failure never
/// silently drops an artifact), and a total failure yields "build everything".
pub(crate) async fn reuse_and_copy(
    store: Arc<ArtifactStore>,
    project: String,
    version: String,
    commit: String,
    keys: Vec<Option<String>>,
    output_dir: PathBuf,
    deliver: bool,
) -> ReuseOutcome {
    let task =
        tokio::task::spawn_blocking(move || store.find_by_commit(&project, &version, &commit));
    let build = match task.await {
        Ok(Ok(build)) => build,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "cache lookup failed; building all variants");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "cache reuse task failed; building all variants");
            None
        }
    };
    match build {
        // Copied here, not in the task above: see the module's "Detached work".
        Some(build) => reuse_variants(&build, keys, &output_dir, deliver),
        None => ReuseOutcome {
            to_build: keys,
            ..ReuseOutcome::default()
        },
    }
}

/// Split `keys` into the variants reused from the cached `build` (copied into
/// `output_dir` with `deliver`, else referenced in place) and those to build:
/// absent ones, and those whose copy fails (e.g. the cache was cleaned since
/// the lookup).
fn reuse_variants(
    build: &StoredBuild,
    keys: Vec<Option<String>>,
    output_dir: &Path,
    deliver: bool,
) -> ReuseOutcome {
    let mut outcome = ReuseOutcome::default();
    // Only a delivering build needs the output directory; warming never
    // writes there.
    if deliver && let Err(e) = std::fs::create_dir_all(output_dir) {
        tracing::warn!(error = %e, "failed to prepare output dir; building all variants");
        outcome.to_build = keys;
        return outcome;
    }
    for key in keys {
        let Some(artifact) = build.artifact(key.as_deref()) else {
            outcome.to_build.push(key);
            continue;
        };
        match hand_out(artifact, output_dir, deliver) {
            Ok(path) => {
                outcome.reused.push(cache_artifact(artifact, path));
                outcome.in_cache.push(artifact.clone());
            }
            Err(e) => {
                tracing::warn!(error = %e, variant = ?key, "failed to copy cached variant; rebuilding it");
                outcome.to_build.push(key);
            }
        }
    }
    outcome
}

/// Where the caller finds a cached file: its copy in `output_dir` (which must
/// exist) with `deliver`, else the file inside the cache.
///
/// # Errors
///
/// The copy's error, e.g. when the cached file is gone.
fn hand_out(
    artifact: &StoredArtifact,
    output_dir: &Path,
    deliver: bool,
) -> std::io::Result<PathBuf> {
    if !deliver {
        return Ok(artifact.path.clone());
    }
    let dest = output_dir.join(&artifact.filename);
    std::fs::copy(&artifact.path, &dest)?;
    Ok(dest)
}

/// The temporary directory of a write's private copies. The write owns it and
/// removes it when it ends (on drop); whoever stops waiting for the write
/// removes it earlier with [`Self::withdraw`].
struct PrivateCopies {
    /// The directory's path.
    path: PathBuf,
    /// The directory, until it is withdrawn.
    dir: Mutex<Option<TempDir>>,
}

impl PrivateCopies {
    /// Create the directory; on Unix for the owner only, as the zips may
    /// come from a private repository.
    ///
    /// # Errors
    ///
    /// When it cannot be created.
    fn create() -> std::io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("apvm-store-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir()?;
        Ok(Self {
            path: dir.path().to_path_buf(),
            dir: Mutex::new(Some(dir)),
        })
    }

    /// The directory's path.
    fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the directory now, though the write still runs: it then fails
    /// without a record. What cannot be removed yet (on Windows, a file being
    /// read) is left to the write's end. Blocking.
    fn withdraw(&self) {
        let mut slot = self.dir.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(dir) = slot.take() else {
            return;
        };
        match std::fs::remove_dir_all(dir.path()) {
            // Disarmed: the write's end must not remove this path again, as
            // it could be another process's by then.
            Ok(()) => drop(dir.keep()),
            Err(e) => {
                tracing::debug!(error = %e, "cannot remove the private copies yet");
                *slot = Some(dir);
            }
        }
    }
}

/// The files a cache write reads. None is ever read from the output directory:
/// another build may replace a file there at any moment.
///
/// Collecting never fails: a private copy that cannot be made is reported by
/// the write as "could not be stored".
#[derive(Default)]
pub(crate) struct FilesToStore {
    /// Made by this run, at paths only this run writes.
    made: Vec<SourceArtifact>,
    /// Reused from the cache, read there.
    reused: Vec<StoredArtifact>,
    /// Holds the private copies among `made`; removed on drop.
    copies: Option<Arc<PrivateCopies>>,
    /// Why a private copy failed.
    failure: Option<String>,
}

impl FilesToStore {
    /// Read `made` in place, without a copy: only for files in a directory
    /// private to this run (a warm's), never the output directory. If they
    /// disappear, the write fails without a record.
    fn private_in_place(made: Vec<SourceArtifact>) -> Self {
        Self {
            made,
            ..Self::default()
        }
    }

    /// Freshly built `artifacts` still in the build's workspace: read in
    /// place when warming (the workspace outlives the write), else copied,
    /// since they are about to be moved to the output directory.
    pub(crate) fn of_workspace(artifacts: &[ProducedArtifact], warm_cache: bool) -> Self {
        let made = artifacts.iter().map(|artifact| SourceArtifact {
            variant_id: artifact.variant_id.clone(),
            path: artifact.path.clone(),
            target_name: artifact.filename.clone(),
        });
        if warm_cache {
            return Self::private_in_place(made.collect());
        }
        let mut files = Self::default();
        for artifact in made {
            files.add_copy(artifact.variant_id, artifact.target_name, |copy| {
                std::fs::copy(&artifact.path, copy).map(drop)
            });
        }
        files
    }

    /// Write a downloaded asset to `dest` and add it to the files: from
    /// `dest` itself when warming (a temporary directory), else as a private
    /// copy of `bytes`.
    ///
    /// # Errors
    ///
    /// When `dest` cannot be written.
    pub(crate) fn save_download(
        &mut self,
        name: &str,
        bytes: &[u8],
        dest: &Path,
        warm_cache: bool,
    ) -> std::io::Result<()> {
        if warm_cache {
            self.made.push(SourceArtifact {
                variant_id: None,
                path: dest.to_path_buf(),
                target_name: name.to_string(),
            });
        } else {
            self.add_copy(None, name.to_string(), |copy| std::fs::write(copy, bytes));
        }
        std::fs::write(dest, bytes)
    }

    /// The same files plus those `reused` from the cache.
    pub(crate) fn reusing(mut self, reused: Vec<StoredArtifact>) -> Self {
        self.reused = reused;
        self
    }

    /// Add a private copy, filled by `write`. The copies are named by
    /// position, because a target name is only validated by the store. After
    /// a failure nothing more is copied and the copies made are removed.
    fn add_copy(
        &mut self,
        variant_id: Option<String>,
        target_name: String,
        write: impl FnOnce(&Path) -> std::io::Result<()>,
    ) {
        if self.failure.is_some() {
            return;
        }
        let position = self.made.len().to_string();
        let copied = self.copies_dir().and_then(|dir| {
            let path = dir.join(position);
            write(&path).map(|()| path)
        });
        match copied {
            Ok(path) => self.made.push(SourceArtifact {
                variant_id,
                path,
                target_name,
            }),
            Err(e) => {
                self.failure = Some(format!("failed to copy {target_name} for the cache: {e}"));
                self.copies = None;
            }
        }
    }

    /// The directory of the private copies, created on first use.
    ///
    /// # Errors
    ///
    /// When it cannot be created.
    fn copies_dir(&mut self) -> std::io::Result<&Path> {
        let copies = match self.copies.take() {
            Some(copies) => copies,
            None => Arc::new(PrivateCopies::create()?),
        };
        Ok(self.copies.insert(copies).path())
    }

    /// Whether there is nothing to store (nor a failure to report).
    fn is_empty(&self) -> bool {
        self.made.is_empty() && self.reused.is_empty() && self.failure.is_none()
    }

    /// Run `write` on the files, without the reused ones that left the cache
    /// since they were looked up: one cleaned file must not cost the others.
    ///
    /// # Returns
    ///
    /// `write`'s value and the names left out.
    ///
    /// # Errors
    ///
    /// Why nothing was stored, as text for the user.
    fn store_with<T>(
        &self,
        write: impl Fn(&[SourceArtifact]) -> apvm_storage::Result<T>,
    ) -> Result<(T, Vec<String>), String> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let mut reused = still_cached(self.reused.iter().collect());
        loop {
            let files: Vec<_> = reused
                .iter()
                .map(|artifact| in_cache(artifact))
                .chain(self.made.iter().cloned())
                .collect();
            if files.is_empty() {
                return Err("its files were removed from it meanwhile".to_string());
            }
            let error = match write(&files) {
                Ok(stored) => return Ok((stored, self.left_out(&reused))),
                Err(error) => error,
            };
            // `write` waits for the store lock, maybe held by a `cache clean`:
            // look again, and give up unless that explains the error. The
            // store also refuses a cached file its record no longer matches.
            let mut present = still_cached(reused.clone());
            if let apvm_storage::Error::SourceFileMissing { path } = &error {
                present.retain(|artifact| artifact.path != *path);
            }
            if present.len() == reused.len() {
                return Err(error.detail());
            }
            reused = present;
        }
    }

    /// Names of the reused files that are not in `kept`.
    fn left_out(&self, kept: &[&StoredArtifact]) -> Vec<String> {
        self.reused
            .iter()
            .filter(|artifact| !kept.contains(artifact))
            .map(|artifact| artifact.filename.clone())
            .collect()
    }
}

/// Those of `artifacts` whose file is still in the cache at its recorded size.
fn still_cached(artifacts: Vec<&StoredArtifact>) -> Vec<&StoredArtifact> {
    let intact = |artifact: &&StoredArtifact| {
        std::fs::metadata(&artifact.path)
            .is_ok_and(|meta| meta.is_file() && meta.len() == artifact.size_bytes)
    };
    artifacts.into_iter().filter(intact).collect()
}

/// A cached file as input for storing it again under its own record.
fn in_cache(artifact: &StoredArtifact) -> SourceArtifact {
    SourceArtifact {
        variant_id: artifact.variant_id.clone(),
        path: artifact.path.clone(),
        target_name: artifact.filename.clone(),
    }
}

/// Run `write` on `files` in the blocking pool, reporting a failure and any
/// file left out as a warning about `what` (build, release download). The
/// write finishes even if the caller is dropped, and only then are the
/// private copies removed.
///
/// With a `wait`, a write that takes longer is given up, with a warning: it
/// is cancelled if still queued, else its private copies are removed under
/// it ([`PrivateCopies::withdraw`]).
///
/// # Returns
///
/// `write`'s value, or `None` when there was nothing to store, it failed or
/// it was given up.
async fn store_detached<T: Send + 'static>(
    files: FilesToStore,
    write: impl Fn(&[SourceArtifact]) -> apvm_storage::Result<T> + Send + 'static,
    reporter: &dyn ProgressReporter,
    what: &str,
    wait: Option<Duration>,
) -> Option<T> {
    if files.is_empty() {
        return None;
    }
    // Weak: the write alone keeps its copies, so they go on its own thread.
    let copies = files.copies.as_ref().map(Arc::downgrade);
    let mut task = tokio::task::spawn_blocking(move || {
        let ended = files.store_with(write);
        // Logged here: once the write is given up, nobody reads its result.
        match &ended {
            Ok(_) => tracing::debug!("artifact cache write done"),
            Err(reason) => tracing::debug!(reason, "artifact cache write failed"),
        }
        ended
    });
    let ended = match wait {
        None => task.await,
        Some(limit) => match tokio::time::timeout(limit, &mut task).await {
            Ok(ended) => ended,
            Err(_) => {
                task.abort();
                withdraw_copies(copies).await;
                report_given_up(reporter, what, limit);
                return None;
            }
        },
    };
    match ended.unwrap_or_else(|e| Err(e.to_string())) {
        Ok((stored, left_out)) => {
            if !left_out.is_empty() {
                report_partly_cached(reporter, what, &left_out);
            }
            Some(stored)
        }
        Err(reason) => {
            report_not_cached(reporter, what, &reason);
            None
        }
    }
}

/// [`PrivateCopies::withdraw`] on the blocking pool, if the write still has
/// `copies`. Waits at most [`WITHDRAW_WAIT`], as the pool may be full of
/// waiting writes; the removal then happens later.
async fn withdraw_copies(copies: Option<Weak<PrivateCopies>>) {
    let Some(copies) = copies.and_then(|copies| copies.upgrade()) else {
        return;
    };
    let removal = tokio::task::spawn_blocking(move || copies.withdraw());
    if tokio::time::timeout(WITHDRAW_WAIT, removal).await.is_err() {
        tracing::debug!("the private copies of a given up cache write are not removed yet");
    }
}

/// The cache write left to do once a build or release download is delivered.
///
/// Dropping it caches nothing. Dropping [`Self::finish`] while it waits lets
/// the write end in the background.
pub(crate) struct StoreJob {
    /// The cache.
    store: Arc<ArtifactStore>,
    /// What to record.
    record: Record,
    /// The files to store.
    files: FilesToStore,
}

/// What a [`StoreJob`] records.
enum Record {
    /// A build, as [`store_build`] does.
    Build(BuildMetadata),
    /// A release's assets, as [`store_release`] does.
    Release(ReleaseMetadata),
}

impl StoreJob {
    /// The write of a delivered build's `files` under `metadata`.
    pub(crate) fn build(
        store: Arc<ArtifactStore>,
        metadata: BuildMetadata,
        files: FilesToStore,
    ) -> Self {
        Self {
            store,
            record: Record::Build(metadata),
            files,
        }
    }

    /// The write of a delivered release's assets under `metadata`.
    pub(crate) fn release(
        store: Arc<ArtifactStore>,
        metadata: ReleaseMetadata,
        files: FilesToStore,
    ) -> Self {
        Self {
            store,
            record: Record::Release(metadata),
            files,
        }
    }

    /// Do the write, waiting at most [`CACHE_WRITE_WAIT`] for it. Never
    /// fails: a problem becomes one warning on `reporter`.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime with time enabled.
    pub(crate) async fn finish(self, reporter: &dyn ProgressReporter) {
        self.finish_within(CACHE_WRITE_WAIT, reporter).await;
    }

    /// [`Self::finish`] with its limit, `wait`, as a parameter.
    pub(crate) async fn finish_within(self, wait: Duration, reporter: &dyn ProgressReporter) {
        let Self {
            store,
            record,
            files,
        } = self;
        let wait = Some(wait);
        match record {
            Record::Build(metadata) => {
                write_build(store, metadata, files, reporter, wait).await;
            }
            Record::Release(metadata) => {
                write_release(store, metadata, files, reporter, wait).await;
            }
        }
    }
}

/// Best-effort warm: store the delivered artifacts under their authoritative
/// `(version, commit)`.
///
/// Idempotent and self-healing — already-cached files are recognized and not
/// recopied, so passing the full requested set (reused + built) simply keeps
/// the row complete and refreshes its last-used timestamp. Never fails the
/// build: a storage error becomes one [`BuildEvent::Warning`] on `reporter`
/// (an open cache can still refuse writes — read-only, full disk, a database
/// replaced meanwhile), so the run never claims a cache it did not fill.
///
/// Returns the resulting [`StoredBuild`] on success (its artifacts carry their
/// canonical in-cache paths), or `None` when there was nothing to store or the
/// warm failed. `warm_cache` uses the returned build to re-point its output
/// artifacts at the cache. Waits for the write without a limit; a normal
/// build uses [`StoreJob`].
pub(crate) async fn store_build(
    store: Arc<ArtifactStore>,
    metadata: BuildMetadata,
    files: FilesToStore,
    reporter: &dyn ProgressReporter,
) -> Option<StoredBuild> {
    write_build(store, metadata, files, reporter, None).await
}

/// [`store_build`], given up after `wait` if there is one.
async fn write_build(
    store: Arc<ArtifactStore>,
    metadata: BuildMetadata,
    files: FilesToStore,
    reporter: &dyn ProgressReporter,
    wait: Option<Duration>,
) -> Option<StoredBuild> {
    let write = move |files: &[SourceArtifact]| store.store(&metadata, files);
    let outcome = store_detached(files, write, reporter, "build", wait).await?;
    tracing::debug!(
        newly_stored = outcome.newly_stored.len(),
        reused = outcome.reused.len(),
        "warmed artifact cache"
    );
    Some(outcome.build)
}

// ============================================================================
// Release assets (keyed by tag + filename)
// ============================================================================
//
// A release can have several variant-specific assets (e.g. BackWPup's
// `backwpup-free-5.6.8.zip`, `-pro-en-`, `-pro-de-`). Each variant is a
// *distinct filename*, so caching by (tag, filename) keeps them separate; the
// variant itself is encoded in the filename and recovered by the builder
// (`variant_from_release_asset`) when the delivered artifacts are assembled.
// The storage layer doesn't carry a variant column for release assets — it
// keys them by filename — which is why these helpers work on filenames.

/// A release asset copied from the cache into the output directory.
pub(crate) struct CachedAsset {
    /// Asset filename.
    pub filename: String,
    /// Absolute path of the copy delivered to the output directory.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
}

/// Outcome of release-asset reuse.
#[derive(Default)]
pub(crate) struct ReleaseReuseOutcome {
    /// Assets copied from the cache into the output directory.
    pub cached: Vec<CachedAsset>,
    /// The same assets as the cache holds them.
    pub in_cache: Vec<StoredArtifact>,
    /// Requested asset filenames still needing a download.
    pub to_download: Vec<String>,
}

/// Find whichever requested release assets are already cached (by exact tag +
/// filename), and report the rest as needing a download.
///
/// With `deliver = true` the cached assets are copied into `output_dir`; with
/// `deliver = false` (cache warming) nothing is copied and `output_dir` is
/// ignored — the returned assets reference the files already in the cache.
///
/// `requested` is the set of asset filenames the caller wants — already
/// filtered to the requested variants, since each variant is a distinct
/// filename. Any storage failure, or a per-asset copy failure, degrades
/// safely: the affected asset is added to `to_download`, and a total failure
/// yields "download everything" — never an error.
pub(crate) async fn reuse_release_assets(
    store: Arc<ArtifactStore>,
    project: String,
    tag: String,
    requested: Vec<String>,
    output_dir: PathBuf,
    deliver: bool,
) -> ReleaseReuseOutcome {
    let task = tokio::task::spawn_blocking(move || store.find_release(&project, &tag));
    let release = match task.await {
        Ok(Ok(release)) => release,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "release cache lookup failed; downloading all assets");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "release reuse task failed; downloading all assets");
            None
        }
    };
    match release {
        // Copied here, not in the task above: see the module's "Detached work".
        Some(release) => reuse_assets(&release, requested, &output_dir, deliver),
        None => ReleaseReuseOutcome {
            to_download: requested,
            ..ReleaseReuseOutcome::default()
        },
    }
}

/// Split `requested` into the assets reused from the cached `release` and
/// those to download, as [`reuse_variants`] does for a build.
fn reuse_assets(
    release: &StoredRelease,
    requested: Vec<String>,
    output_dir: &Path,
    deliver: bool,
) -> ReleaseReuseOutcome {
    let mut outcome = ReleaseReuseOutcome::default();
    // Only a delivering download needs the output directory; warming never
    // writes there.
    if deliver && let Err(e) = std::fs::create_dir_all(output_dir) {
        tracing::warn!(error = %e, "failed to prepare output dir; downloading all assets");
        outcome.to_download = requested;
        return outcome;
    }
    for name in requested {
        let Some(asset) = release.assets.iter().find(|asset| asset.filename == name) else {
            outcome.to_download.push(name);
            continue;
        };
        match hand_out(asset, output_dir, deliver) {
            Ok(path) => {
                outcome.cached.push(CachedAsset {
                    filename: asset.filename.clone(),
                    path,
                    size: asset.size_bytes,
                });
                outcome.in_cache.push(asset.clone());
            }
            Err(e) => {
                tracing::warn!(error = %e, asset = %name, "failed to copy cached asset; downloading it");
                outcome.to_download.push(name);
            }
        }
    }
    outcome
}

/// Best-effort warm: cache a release's delivered assets under its tag.
///
/// Idempotent and self-healing, mirroring [`store_build`]; already-cached
/// assets are recognized and not recopied. Never fails the download; a
/// storage error becomes one warning, as in [`store_build`].
///
/// Returns the resulting [`StoredRelease`] on success (its assets carry their
/// canonical in-cache paths), or `None` when there was nothing to store or the
/// warm failed. `warm_cache` uses the returned release to re-point its output
/// artifacts at the cache. Waits for the write without a limit; a normal
/// download uses [`StoreJob`].
pub(crate) async fn store_release(
    store: Arc<ArtifactStore>,
    metadata: ReleaseMetadata,
    files: FilesToStore,
    reporter: &dyn ProgressReporter,
) -> Option<StoredRelease> {
    write_release(store, metadata, files, reporter, None).await
}

/// [`store_release`], given up after `wait` if there is one.
async fn write_release(
    store: Arc<ArtifactStore>,
    metadata: ReleaseMetadata,
    files: FilesToStore,
    reporter: &dyn ProgressReporter,
    wait: Option<Duration>,
) -> Option<StoredRelease> {
    let write = move |files: &[SourceArtifact]| store.store_release(&metadata, files);
    let outcome = store_detached(files, write, reporter, "release download", wait).await?;
    tracing::debug!(
        newly_stored = outcome.newly_stored.len(),
        reused = outcome.reused.len(),
        "warmed release cache"
    );
    Some(outcome.release)
}

/// Log and report that a `what` (build, release download) was not cached.
fn report_not_cached(reporter: &dyn ProgressReporter, what: &str, reason: &str) {
    tracing::warn!(reason, "failed to store {what} in the artifact cache");
    reporter.report(&BuildEvent::Warning(format!(
        "this {what} could not be stored in the artifact cache ({reason}); it is not cached"
    )));
}

/// Log and report that the cache write of a `what` was given up after `wait`.
fn report_given_up(reporter: &dyn ProgressReporter, what: &str, wait: Duration) {
    tracing::warn!(?wait, "gave up writing {what} to the artifact cache");
    reporter.report(&BuildEvent::Warning(format!(
        "this {what} was not written to the artifact cache within {wait:?}; it may not be cached"
    )));
}

/// Log and report that `left_out`, files of a `what` that were reused from the
/// cache, are no longer in it.
fn report_partly_cached(reporter: &dyn ProgressReporter, what: &str, left_out: &[String]) {
    let names = left_out.join(", ");
    tracing::warn!(files = names, "reused files left the artifact cache");
    reporter.report(&BuildEvent::Warning(format!(
        "this {what} is only partly in the artifact cache; removed from it meanwhile: {names}"
    )));
}

/// Materialize every `key` from a stored build into cache-origin
/// [`ProducedArtifact`]s.
///
/// With `deliver = true` each variant is copied into `output_dir` and the
/// returned artifact points there. With `deliver = false` (cache warming)
/// nothing is copied and `output_dir` is untouched — the returned artifact
/// references the file already in the cache.
///
/// Errors if a key is absent (defensive — the fast path's `require_variants`
/// should guarantee presence) or a copy fails, so the caller can fall back to
/// building.
fn collect_variants(
    build: &StoredBuild,
    keys: &[Option<String>],
    output_dir: &Path,
    deliver: bool,
) -> std::io::Result<Vec<ProducedArtifact>> {
    if deliver {
        std::fs::create_dir_all(output_dir)?;
    }
    let mut produced = Vec::with_capacity(keys.len());
    for key in keys {
        let artifact = build.artifact(key.as_deref()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("cached build is missing variant {key:?}"),
            )
        })?;
        let path = hand_out(artifact, output_dir, deliver)?;
        produced.push(cache_artifact(artifact, path));
    }
    Ok(produced)
}

/// Build a cache-origin [`ProducedArtifact`] for a stored artifact copied to
/// `dest`.
fn cache_artifact(artifact: &StoredArtifact, dest: PathBuf) -> ProducedArtifact {
    ProducedArtifact::new(
        artifact.variant_id.clone(),
        dest,
        artifact.filename.clone(),
        artifact.size_bytes,
    )
    .with_origin(ArtifactOrigin::Cache)
}

/// Helpers for tests that stop a build while its cache write waits.
#[cfg(test)]
pub(crate) mod testutil {
    use std::fs::File;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use apvm_storage::ArtifactStore;

    use crate::build::progress::{BuildEvent, ProgressReporter};

    /// Hold the store lock of the cache at `base` through a handle of its
    /// own, as another apvm process would, until the file is dropped.
    pub(crate) fn lock_cache(base: &Path) -> File {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(base.join(".apvm.lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }

    /// Wait until `store` has only `holders` handles left: every detached
    /// cache task is done with it.
    pub(crate) async fn detached_work_ended(store: &Arc<ArtifactStore>, holders: usize) {
        for _ in 0..1000 {
            if Arc::strong_count(store) == holders {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("detached cache work still runs after 10 s");
    }

    /// File content no other test (or concurrent test run) uses.
    pub(crate) fn unique_content(name: &str) -> String {
        format!("{name}-{}", std::process::id())
    }

    /// The warnings `run` reports, and its value.
    pub(crate) async fn with_warnings<T>(
        run: impl AsyncFnOnce(&dyn ProgressReporter) -> T,
    ) -> (T, Vec<String>) {
        let warnings = std::sync::Mutex::new(Vec::new());
        let reporter = crate::ClosureReporter::new(|event| {
            if let BuildEvent::Warning(message) = event {
                warnings.lock().unwrap().push(message.clone());
            }
        });
        let value = run(&reporter).await;
        (value, warnings.lock().unwrap().clone())
    }

    /// Wait until no private copy holds `content`: a store's copy goes just
    /// after the store itself is done.
    pub(crate) async fn private_copy_removed(content: &str) {
        for _ in 0..1000 {
            if private_copies_of(content).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("left behind: {:?}", private_copies_of(content));
    }

    /// The private copies in the system's temp directory that hold a file
    /// with exactly `content`.
    pub(crate) fn private_copies_of(content: &str) -> Vec<PathBuf> {
        let holds = |dir: &PathBuf| {
            std::fs::read_dir(dir).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|e| std::fs::read(e.path()).is_ok_and(|b| b == content.as_bytes()))
            })
        };
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("apvm-store-"))
            .map(|e| e.path())
            .filter(holds)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::with_warnings;
    use super::*;
    use crate::build::BuildContext;
    use crate::build::plugins::{BuildArtifact, BuildVariant, VersionRequirement};
    use crate::build::progress::BuildStep;
    use apvm_storage::BuildSource;

    // ---- Test builder: configurable variants + version requirement --------

    struct FakeBuilder {
        variants: Vec<&'static str>,
        requirement: VersionRequirement,
        default_version: Option<&'static str>,
    }

    impl Builder for FakeBuilder {
        fn version_requirement(&self) -> VersionRequirement {
            self.requirement
        }
        fn default_version(&self) -> Option<&'static str> {
            self.default_version
        }
        fn variants(&self) -> Vec<BuildVariant> {
            self.variants
                .iter()
                .map(|id| BuildVariant {
                    id,
                    name: id,
                    description: id,
                })
                .collect()
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            vec![]
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            vec![]
        }
        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<BuildArtifact>> {
            Ok(vec![])
        }
    }

    fn multi_variant() -> FakeBuilder {
        FakeBuilder {
            variants: vec!["free", "pro-de", "pro-en"],
            requirement: VersionRequirement::Required,
            default_version: Some("9.99.99"),
        }
    }

    fn single_output_embedded() -> FakeBuilder {
        FakeBuilder {
            variants: vec![],
            requirement: VersionRequirement::Embedded,
            default_version: None,
        }
    }

    fn optional_no_default() -> FakeBuilder {
        FakeBuilder {
            variants: vec![],
            requirement: VersionRequirement::Optional,
            default_version: None,
        }
    }

    /// Optional builder that *advertises* a default — used to confirm the
    /// default is NOT used as the predicted version (Optional detects from
    /// source, so the default would be a wrong cache key).
    fn optional_with_default() -> FakeBuilder {
        FakeBuilder {
            variants: vec![],
            requirement: VersionRequirement::Optional,
            default_version: Some("9.99.99"),
        }
    }

    // ---- variant_keys -----------------------------------------------------

    #[test]
    fn variant_keys_explicit_request() {
        let b = multi_variant();
        assert_eq!(
            variant_keys(&b, &["free", "pro-en"]),
            vec![Some("free".to_string()), Some("pro-en".to_string())]
        );
    }

    #[test]
    fn variant_keys_empty_request_expands_to_all_variants() {
        let b = multi_variant();
        assert_eq!(
            variant_keys(&b, &[]),
            vec![
                Some("free".to_string()),
                Some("pro-de".to_string()),
                Some("pro-en".to_string()),
            ]
        );
    }

    #[test]
    fn variant_keys_single_output_is_variant_less() {
        let b = single_output_embedded();
        assert_eq!(variant_keys(&b, &[]), vec![None]);
    }

    // ---- predicted_version ------------------------------------------------

    #[test]
    fn predicted_version_embedded_is_none() {
        // Embedded derives its version from source and ignores `--ver`, so it
        // is never predictable — with or without an explicit version.
        let b = single_output_embedded();
        assert_eq!(predicted_version(&b, Some("3.0.0")), None);
        assert_eq!(predicted_version(&b, None), None);
    }

    #[test]
    fn predicted_version_uses_explicit_then_default() {
        let b = multi_variant();
        assert_eq!(
            predicted_version(&b, Some("5.1.0")),
            Some("5.1.0".to_string())
        );
        // Required builder with no `--ver` falls back to its default.
        assert_eq!(predicted_version(&b, None), Some("9.99.99".to_string()));
    }

    #[test]
    fn predicted_version_optional_never_uses_default() {
        // Optional builders detect from source when no `--ver` is given, so the
        // default must NOT become the predicted key (it would mismatch what the
        // build actually produces). An explicit `--ver` is still honored.
        let no_default = optional_no_default();
        assert_eq!(predicted_version(&no_default, None), None);
        assert_eq!(
            predicted_version(&no_default, Some("3.17.4")),
            Some("3.17.4".to_string())
        );

        let with_default = optional_with_default();
        assert_eq!(
            predicted_version(&with_default, None),
            None,
            "an Optional builder's default is not the version it builds"
        );
        assert_eq!(
            predicted_version(&with_default, Some("3.17.4")),
            Some("3.17.4".to_string())
        );
    }

    // ---- store-backed helpers (temp ArtifactStore, no git/GitHub) ---------

    /// Seed a build into a temp store with the given variants at `version`.
    /// Returns the store base dir and the store.
    fn seed_store(
        variants: &[(Option<&str>, &str)], // (variant_id, filename)
        version: &str,
        commit: &str,
    ) -> (tempfile::TempDir, Arc<ArtifactStore>) {
        let base = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(base.path()).unwrap();
        let src = tempfile::tempdir().unwrap();

        let mut source_artifacts = Vec::new();
        for (variant_id, filename) in variants {
            let path = src.path().join(filename);
            std::fs::write(&path, format!("contents-of-{filename}")).unwrap();
            source_artifacts.push(SourceArtifact {
                variant_id: variant_id.map(str::to_string),
                path,
                target_name: filename.to_string(),
            });
        }
        let metadata = BuildMetadata::new(
            "backwpup",
            version,
            BuildSource::PullRequest(123),
            commit,
            "develop".to_string(),
        );
        store.store(&metadata, &source_artifacts).unwrap();
        (base, Arc::new(store))
    }

    #[tokio::test]
    async fn fast_path_full_hit_copies_all_requested() {
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip"), (Some("pro-en"), "pro-en.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let hit = fast_path_lookup_and_copy(
            store,
            "backwpup".to_string(),
            "a1b2c3d".to_string(), // short SHA still matches
            Some("5.6.0".to_string()),
            keys,
            out.path().to_path_buf(),
            true,
        )
        .await
        .expect("expected a full cache hit");

        assert_eq!(hit.version, "5.6.0");
        assert_eq!(hit.artifacts.len(), 2);
        assert!(
            hit.artifacts
                .iter()
                .all(|a| a.origin == ArtifactOrigin::Cache)
        );
        assert!(out.path().join("free.zip").is_file());
        assert!(out.path().join("pro-en.zip").is_file());
    }

    #[tokio::test]
    async fn fast_path_misses_when_a_variant_is_absent() {
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        // Request free + pro-en, but only free is cached → miss (not a partial).
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let hit = fast_path_lookup_and_copy(
            store,
            "backwpup".to_string(),
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".to_string(),
            Some("5.6.0".to_string()),
            keys,
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(hit.is_none());
        assert!(
            !out.path().join("free.zip").exists(),
            "no partial copy on a full-hit miss"
        );
    }

    #[tokio::test]
    async fn fast_path_misses_on_version_mismatch() {
        // The cache holds this commit at 5.6.0; pinning a different version must
        // MISS (a build at another version is never served in its place), so the
        // caller rebuilds/downloads at the requested version.
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string())];

        let hit = fast_path_lookup_and_copy(
            store,
            "backwpup".to_string(),
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".to_string(),
            Some("9.9.9".to_string()),
            keys,
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(
            hit.is_none(),
            "a different cached version must not be served"
        );
        assert!(
            !out.path().join("free.zip").exists(),
            "a version mismatch must not copy anything"
        );
    }

    #[tokio::test]
    async fn reuse_partitions_present_and_missing() {
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let outcome = reuse_and_copy(
            store,
            "backwpup".to_string(),
            "5.6.0".to_string(),
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".to_string(),
            keys,
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert_eq!(outcome.reused.len(), 1, "free is cached and reused");
        assert_eq!(outcome.reused[0].variant_id.as_deref(), Some("free"));
        assert_eq!(outcome.reused[0].origin, ArtifactOrigin::Cache);
        assert_eq!(outcome.to_build, vec![Some("pro-en".to_string())]);
        assert!(out.path().join("free.zip").is_file());
    }

    #[tokio::test]
    async fn reuse_uncached_commit_builds_everything() {
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string())];

        // Different commit → nothing cached → build all requested.
        let outcome = reuse_and_copy(
            store,
            "backwpup".to_string(),
            "5.6.0".to_string(),
            "ffffffffffffffffffffffffffffffffffffffff".to_string(),
            keys.clone(),
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(outcome.reused.is_empty());
        assert_eq!(outcome.to_build, keys);
    }

    #[tokio::test]
    async fn store_build_warms_the_cache() {
        let base = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::open(base.path()).unwrap());
        let src = tempfile::tempdir().unwrap();
        let zip = src.path().join("free.zip");
        std::fs::write(&zip, b"zip").unwrap();

        let metadata = BuildMetadata::new(
            "backwpup",
            "5.6.0",
            BuildSource::PullRequest(1),
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
            "develop".to_string(),
        );
        let artifacts = vec![SourceArtifact {
            variant_id: Some("free".to_string()),
            path: zip,
            target_name: "free.zip".to_string(),
        }];

        store_build(
            Arc::clone(&store),
            metadata,
            FilesToStore::private_in_place(artifacts),
            &crate::NullReporter,
        )
        .await;

        // The build is now findable.
        let found = store
            .find_by_commit("backwpup", "5.6.0", "a1b2c3d")
            .unwrap();
        assert!(found.is_some());
    }

    // ---- release helpers --------------------------------------------------

    /// Seed a cached release for `project`/`tag` with the given asset filenames.
    fn seed_release(
        project: &str,
        tag: &str,
        assets: &[&str],
    ) -> (tempfile::TempDir, Arc<ArtifactStore>) {
        let base = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(base.path()).unwrap();
        let src = tempfile::tempdir().unwrap();
        let source_assets: Vec<SourceArtifact> = assets
            .iter()
            .map(|name| {
                let path = src.path().join(name);
                std::fs::write(&path, format!("asset-{name}")).unwrap();
                SourceArtifact {
                    variant_id: None,
                    path,
                    target_name: name.to_string(),
                }
            })
            .collect();
        store
            .store_release(&ReleaseMetadata::new(project, tag), &source_assets)
            .unwrap();
        (base, Arc::new(store))
    }

    // Realistic BackWPup release assets: each variant is a distinct filename,
    // so the (tag, filename)-keyed cache distinguishes them.
    const FREE: &str = "backwpup-free-5.6.8.zip";
    const PRO_EN: &str = "backwpup-pro-en-5.6.8.zip";
    const PRO_DE: &str = "backwpup-pro-de-5.6.8.zip";

    #[tokio::test]
    async fn release_reuse_full_hit_copies_all_variants() {
        // All three variant assets cached; requesting all three → full hit.
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE, PRO_EN, PRO_DE]);
        let out = tempfile::tempdir().unwrap();

        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            vec![FREE.to_string(), PRO_EN.to_string(), PRO_DE.to_string()],
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert_eq!(outcome.cached.len(), 3);
        assert!(outcome.to_download.is_empty(), "nothing left to download");
        assert!(out.path().join(FREE).is_file());
        assert!(out.path().join(PRO_EN).is_file());
        assert!(out.path().join(PRO_DE).is_file());
    }

    #[tokio::test]
    async fn release_reuse_new_variant_downloads_only_missing() {
        // Only the `free` variant is cached; requesting free + pro-en reuses
        // free and downloads only pro-en — the per-variant partial case.
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE]);
        let out = tempfile::tempdir().unwrap();

        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            vec![FREE.to_string(), PRO_EN.to_string()],
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert_eq!(outcome.cached.len(), 1);
        assert_eq!(outcome.cached[0].filename, FREE);
        assert_eq!(outcome.to_download, vec![PRO_EN.to_string()]);
        assert!(out.path().join(FREE).is_file());
        assert!(!out.path().join(PRO_EN).exists());
    }

    #[tokio::test]
    async fn release_reuse_does_not_confuse_variants() {
        // `free` cached; requesting *only* pro-en must NOT reuse free — it
        // downloads pro-en. Guards against variant collision.
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE]);
        let out = tempfile::tempdir().unwrap();

        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            vec![PRO_EN.to_string()],
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(
            outcome.cached.is_empty(),
            "free must not satisfy a pro-en request"
        );
        assert_eq!(outcome.to_download, vec![PRO_EN.to_string()]);
    }

    #[tokio::test]
    async fn release_reuse_uncached_tag_downloads_all() {
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE]);
        let out = tempfile::tempdir().unwrap();

        // A different tag isn't cached → everything must be downloaded.
        let requested = vec![FREE.to_string()];
        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v9.9.9".to_string(),
            requested.clone(),
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(outcome.cached.is_empty());
        assert_eq!(outcome.to_download, requested);
    }

    #[tokio::test]
    async fn store_release_warms_the_cache() {
        let base = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::open(base.path()).unwrap());
        let src = tempfile::tempdir().unwrap();
        let zip = src.path().join("free.zip");
        std::fs::write(&zip, b"asset").unwrap();

        let metadata = ReleaseMetadata::new("backwpup", "v5.6.8");
        let assets = vec![SourceArtifact {
            variant_id: None,
            path: zip,
            target_name: "free.zip".to_string(),
        }];

        let files = FilesToStore::private_in_place(assets);
        store_release(Arc::clone(&store), metadata, files, &crate::NullReporter).await;

        assert!(store.has_release("backwpup", "v5.6.8").unwrap());
    }

    // ---- warm mode (`deliver = false`): reference the cache, write nothing ----

    #[tokio::test]
    async fn a_failed_cache_write_warns_once_instead_of_passing_silently() {
        // Audit A1: an open cache that refused the write reported nothing,
        // so a warm "succeeded" with nothing cached.
        let cache = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
        let gone = SourceArtifact {
            variant_id: None,
            path: cache.path().join("no-such-file.zip"),
            target_name: "plugin.zip".to_string(),
        };
        let warnings = std::sync::Mutex::new(Vec::new());
        let reporter = crate::ClosureReporter::new(|event| {
            if let BuildEvent::Warning(message) = event {
                warnings.lock().unwrap().push(message.clone());
            }
        });
        let metadata = BuildMetadata::new(
            "test",
            "1.0.0",
            apvm_storage::BuildSource::PullRequest(1),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "main".to_string(),
        );
        let stored = store_build(
            Arc::clone(&store),
            metadata,
            FilesToStore::private_in_place(vec![gone.clone()]),
            &reporter,
        )
        .await;
        assert!(stored.is_none());
        let release = store_release(
            Arc::clone(&store),
            ReleaseMetadata::new("test", "v1.0.0"),
            FilesToStore::private_in_place(vec![gone]),
            &reporter,
        )
        .await;
        assert!(release.is_none());
        let warnings = warnings.into_inner().unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with(
            "this build could not be stored in the artifact cache (artifact source file not found"
        ));
        assert!(warnings[0].ends_with("; it is not cached"));
        assert!(warnings[1].starts_with("this release download could not be stored"));
    }

    /// The output directory must be empty (contain no entries).
    fn assert_output_empty(dir: &std::path::Path) {
        assert!(
            std::fs::read_dir(dir).unwrap().next().is_none(),
            "warm mode must not write anything to the output directory"
        );
    }

    #[tokio::test]
    async fn fast_path_warm_references_cache_without_copying() {
        let (base, store) = seed_store(
            &[(Some("free"), "free.zip"), (Some("pro-en"), "pro-en.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let hit = fast_path_lookup_and_copy(
            store,
            "backwpup".to_string(),
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".to_string(),
            Some("5.6.0".to_string()),
            keys,
            out.path().to_path_buf(),
            false, // deliver = false → warm
        )
        .await
        .expect("full hit expected");

        assert_eq!(hit.artifacts.len(), 2);
        assert!(
            hit.artifacts
                .iter()
                .all(|a| a.origin == ArtifactOrigin::Cache)
        );
        // Every artifact references the file already inside the cache...
        for artifact in &hit.artifacts {
            assert!(
                artifact.path.starts_with(base.path()),
                "warm artifact must reference the in-cache file, got {}",
                artifact.path.display()
            );
            assert!(artifact.path.is_file(), "referenced cache file must exist");
        }
        // ...and nothing was copied to the output directory.
        assert_output_empty(out.path());
    }

    #[tokio::test]
    async fn reuse_warm_references_cache_without_copying() {
        let (base, store) = seed_store(
            &[(Some("free"), "free.zip")],
            "5.6.0",
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
        );
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let outcome = reuse_and_copy(
            store,
            "backwpup".to_string(),
            "5.6.0".to_string(),
            "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".to_string(),
            keys,
            out.path().to_path_buf(),
            false, // warm
        )
        .await;

        assert_eq!(outcome.reused.len(), 1, "free is cached and reused");
        assert_eq!(outcome.reused[0].variant_id.as_deref(), Some("free"));
        assert_eq!(outcome.reused[0].origin, ArtifactOrigin::Cache);
        assert!(
            outcome.reused[0].path.starts_with(base.path()),
            "reused artifact must reference the in-cache file"
        );
        assert_eq!(outcome.to_build, vec![Some("pro-en".to_string())]);
        assert_output_empty(out.path());
    }

    #[tokio::test]
    async fn release_reuse_warm_references_cache_without_copying() {
        let (base, store) = seed_release("backwpup", "v5.6.8", &[FREE, PRO_EN]);
        let out = tempfile::tempdir().unwrap();

        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            vec![FREE.to_string(), PRO_EN.to_string()],
            out.path().to_path_buf(),
            false, // warm
        )
        .await;

        assert_eq!(outcome.cached.len(), 2);
        assert!(outcome.to_download.is_empty(), "both assets already cached");
        for asset in &outcome.cached {
            assert!(
                asset.path.starts_with(base.path()),
                "warm asset must reference the cached file, got {}",
                asset.path.display()
            );
            assert!(asset.path.is_file(), "referenced cache file must exist");
        }
        assert_output_empty(out.path());
    }

    // ---- Degraded paths: every failure falls back to building/downloading ----

    const SHA: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

    /// An output directory that can never be created (its parent is a file),
    /// plus the guard keeping that file alive.
    fn unpreparable_output_dir() -> (tempfile::NamedTempFile, PathBuf) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let dir = file.path().join("out");
        (file, dir)
    }

    /// Delete the cached file of `variant` behind the store's back, as an
    /// external cleanup or disk error would.
    fn delete_cached_file(store: &ArtifactStore, variant: Option<&str>) {
        let build = store
            .find_by_commit("backwpup", "5.6.0", SHA)
            .unwrap()
            .expect("seeded build");
        std::fs::remove_file(&build.artifact(variant).unwrap().path).unwrap();
    }

    #[tokio::test]
    async fn fast_path_falls_back_to_a_build_when_the_output_dir_is_unusable() {
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let (_guard, out) = unpreparable_output_dir();

        let hit = fast_path_lookup_and_copy(
            store,
            "backwpup".to_string(),
            SHA.to_string(),
            Some("5.6.0".to_string()),
            vec![Some("free".to_string())],
            out,
            true,
        )
        .await;

        assert!(hit.is_none(), "a copy failure must mean rebuild, not error");
    }

    #[tokio::test]
    async fn fast_path_misses_when_a_cached_file_vanished() {
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        delete_cached_file(&store, Some("free"));
        let out = tempfile::tempdir().unwrap();

        let hit = fast_path_lookup_and_copy(
            store,
            "backwpup".to_string(),
            SHA.to_string(),
            Some("5.6.0".to_string()),
            vec![Some("free".to_string())],
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(hit.is_none());
    }

    #[tokio::test]
    async fn reuse_builds_everything_when_the_output_dir_is_unusable() {
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let (_guard, out) = unpreparable_output_dir();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let outcome = reuse_and_copy(
            store,
            "backwpup".to_string(),
            "5.6.0".to_string(),
            SHA.to_string(),
            keys.clone(),
            out,
            true,
        )
        .await;

        assert!(outcome.reused.is_empty());
        assert_eq!(outcome.to_build, keys);
    }

    #[tokio::test]
    async fn reuse_rebuilds_every_variant_of_a_damaged_build() {
        // The store only serves healthy builds, so one vanished file makes the
        // whole build a miss: every variant is rebuilt and none is silently
        // dropped from the output.
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip"), (Some("pro-en"), "pro-en.zip")],
            "5.6.0",
            SHA,
        );
        delete_cached_file(&store, Some("free"));
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        let outcome = reuse_and_copy(
            store,
            "backwpup".to_string(),
            "5.6.0".to_string(),
            SHA.to_string(),
            keys.clone(),
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(outcome.reused.is_empty());
        assert_eq!(outcome.to_build, keys);
        assert!(!out.path().join("pro-en.zip").exists());
    }

    #[tokio::test]
    async fn release_reuse_downloads_everything_when_the_output_dir_is_unusable() {
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE]);
        let (_guard, out) = unpreparable_output_dir();
        let requested = vec![FREE.to_string()];

        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            requested.clone(),
            out,
            true,
        )
        .await;

        assert!(outcome.cached.is_empty());
        assert_eq!(outcome.to_download, requested);
    }

    #[tokio::test]
    async fn release_reuse_redownloads_an_asset_whose_cached_file_vanished() {
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE]);
        let release = store.find_release("backwpup", "v5.6.8").unwrap().unwrap();
        std::fs::remove_file(&release.assets[0].path).unwrap();
        let out = tempfile::tempdir().unwrap();

        let outcome = reuse_release_assets(
            store,
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            vec![FREE.to_string()],
            out.path().to_path_buf(),
            true,
        )
        .await;

        assert!(outcome.cached.is_empty());
        assert_eq!(outcome.to_download, [FREE.to_string()]);
    }

    #[tokio::test]
    async fn storing_nothing_is_a_silent_no_op() {
        let cache = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::open(cache.path()).unwrap());
        let warned = std::sync::atomic::AtomicBool::new(false);
        let reporter = crate::ClosureReporter::new(|event| {
            if matches!(event, BuildEvent::Warning(_)) {
                warned.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let metadata = BuildMetadata::new(
            "test",
            "1.0.0",
            BuildSource::PullRequest(1),
            SHA,
            "main".to_string(),
        );

        let build = store_build(
            Arc::clone(&store),
            metadata,
            FilesToStore::private_in_place(vec![]),
            &reporter,
        )
        .await;
        let release = store_release(
            Arc::clone(&store),
            ReleaseMetadata::new("test", "v1.0.0"),
            FilesToStore::private_in_place(vec![]),
            &reporter,
        )
        .await;

        assert!(build.is_none() && release.is_none());
        assert!(!warned.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            store
                .find_by_commit("test", "1.0.0", SHA)
                .unwrap()
                .is_none()
        );
        assert!(store.find_release("test", "v1.0.0").unwrap().is_none());
    }

    // ---- Detached work: a stopped build's store is harmless ----------------

    /// Poll `work`, which must be waiting for the cache, for a moment, then
    /// drop it as a stopped build does.
    async fn stop_while_waiting<T>(work: impl Future<Output = T>) {
        let patience = std::time::Duration::from_millis(300);
        let ended = tokio::time::timeout(patience, work).await.is_ok();
        assert!(!ended, "the work must wait for the cache");
    }

    #[tokio::test]
    async fn a_stopped_release_download_caches_its_own_asset() {
        // The store outlives the dropped download and reads its files only
        // once it has the cache lock; by then another download may have
        // written the same output path.
        use super::testutil::{
            detached_work_ended, lock_cache, private_copy_removed, unique_content,
        };
        let base = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::open(base.path()).unwrap());
        let out = tempfile::tempdir().unwrap();
        let zip = out.path().join(FREE);
        let first = unique_content("first-release");
        let mut files = FilesToStore::default();
        files
            .save_download(FREE, first.as_bytes(), &zip, false)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&zip).unwrap(), first, "delivered");
        // Already before the store starts: the other assets may still be
        // downloading.
        std::fs::write(&zip, "second release").unwrap();
        let lock = lock_cache(base.path());

        let metadata = ReleaseMetadata::new("backwpup", "v5.6.8");
        let storing = store_release(Arc::clone(&store), metadata, files, &crate::NullReporter);
        stop_while_waiting(storing).await;
        drop(lock);
        detached_work_ended(&store, 1).await;

        let release = store.find_release("backwpup", "v5.6.8").unwrap().unwrap();
        assert_eq!(release.assets[0].filename, FREE);
        assert_eq!(
            std::fs::read_to_string(&release.assets[0].path).unwrap(),
            first
        );
        private_copy_removed(&first).await;
    }

    #[tokio::test]
    async fn a_given_up_release_write_warns_and_leaves_no_copy() {
        use super::testutil::{detached_work_ended, lock_cache, private_copies_of, unique_content};
        let base = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::open(base.path()).unwrap());
        let out = tempfile::tempdir().unwrap();
        let content = unique_content("given-up-release");
        let mut files = FilesToStore::default();
        files
            .save_download(FREE, content.as_bytes(), &out.path().join(FREE), false)
            .unwrap();
        let metadata = ReleaseMetadata::new("backwpup", "v5.6.8");
        let job = StoreJob::release(Arc::clone(&store), metadata, files);

        let lock = lock_cache(base.path());
        let ((), warnings) = with_warnings(async |reporter: &dyn ProgressReporter| {
            job.finish_within(Duration::from_millis(100), reporter)
                .await;
        })
        .await;
        assert_eq!(
            warnings,
            [
                "this release download was not written to the artifact cache within 100ms; \
              it may not be cached"
            ]
        );
        assert!(private_copies_of(&content).is_empty());

        drop(lock);
        detached_work_ended(&store, 1).await;
        assert!(store.find_release("backwpup", "v5.6.8").unwrap().is_none());
    }

    #[test]
    fn a_write_still_queued_when_given_up_never_runs() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let src = tempfile::tempdir().unwrap();
        let zip = src.path().join("a.zip");
        std::fs::write(&zip, "zip").unwrap();
        // In place: there are no copies whose removal would need the pool.
        let files = FilesToStore::private_in_place(vec![source(None, zip, "a.zip")]);
        runtime.block_on(async {
            // Not forever: a write waited for then fails the test, not hangs it.
            let limit = Duration::from_secs(10);
            let blocker = tokio::task::spawn_blocking(move || released.recv_timeout(limit));
            let flag = Arc::clone(&ran);
            let write = move |_: &[SourceArtifact]| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            };
            let wait = Some(Duration::from_millis(50));
            let stored = store_detached(files, write, &crate::NullReporter, "build", wait).await;
            assert!(stored.is_none());
            release.send(()).unwrap();
            blocker.await.unwrap().unwrap();
            // Queued behind the write, on the same thread.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
        });
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn withdrawn_copies_are_never_removed_twice() {
        // The write's end must leave the path alone: by then it may be
        // another process's.
        let copies = PrivateCopies::create().unwrap();
        let path = copies.path().to_path_buf();
        copies.withdraw();
        assert!(!path.exists());
        std::fs::create_dir(&path).unwrap();
        copies.withdraw();
        drop(copies);
        assert!(path.exists());
        std::fs::remove_dir(&path).unwrap();
    }

    /// Set, to a cache directory, only in the process that
    /// [`a_store_killed_mid_write_is_harmless`] re-runs itself in.
    const KILLED_STORE_ENV: &str = "APVM_TEST_KILLED_STORE";

    /// The names of [`big_files`].
    const BIG: [&str; 2] = ["free.zip", "pro.zip"];

    /// Two new 64 MiB files (sparse) in `dir`: big enough that a write is
    /// caught in the middle.
    fn big_files(dir: &Path) -> Vec<SourceArtifact> {
        BIG.map(|name| {
            let path = dir.join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(64 * 1024 * 1024).unwrap();
            source(Some(name.trim_end_matches(".zip")), path, name)
        })
        .to_vec()
    }

    /// Whether a file whose name starts with `prefix` is anywhere in `dir`.
    fn holds_file(dir: &Path, prefix: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.flatten().any(|entry| {
            entry.file_name().to_string_lossy().starts_with(prefix)
                || (entry.path().is_dir() && holds_file(&entry.path(), prefix))
        })
    }

    /// Store [`big_files`] in the cache at `base` in a process of its own,
    /// killed once a file starting with `prefix` is there.
    fn kill_store_at(base: &Path, prefix: &str) {
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!("{module}::a_store_killed_mid_write_is_harmless");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1"])
            .env(KILLED_STORE_ENV, base)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        while !holds_file(&base.join("cache"), prefix) {
            assert!(child.try_wait().unwrap().is_none(), "ended before the kill");
            std::thread::sleep(Duration::from_millis(1));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success(), "killed, not finished");
    }

    #[test]
    fn a_store_killed_mid_write_is_harmless() {
        // What the CLI's exit does to a write it no longer waits for.
        let metadata = seeded_metadata();
        if let Some(base) = std::env::var_os(KILLED_STORE_ENV) {
            let src = tempfile::tempdir_in(&base).unwrap();
            let store = ArtifactStore::open(Path::new(&base).join("cache")).unwrap();
            store.store(&metadata, &big_files(src.path())).unwrap();
            return;
        }
        // During the first copy, and between the first file and the record.
        for stage in [".apvm-tmp-", BIG[0]] {
            let base = tempfile::tempdir().unwrap();
            let cache = base.path().join("cache");
            std::fs::create_dir(&cache).unwrap();
            drop(ArtifactStore::open(&cache).unwrap());
            kill_store_at(base.path(), stage);

            // Nothing is recorded, no lock is left, and the same build can be
            // stored in full.
            let store = ArtifactStore::open(&cache).unwrap();
            assert!(store.list_builds(None, None).unwrap().is_empty(), "{stage}");
            let src = tempfile::tempdir().unwrap();
            let stored = store.store(&metadata, &big_files(src.path())).unwrap();
            assert_eq!(stored.newly_stored, BIG, "{stage}: nothing taken over");
            let damage = store.verify(apvm_storage::VerifyMode::Checksum).unwrap();
            assert!(damage.is_empty(), "{stage}: {damage:?}");
        }
    }

    /// Hold the database's write lock of the cache at `base`, so that a
    /// lookup waits while it records the use of what it found.
    fn block_lookups(base: &Path) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(base.join("apvm.db")).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        db
    }

    #[tokio::test]
    async fn a_stopped_fast_path_never_writes_to_the_output_directory() {
        let (base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let out = tempfile::tempdir().unwrap();
        let blocker = block_lookups(base.path());

        stop_while_waiting(fast_path_lookup_and_copy(
            Arc::clone(&store),
            "backwpup".to_string(),
            SHA.to_string(),
            Some("5.6.0".to_string()),
            vec![Some("free".to_string())],
            out.path().to_path_buf(),
            true,
        ))
        .await;
        drop(blocker);
        super::testutil::detached_work_ended(&store, 1).await;

        assert_output_empty(out.path());
    }

    #[tokio::test]
    async fn a_stopped_variant_reuse_never_writes_to_the_output_directory() {
        let (base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let out = tempfile::tempdir().unwrap();
        let blocker = block_lookups(base.path());

        stop_while_waiting(reuse_and_copy(
            Arc::clone(&store),
            "backwpup".to_string(),
            "5.6.0".to_string(),
            SHA.to_string(),
            vec![Some("free".to_string())],
            out.path().to_path_buf(),
            true,
        ))
        .await;
        drop(blocker);
        super::testutil::detached_work_ended(&store, 1).await;

        assert_output_empty(out.path());
    }

    #[tokio::test]
    async fn a_stopped_asset_reuse_never_writes_to_the_output_directory() {
        let (base, store) = seed_release("backwpup", "v5.6.8", &[FREE]);
        let out = tempfile::tempdir().unwrap();
        let blocker = block_lookups(base.path());

        stop_while_waiting(reuse_release_assets(
            Arc::clone(&store),
            "backwpup".to_string(),
            "v5.6.8".to_string(),
            vec![FREE.to_string()],
            out.path().to_path_buf(),
            true,
        ))
        .await;
        drop(blocker);
        super::testutil::detached_work_ended(&store, 1).await;

        assert_output_empty(out.path());
    }

    /// Metadata of the build [`seed_store`] stores at `5.6.0` and [`SHA`].
    fn seeded_metadata() -> BuildMetadata {
        BuildMetadata::new(
            "backwpup",
            "5.6.0",
            BuildSource::PullRequest(123),
            SHA,
            "develop".to_string(),
        )
    }

    /// Reuse the seeded `free` variant, then lose it to `lose` and to another
    /// build's delivery, and store it with a newly built `pro-en`: the
    /// build's variants in the cache, and the warnings.
    async fn store_after_losing_free(
        lose: impl FnOnce(&ArtifactStore),
    ) -> (Vec<Option<String>>, Vec<String>) {
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let (out, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];
        let outcome = reuse_and_copy(
            Arc::clone(&store),
            "backwpup".to_string(),
            "5.6.0".to_string(),
            SHA.to_string(),
            keys,
            out.path().to_path_buf(),
            true,
        )
        .await;
        assert_eq!(outcome.reused[0].path, out.path().join("free.zip"));
        std::fs::write(out.path().join("free.zip"), "another commit's zip").unwrap();
        let pro = work.path().join("pro-en.zip");
        std::fs::write(&pro, "pro").unwrap();
        let built = ProducedArtifact::new(Some("pro-en".into()), pro, "pro-en.zip".into(), 3);
        let files = FilesToStore::of_workspace(&[built], false).reusing(outcome.in_cache);
        lose(&store);

        let (stored, warnings) = with_warnings(async |reporter: &dyn ProgressReporter| {
            store_build(Arc::clone(&store), seeded_metadata(), files, reporter).await
        })
        .await;

        assert!(stored.is_some(), "the new variant is stored: {warnings:?}");
        let builds = store.list_builds(None, None).unwrap();
        for artifact in &builds[0].artifacts {
            if let Ok(content) = std::fs::read_to_string(&artifact.path) {
                assert_ne!(content, "another commit's zip");
            }
        }
        let variants = store.get_existing_variants("backwpup", "5.6.0", SHA);
        (variants.unwrap(), warnings)
    }

    #[tokio::test]
    async fn a_reused_variant_is_never_stored_again_from_the_output_directory() {
        let (mut variants, warnings) = store_after_losing_free(|_| {}).await;
        variants.sort();
        let both = [Some("free".to_string()), Some("pro-en".to_string())];
        assert_eq!(variants, both, "nothing was lost");
        assert!(warnings.is_empty(), "{warnings:?}");

        let (variants, warnings) = store_after_losing_free(|store| {
            assert!(store.delete_build("backwpup", "5.6.0", SHA).unwrap());
        })
        .await;
        assert_eq!(variants, [Some("pro-en".to_string())]);
        assert_eq!(
            warnings,
            [
                "this build is only partly in the artifact cache; removed from it meanwhile: \
              free.zip"
            ]
        );
    }

    #[tokio::test]
    async fn a_reused_file_resized_in_the_cache_is_left_out() {
        // Stored again from its own path, it would be recorded as healthy.
        let (variants, warnings) = store_after_losing_free(|store| {
            let build = store.find_by_commit("backwpup", "5.6.0", SHA).unwrap();
            std::fs::write(&build.unwrap().artifacts[0].path, "cut").unwrap();
        })
        .await;
        assert_eq!(variants, [Some("pro-en".to_string())]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn a_file_cleaned_while_the_write_waits_costs_only_itself() {
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let build = store.find_by_commit("backwpup", "5.6.0", SHA);
        let reused = build.unwrap().unwrap().artifacts;
        let made = source(Some("pro-en"), "/work/pro-en.zip".into(), "pro-en.zip");
        let files = FilesToStore::private_in_place(vec![made]).reusing(reused);
        let attempts = std::cell::Cell::new(0);
        let write = |files: &[SourceArtifact]| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                std::fs::remove_file(&files[0].path).unwrap();
                let path = files[0].path.clone();
                return Err(apvm_storage::Error::SourceFileMissing { path });
            }
            Ok(files.len())
        };

        let result = files.store_with(write);

        assert_eq!(result, Ok((1, vec!["free.zip".to_string()])));
        // So does a file still there that the store refuses.
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let build = store.find_by_commit("backwpup", "5.6.0", SHA);
        let files = files.reusing(build.unwrap().unwrap().artifacts);
        let refuse = |files: &[SourceArtifact]| match files {
            [made] => Ok(made.target_name.clone()),
            _ => Err(apvm_storage::Error::SourceFileMissing {
                path: files[0].path.clone(),
            }),
        };
        let left_out = vec!["free.zip".to_string()];
        assert_eq!(
            files.store_with(refuse),
            Ok(("pro-en.zip".to_string(), left_out))
        );
        // An error no reused file explains is final.
        let fail = |_: &[SourceArtifact]| -> apvm_storage::Result<()> {
            attempts.set(attempts.get() + 1);
            Err(apvm_storage::Error::SourceFileMissing { path: "/x".into() })
        };
        attempts.set(0);
        assert!(files.store_with(fail).is_err());
        assert_eq!(attempts.get(), 1);
    }

    #[tokio::test]
    async fn a_fully_reused_build_that_left_the_cache_is_reported_not_cached() {
        let (_base, store) = seed_store(&[(Some("free"), "free.zip")], "5.6.0", SHA);
        let build = store.find_by_commit("backwpup", "5.6.0", SHA);
        let reused = build.unwrap().unwrap().artifacts;
        store.delete_build("backwpup", "5.6.0", SHA).unwrap();

        let (stored, warnings) = with_warnings(async |reporter: &dyn ProgressReporter| {
            let files = FilesToStore::default().reusing(reused);
            store_build(Arc::clone(&store), seeded_metadata(), files, reporter).await
        })
        .await;

        assert!(stored.is_none());
        assert_eq!(
            warnings,
            [
                "this build could not be stored in the artifact cache (its files were removed \
              from it meanwhile); it is not cached"
            ]
        );
        assert!(store.list_builds(None, None).unwrap().is_empty());
    }

    /// A source artifact of `variant` at `path`, stored as `target_name`.
    fn source(variant: Option<&str>, path: PathBuf, target_name: &str) -> SourceArtifact {
        SourceArtifact {
            variant_id: variant.map(str::to_string),
            path,
            target_name: target_name.to_string(),
        }
    }

    /// A built artifact of `variant` at `path`, named `name`.
    fn built(variant: Option<&str>, path: &Path, name: &str) -> ProducedArtifact {
        ProducedArtifact::new(
            variant.map(str::to_string),
            path.to_path_buf(),
            name.to_string(),
            1,
        )
    }

    #[test]
    fn a_private_copy_keeps_names_and_variants_and_goes_when_dropped() {
        let work = tempfile::tempdir().unwrap();
        let paths = [work.path().join("free.zip"), work.path().join("pro.zip")];
        std::fs::write(&paths[0], "free").unwrap();
        std::fs::write(&paths[1], "pro").unwrap();
        let artifacts = [
            built(Some("free"), &paths[0], "free.zip"),
            // A name the store refuses must not lead the copy elsewhere.
            built(Some("pro-en"), &paths[1], "../pro.zip"),
        ];

        let files = FilesToStore::of_workspace(&artifacts, false);

        let dir = files.copies.as_ref().unwrap().path().to_path_buf();
        assert_eq!(files.made.len(), 2);
        for (artifact, (variant, name, content)) in files.made.iter().zip([
            ("free", "free.zip", "free"),
            ("pro-en", "../pro.zip", "pro"),
        ]) {
            assert_eq!(artifact.variant_id.as_deref(), Some(variant));
            assert_eq!(artifact.target_name, name);
            assert_eq!(artifact.path.parent(), Some(dir.as_path()));
            assert_eq!(std::fs::read_to_string(&artifact.path).unwrap(), content);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "readable by the owner only");
        }
        drop(files);
        assert!(!dir.exists());
    }

    #[test]
    fn a_warm_reads_its_files_in_place() {
        let work = tempfile::tempdir().unwrap();
        let zip = work.path().join("a.zip");
        std::fs::write(&zip, "a").unwrap();

        let built = FilesToStore::of_workspace(&[built(None, &zip, "a.zip")], true);
        let mut downloaded = FilesToStore::default();
        downloaded.save_download("a.zip", b"a", &zip, true).unwrap();

        for files in [built, downloaded] {
            assert_eq!(files.made[0].path, zip);
            assert!(files.copies.is_none());
        }
    }

    #[tokio::test]
    async fn a_failed_private_copy_only_warns_and_leaves_nothing_behind() {
        use super::testutil::{private_copies_of, unique_content};
        let (base, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = Arc::new(ArtifactStore::open(base.path()).unwrap());
        let content = unique_content("half-copied");
        let zip = work.path().join("a.zip");
        std::fs::write(&zip, &content).unwrap();
        let artifacts = [
            built(None, &zip, "a.zip"),
            built(None, &work.path().join("gone.zip"), "gone.zip"),
            built(None, &zip, "b.zip"),
        ];

        let files = FilesToStore::of_workspace(&artifacts, false);

        assert!(private_copies_of(&content).is_empty());
        let (stored, warnings) = with_warnings(async |reporter: &dyn ProgressReporter| {
            store_build(Arc::clone(&store), seeded_metadata(), files, reporter).await
        })
        .await;
        assert!(stored.is_none());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with(
            "this build could not be stored in the artifact cache (failed to copy gone.zip for \
             the cache: "
        ));
        assert!(store.list_builds(None, None).unwrap().is_empty());
    }

    #[test]
    fn a_variant_cleaned_after_the_lookup_is_rebuilt_and_the_others_reused() {
        // Another process may run `cache clean` between the lookup and the
        // copy, which are separate steps.
        let (_base, store) = seed_store(
            &[(Some("free"), "free.zip"), (Some("pro-en"), "pro-en.zip")],
            "5.6.0",
            SHA,
        );
        let build = store
            .find_by_commit("backwpup", "5.6.0", SHA)
            .unwrap()
            .unwrap();
        delete_cached_file(&store, Some("free"));
        let out = tempfile::tempdir().unwrap();
        let keys = vec![Some("free".to_string()), Some("pro-en".to_string())];

        assert!(collect_variants(&build, &keys, out.path(), true).is_err());
        let outcome = reuse_variants(&build, keys, out.path(), true);

        assert_eq!(outcome.to_build, [Some("free".to_string())]);
        assert_eq!(outcome.reused.len(), 1);
        assert_eq!(outcome.reused[0].path, out.path().join("pro-en.zip"));
        assert_eq!(outcome.in_cache.len(), 1);
        assert!(!out.path().join("free.zip").exists());
    }

    #[test]
    fn an_asset_cleaned_after_the_lookup_is_downloaded_and_the_others_reused() {
        let (_base, store) = seed_release("backwpup", "v5.6.8", &[FREE, PRO_EN]);
        let release = store.find_release("backwpup", "v5.6.8").unwrap().unwrap();
        let free = release.assets.iter().find(|a| a.filename == FREE).unwrap();
        std::fs::remove_file(&free.path).unwrap();
        let out = tempfile::tempdir().unwrap();
        let requested = vec![FREE.to_string(), PRO_EN.to_string()];

        let outcome = reuse_assets(&release, requested, out.path(), true);

        assert_eq!(outcome.to_download, [FREE.to_string()]);
        assert_eq!(outcome.cached.len(), 1);
        assert_eq!(outcome.cached[0].path, out.path().join(PRO_EN));
        assert!(!out.path().join(FREE).exists());
    }
}

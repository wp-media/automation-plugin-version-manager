//! Reading and writing the inventory file (plan §7 "File handling", D15).
//!
//! - [`load`]: a missing file is an empty inventory. Content problems carry
//!   the file's path and their own locations (`sites[1].server`).
//! - [`save`], [`update`] and their tracked forms write under an exclusive
//!   lock on `inventory.json.lock` and replace the file atomically: a crash
//!   or a failed write leaves the previous file whole.
//! - [`update`] is the read-modify-write edit: load, change and save all
//!   happen under the lock, so concurrent edits (threads or processes) all
//!   land.
//! - [`load_tracked`] + [`save_if_unchanged`] are for callers that keep an
//!   inventory in memory between loading and saving it (the Node bindings'
//!   `SiteInventory`): the save writes only when the file still holds what
//!   was loaded (its [`Fingerprint`]), and fails with
//!   [`Error::InventoryChanged`] otherwise, so another process's edit made
//!   in between is never silently lost. [`save`] overwrites blindly: it is
//!   only for a deliberate "force". [`save`], [`save_if_unchanged`] and
//!   [`update_tracked`] return the fingerprint of what the file holds
//!   afterwards, so such a caller keeps tracking the file;
//!   [`update_tracked_with`] also hands the change the fingerprint of what
//!   it was loaded from.
//! - A write refuses a target it cannot use (a path that names no file, a
//!   symbolic link, a directory or a special file) before taking the lock,
//!   so the refusal creates neither the lock file nor a directory.
//!   [`check_path`] is that first check alone, for front ends that change a
//!   path (e.g. make it absolute) before passing it on.
//! - [`env_override`]: the `APVM_INVENTORY` override, for front ends.
//!
//! How the file is opened (symbolic links are refused), locked and replaced
//! is [`crate::private_file`]'s, which knows nothing of the inventory;
//! this module adds the content and the inventory's own errors. A writer
//! waits at most [`LOCK_WAIT`] for a busy lock, then fails with
//! [`Error::InventoryLocked`]. Readers take no lock.
//!
//! # Example
//!
//! ```
//! use apvm_sites::inventory::io;
//! use apvm_sites::{Inventory, Server};
//!
//! # fn main() -> apvm_sites::Result<()> {
//! # let dir = std::env::temp_dir().join(format!("apvm-sites-io-doc-{}", std::process::id()));
//! # std::fs::remove_dir_all(&dir).ok(); // a leftover of a run with this pid
//! let path = dir.join("inventory.json");
//! assert_eq!(io::load(&path)?, Inventory::new()); // missing = empty
//!
//! io::update(&path, |inventory| inventory.add_server(Server::new("eu-1", "203.0.113.10")))?;
//! assert!(io::load(&path)?.server("eu-1").is_some());
//! # std::fs::remove_dir_all(&dir).ok();
//! # Ok(())
//! # }
//! ```

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::Inventory;
use crate::error::{Code, Error, Result};
use crate::private_file::{self, Contexts, FileError, FileLock};
use crate::problem::Problem;

pub use crate::private_file::{FileKind, LOCK_WAIT};

// What only the tests still name (they reach it through `super::*`).
#[cfg(all(test, unix))]
use {
    crate::private_file::{KEPT_CHANGING, Opener},
    std::fs::OpenOptions,
};
#[cfg(test)]
use {
    crate::private_file::{LOCK_SUFFIX, portable_name, sibling},
    std::ffi::OsStr,
    std::fs,
    std::sync::atomic::{AtomicU64, Ordering},
    std::time::Instant,
};

/// The environment variable that points front ends at another inventory
/// file (tests, CI, a second set of servers). See [`env_override`].
pub const INVENTORY_ENV: &str = "APVM_INVENTORY";

/// The largest inventory file [`load`] reads. Inventories are a few
/// kilobytes; the cap keeps a wrong path from exhausting memory.
pub const MAX_INVENTORY_BYTES: u64 = 16 * 1024 * 1024;

/// Context of errors about a path that names no usable file.
const PATH_CONTEXT: &str = "invalid inventory path";

/// Context of errors reading the inventory.
const READ_CONTEXT: &str = "cannot read the inventory";

/// The context of an [`Error::InventoryIo`] from a forced [`save`] that
/// cannot read the file it would replace: it must, to make sure no newer
/// apvm wrote it, so it refuses. Front ends match it to add their remedy
/// (make the file readable, or move it aside).
pub const VERSION_CHECK_CONTEXT: &str =
    "cannot check the format version (before a forced save) of the inventory";

/// Context of errors writing the inventory.
const WRITE_CONTEXT: &str = "cannot write the inventory";

/// Context of errors opening or creating the lock file.
const LOCK_OPEN_CONTEXT: &str = "cannot open the inventory lock file";

/// Context of errors taking the lock.
const LOCK_CONTEXT: &str = "cannot lock the inventory with";

/// Context of errors creating the inventory's directory.
const DIR_CONTEXT: &str = "cannot create the inventory directory";

/// What the inventory's file errors say was being done.
const CONTEXTS: Contexts = Contexts {
    path: PATH_CONTEXT,
    dir: DIR_CONTEXT,
    read: READ_CONTEXT,
    write: WRITE_CONTEXT,
    open_lock: LOCK_OPEN_CONTEXT,
    lock: LOCK_CONTEXT,
};

/// The inventory's error for a failure of its file, field by field. Not a
/// public `From`: with one, a plain `?` would turn the error of any other
/// private file into an inventory error.
fn inventory_error(error: FileError) -> Error {
    match error {
        FileError::NotAFile { path, found } => Error::InventoryNotAFile { path, found },
        FileError::Busy { path, waited } => Error::InventoryLocked { path, waited },
        FileError::Io {
            context,
            path,
            source,
        } => Error::InventoryIo {
            context,
            path,
            source,
        },
    }
}

/// What the inventory file held when it was read or written: the SHA-256 of
/// its exact bytes, or that it was missing. Opaque: it is only compared, by
/// [`save_if_unchanged`].
///
/// It comes from [`load_tracked`] or [`save_if_unchanged`], or is
/// [`Fingerprint::missing`] for a caller that expects no file yet. Byte
/// for byte equal content has the same fingerprint, so a rewrite that
/// changed nothing is not a conflict.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint(Option<[u8; 32]>);

impl Fingerprint {
    /// The fingerprint of a missing file: a save expecting it creates the
    /// file, and is refused when one appeared in the meantime.
    pub const fn missing() -> Self {
        Self(None)
    }

    /// Whether this is the fingerprint of a missing file.
    pub const fn is_missing(&self) -> bool {
        self.0.is_none()
    }

    /// The fingerprint of a file holding `bytes` (`None`: missing).
    fn of(bytes: Option<&[u8]>) -> Self {
        Self(bytes.map(|bytes| Sha256::digest(bytes).into()))
    }
}

impl std::fmt::Debug for Fingerprint {
    /// `Fingerprint(missing)` or `Fingerprint(sha256:<lowercase hex>)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Some(digest) = &self.0 else {
            return f.write_str("Fingerprint(missing)");
        };
        f.write_str("Fingerprint(sha256:")?;
        for byte in digest {
            write!(f, "{byte:02x}")?;
        }
        f.write_str(")")
    }
}

/// The inventory path from [`INVENTORY_ENV`] (`APVM_INVENTORY`), when it is
/// set and not empty. Front ends use it in place of their default location
/// (plan §8.1), like apvm-core's `config_io::cache_dir_env_override`.
///
/// An unset **or empty** variable yields `None`: an accidental
/// `APVM_INVENTORY=` must not silently move the inventory to the current
/// directory. The path is returned as given (a relative one is relative to
/// the current directory).
pub fn env_override() -> Option<PathBuf> {
    non_empty_path(std::env::var_os(INVENTORY_ENV))
}

/// Pure core of [`env_override`]: `value` as a path, unless unset or empty.
fn non_empty_path(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Load the inventory file. A missing file (or a missing directory above
/// it) is an empty inventory; nothing is created. Takes no lock (see the
/// module docs).
///
/// # Arguments
///
/// * `path` - The inventory file
///
/// # Errors
///
/// - [`Error::InventoryNotAFile`]: the path is a symbolic link (even a
///   dangling one), a directory or a special file.
/// - [`Error::InventoryIo`]: it cannot be read, or the path names no file
///   (empty, `/`, `..`, or ending with a separator or `/.`).
/// - [`Error::InventoryFile`]: its content is refused, wrapping the error of
///   [`Inventory::from_json`]; content that is not UTF-8 or is larger than
///   [`MAX_INVENTORY_BYTES`] is [`Error::InventoryInvalid`] there.
pub fn load(path: &Path) -> Result<Inventory> {
    parse_file(read_file(path)?.as_deref(), path)
}

/// [`load`], also returning the [`Fingerprint`] of what was read, for a
/// later [`save_if_unchanged`]. Both come from one read, so the fingerprint
/// is exactly that of the returned inventory's bytes (or "missing" when the
/// file is, and the inventory is empty).
///
/// # Arguments
///
/// * `path` - The inventory file
///
/// # Errors
///
/// Those of [`load`].
///
/// # Example
///
/// ```
/// use apvm_sites::Server;
/// use apvm_sites::inventory::io;
///
/// # fn main() -> apvm_sites::Result<()> {
/// # let dir = std::env::temp_dir().join(format!("apvm-sites-io-tracked-doc-{}", std::process::id()));
/// # std::fs::remove_dir_all(&dir).ok(); // a leftover of a run with this pid
/// let path = dir.join("inventory.json");
/// let (mut inventory, loaded) = io::load_tracked(&path)?;
/// inventory.add_server(Server::new("eu-1", "203.0.113.10"))?;
/// // Written only if the file still holds what was loaded (here: nothing).
/// let saved = io::save_if_unchanged(&path, &inventory, &loaded)?;
/// inventory.add_server(Server::new("us-1", "203.0.113.20"))?;
/// io::save_if_unchanged(&path, &inventory, &saved)?; // saves chain
///
/// // A save from the stale fingerprint would lose `us-1`: it is refused.
/// let err = io::save_if_unchanged(&path, &inventory, &loaded).unwrap_err();
/// assert_eq!(err.code(), apvm_sites::Code::InventoryChanged);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok(())
/// # }
/// ```
pub fn load_tracked(path: &Path) -> Result<(Inventory, Fingerprint)> {
    let bytes = read_file(path)?;
    let inventory = parse_file(bytes.as_deref(), path)?;
    Ok((inventory, Fingerprint::of(bytes.as_deref())))
}

/// Read the inventory file's bytes, without a lock.
///
/// # Returns
///
/// `None` when the file (or a directory above it) is missing.
///
/// # Errors
///
/// [`Error::InventoryNotAFile`], or [`Error::InventoryIo`] (also when the
/// path names no file), or [`Error::InventoryFile`] for a file over
/// [`MAX_INVENTORY_BYTES`].
fn read_file(path: &Path) -> Result<Option<Vec<u8>>> {
    private_file::open(path, &CONTEXTS)
        .map_err(inventory_error)?
        .map(|file| read_capped(file, path))
        .transpose()
}

/// The inventory in the file's `bytes` (`None`: missing, so empty).
///
/// # Errors
///
/// [`Error::InventoryFile`] wrapping the error of [`parse`].
fn parse_file(bytes: Option<&[u8]>, path: &Path) -> Result<Inventory> {
    let Some(bytes) = bytes else {
        return Ok(Inventory::new());
    };
    parse(bytes).map_err(|source| Error::InventoryFile {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

/// Save the inventory, replacing the file atomically under the lock.
/// Missing directories above it are created (`0700` on Unix).
///
/// Replaces the whole document, whatever the file holds now (a damaged
/// file included: restoring a backup), except an inventory with a newer
/// format version, readable here or not: that one is never replaced (as
/// [`update`] never replaces it); move it aside first to restore a backup
/// over it. The file is read first, under the lock, to check that version
/// (see `refuse_newer` for how it is read), so a file that cannot be read
/// is refused too. To change what is on disk, prefer
/// [`update`]; to save an inventory kept in memory, [`save_if_unchanged`].
/// Neither can lose another process's edit.
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `inventory` - What to save
///
/// # Returns
///
/// The [`Fingerprint`] of the file just written: a forced save hands it to
/// the next [`save_if_unchanged`]. (Loading the file again for it could
/// pair this inventory with another process's later edit, and lose it.)
///
/// # Errors
///
/// - [`Error::InventoryReadOnly`]: the inventory has a newer format version
///   (nothing is touched), or the file holds a valid inventory with a
///   newer one (checked under the lock; nothing is written).
/// - [`Error::InventoryFile`] wrapping [`Error::InventoryUnsupported`]: the
///   file holds a newer inventory this build cannot read (checked under the
///   lock; nothing is written). A damaged file is replaced.
/// - [`Error::InventoryIo`] with the context [`VERSION_CHECK_CONTEXT`]: the
///   file cannot be read to check its version (e.g. no read permission;
///   nothing is written).
/// - [`Error::InventoryFile`] wrapping [`Error::InventoryInvalid`]: the
///   document is larger than [`MAX_INVENTORY_BYTES`], so [`load`] would
///   refuse it (nothing is touched).
/// - [`Error::InventoryNotAFile`]: the path or the lock file is a symbolic
///   link, a directory or a special file (seen before the lock is taken,
///   nothing is created).
/// - [`Error::InventoryLocked`]: another process held the lock for
///   [`LOCK_WAIT`] (nothing is written; the lock file and missing
///   directories are created).
/// - [`Error::InventoryIo`]: a directory, the lock or the file cannot be
///   created, taken or written, or the path names no file. The previous
///   file is left whole.
pub fn save(path: &Path, inventory: &Inventory) -> Result<Fingerprint> {
    save_within(path, inventory, LOCK_WAIT)
}

/// [`save`], waiting at most `wait` for the lock.
///
/// # Errors
///
/// Those of [`save`].
fn save_within(path: &Path, inventory: &Inventory, wait: Duration) -> Result<Fingerprint> {
    let text = inventory.to_json()?;
    check_size(text.len(), path)?;
    check_target(path)?;
    let _lock = InventoryLock::acquire(path, wait)?;
    refuse_newer(path)?;
    write_atomic(path, &text)
}

/// Refuse to replace a file holding an inventory with a newer format
/// version, whether this build reads it (read-only) or not: writing over
/// it would drop what the newer version means. The codes are those
/// [`update`] gives for the same file. A missing file, or one that is
/// damaged (not an inventory, invalid, empty, over
/// [`MAX_INVENTORY_BYTES`]) or has this build's version or an older one,
/// may be replaced: that is what a forced save is for (restoring a
/// backup). To restore one over a newer file, move that file aside first.
///
/// The version is the JSON object's `version` read as a whole number of
/// at most `u32::MAX` (with duplicate keys, the last one, as serde_json
/// reads them). Any other value (`"2"`, `2.0`, `-2`, larger) makes no
/// newer version, and the document, which then fails to parse, is
/// damaged. A file that cannot be read at all is refused: it might be a
/// newer inventory.
///
/// # Errors
///
/// [`Error::InventoryReadOnly`] (a newer inventory this build reads);
/// [`Error::InventoryFile`] wrapping [`Error::InventoryUnsupported`] (one
/// it cannot read); [`Error::InventoryIo`] with [`VERSION_CHECK_CONTEXT`]
/// when the file cannot be read; [`Error::InventoryNotAFile`].
fn refuse_newer(path: &Path) -> Result<()> {
    let bytes = match read_file(path) {
        Ok(Some(bytes)) => bytes,
        // Missing, or over the size cap (`read_file`'s only content error).
        Ok(None) | Err(Error::InventoryFile { .. }) => return Ok(()),
        Err(Error::InventoryIo {
            context: READ_CONTEXT,
            path,
            source,
        }) => {
            return Err(Error::InventoryIo {
                context: VERSION_CHECK_CONTEXT,
                path,
                source,
            });
        }
        Err(err) => return Err(err),
    };
    match parse_file(Some(&bytes), path) {
        Ok(current) => current.ensure_writable(),
        Err(err) if err.code() == Code::InventoryUnsupported => Err(err),
        // Damaged: replaceable.
        Err(_) => Ok(()),
    }
}

/// Save an inventory loaded earlier, only if the file still holds what it
/// was loaded from: under the lock, the file is read again and must match
/// `expected` (byte for byte, or still be missing), then it is replaced as
/// by [`save`]. Otherwise nothing is written: another process saved,
/// deleted or created the file in between, and overwriting it would lose
/// that change. The caller then loads again, reapplies its edits and saves.
///
/// The file is first compared without the lock: a mismatch then is
/// final (every writer replaces the file in one rename), so the common
/// refusal creates neither the lock file nor a deleted directory. Only a
/// change that lands between that look and the lock leaves them behind.
///
/// A file rewritten with the same bytes still matches. Writers that bypass
/// the lock (a text editor) can still race with the save.
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `inventory` - What to save
/// * `expected` - What the file must hold: the [`Fingerprint`] from
///   [`load_tracked`] or from the previous save, or
///   [`Fingerprint::missing`]
///
/// # Returns
///
/// The fingerprint of the file just written, for the next save.
///
/// # Errors
///
/// - [`Error::InventoryChanged`]: the file does not match `expected`; a
///   file over [`MAX_INVENTORY_BYTES`] never does (nothing is written).
/// - [`Error::InventoryReadOnly`]: `inventory` has a newer format version
///   (nothing is touched), or the file it replaces has (nothing is
///   written).
/// - The other errors of [`save`] and of [`load`] (reading the file again).
pub fn save_if_unchanged(
    path: &Path,
    inventory: &Inventory,
    expected: &Fingerprint,
) -> Result<Fingerprint> {
    save_if_unchanged_within(path, inventory, expected, LOCK_WAIT)
}

/// [`save_if_unchanged`], waiting at most `wait` for the lock.
///
/// # Errors
///
/// Those of [`save_if_unchanged`].
fn save_if_unchanged_within(
    path: &Path,
    inventory: &Inventory,
    expected: &Fingerprint,
    wait: Duration,
) -> Result<Fingerprint> {
    let text = inventory.to_json()?;
    check_size(text.len(), path)?;
    read_unchanged(path, expected)?;
    let _lock = InventoryLock::acquire(path, wait)?;
    let current = read_unchanged(path, expected)?;
    // As in `update`: a caller may have replaced a newer inventory it
    // loaded with an older-format one, which must not overwrite it.
    parse_file(current.as_deref(), path)?.ensure_writable()?;
    write_atomic(path, &text)
}

/// Read the inventory file, which must match `expected`.
///
/// # Returns
///
/// Its bytes (`None`: missing).
///
/// # Errors
///
/// [`Error::InventoryChanged`] when it does not match, a file over
/// [`MAX_INVENTORY_BYTES`] included: `expected` comes from bytes within
/// the cap, so it cannot. Otherwise the errors of [`read_file`].
fn read_unchanged(path: &Path, expected: &Fingerprint) -> Result<Option<Vec<u8>>> {
    let changed = || Error::InventoryChanged {
        path: path.to_path_buf(),
    };
    let current = match read_file(path) {
        Ok(current) => current,
        // `read_file`'s only content error: the size cap.
        Err(Error::InventoryFile { .. }) => return Err(changed()),
        Err(err) => return Err(err),
    };
    if Fingerprint::of(current.as_deref()) != *expected {
        return Err(changed());
    }
    Ok(current)
}

/// Change the inventory file: load it, apply `change` and save the result,
/// all under the lock, so concurrent updates from threads or processes all
/// land. The file is written only when `change` succeeds and changed
/// something (a missing file stays missing after a no-op).
///
/// Keep `change` quick: other writers wait for it. It must not write the
/// same path ([`save`], [`save_if_unchanged`], [`update`],
/// [`update_tracked`]): that waits for the lock it holds, and fails with
/// [`Error::InventoryLocked`].
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `change` - Edits the loaded inventory; its error aborts the update
///
/// # Returns
///
/// What `change` returned.
///
/// # Errors
///
/// `change`'s error (nothing is written); [`Error::InventoryReadOnly`]
/// when the file has a newer format version and `change` changed it, even
/// by replacing the whole inventory; [`Error::InventoryLocked`] when
/// another process held the lock for [`LOCK_WAIT`] (`change` never runs);
/// [`Error::InventoryNotAFile`] and a path that names no file are refused
/// before the lock is taken (nothing is created); otherwise the errors of
/// [`load`] and [`save`], converted into `E`. Except for those refusals,
/// the lock file and missing directories exist afterwards, even when
/// nothing was written.
///
/// # Example
///
/// ```no_run
/// use apvm_sites::inventory::io;
/// use apvm_sites::{Server, ServerRemoval};
/// # use std::path::Path;
///
/// # fn main() -> apvm_sites::Result<()> {
/// let path = Path::new("/home/me/.apvm/inventory.json");
/// let removal: ServerRemoval = io::update(path, |inventory| inventory.remove_server("eu-1", true))?;
/// println!("removed {} site(s)", removal.sites.len());
/// # Ok(())
/// # }
/// ```
pub fn update<T, E>(
    path: &Path,
    change: impl FnOnce(&mut Inventory) -> std::result::Result<T, E>,
) -> std::result::Result<T, E>
where
    E: From<Error>,
{
    update_within(path, |inventory, _| change(inventory), LOCK_WAIT).map(|updated| updated.value)
}

/// What [`update_tracked`] returns: the change's result, and the inventory
/// the file holds afterwards with its [`Fingerprint`], ready for a later
/// [`save_if_unchanged`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackedUpdate<T> {
    /// What the change returned.
    pub value: T,
    /// The inventory in the file after the update.
    pub inventory: Inventory,
    /// The fingerprint of the file after the update: of the bytes written,
    /// or, when nothing changed, of those read (or "missing").
    pub fingerprint: Fingerprint,
}

/// [`update`], also returning the inventory the file holds afterwards and
/// its [`Fingerprint`], all from inside the lock: for callers that keep the
/// inventory in memory and save it later with [`save_if_unchanged`].
/// (Loading again after [`update`] could see another process's later edit:
/// fine when the loaded inventory and fingerprint are kept together.)
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `change` - Edits the loaded inventory; its error aborts the update
///
/// # Errors
///
/// Those of [`update`].
pub fn update_tracked<T, E>(
    path: &Path,
    change: impl FnOnce(&mut Inventory) -> std::result::Result<T, E>,
) -> std::result::Result<TrackedUpdate<T>, E>
where
    E: From<Error>,
{
    update_within(path, |inventory, _| change(inventory), LOCK_WAIT)
}

/// [`update_tracked`] whose `change` also receives the [`Fingerprint`] of
/// the bytes the inventory was loaded from (under the lock, so no apvm
/// writer changes them while `change` runs). A caller that hands the
/// loaded copy to code that may keep it (the Node bindings give it to a
/// JS callback, which can stash the object) tracks that copy with this
/// fingerprint, without reading the file again.
///
/// # Arguments
///
/// * `path` - The inventory file
/// * `change` - Edits the loaded inventory, given the fingerprint of what
///   it was loaded from; its error aborts the update
///
/// # Errors
///
/// Those of [`update`].
///
/// # Example
///
/// ```
/// use apvm_sites::Server;
/// use apvm_sites::inventory::io;
///
/// # fn main() -> apvm_sites::Result<()> {
/// # let dir = std::env::temp_dir().join(format!("apvm-sites-io-with-doc-{}", std::process::id()));
/// # std::fs::remove_dir_all(&dir).ok(); // a leftover of a run with this pid
/// let path = dir.join("inventory.json");
/// let updated = io::update_tracked_with(&path, |inventory, loaded| {
///     assert!(loaded.is_missing()); // no file yet
///     inventory.add_server(Server::new("eu-1", "203.0.113.10"))
/// })?;
/// assert!(!updated.fingerprint.is_missing()); // what was written
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok(())
/// # }
/// ```
pub fn update_tracked_with<T, E>(
    path: &Path,
    change: impl FnOnce(&mut Inventory, &Fingerprint) -> std::result::Result<T, E>,
) -> std::result::Result<TrackedUpdate<T>, E>
where
    E: From<Error>,
{
    update_within(path, change, LOCK_WAIT)
}

/// [`update_tracked_with`], waiting at most `wait` for the lock.
///
/// # Errors
///
/// Those of [`update`].
fn update_within<T, E>(
    path: &Path,
    change: impl FnOnce(&mut Inventory, &Fingerprint) -> std::result::Result<T, E>,
    wait: Duration,
) -> std::result::Result<TrackedUpdate<T>, E>
where
    E: From<Error>,
{
    check_target(path)?;
    let _lock = InventoryLock::acquire(path, wait)?;
    let bytes = read_file(path)?;
    let original = parse_file(bytes.as_deref(), path)?;
    let loaded = Fingerprint::of(bytes.as_deref());
    let mut inventory = original.clone();
    let value = change(&mut inventory, &loaded)?;
    let fingerprint = if inventory == original {
        loaded
    } else {
        write_changed(path, &original, &inventory)?
    };
    Ok(TrackedUpdate {
        value,
        inventory,
        fingerprint,
    })
}

/// Write an update's result over the `original` it was loaded from; the
/// caller holds the lock.
///
/// # Returns
///
/// The fingerprint of what was written.
///
/// # Errors
///
/// [`Error::InventoryReadOnly`] when `original` is: the edit methods refuse
/// a read-only inventory, but a change may replace it whole
/// (`*inventory = …`), which must not overwrite a newer document with an
/// older format. Otherwise the errors of [`save`].
fn write_changed(path: &Path, original: &Inventory, inventory: &Inventory) -> Result<Fingerprint> {
    original.ensure_writable()?;
    let text = inventory.to_json()?;
    check_size(text.len(), path)?;
    write_atomic(path, &text)
}

/// Read at most [`MAX_INVENTORY_BYTES`] of the inventory.
///
/// # Errors
///
/// [`Error::InventoryIo`] when reading fails; [`Error::InventoryFile`]
/// wrapping [`Error::InventoryInvalid`] when the file is larger.
fn read_capped(file: File, path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_INVENTORY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| io_error(READ_CONTEXT, path, source))?;
    check_size(bytes.len(), path)?;
    Ok(bytes)
}

/// Refuse a document of `len` bytes larger than [`MAX_INVENTORY_BYTES`]:
/// [`load`] would not read it, and [`save`] must never write what `load`
/// refuses.
///
/// # Errors
///
/// [`Error::InventoryFile`] wrapping [`Error::InventoryInvalid`].
fn check_size(len: usize, path: &Path) -> Result<()> {
    if u64::try_from(len).map_or(true, |len| len > MAX_INVENTORY_BYTES) {
        let limit = MAX_INVENTORY_BYTES / (1024 * 1024);
        return Err(Error::InventoryFile {
            path: path.to_path_buf(),
            source: Box::new(content_error(format!(
                "the file is larger than {limit} MiB"
            ))),
        });
    }
    Ok(())
}

/// Parse the file's bytes as an inventory document.
///
/// # Errors
///
/// [`Error::InventoryInvalid`] when they are not UTF-8; otherwise the
/// errors of [`Inventory::from_json`].
fn parse(bytes: &[u8]) -> Result<Inventory> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        content_error(format!(
            "not UTF-8 text (invalid byte at offset {})",
            err.valid_up_to()
        ))
    })?;
    Inventory::from_json(text)
}

/// [`Error::InventoryInvalid`] for a problem with the file as a whole.
fn content_error(message: String) -> Error {
    Error::InventoryInvalid {
        problems: vec![Problem::new("", message)],
    }
}

/// The inventory's exclusive lock, released on drop.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
struct InventoryLock {
    /// The lock on the inventory's lock file, held until dropped.
    _lock: FileLock,
}

impl InventoryLock {
    /// [`FileLock::acquire`] for the inventory at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::InventoryNotAFile`] (the lock file),
    /// [`Error::InventoryLocked`] or [`Error::InventoryIo`].
    fn acquire(path: &Path, wait: Duration) -> Result<Self> {
        let lock = FileLock::acquire(path, wait, &CONTEXTS).map_err(inventory_error)?;
        Ok(Self { _lock: lock })
    }
}

/// [`private_file::open_existing`] with the inventory's errors, for the
/// tests that change the path while it is opened.
///
/// # Errors
///
/// [`Error::InventoryNotAFile`] or [`Error::InventoryIo`].
#[cfg(all(test, unix))]
fn open_existing(path: &Path, context: &'static str, open: Opener<'_>) -> Result<Option<File>> {
    private_file::open_existing(path, context, open).map_err(inventory_error)
}

/// Write `text` to `path` atomically (see [`replace_file`]).
///
/// # Returns
///
/// The [`Fingerprint`] of the file written.
///
/// # Errors
///
/// As [`replace_file`].
fn write_atomic(path: &Path, text: &str) -> Result<Fingerprint> {
    replace_file(path, |file| file.write_all(text.as_bytes()))?;
    Ok(Fingerprint::of(Some(text.as_bytes())))
}

/// [`private_file::replace`] for the inventory; the caller holds the lock.
///
/// # Errors
///
/// [`Error::InventoryNotAFile`] or [`Error::InventoryIo`]; `path` is left
/// as it was.
fn replace_file(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<()> {
    private_file::replace(path, &CONTEXTS, write).map_err(inventory_error)
}

/// [`private_file::check_target`] for the inventory: refuses, before the
/// lock is taken, a write target no write can use.
///
/// # Errors
///
/// [`Error::InventoryIo`] (the path names no file);
/// [`Error::InventoryNotAFile`].
fn check_target(path: &Path) -> Result<()> {
    private_file::check_target(path, &CONTEXTS).map_err(inventory_error)
}

/// Refuse a path that names no file, as [`load`], [`save`] and [`update`]
/// do: an empty one, `/`, `..`, or one ending with a separator, `/.` or
/// `/..`; and a file name ending with `.` or a space (Windows would drop
/// it when opening the file, but not from the lock file's name). Takes no
/// lock and touches nothing.
///
/// For front ends that change a path before passing it on: making a path
/// absolute (`std::path::absolute`) drops a trailing `.` (and on Windows
/// resolves `..`), so `dir/x/.` would become `dir/x`, a file. Check the
/// path as the user gave it first, so every front end refuses it alike.
///
/// # Arguments
///
/// * `path` - The inventory path as given
///
/// # Errors
///
/// [`Error::InventoryIo`] (invalid input) carrying `path`.
///
/// # Example
///
/// ```
/// use std::path::Path;
/// use apvm_sites::inventory::io;
///
/// assert!(io::check_path(Path::new("dir/inventory.json")).is_ok());
/// assert!(io::check_path(Path::new("dir/inventory.json/.")).is_err());
/// assert!(io::check_path(Path::new("dir/..")).is_err());
/// ```
pub fn check_path(path: &Path) -> Result<()> {
    private_file::check_path(path, &CONTEXTS).map_err(inventory_error)
}

/// [`Error::InventoryIo`] with its context and path.
fn io_error(context: &'static str, path: &Path, source: io::Error) -> Error {
    Error::InventoryIo {
        context,
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests;

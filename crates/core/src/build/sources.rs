//! The sources of a build as a tar, for a container that shares no folder
//! with this machine.
//!
//! What gets the tar runs scripts that may be hostile, so it holds only the
//! work tree and the commit it was made from:
//!
//! - `<checkout's name>/…`: the work tree as it is on the disk, uncommitted
//!   changes included. Links are stored as links and never followed
//!   ([`folder`]). Everything named `.git` is left out, at any depth.
//! - `<checkout's name>/.git`: a new repository with that one commit
//!   ([`short_git`]).
//! - Owner 0 without a name, mode 0755 or 0644, no extended attributes. Times
//!   are kept: plugins use those of their files, and a zip holds them.
//!
//! Entries are in the order of their names' bytes, a folder before its
//! content.

mod folder;
mod short_git;

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek};
use std::path::{Path, PathBuf};

use folder::{Entry, Folder, Kind};
use short_git::CommittedModes;
use tar::{EntryType, Header};

use crate::error::{Error, Result};

/// The mode of folders and of files that can be run.
const EXECUTABLE: u32 = 0o755;

/// The mode of all other files.
const PLAIN: u32 = 0o644;

/// The longest link target that is taken from a file's content: longer ones
/// are no path on Linux (`PATH_MAX` with its NUL).
const LONGEST_TARGET: u64 = 4095;

/// What failed, for errors that name a path.
const FAILED: &str = "Failed to pack";

/// Pack the checkout at `checkout` as a tar (see the module docs).
///
/// Reads and writes files in the caller's task, as everything in a build's
/// workspace does: a thread of its own would outlive a stopped build. Between
/// two files the build can be stopped.
///
/// # Arguments
///
/// * `checkout` - A git work tree's root, with a commit checked out. Its
///   folder name becomes the tar's top folder
/// * `extra` - A folder whose content is added beside that top folder. It is
///   packed whole, `.git` too
/// * `workspace` - The build's private folder, for temporary files; on the same
///   file system as the checkout's git folder, or git cannot move the packed
///   objects there (`Invalid cross-device link`). A build has both in one place
///
/// # Returns
///
/// The tar, ready to be read from its start. Only this process can open it, and
/// it is gone once it is closed. On Windows its name stays in `workspace` until
/// then, so close it before that folder is removed.
///
/// # Errors
///
/// [`Error::RepositoryNotFound`] / [`Error::Git`] when `checkout` is no work
/// tree with a commit, or lacks objects of it; [`Error::Io`], naming the path,
/// for what cannot be read, changes meanwhile, or is neither file, folder nor
/// link. Also for folders nested deeper than this process may open files
/// (`ulimit -n`, often 1024), as each one on the way is held open.
pub(crate) async fn pack(checkout: &Path, extra: Option<&Path>, workspace: &Path) -> Result<File> {
    let top = PathBuf::from(checkout.file_name().ok_or_else(|| {
        let checkout = apvm_sites::printable(&checkout.to_string_lossy());
        Error::Build(format!("cannot pack '{checkout}': it has no folder name"))
    })?);
    // First, as it refuses a folder without a `.git`: any other question git
    // would answer about a repository around it, or with an error of its own.
    let git = short_git::create(checkout, workspace).await?;
    let modes = CommittedModes::of(checkout).await?;

    let mut tar = SourceTar::create_in(workspace)?;
    let work_tree = Tree {
        root: checkout,
        at: &top,
        modes: &modes,
        without_git: true,
    };
    tar.add(&work_tree).await?;
    let as_on_disk = CommittedModes::default();
    let rest = [
        (Some(git.path()), top.join(".git")),
        (extra, PathBuf::new()),
    ];
    for (root, at) in &rest {
        let Some(root) = root else { continue };
        let tree = Tree {
            root,
            at,
            modes: &as_on_disk,
            without_git: false,
        };
        tar.add(&tree).await?;
    }
    Ok(tar.finish()?)
}

/// A folder to put into the tar.
struct Tree<'a> {
    /// The folder on the disk.
    root: &'a Path,
    /// Its path in the tar; empty: only its content, at the top.
    at: &'a Path,
    /// What git knows better than the disk.
    modes: &'a CommittedModes,
    /// Leave out what is named `.git`.
    without_git: bool,
}

/// A folder whose entries are being added.
struct Level {
    /// The folder, held open.
    folder: Folder,
    /// Its path in the tar.
    at: PathBuf,
    /// The names not yet added.
    names: std::vec::IntoIter<std::ffi::OsString>,
}

impl Level {
    /// Start on `folder`, which is `at` in the tar.
    ///
    /// # Errors
    ///
    /// When its names cannot be read.
    fn new(folder: Folder, at: PathBuf) -> io::Result<Self> {
        let names = folder.names()?.into_iter();
        Ok(Self { folder, at, names })
    }
}

/// The tar being written.
struct SourceTar {
    /// Writes into a file that is gone once it is closed.
    tar: tar::Builder<BufWriter<File>>,
}

impl SourceTar {
    /// An empty tar in a new file in `workspace`, which only this process can
    /// open.
    ///
    /// # Errors
    ///
    /// When the file cannot be made.
    fn create_in(workspace: &Path) -> io::Result<Self> {
        let file = tempfile::tempfile_in(workspace)
            .map_err(|error| super::fs::naming(FAILED, workspace, &error))?;
        Ok(Self {
            tar: tar::Builder::new(BufWriter::new(file)),
        })
    }

    /// Write the tar's end.
    ///
    /// # Returns
    ///
    /// The file, at its start.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    fn finish(self) -> io::Result<File> {
        let mut file = self.tar.into_inner()?.into_inner()?;
        file.rewind()?;
        Ok(file)
    }

    /// Add all of `tree`, a folder before its content. The folders on the way
    /// are held open, so none can be exchanged for a link meanwhile.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], naming the path, as [`pack`].
    async fn add(&mut self, tree: &Tree<'_>) -> Result<()> {
        let failed = |at: &Path, error: io::Error| {
            let path = tree.root.join(at.strip_prefix(tree.at).unwrap_or(at));
            super::fs::naming(FAILED, &path, &error)
        };
        let root = Folder::open(tree.root).map_err(|error| failed(tree.at, error))?;
        if !tree.at.as_os_str().is_empty() {
            let modified = root.modified().map_err(|error| failed(tree.at, error))?;
            self.add_folder(tree.at, modified)?;
        }
        let root = Level::new(root, tree.at.to_path_buf());
        let mut open = vec![root.map_err(|error| failed(tree.at, error))?];
        while let Some(level) = open.last_mut() {
            let Some(name) = level.names.next() else {
                open.pop();
                continue;
            };
            if tree.without_git && is_git_metadata(&name) {
                continue;
            }
            let at = level.at.join(&name);
            let entry = level.folder.entry(&name);
            let inner = entry
                .and_then(|entry| self.add_entry(tree, &at, entry))
                .map_err(|error| failed(&at, error))?;
            open.extend(inner);
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    /// Add `entry` of `tree` as `at`.
    ///
    /// # Returns
    ///
    /// For a folder, whose own entry is added: the level with its content,
    /// still to be added.
    ///
    /// # Errors
    ///
    /// When it cannot be read or written.
    fn add_entry(&mut self, tree: &Tree<'_>, at: &Path, entry: Entry) -> io::Result<Option<Level>> {
        let modified = entry.modified;
        match entry.kind {
            Kind::Folder(folder) => {
                self.add_folder(at, modified)?;
                return Level::new(folder, at.to_path_buf()).map(Some);
            }
            Kind::Link(target) => self.add_link(at, &target, modified)?,
            Kind::File(mut file) => {
                let size = file.metadata()?.len();
                let key = at.strip_prefix(tree.at).unwrap_or(at);
                if tree.modes.is_link(key)
                    && size <= LONGEST_TARGET
                    && let Some(target) = link_target(&mut file)?
                {
                    self.add_link(at, &target, modified)?;
                    return Ok(None);
                }
                let executable = match tree.modes.is_executable(key) {
                    Some(committed) => committed,
                    None => folder::is_executable(&file)?,
                };
                let mode = if executable { EXECUTABLE } else { PLAIN };
                self.add_file(at, file, size, mode, modified)?;
            }
        }
        Ok(None)
    }

    /// Add the folder `at`, without its content.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    fn add_folder(&mut self, at: &Path, modified: u64) -> io::Result<()> {
        let mut header = header(EntryType::Directory, EXECUTABLE, modified);
        self.tar.append_data(&mut header, at, io::empty())
    }

    /// Add the link `at` that leads to `target`, byte by byte as it is.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    fn add_link(&mut self, at: &Path, target: &[u8], modified: u64) -> io::Result<()> {
        // `Builder::append_link` would tidy the target up (`a//b`), and git
        // would then see a change.
        let mut header = header(EntryType::Symlink, 0o777, modified);
        let field = header.as_old().linkname.len();
        if target.len() > field {
            let mut long = tar_extension(EntryType::GNULongLink, target.len())?;
            long.set_cksum();
            self.tar.append(&long, target.chain(&b"\0"[..]))?;
        }
        header.set_link_name_literal(&target[..target.len().min(field)])?;
        self.tar.append_data(&mut header, at, io::empty())
    }

    /// Add the file `at` with `size` bytes from `content`.
    ///
    /// # Errors
    ///
    /// When it cannot be read or written, or `content` is not `size` bytes
    /// long. The tar is broken then.
    fn add_file(
        &mut self,
        at: &Path,
        content: impl Read,
        size: u64,
        mode: u32,
        modified: u64,
    ) -> io::Result<()> {
        let mut header = header(EntryType::Regular, mode, modified);
        header.set_size(size);
        // One byte more than expected tells a file that grew.
        let most = size.saturating_add(1);
        let mut content = content.take(most);
        self.tar.append_data(&mut header, at, &mut content)?;
        if most - content.limit() != size {
            return Err(io::Error::other("its size changed while it was read"));
        }
        Ok(())
    }
}

/// The header of an entry that tells nothing about this machine but the time.
///
/// # Arguments
///
/// * `kind` - What the entry is
/// * `mode` - Its permissions
/// * `modified` - Its time, in seconds since 1970
fn header(kind: EntryType, mode: u32, modified: u64) -> Header {
    let mut header = Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(modified);
    header.set_size(0);
    header
}

/// The header of GNU tar's extra entry for a name of `length` bytes that does
/// not fit into the header of the entry after it. The name and a NUL follow.
///
/// # Errors
///
/// Never for the constant name in it.
fn tar_extension(kind: EntryType, length: usize) -> io::Result<Header> {
    let mut header = header(kind, PLAIN, 0);
    header.set_path("././@LongLink")?;
    header.set_size(length as u64 + 1);
    Ok(header)
}

/// Whether `name` is git's own folder (or file, in a linked work tree or a
/// submodule), in any case: some file systems do not tell them apart.
fn is_git_metadata(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(".git")
}

/// The target of a link that git wrote as a file, because the system has no
/// links: the file's content.
///
/// # Returns
///
/// `None`, and `file` at its start again, when the content is no path.
///
/// # Errors
///
/// When the file cannot be read.
fn link_target(file: &mut File) -> io::Result<Option<Vec<u8>>> {
    let mut target = Vec::new();
    file.take(LONGEST_TARGET + 1).read_to_end(&mut target)?;
    if !target.is_empty() && target.len() as u64 <= LONGEST_TARGET && !target.contains(&0) {
        return Ok(Some(target));
    }
    file.rewind()?;
    Ok(None)
}

#[cfg(test)]
mod tests;

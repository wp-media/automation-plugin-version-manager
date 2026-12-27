//! What git tells about a checkout, and a new `.git` with only the commit that
//! is checked out.
//!
//! The new one is put together from single objects and four small files, not
//! fetched or cloned and cleaned up afterwards: what is not written here
//! (remotes, other branches and tags, reflogs, stashes, hooks, the user's
//! configuration and templates, paths of this machine) cannot be in it.
//!
//! Every git here runs without hooks, `core.fsmonitor` and transports, whatever
//! the checkout's or the user's configuration says. Filters only run when git
//! reads or writes work tree files, which none of these commands does.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Seek, Write};
use std::path::Path;
use std::process::Output;

use tempfile::TempDir;
use tokio::process::Command;

use crate::error::{Error, Result};
use crate::git::{Repository, tokio_command};

/// The mode of an executable file in a git tree.
const MODE_EXECUTABLE: &[u8] = b"100755";

/// The mode of a symbolic link in a git tree.
const MODE_LINK: &[u8] = b"120000";

/// What the commit says about files whose mode the disk does not hold.
///
/// Git records in the clone's configuration whether the file system keeps the
/// executable bit (`core.fileMode`) and links (`core.symlinks`); on Windows it
/// keeps neither. [`Default`]: it keeps both, and the disk is right.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct CommittedModes {
    /// The executable files; `None`: the disk tells.
    executable: Option<HashSet<Vec<u8>>>,
    /// The links that are regular files on the disk, with the target as
    /// their content.
    links: HashSet<Vec<u8>>,
}

impl CommittedModes {
    /// Read them for the checkout at `checkout`.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when git fails or answers something unexpected.
    pub(super) async fn of(checkout: &Path) -> Result<Self> {
        let keeps_modes = !cfg!(windows) && is_on(checkout, "core.fileMode").await?;
        let keeps_links = is_on(checkout, "core.symlinks").await?;
        if keeps_modes && keeps_links {
            return Ok(Self::default());
        }
        let args = ["ls-tree", "-r", "-z", "--full-tree", "HEAD"];
        let tree = succeeded("ls-tree", run(git(checkout).args(args)).await?)?;
        let with_mode = |mode| {
            paths_with_mode(&tree, mode)
                .ok_or_else(|| Error::Git("unexpected git ls-tree output".into()))
        };
        Ok(Self {
            executable: match keeps_modes {
                true => None,
                false => Some(with_mode(MODE_EXECUTABLE)?),
            },
            links: match keeps_links {
                true => HashSet::new(),
                false => with_mode(MODE_LINK)?,
            },
        })
    }

    /// Whether the file `path`, relative to the checkout, is executable in the
    /// commit; `None`: the disk tells.
    pub(super) fn is_executable(&self, path: &Path) -> Option<bool> {
        let executable = self.executable.as_ref()?;
        Some(executable.contains(&key(path)))
    }

    /// Whether the regular file `path`, relative to the checkout, is a link in
    /// the commit.
    pub(super) fn is_link(&self, path: &Path) -> bool {
        !self.links.is_empty() && self.links.contains(&key(path))
    }
}

/// `path` as git writes it: `/` between the names.
fn key(path: &Path) -> Vec<u8> {
    let names: Vec<&[u8]> = path.iter().map(|name| name.as_encoded_bytes()).collect();
    names.join(&b'/')
}

/// The paths with `mode` in `git ls-tree -r -z` output, records of
/// `<mode> <type> <object>\t<path>`.
///
/// # Returns
///
/// `None` for a record of another shape.
fn paths_with_mode(tree: &[u8], mode: &[u8]) -> Option<HashSet<Vec<u8>>> {
    let mut paths = HashSet::new();
    for record in tree.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
        let tab = record.iter().position(|byte| *byte == b'\t')?;
        let space = record.iter().position(|byte| *byte == b' ')?;
        if record.get(..space)? == mode {
            paths.insert(record[tab + 1..].to_vec());
        }
    }
    Some(paths)
}

/// Make the `.git` of the commit checked out at `checkout`: its objects, `HEAD`
/// on the same branch or detached, the commit's [`tag`], and an index that
/// equals the commit.
///
/// The commit is marked as cut off from its parents (`shallow`), which are
/// named in it but absent.
///
/// # Arguments
///
/// * `checkout` - A work tree with a commit checked out
/// * `workspace` - Where the folder is made
///
/// # Returns
///
/// The folder whose content is the `.git`, removed on drop.
///
/// # Errors
///
/// [`Error::RepositoryNotFound`] when `checkout` has no `.git`; [`Error::Git`]
/// when it has no commit, lacks objects of it, or git fails; [`Error::Io`]
/// when the folder cannot be written.
pub(super) async fn create(checkout: &Path, workspace: &Path) -> Result<TempDir> {
    let commit = Repository::open(checkout)?.get_head_commit().await?;
    let branch = branch(checkout).await?;
    let made = tempfile::Builder::new()
        .prefix("git-")
        .tempdir_in(workspace)?;
    let root = made.path();
    for folder in ["refs/heads", "objects/info", "objects/pack"] {
        fs::create_dir_all(root.join(folder))?;
    }
    fs::write(root.join("config"), config(&commit))?;
    fs::write(root.join("shallow"), format!("{commit}\n"))?;
    let head = match &branch {
        Some(branch) => [b"ref: ", &branch[..], b"\n"].concat(),
        None => format!("{commit}\n").into_bytes(),
    };
    fs::write(root.join("HEAD"), head)?;
    // Not as files in `refs`: this machine may not allow their names.
    let refs = [branch, tag(checkout, &commit).await?];
    let refs = refs.iter().flatten();
    let packed: Vec<u8> = refs
        .flat_map(|name| [commit.as_bytes(), b" ", name, b"\n"].concat())
        .collect();
    fs::write(root.join("packed-refs"), packed)?;
    copy_objects(checkout, &commit, root).await?;
    write_index(root, &commit).await?;
    Ok(made)
}

/// The configuration of a repository whose commits are named like `commit`,
/// on Linux.
fn config(commit: &str) -> &'static str {
    match commit.len() {
        64 => {
            "[core]\n\trepositoryformatversion = 1\n\tfilemode = true\n\tbare = false\n\
             [extensions]\n\tobjectformat = sha256\n"
        }
        _ => "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    }
}

/// The full name (`refs/heads/…`) of the branch checked out at `checkout`;
/// `None` when `HEAD` is detached.
///
/// # Errors
///
/// [`Error::Git`] when git fails.
async fn branch(checkout: &Path) -> Result<Option<Vec<u8>>> {
    let out = run(git(checkout).args(["symbolic-ref", "--quiet", "HEAD"])).await?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    let name = succeeded("symbolic-ref", out)?;
    let name = name.trim_ascii_end();
    Ok(name.starts_with(b"refs/heads/").then(|| name.to_vec()))
}

/// The full name (`refs/tags/…`) of the tag that `git describe --tags` gives
/// for `commit`: the newest annotated one, else the first by name. `None`
/// without a tag at exactly this commit.
///
/// Composer names the plugin's version in the zip after it. Only this one, and
/// only its name: Composer would choose another one among several without their
/// dates, and an annotated tag's text and author are nobody's business.
///
/// # Errors
///
/// [`Error::Git`] when git fails.
async fn tag(checkout: &Path, commit: &str) -> Result<Option<Vec<u8>>> {
    let mut list = git(checkout);
    list.args(["for-each-ref", "--count=1", "--format=%(refname)"])
        // The last one counts first. Lightweight tags have no date.
        .args(["--sort=refname", "--sort=-taggerdate"])
        .args(["--points-at", commit, "refs/tags"]);
    let name = succeeded("for-each-ref", run(&mut list).await?)?;
    let name = name.trim_ascii_end();
    Ok(name.starts_with(b"refs/tags/").then(|| name.to_vec()))
}

/// Pack exactly the objects of `commit` (itself, its folders and files; not
/// its parents) from `checkout` into the repository at `into`.
///
/// # Errors
///
/// [`Error::Git`] when one is missing or git fails.
async fn copy_objects(checkout: &Path, commit: &str, into: &Path) -> Result<()> {
    // As git serves a clone with `--depth=1`: the commit counts as one without
    // parents.
    let mut wanted = tempfile::tempfile_in(into)?;
    write!(wanted, "--shallow {commit}\n{commit}\n")?;
    wanted.rewind()?;
    let mut pack = git(checkout);
    pack.args(["pack-objects", "-q", "--revs", "--delta-base-offset"])
        .arg(into.join("objects").join("pack").join("pack"));
    let packed = crate::process::feed(&mut pack, wanted)
        .await
        .map_err(|error| not_run(&error))?;
    succeeded("pack-objects", packed).map(drop)
}

/// Write the index of the repository at `root`: all of `commit`, as if it had
/// just been checked out. It holds no times or file numbers of this machine.
///
/// # Errors
///
/// [`Error::Git`] when git fails.
async fn write_index(root: &Path, commit: &str) -> Result<()> {
    succeeded("read-tree", run(&mut read_tree(root, commit)).await?).map(drop)
}

/// The command of [`write_index`].
fn read_tree(root: &Path, commit: &str) -> Command {
    let mut read_tree = git(root);
    read_tree
        // The user's configuration may ask for another format.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--git-dir=.", "read-tree", commit]);
    read_tree
}

/// A `git` in `dir` that starts no other program: see the module docs.
fn git(dir: &Path) -> Command {
    let mut git = tokio_command();
    git.env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        // Without them a partial clone would fetch what it lacks, with the
        // programs that its configuration names.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        // The objects as they are named, not what `refs/replace` puts there.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(dir);
    git
}

/// Whether git's boolean setting `key` is on at `checkout`; unset counts as
/// on, as git takes both settings read here.
///
/// # Errors
///
/// [`Error::Git`] when git fails or the value is no boolean.
async fn is_on(checkout: &Path, key: &str) -> Result<bool> {
    let out = run(git(checkout).args(["config", "--bool", "--get", key])).await?;
    if out.status.code() == Some(1) {
        return Ok(true);
    }
    Ok(succeeded("config", out)?.trim_ascii() == b"true")
}

/// Run `git` to its end.
///
/// # Errors
///
/// [`Error::Git`] when it cannot be started.
async fn run(git: &mut Command) -> Result<Output> {
    crate::process::output(git)
        .await
        .map_err(|error| not_run(&error))
}

/// The stdout of `git <command>`, which ended as `out`.
///
/// # Errors
///
/// [`Error::Git`] when it failed.
fn succeeded(command: &str, out: Output) -> Result<Vec<u8>> {
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(failed(command, &out.stderr))
}

/// The error for a failed `git <command>`, with its stderr escaped.
fn failed(command: &str, stderr: &[u8]) -> Error {
    let stderr = apvm_sites::printable(String::from_utf8_lossy(stderr).trim());
    Error::Git(format!("git {command} failed: {stderr}"))
}

/// The error for a git that could not be run to its end.
fn not_run(error: &io::Error) -> Error {
    Error::Git(format!("Failed to execute git: {error}"))
}

#[cfg(test)]
mod tests;

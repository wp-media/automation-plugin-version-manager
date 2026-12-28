//! Private repositories of a plugin, fetched for a build in a container.
//!
//! What gets the copy may be hostile, so it is put together like the sources'
//! `.git` (`build::sources::short_git`): a bare repository made by hand, with the
//! packs that git downloaded in another place. What is not written here cannot
//! be in it: the address, the token, reflogs, `FETCH_HEAD`, hooks, alternates, the
//! user's templates, paths and names of this machine.
//!
//! The branches and tags are asked for first and then fetched by their commits,
//! not by name. So git keeps no file for a branch on this machine, whose file
//! system may take two names for the same (`Fix/a`, `fix/b`) or refuse one, and
//! what is not wanted (pull requests, other branches) is never downloaded.
//!
//! The token goes the way it goes for a clone ([`super::auth`]): in the
//! environment of these two git commands only. Without a prompt or a credential
//! helper, git fails at once where the token does not help.

use std::fs;
use std::io::{self, Seek, Write};
use std::path::Path;

use apvm_container::shown::Shown;
use tokio::process::Command;

use super::auth::TokenAuth;
use super::is_full_sha;
use crate::error::Error;

/// The configuration of the copy, on Linux.
const CONFIG: &str = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n";

/// What starts the full name of a branch.
const BRANCHES: &str = "refs/heads/";

/// What starts the full name of a tag.
const TAGS: &str = "refs/tags/";

/// How much of a repository's history is fetched. Never its pull requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum History {
    /// All branches and tags.
    All,
    /// The default branch and all tags.
    DefaultBranchAndTags,
}

/// Why a repository was not fetched.
#[derive(Debug)]
pub(crate) enum FetchError {
    /// There is no token, or GitHub does not let it read the repository. With
    /// git's words, if it was asked.
    NoAccess(Option<Shown>),
    /// Anything else: GitHub is not reachable, git is too old, the disk is full.
    Failed(Shown),
}

impl From<io::Error> for FetchError {
    fn from(error: io::Error) -> Self {
        Self::Failed(Shown::text(&error.to_string()))
    }
}

/// What this module's functions give.
type Result<T> = std::result::Result<T, FetchError>;

/// Fetch a repository of github.com into a new bare one, whose `HEAD` is the
/// default branch.
///
/// With whole histories: Composer cannot clone a shallow one.
///
/// # Arguments
///
/// * `repo` - `owner/name`
/// * `history` - Which branches
/// * `token` - apvm's GitHub token; without one nothing is asked
/// * `into` - The folder to make. After an error it may be there in part
///
/// # Errors
///
/// [`FetchError`]; the token is in none.
pub(crate) async fn fetch(
    repo: &str,
    history: History,
    token: Option<&str>,
    into: &Path,
) -> Result<()> {
    let Some(token) = token else {
        return Err(FetchError::NoAccess(None));
    };
    let url = format!("https://github.com/{repo}.git");
    let auth = TokenAuth::for_https_url(&url, token)
        .await
        .map_err(|error| match error {
            Error::Git(why) => FetchError::Failed(Shown::text(&why)),
            other => FetchError::Failed(Shown::text(&other.to_string())),
        })?;
    fetch_from(&url, history, &auth, into).await
}

/// [`fetch`] from any address.
async fn fetch_from(url: &str, history: History, auth: &TokenAuth, into: &Path) -> Result<()> {
    let parent = into.parent().unwrap_or(into);
    fs::create_dir_all(parent)?;
    // git works in another one: a user's configuration can make it write more
    // than objects, such as a reflog with their name
    let scratch = tempfile::Builder::new()
        .prefix("fetch-")
        .tempdir_in(parent)?;
    create(scratch.path())?;
    let mut list = git(scratch.path(), auth);
    list.args(["ls-remote", "--symref", url]);
    let listed = succeeded(crate::process::output(&mut list).await?, auth)?;
    let refs = Refs::read(&listed, history)
        .ok_or_else(|| FetchError::Failed(Shown::text("it has no default branch with a commit")))?;
    download(url, &refs, auth, scratch.path()).await?;

    create(into)?;
    move_packs(scratch.path(), into)?;
    fs::write(into.join("packed-refs"), refs.packed())?;
    fs::write(into.join("HEAD"), [b"ref: ", refs.default, b"\n"].concat())?;
    // It must not be copied into the container with the rest
    Ok(scratch.close()?)
}

/// Write the archive of a commit that GitHub gives for it: a zip with one folder,
/// without what the library's `export-ignore` leaves out.
///
/// Nothing this machine or its user configured plays a part: line ends and
/// attributes would change the files.
///
/// # Arguments
///
/// * `repo` - The bare repository ([`fetch`])
/// * `commit` - The commit's full hash
/// * `to` - The zip to write, an absolute path
///
/// # Errors
///
/// Git's words, as when `repo` does not have the commit.
pub(crate) async fn archive(
    repo: &Path,
    commit: &str,
    to: &Path,
) -> std::result::Result<(), Shown> {
    let mut git = super::tokio_command();
    git.env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .args(["-c", "core.attributesFile=/dev/null"])
        .args(["-c", "core.autocrlf=false", "-c", "core.eol=lf"])
        .arg("-C")
        .arg(repo)
        .args(["--git-dir=.", "archive", "--format=zip"])
        .args(["--prefix=library/", "--output"])
        .arg(to)
        .arg(commit);
    let out = crate::process::output(&mut git)
        .await
        .map_err(|error| Shown::text(&error.to_string()))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(Shown::text(&String::from_utf8_lossy(&out.stderr))),
    }
}

/// Make an empty bare repository at `root`.
///
/// # Errors
///
/// When it cannot be written.
fn create(root: &Path) -> io::Result<()> {
    for folder in ["refs", "objects/info", "objects/pack"] {
        fs::create_dir_all(root.join(folder))?;
    }
    fs::write(root.join("config"), CONFIG)?;
    // Without one it is no repository. The branch need not be there
    fs::write(root.join("HEAD"), format!("ref: {BRANCHES}main\n"))
}

/// Move the packs of the repository `from` into the one at `to`: the objects
/// and their index, no other file. A `.keep`, for one, has this machine's name
/// in it.
///
/// # Errors
///
/// When a file cannot be moved.
fn move_packs(from: &Path, to: &Path) -> io::Result<()> {
    const PACK: &str = "objects/pack";
    for entry in fs::read_dir(from.join(PACK))? {
        let file = entry?.path();
        let ending = file.extension().and_then(|ending| ending.to_str());
        if let (Some("pack" | "idx"), Some(name)) = (ending, file.file_name()) {
            fs::rename(&file, to.join(PACK).join(name))?;
        }
    }
    Ok(())
}

/// Download the objects of `refs`, with all their history, into the repository
/// at `into`.
///
/// # Errors
///
/// [`FetchError`].
async fn download(url: &str, refs: &Refs<'_>, auth: &TokenAuth, into: &Path) -> Result<()> {
    // As a file: there may be more than fit into arguments
    let mut wanted = tempfile::tempfile_in(into)?;
    wanted.write_all(&refs.commits())?;
    wanted.rewind()?;
    let mut fetch = git(into, auth);
    fetch
        .args(["fetch", "--quiet", "--no-tags", "--no-prune"])
        .args(["--no-recurse-submodules", "--no-write-fetch-head"])
        .args(["--stdin", url]);
    succeeded(crate::process::feed(&mut fetch, wanted).await?, auth).map(drop)
}

/// A `git` for the repository at `dir` that may use the token, and starts
/// neither hooks nor a clean-up that would go on after it.
fn git(dir: &Path, auth: &TokenAuth) -> Command {
    let mut git = super::tokio_command();
    git.env("LC_ALL", "C")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        // Names would become files, in spite of `--no-prune` and `--no-tags`
        .args(["-c", "fetch.pruneTags=false"])
        // A pack, never single files
        .args(["-c", "fetch.unpackLimit=1"])
        .arg("-C")
        .arg(dir)
        .arg("--git-dir=.");
    auth.apply(&mut git);
    git
}

/// The stdout of a git that ended as `out`.
///
/// # Errors
///
/// [`FetchError::NoAccess`] or [`FetchError::Failed`], with its stderr.
fn succeeded(out: std::process::Output, auth: &TokenAuth) -> Result<Vec<u8>> {
    if out.status.success() {
        return Ok(out.stdout);
    }
    // First the token: escaped, it might not be found
    let said = auth.redact(&String::from_utf8_lossy(&out.stderr));
    let shown = Shown::text(&said);
    Err(match is_refusal(&said) {
        true => FetchError::NoAccess(Some(shown)),
        false => FetchError::Failed(shown),
    })
}

/// Whether git's message `said` means that the token may not read the
/// repository. GitHub does not tell that apart from one that is not there.
fn is_refusal(said: &str) -> bool {
    const REFUSALS: [&str; 5] = [
        // 401: the token is wrong or has expired, and git may not ask. With the
        // host, as git says the same of a proxy that wants a password
        "could not read Username for 'https://github.com'",
        "Authentication failed",
        "Repository not found",
        // 404, whatever the server says
        "' not found",
        // Not allowed by the organization, such as without single sign-on
        "The requested URL returned error: 403",
    ];
    REFUSALS.iter().any(|refusal| said.contains(refusal))
}

/// The branches and tags to fetch, as `git ls-remote --symref` lists them.
#[derive(Debug, PartialEq, Eq)]
struct Refs<'a> {
    /// The full name of the default branch.
    default: &'a [u8],
    /// Each one's object and full name.
    all: Vec<(&'a str, &'a [u8])>,
}

impl<'a> Refs<'a> {
    /// Read `listed`: lines of `<object>\t<name>`, and one of
    /// `ref: <branch>\tHEAD`.
    ///
    /// # Returns
    ///
    /// `None` when the default branch is not among them, as in an empty
    /// repository.
    fn read(listed: &'a [u8], history: History) -> Option<Self> {
        let lines = listed.split(|byte| *byte == b'\n').filter_map(|line| {
            let tab = line.iter().position(|byte| *byte == b'\t')?;
            Some((&line[..tab], &line[tab + 1..]))
        });
        let default = lines.clone().find_map(|(target, name)| {
            let branch = target.strip_prefix(b"ref: ")?;
            (name == b"HEAD" && branch.starts_with(BRANCHES.as_bytes())).then_some(branch)
        })?;
        let is_wanted = |name: &[u8]| match history {
            _ if name.starts_with(TAGS.as_bytes()) => !name.ends_with(b"^{}"),
            History::All => name.starts_with(BRANCHES.as_bytes()),
            History::DefaultBranchAndTags => name == default,
        };
        let all: Vec<_> = lines
            .filter(|(_, name)| is_wanted(name))
            .filter_map(|(object, name)| {
                let object = std::str::from_utf8(object).ok()?;
                is_full_sha(object).then_some((object, name))
            })
            .collect();
        let has_default = all.iter().any(|(_, name)| *name == default);
        has_default.then_some(Self { default, all })
    }

    /// Their objects, each once, one in a line.
    fn commits(&self) -> Vec<u8> {
        let objects: std::collections::BTreeSet<_> =
            self.all.iter().map(|(object, _)| *object).collect();
        objects
            .iter()
            .flat_map(|object| [object.as_bytes(), b"\n"].concat())
            .collect()
    }

    /// The content of git's `packed-refs`.
    fn packed(&self) -> Vec<u8> {
        self.all
            .iter()
            .flat_map(|(object, name)| [object.as_bytes(), b" ", name, b"\n"].concat())
            .collect()
    }
}

#[cfg(test)]
mod tests;

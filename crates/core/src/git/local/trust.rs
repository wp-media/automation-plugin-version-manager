//! Whether a [`LocalRepo`] holds the project's own code (plan §4.1, D10),
//! or code of the registry repository's owner (plan S16).
//!
//! Building runs the repository's scripts as the user, so a local build of
//! code that may not come from the registry owner needs the caller's
//! approval ([`crate::ensure_local_approved`]). A repository is the
//! owner's when its URL is `github.com/<owner>/<any repo>` (any accepted
//! form: [`parse_repo_url`]). [`LocalRepo::trust`] calls a repository
//! untrusted when (first match wins):
//!
//! | Check | Reason |
//! |---|---|
//! | `remote.origin.url` is not set | [`UntrustedReason::NoOrigin`] |
//! | `origin` (after `insteadOf`) is not `github.com/<owner>/*` | [`UntrustedReason::ForeignOrigin`] |
//! | a local branch at the built commit tracks `refs/pull/<N>/head` or `/merge` (`gh pr checkout` of a fork PR that disallows maintainer edits, when the fork isn't already a remote, or by hand); even in an owner's repository, whose PR refs serve heads written in outside forks | [`UntrustedReason::PullRequestCheckout`] |
//! | a local branch at the built commit tracks another remote whose URL (after `insteadOf`) is not `github.com/<owner>/*` (incl. `gh pr checkout` of a fork PR that allows maintainer edits or whose fork is already a remote) | [`UntrustedReason::ForeignTracking`] |
//!
//! `origin` decides the repository (fork clones usually also have
//! `upstream` = the registry repository, which is fine to track). The
//! decisions are pure and git-free ([`parse_repo_url`], [`owner_matches`],
//! [`pr_checkout_for`], [`foreign_tracking_candidates`]); git is only read,
//! through [`git_in`] (`GIT_OPTIONAL_LOCKS=0`), and any failed read is an
//! error, never "trusted".
//!
//! A heuristic, not a security boundary: fork code fetched by hand without
//! tracking, merged into another branch, checked out as a detached `HEAD`
//! (e.g. `git checkout <PR commit>`), or an older commit of a PR branch is
//! not detected.

use std::fmt;
use std::path::PathBuf;

use super::{LocalRepo, git_in};
use crate::commands::trust::is_trusted_owner;
use crate::git::is_full_sha;
use crate::projects::Project;
use crate::{Error, Result};
use apvm_sites::printable;

/// The host every registry repository lives on.
const REGISTRY_HOST: &str = "github.com";

/// The remote whose URL decides the repository.
const ORIGIN: &str = "origin";

/// The `git config` exit status for a key (or regexp) with no value.
const CONFIG_NOT_FOUND: i32 = 1;

/// Shown in place of text dropped from a URL that is not a well-formed
/// userinfo (it may hide the real host or a mangled credential).
const HIDDEN: &str = "***";

/// The outcome of [`LocalRepo::trust`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalTrust {
    /// The project's own code: builds without approval.
    Trusted,
    /// Possibly someone else's code: building it needs approval.
    Untrusted(UntrustedRepo),
}

/// An untrusted local repository: what [`crate::Error::LocalRepoNotTrusted`]
/// reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedRepo {
    /// The repository's work-tree root.
    pub path: PathBuf,
    /// `origin`'s fetch URL after `insteadOf`, without credentials
    /// (userinfo removed, query and fragment cut); `None` when there is no
    /// `origin`.
    pub origin: Option<String>,
    /// Why it is untrusted.
    pub reason: UntrustedReason,
}

/// Why a local repository is untrusted. URLs carry no credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UntrustedReason {
    /// No `origin` remote.
    NoOrigin,
    /// `origin` is not a `github.com` repository of the registry
    /// repository's owner (or its URL is not one of the accepted forms).
    ForeignOrigin {
        /// `origin`'s URL.
        url: String,
    },
    /// A local branch at the built commit tracks a GitHub PR ref, as
    /// `gh pr checkout` sets up for a fork PR that disallows maintainer edits
    /// when the fork isn't already a remote (otherwise gh tracks the fork:
    /// [`Self::ForeignTracking`]), or by hand.
    PullRequestCheckout {
        /// The branch name.
        branch: String,
        /// The PR number.
        pr: u64,
    },
    /// A local branch at the built commit tracks a remote other than
    /// `origin` that is not a `github.com` repository of the registry
    /// repository's owner (e.g. a fork added with
    /// `git remote add`, or what `gh pr checkout` tracks for a fork PR that
    /// allows maintainer edits or whose fork is already a remote).
    ForeignTracking {
        /// The branch name.
        branch: String,
        /// The remote it tracks (`branch.<name>.remote`; a URL there is
        /// shown without credentials).
        remote: String,
        /// That remote's fetch URL after `insteadOf`.
        url: String,
    },
}

impl fmt::Display for UntrustedReason {
    /// Words that follow the repository path (`'/x' has no 'origin' remote`),
    /// repository-controlled text escaped.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoOrigin => f.write_str("has no 'origin' remote"),
            Self::ForeignOrigin { url } => write!(
                f,
                "is not a repository of the project's owner on github.com (origin: {})",
                printable(url)
            ),
            Self::PullRequestCheckout { branch, pr } => write!(
                f,
                "has branch '{}' checked out from PR #{pr}, which may come from a fork",
                printable(branch)
            ),
            Self::ForeignTracking {
                branch,
                remote,
                url,
            } => write!(
                f,
                "has branch '{}' tracking remote '{}' ({}), which is not a repository of the \
                 project's owner on github.com",
                printable(branch),
                printable(remote),
                printable(url)
            ),
        }
    }
}

/// A repository location: `host/owner/repo`, ASCII-lowercased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepoId {
    /// Host name, without user or port.
    pub(crate) host: String,
    /// Owner (user or organization).
    pub(crate) owner: String,
    /// Repository name, without `.git`.
    pub(crate) repo: String,
}

impl LocalRepo {
    /// Decides whether building `sha` from this repository needs approval
    /// (see the module docs), reading git only.
    ///
    /// # Arguments
    /// * `project` - The project being built (its `owner` is the trusted
    ///   one).
    /// * `sha` - The full commit SHA to build (from [`LocalRepo::resolve`]).
    ///
    /// # Returns
    /// [`LocalTrust::Trusted`], or the first untrusted reason found.
    ///
    /// # Errors
    /// [`Error::Git`] when `sha` is not a full SHA or a git read fails.
    pub async fn trust(&self, project: &Project, sha: &str) -> Result<LocalTrust> {
        if !is_full_sha(sha) {
            return Err(Error::Git(format!(
                "cannot check trust for '{}': not a full commit SHA",
                printable(sha)
            )));
        }
        if !self.has_origin().await? {
            return Ok(self.untrusted(None, UntrustedReason::NoOrigin));
        }
        let url = self.remote_url(ORIGIN).await?;
        let shown = display_url(&url);
        if !is_trusted_url(&url, project) {
            let reason = UntrustedReason::ForeignOrigin { url: shown.clone() };
            return Ok(self.untrusted(Some(shown), reason));
        }
        Ok(match self.branch_reason(project, sha).await? {
            Some(reason) => self.untrusted(Some(shown), reason),
            None => LocalTrust::Trusted,
        })
    }

    /// The first branch-based reason for `sha`: a PR checkout, else a
    /// branch tracking a foreign remote.
    ///
    /// # Errors
    /// [`Error::Git`] when a git read fails.
    async fn branch_reason(&self, project: &Project, sha: &str) -> Result<Option<UntrustedReason>> {
        let branches = self.branch_tips().await?;
        let merges = self.branch_config("merge").await?;
        if let Some((branch, pr)) = pr_checkout_for(sha, &branches, &merges) {
            return Ok(Some(UntrustedReason::PullRequestCheckout { branch, pr }));
        }
        let remotes = self.branch_config("remote").await?;
        for (branch, remote) in foreign_tracking_candidates(sha, &branches, &remotes) {
            if let Some(url) = self.foreign_remote_url(&remote, project).await? {
                return Ok(Some(UntrustedReason::ForeignTracking {
                    branch,
                    // May itself be a URL with credentials.
                    remote: display_url(&remote),
                    url,
                }));
            }
        }
        Ok(None)
    }

    /// The display URL of `remote` when it is not a repository of the
    /// registry owner ([`is_trusted_url`]).
    /// A name starting with `-` is never passed to git (it would read as an
    /// option): it counts as foreign.
    ///
    /// # Returns
    /// `Some(url)` for a foreign remote, `None` for a repository of the
    /// registry owner.
    ///
    /// # Errors
    /// [`Error::Git`] when git fails.
    async fn foreign_remote_url(&self, remote: &str, project: &Project) -> Result<Option<String>> {
        if remote.starts_with('-') {
            return Ok(Some(display_url(remote)));
        }
        let url = self.remote_url(remote).await?;
        Ok((!is_trusted_url(&url, project)).then(|| display_url(&url)))
    }

    /// [`LocalTrust::Untrusted`] for this repository.
    fn untrusted(&self, origin: Option<String>, reason: UntrustedReason) -> LocalTrust {
        LocalTrust::Untrusted(UntrustedRepo {
            path: self.root.clone(),
            origin,
            reason,
        })
    }

    /// Whether `remote.origin.url` is set (`ls-remote --get-url` would echo
    /// `origin` back for a missing remote, V17).
    ///
    /// # Errors
    /// [`Error::Git`] when git fails other than "not found".
    async fn has_origin(&self) -> Result<bool> {
        let out = git_in(&self.root, &["config", "--get", "remote.origin.url"]).await?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(CONFIG_NOT_FOUND) => Ok(false),
            _ => Err(read_failed("git config --get remote.origin.url", &out)),
        }
    }

    /// `remote`'s fetch URL with `url.<base>.insteadOf` applied, from
    /// `ls-remote --get-url` (no network); the first URL when there are
    /// several, as `git fetch` uses. A name that is not a configured remote
    /// comes back as is (a URL, or an unparseable name: foreign).
    ///
    /// # Arguments
    /// * `remote` - A remote name or URL; must not start with `-`.
    ///
    /// # Errors
    /// [`Error::Git`] when git fails.
    async fn remote_url(&self, remote: &str) -> Result<String> {
        let out = git_in(&self.root, &["ls-remote", "--get-url", remote]).await?;
        if !out.status.success() {
            return Err(read_failed("git ls-remote --get-url", &out));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // Only git's line feed: a `\r` in the URL stays and is refused.
        Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
    }

    /// Every local branch and its tip, from `for-each-ref` (full ref names:
    /// `%(refname:short)` turns into `heads/x` when a tag `x` exists).
    ///
    /// # Errors
    /// [`Error::Git`] when git fails or prints a line it should not.
    async fn branch_tips(&self) -> Result<Vec<(String, String)>> {
        let args = [
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            "refs/heads",
        ];
        let out = git_in(&self.root, &args).await?;
        if !out.status.success() {
            return Err(read_failed("git for-each-ref refs/heads", &out));
        }
        parse_branch_tips(&String::from_utf8_lossy(&out.stdout))
            .ok_or_else(|| Error::Git("unexpected git for-each-ref output".into()))
    }

    /// Every `branch.<name>.<var>` value, from `config -z --get-regexp`.
    ///
    /// # Arguments
    /// * `var` - The variable: `merge` or `remote` (a regexp-safe word).
    ///
    /// # Errors
    /// [`Error::Git`] when git fails other than "none set", or prints a
    /// record it should not.
    async fn branch_config(&self, var: &str) -> Result<Vec<(String, String)>> {
        let pattern = format!(r"^branch\..*\.{var}$");
        let args = ["config", "-z", "--get-regexp", pattern.as_str()];
        let out = git_in(&self.root, &args).await?;
        match out.status.code() {
            Some(0) => parse_branch_config(&String::from_utf8_lossy(&out.stdout), var)
                .ok_or_else(|| Error::Git("unexpected git config --get-regexp output".into())),
            Some(CONFIG_NOT_FOUND) => Ok(Vec::new()),
            _ => Err(read_failed("git config --get-regexp", &out)),
        }
    }
}

/// [`Error::Git`] for a failed read, with git's stderr escaped.
fn read_failed(command: &str, out: &std::process::Output) -> Error {
    Error::Git(format!(
        "{command} failed while checking where the repository's code comes from: {}",
        printable(String::from_utf8_lossy(&out.stderr).trim())
    ))
}

/// Parses `for-each-ref` lines `refs/heads/<name>\0<sha>`.
///
/// # Returns
/// `(name, sha)` pairs, or `None` for a line of any other shape.
fn parse_branch_tips(stdout: &str) -> Option<Vec<(String, String)>> {
    stdout
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (refname, tip) = line.split_once('\0')?;
            let name = refname.strip_prefix("refs/heads/")?;
            Some((name.to_owned(), tip.to_owned()))
        })
        .collect()
}

/// Parses `config -z --get-regexp` records `branch.<name>.<var>\n<value>\0`.
/// The name is what lies between the `branch.` prefix and `.<var>` suffix,
/// so dotted names (`release.1.x`) stay whole. A key set without a value
/// (a boolean) names nothing and is skipped.
///
/// # Returns
/// `(name, value)` pairs, or `None` for a key of any other shape.
fn parse_branch_config(stdout: &str, var: &str) -> Option<Vec<(String, String)>> {
    let suffix = format!(".{var}");
    let mut values = Vec::new();
    for record in stdout.split('\0').filter(|r| !r.is_empty()) {
        let Some((key, value)) = record.split_once('\n') else {
            continue;
        };
        let name = key.strip_prefix("branch.")?.strip_suffix(suffix.as_str())?;
        values.push((name.to_owned(), value.to_owned()));
    }
    Some(values)
}

/// Reads a git remote URL as `host/owner/repo` (ASCII-lowercased), with a
/// strict positive grammar, so the host read here is the host git connects
/// to:
///
/// - `https://[userinfo@]host[:443]/owner/repo[.git][/]`
/// - `ssh://[userinfo@]host[:22]/owner/repo[.git][/]`
/// - `git://host[:9418]/owner/repo[.git][/]`
/// - scp-style `[user@]host:owner/repo[.git][/]`
///
/// The scheme must be lowercase. `userinfo` is RFC 3986 unreserved,
/// sub-delims and `:` (no `@`, no `%`: git decodes `ssh://` URLs before
/// taking the host), an scp `user` unreserved only; neither may start with
/// `-`. Everything else is refused (`None`):
/// any byte outside printable ASCII, whitespace, `?`, `#`, `\` (curl ends
/// the host there: `https://evil.com#@github.com/…` connects to
/// `evil.com`), other schemes (`file://`, `http://`), other ports, local
/// paths, empty parts, extra path segments, and names with characters
/// GitHub does not allow.
///
/// # Arguments
/// * `url` - The URL as git prints it.
pub(crate) fn parse_repo_url(url: &str) -> Option<RepoId> {
    if !url.bytes().all(is_url_byte) {
        return None;
    }
    // The scheme is matched as written (git itself refuses `HTTPS://`).
    match url.split_once("://") {
        Some((scheme, rest)) => parse_scheme_url(scheme, &rest.to_ascii_lowercase()),
        None => parse_scp_url(&url.to_ascii_lowercase()),
    }
}

/// Whether `byte` may appear in an accepted URL: printable ASCII except
/// space, `?`, `#` and `\`.
fn is_url_byte(byte: u8) -> bool {
    byte.is_ascii_graphic() && !matches!(byte, b'?' | b'#' | b'\\')
}

/// Parses the part after `<scheme>://` (lowercase input).
fn parse_scheme_url(scheme: &str, rest: &str) -> Option<RepoId> {
    let default_port = match scheme {
        "https" => "443",
        "ssh" => "22",
        "git" => "9418",
        _ => return None,
    };
    let (authority, path) = rest.split_once('/')?;
    let host_port = match authority.split_once('@') {
        // ssh has no password field, and git splits host and port at the
        // first `:` of `user:x@host`: refuse `:` there.
        Some((userinfo, host_port))
            if scheme != "git"
                && is_userinfo(userinfo)
                && !(scheme == "ssh" && userinfo.contains(':')) =>
        {
            host_port
        }
        Some(_) => return None,
        None => authority,
    };
    let host = match host_port.split_once(':') {
        Some((host, port)) => (port == default_port).then_some(host)?,
        None => host_port,
    };
    repo_id(host, path)
}

/// Parses scp-style `[user@]host:path` (lowercase input).
fn parse_scp_url(url: &str) -> Option<RepoId> {
    let (authority, path) = url.split_once(':')?;
    let host = match authority.split_once('@') {
        Some((user, host)) if is_scp_user(user) => host,
        Some(_) => return None,
        None => authority,
    };
    repo_id(host, path)
}

/// The [`RepoId`] of a validated `host` and `owner/repo[.git][/]` path.
fn repo_id(host: &str, path: &str) -> Option<RepoId> {
    let (owner, repo) = owner_and_repo(path)?;
    is_host(host).then(|| RepoId {
        host: host.to_owned(),
        owner: owner.to_owned(),
        repo: repo.to_owned(),
    })
}

/// Whether `byte` is RFC 3986 unreserved: letters, digits, `-._~`.
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// Whether `userinfo` is plain RFC 3986 userinfo: non-empty, unreserved,
/// sub-delims (`!$&'()*+,;=`) and `:`, not starting with `-`. No `%`: git
/// percent-decodes `ssh://` URLs before taking the host, so
/// `ssh://evil.com%2f@github.com/…` connects to `evil.com`. A leading `-`
/// could reach `ssh` as an option (`-oProxyCommand=…`).
fn is_userinfo(userinfo: &str) -> bool {
    !userinfo.is_empty()
        && !userinfo.starts_with('-')
        && userinfo
            .bytes()
            .all(|b| is_unreserved(b) || b"!$&'()*+,;=:".contains(&b))
}

/// Whether `user` is a scp-style user: non-empty, unreserved only, not
/// starting with `-` (see [`is_userinfo`]).
fn is_scp_user(user: &str) -> bool {
    !user.is_empty() && !user.starts_with('-') && user.bytes().all(is_unreserved)
}

/// Whether `host` is a DNS name: dot-separated labels of `a-z`, `0-9` and
/// inner `-` (lowercase input).
fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Splits `owner/repo[.git][/]` into its two names.
///
/// # Returns
/// `(owner, repo)` without `.git`, or `None` unless there are exactly two
/// valid names.
fn owner_and_repo(path: &str) -> Option<(&str, &str)> {
    let path = path.strip_suffix('/').unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    (is_name(owner) && is_name(repo)).then_some((owner, repo))
}

/// Whether `name` is a GitHub owner or repository name: `a-z`, `0-9`, `-`,
/// `_`, `.` (lowercase input), not empty, not `.` or `..`. Rejects `/`, so
/// an extra path segment fails.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

/// Whether the URL `url` names a `github.com` repository of the registry
/// repository's owner ([`owner_matches`] of [`parse_repo_url`]).
///
/// # Arguments
/// * `url` - A remote URL as git printed it (after `insteadOf`).
/// * `project` - The project being built.
fn is_trusted_url(url: &str, project: &Project) -> bool {
    owner_matches(parse_repo_url(url).as_ref(), project)
}

/// Whether `remote` is a repository of the registry repository's owner:
/// `github.com/<owner>/<any repo>`, the owner compared ignoring ASCII case
/// ([`is_trusted_owner`], plan S16). Any other host (`www.github.com`,
/// GitHub Enterprise, `ssh.github.com`) or an unparsed URL (`None`) does
/// not match: a false prompt is safe, a false trust is not.
///
/// # Arguments
/// * `remote` - A remote's URL as [`parse_repo_url`] read it.
/// * `project` - The project being built.
pub(crate) fn owner_matches(remote: Option<&RepoId>, project: &Project) -> bool {
    remote.is_some_and(|id| id.host == REGISTRY_HOST && is_trusted_owner(&id.owner, project))
}

/// The first local branch whose tip is `sha` and that tracks a GitHub PR
/// ref (see [`pull_request_number`]).
///
/// # Arguments
/// * `sha` - The built commit (compared ignoring ASCII case).
/// * `branches` - `(name, tip)` of every local branch.
/// * `merges` - `(name, merge ref)` of every `branch.<name>.merge` value (a
///   branch may have several).
///
/// # Returns
/// `(branch, PR number)`, or `None` when no such branch exists.
pub(crate) fn pr_checkout_for(
    sha: &str,
    branches: &[(String, String)],
    merges: &[(String, String)],
) -> Option<(String, u64)> {
    tips_at(sha, branches).find_map(|name| {
        values_of(name, merges)
            .find_map(pull_request_number)
            .map(|pr| (name.to_owned(), pr))
    })
}

/// The `(branch, remote)` pairs whose remote must be checked: branches at
/// `sha` tracking a remote other than `origin` (checked already) and `.`
/// (this repository itself).
///
/// # Arguments
/// * `sha` - The built commit (compared ignoring ASCII case).
/// * `branches` - `(name, tip)` of every local branch.
/// * `remotes` - `(name, remote)` of every `branch.<name>.remote` value.
pub(crate) fn foreign_tracking_candidates(
    sha: &str,
    branches: &[(String, String)],
    remotes: &[(String, String)],
) -> Vec<(String, String)> {
    tips_at(sha, branches)
        .flat_map(|name| {
            values_of(name, remotes)
                .filter(|remote| *remote != ORIGIN && *remote != ".")
                .map(move |remote| (name.to_owned(), remote.to_owned()))
        })
        .collect()
}

/// The names of the branches whose tip is `sha` (ASCII case ignored).
fn tips_at<'a>(sha: &'a str, branches: &'a [(String, String)]) -> impl Iterator<Item = &'a str> {
    branches
        .iter()
        .filter(move |(_, tip)| tip.eq_ignore_ascii_case(sha))
        .map(|(name, _)| name.as_str())
}

/// The values configured for branch `name`.
fn values_of<'a>(name: &'a str, values: &'a [(String, String)]) -> impl Iterator<Item = &'a str> {
    values
        .iter()
        .filter(move |(branch, _)| branch == name)
        .map(|(_, value)| value.as_str())
}

/// The PR number of a GitHub PR ref, `refs/pull/<N>/head` (what
/// `gh pr checkout` tracks for a fork PR that disallows maintainer edits,
/// when the fork isn't already a remote)
/// or `refs/pull/<N>/merge`; `N` must be decimal digits and not zero.
///
/// # Returns
/// `N`, or `None` for any other ref.
fn pull_request_number(merge: &str) -> Option<u64> {
    let (number, kind) = merge.strip_prefix("refs/pull/")?.split_once('/')?;
    if !matches!(kind, "head" | "merge") || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().filter(|&n| n > 0)
}

/// A remote URL safe to show and return: no credentials, and no hidden
/// host. Userinfo is removed **before** the query and fragment are cut
/// (a password may contain `#`): for `scheme://` URLs everything up to the
/// last `@` after the scheme, for scp-style `user@host:path` everything up
/// to the last `@`. Removed text that is not a well-formed userinfo (it may
/// hide the real host, as in `https://evil.com#@github.com/…`) is shown as
/// `***@`. Then `?…` and `#…` are cut. Other text (a local path) is kept
/// apart from that cut. Not escaped: escape when displaying.
///
/// # Arguments
/// * `url` - The URL as git printed it.
pub(crate) fn display_url(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://").filter(|(s, _)| is_scheme(s)) {
        let rest = without_userinfo(rest, is_userinfo);
        return format!("{scheme}://{}", before_query(&rest));
    }
    match url.split_once(':') {
        Some((authority, _)) if !authority.contains('/') => {
            before_query(&without_userinfo(url, is_scp_user)).to_owned()
        }
        _ => before_query(url).to_owned(),
    }
}

/// Whether `scheme` is a URL scheme, `[a-z][a-z0-9+.-]*` (so
/// `user:pw@host:x://y` is not read as one and keeps its userinfo hidden).
fn is_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-')
        })
}

/// `text` without everything up to its last `@`; that part is replaced by
/// `***@` unless `well_formed` accepts it.
fn without_userinfo(text: &str, well_formed: fn(&str) -> bool) -> String {
    match text.rsplit_once('@') {
        Some((userinfo, after)) if well_formed(userinfo) => after.to_owned(),
        Some((_, after)) => format!("{HIDDEN}@{after}"),
        None => text.to_owned(),
    }
}

/// `text` up to its first `?` or `#`.
fn before_query(text: &str) -> &str {
    text.split(['?', '#']).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testutil::{file_url, git, git_stdout};
    use crate::projects::ProjectRegistry;
    use std::path::Path;
    use tempfile::TempDir;

    const DATE: &str = "2024-01-01T10:00:00";
    const SHA: &str = "c45bc8f0e1d2c3b4a5968778695a4b3c2d1e0f9a";
    const OTHER: &str = "a219de90e1d2c3b4a5968778695a4b3c2d1e0f9a";
    const ROCKET: &str = "https://github.com/wp-media/wp-rocket.git";

    /// `github.com/<owner>/<repo>`.
    fn id(host: &str, owner: &str, repo: &str) -> Option<RepoId> {
        Some(RepoId {
            host: host.into(),
            owner: owner.into(),
            repo: repo.into(),
        })
    }

    /// Runs `f` with the registered `wp-rocket` project.
    fn with_rocket<T>(f: impl FnOnce(&Project) -> T) -> T {
        let registry = ProjectRegistry::with_known_projects();
        f(registry.get("wp-rocket").expect("wp-rocket is registered"))
    }

    /// Owned `(a, b)` pairs.
    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn parse_repo_url_accepts_every_supported_form() {
        let rocket = id("github.com", "wp-media", "wp-rocket");
        for url in [
            "https://github.com/wp-media/wp-rocket",
            "https://github.com/wp-media/wp-rocket.git",
            "https://github.com/wp-media/wp-rocket/",
            "https://github.com/wp-media/wp-rocket.git/",
            "https://user@github.com/wp-media/wp-rocket",
            "https://user:ghp_token@github.com/wp-media/wp-rocket.git",
            "https://u-x:p!$&'()*+,;=~@github.com/wp-media/wp-rocket",
            "ssh://git-user@github.com/wp-media/wp-rocket",
            "https://github.com:443/wp-media/wp-rocket",
            "https://GitHub.COM/WP-Media/WP-Rocket.GIT",
            "ssh://git@github.com/wp-media/wp-rocket.git",
            "ssh://git@github.com:22/wp-media/wp-rocket",
            "ssh://github.com/wp-media/wp-rocket",
            "git://github.com/wp-media/wp-rocket.git",
            "git@github.com:wp-media/wp-rocket.git",
            "git@github.com:wp-media/wp-rocket",
            "github.com:wp-media/wp-rocket/",
            "Git@GitHub.com:WP-Media/WP-Rocket.git",
        ] {
            assert_eq!(parse_repo_url(url), rocket, "{url}");
        }
        assert_eq!(
            parse_repo_url("https://www.github.com/wp-media/wp-rocket"),
            id("www.github.com", "wp-media", "wp-rocket")
        );
        assert_eq!(
            parse_repo_url("git@github.example.com:corp/plug_in.v2.git"),
            id("github.example.com", "corp", "plug_in.v2")
        );
        assert_eq!(
            parse_repo_url("https://gitlab.com/wp-media/wp-rocket"),
            id("gitlab.com", "wp-media", "wp-rocket")
        );
    }

    #[test]
    fn parse_repo_url_refuses_everything_else() {
        for url in [
            "",
            "origin",
            "/home/me/wp-rocket",
            "./wp-rocket",
            "../wp-media/wp-rocket",
            "C:/src/wp-media/wp-rocket",
            "C:\\src\\wp-rocket",
            "file:///home/me/wp-media/wp-rocket",
            "file://github.com/wp-media/wp-rocket",
            "http://github.com/wp-media/wp-rocket",
            "ftp://github.com/wp-media/wp-rocket",
            "git+ssh://github.com/wp-media/wp-rocket",
            "https://github.com/wp-media/wp-rocket/extra",
            "https://github.com/wp-media/wp-rocket/tree/main",
            "git@github.com:wp-media/wp-rocket/extra",
            "git@github.com:/wp-media/wp-rocket",
            "https://github.com/wp-media",
            "https://github.com//wp-rocket",
            "https://github.com/wp-media/",
            "https://github.com/wp-media/.git",
            "https://github.com/wp-media/..",
            "https://github.com/wp-media/wp-rocket//",
            "https://github.com",
            "https:///wp-media/wp-rocket",
            "https://github.com:/wp-media/wp-rocket",
            "https://github.com:http/wp-media/wp-rocket",
            "https://github.com:123456/wp-media/wp-rocket",
            "https://[::1]/wp-media/wp-rocket",
            "https://-github.com/wp-media/wp-rocket",
            "https://github..com/wp-media/wp-rocket",
            "https://github.com/wp%2dmedia/wp-rocket",
            "https://github.com/wp-media/wp-rocket?x=1",
            "https://github.com/wp-media/wp-rocket#main",
            "https://github.com/wp media/wp-rocket",
            "https://github.com/wp-media/wp-rocket\n",
            "https://github.com/wp-media/wp-rocket\u{1b}",
            "https://github.com/wp-médiá/wp-rocket",
            "ssh://git@github.com:wp-media/wp-rocket",
            // curl ends the host at `#`, `?` or `\`: these connect to evil.com.
            "https://evil.com#@github.com/wp-media/wp-rocket",
            "https://evil.com?@github.com/wp-media/wp-rocket",
            "git://evil.com#@github.com/wp-media/wp-rocket",
            "ssh://evil.com#@github.com/wp-media/wp-rocket",
            "https://a\\@github.com/wp-media/wp-rocket",
            "https://evil.com\\@github.com/wp-media/wp-rocket",
            "https://u:p@ss@github.com/wp-media/wp-rocket",
            "https://u@evil.com@github.com/wp-media/wp-rocket",
            "git@evil.com@github.com:wp-media/wp-rocket",
            "https://@github.com/wp-media/wp-rocket",
            "https://u/x@github.com/wp-media/wp-rocket",
            "https://u\"@github.com/wp-media/wp-rocket",
            "git://git@github.com/wp-media/wp-rocket",
            "u:x@github.com:wp-media/wp-rocket",
            "u!@github.com:wp-media/wp-rocket",
            "https://github.com:8443/wp-media/wp-rocket",
            "ssh://github.com:2222/wp-media/wp-rocket",
            "https://github.com:22/wp-media/wp-rocket",
            // git percent-decodes ssh:// URLs before taking the host.
            "ssh://evil.com%2f@github.com/wp-media/wp-rocket",
            "ssh://git%40evil.com%2f@github.com/wp-media/wp-rocket",
            "ssh://ssh%3a%2f%2fu%40evil.com%2f@github.com/wp-media/wp-rocket",
            "https://u%40x@github.com/wp-media/wp-rocket",
            // A leading `-` could reach ssh as an option.
            "ssh://-oProxyCommand=x@github.com/wp-media/wp-rocket",
            "-oProxyCommand=x@github.com:wp-media/wp-rocket",
            "-x@github.com:wp-media/wp-rocket",
            // git refuses an uppercase scheme.
            "HTTPS://github.com/wp-media/wp-rocket",
            "Ssh://git@github.com/wp-media/wp-rocket",
            // ssh has no password; git splits host:port at the first `:`.
            "ssh://u:@github.com:22/wp-media/wp-rocket",
            "ssh://u:x@github.com/wp-media/wp-rocket",
            // A carriage return git might print is never trimmed away.
            "https://github.com/wp-media/wp-rocket\r",
            "u:p@github.com:wp-media/wp-rocket",
            ":wp-media/wp-rocket",
        ] {
            assert_eq!(parse_repo_url(url), None, "{url:?}");
        }
    }

    #[test]
    fn owner_matches_only_repositories_of_the_registry_owner_on_github() {
        with_rocket(|rocket| {
            let cases = [
                (id("github.com", "wp-media", "wp-rocket"), true),
                (
                    parse_repo_url("git@GitHub.com:WP-Media/WP-Rocket.git"),
                    true,
                ),
                (id("github.com", "jay23606", "wp-rocket"), false),
                (id("github.com", "wp-media", "imagify-plugin"), true),
                (id("gitlab.com", "wp-media", "wp-rocket"), false),
                (id("www.github.com", "wp-media", "wp-rocket"), false),
                (id("github.example.com", "wp-media", "wp-rocket"), false),
                (None, false),
            ];
            for (origin, expected) in cases {
                assert_eq!(
                    owner_matches(origin.as_ref(), rocket),
                    expected,
                    "{origin:?}"
                );
            }
        });
    }

    #[test]
    fn owner_matches_needs_the_exact_owner_on_github_com_in_any_url_form() {
        with_rocket(|rocket| {
            let trusted = [
                "https://github.com/wp-media/other-repo.git",
                "https://github.com/WP-Media/imagify-plugin",
                "ssh://git@github.com/wp-media/backwpup-pro.git",
                "git://github.com/wp-media/x.git",
                "git@github.com:wp-media/wp-rocket-advisory-fork.git",
            ];
            for url in trusted {
                assert!(is_trusted_url(url, rocket), "{url}");
            }
            let untrusted = [
                "https://github.com/wp-media-x/wp-rocket",
                "https://github.com/wp-mediax/wp-rocket",
                "https://github.com/xwp-media/wp-rocket",
                "https://github.com/wp-medi/wp-rocket",
                "https://www.github.com/wp-media/wp-rocket",
                "https://github.example.com/wp-media/wp-rocket",
                "git@ssh.github.com:wp-media/wp-rocket.git",
                "https://gitlab.com/wp-media/wp-rocket",
                "https://evil.com#@github.com/wp-media/wp-rocket",
                "https://github.com/wp-media",
                "file:///src/wp-media/wp-rocket",
                "",
            ];
            for url in untrusted {
                assert!(!is_trusted_url(url, rocket), "{url}");
            }
        });
    }

    #[test]
    fn pr_checkout_for_needs_the_tip_and_a_pr_merge_ref() {
        let merges = pairs(&[
            ("fork-pr", "refs/pull/1177/head"),
            ("same-repo", "refs/heads/same-repo"),
            ("release.1.x", "refs/pull/7/head"),
            ("merged", "refs/pull/8/merge"),
            ("bad-zero", "refs/pull/0/head"),
            ("bad-alpha", "refs/pull/abc/head"),
            ("bad-sign", "refs/pull/+9/head"),
            ("bad-kind", "refs/pull/9/base"),
            ("bad-deep", "refs/pull/9/head/x"),
            ("bad-prefix", "pull/9/head"),
        ]);
        let at = |name: &str, tip: &str| pr_checkout_for(SHA, &pairs(&[(name, tip)]), &merges);
        assert_eq!(at("fork-pr", SHA), Some(("fork-pr".into(), 1177)));
        assert_eq!(
            at("fork-pr", &SHA.to_uppercase()),
            Some(("fork-pr".into(), 1177))
        );
        assert_eq!(at("fork-pr", OTHER), None, "tip mismatch");
        assert_eq!(at("same-repo", SHA), None);
        assert_eq!(at("release.1.x", SHA), Some(("release.1.x".into(), 7)));
        assert_eq!(at("merged", SHA), Some(("merged".into(), 8)));
        for name in [
            "bad-zero",
            "bad-alpha",
            "bad-sign",
            "bad-kind",
            "bad-deep",
            "bad-prefix",
        ] {
            assert_eq!(at(name, SHA), None, "{name}");
        }
        assert_eq!(at("untracked", SHA), None, "no merge config");
    }

    #[test]
    fn pr_checkout_for_checks_every_merge_value_and_branch() {
        let branches = pairs(&[("a", OTHER), ("b", SHA), ("c", SHA)]);
        let merges = pairs(&[
            ("a", "refs/pull/1/head"),
            ("c", "refs/heads/c"),
            ("c", "refs/pull/3/head"),
        ]);
        assert_eq!(
            pr_checkout_for(SHA, &branches, &merges),
            Some(("c".into(), 3))
        );
    }

    #[test]
    fn parse_branch_merges_keeps_dotted_names_and_skips_valueless_keys() {
        let out = "branch.release.1.x.merge\nrefs/pull/7/head\0\
                   branch.Up.merge\nrefs/heads/u\0branch.flag.merge\0";
        assert_eq!(
            parse_branch_config(out, "merge"),
            Some(pairs(&[
                ("release.1.x", "refs/pull/7/head"),
                ("Up", "refs/heads/u"),
            ]))
        );
        assert_eq!(parse_branch_config("", "merge"), Some(vec![]));
        assert_eq!(parse_branch_config("core.merge\nx\0", "merge"), None);
    }

    #[test]
    fn parse_branch_tips_strips_the_namespace_and_refuses_other_lines() {
        let out = format!("refs/heads/main\0{SHA}\nrefs/heads/a.b/c\0{OTHER}\n");
        assert_eq!(
            parse_branch_tips(&out),
            Some(pairs(&[("main", SHA), ("a.b/c", OTHER)]))
        );
        assert_eq!(parse_branch_tips(""), Some(vec![]));
        assert_eq!(parse_branch_tips(&format!("refs/tags/v1\0{SHA}\n")), None);
        assert_eq!(parse_branch_tips("refs/heads/main\n"), None);
    }

    #[test]
    fn foreign_tracking_candidates_skip_origin_this_repo_and_other_tips() {
        let branches = pairs(&[("a", SHA), ("b", SHA), ("c", OTHER), ("d", SHA), ("e", SHA)]);
        let remotes = pairs(&[
            ("a", "jay"),
            ("b", "origin"),
            ("c", "jay"),
            ("d", "."),
            ("e", "upstream"),
            ("e", "jay"),
        ]);
        assert_eq!(
            foreign_tracking_candidates(&SHA.to_uppercase(), &branches, &remotes),
            pairs(&[("a", "jay"), ("e", "upstream"), ("e", "jay")])
        );
    }

    #[test]
    fn parse_branch_config_reads_the_asked_variable() {
        let out = "branch.release.1.x.remote\njay\0";
        assert_eq!(
            parse_branch_config(out, "remote"),
            Some(pairs(&[("release.1.x", "jay")]))
        );
        assert_eq!(parse_branch_config(out, "merge"), None);
    }

    #[test]
    fn display_url_removes_credentials() {
        let cases = [
            (
                "https://user:ghp_secret@github.com/a/b.git",
                "https://github.com/a/b.git",
            ),
            (
                "https://u:p/w@ss@github.com/a/b",
                "https://***@github.com/a/b",
            ),
            (
                "https://user:s3cr#t@github.com/a/b",
                "https://***@github.com/a/b",
            ),
            (
                "https://user:s3cr?t@github.com/a/b",
                "https://***@github.com/a/b",
            ),
            (
                "https://evil.com#@github.com/a/b",
                "https://***@github.com/a/b",
            ),
            ("user:tok@github.com:jay/r", "***@github.com:jay/r"),
            (
                "ssh://evil.com%2f@github.com/a/b",
                "ssh://***@github.com/a/b",
            ),
            (
                "https://u%3Atok@github.com/a/b",
                "https://***@github.com/a/b",
            ),
            ("git@github.com:jay/r?x#y", "github.com:jay/r"),
            ("alice:pw@example.com:x://y", "***@example.com:x://y"),
            ("https://token@host:8443/a/b", "https://host:8443/a/b"),
            (
                "https://github.com/a/b?access_token=s#frag",
                "https://github.com/a/b",
            ),
            ("ssh://git@github.com/a/b", "ssh://github.com/a/b"),
            ("git@github.com:a/b.git", "github.com:a/b.git"),
            ("https://github.com/a/b", "https://github.com/a/b"),
            ("/home/me/x@y/repo", "/home/me/x@y/repo"),
            ("origin", "origin"),
        ];
        for (url, shown) in cases {
            assert_eq!(display_url(url), shown, "{url}");
            for secret in ["ghp_secret", "s3cr", "tok@", ":p", "evil", "%3a", "pw"] {
                assert!(!display_url(url).contains(secret), "{url}");
            }
        }
    }

    #[test]
    fn reasons_read_after_the_path_and_escape_repository_text() {
        assert_eq!(
            UntrustedReason::NoOrigin.to_string(),
            "has no 'origin' remote"
        );
        let foreign = UntrustedReason::ForeignOrigin {
            url: "https://x/\u{1b}[31m".into(),
        };
        assert_eq!(
            foreign.to_string(),
            "is not a repository of the project's owner on github.com (origin: https://x/\\u{1b}[31m)"
        );
        let pr = UntrustedReason::PullRequestCheckout {
            branch: "x\u{7}".into(),
            pr: 7,
        };
        assert_eq!(
            pr.to_string(),
            "has branch 'x\\u{7}' checked out from PR #7, which may come from a fork"
        );
        let tracking = UntrustedReason::ForeignTracking {
            branch: "x\u{7}".into(),
            remote: "j\u{7}".into(),
            url: "https://github.com/jay/\u{7}".into(),
        };
        assert_eq!(
            tracking.to_string(),
            "has branch 'x\\u{7}' tracking remote 'j\\u{7}' (https://github.com/jay/\\u{7}), \
             which is not a repository of the project's owner on github.com"
        );
    }

    /// A repo on `main` with commits `one` and `two`, `origin` = `origin`
    /// when given.
    fn repo(origin: Option<&str>) -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path();
        git(path, &["init", "--quiet", "--initial-branch=main"], DATE);
        for content in ["one", "two"] {
            std::fs::write(path.join("f"), content).expect("write");
            git(path, &["add", "f"], DATE);
            git(path, &["commit", "-qm", content], DATE);
        }
        if let Some(url) = origin {
            git(path, &["remote", "add", "origin", url], DATE);
            git(path, &["config", "branch.main.remote", "origin"], DATE);
            git(
                path,
                &["config", "branch.main.merge", "refs/heads/main"],
                DATE,
            );
        }
        dir
    }

    /// The full SHA of `rev` in `dir`.
    fn sha(dir: &TempDir, rev: &str) -> String {
        git_stdout(dir.path(), &["rev-parse", rev])
    }

    /// Opens `dir` and checks trust of `rev` for `wp-rocket`.
    async fn trust_of(dir: &TempDir, rev: &str) -> Result<LocalTrust> {
        let repo = LocalRepo::open(dir.path()).await.expect("open");
        trust_sha(&repo, &sha(dir, rev)).await
    }

    /// The untrusted outcome of `rev` in `dir`, or a panic.
    async fn untrusted(dir: &TempDir, rev: &str) -> UntrustedRepo {
        match trust_of(dir, rev).await.expect("trust") {
            LocalTrust::Untrusted(repo) => repo,
            LocalTrust::Trusted => panic!("expected untrusted"),
        }
    }

    /// Makes `branch` at `rev` track PR `merge`, as `gh pr checkout` does
    /// for a fork PR (V16).
    fn pr_checkout(dir: &TempDir, branch: &str, rev: &str, merge: &str) {
        let path = dir.path();
        git(path, &["branch", branch, rev], DATE);
        git(
            path,
            &["config", &format!("branch.{branch}.remote"), "origin"],
            DATE,
        );
        git(
            path,
            &["config", &format!("branch.{branch}.merge"), merge],
            DATE,
        );
    }

    #[tokio::test]
    async fn a_clone_of_the_registry_repository_is_trusted() {
        let dir = repo(Some(ROCKET));
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
        assert_eq!(
            trust_of(&dir, "HEAD~1").await.expect("trust"),
            LocalTrust::Trusted
        );
    }

    #[tokio::test]
    async fn a_repository_without_origin_is_untrusted() {
        let dir = repo(None);
        let got = untrusted(&dir, "HEAD").await;
        assert_eq!(got.reason, UntrustedReason::NoOrigin);
        assert_eq!(got.origin, None);
        assert_eq!(
            std::fs::canonicalize(&got.path).expect("canonical"),
            std::fs::canonicalize(dir.path()).expect("canonical")
        );
    }

    #[tokio::test]
    async fn a_foreign_origin_is_untrusted_without_its_credentials() {
        let dir = repo(Some(
            "https://me:ghp_secret@github.com/jay23606/wp-rocket.git",
        ));
        let got = untrusted(&dir, "HEAD").await;
        let shown = "https://github.com/jay23606/wp-rocket.git".to_string();
        assert_eq!(
            got.reason,
            UntrustedReason::ForeignOrigin { url: shown.clone() }
        );
        assert_eq!(got.origin, Some(shown));
    }

    #[tokio::test]
    async fn a_local_path_origin_is_untrusted() {
        let source = repo(None);
        let url = file_url(&source);
        for origin in [source.path().to_str().expect("utf-8"), url.as_str()] {
            let dir = repo(Some(origin));
            let got = untrusted(&dir, "HEAD").await;
            assert!(
                matches!(got.reason, UntrustedReason::ForeignOrigin { .. }),
                "{origin}: {got:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_fork_pr_checkout_is_untrusted_at_its_tip_only() {
        // V16: origin is the registry repo, the branch tracks refs/pull/7/head.
        let dir = repo(Some(ROCKET));
        git(dir.path(), &["checkout", "-q", "--detach", "HEAD~1"], DATE);
        pr_checkout(&dir, "x", "HEAD", "refs/pull/7/head");
        let got = untrusted(&dir, "HEAD").await;
        assert_eq!(
            got.reason,
            UntrustedReason::PullRequestCheckout {
                branch: "x".into(),
                pr: 7
            }
        );
        assert_eq!(got.origin.as_deref(), Some(ROCKET));
        assert_eq!(
            trust_of(&dir, "main").await.expect("trust"),
            LocalTrust::Trusted,
            "another commit"
        );
    }

    #[tokio::test]
    async fn a_dotted_pr_branch_is_detected_and_a_same_repo_branch_is_not() {
        let dir = repo(Some(ROCKET));
        pr_checkout(&dir, "same-repo", "HEAD", "refs/heads/same-repo");
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
        pr_checkout(&dir, "release.1.x", "HEAD", "refs/pull/12/head");
        let got = untrusted(&dir, "HEAD").await;
        assert_eq!(
            got.reason,
            UntrustedReason::PullRequestCheckout {
                branch: "release.1.x".into(),
                pr: 12
            }
        );
    }

    #[tokio::test]
    async fn a_pr_branch_is_found_when_a_tag_shares_its_name() {
        let dir = repo(Some(ROCKET));
        pr_checkout(&dir, "x", "HEAD", "refs/pull/7/head");
        git(dir.path(), &["tag", "x"], DATE);
        assert!(matches!(
            untrusted(&dir, "HEAD").await.reason,
            UntrustedReason::PullRequestCheckout { pr: 7, .. }
        ));
    }

    #[tokio::test]
    async fn insteadof_is_applied_to_origin() {
        // An alias expanding to the registry repository is trusted.
        let dir = repo(Some("gh:wp-media/wp-rocket"));
        assert!(matches!(
            untrusted(&dir, "HEAD").await.reason,
            UntrustedReason::ForeignOrigin { .. }
        ));
        git(
            dir.path(),
            &["config", "url.https://github.com/.insteadOf", "gh:"],
            DATE,
        );
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
        // A registry-looking origin rewritten elsewhere is not.
        let dir = repo(Some(ROCKET));
        git(
            dir.path(),
            &[
                "config",
                "url.https://evil.example/.insteadOf",
                // Longer than any usual global rule, so it wins git's
                // longest-prefix match on a developer machine too.
                "https://github.com/wp-media/",
            ],
            DATE,
        );
        assert_eq!(
            untrusted(&dir, "HEAD").await.reason,
            UntrustedReason::ForeignOrigin {
                url: "https://evil.example/wp-rocket.git".into()
            }
        );
    }

    /// Makes `branch` at `rev` track `remote`/`feature`.
    fn track(dir: &TempDir, branch: &str, rev: &str, remote: &str) {
        let path = dir.path();
        git(path, &["branch", branch, rev], DATE);
        git(
            path,
            &["config", &format!("branch.{branch}.remote"), remote],
            DATE,
        );
        git(
            path,
            &[
                "config",
                &format!("branch.{branch}.merge"),
                "refs/heads/feature",
            ],
            DATE,
        );
    }

    #[tokio::test]
    async fn a_branch_tracking_a_fork_remote_is_untrusted_at_its_tip() {
        let dir = repo(Some(ROCKET));
        git(dir.path(), &["checkout", "-q", "--detach", "HEAD~1"], DATE);
        git(
            dir.path(),
            &[
                "remote",
                "add",
                "jay",
                "https://me:tok@github.com/jay23606/wp-rocket.git",
            ],
            DATE,
        );
        track(&dir, "x", "HEAD", "jay");
        let got = untrusted(&dir, "HEAD").await;
        assert_eq!(
            got.reason,
            UntrustedReason::ForeignTracking {
                branch: "x".into(),
                remote: "jay".into(),
                url: "https://github.com/jay23606/wp-rocket.git".into(),
            }
        );
        assert_eq!(got.origin.as_deref(), Some(ROCKET));
        assert_eq!(
            trust_of(&dir, "main").await.expect("trust"),
            LocalTrust::Trusted,
            "another commit"
        );
    }

    #[tokio::test]
    async fn tracking_a_remote_that_is_the_registry_repository_is_trusted() {
        let dir = repo(Some(ROCKET));
        git(
            dir.path(),
            &[
                "remote",
                "add",
                "upstream",
                "git@github.com:WP-Media/wp-rocket.git",
            ],
            DATE,
        );
        track(&dir, "x", "HEAD", "upstream");
        track(&dir, "y", "HEAD", ".");
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
    }

    #[tokio::test]
    async fn tracking_an_unknown_or_option_like_remote_is_untrusted() {
        for remote in ["missing", "--upload-pack=touch /tmp/x"] {
            // A non-URL name is shown as is.
            let dir = repo(Some(ROCKET));
            track(&dir, "x", "HEAD", remote);
            let got = untrusted(&dir, "HEAD").await;
            assert!(
                matches!(&got.reason, UntrustedReason::ForeignTracking { remote: r, .. } if r == remote),
                "{remote}: {got:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_url_tracked_as_remote_is_shown_without_credentials() {
        let dir = repo(Some(ROCKET));
        track(
            &dir,
            "x",
            "HEAD",
            "https://me:ghp_tok@github.com/jay23606/wp-rocket.git",
        );
        let got = untrusted(&dir, "HEAD").await;
        let shown = "https://github.com/jay23606/wp-rocket.git".to_string();
        assert_eq!(
            got.reason,
            UntrustedReason::ForeignTracking {
                branch: "x".into(),
                remote: shown.clone(),
                url: shown,
            }
        );
        assert!(!got.reason.to_string().contains("ghp_tok"));
    }

    #[tokio::test]
    async fn insteadof_is_applied_to_tracked_remotes() {
        let dir = repo(Some(ROCKET));
        git(
            dir.path(),
            &["remote", "add", "up", "gh:wp-media/wp-rocket"],
            DATE,
        );
        git(
            dir.path(),
            &["config", "url.https://github.com/.insteadOf", "gh:"],
            DATE,
        );
        track(&dir, "x", "HEAD", "up");
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
    }

    #[tokio::test]
    async fn an_origin_of_another_repository_of_the_owner_is_trusted_in_any_form() {
        // S16: any github.com repository of the registry owner.
        for origin in [
            "https://github.com/wp-media/imagify-plugin.git",
            "ssh://git@github.com/WP-Media/wp-rocket-ghsa-fork.git",
            "git://github.com/wp-media/other.git",
            "git@github.com:wp-media/other.git",
        ] {
            let dir = repo(Some(origin));
            assert_eq!(
                trust_of(&dir, "HEAD").await.expect("trust"),
                LocalTrust::Trusted,
                "{origin}"
            );
        }
    }

    #[tokio::test]
    async fn an_origin_of_a_lookalike_owner_or_host_is_untrusted() {
        for origin in [
            "https://github.com/wp-media-x/wp-rocket.git",
            "https://github.com/wp-mediax/wp-rocket.git",
            "https://www.github.com/wp-media/wp-rocket.git",
            "git@github.example.com:wp-media/wp-rocket.git",
        ] {
            let dir = repo(Some(origin));
            assert!(
                matches!(
                    untrusted(&dir, "HEAD").await.reason,
                    UntrustedReason::ForeignOrigin { .. }
                ),
                "{origin}"
            );
        }
    }

    #[tokio::test]
    async fn insteadof_rewriting_to_another_repository_of_the_owner_is_trusted() {
        let dir = repo(Some("org:imagify-plugin"));
        git(
            dir.path(),
            &["config", "url.git@github.com:wp-media/.insteadOf", "org:"],
            DATE,
        );
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
    }

    #[tokio::test]
    async fn tracking_another_repository_of_the_owner_is_trusted() {
        let dir = repo(Some("git@github.com:wp-media/imagify-plugin.git"));
        git(
            dir.path(),
            &[
                "remote",
                "add",
                "adv",
                "https://github.com/wp-media/wp-rocket-ghsa-fork.git",
            ],
            DATE,
        );
        track(&dir, "x", "HEAD", "adv");
        assert_eq!(
            trust_of(&dir, "HEAD").await.expect("trust"),
            LocalTrust::Trusted
        );
    }

    #[tokio::test]
    async fn a_pr_checkout_in_another_repository_of_the_owner_is_untrusted() {
        // An owner's repository serves PR heads written in outside forks.
        let origin = "git@github.com:wp-media/imagify-plugin.git";
        let dir = repo(Some(origin));
        pr_checkout(&dir, "x", "HEAD", "refs/pull/7/head");
        let got = untrusted(&dir, "HEAD").await;
        assert_eq!(
            got.reason,
            UntrustedReason::PullRequestCheckout {
                branch: "x".into(),
                pr: 7
            }
        );
        assert_eq!(
            got.origin.as_deref(),
            Some("github.com:wp-media/imagify-plugin.git")
        );
    }

    #[tokio::test]
    async fn an_origin_hiding_its_host_is_untrusted() {
        let dir = repo(Some("https://evil.com#@github.com/wp-media/wp-rocket"));
        assert_eq!(
            untrusted(&dir, "HEAD").await.reason,
            UntrustedReason::ForeignOrigin {
                url: "https://***@github.com/wp-media/wp-rocket".into()
            }
        );
    }

    #[tokio::test]
    async fn a_carriage_return_in_origin_is_not_trimmed() {
        let dir = repo(Some(ROCKET));
        git(
            dir.path(),
            &["config", "remote.origin.url", &format!("{ROCKET}\r")],
            DATE,
        );
        assert!(matches!(
            untrusted(&dir, "HEAD").await.reason,
            UntrustedReason::ForeignOrigin { .. }
        ));
    }

    #[tokio::test]
    async fn the_first_origin_url_decides() {
        // `git fetch` uses the first URL; the others are push-only.
        let dir = repo(Some("https://github.com/jay23606/wp-rocket"));
        git(
            dir.path(),
            &["remote", "set-url", "--add", "origin", ROCKET],
            DATE,
        );
        assert!(matches!(
            untrusted(&dir, "HEAD").await.reason,
            UntrustedReason::ForeignOrigin { .. }
        ));
    }

    /// Checks trust of `sha` in an already opened `repo` for `wp-rocket`.
    async fn trust_sha(repo: &LocalRepo, sha: &str) -> Result<LocalTrust> {
        let registry = ProjectRegistry::with_known_projects();
        let rocket = registry.get("wp-rocket").expect("wp-rocket is registered");
        repo.trust(rocket, sha).await
    }

    #[tokio::test]
    async fn only_a_full_sha_is_accepted() {
        let dir = repo(Some(ROCKET));
        let repo = LocalRepo::open(dir.path()).await.expect("open");
        let head = sha(&dir, "HEAD");
        for bad in [&head[..7], "", "HEAD", &format!("{head}0")] {
            let got = trust_sha(&repo, bad).await;
            assert!(matches!(got, Err(Error::Git(_))), "{bad}: {got:?}");
        }
        let upper = trust_sha(&repo, &head.to_uppercase()).await;
        assert_eq!(upper.expect("trust"), LocalTrust::Trusted);
    }

    #[tokio::test]
    async fn an_unreadable_config_is_an_error_not_trusted() {
        let dir = repo(Some(ROCKET));
        let repo = LocalRepo::open(dir.path()).await.expect("open");
        let head = sha(&dir, "HEAD");
        std::fs::write(dir.path().join(".git/config"), "[broken\n").expect("write");
        let got = trust_sha(&repo, &head).await;
        assert!(matches!(got, Err(Error::Git(_))), "{got:?}");
    }

    #[tokio::test]
    async fn a_vanished_repository_is_an_error_not_trusted() {
        let dir = repo(Some(ROCKET));
        let repo = LocalRepo::open(dir.path()).await.expect("open");
        let head = sha(&dir, "HEAD");
        std::fs::remove_dir_all(dir.path()).expect("remove repo");
        let got = trust_sha(&repo, &head).await;
        assert!(matches!(got, Err(Error::Git(_))), "{got:?}");
    }

    #[tokio::test]
    async fn checking_trust_never_writes_to_the_repository() {
        let dir = repo(Some(ROCKET));
        pr_checkout(&dir, "x", "HEAD", "refs/pull/7/head");
        // A stat-dirty file: the case an index refresh would rewrite.
        std::fs::write(dir.path().join("f"), "two").expect("touch");
        let before = snapshot(dir.path());
        let _ = trust_of(&dir, "HEAD").await.expect("trust");
        let _ = trust_of(&dir, "HEAD~1").await.expect("trust");
        assert_eq!(before, snapshot(dir.path()));
    }

    /// `.git/index` bytes and mtime, `.git/config` bytes, and every path
    /// under `.git` (a new lock, ref or log would show).
    fn snapshot(repo: &Path) -> (Vec<u8>, std::time::SystemTime, Vec<u8>, Vec<PathBuf>) {
        let index = repo.join(".git/index");
        let mtime = std::fs::metadata(&index)
            .and_then(|m| m.modified())
            .expect("mtime");
        (
            std::fs::read(&index).expect("index"),
            mtime,
            std::fs::read(repo.join(".git/config")).expect("config"),
            tree(&repo.join(".git")),
        )
    }

    /// Every path under `dir`, sorted.
    fn tree(dir: &Path) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                paths.extend(tree(&path));
            }
            paths.push(path);
        }
        paths.sort();
        paths
    }
}

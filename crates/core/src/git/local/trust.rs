//! Whether a [`LocalRepo`] holds the project's own code (plan §4.1, D10).
//!
//! Building runs the repository's scripts as the user, so a local build of
//! code that may not come from the registry repository needs the caller's
//! approval ([`crate::ensure_local_approved`]). [`LocalRepo::trust`] calls a
//! repository untrusted when:
//!
//! | Check | Reason |
//! |---|---|
//! | `remote.origin.url` is not set | [`UntrustedReason::NoOrigin`] |
//! | `origin` (after `insteadOf`) is not `github.com/<owner>/<repo>` | [`UntrustedReason::ForeignOrigin`] |
//! | a local branch at the built commit tracks `refs/pull/<N>/head` (`gh pr checkout` of a PR) | [`UntrustedReason::PullRequestCheckout`] |
//!
//! Only `origin` counts (fork clones usually also have `upstream` = the
//! registry repository). The decisions are pure and git-free
//! ([`parse_repo_url`], [`origin_matches`], [`pr_checkout_for`]); git is only
//! read, through [`git_in`] (`GIT_OPTIONAL_LOCKS=0`), and any failed read is
//! an error, never "trusted".
//!
//! A heuristic, not a security boundary: fork code fetched by hand without
//! tracking, merged into another branch, or an older commit of a PR branch is
//! not detected.

use std::fmt;
use std::path::PathBuf;

use super::{LocalRepo, git_in};
use crate::commands::trust::is_full_sha;
use crate::projects::Project;
use crate::{Error, Result};
use apvm_sites::printable;

/// The host every registry repository lives on.
const REGISTRY_HOST: &str = "github.com";

/// URL schemes whose `host/owner/repo` names a GitHub-style repository.
/// `http` (unauthenticated transport), `file` and anything else are refused.
const URL_SCHEMES: [&str; 3] = ["https", "ssh", "git"];

/// The `git config` exit status for a key (or regexp) with no value.
const CONFIG_NOT_FOUND: i32 = 1;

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
    /// (userinfo, query, fragment); `None` when there is no `origin`.
    pub origin: Option<String>,
    /// Why it is untrusted.
    pub reason: UntrustedReason,
}

/// Why a local repository is untrusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UntrustedReason {
    /// No `origin` remote.
    NoOrigin,
    /// `origin` is not the project's registry repository (or its URL could
    /// not be read as `host/owner/repo`).
    ForeignOrigin {
        /// `origin`'s URL, without credentials.
        url: String,
    },
    /// A local branch at the built commit tracks a GitHub PR ref, as
    /// `gh pr checkout` sets up for a fork PR.
    PullRequestCheckout {
        /// The branch name.
        branch: String,
        /// The PR number.
        pr: u64,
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
                "is not a clone of the project's repository (origin: {})",
                printable(url)
            ),
            Self::PullRequestCheckout { branch, pr } => write!(
                f,
                "has branch '{}' checked out from PR #{pr}, which may come from a fork",
                printable(branch)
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
    /// * `project` - The project being built (its `owner`/`repo` name the
    ///   registry repository).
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
        let url = self.origin_url().await?;
        let shown = display_url(&url);
        if !origin_matches(parse_repo_url(&url).as_ref(), project) {
            let reason = UntrustedReason::ForeignOrigin { url: shown.clone() };
            return Ok(self.untrusted(Some(shown), reason));
        }
        let (branches, merges) = (self.branch_tips().await?, self.branch_merges().await?);
        Ok(match pr_checkout_for(sha, &branches, &merges) {
            Some((branch, pr)) => {
                let reason = UntrustedReason::PullRequestCheckout { branch, pr };
                self.untrusted(Some(shown), reason)
            }
            None => LocalTrust::Trusted,
        })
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

    /// `origin`'s fetch URL with `url.<base>.insteadOf` applied, from
    /// `ls-remote --get-url` (no network); the first URL when there are
    /// several, as `git fetch` uses.
    ///
    /// # Errors
    /// [`Error::Git`] when git fails.
    async fn origin_url(&self) -> Result<String> {
        let out = git_in(&self.root, &["ls-remote", "--get-url", "origin"]).await?;
        if !out.status.success() {
            return Err(read_failed("git ls-remote --get-url origin", &out));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.strip_suffix('\n').unwrap_or(&text);
        Ok(line.strip_suffix('\r').unwrap_or(line).to_owned())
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

    /// Every `branch.<name>.merge` value, from `config -z --get-regexp`.
    ///
    /// # Errors
    /// [`Error::Git`] when git fails other than "none set", or prints a
    /// record it should not.
    async fn branch_merges(&self) -> Result<Vec<(String, String)>> {
        let args = ["config", "-z", "--get-regexp", r"^branch\..*\.merge$"];
        let out = git_in(&self.root, &args).await?;
        match out.status.code() {
            Some(0) => parse_branch_merges(&String::from_utf8_lossy(&out.stdout))
                .ok_or_else(|| Error::Git("unexpected git config --get-regexp output".into())),
            Some(CONFIG_NOT_FOUND) => Ok(Vec::new()),
            _ => Err(read_failed("git config --get-regexp branch.*.merge", &out)),
        }
    }
}

/// [`Error::Git`] for a failed read, with git's stderr escaped.
fn read_failed(command: &str, out: &std::process::Output) -> Error {
    Error::Git(format!(
        "{command} failed while checking the repository's origin: {}",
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

/// Parses `config -z --get-regexp` records `branch.<name>.merge\n<value>\0`.
/// The name is what lies between the `branch.` prefix and `.merge` suffix,
/// so dotted names (`release.1.x`) stay whole. A key set without a value
/// (`merge` alone, a boolean) names no ref and is skipped.
///
/// # Returns
/// `(name, merge ref)` pairs, or `None` for a key of any other shape.
fn parse_branch_merges(stdout: &str) -> Option<Vec<(String, String)>> {
    let mut merges = Vec::new();
    for record in stdout.split('\0').filter(|r| !r.is_empty()) {
        let Some((key, value)) = record.split_once('\n') else {
            continue;
        };
        let name = key.strip_prefix("branch.")?.strip_suffix(".merge")?;
        merges.push((name.to_owned(), value.to_owned()));
    }
    Some(merges)
}

/// Reads a git remote URL as `host/owner/repo` (ASCII-lowercased).
///
/// Accepted: `https://`, `ssh://` and `git://` URLs with an optional user
/// (and password) and port, and scp-style `[user@]host:owner/repo`; the repo
/// may end in `.git`, the URL in one `/`. Refused (`None`): any other scheme
/// (`file://`, `http://`), local paths, empty parts, extra path segments,
/// whitespace, control or percent-encoded characters, and names with
/// characters GitHub does not allow.
///
/// # Arguments
/// * `url` - The URL as git prints it.
pub(crate) fn parse_repo_url(url: &str) -> Option<RepoId> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let (host, path) = match lower.split_once("://") {
        Some((scheme, rest)) => {
            if !URL_SCHEMES.contains(&scheme) {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            (url_host(authority)?, path)
        }
        None => {
            let (authority, path) = lower.split_once(':')?;
            (scp_host(authority)?, path)
        }
    };
    let (owner, repo) = owner_and_repo(path)?;
    Some(RepoId {
        host: host.to_owned(),
        owner: owner.to_owned(),
        repo: repo.to_owned(),
    })
}

/// The host of a URL authority `[userinfo@]host[:port]`.
fn url_host(authority: &str) -> Option<&str> {
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.split_once(':') {
        Some((host, port)) => is_port(port).then_some(host)?,
        None => host_port,
    };
    is_host(host).then_some(host)
}

/// The host of an scp-style `[user@]host` (no port in this form).
fn scp_host(authority: &str) -> Option<&str> {
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    is_host(host).then_some(host)
}

/// Whether `port` is 1–5 ASCII digits.
fn is_port(port: &str) -> bool {
    (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit())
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

/// Whether `origin` is the project's registry repository:
/// `github.com/<owner>/<repo>`, ignoring ASCII case. Any other host
/// (`www.github.com`, GitHub Enterprise, `ssh.github.com`) or an unparsed
/// URL (`None`) does not match: a false prompt is safe, a false trust is not.
///
/// # Arguments
/// * `origin` - `origin` as [`parse_repo_url`] read it.
/// * `project` - The project being built.
pub(crate) fn origin_matches(origin: Option<&RepoId>, project: &Project) -> bool {
    origin.is_some_and(|id| {
        id.host == REGISTRY_HOST
            && id.owner.eq_ignore_ascii_case(&project.owner)
            && id.repo.eq_ignore_ascii_case(&project.repo)
    })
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
    branches
        .iter()
        .filter(|(_, tip)| tip.eq_ignore_ascii_case(sha))
        .find_map(|(name, _)| {
            merges
                .iter()
                .filter(|(merge_branch, _)| merge_branch == name)
                .find_map(|(_, merge)| pull_request_number(merge))
                .map(|pr| (name.clone(), pr))
        })
}

/// The PR number of a GitHub PR ref, `refs/pull/<N>/head` (what
/// `gh pr checkout` tracks) or `refs/pull/<N>/merge`; `N` must be decimal
/// digits and not zero.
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

/// A remote URL safe to show and return: userinfo (`user:token@`), query and
/// fragment removed. For `scheme://` URLs everything up to the **last** `@`
/// after the scheme goes (a password may itself contain `/` or `@`), so a
/// path containing `@` is cut too: secrecy over fidelity. scp-style
/// `user@host:path` loses the user. Not escaped: escape when displaying.
///
/// # Arguments
/// * `url` - The URL as git printed it.
pub(crate) fn display_url(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    if let Some((scheme, rest)) = url.split_once("://") {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, after)| after);
        return format!("{scheme}://{rest}");
    }
    match url.split_once(':') {
        Some((authority, path)) if !authority.contains('/') => {
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            format!("{host}:{path}")
        }
        _ => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testutil::{git, git_stdout};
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
            "https://u:p@ss@github.com/wp-media/wp-rocket",
            "https://github.com:443/wp-media/wp-rocket",
            "HTTPS://GitHub.COM/WP-Media/WP-Rocket.GIT",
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
            "u:p@github.com:wp-media/wp-rocket",
            ":wp-media/wp-rocket",
        ] {
            assert_eq!(parse_repo_url(url), None, "{url:?}");
        }
    }

    #[test]
    fn origin_matches_only_the_registry_repository_on_github() {
        with_rocket(|rocket| {
            let cases = [
                (id("github.com", "wp-media", "wp-rocket"), true),
                (
                    parse_repo_url("git@GitHub.com:WP-Media/WP-Rocket.git"),
                    true,
                ),
                (id("github.com", "jay23606", "wp-rocket"), false),
                (id("github.com", "wp-media", "imagify-plugin"), false),
                (id("gitlab.com", "wp-media", "wp-rocket"), false),
                (id("www.github.com", "wp-media", "wp-rocket"), false),
                (id("github.example.com", "wp-media", "wp-rocket"), false),
                (None, false),
            ];
            for (origin, expected) in cases {
                assert_eq!(
                    origin_matches(origin.as_ref(), rocket),
                    expected,
                    "{origin:?}"
                );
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
            parse_branch_merges(out),
            Some(pairs(&[
                ("release.1.x", "refs/pull/7/head"),
                ("Up", "refs/heads/u"),
            ]))
        );
        assert_eq!(parse_branch_merges(""), Some(vec![]));
        assert_eq!(parse_branch_merges("core.merge\nx\0"), None);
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
    fn display_url_removes_credentials() {
        let cases = [
            (
                "https://user:ghp_secret@github.com/a/b.git",
                "https://github.com/a/b.git",
            ),
            ("https://u:p/w@ss@github.com/a/b", "https://github.com/a/b"),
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
            "is not a clone of the project's repository (origin: https://x/\\u{1b}[31m)"
        );
        let pr = UntrustedReason::PullRequestCheckout {
            branch: "x\u{7}".into(),
            pr: 7,
        };
        assert_eq!(
            pr.to_string(),
            "has branch 'x\\u{7}' checked out from PR #7, which may come from a fork"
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
        let url = format!("file://{}", source.path().display());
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

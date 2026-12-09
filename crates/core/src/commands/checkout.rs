//! Checking out a resolved reference in a fresh clone, by its exact kind
//! and verified, for registry builds and builds from another GitHub
//! repository (where every checkout is pinned to the resolved commit,
//! plan S11).

use crate::build::progress::{BuildEvent, ProgressReporter};
use crate::commands::build::short_sha;
use crate::commands::build_target::OtherRepo;
use crate::commands::from_repo;
use crate::error::{Error, Result};
use crate::git::{BuildWorkspace, RefSource, Repository, ResolvedRef, expand_commit, is_full_sha};

/// Check out exactly what `resolved` names in a fresh clone.
///
/// A bare `git checkout <name>` prefers a tag over a same-named branch that
/// exists only on origin, so `branch:v1.0` would build tag `v1.0`'s commit.
/// Branches and tags are therefore checked out by their fully qualified
/// refs. A commit is first expanded among the clone's commit objects (never
/// refs): its pre-clone resolution trusts the input unverified when the
/// GitHub API is unavailable, and `git checkout deadbeef` would otherwise
/// build a branch or tag of that name. A PR is checked out from
/// `refs/pull/<N>/head`, never by its head branch name
/// ([`checkout_pull_request`]). Commit and PR checkouts are verified
/// ([`Repository::verify_head`]); a registry branch or tag may
/// legitimately move between resolving and fetching, so it is not pinned.
///
/// For another repository (`other`, plan S11) **every** checkout is
/// pinned to the resolved commit and verified: a branch, tag or commit by
/// [`checkout_pinned`], any PR (same-repo or not) without the moved-tip
/// fallback ([`PrPin::OtherRepo`]); a missing or unknown commit is an
/// error, never the moved tip.
///
/// # Arguments
///
/// * `workspace` - The workspace holding the cloned (and fetched) repository
///   (its token authenticates the PR fetch)
/// * `resolved` - The reference resolved before cloning
/// * `other` - The other repository being built (`None`: the registry's)
/// * `reporter` - Receives the warning when a same-repo PR moved
///
/// # Errors
///
/// [`Error::Git`] when the repository is not cloned, the ref is missing,
/// the checkout fails, HEAD is not the commit to build, or (another
/// repository) the resolved commit is unknown or not in the clone.
pub(crate) async fn checkout_resolved_on(
    workspace: &BuildWorkspace,
    resolved: &ResolvedRef,
    other: Option<&OtherRepo>,
    reporter: &dyn ProgressReporter,
) -> Result<()> {
    let repo = workspace.cloned_repository("checkout_resolved()")?;
    match (&resolved.source, other) {
        (RefSource::PullRequest(number), _) => {
            let head_sha = resolved.commit_sha.as_deref();
            let pin = PrPin::of(resolved.fork.is_some(), other);
            checkout_pull_request(workspace, *number, head_sha, pin, reporter).await
        }
        (_, Some(other)) => checkout_pinned(repo, resolved, other).await,
        (RefSource::Branch(_), None) => repo.checkout_origin_branch(&resolved.git_ref).await,
        (RefSource::Tag(_), None) => repo.checkout_tag(&resolved.git_ref).await,
        (RefSource::Commit(_), None) => {
            let full_sha = expand_commit(repo.path(), &resolved.git_ref).await?;
            repo.checkout_detached(&full_sha).await?;
            repo.verify_head(&full_sha).await
        }
        // Releases are downloaded, never cloned; kept total for safety.
        (RefSource::Release(_), None) => repo.checkout(&resolved.git_ref).await,
    }
}

/// Check out the resolved commit of a branch, tag or commit of another
/// repository detached, and verify HEAD (plan S11): the approval binds
/// that commit, so a ref that moved since it was resolved builds the
/// resolved commit when the clone still has it, and fails otherwise.
///
/// # Arguments
///
/// * `repo` - The clone, fetched
/// * `resolved` - The reference resolved before cloning
/// * `other` - The repository being built
///
/// # Errors
///
/// [`Error::Git`] when the resolved commit is unknown ([`pinned_sha`]),
/// not in the clone ([`not_in_clone`]), or HEAD ends elsewhere.
async fn checkout_pinned(
    repo: &Repository,
    resolved: &ResolvedRef,
    other: &OtherRepo,
) -> Result<()> {
    let sha = pinned_sha(resolved, other)?;
    if !repo.has_commit(sha).await? {
        return Err(not_in_clone(resolved, sha));
    }
    repo.checkout_detached(sha).await?;
    repo.verify_head(sha).await
}

/// The full commit SHA a pinned checkout builds: `resolved`'s commit.
///
/// # Arguments
///
/// * `resolved` - The reference resolved before cloning
/// * `other` - The repository being built (named in the error)
///
/// # Errors
///
/// [`from_repo::unpinned`] when the commit is unknown or not a full SHA
/// (never built: nothing binds it).
pub(crate) fn pinned_sha<'r>(resolved: &'r ResolvedRef, other: &OtherRepo) -> Result<&'r str> {
    match resolved.commit_sha.as_deref() {
        Some(sha) if is_full_sha(sha) => Ok(sha),
        _ => Err(from_repo::unpinned(&resolved.source.description(), other)),
    }
}

/// The [`Error::Git`] for a pinned ref whose resolved commit `sha` the
/// clone lacks, worded by kind: a branch or tag moved (e.g. a force push)
/// since it was resolved; a commit is reachable from none of the clone's
/// branches or tags.
///
/// # Arguments
///
/// * `resolved` - The reference resolved before cloning
/// * `sha` - Its resolved full commit SHA
pub(crate) fn not_in_clone(resolved: &ResolvedRef, sha: &str) -> Error {
    let what = apvm_sites::printable(&resolved.source.description());
    let why = match resolved.source {
        RefSource::Branch(_) | RefSource::Tag(_) => format!(
            "{what} moved since it was resolved: the clone doesn't contain resolved commit {}",
            short_sha(sha)
        ),
        _ => format!(
            "{what} isn't in the clone (not reachable from the repository's branches or tags)"
        ),
    };
    Error::Git(format!(
        "{why}; a build from another repository builds only the commit it was resolved (and \
         approved) at: re-run to resolve it again"
    ))
}

/// Why a PR checkout is pinned to its resolved head, with no fallback to
/// the fetched tip when that head is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrPin<'a> {
    /// A fork PR (trusted owner or not): its approval binds the head.
    Fork,
    /// Any PR of this other repository (plan S11).
    OtherRepo(&'a OtherRepo),
}

impl<'a> PrPin<'a> {
    /// The pin of a PR from a fork (`is_fork`) or in another repository
    /// (`other`); `None` for a same-repo PR of the registry repository.
    ///
    /// # Arguments
    ///
    /// * `is_fork` - Whether the PR comes from a fork
    /// * `other` - The other repository being built, if any
    pub(crate) fn of(is_fork: bool, other: Option<&'a OtherRepo>) -> Option<Self> {
        match (is_fork, other) {
            (true, _) => Some(Self::Fork),
            (false, Some(other)) => Some(Self::OtherRepo(other)),
            (false, None) => None,
        }
    }

    /// What builds only its resolved head, for messages.
    fn subject(self) -> &'static str {
        match self {
            Self::Fork => "a fork PR",
            Self::OtherRepo(_) => "a PR of another repository",
        }
    }
}

/// Check out PR `number` detached, from `refs/pull/<N>/head` (which GitHub
/// keeps on the base repo for every PR: fork or not, open, closed or
/// merged, branch deleted or not), and verify HEAD.
///
/// Fetches the head ref ([`BuildWorkspace::fetch_pull_request`]), picks the
/// commit ([`pull_request_target`]), checks it out and verifies HEAD is that
/// commit, so nothing is built from a lookalike.
///
/// # Arguments
///
/// * `workspace` - The workspace holding the cloned repository
/// * `number` - The PR number
/// * `head_sha` - The PR's head commit as resolved (and, for a fork,
///   approved), when known
/// * `pin` - Why the PR builds only `head_sha` (`None`: a same-repo PR of
///   the registry repository, which may fall back to the fetched tip)
/// * `reporter` - Receives the warning when a same-repo PR moved
///
/// # Errors
///
/// [`Error::Git`] when the fetch or checkout fails, when a pinned PR's
/// `head_sha` is not available (never build an unapproved commit), or when
/// HEAD is not the picked commit.
async fn checkout_pull_request(
    workspace: &BuildWorkspace,
    number: u64,
    head_sha: Option<&str>,
    pin: Option<PrPin<'_>>,
    reporter: &dyn ProgressReporter,
) -> Result<()> {
    workspace.fetch_pull_request(number).await?;
    let repo = workspace.cloned_repository("checkout_pull_request()")?;
    let target = pull_request_target(repo, number, head_sha, pin, reporter).await?;
    repo.checkout_detached(&target).await?;
    repo.verify_head(&target).await
}

/// The commit to build for PR `number` once its head ref is fetched:
/// `head_sha` when the clone has it; otherwise, for an unpinned same-repo
/// PR only, the fetched head (`refs/apvm/pull/<N>`), with a
/// [`BuildEvent::Warning`] when `head_sha` was known (the PR moved since
/// it was resolved, or GitHub's ref lags behind its API). A pinned PR (any
/// fork PR, trusted owner or not, and any PR of another repository)
/// builds only its resolved head: a missing or unknown one is an error.
///
/// # Arguments
///
/// * `repo` - The clone, with the PR's head ref fetched
/// * `number` - The PR number
/// * `head_sha` - The PR's head commit as resolved, when known
/// * `pin` - Why the PR builds only `head_sha`, if it does
/// * `reporter` - Receives the warning
///
/// # Returns
///
/// The full SHA to check out.
///
/// # Errors
///
/// [`Error::Git`] when `head_sha` is not a full SHA, when a pinned PR's
/// `head_sha` is unknown or missing from the clone (its approval is bound
/// to that commit; an unpinned head is never built), or when the fetched
/// ref names no commit.
async fn pull_request_target(
    repo: &Repository,
    number: u64,
    head_sha: Option<&str>,
    pin: Option<PrPin<'_>>,
    reporter: &dyn ProgressReporter,
) -> Result<String> {
    // Defense in depth: `execute` already refused this
    // (`refuse_unpinned_fork`, `from_repo::refuse_unpinned_target`).
    if let (Some(pin), None) = (pin, head_sha) {
        return Err(unpinned_pr(number, pin));
    }
    if let Some(sha) = head_sha {
        if repo.has_commit(sha).await? {
            return Ok(sha.to_string());
        }
        if let Some(pin) = pin {
            return Err(Error::Git(format!(
                "PR #{number}: the fetched refs/pull/{number}/head doesn't contain resolved \
                 commit {} (the PR was pushed to, or GitHub hasn't updated the ref yet); {} \
                 builds only the commit it was resolved and approved at: re-run to resolve \
                 it again",
                short_sha(sha),
                pin.subject()
            )));
        }
    }
    let tip = repo.commit_of(&Repository::pull_head_ref(number)).await?;
    if head_sha.is_some() {
        reporter.report(&BuildEvent::Warning(format!(
            "PR #{number} moved since it was resolved; building its current head {}",
            short_sha(&tip)
        )));
    }
    Ok(tip)
}

/// The [`Error::Git`] for pinned PR `number` whose head commit is
/// unknown: it can't be pinned, so it is never built.
///
/// # Arguments
///
/// * `number` - The PR number
/// * `pin` - Why it is pinned
fn unpinned_pr(number: u64, pin: PrPin<'_>) -> Error {
    match pin {
        PrPin::Fork => unpinned_fork(number),
        PrPin::OtherRepo(other) => from_repo::unpinned(&format!("PR #{number}"), other),
    }
}

/// The [`Error::Git`] for fork PR `number` whose head commit is unknown:
/// it can't be pinned, so it is never built.
///
/// # Arguments
///
/// * `number` - The PR number
pub(crate) fn unpinned_fork(number: u64) -> Error {
    Error::Git(format!(
        "PR #{number} comes from a fork and its head commit is unknown; a fork PR \
         builds only the commit it was resolved at, so it is not built"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "c45bc8f0e1d2c3b4a5968778695a4b3c2d1e0f9a";

    /// `source` resolved at [`SHA`].
    fn resolved(source: RefSource) -> ResolvedRef {
        ResolvedRef {
            input: "x".to_string(),
            source,
            git_ref: "x".to_string(),
            commit_sha: Some(SHA.to_string()),
            fork: None,
        }
    }

    #[test]
    fn a_commit_missing_from_the_clone_is_not_said_to_have_moved() {
        let commit = not_in_clone(&resolved(RefSource::Commit(SHA.into())), SHA).to_string();
        assert_eq!(
            commit,
            "Git error: commit c45bc8f isn't in the clone (not reachable from the repository's \
             branches or tags); a build from another repository builds only the commit it was \
             resolved (and approved) at: re-run to resolve it again"
        );
        for source in [RefSource::Branch("b".into()), RefSource::Tag("t".into())] {
            let moved = not_in_clone(&resolved(source.clone()), SHA).to_string();
            assert!(
                moved.contains(
                    " moved since it was resolved: the clone doesn't contain resolved \
                                commit c45bc8f;"
                ),
                "{source:?}: {moved}"
            );
        }
    }

    #[test]
    fn an_unpinned_pr_names_its_reason() {
        let other = OtherRepo {
            full_name: "o/r".to_string(),
            trusted: true,
        };
        assert_eq!(
            unpinned_pr(7, PrPin::Fork).to_string(),
            unpinned_fork(7).to_string()
        );
        assert_eq!(
            unpinned_pr(7, PrPin::OtherRepo(&other)).to_string(),
            from_repo::unpinned("PR #7", &other).to_string()
        );
    }
}

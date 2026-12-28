//! Trust gate for code that does not come from a project's registry
//! repository.
//!
//! Building runs the repository's own scripts (`composer install`, npm
//! scripts, `bin/build-zip.sh`) on this machine with the user's permissions.
//! Registry repositories (and their same-repo PRs, branches, tags and
//! commits) are trusted, and so is every other `github.com` repository of
//! the registry repository's owner ([`is_trusted_owner`], plan S16): a fork
//! PR whose head repository it owns ([`mark_trusted_owner`]) and a local
//! clone of one. Any other fork PR ([`ensure_fork_approved`]), an
//! untrusted local repository ([`ensure_local_approved`], see
//! [`LocalRepo::trust`](crate::git::LocalRepo::trust)) and another owner's
//! GitHub repository ([`ensure_source_repo_approved`]) are not, so they are
//! built only when the caller approved them ([`ForkApproval`]), and then
//! without the credential variables in the build commands' environment
//! ([`CREDENTIAL_ENV_VARS`]).
//!
//! A build in a container passes the same gates: its scripts do not reach this
//! machine's files, but the network, and the sites that get the zip. Only the
//! refusal is worded for it ([`Error::ForkNotApproved`]'s `in_container`).
//!
//! Approved untrusted builds are never stored in the artifact cache: the
//! cache is keyed by project, commit and version only, so a stored fork
//! build could later be served as `commit:<sha>` (no fork, no gate) or
//! reused, unapproved.
//!
//! Approvals are never stored: each request carries its own.

use serde_json::Value;

use crate::commands::build_target::OtherRepo;
use crate::error::{Error, Result};
use crate::git::{ForkInfo, LocalTrust, RefSource, ResolvedRef, is_full_sha};
use crate::projects::Project;

/// Environment variables removed from the build commands of untrusted code
/// (`BuildRunner::without_env`): well-known credentials such scripts could
/// use or send away. The GitHub tokens apvm itself reads (`GITHUB_TOKEN`,
/// `GH_TOKEN`) and GitHub Enterprise's (`GH_ENTERPRISE_TOKEN`,
/// `GITHUB_ENTERPRISE_TOKEN`), Composer's (`COMPOSER_AUTH`) and npm's
/// registry tokens (`NPM_TOKEN`, `NODE_AUTH_TOKEN`), and the SSH agent
/// (`SSH_AUTH_SOCK`), which also serves the site-deployment `ssh`
/// connections.
///
/// Not a sandbox: on the system such code still runs as the user. Every other
/// variable (cloud credentials included) and the user's files stay reachable:
/// SSH keys, `~/.apvm/config.json`, `~/.apvm/cache`, `gh`'s own login.
pub(crate) const CREDENTIAL_ENV_VARS: [&str; 8] = [
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "COMPOSER_AUTH",
    "NPM_TOKEN",
    "NODE_AUTH_TOKEN",
    SSH_AGENT_VAR,
];

/// The one of [`CREDENTIAL_ENV_VARS`] whose value is no secret: a path.
const SSH_AGENT_VAR: &str = "SSH_AUTH_SOCK";

/// The secrets in [`CREDENTIAL_ENV_VARS`], read from apvm's own environment:
/// what a build command may print and no output may show.
///
/// # Returns
///
/// The values set, with bytes that are not UTF-8 replaced as in captured
/// output, and the secrets inside each ([`secrets_in_json`]).
pub(crate) fn credential_env_values() -> Vec<String> {
    CREDENTIAL_ENV_VARS
        .iter()
        .filter(|name| **name != SSH_AGENT_VAR)
        .filter_map(std::env::var_os)
        .map(|value| value.to_string_lossy().into_owned())
        .flat_map(|value| {
            let inside = secrets_in_json(&value);
            std::iter::once(value).chain(inside)
        })
        .collect()
}

/// The fewest characters of a `username` that counts as a secret. Some
/// services take a licence key or a token there; a login (`wp-media`) is
/// shorter, and all over the output of a build.
const MIN_SECRET_USERNAME_CHARS: usize = 16;

/// The secrets inside a credential that is JSON, as `COMPOSER_AUTH` is
/// (`{"github-oauth": {"github.com": "<token>"}}`): a command may print one
/// of them on its own.
///
/// # Arguments
///
/// * `value` - The credential
///
/// # Returns
///
/// Every string in its arrays and objects, but a `username` shorter than
/// [`MIN_SECRET_USERNAME_CHARS`]. Also the last word of one with several: the
/// secret of a header (`Authorization: Bearer <token>`), which tools print
/// with another case or alone. None for a value that is not JSON, such as a
/// plain token.
fn secrets_in_json(value: &str) -> Vec<String> {
    /// Add the secrets of `value` to `found`.
    fn collect(value: Value, found: &mut Vec<String>) {
        match value {
            Value::String(text) => {
                let last = text.split_whitespace().next_back();
                found.extend(last.filter(|last| *last != text).map(String::from));
                found.push(text);
            }
            Value::Array(items) => items.into_iter().for_each(|item| collect(item, found)),
            Value::Object(fields) => fields
                .into_iter()
                .filter(|(key, field)| !is_login(key, field))
                .for_each(|(_, field)| collect(field, found)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    let mut found = Vec::new();
    if let Ok(value) = serde_json::from_str(value) {
        collect(value, &mut found);
    }
    found
}

/// Whether the field `key` holds a user name that is no secret, see
/// [`MIN_SECRET_USERNAME_CHARS`].
fn is_login(key: &str, field: &Value) -> bool {
    let short = |name: &str| name.chars().count() < MIN_SECRET_USERNAME_CHARS;
    key == "username" && field.as_str().is_some_and(short)
}

/// Whether, and for which commit, the caller approves building code that
/// does not come from the registry repository's owner: a fork PR whose
/// head repository another owner holds, or an untrusted local repository
/// (`--repo`).
///
/// Set on [`BuildRequest`](crate::BuildRequest) with `.fork_approval(..)`;
/// checked by the build pipeline before the cache and before anything is
/// cloned or run. Code from any `github.com` repository of the registry
/// owner (plan S16) needs none. [`WarmRequest`](crate::WarmRequest) keeps
/// the setter for API compatibility only: an untrusted fork PR warm is
/// always refused with [`Error::Cache`] (such builds are never cached).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ForkApproval {
    /// Not approved (default): such a build fails with
    /// [`Error::ForkNotApproved`], which names the commit to approve.
    #[default]
    Deny,
    /// Approved for exactly this commit: the full SHA (40 or 64 hex digits,
    /// either case; no prefix). Any other commit, or an unknown one, fails
    /// with [`Error::ForkApprovalStale`], so a push after approval is never
    /// built unapproved. A local build checks it strictly against the
    /// resolved commit, trusted repository or not, else
    /// [`Error::LocalApprovalStale`].
    Commit(String),
    /// Approved whatever the commit (scripts and CI that opted in).
    Any,
}

/// Refuse a fork PR the caller did not approve (see [`ForkApproval`]).
///
/// Pure: decides from the resolved reference alone. A reference without
/// [`ResolvedRef::fork`] (same-repo PR, branch, tag, commit, release) or
/// with a fork of the registry owner ([`ForkInfo::trusted_owner`], set by
/// the build right after resolving) always passes; a deleted fork or unknown
/// repository ids are an untrusted fork already (fail closed when
/// resolving).
///
/// # Arguments
///
/// * `resolved` - The reference resolved before cloning
/// * `approval` - The caller's approval
///
/// # Errors
///
/// - [`Error::ForkNotApproved`] for a fork PR and [`ForkApproval::Deny`],
///   worded for a build on the system.
/// - [`Error::ForkApprovalStale`] for a fork PR and a
///   [`ForkApproval::Commit`] that is not its full resolved SHA, or when
///   that SHA is unknown (the approval can't be bound to a commit).
/// - [`Error::Git`] for fork details on a non-PR reference (an invariant
///   violation, refused rather than built).
pub fn ensure_fork_approved(resolved: &ResolvedRef, approval: &ForkApproval) -> Result<()> {
    let Some(fork) = &resolved.fork else {
        return Ok(());
    };
    let RefSource::PullRequest(pr) = resolved.source else {
        return Err(Error::Git(format!(
            "refusing to build {}: it carries fork details but is not a PR",
            resolved.source.description()
        )));
    };
    if fork.trusted_owner {
        return Ok(());
    }
    let current = resolved.commit_sha.as_deref();
    match approval {
        ForkApproval::Any => Ok(()),
        ForkApproval::Commit(approved) if approves(approved, current) => Ok(()),
        ForkApproval::Commit(approved) => Err(Error::ForkApprovalStale {
            pr,
            approved: approved.clone(),
            current: current.map(str::to_string),
        }),
        ForkApproval::Deny => Err(not_approved(pr, fork, current)),
    }
}

/// Refuse an untrusted local repository the caller did not approve (see
/// [`ForkApproval`] and [`LocalRepo::trust`](crate::git::LocalRepo::trust)).
///
/// Pure. [`LocalTrust::Trusted`] always passes; an untrusted repository
/// passes with [`ForkApproval::Any`] or a [`ForkApproval::Commit`] of
/// exactly `sha` (full SHA, ASCII case ignored, as for fork PRs). With
/// uncommitted changes, `sha` is still `HEAD`'s commit: the edits are the
/// user's own.
///
/// # Arguments
///
/// * `trust` - The outcome of the trust check
/// * `sha` - The full commit SHA being built
/// * `approval` - The caller's approval
///
/// # Errors
///
/// [`Error::LocalRepoNotTrusted`] for an untrusted repository and
/// [`ForkApproval::Deny`] or a [`ForkApproval::Commit`] of another (or a
/// partial) SHA; it names the commit to approve and is worded for a build on
/// the system.
pub fn ensure_local_approved(trust: &LocalTrust, sha: &str, approval: &ForkApproval) -> Result<()> {
    let LocalTrust::Untrusted(repo) = trust else {
        return Ok(());
    };
    match approval {
        ForkApproval::Any => Ok(()),
        ForkApproval::Commit(approved) if approves(approved, Some(sha)) => Ok(()),
        ForkApproval::Commit(_) | ForkApproval::Deny => Err(Error::LocalRepoNotTrusted {
            path: repo.path.clone(),
            origin: repo.origin.clone(),
            reason: Box::new(repo.reason.clone()),
            commit: sha.to_string(),
            in_container: false,
        }),
    }
}

/// Refuse a build from another GitHub repository (build-sources C) the
/// caller did not approve (see [`ForkApproval`]).
///
/// Pure. A repository of a trusted owner (`other.trusted`, S16) always
/// passes; an untrusted one passes with [`ForkApproval::Any`] or a
/// [`ForkApproval::Commit`] of exactly the resolved full SHA (ASCII case
/// ignored, as for fork PRs). Covers only the repository: a fork PR inside
/// it is still [`ensure_fork_approved`]'s to check.
///
/// # Arguments
///
/// * `other` - The repository the code comes from
/// * `resolved` - The reference resolved in it, before cloning
/// * `approval` - The caller's approval
///
/// # Errors
///
/// - [`Error::SourceRepoNotTrusted`] for an untrusted repository and
///   [`ForkApproval::Deny`]; it names the commit to approve (`None` when
///   unknown).
/// - [`Error::SourceRepoApprovalStale`] for an untrusted repository and a
///   [`ForkApproval::Commit`] that is not the resolved full SHA, or when
///   that SHA is unknown (the approval can't be bound to a commit).
pub(crate) fn ensure_source_repo_approved(
    other: &OtherRepo,
    resolved: &ResolvedRef,
    approval: &ForkApproval,
) -> Result<()> {
    if other.trusted {
        return Ok(());
    }
    let current = resolved.commit_sha.as_deref();
    match approval {
        ForkApproval::Any => Ok(()),
        ForkApproval::Commit(approved) if approves(approved, current) => Ok(()),
        ForkApproval::Commit(approved) => Err(Error::SourceRepoApprovalStale {
            repo: other.full_name.clone(),
            approved: approved.clone(),
            current: current.map(str::to_string),
        }),
        ForkApproval::Deny => Err(Error::SourceRepoNotTrusted {
            repo: other.full_name.clone(),
            reference: resolved.input.clone(),
            commit: current.map(str::to_string),
            in_container: false,
        }),
    }
}

/// Whether the build must run without the credential variables
/// ([`CREDENTIAL_ENV_VARS`]): any untrusted fork PR ([`untrusted_fork`]),
/// approved or not.
///
/// # Arguments
///
/// * `resolved` - The reference being built
pub(crate) fn strips_credentials(resolved: &ResolvedRef) -> bool {
    untrusted_fork(resolved).is_some()
}

/// Whether a build of `resolved` may use the cache after checkout (partial
/// reuse) and be stored in it: never for an untrusted fork PR
/// ([`untrusted_fork`]). Cache keys (project + commit + version) hold no
/// trust, so a stored fork build would later be served unapproved (to
/// `commit:<sha>`, or by partial reuse). A fork of the registry owner is
/// trusted code, cached like a same-repo PR.
///
/// # Arguments
///
/// * `resolved` - The reference being built
pub(crate) fn is_cacheable(resolved: &ResolvedRef) -> bool {
    untrusted_fork(resolved).is_none()
}

/// The fork details of `resolved` when it is a fork PR whose head is not a
/// repository of the registry owner ([`ForkInfo::trusted_owner`] unset);
/// `None` for a trusted fork and for any non-fork reference.
///
/// # Arguments
///
/// * `resolved` - The reference being built
pub(crate) fn untrusted_fork(resolved: &ResolvedRef) -> Option<&ForkInfo> {
    resolved.fork.as_ref().filter(|fork| !fork.trusted_owner)
}

/// Mark a fork PR whose head repository belongs to the registry
/// repository's owner as trusted (plan S16), and any other fork as
/// untrusted: sets [`ForkInfo::trusted_owner`] from the head's `full_name`
/// as GitHub's API reported it ([`owner_of`], [`is_trusted_owner`]). A
/// deleted head repository (`None`) or a malformed name stays untrusted.
/// No-op for a reference without fork details.
///
/// Called by the build right after resolving, before any gate reads the
/// flag; it overwrites whatever value the reference carried.
///
/// # Arguments
///
/// * `resolved` - The resolved reference to mark
/// * `project` - The project being built (its `owner` is the trusted one)
pub(crate) fn mark_trusted_owner(resolved: &mut ResolvedRef, project: &Project) {
    if let Some(fork) = resolved.fork.as_mut() {
        fork.trusted_owner = fork
            .head_repo
            .as_deref()
            .and_then(owner_of)
            .is_some_and(|owner| is_trusted_owner(owner, project));
    }
}

/// Whether `owner` is the registry repository's owner ([`Project::owner`]):
/// the same GitHub login, ASCII case ignored (GitHub logins are
/// case-insensitive ASCII). An empty `owner` never matches. The caller
/// guarantees the repository is on `github.com` (the API's answer, or a
/// parsed URL's host).
///
/// # Arguments
///
/// * `owner` - A repository owner's login
/// * `project` - The project being built
pub(crate) fn is_trusted_owner(owner: &str, project: &Project) -> bool {
    !owner.is_empty() && owner.eq_ignore_ascii_case(&project.owner)
}

/// The owner of a GitHub `owner/repo` full name: exactly one `/`, with a
/// non-empty part on each side; `None` otherwise (never trusted).
///
/// # Arguments
///
/// * `full_name` - A repository's `owner/repo`, as GitHub's API names it
pub(crate) fn owner_of(full_name: &str) -> Option<&str> {
    let (owner, repo) = full_name.split_once('/')?;
    let well_formed = !owner.is_empty() && !repo.is_empty() && !repo.contains('/');
    well_formed.then_some(owner)
}

/// Whether an approval for `approved` covers the commit `current`: both the
/// same full SHA, compared ignoring ASCII case (hex digits name the same
/// object either way). A prefix, an unknown or a non-SHA `current` never
/// matches.
///
/// # Arguments
///
/// * `approved` - The approved commit, as the caller gave it
/// * `current` - The resolved head commit, when known
pub(crate) fn approves(approved: &str, current: Option<&str>) -> bool {
    current.is_some_and(|current| is_full_sha(current) && approved.eq_ignore_ascii_case(current))
}

/// The [`Error::ForkNotApproved`] for fork PR `pr` at `commit`.
///
/// # Arguments
///
/// * `pr` - The PR number
/// * `fork` - Where its code comes from
/// * `commit` - Its head commit, when known
fn not_approved(pr: u64, fork: &ForkInfo, commit: Option<&str>) -> Error {
    Error::ForkNotApproved {
        pr,
        head_repo: fork.head_repo.clone(),
        head_label: fork.head_label.clone(),
        commit: commit.map(str::to_string),
        in_container: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{UntrustedReason, UntrustedRepo};

    const SHA: &str = "c45bc8f0e1d2c3b4a5968778695a4b3c2d1e0f9a";
    const OTHER: &str = "a219de90e1d2c3b4a5968778695a4b3c2d1e0f9a";

    /// A resolved PR #9172 at `commit`, from a fork when `fork` is set.
    fn pr(fork: bool, commit: Option<&str>) -> ResolvedRef {
        ResolvedRef {
            input: "pr:9172".to_string(),
            source: RefSource::PullRequest(9172),
            git_ref: "jay23606:pr-go/9171".to_string(),
            commit_sha: commit.map(str::to_string),
            fork: fork.then(|| ForkInfo {
                head_repo: Some("jay23606/wp-rocket".to_string()),
                head_label: Some("jay23606:pr-go/9171".to_string()),
                trusted_owner: false,
            }),
        }
    }

    /// Every approval kind, for the cases where the outcome must not depend
    /// on it.
    fn every_approval() -> [ForkApproval; 5] {
        [
            ForkApproval::Deny,
            ForkApproval::Commit(SHA.to_string()),
            ForkApproval::Commit(OTHER.to_string()),
            ForkApproval::Commit("c45bc8f".to_string()),
            ForkApproval::Any,
        ]
    }

    /// What a gate outcome is, for table comparisons.
    #[derive(Debug, PartialEq)]
    enum Outcome {
        Pass,
        NotApproved,
        Stale,
    }

    fn outcome(resolved: &ResolvedRef, approval: &ForkApproval) -> Outcome {
        match ensure_fork_approved(resolved, approval) {
            Ok(()) => Outcome::Pass,
            Err(Error::ForkNotApproved { .. }) => Outcome::NotApproved,
            Err(Error::ForkApprovalStale { .. }) => Outcome::Stale,
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn the_default_approval_is_deny() {
        assert_eq!(ForkApproval::default(), ForkApproval::Deny);
    }

    #[test]
    fn a_same_repo_pr_passes_with_any_approval() {
        for approval in every_approval() {
            assert_eq!(outcome(&pr(false, Some(SHA)), &approval), Outcome::Pass);
            assert_eq!(outcome(&pr(false, None), &approval), Outcome::Pass);
        }
    }

    #[test]
    fn trusted_refs_pass_with_any_approval() {
        let refs = [
            RefSource::Branch("develop".to_string()),
            RefSource::Tag("v1.0.0".to_string()),
            RefSource::Commit(SHA.to_string()),
            RefSource::Release("v1.0.0".to_string()),
        ];
        for source in refs {
            let resolved = ResolvedRef {
                source,
                fork: None,
                ..pr(false, Some(SHA))
            };
            for approval in every_approval() {
                assert_eq!(outcome(&resolved, &approval), Outcome::Pass);
            }
        }
    }

    #[test]
    fn a_fork_pr_passes_only_with_its_full_sha_or_any() {
        let fork = pr(true, Some(SHA));
        let cases = [
            (ForkApproval::Deny, Outcome::NotApproved),
            (ForkApproval::Commit(SHA.to_string()), Outcome::Pass),
            (ForkApproval::Commit(SHA.to_uppercase()), Outcome::Pass),
            (ForkApproval::Commit(OTHER.to_string()), Outcome::Stale),
            (ForkApproval::Commit("c45bc8f".to_string()), Outcome::Stale),
            (ForkApproval::Commit(SHA[..39].to_string()), Outcome::Stale),
            (ForkApproval::Commit(format!("{SHA}0")), Outcome::Stale),
            (ForkApproval::Commit(format!(" {SHA}")), Outcome::Stale),
            (ForkApproval::Commit(String::new()), Outcome::Stale),
            (ForkApproval::Any, Outcome::Pass),
        ];
        for (approval, expected) in cases {
            assert_eq!(outcome(&fork, &approval), expected, "{approval:?}");
        }
    }

    #[test]
    fn a_fork_pr_without_a_head_sha_can_only_pass_with_any() {
        let fork = pr(true, None);
        assert_eq!(outcome(&fork, &ForkApproval::Deny), Outcome::NotApproved);
        assert_eq!(
            outcome(&fork, &ForkApproval::Commit(SHA.to_string())),
            Outcome::Stale
        );
        assert_eq!(outcome(&fork, &ForkApproval::Any), Outcome::Pass);
    }

    #[test]
    fn a_non_sha_head_never_matches_a_commit_approval() {
        // Equal strings, but not a full SHA: the approval can't be bound.
        let fork = pr(true, Some("c45bc8f"));
        let approval = ForkApproval::Commit("c45bc8f".to_string());
        assert_eq!(outcome(&fork, &approval), Outcome::Stale);
    }

    #[test]
    fn a_sha256_head_matches_its_full_sha() {
        let sha256 = "ab".repeat(32);
        let fork = pr(true, Some(&sha256));
        assert_eq!(
            outcome(&fork, &ForkApproval::Commit(sha256.clone())),
            Outcome::Pass
        );
    }

    #[test]
    fn a_deleted_fork_is_gated_and_named_as_unknown() {
        let mut fork = pr(true, Some(SHA));
        fork.fork = Some(ForkInfo {
            head_repo: None,
            head_label: None,
            trusted_owner: false,
        });
        let err = ensure_fork_approved(&fork, &ForkApproval::Deny).unwrap_err();
        assert!(matches!(
            &err,
            Error::ForkNotApproved { pr: 9172, head_repo: None, head_label: None, commit: Some(c), .. }
                if c == SHA
        ));
        assert!(
            err.to_string().contains("deleted or unknown repository"),
            "{err}"
        );
    }

    #[test]
    fn not_approved_carries_the_fork_and_the_commit_to_approve() {
        let err = ensure_fork_approved(&pr(true, Some(SHA)), &ForkApproval::Deny).unwrap_err();
        let Error::ForkNotApproved {
            pr,
            head_repo,
            head_label,
            commit,
            ..
        } = &err
        else {
            panic!("expected ForkNotApproved, got {err:?}");
        };
        assert_eq!(*pr, 9172);
        assert_eq!(head_repo.as_deref(), Some("jay23606/wp-rocket"));
        assert_eq!(head_label.as_deref(), Some("jay23606:pr-go/9171"));
        assert_eq!(commit.as_deref(), Some(SHA));
        assert_eq!(
            err.to_string(),
            "PR #9172 comes from a fork (jay23606:pr-go/9171), not from the project's \
             repository, and was not approved: building it would run that fork's own \
             scripts (npm, composer) on this machine with your permissions. \
             Commit: c45bc8f0e1d2c3b4a5968778695a4b3c2d1e0f9a"
        );
    }

    #[test]
    fn stale_names_both_commits() {
        let approval = ForkApproval::Commit(OTHER.to_string());
        let err = ensure_fork_approved(&pr(true, Some(SHA)), &approval).unwrap_err();
        assert_eq!(
            err.to_string(),
            "PR #9172 changed since it was approved (a219de9 → c45bc8f); \
             approve its current commit to build it"
        );
        let err = ensure_fork_approved(&pr(true, None), &approval).unwrap_err();
        assert!(err.to_string().contains("(a219de9 → unknown)"), "{err}");
    }

    #[test]
    fn fork_details_on_a_non_pr_reference_are_refused_whatever_the_approval() {
        let resolved = ResolvedRef {
            source: RefSource::Branch("develop".to_string()),
            ..pr(true, Some(SHA))
        };
        for approval in every_approval() {
            let err = ensure_fork_approved(&resolved, &approval).unwrap_err();
            assert!(matches!(err, Error::Git(_)), "{err:?}");
        }
    }

    #[test]
    fn only_fork_builds_strip_credentials() {
        assert!(strips_credentials(&pr(true, Some(SHA))));
        assert!(strips_credentials(&pr(true, None)));
        assert!(!strips_credentials(&pr(false, Some(SHA))));
    }

    /// An untrusted local repository at `/src/wp-rocket` for `reason`.
    fn untrusted(origin: Option<&str>, reason: UntrustedReason) -> LocalTrust {
        LocalTrust::Untrusted(UntrustedRepo {
            path: std::path::PathBuf::from("/src/wp-rocket"),
            origin: origin.map(str::to_string),
            reason,
        })
    }

    /// Every untrusted reason, with its origin.
    fn every_untrusted() -> [LocalTrust; 4] {
        let fork = "https://github.com/jay23606/wp-rocket";
        [
            untrusted(None, UntrustedReason::NoOrigin),
            untrusted(
                Some(fork),
                UntrustedReason::ForeignOrigin {
                    url: fork.to_string(),
                },
            ),
            untrusted(
                Some("https://github.com/wp-media/wp-rocket"),
                UntrustedReason::PullRequestCheckout {
                    branch: "x".to_string(),
                    pr: 7,
                },
            ),
            untrusted(
                Some("https://github.com/wp-media/wp-rocket"),
                UntrustedReason::ForeignTracking {
                    branch: "x".to_string(),
                    remote: "jay".to_string(),
                    url: fork.to_string(),
                },
            ),
        ]
    }

    #[test]
    fn a_trusted_local_repository_passes_with_any_approval() {
        for approval in every_approval() {
            assert!(ensure_local_approved(&LocalTrust::Trusted, SHA, &approval).is_ok());
        }
    }

    #[test]
    fn an_untrusted_local_repository_passes_only_with_its_full_sha_or_any() {
        let cases = [
            (ForkApproval::Deny, false),
            (ForkApproval::Commit(SHA.to_string()), true),
            (ForkApproval::Commit(SHA.to_uppercase()), true),
            (ForkApproval::Commit(OTHER.to_string()), false),
            (ForkApproval::Commit("c45bc8f".to_string()), false),
            (ForkApproval::Commit(format!(" {SHA}")), false),
            (ForkApproval::Commit(String::new()), false),
            (ForkApproval::Any, true),
        ];
        for trust in every_untrusted() {
            for (approval, passes) in &cases {
                match ensure_local_approved(&trust, SHA, approval) {
                    Ok(()) => assert!(passes, "{trust:?} {approval:?}"),
                    Err(Error::LocalRepoNotTrusted { .. }) => {
                        assert!(!passes, "{trust:?} {approval:?}")
                    }
                    Err(other) => panic!("unexpected error: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn a_non_sha_commit_never_matches_a_commit_approval() {
        let trust = untrusted(None, UntrustedReason::NoOrigin);
        let approval = ForkApproval::Commit("c45bc8f".to_string());
        assert!(ensure_local_approved(&trust, "c45bc8f", &approval).is_err());
    }

    #[test]
    fn local_not_trusted_carries_the_repository_and_the_commit_to_approve() {
        let [no_origin, foreign, pr, tracking] = every_untrusted();
        let err = ensure_local_approved(&foreign, SHA, &ForkApproval::Deny).unwrap_err();
        let Error::LocalRepoNotTrusted {
            path,
            origin,
            reason,
            commit,
            ..
        } = &err
        else {
            panic!("expected LocalRepoNotTrusted, got {err:?}");
        };
        assert_eq!(path, std::path::Path::new("/src/wp-rocket"));
        assert_eq!(
            origin.as_deref(),
            Some("https://github.com/jay23606/wp-rocket")
        );
        assert!(matches!(**reason, UntrustedReason::ForeignOrigin { .. }));
        assert_eq!(commit, SHA);
        assert_eq!(
            err.to_string(),
            "Local repository '/src/wp-rocket' is not a repository of the project's owner on \
             github.com (origin: https://github.com/jay23606/wp-rocket), and was not approved: building \
             it would run that code's own scripts (npm, composer) on this machine with your \
             permissions. Commit: c45bc8f0e1d2c3b4a5968778695a4b3c2d1e0f9a"
        );
        let shown = |trust: &LocalTrust| {
            ensure_local_approved(trust, SHA, &ForkApproval::Deny)
                .unwrap_err()
                .to_string()
        };
        assert!(
            shown(&no_origin)
                .starts_with("Local repository '/src/wp-rocket' has no 'origin' remote, and"),
            "{}",
            shown(&no_origin)
        );
        assert!(
            shown(&pr)
                .contains("has branch 'x' checked out from PR #7, which may come from a fork, and"),
            "{}",
            shown(&pr)
        );
        assert!(
            shown(&tracking).contains(
                "has branch 'x' tracking remote 'jay' (https://github.com/jay23606/wp-rocket), \
                 which is not a repository of the project's owner on github.com, and"
            ),
            "{}",
            shown(&tracking)
        );
    }

    #[test]
    fn local_not_trusted_escapes_repository_text() {
        let trust = LocalTrust::Untrusted(UntrustedRepo {
            path: std::path::PathBuf::from("/src/\u{1b}[2J"),
            origin: None,
            reason: UntrustedReason::PullRequestCheckout {
                branch: "\u{202e}x".to_string(),
                pr: 7,
            },
        });
        let shown = ensure_local_approved(&trust, SHA, &ForkApproval::Deny)
            .unwrap_err()
            .to_string();
        assert!(
            !shown.contains('\u{1b}') && !shown.contains('\u{202e}'),
            "{shown}"
        );
        assert!(shown.contains("'/src/\\u{1b}[2J'"), "{shown}");
    }

    #[test]
    fn fork_builds_are_never_cacheable() {
        assert!(!is_cacheable(&pr(true, Some(SHA))));
        assert!(!is_cacheable(&pr(true, None)));
        assert!(is_cacheable(&pr(false, Some(SHA))));
    }

    /// A project of `owner` (`<owner>/wp-rocket`).
    fn project_of(owner: &str) -> Project {
        Project {
            name: "wp-rocket".to_string(),
            repo_url: format!("https://github.com/{owner}/wp-rocket.git"),
            owner: owner.to_string(),
            repo: "wp-rocket".to_string(),
            default_branch: "develop".to_string(),
            is_private: false,
            has_releases: false,
            builder: Box::new(crate::build::plugins::WpRocketBuilder),
        }
    }

    /// A fork PR of [`pr`] whose head repository is `head_repo`, with
    /// `trusted_owner` as given.
    fn fork_of(head_repo: Option<&str>, trusted_owner: bool) -> ResolvedRef {
        let mut resolved = pr(true, Some(SHA));
        resolved.fork = Some(ForkInfo {
            head_repo: head_repo.map(str::to_string),
            head_label: Some("x:feature".to_string()),
            trusted_owner,
        });
        resolved
    }

    #[test]
    fn owner_of_needs_exactly_one_slash_between_non_empty_parts() {
        let cases = [
            ("wp-media/wp-rocket", Some("wp-media")),
            ("WP-Media/x", Some("WP-Media")),
            ("a/b", Some("a")),
            ("", None),
            ("wp-media", None),
            ("/wp-rocket", None),
            ("wp-media/", None),
            ("/", None),
            ("wp-media/wp-rocket/extra", None),
            ("wp-media//wp-rocket", None),
            ("a/b/", None),
        ];
        for (full_name, expected) in cases {
            assert_eq!(owner_of(full_name), expected, "{full_name:?}");
        }
    }

    #[test]
    fn is_trusted_owner_is_the_exact_login_ignoring_ascii_case() {
        let project = project_of("wp-media");
        let cases = [
            ("wp-media", true),
            ("WP-Media", true),
            ("WP-MEDIA", true),
            ("", false),
            ("wp-media-x", false),
            ("wp-mediax", false),
            ("xwp-media", false),
            ("wp-medi", false),
            ("wp_media", false),
            (" wp-media", false),
            ("wp-media ", false),
            // Not an ASCII case fold: a different login.
            ("wp-medİa", false),
        ];
        for (owner, expected) in cases {
            assert_eq!(is_trusted_owner(owner, &project), expected, "{owner:?}");
        }
        let ownerless = project_of("");
        assert!(!is_trusted_owner("", &ownerless), "empty never matches");
        assert!(!is_trusted_owner("wp-media", &ownerless));
    }

    #[test]
    fn mark_trusted_owner_trusts_only_a_head_repository_of_the_owner() {
        let project = project_of("wp-media");
        let cases = [
            (Some("wp-media/wp-rocket-ghsa-x"), true),
            (Some("WP-Media/other"), true),
            (Some("jay23606/wp-rocket"), false),
            (Some("wp-media-x/wp-rocket"), false),
            (Some("wp-media"), false),
            (Some("wp-media/a/b"), false),
            (Some("/wp-rocket"), false),
            // A deleted head repository stays untrusted.
            (None, false),
        ];
        for (head_repo, expected) in cases {
            // Recomputed whatever the reference carried.
            for carried in [false, true] {
                let mut resolved = fork_of(head_repo, carried);
                mark_trusted_owner(&mut resolved, &project);
                let fork = resolved.fork.as_ref().expect("still a fork");
                assert_eq!(fork.trusted_owner, expected, "{head_repo:?} {carried}");
                assert_eq!(fork.head_repo.as_deref(), head_repo, "nothing else changes");
            }
        }
        let mut same_repo = pr(false, Some(SHA));
        mark_trusted_owner(&mut same_repo, &project);
        assert_eq!(same_repo.fork, None, "no fork, nothing to mark");
    }

    #[test]
    fn a_fork_of_the_registry_owner_passes_the_gate_with_any_approval() {
        for approval in every_approval() {
            let trusted = fork_of(Some("wp-media/x"), true);
            assert_eq!(outcome(&trusted, &approval), Outcome::Pass, "{approval:?}");
            let mut unknown_head = trusted.clone();
            unknown_head.commit_sha = None;
            assert_eq!(outcome(&unknown_head, &approval), Outcome::Pass);
        }
        // The same fork, not marked: gated as before.
        let untrusted = fork_of(Some("wp-media/x"), false);
        assert_eq!(
            outcome(&untrusted, &ForkApproval::Deny),
            Outcome::NotApproved
        );
    }

    #[test]
    fn trusted_fork_details_on_a_non_pr_reference_are_still_refused() {
        let resolved = ResolvedRef {
            source: RefSource::Branch("develop".to_string()),
            ..fork_of(Some("wp-media/x"), true)
        };
        for approval in every_approval() {
            let err = ensure_fork_approved(&resolved, &approval).unwrap_err();
            assert!(matches!(err, Error::Git(_)), "{err:?}");
        }
    }

    #[test]
    fn a_fork_of_the_registry_owner_keeps_credentials_and_is_cacheable() {
        let trusted = fork_of(Some("wp-media/x"), true);
        assert!(!strips_credentials(&trusted));
        assert!(is_cacheable(&trusted));
        assert!(untrusted_fork(&trusted).is_none());
        let untrusted = fork_of(Some("wp-media/x"), false);
        assert!(strips_credentials(&untrusted));
        assert!(!is_cacheable(&untrusted));
        assert_eq!(untrusted_fork(&untrusted), untrusted.fork.as_ref());
        assert!(untrusted_fork(&pr(false, Some(SHA))).is_none());
    }

    /// `owner/repo` of another repository, trusted or not.
    fn other(trusted: bool) -> OtherRepo {
        OtherRepo {
            full_name: "jay23606/wp-rocket".to_string(),
            trusted,
        }
    }

    /// The gate's outcome for a repository's `resolved`, for
    /// table comparisons.
    fn source_outcome(
        other: &OtherRepo,
        resolved: &ResolvedRef,
        approval: &ForkApproval,
    ) -> Outcome {
        match ensure_source_repo_approved(other, resolved, approval) {
            Ok(()) => Outcome::Pass,
            Err(Error::SourceRepoNotTrusted { .. }) => Outcome::NotApproved,
            Err(Error::SourceRepoApprovalStale { .. }) => Outcome::Stale,
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn a_trusted_source_repo_passes_with_any_approval_even_unresolved() {
        // S16: a trusted owner needs no approval, whatever the reference.
        for commit in [Some(SHA), None] {
            for approval in every_approval() {
                let resolved = pr(false, commit);
                assert_eq!(
                    source_outcome(&other(true), &resolved, &approval),
                    Outcome::Pass,
                    "{commit:?} {approval:?}"
                );
            }
        }
        // It covers the repository only: a fork PR inside it stays gated.
        let fork = pr(true, Some(SHA));
        assert_eq!(
            source_outcome(&other(true), &fork, &ForkApproval::Deny),
            Outcome::Pass
        );
        assert_eq!(outcome(&fork, &ForkApproval::Deny), Outcome::NotApproved);
    }

    #[test]
    fn an_untrusted_source_repo_passes_only_with_its_full_sha_or_any() {
        let cases = [
            (ForkApproval::Deny, Outcome::NotApproved),
            (ForkApproval::Commit(SHA.to_string()), Outcome::Pass),
            (ForkApproval::Commit(SHA.to_uppercase()), Outcome::Pass),
            (ForkApproval::Commit(OTHER.to_string()), Outcome::Stale),
            (ForkApproval::Commit("c45bc8f".to_string()), Outcome::Stale),
            (ForkApproval::Commit(format!(" {SHA}")), Outcome::Stale),
            (ForkApproval::Commit(String::new()), Outcome::Stale),
            (ForkApproval::Any, Outcome::Pass),
        ];
        // Every ref kind is gated alike: same-repo PRs, branches and tags of
        // the repository are its code too.
        let refs = [
            RefSource::PullRequest(9172),
            RefSource::Branch("develop".to_string()),
            RefSource::Tag("v1.0.0".to_string()),
            RefSource::Commit(SHA.to_string()),
        ];
        for source in refs {
            let resolved = ResolvedRef {
                source,
                ..pr(false, Some(SHA))
            };
            for (approval, expected) in &cases {
                assert_eq!(
                    &source_outcome(&other(false), &resolved, approval),
                    expected,
                    "{:?} {approval:?}",
                    resolved.source
                );
            }
        }
    }

    #[test]
    fn an_untrusted_source_repo_at_an_unknown_commit_passes_only_with_any() {
        let unknown = pr(false, None);
        let cases = [
            (ForkApproval::Deny, Outcome::NotApproved),
            (ForkApproval::Commit(SHA.to_string()), Outcome::Stale),
            (ForkApproval::Any, Outcome::Pass),
        ];
        for (approval, expected) in cases {
            assert_eq!(source_outcome(&other(false), &unknown, &approval), expected);
        }
        // Equal strings, but not a full SHA: the approval can't be bound.
        let short = pr(false, Some("c45bc8f"));
        let approval = ForkApproval::Commit("c45bc8f".to_string());
        assert_eq!(
            source_outcome(&other(false), &short, &approval),
            Outcome::Stale
        );
    }

    #[test]
    fn source_repo_not_trusted_carries_the_repo_reference_and_commit() {
        let err =
            ensure_source_repo_approved(&other(false), &pr(true, Some(SHA)), &ForkApproval::Deny)
                .unwrap_err();
        let Error::SourceRepoNotTrusted {
            repo,
            reference,
            commit,
            ..
        } = &err
        else {
            panic!("expected SourceRepoNotTrusted, got {err:?}");
        };
        assert_eq!(repo, "jay23606/wp-rocket");
        assert_eq!(reference, "pr:9172", "the reference as the caller gave it");
        assert_eq!(commit.as_deref(), Some(SHA));
        let err = ensure_source_repo_approved(&other(false), &pr(false, None), &ForkApproval::Deny)
            .unwrap_err();
        assert!(
            matches!(err, Error::SourceRepoNotTrusted { commit: None, .. }),
            "{err:?}"
        );
    }

    #[test]
    fn source_repo_stale_carries_both_commits() {
        let approval = ForkApproval::Commit(OTHER.to_string());
        let err = ensure_source_repo_approved(&other(false), &pr(false, Some(SHA)), &approval)
            .unwrap_err();
        let Error::SourceRepoApprovalStale {
            repo,
            approved,
            current,
        } = &err
        else {
            panic!("expected SourceRepoApprovalStale, got {err:?}");
        };
        assert_eq!(repo, "jay23606/wp-rocket");
        assert_eq!(approved, OTHER);
        assert_eq!(current.as_deref(), Some(SHA));
    }

    #[test]
    fn secrets_in_json_are_its_strings_but_the_logins() {
        let auth = r#"{
            "github-oauth": {"github.com": "ghp_FAKE\u0031"},
            "http-basic": {"repo.test": {"username": "wp-media", "password": "fake-password"}},
            "custom-headers": {"repo.test": ["API-TOKEN: fake-key", ["nested"]]},
            "empty": "", "number": 12345678, "no": null, "yes": true
        }"#;
        let mut found = secrets_in_json(auth);
        found.sort_unstable();
        let secrets = [
            "",
            "API-TOKEN: fake-key",
            "fake-key",
            "fake-password",
            "ghp_FAKE1",
            "nested",
        ];
        assert_eq!(found, secrets);
    }

    #[test]
    fn a_username_is_a_secret_only_when_it_is_as_long_as_a_key() {
        let found = |name: &str| {
            let user = serde_json::json!({"username": name, "password": "x-oauth-basic"});
            let auth = serde_json::json!({"http-basic": {"repo.test": user}});
            secrets_in_json(&auth.to_string()).contains(&name.to_string())
        };
        for login in ["wp-media", "gitlab-user", "forgejo-user", "gitlab-ci-token"] {
            assert!(!found(login), "{login}");
        }
        // The shortest that counts, SatisPress' and ACF PRO's kind of key,
        // and a GitHub token.
        for key in [
            "0123456789abcdef",
            "FAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE",
            "ghp_FAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE",
        ] {
            assert!(found(key), "{key}");
        }
    }

    #[test]
    fn a_credential_without_json_strings_has_no_secrets_inside() {
        for value in [
            "",
            "{}",
            "[]",
            "null",
            "12345678",
            "ghp_FAKEFAKE",
            r#"{"github-oauth": {"github.com": "ghp_FAKEFAKE"}"#,
        ] {
            assert_eq!(secrets_in_json(value), Vec::<String>::new(), "{value}");
        }
    }

    #[test]
    fn credential_env_vars_cover_apvm_tokens_registries_and_the_ssh_agent() {
        for var in [
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "COMPOSER_AUTH",
            "NPM_TOKEN",
            "SSH_AUTH_SOCK",
        ] {
            assert!(CREDENTIAL_ENV_VARS.contains(&var), "{var}");
        }
        let mut unique = CREDENTIAL_ENV_VARS.to_vec();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), CREDENTIAL_ENV_VARS.len(), "no duplicates");
    }
}

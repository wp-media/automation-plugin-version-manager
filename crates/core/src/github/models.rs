//! Simplified GitHub models for APVM.

use crate::git::GitHubRepo;

/// Simplified Pull Request information.
#[derive(Debug, Clone)]
pub struct PullRequest {
    /// PR number.
    pub number: u64,
    /// PR title.
    pub title: String,
    /// Base branch (target branch for merge).
    pub base_branch: String,
    /// Head branch (source branch with changes).
    pub head_branch: String,
    /// Head commit SHA (tip of the head branch at the time of the API call).
    ///
    /// Populated from the pull request's `head.sha`, enabling a cache lookup
    /// keyed by commit **before** cloning. `None` only if the API response
    /// omits it (not expected for a valid PR).
    pub head_sha: Option<String>,
    /// Repository owner.
    pub owner: String,
    /// Repository name.
    pub repo: String,
    /// HTML URL of the pull request.
    pub html_url: Option<String>,
    /// GitHub's `owner:branch` label of the head (e.g. `"jay23606:fix-x"`).
    ///
    /// Names the head across repositories, so it tells a fork's `develop`
    /// apart from the base repo's. Can outlive a deleted fork.
    pub head_label: Option<String>,
    /// `owner/repo` of the head repository; `None` when GitHub omits it
    /// (the fork was deleted).
    pub head_repo_full_name: Option<String>,
    /// `true` when the head comes from another repository than the base (a
    /// fork), or when that can't be told (a repo id missing from the payload,
    /// e.g. a deleted fork): compared by repository id, failing closed.
    pub is_cross_repository: bool,
}

/// Whether a PR's head lives in another repository than its base.
///
/// Compares repository **ids**, not names: a name comparison is fragile
/// (letter case, renames, transfers). Fails closed: a missing id (deleted fork, or a
/// payload without the repo) counts as cross-repository, so untrusted code is
/// never taken for the base repo's.
///
/// # Arguments
///
/// * `head_repo_id` - id of `head.repo`, if present
/// * `base_repo_id` - id of `base.repo`, if present
///
/// # Returns
///
/// `false` only when both ids are known and equal.
pub(crate) fn cross_repository(head_repo_id: Option<u64>, base_repo_id: Option<u64>) -> bool {
    match (head_repo_id, base_repo_id) {
        (Some(head), Some(base)) => head != base,
        _ => true,
    }
}

/// Simplified GitHub Release information.
#[derive(Debug, Clone)]
pub struct Release {
    /// Release ID (GitHub internal).
    pub id: u64,
    /// Tag name associated with the release.
    pub tag_name: String,
    /// Release title.
    pub name: String,
    /// Whether this is a pre-release.
    pub prerelease: bool,
    /// Whether this is a draft release.
    pub draft: bool,
    /// Downloadable assets attached to the release.
    pub assets: Vec<ReleaseAsset>,
    /// HTML URL of the release page.
    pub html_url: Option<String>,
}

/// A single downloadable asset attached to a GitHub Release.
#[derive(Debug, Clone)]
pub struct ReleaseAsset {
    /// Asset ID (GitHub internal).
    pub id: u64,
    /// Filename of the asset (e.g., `"backwpup-free-5.6.8.zip"`).
    pub name: String,
    /// Size of the asset in bytes.
    pub size: u64,
    /// Browser download URL (public releases) or API URL (private repos).
    pub download_url: String,
    /// Content type (e.g., `"application/zip"`).
    pub content_type: String,
}

/// What apvm needs of a GitHub repository's metadata
/// ([`GitHubClient::get_repository`](super::GitHubClient::get_repository)).
/// Every field is required in GitHub's answer: one that is missing fails
/// the lookup, never defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoMeta {
    /// The canonical `owner/repo` (GitHub's `full_name`, after renames and
    /// transfers), validated by [`GitHubRepo::parse`].
    pub full_name: GitHubRepo,
    /// Whether the repository is private.
    pub private: bool,
    /// The default branch, a valid git branch name.
    pub default_branch: String,
}

#[cfg(test)]
mod tests {
    use super::cross_repository;

    #[test]
    fn cross_repository_only_when_ids_differ_or_are_unknown() {
        // Same repository: not a fork.
        assert!(!cross_repository(Some(7), Some(7)));
        // Different repositories: a fork.
        assert!(cross_repository(Some(8), Some(7)));
        // Unknown on either side (deleted fork, partial payload): fail closed.
        assert!(cross_repository(None, Some(7)));
        assert!(cross_repository(Some(7), None));
        assert!(cross_repository(None, None));
    }
}

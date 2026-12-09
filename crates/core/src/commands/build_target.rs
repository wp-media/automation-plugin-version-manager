//! The repository a registry build's code comes from.
//!
//! [`BuildTarget`] is the single value the build pipeline
//! (`commands/build.rs`) reads the repository identity from: owner, name,
//! clone URL, default branch, visibility and release support. A registry
//! build's target mirrors its [`Project`] ([`BuildTarget::registry`]); a
//! later source (another GitHub repository) swaps the target without
//! touching the registered project, which keeps the name and builder.

use crate::error::{Error, Result};
use crate::projects::Project;

/// Where a build fetches, resolves and clones its code from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BuildTarget {
    /// Repository owner on GitHub (e.g. `wp-media`).
    pub(crate) owner: String,
    /// Repository name on GitHub (e.g. `backwpup-pro`).
    pub(crate) repo: String,
    /// URL git clones, fetches and `ls-remote`s.
    pub(crate) repo_url: String,
    /// Branch checked out (and pulled) before the resolved ref.
    pub(crate) default_branch: String,
    /// Whether the repository needs a token (for the API and for git).
    pub(crate) is_private: bool,
    /// Whether `release:` refs and version-as-release lookups apply.
    pub(crate) has_releases: bool,
    /// Set when the code comes from a repository other than the
    /// registry's; always `None` for [`BuildTarget::registry`].
    pub(crate) other_repo: Option<OtherRepo>,
}

/// A build target that is not the project's registry repository (set by
/// the `from_repo` pipeline, build-sources P3.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OtherRepo {
    /// The repository as `owner/repo`.
    pub(crate) full_name: String,
    /// Whether its owner is trusted (builds without an approval).
    pub(crate) trusted: bool,
}

impl BuildTarget {
    /// The target of a registry build: `project`'s own repository.
    ///
    /// # Arguments
    ///
    /// * `project` - The registered project being built
    pub(crate) fn registry(project: &Project) -> Self {
        Self {
            owner: project.owner.clone(),
            repo: project.repo.clone(),
            repo_url: project.repo_url.clone(),
            default_branch: project.default_branch.clone(),
            is_private: project.is_private,
            has_releases: project.has_releases,
            other_repo: None,
        }
    }

    /// The token git operations on this target authenticate with: only for
    /// a private repository.
    ///
    /// Git sends the token on every request, and GitHub refuses a bad token
    /// even for a public repository (which it serves anonymously), so a
    /// stale token must not break public builds. The API client still uses
    /// the token.
    ///
    /// # Arguments
    ///
    /// * `token` - The configured GitHub token, if any
    pub(crate) fn git_token<'t>(&self, token: Option<&'t str>) -> Option<&'t str> {
        token.filter(|_| self.is_private)
    }

    /// Fail fast when this target is private and no token is configured,
    /// before any git operation, so the caller gets an actionable error
    /// instead of git's "Authentication failed".
    ///
    /// # Arguments
    ///
    /// * `token` - The configured GitHub token, if any
    ///
    /// # Errors
    ///
    /// [`Error::PrivateRepoNoToken`] naming `owner/repo`.
    pub(crate) fn ensure_token(&self, token: Option<&str>) -> Result<()> {
        if self.is_private && token.is_none() {
            return Err(Error::PrivateRepoNoToken {
                repo: format!("{}/{}", self.owner, self.repo),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::plugins::BackWPupBuilder;

    /// A project whose fields all differ, so a swapped mapping shows.
    fn project(is_private: bool, has_releases: bool) -> Project {
        Project {
            name: "name".to_string(),
            repo_url: "https://github.com/the-owner/the-repo.git".to_string(),
            owner: "the-owner".to_string(),
            repo: "the-repo".to_string(),
            default_branch: "trunk".to_string(),
            is_private,
            has_releases,
            builder: Box::new(BackWPupBuilder),
        }
    }

    #[test]
    fn registry_mirrors_every_repository_field_of_the_project() {
        let target = BuildTarget::registry(&project(false, true));
        assert_eq!(
            target,
            BuildTarget {
                owner: "the-owner".to_string(),
                repo: "the-repo".to_string(),
                repo_url: "https://github.com/the-owner/the-repo.git".to_string(),
                default_branch: "trunk".to_string(),
                is_private: false,
                has_releases: true,
                other_repo: None,
            }
        );
    }

    #[test]
    fn registry_carries_the_project_flags_as_is() {
        for (is_private, has_releases) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let target = BuildTarget::registry(&project(is_private, has_releases));
            assert_eq!(target.is_private, is_private);
            assert_eq!(target.has_releases, has_releases);
            assert_eq!(
                target.other_repo, None,
                "a registry build has no other repo"
            );
        }
    }

    #[test]
    fn git_operations_get_the_token_for_private_targets_only() {
        let public = BuildTarget::registry(&project(false, false));
        assert_eq!(public.git_token(Some("ghp_x")), None, "public: anonymous");
        assert_eq!(public.git_token(None), None);
        let private = BuildTarget::registry(&project(true, false));
        assert_eq!(private.git_token(Some("ghp_x")), Some("ghp_x"));
        assert_eq!(private.git_token(None), None);
    }

    #[test]
    fn the_token_follows_the_target_not_the_other_repo_marker() {
        let mut target = BuildTarget::registry(&project(false, false));
        target.other_repo = Some(OtherRepo {
            full_name: "someone/fork".to_string(),
            trusted: true,
        });
        assert_eq!(target.git_token(Some("ghp_x")), None);
        target.is_private = true;
        assert_eq!(target.git_token(Some("ghp_x")), Some("ghp_x"));
    }

    #[test]
    fn a_private_target_without_a_token_is_refused_by_name() {
        let private = BuildTarget::registry(&project(true, false));
        match private.ensure_token(None) {
            Err(Error::PrivateRepoNoToken { repo }) => assert_eq!(repo, "the-owner/the-repo"),
            other => panic!("expected PrivateRepoNoToken, got {other:?}"),
        }
        assert!(private.ensure_token(Some("ghp_x")).is_ok());
    }

    #[test]
    fn a_public_target_needs_no_token() {
        let public = BuildTarget::registry(&project(false, false));
        assert!(public.ensure_token(None).is_ok());
        assert!(public.ensure_token(Some("ghp_x")).is_ok());
    }
}

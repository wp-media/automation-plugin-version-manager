//! The repository a build's code comes from.
//!
//! [`BuildTarget`] is the single value the build pipeline
//! (`commands/build.rs`) reads the repository identity from: owner, name,
//! clone URL, default branch, visibility and release support. A registry
//! build's target mirrors its [`Project`] ([`BuildTarget::registry`]); a
//! later source (another GitHub repository) swaps the target without
//! touching the registered project, which keeps the name and builder
//! ([`BuildTarget::from_repo`]).

use crate::commands::trust;
use crate::error::{Error, Result};
use crate::git::ResolvedRef;
use crate::github::RepoMeta;
use crate::projects::Project;

/// The base of every clone URL of another repository: github.com over
/// HTTPS only (plan S7), so no host choice reaches git or the token.
const GITHUB_GIT_BASE: &str = "https://github.com/";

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

/// A build target that is not the project's registry repository
/// ([`BuildTarget::from_repo`]).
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

    /// The target of a build from another GitHub repository: everything
    /// comes from GitHub's metadata, never from the typed name (plan S7,
    /// S8, S10). The clone URL is `https://github.com/<full_name>.git`, the
    /// default branch and visibility are GitHub's, releases never apply
    /// (S11), and the repository is trusted only when its canonical owner
    /// is the registry repository's ([`trust::is_trusted_owner`], S16): a
    /// repository transferred out of that owner is untrusted at once.
    ///
    /// # Arguments
    ///
    /// * `meta` - GitHub's metadata of the repository (canonical name)
    /// * `project` - The registered project being built
    ///
    /// # Errors
    ///
    /// [`Error::InvalidSourceRepo`] when the canonical name is the
    /// project's own repository (ASCII case ignored): a registry build,
    /// which must not run as an uncached, pinned other-repository build.
    pub(crate) fn from_repo(meta: &RepoMeta, project: &Project) -> Result<Self> {
        let name = &meta.full_name;
        if name.eq_ignore_case(&project.owner, &project.repo) {
            return Err(Error::InvalidSourceRepo(format!(
                "Repository '{name}' is the {} project's own repository: drop --from-repo to \
                 build from it",
                project.name
            )));
        }
        Ok(Self {
            owner: name.owner().to_string(),
            repo: name.repo().to_string(),
            repo_url: format!("{GITHUB_GIT_BASE}{name}.git"),
            default_branch: meta.default_branch.clone(),
            is_private: meta.private,
            has_releases: false,
            other_repo: Some(OtherRepo {
                full_name: name.full_name(),
                trusted: trust::is_trusted_owner(name.owner(), project),
            }),
        })
    }

    /// Whether a build of `resolved` on this target may use the cache
    /// after checkout (partial reuse) and be stored in it: never for
    /// another repository, trusted or not (plan S9), nor for an untrusted
    /// fork PR ([`trust::is_cacheable`]).
    ///
    /// # Arguments
    ///
    /// * `resolved` - The reference being built
    pub(crate) fn caches(&self, resolved: &ResolvedRef) -> bool {
        trust::is_cacheable(resolved) && self.other_repo.is_none()
    }

    /// Whether the build commands run without the credential variables
    /// ([`trust::CREDENTIAL_ENV_VARS`]): for an untrusted fork PR
    /// ([`trust::strips_credentials`]) and for any repository of an
    /// untrusted owner (plan S12), approved or not.
    ///
    /// # Arguments
    ///
    /// * `resolved` - The reference being built
    pub(crate) fn strips_credentials(&self, resolved: &ResolvedRef) -> bool {
        trust::strips_credentials(resolved) || self.other_repo.as_ref().is_some_and(|o| !o.trusted)
    }

    /// Whether every checkout is pinned to the resolved commit (plan S11):
    /// for another repository, whose approval binds that commit; a branch
    /// or tag of the registry repository may move between resolving and
    /// fetching.
    pub(crate) fn pins_checkout(&self) -> bool {
        self.other_repo.is_some()
    }

    /// The canonical `owner/repo` of another repository, for
    /// `BuildOutput::from_repo`; `None` for a registry build.
    pub(crate) fn other_repo_name(&self) -> Option<String> {
        self.other_repo.as_ref().map(|o| o.full_name.clone())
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

    /// GitHub's metadata of `full_name`.
    fn meta(full_name: &str, private: bool, default_branch: &str) -> RepoMeta {
        RepoMeta {
            full_name: crate::git::GitHubRepo::parse(full_name).unwrap(),
            private,
            default_branch: default_branch.to_string(),
        }
    }

    /// A resolved reference, from an untrusted fork PR when `fork` is set.
    fn resolved(fork: bool) -> ResolvedRef {
        ResolvedRef {
            input: "pr:7".to_string(),
            source: crate::git::RefSource::PullRequest(7),
            git_ref: "feature".to_string(),
            commit_sha: Some("a".repeat(40)),
            fork: fork.then(|| crate::git::ForkInfo {
                head_repo: Some("jay/fork".to_string()),
                head_label: Some("jay:feature".to_string()),
                trusted_owner: false,
            }),
        }
    }

    #[test]
    fn from_repo_takes_everything_from_githubs_metadata() {
        let target = BuildTarget::from_repo(
            &meta("Someone/the-fork", true, "dev/x"),
            &project(false, true),
        )
        .unwrap();
        assert_eq!(
            target,
            BuildTarget {
                owner: "Someone".to_string(),
                repo: "the-fork".to_string(),
                repo_url: "https://github.com/Someone/the-fork.git".to_string(),
                default_branch: "dev/x".to_string(),
                is_private: true,
                has_releases: false,
                other_repo: Some(OtherRepo {
                    full_name: "Someone/the-fork".to_string(),
                    trusted: false,
                }),
            }
        );
        // A private target gets the token for git, a public one never does,
        // whatever the registry project's visibility.
        assert_eq!(target.git_token(Some("ghp_x")), Some("ghp_x"));
        let public = BuildTarget::from_repo(&meta("o/r", false, "main"), &project(true, false));
        assert_eq!(public.unwrap().git_token(Some("ghp_x")), None);
    }

    #[test]
    fn from_repo_trusts_only_the_registry_owner_by_its_canonical_name() {
        for (full_name, trusted) in [
            ("the-owner/ghsa-fork", true),
            ("THE-OWNER/other", true),
            ("the-owner-x/repo", false),
            ("someone/the-repo", false),
        ] {
            let target =
                BuildTarget::from_repo(&meta(full_name, false, "main"), &project(false, false))
                    .unwrap();
            let other = target.other_repo.expect("another repository");
            assert_eq!(other.trusted, trusted, "{full_name}");
            assert_eq!(other.full_name, full_name);
        }
    }

    #[test]
    fn from_repo_refuses_the_registry_repository_in_any_case() {
        for full_name in ["the-owner/the-repo", "The-Owner/THE-REPO"] {
            let err =
                BuildTarget::from_repo(&meta(full_name, false, "main"), &project(false, false))
                    .unwrap_err();
            let Error::InvalidSourceRepo(message) = &err else {
                panic!("expected InvalidSourceRepo, got {err:?}");
            };
            assert_eq!(
                *message,
                format!(
                    "Repository '{full_name}' is the name project's own repository: drop \
                     --from-repo to build from it"
                )
            );
        }
    }

    #[test]
    fn another_repository_is_never_cached_and_always_pinned() {
        let registry = BuildTarget::registry(&project(false, false));
        assert!(registry.caches(&resolved(false)));
        assert!(!registry.caches(&resolved(true)), "untrusted fork PR");
        assert!(!registry.pins_checkout());
        assert_eq!(registry.other_repo_name(), None);
        for trusted in [true, false] {
            let mut other = registry.clone();
            other.other_repo = Some(OtherRepo {
                full_name: "o/r".to_string(),
                trusted,
            });
            assert!(!other.caches(&resolved(false)), "trusted: {trusted}");
            assert!(other.pins_checkout());
            assert_eq!(other.other_repo_name().as_deref(), Some("o/r"));
        }
    }

    #[test]
    fn credentials_are_stripped_for_untrusted_code_only() {
        let registry = BuildTarget::registry(&project(false, false));
        assert!(!registry.strips_credentials(&resolved(false)));
        assert!(registry.strips_credentials(&resolved(true)));
        let mut other = registry.clone();
        other.other_repo = Some(OtherRepo {
            full_name: "o/r".to_string(),
            trusted: true,
        });
        assert!(!other.strips_credentials(&resolved(false)), "trusted owner");
        assert!(
            other.strips_credentials(&resolved(true)),
            "its untrusted fork PR"
        );
        other.other_repo = Some(OtherRepo {
            full_name: "o/r".to_string(),
            trusted: false,
        });
        assert!(
            other.strips_credentials(&resolved(false)),
            "untrusted owner"
        );
    }

    #[test]
    fn a_public_target_needs_no_token() {
        let public = BuildTarget::registry(&project(false, false));
        assert!(public.ensure_token(None).is_ok());
        assert!(public.ensure_token(Some("ghp_x")).is_ok());
    }
}

//! Guards of a build from another GitHub repository
//! ([`BuildRequest::from_repo`], build-sources C, plan S7–S13).
//!
//! ```text
//! refuse_conflicts (local, warm) → refuse_release_ref        (no network yet)
//!   → get_repository → BuildTarget::from_repo                (canonical name, trust, token)
//!   → resolve in the target → refuse_unpinned_target
//!   → ReferenceResolved → ensure_source_repo_approved → ensure_fork_approved
//!   → clone (target_workspace: 0700, registry-named dir) → pinned checkout
//!   → ensure_identity → build (never cached)
//! ```
//!
//! The pipeline itself lives in `commands/build.rs`; these are its pure
//! (or local-only) pieces.

use crate::commands::build::BuildRequest;
use crate::commands::build_target::{BuildTarget, OtherRepo};
use crate::error::{Error, Result};
use crate::git::{BuildWorkspace, ResolvedRef, is_full_sha};
use crate::projects::Project;

/// Whether `git_ref` names a GitHub release (`release:<tag>` or a
/// `release:` keyword; prefix ASCII case ignored, surrounding whitespace
/// trimmed as the resolver does). Such a ref downloads prebuilt assets
/// instead of building, so it can't come from another repository (plan
/// S11). Front ends refuse it early with this; the build refuses it again.
///
/// # Arguments
///
/// * `git_ref` - The reference as typed
pub fn is_release_ref(git_ref: &str) -> bool {
    git_ref
        .trim()
        .split_once(':')
        .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case("release"))
}

/// Refuse a request that names another repository together with a local
/// repository, or a cache warm of one, before anything else runs.
///
/// # Arguments
///
/// * `request` - The build request
/// * `warm_cache` - Whether this run only warms the cache
///
/// # Errors
///
/// - [`Error::InvalidSourceRepo`] for `from_repo` with `local` (one source
///   per build).
/// - [`Error::Cache`] for `from_repo` when warming: such builds are never
///   cached, so there is nothing to warm.
pub(crate) fn refuse_conflicts(request: &BuildRequest, warm_cache: bool) -> Result<()> {
    if request.from_repo.is_none() {
        return Ok(());
    }
    if request.local.is_some() {
        return Err(Error::InvalidSourceRepo(
            "A build takes one source: a local repository or another GitHub repository, \
             not both"
                .into(),
        ));
    }
    if warm_cache {
        return Err(Error::Cache(
            "builds from another GitHub repository are never cached, so there is nothing to \
             warm"
                .into(),
        ));
    }
    Ok(())
}

/// Refuse a release reference ([`is_release_ref`]) for a build from
/// another repository, before its metadata is even looked up.
///
/// # Arguments
///
/// * `request` - The build request
///
/// # Errors
///
/// [`Error::InvalidSourceRepo`] naming the reference (cut and escaped)
/// when `from_repo` is set and `git_ref` is a release.
pub(crate) fn refuse_release_ref(request: &BuildRequest) -> Result<()> {
    let Some(repo) = &request.from_repo else {
        return Ok(());
    };
    if !is_release_ref(&request.git_ref) {
        return Ok(());
    }
    Err(release_refused(&request.git_ref, &repo.full_name()))
}

/// The [`Error::InvalidSourceRepo`] for release reference `git_ref` asked
/// of repository `repo`.
///
/// # Arguments
///
/// * `git_ref` - The reference as typed
/// * `repo` - The repository, `owner/repo`
pub(crate) fn release_refused(git_ref: &str, repo: &str) -> Error {
    Error::InvalidSourceRepo(release_refusal_text(git_ref, repo))
}

/// Why release reference `git_ref` can't be built from repository `repo`:
/// the one text of the core's refusal ([`Error::InvalidSourceRepo`]) and of
/// front ends that refuse it earlier (before any site is reached). The
/// reference is cut and escaped ([`crate::git::shown_ref`]); `repo` is shown
/// as given, so pass a validated name
/// ([`GitHubRepo::full_name`](crate::git::GitHubRepo::full_name)).
///
/// # Arguments
///
/// * `git_ref` - The reference as typed
/// * `repo` - The repository, `owner/repo`
pub fn release_refusal_text(git_ref: &str, repo: &str) -> String {
    format!(
        "'{}' is a release: a build from another repository ({repo}) can't download \
         prebuilt release assets; build a branch, tag, commit or PR of it instead",
        crate::git::shown_ref(git_ref)
    )
}

/// Refuse, before anything is reported, cached, cloned or run, a reference
/// of another repository that resolved to no full commit SHA (e.g. a
/// release, or a commit the GitHub API could not confirm): every checkout
/// of another repository is pinned to that commit (plan S11), and an
/// approval binds it.
///
/// # Arguments
///
/// * `resolved` - The resolved reference
/// * `target` - The build target
///
/// # Errors
///
/// [`Error::Git`] for another repository's reference without a full-SHA
/// `commit_sha`; `Ok(())` otherwise (and always for the registry).
pub(crate) fn refuse_unpinned_target(resolved: &ResolvedRef, target: &BuildTarget) -> Result<()> {
    let Some(other) = &target.other_repo else {
        return Ok(());
    };
    if resolved.commit_sha.as_deref().is_some_and(is_full_sha) {
        return Ok(());
    }
    Err(unpinned(&resolved.source.description(), other))
}

/// The [`Error::Git`] for a reference of `other` without a full commit
/// SHA: nothing binds it, so it is never built. The one text for the
/// early refusal ([`refuse_unpinned_target`]) and the checkout's
/// defense-in-depth checks.
///
/// # Arguments
///
/// * `what` - The reference, described (`branch 'x'`, `PR #7`; escaped)
/// * `other` - The repository being built
pub(crate) fn unpinned(what: &str, other: &OtherRepo) -> Error {
    Error::Git(format!(
        "{} of {} resolved to no full commit SHA; a build from another repository builds \
         only the commit its reference resolves to, so it is not built",
        apvm_sites::printable(what),
        other.full_name
    ))
}

/// The workspace `target` is cloned into, with the git token only for a
/// private target ([`BuildTarget::git_token`]). A registry build keeps
/// [`BuildWorkspace::new`]; another repository's clone directory is named
/// after the registry repository (builders splice it into shell commands,
/// plan S12) and its temp directory is restricted to its owner.
///
/// # Arguments
///
/// * `project` - The registered project (names the workspace and clone)
/// * `target` - The repository cloned
/// * `token` - The configured GitHub token, if any
///
/// # Errors
///
/// [`Error::Io`] when the workspace can't be created or restricted;
/// [`Error::Build`] for an invalid registry repository name.
pub(crate) fn target_workspace(
    project: &Project,
    target: &BuildTarget,
    token: Option<&str>,
) -> Result<BuildWorkspace> {
    let token = target.git_token(token);
    if target.other_repo.is_none() {
        return BuildWorkspace::new(&project.name, &target.repo_url, token);
    }
    let workspace =
        BuildWorkspace::with_repo_name(&project.name, &target.repo_url, &project.repo, token)?;
    workspace.restrict_to_owner()?;
    Ok(workspace)
}

/// The [`Error::InvalidSourceRepo`] of an identity check that failed in
/// `other`'s checkout ([`crate::commands::checked_out::ensure_identity`]).
///
/// # Arguments
///
/// * `other` - The repository built
/// * `reason` - The check's reason (`is not a <project> repository: …`)
pub(crate) fn identity_error(other: &OtherRepo, reason: String) -> Error {
    Error::InvalidSourceRepo(format!("Repository '{}' {reason}", other.full_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::plugins::BackWPupBuilder;
    use crate::commands::LocalSource;
    use crate::git::{GitHubRepo, RefSource};

    /// A request for `git_ref` from another repository (`o/r`) or not.
    fn request(git_ref: &str, other: bool) -> BuildRequest {
        let repo = other.then(|| GitHubRepo::parse("o/r").unwrap());
        BuildRequest::new("p", git_ref, "/out").from_repo(repo)
    }

    /// The registry project `test/repo`.
    fn project() -> Project {
        Project {
            name: "test".to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            owner: "test".to_string(),
            repo: "repo".to_string(),
            default_branch: "main".to_string(),
            is_private: false,
            has_releases: true,
            builder: Box::new(BackWPupBuilder),
        }
    }

    /// The target of another repository `o/r` (private or not).
    fn other_target(private: bool) -> BuildTarget {
        let mut target = BuildTarget::registry(&project());
        target.repo_url = "https://github.com/o/r.git".to_string();
        target.is_private = private;
        target.other_repo = Some(OtherRepo {
            full_name: "o/r".to_string(),
            trusted: false,
        });
        target
    }

    #[test]
    fn release_refs_are_recognized_by_their_prefix_only() {
        for git_ref in [
            "release:5.6.8",
            "RELEASE:latest-stable",
            " release:previous-latest ",
            "Release:latest",
            "release:",
        ] {
            assert!(is_release_ref(git_ref), "{git_ref:?}");
        }
        for git_ref in [
            "5.6.8",
            "v5.6.8",
            "latest-stable",
            "tag:latest-stable",
            "branch:release:x",
            "releases:1",
            "release",
            "pr:7",
        ] {
            assert!(!is_release_ref(git_ref), "{git_ref:?}");
        }
    }

    #[test]
    fn another_repository_is_refused_with_a_local_source_or_a_warm() {
        let local = request("HEAD", true).local(Some(LocalSource::new("/r")));
        for warm in [false, true] {
            let err = refuse_conflicts(&local, warm).unwrap_err();
            assert!(
                matches!(&err, Error::InvalidSourceRepo(m) if m.contains("not both")),
                "{err:?}"
            );
        }
        let err = refuse_conflicts(&request("develop", true), true).unwrap_err();
        assert!(
            matches!(&err, Error::Cache(m) if m.contains("never cached")),
            "{err:?}"
        );
        assert!(refuse_conflicts(&request("develop", true), false).is_ok());
        // Without another repository, nothing changes.
        let registry_local = request("HEAD", false).local(Some(LocalSource::new("/r")));
        assert!(refuse_conflicts(&registry_local, false).is_ok());
        assert!(refuse_conflicts(&request("develop", false), true).is_ok());
    }

    #[test]
    fn a_release_of_another_repository_is_refused_by_name() {
        let err = refuse_release_ref(&request("release:latest", true)).unwrap_err();
        let Error::InvalidSourceRepo(message) = &err else {
            panic!("expected InvalidSourceRepo, got {err:?}");
        };
        assert_eq!(
            message,
            "'release:latest' is a release: a build from another repository (o/r) can't \
             download prebuilt release assets; build a branch, tag, commit or PR of it instead"
        );
        assert!(refuse_release_ref(&request("release:latest", false)).is_ok());
        assert!(refuse_release_ref(&request("tag:latest", true)).is_ok());
        // The typed value is escaped.
        let hostile = release_refused("release:\u{1b}[2J", "o/r").to_string();
        assert!(!hostile.contains('\u{1b}'), "{hostile}");
    }

    #[test]
    fn another_repositorys_ref_needs_a_full_commit() {
        let resolved = |commit: Option<&str>| ResolvedRef {
            input: "develop".to_string(),
            source: RefSource::Branch("develop".to_string()),
            git_ref: "develop".to_string(),
            commit_sha: commit.map(str::to_string),
            fork: None,
        };
        let full = "a".repeat(40);
        let target = other_target(false);
        assert!(refuse_unpinned_target(&resolved(Some(&full)), &target).is_ok());
        for commit in [None, Some("aaaaaaa"), Some(""), Some("not-a-sha")] {
            let err = refuse_unpinned_target(&resolved(commit), &target).unwrap_err();
            assert_eq!(
                err.to_string(),
                "Git error: branch 'develop' of o/r resolved to no full commit SHA; a build \
                 from another repository builds only the commit its reference resolves to, \
                 so it is not built",
                "{commit:?}"
            );
        }
        // The registry may resolve without a commit (cloned, then built).
        let registry = BuildTarget::registry(&project());
        assert!(refuse_unpinned_target(&resolved(None), &registry).is_ok());
    }

    #[test]
    fn another_repositorys_workspace_is_named_after_the_registry_and_private() {
        let workspace = target_workspace(&project(), &other_target(false), Some("ghp_x")).unwrap();
        assert_eq!(workspace.repo_path(), workspace.path().join("repo"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(workspace.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // The registry keeps its URL-named clone directory.
        let mut registry = BuildTarget::registry(&project());
        registry.repo_url = "https://github.com/test/elsewhere.git".to_string();
        let workspace = target_workspace(&project(), &registry, None).unwrap();
        assert_eq!(workspace.repo_path(), workspace.path().join("elsewhere"));
    }

    #[test]
    fn git_gets_the_token_only_for_a_private_target() {
        // Public: no token, so git runs with no auth entries at all (they
        // are added only for a token: `BuildWorkspace::https_token`).
        let public = target_workspace(&project(), &other_target(false), Some("ghp_x")).unwrap();
        assert_eq!(public.github_token(), None);
        let private = target_workspace(&project(), &other_target(true), Some("ghp_x")).unwrap();
        assert_eq!(private.github_token(), Some("ghp_x"));
        let none = target_workspace(&project(), &other_target(true), None).unwrap();
        assert_eq!(none.github_token(), None);
    }

    #[test]
    fn an_identity_error_names_the_repository() {
        let other = OtherRepo {
            full_name: "o/r".to_string(),
            trusted: true,
        };
        let err = identity_error(
            &other,
            "is not a test repository: f missing at abc1234".into(),
        );
        assert!(matches!(&err, Error::InvalidSourceRepo(_)), "{err:?}");
        assert_eq!(
            err.to_string(),
            "Repository 'o/r' is not a test repository: f missing at abc1234"
        );
    }
}

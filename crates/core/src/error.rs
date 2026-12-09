//! Error types for the APVM core library.

use std::io;
use std::path::PathBuf;

/// Main error type for APVM operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// GitHub API error. An HTTP error answer shows its status and
    /// GitHub's message, control characters escaped.
    #[error("GitHub API error: {}", github_error_text(.0))]
    GitHub(#[from] octocrab::Error),

    /// Git operation error.
    #[error("Git error: {0}")]
    Git(String),

    /// A git reference the repository does not have: a tag, branch or
    /// commit that resolution found missing, or a name that is none of
    /// them. Shown as [`Error::Git`] is (`Git error: …`); typed so callers
    /// can tell a mistyped reference (the user's to fix) from a git failure.
    #[error("Git error: {0}")]
    RefNotFound(String),

    /// Repository not found error.
    #[error("Repository not found: {0}")]
    RepositoryNotFound(PathBuf),

    /// A local repository (`--repo`) that cannot be built from: not a
    /// directory, not a git work tree, a bare repository, a non-UTF-8 root,
    /// …; `reason` reads after the path (`'/x' is not a directory`). The
    /// path is shown with control characters escaped.
    #[error(
        "Local repository '{}' {reason}",
        apvm_sites::printable(&path.to_string_lossy())
    )]
    LocalRepo {
        /// The path as given, made absolute when possible.
        path: PathBuf,
        /// Why it is unusable, worded to follow the path.
        reason: String,
    },

    /// Configuration error.
    #[error("Configuration error: {0}")]
    Config(String),

    /// Project error.
    #[error("Project error: {0}")]
    Project(String),

    /// Project not found error. The name comes from the caller: shown
    /// cut and escaped ([`apvm_sites::printable_clipped`]).
    #[error("Project not found: {}", apvm_sites::printable_clipped(.0))]
    ProjectNotFound(String),

    /// Private repository requires authentication.
    #[error(
        "Repository '{repo}' is private and requires a GitHub token.\n\
         \n\
         To authenticate, do ONE of the following:\n\
         \n\
         1. Set GITHUB_TOKEN environment variable:\n\
            export GITHUB_TOKEN=ghp_xxxxxxxxxxxx\n\
         \n\
         2. Set GH_TOKEN environment variable:\n\
            export GH_TOKEN=ghp_xxxxxxxxxxxx\n\
         \n\
         3. Login with GitHub CLI (recommended):\n\
            gh auth login\n\
         \n\
         4. Add token to config file (~/.apvm/config.json):\n\
            {{\"github_token\": \"ghp_xxxxxxxxxxxx\", ...}}\n\
         \n\
         Token needs 'repo' scope for private repositories."
    )]
    PrivateRepoNoToken {
        /// The repository that requires authentication.
        repo: String,
    },

    /// A project cannot be built on the current platform.
    ///
    /// Returned *before* any network or git work when a builder requires a
    /// toolchain that is unavailable on the host OS. Imagify is the current
    /// case: its official packaging script (`bin/build-zip.sh`) needs a
    /// Unix-like environment (`bash`, `rsync`, `zip`), so a Windows build is
    /// rejected up front with this actionable error instead of failing deep
    /// inside the script with a cryptic "missing rsync/zip".
    #[error(
        "Building '{project}' is not supported on {platform}.\n\
         {reason}"
    )]
    PlatformUnsupported {
        /// Project that cannot be built on this platform.
        project: String,
        /// Current platform, from [`std::env::consts::OS`] (e.g. `"windows"`).
        platform: String,
        /// Why it is unsupported and how to proceed.
        reason: String,
    },

    /// A fork PR the caller did not approve
    /// ([`ForkApproval::Deny`](crate::ForkApproval::Deny)): returned before
    /// the cache, so nothing was served, cloned or run. Retry with
    /// [`ForkApproval::Commit`](crate::ForkApproval::Commit) of `commit`
    /// (or `Any`) to build it.
    #[error(
        "PR #{pr} comes from a fork ({}), not from the project's repository, and was not \
         approved: building it would run that fork's own scripts (npm, composer) on this \
         machine with your permissions. Commit: {}",
        fork_origin(head_label.as_deref(), head_repo.as_deref()),
        commit.as_deref().map_or_else(|| "unknown".to_string(), apvm_sites::printable)
    )]
    ForkNotApproved {
        /// The PR number.
        pr: u64,
        /// `owner/repo` of the fork; `None` when it was deleted or unknown.
        head_repo: Option<String>,
        /// GitHub's `owner:branch` label of the head, when known.
        head_label: Option<String>,
        /// The full head SHA an approval must name; `None` when unknown
        /// (only [`ForkApproval::Any`](crate::ForkApproval::Any) passes then).
        commit: Option<String>,
    },

    /// A fork PR approved for another commit than its current head
    /// ([`ForkApproval::Commit`](crate::ForkApproval::Commit) of an older
    /// push, a prefix, or a head SHA that is unknown): nothing was served,
    /// cloned or run.
    #[error(
        "PR #{pr} changed since it was approved ({} → {}); approve its current commit to \
         build it",
        short_commit(approved),
        current.as_deref().map_or_else(|| "unknown".to_string(), short_commit)
    )]
    ForkApprovalStale {
        /// The PR number.
        pr: u64,
        /// The commit the caller approved, as given.
        approved: String,
        /// The PR's current full head SHA; `None` when unknown.
        current: Option<String>,
    },

    /// A local repository (`--repo`) whose code may not come from the
    /// project's registry repository
    /// ([`LocalRepo::trust`](crate::git::LocalRepo::trust)), built without an
    /// approval of `commit` ([`crate::ensure_local_approved`]): nothing was
    /// cloned or run. Retry with
    /// [`ForkApproval::Commit`](crate::ForkApproval::Commit) of `commit` (or
    /// `Any`). Repository text (path, origin URL, branch) is shown escaped;
    /// the origin carries no credentials.
    #[error(
        "Local repository '{}' {reason}, and was not approved: building it would run that \
         code's own scripts (npm, composer) on this machine with your permissions. Commit: {}",
        apvm_sites::printable(&path.to_string_lossy()),
        apvm_sites::printable(commit)
    )]
    LocalRepoNotTrusted {
        /// The repository's work-tree root.
        path: PathBuf,
        /// `origin`'s fetch URL (after `insteadOf`, without credentials);
        /// `None` when there is no `origin`.
        origin: Option<String>,
        /// Why it is untrusted (displayed escaped); boxed to keep
        /// [`Error`] small.
        reason: Box<crate::git::UntrustedReason>,
        /// The full commit SHA an approval must name.
        commit: String,
    },

    /// A local repository build approved
    /// ([`ForkApproval::Commit`](crate::ForkApproval::Commit)) for another
    /// commit than the one its ref resolves to now (e.g. `HEAD` moved
    /// between a question and its answer, or a prefix), trusted or not:
    /// nothing was cloned or run. The path and the approved value are
    /// shown escaped.
    #[error(
        "Local repository '{}' changed since you approved it ({} → {}); run the command again",
        apvm_sites::printable(&path.to_string_lossy()),
        short_commit(approved),
        short_commit(current)
    )]
    LocalApprovalStale {
        /// The repository's work-tree root.
        path: PathBuf,
        /// The commit the caller approved, as given.
        approved: String,
        /// The full commit SHA the ref resolves to now.
        current: String,
    },

    /// Build error.
    #[error("Build error: {0}")]
    Build(String),

    /// No release found for a given tag (shown as typed: cut and escaped,
    /// [`crate::git::shown_ref`]).
    #[error(
        "No GitHub release found for tag '{}' in {repo}",
        crate::git::shown_ref(tag)
    )]
    ReleaseNotFound {
        /// The tag that was looked up.
        tag: String,
        /// The repository (owner/repo).
        repo: String,
    },

    /// Releases are not available for this project.
    #[error(
        "Project '{project}' does not have GitHub Releases with downloadable assets.\n\
         \n\
         Use a git reference instead:\n\
         \n\
         - tag:{}       → Build from tag\n\
         - branch:develop  → Build from branch\n\
         - pr:123          → Build from pull request",
        crate::git::shown_ref(tag)
    )]
    ReleasesNotAvailable {
        /// The project name.
        project: String,
        /// The tag that was attempted.
        tag: String,
    },

    /// No matching release assets found for the requested variants.
    #[error(
        "No matching release assets found for tag '{}' in {repo}.\nAvailable assets: {available}",
        crate::git::shown_ref(tag)
    )]
    NoMatchingReleaseAssets {
        /// The tag that was looked up.
        tag: String,
        /// The repository (owner/repo).
        repo: String,
        /// Comma-separated list of available asset names.
        available: String,
    },

    /// Artifact cache (storage) error.
    ///
    /// Surfaced only where a caller explicitly requests a storage operation
    /// (e.g. cache maintenance). The build pipeline itself treats cache
    /// failures as non-fatal and never lets this variant escape.
    #[error("Storage error: {0}")]
    Storage(#[from] apvm_storage::Error),

    /// Site management (apvm-sites) error.
    ///
    /// From [`ProjectRegistry::plugin_hints`] (the builders' slug, marker
    /// and family declarations break a hint rule) and from
    /// [`crate::deploy`] (a refused plan or bind, an invalid package, a
    /// site error); [`apvm_sites::Error::code`] is its stable code and
    /// [`apvm_sites::Error::problems`] lists every located problem.
    ///
    /// [`ProjectRegistry::plugin_hints`]: crate::projects::ProjectRegistry::plugin_hints
    #[error("Sites error: {0}")]
    Sites(#[from] apvm_sites::Error),

    /// A build cannot be installed as asked ([`crate::deploy`]): the
    /// variant rules, a build that does not match its declaration, or a
    /// confirmation that binding added. [`DeployError::code`] is its
    /// stable code.
    ///
    /// [`DeployError::code`]: crate::deploy::DeployError::code
    #[error("{0}")]
    Deploy(#[from] crate::deploy::DeployError),

    /// IO error.
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    /// JSON serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Cache maintenance error (only CLI).
    ///
    /// Used by `apvm cache` subcommands for user-facing failures that are not
    /// storage-layer errors themselves — e.g. verification finding damaged
    /// entries (so the command can exit non-zero) or a corrupt database with
    /// a recovery hint attached.
    #[error("Cache error: {0}")]
    Cache(String),

    /// Self-update error (only CLI).
    #[error("Update error: {0}")]
    Update(String),

    /// Self-uninstall error (only CLI).
    #[error("Uninstall error: {0}")]
    Uninstall(String),

    /// Claude Code skill management error (only CLI).
    ///
    /// Used by `apvm skill` subcommands for user-facing failures: an
    /// unresolvable home or current directory, a refused destination
    /// (unexpected name, symlink, stray file, no `SKILL.md`), or filesystem
    /// failures while installing/removing the embedded skill.
    #[error("Skill error: {0}")]
    Skill(String),
}

/// Result type alias using our Error type.
pub type Result<T> = std::result::Result<T, Error>;

/// Where a fork's code comes from, for messages: its `owner:branch` label,
/// else its `owner/repo`, else `deleted or unknown repository`; control
/// characters escaped (the names come from GitHub).
///
/// # Arguments
///
/// * `head_label` - The head's `owner:branch`, when known
/// * `head_repo` - The fork's `owner/repo`, when known
pub(crate) fn fork_origin(head_label: Option<&str>, head_repo: Option<&str>) -> String {
    head_label.or(head_repo).map_or_else(
        || "deleted or unknown repository".to_string(),
        apvm_sites::printable,
    )
}

/// A commit for messages: a full SHA as its first 7 digits; anything else
/// (a prefix, a typo) as given, so it reads as what was passed,
/// [`apvm_sites::printable_clipped`] (the value comes from the caller, of
/// any length).
///
/// # Arguments
///
/// * `commit` - The commit as given
fn short_commit(commit: &str) -> String {
    if let Some(prefix) = commit.get(..7)
        && crate::git::is_full_sha(commit)
    {
        return prefix.to_string();
    }
    apvm_sites::printable_clipped(commit)
}

/// The most characters of GitHub's error message [`github_error_text`]
/// shows: GitHub's own messages are far shorter, but octocrab takes a
/// non-JSON body whole (an HTML 502 page from GitHub or a proxy).
const MAX_GITHUB_MESSAGE_CHARS: usize = 200;

/// An octocrab error for messages. octocrab shows an HTTP error answer
/// only as `GitHub`, so that one is shown as its status and GitHub's
/// message, cut to [`MAX_GITHUB_MESSAGE_CHARS`] (`…` marks a cut) and
/// escaped (the text comes from the server), e.g.
/// `403 Forbidden: API rate limit exceeded`; any other error as octocrab
/// shows it.
///
/// # Arguments
///
/// * `error` - The octocrab error
fn github_error_text(error: &octocrab::Error) -> String {
    match error {
        octocrab::Error::GitHub { source, .. } => format!(
            "{}: {}",
            source.status_code,
            apvm_sites::printable_clipped_to(&source.message, MAX_GITHUB_MESSAGE_CHARS)
        ),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_origin_prefers_the_label_then_the_repo() {
        assert_eq!(fork_origin(Some("a:b"), Some("a/r")), "a:b");
        assert_eq!(fork_origin(None, Some("a/r")), "a/r");
        assert_eq!(fork_origin(None, None), "deleted or unknown repository");
        assert_eq!(fork_origin(Some("a:\u{1b}x"), None), "a:\\u{1b}x");
    }

    #[test]
    fn short_commit_shortens_only_full_shas() {
        assert_eq!(short_commit(&"ab".repeat(20)), "abababa");
        assert_eq!(short_commit(&"AB".repeat(32)), "ABABABA");
        assert_eq!(short_commit("c45bc8f"), "c45bc8f");
        assert_eq!(short_commit(&"g".repeat(40)), "g".repeat(40));
        assert_eq!(short_commit("x\u{1b}"), "x\\u{1b}");
    }

    #[test]
    fn short_commit_caps_a_long_value() {
        let long = "z".repeat(200);
        assert_eq!(short_commit(&long), format!("{}…", "z".repeat(64)));
        assert_eq!(short_commit(&"z".repeat(64)), "z".repeat(64), "no cut");
        // Counted in characters (never splits one), escaped after the cut.
        let wide = format!("{}\u{202e}{}", "é".repeat(63), "x".repeat(10));
        assert_eq!(
            short_commit(&wide),
            format!("{}\\u{{202e}}…", "é".repeat(63))
        );
    }

    #[test]
    fn release_errors_show_the_typed_tag_cut_and_escaped() {
        let flood = "v".repeat(5_000);
        let cut = format!("{}…", "v".repeat(crate::git::MAX_SHOWN_REF_CHARS));
        let missing = Error::ReleaseNotFound {
            tag: flood.clone(),
            repo: "o/r".into(),
        };
        assert_eq!(
            missing.to_string(),
            format!("No GitHub release found for tag '{cut}' in o/r")
        );
        let none = Error::ReleasesNotAvailable {
            project: "wp-rocket".into(),
            tag: "v1\u{1b}".into(),
        };
        assert!(
            none.to_string().contains("- tag:v1\\u{1b}       →"),
            "{none}"
        );
        let assets = Error::NoMatchingReleaseAssets {
            tag: "v1.0".into(),
            repo: "o/r".into(),
            available: "a.zip".into(),
        };
        assert_eq!(
            assets.to_string(),
            "No matching release assets found for tag 'v1.0' in o/r.\nAvailable assets: a.zip"
        );
        // Each message cuts a flood and escapes an ESC on its own.
        for (tag, shown) in [
            (flood.clone(), cut.clone()),
            ("v1\u{1b}".into(), "v1\\u{1b}".into()),
        ] {
            let none = Error::ReleasesNotAvailable {
                project: "wp-rocket".into(),
                tag: tag.clone(),
            };
            let text = none.to_string();
            assert!(text.contains(&format!("- tag:{shown}       →")), "{text}");
            assert!(!text.contains('\u{1b}') && text.len() < 1_000, "{text}");
            let assets = Error::NoMatchingReleaseAssets {
                tag,
                repo: "o/r".into(),
                available: "a.zip".into(),
            };
            assert_eq!(
                assets.to_string(),
                format!(
                    "No matching release assets found for tag '{shown}' in o/r.\nAvailable assets: a.zip"
                )
            );
        }
    }

    #[test]
    fn project_not_found_shows_the_name_escaped_and_cut() {
        let plain = Error::ProjectNotFound("nope".into()).to_string();
        assert_eq!(plain, "Project not found: nope");
        let hostile = Error::ProjectNotFound("ab\u{1b}[31mc".into()).to_string();
        assert_eq!(hostile, "Project not found: ab\\u{1b}[31mc");
        let long = Error::ProjectNotFound("x".repeat(5_000)).to_string();
        let cut = format!(
            "Project not found: {}…",
            "x".repeat(apvm_sites::MAX_PRINTED_CHARS)
        );
        assert_eq!(long, cut);
    }

    #[test]
    fn local_approval_stale_names_both_commits_escaped() {
        let err = Error::LocalApprovalStale {
            path: PathBuf::from("/src/wp-rocket"),
            approved: "c45bc8f".repeat(5) + "c45bc",
            current: "869d030".repeat(5) + "869d0",
        };
        assert_eq!(
            err.to_string(),
            "Local repository '/src/wp-rocket' changed since you approved it \
             (c45bc8f → 869d030); run the command again"
        );
        // The path and the approved value come from the caller: escaped,
        // so they cannot forge lines or drive a terminal.
        let forged = Error::LocalApprovalStale {
            path: PathBuf::from("/x\n\u{1b}[2J"),
            approved: "c45\u{202e}".to_string(),
            current: "869d030".repeat(5) + "869d0",
        };
        assert_eq!(
            forged.to_string(),
            "Local repository '/x\\u{a}\\u{1b}[2J' changed since you approved it \
             (c45\\u{202e} → 869d030); run the command again"
        );
    }

    #[test]
    fn fork_not_approved_with_an_unknown_commit_says_so() {
        let err = Error::ForkNotApproved {
            pr: 7,
            head_repo: None,
            head_label: None,
            commit: None,
        };
        assert!(err.to_string().ends_with("Commit: unknown"), "{err}");
    }
}

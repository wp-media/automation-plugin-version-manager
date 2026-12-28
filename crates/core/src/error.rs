//! Error types for the APVM core library.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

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
    /// toolchain that is unavailable on the host OS (for a version that could
    /// be a release, once GitHub has none: a release is only downloaded, so it
    /// needs no toolchain). Imagify is the current case: its official packaging script (`bin/build-zip.sh`) needs a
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
         approved: building it would run that fork's own scripts (npm, composer) {}. Commit: {}",
        fork_origin(head_label.as_deref(), head_repo.as_deref()),
        where_run(*in_container),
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
        /// Whether the build was asked for in a container
        /// ([`BuildRequest::container`](crate::BuildRequest::container)): the
        /// message then tells what the scripts reach from there.
        in_container: bool,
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
         code's own scripts (npm, composer) {}. Commit: {}",
        apvm_sites::printable(&path.to_string_lossy()),
        where_run(*in_container),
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
        /// Whether the build was asked for in a container, as in
        /// [`Error::ForkNotApproved`].
        in_container: bool,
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

    /// The GitHub repository a build was asked to use instead of the
    /// project's (build-sources C) does not exist, or the token cannot
    /// see it (GitHub answers 404 for a private repository it hides).
    /// The name is shown cut and escaped.
    #[error(
        "Repository '{}' was not found on GitHub: check the name; a private repository \
         needs a GitHub token with access to it",
        shown_repo(repo)
    )]
    SourceRepoNotFound {
        /// The repository as given, `owner/repo`.
        repo: String,
    },

    /// The GitHub repository a build was asked to use instead of the
    /// project's (build-sources C) cannot be used as asked: an invalid
    /// `owner/repo` ([`InvalidGitHubRepo`](crate::git::InvalidGitHubRepo)
    /// converts into it), the project's own repository, a ref kind it
    /// refuses, or code that is not the project's. The text is a whole
    /// message, shown with control characters escaped.
    #[error("{}", apvm_sites::printable(.0))]
    InvalidSourceRepo(String),

    /// A build from another GitHub repository (build-sources C) whose owner
    /// is not trusted, built without an approval: nothing was served,
    /// cloned or run. Retry with
    /// [`ForkApproval::Commit`](crate::ForkApproval::Commit) of `commit` (or
    /// `Any`). The repository, reference and commit are shown cut and
    /// escaped (they come from the caller and from GitHub).
    #[error(
        "'{}' of {} is not from the project's repository and was not approved: building it \
         would run that repository's own scripts (npm, composer) {}. {}",
        crate::git::shown_ref(reference),
        shown_repo(repo),
        where_run(*in_container),
        approve_commit_text(commit.as_deref())
    )]
    SourceRepoNotTrusted {
        /// The repository, `owner/repo` (GitHub's canonical name).
        repo: String,
        /// The reference as the caller gave it (e.g. `pr:12`, `develop`).
        reference: String,
        /// The full commit SHA an approval must name; `None` when unknown
        /// (only [`ForkApproval::Any`](crate::ForkApproval::Any) passes then).
        commit: Option<String>,
        /// Whether the build was asked for in a container, as in
        /// [`Error::ForkNotApproved`].
        in_container: bool,
    },

    /// A build from another GitHub repository (build-sources C) approved
    /// ([`ForkApproval::Commit`](crate::ForkApproval::Commit)) for another
    /// commit than its reference resolves to now (a push after approval, a
    /// prefix, or an unknown commit): nothing was served, cloned or run.
    /// The repository and the approved value are shown cut and escaped;
    /// the message ends with how to approve (its current commit when known,
    /// else any commit).
    #[error(
        "{} changed since it was approved ({} → {}); {}",
        shown_repo(repo),
        short_commit(approved),
        current.as_deref().map_or_else(|| "unknown".to_string(), short_commit),
        stale_source_end(current.as_deref())
    )]
    SourceRepoApprovalStale {
        /// The repository, `owner/repo` (GitHub's canonical name).
        repo: String,
        /// The commit the caller approved, as given.
        approved: String,
        /// The full commit SHA the reference resolves to now; `None` when
        /// unknown.
        current: Option<String>,
    },

    /// Build error.
    #[error("Build error: {0}")]
    Build(String),

    /// A build in a container that could not start, or did not end well there.
    /// A command of the build that fails is [`Error::Build`], as on the system.
    #[error("{error}")]
    Container {
        /// Why; its text is safe to print and names no option of the CLI.
        /// Boxed to keep [`Error`] small.
        #[source]
        error: Box<apvm_container::Error>,
        /// Whether the code is not trusted: then never send anybody to a build
        /// on the system.
        untrusted: bool,
    },

    /// A build or warm that reached one of its time limits
    /// ([`BuildLimits`](crate::BuildLimits)) and was stopped: the processes
    /// it ran were killed (on Windows only the running command itself) and
    /// its temporary workspace was removed. Files it had already put in the
    /// output directory stay there, complete, but may not be all of them.
    /// The step's name is shown cut and escaped.
    #[error("The build was stopped: {}", timed_out_text(*limit, step.as_deref()))]
    BuildTimedOut {
        /// The limit it reached.
        limit: Duration,
        /// The step that did not finish in time; `None` when it was the
        /// limit of the whole build.
        step: Option<String>,
    },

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

    /// apvm downloads no releases of this project: it has none, or only some
    /// of them have a zip.
    #[error("{}", releases_text(project, tag, unsupported.as_deref()))]
    ReleasesNotAvailable {
        /// The project name.
        project: String,
        /// The tag that was attempted.
        tag: String,
        /// Why it cannot be built on this platform either, and where it can
        /// be: the text of [`Self::PlatformUnsupported`]. `None` if it can be
        /// built as asked.
        unsupported: Option<String>,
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

    /// A license ([`crate::license`]) that is invalid, not stored, or that
    /// the project does not take, or an unusable license file. A refused
    /// value is never repeated: it may be a key.
    #[error("{0}")]
    License(#[from] crate::license::LicenseError),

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

    /// Agent skill management error (only CLI).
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

impl Error {
    /// This error of a trust gate ([`crate::commands::trust`]), told for the
    /// place that the build was asked for in. The gates know only whose code it
    /// is, and their refusals speak of a build on the system.
    ///
    /// # Arguments
    ///
    /// * `container` - Whether it was asked for in a container
    ///
    /// # Returns
    ///
    /// The error, with `in_container` set if it has one.
    pub(crate) fn for_build_in(mut self, container: bool) -> Self {
        if let Self::ForkNotApproved { in_container, .. }
        | Self::LocalRepoNotTrusted { in_container, .. }
        | Self::SourceRepoNotTrusted { in_container, .. } = &mut self
        {
            *in_container = container;
        }
        self
    }
}

/// The text of [`Error::ReleasesNotAvailable`].
///
/// # Arguments
///
/// * `project` - The project
/// * `tag` - The tag that was asked for
/// * `unsupported` - Why it cannot be built on this platform, and where it can
///   be; `None` if it can
fn releases_text(project: &str, tag: &str, unsupported: Option<&str>) -> String {
    let (elsewhere, advice) = match unsupported {
        Some(why) => (format!("\n{why}\n"), "There, use a git reference instead:"),
        None => (String::new(), "Use a git reference instead:"),
    };
    let tag = crate::git::shown_ref(tag);
    format!(
        "apvm does not download releases of '{project}'.\n\
         {elsewhere}\n\
         {advice}\n\
         \n\
         - tag:{tag}       → Build from tag\n\
         - branch:develop  → Build from branch\n\
         - pr:123          → Build from pull request"
    )
}

/// Where the scripts of code that is not approved would run, and what they
/// could do there. What it promises of a container is kept by
/// `crate::build::container`, which starts no such code beside anything of this
/// machine.
///
/// # Arguments
///
/// * `in_container` - Whether the build was asked for in a container
const fn where_run(in_container: bool) -> &'static str {
    if in_container {
        "in a container, where they cannot read your files, keys or token but reach the \
         internet and your network"
    } else {
        "on this machine with your permissions"
    }
}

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

/// The most characters of a repository name messages show: the longest
/// valid `owner/repo` (39 + 1 + 100), so a valid name is never cut.
const MAX_SHOWN_REPO_CHARS: usize = 140;

/// An `owner/repo` for messages: cut to [`MAX_SHOWN_REPO_CHARS`] (`…`
/// marks a cut) and escaped; it comes from the caller or from GitHub.
///
/// # Arguments
///
/// * `repo` - The repository name, of any length and content
fn shown_repo(repo: &str) -> String {
    apvm_sites::printable_clipped_to(repo, MAX_SHOWN_REPO_CHARS)
}

/// How to approve a source-repository build, the end of
/// [`Error::SourceRepoNotTrusted`]'s message: by its full commit (cut and
/// escaped, it comes from GitHub) when known, else only for any commit.
///
/// # Arguments
///
/// * `commit` - The commit an approval must name, when known
fn approve_commit_text(commit: Option<&str>) -> String {
    match commit {
        Some(commit) => format!(
            "Approve commit {} to build it",
            apvm_sites::printable_clipped(commit)
        ),
        None => format!("Its {UNKNOWN_COMMIT_APPROVAL}"),
    }
}

/// How an approval with an unknown commit works, shared by the
/// source-repository messages (sentence case added by the caller).
const UNKNOWN_COMMIT_APPROVAL: &str = "commit is unknown: only an approval of any commit builds it";

/// How to approve again, the end of [`Error::SourceRepoApprovalStale`]'s
/// message: its current commit when known, else only any commit (there is
/// no commit to name).
///
/// # Arguments
///
/// * `current` - The commit the reference resolves to now, when known
fn stale_source_end(current: Option<&str>) -> String {
    match current {
        Some(_) => "approve its current commit to build it".to_string(),
        None => format!("its {UNKNOWN_COMMIT_APPROVAL}"),
    }
}

impl From<crate::git::InvalidGitHubRepo> for Error {
    /// An invalid `owner/repo` as [`Error::InvalidSourceRepo`]: its message
    /// already shows the input cut and escaped.
    fn from(error: crate::git::InvalidGitHubRepo) -> Self {
        Self::InvalidSourceRepo(error.to_string())
    }
}

/// What did not finish in time, the end of [`Error::BuildTimedOut`]'s
/// message.
///
/// # Arguments
///
/// * `limit` - The limit reached
/// * `step` - The step's name (cut and escaped here); `None`: the build
pub(crate) fn timed_out_text(limit: Duration, step: Option<&str>) -> String {
    let limit = limit_text(limit);
    match step {
        Some(step) => format!(
            "step '{}' did not finish within {limit}",
            apvm_sites::printable_clipped(step)
        ),
        None => format!("it did not finish within {limit}"),
    }
}

/// A time limit for messages, exact, in the largest unit that needs no
/// fraction: `1 h`, `90 min`, `45 s`, `1500 ms`. Below a millisecond as Rust
/// shows it (`1.5µs`).
pub(crate) fn limit_text(limit: Duration) -> String {
    let millis = limit.as_millis();
    if limit.is_zero() || !limit.subsec_nanos().is_multiple_of(1_000_000) {
        return format!("{limit:?}");
    }
    [(3_600_000, "h"), (60_000, "min"), (1_000, "s")]
        .into_iter()
        .find(|(unit, _)| millis.is_multiple_of(*unit))
        .map_or_else(
            || format!("{millis} ms"),
            |(unit, name)| format!("{} {name}", millis / unit),
        )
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
            unsupported: None,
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
                unsupported: None,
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

    /// Imagify has releases, a few of them with a zip.
    #[test]
    fn a_release_that_is_not_downloaded_comes_with_advice_that_works_here() {
        let text = |unsupported: Option<Error>| {
            let error = Error::ReleasesNotAvailable {
                project: "imagify".into(),
                tag: "v2.3.5".into(),
                unsupported: unsupported.map(|error| error.to_string()),
            };
            error.to_string()
        };
        let references = "- tag:v2.3.5       → Build from tag\n\
             - branch:develop  → Build from branch\n\
             - pr:123          → Build from pull request";
        let first = "apvm does not download releases of 'imagify'.";
        assert_eq!(
            text(None),
            format!("{first}\n\nUse a git reference instead:\n\n{references}")
        );
        let windows = Error::PlatformUnsupported {
            project: "imagify".into(),
            platform: "windows".into(),
            reason: "Build on macOS or Linux, or use WSL.".into(),
        };
        assert_eq!(
            text(Some(windows)),
            format!(
                "{first}\n\n\
                 Building 'imagify' is not supported on windows.\n\
                 Build on macOS or Linux, or use WSL.\n\n\
                 There, use a git reference instead:\n\n{references}"
            )
        );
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
    fn source_repo_not_trusted_ends_with_how_to_approve() {
        let sha = "c45bc8f".repeat(5) + "c45bc";
        let err = Error::SourceRepoNotTrusted {
            repo: "jay23606/wp-rocket".into(),
            reference: "pr:12".into(),
            commit: Some(sha.clone()),
            in_container: false,
        };
        assert_eq!(
            err.to_string(),
            format!(
                "'pr:12' of jay23606/wp-rocket is not from the project's repository and was \
                 not approved: building it would run that repository's own scripts (npm, \
                 composer) on this machine with your permissions. Approve commit {sha} to \
                 build it"
            )
        );
        let unknown = Error::SourceRepoNotTrusted {
            repo: "jay23606/wp-rocket".into(),
            reference: "develop".into(),
            commit: None,
            in_container: false,
        };
        assert!(
            unknown
                .to_string()
                .ends_with("Its commit is unknown: only an approval of any commit builds it"),
            "{unknown}"
        );
    }

    #[test]
    fn source_repo_errors_escape_and_cut_what_they_show() {
        let hostile = "x\n\u{1b}[2J\u{202e}";
        let not_trusted = Error::SourceRepoNotTrusted {
            repo: format!("o/{hostile}"),
            reference: format!("pr:{hostile}"),
            commit: Some(hostile.into()),
            in_container: false,
        };
        let stale = Error::SourceRepoApprovalStale {
            repo: format!("o/{hostile}"),
            approved: hostile.into(),
            current: Some(hostile.into()),
        };
        let missing = Error::SourceRepoNotFound {
            repo: format!("o/{hostile}"),
        };
        let invalid = Error::InvalidSourceRepo(format!("bad {hostile}"));
        for err in [not_trusted, stale, missing, invalid] {
            let text = err.to_string();
            for raw in ['\n', '\u{1b}', '\u{202e}'] {
                assert!(!text.contains(raw), "{raw:?} in {text}");
            }
            assert!(text.contains("x\\u{a}\\u{1b}[2J\\u{202e}"), "{text}");
        }
        // A flood is cut; the longest valid name (39 + 1 + 100) is not.
        let longest = format!("{}/{}", "o".repeat(39), "r".repeat(100));
        let missing = Error::SourceRepoNotFound {
            repo: longest.clone(),
        };
        assert!(
            missing.to_string().contains(&format!("'{longest}'")),
            "{missing}"
        );
        let flood = Error::SourceRepoNotFound {
            repo: "r".repeat(5_000),
        };
        assert!(
            flood
                .to_string()
                .contains(&format!("'{}…'", "r".repeat(MAX_SHOWN_REPO_CHARS))),
            "{flood}"
        );
        let flood = Error::SourceRepoNotTrusted {
            repo: "o/r".into(),
            reference: "b".repeat(5_000),
            commit: Some("c".repeat(5_000)),
            in_container: false,
        };
        assert!(flood.to_string().len() < 1_000, "{flood}");
    }

    #[test]
    fn source_repo_stale_and_not_found_messages() {
        let stale = Error::SourceRepoApprovalStale {
            repo: "jay23606/wp-rocket".into(),
            approved: "a219de9".repeat(5) + "a219d",
            current: Some("c45bc8f".repeat(5) + "c45bc"),
        };
        assert_eq!(
            stale.to_string(),
            "jay23606/wp-rocket changed since it was approved (a219de9 → c45bc8f); \
             approve its current commit to build it"
        );
        let unknown = Error::SourceRepoApprovalStale {
            repo: "o/r".into(),
            approved: "a1".into(),
            current: None,
        };
        assert_eq!(
            unknown.to_string(),
            "o/r changed since it was approved (a1 → unknown); its commit is unknown: \
             only an approval of any commit builds it"
        );
        let missing = Error::SourceRepoNotFound { repo: "o/r".into() };
        assert_eq!(
            missing.to_string(),
            "Repository 'o/r' was not found on GitHub: check the name; a private \
             repository needs a GitHub token with access to it"
        );
    }

    #[test]
    fn an_invalid_github_repo_becomes_invalid_source_repo() {
        let Err(invalid) = crate::git::GitHubRepo::parse("https://x\u{1b}") else {
            panic!("a URL must be refused");
        };
        let shown = invalid.to_string();
        let err = Error::from(invalid);
        assert!(
            matches!(&err, Error::InvalidSourceRepo(text) if *text == shown),
            "{err:?}"
        );
        assert_eq!(err.to_string(), shown, "already escaped: shown unchanged");
        assert!(!shown.contains('\u{1b}'), "{shown}");
    }

    #[test]
    fn a_timed_out_build_names_its_limit_and_step() {
        let timed_out = |secs, step: Option<&str>| {
            Error::BuildTimedOut {
                limit: Duration::from_secs(secs),
                step: step.map(str::to_string),
            }
            .to_string()
        };
        assert_eq!(
            timed_out(3_600, None),
            "The build was stopped: it did not finish within 1 h"
        );
        assert_eq!(
            timed_out(1_800, Some("npm ci")),
            "The build was stopped: step 'npm ci' did not finish within 30 min"
        );
        assert!(timed_out(1, Some("a\n\u{1b}")).contains("'a\\u{a}\\u{1b}'"));
        assert!(timed_out(1, Some(&"x".repeat(5_000))).len() < 200);
    }

    #[test]
    fn limits_are_shown_exactly_in_the_largest_whole_unit() {
        for (limit, shown) in [
            (Duration::from_secs(86_400), "24 h"),
            (Duration::from_secs(5_400), "90 min"),
            (Duration::from_secs(61), "61 s"),
            (Duration::from_millis(1_500), "1500 ms"),
            (Duration::from_nanos(1_500), "1.5µs"),
            (Duration::ZERO, "0ns"),
            (Duration::MAX, "18446744073709551615.999999999s"),
        ] {
            assert_eq!(limit_text(limit), shown);
        }
    }

    #[test]
    fn fork_not_approved_with_an_unknown_commit_says_so() {
        let err = Error::ForkNotApproved {
            pr: 7,
            head_repo: None,
            head_label: None,
            commit: None,
            in_container: false,
        };
        assert!(err.to_string().ends_with("Commit: unknown"), "{err}");
    }

    #[test]
    fn only_refusals_of_untrusted_code_are_told_for_a_container() {
        let refusals = [
            Error::ForkNotApproved {
                pr: 7,
                head_repo: None,
                head_label: None,
                commit: None,
                in_container: false,
            },
            Error::LocalRepoNotTrusted {
                path: "/r".into(),
                origin: None,
                reason: Box::new(crate::git::UntrustedReason::NoOrigin),
                commit: "c".into(),
                in_container: false,
            },
            Error::SourceRepoNotTrusted {
                repo: "o/r".into(),
                reference: "main".into(),
                commit: None,
                in_container: false,
            },
        ];
        for refusal in refusals {
            let on_system = refusal.to_string();
            assert_eq!(on_system.matches(where_run(false)).count(), 1);
            let refusal = refusal.for_build_in(true);
            let expected = on_system.replace(where_run(false), where_run(true));
            assert_eq!(refusal.to_string(), expected);
            assert_eq!(refusal.for_build_in(false).to_string(), on_system);
        }
        let other = Error::Build("b".into()).for_build_in(true);
        assert!(matches!(other, Error::Build(text) if text == "b"));
    }
}

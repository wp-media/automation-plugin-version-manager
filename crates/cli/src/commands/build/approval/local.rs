//! The texts of the trust prompt for a `--repo` clone the core refused
//! ([`Error::LocalRepoNotTrusted`](apvm_core::Error::LocalRepoNotTrusted),
//! plan §4.1): the question, and the refusals when it is not approved or
//! the approval went stale
//! ([`Error::LocalApprovalStale`](apvm_core::Error::LocalApprovalStale)).
//!
//! Repository-controlled text (the path, `origin`'s URL, branch and remote
//! names) is escaped with [`printable`], so it cannot forge lines or drive
//! the terminal.

use std::path::{Path, PathBuf};

use apvm_core::git::UntrustedReason;
use apvm_sites::printable;

use super::{Place, short, what_runs};

/// A local repository the core refused: the fields of
/// [`Error::LocalRepoNotTrusted`](apvm_core::Error::LocalRepoNotTrusted) the
/// texts need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalRefusal {
    /// The repository's work-tree root.
    pub(super) path: PathBuf,
    /// Why it is untrusted.
    pub(super) reason: UntrustedReason,
}

/// The question (plan §4.1): the repository and why it is untrusted, what
/// building it means, the commit approved, then `Build it? [y/N] `.
///
/// # Arguments
///
/// * `refusal` - The refused repository
/// * `commit` - The commit a yes approves (shown shortened)
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `place` - Where it would be built
pub(super) fn prompt(
    refusal: &LocalRefusal,
    commit: &str,
    registry: &str,
    place: Place<'_>,
) -> String {
    format!(
        "⚠  {path} {reason}.\n   \
         {runs}\n   \
         Commit: {commit}\n\
         Build it? [y/N] ",
        runs = what_runs("that code's", registry, place),
        path = path_text(refusal),
        reason = reason_text(&refusal.reason, registry),
        commit = short(commit),
    )
}

/// The refusal when nobody can be asked (stdin or stderr is not a
/// terminal): the user must opt in up front.
///
/// # Arguments
///
/// * `refusal` - The refused repository
/// * `registry` - The plugin's registry repository (`owner/repo`)
pub(super) fn non_interactive_message(refusal: &LocalRefusal, registry: &str) -> String {
    format!(
        "Local repository '{}' {}; re-run with --trust-fork to build it",
        path_text(refusal),
        reason_text(&refusal.reason, registry)
    )
}

/// The refusal when the user answered anything but yes.
///
/// # Arguments
///
/// * `refusal` - The refused repository
pub(super) fn declined_message(refusal: &LocalRefusal) -> String {
    format!(
        "Local repository '{}' was not approved; nothing was built",
        path_text(refusal)
    )
}

/// The refusal when the ref resolved to another commit on the retry than
/// the one approved (e.g. `HEAD` moved meanwhile).
///
/// # Arguments
///
/// * `path` - The repository's work-tree root
/// * `approved` - The commit approved
/// * `current` - The commit the ref resolves to now
pub(super) fn stale_message(path: &Path, approved: &str, current: &str) -> String {
    format!(
        "Local repository '{}' changed since you approved it ({} → {}); run the command again",
        printable(&path.to_string_lossy()),
        short(approved),
        short(current)
    )
}

/// Why the repository is untrusted, worded to follow its path (§4.1),
/// escaped.
///
/// # Arguments
///
/// * `reason` - The core's reason
/// * `registry` - The plugin's registry repository (`owner/repo`)
fn reason_text(reason: &UntrustedReason, registry: &str) -> String {
    let owner = registry_owner(registry);
    match reason {
        UntrustedReason::NoOrigin => "has no 'origin' remote".to_string(),
        UntrustedReason::ForeignOrigin { url } => format!(
            "is not a repository of {owner} on github.com (origin: {})",
            printable(url)
        ),
        UntrustedReason::PullRequestCheckout { branch, pr } => format!(
            "has branch '{}' checked out from PR #{pr}, which may come from a fork",
            printable(branch)
        ),
        UntrustedReason::ForeignTracking {
            branch,
            remote,
            url,
        } => format!(
            "has branch '{}' tracking remote '{}' ({}), which is not a repository of {owner} \
             on github.com",
            printable(branch),
            printable(remote),
            printable(url)
        ),
    }
}

/// The owner of the registry repository `owner/repo` (any repository of it
/// is trusted, plan S16); `registry` itself when it has no `/`.
///
/// # Arguments
///
/// * `registry` - The plugin's registry repository (`owner/repo`)
fn registry_owner(registry: &str) -> &str {
    registry
        .split_once('/')
        .map_or(registry, |(owner, _)| owner)
}

/// The repository's path, escaped.
///
/// # Arguments
///
/// * `refusal` - The refused repository
fn path_text(refusal: &LocalRefusal) -> String {
    printable(&refusal.path.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commit in these tests.
    const SHA: &str = "c45bc8f0123456789abcdef0123456789abcdef0";
    /// The registry repository in these tests.
    const REGISTRY: &str = "wp-media/wp-rocket";

    /// A refusal of `/home/me/src/wp-rocket` for `reason`.
    fn refusal(reason: UntrustedReason) -> LocalRefusal {
        LocalRefusal {
            path: PathBuf::from("/home/me/src/wp-rocket"),
            reason,
        }
    }

    /// The question's first line for `reason`.
    fn first_line(reason: UntrustedReason) -> String {
        let question = prompt(&refusal(reason), SHA, REGISTRY, Place::System(None));
        question.lines().next().unwrap_or_default().to_string()
    }

    #[test]
    fn prompt_for_a_foreign_origin_matches_the_plan() {
        let question = prompt(
            &refusal(UntrustedReason::ForeignOrigin {
                url: "https://github.com/jay23606/wp-rocket".to_string(),
            }),
            SHA,
            REGISTRY,
            Place::System(None),
        );
        assert_eq!(
            question,
            "⚠  /home/me/src/wp-rocket is not a repository of wp-media on github.com \
             (origin: https://github.com/jay23606/wp-rocket).\n   \
             Building it runs that code's npm/composer scripts on this machine, with your\n   \
             permissions (files, SSH keys, tokens). Continue only if you trust this code.\n   \
             Commit: c45bc8f\n\
             Build it? [y/N] "
        );
    }

    #[test]
    fn prompt_names_each_reason() {
        assert_eq!(
            first_line(UntrustedReason::NoOrigin),
            "⚠  /home/me/src/wp-rocket has no 'origin' remote."
        );
        assert_eq!(
            first_line(UntrustedReason::PullRequestCheckout {
                branch: "fix".to_string(),
                pr: 9172,
            }),
            "⚠  /home/me/src/wp-rocket has branch 'fix' checked out from PR #9172, \
             which may come from a fork."
        );
        assert_eq!(
            first_line(UntrustedReason::ForeignTracking {
                branch: "fix".to_string(),
                remote: "jay".to_string(),
                url: "https://github.com/jay23606/wp-rocket".to_string(),
            }),
            "⚠  /home/me/src/wp-rocket has branch 'fix' tracking remote 'jay' \
             (https://github.com/jay23606/wp-rocket), which is not a repository of wp-media \
             on github.com."
        );
    }

    #[test]
    fn registry_owner_is_the_part_before_the_slash() {
        assert_eq!(registry_owner("wp-media/wp-rocket"), "wp-media");
        assert_eq!(registry_owner("wp-media"), "wp-media");
        assert_eq!(registry_owner(""), "");
    }

    #[test]
    fn repository_text_is_escaped_everywhere() {
        let forged = LocalRefusal {
            path: PathBuf::from("/x\n\u{1b}[2J"),
            reason: UntrustedReason::ForeignTracking {
                branch: "b\u{202e}".to_string(),
                remote: "r\r".to_string(),
                url: "https://e.com/o/r\u{7}".to_string(),
            },
        };
        let texts = [
            prompt(&forged, "\u{1b}abc", REGISTRY, Place::System(None)),
            non_interactive_message(&forged, REGISTRY),
            declined_message(&forged),
            stale_message(&forged.path, SHA, "\u{202e}def"),
        ];
        for text in texts {
            // The prompt's own line breaks stay; no forged one, no escape.
            assert!(!text.contains("/x\n"), "{text:?}");
            for raw in ['\u{1b}', '\u{202e}', '\r', '\u{7}'] {
                assert!(!text.contains(raw), "{raw:?} in {text:?}");
            }
            assert!(text.contains("/x\\u{a}\\u{1b}[2J"), "{text:?}");
        }
    }

    #[test]
    fn refusals_name_the_repository_and_what_to_do() {
        let foreign = refusal(UntrustedReason::ForeignOrigin {
            url: "https://github.com/jay23606/wp-rocket".to_string(),
        });
        assert_eq!(
            non_interactive_message(&foreign, REGISTRY),
            "Local repository '/home/me/src/wp-rocket' is not a repository of wp-media on \
             github.com (origin: https://github.com/jay23606/wp-rocket); re-run with --trust-fork to \
             build it"
        );
        assert_eq!(
            non_interactive_message(&refusal(UntrustedReason::NoOrigin), REGISTRY),
            "Local repository '/home/me/src/wp-rocket' has no 'origin' remote; re-run with \
             --trust-fork to build it"
        );
        assert_eq!(
            declined_message(&foreign),
            "Local repository '/home/me/src/wp-rocket' was not approved; nothing was built"
        );
        assert_eq!(
            stale_message(
                &foreign.path,
                SHA,
                "def5678def5678def5678def5678def5678def56"
            ),
            "Local repository '/home/me/src/wp-rocket' changed since you approved it \
             (c45bc8f → def5678); run the command again"
        );
    }
}

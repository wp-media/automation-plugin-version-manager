//! The texts of the trust prompt for a `--from-repo` build the core refused
//! ([`Error::SourceRepoNotTrusted`](apvm_core::Error::SourceRepoNotTrusted),
//! build-sources S8): the question, and the refusals when it is not
//! approved, has no commit to bind, or the approval went stale
//! ([`Error::SourceRepoApprovalStale`](apvm_core::Error::SourceRepoApprovalStale)).
//!
//! Every name shown comes from GitHub (the canonical `owner/repo`) or was
//! typed (the reference), so it is cut and escaped: it cannot forge lines
//! or drive the terminal.

use apvm_sites::printable_clipped_to;

use super::{Place, short, what_runs};

/// The most characters of a repository name shown: the longest valid
/// `owner/repo` (39 + 1 + 100), as the core shows it.
const MAX_SHOWN_REPO_CHARS: usize = 140;

/// The question: whose code this is instead of the registry's, what
/// building it means, the commit approved, then `Build it? [y/N] `.
///
/// # Arguments
///
/// * `repo` - The repository, `owner/repo` (GitHub's canonical name)
/// * `commit` - The commit a yes approves (shown shortened)
/// * `registry` - The plugin's registry repository (`owner/repo`)
/// * `place` - Where it would be built
pub(super) fn prompt(repo: &str, commit: &str, registry: &str, place: Place<'_>) -> String {
    format!(
        "⚠  This build uses code from {repo}, not from {registry}.\n   \
         {runs}\n   \
         Commit: {commit}\n\
         Build it? [y/N] ",
        runs = what_runs("that code's", registry, place),
        repo = shown(repo),
        registry = shown(registry),
        commit = short(commit),
    )
}

/// The refusal when nobody can be asked (stdin or stderr is not a
/// terminal): the user must opt in up front.
///
/// # Arguments
///
/// * `repo` - The repository, `owner/repo`
/// * `registry` - The plugin's registry repository (`owner/repo`)
pub(super) fn non_interactive_message(repo: &str, registry: &str) -> String {
    format!(
        "Repository {} is not {}'s own code; re-run with --trust-fork to build it",
        shown(repo),
        shown(registry)
    )
}

/// The refusal when the user answered anything but yes.
///
/// # Arguments
///
/// * `repo` - The repository, `owner/repo`
pub(super) fn declined_message(repo: &str) -> String {
    format!(
        "Code from {} was not approved; nothing was built (--trust-fork builds it without \
         asking)",
        shown(repo)
    )
}

/// The refusal when the reference's commit is unknown: an approval is
/// bound to one commit, so only `--trust-fork` (any commit) could build
/// it. (The core refuses an unpinned reference earlier; this is defense in
/// depth.)
///
/// # Arguments
///
/// * `repo` - The repository, `owner/repo`
/// * `reference` - The reference as typed
pub(super) fn unknown_commit_message(repo: &str, reference: &str) -> String {
    format!(
        "'{}' of {} has no known commit, so it can't be approved for one commit; re-run \
         with --trust-fork to build it",
        apvm_core::git::shown_ref(reference),
        shown(repo)
    )
}

/// The refusal when the reference moved between the approval and the
/// build: never asked again (the user reviews the new commit by running
/// the command again).
///
/// # Arguments
///
/// * `repo` - The repository, `owner/repo`
/// * `approved` - The commit approved
/// * `current` - The commit it resolves to now; `None` when unknown
pub(super) fn stale_message(repo: &str, approved: &str, current: Option<&str>) -> String {
    format!(
        "Repository {} changed since you approved it ({} → {}); run the command again",
        shown(repo),
        short(approved),
        current.map_or_else(|| "unknown".to_string(), short)
    )
}

/// A repository name for messages, cut to [`MAX_SHOWN_REPO_CHARS`] (`…`
/// marks a cut) and escaped.
///
/// # Arguments
///
/// * `repo` - `owner/repo`
fn shown(repo: &str) -> String {
    printable_clipped_to(repo, MAX_SHOWN_REPO_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commit in these tests.
    const SHA: &str = "c45bc8f0123456789abcdef0123456789abcdef0";
    /// The registry repository in these tests.
    const REGISTRY: &str = "wp-media/wp-rocket";
    /// A name with a forged line, a terminal escape and a bidi override.
    const HOSTILE: &str = "o/r\n\u{1b}[2J\u{202e}";

    #[test]
    fn prompt_matches_the_plan() {
        assert_eq!(
            prompt("jay23606/wp-rocket", SHA, REGISTRY, Place::System(None)),
            "⚠  This build uses code from jay23606/wp-rocket, not from wp-media/wp-rocket.\n   \
             Building it runs that code's npm/composer scripts on this machine, with your\n   \
             permissions (files, SSH keys, tokens). Continue only if you trust this code.\n   \
             Commit: c45bc8f\n\
             Build it? [y/N] "
        );
    }

    #[test]
    fn every_text_escapes_the_names_it_shows() {
        let texts = [
            prompt(HOSTILE, HOSTILE, HOSTILE, Place::System(None)),
            non_interactive_message(HOSTILE, HOSTILE),
            declined_message(HOSTILE),
            unknown_commit_message(HOSTILE, HOSTILE),
            stale_message(HOSTILE, HOSTILE, Some(HOSTILE)),
        ];
        for text in texts {
            assert!(
                !text.contains('\u{1b}') && !text.contains('\u{202e}'),
                "{text:?}"
            );
            assert!(text.contains("o/r\\u{a}"), "{text:?}");
        }
        // The prompt's only line ends are its own.
        assert_eq!(
            prompt(HOSTILE, SHA, HOSTILE, Place::System(None))
                .lines()
                .count(),
            5
        );
    }

    #[test]
    fn a_huge_name_is_cut_but_the_longest_valid_one_is_whole() {
        let huge = "o/".to_string() + &"r".repeat(10_000);
        assert!(declined_message(&huge).len() < 1_000);
        assert!(prompt(&huge, SHA, REGISTRY, Place::System(None)).len() < 1_500);
        let longest = format!("{}/{}", "o".repeat(39), "r".repeat(100));
        assert!(declined_message(&longest).contains(&longest));
        assert!(!declined_message(&longest).contains('…'));
    }

    #[test]
    fn refusals_name_trust_fork_where_it_helps() {
        assert_eq!(
            non_interactive_message("jay23606/wp-rocket", REGISTRY),
            "Repository jay23606/wp-rocket is not wp-media/wp-rocket's own code; re-run with \
             --trust-fork to build it"
        );
        assert_eq!(
            declined_message("jay23606/wp-rocket"),
            "Code from jay23606/wp-rocket was not approved; nothing was built (--trust-fork \
             builds it without asking)"
        );
        assert_eq!(
            unknown_commit_message("jay23606/wp-rocket", "develop"),
            "'develop' of jay23606/wp-rocket has no known commit, so it can't be approved for \
             one commit; re-run with --trust-fork to build it"
        );
    }

    #[test]
    fn stale_message_shows_both_commits_or_unknown() {
        let current = "def5678".repeat(5) + "abcde";
        assert_eq!(
            stale_message("o/r", SHA, Some(&current)),
            "Repository o/r changed since you approved it (c45bc8f → def5678); run the \
             command again"
        );
        assert_eq!(
            stale_message("o/r", SHA, None),
            "Repository o/r changed since you approved it (c45bc8f → unknown); run the \
             command again"
        );
    }
}

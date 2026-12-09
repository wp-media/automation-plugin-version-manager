//! `--from-repo <OWNER/REPO>` of `apvm build` and `apvm wp install`: build
//! a registered plugin from another github.com repository (build-sources
//! C, plan S7–S13). The core does the work
//! ([`apvm_core::BuildRequest::from_repo`]); this module words the display
//! and the front end's early refusal of a release reference (S11).

use apvm_core::git::GitHubRepo;
use apvm_sites::printable;

/// The `Source:` line of such a build's summary: it is never cached (S9).
pub const SOURCE_SUMMARY: &str = "not cached (other repository)";

/// What follows such a build's reference in the `Reference:` and `Build
/// complete:` lines: ` (repo: <owner/repo>)`, escaped ([`printable`]).
/// The `Reference:` line shows the typed name, the summary GitHub's
/// canonical one (S12).
///
/// # Arguments
///
/// * `full_name` - The repository, `owner/repo`
pub fn suffix(full_name: &str) -> String {
    format!(" ({})", description(full_name))
}

/// `repo: <owner/repo>`, escaped ([`printable`]).
///
/// # Arguments
///
/// * `full_name` - The repository, `owner/repo`
pub fn description(full_name: &str) -> String {
    format!("repo: {}", printable(full_name))
}

/// Why `git_ref` can't be built from `repo`, when it is a release
/// ([`apvm_core::is_release_ref`]: `release:<tag>` or a `release:`
/// keyword): another repository's release assets are prebuilt files the
/// build gate never sees (S11). `None` for any other reference. The text
/// matches the core's own refusal.
///
/// # Arguments
///
/// * `git_ref` - The reference as typed (or normalized)
/// * `repo` - The repository it would come from
pub fn release_refusal(git_ref: &str, repo: &GitHubRepo) -> Option<String> {
    if !apvm_core::is_release_ref(git_ref) {
        return None;
    }
    Some(format!(
        "'{}' is a release: a build from another repository ({}) can't download prebuilt \
         release assets; build a branch, tag, commit or PR of it instead",
        apvm_core::git::shown_ref(git_ref),
        printable(&repo.full_name())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The repository in these tests.
    fn repo() -> GitHubRepo {
        GitHubRepo::parse("Jay23606/wp-rocket").expect("valid")
    }

    #[test]
    fn suffix_and_description_name_the_repository() {
        assert_eq!(suffix("Jay23606/wp-rocket"), " (repo: Jay23606/wp-rocket)");
        assert_eq!(description("o/r"), "repo: o/r");
    }

    #[test]
    fn suffix_escapes_what_it_is_given() {
        // A canonical name comes from GitHub: never trusted to be clean.
        assert_eq!(
            suffix("o/r\n\u{1b}[2J\u{202e}"),
            " (repo: o/r\\u{a}\\u{1b}[2J\\u{202e})"
        );
    }

    #[test]
    fn a_release_or_release_keyword_is_refused_naming_the_repository() {
        for git_ref in [
            "release:v1.2.3",
            "release:latest",
            "release:latest-stable",
            "RELEASE:previous-stable",
            " release:x ",
        ] {
            let message = release_refusal(git_ref, &repo()).expect("refused");
            assert!(
                message.contains(
                    "is a release: a build from another repository \
                     (Jay23606/wp-rocket) can't download prebuilt release assets"
                ),
                "{git_ref:?}: {message}"
            );
        }
    }

    #[test]
    fn other_references_are_not_refused() {
        for git_ref in ["pr:1", "1", "develop", "tag:latest", "abc1234", "5.6.8"] {
            assert_eq!(release_refusal(git_ref, &repo()), None, "{git_ref:?}");
        }
    }

    #[test]
    fn the_refused_reference_is_cut_and_escaped() {
        let typed = format!("release:\u{1b}[2J{}", "x".repeat(5_000));
        let message = release_refusal(&typed, &repo()).expect("refused");
        assert!(!message.contains('\u{1b}'), "{message}");
        assert!(message.len() < 1_000, "cut: {} bytes", message.len());
    }
}

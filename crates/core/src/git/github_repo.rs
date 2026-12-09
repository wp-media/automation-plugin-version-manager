//! A github.com repository named `OWNER/REPO`: the strict, validated form
//! a caller types to build from another repository (`--from-repo`).
//!
//! Only the name is accepted, never a URL or a host, so no host choice
//! reaches the token or git. A valid name holds only ASCII letters,
//! digits, `-`, `.` and `_`, and the owner never starts with `-`, so
//! [`GitHubRepo::full_name`] and the clone URL built from it
//! (`https://github.com/<owner>/<repo>.git`) can never read as a git option
//! or a path. The repository part alone may start with `-` (`a/-x`, as
//! GitHub allows): never put [`GitHubRepo::repo`] alone into an argument
//! list.

use std::fmt;

/// The most characters of a GitHub login (user or organization).
const MAX_OWNER_CHARS: usize = 39;
/// The most characters of a GitHub repository name.
const MAX_REPO_CHARS: usize = 100;

/// Why an input is refused (the text after the shown input).
const EMPTY: &str = "it is empty";
const URL: &str = "URLs and hosts are not accepted, only OWNER/REPO";
const SHAPE: &str = "it must be OWNER/REPO, with exactly one '/'";
const BAD_OWNER: &str =
    "the owner must be 1-39 ASCII letters, digits or '-', not starting with '-'";
const BAD_REPO: &str = "the repository name must be 1-100 ASCII letters, digits, '.', '_' or '-' \
                        (after one trailing '.git' is dropped)";
const DOT_REPO: &str = "the repository name cannot be '.' or '..'";

/// A github.com repository, `owner/repo`, as typed (case kept; GitHub
/// ignores case). Fields are private so every value passed
/// [`GitHubRepo::parse`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GitHubRepo {
    /// The owner's login.
    owner: String,
    /// The repository name, without a trailing `.git`.
    repo: String,
}

/// An input [`GitHubRepo::parse`] refused. Its message shows the input
/// cut and with control characters escaped, then why it was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Invalid repository '{shown}': {reason}")]
pub struct InvalidGitHubRepo {
    /// The input, cut and escaped ([`apvm_sites::printable_clipped`]).
    shown: String,
    /// Why it was refused.
    reason: &'static str,
}

impl InvalidGitHubRepo {
    /// The refusal of `input` for `reason`.
    ///
    /// # Arguments
    ///
    /// * `input` - The refused input, of any length and content
    /// * `reason` - Why it was refused
    fn new(input: &str, reason: &'static str) -> Self {
        Self {
            shown: apvm_sites::printable_clipped(input),
            reason,
        }
    }
}

impl GitHubRepo {
    /// Parses `OWNER/REPO` (no URL, no host, no surrounding spaces):
    /// `OWNER` is 1-39 of `[A-Za-z0-9-]` not starting with `-`; `REPO` is
    /// 1-100 of `[A-Za-z0-9._-]`, checked after one trailing `.git` is
    /// dropped, and neither `.` nor `..`.
    ///
    /// # Arguments
    ///
    /// * `input` - The value as typed
    ///
    /// # Errors
    ///
    /// [`InvalidGitHubRepo`] naming the first rule `input` breaks.
    pub fn parse(input: &str) -> Result<Self, InvalidGitHubRepo> {
        let refuse = |reason| InvalidGitHubRepo::new(input, reason);
        let (owner, repo) = split_owner_repo(input).map_err(refuse)?;
        let owner = checked_owner(owner).map_err(refuse)?;
        let repo = checked_repo(repo).map_err(refuse)?;
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        })
    }

    /// The owner's login, as typed.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The repository name, as typed without a trailing `.git`.
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// `owner/repo`.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// Whether this names `owner/repo`, ignoring ASCII case (as GitHub
    /// does).
    ///
    /// # Arguments
    ///
    /// * `owner` - An owner's login
    /// * `repo` - A repository name
    pub fn eq_ignore_case(&self, owner: &str, repo: &str) -> bool {
        self.owner.eq_ignore_ascii_case(owner) && self.repo.eq_ignore_ascii_case(repo)
    }
}

impl fmt::Display for GitHubRepo {
    /// Writes `owner/repo`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.repo)
    }
}

/// `input` split at its only `/`, or why it can't be.
///
/// # Arguments
///
/// * `input` - The value as typed
fn split_owner_repo(input: &str) -> Result<(&str, &str), &'static str> {
    if input.is_empty() {
        return Err(EMPTY);
    }
    // Neither part may hold `:`, so naming it a URL is the clearer refusal
    // for `https://…` and scp-like `git@host:…`.
    if input.contains(':') {
        return Err(URL);
    }
    match input.split_once('/') {
        Some((owner, repo)) if !repo.contains('/') => Ok((owner, repo)),
        _ => Err(SHAPE),
    }
}

/// `owner` when it is a valid GitHub login, else why not.
///
/// # Arguments
///
/// * `owner` - The part before the `/`
fn checked_owner(owner: &str) -> Result<&str, &'static str> {
    let valid = (1..=MAX_OWNER_CHARS).contains(&owner.len())
        && !owner.starts_with('-')
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if valid { Ok(owner) } else { Err(BAD_OWNER) }
}

/// `repo` without one trailing `.git` when the rest is a valid repository
/// name, else why not. Byte lengths equal character counts here: any
/// non-ASCII byte is refused.
///
/// # Arguments
///
/// * `repo` - The part after the `/`
fn checked_repo(repo: &str) -> Result<&str, &'static str> {
    let name = repo.strip_suffix(".git").unwrap_or(repo);
    if name == "." || name == ".." {
        return Err(DOT_REPO);
    }
    let valid = (1..=MAX_REPO_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid { Ok(name) } else { Err(BAD_REPO) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason `input` is refused, failing the test if it is accepted.
    fn refusal(input: &str) -> &'static str {
        match GitHubRepo::parse(input) {
            Ok(repo) => panic!("{input:?} was accepted as {repo:?}"),
            Err(error) => error.reason,
        }
    }

    /// The `(owner, repo)` `input` parses to, failing the test if refused.
    fn parsed(input: &str) -> (String, String) {
        match GitHubRepo::parse(input) {
            Ok(repo) => (repo.owner, repo.repo),
            Err(error) => panic!("{input:?} was refused: {error}"),
        }
    }

    #[test]
    fn accepts_owner_slash_repo_and_keeps_case() {
        for (input, owner, repo) in [
            ("wp-media/imagify-plugin", "wp-media", "imagify-plugin"),
            (
                "WP-Media/Imagify_Plugin.v2",
                "WP-Media",
                "Imagify_Plugin.v2",
            ),
            ("a/b", "a", "b"),
            ("0/_", "0", "_"),
            ("a-b-/.github", "a-b-", ".github"),
            ("a/-x", "a", "-x"),
            ("a/...", "a", "..."),
        ] {
            assert_eq!(
                parsed(input),
                (owner.to_owned(), repo.to_owned()),
                "{input}"
            );
        }
    }

    #[test]
    fn drops_exactly_one_trailing_dot_git() {
        assert_eq!(parsed("a/b.git"), ("a".into(), "b".into()));
        assert_eq!(parsed("a/b.git.git"), ("a".into(), "b.git".into()));
        // Not a `.git` suffix: the case differs, or it is not at the end.
        assert_eq!(parsed("a/b.GIT"), ("a".into(), "b.GIT".into()));
        assert_eq!(parsed("a/b.gitx"), ("a".into(), "b.gitx".into()));
        // Nothing (or only a dot) is left once `.git` is dropped.
        assert_eq!(refusal("a/.git"), BAD_REPO);
        assert_eq!(refusal("a/..git"), DOT_REPO);
        assert_eq!(refusal("a/...git"), DOT_REPO);
    }

    #[test]
    fn refuses_bad_shapes_and_urls() {
        assert_eq!(refusal(""), EMPTY);
        for input in ["ab", "a//b", "a/b/c", "/a/b", "a/b/", "a\\b"] {
            assert_eq!(refusal(input), SHAPE, "{input}");
        }
        for input in [
            "https://github.com/a/b",
            "git@github.com:a/b.git",
            "github.com:a/b",
            "ssh://git@github.com/a/b",
        ] {
            assert_eq!(refusal(input), URL, "{input}");
        }
        // A host typed in front still has two `/`.
        assert_eq!(refusal("github.com/a/b"), SHAPE);
    }

    #[test]
    fn refuses_bad_owners() {
        for input in ["/", "-a/b", "/b", "a_b/c", "a.b/c", " a/b", "a b/c", "é/b"] {
            assert_eq!(refusal(input), BAD_OWNER, "{input:?}");
        }
    }

    #[test]
    fn refuses_bad_repository_names() {
        for (input, reason) in [
            ("a/", BAD_REPO),
            ("a/.", DOT_REPO),
            ("a/..", DOT_REPO),
            ("a/b c", BAD_REPO),
            ("a/b ", BAD_REPO),
            ("a/b~", BAD_REPO),
            ("a/é", BAD_REPO),
            ("a/b@c", BAD_REPO),
        ] {
            assert_eq!(refusal(input), reason, "{input:?}");
        }
    }

    #[test]
    fn owner_and_repository_lengths_are_bounded() {
        let owner = |n| format!("{}/b", "o".repeat(n));
        assert_eq!(parsed(&owner(39)).0.len(), 39);
        assert_eq!(refusal(&owner(40)), BAD_OWNER);

        let repo = |n| format!("a/{}", "r".repeat(n));
        assert_eq!(parsed(&repo(100)).1.len(), 100);
        assert_eq!(refusal(&repo(101)), BAD_REPO);
        // The limit applies after `.git` is dropped.
        assert_eq!(parsed(&format!("{}.git", repo(100))).1.len(), 100);
        assert_eq!(refusal(&format!("{}.git", repo(101))), BAD_REPO);
    }

    #[test]
    fn refusals_show_the_input_escaped_and_cut() {
        let error = GitHubRepo::parse("a\u{1b}[31m/b").expect_err("a control character");
        assert_eq!(
            error.to_string(),
            format!("Invalid repository 'a\\u{{1b}}[31m/b': {BAD_OWNER}")
        );
        let error = GitHubRepo::parse("a/b\u{202e}\n").expect_err("invisible characters");
        assert!(
            error
                .to_string()
                .starts_with("Invalid repository 'a/b\\u{202e}\\u{a}': "),
            "{error}"
        );
        let flood = format!("a/{}", "r".repeat(5_000));
        let shown = GitHubRepo::parse(&flood).expect_err("too long").shown;
        assert_eq!(shown, format!("a/{}…", "r".repeat(62)));
    }

    #[test]
    fn full_name_display_and_accessors() {
        let repo = GitHubRepo::parse("WP-Media/Imagify.git").expect("valid");
        assert_eq!(repo.owner(), "WP-Media");
        assert_eq!(repo.repo(), "Imagify");
        assert_eq!(repo.full_name(), "WP-Media/Imagify");
        assert_eq!(repo.to_string(), repo.full_name());
    }

    #[test]
    fn eq_ignore_case_compares_both_parts_ignoring_ascii_case() {
        let repo = GitHubRepo::parse("WP-Media/Imagify-Plugin").expect("valid");
        assert!(repo.eq_ignore_case("wp-media", "imagify-plugin"));
        assert!(repo.eq_ignore_case("WP-MEDIA", "IMAGIFY-PLUGIN"));
        assert!(!repo.eq_ignore_case("wp-media", "imagify"));
        assert!(!repo.eq_ignore_case("wp-media-x", "imagify-plugin"));
        assert!(!repo.eq_ignore_case("", ""));
        // Equality itself keeps case.
        assert_ne!(
            repo,
            GitHubRepo::parse("wp-media/imagify-plugin").expect("valid")
        );
    }
}

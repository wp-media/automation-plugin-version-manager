//! Resolving a build's `GIT_REF` inside a [`LocalRepo`].
//!
//! Two steps, so the syntax is tested without git: [`classify_local_input`]
//! (pure: prefixes, keywords, name validation) and [`LocalRepo::lookup`]
//! (read-only `git rev-parse --verify --quiet --end-of-options <rev>^{commit}`
//! through [`git_in`]; `--end-of-options` keeps any input from being read as
//! an option). Prefix ideas come from [`crate::git::RefResolver`], but
//! nothing here talks to GitHub: PRs, releases and tag keywords are refused.

use super::{LocalRepo, git_in};
use crate::git::RefSource;
use crate::{Error, Result};

/// Appended to every refused input: where non-local refs are built.
const NOT_LOCAL_HINT: &str = "`--repo` builds a local ref; for a PR use `pr:N` without \
                              `--repo` (forks work), or `gh pr checkout N` then `--repo`";

/// `tag:` keywords, which pick among GitHub's tags (as in `RefResolver`).
const TAG_KEYWORDS: [&str; 4] = [
    "latest-stable",
    "previous-stable",
    "latest",
    "previous-latest",
];

/// Accepted `commit:` lengths: `RefResolver`'s minimum; 64 is the longest
/// object name (SHA-256).
const SHA_LEN: std::ops::RangeInclusive<usize> = 7..=64;

/// A ref resolved in a local repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRef {
    /// What the input named: [`RefSource::Branch`], [`RefSource::Tag`], or
    /// [`RefSource::Commit`] with the full SHA. Never a PR or release.
    pub source: RefSource,
    /// The full commit SHA (annotated tags peeled), lowercase hex.
    pub sha: String,
}

/// A syntactically valid local ref input, before any git lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LocalInput {
    /// `branch:X`: `refs/heads/X` must exist.
    Branch(String),
    /// `tag:X`: `refs/tags/X` must exist.
    Tag(String),
    /// `commit:X`: a hex SHA or prefix naming a commit object.
    Commit(String),
    /// Bare `X`: a tag, else a branch, else any revision git resolves to a
    /// commit (`HEAD`, `HEAD~2`, `origin/x`, a SHA).
    Name(String),
}

impl LocalRepo {
    /// Resolves a build's `GIT_REF` in this repository, read-only.
    ///
    /// | Input | Result |
    /// |---|---|
    /// | `branch:X` | `refs/heads/X` → `Branch(X)` |
    /// | `tag:X` | `refs/tags/X` → `Tag(X)` |
    /// | `commit:X` (hex, 7–64) | the commit X abbreviates → `Commit(full)` |
    /// | bare `X` | `refs/tags/X` → `Tag`; else `refs/heads/X` → `Branch`; else `X^{commit}` → `Commit(full)` |
    ///
    /// A bare name that is both a tag and a branch is the **tag** (as in
    /// remote builds). Prefixes are case-insensitive; surrounding whitespace
    /// is ignored.
    ///
    /// # Arguments
    /// * `input` - The ref as the user wrote it.
    ///
    /// # Returns
    /// The ref's kind and full commit SHA.
    ///
    /// # Errors
    /// * [`Error::Git`] - the input is refused before any lookup (`pr:`,
    ///   `release:`, a tag keyword, an unknown prefix, empty, a leading `-`,
    ///   a control character, an invalid branch/tag name, a non-hex
    ///   `commit:`), with a hint on where such refs are built; a `commit:`
    ///   prefix git reads as a ref name; or `git` failed.
    /// * [`Error::RefNotFound`] - the repository has no such ref; the
    ///   message names the repository.
    pub async fn resolve(&self, input: &str) -> Result<LocalRef> {
        self.lookup(classify_local_input(input)?).await
    }

    /// Looks `input` up with read-only `rev-parse` calls.
    ///
    /// # Errors
    /// As [`LocalRepo::resolve`], minus the classification errors.
    async fn lookup(&self, input: LocalInput) -> Result<LocalRef> {
        match input {
            LocalInput::Branch(name) => self
                .named(&name, RefKind::Branch)
                .await?
                .ok_or_else(|| self.not_found(&format!("Branch '{name}'"))),
            LocalInput::Tag(name) => self
                .named(&name, RefKind::Tag)
                .await?
                .ok_or_else(|| self.not_found(&format!("Tag '{name}'"))),
            LocalInput::Commit(prefix) => self.commit(&prefix).await,
            LocalInput::Name(name) => self.bare(&name).await,
        }
    }

    /// Resolves a bare name: tag, then branch (only for valid ref names,
    /// so `HEAD~2` skips them), then any commit revision.
    async fn bare(&self, name: &str) -> Result<LocalRef> {
        if is_ref_name(name) {
            for kind in [RefKind::Tag, RefKind::Branch] {
                if let Some(found) = self.named(name, kind).await? {
                    return Ok(found);
                }
            }
        }
        match self.peel(name).await? {
            Some(sha) => Ok(commit_ref(sha)),
            None => Err(self.not_found(&format!(
                "'{name}' (a tag, branch or commit){}",
                missing_name_note(name)
            ))),
        }
    }

    /// Resolves `refs/heads/<name>` or `refs/tags/<name>`.
    ///
    /// # Returns
    /// The ref, or `None` when it does not exist or leads to no commit.
    async fn named(&self, name: &str, kind: RefKind) -> Result<Option<LocalRef>> {
        let sha = self.peel(&format!("{}{name}", kind.namespace())).await?;
        Ok(sha.map(|sha| LocalRef {
            source: kind.source(name),
            sha,
        }))
    }

    /// Resolves a `commit:` prefix, refusing a result that does not start
    /// with it: git prefers a ref spelled like a short SHA over the object.
    async fn commit(&self, prefix: &str) -> Result<LocalRef> {
        let Some(sha) = self.peel(prefix).await? else {
            return Err(self.not_found(&format!("Commit '{prefix}'{}", missing_name_note(prefix))));
        };
        if !sha.starts_with(&prefix.to_ascii_lowercase()) {
            return Err(Error::Git(format!(
                "'{prefix}' is a branch or tag name in local repository '{}', not a commit \
                 prefix; use the full SHA (or `branch:`/`tag:` for that ref)",
                self.printable_root()
            )));
        }
        Ok(commit_ref(sha))
    }

    /// The commit `rev` leads to, from
    /// `rev-parse --verify --quiet --end-of-options <rev>^{commit}`.
    ///
    /// # Returns
    /// The full SHA, or `None` when git reports no such commit (exit 1:
    /// missing, not a commit, or an ambiguous short SHA).
    ///
    /// # Errors
    /// [`Error::Git`] when git cannot run, fails otherwise, or prints no SHA.
    async fn peel(&self, rev: &str) -> Result<Option<String>> {
        let target = format!("{rev}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", "--end-of-options"];
        let out = git_in(&self.root, &[&args[..], &[target.as_str()]].concat()).await?;
        match out.status.code() {
            Some(0) => parse_sha(&out.stdout).map(Some).ok_or_else(|| {
                Error::Git(format!(
                    "unexpected git rev-parse output for '{rev}': {:?}",
                    String::from_utf8_lossy(&out.stdout)
                ))
            }),
            Some(1) => Ok(None),
            _ => Err(Error::Git(format!(
                "git rev-parse '{rev}' failed in local repository '{}': {}",
                self.printable_root(),
                apvm_sites::printable(String::from_utf8_lossy(&out.stderr).trim())
            ))),
        }
    }

    /// [`Error::RefNotFound`] for `what`, naming this repository.
    fn not_found(&self, what: &str) -> Error {
        Error::RefNotFound(format!(
            "{what} not found in local repository '{}'",
            self.printable_root()
        ))
    }

    /// The root for messages, control characters escaped.
    fn printable_root(&self) -> String {
        apvm_sites::printable(&self.root.to_string_lossy())
    }
}

/// Which namespace a named lookup searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
    /// `refs/heads/`.
    Branch,
    /// `refs/tags/`.
    Tag,
}

impl RefKind {
    /// The ref prefix, with its trailing `/`.
    fn namespace(self) -> &'static str {
        match self {
            Self::Branch => "refs/heads/",
            Self::Tag => "refs/tags/",
        }
    }

    /// The [`RefSource`] for `name` in this namespace.
    fn source(self, name: &str) -> RefSource {
        match self {
            Self::Branch => RefSource::Branch(name.to_owned()),
            Self::Tag => RefSource::Tag(name.to_owned()),
        }
    }
}

/// A [`LocalRef`] for a commit found by SHA or revision.
fn commit_ref(sha: String) -> LocalRef {
    LocalRef {
        source: RefSource::Commit(sha.clone()),
        sha,
    }
}

/// Extra words for a missing name: digits may be a PR number; hex may be
/// an ambiguous short SHA (git's `--quiet` does not say which).
fn missing_name_note(name: &str) -> String {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
        return format!(" ({NOT_LOCAL_HINT})");
    }
    if name.len() >= 4 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
        return " (a short SHA matching several commits is not found either: use more \
                 characters)"
            .into();
    }
    String::new()
}

/// Parses `rev-parse` output: one full SHA (40 or 64 hex) and a newline.
fn parse_sha(stdout: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(stdout).ok()?.trim_end();
    let full = matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit());
    full.then(|| text.to_ascii_lowercase())
}

/// Classifies a local build's `GIT_REF` without git (see
/// [`LocalRepo::resolve`] for the syntax).
///
/// # Errors
/// [`Error::Git`] for input that cannot name a local ref, ending with
/// [`NOT_LOCAL_HINT`].
fn classify_local_input(input: &str) -> Result<LocalInput> {
    let input = input.trim();
    if input.is_empty() {
        return Err(refused(input, "it is empty"));
    }
    if input.chars().any(char::is_control) {
        return Err(refused(input, "it contains a control character"));
    }
    let Some((prefix, value)) = input.split_once(':') else {
        if input.starts_with('-') {
            return Err(refused(input, "it starts with '-'"));
        }
        return Ok(LocalInput::Name(input.to_owned()));
    };
    classify_prefixed(input, &prefix.to_ascii_lowercase(), value)
}

/// Classifies `<prefix>:<value>` (`prefix` lowercased; `input` for errors).
fn classify_prefixed(input: &str, prefix: &str, value: &str) -> Result<LocalInput> {
    match prefix {
        "pr" => Err(refused(input, "pull requests are not local refs")),
        "release" => Err(refused(input, "releases are GitHub assets, not local refs")),
        "tag" if is_tag_keyword(value) => Err(refused(
            input,
            "tag keywords pick among GitHub's tags, not local ones",
        )),
        "tag" => ref_name(input, value).map(LocalInput::Tag),
        "branch" => ref_name(input, value).map(LocalInput::Branch),
        "commit" if is_sha_prefix(value) => Ok(LocalInput::Commit(value.to_owned())),
        "commit" => Err(refused(
            input,
            "a commit must be 7 to 64 hex characters (for another revision, drop `commit:`)",
        )),
        _ => Err(refused(
            input,
            "local refs use `branch:`, `tag:`, `commit:` or a bare name",
        )),
    }
}

/// `value` when it is a valid branch/tag name, else the refusal.
fn ref_name(input: &str, value: &str) -> Result<String> {
    if is_ref_name(value) {
        Ok(value.to_owned())
    } else {
        Err(refused(input, "it is not a valid branch or tag name"))
    }
}

/// Whether `value` is a `tag:` keyword (case-insensitive).
fn is_tag_keyword(value: &str) -> bool {
    TAG_KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(value))
}

/// Whether `value` is hex of an accepted `commit:` length.
fn is_sha_prefix(value: &str) -> bool {
    SHA_LEN.contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `name` can follow `refs/heads/` or `refs/tags/`: git's
/// `check-ref-format` rules, plus no leading `-` (as `git branch`). A
/// revision such as `HEAD~2` or `main^` is not a ref name.
fn is_ref_name(name: &str) -> bool {
    const FORBIDDEN: &[char] = &[' ', '~', '^', ':', '?', '*', '[', '\\'];
    if name.is_empty() || name == "@" || name.starts_with('-') || name.ends_with('.') {
        return false;
    }
    if name.contains("..") || name.contains("@{") || name.contains(FORBIDDEN) {
        return false;
    }
    if name.chars().any(|c| c.is_ascii_control()) {
        return false;
    }
    // Also rejects a leading or trailing `/` and `//` (empty components).
    name.split('/')
        .all(|c| !c.is_empty() && !c.starts_with('.') && !c.ends_with(".lock"))
}

/// The classification error for `input`: `why`, then [`NOT_LOCAL_HINT`].
fn refused(input: &str, why: &str) -> Error {
    Error::Git(format!(
        "Invalid reference '{}' for a local build: {why}. {NOT_LOCAL_HINT}",
        apvm_sites::printable(input)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::testutil::{git, git_stdout};
    use std::path::Path;
    use tempfile::TempDir;

    const DATE: &str = "2024-01-01T10:00:00";

    /// A repo on `main` with commits `c1` and `c2` (`f` = `one`/`two`).
    fn repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path();
        git(path, &["init", "--quiet", "--initial-branch=main"], DATE);
        for content in ["one", "two"] {
            std::fs::write(path.join("f"), content).expect("write");
            git(path, &["add", "f"], DATE);
            git(path, &["commit", "-qm", content], DATE);
        }
        dir
    }

    /// The full SHA `rev` names in `dir`.
    fn sha(dir: &TempDir, rev: &str) -> String {
        git_stdout(dir.path(), &["rev-parse", &format!("{rev}^{{commit}}")])
    }

    /// Opens `dir` and resolves `input`.
    async fn resolve(dir: &TempDir, input: &str) -> Result<LocalRef> {
        LocalRepo::open(dir.path())
            .await
            .expect("open")
            .resolve(input)
            .await
    }

    /// The expected [`LocalRef`] for `source` at `rev`.
    fn expected(dir: &TempDir, source: RefSource, rev: &str) -> LocalRef {
        LocalRef {
            source,
            sha: sha(dir, rev),
        }
    }

    /// Resolves `input`, expecting an error; returns its message.
    async fn resolve_err(dir: &TempDir, input: &str) -> Error {
        resolve(dir, input).await.expect_err(input)
    }

    #[tokio::test]
    async fn branch_prefix_resolves_a_local_branch() {
        let dir = repo();
        git(dir.path(), &["branch", "feature/x", "HEAD~1"], DATE);
        let got = resolve(&dir, "branch:feature/x").await.expect("resolve");
        let want = expected(&dir, RefSource::Branch("feature/x".into()), "HEAD~1");
        assert_eq!(got, want);
    }

    #[tokio::test]
    async fn branch_prefix_ignores_a_tag_of_that_name() {
        let dir = repo();
        git(dir.path(), &["tag", "only-tag"], DATE);
        let err = resolve_err(&dir, "branch:only-tag").await;
        assert!(matches!(err, Error::RefNotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn tag_prefix_peels_an_annotated_tag() {
        let dir = repo();
        git(dir.path(), &["tag", "-a", "v1", "-m", "v1", "HEAD~1"], DATE);
        let got = resolve(&dir, "TAG:v1").await.expect("resolve");
        assert_eq!(got, expected(&dir, RefSource::Tag("v1".into()), "HEAD~1"));
    }

    #[tokio::test]
    async fn commit_prefix_expands_a_short_sha() {
        let dir = repo();
        let full = sha(&dir, "HEAD~1");
        let got = resolve(&dir, &format!("commit:{}", &full[..7]))
            .await
            .expect("resolve");
        assert_eq!(got, commit_ref(full.clone()));
        let upper = format!("commit:{}", full.to_ascii_uppercase());
        assert_eq!(
            resolve(&dir, &upper).await.expect("resolve"),
            commit_ref(full)
        );
    }

    #[tokio::test]
    async fn commit_prefix_refuses_a_ref_spelled_like_a_sha() {
        let dir = repo();
        git(dir.path(), &["branch", "deadbeef", "HEAD~1"], DATE);
        let err = resolve_err(&dir, "commit:deadbeef").await;
        assert!(
            matches!(&err, Error::Git(m) if m.contains("is a branch or tag name")),
            "{err:?}"
        );
        // Bare, it is the branch.
        let got = resolve(&dir, "deadbeef").await.expect("resolve");
        assert_eq!(got.source, RefSource::Branch("deadbeef".into()));
    }

    #[tokio::test]
    async fn bare_name_is_a_tag_first_then_a_branch() {
        let dir = repo();
        git(dir.path(), &["tag", "v2"], DATE);
        git(dir.path(), &["branch", "dev", "HEAD~1"], DATE);
        let tag = resolve(&dir, "v2").await.expect("tag");
        assert_eq!(tag, expected(&dir, RefSource::Tag("v2".into()), "HEAD"));
        let branch = resolve(&dir, "dev").await.expect("branch");
        assert_eq!(
            branch,
            expected(&dir, RefSource::Branch("dev".into()), "HEAD~1")
        );
    }

    /// Documented: a name that is both a tag and a branch is the tag.
    #[tokio::test]
    async fn a_name_that_is_both_tag_and_branch_is_the_tag() {
        let dir = repo();
        git(dir.path(), &["tag", "both", "HEAD~1"], DATE);
        git(dir.path(), &["branch", "both", "HEAD"], DATE);
        let got = resolve(&dir, "both").await.expect("resolve");
        assert_eq!(got, expected(&dir, RefSource::Tag("both".into()), "HEAD~1"));
    }

    #[tokio::test]
    async fn bare_revisions_resolve_to_commits() {
        let dir = repo();
        for rev in ["HEAD", "HEAD~1", "main^"] {
            let got = resolve(&dir, rev).await.expect(rev);
            assert_eq!(got, commit_ref(sha(&dir, rev)), "{rev}");
        }
    }

    #[tokio::test]
    async fn head_resolves_on_a_detached_head() {
        let dir = repo();
        git(dir.path(), &["checkout", "-q", "--detach", "HEAD~1"], DATE);
        let got = resolve(&dir, "HEAD").await.expect("resolve");
        assert_eq!(got, commit_ref(sha(&dir, "main~1")));
    }

    #[tokio::test]
    async fn a_remote_tracking_branch_resolves_to_its_commit() {
        let dir = repo();
        let first = sha(&dir, "HEAD~1");
        git(
            dir.path(),
            &["update-ref", "refs/remotes/origin/x", &first],
            DATE,
        );
        let got = resolve(&dir, "origin/x").await.expect("resolve");
        assert_eq!(got, commit_ref(first));
    }

    #[tokio::test]
    async fn a_bare_short_sha_expands() {
        let dir = repo();
        let full = sha(&dir, "HEAD~1");
        let got = resolve(&dir, &full[..8]).await.expect("resolve");
        assert_eq!(got, commit_ref(full));
    }

    #[tokio::test]
    async fn an_unknown_ref_names_the_repository() {
        let dir = repo();
        let root = LocalRepo::open(dir.path()).await.expect("open");
        let shown = root.root().to_string_lossy().into_owned();
        for input in ["nope", "branch:nope", "tag:nope", "commit:abcdef0"] {
            let err = root.resolve(input).await.expect_err(input);
            let Error::RefNotFound(message) = &err else {
                panic!("{input}: expected RefNotFound, got {err:?}");
            };
            assert!(
                message.contains(&format!("local repository '{shown}'")),
                "{message}"
            );
            assert!(
                message.contains("nope") || message.contains("abcdef0"),
                "{message}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_number_suggests_a_pr_build() {
        let dir = repo();
        let err = resolve_err(&dir, "9172").await.to_string();
        assert!(err.contains(NOT_LOCAL_HINT), "{err}");
    }

    #[tokio::test]
    async fn refused_inputs_carry_the_hint() {
        let dir = repo();
        for input in ["pr:1", "release:x", "tag:latest-stable", "-x", "", "a\0b"] {
            let err = resolve_err(&dir, input).await;
            assert!(
                matches!(&err, Error::Git(m) if m.ends_with(NOT_LOCAL_HINT)),
                "{input:?}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_git_failure_is_not_reported_as_missing() {
        let dir = repo();
        let opened = LocalRepo::open(dir.path()).await.expect("open");
        std::fs::write(dir.path().join(".git/HEAD"), "garbage").expect("break HEAD");
        let err = opened.resolve("main").await.expect_err("broken repo");
        assert!(matches!(err, Error::Git(_)), "{err:?}");
    }

    #[tokio::test]
    async fn resolving_never_writes_to_the_repository() {
        let dir = repo();
        git(dir.path(), &["tag", "-a", "v1", "-m", "v1"], DATE);
        // A stat-dirty file: the case an index refresh would rewrite.
        std::fs::write(dir.path().join("f"), "two").expect("touch");
        let before = snapshot(dir.path());
        for input in [
            "HEAD",
            "main",
            "v1",
            "tag:v1",
            "branch:main",
            "nope",
            "HEAD~1",
        ] {
            let _ = resolve(&dir, input).await;
        }
        let full = sha(&dir, "HEAD");
        let _ = resolve(&dir, &format!("commit:{}", &full[..7])).await;
        assert_eq!(before, snapshot(dir.path()));
    }

    /// `.git/index` bytes and mtime plus every path under `.git` (a new
    /// lock, ref or log would show).
    fn snapshot(repo: &Path) -> (Vec<u8>, std::time::SystemTime, Vec<std::path::PathBuf>) {
        let index = repo.join(".git/index");
        let mtime = std::fs::metadata(&index)
            .and_then(|m| m.modified())
            .expect("mtime");
        (
            std::fs::read(&index).expect("index"),
            mtime,
            tree(&repo.join(".git")),
        )
    }

    /// Every path under `dir`, sorted.
    fn tree(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                paths.extend(tree(&path));
            }
            paths.push(path);
        }
        paths.sort();
        paths
    }

    #[test]
    fn classify_reads_prefixes_case_insensitively() {
        let cases = [
            ("branch:main", LocalInput::Branch("main".into())),
            ("Branch:a/b", LocalInput::Branch("a/b".into())),
            ("tag:v1.0.0", LocalInput::Tag("v1.0.0".into())),
            ("TAG:latest-x", LocalInput::Tag("latest-x".into())),
            ("commit:ABCDEF0", LocalInput::Commit("ABCDEF0".into())),
            ("  main  ", LocalInput::Name("main".into())),
            ("HEAD~2", LocalInput::Name("HEAD~2".into())),
            ("origin/x", LocalInput::Name("origin/x".into())),
            ("123", LocalInput::Name("123".into())),
        ];
        for (input, want) in cases {
            assert_eq!(classify_local_input(input).expect(input), want, "{input}");
        }
    }

    #[test]
    fn classify_refuses_non_local_and_malformed_input() {
        let refused = [
            "",
            "   ",
            "pr:1",
            "PR:abc",
            "release:x",
            "release:latest",
            "tag:latest-stable",
            "tag:PREVIOUS-LATEST",
            "tag:latest",
            "tag:previous-stable",
            "tag:",
            "branch:",
            "branch:-x",
            "branch:main~1",
            "tag:a..b",
            "commit:",
            "commit:abc",
            "commit:HEAD",
            "commit:xyz1234",
            "foo:bar",
            ":/message",
            "-x",
            "--help",
            "a\0b",
            "a\nb",
        ];
        for input in refused {
            let err = classify_local_input(input).expect_err(input);
            assert!(
                matches!(&err, Error::Git(m) if m.ends_with(NOT_LOCAL_HINT)),
                "{input:?}: {err:?}"
            );
        }
        let long = format!("commit:{}", "a".repeat(65));
        assert!(classify_local_input(&long).is_err());
    }

    #[test]
    fn classify_errors_escape_control_characters() {
        let err = classify_local_input("a\u{1b}b").expect_err("control");
        assert!(err.to_string().contains("'a\\u{1b}b'"), "{err}");
    }

    #[test]
    fn ref_names_follow_check_ref_format() {
        for good in [
            "main",
            "feature/x",
            "v1.0.0",
            "a-b_c",
            "HEAD",
            "release/3.4",
            "x@y",
        ] {
            assert!(is_ref_name(good), "{good}");
        }
        let bad = [
            "",
            "@",
            "-x",
            "a..b",
            "a@{1}",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "a.",
            "/a",
            "a/",
            "a//b",
            ".a",
            "a/.b",
            "a.lock",
            "a/b.lock/c",
            "a\u{7f}",
        ];
        for name in bad {
            assert!(!is_ref_name(name), "{name:?}");
        }
    }

    #[test]
    fn parse_sha_accepts_only_full_hex() {
        let sha1 = "a".repeat(40);
        let sha256 = "B".repeat(64);
        assert_eq!(parse_sha(format!("{sha1}\n").as_bytes()), Some(sha1));
        assert_eq!(parse_sha(sha256.as_bytes()), Some("b".repeat(64)));
        for bad in ["", "\n", "abc\n", &"g".repeat(40), &"a".repeat(41)] {
            assert_eq!(parse_sha(bad.as_bytes()), None, "{bad:?}");
        }
    }

    #[test]
    fn missing_name_note_explains_numbers_and_short_shas() {
        assert!(missing_name_note("42").contains("pr:N"));
        assert!(missing_name_note("abcd").contains("use more characters"));
        assert_eq!(missing_name_note("abc"), "");
        assert_eq!(missing_name_note("main"), "");
    }
}

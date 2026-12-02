//! Resolving a build's `GIT_REF` inside a [`LocalRepo`].
//!
//! Two steps, so the syntax is tested without git: [`classify_local_input`]
//! (pure: prefixes, keywords, name validation) and [`LocalRepo::lookup`]
//! (read-only, through [`git_in`]: `show-ref --verify` for an exact
//! `refs/heads/`/`refs/tags/` ref, object-only [`crate::git::expand_commit`]
//! for `commit:`, and `rev-parse --verify --quiet <rev>^{commit}` to peel;
//! a revision starting with `-` never reaches git, so it can't be read as an
//! option without `--end-of-options`, which `rev-parse` only accepts from
//! git 2.30). Prefix ideas come from [`crate::git::RefResolver`], but
//! nothing here talks to GitHub: PRs, releases and tag keywords are refused.

use std::path::Path;

use super::{LocalRepo, git_in, source_git};
use crate::git::RefSource;
use crate::{Error, Result};
use apvm_sites::printable;

/// Appended to every refused input: where non-local refs are built.
/// Worded for every front end (the CLI's `--repo`, napi's `repoPath`).
const NOT_LOCAL_HINT: &str = "a local repository build takes a local ref; for a PR, build `pr:N` \
                              from the registry repository (forks work), or `gh pr checkout N` \
                              first";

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
    /// | `commit:X` (hex, 7–64) | the commit object X abbreviates → `Commit(full)` |
    /// | bare `X` | `refs/tags/X` → `Tag`; else `refs/heads/X` → `Branch`; else `X^{commit}` → `Commit(full)` |
    ///
    /// A bare name that is both a tag and a branch is the **tag** (as in
    /// remote builds). Unlike remote builds (commit > tag > branch for a
    /// hex-looking name), a bare short SHA is tried last; a full 40/64-hex
    /// SHA is always the object, as in git. Prefixes are case-insensitive; surrounding whitespace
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
    ///   prefix that is ambiguous or names no commit; a branch or tag that
    ///   exists but does not point to a commit; or `git` failed.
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
                .ok_or_else(|| self.not_found(&format!("Branch '{}'", printable(&name)))),
            LocalInput::Tag(name) => self
                .named(&name, RefKind::Tag)
                .await?
                .ok_or_else(|| self.not_found(&format!("Tag '{}'", printable(&name)))),
            LocalInput::Commit(prefix) => self.commit(&prefix).await,
            LocalInput::Name(name) => self.bare(&name).await,
        }
    }

    /// Resolves a bare name: tag, then branch (only for valid ref names,
    /// so `HEAD~2` skips them), then any commit revision. A full SHA skips
    /// the ref lookups, as git itself reads it as an object name.
    async fn bare(&self, name: &str) -> Result<LocalRef> {
        if is_ref_name(name) && !is_full_sha(name) {
            for kind in [RefKind::Tag, RefKind::Branch] {
                if let Some(found) = self.named(name, kind).await? {
                    return Ok(found);
                }
            }
        }
        match self.peel(name).await? {
            Some(sha) => Ok(commit_ref(sha)),
            None => Err(self.not_found(&format!(
                "'{}' (a tag, branch or commit){}",
                printable(name),
                missing_name_note(name)
            ))),
        }
    }

    /// Resolves exactly `refs/heads/<name>` or `refs/tags/<name>`.
    ///
    /// The ref's existence is checked with `show-ref --verify` first:
    /// `rev-parse` alone would also accept e.g. a branch literally named
    /// `refs/tags/<name>` (git tries `refs/heads/<rev>` too).
    ///
    /// # Returns
    /// The ref, or `None` when it does not exist.
    ///
    /// # Errors
    /// [`Error::Git`] when the ref exists but leads to no commit (e.g. a
    /// tag on a tree), or git fails.
    async fn named(&self, name: &str, kind: RefKind) -> Result<Option<LocalRef>> {
        let full = format!("{}{name}", kind.namespace());
        if !self.ref_exists(&full).await? {
            return Ok(None);
        }
        let Some(sha) = self.peel(&full).await? else {
            return Err(Error::Git(format!(
                "{} '{}' exists in local repository '{}' but does not point to a commit",
                kind.label(),
                printable(name),
                self.printable_root()
            )));
        };
        Ok(Some(LocalRef {
            source: kind.source(name),
            sha,
        }))
    }

    /// Resolves a `commit:` prefix among objects only
    /// ([`crate::git::expand_commit`]), so a ref spelled like the prefix
    /// never answers instead.
    ///
    /// # Errors
    /// [`Error::RefNotFound`] (naming the repository) when no object
    /// matches; [`Error::Git`] when the prefix is ambiguous, names no
    /// commit, or git fails.
    async fn commit(&self, prefix: &str) -> Result<LocalRef> {
        let git = commit_lookup_git(&self.root);
        match crate::git::expand_commit_with(prefix, &git).await {
            Ok(sha) => Ok(commit_ref(sha.to_ascii_lowercase())),
            Err(Error::RefNotFound(_)) => {
                Err(self.not_found(&format!("Commit '{}'", printable(prefix))))
            }
            Err(e) => Err(e),
        }
    }

    /// Whether the fully-qualified ref `full` exists exactly, from
    /// `show-ref --verify --quiet` (`full` starts with `refs/`, so it is
    /// never read as an option).
    ///
    /// # Errors
    /// [`Error::Git`] when git cannot run or fails other than "missing".
    async fn ref_exists(&self, full: &str) -> Result<bool> {
        let out = git_in(&self.root, &["show-ref", "--verify", "--quiet", full]).await?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(self.git_failure("show-ref", full, &out.stderr)),
        }
    }

    /// The full SHA of the commit `HEAD` points at (read-only).
    ///
    /// Unlike [`LocalRepo::resolve`]`("HEAD")`, a tag or branch literally
    /// named `HEAD` never answers.
    ///
    /// # Errors
    /// [`Error::Git`] when `HEAD` names no commit (an unborn branch) or git
    /// fails.
    pub(crate) async fn head_sha(&self) -> Result<String> {
        self.peel("HEAD").await?.ok_or_else(|| {
            Error::Git(format!(
                "HEAD of local repository '{}' names no commit (no commits yet?)",
                self.printable_root()
            ))
        })
    }

    /// The commit `rev` leads to, from
    /// `rev-parse --verify --quiet <rev>^{commit}`.
    ///
    /// No `--end-of-options` (git ≥ 2.30 only): every caller passes a
    /// `refs/…` name, `HEAD`, or a bare name [`classify_local_input`]
    /// accepted (never starting with `-`), and a `rev` starting with `-` is
    /// refused here anyway, so git never reads it as an option.
    ///
    /// # Returns
    /// The full SHA, or `None` when git reports no such commit (exit 1:
    /// missing, not a commit, or an ambiguous short SHA).
    ///
    /// # Errors
    /// [`Error::Git`] when `rev` is empty or starts with `-`, git cannot
    /// run, fails otherwise, or prints no SHA.
    async fn peel(&self, rev: &str) -> Result<Option<String>> {
        if rev.is_empty() || rev.starts_with('-') {
            return Err(Error::Git(format!(
                "refusing to resolve '{}': not a revision",
                printable(rev)
            )));
        }
        let target = format!("{rev}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", target.as_str()];
        let out = git_in(&self.root, &args).await?;
        match out.status.code() {
            Some(0) => parse_sha(&out.stdout).map(Some).ok_or_else(|| {
                Error::Git(format!(
                    "unexpected git rev-parse output for '{}': {:?}",
                    printable(rev),
                    String::from_utf8_lossy(&out.stdout)
                ))
            }),
            Some(1) => Ok(None),
            _ => Err(self.git_failure("rev-parse", rev, &out.stderr)),
        }
    }

    /// [`Error::Git`] for a failed `git <command>` on `target`, with git's
    /// stderr; user text escaped.
    fn git_failure(&self, command: &str, target: &str, stderr: &[u8]) -> Error {
        Error::Git(format!(
            "git {command} '{}' failed in local repository '{}': {}",
            printable(target),
            self.printable_root(),
            printable(String::from_utf8_lossy(stderr).trim())
        ))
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
        printable(&self.root.to_string_lossy())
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

    /// The capitalized kind, for messages.
    fn label(self) -> &'static str {
        match self {
            Self::Branch => "Branch",
            Self::Tag => "Tag",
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

/// The `git` builder for `commit:` lookups in the repository at `root`:
/// [`source_git`], like every other command run there. Routed for
/// consistency only: its plumbing (`rev-parse --disambiguate`, `cat-file
/// -t` on a listed object) invokes neither the fsmonitor hook nor lazy
/// fetches.
fn commit_lookup_git(root: &Path) -> impl Fn() -> tokio::process::Command + Sync + '_ {
    move || source_git(root)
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
    is_full_sha(text).then(|| text.to_ascii_lowercase())
}

/// Whether `text` is a full object name: 40 (SHA-1) or 64 (SHA-256) hex.
fn is_full_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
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
        printable(input)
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

    /// `commit:` lookups use the source builder (fsmonitor off, no lazy
    /// fetch), like every other command in the user's repository.
    #[test]
    fn commit_lookups_are_built_like_every_source_command() {
        let cmd = commit_lookup_git(Path::new("/r"))();
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert!(args.contains(&std::ffi::OsStr::new("core.fsmonitor=false")));
        let lazy = cmd
            .as_std()
            .get_envs()
            .any(|(k, v)| k == "GIT_NO_LAZY_FETCH" && v == Some("1".as_ref()));
        assert!(lazy, "{:?}", cmd.as_std());
    }

    #[tokio::test]
    async fn a_commit_wins_over_a_branch_named_like_its_prefix() {
        let dir = repo();
        let first = sha(&dir, "HEAD~1");
        let prefix = first[..8].to_owned();
        let prefix = prefix.as_str();
        git(dir.path(), &["branch", prefix, "HEAD"], DATE);
        let got = resolve(&dir, &format!("commit:{prefix}")).await;
        assert_eq!(got.expect("resolve"), commit_ref(first));
        // Bare, the branch wins (tag > branch > commit).
        let got = resolve(&dir, prefix).await.expect("resolve");
        assert_eq!(
            got,
            expected(&dir, RefSource::Branch(prefix.into()), "HEAD")
        );
    }

    #[tokio::test]
    async fn a_bare_full_sha_is_the_object_even_if_a_ref_has_its_name() {
        let dir = repo();
        let first = sha(&dir, "HEAD~1");
        git(dir.path(), &["tag", &first, "HEAD"], DATE);
        let got = resolve(&dir, &first).await.expect("resolve");
        assert_eq!(got, commit_ref(first));
    }

    #[tokio::test]
    async fn named_lookups_match_the_exact_ref_only() {
        let dir = repo();
        // refs/heads/refs/tags/v9 and refs/heads/refs/heads/zz: rev-parse
        // alone would read them as refs/tags/v9 and refs/heads/zz.
        git(dir.path(), &["branch", "refs/tags/v9"], DATE);
        git(dir.path(), &["branch", "refs/heads/zz"], DATE);
        for input in ["tag:v9", "branch:zz", "v9", "zz"] {
            let err = resolve_err(&dir, input).await;
            assert!(matches!(err, Error::RefNotFound(_)), "{input}: {err:?}");
        }
    }

    #[tokio::test]
    async fn a_tag_on_a_tree_exists_but_is_not_a_commit() {
        let dir = repo();
        let tree = git_stdout(dir.path(), &["rev-parse", "HEAD^{tree}"]);
        git(dir.path(), &["tag", "on-tree", &tree], DATE);
        for input in ["tag:on-tree", "on-tree"] {
            let err = resolve_err(&dir, input).await;
            assert!(
                matches!(&err, Error::Git(m)
                    if m.starts_with("Tag 'on-tree' exists in local repository '")
                        && m.ends_with("but does not point to a commit")),
                "{input}: {err:?}"
            );
        }
    }

    /// A SHA-256 repository: `commit:` and a bare full SHA take 64 hex.
    /// Skipped when the local git cannot create one.
    #[tokio::test]
    async fn sha256_repositories_resolve_64_hex_names() {
        let dir = TempDir::new().expect("temp dir");
        let init = crate::git::command()
            .args(["init", "--quiet", "--object-format=sha256"])
            .current_dir(dir.path())
            .output()
            .expect("git must be runnable in tests");
        if !init.status.success() {
            eprintln!("skipped: git has no sha256 support");
            return;
        }
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "c1"],
            DATE,
        );
        let full = sha(&dir, "HEAD");
        assert_eq!(full.len(), 64);
        for input in [
            format!("commit:{full}"),
            full.clone(),
            format!("commit:{}", &full[..7]),
        ] {
            let got = resolve(&dir, &input).await.expect(&input);
            assert_eq!(got, commit_ref(full.clone()), "{input}");
        }
    }

    #[tokio::test]
    async fn messages_escape_user_input() {
        let dir = repo();
        let err = resolve_err(&dir, "nope\u{202e}x").await.to_string();
        assert!(err.contains("'nope\\u{202e}x'"), "{err}");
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
    async fn head_sha_ignores_refs_named_head() {
        let dir = repo();
        // `git tag HEAD` refuses the name; plumbing writes it anyway.
        let older = sha(&dir, "HEAD~1");
        git(dir.path(), &["update-ref", "refs/tags/HEAD", &older], DATE);
        let opened = LocalRepo::open(dir.path()).await.expect("open");
        let got = opened.head_sha().await.expect("head");
        assert_eq!(got, sha(&dir, "main"));
    }

    #[tokio::test]
    async fn head_sha_of_an_unborn_branch_is_an_error() {
        let dir = TempDir::new().expect("temp dir");
        git(dir.path(), &["init", "--quiet"], DATE);
        let opened = LocalRepo::open(dir.path()).await.expect("open");
        let err = opened.head_sha().await.expect_err("unborn");
        assert!(
            matches!(&err, Error::Git(m) if m.contains("names no commit")),
            "{err:?}"
        );
    }

    /// `peel` runs without `--end-of-options`, so it must refuse what git
    /// would read as an option itself, whoever calls it.
    #[tokio::test]
    async fn peel_refuses_option_like_revisions_before_git() {
        let dir = repo();
        let opened = LocalRepo::open(dir.path()).await.expect("open");
        for rev in ["-h", "--all", "--output=x", ""] {
            let err = opened.peel(rev).await.expect_err(rev);
            assert!(
                matches!(&err, Error::Git(m) if m.contains("not a revision")),
                "{rev:?}: {err:?}"
            );
        }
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

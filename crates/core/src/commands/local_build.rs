//! Builds from a developer's local repository ([`BuildRequest::local`],
//! plan §4).
//!
//! ```text
//! LocalRepo::open → resolve(git_ref) → ReferenceResolved
//!   → [uncommitted] ref == HEAD          (read-only, before any question)
//!   → a Commit approval names this commit (strict, trusted or not)
//!   → trust + ensure_local_approved      (nothing cloned or run before)
//!   → [uncommitted] ref == HEAD again, snapshot
//!   → clone --no-hardlinks into a 0700 temp dir, clone dir named after the registry repo
//!   → check out the commit detached, verify HEAD → [uncommitted] apply → identity check
//!   → resolve version → build → collect to output_dir
//! ```
//!
//! The user's repository is only read. Local builds never touch the cache
//! (no lookup, no reuse, no store): a path is no stable identity and an
//! uncommitted tree is not reproducible. An approved untrusted repository
//! builds without [`crate::commands::trust::CREDENTIAL_ENV_VARS`], as a
//! fork PR does.

use std::path::{Path, PathBuf};

use apvm_sites::printable;

use crate::build::BuildResult;
use crate::build::plugins::Builder;
use crate::build::progress::{BuildEvent, BuildPhase, ProgressReporter};
use crate::commands::build::{BuildOutput, BuildRequest, branch_label, short_sha, variants_built};
use crate::commands::cache;
use crate::commands::checked_out::{self, Built, CheckedOut, Delivery, build_checked_out};
use crate::commands::trust::{ForkApproval, approves, ensure_local_approved};
use crate::error::{Error, Result};
use crate::git::{BuildWorkspace, LocalRef, LocalRepo, LocalTrust, Overlay, ResolvedRef};
use crate::projects::Project;

/// Where a local build's code comes from (set on
/// [`BuildRequest::local`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSource {
    /// A directory inside the repository (its work-tree root is used);
    /// relative paths resolve against the current directory.
    pub repo_dir: PathBuf,
    /// Add the staged, unstaged and untracked (not ignored) changes on top
    /// of `HEAD`; the request's ref must then resolve to `HEAD`'s commit.
    pub uncommitted: bool,
}

impl LocalSource {
    /// A source for `repo_dir`, committed code only.
    pub fn new(repo_dir: impl Into<PathBuf>) -> Self {
        Self {
            repo_dir: repo_dir.into(),
            uncommitted: false,
        }
    }

    /// Include uncommitted changes (see [`LocalSource::uncommitted`]).
    #[must_use]
    pub fn uncommitted(mut self, uncommitted: bool) -> Self {
        self.uncommitted = uncommitted;
        self
    }
}

/// What a local build was built from (set on [`BuildOutput::local`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOrigin {
    /// The repository's absolute work-tree root.
    pub repo_dir: PathBuf,
    /// Whether uncommitted changes were included.
    pub uncommitted: bool,
}

/// Build `request` from the local repository `source` (see the module
/// docs for the pipeline).
///
/// # Arguments
///
/// * `request` - The build request (its `git_ref` is resolved locally;
///   `no_cache` is irrelevant: nothing is cached)
/// * `source` - The local repository
/// * `project` - The registry project being built
/// * `reporter` - Receives the build events
/// * `warm_cache` - Must be `false`: a local build can't warm the cache
///
/// # Errors
///
/// * [`Error::Cache`] - `warm_cache` is set (nothing done).
/// * [`Error::LocalRepo`] - the directory is unusable, `uncommitted` with a
///   ref that is not `HEAD`, a partial clone missing objects, an unsafe
///   symlink in the overlay, or the checkout is not the project's
///   repository.
/// * [`Error::LocalApprovalStale`] - a [`ForkApproval::Commit`] of another
///   commit than the ref resolves to, trusted repository or not (nothing
///   cloned or run).
/// * [`Error::LocalRepoNotTrusted`] - an untrusted repository the request
///   does not approve (nothing cloned or run).
/// * [`Error::RefNotFound`] / [`Error::Git`] - the ref is missing or refused,
///   or a git command fails.
/// * Any version, build or collect error.
pub(crate) async fn run_local_build(
    request: &BuildRequest,
    source: &LocalSource,
    project: &Project,
    reporter: &dyn ProgressReporter,
    warm_cache: bool,
) -> Result<BuildOutput> {
    refuse_warm(warm_cache)?;
    let repo = LocalRepo::open(&source.repo_dir).await?;
    let local_ref = repo.resolve(&request.git_ref).await?;
    let resolved = resolved_ref(&request.git_ref, &local_ref);
    reporter.report(&BuildEvent::ReferenceResolved {
        resolved: resolved.clone(),
    });
    if source.uncommitted {
        ensure_head(&repo, &local_ref.sha).await?;
    }
    ensure_approved_commit(repo.root(), &local_ref.sha, &request.fork_approval)?;
    let untrusted = approve(&repo, project, &local_ref.sha, request).await?;
    let overlay = snapshot(&repo, source.uncommitted, &local_ref.sha, reporter).await?;
    let workspace = clone(&repo, project, reporter).await?;
    check_out(&repo, &workspace, &resolved, overlay.as_ref(), reporter).await?;
    ensure_identity(&repo, project, &workspace.repo_path())?;
    let ctx = LocalCheckout {
        request,
        project,
        workspace: &workspace,
        resolved,
        untrusted,
        origin: LocalOrigin {
            repo_dir: repo.root().to_path_buf(),
            uncommitted: source.uncommitted,
        },
    };
    build(ctx, reporter).await
}

/// Refuse a warm: local builds are never cached.
///
/// # Errors
///
/// [`Error::Cache`] when `warm_cache` is set.
fn refuse_warm(warm_cache: bool) -> Result<()> {
    if warm_cache {
        return Err(Error::Cache(
            "local repository builds are never cached, so there is nothing to warm".into(),
        ));
    }
    Ok(())
}

/// The [`ResolvedRef`] reported for a local ref: its kind, its name (a
/// branch or tag) or full SHA, and the commit. Never a fork.
///
/// # Arguments
///
/// * `input` - The ref as the user wrote it
/// * `local` - What it resolved to
fn resolved_ref(input: &str, local: &LocalRef) -> ResolvedRef {
    use crate::git::RefSource;
    let git_ref = match &local.source {
        RefSource::Branch(name) | RefSource::Tag(name) => name.clone(),
        _ => local.sha.clone(),
    };
    ResolvedRef {
        input: input.to_string(),
        source: local.source.clone(),
        git_ref,
        commit_sha: Some(local.sha.clone()),
        fork: None,
    }
}

/// Run the trust check and require the request's approval for an
/// untrusted repository, before anything is cloned or run.
///
/// # Returns
///
/// Whether the repository is untrusted (approved): its build then runs
/// without the credential variables.
///
/// # Errors
///
/// [`Error::LocalRepoNotTrusted`] when untrusted and not approved for
/// `sha`; [`Error::Git`] when a git read fails (never "trusted").
async fn approve(
    repo: &LocalRepo,
    project: &Project,
    sha: &str,
    request: &BuildRequest,
) -> Result<bool> {
    let trust = repo.trust(project, sha).await?;
    ensure_local_approved(&trust, sha, &request.fork_approval)?;
    Ok(matches!(trust, LocalTrust::Untrusted(_)))
}

/// Refuse a [`ForkApproval::Commit`] that does not name `sha`, whether the
/// repository is trusted or not: the caller approved that commit only, so
/// a ref that moved since (e.g. `HEAD`, checked out elsewhere between a
/// question and its answer) is never built in its place. Pure.
///
/// # Arguments
///
/// * `root` - The repository's work-tree root (for the error)
/// * `sha` - The full commit SHA the ref resolves to now
/// * `approval` - The request's approval
///
/// # Errors
///
/// [`Error::LocalApprovalStale`] when `approval` is a `Commit` of another
/// (or a partial) SHA; nothing is cloned or run.
fn ensure_approved_commit(root: &Path, sha: &str, approval: &ForkApproval) -> Result<()> {
    let ForkApproval::Commit(approved) = approval else {
        return Ok(());
    };
    if approves(approved, Some(sha)) {
        return Ok(());
    }
    Err(Error::LocalApprovalStale {
        path: root.to_path_buf(),
        approved: approved.clone(),
        current: sha.to_string(),
    })
}

/// With `uncommitted`, check that `sha` is `HEAD`'s commit (the changes
/// are relative to it), snapshot the changes, and report the paths left
/// out as [`BuildEvent::Warning`]s.
///
/// # Returns
///
/// The overlay, or `None` without `uncommitted`.
///
/// # Errors
///
/// [`Error::LocalRepo`] when `sha` is not `HEAD`'s commit or the snapshot
/// refuses a symlink; [`Error::Git`] / [`Error::Io`] from the snapshot.
async fn snapshot(
    repo: &LocalRepo,
    uncommitted: bool,
    sha: &str,
    reporter: &dyn ProgressReporter,
) -> Result<Option<Overlay>> {
    if !uncommitted {
        return Ok(None);
    }
    // Again, right before the snapshot: HEAD may have moved since the
    // first check (the trust check ran in between). The diff is taken
    // against `sha` itself, so a later move can't mix states either.
    ensure_head(repo, sha).await?;
    let overlay = repo.snapshot(sha).await?;
    for warning in overlay.warnings() {
        reporter.report(&BuildEvent::Warning(warning.to_string()));
    }
    Ok(Some(overlay))
}

/// Check that `sha` is `HEAD`'s commit, as building uncommitted changes
/// requires (they are relative to `HEAD`). Read-only.
///
/// # Errors
///
/// [`Error::LocalRepo`] ([`not_head`]) when it is not; [`Error::Git`] when
/// `HEAD` can't be read.
async fn ensure_head(repo: &LocalRepo, sha: &str) -> Result<()> {
    let head = repo.head_sha().await?;
    if head.eq_ignore_ascii_case(sha) {
        return Ok(());
    }
    Err(not_head(repo.root(), sha, &head))
}

/// The [`Error::LocalRepo`] for uncommitted changes asked on top of a ref
/// that is not `HEAD`.
fn not_head(root: &Path, sha: &str, head: &str) -> Error {
    Error::LocalRepo {
        path: root.to_path_buf(),
        reason: format!(
            "can build uncommitted changes only on top of HEAD's commit ({}), but the ref \
             to build is commit {} (build HEAD, or drop the uncommitted option)",
            short_sha(head),
            short_sha(sha)
        ),
    }
}

/// Create the private temp workspace (clone dir named after the registry
/// repository, never the user's directory) and clone `repo` into it.
///
/// # Errors
///
/// [`Error::Io`] when the workspace can't be created or restricted;
/// [`Error::Git`] when the clone fails.
async fn clone(
    repo: &LocalRepo,
    project: &Project,
    reporter: &dyn ProgressReporter,
) -> Result<BuildWorkspace> {
    let root = repo.root().to_string_lossy();
    let workspace = BuildWorkspace::with_repo_name(&project.name, &root, &project.repo, None)?;
    workspace.restrict_to_owner()?;
    reporter.report(&BuildEvent::PhaseStarted {
        phase: BuildPhase::Clone,
        message: format!("Cloning local repository '{}'", printable(&root)),
    });
    workspace.clone_local(repo).await?;
    reporter.report(&BuildEvent::PhaseCompleted {
        phase: BuildPhase::Clone,
    });
    Ok(workspace)
}

/// Check out the resolved commit detached in the clone (verified), then
/// apply the overlay when there is one (always, even empty: it re-checks
/// every symlink in the clone).
///
/// # Errors
///
/// As [`LocalRepo::check_out_in`] and [`Overlay::apply`].
async fn check_out(
    repo: &LocalRepo,
    workspace: &BuildWorkspace,
    resolved: &ResolvedRef,
    overlay: Option<&Overlay>,
    reporter: &dyn ProgressReporter,
) -> Result<()> {
    reporter.report(&BuildEvent::PhaseStarted {
        phase: BuildPhase::Checkout,
        message: format!(
            "Checking out {}",
            printable(&resolved.detailed_description())
        ),
    });
    let clone = workspace.cloned_repository("local check_out()")?;
    repo.check_out_in(clone, &resolved_sha(resolved)?).await?;
    if let Some(overlay) = overlay {
        let stats = overlay.apply(clone.path()).await?;
        reporter.report(&BuildEvent::Warning(stats.summary()));
    }
    reporter.report(&BuildEvent::PhaseCompleted {
        phase: BuildPhase::Checkout,
    });
    Ok(())
}

/// The commit a locally resolved ref names.
///
/// # Errors
///
/// [`Error::Git`] when it has none (never for [`resolved_ref`]'s output).
fn resolved_sha(resolved: &ResolvedRef) -> Result<String> {
    resolved
        .commit_sha
        .clone()
        .ok_or_else(|| Error::Git("local reference resolved without a commit".into()))
}

/// Check that the checkout at `checkout` holds the project's identity
/// files ([`Builder::identity_files`]), so another plugin's repository is
/// never built as `project`.
///
/// # Errors
///
/// [`Error::LocalRepo`] (naming `repo`) when the builder declares no
/// identity files or one is missing (not a regular file).
fn ensure_identity(repo: &LocalRepo, project: &Project, checkout: &Path) -> Result<()> {
    let files = project.builder.identity_files();
    if files.is_empty() {
        return Err(local_error(
            repo,
            format!(
                "can't be checked: the '{}' builder declares no identity files",
                project.name
            ),
        ));
    }
    let missing = missing_files(checkout, &files);
    if missing.is_empty() {
        return Ok(());
    }
    Err(local_error(
        repo,
        format!(
            "is not a {} repository: {} missing at the built commit (is it the right \
             directory?)",
            project.name,
            missing.join(", ")
        ),
    ))
}

/// The entries of `files` (repo-relative) that are not regular files under
/// `root` (symlinks followed).
fn missing_files<'f>(root: &Path, files: &[&'f str]) -> Vec<&'f str> {
    files
        .iter()
        .copied()
        .filter(|file| !root.join(file).is_file())
        .collect()
}

/// [`Error::LocalRepo`] for `repo`'s root.
fn local_error(repo: &LocalRepo, reason: String) -> Error {
    Error::LocalRepo {
        path: repo.root().to_path_buf(),
        reason,
    }
}

/// A checked-out, identity-checked local build, ready to build.
struct LocalCheckout<'a> {
    /// The build request.
    request: &'a BuildRequest,
    /// The registry project being built.
    project: &'a Project,
    /// The workspace holding the checkout.
    workspace: &'a BuildWorkspace,
    /// The resolved local ref.
    resolved: ResolvedRef,
    /// Whether the repository is untrusted (approved): build without
    /// credentials.
    untrusted: bool,
    /// What the build is built from, for [`BuildOutput::local`].
    origin: LocalOrigin,
}

impl LocalCheckout<'_> {
    /// The project's builder.
    fn builder(&self) -> &dyn Builder {
        self.project.builder.as_ref()
    }
}

/// Resolve the version from the checkout, build the requested variants
/// (without credentials when untrusted), deliver them to the output
/// directory and assemble the output (no cache I/O).
///
/// # Errors
///
/// Any version, build or collect error.
async fn build(ctx: LocalCheckout<'_>, reporter: &dyn ProgressReporter) -> Result<BuildOutput> {
    // Read before building, as registry builds do: the record of what was
    // built must not depend on what the build scripts do to `.git`.
    let head = ctx
        .workspace
        .cloned_repository("local build()")?
        .get_head_commit_pair()
        .await?;
    let version = local_version(&ctx)?;
    tracing::info!(
        "Building {} v{} from {} (local: {})",
        ctx.request.project,
        version,
        printable(&ctx.resolved.detailed_description()),
        printable(&ctx.origin.repo_dir.to_string_lossy())
    );
    let built = build_variants(&ctx, &version, reporter).await?;
    Ok(assemble(ctx, version, built, head))
}

/// The version to build, resolved against the checkout
/// ([`checked_out::resolve_version`]).
///
/// # Errors
///
/// As [`checked_out::resolve_version`].
fn local_version(ctx: &LocalCheckout<'_>) -> Result<String> {
    checked_out::resolve_version(
        &ctx.request.project,
        ctx.request.version.as_deref(),
        ctx.builder(),
        &ctx.workspace.repo_path(),
    )
}

/// Build the requested variants (all of a multi-variant builder's when
/// none are requested, as registry builds do) at `version` and deliver
/// them to the output directory.
///
/// # Errors
///
/// Any version-override, build or collect error.
async fn build_variants(
    ctx: &LocalCheckout<'_>,
    version: &str,
    reporter: &dyn ProgressReporter,
) -> Result<Built> {
    let keys = cache::variant_keys(ctx.builder(), &ctx.request.variant_refs());
    let variants: Vec<&str> = keys.iter().filter_map(|k| k.as_deref()).collect();
    let spec = CheckedOut {
        workspace: ctx.workspace,
        builder: ctx.builder(),
        version,
        pinned: ctx.request.version.is_some(),
        strip_credentials: ctx.untrusted,
    };
    let delivery = Delivery::Output(ctx.request.output_dir.as_path());
    build_checked_out(&spec, &variants, delivery, reporter).await
}

/// The [`BuildOutput`] of a finished local build.
///
/// # Arguments
///
/// * `ctx` - The build
/// * `version` - The version built
/// * `built` - What [`build_variants`] produced
/// * `(commit, commit_short)` - The clone's HEAD
fn assemble(
    ctx: LocalCheckout<'_>,
    version: String,
    built: Built,
    (commit, commit_short): (String, String),
) -> BuildOutput {
    let variants = variants_built(&built.artifacts);
    let output_dir = ctx.request.output_dir.clone();
    BuildOutput {
        result: BuildResult::new(built.artifacts, output_dir, version, variants),
        branch: branch_label(&ctx.resolved),
        resolved_ref: ctx.resolved,
        commit,
        commit_short,
        version_override: built.version_override,
        local: Some(ctx.origin),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::RefSource;

    const SHA: &str = "c45bc8f0e1d2c3b4a5968778695a4b3c2d1e0f9a";

    #[tokio::test]
    async fn uncommitted_is_refused_when_head_moved_after_the_first_check() {
        use crate::build::progress::NullReporter;
        use crate::git::testutil::{git, git_stdout};
        const DATE: &str = "2024-01-01T10:00:00";
        let dir = tempfile::tempdir().expect("temp dir");
        let p = dir.path();
        git(p, &["init", "--quiet"], DATE);
        git(p, &["commit", "--quiet", "--allow-empty", "-m", "c1"], DATE);
        let repo = LocalRepo::open(p).await.expect("open");
        let built = git_stdout(p, &["rev-parse", "HEAD"]);
        // The first check (before the trust check) passes...
        ensure_head(&repo, &built)
            .await
            .expect("HEAD is the built commit");
        // ...then HEAD moves, e.g. while the user reads the trust question.
        git(p, &["commit", "--quiet", "--allow-empty", "-m", "c2"], DATE);
        let moved = git_stdout(p, &["rev-parse", "HEAD"]);

        let err = snapshot(&repo, true, &built, &NullReporter)
            .await
            .expect_err("HEAD moved");

        assert_eq!(
            err.to_string(),
            not_head(repo.root(), &built, &moved).to_string()
        );
        assert!(
            snapshot(&repo, true, &moved, &NullReporter).await.is_ok(),
            "control: the current HEAD snapshots"
        );
    }

    #[test]
    fn a_warm_is_refused_and_a_build_is_not() {
        assert!(refuse_warm(false).is_ok());
        let err = refuse_warm(true).unwrap_err();
        assert!(
            matches!(&err, Error::Cache(m) if m.contains("never cached")),
            "{err:?}"
        );
    }

    #[test]
    fn resolved_refs_name_branches_and_tags_and_carry_the_commit() {
        let cases = [
            (
                RefSource::Branch("feature/x".into()),
                "feature/x",
                "branch 'feature/x'",
            ),
            (RefSource::Tag("v1.0".into()), "v1.0", "tag 'v1.0'"),
            (RefSource::Commit(SHA.into()), SHA, "commit c45bc8f"),
        ];
        for (source, git_ref, description) in cases {
            let local = LocalRef {
                source: source.clone(),
                sha: SHA.into(),
            };
            let resolved = resolved_ref("input", &local);
            assert_eq!(resolved.input, "input");
            assert_eq!(resolved.source, source);
            assert_eq!(resolved.git_ref, git_ref);
            assert_eq!(resolved.commit_sha.as_deref(), Some(SHA));
            assert!(resolved.fork.is_none());
            assert_eq!(resolved.detailed_description(), description);
            assert_eq!(resolved_sha(&resolved).unwrap(), SHA);
        }
    }

    #[test]
    fn a_ref_without_a_commit_is_an_error() {
        let resolved = ResolvedRef {
            input: "x".into(),
            source: RefSource::Branch("x".into()),
            git_ref: "x".into(),
            commit_sha: None,
            fork: None,
        };
        assert!(matches!(resolved_sha(&resolved), Err(Error::Git(_))));
    }

    #[test]
    fn not_head_names_both_commits_and_the_rule() {
        let other = "a219de90e1d2c3b4a5968778695a4b3c2d1e0f9a";
        let err = not_head(Path::new("/r"), other, SHA).to_string();
        assert_eq!(
            err,
            "Local repository '/r' can build uncommitted changes only on top of HEAD's \
             commit (c45bc8f), but the ref to build is commit a219de9 (build HEAD, or drop \
             the uncommitted option)"
        );
    }

    #[test]
    fn a_commit_approval_must_name_the_resolved_commit() {
        let root = Path::new("/r");
        let other = "a219de90e1d2c3b4a5968778695a4b3c2d1e0f9a";
        for approval in [
            ForkApproval::Deny,
            ForkApproval::Any,
            ForkApproval::Commit(SHA.to_string()),
            ForkApproval::Commit(SHA.to_uppercase()),
        ] {
            assert!(
                ensure_approved_commit(root, SHA, &approval).is_ok(),
                "{approval:?}"
            );
        }
        for approved in [other, "c45bc8f", "\u{1b}[2J"] {
            let err = ensure_approved_commit(root, SHA, &ForkApproval::Commit(approved.into()))
                .expect_err("another commit");
            let Error::LocalApprovalStale {
                path,
                approved: given,
                current,
            } = &err
            else {
                panic!("expected LocalApprovalStale, got {err:?}");
            };
            assert_eq!(path, root);
            assert_eq!(given, approved, "as given");
            assert_eq!(current, SHA);
            let message = err.to_string();
            assert!(
                message.ends_with(" → c45bc8f); run the command again"),
                "{message}"
            );
            assert!(!message.contains('\u{1b}'), "escaped: {message}");
        }
    }

    #[test]
    fn missing_files_lists_what_is_not_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("plugin.php"), "x").unwrap();
        std::fs::create_dir(dir.path().join("dir.php")).unwrap();

        let missing = missing_files(dir.path(), &["plugin.php", "dir.php", "gone.php"]);

        assert_eq!(missing, ["dir.php", "gone.php"]);
        assert!(missing_files(dir.path(), &["plugin.php"]).is_empty());
    }

    #[test]
    fn local_source_defaults_to_committed_code() {
        let source = LocalSource::new("/r");
        assert_eq!(source.repo_dir, PathBuf::from("/r"));
        assert!(!source.uncommitted);
        assert!(source.uncommitted(true).uncommitted);
    }

    #[test]
    fn requests_build_from_the_registry_unless_given_a_local_source() {
        let request = BuildRequest::new("p", "HEAD", "/out");
        assert_eq!(request.local, None);
        let local = request.local(Some(LocalSource::new("/r").uncommitted(true)));
        assert_eq!(local.local, Some(LocalSource::new("/r").uncommitted(true)));
        // A warm can't name a local repository.
        let warm = crate::commands::build::WarmRequest::new("p", "develop").into_build_request();
        assert_eq!(warm.local, None);
    }
}

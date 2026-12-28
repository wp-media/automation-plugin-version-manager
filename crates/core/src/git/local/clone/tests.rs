//! Tests of the local build clone: real source repositories cloned into
//! temporary directories.

use super::*;
#[cfg(unix)]
use crate::git::testutil::file_url;
use crate::git::testutil::{git, git_stdout};
use tempfile::TempDir;

const DATE: &str = "2024-01-01T10:00:00";

/// A source repository on `main` with commits `one`, `two` (`f` = the
/// message), packed, then `three` as loose objects, so both object kinds
/// exist.
fn source() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    let p = dir.path();
    git(p, &["init", "--quiet", "--initial-branch=main"], DATE);
    for (i, content) in ["one", "two", "three"].into_iter().enumerate() {
        std::fs::write(p.join("f"), content).expect("write");
        git(p, &["add", "f"], DATE);
        git(p, &["commit", "-qm", content], DATE);
        if i == 1 {
            git(p, &["repack", "-a", "-d", "-q"], DATE);
        }
    }
    dir
}

/// Opens `dir` as a local repository.
async fn open(dir: &Path) -> LocalRepo {
    LocalRepo::open(dir).await.expect("open")
}

/// Clones `source` into a fresh holder directory; returns both.
async fn clone_of(source: &LocalRepo) -> (TempDir, Repository) {
    let holder = TempDir::new().expect("temp dir");
    let clone = source
        .clone_into(&holder.path().join("clone"))
        .await
        .expect("clone");
    (holder, clone)
}

#[tokio::test]
async fn checks_out_the_commit_and_verifies_head() {
    let dir = source();
    let first = git_stdout(dir.path(), &["rev-parse", "main~2"]);
    let repo = open(dir.path()).await;
    let (_holder, clone) = clone_of(&repo).await;

    // Nothing checked out before `check_out_in`.
    assert!(!clone.path().join("f").exists());
    repo.check_out_in(&clone, &first).await.expect("checkout");

    assert_eq!(
        std::fs::read_to_string(clone.path().join("f")).unwrap(),
        "one"
    );
    assert_eq!(clone.get_head_commit().await.unwrap(), first);
}

#[tokio::test]
async fn a_commit_only_a_detached_head_reaches_is_cloned() {
    let dir = source();
    git(dir.path(), &["checkout", "-q", "--detach"], DATE);
    std::fs::write(dir.path().join("f"), "detached").expect("write");
    git(dir.path(), &["commit", "-qam", "detached"], DATE);
    let detached = git_stdout(dir.path(), &["rev-parse", "HEAD"]);
    let repo = open(dir.path()).await;
    let (_holder, clone) = clone_of(&repo).await;

    repo.check_out_in(&clone, &detached)
        .await
        .expect("checkout");
    assert_eq!(
        std::fs::read_to_string(clone.path().join("f")).unwrap(),
        "detached"
    );
}

/// Without `--no-hardlinks`, git links the source's object files into the
/// clone: a build writing to them would change the user's repository.
#[cfg(unix)]
#[tokio::test]
async fn object_files_are_copied_never_hardlinked() {
    use std::collections::HashSet;
    use std::os::unix::fs::MetadataExt;

    let dir = source();
    let repo = open(dir.path()).await;
    let (_holder, clone) = clone_of(&repo).await;

    let inodes = |root: &Path| -> HashSet<(u64, u64)> {
        files_under(&root.join(".git/objects"))
            .iter()
            .map(|f| {
                let meta = std::fs::metadata(f).expect("stat");
                (meta.dev(), meta.ino())
            })
            .collect()
    };
    let source_files = files_under(&dir.path().join(".git/objects"));
    let clone_files = files_under(&clone.path().join(".git/objects"));
    assert!(
        source_files
            .iter()
            .any(|f| f.extension().is_some_and(|e| e == "pack"))
            && clone_files.len() > 1,
        "fixture has packed and loose objects: {source_files:?} / {clone_files:?}"
    );
    let shared: Vec<_> = inodes(dir.path())
        .intersection(&inodes(clone.path()))
        .copied()
        .collect();
    assert!(shared.is_empty(), "hardlinked objects: {shared:?}");
    for file in &clone_files {
        assert_eq!(std::fs::metadata(file).unwrap().nlink(), 1, "{file:?}");
    }
}

/// Every regular file under `dir`, recursively.
#[cfg(unix)]
fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test]
async fn cloning_never_writes_to_the_source() {
    let dir = source();
    // A stat-dirty tracked file: what an index refresh would rewrite.
    std::fs::write(dir.path().join("f"), "three").expect("touch");
    let index = dir.path().join(".git/index");
    let before = (
        std::fs::read(&index).unwrap(),
        std::fs::metadata(&index).unwrap().modified().unwrap(),
    );
    let head = git_stdout(dir.path(), &["rev-parse", "HEAD"]);
    let repo = open(dir.path()).await;
    let (_holder, clone) = clone_of(&repo).await;
    repo.check_out_in(&clone, &head).await.expect("checkout");

    let after = (
        std::fs::read(&index).unwrap(),
        std::fs::metadata(&index).unwrap().modified().unwrap(),
    );
    assert!(before == after, "the source's index changed");
}

#[cfg(unix)]
#[tokio::test]
async fn a_partial_source_missing_blobs_is_refused_with_the_remedy() {
    let upstream = source();
    git(
        upstream.path(),
        &["config", "uploadpack.allowFilter", "true"],
        DATE,
    );
    let first = git_stdout(upstream.path(), &["rev-parse", "main~2"]);
    let holder = TempDir::new().expect("temp dir");
    let partial = holder.path().join("partial");
    let url = file_url(&upstream);
    git(
        holder.path(),
        &["clone", "-q", "--filter=blob:none", &url, "partial"],
        DATE,
    );
    let repo = open(&partial).await;
    let (_clone_holder, clone) = clone_of(&repo).await;

    let err = repo
        .check_out_in(&clone, &first)
        .await
        .expect_err("blobs of an old commit are missing");
    let Error::LocalRepo { reason, .. } = &err else {
        panic!("expected LocalRepo, got {err:?}");
    };
    assert!(reason.contains("partial clone"), "{reason}");
    assert!(reason.contains("git fetch --refetch"), "{reason}");
    assert!(reason.contains(&first[..7]), "{reason}");
    // Refused before checking out: nothing was written to the work tree.
    assert!(!clone.path().join("f").exists());
}

#[tokio::test]
async fn a_failed_clone_is_an_error() {
    let dir = source();
    let repo = open(dir.path()).await;
    let holder = TempDir::new().expect("temp dir");
    let dest = holder.path().join("taken");
    std::fs::create_dir(&dest).expect("mkdir");
    std::fs::write(dest.join("x"), "x").expect("write");

    let Err(err) = repo.clone_into(&dest).await else {
        panic!("a clone into a non-empty directory must fail");
    };
    assert!(
        matches!(&err, Error::Git(m) if m.contains("git clone of local repository")),
        "{err:?}"
    );
}

/// A non-shallow partial source clones fine, so a clone failing for
/// another reason (here a non-empty destination) keeps git's error, with
/// no partial-clone remedy.
#[cfg(unix)]
#[tokio::test]
async fn an_unrelated_clone_failure_of_a_partial_source_gets_no_partial_hint() {
    let upstream = source();
    git(
        upstream.path(),
        &["config", "uploadpack.allowFilter", "true"],
        DATE,
    );
    let holder = TempDir::new().expect("temp dir");
    let url = file_url(&upstream);
    git(
        holder.path(),
        &["clone", "-q", "--filter=blob:none", &url, "partial"],
        DATE,
    );
    let repo = open(&holder.path().join("partial")).await;
    assert!(repo.is_partial().await.expect("is_partial"));
    let dest = holder.path().join("taken");
    std::fs::create_dir(&dest).expect("mkdir");
    std::fs::write(dest.join("x"), "x").expect("write");

    let Err(err) = repo.clone_into(&dest).await else {
        panic!("a clone into a non-empty directory must fail");
    };

    let Error::Git(message) = &err else {
        panic!("expected Git, got {err:?}");
    };
    assert!(
        message.contains("git clone of local repository") && message.contains("already exists"),
        "{message}"
    );
    assert!(!message.contains("--refetch"), "{message}");
}

#[tokio::test]
async fn check_out_in_refuses_anything_but_a_full_sha() {
    let dir = source();
    let repo = open(dir.path()).await;
    let (_holder, clone) = clone_of(&repo).await;
    let head = git_stdout(dir.path(), &["rev-parse", "HEAD"]);

    for bad in [&head[..7], "main", "--all", ""] {
        let err = repo.check_out_in(&clone, bad).await.expect_err(bad);
        assert!(
            matches!(&err, Error::Git(m) if m.contains("is not a full commit SHA")),
            "{bad:?}: {err:?}"
        );
    }
}

/// The clone keeps no way back to the user's repository: no remote (a
/// build could otherwise `git push` into it) and no mention of its path.
#[tokio::test]
async fn the_clone_has_no_remote_and_no_trace_of_the_source_path() {
    let dir = source();
    let repo = open(dir.path()).await;
    let (_holder, clone) = clone_of(&repo).await;

    assert_eq!(git_stdout(clone.path(), &["remote"]), "");
    let config = std::fs::read_to_string(clone.path().join(".git/config")).unwrap();
    let root = repo.root().to_string_lossy().into_owned();
    assert!(!config.contains(&root), "{config}");
    // Still complete and buildable.
    let head = git_stdout(dir.path(), &["rev-parse", "HEAD"]);
    repo.check_out_in(&clone, &head).await.expect("checkout");
}

/// A source made with `--shared` borrows objects through `alternates`; the
/// clone copies them instead (`--dissociate`).
#[tokio::test]
async fn a_source_with_alternates_gives_a_self_contained_clone() {
    let upstream = source();
    let holder = TempDir::new().expect("temp dir");
    let shared = holder.path().join("shared");
    let upstream_path = upstream.path().to_string_lossy().into_owned();
    git(
        holder.path(),
        &["clone", "-q", "--shared", &upstream_path, "shared"],
        DATE,
    );
    assert!(
        shared.join(".git/objects/info/alternates").exists(),
        "fixture"
    );
    let repo = open(&shared).await;
    let (_clone_holder, clone) = clone_of(&repo).await;

    assert!(!clone.path().join(".git/objects/info/alternates").exists());
    git(
        clone.path(),
        &["fsck", "--no-dangling", "--no-progress"],
        DATE,
    );
    let first = git_stdout(&shared, &["rev-parse", "main~2"]);
    repo.check_out_in(&clone, &first).await.expect("checkout");
    assert_eq!(
        std::fs::read_to_string(clone.path().join("f")).unwrap(),
        "one"
    );
}

/// From a shallow source git clones through its transport: a commit no
/// branch, tag or HEAD reaches is not copied, and the hint says why.
#[cfg(unix)]
#[tokio::test]
async fn a_commit_a_shallow_source_does_not_hand_over_gets_the_shallow_hint() {
    let upstream = source();
    let holder = TempDir::new().expect("temp dir");
    let shallow = holder.path().join("shallow");
    let url = file_url(&upstream);
    git(
        holder.path(),
        &["clone", "-q", "--depth", "1", &url, "shallow"],
        DATE,
    );
    git(&shallow, &["checkout", "-q", "--detach"], DATE);
    std::fs::write(shallow.join("f"), "dangling").expect("write");
    git(&shallow, &["commit", "-qam", "dangling"], DATE);
    let dangling = git_stdout(&shallow, &["rev-parse", "HEAD"]);
    git(&shallow, &["checkout", "-q", "main"], DATE);
    let repo = open(&shallow).await;
    let (_clone_holder, clone) = clone_of(&repo).await;

    let err = repo
        .check_out_in(&clone, &dangling)
        .await
        .expect_err("the dangling commit was not cloned");
    let Error::LocalRepo { reason, .. } = &err else {
        panic!("expected LocalRepo, got {err:?}");
    };
    assert!(
        reason.contains(&format!("lacks commit {}", &dangling[..7])),
        "{reason}"
    );
    assert!(
        reason.contains("shallow") && reason.contains("--unshallow"),
        "{reason}"
    );
    assert!(!reason.contains("--refetch"), "{reason}");
    // The branch tip is handed over and builds.
    let tip = git_stdout(&shallow, &["rev-parse", "main"]);
    repo.check_out_in(&clone, &tip).await.expect("checkout");
}

/// A shallow *and* partial source can't hand over blobs it never fetched:
/// the clone fails, and the hint covers both causes.
#[cfg(unix)]
#[tokio::test]
async fn a_shallow_partial_source_gets_both_remedies() {
    let upstream = source();
    git(
        upstream.path(),
        &["config", "uploadpack.allowFilter", "true"],
        DATE,
    );
    git(upstream.path(), &["branch", "other", "main~1"], DATE);
    let holder = TempDir::new().expect("temp dir");
    let sp = holder.path().join("sp");
    let url = file_url(&upstream);
    let args = [
        "clone",
        "-q",
        "--depth",
        "1",
        "--no-single-branch",
        "--filter=blob:none",
    ];
    git(
        holder.path(),
        &[&args[..], &[url.as_str(), "sp"]].concat(),
        DATE,
    );
    // A local branch at a commit whose blobs were never fetched.
    git(&sp, &["branch", "other", "origin/other"], DATE);
    let repo = open(&sp).await;
    let dest = TempDir::new().expect("temp dir");

    let Err(err) = repo.clone_into(&dest.path().join("clone")).await else {
        panic!("the transport can't send missing blobs");
    };

    let Error::LocalRepo { reason, .. } = &err else {
        panic!("expected LocalRepo, got {err:?}");
    };
    assert!(reason.contains("could not be cloned"), "{reason}");
    // A likely cause, not a certain one: the failure may be unrelated.
    assert!(
        reason.contains("if that reports missing objects"),
        "{reason}"
    );
    assert!(
        reason.contains("--unshallow") && reason.contains("--refetch"),
        "{reason}"
    );
    // One path mention (the error's own), no nested error text.
    let message = err.to_string();
    assert!(!message.contains("Git error"), "{message}");
    assert!(
        !reason.contains("git clone of local repository"),
        "{reason}"
    );
}

#[tokio::test]
async fn partial_and_shallow_checks_read_the_config() {
    let dir = source();
    let repo = open(dir.path()).await;
    assert!(!repo.is_partial().await.unwrap());
    assert!(!repo.is_shallow().await.unwrap());
    git(
        dir.path(),
        &["config", "remote.origin.promisor", "false"],
        DATE,
    );
    assert!(!repo.is_partial().await.unwrap(), "false is not a promisor");
    git(
        dir.path(),
        &["config", "remote.fork.promisor", "true"],
        DATE,
    );
    assert!(repo.is_partial().await.unwrap());
    let other = source();
    git(
        other.path(),
        &["config", "extensions.partialClone", "origin"],
        DATE,
    );
    assert!(open(other.path()).await.is_partial().await.unwrap());
    assert_eq!(repo.missing_hint().await.unwrap(), PARTIAL_CLONE_HINT);
}

#[test]
fn count_missing_counts_marked_lines_only() {
    assert_eq!(count_missing(""), 0);
    assert_eq!(count_missing("abc\ndef f\n"), 0);
    assert_eq!(count_missing("abc\n?def\n?123\nfed x?\n"), 2);
}

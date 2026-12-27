//! Tests of the short `.git`.

use std::path::PathBuf;

use super::*;
use crate::git::testutil::{git as git_ok, git_stdout, make_remote_repo};

/// The date of every test commit.
const DATE: &str = "2025-06-01T10:00:00";

/// The `.git` made from a checkout, beside a copy of nothing else.
struct Made {
    /// Holds the repository; removed on drop.
    holder: TempDir,
}

impl Made {
    /// Make it from `checkout`.
    async fn from(checkout: &Path) -> Self {
        let holder = TempDir::new().unwrap();
        let made = create(checkout, holder.path()).await.unwrap();
        fs::rename(made.path(), holder.path().join(".git")).unwrap();
        Self { holder }
    }

    /// What `git <args>` prints in it.
    fn git(&self, args: &[&str]) -> String {
        git_stdout(self.holder.path(), args)
    }

    /// The names of all its objects, sorted.
    fn objects(&self) -> Vec<String> {
        let all = self.git(&[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ]);
        let mut all: Vec<_> = all.lines().map(String::from).collect();
        all.sort();
        all
    }
}

/// The objects of `HEAD`'s commit at `dir`, sorted.
fn objects_of_head(dir: &Path) -> Vec<String> {
    let args = [
        "rev-list",
        "--objects",
        "--no-walk",
        "--no-object-names",
        "HEAD",
    ];
    let mut all: Vec<_> = git_stdout(dir, &args).lines().map(String::from).collect();
    all.sort();
    all
}

/// The content of every file under `dir` except the packs, joined.
fn small_files(dir: &Path) -> String {
    let mut text = String::new();
    for entry in walkdir::WalkDir::new(dir) {
        let entry = entry.unwrap();
        if entry.file_type().is_file()
            && !entry.path().components().any(|c| c.as_os_str() == "pack")
        {
            text += &String::from_utf8_lossy(&fs::read(entry.path()).unwrap());
        }
    }
    text
}

#[tokio::test]
async fn it_has_the_built_commit_and_nothing_else_of_the_repository() {
    let repo = make_remote_repo();
    let dir = repo.path();
    git_ok(dir, &["checkout", "-q", "feature/x"], DATE);
    fs::write(dir.join("other"), "of another branch").unwrap();
    git_ok(dir, &["add", "other"], DATE);
    git_ok(dir, &["commit", "-qm", "unpublished"], DATE);
    git_ok(dir, &["checkout", "-q", "main"], DATE);
    fs::write(dir.join("f"), "stashed").unwrap();
    git_ok(dir, &["stash", "-q"], DATE);
    let url = "https://user:tokensecret@host.test/r.git";
    git_ok(dir, &["remote", "add", "origin", url], DATE);
    git_ok(dir, &["config", "user.email", "person@secret.test"], DATE);

    let made = Made::from(dir).await;

    assert_eq!(made.objects(), objects_of_head(dir));
    assert_eq!(made.objects().len(), 3, "commit, folder, file");
    let head = git_stdout(dir, &["rev-parse", "HEAD"]);
    assert_eq!(made.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(
        made.git(&["for-each-ref"]),
        format!("{head} commit\trefs/heads/main")
    );
    assert_eq!(made.git(&["rev-list", "--all", "--count"]), "1");
    for args in [&["remote"][..], &["stash", "list"], &["reflog"], &["tag"]] {
        assert_eq!(made.git(args), "", "{args:?}");
    }
    made.git(&["fsck", "--strict"]);
    let files = small_files(made.holder.path());
    let place = dir.to_str().unwrap();
    for secret in ["secret", "unpublished", "host.test", "file://", place] {
        assert!(!files.contains(secret), "{secret} in {files}");
    }
}

#[tokio::test]
async fn it_is_on_the_same_branch_or_detached() {
    let repo = make_remote_repo();
    for branch in ["feature/x", "main"] {
        git_ok(repo.path(), &["checkout", "-q", branch], DATE);
        let made = Made::from(repo.path()).await;
        assert_eq!(made.git(&["symbolic-ref", "--short", "HEAD"]), branch);
        assert_eq!(made.git(&["branch", "--show-current"]), branch);
    }

    git_ok(repo.path(), &["checkout", "-q", "v1.0.0"], DATE);
    let made = Made::from(repo.path()).await;
    assert_eq!(made.git(&["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
    assert_eq!(made.git(&["for-each-ref"]), "");
    assert_eq!(
        made.git(&["rev-parse", "HEAD"]),
        git_stdout(repo.path(), &["rev-parse", "v1.0.0"])
    );
}

#[tokio::test]
async fn a_linked_work_tree_and_a_borrowing_clone_give_their_own_commit() {
    let repo = make_remote_repo();
    let holder = TempDir::new().unwrap();
    let linked = holder.path().join("linked");
    let linked_name = linked.to_str().unwrap();
    git_ok(
        repo.path(),
        &["worktree", "add", "-q", linked_name, "feature/x"],
        DATE,
    );
    assert!(linked.join(".git").is_file());
    let borrowing = holder.path().join("borrowing");
    let source = repo.path().to_str().unwrap();
    git_ok(
        holder.path(),
        &[
            "clone",
            "-q",
            "--shared",
            source,
            borrowing.to_str().unwrap(),
        ],
        DATE,
    );

    for (checkout, branch) in [(&linked, "feature/x"), (&borrowing, "main")] {
        let made = Made::from(checkout).await;
        assert_eq!(made.git(&["branch", "--show-current"]), branch);
        assert_eq!(made.objects(), objects_of_head(checkout));
        made.git(&["fsck", "--strict"]);
    }
}

#[tokio::test]
async fn sha256_repositories_and_submodules_work() {
    let holder = TempDir::new().unwrap();
    let dir = holder.path();
    git_ok(
        dir,
        &[
            "init",
            "-q",
            "--object-format=sha256",
            "--initial-branch=main",
        ],
        DATE,
    );
    fs::write(dir.join("a"), "a").unwrap();
    git_ok(dir, &["add", "a"], DATE);
    let library = format!("160000,{},library", "1".repeat(64));
    git_ok(
        dir,
        &["update-index", "--add", "--cacheinfo", &library],
        DATE,
    );
    git_ok(dir, &["commit", "-qm", "one"], DATE);

    let made = Made::from(dir).await;

    let head = git_stdout(dir, &["rev-parse", "HEAD"]);
    assert_eq!(head.len(), 64);
    assert_eq!(made.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(made.objects(), objects_of_head(dir));
    let files = made.git(&["ls-files", "-s"]);
    assert!(files.contains("160000"), "{files}");
}

/// A clone that lacks the content of files, and names a program to fetch it.
#[cfg(unix)]
#[tokio::test]
async fn missing_objects_are_an_error_and_never_fetched() {
    use crate::git::testutil::file_url;
    let source = make_remote_repo();
    git_ok(
        source.path(),
        &["config", "uploadpack.allowFilter", "true"],
        DATE,
    );
    let holder = TempDir::new().unwrap();
    let clone: PathBuf = holder.path().join("clone");
    let url = file_url(&source);
    git_ok(
        holder.path(),
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--filter=blob:none",
            &url,
            clone.to_str().unwrap(),
        ],
        DATE,
    );
    let ran = holder.path().join("ran");
    let program = format!("touch '{}'; git-upload-pack", ran.to_string_lossy());
    git_ok(
        &clone,
        &["config", "remote.origin.uploadpack", &program],
        DATE,
    );

    let error = create(&clone, holder.path()).await.unwrap_err();

    assert!(matches!(error, Error::Git(_)), "{error}");
    assert!(!ran.exists());
}

#[tokio::test]
async fn the_commit_is_packed_not_what_replaces_it() {
    let repo = make_remote_repo();
    let expected = objects_of_head(repo.path());
    git_ok(repo.path(), &["replace", "HEAD", "HEAD~1"], DATE);

    let made = Made::from(repo.path()).await;

    assert_eq!(made.objects(), expected);
}

/// The commands that would run a hook and `core.fsmonitor`, with a
/// configuration that names both.
#[cfg(unix)]
#[tokio::test]
async fn a_git_from_here_starts_no_program() {
    use std::os::unix::fs::PermissionsExt;
    let repo = make_remote_repo();
    let holder = TempDir::new().unwrap();
    let ran = holder.path().join("ran");
    let hook = holder.path().join("post-index-change");
    let script = format!("#!/bin/sh\necho \"$0\" >> '{}'\n", ran.to_string_lossy());
    fs::write(&hook, script).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let hook = hook.to_str().unwrap();
    let hooks = holder.path().to_str().unwrap();
    git_ok(repo.path(), &["config", "core.hooksPath", hooks], DATE);
    git_ok(repo.path(), &["config", "core.fsmonitor", hook], DATE);
    let _ = fs::remove_file(&ran);

    for args in [["read-tree", "HEAD"], ["status", "--short"]] {
        let out = run(git(repo.path()).args(args)).await.unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!ran.exists(), "{args:?}");
    }

    // Without these settings they run.
    git_ok(repo.path(), &["read-tree", "HEAD"], DATE);
    assert!(ran.exists());
}

#[test]
fn records_of_a_tree_are_read_by_mode() {
    let tree = b"100755 blob 11\trun\x00100644 blob 22\ta\tb\n\x00120000 blob 33\tl\xff\0";
    let with = |mode| paths_with_mode(tree, mode).unwrap();
    assert_eq!(with(MODE_EXECUTABLE), HashSet::from([b"run".to_vec()]));
    assert_eq!(with(MODE_LINK), HashSet::from([b"l\xff".to_vec()]));
    assert_eq!(with(b"100644"), HashSet::from([b"a\tb\n".to_vec()]));
    assert_eq!(paths_with_mode(b"", MODE_LINK), Some(HashSet::new()));
    for broken in [&b"no tab\0"[..], b"nospace\tx\0"] {
        assert_eq!(paths_with_mode(broken, MODE_LINK), None);
    }
}

#[test]
fn a_path_is_looked_up_as_git_writes_it() {
    let path: PathBuf = ["a", "b c", "d"].iter().collect();
    assert_eq!(key(&path), b"a/b c/d");
}

#[tokio::test]
async fn the_disk_tells_unless_git_says_it_cannot() {
    let repo = make_remote_repo();
    let of = async || CommittedModes::of(repo.path()).await.unwrap();
    if cfg!(unix) {
        assert_eq!(of().await, CommittedModes::default());
        assert_eq!(of().await.is_executable(Path::new("f")), None);
    }
    git_ok(repo.path(), &["config", "core.fileMode", "false"], DATE);
    assert_eq!(of().await.is_executable(Path::new("f")), Some(false));
    git_ok(repo.path(), &["config", "core.fileMode", "maybe"], DATE);
    if cfg!(unix) {
        CommittedModes::of(repo.path()).await.unwrap_err();
    }
}

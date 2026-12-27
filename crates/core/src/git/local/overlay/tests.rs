//! Tests of the uncommitted overlay: real source repositories, snapshots
//! replayed on real clones, and the pure helpers.

use super::*;
use crate::git::testutil::git;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const DATE: &str = "2024-01-01T10:00:00";

/// Bytes of the committed binary file (NULs make git treat it as binary).
const BINARY_V1: &[u8] = b"\x00\x01\x02bin\xff";

/// A source repository with one commit: text files `m`, `d`, `r`, script
/// `s.sh`, binary `b.bin`, and a `.gitignore` ignoring `*.log`. Line-ending
/// conversion is off, so Windows runners keep the bytes as written.
fn source() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    let p = dir.path();
    git(p, &["init", "--quiet"], DATE);
    git(p, &["config", "core.autocrlf", "false"], DATE);
    write(p, "m", b"a\nb\n");
    write(p, "d", b"x\n");
    write(p, "r", b"r1\nr2\nr3\nr4\n");
    write(p, "s.sh", b"echo hi\n");
    write(p, "b.bin", BINARY_V1);
    write(p, ".gitignore", b"*.log\n");
    git(p, &["add", "."], DATE);
    git(p, &["commit", "-qm", "c1"], DATE);
    dir
}

/// Snapshots against the repository's current `HEAD` commit, as the build
/// does once it checked that commit is the one it builds.
trait SnapshotHead {
    /// [`LocalRepo::snapshot`] with `HEAD`'s full SHA as its base.
    async fn snapshot_head(&self) -> Result<Overlay>;
}

impl SnapshotHead for LocalRepo {
    async fn snapshot_head(&self) -> Result<Overlay> {
        self.snapshot(&self.head_sha().await?).await
    }
}

/// Writes `bytes` to `root/relative`, creating parent directories.
fn write(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, bytes).expect("write");
}

/// The bytes of `root/relative`.
fn read(root: &Path, relative: &str) -> Vec<u8> {
    std::fs::read(root.join(relative)).expect("read")
}

/// A fresh clone of `source` at its `HEAD` (line-ending conversion off);
/// returns the temp dir holding it and the clone's root.
fn clone_of(source: &Path) -> (TempDir, PathBuf) {
    let parent = TempDir::new().expect("temp dir");
    let clone = parent.path().join("clone");
    let src = source.to_str().expect("utf-8 temp path");
    let dst = clone.to_str().expect("utf-8 temp path");
    git(
        parent.path(),
        &["clone", "-q", "--config", "core.autocrlf=false", src, dst],
        DATE,
    );
    (parent, clone)
}

/// The result of [`replay`]: the overlay, what applying it did, and the
/// clone it was applied to (kept alive by `_holder`).
struct Replayed {
    overlay: Overlay,
    stats: OverlayStats,
    clone: PathBuf,
    _holder: TempDir,
}

/// Snapshots `source` and applies the overlay to a fresh clone of it.
async fn replay(source: &Path) -> Replayed {
    let overlay = LocalRepo::open(source)
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let (holder, clone) = clone_of(source);
    let stats = overlay.apply(&clone).await.expect("apply");
    Replayed {
        overlay,
        stats,
        clone,
        _holder: holder,
    }
}

/// `git status --porcelain` of `dir`, without the optional index refresh.
fn status(dir: &Path) -> String {
    let out = crate::git::command()
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain"])
        .current_dir(dir)
        .output()
        .expect("git must be runnable in tests");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn replays_an_unstaged_modification() {
    let src = source();
    write(src.path(), "m", b"a\nB\n");
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "m"), b"a\nB\n");
    assert_eq!(r.stats.modified, 1);
    assert_eq!(r.stats.untracked, 0);
    assert_eq!(status(&r.clone), status(src.path()));
}

#[tokio::test]
async fn replays_staged_changes() {
    let src = source();
    write(src.path(), "m", b"staged\n");
    write(src.path(), "new", b"added\n");
    git(src.path(), &["add", "m", "new"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "m"), b"staged\n");
    assert_eq!(read(&r.clone, "new"), b"added\n");
    assert_eq!(r.stats.modified, 2);
}

#[tokio::test]
async fn replays_a_staged_change_edited_again() {
    let src = source();
    write(src.path(), "m", b"staged\n");
    git(src.path(), &["add", "m"], DATE);
    write(src.path(), "m", b"worktree\n");
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "m"), b"worktree\n");
}

#[tokio::test]
async fn replays_deletions() {
    let src = source();
    std::fs::remove_file(src.path().join("d")).expect("rm");
    git(src.path(), &["rm", "-q", "r"], DATE);
    let r = replay(src.path()).await;
    assert!(!r.clone.join("d").exists());
    assert!(!r.clone.join("r").exists());
    assert_eq!(r.stats.modified, 2);
}

#[tokio::test]
async fn replays_a_rename() {
    let src = source();
    git(src.path(), &["mv", "r", "renamed"], DATE);
    let r = replay(src.path()).await;
    assert!(!r.clone.join("r").exists());
    assert_eq!(read(&r.clone, "renamed"), b"r1\nr2\nr3\nr4\n");
    assert_eq!(r.stats.modified, 2, "a rename is a delete and an add");
}

#[cfg(unix)]
#[tokio::test]
async fn replays_a_mode_change() {
    use std::os::unix::fs::PermissionsExt;
    let src = source();
    let script = src.path().join("s.sh");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let r = replay(src.path()).await;
    let mode = std::fs::metadata(r.clone.join("s.sh"))
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    assert_eq!(r.stats.modified, 1);
}

#[tokio::test]
async fn replays_binary_files() {
    let src = source();
    let changed: &[u8] = b"\x00\xfe\x00changed";
    let added: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00";
    write(src.path(), "b.bin", changed);
    write(src.path(), "img.png", added);
    git(src.path(), &["add", "img.png"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "b.bin"), changed);
    assert_eq!(read(&r.clone, "img.png"), added);
    assert_eq!(r.stats.modified, 2);
}

#[tokio::test]
async fn copies_untracked_files_into_new_nested_directories() {
    let src = source();
    write(src.path(), "n/e/u.txt", b"untracked");
    write(src.path(), "n/sp ace \u{fc}", b"12");
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "n/e/u.txt"), b"untracked");
    assert_eq!(read(&r.clone, "n/sp ace \u{fc}"), b"12");
    assert_eq!(r.stats.untracked, 2);
    assert_eq!(r.stats.modified, 0);
    assert_eq!(r.stats.untracked_bytes, 11);
    assert_eq!(r.stats.patch_bytes, 0);
    assert!(r.overlay.warnings().is_empty());
}

#[tokio::test]
async fn a_stop_takes_effect_between_two_copied_files() {
    let src = source();
    let files = ["u1", "u2", "u3", "u4"];
    for file in files {
        write(src.path(), file, b"untracked");
    }
    let repo = LocalRepo::open(src.path()).await.expect("open");
    let overlay = repo.snapshot_head().await.expect("snapshot");
    let (_holder, clone) = clone_of(src.path());
    let copied = || files.iter().filter(|f| clone.join(f).exists()).count();

    // No tracked change, so the first pause comes with the first file.
    let mut applying = Box::pin(overlay.apply(&clone));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    for expected in [1, 2] {
        assert!(applying.as_mut().poll(&mut context).is_pending());
        assert_eq!(copied(), expected, "one file, then a pause");
    }
    drop(applying);

    assert_eq!(copied(), 2, "nothing is copied after the stop");
}

#[cfg(unix)]
#[tokio::test]
async fn untracked_files_keep_their_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let src = source();
    write(src.path(), "tool", b"#!/bin/sh\n");
    let tool = src.path().join("tool");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o750)).expect("chmod");
    let r = replay(src.path()).await;
    let mode = std::fs::metadata(r.clone.join("tool"))
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o750);
}

#[tokio::test]
async fn ignored_files_are_left_out() {
    let src = source();
    write(src.path(), "debug.log", b"secret");
    write(src.path(), "sub/trace.log", b"secret");
    let r = replay(src.path()).await;
    assert!(r.overlay.is_empty());
    assert!(!r.clone.join("debug.log").exists());
    assert!(!r.clone.join("sub").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn untracked_symlinks_are_skipped_with_a_warning() {
    let src = source();
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "auth.json", b"token");
    std::os::unix::fs::symlink(
        outside.path().join("auth.json"),
        src.path().join("auth.json"),
    )
    .expect("symlink");
    let r = replay(src.path()).await;
    assert_eq!(
        r.overlay.warnings(),
        [OverlayWarning::Symlink(PathBuf::from("auth.json"))]
    );
    assert!(
        r.overlay.warnings()[0]
            .to_string()
            .starts_with("Skipped untracked symlink 'auth.json'")
    );
    assert!(std::fs::symlink_metadata(r.clone.join("auth.json")).is_err());
    assert!(r.overlay.is_empty());
}

#[tokio::test]
async fn untracked_nested_repositories_are_skipped_with_a_warning() {
    let src = source();
    let nested = src.path().join("vendor/lib");
    std::fs::create_dir_all(&nested).expect("mkdir");
    git(&nested, &["init", "--quiet"], DATE);
    write(&nested, "code.php", b"<?php");
    let r = replay(src.path()).await;
    assert_eq!(
        r.overlay.warnings(),
        [OverlayWarning::NestedRepository(PathBuf::from(
            "vendor/lib"
        ))]
    );
    assert!(!r.clone.join("vendor").exists());
}

/// git never lists special files, but one can replace a listed file before
/// it is classified.
#[cfg(unix)]
#[tokio::test]
async fn special_files_are_skipped_with_a_warning() {
    let dir = TempDir::new().expect("temp dir");
    let made = std::process::Command::new("mkfifo")
        .arg(dir.path().join("pipe"))
        .status()
        .expect("mkfifo must be runnable");
    assert!(made.success());
    assert_eq!(
        classify_untracked(dir.path(), b"pipe")
            .await
            .expect("classify"),
        Untracked::Skipped(OverlayWarning::SpecialFile(PathBuf::from("pipe")))
    );
}

#[tokio::test]
async fn classify_untracked_handles_files_gone_and_unsafe_paths() {
    let dir = TempDir::new().expect("temp dir");
    write(dir.path(), "a/f", b"x");
    assert_eq!(
        classify_untracked(dir.path(), b"a/f").await.expect("file"),
        Untracked::File(PathBuf::from("a/f"))
    );
    assert_eq!(
        classify_untracked(dir.path(), b"gone").await.expect("gone"),
        Untracked::Gone
    );
    assert_eq!(
        classify_untracked(dir.path(), b"a/.GIT/x")
            .await
            .expect("skip"),
        Untracked::Skipped(OverlayWarning::GitMetadata(PathBuf::from("a/.GIT/x")))
    );
    for unsafe_path in [&b"../x"[..], b"a/../../x", b"/etc/passwd"] {
        let err = classify_untracked(dir.path(), unsafe_path)
            .await
            .expect_err("unsafe");
        assert!(
            matches!(&err, Error::Git(msg) if msg.starts_with("git ls-files listed an unsafe path")),
            "{err:?}"
        );
    }
}

/// Display config that would break a porcelain `git diff` patch (no
/// prefixes, color codes, an external diff driver that fails) is set in the
/// repository's own config, which overrides any global config (the
/// snapshot inherits the test process's environment, so a per-test
/// `GIT_CONFIG_GLOBAL` cannot be injected safely).
#[tokio::test]
async fn display_config_cannot_break_the_patch() {
    let src = source();
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.relative", "true"),
        ("diff.renames", "copies"),
        ("diff.external", "false"),
        ("color.ui", "always"),
        ("color.diff", "always"),
        ("core.quotePath", "true"),
    ] {
        git(src.path(), &["config", key, value], DATE);
    }
    write(src.path(), "m", b"a\nB\n");
    git(src.path(), &["mv", "r", "\u{e9}t\u{e9} r"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "m"), b"a\nB\n");
    assert_eq!(read(&r.clone, "\u{e9}t\u{e9} r"), b"r1\nr2\nr3\nr4\n");
}

/// The [`Error::LocalRepo`] reason of a snapshot of `source`.
async fn snapshot_refusal(source: &Path) -> String {
    let repo = LocalRepo::open(source).await.expect("open");
    match repo.snapshot_head().await {
        Err(Error::LocalRepo { reason, .. }) => reason,
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_unstaged_typechange_to_an_absolute_link_is_refused() {
    let src = source();
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "id_rsa", b"key");
    std::fs::remove_file(src.path().join("m")).expect("rm");
    std::os::unix::fs::symlink(outside.path().join("id_rsa"), src.path().join("m"))
        .expect("symlink");
    let reason = snapshot_refusal(src.path()).await;
    assert_eq!(
        reason,
        "has uncommitted symlinks pointing outside it, into .git, at their own directory \
         or nowhere: 'm' (the build would package their targets' content); commit, remove \
         or replace them"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn staged_links_out_of_the_tree_or_into_git_are_refused() {
    let src = source();
    std::fs::create_dir(src.path().join("sub")).expect("mkdir");
    for (link, target) in [
        ("abs", "/etc/passwd"),
        ("sub/esc", "../../outside"),
        ("cfg", ".git/config"),
    ] {
        std::os::unix::fs::symlink(target, src.path().join(link)).expect("symlink");
    }
    git(src.path(), &["add", "abs", "sub/esc", "cfg"], DATE);
    let reason = snapshot_refusal(src.path()).await;
    assert!(
        reason.starts_with(
            "has uncommitted symlinks pointing outside it, into .git, at their own \
             directory or nowhere: 'abs', 'cfg', 'sub/esc' "
        ),
        "{reason}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn links_inside_the_tree_are_replayed() {
    let src = source();
    std::fs::create_dir(src.path().join("sub")).expect("mkdir");
    std::os::unix::fs::symlink("m", src.path().join("lnk")).expect("symlink");
    std::os::unix::fs::symlink("../m", src.path().join("sub/up")).expect("symlink");
    git(src.path(), &["add", "lnk", "sub/up"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(
        std::fs::read_link(r.clone.join("lnk")).expect("link"),
        Path::new("m")
    );
    assert_eq!(
        std::fs::read_link(r.clone.join("sub/up")).expect("link"),
        Path::new("../m")
    );
    assert_eq!(r.stats.modified, 2);
}

#[cfg(unix)]
#[tokio::test]
async fn a_typechange_counts_as_one_modified_path() {
    let src = source();
    std::fs::remove_file(src.path().join("m")).expect("rm");
    std::os::unix::fs::symlink("d", src.path().join("m")).expect("symlink");
    let r = replay(src.path()).await;
    assert_eq!(
        std::fs::read_link(r.clone.join("m")).expect("link"),
        Path::new("d")
    );
    assert_eq!(r.stats.modified, 1);
}

#[tokio::test]
async fn a_changed_submodule_is_left_out_with_a_warning() {
    let src = source();
    let sm = src.path().join("sm");
    std::fs::create_dir(&sm).expect("mkdir");
    git(&sm, &["init", "--quiet"], DATE);
    git(&sm, &["commit", "-q", "--allow-empty", "-m", "s1"], DATE);
    git(src.path(), &["add", "sm"], DATE);
    git(src.path(), &["commit", "-qm", "c2"], DATE);
    git(&sm, &["commit", "-q", "--allow-empty", "-m", "s2"], DATE);
    write(src.path(), "m", b"a\nB\n");
    let r = replay(src.path()).await;
    assert_eq!(
        r.overlay.warnings(),
        [OverlayWarning::Submodule(PathBuf::from("sm"))]
    );
    assert_eq!(read(&r.clone, "m"), b"a\nB\n");
    assert_eq!(r.stats.modified, 1, "the submodule is not counted");
}

#[test]
fn content_git_drops_inherited_diff_and_pathspec_settings() {
    let cmd = tracked::content_git(Path::new("."));
    for var in [
        "GIT_DIFF_OPTS",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        let removed = cmd
            .as_std()
            .get_envs()
            .any(|(key, value)| key == var && value.is_none());
        assert!(removed, "{var} is kept");
    }
    let kept = |var: &str, value: &str| {
        cmd.as_std()
            .get_envs()
            .any(|(k, v)| k == var && v == Some(std::ffi::OsStr::new(value)))
    };
    assert!(kept("GIT_OPTIONAL_LOCKS", "0"));
    assert!(kept("GIT_NO_LAZY_FETCH", "1"));
    assert!(kept("LC_ALL", "C"));
}

/// `secret` next to the work tree, and the outside directory holding both.
fn source_beside_a_secret() -> (TempDir, PathBuf) {
    let parent = TempDir::new().expect("temp dir");
    let root = parent.path().join("repo");
    std::fs::create_dir(&root).expect("mkdir");
    write(parent.path(), "secret", b"key");
    git(&root, &["init", "--quiet"], DATE);
    git(&root, &["config", "core.autocrlf", "false"], DATE);
    write(&root, "m", b"m\n");
    git(&root, &["add", "m"], DATE);
    git(&root, &["commit", "-qm", "c1"], DATE);
    (parent, root)
}

#[cfg(unix)]
#[tokio::test]
async fn a_chain_of_links_escaping_through_a_dot_link_is_refused() {
    let (_parent, root) = source_beside_a_secret();
    std::os::unix::fs::symlink(".", root.join("d")).expect("symlink");
    std::os::unix::fs::symlink("d/../secret", root.join("x")).expect("symlink");
    git(&root, &["add", "d", "x"], DATE);
    let reason = snapshot_refusal(&root).await;
    assert!(reason.contains(" nowhere: 'd', 'x' "), "{reason}");
}

/// `d -> .` is refused itself when uncommitted (it points at the root);
/// committed, only the physical resolution of `x` catches the chain.
#[cfg(unix)]
#[tokio::test]
async fn a_link_escaping_through_a_committed_dot_link_is_refused() {
    let (_parent, root) = source_beside_a_secret();
    std::os::unix::fs::symlink(".", root.join("d")).expect("symlink");
    git(&root, &["add", "d"], DATE);
    git(&root, &["commit", "-qm", "c2"], DATE);
    std::os::unix::fs::symlink("d/../secret", root.join("x")).expect("symlink");
    git(&root, &["add", "x"], DATE);
    let reason = snapshot_refusal(&root).await;
    assert!(reason.contains(" nowhere: 'x' "), "{reason}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_deep_chain_escaping_the_tree_is_refused() {
    let (_parent, root) = source_beside_a_secret();
    std::os::unix::fs::symlink(".", root.join("d")).expect("symlink");
    std::os::unix::fs::symlink("d/d/d/d/../../../../secret", root.join("x")).expect("symlink");
    git(&root, &["add", "d", "x"], DATE);
    let reason = snapshot_refusal(&root).await;
    assert!(reason.contains(" nowhere: 'd', 'x' "), "{reason}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_dangling_link_is_refused() {
    let src = source();
    std::os::unix::fs::symlink("missing", src.path().join("dangling")).expect("symlink");
    git(src.path(), &["add", "dangling"], DATE);
    let reason = snapshot_refusal(src.path()).await;
    assert!(reason.contains(" nowhere: 'dangling' "), "{reason}");
}

/// Zipping a link to its own directory or an ancestor would recurse.
#[cfg(unix)]
#[tokio::test]
async fn links_to_their_own_directory_or_an_ancestor_are_refused() {
    let src = source();
    std::fs::create_dir_all(src.path().join("sub/deep")).expect("mkdir");
    for (link, target) in [
        ("here", "."),
        ("sub/up", ".."),
        ("sub/deep/parent", ".."),
        ("sub/self", "."),
    ] {
        std::os::unix::fs::symlink(target, src.path().join(link)).expect("symlink");
    }
    git(
        src.path(),
        &["add", "here", "sub/up", "sub/deep/parent", "sub/self"],
        DATE,
    );
    let reason = snapshot_refusal(src.path()).await;
    assert!(
        reason.contains(" nowhere: 'here', 'sub/deep/parent', 'sub/self', 'sub/up' "),
        "{reason}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_to_a_sibling_directory_is_replayed() {
    let src = source();
    std::fs::create_dir_all(src.path().join("a/b")).expect("mkdir");
    write(src.path(), "a/b/f", b"x");
    git(src.path(), &["add", "a/b/f"], DATE);
    git(src.path(), &["commit", "-qm", "c2"], DATE);
    std::os::unix::fs::symlink("a/b", src.path().join("lib")).expect("symlink");
    git(src.path(), &["add", "lib"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "lib/f"), b"x");
}

/// A link checked by the snapshot but retargeted before the patch was
/// written (reproduced by rewriting the overlay's patch from the retargeted
/// source) is caught in the clone after applying.
#[cfg(unix)]
#[tokio::test]
async fn a_link_retargeted_after_its_check_is_refused_after_applying() {
    let src = source();
    std::os::unix::fs::symlink("m", src.path().join("x")).expect("symlink");
    git(src.path(), &["add", "x"], DATE);
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "secret", b"key");
    std::fs::remove_file(src.path().join("x")).expect("rm");
    std::os::unix::fs::symlink(outside.path().join("secret"), src.path().join("x"))
        .expect("symlink");
    let patch = crate::git::command()
        .args(tracked::diff_index_args("HEAD"))
        .current_dir(src.path())
        .output()
        .expect("git must be runnable in tests");
    assert!(patch.status.success());
    std::fs::write(&overlay.patch.path, &patch.stdout).expect("rewrite patch");
    let (_holder, clone) = clone_of(src.path());
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert_eq!(
            reason,
            "has symlinks that resolve outside it, into .git, at their own directory or \
             nowhere: 'x'; --uncommitted builds refuse such links, committed ones included: \
             remove or replace them"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

/// `source()` with a committed link `l -> m`.
#[cfg(unix)]
fn source_with_committed_link() -> TempDir {
    let src = source();
    std::os::unix::fs::symlink("m", src.path().join("l")).expect("symlink");
    git(src.path(), &["add", "l"], DATE);
    git(src.path(), &["commit", "-qm", "link"], DATE);
    src
}

/// Points `root/link` at `target` (replacing it).
#[cfg(unix)]
fn retarget(root: &Path, link: &str, target: &Path) {
    std::fs::remove_file(root.join(link)).expect("rm");
    std::os::unix::fs::symlink(target, root.join(link)).expect("symlink");
}

#[cfg(unix)]
#[tokio::test]
async fn a_committed_link_retargeted_outside_is_refused() {
    let src = source_with_committed_link();
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "secret", b"key");
    retarget(src.path(), "l", &outside.path().join("secret"));
    let reason = snapshot_refusal(src.path()).await;
    assert!(reason.contains(" nowhere: 'l' "), "{reason}");
}

/// A committed link unchanged at snapshot time and retargeted before the
/// patch is written (the patch then has only an `index …  120000` line,
/// no mode line) is caught in the clone after applying.
#[cfg(unix)]
#[tokio::test]
async fn a_committed_link_retargeted_after_the_snapshot_is_refused_after_applying() {
    let src = source_with_committed_link();
    write(src.path(), "m", b"edited\n");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "secret", b"key");
    retarget(src.path(), "l", &outside.path().join("secret"));
    let patch = crate::git::command()
        .args(tracked::diff_index_args("HEAD"))
        .current_dir(src.path())
        .output()
        .expect("git must be runnable in tests");
    assert!(patch.status.success());
    let text = String::from_utf8_lossy(&patch.stdout);
    assert!(
        text.contains(" 120000\n") && !text.contains("new mode 120000"),
        "{text}"
    );
    std::fs::write(&overlay.patch.path, &patch.stdout).expect("rewrite patch");
    let (_holder, clone) = clone_of(src.path());
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert!(
            reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'l';"),
            "{reason}"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_untracked_file_under_a_parent_swapped_for_a_link_is_refused() {
    let src = source();
    write(src.path(), "dir/u", b"x");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "u", b"secret");
    std::fs::remove_dir_all(src.path().join("dir")).expect("rm");
    std::os::unix::fs::symlink(outside.path(), src.path().join("dir")).expect("symlink");
    let (_holder, clone) = clone_of(src.path());
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert_eq!(
            reason,
            "changed during the build: 'dir/u' is no longer a regular file"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
    assert!(!clone.join("dir/u").exists());
}

/// The final check runs after the untracked copies, so a staged link may
/// point at an untracked file or directory.
#[cfg(unix)]
#[tokio::test]
async fn staged_links_to_untracked_targets_are_replayed() {
    let src = source();
    write(src.path(), "target.txt", b"t");
    write(src.path(), "ud/f", b"f");
    std::os::unix::fs::symlink("target.txt", src.path().join("link")).expect("symlink");
    std::os::unix::fs::symlink("ud/", src.path().join("dl")).expect("symlink");
    git(src.path(), &["add", "link", "dl"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "link"), b"t");
    assert_eq!(read(&r.clone, "dl/f"), b"f");
}

/// A tampered patch with a plain text hunk (no `index`/mode line)
/// retargeting a committed link is caught in the clone, whatever the
/// patch looks like.
#[cfg(unix)]
#[tokio::test]
async fn a_plain_hunk_retargeting_a_committed_link_is_refused_after_applying() {
    let src = source_with_committed_link();
    write(src.path(), "m", b"edited\n");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "secret", b"key");
    let target = outside.path().join("secret");
    let patch = format!(
        "diff --git a/l b/l\n--- a/l\n+++ b/l\n@@ -1 +1 @@\n-m\n\\ No newline at end of file\n\
         +{}\n\\ No newline at end of file\n",
        target.display()
    );
    std::fs::write(&overlay.patch.path, patch).expect("rewrite patch");
    let (_holder, clone) = clone_of(src.path());
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert!(
            reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'l';"),
            "{reason}"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
    assert_eq!(std::fs::read_link(clone.join("l")).expect("link"), target);
}

/// Committed links are checked too: one resolving outside refuses an
/// `--uncommitted` build, even unchanged.
#[cfg(unix)]
#[tokio::test]
async fn an_unchanged_committed_escaping_link_is_refused() {
    let src = source();
    std::os::unix::fs::symlink("/etc/hostname", src.path().join("abs")).expect("symlink");
    git(src.path(), &["add", "abs"], DATE);
    git(src.path(), &["commit", "-qm", "abs link"], DATE);
    write(src.path(), "m", b"edited\n");
    let reason = apply_refusal(src.path()).await;
    assert_eq!(
        reason,
        "has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'abs'; --uncommitted builds refuse such links, committed ones included: \
         remove or replace them"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_unchanged_committed_link_inside_the_tree_is_applied() {
    let src = source_with_committed_link();
    write(src.path(), "m", b"edited\n");
    let r = replay(src.path()).await;
    assert_eq!(
        std::fs::read_link(r.clone.join("l")).expect("link"),
        Path::new("m")
    );
    assert_eq!(read(&r.clone, "l"), b"edited\n");
}

/// Snapshots `source`, applies it to a fresh clone, and returns the
/// [`Error::LocalRepo`] reason of the apply.
#[cfg(unix)]
async fn apply_refusal(source: &Path) -> String {
    let overlay = LocalRepo::open(source)
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let (_holder, clone) = clone_of(source);
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => reason,
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

/// A committed dangling link that an untracked directory makes resolve
/// outside the tree.
#[cfg(unix)]
#[tokio::test]
async fn a_committed_dangling_link_completed_by_an_untracked_dir_is_refused() {
    let src = source();
    let ups = "../".repeat(30);
    std::os::unix::fs::symlink(format!("ud/../{ups}etc/hostname"), src.path().join("l"))
        .expect("symlink");
    git(src.path(), &["add", "l"], DATE);
    git(src.path(), &["commit", "-qm", "dangling"], DATE);
    write(src.path(), "ud/keep", b"k");
    let reason = apply_refusal(src.path()).await;
    assert!(reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'l';"), "{reason}");
}

/// A committed file turned into a directory completes a committed link's
/// path out of the tree.
#[cfg(unix)]
#[tokio::test]
async fn a_committed_file_turned_into_a_directory_is_refused() {
    let src = source();
    let ups = "../".repeat(30);
    write(src.path(), "f", b"file");
    std::os::unix::fs::symlink(format!("f/../{ups}etc/hostname"), src.path().join("l"))
        .expect("symlink");
    git(src.path(), &["add", "f", "l"], DATE);
    git(src.path(), &["commit", "-qm", "file and link"], DATE);
    git(src.path(), &["rm", "-q", "f"], DATE);
    write(src.path(), "f/inner", b"now a dir");
    git(src.path(), &["add", "f/inner"], DATE);
    let reason = apply_refusal(src.path()).await;
    assert!(reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'l';"), "{reason}");
}

/// A committed link replaced by a real directory changes how another
/// committed link resolves.
#[cfg(unix)]
#[tokio::test]
async fn a_committed_link_replaced_by_a_directory_is_refused() {
    let src = source();
    write(src.path(), "x/y", b"y");
    std::os::unix::fs::symlink("x/y", src.path().join("b")).expect("symlink");
    std::os::unix::fs::symlink("b/../../SECRET", src.path().join("l")).expect("symlink");
    git(src.path(), &["add", "x", "b", "l"], DATE);
    git(src.path(), &["commit", "-qm", "links"], DATE);
    git(src.path(), &["rm", "-q", "b"], DATE);
    write(src.path(), "b/inner", b"dir");
    git(src.path(), &["add", "b/inner"], DATE);
    let reason = apply_refusal(src.path()).await;
    assert!(reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'l';"), "{reason}");
}

/// Assume-unchanged bits in the clone's index (what a global
/// `core.ignoreStat=true` sets at checkout) don't hide a retargeted
/// committed link: the clone check uses no index data.
#[cfg(unix)]
#[tokio::test]
async fn assume_unchanged_bits_in_the_clone_do_not_hide_a_retargeted_link() {
    let src = source_with_committed_link();
    write(src.path(), "m", b"edited\n");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let outside = TempDir::new().expect("temp dir");
    write(outside.path(), "secret", b"key");
    retarget(src.path(), "l", &outside.path().join("secret"));
    let patch = crate::git::command()
        .args(tracked::diff_index_args("HEAD"))
        .current_dir(src.path())
        .output()
        .expect("git must be runnable in tests");
    std::fs::write(&overlay.patch.path, &patch.stdout).expect("rewrite patch");
    let (_holder, clone) = clone_of(src.path());
    git(
        &clone,
        &["update-index", "--assume-unchanged", "l", "m"],
        DATE,
    );
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert!(
            reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'l';"),
            "{reason}"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

/// A staged directory-to-link replacement can send an unchanged committed
/// link out of the tree (every link is checked).
#[cfg(unix)]
#[tokio::test]
async fn a_new_link_redirecting_a_committed_one_out_of_the_tree_is_refused() {
    let src = source();
    write(src.path(), "other/f", b"o");
    write(src.path(), "sub/d/f", b"d");
    std::os::unix::fs::symlink("d/../../m", src.path().join("sub/l")).expect("symlink");
    git(src.path(), &["add", "other", "sub"], DATE);
    git(src.path(), &["commit", "-qm", "layout"], DATE);
    git(src.path(), &["rm", "-r", "-q", "sub/d"], DATE);
    std::os::unix::fs::symlink("../other", src.path().join("sub/d")).expect("symlink");
    git(src.path(), &["add", "sub/d"], DATE);
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot: sub/d itself is safe");
    let (_holder, clone) = clone_of(src.path());
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert!(
            reason.starts_with("has symlinks that resolve outside it, into .git, at their own directory or nowhere: 'sub/l';"),
            "{reason}"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

#[tokio::test]
async fn files_hidden_from_git_are_reported() {
    let src = source();
    git(
        src.path(),
        &["update-index", "--assume-unchanged", "m"],
        DATE,
    );
    git(src.path(), &["update-index", "--skip-worktree", "d"], DATE);
    write(src.path(), "m", b"hidden edit\n");
    let r = replay(src.path()).await;
    assert_eq!(
        r.overlay.warnings(),
        [OverlayWarning::HiddenFromGit(vec![
            PathBuf::from("d"),
            PathBuf::from("m")
        ])]
    );
    assert_eq!(
        read(&r.clone, "m"),
        b"a\nb\n",
        "the hidden edit is not built"
    );
}

/// An untracked file swapped for a symlink (or a FIFO) after the snapshot
/// is refused, never followed (or blocked on).
#[cfg(unix)]
#[tokio::test]
async fn an_untracked_file_swapped_after_the_snapshot_is_refused() {
    for swap in ["symlink", "fifo"] {
        let src = source();
        write(src.path(), "u", b"x");
        let overlay = LocalRepo::open(src.path())
            .await
            .expect("open")
            .snapshot_head()
            .await
            .expect("snapshot");
        let u = src.path().join("u");
        std::fs::remove_file(&u).expect("rm");
        if swap == "symlink" {
            std::os::unix::fs::symlink("/etc/hostname", &u).expect("symlink");
        } else {
            let made = std::process::Command::new("mkfifo")
                .arg(&u)
                .status()
                .expect("mkfifo must be runnable");
            assert!(made.success());
        }
        let (_holder, clone) = clone_of(src.path());
        match overlay.apply(&clone).await {
            Err(Error::LocalRepo { reason, .. }) => assert_eq!(
                reason, "changed during the build: 'u' is no longer a regular file",
                "{swap}"
            ),
            other => panic!("{swap}: expected Error::LocalRepo, got {other:?}"),
        }
        assert!(!clone.join("u").exists(), "{swap}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_patch_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let src = source();
    write(src.path(), "m", b"secret edit\n");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let file = &overlay.patch.path;
    let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode(file), 0o600);
    assert_eq!(mode(file.parent().expect("dir")), 0o700);
    let dir = file.parent().expect("dir").to_path_buf();
    drop(overlay);
    assert!(!dir.exists(), "dropping the overlay removes the patch");
}

/// Why [`tracked::content_git`] drops `GIT_DIFF_OPTS`: with `-u0` on the
/// command, the patch has no context and `git apply` refuses it.
#[tokio::test]
async fn git_diff_opts_u0_would_break_the_patch() {
    let src = source();
    write(src.path(), "r", b"r1\nX\nr3\nr4\n");
    let out = crate::git::command()
        .env("GIT_DIFF_OPTS", "-u0")
        .args(tracked::diff_index_args("HEAD"))
        .current_dir(src.path())
        .output()
        .expect("git must be runnable in tests");
    assert!(out.status.success());
    let (holder, clone) = clone_of(src.path());
    let patch = holder.path().join("u0.patch");
    std::fs::write(&patch, &out.stdout).expect("write patch");
    let applied = crate::git::command()
        .arg("apply")
        .arg(&patch)
        .current_dir(&clone)
        .output()
        .expect("git must be runnable in tests");
    assert!(!applied.status.success(), "a -u0 patch applied");
    // The overlay's own patch applies.
    let r = replay(src.path()).await;
    assert_eq!(read(&r.clone, "r"), b"r1\nX\nr3\nr4\n");
}

#[tokio::test]
async fn a_clean_tree_gives_an_empty_overlay() {
    let src = source();
    let r = replay(src.path()).await;
    assert!(r.overlay.is_empty());
    assert!(r.overlay.warnings().is_empty());
    assert_eq!(r.stats, OverlayStats::default());
    assert_eq!(status(&r.clone), "");
}

/// Sets `path`'s mtime an hour ahead: its stat data no longer matches the
/// index although its content does (what `touch` does, minus racy-git
/// timing).
fn touch(path: &Path) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open");
    file.set_modified(SystemTime::now() + Duration::from_secs(3600))
        .expect("set mtime");
}

#[tokio::test]
async fn a_stat_only_change_is_not_a_modification() {
    let src = source();
    touch(&src.path().join("m"));
    let r = replay(src.path()).await;
    assert!(r.overlay.is_empty());
}

/// The index's bytes and mtime, the names in `.git`, and the status.
fn observe(repo: &Path) -> (Vec<u8>, SystemTime, Vec<std::ffi::OsString>, String) {
    let index = repo.join(".git/index");
    let mut names: Vec<_> = std::fs::read_dir(repo.join(".git"))
        .expect("read .git")
        .map(|e| e.expect("entry").file_name())
        .collect();
    names.sort();
    (
        std::fs::read(&index).expect("index"),
        std::fs::metadata(&index)
            .and_then(|m| m.modified())
            .expect("mtime"),
        names,
        status(repo),
    )
}

#[tokio::test]
async fn snapshot_never_writes_to_the_source_repository() {
    let src = source();
    write(src.path(), "m", b"edited\n");
    write(src.path(), "d", b"staged\n");
    git(src.path(), &["add", "d"], DATE);
    write(src.path(), "new/file", b"untracked");
    // The case a porcelain `git diff` would rewrite the index for.
    touch(&src.path().join("r"));
    let before = observe(src.path());
    let repo = LocalRepo::open(src.path()).await.expect("open");
    let overlay = repo.snapshot_head().await.expect("snapshot");
    assert!(!overlay.is_empty());
    assert_eq!(observe(src.path()), before);
}

#[tokio::test]
async fn a_patch_that_does_not_apply_is_an_error() {
    let src = source();
    write(src.path(), "m", b"a\nB\n");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    let (_holder, clone) = clone_of(src.path());
    write(&clone, "m", b"diverged\n");
    let err = overlay.apply(&clone).await.expect_err("diverged clone");
    assert!(
        matches!(&err, Error::Git(msg) if msg.starts_with("git apply failed: ")),
        "{err:?}"
    );
}

#[tokio::test]
async fn an_untracked_file_gone_before_apply_is_an_error() {
    let src = source();
    write(src.path(), "u", b"x");
    let overlay = LocalRepo::open(src.path())
        .await
        .expect("open")
        .snapshot_head()
        .await
        .expect("snapshot");
    std::fs::remove_file(src.path().join("u")).expect("rm");
    let (_holder, clone) = clone_of(src.path());
    match overlay.apply(&clone).await {
        Err(Error::LocalRepo { reason, .. }) => assert_eq!(
            reason,
            "changed during the build: 'u' is no longer a regular file"
        ),
        other => panic!("expected Error::LocalRepo, got {other:?}"),
    }
}

#[tokio::test]
async fn a_base_missing_from_the_repository_is_an_error() {
    let src = source();
    let repo = LocalRepo::open(src.path()).await.expect("open");
    let err = repo
        .snapshot(&"0".repeat(40))
        .await
        .expect_err("no such commit");
    assert!(
        matches!(&err, Error::Git(msg) if msg.starts_with("git diff-index failed: ")),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_base_that_is_not_a_full_sha_is_refused_before_git_runs() {
    let src = source();
    let repo = LocalRepo::open(src.path()).await.expect("open");
    let head = crate::git::testutil::git_stdout(src.path(), &["rev-parse", "HEAD"]);
    for base in ["HEAD", &head[..10], "--output=/tmp/x", "", "main\u{1b}"] {
        let err = repo.snapshot(base).await.expect_err("not a full SHA");
        assert!(
            matches!(&err, Error::Git(msg)
                if msg.starts_with("an uncommitted snapshot needs a full commit SHA")
                    && !msg.contains('\u{1b}')),
            "{base:?}: {err:?}"
        );
    }
}

#[tokio::test]
async fn the_patch_is_taken_against_the_base_even_after_head_moved() {
    // HEAD moves after the build checked it: the patch is still relative to
    // the commit being built, so applied to a clone of that commit it gives
    // the work tree as it is now, not a mix of two commits. Both passes use
    // the base: the moved-to commit adds a submodule, a change only a raw
    // pass against the base sees (and must leave out with a warning).
    let src = source();
    let base = crate::git::testutil::git_stdout(src.path(), &["rev-parse", "HEAD"]);
    let sm = src.path().join("sm");
    std::fs::create_dir(&sm).expect("mkdir");
    git(&sm, &["init", "--quiet"], DATE);
    git(&sm, &["commit", "-q", "--allow-empty", "-m", "s1"], DATE);
    write(src.path(), "m", b"committed later\n");
    git(src.path(), &["add", "m", "sm"], DATE);
    git(src.path(), &["commit", "-qm", "c2"], DATE);
    write(src.path(), "d", b"uncommitted\n");
    let repo = LocalRepo::open(src.path()).await.expect("open");

    let overlay = repo.snapshot(&base).await.expect("snapshot");

    let (_holder, clone) = clone_of(src.path());
    git(&clone, &["checkout", "-q", "--detach", &base], DATE);
    let stats = overlay.apply(&clone).await.expect("apply");
    // Raw pass against the name `HEAD`: the submodule unseen, no warning.
    assert_eq!(
        overlay.warnings(),
        [OverlayWarning::Submodule(PathBuf::from("sm"))]
    );
    // Patch against the name `HEAD`: `m` unchanged here (modified 1).
    assert_eq!(stats.modified, 2, "m and d; the submodule is not counted");
    assert_eq!(read(&clone, "m"), b"committed later\n");
    assert_eq!(read(&clone, "d"), b"uncommitted\n");
}

#[cfg(unix)]
#[tokio::test]
async fn destination_through_a_symlinked_directory_is_refused() {
    let clone = TempDir::new().expect("temp dir");
    let outside = TempDir::new().expect("temp dir");
    std::os::unix::fs::symlink(outside.path(), clone.path().join("out")).expect("symlink");
    let err =
        prepare_destination(clone.path(), &clone.path().join("out/f")).expect_err("leads outside");
    assert!(
        matches!(&err, Error::Build(msg) if msg.contains("leads outside")),
        "{err:?}"
    );
}

#[tokio::test]
async fn destination_inside_the_clone_git_directory_is_refused() {
    let clone = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(clone.path().join(".git/hooks")).expect("mkdir");
    let err = prepare_destination(clone.path(), &clone.path().join(".git/hooks/pre-commit"))
        .expect_err("inside .git");
    assert!(
        matches!(&err, Error::Build(msg) if msg.contains("leads outside it or into .git")),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_missing_destination_under_git_is_refused_before_creating_it() {
    let clone = TempDir::new().expect("temp dir");
    std::fs::create_dir(clone.path().join(".git")).expect("mkdir");
    let err = prepare_destination(clone.path(), &clone.path().join(".git/new/dir/x"))
        .expect_err("inside .git");
    assert!(matches!(&err, Error::Build(_)), "{err:?}");
    assert!(!clone.path().join(".git/new").exists(), "nothing created");
}

#[tokio::test]
async fn destination_that_is_a_directory_is_refused() {
    let clone = TempDir::new().expect("temp dir");
    std::fs::create_dir(clone.path().join("d")).expect("mkdir");
    let err = prepare_destination(clone.path(), &clone.path().join("d")).expect_err("a directory");
    assert!(
        matches!(&err, Error::Build(msg) if msg.contains("is not a file")),
        "{err:?}"
    );
}

#[tokio::test]
async fn destination_that_is_a_file_or_absent_is_accepted() {
    let clone = TempDir::new().expect("temp dir");
    write(clone.path(), "f", b"x");
    prepare_destination(clone.path(), &clone.path().join("f")).expect("existing file");
    prepare_destination(clone.path(), &clone.path().join("a/b/new")).expect("new file");
    assert!(clone.path().join("a/b").is_dir());
}

#[test]
fn safe_relative_accepts_plain_relative_paths() {
    for path in [
        "f",
        "a/b/c.txt",
        "nested/",
        "sp ace/\u{fc}",
        ".gitignore",
        "a/.github/x",
        "..a",
        "a..",
    ] {
        assert_eq!(
            safe_relative(Path::new(path)),
            Some(Path::new(path)),
            "{path}"
        );
    }
}

#[test]
fn safe_relative_rejects_escapes_and_git_metadata() {
    for path in [
        "",
        ".",
        "./a",
        "..",
        "../x",
        "a/../b",
        "a/..",
        "/etc/passwd",
        ".git",
        ".git/config",
        ".GIT/hooks/pre-commit",
        "sub/.git/config",
        "sub/.Git",
    ] {
        assert_eq!(safe_relative(Path::new(path)), None, "{path}");
    }
}

#[cfg(windows)]
#[test]
fn safe_relative_rejects_windows_roots_and_prefixes() {
    for path in [
        r"C:\x",
        r"C:x",
        r"\x",
        r"\\server\share\x",
        r"a\..\b",
        r".git\config",
    ] {
        assert_eq!(safe_relative(Path::new(path)), None, "{path}");
    }
}

#[test]
fn nul_separated_skips_empty_entries() {
    let entries: Vec<&[u8]> = nul_separated(b"a\0b c\0\0nested/\0").collect();
    assert_eq!(entries, [&b"a"[..], b"b c", b"nested/"]);
    assert_eq!(nul_separated(b"").count(), 0);
}

#[test]
fn large_overlays_are_flagged_above_the_limits() {
    let stats = |untracked, untracked_bytes| OverlayStats {
        modified: 0,
        patch_bytes: 0,
        untracked,
        untracked_bytes,
    };
    assert!(!stats(LARGE_UNTRACKED_FILES, LARGE_UNTRACKED_BYTES).is_large());
    assert!(stats(LARGE_UNTRACKED_FILES + 1, 0).is_large());
    assert!(stats(0, LARGE_UNTRACKED_BYTES + 1).is_large());
    let huge_patch = OverlayStats {
        patch_bytes: u64::MAX,
        ..stats(0, 0)
    };
    assert!(
        !huge_patch.is_large(),
        "tracked changes are not a .gitignore matter"
    );
}

#[test]
fn summary_reports_counts_and_size() {
    let small = OverlayStats {
        modified: 2,
        patch_bytes: 2_500_000,
        untracked: 1,
        untracked_bytes: 150_000,
    };
    assert_eq!(
        small.summary(),
        "Building with uncommitted changes: 2 modified (2.5 MB patch), 1 untracked file \
         (0.1 MB); this build is not reproducible and is not cached"
    );
    let large = OverlayStats {
        modified: 0,
        patch_bytes: 0,
        untracked: 6_000,
        untracked_bytes: 1_500_000,
    };
    assert_eq!(
        large.summary(),
        "Building with uncommitted changes: 0 modified (0.0 MB patch), 6000 untracked \
         files (1.5 MB); this build is not reproducible and is not cached; check your \
         .gitignore"
    );
}

#[test]
fn warnings_name_the_path_with_control_characters_escaped() {
    let many: Vec<PathBuf> = (1..=7).map(|i| PathBuf::from(format!("f{i}"))).collect();
    assert_eq!(
        OverlayWarning::HiddenFromGit(many).to_string(),
        "7 tracked file(s) are marked assume-unchanged or skip-worktree, so any changes \
         to them are not included: 'f1', 'f2', 'f3', 'f4', 'f5' and 2 more"
    );
    assert_eq!(
        OverlayWarning::HiddenFromGit(vec![PathBuf::from("a\u{1b}b")]).to_string(),
        "1 tracked file(s) are marked assume-unchanged or skip-worktree, so any changes \
         to them are not included: 'a\\u{1b}b'"
    );
    assert_eq!(
        OverlayWarning::HiddenFromGit(vec![PathBuf::from("m")]).to_string(),
        "1 tracked file(s) are marked assume-unchanged or skip-worktree, so any changes \
         to them are not included: 'm'"
    );
    let cases = [
        (
            OverlayWarning::Submodule(PathBuf::from("lib/sm")),
            "Skipped changed submodule 'lib/sm' (built at its committed state)",
        ),
        (
            OverlayWarning::GitMetadata(PathBuf::from("a/.GIT/x")),
            "Skipped untracked path 'a/.GIT/x' (it is inside a .git directory)",
        ),
        (
            OverlayWarning::Symlink(PathBuf::from("a\u{1b}b")),
            "Skipped untracked symlink 'a\\u{1b}b' (the zip would hold its target's content)",
        ),
        (
            OverlayWarning::NestedRepository(PathBuf::from("vendor/lib")),
            "Skipped untracked nested git repository 'vendor/lib' (its files are not included)",
        ),
        (
            OverlayWarning::SpecialFile(PathBuf::from("pipe")),
            "Skipped untracked 'pipe' (not a regular file)",
        ),
        (
            OverlayWarning::LicensedZip(PathBuf::from("o/a\u{1b}-licensed-b.zip")),
            "Skipped 'o/a\\u{1b}-licensed-b.zip' (its name says that it holds a license key, \
             which must not end up in a build)",
        ),
        (
            OverlayWarning::LicensedZipChange(PathBuf::from("a\n-licensed-b.zip")),
            "Built 'a\\u{a}-licensed-b.zip' as committed, without any change to it (its name \
             says that it holds a license key, which must not end up in a build)",
        ),
        (
            OverlayWarning::InvalidPath("x\u{fffd}".into()),
            "Skipped untracked path 'x\u{fffd}' (not valid UTF-8)",
        ),
    ];
    for (warning, text) in cases {
        assert_eq!(warning.to_string(), text);
    }
}

#[cfg(unix)]
#[test]
fn entry_path_keeps_non_utf8_bytes_on_unix() {
    use std::os::unix::ffi::OsStrExt;
    let path = entry_path(b"bad\xff").expect("any bytes");
    assert_eq!(path.as_os_str().as_bytes(), b"bad\xff");
}

#[cfg(not(unix))]
#[test]
fn entry_path_rejects_non_utf8_elsewhere() {
    assert_eq!(entry_path(b"bad\xff"), None);
    assert_eq!(entry_path(b"a/b"), Some(PathBuf::from("a/b")));
}

#[test]
fn parse_hidden_keeps_assume_unchanged_and_skip_worktree_paths() {
    let out = b"H m\0h a\0S s p\0M x\0c y\0";
    assert_eq!(
        parse_hidden(out),
        Some(vec![
            PathBuf::from("a"),
            PathBuf::from("s p"),
            PathBuf::from("y")
        ])
    );
    assert_eq!(parse_hidden(b""), Some(Vec::new()));
    assert_eq!(parse_hidden(b"Hm\0"), None);
}

/// A `core.fsmonitor` hook in the user's config never runs: opening,
/// resolving and snapshotting all disable it. (The `commit:` lookup's
/// plumbing never calls the hook, so its line guards nothing by itself;
/// `commit_lookups_are_built_like_every_source_command` in `resolve.rs`
/// checks its routing.)
#[cfg(unix)]
#[tokio::test]
async fn the_users_fsmonitor_hook_never_runs() {
    let src = source();
    let hooks = TempDir::new().expect("temp dir");
    let marker = hooks.path().join("ran");
    let script = hooks.path().join("fsmonitor.sh");
    let body = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
    std::fs::write(&script, body).expect("write hook");
    // Run through `sh` (git runs the hook with a shell): executing a file
    // just written can fail with ETXTBSY on Linux.
    let hook = format!("sh '{}'", script.display());
    git(src.path(), &["config", "core.fsmonitor", &hook], DATE);
    write(src.path(), "m", b"changed\n");
    write(src.path(), "new", b"untracked\n");

    let repo = LocalRepo::open(src.path()).await.expect("open");
    repo.resolve("HEAD").await.expect("resolve");
    let head = crate::git::testutil::git_stdout(src.path(), &["rev-parse", "HEAD"]);
    repo.resolve(&format!("commit:{}", &head[..10]))
        .await
        .expect("resolve commit:");
    repo.snapshot_head().await.expect("snapshot");
    assert!(!marker.exists(), "the fsmonitor hook ran");

    // The fixture is live: plain git runs the hook.
    let out = crate::git::command()
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["diff-index", "--raw", "HEAD"])
        .current_dir(src.path())
        .output()
        .expect("git");
    assert!(out.status.success());
    assert!(marker.exists(), "control: git without the override runs it");
}

/// Content no build may hold: a stand-in for a zip with a key.
const LICENSED: &[u8] = b"PK fakekey1";

/// The [`OverlayWarning::LicensedZip`]s of `paths`.
fn licensed_zips(paths: &[&str]) -> Vec<OverlayWarning> {
    let warning = |path: &&str| OverlayWarning::LicensedZip(PathBuf::from(path));
    paths.iter().map(warning).collect()
}

/// Fails when a file under `root`, `.git` aside, holds [`LICENSED`].
fn assert_no_licensed_content(root: &Path) {
    let entries = walkdir::WalkDir::new(root).into_iter();
    for entry in entries.filter_entry(|e| e.file_name() != ".git") {
        let entry = entry.expect("walk");
        if entry.file_type().is_file() {
            let bytes = std::fs::read(entry.path()).expect("read");
            assert_ne!(bytes, LICENSED, "{}", entry.path().display());
        }
    }
}

#[tokio::test]
async fn untracked_licensed_zips_are_left_out_wherever_they_are() {
    let src = source();
    let zips = [
        ".apvm-licensed-Ab3dEf.tmp",
        "a-licensed-b (1).zip",
        "a-licensed-b.zip",
        "out/A-LICENSED-B.ZIP",
        "out/deep/er/a-licensed-b.zip",
    ];
    for zip in zips {
        write(src.path(), zip, LICENSED);
    }
    // Ignored as before, so not worth a warning.
    write(src.path(), "logs/.gitignore", b"*\n");
    write(src.path(), "logs/a-licensed-b.zip", LICENSED);
    write(src.path(), "out/a.zip", b"plain");
    write(src.path(), "m", b"changed\n");
    let r = replay(src.path()).await;
    assert_eq!(r.overlay.warnings(), licensed_zips(&zips));
    assert_no_licensed_content(&r.clone);
    assert_eq!(read(&r.clone, "out/a.zip"), b"plain");
    assert_eq!(read(&r.clone, "m"), b"changed\n");
    assert_eq!((r.stats.modified, r.stats.untracked), (1, 1));
}

#[tokio::test]
async fn licensed_zips_added_to_the_index_are_left_out() {
    let src = source();
    let zips = [
        "changed-licensed-b.zip",
        "intent-licensed-b.zip",
        "out/STAGED-licensed-b.ZIP",
        "out/glob[x]-licensed-b.zip",
        "sp ace-licensed-\u{fc}.zip",
    ];
    for zip in zips {
        write(src.path(), zip, LICENSED);
    }
    write(src.path(), "changed-licensed-b.zip", b"first");
    write(src.path(), "new", b"added\n");
    git(src.path(), &["add", "-N", "intent-licensed-b.zip"], DATE);
    git(src.path(), &["add", "new", "out", zips[0], zips[4]], DATE);
    write(src.path(), "changed-licensed-b.zip", LICENSED);
    let r = replay(src.path()).await;
    assert_eq!(r.overlay.warnings(), licensed_zips(&zips));
    assert_no_licensed_content(&r.clone);
    assert!(!r.clone.join("changed-licensed-b.zip").exists());
    assert_eq!(read(&r.clone, "new"), b"added\n");
    assert_eq!(r.stats.modified, 1, "only 'new'");
}

/// A path git quotes, with bytes that are not UTF-8 (which macOS refuses).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn licensed_zips_with_odd_bytes_in_their_path_are_left_out() {
    use std::os::unix::ffi::OsStrExt;
    let src = source();
    let name = |bytes| std::ffi::OsStr::from_bytes(bytes);
    let staged = Path::new(name(b"d\xe9\n")).join(name(b"a\xff\t-licensed-\"b.zip"));
    let untracked = Path::new(name(b"e\xe9\n")).join(name(b"a\xff\t-licensed-\"b.zip"));
    for path in [&staged, &untracked] {
        let path = src.path().join(path);
        std::fs::create_dir(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, LICENSED).expect("write");
    }
    // `git add d*`: a glob, since the helper takes text only.
    git(src.path(), &["add", "d*"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(
        r.overlay.warnings(),
        [staged, untracked].map(OverlayWarning::LicensedZip)
    );
    assert_no_licensed_content(&r.clone);
    assert!(r.overlay.is_empty());
}

#[tokio::test]
async fn a_clone_whose_only_change_is_a_licensed_zip_has_nothing_to_apply() {
    for is_staged in [false, true] {
        let src = source();
        write(src.path(), "a-licensed-b.zip", LICENSED);
        if is_staged {
            git(src.path(), &["add", "."], DATE);
        }
        let r = replay(src.path()).await;
        assert!(r.overlay.is_empty(), "staged: {is_staged}");
        assert_eq!(r.overlay.warnings(), licensed_zips(&["a-licensed-b.zip"]));
        assert_eq!(status(&r.clone), "", "staged: {is_staged}");
    }
}

#[tokio::test]
async fn licensed_zips_are_left_out_of_a_repository_given_by_a_subdirectory() {
    let src = source();
    write(src.path(), "root-licensed-b.zip", LICENSED);
    write(src.path(), "sub/a-licensed-b.zip", LICENSED);
    write(src.path(), "sub/f", b"kept");
    git(src.path(), &["add", "sub"], DATE);
    let repo = LocalRepo::open(&src.path().join("sub"))
        .await
        .expect("open");
    let overlay = repo.snapshot_head().await.expect("snapshot");
    let (_holder, clone) = clone_of(src.path());
    overlay.apply(&clone).await.expect("apply");
    assert_eq!(
        overlay.warnings(),
        licensed_zips(&["sub/a-licensed-b.zip", "root-licensed-b.zip"])
    );
    assert_no_licensed_content(&clone);
    assert_eq!(read(&clone, "sub/f"), b"kept");
}

#[tokio::test]
async fn a_licensed_zip_staged_and_then_deleted_is_no_change() {
    let src = source();
    write(src.path(), "a-licensed-b.zip", LICENSED);
    git(src.path(), &["add", "."], DATE);
    std::fs::remove_file(src.path().join("a-licensed-b.zip")).expect("rm");
    let r = replay(src.path()).await;
    assert_eq!(r.overlay.warnings(), []);
    assert!(r.overlay.is_empty());
    assert_eq!(status(&r.clone), "");
}

/// [`source`] with `c-licensed-b.zip` committed, holding `committed`.
fn source_with_committed_zip() -> TempDir {
    let src = source();
    write(src.path(), "c-licensed-b.zip", b"committed");
    git(src.path(), &["add", "."], DATE);
    git(src.path(), &["commit", "-qm", "c2"], DATE);
    src
}

#[tokio::test]
async fn a_committed_licensed_zip_stays_without_a_warning() {
    let src = source_with_committed_zip();
    write(src.path(), "m", b"changed\n");
    let r = replay(src.path()).await;
    assert_eq!(r.overlay.warnings(), []);
    assert_eq!(read(&r.clone, "c-licensed-b.zip"), b"committed");
}

/// Its new content, and the key in it, is in no commit.
#[tokio::test]
async fn a_committed_licensed_zip_written_again_is_built_as_committed() {
    for is_staged in [false, true] {
        let src = source_with_committed_zip();
        write(src.path(), "c-licensed-b.zip", LICENSED);
        if is_staged {
            git(src.path(), &["add", "."], DATE);
        }
        let r = replay(src.path()).await;
        assert_eq!(
            r.overlay.warnings(),
            [OverlayWarning::LicensedZipChange(PathBuf::from(
                "c-licensed-b.zip"
            ))]
        );
        assert_eq!(read(&r.clone, "c-licensed-b.zip"), b"committed");
        assert!(r.overlay.is_empty(), "staged: {is_staged}");
    }
}

#[tokio::test]
async fn a_committed_licensed_zip_removed_is_removed_from_the_build() {
    // Deleted, or no longer tracked (`rm --cached`) but still there.
    for is_kept in [false, true] {
        let src = source_with_committed_zip();
        git(
            src.path(),
            &["rm", "-q", "--cached", "c-licensed-b.zip"],
            DATE,
        );
        if !is_kept {
            std::fs::remove_file(src.path().join("c-licensed-b.zip")).expect("rm");
        }
        let r = replay(src.path()).await;
        assert!(!r.clone.join("c-licensed-b.zip").exists());
        let warned: &[&str] = if is_kept { &["c-licensed-b.zip"] } else { &[] };
        assert_eq!(r.overlay.warnings(), licensed_zips(warned));
    }
}

/// A licensed zip written after the changed paths were listed, whatever was
/// listed for it, refuses the snapshot.
#[tokio::test]
async fn a_licensed_zip_written_while_the_changes_are_read_is_refused() {
    let zip = "c-licensed-b.zip";
    let remove = |path: &Path| std::fs::remove_file(path).expect("rm");
    let keep = |_: &Path| {};
    let mut cases: Vec<(&str, TempDir, fn(&Path))> = vec![
        ("unchanged", source_with_committed_zip(), keep),
        ("deleted", source_with_committed_zip(), remove),
    ];
    #[cfg(unix)]
    {
        let link = |path: &Path| {
            let _ = std::fs::remove_file(path);
            std::os::unix::fs::symlink("m", path).expect("symlink");
            let root = path.parent().expect("a parent");
            git(root, &["add", "c-licensed-b.zip"], DATE);
        };
        cases.push(("made a link", source_with_committed_zip(), link));
        cases.push(("a new link", source(), link));
    }
    for (name, src, before) in cases {
        let path = src.path().join(zip);
        before(&path);
        let repo = LocalRepo::open(src.path()).await.expect("open");
        let base = repo.head_sha().await.expect("head");
        let listed = tracked::list(&repo.root, &base).await.expect("list");
        let unchanged = tracked::capture_listed(&repo.root, &base, &listed).await;
        unchanged.expect(name);

        let _ = std::fs::remove_file(&path);
        write(src.path(), zip, LICENSED);

        match tracked::capture_listed(&repo.root, &base, &listed).await {
            Err(Error::LocalRepo { reason, .. }) => assert_eq!(
                reason,
                "changed while it was being read: 'c-licensed-b.zip' appeared; run the build \
                 again",
                "{name}"
            ),
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_rename_is_judged_by_its_new_name() {
    let src = source();
    git(src.path(), &["mv", "r", "r-licensed-b.zip"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(r.overlay.warnings(), licensed_zips(&["r-licensed-b.zip"]));
    assert!(!r.clone.join("r").exists());
    assert!(!r.clone.join("r-licensed-b.zip").exists());

    // Away from such a name: a plain file like any other (documented).
    let src = source_with_committed_zip();
    git(src.path(), &["mv", "c-licensed-b.zip", "c.zip"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(r.overlay.warnings(), []);
    assert_eq!(read(&r.clone, "c.zip"), b"committed");
}

#[cfg(unix)]
#[tokio::test]
async fn links_folders_and_submodules_named_like_a_licensed_zip_are_handled_as_such() {
    let src = source();
    std::os::unix::fs::symlink("m", src.path().join("l-licensed-b.zip")).expect("symlink");
    std::os::unix::fs::symlink("m", src.path().join("staged-licensed-b.zip")).expect("symlink");
    write(src.path(), "f-licensed-b.zip/f", b"in a folder");
    git(src.path(), &["add", "staged-licensed-b.zip"], DATE);
    for repository in ["n-licensed-b.zip", "s-licensed-b.zip"] {
        let nested = src.path().join(repository);
        std::fs::create_dir(&nested).expect("mkdir");
        git(&nested, &["init", "--quiet"], DATE);
        git(&nested, &["commit", "-q", "--allow-empty", "-m", "s"], DATE);
    }
    git(src.path(), &["add", "s-licensed-b.zip"], DATE);
    let r = replay(src.path()).await;
    assert_eq!(
        r.overlay.warnings(),
        [
            OverlayWarning::Submodule(PathBuf::from("s-licensed-b.zip")),
            OverlayWarning::Symlink(PathBuf::from("l-licensed-b.zip")),
            OverlayWarning::NestedRepository(PathBuf::from("n-licensed-b.zip")),
        ]
    );
    assert_eq!(read(&r.clone, "f-licensed-b.zip/f"), b"in a folder");
    let staged = std::fs::read_link(r.clone.join("staged-licensed-b.zip"));
    assert_eq!(staged.expect("a link"), Path::new("m"));
}

/// A link to a zip that is left out leads nowhere in the clone.
#[cfg(unix)]
#[tokio::test]
async fn a_new_link_to_a_licensed_zip_refuses_the_build() {
    let src = source();
    write(src.path(), "a-licensed-b.zip", LICENSED);
    std::os::unix::fs::symlink("a-licensed-b.zip", src.path().join("latest.zip")).expect("symlink");
    git(src.path(), &["add", "latest.zip"], DATE);
    let refusal = apply_refusal(src.path()).await;
    assert!(refusal.contains("nowhere: 'latest.zip'"), "{refusal}");
}

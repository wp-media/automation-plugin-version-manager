//! Tests of [`pack`]: real repositories, packed and unpacked again.

use std::collections::BTreeSet;
use std::fs;

use tempfile::TempDir;

use super::*;
use crate::git::testutil::{git, git_stdout};

/// The date of every test commit.
const DATE: &str = "2025-01-01T10:00:00";

/// A checkout named `plugin` and a workspace, as a build has them.
struct Build {
    /// Holds both; removed on drop.
    holder: TempDir,
}

impl Build {
    /// A repository on `main` with one commit of `files`.
    fn with(files: &[(&str, &str)]) -> Self {
        let holder = TempDir::new().unwrap();
        let build = Self { holder };
        fs::create_dir(build.checkout()).unwrap();
        git(
            &build.checkout(),
            &["init", "-q", "--initial-branch=main"],
            DATE,
        );
        for (name, content) in files {
            build.write(name, content);
        }
        build.commit("built");
        build
    }

    /// The work tree's root.
    fn checkout(&self) -> PathBuf {
        self.holder.path().join("plugin")
    }

    /// Write a file of the work tree, with its folders.
    fn write(&self, name: &str, content: &str) {
        let path = self.checkout().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Commit the whole work tree.
    fn commit(&self, message: &str) {
        git(&self.checkout(), &["add", "-A"], DATE);
        git(
            &self.checkout(),
            &["commit", "-q", "--allow-empty", "-m", message],
            DATE,
        );
    }

    /// What is in the workspace, which is made if it is missing.
    fn in_workspace(&self) -> Vec<PathBuf> {
        let workspace = self.holder.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let entries = fs::read_dir(workspace).unwrap();
        entries.map(|entry| entry.unwrap().path()).collect()
    }

    /// Pack the checkout, with `extra`, and check that nothing is left in the
    /// workspace. Windows has no files without a name: there the tar itself,
    /// while it is open, is all that may be seen, and nobody can open it.
    async fn try_pack(&self, extra: Option<&Path>) -> Result<File> {
        /// Win32 `ERROR_SHARING_VIOLATION` (winerror.h).
        const IN_USE: i32 = 32;
        let before = self.in_workspace();
        let workspace = self.holder.path().join("workspace");
        let packed = pack(&self.checkout(), extra, &workspace).await;
        let mut left = self.in_workspace();
        left.retain(|path| !before.contains(path));
        let tars = usize::from(cfg!(windows) && packed.is_ok());
        assert_eq!(left.len(), tars, "left in the workspace: {left:?}");
        for tar in left {
            let refused = File::open(&tar).unwrap_err();
            assert_eq!(refused.raw_os_error(), Some(IN_USE), "{tar:?}: {refused}");
        }
        packed
    }

    /// Pack the checkout.
    async fn pack(&self) -> File {
        self.try_pack(None).await.unwrap()
    }

    /// Pack the checkout and unpack it.
    ///
    /// # Returns
    ///
    /// The holder of the unpacked tree, and the checkout's place in it.
    async fn round_trip(&self) -> (TempDir, PathBuf) {
        let unpacked = unpack(self.pack().await);
        let plugin = unpacked.path().join("plugin");
        (unpacked, plugin)
    }
}

/// Unpack `tar` with the system's `tar`, as the container does.
#[cfg(unix)]
fn unpack(tar: File) -> TempDir {
    let into = TempDir::new().unwrap();
    let out = std::process::Command::new("tar")
        .args(["-xf", "-", "-C"])
        .arg(into.path())
        .stdin(tar)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    into
}

/// Unpack `tar`: Windows has two programs named `tar`.
#[cfg(not(unix))]
fn unpack(tar: File) -> TempDir {
    let into = TempDir::new().unwrap();
    tar::Archive::new(tar).unpack(into.path()).unwrap();
    into
}

/// What a test looks at in one entry of a tar.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    path: String,
    kind: EntryType,
    mode: u32,
    link: Option<Vec<u8>>,
}

/// All entries of `tar`, which is rewound afterwards.
fn entries(tar: &mut File) -> Vec<Seen> {
    let mut archive = tar::Archive::new(&mut *tar);
    let seen = archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            Seen {
                path: String::from_utf8_lossy(&entry.path_bytes()).into_owned(),
                kind: entry.header().entry_type(),
                mode: entry.header().mode().unwrap(),
                link: entry.link_name_bytes().map(|link| link.into_owned()),
            }
        })
        .collect();
    tar.rewind().unwrap();
    seen
}

/// The paths of `tar`'s entries outside `.git`.
fn work_tree_paths(tar: &mut File) -> Vec<String> {
    let paths = entries(tar).into_iter().map(|entry| entry.path);
    paths.filter(|path| !path.contains("/.git")).collect()
}

/// The entry `path` of `tar`.
fn entry(tar: &mut File, path: &str) -> Seen {
    let found = entries(tar).into_iter().find(|entry| entry.path == path);
    found.unwrap_or_else(|| panic!("no {path}"))
}

/// All bytes of `tar`.
fn bytes(tar: &mut File) -> Vec<u8> {
    let mut bytes = Vec::new();
    tar.read_to_end(&mut bytes).unwrap();
    tar.rewind().unwrap();
    bytes
}

/// Whether `needle` is somewhere in `haystack`.
fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// What `git status` says about the work tree at `dir`.
fn status(dir: &Path) -> String {
    git_stdout(
        dir,
        &["status", "--porcelain=v2", "-z", "--untracked-files=all"],
    )
}

#[tokio::test]
async fn a_clean_checkout_arrives_as_it_is() {
    let build = Build::with(&[("plugin.php", "<?php"), ("src/a.php", "a")]);
    fs::create_dir_all(build.checkout().join("empty/inner")).unwrap();

    let (_holder, plugin) = build.round_trip().await;

    assert_eq!(
        fs::read_to_string(plugin.join("plugin.php")).unwrap(),
        "<?php"
    );
    assert_eq!(fs::read_to_string(plugin.join("src/a.php")).unwrap(), "a");
    assert!(plugin.join("empty/inner").is_dir());
    assert_eq!(status(&plugin), "");
}

#[tokio::test]
async fn uncommitted_changes_are_packed_and_git_still_sees_them() {
    let build = Build::with(&[("changed", "old"), ("gone", "x"), ("staged", "old")]);
    build.write("changed", "new");
    build.write("new/untracked", "u");
    fs::remove_file(build.checkout().join("gone")).unwrap();
    let expected = status(&build.checkout());

    let (_holder, plugin) = build.round_trip().await;

    assert_eq!(status(&plugin), expected);
    assert!(expected.contains("new/untracked"), "{expected}");
    assert_eq!(fs::read_to_string(plugin.join("changed")).unwrap(), "new");
    assert!(!plugin.join("gone").exists());

    // Staged is not told apart from changed: the index is the commit's.
    build.write("staged", "new");
    git(&build.checkout(), &["add", "staged"], DATE);
    let (_holder, plugin) = build.round_trip().await;
    assert_eq!(fs::read_to_string(plugin.join("staged")).unwrap(), "new");
}

#[tokio::test]
async fn nothing_is_left_in_the_workspace_once_the_tar_is_closed() {
    let build = Build::with(&[("a", "")]);
    let tar = build.pack().await;
    drop(tar);
    assert_eq!(build.in_workspace(), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn entries_are_sorted_and_a_folder_comes_before_its_content() {
    let build = Build::with(&[
        ("b/2", ""),
        ("b/1", ""),
        ("a", ""),
        ("b.txt", ""),
        ("Z", ""),
    ]);

    let mut tar = build.pack().await;

    let expected = [
        "plugin",
        "plugin/Z",
        "plugin/a",
        "plugin/b",
        "plugin/b/1",
        "plugin/b/2",
        "plugin/b.txt",
    ];
    assert_eq!(work_tree_paths(&mut tar), expected);
    assert_eq!(entry(&mut tar, "plugin").kind, EntryType::Directory);
    let again = entries(&mut build.pack().await);
    assert_eq!(entries(&mut tar), again);
}

#[tokio::test]
async fn no_entry_tells_about_this_machine() {
    let build = Build::with(&[("a", "")]);
    fs::create_dir(build.checkout().join("private")).unwrap();
    #[cfg(unix)]
    for (name, mode) in [("a", 0o600), ("private", 0o2700)] {
        use std::os::unix::fs::PermissionsExt;
        let path = build.checkout().join(name);
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    let mut tar = build.pack().await;

    let mut archive = tar::Archive::new(&mut tar);
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        let header = entry.header();
        assert_eq!((header.uid().unwrap(), header.gid().unwrap()), (0, 0));
        assert_eq!(header.username().unwrap(), Some(""));
        assert_eq!(header.groupname().unwrap(), Some(""));
        let expected = match header.entry_type() {
            EntryType::Directory => 0o755,
            _ => 0o644,
        };
        let path = entry.path().unwrap().into_owned();
        assert_eq!(header.mode().unwrap(), expected, "{path:?}");
    }
}

#[tokio::test]
async fn times_are_kept() {
    let build = Build::with(&[("a", "")]);
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let file = File::options()
        .write(true)
        .open(build.checkout().join("a"))
        .unwrap();
    file.set_modified(time).unwrap();

    let (_holder, plugin) = build.round_trip().await;

    let modified = plugin.join("a").metadata().unwrap().modified().unwrap();
    assert_eq!(modified, time);
}

#[tokio::test]
async fn what_is_named_git_is_left_out_at_any_depth() {
    let build = Build::with(&[("a", "")]);
    build.write("library/.git", "gitdir: /home/secret/modules/library");
    build.write("other/.GIT/config", "url = https://secret@host");
    build.write("other/.gitignore", "x");

    let mut tar = build.pack().await;

    let bytes = bytes(&mut tar);
    assert!(!holds(&bytes, "secret"));
    let paths: Vec<_> = entries(&mut tar).into_iter().map(|e| e.path).collect();
    assert!(paths.contains(&"plugin/library".to_string()));
    assert!(paths.contains(&"plugin/other/.gitignore".to_string()));
}

#[tokio::test]
async fn the_content_of_extra_lands_at_the_top_whole() {
    let build = Build::with(&[("a", "")]);
    let extra = TempDir::new().unwrap();
    fs::create_dir_all(extra.path().join("private/lib.git/.git")).unwrap();
    fs::write(extra.path().join("private/lib.git/.git/HEAD"), "x").unwrap();
    fs::write(extra.path().join("-file"), "y").unwrap();

    let tar = build.try_pack(Some(extra.path())).await.unwrap();

    let unpacked = unpack(tar);
    let read = |name: &str| fs::read_to_string(unpacked.path().join(name)).unwrap();
    assert_eq!(read("private/lib.git/.git/HEAD"), "x");
    assert_eq!(read("-file"), "y");
    assert_eq!(status(&unpacked.path().join("plugin")), "");
}

#[tokio::test]
async fn a_folder_without_a_repository_or_a_commit_is_refused() {
    let holder = TempDir::new().unwrap();
    let error = pack(holder.path(), None, holder.path()).await.unwrap_err();
    assert!(matches!(error, Error::RepositoryNotFound(_)), "{error}");

    git(holder.path(), &["init", "-q"], DATE);
    let error = pack(holder.path(), None, holder.path()).await.unwrap_err();
    assert!(matches!(error, Error::Git(_)), "{error}");

    let error = pack(Path::new("/"), None, holder.path()).await.unwrap_err();
    assert!(error.to_string().contains("no folder name"), "{error}");
}

/// Git would answer for the repository around the folder, and here fail: it
/// has no commit, and is asked for modes as on Windows.
#[tokio::test]
async fn a_folder_within_a_repository_is_none_itself() {
    let holder = TempDir::new().unwrap();
    git(holder.path(), &["init", "-q"], DATE);
    git(holder.path(), &["config", "core.symlinks", "false"], DATE);
    let folder = holder.path().join("plugin");
    fs::create_dir(&folder).unwrap();

    let error = pack(&folder, None, holder.path()).await.unwrap_err();

    let refused = matches!(&error, Error::RepositoryNotFound(path) if *path == folder);
    assert!(refused, "{error}");
}

/// Add one file of `size` bytes, as told, from `content`.
fn add_file(content: &[u8], size: u64) -> io::Result<()> {
    let holder = TempDir::new().unwrap();
    let mut tar = SourceTar::create_in(holder.path()).unwrap();
    tar.add_file(Path::new("f"), content, size, PLAIN, 0)
}

#[test]
fn a_file_that_grows_or_shrinks_meanwhile_is_an_error() {
    add_file(b"1234", 4).unwrap();
    add_file(b"", 0).unwrap();
    for size in [0, 3, 5, 1000] {
        let error = add_file(b"1234", size).unwrap_err();
        assert!(error.to_string().contains("size changed"), "{size}");
    }
}

#[test]
fn a_long_target_ends_with_a_nul_as_gnu_tar_writes_it() {
    let holder = TempDir::new().unwrap();
    let mut tar = SourceTar::create_in(holder.path()).unwrap();
    let target = "t".repeat(101);
    tar.add_link(Path::new("l"), target.as_bytes(), 0).unwrap();

    let mut archive = tar::Archive::new(tar.finish().unwrap());
    let mut raw = archive.entries().unwrap().raw(true);
    let mut long = raw.next().unwrap().unwrap();
    let mut content = String::new();
    long.read_to_string(&mut content).unwrap();

    assert_eq!(long.header().entry_type(), EntryType::GNULongLink);
    assert_eq!(content, target + "\0");
}

#[test]
fn a_size_beyond_eight_gigabytes_fits_into_the_header() {
    let mut header = header(EntryType::Regular, PLAIN, 0);
    header.set_size(20 << 30);
    assert_eq!(header.entry_size().unwrap(), 20 << 30);
}

#[test]
fn a_file_that_is_no_path_is_not_taken_for_a_link() {
    let read = |content: &[u8]| {
        let mut file = tempfile::tempfile().unwrap();
        io::Write::write_all(&mut file, content).unwrap();
        file.rewind().unwrap();
        let target = link_target(&mut file).unwrap();
        (target, file.stream_position().unwrap())
    };
    let longest = vec![b'a'; LONGEST_TARGET as usize];
    assert_eq!(read(b"../a").0.unwrap(), b"../a");
    assert_eq!(read(&longest).0.unwrap(), longest);
    for content in [&b""[..], b"a\0b", &[b'a'; LONGEST_TARGET as usize + 1]] {
        assert_eq!(read(content), (None, 0));
    }
}

#[tokio::test]
async fn the_entries_of_git_are_only_those_of_one_commit() {
    let build = Build::with(&[("a", "1")]);

    let mut tar = build.pack().await;

    let paths: BTreeSet<_> = entries(&mut tar)
        .into_iter()
        .filter_map(|entry| Some(entry.path.strip_prefix("plugin/.git/")?.to_string()))
        .filter(|path| !path.starts_with("objects/pack/"))
        .collect();
    let expected = [
        "HEAD",
        "config",
        "index",
        "objects",
        "objects/info",
        "objects/pack",
        "packed-refs",
        "refs",
        "refs/heads",
        "shallow",
    ];
    assert_eq!(paths, expected.map(String::from).into());
}

/// What needs Unix: links, modes, odd names, pipes.
#[cfg(unix)]
mod unix {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    use super::*;

    #[tokio::test]
    async fn links_are_stored_as_links_and_never_followed() {
        let build = Build::with(&[("real/file", "x")]);
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("key"), "SECRETKEY").unwrap();
        let long = format!("{}/x", "d".repeat(120));
        // Tidied up, this one would fit into the header.
        let slashes = format!("a{}b", "/".repeat(120));
        let targets = [
            ("to-file", outside.path().join("key")),
            ("to-folder", outside.path().to_path_buf()),
            ("inside", "real/file".into()),
            ("folder", "./real//".into()),
            ("up", "../../..".into()),
            ("dangling", "/nowhere".into()),
            ("long", long.into()),
            ("slashes", slashes.into()),
            ("exactly-100", "e".repeat(100).into()),
            ("exactly-101", "e".repeat(101).into()),
            ("odd", "a\n-b".into()),
        ];
        for (name, target) in &targets {
            symlink(target, build.checkout().join(name)).unwrap();
        }
        build.commit("links");

        let mut tar = build.pack().await;

        assert!(!holds(&bytes(&mut tar), "SECRETKEY"));
        assert!(!work_tree_paths(&mut tar).contains(&"plugin/to-folder/key".to_string()));
        let unpacked = unpack(tar);
        let plugin = unpacked.path().join("plugin");
        for (name, target) in &targets {
            assert_eq!(&fs::read_link(plugin.join(name)).unwrap(), target, "{name}");
        }
        assert_eq!(status(&plugin), "");
    }

    #[tokio::test]
    async fn the_executable_bit_is_kept_and_a_change_of_it_seen() {
        let build = Build::with(&[("run.sh", ""), ("plain", ""), ("now", "")]);
        let set = |name: &str, mode| {
            let path = build.checkout().join(name);
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        set("run.sh", 0o700);
        build.commit("executable");
        set("now", 0o777);
        // Only the owner's bit counts for git.
        set("plain", 0o655);
        let expected = status(&build.checkout());

        let mut tar = build.pack().await;

        for (name, mode) in [("run.sh", 0o755), ("now", 0o755), ("plain", 0o644)] {
            assert_eq!(entry(&mut tar, &format!("plugin/{name}")).mode, mode);
        }
        let unpacked = unpack(tar);
        assert_eq!(status(&unpacked.path().join("plugin")), expected);
    }

    #[tokio::test]
    async fn modes_and_links_come_from_git_where_the_disk_has_none() {
        // As a clone on Windows is: no executable bit, links as files.
        let build = Build::with(&[("run.sh", "run"), ("sub/plain", "p")]);
        let run = build.checkout().join("run.sh");
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
        symlink("sub/plain", build.checkout().join("link")).unwrap();
        build.commit("both");
        fs::set_permissions(&run, fs::Permissions::from_mode(0o644)).unwrap();
        for key in ["core.fileMode", "core.symlinks"] {
            git(&build.checkout(), &["config", key, "false"], DATE);
        }
        fs::remove_file(build.checkout().join("link")).unwrap();
        git(&build.checkout(), &["checkout", "-q", "link"], DATE);
        assert!(build.checkout().join("link").is_file());
        // Every file may look executable, as on a Windows drive in WSL.
        let plain = build.checkout().join("sub/plain");
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o777)).unwrap();
        build.write("untracked", "u");

        let mut tar = build.pack().await;

        assert_eq!(entry(&mut tar, "plugin/run.sh").mode, 0o755);
        assert_eq!(entry(&mut tar, "plugin/sub/plain").mode, 0o644);
        assert_eq!(entry(&mut tar, "plugin/untracked").mode, 0o644);
        let link = entry(&mut tar, "plugin/link");
        assert_eq!(link.kind, EntryType::Symlink);
        assert_eq!(link.link.unwrap(), b"sub/plain");
        let unpacked = unpack(tar);
        assert_eq!(status(&unpacked.path().join("plugin")), "? untracked\0");
    }

    #[tokio::test]
    async fn a_link_replaced_by_a_file_stays_a_file() {
        let build = Build::with(&[("a", "")]);
        symlink("a", build.checkout().join("link")).unwrap();
        build.commit("link");
        fs::remove_file(build.checkout().join("link")).unwrap();
        build.write("link", "a");
        let expected = status(&build.checkout());

        let (_holder, plugin) = build.round_trip().await;

        assert!(!plugin.join("link").is_symlink());
        assert_eq!(status(&plugin), expected);
    }

    #[tokio::test]
    async fn odd_and_long_names_arrive() {
        let build = Build::with(&[("a", "")]);
        let mut names: Vec<OsString> = ["with space", "ünïcode", "-rf", "--", "new\nline", "a\\b"]
            .map(OsString::from)
            .to_vec();
        // Names that are not UTF-8: macOS refuses them.
        if cfg!(target_os = "linux") {
            names.push(OsString::from_vec(b"\xff\xfe".to_vec()));
            names.push(OsString::from_vec(
                [&[b'n'; 91][..], b"\xff", &[b'n'; 40]].concat(),
            ));
        }
        // Around the 100 bytes of the header's field, `plugin/` included.
        names.extend((90..=96).map(|length| "l".repeat(length).into()));
        names.push("x".repeat(255).into());
        // macOS takes paths up to 1024 bytes.
        let deep: PathBuf = std::iter::repeat_n("d".repeat(200), 4).collect();
        fs::create_dir_all(build.checkout().join(&deep)).unwrap();
        names.push(deep.join("file").into_os_string());
        for name in &names {
            fs::write(build.checkout().join(name), name.as_bytes()).unwrap();
        }
        build.commit("names");

        let (_holder, plugin) = build.round_trip().await;

        for name in &names {
            let content = fs::read(plugin.join(name)).unwrap();
            assert_eq!(content, name.as_bytes(), "{name:?}");
        }
        assert_eq!(status(&plugin), "");
    }

    #[tokio::test]
    async fn a_file_with_holes_arrives_whole() {
        let build = Build::with(&[("a", "")]);
        let path = build.checkout().join("holes");
        let file = File::create(&path).unwrap();
        file.set_len(8 << 20).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&file, b"end", (8 << 20) - 3).unwrap();

        let (_holder, plugin) = build.round_trip().await;

        assert_eq!(
            fs::read(plugin.join("holes")).unwrap(),
            fs::read(path).unwrap()
        );
    }

    #[tokio::test]
    async fn two_names_of_one_file_are_two_files() {
        let build = Build::with(&[("one", "same")]);
        fs::hard_link(build.checkout().join("one"), build.checkout().join("two")).unwrap();

        let (_holder, plugin) = build.round_trip().await;

        assert_eq!(fs::read_to_string(plugin.join("two")).unwrap(), "same");
        assert_eq!(plugin.join("two").metadata().unwrap().nlink(), 1);
    }

    #[tokio::test]
    async fn a_socket_is_an_error_that_names_it() {
        let build = Build::with(&[("sub/a", "")]);
        let path = build.checkout().join("sub/socket");
        let _socket = std::os::unix::net::UnixListener::bind(&path).unwrap();

        let error = build.try_pack(None).await.unwrap_err().to_string();

        assert!(error.contains(&*path.to_string_lossy()), "{error}");
        assert!(error.contains("neither a file"), "{error}");
    }

    /// Every program a configuration can name leaves a file when it runs.
    #[tokio::test]
    async fn no_program_of_the_configuration_runs() {
        let build = Build::with(&[("a", "1"), (".gitattributes", "* filter=spy\n")]);
        let programs = TempDir::new().unwrap();
        let ran = programs.path().join("ran");
        let spy = programs.path().join("spy");
        fs::write(
            &spy,
            format!(
                "#!/bin/sh\necho \"$0 $*\" >> '{}'\ncat\n",
                ran.to_string_lossy()
            ),
        )
        .unwrap();
        fs::set_permissions(&spy, fs::Permissions::from_mode(0o755)).unwrap();
        for folder in [
            programs.path().join("hooks"),
            build.checkout().join(".git/hooks"),
        ] {
            fs::create_dir_all(&folder).unwrap();
            for hook in ["post-index-change", "reference-transaction", "pre-auto-gc"] {
                let _ = fs::remove_file(folder.join(hook));
                symlink(&spy, folder.join(hook)).unwrap();
            }
        }
        let hooks = programs.path().join("hooks");
        let spy = spy.to_str().unwrap();
        for (key, value) in [
            ("core.hooksPath", hooks.to_str().unwrap()),
            ("core.fsmonitor", spy),
            ("core.sshCommand", spy),
            ("core.pager", spy),
            ("filter.spy.clean", spy),
            ("filter.spy.smudge", spy),
            ("filter.spy.process", spy),
            ("filter.spy.required", "true"),
            // The path that asks git for the modes too.
            ("core.fileMode", "false"),
        ] {
            git(&build.checkout(), &["config", key, value], DATE);
        }

        let mut tar = build.pack().await;

        assert!(!ran.exists(), "{}", fs::read_to_string(&ran).unwrap());
        assert!(!holds(&bytes(&mut tar), "spy "));
    }
}

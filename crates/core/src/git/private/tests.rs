//! Fetching from local repositories: over loopback HTTP where the token
//! counts, else over `file://`. No network.

use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::git::testutil::{
    Access, HttpGitServer, file_url, files_containing, git as run_git, git_stdout,
    make_remote_repo, set_pull_head,
};

/// Fake.
const TOKEN: &str = "fake-token-of-apvm";

/// The date of what the tests commit.
const DATE: &str = "2026-01-02T03:04:05";

/// A library with the branches `main` (the default) and `feature/x`, the tags
/// `v1.0.0`, `v2.0.0-beta1` and `v2.0.0`, and pull request 7. All three last
/// have a commit of their own that nothing else holds.
struct Library {
    repo: TempDir,
    /// Where it is fetched to.
    to: TempDir,
    /// The commit that only `feature/x` has.
    feature: String,
    /// The commit that only the pull request has.
    pull: String,
}

impl Library {
    fn new() -> Self {
        let repo = make_remote_repo();
        let path = repo.path();
        run_git(path, &["checkout", "-q", "feature/x"], DATE);
        std::fs::write(path.join("secret-plan"), "not published").unwrap();
        run_git(path, &["add", "."], DATE);
        run_git(path, &["commit", "-qm", "work"], DATE);
        let feature = git_stdout(path, &["rev-parse", "HEAD"]);
        run_git(path, &["checkout", "-q", "main"], DATE);
        let pull = set_pull_head(path, 7, "of others");
        let to = TempDir::new().unwrap();
        Self {
            repo,
            to,
            feature,
            pull,
        }
    }

    /// Where the copy is.
    fn copy(&self) -> PathBuf {
        self.to.path().join("lib.git")
    }

    /// Fetch it over `file://`, which needs no token.
    async fn fetch(&self, history: History) -> Result<()> {
        let auth = TokenAuth::new("https://github.com/", TOKEN, None).unwrap();
        fetch_from(&file_url(&self.repo), history, &auth, &self.copy()).await
    }

    /// Fetch it over HTTP from a server that lets in only `accepted`.
    async fn fetch_from(&self, server: &HttpGitServer) -> Result<()> {
        let auth = TokenAuth::new(&server.scope(), TOKEN, None).unwrap();
        fetch_from(&server.url(), History::All, &auth, &self.copy()).await
    }

    /// Whether the copy has `commit`.
    fn has(&self, commit: &str) -> bool {
        let mut git = crate::git::command();
        git.arg("-C").arg(self.copy());
        git.args(["--git-dir=.", "cat-file", "-e", commit]);
        git.output().unwrap().status.success()
    }

    /// The names of the copy's branches and tags.
    fn refs(&self) -> Vec<String> {
        let args = ["--git-dir=.", "for-each-ref", "--format=%(refname)"];
        let refs = git_stdout(&self.copy(), &args);
        refs.lines().map(String::from).collect()
    }
}

/// The header that lets `token` in.
fn header(token: &str) -> String {
    format!("Basic {}", crate::git::auth::credential(token))
}

/// The files below `dir`, those of packs by their ending only.
fn files(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let name = path.strip_prefix(dir).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            files.push(match name.strip_prefix("objects/pack/pack-") {
                Some(pack) => format!("*.{}", pack.split_once('.').unwrap().1),
                None => name,
            });
        }
    }
    files.sort();
    files
}

#[tokio::test]
async fn trusted_code_gets_all_branches_and_tags_but_no_pull_request() {
    let library = Library::new();
    library.fetch(History::All).await.unwrap();
    assert_eq!(
        library.refs(),
        [
            "refs/heads/feature/x",
            "refs/heads/main",
            "refs/tags/v1.0.0",
            "refs/tags/v2.0.0",
            "refs/tags/v2.0.0-beta1",
        ]
    );
    assert!(library.has(&library.feature));
    assert!(!library.has(&library.pull));
}

#[tokio::test]
async fn other_code_gets_the_default_branch_and_tags_and_no_object_of_more() {
    let library = Library::new();
    library.fetch(History::DefaultBranchAndTags).await.unwrap();
    assert_eq!(
        library.refs(),
        [
            "refs/heads/main",
            "refs/tags/v1.0.0",
            "refs/tags/v2.0.0",
            "refs/tags/v2.0.0-beta1",
        ]
    );
    assert!(!library.has(&library.feature));
    assert!(!library.has(&library.pull));
}

#[tokio::test]
async fn the_copy_is_whole_and_can_be_cloned_as_composer_does() {
    let library = Library::new();
    library.fetch(History::All).await.unwrap();
    let copy = library.copy();
    git_stdout(&copy, &["--git-dir=.", "fsck", "--full", "--strict"]);
    // Annotated tags stay what they are
    let kind = |tag| git_stdout(&copy, &["--git-dir=.", "cat-file", "-t", tag]);
    assert_eq!(
        (kind("v1.0.0"), kind("v2.0.0")),
        ("commit".into(), "tag".into())
    );

    // Composer: a mirror, then a clone that borrows from it
    let to = library.to.path();
    let clone = |args: &[&str]| run_git(to, &[&["clone", "-q"], args].concat(), DATE);
    clone(&["--mirror", copy.to_str().unwrap(), "mirror"]);
    let from = ["--dissociate", "--reference", "mirror"];
    clone(&[&from[..], &[copy.to_str().unwrap(), "clone"]].concat());
    let clone = to.join("clone");
    assert_eq!(
        git_stdout(&clone, &["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    assert_eq!(std::fs::read_to_string(clone.join("f")).unwrap(), "three");
    assert_eq!(git_stdout(&clone, &["rev-list", "--count", "HEAD"]), "3");
}

#[tokio::test]
async fn the_copy_holds_objects_and_names_only() {
    let library = Library::new();
    // This server hands out files: packs only if it has packs
    run_git(library.repo.path(), &["repack", "-qad"], DATE);
    let git_dir = library.repo.path().join(".git");
    let server = HttpGitServer::start(&git_dir, Access::Private(header(TOKEN)));
    for over_http in [false, true] {
        let _ = std::fs::remove_dir_all(library.copy());
        let host = match over_http {
            false => {
                library.fetch(History::All).await.unwrap();
                let all = ["*.idx", "*.pack", "HEAD", "config", "packed-refs"];
                assert_eq!(files(&library.copy()), all);
                assert_eq!(std::fs::read_dir(library.to.path()).unwrap().count(), 1);
                file_url(&library.repo)
            }
            true => {
                library.fetch_from(&server).await.unwrap();
                server.scope()
            }
        };
        let text = |name| std::fs::read_to_string(library.copy().join(name)).unwrap();
        assert_eq!(
            (text("config"), text("HEAD")),
            (CONFIG.into(), "ref: refs/heads/main\n".into())
        );
        let paths = [library.repo.path(), library.to.path()].map(|path| path.display().to_string());
        for secret in [TOKEN, &header(TOKEN), &host, &paths[0], &paths[1]] {
            let found = files_containing(&library.copy(), secret);
            assert_eq!(found, [""; 0].map(PathBuf::from), "{secret}");
        }
    }
    // It did ask with the token, each time
    let asked = server.authorizations();
    assert!(!asked.is_empty() && asked.iter().all(|sent| *sent == [header(TOKEN)]));
}

#[tokio::test]
async fn names_that_a_file_system_takes_for_the_same_stay_two() {
    let library = Library::new();
    let packed = library.repo.path().join(".git/packed-refs");
    run_git(library.repo.path(), &["pack-refs", "--all"], DATE);
    let mut refs = std::fs::read_to_string(&packed).unwrap();
    // As GitHub has them, whatever this system's files can hold. Sorted
    let main = git_stdout(library.repo.path(), &["rev-parse", "main"]);
    refs.push_str(&format!(
        "{} refs/zz/A\n{main} refs/zz/a\n",
        library.feature
    ));
    std::fs::write(&packed, refs).unwrap();
    let listed = git_stdout(library.repo.path(), &["ls-remote", "--symref", "."]);
    let listed = listed.replace("refs/zz/", "refs/heads/zz/");

    let refs = Refs::read(listed.as_bytes(), History::All).unwrap();
    let copied = String::from_utf8(refs.packed()).unwrap();
    assert!(copied.contains(&format!("{} refs/heads/zz/A\n", library.feature)));
    assert!(copied.contains(&format!("{main} refs/heads/zz/a\n")));
}

#[tokio::test]
async fn without_a_token_nothing_is_asked() {
    let to = TempDir::new().unwrap();
    let into = to.path().join("lib.git");
    let error = fetch("apvm-stand-in/lib", History::All, None, &into).await;
    assert!(
        matches!(error, Err(FetchError::NoAccess(None))),
        "{error:?}"
    );
    assert!(!into.exists());
}

#[tokio::test]
async fn another_server_that_wants_a_password_is_no_matter_of_access() {
    let library = Library::new();
    let git_dir = library.repo.path().join(".git");
    let server = HttpGitServer::start(&git_dir, Access::Private(header("another-token")));
    let error = library.fetch_from(&server).await.unwrap_err();
    let FetchError::Failed(said) = error else {
        panic!("{error:?}");
    };
    assert!(
        said.as_str().contains("terminal prompts disabled"),
        "{said}"
    );
}

#[test]
fn the_token_is_in_no_error_whatever_git_says() {
    let mut out = crate::git::command()
        .arg("no-such-command")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let auth = TokenAuth::new("https://github.com/", TOKEN, None).unwrap();
    for (words, is_access) in [("Repository not found", true), ("broken", false)] {
        out.stderr = format!("{words}: {TOKEN}, Authorization: {}", header(TOKEN)).into_bytes();
        let said = match succeeded(out.clone(), &auth).unwrap_err() {
            FetchError::NoAccess(Some(said)) if is_access => said,
            FetchError::Failed(said) if !is_access => said,
            other => panic!("{other:?}"),
        };
        let clean = format!("{words}: [REDACTED], Authorization: Basic [REDACTED]");
        assert_eq!(said.as_str(), clean);
    }
}

/// On a disk that takes two names for one, a name as a file may fail.
#[tokio::test]
async fn a_download_makes_no_file_for_a_name_whatever_the_user_configured() {
    let library = Library::new();
    let into = library.copy();
    create(&into).unwrap();
    let configured = "[fetch]\n\tprune = true\n\tpruneTags = true\n";
    std::fs::write(into.join("config"), format!("{CONFIG}{configured}")).unwrap();
    let main = git_stdout(library.repo.path(), &["rev-parse", "main"]);
    let listed = format!("ref: refs/heads/main\tHEAD\n{main}\trefs/heads/main\n");
    let refs = Refs::read(listed.as_bytes(), History::All).unwrap();
    let auth = TokenAuth::new("https://github.com/", TOKEN, None).unwrap();
    download(&file_url(&library.repo), &refs, &auth, &into)
        .await
        .unwrap();
    assert!(library.has(&main));
    assert_eq!(library.refs(), [""; 0]);
}

#[tokio::test]
async fn an_address_that_leads_elsewhere_fails_without_the_token_going_there() {
    let library = Library::new();
    let git_dir = library.repo.path().join(".git");
    let other = HttpGitServer::start(&git_dir, Access::Public(header(TOKEN)));
    let to = other.scope().trim_end_matches('/').to_string();
    let server = HttpGitServer::start(&git_dir, Access::RedirectTo(to));
    let error = library.fetch_from(&server).await.unwrap_err();
    assert!(matches!(&error, FetchError::Failed(_)), "{error:?}");
    assert!(other.authorizations().is_empty());
}

#[tokio::test]
async fn a_server_that_is_not_there_is_no_matter_of_access() {
    let library = Library::new();
    let git_dir = library.repo.path().join(".git");
    let server = HttpGitServer::start(&git_dir, Access::Public(header(TOKEN)));
    let (url, scope) = (server.url(), server.scope());
    drop(server);
    let auth = TokenAuth::new(&scope, TOKEN, None).unwrap();
    let error = fetch_from(&url, History::All, &auth, &library.copy()).await;
    assert!(matches!(error, Err(FetchError::Failed(_))), "{error:?}");
}

#[tokio::test]
async fn an_empty_repository_is_an_error() {
    let mut library = Library::new();
    library.repo = TempDir::new().unwrap();
    run_git(library.repo.path(), &["init", "-q"], DATE);
    let error = library.fetch(History::All).await.unwrap_err();
    let FetchError::Failed(why) = error else {
        panic!("{error:?}");
    };
    assert_eq!(why.as_str(), "it has no default branch with a commit");
}

#[test]
fn only_packs_are_moved() {
    let folder = TempDir::new().unwrap();
    let [from, to] = ["from", "to"].map(|name| folder.path().join(name));
    create(&from).unwrap();
    create(&to).unwrap();
    for name in [
        "pack-1.pack",
        "pack-1.idx",
        "pack-1.keep",
        "pack-1.rev",
        "tmp_pack_x",
    ] {
        std::fs::write(from.join("objects/pack").join(name), name).unwrap();
    }
    std::fs::write(from.join("objects/info/alternates"), "/elsewhere").unwrap();
    move_packs(&from, &to).unwrap();
    assert_eq!(files(&to), ["*.idx", "*.pack", "HEAD", "config"]);
}

#[test]
fn what_git_says_tells_a_refusal_from_the_rest() {
    for said in [
        // GitHub: a token that is wrong, one without access, one that the
        // organization does not let in
        "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
        "remote: Repository not found.\nfatal: repository 'https://github.com/a/b.git/' not found",
        "fatal: repository 'https://github.com/a/b.git/' not found",
        "fatal: Authentication failed for 'https://github.com/a/b.git/'",
        "fatal: unable to access 'https://github.com/a/b.git/': The requested URL returned error: 403",
    ] {
        assert!(is_refusal(said), "{said}");
    }
    for said in [
        "",
        "fatal: unable to access 'https://github.com/a/b.git/': Could not resolve host: github.com",
        "fatal: unable to access 'https://github.com/a/b.git/': The requested URL returned error: 500",
        "fatal: unable to access 'https://github.com/a/b.git/': CONNECT tunnel failed, response 403",
        "fatal: could not read Password for 'http://me@proxy.test:3128': terminal prompts disabled",
        "fatal: could not read Username for 'http://proxy.test:3128': terminal prompts disabled",
        "fatal: write error: No space left on device",
    ] {
        assert!(!is_refusal(said), "{said}");
    }
}

/// `count` hexadecimal digits.
fn object(digit: char) -> String {
    digit.to_string().repeat(40)
}

#[test]
fn only_wanted_names_with_an_object_are_read() {
    let [a, b, c] = ['a', 'b', 'c'].map(object);
    let listed = format!(
        "ref: refs/heads/dev\tHEAD\n{a}\tHEAD\n{a}\trefs/heads/dev\n{b}\trefs/heads/dev2\n\
         {b}\trefs/pull/1/head\n{b}\trefs/notes/refs/heads/dev\n{c}\trefs/tags/1\n\
         {a}\trefs/tags/1^{{}}\n--upload-pack=x\trefs/tags/2\nno tab\n"
    );
    let of = |history| Refs::read(listed.as_bytes(), history).unwrap();
    let all = of(History::All);
    assert_eq!(all.default, b"refs/heads/dev");
    let packed = format!("{a} refs/heads/dev\n{b} refs/heads/dev2\n{c} refs/tags/1\n");
    assert_eq!(String::from_utf8(all.packed()).unwrap(), packed);

    let fewer = of(History::DefaultBranchAndTags);
    let packed = format!("{a} refs/heads/dev\n{c} refs/tags/1\n");
    assert_eq!(String::from_utf8(fewer.packed()).unwrap(), packed);
    assert_eq!(fewer.commits(), format!("{a}\n{c}\n").into_bytes());
}

#[test]
fn each_object_is_wanted_once() {
    let a = object('a');
    let listed = format!("ref: refs/heads/m\tHEAD\n{a}\trefs/heads/m\n{a}\trefs/tags/1\n");
    let refs = Refs::read(listed.as_bytes(), History::All).unwrap();
    assert_eq!(refs.commits(), format!("{a}\n").into_bytes());
}

#[test]
fn a_list_without_its_default_branch_is_refused() {
    let a = object('a');
    for listed in [
        String::new(),
        // A detached HEAD, or an old server
        format!("{a}\tHEAD\n{a}\trefs/heads/m\n"),
        format!("ref: refs/heads/gone\tHEAD\n{a}\trefs/heads/m\n"),
        format!("ref: refs/tags/m\tHEAD\n{a}\trefs/tags/m\n"),
    ] {
        assert_eq!(
            Refs::read(listed.as_bytes(), History::All),
            None,
            "{listed}"
        );
    }
}

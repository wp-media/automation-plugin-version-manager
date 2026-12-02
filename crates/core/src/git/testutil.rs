//! Shared test helpers for git modules (compiled only for tests).
//!
//! Builds real local git repositories that tests query through `file://`
//! URLs — exercising the same transport code paths as a network remote,
//! with zero network access.

use tempfile::TempDir;

/// Run a git command in `dir` with deterministic identity/dates and
/// signing disabled; panics with stderr on failure.
pub(crate) fn git(dir: &std::path::Path, args: &[&str], date: &str) {
    let out = crate::git::command()
        .args([
            "-c",
            "user.email=test@test",
            "-c",
            "user.name=test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_AUTHOR_DATE", date)
        .current_dir(dir)
        .output()
        .expect("git must be runnable in tests");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Build a git repo with dated commits/tags for remote-resolution tests.
///
/// Layout:
/// - commit c1 (2024-01) tagged `v1.0.0` (lightweight)
/// - commit c2 (2024-06) tagged `v2.0.0-beta1` (annotated, 2024-06-02)
/// - commit c3 (2025-01) tagged `v2.0.0` (annotated, 2025-01-02)
/// - branches `main` (default) and `feature/x`
pub(crate) fn make_remote_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let path = dir.path();

    git(
        path,
        &["init", "--quiet", "--initial-branch=main"],
        "2024-01-01T10:00:00",
    );
    std::fs::write(path.join("f"), "one").unwrap();
    git(path, &["add", "f"], "2024-01-01T10:00:00");
    git(path, &["commit", "-qm", "c1"], "2024-01-01T10:00:00");
    git(path, &["tag", "v1.0.0"], "2024-01-01T10:00:00");

    std::fs::write(path.join("f"), "two").unwrap();
    git(path, &["add", "f"], "2024-06-01T10:00:00");
    git(path, &["commit", "-qm", "c2"], "2024-06-01T10:00:00");
    git(
        path,
        &["tag", "-a", "v2.0.0-beta1", "-m", "beta"],
        "2024-06-02T10:00:00",
    );

    std::fs::write(path.join("f"), "three").unwrap();
    git(path, &["add", "f"], "2025-01-01T10:00:00");
    git(path, &["commit", "-qm", "c3"], "2025-01-01T10:00:00");
    git(
        path,
        &["tag", "-a", "v2.0.0", "-m", "stable"],
        "2025-01-02T10:00:00",
    );

    git(path, &["branch", "feature/x"], "2025-01-02T10:00:00");

    dir
}

/// `file://` URL for a local repo — forces the real git transport, exactly
/// like talking to a network remote. Valid on every platform (see
/// [`file_url_for`]).
pub(crate) fn file_url(dir: &TempDir) -> String {
    file_url_for(&dir.path().to_string_lossy(), cfg!(windows))
}

/// `file://` URL for the absolute local `path`, in Windows form when
/// `windows` is set (a parameter, so both forms are unit-tested anywhere).
///
/// - Unix: `/tmp/x` → `file:///tmp/x`.
/// - Windows: separators become `/`; a drive path gains the leading `/` of
///   an empty host: `C:\tmp\x` → `file:///C:/tmp/x`; a UNC path keeps its
///   `//server` in the path, because git ignores a `file://` URL's host:
///   `\\srv\share\x` → `file:////srv/share/x`. Verbatim prefixes are
///   dropped first: `\\?\C:\x` → `file:///C:/x`,
///   `\\?\UNC\srv\share` → `file:////srv/share`.
///
/// Git percent-decodes a `file://` path, so a literal `%` is written `%25`;
/// nothing else needs encoding for git (it takes other characters as-is).
pub(crate) fn file_url_for(path: &str, windows: bool) -> String {
    let path = path.replace('%', "%25");
    if !windows {
        return format!("file://{path}");
    }
    let path = strip_verbatim_prefix(&path).replace('\\', "/");
    if path.starts_with("//") {
        return format!("file://{path}");
    }
    format!("file:///{}", path.trim_start_matches('/'))
}

/// `path` without a Windows verbatim prefix: `\\?\UNC\srv\share` →
/// `\\srv\share`, `\\?\C:\x` → `C:\x`; any other path unchanged.
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

/// Run a git command in `dir` and return its trimmed stdout; panics with
/// stderr on failure. For reading state (`rev-parse`, `remote get-url`)
/// that tests assert against.
pub(crate) fn git_stdout(dir: &std::path::Path, args: &[&str]) -> String {
    let out = crate::git::command()
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must be runnable in tests");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Commit a change to `f` in `dir` so the repo gains a new tip, returning the
/// new commit's full SHA. Used to make an "origin" move ahead of a clone.
pub(crate) fn commit_change(dir: &std::path::Path, contents: &str, date: &str) -> String {
    std::fs::write(dir.join("f"), contents).unwrap();
    git(dir, &["add", "f"], date);
    git(dir, &["commit", "-qm", contents], date);
    git_stdout(dir, &["rev-parse", "HEAD"])
}

/// Build a git repo whose tags are exactly `tags` (in creation order, one
/// dated commit each, lightweight). An empty slice yields a repo with one
/// commit and no tags. Used to probe tag-keyword edge cases.
pub(crate) fn make_repo_with_tags(tags: &[&str]) -> TempDir {
    assert!(tags.len() <= 11, "one tag per month of 2024 (Feb..Dec)");
    let dir = TempDir::new().unwrap();
    let path = dir.path();
    git(
        path,
        &["init", "--quiet", "--initial-branch=main"],
        "2024-01-01T10:00:00",
    );
    commit_change(path, "base", "2024-01-01T10:00:00");
    for (i, tag) in tags.iter().enumerate() {
        // One month apart so `--sort=-creatordate` order is unambiguous.
        let date = format!("2024-{:02}-01T10:00:00", i + 2);
        commit_change(path, tag, &date);
        git(path, &["tag", tag], &date);
    }
    dir
}

/// A bare copy of [`make_remote_repo`]: an origin shaped like GitHub's
/// (no work tree), for refs such as `refs/pull/<N>/head`.
pub(crate) fn make_bare_remote_repo() -> TempDir {
    let source = make_remote_repo();
    let dir = TempDir::new().unwrap();
    git(
        dir.path(),
        &["clone", "--quiet", "--bare", &file_url(&source), "."],
        "2025-01-01T00:00:00",
    );
    dir
}

/// Point `refs/pull/<number>/head` of `repo` (bare or not) at a new commit
/// on top of `main` that no branch contains, like a fork PR's head on
/// GitHub. Each `message` yields a distinct commit.
///
/// # Returns
///
/// The new commit's full SHA.
pub(crate) fn set_pull_head(repo: &std::path::Path, number: u64, message: &str) -> String {
    let date = "2025-03-01T10:00:00";
    let out = crate::git::command()
        .args(["commit-tree", "-p", "main", "-m", message, "main^{tree}"])
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .current_dir(repo)
        .output()
        .expect("git must be runnable in tests");
    assert!(
        out.status.success(),
        "git commit-tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    git(
        repo,
        &["update-ref", &format!("refs/pull/{number}/head"), &sha],
        date,
    );
    sha
}

/// The files under `dir` (recursively) whose bytes contain `needle`.
/// Used to prove a secret was written nowhere.
pub(crate) fn files_containing(dir: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            for entry in std::fs::read_dir(&path).unwrap() {
                pending.push(entry.unwrap().path());
            }
        } else if let Ok(bytes) = std::fs::read(&path)
            && bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        {
            found.push(path);
        }
    }
    found
}

/// Who an [`HttpGitServer`] serves, modelled on GitHub over HTTPS.
pub(crate) enum Access {
    /// A private repository: only requests carrying exactly this
    /// `Authorization` header are served.
    Private(String),
    /// A public repository: anonymous requests are served, and so are
    /// requests with exactly this header; any other `Authorization` header is
    /// refused, as GitHub refuses a bad token even on a public repository.
    Public(String),
    /// Every request is answered `301` to this base URL plus the request's
    /// path and query.
    RedirectTo(String),
}

impl Access {
    /// Whether a request carrying `headers` (its `Authorization` values) is
    /// served; never true for a redirect.
    fn admits(&self, headers: &[String]) -> bool {
        match self {
            Self::Private(good) => headers == std::slice::from_ref(good),
            Self::Public(good) => headers.is_empty() || headers == std::slice::from_ref(good),
            Self::RedirectTo(_) => false,
        }
    }
}

/// A dumb-HTTP git server on loopback serving one repository's git dir at
/// `/repo.git`, recording every request's `Authorization` headers — so token
/// authentication runs end to end through a real `git` with no network.
///
/// Requests are served one at a time; refused ones get `401` and a Basic
/// challenge (see [`Access`]). Run `git update-server-info` in the served
/// repository after changing its refs (dumb HTTP reads `info/refs`).
pub(crate) struct HttpGitServer {
    /// Bound loopback address.
    addr: std::net::SocketAddr,
    /// Every `Authorization` header of every request, per request, in order.
    seen: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    /// Asks the serving thread to exit.
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The serving thread, joined on drop.
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HttpGitServer {
    /// Starts serving `git_dir` (a bare repository or a work tree's `.git`;
    /// `update-server-info` is run in it unless `access` redirects).
    pub(crate) fn start(git_dir: &std::path::Path, access: Access) -> Self {
        use std::sync::atomic::Ordering;
        if !matches!(access, Access::RedirectTo(_)) {
            git(git_dir, &["update-server-info"], "2025-01-01T00:00:00");
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let root = git_dir.to_path_buf();
        let (thread_seen, thread_stop) = (seen.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    serve_dumb_http(stream, &root, &access, &thread_seen);
                }
            }
        });
        Self {
            addr,
            seen,
            stop,
            thread: Some(thread),
        }
    }

    /// The repository's URL: `http://127.0.0.1:<port>/repo.git`.
    pub(crate) fn url(&self) -> String {
        format!("http://{}/repo.git", self.addr)
    }

    /// The URL prefix a token's auth header must be scoped to.
    pub(crate) fn scope(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// Every `Authorization` header of every request so far, per request.
    pub(crate) fn authorizations(&self) -> Vec<Vec<String>> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for HttpGitServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        // Wake the blocking `accept` so the thread sees the flag.
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Answers one HTTP request on `stream` per `access` from the files of
/// `root` (see [`HttpGitServer`]), recording its `Authorization` headers.
fn serve_dumb_http(
    mut stream: std::net::TcpStream,
    root: &std::path::Path,
    access: &Access,
    seen: &std::sync::Mutex<Vec<Vec<String>>>,
) {
    use std::io::{BufRead, Write};
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut authorizations = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
        {
            authorizations.push(value.trim().to_string());
        }
    }
    seen.lock().unwrap().push(authorizations.clone());

    let target = request_line.split_whitespace().nth(1).unwrap_or_default();
    let (status, body) = match access {
        Access::RedirectTo(base) => (
            format!("301 Moved Permanently\r\nLocation: {base}{target}"),
            Vec::new(),
        ),
        _ if !access.admits(&authorizations) => (
            "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"".to_string(),
            Vec::new(),
        ),
        _ => serve_file(root, target),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
}

/// The status line and body for request `target` (`/repo.git/<file>`) from
/// the files of `root`; `..` components are refused.
fn serve_file(root: &std::path::Path, target: &str) -> (String, Vec<u8>) {
    let path = target.split('?').next().unwrap_or_default();
    let file = path
        .strip_prefix("/repo.git/")
        .filter(|rest| !rest.split('/').any(|part| part == ".."))
        .and_then(|rest| std::fs::read(root.join(rest)).ok());
    match file {
        Some(bytes) => ("200 OK".to_string(), bytes),
        None => ("404 Not Found".to_string(), Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_for_unix_prefixes_the_absolute_path() {
        assert_eq!(file_url_for("/tmp/.tmpAb1", false), "file:///tmp/.tmpAb1");
    }

    #[test]
    fn file_url_for_windows_drive_path_uses_slashes_and_an_empty_host() {
        assert_eq!(
            file_url_for(r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpprnJ4b", true),
            "file:///C:/Users/RUNNER~1/AppData/Local/Temp/.tmpprnJ4b"
        );
        // Already-forward-slashed input gives the same URL.
        assert_eq!(file_url_for("C:/t/x", true), "file:///C:/t/x");
    }

    #[test]
    fn file_url_for_windows_unc_path_keeps_the_server_in_the_path() {
        // Git drops a `file://` host, so the server must stay in the path.
        assert_eq!(file_url_for(r"\\srv\share\x", true), "file:////srv/share/x");
    }

    #[test]
    fn file_url_for_windows_drops_verbatim_prefixes() {
        assert_eq!(file_url_for(r"\\?\C:\t\x", true), "file:///C:/t/x");
        assert_eq!(
            file_url_for(r"\\?\UNC\srv\share\x", true),
            "file:////srv/share/x"
        );
    }

    #[test]
    fn strip_verbatim_prefix_leaves_plain_paths_unchanged() {
        for path in [r"C:\t", r"\\srv\share", "/tmp/x"] {
            assert_eq!(strip_verbatim_prefix(path), path);
        }
    }

    #[test]
    fn file_url_for_escapes_percent_signs_git_would_decode() {
        assert_eq!(file_url_for("/t/a%41", false), "file:///t/a%2541");
        assert_eq!(file_url_for(r"C:\a%41", true), "file:///C:/a%2541");
    }

    #[test]
    fn file_url_reaches_a_real_repo_through_git() {
        // The real helper on this platform: git must accept the URL.
        let repo = make_remote_repo();
        let refs = git_stdout(repo.path(), &["ls-remote", &file_url(&repo)]);
        assert!(refs.contains("refs/heads/main"), "{refs}");
    }
}

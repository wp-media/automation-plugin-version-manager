//! A fake GitHub API for tests: a local HTTP server that answers each
//! request with one status and GitHub's error body
//! ([`client_answering`]), or by route ([`client_routes`]), so the
//! client's real handling (octocrab's parsing,
//! [`super::client::pr_fetch_error`]) runs without the network. A
//! [`FakeGitHub`] started directly also tells what was sent to it.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};

use super::GitHubClient;

/// One answer of [`client_routes`]: the exact request target (path and
/// query, e.g. `/repos/o/r`), the HTTP status, and the JSON body.
pub(crate) type Route<'a> = (&'a str, u16, &'a str);

/// The JSON of release `v1.0.0` of `test/repo`, with the asset `plugin.zip`.
pub(crate) const RELEASE: &str = r#"{
    "url": "https://api.github.com/repos/test/repo/releases/1",
    "html_url": "https://github.com/test/repo/releases/tag/v1.0.0",
    "assets_url": "https://api.github.com/repos/test/repo/releases/1/assets",
    "upload_url": "https://api.github.com/repos/test/repo/releases/1/assets",
    "id": 1, "node_id": "R1", "tag_name": "v1.0.0", "target_commitish": "main",
    "draft": false, "prerelease": false,
    "assets": [{
        "url": "https://api.github.com/repos/test/repo/releases/assets/77",
        "browser_download_url": "https://github.com/test/repo/plugin.zip",
        "id": 77, "node_id": "A77", "name": "plugin.zip", "state": "uploaded",
        "content_type": "application/zip", "size": 5, "download_count": 0,
        "created_at": "2025-01-01T00:00:00Z", "updated_at": "2025-01-01T00:00:00Z"
    }]
}"#;

/// An HTTP answer with a JSON body.
pub(crate) struct Answer {
    /// The status.
    status: u16,
    /// The body.
    body: String,
    /// The `Location` header, for a redirect.
    location: Option<String>,
}

impl Answer {
    /// `status` with the JSON `body`.
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            location: None,
        }
    }

    /// `status` with GitHub's error body.
    pub(crate) fn error(status: u16) -> Self {
        Self::json(status, error_body(status))
    }

    /// A permanent redirect to `location`, as for a renamed repository.
    pub(crate) fn redirect(location: &str) -> Self {
        Self {
            location: Some(location.to_owned()),
            ..Self::error(301)
        }
    }
}

/// What the fake keeps of a request.
struct Request {
    /// The path and query of the request line; empty if there is none.
    target: String,
    /// The values of its `Authorization` headers.
    authorizations: Vec<String>,
}

/// GitHub's error body for `status`, as every [`client_answering`] answer
/// carries it.
///
/// # Arguments
///
/// * `status` - The HTTP status answered
fn error_body(status: u16) -> String {
    format!(
        r#"{{"message":"fake status {status}","documentation_url":"https://docs.github.com/rest"}}"#
    )
}

/// Read one HTTP request head from `reader`.
///
/// # Arguments
///
/// * `reader` - The accepted connection, buffered
fn read_request(reader: &mut impl BufRead) -> std::io::Result<Request> {
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut authorizations = Vec::new();
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 && line != "\r\n" {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
        {
            authorizations.push(value.trim().to_owned());
        }
        line.clear();
    }
    let target = request_line.split_whitespace().nth(1).unwrap_or_default();
    Ok(Request {
        target: target.to_owned(),
        authorizations,
    })
}

/// Write `answer` as an HTTP response; the connection closes when `stream`
/// drops.
///
/// # Arguments
///
/// * `stream` - The accepted connection
/// * `answer` - The answer
fn respond(mut stream: TcpStream, answer: &Answer) -> std::io::Result<()> {
    let Answer {
        status,
        body,
        location,
    } = answer;
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n",
        body.len()
    )?;
    if let Some(location) = location {
        write!(stream, "Location: {location}\r\n")?;
    }
    write!(stream, "\r\n{body}")?;
    stream.flush()
}

/// The status and body for a request to `target`: the route with exactly
/// that target, else 404 with GitHub's error body.
///
/// # Arguments
///
/// * `routes` - The routes served
/// * `target` - The request target
fn route_answer(routes: &[(String, u16, String)], target: &str) -> (u16, String) {
    routes
        .iter()
        .find(|(path, _, _)| path == target)
        .map_or_else(
            || (404, error_body(404)),
            |(_, status, body)| (*status, body.clone()),
        )
}

/// A server on a local port, on a thread that lives until the test process
/// ends.
pub(crate) struct FakeGitHub {
    /// Its API root.
    url: String,
    /// The `Authorization` headers of each request so far, in order.
    authorizations: Arc<Mutex<Vec<Vec<String>>>>,
}

impl FakeGitHub {
    /// Serve every connection to a new local port with `answer`.
    ///
    /// # Arguments
    ///
    /// * `answer` - The answer for a request target
    pub(crate) fn start(answer: impl Fn(&str) -> Answer + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local port");
        let address = listener.local_addr().expect("local address");
        let authorizations = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&authorizations);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                // A client that hung up early is no reason to stop serving.
                let Ok(request) = read_request(&mut reader) else {
                    continue;
                };
                // Before the answer, so a client that has it finds the entry.
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request.authorizations);
                let _ = respond(reader.into_inner(), &answer(&request.target));
            }
        });
        Self {
            url: format!("http://{address}/"),
            authorizations,
        }
    }

    /// Its API root, with a trailing `/`.
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// The values of the `Authorization` headers of each request answered so
    /// far, in order.
    pub(crate) fn authorizations(&self) -> Vec<Vec<String>> {
        self.authorizations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A client of it without a token.
    fn anonymous_client(&self) -> GitHubClient {
        GitHubClient::anonymous_at(&self.url).expect("a client")
    }
}

/// A client whose GitHub answers every request with `status` and GitHub's
/// error body (`message`: `fake status <status>`).
///
/// # Arguments
///
/// * `status` - The HTTP status every request gets
pub(crate) fn client_answering(status: u16) -> GitHubClient {
    FakeGitHub::start(move |_| Answer::error(status)).anonymous_client()
}

/// A client whose GitHub answers a request whose target is exactly a
/// route's with that route's status and JSON body, and any other request
/// with 404 and GitHub's error body.
///
/// # Arguments
///
/// * `routes` - The `(target, status, json)` answers
pub(crate) fn client_routes(routes: &[Route<'_>]) -> GitHubClient {
    let routes: Vec<(String, u16, String)> = routes
        .iter()
        .map(|(path, status, body)| ((*path).to_owned(), *status, (*body).to_owned()))
        .collect();
    FakeGitHub::start(move |target| {
        let (status, body) = route_answer(&routes, target);
        Answer::json(status, body)
    })
    .anonymous_client()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_request_takes_the_target_and_every_authorization_header() {
        let read = |mut head: &[u8]| read_request(&mut head).expect("readable");
        let request = read(
            b"GET /a?b=c HTTP/1.1\r\nHost: x\r\nauthorization: Bearer 1\r\n\
              X-Authorization: no\r\nAUTHORIZATION:  Bearer 2 \r\n\r\nAuthorization: body",
        );
        assert_eq!(request.target, "/a?b=c");
        assert_eq!(request.authorizations, ["Bearer 1", "Bearer 2"]);

        let empty = read(b"");
        assert_eq!(empty.target, "");
        assert!(empty.authorizations.is_empty());
    }

    #[test]
    fn route_answer_matches_the_exact_target_else_404() {
        let routes = vec![
            ("/repos/o/r".to_owned(), 200, "{}".to_owned()),
            (
                "/repos/o/x".to_owned(),
                403,
                r#"{"message":"no"}"#.to_owned(),
            ),
        ];
        assert_eq!(route_answer(&routes, "/repos/o/r"), (200, "{}".to_owned()));
        assert_eq!(route_answer(&routes, "/repos/o/x").0, 403);
        for other in ["/repos/o/r/", "/repos/O/r", "/repos/o/r?x=1", ""] {
            assert_eq!(
                route_answer(&routes, other),
                (404, error_body(404)),
                "{other}"
            );
        }
    }
}

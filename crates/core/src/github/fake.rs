//! A fake GitHub API for tests: a local HTTP server that answers each
//! request with one status and GitHub's error body
//! ([`client_answering`]), or by route ([`client_routes`]), so the
//! client's real handling (octocrab's parsing,
//! [`super::client::pr_fetch_error`]) runs without the network.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};

use super::GitHubClient;

/// One answer of [`client_routes`]: the exact request target (path and
/// query, e.g. `/repos/o/r`), the HTTP status, and the JSON body.
pub(crate) type Route<'a> = (&'a str, u16, &'a str);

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

/// Read one HTTP request head from `reader` and return its target (the
/// path and query of the request line; empty if there is none).
///
/// # Arguments
///
/// * `reader` - The accepted connection, buffered
fn read_target(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Skip the headers; the fake needs none of them.
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 && line != "\r\n" {
        line.clear();
    }
    Ok(request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned())
}

/// Write an HTTP response with `status` and the JSON `body`; the
/// connection closes when `stream` drops.
///
/// # Arguments
///
/// * `stream` - The accepted connection
/// * `status` - The HTTP status to answer
/// * `body` - The JSON body
fn respond(mut stream: TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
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

/// Serve every connection to a new local port with `answer` (request
/// target → status and body), on a thread that lives until the test
/// process ends, and return a client of that server.
///
/// # Arguments
///
/// * `answer` - The status and body for a request target
fn serve(answer: impl Fn(&str) -> (u16, String) + Send + 'static) -> GitHubClient {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    let address = listener.local_addr().expect("local address");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            // A client that hung up early is no reason to stop serving.
            let Ok(target) = read_target(&mut reader) else {
                continue;
            };
            let (status, body) = answer(&target);
            let _ = respond(reader.into_inner(), status, &body);
        }
    });
    GitHubClient::anonymous_at(&format!("http://{address}/")).expect("a client")
}

/// A client whose GitHub answers every request with `status` and GitHub's
/// error body (`message`: `fake status <status>`).
///
/// # Arguments
///
/// * `status` - The HTTP status every request gets
pub(crate) fn client_answering(status: u16) -> GitHubClient {
    serve(move |_| (status, error_body(status)))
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
    serve(move |target| route_answer(&routes, target))
}

#[cfg(test)]
mod tests {
    use super::*;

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

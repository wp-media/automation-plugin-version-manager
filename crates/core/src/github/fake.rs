//! A fake GitHub API for tests: a local HTTP server that answers every
//! request with one status and GitHub's error body, so the client's real
//! error handling (octocrab's parsing, [`super::client::pr_fetch_error`])
//! runs without the network.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};

use super::GitHubClient;

/// Answer one HTTP request on `stream` with `status` and a GitHub error
/// body (`message`), then close the connection.
///
/// # Arguments
///
/// * `stream` - The accepted connection
/// * `status` - The HTTP status to answer
fn answer(stream: TcpStream, status: u16) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    // Read the request head; the fake needs none of it.
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 && line != "\r\n" {
        line.clear();
    }
    let body = format!(
        r#"{{"message":"fake status {status}","documentation_url":"https://docs.github.com/rest"}}"#
    );
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// A client whose GitHub answers every request with `status`. The server
/// thread lives until the test process ends.
///
/// # Arguments
///
/// * `status` - The HTTP status every request gets
pub(crate) fn client_answering(status: u16) -> GitHubClient {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local port");
    let address = listener.local_addr().expect("local address");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // A client that hung up early is no reason to stop serving.
            let _ = answer(stream, status);
        }
    });
    GitHubClient::anonymous_at(&format!("http://{address}/")).expect("a client")
}

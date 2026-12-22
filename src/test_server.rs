//! A minimal HTTP server for tests: answers requests with canned replies.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

/// Formats a raw HTTP reply. Each line of `headers` must end in `\r\n`.
pub fn reply(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
}

/// Answers one request per reply, in order, then stops. Returns the server's
/// `/api/data` URL and the raw requests as they arrive.
pub fn start(replies: Vec<String>) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/data", listener.local_addr().unwrap());
    let (sender, requests) = channel();
    thread::spawn(move || {
        for reply in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut request).unwrap(), 0, "request cut off");
            }
            let length = request
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, value)| value.trim().parse().unwrap());
            reader.take(length).read_to_string(&mut request).unwrap();
            // Fails if the test is no longer interested in the requests.
            let _ = sender.send(request);
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    (url, requests)
}

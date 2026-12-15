//! Which request failures the replication client retries.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use osmic_repl::{ClientOptions, ReplicationClient};

/// A server that answers every connection with `respond(stream)` (after
/// reading the request head); returns its base URL and a request counter.
fn serve(
    respond: impl Fn(&mut std::net::TcpStream) + Send + Sync + 'static,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let respond = Arc::new(respond);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            counter.fetch_add(1, Ordering::SeqCst);
            let respond = Arc::clone(&respond);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                respond(&mut stream);
            });
        }
    });
    (format!("http://{addr}"), count)
}

fn client(base: &str) -> ReplicationClient {
    let mut options = ClientOptions::default().allow_http(true).attempts(3);
    options.retry_delay = Duration::ZERO;
    ReplicationClient::new(base, options).expect("client")
}

#[test]
fn permanent_failures_are_not_retried() {
    // A redirect loop ends in TooManyRedirects, which no retry can fix.
    let (base, count) = serve(|s| {
        let _ = write!(
            s,
            "HTTP/1.1 302 Found\r\nLocation: /state.txt\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    });
    client(&base).latest_state().expect_err("must fail");
    // One attempt: the initial request plus at most 5 redirects.
    assert!(
        count.load(Ordering::SeqCst) <= 6,
        "{}",
        count.load(Ordering::SeqCst)
    );
}

#[test]
fn dropped_connections_are_retried() {
    let (base, count) = serve(|_| {});
    client(&base).latest_state().expect_err("must fail");
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[test]
fn server_errors_are_retried() {
    let (base, count) = serve(|s| {
        let _ = write!(
            s,
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    });
    client(&base).latest_state().expect_err("must fail");
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[test]
fn urls_with_credentials_are_refused() {
    for url in [
        "https://user:pass@example.org/replication/",
        "https://user@example.org/",
        "HTTPS://u:p@example.org",
        "http://user:pass@example.org/",
    ] {
        let err = ReplicationClient::new(url, ClientOptions::default())
            .err()
            .unwrap_or_else(|| panic!("{url} accepted"));
        assert!(
            matches!(err, osmic_repl::ReplError::UrlCredentials),
            "{url}"
        );
        assert!(
            !err.to_string().contains("example.org"),
            "message leaks: {err}"
        );
    }
    // An `@` after the host is part of the path.
    assert!(ReplicationClient::new("https://example.org/a@b/", ClientOptions::default()).is_ok());
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The wake call (router.md section 5.1): `POST /internal/v1/computes/{compute_id}:wake` on `platformd`'s
//! program-internal Unix socket, the listener the table stream comes from, body `{name, source_addr,
//! router_id}`.
//!
//! | Answer | [`Answer`] | The router |
//! |---|---|---|
//! | `202` | [`Answer::Starting`] | holds the connection (section 5.2) |
//! | `409` | [`Answer::Refused`] | closes every connection held for the name |
//! | `429` | [`Answer::Limited`] | closes (guard 2 at the manager, over all copies) |
//! | timeout, `5xx`, no connection | [`Answer::Failed`] after one retry 1 s later ([`wake`]) | closes |
//!
//! Any other status is [`Answer::Failed`] too, with no retry: the manager answered, and asking again would
//! give the same. The manager makes the call idempotent per compute for 30 s, so the retry and the other
//! copies' calls start the compute once. Only the status is read; the body of the answer is not.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::net::UnixStream;

/// The path's prefix; the compute id and `:wake` follow.
pub const PATH_PREFIX: &str = "/internal/v1/computes/";
/// The longest one attempt takes, connect included.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The pause before the one retry.
pub const RETRY_PAUSE: Duration = Duration::from_secs(1);
/// The longest compute id put in a path.
pub const MAX_ID: usize = 128;

/// What the manager answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// `202`: the compute is starting; hold.
    Starting,
    /// `409`: the start gate refused; close every held connection for the name.
    Refused,
    /// `429`: the manager's count of wakes over all copies is reached; close.
    Limited,
    /// No answer in time, a `5xx`, no connection, another status, or an id that cannot be put in a path.
    Failed,
}

impl Answer {
    /// The counter's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Starting => "wake_starting",
            Self::Refused => "wake_refused",
            Self::Limited => "wake_limited",
            Self::Failed => "wake_failed",
        }
    }

    /// The `answer` label of `krishiv.router.wakes` (router.md section 11).
    #[must_use]
    pub const fn answer_label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Refused => "refused",
            Self::Limited => "limited",
            Self::Failed => "failed",
        }
    }
}

/// One wake to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeCall<'a> {
    /// The compute, from the table's row.
    pub compute_id: &'a str,
    /// The server name the client asked for.
    pub name: &'a str,
    /// The client's address (after any PROXY header).
    pub source: IpAddr,
    /// This router copy.
    pub router_id: &'a str,
}

#[derive(Serialize)]
struct Body<'a> {
    name: &'a str,
    source_addr: String,
    router_id: &'a str,
}

/// Whether `id` goes into the path as it is: 1 to [`MAX_ID`] ASCII letters, digits, `-` and `_`.
#[must_use]
pub fn path_safe(id: &str) -> bool {
    (1..=MAX_ID).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What one status means; `None` is a status worth one retry (a `5xx`).
fn read_status(status: StatusCode) -> Option<Answer> {
    match status {
        StatusCode::ACCEPTED => Some(Answer::Starting),
        StatusCode::CONFLICT => Some(Answer::Refused),
        StatusCode::TOO_MANY_REQUESTS => Some(Answer::Limited),
        s if s.is_server_error() => None,
        _ => Some(Answer::Failed),
    }
}

/// Posts a JSON `body` to `path` on the Unix `socket`; `None` is no answer within `timeout`.
pub(crate) async fn post(
    socket: &Path,
    path: &str,
    body: Vec<u8>,
    timeout: Duration,
) -> Option<StatusCode> {
    let exchange = async {
        let stream = UnixStream::connect(socket).await.ok()?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .ok()?;
        let driver = tokio::spawn(async move {
            let _closed = connection.await;
        });
        let request = Request::post(path)
            .header(header::HOST, "platformd")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)))
            .ok()?;
        let answer = sender.send_request(request).await.ok().map(|r| r.status());
        driver.abort();
        answer
    };
    tokio::time::timeout(timeout, exchange).await.ok().flatten()
}

/// One attempt; `None` is a failure worth one retry (timeout, `5xx`, no connection).
async fn attempt(socket: &Path, call: &WakeCall<'_>, timeout: Duration) -> Option<Answer> {
    let body = serde_json::to_vec(&Body {
        name: call.name,
        source_addr: call.source.to_canonical().to_string(),
        router_id: call.router_id,
    })
    .ok()?;
    let path = format!("{PATH_PREFIX}{}:wake", call.compute_id);
    read_status(post(socket, &path, body, timeout).await?)
}

/// Asks the manager to start the compute: one attempt within `timeout`, and after a timeout, a `5xx` or no
/// connection, one more after `pause`.
pub async fn wake(
    socket: &Path,
    call: &WakeCall<'_>,
    timeout: Duration,
    pause: Duration,
) -> Answer {
    if !path_safe(call.compute_id) {
        return Answer::Failed;
    }
    if let Some(answer) = attempt(socket, call, timeout).await {
        return answer;
    }
    tokio::time::sleep(pause).await;
    attempt(socket, call, timeout)
        .await
        .unwrap_or(Answer::Failed)
}

#[cfg(test)]
mod tests {
    //! Tests of the wake call against a fake manager on a Unix socket that reads the request and writes HTTP/1.1
    //! by hand, so a test can answer any status or stay silent.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]

    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Self(crate::tests::test_dir("wake"))
        }

        fn socket(&self) -> PathBuf {
            self.0.join("p.sock")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What the fake manager does with one connection.
    #[derive(Clone, Copy)]
    enum Reply {
        Status(u16),
        /// Reads the request and never answers.
        Silent,
    }

    /// Reads one request: the head and a `content-length` body.
    async fn read_request(socket: &mut tokio::net::UnixStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            assert_ne!(n, 0, "the client closed before a whole request");
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(str::to_owned)
                    })
                    .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                if buf.len() >= end + 4 + len {
                    return text;
                }
            }
        }
    }

    /// The fake manager: each accepted connection takes the next reply, in a task of its own, so a silent reply
    /// does not hold up the next connection. Dropping it stops the listener.
    struct Server {
        seen: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Server {
        /// The requests seen so far, in order of arrival.
        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn serve(path: &Path, replies: Vec<Reply>) -> Server {
        let listener = UnixListener::bind(path).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            for reply in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let request = read_request(&mut socket).await;
                    log.lock().unwrap().push(request);
                    match reply {
                        Reply::Status(s) => {
                            let head = format!("HTTP/1.1 {s} X\r\ncontent-length: 0\r\n\r\n");
                            socket.write_all(head.as_bytes()).await.unwrap();
                            let _ = socket.shutdown().await;
                        }
                        Reply::Silent => tokio::time::sleep(Duration::from_secs(5)).await,
                    }
                });
            }
        });
        Server { seen, task }
    }

    const fn call(source: IpAddr) -> WakeCall<'static> {
        WakeCall {
            compute_id: "cmp_01H-x",
            name: "abc123.ws.example.test",
            source,
            router_id: "router-a",
        }
    }

    const SHORT: Duration = Duration::from_millis(300);
    const PAUSE: Duration = Duration::from_millis(20);

    async fn ask(replies: Vec<Reply>, source: IpAddr) -> (Answer, Vec<String>) {
        let dir = Dir::new();
        let server = serve(&dir.socket(), replies);
        let answer = wake(&dir.socket(), &call(source), SHORT, PAUSE).await;
        (answer, server.seen())
    }

    #[tokio::test]
    async fn accepted_is_starting_and_the_request_is_the_spec_s() {
        let dir = Dir::new();
        let server = serve(&dir.socket(), vec![Reply::Status(202)]);
        let answer = wake(
            &dir.socket(),
            &call(Ipv4Addr::new(192, 0, 2, 7).into()),
            SHORT,
            PAUSE,
        )
        .await;
        assert_eq!(answer, Answer::Starting);
        let seen = server.seen();
        assert_eq!(seen.len(), 1);
        let request = &seen[0];
        assert!(
            request.starts_with("POST /internal/v1/computes/cmp_01H-x:wake HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: application/json")
        );
        let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"name": "abc123.ws.example.test", "source_addr": "192.0.2.7", "router_id": "router-a"})
        );
    }

    #[tokio::test]
    async fn a_mapped_ipv6_source_is_sent_in_ipv4_form() {
        let mapped = Ipv4Addr::new(198, 51, 100, 1).to_ipv6_mapped();
        let (answer, seen) = ask(vec![Reply::Status(202)], mapped.into()).await;
        assert_eq!(answer, Answer::Starting);
        assert!(
            seen[0].contains("\"source_addr\":\"198.51.100.1\""),
            "{}",
            seen[0]
        );
        let (_, seen) = ask(vec![Reply::Status(202)], Ipv6Addr::LOCALHOST.into()).await;
        assert!(seen[0].contains("\"source_addr\":\"::1\""), "{}", seen[0]);
    }

    #[tokio::test]
    async fn refused_and_limited_are_not_retried() {
        let source = Ipv4Addr::LOCALHOST.into();
        let (answer, seen) = ask(vec![Reply::Status(409), Reply::Status(202)], source).await;
        assert_eq!((answer, seen.len()), (Answer::Refused, 1));
        let (answer, seen) = ask(vec![Reply::Status(429), Reply::Status(202)], source).await;
        assert_eq!((answer, seen.len()), (Answer::Limited, 1));
    }

    #[tokio::test]
    async fn another_status_fails_without_a_retry() {
        let (answer, seen) = ask(
            vec![Reply::Status(404), Reply::Status(202)],
            Ipv4Addr::LOCALHOST.into(),
        )
        .await;
        assert_eq!((answer, seen.len()), (Answer::Failed, 1));
    }

    #[tokio::test]
    async fn a_5xx_is_retried_once() {
        let source = Ipv4Addr::LOCALHOST.into();
        let (answer, seen) = ask(vec![Reply::Status(503), Reply::Status(202)], source).await;
        assert_eq!((answer, seen.len()), (Answer::Starting, 2));
        let (answer, seen) = ask(
            vec![Reply::Status(500), Reply::Status(502), Reply::Status(202)],
            source,
        )
        .await;
        assert_eq!((answer, seen.len()), (Answer::Failed, 2));
    }

    #[tokio::test]
    async fn a_timeout_is_retried_once_after_the_pause() {
        let dir = Dir::new();
        let server = serve(&dir.socket(), vec![Reply::Silent, Reply::Status(409)]);
        let started = tokio::time::Instant::now();
        let answer = wake(
            &dir.socket(),
            &call(Ipv4Addr::LOCALHOST.into()),
            SHORT,
            PAUSE,
        )
        .await;
        assert_eq!(answer, Answer::Refused);
        assert!(started.elapsed() >= SHORT + PAUSE);
        assert_eq!(server.seen().len(), 2);
    }

    #[tokio::test]
    async fn no_socket_fails_after_one_retry() {
        let dir = Dir::new();
        let answer = wake(
            &dir.socket(),
            &call(Ipv4Addr::LOCALHOST.into()),
            SHORT,
            PAUSE,
        )
        .await;
        assert_eq!(answer, Answer::Failed);
    }

    #[tokio::test]
    async fn an_id_that_is_not_path_safe_is_never_sent() {
        let dir = Dir::new();
        let server = serve(&dir.socket(), vec![Reply::Status(202)]);
        for id in ["", "a/b", "a:wake", "a?b", "é", &"x".repeat(MAX_ID + 1)] {
            let mut c = call(Ipv4Addr::LOCALHOST.into());
            c.compute_id = id;
            assert_eq!(
                wake(&dir.socket(), &c, SHORT, PAUSE).await,
                Answer::Failed,
                "{id:?}"
            );
        }
        assert!(server.seen().is_empty());
        assert!(path_safe(&"x".repeat(MAX_ID)));
    }

    #[test]
    fn labels() {
        let labels: Vec<_> = [
            Answer::Starting,
            Answer::Refused,
            Answer::Limited,
            Answer::Failed,
        ]
        .map(Answer::label)
        .into();
        assert_eq!(
            labels,
            [
                "wake_starting",
                "wake_refused",
                "wake_limited",
                "wake_failed"
            ]
        );
    }
}

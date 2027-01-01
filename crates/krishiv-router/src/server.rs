// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router as a running program (router.md section 8): the snapshot file read at start, the stream
//! followed and the allowlist's refusals reported in the background, one accept loop per listen address with a task
//! per connection, and `/livez` (always 200) and `/readyz` (200 once a table is loaded, from the stream or the file;
//! 503 before; the body is the freshness detail, `stale` included) on the health address.
//!
//! **The health address is bounded too**: one request per connection, [`HEALTH_TIMEOUT`] from the accept to the end
//! of the answer, and [`HEALTH_CONNECTIONS`] at a time; one more is closed at once. A probe opens a connection of
//! its own each time, so it loses nothing by that.
//!
//! **No `accept` error ends a loop.** Linux hands a new socket's pending network error to `accept` itself
//! (accept(2): `ENETDOWN`, `EPROTO`, `ENOPROTOOPT`, `EHOSTDOWN`, `ENONET`, `EHOSTUNREACH`, `EOPNOTSUPP`,
//! `ENETUNREACH`: "treat them like EAGAIN"), and `EMFILE`, `ENFILE`, `ENOBUFS` and `ENOMEM` come and go with
//! load. A stranger can cause the first kind on the edge listener, so an error of one socket (those, and an
//! aborted or reset connection) goes on at once and never stalls the listener for everyone. A load error, or
//! one this build does not know, waits ([`ACCEPT_PAUSE_MIN`] doubling to [`ACCEPT_PAUSE_MAX`], so a listener
//! that stays readable does not spin a core) and goes on.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::config::RouterConfig;
use crate::conn::{self, ConnConfig, OutcomeCounts};
use crate::follow::Shared;
use crate::refusals::Refusals;
use crate::snapfile::FileError;
use crate::stream::{self, StreamConfig, StreamCounters};

/// The first wait after an `accept` error that is not about one connection.
pub const ACCEPT_PAUSE_MIN: Duration = Duration::from_millis(50);
/// The longest wait after such errors in a row.
pub const ACCEPT_PAUSE_MAX: Duration = Duration::from_secs(1);

/// How long one health connection may take, from its accept to the end of its answer.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Health connections served at a time.
pub const HEALTH_CONNECTIONS: usize = 64;

/// A router whose sockets are bound, ready to [`Router::run`].
#[derive(Debug)]
pub struct Router {
    listeners: Vec<TcpListener>,
    health: TcpListener,
    shared: Arc<Shared>,
    counters: Arc<StreamCounters>,
    conn: Arc<ConnConfig>,
    outcomes: Arc<OutcomeCounts>,
    stream: StreamConfig,
    file_error: Option<FileError>,
}

impl Router {
    /// Reads the snapshot file and binds every address of `config`.
    ///
    /// # Errors
    /// An address that cannot be bound. A snapshot file that cannot be used is not an error: see
    /// [`Router::file_error`].
    pub async fn bind(config: &RouterConfig) -> std::io::Result<Self> {
        let stream = config.stream();
        let (follower, file_error) = stream::load_file(&stream);
        let mut listeners = Vec::with_capacity(config.listen.len());
        for addr in &config.listen {
            listeners.push(TcpListener::bind(addr).await?);
        }
        Ok(Self {
            listeners,
            health: TcpListener::bind(config.health_listen).await?,
            shared: Arc::new(Shared::new(follower)),
            counters: Arc::new(StreamCounters::default()),
            conn: Arc::new(config.conn()),
            outcomes: Arc::new(OutcomeCounts::default()),
            stream,
            file_error,
        })
    }

    /// Why the snapshot file was not used at start, if it was not.
    #[must_use]
    pub const fn file_error(&self) -> Option<&FileError> {
        self.file_error.as_ref()
    }

    /// The bound client addresses, in the order of `listen`.
    ///
    /// # Errors
    /// The socket's address cannot be read.
    pub fn local_addrs(&self) -> std::io::Result<Vec<SocketAddr>> {
        self.listeners.iter().map(TcpListener::local_addr).collect()
    }

    /// The bound health address.
    ///
    /// # Errors
    /// The socket's address cannot be read.
    pub fn health_addr(&self) -> std::io::Result<SocketAddr> {
        self.health.local_addr()
    }

    /// The follower the connections read.
    #[must_use]
    pub fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// Connections ended so far, by outcome label (for the metrics row to export).
    #[must_use]
    pub fn outcomes(&self) -> Arc<OutcomeCounts> {
        Arc::clone(&self.outcomes)
    }

    /// The allowlist refusals of this copy, when they are reported (for the metrics row to export
    /// [`Refusals::unsent`]).
    #[must_use]
    pub fn refusals(&self) -> Option<Arc<Refusals>> {
        self.conn.refusals.clone()
    }

    /// Runs for ever: no accept error ends a loop. It returns only if a task panics.
    ///
    /// # Errors
    /// A task that panicked.
    pub async fn run(self) -> std::io::Result<()> {
        let mut tasks: JoinSet<()> = JoinSet::new();
        tasks.spawn(stream::run(
            self.stream,
            Arc::clone(&self.shared),
            self.counters,
        ));
        if let Some(refusals) = &self.conn.refusals {
            tasks.spawn(Arc::clone(refusals).run());
        }
        tasks.spawn(health(
            self.health,
            Arc::clone(&self.shared),
            HEALTH_TIMEOUT,
            HEALTH_CONNECTIONS,
        ));
        for listener in self.listeners {
            tasks.spawn(accept(
                listener,
                Arc::clone(&self.shared),
                Arc::clone(&self.conn),
                Arc::clone(&self.outcomes),
            ));
        }
        match tasks.join_next().await {
            Some(Err(joined)) => Err(std::io::Error::other(joined)),
            Some(Ok(())) | None => Ok(()),
        }
    }
}

/// How long to wait after an `accept` error before the next accept; never "stop". `pause` is the wait after
/// the previous load error in a row (zero after a success) and is moved on; an error of one socket waits
/// nothing and leaves it.
fn after_accept_error(error: &std::io::Error, pause: &mut Duration) -> Duration {
    if one_socket_error(error) {
        return Duration::ZERO;
    }
    *pause = pause
        .saturating_mul(2)
        .clamp(ACCEPT_PAUSE_MIN, ACCEPT_PAUSE_MAX);
    *pause
}

/// Whether an `accept` error belongs to the one socket being accepted (accept(2)'s pending network errors,
/// an aborted or reset connection, an interrupted call) rather than to the listener or the process.
fn one_socket_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{
        ConnectionAborted, ConnectionReset, HostUnreachable, Interrupted, NetworkDown,
        NetworkUnreachable, WouldBlock,
    };
    if matches!(
        error.kind(),
        ConnectionAborted
            | ConnectionReset
            | Interrupted
            | WouldBlock
            | HostUnreachable
            | NetworkUnreachable
            | NetworkDown
    ) {
        return true;
    }
    let Some(code) = error.raw_os_error() else {
        return false;
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if code == libc::ENONET {
        return true;
    }
    matches!(
        code,
        libc::EPROTO
            | libc::EHOSTDOWN
            | libc::ENOPROTOOPT
            | libc::EOPNOTSUPP
            | libc::EHOSTUNREACH
            | libc::ENETUNREACH
            | libc::ENETDOWN
    )
}

/// Accepts from `listener` for ever, handing each socket to `each`.
async fn accept_each<F>(listener: TcpListener, mut each: F)
where
    F: FnMut(TcpStream, SocketAddr),
{
    let mut pause = Duration::ZERO;
    loop {
        match listener.accept().await {
            Ok((socket, peer)) => {
                pause = Duration::ZERO;
                each(socket, peer);
            }
            Err(e) => {
                let wait = after_accept_error(&e, &mut pause);
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }
}

async fn accept(
    listener: TcpListener,
    shared: Arc<Shared>,
    config: Arc<ConnConfig>,
    outcomes: Arc<OutcomeCounts>,
) {
    accept_each(listener, |socket, peer| {
        let Ok(local) = socket.local_addr() else {
            return;
        };
        // Without the options the connection still works (see `conn::tune`).
        let _tuned = conn::tune(&socket);
        let (shared, config, outcomes) = (
            Arc::clone(&shared),
            Arc::clone(&config),
            Arc::clone(&outcomes),
        );
        tokio::spawn(async move {
            let outcome = conn::handle(socket, peer, local, &shared, &config).await;
            outcomes.add(&outcome);
        });
    })
    .await;
}

/// The answer to a health request.
fn answer(method: &Method, path: &str, shared: &Shared) -> (StatusCode, &'static str) {
    if method != Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, "");
    }
    match path {
        "/livez" => (StatusCode::OK, "ok"),
        "/readyz" => {
            let status = shared.status();
            let code = if status.ready() {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            (code, status.detail())
        }
        _ => (StatusCode::NOT_FOUND, ""),
    }
}

async fn health(listener: TcpListener, shared: Arc<Shared>, timeout: Duration, at_once: usize) {
    let places = Arc::new(Semaphore::new(at_once));
    accept_each(listener, |socket, _| {
        let Ok(place) = Arc::clone(&places).try_acquire_owned() else {
            return;
        };
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                let (code, body) = answer(request.method(), request.uri().path(), &shared);
                let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
                *response.status_mut() = code;
                async move { Ok::<_, Infallible>(response) }
            });
            let served = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), service);
            let _served = tokio::time::timeout(timeout, served).await;
            drop(place);
        });
    })
    .await;
}

#[cfg(test)]
mod tests {
    //! Tests of the running router: health answers with and without a table, and a connection end to end from a
    //! router started on its snapshot file while `platformd` is away (RT11).

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use std::path::PathBuf;
    use std::time::SystemTime;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::snapfile;
    use crate::table::{Row, Snapshot, State, Target, Wake};
    use crate::tests::hello_for;

    fn dir(tag: &str) -> PathBuf {
        crate::tests::test_dir(tag)
    }

    fn config(dir: &std::path::Path) -> RouterConfig {
        RouterConfig::parse(&format!(
            r#"
    [router]
    listen = ["127.0.0.1:0"]
    platformd_socket = "{}"
    snapshot_file = "{}"
    health_listen = "127.0.0.1:0"
    hello_timeout_ms = 500
    "#,
            dir.join("no-platformd.sock").display(),
            dir.join("table.json").display(),
        ))
        .unwrap()
    }

    async fn get(addr: SocketAddr, path: &str) -> String {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nhost: r\r\nconnection: close\r\n\r\n");
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        answer
    }

    #[tokio::test]
    async fn no_table_is_not_ready() {
        let dir = dir("empty");
        let router = Router::bind(&config(&dir)).await.unwrap();
        assert!(router.file_error().is_none());
        let health = router.health_addr().unwrap();
        let task = tokio::spawn(router.run());
        let live = get(health, "/livez").await;
        assert!(live.starts_with("HTTP/1.1 200"), "{live}");
        let ready = get(health, "/readyz").await;
        assert!(ready.starts_with("HTTP/1.1 503"), "{ready}");
        assert!(ready.ends_with("no_table"), "{ready}");
        assert!(get(health, "/other").await.starts_with("HTTP/1.1 404"));
        let mut socket = TcpStream::connect(health).await.unwrap();
        socket
            .write_all(
                b"POST /livez HTTP/1.1\r\nhost: r\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 405"), "{answer}");
        task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Whether the peer closed `socket` within a second.
    async fn closed(socket: &mut TcpStream) -> bool {
        let mut byte = [0_u8; 1];
        // A reset is a close too.
        matches!(
            tokio::time::timeout(Duration::from_secs(1), socket.read(&mut byte)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    #[tokio::test]
    async fn a_silent_health_connection_is_closed_and_the_places_are_bounded() {
        let dir = dir("health");
        let router = Router::bind(&config(&dir)).await.unwrap();
        let addr = router.health_addr().unwrap();
        let task = tokio::spawn(health(
            router.health,
            Arc::clone(&router.shared),
            Duration::from_millis(400),
            2,
        ));
        // Two that send half a request hold both places: the third is closed at once, without an answer.
        let mut slow = Vec::new();
        for _ in 0..2 {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket.write_all(b"GET /livez HT").await.unwrap();
            slow.push(socket);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        let mut third = TcpStream::connect(addr).await.unwrap();
        assert!(closed(&mut third).await);
        assert!(started.elapsed() < Duration::from_millis(250), "at once");
        // The timeout ends both, and a probe is answered again.
        for socket in &mut slow {
            assert!(closed(socket).await);
        }
        let live = get(addr, "/livez").await;
        assert!(live.starts_with("HTTP/1.1 200"), "{live}");
        // One request per connection, also when the client asks to keep it.
        let mut kept = TcpStream::connect(addr).await.unwrap();
        kept.write_all(b"GET /livez HTTP/1.1\r\nhost: r\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_millis(300), kept.read_to_string(&mut answer))
            .await
            .unwrap()
            .unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_router_started_from_its_file_serves_running_computes() {
        let dir = dir("file");
        let member = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let member_port = member.local_addr().unwrap().port();
        let row = Row {
            name: "a.k".into(),
            org_id: "o".into(),
            workspace_id: "w".into(),
            compute_id: "c".into(),
            state: State::Running,
            start_refusal: None,
            wake: Wake::OnConnect,
            targets: vec![Target {
                member_id: "m1".into(),
                address: "127.0.0.1".into(),
                port: member_port,
                weight: 0,
                accepts_new: true,
                proxy_protocol: false,
            }],
            allowlist_ref: None,
            version: 4,
        };
        let config = config(&dir);
        snapfile::write(
            &config.snapshot_file,
            &Snapshot {
                version: 4,
                rows: vec![row],
            },
            SystemTime::now(),
        )
        .unwrap();
        let router = Router::bind(&config).await.unwrap();
        let addr = router.local_addrs().unwrap()[0];
        let health = router.health_addr().unwrap();
        assert_eq!(router.shared().status().version, Some(4));
        let outcomes = router.outcomes();
        let task = tokio::spawn(router.run());
        let ready = get(health, "/readyz").await;
        assert!(ready.starts_with("HTTP/1.1 200"), "{ready}");
        assert!(ready.ends_with("stale"), "{ready}");

        let hello = hello_for(b"a.k");
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(&hello).await.unwrap();
        let (mut at_member, _) = member.accept().await.unwrap();
        let mut got = vec![0u8; hello.len()];
        at_member.read_exact(&mut got).await.unwrap();
        assert_eq!(got, hello);
        at_member.write_all(b"server hello").await.unwrap();
        drop(at_member);
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer, b"server hello");
        drop(client);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while outcomes.snapshot().get("passed") != Some(&1) {
            assert!(
                std::time::Instant::now() < deadline,
                "{:?}",
                outcomes.snapshot()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_broken_file_is_reported_and_left() {
        let dir = dir("broken");
        let config = config(&dir);
        std::fs::write(&config.snapshot_file, b"\x7b").unwrap();
        let router = Router::bind(&config).await.unwrap();
        assert!(matches!(router.file_error(), Some(FileError::Parse(_))));
        assert_eq!(router.shared().status().version, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_accept_error_ends_a_loop() {
        use std::io::{Error, ErrorKind};
        let mut pause = Duration::ZERO;
        // Errors of one socket (a stranger can cause them): on at once, and the pause is left alone.
        let mut one_socket: Vec<Error> = [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::Interrupted,
        ]
        .into_iter()
        .map(Error::from)
        .collect();
        one_socket.extend(
            [
                libc::EHOSTUNREACH,
                libc::ENETUNREACH,
                libc::ENETDOWN,
                libc::EPROTO,
                libc::EHOSTDOWN,
                libc::ENOPROTOOPT,
                libc::EOPNOTSUPP,
            ]
            .into_iter()
            .map(Error::from_raw_os_error),
        );
        #[cfg(any(target_os = "linux", target_os = "android"))]
        one_socket.push(Error::from_raw_os_error(libc::ENONET));
        for error in &one_socket {
            assert_eq!(
                after_accept_error(error, &mut pause),
                Duration::ZERO,
                "{error}"
            );
            assert_eq!(pause, Duration::ZERO, "{error}");
        }
        // Load errors and a code nobody knows: wait, doubling, then go on.
        let mut waits = Vec::new();
        for code in [
            libc::ENOBUFS,
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOMEM,
            9999,
            9999,
            9999,
        ] {
            waits.push(after_accept_error(
                &Error::from_raw_os_error(code),
                &mut pause,
            ));
        }
        assert_eq!(waits[0], ACCEPT_PAUSE_MIN);
        assert_eq!(waits[1], ACCEPT_PAUSE_MIN * 2);
        assert!(waits.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(*waits.last().unwrap(), ACCEPT_PAUSE_MAX);
        // A run of one-socket errors in the middle of a load run waits nothing and keeps the load pause.
        let before = pause;
        let wait = after_accept_error(&Error::from_raw_os_error(libc::EPROTO), &mut pause);
        assert_eq!((wait, pause), (Duration::ZERO, before));
        // A plain error without an OS code is not one socket's.
        assert!(!one_socket_error(&Error::other("x")));
    }
}

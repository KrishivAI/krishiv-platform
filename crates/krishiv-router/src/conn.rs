// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The path of one connection (router.md section 2), steps 1 to 5 for a running compute:
//!
//! 1. From a trusted load balancer, a PROXY v2 header first ([`crate::proxy`]); its address is the client's.
//!    From any other peer, the peer is the client and no header is read.
//! 2. Up to 16 KiB or 5 s (counted from the accept, header included) for a complete ClientHello; its server
//!    name only ([`crate::hello`]). The connections waiting here are capped ([`crate::source`]): past a cap it
//!    closes with nothing read.
//! 3. The name's [`Route`] from the table ([`Shared::route`]).
//!    The workspace's network allowlist is part of that answer: the client's address (step 1) is checked with the
//!    lookup, before the compute's state, and again on each change of the table while the connection is held.
//! 4. Refused by the allowlist: the connection closes like any other, and the refusal is reported to `platformd`
//!    ([`crate::refusals`]). A change of the list never ends a connection already passed.
//! 5. Running: connect to the target; to one marked `proxy_protocol` a PROXY v2 header with the client's
//!    address and the path first; then the buffered bytes (the hello and anything after it); then copy both
//!    ways until either side closes. Starting or stopped: the connection is held while the compute wakes
//!    ([`crate::hold`]), then goes on as above.
//!
//! The router writes nothing to the client before the target answers; a close is a FIN, never a TLS alert.
//! The hello's bytes are never logged: the outcome names the server name at most. Addresses are compared and
//! reported in canonical form (an IPv4 peer of a dual-stack listener, `::ffff:a.b.c.d`, is `a.b.c.d`), so a
//! trusted balancer is found whatever the listener's family and section 2.1's source has one form.
//!
//! Both sockets of a passed connection get `TCP_NODELAY` (gRPC's small frames are not held behind Nagle) and
//! TCP keepalive ([`KEEPALIVE_IDLE`], [`KEEPALIVE_INTERVAL`], [`KEEPALIVE_RETRIES`]), so a client that goes
//! without a FIN or RST does not hold its task, two descriptors and the member's session for ever.
//!
//! A copy that fails (a reset after hours) loses its byte counts: `copy_bidirectional` returns only the
//! error. RT-T3's hourly counters will need a copy loop that counts as it goes.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::follow::{Route, Shared};
use crate::hello::{self, Hello, MAX_HELLO_BYTES};
use crate::hold::{Ask, HoldEnd, Waker};
use crate::proxy::{self, Header, Path, ProxyRefusal};
use crate::refusals::Refusals;
use crate::source::{HelloRefusal, Hellos};
use crate::table::{Close, Denial};

/// Idle time before the first keepalive probe.
pub const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
/// Time between keepalive probes.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// Probes unanswered before the connection is dropped.
pub const KEEPALIVE_RETRIES: u32 = 5;

/// The longest data sent on a passed connection may stay unacknowledged before the kernel drops the
/// connection (`TCP_USER_TIMEOUT`): the keepalive's own bound, idle time plus every probe (110 s).
pub const USER_TIMEOUT: Duration = Duration::from_secs(
    KEEPALIVE_IDLE.as_secs() + KEEPALIVE_INTERVAL.as_secs() * KEEPALIVE_RETRIES as u64,
);

/// Sets `TCP_NODELAY`, keepalive and, on Linux, `TCP_USER_TIMEOUT` on a socket of a passed connection.
///
/// Keepalive ends only a *silent* connection to a vanished peer; one with unacknowledged data would wait out
/// retransmission (about 15 min on Linux). [`USER_TIMEOUT`] bounds that by the same time as keepalive, so
/// a vanished peer frees the connection within it either way.
///
/// # Errors
/// The kernel refuses an option; the caller goes on without it.
pub fn tune(stream: &TcpStream) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let keepalive = TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_RETRIES);
    let sock = SockRef::from(stream);
    sock.set_tcp_keepalive(&keepalive)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    sock.set_tcp_user_timeout(Some(USER_TIMEOUT))?;
    Ok(())
}

/// An address in canonical form: an IPv4-mapped IPv6 address becomes the IPv4 one.
#[must_use]
pub fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

/// Connections ended, by [`Outcome::label`], kept in the process for the metrics row to read.
#[derive(Debug, Default)]
pub struct OutcomeCounts {
    counts: Mutex<BTreeMap<&'static str, u64>>,
}

impl OutcomeCounts {
    /// Counts one ended connection.
    pub fn add(&self, outcome: &Outcome) {
        self.count(outcome.label());
    }

    /// Counts one event under `label` (the wake answers use it too).
    pub fn count(&self, label: &'static str) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        *counts.entry(label).or_default() += 1;
    }

    /// The counts so far, by label.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<&'static str, u64> {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// How the path of a connection is bounded.
#[derive(Debug, Clone)]
pub struct ConnConfig {
    /// The PROXY header and the hello must be read by then (section 2 step 2: 5 s).
    pub hello_timeout: Duration,
    /// Connecting to the target (a member that does not answer in time is a failed connect).
    pub connect_timeout: Duration,
    /// Load balancers whose PROXY v2 header is read; every other peer is the client itself.
    pub trusted_balancers: Vec<IpAddr>,
    /// The path the router's listener serves (section 2.1).
    pub path: Path,
    /// Wakes and holds (section 5); without it a connection that would wake or be held closes (`wake_pending`).
    /// A router always has one ([`crate::config::RouterConfig::conn`]); with no `router_id` it only holds.
    pub wake: Option<Arc<Waker>>,
    /// The connections that have not sent their hello yet; one per router, shared by its listeners.
    pub hellos: Hellos,
    /// Where refusals by a network allowlist are reported; a router always has one.
    pub refusals: Option<Arc<Refusals>>,
}

impl Default for ConnConfig {
    fn default() -> Self {
        Self {
            hello_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(5),
            trusted_balancers: Vec::new(),
            path: Path::Public,
            wake: None,
            hellos: Hellos::default(),
            refusals: None,
        }
    }
}

/// How a connection ended; [`Outcome::label`] is the counter's `result`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Copied to a member until a side closed.
    Passed {
        /// The client's address.
        source: SocketAddr,
        /// The server name.
        name: String,
        /// The member.
        member_id: String,
        /// Bytes from the client to the member, the buffered hello included.
        bytes_in: u64,
        /// Bytes from the member to the client.
        bytes_out: u64,
    },
    /// The PROXY header from a trusted balancer is refused.
    Proxy(ProxyRefusal),
    /// The hello is refused.
    Hello(hello::Refusal),
    /// Too many connections without a hello ([`crate::source`]).
    HelloCap(HelloRefusal),
    /// The header and hello did not come within the timeout.
    TooSlow,
    /// The client closed before a complete hello.
    ClientGone,
    /// The table closes this name.
    Closed(Close),
    /// The workspace's network allowlist refuses the client, at the lookup or while held.
    Denied(Denial),
    /// Starting or stopped and wakeable, in a router with no [`Waker`].
    WakePending,
    /// Held for a wake, and closed without a target.
    Held(HoldEnd),
    /// The target did not accept the connection in time.
    ConnectFailed,
    /// Reading or writing failed after the target was connected (the bytes counted are lost).
    CopyFailed,
}

impl Outcome {
    /// The counter's label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Passed { .. } => "passed",
            Self::Proxy(r) => r.label(),
            Self::Hello(r) => r.label(),
            Self::HelloCap(r) => r.label(),
            Self::TooSlow => "too_slow",
            Self::ClientGone => "client_gone",
            Self::Closed(c) => c.label(),
            Self::Denied(d) => d.reason.label(),
            Self::WakePending => "wake_pending",
            Self::Held(end) => end.label(),
            Self::ConnectFailed => "connect_failed",
            Self::CopyFailed => "copy_failed",
        }
    }
}

/// What the reads before the lookup gave.
enum Front {
    /// The client's address, the name, and every byte read after any PROXY header.
    Hello(SocketAddr, String, Vec<u8>),
    /// Close with this outcome.
    End(Outcome),
}

/// Reads into `buf` until `done` says enough, the client closes, or the deadline. `Err` is the outcome.
async fn fill<S, T>(
    client: &mut S,
    buf: &mut Vec<u8>,
    deadline: Instant,
    mut done: impl FnMut(&[u8]) -> Option<T>,
) -> Result<T, Outcome>
where
    S: AsyncRead + Unpin,
{
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(t) = done(buf) {
            return Ok(t);
        }
        let read = tokio::time::timeout_at(deadline, client.read(&mut chunk))
            .await
            .map_err(|_| Outcome::TooSlow)?;
        match read {
            Ok(0) | Err(_) => return Err(Outcome::ClientGone),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

async fn front<S>(client: &mut S, peer: SocketAddr, config: &ConnConfig) -> Front
where
    S: AsyncRead + Unpin,
{
    let deadline = Instant::now() + config.hello_timeout;
    let mut buf = Vec::with_capacity(1024);
    let peer = canonical(peer);
    let mut source = peer;
    let trusted = config
        .trusted_balancers
        .iter()
        .any(|t| t.to_canonical() == peer.ip());
    // Given back when this returns: with the hello, or with the close.
    let _waiting = match config.hellos.admit((!trusted).then_some(peer.ip())) {
        Ok(waiting) => waiting,
        Err(refusal) => return Front::End(Outcome::HelloCap(refusal)),
    };
    // The source's place behind a balancer, known only from its PROXY header.
    let mut _named = None;
    if trusted {
        let header = fill(client, &mut buf, deadline, |b| match proxy::read(b) {
            Header::Incomplete => None,
            other => Some(other),
        })
        .await;
        match header {
            Ok(Header::Done { len, source: from }) => {
                buf.drain(..len);
                // A header without an address is the balancer's own connection.
                if let Some(from) = from {
                    source = canonical(from);
                    _named = match config.hellos.admit_named(source.ip()) {
                        Ok(place) => Some(place),
                        Err(refusal) => return Front::End(Outcome::HelloCap(refusal)),
                    };
                }
            }
            Ok(Header::Refused(r)) => return Front::End(Outcome::Proxy(r)),
            Ok(Header::Incomplete) => return Front::End(Outcome::ClientGone),
            Err(outcome) => return Front::End(outcome),
        }
    }
    let name = fill(client, &mut buf, deadline, |b| match hello::read(b) {
        Hello::Incomplete if b.len() < MAX_HELLO_BYTES => None,
        Hello::Incomplete => Some(Err(hello::Refusal::TooLarge)),
        Hello::Name(name) => Some(Ok(name)),
        Hello::Refused(r) => Some(Err(r)),
    })
    .await;
    match name {
        Ok(Ok(name)) => Front::Hello(source, name, buf),
        Ok(Err(refusal)) => Front::End(Outcome::Hello(refusal)),
        Err(outcome) => Front::End(outcome),
    }
}

/// Runs one connection to its end. `peer` is the TCP peer, `local` the router's own address on it.
pub async fn handle<S>(
    mut client: S,
    peer: SocketAddr,
    local: SocketAddr,
    shared: &Shared,
    config: &ConnConfig,
) -> Outcome
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (source, name, buffered) = match front(&mut client, peer, config).await {
        Front::Hello(source, name, buffered) => (source, name, buffered),
        Front::End(outcome) => return outcome,
    };
    let denied = |denial: Denial| {
        if let Some(refusals) = &config.refusals {
            refusals.record(&denial, source.ip(), &name);
        }
        Outcome::Denied(denial)
    };
    let (target, turn) = match shared.route(&name, source.ip()) {
        Route::Connect(target) => (target, None),
        Route::Close(close) => return Outcome::Closed(close),
        Route::Denied(denial) => return denied(denial),
        route @ (Route::Wake | Route::Hold) => {
            let Some(waker) = &config.wake else {
                return Outcome::WakePending;
            };
            let Some(compute_id) = shared.compute_id(&name) else {
                return Outcome::Closed(Close::UnknownName);
            };
            let ask = if route == Route::Wake {
                Ask::Wake
            } else {
                Ask::HoldOnly
            };
            match waker
                .wait(shared, &compute_id, &name, source.ip(), ask)
                .await
            {
                Ok((target, turn)) => (target, Some(turn)),
                Err(HoldEnd::Denied(denial)) => return denied(denial),
                Err(end) => return Outcome::Held(end),
            }
        }
    };
    let connect = TcpStream::connect((target.address.as_str(), target.port));
    let connected = tokio::time::timeout(config.connect_timeout, connect).await;
    // Connected, or not: the next held connection of the name connects.
    drop(turn);
    let Ok(Ok(mut member)) = connected else {
        return Outcome::ConnectFailed;
    };
    // Without the options the connection still works; a kernel that refuses them is not a reason to close.
    let _tuned = tune(&member);
    let copied = async {
        if target.proxy_protocol {
            member
                .write_all(&proxy::encode(source, canonical(local), config.path))
                .await?;
        }
        member.write_all(&buffered).await?;
        tokio::io::copy_bidirectional(&mut client, &mut member).await
    }
    .await;
    match copied {
        Ok((bytes_in, bytes_out)) => Outcome::Passed {
            source,
            name,
            member_id: target.member_id,
            bytes_in: bytes_in.saturating_add(buffered.len() as u64),
            bytes_out,
        },
        Err(_) => Outcome::CopyFailed,
    }
}

#[cfg(test)]
mod tests {
    //! Tests of one connection's path: a client on an in-memory pipe, a member on a local TCP port.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use std::time::Instant as StdInstant;

    use tokio::io::duplex;
    use tokio::net::TcpListener;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::follow::{Follower, Line};
    use crate::table::{
        AllowlistMode, AllowlistRef, DenyReason, Row, Snapshot, State, Target, Wake,
    };
    use crate::tests::hello_for;
    use crate::wake_call::Answer;

    fn row(name: &str, state: State, port: u16, proxy_protocol: bool) -> Row {
        Row {
            name: name.into(),
            org_id: "o".into(),
            workspace_id: "w".into(),
            compute_id: "c".into(),
            state,
            start_refusal: None,
            wake: Wake::OnConnect,
            targets: vec![Target {
                member_id: format!("m-{name}"),
                address: "127.0.0.1".into(),
                port,
                weight: 0,
                accepts_new: true,
                proxy_protocol,
            }],
            allowlist_ref: None,
            version: 1,
        }
    }

    fn shared(rows: Vec<Row>) -> Shared {
        let mut follower = Follower::start(None, StdInstant::now());
        follower
            .snapshot(Snapshot { version: 1, rows }, StdInstant::now())
            .unwrap();
        Shared::new(follower)
    }

    /// A member that reads until the client's end of stream, answers `pong` and closes; it returns what it read.
    async fn member() -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            socket.read_to_end(&mut got).await.unwrap();
            socket.write_all(b"pong").await.unwrap();
            got
        });
        (port, task)
    }

    fn peer() -> SocketAddr {
        "198.51.100.20:40000".parse().unwrap()
    }

    fn local() -> SocketAddr {
        "10.0.0.2:443".parse().unwrap()
    }

    fn quick() -> ConnConfig {
        ConnConfig {
            hello_timeout: Duration::from_millis(200),
            connect_timeout: Duration::from_millis(500),
            ..ConnConfig::default()
        }
    }

    #[tokio::test]
    async fn connections_without_a_hello_are_capped_and_a_passed_one_holds_no_place() {
        let (port, _member) = member().await;
        let shared = Arc::new(shared(vec![row("a.k", State::Running, port, false)]));
        let config = Arc::new(ConnConfig {
            hello_timeout: Duration::from_secs(20),
            hellos: Hellos::with(8, 1),
            ..ConnConfig::default()
        });
        let open = || {
            let (client, server) = duplex(64 * 1024);
            let (shared, config) = (Arc::clone(&shared), Arc::clone(&config));
            let task =
                tokio::spawn(
                    async move { handle(server, peer(), local(), &shared, &config).await },
                );
            (client, task)
        };
        let until = async |n: usize| {
            while config.hellos.total() != n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (mut first, passed) = open();
        until(1).await;
        // The second from the same source, its hello sent: closed unread while the first has its place.
        let (mut second, capped) = open();
        let _sent = second.write_all(&hello_for(b"a.k")).await;
        let outcome = capped.await.unwrap();
        assert_eq!(outcome.label(), "hello_cap_source");
        // The first sends its hello: it goes on and its place is free while it is still open.
        first.write_all(&hello_for(b"a.k")).await.unwrap();
        until(0).await;
        assert!(!passed.is_finished());
        let (third, gone) = open();
        until(1).await;
        drop(third);
        assert_eq!(gone.await.unwrap(), Outcome::ClientGone);
        assert_eq!(config.hellos.total(), 0);
        first.shutdown().await.unwrap();
        assert_eq!(passed.await.unwrap().label(), "passed");
    }

    #[tokio::test]
    async fn behind_a_balancer_the_cap_counts_the_client_its_header_names() {
        let shared = Arc::new(shared(Vec::new()));
        let config = Arc::new(ConnConfig {
            hello_timeout: Duration::from_secs(20),
            trusted_balancers: vec![peer().ip()],
            hellos: Hellos::with(8, 1),
            ..ConnConfig::default()
        });
        let open = async |from: &str| {
            let (mut client, server) = duplex(64 * 1024);
            let (shared, config) = (Arc::clone(&shared), Arc::clone(&config));
            let task =
                tokio::spawn(
                    async move { handle(server, peer(), local(), &shared, &config).await },
                );
            let header = proxy::encode(from.parse().unwrap(), local(), Path::Public);
            let _sent = client.write_all(&header).await;
            (client, task)
        };
        // Waits for the header to be read: the copy's place alone is taken before it.
        let named = async |ip: &str| {
            while config.hellos.held(ip.parse().unwrap()) != 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (first, waiting) = open("198.51.100.7:1000").await;
        named("198.51.100.7").await;
        // Same client, a second connection: closed. Another client of the same balancer: kept.
        let (_second, capped) = open("198.51.100.7:1001").await;
        assert_eq!(capped.await.unwrap().label(), "hello_cap_source");
        let (third, other) = open("198.51.100.8:1000").await;
        named("198.51.100.8").await;
        assert_eq!(config.hellos.total(), 2);
        assert!(!waiting.is_finished() && !other.is_finished());
        // Both places of each come back with their connections.
        drop((first, third));
        assert_eq!(waiting.await.unwrap(), Outcome::ClientGone);
        assert_eq!(other.await.unwrap(), Outcome::ClientGone);
        assert_eq!(config.hellos.total(), 0);
        for ip in ["198.51.100.7", "198.51.100.8"] {
            assert_eq!(config.hellos.held(ip.parse().unwrap()), 0);
        }
    }

    /// A client that gives one chunk per read, then the end; what is written to it is dropped.
    struct Reads {
        chunks: std::collections::VecDeque<Vec<u8>>,
        reads: Arc<AtomicUsize>,
    }

    impl Reads {
        fn new(chunks: Vec<Vec<u8>>) -> Self {
            Self {
                chunks: chunks.into(),
                reads: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl tokio::io::AsyncRead for Reads {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if let Some(mut chunk) = self.chunks.pop_front() {
                let n = chunk.len().min(buf.remaining());
                buf.put_slice(&chunk[..n]);
                if n < chunk.len() {
                    self.chunks.push_front(chunk.split_off(n));
                }
                self.reads.fetch_add(1, Ordering::Relaxed);
            }
            std::task::Poll::Ready(Ok(()))
        }
    }

    impl tokio::io::AsyncWrite for Reads {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A config whose waker calls a manager that answers `status`, with the calls it counted.
    fn waking(tag: &str, status: u16) -> (ConnConfig, Arc<AtomicUsize>) {
        let (socket, calls) = crate::tests::manager(tag, status);
        let mut waker = Waker::new(socket, "router-1".into());
        waker.hold_timeout = Duration::from_secs(5);
        waker.retry_pause = Duration::from_millis(1);
        let config = ConnConfig {
            wake: Some(Arc::new(waker)),
            ..quick()
        };
        (config, calls)
    }

    /// Runs one connection to a stopped `wake.k` in a task; the client has sent the hello, `after` and its end.
    async fn held(
        table: &Arc<Shared>,
        config: &ConnConfig,
    ) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<Outcome>) {
        let (mut client, router_side) = duplex(64 * 1024);
        client.write_all(&hello_for(b"wake.k")).await.unwrap();
        client.write_all(b"after").await.unwrap();
        client.shutdown().await.unwrap();
        let (table, config) = (Arc::clone(table), config.clone());
        let task =
            tokio::spawn(
                async move { handle(router_side, peer(), local(), &table, &config).await },
            );
        (client, task)
    }

    #[tokio::test]
    async fn a_held_connection_passes_once_the_table_names_the_target() {
        let (port, member_task) = member().await;
        let table = Arc::new(shared(vec![row("wake.k", State::Stopped, 0, false)]));
        let (config, calls) = waking("conn-wake", 202);
        let (mut client, task) = held(&table, &config).await;
        let waker = config.wake.as_ref().unwrap();
        while calls.load(Ordering::SeqCst) == 0 || waker.held() == 0 {
            tokio::task::yield_now().await;
        }
        let mut running = row("wake.k", State::Running, port, false);
        running.version = 2;
        table
            .with(|f| {
                f.line(
                    Line::Put {
                        version: 2,
                        row: running,
                    },
                    StdInstant::now(),
                )
            })
            .unwrap();
        let outcome = task.await.unwrap();
        let mut sent = hello_for(b"wake.k");
        sent.extend_from_slice(b"after");
        assert_eq!(member_task.await.unwrap(), sent);
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer, b"pong");
        assert!(matches!(outcome, Outcome::Passed { .. }), "{outcome:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(waker.held(), 0);
    }

    #[tokio::test]
    async fn a_starting_compute_is_held_with_no_wake_call_with_or_without_a_router_id() {
        let (with_id, calls) = waking("conn-starting", 202);
        let mut hold_only = Waker::hold_only();
        hold_only.hold_timeout = Duration::from_secs(5);
        let without_id = ConnConfig {
            wake: Some(Arc::new(hold_only)),
            ..quick()
        };
        for config in [with_id, without_id] {
            let (port, member_task) = member().await;
            let mut starting = row("wake.k", State::Starting, 0, false);
            starting.wake = Wake::ApiOnly;
            let table = Arc::new(shared(vec![starting]));
            let (mut client, task) = held(&table, &config).await;
            let waker = config.wake.as_ref().unwrap();
            while waker.held() == 0 {
                tokio::task::yield_now().await;
            }
            let mut running = row("wake.k", State::Running, port, false);
            running.wake = Wake::ApiOnly;
            running.version = 2;
            table
                .with(|f| {
                    f.line(
                        Line::Put {
                            version: 2,
                            row: running,
                        },
                        StdInstant::now(),
                    )
                })
                .unwrap();
            let outcome = task.await.unwrap();
            assert!(matches!(outcome, Outcome::Passed { .. }), "{outcome:?}");
            member_task.await.unwrap();
            let mut answer = Vec::new();
            client.read_to_end(&mut answer).await.unwrap();
            assert_eq!(answer, b"pong");
            assert_eq!(waker.held(), 0);
            assert!(waker.wakes().is_empty());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_router_with_no_router_id_closes_a_stopped_compute_as_wake_pending() {
        let table = Arc::new(shared(vec![row("wake.k", State::Stopped, 0, false)]));
        let config = ConnConfig {
            wake: Some(Arc::new(Waker::hold_only())),
            ..quick()
        };
        let (_client, task) = held(&table, &config).await;
        let outcome = task.await.unwrap();
        assert_eq!(outcome, Outcome::Held(HoldEnd::NoWake));
        assert_eq!(outcome.label(), "wake_pending");
        assert_eq!(config.wake.as_ref().unwrap().held(), 0);
    }

    #[tokio::test]
    async fn a_refused_wake_closes_the_held_connection() {
        let table = Arc::new(shared(vec![row("wake.k", State::Stopped, 0, false)]));
        let (config, calls) = waking("conn-refused", 409);
        let (_client, task) = held(&table, &config).await;
        let outcome = task.await.unwrap();
        assert_eq!(outcome, Outcome::Held(HoldEnd::Answer(Answer::Refused)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(config.wake.as_ref().unwrap().held(), 0);
    }

    #[tokio::test]
    async fn a_running_compute_gets_the_hello_then_both_ways() {
        let (port, member_task) = member().await;
        let table = shared(vec![row("run.k", State::Running, port, false)]);
        let (mut client, router_side) = duplex(64 * 1024);
        let hello = hello_for(b"run.k");
        client.write_all(&hello).await.unwrap();
        client.write_all(b"after").await.unwrap();
        client.shutdown().await.unwrap();
        let outcome = handle(router_side, peer(), local(), &table, &quick()).await;
        let got = member_task.await.unwrap();
        let mut sent = hello.clone();
        sent.extend_from_slice(b"after");
        assert_eq!(got, sent);
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        assert_eq!(answer, b"pong");
        assert_eq!(
            outcome,
            Outcome::Passed {
                source: peer(),
                name: "run.k".into(),
                member_id: "m-run.k".into(),
                bytes_in: sent.len() as u64,
                bytes_out: 4,
            }
        );
        assert_eq!(outcome.label(), "passed");
    }

    #[tokio::test]
    async fn a_trusted_balancers_address_goes_on_to_a_proxy_protocol_target() {
        let (port, member_task) = member().await;
        let table = shared(vec![row("pp.k", State::Running, port, true)]);
        let config = ConnConfig {
            trusted_balancers: vec![peer().ip()],
            ..quick()
        };
        let client_addr: SocketAddr = "203.0.113.9:7000".parse().unwrap();
        let hello = hello_for(b"pp.k");
        let mut first = proxy::encode(client_addr, "10.9.9.9:443".parse().unwrap(), Path::Public);
        first.extend_from_slice(&hello);
        // The header arrives in two reads: the reader joins them.
        let two_reads = Reads::new(vec![first[..10].to_vec(), first[10..].to_vec()]);
        let polls = Arc::clone(&two_reads.reads);
        let outcome = handle(two_reads, peer(), local(), &table, &config).await;
        assert!(polls.load(Ordering::Relaxed) >= 2);
        let got = member_task.await.unwrap();
        let Header::Done { len, source } = proxy::read(&got) else {
            unreachable!("no PROXY header at the member")
        };
        assert_eq!(source, Some(client_addr));
        assert_eq!(&got[len..], &hello[..]);
        assert_eq!(&got[len - 9..len], b"\xE0\x00\x06public");
        let Outcome::Passed {
            source, bytes_in, ..
        } = outcome
        else {
            unreachable!("{outcome:?}")
        };
        assert_eq!(source, client_addr);
        assert_eq!(bytes_in, hello.len() as u64);
    }

    #[tokio::test]
    async fn a_balancers_local_command_keeps_the_peer() {
        let (port, member_task) = member().await;
        let table = shared(vec![row("pp.k", State::Running, port, false)]);
        let config = ConnConfig {
            trusted_balancers: vec![peer().ip()],
            ..quick()
        };
        let (mut client, router_side) = duplex(64 * 1024);
        let mut first = proxy::SIGNATURE.to_vec();
        first.extend_from_slice(&[0x20, 0x00, 0, 0]);
        first.extend_from_slice(&hello_for(b"pp.k"));
        client.write_all(&first).await.unwrap();
        client.shutdown().await.unwrap();
        let outcome = handle(router_side, peer(), local(), &table, &config).await;
        member_task.await.unwrap();
        assert!(matches!(outcome, Outcome::Passed { source, .. } if source == peer()));
    }

    async fn one(table: &Shared, config: &ConnConfig, bytes: &[u8], close: bool) -> Outcome {
        let (mut client, router_side) = duplex(64 * 1024);
        client.write_all(bytes).await.unwrap();
        if close {
            client.shutdown().await.unwrap();
        }
        let outcome = handle(router_side, peer(), local(), table, config).await;
        drop(client);
        outcome
    }

    #[tokio::test]
    async fn refusals_before_the_lookup() {
        let table = shared(vec![]);
        let trusted = ConnConfig {
            trusted_balancers: vec![peer().ip()],
            ..quick()
        };
        let hello = hello_for(b"x.k");
        assert_eq!(
            one(&table, &trusted, &hello, true).await,
            Outcome::Proxy(ProxyRefusal::Missing)
        );
        // A header from a peer that is not trusted is not read: the hello reader refuses it.
        let header = proxy::encode(peer(), local(), Path::Public);
        assert_eq!(
            one(&table, &quick(), &header, true).await,
            Outcome::Hello(hello::Refusal::NotTls)
        );
        assert_eq!(
            one(&table, &quick(), &hello[..hello.len() / 2], true).await,
            Outcome::ClientGone
        );
        assert_eq!(
            one(&table, &trusted, &header[..8], true).await,
            Outcome::ClientGone
        );
        assert_eq!(
            one(&table, &quick(), &hello[..10], false).await,
            Outcome::TooSlow
        );
        assert_eq!(one(&table, &trusted, &[], false).await, Outcome::TooSlow);
    }

    #[tokio::test]
    async fn a_hello_past_16_kib_is_too_large() {
        let table = shared(vec![]);
        // One full record of a ClientHello that says it is 64 KiB long, then another record: never complete.
        let mut bytes = vec![22, 3, 1, 0x40, 0x00, 1, 0x00, 0xFF, 0xFF, 3, 3];
        bytes.resize(5 + 0x4000, 0);
        bytes.extend_from_slice(&[22, 3, 1, 0x40, 0x00]);
        bytes.resize(bytes.len() + 0x4000, 0);
        let outcome = one(&table, &quick(), &bytes, false).await;
        assert_eq!(outcome, Outcome::Hello(hello::Refusal::TooLarge));
    }

    #[tokio::test]
    async fn the_table_decides() {
        // Port 0 is never listened on, so the dial is refused every time (a released ephemeral port could be
        // taken by another test before the dial).
        let dead_port = 0;
        let table = shared(vec![
            row("stop.k", State::Stopped, 1, false),
            row("dead.k", State::Running, dead_port, false),
        ]);
        assert_eq!(
            one(&table, &quick(), &hello_for(b"nope.k"), true).await,
            Outcome::Closed(Close::UnknownName)
        );
        assert_eq!(
            one(&table, &quick(), &hello_for(b"stop.k"), true).await,
            Outcome::WakePending
        );
        assert_eq!(
            one(&table, &quick(), &hello_for(b"dead.k"), true).await,
            Outcome::ConnectFailed
        );
        let empty = Shared::new(Follower::start(None, StdInstant::now()));
        assert_eq!(
            one(&empty, &quick(), &hello_for(b"stop.k"), true).await,
            Outcome::Closed(Close::NoTable)
        );
    }

    #[tokio::test]
    async fn a_mapped_ipv4_balancer_is_trusted_and_the_source_is_canonical() {
        let (port, member_task) = member().await;
        let table = shared(vec![row("pp.k", State::Running, port, true)]);
        let config = ConnConfig {
            trusted_balancers: vec!["10.0.0.5".parse().unwrap()],
            ..quick()
        };
        let mapped: SocketAddr = "[::ffff:10.0.0.5]:40000".parse().unwrap();
        let client_addr: SocketAddr = "[::ffff:203.0.113.9]:7000".parse().unwrap();
        let (mut client, router_side) = duplex(64 * 1024);
        let mut first = proxy::encode(client_addr, "[::1]:443".parse().unwrap(), Path::Public);
        first.extend_from_slice(&hello_for(b"pp.k"));
        client.write_all(&first).await.unwrap();
        client.shutdown().await.unwrap();
        let outcome = handle(
            router_side,
            mapped,
            "[::ffff:10.0.0.2]:443".parse().unwrap(),
            &table,
            &config,
        )
        .await;
        let got = member_task.await.unwrap();
        let canonical_client: SocketAddr = "203.0.113.9:7000".parse().unwrap();
        let Header::Done { source, .. } = proxy::read(&got) else {
            unreachable!("no PROXY header at the member")
        };
        // Both addresses are IPv4 once canonical: the header goes as TCP4.
        assert_eq!(got[13], 0x11);
        assert_eq!(source, Some(canonical_client));
        assert!(matches!(outcome, Outcome::Passed { source, .. } if source == canonical_client));
    }

    /// `row` of `workspace`, whose list is `cidrs`.
    fn listed(mut row: Row, workspace: &str, cidrs: &[&str]) -> Row {
        row.workspace_id = workspace.into();
        row.allowlist_ref = Some(AllowlistRef {
            id: format!("list-{workspace}"),
            version: 1,
            mode: AllowlistMode::Allowlist,
            cidrs: cidrs.iter().copied().collect(),
        });
        row
    }

    fn denied(workspace: &str) -> Outcome {
        Outcome::Denied(Denial {
            workspace_id: workspace.into(),
            reason: DenyReason::NotListed,
        })
    }

    /// [`quick`], reporting its refusals to a `platformd` that answers every call; with the calls it counted.
    fn reporting(tag: &str) -> (ConnConfig, Arc<AtomicUsize>) {
        let (socket, calls) = crate::tests::manager(tag, 200);
        let refusals = Arc::new(Refusals::new(socket, None));
        tokio::spawn(Arc::clone(&refusals).run());
        let config = ConnConfig {
            refusals: Some(refusals),
            ..quick()
        };
        (config, calls)
    }

    async fn called(calls: &AtomicUsize, times: usize) {
        let until = async {
            while calls.load(Ordering::SeqCst) < times {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), until)
            .await
            .unwrap();
        // One more would be a refusal reported twice.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(Ordering::SeqCst), times);
    }

    #[tokio::test]
    async fn each_workspaces_own_list_decides_and_a_refusal_is_reported_once() {
        let (port, member_task) = member().await;
        let table = shared(vec![
            listed(
                row("in.k", State::Running, port, false),
                "w1",
                &["198.51.100.0/24"],
            ),
            listed(
                row("out.k", State::Running, port, false),
                "w2",
                &["203.0.113.0/24"],
            ),
        ]);
        let (config, calls) = reporting("conn-list");
        let run = async |name: &[u8]| {
            let (mut client, router_side) = duplex(64 * 1024);
            client.write_all(&hello_for(name)).await.unwrap();
            client.shutdown().await.unwrap();
            let outcome = handle(router_side, peer(), local(), &table, &config).await;
            let mut answer = Vec::new();
            client.read_to_end(&mut answer).await.unwrap();
            (outcome, answer)
        };
        let (outcome, answer) = run(b"out.k").await;
        // The client gets a close and nothing else.
        assert_eq!((outcome.label(), answer), ("refused_allowlist", Vec::new()));
        assert_eq!(outcome, denied("w2"));
        called(&calls, 1).await;
        let (outcome, answer) = run(b"in.k").await;
        assert_eq!((outcome.label(), answer), ("passed", b"pong".to_vec()));
        member_task.await.unwrap();
        called(&calls, 1).await;
    }

    #[tokio::test]
    async fn behind_a_balancer_the_list_is_asked_for_the_clients_address() {
        // The balancer is in the list, which must not help a client that is not.
        let list = ["198.51.100.20/32", "203.0.113.9/32"];
        let table = shared(vec![listed(
            row("b.k", State::Running, 1, false),
            "w",
            &list,
        )]);
        let behind = ConnConfig {
            trusted_balancers: vec![peer().ip()],
            ..quick()
        };
        let from = |client: &str| {
            let mut bytes = proxy::encode(client.parse().unwrap(), local(), Path::Public);
            bytes.extend_from_slice(&hello_for(b"b.k"));
            Reads::new(vec![bytes])
        };
        let outcome = handle(from("203.0.113.10:1"), peer(), local(), &table, &behind).await;
        assert_eq!(outcome, denied("w"));
        // Let in: no member listens on the port, so the connect is what fails.
        let outcome = handle(from("203.0.113.9:1"), peer(), local(), &table, &behind).await;
        assert_eq!(outcome, Outcome::ConnectFailed);
        // A header from any other peer is no header: an address it claims is never used.
        let outcome = handle(from("203.0.113.9:1"), peer(), local(), &table, &quick()).await;
        assert!(matches!(outcome, Outcome::Hello(_)), "{outcome:?}");
    }

    #[tokio::test]
    async fn a_refused_client_starts_nothing() {
        let stopped = row("wake.k", State::Stopped, 0, false);
        let table = Arc::new(shared(vec![listed(stopped, "w", &["203.0.113.0/24"])]));
        let (config, calls) = waking("conn-denied", 202);
        let (_client, task) = held(&table, &config).await;
        assert_eq!(task.await.unwrap(), denied("w"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(config.wake.as_ref().unwrap().held(), 0);
    }

    #[tokio::test]
    async fn a_held_connection_closes_when_the_list_no_longer_has_its_client() {
        let starting = row("wake.k", State::Starting, 0, false);
        let first = listed(starting, "w", &["198.51.100.0/24"]);
        let table = Arc::new(shared(vec![first.clone()]));
        let (reporting, reported) = reporting("conn-held-report");
        let (config, _) = waking("conn-held-list", 202);
        let config = ConnConfig {
            refusals: reporting.refusals,
            ..config
        };
        let (_client, task) = held(&table, &config).await;
        let waker = config.wake.as_ref().unwrap();
        while waker.held() == 0 {
            tokio::task::yield_now().await;
        }
        let mut row = listed(first, "w", &["203.0.113.0/24"]);
        row.version = 2;
        table
            .with(|f| f.line(Line::Put { version: 2, row }, StdInstant::now()))
            .unwrap();
        assert_eq!(task.await.unwrap(), denied("w"));
        assert_eq!(waker.held(), 0);
        called(&reported, 1).await;
    }

    #[tokio::test]
    async fn tune_sets_nodelay_keepalive_and_the_user_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, accepted) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (client, (server, _)) = (client.unwrap(), accepted.unwrap());
        for socket in [&client, &server] {
            tune(socket).unwrap();
            assert!(socket.nodelay().unwrap());
            let sock = socket2::SockRef::from(socket);
            assert!(sock.keepalive().unwrap());
            assert_eq!(sock.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
            assert_eq!(sock.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
            assert_eq!(sock.tcp_keepalive_retries().unwrap(), KEEPALIVE_RETRIES);
            #[cfg(any(target_os = "linux", target_os = "android"))]
            assert_eq!(sock.tcp_user_timeout().unwrap(), Some(USER_TIMEOUT));
        }
        assert_eq!(USER_TIMEOUT, Duration::from_secs(110));
    }

    #[test]
    fn outcomes_are_counted_by_label() {
        let counts = OutcomeCounts::default();
        counts.add(&Outcome::TooSlow);
        counts.add(&Outcome::TooSlow);
        counts.add(&Outcome::Closed(Close::NoTarget));
        let snapshot = counts.snapshot();
        assert_eq!(snapshot.get("too_slow"), Some(&2));
        assert_eq!(snapshot.get("no_target"), Some(&1));
    }

    #[test]
    fn labels_are_distinct() {
        let outcomes = [
            Outcome::Passed {
                source: peer(),
                name: String::new(),
                member_id: String::new(),
                bytes_in: 0,
                bytes_out: 0,
            },
            Outcome::Proxy(ProxyRefusal::Missing),
            Outcome::Proxy(ProxyRefusal::BadFamily),
            Outcome::Hello(hello::Refusal::NotTls),
            Outcome::TooSlow,
            Outcome::ClientGone,
            Outcome::Closed(Close::UnknownName),
            Outcome::WakePending,
            Outcome::ConnectFailed,
            Outcome::CopyFailed,
        ];
        let mut labels: Vec<_> = outcomes.iter().map(Outcome::label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), outcomes.len());
        assert_eq!(ConnConfig::default().hello_timeout, Duration::from_secs(5));
    }
}

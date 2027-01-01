// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The stream client (router.md section 4.1, 4.4): `GET /internal/v1/router-table?since=<version>` on
//! `platformd`'s program-internal listener, read line by line into the [`Shared`] follower, the snapshot file
//! written after every line that changed the table.
//!
//! On one machine (RT-T1) the listener is a Unix socket whose peer `platformd` checks ([`connect_unix`]); the
//! client-certificate form of the other installs is not built yet. Each connection starts with a [`Snapshot`] line,
//! then one [`Line`] per line, a heartbeat every 5 s. Any failure (refused connection, a status other than 200,
//! a refused line, no complete line within the line timeout, the body's end) loses the connection: the table
//! goes stale and the next connection, after a backoff of 1 s doubling to 5 s, starts from a snapshot again.
//!
//! **The snapshot file** is written while the stream is live only: after each line that changed the table,
//! and at least every [`StreamConfig::stamp_every`] (60 s) on heartbeats, so its stamp is "last known fresh"
//! and a router restarted on a quiet install does not count hours of quiet as staleness. A failed write is
//! tried again at the next line. Each write clones and sorts the table under the lock and syncs twice: fine on
//! one machine; a large table will want at most one write a second.
//!
//! **What it says**: one line on stderr when the stream's error changes and one when it comes back
//! ([`Report`]), not one a retry; one when the file cannot be written and one when it can again. A connection
//! counts as back (and the backoff starts again at its minimum) only once it has *settled*: it took its first
//! heartbeat after the snapshot. A fault that comes after the snapshot on every connection (a line this build
//! refuses, a gap) thus says one "lost" line for as long as it lasts, never "back" and "lost" a retry.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;

use crate::follow::{FollowError, Follower, LINE_TIMEOUT, Line, Shared};
use crate::snapfile;
use crate::table::{Snapshot, Table};

/// The longest line taken (the snapshot is one line): past it the connection is lost.
pub const MAX_LINE: usize = 64 * 1024 * 1024;

/// The path of the stream on the program-internal listener.
pub const PATH: &str = "/internal/v1/router-table";

/// Where the stream comes from and where the snapshot goes.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    /// `platformd`'s program-internal Unix socket.
    pub socket: PathBuf,
    /// The snapshot file (section 4.3).
    pub snapshot_file: PathBuf,
    /// No complete line for this long loses the connection ([`LINE_TIMEOUT`]).
    pub line_timeout: Duration,
    /// The first wait before reconnecting; it doubles up to `backoff_max`.
    pub backoff_min: Duration,
    /// The longest wait before reconnecting.
    pub backoff_max: Duration,
    /// The longest line taken ([`MAX_LINE`]).
    pub max_line: usize,
    /// The file is stamped again after this long without a write, while the stream is live (60 s).
    pub stamp_every: Duration,
}

impl StreamConfig {
    /// The defaults of section 4 for a socket and a file.
    #[must_use]
    pub const fn new(socket: PathBuf, snapshot_file: PathBuf) -> Self {
        Self {
            socket,
            snapshot_file,
            line_timeout: LINE_TIMEOUT,
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(5),
            max_line: MAX_LINE,
            stamp_every: Duration::from_secs(60),
        }
    }
}

/// Where the router's few lines go: stderr, or a test's sink.
type Sink = Box<dyn Fn(&str) + Send + Sync>;

/// Says what changed about the stream and the file, once per change.
pub struct Report {
    sink: Sink,
    last_error: Mutex<Option<String>>,
    file_failing: AtomicBool,
}

impl std::fmt::Debug for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Report")
            .field("file_failing", &self.file_failing)
            .finish_non_exhaustive()
    }
}

impl Default for Report {
    fn default() -> Self {
        // `eprintln!` panics when stderr fails; a lost diagnostic line must not end the stream or the writer.
        Self::new(Box::new(|line| {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "{line}");
        }))
    }
}

impl Report {
    /// A report into `sink`.
    #[must_use]
    pub fn new(sink: Sink) -> Self {
        Self {
            sink,
            last_error: Mutex::new(None),
            file_failing: AtomicBool::new(false),
        }
    }

    fn last(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A connection of the stream ended: a line if the reason is not the last one said.
    pub fn stream_lost(&self, error: &StreamError) {
        let text = error.to_string();
        let mut last = self.last();
        if last.as_deref() != Some(text.as_str()) {
            (self.sink)(&format!("krishiv-router: table stream lost: {text}"));
            *last = Some(text);
        }
    }

    /// A connection settled (its first heartbeat after the snapshot): a line if the stream had been lost.
    pub fn stream_back(&self, version: u64) {
        if self.last().take().is_some() {
            (self.sink)(&format!(
                "krishiv-router: table stream back at version {version}"
            ));
        }
    }

    fn file_failed(&self, error: &str) {
        if !self.file_failing.swap(true, Ordering::Relaxed) {
            (self.sink)(&format!(
                "krishiv-router: snapshot file not written (tried again at each line): {error}"
            ));
        }
    }

    fn file_written(&self) {
        if self.file_failing.swap(false, Ordering::Relaxed) {
            (self.sink)("krishiv-router: snapshot file written again");
        }
    }
}

/// The stream's counters for `/metrics`, and its [`Report`].
#[derive(Debug, Default)]
pub struct StreamCounters {
    /// Connections whose snapshot was taken.
    pub snapshots: AtomicU64,
    /// Connections that settled: took a heartbeat after their snapshot.
    pub settled: AtomicU64,
    /// Connections lost, for any reason.
    pub lost: AtomicU64,
    /// Snapshot file writes that failed (the router keeps serving; the file is older).
    pub file_write_failures: AtomicU64,
    /// The lines on stderr.
    pub report: Report,
}

/// Why a connection of the stream ended.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    /// Connecting or reading the socket failed.
    #[error("router table stream: {0}")]
    Io(#[from] std::io::Error),
    /// The HTTP exchange failed.
    #[error("router table stream: {0}")]
    Http(#[from] hyper::Error),
    /// The request could not be built.
    #[error("router table stream request: {0}")]
    Request(#[from] hyper::http::Error),
    /// `platformd` answered another status.
    #[error("router table stream answered {0}")]
    Status(StatusCode),
    /// No frame within the line timeout.
    #[error("router table stream silent past its timeout")]
    Silent,
    /// The body ended.
    #[error("router table stream ended")]
    Ended,
    /// A line past the longest taken.
    #[error("router table stream line longer than the longest taken")]
    TooLong,
    /// A line that is not JSON of a snapshot or a line.
    #[error("router table stream line is not valid: {0}")]
    Parse(#[from] serde_json::Error),
    /// A line the follower refused.
    #[error(transparent)]
    Follow(#[from] FollowError),
}

/// Reads the snapshot file at start. A file that cannot be used is reported and left: the router waits for
/// the stream (section 4.3).
#[must_use]
pub fn load_file(config: &StreamConfig) -> (Follower, Option<snapfile::FileError>) {
    let now = Instant::now();
    match snapfile::read(&config.snapshot_file, SystemTime::now()) {
        Ok(file) => (Follower::start(file, now), None),
        Err(e) => (Follower::start(None, now), Some(e)),
    }
}

/// Follows the stream for ever: connect, read until the connection is lost, wait, again.
pub async fn run(config: StreamConfig, shared: Arc<Shared>, counters: Arc<StreamCounters>) {
    let persist = Persist::spawn(
        config.snapshot_file.clone(),
        Arc::clone(&shared),
        Arc::clone(&counters),
    );
    let mut backoff = config.backoff_min;
    loop {
        let before = counters.settled.load(Ordering::Relaxed);
        if let Err(error) = connect_unix(&config, &shared, &counters, &persist).await {
            counters.report.stream_lost(&error);
        }
        counters.lost.fetch_add(1, Ordering::Relaxed);
        if counters.settled.load(Ordering::Relaxed) > before {
            backoff = config.backoff_min;
        }
        tokio::time::sleep(backoff).await;
        backoff = backoff.saturating_mul(2).min(config.backoff_max);
    }
}

/// Aborts a task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The one task that writes the snapshot file, in order, apart from the stream: a stalled write holds neither
/// the reading of the stream nor its deadline. The stream hands it the table it accepted (while live) with the
/// time it saw it; the file is stamped with that time, never the later time the write ran. A newer hand-over
/// replaces one not yet written.
pub struct Persist {
    nudge: Arc<tokio::sync::Notify>,
    slot: Arc<Mutex<Option<(Snapshot, SystemTime)>>>,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "read only by the tests' settle")
    )]
    busy: Arc<AtomicBool>,
    _task: AbortOnDrop,
}

impl std::fmt::Debug for Persist {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Persist").finish_non_exhaustive()
    }
}

type Slot = Arc<Mutex<Option<(Snapshot, SystemTime)>>>;

impl Persist {
    /// Starts the writer of `path`. It stops when dropped.
    #[must_use]
    pub fn spawn(path: PathBuf, shared: Arc<Shared>, counters: Arc<StreamCounters>) -> Self {
        let nudge = Arc::new(tokio::sync::Notify::new());
        let slot: Slot = Arc::new(Mutex::new(None));
        let busy = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn({
            let nudge = Arc::clone(&nudge);
            let slot = Arc::clone(&slot);
            let busy = Arc::clone(&busy);
            async move {
                loop {
                    nudge.notified().await;
                    busy.store(true, Ordering::SeqCst);
                    let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
                    if let Some((snapshot, seen)) = taken {
                        write(&path, &shared, &counters, snapshot, seen).await;
                    }
                    busy.store(false, Ordering::SeqCst);
                }
            }
        });
        Self {
            nudge,
            slot,
            busy,
            _task: AbortOnDrop(task),
        }
    }

    /// Hands the writer the table if the follower asks for a write (it does only while live), stamped `seen`:
    /// when the stream first accepted a line not yet handed over, else when it last accepted one (a failed write
    /// tried again). `None`: this connection accepted nothing, so there is no time to stamp and no write.
    fn offer(&self, shared: &Shared, seen: Option<SystemTime>) {
        let Some(seen) = seen else {
            return;
        };
        if let Some(snapshot) = shared.with(Follower::take_dirty) {
            *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((snapshot, seen));
            self.nudge.notify_one();
        }
    }
}

/// One connection over the Unix socket: until it is lost, which is always an error. When it returns the
/// follower is offline (lost), whatever ended it.
///
/// # Errors
/// Why the connection ended.
pub async fn connect_unix(
    config: &StreamConfig,
    shared: &Shared,
    counters: &StreamCounters,
    persist: &Persist,
) -> Result<(), StreamError> {
    let ended = connect_once(config, shared, counters, persist).await;
    shared.with(|f| f.lost(Instant::now()));
    ended
}

async fn connect_once(
    config: &StreamConfig,
    shared: &Shared,
    counters: &StreamCounters,
    persist: &Persist,
) -> Result<(), StreamError> {
    let since = shared.with(|f| f.table().map_or(0, Table::version));
    // Connecting and the response head are bound like a line: a peer that accepts and says nothing is lost.
    let (response, _connection) = tokio::time::timeout(config.line_timeout, async {
        let socket = UnixStream::connect(&config.socket).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(TokioIo::new(socket)).await?;
        let connection = AbortOnDrop(tokio::spawn(async move {
            let _closed = connection.await;
        }));
        let request = Request::get(format!("{PATH}?since={since}"))
            .header(header::HOST, "platformd")
            .header(header::ACCEPT, "application/x-ndjson")
            .body(Empty::new())?;
        let response = sender.send_request(request).await?;
        Ok::<_, StreamError>((response, connection))
    })
    .await
    .map_err(|_| StreamError::Silent)??;
    if response.status() != StatusCode::OK {
        return Err(StreamError::Status(response.status()));
    }
    // Every accepted line nudges the writer, so what was accepted before a refused line in the same frame is
    // still written, stamped when it was seen.
    read_body(config, shared, counters, persist, response.into_body()).await
}

async fn read_body(
    config: &StreamConfig,
    shared: &Shared,
    counters: &StreamCounters,
    persist: &Persist,
    mut body: Incoming,
) -> Result<(), StreamError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut phase = Phase::Snapshot;
    // The bound is per complete line, not per frame: a line fed a byte at a time still ends in time. Blank
    // lines are taken but do not count: only a snapshot, change or heartbeat keeps the stream live.
    let mut deadline = tokio::time::Instant::now() + config.line_timeout;
    let mut last_stamp = tokio::time::Instant::now();
    // When the first line not yet handed to the writer was accepted: the file's stamp.
    let mut accepted: Option<SystemTime> = None;
    // When the last line was accepted: the stamp of a write tried again on a frame that brought none.
    let mut last_seen: Option<SystemTime> = None;
    loop {
        let frame = tokio::time::timeout_at(deadline, body.frame())
            .await
            .map_err(|_| StreamError::Silent)?
            .ok_or(StreamError::Ended)??;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buf.extend_from_slice(&data);
        let mut start = 0;
        while let Some(end) = buf[start..].iter().position(|&b| b == b'\n') {
            if end > config.max_line {
                // What the stream accepted before the refused line is still written, stamped when seen.
                persist.offer(shared, accepted.or(last_seen));
                return Err(StreamError::TooLong);
            }
            let line = &buf[start..start + end];
            start += end + 1;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match take_line(shared, counters, line, phase) {
                Ok(next) => {
                    phase = next;
                    let now = SystemTime::now();
                    accepted.get_or_insert(now);
                    last_seen = Some(now);
                }
                Err(refused) => {
                    // A refused line leaves the follower live and the table as it was: what the stream
                    // accepted before it is handed over, stamped when seen; the caller then loses the follower.
                    persist.offer(shared, accepted.or(last_seen));
                    return Err(refused);
                }
            }
            deadline = tokio::time::Instant::now() + config.line_timeout;
        }
        buf.drain(..start);
        if buf.len() > config.max_line {
            persist.offer(shared, accepted.or(last_seen));
            return Err(StreamError::TooLong);
        }
        // Only an accepted line says the table is still fresh; a blank or unfinished one does not.
        if accepted.is_some() && last_stamp.elapsed() >= config.stamp_every {
            shared.with(Follower::mark_dirty);
            last_stamp = tokio::time::Instant::now();
        }
        persist.offer(shared, accepted.take().or(last_seen));
    }
}
/// Where a connection is: before its snapshot, after it, or settled (a heartbeat after the snapshot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Snapshot,
    Unsettled,
    Settled,
}

fn take_line(
    shared: &Shared,
    counters: &StreamCounters,
    line: &[u8],
    phase: Phase,
) -> Result<Phase, StreamError> {
    let now = Instant::now();
    if phase == Phase::Snapshot {
        let snapshot: Snapshot = serde_json::from_slice(line)?;
        shared.with(|f| f.snapshot(snapshot, now))?;
        counters.snapshots.fetch_add(1, Ordering::Relaxed);
        return Ok(Phase::Unsettled);
    }
    let line: Line = serde_json::from_slice(line)?;
    let heartbeat = match line {
        Line::Heartbeat { version } => Some(version),
        Line::Put { .. } | Line::Remove { .. } => None,
    };
    shared.with(|f| f.try_line(line))?;
    match (phase, heartbeat) {
        (Phase::Unsettled, Some(version)) => {
            counters.settled.fetch_add(1, Ordering::Relaxed);
            counters.report.stream_back(version);
            Ok(Phase::Settled)
        }
        _ => Ok(phase),
    }
}

/// Writes one snapshot stamped `seen`. A failed write asks the follower for another at the next frame.
async fn write(
    path: &std::path::Path,
    shared: &Shared,
    counters: &StreamCounters,
    snapshot: Snapshot,
    seen: SystemTime,
) {
    let path = path.to_path_buf();
    let written =
        tokio::task::spawn_blocking(move || snapfile::write(&path, &snapshot, seen)).await;
    let error = match written {
        Ok(Ok(())) => {
            counters.report.file_written();
            return;
        }
        Ok(Err(e)) => e.to_string(),
        Err(e) => e.to_string(),
    };
    shared.with(Follower::mark_dirty);
    counters.file_write_failures.fetch_add(1, Ordering::Relaxed);
    counters.report.file_failed(&error);
}

#[cfg(test)]
mod tests {
    //! Tests of the stream client against a fake `platformd` on a Unix socket that writes HTTP/1.1 by hand, so a
    //! test can split lines across chunks, go silent, or close.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use std::path::Path;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    use super::*;
    use crate::follow::Route;
    use crate::table::{Close, Row, State, Target, Wake};

    /// Waits until no write is handed over to `persist` or running.
    async fn settle(persist: &Persist) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while persist.busy.load(Ordering::SeqCst)
            || persist
                .slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        {
            assert!(Instant::now() < deadline, "the writer did not settle");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Self(crate::tests::test_dir("stream"))
        }

        fn config(&self) -> StreamConfig {
            let mut config = StreamConfig::new(self.0.join("p.sock"), self.0.join("table.json"));
            config.line_timeout = Duration::from_millis(300);
            config.backoff_min = Duration::from_millis(10);
            config.backoff_max = Duration::from_millis(20);
            config
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What the fake server does after the response head, in order.
    #[derive(Clone)]
    enum Step {
        /// One chunk.
        Chunk(String),
        /// Wait.
        Sleep(Duration),
        /// Wait until the test says go.
        Gate(Arc<tokio::sync::Notify>),
    }

    fn row(name: &str, state: State, version: u64) -> Row {
        Row {
            name: name.into(),
            org_id: "o".into(),
            workspace_id: "w".into(),
            compute_id: "c".into(),
            state,
            start_refusal: None,
            wake: Wake::OnConnect,
            targets: vec![Target {
                member_id: "m1".into(),
                address: "m1.cell".into(),
                port: 15002,
                weight: 0,
                accepts_new: true,
                proxy_protocol: false,
            }],
            allowlist_ref: None,
            version,
        }
    }

    fn snapshot_line(version: u64, rows: Vec<Row>) -> String {
        let mut text = serde_json::to_string(&Snapshot { version, rows }).unwrap();
        text.push('\n');
        text
    }

    fn line(line: &Line) -> String {
        let mut text = serde_json::to_string(line).unwrap();
        text.push('\n');
        text
    }

    async fn read_head(socket: &mut tokio::net::UnixStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if socket.read(&mut byte).await.unwrap() == 0 {
                break;
            }
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    /// Serves each accepted connection one script in turn: `(status, steps)`; then closes it. Returns the request
    /// heads it saw.
    fn serve(path: &Path, scripts: Vec<(u16, Vec<Step>)>) -> tokio::task::JoinHandle<Vec<String>> {
        let listener = UnixListener::bind(path).unwrap();
        tokio::spawn(async move {
            let mut heads = Vec::new();
            for (status, steps) in scripts {
                let (mut socket, _) = listener.accept().await.unwrap();
                heads.push(read_head(&mut socket).await);
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/x-ndjson\r\ntransfer-encoding: chunked\r\n\r\n"
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                for step in steps {
                    match step {
                        Step::Chunk(text) => {
                            let chunk = format!("{:x}\r\n{text}\r\n", text.len());
                            if socket.write_all(chunk.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                        Step::Sleep(d) => tokio::time::sleep(d).await,
                        Step::Gate(go) => go.notified().await,
                    }
                }
                let _ = socket.write_all(b"0\r\n\r\n").await;
                let _ = socket.shutdown().await;
            }
            heads
        })
    }

    /// One connection with its own writer, which is waited for before it returns.
    async fn connect(
        config: &StreamConfig,
        shared: &Arc<Shared>,
        counters: &Arc<StreamCounters>,
    ) -> Result<(), StreamError> {
        let persist = Persist::spawn(
            config.snapshot_file.clone(),
            Arc::clone(shared),
            Arc::clone(counters),
        );
        let ended = connect_unix(config, shared, counters, &persist).await;
        settle(&persist).await;
        ended
    }

    fn fresh() -> (Arc<Shared>, Arc<StreamCounters>) {
        (
            Arc::new(Shared::new(Follower::start(None, Instant::now()))),
            Arc::new(StreamCounters::default()),
        )
    }

    #[tokio::test]
    async fn snapshot_then_lines_split_across_chunks() {
        let dir = Dir::new();
        let config = dir.config();
        let put = line(&Line::Put {
            version: 3,
            row: row("b.k", State::Stopped, 3),
        });
        let (put_a, put_b) = put.split_at(10);
        let server = serve(
            &config.socket,
            vec![(
                200,
                vec![
                    Step::Chunk(snapshot_line(2, vec![row("a.k", State::Running, 2)])),
                    Step::Chunk("\n  \n".into()),
                    Step::Chunk(put_a.into()),
                    Step::Chunk(put_b.into()),
                    Step::Chunk(line(&Line::Heartbeat { version: 3 })),
                ],
            )],
        );
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Ended), "{err}");
        let heads = server.await.unwrap();
        assert!(
            heads[0].starts_with("GET /internal/v1/router-table?since=0 HTTP/1.1\r\n"),
            "{}",
            heads[0]
        );
        assert!(heads[0].to_ascii_lowercase().contains("host: platformd"));
        assert_eq!(counters.snapshots.load(Ordering::Relaxed), 1);
        assert_eq!(shared.status().version, Some(3));
        // The connection ended, so the follower is offline: a stopped row is not woken (RT-T1 never wakes one
        // without a live stream).
        assert_eq!(
            shared.route("b.k", std::net::Ipv4Addr::LOCALHOST.into()),
            Route::Close(Close::StaleNoWake)
        );
        // The file holds the last table.
        let (table, _) = snapfile::read(&config.snapshot_file, SystemTime::now())
            .unwrap()
            .unwrap();
        assert_eq!(table.version(), 3);
        assert_eq!(counters.file_write_failures.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn another_status_is_an_error() {
        let dir = Dir::new();
        let config = dir.config();
        let server = serve(&config.socket, vec![(503, vec![])]);
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(
            matches!(err, StreamError::Status(s) if s == StatusCode::SERVICE_UNAVAILABLE),
            "{err}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn silence_loses_the_connection() {
        let dir = Dir::new();
        let config = dir.config();
        let server = serve(
            &config.socket,
            vec![(
                200,
                vec![
                    Step::Chunk(snapshot_line(1, vec![])),
                    Step::Sleep(Duration::from_secs(2)),
                ],
            )],
        );
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Silent), "{err}");
        server.abort();
    }

    #[tokio::test]
    async fn bad_lines_lose_the_connection() {
        let dir = Dir::new();
        let config = dir.config();
        let gap = line(&Line::Remove {
            version: 9,
            name: "a.k".into(),
        });
        let server = serve(
            &config.socket,
            vec![
                (200, vec![Step::Chunk("\x7bnot json\n".into())]),
                (
                    200,
                    vec![Step::Chunk(snapshot_line(1, vec![])), Step::Chunk(gap)],
                ),
                (200, vec![Step::Chunk("x".repeat(64))]),
            ],
        );
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Parse(_)), "{err}");
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(
            matches!(err, StreamError::Follow(FollowError::Table(_))),
            "{err}"
        );
        assert!(!shared.with(|f| f.live()));
        let mut short = config.clone();
        short.max_line = 16;
        let err = connect(&short, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::TooLong), "{err}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn no_socket_is_an_io_error() {
        let dir = Dir::new();
        let config = dir.config();
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Io(_)), "{err}");
    }

    #[tokio::test]
    async fn a_peer_that_sends_no_response_head_is_silent() {
        let dir = Dir::new();
        let config = dir.config();
        let listener = UnixListener::bind(&config.socket).unwrap();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _head = read_head(&mut socket).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Silent), "{err}");
        peer.abort();
    }

    #[tokio::test]
    async fn a_complete_line_too_long_is_refused_before_it_is_parsed() {
        let dir = Dir::new();
        let mut config = dir.config();
        let snapshot = snapshot_line(1, vec![row("a.k", State::Running, 1)]);
        config.max_line = snapshot.len() - 2;
        // The whole line and its newline arrive in one frame, so the buffer never holds an unfinished long line.
        let server = serve(&config.socket, vec![(200, vec![Step::Chunk(snapshot)])]);
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::TooLong), "{err}");
        assert_eq!(shared.status().version, None);
        assert_eq!(counters.snapshots.load(Ordering::Relaxed), 0);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn blank_lines_do_not_keep_the_stream_live() {
        let dir = Dir::new();
        let config = dir.config();
        let mut steps = vec![Step::Chunk(snapshot_line(1, vec![]))];
        for _ in 0..10 {
            steps.push(Step::Sleep(Duration::from_millis(100)));
            steps.push(Step::Chunk("\n".into()));
        }
        let server = serve(&config.socket, vec![(200, steps)]);
        let (shared, counters) = fresh();
        let started = Instant::now();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Silent), "{err}");
        // The snapshot was accepted: the silence counted is the one after it.
        assert_eq!(shared.status().version, Some(1));
        // The line bound is 300 ms; the blank lines went on for a second.
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "{:?}",
            started.elapsed()
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_refused_line_keeps_what_its_frame_accepted() {
        let snapshot = snapshot_line(2, vec![row("a.k", State::Running, 2)]);
        let gap = line(&Line::Remove {
            version: 4,
            name: "a.k".into(),
        });
        let long = format!("{}\n", "x".repeat(snapshot.len() + 1));
        // A parse error, a version gap, a complete line too long and an unfinished one, each in the frame
        // after an accepted snapshot.
        let tails = [
            ("\x7bnot json\n".to_owned(), "parse"),
            (gap, "gap"),
            (long.clone(), "long"),
            (long.trim_end().to_owned(), "unfinished"),
        ];
        for (tail, what) in tails {
            let dir = Dir::new();
            let mut config = dir.config();
            config.max_line = snapshot.len();
            let server = serve(
                &config.socket,
                vec![(200, vec![Step::Chunk(format!("{snapshot}{tail}"))])],
            );
            let (shared, counters) = fresh();
            let err = connect(&config, &shared, &counters).await.unwrap_err();
            match what {
                "parse" => assert!(matches!(err, StreamError::Parse(_)), "{err}"),
                "gap" => assert!(
                    matches!(err, StreamError::Follow(FollowError::Table(_))),
                    "{err}"
                ),
                _ => assert!(matches!(err, StreamError::TooLong), "{what}: {err}"),
            }
            assert!(!shared.with(|f| f.live()), "{what}");
            let file = snapfile::read(&config.snapshot_file, SystemTime::now()).unwrap();
            assert!(file.is_some(), "{what}: no file");
            let (table, _) = file.unwrap();
            assert_eq!(table.version(), 2, "{what}");
            assert_eq!(counters.file_write_failures.load(Ordering::Relaxed), 0);
            server.await.unwrap();
        }
    }

    /// Counters whose report lines are kept for the test.
    fn recorded() -> (Arc<StreamCounters>, Arc<std::sync::Mutex<Vec<String>>>) {
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let counters = StreamCounters {
            report: Report::new(Box::new(move |line| {
                sink.lock().unwrap().push(line.to_owned())
            })),
            ..StreamCounters::default()
        };
        (Arc::new(counters), lines)
    }

    #[tokio::test]
    async fn a_failed_write_is_tried_again_and_said_once() {
        let dir = Dir::new();
        let mut config = dir.config();
        let missing = dir.0.join("missing");
        config.snapshot_file = missing.join("table.json");
        let (first, second) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let server = serve(
            &config.socket,
            vec![(
                200,
                vec![
                    Step::Chunk(snapshot_line(1, vec![])),
                    Step::Gate(Arc::clone(&first)),
                    Step::Chunk(line(&Line::Heartbeat { version: 1 })),
                    Step::Gate(Arc::clone(&second)),
                    Step::Chunk(line(&Line::Heartbeat { version: 1 })),
                ],
            )],
        );
        // The stream outlasts the driver's waits for a failed write, however slow a write is.
        config.line_timeout = Duration::from_secs(30);
        let shared = Arc::new(Shared::new(Follower::start(None, Instant::now())));
        let (counters, lines) = recorded();
        // Each heartbeat goes only after the write before it failed; the directory comes back before the last
        // one, and the write owed since the snapshot is made then. A driver that fails opens both gates, so the
        // server ends and the test reports the driver's panic.
        struct OpenOnPanic([Arc<tokio::sync::Notify>; 2]);
        impl Drop for OpenOnPanic {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.iter().for_each(|gate| gate.notify_one());
                }
            }
        }
        let driver = {
            let counters = Arc::clone(&counters);
            let missing = missing.clone();
            let guard = OpenOnPanic([Arc::clone(&first), Arc::clone(&second)]);
            tokio::spawn(async move {
                let _guard = guard;
                let failures = |n: u64| {
                    let counters = Arc::clone(&counters);
                    async move {
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while counters.file_write_failures.load(Ordering::Relaxed) < n {
                            assert!(Instant::now() < deadline, "write {n} did not fail");
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    }
                };
                failures(1).await;
                first.notify_one();
                failures(2).await;
                std::fs::create_dir_all(missing).unwrap();
                second.notify_one();
            })
        };
        let _ended = connect(&config, &shared, &counters).await;
        server.await.unwrap();
        driver.await.unwrap();
        assert_eq!(counters.file_write_failures.load(Ordering::Relaxed), 2);
        let (table, _) = snapfile::read(&config.snapshot_file, SystemTime::now())
            .unwrap()
            .unwrap();
        assert_eq!(table.version(), 1);
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("snapshot file not written"));
        assert!(lines[1].contains("written again"));
    }

    #[tokio::test]
    async fn a_quiet_table_is_stamped_on_heartbeats() {
        let dir = Dir::new();
        let mut config = dir.config();
        config.stamp_every = Duration::ZERO;
        // Longer than `appears`' 5 s wait: a slow first write must not end the stream before the heartbeat.
        config.line_timeout = Duration::from_secs(30);
        let removed = Arc::new(tokio::sync::Notify::new());
        let server = serve(
            &config.socket,
            vec![(
                200,
                vec![
                    Step::Chunk(snapshot_line(1, vec![])),
                    Step::Gate(Arc::clone(&removed)),
                    Step::Chunk(line(&Line::Heartbeat { version: 1 })),
                    Step::Sleep(Duration::from_millis(150)),
                ],
            )],
        );
        let (shared, counters) = fresh();
        let task = {
            let (config, shared, counters) =
                (config.clone(), Arc::clone(&shared), Arc::clone(&counters));
            tokio::spawn(async move { connect(&config, &shared, &counters).await })
        };
        let file = config.snapshot_file.clone();
        let appears = |file: PathBuf| async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !file.exists() {
                assert!(Instant::now() < deadline, "the file was not written");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        appears(file.clone()).await;
        std::fs::remove_file(&file).unwrap();
        removed.notify_one();
        // Nothing changed in the table: only the stamp writes it again.
        appears(file).await;
        let ended = task.await.unwrap();
        assert!(matches!(ended, Err(StreamError::Ended)), "{ended:?}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_blank_line_does_not_stamp_the_table() {
        let dir = Dir::new();
        let mut config = dir.config();
        config.stamp_every = Duration::ZERO;
        config.line_timeout = Duration::from_secs(30);
        let removed = Arc::new(tokio::sync::Notify::new());
        let server = serve(
            &config.socket,
            vec![(
                200,
                vec![
                    Step::Chunk(snapshot_line(1, vec![])),
                    Step::Gate(Arc::clone(&removed)),
                    Step::Chunk("\n".into()),
                ],
            )],
        );
        let (shared, counters) = fresh();
        let file = config.snapshot_file.clone();
        let remover = {
            let file = file.clone();
            tokio::spawn(async move {
                let deadline = Instant::now() + Duration::from_secs(5);
                while std::fs::remove_file(&file).is_err() && Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                removed.notify_one();
            })
        };
        // `connect` waits for the writer, so a write the blank line asked for would be on disk by now.
        let ended = connect(&config, &shared, &counters).await;
        assert!(matches!(ended, Err(StreamError::Ended)), "{ended:?}");
        remover.await.unwrap();
        server.await.unwrap();
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn a_write_tried_again_on_a_blank_line_keeps_its_time() {
        let dir = Dir::new();
        let mut config = dir.config();
        let missing = dir.0.join("missing");
        config.snapshot_file = missing.join("table.json");
        config.line_timeout = Duration::from_secs(30);
        let failed = Arc::new(tokio::sync::Notify::new());
        let server = serve(
            &config.socket,
            vec![(
                200,
                vec![
                    Step::Chunk(snapshot_line(1, vec![])),
                    Step::Gate(Arc::clone(&failed)),
                    Step::Chunk("\n".into()),
                ],
            )],
        );
        let (shared, counters) = fresh();
        let driver = {
            let counters = Arc::clone(&counters);
            tokio::spawn(async move {
                let deadline = Instant::now() + Duration::from_secs(5);
                while counters.file_write_failures.load(Ordering::Relaxed) < 1
                    && Instant::now() < deadline
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                // The snapshot was accepted before this; the blank line comes 300 ms after it.
                let seen_before = SystemTime::now();
                tokio::time::sleep(Duration::from_millis(300)).await;
                std::fs::create_dir_all(missing).unwrap();
                failed.notify_one();
                seen_before
            })
        };
        let ended = connect(&config, &shared, &counters).await;
        assert!(matches!(ended, Err(StreamError::Ended)), "{ended:?}");
        let seen_before = driver.await.unwrap();
        server.await.unwrap();
        assert_eq!(counters.file_write_failures.load(Ordering::Relaxed), 1);
        // Read 300 ms after `seen_before`, a stamp of the blank line's time would be younger than that.
        let (table, age) = snapfile::read(
            &config.snapshot_file,
            seen_before + Duration::from_millis(300),
        )
        .unwrap()
        .unwrap();
        assert_eq!(table.version(), 1);
        assert!(age >= Duration::from_millis(300), "{age:?}");
    }

    #[tokio::test]
    async fn a_line_fed_a_byte_at_a_time_still_times_out() {
        let dir = Dir::new();
        let config = dir.config();
        let mut steps = vec![Step::Chunk(snapshot_line(1, vec![]))];
        for byte in r#"{"op":"heartbeat","version":1}"#.chars() {
            steps.push(Step::Chunk(byte.to_string()));
            steps.push(Step::Sleep(Duration::from_millis(40)));
        }
        let server = serve(&config.socket, vec![(200, steps)]);
        let (shared, counters) = fresh();
        let err = connect(&config, &shared, &counters).await.unwrap_err();
        assert!(matches!(err, StreamError::Silent), "{err}");
        server.abort();
    }

    #[tokio::test]
    async fn a_refused_status_is_said_once_and_its_end_once() {
        let dir = Dir::new();
        let config = dir.config();
        let server = serve(
            &config.socket,
            vec![
                (404, vec![]),
                (404, vec![]),
                (404, vec![]),
                (
                    200,
                    vec![
                        Step::Chunk(snapshot_line(2, vec![])),
                        Step::Chunk(line(&Line::Heartbeat { version: 2 })),
                    ],
                ),
            ],
        );
        let shared = Arc::new(Shared::new(Follower::start(None, Instant::now())));
        let (counters, lines) = recorded();
        let task = tokio::spawn(run(config, Arc::clone(&shared), Arc::clone(&counters)));
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while lines.lock().unwrap().len() < 3 {
            assert!(Instant::now() < deadline, "{:?}", lines.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
        let lines = lines.lock().unwrap().clone();
        // 404 once (not three times), back once (at the heartbeat after the snapshot), then the end of the body.
        assert!(lines[0].contains("answered 404"), "{lines:?}");
        assert!(lines[1].contains("back at version 2"), "{lines:?}");
        assert!(lines[2].contains("stream ended"), "{lines:?}");
        assert!(
            lines.iter().filter(|l| l.contains("404")).count() == 1,
            "{lines:?}"
        );
        assert!(format!("{:?}", counters.report).contains("Report"));
    }

    #[tokio::test]
    async fn a_fault_after_the_snapshot_says_lost_once_and_never_back() {
        let dir = Dir::new();
        let mut config = dir.config();
        // The fourth connection stays open and quiet while the lines are counted.
        config.line_timeout = Duration::from_secs(30);
        let gap = || {
            (
                200,
                vec![
                    Step::Chunk(snapshot_line(1, vec![row("a.k", State::Running, 1)])),
                    Step::Chunk(line(&Line::Put {
                        version: 3,
                        row: row("b.k", State::Running, 3),
                    })),
                ],
            )
        };
        let server = serve(
            &config.socket,
            vec![
                gap(),
                gap(),
                gap(),
                (200, vec![Step::Sleep(Duration::from_secs(30))]),
            ],
        );
        let shared = Arc::new(Shared::new(Follower::start(None, Instant::now())));
        let (counters, lines) = recorded();
        let task = tokio::spawn(run(config, Arc::clone(&shared), Arc::clone(&counters)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while counters.lost.load(Ordering::Relaxed) < 3 {
            assert!(Instant::now() < deadline, "three connections did not end");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
        server.abort();
        assert_eq!(counters.snapshots.load(Ordering::Relaxed), 3);
        assert_eq!(counters.settled.load(Ordering::Relaxed), 0);
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("table stream lost"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("back")), "{lines:?}");
    }

    #[tokio::test]
    async fn run_reconnects_and_asks_since_its_version() {
        let dir = Dir::new();
        let config = dir.config();
        let server = serve(
            &config.socket,
            vec![
                (
                    200,
                    vec![Step::Chunk(snapshot_line(
                        4,
                        vec![row("a.k", State::Running, 4)],
                    ))],
                ),
                (500, vec![]),
                (
                    200,
                    vec![Step::Chunk(snapshot_line(
                        6,
                        vec![row("c.k", State::Running, 6)],
                    ))],
                ),
            ],
        );
        let (shared, counters) = fresh();
        let task = tokio::spawn(run(config, Arc::clone(&shared), Arc::clone(&counters)));
        let heads = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
        assert!(heads[0].contains("since=0 "), "{}", heads[0]);
        assert!(heads[1].contains("since=4 "), "{}", heads[1]);
        assert!(heads[2].contains("since=4 "), "{}", heads[2]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while counters.lost.load(Ordering::Relaxed) < 3 {
            assert!(
                Instant::now() < deadline,
                "the third connection did not end"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
        assert_eq!(shared.status().version, Some(6));
        assert_eq!(shared.status().detail(), "stale");
        assert_eq!(counters.snapshots.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn load_file_at_start() {
        let dir = Dir::new();
        let config = dir.config();
        let (follower, err) = load_file(&config);
        assert!(err.is_none());
        assert_eq!(follower.table(), None);
        snapfile::write(
            &config.snapshot_file,
            &Snapshot {
                version: 5,
                rows: vec![row("a.k", State::Running, 5)],
            },
            SystemTime::now(),
        )
        .unwrap();
        let (follower, err) = load_file(&config);
        assert!(err.is_none());
        assert_eq!(follower.status(Instant::now()).detail(), "stale");
        std::fs::write(&config.snapshot_file, b"\x7b").unwrap();
        let (follower, err) = load_file(&config);
        assert!(matches!(err, Some(snapfile::FileError::Parse(_))));
        assert_eq!(follower.table(), None);
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The whole program over TCP, with a `platformd` that only knows the ticket keys and with files in memory.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests"
)]
#![expect(
    dead_code,
    reason = "the helpers are the relay's, and not all are used here"
)]

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use krishiv_dataplane::config::DataplaneConfig;
use krishiv_dataplane::files::PlatformdFiles;
use krishiv_dataplane::server::Dataplane;
use krishiv_notebook_format::CellId;
use krishiv_platform_kernel_relay::{
    FilePlace, FilesError, FilesFuture, KernelOrder, NotebookFiles, OpenedFile, OutputStore,
    ReadVersion, Ticket, VersionName,
};
use krishiv_platform_outbound::{Client, Limits, Rules};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpStream, UnixListener};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use common::{FILE, KID, changed, claims, file_id, key, listed, token};

/// The bytes of the largest notebook.
const LARGEST: usize = 64 * 1024 * 1024;

/// Far longer than any step takes on a busy machine.
const PATIENCE: Duration = Duration::from_secs(60);

fn notebook(source: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "nbformat": 4, "nbformat_minor": 5,
        "metadata": {"krishiv": {"format_version": 1}},
        "cells": [{"id": "c1", "cell_type": "code", "metadata": {}, "source": source,
                   "execution_count": null, "outputs": []}],
    }))
    .unwrap()
}

/// One notebook in memory.
struct Memory(Mutex<(usize, Vec<u8>)>);

impl Memory {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new((1, notebook("SELECT 1")))))
    }
}

impl NotebookFiles for Memory {
    fn open<'a>(
        &'a self,
        _ticket: &'a Ticket,
        _version: &'a VersionName,
        _limit: usize,
    ) -> FilesFuture<'a, OpenedFile> {
        Box::pin(async {
            let (n, bytes) = self.0.lock().unwrap().clone();
            Ok(OpenedFile {
                place: FilePlace {
                    file_id: FILE.to_owned(),
                    volume_id: "vol_1".to_owned(),
                    volume: "main.default.files".to_owned(),
                    path: "a.ipynb".to_owned(),
                    written_by: None,
                    written_at: None,
                },
                version: ReadVersion::Head {
                    token: format!("t{n}"),
                },
                bytes,
            })
        })
    }

    fn save<'a>(
        &'a self,
        _ticket: &'a Ticket,
        _base: &'a str,
        bytes: Vec<u8>,
    ) -> FilesFuture<'a, String> {
        Box::pin(async {
            let mut file = self.0.lock().unwrap();
            *file = (file.0 + 1, bytes);
            Ok(format!("t{}", file.0))
        })
    }

    fn outputs<'a>(&'a self, _ticket: &'a Ticket) -> FilesFuture<'a, Box<dyn OutputStore>> {
        Box::pin(async { Err(FilesError::Unavailable) })
    }

    fn ended(&self, _ticket: &Ticket, _cell: &CellId, _order: &KernelOrder) -> bool {
        true
    }
}

static SOCKETS: AtomicUsize = AtomicUsize::new(0);

/// The program, running.
struct Running {
    relay: SocketAddr,
    ops: SocketAddr,
    socket: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Running {
    /// Starts the program with no `platformd` yet.
    async fn new(files: Arc<dyn NotebookFiles>, change: impl FnOnce(&mut DataplaneConfig)) -> Self {
        let n = SOCKETS.fetch_add(1, Ordering::Relaxed);
        // A test's own file name in the shared directory; nothing trusts what is there.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let socket =
            std::env::temp_dir().join(format!("kdp-program-{}-{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let mut config = DataplaneConfig::parse(
            "[dataplane]\nlisten = \"127.0.0.1:0\"\nops_listen = \"127.0.0.1:0\"\n\
             platformd_socket = \"/\"\nconsole_origin = \"https://console.example.com\"\n",
        )
        .unwrap();
        config.platformd_socket = socket.clone();
        change(&mut config);
        let program = Dataplane::bind(config, files).await.unwrap();
        let (relay, ops) = (program.address(), program.ops_address());
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(program.run(async {
            let _ = stopped.await;
        }));
        Self {
            relay,
            ops,
            socket,
            stop: Some(stop),
            task,
        }
    }

    /// Starts `platformd` and waits until the program is ready.
    async fn with_keys(self) -> Self {
        let listener = UnixListener::bind(&self.socket).unwrap();
        let list = json!({"keys": [listed(KID, &key(7))]}).to_string();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                head(&mut stream).await;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{list}",
                    list.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        timeout(PATIENCE, async {
            while !self.probe("/readyz").await.starts_with("HTTP/1.1 200") {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("ready");
        self
    }

    async fn probe(&self, path: &str) -> String {
        ask(
            self.ops,
            &format!("GET {path} HTTP/1.1\r\nhost: ops\r\nconnection: close\r\n\r\n"),
        )
        .await
    }

    fn stop(&mut self) {
        self.stop.take().expect("once").send(()).expect("running");
    }

    async fn ended(&mut self) {
        timeout(PATIENCE, &mut self.task)
            .await
            .expect("ended")
            .unwrap();
    }
}

async fn head(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.expect("a head"));
    }
    String::from_utf8(head).unwrap()
}

/// Everything the server sends until it closes the connection.
async fn rest(stream: &mut TcpStream) -> String {
    let mut all = Vec::new();
    // A reset after the answer is a close too.
    let _ = timeout(PATIENCE, stream.read_to_end(&mut all))
        .await
        .expect("closed in time");
    String::from_utf8(all).unwrap()
}

async fn open(address: SocketAddr, text: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(text.as_bytes()).await.unwrap();
    stream
}

async fn ask(address: SocketAddr, text: &str) -> String {
    rest(&mut open(address, text).await).await
}

/// The ticket of person `n`.
fn ticket(n: u8, edit: bool) -> String {
    let mut change = json!({
        "sub": format!("0190a000-0000-7000-8000-0000000001{n:02}"), "client": "token",
    });
    if edit {
        change["right"] = json!("edit");
        change["generation"] = json!(1);
    }
    token(&changed(claims(SystemTime::now()), &change))
}

fn get(n: u8, connection: &str) -> String {
    format!(
        "GET /k/notebooks/{} HTTP/1.1\r\nhost: r\r\nconnection: {connection}\r\nauthorization: Bearer {}\r\n\r\n",
        file_id(),
        ticket(n, false)
    )
}

fn put(n: u8, length: usize) -> String {
    format!(
        "PUT /k/notebooks/{} HTTP/1.1\r\nhost: r\r\nconnection: close\r\nif-match: \"t1\"\r\n\
         content-type: application/json\r\ncontent-length: {length}\r\nauthorization: Bearer {}\r\n\r\n",
        file_id(),
        ticket(n, true)
    )
}

#[tokio::test]
async fn a_notebook_is_read_through_the_program() {
    let program = Running::new(Memory::new(), |_| {}).await.with_keys().await;
    let answer = ask(program.relay, &get(1, "close")).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("SELECT 1"), "{answer}");
    let refused = ask(
        program.relay,
        &format!(
            "GET /k/notebooks/{} HTTP/1.1\r\nhost: r\r\nconnection: close\r\n\r\n",
            file_id()
        ),
    )
    .await;
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");

    assert!(program.probe("/livez").await.ends_with("ok\n"));
    let metrics = program.probe("/metrics").await;
    assert!(
        metrics.contains("content-type: text/plain; version=0.0.4"),
        "{metrics}"
    );
    assert!(metrics.contains("/k/notebooks/"), "{metrics}");
    assert!(!metrics.contains("readyz"), "{metrics}");
    // The ops routes are on their own listener only.
    let outside = ask(
        program.relay,
        "GET /metrics HTTP/1.1\r\nhost: r\r\nconnection: close\r\n\r\n",
    )
    .await;
    assert!(outside.starts_with("HTTP/1.1 404"), "{outside}");
}

#[tokio::test]
async fn it_is_not_ready_before_it_has_the_keys() {
    // A storage whose `platformd` socket is not there.
    let storage = Client::new(Rules::default(), Limits::default()).expect("a client");
    let files = PlatformdFiles::with_client(PathBuf::from("/nonexistent/socket"), storage);
    let program = Running::new(Arc::new(files), |_| {}).await;
    let probe = program.probe("/readyz").await;
    assert!(probe.starts_with("HTTP/1.1 503"), "{probe}");
    assert!(program.probe("/livez").await.starts_with("HTTP/1.1 200"));
    let early = ask(program.relay, &get(1, "close")).await;
    assert!(!early.starts_with("HTTP/1.1 200"), "{early}");

    let program = program.with_keys().await;
    // The storage does not answer, and the answer says so.
    let answer = ask(program.relay, &get(1, "close")).await;
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
}

/// Four people with two uploads each of the largest size hold all the memory for notebooks and send nothing. Others
/// wait for the deadline at most.
#[tokio::test]
async fn slow_uploads_of_the_largest_size_end_at_the_deadline() {
    let deadline = Duration::from_secs(4);
    let program = Running::new(Memory::new(), |c| {
        c.request_deadline_ms = u64::try_from(deadline.as_millis()).unwrap();
    })
    .await
    .with_keys()
    .await;
    let start = Instant::now();
    let mut slow = Vec::new();
    for n in 1..=4 {
        for _ in 0..2 {
            let mut stream = open(program.relay, &put(n, LARGEST)).await;
            stream.write_all(b"{").await.unwrap();
            slow.push(stream);
        }
    }
    sleep(deadline / 2).await;
    let fifth = ask(program.relay, &get(5, "close")).await;
    let waited = start.elapsed();
    assert!(fifth.starts_with("HTTP/1.1 200"), "{fifth}");
    assert!(
        waited >= deadline,
        "the uploads held all the memory: {waited:?}"
    );
    for mut stream in slow {
        let answer = rest(&mut stream).await;
        assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    }
}

#[tokio::test]
async fn an_unfinished_head_and_an_idle_connection_are_closed() {
    let program = Running::new(Memory::new(), |c| c.header_timeout_ms = 300)
        .await
        .with_keys()
        .await;
    ask(program.relay, "GET /k/notebooks/x HTTP/1.1\r\nhost:").await;
    let answer = ask(program.relay, &get(1, "keep-alive")).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[tokio::test]
async fn a_client_past_the_limit_waits_for_a_place() {
    let program = Running::new(Memory::new(), |c| c.max_connections = 1)
        .await
        .with_keys()
        .await;
    let first = open(program.relay, "GET ").await;
    let mut second = open(program.relay, &get(1, "close")).await;
    let mut byte = [0; 1];
    let early = timeout(Duration::from_millis(400), second.read_exact(&mut byte)).await;
    assert!(early.is_err(), "served beside the first");
    drop(first);
    let answer = rest(&mut second).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[tokio::test]
async fn a_stop_lets_a_running_save_end() {
    let files = Memory::new();
    let mut program = Running::new(Arc::clone(&files) as Arc<dyn NotebookFiles>, |_| {})
        .await
        .with_keys()
        .await;
    let body = serde_json::to_vec(&json!({
        "nbformat": 4, "nbformat_minor": 5, "metadata": {"krishiv": {"format_version": 1}},
        "cells": [{"id": "c1", "cell_type": "code", "metadata": {}, "source": "SELECT 2",
                   "execution_count": null, "outputs": []}],
    }))
    .unwrap();
    let (first, second) = body.split_at(20);
    let mut saving = open(program.relay, &put(1, body.len())).await;
    saving.write_all(first).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    program.stop();
    timeout(PATIENCE, async {
        while TcpStream::connect(program.relay).await.is_ok() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no new clients");
    let probe = program.probe("/readyz").await;
    assert!(probe.starts_with("HTTP/1.1 503"), "{probe}");
    saving.write_all(second).await.unwrap();
    let answer = rest(&mut saving).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    program.ended().await;
    let saved = files.0.lock().unwrap().1.clone();
    assert!(String::from_utf8(saved).unwrap().contains("SELECT 2"));
}

#[tokio::test]
async fn a_stop_does_not_wait_longer_than_its_timeout() {
    let mut program = Running::new(Memory::new(), |c| c.stop_timeout_ms = 300)
        .await
        .with_keys()
        .await;
    let mut stuck = open(program.relay, &put(1, 1_000)).await;
    sleep(Duration::from_millis(300)).await;
    let start = Instant::now();
    program.stop();
    program.ended().await;
    // The default request deadline is two minutes.
    assert!(start.elapsed() < Duration::from_secs(30));
    assert_eq!(rest(&mut stuck).await, "");
}

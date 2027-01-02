// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay's storage against a `platformd` and an object store that answer what a test tells them to.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests"
)]
#![expect(dead_code, reason = "not all helpers are used here")]

mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use krishiv_dataplane::files::PlatformdFiles;
use krishiv_platform_kernel_relay::{
    FilesError, NotebookFiles as _, ReadVersion, Ticket, VersionName,
};
use krishiv_platform_outbound::client::{tls_config, webpki_roots};
use krishiv_platform_outbound::{
    Client, Dial, DialFuture, Http, Limits, Resolve, ResolveFuture, Rules,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream, UnixListener};

use common::{changed, claims, keys, token};

const NOTEBOOK: &str = "{\"cells\":[]}";

/// Every name is at one public address.
#[derive(Debug)]
struct Public;

impl Resolve for Public {
    fn resolve<'a>(&'a self, _host: &'a str, port: u16) -> ResolveFuture<'a> {
        let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), port);
        Box::pin(async move { Ok(vec![address]) })
    }
}

/// Whatever is dialled, the fake store is reached.
#[derive(Debug)]
struct To(SocketAddr);

impl Dial for To {
    fn dial(&self, _addr: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(self.0))
    }
}

/// Reads until the request's head and the body it declares have arrived.
async fn request(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> String {
    let mut read = Vec::new();
    let mut part = [0; 4096];
    loop {
        let n = stream.read(&mut part).await.unwrap();
        read.extend_from_slice(&part[..n]);
        let text = String::from_utf8_lossy(&read).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")?
                        .trim()
                        .parse()
                        .ok()
                })
                .unwrap_or(0);
            if body.len() >= length || n == 0 {
                return text;
            }
        }
        assert!(n > 0, "the request ended early: {text}");
    }
}

fn answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// What was asked of the two fakes.
#[derive(Default)]
struct Asked {
    platformd: Vec<String>,
    storage: Vec<String>,
}

struct World {
    files: PlatformdFiles,
    asked: Arc<Mutex<Asked>>,
    socket: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// A `platformd` that answers `status` and `body`, and a store that answers `stored`.
async fn world(name: &str, status: &'static str, body: Value, stored: &'static str) -> World {
    in_turn(name, vec![(status, body)], stored).await
}

/// As [`world`], with a `platformd` that gives each answer once, in order, and then the last one again.
async fn in_turn(name: &str, answers: Vec<(&'static str, Value)>, stored: &'static str) -> World {
    let asked = Arc::new(Mutex::new(Asked::default()));
    let socket = std::env::temp_dir().join(format!("dp-files-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let platformd = UnixListener::bind(&socket).unwrap();
    let store = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let store_address = store.local_addr().unwrap();
    let log = Arc::clone(&asked);
    tokio::spawn(async move {
        for at in 0..=usize::MAX {
            let (status, body) = &answers[at.min(answers.len() - 1)];
            let (mut stream, _) = platformd.accept().await.unwrap();
            let text = request(&mut stream).await;
            log.lock().unwrap().platformd.push(text);
            let _ = stream
                .write_all(answer(status, &body.to_string()).as_bytes())
                .await;
        }
    });
    let log = Arc::clone(&asked);
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = store.accept().await.unwrap();
            let text = request(&mut stream).await;
            log.lock().unwrap().storage.push(text);
            let named = answer("200 OK", stored).replacen("\r\n", "\r\netag: \"stored\"\r\n", 1);
            let _ = stream.write_all(named.as_bytes()).await;
        }
    });
    let client = Client::with_parts(
        Rules {
            http: Http::Always,
            ..Rules::default()
        },
        Limits::default(),
        Arc::new(Public),
        Arc::new(To(store_address)),
        tls_config(webpki_roots()).unwrap(),
    );
    World {
        files: PlatformdFiles::with_client(socket.clone(), client),
        asked,
        socket,
    }
}

fn found(size: usize) -> Value {
    json!({
        "url": "http://bucket.example/o?sig=secret", "etag": "\"stored\"",
        "volume": "main.default.files", "volume_id": "vol_1", "path": "a.ipynb", "size": size, "version": "v7",
        "modified_at": "2026-12-30T00:00:00Z", "modified_by": {"id": "p1", "name": "Ann"},
    })
}

fn ticket() -> (String, Ticket) {
    let now = SystemTime::now();
    presented(now, &claims(now))
}

/// The ticket of a person who has the notebook open to edit, the only one a save comes with.
fn editing() -> (String, Ticket) {
    let now = SystemTime::now();
    presented(
        now,
        &changed(claims(now), &json!({"right": "edit", "generation": 3})),
    )
}

fn presented(now: SystemTime, claims: &Value) -> (String, Ticket) {
    let text = token(claims);
    let ticket = keys().verify(&text, now).expect("a ticket");
    (text, ticket)
}

#[tokio::test]
async fn the_current_version_is_read_with_the_persons_ticket() {
    let world = world("read", "200 OK", found(NOTEBOOK.len()), NOTEBOOK).await;
    let (text, ticket) = ticket();
    let opened = world
        .files
        .open(&ticket, &VersionName::Head, 1024)
        .await
        .expect("the notebook");
    assert_eq!(opened.bytes, NOTEBOOK.as_bytes());
    assert_eq!(opened.version, ReadVersion::Head { token: "v7".into() });
    assert_eq!(opened.place.volume, "main.default.files");
    assert_eq!(opened.place.written_by.expect("a writer").name, "Ann");

    let asked = world.asked.lock().unwrap();
    let request = &asked.platformd[0];
    assert!(
        request.starts_with("POST /internal/v1/notebook-files:authorize "),
        "{request}"
    );
    let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["ticket"], text);
    assert_eq!(body["verb"], "read");
    assert_eq!(body["file_id"], opened.place.file_id);
    // The second ask is no second download.
    assert_eq!(sent(&asked.platformd[1])["verb"], "check");
    assert_eq!(asked.platformd.len(), 2);
    // The store gets no credential of the person's or the program's.
    let fetched = asked.storage[0].to_ascii_lowercase();
    assert!(fetched.starts_with("get /o?sig=secret "), "{fetched}");
    assert!(!fetched.contains("authorization") && !fetched.contains(&text.to_ascii_lowercase()));
}

#[tokio::test]
async fn a_refusal_of_platformd_reads_nothing() {
    for (name, status, expected) in [
        ("forbidden", "403 Forbidden", FilesError::NotFound),
        ("gone", "404 Not Found", FilesError::NotFound),
        ("busy", "503 Service Unavailable", FilesError::Unavailable),
    ] {
        let world = world(name, status, json!({}), NOTEBOOK).await;
        let (_, ticket) = ticket();
        let refused = world.files.open(&ticket, &VersionName::Head, 1024).await;
        assert_eq!(refused.expect_err(name), expected, "{name}");
        assert!(world.asked.lock().unwrap().storage.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_notebook_over_the_limit_is_not_fetched() {
    let world = world("large", "200 OK", found(2048), NOTEBOOK).await;
    let (_, ticket) = ticket();
    let refused = world.files.open(&ticket, &VersionName::Head, 1024).await;
    assert_eq!(
        refused.expect_err("large"),
        FilesError::TooLarge { bytes: 2048 }
    );
    assert!(world.asked.lock().unwrap().storage.is_empty());
}

#[tokio::test]
async fn bytes_of_another_length_are_not_given_the_version() {
    let world = world("changed", "200 OK", found(NOTEBOOK.len() + 1), NOTEBOOK).await;
    let (_, ticket) = ticket();
    let refused = world.files.open(&ticket, &VersionName::Head, 1024).await;
    assert_eq!(refused.expect_err("changed"), FilesError::Unavailable);
}

#[tokio::test]
async fn bytes_read_while_another_save_lands_are_not_given_the_version() {
    let mut later = found(NOTEBOOK.len());
    later["version"] = json!("v8");
    later.as_object_mut().unwrap().remove("url");
    let answers = vec![("200 OK", found(NOTEBOOK.len())), ("200 OK", later)];
    let world = in_turn("overwritten", answers, NOTEBOOK).await;
    let (_, ticket) = ticket();
    let refused = world.files.open(&ticket, &VersionName::Head, 1024).await;
    assert_eq!(refused.expect_err("overwritten"), FilesError::Unavailable);
}

#[tokio::test]
async fn bytes_read_while_the_file_moves_are_not_given_to_it() {
    let mut later = found(NOTEBOOK.len());
    later["path"] = json!("b.ipynb");
    later.as_object_mut().unwrap().remove("url");
    let answers = vec![("200 OK", found(NOTEBOOK.len())), ("200 OK", later)];
    let world = in_turn("moved", answers, NOTEBOOK).await;
    let (_, ticket) = ticket();
    let refused = world.files.open(&ticket, &VersionName::Head, 1024).await;
    assert_eq!(refused.expect_err("moved"), FilesError::Unavailable);
}

#[tokio::test]
async fn an_object_the_catalog_did_not_record_is_not_given_the_version() {
    // Written over in the store itself: the same length, another `ETag`.
    let mut recorded = found(NOTEBOOK.len());
    recorded["etag"] = json!("\"before\"");
    let world = world("outside", "200 OK", recorded, NOTEBOOK).await;
    let (_, ticket) = ticket();
    let refused = world.files.open(&ticket, &VersionName::Head, 1024).await;
    assert_eq!(refused.expect_err("outside"), FilesError::Unavailable);
}

#[tokio::test]
async fn an_earlier_version_is_not_read_yet() {
    let world = world("earlier", "200 OK", found(1), NOTEBOOK).await;
    let (_, ticket) = ticket();
    let refused = world
        .files
        .open(&ticket, &VersionName::Numbered(1), 1024)
        .await;
    assert_eq!(refused.expect_err("earlier"), FilesError::Unavailable);
    assert!(world.asked.lock().unwrap().platformd.is_empty());
}

fn upload() -> Value {
    let digest = STANDARD.encode(Sha256::digest(NOTEBOOK));
    json!({
        "url": "http://bucket.example/s?sig=secret",
        "headers": [["content-length", "12"], ["if-none-match", "*"], ["x-amz-checksum-sha256", digest]],
        "handle_id": "h1",
    })
}

fn sent(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn a_save_is_authorized_uploaded_and_committed() {
    let answers = vec![("200 OK", upload()), ("200 OK", json!({ "version": "v8" }))];
    let world = in_turn("save", answers, "").await;
    let (text, ticket) = editing();
    let token = world
        .files
        .save(&ticket, "v7", NOTEBOOK.as_bytes().to_vec())
        .await
        .expect("saved");
    assert_eq!(token, "v8");

    let asked = world.asked.lock().unwrap();
    let authorize = sent(&asked.platformd[0]);
    assert_eq!(authorize["verb"], "write");
    assert_eq!(authorize["ticket"], text);
    assert_eq!(authorize["base_version"], "v7");
    assert_eq!(authorize["size"], NOTEBOOK.len());
    let digest = STANDARD.encode(Sha256::digest(NOTEBOOK));
    assert_eq!(authorize["checksum_sha256"], digest);
    assert!(
        asked.platformd[1].starts_with("POST /internal/v1/notebook-files:commit "),
        "{}",
        asked.platformd[1]
    );
    let commit = sent(&asked.platformd[1]);
    assert_eq!(commit["handle_id"], "h1");
    assert_eq!(commit["file_id"], authorize["file_id"]);

    let put = &asked.storage[0];
    let lower = put.to_ascii_lowercase();
    assert!(lower.starts_with("put /s?sig=secret "), "{put}");
    assert!(lower.contains("if-none-match: *"), "{put}");
    assert!(
        put.to_ascii_lowercase().contains(&format!(
            "x-amz-checksum-sha256: {}",
            digest.to_ascii_lowercase()
        )),
        "{put}"
    );
    assert_eq!(lower.matches("content-length:").count(), 1, "{put}");
    assert!(put.ends_with(NOTEBOOK), "{put}");
    assert!(!lower.contains("authorization") && !put.contains(&text));
}

#[tokio::test]
async fn a_refused_save_uploads_nothing() {
    let conflict = |class: &str| json!({ "error": { "class": class } });
    for (name, status, body, expected) in [
        (
            "stale",
            "409 Conflict",
            conflict("KRISHIV_NOTEBOOK_CHANGED"),
            FilesError::Changed { by: None, at: None },
        ),
        (
            "taken",
            "409 Conflict",
            conflict("KRISHIV_NOTEBOOK_BEING_EDITED"),
            FilesError::BeingEdited,
        ),
        (
            "ended",
            "409 Conflict",
            conflict("KRISHIV_FILE_HANDLE_ENDED"),
            FilesError::Unavailable,
        ),
        ("readonly", "403 Forbidden", json!({}), FilesError::NotFound),
        (
            "quota",
            "403 Forbidden",
            json!({ "error": { "code": "quota_exceeded" } }),
            FilesError::OverQuota,
        ),
    ] {
        let world = world(name, status, body, "").await;
        let (_, ticket) = editing();
        let refused = world.files.save(&ticket, "v7", b"{}".to_vec()).await;
        assert_eq!(refused.expect_err(name), expected, "{name}");
        assert!(world.asked.lock().unwrap().storage.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_save_that_is_not_committed_has_no_version() {
    let answers = vec![
        ("200 OK", upload()),
        (
            "409 Conflict",
            json!({ "error": { "class": "KRISHIV_NOTEBOOK_CHANGED" } }),
        ),
    ];
    let world = in_turn("lost", answers, "").await;
    let (_, ticket) = editing();
    let refused = world
        .files
        .save(&ticket, "v7", NOTEBOOK.as_bytes().to_vec())
        .await;
    assert_eq!(
        refused.expect_err("lost"),
        FilesError::Changed { by: None, at: None }
    );
}

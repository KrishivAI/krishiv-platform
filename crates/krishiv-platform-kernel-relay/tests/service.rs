// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay's routes, with the files and the outputs in memory.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code: a failure is a failed test"
)]

mod common;

use std::collections::BTreeMap;
use std::io::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use common::{FILE, KERNEL, changed, claims, keys, token};
use krishiv_notebook_format::{CellId, source_hash};
use krishiv_platform_http::{ErrorLog, FrameConfig, Metrics};
use krishiv_platform_kernel_relay::{
    FilePlace, FilesError, FilesFuture, KernelOrder, MAX_BODY_BYTES, MAX_OPENED_BYTES,
    NotebookFiles, OpenedFile, OutputStore, ReadVersion, ServiceConfig, StoreError, StoreFuture,
    StoredEntry, StoredObject, Ticket, TicketKeys, VersionName, WriteCondition, Writer, service,
};
use krishiv_platform_types::{FileId, PlatformId as _};
use serde_json::{Value, json};
use tower::ServiceExt as _;

const CONSOLE: &str = "https://console.example.com";
/// Text of a cell or an output: it may reach the person and nobody else.
const MARKER: &str = "marker-7c1f";

type Objects = Arc<Mutex<BTreeMap<String, (Vec<u8>, u64)>>>;

/// One person's outputs.
#[derive(Clone, Default)]
struct Memory(Objects);

impl OutputStore for Memory {
    fn list(&self) -> StoreFuture<'_, Vec<StoredEntry>> {
        let objects = self.0.lock().unwrap();
        let all = objects
            .iter()
            .map(|(cell, (bytes, _))| StoredEntry {
                cell: CellId::parse(cell).unwrap(),
                bytes: bytes.len() as u64,
            })
            .collect();
        Box::pin(async move { Ok(all) })
    }

    fn read<'a>(&'a self, cell: &'a CellId) -> StoreFuture<'a, Option<StoredObject>> {
        let objects = self.0.lock().unwrap();
        let found = objects.get(cell.as_str()).map(|(bytes, n)| StoredObject {
            bytes: bytes.clone(),
            version: format!("v{n}"),
        });
        Box::pin(async move { Ok(found) })
    }

    fn write<'a>(
        &'a self,
        cell: &'a CellId,
        bytes: Vec<u8>,
        condition: &'a WriteCondition,
    ) -> StoreFuture<'a, String> {
        let mut objects = self.0.lock().unwrap();
        let now = objects.get(cell.as_str()).map(|(_, n)| *n);
        let answer = if condition.holds(now.map(|n| format!("v{n}")).as_deref()) {
            let next = now.unwrap_or(0) + 1;
            objects.insert(cell.to_string(), (bytes, next));
            Ok(format!("v{next}"))
        } else {
            Err(StoreError::Condition)
        };
        Box::pin(async move { answer })
    }

    fn delete<'a>(&'a self, cell: &'a CellId, _version: &'a str) -> StoreFuture<'a, ()> {
        self.0.lock().unwrap().remove(cell.as_str());
        Box::pin(async move { Ok(()) })
    }
}

/// One notebook, whose head has the token `t1`.
struct Files {
    bytes: Mutex<Vec<u8>>,
    outputs: Memory,
    ended: bool,
    saves: AtomicBool,
}

impl NotebookFiles for Files {
    fn saves(&self) -> bool {
        self.saves.load(Ordering::Relaxed)
    }

    fn open<'a>(
        &'a self,
        _ticket: &'a Ticket,
        version: &'a VersionName,
        limit: usize,
    ) -> FilesFuture<'a, OpenedFile> {
        assert_eq!(limit, MAX_OPENED_BYTES);
        let version = match version {
            VersionName::Head => Ok(ReadVersion::Head { token: "t1".into() }),
            VersionName::Numbered(1) => Ok(ReadVersion::Earlier),
            VersionName::Numbered(_) => Err(FilesError::VersionGone),
            VersionName::Stored(_) => Err(FilesError::Unavailable),
        };
        let bytes = self.bytes.lock().unwrap().clone();
        Box::pin(async move {
            Ok(OpenedFile {
                place: FilePlace {
                    file_id: FILE.into(),
                    volume: "main.work.files".into(),
                    volume_id: "vol_1".into(),
                    path: "a.ipynb".into(),
                    written_by: None,
                    written_at: None,
                },
                version: version?,
                bytes,
            })
        })
    }

    fn save<'a>(
        &'a self,
        _ticket: &'a Ticket,
        base: &'a str,
        bytes: Vec<u8>,
    ) -> FilesFuture<'a, String> {
        let answer = if base == "t1" {
            *self.bytes.lock().unwrap() = bytes;
            Ok("t2".to_owned())
        } else {
            Err(FilesError::Changed {
                by: Some(Writer {
                    id: "u2".into(),
                    name: "Ravi".into(),
                }),
                at: Some("2026-12-19T08:00:00Z".into()),
            })
        };
        Box::pin(async move { answer })
    }

    fn outputs<'a>(&'a self, _ticket: &'a Ticket) -> FilesFuture<'a, Box<dyn OutputStore>> {
        let outputs: Box<dyn OutputStore> = Box::new(self.outputs.clone());
        Box::pin(async move { Ok(outputs) })
    }

    fn ended(&self, _ticket: &Ticket, _cell: &CellId, _order: &KernelOrder) -> bool {
        self.ended
    }
}

/// The service and what it wrote to its log.
struct Relay {
    router: Router,
    files: Arc<Files>,
    log: Arc<Mutex<Vec<String>>>,
    metrics: Arc<Metrics>,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("JSON")
    }

    /// The status and the class, or the code where there is none.
    fn refusal(&self) -> (u16, String) {
        let body = self.json();
        let error = &body["error"];
        let name = error["class"].as_str().or(error["code"].as_str());
        (
            self.status.as_u16(),
            name.expect("an error's name").to_owned(),
        )
    }
}

fn notebook(source: &str) -> Vec<u8> {
    json!({
        "nbformat": 4, "nbformat_minor": 5, "metadata": {"krishiv": {"format_version": 1}},
        "cells": [{
            "id": "c1", "cell_type": "code", "metadata": {}, "source": source, "execution_count": 3,
            "outputs": [{"output_type": "stream", "name": "stdout", "text": "embedded"}]
        }]
    })
    .to_string()
    .into_bytes()
}

fn sql_output(text: &str) -> Vec<u8> {
    json!({"execution": "s1", "source_hash": source_hash("select 1"), "state": "done",
        "outputs": [{"output_type": "display_data", "metadata": {}, "data": {"text/plain": text}}]})
    .to_string()
    .into_bytes()
}

fn kernel_output() -> Vec<u8> {
    json!({"format": 1, "execution": "m", "kernel": KERNEL, "kernel_no": 1, "exec_no": 9, "seq": 0,
        "outputs": [{"output_type": "stream", "name": "stdout", "text": MARKER}]})
    .to_string()
    .into_bytes()
}

impl Relay {
    fn new() -> Self {
        Self::with(keys(), true)
    }

    fn with(keys: TicketKeys, ended: bool) -> Self {
        let files = Arc::new(Files {
            bytes: Mutex::new(notebook(MARKER)),
            outputs: Memory::default(),
            ended,
            saves: AtomicBool::new(true),
        });
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&log);
        let metrics = Arc::new(Metrics::new());
        let frame = FrameConfig {
            metrics: Arc::clone(&metrics),
            error_log: ErrorLog::new(move |line| {
                lines
                    .lock()
                    .unwrap()
                    .push(serde_json::to_string(line).unwrap());
            }),
            ..FrameConfig::default()
        };
        let config = ServiceConfig {
            console_origin: HeaderValue::from_static(CONSOLE),
            frame,
        };
        let shared: Arc<dyn NotebookFiles> = files.clone();
        Self {
            router: service(shared, Arc::new(keys), config),
            files,
            log,
            metrics,
        }
    }

    fn put(&self, cell: &str, bytes: Vec<u8>) {
        let mut objects = self.files.outputs.0.lock().unwrap();
        objects.insert(cell.to_owned(), (bytes, 1));
    }

    /// Sends a request as the console does.
    async fn send(&self, call: Call) -> Answer {
        let mut request = Request::builder()
            .method(call.method)
            .uri(format!("/k/notebooks/{}", call.path));
        for (name, value) in call.headers {
            request = request.header(name, value);
        }
        let request = request.body(call.body).expect("a request");
        let answer = self.router.clone().oneshot(request).await.expect("answers");
        let (parts, body) = answer.into_parts();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: to_bytes(body, usize::MAX).await.expect("a body").to_vec(),
        }
    }
}

/// [`FILE`] as the console writes it in a path.
fn file_id() -> String {
    FileId::from_uuid(FILE.parse().expect("a uuid")).to_string()
}

struct Call {
    method: &'static str,
    path: String,
    headers: Vec<(&'static str, String)>,
    body: Body,
}

impl Call {
    /// A call of the notebook's own route plus `rest`, from the console, with a ticket of this right.
    fn new(method: &'static str, rest: &str, right: &Value) -> Self {
        Self::with(method, rest, &ticket(right)).header("origin", CONSOLE)
    }

    /// The same without an origin.
    fn with(method: &'static str, rest: &str, ticket: &str) -> Self {
        Self {
            method,
            path: format!("{}{rest}", file_id()),
            headers: vec![("authorization", format!("Bearer {ticket}"))],
            body: Body::empty(),
        }
    }

    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }

    fn body(mut self, body: impl Into<Body>) -> Self {
        self.body = body.into();
        self
    }
}

fn ticket(change: &Value) -> String {
    token(&changed(claims(SystemTime::now()), change))
}

fn reads() -> Value {
    json!({})
}

fn edits() -> Value {
    json!({"right": "edit", "generation": 1})
}

fn runs() -> Value {
    json!({"right": "run"})
}

fn refused(status: u16, name: &str) -> (u16, String) {
    (status, name.to_owned())
}

/// A body that fails the test when it is read.
fn untouched() -> Body {
    Body::from_stream(tokio_stream::iter(std::iter::from_fn(
        || -> Option<Result<Vec<u8>, std::io::Error>> { panic!("the body was read") },
    )))
}

#[tokio::test]
async fn where_nothing_can_be_saved_a_notebook_is_read_only() {
    let relay = Relay::new();
    let view = relay.send(Call::new("GET", "", &reads())).await.json();
    assert!(view.get("read_only").is_none() && view.get("saving_unavailable").is_none());

    relay.files.saves.store(false, Ordering::Relaxed);
    let view = relay.send(Call::new("GET", "", &reads())).await.json();
    assert_eq!(view["read_only"], true);
    assert_eq!(view["saving_unavailable"], true);
    assert_eq!(view["version_token"], "t1");
}

#[tokio::test]
async fn a_notebook_is_read_with_its_version() {
    let relay = Relay::new();
    let head = relay.send(Call::new("GET", "", &reads())).await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(head.headers["content-type"], "application/json");
    assert_eq!(head.headers["cache-control"], "no-store");
    let view = head.json();
    assert_eq!(view["version_token"], "t1");
    assert_eq!(view["notebook"]["cells"][0]["source"], json!([MARKER]));
    assert_eq!(view["notebook"]["cells"][0]["outputs"], json!([]));

    let shown = relay
        .send(Call::new(
            "GET",
            "?version=s1&embedded_outputs=true",
            &reads(),
        ))
        .await;
    let view = shown.json();
    assert_eq!(
        view["notebook"]["cells"][0]["outputs"][0]["text"],
        "embedded"
    );
    assert!(view.get("version_token").is_none());

    for (rest, status, name) in [
        ("?version=s9", 409, "KRISHIV_FILE_VERSION_GONE"),
        ("?version=xabc", 503, "KRISHIV_NOTEBOOK_UNAVAILABLE"),
        ("?version=9", 400, "invalid_request"),
        ("?revision=s1", 400, "invalid_request"),
        (":rename", 404, "not_found"),
        ("/cells", 404, "not_found"),
    ] {
        let answer = relay.send(Call::new("GET", rest, &reads())).await;
        assert_eq!(answer.refusal(), refused(status, name), "{rest}");
    }
}

#[tokio::test]
async fn a_request_needs_one_valid_ticket() {
    let relay = Relay::new();
    let other_key = common::signed(
        &json!({"alg": "ES256", "kid": common::KID}),
        &claims(SystemTime::now()),
        &common::key(8),
    );
    let good = ticket(&reads());
    let without = Call {
        headers: vec![("origin", CONSOLE.to_owned())],
        ..Call::new("GET", "", &reads())
    };
    let basic = Call {
        headers: vec![("authorization", format!("Basic {good}"))],
        ..Call::new("GET", "", &reads())
    };
    let twice = Call::new("GET", "", &reads()).header("authorization", &format!("Bearer {good}"));
    let ended = ticket(&json!({"iat": 1, "exp": 61}));
    for call in [
        without,
        basic,
        twice,
        Call::with("GET", "", &other_key),
        Call::with("GET", "", &ended),
        Call::with("PUT", "", &other_key).body(untouched()),
    ] {
        let answer = relay.send(call).await;
        assert_eq!(answer.refusal(), refused(401, "unauthenticated"));
    }

    let starting = Relay::with(TicketKeys::new(), true);
    let answer = starting.send(Call::new("GET", "", &reads())).await;
    assert_eq!(
        answer.refusal(),
        refused(503, "KRISHIV_NOTEBOOK_UNAVAILABLE")
    );
}

#[tokio::test]
async fn a_ticket_of_another_notebook_finds_nothing() {
    let relay = Relay::new();
    let copy = json!({"file_id": null, "git_copy_id": FILE});
    for change in [json!({"file_id": KERNEL}), copy] {
        for (method, rest) in [
            ("GET", ""),
            ("GET", ":download"),
            ("GET", "/outputs"),
            ("DELETE", "/outputs"),
        ] {
            let answer = relay.send(Call::new(method, rest, &change)).await;
            assert_eq!(answer.refusal(), refused(404, "not_found"));
        }
    }
    let other = changed(edits(), &json!({"file_id": KERNEL}));
    let answer = relay
        .send(Call::new("PUT", "", &other).body(untouched()))
        .await;
    assert_eq!(answer.refusal(), refused(404, "not_found"));
}

#[tokio::test]
async fn a_browsers_ticket_works_only_on_the_console() {
    let relay = Relay::new();
    let by_cookie = ticket(&reads());
    let by_token = ticket(&json!({"client": "token"}));
    let get = |ticket: &str| Call::with("GET", "", ticket);
    let delete = |ticket: &str| Call::with("DELETE", "/outputs", ticket);
    let site = |call: Call, site: &str| call.header("sec-fetch-site", site);
    for (call, status) in [
        (get(&by_token), 200),
        (delete(&by_token), 200),
        (get(&by_token).header("origin", CONSOLE), 200),
        (get(&by_token).header("origin", "https://evil.example"), 403),
        (get(&by_cookie).header("origin", CONSOLE), 200),
        (site(get(&by_cookie), "same-origin"), 200),
        (get(&by_cookie), 403),
        (site(get(&by_cookie), "same-site"), 403),
        (site(get(&by_cookie), "cross-site"), 403),
        (site(delete(&by_cookie), "same-origin"), 403),
        (delete(&by_cookie).header("origin", CONSOLE), 200),
        (get(&by_cookie).header("origin", "null"), 403),
        (
            get(&by_cookie)
                .header("origin", CONSOLE)
                .header("origin", "https://evil.example"),
            403,
        ),
        // The console's cookie changes nothing.
        (get(&by_token).header("cookie", "krishiv_session=abc"), 200),
        (get(&by_cookie).header("cookie", "krishiv_session=abc"), 403),
    ] {
        let headers = format!("{} {:?}", call.method, &call.headers[1..]);
        assert_eq!(relay.send(call).await.status.as_u16(), status, "{headers}");
    }
}

#[tokio::test]
async fn each_write_needs_its_own_right() {
    let relay = Relay::new();
    let with_kernel = json!({"right": "run", "kernel_id": KERNEL});
    for (rest, change) in [
        ("", reads()),
        ("", runs()),
        ("/outputs?cell=c1", reads()),
        ("/outputs?cell=c1", edits()),
        ("/outputs?cell=c1", with_kernel),
    ] {
        let call = Call::new("PUT", rest, &change)
            .header("if-match", "\"t1\"")
            .body(untouched());
        let answer = relay.send(call).await;
        assert_eq!(answer.refusal(), refused(403, "permission_denied"));
    }
    for change in [edits(), runs()] {
        let answer = relay.send(Call::new("GET", "", &change)).await;
        assert_eq!(answer.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_save_names_the_version_it_changes() {
    let relay = Relay::new();
    let save = |tag: Option<&str>, body: Vec<u8>| {
        let call = Call::new("PUT", "", &edits()).body(body);
        match tag {
            Some(tag) => call.header("if-match", tag),
            None => call,
        }
    };
    for tag in [None, Some("*"), Some("t1")] {
        let answer = relay.send(save(tag, notebook("2"))).await;
        assert_eq!(answer.refusal(), refused(400, "invalid_request"), "{tag:?}");
    }
    let late = relay.send(save(Some("\"t0\""), notebook("2"))).await;
    assert_eq!(late.refusal(), refused(409, "KRISHIV_NOTEBOOK_CHANGED"));
    assert!(String::from_utf8_lossy(&late.body).contains("Ravi"));

    let saved = relay.send(save(Some("\"t1\""), notebook("2"))).await;
    assert_eq!(saved.json(), json!({"version_token": "t2"}));
    let kept = String::from_utf8(relay.files.bytes.lock().unwrap().clone()).unwrap();
    assert!(!kept.contains("embedded"), "a save keeps no output");

    let broken = relay
        .send(save(Some("\"t1\""), MARKER.as_bytes().to_vec()))
        .await;
    assert_eq!(broken.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!String::from_utf8_lossy(&broken.body).contains(MARKER));
}

/// Slow uploads of one person hold their own part of the budget, not the one of others.
#[tokio::test]
async fn slow_uploads_of_one_person_do_not_stop_another() {
    let relay = Arc::new(Relay::new());
    let slow: Vec<_> = (0..12)
        .map(|_| {
            let relay = Arc::clone(&relay);
            let stuck = Body::from_stream(tokio_stream::pending::<Result<Vec<u8>, Error>>());
            let call = Call::new("PUT", "", &edits())
                .header("if-match", "\"t1\"")
                .body(stuck);
            tokio::spawn(async move { relay.send(call).await.status })
        })
        .collect();
    let within = Duration::from_secs(10);
    let other = json!({"sub": "0190a000-0000-7000-8000-0000000000b2"});
    // Lets every upload get as far as it can.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let read = tokio::time::timeout(within, relay.send(Call::new("GET", "", &other)));
    assert_eq!(read.await.expect("no wait").status, StatusCode::OK);
    // Their own next request waits, and goes on when the uploads end.
    let own = Call::new("GET", "", &reads());
    let mut own = Box::pin(relay.send(own));
    let soon = tokio::time::timeout(Duration::from_millis(50), &mut own);
    assert!(soon.await.is_err());
    assert!(slow.iter().all(|upload| !upload.is_finished()));
    slow.iter().for_each(tokio::task::JoinHandle::abort);
    let read = tokio::time::timeout(within, own);
    assert_eq!(read.await.expect("a turn").status, StatusCode::OK);
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused() {
    let relay = Relay::new();
    let (opened, cell) = (MAX_OPENED_BYTES + 1, MAX_BODY_BYTES + 1);
    for (rest, right, tag, size, class) in [
        (
            "",
            edits(),
            "if-match",
            opened,
            "KRISHIV_NOTEBOOK_TOO_LARGE",
        ),
        (
            "/outputs?cell=c1",
            runs(),
            "if-match",
            cell,
            "KRISHIV_NOTEBOOK_OUTPUT_TOO_LARGE",
        ),
    ] {
        let call = || Call::new("PUT", rest, &right).header(tag, "\"t1\"");
        // Said before: nothing is read.
        let said = call()
            .header("content-length", &size.to_string())
            .body(untouched());
        assert_eq!(relay.send(said).await.refusal(), refused(413, class));
        // Not said: the read stops at the limit.
        let chunks = tokio_stream::iter(
            std::iter::repeat_n(vec![b' '; 1 << 20], size.div_ceil(1 << 20))
                .map(Ok::<_, std::io::Error>),
        );
        let unsaid = call().body(Body::from_stream(chunks));
        assert_eq!(relay.send(unsaid).await.refusal(), refused(413, class));
    }
}

#[tokio::test]
async fn an_output_is_written_read_and_cleared() {
    let relay = Relay::new();
    let write = |condition: (&'static str, &str)| {
        Call::new("PUT", "/outputs?cell=c1", &runs())
            .header(condition.0, condition.1)
            .body(sql_output(MARKER))
    };
    let first = relay.send(write(("if-none-match", "*"))).await;
    assert_eq!(first.json(), json!({"object_version": "v1"}));
    let next = relay.send(write(("if-match", "\"v1\""))).await;
    assert_eq!(next.json(), json!({"object_version": "v2"}));
    let late = relay.send(write(("if-match", "\"v1\""))).await;
    assert_eq!(late.status, StatusCode::CONFLICT);
    let no_condition = Call::new("PUT", "/outputs?cell=c1", &runs()).body(sql_output("a"));
    let no_cell = Call::new("PUT", "/outputs", &runs())
        .header("if-none-match", "*")
        .body(untouched());
    let bad_cell = Call::new("GET", "/outputs?cell=a/b", &reads());
    for call in [no_condition, no_cell, bad_cell] {
        let answer = relay.send(call).await;
        assert_eq!(answer.refusal(), refused(400, "invalid_request"));
    }

    for rest in ["/outputs", "/outputs?cell=c1"] {
        let found = relay.send(Call::new("GET", rest, &reads())).await.json();
        assert_eq!(found["cells"][0]["cell_id"], "c1");
        assert_eq!(
            found["cells"][0]["outputs"][0]["data"]["text/plain"],
            MARKER
        );
    }
    let cleared = relay
        .send(Call::new("DELETE", "/outputs?cell=c1", &reads()))
        .await;
    assert_eq!(cleared.json(), json!({"refused_cells": []}));
    let found = relay.send(Call::new("GET", "/outputs", &reads())).await;
    assert_eq!(found.json()["cells"], json!([]));
}

#[tokio::test]
async fn a_running_cell_keeps_its_output() {
    let relay = Relay::with(keys(), false);
    relay.put("c1", kernel_output());
    relay.put("c2", sql_output("a"));
    let one = relay
        .send(Call::new("DELETE", "/outputs?cell=c1", &reads()))
        .await;
    assert_eq!(one.refusal(), refused(409, "KRISHIV_NOTEBOOK_CELL_RUNNING"));
    let all = relay.send(Call::new("DELETE", "/outputs", &reads())).await;
    assert_eq!(all.json(), json!({"refused_cells": ["c1"]}));
}

#[tokio::test]
async fn a_download_has_the_persons_outputs_if_asked() {
    let relay = Relay::new();
    relay.put("c1", kernel_output());
    let plain = relay.send(Call::new("GET", ":download", &reads())).await;
    assert_eq!(plain.headers["content-type"], "application/x-ipynb+json");
    assert_eq!(plain.headers["content-disposition"], "attachment");
    assert_eq!(plain.headers["x-content-type-options"], "nosniff");
    assert_eq!(plain.json()["cells"][0]["outputs"], json!([]));

    let mine = relay
        .send(Call::new("GET", ":download?outputs=mine", &reads()))
        .await
        .json();
    assert_eq!(mine["cells"][0]["outputs"][0]["text"], MARKER);
    assert_eq!(mine["cells"][0]["execution_count"], 9);

    let metrics = relay.metrics.render();
    assert!(
        metrics.contains("/k/notebooks/{file}:download"),
        "{metrics}"
    );
    assert!(
        !metrics.contains(FILE) && !metrics.contains(&file_id()),
        "{metrics}"
    );

    let other = relay
        .send(Call::new("GET", ":download?outputs=all", &reads()))
        .await;
    assert_eq!(other.refusal(), refused(400, "invalid_request"));
}

#[tokio::test]
async fn no_content_reaches_the_log_or_an_error() {
    let relay = Relay::new();
    relay.put("c1", MARKER.as_bytes().to_vec());
    relay.put("c2", kernel_output());
    let edit = |body: Vec<u8>| {
        Call::new("PUT", "", &edits())
            .header("if-match", "\"t0\"")
            .body(body)
    };
    let output = |body: Vec<u8>| {
        Call::new("PUT", "/outputs?cell=c2", &runs())
            .header("if-match", "\"v7\"")
            .body(body)
    };
    let unknown = json!({"nbformat": 4, MARKER: 1, "cells": MARKER}).to_string();
    for call in [
        edit(MARKER.into()),
        edit(notebook(MARKER)),
        edit(unknown.clone().into()),
        output(MARKER.into()),
        output(sql_output(MARKER)),
        output(json!({"execution": "a", MARKER: 1}).to_string().into()),
        output(unknown.into()),
        Call::new("GET", "?version=xabc", &reads()),
    ] {
        let answer = relay.send(call).await;
        assert!(answer.status.is_client_error() || answer.status.is_server_error());
        let body = String::from_utf8_lossy(&answer.body).into_owned();
        assert!(!body.contains(MARKER), "{body}");
    }
    *relay.files.bytes.lock().unwrap() = MARKER.into();
    let damaged = relay.send(Call::new("GET", "", &reads())).await;
    assert_eq!(damaged.status, StatusCode::UNPROCESSABLE_ENTITY);
    let found = relay.send(Call::new("GET", "/outputs", &reads())).await;
    assert_eq!(found.status, StatusCode::OK);

    let log = relay.log.lock().unwrap().join("\n");
    assert!(!log.contains(MARKER), "{log}");
    assert!(!log.contains("eyJ"), "a ticket in the log: {log}");
}

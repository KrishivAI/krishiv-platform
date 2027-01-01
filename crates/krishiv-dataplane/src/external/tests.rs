// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(clippy::expect_used, reason = "tests")]

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use krishiv_platform_types::{OperationId, PlatformId as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;

use super::*;

const PASSWORD: &str = "pass-7f1c-marker";
const TASK: &str = "0190a000-0000-7000-8000-000000000001";

/// Far longer than any step takes on a busy machine.
const PATIENCE: Duration = Duration::from_secs(60);

static SOCKETS: AtomicUsize = AtomicUsize::new(0);

/// The calls that were answered: the path and the body.
type Calls = Arc<Mutex<Vec<(String, String)>>>;

/// What a call gets: a status and a body, or nothing, and the connection is closed.
type Answer = Option<(u16, String)>;

struct Fake {
    socket: PathBuf,
    calls: Calls,
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Fake {
    fn named(&self, end: &str) -> Vec<String> {
        let calls = self.calls.lock().expect("the calls");
        let of = calls.iter().filter(|(path, _)| path.ends_with(end));
        of.map(|(_, body)| body.clone()).collect()
    }

    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        timeout(PATIENCE, async {
            while !done(self) {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect(what);
    }
}

async fn request(stream: &mut UnixStream) -> (String, String) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.expect("a head"));
    }
    let head = String::from_utf8(head).expect("text").to_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .and_then(|n| n.parse().ok())
        .expect("a length");
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.expect("a body");
    let path = head.split(' ').nth(1).expect("a path").to_owned();
    (path, String::from_utf8(body).expect("text"))
}

/// A `platformd` that answers as `answer` says, given the path and how often that path was called before.
fn platformd(answer: impl Fn(&str, usize) -> Answer + Send + 'static) -> Fake {
    let n = SOCKETS.fetch_add(1, Ordering::Relaxed);
    // A test's own file name in the shared directory; nothing trusts what is there.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let socket = std::env::temp_dir().join(format!("kdp-external-{}-{n}.sock", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).expect("bind");
    let calls = Calls::default();
    let kept = Arc::clone(&calls);
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let (path, body) = request(&mut stream).await;
            let before = {
                let mut calls = kept.lock().expect("the calls");
                let before = calls.iter().filter(|(p, _)| *p == path).count();
                calls.push((path.clone(), body));
                before
            };
            if let Some((status, body)) = answer(&path, before) {
                let length = match status {
                    204 => String::new(),
                    _ => format!("content-length: {}\r\n", body.len()),
                };
                let text = format!("HTTP/1.1 {status} X\r\n{length}\r\n{body}");
                let _ = stream.write_all(text.as_bytes()).await;
            }
        }
    });
    Fake { socket, calls }
}

fn task() -> OperationId {
    OperationId::from_uuid(TASK.parse().expect("an id"))
}

/// A task of an outside catalog. The others do not tell their connector, as an older `platformd` does not.
fn claimed_of(connector: &str, kind: &str) -> Answer {
    let task = json!({
        "task": task().to_string(), "kind": kind, "connector": connector, "expires_in_seconds": 30,
    });
    Some((200, task.to_string()))
}

/// A catalog at this machine, which the role refuses.
fn catalog() -> Value {
    json!({
        "uri": "https://127.0.0.1:1/api/catalog", "auth": "bearer", "credential": PASSWORD, "refuse": ["10.0.0.9"],
        "table": {"schema": "sales", "name": "orders", "view": false}, "expires_in_seconds": 29.5,
    })
}

fn claimed(kind: &str, seconds: u64) -> Answer {
    let task = json!({"task": task().to_string(), "kind": kind, "expires_in_seconds": seconds});
    Some((200, task.to_string()))
}

/// A target at this machine, which the role refuses.
fn target() -> Value {
    json!({
        "host": "127.0.0.1", "port": 5432, "database": "sales", "user": "reader", "password": PASSWORD,
        "tls": "verify-full", "refuse": ["10.0.0.9"], "statement_timeout_seconds": 300, "expires_in_seconds": 29.5,
    })
}

struct Running {
    ready: watch::Receiver<bool>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

fn start(fake: &Fake) -> Running {
    let (ready, is_ready) = watch::channel(false);
    let (stop, stopping) = watch::channel(false);
    let worker = Worker {
        platformd: Platformd::new(fake.socket.clone()),
        rules: Rules::new(Vec::new(), false),
        net: Net::system(),
        ready,
        pace: Pace {
            idle: Duration::from_millis(20),
            first_retry: Duration::from_millis(1),
            slowest_retry: Duration::from_millis(20),
        },
    };
    Running {
        ready: is_ready,
        stop,
        task: tokio::spawn(Arc::new(worker).run(stopping)),
    }
}

impl Running {
    async fn end(self) {
        self.stop.send(true).expect("running");
        timeout(PATIENCE, self.task)
            .await
            .expect("in time")
            .expect("no panic");
    }
}

#[tokio::test]
async fn a_claimed_test_is_made_and_reported_without_the_password() {
    let fake = platformd(|path, before| match path {
        "/internal/v1/external/tasks:claim" if before == 0 => claimed("test", 30),
        path if path.ends_with(":resolve") => Some((200, target().to_string())),
        _ => Some((204, String::new())),
    });
    let role = start(&fake);
    fake.until("a report", |f| !f.named(":finish").is_empty())
        .await;
    fake.until("the next claim", |f| f.named("tasks:claim").len() > 1)
        .await;
    assert!(*role.ready.borrow());
    role.end().await;

    let resolved = format!("/internal/v1/external/tasks/{}:resolve", task());
    let [instance] = fake.named(&resolved).try_into().expect("asked once");
    let instance: Value = serde_json::from_str(&instance).expect("JSON");
    let [report] = fake.named(":finish").try_into().expect("told once");
    assert!(!report.contains(PASSWORD));
    let report: Value = serde_json::from_str(&report).expect("JSON");
    let not_run = |name: &str| json!({"name": name, "result": "not_run"});
    let expected = json!({
        "instance": instance["instance"],
        "checks": [
            {"name": "reach", "result": "failed", "reason": "egress_refused"},
            not_run("tls"), not_run("login"), not_run("database"), not_run("read_tables"), not_run("cdc_setup"),
        ],
    });
    assert_eq!(report, expected);
}

#[tokio::test]
async fn a_claimed_listing_is_made_and_reported_on_its_own_route() {
    let fake = platformd(|path, before| match path {
        "/internal/v1/external/tasks:claim" if before == 0 => claimed("listing", 30),
        path if path.ends_with(":resolve") => Some((200, target().to_string())),
        // The first try is lost; the next one sends the same.
        path if path.ends_with(":listing") && before == 0 => None,
        _ => Some((204, String::new())),
    });
    let role = start(&fake);
    fake.until("the next claim", |f| f.named("tasks:claim").len() > 1)
        .await;
    role.end().await;

    assert!(fake.named(":finish").is_empty());
    let resolved = format!("/internal/v1/external/tasks/{}:resolve", task());
    let [instance] = fake.named(&resolved).try_into().expect("asked once");
    let instance: Value = serde_json::from_str(&instance).expect("JSON");
    let path = format!("/internal/v1/external/tasks/{}:listing", task());
    let [lost, report] = fake.named(&path).try_into().expect("told twice");
    assert_eq!(lost, report);
    // The target is at this machine, which the role refuses for a listing as for a test.
    let report: Value = serde_json::from_str(&report).expect("JSON");
    let expected = json!({"instance": instance["instance"], "reason": "egress_refused"});
    assert_eq!(report, expected);
}

#[tokio::test]
async fn a_test_without_its_connection_reports_nothing() {
    let without = |name: &str| {
        let mut target = target();
        target.as_object_mut().expect("an object").remove(name);
        target.to_string()
    };
    for resolved in [
        Some((404, "{}".to_owned())),
        Some((409, "{}".to_owned())),
        Some((503, "{}".to_owned())),
        // An older `platformd` that names no addresses to refuse.
        Some((200, without("refuse"))),
        None,
    ] {
        let fake = platformd(move |path, before| match path {
            "/internal/v1/external/tasks:claim" if before == 0 => claimed("test", 30),
            path if path.ends_with(":resolve") => resolved.clone(),
            _ => Some((204, String::new())),
        });
        let role = start(&fake);
        fake.until("the next claim", |f| f.named("tasks:claim").len() > 1)
            .await;
        role.end().await;
        assert_eq!(fake.named(":resolve").len(), 1);
        assert!(fake.named(":finish").is_empty());
    }
}

#[tokio::test]
async fn the_tasks_of_a_catalog_are_reported_on_their_routes() {
    for (kind, route) in [
        ("test", ":finish"),
        ("listing", ":listing"),
        ("table", ":listing"),
    ] {
        let fake = platformd(move |path, before| match path {
            "/internal/v1/external/tasks:claim" if before == 0 => claimed_of("iceberg_rest", kind),
            path if path.ends_with(":resolve") => Some((200, catalog().to_string())),
            _ => Some((204, String::new())),
        });
        let role = start(&fake);
        fake.until("the next claim", |f| f.named("tasks:claim").len() > 1)
            .await;
        role.end().await;

        let [report] = fake.named(route).try_into().expect("told once");
        assert!(!report.contains(PASSWORD), "{kind}");
        let mut report: Value = serde_json::from_str(&report).expect("JSON");
        report
            .as_object_mut()
            .expect("an object")
            .remove("instance");
        let not_run = |name: &str| json!({"name": name, "result": "not_run"});
        let expected = if kind == "test" {
            json!({"checks": [
                {"name": "reach", "result": "failed", "reason": "egress_refused"},
                not_run("tls"), not_run("login"), not_run("catalog"),
            ]})
        } else {
            json!({"reason": "egress_refused"})
        };
        assert_eq!(report, expected, "{kind}");
    }
}

#[tokio::test]
async fn a_task_that_this_version_does_not_know_is_not_resolved() {
    for (connector, kind) in [
        ("postgres", "sample"),
        ("postgres", "table"),
        ("iceberg_rest", "sample"),
        ("hive", "test"),
    ] {
        let fake = platformd(move |path, before| match path {
            "/internal/v1/external/tasks:claim" if before == 0 => claimed_of(connector, kind),
            _ => Some((204, String::new())),
        });
        let role = start(&fake);
        fake.until("the next claim", |f| f.named("tasks:claim").len() > 1)
            .await;
        role.end().await;
        assert!(fake.named(":resolve").is_empty(), "{connector} {kind}");
    }
}

#[tokio::test]
async fn a_report_is_tried_again_until_it_is_answered() {
    let fake = platformd(|path, before| match path {
        "/internal/v1/external/tasks:claim" if before == 0 => claimed("test", 30),
        path if path.ends_with(":resolve") => Some((200, target().to_string())),
        path if path.ends_with(":finish") => match before {
            0 => None,
            1 => Some((503, "{}".to_owned())),
            _ => Some((404, "{}".to_owned())),
        },
        _ => Some((204, String::new())),
    });
    let role = start(&fake);
    fake.until("the next claim", |f| f.named("tasks:claim").len() > 1)
        .await;
    role.end().await;
    let reports = fake.named(":finish");
    assert_eq!(reports.len(), 3);
    assert!(reports.iter().all(|r| Some(r) == reports.first()));
}

#[tokio::test]
async fn the_role_is_ready_while_platformd_answers_it() {
    let fake = platformd(|_, before| match before {
        0 | 1 => Some((403, "{}".to_owned())),
        _ => Some((204, String::new())),
    });
    let mut role = start(&fake);
    assert!(!*role.ready.borrow());
    timeout(PATIENCE, role.ready.wait_for(|ready| *ready))
        .await
        .expect("in time")
        .expect("running");
    assert!(fake.named("tasks:claim").len() >= 3);
    role.end().await;
}

#[tokio::test]
async fn a_stop_ends_the_role_and_its_ops_listener() {
    // Nobody answers at this path, so the role waits for its next try.
    let config = ExternalConfig {
        ops_listen: "127.0.0.1:0".parse().expect("an address"),
        platformd_socket: PathBuf::from("/nonexistent/platformd.sock"),
        egress_deny: Vec::new(),
        allow_host: false,
        max_tests: 2,
        stop_timeout_ms: 1_000,
    };
    let role = External::bind(config).await.expect("bound");
    let ops = role.ops_address();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(role.run(async {
        let _ = stopped.await;
    }));
    let mut stream = tokio::net::TcpStream::connect(ops)
        .await
        .expect("the ops listener");
    stream
        .write_all(b"GET /readyz HTTP/1.1\r\nhost: o\r\nconnection: close\r\n\r\n")
        .await
        .expect("asked");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.expect("an answer");
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    stop.send(()).expect("running");
    timeout(PATIENCE, task)
        .await
        .expect("in time")
        .expect("no panic");
    assert!(tokio::net::TcpStream::connect(ops).await.is_err());
}

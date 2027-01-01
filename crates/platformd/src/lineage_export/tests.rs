// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The export against a real Postgres and a local receiver: the order, the cursor, a receiver that fails or refuses,
//! what is left out, and the turns of several copies. The test resolver names a public address and the test dial
//! reaches the local receiver.
#![expect(clippy::expect_used, reason = "tests")]

use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use krishiv_platform_outbound::client::{DialFuture, tls_config, webpki_roots};
use krishiv_platform_outbound::{Client, Dial, Egress, Limits, Resolve, ResolveFuture};
use krishiv_platform_records::openlineage::run_id;
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::Secret;
use serde_json::Value;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

use super::sealer::{HeaderOf, HeaderSealer};
use super::sender::{LineageSender, Poster};
use super::store::{self, Setting};
use crate::root_key::{RootKeyFiles, RootKeys};

type TestResult = Result<(), Box<dyn Error>>;

const HOST: &str = "lineage.example.com";

#[derive(Debug)]
struct Public;

impl Resolve for Public {
    fn resolve<'a>(&'a self, _: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(vec![SocketAddr::from(([93, 184, 216, 34], port))]) })
    }
}

#[derive(Debug)]
struct ToLocal(SocketAddr);

impl Dial for ToLocal {
    fn dial(&self, _: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(self.0))
    }
}

/// A receiver: answers each request with `status`, and keeps the requests that it read whole.
#[derive(Clone)]
struct Receiver {
    /// Run as the database's admin when the next request arrives, before it is answered.
    on_request: Arc<tokio::sync::Mutex<Option<(PgConnection, &'static str)>>>,
    status: Arc<Mutex<u16>>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Receiver {
    async fn start() -> Result<(Self, SocketAddr), io::Error> {
        let this = Self {
            on_request: Arc::default(),
            status: Arc::new(Mutex::new(201)),
            requests: Arc::default(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let serves = this.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let serves = serves.clone();
                tokio::spawn(async move { serves.serve(tcp).await });
            }
        });
        Ok((this, addr))
    }

    async fn serve(&self, mut tcp: TcpStream) {
        let mut read = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let Ok(n @ 1..) = tcp.read(&mut chunk).await else {
                return;
            };
            read.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&read);
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let head = head.to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: ")?.parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() < length {
                continue;
            }
            if let Some((mut admin, sql)) = self.on_request.lock().await.take() {
                sqlx::query(sql)
                    .execute(&mut admin)
                    .await
                    .expect("the change during the request");
            }
            let event = serde_json::from_str(body).expect("JSON");
            self.requests.lock().expect("lock").push((head, event));
            break;
        }
        let status = *self.status.lock().expect("lock");
        let answer =
            format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        let _ = tcp.write_all(answer.as_bytes()).await;
    }

    fn answer(&self, status: u16) {
        *self.status.lock().expect("lock") = status;
    }

    fn events(&self) -> Vec<Value> {
        let requests = self.requests.lock().expect("lock");
        requests.iter().map(|(_, event)| event.clone()).collect()
    }

    /// Each event's type and the name of its first output.
    fn told(&self) -> Vec<(String, String)> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        self.events()
            .iter()
            .map(|event| {
                (
                    text(&event["eventType"]),
                    text(&event["outputs"][0]["name"]),
                )
            })
            .collect()
    }

    /// The outputs of the runs that were completed, in order.
    fn completed(&self) -> Vec<String> {
        self.told()
            .into_iter()
            .filter_map(|(kind, name)| (kind == "COMPLETE").then_some(name))
            .collect()
    }
}

struct World {
    db: TestDb,
    receiver: Receiver,
    addr: SocketAddr,
    org: Uuid,
    ws: Uuid,
}

impl World {
    /// One workspace whose export is on, without a header.
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'a', 'a')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'w', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let (receiver, addr) = Receiver::start().await?;
        let world = Self {
            db,
            receiver,
            addr,
            org,
            ws,
        };
        world.set(&on()).await?;
        Ok(world)
    }

    async fn set(&self, setting: &Setting) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        store::write(&mut tx, self.org, self.ws, Uuid::new_v4(), setting).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn setting(&self) -> Result<Setting, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let setting = store::read(&mut tx, self.org, self.ws).await?;
        tx.rollback().await?;
        Ok(setting.ok_or("no setting")?)
    }

    fn sender(&self, sealer: HeaderSealer) -> Result<LineageSender, Box<dyn Error>> {
        let tls = tls_config(webpki_roots())?;
        let egress = Egress {
            allow_private_hosts: vec![HOST.to_owned()],
            ..Egress::default()
        };
        let poster = Poster::with(&egress, |rules| {
            Ok(Client::with_parts(
                rules,
                Limits::default(),
                Arc::new(Public),
                Arc::new(ToLocal(self.addr)),
                tls.clone(),
            ))
        })?;
        Ok(LineageSender::new(
            self.db.store.clone(),
            poster,
            sealer,
            "https://k.example/",
        ))
    }

    async fn pass(&self) -> Result<bool, Box<dyn Error>> {
        Ok(self.sender(HeaderSealer(None))?.pass().await?)
    }

    /// Runs `sql` as the database's admin.
    async fn run(&self, sql: &'static str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(sql).execute(&mut admin).await?;
        Ok(())
    }

    /// A run that read `s3://lake/in` and wrote `s3://lake/<key>`, committed as the `position`th.
    async fn ran(&self, key: &str, position: i64) -> TestResult {
        self.edge(
            key,
            0,
            "s3://lake/in",
            &format!("s3://lake/{key}"),
            position,
        )
        .await
    }

    async fn edge(
        &self,
        key: &str,
        part: u32,
        source: &str,
        target: &str,
        position: i64,
    ) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO lineage_events (org_id, workspace_id, id, at, day, kind, event_source, event_key, \
                 source_node, source_kind, source_text, target_node, target_kind, target_text, session_id, query_id, \
                 principal_id, principal_kind, is_copy, position, positioned_at) \
             VALUES ($1, $2, gen_random_uuid(), now(), date_trunc('day', now(), 'UTC'), 'query', 'engine', \
                     $3, $5, 'path', $5, $6, 'path', $6, 's', $4, 'p', 'person', false, $7, now())",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(format!("{key}/{part}"))
        .bind(key)
        .bind(source)
        .bind(target)
        .bind(position)
        .execute(&mut admin)
        .await?;
        Ok(())
    }
}

/// On, to the test's receiver, from the beginning.
fn on() -> Setting {
    Setting {
        enabled: true,
        url: Some(format!("http://{HOST}/api/v1/lineage")),
        header_name: None,
        header_value: None,
        namespace: "krishiv://w".to_owned(),
        include_sql: false,
        include_personal: false,
        version: 1,
        position: 0,
        attempts: 0,
        failing_since: None,
        next_try_at: None,
        last_success_at: None,
        last_error: None,
        last_error_at: None,
        failed_runs: 0,
    }
}

#[tokio::test]
async fn finished_runs_are_sent_once_and_in_order() -> TestResult {
    let w = World::new().await?;
    w.ran("a", 1).await?;
    w.ran("b", 2).await?;
    assert!(w.pass().await?);
    assert!(!w.pass().await?, "nothing is left");
    let told = w.receiver.told();
    let told: Vec<_> = told.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(
        told,
        [
            ("START", "a"),
            ("COMPLETE", "a"),
            ("START", "b"),
            ("COMPLETE", "b")
        ]
    );
    let events = w.receiver.events();
    assert_eq!(events[0]["run"]["runId"], events[1]["run"]["runId"]);
    assert_ne!(events[0]["run"]["runId"], events[2]["run"]["runId"]);
    assert_eq!(events[1]["job"]["namespace"], "krishiv://w");
    assert_eq!(events[1]["inputs"][0]["namespace"], "s3://lake");
    assert_eq!(events[1]["inputs"][0]["name"], "in");
    let now = w.setting().await?;
    assert_eq!((now.position, now.failed_runs), (2, 0));
    assert!(now.last_success_at.is_some());
    Ok(())
}

#[tokio::test]
async fn nothing_is_sent_while_it_is_off_or_the_workspace_is_deleted() -> TestResult {
    let w = World::new().await?;
    w.ran("a", 1).await?;
    w.set(&Setting {
        enabled: false,
        ..on()
    })
    .await?;
    assert!(!w.pass().await?);
    w.set(&on()).await?;
    w.run("UPDATE workspaces SET deleted_at = now()").await?;
    assert!(!w.pass().await?);
    assert!(w.receiver.events().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_receiver_that_fails_is_left_alone_and_then_gets_the_same_run() -> TestResult {
    let w = World::new().await?;
    w.ran("a", 1).await?;
    w.ran("b", 2).await?;
    w.receiver.answer(503);
    w.pass().await?;
    w.pass().await?;
    assert_eq!(w.receiver.events().len(), 1, "the pause holds");
    let failing = w.setting().await?;
    assert_eq!((failing.position, failing.attempts), (0, 1));
    assert_eq!(failing.last_error.as_deref(), Some("status_503"));
    assert!(failing.failing_since.is_some() && failing.next_try_at.is_some());

    w.receiver.answer(200);
    w.run("UPDATE lineage_exports SET next_try_at = now()")
        .await?;
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["a", "b"]);
    let events = w.receiver.events();
    assert_eq!(events[0]["run"]["runId"], events[1]["run"]["runId"]);
    let now = w.setting().await?;
    assert_eq!((now.position, now.attempts, now.failed_runs), (2, 0, 0));
    assert_eq!((now.failing_since, now.next_try_at), (None, None));
    Ok(())
}

#[tokio::test]
async fn a_run_that_the_receiver_refuses_is_counted_and_holds_up_nothing() -> TestResult {
    for status in [400, 413, 422] {
        let w = World::new().await?;
        w.ran("a", 1).await?;
        w.ran("b", 2).await?;
        w.receiver.answer(status);
        w.pass().await?;
        let now = w.setting().await?;
        assert_eq!((now.position, now.failed_runs), (2, 2), "{status}");
        assert_eq!(now.last_error, Some(format!("status_{status}")));
        assert_eq!(now.next_try_at, None);
    }
    Ok(())
}

#[tokio::test]
async fn after_a_day_of_failure_the_runs_older_than_a_day_are_given_up() -> TestResult {
    let w = World::new().await?;
    w.ran("old", 1).await?;
    w.edge("old", 1, "s3://lake/in2", "s3://lake/old", 2)
        .await?;
    w.ran("older", 3).await?;
    w.run("UPDATE lineage_events SET positioned_at = now() - interval '25 hours'")
        .await?;
    w.ran("new", 4).await?;
    w.run("UPDATE lineage_exports SET attempts = 9, failing_since = now() - interval '25 hours', next_try_at = now()")
        .await?;
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["new"]);
    let now = w.setting().await?;
    assert_eq!((now.position, now.failed_runs), (4, 2));
    Ok(())
}

#[tokio::test]
async fn old_runs_are_sent_when_the_receiver_was_not_failing() -> TestResult {
    let w = World::new().await?;
    w.ran("old", 1).await?;
    w.run("UPDATE lineage_events SET positioned_at = now() - interval '25 hours'")
        .await?;
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["old"]);
    Ok(())
}

#[tokio::test]
async fn a_run_in_parts_is_sent_once_with_all_of_them() -> TestResult {
    let w = World::new().await?;
    w.ran("a", 1).await?;
    w.edge("a", 1, "s3://lake/in2", "s3://lake/a", 2).await?;
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["a"]);
    let events = w.receiver.events();
    assert_eq!(events[1]["inputs"].as_array().map(Vec::len), Some(2));
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_setting_stops_the_turn_that_sends() -> TestResult {
    let w = World::new().await?;
    w.ran("a", 1).await?;
    w.ran("b", 2).await?;
    // As `store::write` leaves it when an admin switches the export off.
    *w.receiver.on_request.lock().await = Some((
        w.db.connect_admin().await?,
        "UPDATE lineage_exports SET enabled = false, claim = NULL, claimed_until = NULL",
    ));
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["a"], "only the run under way");
    assert_eq!(w.setting().await?.position, 0);
    Ok(())
}

#[tokio::test]
async fn two_copies_send_each_run_once() -> TestResult {
    let w = World::new().await?;
    for (at, key) in (1..).zip(["a", "b", "c", "d"]) {
        w.ran(key, at).await?;
    }
    let (one, two) = (w.sender(HeaderSealer(None))?, w.sender(HeaderSealer(None))?);
    let (one, two) = tokio::join!(one.pass(), two.pass());
    one?;
    two?;
    assert_eq!(w.receiver.completed(), ["a", "b", "c", "d"]);
    Ok(())
}

#[tokio::test]
async fn the_sql_text_is_sent_only_when_the_setting_says_so_and_nothing_was_left_out() -> TestResult
{
    let w = World::new().await?;
    let statement = "SELECT 'the text'";
    for (at, key) in (1..).zip(["a", "b", "c"]) {
        w.ran(key, at).await?;
        let mut admin = w.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
                 state, principal_id, principal_kind, statement_text, submitted_at, seq, ended_by) \
             VALUES ($1, $2, 'c', 's', $3, now(), 'm', 'finished', 'p', 'person', $4, now(), 1, 'engine')",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(key)
        .bind(statement)
        .execute(&mut admin)
        .await?;
    }
    // A place without an OpenLineage name: the run goes without it, and then without its text.
    w.edge("c", 1, "/tmp/in", "s3://lake/c", 4).await?;
    // Only `a` is sent under the setting without the text.
    w.run("UPDATE lineage_events SET position = NULL, positioned_at = NULL WHERE event_key NOT LIKE 'a/%'")
        .await?;
    w.pass().await?;
    w.run(
        "UPDATE lineage_events SET positioned_at = now(), \
             position = CASE event_key WHEN 'b/0' THEN 2 WHEN 'c/0' THEN 3 ELSE 4 END \
         WHERE position IS NULL",
    )
    .await?;
    w.set(&Setting {
        include_sql: true,
        position: 1,
        ..on()
    })
    .await?;
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["a", "b", "c"]);
    let texts: Vec<bool> = w
        .receiver
        .events()
        .iter()
        .map(|event| event.to_string().contains("the text"))
        .collect();
    assert_eq!(texts, [false, false, true, true, false, false]);
    Ok(())
}

/// The address of a Marquez server, such as `127.0.0.1:5000`.
const MARQUEZ_VAR: &str = "KRISHIV_PLATFORM_TEST_MARQUEZ";

/// The body of Marquez's answer to `GET <path>`.
async fn marquez_says(addr: SocketAddr, path: &str) -> Result<Value, Box<dyn Error>> {
    let mut tcp = TcpStream::connect(addr).await?;
    let request = format!("GET {path} HTTP/1.1\r\nhost: marquez\r\nconnection: close\r\n\r\n");
    tcp.write_all(request.as_bytes()).await?;
    let mut read = Vec::new();
    tcp.read_to_end(&mut read).await?;
    let text = String::from_utf8(read)?;
    let (head, body) = text.split_once("\r\n\r\n").ok_or("no head")?;
    if !head.starts_with("HTTP/1.1 200") {
        return Err(head.to_owned().into());
    }
    Ok(serde_json::from_str(body)?)
}

#[tokio::test]
#[ignore = "needs a Marquez server of 0.50.0 or later (KRISHIV_PLATFORM_TEST_MARQUEZ)"]
async fn marquez_keeps_a_run_with_its_tables_and_their_names() -> TestResult {
    let addr: SocketAddr = std::env::var(MARQUEZ_VAR)?.parse()?;
    // A server that was just started makes its tables first.
    let since = Instant::now();
    while let Err(error) = marquez_says(addr, "/api/v1/namespaces").await {
        if since.elapsed() > Duration::from_secs(120) {
            return Err(error);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let mut w = World::new().await?;
    w.addr = addr;
    // Names of its own: the server may have the runs of an earlier test.
    let own = Uuid::new_v4().simple().to_string();
    let bucket = format!("s3://{own}");
    w.set(&Setting {
        namespace: format!("krishiv-{own}"),
        ..on()
    })
    .await?;
    let quoted = "wh/Order Lines \"2027\"";
    w.edge(
        "a",
        0,
        &format!("{bucket}/in"),
        &format!("{bucket}/{quoted}"),
        1,
    )
    .await?;
    w.pass().await?;
    let now = w.setting().await?;
    assert_eq!(
        (now.position, now.failed_runs, now.last_error),
        (1, 0, None)
    );

    let jobs = marquez_says(addr, &format!("/api/v1/namespaces/krishiv-{own}/jobs")).await?;
    assert_eq!(jobs["totalCount"], 1);
    let job = &jobs["jobs"][0];
    assert_eq!(job["name"], "adhoc.person");
    assert_eq!(job["latestRun"]["state"], "COMPLETED");
    assert_eq!(job["latestRun"]["id"], run_id("s/a").to_string());
    assert_eq!(job["inputs"][0]["name"], "in");
    assert_eq!(job["outputs"][0]["namespace"], bucket);
    assert_eq!(job["outputs"][0]["name"], quoted);
    Ok(())
}

#[tokio::test]
async fn an_export_starts_at_the_newest_run() -> TestResult {
    let w = World::new().await?;
    w.ran("before", 7).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let position = store::newest_position(&mut tx, w.org, w.ws).await?;
    tx.rollback().await?;
    assert_eq!(position, 7);
    w.set(&Setting { position, ..on() }).await?;
    w.ran("after", 8).await?;
    w.pass().await?;
    assert_eq!(w.receiver.completed(), ["after"]);
    Ok(())
}

#[tokio::test]
async fn a_header_is_sealed_for_its_receiver_and_sent_with_each_event() -> TestResult {
    let w = World::new().await?;
    let dir = tempfile::tempdir()?;
    let current = dir.path().join("root.key");
    create_root_key_file(&current)?;
    let mut tx = w.db.store.cross_organization().await?;
    init_identity(&mut tx, Uuid::new_v4(), Some("local"), None).await?;
    tx.commit().await?;
    let files = RootKeyFiles {
        current,
        old: Vec::new(),
    };
    let keys = RootKeys::new(w.db.store.clone(), files, Arc::new(Metrics::new()));
    let sealer = HeaderSealer(Some(Arc::new(keys)));
    let origin = format!("http://{HOST}");
    let of = HeaderOf {
        org_id: w.org,
        workspace_id: w.ws,
        origin: &origin,
        name: "x-api-key",
    };
    let sealed = sealer.seal(of, &Secret::new("the-value")).await?;
    assert!(!sealed.windows(9).any(|part| part == b"the-value"));
    for other in [
        HeaderOf {
            origin: "https://other.example",
            ..of
        },
        HeaderOf {
            name: "authorization",
            ..of
        },
        HeaderOf {
            workspace_id: Uuid::new_v4(),
            ..of
        },
    ] {
        assert!(sealer.open(other, &sealed).await.is_err(), "{other:?}");
    }

    w.set(&Setting {
        header_name: Some("x-api-key".to_owned()),
        header_value: Some(sealed),
        ..on()
    })
    .await?;
    w.ran("a", 1).await?;
    // A copy without the keys sends nothing, rather than an event without its header.
    w.pass().await?;
    assert!(w.receiver.events().is_empty());
    assert_eq!(
        w.setting().await?.last_error.as_deref(),
        Some("header_not_opened")
    );
    w.run("UPDATE lineage_exports SET next_try_at = now()")
        .await?;
    w.sender(sealer)?.pass().await?;
    let requests = w.receiver.requests.lock().expect("lock").clone();
    assert_eq!(requests.len(), 2);
    for (head, _) in requests {
        assert!(head.contains("x-api-key: the-value"), "{head}");
    }
    Ok(())
}

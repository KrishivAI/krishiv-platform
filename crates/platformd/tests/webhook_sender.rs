// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhook sender against a real Postgres and a local receiver (`api.md` section 8a): order and signature,
//! the retry that is not yet due and the one that is, the end of the retries, who the owner is, and a secret that
//! cannot be opened. The test resolver names a public address and the test dial reaches the local receiver.

use std::collections::VecDeque;
use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_outbound::client::{DialFuture, tls_config, webpki_roots};
use krishiv_platform_outbound::{Client, Dial, Egress, Limits, Resolve, ResolveFuture, webhook};
use krishiv_platform_secrets::Purpose;
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_secrets::webhook::generate_signing_secret;
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::outbox::relay::Relay;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::webhooks::{Endpoint, Halt};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::Secret;
use platformd::root_key::{RootKeyFiles, RootKeys};
use platformd::webhook_routes::{MintSecrets as _, rules};
use platformd::webhook_secrets::RootSigning;
use platformd::webhook_sender::{OpenFuture, Report, SecretsUnavailable, Sender, SigningSecrets};
use sqlx::Row as _;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SECRET: &str = "whsec_test";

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

/// Ends the sender while it connects; the connection is made only if `connects`.
#[derive(Debug)]
struct StopsWhileDialing {
    stop: tokio::sync::watch::Sender<bool>,
    connects: bool,
    addr: SocketAddr,
}

impl Dial for StopsWhileDialing {
    fn dial(&self, _: SocketAddr) -> DialFuture<'_> {
        Box::pin(async move {
            self.stop.send_replace(true);
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.connects {
                TcpStream::connect(self.addr).await
            } else {
                Err(io::ErrorKind::ConnectionRefused.into())
            }
        })
    }
}

#[derive(Debug)]
struct Fixed(bool);

impl SigningSecrets for Fixed {
    fn open<'a>(&'a self, _: &'a Endpoint) -> OpenFuture<'a> {
        Box::pin(async move {
            if self.0 {
                Ok(vec![Secret::new(SECRET)])
            } else {
                Err(SecretsUnavailable("a test".into()))
            }
        })
    }
}

/// Ends the sender while it opens the secrets of a delivery; they open only if `opens`.
#[derive(Debug)]
struct StopsMeanwhile {
    stop: tokio::sync::watch::Sender<bool>,
    opens: bool,
}

impl SigningSecrets for StopsMeanwhile {
    fn open<'a>(&'a self, _: &'a Endpoint) -> OpenFuture<'a> {
        Box::pin(async move {
            self.stop.send_replace(true);
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.opens {
                Ok(vec![Secret::new(SECRET)])
            } else {
                Err(SecretsUnavailable("the key is not here".to_owned()))
            }
        })
    }
}

/// A receiver: answers the next of `statuses` (then `200`) with a body over the client's limit, and keeps each
/// request.
#[derive(Clone, Default)]
struct Receiver {
    /// Run as the database's admin when the next request arrives, before it is answered.
    on_request: Arc<tokio::sync::Mutex<Option<(PgConnection, &'static str)>>>,
    /// Set when a request has arrived, before `on_request` runs.
    arrived: Arc<AtomicBool>,
    statuses: Arc<Mutex<VecDeque<u16>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Receiver {
    async fn start(&self) -> Result<SocketAddr, io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let this = self.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let this = this.clone();
                tokio::spawn(async move { this.serve(tcp).await });
            }
        });
        Ok(addr)
    }

    async fn serve(&self, mut tcp: TcpStream) {
        let mut read = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let Ok(n @ 1..) = tcp.read(&mut chunk).await else {
                return;
            };
            read.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&read).into_owned();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .and_then(|v| v.parse::<usize>().ok())
                })
                .unwrap_or(0);
            if body.len() >= length {
                self.arrived.store(true, Ordering::Release);
                if let Some((mut admin, sql)) = self.on_request.lock().await.take()
                    && sqlx::query(sql).execute(&mut admin).await.is_err()
                {
                    return; // No answer: the test sees a failed delivery.
                }
                if let Ok(mut requests) = self.requests.lock() {
                    requests.push(text);
                }
                break;
            }
        }
        let status = self.statuses.lock().ok().and_then(|mut s| s.pop_front());
        let answer = format!(
            "HTTP/1.1 {} X\r\ncontent-length: 2000000\r\nconnection: close\r\n\r\n",
            status.unwrap_or(200)
        );
        // The sender drops the connection without reading the body.
        let _ = tcp.write_all(answer.as_bytes()).await;
    }

    fn answer(&self, statuses: &[u16]) {
        if let Ok(mut s) = self.statuses.lock() {
            s.extend(statuses);
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }
}

struct World {
    db: TestDb,
    relay: Relay,
    receiver: Receiver,
    addr: SocketAddr,
    org: Uuid,
    ws: Uuid,
    endpoint: Uuid,
}

impl World {
    /// One workspace with one endpoint whose owner has `role` there and is in `state`.
    async fn new(role: &str, state: &str) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws, owner, endpoint) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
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
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, state) \
             VALUES ($1, $2, 'service', 'o', 'o', $3)",
        )
        .bind(org)
        .bind(owner)
        .bind(state)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, $4, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(owner)
        .bind(role)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO webhook_endpoints (org_id, workspace_id, id, name, name_key, url, event_types, \
             secret_ref, position, owner_id) \
             VALUES ($1, $2, $3, 'e', 'e', 'http://hooks.example.com/in', '{table.committed}', 'env:X', 0, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(endpoint)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::at(Timestamp::now()));
        let relay = Relay::new(db.store.clone(), clock, Uuid::new_v4());
        let receiver = Receiver::default();
        let addr = receiver.start().await?;
        Ok(Self {
            db,
            relay,
            receiver,
            addr,
            org,
            ws,
            endpoint,
        })
    }

    async fn publish(&mut self, seq: i64) -> Result<Uuid, Box<dyn Error>> {
        self.publish_a("table.committed", seq).await
    }

    async fn publish_a(&mut self, kind: &str, seq: i64) -> Result<Uuid, Box<dyn Error>> {
        let event = NewEvent {
            id: Uuid::new_v4(),
            kind: kind.into(),
            workspace_id: Some(self.ws),
            subject_type: "table".into(),
            subject_id: Uuid::new_v4(),
            seq,
            actor: r#"{"kind": "person"}"#.into(),
            data: r#"{"snapshot": 1}"#.into(),
            schema: 1,
        };
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        outbox::append(&mut tx, &event).await?;
        tx.commit().await?;
        self.relay.pass().await?;
        Ok(event.id)
    }

    async fn pass(&self, secrets: bool) -> Result<Report, Box<dyn Error>> {
        Ok(self.sender(Arc::new(Fixed(secrets)))?.pass().await?)
    }

    fn sender(&self, secrets: Arc<dyn SigningSecrets>) -> Result<Sender, Box<dyn Error>> {
        self.sender_over(secrets, Arc::new(ToLocal(self.addr)))
    }

    fn sender_over(
        &self,
        secrets: Arc<dyn SigningSecrets>,
        dial: Arc<dyn Dial>,
    ) -> Result<Sender, Box<dyn Error>> {
        let client = Client::with_parts(
            rules(&Egress {
                allow_private_hosts: vec!["hooks.example.com".to_owned()],
                ..Egress::default()
            }),
            Limits::default(),
            Arc::new(Public),
            dial,
            tls_config(webpki_roots())?,
        );
        Ok(Sender::new(self.db.store.clone(), client, secrets))
    }

    async fn run(&self, sql: &'static str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(sql).execute(&mut admin).await?;
        Ok(())
    }

    /// How many endpoints are in a retry window.
    async fn failing(&self) -> Result<i64, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let sql = "SELECT count(*) FROM webhook_endpoints WHERE failing_since IS NOT NULL";
        Ok(sqlx::query_scalar(sql).fetch_one(&mut admin).await?)
    }

    /// Runs `sql` while the receiver holds its next request.
    async fn during_the_next_request(&self, sql: &'static str) -> TestResult {
        let admin = self.db.connect_admin().await?;
        *self.receiver.on_request.lock().await = Some((admin, sql));
        Ok(())
    }

    /// Moves every recorded attempt `seconds` into the past.
    async fn age(&self, seconds: i32) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query("UPDATE webhook_deliveries SET at = at - make_interval(secs => $1)")
            .bind(f64::from(seconds))
            .execute(&mut admin)
            .await?;
        sqlx::query("UPDATE webhook_endpoints SET failing_since = failing_since - make_interval(secs => $1)")
            .bind(f64::from(seconds))
            .execute(&mut admin)
            .await?;
        Ok(())
    }

    /// The endpoint's state, reason, and whether it is past every stamped event.
    async fn state(&self) -> Result<(String, Option<String>, bool), Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let row = sqlx::query(
            "SELECT state, state_reason, position >= (SELECT coalesce(max(position), 0) FROM outbox) \
             FROM webhook_endpoints WHERE id = $1",
        )
        .bind(self.endpoint)
        .fetch_one(&mut admin)
        .await?;
        Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
    }

    /// Each recorded attempt's number and status, in order.
    async fn attempts(&self) -> Result<Vec<(i32, Option<i32>)>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let rows =
            sqlx::query("SELECT attempt, status FROM webhook_deliveries ORDER BY at, attempt")
                .fetch_all(&mut admin)
                .await?;
        rows.iter()
            .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
            .collect()
    }
}

/// The install's own secrets, over a new root key in `dir`.
fn root_signing(w: &World, dir: &Path) -> Result<RootSigning, Box<dyn Error>> {
    let current = dir.join("root.key");
    create_root_key_file(&current)?;
    let files = RootKeyFiles {
        current,
        old: Vec::new(),
    };
    let keys = RootKeys::new(w.db.store.clone(), files, Arc::new(Metrics::new()));
    Ok(RootSigning(Arc::new(keys)))
}

/// Waits up to 20 seconds for `count` requests.
async fn received(w: &World, count: usize) -> TestResult {
    for _ in 0..400 {
        if w.receiver.requests().len() >= count {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("{} of {count} requests", w.receiver.requests().len()).into())
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
}

#[tokio::test]
async fn events_go_in_order_signed_and_a_failed_one_holds_the_next_until_its_retry() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    let first = w.publish(1).await?;
    let second = w.publish(2).await?;
    w.receiver.answer(&[500]);

    let report = w.pass(true).await?;
    assert_eq!((report.delivered, report.failed), (0, 1));
    // Not due for ten seconds: nothing is sent, and the second event waits behind the first.
    assert_eq!(w.pass(true).await?, Report::default());
    assert_eq!(w.receiver.requests().len(), 1);

    w.age(11).await?;
    assert_eq!(w.pass(true).await?.delivered, 2);
    let requests = w.receiver.requests();
    let ids: Vec<_> = requests
        .iter()
        .filter_map(|r| header(r, "krishiv-event-id"))
        .collect();
    let (first, second) = (first.to_string(), second.to_string());
    assert_eq!(ids, [&first, &first, &second]);
    assert_eq!(
        w.attempts().await?,
        [(1, Some(500)), (2, Some(200)), (1, Some(200))]
    );
    assert_eq!(w.state().await?, ("active".into(), None, true));

    let sent = &requests[2];
    let body = sent.split_once("\r\n\r\n").map(|p| p.1).unwrap_or_default();
    let at: i64 = header(sent, "krishiv-timestamp")
        .unwrap_or_default()
        .parse()?;
    let signature = webhook::signature(&[SECRET.as_bytes()], at, body.as_bytes())?;
    assert_eq!(header(sent, "krishiv-signature"), Some(signature.as_str()));
    let body: serde_json::Value = serde_json::from_str(body)?;
    assert_eq!(body["id"], second.as_str());
    assert_eq!(body["type"], "table.committed");
    assert_eq!(body["data"]["snapshot"], 1);
    assert!(
        body["workspace_id"]
            .as_str()
            .is_some_and(|w| w.starts_with("ws_"))
    );
    assert!(
        body["subject"]["id"]
            .as_str()
            .is_some_and(|s| s.starts_with("tbl_"))
    );
    Ok(())
}

#[tokio::test]
async fn when_the_retries_run_out_the_endpoint_is_failing_once() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    w.receiver.answer(&[503, 503]);
    w.pass(true).await?;
    // A day later the last attempt is made, and it fails.
    w.age(24 * 60 * 60).await?;
    let report = w.pass(true).await?;
    assert_eq!(report.failed, 1);
    assert_eq!(report.halted, [(w.endpoint, Halt::Failing)]);
    assert_eq!(
        w.state().await?,
        ("failing".into(), Some("retries_exhausted".into()), false)
    );
    assert_eq!(w.pass(true).await?, Report::default());
    assert_eq!(w.receiver.requests().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_secret_that_cannot_be_opened_is_a_failed_attempt_and_nothing_is_sent() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    assert_eq!(w.pass(false).await?.failed, 1);
    assert!(w.receiver.requests().is_empty());
    assert_eq!(w.attempts().await?, [(1, None)]);
    Ok(())
}

#[tokio::test]
async fn an_owner_who_is_not_an_admin_is_sent_nothing() -> TestResult {
    let mut w = World::new("viewer", "active").await?;
    w.publish(1).await?;
    assert_eq!(w.pass(true).await?, Report::default());
    assert!(w.receiver.requests().is_empty());
    assert_eq!(w.state().await?, ("active".into(), None, true));
    Ok(())
}

#[tokio::test]
async fn a_deactivated_owner_pauses_the_endpoint() -> TestResult {
    let mut w = World::new("admin", "deactivated").await?;
    w.publish(1).await?;
    let report = w.pass(true).await?;
    assert_eq!(report.halted, [(w.endpoint, Halt::OwnerGone)]);
    assert!(w.receiver.requests().is_empty());
    assert_eq!(
        w.state().await?,
        ("paused".into(), Some("owner_gone".into()), false)
    );
    Ok(())
}

/// A pause or an owner's end while the first of two events is at the receiver: the second is not sent.
async fn stops_after_the_first(sql: &'static str, state: &str, reason: Option<&str>) -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    w.publish(2).await?;
    w.during_the_next_request(sql).await?;
    w.pass(true).await?;
    assert_eq!(w.receiver.requests().len(), 1);
    assert_eq!(
        w.state().await?,
        (state.into(), reason.map(String::from), false)
    );
    Ok(())
}

#[tokio::test]
async fn an_endpoint_paused_during_a_pass_is_sent_no_more() -> TestResult {
    stops_after_the_first(
        "UPDATE webhook_endpoints SET state = 'paused'",
        "paused",
        None,
    )
    .await
}

#[tokio::test]
async fn an_owner_deactivated_during_a_pass_is_sent_no_more() -> TestResult {
    stops_after_the_first(
        "UPDATE principals SET state = 'deactivated'",
        "paused",
        Some("owner_gone"),
    )
    .await
}

#[tokio::test]
async fn a_type_added_during_a_pass_is_sent_from_where_the_endpoint_was() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish_a("run.finished", 1).await?;
    w.publish(2).await?;
    w.during_the_next_request(
        "UPDATE webhook_endpoints SET event_types = '{table.committed,run.finished}', version = version + 1",
    )
    .await?;
    w.pass(true).await?;
    assert_eq!(w.receiver.requests().len(), 1);
    assert!(!w.state().await?.2, "the position is past the added type");

    // The event that was sent during the change is sent again, after its wait.
    w.age(11).await?;
    assert_eq!(w.pass(true).await?.delivered, 2);
    let requests = w.receiver.requests();
    let types: Vec<_> = requests
        .iter()
        .map(|r| r.contains("run.finished"))
        .collect();
    assert_eq!(types, [false, true, false]);
    assert!(w.state().await?.2);
    Ok(())
}

#[tokio::test]
async fn an_http_address_of_a_host_the_policy_does_not_name_is_sent_nothing() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.run("UPDATE webhook_endpoints SET url = 'http://other.example.com/in'")
        .await?;
    w.publish(1).await?;
    assert_eq!(w.pass(true).await?.failed, 1);
    assert!(w.receiver.requests().is_empty());
    assert_eq!(w.attempts().await?, [(1, None)]);
    Ok(())
}

#[tokio::test]
async fn a_copy_that_loses_the_lock_during_a_pass_begins_no_delivery() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    w.publish(2).await?;
    // The receiver holds the first event while the lock's session ends and the copy finds that out.
    w.during_the_next_request(
        "SELECT pg_terminate_backend(l.pid), pg_sleep(6) FROM pg_locks l \
         CROSS JOIN hashtextextended('webhook-sender:00000000-0000-0000-0000-000000000000', 0) AS k(key) \
         WHERE l.locktype = 'advisory' AND l.objsubid = 1 AND l.granted \
           AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
           AND (l.classid::bigint << 32) | l.objid::bigint = k.key",
    )
    .await?;
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let sender = w.sender(Arc::new(Fixed(true)))?;
    let copy = tokio::spawn(sender.run(async move {
        let _ = stopped.wait_for(|s| *s).await;
    }));
    // The copy has the lock when its first request arrives; until then nobody else asks for it.
    for _ in 0..400 {
        if w.receiver.arrived.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(w.receiver.arrived.load(Ordering::Acquire), "no request");
    // Another copy takes the lock as soon as it is free.
    let mut other = None;
    for _ in 0..100 {
        other =
            w.db.store
                .session_lock("webhook-sender", Uuid::nil())
                .await?;
        if other.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let other = other.ok_or("the lock did not get free")?;
    received(&w, 1).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(w.receiver.requests().len(), 1);
    assert_eq!(w.attempts().await?, [(1, Some(200))]);

    other.release().await;
    received(&w, 2).await?;
    stop.send(true)?;
    tokio::time::timeout(Duration::from_secs(20), copy).await??;
    assert_eq!(w.receiver.requests().len(), 2);
    Ok(())
}

/// A stop while the secrets are opened: nothing is sent and no attempt is recorded, whether they open or not.
async fn ends_while_the_secrets_are_opened(opens: bool) -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let sender = w.sender(Arc::new(StopsMeanwhile { stop, opens }))?;
    let run = sender.run(async move {
        let _ = stopped.wait_for(|s| *s).await;
    });
    tokio::time::timeout(Duration::from_secs(20), run).await?;
    assert!(w.receiver.requests().is_empty());
    assert_eq!(w.attempts().await?, []);
    // The next sender sends it, as the first attempt.
    assert_eq!(w.pass(true).await?.delivered, 1);
    assert_eq!(w.attempts().await?, [(1, Some(200))]);
    Ok(())
}

#[tokio::test]
async fn a_delivery_whose_pass_ended_before_its_post_is_not_sent_and_is_no_attempt() -> TestResult {
    ends_while_the_secrets_are_opened(true).await
}

#[tokio::test]
async fn secrets_that_fail_to_open_after_the_pass_ended_are_no_attempt() -> TestResult {
    ends_while_the_secrets_are_opened(false).await
}

/// A stop while the connection is made: nothing is written and no attempt is recorded, whether it is made or not.
async fn ends_while_connecting(connects: bool) -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let dial = StopsWhileDialing {
        stop,
        connects,
        addr: w.addr,
    };
    let sender = w.sender_over(Arc::new(Fixed(true)), Arc::new(dial))?;
    let run = sender.run(async move {
        let _ = stopped.wait_for(|s| *s).await;
    });
    tokio::time::timeout(Duration::from_secs(20), run).await?;
    assert!(w.receiver.requests().is_empty());
    assert_eq!(w.attempts().await?, []);
    // The next sender sends it, as the first attempt.
    assert_eq!(w.pass(true).await?.delivered, 1);
    assert_eq!(w.attempts().await?, [(1, Some(200))]);
    Ok(())
}

#[tokio::test]
async fn a_delivery_whose_pass_ended_while_it_connected_is_not_sent_and_is_no_attempt() -> TestResult
{
    ends_while_connecting(true).await
}

#[tokio::test]
async fn a_connection_that_fails_after_the_pass_ended_is_no_attempt() -> TestResult {
    ends_while_connecting(false).await
}

#[tokio::test]
async fn the_retry_window_is_the_endpoints_and_a_resume_starts_a_new_one() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.receiver.answer(&[500, 500, 500]);
    w.publish(1).await?;
    assert_eq!(w.pass(true).await?.failed, 1);
    // The outbox drops the failing event; the next one does not start the window again.
    w.run("DELETE FROM outbox").await?;
    w.publish(2).await?;
    w.age(24 * 60 * 60).await?;
    assert_eq!(w.pass(true).await?.halted, [(w.endpoint, Halt::Failing)]);
    w.run("UPDATE webhook_endpoints SET state = 'active', state_reason = NULL")
        .await?;
    w.age(60 * 60).await?;
    let report = w.pass(true).await?;
    assert_eq!((report.failed, report.halted), (1, vec![]));
    assert_eq!(w.state().await?.0, "active");
    Ok(())
}

/// Another sender's attempt at the one event, recorded with its effect on the endpoint while this sender's request is
/// on its way.
const OTHER_FAILED: &str = "WITH sent AS (\
     INSERT INTO webhook_deliveries (org_id, workspace_id, endpoint_id, event_id, attempt, status, duration_ms) \
     SELECT e.org_id, e.workspace_id, e.id, o.id, 1, NULL, 5 FROM webhook_endpoints e \
     JOIN outbox o ON o.org_id = e.org_id AND o.workspace_id = e.workspace_id) \
     UPDATE webhook_endpoints SET failing_since = statement_timestamp()";
const OTHER_DELIVERED: &str = "WITH sent AS (\
     INSERT INTO webhook_deliveries (org_id, workspace_id, endpoint_id, event_id, attempt, status, duration_ms) \
     SELECT e.org_id, e.workspace_id, e.id, o.id, 1, 200, 5 FROM webhook_endpoints e \
     JOIN outbox o ON o.org_id = e.org_id AND o.workspace_id = e.workspace_id) \
     UPDATE webhook_endpoints e SET position = o.position, failing_since = NULL FROM outbox o \
     WHERE o.org_id = e.org_id AND o.workspace_id = e.workspace_id";

#[tokio::test]
async fn a_delivery_that_ends_after_another_senders_failure_is_recorded_and_not_sent_again()
-> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.publish(1).await?;
    w.during_the_next_request(OTHER_FAILED).await?;
    let report = w.pass(true).await?;
    assert_eq!((report.delivered, report.failed), (1, 0));
    assert_eq!(w.attempts().await?, [(1, None), (2, Some(200))]);
    w.age(60 * 60).await?;
    assert_eq!(w.pass(true).await?, Report::default());
    assert_eq!(w.receiver.requests().len(), 1);
    assert_eq!(w.failing().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_failure_that_ends_after_another_senders_delivery_starts_no_retry() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.receiver.answer(&[500]);
    w.publish(1).await?;
    w.during_the_next_request(OTHER_DELIVERED).await?;
    let report = w.pass(true).await?;
    assert_eq!((report.delivered, report.failed), (0, 1));
    assert_eq!(w.attempts().await?, [(1, Some(200)), (2, Some(500))]);
    assert_eq!(w.failing().await?, 0);
    w.age(60 * 60).await?;
    assert_eq!(w.pass(true).await?, Report::default());
    assert_eq!(w.receiver.requests().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_delivery_to_the_address_before_a_change_does_not_stand_for_the_new_one() -> TestResult {
    let mut w = World::new("admin", "active").await?;
    w.receiver.answer(&[200, 500, 200]);
    w.publish(1).await?;
    w.during_the_next_request(NEW_ADDRESS).await?;
    w.pass(true).await?;
    // The new receiver fails: the event waits for its next attempt.
    w.age(60 * 60).await?;
    let report = w.pass(true).await?;
    assert_eq!((report.delivered, report.failed), (0, 1));
    assert!(!w.state().await?.2, "the position is past the event");
    assert_eq!(w.failing().await?, 1);
    w.age(60 * 60).await?;
    assert_eq!(w.pass(true).await?.delivered, 1);
    let requests = w.receiver.requests();
    let new: Vec<_> = requests.iter().map(|r| r.contains("/new ")).collect();
    assert_eq!(new, [false, true, true]);
    assert_eq!(w.failing().await?, 0);
    Ok(())
}

const NEW_ADDRESS: &str = "UPDATE webhook_endpoints SET url = url || '/new', version = version + 1";

/// A world whose endpoint is changed by `change` during its last retry, which the receiver answers with `status`.
async fn changed_during_the_last_retry(
    change: &'static str,
    status: u16,
    then: u16,
) -> Result<World, Box<dyn Error>> {
    let mut w = World::new("admin", "active").await?;
    w.receiver.answer(&[500, status, then]);
    w.publish(1).await?;
    assert_eq!(w.pass(true).await?.failed, 1);
    w.age(24 * 60 * 60).await?;
    w.during_the_next_request(change).await?;
    assert_eq!(w.pass(true).await?.halted, []);
    assert_eq!(w.state().await?.0, "active");
    Ok(w)
}

#[tokio::test]
async fn an_endpoint_changed_during_its_last_retry_is_sent_to_before_it_is_stopped() -> TestResult {
    let renamed = "UPDATE webhook_endpoints SET name = 'n', name_key = 'n', version = version + 1";
    for (change, status) in [
        (NEW_ADDRESS, 200),
        (renamed, 200),
        (NEW_ADDRESS, 500),
        (renamed, 500),
    ] {
        let w = changed_during_the_last_retry(change, status, 200).await?;
        let report = w.pass(true).await?;
        assert_eq!((report.delivered, report.halted), (1, vec![]), "{status}");
        let requests = w.receiver.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].contains("/new "), change == NEW_ADDRESS);
        assert!(w.state().await?.2, "the event was delivered");
        assert_eq!(w.failing().await?, 0);
    }
    Ok(())
}

#[tokio::test]
async fn a_success_during_a_change_starts_a_new_window_and_a_failure_does_not() -> TestResult {
    let w = changed_during_the_last_retry(NEW_ADDRESS, 200, 500).await?;
    let report = w.pass(true).await?;
    assert_eq!((report.failed, report.halted), (1, vec![]));
    assert_eq!(w.state().await?.0, "active");

    let w = changed_during_the_last_retry(NEW_ADDRESS, 500, 500).await?;
    let report = w.pass(true).await?;
    assert_eq!(
        (report.failed, report.halted),
        (1, vec![(w.endpoint, Halt::Failing)])
    );
    assert_eq!(w.state().await?.0, "failing");
    Ok(())
}

/// The endpoint was changed before the last retry, and a delivery to it as it was ends during that retry.
#[tokio::test]
async fn a_success_during_the_last_retry_keeps_its_failure_from_stopping_the_endpoint() -> TestResult
{
    let mut w = World::new("admin", "active").await?;
    w.receiver.answer(&[500, 500, 500]);
    w.publish(1).await?;
    assert_eq!(w.pass(true).await?.failed, 1);
    w.age(24 * 60 * 60).await?;
    w.during_the_next_request("UPDATE webhook_endpoints SET failing_since = NULL")
        .await?;
    let report = w.pass(true).await?;
    assert_eq!((report.failed, report.halted), (1, vec![]));
    assert_eq!(w.state().await?.0, "active");
    // That failure began a window of its own, and the endpoint stops at its end.
    assert_eq!(w.failing().await?, 1);
    w.age(24 * 60 * 60).await?;
    assert_eq!(w.pass(true).await?.halted, [(w.endpoint, Halt::Failing)]);
    Ok(())
}

/// An endpoint as the sender reads it, with these sealed secrets.
fn endpoint(
    org_id: Uuid,
    workspace_id: Uuid,
    id: Uuid,
    current: (&[u8], i64),
    previous: Option<(&[u8], i64)>,
) -> Endpoint {
    Endpoint {
        org_id,
        workspace_id,
        id,
        url: "http://hooks.example.com/in".into(),
        event_types: vec!["table.committed".into()],
        signing_sealed: Some(current.0.to_vec()),
        signing_generation: Some(current.1),
        previous_sealed: previous.map(|p| p.0.to_vec()),
        previous_generation: previous.map(|p| p.1),
        position: 0,
        owner_id: Uuid::new_v4(),
        version: 1,
    }
}

#[tokio::test]
async fn sealed_bytes_open_in_their_own_row_and_generation_only() -> TestResult {
    let w = World::new("admin", "active").await?;
    let dir = tempfile::tempdir()?;
    let signing = root_signing(&w, dir.path())?;
    let (org, ws, id) = (w.org, w.ws, w.endpoint);
    let minted = signing
        .mint(org, ws, id)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let shown = minted.shown.expose().to_owned();
    let sealed = minted.sealed.as_slice();
    let other = Uuid::new_v4();

    let own = signing
        .open(&endpoint(org, ws, id, (sealed, 1), None))
        .await?;
    assert_eq!(own.iter().map(|s| s.expose()).collect::<Vec<_>>(), [&shown]);
    for (what, planted) in [
        ("organization", endpoint(other, ws, id, (sealed, 1), None)),
        ("workspace", endpoint(org, other, id, (sealed, 1), None)),
        ("endpoint", endpoint(org, ws, other, (sealed, 1), None)),
        ("generation", endpoint(org, ws, id, (sealed, 2), None)),
        ("bytes", endpoint(org, ws, id, (&sealed[1..], 1), None)),
    ] {
        assert!(signing.open(&planted).await.is_err(), "{what}");
    }
    // After a rotation both sign, the current one first; a previous one that does not open is left out.
    let value = generate_signing_secret()?;
    let keys = signing.0.secrets().await?.ok_or("no root key")?;
    let rotated = keys
        .seal(
            org,
            Purpose::WebhookSigning,
            &[ws.as_bytes(), id.as_bytes(), &2_i64.to_be_bytes()],
            &value,
        )
        .await?;
    let newer = std::str::from_utf8(value.expose())?;
    assert_ne!(newer, shown);
    let rotated = rotated.as_bytes();
    let both = signing
        .open(&endpoint(org, ws, id, (rotated, 2), Some((sealed, 1))))
        .await?;
    assert_eq!(
        both.iter().map(|s| s.expose()).collect::<Vec<_>>(),
        [newer, shown.as_str()]
    );
    let stale = signing
        .open(&endpoint(org, ws, id, (rotated, 2), Some((sealed, 7))))
        .await?;
    assert_eq!(
        stale.iter().map(|s| s.expose()).collect::<Vec<_>>(),
        [newer]
    );
    Ok(())
}

#[tokio::test]
async fn the_loop_sends_a_sealed_endpoints_events_once_from_one_of_two_copies_until_the_stop()
-> TestResult {
    let mut w = World::new("admin", "active").await?;
    let dir = tempfile::tempdir()?;
    let signing = Arc::new(root_signing(&w, dir.path())?);
    let minted = signing
        .mint(w.org, w.ws, w.endpoint)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE webhook_endpoints SET secret_ref = NULL, signing_sealed = $1, signing_org_key_version = $2, \
         signing_generation = $3",
    )
    .bind(&minted.sealed)
    .bind(minted.org_key_version)
    .bind(minted.generation)
    .execute(&mut admin)
    .await?;

    let (stop, stopped) = tokio::sync::watch::channel(false);
    let mut copies = Vec::new();
    for _ in 0..2 {
        let mut stopped = stopped.clone();
        let sender = w.sender(signing.clone())?;
        copies.push(tokio::spawn(sender.run(async move {
            let _ = stopped.wait_for(|s| *s).await;
        })));
    }
    w.publish(1).await?;
    received(&w, 1).await?;
    w.publish(2).await?;
    received(&w, 2).await?;
    stop.send(true)?;
    for copy in copies {
        tokio::time::timeout(Duration::from_secs(20), copy).await??;
    }
    w.publish(3).await?;

    let requests = w.receiver.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(w.attempts().await?, [(1, Some(200)), (1, Some(200))]);
    let (_, body) = requests[0].split_once("\r\n\r\n").ok_or("no body")?;
    let at: i64 = header(&requests[0], "krishiv-timestamp")
        .unwrap_or_default()
        .parse()?;
    let key = minted.shown.expose().as_bytes();
    let signature = webhook::signature(&[key], at, body.as_bytes())?;
    assert_eq!(
        header(&requests[0], "krishiv-signature"),
        Some(signature.as_str())
    );
    // The lock is free again.
    let lock =
        w.db.store
            .session_lock("webhook-sender", Uuid::nil())
            .await?;
    lock.ok_or("the lock is still held")?.release().await;
    Ok(())
}

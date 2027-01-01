// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's address table, the reader's side: `GET /internal/v1/router-table` on the program-internal
//! listener, for `krishiv-router` only, over the rows and changes [`crate::router_table`] writes.
//!
//! JSON lines: a snapshot (the whole table and its version), a heartbeat, then every change in version order, one
//! version a line, and a heartbeat every [`HEARTBEAT`]. **Every connection starts with a snapshot**: the router
//! expects one first whatever `since` says (`crates/krishiv-router/src/stream.rs`), so `since` is accepted and not
//! read. A version that is not the next one, or a counter past the last change that can be read (the log was
//! pruned), ends the stream, and the router's next connection starts over; so does a database error.
//!
//! One `LISTEN` connection a process wakes every stream; the heartbeat's read is the guarantee. A stream holds no
//! transaction while it waits, and at most [`QUEUED`] chunks for a router that reads slowly.
//!
//! The writer stores names without the install's domain; the reader adds it.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::internal::{CallerKind, Object, Program};
use krishiv_platform_api::openapi::{Answer, Doc};
use krishiv_platform_api::{Audit, HttpError, Listener, Method, RouteEntry};
use krishiv_platform_store::listen::Wakes;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

use crate::router_table::{CHANNEL, parse};

/// How often a stream sends a heartbeat, and reads the changes whether a notification came or not.
pub const HEARTBEAT: Duration = Duration::from_secs(5);

/// Changes read at once.
const BATCH: i64 = 500;

/// Chunks waiting for a slow router; past it the stream's task waits (and holds nothing else).
pub const QUEUED: usize = 4;

/// Streams open at once in one process. Two router copies hold one each; the rest is room for reconnects. Each
/// stream reads the database on every change, so more of them would take the pool from other work.
pub const MAX_STREAMS: usize = 16;

/// How long `router_changes` keeps a change. A live stream is seconds behind at most.
pub const KEPT: SignedDuration = SignedDuration::from_hours(1);

/// Changes removed in one housekeeping step.
const REMOVED: i64 = 1000;

/// `GET /internal/v1/router-table`.
pub static ROUTER_TABLE: RouteEntry = RouteEntry::internal(
    Method::Get,
    "/internal/v1/router-table",
    Listener::ProgramInternal,
    &[CallerKind::Program {
        program: Program::Router,
        role: None,
    }],
    Object::Itself,
    Audit::ReadNotRecorded,
)
.doc(Doc {
    operation_id: "stream_router_table",
    summary: "The router's address table as JSON lines: a snapshot, then each change and a heartbeat every 5 s.",
    request: None,
    answers: &[Answer::empty(
        200,
        "The stream (`application/x-ndjson`), until the client or the server ends it.",
    )],
});

/// Whether `domain` is lower-case letters, digits, hyphens and inner dots, without a leading or trailing dot.
#[must_use]
pub fn is_domain(domain: &str) -> bool {
    let label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    domain.len() <= 253 && domain.split('.').all(label)
}

/// What the route's handler reads: one per process.
#[derive(Debug)]
pub struct Relay {
    store: Store,
    /// `.` and the install's domain, lower case.
    suffix: String,
    changed: watch::Sender<()>,
    closing: watch::Sender<bool>,
    streams: Arc<Semaphore>,
    _wakes: Wakes,
}

impl Relay {
    /// Listens for changes. `domain` is the install's router domain, without a leading dot.
    ///
    /// # Errors
    /// A domain that is not lower-case letters, digits, hyphens and inner dots.
    pub async fn start(store: Store, domain: &str) -> Result<Self, StoreError> {
        if !is_domain(domain) {
            return Err(StoreError::Refused(format!(
                "router table: {domain:?} is not a lower-case domain"
            )));
        }
        let changed = watch::Sender::new(());
        let wake = changed.clone();
        let wakes = Wakes::start_with(
            &store,
            CHANNEL,
            HEARTBEAT,
            Arc::new(move |_: Option<&str>| {
                wake.send_replace(());
            }),
        )
        .await;
        Ok(Self {
            store,
            suffix: format!(".{domain}"),
            changed,
            closing: watch::Sender::new(false),
            streams: Arc::new(Semaphore::new(MAX_STREAMS)),
            _wakes: wakes,
        })
    }

    /// Ends every stream, and those opened later at once: `platformd` calls it when it starts to shut down, since a
    /// graceful shutdown waits for open answers.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }
}

/// The handler of [`ROUTER_TABLE`].
pub async fn router_table(State(relay): State<Arc<Relay>>) -> Response {
    // Before the snapshot is read: a change after it is seen.
    let changed = relay.changed.subscribe();
    let Ok(permit) = Arc::clone(&relay.streams).try_acquire_owned() else {
        return HttpError(ApiError::new(
            ErrorCode::Unavailable,
            "Too many router table streams are open. Try again in a minute.",
        ))
        .into_response();
    };
    let first = match snapshot(&relay.store).await {
        Ok(s) => s,
        Err(e) => {
            return HttpError(
                ApiError::new(
                    ErrorCode::Unavailable,
                    "Krishiv is not available right now. Try again in a minute.",
                )
                .with_cause(krishiv_platform_api::store_cause(&e)),
            )
            .into_response();
        }
    };
    let (lines, body) = mpsc::channel(QUEUED);
    tokio::spawn(follow(relay, first, changed, lines, permit));
    (
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::new(Lines(body)),
    )
        .into_response()
}

/// A response body of chunks from a channel.
struct Lines(mpsc::Receiver<Bytes>);

impl http_body::Body for Lines {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|chunk| chunk.map(|b| Ok(http_body::Frame::data(b))))
    }
}

/// The whole table at one version.
#[derive(Debug)]
struct Snapshot {
    version: i64,
    /// Name, content, version.
    rows: Vec<(String, Value, i64)>,
}

/// A change: version, name, content (`None`: removed).
type Change = (i64, String, Option<Value>);

fn line(out: &mut Vec<u8>, value: &Value) {
    out.extend_from_slice(value.to_string().as_bytes());
    out.push(b'\n');
}

/// The wire row: the content with its full name and version.
fn row(suffix: &str, name: &str, mut content: Value, version: i64) -> Value {
    if let Value::Object(fields) = &mut content {
        fields.insert("name".to_owned(), Value::from(format!("{name}{suffix}")));
        fields.insert("version".to_owned(), Value::from(version));
    }
    content
}

fn snapshot_lines(suffix: &str, s: Snapshot) -> Vec<u8> {
    let rows: Vec<Value> = s
        .rows
        .into_iter()
        .map(|(name, content, version)| row(suffix, &name, content, version))
        .collect();
    let mut out = Vec::new();
    line(&mut out, &json!({ "version": s.version, "rows": rows }));
    out
}

fn change_line(out: &mut Vec<u8>, suffix: &str, (version, name, content): Change) {
    let value = match content {
        Some(c) => {
            json!({ "op": "put", "version": version, "row": row(suffix, &name, c, version) })
        }
        None => json!({ "op": "remove", "version": version, "name": format!("{name}{suffix}") }),
    };
    line(out, &value);
}

fn heartbeat(out: &mut Vec<u8>, version: i64) {
    line(out, &json!({ "op": "heartbeat", "version": version }));
}

/// Sends the snapshot, then the changes, until the client goes, the relay closes, a gap or a database error.
async fn follow(
    relay: Arc<Relay>,
    first: Snapshot,
    mut changed: watch::Receiver<()>,
    lines: mpsc::Sender<Bytes>,
    _permit: OwnedSemaphorePermit,
) {
    let mut closing = relay.closing.subscribe();
    let mut version = first.version;
    let mut out = snapshot_lines(&relay.suffix, first);
    heartbeat(&mut out, version);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if !out.is_empty() {
            tokio::select! {
                sent = lines.send(Bytes::from(std::mem::take(&mut out))) => {
                    if sent.is_err() {
                        return;
                    }
                }
                _ = closing.wait_for(|c| *c) => return,
            }
        }
        let beat = tokio::select! {
            _ = closing.wait_for(|c| *c) => return,
            () = lines.closed() => return,
            _ = tick.tick() => true,
            woken = changed.changed() => {
                if woken.is_err() {
                    return;
                }
                false
            }
        };
        loop {
            let Ok(Some(batch)) = changes(&relay.store, version).await else {
                return;
            };
            let full = i64::try_from(batch.len()).is_ok_and(|n| n == BATCH);
            for c in batch {
                version = c.0;
                change_line(&mut out, &relay.suffix, c);
            }
            if !full {
                break;
            }
            tokio::select! {
                sent = lines.send(Bytes::from(std::mem::take(&mut out))) => {
                    if sent.is_err() {
                        return;
                    }
                }
                _ = closing.wait_for(|c| *c) => return,
            }
        }
        if beat {
            heartbeat(&mut out, version);
        }
    }
}

/// The counter and the rows in one statement, so in one database snapshot: every organization's rows, read with no
/// holder set (the `cross_org` policy; the role writes nothing then).
async fn snapshot(store: &Store) -> Result<Snapshot, StoreError> {
    let mut tx = store.cross_organization().await?;
    let found = sqlx::query!(
        "SELECT t.v, r.name AS \"name?\", r.content::text AS content, r.version AS \"version?\" \
         FROM router_table_version t LEFT JOIN router_rows r ON true ORDER BY r.name",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let version = found
        .first()
        .map(|r| r.v)
        .ok_or_else(|| StoreError::Refused("router table: no version row".to_owned()))?;
    let mut rows = Vec::with_capacity(found.len());
    for r in found {
        if let (Some(name), Some(content), Some(v)) = (r.name, r.content, r.version) {
            rows.push((name, parse(&content)?, v));
        }
    }
    Ok(Snapshot { version, rows })
}

/// Up to [`BATCH`] changes after `after`, in order. `None`: they do not follow it with no gap, or the counter (read
/// first, so every change up to it is visible to the second statement) is past what can be read.
async fn changes(store: &Store, after: i64) -> Result<Option<Vec<Change>>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let counter = sqlx::query_scalar!("SELECT v FROM router_table_version")
        .fetch_one(&mut *tx)
        .await?;
    let found = sqlx::query!(
        "SELECT version, name, content::text AS content FROM router_changes WHERE version > $1 \
         ORDER BY version LIMIT $2",
        after,
        BATCH,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut next = after;
    let mut out = Vec::with_capacity(found.len());
    for r in found {
        next += 1;
        if r.version != next {
            return Ok(None);
        }
        let content = r.content.as_deref().map(parse).transpose()?;
        out.push((r.version, r.name, content));
    }
    let full = i64::try_from(out.len()).is_ok_and(|n| n == BATCH);
    if next < counter && !full {
        return Ok(None);
    }
    Ok(Some(out))
}

/// The router table's housekeeping: every 10 minutes it removes changes older than [`KEPT`], one workspace a step.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChangesRemoval;

impl ChangesRemoval {
    async fn step(tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let before = now
            .checked_sub(KEPT)
            .map_err(|e| StoreError::Refused(format!("router table: {now} - {KEPT}: {e}")))?
            .as_microsecond();
        // No holder: the role reads every organization and writes nothing. Find one workspace with work.
        hold(tx, "", "").await?;
        let Some(holder) = sqlx::query!(
            "SELECT org_id, workspace_id FROM router_changes \
             WHERE at <= to_timestamp($1::bigint / 1000000.0) ORDER BY at LIMIT 1",
            before,
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(Step::Done);
        };
        hold(
            tx,
            &holder.org_id.to_string(),
            &holder.workspace_id.to_string(),
        )
        .await?;
        sqlx::query!(
            "DELETE FROM router_changes WHERE org_id = $1 AND workspace_id = $2 AND version IN ( \
                 SELECT version FROM router_changes WHERE org_id = $1 AND workspace_id = $2 \
                   AND at <= to_timestamp($3::bigint / 1000000.0) ORDER BY version LIMIT $4)",
            holder.org_id,
            holder.workspace_id,
            before,
            REMOVED,
        )
        .execute(&mut **tx)
        .await?;
        Ok(Step::More)
    }
}

async fn hold(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
        org,
        workspace,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

impl Work for ChangesRemoval {
    fn name(&self) -> &'static str {
        "computes.router_changes"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(10)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(Self::step(tx, now))
    }
}

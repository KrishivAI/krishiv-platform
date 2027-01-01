// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest, the transaction: one collector batch, checked by [`prepare`], is written in one
//! cross-organization transaction under the member's holder, with the member's `ingest_positions` row locked first,
//! so two batches of one member never interleave.
//!
//! Per record, against the query's live row (read with its lock; the role reads states and times only):
//! - **no live row**: insert it; an end inserts it `ended` and its `query_history` row with it;
//! - **the seq rule takes it** (`seq` above the row's, and the row not `ended` unless the record is an end): update
//!   the row; an end over a running row inserts the history row, an end over an ended one (the platform's, or a
//!   lower-`seq` engine end) replaces it (`query_history_rewrite`, the engine's columns win);
//! - **refused by the rule**: a `Submitted` fills the live columns still unseen and, when the row is ended, the
//!   history row's still-null ones. A `Started` over a row that the platform ended before any start was read gives the
//!   live and the history row their start. Any other record is counted as stale.
//!
//! A live row without a member (the platform wrote it before the submit) gets this one from the first record that
//! finds it, a stale one, a `Progress` and an end of unknown state too; a query never leaves the member it has.
//!
//! **A query the platform submitted** (a console, MCP or load statement, a job's statement): the engine's events name
//! the engine's own session and the bare id of the user, while the platform's rows name the session `platformd` chose
//! and the principal as `usr_…` or `sp_…`. `submitted_by_platform` finds the statement or the job attempt by the
//! query id the platform gave, and the record is then written under the platform's session, principal, name and kind,
//! so the two sides share one row. `delegated_by` is `platformd`'s own service identity there, not an actor, and is
//! left out. A record whose statement is gone (expired) keeps the engine's names.
//!
//! The history row's statement text, times and "who" columns come from the live row inside `query_history_end`.
//!
//! **A running query's samples** (CO-1): a `Progress` keeps its worker's counters in `query_live.progress`, one entry
//! per worker, the one with the highest record `seq`. It makes no row, changes no state and sends no event, and it is
//! counted `stale` when it changes nothing: no live row, an ended one, an older or repeated sample, or a worker past
//! the first [`MAX_WORKERS`]. A worker whose sample is not kept sets `progress_partial`: the sum of the others is too
//! low to share a member's hour by.
//!
//! Every text value is bound with U+0000 replaced by U+FFFD (neither `text` nor `jsonb` holds it, and a user's
//! statement may carry it), and each record runs under a savepoint: a value the database still refuses (class 22, or a
//! `CHECK` failure) rolls back that record only and is counted `rejected`, so one record never wedges a member's
//! ingest. A record for a key with no live row that is older than the live rows' 8 days (housekeeping deleted the row)
//! is dropped and counted `late` (`late_ends` for an end), as says. A newer end with no live row first looks for a
//! history row of the query the platform ended (`query_history_platform_end`: the row the platform ended more than 8
//! days before, then deleted) and replaces it as above, counted `late`, so the query is listed once; its `query.state`
//! starts again at 1 (the deleted row held the counter) and is sent only when the state changes. Only an end looks for
//! that row: a `Started` newer than 8 days that arrives before the end (a query queued for more than a day on a
//! cut-off member) inserts a `running` live row, and the end then writes a second history row next to the platform's.
//! A `CHECK` failure includes "no partition of relation found for row": inside the window that means
//! `records_partition_ensure` (today ± 8 days) has not run for days, and those records are dropped as `rejected`, not
//! retried, so the `rejected` counter is the signal of a housekeeping outage. An end with a state `query_history` does
//! not hold (counted `unknown_state`) leaves the live row as it was, `running` until the sweep ends it as the
//! platform's.
//!
//! **How far the file was read** (CO-1): `ingest_positions.read_through`
//! takes the batch's, forward only, and never past the database's clock: a collector whose clock is ahead would
//! otherwise make time nobody has read count as idle for good. A batch that names a loss writes an `ingest_gaps` row
//! from the `read_through` before it; the first record ingest takes after the loss closes it, in this batch or a later
//! one. A loss sent again changes nothing. One loss can have two rows (an empty batch names it, then its first line
//! comes in a later segment): the same record closes both.
//!
//! **A refused batch.** A batch refused whole is refused for good, so its collector reads no further. The refusal
//! writes an open `ingest_gaps` row from the stored `read_through` (and the member's position row, before its first
//! batch): the stretch counts as not read, not as idle.
//!
//! **`query.state`** (the note's item 2): each record that changes the live row's state raises
//! `query_live.state_seq` by one under the row's lock and appends one event in the same transaction
//! ([`outbox::append_holder`]), its `seq` that counter, so a query's events are 1, 2, 3 with no hole. An insert
//! starts at 1; an update to another state raises it; an engine end that replaces an ended row raises it when the
//! replaced history row's state differs from the new one (or no old row was left). A record that keeps the state
//! (`Queued` after `Submitted`), a fill, or one the rules refuse sends nothing. `data` holds the ids and the state
//! (`queued`, `running`, `finished`, `failed`, `denied`, `cancelled`), never content. The batch wakes the relay once
//! ([`outbox::wake_relay`]) when it appended any.

use std::borrow::Cow;
use std::fmt::Write as _;

use jiff::Timestamp;
use krishiv_platform_api::workspace_token::compute_name;
use krishiv_platform_collector::event::{Body, QueryEvent, UsageRecord};
use krishiv_platform_collector::reader::Position;
use krishiv_platform_collector::run::IngestBatch;
use krishiv_platform_store::outbox::{self, NewEvent, query_subject_id};
use krishiv_platform_store::records::job_query::principal;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::{ComputeId, PlatformId as _, WorkspaceId};
use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::claim::{BY_COMPUTE, Claim};
use crate::ingest::{Accepted, IngestCounts, Prepared, Refusal, Window, prepare};
use crate::queries::STATEMENT_SOURCE;
use krishiv_platform_store::cost_tags::QUERY_TAG;

/// The `ingest_positions.stream` of the engine's event file.
pub const EVENTS_STREAM: &str = "events";

/// The member a batch comes from, as the caller's token and the compute row name it (never the body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The compute's organization.
    pub org_id: Uuid,
    /// The compute's workspace.
    pub workspace_id: Uuid,
    /// The compute, as its rows hold it: the bare UUID. The engine's events name it by `Member::engine_name`.
    pub compute_id: String,
    /// The member.
    pub member_id: String,
}

impl Member {
    /// The name the compute has at its engine; `None` when `compute_id` is no UUID.
    fn engine_name(&self) -> Option<String> {
        let compute = self.compute_id.parse().ok()?;
        Some(compute_name(
            WorkspaceId::from_uuid(self.workspace_id),
            ComputeId::from_uuid(compute),
        ))
    }
}

/// What a batch's transaction did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Written {
    /// What [`prepare`] left out.
    pub counts: IngestCounts,
    /// Records that changed a live or history row.
    pub applied: u64,
    /// Records the seq or ended rule refused, a replayed `Submitted` and a `Progress` that changed nothing: state, times
    /// and history stay as they were. One that finds a live row without a member still sets it.
    pub stale: u64,
    /// A fill or a replace that found no history row, or a record for a key whose live row housekeeping deleted
    /// (`records_late_total`).
    pub late: u64,
    /// Of `late`, the end records for a deleted live row (`records_late_total{kind="query_end"}`).
    pub late_ends: u64,
    /// End records whose state is not one `query_history` holds: left out.
    pub unknown_state: u64,
    /// Records whose values the database refused (class 22 or a `CHECK`): rolled back alone, the batch kept.
    pub rejected: u64,
    /// `query.state` events appended (one per state change).
    pub events: u64,
    /// A claim's records left out because its compute already has as many live queries as it may.
    pub not_taken: u64,
    /// Rows a claim added to the live and history tables.
    pub rows: u64,
    /// The live rows a claim opened, less those it ended.
    pub open: i64,
    /// The batch said its collector's buffer is full.
    pub buffer_full: bool,
}

/// How long an `ended` live row is kept after its `ended_at`: a record for a key with no live row emitted before
/// `now - LIVE_KEPT_MS` finds its row deleted by housekeeping and is dropped as late.
pub const LIVE_KEPT_MS: i64 = 8 * 24 * 60 * 60 * 1000;

/// Why a batch was not written.
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// Nothing of the batch may be written (`403` or `400`).
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// The stored position is not a `{generation, line}` object.
    #[error("the stored ingest position does not parse: {0}")]
    Position(#[source] serde_json::Error),
    /// The database.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for IngestError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// Checks and writes one batch of `member`'s, in one transaction.
///
/// # Errors
/// [`IngestError::Refused`] when the batch is refused whole (only its gap is written); the database otherwise.
pub async fn ingest(
    store: &Store,
    member: &Member,
    batch: IngestBatch,
    window: Window,
) -> Result<Written, IngestError> {
    let mut tx = store.cross_organization().await?;
    hold(&mut tx, member).await?;
    let stored = stored_position(&mut tx, member).await?;
    let (position, read_before) =
        stored.map_or((None, None), |s| (Some(s.position), s.read_through));
    let through = batch.through.generation;
    let buffer_full = batch.buffer_full;
    let engine_name = member.engine_name();
    let names: Vec<&str> = std::iter::once(member.compute_id.as_str())
        .chain(engine_name.as_deref())
        .collect();
    let prepared = match prepare(batch, position, &names, window) {
        Ok(p) => p,
        Err(refusal) => {
            mark_refused(&mut tx, member, through, read_before).await?;
            tx.commit().await?;
            return Err(refusal.into());
        }
    };
    let mut written = Written {
        counts: prepared.counts,
        buffer_full,
        ..Written::default()
    };
    let now_ms = Timestamp::now().as_millisecond();
    for record in &prepared.records {
        apply_alone(&mut tx, member, None, &record.event, now_ms, &mut written).await?;
    }
    put_position(&mut tx, member, &prepared).await?;
    if let Some(generation) = prepared.lost_before {
        open_gap(&mut tx, member, generation, read_before).await?;
    }
    if let Some(first) = prepared.records.first() {
        close_gaps(&mut tx, member, first).await?;
    }
    if written.events > 0 {
        // One wake-up for the batch's `query.state` events.
        outbox::wake_relay(&mut tx).await?;
    }
    // Last, so that the member's row is locked only until the commit, and only when the flag changes.
    mark_buffer_full(&mut tx, member, buffer_full).await?;
    tx.commit().await?;
    Ok(written)
}

/// Applies one record under a savepoint: values the database refuses roll back that record alone, and are counted.
pub(crate) async fn apply_alone(
    tx: &mut CrossOrgTx,
    member: &Member,
    claim: Option<&Claim>,
    event: &QueryEvent,
    now_ms: i64,
    written: &mut Written,
) -> Result<(), IngestError> {
    sqlx::query("SAVEPOINT ingest_record")
        .execute(&mut **tx)
        .await?;
    let before = *written;
    match apply(tx, member, claim, event, now_ms, written).await {
        Ok(()) => {
            sqlx::query("RELEASE SAVEPOINT ingest_record")
                .execute(&mut **tx)
                .await?;
            Ok(())
        }
        Err(IngestError::Store(StoreError::Database(e))) if refused_value(&e) => {
            sqlx::query("ROLLBACK TO SAVEPOINT ingest_record")
                .execute(&mut **tx)
                .await?;
            *written = before;
            written.rejected += 1;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Whether the database refused a record's values (data exception class 22, or a `CHECK` violation 23514): that
/// record cannot ever be written, so it is rolled back alone; any other error fails the batch, to be retried.
fn refused_value(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c.starts_with("22") || c == "23514")
}

/// `v` with U+0000 replaced by U+FFFD in every string and object key (Postgres `text` and `jsonb` refuse it).
fn scrub(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(scrub_str(&s).into_owned()),
        Value::Array(a) => Value::Array(a.into_iter().map(scrub).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (scrub_str(&k).into_owned(), scrub(v)))
                .collect(),
        ),
        other => other,
    }
}

/// `s` with U+0000 replaced by U+FFFD.
pub(crate) fn scrub_str(s: &str) -> Cow<'_, str> {
    if s.contains('\0') {
        Cow::Owned(s.replace('\0', "\u{FFFD}"))
    } else {
        Cow::Borrowed(s)
    }
}

/// Sets the member's holder, local to the transaction.
pub(crate) async fn hold(tx: &mut CrossOrgTx, member: &Member) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(member.org_id.to_string())
    .bind(member.workspace_id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The member's `ingest_positions` row before the batch.
#[derive(Debug)]
struct Stored {
    position: Position,
    /// `read_through` as text.
    read_through: Option<String>,
}

/// The member's stored position, its row locked to the end of the transaction; `None` before its first batch.
async fn stored_position(
    tx: &mut CrossOrgTx,
    member: &Member,
) -> Result<Option<Stored>, IngestError> {
    let stored: Option<(Value, Option<String>)> = sqlx::query_as(
        "SELECT position, read_through::text FROM ingest_positions WHERE org_id = $1 AND compute_id = $2 AND member_id = $3 \
         AND stream = $4 FOR UPDATE",
    )
    .bind(member.org_id)
    .bind(&member.compute_id)
    .bind(&member.member_id)
    .bind(EVENTS_STREAM)
    .fetch_optional(&mut **tx)
    .await?;
    stored
        .map(|(position, read_through)| {
            Ok(Stored {
                position: serde_json::from_value(position).map_err(IngestError::Position)?,
                read_through,
            })
        })
        .transpose()
}

/// Writes the member's position and how far its file was read; the final batch sets `final_at` once (a replayed
/// final batch keeps the first). `GREATEST` passes over a null, so a batch without a `read_through` keeps the stored
/// one.
async fn put_position(
    tx: &mut CrossOrgTx,
    member: &Member,
    prepared: &Prepared,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position, final_at, read_through) \
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 THEN now() END, \
         CASE WHEN $7::bigint IS NOT NULL THEN 'epoch'::timestamptz \
         + least($7, (extract(epoch FROM now()) * 1000000)::bigint) * interval '1 microsecond' END) \
         ON CONFLICT (org_id, compute_id, member_id, stream) DO UPDATE \
         SET position = excluded.position, updated_at = now(), \
         read_through = greatest(ingest_positions.read_through, excluded.read_through), \
         final_at = CASE WHEN $6 THEN coalesce(ingest_positions.final_at, now()) ELSE ingest_positions.final_at END",
    )
    .bind(member.org_id)
    .bind(&member.compute_id)
    .bind(&member.member_id)
    .bind(EVENTS_STREAM)
    .bind(json!({"generation": prepared.position.generation, "line": prepared.position.line}))
    .bind(prepared.final_batch)
    .bind(prepared.read_through.map(|t| t.max(0)))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records on the member whether its collector's buffer is full ([`IngestBatch::buffer_full`]).
async fn mark_buffer_full(
    tx: &mut CrossOrgTx,
    member: &Member,
    full: bool,
) -> Result<(), sqlx::Error> {
    // A member id that is not a UUID has no `compute_members` row.
    let Ok(id) = member.member_id.parse::<Uuid>() else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE compute_members SET records_buffer_full = $4 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND records_buffer_full <> $4",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(id)
    .bind(full)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Marks that nothing of the member is read from here on: an open gap, after the member's position row (the start of
/// the file before its first batch, which no line is at or below). That row has no `read_through` and is not final, so the job
/// sweeper waits its full wait for the member's events, as for one that is behind, not as for one with no reader.
async fn mark_refused(
    tx: &mut CrossOrgTx,
    member: &Member,
    generation: u64,
    read_before: Option<String>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(member.org_id)
    .bind(&member.compute_id)
    .bind(&member.member_id)
    .bind(EVENTS_STREAM)
    .bind(json!({"generation": 0, "line": 0}))
    .execute(&mut **tx)
    .await?;
    if !open_gap(tx, member, generation, read_before.clone()).await? {
        // A loss sent before holds this segment's row, which may be closed: the stretch goes under the next one.
        open_gap(tx, member, generation.saturating_add(1), read_before).await?;
    }
    Ok(())
}

/// Writes the unread stretch before segment `generation`, from `read_before` (the stored `read_through` before this
/// batch); it stays open until [`close_gaps`]. Keeps the row of a loss sent before, and answers `false` when there is one.
async fn open_gap(
    tx: &mut CrossOrgTx,
    member: &Member,
    generation: u64,
    read_before: Option<String>,
) -> Result<bool, sqlx::Error> {
    let written = sqlx::query(
        "INSERT INTO ingest_gaps (org_id, compute_id, member_id, stream, generation, lost_from) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz) ON CONFLICT DO NOTHING",
    )
    .bind(member.org_id)
    .bind(&member.compute_id)
    .bind(&member.member_id)
    .bind(EVENTS_STREAM)
    .bind(segment(generation))
    .bind(read_before)
    .execute(&mut **tx)
    .await?;
    Ok(written.rows_affected() > 0)
}

/// Ends the member's open stretches at the time of `first`, the batch's first record.
async fn close_gaps(
    tx: &mut CrossOrgTx,
    member: &Member,
    first: &Accepted,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE ingest_gaps SET lost_to = 'epoch'::timestamptz + $6::bigint * interval '1 millisecond' \
         WHERE org_id = $1 AND compute_id = $2 AND member_id = $3 AND stream = $4 AND generation <= $5 \
         AND lost_to IS NULL",
    )
    .bind(member.org_id)
    .bind(&member.compute_id)
    .bind(&member.member_id)
    .bind(EVENTS_STREAM)
    .bind(segment(first.at.generation))
    .bind(first.event.emitted_at_ms.max(0))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A segment's number as the table holds it.
fn segment(generation: u64) -> i64 {
    i64::try_from(generation).unwrap_or(i64::MAX)
}

/// The live row's columns the role reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Live {
    /// `queued`, `running` or `ended`.
    pub(crate) state: String,
    /// The highest applied `seq`.
    pub(crate) seq: i64,
    /// `ended_at` as text, set when `ended` (it finds the history row's partition).
    pub(crate) ended_at: Option<String>,
    /// Whether the query's `Submitted` was applied.
    pub(crate) submitted_seen: bool,
    /// The last `query.state` event's `seq` (0 before the first).
    pub(crate) state_seq: i64,
    /// Whether the platform ended it (`ended_by`).
    pub(crate) platform_ended: bool,
    /// Whether the query's start is known (`started_at`).
    pub(crate) started: bool,
    /// Whether the query's member is known: a row the platform wrote before the submit has none.
    pub(crate) member: bool,
    /// Whether it is a claim: the compute reported it, the platform did not see it.
    pub(crate) claimed: bool,
}

/// What one record does to its query's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// No live row: insert it (and the history row for an end).
    Insert,
    /// The seq rule takes it over a row not ended.
    Update,
    /// An engine end over an ended row: replace the history row found by the old `ended_at`.
    Replace {
        /// The live row's `ended_at`.
        old_ended_at: String,
    },
    /// A `Submitted` the rule refused whose columns are unseen: fill them, and the history row's when ended.
    Fill {
        /// The live row's `ended_at` when it is ended.
        ended_at: Option<String>,
    },
    /// A `Started` of a query that the platform ended and whose start is missing: fill it, here and in the history
    /// row, so the query has the time it ran.
    Start {
        /// The live row's `ended_at`.
        ended_at: String,
    },
    /// Nothing changes, except the member of a row that had none.
    Stale,
}

/// The live state a record sets, `None` for `Progress`, which sets none.
fn live_state(body: &Body) -> Option<&'static str> {
    match body {
        Body::Submitted { .. } | Body::Queued => Some("queued"),
        Body::Started { .. } => Some("running"),
        Body::Finished { .. } | Body::Cancelled { .. } => Some("ended"),
        Body::Progress { .. } => None,
    }
}

/// The step for a record of state `new_state` and `seq`, given the query's live row.
pub(crate) fn decide(live: Option<&Live>, new_state: &str, seq: i64, submitted: bool) -> Step {
    let Some(live) = live else {
        return Step::Insert;
    };
    let ended = live.state == "ended";
    if seq > live.seq && (!ended || new_state == "ended") {
        return match (&live.ended_at, ended) {
            (Some(old), true) => Step::Replace {
                old_ended_at: old.clone(),
            },
            _ => Step::Update,
        };
    }
    if submitted && !live.submitted_seen {
        return Step::Fill {
            ended_at: live.ended_at.clone().filter(|_| ended),
        };
    }
    if new_state == "running"
        && live.platform_ended
        && !live.started
        && let Some(ended_at) = live.ended_at.clone()
    {
        return Step::Start { ended_at };
    }
    Step::Stale
}

/// The `query_history.state` of an engine end, `None` for a state the table does not hold. The engine's
/// `denied` is a failure whose error class says why (the table has no `denied`).
pub(crate) fn history_state(body: &Body) -> Option<&'static str> {
    match body {
        Body::Finished { state, .. } => match state.as_str() {
            "finished" | "succeeded" => Some("finished"),
            "failed" | "denied" => Some("failed"),
            _ => None,
        },
        Body::Cancelled { .. } => Some("cancelled"),
        _ => None,
    }
}

/// When the run began, from the engine's end record; `None` for a query that never ran. The engine sets `queued_ns`
/// when a query starts (0 if it did not wait). Without it the record's window begins at the submission.
fn run_start(body: &Body) -> Option<String> {
    run_start_ms(body).and_then(at)
}

/// [`run_start`] in milliseconds.
pub(crate) fn run_start_ms(body: &Body) -> Option<i64> {
    let (Body::Finished { usage, .. } | Body::Cancelled { usage, .. }) = body else {
        return None;
    };
    usage.queued_ns?;
    Some(usage.window_start_ms).filter(|ms| *ms > 0)
}

/// The event's time as RFC 3339 text for a `timestamptz`; `None` outside jiff's range.
fn at(ms: i64) -> Option<String> {
    Timestamp::from_millisecond(ms).ok().map(|t| t.to_string())
}

const KEY: &str =
    "org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND session_id = $4 AND query_id = $5";

/// [`KEY`] qualified, for an update that joins the record's columns.
const LIVE_KEY: &str = "query_live.org_id = $1 AND query_live.workspace_id = $2 AND query_live.compute_id = $3 \
     AND query_live.session_id = $4 AND query_live.query_id = $5";

/// The platform's own names of a query it submitted.
struct Submission {
    session_id: String,
    /// The principal's id, name and kind; `None` when the principal is gone.
    principal: Option<(String, String, &'static str)>,
}

/// The statement or the job attempt that sent this query to the engine, `None` for a query of a client's own session.
/// Both are found by the id the platform gave the query and only for the principal it ran as: another user of the
/// compute can send a query under the same id, and must not write onto that row. An attempt's engine session, which
/// the engine chose, must match too.
///
/// A statement is deleted an hour after its end. An event read later than that finds none and is written under the
/// engine's session, next to the platform's ended row: this role may not read whose that row is, and an owner that is
/// not checked must not be written over.
async fn submitted_by_platform(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
) -> Result<Option<Submission>, sqlx::Error> {
    let found = sqlx::query(
        "SELECT q.session_id, q.principal, p.kind, p.name FROM ( \
             SELECT s.session_id::text AS session_id, s.owner_principal AS principal FROM console_statements s \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.compute_id::text = $3 \
               AND s.operation_id::text = $5 AND s.owner_principal::text = $6 \
             UNION ALL \
             SELECT a.engine_session_id::text, r.run_as_principal FROM task_attempts a \
             JOIN runs r ON r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
             WHERE a.org_id = $1 AND a.workspace_id = $2 AND a.compute_id::text = $3 \
               AND a.engine_server_session_id = $4 AND $5 = ANY(a.query_ids) AND a.engine_session_id IS NOT NULL \
               AND r.run_as_principal::text = $6 \
         ) q LEFT JOIN principals p ON p.org_id = $1 AND p.id = q.principal LIMIT 1",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(&*scrub_str(&event.query.principal))
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = found else {
        return Ok(None);
    };
    let kind: Option<String> = row.try_get("kind")?;
    let name: Option<String> = row.try_get("name")?;
    Ok(Some(Submission {
        session_id: row.try_get("session_id")?,
        principal: principal(kind.as_deref(), row.try_get("principal")?)
            .zip(name)
            .map(|((id, kind), name)| (id, name, kind)),
    }))
}

/// Applies one record.
async fn apply(
    tx: &mut CrossOrgTx,
    member: &Member,
    claim: Option<&Claim>,
    event: &QueryEvent,
    now_ms: i64,
    written: &mut Written,
) -> Result<(), IngestError> {
    let mut event = Cow::Borrowed(event);
    let mut who = None;
    // A claim never speaks for a query the platform submitted.
    if claim.is_none()
        && let Some(found) = submitted_by_platform(tx, member, &event).await?
    {
        let query = &mut event.to_mut().query;
        query.session_id = found.session_id;
        query.delegated_by = None;
        if let Some((id, name, kind)) = found.principal {
            query.principal = id;
            who = Some(json!({"principal_name": name, "principal_kind": kind}));
        }
    }
    let (event, who) = (&*event, who.as_ref());
    let (session_id, query_id) = (
        scrub_str(&event.query.session_id),
        scrub_str(&event.query.query_id),
    );
    let live = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT state, seq, ended_at::text AS ended_at, submitted_seen, state_seq, \
         ended_by IS NOT DISTINCT FROM 'platform' AS platform_ended, started_at IS NOT NULL AS started, \
         member_id IS NOT NULL AS member, reported_by = 'compute' AS claimed FROM query_live WHERE {KEY} FOR UPDATE"
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*session_id)
    .bind(&*query_id)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| -> Result<Live, sqlx::Error> {
        Ok(Live {
            state: r.try_get("state")?,
            seq: r.try_get("seq")?,
            ended_at: r.try_get("ended_at")?,
            submitted_seen: r.try_get("submitted_seen")?,
            state_seq: r.try_get("state_seq")?,
            platform_ended: r.try_get("platform_ended")?,
            started: r.try_get("started")?,
            member: r.try_get("member")?,
            claimed: r.try_get("claimed")?,
        })
    })
    .transpose()?;
    if claim.is_some() && live.as_ref().is_some_and(|l| !l.claimed) {
        // A claim changes nothing the platform saw itself.
        written.stale += 1;
        return Ok(());
    }
    if live.as_ref().is_some_and(|l| !l.member) {
        set_member(tx, member, event).await?;
    }
    let Some(state) = live_state(&event.body) else {
        // `decide` has no step for it: a sample changes neither the state nor the row's `seq`.
        let running = live.as_ref().is_some_and(|l| l.state != "ended");
        if running && set_progress(tx, member, event).await? {
            written.applied += 1;
        } else {
            written.stale += 1;
        }
        return Ok(());
    };
    let end = state == "ended";
    let history = if end {
        let Some(h) = history_state(&event.body) else {
            written.unknown_state += 1;
            return Ok(());
        };
        Some(h)
    } else {
        None
    };
    if live.is_none() && event.emitted_at_ms < now_ms.saturating_sub(LIVE_KEPT_MS) {
        // Housekeeping deleted the row (or it never was): a late record, not a new query.
        written.late += 1;
        if end {
            written.late_ends += 1;
        }
        return Ok(());
    }
    if !end && live.is_none() && claim.is_some_and(|c| written.open >= c.live_left) {
        written.not_taken += 1;
        return Ok(());
    }
    let seq = event_seq(event);
    let emitted = at(event.emitted_at_ms);
    let submitted = matches!(event.body, Body::Submitted { .. });
    let step = decide(live.as_ref(), state, seq, submitted);
    let mut cols = live_columns(event, state, seq, emitted.as_deref());
    if claim.is_some() {
        // The key columns give a claim's principal, and it has no actor.
        cols.retain(|(c, _)| !matches!(*c, "principal_id" | "actor_id"));
    }
    if let (true, Some(who)) = (submitted, who) {
        cols.push(("principal_name", who["principal_name"].clone()));
        cols.push(("principal_kind", who["principal_kind"].clone()));
    }
    // The end record's start, only where none was read: the history functions prefer what the end gives.
    let start = run_start(&event.body).filter(|_| live.as_ref().is_none_or(|l| !l.started));
    if let Some(start) = &start {
        cols.push(("started_at", json!(start)));
    }
    if end && live.is_some() {
        // The end's exact usage replaces the samples.
        cols.push(("progress", Value::Null));
    }
    let start = start.as_deref();
    let shown = event_state(&event.body, state);
    // The `query.state` this record sends, by the live row it leaves: the counter's next value.
    let mut changed = None;
    match step {
        Step::Stale => {
            written.stale += 1;
            return Ok(());
        }
        Step::Insert => {
            cols.push(("state_seq", json!(1)));
            changed = Some(1);
            let mut all = key_columns(member, claim, event);
            all.extend(cols);
            insert_live(tx, &all).await?;
            if claim.is_some() {
                written.rows += 1;
                written.open += i64::from(!end);
            } else if let (Some(h), Some(before)) = (history, emitted.as_deref()) {
                // An end with no live row: housekeeping may have deleted the row the platform ended, more than 8
                // days before, and left the platform's history row (P3).
                if let Some(old) = platform_end(tx, member, event, before).await? {
                    let row = history_row(
                        tx,
                        member,
                        claim,
                        (event, who),
                        h,
                        emitted.as_deref(),
                        start,
                    )
                    .await?;
                    // `None`: the row went between the two calls (its day dropped); the end is inserted below.
                    if let Some(replaced) = rewrite(tx, member, event, &old, &row, true).await? {
                        written.late += 1;
                        written.applied += 1;
                        if replaced == h {
                            // Nothing is sent, so the counter stays at 0: a later end with another state sends 1,
                            // not 2 (no hole; review of 4b92f4d88).
                            update_live(tx, member, event, &vec![("state_seq", json!(0))]).await?;
                        } else {
                            state_event(tx, member, event, 1, shown).await?;
                            written.events += 1;
                        }
                        return Ok(());
                    }
                }
            }
        }
        Step::Update => {
            if let Some(live) = live.as_ref().filter(|l| l.state != state) {
                let next = live.state_seq.saturating_add(1);
                cols.push(("state_seq", json!(next)));
                changed = Some(next);
            }
            update_live(tx, member, event, &cols).await?;
            if claim.is_some() && end {
                written.open -= 1;
            }
        }
        Step::Replace { ref old_ended_at } => {
            // Only an end replaces, and an end's state was checked above.
            let Some(h) = history else {
                // Unreachable (only an end replaces); counted, not an error, so the batch is never retried for
                // ever on it.
                written.unknown_state += 1;
                return Ok(());
            };
            // The row stays ended; the engine's end and seq replace the platform's (or the lower engine end).
            update_live(tx, member, event, &cols).await?;
            let row = history_row(
                tx,
                member,
                claim,
                (event, who),
                h,
                emitted.as_deref(),
                start,
            )
            .await?;
            let replaced = rewrite(tx, member, event, old_ended_at, &row, true).await?;
            if replaced.is_none() {
                // The old row is gone (its day dropped, or none was written): the engine's row is inserted from
                // the live row, now ended at this end, so the query is never lost from both tables.
                history_end(tx, member, event, &row).await?;
                written.late += 1;
                written.rows += u64::from(claim.is_some());
            }
            // The row stays `ended`: the change is in the final state, which only the rewrite saw.
            if replaced.as_deref() != Some(h) {
                let next = raise_state_seq(tx, member, event).await?;
                state_event(tx, member, event, next, shown).await?;
                written.events += 1;
            }
            written.applied += 1;
            return Ok(());
        }
        Step::Fill { ref ended_at } => {
            let filled = fill_live(tx, member, event, &cols).await?;
            if filled && let Some(old) = ended_at {
                let mut row: Map<String, Value> = cols
                    .iter()
                    .filter(|(c, _)| SUBMITTED_COLUMNS.contains(c))
                    .map(|(c, v)| ((*c).to_owned(), v.clone()))
                    .collect();
                row.insert("member_id".to_owned(), json!(member.member_id));
                if rewrite(tx, member, event, old, &scrub(Value::Object(row)), false)
                    .await?
                    .is_none()
                {
                    written.late += 1;
                }
            }
            if filled {
                written.applied += 1;
            } else {
                written.stale += 1;
            }
            return Ok(());
        }
        Step::Start { ref ended_at } => {
            // A time that no `timestamptz` holds fills nothing.
            let Some(started) = emitted.as_deref() else {
                written.stale += 1;
                return Ok(());
            };
            // State, seq and end stay, so no event is sent.
            update_live(tx, member, event, &vec![("started_at", json!(started))]).await?;
            let row = scrub(json!({"started_at": started, "member_id": member.member_id}));
            if rewrite(tx, member, event, ended_at, &row, false)
                .await?
                .is_none()
            {
                written.late += 1;
            }
            written.applied += 1;
            return Ok(());
        }
    }
    if let Some(h) = history {
        let row = history_row(
            tx,
            member,
            claim,
            (event, who),
            h,
            emitted.as_deref(),
            start,
        )
        .await?;
        history_end(tx, member, event, &row).await?;
        written.rows += u64::from(claim.is_some());
    }
    if let Some(next) = changed {
        state_event(tx, member, event, next, shown).await?;
        written.events += 1;
    }
    written.applied += 1;
    Ok(())
}

/// The state a `query.state` event shows: the live state, or for an end the engine's own (`denied` kept, which
/// `query_history` holds as `failed`).
fn event_state(body: &Body, live: &'static str) -> &'static str {
    match body {
        Body::Finished { state, .. } if state == "denied" => "denied",
        _ => history_state(body).unwrap_or(live),
    }
}

/// Gives the live row the record's member where it has none; a query never leaves the member it has.
async fn set_member(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE query_live SET member_id = $6, updated_at = now() WHERE {KEY} AND member_id IS NULL"
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(&member.member_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The workers of one query whose samples are kept, so that a member cannot grow a row without end.
pub const MAX_WORKERS: i64 = 64;

/// The longest worker id a sample is kept for, in bytes.
const MAX_WORKER_ID: usize = 256;

/// Keeps a `Progress` as its worker's sample when it is newer than the one there; whether it was kept. A worker that
/// has none and gets none marks the row's samples as partial.
///
/// A sample counts from the query's start, so one that is lost, or comes before the query's row, is made good by its
/// worker's next one; until then the sum is too low. A worker that starts again under the same id counts its samples
/// from the beginning, and they are stale until they pass the number of the one kept.
async fn set_progress(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
) -> Result<bool, sqlx::Error> {
    let Body::Progress { usage, .. } = &event.body else {
        return Ok(false);
    };
    let worker = scrub_str(usage.record_id.worker_id.as_deref().unwrap_or_default());
    let seq = i64::try_from(usage.record_id.seq).unwrap_or(i64::MAX);
    let sample = json!({
        "seq": seq,
        "at_ms": event.emitted_at_ms,
        "wall_ns": usage.wall_ns,
        "cpu_ns": usage.cpu_ns,
        "bytes_scanned": usage.bytes_scanned,
        "bytes_written": usage.bytes_written,
        "spill_bytes": usage.spill_bytes,
        "peak_memory_bytes": usage.peak_memory_bytes,
    });
    let max_workers = if worker.len() > MAX_WORKER_ID {
        0
    } else {
        MAX_WORKERS
    };
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE query_live \
         SET progress = coalesce(progress, '{{}}'::jsonb) || jsonb_build_object($6::text, $7::jsonb), \
             updated_at = now() \
         WHERE {KEY} AND state <> 'ended' \
           AND CASE WHEN progress ? $6 THEN (progress -> $6 ->> 'seq')::bigint < $8 \
                    ELSE (SELECT count(*) FROM jsonb_object_keys(coalesce(progress, '{{}}'::jsonb))) < $9 END"
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(&*worker)
    .bind(sample)
    .bind(seq)
    .bind(max_workers)
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() > 0 {
        return Ok(true);
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE query_live SET progress_partial = true, updated_at = now() \
         WHERE {KEY} AND state <> 'ended' AND NOT progress_partial AND NOT coalesce(progress ? $6, false)"
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(&*worker)
    .execute(&mut **tx)
    .await?;
    Ok(false)
}

/// Raises the live row's `state_seq` by one (the row is locked by this transaction) and answers it.
async fn raise_state_seq(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE query_live SET state_seq = state_seq + 1 WHERE {KEY} RETURNING state_seq"
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .fetch_one(&mut **tx)
    .await
}

/// Appends the record's `query.state` at `seq`, under the holder [`hold`] set (the note's item 2).
async fn state_event(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
    seq: i64,
    state: &str,
) -> Result<(), StoreError> {
    let (session_id, query_id) = (
        scrub_str(&event.query.session_id),
        scrub_str(&event.query.query_id),
    );
    let data = json!({
        "compute_id": member.compute_id,
        "session_id": session_id,
        "query_id": query_id,
        "state": state,
    });
    outbox::append_holder(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: "query.state".to_owned(),
            workspace_id: Some(member.workspace_id),
            subject_type: "query".to_owned(),
            subject_id: query_subject_id(
                member.workspace_id,
                &member.compute_id,
                &session_id,
                &query_id,
            ),
            seq,
            actor: json!({"kind": "engine"}).to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
}

/// The live columns a `Submitted` sets, and the fill fills.
const SUBMITTED_COLUMNS: [&str; 7] = [
    "principal_id",
    "principal_name",
    "principal_kind",
    "actor_id",
    "statement_class",
    "statement_text",
    "submitted_at",
];

type Columns = Vec<(&'static str, Value)>;

/// The event's `seq` as the tables hold it.
fn event_seq(event: &QueryEvent) -> i64 {
    i64::try_from(event.seq).unwrap_or(i64::MAX)
}

fn key_columns(member: &Member, claim: Option<&Claim>, event: &QueryEvent) -> Columns {
    let mut cols = vec![
        ("org_id", json!(member.org_id)),
        ("workspace_id", json!(member.workspace_id)),
        ("compute_id", json!(member.compute_id)),
        ("session_id", json!(event.query.session_id)),
        ("query_id", json!(event.query.query_id)),
        ("member_id", json!(member.member_id)),
    ];
    if let Some(claim) = claim {
        cols.extend([
            ("reported_by", json!(BY_COMPUTE)),
            ("claimed_tags", json!(event.query.tags)),
            ("principal_id", json!(event.query.principal)),
            ("principal_name", json!(claim.compute_name)),
            ("principal_kind", json!("service")),
        ]);
    }
    cols
}

/// The live columns a record sets besides the key: never one it does not carry, so an update reads no content.
fn live_columns(event: &QueryEvent, state: &str, seq: i64, emitted: Option<&str>) -> Columns {
    let mut cols: Columns = vec![("state", json!(state)), ("seq", json!(seq))];
    match &event.body {
        Body::Submitted {
            statement_class,
            text,
        } => {
            cols.push(("principal_id", json!(event.query.principal)));
            cols.push(("actor_id", json!(event.query.delegated_by)));
            cols.push(("statement_class", json!(statement_class)));
            cols.push(("statement_text", json!(text)));
            cols.push(("submitted_at", json!(emitted)));
            cols.push(("submitted_seen", json!(true)));
        }
        Body::Started { .. } => cols.push(("started_at", json!(emitted))),
        Body::Finished { .. } | Body::Cancelled { .. } => {
            cols.push(("ended_at", json!(emitted)));
            cols.push(("ended_by", json!("engine")));
        }
        Body::Queued | Body::Progress { .. } => {}
    }
    cols
}

/// An insert of the named columns, their values read from the record `$1` with the table's own types.
fn insert_sql(table: &str, cols: &Columns) -> String {
    let names = cols.iter().map(|(c, _)| *c).collect::<Vec<_>>().join(", ");
    format!(
        "INSERT INTO {table} ({names}) SELECT {names} FROM jsonb_populate_record(NULL::{table}, $1)"
    )
}

async fn insert_live(tx: &mut CrossOrgTx, cols: &Columns) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(insert_sql("query_live", cols)))
        .bind(object(cols))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The columns as one record value, U+0000 scrubbed.
fn object(cols: &Columns) -> Value {
    scrub(Value::Object(
        cols.iter()
            .map(|(c, v)| ((*c).to_owned(), v.clone()))
            .collect(),
    ))
}

/// `SET c = r.c, ...` from the record `$6`, plus `updated_at`.
fn set_list(cols: &Columns) -> String {
    let mut out = String::new();
    for (c, _) in cols {
        let _ = write!(out, "{c} = r.{c}, ");
    }
    out.push_str("updated_at = now()");
    out
}

async fn update_live(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
    cols: &Columns,
) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE query_live SET {} FROM jsonb_populate_record(NULL::query_live, $6) r WHERE {}",
        set_list(cols),
        LIVE_KEY
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(object(cols))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The late `Submitted`'s fill: its columns only, while unseen; no state or seq change. True when it filled.
async fn fill_live(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
    cols: &Columns,
) -> Result<bool, sqlx::Error> {
    let fill: Columns = cols
        .iter()
        .filter(|(c, _)| SUBMITTED_COLUMNS.contains(c) || *c == "submitted_seen")
        .cloned()
        .collect();
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE query_live SET {} FROM jsonb_populate_record(NULL::query_live, $6) r WHERE {} \
         AND NOT query_live.submitted_seen",
        set_list(&fill),
        LIVE_KEY
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(object(&fill))
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The `source` and the `query_tag` of the console or MCP statement whose run is this query (what `computes` writes at
/// a statement's end), `None` when no statement ran it. The engine's events can come before that end, which then
/// writes no history row, so the engine end's row takes both from the statement itself.
async fn statement_tags(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {STATEMENT_SOURCE}, s.query_tag FROM console_statements s \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.compute_id::text = $3 \
           AND s.session_id::text = $4 AND s.operation_id::text = $5 LIMIT 1"
    )))
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .fetch_optional(&mut **tx)
    .await
}

/// The history columns an end event gives (no key; `query_history_end` fills the rest from the live row). Its `tags`
/// are the event's, with the statement's `source` and `query_tag` over a client's ([`statement_tags`]). `who` is the
/// principal's name and kind for a query the platform submitted. `start` is the run's start when the live row had none
/// ([`run_start`]). A claim's tags are no tags of the platform's: they stand in `claimed_tags`, and no statement of the
/// platform's can have run it.
async fn history_row(
    tx: &mut CrossOrgTx,
    member: &Member,
    claim: Option<&Claim>,
    (event, who): (&QueryEvent, Option<&Value>),
    state: &str,
    emitted: Option<&str>,
    start: Option<&str>,
) -> Result<Value, sqlx::Error> {
    let q = &event.query;
    let mut tags = q.tags.clone();
    if claim.is_some() {
        tags.clear();
    } else if let Some((source, query_tag)) = statement_tags(tx, member, event).await? {
        tags.insert("source".to_owned(), source);
        if let Some(tag) = query_tag {
            tags.insert(QUERY_TAG.to_owned(), tag);
        }
    }
    let mut row = json!({
        "started_at": start,
        "ended_at": emitted,
        "member_id": member.member_id,
        "state": state,
        "seq": event_seq(event),
        "ended_by": "engine",
        "principal_id": q.principal,
        "actor_id": q.delegated_by,
        "trace_id": q.trace_id,
        "tags": tags,
    });
    if claim.is_some()
        && let Value::Object(row) = &mut row
    {
        row.insert("reported_by".to_owned(), json!(BY_COMPUTE));
        row.insert("claimed_tags".to_owned(), json!(q.tags));
    }
    if let (Value::Object(row), Some(Value::Object(who))) = (&mut row, who) {
        row.extend(who.clone());
    }
    let (usage, more) = match &event.body {
        Body::Finished {
            usage,
            error_class,
            statement_class,
            result_cache_hit,
            ..
        } => (
            usage,
            json!({
                "error_class": error_class,
                "statement_class": statement_class.as_ref().or(usage.statement_class.as_ref()),
                "result_cache_hit": *result_cache_hit || usage.result_cache_hit,
            }),
        ),
        Body::Cancelled { reason, usage } => (
            usage,
            json!({
                "cancel_reason": engine_reason(reason),
                "statement_class": usage.statement_class,
                "result_cache_hit": usage.result_cache_hit,
            }),
        ),
        _ => return Ok(scrub(row)),
    };
    if let (Value::Object(row), Value::Object(more), Value::Object(usage)) =
        (&mut row, more, usage_columns(usage))
    {
        row.extend(more);
        row.extend(usage);
    }
    Ok(scrub(row))
}

/// The reason of an engine's cancel. Only the platform says that a budget ended a statement, so an engine's own
/// `budget` is no reason here.
fn engine_reason<T: serde::Serialize>(reason: &T) -> Value {
    let reason = json!(reason);
    if reason == "budget" {
        Value::Null
    } else {
        reason
    }
}

fn usage_columns(u: &UsageRecord) -> Value {
    json!({
        "queued_ns": u.queued_ns,
        "wall_ns": u.wall_ns,
        "cpu_ns": u.cpu_ns,
        "peak_memory_bytes": u.peak_memory_bytes,
        "bytes_scanned": u.bytes_scanned,
        "rows_read": u.rows_read,
        "files_read": u.files_read,
        "bytes_written": u.bytes_written,
        "rows_written": u.rows_written,
        "files_written": u.files_written,
        "spill_bytes": u.spill_bytes,
        "spill_files": u.spill_files,
        "workload_class": u.workload_class,
        "resource_group": u.resource_group,
    })
}

async fn history_end(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
    row: &Value,
) -> Result<(), IngestError> {
    let found: bool = sqlx::query_scalar("SELECT query_history_end($1, $2, $3, $4, $5, $6)")
        .bind(member.org_id)
        .bind(member.workspace_id)
        .bind(&member.compute_id)
        .bind(&*scrub_str(&event.query.session_id))
        .bind(&*scrub_str(&event.query.query_id))
        .bind(row)
        .fetch_one(&mut **tx)
        .await?;
    if found {
        Ok(())
    } else {
        // The live row was written in this transaction under the same holder.
        Err(IngestError::Store(StoreError::Refused(
            "query_history_end found no live row in its own transaction".to_owned(),
        )))
    }
}

/// The `ended_at` of the newest history row of the event's query that the platform ended, at or before `before`
/// (`query_history_platform_end`), as text for the rewrite's `old_ended_at`.
async fn platform_end(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
    before: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT query_history_platform_end($1, $2, $3, $4, $5, $6::timestamptz)::text",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(&member.compute_id)
    .bind(&*scrub_str(&event.query.session_id))
    .bind(&*scrub_str(&event.query.query_id))
    .bind(before)
    .fetch_one(&mut **tx)
    .await
}

async fn rewrite(
    tx: &mut CrossOrgTx,
    member: &Member,
    event: &QueryEvent,
    old_ended_at: &str,
    row: &Value,
    prefer_new: bool,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT query_history_rewrite($1, $2, $3, $4, $5, $6::timestamptz, $7, $8)")
        .bind(member.org_id)
        .bind(member.workspace_id)
        .bind(&member.compute_id)
        .bind(&*scrub_str(&event.query.session_id))
        .bind(&*scrub_str(&event.query.query_id))
        .bind(old_ended_at)
        .bind(row)
        .bind(prefer_new)
        .fetch_one(&mut **tx)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(state: &str, seq: i64, seen: bool) -> Live {
        Live {
            state: state.to_owned(),
            seq,
            ended_at: (state == "ended").then(|| "t0".to_owned()),
            submitted_seen: seen,
            state_seq: 0,
            platform_ended: false,
            started: true,
            member: true,
            claimed: false,
        }
    }

    #[test]
    fn the_seq_and_ended_rules() {
        assert_eq!(decide(None, "queued", 1, true), Step::Insert);
        assert_eq!(
            decide(Some(&live("queued", 1, true)), "running", 2, false),
            Step::Update
        );
        assert_eq!(
            decide(Some(&live("running", 3, true)), "queued", 2, false),
            Step::Stale
        );
        // An ended row takes only a later end.
        assert_eq!(
            decide(Some(&live("ended", 3, true)), "running", 4, false),
            Step::Stale
        );
        assert_eq!(
            decide(Some(&live("ended", 3, true)), "ended", 4, false),
            Step::Replace {
                old_ended_at: "t0".to_owned()
            }
        );
        assert_eq!(
            decide(Some(&live("ended", 5, true)), "ended", 4, false),
            Step::Stale
        );
        // A late Submitted fills while unseen, and only then.
        assert_eq!(
            decide(Some(&live("ended", 5, false)), "queued", 1, true),
            Step::Fill {
                ended_at: Some("t0".to_owned())
            }
        );
        assert_eq!(
            decide(Some(&live("running", 5, false)), "queued", 1, true),
            Step::Fill { ended_at: None }
        );
        assert_eq!(
            decide(Some(&live("ended", 5, true)), "queued", 1, true),
            Step::Stale
        );
        // A late Started fills the start that the platform's end did not have, and only that.
        let platform_end = |started| Live {
            platform_ended: true,
            started,
            ..live("ended", 5, true)
        };
        assert_eq!(
            decide(Some(&platform_end(false)), "running", 2, false),
            Step::Start {
                ended_at: "t0".to_owned()
            }
        );
        assert_eq!(
            decide(Some(&platform_end(true)), "running", 2, false),
            Step::Stale
        );
        assert_eq!(
            decide(Some(&platform_end(false)), "queued", 2, false),
            Step::Stale
        );
        // After an engine's end without a start, the query never ran: nothing to fill.
        let engine_end = Live {
            started: false,
            ..live("ended", 5, true)
        };
        assert_eq!(decide(Some(&engine_end), "running", 2, false), Step::Stale);
    }

    #[test]
    fn end_states() -> Result<(), serde_json::Error> {
        let usage: UsageRecord = serde_json::from_value(json!({
            "record_id": {"session_id": "s", "query_id": "q", "worker_id": null, "seq": 1},
            "kind": "final", "principal": "p", "delegated_by": null, "session_id": "s", "compute_id": "c",
            "workload_class": null, "resource_group": null, "statement_class": null,
            "window_start_ms": 0, "window_end_ms": 0, "wall_ns": null, "queued_ns": null, "cpu_ns": null,
            "bytes_scanned": null, "rows_read": null, "files_read": null, "bytes_written": null,
            "rows_written": null, "files_written": null, "spill_bytes": null, "spill_files": null,
            "peak_memory_bytes": null
        }))?;
        let finished = |s: &str| Body::Finished {
            state: s.to_owned(),
            usage: usage.clone(),
            error_class: None,
            statement_class: None,
            result_cache_hit: false,
        };
        assert_eq!(history_state(&finished("succeeded")), Some("finished"));
        assert_eq!(history_state(&finished("finished")), Some("finished"));
        assert_eq!(history_state(&finished("failed")), Some("failed"));
        assert_eq!(history_state(&finished("denied")), Some("failed"));
        assert_eq!(history_state(&finished("odd")), None);
        assert_eq!(
            history_state(&Body::Cancelled {
                reason: None,
                usage
            }),
            Some("cancelled")
        );
        assert_eq!(history_state(&Body::Queued), None);
        Ok(())
    }
}

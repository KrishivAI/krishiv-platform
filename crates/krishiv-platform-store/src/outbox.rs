// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The outbox (API1-2; `api.md` sections 1 item 8 and 3).
//!
//! An event is [`append`]ed in the transaction that makes the change, **without a position**, so it exists if and
//! only if the change committed. The [`relay`] gives positions to committed rows, one holder at a time, in its own
//! transaction; readers ([`read_after`], the SSE stream, webhooks) see stamped rows only, so "after a position, in
//! order" never misses a row whose transaction committed after a later one's. A reader that may have fallen behind
//! the rows housekeeping removed ([`OutboxRemoval`]) gets [`Read::Reload`]: the removed prefix is install-wide, so a
//! reader of a quiet organization can be told to reload when only other organizations' rows went (safe, and the
//! reader never misses a row of its own).
//!
//! The database keeps the position the relay's: the application role may insert the content columns only and
//! change nothing, the cross-organization role may read every organization's rows and delete one organization's
//! under its settings (`position_apply` in the migration; the outbox `DELETE` grant).
//!
//! Positions are one sequence for the install; an organization's reader sees holes where other organizations'
//! events (and rolled-back stamps) were, and only "greater than" matters.

pub mod relay;

use std::fmt;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::queue::housekeeping::{BoxFuture, Step, Work};
use crate::{CrossOrgTx, StoreError, TenantTx};

/// The channel an append notifies, so the relay stamps at once rather than on its tick.
pub const APPENDED: &str = "krishiv_outbox_appended";

/// The channel the relay notifies after a stamp commits (payload: the last position given), so streams read at
/// once rather than on their tick.
pub const STAMPED: &str = "krishiv_outbox_stamped";

/// The least time a row is kept after it was written: the stream's promise.
pub const KEEP_AT_LEAST: SignedDuration = SignedDuration::from_hours(1);

/// The most time a row is kept for an endpoint that is behind (D 4 a, the retry window).
pub const KEEP_AT_MOST: SignedDuration = SignedDuration::from_hours(24);

/// An event to append: TA4.10's envelope without what the store gives (`org_id` from the transaction, `time`,
/// the position).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// The event's id, unique for ever; what a receiver drops a repeat by.
    pub id: Uuid,
    /// `<resource>.<change>`, lower case (`run.finished`, `workspace.state`).
    pub kind: String,
    /// The workspace, for a workspace's event; `None` for an organization's. In a workspace's transaction it is
    /// that workspace or `None` (which means that workspace).
    pub workspace_id: Option<Uuid>,
    /// The subject's resource type (`run`, `workspace`).
    pub subject_type: String,
    /// The subject's id.
    pub subject_id: Uuid,
    /// The subject's sequence number: one more than its last event's, taken while the change holds the subject's
    /// row (its `version`). A repeat for one subject is refused while the earlier row is kept.
    pub seq: i64,
    /// Who did it, as JSON text.
    pub actor: String,
    /// Ids and states, as JSON text; never content or a secret.
    pub data: String,
    /// The number of the type's layout.
    pub schema: i32,
}

/// A stamped event, as a reader gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Its position: the SSE `id`, and what a reader continues after.
    pub position: i64,
    /// The event's id.
    pub id: Uuid,
    /// `<resource>.<change>`.
    pub kind: String,
    /// When the change's transaction began (the database's time).
    pub time: Timestamp,
    /// The organization.
    pub org_id: Uuid,
    /// The workspace, for a workspace's event.
    pub workspace_id: Option<Uuid>,
    /// The subject's resource type.
    pub subject_type: String,
    /// The subject's id.
    pub subject_id: Uuid,
    /// The subject's sequence number.
    pub seq: i64,
    /// Who did it, JSON text.
    pub actor: String,
    /// Ids and states, JSON text.
    pub data: String,
    /// The type's layout number.
    pub schema: i32,
}

/// Which events of an organization a reader reads (one stream per root, `api.md` section 1 item 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The events of one workspace. In a workspace's transaction, only that workspace.
    Workspace(Uuid),
    /// The organization's own events (those with no workspace). Only in an organization's transaction.
    Organization,
}

/// What [`read_after`] answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The next events after the position, in position order; empty when there is none yet.
    Events(Vec<Event>),
    /// Rows after the position may have been removed, or the position is past every event of the organization (a
    /// forged `Last-Event-ID`, a tab older than a restore, or a deleted workspace whose rows the cascade took
    /// with the organization's newest position): the reader starts again from [`start_position`] and fetches what
    /// it shows again ("reload", TA4.9).
    Reload,
}

/// Appends an event in the change's transaction `tx`, and wakes the relay when `tx` commits.
///
/// # Errors
/// [`StoreError::Refused`] for a workspace other than `tx`'s; the database for a bad `kind`, `subject_type`, `seq`
/// or `schema` (check violation), a repeated `seq` or id (unique violation), or JSON text that does not parse.
pub async fn append(tx: &mut TenantTx, event: &NewEvent) -> Result<(), StoreError> {
    let done = sqlx::query!(
        "INSERT INTO outbox (org_id, id, workspace_id, type, subject_type, subject_id, seq, actor, data, schema) \
         SELECT s.org, $1, coalesce(s.ws, $2), $3, $4, $5, $6, $7::text::jsonb, $8::text::jsonb, $9 \
         FROM (SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid AS org, \
                      nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS ws) s \
         WHERE s.ws IS NULL OR $2::uuid IS NULL OR s.ws = $2",
        event.id,
        event.workspace_id,
        event.kind,
        event.subject_type,
        event.subject_id,
        event.seq,
        event.actor,
        event.data,
        event.schema,
    )
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() != 1 {
        return Err(StoreError::Refused(format!(
            "outbox: event {} names a workspace other than its transaction's",
            event.id
        )));
    }
    sqlx::query!("SELECT pg_notify($1, '') AS sent", APPENDED)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

/// Appends every one of `events` as [`append`] does, in one statement, and wakes the relay once.
///
/// # Errors
/// As [`append`]; one event that is refused refuses them all.
pub async fn append_all(tx: &mut TenantTx, events: &[NewEvent]) -> Result<(), StoreError> {
    fn column<T>(events: &[NewEvent], of: impl Fn(&NewEvent) -> T) -> Vec<T> {
        events.iter().map(of).collect()
    }
    if events.is_empty() {
        return Ok(());
    }
    let done = sqlx::query!(
        "INSERT INTO outbox (org_id, id, workspace_id, type, subject_type, subject_id, seq, actor, data, schema) \
         SELECT s.org, e.id, coalesce(s.ws, e.ws), e.type, e.subject_type, e.subject_id, e.seq, e.actor::jsonb, \
                e.data::jsonb, e.schema \
         FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[], $5::uuid[], $6::bigint[], $7::text[], \
                     $8::text[], $9::integer[]) \
                AS e (id, ws, type, subject_type, subject_id, seq, actor, data, schema), \
              (SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid AS org, \
                      nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS ws) s \
         WHERE s.ws IS NULL OR e.ws IS NULL OR s.ws = e.ws",
        &column(events, |e| e.id),
        &column(events, |e| e.workspace_id) as &[Option<Uuid>],
        &column(events, |e| e.kind.clone()),
        &column(events, |e| e.subject_type.clone()),
        &column(events, |e| e.subject_id),
        &column(events, |e| e.seq),
        &column(events, |e| e.actor.clone()),
        &column(events, |e| e.data.clone()),
        &column(events, |e| e.schema),
    )
    .execute(&mut **tx)
    .await?;
    if usize::try_from(done.rows_affected()).ok() != Some(events.len()) {
        return Err(StoreError::Refused(
            "outbox: an event names a workspace other than its transaction's".to_owned(),
        ));
    }
    sqlx::query!("SELECT pg_notify($1, '') AS sent", APPENDED)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

/// Appends an event as the cross-organization role, in the change's transaction `tx` with a holder set
/// (`krishiv.org_id` and `krishiv.workspace_id`): the row's organization **and** workspace are the holder's, never
/// an argument, so `event.workspace_id` is not read. The role may insert the content columns only (the outbox grant
/// of the AU-T2 migration). `query.state` is written this way, in the transaction that changes a `query_live` row's
/// state.
///
/// Unlike [`append`] it does not wake the relay: a writer that appends many events in one transaction calls
/// [`wake_relay`] once before it commits.
///
/// # Errors
/// [`StoreError::Refused`] when the organization or the workspace setting is unset; the database as [`append`].
pub async fn append_holder(tx: &mut CrossOrgTx, event: &NewEvent) -> Result<(), StoreError> {
    let done = sqlx::query!(
        "INSERT INTO outbox (org_id, id, workspace_id, type, subject_type, subject_id, seq, actor, data, schema) \
         SELECT s.org, $1, s.ws, $2, $3, $4, $5, $6::text::jsonb, $7::text::jsonb, $8 \
         FROM (SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid AS org, \
                      nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS ws) s \
         WHERE s.org IS NOT NULL AND s.ws IS NOT NULL",
        event.id,
        event.kind,
        event.subject_type,
        event.subject_id,
        event.seq,
        event.actor,
        event.data,
        event.schema,
    )
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() != 1 {
        return Err(StoreError::Refused(format!(
            "outbox: event {} has no holder (organization and workspace) set",
            event.id
        )));
    }
    Ok(())
}

/// Wakes the relay when `tx` commits: one `pg_notify` for every [`append_holder`] of the transaction (Postgres
/// would drop the repeats anyway, but each would be a round trip).
///
/// # Errors
/// The database.
pub async fn wake_relay(tx: &mut CrossOrgTx) -> Result<(), StoreError> {
    sqlx::query!("SELECT pg_notify($1, '') AS sent", APPENDED)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

/// The UUIDv5 namespace of [`query_subject_id`] (one place).
pub const QUERY_SUBJECT_NAMESPACE: Uuid =
    Uuid::from_u128(0x3e8c_5d46_41ff_4367_9018_749e_5301_527f);

/// `query.state`'s `subject_id`: the UUIDv5, under [`QUERY_SUBJECT_NAMESPACE`], of the four ids each preceded by its
/// UTF-8 byte length in decimal and `:` (`<len>:<workspace><len>:<compute><len>:<session><len>:<query>`), so the
/// name is one-to-one and ids holding `/` cannot collide. It cannot be opened: a receiver reads the ids from the
/// event's `data`.
#[must_use]
pub fn query_subject_id(workspace: Uuid, compute: &str, session: &str, query: &str) -> Uuid {
    use sha1::{Digest as _, Sha1};
    // UUIDv5 is SHA-1 by definition (RFC 9562 section 5.5): a name-based identifier, not a security hash; nothing
    // relies on it being hard to collide or to invert (the ids are in the event's data).
    // nosemgrep: rust.lang.security.insecure-hashes.insecure-hashes
    let mut hash = Sha1::new();
    hash.update(QUERY_SUBJECT_NAMESPACE.as_bytes());
    let workspace = workspace.hyphenated().to_string();
    for part in [workspace.as_str(), compute, session, query] {
        hash.update(part.len().to_string().as_bytes());
        hash.update(b":");
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_sha1_bytes(bytes).into_uuid()
}

/// Where a new stream of `tx`'s organization starts: after its newest stamped event, or after the removed prefix
/// when it has none left. A reader that starts here never gets [`Read::Reload`] for the rows before it.
///
/// # Errors
/// The database.
pub async fn start_position(tx: &mut TenantTx) -> Result<i64, StoreError> {
    let start = sqlx::query_scalar!(
        "SELECT GREATEST((SELECT max(position) FROM outbox \
                          WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid \
                            AND position IS NOT NULL), \
                         (SELECT removed_through FROM outbox_floor)) AS \"start!\""
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(start)
}

/// Up to `limit` events of `scope` after `after`, in position order, without the notices' (each is one person's:
/// [`crate::notices`]); [`Read::Reload`] when housekeeping may have
/// removed rows after `after`, or when `after` is past the organization's newest stamped event.
///
/// # Errors
/// [`StoreError::Refused`] for a `limit` outside 1 to 1,000, or a scope outside `tx`'s workspace (an
/// organization's scope in a workspace's transaction, or another workspace); the database.
pub async fn read_after(
    tx: &mut TenantTx,
    after: i64,
    scope: Scope,
    limit: i64,
) -> Result<Read, StoreError> {
    if !(1..=1000).contains(&limit) {
        return Err(StoreError::Refused(format!(
            "outbox: a read of {limit} rows (1 to 1,000)"
        )));
    }
    let own = sqlx::query_scalar!(
        "SELECT nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS ws"
    )
    .fetch_one(&mut **tx)
    .await?;
    if own.is_some_and(|w| scope != Scope::Workspace(w)) {
        return Err(StoreError::Refused(format!(
            "outbox: a read of {scope:?} in a transaction of another workspace"
        )));
    }
    // One query per scope, so each uses `(org_id, workspace_id, position)`.
    let rows = match scope {
        Scope::Workspace(ws) => sqlx::query_as!(
            Row,
            "SELECT position AS \"position!\", id, type AS kind, \
                    (extract(epoch FROM created_at) * 1000000)::bigint AS \"time_us!\", \
                    org_id, workspace_id, subject_type, subject_id, seq, actor::text AS \"actor!\", \
                    data::text AS \"data!\", schema \
             FROM outbox \
             WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid \
               AND workspace_id = $2 AND position > $1 AND subject_type <> 'notice' \
             ORDER BY position LIMIT $3",
            after,
            ws,
            limit,
        )
        .fetch_all(&mut **tx)
        .await?,
        Scope::Organization => sqlx::query_as!(
            Row,
            "SELECT position AS \"position!\", id, type AS kind, \
                    (extract(epoch FROM created_at) * 1000000)::bigint AS \"time_us!\", \
                    org_id, workspace_id, subject_type, subject_id, seq, actor::text AS \"actor!\", \
                    data::text AS \"data!\", schema \
             FROM outbox \
             WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid \
               AND workspace_id IS NULL AND position > $1 AND subject_type <> 'notice' \
             ORDER BY position LIMIT $2",
            after,
            limit,
        )
        .fetch_all(&mut **tx)
        .await?,
    };
    // The floor (and the newest position) are read after the rows: a removal that took rows this read missed
    // committed before the read, so its floor is seen here (read committed takes a new snapshot per statement).
    let floor = sqlx::query_scalar!("SELECT removed_through FROM outbox_floor")
        .fetch_one(&mut **tx)
        .await?;
    if after < floor {
        return Ok(Read::Reload);
    }
    // With a row returned, `after < row.position <= newest` holds already; only an empty read asks.
    if rows.is_empty() {
        let newest = sqlx::query_scalar!(
            "SELECT GREATEST((SELECT max(position) FROM outbox \
                              WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid \
                                AND position IS NOT NULL), \
                             (SELECT removed_through FROM outbox_floor)) AS \"newest!\""
        )
        .fetch_one(&mut **tx)
        .await?;
        if after > newest {
            return Ok(Read::Reload);
        }
    }
    let events = rows
        .into_iter()
        .map(Row::event)
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(Read::Events(events))
}

/// A stamped outbox row as a query reads it.
pub(crate) struct Row {
    pub(crate) position: i64,
    pub(crate) id: Uuid,
    pub(crate) kind: String,
    pub(crate) time_us: i64,
    pub(crate) org_id: Uuid,
    pub(crate) workspace_id: Option<Uuid>,
    pub(crate) subject_type: String,
    pub(crate) subject_id: Uuid,
    pub(crate) seq: i64,
    pub(crate) actor: String,
    pub(crate) data: String,
    pub(crate) schema: i32,
}

impl Row {
    pub(crate) fn event(self) -> Result<Event, StoreError> {
        Ok(Event {
            position: self.position,
            id: self.id,
            kind: self.kind,
            time: Timestamp::from_microsecond(self.time_us).map_err(|e| {
                StoreError::Refused(format!("outbox: event {} has no valid time: {e}", self.id))
            })?,
            org_id: self.org_id,
            workspace_id: self.workspace_id,
            subject_type: self.subject_type,
            subject_id: self.subject_id,
            seq: self.seq,
            actor: self.actor,
            data: self.data,
            schema: self.schema,
        })
    }
}

/// A subscriber that may hold rows back from removal: the webhooks of phase 2 (D 4 a), whose `active` endpoints
/// keep every row from the oldest position one of them has not delivered, up to [`KEEP_AT_MOST`].
pub trait Hold: Send + Sync {
    /// The oldest position still needed, read in the removal's transaction; `None` when nothing is held.
    fn oldest_needed<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>>;
}

/// Removes the outbox's old rows (D 4 a): a row goes when it was stamped more than [`KEEP_AT_LEAST`] ago and no
/// [`Hold`] needs it, or more than [`KEEP_AT_MOST`] ago. Age counts from the stamp (`positioned_at`), not the
/// insert, so a row stamped late is still readable for the stream's hour. Only a **prefix of positions** is
/// removed, so a reader at or above the floor missed none of its rows: the cut stops below the oldest row stamped
/// within the hour, and rows without a position are never removed (the relay stamps them when it runs again).
#[derive(Clone)]
pub struct OutboxRemoval {
    holds: Vec<Arc<dyn Hold>>,
    batch: i64,
}

impl fmt::Debug for OutboxRemoval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboxRemoval")
            .field("holds", &self.holds.len())
            .field("batch", &self.batch)
            .finish()
    }
}

impl Default for OutboxRemoval {
    fn default() -> Self {
        Self {
            holds: Vec::new(),
            batch: 10_000,
        }
    }
}

impl OutboxRemoval {
    /// With a subscriber that may hold rows back.
    #[must_use]
    pub fn holding(mut self, hold: Arc<dyn Hold>) -> Self {
        self.holds.push(hold);
        self
    }

    /// The highest position that may go now: below the oldest row stamped within [`KEEP_AT_LEAST`] and below
    /// the oldest position a [`Hold`] needs, but at least everything stamped more than [`KEEP_AT_MOST`] ago.
    async fn cut(
        &self,
        tx: &mut CrossOrgTx,
        now: Timestamp,
        floor: i64,
    ) -> Result<i64, StoreError> {
        let mut hold: Option<i64> = None;
        for h in &self.holds {
            if let Some(p) = h.oldest_needed(tx, now).await? {
                hold = Some(hold.map_or(p, |q| q.min(p)));
            }
        }
        let (Ok(least_us), Ok(most_us)) = (
            i64::try_from(KEEP_AT_LEAST.as_micros()),
            i64::try_from(KEEP_AT_MOST.as_micros()),
        ) else {
            return Err(StoreError::Refused("outbox: keep times overflow".into()));
        };
        let cut = sqlx::query_scalar!(
            "WITH top AS (SELECT max(position) AS p FROM outbox), \
                  young AS (SELECT min(position) AS p FROM outbox WHERE position IS NOT NULL \
                            AND positioned_at > to_timestamp(($1::bigint - $2::bigint) / 1000000.0)), \
                  day AS (SELECT min(position) AS p FROM outbox WHERE position IS NOT NULL \
                          AND positioned_at > to_timestamp(($1::bigint - $3::bigint) / 1000000.0)) \
             SELECT GREATEST(LEAST(coalesce(young.p - 1, top.p, $5), coalesce($4::bigint - 1, top.p, $5)), \
                             coalesce(day.p - 1, top.p, $5), $5) AS \"cut!\" \
             FROM top, young, day",
            now.as_microsecond(),
            least_us,
            most_us,
            hold,
            floor,
        )
        .fetch_one(&mut **tx)
        .await?;
        Ok(cut)
    }

    /// With at most `batch` rows removed per step (at least 1).
    #[must_use]
    pub fn batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }
}

/// A run's bounds: removed through `floor`, removing through `cut`.
struct Cut {
    floor: i64,
    cut: i64,
}

impl Work for OutboxRemoval {
    fn name(&self) -> &'static str {
        "store.outbox_aged"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(10)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // The floor row is locked first, so two removals (a lost claim and its successor) cannot interleave.
            let floor = sqlx::query!(
                "SELECT removed_through, removing_through FROM outbox_floor FOR UPDATE"
            )
            .fetch_one(&mut **tx)
            .await?;
            // A run computes its cut once and keeps it as the target of its later steps; a cut stays safe for
            // ever (stamps and their times never change, and later positions are above it), so a target left by
            // a lost claim is continued as it is.
            let target = if floor.removing_through > floor.removed_through {
                floor.removing_through
            } else {
                let cut = self.cut(tx, now, floor.removed_through).await?;
                if cut <= floor.removed_through {
                    return Ok(Step::Done);
                }
                sqlx::query!("UPDATE outbox_floor SET removing_through = $1", cut)
                    .execute(&mut **tx)
                    .await?;
                cut
            };
            let cut = Cut {
                floor: floor.removed_through,
                cut: target,
            };
            // One batch: up to the position of the batch's last row, or the whole cut.
            let upto = sqlx::query_scalar!(
                "SELECT position AS \"position!\" FROM outbox WHERE position > $1 AND position <= $2 \
                 ORDER BY position OFFSET $3::bigint - 1 LIMIT 1",
                cut.floor,
                cut.cut,
                self.batch,
            )
            .fetch_optional(&mut **tx)
            .await?
            .unwrap_or(cut.cut);
            // The removal runs per organization (design note item 3): with no holder set the cross-organization
            // role reads every organization and writes nothing, so each organization's rows of the batch go under
            // its own settings, through the table's `tenancy` policy. The settings are transaction-local and
            // cleared again before the floor moves.
            let orgs = sqlx::query_scalar!(
                "SELECT DISTINCT org_id AS \"org_id!\" FROM outbox WHERE position > $1 AND position <= $2",
                cut.floor,
                upto,
            )
            .fetch_all(&mut **tx)
            .await?;
            for org in orgs {
                sqlx::query!(
                    "SELECT set_config('krishiv.org_id', $1, true) AS org",
                    org.to_string(),
                )
                .fetch_one(&mut **tx)
                .await?;
                sqlx::query!(
                    "DELETE FROM outbox WHERE position > $1 AND position <= $2",
                    cut.floor,
                    upto,
                )
                .execute(&mut **tx)
                .await?;
            }
            sqlx::query!("SELECT set_config('krishiv.org_id', '', true) AS org")
                .fetch_one(&mut **tx)
                .await?;
            // The floor moves only over an empty range (design note item 3): an organization whose delete removed
            // nothing (a policy or grant that refuses it) fails the run, and the transaction rolls back, instead of
            // the floor passing rows that are still there and would never be removed.
            let left = sqlx::query_scalar!(
                "SELECT EXISTS (SELECT 1 FROM outbox WHERE position > $1 AND position <= $2) AS \"left!\"",
                cut.floor,
                upto,
            )
            .fetch_one(&mut **tx)
            .await?;
            if left {
                return Err(StoreError::Refused(format!(
                    "outbox removal: rows are left in ({}, {upto}] after the per-organization deletes",
                    cut.floor
                )));
            }
            sqlx::query!("UPDATE outbox_floor SET removed_through = $1", upto)
                .execute(&mut **tx)
                .await?;
            Ok(if upto < cut.cut {
                Step::More
            } else {
                Step::Done
            })
        })
    }
}

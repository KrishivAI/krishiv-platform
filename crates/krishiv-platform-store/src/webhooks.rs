// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Webhooks' rows (`api.md` section 8a): the hold that keeps the outbox's rows an endpoint has not been sent, and
//! what the sender reads and writes.
//!
//! The sender runs as the cross-organization role. Its reads see every organization, so **the filter by
//! organization, workspace and asked event type is [`pending`]'s query**, not a policy. Each write sets the
//! endpoint's workspace as the transaction's holder, so the row policy bounds it, and clears it again.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::outbox::{Event, Hold, Row};
use crate::queue::housekeeping::{BoxFuture, Step, Work};
use crate::{CrossOrgTx, StoreError};

/// How long a delivery's record is kept (`api.md` section 8a).
pub const KEEP_DELIVERIES: SignedDuration = SignedDuration::from_hours(7 * 24);

/// Keeps every outbox row after the oldest `position` of an `active` endpoint (D 4 a); the removal still takes a
/// row older than [`KEEP_AT_MOST`](crate::outbox::KEEP_AT_MOST). A `paused` or `failing` endpoint holds nothing.
///
/// Positions are one sequence for the install, so the sender moves `position` past the events it does not send:
/// an endpoint left behind would hold other workspaces' rows too, for up to the day.
#[derive(Debug, Clone, Copy, Default)]
pub struct EndpointHold;

impl Hold for EndpointHold {
    fn oldest_needed<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>> {
        Box::pin(async move {
            let oldest = sqlx::query_scalar!(
                "SELECT min(position) + 1 AS oldest FROM webhook_endpoints WHERE state = 'active'"
            )
            .fetch_one(&mut **tx)
            .await?;
            Ok(oldest)
        })
    }
}

/// An `active` endpoint, as the sender needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The endpoint.
    pub id: Uuid,
    /// The address to send to.
    pub url: String,
    /// The event types it asked for.
    pub event_types: Vec<String>,
    /// The sealed signing secret; `None` in a row that no create of this release made.
    pub signing_sealed: Option<Vec<u8>>,
    /// The generation the sealed bytes are bound to.
    pub signing_generation: Option<i64>,
    /// The sealed secret before it, while a rotation lasts.
    pub previous_sealed: Option<Vec<u8>>,
    /// The generation of the previous one.
    pub previous_generation: Option<i64>,
    /// The last outbox position sent or passed over.
    pub position: i64,
    /// Whose view decides what is sent (D 4 b).
    pub owner_id: Uuid,
    /// The row's version; each change of the endpoint raises it.
    pub version: i64,
}

/// What an endpoint has not been sent yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// Its workspace's events of the asked types after its position, oldest first.
    pub events: Vec<Event>,
    /// The position every asked event has been read through: with [`Pending::events`] all sent or passed over,
    /// the endpoint moves here.
    pub through: i64,
    /// Rows after the endpoint's position have been removed, so events may be missing.
    pub skipped: bool,
}

/// The failed attempts to send one event to one endpoint since its last `2xx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// How many there are.
    pub failures: u32,
    /// How long ago the last was recorded, by the database's clock.
    pub since_last: Duration,
}

/// An `active` endpoint as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    /// The endpoint.
    pub endpoint: Endpoint,
    /// How long ago the first failed attempt since the last `2xx` was recorded, by the database's clock: the
    /// retry window starts there. `None` after a `2xx`, and before the first failure.
    pub failing_for: Option<Duration>,
}

/// One attempt to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    /// The event.
    pub event_id: Uuid,
    /// The event's position in the outbox.
    pub position: i64,
    /// The receiver's status; `None` when it gave none.
    pub status: Option<u16>,
    /// How long it took.
    pub duration_ms: i64,
}

/// What [`record`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    /// The attempt's number, from 1.
    pub number: u32,
    /// What it means for the endpoint.
    pub outcome: Outcome,
}

/// What an attempt did to its endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The receiver took the event, and the endpoint's position is now there.
    Moved,
    /// The attempt failed, and the event is to be tried again within the retry window.
    Waiting,
    /// The position stays and no retry begins: the endpoint is no longer `active`, was changed since the sender read
    /// it, or is past the event already, because another sender delivered it.
    Unchanged,
}

/// Why the sender stops an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    /// The retry window of an event ran out.
    Failing,
    /// Its owner was deactivated or left the workspace.
    OwnerGone,
}

/// Every `active` endpoint of the install.
///
/// # Errors
/// The database.
pub async fn active_endpoints(tx: &mut CrossOrgTx) -> Result<Vec<Endpoint>, StoreError> {
    let endpoints = sqlx::query_as!(
        Endpoint,
        "SELECT org_id, workspace_id, id, url, event_types, signing_sealed, signing_generation, \
                CASE WHEN previous_valid_until > statement_timestamp() THEN previous_sealed END \
                    AS previous_sealed, \
                CASE WHEN previous_valid_until > statement_timestamp() THEN previous_generation END \
                    AS previous_generation, \
                position, owner_id, version \
         FROM webhook_endpoints WHERE state = 'active' ORDER BY position"
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(endpoints)
}

/// `endpoint` as it is now; `None` when it is no longer `active`.
///
/// # Errors
/// The database.
pub async fn current(
    tx: &mut CrossOrgTx,
    endpoint: &Endpoint,
) -> Result<Option<Current>, StoreError> {
    let row = sqlx::query!(
        "SELECT url, event_types, signing_sealed, signing_generation, \
                CASE WHEN previous_valid_until > statement_timestamp() THEN previous_sealed END \
                    AS previous_sealed, \
                CASE WHEN previous_valid_until > statement_timestamp() THEN previous_generation END \
                    AS previous_generation, \
                position, owner_id, version, \
                (extract(epoch FROM statement_timestamp() - failing_since) * 1000000)::bigint AS failing_us \
         FROM webhook_endpoints \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'active'",
        endpoint.org_id,
        endpoint.workspace_id,
        endpoint.id,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| Current {
        endpoint: Endpoint {
            url: r.url,
            event_types: r.event_types,
            signing_sealed: r.signing_sealed,
            signing_generation: r.signing_generation,
            previous_sealed: r.previous_sealed,
            previous_generation: r.previous_generation,
            position: r.position,
            owner_id: r.owner_id,
            version: r.version,
            ..endpoint.clone()
        },
        failing_for: r.failing_us.map(age),
    }))
}

/// The time since a stamp; one made after the statement began counts as just made.
fn age(us: i64) -> Duration {
    Duration::from_micros(u64::try_from(us).unwrap_or(0))
}

/// Up to `limit` events `endpoint` has not been sent.
///
/// An event's `created_at` is when its change began. A change that began before the endpoint was created and ended
/// after it has a later position, and is not sent: the endpoint is for what happens after its creation.
///
/// # Errors
/// The database.
pub async fn pending(
    tx: &mut CrossOrgTx,
    endpoint: &Endpoint,
    limit: u32,
) -> Result<Pending, StoreError> {
    // The newest position first: rows are stamped in the order they commit, so every row at or below it is
    // there for the next statement.
    let newest =
        sqlx::query_scalar!("SELECT coalesce(max(position), 0) AS \"newest!\" FROM outbox")
            .fetch_one(&mut **tx)
            .await?;
    // One person's setup steps are never sent out, whatever an endpoint asks for.
    let kinds: Vec<String> = endpoint
        .event_types
        .iter()
        .filter(|kind| *kind != crate::onboarding::CHANGED)
        .cloned()
        .collect();
    let rows = sqlx::query_as!(
        Row,
        "SELECT position AS \"position!\", id, type AS kind, \
                (extract(epoch FROM created_at) * 1000000)::bigint AS \"time_us!\", \
                org_id, workspace_id, subject_type, subject_id, seq, actor::text AS \"actor!\", \
                data::text AS \"data!\", schema \
         FROM outbox \
         WHERE org_id = $1 AND workspace_id = $2 AND type = ANY ($3) AND position > $4 AND position <= $5 \
           AND subject_type <> 'notice' \
           AND created_at >= (SELECT e.created_at FROM webhook_endpoints e \
                              WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.id = $7) \
         ORDER BY position LIMIT $6",
        endpoint.org_id,
        endpoint.workspace_id,
        &kinds,
        endpoint.position,
        newest,
        i64::from(limit),
        endpoint.id,
    )
    .fetch_all(&mut **tx)
    .await?;
    // Read after the rows, so a removal that took some of them is seen.
    let floor = sqlx::query_scalar!("SELECT removed_through FROM outbox_floor")
        .fetch_one(&mut **tx)
        .await?;
    let full = rows.len() == usize::try_from(limit).unwrap_or(usize::MAX);
    let through = match rows.last() {
        Some(last) if full => last.position,
        _ => newest.max(endpoint.position),
    };
    Ok(Pending {
        events: rows.into_iter().map(Row::event).collect::<Result<_, _>>()?,
        through,
        skipped: endpoint.position < floor,
    })
}

/// The failed attempts recorded for `event_id` to `endpoint` since its last `2xx`; `None` when there are none. An
/// event that was delivered is still due when the endpoint was changed during the delivery.
///
/// # Errors
/// The database; [`StoreError::Refused`] for a stored number or time that does not fit.
pub async fn progress(
    tx: &mut CrossOrgTx,
    endpoint: &Endpoint,
    event_id: Uuid,
) -> Result<Option<Progress>, StoreError> {
    let (failures, last): (i64, Option<i64>) = sqlx::query_as(
        "SELECT count(*), \
                (extract(epoch FROM statement_timestamp() - max(at)) * 1000000)::bigint \
         FROM webhook_deliveries \
         WHERE org_id = $1 AND workspace_id = $2 AND endpoint_id = $3 AND event_id = $4 \
           AND attempt > (SELECT coalesce(max(attempt), 0) FROM webhook_deliveries \
                          WHERE org_id = $1 AND workspace_id = $2 AND endpoint_id = $3 AND event_id = $4 \
                            AND status BETWEEN 200 AND 299)",
    )
    .bind(endpoint.org_id)
    .bind(endpoint.workspace_id)
    .bind(endpoint.id)
    .bind(event_id)
    .fetch_one(&mut **tx)
    .await?;
    let Some(last) = last else {
        return Ok(None);
    };
    Ok(Some(Progress {
        failures: u32::try_from(failures)
            .map_err(|_| StoreError::Refused("webhooks: too many attempts".into()))?,
        since_last: age(last),
    }))
}

/// Sets the transaction's holder; two empty strings clear it.
async fn hold(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, \
         set_config('krishiv.workspace_id', $2, true) AS workspace",
        org,
        workspace,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

/// Records one attempt under the event's next number. A `2xx` moves the endpoint's position to the event and ends
/// its retry window; anything else starts the window, unless it runs already.
///
/// The number is given here, with the endpoint's row locked, and not by the sender: a sender that lost its lock can
/// end a delivery that another sender makes too. Both are recorded then. The position moves in the same transaction,
/// so it alone tells whether the event was delivered to the endpoint as it is now: a `2xx` of an endpoint that was
/// changed meanwhile, which can have another address, does not move it, and only ends the retry window. A failure of
/// such an endpoint leaves the window as it is.
///
/// # Errors
/// The database; [`StoreError::Refused`] for a stored number that does not fit.
pub async fn record(
    tx: &mut CrossOrgTx,
    endpoint: &Endpoint,
    attempt: &Attempt,
) -> Result<Recorded, StoreError> {
    hold(
        tx,
        &endpoint.org_id.to_string(),
        &endpoint.workspace_id.to_string(),
    )
    .await?;
    sqlx::query("SELECT id FROM webhook_endpoints WHERE id = $1 FOR UPDATE")
        .bind(endpoint.id)
        .execute(&mut **tx)
        .await?;
    // A statement of its own, so that it sees what was recorded while this one waited for the row.
    let number: i32 = sqlx::query_scalar(
        "INSERT INTO webhook_deliveries \
             (org_id, workspace_id, endpoint_id, event_id, attempt, status, duration_ms) \
         SELECT $1, $2, $3, $4, coalesce(max(attempt), 0) + 1, $5, $6 \
         FROM webhook_deliveries \
         WHERE org_id = $1 AND workspace_id = $2 AND endpoint_id = $3 AND event_id = $4 \
         RETURNING attempt",
    )
    .bind(endpoint.org_id)
    .bind(endpoint.workspace_id)
    .bind(endpoint.id)
    .bind(attempt.event_id)
    .bind(attempt.status.map(i32::from))
    .bind(attempt.duration_ms)
    .fetch_one(&mut **tx)
    .await?;
    let accepted = attempt.status.is_some_and(|s| (200..300).contains(&s));
    // Whether the endpoint is the one that was sent to; no row when it is stopped or past the event.
    let same: Option<bool> = sqlx::query_scalar(
        "UPDATE webhook_endpoints SET \
             position = CASE WHEN $4 AND version = $3 THEN $2 ELSE position END, \
             failing_since = CASE WHEN $4 THEN NULL \
                                  WHEN version = $3 THEN coalesce(failing_since, statement_timestamp()) \
                                  ELSE failing_since END \
         WHERE id = $1 AND state = 'active' AND position < $2 \
         RETURNING version = $3",
    )
    .bind(endpoint.id)
    .bind(attempt.position)
    .bind(endpoint.version)
    .bind(accepted)
    .fetch_optional(&mut **tx)
    .await?;
    let outcome = match (same == Some(true), accepted) {
        (false, _) => Outcome::Unchanged,
        (true, true) => Outcome::Moved,
        (true, false) => Outcome::Waiting,
    };
    hold(tx, "", "").await?;
    Ok(Recorded {
        number: u32::try_from(number)
            .map_err(|_| StoreError::Refused("webhooks: a negative attempt number".into()))?,
        outcome,
    })
}

/// Moves an `active` endpoint's position forward to `position`; `false` when it is no longer `active`, is already
/// there, or was changed since `endpoint` was read. What was passed over then was judged by its old event types.
///
/// # Errors
/// The database.
pub async fn advance(
    tx: &mut CrossOrgTx,
    endpoint: &Endpoint,
    position: i64,
) -> Result<bool, StoreError> {
    hold(
        tx,
        &endpoint.org_id.to_string(),
        &endpoint.workspace_id.to_string(),
    )
    .await?;
    let done = sqlx::query!(
        "UPDATE webhook_endpoints SET position = $2 \
         WHERE id = $1 AND state = 'active' AND position < $2 AND version = $3",
        endpoint.id,
        position,
        endpoint.version,
    )
    .execute(&mut **tx)
    .await?;
    hold(tx, "", "").await?;
    Ok(done.rows_affected() == 1)
}

/// Stops an `active` endpoint: `failing`, or `paused` with the reason `owner_gone`. `false` when it was no longer
/// `active`, so its admins are told once, and when it was changed or its position moved since `endpoint` was read:
/// what was judged then no longer holds. For [`Halt::Failing`] the endpoint must also have been failing for `window` by
/// now: a `2xx` that another sender recorded meanwhile ends the retry window without moving the position.
///
/// # Errors
/// The database.
pub async fn halt(
    tx: &mut CrossOrgTx,
    endpoint: &Endpoint,
    why: Halt,
    window: Duration,
) -> Result<bool, StoreError> {
    let (state, reason) = match why {
        Halt::Failing => ("failing", "retries_exhausted"),
        Halt::OwnerGone => ("paused", "owner_gone"),
    };
    hold(
        tx,
        &endpoint.org_id.to_string(),
        &endpoint.workspace_id.to_string(),
    )
    .await?;
    let done = sqlx::query(
        "UPDATE webhook_endpoints SET state = $2, state_reason = $3, version = version + 1, \
             failing_since = NULL, updated_at = statement_timestamp() \
         WHERE id = $1 AND state = 'active' AND version = $4 AND position = $5 \
           AND (NOT $6 OR failing_since <= statement_timestamp() - $7 * interval '1 microsecond')",
    )
    .bind(endpoint.id)
    .bind(state)
    .bind(reason)
    .bind(endpoint.version)
    .bind(endpoint.position)
    .bind(why == Halt::Failing)
    .bind(i64::try_from(window.as_micros()).unwrap_or(i64::MAX))
    .execute(&mut **tx)
    .await?;
    hold(tx, "", "").await?;
    Ok(done.rows_affected() == 1)
}

/// Removes the delivery records older than [`KEEP_DELIVERIES`], a workspace at a time under its settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct DeliveriesRemoval;

impl Work for DeliveriesRemoval {
    fn name(&self) -> &'static str {
        "store.webhook_deliveries_aged"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let before = now
                .as_microsecond()
                .saturating_sub(i64::try_from(KEEP_DELIVERIES.as_micros()).unwrap_or(i64::MAX));
            let workspaces = sqlx::query!(
                "SELECT DISTINCT org_id, workspace_id FROM webhook_deliveries \
                 WHERE at < to_timestamp($1::bigint / 1000000.0)",
                before,
            )
            .fetch_all(&mut **tx)
            .await?;
            for w in &workspaces {
                hold(tx, &w.org_id.to_string(), &w.workspace_id.to_string()).await?;
                sqlx::query!(
                    "DELETE FROM webhook_deliveries WHERE at < to_timestamp($1::bigint / 1000000.0)",
                    before,
                )
                .execute(&mut **tx)
                .await?;
            }
            hold(tx, "", "").await?;
            Ok(Step::Done)
        })
    }
}

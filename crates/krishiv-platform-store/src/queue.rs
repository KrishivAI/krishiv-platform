// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The queue module (TN1-4): leases over Postgres, one per claim.
//!
//! A row of `queue_tasks` is one piece of work a loop runs on a timer. [`claim`] takes a due row whose lease is
//! free or lapsed (`FOR UPDATE SKIP LOCKED`), sets its holder and raises its epoch: the pair is the [`Fence`].
//! A lease alone is not exclusive, because a paused holder wakes after its lease ended; so **every write of the
//! work is made in a transaction that [`fence`] opened**, which locks the row and checks the pair inside it. A
//! holder whose lease was taken over gets [`Fenced::Lost`] and writes nothing; one paused inside its fenced
//! transaction holds the row lock, so nobody else claims until the server ends that transaction (its idle limit
//! is set to the lease length, because a paused process cannot run a timer of its own).
//!
//! Workers wake on `LISTEN` ([`CHANNEL`], [`wake`]) and on a timer; the timer is the guarantee, because a
//! notification sent while nobody listens is lost. [`housekeeping`] is the one loop other areas register work in.
//! Times of decisions come from the store's [`Clock`](crate::clock::Clock) and cross as microseconds; what a clock
//! that was ahead left behind is put right by [`claim`].

pub mod housekeeping;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::{CrossOrgTx, StoreError};

/// The notification channel that wakes the queue's workers early.
pub const CHANNEL: &str = "krishiv_queue";

/// How far two workers' clocks may differ. [`claim`] takes a due time or a lease further ahead than a right clock
/// could have written, plus this, for the mark of a clock that was wrong.
pub const CLOCK_SLACK: SignedDuration = SignedDuration::from_mins(5);

/// A holder and the epoch of its claim: every write of the claimed work checks both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    /// The claiming worker (one id per process run).
    pub holder: Uuid,
    /// The row's epoch after the claim; a take-over raises it.
    pub epoch: i64,
}

/// A claimed row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    /// The work's name.
    pub name: String,
    /// The fence of this claim.
    pub fence: Fence,
}

/// Whether a fenced transaction still holds its claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fenced {
    /// The row is locked by this transaction and the claim is still this holder's; its lease was renewed.
    Held,
    /// Another holder took the row over (or the work was released): write nothing, roll back.
    Lost,
}

fn micros(duration: SignedDuration) -> Result<i64, StoreError> {
    i64::try_from(duration.as_micros())
        .ok()
        .filter(|us| *us > 0)
        .ok_or_else(|| {
            StoreError::Refused(format!(
                "queue: duration {duration} is not a positive length"
            ))
        })
}

fn check_name(name: &str) -> Result<(), StoreError> {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
    if first_ok && rest_ok && name.len() <= 63 {
        Ok(())
    } else {
        Err(StoreError::Refused(format!(
            "queue: name `{name}` is not [a-z][a-z0-9_.]{{0,62}}"
        )))
    }
}

/// Makes the work's row if it is missing, due at `now`; an existing row keeps its due time and lease and takes
/// the new period.
///
/// # Errors
/// A name that is not `[a-z][a-z0-9_.]{0,62}`, a period that is not positive, or the database.
pub async fn register(
    tx: &mut CrossOrgTx,
    name: &str,
    period: SignedDuration,
    now: Timestamp,
) -> Result<(), StoreError> {
    check_name(name)?;
    let period_us = micros(period)?;
    sqlx::query!(
        "INSERT INTO queue_tasks (name, period_us, due_at) \
         VALUES ($1, $2, to_timestamp($3::bigint / 1000000.0)) \
         ON CONFLICT (name) DO UPDATE SET period_us = EXCLUDED.period_us",
        name,
        period_us,
        now.as_microsecond(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Claims one due row of `names` whose lease is free or lapsed at `now`, for `lease`; the oldest due first.
/// `None` when nothing of `names` is due or every due row is held. Commit `tx` before running the work.
///
/// Both times were written from a worker's own clock, so one that was ahead may have left them far in the future,
/// where the work would never run. A right clock writes a due time at most one period ahead and a lease at most
/// `lease` ahead (give every worker the same one); a time more than [`CLOCK_SLACK`] past that counts as due, or
/// as lapsed. A holder that lost its claim so writes nothing ([`fence`]).
///
/// # Errors
/// A lease that is not positive, or the database.
pub async fn claim(
    tx: &mut CrossOrgTx,
    names: &[String],
    holder: Uuid,
    now: Timestamp,
    lease: SignedDuration,
) -> Result<Option<Claim>, StoreError> {
    let lease_us = micros(lease)?;
    let slack_us = micros(CLOCK_SLACK)?;
    let now_us = now.as_microsecond();
    // `ahead` is what the row held before this claim: taken only because it was further ahead than a right clock
    // writes.
    let row = sqlx::query!(
        "WITH pick AS (SELECT name, \
                 (due_at > to_timestamp(($2::bigint + period_us + $5::bigint) / 1000000.0) \
                   OR coalesce(lease_expires_at > to_timestamp(($2::bigint + $3::bigint + $5::bigint) / 1000000.0), \
                     false)) AS ahead \
             FROM queue_tasks \
             WHERE name = ANY($4::text[]) \
               AND (due_at <= to_timestamp($2::bigint / 1000000.0) \
                 OR due_at > to_timestamp(($2::bigint + period_us + $5::bigint) / 1000000.0)) \
               AND (lease_expires_at IS NULL OR lease_expires_at <= to_timestamp($2::bigint / 1000000.0) \
                 OR lease_expires_at > to_timestamp(($2::bigint + $3::bigint + $5::bigint) / 1000000.0)) \
             ORDER BY due_at, name LIMIT 1 FOR UPDATE SKIP LOCKED) \
         UPDATE queue_tasks t SET holder = $1, epoch = t.epoch + 1, \
             lease_expires_at = to_timestamp(($2::bigint + $3::bigint) / 1000000.0) \
         FROM pick WHERE t.name = pick.name \
         RETURNING t.name, t.epoch, pick.ahead AS \"ahead!\"",
        holder,
        now_us,
        lease_us,
        names,
        slack_us,
    )
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(row) = row.as_ref().filter(|r| r.ahead) {
        tracing::warn!(
            task = %row.name,
            "claimed a task whose due time or lease was too far ahead: a worker's clock is or was wrong"
        );
    }
    Ok(row.map(|r| Claim {
        name: r.name,
        fence: Fence {
            holder,
            epoch: r.epoch,
        },
    }))
}

/// Fences `tx` for `claim`: sets the transaction's idle limit to `lease`, locks the row and checks the holder and
/// the epoch inside the lock, and renews the lease to `now + lease`. Make the work's writes in `tx` only after
/// [`Fenced::Held`]; on [`Fenced::Lost`] roll it back.
///
/// # Errors
/// A lease that is not positive, or the database.
pub async fn fence(
    tx: &mut CrossOrgTx,
    claim: &Claim,
    now: Timestamp,
    lease: SignedDuration,
) -> Result<Fenced, StoreError> {
    let lease_us = micros(lease)?;
    let idle_ms = (lease_us / 1000).max(1).to_string();
    sqlx::query!(
        "SELECT set_config('idle_in_transaction_session_timeout', $1, true) AS idle",
        idle_ms,
    )
    .fetch_one(&mut **tx)
    .await?;
    let held = sqlx::query!(
        "UPDATE queue_tasks SET lease_expires_at = to_timestamp(($4::bigint + $5::bigint) / 1000000.0) \
         WHERE name = $1 AND holder = $2 AND epoch = $3 \
         RETURNING epoch",
        claim.name,
        claim.fence.holder,
        claim.fence.epoch,
        now.as_microsecond(),
        lease_us,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(if held.is_some() {
        Fenced::Held
    } else {
        Fenced::Lost
    })
}

/// Ends the claim in a transaction [`fence`] answered [`Fenced::Held`]: frees the lease and makes the work due
/// again one period after `now`. `false` when the claim was no longer this holder's (nothing changed).
///
/// # Errors
/// The database.
pub async fn finish(
    tx: &mut CrossOrgTx,
    claim: &Claim,
    now: Timestamp,
) -> Result<bool, StoreError> {
    release(tx, claim, now, None).await
}

/// Frees the lease without a finished run (the work failed): the work is due again one period after `now`, or
/// after `retry` when that is shorter. `false` when the claim was no longer this holder's.
///
/// # Errors
/// A retry that is not positive, or the database.
pub async fn give_up(
    tx: &mut CrossOrgTx,
    claim: &Claim,
    now: Timestamp,
    retry: SignedDuration,
) -> Result<bool, StoreError> {
    release(tx, claim, now, Some(micros(retry)?)).await
}

async fn release(
    tx: &mut CrossOrgTx,
    claim: &Claim,
    now: Timestamp,
    retry_us: Option<i64>,
) -> Result<bool, StoreError> {
    let finished = retry_us.is_none();
    let done = sqlx::query!(
        "UPDATE queue_tasks SET holder = NULL, lease_expires_at = NULL, \
             due_at = to_timestamp(($4::bigint + LEAST(period_us, COALESCE($5::bigint, period_us))) / 1000000.0), \
             finished_at = CASE WHEN $6::boolean THEN now() ELSE finished_at END \
         WHERE name = $1 AND holder = $2 AND epoch = $3",
        claim.name,
        claim.fence.holder,
        claim.fence.epoch,
        now.as_microsecond(),
        retry_us,
        finished,
    )
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Wakes the queue's listening workers now (a notification, delivered when `tx` commits). Only a hint: a worker
/// that was not listening finds the work on its timer.
///
/// # Errors
/// The database.
pub async fn wake(tx: &mut CrossOrgTx, name: &str) -> Result<(), StoreError> {
    sqlx::query!("SELECT pg_notify($1, $2) AS sent", CHANNEL, name)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}

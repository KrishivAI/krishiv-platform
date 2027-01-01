// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the scheduler's loops share: the attempt key, lease timings, the retry
//! backoff, what a lost attempt costs, a new run's root attempts, a transaction's holder, and the timeline event.
//!
//! The Trigger loop's pass is `crate::trigger`, Dispatch's is `crate::dispatch`, the Reaper's is `crate::reaper`, an
//! executor's writes are `crate::executor`. Dispatch, Executor and Reaper run over leases with a fencing epoch on every
//! attempt row (`jobs_core`'s `lease_owner`, `lease_epoch`).

use std::ops::DerefMut;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{PlatformId, RunId};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row as _};
use uuid::Uuid;

use crate::definition::JobDefinition;
use crate::model::AttemptState;

/// Whether the ended attempt of the alias `$a` may still have work that runs: an engine session or a sandbox that is not
/// recorded as over. A SQL literal, for `concat!`.
macro_rules! work_open {
    ($a:literal) => {
        concat!(
            "(",
            $a,
            ".session_closed_at IS NULL AND (",
            $a,
            ".engine_session_id IS NOT NULL OR (",
            $a,
            ".task_kind IN ('python', 'container') AND ",
            $a,
            ".executor_ref IS NOT NULL)))"
        )
    };
}
pub(crate) use work_open;

/// A lease's length: an attempt whose holder did not renew within it is the Reaper's.
pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
/// How often a holder renews (one conditional `UPDATE` per running attempt).
pub const RENEW_EVERY: SignedDuration = SignedDuration::from_secs(10);
/// Most `lost` attempts of one task in one run before the task fails.
pub const MAX_LOST: u32 = 3;
/// The longest retry wait, whatever the backoff doubles to.
pub const MAX_BACKOFF: SignedDuration = SignedDuration::from_secs(900);

/// The key of one attempt, which every executor's own work row carries under a unique index.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct AttemptKey {
    /// The run.
    pub run_id: Uuid,
    /// The task's key in the run's job version.
    pub task_key: String,
    /// The repair pass (0 before any repair).
    pub repair_pass: u32,
    /// The attempt in this pass, from 1.
    pub attempt: u32,
}

/// The lease that a copy of the control plane holds on an attempt. Work of another module checks it with every write,
/// so a copy that was replaced changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptLease {
    /// The attempt.
    pub attempt: AttemptKey,
    /// The epoch, which every takeover raises.
    pub epoch: i64,
}

/// The attempt key of a row that has its four columns.
pub(crate) fn attempt_key(row: &sqlx::postgres::PgRow) -> Result<AttemptKey, sqlx::Error> {
    let number = |column: &str| -> Result<u32, sqlx::Error> {
        u32::try_from(row.try_get::<i32, _>(column)?).map_err(|e| sqlx::Error::Decode(e.into()))
    };
    Ok(AttemptKey {
        run_id: row.try_get("run_id")?,
        task_key: row.try_get("task_key")?,
        repair_pass: number("repair_pass")?,
        attempt: number("attempt")?,
    })
}

/// The states of a run that is not over, as an SQL list.
pub(crate) const ACTIVE: &str = "('queued', 'waiting', 'running', 'cancelling')";

/// The organization and workspace a loop's write is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Holder {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
}

impl Holder {
    /// A transaction of the cross-organization role that reads and writes this holder's rows only.
    pub(crate) async fn begin(&self, store: &Store) -> Result<CrossOrgTx, StoreError> {
        let mut tx = store.cross_organization().await?;
        sqlx::query(
            "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
        )
        .bind(self.org_id.to_string())
        .bind(self.workspace_id.to_string())
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }
}

/// A transaction that writes one holder's rows: a tenant transaction of it, or the cross-organization role's with the
/// holder set ([`Holder::begin`]).
pub(crate) trait HeldTx: DerefMut<Target = PgConnection> + Send {
    /// Appends an outbox event for the holder.
    fn append(&mut self, event: &NewEvent) -> impl Future<Output = Result<(), StoreError>> + Send;
}

impl HeldTx for TenantTx {
    async fn append(&mut self, event: &NewEvent) -> Result<(), StoreError> {
        outbox::append(self, event).await
    }
}

impl HeldTx for CrossOrgTx {
    async fn append(&mut self, event: &NewEvent) -> Result<(), StoreError> {
        outbox::append_holder(self, event).await?;
        outbox::wake_relay(self).await
    }
}

/// Who made a change of a run, as its outbox event names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Actor {
    /// A loop: `jobs.trigger`, `jobs.dispatch`, `jobs.executor`, `jobs.reaper`, `jobs.sweeper`.
    Loop(&'static str),
    /// The principal of a request.
    Principal(Uuid),
}

impl Actor {
    fn json(self) -> Value {
        match self {
            Self::Loop(name) => json!({ "system": name }),
            Self::Principal(id) => json!({ "principal": id.to_string() }),
        }
    }
}

/// One row of a run's timeline and its outbox event, under one `seq`, written by `actor`. The caller inserted the run in this transaction or holds its lock, so the number neither repeats
/// nor crosses.
pub(crate) async fn event<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: Uuid,
    kind: &'static str,
    detail: Value,
) -> Result<(), StoreError> {
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO job_run_events (org_id, workspace_id, run_id, seq, kind, detail) \
         SELECT $1, $2, $3, coalesce(max(seq), 0) + 1, $4, $5 FROM job_run_events \
         WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 \
         RETURNING seq",
    )
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .bind(run)
    .bind(kind)
    .bind(&detail)
    .fetch_one(&mut **tx)
    .await?;
    let mut data = detail;
    data["run_id"] = json!(RunId::from_uuid(run).to_string());
    tx.append(&NewEvent {
        id: Uuid::now_v7(),
        kind: kind.to_owned(),
        workspace_id: Some(holder.workspace_id),
        subject_type: "run".to_owned(),
        subject_id: run,
        seq,
        actor: actor.json().to_string(),
        data: data.to_string(),
        schema: 1,
    })
    .await
}

/// A repair pass or attempt number as its column's type.
pub(crate) fn stored(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// The database's time in microseconds of the Unix epoch, also within a long transaction.
pub(crate) const DATABASE_NOW: &str =
    "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint";

/// The database's time, which a pass decides by: copies agree on what is due, whatever their own
/// clocks say.
pub(crate) async fn database_now(store: &Store) -> Result<Timestamp, StoreError> {
    let mut tx = store.cross_organization().await?;
    let micros: i64 = sqlx::query_scalar(DATABASE_NOW).fetch_one(&mut *tx).await?;
    Timestamp::from_microsecond(micros).map_err(|e| StoreError::from(sqlx::Error::Decode(e.into())))
}

/// The wait before retry `n` (1 for the first retry): `first` doubled per retry, at most [`MAX_BACKOFF`].
#[must_use]
pub fn backoff(first: SignedDuration, n: u32) -> SignedDuration {
    let doublings = n.saturating_sub(1).min(20);
    let factor = 1_i32 << doublings;
    first
        .checked_mul(factor)
        .map_or(MAX_BACKOFF, |d| d.min(MAX_BACKOFF))
}

/// The timeline kind that records a SQL statement's outcome, written with its attempt's key (`task_key`, `repair_pass`,
/// `attempt`) in the detail. An attempt that has one is never repeated for free.
pub const STATEMENT_ENDED: &str = "task_attempt.statement";

/// The notification that wakes Dispatch: a run or a retry became ready.
pub const RUN_READY: &str = "run_ready";

/// Inserts attempt 1 of each task of `definition` that waits for no other, ready when the run was queued (`not_before` is the run's `queued_at`, which the wait metric reads), and wakes Dispatch when the
/// transaction commits. The transaction that inserts a run calls it; the rest
/// of the attempts come from the outcome transaction.
pub(crate) async fn insert_root_attempts(
    conn: &mut PgConnection,
    org: Uuid,
    ws: Uuid,
    run: Uuid,
    version: Uuid,
    definition: &JobDefinition,
) -> Result<(), sqlx::Error> {
    let roots = definition.tasks.iter().filter(|t| t.after.is_empty());
    for task in roots {
        sqlx::query(
            "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                        task_kind, job_version_id, not_before) \
             VALUES ($1, $2, $3, $4, 0, 1, $5, $6, $7, \
                     (SELECT queued_at FROM runs WHERE org_id = $1 AND workspace_id = $2 AND id = $3))",
        )
        .bind(org)
        .bind(ws)
        .bind(run)
        .bind(&task.key)
        .bind(AttemptState::Pending.as_str())
        .bind(task.kind.as_str())
        .bind(version)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query("SELECT pg_notify($1, '')")
        .bind(RUN_READY)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// What follows an ended attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Insert attempt n+1 after this wait.
    Retry(SignedDuration),
    /// The task ends with the attempt's state.
    TaskEnds,
}

/// The decision after an attempt ended in `state`, with `retries_used` of the task's `retries` spent and `lost`
/// earlier `lost` attempts in this run.
#[must_use]
pub fn after_attempt(
    state: AttemptState,
    retries: u32,
    retries_used: u32,
    lost: u32,
    first_backoff: SignedDuration,
) -> Next {
    match state {
        AttemptState::Lost if lost < MAX_LOST => Next::Retry(SignedDuration::ZERO),
        AttemptState::Failed | AttemptState::TimedOut if retries_used < retries => {
            Next::Retry(backoff(first_backoff, retries_used + 1))
        }
        _ => Next::TaskEnds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_stops_at_fifteen_minutes() {
        let first = SignedDuration::from_secs(30);
        assert_eq!(backoff(first, 1), SignedDuration::from_secs(30));
        assert_eq!(backoff(first, 3), SignedDuration::from_secs(120));
        assert_eq!(backoff(first, 40), MAX_BACKOFF);
    }

    #[test]
    fn a_lost_attempt_uses_no_retry_three_times_then_the_task_ends() {
        let first = SignedDuration::from_secs(30);
        assert_eq!(
            after_attempt(AttemptState::Lost, 0, 0, 0, first),
            Next::Retry(SignedDuration::ZERO)
        );
        assert_eq!(
            after_attempt(AttemptState::Lost, 0, 0, MAX_LOST, first),
            Next::TaskEnds
        );
        assert_eq!(
            after_attempt(AttemptState::Failed, 1, 0, 0, first),
            Next::Retry(first)
        );
        assert_eq!(
            after_attempt(AttemptState::Failed, 1, 1, 0, first),
            Next::TaskEnds
        );
        assert_eq!(
            after_attempt(AttemptState::Cancelled, 5, 0, 0, first),
            Next::TaskEnds
        );
    }
}

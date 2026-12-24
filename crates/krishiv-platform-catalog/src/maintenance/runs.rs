// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The life of a maintenance run: queued, claimed, held for a person, released and finished. The caller owns the
//! transaction, which is the run's workspace's: the cross-organization role only reads the table.

use jiff::SignedDuration;
use sqlx::PgConnection;
use uuid::Uuid;

/// What a run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Snapshot expiry, which `platformd` runs itself.
    Expiry,
    /// File compaction, which runs on a compute.
    Compaction,
}

impl Kind {
    /// The word in `maintenance_runs.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Expiry => "expiry",
            Self::Compaction => "compaction",
        }
    }
}

/// How a claimed run ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// It did its work; the value is the kind's result object.
    Succeeded(serde_json::Value),
    /// There was nothing to do, or the table's settings turn the kind off.
    Skipped(serde_json::Value),
    /// It failed with this error class.
    Failed(String),
}

/// A run its claimer now holds.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Claimed {
    /// The table's organization.
    pub org_id: Uuid,
    /// The table's workspace.
    pub workspace_id: Uuid,
    /// The run.
    pub id: Uuid,
    /// The table's object id.
    pub table_id: Uuid,
    /// Report what the run would do, and change nothing.
    pub dry_run: bool,
    /// A person let this run go on after it was held: do not hold it again.
    pub released: bool,
}

/// Claims the oldest due run of `kind` whose table has no run running, for `lease`.
///
/// # Errors
/// The database's.
pub async fn claim(
    conn: &mut PgConnection,
    kind: Kind,
    lease: SignedDuration,
) -> Result<Option<Claimed>, sqlx::Error> {
    sqlx::query_as(
        "WITH due AS ( \
             SELECT r.org_id, r.workspace_id, r.id FROM maintenance_runs r \
             WHERE r.state = 'queued' AND r.kind = $1 AND r.not_before <= statement_timestamp() \
               AND NOT EXISTS (SELECT FROM maintenance_runs o WHERE o.org_id = r.org_id \
                   AND o.workspace_id = r.workspace_id AND o.table_id = r.table_id AND o.state = 'running') \
             ORDER BY r.not_before LIMIT 1 FOR UPDATE SKIP LOCKED) \
         UPDATE maintenance_runs r SET state = 'running', started_at = statement_timestamp(), \
             lease_until = statement_timestamp() + make_interval(secs => $2) \
         FROM due WHERE r.org_id = due.org_id AND r.workspace_id = due.workspace_id AND r.id = due.id \
         RETURNING r.org_id, r.workspace_id, r.id, r.table_id, r.dry_run, r.released_by IS NOT NULL AS released",
    )
    .bind(kind.as_str())
    .bind(lease.as_secs_f64())
    .fetch_optional(conn)
    .await
}

/// Puts the running runs whose lease has passed back in the queue: the `platformd` that held them stopped.
///
/// # Errors
/// The database's.
pub async fn requeue_lapsed(conn: &mut PgConnection) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE maintenance_runs SET state = 'queued', started_at = NULL, lease_until = NULL \
         WHERE state = 'running' AND lease_until <= statement_timestamp()",
    )
    .execute(conn)
    .await
    .map(|done| done.rows_affected())
}

/// Holds a queued or running run until a person releases it. `false` when the run is in neither state.
///
/// # Errors
/// The database's.
pub async fn hold(conn: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE maintenance_runs SET state = 'held', started_at = NULL, lease_until = NULL \
         WHERE id = $1 AND state IN ('queued', 'running')",
    )
    .bind(id)
    .execute(conn)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// Releases a held run: it is due at once and remembers who released it. `false` when the run is not held.
///
/// # Errors
/// The database's.
pub async fn release(conn: &mut PgConnection, id: Uuid, by: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE maintenance_runs SET state = 'queued', not_before = statement_timestamp(), released_by = $2, \
             released_at = statement_timestamp() \
         WHERE id = $1 AND state = 'held'",
    )
    .bind(id)
    .bind(by)
    .execute(conn)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// Ends a running run. `false` when the run is not running (its lease lapsed and it was queued again).
///
/// # Errors
/// The database's.
pub async fn finish(
    conn: &mut PgConnection,
    id: Uuid,
    outcome: &Outcome,
) -> Result<bool, sqlx::Error> {
    let (state, result, error_class) = match outcome {
        Outcome::Succeeded(result) => ("succeeded", Some(result), None),
        Outcome::Skipped(result) => ("skipped", Some(result), None),
        Outcome::Failed(class) => ("failed", None, Some(class.as_str())),
    };
    sqlx::query(
        "UPDATE maintenance_runs SET state = $2, result = $3, error_class = $4, lease_until = NULL, \
             finished_at = statement_timestamp() \
         WHERE id = $1 AND state = 'running'",
    )
    .bind(id)
    .bind(state)
    .bind(result)
    .bind(error_class)
    .execute(conn)
    .await
    .map(|done| done.rows_affected() == 1)
}

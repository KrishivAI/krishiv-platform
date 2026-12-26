// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The life of a maintenance run: queued, claimed, held for a person, released and finished. The caller owns the
//! transaction, which is the run's workspace's: the cross-organization role only reads the table.

use jiff::SignedDuration;
use sqlx::{Connection, PgConnection};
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
    Succeeded(serde_json::Map<String, serde_json::Value>),
    /// There was nothing to do, or the table's settings turn the kind off. A skipped run commits nothing to the
    /// table: its own commit would make the table due again.
    Skipped(serde_json::Map<String, serde_json::Value>),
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
    /// This claim: a later claim of the same run has another one.
    pub claim_id: Uuid,
    /// Report what the run would do, and change nothing.
    pub dry_run: bool,
    /// A person let this run go on after it was held: do not hold it again.
    pub released: bool,
}

/// Claims the oldest due run of `kind` in an active workspace whose table is live and has no run running, for `lease`.
/// The run of a table in the trash waits: it goes on when the table is restored, and goes with the table otherwise.
/// `None` also when a claim of the other kind took the same table at the same moment.
///
/// # Errors
/// The database's.
pub async fn claim(
    conn: &mut PgConnection,
    kind: Kind,
    lease: SignedDuration,
) -> Result<Option<Claimed>, sqlx::Error> {
    let mut savepoint = conn.begin().await?;
    let claimed = sqlx::query_as(
        "WITH due AS ( \
             SELECT r.org_id, r.workspace_id, r.id FROM maintenance_runs r \
             WHERE r.state = 'queued' AND r.kind = $1 AND r.not_before <= statement_timestamp() \
               AND EXISTS (SELECT FROM workspaces w WHERE w.org_id = r.org_id AND w.id = r.workspace_id \
                   AND w.state = 'active') \
               AND EXISTS (SELECT FROM objects t WHERE t.org_id = r.org_id AND t.workspace_id = r.workspace_id \
                   AND t.id = r.table_id AND t.state = 'live' AND t.deleted_at IS NULL) \
               AND NOT EXISTS (SELECT FROM maintenance_runs o WHERE o.org_id = r.org_id \
                   AND o.workspace_id = r.workspace_id AND o.table_id = r.table_id AND o.state = 'running') \
             ORDER BY r.not_before LIMIT 1 FOR UPDATE OF r SKIP LOCKED) \
         UPDATE maintenance_runs r SET state = 'running', started_at = statement_timestamp(), \
             claim_id = gen_random_uuid(), lease_until = statement_timestamp() + make_interval(secs => $2) \
         FROM due WHERE r.org_id = due.org_id AND r.workspace_id = due.workspace_id AND r.id = due.id \
         RETURNING r.org_id, r.workspace_id, r.id, r.table_id, r.claim_id, r.dry_run, r.released_by IS NOT NULL AS released",
    )
    .bind(kind.as_str())
    .bind(lease.as_secs_f64())
    .fetch_optional(&mut *savepoint)
    .await;
    match claimed {
        Ok(claimed) => {
            savepoint.commit().await?;
            Ok(claimed)
        }
        // `maintenance_runs_running`: the other claim committed first.
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            savepoint.rollback().await?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Extends the lease of a claimed run; a run that takes longer than its lease calls this before it passes. `false`
/// when the claim is no longer the run's: the holder must stop without committing to the table.
///
/// # Errors
/// The database's.
pub async fn renew(
    conn: &mut PgConnection,
    run: &Claimed,
    lease: SignedDuration,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE maintenance_runs SET lease_until = statement_timestamp() + make_interval(secs => $3) \
         WHERE id = $1 AND claim_id = $2 AND state = 'running'",
    )
    .bind(run.id)
    .bind(run.claim_id)
    .bind(lease.as_secs_f64())
    .execute(conn)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// Puts the running runs whose lease has passed back in the queue: the `platformd` that held them stopped. Where a
/// run of the same kind already waits for the table, the lapsed run fails instead.
///
/// # Errors
/// The database's.
pub async fn requeue_lapsed(conn: &mut PgConnection) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE maintenance_runs r SET lease_until = NULL, claim_id = NULL, \
             (state, started_at, finished_at, error_class) = (SELECT \
                 CASE WHEN waits THEN 'failed' ELSE 'queued' END, CASE WHEN waits THEN r.started_at END, \
                 CASE WHEN waits THEN statement_timestamp() END, CASE WHEN waits THEN 'LEASE_LAPSED' END \
                 FROM (SELECT EXISTS (SELECT FROM maintenance_runs q WHERE q.org_id = r.org_id \
                     AND q.workspace_id = r.workspace_id AND q.table_id = r.table_id AND q.kind = r.kind \
                     AND q.state IN ('queued', 'held')) AS waits) w) \
         WHERE r.state = 'running' AND r.lease_until <= statement_timestamp()",
    )
    .execute(conn)
    .await
    .map(|done| done.rows_affected())
}

/// Holds the caller's running run until a person releases it; the caller then stops. `false` when the claim is no
/// longer the run's.
///
/// # Errors
/// The database's.
pub async fn hold(conn: &mut PgConnection, run: &Claimed) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE maintenance_runs SET state = 'held', started_at = NULL, lease_until = NULL, claim_id = NULL \
         WHERE id = $1 AND claim_id = $2 AND state = 'running'",
    )
    .bind(run.id)
    .bind(run.claim_id)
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

/// Ends the caller's running run. `false` when the claim is no longer the run's: its lease lapsed.
///
/// # Errors
/// The database's.
pub async fn finish(
    conn: &mut PgConnection,
    run: &Claimed,
    outcome: &Outcome,
) -> Result<bool, sqlx::Error> {
    let (state, result, error_class) = match outcome {
        Outcome::Succeeded(result) => ("succeeded", Some(result), None),
        Outcome::Skipped(result) => ("skipped", Some(result), None),
        Outcome::Failed(class) => ("failed", None, Some(class.as_str())),
    };
    let result = result.map(|map| serde_json::Value::Object(map.clone()));
    sqlx::query(
        "UPDATE maintenance_runs SET state = $2, result = $3, error_class = $4, lease_until = NULL, \
             finished_at = statement_timestamp() \
         WHERE id = $1 AND claim_id = $5 AND state = 'running'",
    )
    .bind(run.id)
    .bind(state)
    .bind(result)
    .bind(error_class)
    .bind(run.claim_id)
    .execute(conn)
    .await
    .map(|done| done.rows_affected() == 1)
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The streams of an ingest task's attempt: which statement each one runs, and how it ended. Written under the claim
//! that runs the task.

use krishiv_platform_store::StoreError;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::executor::Executor;
use crate::outcome::Failure;
use crate::scheduler::stored;

/// How far a stream of an attempt is. A stream with no row has sent nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Its statement was sent, or was about to be.
    Running,
    /// Its statement committed.
    Succeeded {
        /// The rows written, if the engine said.
        rows: Option<u64>,
    },
    /// It failed. The other streams go on.
    Failed(Failure),
}

/// One stream of an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// The name of the table it writes, as the task's definition gives it.
    pub name: String,
    /// The query id of its statement.
    pub query_id: Uuid,
    /// How far it is.
    pub state: State,
}

/// The streams of the claim's attempt that have a row, by name.
pub async fn streams(executor: &Executor<'_>, claim: &Claim) -> Result<Vec<Stream>, StoreError> {
    let key = &claim.attempt;
    let mut tx = executor.begin(claim).await?;
    let rows = sqlx::query(
        "SELECT stream, state, query_id, rows_written, error_class, error_message FROM ingest_streams \
         WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 AND task_key = $4 AND repair_pass = $5 \
         AND attempt = $6 ORDER BY stream",
    )
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.iter().map(stream).collect()
}

/// Records, before the statement is sent, the query id a stream is about to use. It replaces the id of a stream that is
/// still running: the caller has cancelled that statement. False, and nothing written, if the claim no longer holds its
/// attempt or the stream has ended.
pub async fn sending(
    executor: &Executor<'_>,
    claim: &Claim,
    name: &str,
    query_id: Uuid,
) -> Result<bool, StoreError> {
    let key = &claim.attempt;
    let mut tx = executor.begin(claim).await?;
    if executor.fence(&mut tx, claim).await?.is_none() {
        return Ok(false);
    }
    let written = sqlx::query(
        "INSERT INTO ingest_streams (org_id, workspace_id, run_id, task_key, repair_pass, attempt, stream, state, \
         query_id) VALUES ($1, $2, $3, $4, $5, $6, $7, 'running', $8) \
         ON CONFLICT (org_id, workspace_id, run_id, task_key, repair_pass, attempt, stream) \
         DO UPDATE SET query_id = EXCLUDED.query_id WHERE ingest_streams.state = 'running'",
    )
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(name)
    .bind(query_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(written == 1)
}

/// Records how a running stream ended: the rows it wrote, or why it failed. False, and nothing written, if the claim no
/// longer holds its attempt or the stream is not running under `query_id`.
pub async fn ended(
    executor: &Executor<'_>,
    claim: &Claim,
    name: &str,
    query_id: Uuid,
    outcome: Result<Option<u64>, &Failure>,
) -> Result<bool, StoreError> {
    let (state, rows, failure) = match outcome {
        Ok(rows) => ("succeeded", rows, None),
        Err(failure) => ("failed", None, Some(failure)),
    };
    let rows = rows.map(i64::try_from).transpose().map_err(decode)?;
    let key = &claim.attempt;
    let mut tx = executor.begin(claim).await?;
    if executor.fence(&mut tx, claim).await?.is_none() {
        return Ok(false);
    }
    let written = sqlx::query(
        "UPDATE ingest_streams SET state = $9, rows_written = $10, error_class = $11, error_message = $12 \
         WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 AND task_key = $4 AND repair_pass = $5 \
         AND attempt = $6 AND stream = $7 AND query_id = $8 AND state = 'running'",
    )
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(name)
    .bind(query_id)
    .bind(state)
    .bind(rows)
    .bind(failure.map(|f| f.class.as_str()))
    .bind(failure.map(|f| f.message.as_str()))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(written == 1)
}

fn stream(row: &PgRow) -> Result<Stream, StoreError> {
    let state: String = row.try_get("state")?;
    let state = match state.as_str() {
        "running" => State::Running,
        "succeeded" => {
            let rows: Option<i64> = row.try_get("rows_written")?;
            State::Succeeded {
                rows: rows.map(u64::try_from).transpose().map_err(decode)?,
            }
        }
        "failed" => State::Failed(Failure {
            class: row.try_get("error_class")?,
            message: row.try_get("error_message")?,
        }),
        other => {
            return Err(decode(std::io::Error::other(format!(
                "unknown stream state `{other}`"
            ))));
        }
    };
    Ok(Stream {
        name: row.try_get("stream")?,
        query_id: row.try_get("query_id")?,
        state,
    })
}

fn decode(e: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::from(sqlx::Error::Decode(e.into()))
}

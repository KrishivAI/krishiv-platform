// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Moves a backfill on: starts runs up to its concurrency, and ends it once no run is left. The request that creates
//! or cancels a backfill does this itself; after that the Trigger loop does.
//!
//! Locks are taken in the order backfill, job, run.

use jiff::Timestamp;
use krishiv_platform_api::operation::{self, OperationState, Outcome, Scope};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId};
use serde_json::json;
use sqlx::Row as _;
use std::collections::BTreeMap;
use uuid::Uuid;

use super::steps::{Step, boundaries, zone};
use crate::jobs::{internal, sql_error, stored_definition};
use crate::model::{RunState, TriggerKind};
use crate::scheduler::{ACTIVE, Actor, Holder, event, insert_root_attempts};
use krishiv_platform_api::store_error;

/// What holds a backfill's times, read as microseconds.
struct Held {
    job_id: Uuid,
    job_name: String,
    job_version_id: Uuid,
    actor: Uuid,
    run_as: Uuid,
    operation: Uuid,
    state: String,
    start: Timestamp,
    end: Timestamp,
    step: String,
    time_zone: String,
    max_concurrency: i32,
    skipped: Vec<i32>,
    next_step: i32,
    parameters: String,
}

pub(crate) fn timestamp(row: &sqlx::postgres::PgRow, column: &str) -> Result<Timestamp, ApiError> {
    Timestamp::from_microsecond(row.try_get(column).map_err(sql_error)?)
        .map_err(|_| internal("a stored time is out of range"))
}

async fn locked(tx: &mut TenantTx, id: Uuid) -> Result<Option<Held>, ApiError> {
    let row = sqlx::query(
        "SELECT job_id, job_name, job_version_id, actor_principal, run_as_principal, operation_id, state, \
                (extract(epoch FROM start_at) * 1000000)::bigint AS start_us, \
                (extract(epoch FROM end_at) * 1000000)::bigint AS end_us, \
                step, time_zone, max_concurrency, skipped, next_step, parameters::text AS parameters \
         FROM backfills WHERE id = $1 AND state IN ('running', 'stopping') FOR UPDATE SKIP LOCKED",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let get = sql_error;
    Ok(Some(Held {
        job_id: row.try_get("job_id").map_err(get)?,
        job_name: row.try_get("job_name").map_err(get)?,
        job_version_id: row.try_get("job_version_id").map_err(get)?,
        actor: row.try_get("actor_principal").map_err(get)?,
        run_as: row.try_get("run_as_principal").map_err(get)?,
        operation: row.try_get("operation_id").map_err(get)?,
        state: row.try_get("state").map_err(get)?,
        start: timestamp(&row, "start_us")?,
        end: timestamp(&row, "end_us")?,
        step: row.try_get("step").map_err(get)?,
        time_zone: row.try_get("time_zone").map_err(get)?,
        max_concurrency: row.try_get("max_concurrency").map_err(get)?,
        skipped: row.try_get("skipped").map_err(get)?,
        next_step: row.try_get("next_step").map_err(get)?,
        parameters: row.try_get("parameters").map_err(get)?,
    }))
}

/// Starts the next runs of the backfill, or ends it. Does nothing to one that is over, or that another transaction
/// holds.
pub(crate) async fn advance(
    tx: &mut TenantTx,
    holder: &Holder,
    actor: Actor,
    id: Uuid,
) -> Result<(), ApiError> {
    let Some(held) = locked(tx, id).await? else {
        return Ok(());
    };
    let definition: Option<String> = sqlx::query_scalar(
        "SELECT v.definition::text FROM jobs j JOIN job_versions v \
           ON v.org_id = j.org_id AND v.workspace_id = j.workspace_id AND v.job_id = j.id AND v.id = $2 \
         WHERE j.id = $1 FOR SHARE OF j",
    )
    .bind(held.job_id)
    .bind(held.job_version_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let active: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM runs WHERE backfill_id = $1 AND state IN {ACTIVE}"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;

    let step = Step::parse(&held.step).ok_or_else(|| internal("a stored step is not one"))?;
    let time_zone =
        zone(&held.time_zone).ok_or_else(|| internal("a stored time zone is unknown"))?;
    let bounds = boundaries(held.start, held.end, step, &time_zone)
        .map_err(|_| internal("a stored range has too many steps"))?;
    let steps = bounds.len().saturating_sub(1);
    let mut next = usize::try_from(held.next_step)
        .map_err(|_| internal("a stored step number is negative"))?;
    let skipped = |i: usize| i32::try_from(i).is_ok_and(|i| held.skipped.contains(&i));

    let mut free = i64::from(held.max_concurrency) - active;
    let mut started = 0;
    let going = held.state == "running" && definition.is_some();
    if going && let Some(text) = &definition {
        let definition = stored_definition(text)?;
        let parameters: BTreeMap<String, String> = serde_json::from_str(&held.parameters)
            .map_err(|_| internal("stored parameters are not a map"))?;
        while free > 0 && next < steps {
            let i = next;
            next += 1;
            if skipped(i) {
                continue;
            }
            let (Some(from), Some(to)) = (bounds.get(i), bounds.get(i + 1)) else {
                break;
            };
            let mut parameters = parameters.clone();
            let date = from.to_zoned(time_zone.clone()).date();
            parameters.insert("run.date".to_owned(), date.to_string());
            parameters.insert("run.start".to_owned(), from.to_string());
            parameters.insert("run.end".to_owned(), to.to_string());
            let run = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                                   actor_principal, run_as_principal, parameters, priority, backfill_id, step_start, \
                                   step_end, fire_time, queued_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'backfill', $12, \
                         to_timestamp($13::bigint / 1000000.0), to_timestamp($14::bigint / 1000000.0), \
                         to_timestamp($13::bigint / 1000000.0), clock_timestamp())",
            )
            .bind(holder.org_id)
            .bind(holder.workspace_id)
            .bind(run)
            .bind(held.job_id)
            .bind(&held.job_name)
            .bind(held.job_version_id)
            .bind(RunState::Queued.as_str())
            .bind(TriggerKind::Backfill.as_str())
            .bind(held.actor)
            .bind(held.run_as)
            .bind(json!(parameters))
            .bind(id)
            .bind(from.as_microsecond())
            .bind(to.as_microsecond())
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            let detail = json!({
                "state": RunState::Queued.as_str(),
                "trigger_kind": TriggerKind::Backfill.as_str(),
            });
            event(tx, holder, actor, run, "run.state", detail)
                .await
                .map_err(store_error)?;
            insert_root_attempts(
                tx,
                holder.org_id,
                holder.workspace_id,
                run,
                held.job_version_id,
                &definition,
            )
            .await
            .map_err(sql_error)?;
            free -= 1;
            started += 1;
        }
        // Steps left out at the end start nothing: pass them, so they do not count as remaining.
        while next < steps && skipped(next) {
            next += 1;
        }
    }

    let over = active + started == 0 && (!going || next >= steps);
    let state = match (over, going) {
        (true, true) => "finished",
        (true, false) => "stopped",
        (false, _) => held.state.as_str(),
    };
    sqlx::query(
        "UPDATE backfills SET next_step = $2, state = $3, \
                started_at = COALESCE(started_at, CASE WHEN $4 THEN clock_timestamp() END), \
                ended_at = CASE WHEN $5 THEN clock_timestamp() END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(i32::try_from(next).map_err(|_| internal("a step number is out of range"))?)
    .bind(state)
    .bind(started > 0)
    .bind(over)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    if over {
        let outcome = if going {
            Outcome::Succeeded(None)
        } else {
            Outcome::Cancelled
        };
        let scope = Scope::Workspace(holder.workspace_id);
        let operation = OperationId::from_uuid(held.operation);
        // A repair opens an ended backfill again; its operation ended the first time and stays as it is, or
        // housekeeping has since removed it.
        match operation::get(tx, scope, operation).await {
            Ok(found)
                if matches!(
                    found.state,
                    OperationState::Pending | OperationState::Running
                ) =>
            {
                operation::finish(tx, scope, operation, &outcome).await?;
            }
            Ok(_) => {}
            Err(error) if error.code() == ErrorCode::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Moves on every backfill that has room for a run or is waiting to end. Each in its own transaction, so one that
/// fails does not hold the others back: the first error is returned after all were tried.
///
/// # Errors
///
/// The first failure of a backfill, or of the search for the ones to move on.
pub async fn pass(store: &Store) -> Result<(), ApiError> {
    let mut tx = store.cross_organization().await.map_err(store_error)?;
    let due = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT b.org_id, b.workspace_id, b.id FROM backfills b \
         WHERE b.state IN ('running', 'stopping') \
           AND (SELECT count(*) FROM runs r WHERE r.org_id = b.org_id AND r.workspace_id = b.workspace_id \
                  AND r.backfill_id = b.id AND r.state IN {ACTIVE}) \
               < CASE WHEN b.state = 'running' THEN b.max_concurrency ELSE 1 END \
         ORDER BY b.created_at, b.id LIMIT 100"
    )))
    .fetch_all(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.rollback().await.map_err(store_error)?;
    let mut failed = None;
    for row in &due {
        let org_id: Uuid = row.try_get("org_id").map_err(sql_error)?;
        let workspace_id: Uuid = row.try_get("workspace_id").map_err(sql_error)?;
        let id: Uuid = row.try_get("id").map_err(sql_error)?;
        let holder = Holder {
            org_id,
            workspace_id,
        };
        let moved = async {
            let mut tx = store
                .workspace(org_id, workspace_id)
                .await
                .map_err(store_error)?;
            advance(&mut tx, &holder, Actor::Loop("trigger"), id).await?;
            tx.commit().await.map_err(store_error)
        };
        if let Err(error) = moved.await {
            failed.get_or_insert(error);
        }
    }
    failed.map_or(Ok(()), Err)
}

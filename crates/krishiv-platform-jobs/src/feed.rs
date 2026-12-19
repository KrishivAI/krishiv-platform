// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Trigger loop's event triggers: a run of a job ends, and a `job_finished` trigger that follows the job
//! starts a run of its own.
//!
//! The events are the outbox's `run.state` rows, read in the relay's order. A trigger's `feed_position` moves in the
//! transaction that starts its run, so an event starts a run once, with any number of copies, and an event written
//! while no copy ran is read by the next pass.
//!
//! **Joining.** Events read together start one run. Events that arrive while a run of the trigger has not started join
//! it: its `trigger_ref` and its timeline name them. While a run of the job is running, the new one waits for it (the
//! overlap policy `queue`), so an event is not lost to a busy job.
//!
//! **How far back.** [`FeedHold`] keeps the events a trigger has still to read, up to the outbox's
//! [`KEEP_AT_MOST`](krishiv_platform_store::outbox::KEEP_AT_MOST). An event older than that, after a stop as long,
//! starts nothing.

use jiff::Timestamp;
use krishiv_platform_store::outbox::Hold;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{PlatformId, RunId};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::model::{OverlapPolicy, RunState, TriggerKind};
use crate::trigger::{Fired, JobOf, NewRun, TriggerKey, event, lock_job, skipped};

/// Most events one fire reads. The rest is read by the next pass.
const BATCH: i64 = 1_000;
/// How far (in positions, which the install shares) a trigger may fall behind its workspace's newest event while
/// none is for it. Past that its position moves with no run, so a search never reads a long stretch again.
const LAG: i64 = 1_000;
/// Most runs a `trigger_ref` names; the rest is a number.
const MAX_NAMED: usize = 100;
/// Triggers read at a time.
const PAGE: i64 = 200;

/// The events (`o`, with their run `r`) that trigger `t` has still to read and starts a run for.
const FOR_TRIGGER: &str = "FROM outbox o JOIN runs r ON r.org_id = o.org_id AND r.workspace_id = o.workspace_id \
                                                    AND r.id = o.subject_id \
     WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.position > t.feed_position \
       AND o.type = 'run.state' AND r.job_id = t.upstream_job_id AND t.spec->'states' ? (o.data->>'state')";

/// One page of the event triggers after `after` with something to read, in every organization.
pub(crate) async fn due(store: &Store, after: Uuid) -> Result<Vec<TriggerKey>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT t.org_id, t.workspace_id, t.job_id, t.id FROM job_triggers t \
         WHERE t.enabled AND t.kind = 'job_finished' AND t.feed_position IS NOT NULL AND t.id > $1 \
           AND (EXISTS (SELECT 1 {FOR_TRIGGER}) \
                OR t.feed_position + $2 < (SELECT max(o.position) FROM outbox o \
                                           WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id)) \
         ORDER BY t.id LIMIT $3"
    )))
    .bind(after)
    .bind(LAG)
    .bind(PAGE)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.iter()
        .map(|row| {
            Ok(TriggerKey {
                org_id: row.try_get("org_id")?,
                workspace_id: row.try_get("workspace_id")?,
                job_id: row.try_get("job_id")?,
                trigger_id: row.try_get("id")?,
            })
        })
        .collect()
}

/// What one fire read.
struct Batch {
    /// The position of the last event read.
    through: i64,
    /// The runs whose end starts this trigger's, in the order they ended.
    ended: Vec<Uuid>,
}

impl Batch {
    async fn read(tx: &mut CrossOrgTx, key: &TriggerKey) -> Result<Option<Self>, StoreError> {
        let rows = sqlx::query(
            "SELECT o.position, o.subject_id, \
                    coalesce(o.type = 'run.state' AND r.job_id = t.upstream_job_id \
                             AND t.spec->'states' ? (o.data->>'state'), false) AS ours \
             FROM job_triggers t \
             JOIN outbox o ON o.org_id = t.org_id AND o.workspace_id = t.workspace_id \
                          AND o.position > t.feed_position \
             LEFT JOIN runs r ON r.org_id = o.org_id AND r.workspace_id = o.workspace_id AND r.id = o.subject_id \
             WHERE t.id = $1 ORDER BY o.position LIMIT $2",
        )
        .bind(key.trigger_id)
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await?;
        let Some(last) = rows.last() else {
            return Ok(None);
        };
        let mut ended = Vec::new();
        for row in &rows {
            if row.try_get("ours")? {
                ended.push(row.try_get("subject_id")?);
            }
        }
        Ok(Some(Self {
            through: last.try_get("position")?,
            ended,
        }))
    }
}

/// Adds `ended` to a run's `trigger_ref`: the first [`MAX_NAMED`] by id, the rest as a number.
fn refer(before: Option<&Value>, ended: &[Uuid]) -> Value {
    let mut runs = before
        .and_then(|b| b["runs"].as_array().cloned())
        .unwrap_or_default();
    let mut more = before.and_then(|b| b["more"].as_u64()).unwrap_or(0);
    for run in ended {
        if runs.len() < MAX_NAMED {
            runs.push(json!(RunId::from_uuid(*run).to_string()));
        } else {
            more += 1;
        }
    }
    json!({ "runs": runs, "more": more })
}

/// Reads the next events of one trigger: starts a run for those it follows, or adds them to its run that has not
/// started. `None` when another copy has the trigger or no event was for it.
pub(crate) async fn fire(
    store: &Store,
    metrics: &Metrics,
    key: &TriggerKey,
) -> Result<Option<Fired>, StoreError> {
    let mut tx = key.holder().begin(store).await?;
    if !lock_job(&mut tx, key).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM job_triggers WHERE id = $1 AND enabled AND kind = 'job_finished' \
           AND feed_position IS NOT NULL FOR UPDATE SKIP LOCKED",
    )
    .bind(key.trigger_id)
    .fetch_optional(&mut *tx)
    .await?;
    let batch = match locked {
        Some(_) => Batch::read(&mut tx, key).await?,
        None => None,
    };
    let Some(batch) = batch else {
        tx.rollback().await?;
        return Ok(None);
    };
    let mut run_ends = Vec::new();
    let run = if batch.ended.is_empty() {
        None
    } else if let Some(run) = join(&mut tx, key, &batch.ended).await? {
        Some((run, RunState::Queued))
    } else {
        let job = JobOf::read(&mut tx, key).await?.ok_or_else(|| {
            StoreError::Refused(format!(
                "jobs: trigger {}: its job's definition does not read",
                key.trigger_id
            ))
        })?;
        let (skip, overlap_outcome) = job
            .overlap(&mut tx, key, OverlapPolicy::Queue, &mut run_ends)
            .await?;
        let new = NewRun {
            kind: TriggerKind::JobFinished,
            at: None,
            trigger_ref: Some(refer(None, &batch.ended)),
            skip,
            overlap_outcome,
        };
        let state = new.state();
        if skip.is_some() {
            run_ends.push(skipped(TriggerKind::JobFinished));
        }
        job.insert(&mut tx, key, &new).await?.map(|id| (id, state))
    };
    sqlx::query("UPDATE job_triggers SET feed_position = $2 WHERE id = $1")
        .bind(key.trigger_id)
        .bind(batch.through)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for end in run_ends {
        end.count(metrics);
    }
    Ok(run.map(|run| Fired {
        run: Some(run),
        missed: 0,
    }))
}

/// Adds the events to the trigger's run that has not started; `None` when there is none. The run's lock waits for a
/// Dispatch that is about to start it, and the state is read again under the lock.
async fn join(
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    ended: &[Uuid],
) -> Result<Option<Uuid>, StoreError> {
    let Some(row) = sqlx::query(
        "SELECT id, trigger_ref FROM runs \
         WHERE job_id = $1 AND trigger_id = $2 AND state IN ('queued', 'waiting') AND repair_pass = 0 \
         ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(key.job_id)
    .bind(key.trigger_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let run: Uuid = row.try_get("id")?;
    let before: Option<Value> = row.try_get("trigger_ref")?;
    sqlx::query("UPDATE runs SET trigger_ref = $2 WHERE id = $1")
        .bind(run)
        .bind(refer(before.as_ref(), ended))
        .execute(&mut **tx)
        .await?;
    let detail = json!({ "trigger_ref": refer(None, ended) });
    event(tx, key, run, "run.joined", detail).await?;
    Ok(Some(run))
}

/// Keeps the outbox's rows that an event trigger has still to read: a server that was down for more than the hour
/// every row is kept starts with its housekeeping and its Trigger loop side by side. Whoever runs the loops gives it
/// to the outbox's removal.
#[derive(Debug, Clone, Copy, Default)]
pub struct FeedHold;

impl Hold for FeedHold {
    fn oldest_needed<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>> {
        Box::pin(async move {
            let oldest = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT min(first.position) FROM job_triggers t \
                 CROSS JOIN LATERAL (SELECT min(o.position) AS position {FOR_TRIGGER}) first \
                 WHERE t.enabled AND t.kind = 'job_finished' AND t.feed_position IS NOT NULL"
            )))
            .fetch_one(&mut **tx)
            .await?;
            Ok(oldest)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_names_a_hundred_runs_and_counts_the_rest() {
        let ids: Vec<Uuid> = (0..70).map(|_| Uuid::now_v7()).collect();
        let once = refer(None, &ids);
        assert_eq!(once["runs"].as_array().map(Vec::len), Some(70));
        assert_eq!(once["more"], 0);
        let twice = refer(Some(&once), &ids);
        assert_eq!(twice["runs"].as_array().map(Vec::len), Some(MAX_NAMED));
        assert_eq!(twice["more"], 40);
        assert_eq!(twice["runs"][0], once["runs"][0]);
    }
}

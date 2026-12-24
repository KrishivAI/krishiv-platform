// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that closes loads that ended and finds the tables that are late.
//!
//! It lists the tables that are due over all workspaces, and handles each in a transaction of its workspace, so the
//! cross-organization role writes nothing here. A handled time is cleared, so a table is read once and not every
//! minute. One table that fails does not keep the others from their turn.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use serde_json::json;
use uuid::Uuid;

use super::rules::{late_after, median_interval};
use super::{Finding, Key, Loads, State, fire};

/// The tables, and the workspaces with old events, that one statement lists.
const BATCH: i64 = 100;
/// The events that one transaction deletes.
const EVENTS: i64 = 1000;
/// The time after which a step ends, so that the job's transaction stays short.
const STEP: Duration = Duration::from_secs(5);
/// How long a closed event stays.
const KEEP: SignedDuration = SignedDuration::from_hours(30 * 24);

/// `catalog.table_quality`: every minute, the tables that are due.
#[derive(Debug)]
pub struct QualityPass {
    store: Store,
    /// The last table of this run, and the first failure.
    run: Mutex<(Key, Option<StoreError>)>,
}

/// The jobs of this module.
#[must_use]
pub fn quality_work(store: &Store) -> [Arc<dyn Work>; 1] {
    [Arc::new(QualityPass::new(store.clone()))]
}

impl QualityPass {
    /// The job on `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            run: Mutex::default(),
        }
    }

    fn run_state(&self) -> std::sync::MutexGuard<'_, (Key, Option<StoreError>)> {
        self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let after = self.run_state().0;
        let keys = match due(tx, after, now).await {
            Ok(keys) => keys,
            Err(e) => {
                *self.run_state() = Default::default();
                return Err(e);
            }
        };
        if keys.is_empty() {
            let (_, failed) = std::mem::take(&mut *self.run_state());
            let old = self.delete_old(tx, now).await;
            return failed.map_or(old.map(|()| Step::Done), Err);
        }
        let started = Instant::now();
        for key in keys {
            let done = self.look(key, now).await;
            let mut run = self.run_state();
            if let Err(e) = done {
                run.1.get_or_insert(e);
            }
            run.0 = key;
            drop(run);
            if started.elapsed() >= STEP {
                break;
            }
        }
        Ok(Step::More)
    }

    /// Handles one table as of `now`: a load that ended is judged, then a table that is late gets its event. A table
    /// that is no longer due is left as it is.
    ///
    /// # Errors
    /// The database's; then nothing was written.
    pub async fn look(&self, key: Key, now: Timestamp) -> Result<(), StoreError> {
        let at = now.as_microsecond();
        let is_due = |time: Option<i64>| time.is_some_and(|time| time <= at);
        let mut tx = self.store.workspace(key.org, key.workspace).await?;
        let Some(mut state) = State::locked(&mut tx, key).await? else {
            return Ok(tx.rollback().await?);
        };
        if !is_due(state.late_after_at) && !is_due(state.load_closes_at) {
            return Ok(tx.rollback().await?);
        }
        let mut loads = Loads::read(&mut tx, key).await?;
        if is_due(state.load_closes_at) {
            loads.close(&mut tx, key, &mut state, at).await?;
            state.arm(&loads);
        }
        if is_due(state.late_after_at) {
            state.late_after_at = None;
            let all = loads.all();
            // A mute clears the time, so this is only for a row that something else wrote.
            let last = all.last().filter(|_| !state.muted);
            if let (Some(last), Some(interval)) = (last, median_interval(&all)) {
                let last = Timestamp::from_microsecond(last.last).map(|t| t.to_string());
                let figures = json!({
                    "last_commit_at": last.ok(),
                    "median_interval_seconds": interval / 1_000_000,
                    "late_after_seconds": late_after(interval) / 1_000_000,
                });
                fire(&mut tx, key, Finding::Late, at, &figures).await?;
            }
        }
        state.write(&mut tx, key).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deletes the events of tables that closed [`KEEP`] ago, workspace by workspace. What one run leaves, the next one
    /// takes, and a workspace that fails does not keep the others from their turn.
    async fn delete_old(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<(), StoreError> {
        let before = now.as_microsecond() - KEEP.as_secs() * 1_000_000;
        let started = Instant::now();
        let mut after = (Uuid::nil(), Uuid::nil());
        let mut failed = None;
        while started.elapsed() < STEP {
            let places: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT DISTINCT org_id, workspace_id FROM alert_events \
                 WHERE subject_kind = 'table' AND resolved_at < 'epoch'::timestamptz + $1 * interval '1 microsecond' \
                 AND (org_id, workspace_id) > ($2, $3) ORDER BY org_id, workspace_id LIMIT $4",
            )
            .bind(before)
            .bind(after.0)
            .bind(after.1)
            .bind(BATCH)
            .fetch_all(&mut **tx)
            .await?;
            let Some(last) = places.last() else {
                break;
            };
            after = *last;
            for (org, workspace) in places {
                if let Err(e) = self.delete_old_of(org, workspace, before).await {
                    failed.get_or_insert(e);
                }
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Deletes up to [`EVENTS`] events of one workspace that closed before `before`.
    async fn delete_old_of(
        &self,
        org: Uuid,
        workspace: Uuid,
        before: i64,
    ) -> Result<(), StoreError> {
        let mut tx = self.store.workspace(org, workspace).await?;
        sqlx::query(
            "DELETE FROM alert_events WHERE org_id = $1 AND workspace_id = $2 AND id IN \
             (SELECT id FROM alert_events WHERE org_id = $1 AND workspace_id = $2 AND subject_kind = 'table' \
              AND resolved_at < 'epoch'::timestamptz + $3 * interval '1 microsecond' LIMIT $4)",
        )
        .bind(org)
        .bind(workspace)
        .bind(before)
        .bind(EVENTS)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// The tables after `after` that are due at `now`.
async fn due(tx: &mut CrossOrgTx, after: Key, now: Timestamp) -> Result<Vec<Key>, StoreError> {
    sqlx::query("SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)")
        .execute(&mut **tx)
        .await?;
    let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id, workspace_id, table_id FROM table_quality_state \
         WHERE (late_after_at <= 'epoch'::timestamptz + $4 * interval '1 microsecond' \
                OR load_closes_at <= 'epoch'::timestamptz + $4 * interval '1 microsecond') \
         AND (org_id, workspace_id, table_id) > ($1, $2, $3) \
         ORDER BY org_id, workspace_id, table_id LIMIT $5",
    )
    .bind(after.org)
    .bind(after.workspace)
    .bind(after.table)
    .bind(now.as_microsecond())
    .bind(BATCH)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(org, workspace, table)| Key {
            org,
            workspace,
            table,
        })
        .collect())
}

impl Work for QualityPass {
    fn name(&self) -> &'static str {
        "catalog.table_quality"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn begin(&self) {
        *self.run_state() = Default::default();
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now))
    }
}

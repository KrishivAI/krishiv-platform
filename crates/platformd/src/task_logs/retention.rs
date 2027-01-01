// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The hourly work that deletes the logs of runs that ended longer ago than `[jobs] log_retention_days`.
//!
//! A run is taken once: `runs.logs_removed_at` says its logs are gone, and a repair clears it. The logs of an
//! organization with a legal hold stay while the hold does: the hold is read again under its lock, so one that is placed
//! while the work goes on is kept too. The run's row is locked while its folder is deleted, so a repair waits, and what
//! it writes is never taken. A run that got a file late (`runs.logs_late_at`) is passed over for an hour: the store may
//! still be at a write that was given up on.
//!
//! A folder that cannot be deleted is logged and tried again an hour later; it holds up no other run. When the failure
//! took [`SLOW`] or longer, the rest of its workspace waits for the next hour too, so that a store that hangs on one
//! workspace does not take the time of the others.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::volumes::hidden::WORKSPACE_SCHEMA;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::settings::share_holds;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

use super::{Files, SYSTEM_LOGS};
use crate::log_text::log_error;
use crate::volume_files::VolumeStore;

/// The work's name in the loop.
const NAME: &str = "jobs.run_logs";
/// How long a step begins new runs. With the longest delete ([`super::REMOVE_WITHIN`]) it stays under the loop's
/// lease.
const BUDGET: Duration = Duration::from_secs(5);
/// The runs read at a time.
const BATCH: i64 = 100;
/// A failed delete that took this long ends its workspace's turn.
const SLOW: Duration = Duration::from_secs(2);

/// One run whose logs are due.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct Due {
    org_id: Uuid,
    workspace_id: Uuid,
    id: Uuid,
    /// Postgres's own text of the time, for the cursor and the check under the lock.
    ended_at: String,
}

/// The housekeeping work that deletes old runs' logs.
#[derive(Debug)]
pub(crate) struct LogRetention {
    store: Store,
    files: Files,
    keep_days: u32,
    /// How long a step begins new runs ([`BUDGET`]).
    pub(super) budget: Duration,
    /// The runs read at a time ([`BATCH`]).
    pub(super) batch: i64,
    /// How long a failed delete takes that ends its workspace's turn ([`SLOW`]).
    pub(super) slow: Duration,
    /// The workspaces whose turn ended early in this pass.
    passed_over: Mutex<HashSet<Uuid>>,
    /// The last run a step took before its budget ended: the next step goes on after it.
    after: Mutex<Option<(String, Uuid)>>,
}

impl LogRetention {
    /// The work over every workspace of `store`; `None` for an install with no store for its volumes.
    pub(crate) fn new(
        store: &Store,
        volumes: Option<&VolumeStore>,
        keep_days: u32,
    ) -> Option<Self> {
        Some(Self::over(store, Files::of(volumes?), keep_days))
    }

    pub(super) fn over(store: &Store, files: Files, keep_days: u32) -> Self {
        Self {
            store: store.clone(),
            files,
            keep_days,
            budget: BUDGET,
            batch: BATCH,
            slow: SLOW,
            passed_over: Mutex::default(),
            after: Mutex::new(None),
        }
    }

    fn passed_over(&self) -> MutexGuard<'_, HashSet<Uuid>> {
        self.passed_over
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn cursor(&self, to: Option<(String, Uuid)>) -> Option<(String, Uuid)> {
        std::mem::replace(
            &mut *self.after.lock().unwrap_or_else(PoisonError::into_inner),
            to,
        )
    }

    pub(super) async fn due(
        &self,
        tx: &mut CrossOrgTx,
        now: Timestamp,
        after: Option<&(String, Uuid)>,
    ) -> Result<Vec<Due>, sqlx::Error> {
        let passed_over: Vec<Uuid> = self.passed_over().iter().copied().collect();
        sqlx::query_as(
            "SELECT r.org_id, r.workspace_id, r.id, r.ended_at::text AS ended_at FROM runs r \
             WHERE r.logs_removed_at IS NULL \
               AND (r.logs_late_at IS NULL OR r.logs_late_at < now() - interval '1 hour') \
               AND r.ended_at < to_timestamp($1::bigint / 1000000.0) - $2 * interval '1 day' \
               AND ($3::text IS NULL OR (r.ended_at, r.id) > ($3::timestamptz, $4::uuid)) \
               AND NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = r.org_id AND h.lifted_at IS NULL) \
               AND r.workspace_id <> ALL($6) \
             ORDER BY r.ended_at, r.id LIMIT $5",
        )
        .bind(now.as_microsecond())
        .bind(f64::from(self.keep_days))
        .bind(after.map(|(ended_at, _)| ended_at))
        .bind(after.map(|(_, id)| id))
        .bind(self.batch)
        .bind(passed_over)
        .fetch_all(&mut **tx)
        .await
    }

    /// Deletes the logs of `run` and marks it, unless a repair has it now or its organization has a hold.
    pub(super) async fn remove(&self, run: &Due) -> Result<(), StoreError> {
        let mut tx = self.store.workspace(run.org_id, run.workspace_id).await?;
        // The lock first: the next statement then sees every hold that was placed before it.
        share_holds(&mut tx, &run.org_id.to_string()).await?;
        let still: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM runs WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
               AND ended_at = $4::timestamptz AND logs_removed_at IS NULL \
               AND (logs_late_at IS NULL OR logs_late_at < now() - interval '1 hour') \
               AND NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) \
             FOR NO KEY UPDATE SKIP LOCKED",
        )
        .bind(run.org_id)
        .bind(run.workspace_id)
        .bind(run.id)
        .bind(&run.ended_at)
        .fetch_optional(&mut *tx)
        .await?;
        if still.is_none() {
            return Ok(());
        }
        // Whether or not the volume is in the trash: its files are there until it is purged.
        let volumes: Vec<String> = sqlx::query_scalar(
            "SELECT v.location FROM volumes v \
             JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
             JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
             WHERE v.org_id = $1 AND v.workspace_id = $2 \
               AND o.name = $3 AND o.kind = 'volume' AND s.name = $4 AND c.kind = 'system'",
        )
        .bind(run.org_id)
        .bind(run.workspace_id)
        .bind(SYSTEM_LOGS)
        .bind(WORKSPACE_SCHEMA)
        .fetch_all(&mut *tx)
        .await?;
        for volume in volumes {
            let folder = format!("{volume}jobs/{}/", run.id);
            let started = Instant::now();
            if let Err(e) = self.files.remove_run(&folder).await {
                log_error("task_log_remove", Some(&run.id.to_string()), &e);
                if started.elapsed() >= self.slow {
                    self.passed_over().insert(run.workspace_id);
                }
                return Ok(());
            }
        }
        sqlx::query(
            "UPDATE runs SET logs_removed_at = now() WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(run.org_id)
        .bind(run.workspace_id)
        .bind(run.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

impl Work for LogRetention {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn begin(&self) {
        self.cursor(None);
        self.passed_over().clear();
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let started = Instant::now();
            let mut after = self.cursor(None);
            loop {
                let due = match self.due(tx, now, after.as_ref()).await {
                    Ok(due) => due,
                    Err(e) => {
                        self.cursor(after);
                        return Err(e.into());
                    }
                };
                let read = due.len();
                for run in due {
                    // Its turn ended after this batch was read.
                    if self.passed_over().contains(&run.workspace_id) {
                        after = Some((run.ended_at, run.id));
                        continue;
                    }
                    if let Err(e) = self.remove(&run).await {
                        self.cursor(after);
                        return Err(e);
                    }
                    after = Some((run.ended_at, run.id));
                    if started.elapsed() >= self.budget {
                        self.cursor(after);
                        return Ok(Step::More);
                    }
                }
                if i64::try_from(read).unwrap_or(i64::MAX) < self.batch {
                    return Ok(Step::Done);
                }
            }
        })
    }
}

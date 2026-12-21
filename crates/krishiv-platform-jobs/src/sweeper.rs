// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Sweeper (the jobs specification, section 3): what no holder of a lease does.
//!
//! - **The run's timeout.** [`Sweeper::time_out`] ends every run that is `running` for longer than its job's
//!   `timeout_seconds`, one transaction per run; a run with a cancel asked is left to the cancel. The copy that holds an
//!   attempt of it finds its fence gone when it renews or starts the next statement, and stops.
//! - **The session closes still owed.** An ended attempt's engine session stays open when its holder died, or got no
//!   answer, between the attempt's end and the close. [`Sweeper::owed`] finds those; the loops close each with its kind's
//!   [`crate::loops::TaskRunner::stop`] and record it with [`Sweeper::closed`]. Until then the attempt's retry is not
//!   claimed.
//!
//! - **The failing schedule** (CG-2). [`Sweeper::pause_failing`] pauses a job whose last scheduled runs all failed, as
//!   many as its `pause_after_failures`. It counts the ended runs of the current version since the last resume: any run
//!   that succeeded ends the row, a manual run that failed, a cancelled and a skipped run do not count. It locks the job
//!   and then its triggers, as a pause by a person does; it is not part of the run's end, which holds the run.
//!
//! Every copy sweeps. Two that sweep at once end a run once, and a close can be repeated.
//!
//! - **The job computes** (C3). [`Sweeper::release_computes`] removes the compute made for a run once the run has
//!   ended or is gone, after the pass's closes; a close the engine did not confirm does not hold the removal. A run
//!   repaired between the check and the removal gets a new compute at its next placement.
//!
//! The reason `compute_gone` on an owed close is not written yet.

use std::time::Duration;

use krishiv_platform_api::placement::{ComputePlacement, HeldCompute};
use krishiv_platform_store::outbox::NewEvent;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{ApiError, JobId, PlatformId as _};
use serde_json::json;
use sqlx::Row as _;
use uuid::Uuid;

use crate::definition::PAUSE_AFTER_FAILURES;
use crate::model::TaskKind;
use crate::outcome;
use crate::reaper::{Work, work_of};
use crate::record;
use crate::scheduler::{Actor, HeldTx as _, Holder, attempt_key};

/// The error class of an attempt that ran when its run's timeout passed.
pub const RUN_TIMEOUT: &str = "KRISHIV_JOB_RUN_TIMEOUT";
/// How long the engine has to answer one close.
pub const CLOSE: Duration = Duration::from_secs(30);
/// Most computes one copy closes sessions on at a time.
pub const CLOSING: usize = 16;
/// Runs past their timeout read at a time; a pass reads on until none is left.
const PAGE: i64 = 200;
/// Most owed closes of one pass.
const OWED: i64 = 1000;
/// Most jobs one search for failing schedules reads at a time.
const FAILING_PAGE: i64 = 200;
// The jobs whose last scheduled runs all failed: `$1` is the default number, `n.most` the job's.
macro_rules! failing {
    () => {
        "FROM jobs j \
     JOIN job_versions v ON v.org_id = j.org_id AND v.workspace_id = j.workspace_id AND v.id = j.current_version_id \
     CROSS JOIN LATERAL (SELECT coalesce((v.definition->>'pause_after_failures')::bigint, $1) AS most) n \
     CROSS JOIN LATERAL ( \
         SELECT count(*) AS ended, bool_and(last.state <> 'succeeded') AS all_failed FROM ( \
             SELECT r.state FROM runs r \
             WHERE r.org_id = j.org_id AND r.workspace_id = j.workspace_id AND r.job_id = j.id \
               AND r.job_version_id = j.current_version_id AND r.ended_at IS NOT NULL \
               AND r.ended_at > coalesce(j.resumed_at, '-infinity') \
               AND (r.state = 'succeeded' \
                    OR (r.state IN ('failed', 'timed_out') AND r.trigger_kind <> 'manual')) \
             ORDER BY r.ended_at DESC LIMIT n.most) last) s \
     WHERE NOT j.paused AND n.most > 0 AND s.ended = n.most AND s.all_failed \
       AND EXISTS (SELECT 1 FROM job_triggers t WHERE t.org_id = j.org_id AND t.workspace_id = j.workspace_id \
                                                  AND t.job_id = j.id AND t.enabled)"
    };
}
/// The timeline's actor.
const ACTOR: Actor = Actor::Loop("jobs.sweeper");

/// One copy's Sweeper.
#[derive(Debug, Clone, Copy)]
pub struct Sweeper<'a> {
    /// The store.
    pub store: &'a Store,
    /// The task kinds this copy has a runner for; sessions of another kind are left to a copy that has one.
    pub kinds: &'a [TaskKind],
    /// Counts the runs that end.
    pub metrics: &'a Metrics,
}

/// What [`Sweeper::time_out`] did.
#[derive(Debug, Default)]
pub struct Pass {
    /// The runs it ended.
    pub timed_out: Vec<Uuid>,
    /// What failed, by run; the next pass tries those again.
    pub failed: Vec<(Uuid, StoreError)>,
    /// The search itself failed and ended the pass.
    pub search_failed: Option<StoreError>,
}

/// What [`Sweeper::pause_failing`] did.
#[derive(Debug, Default)]
pub struct Pauses {
    /// The jobs it paused.
    pub paused: Vec<Uuid>,
    /// What failed, by job; the next pass tries those again.
    pub failed: Vec<(Uuid, StoreError)>,
    /// The search itself failed and ended the pass.
    pub search_failed: Option<StoreError>,
}

/// What one pass over the job computes did.
#[derive(Debug, Default)]
pub struct Releases {
    /// The runs whose compute it removed.
    pub released: Vec<Uuid>,
    /// What failed, by run; the next pass tries those again.
    pub failed: Vec<(Uuid, ReleaseError)>,
    /// The computes were not listed and the pass ended.
    pub search_failed: Option<ApiError>,
}

/// Why one compute was not removed.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    /// The run's state was not read.
    #[error(transparent)]
    Run(#[from] StoreError),
    /// The compute manager did not remove it.
    #[error("the compute was not removed: {0:?}")]
    Compute(ApiError),
}

/// An ended attempt whose engine session is not recorded closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    /// The organization and workspace.
    pub holder: Holder,
    /// What the task ran.
    pub kind: TaskKind,
    /// The attempt and its session.
    pub work: Work,
}

impl Sweeper<'_> {
    /// Ends the runs of every organization that are past their timeout. It returns no `Result`: each end is committed
    /// on its own.
    pub async fn time_out(&self) -> Pass {
        let mut done = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let page = match self.overdue(after).await {
                Ok(page) => page,
                Err(error) => {
                    done.search_failed = Some(error);
                    return done;
                }
            };
            let Some((_, last)) = page.last() else {
                return done;
            };
            after = *last;
            for (holder, run) in page {
                match self.end(&holder, run).await {
                    Ok(true) => done.timed_out.push(run),
                    Ok(false) => {}
                    Err(error) => done.failed.push((run, error)),
                }
            }
        }
    }

    /// One page of the runs past their timeout, by id. A deleted job's runs have no version left and no timeout.
    async fn overdue(&self, after: Uuid) -> Result<Vec<(Holder, Uuid)>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(
            "SELECT r.org_id, r.workspace_id, r.id FROM runs r \
             JOIN job_versions v ON v.org_id = r.org_id AND v.workspace_id = r.workspace_id \
                                AND v.id = r.job_version_id \
             WHERE r.state = 'running' AND r.id > $1 \
               AND r.started_at + make_interval(secs => (v.definition->>'timeout_seconds')::float8) \
                   < clock_timestamp() \
             ORDER BY r.id LIMIT $2",
        )
        .bind(after)
        .bind(PAGE)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|row| {
                let holder = Holder {
                    org_id: row.try_get("org_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                };
                Ok((holder, row.try_get("id")?))
            })
            .collect()
    }

    /// Ends the run if it is still past its timeout; `false` when it is not.
    async fn end(&self, holder: &Holder, run: Uuid) -> Result<bool, StoreError> {
        let mut tx = holder.begin(self.store).await?;
        let end = outcome::time_out(&mut tx, holder, ACTOR, run, RUN_TIMEOUT).await?;
        tx.commit().await?;
        if let Some(end) = end {
            end.count(self.metrics);
        }
        Ok(end.is_some())
    }

    /// Removes the job computes whose run has ended or is gone. It returns no `Result`, as [`Sweeper::time_out`].
    pub async fn release_computes(&self, placement: &dyn ComputePlacement) -> Releases {
        let mut done = Releases::default();
        let held = match placement.held().await {
            Ok(held) => held,
            Err(error) => {
                done.search_failed = Some(error);
                return done;
            }
        };
        for compute in held {
            match self.release(placement, &compute).await {
                Ok(true) => done.released.push(compute.run_id),
                Ok(false) => {}
                Err(error) => done.failed.push((compute.run_id, error)),
            }
        }
        done
    }

    async fn release(
        &self,
        placement: &dyn ComputePlacement,
        compute: &HeldCompute,
    ) -> Result<bool, ReleaseError> {
        let mut tx = self
            .store
            .workspace(compute.org_id, compute.workspace_id)
            .await?;
        // The run's row stays locked while its compute is removed: a repair of the run waits, then asks for a
        // place again and gets a new compute, never the one being removed.
        let live: Option<bool> = sqlx::query_scalar(
            "SELECT state IN ('queued', 'waiting', 'running', 'cancelling') FROM runs \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
        )
        .bind(compute.org_id)
        .bind(compute.workspace_id)
        .bind(compute.run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(StoreError::from)?;
        if live == Some(true) {
            tx.rollback().await?;
            return Ok(false);
        }
        placement
            .release(compute)
            .await
            .map_err(ReleaseError::Compute)?;
        tx.rollback().await?;
        Ok(true)
    }

    /// Pauses the jobs of every organization whose schedule keeps failing. Like [`Sweeper::time_out`] it returns no
    /// `Result`: each pause is committed on its own.
    pub async fn pause_failing(&self) -> Pauses {
        let mut done = Pauses::default();
        let mut after = Uuid::nil();
        loop {
            let page = match self.failing(after).await {
                Ok(page) => page,
                Err(error) => {
                    done.search_failed = Some(error);
                    return done;
                }
            };
            let Some((_, last)) = page.last() else {
                return done;
            };
            after = *last;
            for (holder, job) in page {
                match self.pause(&holder, job).await {
                    Ok(true) => done.paused.push(job),
                    Ok(false) => {}
                    Err(error) => done.failed.push((job, error)),
                }
            }
        }
    }

    /// One page of the jobs to pause, by id.
    async fn failing(&self, after: Uuid) -> Result<Vec<(Holder, Uuid)>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(concat!(
            "SELECT j.org_id, j.workspace_id, j.id ",
            failing!(),
            " AND j.id > $2 ORDER BY j.id LIMIT $3"
        ))
        .bind(i64::from(PAUSE_AFTER_FAILURES))
        .bind(after)
        .bind(FAILING_PAGE)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|row| {
                let holder = Holder {
                    org_id: row.try_get("org_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                };
                Ok((holder, row.try_get("id")?))
            })
            .collect()
    }

    /// Pauses the job if its schedule still fails; `false` when it does not, or another writer holds it.
    async fn pause(&self, holder: &Holder, job: Uuid) -> Result<bool, StoreError> {
        let mut tx = holder.begin(self.store).await?;
        // Locked first and judged by a second statement, which sees a resume or a new version that just ended.
        let locked: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM jobs WHERE id = $1 FOR UPDATE SKIP LOCKED")
                .bind(job)
                .fetch_optional(&mut *tx)
                .await?;
        if locked.is_none() {
            tx.rollback().await?;
            return Ok(false);
        }
        let Some(row) = sqlx::query(concat!(
            "SELECT j.name, j.version, n.most ",
            failing!(),
            " AND j.id = $2"
        ))
        .bind(i64::from(PAUSE_AFTER_FAILURES))
        .bind(job)
        .fetch_optional(&mut *tx)
        .await?
        else {
            tx.rollback().await?;
            return Ok(false);
        };
        let name: String = row.try_get("name")?;
        let version: i64 = row.try_get("version")?;
        let failures: i64 = row.try_get("most")?;
        sqlx::query(
            "UPDATE jobs SET paused = true, version = version + 1, updated_at = now() WHERE id = $1",
        )
        .bind(job)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE job_triggers SET enabled = false, next_fire_at = NULL, updated_at = now() WHERE job_id = $1",
        )
        .bind(job)
        .execute(&mut *tx)
        .await?;
        record::auto_paused(&mut tx, job, &name, &failures.to_string()).await?;
        let data = json!({
            "job_id": JobId::from_uuid(job).to_string(),
            "reason": "consecutive_failures",
            "consecutive_failures": failures,
        });
        tx.append(&NewEvent {
            id: Uuid::now_v7(),
            kind: "job.paused".to_owned(),
            workspace_id: Some(holder.workspace_id),
            subject_type: "job".to_owned(),
            subject_id: job,
            seq: version + 1,
            actor: json!({ "system": "jobs.sweeper" }).to_string(),
            data: data.to_string(),
            schema: 1,
        })
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// The ended attempts of every organization whose session's close is owed, in random order and at most 1,000: a
    /// session that never closes does not keep the others from their turn. A lost attempt whose retry is held back is
    /// not among them: that close is the Reaper's ([`crate::reaper::Reaper::confirm`]).
    ///
    /// # Errors
    /// The database, or a stored value this release cannot read.
    pub async fn owed(&self) -> Result<Vec<Owed>, StoreError> {
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.as_str()).collect();
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(
            "SELECT org_id, workspace_id, run_id, task_key, repair_pass, attempt, task_kind, compute_id, \
                    engine_session_id AS open_session, query_ids, statement_index, executor_ref \
             FROM task_attempts a \
             WHERE engine_session_id IS NOT NULL AND session_closed_at IS NULL \
               AND state NOT IN ('pending', 'waiting', 'running') AND task_kind = ANY($1) \
               AND NOT EXISTS (SELECT 1 FROM task_attempts n \
                               WHERE n.org_id = a.org_id AND n.workspace_id = a.workspace_id AND n.run_id = a.run_id \
                                 AND n.task_key = a.task_key AND n.repair_pass = a.repair_pass \
                                 AND n.attempt = a.attempt + 1 AND n.state = 'waiting') \
             ORDER BY random() LIMIT $2",
        )
        .bind(kinds)
        .bind(OWED)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut owed = Vec::with_capacity(rows.len());
        for row in rows {
            // The search asked for known kinds only.
            let Some(kind) = TaskKind::parse(&row.try_get::<String, _>("task_kind")?) else {
                continue;
            };
            owed.push(Owed {
                holder: Holder {
                    org_id: row.try_get("org_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                },
                kind,
                work: work_of(attempt_key(&row)?, &row)?,
            });
        }
        Ok(owed)
    }

    /// Records that the session of `owed` is confirmed closed; its attempt's retry is then Dispatch's to claim.
    ///
    /// # Errors
    /// The database.
    pub async fn closed(&self, owed: &Owed) -> Result<(), StoreError> {
        let mut tx = owed.holder.begin(self.store).await?;
        outcome::session_closed(
            &mut tx,
            &owed.holder,
            &owed.work.attempt,
            owed.work.open_session,
        )
        .await?;
        tx.commit().await
    }
}

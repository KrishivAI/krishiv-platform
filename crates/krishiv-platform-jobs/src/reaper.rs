// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Reaper's writes: the take-over of attempts whose lease lapsed, the end of
//! one whose work is gone, and the hold of its retry until the old work is confirmed gone.
//!
//! **A lapsed lease is taken over, not failed.** [`Reaper::pass`] finds the lapsed attempts of every organization with
//! no holder set and takes them in one transaction per holder, runs locked before attempts, each with its whole
//! predicate repeated: a renewal that races it wins or loses as a whole. What the new holder then does is in
//! [`Taken`]:
//! - [`Taken::Watch`], a `running` attempt: go on watching its work by the stored ids. The attempt is an executor's
//!   again, so its renewal and outcome are [`crate::executor::Executor`]'s. Only when the work cannot be found does the
//!   holder call [`Reaper::work_gone`].
//! - [`Taken::Confirm`], a `waiting` retry whose holder died: stop the **earlier** attempt's work again (a cancel, a
//!   close and a destroy can be repeated) and report with [`Reaper::confirm`].
//!
//! **A retry of work that was lost waits.** [`Reaper::work_gone`] ends the attempt and, in the same commit, leaves its
//! retry `waiting` (`compute_unreachable`) under this copy's lease. The timeline shows the retry's `pending` row only; the
//! hold is read from the attempt itself. [`Reaper::confirm`] renews that lease while the old
//! work may still run, and hands the retry to Dispatch once it cannot. A copy that dies in between leaves a lapsed lease
//! on the `waiting` row, which the next pass takes over, so no retry is lost and none is made twice.

use std::collections::HashMap;

use krishiv_platform_api::task_session::EngineSession;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use serde_json::json;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::executor::engine_session;
use crate::model::{AttemptState, TaskKind, WaitReason};
use crate::outcome::{self, End, Failure};
use crate::scheduler::{
    Actor, AttemptKey, AttemptLease, Holder, LEASE, RUN_READY, STATEMENT_ENDED, attempt_key, event,
    stored,
};

/// Lapsed attempts read at a time; a pass reads on until none is left or its slots are used.
const PAGE: i64 = 200;
/// The timeline's actor.
const ACTOR: Actor = Actor::Loop("jobs.reaper");

/// One copy's Reaper.
#[derive(Debug, Clone, Copy)]
pub struct Reaper<'a> {
    /// The store.
    pub store: &'a Store,
    /// This copy, the `lease_owner` of what it takes over.
    pub copy: Uuid,
    /// The task kinds this copy has an executor for; attempts of another kind are left to a copy that has one.
    pub kinds: &'a [TaskKind],
    /// Counts what is taken over and the runs that end.
    pub metrics: &'a Metrics,
}

/// What an attempt left behind: the ids its work is found, watched and stopped by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    /// The attempt.
    pub attempt: AttemptKey,
    /// The lease under which the work is watched or stopped: the attempt's own, or that of the retry that waits for it.
    /// `None` for an attempt that is over and has no retry waiting.
    pub lease: Option<AttemptLease>,
    /// Its compute.
    pub compute_id: Option<Uuid>,
    /// Its engine session, unless the close is recorded already.
    pub open_session: Option<Uuid>,
    /// The engine's side of that session; `None` when no statement of the attempt was sent.
    pub engine: Option<EngineSession>,
    /// The engine queries it started.
    pub query_ids: Vec<String>,
    /// The SQL statement it started last, from 0.
    pub statement_index: Option<i32>,
    /// The executor's own id of the work.
    pub executor_ref: Option<String>,
    /// Its holder drives it no more, for certain: work that is not there now does not start later.
    pub let_go: bool,
}

/// A retry this copy holds back until `work`, the earlier attempt's, is confirmed gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    /// The organization and workspace.
    pub holder: Holder,
    /// The retry.
    pub retry: AttemptKey,
    /// What the task runs.
    pub kind: TaskKind,
    /// The fence of this hold.
    pub lease_epoch: i64,
    /// What to stop.
    pub work: Work,
}

/// An attempt this copy took over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// A running attempt: watch its work, as the executor that holds `claim`.
    Watch {
        /// The attempt under its new fence, with the engine session it had.
        claim: Claim,
        /// What it runs.
        work: Work,
    },
    /// A retry held back by a copy that died: finish the confirmation.
    Confirm(Confirm),
}

/// What a pass did.
#[derive(Debug, Default)]
pub struct Pass {
    /// What this copy now holds, the longest lapsed first.
    pub taken: Vec<Taken>,
    /// What failed, by holder; those attempts stay lapsed and the next pass tries them again.
    pub failed: Vec<(Holder, StoreError)>,
    /// The search itself failed and ended the pass; `taken` still holds what was taken before.
    pub search_failed: Option<StoreError>,
}

/// The answer of [`Reaper::work_gone`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gone {
    /// The attempt ended and its retry waits for this copy's confirmation.
    Retry(Box<Confirm>),
    /// The attempt ended and no retry follows.
    Ended,
    /// The attempt ended before or another copy holds it; nothing is written.
    TakenOver,
}

/// The answer of [`Reaper::confirm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmed {
    /// The old work may still run: the hold is renewed for another [`LEASE`].
    Waiting,
    /// The retry is Dispatch's to claim.
    Ready,
    /// The run is cancelled or over, and the retry ended `cancelled`.
    Cancelled,
    /// Another copy holds the retry, or it ended; nothing is written.
    TakenOver,
}

/// A place in the lapsed attempts' order.
#[derive(Debug, Clone)]
struct Cursor {
    lapsed_us: i64,
    attempt: AttemptKey,
}

/// A lapsed attempt as the search saw it.
#[derive(Debug)]
struct Candidate {
    attempt: AttemptKey,
    lease_epoch: i64,
}

impl Reaper<'_> {
    /// Takes over the attempts whose lease lapsed, at most `free_slots`: the rest wait for a copy with room. It returns
    /// no `Result`: a take-over is committed holder by holder, and those made before an error must still be watched.
    pub async fn pass(&self, free_slots: usize) -> Pass {
        let mut done = Pass::default();
        // One cutoff for the pass: a lease taken over here that lapses again waits for the next pass, so a slow
        // pass does not hand out the same attempt twice.
        let cutoff_us = match self.now_us().await {
            Ok(now) => now,
            Err(error) => {
                done.search_failed = Some(error);
                return done;
            }
        };
        let mut after: Option<Cursor> = None;
        while done.taken.len() < free_slots {
            let (page, last) = match self.lapsed(after.as_ref(), cutoff_us).await {
                Ok(Some(found)) => found,
                Ok(None) => break,
                Err(error) => {
                    done.search_failed = Some(error);
                    break;
                }
            };
            after = Some(last);
            for (holder, mut candidates) in page {
                candidates.truncate(free_slots - done.taken.len());
                if candidates.is_empty() {
                    break;
                }
                match self.take(&holder, &candidates).await {
                    Ok(taken) => {
                        self.metrics.job_leases_taken_over(taken.len());
                        done.taken.extend(taken);
                    }
                    Err(error) => done.failed.push((holder, error)),
                }
            }
        }
        done
    }

    /// The database's time, in microseconds.
    async fn now_us(&self) -> Result<i64, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let now =
            sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(now)
    }

    /// One page of the lapsed attempts of every organization, by holder in the order of each one's first, and where it
    /// ended; `None` past the last.
    async fn lapsed(
        &self,
        after: Option<&Cursor>,
        cutoff_us: i64,
    ) -> Result<Option<(Vec<(Holder, Vec<Candidate>)>, Cursor)>, StoreError> {
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.as_str()).collect();
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(
            "SELECT * FROM ( \
                SELECT org_id, workspace_id, run_id, task_key, repair_pass, attempt, lease_epoch, \
                       (extract(epoch FROM lease_expires_at) * 1000000)::bigint AS lapsed_us \
                FROM task_attempts \
                WHERE state IN ('running', 'waiting') AND lease_expires_at < to_timestamp($8::bigint / 1000000.0) \
                  AND task_kind = ANY($1)) lapsed \
             WHERE (lapsed_us, run_id, task_key, repair_pass, attempt) > ($2, $3, $4, $5, $6) \
             ORDER BY lapsed_us, run_id, task_key, repair_pass, attempt LIMIT $7",
        )
        .bind(kinds)
        .bind(after.map_or(i64::MIN, |c| c.lapsed_us))
        .bind(after.map_or(Uuid::nil(), |c| c.attempt.run_id))
        .bind(after.map_or("", |c| c.attempt.task_key.as_str()))
        .bind(after.map_or(0, |c| stored(c.attempt.repair_pass)))
        .bind(after.map_or(0, |c| stored(c.attempt.attempt)))
        .bind(PAGE)
        .bind(cutoff_us)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut last = None;
        let mut page: Vec<(Holder, Vec<Candidate>)> = Vec::new();
        let mut place: HashMap<Holder, usize> = HashMap::new();
        for row in rows {
            let attempt = attempt_key(&row)?;
            last = Some(Cursor {
                lapsed_us: row.try_get("lapsed_us")?,
                attempt: attempt.clone(),
            });
            let holder = Holder {
                org_id: row.try_get("org_id")?,
                workspace_id: row.try_get("workspace_id")?,
            };
            let at = *place.entry(holder).or_insert_with(|| {
                page.push((holder, Vec::new()));
                page.len() - 1
            });
            page[at].1.push(Candidate {
                attempt,
                lease_epoch: row.try_get("lease_epoch")?,
            });
        }
        Ok(last.map(|last| (page, last)))
    }

    /// Takes over one holder's `candidates` that are still lapsed, in one transaction. A run locked by someone else is
    /// left to the next pass.
    async fn take(
        &self,
        holder: &Holder,
        candidates: &[Candidate],
    ) -> Result<Vec<Taken>, StoreError> {
        let mut tx = holder.begin(self.store).await?;
        let ids: Vec<Uuid> = candidates.iter().map(|c| c.attempt.run_id).collect();
        let runs: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = ANY($1) ORDER BY id \
             FOR UPDATE SKIP LOCKED",
        )
        .bind(ids)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut taken = Vec::new();
        for candidate in candidates {
            let key = &candidate.attempt;
            if !runs.contains(&key.run_id) {
                continue;
            }
            let row = sqlx::query(
                "UPDATE task_attempts SET lease_owner = $5, lease_epoch = lease_epoch + 1, \
                                          lease_expires_at = clock_timestamp() + make_interval(secs => $7) \
                 WHERE org_id = $8 AND workspace_id = $9 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
                   AND attempt = $4 AND state IN ('running', 'waiting') AND lease_epoch = $6 AND lease_expires_at < clock_timestamp() \
                 RETURNING state, task_kind, job_version_id, compute_id, engine_session_id, lease_epoch",
            )
            .bind(key.run_id)
            .bind(&key.task_key)
            .bind(stored(key.repair_pass))
            .bind(stored(key.attempt))
            .bind(self.copy)
            .bind(candidate.lease_epoch)
            .bind(LEASE.as_secs_f64())
            .bind(holder.org_id)
            .bind(holder.workspace_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(row) = row else { continue };
            // The search asked for known kinds only.
            let Some(kind) = TaskKind::parse(&row.try_get::<String, _>("task_kind")?) else {
                continue;
            };
            let lease_epoch = row.try_get("lease_epoch")?;
            if row.try_get::<String, _>("state")? == AttemptState::Waiting.as_str() {
                let earlier = AttemptKey {
                    attempt: key.attempt.saturating_sub(1),
                    ..key.clone()
                };
                taken.push(Taken::Confirm(Confirm {
                    holder: *holder,
                    retry: key.clone(),
                    kind,
                    lease_epoch,
                    work: work(&mut tx, holder, &earlier, lease_of(key, lease_epoch)).await?,
                }));
                continue;
            }
            taken.push(Taken::Watch {
                claim: Claim {
                    holder: *holder,
                    attempt: key.clone(),
                    lease_epoch,
                    kind,
                    job_version_id: row.try_get("job_version_id")?,
                    compute_id: row.try_get("compute_id")?,
                    engine_session_id: row.try_get("engine_session_id")?,
                },
                work: work(&mut tx, holder, key, lease_of(key, lease_epoch)).await?,
            });
        }
        tx.commit().await?;
        Ok(taken)
    }

    /// Ends the attempt of `claim`, whose work cannot be found (`why`): `lost`, which uses none of the task's retries,
    /// when no SQL statement of it was sent; else `failed`. A statement whose end is not known allows no retry at all.
    /// The retry, if one follows, waits for [`Reaper::confirm`].
    ///
    /// With [`Gone::Ended`] the attempt's engine session is still to be closed ([`crate::executor::Executor::session_closed`]).
    ///
    /// # Errors
    /// The database, or a stored value this release cannot read. Nothing is written then, and the caller may repeat it.
    pub async fn work_gone(&self, claim: &Claim, why: Failure) -> Result<Gone, StoreError> {
        let key = &claim.attempt;
        let mut tx = claim.holder.begin(self.store).await?;
        let Some(run) = outcome::lock_run(&mut tx, &claim.holder, key.run_id).await? else {
            tx.rollback().await?;
            return Ok(Gone::TakenOver);
        };
        if !self
            .holds(
                &mut tx,
                &claim.holder,
                key,
                AttemptState::Running,
                claim.lease_epoch,
            )
            .await?
        {
            tx.rollback().await?;
            return Ok(Gone::TakenOver);
        }
        let end = if statement_ended(&mut tx, &claim.holder, key).await? {
            End::Failed(why)
        } else {
            End::Lost(why)
        };
        let written =
            outcome::write(&mut tx, &claim.holder, ACTOR, &run, key, claim.kind, &end).await?;
        let Some(retry) = written.retry else {
            tx.commit().await?;
            if let Some(end) = written.run_end {
                end.count(self.metrics);
            }
            return Ok(Gone::Ended);
        };
        let lease_epoch = sqlx::query_scalar(
            "UPDATE task_attempts SET state = $5, wait_reason = $6, lease_owner = $7, lease_epoch = lease_epoch + 1, \
                                      lease_expires_at = clock_timestamp() + make_interval(secs => $8) \
             WHERE org_id = $9 AND workspace_id = $10 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4 RETURNING lease_epoch",
        )
        .bind(retry.run_id)
        .bind(&retry.task_key)
        .bind(stored(retry.repair_pass))
        .bind(stored(retry.attempt))
        .bind(AttemptState::Waiting.as_str())
        .bind(WaitReason::ComputeUnreachable.as_str())
        .bind(self.copy)
        .bind(LEASE.as_secs_f64())
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        let work = work(&mut tx, &claim.holder, key, lease_of(&retry, lease_epoch)).await?;
        tx.commit().await?;
        Ok(Gone::Retry(Box::new(Confirm {
            holder: claim.holder,
            retry,
            kind: claim.kind,
            lease_epoch,
            work,
        })))
    }

    /// Reports on the work of `confirm`. `gone`: every query of it is cancelled, its session closed, its executor's
    /// work stopped and its sandbox destroyed, each one confirmed; the retry goes to Dispatch. Not `gone`: the hold is
    /// renewed, to be called again within [`crate::scheduler::RENEW_EVERY`]. Either way a run that is cancelled or over
    /// ends the retry, so an unreachable compute does not hold a cancel up.
    ///
    /// # Errors
    /// The database, or a stored value this release cannot read. Nothing is written then, and the caller may repeat it.
    pub async fn confirm(&self, confirm: &Confirm, gone: bool) -> Result<Confirmed, StoreError> {
        let key = &confirm.retry;
        let mut tx = confirm.holder.begin(self.store).await?;
        let Some(run) = outcome::lock_run(&mut tx, &confirm.holder, key.run_id).await? else {
            tx.rollback().await?;
            return Ok(Confirmed::TakenOver);
        };
        if !self
            .holds(
                &mut tx,
                &confirm.holder,
                key,
                AttemptState::Waiting,
                confirm.lease_epoch,
            )
            .await?
        {
            tx.rollback().await?;
            return Ok(Confirmed::TakenOver);
        }
        let sandbox = matches!(confirm.kind, TaskKind::Python | TaskKind::Container)
            && confirm.work.executor_ref.is_some();
        if gone && (confirm.work.open_session.is_some() || sandbox) {
            let old = &confirm.work.attempt;
            sqlx::query(
                "UPDATE task_attempts SET session_closed_at = now() \
                 WHERE org_id = $5 AND workspace_id = $6 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
                   AND attempt = $4 AND session_closed_at IS NULL",
            )
            .bind(old.run_id)
            .bind(&old.task_key)
            .bind(stored(old.repair_pass))
            .bind(stored(old.attempt))
            .bind(confirm.holder.org_id)
            .bind(confirm.holder.workspace_id)
            .execute(&mut *tx)
            .await?;
        }
        let mut run_end = None;
        let answer = if run.stopped() {
            let written = outcome::write(
                &mut tx,
                &confirm.holder,
                ACTOR,
                &run,
                key,
                confirm.kind,
                &End::Cancelled,
            )
            .await?;
            run_end = written.run_end;
            Confirmed::Cancelled
        } else if gone {
            self.ready(&mut tx, &confirm.holder, key).await?;
            Confirmed::Ready
        } else {
            sqlx::query(
                "UPDATE task_attempts SET lease_expires_at = clock_timestamp() + make_interval(secs => $5) \
                 WHERE org_id = $6 AND workspace_id = $7 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
                   AND attempt = $4",
            )
            .bind(key.run_id)
            .bind(&key.task_key)
            .bind(stored(key.repair_pass))
            .bind(stored(key.attempt))
            .bind(LEASE.as_secs_f64())
            .bind(confirm.holder.org_id)
            .bind(confirm.holder.workspace_id)
            .execute(&mut *tx)
            .await?;
            Confirmed::Waiting
        };
        tx.commit().await?;
        if let Some(end) = run_end {
            end.count(self.metrics);
        }
        Ok(answer)
    }

    /// Hands a held retry to Dispatch. The epoch stays, so the claim that follows raises it past this hold's fence.
    async fn ready(
        &self,
        tx: &mut CrossOrgTx,
        holder: &Holder,
        key: &AttemptKey,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE task_attempts SET state = $5, wait_reason = NULL, lease_owner = NULL, lease_expires_at = NULL \
             WHERE org_id = $6 AND workspace_id = $7 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(AttemptState::Pending.as_str())
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .execute(&mut **tx)
        .await?;
        let detail = json!({
            "state": AttemptState::Pending.as_str(),
            "task_key": key.task_key,
            "repair_pass": key.repair_pass,
            "attempt": key.attempt,
        });
        event(tx, holder, ACTOR, key.run_id, "task_attempt.state", detail).await?;
        sqlx::query("SELECT pg_notify($1, '')")
            .bind(RUN_READY)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Locks the attempt and answers whether it is in `state` under this copy's fence.
    async fn holds(
        &self,
        tx: &mut CrossOrgTx,
        holder: &Holder,
        key: &AttemptKey,
        state: AttemptState,
        lease_epoch: i64,
    ) -> Result<bool, StoreError> {
        let held = sqlx::query(
            "SELECT 1 FROM task_attempts \
             WHERE org_id = $8 AND workspace_id = $9 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4 AND state = $5 AND lease_owner = $6 AND lease_epoch = $7 FOR UPDATE",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(state.as_str())
        .bind(self.copy)
        .bind(lease_epoch)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(held.is_some())
    }
}

/// Whether a SQL statement of the attempt has a recorded outcome: a later one was started, or the timeline says so.
async fn statement_ended(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    key: &AttemptKey,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(a.statement_index, 0) > 0 OR EXISTS ( \
                SELECT 1 FROM job_run_events e WHERE e.org_id = a.org_id AND e.workspace_id = a.workspace_id \
                  AND e.run_id = a.run_id AND e.kind = $5 \
                  AND e.detail->>'task_key' = a.task_key AND (e.detail->>'repair_pass')::int = a.repair_pass \
                  AND (e.detail->>'attempt')::int = a.attempt) \
         FROM task_attempts a \
         WHERE a.org_id = $6 AND a.workspace_id = $7 AND a.run_id = $1 AND a.task_key = $2 AND a.repair_pass = $3 \
           AND a.attempt = $4",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(STATEMENT_ENDED)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?)
}

/// What the attempt left behind.
async fn work(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    key: &AttemptKey,
    lease: AttemptLease,
) -> Result<Work, StoreError> {
    let row: PgRow = sqlx::query(
        "SELECT compute_id, CASE WHEN session_closed_at IS NULL THEN engine_session_id END AS open_session, \
                engine_server_session_id, engine_member_id, query_ids, statement_index, executor_ref, \
                true AS let_go \
         FROM task_attempts \
         WHERE org_id = $5 AND workspace_id = $6 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
           AND attempt = $4",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    work_of(key.clone(), Some(lease), &row)
}

fn lease_of(attempt: &AttemptKey, epoch: i64) -> AttemptLease {
    AttemptLease {
        attempt: attempt.clone(),
        epoch,
    }
}

/// The work of `attempt` from a row with its columns and the session's as `open_session`.
pub(crate) fn work_of(
    attempt: AttemptKey,
    lease: Option<AttemptLease>,
    row: &PgRow,
) -> Result<Work, StoreError> {
    Ok(Work {
        attempt,
        lease,
        compute_id: row.try_get("compute_id")?,
        open_session: row.try_get("open_session")?,
        engine: engine_session(row)?,
        query_ids: row.try_get("query_ids")?,
        statement_index: row.try_get("statement_index")?,
        executor_ref: row.try_get("executor_ref")?,
        let_go: row.try_get("let_go")?,
    })
}

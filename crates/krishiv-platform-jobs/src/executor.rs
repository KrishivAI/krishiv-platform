// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an executor writes for the attempt it holds: the lease renewal, the outcome transaction and the close of the attempt's engine session.
//!
//! Every write is a tenant transaction of the attempt's holder, fenced by the copy and the claim's `lease_epoch`. A
//! fence that matches no row answers [`Lease::TakenOver`] or [`Ended::TakenOver`]: the executor stops there and writes
//! nothing more, and it cancels nothing, because the work belongs to the new holder.
//!
//! **The outcome transaction** ([`Executor::end`]) locks the run, writes the attempt's outcome and then does the
//! run-level half ([`crate::outcome`]): the retry, the attempts of the tasks that became due, and the run's end.

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_api::task_session::EngineSession;
use krishiv_platform_store::records::job_query::{self, QueryKey, Work};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use serde_json::json;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::definition::{ITEM_PARAMETER, Items, split_item_key};
use crate::dispatch::Claim;
use crate::model::AttemptState;
use crate::outcome::{self, End, LockedRun};
use crate::scheduler::{Actor, AttemptKey, Holder, LEASE, STATEMENT_ENDED, event, stored};
use crate::sweeper::RUN_TIMEOUT;

/// The timeline's actor.
const ACTOR: Actor = Actor::Loop(EXECUTOR);
const EXECUTOR: &str = "jobs.executor";

/// One copy's writes for the attempts it holds.
#[derive(Debug, Clone, Copy)]
pub struct Executor<'a> {
    /// The store.
    pub store: &'a Store,
    /// This copy, the `lease_owner` its claims were made with.
    pub copy: Uuid,
    /// Counts the runs that end.
    pub metrics: &'a Metrics,
}

/// The answer of a renewal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lease {
    /// The lease runs for another [`LEASE`].
    Held,
    /// The lease is renewed, and the run is to be cancelled: stop the work and end the attempt `cancelled`.
    CancelRequested,
    /// The attempt ended or another copy holds it.
    TakenOver,
}

/// The answer of the outcome transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The outcome is written.
    Written,
    /// The attempt ended or another copy holds it; nothing is written.
    TakenOver,
}

/// A statement of a SQL task's attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Statement {
    /// Its place in the task, from 0.
    pub(crate) index: usize,
    /// Its query id.
    pub(crate) query_id: String,
    /// Why it failed.
    pub(crate) error_class: Option<String>,
}

impl Statement {
    fn index(&self) -> i32 {
        i32::try_from(self.index).unwrap_or(i32::MAX)
    }
}

/// What a holder of an attempt starts from.
#[derive(Debug)]
pub(crate) struct Started {
    /// The job, and its definition with it, is gone: there is nothing to run.
    pub(crate) deleted: bool,
    pub(crate) job_id: Uuid,
    pub(crate) run_as: Uuid,
    pub(crate) parameters: BTreeMap<String, String>,
    pub(crate) statements: Vec<String>,
    /// A `python` task's file.
    pub(crate) file: Option<String>,
    /// The SHA-256 that file had when the job's version was saved.
    pub(crate) file_sha256: Option<String>,
    /// A `container` task's image, pinned by digest.
    pub(crate) image: Option<String>,
    /// A `container` task's program and arguments.
    pub(crate) command: Vec<String>,
    /// A `run_job` task's job, by id or name.
    pub(crate) job: Option<String>,
    /// A `run_job` task's parameters for the run it starts.
    pub(crate) task_parameters: BTreeMap<String, String>,
    /// The item of a `for_each` attempt; it is the parameter `item` in `parameters` too.
    pub(crate) item: Option<String>,
    /// The last statement's result is kept.
    pub(crate) capture_result: bool,
    /// The run-as principal is a service principal.
    pub(crate) service: bool,
    /// What runs the attempt outside this copy: the id of a task's sandbox, or of a `run_job`
    /// task's run.
    pub(crate) executor_ref: Option<String>,
    pub(crate) timeout: Option<Duration>,
    /// When the run's timeout passes, counted from the attempt's start: zero when it had passed by then; `None` when
    /// the run has none.
    pub(crate) run_limit: Option<Duration>,
    /// How long the attempt runs already.
    pub(crate) running_for: Duration,
    /// [`crate::held::now`] taken just before the read of `running_for` was sent: never later than the database
    /// sampled it, so a deadline from it does not pass the timeout, and after the transaction's other reads, so their
    /// time is not taken off the statements' share.
    pub(crate) asked: Duration,
    /// The same clock just after that answer came: never earlier than the sample, so what is added to `running_for`
    /// from here on is never more than the attempt ran.
    pub(crate) answered: Duration,
    /// The query ids of the statements started so far, in their order.
    pub(crate) query_ids: Vec<String>,
    /// The engine's side of the session, stored before the first statement.
    pub(crate) engine: Option<EngineSession>,
    /// How many statements have a recorded outcome; all of them succeeded, or the attempt would be over.
    pub(crate) ended: usize,
}

/// The answer of [`Executor::time_out_run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunTimeout {
    /// The run and the attempt are written as timed out.
    Ended,
    /// The run is being cancelled, or is over.
    Stopped,
    /// The timeout has not passed yet.
    NotYet,
    /// Another copy holds the attempt, or it is over.
    TakenOver,
}

/// How long an attempt ran when the database looked, which it did between `sent` and `answered`, times of
/// [`crate::held::now`].
#[derive(Debug)]
pub(crate) struct Asked {
    pub(crate) running_for: Duration,
    pub(crate) sent: Duration,
    pub(crate) answered: Duration,
}

impl Executor<'_> {
    pub(crate) async fn begin(&self, claim: &Claim) -> Result<TenantTx, StoreError> {
        let holder = &claim.holder;
        self.store
            .workspace(holder.org_id, holder.workspace_id)
            .await
    }

    /// Renews the lease of `claim` and reads the run's cancel mark. It takes no lock on the run.
    ///
    /// # Errors
    /// The database.
    pub async fn renew(&self, claim: &Claim) -> Result<Lease, StoreError> {
        self.hold(claim, None).await
    }

    /// [`Executor::renew`]; with `statement`, the same write stores that it starts, with its query id, and
    /// writes the query's row in the workspace's live queries ([`job_query`]). A repeat for a statement stored before
    /// changes nothing but the lease.
    pub(crate) async fn hold(
        &self,
        claim: &Claim,
        statement: Option<&Statement>,
    ) -> Result<Lease, StoreError> {
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        let held: Option<(bool, Uuid, Uuid)> = sqlx::query_as(
            "UPDATE task_attempts a SET lease_expires_at = clock_timestamp() + make_interval(secs => $7), \
                    statement_index = coalesce($8, a.statement_index), \
                    query_ids = CASE WHEN $9 = ANY(a.query_ids) THEN a.query_ids \
                                     ELSE a.query_ids || array_remove(ARRAY[$9::text], NULL) END \
             FROM runs r \
             WHERE a.org_id = $10 AND a.workspace_id = $11 AND a.run_id = $1 AND a.task_key = $2 AND a.repair_pass = $3 \
               AND a.attempt = $4 \
               AND a.state = 'running' AND a.lease_owner = $5 AND a.lease_epoch = $6 \
               AND r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
             RETURNING r.cancel_requested_at IS NOT NULL, r.job_id, r.run_as_principal",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(self.copy)
        .bind(claim.lease_epoch)
        .bind(LEASE.as_secs_f64())
        .bind(statement.map(Statement::index))
        .bind(statement.map(|s| s.query_id.as_str()))
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        let lease = match held {
            None => Lease::TakenOver,
            Some((true, ..)) => Lease::CancelRequested,
            Some((false, job_id, run_as)) => {
                // Only now: a statement that is not submitted is no query.
                if let (Some(statement), Some(session)) = (statement, claim.engine_session_id) {
                    let query = QueryKey {
                        org_id: claim.holder.org_id,
                        workspace_id: claim.holder.workspace_id,
                        compute_id: claim.compute_id.to_string(),
                        session_id: session.to_string(),
                        query_id: statement.query_id.clone(),
                    };
                    let work = Work {
                        job_id,
                        run_id: key.run_id,
                        task_key: &key.task_key,
                        run_as,
                    };
                    job_query::queued(&mut tx, &query, work, EXECUTOR).await?;
                }
                Lease::Held
            }
        };
        tx.commit().await?;
        Ok(lease)
    }

    /// Stores what the engine answered to the open of the attempt's session. Every statement is marked after it.
    pub(crate) async fn opened(
        &self,
        claim: &Claim,
        engine: &EngineSession,
    ) -> Result<Ended, StoreError> {
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        if self.fence(&mut tx, claim).await?.is_none() {
            tx.rollback().await?;
            return Ok(Ended::TakenOver);
        }
        sqlx::query(
            "UPDATE task_attempts SET engine_server_session_id = $5, engine_member_id = $6 \
             WHERE org_id = $7 AND workspace_id = $8 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(&engine.server_id)
        .bind(engine.member_id)
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ended::Written)
    }

    /// What the attempt of `claim` runs and how far it came.
    pub(crate) async fn started(&self, claim: &Claim) -> Result<Started, StoreError> {
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        let definition = outcome::definition(&mut tx, &claim.holder, claim.job_version_id).await?;
        let run_timeout = definition.as_ref().and_then(|d| d.timeout_seconds);
        let (task, item) = match definition {
            None => (None, None),
            Some(d) => match split_item_key(&key.task_key) {
                None => (d.tasks.into_iter().find(|t| t.key == key.task_key), None),
                Some((name, n)) => {
                    let parent = d.tasks.into_iter().find(|t| t.key == name);
                    let items = match parent.as_ref().and_then(|t| t.items.as_ref()) {
                        Some(Items::List(items)) => Some(items.clone()),
                        Some(Items::Value(from)) => {
                            outcome::list_value(&mut tx, &claim.holder, key.run_id, from).await?
                        }
                        None => None,
                    };
                    let item = items.and_then(|items| items.into_iter().nth(n));
                    let nested = parent.and_then(|t| Some((*t.task?, t.key)));
                    // Without its item there is nothing to run.
                    match (nested, item) {
                        (Some((nested, key)), Some(item)) => {
                            (Some(nested.into_task(key)), Some(item))
                        }
                        _ => (None, None),
                    }
                }
            },
        };
        let asked = crate::held::now();
        let row = sqlx::query(
            "SELECT r.job_id, r.run_as_principal, r.parameters, a.query_ids, \
                    a.engine_server_session_id, a.engine_member_id, a.executor_ref, \
                    EXISTS (SELECT 1 FROM principals p WHERE p.org_id = r.org_id AND p.id = r.run_as_principal \
                            AND p.kind = 'service') AS service, \
                    greatest(extract(epoch FROM clock_timestamp() - a.started_at), 0)::float8 AS running_for, \
                    greatest(extract(epoch FROM a.started_at - r.started_at), 0)::float8 AS run_before, \
                    (SELECT count(*) FROM job_run_events e \
                     WHERE e.org_id = a.org_id AND e.workspace_id = a.workspace_id AND e.run_id = a.run_id \
                       AND e.kind = $5 \
                       AND e.detail->>'task_key' = a.task_key AND (e.detail->>'repair_pass')::int = a.repair_pass \
                       AND (e.detail->>'attempt')::int = a.attempt) AS ended, \
                    (SELECT v.task_files->>a.task_key FROM job_versions v \
                     WHERE v.org_id = a.org_id AND v.workspace_id = a.workspace_id AND v.id = $8) AS file_sha256 \
             FROM task_attempts a \
             JOIN runs r ON r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
             WHERE a.org_id = $6 AND a.workspace_id = $7 AND a.run_id = $1 AND a.task_key = $2 \
               AND a.repair_pass = $3 AND a.attempt = $4",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(STATEMENT_ENDED)
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .bind(claim.job_version_id)
        .fetch_one(&mut *tx)
        .await?;
        let answered = crate::held::now();
        tx.rollback().await?;
        let ended: i64 = row.try_get("ended")?;
        let run_before: Option<f64> = row.try_get("run_before")?;
        let run_limit = run_timeout.map(|seconds| {
            let ran = run_before.unwrap_or_default();
            let ran = Duration::try_from_secs_f64(ran).unwrap_or_default();
            Duration::from_secs(seconds.into()).saturating_sub(ran)
        });
        let deleted = task.is_none();
        let (statements, file, image, command, timeout, capture_result, job, task_parameters) =
            task.map_or_else(Default::default, |t| {
                (
                    t.statements,
                    t.file,
                    t.image,
                    t.command,
                    t.timeout_seconds,
                    t.capture_result,
                    t.job,
                    t.parameters,
                )
            });
        let mut parameters: BTreeMap<String, String> =
            serde_json::from_value(row.try_get("parameters")?).map_err(decode)?;
        if let Some(item) = &item {
            parameters.insert(ITEM_PARAMETER.to_owned(), item.clone());
        }
        Ok(Started {
            deleted,
            run_limit,
            job_id: row.try_get("job_id")?,
            run_as: row.try_get("run_as_principal")?,
            parameters,
            item,
            statements,
            file,
            file_sha256: row.try_get("file_sha256")?,
            image,
            command,
            job,
            task_parameters,
            capture_result,
            service: row.try_get("service")?,
            executor_ref: row.try_get("executor_ref")?,
            timeout: timeout.map(|s| Duration::from_secs(u64::from(s))),
            running_for: Duration::try_from_secs_f64(
                row.try_get::<Option<f64>, _>("running_for")?.unwrap_or(0.0),
            )
            .map_err(decode)?,
            asked,
            answered,
            query_ids: row.try_get("query_ids")?,
            engine: engine_session(&row)?,
            ended: usize::try_from(ended).map_err(decode)?,
        })
    }

    /// How long the attempt of `claim` runs, in a read that does nothing else, so its answer comes soon.
    pub(crate) async fn running_for(&self, claim: &Claim) -> Result<Asked, StoreError> {
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        let sent = crate::held::now();
        let running_for: Option<f64> = sqlx::query_scalar(
            "SELECT greatest(extract(epoch FROM clock_timestamp() - started_at), 0)::float8 FROM task_attempts \
             WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 AND task_key = $4 AND repair_pass = $5 \
               AND attempt = $6",
        )
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .fetch_one(&mut *tx)
        .await?;
        let answered = crate::held::now();
        tx.rollback().await?;
        Ok(Asked {
            running_for: Duration::try_from_secs_f64(running_for.unwrap_or(0.0)).map_err(decode)?,
            sent,
            answered,
        })
    }

    /// Stores `reference` as what runs the attempt, under the fence, unless something is stored: the stored one is the
    /// answer, so a repeat and a take-over go on with the same work. `None`: another copy holds the attempt.
    pub(crate) async fn placed(
        &self,
        claim: &Claim,
        reference: &str,
    ) -> Result<Option<String>, StoreError> {
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        let kept: Option<String> = sqlx::query_scalar(
            "UPDATE task_attempts SET executor_ref = coalesce(executor_ref, $7) \
             WHERE org_id = $8 AND workspace_id = $9 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4 AND state = 'running' AND lease_owner = $5 AND lease_epoch = $6 \
             RETURNING executor_ref",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(self.copy)
        .bind(claim.lease_epoch)
        .bind(reference)
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(kept)
    }

    /// Records that `statement` ended and another one follows. A repeat writes nothing more.
    pub(crate) async fn statement_ended(
        &self,
        claim: &Claim,
        statement: &Statement,
    ) -> Result<Ended, StoreError> {
        let mut tx = self.begin(claim).await?;
        if self.fence(&mut tx, claim).await?.is_none() {
            tx.rollback().await?;
            return Ok(Ended::TakenOver);
        }
        record(&mut tx, claim, statement).await?;
        tx.commit().await?;
        Ok(Ended::Written)
    }

    /// The outcome transaction: ends the attempt of `claim` as `end`, and in the same commit inserts its retry or the
    /// attempts that became due, and ends the run when nothing of it is left.
    ///
    /// # Errors
    /// The database, or a stored value this release cannot read. Nothing is written then, and the caller may repeat it.
    pub async fn end(&self, claim: &Claim, end: &End) -> Result<Ended, StoreError> {
        self.finish(claim, end, None).await
    }

    /// [`Executor::end`], with the outcome of the attempt's last statement in the same commit.
    pub(crate) async fn finish(
        &self,
        claim: &Claim,
        end: &End,
        statement: Option<&Statement>,
    ) -> Result<Ended, StoreError> {
        self.write_end(claim, end, statement, false).await
    }

    /// [`Executor::end`] for an attempt that ran in a sandbox. `gone`: the sandbox is confirmed over, which the same
    /// commit records; otherwise the Sweeper still has to find that out.
    pub(crate) async fn finish_sandbox(
        &self,
        claim: &Claim,
        end: &End,
        gone: bool,
    ) -> Result<Ended, StoreError> {
        self.write_end(claim, end, None, gone).await
    }

    /// Ends the run of `claim`, and the attempt with it, when the run's timeout has passed by the database's clock. The
    /// attempt's sandbox is confirmed over.
    pub(crate) async fn time_out_run(&self, claim: &Claim) -> Result<RunTimeout, StoreError> {
        let mut tx = self.begin(claim).await?;
        let Some(run) = self.fence(&mut tx, claim).await? else {
            tx.rollback().await?;
            return Ok(RunTimeout::TakenOver);
        };
        if run.stopped() {
            tx.rollback().await?;
            return Ok(RunTimeout::Stopped);
        }
        let (holder, key) = (&claim.holder, &claim.attempt);
        let Some(end) = outcome::time_out(&mut tx, holder, ACTOR, key.run_id, RUN_TIMEOUT).await?
        else {
            tx.rollback().await?;
            return Ok(RunTimeout::NotYet);
        };
        outcome::session_closed(&mut tx, holder, key, claim.engine_session_id).await?;
        tx.commit().await?;
        end.count(self.metrics);
        Ok(RunTimeout::Ended)
    }

    async fn write_end(
        &self,
        claim: &Claim,
        end: &End,
        statement: Option<&Statement>,
        closed: bool,
    ) -> Result<Ended, StoreError> {
        let mut tx = self.begin(claim).await?;
        let Some(run) = self.fence(&mut tx, claim).await? else {
            tx.rollback().await?;
            return Ok(Ended::TakenOver);
        };
        if let Some(statement) = statement {
            record(&mut tx, claim, statement).await?;
        }
        let (holder, key) = (&claim.holder, &claim.attempt);
        let written = outcome::write(&mut tx, holder, ACTOR, &run, key, claim.kind, end).await?;
        if closed {
            outcome::session_closed(&mut tx, holder, key, claim.engine_session_id).await?;
        }
        tx.commit().await?;
        if let Some(end) = written.run_end {
            end.count(self.metrics);
        }
        Ok(Ended::Written)
    }

    /// Locks the run, then the attempt; `None` when this claim no longer holds it.
    pub(crate) async fn fence(
        &self,
        tx: &mut TenantTx,
        claim: &Claim,
    ) -> Result<Option<LockedRun>, StoreError> {
        let key = &claim.attempt;
        let Some(run) = outcome::lock_run(tx, &claim.holder, key.run_id).await? else {
            return Ok(None);
        };
        let held = sqlx::query(
            "SELECT 1 FROM task_attempts \
             WHERE org_id = $7 AND workspace_id = $8 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4 AND state = 'running' AND lease_owner = $5 AND lease_epoch = $6 FOR UPDATE",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(self.copy)
        .bind(claim.lease_epoch)
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(held.map(|_| run))
    }

    /// Gives the lease of an attempt back when this copy stops: it lapses now, so the next Reaper pass of another copy
    /// takes the attempt over. An attempt this copy no longer holds is left alone.
    ///
    /// # Errors
    /// The database.
    pub async fn give_back(
        &self,
        holder: &Holder,
        key: &AttemptKey,
        lease_epoch: i64,
    ) -> Result<(), StoreError> {
        let mut tx = self
            .store
            .workspace(holder.org_id, holder.workspace_id)
            .await?;
        sqlx::query(
            "UPDATE task_attempts SET lease_expires_at = clock_timestamp() \
             WHERE org_id = $7 AND workspace_id = $8 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4 AND state IN ('running', 'waiting') AND lease_owner = $5 AND lease_epoch = $6",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(self.copy)
        .bind(lease_epoch)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// The principal a run acts as; `None` when the run is gone.
    pub(crate) async fn run_as(
        &self,
        holder: &Holder,
        run_id: Uuid,
    ) -> Result<Option<Uuid>, StoreError> {
        let mut tx = self
            .store
            .workspace(holder.org_id, holder.workspace_id)
            .await?;
        let run_as = sqlx::query_scalar(
            "SELECT run_as_principal FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
        )
        .bind(run_id)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(run_as)
    }

    /// Records that the engine confirmed the close of the ended attempt's session, and wakes Dispatch: the attempt's
    /// retry is not claimed before. Not fenced: a close is the same whoever saw it, and a repeat changes nothing.
    ///
    /// # Errors
    /// The database.
    pub async fn session_closed(&self, claim: &Claim) -> Result<(), StoreError> {
        let mut tx = self.begin(claim).await?;
        outcome::session_closed(
            &mut tx,
            &claim.holder,
            &claim.attempt,
            claim.engine_session_id,
        )
        .await?;
        tx.commit().await
    }

    /// Ends the live row of a statement of `claim` that the engine refused or failed, once [`Executor::finish`] has
    /// written its end: the platform's end, which an engine event that comes later replaces. `false` when an engine
    /// event reached the row, it is ended, or the statement has no error. Not fenced: the row's end is the statement's,
    /// whoever writes it.
    ///
    /// # Errors
    /// The database.
    pub(crate) async fn refused(
        &self,
        claim: &Claim,
        statement: &Statement,
    ) -> Result<bool, StoreError> {
        let Some(session) = claim.engine_session_id else {
            return Ok(false);
        };
        if statement.error_class.is_none() {
            return Ok(false);
        }
        crate::sweeper::end_refused(
            self.store,
            &claim.holder,
            &session.to_string(),
            &statement.query_id,
            EXECUTOR,
        )
        .await
    }
}

/// The engine's side of an attempt's session, from a row with its two columns.
pub(crate) fn engine_session(row: &PgRow) -> Result<Option<EngineSession>, StoreError> {
    let server_id: Option<String> = row.try_get("engine_server_session_id")?;
    let member_id: Option<Uuid> = row.try_get("engine_member_id")?;
    Ok(server_id
        .zip(member_id)
        .map(|(server_id, member_id)| EngineSession {
            server_id,
            member_id,
        }))
}

fn decode(e: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::from(sqlx::Error::Decode(e.into()))
}

/// The timeline row of a statement's outcome, unless it is there: a commit whose answer was lost is made again.
async fn record(tx: &mut TenantTx, claim: &Claim, statement: &Statement) -> Result<(), StoreError> {
    let key = &claim.attempt;
    let there: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM job_run_events \
                        WHERE org_id = $4 AND workspace_id = $5 AND run_id = $1 AND kind = $2 \
                          AND detail->>'query_id' = $3)",
    )
    .bind(key.run_id)
    .bind(STATEMENT_ENDED)
    .bind(&statement.query_id)
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    if there {
        return Ok(());
    }
    let state = if statement.error_class.is_some() {
        AttemptState::Failed
    } else {
        AttemptState::Succeeded
    };
    let mut detail = outcome::attempt_detail(key, state);
    detail["statement_index"] = json!(statement.index);
    detail["query_id"] = json!(statement.query_id);
    if let Some(class) = &statement.error_class {
        detail["error_class"] = json!(class);
    }
    event(
        tx,
        &claim.holder,
        ACTOR,
        key.run_id,
        STATEMENT_ENDED,
        detail,
    )
    .await
}

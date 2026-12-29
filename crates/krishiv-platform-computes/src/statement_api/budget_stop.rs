// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The work that stops the queries of a used-up budget (CO-1): once a minute, for every budget the watch confirmed
//! over, it cancels the running statements of the budget's scope at their engines.
//!
//! A pass has three parts, each in short steps so that the claim of the work is renewed in between:
//! 1. **Records.** A cancelled statement that carries a budget's mark gets its audit record, once.
//! 2. **Reasons.** The query's history row gets `cancel_reason = 'budget'`. The engine's end of the query can be
//!    late, so a statement waits up to [`COPY_WAIT`] for its history row.
//! 3. **Cancels.** One worker at a time holds a stop, by a lease on its row. Before each cancel the statement is
//!    marked, in a transaction that reads the stop again: a budget that was raised, deleted or is not over any more
//!    cancels nothing from then on. No transaction is open while an engine is asked.
//!
//! A load's append is left alone: to run it again would load its rows twice. The mark and not the engine's answer
//! says why a statement ended, so a lost answer keeps its reason; the database empties the mark of a statement that
//! ends any other way than cancelled.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::record_budget_cancel;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{BudgetId, PlatformId};
use serde_json::json;
use sqlx::{Acquire as _, Row as _};
use tokio::task::JoinSet;
use uuid::Uuid;

use super::engine::{RELEASE_CALL, StatementEngine};
use super::housekeeping::{end_of, target};
use super::read::{Stop, stop_on_engine};
use crate::statements::{
    End, HeldOperation, Owner, Unsubmitted, appends_in_scope, end_pending_in, finish_in,
    open_in_scope,
};

/// The statements that are cancelled at the same time.
const BATCH: i64 = 8;

/// The statements of one budget that a pass asks for; the next pass takes the rest.
const PER_PASS: usize = 200;

/// The ended statements that one read lists.
const LISTED: i64 = 200;

/// A step starts nothing new after this time. With the last batch it stays well inside the work's claim.
const STEP: Duration = Duration::from_secs(5);

/// How long a statement waits for its history row, from its own end.
const COPY_WAIT: &str = "1 hour";

/// A statement or a budget in its workspace.
#[derive(Debug, Clone, Copy)]
struct Key {
    org: Uuid,
    workspace: Uuid,
    id: Uuid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Records,
    Reasons,
    Cancels,
}

/// What a pass knows between its steps.
#[derive(Debug, Default)]
struct Pass {
    /// Names the holder of a stop's lease.
    by: Uuid,
    phase: Phase,
    /// `None`: not listed yet in this phase.
    listed: Option<VecDeque<Key>>,
    /// The statements that this phase, or the stop at the front, has seen.
    seen: Vec<Uuid>,
    /// The first failure. The pass goes on with the other rows and ends with it.
    failed: Option<StoreError>,
}

impl Pass {
    fn next(&mut self, phase: Phase) {
        self.phase = phase;
        self.listed = None;
        self.seen.clear();
    }

    fn fail(&mut self, error: StoreError) {
        self.failed.get_or_insert(error);
    }

    /// Ends the turn of the stop at the front.
    fn stop_done(&mut self) {
        if let Some(stops) = &mut self.listed {
            stops.pop_front();
        }
        self.seen.clear();
    }
}

/// What came of one statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Cancelled,
    /// The engine did not answer.
    Failed,
    /// It ended otherwise, or it waits for the next pass.
    Nothing,
    /// The budget stops nothing any more, or another worker holds the stop.
    Over,
}

/// The work that stops the queries of a used-up budget.
pub struct BudgetStops {
    store: Store,
    engine: Arc<dyn StatementEngine>,
    pass: Mutex<Pass>,
}

impl std::fmt::Debug for BudgetStops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BudgetStops").finish_non_exhaustive()
    }
}

impl BudgetStops {
    /// Over the engine that the statement routes use.
    #[must_use]
    pub fn new(store: Store, engine: Arc<dyn StatementEngine>) -> Self {
        Self {
            store,
            engine,
            pass: Mutex::default(),
        }
    }

    fn put(&self, pass: Pass) {
        *self.pass.lock().unwrap_or_else(PoisonError::into_inner) = pass;
    }

    async fn step(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let mut pass =
            std::mem::take(&mut *self.pass.lock().unwrap_or_else(PoisonError::into_inner));
        match pass.phase {
            Phase::Records => self.records(tx, &mut pass).await?,
            Phase::Reasons => reasons(tx, &mut pass, now).await?,
            Phase::Cancels => {
                if self.cancels(tx, &mut pass, now).await? {
                    return pass.failed.take().map_or(Ok(Step::Done), Err);
                }
            }
        }
        self.put(pass);
        Ok(Step::More)
    }

    /// Writes the audit records that are due.
    async fn records(&self, tx: &mut CrossOrgTx, pass: &mut Pass) -> Result<(), StoreError> {
        let started = Instant::now();
        let due = ended(tx, true, &pass.seen).await?;
        if due.is_empty() {
            pass.next(Phase::Reasons);
            return Ok(());
        }
        for key in due {
            if started.elapsed() >= STEP {
                break;
            }
            pass.seen.push(key.id);
            if let Err(error) = self.record(key).await {
                pass.fail(error);
            }
        }
        Ok(())
    }

    async fn record(&self, key: Key) -> Result<(), StoreError> {
        let mut tx = self.store.workspace(key.org, key.workspace).await?;
        let row = sqlx::query(
            "UPDATE console_statements SET cancel_recorded_at = now() \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'cancelled' \
               AND cancel_marked_at IS NOT NULL AND cancel_recorded_at IS NULL \
             RETURNING compute_id, owner_principal, cancel_detail->>'id' AS budget, cancel_detail->>'month' AS month",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else { return Ok(()) };
        let budget: String = row.try_get("budget")?;
        let month: String = row.try_get("month")?;
        record_budget_cancel(
            &mut tx,
            key.id,
            row.try_get("compute_id")?,
            row.try_get("owner_principal")?,
            (&budget, &month),
        )
        .await
        .map_err(|e| StoreError::Refused(format!("a budget's cancel: {}", e.message())))?;
        tx.commit().await
    }

    /// One step of the cancels; true when every stop had its turn.
    async fn cancels(
        &self,
        tx: &mut CrossOrgTx,
        pass: &mut Pass,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        if pass.listed.is_none() {
            pass.listed = Some(stops(tx, now).await?);
        }
        let Some(key) = pass.listed.as_ref().and_then(|l| l.front().copied()) else {
            return Ok(true);
        };
        match self.stop(key, pass, now).await {
            Ok(false) => {}
            Ok(true) => pass.stop_done(),
            Err(error) => {
                pass.fail(error);
                // The lease ends by itself when this fails too.
                if let Err(error) = self.let_go(key, pass.by, None).await {
                    pass.fail(error);
                }
                pass.stop_done();
            }
        }
        Ok(false)
    }

    /// Cancels statements of the stop `key` for one step; true when its turn is over.
    async fn stop(&self, key: Key, pass: &mut Pass, now: Timestamp) -> Result<bool, StoreError> {
        let started = Instant::now();
        let mut tx = self.store.workspace(key.org, key.workspace).await?;
        let scope: Option<(String, String)> = sqlx::query_as(
            "UPDATE budget_stops SET leased_by = $4, leased_until = now() + interval '30 seconds' \
             WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 AND confirmed_at IS NOT NULL \
               AND valid_until > to_timestamp($5::bigint / 1000000.0) \
               AND (leased_by IS NULL OR leased_by = $4 OR leased_until <= now()) \
             RETURNING dimension, value",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .bind(pass.by)
        .bind(now.as_microsecond())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some((dimension, value)) = scope else {
            return Ok(true);
        };
        while started.elapsed() < STEP {
            if pass.seen.len() >= PER_PASS {
                self.let_go(key, pass.by, Some((&dimension, &value)))
                    .await?;
                return Ok(true);
            }
            let mut tx = self.store.workspace(key.org, key.workspace).await?;
            let open = open_in_scope(
                &mut tx,
                (key.org, key.workspace),
                (&dimension, &value),
                &pass.seen,
                BATCH,
            )
            .await?;
            drop(tx);
            if open.is_empty() {
                self.let_go(key, pass.by, Some((&dimension, &value)))
                    .await?;
                return Ok(true);
            }
            let mut asked = JoinSet::new();
            for statement in open {
                pass.seen.push(statement.id);
                asked.spawn(cancel(
                    self.store.clone(),
                    Arc::clone(&self.engine),
                    key,
                    pass.by,
                    statement,
                    now,
                ));
            }
            if self.count(key, pass, asked).await? {
                self.let_go(key, pass.by, None).await?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Waits for a batch and adds the cancels without an answer to the stop; true when the stop is over. Each
    /// cancel that took effect is counted where its statement ends ([`count_cancel`]).
    async fn count(
        &self,
        key: Key,
        pass: &mut Pass,
        mut asked: JoinSet<Result<Outcome, StoreError>>,
    ) -> Result<bool, StoreError> {
        let (mut failed, mut over) = (0_i64, false);
        while let Some(done) = asked.join_next().await {
            match done {
                Ok(Ok(Outcome::Failed)) => failed += 1,
                Ok(Ok(Outcome::Cancelled | Outcome::Nothing)) => {}
                Ok(Ok(Outcome::Over)) => over = true,
                Ok(Err(error)) => pass.fail(error),
                Err(error) => pass.fail(StoreError::Refused(format!("a budget's cancel: {error}"))),
            }
        }
        if failed > 0 {
            let mut tx = self.store.workspace(key.org, key.workspace).await?;
            sqlx::query(
                "UPDATE budget_stops SET failed = failed + $4 \
                 WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3",
            )
            .bind(key.org)
            .bind(key.workspace)
            .bind(key.id)
            .bind(failed)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok(over)
    }

    /// Gives the stop's lease back; with the budget's `scope` after a whole turn, which writes how many open
    /// appends the turn left alone.
    async fn let_go(
        &self,
        key: Key,
        by: Uuid,
        scope: Option<(&str, &str)>,
    ) -> Result<(), StoreError> {
        let mut tx = self.store.workspace(key.org, key.workspace).await?;
        let appends = match scope {
            Some(scope) => Some(appends_in_scope(&mut tx, (key.org, key.workspace), scope).await?),
            None => None,
        };
        sqlx::query(
            "UPDATE budget_stops SET leased_by = NULL, leased_until = NULL, \
                 not_cancellable = coalesce($5, not_cancellable) \
             WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 AND leased_by = $4",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .bind(by)
        .bind(appends)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
}

impl Work for BudgetStops {
    fn name(&self) -> &'static str {
        "statements.budget_stop"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn begin(&self) {
        self.put(Pass {
            by: Uuid::now_v7(),
            ..Pass::default()
        });
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now))
    }
}

/// Cancels one statement for the stop `key`, which `by` holds.
async fn cancel(
    store: Store,
    engine: Arc<dyn StatementEngine>,
    key: Key,
    by: Uuid,
    statement: HeldOperation,
    now: Timestamp,
) -> Result<Outcome, StoreError> {
    let owner = Owner {
        org_id: key.org,
        workspace_id: key.workspace,
        principal: statement.owner_principal,
    };
    let mut tx = store.workspace(key.org, key.workspace).await?;
    // The row's lock holds off a change of the budget until the mark is written. It is the lock that
    // `count_cancel`'s update takes: two cancels of a batch that shared a weaker one would wait for each other.
    let budget: Option<(String, String)> = sqlx::query_as(
        "SELECT b.name, to_char(s.month, 'YYYY-MM') FROM budget_stops s \
         JOIN budgets b ON b.org_id = s.org_id AND b.workspace_id = s.workspace_id AND b.id = s.budget_id \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.budget_id = $3 AND s.leased_by = $4 \
           AND s.confirmed_at IS NOT NULL AND s.valid_until > to_timestamp($5::bigint / 1000000.0) \
           AND s.month = date_trunc('month', to_timestamp($5::bigint / 1000000.0) AT TIME ZONE 'UTC')::date \
           AND b.on_exceeded = 'cancel_queries' AND b.amount = s.amount AND b.include_jobs = s.include_jobs \
         FOR NO KEY UPDATE OF s",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(by)
    .bind(now.as_microsecond())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((name, month)) = budget else {
        return Ok(Outcome::Over);
    };
    let detail =
        json!({ "id": BudgetId::from_uuid(key.id).to_string(), "name": name, "month": month });
    // `now()`: the trigger that judges the mark's age reads the database's clock too.
    let unsubmitted: Option<bool> = sqlx::query_scalar(
        "UPDATE console_statements SET cancel_reason = 'budget', cancel_detail = $4, cancel_marked_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('pending', 'running') \
         RETURNING state = 'pending' AND member_id IS NULL",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(statement.id)
    .bind(detail)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(unsubmitted) = unsubmitted else {
        return Ok(Outcome::Nothing);
    };
    if unsubmitted {
        let ended = end_pending_in(
            &mut tx,
            &owner,
            statement.id,
            &End::EngineCancelled,
            now,
            Unsubmitted::Only,
        )
        .await?;
        if ended {
            count_cancel(&mut tx, key, now).await?;
        }
        tx.commit().await?;
        return Ok(if ended {
            Outcome::Cancelled
        } else {
            Outcome::Nothing
        });
    }
    tx.commit().await?;
    // Without its member the statements' housekeeping ends it.
    let Some(target) = target(&statement) else {
        return Ok(Outcome::Nothing);
    };
    let (end, outcome, release) = match stop_on_engine(&*engine, &target).await {
        Stop::Cancelled => (Some(End::EngineCancelled), Outcome::Cancelled, true),
        Stop::Ended(Some(progress)) => {
            let end = end_of(progress);
            let release = end.as_ref().is_some_and(|e| !matches!(e, End::Succeeded));
            (end, Outcome::Nothing, release)
        }
        Stop::Ended(None) => (None, Outcome::Nothing, false),
        Stop::NoAnswer => (None, Outcome::Failed, false),
    };
    let Some(end) = end else { return Ok(outcome) };
    let mut tx = store.workspace(key.org, key.workspace).await?;
    let cancelled = outcome == Outcome::Cancelled;
    if cancelled {
        // The stop's row before the statement's, the order of the first transaction.
        sqlx::query(
            "SELECT 1 FROM budget_stops WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 \
             FOR NO KEY UPDATE",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .execute(&mut *tx)
        .await?;
    }
    let ended = finish_in(&mut tx, &owner, statement.id, &end, now).await?;
    if ended && cancelled {
        count_cancel(&mut tx, key, now).await?;
    }
    tx.commit().await?;
    if release {
        // A member that does not answer drops the result by itself.
        let _ = tokio::time::timeout(RELEASE_CALL, engine.release(&target)).await;
    }
    Ok(if ended { outcome } else { Outcome::Nothing })
}

/// Adds one cancel to the stop `key`, in the transaction that ends the statement, so that the count and the end
/// are written together or not at all. A stop that is gone counts nothing.
async fn count_cancel(tx: &mut TenantTx, key: Key, now: Timestamp) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE budget_stops SET cancelled = cancelled + 1, last_cancel_at = to_timestamp($4::bigint / 1000000.0) \
         WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(now.as_microsecond())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Copies the reason of one cancelled statement to its query's history row, in the step's own transaction.
async fn reasons(tx: &mut CrossOrgTx, pass: &mut Pass, now: Timestamp) -> Result<(), StoreError> {
    if pass.listed.as_ref().is_none_or(VecDeque::is_empty) {
        let due = ended(tx, false, &pass.seen).await?;
        if due.is_empty() {
            pass.next(Phase::Cancels);
            return Ok(());
        }
        pass.listed = Some(due);
    }
    let Some(key) = pass.listed.as_mut().and_then(VecDeque::pop_front) else {
        return Ok(());
    };
    pass.seen.push(key.id);
    // One statement a step, so that the locks of two are never held together; in a savepoint, so that a failure
    // leaves the step's transaction usable.
    let mut inner = (&mut **tx).begin().await?;
    match copy(&mut inner, key, now).await {
        Ok(()) => inner.commit().await?,
        Err(error) => {
            inner.rollback().await?;
            pass.fail(StoreError::Database(error));
        }
    }
    Ok(())
}

async fn copy(tx: &mut sqlx::PgConnection, key: Key, now: Timestamp) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(key.org.to_string())
    .bind(key.workspace.to_string())
    .execute(&mut *tx)
    .await?;
    // The live row's lock comes first, as when the engine's records are written.
    let live: Option<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT q.compute_id, q.session_id, q.query_id, q.ended_at::text FROM query_live q \
         JOIN console_statements s ON s.org_id = q.org_id AND s.workspace_id = q.workspace_id \
             AND s.compute_id::text = q.compute_id AND s.session_id::text = q.session_id \
             AND s.operation_id::text = q.query_id \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.id = $3 FOR UPDATE OF q",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .fetch_optional(&mut *tx)
    .await?;
    let mut copied = false;
    if let Some((compute, session, query, Some(ended_at))) = live {
        let before: Option<String> = sqlx::query_scalar(
            "SELECT query_history_rewrite($1, $2, $3, $4, $5, $6::timestamptz, $7, false)",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(compute)
        .bind(session)
        .bind(query)
        .bind(ended_at)
        .bind(json!({ "cancel_reason": "budget" }))
        .fetch_one(&mut *tx)
        .await?;
        copied = before.is_some();
    }
    sqlx::query(
        "UPDATE console_statements SET cancel_copied_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND cancel_copied_at IS NULL \
           AND ($4 OR finished_at <= to_timestamp($5::bigint / 1000000.0) - $6::interval)",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(copied)
    .bind(now.as_microsecond())
    .bind(COPY_WAIT)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Lets `tx` read every organization's rows.
async fn everywhere(tx: &mut CrossOrgTx) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The cancelled statements with a mark whose reason is not copied yet, oldest first, without those in `seen`.
/// `unrecorded` takes the ones without an audit record, else the ones with it: a copied statement is not looked at
/// again, so its record has to be there first.
async fn ended(
    tx: &mut CrossOrgTx,
    unrecorded: bool,
    seen: &[Uuid],
) -> Result<VecDeque<Key>, StoreError> {
    everywhere(tx).await?;
    let rows = sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
        "SELECT s.org_id, s.workspace_id, s.id FROM console_statements s \
         WHERE s.state = 'cancelled' AND s.cancel_marked_at IS NOT NULL AND s.cancel_copied_at IS NULL \
           AND (s.cancel_recorded_at IS NULL) = $1 AND s.id <> ALL($2) \
         ORDER BY s.finished_at LIMIT $3",
    )
    .bind(unrecorded)
    .bind(seen)
    .bind(LISTED)
    .fetch_all(&mut **tx)
    .await?;
    Ok(keys(rows))
}

/// The confirmed stops that still hold, of every workspace.
async fn stops(tx: &mut CrossOrgTx, now: Timestamp) -> Result<VecDeque<Key>, StoreError> {
    everywhere(tx).await?;
    let rows = sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
        "SELECT org_id, workspace_id, budget_id FROM budget_stops \
         WHERE confirmed_at IS NOT NULL AND valid_until > to_timestamp($1::bigint / 1000000.0) \
         ORDER BY org_id, workspace_id, budget_id",
    )
    .bind(now.as_microsecond())
    .fetch_all(&mut **tx)
    .await?;
    Ok(keys(rows))
}

fn keys(rows: Vec<(Uuid, Uuid, Uuid)>) -> VecDeque<Key> {
    rows.into_iter()
        .map(|(org, workspace, id)| Key { org, workspace, id })
        .collect()
}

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

use krishiv_platform_store::{Store, StoreError, TenantTx};
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::outcome::{self, End};
use crate::scheduler::{Actor, LEASE, RUN_READY, stored};

/// One copy's writes for the attempts it holds.
#[derive(Debug, Clone, Copy)]
pub struct Executor<'a> {
    /// The store.
    pub store: &'a Store,
    /// This copy, the `lease_owner` its claims were made with.
    pub copy: Uuid,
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

impl Executor<'_> {
    async fn begin(&self, claim: &Claim) -> Result<TenantTx, StoreError> {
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
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        let cancel: Option<bool> = sqlx::query_scalar(
            "UPDATE task_attempts a SET lease_expires_at = clock_timestamp() + make_interval(secs => $7) FROM runs r \
             WHERE a.org_id = $8 AND a.workspace_id = $9 AND a.run_id = $1 AND a.task_key = $2 AND a.repair_pass = $3 \
               AND a.attempt = $4 \
               AND a.state = 'running' AND a.lease_owner = $5 AND a.lease_epoch = $6 \
               AND r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
             RETURNING r.cancel_requested_at IS NOT NULL",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(self.copy)
        .bind(claim.lease_epoch)
        .bind(LEASE.as_secs_f64())
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match cancel {
            None => Lease::TakenOver,
            Some(true) => Lease::CancelRequested,
            Some(false) => Lease::Held,
        })
    }

    /// The outcome transaction: ends the attempt of `claim` as `end`, and in the same commit inserts its retry or the
    /// attempts that became due, and ends the run when nothing of it is left.
    ///
    /// # Errors
    /// The database, or a stored value this release cannot read. Nothing is written then, and the caller may repeat it.
    pub async fn end(&self, claim: &Claim, end: &End) -> Result<Ended, StoreError> {
        let mut tx = self.begin(claim).await?;
        let Some(run) = outcome::lock_run(&mut tx, &claim.holder, claim.attempt.run_id).await?
        else {
            tx.rollback().await?;
            return Ok(Ended::TakenOver);
        };
        let key = &claim.attempt;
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
        .fetch_optional(&mut *tx)
        .await?;
        if held.is_none() {
            tx.rollback().await?;
            return Ok(Ended::TakenOver);
        }
        outcome::write(
            &mut tx,
            &claim.holder,
            Actor::Loop("jobs.executor"),
            &run,
            key,
            claim.kind,
            end,
        )
        .await?;
        tx.commit().await?;
        Ok(Ended::Written)
    }

    /// Records that the engine confirmed the close of the ended attempt's session, and wakes Dispatch: the attempt's
    /// retry is not claimed before. Not fenced: a close is the same whoever saw it, and a repeat changes nothing.
    ///
    /// # Errors
    /// The database.
    pub async fn session_closed(&self, claim: &Claim) -> Result<(), StoreError> {
        let key = &claim.attempt;
        let mut tx = self.begin(claim).await?;
        let closed = sqlx::query(
            "UPDATE task_attempts SET session_closed_at = now() \
             WHERE org_id = $6 AND workspace_id = $7 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4 AND engine_session_id = $5 AND session_closed_at IS NULL AND state NOT IN ('pending', 'waiting', 'running')",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(claim.engine_session_id)
        .bind(claim.holder.org_id)
        .bind(claim.holder.workspace_id)
        .execute(&mut *tx)
        .await?;
        if closed.rows_affected() > 0 {
            sqlx::query("SELECT pg_notify($1, '')")
                .bind(RUN_READY)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }
}

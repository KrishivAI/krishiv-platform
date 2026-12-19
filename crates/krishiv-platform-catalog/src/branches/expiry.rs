// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The sweep that discards the branches past their `expires_at`.
//!
//! A branch pins snapshots of its tables, so it ends by itself. The sweep does what an asked discard does (the row is
//! `discarding`, its name is free, one audit record, one event), in one transaction per branch, and makes no
//! operation: nobody waits for one.
//!
//! The housekeeping loop's transaction only reads. Each discard is a transaction of the application role, guarded by
//! the branch's own state and `expires_at`, so a worker that lost its claim discards nothing twice.
//!
//! A branch that cannot be discarded, or whose row a commit holds, keeps none of the others: a step reads on past it
//! until it has a batch it took whole or there are no more, or until its time budget ends; the next step then goes on
//! after the last branch it took.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};

use crate::branches::cleanup::BUDGET;
use crate::branches::store::{self, BranchKey, Expired};
use crate::branches::trail::{self, Act, By};

/// The sweep's name in the housekeeping loop, in its audit records and in its events.
pub const NAME: &str = "catalog.branch_expiry";

/// How many branches are read at a time.
const BATCH: i64 = 100;

/// The housekeeping work that discards expired branches, every minute.
#[derive(Debug, Clone)]
pub struct BranchExpiry {
    store: Store,
    batch: i64,
    budget: Duration,
    /// The last branch a step took before its budget ended.
    after: Arc<Mutex<Option<Expired>>>,
}

impl BranchExpiry {
    /// The sweep over every workspace of `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            batch: BATCH,
            budget: BUDGET,
            after: Arc::default(),
        }
    }

    /// Sets how long a step begins new branches. A step always takes one branch if there is one.
    #[must_use]
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    fn cursor(&self, to: Option<Expired>) -> Option<Expired> {
        std::mem::replace(
            &mut *self.after.lock().unwrap_or_else(PoisonError::into_inner),
            to,
        )
    }

    /// Sets how many branches are read at a time (at least one).
    #[must_use]
    pub fn with_batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Discards one branch; `false` when it is gone, discarded, or held by a commit that is still running.
    async fn end(&self, due: &Expired, now: Timestamp) -> Result<bool, StoreError> {
        let &Expired {
            org_id,
            workspace_id,
            id,
            ..
        } = due;
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        if !store::discard_expired(&mut tx, id, now).await? {
            tx.rollback().await?;
            return Ok(false);
        }
        let Some(branch) = store::find(&mut tx, &BranchKey::Id(id)).await? else {
            return Err(StoreError::Refused(format!(
                "branch expiry: branch {id} is discarded and cannot be read"
            )));
        };
        trail::left(&mut tx, By::Work(NAME), Act::Discarded, &branch).await?;
        tx.commit().await?;
        Ok(true)
    }
}

impl Work for BranchExpiry {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let started = Instant::now();
            let mut failed = None;
            let mut after = self.cursor(None);
            loop {
                let due = store::expired(tx, now, after.as_ref(), self.batch).await?;
                let mut whole = true;
                for branch in &due {
                    match self.end(branch, now).await {
                        Ok(ended) => whole &= ended,
                        // The first failure is told at the end.
                        Err(e) => {
                            whole = false;
                            failed = failed.or(Some(e));
                        }
                    }
                    if started.elapsed() >= self.budget {
                        self.cursor(Some(*branch));
                        return failed.map_or(Ok(Step::More), Err);
                    }
                }
                if i64::try_from(due.len()).unwrap_or(i64::MAX) < self.batch {
                    break;
                }
                // With a failure to tell, the rest is done here: the loop runs no further step after it.
                if whole && failed.is_none() {
                    return Ok(Step::More);
                }
                after = due.last().copied();
            }
            failed.map_or(Ok(Step::Done), Err)
        })
    }
}

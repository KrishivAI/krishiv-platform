// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The housekeeping that reads the bases a branch's create did not know.
//!
//! A create copies a table's base snapshot from `commit_log`. Without a row there (the log is kept 400 days) the base
//! is [`Unresolved`](crate::branches::BranchBase::Unresolved), and the branch pins every snapshot of the table. The
//! first load or commit through the branch reads it from the base file; this work does it for a table that nobody
//! opens. It writes only that answer, and the first answer stays, so a worker that lost its claim changes nothing.
//! A table in the trash is left until it is back.
//!
//! A base file that stays unreadable fails every step, so it logs one error a minute until the branch ends. That is
//! meant: the file is a defect, and every load or commit through the branch fails on it too.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

use crate::branches::cleanup::{BATCH, BUDGET, FILE_WITHIN, failure};
use crate::branches::store::{self, UnreadBase};
use crate::iceberg::commit::route::{defect, read_for_work};
use crate::iceberg::routes::IcebergState;

/// The housekeeping's name in the loop.
pub const NAME: &str = "catalog.branch_bases";

/// The housekeeping work that reads the unread bases of live branches, every minute.
#[derive(Debug)]
pub struct BranchBases {
    state: IcebergState,
    budget: Duration,
    batch: i64,
    /// The last branch and table a step took before its budget ended: the next step goes on after it, so a file that
    /// cannot be read keeps none of the others.
    after: Mutex<Option<(Uuid, Uuid)>>,
}

impl BranchBases {
    /// The housekeeping over every workspace of `state`'s store, reading through `state`.
    #[must_use]
    pub fn new(state: IcebergState) -> Self {
        Self {
            state,
            budget: BUDGET,
            batch: BATCH,
            after: Mutex::new(None),
        }
    }

    /// Sets how long a step begins new tables, and how many rows it reads at a time (at least one). A step always
    /// takes one table if there is one.
    #[must_use]
    pub fn with_bounds(mut self, budget: Duration, batch: i64) -> Self {
        self.budget = budget;
        self.batch = batch.max(1);
        self
    }

    async fn read(&self, due: &UnreadBase) -> Result<(), StoreError> {
        let held = &due.held;
        let read = read_for_work(
            &self.state,
            (due.org_id, due.workspace_id),
            NAME,
            held.table_id,
            Some(&held.base_metadata_location),
            FILE_WITHIN,
        )
        .await
        .map_err(|e| failure("branch bases", (held.branch_id, held.table_id), e))?;
        let Some((_, metadata)) = read else {
            return Ok(());
        };
        let metadata = metadata.map_err(|what| {
            failure(
                "branch bases",
                (held.branch_id, held.table_id),
                defect(&what),
            )
        })?;
        let mut tx = self
            .state
            .store
            .workspace(due.org_id, due.workspace_id)
            .await?;
        store::resolve_base(&mut tx, held, metadata.current_snapshot_id()).await?;
        tx.commit().await
    }

    fn cursor(&self, to: Option<(Uuid, Uuid)>) -> Option<(Uuid, Uuid)> {
        std::mem::replace(
            &mut *self.after.lock().unwrap_or_else(PoisonError::into_inner),
            to,
        )
    }
}

impl Work for BranchBases {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let started = Instant::now();
            let mut failed = None;
            let mut after = self.cursor(None);
            loop {
                let due = store::unread_bases(tx, after, self.batch).await?;
                for base in &due {
                    after = Some((base.held.branch_id, base.held.table_id));
                    if let Err(e) = self.read(base).await {
                        failed.get_or_insert(e);
                    }
                    if started.elapsed() >= self.budget {
                        self.cursor(after);
                        // After a failure the loop tries again after its delay, from the cursor on.
                        return failed.map_or(Ok(Step::More), Err);
                    }
                }
                if i64::try_from(due.len()).unwrap_or(i64::MAX) < self.batch {
                    return failed.map_or(Ok(Step::Done), Err);
                }
            }
        })
    }
}

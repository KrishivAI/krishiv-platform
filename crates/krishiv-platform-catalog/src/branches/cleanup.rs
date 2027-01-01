// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping that ends discarded branches: it removes the refs `krishiv-branch-<id>` from the tables' metadata,
//! then the branches' rows.
//!
//! For each table of a `discarding` branch that is not in the trash, the stored metadata is read. A ref that is there
//! is removed by a commit of its own ([`Committer::Work`](crate::iceberg::commit::swap::Committer)), through every
//! hook and freeze of a caller's commit; it removes no snapshot. Then the `branch_tables` row goes, in one statement
//! that holds only while the table still points at the file read without the ref. The `branches` row goes last, when no
//! `branch_tables` row is left.
//!
//! **A table in the trash** (or whose schema or catalog is) takes no commit. Its row stays, and so does the branch,
//! until an `UNDROP` lets the ref go or the purge's cascade takes the row. The `branch.discard` operation does not wait
//! for that: it ends once every other table has lost its ref, its progress telling how many wait in the trash.
//!
//! The housekeeping loop's transaction only reads. Every write is a transaction of the application role, guarded by
//! the row's own state, so a worker that lost its claim does nothing twice. A step stays well within the loop's lease:
//! it begins no table past its budget, and the next step goes on after the last one it took. A table that fails, or
//! whose commit is refused for now, keeps none of the others.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::operation::{self, Outcome, Scope};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use krishiv_platform_types::{ApiError, OperationId, PlatformId, SupportId};
use serde_json::json;
use uuid::Uuid;

use crate::branches::ref_name;
use crate::branches::store::{self, Ended, HeldTable};
use crate::iceberg::commit::route::{prepare_work, run};
use crate::iceberg::commit::updates::Update;
use crate::iceberg::error::IcebergError;
use crate::iceberg::routes::IcebergState;

/// The housekeeping's name in the loop, in its commits' log rows, in their audit records and in their events.
pub const NAME: &str = "catalog.branch_cleanup";

/// How many rows are read at a time.
pub(super) const BATCH: i64 = 100;

/// A step begins no table or branch after this long. With the bounds below, the last table it began ends within the
/// loop's lease of 30 s.
pub(super) const BUDGET: Duration = Duration::from_secs(5);

/// The bound of each of a table's two reads of its metadata and of the write of the new file.
pub(super) const FILE_WITHIN: Duration = Duration::from_secs(5);

/// The housekeeping work that ends discarded branches, every minute.
#[derive(Debug)]
pub struct BranchCleanup {
    state: IcebergState,
    budget: Duration,
    batch: i64,
    /// The last table a step took before its budget ended: the next step goes on after it.
    after: Mutex<Option<HeldTable>>,
}

impl BranchCleanup {
    /// The housekeeping over every workspace of `state`'s store, committing through `state`.
    #[must_use]
    pub fn new(mut state: IcebergState) -> Self {
        state.commit_limits.check_within = FILE_WITHIN;
        state.commit_limits.write_within = FILE_WITHIN;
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

    /// Removes the branch's ref from one table, then the table's row of the branch. A table that takes no commit now
    /// is left to the next run.
    async fn release(&self, held: &HeldTable) -> Result<(), StoreError> {
        let name = ref_name(held.branch_id);
        let place = (held.org_id, held.workspace_id);
        let mut tx = self.state.store.workspace(place.0, place.1).await?;
        let step = prepare_work(
            &self.state,
            &mut tx,
            place,
            (NAME, Some(held.branch_id)),
            held.table_id,
        )
        .await;
        tx.rollback().await?;
        let step = match step {
            Ok(Some(step)) => step,
            Ok(None) => return Ok(()),
            Err(e) => return later(held, e),
        };
        let stored = tokio::time::timeout(FILE_WITHIN, step.metadata(&self.state))
            .await
            .unwrap_or_else(|_| {
                Err(IcebergError::ObjectStore(
                    "the metadata file took too long to read".to_owned(),
                ))
            });
        let stored = match stored {
            Ok(stored) => stored,
            Err(e) => return later(held, e),
        };
        let has_ref = stored
            .as_ref()
            .and_then(|m| m.as_map().get("refs"))
            .and_then(|refs| refs.get(&name))
            .is_some_and(|r| !r.is_null());
        let without = if has_ref {
            let update = Update::RemoveSnapshotRef { name };
            let support_id = support_id();
            match run(&self.state, step, &[], &[update], None, &support_id).await {
                Ok((location, _)) => Some(location),
                Err(failed) => return later(held, failed.error),
            }
        } else {
            step.base().map(str::to_owned)
        };
        let mut tx = self.state.store.workspace(place.0, place.1).await?;
        store::release(&mut tx, held, without.as_deref()).await?;
        tx.commit().await
    }

    /// Ends the operation of a branch none of whose tables outside the trash holds its ref, and removes the branch
    /// when no table holds it at all.
    async fn end(&self, branch: &Ended) -> Result<(), StoreError> {
        let &Ended {
            org_id,
            workspace_id,
            id,
        } = branch;
        let mut tx = self.state.store.workspace(org_id, workspace_id).await?;
        if store::lock(&mut tx, id).await? {
            let (all, live) = store::held(&mut tx, id).await?;
            if live > 0 {
                // An `UNDROP` since the read: the table comes first.
                return tx.rollback().await;
            }
            if all == 0 {
                store::remove(&mut tx, id).await?;
            } else if let Some(operation) = store::open_discard(&mut tx, id).await? {
                store::progress(&mut tx, operation, &json!({ "tables_in_trash": all })).await?;
            }
        }
        // A purged table takes its own branch with it, whose operation may still be open.
        if let Some(operation) = store::open_discard(&mut tx, id).await? {
            operation::finish(
                &mut tx,
                Scope::Workspace(workspace_id),
                OperationId::from_uuid(operation),
                &Outcome::Succeeded(None),
            )
            .await
            .map_err(|e| refused(id, &e))?;
        }
        tx.commit().await
    }

    fn cursor(&self, to: Option<HeldTable>) -> Option<HeldTable> {
        std::mem::replace(
            &mut *self.after.lock().unwrap_or_else(PoisonError::into_inner),
            to,
        )
    }

    /// Takes the tables after the cursor; whether the budget ended first.
    async fn refs(
        &self,
        tx: &mut CrossOrgTx,
        started: Instant,
        failed: &mut Option<StoreError>,
    ) -> Result<bool, StoreError> {
        let mut after = self.cursor(None);
        loop {
            let due = store::held_tables(tx, after.as_ref(), self.batch).await?;
            for held in &due {
                if let Err(e) = self.release(held).await {
                    failed.get_or_insert(e);
                }
                if started.elapsed() >= self.budget {
                    self.cursor(Some(*held));
                    return Ok(true);
                }
            }
            if i64::try_from(due.len()).unwrap_or(i64::MAX) < self.batch {
                return Ok(false);
            }
            after = due.last().copied();
        }
    }

    /// Ends the branches whose tables are done; whether the budget ended first.
    async fn ends(
        &self,
        tx: &mut CrossOrgTx,
        started: Instant,
        failed: &mut Option<StoreError>,
    ) -> Result<bool, StoreError> {
        let mut after = None;
        loop {
            let due = store::ended(tx, after, self.batch).await?;
            for branch in &due {
                if let Err(e) = self.end(branch).await {
                    failed.get_or_insert(e);
                }
                if started.elapsed() >= self.budget {
                    return Ok(true);
                }
            }
            if i64::try_from(due.len()).unwrap_or(i64::MAX) < self.batch {
                return Ok(false);
            }
            after = due.last().map(|b| b.id);
        }
    }
}

/// What a refusal of the commit path means here: a freeze, another commit that won or a table that went leaves the ref
/// to the next run; anything else is a failure to tell.
fn later(held: &HeldTable, error: IcebergError) -> Result<(), StoreError> {
    match error {
        IcebergError::Admission(_)
        | IcebergError::CommitFailed(_)
        | IcebergError::CommitDeadline
        | IcebergError::NoSuchTable(_) => Ok(()),
        e => Err(failure(
            "branch cleanup",
            (held.branch_id, held.table_id),
            e,
        )),
    }
}

/// The failure of the work `what` on one table of a branch.
pub(super) fn failure(
    what: &str,
    (branch, table): (Uuid, Uuid),
    error: IcebergError,
) -> StoreError {
    match error {
        IcebergError::Transaction(e) => e,
        // A metadata file that is missing or is none (`route::stored`): say whose it is.
        IcebergError::Store(sqlx::Error::Decode(cause)) => {
            StoreError::Refused(format!("{what}: branch {branch}, table {table}: {cause}"))
        }
        IcebergError::Store(e) => e.into(),
        IcebergError::ObjectStore(cause) => StoreError::Refused(format!(
            "{what}: branch {branch}, table {table}: the object store: {cause}"
        )),
        e => StoreError::Refused(format!("{what}: branch {branch}, table {table}: {e}")),
    }
}

/// A new support id for one commit, as a request has one (a v7 UUID's bytes are never all zero).
pub(crate) fn support_id() -> String {
    SupportId::from_bytes(Uuid::now_v7().into_bytes())
        .map_or_else(|_| NAME.to_owned(), |id| id.to_string())
}

fn refused(branch: Uuid, error: &ApiError) -> StoreError {
    StoreError::Refused(format!(
        "branch cleanup: branch {branch}: its operation does not end: {} ({})",
        error.message(),
        error.cause().map_or("no cause", |c| c.as_str()),
    ))
}

impl Work for BranchCleanup {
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
            let more = self.refs(tx, started, &mut failed).await?
                || self.ends(tx, started, &mut failed).await?;
            match failed {
                // The loop tries again after its delay, from the cursor on.
                Some(e) => Err(e),
                None if more => Ok(Step::More),
                None => Ok(Step::Done),
            }
        })
    }
}

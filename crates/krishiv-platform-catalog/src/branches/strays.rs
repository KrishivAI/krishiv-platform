// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The daily check for refs `krishiv-branch-<id>` in a table's metadata whose branch does not hold the table.
//!
//! No such ref should exist: the housekeeping removes a `branch_tables` row only after it has seen the metadata
//! without the ref. If one is there all the same (a defect, or a store restored to an older time), nothing removes it
//! and the snapshots behind it are never freed. The check changes nothing; it tells the operator.
//!
//! It reads the metadata of the tables that `commit_log` says a branch wrote, and no other: only a commit through a
//! branch makes its ref. A table whose last commit through a branch is older than the log (400 days) is not read.

use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

use crate::branches::REF_PREFIX;
use crate::branches::cleanup::{BATCH, BUDGET, FILE_WITHIN};
use crate::branches::store::{self, WrittenTable};
use crate::iceberg::commit::route::read_for_work;
use crate::iceberg::error::IcebergError;
use crate::iceberg::routes::IcebergState;

/// The check's name in the loop.
pub const NAME: &str = "catalog.branch_ref_check";

/// What the check tells of one table. Its text is one line of ids for an operator, with no name a user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The table's organization.
    pub org_id: Uuid,
    /// The table's workspace.
    pub workspace_id: Uuid,
    /// The table.
    pub table_id: Uuid,
    /// What was found.
    pub what: Found,
}

/// What the check found on one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Refs of branches that do not hold the table, by what follows the prefix in their names.
    Strays(Vec<String>),
    /// The metadata could not be read, so the table is not checked before the next day.
    Unread(String),
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "table {} of workspace {} of organization {}: ",
            self.table_id, self.workspace_id, self.org_id
        )?;
        match &self.what {
            Found::Strays(branches) => write!(
                f,
                "its metadata has refs of branches that do not hold it, which keep their snapshots: {branches:?}"
            ),
            Found::Unread(cause) => write!(f, "its metadata could not be read: {cause:?}"),
        }
    }
}

/// The housekeeping work that looks for stray refs, once a day.
pub struct StrayRefs {
    state: IcebergState,
    report: Box<dyn Fn(&Finding) + Send + Sync>,
    budget: Duration,
    batch: i64,
    /// The last table a step took before its budget ended: the next step goes on after it.
    after: Mutex<Option<Uuid>>,
}

impl fmt::Debug for StrayRefs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrayRefs").finish_non_exhaustive()
    }
}

impl StrayRefs {
    /// The check over every workspace of `state`'s store; `report` is told each finding as it is made.
    #[must_use]
    pub fn new(state: IcebergState, report: impl Fn(&Finding) + Send + Sync + 'static) -> Self {
        Self {
            state,
            report: Box::new(report),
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

    async fn check(&self, table: &WrittenTable) -> Result<Option<Found>, StoreError> {
        let place = (table.org_id, table.workspace_id);
        let read = read_for_work(&self.state, place, NAME, table.table_id, None, FILE_WITHIN).await;
        let (location, metadata) = match read {
            Ok(Some((location, Ok(metadata)))) => (location, metadata),
            // Told, not failed: a failure would start the day's check again after a minute.
            Ok(Some((_, Err(what)))) => return Ok(Some(Found::Unread(what))),
            Ok(None) => return Ok(None),
            Err(IcebergError::Transaction(e)) => return Err(e),
            Err(IcebergError::Store(e)) => return Err(e.into()),
            Err(IcebergError::ObjectStore(cause)) => return Ok(Some(Found::Unread(cause))),
            Err(e) => return Ok(Some(Found::Unread(e.to_string()))),
        };
        let branches: Vec<String> = metadata
            .as_map()
            .get("refs")
            .and_then(serde_json::Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(_, r)| !r.is_null())
            .filter_map(|(name, _)| name.strip_prefix(REF_PREFIX).map(str::to_owned))
            .collect();
        if branches.is_empty() {
            return Ok(None);
        }
        let mut tx = self.state.store.workspace(place.0, place.1).await?;
        let strays = store::not_holding(&mut tx, table.table_id, &location, &branches).await?;
        tx.rollback().await?;
        Ok(Some(Found::Strays(strays)).filter(|found| *found != Found::Strays(Vec::new())))
    }

    fn cursor(&self, to: Option<Uuid>) -> Option<Uuid> {
        std::mem::replace(
            &mut *self.after.lock().unwrap_or_else(PoisonError::into_inner),
            to,
        )
    }
}

impl Work for StrayRefs {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(24)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let started = Instant::now();
            let mut after = self.cursor(None);
            loop {
                // A failed step keeps its place, so the retry tells nothing twice.
                let due = match store::once_written(tx, after, self.batch).await {
                    Ok(due) => due,
                    Err(e) => {
                        self.cursor(after);
                        return Err(e.into());
                    }
                };
                for table in &due {
                    let found = match self.check(table).await {
                        Ok(found) => found,
                        Err(e) => {
                            self.cursor(after);
                            return Err(e);
                        }
                    };
                    if let Some(what) = found {
                        (self.report)(&Finding {
                            org_id: table.org_id,
                            workspace_id: table.workspace_id,
                            table_id: table.table_id,
                            what,
                        });
                    }
                    after = Some(table.table_id);
                    if started.elapsed() >= self.budget {
                        self.cursor(after);
                        return Ok(Step::More);
                    }
                }
                if i64::try_from(due.len()).unwrap_or(i64::MAX) < self.batch {
                    return Ok(Step::Done);
                }
            }
        })
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The records tables' housekeeping: the sweep of the install's denial counters into summary records, registered in
//! the housekeeping loop as `records.install_denial_sweep`, and the organizations' ([`denials`], AU-T7) as
//! `records.denial_sweep`, the day partitions ([`partitions`], AU-T8) as `records.partitions`, and the retention
//! deletes ([`retention`], AU-T8) as `records.retention`; what the last two count is in [`counters`]; the one
//! record an action writes is [`audit`]; the periods and legal holds a tenant sets are [`settings`]; the
//! workspace's phase-1 usage read (`GET /api/v1/w/{ws}/usage`) is [`usage`]; the query of a job's
//! statement, before its engine has it, is [`job_query`]; the rows of agent tool calls are written by [`activity`].

pub mod activity;
pub mod audit;
pub mod counters;
pub mod denials;
pub mod job_query;
pub mod partitions;
pub mod query_rules;
pub mod retention;
pub mod settings;
pub mod usage;

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};

use crate::queue::housekeeping::{BoxFuture, Step, Work};
use crate::{CrossOrgTx, Store, StoreError};

/// Counter rows one step sweeps; a full step asks for another at once.
pub const SWEEP_BATCH: i32 = 1_000;

/// The records area's work, registered by every process that runs the housekeeping loop; the partition work
/// makes its calls through `store`'s housekeeping connection, and it and the retention deletes count into
/// `counters`, which the process reads into its metrics.
#[must_use]
pub fn records_work(
    store: &Store,
    counters: &Arc<counters::RecordsCounters>,
) -> Vec<Arc<dyn Work>> {
    vec![
        Arc::new(InstallDenialSweep),
        Arc::new(DenialSweep),
        Arc::new(partitions::Partitions::new(
            store.clone(),
            Arc::clone(counters),
        )),
        Arc::new(retention::RetentionDeletes::new(Arc::clone(counters))),
    ]
}

/// Every minute, `install_denial_sweep()`: the counter rows of `install_denial_counts` whose minute ended at least
/// two minutes ago are deleted, each with its summary record in `install_audit_records` when its cap stopped
/// denials, in one statement of the fenced transaction.
#[derive(Debug, Clone, Copy)]
pub struct InstallDenialSweep;

impl Work for InstallDenialSweep {
    fn name(&self) -> &'static str {
        "records.install_denial_sweep"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let swept = sqlx::query_scalar!(
                r#"SELECT install_denial_sweep($1) AS "swept!""#,
                SWEEP_BATCH
            )
            .fetch_one(&mut **tx)
            .await?;
            Ok(if swept >= SWEEP_BATCH {
                Step::More
            } else {
                Step::Done
            })
        })
    }
}

/// Every minute, [`denials::sweep_denials`]: the counter rows of `audit_denial_counts` and
/// `org_audit_denial_counts` whose minute ended at least two minutes ago are deleted, each with its summary record
/// when its cap stopped denials.
/// One holder per step, so the loop steps until no holder has a due row.
#[derive(Debug, Clone, Copy)]
pub struct DenialSweep;

impl Work for DenialSweep {
    fn name(&self) -> &'static str {
        "records.denial_sweep"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // One holder a transaction: another pass while a holder had rows due.
            let swept = denials::sweep_denials(tx, i64::from(SWEEP_BATCH)).await?;
            Ok(if swept > 0 { Step::More } else { Step::Done })
        })
    }
}

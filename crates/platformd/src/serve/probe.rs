// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ops listener's probes: `/readyz` and `/metrics`, and the bounded reads of the install-wide rows.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::Metrics;
use krishiv_platform_api::serve::{OpsProbe, ProbeFuture};
use krishiv_platform_catalog::{FoldVersionError, check_fold_version};
use krishiv_platform_computes::start_queue;
use krishiv_platform_records::serve::IngestCounters;
use krishiv_platform_store::migrate::{self, SchemaCompat};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::StartQueue;

use super::reports::records_totals;
use super::{RELEASE, log};
use crate::log_text::log_error;

/// The limit on `/readyz`'s read of the compatibility row and on `/metrics`' of the queue of starts.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// The server-side limit (`lock_timeout` and `statement_timeout`) on each statement of that read, under
/// [`PROBE_TIMEOUT`]: a read the client gives up on would otherwise hold its pooled connection until the server
/// answers, and a few probes against a locked row or a slow database would empty the cross-organization pool.
pub(super) const PROBE_STATEMENT_TIMEOUT: &str =
    "SET LOCAL lock_timeout = '1500ms'; SET LOCAL statement_timeout = '1500ms'";

/// `/readyz`'s answer: the serving flag (set once the process serves, cleared when shutdown begins), and-ed with
/// a read of the compatibility row on each probe.
#[derive(Debug)]
pub(super) struct Ready {
    pub(super) serving: AtomicBool,
    pub(super) store: Store,
    /// The answers the public and ops listeners' frames counted.
    pub(super) metrics: Arc<Metrics>,
    /// What this process's records ingest counted.
    pub(super) records: Arc<IngestCounters>,
}

impl OpsProbe for Ready {
    fn ready(&self) -> ProbeFuture<'_, bool> {
        let serving = self.serving.load(Ordering::Acquire);
        Box::pin(async move {
            if !serving {
                return false;
            }
            match tokio::time::timeout(PROBE_TIMEOUT, read_compat(&self.store)).await {
                Ok(Ok(Some(compat))) => compat.admits(RELEASE),
                Ok(Ok(None)) => {
                    log("readyz_failed", "the compatibility row is missing");
                    false
                }
                Ok(Err(e)) => {
                    log_error("readyz_failed", None, &e);
                    false
                }
                Err(_) => {
                    log("readyz_failed", "the compatibility row read timed out");
                    false
                }
            }
        })
    }

    fn metrics(&self) -> ProbeFuture<'_, String> {
        Box::pin(async move {
            let queue = match tokio::time::timeout(PROBE_TIMEOUT, read_starts(&self.store)).await {
                Ok(Ok(queue)) => Some(queue),
                Ok(Err(e)) => {
                    log_error("metrics_read_failed", None, &e);
                    None
                }
                Err(_) => {
                    log("metrics_read_failed", "the queue of starts read timed out");
                    None
                }
            };
            self.metrics
                .records_ingest(records_totals(self.records.snapshot()));
            self.metrics.render_with(queue)
        })
    }
}

/// The compatibility row, read on the cross-organization pool (the row is granted to it), each statement bounded
/// on the server by [`PROBE_STATEMENT_TIMEOUT`].
pub(super) async fn read_compat(store: &Store) -> Result<Option<SchemaCompat>, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::raw_sql(PROBE_STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await?;
    let compat = migrate::schema_compat(&mut tx).await?;
    tx.rollback().await?;
    Ok(compat)
}

/// The install's queue of starts, read as [`read_compat`] reads its row.
pub(super) async fn read_starts(store: &Store) -> Result<StartQueue, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::raw_sql(PROBE_STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await?;
    let queue = start_queue::counts(&mut tx, Timestamp::now()).await?;
    tx.rollback().await?;
    Ok(queue)
}

/// The catalog's check that the stored name keys were made by this build's fold (`catalog.md` section 3.2), read as
/// [`read_compat`] reads. The store's own failure stays a [`StoreError`], so the outer result is the read's.
pub(super) async fn read_fold_version(
    store: &Store,
) -> Result<Result<(), FoldVersionError>, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::raw_sql(PROBE_STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await?;
    let checked = match check_fold_version(&mut tx).await {
        Err(FoldVersionError::Store(e)) => return Err(e.into()),
        checked => checked,
    };
    tx.rollback().await?;
    Ok(checked)
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the module counts. The instruments are the telemetry crate's
//! ([`Metrics`]). A transaction that ends runs answers their [`RunEnd`]s, and its caller counts them once it committed.

use std::time::Duration;

use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use sqlx::Row as _;

use crate::model::{RunState, TriggerKind, WaitReason};

/// The label of a trigger kind a newer release wrote.
const OTHER: &str = "other";

/// A run that ended in a transaction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RunEnd {
    pub(crate) state: RunState,
    /// `None` for a kind of a newer release.
    pub(crate) trigger: Option<TriggerKind>,
    /// The time since its start; `None` when it never started.
    pub(crate) ran: Option<Duration>,
}

impl RunEnd {
    /// Counts the run; only after the commit.
    pub(crate) fn count(self, metrics: &Metrics) {
        metrics.job_run_ended(
            self.state.as_str(),
            self.trigger.map_or(OTHER, TriggerKind::as_str),
            self.ran,
        );
    }
}

/// Seconds the database answered, as a duration; a negative or absent one is `None`.
pub(crate) fn seconds(seconds: Option<f64>) -> Option<Duration> {
    seconds.and_then(|s| Duration::try_from_secs_f64(s).ok())
}

/// How many runs of every organization wait, for each reason this release knows.
pub(crate) async fn waiting(store: &Store) -> Result<Vec<(&'static str, u64)>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query(
        "SELECT wait_reason, count(*) AS runs FROM runs \
         WHERE state = 'waiting' AND wait_reason IS NOT NULL GROUP BY wait_reason",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let mut counts: Vec<(&'static str, u64)> =
        WaitReason::ALL.iter().map(|r| (r.as_str(), 0)).collect();
    for row in rows {
        let reason: String = row.try_get("wait_reason")?;
        if let Some((_, n)) = counts.iter_mut().find(|(known, _)| *known == reason) {
            *n = u64::try_from(row.try_get::<i64, _>("runs")?).unwrap_or(0);
        }
    }
    Ok(counts)
}

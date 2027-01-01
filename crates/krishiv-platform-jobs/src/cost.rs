// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a run cost: its share of the usage hours at the operator's rates of today.
//!
//! Whoever may read a run sees its cost: it is one sum for the run, not the usage rows behind it.

use krishiv_platform_api::store_error;
use krishiv_platform_api::usage::cost_of;
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::usage::{HOURS_KEPT_DAYS, run_sizes};
use krishiv_platform_types::{ApiError, PlatformId as _, RunId};

use crate::api::Run;
use crate::jobs::{Jobs, database_now};

/// How long after a run was queued all its hours are still there: an hour less than they are kept, since the hour a
/// run was queued in starts before it.
const WHOLE_MICROS: i64 = (HOURS_KEPT_DAYS * 24 - 1) * 3_600_000_000;

impl Jobs {
    /// Fills [`Run::cost`] and [`Run::currency`] of each run, given with when it was queued (microseconds).
    pub(crate) async fn add_costs<'a>(
        &self,
        tx: &mut TenantTx,
        runs: impl Iterator<Item = (&'a mut Run, i64)>,
    ) -> Result<(), ApiError> {
        let runs: Vec<_> = runs
            .map(|(run, queued)| {
                run.currency = self.currency;
                (run, queued)
            })
            .collect();
        if self.rates.is_empty() {
            return Ok(());
        }
        let since = database_now(tx).await?.as_microsecond() - WHOLE_MICROS;
        let mut wanted: Vec<_> = runs
            .into_iter()
            .filter(|(_, queued)| *queued > since)
            .filter_map(|(run, _)| Some((run.id.parse::<RunId>().ok()?.as_uuid(), run)))
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let ids: Vec<_> = wanted
            .iter()
            .map(|(id, run)| (*id, run.id.clone()))
            .collect();
        let sizes = run_sizes(tx, &ids).await.map_err(store_error)?;
        for (id, run) in &mut wanted {
            run.cost = sizes.get(id).and_then(|s| cost_of(&self.rates, s));
        }
        Ok(())
    }
}

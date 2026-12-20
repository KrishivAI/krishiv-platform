// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the records tables' retention work counts: the rows the hourly deletes removed per class, the rows held
//! because their export has not taken them (a gauge, set each run), the plans with no default for some class, the
//! partition drops that answered `busy` or `unexported`, and the retention holder steps that failed. A step's
//! counts are applied once the loop has committed it, so a step committed just before another copy takes the work
//! over is deleted but not counted (the counter may undercount after a take-over, never overcount). The store has
//! no metrics registry: the process that runs the housekeeping loop holds one [`RecordsCounters`], passes it to
//! [`super::records_work`] and reads [`RecordsCounters::snapshot`] into its own metrics. Every label value is a
//! `&'static str` of a closed list (a table this crate knows, a class, a plan name of `organizations_plan_check`).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

/// The counts at one moment; each map is keyed by its metric's one label value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecordsCounts {
    /// `krishiv_platform_retention_rows_deleted_total{class}` (section 14's name).
    pub rows_deleted: BTreeMap<&'static str, u64>,
    /// `krishiv_platform_records_held_unexported_rows{table}`, a gauge: the last finished run's rows.
    pub held_unexported: BTreeMap<&'static str, u64>,
    /// `krishiv_platform_records_retention_default_missing_total{plan}`, once a run per plan.
    pub default_missing: BTreeMap<&'static str, u64>,
    /// `krishiv_platform_records_partition_busy_total{table}`.
    pub partition_busy: BTreeMap<&'static str, u64>,
    /// `krishiv_platform_records_partition_unexported_total{table}`.
    pub partition_unexported: BTreeMap<&'static str, u64>,
    /// `krishiv_platform_records_retention_holder_failures_total`: holder steps of the retention deletes that failed
    /// and were skipped (the run goes on and finishes; the holder is tried again next run).
    pub holder_failures: u64,
    /// The last such failure (`holder <org> / <workspace>: <error>`), for the process's log.
    pub last_holder_failure: Option<String>,
    /// `krishiv_platform_diagnoses_total{cause}` (OP-1 piece 6): diagnoses stored for a query that had none, by
    /// cause, counted once their transaction committed. The task that stores them is the records crate's.
    pub diagnoses_stored: BTreeMap<&'static str, u64>,
}

/// The counts, shared by the records work and the process's metrics.
#[derive(Debug, Default)]
pub struct RecordsCounters {
    counts: Mutex<RecordsCounts>,
}

impl RecordsCounters {
    /// The counts now.
    #[must_use]
    pub fn snapshot(&self) -> RecordsCounts {
        self.with(|c| c.clone())
    }

    /// Counts one stored diagnosis per cause in `causes` (each a word of the closed `cause` list).
    pub fn add_diagnoses_stored(&self, causes: &[&'static str]) {
        if causes.is_empty() {
            return;
        }
        self.with(|c| {
            for cause in causes {
                add(&mut c.diagnoses_stored, cause, 1);
            }
        });
    }

    /// Runs `f` on the counts; a panic elsewhere while they were held leaves them as they were, never lost.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut RecordsCounts) -> T) -> T {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut counts)
    }
}

/// Adds `n` to `key`'s count.
pub(crate) fn add(map: &mut BTreeMap<&'static str, u64>, key: &'static str, n: u64) {
    *map.entry(key).or_default() += n;
}

/// The plan names of `organizations_plan_check` as label values; a name outside it (which the constraint refuses)
/// reads `other`.
#[must_use]
pub(crate) fn plan_label(plan: &str) -> &'static str {
    match plan {
        "open" => "open",
        "trial" => "trial",
        "pro" => "pro",
        "ultra" => "ultra",
        "enterprise" => "enterprise",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_outside_the_constraint_is_one_label() {
        assert_eq!(plan_label("pro"), "pro");
        assert_eq!(plan_label("gold"), "other");
    }

    #[test]
    fn counts_add_up() {
        let counters = RecordsCounters::default();
        counters.with(|c| {
            add(&mut c.rows_deleted, "history", 2);
            add(&mut c.rows_deleted, "history", 3);
        });
        assert_eq!(counters.snapshot().rows_deleted.get("history"), Some(&5));
    }
}

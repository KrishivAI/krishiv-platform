// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the job loops are handed: a member's memory by size, and the log of the diagnoses task's failures, and the
//! ingest counts as the metrics page takes them.

use krishiv_platform_records::alert_eval::AlertFailure;
use std::sync::Arc;

use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_records::diagnoses::{DiagnosesFailure, MemoryOfSize};
use krishiv_platform_records::serve::IngestTotals;
use krishiv_platform_telemetry::metrics::RecordsIngest;

use super::log;
use crate::log_text::log_error;
/// A member's memory by its size name: the size's memory times its machines; `None` for a name the list no longer
/// has or a product past `i64`.
pub(super) fn memory_of_size(sizes: SizeList) -> MemoryOfSize {
    Arc::new(move |name: &str| {
        let size = sizes.get(name).ok()?;
        let bytes = size.memory_bytes.checked_mul(u64::from(size.machines))?;
        i64::try_from(bytes).ok()
    })
}

/// A workspace whose alert rules could not be checked.
pub(super) fn log_alert_failure(failure: &AlertFailure<'_>) {
    log_error(
        "alert_rules_workspace_failed",
        Some(&format!(
            "org {} workspace {}",
            failure.org_id, failure.workspace_id
        )),
        failure.error,
    );
}

/// The diagnoses task's failures: a rule that panicked (by name), a query or a workspace whose transaction the
/// database refused (its error through [`log_error`], which keeps the database's words out).
pub(super) fn log_diagnoses_failure(failure: &DiagnosesFailure<'_>) {
    match failure {
        DiagnosesFailure::RuleFailed { rule } => log("diagnosis_rule_failed", rule),
        DiagnosesFailure::Query {
            org_id,
            workspace_id,
            error,
        } => log_error(
            "diagnosis_query_failed",
            Some(&format!("org {org_id} workspace {workspace_id}")),
            *error,
        ),
        DiagnosesFailure::Workspace {
            org_id,
            workspace_id,
            error,
        } => log_error(
            "diagnosis_workspace_failed",
            Some(&format!("org {org_id} workspace {workspace_id}")),
            *error,
        ),
    }
}

/// The ingest's totals under the names the metrics show.
pub(super) fn records_totals(t: IngestTotals) -> RecordsIngest {
    RecordsIngest {
        taken: t.batches,
        refused: t.refused,
        applied: t.applied,
        duplicate: t.duplicates,
        stale: t.stale,
        late: t.late,
        rejected: t.rejected,
        partial: t.partial,
        invalid: t.invalid,
        unknown_state: t.unknown_state,
        too_old: t.too_old,
        clock_ahead: t.clock_ahead,
        buffer_full: t.buffer_full,
    }
}

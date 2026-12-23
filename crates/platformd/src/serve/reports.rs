// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the job loops are handed: a member's memory by size, the cores and cost of each size, and the log of the
//! diagnoses task's failures.

use std::collections::BTreeMap;
use std::sync::Arc;

use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_records::diagnoses::{DiagnosesFailure, MemoryOfSize};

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

/// The cores of each size of the operator's list, on all its machines, for the usage split. A size too large for the
/// column is left out, as one that is in no list.
pub(super) fn size_cores() -> BTreeMap<String, i32> {
    SizeList::open_default()
        .all()
        .iter()
        .filter_map(|s| {
            Some((
                s.name.clone(),
                s.cpu.checked_mul(s.machines)?.try_into().ok()?,
            ))
        })
        .collect()
}

/// The operator's cost of an hour of each size that has one, for the usage answer.
pub(super) fn size_rates() -> BTreeMap<String, u64> {
    SizeList::open_default()
        .all()
        .iter()
        .filter_map(|s| Some((s.name.clone(), s.cost_per_hour?)))
        .collect()
}

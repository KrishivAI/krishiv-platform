// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the usage answers take from the operator's list of sizes: the cores and the cost of each.

use std::collections::BTreeMap;

use krishiv_platform_computes::sizes::SizeList;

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

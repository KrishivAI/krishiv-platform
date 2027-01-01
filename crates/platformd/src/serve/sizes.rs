// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the usage answers take from the operator's list of sizes: the cores and the cost of each, and their order.

use std::collections::BTreeMap;

use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_cost::watch::{SizeStep, Sizes};

/// The cores of each size of the operator's list, on all its machines, for the usage split. A size too large for the
/// column is left out, as one that is in no list.
pub(super) fn size_cores(sizes: &SizeList) -> BTreeMap<String, i32> {
    sizes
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
pub(super) fn size_rates(sizes: &SizeList) -> BTreeMap<String, u64> {
    sizes
        .all()
        .iter()
        .filter_map(|s| Some((s.name.clone(), s.cost_per_hour?)))
        .collect()
}

/// The list as budgets, the forecast and the advice on sizes read it.
pub(super) fn cost_sizes(sizes: &SizeList) -> Sizes {
    Sizes {
        cores: size_cores(sizes),
        rates: size_rates(sizes),
        steps: sizes
            .all()
            .iter()
            .map(|s| SizeStep {
                name: s.name.clone(),
                cores: s.cpu,
                memory_bytes: s.memory_bytes,
                available: s.available,
            })
            .collect(),
    }
}

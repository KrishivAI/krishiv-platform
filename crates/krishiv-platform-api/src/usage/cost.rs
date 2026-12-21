// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The cost of running time at the operator's rates.
//!
//! A size's cost is rounded down once, over the whole answer; the groups share that amount by largest remainder, so they
//! add up to it. Without a rate for every size that ran there is no cost: a part of it would look like the whole.

use std::collections::BTreeMap;

/// Microseconds in an hour.
const HOUR: i128 = 3_600_000_000;

/// What [`price`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Priced {
    /// The cost of everything; `None` without a rate for each size that ran.
    pub total: Option<i64>,
    /// The cost of each group, in their order.
    pub groups: Vec<Option<i64>>,
    /// The sizes that ran and have no rate.
    pub missing: Vec<String>,
}

/// Prices `totals`, the microseconds that cost by size, and the `groups` of it. The groups may be a part of everything.
pub(super) fn price<'a>(
    rates: &BTreeMap<String, u64>,
    totals: &BTreeMap<String, i64>,
    groups: impl Iterator<Item = &'a BTreeMap<String, i64>>,
) -> Priced {
    let groups: Vec<_> = groups.collect();
    let missing: Vec<String> = totals
        .keys()
        .filter(|size| !rates.contains_key(*size))
        .cloned()
        .collect();
    if rates.is_empty() || !missing.is_empty() {
        return Priced {
            total: None,
            groups: vec![None; groups.len()],
            missing,
        };
    }
    let mut total = 0;
    let mut costs = vec![0; groups.len()];
    for (size, us) in totals {
        let rate = i128::from(rates.get(size).copied().unwrap_or(0));
        let of_groups: Vec<i128> = groups
            .iter()
            .map(|g| i128::from(g.get(size).copied().unwrap_or(0)))
            .collect();
        // What the groups leave out has its own share, the last one.
        let rest = i128::from(*us) - of_groups.iter().sum::<i128>();
        let exact: Vec<i128> = of_groups
            .iter()
            .chain([&rest])
            .map(|us| us * rate)
            .collect();
        let amount = (i128::from(*us) * rate).div_euclid(HOUR);
        total += amount;
        for (cost, share) in costs.iter_mut().zip(shares(amount, &exact)) {
            *cost += share;
        }
    }
    let shown = |cost: i128| i64::try_from(cost).ok();
    Priced {
        total: shown(total),
        groups: costs.into_iter().map(shown).collect(),
        missing,
    }
}

/// `exact / HOUR` in whole units that add up to `amount`, the sum of `exact` over [`HOUR`] rounded down. The units that
/// rounding each one down leaves go to the largest remainders, the first one first.
fn shares(amount: i128, exact: &[i128]) -> Vec<i128> {
    let mut whole: Vec<i128> = exact.iter().map(|e| e.div_euclid(HOUR)).collect();
    let left = usize::try_from(amount - whole.iter().sum::<i128>()).unwrap_or(0);
    let mut order: Vec<usize> = (0..exact.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(exact[*i].rem_euclid(HOUR)));
    for i in order.into_iter().take(left) {
        whole[i] += 1;
    }
    whole
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000_000;

    fn sizes(of: &[(&str, i64)]) -> BTreeMap<String, i64> {
        of.iter().map(|(s, us)| ((*s).to_owned(), *us)).collect()
    }

    fn rates(of: &[(&str, u64)]) -> BTreeMap<String, u64> {
        of.iter()
            .map(|(s, rate)| ((*s).to_owned(), *rate))
            .collect()
    }

    #[test]
    fn the_groups_add_up_to_the_total() {
        // Three times 20 minutes at 100 an hour: 33.3 each, and one unit more for the first.
        let third = sizes(&[("S", 20 * MINUTE)]);
        let p = price(
            &rates(&[("S", 100)]),
            &sizes(&[("S", 60 * MINUTE)]),
            [&third, &third, &third].into_iter(),
        );
        assert_eq!(p.total, Some(100));
        assert_eq!(p.groups, [Some(34), Some(33), Some(33)]);
        assert!(p.missing.is_empty());
    }

    #[test]
    fn a_correction_below_zero_and_groups_left_out_keep_the_sum() {
        let groups = [
            sizes(&[("S", -10 * MINUTE)]),
            sizes(&[("S", 25 * MINUTE), ("M", 7 * MINUTE)]),
        ];
        // 50 minutes of S are in groups that are not shown.
        let p = price(
            &rates(&[("S", 101), ("M", 13)]),
            &sizes(&[("S", 65 * MINUTE), ("M", 7 * MINUTE)]),
            groups.iter(),
        );
        // S: 109.4 in all; -16.8, 42.08 and 84.2 (not shown), down to -17, 42 and 84: their sum is 109 already.
        // M: 1.5 in all and in the second group.
        assert_eq!(p.total, Some(110));
        assert_eq!(p.groups, [Some(-17), Some(43)]);
    }

    #[test]
    fn a_size_without_a_rate_leaves_no_cost_at_all() {
        let totals = sizes(&[("L", 1), ("S", 60 * MINUTE)]);
        let p = price(&rates(&[("S", 100)]), &totals, [&totals].into_iter());
        assert_eq!((p.total, p.groups), (None, vec![None]));
        assert_eq!(p.missing, ["L"]);
        let nothing = BTreeMap::new();
        assert_eq!(price(&rates(&[]), &nothing, [].into_iter()).total, None);
        assert_eq!(
            price(&rates(&[("S", 100)]), &nothing, [].into_iter()).total,
            Some(0)
        );
    }
}

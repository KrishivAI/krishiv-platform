// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rules themselves, on plain values: no database and no clock. Times are microseconds since the epoch.

use crate::iceberg::commit::stats::{CommitStats, Moved};

/// A minute, in microseconds.
const MINUTE: i64 = 60_000_000;
/// The least window and the least time to *Late*.
const HOUR: i64 = 60 * MINUTE;
/// The most that a window can be.
const MAX_WINDOW: i64 = 6 * HOUR;
/// The closed loads that a table keeps, and the most that a median is taken of.
pub const KEPT: usize = 20;
/// The earlier loads before any rule can fire.
pub const WARM_UP: usize = 5;

/// A run of data commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Load {
    /// Its first commit.
    pub first: i64,
    /// Its last commit.
    pub last: i64,
    /// Its commits.
    pub commits: i32,
    /// The rows after its last commit, when that is known.
    pub end_count: Option<i64>,
    /// The rows that its appends added; `None` when it had none.
    pub appended: Option<i64>,
    /// `appended` is all of them.
    pub appends_known: bool,
    /// One of its commits was not a delete only.
    pub added_rows: bool,
    /// The operations of its commits, each once.
    pub operations: Vec<String>,
}

impl Load {
    /// A load that has no commit yet.
    #[must_use]
    pub fn at(first: i64) -> Self {
        Self {
            first,
            last: first,
            appends_known: true,
            ..Self::default()
        }
    }

    /// Adds a data commit at `at`, after which the table has `count` rows.
    pub fn add(&mut self, stats: &CommitStats, at: i64, count: Option<i64>) {
        self.last = self.last.max(at);
        self.commits = self.commits.saturating_add(1);
        self.end_count = count;
        let operation = stats.operation.as_deref().unwrap_or_default();
        if !operation.is_empty() && !self.operations.iter().any(|o| o == operation) {
            self.operations.push(operation.to_owned());
        }
        if stats.moved.is_some() {
            // A fast-forward can bring several commits, and the summary is only the last one's.
            self.appends_known = false;
            self.added_rows |= operation != "delete";
            return;
        }
        // An `overwrite` that added nothing only removed rows. A count that is missing proves nothing, so it is looked at.
        self.added_rows |= operation != "delete" && stats.added_records != Some(0);
        if operation == "append" {
            let added = stats
                .added_records
                .filter(|n| *n >= 0 && !stats.inconsistent);
            self.appends_known &= added.is_some();
            self.appended = Some(
                self.appended
                    .unwrap_or(0)
                    .saturating_add(added.unwrap_or(0)),
            );
        }
    }

    /// The table went back to an earlier snapshot: what the load did is undone, and it is not judged.
    pub fn undo(&mut self, count: Option<i64>) {
        self.end_count = count;
        self.appended = None;
        self.appends_known = true;
        self.added_rows = false;
    }

    /// When it closes, of a table with this `window`: a window after its first commit, or half of one after its last
    /// if that is sooner. Without the second, a job whose runs are one window apart, give or take, would sometimes
    /// put two runs in one load.
    #[must_use]
    pub fn closes_at(&self, window: i64) -> i64 {
        self.first
            .saturating_add(window)
            .min(self.last.saturating_add(window / 2))
    }
}

/// Whether a commit is one that loads are made of. A `replace` (compaction) and a rollback are not.
#[must_use]
pub fn is_data(stats: &CommitStats) -> bool {
    match stats.moved {
        Some(Moved::Forward) => true,
        Some(Moved::Rollback) => false,
        None => matches!(
            stats.operation.as_deref(),
            Some("append" | "overwrite" | "delete")
        ),
    }
}

/// Whether the table can have position deletes from before format version 3 after this commit, given whether it could
/// before. Those can name a row twice, so they are no count of rows.
#[must_use]
pub fn v2_deletes(before: bool, stats: &CommitStats) -> bool {
    (before || stats.format_version < 3) && stats.total_position_deletes != Some(0)
}

/// The rows that a reader sees after this commit; `None` when the summary does not say.
#[must_use]
pub fn live_count(stats: &CommitStats, v2_deletes: bool) -> Option<i64> {
    if stats.inconsistent || stats.total_equality_deletes != Some(0) {
        return None;
    }
    let deleted = stats.total_position_deletes?;
    if deleted != 0 && (v2_deletes || stats.format_version < 3) {
        return None;
    }
    let total = stats.total_records?;
    (total >= 0 && deleted >= 0)
        .then(|| total.checked_sub(deleted))
        .flatten()
        .filter(|n| *n >= 0)
}

/// The median; of an even number, the mean of the two in the middle, rounded down.
fn median(mut values: Vec<i64>) -> Option<i64> {
    values.sort_unstable();
    let upper = *values.get(values.len() / 2)?;
    if values.len() % 2 == 1 {
        return Some(upper);
    }
    let lower = *values.get(values.len() / 2 - 1)?;
    i64::try_from(i128::midpoint(i128::from(lower), i128::from(upper))).ok()
}

/// The median time from one load's start to the next's; `loads` are oldest first.
#[must_use]
pub fn median_interval(loads: &[Load]) -> Option<i64> {
    let intervals = loads
        .iter()
        .zip(loads.iter().skip(1))
        .map(|(a, b)| b.first.saturating_sub(a.first));
    // The newest ones, of at most `KEPT` closed loads and the open one.
    median(intervals.collect())
}

/// How long a load can be, for a table with this median interval.
#[must_use]
pub fn window(interval: Option<i64>) -> i64 {
    (interval.unwrap_or(0) / 10).clamp(HOUR, MAX_WINDOW)
}

/// How long after its last data commit a table with this median interval is late.
#[must_use]
pub fn late_after(interval: i64) -> i64 {
    interval.saturating_mul(3).max(HOUR)
}

/// What a rule says of a closed load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict<T> {
    /// Nothing: an event stays as it is.
    Nothing,
    /// The load is as expected: an open event closes.
    Fine,
    /// The rule fires, with the two numbers that it compared.
    Fires(T),
}

/// The two row counts of a *Volume drop*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drop {
    /// At the end of the load before.
    pub before: i64,
    /// At the end of this one.
    pub after: i64,
}

/// *Volume drop*: a load that added rows and left under half of the rows that were there. `earlier` are the loads
/// before it, and `base` the row count at the end of the last of them.
#[must_use]
pub fn volume_drop(earlier: &[Load], base: Option<i64>, load: &Load) -> Verdict<Drop> {
    if !load.added_rows {
        return Verdict::Nothing;
    }
    let (Some(before), Some(after)) = (base, load.end_count) else {
        return Verdict::Nothing;
    };
    if i128::from(after) * 2 >= i128::from(before) {
        return Verdict::Fine;
    }
    if earlier.len() < WARM_UP {
        return Verdict::Nothing;
    }
    Verdict::Fires(Drop { before, after })
}

/// The two numbers of a *Small load*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Small {
    /// The rows that this load appended.
    pub appended: i64,
    /// The median of the loads before it.
    pub median: i64,
}

/// *Small load*: a load that appended under a tenth of what the loads before it do. Only loads whose appended rows are
/// known count, and there must be [`WARM_UP`] of them.
#[must_use]
pub fn small_load(earlier: &[Load], load: &Load) -> Verdict<Small> {
    let known = |load: &Load| load.appended.filter(|_| load.appends_known);
    let Some(appended) = known(load) else {
        return Verdict::Nothing;
    };
    let before: Vec<i64> = earlier.iter().filter_map(known).collect();
    if before.len() < WARM_UP {
        return Verdict::Nothing;
    }
    let Some(median) = median(before) else {
        return Verdict::Nothing;
    };
    if i128::from(appended) * 10 < i128::from(median) {
        Verdict::Fires(Small { appended, median })
    } else {
        Verdict::Fine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(operation: &str, total: i64, added: i64) -> CommitStats {
        CommitStats {
            snapshot_id: 1,
            moved: None,
            format_version: 3,
            operation: Some(operation.to_owned()),
            total_records: Some(total),
            added_records: Some(added),
            deleted_records: None,
            total_position_deletes: Some(0),
            total_equality_deletes: Some(0),
            total_bytes: None,
            total_data_files: None,
            total_delete_files: None,
            inconsistent: false,
        }
    }

    fn load(first: i64, end: i64, appended: Option<i64>) -> Load {
        Load {
            end_count: Some(end),
            appended,
            added_rows: true,
            ..Load::at(first)
        }
    }

    #[test]
    fn a_count_is_known_only_when_the_summary_proves_it() {
        let plain = stats("append", 100, 10);
        assert_eq!(live_count(&plain, true), Some(100));
        let deletes = |n| CommitStats {
            total_position_deletes: n,
            ..plain.clone()
        };
        assert_eq!(live_count(&deletes(Some(30)), false), Some(70));
        // Written before version 3, some of them.
        assert_eq!(live_count(&deletes(Some(30)), true), None);
        assert_eq!(live_count(&deletes(None), false), None);
        assert_eq!(live_count(&deletes(Some(-1)), false), None);
        assert_eq!(live_count(&deletes(Some(101)), false), None);
        let v2 = CommitStats {
            format_version: 2,
            ..deletes(Some(30))
        };
        assert_eq!(live_count(&v2, false), None);
        for equality in [None, Some(1)] {
            let s = CommitStats {
                total_equality_deletes: equality,
                ..plain.clone()
            };
            assert_eq!(live_count(&s, false), None);
        }
        let s = CommitStats {
            inconsistent: true,
            ..plain.clone()
        };
        assert_eq!(live_count(&s, false), None);
        let s = CommitStats {
            total_records: None,
            ..plain
        };
        assert_eq!(live_count(&s, false), None);
    }

    #[test]
    fn deletes_of_version_two_are_remembered_until_a_compaction() {
        let s = |format_version, deletes| CommitStats {
            format_version,
            total_position_deletes: Some(deletes),
            ..stats("overwrite", 100, 0)
        };
        assert!(!v2_deletes(true, &s(2, 0)));
        assert!(v2_deletes(false, &s(2, 5)));
        assert!(v2_deletes(true, &s(3, 5)));
        assert!(!v2_deletes(true, &s(3, 0)));
        assert!(!v2_deletes(false, &s(3, 5)));
    }

    #[test]
    fn a_compaction_and_a_rollback_are_no_data_commits() {
        for operation in ["append", "overwrite", "delete"] {
            assert!(is_data(&stats(operation, 1, 1)));
        }
        assert!(!is_data(&stats("replace", 1, 1)));
        let moved = |moved| CommitStats {
            moved: Some(moved),
            ..stats("replace", 1, 1)
        };
        assert!(is_data(&moved(Moved::Forward)));
        assert!(!is_data(&moved(Moved::Rollback)));
        let none = CommitStats {
            operation: None,
            ..stats("", 1, 1)
        };
        assert!(!is_data(&none));
    }

    #[test]
    fn the_window_and_the_time_to_late_have_limits() {
        assert_eq!(window(None), HOUR);
        assert_eq!(window(Some(10 * HOUR)), HOUR);
        assert_eq!(window(Some(24 * HOUR)), 24 * HOUR / 10);
        assert_eq!(window(Some(700 * HOUR)), MAX_WINDOW);
        assert_eq!(late_after(MINUTE), HOUR);
        assert_eq!(late_after(20 * MINUTE), HOUR);
        assert_eq!(late_after(20 * MINUTE + 1), HOUR + 3);
    }

    #[test]
    fn a_load_closes_a_window_after_its_start_or_half_of_one_after_its_end() {
        let mut open = Load::at(0);
        assert_eq!(open.closes_at(HOUR), HOUR / 2);
        open.add(&stats("append", 1, 1), 20 * MINUTE, Some(1));
        assert_eq!(open.closes_at(HOUR), 50 * MINUTE);
        open.add(&stats("append", 2, 1), 40 * MINUTE, Some(2));
        assert_eq!(open.closes_at(HOUR), HOUR);
        assert_eq!(open.appended, Some(2));
        assert_eq!(open.commits, 2);
        assert_eq!(open.operations, ["append"]);
    }

    #[test]
    fn what_a_load_adds() {
        let one = |s: &CommitStats| {
            let mut load = Load::at(0);
            load.add(s, 0, None);
            load
        };
        assert!(!one(&stats("delete", 1, 0)).added_rows);
        assert!(!one(&stats("overwrite", 1, 0)).added_rows);
        assert!(one(&stats("overwrite", 1, 1)).added_rows);
        let missing = CommitStats {
            added_records: None,
            ..stats("append", 1, 1)
        };
        let load = one(&missing);
        assert!(load.added_rows && !load.appends_known);
        let wrong = CommitStats {
            inconsistent: true,
            ..stats("append", 1, 1)
        };
        assert!(!one(&wrong).appends_known);
        let forward = CommitStats {
            moved: Some(Moved::Forward),
            ..stats("append", 1, 1)
        };
        let mut load = one(&forward);
        assert!(load.added_rows && !load.appends_known);
        assert_eq!(load.appended, None);
        load.undo(Some(7));
        assert!(!load.added_rows && load.appends_known);
        assert_eq!(load.end_count, Some(7));
    }

    #[test]
    fn the_median_interval_is_of_the_loads_starts() {
        let at = |firsts: &[i64]| -> Vec<Load> { firsts.iter().map(|f| Load::at(*f)).collect() };
        assert_eq!(median_interval(&at(&[5])), None);
        assert_eq!(median_interval(&at(&[0, 10])), Some(10));
        assert_eq!(median_interval(&at(&[0, 10, 30])), Some(15));
        assert_eq!(median_interval(&at(&[0, 10, 30, 130])), Some(20));
    }

    #[test]
    fn a_volume_drop_is_under_half_after_five_loads() {
        let earlier = vec![load(0, 100, None); WARM_UP];
        let after = |n| load(1, n, None);
        assert_eq!(volume_drop(&earlier, Some(100), &after(50)), Verdict::Fine);
        assert_eq!(
            volume_drop(&earlier, Some(100), &after(49)),
            Verdict::Fires(Drop {
                before: 100,
                after: 49
            })
        );
        let few = earlier.get(1..).unwrap_or_default();
        assert_eq!(volume_drop(few, Some(100), &after(1)), Verdict::Nothing);
        assert_eq!(volume_drop(&earlier, None, &after(1)), Verdict::Nothing);
        let unknown = Load {
            end_count: None,
            ..after(1)
        };
        assert_eq!(volume_drop(&earlier, Some(100), &unknown), Verdict::Nothing);
        let deletes = Load {
            added_rows: false,
            ..after(1)
        };
        assert_eq!(volume_drop(&earlier, Some(100), &deletes), Verdict::Nothing);
    }

    #[test]
    fn a_small_load_is_under_a_tenth_of_five_known_loads() {
        let earlier = vec![load(0, 100, Some(1000)); WARM_UP];
        let of = |n| load(1, 100, Some(n));
        assert_eq!(small_load(&earlier, &of(100)), Verdict::Fine);
        assert_eq!(
            small_load(&earlier, &of(99)),
            Verdict::Fires(Small {
                appended: 99,
                median: 1000
            })
        );
        assert_eq!(small_load(&earlier, &load(1, 100, None)), Verdict::Nothing);
        let partly = Load {
            appends_known: false,
            ..of(1)
        };
        assert_eq!(small_load(&earlier, &partly), Verdict::Nothing);
        let mut unknown = earlier;
        if let Some(first) = unknown.first_mut() {
            first.appends_known = false;
        }
        assert_eq!(small_load(&unknown, &of(1)), Verdict::Nothing);
    }
}

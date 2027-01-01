// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a commit says about a table's data, read from the snapshot summary of the new head of `main`. Nothing is
//! scanned. A commit that leaves the head where it was (another branch, a staged snapshot, properties) says nothing.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_types::log::Cause;
use serde_json::Value;

use crate::iceberg::commit::metadata::TableMetadata;

/// How a head that moved to an existing snapshot moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// The new head descends from the old one: a publish.
    Forward,
    /// Any other move, also when expiry left no proof of descent.
    Rollback,
}

impl Moved {
    /// The stored word.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Forward => "forward",
            Self::Rollback => "rollback",
        }
    }
}

/// The row of `table_commit_stats` a commit writes. A number is `None` when the summary has none that reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStats {
    /// The new head of `main`.
    pub snapshot_id: i64,
    /// `None` for a snapshot this commit added.
    pub moved: Option<Moved>,
    /// The new metadata's `format-version`.
    pub format_version: i64,
    /// The summary's `operation`.
    pub operation: Option<String>,
    /// `total-records`.
    pub total_records: Option<i64>,
    /// The snapshot's `added-rows` on version 3, else the summary's `added-records`.
    pub added_records: Option<i64>,
    /// `deleted-records`.
    pub deleted_records: Option<i64>,
    /// `total-position-deletes`.
    pub total_position_deletes: Option<i64>,
    /// `total-equality-deletes`.
    pub total_equality_deletes: Option<i64>,
    /// `total-files-size`.
    pub total_bytes: Option<i64>,
    /// `total-data-files`.
    pub total_data_files: Option<i64>,
    /// `total-delete-files`.
    pub total_delete_files: Option<i64>,
    /// `total-records` is not the old head's plus added minus deleted.
    pub inconsistent: bool,
}

/// The row for a commit from `old` to `new`; `None` when the head of `main` did not change to a snapshot.
#[must_use]
pub fn of(old: &TableMetadata, new: &TableMetadata) -> Option<CommitStats> {
    let before = old.ref_snapshot_id("main");
    let head = new.ref_snapshot_id("main")?;
    if before == Some(head) {
        return None;
    }
    let snapshots = by_id(new);
    let snapshot = snapshots.get(&head)?;
    let format_version = new
        .as_map()
        .get("format-version")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    let moved = by_id(old).contains_key(&head).then(|| match before {
        Some(before) if !descends(&snapshots, head, before) => Moved::Rollback,
        _ => Moved::Forward,
    });
    let added_rows = (format_version >= 3)
        .then(|| snapshot.get("added-rows").and_then(Value::as_i64))
        .flatten();
    let total_records = number(snapshot, "total-records");
    let summary_added = number(snapshot, "added-records");
    let deleted_records = number(snapshot, "deleted-records");
    // A count that is there and does not read proves nothing either way.
    let unread = |key| summary(snapshot, key).is_some() && parse(snapshot, key).is_none();
    let decidable = !unread("added-records") && !unread("deleted-records");
    // Checked only against the parent: a move or a commit of several snapshots proves nothing. A writer leaves out a
    // count of zero.
    let inconsistent =
        (decidable && moved.is_none() && before.is_some() && parent(snapshot) == before)
            .then(|| {
                let previous = parse(snapshots.get(&before?)?, "total-records")?;
                let expected = previous
                    .checked_add(summary_added.unwrap_or(0))?
                    .checked_sub(deleted_records.unwrap_or(0))?;
                Some(total_records? != expected)
            })
            .flatten()
            .unwrap_or(false);
    Some(CommitStats {
        snapshot_id: head,
        moved,
        format_version,
        operation: summary(snapshot, "operation").map(str::to_owned),
        total_records,
        added_records: added_rows.filter(|n| *n >= 0).or(summary_added),
        deleted_records,
        total_position_deletes: number(snapshot, "total-position-deletes"),
        total_equality_deletes: number(snapshot, "total-equality-deletes"),
        total_bytes: number(snapshot, "total-files-size"),
        total_data_files: number(snapshot, "total-data-files"),
        total_delete_files: number(snapshot, "total-delete-files"),
        inconsistent,
    })
}

fn by_id(metadata: &TableMetadata) -> BTreeMap<i64, &Value> {
    metadata
        .as_map()
        .get("snapshots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s.get("snapshot-id")?.as_i64()?, s)))
        .collect()
}

fn parent(snapshot: &Value) -> Option<i64> {
    snapshot.get("parent-snapshot-id").and_then(Value::as_i64)
}

/// Whether `ancestor` is on the parent chain of `from`. A chain that loops ends the walk.
fn descends(snapshots: &BTreeMap<i64, &Value>, from: i64, ancestor: i64) -> bool {
    let mut seen = BTreeSet::new();
    let mut at = from;
    while seen.insert(at) {
        match snapshots.get(&at).and_then(|s| parent(s)) {
            Some(p) if p == ancestor => return true,
            Some(p) => at = p,
            None => return false,
        }
    }
    false
}

fn summary<'a>(snapshot: &'a Value, key: &str) -> Option<&'a str> {
    snapshot.get("summary")?.get(key)?.as_str()
}

/// A count of the summary, when there is one that reads.
fn parse(snapshot: &Value, key: &str) -> Option<i64> {
    let text = summary(snapshot, key)?;
    text.parse::<i64>().ok().filter(|n| *n >= 0)
}

/// A count of the new head's summary; one that is there and does not read is counted and logged.
fn number(snapshot: &Value, key: &'static str) -> Option<i64> {
    summary(snapshot, key)?;
    let parsed = parse(snapshot, key);
    if parsed.is_none() {
        krishiv_platform_telemetry::metrics::snapshot_count_unreadable();
        tracing::warn!(
            cause = %Cause::new("summary count ").words(key),
            "a snapshot summary's count does not read"
        );
    }
    parsed
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::iceberg::commit::create;

    fn md(format: i64, head: Option<i64>, snapshots: &[Value]) -> TableMetadata {
        let mut map = json!({"format-version": format, "snapshots": snapshots});
        if let Some(head) = head {
            map["current-snapshot-id"] = json!(head);
        }
        TableMetadata::from_value(map).unwrap_or_else(|| create::empty(2, "u", "s3://b/t"))
    }

    fn snapshot(id: i64, parent: Option<i64>, summary: &Value) -> Value {
        let mut s = json!({"snapshot-id": id, "summary": summary});
        if let Some(parent) = parent {
            s["parent-snapshot-id"] = json!(parent);
        }
        s
    }

    fn append(id: i64, parent: Option<i64>, added: u64, total: u64) -> Value {
        snapshot(
            id,
            parent,
            &json!({"operation": "append", "added-records": added.to_string(), "total-records": total.to_string()}),
        )
    }

    #[test]
    fn every_recorded_summary_is_read_as_written() -> Result<(), Box<dyn std::error::Error>> {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/snapshot_summaries.json"
        ))?;
        for case in &cases {
            let summary = &case["summary"];
            let got = of(
                &md(2, None, &[]),
                &md(2, Some(1), &[snapshot(1, None, summary)]),
            )
            .ok_or("no row")?;
            let written = |key: &str| {
                summary[key]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n >= 0)
            };
            assert_eq!(got.operation.as_deref(), summary["operation"].as_str());
            assert_eq!(got.total_records, written("total-records"), "{case}");
            assert_eq!(got.added_records, written("added-records"), "{case}");
            assert_eq!(got.deleted_records, written("deleted-records"), "{case}");
            assert_eq!(
                got.total_position_deletes,
                written("total-position-deletes")
            );
            assert_eq!(got.total_bytes, written("total-files-size"), "{case}");
            assert_eq!(got.total_data_files, written("total-data-files"), "{case}");
            assert_eq!(
                got.total_delete_files,
                written("total-delete-files"),
                "{case}"
            );
            assert!(!got.inconsistent);
        }
        assert!(!cases.is_empty());
        Ok(())
    }

    #[test]
    fn only_a_change_of_the_head_of_main_says_something() {
        let one = append(1, None, 5, 5);
        let two = append(2, Some(1), 1, 6);
        let old = md(2, Some(1), std::slice::from_ref(&one));
        assert_eq!(of(&old, &old), None);
        // A staged snapshot and a commit on another branch leave the head.
        assert_eq!(of(&old, &md(2, Some(1), &[one.clone(), two.clone()])), None);
        assert_eq!(of(&md(2, None, &[]), &md(2, None, &[])), None);
        let got = of(&old, &md(2, Some(2), &[one, two]));
        assert_eq!(got.map(|s| (s.snapshot_id, s.moved)), Some((2, None)));
    }

    #[test]
    fn a_move_is_forward_only_when_descent_is_proven() {
        let all = [
            append(1, None, 5, 5),
            append(2, Some(1), 1, 6),
            append(3, Some(2), 1, 7),
        ];
        let at = |head| md(2, Some(head), &all);
        let moved = |from, to| of(&at(from), &at(to)).and_then(|s| s.moved);
        assert_eq!(moved(1, 3), Some(Moved::Forward));
        assert_eq!(moved(3, 1), Some(Moved::Rollback));
        // Expiry removed the link.
        let gap = [all[0].clone(), all[2].clone()];
        let got = of(&md(2, Some(1), &gap), &md(2, Some(3), &gap));
        assert_eq!(got.and_then(|s| s.moved), Some(Moved::Rollback));
        let looped = [
            append(1, Some(2), 0, 0),
            append(2, Some(1), 0, 0),
            append(9, None, 0, 0),
        ];
        let got = of(&md(2, Some(9), &looped), &md(2, Some(1), &looped));
        assert_eq!(got.and_then(|s| s.moved), Some(Moved::Rollback));
    }

    #[test]
    fn totals_that_do_not_add_up_are_marked() {
        let one = append(1, None, 5, 5);
        let got = |second: Value| {
            of(
                &md(2, Some(1), std::slice::from_ref(&one)),
                &md(2, Some(2), &[one.clone(), second]),
            )
            .map(|s| s.inconsistent)
        };
        assert_eq!(got(append(2, Some(1), 1, 6)), Some(false));
        assert_eq!(got(append(2, Some(1), 1, 60)), Some(true));
        // An added or deleted count that does not read leaves it undecided.
        for key in ["added-records", "deleted-records"] {
            let mut second = append(2, Some(1), 1, 60);
            second["summary"][key] = json!("many");
            assert_eq!(got(second), Some(false), "{key}");
        }
        // Another parent proves nothing.
        assert_eq!(got(append(2, None, 1, 60)), Some(false));
    }

    #[test]
    fn missing_and_unreadable_numbers_are_null() {
        let bad = snapshot(
            1,
            None,
            &json!({"operation": "append", "added-records": "-1", "total-records": "many",
                "total-data-files": "-3"}),
        );
        let got = of(&md(2, None, &[]), &md(2, Some(1), &[bad]));
        assert_eq!(
            got.map(|s| (
                s.total_records,
                s.added_records,
                s.total_bytes,
                s.total_data_files,
                s.total_delete_files,
                s.inconsistent
            )),
            Some((None, None, None, None, None, false))
        );
    }

    #[test]
    fn version_3_prefers_the_snapshots_added_rows() {
        let mut s = append(1, None, 5, 5);
        s["added-rows"] = json!(4);
        let added = |format| {
            of(
                &md(format, None, &[]),
                &md(format, Some(1), std::slice::from_ref(&s)),
            )
            .and_then(|r| r.added_records)
        };
        assert_eq!((added(2), added(3)), (Some(5), Some(4)));
    }
}

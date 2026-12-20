// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a client sees through a branch's warehouse, and what its commit becomes on the table.
//!
//! - [`as_main`]: the table's stored metadata with the branch's head as `main` (and `current-snapshot-id`), and no
//!   other branch's ref. The schema, spec and order are the table's current ones, as Iceberg reads a branch.
//! - [`translate`]: a commit made through the branch (it names `main`) becomes a commit on the branch's ref. Only
//!   what produces snapshots or statistics passes; a change to the table itself (schema, spec, order, location,
//!   properties, format version, snapshot removal) is refused, because it would reach `main` too.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::branches::REF_PREFIX;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::requirements::Requirement;
use crate::iceberg::commit::updates::Update;

/// Why a commit through a branch is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BranchCommitError {
    /// The update changes the table, not the branch (`400`, `KRISHIV_BRANCH_TABLE_CHANGE`).
    #[error("`{0}` changes the table for every branch: run it on `main`, not through a branch")]
    TableChange(&'static str),
    /// The commit sets or removes statistics of a snapshot the branch did not make (`400`,
    /// `KRISHIV_BRANCH_TABLE_CHANGE`).
    #[error("`{action}` names snapshot {snapshot_id}, which this branch did not make")]
    ForeignStatistics {
        /// The REST action.
        action: &'static str,
        /// The snapshot (`-1` when the update names none).
        snapshot_id: i64,
    },
    /// The commit names a ref other than `main` (`400`, `KRISHIV_BRANCH_OTHER_REF`): through a branch, `main` is the
    /// branch.
    #[error("through a branch only `main` (the branch itself) can be named, not `{0}`")]
    OtherRef(String),
    /// The commit removes `main`, or sets it as a tag (`400`, `KRISHIV_BRANCH_OTHER_REF`): through a branch `main` is
    /// the branch, which can only be moved.
    #[error(
        "`{0}` of `main` is not one a branch takes: through a branch `main` can only be moved as a branch"
    )]
    MainRef(&'static str),
    /// The commit was made on another head than the branch has (`409 CommitFailedException`: reload and retry).
    #[error(
        "Requirement failed: branch main has changed: expected id {} != {}",
        id(.expected),
        id(.found)
    )]
    Stale {
        /// What the client read: the `main` it asserted, or the parent of the snapshot it adds.
        expected: Option<i64>,
        /// The branch's head.
        found: Option<i64>,
    },
}

fn id(snapshot: &Option<i64>) -> String {
    snapshot.map_or_else(|| "null".to_owned(), |id| id.to_string())
}

/// A ref name the platform keeps for its branches. The commit path refuses a user's `set-snapshot-ref` or
/// `remove-snapshot-ref` of such a name through any warehouse (the table's own commits included).
#[must_use]
pub fn is_branch_ref(name: &str) -> bool {
    name.starts_with(REF_PREFIX)
}

/// A snapshot and its ancestors, newest first, with their times. Ends at a parent the metadata no longer holds.
fn history(meta: &TableMetadata, head: Option<i64>) -> Vec<(i64, i64)> {
    let int = |s: &Value, key: &str| s.get(key).and_then(Value::as_i64);
    let snapshots = meta.as_map().get("snapshots").and_then(Value::as_array);
    let mut by_id: BTreeMap<i64, (Option<i64>, i64)> = snapshots
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let parent = int(s, "parent-snapshot-id");
            Some((
                int(s, "snapshot-id")?,
                (parent, int(s, "timestamp-ms").unwrap_or(0)),
            ))
        })
        .collect();
    let mut out = Vec::new();
    let mut next = head;
    // Each snapshot is taken out of the map, so a parent cycle in a bad file ends too.
    while let Some((id, (parent, at))) = next.and_then(|id| Some((id, by_id.remove(&id)?))) {
        out.push((id, at));
        next = parent;
    }
    out
}

/// The `snapshot-log` of a table whose `main` has always been this head's line: its ancestors, oldest first. Iceberg's
/// parser wants the times in order and none after `last-updated-ms`, so a time out of line moves to its neighbour's.
fn log_of(meta: &TableMetadata, head: Option<i64>) -> Vec<Value> {
    let last_updated = meta.as_map().get("last-updated-ms").and_then(Value::as_i64);
    let mut at_least = i64::MIN;
    history(meta, head)
        .into_iter()
        .rev()
        .map(|(id, at)| {
            at_least = at_least.max(at);
            let at = last_updated.map_or(at_least, |end| at_least.min(end));
            json!({"snapshot-id": id, "timestamp-ms": at})
        })
        .collect()
}

/// The metadata a load through a branch answers, from the table's **current** stored metadata: `main` and
/// `current-snapshot-id` at `head` (none for `None`), no ref of any platform branch, and the `snapshot-log` of the
/// head's own line, so that `TIMESTAMP AS OF` a time after the cut never answers a later snapshot of `main`.
#[must_use]
pub fn as_main(meta: &TableMetadata, head: Option<i64>) -> TableMetadata {
    let log = log_of(meta, head);
    let mut map = meta.as_map().clone();
    map.insert(
        "current-snapshot-id".to_owned(),
        Value::from(head.unwrap_or(-1)),
    );
    map.insert("snapshot-log".to_owned(), Value::Array(log));
    let mut refs = match map.remove("refs") {
        Some(Value::Object(refs)) => refs,
        _ => Map::new(),
    };
    refs.retain(|name, _| name != "main" && !is_branch_ref(name));
    if let Some(id) = head {
        let mut main = Map::new();
        main.insert("snapshot-id".to_owned(), Value::from(id));
        main.insert("type".to_owned(), Value::from("branch"));
        refs.insert("main".to_owned(), Value::Object(main));
    }
    map.insert("refs".to_owned(), Value::Object(refs));
    TableMetadata::from(map)
}

/// A branch on one table, as a commit through it meets the table.
#[derive(Debug, Clone, Copy)]
pub struct BranchOnTable<'a> {
    /// The table's stored metadata, the same step 3 checks. It alone says whether the branch has written the table.
    pub stored: &'a TableMetadata,
    /// The branch's ref on the table ([`crate::branches::ref_name`]).
    pub ref_name: &'a str,
    /// The resolved base (`None`: the table had no snapshot at the create).
    pub base: Option<i64>,
}

impl BranchOnTable<'_> {
    /// The branch's snapshot on the table: its ref, or the base before its first write.
    #[must_use]
    pub fn head(&self) -> Option<i64> {
        self.stored.ref_snapshot_id(self.ref_name).or(self.base)
    }
}

/// A commit through the branch, as a commit on the table. Run again on the metadata of every attempt.
///
/// The head the client wrote on is the `main` it asserted or, when it asserted none, the parent of the first snapshot
/// it adds. A commit that moves the branch from any other head is [`BranchCommitError::Stale`], so a client that sends
/// no requirement cannot drop another's commit. The answer always asserts the ref as `stored` has it (absent before
/// the first write), so step 3 refuses the commit on any other metadata.
///
/// # Errors
/// [`BranchCommitError`] for an update that changes the table, a ref other than `main`, statistics of a snapshot the
/// branch did not make, or a commit made on another head.
pub fn translate(
    branch: BranchOnTable<'_>,
    requirements: Vec<Requirement>,
    updates: Vec<Update>,
) -> Result<(Vec<Requirement>, Vec<Update>), BranchCommitError> {
    let made = branch.stored.ref_snapshot_id(branch.ref_name);
    let head = branch.head();
    let on_head = |expected: Option<i64>| {
        if expected == head {
            Ok(())
        } else {
            Err(BranchCommitError::Stale {
                expected,
                found: head,
            })
        }
    };

    let mut asserted = false;
    let mut out_requirements = vec![Requirement::RefSnapshotId {
        name: branch.ref_name.to_owned(),
        snapshot_id: made,
    }];
    for requirement in requirements {
        match requirement {
            Requirement::RefSnapshotId { name, snapshot_id } if name == "main" => {
                on_head(snapshot_id)?;
                asserted = true;
            }
            Requirement::RefSnapshotId { name, .. } => {
                return Err(BranchCommitError::OtherRef(name));
            }
            other => out_requirements.push(other),
        }
    }

    let int = |map: &Map<String, Value>, key: &str| map.get(key).and_then(Value::as_i64);
    let added: Vec<&Map<String, Value>> = updates
        .iter()
        .filter_map(|u| match u {
            Update::AddSnapshot { snapshot } => Some(snapshot),
            _ => None,
        })
        .collect();
    if !asserted
        && updates
            .iter()
            .any(|u| matches!(u, Update::SetSnapshotRef { name, .. } if name == "main"))
    {
        on_head(added.first().and_then(|s| int(s, "parent-snapshot-id")))?;
    }

    // The snapshots the branch made: what it adds now, and its line without what it shares with `main` and the base.
    let mut own: BTreeSet<i64> = history(branch.stored, made).iter().map(|s| s.0).collect();
    for shared in [branch.stored.ref_snapshot_id("main"), branch.base] {
        for (id, _) in history(branch.stored, shared) {
            own.remove(&id);
        }
    }
    own.extend(added.iter().filter_map(|s| int(s, "snapshot-id")));
    let statistics = |action: &'static str, snapshot: Option<i64>| match snapshot {
        Some(id) if own.contains(&id) => Ok(()),
        _ => Err(BranchCommitError::ForeignStatistics {
            action,
            snapshot_id: snapshot.unwrap_or(-1),
        }),
    };

    // The platform owns the ref's life: no retention of the client's goes on it (a `max-ref-age-ms` would make every
    // later expiry of the table try to remove a ref it may not).
    let set_ref = |snapshot_id: i64| Update::SetSnapshotRef {
        name: branch.ref_name.to_owned(),
        kind: "branch".to_owned(),
        snapshot_id,
        max_ref_age_ms: None,
        max_snapshot_age_ms: None,
        min_snapshots_to_keep: None,
    };
    let mut out_updates = Vec::with_capacity(updates.len() + 1);
    if made.is_none()
        && let Some(base) = branch.base
    {
        out_updates.push(set_ref(base));
    }
    for update in updates {
        let name = action(&update);
        match &update {
            Update::AddSnapshot { .. } => {}
            Update::SetStatistics { statistics: file } => {
                statistics(name, int(file, "snapshot-id"))?;
            }
            Update::SetPartitionStatistics {
                partition_statistics: file,
            } => statistics(name, int(file, "snapshot-id"))?,
            Update::RemoveStatistics { snapshot_id }
            | Update::RemovePartitionStatistics { snapshot_id } => {
                statistics(name, Some(*snapshot_id))?;
            }
            Update::SetSnapshotRef {
                name,
                kind,
                snapshot_id,
                ..
            } if name == "main" && kind == "branch" => {
                out_updates.push(set_ref(*snapshot_id));
                continue;
            }
            Update::SetSnapshotRef { name, .. } if name == "main" => {
                return Err(BranchCommitError::MainRef("set-snapshot-ref"));
            }
            Update::RemoveSnapshotRef { name } if name == "main" => {
                return Err(BranchCommitError::MainRef("remove-snapshot-ref"));
            }
            Update::SetSnapshotRef { name, .. } | Update::RemoveSnapshotRef { name } => {
                return Err(BranchCommitError::OtherRef(name.clone()));
            }
            _ => return Err(BranchCommitError::TableChange(name)),
        }
        out_updates.push(update);
    }
    Ok((out_requirements, out_updates))
}

/// The REST action name of an update (for the refusal's text).
fn action(update: &Update) -> &'static str {
    match update {
        Update::AssignUuid { .. } => "assign-uuid",
        Update::UpgradeFormatVersion { .. } => "upgrade-format-version",
        Update::AddSchema { .. } => "add-schema",
        Update::SetCurrentSchema { .. } => "set-current-schema",
        Update::AddSpec { .. } => "add-spec",
        Update::SetDefaultSpec { .. } => "set-default-spec",
        Update::AddSortOrder { .. } => "add-sort-order",
        Update::SetDefaultSortOrder { .. } => "set-default-sort-order",
        Update::AddSnapshot { .. } => "add-snapshot",
        Update::SetSnapshotRef { .. } => "set-snapshot-ref",
        Update::RemoveSnapshotRef { .. } => "remove-snapshot-ref",
        Update::RemoveSnapshots { .. } => "remove-snapshots",
        Update::SetLocation { .. } => "set-location",
        Update::SetProperties { .. } => "set-properties",
        Update::RemoveProperties { .. } => "remove-properties",
        Update::SetStatistics { .. } => "set-statistics",
        Update::RemoveStatistics { .. } => "remove-statistics",
        Update::SetPartitionStatistics { .. } => "set-partition-statistics",
        Update::RemovePartitionStatistics { .. } => "remove-partition-statistics",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const REF: &str = "krishiv-branch-00000000-0000-0000-0000-000000000001";

    fn meta(value: &Value) -> TableMetadata {
        TableMetadata::from_value(value.clone()).unwrap_or_else(|| TableMetadata::from(Map::new()))
    }

    fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Vec<T> {
        serde_json::from_value(value).unwrap_or_default()
    }

    #[test]
    fn a_load_through_the_branch_shows_its_head_as_main() {
        let stored = meta(&json!({
            "current-snapshot-id": 9,
            "refs": {
                "main": {"snapshot-id": 9, "type": "branch"},
                "t1": {"snapshot-id": 3, "type": "tag"},
                REF: {"snapshot-id": 7, "type": "branch"},
                "krishiv-branch-other": {"snapshot-id": 8, "type": "branch"}
            }
        }));
        let seen = as_main(&stored, Some(7));
        assert_eq!(seen.current_snapshot_id(), Some(7));
        assert_eq!(seen.ref_snapshot_id("main"), Some(7));
        assert_eq!(seen.ref_snapshot_id("t1"), Some(3));
        assert_eq!(seen.ref_snapshot_id(REF), None);
        assert_eq!(seen.ref_snapshot_id("krishiv-branch-other"), None);
    }

    #[test]
    fn a_branch_of_an_empty_table_has_no_main() {
        let stored = meta(&json!({"current-snapshot-id": -1}));
        let seen = as_main(&stored, None);
        assert_eq!(seen.current_snapshot_id(), None);
        assert_eq!(seen.ref_snapshot_id("main"), None);
    }

    #[test]
    fn a_load_through_the_branch_has_the_log_of_its_own_line() {
        // `main` went 1, 2 (the cut), 5; the branch went on to 3 and 4, whose clock ran behind 3's.
        let snap = |id: i64, parent: Value, at: i64| json!({"snapshot-id": id, "parent-snapshot-id": parent, "timestamp-ms": at});
        let stored = meta(&json!({
            "current-snapshot-id": 5, "last-updated-ms": 500,
            "snapshots": [snap(1, Value::Null, 100), snap(2, json!(1), 200), snap(5, json!(2), 500),
                          snap(3, json!(2), 400), snap(4, json!(3), 350)],
            "snapshot-log": [{"snapshot-id": 1, "timestamp-ms": 100}, {"snapshot-id": 2, "timestamp-ms": 200},
                             {"snapshot-id": 5, "timestamp-ms": 500}]
        }));
        let log = |head| as_main(&stored, head).as_map().get("snapshot-log").cloned();
        let entries = |list: &[(i64, i64)]| {
            let list = list.iter();
            Some(Value::Array(
                list.map(|(id, at)| json!({"snapshot-id": id, "timestamp-ms": at}))
                    .collect(),
            ))
        };
        assert_eq!(log(Some(2)), entries(&[(1, 100), (2, 200)]));
        assert_eq!(
            log(Some(4)),
            entries(&[(1, 100), (2, 200), (3, 400), (4, 400)])
        );
        assert_eq!(log(None), entries(&[]));
    }

    /// `main` at 9; the branch's ref at `head` when it has one, made on 9.
    fn stored(head: Option<i64>) -> TableMetadata {
        let mut refs = json!({"main": {"snapshot-id": 9, "type": "branch"}});
        let mut snapshots = vec![
            json!({"snapshot-id": 8}),
            json!({"snapshot-id": 9, "parent-snapshot-id": 8}),
        ];
        if let Some(id) = head {
            refs[REF] = json!({"snapshot-id": id, "type": "branch"});
            snapshots.push(json!({"snapshot-id": id, "parent-snapshot-id": 9}));
        }
        meta(&json!({"current-snapshot-id": 9, "refs": refs, "snapshots": snapshots}))
    }

    fn on(stored: &TableMetadata, base: Option<i64>) -> BranchOnTable<'_> {
        BranchOnTable {
            stored,
            ref_name: REF,
            base,
        }
    }

    fn asserts(snapshot_id: Option<i64>) -> Vec<Requirement> {
        parse(
            json!([{"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": snapshot_id}]),
        )
    }

    fn the_ref_is(snapshot_id: Option<i64>) -> Vec<Requirement> {
        vec![Requirement::RefSnapshotId {
            name: REF.to_owned(),
            snapshot_id,
        }]
    }

    fn append(id: i64, parent: Option<i64>) -> Vec<Update> {
        parse(json!([
            {"action": "add-snapshot", "snapshot": {"snapshot-id": id, "parent-snapshot-id": parent}},
            {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": id}
        ]))
    }

    fn set_refs(updates: &[Update]) -> Vec<(&str, i64)> {
        updates
            .iter()
            .filter_map(|u| match u {
                Update::SetSnapshotRef {
                    name, snapshot_id, ..
                } => Some((name.as_str(), *snapshot_id)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_first_write_makes_the_ref_at_the_base() {
        let table = stored(None);
        // With and without the client's own assertion: the ref is asserted absent either way.
        for requirements in [asserts(Some(9)), Vec::new()] {
            let (req, upd) = translate(on(&table, Some(9)), requirements, append(10, Some(9)))
                .unwrap_or_default();
            assert_eq!(req, the_ref_is(None));
            assert_eq!(upd.len(), 3);
            assert_eq!(set_refs(&upd), [(REF, 9), (REF, 10)]);
        }
    }

    #[test]
    fn a_first_write_to_an_empty_table_makes_the_ref_at_its_snapshot() {
        let empty = meta(&json!({"current-snapshot-id": -1}));
        for requirements in [asserts(None), Vec::new()] {
            let (req, upd) =
                translate(on(&empty, None), requirements, append(10, None)).unwrap_or_default();
            assert_eq!(req, the_ref_is(None));
            assert_eq!(set_refs(&upd), [(REF, 10)]);
        }
    }

    #[test]
    fn a_first_write_after_another_first_write_is_a_conflict() {
        // Both were made on the base 9; the other one moved the branch to 10 first.
        let table = stored(Some(10));
        let stale = Err(BranchCommitError::Stale {
            expected: Some(9),
            found: Some(10),
        });
        for requirements in [asserts(Some(9)), Vec::new()] {
            assert_eq!(
                translate(on(&table, Some(9)), requirements, append(11, Some(9))),
                stale
            );
        }
        // And the first write's own answer, checked on the metadata the other one left, is a step 3 conflict.
        let before = stored(None);
        let (req, _) =
            translate(on(&before, Some(9)), Vec::new(), append(11, Some(9))).unwrap_or_default();
        assert_eq!(req.len(), 1);
        assert!(req.iter().all(|r| r.check(Some(&before)).is_ok()));
        assert!(req.iter().all(|r| r.check(Some(&table)).is_err()));
    }

    #[test]
    fn a_later_write_asserts_the_branch_ref() {
        let table = stored(Some(10));
        for requirements in [asserts(Some(10)), Vec::new()] {
            let (req, upd) = translate(on(&table, Some(9)), requirements, append(11, Some(10)))
                .unwrap_or_default();
            assert_eq!(req, the_ref_is(Some(10)));
            assert_eq!(set_refs(&upd), [(REF, 11)]);
        }
    }

    #[test]
    fn a_stale_main_before_the_first_write_is_a_conflict() {
        let table = stored(None);
        let error = translate(on(&table, Some(9)), asserts(None), Vec::new()).err();
        assert_eq!(
            error.map(|e| e.to_string()).as_deref(),
            Some("Requirement failed: branch main has changed: expected id null != 9")
        );
    }

    #[test]
    fn the_clients_retention_never_reaches_the_branch_ref() {
        let table = stored(Some(10));
        let updates = parse(
            json!([{"action": "set-snapshot-ref", "ref-name": "main", "type": "branch",
            "snapshot-id": 10, "max-ref-age-ms": 1, "max-snapshot-age-ms": 1, "min-snapshots-to-keep": 1}]),
        );
        let (_, upd) =
            translate(on(&table, Some(9)), asserts(Some(10)), updates).unwrap_or_default();
        assert_eq!(
            upd,
            [Update::SetSnapshotRef {
                name: REF.to_owned(),
                kind: "branch".to_owned(),
                snapshot_id: 10,
                max_ref_age_ms: None,
                max_snapshot_age_ms: None,
                min_snapshots_to_keep: None,
            }]
        );
    }

    #[test]
    fn statistics_pass_only_for_the_branch_own_snapshots() {
        let table = stored(Some(10));
        let forms = |id: i64| {
            [
                json!({"action": "set-statistics", "statistics": {"snapshot-id": id}}),
                json!({"action": "remove-statistics", "snapshot-id": id}),
                json!({"action": "set-partition-statistics", "partition-statistics": {"snapshot-id": id}}),
                json!({"action": "remove-partition-statistics", "snapshot-id": id}),
            ]
        };
        let run = |update: &Value, mut updates: Vec<Update>| {
            let more: Vec<Update> = parse(json!([update]));
            assert_eq!(more.len(), 1, "{update}");
            updates.extend(more);
            translate(on(&table, Some(9)), Vec::new(), updates)
        };
        // 10 is the branch's; 11 is added by the same commit.
        for update in forms(10) {
            assert!(run(&update, Vec::new()).is_ok(), "{update}");
        }
        for update in forms(11) {
            assert!(run(&update, append(11, Some(10))).is_ok(), "{update}");
        }
        // 9 and 8 are `main`'s (9 the base); 12 is no snapshot of the branch.
        for id in [8, 9, 12] {
            for update in forms(id) {
                assert!(
                    matches!(
                        run(&update, Vec::new()),
                        Err(BranchCommitError::ForeignStatistics { snapshot_id, .. }) if snapshot_id == id
                    ),
                    "{update}"
                );
            }
        }
    }

    #[test]
    fn table_changes_and_other_refs_are_refused() {
        let table = stored(Some(10));
        for (update, refusal) in [
            (
                json!({"action": "set-properties", "updates": {"a": "b"}}),
                BranchCommitError::TableChange("set-properties"),
            ),
            (
                json!({"action": "set-current-schema", "schema-id": 1}),
                BranchCommitError::TableChange("set-current-schema"),
            ),
            (
                json!({"action": "remove-snapshots", "snapshot-ids": [1]}),
                BranchCommitError::TableChange("remove-snapshots"),
            ),
            (
                json!({"action": "set-snapshot-ref", "ref-name": "t1", "type": "tag", "snapshot-id": 9}),
                BranchCommitError::OtherRef("t1".to_owned()),
            ),
            (
                json!({"action": "set-snapshot-ref", "ref-name": "main", "type": "tag", "snapshot-id": 9}),
                BranchCommitError::MainRef("set-snapshot-ref"),
            ),
            (
                json!({"action": "remove-snapshot-ref", "ref-name": "main"}),
                BranchCommitError::MainRef("remove-snapshot-ref"),
            ),
            (
                json!({"action": "remove-snapshot-ref", "ref-name": "t1"}),
                BranchCommitError::OtherRef("t1".to_owned()),
            ),
        ] {
            let updates = parse(json!([update]));
            assert_eq!(updates.len(), 1, "{update}");
            assert_eq!(
                translate(on(&table, Some(9)), asserts(Some(10)), updates),
                Err(refusal)
            );
        }
    }

    #[test]
    fn branch_refs_are_the_platforms() {
        assert!(is_branch_ref(REF));
        assert!(!is_branch_ref("dev"));
        assert!(!is_branch_ref("main"));
    }
}

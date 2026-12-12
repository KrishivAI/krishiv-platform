// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Step 6 of the commit path, the veto hooks: a closed, ordered list of checks that see the stored and the new
//! metadata, the writer and the table's facts. The first refusal ends the commit before any file is written
//! (step 6a). The list is closed in layer 1 (reading CT8):
//!
//! - (a) the quota: the bytes the commit adds against each quota scope's room; a commit that adds no more than
//!   it removes always passes;
//! - (b) the expiry floor (MS5, D6): no snapshot newer than the plan's time-travel period is removed, and none
//!   that `main` pointed at at some time inside it (`AS OF` a time needs the snapshot current then, which can be
//!   much older than the period);
//! - (c) a table owned by a sync takes commits from that sync or maintenance only (`KRISHIV_SYNC_TARGET_OWNED`);
//! - (d) a materialized view or streaming table takes commits from its pipeline or maintenance only;
//! - (e) a schema change may not drop a column a mask or row filter uses;
//! - (f) a `krishiv.managed_by = tracking` table takes commits from the tracking service or maintenance only;
//!   the tracking writer's epoch is handed to step 7, which checks the lease row in its transaction.
//!
//! The caller (part 2's route) supplies the facts: the bytes come from the manifests step 5 reads, the owners and
//! policy columns from the store. Nothing here reads the store or the object store.

use std::collections::BTreeSet;

use serde_json::Value;
use uuid::Uuid;

use crate::iceberg::commit::metadata::TableMetadata;

/// The table property that marks a table the tracking service manages.
pub const MANAGED_BY: &str = "krishiv.managed_by";

/// Who writes the commit, as step 1 resolved the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    /// An engine or client writing through the REST catalog (the ordinary writer).
    Client,
    /// The SQL path (`INSERT`, `MERGE`, ...) of one of our computes.
    Sql,
    /// The sync with this id.
    Sync(Uuid),
    /// The pipeline with this id (a materialized view's or streaming table's refresh).
    Pipeline(Uuid),
    /// The tracking service at this lease epoch.
    Tracking(i64),
    /// The platform's maintenance (compaction, expiry, orphan removal).
    Maintenance,
}

/// One quota scope's room (catalog, workspace, the trial's organization).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaRoom {
    /// The scope's name in the refusal's details (`schema`, `catalog`, `workspace`, `organization`).
    pub scope: &'static str,
    /// The cached total of the scope, in bytes.
    pub used: u64,
    /// The scope's limit, in bytes.
    pub limit: u64,
}

/// The bytes a commit changes, computed by the catalog from the manifests step 5 reads, never from the
/// client's snapshot summary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommitBytes {
    /// Every data, delete and metadata file the commit adds.
    pub added: u64,
    /// The files the commit removes from the current snapshot (they stay stored until expiry; used only to see
    /// that a commit lowers usage).
    pub removed: u64,
}

/// The table's facts the hooks need, read by the caller before step 6.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableFacts {
    /// The quota scopes that apply to the table; empty when none does.
    pub quotas: Vec<QuotaRoom>,
    /// The plan's time-travel period in milliseconds; `None` where no floor applies (the open edition).
    pub time_travel_ms: Option<i64>,
    /// The sync that owns the table, if one does.
    pub sync_owner: Option<Uuid>,
    /// The pipeline that owns the table (a materialized view or streaming table), if one does.
    pub pipeline_owner: Option<Uuid>,
    /// The field ids of the columns a mask or row filter on the table uses.
    pub policy_columns: BTreeSet<i64>,
}

/// The commit as the hooks see it.
#[derive(Debug, Clone, Copy)]
pub struct HookInput<'a> {
    /// The stored metadata (step 3's).
    pub old: &'a TableMetadata,
    /// The new metadata (step 4's).
    pub new: &'a TableMetadata,
    /// Who writes.
    pub writer: Writer,
    /// The bytes the commit changes.
    pub bytes: CommitBytes,
    /// The table's facts.
    pub facts: &'a TableFacts,
    /// The time of the commit in milliseconds since the epoch.
    pub now_ms: i64,
}

/// What step 7 must still check in its transaction after the hooks passed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Passed {
    /// Hook (f): the tracking lease epoch to compare with the workspace's lease row (`FOR SHARE`, unexpired by
    /// `clock_timestamp()`), or `None` when the table is not a tracking table or maintenance writes.
    pub tracking_epoch: Option<i64>,
}

/// A hook's refusal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HookRefusal {
    /// (a) The commit would take a quota scope over its limit (PL5's `quota_exceeded`).
    #[error("the commit adds {adding} bytes; the {scope} quota of {limit} bytes has {room} left")]
    QuotaExceeded {
        /// The scope.
        scope: &'static str,
        /// Its limit.
        limit: u64,
        /// Its room before the commit.
        room: u64,
        /// The bytes the commit adds.
        adding: u64,
    },
    /// (b) The commit removes a snapshot the time-travel period needs.
    #[error(
        "the commit expires snapshot {snapshot_id}, which is needed within the {period_ms} ms time-travel period"
    )]
    ExpiryBelowFloor {
        /// The snapshot.
        snapshot_id: i64,
        /// The period.
        period_ms: i64,
    },
    /// (c) The table is owned by a sync and the writer is not that sync.
    #[error("the table is written by its sync only")]
    SyncTargetOwned,
    /// (d) The table is owned by a pipeline and the writer is not that pipeline.
    #[error("the table is written by its pipeline only")]
    PipelineTargetOwned,
    /// (e) The schema change drops columns a mask or row filter uses.
    #[error("the schema change drops columns a mask or row filter uses (field ids {})", join(.0))]
    ColumnUsedByPolicy(Vec<i64>),
    /// (f) A tracking table refuses this writer.
    #[error("the table is managed by the tracking service")]
    TrackingTableManaged,
    /// (f) The commit's tracking epoch is not the workspace's unexpired lease (step 7).
    #[error("the tracking service's lease was lost")]
    TrackingLeaseLost,
}

fn join(ids: &[i64]) -> String {
    ids.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl HookRefusal {
    /// The HTTP status: every hook refusal is the caller's lack of a right, `403`.
    #[must_use]
    pub fn status(&self) -> u16 {
        403
    }

    /// Our error class (`quota_exceeded` is the platform's PL5 code).
    #[must_use]
    pub fn error_class(&self) -> &'static str {
        match self {
            Self::QuotaExceeded { .. } => "quota_exceeded",
            Self::ExpiryBelowFloor { .. } => "KRISHIV_EXPIRY_BELOW_TIME_TRAVEL",
            Self::SyncTargetOwned => "KRISHIV_SYNC_TARGET_OWNED",
            Self::PipelineTargetOwned => "KRISHIV_PIPELINE_TARGET_OWNED",
            Self::ColumnUsedByPolicy(_) => "KRISHIV_COLUMN_USED_BY_POLICY",
            Self::TrackingTableManaged => "KRISHIV_TRACKING_TABLE_MANAGED",
            Self::TrackingLeaseLost => "KRISHIV_TRACKING_LEASE_LOST",
        }
    }
}

/// Runs hooks (a) to (f) in order; the first refusal wins.
///
/// # Errors
/// The first hook that refuses.
pub fn run(input: &HookInput<'_>) -> Result<Passed, HookRefusal> {
    quota(input)?;
    expiry_floor(input)?;
    sync_owner(input)?;
    pipeline_owner(input)?;
    policy_columns(input)?;
    tracking(input)
}

fn quota(input: &HookInput<'_>) -> Result<(), HookRefusal> {
    let CommitBytes { added, removed } = input.bytes;
    if added <= removed {
        return Ok(());
    }
    for q in &input.facts.quotas {
        let room = q.limit.saturating_sub(q.used);
        if added > room {
            return Err(HookRefusal::QuotaExceeded {
                scope: q.scope,
                limit: q.limit,
                room,
                adding: added,
            });
        }
    }
    Ok(())
}

fn expiry_floor(input: &HookInput<'_>) -> Result<(), HookRefusal> {
    let Some(period_ms) = input.facts.time_travel_ms else {
        return Ok(());
    };
    let kept: BTreeSet<i64> = snapshots(input.new).map(|(id, _)| id).collect();
    let floor = input.now_ms.saturating_sub(period_ms);
    let needed = current_since(input.old, floor);
    match snapshots(input.old)
        .find(|(id, at)| !kept.contains(id) && (*at > floor || needed.contains(id)))
    {
        Some((snapshot_id, _)) => Err(HookRefusal::ExpiryBelowFloor {
            snapshot_id,
            period_ms,
        }),
        None => Ok(()),
    }
}

/// The snapshots `main` pointed at at some time after `floor`: the current one, every entry of the snapshot log
/// after `floor` and the last entry at or before it, which was current when the period began.
fn current_since(meta: &TableMetadata, floor: i64) -> BTreeSet<i64> {
    let mut needed: BTreeSet<i64> = meta.current_snapshot_id().into_iter().collect();
    let log = meta.as_map().get("snapshot-log").and_then(Value::as_array);
    for entry in log.into_iter().flatten().rev() {
        let Some(id) = entry.get("snapshot-id").and_then(Value::as_i64) else {
            continue;
        };
        needed.insert(id);
        let at = entry.get("timestamp-ms").and_then(Value::as_i64);
        if at.is_some_and(|at| at <= floor) {
            break;
        }
    }
    needed
}

fn sync_owner(input: &HookInput<'_>) -> Result<(), HookRefusal> {
    match input.facts.sync_owner {
        Some(owner) if ![Writer::Sync(owner), Writer::Maintenance].contains(&input.writer) => {
            Err(HookRefusal::SyncTargetOwned)
        }
        _ => Ok(()),
    }
}

fn pipeline_owner(input: &HookInput<'_>) -> Result<(), HookRefusal> {
    match input.facts.pipeline_owner {
        Some(owner) if ![Writer::Pipeline(owner), Writer::Maintenance].contains(&input.writer) => {
            Err(HookRefusal::PipelineTargetOwned)
        }
        _ => Ok(()),
    }
}

fn policy_columns(input: &HookInput<'_>) -> Result<(), HookRefusal> {
    if input.facts.policy_columns.is_empty() {
        return Ok(());
    }
    let after = input.new.current_field_ids();
    let dropped: Vec<i64> = input
        .old
        .current_field_ids()
        .intersection(&input.facts.policy_columns)
        .filter(|id| !after.contains(id))
        .copied()
        .collect();
    if dropped.is_empty() {
        Ok(())
    } else {
        Err(HookRefusal::ColumnUsedByPolicy(dropped))
    }
}

fn tracking(input: &HookInput<'_>) -> Result<Passed, HookRefusal> {
    if property(input.old, MANAGED_BY) != Some("tracking") {
        return Ok(Passed::default());
    }
    match input.writer {
        Writer::Tracking(epoch) => Ok(Passed {
            tracking_epoch: Some(epoch),
        }),
        Writer::Maintenance => Ok(Passed::default()),
        _ => Err(HookRefusal::TrackingTableManaged),
    }
}

fn property<'a>(meta: &'a TableMetadata, key: &str) -> Option<&'a str> {
    meta.as_map()
        .get("properties")
        .and_then(|p| p.get(key))
        .and_then(Value::as_str)
}

fn snapshots(meta: &TableMetadata) -> impl Iterator<Item = (i64, i64)> + '_ {
    meta.as_map()
        .get("snapshots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s.get("snapshot-id").and_then(Value::as_i64)?;
            let at = s
                .get("timestamp-ms")
                .and_then(Value::as_i64)
                .unwrap_or(i64::MAX);
            Some((id, at))
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: i64 = 10_000_000;

    fn md(value: Value) -> TableMetadata {
        TableMetadata::from_value(value).unwrap_or_else(|| {
            TableMetadata::from_value(json!({})).unwrap_or_else(|| unreachable!())
        })
    }

    fn check(
        old: &TableMetadata,
        new: &TableMetadata,
        writer: Writer,
        bytes: CommitBytes,
        facts: &TableFacts,
    ) -> Result<Passed, HookRefusal> {
        run(&HookInput {
            old,
            new,
            writer,
            bytes,
            facts,
            now_ms: NOW,
        })
    }

    fn plain(facts: &TableFacts, writer: Writer) -> Result<Passed, HookRefusal> {
        let m = md(json!({}));
        check(&m, &m, writer, CommitBytes::default(), facts)
    }

    fn room(scope: &'static str, used: u64, limit: u64) -> QuotaRoom {
        QuotaRoom { scope, used, limit }
    }

    #[test]
    fn a_plain_table_takes_any_writer() {
        let facts = TableFacts::default();
        for writer in [
            Writer::Client,
            Writer::Sql,
            Writer::Maintenance,
            Writer::Tracking(3),
        ] {
            assert_eq!(plain(&facts, writer), Ok(Passed::default()));
        }
    }

    #[test]
    fn quota_refuses_the_first_scope_over_and_passes_a_lowering_commit() {
        let m = md(json!({}));
        let facts = TableFacts {
            quotas: vec![room("schema", 90, 100), room("workspace", 10, 1_000)],
            ..TableFacts::default()
        };
        let bytes = |added, removed| CommitBytes { added, removed };
        assert!(check(&m, &m, Writer::Client, bytes(10, 0), &facts).is_ok());
        let refused = check(&m, &m, Writer::Client, bytes(11, 0), &facts);
        assert_eq!(
            refused,
            Err(HookRefusal::QuotaExceeded {
                scope: "schema",
                limit: 100,
                room: 10,
                adding: 11
            })
        );
        assert_eq!(
            refused.err().map(|e| e.error_class()),
            Some("quota_exceeded")
        );
        // Removing at least as much as it adds lowers usage: accepted even over the quota.
        let over = TableFacts {
            quotas: vec![room("schema", 200, 100)],
            ..TableFacts::default()
        };
        assert!(check(&m, &m, Writer::Client, bytes(50, 50), &over).is_ok());
        assert!(check(&m, &m, Writer::Client, bytes(51, 50), &over).is_err());
    }

    #[test]
    fn expiry_floor_refuses_removing_a_recent_snapshot_only() {
        let old = md(json!({"snapshots": [
            {"snapshot-id": 1, "timestamp-ms": NOW - 5_000},
            {"snapshot-id": 2, "timestamp-ms": NOW - 500},
            {"snapshot-id": 3, "timestamp-ms": NOW - 100}
        ]}));
        let drop_old = md(json!({"snapshots": [
            {"snapshot-id": 2, "timestamp-ms": NOW - 500}, {"snapshot-id": 3, "timestamp-ms": NOW - 100}
        ]}));
        let drop_recent = md(json!({"snapshots": [{"snapshot-id": 3, "timestamp-ms": NOW - 100}]}));
        let facts = TableFacts {
            time_travel_ms: Some(1_000),
            ..TableFacts::default()
        };
        let bytes = CommitBytes::default();
        assert!(check(&old, &drop_old, Writer::Maintenance, bytes, &facts).is_ok());
        let refused = check(&old, &drop_recent, Writer::Maintenance, bytes, &facts);
        assert_eq!(
            refused,
            Err(HookRefusal::ExpiryBelowFloor {
                snapshot_id: 2,
                period_ms: 1_000
            })
        );
        // No floor (the open edition): any expiry passes.
        let none = TableFacts::default();
        assert!(check(&old, &drop_recent, Writer::Maintenance, bytes, &none).is_ok());
    }

    #[test]
    fn expiry_floor_keeps_the_snapshot_that_was_current_when_the_period_began() {
        const DAY: i64 = 86_400_000;
        let snap = |id: i64, at: i64| json!({"snapshot-id": id, "timestamp-ms": at});
        // S0 on day -10, S1 on day 0, S2 on day 29; now is day 30 and the period is 7 days.
        let all = [snap(0, -10 * DAY), snap(1, 0), snap(2, 29 * DAY)];
        let with = |list: &[Value]| {
            md(json!({"snapshots": list, "snapshot-log": all.to_vec(),
            "current-snapshot-id": 2, "refs": {"main": {"snapshot-id": 2, "type": "branch"}}}))
        };
        let facts = TableFacts {
            time_travel_ms: Some(7 * DAY),
            ..TableFacts::default()
        };
        let go = |old: &TableMetadata, new: &TableMetadata| {
            run(&HookInput {
                old,
                new,
                writer: Writer::Maintenance,
                bytes: CommitBytes::default(),
                facts: &facts,
                now_ms: 30 * DAY,
            })
        };
        // `AS OF` day 25 needs S1, whose own time is far below the floor.
        assert_eq!(
            go(&with(&all), &with(&all[2..])),
            Err(HookRefusal::ExpiryBelowFloor {
                snapshot_id: 1,
                period_ms: 7 * DAY
            })
        );
        // S0 was replaced before the period began.
        assert!(go(&with(&all), &with(&all[1..])).is_ok());
        // Without a log the current snapshot is kept; a rolled back one stays needed for its days.
        let no_log = md(json!({"snapshots": [snap(1, 0)], "current-snapshot-id": 1}));
        assert!(go(&no_log, &md(json!({"snapshots": []}))).is_err());
        let rolled = md(
            json!({"snapshots": [snap(1, 0), snap(3, 5 * DAY)], "current-snapshot-id": 1,
            "snapshot-log": [snap(1, 0), snap(3, 5 * DAY), snap(1, 28 * DAY)]}),
        );
        assert!(go(&rolled, &md(json!({"snapshots": [snap(1, 0)]}))).is_err());
    }

    #[test]
    fn a_sync_owned_table_takes_its_sync_only() {
        let owner = Uuid::from_u128(1);
        let facts = TableFacts {
            sync_owner: Some(owner),
            ..TableFacts::default()
        };
        assert!(plain(&facts, Writer::Sync(owner)).is_ok());
        assert!(plain(&facts, Writer::Maintenance).is_ok());
        for writer in [Writer::Sync(Uuid::from_u128(2)), Writer::Client] {
            let refused = plain(&facts, writer);
            assert_eq!(refused, Err(HookRefusal::SyncTargetOwned));
        }
        assert_eq!(
            HookRefusal::SyncTargetOwned.error_class(),
            "KRISHIV_SYNC_TARGET_OWNED"
        );
    }

    #[test]
    fn a_pipeline_owned_table_takes_its_pipeline_only() {
        let owner = Uuid::from_u128(7);
        let facts = TableFacts {
            pipeline_owner: Some(owner),
            ..TableFacts::default()
        };
        assert!(plain(&facts, Writer::Pipeline(owner)).is_ok());
        assert!(plain(&facts, Writer::Maintenance).is_ok());
        assert_eq!(
            plain(&facts, Writer::Sql),
            Err(HookRefusal::PipelineTargetOwned)
        );
        assert_eq!(
            plain(&facts, Writer::Pipeline(Uuid::from_u128(8))),
            Err(HookRefusal::PipelineTargetOwned)
        );
    }

    #[test]
    fn dropping_a_policy_column_is_refused_nested_ones_too() {
        let schema = |fields: Value| {
            json!({"current-schema-id": 1, "schemas": [
                {"schema-id": 0, "fields": [{"id": 1, "name": "a", "type": "int"}]},
                {"schema-id": 1, "fields": fields}
            ]})
        };
        let old = md(schema(json!([
            {"id": 1, "name": "a", "type": "int"},
            {"id": 2, "name": "s", "type": {"type": "struct", "fields": [{"id": 3, "name": "x", "type": "string"}]}},
            {"id": 4, "name": "m", "type": {"type": "map", "key-id": 5, "key": "string", "value-id": 6,
                "value": {"type": "list", "element-id": 7, "element": "long"}}}
        ])));
        let without_x = md(schema(json!([
            {"id": 1, "name": "a", "type": "int"},
            {"id": 2, "name": "s", "type": {"type": "struct", "fields": []}},
            {"id": 4, "name": "m", "type": {"type": "map", "key-id": 5, "key": "string", "value-id": 6,
                "value": {"type": "list", "element-id": 7, "element": "long"}}}
        ])));
        let bytes = CommitBytes::default();
        let on = |ids: &[i64]| TableFacts {
            policy_columns: ids.iter().copied().collect(),
            ..TableFacts::default()
        };
        assert_eq!(
            check(&old, &without_x, Writer::Client, bytes, &on(&[3, 7])),
            Err(HookRefusal::ColumnUsedByPolicy(vec![3]))
        );
        assert!(check(&old, &without_x, Writer::Client, bytes, &on(&[1, 7])).is_ok());
        // A column the policy names that the old schema lacks is not this commit's drop.
        assert!(check(&old, &without_x, Writer::Client, bytes, &on(&[99])).is_ok());
        // A version 1 file's single `schema` is read too.
        let v1 = md(json!({"schema": {"fields": [{"id": 1, "name": "a", "type": "int"}]}}));
        let v1_empty = md(json!({"schema": {"fields": []}}));
        assert_eq!(
            check(&v1, &v1_empty, Writer::Client, bytes, &on(&[1])),
            Err(HookRefusal::ColumnUsedByPolicy(vec![1]))
        );
    }

    #[test]
    fn a_tracking_table_takes_tracking_and_maintenance_and_hands_the_epoch_on() {
        let m = md(json!({"properties": {"krishiv.managed_by": "tracking"}}));
        let facts = TableFacts::default();
        let go = |writer| check(&m, &m, writer, CommitBytes::default(), &facts);
        assert_eq!(
            go(Writer::Tracking(42)),
            Ok(Passed {
                tracking_epoch: Some(42)
            })
        );
        assert_eq!(go(Writer::Maintenance), Ok(Passed::default()));
        for writer in [Writer::Sql, Writer::Client] {
            assert_eq!(go(writer), Err(HookRefusal::TrackingTableManaged));
        }
        // The stored metadata decides: a commit cannot unmark the table to get past the hook.
        let unmarked = md(json!({"properties": {}}));
        assert_eq!(
            check(&m, &unmarked, Writer::Sql, CommitBytes::default(), &facts),
            Err(HookRefusal::TrackingTableManaged)
        );
    }

    #[test]
    fn hooks_run_in_order_and_the_first_refusal_wins() {
        let m = md(json!({"properties": {"krishiv.managed_by": "tracking"}}));
        let facts = TableFacts {
            quotas: vec![room("workspace", 0, 1)],
            sync_owner: Some(Uuid::from_u128(1)),
            ..TableFacts::default()
        };
        let big = CommitBytes {
            added: 2,
            removed: 0,
        };
        let refused = check(&m, &m, Writer::Sql, big, &facts);
        assert!(matches!(refused, Err(HookRefusal::QuotaExceeded { .. })));
        let refused = check(&m, &m, Writer::Sql, CommitBytes::default(), &facts);
        assert_eq!(refused, Err(HookRefusal::SyncTargetOwned));
        assert!(refused.err().is_some_and(|e| e.status() == 403));
    }

    #[test]
    fn every_refusal_has_its_class() {
        let cases = [
            (
                HookRefusal::ExpiryBelowFloor {
                    snapshot_id: 1,
                    period_ms: 2,
                },
                "KRISHIV_EXPIRY_BELOW_TIME_TRAVEL",
            ),
            (
                HookRefusal::PipelineTargetOwned,
                "KRISHIV_PIPELINE_TARGET_OWNED",
            ),
            (
                HookRefusal::ColumnUsedByPolicy(vec![1, 2]),
                "KRISHIV_COLUMN_USED_BY_POLICY",
            ),
            (
                HookRefusal::TrackingTableManaged,
                "KRISHIV_TRACKING_TABLE_MANAGED",
            ),
        ];
        for (refusal, class) in cases {
            assert_eq!(refusal.error_class(), class);
            assert!(!refusal.to_string().is_empty());
        }
        assert!(
            HookRefusal::ColumnUsedByPolicy(vec![1, 2])
                .to_string()
                .contains("1, 2")
        );
    }
}

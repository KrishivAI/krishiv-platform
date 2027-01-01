// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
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
//!   the tracking writer's epoch is handed to step 7, which checks the lease row in its transaction;
//! - (g) no snapshot a zero-copy branch stands on is removed (`crate::branches`): the head of every platform branch's
//!   ref and the base of a live branch that has not written the table. It runs on every plan and for every writer,
//!   maintenance included: expiry takes the same pins as input. Ancestors of a head may go, as Iceberg allows. Step 7
//!   runs it again ([`RemovedSnapshots`]) on the branches it reads once it holds the table's row;
//! - (h) no snapshot a stream needs to find its position is removed (`super::streams`): a stream that starts again
//!   looks for its newest mark from the head of the branch it writes, parent by parent;
//! - (i) no snapshot is removed in a workspace with a materialized view or a pipeline: which snapshot of a source each
//!   read last is not stored, so any of them may be that one. Step 7 reads this again too.
//!
//! The caller (part 2's route) supplies the facts: the bytes come from the manifests step 5 reads, the owners and
//! policy columns from the store. Nothing here reads the store or the object store.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use uuid::Uuid;

use crate::branches::view::is_branch_ref;
use crate::branches::{BranchBase, ref_name};
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::streams;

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

/// A live zero-copy branch that holds the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPin {
    /// The branch's id.
    pub branch_id: Uuid,
    /// Its name, for the refusal.
    pub name: String,
    /// Its base on the table.
    pub base: BranchBase,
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
    /// The live branches that hold the table.
    pub branches: Vec<BranchPin>,
    /// Whether the workspace has a materialized view or a pipeline, which read snapshots nobody has on record.
    pub view_reads: bool,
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
    /// (g) The commit removes a snapshot a zero-copy branch stands on. `400`: a retry cannot pass until the branch is
    /// discarded or ends.
    #[error(
        "the commit expires snapshot {snapshot_id}, which the branch `{branch}` reads; discard the branch or keep the \
         snapshot"
    )]
    SnapshotPinnedByBranch {
        /// The snapshot.
        snapshot_id: i64,
        /// The branch's name, or its ref when the branch is being discarded.
        branch: String,
    },
    /// (g) The commit removes a snapshot while the base of a branch that has not written the table is not read from
    /// its metadata file yet: until then any snapshot may be the base.
    #[error(
        "the commit expires snapshots, and the base of the branch `{branch}` on this table is not read yet; try again \
         later, discard the branch or keep the snapshots"
    )]
    BranchBaseNotRead {
        /// The branch's name.
        branch: String,
    },
    /// (h) The commit removes a snapshot between the head of a branch and the newest mark of a stream that writes it.
    /// `400`: a retry cannot pass until the stream has written again.
    #[error(
        "the commit expires snapshot {snapshot_id}, which the stream `{stream}` needs to find its position when it \
         starts again; the platform's own snapshot expiry (the table's maintenance settings) keeps such snapshots"
    )]
    SnapshotPinnedByStream {
        /// The snapshot.
        snapshot_id: i64,
        /// The stream, as its marks name it.
        stream: String,
    },
    /// (i) The commit removes a snapshot in a workspace with a materialized view or a pipeline.
    #[error(
        "the commit expires snapshot {snapshot_id}, and a materialized view or a pipeline of the workspace may still \
         read it; the platform's own snapshot expiry (the table's maintenance settings) waits for the same reason"
    )]
    SnapshotPinnedByView {
        /// The snapshot.
        snapshot_id: i64,
    },
}

fn join(ids: &[i64]) -> String {
    ids.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl HookRefusal {
    /// The HTTP status: `403`, the caller's lack of a right, but for a pinned snapshot, `400`: no right removes it.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::SnapshotPinnedByBranch { .. }
            | Self::BranchBaseNotRead { .. }
            | Self::SnapshotPinnedByStream { .. }
            | Self::SnapshotPinnedByView { .. } => 400,
            _ => 403,
        }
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
            Self::SnapshotPinnedByBranch { .. } | Self::BranchBaseNotRead { .. } => {
                "KRISHIV_SNAPSHOT_PINNED_BY_BRANCH"
            }
            Self::SnapshotPinnedByStream { .. } => "KRISHIV_SNAPSHOT_PINNED_BY_STREAM",
            Self::SnapshotPinnedByView { .. } => "KRISHIV_SNAPSHOT_PINNED_BY_VIEW",
        }
    }
}

/// Runs hooks (a) to (f) in order, (g), (h) and (i) right after (b); the first refusal wins.
///
/// # Errors
/// The first hook that refuses.
pub fn run(input: &HookInput<'_>) -> Result<Passed, HookRefusal> {
    quota(input)?;
    expiry_floor(input)?;
    pins(input)?;
    sync_owner(input)?;
    pipeline_owner(input)?;
    policy_columns(input)?;
    tracking(input)
}

/// Hook (a) for a request that commits to several tables: what they add together against each scope's room. Each
/// table is its schema, its bytes and its rooms. A table that lowers usage counts for nothing, so what it removes makes
/// no room for another table: its files stay stored until they expire.
///
/// # Errors
/// [`HookRefusal::QuotaExceeded`] for the first scope over.
pub(crate) fn quota_of_all(
    tables: &[(Uuid, CommitBytes, &[QuotaRoom])],
) -> Result<(), HookRefusal> {
    // Every table is in one catalog, so only a schema's rooms differ from table to table.
    let mut scopes: Vec<(&QuotaRoom, Option<Uuid>, u64)> = Vec::new();
    for &(schema, CommitBytes { added, removed }, rooms) in tables {
        if added <= removed {
            continue;
        }
        for room in rooms {
            let schema = (room.scope == "schema").then_some(schema);
            match scopes
                .iter_mut()
                .find(|(seen, of, _)| seen.scope == room.scope && *of == schema)
            {
                Some((_, _, sum)) => *sum = sum.saturating_add(added),
                None => scopes.push((room, schema, added)),
            }
        }
    }
    for (q, _, adding) in scopes {
        let room = q.limit.saturating_sub(q.used);
        if adding > room {
            return Err(HookRefusal::QuotaExceeded {
                scope: q.scope,
                limit: q.limit,
                room,
                adding,
            });
        }
    }
    Ok(())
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
pub(crate) fn current_since(meta: &TableMetadata, floor: i64) -> BTreeSet<i64> {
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

/// Hooks (g), (h) and (i).
fn pins(input: &HookInput<'_>) -> Result<(), HookRefusal> {
    let removed = RemovedSnapshots::new(input.old, input.new);
    if removed.is_empty() {
        return Ok(());
    }
    removed.check(&input.facts.branches)?;
    // The marks are in the metadata the commit was built on, and the swap holds only while the table still points at
    // it: this one needs no second look.
    if let Some((snapshot_id, stream)) = streams::pins(input.old)
        .into_iter()
        .find(|(id, _)| removed.removed.contains(id))
    {
        return Err(HookRefusal::SnapshotPinnedByStream {
            snapshot_id,
            stream,
        });
    }
    removed.check_views(input.facts.view_reads)
}

/// What hooks (g) and (i) need of a commit's two metadata files: the snapshots it removes and the heads of the platform
/// branches' refs. The swap carries it to run the hooks again on what it reads under the table's lock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedSnapshots {
    removed: BTreeSet<i64>,
    /// The `krishiv-branch-*` refs of the metadata the commit was built on, by name.
    heads: BTreeMap<String, i64>,
}

impl RemovedSnapshots {
    /// Of a commit from `old` to `new`.
    #[must_use]
    pub fn new(old: &TableMetadata, new: &TableMetadata) -> Self {
        let kept: BTreeSet<i64> = snapshots(new).map(|(id, _)| id).collect();
        let removed = snapshots(old)
            .map(|(id, _)| id)
            .filter(|id| !kept.contains(id))
            .collect();
        let refs = old.as_map().get("refs").and_then(Value::as_object);
        let heads = refs
            .into_iter()
            .flatten()
            .filter(|(name, _)| is_branch_ref(name))
            .filter_map(|(name, _)| Some((name.clone(), old.ref_snapshot_id(name)?)))
            .collect();
        Self { removed, heads }
    }

    /// Whether the commit removes nothing, so no branch can refuse it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty()
    }

    /// Hook (i): whether the workspace has a materialized view or a pipeline.
    ///
    /// # Errors
    /// [`HookRefusal::SnapshotPinnedByView`] when it has one and the commit removes a snapshot.
    pub fn check_views(&self, view_reads: bool) -> Result<(), HookRefusal> {
        match self.removed.first() {
            Some(&snapshot_id) if view_reads => {
                Err(HookRefusal::SnapshotPinnedByView { snapshot_id })
            }
            _ => Ok(()),
        }
    }

    /// Hook (g) against the live branches that hold the table.
    ///
    /// # Errors
    /// [`HookRefusal::SnapshotPinnedByBranch`] for the head of a branch's ref, also of one that is being discarded, or
    /// the base of a branch that has not written the table; [`HookRefusal::BranchBaseNotRead`] while such a base is
    /// not known.
    pub fn check(&self, branches: &[BranchPin]) -> Result<(), HookRefusal> {
        if self.is_empty() {
            return Ok(());
        }
        let mut heads = self.heads.clone();
        for pin in branches {
            let held = match heads.remove(&ref_name(pin.branch_id)) {
                Some(head) => Some(head),
                None => match pin.base {
                    BranchBase::Unresolved => {
                        return Err(HookRefusal::BranchBaseNotRead {
                            branch: pin.name.clone(),
                        });
                    }
                    BranchBase::Empty => None,
                    BranchBase::At(base) => Some(base),
                },
            };
            if let Some(snapshot_id) = held.filter(|id| self.removed.contains(id)) {
                return Err(HookRefusal::SnapshotPinnedByBranch {
                    snapshot_id,
                    branch: pin.name.clone(),
                });
            }
        }
        // The refs of branches that are being discarded: housekeeping removes them in commits of their own first.
        match heads.iter().find(|(_, id)| self.removed.contains(id)) {
            Some((name, id)) => Err(HookRefusal::SnapshotPinnedByBranch {
                snapshot_id: *id,
                branch: name.clone(),
            }),
            None => Ok(()),
        }
    }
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

pub(crate) fn property<'a>(meta: &'a TableMetadata, key: &str) -> Option<&'a str> {
    meta.as_map()
        .get("properties")
        .and_then(|p| p.get(key))
        .and_then(Value::as_str)
}

/// Every snapshot with its time; one without a time counts as the newest.
pub(crate) fn snapshots(meta: &TableMetadata) -> impl Iterator<Item = (i64, i64)> + '_ {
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
    fn a_branch_keeps_its_base_and_then_its_head_for_every_writer() {
        let id = Uuid::from_u128(7);
        let of = |ids: &[i64], refs: Value| {
            let list: Vec<Value> = ids
                .iter()
                .map(|id| json!({"snapshot-id": id, "timestamp-ms": id}))
                .collect();
            md(json!({"snapshots": list, "current-snapshot-id": 4, "refs": refs}))
        };
        let facts = |base| TableFacts {
            branches: vec![BranchPin {
                branch_id: id,
                name: "dev".to_owned(),
                base,
            }],
            ..TableFacts::default()
        };
        let remove = |refs: &Value, kept: &[i64], facts: &TableFacts| {
            let results = [Writer::Client, Writer::Maintenance].map(|writer| {
                let (old, new) = (of(&[1, 2, 3, 4], refs.clone()), of(kept, json!({})));
                check(&old, &new, writer, CommitBytes::default(), facts).err()
            });
            assert_eq!(results[0], results[1]);
            let [result, _] = results;
            result
        };
        let pinned = |snapshot_id, branch: &str| {
            Some(HookRefusal::SnapshotPinnedByBranch {
                snapshot_id,
                branch: branch.to_owned(),
            })
        };
        // Not written yet: the base stays, what is older may go, and an unread base keeps everything. No plan floor
        // is set here (the open edition).
        let none = json!({});
        let at = |id| facts(BranchBase::At(id));
        assert_eq!(remove(&none, &[3, 4], &at(2)), pinned(2, "dev"));
        assert_eq!(remove(&none, &[2, 3, 4], &at(2)), None);
        let unresolved = facts(BranchBase::Unresolved);
        let not_read = HookRefusal::BranchBaseNotRead {
            branch: "dev".to_owned(),
        };
        assert_eq!(not_read.status(), 400);
        assert_eq!(remove(&none, &[2, 3, 4], &unresolved), Some(not_read));
        assert_eq!(remove(&none, &[1, 2, 3, 4], &unresolved), None);
        assert_eq!(remove(&none, &[4], &facts(BranchBase::Empty)), None);
        // Written: the head stays, the base may go.
        let mut refs = json!({});
        refs[ref_name(id)] = json!({"snapshot-id": 3, "type": "branch"});
        assert_eq!(remove(&refs, &[3, 4], &at(2)), None);
        assert_eq!(remove(&refs, &[2, 4], &at(2)), pinned(3, "dev"));
        // Being discarded (no live row): the ref still holds its head.
        let gone = TableFacts::default();
        assert_eq!(remove(&refs, &[4], &gone), pinned(3, &ref_name(id)));
        // A user's own ref is not a pin of the platform's.
        let users = json!({"t1": {"snapshot-id": 3, "type": "tag"}});
        assert_eq!(remove(&users, &[4], &gone), None);
    }

    #[test]
    fn a_stream_keeps_its_mark_and_what_is_newer_for_every_writer() {
        let table = |ids: &[i64]| {
            let list: Vec<Value> = ids
                .iter()
                .map(|id| {
                    let mark = (*id == 2).then_some("ingest/v1/a/7");
                    json!({"snapshot-id": id, "parent-snapshot-id": id - 1, "timestamp-ms": id,
                           "summary": {"operation": "append", "krishiv.idempotency-key": mark}})
                })
                .collect();
            md(json!({"snapshots": list, "current-snapshot-id": 4}))
        };
        let remove = |kept: &[i64], writer| {
            let facts = TableFacts::default();
            let (old, new) = (table(&[1, 2, 3, 4]), table(kept));
            check(&old, &new, writer, CommitBytes::default(), &facts).err()
        };
        for writer in [Writer::Client, Writer::Sql, Writer::Maintenance] {
            assert_eq!(remove(&[2, 3, 4], writer), None);
            for (kept, snapshot_id) in [(&[1, 3, 4], 2), (&[1, 2, 4], 3)] {
                let refused = remove(kept, writer).expect("refused");
                assert_eq!(
                    (refused.status(), refused.error_class()),
                    (400, "KRISHIV_SNAPSHOT_PINNED_BY_STREAM")
                );
                let stream = "ingest/v1/a".to_owned();
                assert_eq!(
                    refused,
                    HookRefusal::SnapshotPinnedByStream {
                        snapshot_id,
                        stream
                    }
                );
            }
        }
    }

    #[test]
    fn a_workspace_with_a_view_keeps_every_snapshot() {
        let table = |ids: &[i64]| {
            let list: Vec<Value> = ids
                .iter()
                .map(|id| json!({"snapshot-id": id, "timestamp-ms": id}))
                .collect();
            md(json!({"snapshots": list, "current-snapshot-id": 2}))
        };
        let facts = TableFacts {
            view_reads: true,
            ..TableFacts::default()
        };
        let (old, new) = (table(&[1, 2]), table(&[2]));
        for writer in [Writer::Client, Writer::Maintenance] {
            let refused = check(&old, &new, writer, CommitBytes::default(), &facts).err();
            assert_eq!(
                refused,
                Some(HookRefusal::SnapshotPinnedByView { snapshot_id: 1 })
            );
            // Every other commit passes.
            assert!(check(&old, &old, writer, CommitBytes::default(), &facts).is_ok());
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

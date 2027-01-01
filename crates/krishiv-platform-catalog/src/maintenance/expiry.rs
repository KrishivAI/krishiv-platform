// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Snapshot expiry (catalog spec section 8.2): the housekeeping that does the due expiry runs.
//!
//! A run reads the table's metadata, makes a [`Plan`] and removes the plan's snapshots with one commit of its own,
//! through every hook and freeze of a caller's commit. It removes snapshots from the metadata only: **no file is
//! deleted**, so the data files that only a removed snapshot used stay in the table's folder.
//!
//! A snapshot stays while one of these needs it:
//! - time travel: it is younger than the period, or `main` or another branch stood on it when the period began. The
//!   period is the longest of the settings' days, the edition's time travel and the table's own Iceberg properties;
//! - the newest `keep_last` of each branch;
//! - a branch or a tag that points at it; expiry removes and moves no ref;
//! - a zero-copy branch that was cut at it, also while the branch is being discarded;
//! - a stream that finds its position by it ([`streams::pins`]);
//! - a materialized view or a pipeline in the workspace: then no snapshot of the workspace goes ([`super::pins`]).
//!
//! The plan is made on what was read before the commit. What changes in between is caught by the commit: the swap
//! holds only while the table points at the file the plan was made on, and the hooks look again at the branches and the
//! views under the table's lock. A run that loses that race makes a new plan.
//!
//! The housekeeping loop's transaction only reads. A run is claimed, and ended, in a transaction of its workspace; one
//! whose `platformd` stopped half way goes back in the queue when its lease passes, and then finds done what was
//! committed. A table that fails keeps none of the others.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::runs::{self, Claimed, Kind, Outcome};
use super::{DEFAULT_EXPIRY_ENABLED, DEFAULT_KEEP_DAYS, DEFAULT_KEEP_LAST};
use crate::branches::cleanup::support_id;
use crate::branches::{BranchBase, ref_name, store as branch_store};
use crate::iceberg::commit::hooks::{BranchPin, HookRefusal, current_since, snapshots};
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::route::{now_ms, prepare_work, run};
use crate::iceberg::commit::streams;
use crate::iceberg::commit::updates::Update;
use crate::iceberg::error::IcebergError;
use crate::iceberg::routes::{IcebergState, log_cause};

/// The key of a run's result that says it left snapshots for a reason that can go away without a commit to the table:
/// the planner queues such a table again.
pub const LOOK_AGAIN: &str = "look_again";

/// The housekeeping's name in the loop, in its commits' log rows, in their audit records and in their events.
pub const NAME: &str = "catalog.snapshot_expiry";

/// A step begins no run after this long. With the bounds below, the last run it began ends within the loop's lease of
/// 30 s.
const BUDGET: Duration = Duration::from_secs(5);
/// A run makes no new plan once its step is this old.
const REPLAN_WITHIN: Duration = Duration::from_secs(10);
/// How often a run that lost a race makes a new plan, the first included.
const TRIES: usize = 3;
/// The bound of each of a run's two reads of the metadata and of the write of the new file.
const FILE_WITHIN: Duration = Duration::from_secs(5);
/// Longer than a run can take; a `platformd` that stopped holds its run no longer than this.
const LEASE: SignedDuration = SignedDuration::from_mins(2);
/// The most workspaces one pass takes a run of.
const WORKSPACES: i64 = 20;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What a table's expiry goes by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// The days a snapshot is kept.
    pub keep_days: i32,
    /// The newest snapshots kept on each branch, whatever their age.
    pub keep_last: i32,
    /// The edition's time travel in milliseconds, if it has one.
    pub time_travel_ms: Option<i64>,
    /// Whether the workspace has a materialized view or a pipeline.
    pub view_reads: bool,
}

/// What a run does to its table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing may be removed now, for this reason.
    Keep {
        /// A word for the run's result.
        reason: &'static str,
        /// [`LOOK_AGAIN`].
        look_again: bool,
    },
    /// These snapshots go; none, when every one is needed.
    Remove {
        /// The snapshots, in the metadata's order.
        snapshots: Vec<i64>,
        /// How many stay.
        kept: usize,
        /// [`LOOK_AGAIN`].
        look_again: bool,
    },
}

/// Which snapshots of `meta` go at `now_ms`. `branches` are the zero-copy branches that hold the table, the ones that
/// are being discarded included.
#[must_use]
pub fn plan(meta: &TableMetadata, rules: &Rules, branches: &[BranchPin], now_ms: i64) -> Plan {
    let keep = |reason, look_again| Plan::Keep { reason, look_again };
    if rules.view_reads {
        return keep("a view or a pipeline may read any snapshot", true);
    }
    let Some(own) = Properties::read(meta) else {
        return keep("the table's own expiry properties are not readable", false);
    };
    if !own.collected {
        return keep("the table's property gc.enabled is not true", false);
    }
    let mut bases = BTreeSet::new();
    for pin in branches {
        // A branch that wrote the table has a ref, which is kept as every ref is.
        if meta.ref_snapshot_id(&ref_name(pin.branch_id)).is_some() {
            continue;
        }
        match pin.base {
            BranchBase::Unresolved => return keep("a branch's base is not read yet", true),
            BranchBase::Empty => {}
            BranchBase::At(base) => {
                bases.insert(base);
            }
        }
    }
    let days = i64::from(rules.keep_days).saturating_mul(DAY_MS);
    let longest = [Some(days), rules.time_travel_ms, own.max_age_ms]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(days);
    let needed = needed(meta, rules, &own, now_ms.saturating_sub(longest));
    let (kept, gone): (Vec<i64>, Vec<i64>) = snapshots(meta)
        .map(|(id, _)| id)
        .partition(|id| needed.contains(id) || bases.contains(id));
    // The planner goes by the settings' days and by the table's commits. What a longer period or a branch's base holds
    // comes free with neither.
    let at_days = self::needed(meta, rules, &own, now_ms.saturating_sub(days));
    let look_again = kept.iter().any(|id| !at_days.contains(id));
    Plan::Remove {
        snapshots: gone,
        kept: kept.len(),
        look_again,
    }
}

/// The snapshots something in the metadata needs, when the period began at `cutoff`.
fn needed(meta: &TableMetadata, rules: &Rules, own: &Properties, cutoff: i64) -> BTreeSet<i64> {
    let mut needed = current_since(meta, cutoff);
    needed.extend(
        snapshots(meta)
            .filter(|(_, at)| *at > cutoff)
            .map(|(id, _)| id),
    );
    let refs = meta.as_map().get("refs").and_then(Value::as_object);
    needed.extend(
        refs.into_iter()
            .flatten()
            .filter_map(|(_, r)| r.get("snapshot-id").and_then(Value::as_i64)),
    );
    needed.extend(streams::pins(meta).into_keys());
    let last = own.min_snapshots.max(i64::from(rules.keep_last)).max(1);
    let last = usize::try_from(last).unwrap_or(usize::MAX);
    let old: BTreeSet<i64> = snapshots(meta)
        .filter(|(_, at)| *at <= cutoff)
        .map(|(id, _)| id)
        .collect();
    for head in streams::heads(meta) {
        let line = streams::line(meta, head);
        // What the branch stood on when the period began.
        needed.extend(line.iter().find(|id| old.contains(id)));
        needed.extend(line.iter().take(last));
    }
    needed
}

/// The Iceberg properties of a table, and of its refs, that bound an expiry. The longest and the largest win.
struct Properties {
    /// `gc.enabled`.
    collected: bool,
    max_age_ms: Option<i64>,
    min_snapshots: i64,
}

impl Properties {
    /// `None` when one of them is there and does not say what it must.
    fn read(meta: &TableMetadata) -> Option<Self> {
        let of = |key: &str| {
            let value = meta.as_map().get("properties").and_then(|p| p.get(key));
            value.filter(|v| !v.is_null())
        };
        let collected = match of("gc.enabled") {
            None => true,
            Some(value) => value.as_str()?.eq_ignore_ascii_case("true"),
        };
        let number = |value: Option<&Value>| match value {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(text)) => text.trim().parse::<i64>().ok().map(Some),
            Some(value) => value.as_i64().map(Some),
        };
        let mut max_age_ms = number(of("history.expire.max-snapshot-age-ms"))?;
        let mut min_snapshots = number(of("history.expire.min-snapshots-to-keep"))?;
        let refs = meta.as_map().get("refs").and_then(Value::as_object);
        for r in refs.into_iter().flatten().map(|(_, r)| r) {
            max_age_ms = max_age_ms.max(number(r.get("max-snapshot-age-ms"))?);
            min_snapshots = min_snapshots.max(number(r.get("min-snapshots-to-keep"))?);
        }
        Some(Self {
            collected,
            max_age_ms,
            min_snapshots: min_snapshots.unwrap_or(1),
        })
    }
}

/// The housekeeping work that does the due expiry runs, every minute.
#[derive(Debug)]
pub struct SnapshotExpiry {
    state: IcebergState,
    budget: Duration,
}

impl SnapshotExpiry {
    /// The housekeeping over every workspace of `state`'s store, committing through `state`.
    #[must_use]
    pub fn new(mut state: IcebergState) -> Self {
        state.commit_limits.check_within = FILE_WITHIN;
        state.commit_limits.write_within = FILE_WITHIN;
        Self {
            state,
            budget: BUDGET,
        }
    }

    /// Sets how long a step begins new runs. A step always does one if one is due.
    #[must_use]
    pub const fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let started = Instant::now();
        let mut failed = None;
        loop {
            let mut did = false;
            for place in due(tx).await? {
                match self.one(place, started).await {
                    Ok(found) => did |= found,
                    // One workspace's failure must not stop the others.
                    Err(e) => {
                        failed.get_or_insert(e);
                    }
                }
                if started.elapsed() >= self.budget {
                    return failed.map_or(Ok(Step::More), Err);
                }
            }
            if !did {
                return failed.map_or(Ok(Step::Done), Err);
            }
        }
    }

    /// Does the workspace's oldest due run; `false` when another worker took it.
    async fn one(&self, place: (Uuid, Uuid), started: Instant) -> Result<bool, StoreError> {
        let mut tx = self.state.store.workspace(place.0, place.1).await?;
        let claimed = runs::claim(&mut tx, Kind::Expiry, LEASE).await?;
        tx.commit().await?;
        let Some(claimed) = claimed else {
            return Ok(false);
        };
        let outcome = self.expire(&claimed, started).await.unwrap_or_else(|e| {
            tracing::warn!(
                org_id = %claimed.org_id,
                workspace_id = %claimed.workspace_id,
                table_id = %claimed.table_id,
                cause = %log_cause(&e),
                "snapshots not expired"
            );
            Outcome::Failed(e.error_class().unwrap_or_else(|| e.kind()).to_owned())
        });
        let mut tx = self.state.store.workspace(place.0, place.1).await?;
        // `false` only when the run took longer than its lease: then it is another worker's.
        runs::finish(&mut tx, &claimed, &outcome).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Plans and commits, again when another change came first.
    async fn expire(&self, claimed: &Claimed, started: Instant) -> Result<Outcome, IcebergError> {
        for _ in 0..TRIES {
            match self.attempt(claimed).await {
                Err(e) if changed(&e) => {}
                ended => return ended,
            }
            if started.elapsed() >= REPLAN_WITHIN {
                break;
            }
        }
        Ok(skipped("the table takes no such commit now", true))
    }

    async fn attempt(&self, claimed: &Claimed) -> Result<Outcome, IcebergError> {
        let place = (claimed.org_id, claimed.workspace_id);
        let table = claimed.table_id;
        let mut tx = self
            .state
            .store
            .workspace(place.0, place.1)
            .await
            .map_err(IcebergError::Transaction)?;
        let settings = settings(&mut tx, table).await?;
        let step = prepare_work(&self.state, &mut tx, place, (NAME, None), table).await?;
        let branches = branch_store::all_pins(&mut tx, table).await?;
        tx.rollback().await.map_err(IcebergError::Transaction)?;
        let (Some(settings), Some(step)) = (settings, step) else {
            return Ok(skipped("the table is not there", true));
        };
        if !settings.enabled {
            return Ok(skipped("the settings turn it off", false));
        }
        let rules = Rules {
            keep_days: settings.keep_days,
            keep_last: settings.keep_last,
            time_travel_ms: step.table_facts().time_travel_ms,
            view_reads: step.table_facts().view_reads,
        };
        let stored = tokio::time::timeout(FILE_WITHIN, step.metadata(&self.state))
            .await
            .unwrap_or_else(|_| {
                Err(IcebergError::ObjectStore(
                    "the metadata file took too long to read".to_owned(),
                ))
            })?;
        let Some(meta) = stored else {
            return Ok(skipped("the table has no metadata yet", false));
        };
        let (snapshot_ids, kept, look_again) = match plan(&meta, &rules, &branches, now_ms()) {
            Plan::Keep { reason, look_again } => return Ok(skipped(reason, look_again)),
            Plan::Remove {
                snapshots,
                kept,
                look_again,
            } => (snapshots, kept, look_again),
        };
        let removed = snapshot_ids.len();
        let mut result = Map::new();
        result.insert("removed".to_owned(), json!(removed));
        result.insert("kept".to_owned(), json!(kept));
        result.insert(LOOK_AGAIN.to_owned(), json!(look_again));
        if removed == 0 {
            result.insert("reason".to_owned(), json!("every snapshot is needed"));
            return Ok(Outcome::Skipped(result));
        }
        if !claimed.dry_run {
            let update = Update::RemoveSnapshots { snapshot_ids };
            run(&self.state, step, &[], &[update], None, &support_id())
                .await
                .map_err(|failed| failed.error)?;
        }
        Ok(Outcome::Succeeded(result))
    }
}

fn skipped(reason: &str, look_again: bool) -> Outcome {
    let mut result = Map::new();
    result.insert("reason".to_owned(), json!(reason));
    result.insert(LOOK_AGAIN.to_owned(), json!(look_again));
    Outcome::Skipped(result)
}

/// Whether the commit was refused for something that came after the plan, or for now.
fn changed(error: &IcebergError) -> bool {
    matches!(
        error,
        IcebergError::CommitFailed(_)
            | IcebergError::CommitDeadline
            | IcebergError::Admission(_)
            | IcebergError::NoSuchTable(_)
            | IcebergError::Hook(
                HookRefusal::SnapshotPinnedByBranch { .. }
                    | HookRefusal::BranchBaseNotRead { .. }
                    | HookRefusal::SnapshotPinnedByStream { .. }
                    | HookRefusal::SnapshotPinnedByView { .. }
                    | HookRefusal::ExpiryBelowFloor { .. }
            )
    )
}

/// The workspaces with a run [`runs::claim`] would give, the longest waiting first.
async fn due(tx: &mut CrossOrgTx) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT r.org_id, r.workspace_id FROM maintenance_runs r \
         JOIN workspaces w ON w.org_id = r.org_id AND w.id = r.workspace_id AND w.state = 'active' \
         JOIN objects t ON t.org_id = r.org_id AND t.workspace_id = r.workspace_id AND t.id = r.table_id \
              AND t.state = 'live' AND t.deleted_at IS NULL \
         WHERE r.state = 'queued' AND r.kind = $1 AND r.not_before <= statement_timestamp() \
           AND NOT EXISTS (SELECT FROM maintenance_runs o WHERE o.org_id = r.org_id \
               AND o.workspace_id = r.workspace_id AND o.table_id = r.table_id AND o.state = 'running') \
         GROUP BY r.org_id, r.workspace_id ORDER BY min(r.not_before), r.workspace_id LIMIT $2",
    )
    .bind(Kind::Expiry.as_str())
    .bind(WORKSPACES)
    .fetch_all(&mut **tx)
    .await?)
}

#[derive(Debug, sqlx::FromRow)]
struct Settings {
    enabled: bool,
    keep_days: i32,
    keep_last: i32,
}

/// The settings that apply to a managed table: its own, then its workspace's, then the defaults.
async fn settings(
    conn: &mut sqlx::PgConnection,
    table: Uuid,
) -> Result<Option<Settings>, sqlx::Error> {
    sqlx::query_as(
        "SELECT COALESCE(own.expiry_enabled, shared.expiry_enabled, $2) AS enabled, \
                COALESCE(own.expiry_keep_days, shared.expiry_keep_days, $3) AS keep_days, \
                COALESCE(own.expiry_keep_last, shared.expiry_keep_last, $4) AS keep_last \
         FROM tables t \
         LEFT JOIN maintenance_policies own ON own.org_id = t.org_id AND own.workspace_id = t.workspace_id \
              AND own.object_id = t.object_id \
         LEFT JOIN maintenance_policies shared ON shared.org_id = t.org_id \
              AND shared.workspace_id = t.workspace_id AND shared.object_id IS NULL \
         WHERE t.object_id = $1 AND t.managed",
    )
    .bind(table)
    .bind(DEFAULT_EXPIRY_ENABLED)
    .bind(DEFAULT_KEEP_DAYS)
    .bind(DEFAULT_KEEP_LAST)
    .fetch_optional(conn)
    .await
}

impl Work for SnapshotExpiry {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::iceberg::commit::hooks::{self, CommitBytes, HookInput, TableFacts, Writer};
    use crate::iceberg::commit::updates;

    const NOW: i64 = 100 * DAY_MS;

    /// A snapshot `days` old: `(id, parent, days, summary)`.
    type Snap = (i64, Option<i64>, i64, Value);

    /// A table whose `main` stood on each of `log` at that snapshot's time.
    fn table(snaps: &[Snap], log: &[i64], refs: Value, properties: Value) -> TableMetadata {
        let at = |id: i64| {
            let days = snaps.iter().find(|s| s.0 == id).map_or(0, |s| s.2);
            NOW - days * DAY_MS
        };
        let list: Vec<Value> = snaps
            .iter()
            .map(|(id, parent, _, summary)| {
                json!({"snapshot-id": id, "parent-snapshot-id": parent, "timestamp-ms": at(*id), "summary": summary})
            })
            .collect();
        let log: Vec<Value> = log
            .iter()
            .map(|id| json!({"snapshot-id": id, "timestamp-ms": at(*id)}))
            .collect();
        let current = refs["main"]["snapshot-id"].clone();
        TableMetadata::from_value(json!({
            "snapshots": list, "snapshot-log": log, "refs": refs, "properties": properties,
            "current-snapshot-id": current,
        }))
        .expect("an object")
    }

    fn main_at(id: i64) -> Value {
        json!({"main": {"snapshot-id": id, "type": "branch"}})
    }

    /// Snapshots 1 to 5 in one line, 50, 40, 30, 20 and 10 days old.
    fn line() -> Vec<Snap> {
        (1..=5)
            .map(|id| (id, (id > 1).then_some(id - 1), 60 - 10 * id, json!({})))
            .collect()
    }

    const RULES: Rules = Rules {
        keep_days: 7,
        keep_last: 1,
        time_travel_ms: None,
        view_reads: false,
    };

    fn pin(base: BranchBase) -> BranchPin {
        BranchPin {
            branch_id: Uuid::from_u128(7),
            name: "dev".to_owned(),
            base,
        }
    }

    /// What goes, and whether to look again.
    fn gone(meta: &TableMetadata, rules: &Rules, branches: &[BranchPin]) -> (Vec<i64>, bool) {
        match plan(meta, rules, branches, NOW) {
            Plan::Remove {
                snapshots,
                look_again,
                ..
            } => (snapshots, look_again),
            Plan::Keep { reason, .. } => panic!("kept: {reason}"),
        }
    }

    #[test]
    fn what_is_older_than_the_period_goes_and_what_it_began_with_stays() {
        let all = [1, 2, 3, 4, 5];
        let meta = table(&line(), &all, main_at(5), json!({}));
        // All are older than 7 days: the current one stays.
        assert_eq!(gone(&meta, &RULES, &[]), (vec![1, 2, 3, 4], false));
        // 25 days: 4 and 5 are younger, and 3 was current when the period began.
        let rules = Rules {
            keep_days: 25,
            ..RULES
        };
        assert_eq!(gone(&meta, &rules, &[]), (vec![1, 2], false));
        // The newest three, whatever their age.
        let rules = Rules {
            keep_last: 3,
            ..RULES
        };
        assert_eq!(gone(&meta, &rules, &[]), (vec![1, 2], false));
    }

    #[test]
    fn a_rolled_back_snapshot_stays_while_main_stood_on_it_within_the_period() {
        // `main` went 1, 2, 3 and back to 1; the log names it at 3's time too.
        let snaps = &line()[..3];
        let mut meta = table(snaps, &[1, 2, 3], main_at(1), json!({}));
        let log = meta
            .as_map_mut()
            .get_mut("snapshot-log")
            .and_then(Value::as_array_mut)
            .expect("the log");
        log.push(json!({"snapshot-id": 1, "timestamp-ms": NOW - 5 * DAY_MS}));
        assert_eq!(gone(&meta, &RULES, &[]), (vec![2], false));
        let log = meta.as_map_mut().get_mut("snapshot-log").expect("the log");
        log[3]["timestamp-ms"] = json!(NOW - 8 * DAY_MS);
        assert_eq!(gone(&meta, &RULES, &[]), (vec![2, 3], false));
    }

    #[test]
    fn a_longer_period_of_the_edition_or_the_table_wins_and_asks_to_look_again() {
        let all = [1, 2, 3, 4, 5];
        let edition = Rules {
            time_travel_ms: Some(25 * DAY_MS),
            ..RULES
        };
        let plain = table(&line(), &all, main_at(5), json!({}));
        assert_eq!(gone(&plain, &edition, &[]), (vec![1, 2], true));
        let age = (25 * DAY_MS).to_string();
        let own = json!({"history.expire.max-snapshot-age-ms": age});
        let meta = table(&line(), &all, main_at(5), own);
        assert_eq!(gone(&meta, &RULES, &[]), (vec![1, 2], true));
        // A shorter one does not.
        let own = json!({"history.expire.max-snapshot-age-ms": "1"});
        let meta = table(&line(), &all, main_at(5), own);
        let rules = Rules {
            keep_days: 25,
            ..RULES
        };
        assert_eq!(gone(&meta, &rules, &[]), (vec![1, 2], false));
        // So for the number of snapshots, of the table and of one ref.
        let own = json!({"history.expire.min-snapshots-to-keep": "4"});
        let meta = table(&line(), &all, main_at(5), own);
        assert_eq!(gone(&meta, &RULES, &[]), (vec![1], false));
        let mut refs = main_at(5);
        refs["main"]["min-snapshots-to-keep"] = json!(2);
        refs["main"]["max-snapshot-age-ms"] = json!(1);
        let meta = table(&line(), &all, refs, json!({}));
        assert_eq!(gone(&meta, &RULES, &[]), (vec![1, 2, 3], false));
    }

    #[test]
    fn tags_and_branches_keep_what_they_point_at() {
        let mut refs = main_at(5);
        refs["v1"] = json!({"snapshot-id": 1, "type": "tag"});
        refs["dev"] = json!({"snapshot-id": 3, "type": "branch"});
        let meta = table(&line(), &[1, 2, 3, 4, 5], refs, json!({}));
        assert_eq!(gone(&meta, &RULES, &[]), (vec![2, 4], false));
    }

    #[test]
    fn a_zero_copy_branch_keeps_its_base_until_it_has_a_ref() {
        let all = [1, 2, 3, 4, 5];
        let meta = table(&line(), &all, main_at(5), json!({}));
        let at = [pin(BranchBase::At(2))];
        assert_eq!(gone(&meta, &RULES, &at), (vec![1, 3, 4], true));
        let empty = [pin(BranchBase::Empty)];
        assert_eq!(gone(&meta, &RULES, &empty), (vec![1, 2, 3, 4], false));
        let unread = plan(&meta, &RULES, &[pin(BranchBase::Unresolved)], NOW);
        assert!(matches!(
            unread,
            Plan::Keep {
                look_again: true,
                ..
            }
        ));
        let mut refs = main_at(5);
        refs[ref_name(Uuid::from_u128(7))] = json!({"snapshot-id": 3, "type": "branch"});
        let meta = table(&line(), &all, refs, json!({}));
        for base in [BranchBase::At(2), BranchBase::Unresolved] {
            assert_eq!(gone(&meta, &RULES, &[pin(base)]), (vec![1, 2, 4], false));
        }
    }

    #[test]
    fn a_stream_that_has_not_written_for_long_keeps_its_chain() {
        let load = json!({"krishiv.idempotency-key": "ingest/v1/s/1"});
        let epoch = json!({"krishiv.query-id": "q", "krishiv.sink-id": "s", "krishiv.epoch": "1"});
        for mark in [load, epoch] {
            let mut snaps = line();
            snaps[1].3 = mark;
            let meta = table(&snaps, &[1, 2, 3, 4, 5], main_at(5), json!({}));
            assert_eq!(gone(&meta, &RULES, &[]), (vec![1], false));
        }
        // The key of one statement holds nothing.
        let mut snaps = line();
        snaps[1].3 = json!({"krishiv.idempotency-key": "3f0c"});
        let meta = table(&snaps, &[1, 2, 3, 4, 5], main_at(5), json!({}));
        assert_eq!(gone(&meta, &RULES, &[]), (vec![1, 2, 3, 4], false));
    }

    #[test]
    fn nothing_goes_with_a_view_or_where_the_table_forbids_it() {
        let keep = |properties: Value, rules: &Rules| {
            let meta = table(&line(), &[1, 2, 3, 4, 5], main_at(5), properties);
            match plan(&meta, rules, &[], NOW) {
                Plan::Keep { look_again, .. } => Some(look_again),
                Plan::Remove { .. } => None,
            }
        };
        let view = Rules {
            view_reads: true,
            ..RULES
        };
        assert_eq!(keep(json!({}), &view), Some(true));
        for forbids in [
            json!({"gc.enabled": "false"}),
            json!({"gc.enabled": "no"}),
            json!({"gc.enabled": 1}),
            json!({"history.expire.max-snapshot-age-ms": "5 days"}),
            json!({"history.expire.min-snapshots-to-keep": [3]}),
        ] {
            assert_eq!(keep(forbids.clone(), &RULES), Some(false), "{forbids}");
        }
        assert_eq!(keep(json!({"gc.enabled": "TRUE"}), &RULES), None);
    }

    #[test]
    fn an_empty_table_loses_nothing() {
        let meta = table(&[], &[], json!({}), json!({}));
        assert_eq!(gone(&meta, &RULES, &[]), (vec![], false));
    }

    /// Up to 12 snapshots, oldest first, each on an earlier one or on none, some with a stream's mark.
    fn history() -> impl Strategy<Value = Vec<Snap>> {
        let one = (any::<prop::sample::Index>(), 0..10_u8, 0..6_u8, 0..8_i64);
        prop::collection::vec(one, 1..12).prop_map(|made| {
            let mut days: Vec<i64> = made.iter().map(|m| m.3 * 5).collect();
            days.sort_unstable_by(|a, b| b.cmp(a));
            made.iter()
                .zip(days)
                .zip(1_i64..)
                .map(|(((on, root, mark, _), days), id)| {
                    let parent = (id > 1 && *root > 0).then(|| {
                        let earlier = usize::try_from(id - 1).expect("small");
                        i64::try_from(on.index(earlier)).expect("small") + 1
                    });
                    let summary = match mark {
                        0 => json!({"krishiv.idempotency-key": format!("ingest/v1/a/{id}")}),
                        1 => json!({"krishiv.query-id": "q", "krishiv.sink-id": "s",
                                    "krishiv.epoch": id.to_string()}),
                        _ => json!({"krishiv.idempotency-key": "one"}),
                    };
                    (id, parent, days, summary)
                })
                .collect()
        })
    }

    proptest! {
        #[test]
        fn a_plan_never_takes_what_something_needs(
            snaps in history(),
            picks in prop::collection::vec(any::<prop::sample::Index>(), 4),
            keep_days in 1..40_i32,
            keep_last in 1..5_i32,
            travel in prop::option::of(1..40_i64),
        ) {
            let pick = |i: usize| snaps[picks[i].index(snaps.len())].0;
            let refs = json!({
                "main": {"snapshot-id": pick(0), "type": "branch"},
                "dev": {"snapshot-id": pick(1), "type": "branch"},
                "v1": {"snapshot-id": pick(2), "type": "tag"},
            });
            let log: Vec<i64> = snaps.iter().map(|s| s.0).collect();
            let meta = table(&snaps, &log, refs.clone(), json!({}));
            let rules = Rules {
                keep_days,
                keep_last,
                time_travel_ms: travel.map(|days| days * DAY_MS),
                view_reads: false,
            };
            let branches = [pin(BranchBase::At(pick(3)))];
            let (gone, _) = gone(&meta, &rules, &branches);

            let held = streams::pins(&meta);
            let days = i64::from(keep_days).max(travel.unwrap_or(0));
            for id in &gone {
                let age = snaps.iter().find(|s| s.0 == *id).expect("one of them").2;
                prop_assert!(age >= days, "{id} is {age} days old");
                prop_assert!((0..4).all(|i| pick(i) != *id), "{id} is pointed at");
                prop_assert!(!held.contains_key(id), "{id} is a stream's");
            }
            for head in [pick(0), pick(1)] {
                let line = streams::line(&meta, head);
                let newest = usize::try_from(keep_last).expect("small");
                prop_assert!(line.iter().take(newest).all(|id| !gone.contains(id)));
            }

            // The commit passes every hook, moves no ref, and a second run finds nothing.
            let update = Update::RemoveSnapshots { snapshot_ids: gone };
            let after = updates::apply(&meta, &[update], NOW).expect("applies");
            let facts = TableFacts {
                time_travel_ms: Some(days * DAY_MS),
                branches: branches.to_vec(),
                ..TableFacts::default()
            };
            let passed = hooks::run(&HookInput {
                old: &meta,
                new: &after,
                writer: Writer::Maintenance,
                bytes: CommitBytes::default(),
                facts: &facts,
                now_ms: NOW,
            });
            prop_assert!(passed.is_ok(), "{passed:?}");
            prop_assert_eq!(after.as_map().get("refs"), Some(&refs));
            prop_assert_eq!(self::gone(&after, &rules, &branches).0, Vec::<i64>::new());
        }
    }
}

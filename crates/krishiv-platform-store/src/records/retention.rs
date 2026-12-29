// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The hourly retention deletes of the records tables (AU-T8): as the cross-organization role, per holder (each
//! organization for its organization tables, each workspace for its workspace tables), the rows older than the
//! period in effect leave in batches, and each step that removed rows writes a `retention.apply` record into the
//! holder's audit table, with the rows removed per table. Registered in the housekeeping loop as
//! [`RetentionDeletes`] (`records.retention`, hourly).
//!
//! **The period in effect** is read with no holder set (section 10.1's order): the workspace's
//! `retention_settings` row, else its organization's `org_retention_settings` row, else the plan's
//! `records_retention_defaults` row; a setting is clamped to its plan's bound (the open edition has none). A legal
//! hold, a plan with no default for the class, or "by contract" with no setting keeps every row. A setting reads
//! as at most [`MAX_DAYS`]. The same reading
//! as `records_holder_days()`, which the partition functions use (a test compares the two).
//!
//! **What leaves.** On a table with an Iceberg copy every class but `audit` keeps at most 30 days in Postgres (the
//! capped period); a row older than that but inside its uncapped period leaves only when its `position` is at or
//! below its holder's export cursor (`system_exports`, `org_audit_exports` target `iceberg`); with no cursor row the
//! holder has exported nothing. Those held rows are counted per table once a run (a gauge). A row past its uncapped
//! period leaves whatever its position. **Batches** are bounded on the partition column (the role reads the
//! tenancy columns, the partition column and `position` only): the `DELETE_BATCH`-th oldest deletable row's time
//! bounds a step's delete, so ties at that microsecond may add a row or two.
//!
//! One holder per step, each its own fenced transaction, so the holder's settings make the deletes and the record
//! pass the tables' one `tenancy` policy. A holder's work runs in a savepoint: a holder that fails is rolled back,
//! skipped and counted, the run goes on to the next and finishes. The run's place is kept in memory and keyed by
//! the claim's `queue_tasks.epoch` (every claim raises it): a new claim, on this copy or after another copy took
//! the work over, starts a new run at the first holder. A step's results (its place, the counters) are applied only
//! when the loop calls the next step of the same claim, which it does only after committing the step; the last step
//! writes nothing and applies its own.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use super::counters::{RecordsCounters, add, plan_label};
use crate::queue::housekeeping::{BoxFuture, Step, Work};
use sqlx::{Connection, PgConnection};

use crate::{CrossOrgTx, StoreError};

/// Rows one step deletes from one table at most (but ties at the batch's last time).
pub const DELETE_BATCH: i64 = 5_000;

/// The longest period read from a setting (100 years): a stored setting is clamped to it on read, as
/// `records_holder_days()` does, so no tenant's number can put `today - days` out of `date`'s range.
pub const MAX_DAYS: i32 = 36_500;

/// Days Postgres keeps of every class but `audit` on a table with an Iceberg copy (ST11).
pub const POSTGRES_DAYS: i32 = 30;

/// Whose rows a table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// One row per workspace: deleted per `(org_id, workspace_id)`.
    Workspace,
    /// One row per organization: deleted per `org_id`.
    Organization,
}

/// A records table the deletes serve: its row of `records_partitioned_tables`. `install` tables have none here:
/// their partitions hold the installation's rows only, so the partition drop (step 5) removes them by day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionTable {
    /// `tbl`.
    pub name: &'static str,
    /// `class`.
    pub class: &'static str,
    /// `holder`.
    pub holder: Holder,
    /// `partition_column`.
    pub partition_column: &'static str,
    /// `export_cursor` is not `none`: Postgres keeps the capped period.
    pub exported: bool,
}

/// Every `workspace` and `organization` row of `records_partitioned_tables`, each with its own delete below; a
/// test fails when a migration lists a table this does not.
pub const RETENTION_TABLES: &[RetentionTable] = &[
    RetentionTable {
        name: "audit_records",
        class: "audit",
        holder: Holder::Workspace,
        partition_column: "at",
        exported: true,
    },
    RetentionTable {
        name: "query_history",
        class: "history",
        holder: Holder::Workspace,
        partition_column: "ended_at",
        exported: true,
    },
    // A diagnosis has no export: Postgres keeps it for the whole period (OP-1 piece 6).
    RetentionTable {
        name: "query_diagnoses",
        class: "history",
        holder: Holder::Workspace,
        partition_column: "ended_at",
        exported: false,
    },
    // The engine's message of a failed query: no export, and no longer kept than the query's statement text.
    RetentionTable {
        name: "query_errors",
        class: "history",
        holder: Holder::Workspace,
        partition_column: "recorded_at",
        exported: false,
    },
    // No export writes it yet: Postgres keeps it for the whole audit period (AM-T8).
    RetentionTable {
        name: "agent_activity",
        class: "audit",
        holder: Holder::Workspace,
        partition_column: "event_time",
        exported: false,
    },
    RetentionTable {
        name: "lineage_events",
        class: "history",
        holder: Holder::Workspace,
        partition_column: "day",
        exported: true,
    },
    RetentionTable {
        name: "org_audit_records",
        class: "audit",
        holder: Holder::Organization,
        partition_column: "at",
        exported: true,
    },
];

impl RetentionTable {
    /// The days Postgres keeps of a holder whose period in effect is `days` (none: kept).
    #[must_use]
    pub fn capped(&self, days: i32) -> i32 {
        if self.exported && self.class != "audit" {
            days.min(POSTGRES_DAYS)
        } else {
            days
        }
    }
}

/// A holder's key in the run's order: an organization (`workspace` nil, its organization tables) comes before its
/// workspaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct HolderKey {
    org: Uuid,
    workspace: Uuid,
}

/// Where the next step starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resume {
    /// At the first holder: a new run.
    Start,
    /// At this holder again: its last step filled a batch.
    At(HolderKey),
    /// At the holder after this one.
    After(HolderKey),
}

/// What a step did, applied to the run and the counters only when the next step of the same claim shows that the
/// loop committed it (the loop calls the work again only after a `More` step's commit). A new claim drops it.
#[derive(Debug)]
struct Pending {
    resume: Resume,
    /// Rows deleted per class.
    deleted: BTreeMap<&'static str, u64>,
    /// Held rows per table, from the holder's last step.
    held: BTreeMap<&'static str, u64>,
    default_missing: Vec<&'static str>,
    failed: Option<String>,
}

/// The run of one claim.
#[derive(Debug)]
struct RunState {
    /// The claim's `queue_tasks.epoch`: every claim raises it, so another epoch is another run.
    epoch: Option<i64>,
    resume: Resume,
    held: BTreeMap<&'static str, u64>,
    pending: Option<Pending>,
}

impl RunState {
    fn new(epoch: Option<i64>) -> Self {
        Self {
            epoch,
            resume: Resume::Start,
            held: BTreeMap::new(),
            pending: None,
        }
    }
}

/// What one step did to one holder.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HolderStep {
    /// Rows deleted per table.
    pub deleted: BTreeMap<&'static str, u64>,
    /// Rows held per table because their export has not taken them; counted on the holder's last step only (a
    /// step where no table filled its batch), so a run counts each holder's rows once.
    pub held: BTreeMap<&'static str, u64>,
    /// Some table filled its batch: the holder needs another step.
    pub more: bool,
}

/// Every hour, the retention deletes, one holder a step. A holder whose step fails is rolled back to its
/// savepoint, skipped and counted ([`RecordsCounters`]' `holder_failures`, with the last failure's text); the others
/// go on and the run finishes, so the work is due again in one period, not after the loop's retry delay (a holder
/// that fails every run must not make the whole cell's deletes run every minute).
#[derive(Debug)]
pub struct RetentionDeletes {
    batch: i64,
    counters: Arc<RecordsCounters>,
    state: Mutex<RunState>,
}

/// The work's name, also its `queue_tasks` row.
const NAME: &str = "records.retention";

impl RetentionDeletes {
    /// The work, counting into `counters`, with [`DELETE_BATCH`].
    #[must_use]
    pub fn new(counters: Arc<RecordsCounters>) -> Self {
        Self::with_batch(counters, DELETE_BATCH)
    }

    /// The work with another batch size (at least 1), for tests of the batching.
    #[must_use]
    pub fn with_batch(counters: Arc<RecordsCounters>, batch: i64) -> Self {
        Self {
            batch: batch.max(1),
            counters,
            state: Mutex::new(RunState::new(None)),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a new run on a new claim, else applies the last step (committed, since the loop called again);
    /// answers where this step starts.
    fn begin_step(&self, epoch: i64) -> Resume {
        let mut s = self.state();
        if s.epoch != Some(epoch) {
            *s = RunState::new(Some(epoch));
        } else if let Some(p) = s.pending.take() {
            self.apply(&mut s, p);
        }
        s.resume
    }

    fn apply(&self, s: &mut RunState, p: Pending) {
        self.counters.with(|c| {
            for (class, n) in &p.deleted {
                add(&mut c.rows_deleted, class, *n);
            }
            for plan in &p.default_missing {
                add(&mut c.default_missing, plan, 1);
            }
        });
        for (table, n) in &p.held {
            add(&mut s.held, table, *n);
        }
        if let Some(e) = p.failed {
            self.counters.with(|c| {
                c.holder_failures += 1;
                c.last_holder_failure = Some(e);
            });
        }
        s.resume = p.resume;
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let conn: &mut PgConnection = tx;
        let epoch = sqlx::query_scalar!(
            r#"SELECT epoch AS "epoch!" FROM queue_tasks WHERE name = $1"#,
            NAME
        )
        .fetch_one(&mut *conn)
        .await?;
        let resume = self.begin_step(epoch);
        clear_holder(conn).await?;
        let mut pending = Pending {
            resume,
            deleted: BTreeMap::new(),
            held: BTreeMap::new(),
            default_missing: Vec::new(),
            failed: None,
        };
        if resume == Resume::Start {
            pending.default_missing = plans_missing_a_default(conn)
                .await?
                .iter()
                .map(|p| plan_label(p))
                .collect();
        }
        let (key, at) = match resume {
            Resume::Start => (
                HolderKey {
                    org: Uuid::nil(),
                    workspace: Uuid::nil(),
                },
                true,
            ),
            Resume::At(k) => (k, true),
            Resume::After(k) => (k, false),
        };
        let Some((key, periods)) = next_holder(conn, key, at).await? else {
            // The run is over: this step writes nothing but the loop's `finish`, so it is applied now; the gauge
            // takes this run's held rows, every exported table included.
            let mut s = self.state();
            self.apply(&mut s, pending);
            let held = std::mem::take(&mut s.held);
            self.counters.with(|c| {
                // A table without an export holds nothing, so it has no series.
                c.held_unexported = RETENTION_TABLES
                    .iter()
                    .filter(|t| t.exported)
                    .map(|t| (t.name, held.get(t.name).copied().unwrap_or(0)))
                    .collect();
            });
            *s = RunState::new(s.epoch);
            return Ok(Step::Done);
        };
        let mut savepoint = conn.begin().await?;
        match delete_for_holder(&mut savepoint, key, &periods, self.batch).await {
            Ok(done) => {
                savepoint.commit().await?;
                for (table, n) in &done.deleted {
                    if let Some(t) = RETENTION_TABLES.iter().find(|t| t.name == *table) {
                        add(&mut pending.deleted, t.class, *n);
                    }
                }
                pending.held = done.held;
                pending.resume = if done.more {
                    Resume::At(key)
                } else {
                    Resume::After(key)
                };
            }
            Err(e) => {
                savepoint.rollback().await?;
                pending.resume = Resume::After(key);
                pending.failed = Some(format!("holder {} / {}: {e}", key.org, key.workspace));
            }
        }
        self.state().pending = Some(pending);
        Ok(Step::More)
    }
}

impl Work for RetentionDeletes {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}

/// The period in effect per class (`None`: kept) of one holder, as the deletes read it: `workspace` `None` for the
/// organization's own tables. Reads with no holder set; `None` when the holder does not exist.
///
/// # Errors
/// [`StoreError::Database`] when a statement fails.
pub async fn period_in_effect(
    tx: &mut CrossOrgTx,
    org: Uuid,
    workspace: Option<Uuid>,
) -> Result<Option<BTreeMap<String, Option<i32>>>, StoreError> {
    let tx: &mut PgConnection = tx;
    clear_holder(tx).await?;
    let key = HolderKey {
        org,
        workspace: workspace.unwrap_or_else(Uuid::nil),
    };
    Ok(next_holder(tx, key, true)
        .await?
        .filter(|(found, _)| *found == key)
        .map(|(_, periods)| periods))
}

/// No holder: the role reads every organization and writes nothing.
async fn clear_holder(tx: &mut PgConnection) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', '', true) AS org, set_config('krishiv.workspace_id', '', true) AS ws"
    )
    .fetch_one(&mut *tx)
    .await?;
    Ok(())
}

/// The plans of the cell's organizations with no `records_retention_defaults` row for some class; their rows of
/// that class are kept.
async fn plans_missing_a_default(tx: &mut PgConnection) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar!(
        r#"SELECT DISTINCT o.plan AS "plan!" FROM organizations o
           CROSS JOIN (VALUES ('audit'), ('history'), ('usage'), ('samples')) c (class)
           WHERE NOT EXISTS (SELECT 1 FROM records_retention_defaults d WHERE d.plan = o.plan AND d.class = c.class)
           ORDER BY 1"#
    )
    .fetch_all(&mut *tx)
    .await?)
}

/// The holder at or after `key` (after it only, when `at` is false) and its period in effect per class (`None`:
/// kept), read with no holder set.
async fn next_holder(
    tx: &mut PgConnection,
    key: HolderKey,
    at: bool,
) -> Result<Option<(HolderKey, BTreeMap<String, Option<i32>>)>, StoreError> {
    let rows = sqlx::query!(
        r#"WITH holders AS (
               SELECT o.id AS org_id, '00000000-0000-0000-0000-000000000000'::uuid AS workspace_id
               FROM organizations o
               UNION ALL
               SELECT w.org_id, w.id FROM workspaces w
           ), next AS (
               SELECT h.org_id, h.workspace_id FROM holders h
               WHERE (h.org_id, h.workspace_id) > ($1::uuid, $2::uuid)
                  OR ($3 AND (h.org_id, h.workspace_id) = ($1::uuid, $2::uuid))
               ORDER BY h.org_id, h.workspace_id
               LIMIT 1
           )
           SELECT n.org_id AS "org_id!", n.workspace_id AS "workspace_id!", c.class AS "class!",
                  CASE WHEN x.held OR d.plan IS NULL THEN NULL
                       WHEN x.setting IS NULL THEN d.days
                       WHEN d.days IS NULL OR o.plan = 'open' THEN x.setting
                       ELSE least(x.setting, d.days) END AS days
           FROM next n
           JOIN organizations o ON o.id = n.org_id
           CROSS JOIN (VALUES ('audit'), ('history'), ('usage'), ('samples')) c (class)
           LEFT JOIN records_retention_defaults d ON d.plan = o.plan AND d.class = c.class
           LEFT JOIN org_retention_settings os ON os.org_id = n.org_id AND os.class = c.class
           LEFT JOIN retention_settings ws
               ON ws.org_id = n.org_id AND ws.workspace_id = n.workspace_id AND ws.class = c.class
           CROSS JOIN LATERAL (
               SELECT CASE WHEN coalesce(ws.days, os.days) IS NULL THEN NULL
                           ELSE least(coalesce(ws.days, os.days), $4) END AS setting,
                      EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = n.org_id AND h.lifted_at IS NULL) AS held
           ) x"#,
        key.org,
        key.workspace,
        at,
        MAX_DAYS,
    )
    .fetch_all(&mut *tx)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let key = HolderKey {
        org: first.org_id,
        workspace: first.workspace_id,
    };
    Ok(Some((
        key,
        rows.into_iter().map(|r| (r.class, r.days)).collect(),
    )))
}

/// One step of one holder: under its settings, a batch from each of its tables, the `retention.apply` record when
/// rows left, and, on the holder's last step, the held rows of each capped table.
async fn delete_for_holder(
    tx: &mut PgConnection,
    key: HolderKey,
    periods: &BTreeMap<String, Option<i32>>,
    batch: i64,
) -> Result<HolderStep, StoreError> {
    let holder = if key.workspace.is_nil() {
        Holder::Organization
    } else {
        Holder::Workspace
    };
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
        key.org.to_string(),
        if holder == Holder::Workspace {
            key.workspace.to_string()
        } else {
            String::new()
        },
    )
    .fetch_one(&mut *tx)
    .await?;
    // The organization's legal-hold lock, shared, until the step commits: a hold placed now waits for the step, and
    // one committed before is seen by every delete below (each reads the holds in its own statement).
    super::settings::share_holds(tx, &key.org.to_string()).await?;
    let mut step = HolderStep::default();
    let mut capped = Vec::new();
    for table in RETENTION_TABLES.iter().filter(|t| t.holder == holder) {
        let Some(days) = periods.get(table.class).copied().flatten() else {
            continue;
        };
        let cut = Cut {
            capped: table.capped(days),
            uncapped: days,
        };
        let deleted = delete_batch(tx, table.name, key, cut, batch).await?;
        if deleted > 0 {
            step.deleted.insert(table.name, deleted);
        }
        if i64::try_from(deleted).unwrap_or(i64::MAX) >= batch {
            step.more = true;
        }
        if cut.capped < cut.uncapped {
            capped.push((table.name, cut));
        }
    }
    // The holder's last step only: one count per holder per run.
    if !step.more {
        for (table, cut) in capped {
            let held = held_rows(tx, table, key, cut).await?;
            if held > 0 {
                step.held.insert(table, held);
            }
        }
    }
    if !step.deleted.is_empty() {
        record(tx, key, holder, &step.deleted).await?;
    }
    Ok(step)
}

/// The capped and the uncapped period in days.
#[derive(Debug, Clone, Copy)]
struct Cut {
    capped: i32,
    uncapped: i32,
}

/// One batch of `table`'s deletable rows of the holder set in the transaction.
async fn delete_batch(
    tx: &mut PgConnection,
    table: &str,
    key: HolderKey,
    cut: Cut,
    batch: i64,
) -> Result<u64, StoreError> {
    let deleted = match table {
        "audit_records" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $4::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM system_exports x
                           WHERE x.org_id = $1 AND x.workspace_id = $2 AND x.table_name = 'audit_records') AS cursor,
                          NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT r.at FROM audit_records r, cut
                   WHERE cut.free AND r.org_id = $1 AND r.workspace_id = $2 AND r.at < cut.capped
                     AND (r.at < cut.uncapped OR r.position <= cut.cursor)
                   ORDER BY r.at OFFSET $5::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM audit_records r USING cut
                   WHERE cut.free AND r.org_id = $1 AND r.workspace_id = $2 AND r.at < cut.capped
                     AND (r.at < cut.uncapped OR r.position <= cut.cursor)
                     AND r.at <= coalesce((SELECT b.at FROM bound b), 'infinity')
                   RETURNING 1
               )
               SELECT count(*) AS "deleted!" FROM gone"#,
            key.org,
            key.workspace,
            cut.capped,
            cut.uncapped,
            batch,
        )
        .fetch_one(&mut *tx)
        .await?,
        "query_history" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $4::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM system_exports x
                           WHERE x.org_id = $1 AND x.workspace_id = $2 AND x.table_name = 'query_history') AS cursor,
                          NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT q.ended_at FROM query_history q, cut
                   WHERE cut.free AND q.org_id = $1 AND q.workspace_id = $2 AND q.ended_at < cut.capped
                     AND (q.ended_at < cut.uncapped OR q.position <= cut.cursor)
                   ORDER BY q.ended_at OFFSET $5::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM query_history q USING cut
                   WHERE cut.free AND q.org_id = $1 AND q.workspace_id = $2 AND q.ended_at < cut.capped
                     AND (q.ended_at < cut.uncapped OR q.position <= cut.cursor)
                     AND q.ended_at <= coalesce((SELECT b.ended_at FROM bound b), 'infinity')
                   RETURNING 1
               )
               SELECT count(*) AS "deleted!" FROM gone"#,
            key.org,
            key.workspace,
            cut.capped,
            cut.uncapped,
            batch,
        )
        .fetch_one(&mut *tx)
        .await?,
        // Every row of a day has the same `day`, so the batch ends at a row's number, not at a time.
        "lineage_events" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $4::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM system_exports x
                           WHERE x.org_id = $1 AND x.workspace_id = $2 AND x.table_name = 'lineage_events') AS cursor,
                          NOT EXISTS (SELECT 1 FROM legal_holds h
                                      WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT e.day, e.insert_order FROM lineage_events e, cut
                   WHERE cut.free AND e.org_id = $1 AND e.workspace_id = $2 AND e.day < cut.capped
                     AND (e.day < cut.uncapped OR e.position <= cut.cursor)
                   ORDER BY e.day, e.insert_order OFFSET $5::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM lineage_events e USING cut
                   WHERE cut.free AND e.org_id = $1 AND e.workspace_id = $2 AND e.day < cut.capped
                     AND (e.day < cut.uncapped OR e.position <= cut.cursor)
                     AND (NOT EXISTS (SELECT 1 FROM bound)
                          OR (e.day, e.insert_order) <= (SELECT b.day, b.insert_order FROM bound b))
                   RETURNING 1
               )
               SELECT count(*) AS "deleted!" FROM gone"#,
            key.org,
            key.workspace,
            cut.capped,
            cut.uncapped,
            batch,
        )
        .fetch_one(&mut *tx)
        .await?,
        // No export, so no cursor: the period alone.
        "agent_activity" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT a.event_time FROM agent_activity a, cut
                   WHERE cut.free AND a.org_id = $1 AND a.workspace_id = $2 AND a.event_time < cut.uncapped
                   ORDER BY a.event_time OFFSET $4::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM agent_activity a USING cut
                   WHERE cut.free AND a.org_id = $1 AND a.workspace_id = $2 AND a.event_time < cut.uncapped
                     AND a.event_time <= coalesce((SELECT b.event_time FROM bound b), 'infinity')
                   RETURNING 1
               )
               SELECT count(*) AS "deleted!" FROM gone"#,
            key.org,
            key.workspace,
            cut.uncapped,
            batch,
        )
        .fetch_one(&mut *tx)
        .await?,
        "query_diagnoses" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT d.ended_at FROM query_diagnoses d, cut
                   WHERE cut.free AND d.org_id = $1 AND d.workspace_id = $2 AND d.ended_at < cut.uncapped
                   ORDER BY d.ended_at OFFSET $4::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM query_diagnoses d USING cut
                   WHERE cut.free AND d.org_id = $1 AND d.workspace_id = $2 AND d.ended_at < cut.uncapped
                     AND d.ended_at <= coalesce((SELECT b.ended_at FROM bound b), 'infinity')
                   RETURNING 1
               )
               SELECT count(*) AS "deleted!" FROM gone"#,
            key.org,
            key.workspace,
            cut.uncapped,
            batch,
        )
        .fetch_one(&mut *tx)
        .await?,
        "query_errors" => sqlx::query_scalar(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT d.recorded_at FROM query_errors d, cut
                   WHERE cut.free AND d.org_id = $1 AND d.workspace_id = $2 AND d.recorded_at < cut.uncapped
                   ORDER BY d.recorded_at OFFSET $4::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM query_errors d USING cut
                   WHERE cut.free AND d.org_id = $1 AND d.workspace_id = $2 AND d.recorded_at < cut.uncapped
                     AND d.recorded_at <= coalesce((SELECT b.recorded_at FROM bound b), 'infinity')
                   RETURNING 1
               )
               SELECT count(*) AS deleted FROM gone"#,
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(cut.uncapped)
        .bind(batch)
        .fetch_one(&mut *tx)
        .await?,
        "org_audit_records" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $2::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM org_audit_exports x
                           WHERE x.org_id = $1 AND x.target = 'iceberg') AS cursor,
                          NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = $1 AND h.lifted_at IS NULL) AS free
               ), bound AS (
                   SELECT r.at FROM org_audit_records r, cut
                   WHERE cut.free AND r.org_id = $1 AND r.at < cut.capped
                     AND (r.at < cut.uncapped OR r.position <= cut.cursor)
                   ORDER BY r.at OFFSET $4::bigint - 1 LIMIT 1
               ), gone AS (
                   DELETE FROM org_audit_records r USING cut
                   WHERE cut.free AND r.org_id = $1 AND r.at < cut.capped
                     AND (r.at < cut.uncapped OR r.position <= cut.cursor)
                     AND r.at <= coalesce((SELECT b.at FROM bound b), 'infinity')
                   RETURNING 1
               )
               SELECT count(*) AS "deleted!" FROM gone"#,
            key.org,
            cut.capped,
            cut.uncapped,
            batch,
        )
        .fetch_one(&mut *tx)
        .await?,
        other => {
            return Err(StoreError::Schema(format!(
                "records.retention: no delete for table `{other}`"
            )));
        }
    };
    Ok(u64::try_from(deleted).unwrap_or(0))
}

/// `table`'s rows of the holder past the capped period but inside the uncapped one that the export has not taken
/// (no position, no cursor, or past it).
async fn held_rows(
    tx: &mut PgConnection,
    table: &str,
    key: HolderKey,
    cut: Cut,
) -> Result<u64, StoreError> {
    let held = match table {
        "audit_records" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $4::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM system_exports x
                           WHERE x.org_id = $1 AND x.workspace_id = $2 AND x.table_name = 'audit_records') AS cursor
               )
               SELECT count(*) AS "held!" FROM audit_records r, cut
               WHERE r.org_id = $1 AND r.workspace_id = $2 AND r.at < cut.capped AND r.at >= cut.uncapped
                 AND NOT coalesce(r.position <= cut.cursor, false)"#,
            key.org,
            key.workspace,
            cut.capped,
            cut.uncapped,
        )
        .fetch_one(&mut *tx)
        .await?,
        "lineage_events" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $4::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM system_exports x
                           WHERE x.org_id = $1 AND x.workspace_id = $2 AND x.table_name = 'lineage_events') AS cursor
               )
               SELECT count(*) AS "held!" FROM lineage_events e, cut
               WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.day < cut.capped
                 AND e.day >= cut.uncapped AND NOT coalesce(e.position <= cut.cursor, false)"#,
            key.org,
            key.workspace,
            cut.capped,
            cut.uncapped,
        )
        .fetch_one(&mut *tx)
        .await?,
        "query_history" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $4::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM system_exports x
                           WHERE x.org_id = $1 AND x.workspace_id = $2 AND x.table_name = 'query_history') AS cursor
               )
               SELECT count(*) AS "held!" FROM query_history q, cut
               WHERE q.org_id = $1 AND q.workspace_id = $2 AND q.ended_at < cut.capped AND q.ended_at >= cut.uncapped
                 AND NOT coalesce(q.position <= cut.cursor, false)"#,
            key.org,
            key.workspace,
            cut.capped,
            cut.uncapped,
        )
        .fetch_one(&mut *tx)
        .await?,
        "org_audit_records" => sqlx::query_scalar!(
            r#"WITH cut AS (
                   SELECT ((now() AT TIME ZONE 'UTC')::date - $2::integer)::timestamp AT TIME ZONE 'UTC' AS capped,
                          ((now() AT TIME ZONE 'UTC')::date - $3::integer)::timestamp AT TIME ZONE 'UTC' AS uncapped,
                          (SELECT x.position FROM org_audit_exports x
                           WHERE x.org_id = $1 AND x.target = 'iceberg') AS cursor
               )
               SELECT count(*) AS "held!" FROM org_audit_records r, cut
               WHERE r.org_id = $1 AND r.at < cut.capped AND r.at >= cut.uncapped
                 AND NOT coalesce(r.position <= cut.cursor, false)"#,
            key.org,
            cut.capped,
            cut.uncapped,
        )
        .fetch_one(&mut *tx)
        .await?,
        other => {
            return Err(StoreError::Schema(format!(
                "records.retention: no held count for table `{other}`"
            )));
        }
    };
    Ok(u64::try_from(held).unwrap_or(0))
}

/// The step's `retention.apply` record (step 4): a workspace's into its `audit_records`, an organization's into
/// its `org_audit_records`; `details.rows` is the rows removed per table.
async fn record(
    tx: &mut PgConnection,
    key: HolderKey,
    holder: Holder,
    deleted: &BTreeMap<&'static str, u64>,
) -> Result<(), StoreError> {
    let tables: Vec<String> = deleted.keys().map(|t| (*t).to_owned()).collect();
    let rows: Vec<i64> = deleted
        .values()
        .map(|n| i64::try_from(*n).unwrap_or(i64::MAX))
        .collect();
    match holder {
        Holder::Workspace => {
            sqlx::query!(
                "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome, details) \
                 SELECT $1, $2, clock_timestamp(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed', \
                        jsonb_build_object('rows', jsonb_object_agg(u.tbl, u.n)) \
                 FROM unnest($3::text[], $4::bigint[]) u (tbl, n)",
                key.org,
                key.workspace,
                &tables,
                &rows,
            )
            .execute(&mut *tx)
            .await?;
        }
        Holder::Organization => {
            sqlx::query!(
                "INSERT INTO org_audit_records (org_id, at, id, source, action, outcome, details) \
                 SELECT $1, clock_timestamp(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed', \
                        jsonb_build_object('rows', jsonb_object_agg(u.tbl, u.n)) \
                 FROM unnest($2::text[], $3::bigint[]) u (tbl, n)",
                key.org,
                &tables,
                &rows,
            )
            .execute(&mut *tx)
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_keeps_30_days_of_every_exported_class_but_audit() {
        let history = RETENTION_TABLES[1];
        assert_eq!(history.capped(365), 30);
        assert_eq!(history.capped(7), 7);
        assert_eq!(RETENTION_TABLES[0].capped(365), 365);
        let unexported = RetentionTable {
            exported: false,
            ..history
        };
        assert_eq!(unexported.capped(365), 365);
    }

    #[test]
    fn an_organization_comes_before_its_workspaces() {
        let org = Uuid::from_u128(5);
        let a = HolderKey {
            org,
            workspace: Uuid::nil(),
        };
        let b = HolderKey {
            org,
            workspace: Uuid::from_u128(1),
        };
        assert!(a < b);
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The freshness and volume rules of tables: *Late*, *Volume drop* and *Small load*.
//!
//! A commit adds itself to the table's open load in its own transaction ([`apply`]). A load that ended is judged by the
//! next commit or by the pass ([`QualityPass`]), whichever comes first, and only the pass finds a table late. What they
//! find is a row of `alert_events` with the table as its subject. Everything is worked out from snapshot summaries;
//! nothing reads a data file, and a summary that cannot be read makes a count unknown, never a commit fail.
//!
//! **Locks, in this order:** the table's `table_quality_state` row, its `table_loads`, its `alert_events`. The commit,
//! the pass, a mute and the triggers on `objects` (a table that goes into the trash or is deleted) all take them so.
//! Each checks the row again once it has it: a table that was muted or trashed meanwhile has no time in it.

mod pass;
pub mod rules;

use jiff::Timestamp;
use krishiv_platform_store::TenantTx;
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

pub use self::pass::{QualityPass, quality_work};
use self::rules::{
    KEPT, Load, Verdict, WARM_UP, is_data, late_after, live_count, median_interval, small_load,
    v2_deletes, volume_drop, window,
};
use crate::iceberg::commit::stats::{CommitStats, Moved};

/// Where a table is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Key {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The table.
    pub table: Uuid,
}

/// The kind of a finding on a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finding {
    /// No data commit for three times as long as usual.
    Late,
    /// A load left under half of the rows.
    VolumeDrop,
    /// A load appended under a tenth of the usual.
    SmallLoad,
}

impl Finding {
    /// The three.
    pub const ALL: [Self; 3] = [Self::Late, Self::VolumeDrop, Self::SmallLoad];

    /// Its `alert_events.kind`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Late => "table_late",
            Self::VolumeDrop => "table_volume_drop",
            Self::SmallLoad => "table_small_load",
        }
    }

    /// Its `alert_events.rule_name`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Late => "Late",
            Self::VolumeDrop => "Volume drop",
            Self::SmallLoad => "Small load",
        }
    }
}

/// The state row of a table, under its lock.
#[derive(Debug)]
struct State {
    muted: bool,
    base_count: Option<i64>,
    v2_deletes: bool,
    late_after_at: Option<i64>,
    load_closes_at: Option<i64>,
    /// The time of the transaction.
    now: i64,
}

impl State {
    /// Reads and locks it.
    async fn locked(tx: &mut TenantTx, key: Key) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query(
            "SELECT muted_at IS NOT NULL AS muted, base_count, v2_deletes, \
                    (extract(epoch FROM late_after_at) * 1000000)::bigint AS late_after_at, \
                    (extract(epoch FROM load_closes_at) * 1000000)::bigint AS load_closes_at, \
                    (extract(epoch FROM now()) * 1000000)::bigint AS now \
             FROM table_quality_state WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 FOR UPDATE",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.table)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| {
            Ok(Self {
                muted: row.try_get("muted")?,
                base_count: row.try_get("base_count")?,
                v2_deletes: row.try_get("v2_deletes")?,
                late_after_at: row.try_get("late_after_at")?,
                load_closes_at: row.try_get("load_closes_at")?,
                now: row.try_get("now")?,
            })
        })
        .transpose()
    }

    async fn write(&self, tx: &mut TenantTx, key: Key) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE table_quality_state SET base_count = $4, v2_deletes = $5, \
                    late_after_at = 'epoch'::timestamptz + $6 * interval '1 microsecond', \
                    load_closes_at = 'epoch'::timestamptz + $7 * interval '1 microsecond' \
             WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.table)
        .bind(self.base_count)
        .bind(self.v2_deletes)
        .bind(self.late_after_at)
        .bind(self.load_closes_at)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Sets when the pass must look again, from the table's loads: never while muted or without enough loads.
    fn arm(&mut self, loads: &Loads) {
        self.late_after_at = None;
        self.load_closes_at = None;
        let all = loads.all();
        let (Some(last), Some(interval)) = (all.last(), median_interval(&all)) else {
            return;
        };
        if self.muted || all.len() <= WARM_UP {
            return;
        }
        self.late_after_at = Some(last.last.saturating_add(late_after(interval)));
        self.load_closes_at = loads
            .open
            .as_ref()
            .map(|open| open.closes_at(window(Some(interval))));
    }
}

/// The loads of a table.
#[derive(Debug, Default)]
struct Loads {
    /// The closed ones, oldest first.
    closed: Vec<Load>,
    open: Option<Load>,
}

impl Loads {
    async fn read(tx: &mut TenantTx, key: Key) -> Result<Self, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT (extract(epoch FROM first_at) * 1000000)::bigint AS first, \
                    (extract(epoch FROM last_at) * 1000000)::bigint AS last, \
                    closed, commits, end_count, appended, appends_known, added_rows, operations \
             FROM table_loads WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 ORDER BY first_at",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.table)
        .fetch_all(&mut **tx)
        .await?;
        let mut loads = Self::default();
        for row in rows {
            let load = Load {
                first: row.try_get("first")?,
                last: row.try_get("last")?,
                commits: row.try_get("commits")?,
                end_count: row.try_get("end_count")?,
                appended: row.try_get("appended")?,
                appends_known: row.try_get("appends_known")?,
                added_rows: row.try_get("added_rows")?,
                operations: row.try_get("operations")?,
            };
            if row.try_get("closed")? {
                loads.closed.push(load);
            } else {
                loads.open = Some(load);
            }
        }
        Ok(loads)
    }

    fn all(&self) -> Vec<Load> {
        self.closed.iter().chain(&self.open).cloned().collect()
    }

    /// Ends the open load at `at`: judges it, makes its row count the next one's baseline, and drops the loads that are
    /// too old to be kept.
    async fn close(
        &mut self,
        tx: &mut TenantTx,
        key: Key,
        state: &mut State,
        at: i64,
    ) -> Result<(), sqlx::Error> {
        let Some(load) = self.open.take() else {
            return Ok(());
        };
        write_load(tx, key, &load, true).await?;
        if !state.muted {
            match volume_drop(&self.closed, state.base_count, &load) {
                Verdict::Nothing => {}
                Verdict::Fine => resolve(tx, key, &[Finding::VolumeDrop], at).await?,
                Verdict::Fires(drop) => {
                    let figures = json!({
                        "operations": load.operations,
                        "rows_before": drop.before,
                        "rows_after": drop.after,
                    });
                    fire(tx, key, Finding::VolumeDrop, at, &figures).await?;
                }
            }
            match small_load(&self.closed, &load) {
                Verdict::Nothing => {}
                Verdict::Fine => resolve(tx, key, &[Finding::SmallLoad], at).await?,
                Verdict::Fires(small) => {
                    let figures = json!({
                        "appended_rows": small.appended,
                        "median_appended_rows": small.median,
                    });
                    fire(tx, key, Finding::SmallLoad, at, &figures).await?;
                }
            }
        }
        state.base_count = load.end_count;
        self.closed.push(load);
        let extra = self.closed.len().saturating_sub(KEPT);
        if extra > 0 {
            self.closed.drain(..extra);
            let oldest = self.closed.first().map(|load| load.first);
            sqlx::query(
                "DELETE FROM table_loads WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 \
                 AND closed AND first_at < 'epoch'::timestamptz + $4 * interval '1 microsecond'",
            )
            .bind(key.org)
            .bind(key.workspace)
            .bind(key.table)
            .bind(oldest)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
}

/// Writes a load, new or changed.
async fn write_load(
    tx: &mut TenantTx,
    key: Key,
    load: &Load,
    closed: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO table_loads (org_id, workspace_id, table_id, first_at, last_at, closed, commits, end_count, \
                                  appended, appends_known, added_rows, operations) \
         VALUES ($1, $2, $3, 'epoch'::timestamptz + $4 * interval '1 microsecond', \
                 'epoch'::timestamptz + $5 * interval '1 microsecond', $6, $7, $8, $9, $10, $11, $12) \
         ON CONFLICT (org_id, workspace_id, table_id, first_at) DO UPDATE SET last_at = EXCLUDED.last_at, \
         closed = EXCLUDED.closed, commits = EXCLUDED.commits, end_count = EXCLUDED.end_count, \
         appended = EXCLUDED.appended, appends_known = EXCLUDED.appends_known, added_rows = EXCLUDED.added_rows, \
         operations = EXCLUDED.operations",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.table)
    .bind(load.first)
    .bind(load.last)
    .bind(closed)
    .bind(load.commits)
    .bind(load.end_count)
    .bind(load.appended)
    .bind(load.appends_known)
    .bind(load.added_rows)
    .bind(&load.operations)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Opens an event, unless the table has an open one of this kind.
async fn fire(
    tx: &mut TenantTx,
    key: Key,
    finding: Finding,
    at: i64,
    figures: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, subject_id, \
                                   figures) \
         VALUES ($1, $2, $3::uuid::text, $4, $5, 'epoch'::timestamptz + $6 * interval '1 microsecond', 'table', \
                 $3::uuid::text, $7) ON CONFLICT DO NOTHING",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.table)
    .bind(finding.name())
    .bind(finding.word())
    .bind(at)
    .bind(figures)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Closes the table's open events of these kinds.
async fn resolve(
    tx: &mut TenantTx,
    key: Key,
    findings: &[Finding],
    at: i64,
) -> Result<(), sqlx::Error> {
    let kinds: Vec<&str> = findings.iter().map(|f| f.word()).collect();
    sqlx::query(
        "UPDATE alert_events \
         SET resolved_at = greatest(fired_at, 'epoch'::timestamptz + $5 * interval '1 microsecond') \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3::uuid::text AND subject_kind = 'table' \
         AND kind = ANY($4) AND resolved_at IS NULL",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.table)
    .bind(kinds)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Adds a commit that changed the head of `main` to the table's loads, in the commit's transaction. `at` is the
/// commit's time, `None` for the transaction's own.
///
/// # Errors
/// The database's; then the commit must not go through either.
pub async fn apply(
    tx: &mut TenantTx,
    key: Key,
    stats: &CommitStats,
    at: Option<Timestamp>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO table_quality_state (org_id, workspace_id, table_id) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.table)
    .execute(&mut **tx)
    .await?;
    let mut state = State::locked(tx, key)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    state.v2_deletes = v2_deletes(state.v2_deletes, stats);
    let count = live_count(stats, state.v2_deletes);
    if stats.moved == Some(Moved::Rollback) {
        let mut loads = Loads::read(tx, key).await?;
        if let Some(open) = &mut loads.open {
            open.undo(count);
            write_load(tx, key, open, false).await?;
        }
        state.base_count = count;
    } else if is_data(stats) {
        let mut loads = Loads::read(tx, key).await?;
        // A transaction that began first can commit second.
        let newest = loads.open.as_ref().or(loads.closed.last());
        let at = at
            .map_or(state.now, Timestamp::as_microsecond)
            .max(newest.map_or(i64::MIN, |load| load.last));
        let window = window(median_interval(&loads.all()));
        if loads
            .open
            .as_ref()
            .is_some_and(|open| at >= open.closes_at(window))
        {
            loads.close(tx, key, &mut state, at).await?;
        }
        // A load's first commit is its key. The pass can have closed a load that this commit would share it with.
        let at = match (&loads.open, loads.closed.last()) {
            (None, Some(closed)) => at.max(closed.first.saturating_add(1)),
            _ => at,
        };
        let load = loads.open.get_or_insert_with(|| Load::at(at));
        load.add(stats, at, count);
        write_load(tx, key, load, false).await?;
        resolve(tx, key, &[Finding::Late], at).await?;
        state.arm(&loads);
    }
    state.write(tx, key).await
}

/// Closes the table's open events and clears its times. The caller has just muted it, and holds its state row.
///
/// # Errors
/// The database's.
pub(crate) async fn quiet(tx: &mut TenantTx, key: Key) -> Result<(), sqlx::Error> {
    let now: i64 = sqlx::query_scalar(
        "UPDATE table_quality_state SET late_after_at = NULL, load_closes_at = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 \
         RETURNING (extract(epoch FROM now()) * 1000000)::bigint",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.table)
    .fetch_one(&mut **tx)
    .await?;
    resolve(tx, key, &Finding::ALL, now).await
}

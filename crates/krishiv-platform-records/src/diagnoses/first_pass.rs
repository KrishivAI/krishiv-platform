// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The first pass of each workspace (OP-1 piece 6, slice 3): it queues the failures written before
//! `query_diagnoses_due` existed, and those an old copy of `platformd` writes during an upgrade (its `record_ends` has
//! no due row).
//!
//! The pass walks the history twice, newest first, with a mark for each walk (`ended_at` and `insert_order` of the last
//! row looked at) in `query_diagnoses_first_pass`. The task makes the row with its first step; `began_at` is the
//! database's clock.
//! - The first walk goes from the newest history row at its start down to the oldest. It is done when its mark is at
//!   or below the start of the oldest day `query_history` has a partition for (read from the catalog at each step),
//!   so an empty or short history ends after a step or two.
//! - The second walk starts no sooner than [`SECOND_WALK_AFTER_MICROS`] (one hour) after `began_at`, from the newest row at that moment
//!   down to one hour before `began_at`: an end the old copy committed after the first walk began, late too. Once its
//!   hour has come it goes before the rest of the first walk: it is short, the first may take hours.
//! - `done_at` is set when both walks are done. Deleting the row runs the pass again; it queues only what has neither
//!   a diagnosis of exactly that row nor a due row.
//!
//! A step queues, due now, each failed or cancelled row with neither, and ends at [`QUEUED`] rows queued or
//! [`LOOKED`] rows looked at, whichever is first; its mark moves to where it stopped in the same transaction. The read
//! goes by `query_history_newest` (no `state` in it, hence the second bound) and has a lower bound [`WINDOW_DAYS`]
//! below the mark, so it does not open every older partition; when the window has nothing more the mark moves to the
//! bound. The row is locked for the step (`FOR UPDATE`), so two workers take turns and the second sees the moved mark.

use krishiv_platform_store::{CrossOrgTx, StoreError, TenantTx};
use uuid::Uuid;

use super::Diagnoses;

/// Workspaces one step of the loop visits for their first pass at most.
pub(super) const WORKSPACES: i64 = 100;

/// Rows one first-pass step queues at most.
pub(super) const QUEUED: usize = 500;

/// History rows one first-pass step looks at most.
pub(super) const LOOKED: i64 = 10_000;

/// Days below the mark one step reads at most.
pub(super) const WINDOW_DAYS: i64 = 31;

/// How long after `began_at` the second walk starts, and how far below `began_at` it ends: one hour.
pub(super) const SECOND_WALK_AFTER_MICROS: i64 = 3_600_000_000;

const DAY_MICROS: i64 = 86_400_000_000;

/// The active workspaces whose pass is not done (no row, or a row without `done_at`), after `after` in key order.
/// The cross-organization role reads `org_id`, `workspace_id` and `done_at` of the pass table only.
pub(super) async fn workspaces(
    tx: &mut CrossOrgTx,
    after: Option<(Uuid, Uuid)>,
) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    let (after_org, after_ws) = after.unzip();
    Ok(sqlx::query_as(
        "SELECT w.org_id, w.id FROM workspaces w \
         WHERE w.state = 'active' AND w.deleted_at IS NULL \
         AND ($1::uuid IS NULL OR (w.org_id, w.id) > ($1::uuid, $2::uuid)) \
         AND NOT EXISTS (SELECT 1 FROM query_diagnoses_first_pass p \
           WHERE p.org_id = w.org_id AND p.workspace_id = w.id AND p.done_at IS NOT NULL) \
         ORDER BY w.org_id, w.id LIMIT $3",
    )
    .bind(after_org)
    .bind(after_ws)
    .bind(WORKSPACES)
    .fetch_all(&mut **tx)
    .await?)
}

/// The pass row, times in microseconds since the epoch.
#[derive(Debug, sqlx::FromRow)]
struct PassRow {
    began_us: i64,
    now_us: i64,
    first_us: Option<i64>,
    first_order: Option<i64>,
    first_done: bool,
    second_us: Option<i64>,
    second_order: Option<i64>,
    second_done: bool,
}

/// One history row a step looked at, and whether it needs queueing.
#[derive(Debug, sqlx::FromRow)]
struct Looked {
    compute_id: String,
    session_id: String,
    query_id: String,
    ended_us: i64,
    insert_order: i64,
    needs: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Walk {
    First,
    Second,
}

impl Diagnoses {
    /// One step of `(org_id, workspace_id)`'s pass in its workspace transaction.
    pub(super) async fn first_pass_step(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
    ) -> Result<(), StoreError> {
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        sqlx::query(
            "INSERT INTO query_diagnoses_first_pass (org_id, workspace_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(org_id)
        .bind(workspace_id)
        .execute(&mut *tx)
        .await?;
        let pass: PassRow = sqlx::query_as(
            "SELECT (extract(epoch FROM began_at) * 1000000)::bigint AS began_us, \
             (extract(epoch FROM now()) * 1000000)::bigint AS now_us, \
             (extract(epoch FROM first_ended_at) * 1000000)::bigint AS first_us, first_order, \
             first_done_at IS NOT NULL AS first_done, \
             (extract(epoch FROM second_ended_at) * 1000000)::bigint AS second_us, second_order, \
             second_done_at IS NOT NULL AS second_done \
             FROM query_diagnoses_first_pass WHERE org_id = $1 AND workspace_id = $2 FOR UPDATE",
        )
        .bind(org_id)
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        let hour_come = pass.now_us >= pass.began_us.saturating_add(SECOND_WALK_AFTER_MICROS);
        let walk = if !pass.second_done && hour_come {
            Walk::Second
        } else if !pass.first_done {
            Walk::First
        } else {
            // The first walk is done and the second waits for its hour, or both are done (`done_at` is set in the
            // step that ends the later one; this sets it for a row written otherwise).
            if pass.second_done {
                mark_done(&mut tx, (org_id, workspace_id)).await?;
            }
            return tx.commit().await;
        };
        let (mark_us, mark_order) = match walk {
            Walk::First => (pass.first_us, pass.first_order),
            Walk::Second => (pass.second_us, pass.second_order),
        };
        // Both null or both set (the table's checks).
        let mark = mark_us.zip(mark_order);
        let floor = match walk {
            Walk::First => None,
            Walk::Second => Some(pass.began_us.saturating_sub(SECOND_WALK_AFTER_MICROS)),
        };
        let top = mark.map_or(pass.now_us, |(us, _)| us);
        let window = top.saturating_sub(WINDOW_DAYS.saturating_mul(DAY_MICROS));
        let lower = floor.map_or(window, |f| window.max(f));
        let looked = look(&mut tx, (org_id, workspace_id), lower, mark).await?;

        let mut queue: Vec<&Looked> = Vec::new();
        let mut stop = None;
        for row in &looked {
            if row.needs {
                queue.push(row);
            }
            stop = Some((row.ended_us, row.insert_order));
            if queue.len() >= QUEUED {
                break;
            }
        }
        let read_all = i64::try_from(looked.len()).unwrap_or(i64::MAX) < LOOKED;
        // The window had nothing more: the mark moves to its bound (`i64::MIN` keeps a row at the bound itself,
        // already looked at, out of the next read).
        let new_mark = match stop {
            Some(at) if !read_all || queue.len() >= QUEUED => at,
            _ => (lower, i64::MIN),
        };
        queue_rows(&mut tx, (org_id, workspace_id), &queue).await?;

        let done = match walk {
            Walk::First => match oldest_partition_start(&mut tx).await? {
                Some(start) => new_mark.0 <= start,
                None => true,
            },
            Walk::Second => floor.is_some_and(|f| new_mark.0 <= f),
        };
        let other_done = match walk {
            Walk::First => pass.second_done,
            Walk::Second => pass.first_done,
        };
        // Two fixed statements, one per walk: the column names are not bound values.
        let sql = if walk == Walk::First {
            "UPDATE query_diagnoses_first_pass SET \
             first_ended_at = timestamptz 'epoch' + $3 * interval '1 microsecond', first_order = $4, \
             first_done_at = CASE WHEN $5 THEN now() END, done_at = CASE WHEN $5 AND $6 THEN now() END \
             WHERE org_id = $1 AND workspace_id = $2"
        } else {
            "UPDATE query_diagnoses_first_pass SET \
             second_ended_at = timestamptz 'epoch' + $3 * interval '1 microsecond', second_order = $4, \
             second_done_at = CASE WHEN $5 THEN now() END, done_at = CASE WHEN $5 AND $6 THEN now() END \
             WHERE org_id = $1 AND workspace_id = $2"
        };
        sqlx::query(sql)
            .bind(org_id)
            .bind(workspace_id)
            .bind(new_mark.0)
            .bind(new_mark.1)
            .bind(done)
            .bind(other_done)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
}

/// Up to [`LOOKED`] history rows from below `mark` (all, without one) down to `lower`, newest first, each with whether
/// it is failed or cancelled and has neither a diagnosis of exactly that row nor a due row of its query.
async fn look(
    tx: &mut TenantTx,
    (org_id, workspace_id): (Uuid, Uuid),
    lower: i64,
    mark: Option<(i64, i64)>,
) -> Result<Vec<Looked>, StoreError> {
    let (mark_us, mark_order) = mark.unzip();
    Ok(sqlx::query_as(
        "SELECT h.compute_id, h.session_id, h.query_id, \
         (extract(epoch FROM h.ended_at) * 1000000)::bigint AS ended_us, h.insert_order, \
         (h.state IN ('failed', 'cancelled') \
          AND NOT EXISTS (SELECT 1 FROM query_diagnoses d WHERE d.org_id = h.org_id \
            AND d.workspace_id = h.workspace_id AND d.compute_id = h.compute_id AND d.session_id = h.session_id \
            AND d.query_id = h.query_id AND d.ended_at = h.ended_at AND d.history_order = h.insert_order) \
          AND NOT EXISTS (SELECT 1 FROM query_diagnoses_due q WHERE q.org_id = h.org_id \
            AND q.workspace_id = h.workspace_id AND q.compute_id = h.compute_id AND q.session_id = h.session_id \
            AND q.query_id = h.query_id)) AS needs \
         FROM query_history h \
         WHERE h.org_id = $1 AND h.workspace_id = $2 \
         AND h.ended_at >= timestamptz 'epoch' + $3 * interval '1 microsecond' \
         AND ($4::bigint IS NULL \
              OR (h.ended_at, h.insert_order) < (timestamptz 'epoch' + $4 * interval '1 microsecond', $5::bigint)) \
         ORDER BY h.ended_at DESC, h.insert_order DESC LIMIT $6",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(lower)
    .bind(mark_us)
    .bind(mark_order)
    .bind(LOOKED)
    .fetch_all(&mut **tx)
    .await?)
}

/// Queues `rows`, due now.
async fn queue_rows(
    tx: &mut TenantTx,
    (org_id, workspace_id): (Uuid, Uuid),
    rows: &[&Looked],
) -> Result<(), StoreError> {
    if rows.is_empty() {
        return Ok(());
    }
    let computes: Vec<&str> = rows.iter().map(|r| r.compute_id.as_str()).collect();
    let sessions: Vec<&str> = rows.iter().map(|r| r.session_id.as_str()).collect();
    let queries: Vec<&str> = rows.iter().map(|r| r.query_id.as_str()).collect();
    let ends: Vec<i64> = rows.iter().map(|r| r.ended_us).collect();
    sqlx::query(
        "INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at) \
         SELECT $1, $2, t.c, t.s, t.q, timestamptz 'epoch' + t.e * interval '1 microsecond', now() \
         FROM unnest($3::text[], $4::text[], $5::text[], $6::bigint[]) AS t(c, s, q, e)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(computes)
    .bind(sessions)
    .bind(queries)
    .bind(ends)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The start of the oldest day `query_history` has a partition for, from the catalog; `None` without one.
async fn oldest_partition_start(tx: &mut TenantTx) -> Result<Option<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        r"SELECT (extract(epoch FROM min((substring(pg_get_expr(c.relpartbound, c.oid)
                   FROM $re$FROM \('([^']+)'\)$re$))::timestamptz)) * 1000000)::bigint
          FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
          WHERE i.inhparent = 'public.query_history'::regclass",
    )
    .fetch_one(&mut **tx)
    .await?)
}

/// Sets `done_at` of a pass whose two walks are done.
async fn mark_done(
    tx: &mut TenantTx,
    (org_id, workspace_id): (Uuid, Uuid),
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE query_diagnoses_first_pass SET done_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND done_at IS NULL",
    )
    .bind(org_id)
    .bind(workspace_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

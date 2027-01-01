// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The export's rows: a workspace's setting, the turn that holds it, and where it stands in `lineage_events`.
//!
//! Every update of a turn names its claim, so a turn whose setting was changed (or whose claim another copy took)
//! writes nothing more and stops.

use std::time::Duration;

use krishiv_platform_store::{Store, StoreError, TenantTx};
use uuid::Uuid;

/// The most lineage rows that one look reads.
const WINDOW: i64 = 2000;
/// The most waiting rows that the status counts.
pub(crate) const MAX_WAITING: i64 = 10_000;

macro_rules! micros {
    ($column:literal) => {
        concat!(
            "(extract(epoch FROM ",
            $column,
            ") * 1000000)::bigint AS ",
            $column
        )
    };
}

/// A workspace's setting and how far its export got. `header_value` is sealed.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Setting {
    pub enabled: bool,
    pub url: Option<String>,
    pub header_name: Option<String>,
    pub header_value: Option<Vec<u8>>,
    pub namespace: String,
    pub include_sql: bool,
    pub include_personal: bool,
    pub version: i64,
    pub position: i64,
    pub attempts: i32,
    pub failing_since: Option<i64>,
    pub next_try_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_at: Option<i64>,
    pub failed_runs: i64,
}

const SETTING: &str = concat!(
    "SELECT enabled, url, header_name, header_value, namespace, include_sql, include_personal, version, position, \
     attempts, ",
    micros!("failing_since"),
    ", ",
    micros!("next_try_at"),
    ", ",
    micros!("last_success_at"),
    ", last_error, ",
    micros!("last_error_at"),
    ", failed_runs FROM lineage_exports WHERE org_id = $1 AND workspace_id = $2"
);

/// The setting; `None` when no admin set one.
pub(crate) async fn read(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
) -> Result<Option<Setting>, StoreError> {
    Ok(sqlx::query_as(SETTING)
        .bind(org)
        .bind(ws)
        .fetch_optional(&mut **tx)
        .await?)
}

/// The setting, after waiting for any other change of it. Two first settings are made one after the other too.
pub(crate) async fn lock(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
) -> Result<Option<Setting>, StoreError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('lineage_exports:' || $1::text, 0))",
    )
    .bind(ws)
    .execute(&mut **tx)
    .await?;
    sqlx::query("SELECT 1 FROM lineage_exports WHERE org_id = $1 AND workspace_id = $2 FOR UPDATE")
        .bind(org)
        .bind(ws)
        .execute(&mut **tx)
        .await?;
    read(tx, org, ws).await
}

/// The workspace's name.
pub(crate) async fn workspace_name(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
) -> Result<Option<String>, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT name FROM workspaces WHERE org_id = $1 AND id = $2")
            .bind(org)
            .bind(ws)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

/// The position of the workspace's newest lineage: an export starts there, and never sends what came before.
pub(crate) async fn newest_position(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(max(position), 0) FROM lineage_events \
         WHERE org_id = $1 AND workspace_id = $2 AND position IS NOT NULL",
    )
    .bind(org)
    .bind(ws)
    .fetch_one(&mut **tx)
    .await?)
}

/// Stores `new` as the next version, and ends the turn that may be sending under the old one.
pub(crate) async fn write(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    by: Uuid,
    new: &Setting,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO lineage_exports AS e (org_id, workspace_id, enabled, url, header_name, header_value, namespace, \
                                           include_sql, include_personal, position, set_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET \
             enabled = excluded.enabled, url = excluded.url, header_name = excluded.header_name, \
             header_value = excluded.header_value, namespace = excluded.namespace, \
             include_sql = excluded.include_sql, include_personal = excluded.include_personal, \
             position = excluded.position, set_by = excluded.set_by, set_at = now(), version = e.version + 1, \
             attempts = 0, failing_since = NULL, next_try_at = NULL, claim = NULL, claimed_until = NULL",
    )
    .bind(org)
    .bind(ws)
    .bind(new.enabled)
    .bind(&new.url)
    .bind(&new.header_name)
    .bind(&new.header_value)
    .bind(&new.namespace)
    .bind(new.include_sql)
    .bind(new.include_personal)
    .bind(new.position)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How many lineage rows wait, up to [`MAX_WAITING`], and since when the oldest does (microseconds).
pub(crate) async fn waiting(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    position: i64,
) -> Result<(i64, Option<i64>), StoreError> {
    Ok(sqlx::query_as(
        "SELECT count(*), (extract(epoch FROM min(positioned_at)) * 1000000)::bigint FROM \
         (SELECT positioned_at FROM lineage_events \
          WHERE org_id = $1 AND workspace_id = $2 AND position > $3 ORDER BY position LIMIT $4) w",
    )
    .bind(org)
    .bind(ws)
    .bind(position)
    .bind(MAX_WAITING)
    .fetch_one(&mut **tx)
    .await?)
}

/// The workspaces with something to send that no copy of the server holds, the longest untouched first.
pub(crate) async fn due(store: &Store, limit: i64) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let due = sqlx::query_as(
        "SELECT org_id, workspace_id FROM lineage_exports e \
         WHERE enabled AND (next_try_at IS NULL OR next_try_at <= now()) \
           AND (claimed_until IS NULL OR claimed_until <= now()) \
           AND EXISTS (SELECT 1 FROM lineage_events l WHERE l.org_id = e.org_id \
                       AND l.workspace_id = e.workspace_id AND l.position > e.position) \
         ORDER BY claimed_until NULLS FIRST, workspace_id LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(due)
}

/// Takes the workspace for `lease`. `None` when it is no longer due or another copy took it. A deleted workspace is
/// not taken, and not looked at again for a day.
pub(crate) async fn claim(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    claim: Uuid,
    lease: Duration,
) -> Result<Option<Setting>, StoreError> {
    let taken = sqlx::query(
        "UPDATE lineage_exports SET claim = $3, claimed_until = now() + make_interval(secs => $4) \
         WHERE org_id = $1 AND workspace_id = $2 AND enabled \
           AND (next_try_at IS NULL OR next_try_at <= now()) AND (claimed_until IS NULL OR claimed_until <= now())",
    )
    .bind(org)
    .bind(ws)
    .bind(claim)
    .bind(lease.as_secs_f64())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if taken == 0 {
        return Ok(None);
    }
    let gone = sqlx::query(
        "UPDATE lineage_exports SET claim = NULL, claimed_until = now(), next_try_at = now() + interval '1 day' \
         WHERE org_id = $1 AND workspace_id = $2 AND NOT EXISTS \
             (SELECT 1 FROM workspaces w WHERE w.org_id = $1 AND w.id = $2 AND w.deleted_at IS NULL)",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if gone > 0 {
        return Ok(None);
    }
    read(tx, org, ws).await
}

/// What became of one run, for [`moved`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Moved<'a> {
    /// The receiver took it.
    Sent,
    /// There was nothing to send of it.
    Passed,
    /// The receiver refuses it for good.
    Refused(&'a str),
}

/// Moves the cursor to `position` and keeps the claim for another `lease`. `false` when the turn lost its claim.
pub(crate) async fn moved(
    tx: &mut TenantTx,
    claim: Uuid,
    position: i64,
    what: Moved<'_>,
    lease: Duration,
) -> Result<bool, StoreError> {
    let (answered, sent, refused) = match what {
        Moved::Sent => (true, true, None),
        Moved::Passed => (false, false, None),
        Moved::Refused(word) => (true, false, Some(word)),
    };
    let rows = sqlx::query(
        "UPDATE lineage_exports SET position = greatest(position, $2), \
             claimed_until = now() + make_interval(secs => $3), \
             attempts = CASE WHEN $4 THEN 0 ELSE attempts END, \
             failing_since = CASE WHEN $4 THEN NULL ELSE failing_since END, \
             next_try_at = CASE WHEN $4 THEN NULL ELSE next_try_at END, \
             last_success_at = CASE WHEN $5 THEN now() ELSE last_success_at END, \
             last_error = coalesce($6, last_error), \
             last_error_at = CASE WHEN $6::text IS NULL THEN last_error_at ELSE now() END, \
             failed_runs = failed_runs + CASE WHEN $6::text IS NULL THEN 0 ELSE 1 END \
         WHERE claim = $1",
    )
    .bind(claim)
    .bind(position)
    .bind(lease.as_secs_f64())
    .bind(answered)
    .bind(sent)
    .bind(refused)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(rows > 0)
}

/// Ends a turn that the receiver did not answer well: nothing is sent for `pause`.
pub(crate) async fn failed(
    tx: &mut TenantTx,
    claim: Uuid,
    why: &str,
    pause: Duration,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE lineage_exports SET attempts = attempts + 1, failing_since = coalesce(failing_since, now()), \
             next_try_at = now() + make_interval(secs => $2), last_error = $3, last_error_at = now(), \
             claim = NULL, claimed_until = now() \
         WHERE claim = $1",
    )
    .bind(claim)
    .bind(pause.as_secs_f64())
    .bind(why)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Ends a turn.
pub(crate) async fn release(tx: &mut TenantTx, claim: Uuid) -> Result<(), StoreError> {
    sqlx::query("UPDATE lineage_exports SET claim = NULL, claimed_until = now() WHERE claim = $1")
        .bind(claim)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// While the receiver has been failing for a day: gives up the runs that have waited for a day, and counts them.
pub(crate) async fn give_up_old(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    claim: Uuid,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE lineage_exports e SET position = old.last, failed_runs = e.failed_runs + old.runs \
         FROM (SELECT max(l.position) AS last, \
                      count(DISTINCT (l.event_source, l.day, regexp_replace(l.event_key, '/[0-9]+$', ''))) AS runs \
               FROM lineage_events l JOIN lineage_exports x \
                 ON x.org_id = l.org_id AND x.workspace_id = l.workspace_id \
               WHERE l.org_id = $1 AND l.workspace_id = $2 AND l.position > x.position \
                 AND l.positioned_at < now() - interval '1 day') old \
         WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.claim = $3 AND old.last IS NOT NULL \
           AND e.failing_since < now() - interval '1 day'",
    )
    .bind(org)
    .bind(ws)
    .bind(claim)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// One run in the lineage: its rows share the key up to the part's number.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct RunKey {
    pub event_source: String,
    /// The day's microseconds: with the source and the key it finds the rows by their unique index.
    pub day: i64,
    pub run_key: String,
    /// The last position of the run that the look saw.
    pub last: i64,
}

/// The next runs after `position`, in the order to send them.
pub(crate) async fn next_runs(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    position: i64,
) -> Result<Vec<RunKey>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT event_source, (extract(epoch FROM day) * 1000000)::bigint AS day, \
                regexp_replace(event_key, '/[0-9]+$', '') AS run_key, max(position) AS last \
         FROM (SELECT event_source, day, event_key, position FROM lineage_events \
               WHERE org_id = $1 AND workspace_id = $2 AND position > $3 ORDER BY position LIMIT $4) w \
         GROUP BY 1, 2, 3 ORDER BY last",
    )
    .bind(org)
    .bind(ws)
    .bind(position)
    .bind(WINDOW)
    .fetch_all(&mut **tx)
    .await?)
}

/// One row of a run.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct EventRow {
    pub position: Option<i64>,
    pub at: i64,
    pub kind: String,
    pub source_kind: String,
    pub source_id: Option<Uuid>,
    pub source_branch_id: Option<Uuid>,
    pub source_text: Option<String>,
    pub target_kind: String,
    pub target_id: Option<Uuid>,
    pub target_branch_id: Option<Uuid>,
    pub target_text: Option<String>,
    pub session_id: Option<String>,
    pub query_id: Option<String>,
    pub principal_kind: String,
    pub job_run_id: Option<Uuid>,
    pub pipeline_id: Option<Uuid>,
}

/// The rows of one part of a run. Part 0 also finds a key that has no part.
pub(crate) async fn run_part(
    tx: &mut TenantTx,
    org: Uuid,
    ws: Uuid,
    run: &RunKey,
    part: u32,
) -> Result<Vec<EventRow>, StoreError> {
    let mut keys = vec![format!("{}/{part}", run.run_key)];
    if part == 0 {
        keys.push(run.run_key.clone());
    }
    Ok(sqlx::query_as(
        "SELECT position, (extract(epoch FROM at) * 1000000)::bigint AS at, kind, source_kind, source_id, \
                source_branch_id, source_text, target_kind, target_id, target_branch_id, target_text, session_id, \
                query_id, principal_kind, job_run_id, pipeline_id \
         FROM lineage_events \
         WHERE org_id = $1 AND workspace_id = $2 AND event_source = $3 AND event_key = ANY($4) \
           AND day = timestamptz 'epoch' + $5 * interval '1 microsecond' \
         ORDER BY insert_order",
    )
    .bind(org)
    .bind(ws)
    .bind(&run.event_source)
    .bind(keys)
    .bind(run.day)
    .fetch_all(&mut **tx)
    .await?)
}

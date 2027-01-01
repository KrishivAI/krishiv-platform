// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statements of a slot's life ([`super::life`]). Each that changes a row raises its version, which is also the
//! number of the row's events, and runs while the caller holds the row's lock.

use sqlx::PgConnection;
use uuid::Uuid;

use super::life::NewSlot;
use crate::context::store::{Author, Tenant};

/// A `SELECT` of the columns of a [`LifeRow`] followed by `$rest`, as one fixed statement.
macro_rules! select_life {
    ($rest:literal) => {
        concat!(
            "SELECT id, connection_id, pipeline_id, slot_name, origin, state, publication, publication_mode, \
             database_name, system_identifier, creation_started_at IS NOT NULL AS started, \
             create_refused_at IS NOT NULL AS refused, \
             COALESCE(creation_started_at > create_refused_at, false) AS tried_again, creation_unsure, \
             drop_confirmed_by, drop_task_id, drop_handed_out, drop_attempts, \
             confirmed_lsn, retained_wal_bytes, safe_wal_size, wal_rate, orphan_cause, orphan_field, created_by, \
             version FROM cdc_slots ",
            $rest
        )
    };
}

/// What decides a slot's next step.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LifeRow {
    /// Its id.
    pub id: Uuid,
    /// Its connection.
    pub connection_id: Uuid,
    /// The pipeline that it was made for.
    pub pipeline_id: Option<Uuid>,
    /// Its name in the source.
    pub slot_name: String,
    /// `managed` or `watched`.
    pub origin: String,
    /// Where it is in its life.
    pub state: String,
    /// The publication it is read with.
    pub publication: Option<String>,
    /// `managed` when the platform made the publication, else `provided`.
    pub publication_mode: Option<String>,
    /// The database it is in.
    pub database_name: Option<String>,
    /// The server it is on.
    pub system_identifier: Option<String>,
    /// Whether an update had the permission to make it.
    pub started: bool,
    /// Whether its creation was refused because something had the name.
    pub refused: bool,
    /// Whether an update had the permission once more after the refusal, so that either may have made what is there.
    pub tried_again: bool,
    /// Whether an update had the permission, did not report, and another one got it since. What is there may then be
    /// ours although a later creation was refused.
    pub creation_unsure: bool,
    /// Who confirmed its drop.
    pub drop_confirmed_by: Option<Uuid>,
    /// The drop that runs.
    pub drop_task_id: Option<Uuid>,
    /// Whether a worker has taken that drop, so that it may be at work on the source now.
    pub drop_handed_out: bool,
    /// The tries of the drop that failed in a row.
    pub drop_attempts: i32,
    /// The last confirmed position that was seen.
    pub confirmed_lsn: Option<String>,
    /// The bytes of log kept for it at the last reading.
    pub retained_wal_bytes: Option<i64>,
    /// The bytes left at the last reading.
    pub safe_wal_size: Option<i64>,
    /// The bytes written in a second.
    pub wal_rate: Option<i64>,
    /// Why it is orphaned.
    pub orphan_cause: Option<String>,
    /// The field that differs.
    pub orphan_field: Option<String>,
    /// Who made the record.
    pub created_by: Uuid,
    /// The row's version.
    pub version: i64,
}

impl LifeRow {
    /// Whether an update may have made a part of the slot, so that something of it can be on the source. Otherwise the
    /// record of one that is `creating` stands for nothing.
    #[must_use]
    pub fn begun(&self) -> bool {
        self.creation_unsure || (self.started && (!self.refused || self.tried_again))
    }
}

pub(super) async fn lock(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
) -> Result<Option<LifeRow>, sqlx::Error> {
    sqlx::query_as(select_life!(
        "WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE"
    ))
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

pub(super) async fn lock_named(
    conn: &mut PgConnection,
    at: Tenant,
    connection_id: Uuid,
    name: &str,
) -> Result<Option<LifeRow>, sqlx::Error> {
    sqlx::query_as(select_life!(
        "WHERE org_id = $1 AND workspace_id = $2 AND connection_id = $3 AND slot_name = $4 FOR UPDATE"
    ))
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(connection_id)
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
}

pub(super) async fn of_pipeline(
    conn: &mut PgConnection,
    at: Tenant,
    pipeline_id: Uuid,
) -> Result<Vec<LifeRow>, sqlx::Error> {
    sqlx::query_as(select_life!(
        "WHERE org_id = $1 AND workspace_id = $2 AND pipeline_id = $3 AND origin = 'managed' \
         ORDER BY id FOR UPDATE"
    ))
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(pipeline_id)
    .fetch_all(&mut *conn)
    .await
}

/// Lets one transaction at a time decide who reads the source behind a connection.
pub(super) async fn lock_source(
    conn: &mut PgConnection,
    connection_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('cdc_source:' || $1::text, 0))")
        .bind(connection_id)
        .execute(&mut *conn)
        .await
        .map(drop)
}

/// Another pipeline than `pipeline_id` that has a slot on the connection. One whose slot is on its way out reads
/// nothing any more.
pub(super) async fn other_reader(
    conn: &mut PgConnection,
    at: Tenant,
    connection_id: Uuid,
    pipeline_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT pipeline_id FROM cdc_slots WHERE org_id = $1 AND workspace_id = $2 AND connection_id = $3 \
         AND origin = 'managed' AND pipeline_id <> $4 AND state NOT IN ('dropping', 'orphaned') \
         ORDER BY id LIMIT 1",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(connection_id)
    .bind(pipeline_id)
    .fetch_optional(&mut *conn)
    .await
}

/// The bound on the log of a slot, as the newest reading of any slot on the connection has it.
pub(super) async fn newest_bound(
    conn: &mut PgConnection,
    at: Tenant,
    connection_id: Uuid,
) -> Result<Option<i64>, sqlx::Error> {
    let newest: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT wal_bound FROM cdc_slots WHERE org_id = $1 AND workspace_id = $2 AND connection_id = $3 \
         AND checked_at IS NOT NULL AND last_check_error IS NULL ORDER BY checked_at DESC, id LIMIT 1",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(connection_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(newest.flatten())
}

pub(super) async fn insert(
    conn: &mut PgConnection,
    by: Author,
    new: &NewSlot,
    tables: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, pipeline_id, slot_name, origin, state, \
         publication, publication_mode, database_name, tables, wal_limit_bytes, system_identifier, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, 'managed', 'creating', $7, $8, $9, $10::text::jsonb, $11, $12, $13)",
    )
    .bind(by.org_id)
    .bind(by.workspace_id)
    .bind(id)
    .bind(new.connection_id)
    .bind(new.pipeline_id)
    .bind(&new.slot_name)
    .bind(&new.publication)
    .bind(if new.managed_publication {
        "managed"
    } else {
        "provided"
    })
    .bind(&new.database)
    .bind(tables)
    .bind(new.wal_limit_bytes)
    .bind(new.system_identifier.as_deref())
    .bind(by.principal_id)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}

pub(super) async fn set_tables(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    tables: &str,
    wal_limit_bytes: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET tables = $4::text::jsonb, wal_limit_bytes = $5, updated_at = now(), \
         version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(tables)
    .bind(wal_limit_bytes)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// An update gets the permission to make the objects. A refusal before it stays on the record: after one, what has the
/// name may be someone else's. `unsure` says that an earlier update had the permission and did not report; only
/// [`created`] takes that back.
pub(super) async fn creation_started(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    unsure: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET creation_started_at = clock_timestamp(), \
         creation_unsure = creation_unsure OR $4, updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(unsure)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(super) async fn creation_refused(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET create_refused_at = clock_timestamp(), updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(super) async fn created(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    system_identifier: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET state = 'created', system_identifier = $4, create_refused_at = NULL, \
         creation_unsure = false, state_since = now(), updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(system_identifier)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A slot that is on its way out turns out to be on this server. Its drop is due if it waited for just that.
pub(super) async fn identified(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    system_identifier: &str,
    due: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET system_identifier = $4, \
         next_drop_at = CASE WHEN $5 THEN now() ELSE next_drop_at END, \
         drop_attempts = CASE WHEN $5 THEN 0 ELSE drop_attempts END, \
         updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(system_identifier)
    .bind(due)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub(super) async fn set_state(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    state: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET state = $4, state_since = now(), updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(state)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The drop is confirmed and is due at once.
pub(super) async fn dropping(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    by: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET state = CASE WHEN state = 'orphaned' THEN state ELSE 'dropping' END, \
         drop_confirmed_by = $4, next_drop_at = now(), drop_attempts = 0, updated_at = now(), \
         version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(by)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A drop runs under `task`.
pub(super) async fn drop_asked(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    task: Uuid,
    by: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE cdc_slots SET drop_task_id = $4, drop_started_at = now(), drop_handed_out = false, next_drop_at = NULL, \
         drop_confirmed_by = $5, updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(task)
    .bind(by)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A worker takes the drop `task`. `false` when the slot's drop is not that task any more, or a worker has it already.
pub(super) async fn drop_handed_out(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    task: Uuid,
) -> Result<bool, sqlx::Error> {
    let taken = sqlx::query(
        "UPDATE cdc_slots SET drop_started_at = clock_timestamp(), drop_handed_out = true, updated_at = now(), \
         version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND drop_task_id = $4 \
         AND NOT drop_handed_out",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(task)
    .execute(&mut *conn)
    .await?;
    Ok(taken.rows_affected() == 1)
}

/// How a try that dropped nothing leaves the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Kept<'a> {
    /// The next state: `dropping` or `orphaned`.
    pub(super) state: &'a str,
    /// Why, when it is orphaned.
    pub(super) cause: Option<&'a str>,
    /// The field that differs.
    pub(super) field: Option<&'a str>,
    /// The seconds until the next try; none when only a person asks for it.
    pub(super) again_in: Option<i64>,
    /// Whether somebody is told now.
    pub(super) tell: bool,
}

pub(super) async fn drop_failed(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    kept: Kept<'_>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE cdc_slots SET state = $4, orphan_cause = $5, orphan_field = $6, \
         orphaned_at = CASE WHEN $4 = 'orphaned' THEN COALESCE(orphaned_at, now()) END, \
         orphan_told_at = CASE WHEN $8 THEN now() ELSE orphan_told_at END, \
         next_drop_at = now() + make_interval(secs => $7::double precision), \
         drop_task_id = NULL, drop_started_at = NULL, drop_handed_out = false, \
         drop_attempts = drop_attempts + 1, updated_at = now(), \
         version = version + 1 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 RETURNING version",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(kept.state)
    .bind(kept.cause)
    .bind(kept.field)
    .bind(kept.again_in)
    .bind(kept.tell)
    .fetch_one(&mut *conn)
    .await
}

/// Whether nobody was told of this orphan in the last `hours`.
pub(super) async fn is_untold(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    hours: i32,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT orphan_told_at IS NULL OR orphan_told_at < now() - make_interval(hours => $4) \
         FROM cdc_slots WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(hours)
    .fetch_one(&mut *conn)
    .await
}

/// Somebody is told of the orphan now. Answers the row's new version.
pub(super) async fn told(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE cdc_slots SET orphan_told_at = now(), updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 RETURNING version",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .fetch_one(&mut *conn)
    .await
}

pub(super) async fn delete(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM cdc_slots WHERE org_id = $1 AND workspace_id = $2 AND id = $3")
        .bind(at.org_id)
        .bind(at.workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// A slot of any organization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct Place {
    pub(super) org_id: Uuid,
    pub(super) workspace_id: Uuid,
    pub(super) id: Uuid,
}

impl Place {
    pub(super) const fn tenant(self) -> Tenant {
        Tenant {
            org_id: self.org_id,
            workspace_id: self.workspace_id,
        }
    }
}

/// The slots whose drop is due, and those whose drop did not end in `limit` seconds. All of them: an install has a
/// few for each pipeline, and a bound would let the ones that keep failing hold up the others.
pub(super) async fn drops_due(
    conn: &mut PgConnection,
    limit: i32,
) -> Result<Vec<Place>, sqlx::Error> {
    sqlx::query_as(
        "SELECT org_id, workspace_id, id FROM cdc_slots \
         WHERE origin = 'managed' AND state IN ('dropping', 'orphaned') \
         AND ((drop_task_id IS NULL AND next_drop_at <= now()) \
              OR drop_started_at < now() - make_interval(secs => $1)) \
         ORDER BY COALESCE(next_drop_at, drop_started_at), id",
    )
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// The orphans that nobody was told of in the last `hours`.
pub(super) async fn untold(conn: &mut PgConnection, hours: i32) -> Result<Vec<Place>, sqlx::Error> {
    sqlx::query_as(
        "SELECT org_id, workspace_id, id FROM cdc_slots WHERE origin = 'managed' AND state = 'orphaned' \
         AND (orphan_told_at IS NULL OR orphan_told_at < now() - make_interval(hours => $1)) \
         ORDER BY orphan_told_at NULLS FIRST, id",
    )
    .bind(hours)
    .fetch_all(&mut *conn)
    .await
}

/// The same question about one slot, asked again under its lock.
pub(super) async fn is_due(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    limit: i32,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE((drop_task_id IS NULL AND next_drop_at <= now()) \
         OR drop_started_at < now() - make_interval(secs => $4), false) \
         FROM cdc_slots WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(limit)
    .fetch_one(&mut *conn)
    .await
}

/// The slots that were not asked for a reading in the last `every` seconds. All of them, as in [`drops_due`].
pub(super) async fn checks_due(
    conn: &mut PgConnection,
    every: i32,
) -> Result<Vec<Place>, sqlx::Error> {
    sqlx::query_as(
        "SELECT org_id, workspace_id, id FROM cdc_slots \
         WHERE state NOT IN ('creating', 'dropping', 'orphaned') \
         AND (check_asked_at IS NULL OR check_asked_at <= now() - make_interval(secs => $1)) \
         ORDER BY check_asked_at NULLS FIRST, id",
    )
    .bind(every)
    .fetch_all(&mut *conn)
    .await
}

/// Takes the reading of one slot, if it is still due. Answers its connection and its name.
pub(super) async fn check_asked(
    conn: &mut PgConnection,
    at: Tenant,
    id: Uuid,
    every: i32,
) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE cdc_slots SET check_asked_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
         AND state NOT IN ('creating', 'dropping', 'orphaned') \
         AND (check_asked_at IS NULL OR check_asked_at <= now() - make_interval(secs => $4)) \
         RETURNING connection_id, slot_name",
    )
    .bind(at.org_id)
    .bind(at.workspace_id)
    .bind(id)
    .bind(every)
    .fetch_optional(&mut *conn)
    .await
}

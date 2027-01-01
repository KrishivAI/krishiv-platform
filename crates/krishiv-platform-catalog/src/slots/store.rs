// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statements on `cdc_slots`.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::context::store::{Author, Position, Tenant};

/// A `SELECT` of the columns of a [`SlotRow`] from `cdc_slots s` joined to its connection `c`, followed by
/// `$rest`, as one fixed statement.
macro_rules! select_slots {
    ($rest:literal) => {
        concat!(
            "SELECT s.id, s.connection_id, c.owner_id AS connection_owner_id, s.slot_name, s.origin, s.state, \
             s.publication, s.publication_mode, s.pipeline_id, s.database_name, s.confirmed_lsn, s.orphan_cause, \
             s.orphan_field, s.samples::text AS samples, s.active, s.retained_wal_bytes, s.safe_wal_size, s.wal_bound, s.wal_rate, \
             s.wal_status, \
             to_char(s.checked_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS checked_at, \
             s.last_check_error, \
             to_char(s.orphaned_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS orphaned_at, \
             to_char(s.state_since AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS state_since, \
             to_char(s.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM cdc_slots s JOIN connections c \
             ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.connection_id ",
            $rest
        )
    };
}

/// A recorded slot.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct SlotRow {
    pub(crate) id: Uuid,
    pub(crate) connection_id: Uuid,
    pub(crate) connection_owner_id: Uuid,
    pub(crate) slot_name: String,
    pub(crate) origin: String,
    pub(crate) state: String,
    pub(crate) publication: Option<String>,
    pub(crate) publication_mode: Option<String>,
    pub(crate) pipeline_id: Option<Uuid>,
    pub(crate) database_name: Option<String>,
    pub(crate) confirmed_lsn: Option<String>,
    pub(crate) orphan_cause: Option<String>,
    pub(crate) orphan_field: Option<String>,
    pub(crate) orphaned_at: Option<String>,
    /// Since when it is in its state, for the states `active` and `idle`.
    pub(crate) state_since: Option<String>,
    /// The checks that the monitor keeps, as JSON.
    pub(crate) samples: String,
    pub(crate) active: Option<bool>,
    pub(crate) retained_wal_bytes: Option<i64>,
    pub(crate) safe_wal_size: Option<i64>,
    pub(crate) wal_bound: Option<i64>,
    pub(crate) wal_rate: Option<i64>,
    pub(crate) wal_status: Option<String>,
    pub(crate) checked_at: Option<String>,
    pub(crate) last_check_error: Option<String>,
    pub(crate) created_at: String,
}

impl SlotRow {
    /// Where a list goes on after this slot.
    pub(crate) fn list_position(&self) -> Position {
        Position {
            name_key: self.slot_name.clone(),
            id: self.id,
        }
    }
}

/// The workspace's slots after `after`, by name and id.
pub(crate) async fn list(
    conn: &mut PgConnection,
    tenant: Tenant,
    after: Option<&Position>,
    limit: i64,
) -> Result<Vec<SlotRow>, sqlx::Error> {
    sqlx::query_as(select_slots!(
        "WHERE s.org_id = $1 AND s.workspace_id = $2 \
         AND ($3::text IS NULL OR (s.slot_name, s.id) > ($3, $4)) ORDER BY s.slot_name, s.id LIMIT $5"
    ))
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(after.map(|p| p.name_key.as_str()))
        .bind(after.map(|p| p.id))
        .bind(limit)
        .fetch_all(&mut *conn)
        .await
}

/// The slot with this id.
pub(crate) async fn get(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<SlotRow>, sqlx::Error> {
    sqlx::query_as(select_slots!(
        "WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.id = $3"
    ))
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

/// Records a slot that someone else made, for the platform to watch. Answers its id.
pub(crate) async fn insert_watched(
    conn: &mut PgConnection,
    author: Author,
    connection_id: Uuid,
    slot_name: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by) \
         VALUES ($1, $2, $3, $4, $5, 'watched', 'created', $6)",
    )
    .bind(author.org_id)
    .bind(author.workspace_id)
    .bind(id)
    .bind(connection_id)
    .bind(slot_name)
    .bind(author.principal_id)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}

/// Removes the record of a watched slot. The slot in the source stays.
pub(crate) async fn delete_watched(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "DELETE FROM cdc_slots WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND origin = 'watched'",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// What a check of the monitor changes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checked<'a> {
    /// The checks to keep, as JSON.
    pub(crate) samples: &'a str,
    /// Whether the source answered. When not, the last sizes stay.
    pub(crate) answered: bool,
    pub(crate) active: Option<bool>,
    pub(crate) retained: Option<i64>,
    pub(crate) safe_wal_size: Option<i64>,
    pub(crate) bound: Option<i64>,
    pub(crate) wal_rate: Option<i64>,
    pub(crate) wal_status: Option<&'a str>,
    /// Kept when the source does not say one: it is the last that was seen.
    pub(crate) confirmed_lsn: Option<&'a str>,
    pub(crate) error: Option<&'a str>,
    pub(crate) state: &'a str,
}

/// Keeps a check. Answers the row's version after it.
pub(crate) async fn record_check(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
    checked: &Checked<'_>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE cdc_slots SET samples = $4::text::jsonb, \
         active = CASE WHEN $5 THEN $6 ELSE active END, \
         retained_wal_bytes = CASE WHEN $5 THEN $7 ELSE retained_wal_bytes END, \
         safe_wal_size = CASE WHEN $5 THEN $8 ELSE safe_wal_size END, \
         wal_bound = CASE WHEN $5 THEN $9 ELSE wal_bound END, \
         wal_rate = CASE WHEN $5 THEN $10 ELSE wal_rate END, \
         wal_status = CASE WHEN $5 THEN $11 ELSE wal_status END, \
         confirmed_lsn = COALESCE($12, confirmed_lsn), last_check_error = $13, \
         state_since = CASE WHEN state = $14 THEN state_since ELSE now() END, state = $14, \
         checked_at = now(), updated_at = now(), version = version + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 RETURNING version",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(id)
    .bind(checked.samples)
    .bind(checked.answered)
    .bind(checked.active)
    .bind(checked.retained)
    .bind(checked.safe_wal_size)
    .bind(checked.bound)
    .bind(checked.wal_rate)
    .bind(checked.wal_status)
    .bind(checked.confirmed_lsn)
    .bind(checked.error)
    .bind(checked.state)
    .fetch_one(&mut *conn)
    .await
}

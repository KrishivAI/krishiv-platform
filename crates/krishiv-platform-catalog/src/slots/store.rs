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
             s.publication, s.active, s.retained_wal_bytes, s.safe_wal_size, s.wal_bound, s.wal_rate, \
             s.wal_status, \
             to_char(s.checked_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS checked_at, \
             s.last_check_error, \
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

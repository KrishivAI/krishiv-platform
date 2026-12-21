// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A schema's cached byte total and the limit a personal schema has.
//!
//! `schemas.schema_bytes` is the one source of both: every change to it writes its `schema_byte_deltas` row in the
//! same transaction (`add_bytes`), which the daily measurement needs.
//!
//! **Lock order: the schema before its objects**, as a drop of the schema and an Iceberg commit take them. A change
//! of a volume's files so begins with `lock_of`.

use krishiv_platform_store::settings::personal_quota;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// What changed a schema's byte total, as `schema_byte_deltas.source` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByteSource {
    /// An Iceberg commit.
    Commit,
    /// A volume file's write through the platform.
    Upload,
    /// A volume file's delete.
    Delete,
}

impl ByteSource {
    const fn column(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Upload => "upload",
            Self::Delete => "delete",
        }
    }
}

/// A write refused because it would take its schema over the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the write adds {adding} bytes; the schema's quota of {limit} bytes has {room} left")]
pub struct OverQuota {
    /// The schema's limit, in bytes.
    pub limit: i64,
    /// What is left of it, never negative.
    pub room: i64,
    /// The bytes the write adds.
    pub adding: i64,
}

/// A schema's total and, for a personal one, its limit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SchemaRoom {
    /// The schema.
    pub(crate) schema_id: Uuid,
    used: i64,
    limit: Option<i64>,
}

impl SchemaRoom {
    /// Refuses a write that adds `adding` bytes more than the limit leaves. One that adds none always passes.
    pub(crate) fn admit(&self, adding: i64) -> Result<(), OverQuota> {
        let Some(limit) = self.limit.filter(|_| adding > 0) else {
            return Ok(());
        };
        let room = limit.saturating_sub(self.used).max(0);
        if adding > room {
            return Err(OverQuota {
                limit,
                room,
                adding,
            });
        }
        Ok(())
    }
}

/// The schema of `object_id`, read without a lock: a first check before bytes are sent. `None`: no such object.
pub(crate) async fn read_of(
    conn: &mut PgConnection,
    object_id: Uuid,
) -> Result<Option<SchemaRoom>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT s.id, s.schema_bytes, s.personal_of IS NOT NULL AS personal FROM schemas s \
         JOIN objects o ON (o.org_id, o.workspace_id, o.schema_id) = (s.org_id, s.workspace_id, s.id) \
         WHERE o.id = $1",
    )
    .bind(object_id)
    .fetch_optional(&mut *conn)
    .await?;
    room(conn, row).await
}

/// The schema `schema_id`, read as it stands: the caller holds its lock, so the total cannot move before the write.
pub(crate) async fn of_schema(
    conn: &mut PgConnection,
    schema_id: Uuid,
) -> Result<Option<SchemaRoom>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT id, schema_bytes, personal_of IS NOT NULL AS personal FROM schemas WHERE id = $1",
    )
    .bind(schema_id)
    .fetch_optional(&mut *conn)
    .await?;
    room(conn, row).await
}

/// [`read_of`] with the schema locked against another change of its total until the transaction ends.
pub(crate) async fn lock_of(
    conn: &mut PgConnection,
    object_id: Uuid,
) -> Result<Option<SchemaRoom>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT s.id, s.schema_bytes, s.personal_of IS NOT NULL AS personal FROM schemas s \
         JOIN objects o ON (o.org_id, o.workspace_id, o.schema_id) = (s.org_id, s.workspace_id, s.id) \
         WHERE o.id = $1 FOR NO KEY UPDATE OF s",
    )
    .bind(object_id)
    .fetch_optional(&mut *conn)
    .await?;
    room(conn, row).await
}

async fn room(
    conn: &mut PgConnection,
    row: Option<sqlx::postgres::PgRow>,
) -> Result<Option<SchemaRoom>, sqlx::Error> {
    let Some(row) = row else {
        return Ok(None);
    };
    let limit = if row.try_get("personal")? {
        personal_quota(conn).await?
    } else {
        None
    };
    Ok(Some(SchemaRoom {
        schema_id: row.try_get("id")?,
        used: row.try_get("schema_bytes")?,
        limit,
    }))
}

/// Adds `bytes` (negative: takes them off) to the schema's total, with its delta row. Nothing is written for 0.
pub(crate) async fn add_bytes(
    conn: &mut PgConnection,
    schema_id: Uuid,
    bytes: i64,
    source: ByteSource,
) -> Result<(), sqlx::Error> {
    if bytes == 0 {
        return Ok(());
    }
    sqlx::query(
        "WITH s AS (UPDATE schemas SET schema_bytes = schema_bytes + $2 WHERE id = $1 \
                    RETURNING org_id, workspace_id, id) \
         INSERT INTO schema_byte_deltas (org_id, workspace_id, id, schema_id, bytes, source) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, $2, $3 FROM s",
    )
    .bind(schema_id)
    .bind(bytes)
    .bind(source.column())
    .execute(conn)
    .await?;
    Ok(())
}

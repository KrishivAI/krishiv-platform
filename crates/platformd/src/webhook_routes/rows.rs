// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhook routes' reads and writes, each in the workspace's own transaction, so the row policy bounds it.

use jiff::Timestamp;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

/// One endpoint's row. The secret's references are not read: no answer carries them.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct Row {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) name_key: String,
    pub(super) url: String,
    pub(super) event_types: Vec<String>,
    pub(super) state: String,
    pub(super) state_reason: Option<String>,
    pub(super) owner_id: Uuid,
    pub(super) owner_kind: String,
    pub(super) version: i64,
    pub(super) created_us: i64,
    pub(super) updated_us: i64,
}

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT w.id, w.name, w.name_key, w.url, w.event_types, w.state, w.state_reason, w.owner_id, \
             p.kind AS owner_kind, w.version, \
             (extract(epoch FROM w.created_at) * 1000000)::bigint AS created_us, \
             (extract(epoch FROM w.updated_at) * 1000000)::bigint AS updated_us \
             FROM webhook_endpoints w \
             JOIN principals p ON p.org_id = w.org_id AND p.id = w.owner_id ",
            $tail
        )
    };
}

/// Up to `limit` endpoints after the name key `after`, by name key.
pub(super) async fn list(
    tx: &mut TenantTx,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<Row>, StoreError> {
    Ok(sqlx::query_as(select!(
        "WHERE $1::text IS NULL OR w.name_key > $1 ORDER BY w.name_key LIMIT $2"
    ))
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}

/// The endpoint `id`.
pub(super) async fn get(tx: &mut TenantTx, id: Uuid) -> Result<Option<Row>, StoreError> {
    Ok(sqlx::query_as(select!("WHERE w.id = $1"))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?)
}

/// The endpoint `id`, locked until the transaction ends.
pub(super) async fn lock(tx: &mut TenantTx, id: Uuid) -> Result<Option<Row>, StoreError> {
    Ok(sqlx::query_as(select!("WHERE w.id = $1 FOR UPDATE OF w"))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?)
}

/// What a new endpoint is made of.
#[derive(Debug)]
pub(super) struct New<'a> {
    pub(super) org_id: Uuid,
    pub(super) workspace_id: Uuid,
    pub(super) id: Uuid,
    pub(super) name: &'a str,
    pub(super) name_key: &'a str,
    pub(super) url: &'a str,
    pub(super) event_types: &'a [String],
    pub(super) secret_ref: &'a str,
    pub(super) position: i64,
    pub(super) owner_id: Uuid,
}

/// Adds an endpoint. `false` when the workspace has one of that name.
pub(super) async fn insert(tx: &mut TenantTx, new: &New<'_>) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO webhook_endpoints \
             (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, position, owner_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (org_id, workspace_id, name_key) DO NOTHING",
    )
    .bind(new.org_id)
    .bind(new.workspace_id)
    .bind(new.id)
    .bind(new.name)
    .bind(new.name_key)
    .bind(new.url)
    .bind(new.event_types)
    .bind(new.secret_ref)
    .bind(new.position)
    .bind(new.owner_id)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether the workspace has another endpoint of the name key.
pub(super) async fn name_taken(
    tx: &mut TenantTx,
    name_key: &str,
    but: Uuid,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM webhook_endpoints WHERE name_key = $1 AND id <> $2)",
    )
    .bind(name_key)
    .bind(but)
    .fetch_one(&mut **tx)
    .await?)
}

/// Writes `row`'s name, address, events, state and owner over the stored ones, as the next version. A state the
/// caller set (`restate`) drops the reason and, when `active`, starts a new retry window.
pub(super) async fn update(tx: &mut TenantTx, row: &Row, restate: bool) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE webhook_endpoints SET name = $2, name_key = $3, url = $4, event_types = $5, state = $6, \
             owner_id = $7, state_reason = CASE WHEN $8 THEN NULL ELSE state_reason END, \
             failing_since = CASE WHEN $8 THEN NULL ELSE failing_since END, \
             version = version + 1, updated_at = statement_timestamp() \
         WHERE id = $1",
    )
    .bind(row.id)
    .bind(&row.name)
    .bind(&row.name_key)
    .bind(&row.url)
    .bind(&row.event_types)
    .bind(&row.state)
    .bind(row.owner_id)
    .bind(restate)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Removes the endpoint; its delivery records go with it.
pub(super) async fn delete(tx: &mut TenantTx, id: Uuid) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM webhook_endpoints WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The kind of the principal `id`, when it is an active person or service principal that is a member of the
/// workspace.
pub(super) async fn member_kind(
    tx: &mut TenantTx,
    workspace_id: Uuid,
    id: Uuid,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT p.kind FROM principals p \
         JOIN workspace_members m ON m.org_id = p.org_id AND m.principal_id = p.id \
         WHERE m.workspace_id = $1 AND p.id = $2 AND p.state = 'active' AND p.kind <> 'agent'",
    )
    .bind(workspace_id)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The kind of the principal `id`.
pub(super) async fn principal_kind(tx: &mut TenantTx, id: Uuid) -> Result<String, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// One attempt to send an event.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct DeliveryRow {
    pub(super) event_id: Uuid,
    pub(super) attempt: i32,
    pub(super) status: Option<i32>,
    pub(super) duration_ms: i64,
    pub(super) at_us: i64,
}

/// Up to `limit` attempts of the endpoint `id`, newest first, after `(at, attempt, event)`.
pub(super) async fn deliveries(
    tx: &mut TenantTx,
    id: Uuid,
    after: Option<(Timestamp, Uuid, i32)>,
    limit: i64,
) -> Result<Vec<DeliveryRow>, StoreError> {
    let (at, event, attempt) = after.map_or((None, None, None), |(at, event, attempt)| {
        (Some(at.as_microsecond()), Some(event), Some(attempt))
    });
    Ok(sqlx::query_as(
        "SELECT event_id, attempt, status, duration_ms, \
             (extract(epoch FROM at) * 1000000)::bigint AS at_us \
         FROM webhook_deliveries \
         WHERE endpoint_id = $1 AND ($2::bigint IS NULL \
             OR (at, attempt, event_id) < (to_timestamp($2::bigint / 1000000.0), $4::integer, $3::uuid)) \
         ORDER BY at DESC, attempt DESC, event_id DESC LIMIT $5",
    )
    .bind(id)
    .bind(at)
    .bind(event)
    .bind(attempt)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}

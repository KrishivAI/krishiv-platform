// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the rotation of a connection's password does to the secret that holds it.
//!
//! The new value is stored as a version that waits, above the secret's current one. A task of [`super::tasks`] tries
//! it, and nothing else can read it. The transaction that ends the task settles it (`settle`): the waiting version
//! becomes the current one, or it is deleted. A direct rotation of the secret deletes it too, and so wins.

use std::pin::Pin;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, Secret};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::{Need, Right, RightsView};
use crate::context::store::Tenant;

/// What the calls of [`RotatedSecrets`] and [`SealingKey`] answer.
pub type SealFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// The secrets store, as a rotation needs it. The secrets crate has it; this crate does not depend on it.
pub trait RotatedSecrets: Send + Sync {
    /// The organization's key to store values with. It takes connections and transactions of its own, so no
    /// transaction may be open around it.
    fn key(&self, org_id: Uuid) -> SealFuture<'_, Box<dyn SealingKey>>;
}

/// A new value of a secret.
#[derive(Debug, Clone, Copy)]
pub struct NewValue<'a> {
    /// The secret's workspace.
    pub workspace_id: Uuid,
    /// The secret, a generic one.
    pub secret: Uuid,
    /// Who stores the value.
    pub by: Uuid,
    /// The value.
    pub value: &'a Secret,
}

/// A key that values are stored with.
pub trait SealingKey: Send + Sync {
    /// Stores a value as a version that waits, and answers the version's number. `None`: the key was replaced
    /// meanwhile; the caller rolls back and starts over with a new one.
    fn store<'a>(&'a self, tx: &'a mut TenantTx, new: NewValue<'a>) -> SealFuture<'a, Option<i64>>;
}

/// The version that a task tries, and the connection that it was asked for.
#[derive(Debug, Clone, Copy)]
pub(super) struct Tried {
    pub(super) secret: Uuid,
    pub(super) version: i64,
    pub(super) connection: Uuid,
    pub(super) connection_version: i64,
}

/// What became of the version that waited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Settled {
    /// It is the current one, and the ones before it are deleted.
    Kept,
    /// It is deleted; the current one is what it was.
    Dropped,
    /// It is not there: the connection or the secret was changed or deleted since the task was made.
    Changed,
}

/// Makes the version that waits the current one when it `passed` and the connection is still the one it was tried for,
/// and deletes it otherwise. The task's row may be locked already; the connection's comes before the secret's, as when a
/// rotation begins.
pub(super) async fn settle(
    conn: &mut PgConnection,
    tenant: Tenant,
    tried: Tried,
    passed: bool,
) -> Result<Settled, sqlx::Error> {
    // Locked until the transaction ends: an edit or a deletion that began before is waited for and seen, and one that
    // comes now follows the rotation.
    let connection: Option<i64> = sqlx::query_scalar(
        "SELECT version FROM connections WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR SHARE",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(tried.connection)
    .fetch_optional(&mut *conn)
    .await?;
    let same = connection == Some(tried.connection_version);
    // Every write of a version locks the secret's row, so what follows sees the last of them.
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT current_version FROM secrets WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3 FOR UPDATE",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(tried.secret)
    .fetch_optional(&mut *conn)
    .await?;
    if current.is_none_or(|current| current >= tried.version) {
        return Ok(Settled::Changed);
    }
    let kept = passed
        && same
        && sqlx::query(
            "UPDATE secrets SET current_version = $4, rotated_at = now(), updated_at = now(), version = version + 1 \
             WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3 \
             AND EXISTS (SELECT 1 FROM secret_versions v WHERE v.org_id = $1 AND v.workspace_id = $2 \
                 AND v.secret_id = $3 AND v.version = $4)",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(tried.secret)
        .bind(tried.version)
        .execute(&mut *conn)
        .await?
        .rows_affected()
            == 1;
    let deleted = sqlx::query(
        "DELETE FROM secret_versions WHERE org_id = $1 AND workspace_id = $2 AND secret_id = $3 \
         AND CASE WHEN $5 THEN version < $4 ELSE version = $4 END",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(tried.secret)
    .bind(tried.version)
    .bind(kept)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(match (kept, deleted) {
        (true, _) => Settled::Kept,
        (false, 1..) if same => Settled::Dropped,
        (false, _) => Settled::Changed,
    })
}

/// Whether a rotation of the secret has not ended yet, through this connection or another one.
pub(super) async fn is_open(
    conn: &mut PgConnection,
    tenant: Tenant,
    secret: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 \
         AND secret_id = $3 AND rotates AND state IN ('queued', 'claimed'))",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(secret)
    .fetch_one(&mut *conn)
    .await
}

/// The kind of the secret, whose row stays locked until the transaction ends.
pub(super) async fn lock_kind(
    conn: &mut PgConnection,
    tenant: Tenant,
    secret: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT secret_kind FROM secrets WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3 FOR UPDATE",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(secret)
    .fetch_optional(&mut *conn)
    .await
}

/// The names of the other connections that hold the secret, at most `most`. Only those that the caller manages: whoever
/// does not is never told which secret a connection holds, and so not that there are more.
pub(super) async fn also_with(
    conn: &mut PgConnection,
    tenant: Tenant,
    view: &dyn RightsView,
    (secret, connection): (Uuid, Uuid),
    most: usize,
) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, owner_id, name FROM connections WHERE org_id = $1 AND workspace_id = $2 AND id <> $3 \
         AND EXISTS (SELECT 1 FROM jsonb_each_text(secret_refs) r WHERE r.value = $4::uuid::text) \
         ORDER BY name_key COLLATE \"C\", id",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(connection)
    .bind(secret)
    .fetch_all(&mut *conn)
    .await?;
    let mut names = Vec::new();
    for row in &rows {
        if names.len() == most {
            break;
        }
        let right = view.connection(row.try_get("id")?, row.try_get("owner_id")?, Need::Manage);
        if right == Right::Allowed {
            names.push(row.try_get("name")?);
        }
    }
    Ok(names)
}

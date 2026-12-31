// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The computes whose engine setting names a version that a release does not have. They start on the release's engine
//! and say so; `platformd upgrade-check` prints them, so an admin can look before the upgrade.

use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use crate::engine;

/// A compute that a release's engine does not meet.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NotShipped {
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The compute.
    #[sqlx(rename = "id")]
    pub compute_id: Uuid,
    /// Its name.
    pub name: String,
    /// Its engine setting.
    pub engine_setting: String,
}

/// Every live compute of the install whose setting `shipped`, a release's one engine version, does not meet, in a
/// fixed order. A `registered` one is left out: the platform starts no engine for it. Reads only, with no holder set
/// (the `cross_org` policy).
///
/// # Errors
/// The database refused the read.
pub async fn not_shipped(store: &Store, shipped: &str) -> Result<Vec<NotShipped>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let mut rows: Vec<NotShipped> = sqlx::query_as(
        "SELECT workspace_id, id, name, engine_setting FROM computes \
         WHERE deleted_at IS NULL AND backend <> 'registered' \
         ORDER BY org_id, workspace_id, name_key, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.retain(|c| !engine::meets(shipped, &c.engine_setting));
    Ok(rows)
}

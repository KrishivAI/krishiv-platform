// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An organization with one volume, its owner and a member without a right on it.

use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

/// The volume `c.s.v` of `owner`; `outsider` is a member of its workspace without a right on it.
pub(crate) struct Owned {
    pub(crate) db: TestDb,
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) volume: Uuid,
    pub(crate) owner: Uuid,
    pub(crate) outsider: Uuid,
}

pub(crate) async fn volume() -> Result<Owned, Box<dyn std::error::Error>> {
    let db = TestDb::new().await?;
    let (org, ws, volume) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (owner, outsider) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'wslabel')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'wslabel', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    for (id, name) in [(owner, "a"), (outsider, "b")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3, $3)",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for member in [owner, outsider] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                    VALUES ($1, $2, gen_random_uuid(), 'c', 'c', 'managed', $3, $3) RETURNING id), \
              s AS (INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                    SELECT $1, $2, gen_random_uuid(), id, 's', 's', $3, $3 FROM c RETURNING id) \
         INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
         SELECT $1, $2, $4, id, 'volume', 'volume', 'v', 'v', $3, $3 FROM s",
    )
    .bind(org)
    .bind(ws)
    .bind(owner)
    .bind(volume)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Owned {
        db,
        org,
        ws,
        volume,
        owner,
        outsider,
    })
}

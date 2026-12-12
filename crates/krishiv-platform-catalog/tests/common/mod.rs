// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The volume tests' shared setup: a volume on a real Postgres and a folder store.

use std::error::Error;
use std::path::PathBuf;

use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

/// A test's answer.
pub(crate) type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with one managed volume at `w/v/1/`, versions on.
pub(crate) struct Vol {
    pub(crate) db: TestDb,
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) person: Uuid,
    pub(crate) volume: Uuid,
}

/// Makes the organization, workspace, catalog, schema and volume.
pub(crate) async fn volume() -> Result<Vol, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, person) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let volume = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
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
    .bind(person)
    .bind(volume)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
         VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(volume)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Vol {
        db,
        org,
        ws,
        person,
        volume,
    })
}

/// A folder store in a fresh temporary folder, removed on drop.
pub(crate) struct Folder {
    pub(crate) root: PathBuf,
    pub(crate) backend: FolderBackend,
}

impl Folder {
    pub(crate) fn new() -> Self {
        let root = std::env::temp_dir().join(format!("krishiv-commit-read-{}", Uuid::new_v4()));
        Self {
            backend: FolderBackend::new(&root),
            root,
        }
    }

    pub(crate) fn put(&self, key: &str, bytes: &[u8]) -> TestResult {
        let file = self.root.join(key);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, bytes)?;
        Ok(())
    }

    pub(crate) fn remove(&self, key: &str) -> TestResult {
        std::fs::remove_file(self.root.join(key))?;
        Ok(())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

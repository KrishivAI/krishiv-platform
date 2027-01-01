// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`VolumeReader`] over the catalog's names and the access decision, for the jobs that start when a file arrives.
//!
//! `READ` on a volume is decided on its path (workspace, catalog, schema, volume), so ownership, roles and grants
//! on any of them count. A volume that is not there and one the principal may not read answer the same. So it is with
//! the registered databases ([`JobVolumes::database`]), whose catalog the principal must be allowed to `USE`.

use krishiv_platform_access::decision::{Kind, Node, Outcome, Verb};
use krishiv_platform_access::read::decide_many_in;
use krishiv_platform_api::volumes::{VolumeFuture, VolumeReader, WatchedVolume};
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_catalog::names::name_key;
use krishiv_platform_catalog::volumes::VolumePath;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::ApiError;
use sqlx::Row as _;
use uuid::Uuid;

/// Who may read the volumes of a store.
#[derive(Debug, Clone)]
pub struct JobVolumes {
    store: Store,
}

/// The live volumes with their catalog and schema: a condition follows.
const VOLUMES: &str = "SELECT c.id AS catalog_id, c.owner_id AS catalog_owner, s.id AS schema_id, \
            s.owner_id AS schema_owner, o.id AS volume_id, o.owner_id AS volume_owner \
     FROM objects o \
     JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
     JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
     WHERE o.kind = 'volume' AND o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL \
       AND c.deleted_at IS NULL";

/// A volume and the nodes its `READ` is decided on.
struct Volume {
    id: Uuid,
    path: [Node; 4],
}

impl Volume {
    fn from_row(workspace_id: Uuid, row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        let node = |kind, id: Uuid, owner| Node {
            kind,
            id: id.to_string(),
            owner,
        };
        let id: Uuid = row.try_get("volume_id")?;
        Ok(Self {
            id,
            path: [
                node(Kind::Workspace, workspace_id, None),
                node(
                    Kind::Catalog,
                    row.try_get("catalog_id")?,
                    Some(row.try_get("catalog_owner")?),
                ),
                node(
                    Kind::Schema,
                    row.try_get("schema_id")?,
                    Some(row.try_get("schema_owner")?),
                ),
                node(Kind::Volume, id, Some(row.try_get("volume_owner")?)),
            ],
        })
    }
}

fn failed(error: sqlx::Error) -> ApiError {
    store_error(StoreError::Database(error))
}

async fn may(
    tx: &mut TenantTx,
    caller: &Caller,
    workspace_id: Uuid,
    verb: Verb,
    path: &[Node],
) -> Result<bool, ApiError> {
    let decided = decide_many_in(tx, workspace_id, caller.principal_id, verb, &[path])
        .await
        .map_err(store_error)?;
    Ok(decided
        .first()
        .is_some_and(|decision| matches!(decision.outcome, Outcome::Allowed)))
}

impl JobVolumes {
    /// Over `store`.
    #[must_use]
    pub const fn new(store: Store) -> Self {
        Self { store }
    }

    async fn find(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        path: &str,
    ) -> Result<Option<WatchedVolume>, ApiError> {
        let Ok(path) = VolumePath::parse(path) else {
            return Ok(None);
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{VOLUMES} AND c.name_key = $1 AND s.name_key = $2 AND o.name_key = $3"
        )))
        .bind(&path.catalog.key)
        .bind(&path.schema.key)
        .bind(&path.volume.key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let Some(row) = row else { return Ok(None) };
        let volume = Volume::from_row(workspace_id, &row).map_err(failed)?;
        Ok(may(&mut tx, caller, workspace_id, Verb::Read, &volume.path)
            .await?
            .then(|| WatchedVolume {
                volume_id: volume.id,
                prefix: path
                    .file
                    .as_ref()
                    .map(|folder| folder.as_str().to_owned())
                    .unwrap_or_default(),
            }))
    }

    async fn readable(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
    ) -> Result<bool, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("{VOLUMES} AND o.id = $1")))
            .bind(volume_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(failed)?;
        let Some(row) = row else { return Ok(false) };
        let volume = Volume::from_row(workspace_id, &row).map_err(failed)?;
        may(&mut tx, caller, workspace_id, Verb::Read, &volume.path).await
    }

    /// The id and the stored name of the registered database `catalog`; `None` when there is none, or the principal may
    /// not use it. Its tables are decided on when an engine opens one.
    ///
    /// # Errors
    /// The store's failure.
    pub(crate) async fn database(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        catalog: &str,
    ) -> Result<Option<(Uuid, String)>, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let found: Option<(Uuid, String, Uuid)> = sqlx::query_as(
            "SELECT id, name, owner_id FROM catalogs \
             WHERE org_id = $1 AND workspace_id = $2 AND name_key = $3 AND kind = 'foreign' \
               AND deleted_at IS NULL",
        )
        .bind(caller.org_id)
        .bind(workspace_id)
        .bind(name_key(catalog))
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let Some((id, name, owner)) = found else {
            return Ok(None);
        };
        let node = |kind, id: Uuid, owner| Node {
            kind,
            id: id.to_string(),
            owner,
        };
        let path = [
            node(Kind::Workspace, workspace_id, None),
            node(Kind::Catalog, id, Some(owner)),
        ];
        Ok(may(&mut tx, caller, workspace_id, Verb::Use, &path)
            .await?
            .then_some((id, name)))
    }
}

impl VolumeReader for JobVolumes {
    fn resolve<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        path: &'a str,
    ) -> VolumeFuture<'a, Option<WatchedVolume>> {
        Box::pin(self.find(caller, workspace_id, path))
    }

    fn may_read<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
    ) -> VolumeFuture<'a, bool> {
        Box::pin(self.readable(caller, workspace_id, volume_id))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use krishiv_platform_testkit::TestDb;

    use super::*;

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

    #[tokio::test]
    async fn the_owner_reads_the_volume_and_nobody_else_learns_that_it_is_there()
    -> Result<(), Box<dyn std::error::Error>> {
        let Owned {
            db,
            org,
            ws,
            volume,
            owner,
            outsider,
        } = volume().await?;
        let volumes = JobVolumes::new(db.store.clone());
        let caller = |principal_id| Caller {
            org_id: org,
            principal_id,
        };
        let (owner, outsider) = (caller(owner), caller(outsider));
        for (path, prefix) in [
            ("/Volumes/c/s/v", ""),
            ("/Volumes/C/S/V/in/day/", "in/day"),
            ("vol://c.s.v/in", "in"),
        ] {
            let found = volumes.resolve(&owner, ws, path).await?;
            let want = WatchedVolume {
                volume_id: volume,
                prefix: prefix.to_owned(),
            };
            assert_eq!(found, Some(want), "{path}");
            assert_eq!(volumes.resolve(&outsider, ws, path).await?, None, "{path}");
        }
        for path in ["/Volumes/c/s/w", "s3://bucket/in", "/Volumes/c/s/v/../x"] {
            assert_eq!(volumes.resolve(&owner, ws, path).await?, None, "{path}");
        }
        assert!(volumes.may_read(&owner, ws, volume).await?);
        assert!(!volumes.may_read(&outsider, ws, volume).await?);
        assert!(!volumes.may_read(&owner, ws, Uuid::new_v4()).await?);
        Ok(())
    }
    #[tokio::test]
    async fn a_database_is_found_by_who_may_use_it_and_a_managed_catalog_is_none()
    -> Result<(), Box<dyn std::error::Error>> {
        let Owned {
            db,
            org,
            ws,
            owner,
            outsider,
            ..
        } = volume().await?;
        let (connection, crm) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, owner_id, database_identity, \
                                      created_by) VALUES ($1, $2, $4, 'shop', 'shop', 'postgres', $3, 'db:5432/shop', $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(owner)
        .bind(connection)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, created_by, \
                                   options) \
             VALUES ($1, $2, $5, 'Crm', 'crm', 'foreign', $4, $3, $3, '{\"database\": \"shop\"}')",
        )
        .bind(org)
        .bind(ws)
        .bind(owner)
        .bind(connection)
        .bind(crm)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let volumes = JobVolumes::new(db.store.clone());
        let caller = |principal_id| Caller {
            org_id: org,
            principal_id,
        };
        let (owner, outsider) = (caller(owner), caller(outsider));
        let found = volumes.database(&owner, ws, "CRM").await?;
        assert_eq!(found, Some((crm, "Crm".to_owned())));
        assert_eq!(volumes.database(&outsider, ws, "crm").await?, None);
        for other in ["c", "nothing"] {
            assert_eq!(volumes.database(&owner, ws, other).await?, None, "{other}");
        }
        Ok(())
    }
}

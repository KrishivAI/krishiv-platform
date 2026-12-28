// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The default catalogs of a workspace (`catalog.md` section 4.1): `<workspace>` with its schema `shared`, `users`,
//! `admin`, and `system` with its hidden schema `__workspace` and that schema's hidden volumes
//! ([`crate::volumes::hidden`]). A new workspace gets them in the transaction that makes it
//! ([`create_default_catalogs`]); a workspace that lacks some gets them from [`Backfill`].

use std::time::Duration;

use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::names::name_key;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::iceberg::store::Writer;
use crate::volumes::create::insert_workspace_volumes;
use crate::volumes::hidden::WORKSPACE_VOLUMES;

/// The schema made in the workspace's default catalog.
pub const SHARED_SCHEMA: &str = "shared";
/// The hidden schema of the `system` catalog.
pub const HIDDEN_WORKSPACE_SCHEMA: &str = "__workspace";

/// How often the backfill looks.
const PERIOD: Duration = Duration::from_secs(300);
/// The workspaces one listing reads.
const BATCH: i64 = 100;

/// The workspace whose default catalogs are made.
#[derive(Debug, Clone, Copy)]
pub struct Workspace<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The workspace's name, which its default catalog takes.
    pub name: &'a str,
    /// The owner of the catalogs and schemas, and who made them.
    pub owner_id: Uuid,
}

/// Makes the default catalogs and hidden volumes the workspace lacks, and says how many catalogs it made. `conn` is a transaction of that
/// workspace; the caller commits it.
///
/// A default is left out when the workspace has had it (a catalog with its role, dropped or not) or when a live
/// catalog already has its name: that catalog is left as it is, and nothing is put into it.
///
/// # Errors
/// A statement failed. The caller rolls back.
pub async fn create_default_catalogs(
    conn: &mut PgConnection,
    workspace: Workspace<'_>,
) -> Result<u32, sqlx::Error> {
    // `users`, `admin` and `system` are reserved against every other catalog, so they are not checked here; a
    // workspace's name is already a catalog name.
    let defaults = [
        ("workspace", workspace.name, "managed", Some(SHARED_SCHEMA)),
        ("users", "users", "managed", None),
        ("admin", "admin", "managed", None),
        ("system", "system", "system", Some(HIDDEN_WORKSPACE_SCHEMA)),
    ];
    let mut made = 0;
    for (role, name, kind, schema) in defaults {
        // No conflict target: a clash on the role or on the name inserts nothing and leaves the transaction usable.
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $8 \
             WHERE NOT EXISTS (SELECT 1 FROM catalogs WHERE org_id = $1 AND workspace_id = $2 AND role = $7) \
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(workspace.org_id)
        .bind(workspace.workspace_id)
        .bind(Uuid::now_v7())
        .bind(name)
        .bind(name_key(name))
        .bind(kind)
        .bind(role)
        .bind(workspace.owner_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(catalog) = inserted else {
            continue;
        };
        made += 1;
        if let Some(schema) = schema {
            sqlx::query(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 VALUES ($1, $2, $3, $4, $5, $5, $6, $6)",
            )
            .bind(workspace.org_id)
            .bind(workspace.workspace_id)
            .bind(Uuid::now_v7())
            .bind(catalog)
            .bind(schema)
            .bind(workspace.owner_id)
            .execute(&mut *conn)
            .await?;
        }
    }
    make_hidden_volumes(conn, workspace).await?;
    Ok(made)
}

/// The hidden volumes the hidden schema of the workspace's live `system` catalog lacks; nothing without one.
async fn make_hidden_volumes(
    conn: &mut PgConnection,
    workspace: Workspace<'_>,
) -> Result<(), sqlx::Error> {
    // The lock holds a drop of the schema off until the transaction ends.
    let schema: Option<Uuid> = sqlx::query_scalar(
        "SELECT s.id FROM schemas s \
         JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.name_key = $3 AND s.deleted_at IS NULL \
             AND c.role = 'system' AND c.deleted_at IS NULL \
         FOR SHARE OF s",
    )
    .bind(workspace.org_id)
    .bind(workspace.workspace_id)
    .bind(HIDDEN_WORKSPACE_SCHEMA)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(schema) = schema {
        let writer = Writer {
            org_id: workspace.org_id,
            workspace_id: workspace.workspace_id,
            principal: workspace.owner_id,
        };
        insert_workspace_volumes(conn, writer, schema).await?;
    }
    Ok(())
}

/// The workspaces, in every organization, that lack a default or a hidden volume they can be given, after the last
/// one listed. The
/// owner is the person who made the workspace, or without an active one the organization's first admin.
const MISSING: &str = "\
    SELECT w.org_id, w.id, w.name, coalesce(( \
        SELECT c.id FROM principals c WHERE c.org_id = w.org_id AND c.id = w.created_by \
            AND c.state <> 'deactivated'), ( \
        SELECT b.principal_id FROM org_role_bindings b \
        JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id AND p.state <> 'deactivated' \
        WHERE b.org_id = w.org_id AND b.role = 'org_admin' \
        ORDER BY p.created_at, p.id LIMIT 1)) \
    FROM workspaces w \
    WHERE w.deleted_at IS NULL AND (w.org_id, w.id) > ($1, $2) AND (EXISTS ( \
        SELECT 1 FROM (VALUES ('workspace', w.name_key), ('users', 'users'), ('admin', 'admin'), \
                              ('system', 'system')) AS d (role, name_key) \
        WHERE NOT EXISTS (SELECT 1 FROM catalogs c WHERE c.org_id = w.org_id AND c.workspace_id = w.id \
            AND (c.role = d.role OR (c.name_key = d.name_key AND c.deleted_at IS NULL)))) \
    OR EXISTS ( \
        SELECT 1 FROM catalogs c \
        JOIN schemas s ON s.org_id = c.org_id AND s.workspace_id = c.workspace_id AND s.catalog_id = c.id \
            AND s.name_key = $5 AND s.deleted_at IS NULL \
        CROSS JOIN unnest($4::text[]) AS v (name_key) \
        WHERE c.org_id = w.org_id AND c.workspace_id = w.id AND c.role = 'system' AND c.deleted_at IS NULL \
            AND NOT EXISTS (SELECT 1 FROM objects o WHERE o.org_id = c.org_id AND o.workspace_id = c.workspace_id \
                AND o.schema_id = s.id AND o.ns_class = 'volume' AND o.name_key = v.name_key \
                AND o.deleted_at IS NULL))) \
    ORDER BY w.org_id, w.id LIMIT $3";

/// Makes the default catalogs that are missing. Any number of processes may run it at once.
#[derive(Debug, Clone)]
pub struct Backfill {
    store: Store,
}

/// What a pass did.
#[derive(Debug, Default)]
pub struct Filled {
    /// The catalogs made.
    pub made: u32,
    /// The workspaces nothing could be made for, each with why; the next pass tries again.
    pub failed: Vec<(Uuid, StoreError)>,
}

impl Backfill {
    /// Over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    /// Makes everything missing now.
    ///
    /// # Errors
    /// The list of workspaces could not be read.
    pub async fn pass(&self) -> Result<Filled, StoreError> {
        let mut filled = Filled::default();
        let mut after = (Uuid::nil(), Uuid::nil());
        loop {
            let mut tx = self.store.cross_organization().await?;
            let missing: Vec<(Uuid, Uuid, String, Option<Uuid>)> = sqlx::query_as(MISSING)
                .bind(after.0)
                .bind(after.1)
                .bind(BATCH)
                .bind(WORKSPACE_VOLUMES.map(|volume| volume.name))
                .bind(HIDDEN_WORKSPACE_SCHEMA)
                .fetch_all(&mut *tx)
                .await?;
            tx.rollback().await?;
            let Some(last) = missing.last() else {
                return Ok(filled);
            };
            after = (last.0, last.1);
            for (org_id, workspace_id, name, owner) in missing {
                // Nobody to own them yet.
                let Some(owner_id) = owner else {
                    continue;
                };
                let workspace = Workspace {
                    org_id,
                    workspace_id,
                    name: &name,
                    owner_id,
                };
                match self.fill(workspace).await {
                    Ok(made) => filled.made += made,
                    Err(e) => filled.failed.push((workspace_id, e)),
                }
            }
        }
    }

    async fn fill(&self, workspace: Workspace<'_>) -> Result<u32, StoreError> {
        let mut tx = self
            .store
            .workspace(workspace.org_id, workspace.workspace_id)
            .await?;
        // The listing is from an earlier transaction: the workspace may have been deleted or renamed since. The lock
        // holds both off until this one ends.
        let name: Option<String> = sqlx::query_scalar(
            "SELECT name FROM workspaces WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
        )
        .bind(workspace.org_id)
        .bind(workspace.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(name) = name else {
            return Ok(0);
        };
        // So may the owner have been deactivated: locked, as a person's schema locks its owner.
        let owner: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM principals WHERE org_id = $1 AND id = $2 AND state <> 'deactivated' FOR SHARE",
        )
        .bind(workspace.org_id)
        .bind(workspace.owner_id)
        .fetch_optional(&mut *tx)
        .await?;
        if owner.is_none() {
            // The next pass picks another.
            return Ok(0);
        }
        let workspace = Workspace {
            name: &name,
            ..workspace
        };
        let made = create_default_catalogs(&mut tx, workspace).await?;
        tx.commit().await?;
        Ok(made)
    }

    /// Passes every five minutes until dropped, the first one at once; each pass or workspace that fails is
    /// reported.
    pub async fn run(&self, mut report: impl FnMut(&StoreError) + Send) {
        loop {
            match self.pass().await {
                Ok(filled) => filled.failed.iter().for_each(|(_, e)| report(e)),
                Err(e) => report(&e),
            }
            tokio::time::sleep(PERIOD).await;
        }
    }
}

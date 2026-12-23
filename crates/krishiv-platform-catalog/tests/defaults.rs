// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's default catalogs on a real Postgres (`catalog.md` section 4.1).

use std::error::Error;

use krishiv_platform_api::catalog_names::{CatalogNames, WorkspaceMade};
use krishiv_platform_catalog::OWNED_KINDS;
use krishiv_platform_catalog::defaults::{Backfill, Workspace, create_default_catalogs};
use krishiv_platform_catalog::volumes::hidden::WORKSPACE_VOLUMES;
use krishiv_platform_catalog::workspace_names::WorkspaceNames;
use krishiv_platform_store::owned;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Clone, Copy)]
struct Ws {
    org: Uuid,
    ws: Uuid,
    owner: Uuid,
}

impl Ws {
    fn named(self, name: &str) -> Workspace<'_> {
        Workspace {
            org_id: self.org,
            workspace_id: self.ws,
            name,
            owner_id: self.owner,
        }
    }
}

/// A new organization.
async fn organization(db: &TestDb) -> Result<Uuid, Box<dyn Error>> {
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(org.to_string())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(org)
}

/// A workspace of `org` called `name`, made by nobody in particular, with no catalogs.
async fn workspace(db: &TestDb, org: Uuid, name: &str) -> Result<Ws, Box<dyn Error>> {
    let (ws, owner) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $3, lower($3), $4, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ws { org, ws, owner })
}

/// An organization admin of `org`.
async fn org_admin(db: &TestDb, org: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
    )
    .bind(org)
    .bind(id)
    .bind(id.to_string())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(org)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn create(db: &TestDb, w: Ws, name: &str) -> Result<u32, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let made = create_default_catalogs(&mut tx, w.named(name)).await?;
    tx.commit().await?;
    Ok(made)
}

/// `(catalog, kind, role, owner, its schemas)`, by name key.
async fn catalogs(
    db: &TestDb,
    w: Ws,
) -> Result<Vec<(String, String, String, Uuid, String)>, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_as(
        "SELECT c.name, c.kind, coalesce(c.role, ''), c.owner_id, \
                coalesce(string_agg(s.name, ',' ORDER BY s.name), '') \
         FROM catalogs c LEFT JOIN schemas s \
           ON s.org_id = c.org_id AND s.workspace_id = c.workspace_id AND s.catalog_id = c.id \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.deleted_at IS NULL \
         GROUP BY c.org_id, c.workspace_id, c.id ORDER BY c.name_key",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_all(&mut *tx)
    .await?;
    Ok(rows)
}

fn row(
    name: &str,
    kind: &str,
    role: &str,
    owner: Uuid,
    schemas: &str,
) -> (String, String, String, Uuid, String) {
    let text = str::to_owned;
    (text(name), text(kind), text(role), owner, text(schemas))
}

/// The live volumes of the workspace with their folders' last level under the workspace.
async fn volumes(db: &TestDb, w: Ws) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT o.name, v.location = 'o/' || $1::text || '/w/' || $2::text || '/v/' || o.id::text || '/' \
         FROM objects o JOIN volumes v \
           ON v.org_id = o.org_id AND v.workspace_id = o.workspace_id AND v.object_id = o.id \
         WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.deleted_at IS NULL ORDER BY o.name",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_all(&mut *tx)
    .await?;
    assert!(rows.iter().all(|(_, in_place)| *in_place), "{rows:?}");
    Ok(rows.into_iter().map(|(name, _)| name).collect())
}

fn hidden_volumes() -> Vec<String> {
    let mut names: Vec<String> = WORKSPACE_VOLUMES
        .iter()
        .map(|volume| volume.name.to_owned())
        .collect();
    names.sort();
    names
}

fn all_four(owner: Uuid) -> Vec<(String, String, String, Uuid, String)> {
    vec![
        row("Acme", "managed", "workspace", owner, "shared"),
        row("admin", "managed", "admin", owner, ""),
        row("system", "system", "system", owner, "__workspace"),
        row("users", "managed", "users", owner, ""),
    ]
}

#[tokio::test]
async fn a_new_workspace_gets_the_four_catalogs_and_their_schemas() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, organization(&db).await?, "Acme").await?;

    // Made only with the caller's commit.
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    assert_eq!(create_default_catalogs(&mut tx, w.named("Acme")).await?, 4);
    tx.rollback().await?;
    assert_eq!(catalogs(&db, w).await?, vec![]);

    assert_eq!(create(&db, w, "Acme").await?, 4);
    assert_eq!(catalogs(&db, w).await?, all_four(w.owner));
    assert_eq!(volumes(&db, w).await?, hidden_volumes());
    assert_eq!(create(&db, w, "Acme").await?, 0);
    assert_eq!(catalogs(&db, w).await?, all_four(w.owner));
    assert_eq!(volumes(&db, w).await?, hidden_volumes());
    Ok(())
}

#[tokio::test]
async fn the_hidden_schema_and_volumes_are_not_among_what_a_person_owns() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, organization(&db).await?, "Acme").await?;
    create(&db, w, "Acme").await?;

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let held = owned::owned(&mut tx, OWNED_KINDS, w.org, w.ws, w.owner).await?;
    let mut names: Vec<&str> = held.iter().map(|one| one.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Acme", "admin", "shared", "system", "users"]);
    let to = Uuid::new_v4();
    let moved = owned::reassign(&mut tx, OWNED_KINDS, w.org, w.ws, w.owner, to).await?;
    assert_eq!(moved, held);
    Ok(())
}

#[tokio::test]
async fn a_dropped_default_is_not_made_again_and_a_taken_name_is_left_alone() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, organization(&db).await?, "Acme").await?;

    // A catalog a person made under one of the names.
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'ADMIN', 'admin', 'managed', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(Uuid::new_v4())
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    assert_eq!(create(&db, w, "Acme").await?, 3);
    assert_eq!(
        catalogs(&db, w).await?[1],
        row("ADMIN", "managed", "", w.owner, "")
    );

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "UPDATE catalogs SET deleted_at = now(), purge_after = now() WHERE role = 'workspace'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(create(&db, w, "Acme").await?, 0);
    let left = Backfill::new(db.store.clone()).pass().await?;
    assert_eq!((left.made, left.failed.len()), (0, 0));
    Ok(())
}

#[tokio::test]
async fn the_hook_writes_as_the_workspace_and_leaves_the_transaction_as_it_was() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, organization(&db).await?, "Acme").await?;
    let mut tx = db.store.organization(w.org).await?;
    let made = WorkspaceMade {
        org_id: w.org,
        workspace_id: w.ws,
        name: "Acme",
        owner_id: w.owner,
    };
    WorkspaceNames
        .made(&mut tx, made)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let scope: String =
        sqlx::query_scalar("SELECT coalesce(current_setting('krishiv.workspace_id', true), '')")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(scope, "");
    tx.commit().await?;
    assert_eq!(catalogs(&db, w).await?, all_four(w.owner));
    Ok(())
}

#[tokio::test]
async fn the_backfill_gives_existing_workspaces_their_catalogs() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    let w = workspace(&db, org, "Acme").await?;
    let backfill = Backfill::new(db.store.clone());

    // With nobody to own them, nothing is made.
    let filled = backfill.pass().await?;
    assert_eq!((filled.made, filled.failed.len()), (0, 0));

    // Nobody is named as the workspace's maker, so the organization's admin owns them.
    let owner = org_admin(&db, org).await?;
    let filled = backfill.pass().await?;
    assert_eq!((filled.made, filled.failed.len()), (4, 0));
    assert_eq!(catalogs(&db, w).await?, all_four(owner));

    let filled = backfill.pass().await?;
    assert_eq!((filled.made, filled.failed.len()), (0, 0));

    // A workspace that has its catalogs and not all the hidden volumes gets the ones it lacks.
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "UPDATE objects SET deleted_at = now(), purge_after = now() WHERE name = '__system_logs'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let filled = backfill.pass().await?;
    assert_eq!((filled.made, filled.failed.len()), (0, 0));
    assert_eq!(volumes(&db, w).await?, hidden_volumes());
    Ok(())
}

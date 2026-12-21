// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Making volumes on a real Postgres: the rows, the location, the name space and the refusals.

use std::collections::BTreeMap;
use std::error::Error;

use uuid::Uuid;

use krishiv_platform_catalog::iceberg::store::{self, CatalogRow, SchemaRow, Writer};
use krishiv_platform_catalog::volumes::create::{
    CreateVolumeError, create_volume, create_workspace_volumes,
};
use krishiv_platform_catalog::volumes::files::volume_at;
use krishiv_platform_catalog::volumes::hidden::{WORKSPACE_SCHEMA, WORKSPACE_VOLUMES};
use krishiv_platform_testkit::TestDb;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization with one workspace, a managed catalog `acme` and its schema `raw`.
struct Ws {
    db: TestDb,
    writer: Writer,
    catalog: CatalogRow,
    schema: SchemaRow,
}

async fn workspace() -> Result<Ws, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let writer = Writer {
        org_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        principal: Uuid::new_v4(),
    };
    let mut tx = db.store.organization(writer.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(writer.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(writer.workspace_id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(writer.workspace_id.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db
        .store
        .workspace(writer.org_id, writer.workspace_id)
        .await?;
    let catalog = store::create_managed_catalog(&mut tx, writer, "acme").await?;
    let schema = store::create_schema(&mut tx, writer, &catalog, "raw", BTreeMap::new()).await?;
    tx.commit().await?;
    Ok(Ws {
        db,
        writer,
        catalog,
        schema,
    })
}

#[tokio::test]
async fn a_new_volume_is_found_with_its_location_under_the_catalog() -> TestResult {
    let w = workspace().await?;
    let mut tx =
        w.db.store
            .workspace(w.writer.org_id, w.writer.workspace_id)
            .await?;
    let made = create_volume(&mut tx, w.writer, &w.catalog, &w.schema, "Files", true).await?;
    let expected = format!(
        "o/{}/w/{}/c/{}/v/{}/",
        w.writer.org_id, w.writer.workspace_id, w.catalog.id, made.id
    );
    assert_eq!(made.location, expected);
    let found = volume_at(&mut tx, made.id).await?.ok_or("not found")?;
    assert_eq!(found.location, expected);
    assert_eq!(found.schema_id, w.schema.id);
    assert_eq!(found.volume_owner, w.writer.principal);
    let versions: bool = sqlx::query_scalar("SELECT versions FROM volumes WHERE object_id = $1")
        .bind(made.id)
        .fetch_one(&mut *tx)
        .await?;
    assert!(versions);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_personal_schema_puts_the_volume_under_its_person() -> TestResult {
    let w = workspace().await?;
    let person = w.writer.principal;
    let mut tx =
        w.db.store
            .workspace(w.writer.org_id, w.writer.workspace_id)
            .await?;
    let schema = SchemaRow {
        personal_of: Some(person),
        ..w.schema.clone()
    };
    let made = create_volume(&mut tx, w.writer, &w.catalog, &schema, "files", false).await?;
    assert_eq!(
        made.location,
        format!(
            "o/{}/w/{}/users/{person}/v/{}/",
            w.writer.org_id, w.writer.workspace_id, made.id
        )
    );
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_taken_name_is_refused_whatever_its_case() -> TestResult {
    let w = workspace().await?;
    let mut tx =
        w.db.store
            .workspace(w.writer.org_id, w.writer.workspace_id)
            .await?;
    create_volume(&mut tx, w.writer, &w.catalog, &w.schema, "raw_files", true).await?;
    let again = create_volume(&mut tx, w.writer, &w.catalog, &w.schema, "RAW_FILES", true).await;
    assert!(
        matches!(again, Err(CreateVolumeError::Exists(ref n)) if n == "acme.raw.RAW_FILES"),
        "{again:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_reserved_name_another_catalog_kind_and_a_dropped_schema_are_refused() -> TestResult {
    let w = workspace().await?;
    let mut tx =
        w.db.store
            .workspace(w.writer.org_id, w.writer.workspace_id)
            .await?;
    let reserved = create_volume(&mut tx, w.writer, &w.catalog, &w.schema, "__x", true).await;
    assert!(
        matches!(reserved, Err(CreateVolumeError::BadName(_))),
        "{reserved:?}"
    );
    let system = CatalogRow {
        id: Uuid::new_v4(),
        kind: "system".to_owned(),
        ..w.catalog.clone()
    };
    let of_system = SchemaRow {
        catalog_id: system.id,
        ..w.schema.clone()
    };
    let other = create_volume(&mut tx, w.writer, &w.catalog, &of_system, "v", true).await;
    assert!(
        matches!(other, Err(CreateVolumeError::NoSuchSchema(_))),
        "{other:?}"
    );
    let refused = create_volume(&mut tx, w.writer, &system, &of_system, "v", true).await;
    assert!(
        matches!(refused, Err(CreateVolumeError::NotManaged(_))),
        "{refused:?}"
    );
    sqlx::query("UPDATE schemas SET deleted_at = now(), purge_after = now() WHERE id = $1")
        .bind(w.schema.id)
        .execute(&mut *tx)
        .await?;
    let gone = create_volume(&mut tx, w.writer, &w.catalog, &w.schema, "v", true).await;
    assert!(
        matches!(gone, Err(CreateVolumeError::NoSuchSchema(_))),
        "{gone:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_hidden_volumes_are_made_once_and_are_not_visible() -> TestResult {
    let w = workspace().await?;
    let mut tx =
        w.db.store
            .workspace(w.writer.org_id, w.writer.workspace_id)
            .await?;
    let system: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'system', 'system', 'system', 'system', $3, $3) RETURNING id",
    )
    .bind(w.writer.org_id)
    .bind(w.writer.workspace_id)
    .bind(w.writer.principal)
    .fetch_one(&mut *tx)
    .await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
    )
    .bind(w.writer.org_id)
    .bind(w.writer.workspace_id)
    .bind(system)
    .bind(WORKSPACE_SCHEMA)
    .bind(w.writer.principal)
    .fetch_one(&mut *tx)
    .await?;
    let hidden = SchemaRow {
        id,
        catalog_id: system,
        name: WORKSPACE_SCHEMA.to_owned(),
        name_key: WORKSPACE_SCHEMA.to_owned(),
        ..w.schema.clone()
    };
    let listed = create_workspace_volumes(&mut tx, w.writer, &w.schema).await;
    assert!(
        matches!(listed, Err(CreateVolumeError::NotHiddenSchema(_))),
        "{listed:?}"
    );
    let elsewhere = SchemaRow {
        catalog_id: w.catalog.id,
        ..hidden.clone()
    };
    let refused = create_workspace_volumes(&mut tx, w.writer, &elsewhere).await;
    assert!(
        matches!(refused, Err(CreateVolumeError::NotHiddenSchema(_))),
        "{refused:?}"
    );
    let made = create_workspace_volumes(&mut tx, w.writer, &hidden).await?;
    let names: Vec<&str> = made.iter().map(|v| v.name.as_str()).collect();
    let expected: Vec<&str> = WORKSPACE_VOLUMES.iter().map(|v| v.name).collect();
    assert_eq!(names, expected);
    for volume in &made {
        assert_eq!(
            volume.location,
            format!(
                "o/{}/w/{}/v/{}/",
                w.writer.org_id, w.writer.workspace_id, volume.id
            )
        );
        assert!(volume_at(&mut tx, volume.id).await?.is_none());
    }
    assert!(
        create_workspace_volumes(&mut tx, w.writer, &hidden)
            .await?
            .is_empty()
    );
    tx.commit().await?;
    Ok(())
}

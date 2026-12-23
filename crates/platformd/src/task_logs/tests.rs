// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The logs in a folder store, with the hidden volume in a real Postgres.

use std::collections::BTreeMap;
use std::error::Error;

use krishiv_platform_catalog::iceberg::store::{self, SchemaRow, Writer};
use krishiv_platform_catalog::volumes::create::create_workspace_volumes;
use krishiv_platform_jobs::scheduler::AttemptKey;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

use super::*;

type TestResult = Result<(), Box<dyn Error>>;

async fn workspace(db: &TestDb) -> Result<Writer, Box<dyn Error>> {
    let writer = Writer {
        org_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        principal: Uuid::new_v4(),
    };
    let label = writer.workspace_id.to_string();
    let mut tx = db.store.organization(writer.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', $1::text)")
        .bind(writer.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(writer)
}

/// Makes the workspace's hidden volumes, as its creation will; answers the folder of `__system_logs`.
async fn hidden_volumes(db: &TestDb, writer: Writer) -> Result<String, Box<dyn Error>> {
    let mut tx = db
        .store
        .workspace(writer.org_id, writer.workspace_id)
        .await?;
    let acme = store::create_managed_catalog(&mut tx, writer, "acme").await?;
    let raw = store::create_schema(&mut tx, writer, &acme, "raw", BTreeMap::new()).await?;
    let catalog_id: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'system', 'system', 'system', 'system', $3, $3) RETURNING id",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(writer.principal)
    .fetch_one(&mut *tx)
    .await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5) RETURNING id",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(catalog_id)
    .bind(WORKSPACE_SCHEMA)
    .bind(writer.principal)
    .fetch_one(&mut *tx)
    .await?;
    let hidden = SchemaRow {
        id,
        catalog_id,
        name: WORKSPACE_SCHEMA.to_owned(),
        name_key: WORKSPACE_SCHEMA.to_owned(),
        ..raw
    };
    let made = create_workspace_volumes(&mut tx, writer, &hidden).await?;
    tx.commit().await?;
    Ok(made
        .into_iter()
        .find(|volume| volume.name == SYSTEM_LOGS)
        .ok_or("no volume for the logs")?
        .location)
}

fn key(writer: Writer, attempt: u32) -> LogKey {
    LogKey {
        holder: Holder {
            org_id: writer.org_id,
            workspace_id: writer.workspace_id,
        },
        attempt: AttemptKey {
            run_id: Uuid::new_v4(),
            task_key: "load".to_owned(),
            repair_pass: 0,
            attempt,
        },
    }
}

#[tokio::test]
async fn a_log_lies_in_the_workspaces_own_volume_and_no_chunk_is_written_twice() -> TestResult {
    let db = TestDb::new().await?;
    let root = tempfile::tempdir()?;
    let logs = VolumeLogs {
        store: db.store.clone(),
        files: Files::Folder(FolderBackend::new(root.path())),
        folders: Mutex::default(),
        told: AtomicBool::new(false),
    };
    let (one, two) = (workspace(&db).await?, workspace(&db).await?);
    let first = key(one, 1);

    // Before its volumes are made a workspace reads as empty and refuses a write; the miss is not remembered.
    assert!(logs.chunks(&first).await?.is_empty());
    assert!(logs.write(&first, 0, b"a\n".to_vec()).await.is_err());
    let folder = hidden_volumes(&db, one).await?;

    assert_eq!(
        logs.write(&first, 0, b"a\n".to_vec()).await?,
        Wrote::Written
    );
    assert_eq!(
        logs.write(&first, 2, b"bcd\n".to_vec()).await?,
        Wrote::Written
    );
    assert_eq!(
        logs.write(&first, 0, b"other\n".to_vec()).await?,
        Wrote::Exists
    );
    assert_eq!(
        logs.chunks(&first).await?,
        [Chunk { start: 0, size: 2 }, Chunk { start: 2, size: 4 }]
    );
    assert_eq!(logs.read(&first, 0).await?, b"a\n");
    let stored = root.path().join(format!(
        "{folder}jobs/{}/load/0-1/00000000000000000002",
        first.attempt.run_id
    ));
    assert_eq!(std::fs::read(stored)?, b"bcd\n");

    // Another attempt of the run has a log of its own.
    let mut second = first.clone();
    second.attempt.attempt = 2;
    assert!(logs.chunks(&second).await?.is_empty());

    // The same run asked for as another workspace's is not found, before and after that workspace has volumes.
    let foreign = LogKey {
        holder: key(two, 1).holder,
        attempt: first.attempt.clone(),
    };
    assert!(logs.chunks(&foreign).await?.is_empty());
    hidden_volumes(&db, two).await?;
    assert!(logs.chunks(&foreign).await?.is_empty());
    assert!(logs.read(&foreign, 0).await.is_err());
    Ok(())
}

#[test]
fn names_sort_as_offsets_and_only_the_writers_names_are_read() {
    let names: Vec<String> = [0, 9, 10, u64::MAX]
        .iter()
        .map(|n| chunk_path("f/", *n))
        .collect();
    assert!(names.is_sorted(), "{names:?}");
    for (name, start) in [
        ("00000000000000000010", Some(10)),
        ("18446744073709551615", Some(u64::MAX)),
        ("99999999999999999999", None),
        ("+0000000000000000010", None),
        ("10", None),
        ("00000000000000000010/x", None),
    ] {
        assert_eq!(start_of(name), start, "{name}");
    }
}

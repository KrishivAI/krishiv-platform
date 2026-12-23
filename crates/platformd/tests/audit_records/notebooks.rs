// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The sessions and kernels of notebooks.

use krishiv_platform_types::{FileId, KernelId, NotebookSessionId, PlatformId as _};
use serde_json::json;
use uuid::Uuid;

use super::{Area, Run, TestResult, World, computes, leaves_its_records, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "notebooks",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 4] = [
    "create_notebook_session",
    "delete_notebook_session",
    "stop_kernel",
    "switch_notebook_compute",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 2] = [
    // `404` for a session that is not the caller's; else only an error of ours.
    "delete_notebook_session",
    // `404` for a kernel that the caller may not stop; else only an error of ours.
    "stop_kernel",
];

/// Opens, switches and ends a notebook session, and stops a kernel of it.
async fn walk(run: &mut Run<'_>) -> TestResult {
    computes::two(run).await?;
    let id = notebook(run.w).await?;
    let file = FileId::from_uuid(id).to_string();
    run.fails(
        "create_notebook_session",
        with("", json!({"file_id": "a.ipynb"})),
    )
    .await?;
    let opened = run
        .made(
            "create_notebook_session",
            with("", json!({"file_id": file, "compute": "bi"})),
        )
        .await?;
    let session = text(&opened, "id")?;
    run.fails(
        "switch_notebook_compute",
        with(&session, json!({"compute": "none"})),
    )
    .await?;
    run.made(
        "switch_notebook_compute",
        with(&session, json!({"compute": "theirs"})),
    )
    .await?;
    let kernel = kernel(run.w, &session, id).await?;
    run.made("stop_kernel", to(&format!("{session}/{kernel}")))
        .await?;
    run.made("delete_notebook_session", to(&session)).await?;
    Ok(())
}

/// A notebook file in a volume, all the caller's: its id.
async fn notebook(w: &World) -> Result<Uuid, Box<dyn std::error::Error>> {
    let [catalog, schema, volume, file] = [(); 4].map(|()| Uuid::now_v7());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for (sql, id, parent) in [
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             SELECT $1, $2, $3, 'nb', 'nb', 'managed', $5, $5 WHERE $4::uuid IS NOT NULL",
            catalog,
            w.ws,
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
            schema,
            catalog,
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by) VALUES ($1, $2, $3, $4, 'volume', 'volume', 'notes', 'notes', $5, $5)",
            volume,
            schema,
        ),
        (
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             SELECT $1, $2, $3, 'managed', 'w/v/1/', true, $5 WHERE $4::uuid IS NOT NULL",
            volume,
            schema,
        ),
        (
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
             head_object, size, created_by) \
             VALUES ($1, $2, $3, $4, 'a.ipynb', gen_random_uuid(), 1, 'w/v/1/a', 2, $5)",
            file,
            volume,
        ),
    ] {
        sqlx::query(sql)
            .bind(w.org)
            .bind(w.ws)
            .bind(id)
            .bind(parent)
            .bind(w.person)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(file)
}

/// A ready kernel of `session`: its id. No route starts one yet.
async fn kernel(
    w: &World,
    session: &str,
    file: Uuid,
) -> Result<KernelId, Box<dyn std::error::Error>> {
    let id = Uuid::now_v7();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO notebook_kernels \
         (org_id, workspace_id, id, session_id, file_id, person_id, language, kernel_no, state) \
         VALUES ($1, $2, $3, $4, $5, $6, 'python', 1, 'ready')",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(session.parse::<NotebookSessionId>()?.as_uuid())
    .bind(file)
    .bind(w.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(KernelId::from_uuid(id))
}

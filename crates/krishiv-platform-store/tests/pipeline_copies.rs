// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The upgrade that keeps the tables of a pipeline's live version (`KRISHIV_PLATFORM_TEST_DATABASE_URL`).

use std::error::Error;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::Connection as _;
use uuid::Uuid;

/// The migration that adds the column.
const MIGRATION: i64 = 20_270_101_130_000;

#[tokio::test]
async fn the_tables_of_a_live_version_are_kept_unless_an_open_deploy_may_have_bound_others()
-> Result<(), Box<dyn Error>> {
    let db = TestDb::empty().await?;
    let mut before = sqlx::migrate!();
    before
        .migrations
        .to_mut()
        .retain(|migration| migration.version < MIGRATION);
    let mut owner = db.connect(Role::Owner).await?;
    before.run(&mut owner).await?;

    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let live = ("live", 5_i16);
    let mut tx = db.store.workspace(org, ws).await?;
    // Each pipeline with the state and the step of its versions, oldest first.
    for (name, versions) in [
        ("a, no open deploy", &[live][..]),
        ("b, open at step 1", &[live, ("pending", 1)]),
        ("c, open at step 2", &[live, ("pending", 2)]),
        ("d, open at step 3", &[live, ("pending", 3)]),
        ("e, open at step 4", &[live, ("pending", 4)]),
        (
            "f, replaced at step 4",
            &[live, ("superseded", 4), ("pending", 1)],
        ),
        (
            "g, replaced before the live one",
            &[("superseded", 4), live, ("pending", 1)],
        ),
        ("h, failed", &[live, ("failed", 1)]),
    ] {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                    current_version_id, created_by) \
             VALUES ($1, $2, $3, $4, $4, $3, 's3://team/' || $4, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        for (number, (state, step)) in (1_i32..).zip(versions) {
            // The first version has the pipeline's own id here.
            let version = if number == 1 { id } else { Uuid::new_v4() };
            sqlx::query(
                "INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, \
                                                created_by, state, deploy_step) \
                 VALUES ($1, $2, $3, $4, $5, '[]', 'api', $4, $6, $7)",
            )
            .bind(org)
            .bind(ws)
            .bind(version)
            .bind(id)
            .bind(number)
            .bind(state)
            .bind(step)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, table_id) \
             VALUES ($1, $2, $3, $4, 'd', 'materialized_view', $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(Uuid::new_v4())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    sqlx::migrate!().run(&mut owner).await?;
    owner.close().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT p.name FROM pipelines p JOIN pipeline_datasets d ON d.pipeline_id = p.id \
         WHERE d.live_table_id = d.table_id ORDER BY p.name COLLATE \"C\"",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(
        kept,
        [
            "a, no open deploy",
            "b, open at step 1",
            "c, open at step 2",
            "g, replaced before the live one",
            "h, failed",
        ]
    );
    Ok(())
}

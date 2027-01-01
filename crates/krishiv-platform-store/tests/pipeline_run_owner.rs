// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The upgrade that makes a pipeline wait for an owner who was not asked (`KRISHIV_PLATFORM_TEST_DATABASE_URL`).

use std::error::Error;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::Connection as _;
use uuid::Uuid;

/// The migration that adds the column.
const MIGRATION: i64 = 20_270_101_120_000;

/// Each pipeline with what it waits for or is.
const STATES: &str = "SELECT name || ': ' || CASE WHEN owner_unasked THEN 'unasked' ELSE '' END \
     || coalesce(engine_state, CASE WHEN owner_unasked THEN '' ELSE '-' END) \
     FROM pipelines ORDER BY name COLLATE \"C\"";

#[tokio::test]
async fn a_pipeline_that_was_given_away_before_the_upgrade_or_by_an_older_server_waits_for_its_owner()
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
    let (maker, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.workspace(org, ws).await?;
    for (name, now, state) in [
        ("given", other, None),
        ("given, active", other, Some("active")),
        ("given, paused", other, Some("paused")),
        ("given, waits", other, Some("awaiting_owner")),
        ("kept", maker, None),
        ("kept, active", maker, Some("active")),
        ("kept, paused", maker, Some("paused")),
    ] {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                    current_version_id, created_by, engine_state) \
             VALUES ($1, $2, $3, $4, $4, $5, 's3://team/' || $4, $3, $6, $7)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(name)
        .bind(now)
        .bind(maker)
        .bind(state)
        .execute(&mut *tx)
        .await?;
        // Its version has the pipeline's own id here.
        sqlx::query(
            "INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
             SELECT org_id, workspace_id, id, id, 1, '[]', 'api', created_by FROM pipelines WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    sqlx::migrate!().run(&mut owner).await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let unasked: Vec<String> = sqlx::query_scalar(STATES).fetch_all(&mut *tx).await?;
    assert_eq!(
        unasked,
        [
            "given: unasked",
            "given, active: awaiting_owner",
            "given, paused: awaiting_owner",
            "given, waits: awaiting_owner",
            "kept: -",
            "kept, active: active",
            "kept, paused: paused",
        ]
    );
    // A server of the version before, which still runs, knows nothing of the column.
    sqlx::query(
        "UPDATE pipelines SET owner_principal = $1, version = version + 1 WHERE name LIKE 'kept%'",
    )
    .bind(other)
    .execute(&mut *tx)
    .await?;
    let unasked: Vec<String> = sqlx::query_scalar(STATES).fetch_all(&mut *tx).await?;
    assert_eq!(
        unasked[4..],
        [
            "kept: unasked",
            "kept, active: awaiting_owner",
            "kept, paused: awaiting_owner",
        ]
    );
    tx.rollback().await?;
    let forced: bool = sqlx::query_scalar(
        "SELECT relforcerowsecurity FROM pg_class WHERE oid = 'pipelines'::regclass",
    )
    .fetch_one(&mut owner)
    .await?;
    assert!(forced, "the policies hold for the owner again");
    owner.close().await?;
    Ok(())
}

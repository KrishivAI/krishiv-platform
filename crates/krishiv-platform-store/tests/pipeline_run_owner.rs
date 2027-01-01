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
    let (maker, other, back) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    // `back` was deactivated and made active again before a row could say so; only the version tells.
    for (id, name, version) in [
        (maker, "maker", 1_i64),
        (other, "other", 1),
        (back, "back", 3),
    ] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, version) \
             VALUES ($1, $2, 'service', $3, $3, $4)",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .bind(version)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for (name, by, now, version, state) in [
        ("back", back, back, 3_i64, None),
        ("back, active", back, back, 3, Some("active")),
        ("back, paused", back, back, 4, Some("paused")),
        ("back, never left", back, back, 2, Some("active")),
        ("given", maker, other, 2, None),
        ("given, active", maker, other, 2, Some("active")),
        ("given, paused", maker, other, 2, Some("paused")),
        ("given, waits", maker, other, 2, Some("awaiting_owner")),
        ("kept", maker, maker, 5, None),
        ("kept, active", maker, maker, 5, Some("active")),
        ("kept, paused", maker, maker, 5, Some("paused")),
    ] {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                    current_version_id, created_by, engine_state, version) \
             VALUES ($1, $2, $3, $4, $4, $5, 's3://team/' || $4, $3, $6, $7, $8)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(name)
        .bind(now)
        .bind(by)
        .bind(state)
        .bind(version)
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
            "back: unasked",
            "back, active: awaiting_owner",
            "back, never left: active",
            "back, paused: awaiting_owner",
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
        unasked[8..],
        [
            "kept: unasked",
            "kept, active: awaiting_owner",
            "kept, paused: awaiting_owner",
        ]
    );
    // Nor does its first deploy clear it. Of a server that knows it, whose owner agreed, the deploy is the start.
    for (name, set, then) in [
        ("kept", "", "kept: awaiting_owner"),
        ("given", ", owner_unasked = false", "given: active"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE pipelines SET engine_state = COALESCE(engine_state, 'active'){set}, updated_at = now() \
             WHERE name = $1"
        )))
        .bind(name)
        .execute(&mut *tx)
        .await?;
        let states: Vec<String> = sqlx::query_scalar(STATES).fetch_all(&mut *tx).await?;
        assert!(states.iter().any(|state| state == then), "{states:?}");
    }
    tx.rollback().await?;
    let forced: bool = sqlx::query_scalar(
        "SELECT bool_and(relforcerowsecurity) FROM pg_class \
         WHERE oid IN ('pipelines'::regclass, 'principals'::regclass)",
    )
    .fetch_one(&mut owner)
    .await?;
    assert!(forced, "the policies hold for the owner again");
    owner.close().await?;
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `purge_grants` against a real database: what goes with a purged securable and what stays.

use std::error::Error;

use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

#[tokio::test]
async fn a_purged_securable_loses_its_grants_and_those_of_its_paths_only()
-> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, other, person) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for id in [ws, other] {
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $2::text, $2::text, $2::text, 'local')",
        )
        .bind(org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'p', 'p')",
    )
    .bind(org)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let volume = Uuid::new_v4();
    let kept = Uuid::new_v4();
    let rows = [
        ("volume", volume.to_string()),
        ("volume_path", format!("{volume}/raw/")),
        ("volume_path", format!("{volume}/raw/2026/")),
        ("tag", format!("{volume}=email")),
        // A foreign catalog's schema and table, as its purge names them.
        ("schema", format!("{volume}/Sales%2FEU")),
        ("table", format!("{volume}/Sales%2FEU/orders")),
        // Not under the volume: another one's, and an id that only begins with the same text.
        ("volume", kept.to_string()),
        ("volume_path", format!("{kept}/{volume}/")),
        ("volume_path", format!("{volume}x/")),
        ("table", format!("{kept}/Sales%2FEU/orders")),
    ];
    for workspace in [ws, other] {
        let mut tx = db.store.workspace(org, workspace).await?;
        for (object_type, object_id) in &rows {
            sqlx::query(
                "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                     granted_by) \
                 VALUES ($1, $2, gen_random_uuid(), $3, $4, 'READ', '', $5, $5)",
            )
            .bind(org)
            .bind(workspace)
            .bind(object_type)
            .bind(object_id)
            .bind(person)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id, version) \
                 VALUES ($1, $2, $3, $4, 1)",
            )
            .bind(org)
            .bind(workspace)
            .bind(object_type)
            .bind(object_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
                 VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, ARRAY['READ'])",
            )
            .bind(org)
            .bind(workspace)
            .bind(person)
            .bind(object_type)
            .bind(object_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    }

    let mut tx = db.store.workspace(org, ws).await?;
    purge_grants(&mut tx, org, ws, volume).await?;
    tx.commit().await?;

    let mut left: Vec<String> = rows[6..].iter().map(|(_, id)| id.clone()).collect();
    left.sort();
    let mut all: Vec<String> = rows.iter().map(|(_, id)| id.clone()).collect();
    all.sort();
    for (workspace, expected) in [(ws, left), (other, all)] {
        let mut tx = db.store.workspace(org, workspace).await?;
        for sql in [
            "SELECT object_id FROM grants WHERE workspace_id = $1",
            "SELECT object_id FROM grant_versions WHERE workspace_id = $1",
            "SELECT object_id FROM access_requests WHERE workspace_id = $1",
        ] {
            let mut ids: Vec<String> = sqlx::query_scalar(sql)
                .bind(workspace)
                .fetch_all(&mut *tx)
                .await?;
            ids.sort();
            assert_eq!(ids, expected, "{sql}");
        }
        tx.rollback().await?;
    }

    // Both deletes find their rows by index: with other plans ruled out, the planner can use it for the range.
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query("SELECT set_config('enable_seqscan', 'off', true)")
        .execute(&mut *tx)
        .await?;
    for table in ["grants", "grant_versions"] {
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN SELECT 1 FROM {table} WHERE org_id = $1 AND workspace_id = $2 \
               AND object_id COLLATE \"C\" >= $3 || '/' AND object_id COLLATE \"C\" < $3 || '0'"
        )))
        .bind(org)
        .bind(ws)
        .bind(volume.to_string())
        .fetch_all(&mut *tx)
        .await?;
        let plan = plan.join("\n");
        let index = format!("{table}_by_object");
        // A scan that also reads the table writes the same bound as `(object_id)::text >= `.
        let bound = plan.lines().any(|line| {
            line.contains("Index Cond:")
                && (line.contains("object_id >= ") || line.contains("(object_id)::text >= "))
        });
        assert!(plan.contains(&index) && bound, "{plan}");
    }
    tx.rollback().await?;
    Ok(())
}

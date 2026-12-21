// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router table's write path on a real Postgres.

use std::error::Error;

use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::router_table::publish;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace in region `local` with one stopped compute of `kind`.
async fn compute(db: &TestDb, kind: &str) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let label = format!("w{}", ws.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', $4, 'small', 'sql', 'local', '4.1', $5, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(kind)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

/// Runs `sql` (its `$1` is the compute) and publishes, in one transaction.
async fn after(
    db: &TestDb,
    key: ComputeKey,
    sql: Option<&'static str>,
) -> Result<usize, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    if let Some(sql) = sql {
        sqlx::query(sql)
            .bind(key.compute_id)
            .execute(&mut *tx)
            .await?;
    }
    let n = publish(&mut tx, &key).await?;
    tx.commit().await?;
    Ok(n)
}

type Changes = Vec<(i64, String, Option<Value>)>;

/// The changes after version `since`: version, name, content.
async fn changes(db: &TestDb, since: i64) -> Result<Changes, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT version, name, content::text FROM router_changes WHERE version > $1 ORDER BY version",
    )
    .bind(since)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.into_iter()
        .map(|(v, n, c)| Ok((v, n, c.map(|c| serde_json::from_str(&c)).transpose()?)))
        .collect()
}

async fn counter(db: &TestDb) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let v = sqlx::query_scalar("SELECT v FROM router_table_version")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(v)
}

#[tokio::test]
async fn a_compute_has_three_names_and_only_a_change_takes_versions() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "shared").await?;
    assert_eq!(after(&db, key, None).await?, 3);
    let first = changes(&db, 0).await?;
    assert_eq!(first.iter().map(|c| c.0).collect::<Vec<_>>(), [1, 2, 3]);
    let zone = format!("w{}.local", key.workspace_id.simple());
    assert_eq!(
        first.iter().map(|c| c.1.clone()).collect::<Vec<_>>(),
        [
            format!("abcdefghijklmnopqrstuvwxyz.{zone}"),
            format!("abcdefghijklmnopqrstuvwxyz-f.{zone}"),
            format!("abcdefghijklmnopqrstuvwxyz-http.{zone}"),
        ]
    );
    assert_eq!(
        first[0].2,
        Some(json!({
            "org_id": key.org_id.to_string(),
            "workspace_id": key.workspace_id.to_string(),
            "compute_id": key.compute_id.to_string(),
            "state": "stopped", "start_refusal": null, "wake": "on_connect",
            "targets": [], "allowlist_ref": null,
        }))
    );

    // Nothing the router reads changed: no version.
    let resize = "UPDATE computes SET size = 'large' WHERE id = $1";
    assert_eq!(after(&db, key, Some(resize)).await?, 0);
    assert_eq!(counter(&db).await?, 3);

    // A rolled-back change gives its versions back: the next ones follow with no gap.
    let run = "UPDATE computes SET desired_state = 'running' WHERE id = $1";
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(run)
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    assert_eq!(publish(&mut tx, &key).await?, 3);
    tx.rollback().await?;
    assert_eq!(after(&db, key, Some(run)).await?, 3);
    let next = changes(&db, 3).await?;
    assert_eq!(next.iter().map(|c| c.0).collect::<Vec<_>>(), [4, 5, 6]);
    assert!(
        next.iter()
            .all(|c| c.2.as_ref().is_some_and(|r| r["state"] == "starting"))
    );
    Ok(())
}

#[tokio::test]
async fn a_deleted_compute_is_deleted_while_members_drain_then_its_names_are_removed() -> TestResult
{
    let db = TestDb::new().await?;
    let key = compute(&db, "shared").await?;
    let insert = "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, \
                  accepts_new, state, address) SELECT org_id, workspace_id, gen_random_uuid(), id, 'small', \
                  'start', true, 'running', '10.0.0.7:15002' FROM computes WHERE id = $1";
    assert_eq!(after(&db, key, Some(insert)).await?, 3);
    let delete = "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', \
                  start_refusal = 'deleted' WHERE id = $1";
    assert_eq!(after(&db, key, Some(delete)).await?, 3);
    let deleted = changes(&db, 3).await?;
    assert!(deleted.iter().all(|c| c.2.as_ref().is_some_and(|r| {
        r["state"] == "deleted"
            && r["targets"][0]["address"] == "10.0.0.7"
            && r["targets"][0]["port"] == 15002
    })));
    let end =
        "UPDATE compute_members SET state = 'stopped', accepts_new = false WHERE compute_id = $1";
    assert_eq!(after(&db, key, Some(end)).await?, 3);
    let removed = changes(&db, 6).await?;
    assert_eq!(
        removed
            .iter()
            .map(|c| (c.0, c.2.is_none()))
            .collect::<Vec<_>>(),
        [(7, true), (8, true), (9, true)]
    );
    assert_eq!(after(&db, key, None).await?, 0, "removed once");
    Ok(())
}

#[tokio::test]
async fn a_job_or_pipeline_compute_has_no_router_name() -> TestResult {
    let db = TestDb::new().await?;
    for kind in ["job", "pipeline"] {
        let key = compute(&db, kind).await?;
        assert_eq!(after(&db, key, None).await?, 0, "{kind}");
    }
    assert_eq!(counter(&db).await?, 0);
    Ok(())
}

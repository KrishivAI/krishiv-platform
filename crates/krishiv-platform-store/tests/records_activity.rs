// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writer of `agent_activity` (AM-T8): a row arrives with its fields, a batch delivered twice writes each row
//! once, a batch with a bad row writes nothing, and another workspace sees none of it.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_store::records::activity::write_activity;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

fn row(call_id: &str, outcome: &str) -> Value {
    json!({
        "call_id": call_id,
        "event_time": Timestamp::now().to_string(),
        "principal": { "kind": "service_principal", "id": "sp_a", "name": "ingest" },
        "surface": "platform_mcp",
        "tool": "run_query",
        "tool_class": "run",
        "vocabulary_version": "1",
        "inputs_redacted": "{\"sql\":\"SELECT ?\"}",
        "refusal_count": null,
        "outcome": outcome,
        "latency_ms": 12,
        "support_id": "req_1",
    })
}

#[tokio::test]
async fn a_replayed_batch_writes_each_row_once() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w'), ('local', 'x')",
    )
    .execute(&mut *tx)
    .await?;
    for (id, label) in [(ws, "w"), (other, "x")] {
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(id)
        .bind(label)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let batch = json!([row("c1", "ok"), row("c2", "refused")]);
    for new in [2, 0] {
        let mut tx = db.store.workspace(org, ws).await?;
        assert_eq!(write_activity(&mut tx, org, ws, &batch).await?, new);
        tx.commit().await?;
    }

    let mut tx = db.store.workspace(org, ws).await?;
    let written: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
        "SELECT call_id, principal_kind, principal_name, outcome FROM agent_activity ORDER BY call_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    let name = Some("ingest".to_owned());
    assert_eq!(
        written,
        [
            (
                "c1".to_owned(),
                "service".to_owned(),
                name.clone(),
                "ok".to_owned()
            ),
            (
                "c2".to_owned(),
                "service".to_owned(),
                name,
                "refused".to_owned()
            ),
        ]
    );
    tx.rollback().await?;

    let mut tx = db.store.workspace(org, ws).await?;
    let bad = json!([row("c3", "ok"), row("c4", "lost")]);
    assert!(write_activity(&mut tx, org, ws, &bad).await.is_err());
    tx.rollback().await?;

    let mut tx = db.store.workspace(org, other).await?;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_activity")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(seen, 0);
    Ok(())
}

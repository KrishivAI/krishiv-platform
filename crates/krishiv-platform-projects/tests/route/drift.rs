// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET .../targets/{target}/drift`: nothing before the first deployment, then what was edited or deleted by hand, to
//! whoever may see the target.

use krishiv_platform_types::ProjectDeploymentId;
use serde_json::json;

use super::plan::{MAKER_ANN, Schemas, app_kinds};
use super::reads::two_deployments;
use super::*;

async fn drift(w: &World, app: &Router, target: &str) -> TestResult<(StatusCode, Value)> {
    let ws = WorkspaceId::from_uuid(w.ws);
    let request = Request::get(format!(
        "/api/v1/w/{ws}/projects/sales/targets/{target}/drift"
    ))
    .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

#[tokio::test]
async fn what_was_edited_or_deleted_since_the_last_deployment_is_listed() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let app = app_kinds(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    let [same, edited, gone] = [(); 3].map(|()| Uuid::new_v4());
    kinds.put("w.same", same, json!({"comment": "a", "note": null}));
    kinds.put("w.edited", edited, json!({"comment": "by hand"}));
    for (id, address) in [
        (same, "schema/w.same"),
        (edited, "schema/w.edited"),
        (gone, "schema/w.dropped"),
    ] {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query(
            "INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, address, hold, \
             applied) VALUES ($1, $2, 'schema', $3, $4, $5, 'declared', $6)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(id)
        .bind(target)
        .bind(address)
        .bind(json!({"comment": "a"}))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }

    // Before the first deployment there is nothing to differ from.
    let (status, body) = drift(&w, &app, "prod").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deployment"], Value::Null);
    assert_eq!(body["items"], json!([]));
    assert!(
        body["checked_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );

    let (_, now) = two_deployments(&w, target).await?;
    let (status, body) = drift(&w, &app, "prod").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["deployment"]["id"],
        ProjectDeploymentId::from_uuid(now).to_string()
    );
    assert_eq!(
        body["items"],
        json!([
            {"address": "schema/w.dropped", "object_id": null, "change": "deleted", "fields": []},
            {
                "address": "schema/w.edited", "object_id": edited.to_string(), "change": "edited",
                "fields": [{"name": "comment", "hidden": false, "deployed": "a", "now": "by hand"}],
            },
        ])
    );

    // Whoever may not see the target is told what they are told of one that does not exist.
    let bob = app_kinds(
        &w,
        w.bob,
        Access {
            maker: None,
            admin: None,
        },
        &kinds,
    )?;
    assert_eq!(drift(&w, &bob, "prod").await?.0, StatusCode::NOT_FOUND);
    assert_eq!(drift(&w, &app, "dev").await?.0, StatusCode::NOT_FOUND);
    Ok(())
}

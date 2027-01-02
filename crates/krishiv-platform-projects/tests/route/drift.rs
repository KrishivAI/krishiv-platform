// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET .../targets/{target}/drift`: nothing before the first deployment, then what was edited or deleted by hand, to
//! whoever may see the target.

use krishiv_platform_api::project_kind::{
    KindAction, KindChange, KindFuture, KindObject, ManagedFields, NeededRight, ProjectKind,
};
use krishiv_platform_api::store_error;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{FieldProblem, ProjectDeploymentId};
use serde_json::json;

use super::plan::{MAKER_ANN, Schemas, app_kind, app_kinds};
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

/// Lets `target` manage the object `id` of the kind in `address`, with `applied` as last deployed.
async fn manage(
    w: &World,
    target: Uuid,
    id: Uuid,
    address: &str,
    hold: &str,
    applied: Value,
) -> TestResult {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, address, hold, \
         applied) VALUES ($1, $2, split_part($5, '/', 1), $3, $4, $5, $6, $7)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(target)
    .bind(address)
    .bind(hold)
    .bind(applied)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A schema whose one field is the deployment its target has in force. Each read lets a deployment to `next` commit
/// first: the target, what was applied and the object all move.
struct Racing {
    store: Store,
    org: Uuid,
    ws: Uuid,
    target: Uuid,
    next: Uuid,
}

impl Racing {
    async fn deploy(&self) -> Result<(), StoreError> {
        let mut tx = self.store.workspace(self.org, self.ws).await?;
        sqlx::query("UPDATE project_targets SET current_deployment_id = $2 WHERE id = $1")
            .bind(self.target)
            .bind(self.next)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE managed_objects SET applied = $2 WHERE target_id = $1")
            .bind(self.target)
            .bind(json!({"deployment": self.next}))
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
}

impl ProjectKind for Racing {
    fn kind(&self) -> &'static str {
        "schema"
    }

    fn check(&self, _: &str, _: &Value) -> Result<ManagedFields, Vec<FieldProblem>> {
        Ok(ManagedFields::new())
    }

    fn read<'a>(&'a self, tx: &'a mut TenantTx, _: Uuid) -> KindFuture<'a, Option<KindObject>> {
        Box::pin(async move {
            self.deploy().await.map_err(store_error)?;
            let now: Uuid = sqlx::query_scalar(
                "SELECT current_deployment_id FROM project_targets WHERE id = $1",
            )
            .bind(self.target)
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| store_error(e.into()))?;
            Ok(Some(KindObject {
                version: now.to_string(),
                fields: [("deployment".to_owned(), json!(now))].into(),
            }))
        })
    }

    fn named<'a>(&'a self, _: &'a mut TenantTx, _: &'a str) -> KindFuture<'a, Option<Uuid>> {
        Box::pin(async { Ok(None) })
    }

    fn rights(&self, _: &str, _: KindAction, _: &str) -> Vec<NeededRight> {
        Vec::new()
    }

    fn lock<'a>(&'a self, _: &'a mut TenantTx, _: Uuid) -> KindFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn apply<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: KindChange<'a>,
    ) -> KindFuture<'a, Option<KindObject>> {
        Box::pin(async { Ok(None) })
    }
}

#[tokio::test]
async fn a_deployment_that_commits_during_the_read_does_not_show() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let (old, next) = two_deployments(&w, target).await?;
    w.exec(
        "UPDATE project_targets SET current_deployment_id = $3 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $4",
        &[old, target],
        &[],
    )
    .await?;
    manage(
        &w,
        target,
        Uuid::new_v4(),
        "schema/w.a",
        "declared",
        json!({"deployment": old}),
    )
    .await?;
    let racing = Racing {
        store: w.db.store.clone(),
        org: w.org,
        ws: w.ws,
        target,
        next,
    };
    let app = app_kind(&w, w.ann, MAKER_ANN(&w), Arc::new(racing))?;
    // The first answer is of the state before the deployment, the second of the state after it.
    for deployment in [old, next] {
        let (status, body) = drift(&w, &app, "prod").await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["deployment"]["id"],
            ProjectDeploymentId::from_uuid(deployment).to_string()
        );
        assert_eq!(body["items"], json!([]));
    }
    Ok(())
}

#[tokio::test]
async fn only_the_kinds_of_declared_objects_are_asked() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    two_deployments(&w, target).await?;
    let kinds: Arc<Schemas> = Arc::default();
    let app = app_kinds(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    let [edited, broken] = [(); 2].map(|()| Uuid::new_v4());
    kinds.put("w.edited", edited, json!({"comment": "by hand"}));
    *kinds.unreadable.lock().map_err(|e| e.to_string())? = Some(broken);
    let applied = json!({"comment": "a"});
    for (id, address) in [
        (edited, "schema/w.edited"),
        (broken, "schema/w.broken"),
        (Uuid::new_v4(), "compute/c"),
    ] {
        manage(&w, target, id, address, "kept", applied.clone()).await?;
    }
    let (status, body) = drift(&w, &app, "prod").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"], json!([]));

    manage(&w, target, Uuid::new_v4(), "compute/d", "declared", applied).await?;
    let (status, body) = drift(&w, &app, "prod").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    Ok(())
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
        manage(&w, target, id, address, "declared", json!({"comment": "a"})).await?;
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

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../targets/{target}/deployments`: a plan becomes a deployment once, only for who made it, only while the
//! target and every object it changes are as the plan saw them, and a repeat of the request answers the same.

use krishiv_platform_api::CallerToken;
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::project_kind::ProjectKind;
use krishiv_platform_projects::deploy::{
    ACCEPT, CANCEL, ENDED, LOSE, OBJECT_MOVED, PLAN_GONE, TARGET_MOVED,
};
use krishiv_platform_projects::room::Limits;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PersonId, ProjectDeploymentId, ProjectPlanId, TokenId};
use serde_json::json;

use super::plan::{MAKER_ANN, Schemas, actions, body, counts, plan};
use super::*;

/// The routes as `who` calls them, with the `Idempotency-Key` middleware.
pub(super) fn app(
    w: &World,
    who: Uuid,
    access: Access,
    kinds: &Arc<Schemas>,
) -> TestResult<Router> {
    limited(w, who, access, kinds, ROOMY)
}

/// [`app`] with `limits` on the stored bytes.
fn limited(
    w: &World,
    who: Uuid,
    access: Access,
    kinds: &Arc<Schemas>,
    limits: Limits,
) -> TestResult<Router> {
    let access = Arc::new(access);
    let table = RouteTable::new(project_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(access.clone())
        .authenticate(Extension(Caller {
            org_id: w.org,
            principal_id: who,
        }))
        .idempotency(Idempotency::new(w.db.store.clone(), Arc::new(SystemClock)));
    let kind: Arc<dyn ProjectKind> = kinds.clone();
    let projects = Projects::new(w.db.store.clone(), access, limits).with_kinds([kind]);
    Ok(mount_projects(router, &projects)?.finish((), FrameConfig::default())?)
}

/// What a deploy answered: the status, the `Location`, whether it was replayed, and the body.
pub(super) struct Answered {
    pub(super) status: StatusCode,
    location: Option<String>,
    replayed: bool,
    pub(super) body: Value,
}

/// Deploys `body` on `prod` of `sales`, with `key` as the `Idempotency-Key`.
pub(super) async fn deploy(
    w: &World,
    app: &Router,
    body: &Value,
    key: Option<&str>,
) -> TestResult<Answered> {
    deploy_to(w, app, "prod", body, key).await
}

/// [`deploy`] to the target `target`.
pub(super) async fn deploy_to(
    w: &World,
    app: &Router,
    target: &str,
    body: &Value,
    key: Option<&str>,
) -> TestResult<Answered> {
    let ws = WorkspaceId::from_uuid(w.ws);
    let mut request = Request::post(format!(
        "/api/v1/w/{ws}/projects/sales/targets/{target}/deployments"
    ))
    .header("content-type", "application/json");
    if let Some(key) = key {
        request = request.header(IDEMPOTENCY_KEY, key);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(serde_json::to_vec(body)?))?)
        .await?;
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let replayed = response.headers().get(IDEMPOTENCY_REPLAYED).is_some();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok(Answered {
        status,
        location,
        replayed,
        body: serde_json::from_slice(&body)?,
    })
}

/// Uploads `tar` and plans it with `resources` as Ann: the plan's id.
pub(super) async fn planned(
    w: &World,
    app: &Router,
    tar: &[u8],
    resources: Value,
) -> TestResult<String> {
    put(w, app, "sales", &version(tar), tar).await?;
    let (status, answer) = plan(w, app, "prod", &body(tar, resources)).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(answer["id"]
        .as_str()
        .ok_or("a plan without an id")?
        .to_owned())
}

/// The target's current deployment and the number of its deployments.
async fn target_state(w: &World) -> TestResult<(Option<Uuid>, i64)> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let current = sqlx::query_scalar("SELECT current_deployment_id FROM project_targets")
        .fetch_one(&mut *tx)
        .await?;
    let count = sqlx::query_scalar("SELECT count(*) FROM project_deployments")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((current, count))
}

/// Manages `id` as `address` on the only target, with the fields `{"comment": "a"}`.
pub(super) async fn manage(w: &World, id: Uuid, address: &str) -> TestResult {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, address, hold, \
         applied) SELECT $1, $2, 'schema', $3, id, $4, 'declared', $5 FROM project_targets",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(address)
    .bind(json!({"comment": "a"}))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_plan_becomes_a_deployment_once_with_its_rows_in_order() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let ann = app(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    put(&w, &ann, "sales", &version(b"tar"), b"tar").await?;
    plan(&w, &ann, "prod", &body(b"tar", json!([]))).await?;
    let edited = Uuid::new_v4();
    kinds.put("w.edited", edited, json!({"comment": "a"}));
    manage(&w, edited, "schema/w.edited").await?;
    let id = planned(
        &w,
        &ann,
        b"tar",
        json!([
            {"address": "schema/w.new", "spec": {}},
            {"address": "schema/w.edited", "spec": {"comment": "b"}},
        ]),
    )
    .await?;
    let first = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    let deployment = first.body["id"].as_str().ok_or("no id")?;
    let uuid = deployment.parse::<ProjectDeploymentId>()?.as_uuid();
    let ws = WorkspaceId::from_uuid(w.ws);
    assert_eq!(
        first.location.as_deref(),
        Some(
            format!("/api/v1/w/{ws}/projects/sales/targets/prod/deployments/{deployment}").as_str()
        )
    );
    assert_eq!(first.body["outcome"], "applying", "{}", first.body);
    assert_eq!(first.body["version"], version(b"tar"));
    let resources: Vec<(&str, &str)> = first.body["resources"]
        .as_array()
        .ok_or("no resources")?
        .iter()
        .filter_map(|r| Some((r["address"].as_str()?, r["action"].as_str()?)))
        .collect();
    assert_eq!(
        resources,
        [("schema/w.edited", "update"), ("schema/w.new", "create")],
        "{}",
        first.body
    );
    assert_eq!(target_state(&w).await?, (Some(uuid), 1));
    // The plan is gone with the deploy, and its record is written.
    assert_eq!(
        counts(&w).await?[3],
        1,
        "only the first, older plan is left"
    );
    assert!(
        actions(&w)
            .await?
            .contains(&"project_deployment.create".to_owned())
    );
    let again = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(again.body["error"]["class"], PLAN_GONE);
    Ok(())
}

#[tokio::test]
async fn a_plan_without_changes_is_done_at_once_and_the_next_follows_it() -> TestResult {
    let w = world().await?;
    let ann = app(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    let id = planned(&w, &ann, b"tar", json!([])).await?;
    let answered = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(answered.status, StatusCode::ACCEPTED, "{}", answered.body);
    assert_eq!(answered.body["outcome"], "done", "{}", answered.body);
    assert_eq!(answered.body["resources"], json!([]));
    let next = planned(&w, &ann, b"tar", json!([])).await?;
    let answered = deploy(&w, &ann, &json!({"plan": next}), None).await?;
    assert_eq!(answered.status, StatusCode::ACCEPTED, "{}", answered.body);
    // The one before it is named by its version.
    assert_eq!(
        answered.body["previous"],
        version(b"tar"),
        "{}",
        answered.body
    );
    assert_eq!(target_state(&w).await?.1, 2);
    Ok(())
}

#[tokio::test]
async fn a_target_deployed_since_the_plan_or_applying_refuses_it() -> TestResult {
    let w = world().await?;
    let ann = app(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    let older = planned(&w, &ann, b"tar", json!([])).await?;
    let newer = planned(&w, &ann, b"tar", json!([])).await?;
    assert_eq!(
        deploy(&w, &ann, &json!({"plan": newer}), None)
            .await?
            .status,
        StatusCode::ACCEPTED
    );
    let moved = deploy(&w, &ann, &json!({"plan": older}), None).await?;
    assert_eq!(moved.status, StatusCode::CONFLICT, "{}", moved.body);
    assert_eq!(moved.body["error"]["class"], TARGET_MOVED);
    // A deployment that is applying refuses every other.
    let next = planned(&w, &ann, b"tar", json!([])).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE project_deployments SET outcome = 'applying', ended_at = NULL")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let applying = deploy(&w, &ann, &json!({"plan": next}), None).await?;
    assert_eq!(applying.status, StatusCode::CONFLICT, "{}", applying.body);
    assert_eq!(applying.body["error"]["class"], TARGET_MOVED);
    assert_eq!(target_state(&w).await?.1, 1);
    Ok(())
}

#[tokio::test]
async fn an_object_changed_or_a_name_taken_since_the_plan_refuses_it() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let ann = app(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    put(&w, &ann, "sales", &version(b"tar"), b"tar").await?;
    plan(&w, &ann, "prod", &body(b"tar", json!([]))).await?;
    let edited = Uuid::new_v4();
    kinds.put("w.edited", edited, json!({"comment": "a"}));
    manage(&w, edited, "schema/w.edited").await?;
    let update = json!([{"address": "schema/w.edited", "spec": {"comment": "b"}}]);
    let id = planned(&w, &ann, b"tar", update).await?;
    // The schema gains a field by hand: its version moves.
    kinds.put("w.edited", edited, json!({"comment": "a", "x": 1}));
    let moved = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(moved.status, StatusCode::CONFLICT, "{}", moved.body);
    assert_eq!(moved.body["error"]["class"], OBJECT_MOVED);
    // A create whose name another object took meanwhile.
    let id = planned(
        &w,
        &ann,
        b"tar",
        json!([{"address": "schema/w.new", "spec": {}}]),
    )
    .await?;
    kinds.put("w.new", Uuid::new_v4(), json!({}));
    let taken = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    assert_eq!(taken.body["error"]["class"], OBJECT_MOVED);
    assert_eq!(target_state(&w).await?, (None, 0));
    Ok(())
}

#[tokio::test]
async fn only_its_maker_with_every_right_deploys_a_plan() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let ann = app(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    let id = planned(
        &w,
        &ann,
        b"tar",
        json!([{"address": "schema/w.new", "spec": {}}]),
    )
    .await?;
    // An admin of the workspace sees the target, but the plan's jobs would run as Ann.
    let admin = Access {
        maker: Some(w.ann),
        admin: Some(w.bob),
    };
    let bob = app(&w, w.bob, admin, &kinds)?;
    let refused = deploy(&w, &bob, &json!({"plan": id}), None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    // Ann lost the right to create the schema since her plan.
    if let Ok(mut blocked) = kinds.blocked.lock() {
        *blocked = true;
    }
    let refused = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(
        refused.body["error"]["chain"][0]["address"], "schema/w.new",
        "{}",
        refused.body
    );
    assert_eq!(target_state(&w).await?, (None, 0));
    Ok(())
}

#[tokio::test]
async fn a_plan_that_is_not_one_or_is_not_there() -> TestResult {
    let w = world().await?;
    let ann = app(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    // No target yet: the target's `404` comes first.
    let absent = ProjectPlanId::from_uuid(Uuid::now_v7()).to_string();
    assert_eq!(
        deploy(&w, &ann, &json!({"plan": absent}), None)
            .await?
            .status,
        StatusCode::NOT_FOUND
    );
    planned(&w, &ann, b"tar", json!([])).await?;
    let gone = deploy(&w, &ann, &json!({"plan": absent}), None).await?;
    assert_eq!(gone.status, StatusCode::CONFLICT, "{}", gone.body);
    assert_eq!(gone.body["error"]["class"], PLAN_GONE);
    let odd = deploy(&w, &ann, &json!({"plan": "dep_x"}), None).await?;
    assert_eq!(odd.status, StatusCode::BAD_REQUEST, "{}", odd.body);
    assert_eq!(odd.body["error"]["details"][0]["field"], "plan");
    let extra = deploy(&w, &ann, &json!({"plan": absent, "x": 1}), None).await?;
    assert_eq!(extra.status, StatusCode::BAD_REQUEST, "{}", extra.body);
    Ok(())
}

#[tokio::test]
async fn the_same_key_answers_the_first_deployment_again() -> TestResult {
    let w = world().await?;
    let ann = app(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    let id = planned(&w, &ann, b"tar", json!([])).await?;
    let first = deploy(&w, &ann, &json!({"plan": id}), Some("k-1")).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert!(!first.replayed);
    let again = deploy(&w, &ann, &json!({"plan": id}), Some("k-1")).await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    assert!(again.replayed);
    assert_eq!(again.body, first.body);
    assert_eq!(again.location, first.location);
    assert_eq!(target_state(&w).await?.1, 1);
    // Without the key the plan is gone.
    let bare = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(bare.body["error"]["class"], PLAN_GONE);
    Ok(())
}

/// The bytes charged for the deployment `id`: its bundle and its resolved set.
async fn charged(w: &World, id: Uuid) -> TestResult<u64> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let bytes: i64 = sqlx::query_scalar(
        "SELECT (SELECT size FROM project_blobs WHERE hash = d.bundle_hash) \
              + (SELECT size FROM project_blobs WHERE hash = d.resolved_hash) \
         FROM project_deployments d WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(u64::try_from(bytes)?)
}

/// The id a deploy answered, as a row id.
fn deployment_of(answered: &Answered) -> TestResult<Uuid> {
    let text = answered.body["id"]
        .as_str()
        .ok_or("a deployment without an id")?;
    Ok(text.parse::<ProjectDeploymentId>()?.as_uuid())
}

#[tokio::test]
async fn a_deploy_that_needs_the_room_of_an_older_deployment_takes_its_files_and_records_it()
-> TestResult {
    let w = world().await?;
    let ann = app(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    let mut ids = Vec::new();
    for tar in [b"one".as_slice(), b"two", b"three"] {
        let id = planned(&w, &ann, tar, json!([])).await?;
        let answered = deploy(&w, &ann, &json!({"plan": id}), None).await?;
        assert_eq!(answered.status, StatusCode::ACCEPTED, "{}", answered.body);
        ids.push(deployment_of(&answered)?);
    }
    let four = planned(&w, &ann, b"four", json!([])).await?;
    // Ann is charged the two newer deployments, the upload and plan of `four`, and the deployment's bundle again: the
    // older uploads go first, and then the oldest deployment, which the target no longer needs.
    let (bundle, plan) = {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let sizes: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT size FROM project_blobs WHERE hash = l.bundle_hash), \
                    (SELECT size FROM project_blobs WHERE hash = l.resolved_hash) FROM project_plans l",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        (u64::try_from(sizes.0)?, u64::try_from(sizes.1)?)
    };
    let mut limit = 2 * bundle + plan;
    for id in &ids[1..] {
        limit += charged(&w, *id).await?;
    }
    let tight = Limits {
        principal: limit,
        ..ROOMY
    };
    let small = limited(&w, w.ann, MAKER_ANN(&w), &Arc::default(), tight)?;
    let answered = deploy(&w, &small, &json!({"plan": four}), None).await?;
    assert_eq!(answered.status, StatusCode::ACCEPTED, "{}", answered.body);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let storage: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, storage::text FROM project_deployments ORDER BY id")
            .fetch_all(&mut *tx)
            .await?;
    let lost: Vec<(String, Value, Option<String>)> = sqlx::query_as(
        "SELECT object_id, details, principal_id FROM audit_records WHERE action = $1 ORDER BY at, id",
    )
    .bind(LOSE)
    .fetch_all(&mut *tx)
    .await?;
    let bundles: i64 = sqlx::query_scalar("SELECT count(*) FROM project_bundles")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let oldest = ids[0];
    for (id, kept) in &storage {
        let want = if *id == oldest { "lost" } else { "held" };
        assert_eq!(kept, want, "{id}");
    }
    assert_eq!(
        lost,
        vec![(
            ProjectDeploymentId::from_uuid(oldest).to_string(),
            json!({"cause": "deploy"}),
            Some(PersonId::from_uuid(w.ann).to_string())
        )]
    );
    // Only the upload of `four` is left.
    assert_eq!(bundles, 1);
    Ok(())
}

/// Asks `who`'s `app` to cancel the deployment `id` of `prod` of `sales`: the status and the body.
async fn cancel(w: &World, app: &Router, id: &str) -> TestResult<(StatusCode, Value)> {
    let ws = WorkspaceId::from_uuid(w.ws);
    let request = Request::post(format!(
        "/api/v1/w/{ws}/projects/sales/targets/prod/deployments/{id}:cancel"
    ))
    .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

/// Who each record of `action` names: the principal, the token and the support id.
async fn named(
    w: &World,
    action: &str,
) -> TestResult<Vec<(Option<String>, Option<String>, Option<String>)>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_as(
        "SELECT principal_id, token_id, support_id FROM audit_records WHERE action = $1",
    )
    .bind(action)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

/// Whether someone asked to cancel the only deployment.
async fn cancel_asked(w: &World) -> TestResult<bool> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let asked = sqlx::query_scalar("SELECT cancel_asked_at IS NOT NULL FROM project_deployments")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(asked)
}

#[tokio::test]
async fn an_admin_or_the_owner_cancels_an_applying_deployment_once_and_not_an_ended_one()
-> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let ann = app(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    let id = planned(
        &w,
        &ann,
        b"tar",
        json!([{"address": "schema/w.new", "spec": {}}]),
    )
    .await?;
    let deployed = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(deployed.status, StatusCode::ACCEPTED, "{}", deployed.body);
    let id = deployed.body["id"].as_str().ok_or("no id")?.to_owned();
    // Bob neither owns the target nor administers the workspace: he does not see it.
    let stranger = Access {
        maker: None,
        admin: None,
    };
    let bob = app(&w, w.bob, stranger, &kinds)?;
    assert_eq!(cancel(&w, &bob, &id).await?.0, StatusCode::NOT_FOUND);
    assert!(!cancel_asked(&w).await?);
    // As an admin he may; the deployment applies until the loop takes the cancel.
    let admin = Access {
        maker: Some(w.ann),
        admin: Some(w.bob),
    };
    let token = TokenId::from_uuid(Uuid::new_v4());
    let bob = app(&w, w.bob, admin, &kinds)?.layer(Extension(CallerToken(token)));
    let (status, answer) = cancel(&w, &bob, &id).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(answer["id"], id.as_str(), "{answer}");
    assert_eq!(answer["outcome"], "applying", "{answer}");
    assert!(cancel_asked(&w).await?);
    // Asking again, also as the owner, changes nothing and writes no second record.
    assert_eq!(cancel(&w, &ann, &id).await?.0, StatusCode::ACCEPTED);
    let cancels = actions(&w).await?;
    let cancels = cancels.iter().filter(|a| *a == CANCEL).count();
    assert_eq!(cancels, 1);
    // Each record names who asked; the admin's with their token and support id.
    let ann_id = Some(PersonId::from_uuid(w.ann).to_string());
    let bob_id = Some(PersonId::from_uuid(w.bob).to_string());
    let cancelled = named(&w, CANCEL).await?;
    let [(who, with, support)] = cancelled.as_slice() else {
        return Err(format!("not one record: {cancelled:?}").into());
    };
    assert_eq!((who, with), (&bob_id, &Some(token.to_string())));
    // The frame gives every request its support id.
    assert!(support.is_some());
    let created = named(&w, ACCEPT).await?;
    assert!(
        matches!(created.as_slice(), [(who, None, Some(_))] if *who == ann_id),
        "{created:?}"
    );
    // A deployment that is not the target's, or not one at all.
    let other = ProjectDeploymentId::from_uuid(Uuid::new_v4()).to_string();
    assert_eq!(cancel(&w, &ann, &other).await?.0, StatusCode::NOT_FOUND);
    assert_eq!(cancel(&w, &ann, "nope").await?.0, StatusCode::NOT_FOUND);
    // Once it has ended, a cancel is refused.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE project_deployments SET outcome = 'partial', ended_at = now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, answer) = cancel(&w, &ann, &id).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["class"], ENDED, "{answer}");
    Ok(())
}

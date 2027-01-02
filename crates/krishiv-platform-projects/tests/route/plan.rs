// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../targets/{target}/deployments:plan`: the rows the first plan makes, who may plan to which target, what a
//! plan compares and refuses, and what is stored.

use std::collections::BTreeMap;
use std::sync::Mutex;

use krishiv_platform_api::project_kind::{
    KindAction, KindChange, KindFuture, KindObject, ManagedFields, NeededRight, ProjectKind,
};
use krishiv_platform_projects::plan::{BUNDLE_GONE, LIVE_PLANS, TARGET_TAKEN};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ErrorCode, FieldProblem, ProjectPlanId};
use serde_json::json;

use super::*;

/// Schemas kept in memory, by name: an id and the managed fields. `create` on a name needs `blocked` to be off.
#[derive(Default)]
pub(super) struct Schemas {
    objects: Mutex<BTreeMap<String, (Uuid, ManagedFields)>>,
    pub(super) blocked: Mutex<bool>,
    /// The name whose next changes are refused, or fail as an internal error.
    pub(super) failing: Mutex<Option<(String, ErrorCode)>>,
    /// The object whose read fails.
    pub(super) unreadable: Mutex<Option<Uuid>>,
    /// Every change made, as `<action> <name>`.
    pub(super) applied: Mutex<Vec<String>>,
}

impl Schemas {
    pub(super) fn put(&self, name: &str, id: Uuid, fields: Value) {
        let fields = fields.as_object().cloned().unwrap_or_default();
        if let Ok(mut objects) = self.objects.lock() {
            objects.insert(name.to_owned(), (id, fields.into_iter().collect()));
        }
    }
}

impl Schemas {
    fn change(&self, change: KindChange<'_>) -> Result<Option<KindObject>, ApiError> {
        let failing = self.failing.lock().ok().and_then(|f| f.clone());
        if let Some((name, code)) = failing
            && name == change.name
        {
            return Err(ApiError::new(code, "The fake kind says no."));
        }
        if let Ok(mut applied) = self.applied.lock() {
            applied.push(format!("{:?} {}", change.action, change.name));
        }
        let Ok(mut objects) = self.objects.lock() else {
            return Ok(None);
        };
        if change.action == KindAction::Delete {
            objects.remove(change.name);
            return Ok(None);
        }
        objects.insert(change.name.to_owned(), (change.id, change.fields.clone()));
        Ok(Some(KindObject {
            version: format!("v{}", change.fields.len()),
            fields: change.fields.clone(),
        }))
    }
}

impl ProjectKind for Schemas {
    fn kind(&self) -> &'static str {
        "schema"
    }

    fn check(&self, _name: &str, spec: &Value) -> Result<ManagedFields, Vec<FieldProblem>> {
        match spec.as_object() {
            Some(map) if !map.contains_key("owner") => Ok(map.clone().into_iter().collect()),
            _ => Err(vec![FieldProblem {
                field: "owner".to_owned(),
                problem: "is not served".to_owned(),
            }]),
        }
    }

    fn read<'a>(&'a self, _: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, Option<KindObject>> {
        let found = self.objects.lock().ok().and_then(|objects| {
            objects
                .values()
                .find(|(at, _)| *at == id)
                .map(|(_, fields)| KindObject {
                    version: format!("v{}", fields.len()),
                    fields: fields.clone(),
                })
        });
        let fails = self.unreadable.lock().is_ok_and(|u| *u == Some(id));
        Box::pin(async move {
            if fails {
                return Err(ApiError::new(
                    ErrorCode::Internal,
                    "The fake kind cannot read.",
                ));
            }
            Ok(found)
        })
    }

    fn named<'a>(&'a self, _: &'a mut TenantTx, name: &'a str) -> KindFuture<'a, Option<Uuid>> {
        let id = self
            .objects
            .lock()
            .ok()
            .and_then(|objects| objects.get(name).map(|(id, _)| *id));
        Box::pin(async move { Ok(id) })
    }

    fn rights(&self, ws: &str, action: KindAction, name: &str) -> Vec<NeededRight> {
        let blocked = self.blocked.lock().is_ok_and(|b| *b);
        if action == KindAction::Create && blocked {
            return vec![NeededRight {
                verb: "create",
                resource_kind: "schema",
                params: vec![
                    ("ws".to_owned(), ws.to_owned()),
                    ("schema".to_owned(), name.to_owned()),
                ],
            }];
        }
        Vec::new()
    }

    fn lock<'a>(&'a self, _: &'a mut TenantTx, _: Uuid) -> KindFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn apply<'a>(
        &'a self,
        _: &'a mut TenantTx,
        change: KindChange<'a>,
    ) -> KindFuture<'a, Option<KindObject>> {
        let answer = self.change(change);
        Box::pin(async move { answer })
    }
}

pub(super) fn app_kinds(
    w: &World,
    who: Uuid,
    access: Access,
    kinds: &Arc<Schemas>,
) -> TestResult<Router> {
    app_kind(w, who, access, kinds.clone())
}

pub(super) fn app_kind(
    w: &World,
    who: Uuid,
    access: Access,
    kind: Arc<dyn ProjectKind>,
) -> TestResult<Router> {
    let access = Arc::new(access);
    let table = RouteTable::new(project_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(access.clone())
        .authenticate(Extension(Caller {
            org_id: w.org,
            principal_id: who,
        }));
    let projects = Projects::new(w.db.store.clone(), access, ROOMY).with_kinds([kind]);
    Ok(mount_projects(router, &projects)?.finish((), FrameConfig::default())?)
}

pub(super) const MAKER_ANN: fn(&World) -> Access = |w| Access {
    maker: Some(w.ann),
    admin: None,
};

/// Asks `app` for a plan of `target` in `sales`.
pub(super) async fn plan(
    w: &World,
    app: &Router,
    target: &str,
    body: &Value,
) -> TestResult<(StatusCode, Value)> {
    let ws = WorkspaceId::from_uuid(w.ws);
    let request = Request::post(format!(
        "/api/v1/w/{ws}/projects/sales/targets/{target}/deployments:plan"
    ))
    .header("content-type", "application/json")
    .body(Body::from(serde_json::to_vec(body)?))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

/// The body of a plan of the bundle `tar` with `resources`.
pub(super) fn body(tar: &[u8], resources: Value) -> Value {
    json!({"bundle": version(tar), "params": {"env": "prod"}, "resources": resources})
}

/// How many of each are stored: projects, target names, targets, plans.
pub(super) async fn counts(w: &World) -> TestResult<[i64; 4]> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let mut out = [0; 4];
    for (slot, count) in out.iter_mut().zip([
        "SELECT count(*) FROM projects",
        "SELECT count(*) FROM project_target_names",
        "SELECT count(*) FROM project_targets",
        "SELECT count(*) FROM project_plans",
    ]) {
        *slot = sqlx::query_scalar(count).fetch_one(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(out)
}

pub(super) async fn actions(w: &World) -> TestResult<Vec<String>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let actions = sqlx::query_scalar("SELECT action FROM audit_records ORDER BY action")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(actions)
}

#[tokio::test]
async fn the_first_plan_makes_the_project_and_the_target_and_stores_the_plan() -> TestResult {
    let w = world().await?;
    let app = app_kinds(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    assert_eq!(
        put(&w, &app, "sales", &version(b"tar"), b"tar").await?.0,
        StatusCode::NO_CONTENT
    );
    let (status, answer) = plan(&w, &app, "prod", &body(b"tar", json!([]))).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(
        answer["id"]
            .as_str()
            .is_some_and(|id| id.parse::<ProjectPlanId>().is_ok()),
        "{answer}"
    );
    assert_eq!(answer["target"], "prod");
    assert_eq!(answer["base"], Value::Null);
    assert_eq!(answer["base_deployment"], Value::Null);
    assert_eq!(answer["version"], version(b"tar"));
    assert_eq!(answer["changes"], json!([]));
    assert_eq!(answer["unchanged"], false);
    assert!(
        answer["expires_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert_eq!(counts(&w).await?, [1, 1, 1, 1]);
    assert_eq!(actions(&w).await?, ["project_target.create"]);
    // The next plan makes nothing more, and records nothing.
    let (status, _) = plan(&w, &app, "prod", &body(b"tar", json!([]))).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(counts(&w).await?, [1, 1, 1, 2]);
    assert_eq!(actions(&w).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_plan_names_only_its_makers_own_upload() -> TestResult {
    let w = world().await?;
    let ann = app_kinds(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    let bob = app_kinds(
        &w,
        w.bob,
        Access {
            maker: Some(w.bob),
            admin: None,
        },
        &Arc::default(),
    )?;
    put(&w, &bob, "sales", &version(b"tar"), b"tar").await?;
    let (status, answer) = plan(&w, &ann, "prod", &body(b"tar", json!([]))).await?;
    assert_eq!(status, StatusCode::GONE, "{answer}");
    assert_eq!(answer["error"]["class"], BUNDLE_GONE);
    assert_eq!(counts(&w).await?, [0, 0, 0, 0]);
    Ok(())
}

#[tokio::test]
async fn who_may_plan_to_a_shared_target() -> TestResult {
    let w = world().await?;
    w.target().await?;
    let kinds = Arc::default();
    let carl = principal(&w, "person", "Carl", Some("carl@example.com")).await?;
    let as_bob = |maker: bool, admin: bool| Access {
        maker: maker.then_some(w.bob),
        admin: admin.then_some(w.bob),
    };
    // Bob uploads as a holder of `CREATE PROJECT`, which every case below needs for the upload.
    let uploader = app_kinds(&w, w.bob, as_bob(true, false), &kinds)?;
    put(&w, &uploader, "sales", &version(b"tar"), b"tar").await?;
    let taken = plan(&w, &uploader, "prod", &body(b"tar", json!([]))).await?;
    assert_eq!(taken.0, StatusCode::CONFLICT, "{}", taken.1);
    assert_eq!(taken.1["error"]["class"], TARGET_TAKEN);
    let member = app_kinds(&w, w.bob, as_bob(false, false), &kinds)?;
    assert_eq!(
        plan(&w, &member, "prod", &body(b"tar", json!([]))).await?.0,
        StatusCode::NOT_FOUND
    );
    // Without the right, a new target or project is not there either.
    assert_eq!(
        plan(&w, &member, "stage", &body(b"tar", json!([])))
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    let admin = app_kinds(&w, w.bob, as_bob(false, true), &kinds)?;
    assert_eq!(
        plan(&w, &admin, "prod", &body(b"tar", json!([]))).await?.0,
        StatusCode::OK
    );
    // Carl has no upload: the bundle is gone for him, whoever owns the target.
    let carl = app_kinds(&w, carl, NOBODY_MAKES, &kinds)?;
    assert_eq!(
        plan(&w, &carl, "prod", &body(b"tar", json!([]))).await?.0,
        StatusCode::GONE
    );
    let isolated = json!({"bundle": version(b"tar"), "isolate": "per-user"});
    let other = plan(&w, &uploader, "prod", &isolated).await?;
    assert_eq!(other.0, StatusCode::BAD_REQUEST, "{}", other.1);
    Ok(())
}

const NOBODY_MAKES: Access = Access {
    maker: None,
    admin: None,
};

#[tokio::test]
async fn every_member_makes_their_own_row_of_a_per_person_target() -> TestResult {
    let w = world().await?;
    let kinds = Arc::default();
    let ann = app_kinds(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    let bob = app_kinds(&w, w.bob, NOBODY_MAKES, &kinds)?;
    let ws = WorkspaceId::from_uuid(w.ws);
    for (who, app) in [(w.ann, &ann), (w.bob, &bob)] {
        let request =
            Request::post(format!("/api/v1/w/{ws}/projects:suffix")).body(Body::empty())?;
        assert_eq!(
            app.clone().oneshot(request).await?.status(),
            StatusCode::OK,
            "{who}"
        );
    }
    put(&w, &ann, "sales", &version(b"tar"), b"tar").await?;
    let per_user = |resources: Value| json!({"bundle": version(b"tar"), "isolate": "per-user", "resources": resources});
    // A name that is not Ann's own is a problem, and nothing is made.
    let (status, answer) = plan(
        &w,
        &ann,
        "dev",
        &per_user(json!([{"address": "schema/w.s", "spec": {}}])),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(counts(&w).await?, [0, 0, 0, 0]);
    let (status, answer) = plan(
        &w,
        &ann,
        "dev",
        &per_user(json!([{"address": "schema/w.s_ann", "spec": {}}])),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["changes"],
        json!([{"address": "schema/w.s_ann", "action": "create"}])
    );
    let mut made = actions(&w).await?;
    made.sort();
    assert_eq!(
        made,
        ["project_target.create", "project_target_name.create"]
    );
    // Bob may upload now, and plan to his own row; a shared plan to the same name is refused.
    put(&w, &bob, "sales", &version(b"tar"), b"tar").await?;
    let (status, answer) = plan(&w, &bob, "dev", &per_user(json!([]))).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let shared = plan(&w, &bob, "dev", &body(b"tar", json!([]))).await?;
    assert_eq!(shared.0, StatusCode::CONFLICT, "{}", shared.1);
    assert_eq!(counts(&w).await?, [1, 1, 2, 2]);
    // An agent has no row.
    let agent = principal(&w, "agent", "Helper", None).await?;
    let agent_app = app_kinds(&w, agent, NOBODY_MAKES, &kinds)?;
    w.exec(
        "INSERT INTO project_suffixes (org_id, workspace_id, person_id, suffix) VALUES ($1, $2, $3, 'helper')",
        &[agent],
        &[],
    )
    .await?;
    w.exec(
        "INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash) \
         VALUES ($1, $2, $3, 'sales', $4, $5)",
        &[Uuid::new_v4(), agent],
        &[b"tar"],
    )
    .await?;
    assert_eq!(
        plan(&w, &agent_app, "dev", &per_user(json!([]))).await?.0,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
async fn a_plan_compares_what_is_managed_what_is_there_and_what_is_declared() -> TestResult {
    let w = world().await?;
    let target = w.target().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let app = app_kinds(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    put(&w, &app, "sales", &version(b"tar"), b"tar").await?;
    let [kept, changed, gone, other] = [(); 4].map(|()| Uuid::new_v4());
    kinds.put("w.same", kept, json!({"comment": "a"}));
    kinds.put("w.edited", changed, json!({"comment": "by hand"}));
    kinds.put("w.theirs", other, json!({}));
    for (id, address) in [
        (kept, "schema/w.same"),
        (changed, "schema/w.edited"),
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
    // A name that another object holds is refused, and nothing is stored.
    let declared = json!([
        {"address": "schema/w.same", "spec": {"comment": "a"}},
        {"address": "schema/w.edited", "spec": {"comment": "b"}},
        {"address": "schema/w.theirs", "spec": {}},
    ]);
    let (status, answer) = plan(&w, &app, "prod", &body(b"tar", declared)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(
        answer["error"]["details"][0]["field"],
        "resources.schema/w.theirs"
    );
    assert_eq!(counts(&w).await?[3], 0);
    assert_eq!(
        answer["error"]["details"][0]["problem"],
        "the name is not available; a project cannot take over an object yet"
    );
    // One answer lists every problem: a spec its kind refuses, a secret parameter and a name another object holds.
    let mixed = json!({"bundle": version(b"tar"), "params": {"db_url": "postgres://u:hunter2@h/db"}, "resources": [
        {"address": "schema/w.new", "spec": {"owner": "x"}},
        {"address": "schema/w.theirs", "spec": {}},
    ]});
    let (status, answer) = plan(&w, &app, "prod", &mixed).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    let fields: Vec<_> = answer["error"]["details"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| p["field"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        fields,
        [
            "params.db_url",
            "resources.schema/w.new.spec.owner",
            "resources.schema/w.theirs"
        ]
    );
    assert!(!answer.to_string().contains("hunter2"), "{answer}");
    assert_eq!(counts(&w).await?[3], 0);
    let declared = json!([
        {"address": "schema/w.same", "spec": {"comment": "a"}},
        {"address": "schema/w.edited", "spec": {"comment": "b"}},
        {"address": "schema/w.new", "spec": {}},
    ]);
    let (status, answer) = plan(&w, &app, "prod", &body(b"tar", declared.clone())).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["changes"],
        json!([
            {"address": "schema/w.edited", "action": "update", "fields": ["comment"]},
            {"address": "schema/w.new", "action": "create"},
            {"address": "schema/w.dropped", "action": "delete"},
        ])
    );
    assert_eq!(
        answer["drift"],
        json!([
            {"address": "schema/w.dropped", "kept": false},
            {"address": "schema/w.edited", "field": "comment", "kept": false},
        ])
    );
    // Without the right to make a schema, nothing is stored and the change is named.
    if let Ok(mut blocked) = kinds.blocked.lock() {
        *blocked = true;
    }
    let (status, answer) = plan(&w, &app, "prod", &body(b"tar", declared)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(counts(&w).await?[3], 1);
    // A spec its kind refuses is a problem with its field.
    let bad = json!([{"address": "schema/w.new", "spec": {"owner": "x"}}]);
    let (status, answer) = plan(&w, &app, "prod", &body(b"tar", bad)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        answer["error"]["details"][0]["field"],
        "resources.schema/w.new.spec.owner"
    );
    Ok(())
}

#[tokio::test]
async fn a_target_keeps_its_newest_live_plans() -> TestResult {
    let w = world().await?;
    let app = app_kinds(&w, w.ann, MAKER_ANN(&w), &Arc::default())?;
    put(&w, &app, "sales", &version(b"tar"), b"tar").await?;
    let mut ids = Vec::new();
    for _ in 0..=LIVE_PLANS {
        let (status, answer) = plan(&w, &app, "prod", &body(b"tar", json!([]))).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        ids.push(answer["id"].as_str().unwrap_or_default().to_owned());
    }
    assert_eq!(counts(&w).await?[3], LIVE_PLANS);
    let first = ids[0]
        .parse::<ProjectPlanId>()
        .map_err(|e| format!("{e:?}"))?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let left: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM project_plans WHERE id = $1)")
            .bind(first.as_uuid())
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    assert!(!left);
    Ok(())
}

#[test]
fn the_document_has_the_plan_route() -> TestResult {
    let table = RouteTable::new(project_entries()).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let path = "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan";
    let post = &doc["paths"][path]["post"];
    assert_eq!(post["operationId"], "plan_project_deployment");
    assert!(
        post["requestBody"]["content"]["application/json"].is_object(),
        "{post}"
    );
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET`, `POST` and `DELETE /api/v1/w/{ws}/grants` through the frame with `DecisionCheck`, against a test
//! database: the decision on the body's object, `grant_write`'s records, the refusals and their denied records,
//! the answer's rows, sources and warnings, and who sees which rows; `POST /api/v1/w/{ws}/access:explain`; and
//! `GET /api/v1/w/{ws}/shared` with its visible-set paging; and the role-binding routes of a workspace and of the
//! organization; and the organization's grants (`/api/v1/org/grants`).

use std::error::Error;
use std::sync::{Arc, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_access::decision::{Kind, Node, Verb};
use krishiv_platform_access::explain::mount_explain;
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    AGENT_GRANT_NOT_ALLOWED, GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, created_in,
    grantable, mount_grants, workspace_named,
};
use krishiv_platform_access::grants;
use krishiv_platform_access::org_grant_routes::{OrgGrantRoutes, mount_org_grants};
use krishiv_platform_access::role_routes::{LAST_ADMIN, RoleRoutes, mount_roles};
use krishiv_platform_access::roles;
use krishiv_platform_access::shared::mount_shared;
use krishiv_platform_access::workspace_admin::LockedManage;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::workspace_admin::WorkspaceAdmin as _;
use krishiv_platform_api::{ApiRouter, Caller, CallerToken, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::Store;
use krishiv_platform_store::ways_in::{self, ADMINS_WOULD_LOSE_ACCESS};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    PersonId, PlatformId, ServicePrincipalId, TeamId, TokenId, WorkspaceId,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

/// The denial clock of every router here: one minute, taken once, so a case's denials never split across two
/// minutes' counters (`count_denial` counts in the caller's minute).
fn denial_clock() -> Arc<dyn krishiv_platform_types::clock::Clock> {
    static START: OnceLock<jiff::Timestamp> = OnceLock::new();
    Arc::new(ManualClock::at(*START.get_or_init(jiff::Timestamp::now)))
}

type TestResult = Result<(), Box<dyn Error>>;

/// The one compute of the test, `compute/<uuid>`, owned by `owner`.
struct ComputeObject {
    id: Uuid,
    owner: Uuid,
}

impl ObjectPath for ComputeObject {
    fn path<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            Ok((id.parse::<Uuid>().ok() == Some(self.id)).then(|| {
                vec![
                    workspace_named(workspace),
                    Named {
                        node: Node {
                            kind: Kind::Compute,
                            id: self.id.to_string(),
                            owner: Some(self.owner),
                        },
                        wire: self.id.to_string(),
                    },
                ]
            }))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                let path = self.path(store, org, workspace, id).await?;
                out.push(path.map(|path| Listed {
                    path,
                    name: "c".to_owned(),
                }));
            }
            Ok(out)
        })
    }
}

/// One organization and workspace. `admin` (person, role admin), `viewer` (person, member, in `team`, which is
/// bound `viewer`), `sp` (service principal, member), `agent` (agent, member), `stranger` (person, nothing),
/// `outsider` (service principal, not a member).
/// The client every request of these tests names.
const USER_AGENT: &str = "grant-routes-test/1";

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    viewer: Uuid,
    team: Uuid,
    sp: Uuid,
    agent: Uuid,
    stranger: Uuid,
    outsider: Uuid,
    compute: Uuid,
    /// The bearer token every request is sent with; `None` for a session.
    token: Option<CallerToken>,
}

async fn exec(
    db: &TestDb,
    org: Uuid,
    ws: Option<Uuid>,
    sql: &'static str,
    binds: &[Uuid],
) -> TestResult {
    let mut tx = match ws {
        Some(ws) => db.store.workspace(org, ws).await?,
        None => db.store.organization(org).await?,
    };
    let mut query = sqlx::query(sql);
    for b in binds {
        query = query.bind(*b);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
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
         VALUES ($1, $2, 'a', 'a', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let ids: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
    let (admin, viewer, team, sp, agent, stranger, outsider, compute) = (
        ids[0], ids[1], ids[2], ids[3], ids[4], ids[5], ids[6], ids[7],
    );
    exec(
        &db,
        org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', 'Admin', 'admin', 'admin@example.com', 'admin@example.com'), \
         ($1, $3, 'person', 'Viewer', 'viewer', 'viewer@example.com', 'viewer@example.com'), \
         ($1, $4, 'team', 'Team', 'team', NULL, NULL), ($1, $5, 'service', 'Sp', 'sp', NULL, NULL), \
         ($1, $6, 'agent', 'Agent', 'agent', NULL, NULL), \
         ($1, $7, 'person', 'Stranger', 'stranger', 'stranger@example.com', 'stranger@example.com'), \
         ($1, $8, 'service', 'Outsider', 'outsider', NULL, NULL)",
        &[org, admin, viewer, team, sp, agent, stranger, outsider],
    )
    .await?;
    exec(
        &db,
        org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[org, team, viewer],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES \
         ($1, $2, $3, $3), ($1, $2, $4, $3), ($1, $2, $5, $3), ($1, $2, $6, $3)",
        &[org, ws, admin, viewer, sp, agent],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES \
         ($1, $2, $3, 'admin', $3), ($1, $2, $4, 'viewer', $3)",
        &[org, ws, admin, team],
    )
    .await?;
    Ok(World {
        db,
        org,
        ws,
        admin,
        viewer,
        team,
        sp,
        agent,
        stranger,
        outsider,
        compute,
        token: None,
    })
}

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let entries = vec![
            &grants::GRANTS,
            &grants::GRANT_ADD,
            &grants::GRANT_REMOVE,
            &grants::EXPLAIN,
            &grants::SHARED,
            &roles::BINDINGS,
            &roles::BINDING_PUT,
            &roles::ORG_BINDINGS,
            &roles::ORG_BINDING_PUT,
            &grants::ORG_GRANTS,
            &grants::ORG_GRANT_ADD,
            &grants::ORG_GRANT_REMOVE,
        ];
        let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
        let check = DecisionCheck::new(self.db.store.clone(), Arc::new(Cache::default()));
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(check))
            .denials(Denials::new(self.db.store.clone(), denial_clock()))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }));
        let routes = GrantRoutes::new(self.db.store.clone())
            .with_clock(denial_clock())
            .with(
                Kind::Compute,
                Arc::new(ComputeObject {
                    id: self.compute,
                    owner: self.admin,
                }),
            );
        let router = mount_shared(
            mount_explain(mount_grants(router, &routes)?, &routes)?,
            &routes,
        )?;
        let router = mount_roles(
            router,
            &RoleRoutes::new(self.db.store.clone()).with_clock(denial_clock()),
        )?;
        let router = mount_org_grants(
            router,
            &OrgGrantRoutes::new(self.db.store.clone()).with_clock(denial_clock()),
        )?;
        let app = router.finish((), FrameConfig::default())?;
        Ok(match self.token {
            Some(token) => app.layer(Extension(token)),
            None => app,
        })
    }

    fn ws_id(&self) -> String {
        WorkspaceId::from_uuid(self.ws).to_string()
    }

    fn ws_object(&self) -> String {
        format!("workspace/{}", self.ws_id())
    }

    fn compute_object(&self) -> String {
        format!("compute/{}", self.compute)
    }

    async fn send(
        &self,
        who: Uuid,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("user-agent", USER_AGENT);
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    async fn post(&self, who: Uuid, body: Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/grants", self.ws_id());
        self.send(who, "POST", &uri, Some(body)).await
    }

    async fn explain(&self, who: Uuid, body: Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/access:explain", self.ws_id());
        self.send(who, "POST", &uri, Some(body)).await
    }

    async fn delete(&self, who: Uuid, body: Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/grants", self.ws_id());
        self.send(who, "DELETE", &uri, Some(body)).await
    }

    async fn get(
        &self,
        who: Uuid,
        object: &str,
        grantee: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut uri = format!("/api/v1/w/{}/grants?object={object}", self.ws_id());
        if let Some(g) = grantee {
            uri.push_str(&format!("&grantee={g}"));
        }
        self.send(who, "GET", &uri, None).await
    }

    /// `(verb, grantee_id)` of every grant row on the object.
    async fn rows(
        &self,
        object_type: &str,
        object_id: &str,
    ) -> Result<Vec<(String, Uuid)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT verb, grantee_id FROM grants WHERE object_type = $1 AND object_id = $2 ORDER BY verb, grantee_id",
        )
        .bind(object_type)
        .bind(object_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// `(action, outcome, reason_class)` of every record, oldest first.
    async fn records(&self) -> Result<Vec<(String, String, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT action, outcome, reason_class FROM audit_records ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

fn person(id: Uuid) -> String {
    PersonId::from_uuid(id).to_string()
}

fn sp(id: Uuid) -> String {
    ServicePrincipalId::from_uuid(id).to_string()
}

/// `(grantee id, verb, source)` of an answer's items, `source` as JSON text.
fn items(answer: &Value) -> Vec<(String, String, String)> {
    answer["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|i| {
                    (
                        i["grantee"]["id"].as_str().unwrap_or_default().to_owned(),
                        i["verb"].as_str().unwrap_or_default().to_owned(),
                        i["source"].to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn class(answer: &Value) -> &str {
    answer["error"]["class"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn an_admin_adds_and_removes_a_grant_with_records_and_answers() -> TestResult {
    let w = world().await?;
    let (status, answer) = w
        .post(
            w.admin,
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE", "RUN CODE"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let got = items(&answer);
    assert!(
        got.contains(&(sp(w.sp), "USE".into(), "\"direct\"".into())),
        "{got:?}"
    );
    assert!(
        got.contains(&(sp(w.sp), "RUN CODE".into(), "\"direct\"".into())),
        "{got:?}"
    );
    assert!(
        got.contains(&(
            person(w.admin),
            "MANAGE".into(),
            r#"{"role":"admin"}"#.into()
        )),
        "{got:?}"
    );
    assert!(
        answer["items"][0]["grantee"]["name"].is_string(),
        "{answer}"
    );
    let ws = w.ws.to_string();
    assert_eq!(
        w.rows("workspace", &ws).await?,
        vec![("RUN CODE".to_owned(), w.sp), ("USE".to_owned(), w.sp)]
    );
    // An add that exists is no change: no record more.
    let (status, _) = w
        .post(
            w.admin,
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = w
        .delete(
            w.admin,
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        w.rows("workspace", &ws).await?,
        vec![("RUN CODE".to_owned(), w.sp)]
    );
    // The records name the object as the API does, the same in all three outcomes.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let named: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT object_id FROM audit_records WHERE object_kind = 'workspace'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(named, vec![w.ws_id()]);
    let records: Vec<(String, String)> = w
        .records()
        .await?
        .into_iter()
        .map(|(a, o, _)| (a, o))
        .collect();
    assert_eq!(
        records,
        vec![
            ("grant.create".to_owned(), "allowed".to_owned()),
            ("grant.create".to_owned(), "allowed".to_owned()),
            ("grant.delete".to_owned(), "allowed".to_owned()),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_member_without_manage_is_refused_and_recorded_a_stranger_gets_404() -> TestResult {
    let w = world().await?;
    let body = json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]});
    let (status, answer) = w.post(w.viewer, body.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (status, _) = w.delete(w.viewer, body.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = w.post(w.stranger, body).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(w.rows("workspace", &w.ws.to_string()).await?.is_empty());
    let records: Vec<(String, String)> = w
        .records()
        .await?
        .into_iter()
        .map(|(a, o, _)| (a, o))
        .collect();
    assert_eq!(
        records,
        vec![
            ("grant.create".to_owned(), "denied".to_owned()),
            ("grant.delete".to_owned(), "denied".to_owned()),
            // The stranger's: the workspace is there, and hidden from it.
            ("grant.create".to_owned(), "denied".to_owned()),
        ]
    );
    // The reason is the one the flood counter keys on (Fable adbc678c6 nit 1).
    let reasons: Vec<Option<String>> = w.records().await?.into_iter().map(|r| r.2).collect();
    assert_eq!(
        reasons,
        ["permission_denied", "permission_denied", "hidden_object"].map(|r| Some(r.to_owned()))
    );
    Ok(())
}

#[tokio::test]
async fn an_agent_is_never_granted_manage_and_the_refusal_is_recorded() -> TestResult {
    let w = world().await?;
    let (status, answer) = w
        .post(
            w.admin,
            json!({"object": w.ws_object(), "grantee": sp(w.agent), "verbs": ["USE", "MANAGE"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(class(&answer), AGENT_GRANT_NOT_ALLOWED, "{answer}");
    assert!(w.rows("workspace", &w.ws.to_string()).await?.is_empty());
    assert_eq!(
        w.records().await?,
        vec![(
            "grant.create".to_owned(),
            "denied".to_owned(),
            Some(AGENT_GRANT_NOT_ALLOWED.to_owned())
        )]
    );
    // `USE` alone is the agent's to have.
    let (status, _) = w
        .post(
            w.admin,
            json!({"object": w.ws_object(), "grantee": sp(w.agent), "verbs": ["USE"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    Ok(())
}

#[test]
fn read_is_granted_on_a_catalog_and_a_schema_and_not_on_the_workspace() {
    for kind in [Kind::Catalog, Kind::ForeignCatalog, Kind::Schema, Kind::Tag] {
        assert!(grantable(kind, Verb::Read), "{kind:?}");
    }
    for kind in [Kind::Workspace, Kind::Compute, Kind::Connection] {
        assert!(!grantable(kind, Verb::Read), "{kind:?}");
    }
    // Only reading: a container is not written to as a whole.
    for kind in [Kind::Catalog, Kind::ForeignCatalog, Kind::Schema] {
        assert!(!grantable(kind, Verb::Write), "{kind:?}");
    }
}

#[test]
fn a_kind_is_created_in_one_container_and_a_branch_in_the_workspace() {
    for created in Kind::ALL {
        let within: Vec<Kind> = Kind::ALL
            .into_iter()
            .filter(|kind| created_in(created, *kind))
            .collect();
        let expected: &[Kind] = match created {
            Kind::Workspace | Kind::VolumePath => &[],
            Kind::ForeignCatalog => &[Kind::Connection],
            Kind::ExternalLocation => &[Kind::StorageCredential],
            Kind::Schema => &[Kind::Catalog],
            Kind::Table
            | Kind::View
            | Kind::MetricView
            | Kind::MaterializedView
            | Kind::StreamingTable
            | Kind::Volume
            | Kind::Function
            | Kind::Secret => &[Kind::Schema],
            _ => &[Kind::Workspace],
        };
        assert_eq!(within, expected, "{created:?}");
        // What is created somewhere, its container takes a `CREATE` of.
        assert!(within.iter().all(|k| grantable(*k, Verb::Create(created))));
    }
}

#[tokio::test]
async fn a_grant_change_to_no_principal_leaves_one_failed_record_and_no_row() -> TestResult {
    let w = world().await?;
    let nobody = Uuid::new_v4();
    let body = |grantee: &str| json!({ "object": w.ws_object(), "grantee": grantee, "verbs": ["RUN CODE", "USE", "USE"] });
    let before = w.rows("workspace", &w.ws.to_string()).await?;
    let (status, answer) = w.post(w.admin, body(&sp(nobody))).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    // A team's uuid under a person's prefix names no principal either.
    let (status, answer) = w.delete(w.admin, body(&person(w.team))).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(w.rows("workspace", &w.ws.to_string()).await?, before);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows: Vec<(String, String, String, String, String, Value)> = sqlx::query_as(
        "SELECT action, outcome, reason_class, principal_id, object_id, details FROM audit_records ORDER BY at, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let failed = |action: &str, grantee: Uuid| {
        (
            action.to_owned(),
            "failed".to_owned(),
            "invalid_request".to_owned(),
            person(w.admin),
            w.ws_id(),
            json!({ "grantee_id": grantee.to_string(), "verbs": "RUN CODE,USE" }),
        )
    };
    assert_eq!(
        rows,
        vec![
            failed("grant.create", nobody),
            failed("grant.delete", w.team)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn access_records_name_the_client_like_every_other_record() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    let (status, answer) = w
        .post(
            w.admin,
            json!({ "object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"] }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = w
        .post(
            w.admin,
            json!({ "object": w.ws_object(), "grantee": sp(w.agent), "verbs": ["MANAGE"] }),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    let (status, answer) = w
        .put_roles(w.admin, &w.ws_binding(&sp(w.sp)), json!(["viewer"]))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = w
        .explain(
            w.admin,
            json!({ "object": w.ws_object(), "principal": sp(w.sp), "verb": "USE" }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    for (grantee, wanted) in [
        (w.viewer, StatusCode::OK),
        (w.agent, StatusCode::BAD_REQUEST),
    ] {
        let grantee = if grantee == w.agent {
            sp(grantee)
        } else {
            person(grantee)
        };
        let (status, answer) = w
            .org_grant(
                w.admin,
                "POST",
                json!({ "object": w.team_object(), "grantee": grantee, "verbs": ["MANAGE"] }),
            )
            .await?;
        assert_eq!(status, wanted, "{answer}");
    }

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let workspace: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT action, user_agent FROM audit_records ORDER BY at, id")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let organization: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT action, user_agent FROM org_audit_records ORDER BY at, id")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    let named = |action: &str| (action.to_owned(), Some(USER_AGENT.to_owned()));
    assert_eq!(
        workspace,
        vec![
            named("grant.create"),
            named("grant.create"),
            named("role_binding.set"),
            named("access.explain"),
        ]
    );
    assert_eq!(
        organization,
        vec![named("org_grant.create"), named("org_grant.create")]
    );
    Ok(())
}

#[tokio::test]
async fn bad_bodies_are_400_and_unknown_objects_404() -> TestResult {
    let w = world().await?;
    let cases = [
        (
            json!({"object": "nothing/x", "grantee": sp(w.sp), "verbs": ["USE"]}),
            "object",
        ),
        (
            json!({"object": "workspace", "grantee": sp(w.sp), "verbs": ["USE"]}),
            "object",
        ),
        (
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": []}),
            "verbs",
        ),
        (
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["READ"]}),
            "verbs[0]",
        ),
        (
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["FLY"]}),
            "verbs[0]",
        ),
        (
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["CREATE"]}),
            "kind",
        ),
        (
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"], "kind": "job"}),
            "kind",
        ),
        // A table is created in a schema: on the workspace the row would give nothing.
        (
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["CREATE"], "kind": "table"}),
            "kind",
        ),
        (
            json!({"object": w.ws_object(), "grantee": "nobody", "verbs": ["USE"]}),
            "grantee",
        ),
        (
            json!({"object": w.ws_object(), "grantee": sp(Uuid::new_v4()), "verbs": ["USE"]}),
            "grantee",
        ),
        // A real principal's uuid under another kind's prefix names no principal.
        (
            json!({"object": w.ws_object(), "grantee": person(w.team), "verbs": ["USE"]}),
            "grantee",
        ),
        (
            json!({"object": w.ws_object(), "grantee": person(w.sp), "verbs": ["USE"]}),
            "grantee",
        ),
    ];
    for (body, field) in cases {
        let (status, answer) = w.post(w.admin, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {answer}");
        assert_eq!(
            answer["error"]["details"][0]["field"], field,
            "{body} -> {answer}"
        );
    }
    let (status, _) = w
        .post(w.admin, json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["CREATE"], "kind": "job"}))
        .await?;
    assert_eq!(status, StatusCode::OK);
    // A removal still takes that kind: a row from before the rule is not kept for ever.
    let gone = w
        .delete(w.admin, json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["CREATE"], "kind": "table"}))
        .await?;
    assert_eq!(gone.0, StatusCode::NO_CONTENT, "{}", gone.1);
    let other = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    for object in [
        format!("workspace/{other}"),
        format!("compute/{}", Uuid::new_v4()),
        "job/x".to_owned(),
    ] {
        let (status, answer) = w
            .post(
                w.admin,
                json!({"object": object, "grantee": sp(w.sp), "verbs": ["MANAGE"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{object} -> {answer}");
    }
    Ok(())
}

#[tokio::test]
async fn the_answer_shows_inherited_rows_warnings_and_only_ones_own_rows_without_manage()
-> TestResult {
    let w = world().await?;
    let ws = w.ws_object();
    let compute = w.compute_object();
    // `sp` holds MANAGE on the workspace, so RUN on the compute is already inherited; `outsider` is no member
    // (no USE on the workspace), so its RUN on the compute gives nothing; the viewer's team gets RUN directly.
    for (object, grantee, verb) in [
        (&ws, sp(w.sp), "MANAGE"),
        (&compute, sp(w.sp), "RUN"),
        (&compute, sp(w.outsider), "RUN"),
        (&compute, TeamId::from_uuid(w.team).to_string(), "RUN"),
    ] {
        let (status, answer) = w
            .post(
                w.admin,
                json!({"object": object, "grantee": grantee, "verbs": [verb]}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    let (status, answer) = w.get(w.admin, &compute, None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["owner"]["id"], person(w.admin));
    let got = items(&answer);
    let from_ws = json!({"inherited_from": ws}).to_string();
    assert!(
        got.contains(&(sp(w.sp), "MANAGE".into(), from_ws)),
        "{got:?}"
    );
    assert!(
        got.contains(&(sp(w.outsider), "RUN".into(), "\"direct\"".into())),
        "{got:?}"
    );
    let team = TeamId::from_uuid(w.team).to_string();
    assert!(
        got.contains(&(team.clone(), "RUN".into(), r#"{"role":"viewer"}"#.into())),
        "{got:?}"
    );
    let warnings: Vec<(String, String)> = answer["warnings"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    (
                        x["code"].as_str().unwrap_or_default().to_owned(),
                        x["grantee"]["id"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        warnings.contains(&("already_inherited".into(), sp(w.sp))),
        "{warnings:?}"
    );
    assert!(
        warnings.contains(&("parent_not_visible".into(), sp(w.outsider))),
        "{warnings:?}"
    );

    // The viewer manages nothing: only its team's rows, and the owner.
    let (status, answer) = w.get(w.viewer, &compute, None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let got = items(&answer);
    assert!(
        !got.is_empty() && got.iter().all(|(g, _, _)| *g == team),
        "{got:?}"
    );
    assert!(
        answer["warnings"].as_array().is_some_and(Vec::is_empty),
        "{answer}"
    );
    assert_eq!(answer["owner"]["id"], person(w.admin));

    // `grantee=` keeps that principal's rows (and its teams'); the owner only when it is the owner.
    let (status, answer) = w.get(w.admin, &compute, Some(&sp(w.outsider))).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let got = items(&answer);
    assert!(
        !got.is_empty() && got.iter().all(|(g, _, _)| *g == sp(w.outsider)),
        "{got:?}"
    );
    assert!(answer.get("owner").is_none(), "{answer}");

    // Without MANAGE, asking about somebody else of one's own team answers as asking about anybody does: the team's
    // rows would say that both are in it.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(w.org)
        .bind(w.team)
        .bind(w.outsider)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for other in [w.outsider, w.sp] {
        let (status, answer) = w.get(w.viewer, &compute, Some(&sp(other))).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(items(&answer).is_empty(), "{answer}");
        assert_eq!(answer["warnings"], json!([]), "{answer}");
        assert!(answer.get("owner").is_none(), "{answer}");
    }
    // About oneself and one's own team the rows stay, and who manages the object sees the other's teams too.
    for (who, about) in [
        (w.viewer, person(w.viewer)),
        (w.viewer, team.clone()),
        (w.admin, sp(w.outsider)),
    ] {
        let (status, answer) = w.get(who, &compute, Some(&about)).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(
            items(&answer).iter().any(|(g, _, _)| *g == team),
            "{about}: {answer}"
        );
    }

    // A stranger cannot see the workspace: 404.
    let (status, _) = w.get(w.stranger, &compute, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// `(object, verb, held_by, through, role)` of one link of an explanation's chain.
type Link = (String, String, String, Option<String>, Option<String>);

/// See [`Link`].
fn chain(answer: &Value) -> Vec<Link> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    answer["chain"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|l| {
                    (
                        text(&l["object"]).unwrap_or_default(),
                        text(&l["verb"]).unwrap_or_default(),
                        text(&l["held_by"]).unwrap_or_default(),
                        text(&l["through"]),
                        text(&l["role"]),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn explaining_oneself_answers_the_chain_unrecorded_and_a_hidden_object_is_404() -> TestResult
{
    let w = world().await?;
    let team = Some(TeamId::from_uuid(w.team).to_string());
    let (status, answer) = w
        .explain(
            w.viewer,
            json!({"verb": "RUN", "object": w.compute_object()}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed"], true, "{answer}");
    assert_eq!(
        chain(&answer),
        vec![
            (
                w.ws_object(),
                "USE".into(),
                "role".into(),
                team.clone(),
                Some("viewer".into())
            ),
            // A role sits on the workspace, so its link names the workspace, not the compute.
            (
                w.ws_object(),
                "RUN".into(),
                "role".into(),
                team,
                Some("viewer".into())
            ),
        ]
    );
    // The service principal holds nothing on the compute: it cannot see it.
    let (status, _) = w
        .explain(w.sp, json!({"verb": "RUN", "object": w.compute_object()}))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = w
        .post(
            w.admin,
            json!({"object": w.compute_object(), "grantee": sp(w.sp), "verbs": ["RUN"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    // Now it sees the compute; `MANAGE` is the missing link, and its own id counts as asking about itself.
    let (status, answer) = w
        .explain(
            w.sp,
            json!({"verb": "MANAGE", "object": w.compute_object(), "principal": sp(w.sp)}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed"], false, "{answer}");
    assert_eq!(
        chain(&answer).last(),
        Some(&(
            w.compute_object(),
            "MANAGE".into(),
            "missing".into(),
            None,
            None
        ))
    );
    let records: Vec<String> = w.records().await?.into_iter().map(|(a, _, _)| a).collect();
    assert_eq!(records, vec!["grant.create".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn explaining_another_needs_manage_and_is_recorded() -> TestResult {
    let w = world().await?;
    let (status, _) = w
        .post(
            w.admin,
            json!({"object": w.compute_object(), "grantee": sp(w.sp), "verbs": ["RUN"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    let body = json!({"verb": "RUN", "object": w.compute_object(), "principal": sp(w.sp)});
    let (status, answer) = w.explain(w.admin, body.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed"], true, "{answer}");
    assert_eq!(
        chain(&answer),
        vec![
            (w.ws_object(), "USE".into(), "member".into(), None, None),
            (
                w.compute_object(),
                "RUN".into(),
                "direct".into(),
                None,
                None
            ),
        ]
    );
    // The admin owns the compute: asking about itself names the ownership.
    let (status, answer) = w
        .explain(
            w.admin,
            json!({"verb": "MANAGE", "object": w.compute_object()}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        chain(&answer).last(),
        Some(&(
            w.compute_object(),
            "MANAGE".into(),
            "owner".into(),
            None,
            None
        ))
    );
    // The viewer sees the compute but does not manage it; the stranger is no member.
    let (status, _) = w.explain(w.viewer, body.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = w.explain(w.stranger, body).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let records: Vec<(String, String)> = w
        .records()
        .await?
        .into_iter()
        .map(|(a, o, _)| (a, o))
        .collect();
    assert_eq!(
        records,
        vec![
            ("grant.create".to_owned(), "allowed".to_owned()),
            ("access.explain".to_owned(), "allowed".to_owned()),
            ("access.explain".to_owned(), "denied".to_owned()),
            // The stranger's: the workspace is there, and hidden from it.
            ("access.explain".to_owned(), "denied".to_owned()),
        ]
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (privilege, asked): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT privilege, details->>'principal_id' FROM audit_records \
         WHERE action = 'access.explain' AND outcome = 'allowed'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(privilege.as_deref(), Some("RUN"));
    assert_eq!(asked, Some(sp(w.sp)));
    Ok(())
}

#[tokio::test]
async fn explaining_a_deactivated_principal_names_its_state_and_bad_bodies_are_400() -> TestResult {
    let w = world().await?;
    exec(
        &w.db,
        w.org,
        None,
        "UPDATE principals SET state = 'deactivated' WHERE id = $1",
        &[w.sp],
    )
    .await?;
    let (status, answer) = w
        .explain(
            w.admin,
            json!({"verb": "USE", "object": w.ws_object(), "principal": sp(w.sp)}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed"], false, "{answer}");
    assert_eq!(answer["state"], "deactivated", "{answer}");
    assert!(chain(&answer).is_empty(), "{answer}");
    let cases = [
        (json!({"verb": "CREATE", "object": w.ws_object()}), "verb"),
        (json!({"verb": "use", "object": w.ws_object()}), "verb"),
        (
            json!({"verb": "USE", "object": w.ws_object(), "principal": TeamId::from_uuid(w.team).to_string()}),
            "principal",
        ),
        (
            json!({"verb": "USE", "object": w.ws_object(), "principal": person(Uuid::new_v4())}),
            "principal",
        ),
        (
            json!({"verb": "USE", "object": w.ws_object(), "principal": "x"}),
            "principal",
        ),
        (json!({"verb": "USE", "object": "nothing/x"}), "object"),
    ];
    for (body, field) in cases {
        let (status, answer) = w.explain(w.admin, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} {answer}");
        assert!(answer.to_string().contains(field), "{body} {answer}");
    }
    Ok(())
}

impl World {
    async fn shared(&self, who: Uuid, query: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/shared?{query}", self.ws_id());
        self.send(who, "GET", &uri, None).await
    }

    /// Plants `n` grant rows that no caller sees (objects that do not exist, of a kind with a resolver and of
    /// one without), a day before now, granted to `grantee` by `by`.
    async fn plant_hidden(&self, n: i32, grantee: Uuid, by: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
             granted_by, granted_at) \
             SELECT $1, $2, gen_random_uuid(), CASE WHEN i % 2 = 0 THEN 'compute' ELSE 'table' END, \
             gen_random_uuid()::text, 'USE', '', $3, $4, now() - interval '1 day' + i * interval '1 ms' \
             FROM generate_series(1, $5) AS i",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(grantee)
        .bind(by)
        .bind(n)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// `(object, verb, grantee id, granted_by id)` of a shared page's items.
fn shared_items(answer: &Value) -> Vec<(String, String, String, String)> {
    answer["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|i| {
                    (
                        i["object"].as_str().unwrap_or_default().to_owned(),
                        i["verb"].as_str().unwrap_or_default().to_owned(),
                        i["grantee"]["id"].as_str().unwrap_or_default().to_owned(),
                        i["granted_by"]["id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Every page of a shared list at `page_size`, and whether any page had a token while short.
async fn all_pages(
    w: &World,
    who: Uuid,
    query: &str,
    size: u32,
) -> Result<(Vec<Vec<(String, String, String, String)>>, Value), Box<dyn Error>> {
    let mut pages = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let q = match &token {
            Some(t) => format!("{query}&page_size={size}&page_token={t}"),
            None => format!("{query}&page_size={size}"),
        };
        let (status, answer) = w.shared(who, &q).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        pages.push(shared_items(&answer));
        match answer["next_page_token"].as_str() {
            Some(t) => {
                assert_eq!(pages.last().map(Vec::len), Some(size as usize), "{answer}");
                token = Some(t.to_owned());
            }
            None => return Ok((pages, answer)),
        }
    }
}

#[tokio::test]
async fn shared_lists_with_me_through_teams_and_by_me_with_names_and_kinds() -> TestResult {
    let w = world().await?;
    for body in [
        json!({"object": w.compute_object(), "grantee": person(w.viewer), "verbs": ["RUN"]}),
        json!({"object": w.ws_object(), "grantee": TeamId::from_uuid(w.team).to_string(), "verbs": ["USE"]}),
        json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]}),
    ] {
        let (status, answer) = w.post(w.admin, body).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let team = TeamId::from_uuid(w.team).to_string();
    let (status, answer) = w.shared(w.viewer, "direction=with_me").await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        shared_items(&answer),
        vec![
            (
                w.compute_object(),
                "RUN".into(),
                person(w.viewer),
                person(w.admin)
            ),
            (w.ws_object(), "USE".into(), team.clone(), person(w.admin)),
        ]
    );
    assert_eq!(answer["items"][0]["name"], "c", "{answer}");
    assert_eq!(answer["items"][1]["name"], "a", "{answer}");
    assert_eq!(
        answer["items"][0]["granted_by"]["name"], "Admin",
        "{answer}"
    );
    assert_eq!(answer["items"][0]["kind"], "", "{answer}");
    assert!(
        answer["items"][0]["granted_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z')),
        "{answer}"
    );
    assert!(
        answer.get("next_page_token").is_none() && answer.get("truncated").is_none(),
        "{answer}"
    );

    let (_, mine) = w.shared(w.admin, "direction=by_me").await?;
    assert_eq!(shared_items(&mine).len(), 3, "{mine}");
    let (_, nothing) = w.shared(w.viewer, "direction=by_me").await?;
    assert_eq!(shared_items(&nothing), vec![], "{nothing}");
    let (_, computes) = w.shared(w.admin, "direction=by_me&kind=compute").await?;
    assert_eq!(
        shared_items(&computes),
        vec![(
            w.compute_object(),
            "RUN".into(),
            person(w.viewer),
            person(w.admin)
        )]
    );

    let (status, bad) = w.shared(w.admin, "direction=by_me&kind=nope").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    let (status, bad) = w.shared(w.admin, "direction=sideways").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    let (status, bad) = w.shared(w.admin, "").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    Ok(())
}

#[tokio::test]
async fn shared_pages_are_the_same_with_hidden_rows_planted_and_tokens_keep_their_filters()
-> TestResult {
    let w = world().await?;
    let team = TeamId::from_uuid(w.team).to_string();
    for (object, grantee, verb) in [
        (w.ws_object(), sp(w.sp), "USE"),
        (w.ws_object(), sp(w.sp), "RUN CODE"),
        (w.ws_object(), sp(w.sp), "MANAGE"),
        (w.ws_object(), team, "USE"),
        (w.compute_object(), person(w.viewer), "RUN"),
    ] {
        let body = json!({"object": object, "grantee": grantee, "verbs": [verb]});
        let (status, answer) = w.post(w.admin, body).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let (before, last) = all_pages(&w, w.admin, "direction=by_me", 2).await?;
    assert_eq!(
        before.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![2, 2, 1]
    );
    assert!(last.get("truncated").is_none(), "{last}");

    // Rows the caller cannot see, ahead of the visible ones (below the bound): the same pages.
    w.plant_hidden(300, w.sp, w.admin).await?;
    let (after, _) = all_pages(&w, w.admin, "direction=by_me", 2).await?;
    assert_eq!(after, before);
    let (one, _) = all_pages(&w, w.admin, "direction=by_me", 5).await?;
    assert_eq!(one.concat(), before.concat());

    // A full last page carries a token; the page after it is empty and has none.
    let (pages, _) = all_pages(&w, w.admin, "direction=by_me", 5).await?;
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), vec![5, 0]);

    // A token is good only for the filters it was issued for.
    let (_, first) = w.shared(w.admin, "direction=by_me&page_size=2").await?;
    let token = first["next_page_token"]
        .as_str()
        .ok_or("no token")?
        .to_owned();
    let (status, bad) = w
        .shared(
            w.admin,
            &format!("direction=with_me&page_size=2&page_token={token}"),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    assert_eq!(bad["error"]["details"][0]["field"], "page_token", "{bad}");
    Ok(())
}

#[tokio::test]
async fn shared_stops_at_the_bound_with_truncated_and_no_token() -> TestResult {
    let w = world().await?;
    let body = json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]});
    let (status, answer) = w.post(w.admin, body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    w.plant_hidden(1_000, w.sp, w.admin).await?;
    let (status, answer) = w.shared(w.admin, "direction=by_me").await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(shared_items(&answer), vec![], "{answer}");
    assert_eq!(answer["truncated"], true, "{answer}");
    assert!(answer.get("next_page_token").is_none(), "{answer}");
    // 999 hidden rows: the visible one is the 1,000th candidate, inside the bound.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "DELETE FROM grants WHERE id = (SELECT id FROM grants WHERE object_type = 'table' LIMIT 1)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (_, answer) = w.shared(w.admin, "direction=by_me").await?;
    assert_eq!(shared_items(&answer).len(), 1, "{answer}");
    assert!(answer.get("truncated").is_none(), "{answer}");
    Ok(())
}

impl World {
    async fn put_roles(
        &self,
        who: Uuid,
        uri: &str,
        roles: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, "PUT", uri, Some(json!({ "roles": roles })))
            .await
    }

    fn ws_binding(&self, principal: &str) -> String {
        format!("/api/v1/w/{}/role-bindings/{principal}", self.ws_id())
    }

    /// `(type, subject_type)` of every outbox event, oldest first.
    async fn events(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as("SELECT type, subject_type FROM outbox ORDER BY insert_order")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// `(reason_class, object_id, details)` of every failed organization record, oldest first.
    async fn org_failures(&self) -> Result<Vec<(String, Option<String>, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT reason_class, object_id, details FROM org_audit_records WHERE outcome = 'failed' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// `(action, outcome)` of every organization record, oldest first.
    async fn org_records(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as("SELECT action, outcome FROM org_audit_records ORDER BY at, id")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

/// `(name, roles)` of a role-binding list.
fn bindings(answer: &Value) -> Vec<(String, Vec<String>)> {
    answer["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|i| {
                    let roles = i["roles"]
                        .as_array()
                        .map(|r| {
                            r.iter()
                                .filter_map(|x| x.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    (i["name"].as_str().unwrap_or_default().to_owned(), roles)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_workspace_admin_sets_roles_with_a_record_an_event_and_a_list() -> TestResult {
    let w = world().await?;
    let viewer = w.ws_binding(&person(w.viewer));
    let (status, answer) = w
        .put_roles(w.admin, &viewer, json!(["operator", "viewer"]))
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["roles"], json!(["viewer", "operator"]), "{answer}");
    assert_eq!(answer["id"], person(w.viewer), "{answer}");
    assert_eq!(answer["name"], "Viewer", "{answer}");
    // The same roles again: no change, no record more.
    let (status, _) = w
        .put_roles(w.admin, &viewer, json!(["viewer", "operator"]))
        .await?;
    assert_eq!(status, StatusCode::OK);
    let uri = format!("/api/v1/w/{}/role-bindings", w.ws_id());
    let (status, list) = w.send(w.admin, "GET", &uri, None).await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let all = bindings(&list);
    assert_eq!(
        all,
        vec![
            ("Admin".to_owned(), vec!["admin".to_owned()]),
            ("Team".to_owned(), vec!["viewer".to_owned()]),
            (
                "Viewer".to_owned(),
                vec!["viewer".to_owned(), "operator".to_owned()]
            ),
        ]
    );
    // Two a page: the same three.
    let (_, first) = w
        .send(w.admin, "GET", &format!("{uri}?page_size=2"), None)
        .await?;
    assert_eq!(bindings(&first), all[..2].to_vec(), "{first}");
    let token = first["next_page_token"].as_str().ok_or("no token")?;
    let (_, second) = w
        .send(
            w.admin,
            "GET",
            &format!("{uri}?page_size=2&page_token={token}"),
            None,
        )
        .await?;
    assert_eq!(bindings(&second), all[2..].to_vec(), "{second}");
    assert!(second.get("next_page_token").is_none(), "{second}");

    let (status, answer) = w.put_roles(w.admin, &viewer, json!([])).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["roles"], json!([]), "{answer}");
    let records: Vec<(String, String)> = w
        .records()
        .await?
        .into_iter()
        .map(|(a, o, _)| (a, o))
        .collect();
    assert_eq!(
        records,
        vec![
            ("role_binding.set".to_owned(), "allowed".to_owned()),
            ("role_binding.set".to_owned(), "allowed".to_owned()),
        ]
    );
    assert_eq!(
        w.events().await?,
        vec![
            (
                "role.changed".to_owned(),
                "workspace_permissions".to_owned()
            ),
            (
                "role.changed".to_owned(),
                "workspace_permissions".to_owned()
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_locked_decision_of_another_module_follows_the_role_in_the_same_transaction()
-> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for (who, expected) in [
        (w.admin, true),
        (w.viewer, false),
        (w.sp, false),
        (w.agent, false),
        (w.stranger, false),
    ] {
        let caller = Caller {
            org_id: w.org,
            principal_id: who,
        };
        let allowed = LockedManage.may_manage(&mut tx, caller, w.ws).await?;
        assert_eq!(allowed, expected, "{who}");
        let unlocked = LockedManage.manages(&mut tx, caller, w.ws).await?;
        assert_eq!(unlocked, expected, "{who}, without the locks");
    }
    // The decision reads the caller's rows as the transaction sees them, not a cached answer.
    sqlx::query("DELETE FROM role_bindings WHERE org_id = $1 AND principal_id = $2")
        .bind(w.org)
        .bind(w.admin)
        .execute(&mut *tx)
        .await?;
    let caller = Caller {
        org_id: w.org,
        principal_id: w.admin,
    };
    assert!(!LockedManage.may_manage(&mut tx, caller, w.ws).await?);
    assert!(!LockedManage.manages(&mut tx, caller, w.ws).await?);
    tx.rollback().await?;
    Ok(())
}

/// A read's decision neither waits for a change of the workspace's permissions nor holds one up.
#[tokio::test]
async fn the_decision_of_a_read_takes_no_lock() -> TestResult {
    let w = world().await?;
    let caller = Caller {
        org_id: w.org,
        principal_id: w.admin,
    };
    let timeout = "SELECT set_config('lock_timeout', '200ms', true)";

    let mut reading = w.db.store.workspace(w.org, w.ws).await?;
    assert!(LockedManage.manages(&mut reading, caller, w.ws).await?);
    let mut writing = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(timeout).execute(&mut *writing).await?;
    assert!(
        LockedManage.may_manage(&mut writing, caller, w.ws).await?,
        "a read under way holds no write up"
    );
    reading.rollback().await?;

    let mut reading = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(timeout).execute(&mut *reading).await?;
    assert!(
        LockedManage.manages(&mut reading, caller, w.ws).await?,
        "a write under way holds no read up"
    );
    // The write does hold its lock: another write waits for it.
    assert!(
        LockedManage
            .may_manage(&mut reading, caller, w.ws)
            .await
            .is_err()
    );
    reading.rollback().await?;
    writing.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn workspace_role_refusals_and_an_agents_roles_are_not_set_here() -> TestResult {
    let w = world().await?;
    // Not a workspace admin: the route's check.
    let (status, body) = w
        .put_roles(w.viewer, &w.ws_binding(&sp(w.sp)), json!(["viewer"]))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // A person who is not a member, an organization role, an unknown principal.
    let (status, body) = w
        .put_roles(
            w.admin,
            &w.ws_binding(&person(w.stranger)),
            json!(["viewer"]),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["details"][0]["field"], "principal", "{body}");
    let (status, body) = w
        .put_roles(w.admin, &w.ws_binding(&sp(w.sp)), json!(["org_admin"]))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["details"][0]["field"], "roles", "{body}");
    let (status, body) = w
        .put_roles(
            w.admin,
            &w.ws_binding(&person(Uuid::new_v4())),
            json!(["viewer"]),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // An agent's roles come from its admission only, and each refusal is recorded.
    let agents = [
        json!(["admin"]),
        json!(["operator"]),
        json!(["viewer"]),
        json!([]),
    ];
    for roles in &agents {
        let (status, body) = w
            .put_roles(w.admin, &w.ws_binding(&sp(w.agent)), roles.clone())
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{roles}: {body}");
        assert_eq!(class(&body), AGENT_GRANT_NOT_ALLOWED, "{roles}: {body}");
    }
    let (others, of_agents) = {
        let mut records = w.records().await?;
        let last = records.split_off(2);
        (records, last)
    };
    assert_eq!(
        of_agents,
        vec![
            (
                "role_binding.set".to_owned(),
                "denied".to_owned(),
                Some(AGENT_GRANT_NOT_ALLOWED.to_owned())
            );
            agents.len()
        ]
    );
    assert_eq!(
        others,
        vec![
            // The route's check, for one who is no admin.
            (
                "role_binding.set".to_owned(),
                "denied".to_owned(),
                Some("permission_denied".to_owned()),
            ),
            // The person who is not a member; the 404 and the role of another scope leave none.
            (
                "role_binding.set".to_owned(),
                "failed".to_owned(),
                Some("invalid_request".to_owned())
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn organization_admins_are_set_and_the_last_active_one_stays() -> TestResult {
    let w = world().await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, w.admin],
    )
    .await?;
    w.passkey(w.admin).await?;
    w.passkey(w.viewer).await?;
    let org = |p: &str| format!("/api/v1/org/role-bindings/{p}");
    // Someone who is not an organization admin cannot.
    let (status, body) = w
        .put_roles(w.viewer, &org(&person(w.viewer)), json!(["org_admin"]))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = w
        .put_roles(w.admin, &org(&person(w.viewer)), json!(["org_admin"]))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["roles"], json!(["org_admin"]), "{body}");
    let (status, list) = w
        .send(w.admin, "GET", "/api/v1/org/role-bindings", None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        bindings(&list),
        vec![
            ("Admin".to_owned(), vec!["org_admin".to_owned()]),
            ("Viewer".to_owned(), vec!["org_admin".to_owned()]),
        ]
    );
    // Not a person; a workspace role.
    let team = TeamId::from_uuid(w.team).to_string();
    let (status, body) = w
        .put_roles(w.admin, &org(&team), json!(["org_admin"]))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = w
        .put_roles(w.admin, &org(&person(w.viewer)), json!(["admin"]))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = w
        .put_roles(w.viewer, &org(&person(w.admin)), json!([]))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The viewer is the last one now.
    let (status, body) = w
        .put_roles(w.viewer, &org(&person(w.viewer)), json!([]))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(class(&body), LAST_ADMIN, "{body}");
    assert_eq!(
        w.org_records().await?,
        vec![
            // The route's check, for one who is no admin.
            ("org_role_binding.set".to_owned(), "denied".to_owned()),
            ("org_role_binding.set".to_owned(), "allowed".to_owned()),
            // The team.
            ("org_role_binding.set".to_owned(), "failed".to_owned()),
            ("org_role_binding.set".to_owned(), "allowed".to_owned()),
            // The last admin.
            ("org_role_binding.set".to_owned(), "failed".to_owned()),
        ]
    );
    assert_eq!(
        w.org_failures().await?,
        vec![
            (
                "invalid_request".to_owned(),
                Some(team.clone()),
                json!({ "principal_id": team, "roles": "org_admin" }),
            ),
            (
                LAST_ADMIN.to_owned(),
                Some(person(w.viewer)),
                json!({ "principal_id": person(w.viewer), "roles": "" }),
            ),
        ]
    );
    assert_eq!(
        w.events().await?,
        vec![
            ("role.changed".to_owned(), "principal".to_owned()),
            ("role.changed".to_owned(), "principal".to_owned()),
        ]
    );

    // A subject's sequence is its own counter: an outbox prune does not send it back.
    let mut admin = w.db.connect_admin().await?;
    sqlx::query("DELETE FROM outbox WHERE subject_type = 'principal' AND subject_id = $1")
        .bind(w.admin)
        .execute(&mut admin)
        .await?;
    let (status, body) = w
        .put_roles(w.viewer, &org(&person(w.admin)), json!(["org_admin"]))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seqs: Vec<i64> = sqlx::query_scalar(
        "SELECT seq FROM outbox WHERE subject_type = 'principal' AND subject_id = $1",
    )
    .bind(w.admin)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(seqs, vec![2], "the admin's second event after a prune");
    Ok(())
}

impl World {
    /// Gives `who` a credential of `kind`.
    async fn credential(&self, who: Uuid, kind: &str) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
             VALUES ($1, $2, $3, $4, '\\x00', CASE $4 WHEN 'passkey' THEN uuid_send($2) END)",
        )
        .bind(self.org)
        .bind(Uuid::new_v4())
        .bind(who)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn passkey(&self, who: Uuid) -> TestResult {
        self.credential(who, "passkey").await
    }

    /// Sets `sign_in.methods` in `tx`.
    async fn methods(&self, conn: &mut PgConnection, methods: &str) -> TestResult {
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value, version, set_by) \
             VALUES ($1, 'sign_in.methods', to_jsonb($2::text)::text, 1, $3) \
             ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(self.org)
        .bind(methods)
        .bind(self.admin)
        .execute(conn)
        .await?;
        Ok(())
    }

    async fn commit_methods(&self, methods: &str) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        self.methods(&mut tx, methods).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The admin's `PUT` that makes `who` an organization admin.
    async fn grant_org_admin(&self, who: Uuid) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/org/role-bindings/{}", person(who));
        self.put_roles(self.admin, &uri, json!(["org_admin"])).await
    }

    async fn is_org_admin(&self, who: Uuid) -> Result<bool, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let is = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM org_role_bindings WHERE principal_id = $1)",
        )
        .bind(who)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(is)
    }

    /// Asserts that `who` is refused as an organization admin for want of a way in, and nothing changed.
    async fn refused_without_a_way_in(&self, who: Uuid, name: &str) -> TestResult {
        let (status, body) = self.grant_org_admin(who).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(class(&body), ADMINS_WOULD_LOSE_ACCESS, "{body}");
        assert_eq!(
            body["error"]["details"]["admins"],
            json!([{ "id": person(who), "name": name }]),
            "{body}"
        );
        assert!(!self.is_org_admin(who).await?);
        Ok(())
    }
}

/// Section 6a rule 1a: an active person becomes an organization admin only with a credential that `sign_in.methods`
/// accepts; a pending one enrols it when they accept.
#[tokio::test]
async fn a_new_organization_admin_needs_a_way_in() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;

    w.refused_without_a_way_in(w.viewer, "Viewer").await?;
    let named = json!({ "principal_id": person(w.viewer), "roles": "org_admin" });
    assert_eq!(
        w.org_failures().await?,
        vec![(
            ADMINS_WOULD_LOSE_ACCESS.to_owned(),
            Some(person(w.viewer)),
            named
        )]
    );
    assert!(w.events().await?.is_empty());

    // A password alone is none; with a one-time code it is one, until only passkeys count.
    w.credential(w.viewer, "password").await?;
    w.refused_without_a_way_in(w.viewer, "Viewer").await?;
    w.credential(w.viewer, "totp").await?;
    w.commit_methods("passkey_only").await?;
    w.refused_without_a_way_in(w.viewer, "Viewer").await?;
    w.commit_methods("password_and_second_step").await?;
    let (status, body) = w.grant_org_admin(w.viewer).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // One who is an admin already is not asked again.
    w.commit_methods("passkey_only").await?;
    let (status, body) = w.grant_org_admin(w.viewer).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    exec(
        &w.db,
        w.org,
        None,
        "UPDATE principals SET state = 'pending' WHERE org_id = $1 AND id = $2",
        &[w.org, w.stranger],
    )
    .await?;
    let (status, body) = w.grant_org_admin(w.stranger).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

/// Under `oidc_only` a subject counts through an enabled provider only.
#[tokio::test]
async fn a_new_organization_admin_may_sign_in_through_an_enabled_provider() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    w.passkey(w.viewer).await?;
    w.commit_methods("oidc_only").await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref, enabled) \
         VALUES ($1, $2, 'IdP', 'https://idp.example', 'c', 'env:OIDC', false)",
        &[w.org, Uuid::new_v4()],
    )
    .await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) \
         VALUES ($1, 'https://idp.example', 's', $2)",
        &[w.org, w.viewer],
    )
    .await?;
    w.refused_without_a_way_in(w.viewer, "Viewer").await?;
    exec(
        &w.db,
        w.org,
        None,
        "UPDATE oidc_providers SET enabled = true WHERE org_id = $1",
        &[w.org],
    )
    .await?;
    let (status, body) = w.grant_org_admin(w.viewer).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

/// A change to `passkey_only` that did not count the new admin is not committed yet: the grant waits for it, reads
/// the new setting and is refused.
#[tokio::test]
async fn a_grant_of_organization_admin_waits_for_a_sign_in_change() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    w.passkey(w.admin).await?;
    w.credential(w.viewer, "password").await?;
    w.credential(w.viewer, "totp").await?;

    let mut tx = w.db.store.organization(w.org).await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    ways_in::lock_admins(&mut tx, w.org).await?;
    assert!(
        ways_in::without(&mut tx, w.org, "passkey_only", None)
            .await?
            .is_empty()
    );
    w.methods(&mut tx, "passkey_only").await?;
    let ((), ()) = tokio::try_join!(w.refused_without_a_way_in(w.viewer, "Viewer"), async {
        let mut admin = w.db.connect_admin().await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&mut admin)
            .await?;
            if waiting {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                return Err("the grant did not wait within 10 s".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tx.commit().await?;
        Ok(())
    })?;
    Ok(())
}

impl World {
    async fn make_org_admin(&self, who: Uuid) -> TestResult {
        exec(
            &self.db,
            self.org,
            None,
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
            &[self.org, who],
        )
        .await
    }

    fn team_object(&self) -> String {
        format!("team/{}", TeamId::from_uuid(self.team))
    }

    fn sp_object(&self) -> String {
        format!("service_principal/{}", sp(self.sp))
    }

    async fn org_grant(
        &self,
        who: Uuid,
        method: &str,
        body: Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.send(who, method, "/api/v1/org/grants", Some(body))
            .await
    }

    async fn org_grants(
        &self,
        who: Uuid,
        object: &str,
        grantee: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut uri = format!("/api/v1/org/grants?object={object}");
        if let Some(g) = grantee {
            uri.push_str(&format!("&grantee={g}"));
        }
        self.send(who, "GET", &uri, None).await
    }

    /// `(action, outcome, reason_class, object_kind, privilege)` of every organization record, oldest first.
    async fn org_grant_records(
        &self,
    ) -> Result<
        Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        )>,
        Box<dyn Error>,
    > {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT action, outcome, reason_class, object_kind, privilege FROM org_audit_records ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

#[tokio::test]
async fn an_org_admin_adds_lists_and_removes_org_grants_with_one_record_per_changed_row()
-> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    let team_object = w.team_object();
    let manage = |object: &str, grantee: &str| json!({ "object": object, "grantee": grantee, "verbs": ["MANAGE"] });
    let (status, body) = w
        .org_grant(w.admin, "POST", manage(&team_object, &person(w.viewer)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        items(&body),
        vec![(
            person(w.viewer),
            "MANAGE".to_owned(),
            "\"direct\"".to_owned()
        )]
    );
    assert_eq!(body["warnings"], json!([]), "{body}");
    assert!(body.get("owner").is_none(), "{body}");
    // An add that exists changes nothing and writes nothing.
    let (status, body) = w
        .org_grant(w.admin, "POST", manage(&team_object, &person(w.viewer)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body).len(), 1, "{body}");
    let (status, body) = w
        .org_grant(w.admin, "POST", manage(&team_object, &sp(w.sp)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        items(&body).into_iter().map(|i| i.0).collect::<Vec<_>>(),
        vec![person(w.viewer), sp(w.sp)]
    );
    // The service principal's grant to the team reaches the viewer, a member of it, under `?grantee=`.
    let team_id = TeamId::from_uuid(w.team).to_string();
    let (status, body) = w
        .org_grant(w.admin, "POST", manage(&w.sp_object(), &team_id))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = w
        .org_grants(w.admin, &w.sp_object(), Some(&person(w.viewer)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        items(&body).into_iter().map(|i| i.0).collect::<Vec<_>>(),
        vec![team_id.clone()]
    );
    let (status, body) = w
        .org_grants(w.admin, &w.sp_object(), Some(&person(w.stranger)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body), vec![]);
    let (status, body) = w.org_grants(w.admin, &team_object, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(items(&body).len(), 2, "{body}");

    let (status, body) = w
        .org_grant(w.admin, "DELETE", manage(&team_object, &person(w.viewer)))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    // A remove that does not exist changes nothing.
    let (status, body) = w
        .org_grant(w.admin, "DELETE", manage(&team_object, &person(w.viewer)))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, body) = w.org_grants(w.admin, &team_object, None).await?;
    assert_eq!(
        items(&body).into_iter().map(|i| i.0).collect::<Vec<_>>(),
        vec![sp(w.sp)]
    );
    let allowed = |action: &str, kind: &str| {
        (
            action.to_owned(),
            "allowed".to_owned(),
            None,
            Some(kind.to_owned()),
            Some("MANAGE".to_owned()),
        )
    };
    assert_eq!(
        w.org_grant_records().await?,
        vec![
            allowed("org_grant.create", "team"),
            allowed("org_grant.create", "team"),
            allowed("org_grant.create", "service_principal"),
            allowed("org_grant.delete", "team"),
        ]
    );
    // No event: nothing cached reads org grants.
    assert_eq!(w.events().await?, vec![]);
    Ok(())
}

/// `USE` on a service principal (work may run as it) is granted and removed beside `MANAGE`, one row and one record
/// for each verb; an agent is never granted it, and no other verb is taken.
#[tokio::test]
async fn use_on_a_service_principal_is_its_own_row_and_record() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    let object = w.sp_object();
    let body = |grantee: String, verbs: Value| json!({ "object": object, "grantee": grantee, "verbs": verbs });
    let verbs = |answer: &Value| {
        let mut verbs: Vec<String> = items(answer).into_iter().map(|i| i.1).collect();
        verbs.sort();
        verbs
    };
    let (status, answer) = w
        .org_grant(
            w.admin,
            "POST",
            body(person(w.viewer), json!(["MANAGE", "USE"])),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = w.org_grants(w.admin, &object, None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(verbs(&answer), ["MANAGE", "USE"]);
    let (status, answer) = w
        .org_grant(w.admin, "DELETE", body(person(w.viewer), json!(["MANAGE"])))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    let (_, answer) = w.org_grants(w.admin, &object, None).await?;
    assert_eq!(verbs(&answer), ["USE"]);

    let mut records: Vec<_> = w
        .org_grant_records()
        .await?
        .into_iter()
        .map(|(action, _, _, kind, privilege)| (action, kind, privilege))
        .collect();
    records.sort();
    let record = |action: &str, verb: &str| {
        (
            action.to_owned(),
            Some("service_principal".to_owned()),
            Some(verb.to_owned()),
        )
    };
    assert_eq!(
        records,
        [
            record("org_grant.create", "MANAGE"),
            record("org_grant.create", "USE"),
            record("org_grant.delete", "MANAGE"),
        ]
    );

    let (status, answer) = w
        .org_grant(w.admin, "POST", body(sp(w.agent), json!(["USE"])))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(class(&answer), AGENT_GRANT_NOT_ALLOWED, "{answer}");
    let (status, answer) = w
        .org_grant(w.admin, "POST", body(person(w.viewer), json!(["READ"])))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(
        answer["error"]["details"][0]["field"], "verbs[0]",
        "{answer}"
    );
    Ok(())
}

#[tokio::test]
async fn org_grants_refuse_non_admins_agents_other_verbs_and_unknown_objects() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    let team_object = w.team_object();
    let body = |object: &str, grantee: &str, verbs: Value| json!({ "object": object, "grantee": grantee, "verbs": verbs });
    // Not an organization admin: all three are refused (a workspace admin is not one either).
    let (status, answer) = w.org_grants(w.viewer, &team_object, None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    for method in ["POST", "DELETE"] {
        let (status, answer) = w
            .org_grant(
                w.viewer,
                method,
                body(&team_object, &person(w.viewer), json!(["MANAGE"])),
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {answer}");
    }
    let (status, answer) = w
        .org_grant(
            w.admin,
            "POST",
            body(&team_object, &sp(w.agent), json!(["MANAGE"])),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(class(&answer), AGENT_GRANT_NOT_ALLOWED, "{answer}");
    // Removing from an agent is no refusal (it holds nothing).
    let (status, answer) = w
        .org_grant(
            w.admin,
            "DELETE",
            body(&team_object, &sp(w.agent), json!(["MANAGE"])),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");

    let field = |answer: &Value| {
        answer["error"]["details"][0]["field"]
            .as_str()
            .map(str::to_owned)
    };
    for (sent, wanted) in [
        (
            body(&team_object, &person(w.viewer), json!(["USE"])),
            "verbs[0]",
        ),
        (
            body(&team_object, &person(w.viewer), json!(["MANAGE", "READ"])),
            "verbs[1]",
        ),
        (body(&team_object, &person(w.viewer), json!([])), "verbs"),
        (
            json!({ "object": team_object, "grantee": person(w.viewer), "verbs": ["MANAGE"], "kind": "table" }),
            "kind",
        ),
        (
            body(&w.ws_object(), &person(w.viewer), json!(["MANAGE"])),
            "object",
        ),
        (
            body("team/nope", &person(w.viewer), json!(["MANAGE"])),
            "object",
        ),
        (body(&team_object, "nope", json!(["MANAGE"])), "grantee"),
        (
            body(&team_object, &sp(Uuid::new_v4()), json!(["MANAGE"])),
            "grantee",
        ),
    ] {
        let (status, answer) = w.org_grant(w.admin, "POST", sent.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{sent} {answer}");
        assert_eq!(field(&answer).as_deref(), Some(wanted), "{sent} {answer}");
    }
    // An object that is no team or service principal of the organization: an agent, a person's id under
    // `team/`, an unknown team.
    for object in [
        format!("service_principal/{}", sp(w.agent)),
        format!("service_principal/{}", sp(Uuid::new_v4())),
        format!("team/{}", TeamId::from_uuid(w.viewer)),
        format!("team/{}", TeamId::from_uuid(Uuid::new_v4())),
    ] {
        let (status, answer) = w
            .org_grant(
                w.admin,
                "POST",
                body(&object, &person(w.viewer), json!(["MANAGE"])),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{object} {answer}");
        let (status, answer) = w.org_grants(w.admin, &object, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{object} {answer}");
    }
    let (status, answer) = w.org_grants(w.admin, "team/nope", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");

    assert_eq!(
        w.org_grant_records().await?,
        vec![
            // The route's check, for one who is no admin.
            (
                "org_grant.create".to_owned(),
                "denied".to_owned(),
                Some("permission_denied".to_owned()),
                Some("organization".to_owned()),
                Some("MANAGE".to_owned()),
            ),
            // The route's check, for one who is no admin.
            (
                "org_grant.delete".to_owned(),
                "denied".to_owned(),
                Some("permission_denied".to_owned()),
                Some("organization".to_owned()),
                Some("MANAGE".to_owned()),
            ),
            (
                "org_grant.create".to_owned(),
                "denied".to_owned(),
                Some(AGENT_GRANT_NOT_ALLOWED.to_owned()),
                Some("team".to_owned()),
                Some("MANAGE".to_owned()),
            ),
            // The grantee that is no principal.
            (
                "org_grant.create".to_owned(),
                "failed".to_owned(),
                Some("invalid_request".to_owned()),
                Some("team".to_owned()),
                None,
            ),
        ]
    );
    let mut tx = w.db.store.organization(w.org).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM org_grants")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(rows, 0);
    Ok(())
}

/// The three body-object routes' answers to `who` for `object`: `GET …/grants?object=`, `POST …/grants` (the
/// change) and `POST …/access:explain`, each with its `support_id` left out (it differs per request).
async fn body_object_answers(
    w: &World,
    who: Uuid,
    object: &str,
) -> Result<Vec<(StatusCode, Value)>, Box<dyn Error>> {
    let mut answers = vec![
        w.get(who, object, None).await?,
        w.post(
            who,
            json!({"object": object, "grantee": sp(w.sp), "verbs": ["RUN"]}),
        )
        .await?,
        w.explain(who, json!({"verb": "RUN", "object": object}))
            .await?,
    ];
    for (_, answer) in &mut answers {
        if let Some(error) = answer.get_mut("error").and_then(Value::as_object_mut) {
            error.remove("support_id");
        }
    }
    Ok(answers)
}

/// Hidden means absent on the body-object routes: `list`, `change` and `explain` answer a made-up compute id as
/// they answer a hidden one, and both reach the decision. The probe for the second: a grant row of a verb the
/// read does not know, planted on the asked node for the caller, fails the decision read (`500`); a route that
/// answered `404` before deciding would not read it.
#[tokio::test]
async fn list_change_and_explain_decide_an_absent_object_as_a_hidden_one() -> TestResult {
    let w = world().await?;
    let made_up = Uuid::new_v4();
    let absent = format!("compute/{made_up}");
    let hidden = w.compute_object();

    let absent_answers = body_object_answers(&w, w.sp, &absent).await?;
    assert!(w.records().await?.is_empty(), "nothing was refused");
    let hidden_answers = body_object_answers(&w, w.sp, &hidden).await?;
    for ((status, answer), route) in absent_answers.iter().zip(["list", "change", "explain"]) {
        assert_eq!(*status, StatusCode::NOT_FOUND, "{route}: {answer}");
    }
    assert_eq!(absent_answers, hidden_answers);
    // The change is the only one of the three that is recorded, under the object that the body names.
    let mut admin = w.db.connect_admin().await?;
    let refused: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT action, outcome, object_kind || '/' || object_id, privilege FROM audit_records",
    )
    .fetch_all(&mut admin)
    .await?;
    let change = ["grant.create", "denied", &hidden, "MANAGE"].map(str::to_owned);
    assert_eq!(refused, vec![change.into()]);

    for id in [made_up, w.compute] {
        exec(
            &w.db,
            w.org,
            Some(w.ws),
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'compute', $3::text, 'DROP', '', $4, $4)",
            &[w.org, w.ws, id, w.sp],
        )
        .await?;
    }
    let absent_answers = body_object_answers(&w, w.sp, &absent).await?;
    let hidden_answers = body_object_answers(&w, w.sp, &hidden).await?;
    for ((status, answer), route) in absent_answers.iter().zip(["list", "change", "explain"]) {
        assert_eq!(
            *status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{route}: the absent object was not decided: {answer}"
        );
    }
    assert_eq!(absent_answers, hidden_answers);
    Ok(())
}

/// One held writer of what the caller's `MANAGE` decision reads, for
/// [`a_grant_change_waits_for_a_held_revoke_and_decides_on_what_it_committed`].
struct Held {
    /// What the writer takes away from `who`.
    what: &'static str,
    who: Uuid,
    /// `None`: an organization transaction; `Some`: the workspace's.
    ws: Option<Uuid>,
    /// The writer's statements, each binding `binds` from the first, each writing a row.
    sqls: &'static [&'static str],
    binds: Vec<Uuid>,
}

/// `manage_in` takes its locks before the decision: a grant change started while a revoke of the caller's right
/// holds its row waits for it, and when the revoke commits the change is decided on what it committed and refused,
/// with no grant row. The held rows are the caller's `team_members` row (the team that gives it `admin`), the
/// workspace's `workspace_permission_versions` row (the role routes' unbind) and the caller's `principals` row (a
/// deactivation). Mutation-checked: moving `lock_permissions` after `decide_many_in` fails the unbind case, moving
/// `lock_principal` after it fails the deactivation case ("an active state" answers 200); the team case is refused
/// even with `lock_principal` moved.
#[tokio::test]
async fn a_grant_change_waits_for_a_held_revoke_and_decides_on_what_it_committed() -> TestResult {
    let w = world().await?;
    // `viewer`'s MANAGE comes only from `admins`, a team bound `admin`; `second` is a member bound `admin`.
    let (admins, second) = (Uuid::new_v4(), Uuid::new_v4());
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Second', 'second', 'second@example.com', 'second@example.com')",
        &[w.org, second],
    )
    .await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        &[w.org, w.ws, second, w.admin],
    )
    .await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Admins', 'admins')",
        &[w.org, admins],
    )
    .await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[w.org, admins, w.viewer],
    )
    .await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES \
         ($1, $2, $3, 'admin', $5), ($1, $2, $4, 'admin', $5)",
        &[w.org, w.ws, admins, second, w.admin],
    )
    .await?;
    let held = [
        Held {
            what: "a team membership",
            who: w.viewer,
            ws: None,
            sqls: &["DELETE FROM team_members WHERE team_id = $1 AND principal_id = $2"],
            binds: vec![admins, w.viewer],
        },
        Held {
            what: "a role binding",
            who: second,
            ws: Some(w.ws),
            sqls: &[
                "UPDATE workspace_permission_versions SET version = version + 1 WHERE workspace_id = $1 \
                 AND $2::uuid IS NOT NULL",
                "DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2",
            ],
            binds: vec![w.ws, second],
        },
        Held {
            what: "an active state",
            who: w.admin,
            ws: None,
            sqls: &[
                "UPDATE principals SET state = 'deactivated', version = version + 1 WHERE id = $1",
            ],
            binds: vec![w.admin],
        },
    ];
    // The permission row exists (made by the first change), so the held writer's UPDATE takes its lock.
    let (status, answer) = w
        .post(
            w.admin,
            json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    for (verb, held) in ["RUN CODE", "CREATE", "MANAGE"].into_iter().zip(held) {
        // The caller is allowed before the revoke (an add that exists answers 200).
        let (status, answer) = w
            .post(
                held.who,
                json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{}: {answer}", held.what);
        let mut tx = match held.ws {
            Some(ws) => w.db.store.workspace(w.org, ws).await?,
            None => w.db.store.organization(w.org).await?,
        };
        for &sql in held.sqls {
            let mut query = sqlx::query(sql);
            for b in &held.binds {
                query = query.bind(*b);
            }
            let done = query.execute(&mut *tx).await?;
            assert!(
                done.rows_affected() > 0,
                "{}: {sql} wrote nothing",
                held.what
            );
        }
        let mut body = json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": [verb]});
        if verb == "CREATE" {
            body["kind"] = json!("compute");
        }
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/w/{}/grants", w.ws_id()))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        let change = tokio::spawn(w.app(held.who)?.oneshot(request));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if change.is_finished() {
            let response = change.await??;
            let status = response.status();
            let body = to_bytes(response.into_body(), 1 << 20).await?;
            return Err(format!(
                "{}: the grant change did not wait for the held revoke: {status} {}",
                held.what,
                String::from_utf8_lossy(&body)
            )
            .into());
        }
        tx.commit().await?;
        let status = change.await??.status();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{}: the change was not refused on what the revoke committed",
            held.what
        );
        assert!(
            !w.rows("workspace", &w.ws.to_string())
                .await?
                .contains(&(verb.to_owned(), w.sp)),
            "{}: a {verb} row was written",
            held.what
        );
    }
    Ok(())
}

/// `(table, key_level, action, count, rows_written)` of every denial counter row.
async fn denial_counters(
    db: &TestDb,
) -> Result<Vec<(String, String, Option<String>, i64, i64)>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let rows = sqlx::query_as(
        "SELECT t, key_level, action, count, rows_written FROM ( \
             SELECT 'ws' AS t, key_level, action, count, rows_written FROM audit_denial_counts \
             UNION ALL SELECT 'org', key_level, action, count, rows_written FROM org_audit_denial_counts) c \
         ORDER BY 1, 2, 3, 4",
    )
    .fetch_all(&mut admin)
    .await?;
    Ok(rows)
}

/// GRANT-DENY-COUNT: a client looping on a refused grant, role or org grant write gets the same refusal every
/// time, but past the identical key's cap of 10 a minute the refusal is only counted, so the records stay bounded.
#[tokio::test]
async fn looped_refusals_of_grant_role_and_org_grant_writes_write_ten_records_a_minute()
-> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;

    let grant = json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]});
    let org_grant = json!({"object": w.team_object(), "grantee": sp(w.agent), "verbs": ["MANAGE"]});
    for _ in 0..12 {
        let (status, answer) = w.post(w.viewer, grant.clone()).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        let (status, answer) = w
            .put_roles(w.admin, &w.ws_binding(&sp(w.agent)), json!(["admin"]))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(class(&answer), AGENT_GRANT_NOT_ALLOWED, "{answer}");
        let (status, answer) = w.org_grant(w.admin, "POST", org_grant.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(class(&answer), AGENT_GRANT_NOT_ALLOWED, "{answer}");
    }
    let workspace = w.records().await?;
    let count = |action: &str| workspace.iter().filter(|r| r.0 == action).count();
    assert_eq!((count("grant.create"), count("role_binding.set")), (10, 10));
    assert!(workspace.iter().all(|r| r.1 == "denied"), "{workspace:?}");
    assert_eq!(w.org_grant_records().await?.len(), 10);
    let s = |v: &str| v.to_owned();
    assert_eq!(
        denial_counters(&w.db).await?,
        vec![
            (
                s("org"),
                s("identical"),
                Some(s("org_grant.create")),
                12,
                10
            ),
            // The viewer's refusals: 10 grant records; the admin's: 10 role and 10 org grant records.
            (s("org"), s("principal"), None, 10, 10),
            (s("org"), s("principal"), None, 20, 20),
            (s("ws"), s("identical"), Some(s("grant.create")), 12, 10),
            (s("ws"), s("identical"), Some(s("role_binding.set")), 12, 10),
        ]
    );
    Ok(())
}

/// A role change waits for a held revoke of the caller's own right, then is refused on what the revoke committed:
/// the gate's earlier read is not enough. The refusal is recorded and no role is written.
#[tokio::test]
async fn a_role_change_waits_for_a_held_revoke_and_decides_on_what_it_committed() -> TestResult {
    let w = world().await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES \
         ($1, $2, 'org_admin', $2), ($1, $3, 'org_admin', $2)",
        &[w.org, w.viewer, w.stranger],
    )
    .await?;
    // `admin` manages the workspace by its role alone; the permission row exists after this first change.
    let ws_uri = w.ws_binding(&sp(w.sp));
    let (status, body) = w.put_roles(w.admin, &ws_uri, json!(["viewer"])).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let org_uri = format!("/api/v1/org/role-bindings/{}", person(w.admin));
    let cases = [
        (
            Held {
                what: "the workspace role",
                who: w.admin,
                ws: Some(w.ws),
                sqls: &[
                    "UPDATE workspace_permission_versions SET version = version + 1 WHERE workspace_id = $1 \
                     AND $2::uuid IS NOT NULL",
                    "DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2",
                ],
                binds: vec![w.ws, w.admin],
            },
            ws_uri,
            json!(["admin"]),
            "role_binding.set",
        ),
        (
            Held {
                what: "the organization role",
                who: w.stranger,
                ws: None,
                sqls: &["DELETE FROM org_role_bindings WHERE principal_id = $1"],
                binds: vec![w.stranger],
            },
            org_uri,
            json!(["org_admin"]),
            "org_role_binding.set",
        ),
    ];
    for (held, uri, wanted, action) in cases {
        let mut tx = match held.ws {
            Some(ws) => w.db.store.workspace(w.org, ws).await?,
            None => w.db.store.organization(w.org).await?,
        };
        for &sql in held.sqls {
            let mut query = sqlx::query(sql);
            for b in &held.binds {
                query = query.bind(*b);
            }
            let done = query.execute(&mut *tx).await?;
            assert!(done.rows_affected() > 0, "{}: {sql}", held.what);
        }
        let request = Request::builder()
            .method("PUT")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "roles": wanted }).to_string()))?;
        let change = tokio::spawn(w.app(held.who)?.oneshot(request));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !change.is_finished(),
            "{}: the change did not wait for the held revoke",
            held.what
        );
        tx.commit().await?;
        let status = change.await??.status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", held.what);
        let denied = if held.ws.is_some() {
            w.records()
                .await?
                .into_iter()
                .filter(|(a, o, _)| a == action && o == "denied")
                .count()
        } else {
            w.org_records()
                .await?
                .into_iter()
                .filter(|(a, o)| a == action && o == "denied")
                .count()
        };
        assert_eq!(denied, 1, "{}: the refusal is recorded", held.what);
    }
    let (ws_admins, org_admins): (i64, i64) = {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM role_bindings WHERE principal_id = $1 AND role = 'admin'), \
             (SELECT count(*) FROM org_role_bindings WHERE principal_id = $2)",
        )
        .bind(w.sp)
        .bind(w.admin)
        .fetch_one(&mut *tx)
        .await?
    };
    assert_eq!((ws_admins, org_admins), (0, 0), "no role was written");
    Ok(())
}

/// An RFC 3339 time `hours` from now.
fn in_hours(hours: i64) -> Result<String, jiff::Error> {
    Ok(jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_hours(hours))?
        .to_string())
}

impl World {
    /// Ends every grant with an end, as if it had been given two hours ago; no sweep runs in these tests.
    async fn end_now(&self) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "UPDATE grants SET granted_at = now() - interval '2 hours', expires_at = now() - interval '1 second' \
             WHERE expires_at IS NOT NULL",
        )
        .execute(&mut admin)
        .await?;
        Ok(())
    }

    /// The end the grant list shows for the service principal's direct `USE` on the workspace.
    async fn shown_end(&self) -> Result<Option<String>, Box<dyn Error>> {
        let (status, answer) = self.get(self.admin, &self.ws_object(), None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let row = answer["items"]
            .as_array()
            .and_then(|a| a.iter().find(|i| i["grantee"]["id"] == sp(self.sp)))
            .ok_or("the grant is not listed")?;
        Ok(row
            .get("expires_at")
            .map(|v| v.as_str().unwrap_or("not a text").to_owned()))
    }
}

fn same_time(a: Option<String>, b: &str) -> Result<bool, Box<dyn Error>> {
    let a: jiff::Timestamp = a.ok_or("no end")?.parse()?;
    // The database keeps microseconds.
    Ok(a.as_microsecond() == b.parse::<jiff::Timestamp>()?.as_microsecond())
}

#[tokio::test]
async fn an_end_is_set_kept_when_absent_and_removed_by_null() -> TestResult {
    let w = world().await?;
    let end = in_hours(5)?;
    let body = json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": ["USE"]});
    let mut with_end = body.clone();
    with_end["expires_at"] = json!(end);
    let mut without = body.clone();
    without["expires_at"] = Value::Null;

    let (status, answer) = w.post(w.admin, with_end).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(same_time(w.shown_end().await?, &end)?);
    let (status, answer) = w.post(w.admin, body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(same_time(w.shown_end().await?, &end)?);
    let (status, answer) = w.post(w.admin, without).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.shown_end().await?, None);
    let actions: Vec<String> = w.records().await?.into_iter().map(|r| r.0).collect();
    // The call without an end changed nothing, so it left no record.
    assert_eq!(actions, ["grant.create", "grant.update"]);
    Ok(())
}

#[tokio::test]
async fn an_end_the_grant_cannot_take_is_400_and_writes_nothing() -> TestResult {
    let w = world().await?;
    w.make_org_admin(w.admin).await?;
    let body = |verb: &str, end: Value| json!({"object": w.ws_object(), "grantee": sp(w.sp), "verbs": [verb], "expires_at": end});
    for end in [
        json!(in_hours(-1)?),
        json!("tomorrow"),
        json!("2030-01-01"),
        json!("2030-01-01T10:00:00"),
    ] {
        let (status, answer) = w.post(w.admin, body("USE", end.clone())).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{end} -> {answer}");
        assert_eq!(
            answer["error"]["details"][0]["field"], "expires_at",
            "{end} -> {answer}"
        );
    }
    let (status, answer) = w.post(w.admin, body("MANAGE", json!(in_hours(1)?))).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(class(&answer), "KRISHIV_GRANT_EXPIRY_ON_MANAGE", "{answer}");
    // A removal has no end to set, not even `null`.
    for end in [json!(in_hours(1)?), Value::Null] {
        let (status, answer) = w.delete(w.admin, body("USE", end)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["error"]["details"][0]["field"], "expires_at");
    }
    let org = json!({"object": w.team_object(), "grantee": person(w.viewer), "verbs": ["MANAGE"], "expires_at": in_hours(1)?});
    let (status, answer) = w.org_grant(w.admin, "POST", org).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["details"][0]["field"], "expires_at");
    assert_eq!(w.rows("workspace", &w.ws.to_string()).await?, vec![]);
    Ok(())
}

#[tokio::test]
async fn the_list_the_shared_lists_and_the_explanation_show_an_end_and_drop_the_row_at_it()
-> TestResult {
    let w = world().await?;
    let end = in_hours(5)?;
    for (object, verb) in [(w.ws_object(), "USE"), (w.compute_object(), "RUN")] {
        let (status, answer) = w
            .post(
                w.admin,
                json!({"object": object, "grantee": sp(w.sp), "verbs": [verb], "expires_at": end}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let ask = json!({"verb": "RUN", "object": w.compute_object()});
    let (status, answer) = w.explain(w.sp, ask.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed"], true, "{answer}");
    // The membership has no end; the grant on the compute has.
    let ends: Vec<(&Value, bool)> = answer["chain"]
        .as_array()
        .ok_or("no chain")?
        .iter()
        .map(|link| (&link["held_by"], link["expires_at"].is_string()))
        .collect();
    assert_eq!(
        ends,
        [(&json!("member"), false), (&json!("direct"), true)],
        "{answer}"
    );
    let (_, with_me) = w.shared(w.sp, "direction=with_me").await?;
    let (_, by_me) = w.shared(w.admin, "direction=by_me").await?;
    for page in [&with_me, &by_me] {
        assert_eq!(shared_items(page).len(), 2, "{page}");
        assert!(
            same_time(
                page["items"][0]["expires_at"].as_str().map(str::to_owned),
                &end
            )?,
            "{page}"
        );
    }

    w.end_now().await?;
    let (status, answer) = w.explain(w.sp, ask).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    let (_, with_me) = w.shared(w.sp, "direction=with_me").await?;
    let (_, by_me) = w.shared(w.admin, "direction=by_me").await?;
    for page in [&with_me, &by_me] {
        assert_eq!(shared_items(page), vec![], "{page}");
    }
    let (_, answer) = w.get(w.admin, &w.compute_object(), None).await?;
    assert!(
        !items(&answer).iter().any(|(who, _, _)| *who == sp(w.sp)),
        "{answer}"
    );
    Ok(())
}

/// Rule 9: the record of a change, a refusal or an explained access names the token it
/// was sent with, and a session's names none.
#[tokio::test]
async fn every_record_of_these_routes_names_the_token() -> TestResult {
    let mut w = world().await?;
    w.make_org_admin(w.admin).await?;
    let share = |to: String| json!({"object": w.compute_object(), "grantee": to, "verbs": ["RUN"]});
    let (to_sp, to_viewer) = (share(sp(w.sp)), share(person(w.viewer)));
    let explain = json!({"principal": sp(w.sp), "verb": "RUN", "object": w.compute_object()});
    let team = |to: String| json!({"object": w.team_object(), "grantee": to, "verbs": ["MANAGE"]});
    let (to_person, to_agent) = (team(person(w.viewer)), team(sp(w.agent)));
    let binding = |of: Uuid| format!("/api/v1/w/{}/role-bindings/{}", w.ws_id(), sp(of));
    let (of_sp, of_agent) = (binding(w.sp), binding(w.agent));

    let token = TokenId::from_uuid(Uuid::new_v4());
    w.token = Some(CallerToken(token));
    assert_eq!(w.post(w.admin, to_sp.clone()).await?.0, 200);
    assert_eq!(w.post(w.viewer, to_viewer).await?.0, 403);
    assert_eq!(w.explain(w.admin, explain.clone()).await?.0, 200);
    assert_eq!(w.explain(w.viewer, explain).await?.0, 403);
    let role = |r: &str| Some(json!({ "roles": [r] }));
    let put = w.send(w.admin, "PUT", &of_sp, role("operator")).await?;
    assert_eq!(put.0, 200, "{put:?}");
    let put = w.send(w.admin, "PUT", &of_agent, role("admin")).await?;
    assert_eq!(put.0, 400, "{put:?}");
    assert_eq!(w.org_grant(w.admin, "POST", to_person).await?.0, 200);
    assert_eq!(w.org_grant(w.admin, "POST", to_agent).await?.0, 400);
    w.token = None;
    assert_eq!(w.delete(w.admin, to_sp).await?.0, 204);

    let row = |act: &str, named: bool| (act.to_owned(), named.then(|| token.to_string()), true);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT action || ' ' || outcome, token_id, support_id IS NOT NULL FROM audit_records ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        records,
        [
            row("access.explain allowed", true),
            row("access.explain denied", true),
            row("grant.create allowed", true),
            row("grant.create denied", true),
            row("grant.delete allowed", false),
            row("role_binding.set allowed", true),
            row("role_binding.set denied", true),
        ]
    );
    let mut tx = w.db.store.organization(w.org).await?;
    let records: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT action || ' ' || outcome, token_id, support_id IS NOT NULL FROM org_audit_records ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        records,
        [
            row("org_grant.create allowed", true),
            row("org_grant.create denied", true),
        ]
    );
    Ok(())
}

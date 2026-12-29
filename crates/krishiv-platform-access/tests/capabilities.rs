// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET …/me/capabilities` behind the frame, against the database: what each role gets, and that the report agrees with
//! what the gate does on the routes it names.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_access::capabilities::{
    AlsoNeeds, CAPABILITIES, Capabilities, Create, Page, mount_capabilities,
};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, CapScope, Credential, FrameConfig, Listener, Method, RouteEntry,
    RouteTable, TokenCap,
};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

static LOOK: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/looks",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
);
static MANAGE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/manages",
    Credential::Needs {
        verb: "manage",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
);
static TRAIL: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/trail",
    Credential::Needs {
        verb: "use",
        resource_kind: "audit",
    },
    Audit::ReadNotRecorded,
);
static MAKE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/computes",
    Credential::Needs {
        verb: "create",
        resource_kind: "compute",
    },
    Audit::Action("compute.create"),
);

const PAGES: &[Page] = &[
    ("look", Some(&LOOK)),
    ("later", None),
    ("manage", Some(&MANAGE)),
    ("trail", Some(&TRAIL)),
];
/// `trail` stands on a route that admits every member, and is the admins' page all the same.
const ALSO: &[AlsoNeeds] = &[("trail", &MANAGE)];
const CREATES: &[Create] = &[("compute", &MAKE)];

struct World {
    app: Router,
    org: Uuid,
    ws: Uuid,
    other_ws: Uuid,
    db: TestDb,
}

/// The test's authentication: `x-principal` names the caller; `x-scope` (`read`, `run`, `write`) and
/// `x-limit` (a workspace id) make it a token's.
async fn authenticate(mut request: Request, next: Next) -> Response {
    let headers: &HeaderMap = request.headers();
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let caller = text("x-org")
        .zip(text("x-principal"))
        .and_then(|(o, p)| Some((o.parse::<Uuid>().ok()?, p.parse::<Uuid>().ok()?)));
    let scope = text("x-scope").map(|s| match s.as_str() {
        "read" => CapScope::Read,
        "run" => CapScope::Run,
        _ => CapScope::Write,
    });
    let limit: Vec<Uuid> = text("x-limit")
        .and_then(|t| t.parse().ok())
        .into_iter()
        .collect();
    if let Some((org_id, principal_id)) = caller {
        request.extensions_mut().insert(Caller {
            org_id,
            principal_id,
        });
        if let Some(scope) = scope {
            request.extensions_mut().insert(TokenCap {
                scope,
                workspaces: limit.into(),
            });
        }
    }
    next.run(request).await
}

async fn ok() -> &'static str {
    "ok"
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

async fn principal(db: &TestDb, org: Uuid, state: &'static str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let sql = match state {
        "active" => {
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', $2::text, $2::text)"
        }
        _ => {
            "INSERT INTO principals (org_id, id, kind, name, name_key, state) VALUES ($1, $2, 'service', $2::text, $2::text, 'deactivated')"
        }
    };
    exec(db, org, None, sql, &[org, id]).await?;
    Ok(id)
}

async fn role(db: &TestDb, org: Uuid, ws: Uuid, who: Uuid, role: &str) -> TestResult {
    let sql = match role {
        "viewer" => {
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ($1, $2, $3, 'viewer', $3)"
        }
        "operator" => {
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ($1, $2, $3, 'operator', $3)"
        }
        _ => {
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ($1, $2, $3, 'admin', $3)"
        }
    };
    exec(db, org, Some(ws), sql, &[org, ws, who]).await
}

async fn member(db: &TestDb, org: Uuid, ws: Uuid, who: Uuid) -> TestResult {
    exec(
        db,
        org,
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[org, ws, who],
    )
    .await
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, other_ws) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for (id, name) in [(ws, "a"), (other_ws, "b")] {
        let label = format!("{label}{name}");
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $4, 'local')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let table = RouteTable::new(vec![&CAPABILITIES, &LOOK, &MANAGE, &TRAIL, &MAKE])
        .map_err(|p| format!("{p:?}"))?;
    let check: Arc<dyn AccessCheck> = Arc::new(RoleCheck::new(db.store.clone()));
    let router = ApiRouter::<()>::new(table, Listener::Public)
        .access(Arc::clone(&check))
        .authenticate(axum::middleware::from_fn(authenticate))
        .mount(&LOOK, ok)?
        .mount(&MANAGE, ok)?
        .mount(&TRAIL, ok)?
        .mount(&MAKE, ok)?;
    let app = mount_capabilities(
        router,
        &Capabilities::new(check, PAGES, CREATES).also_needs(ALSO),
    )?
    .finish((), FrameConfig::default())?;
    Ok(World {
        app,
        org,
        ws,
        other_ws,
        db,
    })
}

impl World {
    async fn call(
        &self,
        entry: &RouteEntry,
        ws: &str,
        who: Option<Uuid>,
        token: &[(&str, &str)],
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let put = entry.method == Method::Put;
        let mut request = Request::builder()
            .method(if put { "PUT" } else { "GET" })
            .uri(entry.path.replace("{ws}", ws));
        if let Some(who) = who {
            request = request
                .header("x-org", self.org.to_string())
                .header("x-principal", who.to_string());
        }
        if put {
            request = request.header("content-type", "application/json");
        }
        for (name, value) in token {
            request = request.header(*name, *value);
        }
        let body = if put { "{}" } else { "" };
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body))?)
            .await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    /// The report, after checking that each page and kind in it agrees with the gate on the routes it needs.
    async fn report(&self, who: Uuid, token: &[(&str, &str)]) -> Result<Value, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws).to_string();
        let (status, report) = self.call(&CAPABILITIES, &ws, Some(who), token).await?;
        assert_eq!(status, StatusCode::OK, "{report}");
        for (page, entry) in PAGES {
            let Some(entry) = entry else { continue };
            let mut admitted = self.call(entry, &ws, Some(who), token).await?.0 == StatusCode::OK;
            for (_, also) in ALSO.iter().filter(|(needing, _)| needing == page) {
                admitted &= self.call(also, &ws, Some(who), token).await?.0 == StatusCode::OK;
            }
            let open = report["pages"]
                .as_array()
                .is_some_and(|open| open.contains(&json!(page)));
            assert_eq!(open, admitted, "page {page}: {report}");
        }
        for (kind, entry) in CREATES {
            let admitted = self.call(entry, &ws, Some(who), token).await?.0 == StatusCode::OK;
            assert_eq!(
                report["verbs"][*kind],
                if admitted {
                    json!(["CREATE"])
                } else {
                    json!([])
                },
                "kind {kind}: {report}"
            );
        }
        Ok(report)
    }
}

fn expected(verbs: &Value, look: bool, manage: bool) -> Value {
    let (mut pages, mut closed) = (Vec::new(), Vec::new());
    for (page, open, reason) in [
        ("look", look, "role"),
        ("later", false, "phase"),
        ("manage", manage, "role"),
        ("trail", manage, "role"),
    ] {
        if open {
            pages.push(json!(page));
        } else {
            closed.push(json!({"page": page, "reason": reason}));
        }
    }
    json!({"verbs": verbs, "pages": pages, "closed": closed})
}

#[tokio::test]
async fn each_role_gets_the_pages_and_kinds_its_routes_admit() -> TestResult {
    let w = world().await?;
    let creates = json!({"compute": ["CREATE"]});
    let nothing = json!({"compute": []});
    for (name, verbs, manages) in [
        ("admin", &creates, true),
        ("operator", &creates, false),
        ("viewer", &nothing, false),
    ] {
        let who = principal(&w.db, w.org, "active").await?;
        role(&w.db, w.org, w.ws, who, name).await?;
        assert_eq!(
            w.report(who, &[]).await?,
            expected(verbs, true, manages),
            "{name}"
        );
    }
    let plain = principal(&w.db, w.org, "active").await?;
    member(&w.db, w.org, w.ws, plain).await?;
    assert_eq!(w.report(plain, &[]).await?, expected(&nothing, true, false));
    Ok(())
}

/// The second route closes the page, not the route the page stands on: a member still gets the route's own answer.
#[tokio::test]
async fn a_page_closed_by_its_second_route_leaves_its_own_route_open() -> TestResult {
    let w = world().await?;
    let ws = WorkspaceId::from_uuid(w.ws).to_string();
    let plain = principal(&w.db, w.org, "active").await?;
    member(&w.db, w.org, w.ws, plain).await?;
    let report = w.report(plain, &[]).await?;
    assert!(
        report["closed"]
            .as_array()
            .is_some_and(|c| c.contains(&json!({"page": "trail", "reason": "role"}))),
        "{report}"
    );
    let (status, body) = w.call(&TRAIL, &ws, Some(plain), &[]).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn an_organization_admin_who_is_no_member_gets_the_managing_pages() -> TestResult {
    let w = world().await?;
    let who = principal(&w.db, w.org, "active").await?;
    exec(
        &w.db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, who],
    )
    .await?;
    assert_eq!(
        w.report(who, &[]).await?,
        expected(&json!({"compute": []}), false, true)
    );
    Ok(())
}

#[tokio::test]
async fn who_does_not_see_the_workspace_gets_no_report() -> TestResult {
    let w = world().await?;
    let ws = WorkspaceId::from_uuid(w.ws).to_string();
    let absent = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let stranger = principal(&w.db, w.org, "active").await?;
    role(&w.db, w.org, w.other_ws, stranger, "admin").await?;
    let gone = principal(&w.db, w.org, "deactivated").await?;
    role(&w.db, w.org, w.ws, gone, "admin").await?;
    for (who, at, status) in [
        (Some(stranger), ws.as_str(), StatusCode::NOT_FOUND),
        (Some(stranger), absent.as_str(), StatusCode::NOT_FOUND),
        (Some(stranger), "not-an-id", StatusCode::NOT_FOUND),
        (Some(gone), ws.as_str(), StatusCode::FORBIDDEN),
        (None, ws.as_str(), StatusCode::UNAUTHORIZED),
    ] {
        let (got, body) = w.call(&CAPABILITIES, at, who, &[]).await?;
        assert_eq!(got, status, "{who:?} at {at}: {body}");
    }
    Ok(())
}

#[tokio::test]
async fn a_token_gets_no_more_than_its_scope_and_workspaces() -> TestResult {
    let w = world().await?;
    let who = principal(&w.db, w.org, "active").await?;
    role(&w.db, w.org, w.ws, who, "admin").await?;
    let (here, other) = (w.ws.to_string(), w.other_ws.to_string());
    assert_eq!(
        w.report(who, &[("x-scope", "read")]).await?,
        expected(&json!({"compute": []}), true, true)
    );
    assert_eq!(
        w.report(who, &[("x-scope", "write"), ("x-limit", &here)])
            .await?,
        expected(&json!({"compute": ["CREATE"]}), true, true)
    );
    let ws = WorkspaceId::from_uuid(w.ws).to_string();
    let limited = [("x-scope", "write"), ("x-limit", other.as_str())];
    let (status, body) = w.call(&CAPABILITIES, &ws, Some(who), &limited).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    Ok(())
}

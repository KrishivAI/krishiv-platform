// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`RoleCheck`] behind the frame, against the database: who reaches which route by the organization admin role
//! and the workspace roles, `404` for a workspace the caller may not see, a deactivated principal refused, and a
//! bearer token's cap ([`TokenCap`]) applied before the decision.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, CapScope, Credential, FrameConfig, Listener, Method, RouteEntry,
    RouteTable, TOKEN_SCOPE, TokenCap,
};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, ServicePrincipalId, TeamId, WorkspaceId};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

static WS_USE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/thing",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
);
static WS_MANAGE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/thing",
    Credential::Needs {
        verb: "manage",
        resource_kind: "workspace",
    },
    Audit::Action("thing.set"),
);
static RUN_COMPUTE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/thing",
    Credential::Needs {
        verb: "run",
        resource_kind: "compute",
    },
    Audit::ReadNotRecorded,
);
static ORG_USE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/thing",
    Credential::Needs {
        verb: "use",
        resource_kind: "organization",
    },
    Audit::ReadNotRecorded,
);
static ORG_MANAGE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/thing",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action("org_thing.set"),
);
/// The shapes of `GET` / `PATCH /api/v1/org` (identity `tenancy.rs` `ORG`, `ORG_UPDATE`): the organization's own
/// path, with no trailing `/`.
static ORG_ROOT_USE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org",
    Credential::Needs {
        verb: "use",
        resource_kind: "organization",
    },
    Audit::ReadNotRecorded,
);
static ORG_ROOT_UPDATE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action("organization.update"),
);
/// The shapes of `GET` / `PATCH /api/v1/org/workspaces/{ws}` (a `workspace` verb) and `:restore` (the
/// organization's).
static ORG_WS_USE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/workspaces/{ws}",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
);
static ORG_WS_RENAME: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/workspaces/{ws}",
    Credential::Needs {
        verb: "manage",
        resource_kind: "workspace",
    },
    Audit::Action("workspace.rename"),
);
static ORG_WS_RESTORE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/workspaces/{ws}/restore",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action("workspace.restore"),
);

/// One organization with two workspaces and its principals.
struct World {
    app: Router,
    org: Uuid,
    ws: Uuid,
    other_ws: Uuid,
    _db: TestDb,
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

    let table = RouteTable::new(vec![
        &WS_USE,
        &WS_MANAGE,
        &RUN_COMPUTE,
        &ORG_USE,
        &ORG_MANAGE,
        &ORG_ROOT_USE,
        &ORG_ROOT_UPDATE,
        &ORG_WS_USE,
        &ORG_WS_RENAME,
        &ORG_WS_RESTORE,
    ])
    .map_err(|p| format!("{p:?}"))?;
    let app = ApiRouter::<()>::new(table, Listener::Public)
        .access(Arc::new(RoleCheck::new(db.store.clone())))
        .authenticate(axum::middleware::from_fn(authenticate))
        .mount(&WS_USE, ok)?
        .mount(&WS_MANAGE, ok)?
        .mount(&RUN_COMPUTE, ok)?
        .mount(&ORG_USE, ok)?
        .mount(&ORG_MANAGE, ok)?
        .mount(&ORG_ROOT_USE, ok)?
        .mount(&ORG_ROOT_UPDATE, ok)?
        .mount(&ORG_WS_USE, ok)?
        .mount(&ORG_WS_RENAME, ok)?
        .mount(&ORG_WS_RESTORE, ok)?
        .finish((), FrameConfig::default())?;
    Ok(World {
        app,
        org,
        ws,
        other_ws,
        _db: db,
    })
}

/// How a request is sent: the caller and, for a token, its scope and workspace limit.
#[derive(Clone, Copy)]
struct As<'a> {
    principal: Uuid,
    scope: Option<&'a str>,
    limit: Option<Uuid>,
}

fn person(principal: Uuid) -> As<'static> {
    As {
        principal,
        scope: None,
        limit: None,
    }
}

impl World {
    fn path(&self, template: &str, ws: Uuid) -> String {
        template
            .replace("{ws}", &WorkspaceId::from_uuid(ws).to_string())
            .replace("{compute}", "cmp_x")
    }

    async fn call(
        &self,
        entry: &RouteEntry,
        ws: Uuid,
        who: As<'_>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let method = match entry.method {
            Method::Get => "GET",
            _ => "PUT",
        };
        let mut request = Request::builder()
            .method(method)
            .uri(self.path(entry.path, ws))
            .header("x-org", self.org.to_string())
            .header("x-principal", who.principal.to_string());
        if method == "PUT" {
            request = request.header("content-type", "application/json");
        }
        if let Some(scope) = who.scope {
            request = request.header("x-scope", scope);
        }
        if let Some(limit) = who.limit {
            request = request.header("x-limit", limit.to_string());
        }
        let body = if method == "PUT" { "{}" } else { "" };
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body))?)
            .await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok((status, body))
    }

    async fn status(
        &self,
        entry: &RouteEntry,
        ws: Uuid,
        who: As<'_>,
    ) -> Result<StatusCode, Box<dyn Error>> {
        Ok(self.call(entry, ws, who).await?.0)
    }
}

#[tokio::test]
async fn the_workspace_roles_decide_and_a_stranger_sees_nothing() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let viewer = principal(db, w.org, "active").await?;
    member(db, w.org, w.ws, viewer).await?;
    role(db, w.org, w.ws, viewer, "viewer").await?;
    let admin = principal(db, w.org, "active").await?;
    role(db, w.org, w.ws, admin, "admin").await?;
    let plain = principal(db, w.org, "active").await?;
    member(db, w.org, w.ws, plain).await?;
    let stranger = principal(db, w.org, "active").await?;

    let ws = w.ws;
    assert_eq!(w.status(&WS_USE, ws, person(viewer)).await?, StatusCode::OK);
    assert_eq!(
        w.status(&RUN_COMPUTE, ws, person(viewer)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&WS_MANAGE, ws, person(viewer)).await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        w.status(&WS_MANAGE, ws, person(admin)).await?,
        StatusCode::OK
    );
    assert_eq!(w.status(&WS_USE, ws, person(plain)).await?, StatusCode::OK);
    assert_eq!(
        w.status(&RUN_COMPUTE, ws, person(plain)).await?,
        StatusCode::FORBIDDEN
    );
    for entry in [&WS_USE, &WS_MANAGE, &RUN_COMPUTE] {
        assert_eq!(
            w.status(entry, ws, person(stranger)).await?,
            StatusCode::NOT_FOUND,
            "{}",
            entry.path
        );
    }
    // A role in one workspace shows nothing of the other.
    assert_eq!(
        w.status(&WS_USE, w.other_ws, person(admin)).await?,
        StatusCode::NOT_FOUND
    );
    // A workspace of no organization of the caller's.
    assert_eq!(
        w.status(&WS_USE, Uuid::new_v4(), person(admin)).await?,
        StatusCode::NOT_FOUND
    );
    // The organization's use is everyone's, its management is not.
    assert_eq!(
        w.status(&ORG_USE, ws, person(stranger)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&ORG_MANAGE, ws, person(admin)).await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

/// The gate counts the roles the full decision counts: a person's only with a membership, an agent's only `viewer`
/// (never `org_admin`).
#[tokio::test]
async fn a_person_without_membership_and_an_agents_operator_role_give_nothing() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let (gone, agent) = (Uuid::new_v4(), Uuid::new_v4());
    exec(
        db,
        w.org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', 'p', 'p', 'p@example.com', 'p@example.com'), \
         ($1, $3, 'agent', 'a', 'a', NULL, NULL)",
        &[w.org, gone, agent],
    )
    .await?;
    role(db, w.org, w.ws, gone, "admin").await?;
    for entry in [&WS_USE, &WS_MANAGE, &RUN_COMPUTE] {
        assert_eq!(
            w.status(entry, w.ws, person(gone)).await?,
            StatusCode::NOT_FOUND,
            "{}",
            entry.path
        );
    }
    // The same binding counts once the person is a member.
    member(db, w.org, w.ws, gone).await?;
    assert_eq!(
        w.status(&WS_MANAGE, w.ws, person(gone)).await?,
        StatusCode::OK
    );

    role(db, w.org, w.ws, agent, "operator").await?;
    assert_eq!(
        w.status(&RUN_COMPUTE, w.ws, person(agent)).await?,
        StatusCode::NOT_FOUND
    );
    role(db, w.org, w.ws, agent, "viewer").await?;
    assert_eq!(
        w.status(&RUN_COMPUTE, w.ws, person(agent)).await?,
        StatusCode::OK
    );
    // An `org_admin` row (no route binds an agent so) gives it nothing either.
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, agent],
    )
    .await?;
    assert_eq!(
        w.status(&ORG_MANAGE, w.ws, person(agent)).await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

/// A team's membership lets everyone in the team enter the workspace and no more, and its role is theirs, member of
/// the workspace or not, for as long as they are in it and it is active; an agent gets nothing by either, and nobody
/// gets anything in another workspace.
#[tokio::test]
async fn a_teams_role_counts_for_its_people_and_never_for_an_agent() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let (team, ana, agent) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    exec(
        db,
        w.org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'team', 'crew', 'crew', NULL, NULL), \
         ($1, $3, 'person', 'ana', 'ana', 'ana@example.com', 'ana@example.com'), \
         ($1, $4, 'agent', 'bot', 'bot', NULL, NULL)",
        &[w.org, team, ana, agent],
    )
    .await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3), ($1, $2, $4)",
        &[w.org, team, ana, agent],
    )
    .await?;
    // The team is a member and holds no role: its people enter the workspace, as in the full decision.
    member(db, w.org, w.ws, team).await?;
    let (ok, forbidden, hidden) = (StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND);
    assert_eq!(w.status(&WS_USE, w.ws, person(ana)).await?, ok);
    for entry in [&RUN_COMPUTE, &WS_MANAGE] {
        let status = w.status(entry, w.ws, person(ana)).await?;
        assert_eq!(status, forbidden, "a member with no role: {}", entry.path);
    }
    assert_eq!(w.status(&WS_USE, w.other_ws, person(ana)).await?, hidden);
    assert_eq!(w.status(&WS_USE, w.ws, person(agent)).await?, hidden);
    for (held, run, manage) in [("viewer", ok, forbidden), ("admin", ok, ok)] {
        role(db, w.org, w.ws, team, held).await?;
        assert_eq!(w.status(&WS_USE, w.ws, person(ana)).await?, ok, "{held}");
        assert_eq!(w.status(&RUN_COMPUTE, w.ws, person(ana)).await?, run);
        assert_eq!(w.status(&WS_MANAGE, w.ws, person(ana)).await?, manage);
        assert_eq!(w.status(&WS_USE, w.other_ws, person(ana)).await?, hidden);
        for entry in [&WS_USE, &RUN_COMPUTE, &WS_MANAGE] {
            let status = w.status(entry, w.ws, person(agent)).await?;
            assert_eq!(status, hidden, "an agent, {held}: {}", entry.path);
        }
    }
    // A deactivated team gives nothing.
    for (state, status) in [
        (
            "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2",
            hidden,
        ),
        (
            "UPDATE principals SET state = 'active' WHERE org_id = $1 AND id = $2",
            ok,
        ),
    ] {
        exec(db, w.org, None, state, &[w.org, team]).await?;
        assert_eq!(w.status(&WS_USE, w.ws, person(ana)).await?, status);
    }
    // Out of the team, out of the workspace.
    exec(
        db,
        w.org,
        None,
        "DELETE FROM team_members WHERE org_id = $1 AND team_id = $2 AND principal_id = $3",
        &[w.org, team, ana],
    )
    .await?;
    assert_eq!(w.status(&WS_USE, w.ws, person(ana)).await?, hidden);
    Ok(())
}

#[tokio::test]
async fn the_organization_admin_manages_without_a_data_right() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let boss = principal(db, w.org, "active").await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, boss],
    )
    .await?;
    assert_eq!(
        w.status(&ORG_MANAGE, w.ws, person(boss)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&WS_MANAGE, w.other_ws, person(boss)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&WS_USE, w.other_ws, person(boss)).await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        w.status(&RUN_COMPUTE, w.other_ws, person(boss)).await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

/// `GET` / `PATCH /api/v1/org` are organization routes although no `/` follows `org`: the organization admin
/// reads and changes the organization, a member reads it and is refused the change.
#[tokio::test]
async fn the_organizations_own_path_is_an_organization_route() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let boss = principal(db, w.org, "active").await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, boss],
    )
    .await?;
    let plain = principal(db, w.org, "active").await?;
    member(db, w.org, w.ws, plain).await?;

    assert_eq!(
        w.status(&ORG_ROOT_USE, w.ws, person(boss)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&ORG_ROOT_UPDATE, w.ws, person(boss)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&ORG_ROOT_USE, w.ws, person(plain)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&ORG_ROOT_UPDATE, w.ws, person(plain)).await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

/// `/api/v1/org/workspaces/{ws}`: the organization admin reaches a deleted workspace (`GET` by id, `:restore`,
/// tenancy.md section 7) and gets `404` only for none of the organization's; the `workspace` verbs there are
/// also the workspace's own (a member reads it, its admin renames it), and the organization's verbs are not.
#[tokio::test]
async fn the_organization_workspace_routes() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let boss = principal(db, w.org, "active").await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, boss],
    )
    .await?;
    let plain = principal(db, w.org, "active").await?;
    member(db, w.org, w.ws, plain).await?;
    let ws_admin = principal(db, w.org, "active").await?;
    role(db, w.org, w.ws, ws_admin, "admin").await?;
    let stranger = principal(db, w.org, "active").await?;

    assert_eq!(
        w.status(&ORG_WS_USE, w.ws, person(plain)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&ORG_WS_RENAME, w.ws, person(plain)).await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        w.status(&ORG_WS_RENAME, w.ws, person(ws_admin)).await?,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&ORG_WS_RESTORE, w.ws, person(ws_admin)).await?,
        StatusCode::FORBIDDEN
    );
    for entry in [&ORG_WS_USE, &ORG_WS_RENAME] {
        assert_eq!(
            w.status(entry, w.ws, person(stranger)).await?,
            StatusCode::NOT_FOUND
        );
    }

    // `other_ws` deleted, in its grace period.
    exec(
        db,
        w.org,
        Some(w.other_ws),
        "UPDATE workspaces SET deleted_at = now() WHERE id = $1",
        &[w.other_ws],
    )
    .await?;
    for entry in [&ORG_WS_USE, &ORG_WS_RESTORE] {
        assert_eq!(
            w.status(entry, w.other_ws, person(boss)).await?,
            StatusCode::OK
        );
    }
    // Every other route sees it absent, the admin's included.
    assert_eq!(
        w.status(&WS_MANAGE, w.other_ws, person(boss)).await?,
        StatusCode::NOT_FOUND
    );
    role(db, w.org, w.other_ws, ws_admin, "admin").await?;
    assert_eq!(
        w.status(&ORG_WS_RENAME, w.other_ws, person(ws_admin))
            .await?,
        StatusCode::NOT_FOUND
    );
    // None of the organization's workspaces.
    for entry in [&ORG_WS_USE, &ORG_WS_RESTORE] {
        assert_eq!(
            w.status(entry, Uuid::new_v4(), person(boss)).await?,
            StatusCode::NOT_FOUND
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_deactivated_principal_is_refused_whatever_it_holds() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let gone = principal(db, w.org, "deactivated").await?;
    member(db, w.org, w.ws, gone).await?;
    role(db, w.org, w.ws, gone, "admin").await?;
    for entry in [&WS_USE, &WS_MANAGE, &ORG_USE] {
        assert_eq!(
            w.status(entry, w.ws, person(gone)).await?,
            StatusCode::FORBIDDEN,
            "{}",
            entry.path
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_token_gets_no_more_than_its_cap_and_its_holders_roles() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let admin = principal(db, w.org, "active").await?;
    role(db, w.org, w.ws, admin, "admin").await?;
    role(db, w.org, w.other_ws, admin, "admin").await?;
    let viewer = principal(db, w.org, "active").await?;
    role(db, w.org, w.ws, viewer, "viewer").await?;

    let token = |principal, scope, limit| As {
        principal,
        scope: Some(scope),
        limit,
    };
    // Scope: a read token reads, and changes nothing even for an admin.
    assert_eq!(
        w.status(&WS_USE, w.ws, token(admin, "read", None)).await?,
        StatusCode::OK
    );
    let (status, body) = w.call(&WS_MANAGE, w.ws, token(admin, "read", None)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["class"], TOKEN_SCOPE, "{body}");
    assert_eq!(
        w.status(&WS_MANAGE, w.ws, token(admin, "run", None))
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        w.status(&WS_MANAGE, w.ws, token(admin, "write", None))
            .await?,
        StatusCode::OK
    );
    // A write token never widens its holder.
    assert_eq!(
        w.status(&WS_MANAGE, w.ws, token(viewer, "write", None))
            .await?,
        StatusCode::FORBIDDEN
    );

    // The workspace limit.
    let limited = token(admin, "write", Some(w.ws));
    assert_eq!(w.status(&WS_MANAGE, w.ws, limited).await?, StatusCode::OK);
    let (status, body) = w.call(&WS_USE, w.other_ws, limited).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["class"], TOKEN_SCOPE, "{body}");
    assert_eq!(
        w.status(&ORG_USE, w.ws, limited).await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

static TEAM_MEMBERS: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/teams/{team}/members",
    Credential::Needs {
        verb: "manage",
        resource_kind: "team",
    },
    Audit::Action("team.member_add"),
);
static SP_TOKENS: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/service-principals/{service_principal}/tokens",
    Credential::Needs {
        verb: "manage",
        resource_kind: "service_principal",
    },
    Audit::Action("token.create"),
);

/// `/org/teams/{team}/members` and `/org/service-principals/{sp}/tokens` (the `org_grants` row): the
/// organization admin, or a holder of `MANAGE` on that object directly or through a team; never an agent, even
/// with a row planted past the writer; nothing on another object.
#[tokio::test]
async fn a_manage_holder_reaches_its_team_and_service_principal_routes_only() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let table = RouteTable::new(vec![&TEAM_MEMBERS, &SP_TOKENS]).map_err(|p| format!("{p:?}"))?;
    let app = ApiRouter::<()>::new(table, Listener::Public)
        .access(Arc::new(RoleCheck::new(db.store.clone())))
        .authenticate(axum::middleware::from_fn(authenticate))
        .mount(&TEAM_MEMBERS, ok)?
        .mount(&SP_TOKENS, ok)?
        .finish((), FrameConfig::default())?;
    let ids: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
    let (team, other_team, sp, holder, via, agent, stranger, admin) = (
        ids[0], ids[1], ids[2], ids[3], ids[4], ids[5], ids[6], ids[7],
    );
    exec(
        db,
        w.org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'team', 't', 't'), ($1, $3, 'team', 'u', 'u'), ($1, $4, 'service', 's', 's'), \
         ($1, $5, 'service', 'h', 'h'), ($1, $6, 'service', 'v', 'v'), ($1, $7, 'agent', 'a', 'a'), \
         ($1, $8, 'service', 'x', 'x'), ($1, $9, 'service', 'd', 'd')",
        &[w.org, team, other_team, sp, holder, via, agent, stranger, admin],
    )
    .await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[w.org, other_team, via],
    )
    .await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, admin],
    )
    .await?;
    // `holder` and `agent` hold MANAGE on `team`; `other_team` (so `via`) on `sp`, on which `stranger`
    // holds `USE` only: work may run as it, and its tokens stay out of reach.
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) VALUES \
         ($1, gen_random_uuid(), 'team', $2::text, 'MANAGE', '', $3, $6), \
         ($1, gen_random_uuid(), 'team', $2::text, 'MANAGE', '', $4, $6), \
         ($1, gen_random_uuid(), 'service_principal', $5::text, 'MANAGE', '', $7, $6), \
         ($1, gen_random_uuid(), 'service_principal', $5::text, 'USE', '', $8, $6)",
        &[w.org, team, holder, agent, sp, admin, other_team, stranger],
    )
    .await?;
    let team_uri = |t: Uuid| format!("/api/v1/org/teams/{}/members", TeamId::from_uuid(t));
    let sp_uri = |s: Uuid| {
        format!(
            "/api/v1/org/service-principals/{}/tokens",
            ServicePrincipalId::from_uuid(s)
        )
    };
    let send = |uri: String, who: Uuid| {
        let app = app.clone();
        let org = w.org;
        async move {
            let request = Request::builder()
                .method("PUT")
                .uri(uri)
                .header("x-org", org.to_string())
                .header("x-principal", who.to_string())
                .header("content-type", "application/json")
                .body(Body::from("{}"))?;
            let response = app.oneshot(request).await?;
            Ok::<_, Box<dyn Error>>(response.status())
        }
    };
    for (uri, who, wanted) in [
        (team_uri(team), holder, StatusCode::OK),
        (team_uri(team), admin, StatusCode::OK),
        (team_uri(team), agent, StatusCode::FORBIDDEN),
        (team_uri(team), via, StatusCode::FORBIDDEN),
        (team_uri(team), stranger, StatusCode::FORBIDDEN),
        (team_uri(other_team), holder, StatusCode::FORBIDDEN),
        (sp_uri(sp), via, StatusCode::OK),
        (sp_uri(sp), admin, StatusCode::OK),
        (sp_uri(sp), holder, StatusCode::FORBIDDEN),
        (sp_uri(sp), stranger, StatusCode::FORBIDDEN),
        (sp_uri(holder), via, StatusCode::FORBIDDEN),
        // A team's grant names no service principal of the same id, and an id that does not parse names nothing.
        (sp_uri(team), holder, StatusCode::FORBIDDEN),
        (
            "/api/v1/org/teams/nope/members".to_owned(),
            holder,
            StatusCode::FORBIDDEN,
        ),
    ] {
        assert_eq!(send(uri.clone(), who).await?, wanted, "{uri} {who}");
    }
    Ok(())
}

#[tokio::test]
async fn no_row_makes_an_agent_more_than_a_viewer() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let check = RoleCheck::new(db.store.clone());
    let at = [("ws".to_owned(), WorkspaceId::from_uuid(w.ws).to_string())];
    for (kind, held) in [("agent", false), ("service", true)] {
        let id = Uuid::new_v4();
        let sql = match kind {
            "agent" => {
                "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', $2::text, $2::text)"
            }
            _ => {
                "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', $2::text, $2::text)"
            }
        };
        exec(db, w.org, None, sql, &[w.org, id]).await?;
        let caller = Caller {
            org_id: w.org,
            principal_id: id,
        };
        role(db, w.org, w.ws, id, "admin").await?;
        for verb in ["use", "manage"] {
            let holds = check.holds(&caller, verb, "workspace", &at).await?;
            assert_eq!(holds, held, "{kind} {verb} as an admin");
        }
        role(db, w.org, w.ws, id, "viewer").await?;
        assert!(check.holds(&caller, "use", "workspace", &at).await?);
        assert_eq!(
            check.holds(&caller, "manage", "workspace", &at).await?,
            held
        );
    }
    Ok(())
}

#[tokio::test]
async fn holds_answers_the_workspace_rule_without_a_decision() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let viewer = principal(db, w.org, "active").await?;
    member(db, w.org, w.ws, viewer).await?;
    role(db, w.org, w.ws, viewer, "viewer").await?;
    let admin = principal(db, w.org, "active").await?;
    role(db, w.org, w.ws, admin, "admin").await?;
    let stranger = principal(db, w.org, "active").await?;
    let check = RoleCheck::new(db.store.clone());
    let mut admin_db = db.connect_admin().await?;
    let written = "SELECT (SELECT count(*) FROM audit_records) + (SELECT count(*) FROM org_audit_records) \
                   + (SELECT count(*) FROM install_audit_records) + (SELECT count(*) FROM audit_denial_counts) \
                   + (SELECT count(*) FROM org_audit_denial_counts) + (SELECT count(*) FROM install_denial_counts)";
    let before: i64 = sqlx::query_scalar(written).fetch_one(&mut admin_db).await?;
    let at = |ws: Uuid| [("ws".to_owned(), WorkspaceId::from_uuid(ws).to_string())];
    let caller = |principal_id| Caller {
        org_id: w.org,
        principal_id,
    };
    assert!(
        check
            .holds(&caller(admin), "manage", "workspace", &at(w.ws))
            .await?
    );
    assert!(
        !check
            .holds(&caller(viewer), "manage", "workspace", &at(w.ws))
            .await?
    );
    assert!(
        check
            .holds(&caller(viewer), "use", "workspace", &at(w.ws))
            .await?
    );
    assert!(
        !check
            .holds(&caller(stranger), "use", "workspace", &at(w.ws))
            .await?
    );
    assert!(
        !check
            .holds(&caller(admin), "manage", "workspace", &at(w.other_ws))
            .await?
    );
    let bad = [("ws".to_owned(), "not-an-id".to_owned())];
    assert!(
        !check
            .holds(&caller(admin), "manage", "workspace", &bad)
            .await?
    );
    assert!(
        !check
            .holds(&caller(admin), "manage", "workspace", &[])
            .await?
    );
    // A question about what one holds is a read: no audit record and no denial count (section 4 rule 6).
    let after: i64 = sqlx::query_scalar(written).fetch_one(&mut admin_db).await?;
    assert_eq!(after, before);
    Ok(())
}

/// The questions the pipelines routes ask about a pipeline of someone else: only the workspace's admin role holds
/// them by role. The owner of a pipeline is let through before the question.
#[tokio::test]
async fn only_a_workspace_admin_holds_a_verb_on_a_pipeline() -> TestResult {
    let w = world().await?;
    let db = &w._db;
    let check = RoleCheck::new(db.store.clone());
    let mut people = Vec::new();
    for who in ["admin", "operator", "viewer"] {
        let id = principal(db, w.org, "active").await?;
        member(db, w.org, w.ws, id).await?;
        role(db, w.org, w.ws, id, who).await?;
        people.push((who, id));
    }
    let plain = principal(db, w.org, "active").await?;
    member(db, w.org, w.ws, plain).await?;
    people.push(("member", plain));
    let org_admin = principal(db, w.org, "active").await?;
    exec(
        db,
        w.org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, org_admin],
    )
    .await?;
    people.push(("organization admin", org_admin));
    people.push(("stranger", principal(db, w.org, "active").await?));
    let gone = principal(db, w.org, "deactivated").await?;
    role(db, w.org, w.ws, gone, "admin").await?;
    people.push(("deactivated admin", gone));
    for (who, principal_id) in people {
        let caller = Caller {
            org_id: w.org,
            principal_id,
        };
        for verb in ["read", "write", "manage"] {
            for (ws, here) in [(w.ws, true), (w.other_ws, false)] {
                let at = [("ws".to_owned(), WorkspaceId::from_uuid(ws).to_string())];
                assert_eq!(
                    check.holds(&caller, verb, "pipeline", &at).await?,
                    who == "admin" && here,
                    "{who} {verb}, in the workspace: {here}"
                );
            }
        }
    }
    Ok(())
}

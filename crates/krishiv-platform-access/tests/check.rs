// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `check::DecisionCheck` against a test database: the full decision for a kind with a resolver, `RoleCheck`
//! for the rest.

use std::error::Error;
use std::sync::Arc;

use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::{
    DecisionCheck, Resolve, ResolveFuture, created_in_workspace, verb_of, workspace_node,
};
use krishiv_platform_access::decision::{Kind, Node, Verb};
use krishiv_platform_api::access::{AccessCheck, HoldsCheck};
use krishiv_platform_api::{Audit, Caller, Credential, Method, RouteEntry};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ErrorCode, PlatformId, WorkspaceId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

macro_rules! entry {
    ($name:ident, $method:ident, $path:literal, $verb:literal, $kind:literal) => {
        static $name: RouteEntry = RouteEntry::new(
            Method::$method,
            $path,
            Credential::Needs {
                verb: $verb,
                resource_kind: $kind,
            },
            Audit::ReadNotRecorded,
        );
    };
}

entry!(WS_USE, Get, "/api/v1/w/{ws}/thing", "use", "workspace");
entry!(
    WS_MANAGE,
    Put,
    "/api/v1/w/{ws}/thing",
    "manage",
    "workspace"
);
entry!(
    WS_CANCEL,
    Post,
    "/api/v1/w/{ws}/thing:cancel",
    "cancel",
    "workspace"
);
entry!(
    COMPUTE_RUN,
    Get,
    "/api/v1/w/{ws}/computes/{compute}/x",
    "run",
    "compute"
);
entry!(
    PROJECT_CREATE,
    Post,
    "/api/v1/w/{ws}/projects-x",
    "create",
    "project"
);
entry!(
    COMPUTE_CREATE,
    Post,
    "/api/v1/w/{ws}/computes-x",
    "create",
    "compute"
);
entry!(ORG_USE, Get, "/api/v1/org/thing", "use", "organization");
entry!(
    ORG_WS_MANAGE,
    Put,
    "/api/v1/org/workspaces/{ws}",
    "manage",
    "workspace"
);

/// The compute of the path parameter `compute`, when it is the one the test made.
struct ComputePath(Option<Uuid>);

impl Resolve for ComputePath {
    fn resolve<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            let named = params
                .iter()
                .find(|(name, _)| name == "compute")
                .and_then(|(_, v)| v.parse::<Uuid>().ok());
            Ok((named.is_some() && named == self.0).then(|| {
                vec![
                    workspace_node(workspace),
                    Node {
                        kind: Kind::Compute,
                        id: named.map(|u| u.to_string()).unwrap_or_default(),
                        owner: None,
                    },
                ]
            }))
        })
    }
}

/// One organization and workspace; `me` in `team` (bound `viewer`), `granted` with a `MANAGE` row on the
/// workspace and no membership or role, and `stranger`.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    me: Uuid,
    granted: Uuid,
    stranger: Uuid,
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
    let (me, team, granted, stranger) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    exec(
        &db,
        org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'service', $2::text, $2::text), ($1, $3, 'team', $3::text, $3::text), \
         ($1, $4, 'service', $4::text, $4::text), ($1, $5, 'service', $5::text, $5::text)",
        &[org, me, team, granted, stranger],
    )
    .await?;
    exec(
        &db,
        org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[org, team, me],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'viewer', $3)",
        &[org, ws, team],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'MANAGE', '', $3, $3)",
        &[org, ws, granted],
    )
    .await?;
    Ok(World {
        db,
        org,
        ws,
        me,
        granted,
        stranger,
    })
}

/// The answer's HTTP class: `"ok"`, `"403"` or `"404"`.
async fn ask(
    check: &DecisionCheck,
    w: &World,
    who: Uuid,
    entry: &'static RouteEntry,
    params: &[(&str, String)],
) -> Result<&'static str, Box<dyn Error>> {
    let caller = Caller {
        org_id: w.org,
        principal_id: who,
    };
    let Credential::Needs {
        verb,
        resource_kind,
    } = entry.credential
    else {
        return Err("not a Needs entry".into());
    };
    let params: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    match check
        .check(&caller, verb, resource_kind, entry, &params)
        .await
    {
        Ok(()) => Ok("ok"),
        Err(e) if e.code() == ErrorCode::PermissionDenied => Ok("403"),
        Err(e) if e.code() == ErrorCode::NotFound => Ok("404"),
        Err(e) => Err(format!("unexpected answer {e:?}").into()),
    }
}

fn ws_param(w: &World) -> (&'static str, String) {
    ("ws", WorkspaceId::from_uuid(w.ws).to_string())
}

#[tokio::test]
async fn a_workspace_route_takes_the_full_decision_and_the_rest_keep_role_check() -> TestResult {
    let w = world().await?;
    let check = DecisionCheck::new(w.db.store.clone(), Arc::new(Cache::default()));
    let ws = [ws_param(&w)];
    // The full decision: a team's role and a grant row count; RoleCheck reads the role only.
    assert_eq!(ask(&check, &w, w.me, &WS_USE, &ws).await?, "ok");
    assert_eq!(ask(&check, &w, w.me, &WS_MANAGE, &ws).await?, "403");
    assert_eq!(ask(&check, &w, w.granted, &WS_MANAGE, &ws).await?, "ok");
    assert_eq!(ask(&check, &w, w.stranger, &WS_USE, &ws).await?, "404");
    // A `{ws}` that is no workspace id is absent.
    assert_eq!(
        ask(&check, &w, w.me, &WS_USE, &[("ws", "nope".to_owned())]).await?,
        "404"
    );
    // RoleCheck's: a verb the decision has no word for, an organization route, a kind with no resolver.
    assert_eq!(ask(&check, &w, w.granted, &WS_CANCEL, &ws).await?, "404");
    assert_eq!(
        ask(&check, &w, w.granted, &ORG_WS_MANAGE, &ws).await?,
        "404"
    );
    assert_eq!(ask(&check, &w, w.stranger, &ORG_USE, &[]).await?, "ok");
    let compute = Uuid::new_v4();
    let at = [ws_param(&w), ("compute", compute.to_string())];
    assert_eq!(ask(&check, &w, w.me, &COMPUTE_RUN, &at).await?, "ok");
    assert_eq!(ask(&check, &w, w.granted, &COMPUTE_RUN, &at).await?, "404");
    Ok(())
}

#[tokio::test]
async fn a_registered_resolver_moves_its_kind_to_the_full_decision() -> TestResult {
    let w = world().await?;
    let compute = Uuid::new_v4();
    let check = DecisionCheck::new(w.db.store.clone(), Arc::new(Cache::default()))
        .with("compute", Arc::new(ComputePath(Some(compute))));
    let at = [ws_param(&w), ("compute", compute.to_string())];
    // The team's viewer role gives RUN on the compute node.
    assert_eq!(ask(&check, &w, w.me, &COMPUTE_RUN, &at).await?, "ok");
    assert_eq!(ask(&check, &w, w.stranger, &COMPUTE_RUN, &at).await?, "404");
    // No such compute: absent, whoever asks.
    let missing = [ws_param(&w), ("compute", Uuid::new_v4().to_string())];
    assert_eq!(
        ask(&check, &w, w.granted, &COMPUTE_RUN, &missing).await?,
        "404"
    );
    Ok(())
}

/// `CREATE PROJECT` and `CREATE COMPUTE` by a grant, through a team, by `MANAGE` and by role, as a route's check and as a
/// handler's question; one kind's `CREATE` is not another's.
#[tokio::test]
async fn creating_in_a_workspace_goes_by_the_create_grant_of_the_kind() -> TestResult {
    let w = world().await?;
    let check = || DecisionCheck::new(w.db.store.clone(), Arc::new(Cache::default()));
    let ws = [ws_param(&w)];
    let params: Vec<(String, String)> = ws
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    let holds = async |who: Uuid, kind: &'static str| {
        let caller = Caller {
            org_id: w.org,
            principal_id: who,
        };
        check().holds(&caller, "create", kind, &params).await
    };
    // A viewer sees the workspace and creates nothing; a stranger does not see it; `MANAGE` covers every `CREATE`.
    assert_eq!(ask(&check(), &w, w.me, &PROJECT_CREATE, &ws).await?, "403");
    assert_eq!(
        ask(&check(), &w, w.stranger, &PROJECT_CREATE, &ws).await?,
        "404"
    );
    assert_eq!(
        ask(&check(), &w, w.granted, &PROJECT_CREATE, &ws).await?,
        "ok"
    );
    assert!(!holds(w.me, "project").await?);
    assert!(!holds(w.stranger, "project").await?);
    assert!(holds(w.granted, "project").await?);

    // The grant names the team `me` is in.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         SELECT $1, $2, gen_random_uuid(), 'workspace', $2::text, 'CREATE', 'project', team_id, principal_id \
         FROM team_members WHERE principal_id = $3",
        &[w.org, w.ws, w.me],
    )
    .await?;
    assert_eq!(ask(&check(), &w, w.me, &PROJECT_CREATE, &ws).await?, "ok");
    assert_eq!(ask(&check(), &w, w.me, &COMPUTE_CREATE, &ws).await?, "403");
    assert!(holds(w.me, "project").await?);
    assert!(!holds(w.me, "compute").await?);

    // The operator role creates computes, not projects.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'operator', $3)",
        &[w.org, w.ws, w.stranger],
    )
    .await?;
    assert_eq!(
        ask(&check(), &w, w.stranger, &COMPUTE_CREATE, &ws).await?,
        "ok"
    );
    assert_eq!(
        ask(&check(), &w, w.stranger, &PROJECT_CREATE, &ws).await?,
        "403"
    );
    Ok(())
}

/// A question about an object only the handler knows is never answered with the gate's `use` on the workspace, and a
/// malformed workspace id is no right.
#[tokio::test]
async fn a_question_the_full_decision_cannot_answer_goes_to_the_roles() -> TestResult {
    let w = world().await?;
    let check = DecisionCheck::new(w.db.store.clone(), Arc::new(Cache::default()));
    let me = Caller {
        org_id: w.org,
        principal_id: w.me,
    };
    let (key, ws) = ws_param(&w);
    let ws = [(key.to_owned(), ws)];
    assert!(check.holds(&me, "use", "workspace", &ws).await?);
    assert!(!check.holds(&me, "manage", "object", &ws).await?);
    let bad = [("ws".to_owned(), "nope".to_owned())];
    assert!(!check.holds(&me, "use", "workspace", &bad).await?);
    assert!(!check.holds(&me, "create", "project", &[]).await?);
    Ok(())
}

#[test]
fn only_a_kind_made_in_a_workspace_is_created_there() {
    assert_eq!(created_in_workspace("project"), Some(Kind::Project));
    assert_eq!(created_in_workspace("compute"), Some(Kind::Compute));
    for word in ["table", "schema", "workspace", "thing"] {
        assert_eq!(created_in_workspace(word), None, "{word}");
    }
}

#[test]
fn route_verb_words_map_to_the_decisions_verbs() {
    assert_eq!(verb_of("use"), Some(Verb::Use));
    assert_eq!(verb_of("read"), Some(Verb::Read));
    assert_eq!(verb_of("write"), Some(Verb::Write));
    assert_eq!(verb_of("run"), Some(Verb::Run));
    assert_eq!(verb_of("run_code"), Some(Verb::RunCode));
    assert_eq!(verb_of("manage"), Some(Verb::Manage));
    assert_eq!(verb_of("cancel"), None);
    assert_eq!(verb_of("create"), None);
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit search over HTTP on the test Postgres: who sees which records and fields, the filters, the pages, and the
//! record that a read of what others did leaves. The access decision of the routes is the access crate's; here every
//! request is let in, and [`Admin`] answers whether the caller is an admin.

use std::error::Error;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_records::audit::{
    AuditTrail, audit_entries, install_audit_entries, mount_audit, mount_install_audit,
};
use krishiv_platform_store::install::init_identity;
use krishiv_platform_store::records::audit::{
    ActorKind, AuditRecord, Change, Object, Outcome, Party, PrincipalKind, RecordTable,
    write_record,
};
use krishiv_platform_store::records::denials::HIDDEN_REASON;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    ComputeId, McpClientId, PersonId, PlatformId, ServicePrincipalId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// Whether the caller administers the workspace.
struct Admin(bool);

impl HoldsCheck for Admin {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let holds = self.0 && (verb, resource_kind) == ("manage", "workspace");
        Box::pin(async move { Ok(holds) })
    }
}

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    /// The admin, a member, and the member's agent.
    ann: Uuid,
    bob: Uuid,
    bot: Uuid,
}

fn person(id: Uuid) -> String {
    PersonId::from_uuid(id).to_string()
}

fn service(id: Uuid) -> String {
    ServicePrincipalId::from_uuid(id).to_string()
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let w = Self {
            db: TestDb::new().await?,
            org: Uuid::new_v4(),
            ws: Uuid::new_v4(),
            ann: Uuid::new_v4(),
            bob: Uuid::new_v4(),
            bot: Uuid::new_v4(),
        };
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(w.org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'w', 'local')",
        )
        .bind(w.org)
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
        for (id, kind, name) in [
            (w.ann, "person", "Ann"),
            (w.bob, "person", "Bob"),
            (w.bot, "agent", "Bot"),
        ] {
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 VALUES ($1, $2, $3, $4, lower($4), $5, $5)",
            )
            .bind(w.org)
            .bind(id)
            .bind(kind)
            .bind(name)
            .bind((kind == "person").then(|| format!("{id}@example.test")))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(w)
    }

    /// Writes a record of `action` by `who` (through their agent when `agent`), and gives its id.
    async fn wrote(
        &self,
        table: RecordTable,
        who: Uuid,
        agent: bool,
        action: &str,
        outcome: Outcome<'_>,
    ) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let (principal, actor) = (person(who), service(self.bot));
        let mut record = AuditRecord::new(Uuid::new_v4(), table, action, outcome);
        record.principal = Some(Party {
            id: &principal,
            name: None,
            kind: PrincipalKind::Person,
        });
        record.actor = agent.then_some(Party {
            id: &actor,
            name: None,
            kind: ActorKind::Agent,
        });
        record.client_ip = Some("192.0.2.7".parse()?);
        record.user_agent = Some("curl/8");
        record.object = Some(Object {
            kind: "workspace",
            id: Some("ws_one"),
            name: Some("sales"),
        });
        record.changes = &[
            Change {
                field: "name",
                before: Some("a"),
                after: Some("b"),
                secret: false,
            },
            Change {
                field: "key",
                before: Some("old"),
                after: Some("new"),
                secret: true,
            },
        ];
        write_record(&mut tx, &record).await?;
        tx.commit().await?;
        Ok(record.id)
    }

    fn app(&self, who: Uuid, admin: bool) -> Result<Router, Box<dyn Error>> {
        self.app_of(self.org, who, admin)
    }

    /// The routes for a caller of `org`.
    fn app_of(&self, org: Uuid, who: Uuid, admin: bool) -> Result<Router, Box<dyn Error>> {
        let mut entries = audit_entries();
        entries.extend(install_audit_entries());
        let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(Caller {
                org_id: org,
                principal_id: who,
            }));
        let trail = AuditTrail::new(self.db.store.clone(), Arc::new(Admin(admin)));
        let router = mount_install_audit(mount_audit(router, &trail)?, &trail)?;
        Ok(router.finish((), FrameConfig::default())?)
    }

    fn home(&self) -> String {
        format!("/api/v1/w/{}/audit", WorkspaceId::from_uuid(self.ws))
    }

    /// The filters of the `audit.search` records in the workspace's trail or the organization's, oldest first.
    async fn searches(&self, table: &'static str) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let found: Vec<(Option<Value>,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT details FROM {table} WHERE action = 'audit.search' AND outcome = 'allowed' ORDER BY at"
        )))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found
            .into_iter()
            .map(|(d,)| d.unwrap_or(Value::Null))
            .collect())
    }
}

async fn get(app: &Router, uri: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder().uri(uri).body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

fn actions(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .map(|items| items.iter().filter_map(|i| i["action"].as_str()).collect())
        .unwrap_or_default()
}

const DENIED: Outcome<'static> = Outcome::Denied {
    chain: Some(r#"{"steps":["no grant"]}"#),
    reason_class: Some("permission_denied"),
};

#[tokio::test]
async fn an_admin_sees_every_record_and_each_page_of_it_leaves_one() -> TestResult {
    let w = World::new().await?;
    let ws = RecordTable::Workspace;
    w.wrote(ws, w.ann, false, "workspace.rename", Outcome::Allowed)
        .await?;
    w.wrote(ws, w.bob, false, "compute.create", DENIED).await?;
    w.wrote(ws, w.bob, true, "compute.delete", Outcome::Allowed)
        .await?;
    let app = w.app(w.ann, true)?;

    let (status, first) = get(&app, &format!("{}?page_size=2", w.home())).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(actions(&first), ["compute.delete", "compute.create"]);
    let token = first["next_page_token"].as_str().ok_or("no next page")?;
    // The record of the first page is newer than the page's end, so no later page holds it.
    let (_, second) = get(
        &app,
        &format!("{}?page_size=2&page_token={token}", w.home()),
    )
    .await?;
    assert_eq!(actions(&second), ["workspace.rename"]);
    assert_eq!(second["next_page_token"], Value::Null);
    let searches = w.searches("audit_records").await?;
    assert_eq!(searches.len(), 2);
    assert_eq!(
        searches[0]["from"], searches[1]["from"],
        "one range for all pages"
    );

    let deleted = &first["items"][0];
    assert_eq!(deleted["principal"]["name"], "Bob");
    assert_eq!(
        deleted["actor"],
        json!({"id": service(w.bot), "name": "Bot", "kind": "agent"})
    );
    assert_eq!(
        deleted["changes"],
        json!([{"field": "name", "from": "a", "to": "b"},
               {"field": "key", "from": "<changed>", "to": "<changed>"}])
    );
    assert_eq!(
        deleted["object"],
        json!({"kind": "workspace", "id": "ws_one", "name": "sales"})
    );
    let refused = &first["items"][1];
    assert_eq!(refused["outcome"], "denied");
    assert_eq!(refused["chain"], json!({"steps": ["no grant"]}));
    assert_eq!(refused["client_ip"], "192.0.2.7");
    Ok(())
}

/// A record keeps the ids of a compute and of a connected program; the answer gives their names beside them, for a
/// deleted compute and for the bare UUID of the engine's records too.
#[tokio::test]
async fn a_record_names_its_compute_and_its_program() -> TestResult {
    let w = World::new().await?;
    let (compute, program, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, desired_state, start_refusal, deleted_at) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 'stopped', 'deleted', now())",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(compute)
    .bind(w.ann)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "INSERT INTO oauth_clients (org_id, id, name, redirect_uris) \
         VALUES ($1, $2, 'Desk helper', ARRAY['http://127.0.0.1/cb'])",
    )
    .bind(w.org)
    .bind(program)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let actor = McpClientId::from_uuid(program).to_string();
    let typed = ComputeId::from_uuid(compute).to_string();
    let (bare, unknown) = (compute.to_string(), ComputeId::from_uuid(gone).to_string());
    for (action, id) in [
        ("compute.stop", &typed),
        ("mcp.query", &bare),
        ("compute.run", &unknown),
    ] {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            action,
            Outcome::Allowed,
        );
        record.actor = Some(Party {
            id: &actor,
            name: None,
            kind: ActorKind::Agent,
        });
        record.object = Some(Object {
            kind: "compute",
            id: Some(id),
            name: None,
        });
        record.compute_id = Some(id);
        write_record(&mut tx, &record).await?;
        tx.commit().await?;
    }

    let (status, body) = get(&w.app(w.ann, true)?, &w.home()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let of = |action: &str| {
        body["items"]
            .as_array()
            .and_then(|items| items.iter().find(|i| i["action"] == action))
            .cloned()
            .unwrap_or_default()
    };
    for (action, id, name) in [
        ("compute.stop", &typed, json!("etl")),
        ("mcp.query", &bare, json!("etl")),
        ("compute.run", &unknown, Value::Null),
    ] {
        let r = of(action);
        assert_eq!(r["compute_id"], json!(id), "{action}");
        assert_eq!(r["compute_name"], name, "{action}");
        assert_eq!(r["object"]["id"], json!(id), "{action}");
        assert_eq!(r["object"]["name"], name, "{action}");
        assert_eq!(r["actor"]["id"], json!(actor), "{action}");
        assert_eq!(r["actor"]["name"], "Desk helper", "{action}");
    }

    // One record by its id has them too.
    let one = of("compute.stop")["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let (status, body) = get(&w.app(w.ann, true)?, &format!("{}/{one}", w.home())).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["compute_name"], "etl");

    // A member who was refused the compute reads its id in their own record, and not its name.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let bob = person(w.bob);
    let mut record = AuditRecord::new(Uuid::new_v4(), RecordTable::Workspace, "mcp.query", DENIED);
    record.principal = Some(Party {
        id: &bob,
        name: None,
        kind: PrincipalKind::Person,
    });
    record.object = Some(Object {
        kind: "compute",
        id: Some(&typed),
        name: None,
    });
    record.compute_id = Some(&typed);
    write_record(&mut tx, &record).await?;
    tx.commit().await?;
    for (who, admin, name) in [(w.bob, false, Value::Null), (w.ann, true, json!("etl"))] {
        let app = w.app(who, admin)?;
        let (status, list) = get(&app, &format!("{}?principal={bob}", w.home())).await?;
        assert_eq!(status, StatusCode::OK, "{list}");
        let id = list["items"][0]["id"].as_str().ok_or("no record")?;
        let (status, one) = get(&app, &format!("{}/{id}", w.home())).await?;
        assert_eq!(status, StatusCode::OK, "{one}");
        for r in [&list["items"][0], &one] {
            assert_eq!(r["principal"]["name"], "Bob", "{r}");
            assert_eq!(r["compute_id"], json!(typed), "{r}");
            assert_eq!(r["object"]["id"], json!(typed), "{r}");
            assert_eq!(r["compute_name"], name, "{r}");
            assert_eq!(r["object"]["name"], name, "{r}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_member_sees_their_own_records_without_the_chain() -> TestResult {
    let w = World::new().await?;
    let ws = RecordTable::Workspace;
    let anns = w
        .wrote(ws, w.ann, false, "workspace.rename", Outcome::Allowed)
        .await?;
    w.wrote(ws, w.bob, false, "compute.create", DENIED).await?;
    w.wrote(ws, w.bob, true, "compute.delete", Outcome::Allowed)
        .await?;

    let bob = w.app(w.bob, false)?;
    let (status, mine) = get(&bob, &w.home()).await?;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(actions(&mine), ["compute.delete", "compute.create"]);
    assert_eq!(mine["items"][1]["chain"], Value::Null);
    assert_eq!(mine["items"][1]["reason_class"], "permission_denied");
    // Where the agent acted for Bob, the address is the agent's, and Bob sees it.
    assert_eq!(mine["items"][0]["client_ip"], "192.0.2.7");

    // The agent sees what it did, but not the address, which is shown to the record's principal.
    let bot = w.app(w.bot, false)?;
    let (_, its) = get(&bot, &w.home()).await?;
    assert_eq!(actions(&its), ["compute.delete"]);
    assert_eq!(its["items"][0]["client_ip"], Value::Null);
    assert_eq!(its["items"][0]["user_agent"], Value::Null);

    let (status, _) = get(&bob, &format!("{}?principal={}", w.home(), person(w.bob))).await?;
    assert_eq!(status, StatusCode::OK);
    let (status, refused) = get(&bob, &format!("{}?principal={}", w.home(), person(w.ann))).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");

    let id = mine["items"][0]["id"].as_str().ok_or("no id")?;
    let (status, one) = get(&bob, &format!("{}/{id}", w.home())).await?;
    assert_eq!((status, &one), (StatusCode::OK, &mine["items"][0]));
    // Ann's record is there, and Bob gets the answer of one that is not.
    let day = id.get(4..12).ok_or("no day")?;
    let (hidden, there) = get(&bob, &format!("{}/aud_{day}_{anns}", w.home())).await?;
    let (missing, not_there) =
        get(&bob, &format!("{}/aud_{day}_{}", w.home(), Uuid::new_v4())).await?;
    assert_eq!(
        (hidden, missing),
        (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND)
    );
    assert_eq!(there["error"]["message"], not_there["error"]["message"]);

    assert!(
        w.searches("audit_records").await?.is_empty(),
        "one's own records are read without one"
    );
    Ok(())
}

/// A refusal that was answered as a missing object is not in the member's own list, and by its id it answers like a
/// record that is not there; an admin reads it.
#[tokio::test]
async fn a_member_is_not_shown_their_refusals_of_hidden_objects() -> TestResult {
    let w = World::new().await?;
    let ws = RecordTable::Workspace;
    let hidden = Outcome::Denied {
        chain: None,
        reason_class: Some(HIDDEN_REASON),
    };
    w.wrote(ws, w.bob, false, "compute.create", DENIED).await?;
    let by_bob = w.wrote(ws, w.bob, false, "compute.delete", hidden).await?;
    let by_bot = w.wrote(ws, w.bob, true, "compute.stop", hidden).await?;

    let admin = w.app(w.ann, true)?;
    let (_, all) = get(&admin, &w.home()).await?;
    assert_eq!(
        actions(&all),
        ["compute.stop", "compute.delete", "compute.create"]
    );
    let id_of = |id: Uuid| {
        all["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["id"].as_str())
            .find(|text| text.ends_with(&id.to_string()))
            .ok_or("the admin's list has no such record")
    };
    let (by_bob, by_bot) = (id_of(by_bob)?, id_of(by_bot)?);

    let member = w.app(w.bob, false)?;
    for query in ["", "?outcome=denied", "?object_id=ws_one"] {
        let (status, own) = get(&member, &format!("{}{query}", w.home())).await?;
        assert_eq!(status, StatusCode::OK, "{own}");
        assert_eq!(actions(&own), ["compute.create"], "{query}");
    }
    let (_, none) = get(&member, &format!("{}?action=compute.delete", w.home())).await?;
    assert_eq!(actions(&none), [""; 0]);
    let agent = w.app(w.bot, false)?;
    let (_, none) = get(&agent, &w.home()).await?;
    assert_eq!(actions(&none), [""; 0]);

    for id in [by_bob, by_bot] {
        let uri = format!("{}/{id}", w.home());
        let (status, body) = get(&member, &uri).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"]["code"], "not_found");
        let (status, body) = get(&admin, &uri).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["reason_class"], HIDDEN_REASON);
    }
    Ok(())
}

#[tokio::test]
async fn an_admins_page_token_and_records_stay_hidden_from_a_member() -> TestResult {
    let w = World::new().await?;
    let ws = RecordTable::Workspace;
    w.wrote(ws, w.ann, false, "workspace.rename", Outcome::Allowed)
        .await?;
    w.wrote(ws, w.ann, false, "compute.stop", Outcome::Allowed)
        .await?;
    w.wrote(ws, w.bob, false, "compute.create", DENIED).await?;
    w.wrote(ws, w.ann, false, "compute.start", Outcome::Allowed)
        .await?;

    // Ann's first page ends after her newest record; the rest of the trail is behind its token.
    let (status, first) = get(&w.app(w.ann, true)?, &format!("{}?page_size=1", w.home())).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(actions(&first), ["compute.start"]);
    let token = first["next_page_token"].as_str().ok_or("no next page")?;
    assert_eq!(w.searches("audit_records").await?.len(), 1);

    // The token holds a place in the trail, not Ann's view: Bob reads on from it and sees only his own record.
    let bob = w.app(w.bob, false)?;
    let (status, rest) = get(
        &bob,
        &format!("{}?page_size=1&page_token={token}", w.home()),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{rest}");
    assert_eq!(actions(&rest), ["compute.create"]);
    assert_eq!(rest["items"][0]["chain"], Value::Null);

    // Ann's search left an `audit.search` record; Bob asking for that action gets none of it.
    let (status, theirs) = get(&bob, &format!("{}?action=audit.search", w.home())).await?;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    assert_eq!(theirs["items"], json!([]));
    assert_eq!(
        w.searches("audit_records").await?.len(),
        1,
        "a member's reads of their own records leave none"
    );
    Ok(())
}

#[tokio::test]
async fn the_scope_of_a_read_decides_whether_it_is_recorded() -> TestResult {
    let w = World::new().await?;
    let ws = RecordTable::Workspace;
    w.wrote(ws, w.ann, false, "workspace.rename", Outcome::Allowed)
        .await?;
    w.wrote(ws, w.bob, false, "compute.create", Outcome::Allowed)
        .await?;
    let app = w.app(w.ann, true)?;
    let (_, all) = get(&app, &w.home()).await?;
    assert_eq!(w.searches("audit_records").await?.len(), 1);
    let id = |n: usize| {
        all["items"][n]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or("no id")
    };

    // Her own, by a filter and by the id: none.
    let (_, own) = get(&app, &format!("{}?principal={}", w.home(), person(w.ann))).await?;
    assert_eq!(actions(&own).last(), Some(&"workspace.rename"));
    get(&app, &format!("{}/{}", w.home(), id(1)?)).await?;
    assert_eq!(w.searches("audit_records").await?.len(), 1);

    // Bob's record, and a search that finds nothing: one each. A bad request and a missing record: none.
    let (status, _) = get(&app, &format!("{}/{}", w.home(), id(0)?)).await?;
    assert_eq!(status, StatusCode::OK);
    let nothing = format!("{}?actor={}&outcome=failed", w.home(), service(w.bot));
    let (status, found) = get(&app, &nothing).await?;
    assert_eq!((status, actions(&found).len()), (StatusCode::OK, 0));
    for (path, expected) in [
        ("?action=nothing.here", StatusCode::BAD_REQUEST),
        (
            "?from=2026-01-01T00:00:00Z&to=2026-03-01T00:00:00Z",
            StatusCode::BAD_REQUEST,
        ),
        ("?page_token=x", StatusCode::BAD_REQUEST),
        ("/aud_20261212_x", StatusCode::NOT_FOUND),
    ] {
        let (status, body) = get(&app, &format!("{}{path}", w.home())).await?;
        assert_eq!(status, expected, "{path}: {body}");
    }
    let searches = w.searches("audit_records").await?;
    assert_eq!(searches.len(), 3);
    assert_eq!(searches[2]["outcome"], "failed");
    assert_eq!(searches[2]["actor"], service(w.bot));
    Ok(())
}

#[tokio::test]
async fn the_filters_narrow_a_search() -> TestResult {
    let w = World::new().await?;
    let ws = RecordTable::Workspace;
    w.wrote(ws, w.ann, false, "workspace.rename", Outcome::Allowed)
        .await?;
    w.wrote(ws, w.bob, false, "compute.create", DENIED).await?;
    w.wrote(ws, w.bob, true, "compute.delete", Outcome::Allowed)
        .await?;
    let app = w.app(w.ann, true)?;
    let bob = format!("principal={}", person(w.bob));
    let bot = format!("actor={}", service(w.bot));
    for (filter, expected) in [
        (bob.as_str(), &["compute.delete", "compute.create"][..]),
        (&bot, &["compute.delete"]),
        ("action=compute.", &["compute.delete", "compute.create"]),
        ("action=compute.create", &["compute.create"]),
        ("outcome=denied", &["compute.create"]),
        (
            "object_kind=workspace&object_id=ws_one",
            &["compute.delete", "compute.create", "workspace.rename"],
        ),
        ("object_id=ws_two", &[]),
        ("to=2026-12-01T00:00:00Z", &[]),
    ] {
        let (status, body) = get(&app, &format!("{}?{filter}", w.home())).await?;
        assert_eq!(status, StatusCode::OK, "{filter}: {body}");
        assert_eq!(actions(&body), expected, "{filter}");
    }
    Ok(())
}

#[tokio::test]
async fn the_organizations_trail_holds_its_own_records_only() -> TestResult {
    let w = World::new().await?;
    w.wrote(
        RecordTable::Workspace,
        w.bob,
        false,
        "compute.create",
        Outcome::Allowed,
    )
    .await?;
    w.wrote(
        RecordTable::Organization,
        w.bob,
        false,
        "organization.update",
        Outcome::Allowed,
    )
    .await?;
    let app = w.app(w.ann, false)?;
    let (status, body) = get(&app, "/api/v1/org/audit").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(actions(&body), ["organization.update"]);
    let id = body["items"][0]["id"].as_str().ok_or("no id")?;
    let (status, one) = get(&app, &format!("/api/v1/org/audit/{id}")).await?;
    assert_eq!((status, &one), (StatusCode::OK, &body["items"][0]));
    assert_eq!(w.searches("org_audit_records").await?.len(), 2);
    assert!(w.searches("audit_records").await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_installations_trail_is_read_by_page_and_recorded_in_the_organizations() -> TestResult {
    let w = World::new().await?;
    w.wrote(
        RecordTable::Organization,
        w.bob,
        false,
        "organization.update",
        Outcome::Allowed,
    )
    .await?;
    for action in ["install_authority.create", "session.sign_in"] {
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            action,
            Outcome::Allowed,
        );
        record.object = Some(Object {
            kind: "install_authority",
            id: Some("root"),
            name: None,
        });
        w.db.store.record_install_event(&record).await?;
    }
    let app = w.app(w.ann, false)?;
    let home = "/api/v1/org/system/audit";
    // Not before the installation has its organization.
    let (status, _) = get(&app, home).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut tx = w.db.store.cross_organization().await?;
    init_identity(&mut tx, w.org, None, None).await?;
    tx.commit().await?;
    let (status, first) = get(&app, &format!("{home}?page_size=1")).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(actions(&first), ["session.sign_in"]);
    let token = first["next_page_token"].as_str().ok_or("no next page")?;
    let (_, second) = get(&app, &format!("{home}?page_size=1&page_token={token}")).await?;
    assert_eq!(actions(&second), ["install_authority.create"]);
    assert_eq!(second["next_page_token"], Value::Null);

    let (_, narrowed) = get(&app, &format!("{home}?action=install_authority.create")).await?;
    assert_eq!(actions(&narrowed), ["install_authority.create"]);

    // Three pages read: three records, in the organization's trail and with the installation as their object.
    let (_, org) = get(&app, "/api/v1/org/audit?action=audit.search").await?;
    assert_eq!(actions(&org), ["audit.search"; 3], "{org}");
    assert_eq!(org["items"][0]["object"]["kind"], "installation", "{org}");
    assert_eq!(org["items"][0]["principal"]["name"], "Ann", "{org}");

    let id = first["items"][0]["id"].as_str().ok_or("no id")?;
    let (status, one) = get(&app, &format!("{home}/{id}")).await?;
    assert_eq!((status, &one), (StatusCode::OK, &first["items"][0]));
    // The two trails do not answer for each other.
    let (status, _) = get(&app, &format!("/api/v1/org/audit/{id}")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let org_id = org["items"][0]["id"].as_str().ok_or("no id")?;
    let (status, _) = get(&app, &format!("{home}/{org_id}")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A search for one's own events is recorded as well.
    let me = person(w.ann);
    let (status, mine) = get(&app, &format!("{home}?principal={me}")).await?;
    assert_eq!((status, actions(&mine)), (StatusCode::OK, vec![]));
    let (_, org) = get(&app, "/api/v1/org/audit?action=audit.search").await?;
    assert_eq!(org["items"][0]["object"]["kind"], "installation", "{org}");
    assert_eq!(org["items"][0]["details"]["principal"], json!(me), "{org}");

    // Another organization's admins read neither the list nor a record.
    let other = w.app_of(Uuid::new_v4(), w.ann, true)?;
    for uri in [home.to_owned(), format!("{home}/{id}")] {
        let (status, body) = get(&other, &uri).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    Ok(())
}

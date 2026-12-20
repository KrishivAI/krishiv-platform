// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The feature flag routes (FA-1) as `platformd` serves them: who may call them, one `ETag` for a flag and its
//! rules, what a workspace reads, and what each change leaves in the audit log.

use std::error::Error;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::flags::{Flag, FlagKind};
use krishiv_platform_types::{OrgId, PlatformId, WorkspaceId};
use platformd::flag_routes::{Flags, entries, mount};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

static REGISTRY: &[Flag] = &[
    Flag {
        key: "console.editor",
        description: "The new editor.",
        kind: FlagKind::Bool { default: false },
        client_visible: true,
    },
    Flag {
        key: "server.batch",
        description: "Batched writes.",
        kind: FlagKind::Bool { default: false },
        client_visible: false,
    },
];

/// An organization with an admin who is in one workspace, and a member of that workspace.
struct World {
    db: Arc<TestDb>,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    member: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = Arc::new(TestDb::new().await?);
    organization(db, "a").await
}

/// An organization of `db` with its own admin, workspace and member.
async fn organization(db: Arc<TestDb>, name: &'static str) -> Result<World, Box<dyn Error>> {
    let [org, ws, admin, member] = std::array::from_fn(|_| Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $3, $3, $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    for (id, name) in [(admin, "admin"), (member, "member")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
         VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(org)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(member)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'viewer', $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(member)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        admin,
        member,
    })
}

/// The status, the `ETag` and the body (`Null` when empty).
struct Answered {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(RoleCheck::new(self.db.store.clone())))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }));
        let flags = Flags::new(self.db.store.clone(), REGISTRY);
        Ok(mount(router)?.finish(flags, FrameConfig::default())?)
    }

    async fn call(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answered, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/{path}"));
        if let Some(tag) = if_match {
            request = request.header("if-match", tag);
        }
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answered { status, etag, body })
    }

    async fn admin(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Answered, Box<dyn Error>> {
        self.call(self.admin, method, path, None, body).await
    }

    async fn values(&self) -> Result<Value, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let answered = self
            .call(self.member, "GET", &format!("w/{ws}/flags"), None, None)
            .await?;
        assert_eq!(answered.status, StatusCode::OK, "{}", answered.body);
        Ok(answered.body)
    }

    /// The records of flag actions, oldest first: `(action, outcome)`.
    async fn records(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        Ok(sqlx::query_as(
            "SELECT action, outcome FROM org_audit_records WHERE action LIKE 'flag%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?)
    }
}

#[tokio::test]
async fn a_change_and_a_rule_share_the_flags_etag_and_the_workspace_reads_the_value() -> TestResult
{
    let w = world().await?;
    assert_eq!(
        w.values().await?,
        json!({"flags": {"console.editor": false}})
    );
    let listed = w.admin("GET", "org/flags", None).await?;
    assert_eq!(listed.body["items"][0]["key"], "console.editor");
    assert_eq!(listed.body["items"][1]["version"], 0);

    let flag = "org/flags/console.editor";
    let changed = w
        .admin("PATCH", flag, Some(json!({"default": true})))
        .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.etag.as_deref(), Some("\"1\""));
    assert_eq!(w.values().await?["flags"]["console.editor"], true);

    let ws = WorkspaceId::from_uuid(w.ws);
    let rule = format!("{flag}/rules/workspace/{ws}");
    let off = Some(json!({"value": false}));
    let stale = w
        .call(w.admin, "PUT", &rule, Some("\"0\""), off.clone())
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let set = w
        .call(w.admin, "PUT", &rule, Some("\"1\""), off.clone())
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.etag.as_deref(), Some("\"2\""));
    assert_eq!(set.body["rules"][0]["scope_id"], ws.to_string());
    assert_eq!(w.values().await?["flags"]["console.editor"], false);
    // The same again changes nothing.
    let again = w.admin("PUT", &rule, off).await?;
    assert_eq!(again.etag.as_deref(), Some("\"2\""));

    let removed = w
        .call(w.admin, "DELETE", &rule, Some("\"2\""), None)
        .await?;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(w.values().await?["flags"]["console.editor"], true);

    // `null` takes the organization's default back.
    let cleared = w
        .admin("PATCH", flag, Some(json!({"default": null})))
        .await?;
    assert_eq!(cleared.body["default"], Value::Null);
    assert_eq!(w.values().await?["flags"]["console.editor"], false);

    let records = w.records().await?;
    let done = |action: &str| {
        records
            .iter()
            .filter(|(a, o)| a == action && o == "allowed")
            .count()
    };
    assert_eq!(done("flag.update"), 2, "{records:?}");
    assert_eq!(done("flag_rule.set"), 1, "{records:?}");
    assert_eq!(done("flag_rule.delete"), 1, "{records:?}");
    Ok(())
}

#[tokio::test]
async fn what_is_refused_changes_nothing() -> TestResult {
    let w = world().await?;
    let flag = "org/flags/console.editor";
    let by_member = w
        .call(
            w.member,
            "PATCH",
            flag,
            None,
            Some(json!({"default": true})),
        )
        .await?;
    assert_eq!(
        by_member.status,
        StatusCode::FORBIDDEN,
        "{}",
        by_member.body
    );

    let org = OrgId::from_uuid(w.org);
    let other = OrgId::from_uuid(Uuid::new_v4());
    let elsewhere = WorkspaceId::from_uuid(Uuid::new_v4());
    for (method, path, body, status) in [
        ("GET", "org/flags/no.such".to_owned(), None, 404),
        (
            "PATCH",
            "org/flags/no.such".to_owned(),
            Some(json!({})),
            404,
        ),
        (
            "PATCH",
            flag.to_owned(),
            Some(json!({"default": "on"})),
            400,
        ),
        ("PATCH", flag.to_owned(), Some(json!({"state": "off"})), 400),
        ("DELETE", flag.to_owned(), None, 409),
        (
            "PUT",
            format!("{flag}/rules/org/{other}"),
            Some(json!({"value": true})),
            404,
        ),
        (
            "PUT",
            format!("{flag}/rules/workspace/{elsewhere}"),
            Some(json!({"value": true})),
            404,
        ),
        ("DELETE", format!("{flag}/rules/org/{org}"), None, 404),
        (
            "PUT",
            format!("{flag}/rules/org/{org}"),
            Some(json!({"value": true, "expires_at": "2000-01-01T00:00:00Z"})),
            400,
        ),
    ] {
        let answered = w.admin(method, &path, body).await?;
        assert_eq!(
            answered.status.as_u16(),
            status,
            "{method} {path}: {}",
            answered.body
        );
    }
    let read = w.admin("GET", flag, None).await?;
    assert_eq!(read.etag.as_deref(), Some("\"0\""));
    Ok(())
}

#[tokio::test]
async fn only_a_flag_the_code_no_longer_declares_is_removed() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO flags (org_id, key, owner_id) VALUES ($1, 'old.flag', $2)")
        .bind(w.org)
        .bind(w.admin)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let flag = "org/flags/console.editor";
    w.admin("PATCH", flag, Some(json!({"state": "archived"})))
        .await?;
    let declared = w.admin("DELETE", flag, None).await?;
    assert_eq!(declared.status, StatusCode::CONFLICT, "{}", declared.body);

    let read = w.admin("GET", "org/flags/old.flag", None).await?;
    assert_eq!(read.body["declared"], false);
    let removed = w.admin("DELETE", "org/flags/old.flag", None).await?;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let gone = w.admin("GET", "org/flags/old.flag", None).await?;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn one_organization_sees_and_changes_nothing_of_the_other() -> TestResult {
    let a = world().await?;
    let b = organization(Arc::clone(&a.db), "b").await?;
    let flag = "org/flags/console.editor";
    b.admin(
        "PATCH",
        flag,
        Some(json!({"default": true, "description": "B's."})),
    )
    .await?;
    let theirs = WorkspaceId::from_uuid(b.ws);
    let rule = format!("{flag}/rules/workspace/{theirs}");
    let set = b.admin("PUT", &rule, Some(json!({"value": true}))).await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);

    let read = a.admin("GET", flag, None).await?;
    assert_eq!(read.body["version"], 0);
    assert_eq!(read.body["rules"], json!([]));
    assert_eq!(read.body["default"], Value::Null);
    let listed = a.admin("GET", "org/flags", None).await?;
    assert_eq!(listed.body["items"][0], read.body);
    assert_eq!(a.values().await?["flags"]["console.editor"], false);

    // B's workspace, to A's admin and member.
    for who in [a.admin, a.member] {
        let values = a
            .call(who, "GET", &format!("w/{theirs}/flags"), None, None)
            .await?;
        assert_eq!(values.status, StatusCode::NOT_FOUND, "{}", values.body);
    }
    let body = Some(json!({"value": false}));
    assert_eq!(
        a.admin("PUT", &rule, body).await?.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        a.admin("DELETE", &rule, None).await?.status,
        StatusCode::NOT_FOUND
    );
    // A principal that is nobody in the organization.
    let ws = WorkspaceId::from_uuid(a.ws);
    let outside = a
        .call(Uuid::new_v4(), "GET", &format!("w/{ws}/flags"), None, None)
        .await?;
    assert_ne!(outside.status, StatusCode::OK, "{}", outside.body);
    Ok(())
}

#[tokio::test]
async fn refused_words_stay_out_of_the_record_and_a_finer_time_is_the_same_rule() -> TestResult {
    let w = world().await?;
    let flag = "org/flags/console.editor";
    let nul = w
        .admin("PATCH", flag, Some(json!({"description": "a\u{0}b"})))
        .await?;
    assert_eq!(nul.status, StatusCode::BAD_REQUEST, "{}", nul.body);
    let long = "x".repeat(2000);
    let body = json!({"state": long, "default": long});
    let refused = w.admin("PATCH", flag, Some(body)).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    let mut tx = w.db.store.organization(w.org).await?;
    let longest: i32 = sqlx::query_scalar(
        "SELECT coalesce(max(length(changes::text)), 0) FROM org_audit_records WHERE action = 'flag.update'",
    )
    .fetch_one(&mut *tx)
    .await?;
    drop(tx);
    assert!(longest < 1000, "{longest}");

    let org = OrgId::from_uuid(w.org);
    let rule = format!("{flag}/rules/org/{org}");
    let body = json!({"value": true, "expires_at": "2999-01-01T00:00:00.123456789Z"});
    let first = w.admin("PUT", &rule, Some(body.clone())).await?;
    let again = w.admin("PUT", &rule, Some(body)).await?;
    assert_eq!(first.etag, again.etag);
    assert_eq!(again.etag.as_deref(), Some("\"1\""));
    Ok(())
}

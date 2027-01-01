// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace lifecycle through the frame on a real Postgres (`tenancy.md` section 9: names, delete and
//! restore, visibility). The caller is inserted as the authentication layer would insert it.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::catalog_names::CatalogNames;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::workspace_names::WorkspaceNames;
use krishiv_platform_identity::tenancy::{
    ORG, ORG_QUOTAS, ORG_QUOTAS_PUT, ORG_UPDATE, SETTING, SETTING_PUT, WORKSPACE, WORKSPACE_CREATE,
    WORKSPACE_DELETE, WORKSPACE_QUOTA_PUT, WORKSPACE_QUOTAS, WORKSPACE_RESTORE, WORKSPACE_RETRY,
    WORKSPACE_UPDATE, WORKSPACES,
};
use krishiv_platform_sandbox_backend::{AllowedHost, Isolation};
use krishiv_platform_tenancy::sandbox_settings::{SandboxSettings, sandbox_settings};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{PersonId, PlatformId, TeamId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

/// Lets every caller through the router's gate: these tests are of the handlers' own checks (organization admin,
/// membership), which every tenancy handler makes whatever the gate decided.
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

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    org: Uuid,
    admin: Caller,
    /// Mounted as the open build mounts it: one workspace per install.
    single: bool,
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let org = Uuid::new_v4();
    let admin = Caller {
        org_id: org,
        principal_id: Uuid::new_v4(),
    };
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
    )
    .bind(org)
    .bind(admin.principal_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(org)
    .bind(admin.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        org,
        admin,
        single: false,
    })
}

impl Fixture {
    /// A person of the organization who is not an admin.
    async fn member(&self) -> Result<Caller, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $4, $4)",
        )
        .bind(self.org)
        .bind(id)
        .bind(id.to_string())
        .bind(format!("{id}@x"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Caller {
            org_id: self.org,
            principal_id: id,
        })
    }

    async fn join(&self, who: Caller, workspace: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, workspace).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(self.org)
        .bind(workspace)
        .bind(who.principal_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Gives `who` the workspace's `admin` role (the runner writes it for the creator).
    async fn bind_admin(&self, who: Caller, workspace: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, workspace).await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $3)",
        )
        .bind(self.org)
        .bind(workspace)
        .bind(who.principal_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Moves a `creating` workspace to `active`, as the operation's runner will (that runner and its role are
    /// TN1-1's next part; here the migration owner writes it).
    async fn activate(&self, workspace: Uuid) -> TestResult {
        let mut conn = self.db.connect_admin().await?;
        sqlx::query("UPDATE workspaces SET state = 'active', version = version + 1 WHERE id = $1")
            .bind(workspace)
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    async fn count(&self, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        Ok(sqlx::query_scalar(sql).fetch_one(&mut *tx).await?)
    }

    fn app(&self, caller: Caller) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(vec![
            &ORG,
            &ORG_UPDATE,
            &ORG_QUOTAS,
            &ORG_QUOTAS_PUT,
            &WORKSPACES,
            &WORKSPACE_CREATE,
            &WORKSPACE,
            &WORKSPACE_UPDATE,
            &WORKSPACE_DELETE,
            &WORKSPACE_RESTORE,
            &WORKSPACE_RETRY,
            &SETTING,
            &SETTING_PUT,
            &WORKSPACE_QUOTAS,
            &WORKSPACE_QUOTA_PUT,
        ])
        .map_err(|p| format!("{p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .idempotency(Idempotency::new(self.db.store.clone(), clock))
            .authenticate(Extension(caller));
        let names: Arc<dyn CatalogNames> = Arc::new(WorkspaceNames);
        let router = (if self.single {
            krishiv_platform_tenancy::mount_single
        } else {
            krishiv_platform_tenancy::mount
        })(router, &names)
        .and_then(|r| r.finish(self.db.store.clone(), FrameConfig::default()))
        .map_err(|e| format!("{e:?}"))?;
        Ok(router)
    }

    async fn call(
        &self,
        caller: Caller,
        method: &str,
        path: &str,
        body: Option<Value>,
        if_match: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer test");
        if let Some(tag) = if_match {
            request = request.header(header::IF_MATCH, tag);
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        let response = self.app(caller)?.oneshot(request).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer { status, etag, body })
    }

    /// Creates `name` as the admin and answers the new workspace's id.
    async fn create(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let answer = self
            .call(
                self.admin,
                "POST",
                "/api/v1/org/workspaces",
                Some(json!({ "name": name })),
                None,
            )
            .await?;
        assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
        let target = answer.body["target"]["id"].as_str().ok_or("no target")?;
        Ok(target.parse::<WorkspaceId>()?.as_uuid())
    }

    async fn create_active(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = self.create(name).await?;
        self.activate(id).await?;
        Ok(id)
    }
}

fn path(id: Uuid) -> String {
    format!("/api/v1/org/workspaces/{}", WorkspaceId::from_uuid(id))
}

/// The names of a list page's items; a page without an `items` array, or an item without a string `name`, fails
/// the test (an error body is not an empty page).
fn names(page: &Value) -> Result<Vec<String>, String> {
    let items = page["items"]
        .as_array()
        .ok_or_else(|| format!("not a page: {page}"))?;
    items
        .iter()
        .map(|w| {
            w["name"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("an item without a name: {page}"))
        })
        .collect()
}

#[tokio::test]
async fn create_is_an_operation_with_a_creating_row_a_label_and_an_event() -> TestResult {
    let f = fixture().await?;
    let answer = f
        .call(
            f.admin,
            "POST",
            "/api/v1/org/workspaces",
            Some(json!({ "name": "Sales" })),
            None,
        )
        .await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert_eq!(answer.body["kind"], "workspace.create");
    assert_eq!(answer.body["state"], "pending");
    let id = answer.body["target"]["id"].as_str().ok_or("no target")?;
    let got = f
        .call(
            f.admin,
            "GET",
            &format!("/api/v1/org/workspaces/{id}"),
            None,
            None,
        )
        .await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body["state"], "creating");
    assert_eq!(got.body["name"], "Sales");
    let label = got.body["endpoint_label"].as_str().ok_or("no label")?;
    assert_eq!(label.len(), 26);
    assert!(label.starts_with(|c: char| c.is_ascii_lowercase()));
    assert!(
        !label.contains(&id[3..]),
        "the label is not derived from the id"
    );
    assert_eq!(got.etag.as_deref(), Some("\"1\""));
    assert_eq!(
        f.count("SELECT count(*) FROM outbox WHERE type = 'workspace.created'")
            .await?,
        1
    );
    // The name finds it too, in any case.
    let by_name = f
        .call(f.admin, "GET", "/api/v1/org/workspaces/sALES", None, None)
        .await?;
    assert_eq!(by_name.body["id"], id);
    // A `creating` workspace takes no change.
    let renamed = f
        .call(
            f.admin,
            "PATCH",
            &format!("/api/v1/org/workspaces/{id}"),
            Some(json!({ "name": "x" })),
            Some("\"1\""),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::CONFLICT);
    assert_eq!(renamed.body["error"]["code"], "not_ready");
    Ok(())
}

#[tokio::test]
async fn a_reserved_or_bad_name_leaves_no_row_and_no_operation() -> TestResult {
    let f = fixture().await?;
    for name in ["Workspace", "me", "System", "default"] {
        let answer = f
            .call(
                f.admin,
                "POST",
                "/api/v1/org/workspaces",
                Some(json!({ "name": name })),
                None,
            )
            .await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(
            answer.body["error"]["class"], "KRISHIV_NAME_RESERVED",
            "{name}"
        );
    }
    let id_form = format!("ws_{}", "0".repeat(26));
    for name in ["9lives", "a b", id_form.as_str()] {
        let answer = f
            .call(
                f.admin,
                "POST",
                "/api/v1/org/workspaces",
                Some(json!({ "name": name })),
                None,
            )
            .await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(answer.body["error"]["code"], "invalid_request", "{name}");
    }
    assert_eq!(f.count("SELECT count(*) FROM workspaces").await?, 0);
    assert_eq!(f.count("SELECT count(*) FROM org_operations").await?, 0);
    Ok(())
}

#[tokio::test]
async fn names_are_unique_by_key_among_live_workspaces() -> TestResult {
    let f = fixture().await?;
    let first = f.create_active("Sales").await?;
    let again = f
        .call(
            f.admin,
            "POST",
            "/api/v1/org/workspaces",
            Some(json!({ "name": "SALES" })),
            None,
        )
        .await?;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.body["error"]["code"], "conflict");
    // A rename onto another's name is refused; onto its own name in another case it is taken.
    let other = f.create_active("ops").await?;
    let onto = f
        .call(
            f.admin,
            "PATCH",
            &path(other),
            Some(json!({ "name": "sales" })),
            Some("\"2\""),
        )
        .await?;
    assert_eq!(onto.status, StatusCode::CONFLICT);
    let own = f
        .call(
            f.admin,
            "PATCH",
            &path(first),
            Some(json!({ "name": "SALES" })),
            Some("\"2\""),
        )
        .await?;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.body["name"], "SALES");
    assert_eq!(own.etag.as_deref(), Some("\"3\""));
    // A stale version is `412`, a reserved name `400` with the class.
    let stale = f
        .call(
            f.admin,
            "PATCH",
            &path(first),
            Some(json!({ "name": "q" })),
            Some("\"2\""),
        )
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let reserved = f
        .call(
            f.admin,
            "PATCH",
            &path(first),
            Some(json!({ "name": "Admin" })),
            Some("\"3\""),
        )
        .await?;
    assert_eq!(reserved.body["error"]["class"], "KRISHIV_NAME_RESERVED");
    Ok(())
}

#[tokio::test]
async fn delete_frees_the_name_and_restore_needs_a_new_one_when_it_was_taken() -> TestResult {
    let f = fixture().await?;
    let member = f.member().await?;
    let old = f.create_active("sales").await?;
    f.join(member, old).await?;
    let deleted = f
        .call(f.admin, "DELETE", &path(old), None, Some("\"2\""))
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    // Absent at once for the member; the admin sees it by id and in `state=deleting` only.
    assert_eq!(
        f.call(member, "GET", &path(old), None, None).await?.status,
        StatusCode::NOT_FOUND
    );
    let listed = f
        .call(f.admin, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert!(names(&listed.body)?.is_empty(), "{}", listed.body);
    let deleting = f
        .call(
            f.admin,
            "GET",
            "/api/v1/org/workspaces?state=deleting",
            None,
            None,
        )
        .await?;
    assert_eq!(names(&deleting.body)?, ["sales"]);
    let by_id = f.call(f.admin, "GET", &path(old), None, None).await?;
    assert_eq!(by_id.body["state"], "deleted");
    assert!(by_id.body["purge_at"].is_string());
    let member_deleting = f
        .call(
            member,
            "GET",
            "/api/v1/org/workspaces?state=deleting",
            None,
            None,
        )
        .await?;
    assert_eq!(
        member_deleting.status,
        StatusCode::OK,
        "{}",
        member_deleting.body
    );
    assert!(names(&member_deleting.body)?.is_empty());
    // The name is free at once.
    let new = f.create_active("Sales").await?;
    let restore = format!("{}:restore", path(old));
    let refused = f.call(f.admin, "POST", &restore, None, None).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    let reserved = f
        .call(
            f.admin,
            "POST",
            &restore,
            Some(json!({ "name": "users" })),
            None,
        )
        .await?;
    assert_eq!(reserved.body["error"]["class"], "KRISHIV_NAME_RESERVED");
    let restored = f
        .call(
            f.admin,
            "POST",
            &restore,
            Some(json!({ "name": "sales-old" })),
            None,
        )
        .await?;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    assert_eq!(restored.body["state"], "active");
    assert_eq!(restored.body["name"], "sales-old");
    assert!(restored.body.get("deleted_at").is_none());
    let listed = f
        .call(f.admin, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(names(&listed.body)?, ["Sales", "sales-old"]);
    assert_ne!(new, old);
    // Restoring a live workspace is `404`: only a deleted one is restored.
    assert_eq!(
        f.call(f.admin, "POST", &restore, None, None).await?.status,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn a_member_sees_only_its_workspaces_and_others_are_404() -> TestResult {
    let f = fixture().await?;
    let member = f.member().await?;
    let mine = f.create_active("mine").await?;
    let theirs = f.create_active("theirs").await?;
    f.join(member, mine).await?;
    let listed = f
        .call(member, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(names(&listed.body)?, ["mine"]);
    assert_eq!(
        f.call(member, "GET", &path(mine), None, None).await?.status,
        StatusCode::OK
    );
    assert_eq!(
        f.call(member, "GET", &path(theirs), None, None)
            .await?
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.call(member, "GET", "/api/v1/org/workspaces/theirs", None, None)
            .await?
            .status,
        StatusCode::NOT_FOUND
    );
    let all = f
        .call(f.admin, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(names(&all.body)?, ["mine", "theirs"]);
    Ok(())
}

#[tokio::test]
async fn a_members_pages_read_past_the_workspaces_it_does_not_see() -> TestResult {
    let f = fixture().await?;
    let member = f.member().await?;
    let mut ids = Vec::new();
    for name in ["a", "b", "c", "d", "e", "f"] {
        ids.push(f.create_active(name).await?);
    }
    // Hidden, hidden, hidden, seen, hidden, seen: with a page of one, each statement reads two candidates.
    f.join(member, ids[3]).await?;
    f.join(member, ids[5]).await?;
    let first = f
        .call(
            member,
            "GET",
            "/api/v1/org/workspaces?page_size=1",
            None,
            None,
        )
        .await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(names(&first.body)?, ["d"]);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let second = f
        .call(
            member,
            "GET",
            &format!("/api/v1/org/workspaces?page_size=1&page_token={token}"),
            None,
            None,
        )
        .await?;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);
    assert_eq!(names(&second.body)?, ["f"]);
    assert!(second.body["next_page_token"].is_null(), "{}", second.body);
    Ok(())
}

#[tokio::test]
async fn the_list_pages_by_name_then_id() -> TestResult {
    let f = fixture().await?;
    for name in ["c", "a", "B", "d"] {
        f.create(name).await?;
    }
    let first = f
        .call(
            f.admin,
            "GET",
            "/api/v1/org/workspaces?page_size=3",
            None,
            None,
        )
        .await?;
    assert_eq!(names(&first.body)?, ["B", "a", "c"], "byte order");
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let second = f
        .call(
            f.admin,
            "GET",
            &format!("/api/v1/org/workspaces?page_size=3&page_token={token}"),
            None,
            None,
        )
        .await?;
    assert_eq!(names(&second.body)?, ["d"]);
    assert!(
        second
            .body
            .get("next_page_token")
            .is_none_or(Value::is_null)
    );
    Ok(())
}

#[tokio::test]
async fn retry_is_for_a_creating_workspace_only() -> TestResult {
    let f = fixture().await?;
    let creating = f.create("default-ish").await?;
    let active = f.create_active("live").await?;
    // While its create is open, a retry waits.
    let early = f
        .call(
            f.admin,
            "POST",
            &format!("{}:retry", path(creating)),
            None,
            None,
        )
        .await?;
    assert_eq!(early.status, StatusCode::CONFLICT, "{}", early.body);
    assert_eq!(early.body["error"]["code"], "not_ready");
    // The runner gave up on it (D 9: the row stays `creating`).
    let mut conn = f.db.connect_admin().await?;
    sqlx::query(
        "UPDATE org_operations SET state = 'failed', error = '{}', finished_at = now(), version = version + 1 \
         WHERE target_id = $1",
    )
    .bind(creating)
    .execute(&mut conn)
    .await?;
    let again = f
        .call(
            f.admin,
            "POST",
            &format!("{}:retry", path(creating)),
            None,
            None,
        )
        .await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    assert_eq!(again.body["kind"], "workspace.create");
    let refused = f
        .call(
            f.admin,
            "POST",
            &format!("{}:retry", path(active)),
            None,
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(f.count("SELECT count(*) FROM org_operations").await?, 3);
    Ok(())
}

fn setting(ws: Uuid, key: &str) -> String {
    format!("/api/v1/w/{}/settings/{key}", WorkspaceId::from_uuid(ws))
}

#[tokio::test]
async fn an_unset_setting_reads_as_its_default_at_version_0() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let read = f
        .call(f.admin, "GET", &setting(ws, "kernel_internet"), None, None)
        .await?;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["key"], "kernel_internet");
    assert_eq!(read.body["value"], true);
    assert_eq!(read.body["version"], 0);
    assert_eq!(read.etag.as_deref(), Some("\"0\""));
    let ws_read = f.call(f.admin, "GET", &path(ws), None, None).await?;
    assert_eq!(read.body["set_at"], ws_read.body["created_at"]);
    // By name too.
    let by_name = f
        .call(
            f.admin,
            "GET",
            "/api/v1/w/Sales/settings/owner_team.required",
            None,
            None,
        )
        .await?;
    assert_eq!(by_name.body["value"], false);
    Ok(())
}

#[tokio::test]
async fn the_sandbox_settings_are_read_together_with_their_defaults() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let unset = sandbox_settings(&f.db.store, f.org, ws).await?;
    assert_eq!(
        unset,
        SandboxSettings {
            internet: true,
            hosts: BTreeSet::new(),
            min_isolation: None,
            session_idle: Duration::from_secs(3_600),
        }
    );
    for (key, value) in [
        ("kernel_internet", json!(false)),
        (
            "kernel_internet.hosts",
            json!(["pypi.org", "db.example:5432"]),
        ),
        ("sandbox.min_isolation", json!("microvm")),
        ("sandbox.idle_limits", json!({"session": 600})),
    ] {
        let put = f
            .call(
                f.admin,
                "PUT",
                &setting(ws, key),
                Some(json!({ "value": value })),
                None,
            )
            .await?;
        assert_eq!(put.status, StatusCode::OK, "{key}");
    }
    let refused = f
        .call(
            f.admin,
            "PUT",
            &setting(ws, "kernel_internet.hosts"),
            Some(json!({"value": ["10.0.0.1"]})),
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        sandbox_settings(&f.db.store, f.org, ws).await?,
        SandboxSettings {
            internet: false,
            hosts: BTreeSet::from([
                AllowedHost::web("pypi.org"),
                AllowedHost {
                    name: "db.example".to_owned(),
                    port: Some(5432),
                },
            ]),
            min_isolation: Some(Isolation::Microvm),
            session_idle: Duration::from_secs(600),
        }
    );
    // Another workspace has its own.
    let other = f.create_active("other").await?;
    assert_eq!(sandbox_settings(&f.db.store, f.org, other).await?, unset);
    Ok(())
}

#[tokio::test]
async fn a_put_makes_version_1_then_raises_it_and_a_stale_tag_is_412() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let url = setting(ws, "owner_team.required");
    let first = f
        .call(
            f.admin,
            "PUT",
            &url,
            Some(json!({"value": true})),
            Some("\"0\""),
        )
        .await?;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.body["value"], true);
    assert_eq!(first.body["version"], 1);
    let read = f.call(f.admin, "GET", &url, None, None).await?;
    assert_eq!(read.body["value"], true);
    assert_eq!(read.etag.as_deref(), Some("\"1\""));
    let stale = f
        .call(
            f.admin,
            "PUT",
            &url,
            Some(json!({"value": false})),
            Some("\"0\""),
        )
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let ahead = f
        .call(
            f.admin,
            "PUT",
            &setting(ws, "kernel_internet"),
            Some(json!({"value": true})),
            Some("\"4\""),
        )
        .await?;
    assert_eq!(ahead.status, StatusCode::PRECONDITION_FAILED);
    let second = f
        .call(f.admin, "PUT", &url, Some(json!({"value": false})), None)
        .await?;
    assert_eq!(second.body["version"], 2);
    let other = f
        .call(
            f.admin,
            "PUT",
            &setting(ws, "kernel_internet"),
            Some(json!({"value": true})),
            None,
        )
        .await?;
    assert_eq!(other.body["version"], 1);
    assert_eq!(
        f.count(
            "SELECT count(*) FROM outbox WHERE type = 'workspace_setting.set' \
             AND subject_type = 'workspace_setting'"
        )
        .await?,
        3
    );
    // One subject a setting, the same for every write of it; `seq` is the version written.
    assert_eq!(
        f.count(
            "SELECT count(DISTINCT subject_id) FROM outbox WHERE type = 'workspace_setting.set' \
             AND data::jsonb ->> 'key' = 'owner_team.required'"
        )
        .await?,
        1
    );
    assert_eq!(
        f.count(
            "SELECT count(DISTINCT subject_id) FROM outbox WHERE type = 'workspace_setting.set'"
        )
        .await?,
        2
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM outbox WHERE type = 'workspace_setting.set' \
             AND data::jsonb ->> 'key' = 'owner_team.required' AND seq = (data::jsonb ->> 'value' = 'false')::int + 1"
        )
        .await?,
        2
    );
    Ok(())
}

#[tokio::test]
async fn a_quota_is_set_by_an_admin_over_the_default_and_the_setting() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let member = f.member().await?;
    f.join(member, ws).await?;
    let base = format!("/api/v1/w/{}/quotas", WorkspaceId::from_uuid(ws));
    let who = PersonId::from_uuid(member.principal_id).to_string();
    let default = format!("{base}/personal_storage/default");
    let own = format!("{base}/personal_storage/{who}");

    let first = f
        .call(
            f.admin,
            "PUT",
            &default,
            Some(json!({"limit": 100})),
            Some("\"0\""),
        )
        .await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.etag.as_deref(), Some("\"1\""));
    let list = f.call(member, "GET", &base, None, None).await?;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let quotas = list.body["quotas"].as_array().ok_or("no quotas")?;
    // The default and the caller, who has no row of its own.
    assert_eq!(quotas.len(), 2, "{}", list.body);
    assert_eq!(quotas[1]["holder"], who.as_str());
    assert_eq!(quotas[1]["limit"], 100);
    assert_eq!(quotas[1]["in_use"], 0);
    assert_eq!(quotas[1]["state"], "ok");
    assert_eq!(quotas[1]["version"], 0);

    let set = f
        .call(f.admin, "PUT", &own, Some(json!({"limit": 0})), None)
        .await?;
    assert_eq!(set.body["limit"], 0, "{}", set.body);
    assert_eq!(set.body["state"], "exceeded");
    let stale = f
        .call(
            f.admin,
            "PUT",
            &own,
            Some(json!({"limit": 5})),
            Some("\"0\""),
        )
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    // The same limit again is no change.
    let again = f
        .call(f.admin, "PUT", &own, Some(json!({"limit": 0})), None)
        .await?;
    assert_eq!(again.body["version"], 1);

    let by_member = f
        .call(member, "PUT", &own, Some(json!({"limit": 5})), None)
        .await?;
    assert_eq!(
        by_member.status,
        StatusCode::FORBIDDEN,
        "{}",
        by_member.body
    );
    let negative = f
        .call(f.admin, "PUT", &own, Some(json!({"limit": -1})), None)
        .await?;
    assert_eq!(negative.status, StatusCode::BAD_REQUEST);
    for url in [
        format!("{base}/queries_in_flight/default"),
        format!(
            "{base}/personal_storage/{}",
            PersonId::from_uuid(Uuid::new_v4())
        ),
    ] {
        let missing = f
            .call(f.admin, "PUT", &url, Some(json!({"limit": 1})), None)
            .await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{url}");
    }
    Ok(())
}

/// A first write of a key raced by another: the other's insert is held open while the `PUT` runs, then commits.
async fn raced_put(
    f: &Fixture,
    name: &str,
    if_match: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let ws = f.create_active(name).await?;
    let mut other = f.db.store.workspace(f.org, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_settings (org_id, workspace_id, key, value, version) \
         VALUES ($1, $2, 'owner_team.required', 'true', 1)",
    )
    .bind(f.org)
    .bind(ws)
    .execute(&mut *other)
    .await?;
    let url = setting(ws, "owner_team.required");
    let (answer, committed) = tokio::join!(
        f.call(
            f.admin,
            "PUT",
            &url,
            Some(json!({"value": false})),
            if_match
        ),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            other.commit().await
        }
    );
    committed?;
    let answer = answer?;
    Ok(json!({ "status": answer.status.as_u16(), "body": answer.body }))
}

#[tokio::test]
async fn a_raced_first_put_is_412_with_if_match_and_written_after_without() -> TestResult {
    let f = fixture().await?;
    let conditional = raced_put(&f, "race-a", Some("\"0\"")).await?;
    assert_eq!(conditional["status"], 412, "{conditional}");
    let plain = raced_put(&f, "race-b", None).await?;
    assert_eq!(plain["status"], 200, "{plain}");
    assert_eq!(plain["body"]["version"], 2);
    assert_eq!(plain["body"]["value"], false);
    Ok(())
}

#[tokio::test]
async fn the_phase_1_keys_have_their_shapes_and_defaults() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    for (key, default) in [
        ("compute.default", Value::Null),
        ("schema.personal_quota_bytes", json!(100_000_000_000_i64)),
        ("results.download_max_rows", json!(1_000_000)),
        ("results.sharing_enabled", json!(true)),
        ("owner_team.default", Value::Null),
        ("owner_team.required", json!(false)),
    ] {
        let read = f
            .call(f.admin, "GET", &setting(ws, key), None, None)
            .await?;
        assert_eq!(read.status, StatusCode::OK, "{key}");
        assert_eq!(read.body["value"], default, "{key}");
    }
    for (key, value, status) in [
        (
            "compute.default",
            json!("cmp_0123456789abcdefghjkmnpqrs"),
            StatusCode::OK,
        ),
        ("compute.default", Value::Null, StatusCode::OK),
        ("compute.default", json!("default"), StatusCode::BAD_REQUEST),
        ("results.sharing_enabled", json!(false), StatusCode::OK),
        (
            "results.sharing_enabled",
            json!("yes"),
            StatusCode::BAD_REQUEST,
        ),
        ("schema.personal_quota_bytes", Value::Null, StatusCode::OK),
        (
            "schema.personal_quota_bytes",
            json!(-1),
            StatusCode::BAD_REQUEST,
        ),
        (
            "results.download_max_rows",
            json!(0),
            StatusCode::BAD_REQUEST,
        ),
        ("results.download_max_rows", json!(5000), StatusCode::OK),
        ("owner_team.required", json!(true), StatusCode::OK),
        ("owner_team.required", json!("yes"), StatusCode::BAD_REQUEST),
        ("owner_team.default", Value::Null, StatusCode::OK),
        ("owner_team.default", json!("data"), StatusCode::BAD_REQUEST),
    ] {
        let put = f
            .call(
                f.admin,
                "PUT",
                &setting(ws, key),
                Some(json!({ "value": value })),
                None,
            )
            .await?;
        assert_eq!(put.status, status, "{key} {value}: {}", put.body);
        if status == StatusCode::OK {
            assert_eq!(put.body["value"], value, "{key}");
        }
    }
    Ok(())
}

/// The state and end reason of the workspace's one shared result.
async fn share(f: &Fixture, ws: Uuid) -> Result<(String, Option<String>), Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    Ok(
        sqlx::query_as("SELECT state, end_reason FROM result_shares")
            .fetch_one(&mut *tx)
            .await?,
    )
}

/// A shared result of the admin in the workspace.
async fn insert_share(f: &Fixture, ws: Uuid) -> TestResult {
    let mut tx = f.db.store.workspace(f.org, ws).await?;
    sqlx::query(
        "INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at) \
         VALUES ($1, $2, gen_random_uuid(), $3, gen_random_uuid(), 't', now() + interval '1 day')",
    )
    .bind(f.org)
    .bind(ws)
    .bind(f.admin.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A slot that the platform made keeps the source's log: the workspace is deleted only once it is dropped. The slots of
/// another workspace do not count.
#[tokio::test]
async fn a_workspace_with_a_replication_slot_is_not_deleted() -> TestResult {
    let f = fixture().await?;
    let (sales, ops) = (
        f.create_active("sales").await?,
        f.create_active("ops").await?,
    );
    let mut tx = f.db.store.workspace(f.admin.org_id, sales).await?;
    sqlx::query(
        "WITH c AS (INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, options, owner_id, \
           database_identity, created_by) VALUES ($1, $2, gen_random_uuid(), 'shop', 'shop', 'postgres', '{}', $3, \
           'db.example.com:5432/shop', $3) RETURNING id) \
         INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by) \
         SELECT $1, $2, gen_random_uuid(), c.id, 'made', 'managed', 'active', $3 FROM c",
    )
    .bind(f.admin.org_id)
    .bind(sales)
    .bind(f.admin.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let refused = f.call(f.admin, "DELETE", &path(sales), None, None).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "not_ready");
    assert_eq!(refused.body["error"]["details"]["slots"], 1);
    let other = f.call(f.admin, "DELETE", &path(ops), None, None).await?;
    assert!(other.status.is_success(), "{}", other.body);
    let mut tx = f.db.store.workspace(f.admin.org_id, sales).await?;
    sqlx::query("DELETE FROM cdc_slots")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let deleted = f.call(f.admin, "DELETE", &path(sales), None, None).await?;
    assert!(deleted.status.is_success(), "{}", deleted.body);
    Ok(())
}

/// A deleted workspace's shares end, another's do not, and a restore brings none back.
#[tokio::test]
async fn deleting_a_workspace_ends_its_shared_results_for_good() -> TestResult {
    let f = fixture().await?;
    let (sales, ops) = (
        f.create_active("sales").await?,
        f.create_active("ops").await?,
    );
    for ws in [sales, ops] {
        insert_share(&f, ws).await?;
    }
    let ended = ("ended".to_owned(), Some("workspace_closed".to_owned()));
    let deleted = f.call(f.admin, "DELETE", &path(sales), None, None).await?;
    assert!(deleted.status.is_success(), "{}", deleted.body);
    assert_eq!(share(&f, sales).await?, ended);
    let restore = format!("{}:restore", path(sales));
    let restored = f.call(f.admin, "POST", &restore, None, None).await?;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    assert_eq!(restored.body["state"], "active");
    assert_eq!(share(&f, sales).await?, ended);
    assert_eq!(share(&f, ops).await?, ("copying".to_owned(), None));
    Ok(())
}

#[tokio::test]
async fn switching_sharing_off_ends_the_workspaces_shared_results_for_good() -> TestResult {
    let f = fixture().await?;
    let (sales, ops) = (
        f.create_active("sales").await?,
        f.create_active("ops").await?,
    );
    for ws in [sales, ops] {
        insert_share(&f, ws).await?;
    }
    // On: nothing ends. Off: this workspace's share, not the other's. On again: it stays ended.
    let copying = ("copying".to_owned(), None);
    let ended = ("ended".to_owned(), Some("switched_off".to_owned()));
    for (tag, value, expected) in [
        ("\"0\"", true, &copying),
        ("\"1\"", false, &ended),
        ("\"2\"", true, &ended),
    ] {
        let put = f
            .call(
                f.admin,
                "PUT",
                &setting(sales, "results.sharing_enabled"),
                Some(json!({ "value": value })),
                Some(tag),
            )
            .await?;
        assert_eq!(put.status, StatusCode::OK, "{}", put.body);
        assert_eq!(&share(&f, sales).await?, expected, "{tag}");
        assert_eq!(share(&f, ops).await?, copying, "{tag}");
    }
    Ok(())
}

#[tokio::test]
async fn the_default_owner_team_is_a_team_of_the_organization() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let team = Uuid::new_v4();
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'Data', 'data')",
    )
    .bind(f.org)
    .bind(team)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let uri = setting(ws, "owner_team.default");
    let given = json!({"value": TeamId::from_uuid(team).to_string()});
    let set = f
        .call(f.admin, "PUT", &uri, Some(given.clone()), None)
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["value"], given["value"]);
    // A person's id and the id of nothing name no team; the setting stays as it was.
    for id in [f.admin.principal_id, Uuid::new_v4()] {
        let bad = json!({"value": TeamId::from_uuid(id).to_string()});
        let refused = f.call(f.admin, "PUT", &uri, Some(bad), None).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(refused.body["error"]["details"][0]["field"], "value");
    }
    let read = f.call(f.admin, "GET", &uri, None, None).await?;
    assert_eq!(read.body["value"], given["value"]);
    Ok(())
}

#[tokio::test]
async fn package_hosts_are_stored_as_given_and_a_wrong_host_changes_nothing() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let url = setting(ws, "package_hosts");
    let unset = f.call(f.admin, "GET", &url, None, None).await?;
    assert_eq!(unset.status, StatusCode::OK);
    assert_eq!(unset.body["value"], json!([]));
    let hosts = json!([
        {"name": "pypi.org", "port": null},
        {"name": "files.pythonhosted.org"},
        {"name": "packages.example.com", "port": 8443},
    ]);
    let put = f
        .call(f.admin, "PUT", &url, Some(json!({ "value": hosts })), None)
        .await?;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(put.body["value"], hosts);
    for (host, says) in [
        (json!("pypi.org"), "host 2 is not an object"),
        (json!({"name": "*.example.com"}), "the name of host 2"),
        (json!({"name": "10.0.0.1"}), "the name of host 2"),
        (
            json!({"name": "a.example", "port": 0}),
            "the port of host 2",
        ),
        (json!({"name": "pypi.org"}), "host 2 is in the list twice"),
    ] {
        let bad = f
            .call(
                f.admin,
                "PUT",
                &url,
                Some(json!({"value": [{"name": "pypi.org"}, host]})),
                None,
            )
            .await?;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{host}");
        let detail = &bad.body["error"]["details"][0];
        assert_eq!(detail["field"], "value", "{host}");
        assert!(
            detail["problem"]
                .as_str()
                .is_some_and(|p| p.starts_with(says)),
            "{host}: {detail}"
        );
    }
    let read = f.call(f.admin, "GET", &url, None, None).await?;
    assert_eq!(read.body["value"], hosts);
    assert_eq!(read.body["version"], 1);
    // One record, for the change that was made; a refused list leaves none.
    let set: Vec<Value> = records(&f)
        .await?
        .into_iter()
        .filter(|r| r["action"] == "workspace_setting.set")
        .map(|r| json!([r["outcome"], r["object"]]))
        .collect();
    assert_eq!(
        set,
        [json!([
            "allowed",
            ["workspace_setting", "package_hosts", "package_hosts"]
        ])]
    );
    Ok(())
}

#[tokio::test]
async fn a_setting_refuses_a_bad_shape_an_unknown_key_and_a_creating_workspace() -> TestResult {
    let f = fixture().await?;
    let ws = f.create_active("sales").await?;
    let bad = f
        .call(
            f.admin,
            "PUT",
            &setting(ws, "owner_team.required"),
            Some(json!({"value": "yes"})),
            None,
        )
        .await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.body["error"]["details"][0]["field"], "value");
    // All but the first were on the list while nothing read them.
    for key in [
        "colour",
        "statement.read_threshold_bytes",
        "run_code",
        "kernel_secrets",
    ] {
        for method in ["GET", "PUT"] {
            let body = (method == "PUT").then(|| json!({"value": true}));
            let unknown = f
                .call(f.admin, method, &setting(ws, key), body, None)
                .await?;
            assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{method} {key}");
        }
    }
    let new = f.create("fresh").await?;
    let creating = f
        .call(
            f.admin,
            "PUT",
            &setting(new, "owner_team.required"),
            Some(json!({"value": true})),
            None,
        )
        .await?;
    assert_eq!(creating.status, StatusCode::CONFLICT);
    assert_eq!(creating.body["error"]["code"], "not_ready");
    let failed: Vec<Value> = records(&f)
        .await?
        .into_iter()
        .filter(|r| r["outcome"] == "failed")
        .map(|r| json!([r["action"], r["reason"], r["object"]]))
        .collect();
    assert_eq!(
        failed,
        [json!([
            "workspace_setting.set",
            "not_ready",
            [
                "workspace_setting",
                "owner_team.required",
                "owner_team.required"
            ]
        ])]
    );
    Ok(())
}

#[tokio::test]
async fn a_member_reads_settings_but_only_an_admin_sets_them() -> TestResult {
    let f = fixture().await?;
    let member = f.member().await?;
    let mine = f.create_active("mine").await?;
    let theirs = f.create_active("theirs").await?;
    f.join(member, mine).await?;
    let read = f
        .call(
            member,
            "GET",
            &setting(mine, "owner_team.required"),
            None,
            None,
        )
        .await?;
    assert_eq!(read.status, StatusCode::OK);
    let refused = f
        .call(
            member,
            "PUT",
            &setting(mine, "owner_team.required"),
            Some(json!({"value": true})),
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.body["error"]["code"], "permission_denied");
    // The workspace's admin sets them.
    f.bind_admin(member, mine).await?;
    let set = f
        .call(
            member,
            "PUT",
            &setting(mine, "owner_team.required"),
            Some(json!({"value": true})),
            None,
        )
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    for method in ["GET", "PUT"] {
        let body = (method == "PUT").then(|| json!({"value": true}));
        let hidden = f
            .call(
                member,
                method,
                &setting(theirs, "owner_team.required"),
                body,
                None,
            )
            .await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{method}");
    }
    // A deleted workspace has no settings to read.
    f.call(f.admin, "DELETE", &path(theirs), None, None).await?;
    let gone = f
        .call(
            f.admin,
            "GET",
            &setting(theirs, "owner_team.required"),
            None,
            None,
        )
        .await?;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn the_organization_reads_for_anyone_and_renames_for_an_admin() -> TestResult {
    let f = fixture().await?;
    let member = f.member().await?;
    let read = f.call(member, "GET", "/api/v1/org", None, None).await?;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["name"], "o");
    assert_eq!(read.body["region"], "local");
    assert_eq!(read.body["version"], 1);
    assert_eq!(read.etag.as_deref(), Some("\"1\""));
    let refused = f
        .call(
            member,
            "PATCH",
            "/api/v1/org",
            Some(json!({"name": "Mine"})),
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let renamed = f
        .call(
            f.admin,
            "PATCH",
            "/api/v1/org",
            Some(json!({"name": "  Acme Data  "})),
            Some("\"1\""),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK);
    assert_eq!(renamed.body["name"], "Acme Data");
    assert_eq!(renamed.body["version"], 2);
    assert_eq!(
        f.count("SELECT count(*) FROM organizations WHERE name_key = 'acme data'")
            .await?,
        1
    );
    assert_eq!(
        f.count("SELECT count(*) FROM outbox WHERE type = 'organization.renamed'")
            .await?,
        1
    );
    let stale = f
        .call(
            f.admin,
            "PATCH",
            "/api/v1/org",
            Some(json!({"name": "Other"})),
            Some("\"1\""),
        )
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    // The name it has already: no write, the row as it is.
    let same = f
        .call(
            f.admin,
            "PATCH",
            "/api/v1/org",
            Some(json!({"name": "Acme Data"})),
            Some("\"2\""),
        )
        .await?;
    assert_eq!(same.status, StatusCode::OK);
    assert_eq!(same.body["version"], 2);
    assert_eq!(
        f.count("SELECT count(*) FROM outbox WHERE type = 'organization.renamed'")
            .await?,
        1
    );
    for bad in ["   ", "a\u{7}b", "\u{200B}"] {
        let refused = f
            .call(
                f.admin,
                "PATCH",
                "/api/v1/org",
                Some(json!({ "name": bad })),
                None,
            )
            .await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.body["error"]["details"][0]["field"], "name");
    }
    Ok(())
}

#[tokio::test]
async fn only_an_organization_admin_changes_workspaces() -> TestResult {
    let f = fixture().await?;
    let member = f.member().await?;
    let mine = f.create_active("mine").await?;
    let theirs = f.create_active("theirs").await?;
    f.join(member, mine).await?;
    let made = f
        .call(
            member,
            "POST",
            "/api/v1/org/workspaces",
            Some(json!({"name": "new"})),
            None,
        )
        .await?;
    assert_eq!(made.status, StatusCode::FORBIDDEN);
    assert_eq!(made.body["error"]["code"], "permission_denied");
    let rename = Some(json!({"name": "other"}));
    for (method, url, body) in [
        ("PATCH", path(mine), rename.clone()),
        ("DELETE", path(mine), None),
        ("POST", format!("{}:retry", path(mine)), None),
    ] {
        let seen = f.call(member, method, &url, body, None).await?;
        assert_eq!(seen.status, StatusCode::FORBIDDEN, "{method} {url}");
    }
    for (method, url, body) in [
        ("PATCH", path(theirs), rename.clone()),
        ("DELETE", path(theirs), None),
        ("POST", format!("{}:restore", path(theirs)), None),
    ] {
        let hidden = f.call(member, method, &url, body, None).await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{method} {url}");
    }
    // A member of a workspace that was deleted since does not see it: `:restore` is `404`.
    let gone = f.create_active("gone").await?;
    f.join(member, gone).await?;
    let deleted = f.call(f.admin, "DELETE", &path(gone), None, None).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let restore = f
        .call(
            member,
            "POST",
            &format!("{}:restore", path(gone)),
            None,
            None,
        )
        .await?;
    assert_eq!(restore.status, StatusCode::NOT_FOUND);
    let listed = f
        .call(f.admin, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(names(&listed.body)?, ["mine", "theirs"]);
    Ok(())
}

#[tokio::test]
async fn the_workspace_admin_renames_it_but_does_not_delete_it() -> TestResult {
    let f = fixture().await?;
    let owner = f.member().await?;
    let other = f.member().await?;
    let ws = f.create_active("team").await?;
    f.join(owner, ws).await?;
    f.join(other, ws).await?;
    f.bind_admin(owner, ws).await?;
    let renamed = f
        .call(
            owner,
            "PATCH",
            &path(ws),
            Some(json!({"name": "crew"})),
            None,
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["name"], "crew");
    let refused = f
        .call(
            other,
            "PATCH",
            &path(ws),
            Some(json!({"name": "band"})),
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    for (method, url) in [
        ("DELETE", path(ws)),
        ("POST", format!("{}:retry", path(ws))),
    ] {
        let seen = f.call(owner, method, &url, None, None).await?;
        assert_eq!(seen.status, StatusCode::FORBIDDEN, "{method} {url}");
    }
    Ok(())
}

#[tokio::test]
async fn a_workspace_admin_with_no_membership_row_sees_and_renames_it() -> TestResult {
    let f = fixture().await?;
    // A service principal bound to the role has no `workspace_members` row (as the runner leaves a service creator).
    // A person's role counts only with one: the next test.
    let bound = Caller {
        principal_id: Uuid::new_v4(),
        ..f.admin
    };
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         VALUES ($1, $2, 'service', 'runner', 'runner')",
    )
    .bind(f.org)
    .bind(bound.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let ws = f.create_active("ops").await?;
    f.bind_admin(bound, ws).await?;
    let read = f.call(bound, "GET", &path(ws), None, None).await?;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let listed = f
        .call(bound, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(names(&listed.body)?, ["ops"]);
    let renamed = f
        .call(
            bound,
            "PATCH",
            &path(ws),
            Some(json!({"name": "ops2"})),
            None,
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let set = f
        .call(
            bound,
            "PUT",
            &setting(ws, "owner_team.required"),
            Some(json!({"value": true})),
            None,
        )
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let deleted = f.call(bound, "DELETE", &path(ws), None, None).await?;
    assert_eq!(deleted.status, StatusCode::FORBIDDEN);
    Ok(())
}

/// A member team's people see the workspace without a row of their own, and rename it once the team is its `admin`; a
/// role of the person's own does not count without its own membership. Neither gives an agent anything.
#[tokio::test]
async fn a_teams_admin_role_is_its_peoples_and_not_an_agents() -> TestResult {
    let f = fixture().await?;
    let person = f.member().await?;
    let (team, agent) = (
        Caller {
            principal_id: Uuid::new_v4(),
            ..person
        },
        Caller {
            principal_id: Uuid::new_v4(),
            ..person
        },
    );
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         VALUES ($1, $2, 'team', 'crew', 'crew'), ($1, $3, 'agent', 'bot', 'bot')",
    )
    .bind(f.org)
    .bind(team.principal_id)
    .bind(agent.principal_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3), ($1, $2, $4)",
    )
    .bind(f.org)
    .bind(team.principal_id)
    .bind(person.principal_id)
    .bind(agent.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let ws = f.create_active("ops").await?;
    f.create_active("sales").await?;

    let body = || Some(json!({"name": "ops2"}));
    f.bind_admin(person, ws).await?;
    let read = f.call(person, "GET", &path(ws), None, None).await?;
    assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.body);

    f.join(team, ws).await?;
    let read = f.call(person, "GET", &path(ws), None, None).await?;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let list = "/api/v1/org/workspaces";
    let listed = f.call(person, "GET", list, None, None).await?;
    assert_eq!(names(&listed.body)?, ["ops"]);
    let renamed = f.call(person, "PATCH", &path(ws), body(), None).await?;
    assert_eq!(renamed.status, StatusCode::FORBIDDEN, "{}", renamed.body);

    f.bind_admin(team, ws).await?;
    let renamed = f.call(person, "PATCH", &path(ws), body(), None).await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let deleted = f.call(person, "DELETE", &path(ws), None, None).await?;
    assert_eq!(deleted.status, StatusCode::FORBIDDEN);

    let hidden = f.call(agent, "GET", &path(ws), None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    let listed = f.call(agent, "GET", list, None, None).await?;
    assert!(names(&listed.body)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_restore_that_waits_on_the_lock_past_the_grace_is_refused() -> TestResult {
    let f = fixture().await?;
    let old = f.create_active("sales").await?;
    let deleted = f
        .call(f.admin, "DELETE", &path(old), None, Some("\"2\""))
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    // Holds the row past a grace that ends while the restore waits on it (its transaction starts before then).
    let mut holder = f.db.store.organization(f.org).await?;
    sqlx::query(
        "UPDATE workspaces SET purge_after = clock_timestamp() + interval '1 second' WHERE id = $1",
    )
    .bind(old)
    .execute(&mut *holder)
    .await?;
    let restore = format!("{}:restore", path(old));
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        holder.commit().await
    };
    let (restored, released) = tokio::join!(f.call(f.admin, "POST", &restore, None, None), release);
    released?;
    let restored = restored?;
    assert_eq!(restored.status, StatusCode::NOT_FOUND, "{}", restored.body);
    Ok(())
}

/// The held old names as `name_key` of the workspace's id, in key order.
async fn held(f: &Fixture) -> Result<Vec<(String, Uuid)>, Box<dyn Error>> {
    let mut tx = f.db.store.organization(f.org).await?;
    Ok(sqlx::query_as(
        "SELECT name_key, renamed_workspace_id FROM workspace_old_names ORDER BY name_key",
    )
    .fetch_all(&mut *tx)
    .await?)
}

impl Fixture {
    async fn rename(&self, id: Uuid, name: &str, version: u32) -> Result<Answer, Box<dyn Error>> {
        self.call(
            self.admin,
            "PATCH",
            &path(id),
            Some(json!({ "name": name })),
            Some(&format!("\"{version}\"")),
        )
        .await
    }

    async fn try_create(&self, name: &str) -> Result<Answer, Box<dyn Error>> {
        self.call(
            self.admin,
            "POST",
            "/api/v1/org/workspaces",
            Some(json!({ "name": name })),
            None,
        )
        .await
    }
}

#[tokio::test]
async fn a_renamed_workspaces_old_name_is_held_for_it() -> TestResult {
    let f = fixture().await?;
    let sales = f.create_active("Sales").await?;
    let other = f.create_active("other").await?;
    // Another case of one name leaves nothing behind.
    assert_eq!(f.rename(sales, "SALES", 2).await?.status, StatusCode::OK);
    assert!(held(&f).await?.is_empty());

    assert_eq!(f.rename(sales, "revenue", 3).await?.status, StatusCode::OK);
    assert_eq!(held(&f).await?, [("sales".to_owned(), sales)]);
    // Neither a new workspace nor another one's rename takes it, and a refused rename holds nothing.
    for refused in [
        f.try_create("SALES").await?,
        f.rename(other, "sales", 2).await?,
    ] {
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(
            refused.body["error"]["class"], "KRISHIV_NAME_RESERVED",
            "{}",
            refused.body
        );
    }
    assert_eq!(held(&f).await?, [("sales".to_owned(), sales)]);
    assert_eq!(f.count("SELECT count(*) FROM workspaces").await?, 2);

    // Its own workspace takes it back; the name it leaves is held in its place.
    assert_eq!(f.rename(sales, "sales", 4).await?.status, StatusCode::OK);
    assert_eq!(held(&f).await?, [("revenue".to_owned(), sales)]);
    Ok(())
}

#[tokio::test]
async fn a_held_name_is_free_after_its_days_and_the_next_rename_deletes_the_row() -> TestResult {
    let f = fixture().await?;
    let sales = f.create_active("sales").await?;
    assert_eq!(f.rename(sales, "revenue", 2).await?.status, StatusCode::OK);
    let mut admin = f.db.connect_admin().await?;
    let days: i64 = sqlx::query_scalar(
        "SELECT round(extract(epoch FROM until - created_at) / 86400)::bigint FROM workspace_old_names",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(days, 90);
    sqlx::query("UPDATE workspace_old_names SET until = now() - interval '1 second'")
        .execute(&mut admin)
        .await?;
    assert_eq!(f.try_create("sales").await?.status, StatusCode::ACCEPTED);
    assert!(held(&f).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_restore_under_another_name_holds_the_old_one_only_when_it_is_free() -> TestResult {
    let f = fixture().await?;
    for (name, taken) in [("alpha", true), ("beta", false)] {
        let id = f.create_active(name).await?;
        let deleted = f
            .call(f.admin, "DELETE", &path(id), None, Some("\"2\""))
            .await?;
        assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
        if taken {
            f.create_active(name).await?;
        }
        let restored = f
            .call(
                f.admin,
                "POST",
                &format!("{}:restore", path(id)),
                Some(json!({ "name": format!("{name}-2") })),
                None,
            )
            .await?;
        assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
        let expected = if taken {
            Vec::new()
        } else {
            vec![(name.to_owned(), id)]
        };
        assert_eq!(held(&f).await?, expected, "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn a_create_and_a_restore_that_race_never_leave_a_live_name_held_for_another() -> TestResult {
    let f = fixture().await?;
    let id = f.create_active("alpha").await?;
    let deleted = f
        .call(f.admin, "DELETE", &path(id), None, Some("\"2\""))
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    // Holds both at the point where names are decided, each with its own row written and not committed.
    let mut other = f.db.store.organization(f.org).await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('workspace_names:' || $1::text, 0))",
    )
    .bind(f.org)
    .execute(&mut *other)
    .await?;
    let url = format!("{}:restore", path(id));
    let (restored, created, waiting) = tokio::join!(
        f.call(
            f.admin,
            "POST",
            &url,
            Some(json!({"name": "alpha-2"})),
            None
        ),
        f.try_create("alpha"),
        async {
            // Until both are seen waiting; the bound only ends a run where one of them never comes.
            let mut waiting: i64 = 0;
            for _ in 0..600 {
                waiting = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                )
                .fetch_one(&mut *other)
                .await?;
                if waiting == 2 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other.commit().await?;
            Ok::<_, Box<dyn Error>>(waiting)
        }
    );
    assert_eq!(waiting?, 2, "both wait for the organization's names");
    let (restored, created) = (restored?, created?);
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    let expected = match created.status {
        StatusCode::ACCEPTED => Vec::new(),
        StatusCode::BAD_REQUEST => vec![("alpha".to_owned(), id)],
        other => return Err(format!("{other}: {}", created.body).into()),
    };
    assert_eq!(held(&f).await?, expected, "{}", created.body);
    Ok(())
}

#[tokio::test]
async fn a_restore_under_a_name_held_for_another_workspace_is_refused() -> TestResult {
    let f = fixture().await?;
    let sales = f.create_active("sales").await?;
    assert_eq!(f.rename(sales, "revenue", 2).await?.status, StatusCode::OK);
    let other = f.create_active("other").await?;
    let deleted = f
        .call(f.admin, "DELETE", &path(other), None, Some("\"2\""))
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    let restored = f
        .call(
            f.admin,
            "POST",
            &format!("{}:restore", path(other)),
            Some(json!({ "name": "Sales" })),
            None,
        )
        .await?;
    assert_eq!(
        restored.status,
        StatusCode::BAD_REQUEST,
        "{}",
        restored.body
    );
    assert_eq!(
        restored.body["error"]["class"], "KRISHIV_NAME_RESERVED",
        "{}",
        restored.body
    );
    // The refusal leaves the workspace deleted and the hold as it was.
    assert_eq!(held(&f).await?, [("sales".to_owned(), sales)]);
    assert_eq!(
        f.count("SELECT count(*) FROM workspaces WHERE deleted_at IS NULL")
            .await?,
        1
    );
    Ok(())
}

/// Every record of the organization and its workspaces, oldest first: the action, the outcome, the principal, the
/// object's kind, id and name, the changes and whether a support id is there.
async fn records(f: &Fixture) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut conn = f.db.connect_admin().await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT jsonb_build_object('action', action, 'outcome', outcome, 'principal', principal_id, \
                'kind', principal_kind, 'object', jsonb_build_array(object_kind, object_id, object_name), \
                'reason', reason_class, 'changes', changes, 'details', details, 'support', support_id IS NOT NULL)::text \
         FROM (SELECT at, action, outcome, principal_id, principal_kind, object_kind, object_id, object_name, \
                      changes, details, support_id, reason_class FROM org_audit_records WHERE org_id = $1 \
               UNION ALL \
               SELECT at, action, outcome, principal_id, principal_kind, object_kind, object_id, object_name, \
                      changes, details, support_id, reason_class FROM audit_records WHERE org_id = $1) r ORDER BY at",
    )
    .bind(f.org)
    .fetch_all(&mut conn)
    .await?;
    rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
}

#[tokio::test]
async fn every_change_leaves_one_record_and_a_refused_one_leaves_none_allowed() -> TestResult {
    let f = fixture().await?;
    let id = f.create("sales").await?;
    let retried = {
        // The create's operation has ended, so the retry may open another.
        let mut conn = f.db.connect_admin().await?;
        sqlx::query("UPDATE org_operations SET state = 'failed', error = '{}', finished_at = now(), version = version + 1 \
             WHERE org_id = $1")
            .bind(f.org)
            .execute(&mut conn)
            .await?;
        f.call(f.admin, "POST", &format!("{}:retry", path(id)), None, None)
            .await?
    };
    assert_eq!(retried.status, StatusCode::ACCEPTED, "{}", retried.body);
    f.activate(id).await?;
    let renamed = f
        .call(
            f.admin,
            "PATCH",
            &path(id),
            Some(json!({"name": "finance"})),
            None,
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let key = "owner_team.required";
    let set = f
        .call(
            f.admin,
            "PUT",
            &setting(id, key),
            Some(json!({"value": true})),
            None,
        )
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let deleted = f.call(f.admin, "DELETE", &path(id), None, None).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    let restored = f
        .call(
            f.admin,
            "POST",
            &format!("{}:restore", path(id)),
            Some(json!({"name": "ledger"})),
            None,
        )
        .await?;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    let org = f
        .call(
            f.admin,
            "PATCH",
            "/api/v1/org",
            Some(json!({"name": "acme"})),
            None,
        )
        .await?;
    assert_eq!(org.status, StatusCode::OK, "{}", org.body);
    // The same name again changes nothing and is not recorded; a member's rename is refused.
    f.call(
        f.admin,
        "PATCH",
        "/api/v1/org",
        Some(json!({"name": "acme"})),
        None,
    )
    .await?;
    let member = f.member().await?;
    let refused = f
        .call(
            member,
            "PATCH",
            "/api/v1/org",
            Some(json!({"name": "mine"})),
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let records = records(&f).await?;
    let allowed: Vec<&Value> = records
        .iter()
        .filter(|r| r["outcome"] == "allowed")
        .collect();
    let actions: Vec<&str> = allowed
        .iter()
        .filter_map(|r| r["action"].as_str())
        .collect();
    assert_eq!(
        actions,
        [
            "workspace.create",
            "workspace.retry",
            "workspace.rename",
            "workspace_setting.set",
            "workspace.delete",
            "workspace.restore",
            "organization.update",
        ],
        "{records:#?}"
    );
    let who = PersonId::from_uuid(f.admin.principal_id).to_string();
    for r in &allowed {
        assert_eq!(r["principal"], who, "{r}");
        assert_eq!(r["kind"], "person", "{r}");
        assert_eq!(r["support"], true, "{r}");
    }
    let ws = WorkspaceId::from_uuid(id).to_string();
    assert_eq!(allowed[0]["object"], json!(["workspace", ws, "sales"]));
    for accept in &allowed[..2] {
        assert_eq!(accept["details"]["state"], "accepted", "{accept}");
    }
    assert_eq!(allowed[2]["object"], json!(["workspace", ws, "finance"]));
    assert_eq!(
        allowed[5]["changes"],
        json!([{"field": "name", "before": "finance", "after": "ledger"}])
    );
    assert_eq!(
        allowed[2]["changes"],
        json!([{"field": "name", "before": "sales", "after": "finance"}])
    );
    assert_eq!(allowed[3]["object"], json!(["workspace_setting", key, key]));
    assert_eq!(
        allowed[3]["details"],
        json!({"value": "true", "version": "1"})
    );
    assert_eq!(
        allowed[6]["changes"],
        json!([{"field": "name", "before": "o", "after": "acme"}])
    );
    Ok(())
}

#[tokio::test]
async fn a_change_that_fails_leaves_one_failed_record_and_no_change() -> TestResult {
    let f = fixture().await?;
    let id = f.create("sales").await?;
    let ws = WorkspaceId::from_uuid(id).to_string();
    let named = |name: &str| Some(json!({ "name": name }));
    let stale = Some("\"99\"");
    let retry = format!("{}:retry", path(id));
    // Its create is still running.
    let early = f.call(f.admin, "POST", &retry, None, None).await?;
    assert_eq!(early.status, StatusCode::CONFLICT, "{}", early.body);
    f.activate(id).await?;
    let calls = [
        (
            "POST",
            "/api/v1/org/workspaces".to_owned(),
            named("Sales"),
            None,
            409,
        ),
        ("PATCH", path(id), named("finance"), stale, 412),
        ("DELETE", path(id), None, stale, 412),
        ("POST", retry, None, None, 409),
        (
            "PUT",
            setting(id, "owner_team.required"),
            Some(json!({"value": true})),
            stale,
            412,
        ),
        ("PATCH", "/api/v1/org".to_owned(), named("acme"), stale, 412),
        // Not recorded: a name the rules refuse, and a workspace that is not there.
        ("PATCH", path(id), named(""), None, 400),
        ("DELETE", path(Uuid::now_v7()), None, None, 404),
    ];
    for (method, path, body, tag, status) in calls {
        let answer = f.call(f.admin, method, &path, body, tag).await?;
        assert_eq!(
            answer.status.as_u16(),
            status,
            "{method} {path} {}",
            answer.body
        );
    }

    let records = records(&f).await?;
    let failed: Vec<Value> = records
        .iter()
        .filter(|r| r["outcome"] != "allowed")
        .map(|r| json!([r["action"], r["outcome"], r["reason"], r["object"]]))
        .collect();
    let of = |action: &str, reason: &str, object: Value| json!([action, "failed", reason, object]);
    let org = krishiv_platform_types::OrgId::from_uuid(f.org).to_string();
    assert_eq!(
        failed,
        [
            of(
                "workspace.retry",
                "not_ready",
                json!(["workspace", ws, null])
            ),
            of(
                "workspace.create",
                "conflict",
                json!(["workspace", null, "Sales"])
            ),
            of(
                "workspace.rename",
                "conflict",
                json!(["workspace", ws, null])
            ),
            of(
                "workspace.delete",
                "conflict",
                json!(["workspace", ws, null])
            ),
            of(
                "workspace.retry",
                "conflict",
                json!(["workspace", ws, null])
            ),
            of(
                "workspace_setting.set",
                "conflict",
                json!([
                    "workspace_setting",
                    "owner_team.required",
                    "owner_team.required"
                ])
            ),
            of(
                "organization.update",
                "conflict",
                json!(["organization", org, null])
            ),
        ],
        "{records:#?}"
    );
    let who = PersonId::from_uuid(f.admin.principal_id).to_string();
    assert!(
        records
            .iter()
            .all(|r| r["principal"] == who && r["support"] == true)
    );
    let now = f.call(f.admin, "GET", &path(id), None, None).await?;
    assert_eq!(now.body["name"], "sales", "{}", now.body);
    Ok(())
}

#[tokio::test]
async fn an_admin_sets_and_removes_the_vcpu_limit_of_the_open_edition_only() -> TestResult {
    let f = fixture().await?;
    let url = "/api/v1/org/quotas";
    let unset = f.call(f.admin, "GET", url, None, None).await?;
    assert_eq!(unset.body, json!({"compute_vcpus": null, "version": 0}));
    assert_eq!(unset.etag.as_deref(), Some("\"0\""));
    let eight = json!({"compute_vcpus": 8});
    let set = f
        .call(f.admin, "PUT", url, Some(eight.clone()), Some("\"0\""))
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body, json!({"compute_vcpus": 8, "version": 1}));
    let stale = f
        .call(f.admin, "PUT", url, Some(eight.clone()), Some("\"0\""))
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let raised = f
        .call(
            f.admin,
            "PUT",
            url,
            Some(json!({"compute_vcpus": 16})),
            Some("\"1\""),
        )
        .await?;
    assert_eq!(raised.body["version"], 2);
    let negative = f
        .call(
            f.admin,
            "PUT",
            url,
            Some(json!({"compute_vcpus": -1})),
            None,
        )
        .await?;
    assert_eq!(negative.status, StatusCode::BAD_REQUEST);
    let removed = f
        .call(
            f.admin,
            "PUT",
            url,
            Some(json!({"compute_vcpus": null})),
            None,
        )
        .await?;
    assert_eq!(removed.body, json!({"compute_vcpus": null, "version": 3}));
    // The next limit does not start at 1 again: an `ETag` from before the removal stays stale.
    let old = f
        .call(f.admin, "PUT", url, Some(eight.clone()), Some("\"1\""))
        .await?;
    assert_eq!(old.status, StatusCode::PRECONDITION_FAILED);
    let member = f
        .call(f.member().await?, "PUT", url, Some(eight.clone()), None)
        .await?;
    assert_eq!(member.status, StatusCode::FORBIDDEN, "{}", member.body);
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query("UPDATE organizations SET plan = 'pro'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let paid = f.call(f.admin, "PUT", url, Some(eight), None).await?;
    assert_eq!(paid.status, StatusCode::FORBIDDEN, "{}", paid.body);
    Ok(())
}

async fn second(f: &Fixture, name: &str) -> Result<Answer, Box<dyn Error>> {
    f.call(
        f.admin,
        "POST",
        "/api/v1/org/workspaces",
        Some(json!({ "name": name })),
        None,
    )
    .await
}

#[tokio::test]
async fn the_open_build_takes_one_workspace_and_a_deleted_one_makes_room() -> TestResult {
    let mut f = fixture().await?;
    f.single = true;
    let old = f.create_active("sales").await?;
    let refused = second(&f, "ops").await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(
        f.count("SELECT count(*) FROM workspaces").await?,
        1,
        "the refused create left a row"
    );
    let deleted = f
        .call(f.admin, "DELETE", &path(old), None, Some("\"2\""))
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    f.create_active("ops").await?;
    let restore = format!("{}:restore", path(old));
    let restored = f.call(f.admin, "POST", &restore, None, None).await?;
    assert_eq!(restored.status, StatusCode::CONFLICT, "{}", restored.body);
    Ok(())
}

#[tokio::test]
async fn two_creates_that_race_leave_one_workspace_in_the_open_build() -> TestResult {
    let mut f = fixture().await?;
    f.single = true;
    let (a, b) = tokio::join!(second(&f, "a"), second(&f, "b"));
    let mut statuses = [a?.status, b?.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    assert_eq!(f.count("SELECT count(*) FROM workspaces").await?, 1);
    Ok(())
}

#[tokio::test]
async fn an_install_with_two_workspaces_still_reads_both_in_the_open_build() -> TestResult {
    let mut f = fixture().await?;
    let first = f.create_active("a").await?;
    f.create_active("b").await?;
    f.single = true;
    let listed = f
        .call(f.admin, "GET", "/api/v1/org/workspaces", None, None)
        .await?;
    assert_eq!(names(&listed.body)?, ["a", "b"]);
    let by_id = f.call(f.admin, "GET", &path(first), None, None).await?;
    assert_eq!(by_id.status, StatusCode::OK, "{}", by_id.body);
    assert_eq!(second(&f, "c").await?.status, StatusCode::CONFLICT);
    Ok(())
}

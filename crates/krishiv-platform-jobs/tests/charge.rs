// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a job's cost is charged to, over HTTP on a real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`): its owner
//! team (who may give one, the workspace's default and whether one is required) and its cost tags (declared keys, a
//! merge by key), what a change of them does to the job's version, and the copy that a run keeps.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::jobs::{Jobs, job_entries, mount_jobs};
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_store::cost_tags::{DeclaredKey, declare, declared_for_change};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, TeamId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Allows every request: the module's own rules are under test here.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// Holds every verb on jobs, and `manage` on the workspace when it is an admin's.
struct Holds {
    admin: bool,
}

impl HoldsCheck for Holds {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let in_ws = params
            .iter()
            .any(|(k, v)| k == "ws" && v.starts_with("ws_"));
        let held =
            in_ws && (kind == "job" || (self.admin && (verb, kind) == ("manage", "workspace")));
        Box::pin(async move { Ok(held) })
    }
}

struct World {
    db: TestDb,
    org: Uuid,
    workspace: Uuid,
    /// A person who is in the team `mine` and not in `theirs`.
    asha: Uuid,
    mine: Uuid,
    theirs: Uuid,
}

async fn principal(db: &TestDb, org: Uuid, kind: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let email = (kind == "person").then(|| format!("{name}@example.com"));
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, $3, $4, $4, $5, $5)",
    )
    .bind(org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(email)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, workspace) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let asha = principal(&db, org, "person", "asha").await?;
    let mine = principal(&db, org, "team", "mine").await?;
    let theirs = principal(&db, org, "team", "theirs").await?;
    let world = World {
        db,
        org,
        workspace,
        asha,
        mine,
        theirs,
    };
    world
        .exec(
            "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
            &[org, mine, asha],
        )
        .await?;
    world.declare(&["cost_center", "project"]).await?;
    Ok(world)
}

struct Answer {
    status: StatusCode,
    body: Value,
}

impl World {
    async fn exec(&self, sql: &'static str, ids: &[Uuid]) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        let mut query = sqlx::query(sql);
        for id in ids {
            query = query.bind(*id);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn declare(&self, keys: &[&str]) -> TestResult {
        let keys: Vec<DeclaredKey> = keys
            .iter()
            .map(|key| DeclaredKey {
                key: (*key).to_owned(),
                description: String::new(),
            })
            .collect();
        let mut tx = self.db.store.organization(self.org).await?;
        declared_for_change(&mut tx, self.org).await?;
        declare(&mut tx, self.org, &keys, self.asha).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn setting(&self, key: &str, value: &Value) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        sqlx::query(
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (org_id, workspace_id, key) DO UPDATE SET value = excluded.value",
        )
        .bind(self.org)
        .bind(self.workspace)
        .bind(key)
        .bind(value.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The rows of `sql` as text, `sql` naming no input.
    async fn texts(&self, sql: &'static str) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        let rows = sqlx::query_scalar(sql).fetch_all(&mut *tx).await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Asha's request; as an admin of the workspace when `admin`.
    async fn call(
        &self,
        admin: bool,
        method: &str,
        path: &str,
        if_match: Option<i64>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut entries = job_entries();
        entries.extend(run_entries());
        let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: self.asha,
            }));
        let jobs = Jobs::new(
            self.db.store.clone(),
            Arc::new(Holds { admin }),
            Arc::new(Metrics::new()),
        );
        let app: Router =
            mount_runs(mount_jobs(router, &jobs)?, &jobs)?.finish((), FrameConfig::default())?;
        let ws = WorkspaceId::from_uuid(self.workspace);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/jobs{path}"));
        if let Some(version) = if_match {
            request = request.header(header::IF_MATCH, format!("\"{version}\""));
        }
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        let response = app.oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer { status, body })
    }

    /// Asks for a job of `name` with the fields of `more`.
    async fn create(&self, admin: bool, name: &str, more: Value) -> Result<Answer, Box<dyn Error>> {
        let mut body = json!({
            "name": name,
            "definition": {"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"]}]},
        });
        if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
            body.extend(more);
        }
        self.call(admin, "POST", "", None, Some(body)).await
    }

    /// [`Self::create`], taken.
    async fn created(&self, name: &str, more: Value) -> Result<Value, Box<dyn Error>> {
        let made = self.create(false, name, more).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        Ok(made.body)
    }

    async fn patch(
        &self,
        admin: bool,
        name: &str,
        version: i64,
        body: Value,
    ) -> Result<Answer, Box<dyn Error>> {
        self.call(
            admin,
            "PATCH",
            &format!("/{name}"),
            Some(version),
            Some(body),
        )
        .await
    }

    /// [`Self::patch`], taken; the job after it.
    async fn patched(
        &self,
        name: &str,
        version: i64,
        body: Value,
    ) -> Result<Value, Box<dyn Error>> {
        let changed = self.patch(false, name, version, body).await?;
        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        Ok(changed.body)
    }
}

fn team(id: Uuid) -> String {
    TeamId::from_uuid(id).to_string()
}

/// Asserts a `400` about `field`.
fn assert_field(answer: &Answer, field: &str) {
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    let text = answer.body.to_string();
    assert!(text.contains(&format!("\"{field}\"")), "{field}: {text}");
}

#[tokio::test]
async fn a_member_gives_a_job_to_their_team_and_a_change_makes_no_new_version() -> TestResult {
    let w = world().await?;
    let job = w
        .created("a", json!({"owner_team_id": team(w.mine)}))
        .await?;
    assert_eq!(
        job["owner_team"],
        json!({"id": team(w.mine), "name": "mine"})
    );
    assert_eq!(job["cost_tags"], json!({}));

    // The team it has is no change, and neither is a request that does not name one.
    let same = w
        .patched("a", 1, json!({"owner_team_id": team(w.mine)}))
        .await?;
    assert_eq!(same["version"], 1);

    let none = w.patched("a", 1, json!({"owner_team_id": null})).await?;
    assert_eq!(none["owner_team"], Value::Null);
    assert_eq!(
        (&none["version"], &none["current_version"]),
        (&json!(2), &json!(1))
    );

    let read = w.call(false, "GET", "/a", None, None).await?;
    assert_eq!(read.body, none);
    Ok(())
}

#[tokio::test]
async fn a_team_is_given_by_its_members_and_the_workspaces_admins() -> TestResult {
    let w = world().await?;
    let theirs = json!({"owner_team_id": team(w.theirs)});
    let refused = w.create(false, "a", theirs.clone()).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let taken = w.create(true, "a", theirs.clone()).await?;
    assert_eq!(taken.status, StatusCode::CREATED, "{}", taken.body);

    // Someone outside the team may send back the team that they read, and may take the job from it.
    assert_eq!(w.patched("a", 1, theirs.clone()).await?["version"], 1);
    let moved = w
        .patched("a", 1, json!({"owner_team_id": team(w.mine)}))
        .await?;
    assert_eq!(moved["owner_team"]["name"], "mine");
    let back = w.patch(false, "a", 2, theirs.clone()).await?;
    assert_eq!(back.status, StatusCode::FORBIDDEN, "{}", back.body);
    let back = w.patch(true, "a", 2, theirs).await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    Ok(())
}

#[tokio::test]
async fn what_is_no_team_of_the_organization_is_refused() -> TestResult {
    let w = world().await?;
    let elsewhere = Uuid::new_v4();
    let mut tx = w.db.store.organization(elsewhere).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')")
        .bind(elsewhere)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let foreign = principal(&w.db, elsewhere, "team", "foreign").await?;
    w.created("a", json!({})).await?;
    for bad in [
        team(foreign),
        team(Uuid::new_v4()),
        team(w.asha),
        "mine".to_owned(),
    ] {
        let body = json!({"owner_team_id": bad});
        assert_field(&w.create(true, "b", body.clone()).await?, "owner_team_id");
        assert_field(&w.patch(true, "a", 1, body).await?, "owner_team_id");
    }
    Ok(())
}

#[tokio::test]
async fn a_required_team_comes_from_the_request_or_the_default() -> TestResult {
    let w = world().await?;
    w.created("before", json!({"owner_team_id": null})).await?;
    w.created("owned", json!({"owner_team_id": team(w.mine)}))
        .await?;
    w.setting("owner_team.required", &json!(true)).await?;

    for refused in [
        w.create(false, "a", json!({})).await?,
        w.create(false, "a", json!({"owner_team_id": null})).await?,
        w.patch(false, "owned", 1, json!({"owner_team_id": null}))
            .await?,
    ] {
        assert_field(&refused, "owner_team_id");
        assert_eq!(
            refused.body["error"]["class"],
            "KRISHIV_OWNER_TEAM_REQUIRED"
        );
    }
    // A job that had none before the setting still changes and runs.
    let renamed = w.patched("before", 1, json!({"name": "still"})).await?;
    assert_eq!(renamed["owner_team"], Value::Null);
    let run = w.call(false, "POST", "/still:run", None, None).await?;
    assert!(run.status.is_success(), "{}", run.body);

    // A default needs no membership, and stands in for a team that is taken away.
    w.setting("owner_team.default", &json!(team(w.theirs)))
        .await?;
    let made = w.created("a", json!({})).await?;
    assert_eq!(made["owner_team"]["name"], "theirs");
    let given = w
        .patched("owned", 1, json!({"owner_team_id": null}))
        .await?;
    assert_eq!(given["owner_team"]["name"], "theirs");
    Ok(())
}

#[tokio::test]
async fn a_default_alone_fills_a_create_and_not_a_removal() -> TestResult {
    let w = world().await?;
    w.setting("owner_team.default", &json!(team(w.theirs)))
        .await?;
    let made = w.created("a", json!({"owner_team_id": null})).await?;
    assert_eq!(made["owner_team"]["name"], "theirs");
    let removed = w.patched("a", 1, json!({"owner_team_id": null})).await?;
    assert_eq!(removed["owner_team"], Value::Null);
    // A default that is no longer a team counts as none.
    w.setting("owner_team.default", &json!(team(Uuid::new_v4())))
        .await?;
    assert_eq!(w.created("b", json!({})).await?["owner_team"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn tags_merge_by_key_and_only_declared_keys_are_set() -> TestResult {
    let w = world().await?;
    let job = w
        .created(
            "a",
            json!({"cost_tags": {"cost_center": "42", "project": "x"}}),
        )
        .await?;
    assert_eq!(
        job["cost_tags"],
        json!({"cost_center": "42", "project": "x"})
    );
    let job = w
        .patched("a", 1, json!({"cost_tags": {"project": "y"}}))
        .await?;
    assert_eq!(
        job["cost_tags"],
        json!({"cost_center": "42", "project": "y"})
    );
    assert_eq!(
        (&job["version"], &job["current_version"]),
        (&json!(2), &json!(1))
    );
    for same in [json!({}), json!({"project": "y"})] {
        let job = w.patched("a", 2, json!({"cost_tags": same})).await?;
        assert_eq!(job["version"], 2);
    }

    let unknown = json!({"cost_tags": {"colour": "red"}});
    assert_field(
        &w.create(false, "b", unknown.clone()).await?,
        "cost_tags.colour",
    );
    assert_field(&w.patch(false, "a", 2, unknown).await?, "cost_tags.colour");
    for bad in [String::new(), "x".repeat(129), "a\nb".to_owned()] {
        let body = json!({"cost_tags": {"project": bad}});
        assert_field(&w.patch(false, "a", 2, body).await?, "cost_tags.project");
    }

    // A key that is no longer declared stays, can be taken away, and cannot be set.
    w.declare(&["cost_center"]).await?;
    let job = w
        .patched("a", 2, json!({"cost_tags": {"cost_center": "43"}}))
        .await?;
    assert_eq!(
        job["cost_tags"],
        json!({"cost_center": "43", "project": "y"})
    );
    let again = json!({"cost_tags": {"project": "z"}});
    assert_field(&w.patch(false, "a", 3, again).await?, "cost_tags.project");
    let job = w
        .patched("a", 3, json!({"cost_tags": {"project": null}}))
        .await?;
    assert_eq!(job["cost_tags"], json!({"cost_center": "43"}));
    Ok(())
}

#[tokio::test]
async fn a_value_that_a_job_sets_is_admitted_for_every_open_month() -> TestResult {
    let w = world().await?;
    w.exec(
        "INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, state, declared_keys, input) \
         VALUES ($1, $2, 'c', 'm', '2026-01-31T23:00:00Z', 'provisional', '{}', NULL), \
                ($1, $2, 'c', 'm', '2026-02-01T00:00:00Z', 'final', '{}', '{}')",
        &[w.org, w.workspace],
    )
    .await?;
    w.created("a", json!({"cost_tags": {"project": "x"}}))
        .await?;
    let admitted = w
        .texts(
            "SELECT concat_ws(' ', key, value, source, counted, \
                              CASE WHEN month = date_trunc('month', now() AT TIME ZONE 'UTC')::date \
                                   THEN 'now' ELSE month::text END) \
             FROM cost_tag_values ORDER BY month",
        )
        .await?;
    assert_eq!(
        admitted,
        ["project x object f 2026-01-01", "project x object f now"]
    );
    // A refused create admits nothing.
    let refused = json!({"owner_team_id": team(w.theirs), "cost_tags": {"project": "z"}});
    let refused = w.create(false, "b", refused).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let left = w
        .texts("SELECT value FROM cost_tag_values WHERE value = 'z'")
        .await?;
    assert!(left.is_empty(), "{left:?}");
    Ok(())
}

#[tokio::test]
async fn a_run_keeps_the_team_and_tags_that_its_job_had() -> TestResult {
    let w = world().await?;
    let more = json!({"owner_team_id": team(w.mine), "cost_tags": {"project": "x"}});
    w.created("a", more).await?;
    let run = w.call(false, "POST", "/a:run", None, None).await?;
    assert!(run.status.is_success(), "{}", run.body);
    let change = json!({"owner_team_id": null, "cost_tags": {"project": "y"}});
    w.patched("a", 1, change).await?;
    let run = w.call(false, "POST", "/a:run", None, None).await?;
    assert!(run.status.is_success(), "{}", run.body);
    let runs = w
        .texts(
            "SELECT concat_ws(' ', coalesce(p.name, 'none'), r.cost_tags ->> 'project') \
             FROM runs r LEFT JOIN principals p ON p.org_id = r.org_id AND p.id = r.owner_team_id \
             ORDER BY r.queued_at",
        )
        .await?;
    assert_eq!(runs, ["mine x", "none y"]);
    Ok(())
}

#[tokio::test]
async fn the_audit_record_of_a_job_shows_a_change_of_its_team_and_tags() -> TestResult {
    let w = world().await?;
    let made = json!({"owner_team_id": team(w.mine), "cost_tags": {"project": "x"}});
    w.created("a", made).await?;
    let both = json!({"owner_team_id": null, "cost_tags": {"project": "y"}});
    w.patched("a", 1, both.clone()).await?;
    // The same again changes nothing and leaves no record.
    w.patched("a", 2, both).await?;
    w.patched("a", 2, json!({"cost_tags": {"project": null}}))
        .await?;

    let mut conn = w.db.connect_admin().await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT changes::text FROM audit_records WHERE workspace_id = $1 AND action IN ('job.create', 'job.update') \
         ORDER BY at, insert_order",
    )
    .bind(w.workspace)
    .fetch_all(&mut conn)
    .await?;
    let mut found = Vec::new();
    for row in &rows {
        let mut changes: Vec<Value> = serde_json::from_str(row)?;
        // The tags are JSON in a text, whose spaces are not a promise.
        for change in &mut changes {
            if change["field"] == "cost_tags" {
                for side in ["before", "after"] {
                    if let Some(text) = change[side].as_str() {
                        change[side] = serde_json::from_str(text)?;
                    }
                }
            }
        }
        found.push(changes);
    }
    assert_eq!(
        json!(found),
        json!([
            [
                {"field": "owner_team_id", "before": null, "after": team(w.mine)},
                {"field": "cost_tags", "before": null, "after": {"project": "x"}},
            ],
            [
                {"field": "owner_team_id", "before": team(w.mine), "after": null},
                {"field": "cost_tags", "before": {"project": "x"}, "after": {"project": "y"}},
            ],
            [{"field": "cost_tags", "before": {"project": "y"}, "after": {}}],
        ])
    );
    Ok(())
}

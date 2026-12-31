// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The budgets' routes through the frame on a real Postgres. The gate lets every caller through here; who may call is
//! the route table's, checked on the entries.

use std::error::Error;
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, Caller, Credential, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_cost::budgets::{self, Budgets};
use krishiv_platform_cost::watch::{BudgetWatch, Key, Sizes};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{BudgetId, ComputeId, PlatformId, TeamId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Lets every call through; `admin` is the one person who holds `manage`.
struct Gate {
    admin: Uuid,
}

impl AccessCheck for Gate {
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

impl HoldsCheck for Gate {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move { Ok(caller.principal_id == self.admin) })
    }
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

impl Answer {
    /// The fields that a `400` names.
    fn refused(&self) -> Vec<&str> {
        assert_eq!(self.status, StatusCode::BAD_REQUEST, "{}", self.body);
        self.body
            .pointer("/error/details")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|f| f["field"].as_str())
            .collect()
    }
}

/// An organization with an admin, a member who is in one team, and a workspace with two computes.
struct Fixture {
    db: TestDb,
    org: Uuid,
    workspace: Uuid,
    admin: Uuid,
    member: Uuid,
    team: Uuid,
    other_team: Uuid,
    compute: Uuid,
    registered: Uuid,
    rates: bool,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let id = Uuid::new_v4;
        let f = Self {
            db: TestDb::new().await?,
            org: id(),
            workspace: id(),
            admin: id(),
            member: id(),
            team: id(),
            other_team: id(),
            compute: id(),
            registered: id(),
            rates: false,
        };
        let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(f.org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'o')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'o', 'local')",
        )
        .bind(f.org)
        .bind(f.workspace)
        .execute(&mut *tx)
        .await?;
        for (id, kind, name, email) in [
            (f.admin, "person", "a", Some("a@x")),
            (f.member, "person", "m", Some("m@x")),
            (f.team, "team", "data", None),
            (f.other_team, "team", "ops", None),
        ] {
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 VALUES ($1, $2, $3, $4, $4, $5, $5)",
            )
            .bind(f.org)
            .bind(id)
            .bind(kind)
            .bind(name)
            .bind(email)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
            .bind(f.org)
            .bind(f.team)
            .bind(f.member)
            .execute(&mut *tx)
            .await?;
        for (id, name, backend, url, label) in [
            (f.compute, "etl", "local", None, "a"),
            (
                f.registered,
                "far",
                "registered",
                Some("sc://far:15002/;use_ssl=true"),
                "b",
            ),
        ] {
            sqlx::query(
                "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                 backend, spark_version, owner_principal, created_by, url) \
                 VALUES ($1, $2, $3, $4, $4, repeat($5, 26), 'sql', 'S', 'interactive', $6, '4.2', $7, $7, $8)",
            )
            .bind(f.org)
            .bind(f.workspace)
            .bind(id)
            .bind(name)
            .bind(label)
            .bind(backend)
            .bind(f.admin)
            .bind(url)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(f)
    }

    fn sizes(&self) -> Sizes {
        Sizes {
            cores: [("S".to_owned(), 4)].into(),
            rates: self
                .rates
                .then(|| ("S".to_owned(), 10))
                .into_iter()
                .collect(),
            steps: Vec::new(),
        }
    }

    /// Calls `path` below the workspace's budgets on 2026-12-10.
    async fn call(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        body: Option<Value>,
        if_match: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let caller = Caller {
            org_id: self.org,
            principal_id: who,
        };
        let gate = Arc::new(Gate { admin: self.admin });
        let clock = Arc::new(ManualClock::at("2026-12-10T12:00:00Z".parse()?));
        let resource = Budgets::new(
            self.db.store.clone(),
            clock.clone(),
            gate.clone(),
            self.sizes(),
        );
        let table = RouteTable::new(budgets::entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(gate)
            .idempotency(Idempotency::new(self.db.store.clone(), clock))
            .authenticate(Extension(caller));
        let app = budgets::mount(router, &resource)
            .and_then(|r| r.finish(self.db.store.clone(), FrameConfig::default()))
            .map_err(|e| format!("{e:?}"))?;
        let ws = WorkspaceId::from_uuid(self.workspace);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/budgets{path}"))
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
        let response = app.oneshot(request).await?;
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

    async fn create(&self, body: Value) -> Result<Answer, Box<dyn Error>> {
        self.call(self.admin, "POST", "", Some(body), None).await
    }

    /// Creates a budget of 100 core-hours and answers its path.
    async fn made(&self, name: &str, scope: Value) -> Result<String, Box<dyn Error>> {
        let body = json!({ "name": name, "scope": scope, "unit": "core_hours", "amount": 100 });
        let made = self.create(body).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        Ok(format!("/{}", made.body["id"].as_str().ok_or("an id")?))
    }

    async fn names(&self, who: Uuid, query: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let list = self.call(who, "GET", query, None, None).await?;
        assert_eq!(list.status, StatusCode::OK, "{}", list.body);
        Ok(list.body["items"]
            .as_array()
            .ok_or("items")?
            .iter()
            .filter_map(|b| b["name"].as_str().map(str::to_owned))
            .collect())
    }

    /// The workspace's audit records of changes that were made: the action and its changes.
    async fn records(&self) -> Result<Vec<(String, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT action, changes::text FROM audit_records WHERE outcome = 'allowed' ORDER BY insert_order")
                .fetch_all(&mut *tx)
                .await?;
        rows.into_iter()
            .map(|(action, changes)| Ok((action, serde_json::from_str(&changes)?)))
            .collect()
    }
}

fn team(id: Uuid) -> Value {
    json!({ "kind": "team", "id": TeamId::from_uuid(id).to_string() })
}

fn compute(id: Uuid) -> Value {
    json!({ "kind": "compute", "id": ComputeId::from_uuid(id).to_string() })
}

#[test]
fn a_member_reads_and_an_admin_changes() {
    for entry in budgets::entries() {
        let verb = if entry.method == krishiv_platform_api::Method::Get {
            "use"
        } else {
            "manage"
        };
        assert!(
            matches!(
                entry.credential,
                Credential::Needs { verb: v, resource_kind: "workspace" } if v == verb
            ),
            "{} needs {verb} on the workspace",
            entry.path
        );
    }
}

#[tokio::test]
async fn a_budget_is_made_read_changed_deleted_and_recorded() -> TestResult {
    let f = Fixture::new().await?;
    let path = f.made("  Data team ", team(f.team)).await?;
    let read = f.call(f.admin, "GET", &path, None, None).await?;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.etag.as_deref(), Some("\"1\""));
    assert_eq!(read.body["name"], "Data team");
    assert_eq!(read.body["scope"], team(f.team));
    assert_eq!(read.body["scope_name"], "data");
    assert_eq!(read.body["scope_state"], "active");
    assert_eq!(read.body["thresholds"], json!([50, 80, 100]));
    assert_eq!(read.body["forecast"], true);
    assert_eq!(read.body["on_exceeded"], "alert");
    assert_eq!(read.body["include_jobs"], false);

    let same = json!({ "name": "Data team", "thresholds": [100, 50, 80] });
    let same = f.call(f.admin, "PATCH", &path, Some(same), None).await?;
    assert_eq!(same.etag.as_deref(), Some("\"1\""), "nothing has changed");

    let change = json!({ "amount": 250, "anomaly": false });
    let changed = f
        .call(f.admin, "PATCH", &path, Some(change.clone()), Some("\"1\""))
        .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.etag.as_deref(), Some("\"2\""));
    assert_eq!(changed.body["amount"], 250);
    for (method, body) in [("PATCH", Some(change)), ("DELETE", None)] {
        let stale = f.call(f.admin, method, &path, body, Some("\"1\"")).await?;
        assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED, "{method}");
    }
    let gone = f
        .call(f.admin, "DELETE", &path, None, Some("\"2\""))
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);
    let read = f.call(f.admin, "GET", &path, None, None).await?;
    assert_eq!(read.status, StatusCode::NOT_FOUND);

    let records = f.records().await?;
    let actions: Vec<&str> = records.iter().map(|(action, _)| action.as_str()).collect();
    assert_eq!(actions, ["budget.create", "budget.update", "budget.delete"]);
    let update = records[1].1.to_string();
    assert!(
        update.contains("amount") && update.contains("anomaly"),
        "{update}"
    );
    assert!(
        !update.contains("thresholds"),
        "only what changed: {update}"
    );
    Ok(())
}

#[tokio::test]
async fn a_workspaces_and_a_computes_budget_can_be_set_to_stop_queries() -> TestResult {
    let f = Fixture::new().await?;
    for (name, scope) in [
        ("all", json!({ "kind": "workspace" })),
        ("etl", compute(f.compute)),
    ] {
        let path = f.made(name, scope).await?;
        let change = json!({ "on_exceeded": "cancel_queries" });
        let changed = f.call(f.admin, "PATCH", &path, Some(change), None).await?;
        assert_eq!(changed.status, StatusCode::OK, "{name}: {}", changed.body);
        assert_eq!(changed.body["on_exceeded"], "cancel_queries");
    }
    let records = f.records().await?;
    let updates: Vec<String> = records
        .iter()
        .filter(|(action, _)| action == "budget.update")
        .map(|(_, record)| record.to_string())
        .collect();
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|u| u.contains("on_exceeded")));
    Ok(())
}

#[tokio::test]
async fn a_member_sees_the_budgets_of_their_teams_only() -> TestResult {
    let f = Fixture::new().await?;
    let all = f.made("all", json!({ "kind": "workspace" })).await?;
    let own = f.made("own", team(f.team)).await?;
    f.made("theirs", team(f.other_team)).await?;
    assert_eq!(f.names(f.admin, "").await?, ["all", "own", "theirs"]);
    assert_eq!(f.names(f.member, "").await?, ["own"]);
    for (path, suffix, expected) in [
        (&own, "", StatusCode::OK),
        (&own, "/status", StatusCode::OK),
        (&all, "", StatusCode::NOT_FOUND),
        (&all, "/status", StatusCode::NOT_FOUND),
    ] {
        let path = format!("{path}{suffix}");
        let read = f.call(f.member, "GET", &path, None, None).await?;
        assert_eq!(read.status, expected, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn the_list_goes_on_where_its_page_ended() -> TestResult {
    let f = Fixture::new().await?;
    for name in ["c", "a", "b"] {
        f.made(name, json!({ "kind": "workspace" })).await?;
    }
    let first = f.call(f.admin, "GET", "?page_size=2", None, None).await?;
    let token = first.body["next_page_token"].as_str().ok_or("a token")?;
    assert_eq!(first.body["items"].as_array().map(Vec::len), Some(2));
    let rest = format!("?page_size=2&page_token={token}");
    assert_eq!(f.names(f.admin, &rest).await?, ["c"]);
    let last = f.call(f.admin, "GET", &rest, None, None).await?;
    assert_eq!(last.body["next_page_token"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn what_cannot_work_is_refused_with_its_field() -> TestResult {
    let mut f = Fixture::new().await?;
    let with = |field: &str, value: Value| {
        let mut body = json!({
            "name": "n", "scope": { "kind": "workspace" }, "unit": "core_hours", "amount": 100
        });
        body[field] = value;
        body
    };
    let stranger = Uuid::new_v4();
    let tag = |key: &str, value: &str| json!({ "kind": "tag", "key": key, "value": value });
    for (field, value, named) in [
        ("name", json!(" "), "name"),
        ("amount", json!(0), "amount"),
        ("amount", json!(5_000_000_001_i64), "amount"),
        ("thresholds", json!([]), "thresholds"),
        ("thresholds", json!([80, 80]), "thresholds"),
        ("thresholds", json!([0]), "thresholds"),
        ("thresholds", json!([1, 2, 3, 4, 5, 6]), "thresholds"),
        ("destination_ids", json!(["x"]), "destination_ids"),
        ("include_jobs", json!(true), "include_jobs"),
        ("unit", json!("cost"), "unit"),
        ("scope", team(stranger), "scope.id"),
        ("scope", team(f.member), "scope.id"),
        ("scope", compute(stranger), "scope.id"),
        ("scope", compute(f.registered), "scope.id"),
        (
            "scope",
            json!({ "kind": "job", "id": "job_x" }),
            "scope.kind",
        ),
        ("scope", tag("project", "x"), "scope.key"),
        ("scope", tag("query_tag", ""), "scope.value"),
        ("scope", json!({ "kind": "team" }), "scope.id"),
        (
            "scope",
            json!({ "kind": "workspace", "id": "x" }),
            "scope.id",
        ),
        (
            "scope",
            json!({ "kind": "tag", "key": "query_tag" }),
            "scope.value",
        ),
    ] {
        let answer = f.create(with(field, value.clone())).await?;
        assert_eq!(answer.refused(), [named], "{field} = {value}");
    }
    let tag = json!({
        "name": "tag", "scope": { "kind": "tag", "key": "query_tag", "value": "data" }, "unit": "core_hours",
        "amount": 100
    });
    let mut teams = tag.clone();
    teams["name"] = "team".into();
    teams["scope"] = team(f.team);
    for budget in [&tag, &teams] {
        let mut stops = budget.clone();
        stops["on_exceeded"] = "cancel_queries".into();
        assert_eq!(f.create(stops).await?.refused(), ["on_exceeded"]);
    }
    let both = json!({
        "name": " ", "scope": { "kind": "team" }, "unit": "core_hours", "amount": 0
    });
    let answer = f.create(both).await?;
    assert_eq!(answer.refused(), ["name", "amount", "scope.id"]);
    assert!(f.records().await?.is_empty(), "nothing was made");

    for budget in [tag, teams] {
        let made = f.create(budget).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let path = format!("/{}", made.body["id"].as_str().ok_or("an id")?);
        for (body, named) in [
            (json!({ "on_exceeded": "cancel_queries" }), "on_exceeded"),
            (json!({ "include_jobs": true }), "include_jobs"),
        ] {
            let answer = f.call(f.admin, "PATCH", &path, Some(body), None).await?;
            assert_eq!(answer.refused(), [named]);
        }
    }

    f.rates = true;
    let cost = f.create(with("unit", json!("cost"))).await?;
    assert_eq!(cost.status, StatusCode::CREATED, "every size has a rate");
    let path = format!("/{}", cost.body["id"].as_str().ok_or("an id")?);
    let twice = f.create(with("unit", json!("core_hours"))).await?;
    assert_eq!(twice.status, StatusCode::CONFLICT, "the name is taken");
    for body in [
        json!({ "unit": "core_hours" }),
        json!({ "scope": { "kind": "workspace" } }),
        json!({ "amount": null }),
    ] {
        let answer = f
            .call(f.admin, "PATCH", &path, Some(body.clone()), None)
            .await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{body}");
    }
    Ok(())
}

#[tokio::test]
async fn a_budget_outlives_its_compute() -> TestResult {
    let f = Fixture::new().await?;
    let path = f.made("etl", compute(f.compute)).await?;
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query("UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE id = $1")
        .bind(f.compute)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let read = f.call(f.admin, "GET", &path, None, None).await?;
    assert_eq!(read.body["scope_state"], "deleted");
    assert_eq!(read.body["scope_name"], Value::Null);
    assert_eq!(read.body["scope"], compute(f.compute));
    Ok(())
}

#[tokio::test]
async fn the_status_says_what_the_job_says() -> TestResult {
    let f = Fixture::new().await?;
    let path = f.made("all", json!({ "kind": "workspace" })).await?;
    let id: BudgetId = path.trim_start_matches('/').parse()?;
    let key = Key {
        org: f.org,
        workspace: f.workspace,
        id: id.as_uuid(),
    };
    // 4 cores for 21 hours, 10 of them final: 84 and 40 of 100.
    let hour = 3_600_000_000_i64;
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query(
        "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
         quantity_us, final_us) VALUES ($1, $2, 'workspace', '', '2026-12-09', 'S', 4, $3, $4)",
    )
    .bind(f.org)
    .bind(f.workspace)
    .bind(21 * hour)
    .bind(10 * hour)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let job = BudgetWatch::new(f.db.store.clone(), f.sizes());
    assert_eq!(job.evaluate_one(key, "2026-12-10".parse()?).await?, 1);

    let status = f
        .call(f.admin, "GET", &format!("{path}/status"), None, None)
        .await?;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    let body = &status.body;
    assert_eq!(body["month"], "2026-12");
    assert_eq!(body["state"], "ok");
    assert_eq!(
        (&body["spent"], &body["spent_final"]),
        (&json!(84), &json!(40))
    );
    let alerts: Vec<(&Value, &Value)> = body["alerts"]
        .as_array()
        .ok_or("alerts")?
        .iter()
        .map(|a| (&a["threshold"], &a["sent"]))
        .collect();
    assert_eq!(
        alerts,
        [(&json!(80), &json!(true)), (&json!(50), &json!(false))]
    );
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_budget_ends_its_stop() -> TestResult {
    let f = Fixture::new().await?;
    let hour = 3_600_000_000_i64;
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    // 4 cores for 30 hours: 120 of 100.
    sqlx::query(
        "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
         quantity_us, final_us) VALUES ($1, $2, 'workspace', '', '2026-12-09', 'S', 4, $3, 0)",
    )
    .bind(f.org)
    .bind(f.workspace)
    .bind(30 * hour)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let job = BudgetWatch::new(f.db.store.clone(), f.sizes());

    for (name, method, change, reason) in [
        (
            "raised",
            "PATCH",
            Some(json!({ "amount": 500 })),
            "budget_changed",
        ),
        (
            "alert",
            "PATCH",
            Some(json!({ "on_exceeded": "alert" })),
            "budget_changed",
        ),
        ("deleted", "DELETE", None, "budget_deleted"),
    ] {
        let path = f.made(name, json!({ "kind": "workspace" })).await?;
        let id: BudgetId = path.trim_start_matches('/').parse()?;
        let key = Key {
            org: f.org,
            workspace: f.workspace,
            id: id.as_uuid(),
        };
        let status = format!("{path}/status");
        let stops = json!({ "on_exceeded": "cancel_queries" });
        let on = f.call(f.admin, "PATCH", &path, Some(stops), None).await?;
        assert_eq!(on.status, StatusCode::OK, "{}", on.body);
        job.evaluate_one(key, "2026-12-10".parse()?).await?;
        let read = f.call(f.admin, "GET", &status, None, None).await?;
        assert!(
            read.body["stopping_since"].is_null(),
            "not confirmed: {}",
            read.body
        );

        let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
        sqlx::query(
            "UPDATE budget_stops SET over_since = over_since - interval '5 minutes', cancelled = 2 \
             WHERE budget_id = $1",
        )
        .bind(key.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        job.evaluate_one(key, "2026-12-10".parse()?).await?;
        let read = f.call(f.admin, "GET", &status, None, None).await?;
        assert!(
            read.body["stopping_since"].is_string(),
            "{name}: {}",
            read.body
        );
        assert_eq!(read.body["cancelled"], 2);
        assert_eq!(read.body["without_statement"], 0);
        assert_eq!(read.body["no_progress"], json!([]));

        // Another field leaves it alone.
        let other = json!({ "anomaly": false });
        let kept = f.call(f.admin, "PATCH", &path, Some(other), None).await?;
        assert_eq!(kept.status, StatusCode::OK, "{name}: {}", kept.body);
        let read = f.call(f.admin, "GET", &status, None, None).await?;
        assert!(
            read.body["stopping_since"].is_string(),
            "{name}: {}",
            read.body
        );

        // A stop that no evaluation has confirmed again in time stops nothing, and keeps what it did.
        for (valid, stopping) in [("-1 second", false), ("10 minutes", true)] {
            let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
            sqlx::query("UPDATE budget_stops SET valid_until = now() + $2::text::interval WHERE budget_id = $1")
                .bind(key.id)
                .bind(valid)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            let read = f.call(f.admin, "GET", &status, None, None).await?;
            assert_eq!(
                read.body["stopping_since"].is_string(),
                stopping,
                "{name}: {}",
                read.body
            );
            assert_eq!(read.body["cancelled"], 2);
        }

        let done = f.call(f.admin, method, &path, change, None).await?;
        assert!(done.status.is_success(), "{name}: {}", done.body);
        let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
        let (left, ended, actor): (i64, String, String) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM budget_stops WHERE budget_id = $1), data->>'reason', actor::text \
             FROM outbox WHERE subject_type = 'budget' AND subject_id = $1 AND type = 'budget.stop_ended'",
        )
        .bind(key.id)
        .fetch_one(&mut *tx)
        .await?;
        drop(tx);
        assert_eq!((left, ended.as_str()), (0, reason), "{name}");
        assert!(actor.contains("principal"), "{name}: {actor}");
        if method == "PATCH" {
            let read = f.call(f.admin, "GET", &status, None, None).await?;
            assert!(read.body["stopping_since"].is_null());
            assert_eq!(read.body["cancelled"], 2, "what it did this month stays");
        }
    }
    Ok(())
}

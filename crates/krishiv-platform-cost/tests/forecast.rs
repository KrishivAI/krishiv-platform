// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The expected cost of a workspace's month, through the frame on a real Postgres, next to a budget of the same
//! workspace. The gate lets every caller through; who may call is the route table's, checked on the entry.

use std::error::Error;
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, Caller, Credential, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::forecast::FORECAST;
use krishiv_platform_cost::watch::Sizes;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const HOUR: i64 = 3_600_000_000;

struct Gate;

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
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// A workspace and its admin. Size `S` costs 10 an hour; no other size has a rate.
struct Fixture {
    db: TestDb,
    org: Uuid,
    workspace: Uuid,
    admin: Uuid,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let f = Self {
            db: TestDb::new().await?,
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            admin: Uuid::new_v4(),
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
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
        )
        .bind(f.org)
        .bind(f.admin)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(f)
    }

    /// The workspace ran a machine of `size` for `hours` on `day`.
    async fn ran(&self, day: &str, size: &str, hours: i64) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.workspace).await?;
        sqlx::query(
            "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
             quantity_us, final_us) VALUES ($1, $2, 'workspace', '', $3::text::date, $4, 4, $5, 0)",
        )
        .bind(self.org)
        .bind(self.workspace)
        .bind(day)
        .bind(size)
        .bind(hours * HOUR)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Calls `path` below the workspace at noon of `today`.
    async fn call(
        &self,
        today: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let clock = Arc::new(ManualClock::at(format!("{today}T12:00:00Z").parse()?));
        let sizes = Sizes {
            cores: [("S".to_owned(), 4)].into(),
            rates: [("S".to_owned(), 10)].into(),
            steps: Vec::new(),
        };
        let resource = Budgets::new(self.db.store.clone(), clock.clone(), Arc::new(Gate), sizes);
        let table =
            RouteTable::new(krishiv_platform_cost::entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Gate))
            .idempotency(Idempotency::new(self.db.store.clone(), clock))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: self.admin,
            }));
        let app = krishiv_platform_cost::mount(router, &resource)
            .and_then(|r| r.finish(self.db.store.clone(), FrameConfig::default()))
            .map_err(|e| format!("{e:?}"))?;
        let ws = WorkspaceId::from_uuid(self.workspace);
        let request = Request::builder()
            .uri(format!("/api/v1/w/{ws}{path}"))
            .header("authorization", "Bearer test");
        let request = match body {
            Some(body) => request
                .method("POST")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        let response = app.oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn forecast(&self, today: &str) -> Result<Value, Box<dyn Error>> {
        let (status, body) = self.call(today, "/usage/forecast", None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body)
    }

    /// The path of the status of a new budget of the whole workspace in cost.
    async fn budget(&self, today: &str) -> Result<String, Box<dyn Error>> {
        let body = json!({
            "name": "all", "scope": { "kind": "workspace" }, "unit": "cost", "amount": 1_000_000
        });
        let (status, body) = self.call(today, "/budgets", Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["id"].as_str().ok_or("an id")?;
        Ok(format!("/budgets/{id}/status"))
    }
}

#[test]
fn only_an_admin_may_ask() {
    assert!(matches!(
        FORECAST.credential,
        Credential::Needs {
            verb: "manage",
            resource_kind: "workspace"
        }
    ));
}

#[tokio::test]
async fn it_says_what_a_budget_of_the_workspace_says() -> TestResult {
    let f = Fixture::new().await?;
    // The first metered day is not counted as a full one. The 6th had no usage and counts as 0.
    for (day, hours) in [
        ("2026-11-30", 9),
        ("2026-12-01", 5),
        ("2026-12-02", 5),
        ("2026-12-03", 1),
        ("2026-12-04", 2),
        ("2026-12-05", 3),
        ("2026-12-07", 4),
        ("2026-12-08", 6),
        ("2026-12-09", 7),
        ("2026-12-10", 2),
    ] {
        f.ran(day, "S", hours).await?;
    }
    let status = f.budget("2026-12-10").await?;
    // 35 hours at 10; the last seven days had 1, 2, 3, 0, 4, 6 and 7 hours, so a day is 30, and 21 are left.
    assert_eq!(
        f.forecast("2026-12-10").await?,
        json!({
            "month": "2026-12", "spent": 350, "expected": 980, "pace_days": 7, "reason": null,
            "cost_missing_sizes": [],
            "currency": null
        })
    );
    for today in ["2026-12-03", "2026-12-04", "2026-12-10", "2026-12-31"] {
        let (_, budget) = f.call(today, &status, None).await?;
        let page = f.forecast(today).await?;
        assert_eq!(
            (&page["spent"], &page["expected"]),
            (&budget["spent"], &budget["forecast"]),
            "{today}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn it_says_why_there_is_none() -> TestResult {
    let f = Fixture::new().await?;
    let why = |body: &Value| {
        assert_eq!(
            (&body["expected"], &body["pace_days"]),
            (&Value::Null, &Value::Null)
        );
        (body["reason"].clone(), body["spent"].clone())
    };
    // Nothing ran yet.
    let none = f.forecast("2026-12-10").await?;
    assert_eq!(why(&none), (json!("too_little_history"), json!(0)));

    f.ran("2026-12-07", "S", 1).await?;
    // Two full days after the first metered one, then three.
    let two = f.forecast("2026-12-10").await?;
    assert_eq!(why(&two), (json!("too_little_history"), json!(10)));
    let three = f.forecast("2026-12-11").await?;
    assert_eq!(
        (&three["expected"], &three["pace_days"]),
        (&json!(10), &json!(3))
    );

    let young = f.forecast("2027-01-03").await?;
    assert_eq!(why(&young), (json!("month_too_young"), json!(0)));
    Ok(())
}

#[tokio::test]
async fn a_size_without_a_rate_is_named_and_leaves_no_amount() -> TestResult {
    let f = Fixture::new().await?;
    f.ran("2026-11-30", "S", 1).await?;
    f.ran("2026-12-02", "XL", 1).await?;
    // Also on a day on which the month is too young.
    for today in ["2026-12-03", "2026-12-10"] {
        let body = f.forecast(today).await?;
        assert_eq!(
            body,
            json!({
                "month": "2026-12", "spent": null, "expected": null, "pace_days": null, "reason": "no_rate",
                "cost_missing_sizes": ["XL"],
                "currency": null
            })
        );
    }
    // A month later it only shortens the history.
    let later = f.forecast("2027-01-10").await?;
    assert_eq!(
        (&later["reason"], &later["cost_missing_sizes"]),
        (&Value::Null, &json!([]))
    );
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The failure causes by week over HTTP on a real Postgres (FD-2; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): which
//! ends count as failures; explained, unexplained and undiagnosed; only the diagnosis of exactly the row counts;
//! weeks split at Monday 00:00 UTC; only the asked workspace; the classes of unexplained failures; weeks without
//! kept history are left out; the refusals.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_records::rule_coverage::{
    RuleCoverageReport, TOP_UNEXPLAINED, mount_rule_coverage, rule_coverage_entries,
};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, WorkspaceId};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Now, always in the current week.
const THIS_WEEK: &str = "date_trunc('second', now())";
/// The last second of the week before, a Sunday (at most 7 days ago, so it has a partition).
const LAST_WEEK: &str = "date_trunc('week', now(), 'UTC') - interval '1 second'";

struct Fixture {
    db: TestDb,
    admin: PgConnection,
    org: Uuid,
    ws: Uuid,
    other: Uuid,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        for (id, label) in [(ws, "wa"), (other, "wb")] {
            sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
                .bind(label)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ($1, $2, $3, $3, $3, 'local')",
            )
            .bind(org)
            .bind(id)
            .bind(label)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let admin = db.connect_admin().await?;
        Ok(Self {
            db,
            admin,
            org,
            ws,
            other,
        })
    }

    /// An end of query `query` in `ws` at the SQL time `at`, and its diagnosis when `cause` is given; answers the
    /// row's `insert_order`.
    async fn end(
        &mut self,
        ws: Uuid,
        query: &str,
        at: &'static str,
        state: &str,
        class: Option<&str>,
        cause: Option<&str>,
    ) -> Result<i64, Box<dyn Error>> {
        let order: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, error_class, statement_class, statement_text, ended_by) \
             VALUES ($1, $2, 'c', 's', $3, {at}, 'm', $4, $5, 'READ', 'SELECT secret_word', 'platform') \
             RETURNING insert_order"
        )))
        .bind(self.org)
        .bind(ws)
        .bind(query)
        .bind(state)
        .bind(class)
        .fetch_one(&mut self.admin)
        .await?;
        if let Some(cause) = cause {
            self.diagnosis(ws, query, order, cause).await?;
        }
        Ok(order)
    }

    /// A diagnosis with `cause` of query `query`'s row, of the history order `order`.
    async fn diagnosis(&mut self, ws: Uuid, query: &str, order: i64, cause: &str) -> TestResult {
        sqlx::query(
            "INSERT INTO query_diagnoses (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             history_order, cause, rule, rules_version, facts) \
             SELECT org_id, workspace_id, compute_id, session_id, query_id, ended_at, $4, $5, 'r', 1, '{}' \
             FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3",
        )
        .bind(self.org)
        .bind(ws)
        .bind(query)
        .bind(order)
        .bind(cause)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// Keeps `ws`'s query history for `days` days.
    async fn keep(&mut self, days: i32) -> TestResult {
        sqlx::query(
            "INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
             VALUES ($1, $2, 'history', $3, 't')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(days)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// Keeps every record of the organization (a legal hold).
    async fn hold(&mut self) -> TestResult {
        sqlx::query(
            "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ($1, gen_random_uuid(), 'r', 't')",
        )
        .bind(self.org)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    fn app(&self, signed_in: bool) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(rule_coverage_entries()).map_err(|p| format!("{p:?}"))?;
        let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(Allow));
        if signed_in {
            router = router.authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: Uuid::new_v4(),
            }));
        }
        let report = RuleCoverageReport::new(self.db.store.clone());
        Ok(mount_rule_coverage(router, &report)?.finish((), FrameConfig::default())?)
    }

    async fn get(&self, ws: Uuid, query: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        get(&self.app(true)?, &uri(ws, query)).await
    }
}

/// The access check has its own tests: every caller may.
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

fn uri(ws: Uuid, query: &str) -> String {
    format!(
        "/api/v1/w/{}/failure-causes{query}",
        WorkspaceId::from_uuid(ws)
    )
}

async fn get(app: &Router, uri: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder().uri(uri).body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

/// A week's counts: failures, explained, unexplained, undiagnosed.
fn counts(week: &Value) -> [i64; 4] {
    ["failures", "explained", "unexplained", "undiagnosed"].map(|k| week[k].as_i64().unwrap_or(-1))
}

#[tokio::test]
async fn failures_count_by_week_and_by_what_the_rules_made_of_them() -> TestResult {
    let mut f = Fixture::new().await?;
    let (ws, other) = (f.ws, f.other);
    let sql = Some("PARSE_SYNTAX_ERROR");
    let odd = Some("INTERNAL_ERROR");
    for (query, at, state, class, cause) in [
        ("q1", THIS_WEEK, "failed", sql, Some("query_error")),
        ("q2", THIS_WEEK, "failed", sql, Some("query_error")),
        ("q3", THIS_WEEK, "failed", None, Some("out_of_memory")),
        ("q4", THIS_WEEK, "failed", odd, Some("unknown")),
        ("q5", THIS_WEEK, "failed", odd, None),
        // A cancel the platform made counts, a person's does not, nor one no diagnosis explains.
        ("q6", THIS_WEEK, "cancelled", None, Some("time_limit")),
        (
            "q7",
            THIS_WEEK,
            "cancelled",
            None,
            Some("cancelled_by_person"),
        ),
        ("q8", THIS_WEEK, "cancelled", None, None),
        ("q9", THIS_WEEK, "finished", None, None),
        ("q10", LAST_WEEK, "failed", sql, Some("query_error")),
        ("q11", LAST_WEEK, "failed", odd, Some("unknown")),
    ] {
        f.end(ws, query, at, state, class, cause).await?;
    }
    // A diagnosis of another history row of the same query is not this row's.
    let order = f.end(ws, "q12", THIS_WEEK, "failed", odd, None).await?;
    f.diagnosis(ws, "q12", order + 1_000, "time_limit").await?;
    // Another workspace of the organization.
    f.end(other, "q1", THIS_WEEK, "failed", sql, Some("time_limit"))
        .await?;

    let (status, body) = f.get(ws, "?weeks=2").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let weeks = body["weeks"].as_array().ok_or("no weeks")?;
    assert_eq!(weeks.len(), 2, "{body}");
    assert_eq!(counts(&weeks[0]), [7, 4, 1, 2], "{body}");
    assert_eq!(
        weeks[0]["causes"],
        json!([
            {"cause": "query_error", "count": 2},
            {"cause": "out_of_memory", "count": 1},
            {"cause": "time_limit", "count": 1},
        ])
    );
    assert_eq!(counts(&weeks[1]), [2, 1, 1, 0], "{body}");
    assert_eq!(weeks[0]["starts_at"], weeks[1]["ends_at"]);
    assert_eq!(
        (&weeks[0]["current"], &weeks[1]["current"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(
        body["unexplained_classes"],
        json!([{"error_class": "INTERNAL_ERROR", "count": 2}])
    );
    assert!(!body.to_string().contains("secret_word"), "{body}");

    let (_, one) = f.get(ws, "?weeks=1").await?;
    assert_eq!(one["weeks"].as_array().map(Vec::len), Some(1));
    assert_eq!(one["unexplained_classes"][0]["count"], 1);
    let (_, theirs) = f.get(other, "?weeks=2").await?;
    assert_eq!(counts(&theirs["weeks"][0]), [1, 1, 0, 0], "{theirs}");
    Ok(())
}

#[tokio::test]
async fn unexplained_classes_are_well_formed_and_limited() -> TestResult {
    let mut f = Fixture::new().await?;
    let ws = f.ws;
    for i in 0..=TOP_UNEXPLAINED {
        let (query, class) = (format!("q{i}"), format!("CLASS_{i:02}"));
        f.end(
            ws,
            &query,
            THIS_WEEK,
            "failed",
            Some(&class),
            Some("unknown"),
        )
        .await?;
    }
    let long = "A".repeat(200);
    for (query, class) in [
        ("top1", Some("CLASS_10")),
        ("free", Some("no table called x")),
        ("long", Some(long.as_str())),
        ("none", None),
    ] {
        f.end(ws, query, THIS_WEEK, "failed", class, Some("unknown"))
            .await?;
    }
    let (_, body) = f.get(ws, "").await?;
    let classes: Vec<&str> = body["unexplained_classes"]
        .as_array()
        .ok_or("no classes")?
        .iter()
        .filter_map(|c| c["error_class"].as_str())
        .collect();
    assert_eq!(classes.len(), usize::try_from(TOP_UNEXPLAINED)?);
    assert_eq!(classes[..2], ["CLASS_10", "CLASS_00"]);
    assert!(
        classes.iter().all(|c| c.starts_with("CLASS_")),
        "{classes:?}"
    );
    // The ones not listed still count.
    assert_eq!(counts(&body["weeks"][0]), [15, 0, 15, 0], "{body}");
    Ok(())
}

#[tokio::test]
async fn weeks_without_kept_history_are_left_out() -> TestResult {
    let mut f = Fixture::new().await?;
    f.keep(8).await?;
    let (status, body) = f.get(f.ws, "?weeks=12").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kept_days"], 8);
    // Eight days reach into the week before, or on a Monday into the one before that.
    let weeks = body["weeks"].as_array().ok_or("no weeks")?;
    assert!((2..=3).contains(&weeks.len()), "{body}");
    assert_eq!(weeks[0]["partly_kept"], false);
    assert_eq!(weeks[weeks.len() - 1]["partly_kept"], true);
    assert_eq!(counts(&weeks[0]), [0, 0, 0, 0]);

    f.hold().await?;
    let (_, held) = f.get(f.ws, "?weeks=12").await?;
    assert_eq!(held.get("kept_days"), None, "{held}");
    let weeks = held["weeks"].as_array().ok_or("no weeks")?;
    assert_eq!(weeks.len(), 12);
    assert!(weeks.iter().all(|w| w["partly_kept"] == false), "{held}");
    Ok(())
}

#[tokio::test]
async fn bad_requests_are_refused() -> TestResult {
    let f = Fixture::new().await?;
    for query in ["?weeks=0", "?weeks=13", "?weeks=-1", "?weeks=x", "?week=2"] {
        let (status, body) = f.get(f.ws, query).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
    let (status, _) = f.get(Uuid::new_v4(), "").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(&f.app(false)?, &uri(f.ws, "")).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    Ok(())
}

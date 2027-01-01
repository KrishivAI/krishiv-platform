// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Budgets and cost tags.

use axum::http::StatusCode;
use krishiv_platform_records::hours::{Due, Outcome, UsageSplit};
use krishiv_platform_types::{BudgetId, ComputeId, PlatformId};
use serde_json::json;
use uuid::Uuid;

use super::{
    Class, TestResult, assert_own_only, classes, error_shape, exec, leaks, public_gets, world,
};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/org/cost-tags", Class::Org),
    ("/api/v1/w/{ws}/budgets", Class::Workspace),
    ("/api/v1/w/{ws}/budgets/{budget}", Class::Budget),
    ("/api/v1/w/{ws}/budgets/{budget}/status", Class::Budget),
    ("/api/v1/w/{ws}/usage/forecast", Class::WorkspaceFigures),
    // This world has no queries, so its answer has no items; `krishiv-platform-cost/tests/size_advice.rs` checks that
    // the computes of another organization are not in an answer that has some.
    ("/api/v1/w/{ws}/usage/size-advice", Class::WorkspaceFigures),
];

/// The other organization's budget is absent by its id, under either workspace, for every method; it stays as it was.
#[tokio::test]
async fn the_other_organizations_budget_is_absent() -> TestResult {
    let w = world().await?;
    let absent = BudgetId::from_uuid(Uuid::now_v7()).to_string();
    let at = |ws: &str, budget: &str| format!("/api/v1/w/{ws}/budgets/{budget}");
    let paths: Vec<_> = public_gets()
        .iter()
        .map(|e| e.path)
        .filter(|path| classes().any(|c| *c == (*path, Class::Budget)))
        .collect();
    assert_eq!(paths.len(), 2, "the budget GETs served");
    for (me, other) in w.pairs() {
        for path in &paths {
            let uri = |ws: &str, budget: &str| path.replace("{ws}", ws).replace("{budget}", budget);
            let own = uri(&me.ws_id(), &me.budget);
            let (status, answer) = w.send(me, "GET", &own, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {own}: {answer}");
            assert_own_only(&answer, me, other, &own);
            let (status, none) = w.send(me, "GET", &uri(&me.ws_id(), &absent), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "absent: {none}");
            let theirs = uri(&me.ws_id(), &other.budget);
            let (status, answer) = w.send(me, "GET", &theirs, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {theirs}: {answer}");
            assert_eq!(error_shape(&answer), error_shape(&none), "GET {theirs}");
            for budget in [&other.budget, &me.budget] {
                let uri = uri(&other.ws_id(), budget);
                let (status, answer) = w.send(me, "GET", &uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}: {answer}");
                assert!(leaks(&answer, other).is_empty(), "GET {uri}: {answer}");
            }
        }
        for ws in [me.ws_id(), other.ws_id()] {
            let uri = at(&ws, &other.budget);
            for (method, body) in [("PATCH", Some(json!({ "amount": 1 }))), ("DELETE", None)] {
                let (status, answer) = w.send(me, method, &uri, body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
            }
        }
        let kept = at(&other.ws_id(), &other.budget);
        let (status, answer) = w.send(other, "GET", &kept, None).await?;
        assert_eq!(status, StatusCode::OK, "GET {kept}: {answer}");
        assert_eq!(answer["amount"], 100, "{answer}");
    }
    Ok(())
}

/// A budget that a route makes names its scope as the split writes it into the day sums: otherwise it would count
/// nothing and look healthy. No route gives a compute a team yet, so the hour's team is set here.
#[tokio::test]
async fn a_budget_counts_what_the_split_writes_for_its_scope() -> TestResult {
    let w = world().await?;
    let (s, compute, member) = (&w.a, Uuid::new_v4(), Uuid::new_v4());
    let make = "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                backend, spark_version, owner_principal, created_by) VALUES ($1, $2, $3, 'etl', 'etl', \
                'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', $4, $4)";
    exec(
        &w.db,
        s.org,
        Some(s.ws),
        make,
        &[s.org, s.ws, compute, s.admin],
    )
    .await?;
    let uri = format!("/api/v1/w/{}/budgets", s.ws_id());
    let scope = json!({ "kind": "compute", "id": ComputeId::from_uuid(compute).to_string() });
    let body = json!({ "name": "etl", "scope": scope, "unit": "core_hours", "amount": 100 });
    let (status, answer) = w.send(s, "POST", &uri, Some(body)).await?;
    assert_eq!(status, StatusCode::CREATED, "{answer}");

    let hour = 3_600_000_000;
    let now = jiff::Timestamp::now().as_microsecond();
    let due = Due {
        org: s.org,
        workspace: s.ws,
        compute,
        member,
        hour: now - now.rem_euclid(hour) - 5 * hour,
    };
    let split = UsageSplit::new(w.db.store.clone(), [("small".to_owned(), 4)].into());
    // Two stretches of ten minutes; the hour has its team from the second split on. Their start comes from
    // `due.hour`, not from the database's clock, so the hour may turn while the test runs.
    let ran = "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
               started_at, stopped_at, billable, bill_reason) \
               SELECT $1, $2, gen_random_uuid(), $3, 'etl', $4, 'small', h, h + interval '10 minutes', true, 'normal' \
               FROM (SELECT timestamptz 'epoch' + $5 * interval '1 microsecond' AS h) AS at";
    for minute in [0, 20] {
        let mut tx = w.db.store.workspace(s.org, s.ws).await?;
        sqlx::query(ran)
            .bind(s.org)
            .bind(s.ws)
            .bind(compute)
            .bind(member)
            .bind(due.hour + minute * 60_000_000)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        assert_eq!(
            split.split_hour(&due).await?,
            Outcome::Written,
            "minute {minute}"
        );
        let owned = "UPDATE usage_hour_state SET owner_team_id = $2 WHERE compute_id = $1::text";
        exec(&w.db, s.org, Some(s.ws), owned, &[compute, s.team]).await?;
    }
    let mut tx = w.db.store.workspace(s.org, s.ws).await?;
    let counted: Vec<(String, i64)> = sqlx::query_as(
        "SELECT b.name, sum(d.quantity_us)::bigint FROM budgets b \
         JOIN usage_day_sums d USING (org_id, workspace_id, dimension, value) GROUP BY b.name ORDER BY b.name",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let minutes = 1_200_000_000;
    assert_eq!(
        counted,
        [("etl".to_owned(), minutes), ("team".to_owned(), minutes)]
    );
    Ok(())
}

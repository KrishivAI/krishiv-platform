// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The apply loop: it makes an accepted deployment's changes in order, writes what the target manages, marks what
//! fails or may not run, and ends the deployment.

use krishiv_platform_api::project_kind::ProjectKind;
use krishiv_platform_projects::apply::{Apply, END, NOT_ALLOWED, REFUSED, RESOURCE, STOPPED};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_types::ErrorCode;
use krishiv_platform_types::clock::{Clock, SystemClock};
use serde_json::json;

use super::deploy::{app, deploy, manage, planned};
use super::plan::{MAKER_ANN, Schemas, actions, body, plan};
use super::*;

/// Runs the loop until it has nothing to take.
async fn run(w: &World, access: Access, kinds: &Arc<Schemas>) -> TestResult {
    let kind: Arc<dyn ProjectKind> = kinds.clone();
    let apply = Apply::new(
        w.db.store.clone(),
        Arc::new(access),
        [kind],
        Arc::new(|_, _| {}),
    );
    for _ in 0..50 {
        let mut tx = w.db.store.cross_organization().await?;
        let step = apply.run(&mut tx, SystemClock.now()).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(());
        }
    }
    Err("the loop did not come to an end".into())
}

/// Deploys, as Ann, a plan with `resources` on a target that manages `w.old` and `w.edited`.
async fn accepted(w: &World, kinds: &Arc<Schemas>, resources: Value) -> TestResult {
    let ann = app(w, w.ann, MAKER_ANN(w), kinds)?;
    put(w, &ann, "sales", &version(b"tar"), b"tar").await?;
    plan(w, &ann, "prod", &body(b"tar", json!([]))).await?;
    for name in ["w.old", "w.edited"] {
        let id = Uuid::new_v4();
        kinds.put(name, id, json!({"comment": "a"}));
        manage(w, id, &format!("schema/{name}")).await?;
    }
    let id = planned(w, &ann, b"tar", resources).await?;
    let answer = deploy(w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    Ok(())
}

fn changes() -> Value {
    json!([
        {"address": "schema/w.new", "spec": {"comment": "n"}},
        {"address": "schema/w.edited", "spec": {"comment": "b"}},
    ])
}

/// The deployment's outcome, and each resource's address, state and class.
async fn state(w: &World) -> TestResult<(String, Vec<(String, String, Option<String>)>)> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let outcome = sqlx::query_scalar("SELECT outcome FROM project_deployments")
        .fetch_one(&mut *tx)
        .await?;
    let rows = sqlx::query_as(
        "SELECT address, state, error_class FROM project_deployment_resources ORDER BY turn",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((outcome, rows))
}

/// Each managed object's address and applied fields.
async fn managed(w: &World) -> TestResult<Vec<(String, Value)>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_as("SELECT address, applied FROM managed_objects ORDER BY address")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows)
}

fn row(address: &str, state: &str, class: Option<&str>) -> (String, String, Option<String>) {
    (
        address.to_owned(),
        state.to_owned(),
        class.map(str::to_owned),
    )
}

#[tokio::test]
async fn it_applies_every_change_and_ends_done() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "done", "{rows:?}");
    assert!(rows.iter().all(|r| r.1 == "done"), "{rows:?}");
    assert_eq!(
        managed(&w).await?,
        [
            ("schema/w.edited".to_owned(), json!({"comment": "b"})),
            ("schema/w.new".to_owned(), json!({"comment": "n"})),
        ]
    );
    // The delete came last.
    let applied = kinds.applied.lock().map(|a| a.clone()).unwrap_or_default();
    assert_eq!(applied.last().map(String::as_str), Some("Delete w.old"));
    let records = actions(&w).await?;
    assert_eq!(records.iter().filter(|a| *a == RESOURCE).count(), 3);
    assert_eq!(records.iter().filter(|a| *a == END).count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_refused_change_fails_and_stops_the_deletes() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    if let Ok(mut failing) = kinds.failing.lock() {
        *failing = Some(("w.edited".to_owned(), ErrorCode::Conflict));
    }
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "partial", "{rows:?}");
    assert!(
        rows.contains(&row("schema/w.edited", "failed", Some(REFUSED))),
        "{rows:?}"
    );
    assert!(
        rows.contains(&row("schema/w.new", "done", None)),
        "{rows:?}"
    );
    assert!(
        rows.contains(&row("schema/w.old", "not_run", None)),
        "{rows:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_right_that_was_lost_fails_the_change() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    if let Ok(mut blocked) = kinds.blocked.lock() {
        *blocked = true;
    }
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "partial", "{rows:?}");
    assert!(
        rows.contains(&row("schema/w.new", "failed", Some(NOT_ALLOWED))),
        "{rows:?}"
    );
    assert!(
        rows.contains(&row("schema/w.edited", "done", None)),
        "{rows:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_internal_error_waits_for_the_lease_and_is_given_up_after_three_tries() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(
        &w,
        &kinds,
        json!([{"address": "schema/w.edited", "spec": {"comment": "b"}}]),
    )
    .await?;
    if let Ok(mut failing) = kinds.failing.lock() {
        *failing = Some(("w.edited".to_owned(), ErrorCode::Internal));
    }
    for _ in 0..3 {
        run(&w, MAKER_ANN(&w), &kinds).await?;
        let (outcome, rows) = state(&w).await?;
        assert_eq!(outcome, "applying", "{rows:?}");
        assert_eq!(rows[0].1, "pending", "{rows:?}");
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query("UPDATE project_deployments SET lease_until = clock_timestamp()")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "partial", "{rows:?}");
    assert_eq!(rows[0], row("schema/w.edited", "failed", Some(STOPPED)));
    Ok(())
}

#[tokio::test]
async fn a_cancelled_deployment_runs_nothing_more() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE project_deployments SET cancel_asked_at = now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "cancelled", "{rows:?}");
    assert!(rows.iter().all(|r| r.1 == "not_run"), "{rows:?}");
    assert!(kinds.applied.lock().is_ok_and(|a| a.is_empty()));
    Ok(())
}

/// The `hold` and the applied fields of the object at `address`.
async fn hold_of(w: &World, address: &str) -> TestResult<(String, Value)> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let row = sqlx::query_as("SELECT hold, applied FROM managed_objects WHERE address = $1")
        .bind(address)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(row)
}

#[tokio::test]
async fn accepting_records_what_it_does_not_change() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    let ann = app(&w, w.ann, MAKER_ANN(&w), &kinds)?;
    put(&w, &ann, "sales", &version(b"tar"), b"tar").await?;
    plan(&w, &ann, "prod", &body(b"tar", json!([]))).await?;
    for name in ["w.same", "w.left"] {
        let id = Uuid::new_v4();
        // Edited by hand since the last deployment, which applied `a`.
        kinds.put(name, id, json!({"comment": "z"}));
        manage(&w, id, &format!("schema/{name}")).await?;
    }
    let spec = json!([{"address": "schema/w.same", "spec": {"comment": "z"}}]);
    let id = planned(&w, &ann, b"tar", spec).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    // As a rollback's plan has it: `w.left` stays although the version does not declare it.
    sqlx::query(
        "UPDATE project_plans SET changes = jsonb_set(jsonb_set(changes, '{kept}', '[\"schema/w.left\"]'), \
         '{changes}', '[]')",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let answer = deploy(&w, &ann, &json!({"plan": id}), None).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert_eq!(
        hold_of(&w, "schema/w.same").await?,
        ("declared".to_owned(), json!({"comment": "z"}))
    );
    assert_eq!(
        hold_of(&w, "schema/w.left").await?,
        ("kept".to_owned(), json!({"comment": "a"}))
    );
    Ok(())
}

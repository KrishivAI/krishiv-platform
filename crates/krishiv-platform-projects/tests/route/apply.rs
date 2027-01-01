// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The apply loop: it makes an accepted deployment's changes in order, writes what the target manages, marks what
//! fails or may not run, and ends the deployment.

use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::project_kind::ProjectKind;
use krishiv_platform_projects::apply::{
    Apply, END, MAX_PASS_TIME, NOT_ALLOWED, REFUSED, RESOURCE, STOPPED, STOPPED_HERE,
};
use krishiv_platform_projects::by::By;
use krishiv_platform_projects::deploy::cancel;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_types::ErrorCode;
use krishiv_platform_types::clock::{Clock, SystemClock};
use serde_json::json;

use super::deploy::{app, deploy, deploy_to, manage, planned};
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
    // One time for every step, so that a slow run does not end the pass at its time limit.
    let now = SystemClock.now();
    for _ in 0..50 {
        let mut tx = w.db.store.cross_organization().await?;
        let step = apply.run(&mut tx, now).await?;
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

/// After [`accepted`], a deployment to a second target, which creates `schema/w.other`.
async fn second(w: &World, kinds: &Arc<Schemas>) -> TestResult {
    let ann = app(w, w.ann, MAKER_ANN(w), kinds)?;
    let spec = json!([{"address": "schema/w.other", "spec": {"comment": "o"}}]);
    let (_, answer) = plan(w, &ann, "staging", &body(b"tar", spec)).await?;
    let id = answer["id"].as_str().ok_or("a plan without an id")?;
    let answer = deploy_to(w, &ann, "staging", &json!({"plan": id}), None).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    Ok(())
}

/// Runs `sql` as the superuser.
async fn admin(w: &World, sql: String) -> TestResult {
    let mut connection = w.db.connect_admin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&mut connection)
        .await?;
    Ok(())
}

/// The oldest deployment.
async fn first_id(w: &World) -> TestResult<Uuid> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id = sqlx::query_scalar("SELECT id FROM project_deployments ORDER BY created_at LIMIT 1")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

/// Each deployment's outcome and failed steps, oldest first.
async fn outcomes(w: &World) -> TestResult<Vec<(String, i16)>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_as(
        "SELECT outcome, step_failures FROM project_deployments ORDER BY created_at",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// Ends every wait.
async fn wake(w: &World) -> TestResult {
    admin(
        w,
        "UPDATE project_deployments SET lease_until = clock_timestamp() WHERE lease_until IS NOT NULL"
            .to_owned(),
    )
    .await
}

#[tokio::test]
async fn a_database_error_delays_only_its_deployment_and_ends_it_after_five() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    let broken = first_id(&w).await?;
    second(&w, &kinds).await?;
    admin(
        &w,
        format!(
            "CREATE FUNCTION broken() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'broken'; END $$; \
             CREATE TRIGGER broken BEFORE UPDATE OF attempts ON project_deployment_resources FOR EACH ROW \
             WHEN (OLD.deployment_id = '{broken}') EXECUTE FUNCTION broken();"
        ),
    )
    .await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    assert_eq!(
        outcomes(&w).await?,
        [("applying".to_owned(), 1), ("done".to_owned(), 0)]
    );
    for failures in 2..5 {
        wake(&w).await?;
        run(&w, MAKER_ANN(&w), &kinds).await?;
        assert_eq!(outcomes(&w).await?[0], ("applying".to_owned(), failures));
    }
    wake(&w).await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    assert_eq!(outcomes(&w).await?[0].0, "partial");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let states: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT state, error_class FROM project_deployment_resources WHERE deployment_id = $1 ORDER BY turn",
    )
    .bind(broken)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(states[0].0, "failed", "{states:?}");
    assert!(states[0].1.is_some(), "{states:?}");
    assert_eq!(errors(&w).await?[0].as_deref(), Some(STOPPED_HERE));
    assert!(states[1..].iter().all(|s| s.0 == "not_run"), "{states:?}");
    Ok(())
}

#[tokio::test]
async fn an_odd_row_does_not_hold_up_the_deployment_beside_it() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    let broken = first_id(&w).await?;
    second(&w, &kinds).await?;
    admin(
        &w,
        format!(
            "UPDATE project_deployment_resources SET object_id = NULL WHERE deployment_id = '{broken}'"
        ),
    )
    .await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    assert_eq!(
        outcomes(&w).await?,
        [("applying".to_owned(), 1), ("done".to_owned(), 0)]
    );
    Ok(())
}

#[tokio::test]
async fn a_holder_that_lost_its_lease_changes_nothing_and_the_next_goes_on() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    // Another holder takes the lease as soon as the attempt is counted.
    admin(
        &w,
        "CREATE FUNCTION taken() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN \
           UPDATE project_deployments SET lease_number = lease_number + 1 WHERE id = NEW.deployment_id; \
           RETURN NEW; END $$; \
         CREATE TRIGGER taken AFTER UPDATE OF attempts ON project_deployment_resources FOR EACH ROW \
         EXECUTE FUNCTION taken();"
            .to_owned(),
    )
    .await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    assert!(kinds.applied.lock().is_ok_and(|a| a.is_empty()));
    assert_eq!(outcomes(&w).await?, [("applying".to_owned(), 0)]);
    admin(
        &w,
        "DROP TRIGGER taken ON project_deployment_resources".to_owned(),
    )
    .await?;
    wake(&w).await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    assert_eq!(outcomes(&w).await?, [("done".to_owned(), 0)]);
    Ok(())
}

#[tokio::test]
async fn a_deactivated_deployer_is_denied_and_the_record_says_the_loop_wrote_it() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    admin(
        &w,
        format!(
            "UPDATE principals SET state = 'deactivated' WHERE id = '{}'",
            w.ann
        ),
    )
    .await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (_, rows) = state(&w).await?;
    assert!(
        rows.iter().any(|r| r.2.as_deref() == Some(NOT_ALLOWED)),
        "{rows:?}"
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: Vec<(String, String)> =
        sqlx::query_as("SELECT outcome, details::text FROM audit_records WHERE action = $1")
            .bind(RESOURCE)
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    assert!(!records.is_empty());
    for (outcome, details) in records {
        assert_eq!(outcome, "denied", "{details}");
        for part in ["apply_loop", "object_id", "action"] {
            assert!(details.contains(part), "{details}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_object_another_target_manages_is_refused_at_once() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    second(&w, &kinds).await?;
    // The second target takes over `w.edited` after the first was accepted.
    admin(
        &w,
        "UPDATE managed_objects SET target_id = (SELECT t.id FROM project_targets t JOIN project_target_names n ON n.id = t.target_name_id WHERE n.name = 'staging'), \
           address = 'schema/w.theirs' WHERE address = 'schema/w.edited'"
            .to_owned(),
    )
    .await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let class: Option<String> = sqlx::query_scalar(
        "SELECT error_class FROM project_deployment_resources WHERE address = 'schema/w.edited'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(class.as_deref(), Some(REFUSED));
    Ok(())
}

fn looped(w: &World, kinds: &Arc<Schemas>) -> Apply {
    let kind: Arc<dyn ProjectKind> = kinds.clone();
    Apply::new(
        w.db.store.clone(),
        Arc::new(MAKER_ANN(w)),
        [kind],
        Arc::new(|_, _| {}),
    )
}

async fn one_step(w: &World, apply: &Apply, now: Timestamp) -> TestResult<Step> {
    let mut tx = w.db.store.cross_organization().await?;
    let step = apply.run(&mut tx, now).await?;
    tx.commit().await?;
    Ok(step)
}

#[tokio::test]
async fn a_pass_ends_at_its_limit_of_steps_or_time() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    // Five changes, so that the deployment is still applying after both passes.
    let many: Vec<Value> = ["new", "edited", "c", "d", "e"]
        .iter()
        .map(|name| json!({"address": format!("schema/w.{name}"), "spec": {"comment": "b"}}))
        .collect();
    accepted(&w, &kinds, Value::Array(many)).await?;
    let start = SystemClock.now();
    let apply = looped(&w, &kinds).with_pass_steps(3);
    assert_eq!(one_step(&w, &apply, start).await?, Step::More);
    assert_eq!(one_step(&w, &apply, start).await?, Step::More);
    assert_eq!(one_step(&w, &apply, start).await?, Step::Done);
    assert_eq!(state(&w).await?.0, "applying");
    // The next pass counts from nothing, and ends when its time is up.
    assert_eq!(one_step(&w, &apply, start).await?, Step::More);
    let late = start.checked_add(MAX_PASS_TIME)?;
    assert_eq!(one_step(&w, &apply, late).await?, Step::Done);
    assert_eq!(state(&w).await?.0, "applying");
    Ok(())
}

#[tokio::test]
async fn a_change_that_is_not_ready_is_given_up_with_the_last_refusal() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(
        &w,
        &kinds,
        json!([{"address": "schema/w.edited", "spec": {"comment": "b"}}]),
    )
    .await?;
    if let Ok(mut failing) = kinds.failing.lock() {
        *failing = Some(("w.edited".to_owned(), ErrorCode::NotReady));
    }
    for _ in 0..3 {
        run(&w, MAKER_ANN(&w), &kinds).await?;
        assert_eq!(
            errors(&w).await?[0],
            Some("The fake kind says no.".to_owned())
        );
        wake(&w).await?;
    }
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "partial", "{rows:?}");
    assert_eq!(rows[0], row("schema/w.edited", "failed", Some(STOPPED)));
    let words = errors(&w).await?.remove(0).unwrap_or_default();
    assert!(
        words.ends_with("the last refusal: The fake kind says no."),
        "{words}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cancel_ends_the_wait_after_a_failed_step() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    if let Ok(mut failing) = kinds.failing.lock() {
        *failing = Some(("w.new".to_owned(), ErrorCode::NotReady));
    }
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let id = first_id(&w).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let target: Uuid = sqlx::query_scalar("SELECT target_id FROM project_deployments")
        .fetch_one(&mut *tx)
        .await?;
    let by = By {
        caller: Caller {
            org_id: w.org,
            principal_id: w.ann,
        },
        token: None,
        support: None,
    };
    cancel(&mut tx, by, target, id).await?;
    tx.commit().await?;
    run(&w, MAKER_ANN(&w), &kinds).await?;
    let (outcome, rows) = state(&w).await?;
    assert_eq!(outcome, "cancelled", "{rows:?}");
    // What was applied before the failed step stays.
    assert_eq!(
        rows,
        [
            row("schema/w.edited", "done", None),
            row("schema/w.new", "not_run", None),
            row("schema/w.old", "not_run", None),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_stop_between_two_transactions_counts_an_attempt() -> TestResult {
    let w = world().await?;
    let kinds: Arc<Schemas> = Arc::default();
    accepted(&w, &kinds, changes()).await?;
    // Holds the last transaction of the first try, which then is dropped as a stopped process drops it.
    let mut admin = w.db.connect_admin().await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE managed_objects IN ACCESS EXCLUSIVE MODE")
        .execute(&mut admin)
        .await?;
    let apply = looped(&w, &kinds);
    let stopped = tokio::time::timeout(
        Duration::from_secs(2),
        one_step(&w, &apply, SystemClock.now()),
    )
    .await;
    assert!(stopped.is_err(), "the step did not wait for the lock");
    sqlx::raw_sql("ROLLBACK").execute(&mut admin).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let tried: Vec<(i16, String)> =
        sqlx::query_as("SELECT attempts, state FROM project_deployment_resources ORDER BY turn")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(tried[0], (1, "pending".to_owned()));
    Ok(())
}

/// Each resource's last refusal or failure words, by turn.
async fn errors(w: &World) -> TestResult<Vec<Option<String>>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows =
        sqlx::query_scalar("SELECT coalesce(error_message, last_refusal) FROM project_deployment_resources ORDER BY turn")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(rows)
}

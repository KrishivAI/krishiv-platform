// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Computes, what runs on them and the operations they start, and compute policies.

use krishiv_platform_types::{PersonId, PlatformId as _};
use serde_json::{Value, json};

use super::{Area, Call, Run, TestResult, World, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "computes",
    operations: &OPERATIONS,
    without_allowed: &WITHOUT_ALLOWED,
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[&ELSEWHERE],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        let home = run.w.home();
        walk(run, &home).await?;
        policies(run).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 21] = [
    "cancel_compute_query",
    "cancel_operation",
    "cancel_statement",
    "close_compute_session",
    "create_compute",
    "create_compute_policy",
    "create_compute_report_token",
    "create_compute_token",
    "create_statement_token",
    "delete_compute",
    "delete_compute_policy",
    "get_statement_result",
    "put_network_allowlist",
    "resize_compute",
    "restart_compute",
    "revoke_compute_report_token",
    "run_statement",
    "start_compute",
    "stop_compute",
    "update_compute",
    "update_compute_policy",
];

/// Its record is held by the computes crate's `network_allowlist` tests.
const ELSEWHERE: [&str; 1] = ["put_network_allowlist"];

/// No allowed call here: they need an operation that can be cancelled, a running compute and a loaded signer. The
/// tests of their crates make them.
const WITHOUT_ALLOWED: [&str; 7] = [
    "cancel_compute_query",
    "cancel_operation",
    "close_compute_session",
    "create_compute_token",
    "create_statement_token",
    // A download needs a finished statement, so a running compute; the computes crate's tests download one.
    "get_statement_result",
    "restart_compute",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 3] = [
    // Fails for an expired statement (`410`) and a compute that does not answer (`503`): the computes crate's tests.
    "cancel_statement",
    // `404` for a compute that is not there and `503` without a signer; else only an error of ours.
    "create_compute_token",
    // Fails for a result that is gone or too large: the computes crate's tests.
    "get_statement_result",
];

/// Computes, a statement and an operation.
async fn walk(run: &mut Run<'_>, home: &str) -> TestResult {
    let etl = json!({"name": "etl", "size": "XS"});
    let keyed = || Call {
        body: etl.clone(),
        extra: "Idempotency-Key: create-etl\r\n",
        ..Call::default()
    };
    run.made("create_compute", keyed()).await?;
    // A replay of the same call leaves nothing.
    let path = format!("/api/v1/w/{home}/computes");
    let (status, _) = run
        .w
        .send("POST", &path, Some(run.who), keyed().extra, &etl)
        .await?;
    // Only the call's own records: an earlier operation's end may land meanwhile, and `ends` holds those.
    assert_eq!((status, run.w.of_the_call().await?), (201, Vec::new()));
    run.fails("create_compute", with("", etl.clone())).await?;
    run.made("update_compute", with("etl", json!({"idle_timeout": 120})))
        .await?;
    run.fails("update_compute", stale("etl", json!({"idle_timeout": 60})))
        .await?;
    run.fails("restart_compute", to("etl")).await?;
    // It does not run, so it has no session to close.
    run.fails_with(409, "close_compute_session", to("etl/any"))
        .await?;
    run.fails_with(409, "cancel_compute_query", to("etl/any/any"))
        .await?;
    let started = run.made("start_compute", to("etl")).await?;
    run.fails("cancel_operation", to(&text(&started, "id")?))
        .await?;
    // It ends the start as well as itself.
    run.made("stop_compute", to("etl")).await?;
    run.made("resize_compute", with("etl", json!({"size": "S"})))
        .await?;
    // A compute its user stopped does not start for a statement; a new one does.
    let bi = json!({"name": "bi", "size": "XS"});
    run.made("create_compute", with("", bi)).await?;
    run.fails(
        "run_statement",
        with("", json!({"compute": "etl", "text": "SELECT 1"})),
    )
    .await?;
    // No engine runs it here, so a wait for its end would only take its 10 seconds.
    let statement = json!({"compute": "bi", "text": "SELECT 1", "wait_timeout": 0});
    let statement = run.made("run_statement", with("", statement)).await?;
    run.made("cancel_statement", to(&text(&statement, "id")?))
        .await?;
    let theirs = run
        .made(
            "create_compute",
            with("", json!({"name": "theirs", "size": "S"})),
        )
        .await?;
    register(run.w).await?;
    // A registered server's statements are its own, so no statement token: `409 KRISHIV_STATEMENTS_UNAVAILABLE`.
    run.fails_with(409, "create_statement_token", to(&text(&theirs, "id")?))
        .await?;
    let token = run
        .made("create_compute_report_token", with("theirs", json!({})))
        .await?;
    let id = text(&token["token"], "id")?;
    run.made("revoke_compute_report_token", to(&format!("theirs/{id}")))
        .await?;
    // The platform reads its own computes' records itself, so they have no such token.
    run.fails_with(409, "revoke_compute_report_token", to(&format!("etl/{id}")))
        .await?;
    run.fails_with(409, "create_compute_report_token", with("etl", json!({})))
        .await?;
    run.fails("start_compute", to("theirs")).await?;
    run.fails("stop_compute", to("theirs")).await?;
    run.fails("resize_compute", with("theirs", json!({"size": "XS"})))
        .await?;
    run.fails("delete_compute", stale("etl", Value::Null))
        .await?;
    run.made("delete_compute", to("etl")).await?;
    Ok(())
}

/// A compute policy: one per subject, so a second is refused.
async fn policies(run: &mut Run<'_>) -> TestResult {
    let subject = PersonId::from_uuid(run.w.person).to_string();
    let small = json!({"subject": subject, "max_size": "S"});
    let policy = run
        .made("create_compute_policy", with("", small.clone()))
        .await?;
    let policy = text(&policy, "id")?;
    run.fails("create_compute_policy", with("", small)).await?;
    run.fails(
        "update_compute_policy",
        stale(&policy, json!({"max_size": "XS"})),
    )
    .await?;
    run.made(
        "update_compute_policy",
        with(&policy, json!({"max_size": "XS"})),
    )
    .await?;
    run.fails("delete_compute_policy", stale(&policy, Value::Null))
        .await?;
    run.made("delete_compute_policy", to(&policy)).await?;
    Ok(())
}

/// Turns the compute `theirs` into a registered server, which Krishiv does not run. This install makes none.
async fn register(w: &World) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true', \
         idle_timeout = NULL WHERE name_key = 'theirs'",
    )
    .execute(&mut admin)
    .await?;
    Ok(())
}

/// For another area: the compute `bi`, and `theirs`, a registered server.
pub(crate) async fn two(run: &mut Run<'_>) -> TestResult {
    for name in ["bi", "theirs"] {
        let body = json!({"name": name, "size": "XS"});
        run.given("create_compute", with("", body)).await?;
    }
    register(run.w).await
}

/// For another area: a compute called `name` that its user stopped.
pub(crate) async fn stopped(run: &mut Run<'_>, name: &str) -> TestResult {
    let body = json!({"name": name, "size": "XS"});
    run.given("create_compute", with("", body)).await?;
    run.given("start_compute", to(name)).await?;
    run.given("stop_compute", to(name)).await?;
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `for_each` tasks on a real Postgres (the jobs specification, section 5;
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`), the items claimed and ended as the loops do.

use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::outcome::End;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, exec, texts};
use run::{ATTEMPTS, RUN, claim, executor, failure, run, sql};

fn each(items: Value, concurrency: u32) -> Value {
    json!({
        "key": "each",
        "kind": "for_each",
        "after": ["load"],
        "items": items,
        "concurrency": concurrency,
        "task": { "kind": "sql", "statements": ["SELECT :item"] },
    })
}

fn keys(claims: &[Claim]) -> Vec<&str> {
    claims.iter().map(|c| c.attempt.task_key.as_str()).collect()
}

async fn end(db: &TestDb, claim: &Claim, how: &End) -> TestResult {
    executor(db).end(claim, how).await?;
    executor(db).session_closed(claim).await?;
    Ok(())
}

/// Ends the one root task, `load`.
async fn load(db: &TestDb) -> TestResult {
    let claims = claim(db).await?;
    assert_eq!(keys(&claims), ["load"]);
    for claim in &claims {
        end(db, claim, &End::Succeeded).await?;
    }
    Ok(())
}

#[tokio::test]
async fn items_start_in_order_up_to_the_concurrency_and_the_parent_ends_after_the_last()
-> TestResult {
    let (db, w) = run(json!([sql("load"), each(json!(["a", "b", "c"]), 2)])).await?;
    load(&db).await?;
    let first = claim(&db).await?;
    assert_eq!(keys(&first), ["each.0", "each.1"]);
    for claim in &first {
        end(&db, claim, &End::Succeeded).await?;
    }
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "each 1 pending",
            "each.0 1 succeeded",
            "each.1 1 succeeded",
            "each.2 1 pending",
            "load 1 succeeded"
        ]
    );
    let last = claim(&db).await?;
    assert_eq!(keys(&last), ["each.2"]);
    for claim in &last {
        end(&db, claim, &End::Succeeded).await?;
    }
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?.first().map(String::as_str),
        Some("each 1 succeeded")
    );
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    Ok(())
}

#[tokio::test]
async fn a_failed_item_stops_no_other_and_fails_the_parent() -> TestResult {
    let (db, w) = run(json!([sql("load"), each(json!(["a", "b"]), 1)])).await?;
    load(&db).await?;
    let first = claim(&db).await?;
    assert_eq!(keys(&first), ["each.0"]);
    for claim in &first {
        end(&db, claim, &End::Failed(failure("X"))).await?;
    }
    let second = claim(&db).await?;
    assert_eq!(keys(&second), ["each.1"]);
    for claim in &second {
        end(&db, claim, &End::Succeeded).await?;
    }
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "each 1 failed",
            "each.0 1 failed X",
            "each.1 1 succeeded",
            "load 1 succeeded"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn items_come_from_a_task_value_of_an_earlier_task() -> TestResult {
    let (db, w) = run(json!([
        sql("load"),
        each(json!({ "task": "load", "value": "days" }), 10)
    ]))
    .await?;
    exec(
        &db,
        w,
        "INSERT INTO task_values (org_id, workspace_id, run_id, task_key, name, value, attempt) \
         SELECT org_id, workspace_id, id, 'load', 'days', '[\"mon\", \"tue\"]'::jsonb, 1 FROM runs",
    )
    .await?;
    load(&db).await?;
    assert_eq!(keys(&claim(&db).await?), ["each.0", "each.1"]);
    Ok(())
}

#[tokio::test]
async fn a_value_that_is_not_there_fails_the_for_each_without_items() -> TestResult {
    let (db, w) = run(json!([
        sql("load"),
        each(json!({ "task": "load", "value": "days" }), 1)
    ]))
    .await?;
    load(&db).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "each 1 failed KRISHIV_JOB_FOR_EACH_ITEMS",
            "load 1 succeeded"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

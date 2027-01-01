// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Condition tasks and `when` on a real Postgres (the jobs specification, section 5;
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`), the other tasks claimed and ended as the loops do.

use std::error::Error;

use krishiv_platform_jobs::outcome::End;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, texts};
use run::{ATTEMPTS, RUN, after, claim, executor, run, sql};

const RESULTS: &str =
    "SELECT concat_ws(' ', task_key, name, value) FROM task_values ORDER BY task_key";

fn condition(key: &str, up: &str, expression: &str) -> Value {
    json!({ "key": key, "kind": "condition", "expression": expression, "after": [up] })
}

fn branch(key: &str, up: &str, want: bool) -> Value {
    let mut task = after(key, &[up]);
    task["when"] = json!({ up: want });
    task
}

/// Claims what is ready, which must be the tasks `keys`, and ends each well.
async fn succeed(db: &TestDb, keys: &[&str]) -> TestResult {
    let claims = claim(db).await?;
    let got: Vec<&str> = claims.iter().map(|c| c.attempt.task_key.as_str()).collect();
    assert_eq!(got, keys);
    for claim in &claims {
        executor(db).end(claim, &End::Succeeded).await?;
        executor(db).session_closed(claim).await?;
    }
    Ok(())
}

async fn started(expression: &str) -> Result<(TestDb, Workspace), Box<dyn Error>> {
    run(json!([
        sql("load"),
        condition("gate", "load", expression),
        branch("yes", "gate", true),
        branch("no", "gate", false),
    ]))
    .await
}

#[tokio::test]
async fn the_branch_the_condition_takes_runs_and_the_other_is_excluded() -> TestResult {
    let (db, w) = started("tasks.load.state == 'succeeded'").await?;
    succeed(&db, &["load"]).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "gate 1 succeeded",
            "load 1 succeeded",
            "no 1 excluded",
            "yes 1 pending"
        ]
    );
    assert_eq!(texts(&db, w, RESULTS).await?, ["gate result true"]);
    succeed(&db, &["yes"]).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    Ok(())
}

#[tokio::test]
async fn a_false_condition_takes_the_other_branch() -> TestResult {
    let (db, w) = started("tasks.load.state != 'succeeded'").await?;
    succeed(&db, &["load"]).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "gate 1 succeeded",
            "load 1 succeeded",
            "no 1 pending",
            "yes 1 excluded"
        ]
    );
    assert_eq!(texts(&db, w, RESULTS).await?, ["gate result false"]);
    Ok(())
}

#[tokio::test]
async fn an_expression_with_no_result_fails_the_task_and_what_follows_it() -> TestResult {
    let (db, w) = started("params.nope == 'x'").await?;
    succeed(&db, &["load"]).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "gate 1 failed KRISHIV_JOB_CONDITION_FAILED",
            "load 1 succeeded",
            "no 1 upstream_failed",
            "yes 1 upstream_failed"
        ]
    );
    assert!(texts(&db, w, RESULTS).await?.is_empty());
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

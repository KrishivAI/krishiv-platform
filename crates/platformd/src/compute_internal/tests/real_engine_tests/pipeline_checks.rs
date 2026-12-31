// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The check of a pipeline's files on a real engine, over the platform's own catalog, with the pipeline's state in a
//! folder and in a bucket. The engine plans as the caller, whose only open work is the check itself.

use std::collections::BTreeMap;
use std::error::Error;

use krishiv_platform_api::task_session::{
    EngineAnswer, TaskSession, TaskSessions as _, TaskStatement,
};
use krishiv_platform_computes::statement_api::{GraphAnswer, GraphText};
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
use krishiv_platform_pipelines::seams::DryRun;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use super::task_sessions::Task;
use super::{LONG, TestResult};
use crate::compute_specs::MANAGED_PIPELINES_KEY;
use crate::pipeline_engine::{LIVE, LIVE_ROWS, dry_run_of, live_of};

/// The engine's setting for the folder of the workspace's own pipelines.
const MANAGED: &str = MANAGED_PIPELINES_KEY;
/// What engine 0.4.0 leaves out of a plan.
const NOT_SAID: &str = ": auto_cdc, check_actions, connections, user_code.";

/// A graph of two datasets in two files, over the table ben may read.
const GOOD: &[(&str, &str)] = &[
    (
        "a.sql",
        "CREATE MATERIALIZED VIEW doubled AS SELECT a * 2 AS b FROM lab.n.t",
    ),
    (
        "b.sql",
        "CREATE MATERIALIZED VIEW total AS SELECT sum(b) AS s FROM doubled",
    ),
];

/// Checks `files` as ben in a new session, with the pipeline's state in `storage`.
async fn check(
    task: &Task,
    storage: &str,
    files: &[(&str, &str)],
) -> Result<GraphAnswer, Box<dyn Error>> {
    let session = TaskSession {
        session_id: Uuid::now_v7(),
        engine: None,
        ..task.session.clone()
    };
    let files = files
        .iter()
        .map(|&(path, text)| (path.to_owned(), text.to_owned()))
        .collect();
    let graph = GraphText {
        catalog: Some("lab"),
        schema: Some("n"),
        settings: &BTreeMap::new(),
        storage,
        files: &files,
    };
    Ok(tokio::time::timeout(LONG, task.sessions.check_graph(&session, graph)).await?)
}

/// The class and the file of a refusal.
fn refusal(answer: &GraphAnswer) -> Option<(&str, Option<&str>)> {
    match answer {
        GraphAnswer::Refused { class, file, .. } => Some((class, file.as_deref())),
        _ => None,
    }
}

/// The engine planned the graph, and said all but [`NOT_SAID`].
fn planned(task: &Task, answer: GraphAnswer) -> TestResult {
    let said = format!("{answer:?}");
    let refused: Result<DryRun, ApiError> = dry_run_of(answer);
    match refused {
        Err(e) if e.message().ends_with(NOT_SAID) => Ok(()),
        other => Err(format!("{other:?}\n{said}\n{}", task.lab.log()).into()),
    }
}

/// Nothing is deployed whose state is in `storage`.
async fn nothing_is_live(task: &mut Task, storage: &str) -> TestResult {
    (task.session.session_id, task.session.engine) = (Uuid::now_v7(), None);
    task.open().await?;
    let query_id = Uuid::now_v7().to_string();
    let statement = TaskStatement {
        query_id: &query_id,
        sql: LIVE,
        parameters: &BTreeMap::from([("storage".to_owned(), storage.to_owned())]),
        follow: false,
        capture: Some(LIVE_ROWS),
    };
    let answer: EngineAnswer =
        tokio::time::timeout(LONG, task.sessions.run(&task.session, statement)).await?;
    let said = format!("{answer:?}");
    match live_of(answer) {
        Ok(None) => Ok(()),
        other => Err(format!("{other:?}\n{said}\n{}", task.lab.log()).into()),
    }
}

/// Makes the tables of [`GOOD`]'s datasets, which ben may write: the engine makes none in a workspace's catalog.
async fn tables(task: &Task) -> TestResult {
    for (table, column) in [("doubled", "b"), ("total", "s")] {
        table_of(task, table, column).await?;
        for verb in ["READ", "WRITE"] {
            task.lab
                .grant(task.session.run_as, verb, "table", table)
                .await?;
        }
    }
    Ok(())
}

/// Makes a table of one column that ben holds nothing on.
async fn table_of(task: &Task, table: &str, column: &str) -> TestResult {
    let fields = serde_json::json!([
        {"id": 1, "name": column, "required": false, "type": "long"}]);
    task.lab
        .post(
            "/namespaces/n/tables",
            &serde_json::json!({"name": table,
                "schema": {"type": "struct", "schema-id": 0, "fields": fields}}),
        )
        .await?;
    Ok(())
}

/// The folder of the workspace's own pipelines under `root`, which ends in `/`.
fn pipelines(task: &Task, root: &str) -> String {
    crate::pipelines_mount::pipelines_folder(root, task.lab.org, task.lab.ws)
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_check_plans_as_its_caller_with_the_state_in_the_managed_folder() -> TestResult {
    let mut task = Task::new().await?;
    task.end_attempt().await?;
    let root = pipelines(&task, &format!("file://{}/", task.lab.lake.display()));
    let storage = format!("{root}/{}", Uuid::now_v7());

    // The caller holds nothing on the folder, so the engine must know that it is the platform's own.
    let denied = check(&task, &storage, GOOD).await?;
    assert_eq!(
        refusal(&denied),
        Some(("KRISHIV_PIPELINE_STORAGE_ACCESS_DENIED", None)),
        "{denied:?}"
    );
    task.restart(&[(MANAGED, &root)]).await?;
    // The datasets' tables are not there yet.
    let absent = check(&task, &storage, GOOD).await?;
    assert_eq!(
        refusal(&absent).map(|(class, _)| class),
        Some("TABLE_OR_VIEW_NOT_FOUND"),
        "{absent:?}"
    );
    tables(&task).await?;
    let answer = check(&task, &storage, GOOD).await?;
    planned(&task, answer)?;
    nothing_is_live(&mut task, &storage).await?;

    // A file that cannot be read is named, with the engine's class.
    let broken = check(
        &task,
        &storage,
        &[
            GOOD[0],
            ("b.sql", "CREATE MATERIALIZED VIEW total AS SELECT (1"),
        ],
    )
    .await?;
    assert_eq!(
        refusal(&broken),
        Some(("PARSE_SYNTAX_ERROR", Some("b.sql"))),
        "{broken:?}"
    );
    // A table that the caller may not read is not planned over, and only for that reason: with READ it is.
    table_of(&task, "hidden", "b").await?;
    let over_hidden = &[(
        "a.sql",
        "CREATE MATERIALIZED VIEW doubled AS SELECT b FROM lab.n.hidden",
    )];
    let hidden = check(&task, &storage, over_hidden).await?;
    assert!(refusal(&hidden).is_some(), "{hidden:?}");
    task.lab
        .grant(task.session.run_as, "READ", "table", "hidden")
        .await?;
    planned(&task, check(&task, &storage, over_hidden).await?)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_check_plans_with_the_state_in_a_bucket() -> TestResult {
    let bucket = Minio::new().await.map_err(|e| e.to_string())?;
    let mut task = Task::new().await?;
    task.end_attempt().await?;
    let root = pipelines(&task, &format!("s3://{}/", bucket.bucket()));
    let storage = format!("{root}/{}", Uuid::now_v7());
    let endpoint = std::env::var(ENDPOINT_VAR)?;
    let key = bucket.root_key();
    task.restart(&[
        (MANAGED, &root),
        (
            "krishiv.io.objectStore.allowedPrefixes",
            &format!("s3://{}", bucket.bucket()),
        ),
        ("AWS_ENDPOINT_URL", &endpoint),
        ("AWS_ALLOW_HTTP", "true"),
        // A server-mode engine refuses private and loopback addresses; the store of this test is on loopback.
        ("krishiv.io.egress.allowedCidrs", "127.0.0.0/8"),
        ("AWS_REGION", REGION),
        ("AWS_ACCESS_KEY_ID", &key.access_key_id),
        ("AWS_SECRET_ACCESS_KEY", &key.secret_access_key),
    ])
    .await?;
    tables(&task).await?;
    let answer = check(&task, &storage, GOOD).await?;
    planned(&task, answer)?;
    nothing_is_live(&mut task, &storage).await
}

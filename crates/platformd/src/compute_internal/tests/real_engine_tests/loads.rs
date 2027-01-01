// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! WR1-e: a table load on a real engine, in the load's own session: the file's rows reach a table of ours, each load
//! commits once, and its key is in the metadata our catalog stored.

use std::error::Error;
use std::path::PathBuf;
use std::time::SystemTime;

use axum::http::Method;
use krishiv_platform_computes::statement_api::groups;
use krishiv_platform_engine_client::load::{
    ColumnType, Encoding, Format, IDEMPOTENCY_KEY_SUMMARY, LoadColumn, LoadPlan, Misfit, Source,
    TableName, append, preview,
};
use krishiv_platform_engine_client::{CallError, EngineClient, Ids, SessionMode, TlsMaterial};
use krishiv_platform_identity::authority::ROLE_STATEMENTS;
use uuid::Uuid;

use super::writes::{holds, lab_with_a_writer, succeeds};
use super::{Lab, MEMBER, TestResult};

/// `text` as a CSV file in the workspace's folder, where a load's copy lies.
pub(super) fn file(lab: &Lab, text: &str) -> Result<Source, Box<dyn Error>> {
    let dir: PathBuf = lab.lake.join(format!(
        "o/{}/w/{}/.load/{}",
        lab.org,
        lab.ws,
        Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("file");
    std::fs::write(&path, text)?;
    Ok(Source {
        path: path.display().to_string(),
        format: Format::Csv {
            header: true,
            separator: ',',
            encoding: Encoding::Utf8,
            multi_line: false,
        },
    })
}

/// Runs `load` as `who` in a session of its own to its end: the rows it sent back, or the engine's refusal.
async fn run(lab: &Lab, who: Uuid, load: LoadPlan) -> Result<Result<i64, String>, Box<dyn Error>> {
    let program = lab
        .authority
        .issue_program(ROLE_STATEMENTS, SystemTime::now())?;
    let tls = TlsMaterial {
        ca_pem: lab.authority.root_pem().to_owned(),
        cert_pem: program.chain_pem.clone(),
        key_pem: program.key_pem.clone(),
        domain: MEMBER.to_owned(),
    };
    let client = EngineClient::connect_lazy(&lab.server.address.to_string(), Some(&tls))?;
    let (session, operation, user) = (
        Uuid::new_v4().to_string(),
        Uuid::new_v4().to_string(),
        who.to_string(),
    );
    let mode = SessionMode::Load(load.step());
    let ids = Ids {
        session_id: &session,
        operation_id: &operation,
        user_id: &user,
        groups: groups(mode),
        rights_group: None,
        mode,
        assertion: None,
        observed: None,
        traceparent: None,
    };
    let mut stream = match client.execute_load(ids, load).await {
        Ok(stream) => stream,
        Err(CallError::Engine(e)) => return Ok(Err(e.message)),
        Err(e) => return Err(format!("{e}\n{}", lab.log()).into()),
    };
    let mut rows = 0;
    loop {
        match stream.message().await {
            Ok(Some(r)) => rows += r.arrow_batch.map_or(0, |b| b.row_count),
            Ok(None) => return Ok(Ok(rows)),
            Err(status) => return Ok(Err(status.message().to_owned())),
        }
    }
}

/// The append of the file's column `a` to `lab.n.t` under `key`.
pub(super) fn into_t(
    source: &Source,
    misfit: Misfit,
    key: &str,
) -> Result<LoadPlan, Box<dyn Error>> {
    let column = LoadColumn {
        name: "a".to_owned(),
        column_type: ColumnType::BigInt,
        misfit,
    };
    let table = TableName {
        catalog: "lab".to_owned(),
        schema: "n".to_owned(),
        table: "t".to_owned(),
    };
    append(source, &[column], &table, key).ok_or_else(|| "no plan".into())
}

/// `lab.n.t` has no row.
async fn is_empty(lab: &Lab, who: Uuid) -> TestResult {
    succeeds(lab, who, "SELECT assert_true(count(*) = 0) FROM lab.n.t").await
}

/// How many snapshots of `lab.n.t` carry `key`, in the metadata the catalog answers with.
async fn snapshots_of(lab: &Lab, key: &str) -> Result<usize, Box<dyn Error>> {
    let text = lab
        .ask(Method::GET, "/namespaces/n/tables/t", String::new())
        .await?;
    let table: serde_json::Value = serde_json::from_str(&text)?;
    let snapshots = table["metadata"]["snapshots"].as_array();
    Ok(snapshots.map_or(0, |all| {
        all.iter()
            .filter(|s| s["summary"][IDEMPOTENCY_KEY_SUMMARY] == key)
            .count()
    }))
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_load_commits_once_under_its_key() -> TestResult {
    let (lab, ben) = lab_with_a_writer().await?;
    let source = file(&lab, "a,b\n1,x\n2,y\n")?;
    assert_eq!(run(&lab, ben, preview(&source, 1)).await?, Ok(1));
    is_empty(&lab, ben).await?;

    let key = Uuid::now_v7().to_string();
    let ended = run(&lab, ben, into_t(&source, Misfit::Fail, &key)?).await?;
    assert!(ended.is_ok(), "{ended:?}\n{}", lab.log());
    holds(&lab, ben, &[1, 2]).await?;
    assert_eq!(snapshots_of(&lab, &key).await?, 1);

    // The same load again, in a new session: nothing more is committed. Another key is another load.
    let again = run(&lab, ben, into_t(&source, Misfit::Fail, &key)?).await?;
    assert!(again.is_ok(), "{again:?}\n{}", lab.log());
    holds(&lab, ben, &[1, 2]).await?;
    assert_eq!(snapshots_of(&lab, &key).await?, 1);
    let other = run(&lab, ben, into_t(&source, Misfit::Fail, "other")?).await?;
    assert!(other.is_ok(), "{other:?}\n{}", lab.log());
    holds(&lab, ben, &[1, 1, 2, 2]).await
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_value_that_does_not_fit_fails_the_load_or_becomes_empty() -> TestResult {
    let (lab, ben) = lab_with_a_writer().await?;
    let source = file(&lab, "a\n1\nx\n")?;
    let failed = run(&lab, ben, into_t(&source, Misfit::Fail, "fails")?).await?;
    assert!(failed.is_err(), "{failed:?}");
    is_empty(&lab, ben).await?;
    assert_eq!(snapshots_of(&lab, "fails").await?, 0);

    let ended = run(&lab, ben, into_t(&source, Misfit::Empty, "empties")?).await?;
    assert!(ended.is_ok(), "{ended:?}\n{}", lab.log());
    // `collect_list` leaves the empty value out; the snapshot has both rows.
    holds(&lab, ben, &[1]).await?;
    assert_eq!(snapshots_of(&lab, "empties").await?, 1);

    // A person who may only read the table loads nothing into it.
    let eve = lab.person("eve").await?;
    lab.grant(eve, "USE", "catalog", "lab").await?;
    lab.grant(eve, "USE", "schema", "n").await?;
    lab.grant(eve, "READ", "table", "t").await?;
    let refused = run(&lab, eve, into_t(&source, Misfit::Empty, "eve")?).await?;
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("403")),
        "{refused:?}"
    );
    assert_eq!(snapshots_of(&lab, "eve").await?, 0);
    Ok(())
}

/// The columns are matched by name, and a column of the table that the load does not list is empty in the new rows.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_load_leaves_a_table_column_it_does_not_list_empty() -> TestResult {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
        .await?;
    lab.post(
        "/namespaces/n/tables",
        &serde_json::json!({"name": "t", "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "b", "required": false, "type": "long"},
            {"id": 2, "name": "a", "required": false, "type": "long"}]}}),
    )
    .await?;
    let source = file(&lab, "c,a\n7,1\n8,2\n")?;
    let ended = run(&lab, lab.asha, into_t(&source, Misfit::Fail, "subset")?).await?;
    assert!(ended.is_ok(), "{ended:?}\n{}", lab.log());
    let check = "SELECT assert_true(count(*) = 2 AND sum(a) = 3 AND count(b) = 0) FROM lab.n.t";
    succeeds(&lab, lab.asha, check).await
}

/// Why a load into a new table makes the table first and does not stage it: the catalog shows no staged table, so the
/// engine has none to append to.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_load_cannot_append_to_a_staged_table() -> TestResult {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
        .await?;
    lab.post(
        "/namespaces/n/tables",
        &serde_json::json!({"name": "t", "stage-create": true, "schema": {"type": "struct", "schema-id": 0,
            "fields": [{"id": 1, "name": "a", "required": false, "type": "long"}]}}),
    )
    .await?;
    let source = file(&lab, "a\n1\n")?;
    let refused = run(&lab, lab.asha, into_t(&source, Misfit::Fail, "staged")?).await?;
    let why = format!("{refused:?}");
    assert!(
        refused.is_err() && why.contains("TABLE_OR_VIEW_NOT_FOUND"),
        "{why}"
    );
    Ok(())
}

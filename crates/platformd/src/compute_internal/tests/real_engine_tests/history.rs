// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement that fails is one row of the query history, whether the engine refuses it before it runs or it
//! fails while it runs. The platform writes the row at the statement's end and the engine's events find it by the
//! operation id the platform sent; an engine that records a refused statement under an id of its own makes a second.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;
use std::time::Duration;

use krishiv_platform_computes::statements::{
    self, End, NewStatement, Origin, Owner, Submitting, Unsubmitted,
};
use uuid::Uuid;

use super::{LONG, Lab, Outcome, Progress, SessionMode, Submission, Target, TestResult, submit};

/// Runs `text` as asha the way the statement route does: the row first, then the submit under the row's ids, then the
/// row's end. The row's session and operation, and the class it failed with.
async fn fails(
    lab: &Lab,
    compute_id: Uuid,
    text: &str,
) -> Result<(String, String, String), Box<dyn std::error::Error>> {
    let owner = Owner {
        org_id: lab.org,
        workspace_id: lab.ws,
        principal: lab.asha,
    };
    let row = NewStatement {
        id: Uuid::now_v7(),
        origin: Origin::Console,
        compute_id,
        session_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
        idempotency_key: text.to_owned(),
        request_hash: [1; 32],
        query_tag: None,
        may_write: false,
        created_at: jiff::Timestamp::now(),
    };
    let store = &lab.db.store;
    statements::insert(store, &owner, &row).await?;
    let now = jiff::Timestamp::now();
    let mode = SessionMode::Read;
    let recorded =
        statements::submitting(store, &owner, row.id, lab.member, row.session_id, mode, now)
            .await?;
    assert!(matches!(recorded, Submitting::Recorded), "{text}");
    let submission = Submission {
        target: Target {
            member_id: lab.member,
            address: lab.server.address.to_string(),
            principal: lab.asha,
            session_id: row.session_id,
            operation_id: row.operation_id,
            mode,
            engine_handle: None,
            act_as: None,
        },
        text: text.to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    };
    let outcome = submit(&lab.authority, &lab.server, &submission).await?;
    let now = jiff::Timestamp::now();
    let (Outcome::Refused(failure) | Outcome::Ended(Progress::Failed(failure))) = &outcome else {
        return Err(format!("{text}: {outcome:?}\n{}", lab.log()).into());
    };
    let end = End::Failed {
        class: failure.class.clone(),
        error: Some(failure.detail()),
    };
    let ended = if matches!(outcome, Outcome::Refused(_)) {
        statements::end_pending(store, &owner, row.id, &end, now, Unsubmitted::Any).await?
    } else {
        statements::submitted(store, &owner, row.id, lab.member, None, now).await?
            && statements::finish(store, &owner, row.id, &end, now).await?
    };
    assert!(ended, "{text}");
    Ok((
        row.session_id.to_string(),
        row.operation_id.to_string(),
        failure.class.clone(),
    ))
}

/// The queries whose end is in the event files in `folder`.
fn ended(folder: &Path) -> std::io::Result<BTreeSet<String>> {
    let mut ended = BTreeSet::new();
    for file in std::fs::read_dir(folder)? {
        for line in std::fs::read_to_string(file?.path())?.lines() {
            // The last line can be half written.
            let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if event["kind"] == "finished" {
                ended.insert(event["query"]["query_id"].to_string());
            }
        }
    }
    Ok(ended)
}

/// Waits until the engine's event files hold the end of `count` queries, under whatever ids it gave them.
async fn ends_written(lab: &Lab, count: usize) -> TestResult {
    let folder = lab.base.0.join("engine/events");
    let waited = tokio::time::timeout(LONG, async {
        loop {
            let folder = folder.clone();
            if tokio::task::spawn_blocking(move || ended(&folder))
                .await??
                .len()
                >= count
            {
                return Ok::<_, Box<dyn Error>>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    waited.await?
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_failed_statement_is_one_row_of_the_history() -> TestResult {
    let lab = Lab::new(&[], false).await?;
    let compute = lab.compute().await?;
    let mut sent = Vec::new();
    // Refused by the parser, refused by the analysis, failed while it ran.
    for text in [
        "SELECT 1 +",
        "SELECT missing_column",
        "SELECT assert_true(false)",
    ] {
        let (session, operation, class) = fails(&lab, compute, text).await?;
        sent.push((
            session,
            operation,
            "failed".to_owned(),
            Some(class),
            Some("a".to_owned()),
            "engine".to_owned(),
        ));
    }
    ends_written(&lab, sent.len()).await?;
    lab.ingest_events(compute).await?;

    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    // `ended_by = 'engine'`: the engine's end reached the platform's row.
    type Row = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    );
    let mut rows: Vec<Row> = sqlx::query_as(
        "SELECT session_id, query_id, state, error_class, principal_name, ended_by FROM query_history \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(compute.to_string())
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.sort();
    sent.sort();
    assert_eq!(rows, sent, "{}", lab.log());
    Ok(())
}

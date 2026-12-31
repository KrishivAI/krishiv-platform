// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd restore start-pipelines`: its words, and `--all` over a real Postgres.

use std::error::Error;
use std::process::Command;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PipelineId, PlatformId as _};
use platformd::backup::pipelines::{CONFIRM, start_each, start_one};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Exit code and standard error of `platformd restore <words>` without any setting.
fn said(words: &[&str]) -> Result<(Option<i32>, String), Box<dyn Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_platformd"))
        .arg("restore")
        .args(words)
        .env_clear()
        .output()?;
    Ok((out.status.code(), String::from_utf8(out.stderr)?))
}

#[test]
fn without_the_confirmation_it_says_what_to_make_sure_of() -> TestResult {
    let id = PipelineId::from_uuid(Uuid::now_v7()).to_string();
    for which in ["--all", id.as_str()] {
        let (code, text) = said(&["start-pipelines", which])?;
        assert_eq!(code, Some(2), "{text}");
        assert!(text.contains(CONFIRM), "{text}");
    }
    Ok(())
}

#[test]
fn other_words_are_refused() -> TestResult {
    for words in [
        &["start-pipelines"][..],
        &["start-pipelines", "--old-runs-stopped"],
        &["start-pipelines", "--all", "--yes"],
        &["start-pipelines", "--all", "--old-runs-stopped", "more"],
        &["pipelines", "--all"],
    ] {
        let (code, text) = said(words)?;
        assert_eq!(code, Some(2), "{words:?}: {text}");
    }
    let (code, text) = said(&["start-pipelines", "sales", "--old-runs-stopped"])?;
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("no pipeline's id"), "{text}");
    Ok(())
}

#[tokio::test]
async fn all_goes_on_after_a_refusal_and_says_which_wait() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // References are not checked, so a row needs no others.
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut admin)
        .await?;
    let (busy, free) = (Uuid::now_v7(), Uuid::now_v7());
    for (id, name) in [(busy, "a"), (free, "b")] {
        for statement in [
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $1, $2, $2, $2, 'local')",
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
             current_version_id, created_by, writer_unproven) \
             VALUES ($1, $1, $1, $2, $2, $1, 's', $1, $1, true)",
        ] {
            sqlx::query(statement)
                .bind(id)
                .bind(name)
                .execute(&mut admin)
                .await?;
        }
    }
    sqlx::query(
        "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, trigger_kind, requested_by, \
         request_id, engine_run_id, asked_at) VALUES ($1, $1, $1, $1, $1, 'running', 'manual', $1, $1, 'r1', now())",
    )
    .bind(busy)
    .execute(&mut admin)
    .await?;

    let mut owner = db.connect(Role::Owner).await?;
    let done = start_each(&mut owner).await?;
    assert_eq!(
        done.started.iter().map(|p| p.id).collect::<Vec<_>>(),
        [free]
    );
    assert_eq!(done.refused.len(), 1);
    assert_eq!(done.refused[0].0.id, busy);
    assert!(done.whole().is_err(), "the command fails while one waits");
    assert!(done.to_string().contains("waits "), "{done}");

    sqlx::query("UPDATE updates SET ended_at = now(), state = 'cancelled', engine_run_id = NULL")
        .execute(&mut admin)
        .await?;
    let done = start_each(&mut owner).await?;
    assert_eq!(
        done.started.iter().map(|p| p.id).collect::<Vec<_>>(),
        [busy]
    );
    assert!(done.whole().is_ok());
    let done = start_each(&mut owner).await?;
    assert_eq!(done.to_string(), "No pipeline waits.\n");
    Ok(())
}

/// One word is for one pipeline: an id that two workspaces have starts neither.
#[tokio::test]
async fn an_id_of_two_workspaces_starts_neither() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut admin)
        .await?;
    let (id, other) = (Uuid::now_v7(), Uuid::now_v7());
    for (workspace, name) in [(id, "a"), (other, "b")] {
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $1, $2, $2, $2, 'local')",
        )
        .bind(workspace)
        .bind(name)
        .execute(&mut admin)
        .await?;
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
             current_version_id, created_by, writer_unproven) \
             VALUES ($1, $1, $2, 'p', 'p', $1, $1::text, $1, $1, true)",
        )
        .bind(workspace)
        .bind(id)
        .execute(&mut admin)
        .await?;
    }
    let mut owner = db.connect(Role::Owner).await?;
    let refused = start_one(&mut owner, id).await;
    assert!(
        matches!(&refused, Err(e) if e.to_string().contains("more than one workspace")),
        "{refused:?}"
    );
    // One of them waits no more. The id may be meant for that one, so it does not start the other.
    let mark = "UPDATE pipelines SET writer_unproven = $2 WHERE workspace_id = $1";
    sqlx::query(mark)
        .bind(other)
        .bind(false)
        .execute(&mut admin)
        .await?;
    let refused = start_one(&mut owner, id).await;
    assert!(
        matches!(&refused, Err(e) if e.to_string().contains("more than one workspace")),
        "{refused:?}"
    );
    sqlx::query(mark)
        .bind(other)
        .bind(true)
        .execute(&mut admin)
        .await?;
    assert_eq!(start_each(&mut owner).await?.started.len(), 2);
    assert!(start_one(&mut owner, id).await.is_err(), "it waits no more");
    Ok(())
}

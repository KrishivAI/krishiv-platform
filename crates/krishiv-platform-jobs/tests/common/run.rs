// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One run of a job with given tasks, and its attempts claimed by copy 1 (the executor's and the Reaper's tests).

use std::error::Error;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::placement::{
    ComputePlacement, HeldCompute, HeldFuture, PlaceFuture, Placement, PlacementRequest,
    ReleaseFuture,
};
use krishiv_platform_jobs::dispatch::{Claim, Dispatch, WORKSPACE_RUNNING};
use krishiv_platform_jobs::executor::Executor;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::Failure;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::{Workspace, uncounted, workspace};

pub(crate) const COPY: Uuid = Uuid::from_u128(1);
pub(crate) const ATTEMPTS: &str = "SELECT concat_ws(' ', task_key, attempt, state, error_class) FROM task_attempts \
                        ORDER BY task_key, attempt";
pub(crate) const RUN: &str = "SELECT concat_ws(' ', state, ended_at IS NOT NULL) FROM runs";
pub(crate) const RUN_EVENTS: &str = "SELECT concat_ws(' ', detail->>'state', detail->>'reason') FROM job_run_events \
                          WHERE kind = 'run.state' ORDER BY seq";

pub(crate) struct OneCompute;

impl ComputePlacement for OneCompute {
    fn place<'a>(&'a self, _: &'a PlacementRequest) -> PlaceFuture<'a> {
        Box::pin(async {
            Ok(Placement::On {
                compute_id: Uuid::from_u128(0xC0),
                rule: 1,
            })
        })
    }

    fn held(&self) -> HeldFuture<'_> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn release<'a>(&'a self, _: &'a HeldCompute) -> ReleaseFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// A workspace with one queued run of a job with `tasks`, its root attempts ready.
pub(crate) async fn run(tasks: Value) -> Result<(TestDb, Workspace), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let (job, version, run, who) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::new_v4(),
    );
    let roots: Vec<String> = tasks
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t.get("after").is_none())
        .filter_map(|t| t["key"].as_str().map(str::to_owned))
        .collect();
    let kinds: Vec<String> = tasks
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t.get("after").is_none())
        .filter_map(|t| t["kind"].as_str().map(str::to_owned))
        .collect();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, current_version_id, owner_principal, \
                           run_as_principal, created_by) VALUES ($1, $2, $3, 'j', 'j', $4, $5, $5, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(job)
    .bind(version)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, source, \
                                   created_by) VALUES ($1, $2, $3, $4, 1, $5, '', 'api', $6)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(version)
    .bind(job)
    .bind(json!({ "tasks": tasks }))
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal) VALUES ($1, $2, $3, $4, 'j', $5, 'queued', 'manual', $6)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(run)
    .bind(job)
    .bind(version)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                    task_kind, job_version_id, not_before) \
         SELECT $1, $2, $3, k, 0, 1, 'pending', kind, $4, now() FROM unnest($5::text[], $6::text[]) t(k, kind)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(run)
    .bind(version)
    .bind(roots)
    .bind(kinds)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((db, w))
}

pub(crate) fn sql(key: &str) -> Value {
    json!({ "key": key, "kind": "sql", "statements": ["SELECT 1"] })
}

pub(crate) fn after(key: &str, after: &[&str]) -> Value {
    json!({ "key": key, "kind": "sql", "statements": ["SELECT 1"], "after": after })
}

/// The attempts ready an hour from now, past every backoff, claimed and sorted by task.
pub(crate) async fn claim(db: &TestDb) -> Result<Vec<Claim>, Box<dyn Error>> {
    claim_at(db, Timestamp::now() + SignedDuration::from_hours(1)).await
}

/// The attempts ready at `now`, claimed and sorted by task.
pub(crate) async fn claim_at(db: &TestDb, now: Timestamp) -> Result<Vec<Claim>, Box<dyn Error>> {
    let pass = Dispatch {
        store: &db.store,
        copy: COPY,
        kinds: &[
            TaskKind::Sql,
            TaskKind::Python,
            TaskKind::Container,
            TaskKind::Dbt,
        ],
        placement: &OneCompute,
        workspace_running: WORKSPACE_RUNNING,
        metrics: uncounted(),
    }
    .pass(now, 10)
    .await;
    if pass.search_failed.is_some() || !pass.failed.is_empty() {
        return Err(format!("{pass:?}").into());
    }
    let mut claimed = pass.claimed;
    claimed.sort_by(|a, b| a.attempt.task_key.cmp(&b.attempt.task_key));
    Ok(claimed)
}

pub(crate) async fn claim_one(db: &TestDb) -> Result<Claim, Box<dyn Error>> {
    let mut claims = claim(db).await?;
    match (claims.pop(), claims.is_empty()) {
        (Some(claim), true) => Ok(claim),
        other => Err(format!("not one claim: {other:?} {claims:?}").into()),
    }
}

pub(crate) fn executor(db: &TestDb) -> Executor<'_> {
    Executor {
        store: &db.store,
        copy: COPY,
        metrics: uncounted(),
    }
}

pub(crate) fn failure(class: &str) -> Failure {
    Failure {
        class: class.to_owned(),
        message: "why".to_owned(),
    }
}

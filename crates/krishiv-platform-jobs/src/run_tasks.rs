// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/runs/tasks`: the tasks of several runs in one answer, for a page that shows a row per run and
//! a cell per task.

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::Path;
use axum::response::IntoResponse;
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_types::{ApiError, PlatformId as _, RunId};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use uuid::Uuid;

use crate::api::Attempt;
use crate::jobs::{Jobs, WORKSPACE_USE, bad_field, signed_in, sql_error, workspace_of};
use crate::managed::RUN_OF_THE_USER;
use crate::runs::{ATTEMPT_COLUMNS, OWN_RUNS, attempt_of};

/// The most runs one request names.
pub const MAX_RUNS: usize = 25;

/// `GET /api/v1/w/{ws}/runs/tasks`.
pub static LIST_TASKS_OF_RUNS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/tasks",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(&[QueryParam::required(
    "runs",
    "The runs, as ids with commas between them, at most 25.",
)])
.doc(Doc {
    operation_id: "list_tasks_of_runs",
    summary: "The latest attempt of every task of several runs. A run that is missing, or that the caller may not \
              read, is left out.",
    request: None,
    answers: &[Answer::json(
        200,
        "The runs found, in the order asked.",
        schema::<TasksOfRuns>,
    )],
});

/// The answer of [`LIST_TASKS_OF_RUNS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct TasksOfRuns {
    /// One entry per run found.
    pub items: Vec<TasksOfRun>,
}

/// The tasks of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct TasksOfRun {
    /// The run (`run_…`).
    pub run_id: String,
    /// The latest attempt of each task, by task key. Empty before the run's first attempt.
    pub tasks: Vec<Attempt>,
}

/// The query of [`LIST_TASKS_OF_RUNS`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsQuery {
    #[serde(default)]
    runs: Option<String>,
}

/// Every route of this file.
#[must_use]
pub fn run_tasks_entries() -> Vec<&'static RouteEntry> {
    vec![&LIST_TASKS_OF_RUNS]
}

/// The runs `text` names, each once, in its order.
fn runs_of(text: &str) -> Result<Vec<RunId>, ApiError> {
    let mut seen = BTreeSet::new();
    let mut runs = Vec::new();
    for id in text.split(',') {
        let id = id
            .parse::<RunId>()
            .map_err(|_| bad_field("runs", "must be run ids with commas between them"))?;
        if seen.insert(id.as_uuid()) {
            runs.push(id);
        }
        if runs.len() > MAX_RUNS {
            return Err(bad_field("runs", "names more than 25 runs"));
        }
    }
    Ok(runs)
}

impl Jobs {
    /// The latest attempts of the tasks of those of `runs` the caller may read.
    async fn tasks_of_runs(
        &self,
        caller: Caller,
        ws: Uuid,
        runs: &[RunId],
    ) -> Result<TasksOfRuns, ApiError> {
        let only = self.reach(&caller, "read", ws).await?;
        let asked: Vec<Uuid> = runs.iter().map(RunId::as_uuid).collect();
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let text = if only.is_some() {
            format!(
                "SELECT r.id FROM runs r WHERE {OWN_RUNS} AND {RUN_OF_THE_USER} AND r.id = ANY($3)"
            )
        } else {
            format!("SELECT r.id FROM runs r WHERE {RUN_OF_THE_USER} AND r.id = ANY($1)")
        };
        let mut sql = sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(text));
        if let Some((me, granted)) = only {
            sql = sql.bind(me).bind(granted);
        }
        let found = sql
            .bind(&asked)
            .fetch_all(&mut *tx)
            .await
            .map_err(sql_error)?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT DISTINCT ON (run_id, task_key) run_id, {ATTEMPT_COLUMNS} FROM task_attempts \
             WHERE run_id = ANY($1) ORDER BY run_id, task_key, repair_pass DESC, attempt DESC"
        )))
        .bind(&found)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut tasks: BTreeMap<Uuid, Vec<Attempt>> =
            found.into_iter().map(|run| (run, Vec::new())).collect();
        for row in &rows {
            let run: Uuid = row.try_get("run_id").map_err(sql_error)?;
            tasks.entry(run).or_default().push(attempt_of(row)?);
        }
        let items = runs
            .iter()
            .filter_map(|run| {
                Some(TasksOfRun {
                    run_id: run.to_string(),
                    tasks: tasks.remove(&run.as_uuid())?,
                })
            })
            .collect();
        Ok(TasksOfRuns { items })
    }
}

/// Mounts [`run_tasks_entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_run_tasks<S>(router: ApiRouter<S>, jobs: &Jobs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let jobs = jobs.clone();
    router.mount(
        &LIST_TASKS_OF_RUNS,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              ApiQuery(query): ApiQuery<RunsQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            let runs = query
                .runs
                .as_deref()
                .ok_or_else(|| bad_field("runs", "is required"))
                .and_then(runs_of)
                .map_err(HttpError)?;
            jobs.tasks_of_runs(caller, ws, &runs)
                .await
                .map(|found| ApiJson(found).into_response())
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    #[test]
    fn a_run_named_twice_counts_once_and_the_order_stays() {
        let (a, b) = (
            RunId::from_uuid(Uuid::from_u128(2)),
            RunId::from_uuid(Uuid::from_u128(1)),
        );
        assert_eq!(runs_of(&format!("{a},{b},{a}")).expect("ids"), vec![a, b]);
    }

    #[test]
    fn more_than_25_runs_and_a_text_that_is_no_id_are_refused() {
        let ids = |n: u128| {
            (1..=n)
                .map(|i| RunId::from_uuid(Uuid::from_u128(i)).to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(runs_of(&ids(25)).expect("25 ids").len(), 25);
        assert!(runs_of(&ids(26)).is_err());
        assert!(runs_of("").is_err());
        assert!(runs_of("run_x").is_err());
    }
}

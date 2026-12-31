// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/runs/{run}/tasks/{task_key}/dbt-results`: how each model, test, seed and snapshot of a `dbt`
//! task's attempt ended.
//!
//! It is read from the `run_results.json` that dbt wrote, which the sandbox manager keeps beside the attempt's log. So
//! what removes or holds the log does the same to it, and who reads it is who reads the log: a message may hold what
//! the engine said, which the log has too.

use axum::Extension;
use axum::extract::Path;
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_types::ApiError;
use krishiv_sandbox_protocol::FileName;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::dbt::{DbtNode, DbtSummary, MAX_RESULTS, RESULTS_NAME};
use crate::jobs::{WORKSPACE_USE, internal, signed_in, sql_error, workspace_of};
use crate::logs::{LogsQuery, RunLogs, STORE_WITHIN, log_store_error, unavailable};
use crate::model::AttemptState;
use crate::task_log::{LogKey, LogStore, LogStoreError};

/// Whether results are there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DbtResultsState {
    /// dbt's results were kept.
    Available,
    /// There are none; `reason` says why.
    Unavailable,
}

/// The results of one attempt of a `dbt` task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DbtResults {
    /// Whether results are there.
    pub state: DbtResultsState,
    /// Why there are none, when `state` is `unavailable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// How many models dbt had to run.
    pub models_total: u64,
    /// How many of them failed.
    pub models_failed: u64,
    /// The first model that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_failed_model: Option<String>,
    /// Every model, test, seed and snapshot, in dbt's order.
    pub nodes: Vec<DbtNode>,
    /// The repair pass of the attempt that is answered.
    pub repair_pass: u32,
    /// The attempt in the pass.
    pub attempt: u32,
}

/// The route's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultsQuery {
    pass: Option<u32>,
    attempt: Option<u32>,
}

/// `GET /api/v1/w/{ws}/runs/{run}/tasks/{task_key}/dbt-results`.
pub static GET_TASK_DBT_RESULTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/{run}/tasks/{task_key}/dbt-results",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(&[
    QueryParam::optional("pass", "The repair pass; the newest that fits without it."),
    QueryParam::optional("attempt", "The attempt in the pass; the newest that fits without it."),
])
.doc(Doc {
    operation_id: "get_task_dbt_results",
    summary: "How each model, test, seed and snapshot of a `dbt` task's attempt ended, from dbt's own results. An \
              attempt without them answers `unavailable` and why.",
    request: None,
    answers: &[Answer::json(200, "The attempt's results.", schema::<DbtResults>)],
});

/// What dbt's results of the attempt of `key` say; `None` when none are kept or they do not read.
pub(crate) async fn kept(
    store: &dyn LogStore,
    key: &LogKey,
) -> Result<Option<DbtSummary>, LogStoreError> {
    let name =
        FileName::try_from(RESULTS_NAME.to_owned()).map_err(|e| LogStoreError(e.to_string()))?;
    let body = store.read_result(key, &name, MAX_RESULTS).await?;
    Ok(body.as_deref().and_then(DbtSummary::parse))
}

impl RunLogs {
    async fn dbt_results(
        &self,
        caller: &Caller,
        ws: Uuid,
        (run, task): (&str, &str),
        query: &ResultsQuery,
    ) -> Result<DbtResults, ApiError> {
        let which = LogsQuery::of_attempt(query.pass, query.attempt);
        // Refuses a run the caller may not read and an attempt the run does not have.
        let key = self.attempt(caller, ws, run, task, &which).await?;
        let store = self.store().ok_or_else(unavailable)?;
        let summary = tokio::time::timeout(STORE_WITHIN, kept(&*store, &key))
            .await
            .map_err(|_| unavailable())?
            .map_err(log_store_error)?;
        let reason = match &summary {
            Some(_) => None,
            None => Some(self.why_no_results(&key).await?.to_owned()),
        };
        let summary = summary.unwrap_or_default();
        Ok(DbtResults {
            state: if reason.is_none() {
                DbtResultsState::Available
            } else {
                DbtResultsState::Unavailable
            },
            reason,
            models_total: summary.models_total() as u64,
            models_failed: summary.models_failed() as u64,
            first_failed_model: summary.first_failed_model().map(str::to_owned),
            nodes: summary.nodes,
            repair_pass: key.attempt.repair_pass,
            attempt: key.attempt.attempt,
        })
    }

    async fn why_no_results(&self, key: &LogKey) -> Result<&'static str, ApiError> {
        let mut tx = self
            .jobs()
            .store
            .workspace(key.holder.org_id, key.holder.workspace_id)
            .await
            .map_err(store_error)?;
        let state: String = sqlx::query_scalar(
            "SELECT state FROM task_attempts WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 \
               AND task_key = $4 AND repair_pass = $5 AND attempt = $6",
        )
        .bind(key.holder.org_id)
        .bind(key.holder.workspace_id)
        .bind(key.attempt.run_id)
        .bind(&key.attempt.task_key)
        .bind(i64::from(key.attempt.repair_pass))
        .bind(i64::from(key.attempt.attempt))
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let state = AttemptState::parse(&state)
            .ok_or_else(|| internal("an attempt's state does not read"))?;
        Ok(if state.is_final() {
            "dbt left no results, or they are larger than 10 MiB, damaged or removed with the log; the log has what \
             dbt printed"
        } else {
            "the attempt has not ended"
        })
    }
}

/// Mounts [`GET_TASK_DBT_RESULTS`].
pub(crate) fn mount_dbt_results<S>(
    router: ApiRouter<S>,
    logs: &RunLogs,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let logs = logs.clone();
    router.mount(
        &GET_TASK_DBT_RESULTS,
        move |caller: Option<Extension<Caller>>,
              Path((ws, run, task)): Path<(String, String, String)>,
              ApiQuery(query): ApiQuery<ResultsQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            logs.dbt_results(&caller, ws, (&run, &task), &query)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

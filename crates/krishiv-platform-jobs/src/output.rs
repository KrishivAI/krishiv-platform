// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output`: what was kept of a `sql` task's last result
//! (`capture_result`).
//!
//! One object for each attempt, beside the attempt's log in the task logs' store, so what removes or holds the log
//! does the same to it. It is written before the commit that ends the attempt and is never needed for that commit.
//!
//! **Who reads rows.** The rows were read with the grants, row filters and masks of the principal the attempt ran as, so
//! only that principal reads them back, and each such read leaves a `job.output.read` record. Anyone else who may read the
//! run asks with `rows=false` and gets the state, the count, the size and whether it was cut, without column names.

use axum::Extension;
use axum::extract::Path;
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, schema};
use krishiv_platform_api::task_session::{Captured, CapturedColumn};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::jobs::{WORKSPACE_USE, internal, signed_in, sql_error, workspace_of};
use crate::logs::{LogsQuery, RunLogs, STORE_WITHIN, log_store_error, unavailable};
use crate::model::AttemptState;
use crate::scheduler::Holder;
use crate::task_log::LogKey;

/// What an attempt stored as its output.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Output {
    /// The columns and first rows.
    Captured(Captured),
    /// The engine could not give them.
    Unavailable {
        /// Why.
        reason: String,
    },
}

/// The stored object. It names its own reader, because a repair changes the run's run-as principal and the attempt's
/// rows were read with the grants of the one before.
#[derive(Serialize, Deserialize)]
struct Stored {
    run_as: Uuid,
    #[serde(flatten)]
    output: Output,
}

impl Output {
    /// The bytes that are stored for an attempt that ran as `run_as`.
    pub(crate) fn stored(self, run_as: Uuid) -> Vec<u8> {
        // Strings, numbers and JSON values always serialize.
        serde_json::to_vec(&Stored {
            run_as,
            output: self,
        })
        .unwrap_or_default()
    }
}

/// Whether an output is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputState {
    /// The result was kept.
    Captured,
    /// The task does not ask for its result to be kept.
    NotRequested,
    /// The task asks for it and there is none to give; `reason` says why.
    Unavailable,
}

/// The output of one attempt of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TaskOutput {
    /// Whether an output is there.
    pub state: OutputState,
    /// Why there is none, when `state` is `unavailable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The result's columns; not given with `rows=false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<CapturedColumn>>,
    /// The result's first rows, each cell as a page of a statement's result has it; not given with `rows=false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Vec<Vec<Object>>>)]
    pub rows: Option<Vec<Vec<Value>>>,
    /// How many rows the result has, those left out included.
    pub row_count: u64,
    /// The size of the kept rows.
    pub bytes: u64,
    /// The result had more rows than were kept.
    pub truncated: bool,
    /// The repair pass of the attempt that is answered.
    pub repair_pass: u32,
    /// The attempt in the pass.
    pub attempt: u32,
}

/// The route's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputQuery {
    pass: Option<u32>,
    attempt: Option<u32>,
    rows: Option<bool>,
}

/// `GET /api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output`.
pub static GET_TASK_OUTPUT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output",
    WORKSPACE_USE,
    Audit::AuditedRead("job.output.read"),
)
.phase(2)
.query(&[
    QueryParam::optional("pass", "The repair pass; the newest that fits without it."),
    QueryParam::optional("attempt", "The attempt in the pass; the newest that fits without it."),
    QueryParam::optional(
        "rows",
        "`false` leaves out the columns and rows. They are given only to the principal the attempt ran as.",
    ),
])
.doc(Doc {
    operation_id: "get_task_output",
    summary: "What was kept of the last result of a `sql` task with `capture_result`: at most 100 rows and 1 MiB. \
              Rows are read only by the principal the attempt ran as; anyone else who may read the run passes `rows=false`.",
    request: None,
    answers: &[Answer::json(200, "The attempt's output.", schema::<TaskOutput>)],
});

/// What the database says about the attempt that is asked for.
struct Asked {
    run_as: Uuid,
    requested: bool,
    state: String,
}

impl RunLogs {
    async fn output(
        &self,
        (caller, recorder): (Caller, Recorder),
        ws: Uuid,
        (run, task): (&str, &str),
        query: &OutputQuery,
    ) -> Result<TaskOutput, ApiError> {
        let which = LogsQuery::of_attempt(query.pass, query.attempt);
        // Refuses a run the caller may not read and an attempt the run does not have.
        let key = self.attempt(&caller, ws, run, task, &which).await?;
        let asked = self.asked(&key).await?;
        let rows = query.rows.unwrap_or(true);
        let stored = if asked.requested {
            self.stored_output(&key).await?
        } else {
            None
        };
        // With nothing stored there are no rows to give, and the run's principal stands in.
        let reader = stored.as_ref().map_or(asked.run_as, |s| s.run_as);
        if rows && reader != caller.principal_id {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Only the principal the attempt ran as reads its rows.",
            )
            .with_hint("`rows=false` answers whether there is an output and how large it is."));
        }
        let mut found = TaskOutput {
            state: OutputState::NotRequested,
            reason: None,
            columns: None,
            rows: None,
            row_count: 0,
            bytes: 0,
            truncated: false,
            repair_pass: key.attempt.repair_pass,
            attempt: key.attempt.attempt,
        };
        if !asked.requested {
            return Ok(found);
        }
        found.state = OutputState::Unavailable;
        match stored.map(|s| s.output) {
            None => found.reason = Some(missing(&asked.state).to_owned()),
            Some(Output::Unavailable { reason }) => found.reason = Some(reason),
            Some(Output::Captured(kept)) => {
                found.state = OutputState::Captured;
                found.row_count = kept.row_count;
                found.bytes = kept.bytes;
                found.truncated = kept.truncated;
                if rows {
                    self.read_is_recorded(&recorder, &key, run).await?;
                    found.columns = Some(kept.columns);
                    found.rows = Some(kept.rows);
                }
            }
        }
        Ok(found)
    }

    async fn stored_output(&self, key: &LogKey) -> Result<Option<Stored>, ApiError> {
        let store = self.store().ok_or_else(unavailable)?;
        let body = tokio::time::timeout(STORE_WITHIN, store.read_output(key))
            .await
            .map_err(|_| unavailable())?
            .map_err(log_store_error)?;
        body.map(|b| serde_json::from_slice(&b))
            .transpose()
            .map_err(|_| internal("a stored output does not read"))
    }

    async fn asked(&self, key: &LogKey) -> Result<Asked, ApiError> {
        let Holder {
            org_id,
            workspace_id,
        } = key.holder;
        let attempt = &key.attempt;
        let mut tx = self
            .jobs()
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let row = sqlx::query(
            "SELECT r.run_as_principal, a.job_version_id, a.state FROM task_attempts a \
             JOIN runs r ON r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
             WHERE a.org_id = $1 AND a.workspace_id = $2 AND a.run_id = $3 AND a.task_key = $4 \
               AND a.repair_pass = $5 AND a.attempt = $6",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(attempt.run_id)
        .bind(&attempt.task_key)
        .bind(i64::from(attempt.repair_pass))
        .bind(i64::from(attempt.attempt))
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        let version: Uuid = row.try_get("job_version_id").map_err(sql_error)?;
        let definition = crate::outcome::definition(&mut tx, &key.holder, version)
            .await
            .map_err(|_| internal("an attempt's definition does not read"))?;
        tx.rollback().await.map_err(store_error)?;
        Ok(Asked {
            run_as: row.try_get("run_as_principal").map_err(sql_error)?,
            requested: definition.is_some_and(|d| {
                d.tasks
                    .iter()
                    .any(|t| t.key == attempt.task_key && t.capture_result)
            }),
            state: row.try_get("state").map_err(sql_error)?,
        })
    }

    async fn read_is_recorded(
        &self,
        recorder: &Recorder,
        key: &LogKey,
        run: &str,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .jobs()
            .store
            .workspace(key.holder.org_id, key.holder.workspace_id)
            .await
            .map_err(store_error)?;
        let attempt = format!("{}.{}", key.attempt.repair_pass, key.attempt.attempt);
        recorder
            .record(
                &mut tx,
                &GET_TASK_OUTPUT,
                &Changed {
                    table: RecordTable::Workspace,
                    object: Object {
                        kind: "run",
                        id: Some(run),
                        name: None,
                    },
                    changes: &[],
                    details: &[("task", &key.attempt.task_key), ("attempt", &attempt)],
                    compute_id: None,
                },
            )
            .await
            .map_err(|HttpError(e)| e)?;
        tx.commit().await.map_err(store_error)
    }
}

/// Why an attempt in `state` has no stored output.
fn missing(state: &str) -> &'static str {
    match AttemptState::parse(state) {
        Some(AttemptState::Succeeded) => {
            "the output could not be stored or has been removed with the log"
        }
        Some(state) if state.is_final() => "the attempt did not succeed",
        _ => "the attempt has not ended",
    }
}

/// Mounts [`GET_TASK_OUTPUT`].
pub(crate) fn mount_output<S>(
    router: ApiRouter<S>,
    logs: &RunLogs,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let logs = logs.clone();
    router.mount(
        &GET_TASK_OUTPUT,
        move |caller: Option<Extension<Caller>>,
              Path((ws, run, task)): Path<(String, String, String)>,
              ApiQuery(query): ApiQuery<OutputQuery>,
              recorder: Recorder| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            logs.output((caller, recorder), ws, (&run, &task), &query)
                .await
                .map(ApiJson)
                .map_err(HttpError)
        },
    )
}

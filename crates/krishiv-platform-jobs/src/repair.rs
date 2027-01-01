// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Repair of a finished run (the jobs specification, section 10): `POST /runs/{run}:repair` opens the run again for a new
//! pass over the tasks that did not end well, those that never started, and every task after them. The rest keep their
//! results.
//!
//! **Which definition, as whom.** With `version: current` (the default) the pass runs the job's version of now and as the
//! principal the job runs as now; with `original`, the version and the principal the run started with. The two go
//! together: a definition is only ever accepted from the principal it runs as, so a version never runs as the other
//! one's principal.
//!
//! **Statements that may still run.** While the engine has not confirmed that the session of an earlier attempt is closed,
//! a statement of it may still finish. A repair that would run that attempt's task again is refused
//! ([`KRISHIV_JOB_SESSION_OPEN`]) until the close is confirmed, or until the person accepts it
//! ([`RepairRun::accept_unfinished`]): a member that is gone for good may never confirm it.
//!
//! The transaction locks the job, then the run, the order of a job's delete. What the pass writes is
//! `outcome::reopen`.

use std::collections::BTreeMap;

use crate::record::By;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{Audit, Caller, HttpError, Method, RouteEntry, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{ApiError, ErrorCode, JobId, PlatformId, RunId};
use sqlx::Row as _;
use uuid::Uuid;

use crate::api::{RepairRun, RepairVersion, Run};
use crate::definition::JobDefinition;
use crate::jobs::{
    Jobs, KRISHIV_JOB_LIMIT_EXCEEDED, WORKSPACE_USE, bad_field, internal, object_body,
    parameters_fit, sql_error,
};
use crate::model::RunState;
use crate::outcome::{self, LockedRun, Reopen};
use crate::runs::{ADMISSION, MAX_ACTIVE_RUNS, actor, holder, run_not_found};
use crate::scheduler::ACTIVE;
use crate::scheduler::Holder;

/// The class of a repair of a run that is not over.
pub const KRISHIV_JOB_RUN_NOT_FINAL: &str = "KRISHIV_JOB_RUN_NOT_FINAL";

/// The class of a repair that would run no task.
pub const KRISHIV_JOB_REPAIR_NOTHING_TO_RUN: &str = "KRISHIV_JOB_REPAIR_NOTHING_TO_RUN";

/// The class of a repair of a task whose earlier statements may still run.
pub const KRISHIV_JOB_SESSION_OPEN: &str = "KRISHIV_JOB_SESSION_OPEN";

/// Most repair passes of one run.
pub const MAX_REPAIRS: u32 = 20;

/// `POST /api/v1/w/{ws}/runs/{run}:repair`.
pub static REPAIR_RUN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/runs/{run}:repair",
    WORKSPACE_USE,
    Audit::Action("run.repair"),
)
.phase(2)
.doc(Doc {
    operation_id: "repair_run",
    summary: "Runs the tasks of a finished run that did not succeed again, with every task after them (RUN on its \
              job); the other tasks keep their results. The run is `queued` again, in its next repair pass. Refused \
              while the run is not over, when no task could run, and while an earlier statement of a task to repair \
              may still run (`KRISHIV_JOB_SESSION_OPEN`), unless `accept_unfinished` is set. Answers `202` with the run.",
    request: Some(schema::<RepairRun>),
    answers: &[Answer::json(202, "The queued run.", schema::<Run>)],
});

/// What the new pass runs, and as whom.
#[derive(Debug)]
struct Source {
    version: Uuid,
    run_as: Uuid,
    definition: JobDefinition,
    parameters: BTreeMap<String, String>,
}

fn nothing_to_run(message: &'static str, hint: &'static str) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message)
        .with_class(KRISHIV_JOB_REPAIR_NOTHING_TO_RUN, None)
        .with_hint(hint)
}

fn limit(message: &'static str, hint: &'static str) -> ApiError {
    ApiError::new(ErrorCode::QuotaExceeded, message)
        .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None)
        .with_hint(hint)
}

/// Whether the run may be opened again.
fn may_reopen(run: &LockedRun) -> Result<(), ApiError> {
    match run.state() {
        Some(RunState::Skipped) => Err(nothing_to_run(
            "This run was skipped: it never ran, so nothing of it can be repaired.",
            "Start a new run of the job.",
        )),
        Some(state) if state.is_final() => {
            if run.pass() >= MAX_REPAIRS {
                return Err(limit(
                    "A run is repaired at most 20 times.",
                    "Start a new run of the job.",
                ));
            }
            Ok(())
        }
        _ => Err(
            ApiError::new(ErrorCode::NotReady, "This run is not over yet.")
                .with_class(KRISHIV_JOB_RUN_NOT_FINAL, None)
                .with_hint("Wait for it to end, or cancel it, then repair it."),
        ),
    }
}

/// Every name in `chosen` is a task of `definition`.
fn tasks_exist(definition: &JobDefinition, chosen: &[String]) -> Result<(), ApiError> {
    if chosen.is_empty() {
        return Err(bad_field(
            "tasks",
            "names no task; leave it out to repair all",
        ));
    }
    if chosen
        .iter()
        .all(|key| definition.tasks.iter().any(|t| t.key == *key))
    {
        Ok(())
    } else {
        Err(bad_field(
            "tasks",
            "names a task that the job version to run does not have",
        ))
    }
}

impl Jobs {
    pub(crate) async fn repair_run(
        &self,
        by: By,
        ws: Uuid,
        run: &str,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let id = run.parse::<RunId>().map_err(|_| run_not_found(run))?;
        let body: RepairRun = if body.trim_ascii().is_empty() {
            RepairRun::default()
        } else {
            object_body(body, "a repair")?
        };
        let tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = async {
            let answer = self
                .repair_in(attempt.tx(), &by.caller, ws, (run, id.as_uuid()), &body)
                .await?;
            // Who accepted that an earlier statement may still finish stays on record.
            let details: &[(&str, &str)] = if body.accept_unfinished {
                &[("accept_unfinished", "true")]
            } else {
                &[]
            };
            by.run(attempt.tx(), &REPAIR_RUN, id.as_uuid(), details)
                .await?;
            idempotency::store_answer(attempt.tx(), reservation.as_ref(), &answer).await?;
            Ok(answer)
        }
        .await;
        let id = id.to_string();
        let object = Object {
            kind: "run",
            id: Some(&id),
            name: None,
        };
        let answer = by.end(attempt, &REPAIR_RUN, object, made).await?;
        Ok(answer.into_response())
    }

    /// The repair, in its transaction.
    async fn repair_in(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        (run, id): (&str, Uuid),
        body: &RepairRun,
    ) -> Result<StoredAnswer, ApiError> {
        let found = self.readable_run(tx, caller, ws, run).await?;
        if !self.may_run(tx, caller, ws, id).await? {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Repairing this run needs RUN on its job.",
            ));
        }
        let job = found
            .job_id
            .parse::<JobId>()
            .map_err(|_| internal("a stored job id does not parse"))?
            .as_uuid();
        // A backfill run's backfill is locked before the job, as the Trigger loop and the job's delete do.
        let backfill: Option<Uuid> = sqlx::query_scalar(
            "SELECT backfill_id FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
        )
        .bind(id)
        .bind(caller.org_id)
        .bind(ws)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .flatten();
        if let Some(backfill) = backfill {
            sqlx::query("SELECT 1 FROM backfills WHERE id = $1 FOR UPDATE")
                .bind(backfill)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
        }
        // The job first, as its delete does: a run opened again never outlives it, and two repairs of a job's runs do not
        // both take its last active place.
        let current = sqlx::query(
            "SELECT current_version_id, run_as_principal FROM jobs \
             WHERE org_id = $2 AND workspace_id = $3 AND id = $1 FOR UPDATE",
        )
        .bind(job)
        .bind(caller.org_id)
        .bind(ws)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        let locked = outcome::lock_run(tx, &holder(caller, ws), id)
            .await
            .map_err(store_error)?
            .ok_or_else(|| run_not_found(run))?;
        may_reopen(&locked)?;
        let Some(current) = current else {
            return Err(nothing_to_run(
                "This run's job was deleted, and what the run did with it.",
                "Create the job again and run it.",
            ));
        };
        // A scheduled fire counts and inserts under this lock and not the job's row.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT pg_advisory_xact_lock({ADMISSION})"
        )))
        .bind(job)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        let active: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM runs \
             WHERE org_id = $2 AND workspace_id = $3 AND job_id = $1 AND state IN {ACTIVE} \
               AND trigger_kind <> 'backfill'"
        )))
        .bind(job)
        .bind(caller.org_id)
        .bind(ws)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        // Backfill runs have their own limit and do not count here.
        if backfill.is_none() && active >= MAX_ACTIVE_RUNS {
            return Err(limit(
                "A job has at most 50 active runs.",
                "Wait for a run to end, or cancel one.",
            ));
        }
        let source = source(tx, &holder(caller, ws), id, &current, body.version).await?;
        if let Some(chosen) = &body.tasks {
            tasks_exist(&source.definition, chosen)?;
        }
        let parameters = serde_json::to_value(&source.parameters)
            .map_err(crate::errors::bad_json("run parameters do not serialize"))?;
        let reopen = Reopen {
            version: source.version,
            definition: &source.definition,
            run_as: source.run_as,
            parameters: &parameters,
            tasks: body.tasks.as_deref(),
        };
        outcome::reopen(tx, &holder(caller, ws), actor(caller), locked, &reopen)
            .await
            .map_err(store_error)?
            .ok_or_else(|| {
                nothing_to_run(
                    "No task of this run could run again: each succeeded, or a task before it failed and is not in \
                     the repair.",
                    "Leave `tasks` out to repair every task that did not succeed.",
                )
            })?;
        settle_open_sessions(tx, &holder(caller, ws), id, body.accept_unfinished).await?;
        // The run is active again, so its backfill is not over; a later cancel reaches it.
        if let Some(backfill) = backfill {
            sqlx::query(
                "UPDATE backfills SET ended_at = NULL, force = force AND state = 'stopping', \
                        state = CASE state WHEN 'finished' THEN 'running' WHEN 'stopped' THEN 'stopping' ELSE state END \
                 WHERE id = $1",
            )
            .bind(backfill)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        }
        let run = self
            .find_run(tx, id)
            .await?
            .ok_or_else(|| internal("the run just repaired is not found"))?;
        let answer = StoredAnswer::new(
            StatusCode::ACCEPTED,
            serde_json::to_value(&run)
                .map_err(crate::errors::bad_json("a run does not serialize"))?,
        );
        Ok(answer)
    }
}

/// The sessions of the run `id`, just opened again, that are not confirmed closed and belong to a task of the new pass:
/// refused, or given up when the person accepted that their statements may still finish. The Sweeper closes them still.
async fn settle_open_sessions(
    tx: &mut TenantTx,
    holder: &Holder,
    id: Uuid,
    accepted: bool,
) -> Result<(), ApiError> {
    let open = "r.org_id = $2 AND r.workspace_id = $3 AND r.id = $1 \
                AND a.org_id = r.org_id AND a.workspace_id = r.workspace_id AND a.run_id = r.id AND a.repair_pass < r.repair_pass AND split_part(a.task_key, '.', 1) = ANY(r.repair_set) \
                AND a.engine_session_id IS NOT NULL AND a.session_closed_at IS NULL AND a.close_waived_at IS NULL";
    if accepted {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE task_attempts a SET close_waived_at = now() FROM runs r WHERE {open}"
        )))
        .bind(id)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        return Ok(());
    }
    let waits: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM task_attempts a, runs r WHERE {open})"
    )))
    .bind(id)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if waits {
        return Err(ApiError::new(
            ErrorCode::NotReady,
            "A statement of an earlier attempt of this run may still be running.",
        )
        .with_class(KRISHIV_JOB_SESSION_OPEN, None)
        .with_hint(
            "Repair the run again in a minute. If this stays, set `accept_unfinished`: the old statement may then \
             still finish, next to the repaired task.",
        ));
    }
    Ok(())
}

/// What a repair of the run `id` with `version` executes; `current` is the job's row.
async fn source(
    tx: &mut TenantTx,
    holder: &Holder,
    id: Uuid,
    current: &sqlx::postgres::PgRow,
    version: RepairVersion,
) -> Result<Source, ApiError> {
    // Every run that ran has attempts in pass 0, of the version it started with.
    let row = sqlx::query(
        "SELECT r.run_as_principal, coalesce(r.first_run_as, r.run_as_principal) AS first_run_as, r.parameters, \
                (SELECT a.job_version_id FROM task_attempts a WHERE a.org_id = r.org_id \
                    AND a.workspace_id = r.workspace_id AND a.run_id = r.id AND a.repair_pass = 0 LIMIT 1) \
                    AS first_version, \
                EXISTS (SELECT 1 FROM task_attempts a WHERE a.org_id = r.org_id AND a.workspace_id = r.workspace_id \
                                                        AND a.run_id = r.id AND a.engine_session_id IS NOT NULL \
                                                        AND a.session_closed_at IS NULL) AS stopping \
         FROM runs r WHERE r.org_id = $2 AND r.workspace_id = $3 AND r.id = $1",
    )
    .bind(id)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    let get = |column: &str| row.try_get::<Uuid, _>(column).map_err(sql_error);
    let (version, run_as) = match version {
        RepairVersion::Current => (
            current.try_get("current_version_id").map_err(sql_error)?,
            current.try_get("run_as_principal").map_err(sql_error)?,
        ),
        RepairVersion::Original => (get("first_version")?, get("first_run_as")?),
    };
    // A session is closed as the principal that opened it, which is read from the run.
    if run_as != get("run_as_principal")? && row.try_get("stopping").map_err(sql_error)? {
        return Err(ApiError::new(
            ErrorCode::NotReady,
            "The last queries of this run are still being stopped.",
        )
        .with_class(KRISHIV_JOB_RUN_NOT_FINAL, None)
        .with_hint(
            "Repair the run again in a minute. If this stays, repair it with `version: original`, or start a new run.",
        ));
    }
    let definition = outcome::definition(tx, holder, version)
        .await
        .map_err(store_error)?
        .ok_or_else(|| internal("a job has a version that is missing"))?;
    // The run keeps its values; a parameter the version added has its default.
    let mut parameters: BTreeMap<String, String> =
        serde_json::from_value(row.try_get("parameters").map_err(sql_error)?).map_err(
            crate::errors::bad_json("stored run parameters do not parse"),
        )?;
    for (name, default) in &definition.parameters {
        parameters
            .entry(name.clone())
            .or_insert_with(|| default.clone());
    }
    parameters_fit(&parameters)?;
    Ok(Source {
        version,
        run_as,
        definition,
        parameters,
    })
}

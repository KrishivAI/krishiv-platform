// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What starts runs of a pipeline besides a person: a cron schedule, and a target for how old its tables may be.
//!
//! A trigger asks for a run of every dataset, with the rights of the pipeline's owner, and never for a full refresh.
//! Times are the database's. What is due is found in the database, so a restart loses nothing and two processes start
//! one run.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, record_for};
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::{Caller, HttpError, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::outbox::start_position;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::restore;
use krishiv_platform_types::{ApiError, ErrorCode, PipelineId, PipelineUpdateId, PlatformId as _};
use sqlx::{Row as _, types::Json};
use uuid::Uuid;

use crate::feed::volume_ref;
use crate::{
    api::{PipelineTrigger, PipelineTriggerState, PipelineTriggers, SetPipelineTriggers},
    checks::{bad_field, internal, object_body, principal, sql_error},
    feed::{Watched, answered, due_condition, hear},
    owner::starts_by_itself,
    pause::may_start,
    pipelines::{Pipelines, Row, Target, Which, denied, find, not_by_project},
    record::By,
    routes::SET_TRIGGERS,
    run_state::{Asked, asked_whole},
    runs::{Start, is_continuous},
    seams::Calendar,
};

/// The most triggers that one pipeline has.
/// A stored event trigger: its id, spec and what it watches.
type EventRow = (
    Uuid,
    Json<PipelineTrigger>,
    Option<Uuid>,
    Option<Vec<Uuid>>,
    Option<String>,
    Option<String>,
);

const MOST: usize = 10;
/// The shortest and the longest target lag, in seconds: a minute and 31 days.
const LAG: std::ops::RangeInclusive<i64> = 60..=31 * 24 * 60 * 60;
/// How late a scheduled run may start. One that is later is left out, as for jobs.
const CATCHUP: i64 = 60 * 60 * SECOND;
/// A second in the microseconds that times are counted in here.
const SECOND: i64 = 1_000_000;

/// What a pass over the triggers did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fired {
    /// Runs that it asked for.
    pub started: u32,
    /// Triggers that were due and could not start a run, by their pipeline, and why. One that fails for the same
    /// reason time after time is here the first time only: its `last_error` goes on showing it.
    pub skipped: Vec<(Uuid, String)>,
}

/// What decides whether a pipeline with a target lag needs a run; times and lengths in microseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Lag {
    now: i64,
    target: i64,
    /// When the last run that refreshed everything started.
    fresh_from: Option<i64>,
    /// How long nine in ten of the last 20 of those took at most.
    p90: Option<i64>,
    /// When the newest run ended, if it did not complete.
    left_at: Option<i64>,
}

/// What one trigger came to.
enum Done {
    Nothing,
    /// A run was started.
    Started,
    /// No run was started, and this is newly why.
    Told(String),
}

impl Lag {
    /// Whether a run has to start now for the tables to stay within the target.
    ///
    /// After a run that failed or was stopped the next one waits for as long as the target, so that a pipeline that
    /// cannot run is not started at every pass.
    fn is_due(&self) -> bool {
        if self
            .left_at
            .is_some_and(|left| self.now.saturating_sub(left) < self.target)
        {
            return false;
        }
        self.fresh_from.is_none_or(|from| {
            self.now.saturating_sub(from) > self.target.saturating_sub(self.p90.unwrap_or(0))
        })
    }

    /// Whether the runs are short enough for the target; `None` before one completed.
    fn is_attainable(&self) -> Option<bool> {
        self.p90.map(|p90| p90 <= self.target)
    }
}

impl Pipelines {
    /// These pipelines, able to run on a schedule that `calendar` reads.
    #[must_use]
    pub fn with_calendar(mut self, calendar: Arc<dyn Calendar>) -> Self {
        self.calendar = Some(calendar);
        self
    }

    fn calendar(&self) -> Result<&dyn Calendar, ApiError> {
        self.calendar.as_deref().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Conflict,
                "This installation cannot run pipelines on a schedule.",
            )
        })
    }

    /// The triggers of a pipeline.
    pub(crate) async fn triggers(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<PipelineTriggers, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let found = triggers_of(&mut tx, row.id).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(found)
    }

    /// Replaces the triggers of a pipeline.
    pub(crate) async fn set_triggers(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        // Before the transaction: each reader takes a connection of its own. A refusal is told after the checks of
        // the pipeline.
        let mut watched = Vec::new();
        if let Ok(asked) = object_body::<SetPipelineTriggers>(body, "a pipeline's triggers")
            && asked.triggers.len() <= MOST
        {
            for (at, trigger) in asked.triggers.iter().enumerate() {
                watched.push(self.watched(&by.caller, ws, at, trigger).await);
            }
        }
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .set_triggers_in(
                attempt.tx(),
                &by,
                ws,
                pipeline,
                (body, watched),
                reservation.as_ref(),
            )
            .await;
        let answer = by
            .end(attempt, &SET_TRIGGERS, target.object(), made)
            .await?;
        Ok(answer.into_response())
    }

    async fn set_triggers_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        (body, watched): (&[u8], Vec<Result<Watched, ApiError>>),
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(&by.caller, "write", ws, row.owner).await? {
            return Err(denied(
                "Changing what starts this pipeline needs the right to change it.",
            ));
        }
        not_by_project(&row)?;
        let asked: SetPipelineTriggers = object_body(body, "a pipeline's triggers")?;
        if asked.triggers.len() > MOST {
            return Err(bad_field("triggers", "has more than 10 triggers"));
        }
        let now = database_now(tx).await?;
        let mut lags = 0;
        let mut next = Vec::with_capacity(asked.triggers.len());
        for (at, trigger) in asked.triggers.iter().enumerate() {
            next.push(match trigger {
                PipelineTrigger::Cron {
                    expression,
                    time_zone,
                } => {
                    let fire =
                        self.calendar()?
                            .next(expression, time_zone, now)
                            .map_err(|problem| {
                                bad_field(
                                    &format!("triggers[{at}]"),
                                    &format!("is refused: {problem}"),
                                )
                            })?;
                    Some(fire.ok_or_else(|| {
                        bad_field(
                            &format!("triggers[{at}].expression"),
                            "matches no date to come",
                        )
                    })?)
                }
                PipelineTrigger::TargetLag { seconds } => {
                    lags += 1;
                    if !LAG.contains(seconds) {
                        return Err(bad_field(
                            &format!("triggers[{at}].seconds"),
                            "is not between 60 and 2,678,400",
                        ));
                    }
                    None
                }
                PipelineTrigger::JobFinished { .. }
                | PipelineTrigger::TableUpdated { .. }
                | PipelineTrigger::FileArrived { .. } => None,
            });
        }
        if lags > 1 {
            return Err(bad_field("triggers", "has more than one target lag"));
        }
        let watched = watched.into_iter().collect::<Result<Vec<_>, _>>()?;
        let own: Vec<Uuid> = sqlx::query_scalar(
            "SELECT target_table_id FROM dataset_sources WHERE pipeline_id = $1 AND target_table_id IS NOT NULL",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        for (at, one) in watched.iter().enumerate() {
            if one
                .tables()
                .is_some_and(|t| t.iter().any(|t| own.contains(t)))
            {
                return Err(bad_field(
                    &format!("triggers[{at}].tables"),
                    "names a table that this pipeline writes",
                ));
            }
        }
        // An event trigger that stays as it is keeps its row, and with it what it has heard.
        let mut old: Vec<EventRow> = sqlx::query_as(
            "SELECT id, spec, upstream_job_id, watched_tables, volume_ref, volume_prefix \
             FROM pipeline_triggers WHERE pipeline_id = $1 \
             AND kind IN ('job_finished', 'table_updated', 'file_arrived')",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        let mut kept = Vec::new();
        let mut added = Vec::new();
        for ((trigger, next), watched) in asked.triggers.iter().zip(next).zip(watched) {
            let same = old
                .iter()
                .position(|(_, Json(spec), job, tables, volume, prefix)| {
                    spec == trigger
                        && *job == watched.job()
                        && tables.as_deref() == watched.tables()
                        && *volume == watched.volume().map(volume_ref)
                        && prefix.as_deref() == watched.volume().map(|v| v.prefix.as_str())
                });
            match same {
                Some(at) => kept.push(old.swap_remove(at).0),
                None => added.push((trigger, next, watched)),
            }
        }
        sqlx::query("DELETE FROM pipeline_triggers WHERE pipeline_id = $1 AND NOT id = ANY ($2)")
            .bind(row.id)
            .bind(&kept)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let position = start_position(tx).await.map_err(store_error)?;
        for (trigger, next, watched) in added {
            sqlx::query(
                "INSERT INTO pipeline_triggers (org_id, workspace_id, id, pipeline_id, kind, spec, next_fire_at, \
                 created_by, upstream_job_id, watched_tables, volume_ref, volume_prefix, feed_position) \
                 VALUES ($1, $2, $3, $4, $5, $6, \
                 timestamptz 'epoch' + $7 * interval '1 microsecond', $8, $9, $10, $11, $12, $13)",
            )
            .bind(by.caller.org_id)
            .bind(ws)
            .bind(Uuid::now_v7())
            .bind(row.id)
            .bind(trigger.kind())
            .bind(Json(trigger))
            .bind(next.map(Timestamp::as_microsecond))
            .bind(by.caller.principal_id)
            .bind(watched.job())
            .bind(watched.tables())
            .bind(watched.volume().map(volume_ref))
            .bind(watched.volume().map(|v| v.prefix.clone()))
            .bind((watched != Watched::Nothing).then_some(position))
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        }
        let set = serde_json::to_string(&asked.triggers)
            .map_err(|_| internal("triggers do not serialize"))?;
        by.pipeline(
            tx,
            &SET_TRIGGERS,
            (row.id, &row.name),
            &[],
            &[("triggers", &set)],
        )
        .await?;
        let body = serde_json::to_value(triggers_of(tx, row.id).await?)
            .map_err(|_| internal("triggers do not serialize"))?;
        let answer = StoredAnswer::new(StatusCode::OK, body);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    /// Starts the runs that are due.
    ///
    /// A trigger that cannot start its run does not keep the others from theirs. While the install is held after a
    /// restore nothing starts: the engine may be the one that another install uses.
    ///
    /// # Errors
    /// The database cannot be asked which triggers there are.
    pub async fn fire_triggers(&self) -> Result<Fired, ApiError> {
        let mut fired = Fired::default();
        if self.runs.is_none() {
            return Ok(fired);
        }
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(fired);
        }
        let events = due_condition();
        let active = starts_by_itself!("p");
        let found: Vec<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT t.org_id, t.workspace_id, t.pipeline_id, t.id FROM pipeline_triggers t \
             JOIN pipelines p ON p.org_id = t.org_id AND p.workspace_id = t.workspace_id AND p.id = t.pipeline_id \
             WHERE p.deleted_at IS NULL AND (t.next_fire_at <= now() \
             OR (t.kind = 'target_lag' AND {active}) OR ({events})) \
             ORDER BY t.next_fire_at NULLS LAST, t.org_id, t.workspace_id, t.id"
        )))
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        for (org, ws, pipeline, id) in found {
            let (reader, reads) = match self.reader(org, ws, id).await {
                Ok(asked) => asked,
                Err(e) => {
                    // Nobody was asked about, so nothing is noted and it stays due.
                    fired.skipped.push((pipeline, e.message().to_owned()));
                    continue;
                }
            };
            let of = (org, ws, pipeline, id);
            let tried = match reads {
                Ok(()) => self.fire(of, reader, None).await,
                Err(e) => Err(e),
            };
            let done = match tried {
                Err(e) => {
                    let why = e.message().to_owned();
                    // Its transaction is gone, and with it the move to the next time.
                    self.fire(of, reader, Some(&why))
                        .await
                        .map_err(|e| format!("{why} (which could not be noted: {})", e.message()))
                }
                Ok(done) => Ok(done),
            };
            match done {
                Ok(Done::Started) => fired.started += 1,
                Ok(Done::Told(why)) => fired.skipped.push((pipeline, why)),
                Ok(Done::Nothing) => {}
                Err(why) => fired.skipped.push((pipeline, why)),
            }
        }
        Ok(fired)
    }

    /// Starts the run of one trigger if it is still due. With `failed`, why that could not be done, it starts nothing
    /// and notes it. `reader` is the owner whose right to read was asked about, whatever the answer was.
    async fn fire(
        &self,
        (org, ws, pipeline, id): (Uuid, Uuid, Uuid, Uuid),
        reader: Option<Uuid>,
        failed: Option<&str>,
    ) -> Result<Done, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        // The pipeline first, as every request does.
        let text = PipelineId::from_uuid(pipeline).to_string();
        let Some(row) = find(&mut tx, &text, Which::LiveLocked).await? else {
            return Ok(Done::Nothing);
        };
        let found: Option<(Json<PipelineTrigger>, Option<i64>)> = sqlx::query_as(
            "SELECT spec, (extract(epoch FROM next_fire_at) * 1000000)::bigint FROM pipeline_triggers \
             WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        let Some((Json(trigger), at)) = found else {
            return Ok(Done::Nothing);
        };
        let now = database_now(&mut tx).await?;
        // Nothing is said of a pipeline that is not to run: its page shows that it is paused.
        let runs = row.engine_state.is_some()
            && may_start(&row).is_ok()
            && !is_continuous(&mut tx, row.id).await?;
        let mut lost = None;
        let mut heard = false;
        let due = match &trigger {
            PipelineTrigger::Cron {
                expression,
                time_zone,
            } => {
                let Some(at) = at.filter(|at| *at <= now.as_microsecond()) else {
                    return Ok(Done::Nothing);
                };
                let next = match self.calendar() {
                    Ok(calendar) => match calendar.next(expression, time_zone, now) {
                        Ok(Some(next)) if next <= now => {
                            Err("The schedule gives no time that is still to come.".to_owned())
                        }
                        next => next.map(|next| next.map(Timestamp::as_microsecond)),
                    },
                    // It stays due, for when the installation has a calendar again.
                    Err(_) if failed.is_some() => Ok(Some(at)),
                    Err(none) => return Err(none),
                };
                let next = match next {
                    Ok(next) => next,
                    // Trying again would say the same: it waits for another schedule.
                    Err(_) if failed.is_some() => None,
                    Err(problem) => return Err(ApiError::new(ErrorCode::Conflict, problem)),
                };
                sqlx::query(
                    "UPDATE pipeline_triggers SET next_fire_at = timestamptz 'epoch' + $2 * interval '1 microsecond' \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(next)
                .execute(&mut *tx)
                .await
                .map_err(sql_error)?;
                now.as_microsecond().saturating_sub(at) <= CATCHUP
            }
            PipelineTrigger::TargetLag { seconds } => {
                !has_open_run(&mut tx, row.id).await?
                    && lag(&mut tx, row.id, *seconds).await?.is_due()
            }
            PipelineTrigger::JobFinished { .. }
            | PipelineTrigger::TableUpdated { .. }
            | PipelineTrigger::FileArrived { .. } => {
                // It has another owner than the one who was asked about, or was resumed since: the next pass asks. What
                // was refused to the owner before takes no event from the new one.
                if (runs || failed.is_some()) && reader != Some(row.owner) {
                    return Ok(Done::Nothing);
                }
                heard = true;
                let said = hear(&mut tx, id, &trigger, now).await?;
                lost = said.lost;
                said.due && !has_open_run(&mut tx, row.id).await?
            }
        };
        let starts = due && runs && failed.is_none();
        if starts {
            self.start_for(&mut tx, ws, org, &row, &trigger).await?;
        }
        if heard && (starts || failed.is_some()) {
            answered(&mut tx, id, starts).await?;
        }
        let failed = failed.or(lost).map(str::to_owned);
        let mut news = false;
        if starts || failed.is_some() {
            news = sqlx::query(
                "UPDATE pipeline_triggers SET last_error = $2 WHERE id = $1 AND last_error IS DISTINCT FROM $2",
            )
            .bind(id)
            .bind(failed.as_deref())
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?
            .rows_affected()
                > 0;
        }
        tx.commit().await.map_err(store_error)?;
        Ok(match failed {
            _ if starts => Done::Started,
            Some(why) if news => Done::Told(why),
            _ => Done::Nothing,
        })
    }

    async fn start_for(
        &self,
        tx: &mut TenantTx,
        ws: Uuid,
        org: Uuid,
        row: &Row,
        trigger: &PipelineTrigger,
    ) -> Result<(), ApiError> {
        // A request is let in by its session; nobody has looked at this one yet.
        let acts: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM principals p WHERE p.id = $2 AND p.state = 'active' \
             AND (p.kind <> 'person' OR EXISTS (SELECT FROM workspace_memberships_of($1, $2))))",
        )
        .bind(ws)
        .bind(row.owner)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if !acts {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The owner of the pipeline is no longer active in this workspace, and its runs run as the owner.",
            ));
        }
        let caller = Caller {
            org_id: org,
            principal_id: row.owner,
        };
        let start = Start {
            trigger: trigger.kind(),
            asked: Asked {
                datasets: Vec::new(),
                include_downstream: false,
                full_refresh: Vec::new(),
            },
            confirmed: &[],
            reason: None,
        };
        let started = self.start(tx, &caller, ws, row, start).await?;
        let id = PipelineId::from_uuid(row.id).to_string();
        let run = PipelineUpdateId::from_uuid(started.id).to_string();
        let owner = principal(row.owner, row.owner_kind.as_deref(), None).id;
        record_for(
            tx,
            row.owner,
            "pipeline.run",
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "pipeline",
                    id: Some(&id),
                    name: Some(&row.name),
                },
                changes: &[],
                details: &[
                    ("run", &run),
                    ("version", &started.version.to_string()),
                    ("owner", &owner),
                    ("trigger", trigger.kind()),
                ],
                compute_id: None,
            },
        )
        .await?;
        Ok(())
    }
}

async fn database_now(tx: &mut TenantTx) -> Result<Timestamp, ApiError> {
    let now: i64 = sqlx::query_scalar("SELECT (extract(epoch FROM now()) * 1000000)::bigint")
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    Timestamp::from_microsecond(now).map_err(|_| internal("the database's time is out of range"))
}

async fn has_open_run(tx: &mut TenantTx, pipeline: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM updates WHERE pipeline_id = $1 \
         AND state NOT IN ('completed', 'failed', 'cancelled'))",
    )
    .bind(pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// How a pipeline stands against a target of `seconds`. Only runs of every dataset count: another leaves some as old
/// as they were.
async fn lag(tx: &mut TenantTx, pipeline: Uuid, seconds: i64) -> Result<Lag, ApiError> {
    let (now, fresh_from, p90, left_at) = sqlx::query_as(
        concat!("WITH whole AS (SELECT u.started_at, u.ended_at FROM updates u WHERE u.pipeline_id = $1 \
             AND u.state = 'completed' AND ", asked_whole!("u"), " AND u.started_at IS NOT NULL \
             ORDER BY u.started_at DESC LIMIT 20), \
         newest AS (SELECT state, ended_at FROM updates WHERE pipeline_id = $1 AND ended_at IS NOT NULL \
             ORDER BY ended_at DESC LIMIT 1) \
         SELECT (extract(epoch FROM now()) * 1000000)::bigint, \
             (SELECT (extract(epoch FROM max(started_at)) * 1000000)::bigint FROM whole), \
             (SELECT (percentile_cont(0.9) WITHIN GROUP (ORDER BY extract(epoch FROM ended_at - started_at)) \
                 * 1000000)::bigint FROM whole), \
             (SELECT (extract(epoch FROM ended_at) * 1000000)::bigint FROM newest WHERE state <> 'completed')"),
    )
    .bind(pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(Lag {
        now,
        target: seconds.saturating_mul(SECOND),
        fresh_from,
        p90,
        left_at,
    })
}

async fn triggers_of(tx: &mut TenantTx, pipeline: Uuid) -> Result<PipelineTriggers, ApiError> {
    let rows = sqlx::query(
        "SELECT spec, (extract(epoch FROM next_fire_at) * 1000000)::bigint AS next, last_error \
         FROM pipeline_triggers WHERE pipeline_id = $1 ORDER BY id",
    )
    .bind(pipeline)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let mut triggers = Vec::with_capacity(rows.len());
    for row in rows {
        let Json(trigger): Json<PipelineTrigger> = row.try_get("spec").map_err(sql_error)?;
        let next: Option<i64> = row.try_get("next").map_err(sql_error)?;
        let attainable = match &trigger {
            PipelineTrigger::TargetLag { seconds } => {
                lag(tx, pipeline, *seconds).await?.is_attainable()
            }
            PipelineTrigger::Cron { .. }
            | PipelineTrigger::JobFinished { .. }
            | PipelineTrigger::TableUpdated { .. }
            | PipelineTrigger::FileArrived { .. } => None,
        };
        triggers.push(PipelineTriggerState {
            trigger: trigger.into(),
            next_run_at: next.map(time_text).transpose()?,
            attainable,
            last_error: row.try_get("last_error").map_err(sql_error)?,
        });
    }
    Ok(PipelineTriggers { triggers })
}

#[cfg(test)]
mod tests {
    use super::{Lag, SECOND};

    fn lag(now: i64, fresh_from: Option<i64>, p90: Option<i64>, left_at: Option<i64>) -> Lag {
        Lag {
            now: now * SECOND,
            target: 600 * SECOND,
            fresh_from: fresh_from.map(|s| s * SECOND),
            p90: p90.map(|s| s * SECOND),
            left_at: left_at.map(|s| s * SECOND),
        }
    }

    #[test]
    fn a_pipeline_that_never_completed_is_due() {
        assert!(lag(10_000, None, None, None).is_due());
    }

    #[test]
    fn a_run_starts_early_enough_to_end_within_the_target() {
        assert!(!lag(10_480, Some(10_000), Some(120), None).is_due());
        assert!(lag(10_481, Some(10_000), Some(120), None).is_due());
    }

    #[test]
    fn runs_longer_than_the_target_follow_one_another() {
        let slow = lag(10_700, Some(10_000), Some(700), None);
        assert!(slow.is_due());
        assert_eq!(slow.is_attainable(), Some(false));
        assert_eq!(lag(0, None, None, None).is_attainable(), None);
        assert_eq!(lag(0, None, Some(600), None).is_attainable(), Some(true));
    }

    #[test]
    fn a_run_that_did_not_complete_holds_the_next_one_back() {
        assert!(!lag(10_599, Some(9_000), Some(60), Some(10_000)).is_due());
        assert!(lag(10_600, Some(9_000), Some(60), Some(10_000)).is_due());
        assert!(!lag(10_001, None, None, Some(10_000)).is_due());
    }
}

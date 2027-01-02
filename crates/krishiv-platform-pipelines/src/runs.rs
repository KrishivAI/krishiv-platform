// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Asking for a run of a pipeline, stopping it, and reading what the runs did.
//!
//! A run is a job run (see [`crate::seams::Queue`]): this module writes down what is asked, and `advance` carries it
//! out. A pipeline has at most one run under way and one that waits; asking again adds to the one that waits.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use axum::{
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use krishiv_platform_api::{
    Caller, HttpError,
    audited::Attempt,
    idempotency::{self, StoredAnswer},
    lineage::LineageSink,
    page::{decode, encode, filters_of},
    store_error, time_text,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, Page, PageSize, PipelineUpdateId, PlatformId as _,
};
use serde_json::json;
use sqlx::{Row as _, postgres::PgRow};
use uuid::Uuid;

use crate::{
    advance::{Ending, end_unstarted},
    api::{DatasetRefresh, PipelineRun, RunPipeline, StoppedRuns},
    checks::{after_of, bad_field, internal, object_body, principal, sql_error},
    deploy::{MAX_REASON, refused, subject_of},
    engine_calls::Calls,
    measure,
    owner::{owner_inactive, run_owner},
    pause::may_start,
    pipelines::{PageQuery, Pipelines, Row, Target, Which, denied},
    plan::Planned,
    record::By,
    routes::{RUN, STOP},
    run_state::{Asked, asked_whole, every, select, unconfirmed},
    seams::{Queue, Runs},
    settle::{STANDING_COLUMNS, Version},
};

/// The class of a refusal where no engine can run a pipeline.
pub const RUN_UNAVAILABLE: &str = "KRISHIV_PIPELINE_RUN_UNAVAILABLE";

/// The class of a start that is refused because the pipeline runs without an end.
pub const CONTINUOUS: &str = "KRISHIV_PIPELINE_CONTINUOUS";

/// Whether the pipeline runs without an end, so that nothing but its supervisor starts it.
pub(crate) async fn is_continuous(tx: &mut TenantTx, id: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar("SELECT mode = 'continuous' FROM pipelines WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)
}

/// The class of a refusal because the pipeline has a run that is not over.
pub const RUN_ACTIVE: &str = "KRISHIV_PIPELINE_RUN_ACTIVE";
/// The class of a full refresh that can lose rows and was not confirmed.
pub const MAY_LOSE_DATA: &str = "KRISHIV_PIPELINE_FULL_REFRESH_MAY_LOSE_DATA";
/// The class of a refusal of a run of a pipeline that was never deployed.
pub const NOT_DEPLOYED: &str = "KRISHIV_PIPELINE_NOT_DEPLOYED";

/// What runs need besides what a deploy needs.
#[derive(Clone)]
pub(crate) struct Working {
    pub(crate) runs: Calls,
    pub(crate) queue: Arc<dyn Queue>,
    pub(crate) lineage: Arc<dyn LineageSink>,
}

/// What a run is started for.
pub(crate) struct Start<'a> {
    /// The kind of its trigger, such as `manual`.
    pub(crate) trigger: &'static str,
    pub(crate) asked: Asked,
    /// The datasets that may lose rows by their full refresh.
    pub(crate) confirmed: &'a [String],
    pub(crate) reason: Option<&'a str>,
}

/// The run that a start queued or joined.
pub(crate) struct Started {
    pub(crate) id: Uuid,
    /// The number of the version that is live.
    pub(crate) version: i32,
    /// What the run is for now, with what it was already for.
    pub(crate) wanted: Asked,
}

const RUN_SELECT: &str = "SELECT u.id, u.state, u.wait_reason, u.trigger_kind, u.requested_by, u.run_as, \
     u.requested_datasets, u.include_downstream, u.selected_datasets, u.full_refresh, u.reason, \
     u.cancel_requested_at IS NOT NULL AS cancel_requested, u.error_class, u.error_message, v.number, \
     u.pipeline_version_id IS NOT NULL AS selected, c.kind, c.name, \
     (extract(epoch FROM u.queued_at) * 1000000)::bigint AS queued_us, \
     (extract(epoch FROM u.started_at) * 1000000)::bigint AS started_us, \
     (extract(epoch FROM u.ended_at) * 1000000)::bigint AS ended_us, u.job_run_id IS NULL AS continuous, \
     CASE WHEN u.job_run_id IS NULL AND u.ended_at IS NULL THEN (SELECT count(*) FROM updates r \
     WHERE r.org_id = u.org_id AND r.workspace_id = u.workspace_id AND r.pipeline_id = u.pipeline_id \
     AND r.cause = 'restart' AND r.queued_at > now() - interval '1 hour') END AS restarts, \
     CASE WHEN u.job_run_id IS NULL AND u.ended_at IS NULL THEN (SELECT a.compute_id FROM update_asks a \
     WHERE a.org_id = u.org_id AND a.workspace_id = u.workspace_id AND a.pipeline_id = u.pipeline_id \
     AND a.update_id = u.id ORDER BY a.token DESC LIMIT 1) END AS compute_id \
     FROM updates u LEFT JOIN principals c ON c.org_id = u.org_id AND c.id = u.requested_by \
     LEFT JOIN pipeline_versions v ON v.org_id = u.org_id AND v.workspace_id = u.workspace_id \
     AND v.id = u.pipeline_version_id WHERE u.pipeline_id = $1";

/// What a caller may see of the runs of a pipeline.
pub(crate) struct Sight {
    /// The datasets the caller may see; `None` for every one.
    pub(crate) datasets: Option<BTreeSet<String>>,
    /// Whether the caller may read the errors' texts, which can hold values of rows: it takes the right to read every
    /// source, and a pipeline that reads a connection shows them to nobody.
    messages: bool,
}

impl Sight {
    fn sees(&self, name: &str) -> bool {
        self.datasets
            .as_ref()
            .is_none_or(|seen| seen.contains(name))
    }

    fn of(&self, mut names: Vec<String>) -> Vec<String> {
        names.retain(|name| self.sees(name));
        names
    }
}

impl Pipelines {
    /// These pipelines, able to run through `runs`, as job runs of `queue`, with what they read and wrote told to
    /// `lineage`.
    #[must_use]
    pub fn with_runs(
        mut self,
        runs: Arc<dyn Runs>,
        queue: Arc<dyn Queue>,
        lineage: Arc<dyn LineageSink>,
    ) -> Self {
        self.runs = Some(Working {
            runs: Calls::new(runs),
            queue,
            lineage,
        });
        self
    }

    /// The same, where no call to an engine about a run is waited for longer than `most`. Without this each has the
    /// limit that suits it.
    #[must_use]
    pub fn with_engine_answers_within(mut self, most: Duration) -> Self {
        self.runs = self.runs.map(|working| Working {
            runs: working.runs.at_most(most),
            ..working
        });
        self
    }

    pub(crate) fn working(&self) -> Result<&Working, ApiError> {
        self.runs.as_ref().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Conflict,
                "This installation cannot run pipelines yet.",
            )
            .with_class(RUN_UNAVAILABLE, None)
        })
    }

    /// Asks for a run.
    pub(crate) async fn run(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let asked: RunPipeline = object_body(body, "a run")?;
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .run_in(attempt.tx(), &by, ws, pipeline, asked, reservation.as_ref())
            .await;
        let answer = by.end(attempt, &RUN, target.object(), made).await?;
        Ok(answer.into_response())
    }

    async fn run_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        asked: RunPipeline,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(&by.caller, "write", ws, row.owner).await? {
            return Err(denied(
                "Running this pipeline needs the right to change it.",
            ));
        }
        let full = !asked.full_refresh.is_empty();
        if full && !self.may(&by.caller, "manage", ws, row.owner).await? {
            return Err(denied(
                "A full refresh empties tables first, and needs the right to manage this pipeline.",
            ));
        }
        let reason = asked
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty());
        if reason.is_some_and(|r| r.chars().count() > MAX_REASON) {
            return Err(bad_field("reason", "is longer than 1,024 characters"));
        }
        if reason.is_some_and(|r| r.contains('\0')) {
            return Err(bad_field("reason", "has a NUL"));
        }
        if full && reason.is_none() {
            return Err(bad_field("reason", "is required with full_refresh"));
        }
        if asked
            .confirm_data_loss
            .iter()
            .any(|name| !asked.full_refresh.contains(name))
        {
            return Err(bad_field(
                "confirm_data_loss",
                "names a dataset that is not in full_refresh",
            ));
        }
        let started = self
            .start(
                tx,
                &by.caller,
                ws,
                &row,
                Start {
                    trigger: "manual",
                    asked: Asked {
                        datasets: asked.datasets,
                        include_downstream: asked.include_downstream,
                        full_refresh: asked.full_refresh,
                    },
                    confirmed: &asked.confirm_data_loss,
                    reason,
                },
            )
            .await?;
        let Started {
            id,
            version,
            wanted,
        } = started;

        let run_id = PipelineUpdateId::from_uuid(id).to_string();
        let owner = principal(row.owner, row.owner_kind.as_deref(), None).id;
        let number = version.to_string();
        let datasets = wanted.datasets.join(", ");
        let full_refresh = wanted.full_refresh.join(", ");
        let mut details = vec![
            ("run", run_id.as_str()),
            ("version", number.as_str()),
            ("owner", owner.as_str()),
            (
                "datasets",
                if datasets.is_empty() {
                    "all"
                } else {
                    &datasets
                },
            ),
        ];
        if full {
            details.push(("full_refresh", &full_refresh));
        }
        if let Some(reason) = reason {
            details.push(("reason", reason));
        }
        by.pipeline(tx, &RUN, (row.id, &row.name), &[], &details)
            .await?;

        let sight = self.sight(tx, &by.caller, ws, &row).await?;
        let body = one(tx, row.id, id, &sight).await?;
        store(tx, reservation, StatusCode::ACCEPTED, &body).await
    }

    /// Queues a run of a pipeline, or joins the one that waits, whoever or whatever asks. The caller has checked the
    /// rights and writes the audit record.
    pub(crate) async fn start(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        row: &Row,
        start: Start<'_>,
    ) -> Result<Started, ApiError> {
        let working = self.working()?;
        let (version, plan) = live_plan(tx, row.id).await?;
        may_start(row)?;
        // A request is let in by its session, but the run has the owner's rights, and nobody has looked at the owner.
        if !row.owner_acts {
            return Err(owner_inactive());
        }
        if is_continuous(tx, row.id).await? {
            return Err(
                ApiError::new(ErrorCode::Conflict, "This pipeline runs continuously.")
                    .with_class(CONTINUOUS, None)
                    .with_hint("Pause and resume it to start it again."),
            );
        }
        let Start {
            trigger,
            asked: mut wanted,
            confirmed,
            reason,
        } = start;
        let full = !wanted.full_refresh.is_empty();
        select(&plan.run, &wanted)?;
        let open = unconfirmed(&plan.run, &wanted.full_refresh, confirmed);
        if !open.is_empty() {
            return Err(may_lose_data(&open));
        }

        let mut waiting = sqlx::query(
            concat!(
                "SELECT u.id, u.job_run_id, u.requested_datasets, u.include_downstream, u.full_refresh, ",
                asked_whole!("u"),
                " AS whole, ",
                run_owner!("u"),
                " AS owner_principal \
                 FROM updates u WHERE u.pipeline_id = $1 AND u.state IN ('queued', 'waiting') FOR UPDATE"
            ),
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        // One whose job run is over will never start: joining it would lose this request.
        if let Some(left) = &waiting {
            let job_run: Option<Uuid> = left.try_get("job_run_id").map_err(sql_error)?;
            let end = match job_run {
                Some(job_run) => working.queue.ended(tx, job_run).await?,
                None => None,
            };
            let id: Uuid = left.try_get("id").map_err(sql_error)?;
            if let Some(end) = end {
                end_unstarted(tx, id, &Ending::of_job(&end)).await?;
                waiting = None;
            } else if !row.works_for(left.try_get("owner_principal").map_err(sql_error)?) {
                // Nor will one that the owner before was asked for: its next step ends it.
                end_unstarted(tx, id, &Ending::CANCELLED).await?;
                if let Some(job_run) = job_run {
                    let subject = subject_of(caller.org_id, ws, row);
                    working.queue.cancel(tx, caller, &subject, job_run).await?;
                }
                waiting = None;
            }
        }
        let id = if let Some(waiting) = waiting {
            let id: Uuid = waiting.try_get("id").map_err(sql_error)?;
            let whole;
            (wanted, whole) = joined(
                Asked {
                    datasets: waiting.try_get("requested_datasets").map_err(sql_error)?,
                    include_downstream: waiting.try_get("include_downstream").map_err(sql_error)?,
                    full_refresh: waiting.try_get("full_refresh").map_err(sql_error)?,
                },
                waiting.try_get("whole").map_err(sql_error)?,
                wanted,
                || every(&plan.run),
            );
            sqlx::query(
                "UPDATE updates SET requested_datasets = $2, include_downstream = $3, full_refresh = $4, \
                 reason = CASE WHEN $6 THEN $5 ELSE coalesce(reason, $5) END, every_dataset = $7 WHERE id = $1",
            )
            .bind(id)
            .bind(&wanted.datasets)
            .bind(wanted.include_downstream)
            .bind(&wanted.full_refresh)
            .bind(reason)
            // The first reason stays, except that a full refresh is always explained by its own.
            .bind(full)
            .bind(whole)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            id
        } else {
            let subject = subject_of(caller.org_id, ws, row);
            let job_run = working.queue.enqueue(tx, caller, &subject).await?;
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
                 requested_datasets, include_downstream, full_refresh, reason, request_id, every_dataset, \
                 owner_principal) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
            )
            .bind(caller.org_id)
            .bind(ws)
            .bind(id)
            .bind(row.id)
            .bind(job_run)
            .bind(trigger)
            .bind(caller.principal_id)
            .bind(&wanted.datasets)
            .bind(wanted.include_downstream)
            .bind(&wanted.full_refresh)
            .bind(reason)
            .bind(Uuid::now_v7())
            .bind(wanted.whole())
            .bind(row.owner)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            event(tx, (caller.org_id, ws, id), "queued", None, &json!({})).await?;
            id
        };

        Ok(Started {
            id,
            version: version.number,
            wanted,
        })
    }

    /// Stops the run under way and the one that waits.
    pub(crate) async fn stop(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .stop_in(attempt.tx(), &by, ws, pipeline, reservation.as_ref())
            .await;
        let answer = by.end(attempt, &STOP, target.object(), made).await?;
        Ok(answer.into_response())
    }

    async fn stop_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(&by.caller, "write", ws, row.owner).await? {
            return Err(denied(
                "Stopping this pipeline needs the right to change it.",
            ));
        }
        let working = self.working()?;
        let subject = subject_of(by.caller.org_id, ws, &row);
        let open = sqlx::query(
            "SELECT id, state, job_run_id FROM updates WHERE pipeline_id = $1 AND ended_at IS NULL \
             ORDER BY queued_at, id FOR UPDATE",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        let mut stopped = StoppedRuns {
            cancelled: None,
            stopping: None,
        };
        for run in open {
            let id: Uuid = run.try_get("id").map_err(sql_error)?;
            let state: String = run.try_get("state").map_err(sql_error)?;
            let job_run: Option<Uuid> = run.try_get("job_run_id").map_err(sql_error)?;
            let text = PipelineUpdateId::from_uuid(id).to_string();
            if matches!(state.as_str(), "queued" | "waiting") {
                cancel_waiting(tx, (by.caller.org_id, ws, id)).await?;
                stopped.cancelled = Some(text);
            } else {
                sqlx::query(
                    "UPDATE updates SET cancel_requested_at = coalesce(cancel_requested_at, now()) WHERE id = $1",
                )
                .bind(id)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
                stopped.stopping = Some(text);
            }
            if let Some(job_run) = job_run {
                working
                    .queue
                    .cancel(tx, &by.caller, &subject, job_run)
                    .await?;
            }
        }
        let details: Vec<(&str, &str)> = [
            ("cancelled", stopped.cancelled.as_deref()),
            ("stopping", stopped.stopping.as_deref()),
        ]
        .into_iter()
        .filter_map(|(key, id)| Some((key, id?)))
        .collect();
        by.pipeline(tx, &STOP, (row.id, &row.name), &[], &details)
            .await?;
        store(tx, reservation, StatusCode::OK, &stopped).await
    }

    /// The runs of a pipeline, newest first.
    pub(crate) async fn updates(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<PipelineRun>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match query.page_token.as_ref() {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                Some(
                    after_of(key.as_slice())
                        .ok_or_else(|| bad_field("page_token", "is not valid"))?,
                )
            }
            None => None,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let sight = self.sight(&mut tx, caller, ws, &row).await?;
        let mut rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_SELECT} AND ($2::bigint IS NULL OR (u.queued_at, u.id) < \
             (timestamptz 'epoch' + $2 * interval '1 microsecond', $3)) \
             ORDER BY u.queued_at DESC, u.id DESC LIMIT $4"
        )))
        .bind(row.id)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let size =
            usize::try_from(size).map_err(|_| internal("a value of a run has no stored form"))?;
        let more = rows.len() > size;
        rows.truncate(size);
        let token = match rows.last().filter(|_| more) {
            Some(last) => {
                let at: i64 = last.try_get("queued_us").map_err(sql_error)?;
                let id: Uuid = last.try_get("id").map_err(sql_error)?;
                Some(encode(vec![json!(at), json!(id)], &filters, now))
            }
            None => None,
        };
        let items = rows
            .iter()
            .map(|r| shown(r, &sight))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// One run, with what became of its datasets.
    pub(crate) async fn update(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
        update: &str,
    ) -> Result<PipelineRun, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let id = update
            .parse::<PipelineUpdateId>()
            .map_err(|_| no_run(update))?
            .as_uuid();
        let sight = self.sight(&mut tx, caller, ws, &row).await?;
        let mut run = one(&mut tx, row.id, id, &sight).await?;
        let refreshes = sqlx::query(
            "SELECT dataset_name, state, method, reason, reason_text, error_class, \
             (extract(epoch FROM committed_at) * 1000000)::bigint AS committed_us \
             FROM table_refreshes WHERE update_id = $1 ORDER BY dataset_name",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        let mut checks = measure::shown(&mut tx, id).await?;
        checks.retain(|c| sight.sees(&c.dataset));
        run.checks = Some(checks);
        tx.rollback().await.map_err(store_error)?;
        let mut seen = Vec::with_capacity(refreshes.len());
        for r in refreshes {
            let name: String = r.try_get("dataset_name").map_err(sql_error)?;
            if !sight.sees(&name) {
                continue;
            }
            let text: Option<String> = r.try_get("reason_text").map_err(sql_error)?;
            let code: Option<String> = r.try_get("reason").map_err(sql_error)?;
            seen.push(DatasetRefresh {
                name,
                state: r.try_get("state").map_err(sql_error)?,
                method: r.try_get("method").map_err(sql_error)?,
                reason: text.or(code),
                error_class: r.try_get("error_class").map_err(sql_error)?,
                committed_at: time(&r, "committed_us")?,
            });
        }
        run.refreshes = Some(seen);
        Ok(run)
    }

    /// What `caller` may see of the runs of `row`: someone who may change the pipeline knows its code, and with it
    /// its datasets; the texts of errors need every source.
    pub(crate) async fn sight(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        row: &Row,
    ) -> Result<Sight, ApiError> {
        let changes = self.may(caller, "write", ws, row.owner).await?
            || self.holds(caller, "manage", ws).await?;
        let Ok(deploys) = self.deploys() else {
            return Ok(Sight {
                datasets: (!changes).then(BTreeSet::new),
                messages: false,
            });
        };
        let subject = subject_of(caller.org_id, ws, row);
        let datasets = if changes {
            None
        } else {
            let names: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT t.dataset_name FROM table_refreshes t JOIN updates u ON u.org_id = t.org_id \
                 AND u.workspace_id = t.workspace_id AND u.id = t.update_id WHERE u.pipeline_id = $1 \
                 UNION SELECT unnest(requested_datasets || full_refresh) FROM updates WHERE pipeline_id = $1",
            )
            .bind(row.id)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
            let seen = deploys.tables.visible(tx, caller, &subject, &names).await?;
            Some(seen.into_iter().collect())
        };
        let messages = match live_plan(tx, row.id).await {
            Ok((_, plan)) => {
                match deploys
                    .sources
                    .resolve(tx, caller, &subject, &plan.run)
                    .await
                {
                    // A connection has no right to read, so nobody is known to have it.
                    Ok(sources) => sources.iter().all(|s| s.connection_id.is_none()),
                    Err(e) if refused(&e) => false,
                    Err(e) => return Err(e),
                }
            }
            Err(e) if refused(&e) => false,
            Err(e) => return Err(e),
        };
        Ok(Sight { datasets, messages })
    }
}

/// Cancels a run that has not started. The caller cancels its job run.
pub(crate) async fn cancel_waiting(
    tx: &mut TenantTx,
    (org, ws, id): (Uuid, Uuid, Uuid),
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE updates SET state = 'cancelled', wait_reason = NULL, cancel_requested_at = now(), \
         ended_at = now() WHERE id = $1",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    event(
        tx,
        (org, ws, id),
        "ended",
        None,
        &json!({"state": "cancelled"}),
    )
    .await
}

/// The live version of a pipeline and its plan; a conflict where nothing is deployed.
pub(crate) async fn live_plan(
    tx: &mut TenantTx,
    pipeline: Uuid,
) -> Result<(Version, Planned), ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {STANDING_COLUMNS} FROM pipeline_versions WHERE pipeline_id = $1 AND state = 'live'"
    )))
    .bind(pipeline)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| {
        ApiError::new(ErrorCode::Conflict, "This pipeline is not deployed.")
            .with_class(NOT_DEPLOYED, None)
            .with_hint("Deploy it, then run it.")
    })?;
    planned(&row)
}

/// The plan of the version that the run `update` runs, which need not be the live one.
pub(crate) async fn plan_of_run(tx: &mut TenantTx, update: Uuid) -> Result<Planned, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {STANDING_COLUMNS} FROM pipeline_versions \
         WHERE id = (SELECT pipeline_version_id FROM updates WHERE id = $1)"
    )))
    .bind(update)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| internal("a run that starts has no version"))?;
    Ok(planned(&row)?.1)
}

fn planned(row: &PgRow) -> Result<(Version, Planned), ApiError> {
    let version = Version::of(row)?;
    let plan = version
        .plan
        .clone()
        .ok_or_else(|| internal("a pipeline version has no plan"))?;
    Ok((version, Planned::of(plan)?))
}

fn may_lose_data(datasets: &BTreeSet<&str>) -> ApiError {
    let mut facts = serde_json::Map::new();
    facts.insert("datasets".to_owned(), json!(datasets));
    ApiError::new(
        ErrorCode::Conflict,
        "A full refresh empties a streaming table first, and rows that its sources no longer have are lost.",
    )
    .with_class(MAY_LOSE_DATA, None)
    .with_hint("To go on, name each dataset of `datasets` in `confirm_data_loss` too.")
    .with_facts(facts)
}

/// What both ask for. `every` names all the datasets that run: asking for all of them and for a full refresh of some
/// cannot be said with an empty list, which then stands for the ones to refresh in full alone. So whether the first is
/// for all of them is given apart, and whether both together are is returned.
fn joined(
    first: Asked,
    first_whole: bool,
    second: Asked,
    every: impl FnOnce() -> Vec<String>,
) -> (Asked, bool) {
    let whole = first_whole || second.whole();
    let union = |a: Vec<String>, b: Vec<String>| -> Vec<String> {
        a.into_iter()
            .chain(b)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let full_refresh = union(first.full_refresh, second.full_refresh);
    let datasets = match (whole, full_refresh.is_empty()) {
        (true, true) => Vec::new(),
        (true, false) => every(),
        (false, _) => union(first.datasets, second.datasets),
    };
    let asked = Asked {
        datasets,
        include_downstream: first.include_downstream || second.include_downstream,
        full_refresh,
    };
    (asked, whole)
}

/// Writes down that something happened in a run. The caller holds the run's row.
pub(crate) async fn event(
    tx: &mut TenantTx,
    (org, ws, update): (Uuid, Uuid, Uuid),
    kind: &str,
    dataset: Option<&str>,
    detail: &serde_json::Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source, dataset_name, detail) \
         SELECT $1, $2, $3, coalesce(max(seq), 0) + 1, $4, 'platform', $5, $6 FROM pipeline_events \
         WHERE update_id = $3",
    )
    .bind(org)
    .bind(ws)
    .bind(update)
    .bind(kind)
    .bind(dataset)
    .bind(detail)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

async fn store(
    tx: &mut TenantTx,
    reservation: Option<&idempotency::Reservation>,
    status: StatusCode,
    body: &impl serde::Serialize,
) -> Result<StoredAnswer, ApiError> {
    let answer = StoredAnswer::new(
        status,
        serde_json::to_value(body).map_err(|_| internal("a value of a run has no stored form"))?,
    );
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok(answer)
}

fn no_run(id: &str) -> ApiError {
    ApiError::new(
        ErrorCode::NotFound,
        format!("There is no run {id} of this pipeline."),
    )
}

async fn one(
    tx: &mut TenantTx,
    pipeline: Uuid,
    id: Uuid,
    sight: &Sight,
) -> Result<PipelineRun, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{RUN_SELECT} AND u.id = $2")))
        .bind(pipeline)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .ok_or_else(|| no_run(&PipelineUpdateId::from_uuid(id).to_string()))?;
    shown(&row, sight)
}

pub(crate) fn time(row: &PgRow, column: &str) -> Result<Option<String>, ApiError> {
    row.try_get::<Option<i64>, _>(column)
        .map_err(sql_error)?
        .map(time_text)
        .transpose()
}

fn shown(row: &PgRow, sight: &Sight) -> Result<PipelineRun, ApiError> {
    let selected: bool = row.try_get("selected").map_err(sql_error)?;
    let full_refresh: Vec<String> = row.try_get("full_refresh").map_err(sql_error)?;
    let datasets: Vec<String> = row
        .try_get(if selected {
            "selected_datasets"
        } else {
            "requested_datasets"
        })
        .map_err(sql_error)?;
    let message: Option<String> = row.try_get("error_message").map_err(sql_error)?;
    let number: Option<i32> = row.try_get("number").map_err(sql_error)?;
    let requested_by: Uuid = row.try_get("requested_by").map_err(sql_error)?;
    let kind: Option<String> = row.try_get("kind").map_err(sql_error)?;
    let queued: i64 = row.try_get("queued_us").map_err(sql_error)?;
    Ok(PipelineRun {
        id: PipelineUpdateId::from_uuid(row.try_get("id").map_err(sql_error)?).to_string(),
        state: row.try_get("state").map_err(sql_error)?,
        wait_reason: row.try_get("wait_reason").map_err(sql_error)?,
        continuous: row.try_get("continuous").map_err(sql_error)?,
        restarts_last_hour: row
            .try_get::<Option<i64>, _>("restarts")
            .map_err(sql_error)?
            .map(u32::try_from)
            .transpose()
            .map_err(|_| internal("a value of a run has no stored form"))?,
        compute_id: row
            .try_get::<Option<Uuid>, _>("compute_id")
            .map_err(sql_error)?
            .map(|id| ComputeId::from_uuid(id).to_string()),
        trigger: row.try_get("trigger_kind").map_err(sql_error)?,
        requested_by: principal(
            requested_by,
            kind.as_deref(),
            row.try_get("name").map_err(sql_error)?,
        ),
        run_as: row.try_get("run_as").map_err(sql_error)?,
        version: number
            .map(u32::try_from)
            .transpose()
            .map_err(|_| internal("a value of a run has no stored form"))?,
        all_datasets: datasets.is_empty() && (selected || full_refresh.is_empty()),
        datasets: sight.of(datasets),
        include_downstream: row.try_get("include_downstream").map_err(sql_error)?,
        full_refresh: sight.of(full_refresh),
        reason: if sight.datasets.is_none() {
            row.try_get("reason").map_err(sql_error)?
        } else {
            None
        },
        cancel_requested: row.try_get("cancel_requested").map_err(sql_error)?,
        error_class: row.try_get("error_class").map_err(sql_error)?,
        error_message_withheld: message.is_some() && !sight.messages,
        error_message: message.filter(|_| sight.messages),
        queued_at: time_text(queued)?,
        started_at: time(row, "started_us")?,
        ended_at: time(row, "ended_us")?,
        refreshes: None,
        checks: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(datasets: &[&str], full_refresh: &[&str]) -> Asked {
        let owned = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
        Asked {
            datasets: owned(datasets),
            include_downstream: false,
            full_refresh: owned(full_refresh),
        }
    }

    fn both(first: Asked, second: Asked) -> (Vec<String>, Vec<String>) {
        let whole = first.whole();
        let (made, _) = joined(first, whole, second, || names(&["a", "b", "c"]));
        (made.datasets, made.full_refresh)
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn two_requests_for_some_datasets_run_both() {
        assert_eq!(
            both(asked(&["b"], &[]), asked(&["a", "b"], &[])),
            (names(&["a", "b"]), vec![])
        );
    }

    #[test]
    fn all_of_them_wins_over_some() {
        assert_eq!(both(asked(&["b"], &[]), asked(&[], &[])), (vec![], vec![]));
        assert_eq!(both(asked(&[], &[]), asked(&["b"], &[])), (vec![], vec![]));
    }

    #[test]
    fn all_of_them_and_a_full_refresh_names_each() {
        assert_eq!(
            both(asked(&[], &[]), asked(&[], &["b"])),
            (names(&["a", "b", "c"]), names(&["b"]))
        );
    }

    #[test]
    fn a_run_of_all_of_them_that_names_each_stays_one() {
        let every = || names(&["a", "b", "c"]);
        let (named, whole) = joined(asked(&[], &[]), true, asked(&[], &["b"]), every);
        assert!(whole);
        assert_eq!(named.datasets, every());
        let (named, whole) = joined(named, whole, asked(&["a"], &[]), every);
        assert!(whole);
        assert_eq!(named.datasets, every());
        let (_, whole) = joined(asked(&["a"], &[]), false, asked(&["b"], &[]), every);
        assert!(!whole);
    }

    #[test]
    fn full_refreshes_alone_stay_alone() {
        assert_eq!(
            both(asked(&[], &["a"]), asked(&[], &["b"])),
            (vec![], names(&["a", "b"]))
        );
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /alerts/{alert}:evaluate`: one evaluation as the caller, answered and not kept.
//!
//! It runs the copy of the query that the alert holds, on that query's compute, as a statement that only reads. The
//! caller needs to read the alert and to hold `RUN` on the compute. A refusal before the statement runs is the
//! request's own error; anything after it is an evaluation in the state `error`, with its class and no message,
//! because an engine's message can quote a value.
//!
//! **What differs from the alert's own evaluation:** the state is what this one result says, so the condition's
//! `for_seconds` is not waited for, and the statement has 25 seconds because the request waits for it.
//!
//! **Records.** An evaluation leaves one audit record on the alert, whatever state it gives; one that is refused
//! leaves its own, except a refusal of the limits below, which leaves none: a caller who asks again and again would
//! fill the audit log with them. When the store cannot be reached after the statement has run, the request fails and
//! no record is left.
//!
//! **Limits:** one at a time for an alert and four for a workspace, counted by each server process by
//! itself. An evaluation goes on when its caller leaves, so a closed connection does not free its place early.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::statement_read::{
    ReadAnswer, ReadOutcome, ReadRows, ReadStatement, StatementReads,
};
use krishiv_platform_api::statement_start::StartStatement;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_types::{AlertId, ApiError, ErrorCode, PlatformId};
use uuid::Uuid;

use crate::alert::{Alert, OnNoData};
use crate::alert_api::{AlertEvaluation, EVALUATE_ALERT};
use crate::alert_routes::{alert_refused, evaluation_of, no_alert};
use crate::alert_store::{self, ALERT, AlertError, EvaluationRow};
use crate::judge::{self, Finding, Rows, State};
use crate::routes::{Act, Dashboards, internal, recorded_as};

/// The statement did not end in its time and was cancelled.
pub const KRISHIV_ALERT_TIMED_OUT: &str = "KRISHIV_ALERT_TIMED_OUT";
/// As many evaluations run as may at a time.
pub const KRISHIV_ALERT_EVALUATION_LIMIT_EXCEEDED: &str = "KRISHIV_ALERT_EVALUATION_LIMIT_EXCEEDED";

/// How long the statement has, a compute's start included: with the wait for its cancel it ends before the request's
/// deadline of 30 seconds.
const WITHIN: Duration = Duration::from_secs(25);

/// How many evaluations asked for by a request run at a time for one workspace.
const PER_WORKSPACE: usize = 4;

/// The evaluations that run in this process, as (workspace, alert).
#[derive(Clone, Default)]
struct Running(Arc<Mutex<HashSet<(Uuid, Uuid)>>>);

/// A place among [`Running`], given back when dropped.
struct Place(Running, (Uuid, Uuid));

impl Running {
    fn enter(&self, ws: Uuid, alert: Uuid) -> Result<Place, ApiError> {
        let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let message = if running.contains(&(ws, alert)) {
            "This alert is being evaluated. Ask again when that has ended.".to_owned()
        } else if running.iter().filter(|(of, _)| *of == ws).count() >= PER_WORKSPACE {
            format!("A workspace evaluates at most {PER_WORKSPACE} alerts at a time. Ask again.")
        } else {
            running.insert((ws, alert));
            return Ok(Place(self.clone(), (ws, alert)));
        };
        Err(ApiError::new(ErrorCode::RateLimited, message)
            .with_class(KRISHIV_ALERT_EVALUATION_LIMIT_EXCEEDED, None))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut running = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        running.remove(&self.1);
    }
}

/// Evaluates alerts for the route.
#[derive(Clone)]
pub(crate) struct Evaluations {
    api: Dashboards,
    reads: Arc<dyn StatementReads>,
    running: Running,
}

impl Evaluations {
    pub(crate) fn new(api: Dashboards, reads: Arc<dyn StatementReads>) -> Self {
        Self {
            api,
            reads,
            running: Running::default(),
        }
    }

    /// Evaluates the alert `{alert}` once as the caller, and records that they did.
    pub(crate) async fn evaluate(
        &self,
        caller: Caller,
        recorder: Recorder,
        ws: Uuid,
        text: String,
    ) -> Result<AlertEvaluation, ApiError> {
        let alert = self.api.readable_alert(&caller, ws, &text).await?;
        // Before the attempt, so that a refusal of the limits is answered without a record.
        let place = self.running.enter(ws, alert.id)?;
        let this = self.clone();
        // Detached: a caller who leaves must not leave the statement running past its time, nor the act unrecorded.
        let evaluation = tokio::spawn(async move {
            let act = Act {
                caller: &caller,
                ws,
                recorder: &recorder,
                entry: &EVALUATE_ALERT,
            };
            let alert_id = AlertId::from_uuid(alert.id).to_string();
            let on = recorded_as(ALERT, Some(&alert_id), &alert.name);
            let evaluated = this.once(&act, place, &text).await;
            // Opened after the statement ended: no connection is held while it runs.
            let mut attempt = this.api.attempt(&act).await?;
            let tx = attempt.tx();
            let made = async {
                let evaluation = evaluated?;
                act.allowed(tx, &on).await?;
                Ok(evaluation)
            }
            .await;
            act.end(attempt, &on, made).await
        });
        evaluation
            .await
            .map_err(|_| internal("an alert's evaluation ended without an answer"))?
    }

    /// One evaluation of the alert that `place` was taken for. It gives the place back when it ends.
    async fn once(
        &self,
        act: &Act<'_>,
        place: Place,
        text: &str,
    ) -> Result<AlertEvaluation, ApiError> {
        let (caller, ws) = (act.caller, act.ws);
        let (_, id) = place.1;
        let mut tx = self.api.begin(caller, ws).await?;
        let copy = alert_store::copy(&mut tx, (caller.org_id, ws), id)
            .await
            .map_err(alert_refused)?
            .ok_or_else(|| no_alert(text))?;
        tx.rollback().await.map_err(store_error)?;
        let parameters = alert_store::bound(&copy.document, &copy.query)
            .map_err(|problem| alert_refused(AlertError::Parameter(problem)))?;

        let started_micros = Timestamp::now().as_microsecond();
        let request = ReadStatement {
            workspace_id: ws,
            compute: copy.query.compute.as_deref(),
            recorder: act.recorder,
            statement: StartStatement {
                text: copy.query.sql,
                parameters,
            },
            within: WITHIN,
        };
        let ReadAnswer {
            statement_id,
            outcome,
        } = self.reads.read(caller, request).await?;
        let (state, observed, error_class) = verdict(&copy.document, outcome);
        evaluation_of(EvaluationRow {
            id: Uuid::now_v7(),
            alert_version: copy.version,
            state: state.word().to_owned(),
            observed,
            statement_id: Some(statement_id.as_uuid()),
            error_class,
            started_micros,
            ended_micros: Timestamp::now().as_microsecond(),
        })
    }
}

/// The state this one outcome gives, the number compared, and an error's class.
fn verdict(alert: &Alert, outcome: ReadOutcome) -> (State, Option<f64>, Option<String>) {
    let ReadRows {
        columns,
        rows,
        whole,
    } = match outcome {
        ReadOutcome::Rows(rows) => rows,
        ReadOutcome::Failed { class } => return (State::Error, None, Some(class)),
        ReadOutcome::TimedOut => {
            return (State::Error, None, Some(KRISHIV_ALERT_TIMED_OUT.to_owned()));
        }
    };
    let rows = Rows {
        columns: &columns,
        rows: &rows,
        whole,
    };
    match judge::read(&alert.condition, rows) {
        Ok(Finding::Holds { observed }) => (State::Triggered, observed, None),
        Ok(Finding::Not { observed }) => (State::Ok, observed, None),
        Ok(Finding::NoData) => {
            let state = match alert.on_no_data {
                OnNoData::NoData => State::NoData,
                OnNoData::Ok => State::Ok,
                OnNoData::Triggered => State::Triggered,
            };
            (state, None, None)
        }
        Err(unreadable) => (State::Error, None, Some(unreadable.class().to_owned())),
    }
}

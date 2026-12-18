// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /dashboards/{dashboard}:run`: one statement a panel, as the caller.
//!
//! The panels run together on the dashboard's compute (the workspace's default one when it names none), also a saved
//! query that names another: the caller's `RUN` is decided once. What each panel's parameters are bound to is
//! [`crate::values`]'s. A panel that cannot start answers why and leaves the others alone.
//!
//! **A repeat with the same `Idempotency-Key`** answers the same statements: the answer is kept once every panel has
//! been started. A process that ends before that leaves statements nobody reads; a repeat then starts new ones. The
//! engine's session only reads, so neither changes anything.

use std::collections::{BTreeMap, HashSet};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::statement_start::{StartStatement, StartStatements};
use krishiv_platform_api::{ApiJson, Audit, Caller, Method, RouteEntry, store_error};
use krishiv_platform_types::ApiError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::request;
use crate::document::{Dashboard, PanelSource};
use crate::routes::{
    Dashboards, KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND, WORKSPACE_USE, bad_field, internal,
    object_body, refused,
};
use crate::store::{self, Kind, NamedQuery};
use crate::values::Values;

/// A panel's parameter has no value, or one that is not of its type.
pub const KRISHIV_PANEL_PARAMETER_INVALID: &str = "KRISHIV_PANEL_PARAMETER_INVALID";

/// `POST /dashboards/{dashboard}:run`: one statement a panel, each run as the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunDashboard {
    /// Values of the dashboard's variables by name, as text; one left out takes its default. A value is bound as a
    /// typed parameter and is never part of a statement's text. A list or query variable with no value is "all": its
    /// parameter is `NULL`.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// The time range, as the document writes it: `last_24h` (`m`, `h`, `d` or `w`), or two RFC 3339 instants with a
    /// `/` between them; the document's when absent. A statement reads it as `:time_from` and `:time_to`, the end not
    /// included; every panel of a run has the same two instants.
    #[serde(default)]
    pub time_range: Option<String>,
    /// Only these panels, by `id`; every panel when absent.
    #[serde(default)]
    pub panels: Option<Vec<String>>,
}

/// The answer of a run: what each panel reads its rows from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DashboardRun {
    /// The dashboard's version that ran.
    pub version: u64,
    /// One for each panel with a query, in document order.
    pub panels: Vec<PanelRun>,
}

/// One panel of a run. A panel that could not start leaves the others alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct PanelRun {
    /// The panel's `id`.
    pub panel: String,
    /// The statement to read the rows from (`stmt_…`); absent when it did not start.
    pub statement_id: Option<String>,
    /// Why it did not start, as an error class.
    pub error_class: Option<String>,
    /// The same in a sentence.
    pub error_message: Option<String>,
}

/// `POST /api/v1/w/{ws}/dashboards/{dashboard}:run`.
pub static RUN_DASHBOARD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/dashboards/{dashboard}:run",
    WORKSPACE_USE,
    Audit::Action("dashboard.run"),
)
.phase(2)
.doc(Doc {
    operation_id: "run_dashboard",
    summary: "Starts one statement a panel as the caller, on the dashboard's compute (RUN on it is needed). The state \
              and the rows are read by each statement's id.",
    request: Some(request::<RunDashboard>),
    answers: &[Answer::json(
        200,
        "What each panel reads its rows from.",
        schema::<DashboardRun>,
    )],
});

/// Why a panel does not start.
struct Refusal {
    class: &'static str,
    message: String,
}

impl PanelRun {
    fn refused(panel: &str, class: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            panel: panel.to_owned(),
            statement_id: None,
            error_class: Some(class.into()),
            error_message: Some(message.into()),
        }
    }
}

/// The statement of a panel; `None` for a text panel.
fn statement_of(
    source: &PanelSource,
    values: &Values<'_>,
    queries: &BTreeMap<String, NamedQuery>,
    readable: impl Fn(&NamedQuery) -> bool,
) -> Option<Result<StartStatement, Refusal>> {
    match source {
        PanelSource::None {} => None,
        PanelSource::Sql { sql } => Some(Ok(StartStatement {
            text: sql.clone(),
            parameters: values.untyped(),
        })),
        // One the caller may not read is answered as one that is not there.
        PanelSource::SavedQuery { name } => Some(match queries.get(name).filter(|q| readable(q)) {
            None => Err(Refusal {
                class: KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND,
                message: format!("There is no saved query `{name}` in this workspace."),
            }),
            Some(query) => values
                .typed(&query.document.parameters)
                .map(|parameters| StartStatement {
                    text: query.document.sql.clone(),
                    parameters,
                })
                .map_err(|problem| Refusal {
                    class: KRISHIV_PANEL_PARAMETER_INVALID,
                    message: problem.to_string(),
                }),
        }),
    }
}

impl Dashboards {
    /// Starts the panels of a dashboard the caller may read.
    pub(crate) async fn run(
        &self,
        caller: &Caller,
        recorder: &Recorder,
        (ws, id): (Uuid, &str),
        body: &[u8],
        reservation: Option<&Reservation>,
    ) -> Result<Response, ApiError> {
        let body: RunDashboard = object_body(body)?;
        let object = self.readable::<Dashboard>(caller, ws, id).await?;
        let mut tx = self.begin(caller, ws).await?;
        let found = Self::found::<Dashboard>(&mut tx, (caller.org_id, ws), &object, id)
            .await?
            .stored;
        let dashboard = &found.document;
        let wanted = wanted(dashboard, body.panels.as_deref())?;
        let panels = || {
            dashboard
                .panels
                .iter()
                .filter(|p| wanted.as_ref().is_none_or(|w| w.contains(p.id.as_str())))
        };
        let values = Values::choose(
            dashboard,
            &body.variables,
            body.time_range.as_deref(),
            Timestamp::now(),
        )
        .map_err(|p| bad_field(p.field, &p.problem))?;
        let names: Vec<&str> = panels()
            .filter_map(|p| match &p.source {
                PanelSource::SavedQuery { name } => Some(name.as_str()),
                PanelSource::Sql { .. } | PanelSource::None {} => None,
            })
            .collect();
        let queries = store::saved_queries_named(&mut tx, (caller.org_id, ws), &names)
            .await
            .map_err(refused)?;
        // No connection is held while the statements start.
        tx.rollback().await.map_err(store_error)?;
        let reads_all = queries
            .values()
            .any(|q| q.created_by != caller.principal_id)
            && self.holds(caller, "read", Kind::SavedQuery, ws).await?;

        let mut runs = Vec::new();
        let mut statements = Vec::new();
        for panel in panels() {
            let readable = |q: &NamedQuery| reads_all || q.created_by == caller.principal_id;
            match statement_of(&panel.source, &values, &queries, readable) {
                None => {}
                Some(Err(refusal)) => {
                    runs.push(PanelRun::refused(&panel.id, refusal.class, refusal.message));
                }
                Some(Ok(statement)) => {
                    // Its place in the answer; the start fills it in.
                    statements.push(statement);
                    runs.push(PanelRun {
                        panel: panel.id.clone(),
                        statement_id: None,
                        error_class: None,
                        error_message: None,
                    });
                }
            }
        }
        if !statements.is_empty() {
            let request = StartStatements {
                workspace_id: ws,
                compute: dashboard.compute.as_deref(),
                recorder,
                statements,
            };
            let mut started = self.starts.start(caller, request).await?.into_iter();
            for run in runs.iter_mut().filter(|r| r.error_class.is_none()) {
                match started.next() {
                    Some(Ok(statement)) => run.statement_id = Some(statement.to_string()),
                    Some(Err(e)) => {
                        let class = e.class().unwrap_or_else(|| e.code().as_str());
                        *run = PanelRun::refused(&run.panel, class, e.message());
                    }
                    None => return Err(internal("fewer statements answered than asked")),
                }
            }
        }
        let answer = DashboardRun {
            version: found.version,
            panels: runs,
        };
        if reservation.is_some() {
            let kept =
                serde_json::to_value(&answer).map_err(|_| internal("a run does not serialize"))?;
            let tx = self.begin(caller, ws).await?;
            idempotency::commit(tx, reservation, &StoredAnswer::new(StatusCode::OK, kept)).await?;
        }
        Ok(ApiJson(answer).into_response())
    }
}

/// The panels a request asks for; `None` for all.
fn wanted<'a>(
    dashboard: &Dashboard,
    asked: Option<&'a [String]>,
) -> Result<Option<HashSet<&'a str>>, ApiError> {
    let Some(asked) = asked else {
        return Ok(None);
    };
    for id in asked {
        if !dashboard.panels.iter().any(|p| p.id == *id) {
            return Err(bad_field(
                "panels",
                "names a panel the dashboard does not have",
            ));
        }
    }
    Ok(Some(asked.iter().map(String::as_str).collect()))
}

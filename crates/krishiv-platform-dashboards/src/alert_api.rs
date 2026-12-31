// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The shapes of the alerts' routes: alerts with their evaluations. `alert_routes` holds the handlers.

use krishiv_platform_api::openapi::{Answer, Doc, page_of, request_schema, schema};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry, VersionField};
use serde::{Deserialize, Serialize};

use crate::alert::Alert;
use crate::api::{ObjectAuthor, ObjectExport, ObjectPrivilege};
use crate::routes::WORKSPACE_USE;

/// `POST /alerts`.
#[derive(Debug, Clone, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAlert {
    /// `[a-z][a-z0-9_]*`, at most 64 characters, unique among the workspace's alerts; it does not change.
    pub name: String,
    /// The document of version 1.
    pub document: Alert,
    /// The `version` of the saved query whose statement the caller has seen, which the alert then runs as the caller.
    /// Another version than the current one: `409`.
    pub saved_query_version: u64,
    /// The people who get an email when the alert triggers and when that ends: at most 20 people of the workspace, by
    /// id (`usr_…`). Without it, the caller; an empty list is nobody.
    #[serde(default)]
    pub recipients: Option<Vec<String>>,
    /// A note for the version, at most 500 characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// `PATCH /alerts/{alert}`.
#[derive(Debug, Clone, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAlert {
    /// The new document, whole. The caller becomes the alert's run-as principal, and the alert runs the saved
    /// query's statement as it is now.
    #[serde(default)]
    pub document: Option<Alert>,
    /// Needed with `document`: the `version` of the saved query whose statement the caller has seen. Another version
    /// than the current one: `409`.
    #[serde(default)]
    pub saved_query_version: Option<u64>,
    /// Turns the evaluations on or off. The alert's `version` moves, and no version is kept, since the document is the
    /// same. Only the run-as principal turns one on: anyone else who may change the alert saves its document, and it
    /// then runs as them.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The people who get an email when the alert triggers and when that ends, whole: at most 20 people of the
    /// workspace, by id (`usr_…`). Without it they stay. The alert's `version` moves when they change, and no version
    /// is kept; whom it runs as stays.
    #[serde(default)]
    pub recipients: Option<Vec<String>>,
    /// A note for the version, at most 500 characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// An alert with its current document and state.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AlertObject {
    /// `alert_…`.
    pub id: String,
    /// The name.
    pub name: String,
    /// The current document, in the form a create takes.
    #[schema(value_type = std::collections::HashMap<String, serde_json::Value>)]
    pub document: Alert,
    /// Whether it is evaluated.
    pub enabled: bool,
    /// `pending` before the first evaluation, then `ok`, `triggered`, `no_data` or `error`.
    pub state: String,
    /// Since when it has that state (RFC 3339).
    pub state_since: String,
    /// When it was last evaluated.
    pub last_evaluated_at: Option<String>,
    /// The principal its statement runs as: whoever last saved the document.
    pub run_as: ObjectAuthor,
    /// Whether the saved query changed or was deleted since: the alert still runs the statement its run-as
    /// principal saved it with.
    pub query_changed: bool,
    /// The saved query's version that the alert runs.
    pub saved_query_version: u64,
    /// The people who get its emails, by name. Someone chosen who is not active in the workspace now is left out and
    /// gets none.
    pub recipients: Vec<ObjectAuthor>,
    /// Who made it.
    pub created_by: ObjectAuthor,
    /// When it was created.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
    /// The version, also the `ETag`. An evaluation does not change it.
    pub version: u64,
    /// What the caller may do with it.
    pub privileges: Vec<ObjectPrivilege>,
}

/// One evaluation of an alert.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AlertEvaluation {
    /// The evaluation's id, the list's last order field.
    pub id: String,
    /// `ok`, `triggered`, `no_data` or `error`.
    pub state: String,
    /// The number the threshold was compared with; absent for `any_rows`, no data and an error.
    pub observed: Option<f64>,
    /// The version of the alert that was evaluated.
    pub alert_version: u64,
    /// The statement it ran (`stmt_…`).
    pub statement_id: Option<String>,
    /// The class of a failed evaluation's error.
    pub error_class: Option<String>,
    /// When it started (RFC 3339).
    pub started_at: String,
    /// When it ended.
    pub ended_at: String,
}

/// `GET /api/v1/w/{ws}/alerts`.
pub static LIST_ALERTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alerts",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_alerts",
    summary: "The workspace's alerts the caller may read, by name, with their states.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<AlertObject>)],
});

/// `POST /api/v1/w/{ws}/alerts`.
pub static CREATE_ALERT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/alerts",
    Credential::Needs {
        verb: "create",
        resource_kind: "alert",
    },
    Audit::Action("alert.create"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "create_alert",
    summary: "Creates an alert on a saved query the caller may read; it runs as the caller, in the version of the \
              query the body names (another is current: `409`). The server \
              evaluates an enabled alert every `every_minutes`, and it writes to `recipients` when it triggers and \
              when that ends.",
    request: Some(request_schema::<CreateAlert>),
    answers: &[Answer::json(201, "The alert.", schema::<AlertObject>)],
});

/// `GET /api/v1/w/{ws}/alerts/{alert}`.
pub static GET_ALERT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alerts/{alert}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_alert",
    summary: "One alert with its state. `ETag` is the `version`.",
    request: None,
    answers: &[Answer::json(200, "The alert.", schema::<AlertObject>)],
});

/// `GET /api/v1/w/{ws}/alerts/{alert}/export`.
pub static EXPORT_ALERT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alerts/{alert}/export",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "export_alert",
    summary: "One alert as a `krishiv.yaml` project writes it: its address and its spec.",
    request: None,
    answers: &[Answer::json(
        200,
        "The address and the spec.",
        schema::<ObjectExport>,
    )],
});

/// `PATCH /api/v1/w/{ws}/alerts/{alert}`.
pub static UPDATE_ALERT: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/alerts/{alert}",
    WORKSPACE_USE,
    Audit::Action("alert.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_alert",
    summary: "Saves a new document (the caller becomes the run-as principal), turns the alert on or off, or \
              sets whom it writes to. \
              `If-Match` takes the `version` (stale: `412`); a document names the saved query's version too (another is \
              current: `409`). A new document for an alert that a project declares is `409` too.",
    request: Some(request_schema::<UpdateAlert>),
    answers: &[Answer::json(200, "The alert.", schema::<AlertObject>)],
});

/// `DELETE /api/v1/w/{ws}/alerts/{alert}`.
pub static DELETE_ALERT: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/alerts/{alert}",
    WORKSPACE_USE,
    Audit::Action("alert.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_alert",
    summary: "Deletes an alert. `If-Match` takes the `version`. One that a project declares is `409`.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `POST /api/v1/w/{ws}/alerts/{alert}:evaluate`.
pub static EVALUATE_ALERT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/alerts/{alert}:evaluate",
    WORKSPACE_USE,
    Audit::Action("alert.evaluate"),
)
.phase(2)
.doc(Doc {
    operation_id: "evaluate_alert",
    summary: "Evaluates the alert once as the caller and answers the result; its state stays and nothing is sent. \
              The query has 25 seconds and `for_seconds` is not waited for. While the alert is being evaluated, \
              or four of the workspace are: `429`, which leaves no audit record.",
    request: None,
    answers: &[Answer::json(
        200,
        "The evaluation.",
        schema::<AlertEvaluation>,
    )],
});

/// `GET /api/v1/w/{ws}/alerts/{alert}/evaluations`.
pub static LIST_EVALUATIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alerts/{alert}/evaluations",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["started_at, newest first", "id"])
.doc(Doc {
    operation_id: "list_alert_evaluations",
    summary: "The alert's recent evaluations, newest first.",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of evaluations.",
        page_of::<AlertEvaluation>,
    )],
});

/// The entries of this module, for the platform's table.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST_ALERTS,
        &CREATE_ALERT,
        &GET_ALERT,
        &EXPORT_ALERT,
        &UPDATE_ALERT,
        &DELETE_ALERT,
        &EVALUATE_ALERT,
        &LIST_EVALUATIONS,
    ]
}

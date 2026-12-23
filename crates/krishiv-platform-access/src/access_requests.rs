// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Access requests (ACC-S, design `platform-0.3-access-requests.md`): the route table and the types. A person who sees
//! an object and may not use it asks for verbs on it; whoever holds `MANAGE` on the object approves, which grants the
//! verbs, or declines. The routes are handled in [`crate::access_request_routes`].
//!
//! The route table asks only `USE` on the workspace; each handler decides on the object. Approving and declining
//! record their own `403`s, which name the object and `MANAGE`.

use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry};
use krishiv_platform_types::{PageToken, PrincipalRef};
use serde::{Deserialize, Serialize};

use crate::decision::{Kind, Verb};
use crate::grant_routes::grantable;

const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The longest message, in characters.
pub const MESSAGE_MAX: usize = 500;

/// The most open requests one person has in one workspace.
pub const OPEN_MAX: i64 = 100;

/// The verbs a person may ask for on an object of `kind`; empty when the kind takes no request. Never `MANAGE`,
/// `CREATE` or `RUN CODE`, and nothing on a container, a secret, a connection or a compute: those are for an admin to
/// hand out.
#[must_use]
pub const fn askable(kind: Kind) -> &'static [Verb] {
    match kind {
        Kind::Table | Kind::StreamingTable | Kind::Volume | Kind::Alert => {
            &[Verb::Read, Verb::Write]
        }
        Kind::Job | Kind::Pipeline => &[Verb::Read, Verb::Run, Verb::Write],
        Kind::View | Kind::MetricView | Kind::Deployment => &[Verb::Read],
        Kind::MaterializedView | Kind::App => &[Verb::Read, Verb::Run],
        Kind::Tag => &[Verb::Use, Verb::Read, Verb::Write],
        _ => &[],
    }
}

/// Whether `verb` on an object of `kind` may be asked for and given by an approval.
#[must_use]
pub fn asks(kind: Kind, verb: Verb) -> bool {
    askable(kind).contains(&verb) && grantable(kind, verb)
}

/// The state of an access request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccessRequestState {
    /// Nobody has decided it.
    Open,
    /// The verbs were granted.
    Approved,
    /// Nothing was granted.
    Declined,
    /// The requester took it back.
    Withdrawn,
}

/// A person's request for verbs on an object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccessRequest {
    /// The request's id (`arq_…`).
    pub id: String,
    /// The object, `<kind>/<id>`.
    pub object: String,
    /// The object's name.
    pub name: String,
    /// Who asked.
    pub requester: PrincipalRef,
    /// The verbs asked for; once approved, the verbs that were granted.
    pub verbs: Vec<String>,
    /// What the requester wrote; may be empty.
    #[schema(max_length = 500)]
    pub message: String,
    /// Where the request stands.
    pub state: AccessRequestState,
    /// When it was first made.
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it was approved or declined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub decided_at: Option<String>,
    /// Who approved or declined it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub decided_by: Option<PrincipalRef>,
    /// Rises with every change.
    pub version: i64,
}

/// `GET /api/v1/w/{ws}/access-requests`: one page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AccessRequestPage {
    /// The requests, newest first.
    pub items: Vec<AccessRequest>,
    /// The token for the next page; absent on the last, and when `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
    /// The scan stopped at its bound (1,000 requests) before the page was full: the list ends here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// The body of `POST /api/v1/w/{ws}/access-requests`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessRequestCreate {
    /// The object, `<kind>/<id>`.
    pub object: String,
    /// The verbs asked for, at least one: those the kind takes of `USE`, `READ`, `WRITE` and `RUN`.
    pub verbs: Vec<String>,
    /// A message to whoever decides, at most 500 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_length = 500)]
    pub message: Option<String>,
}

/// The body of `POST /api/v1/w/{ws}/access-requests/{request}:approve`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessRequestApprove {
    /// The verbs to grant, at least one; they may differ from those asked for.
    pub verbs: Vec<String>,
}

/// `GET /api/v1/w/{ws}/access-requests`.
pub static ACCESS_REQUESTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/access-requests",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_access_requests",
    summary: "The caller's own access requests, and the open ones on objects the caller can `MANAGE`. Newest first. \
              Requests on objects the caller cannot see are left out.",
    request: None,
    answers: &[Answer::json(200, "One page.", schema::<AccessRequestPage>)],
});

/// `POST /api/v1/w/{ws}/access-requests`.
pub static ACCESS_REQUEST_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/access-requests",
    WS_USE,
    Audit::Action("access_request.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_access_request",
    summary: "Asks for verbs on an object the caller sees; only a person asks. Asking again while a request on the \
              object is open changes its verbs and message and keeps its id.",
    request: Some(schema::<AccessRequestCreate>),
    answers: &[Answer::json(200, "The request.", schema::<AccessRequest>)],
});

/// `POST /api/v1/w/{ws}/access-requests/{request}:approve`.
pub static ACCESS_REQUEST_APPROVE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/access-requests/{request}:approve",
    WS_USE,
    Audit::Action("access_request.approve"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "approve_access_request",
    summary: "Grants the requester the body's verbs on the object and closes the request; needs `MANAGE` on the \
              object. A request that is no longer open is `409`.",
    request: Some(schema::<AccessRequestApprove>),
    answers: &[Answer::json(200, "The request.", schema::<AccessRequest>)],
});

/// `POST /api/v1/w/{ws}/access-requests/{request}:decline`.
pub static ACCESS_REQUEST_DECLINE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/access-requests/{request}:decline",
    WS_USE,
    Audit::Action("access_request.decline"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "decline_access_request",
    summary: "Closes the request and grants nothing; needs `MANAGE` on the object. A request that is no longer open \
              is `409`.",
    request: None,
    answers: &[Answer::json(200, "The request.", schema::<AccessRequest>)],
});

/// The entries of this file.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &ACCESS_REQUESTS,
        &ACCESS_REQUEST_CREATE,
        &ACCESS_REQUEST_APPROVE,
        &ACCESS_REQUEST_DECLINE,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_askable_verb_is_grantable_and_none_is_an_admin_s() -> Result<(), &'static str> {
        for word in [
            "workspace",
            "catalog",
            "foreign_catalog",
            "schema",
            "table",
            "view",
            "metric_view",
            "materialized_view",
            "streaming_table",
            "volume",
            "function",
            "secret",
            "connection",
            "storage_credential",
            "external_location",
            "compute",
            "job",
            "pipeline",
            "deployment",
            "alert",
            "app",
            "tag",
        ] {
            let kind = Kind::from_word(word).ok_or(word)?;
            for &verb in askable(kind) {
                assert!(asks(kind, verb), "{word} {verb:?}");
            }
            assert!(!asks(kind, Verb::Manage), "{word}");
            assert!(!asks(kind, Verb::RunCode), "{word}");
            assert!(!asks(kind, Verb::Create(Kind::Table)), "{word}");
        }
        assert!(askable(Kind::Secret).is_empty());
        assert!(askable(Kind::Schema).is_empty());
        Ok(())
    }
}

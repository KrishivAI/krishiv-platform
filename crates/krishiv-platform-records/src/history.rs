// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The shape of an object's history: who changed it, what they changed and when, from the workspace's audit
//! records. One route for every kind of object, so the console has one History panel.
//!
//! Agreed and not served yet: the entry is in the platform's route table, `serve` does not mount it, and
//! `openapi.json` leaves it out. It needs the records every change writes. **The caller must be able to read the
//! object itself:** for any other id, also a deleted object's, the answer is `404`, so a history never tells that a
//! hidden object exists.

use krishiv_platform_api::openapi::{Answer, Doc, page_of};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry};
use serde::Serialize;

/// One change of an object.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct HistoryEntry {
    /// The audit record's id (`aud_…`), the list's last order field.
    pub id: String,
    /// When (RFC 3339).
    pub at: String,
    /// What was done, as the registry of audit actions names it (`dashboard.update`).
    pub action: String,
    /// Who did it.
    pub by: HistoryActor,
    /// The fields that changed, as the registry lists them for the action; a secret field has no values.
    pub changes: Vec<HistoryChange>,
    /// The number of the kept version the change made, for the kinds that keep versions: what a diff and a restore
    /// take. Absent when a later save within the minute replaced it.
    pub version_number: Option<u64>,
}

/// Who made a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct HistoryActor {
    /// `person`, `service` or `agent`.
    pub kind: String,
    /// `usr_…`, or `sp_…` for a service principal.
    pub id: String,
    /// The principal an agent acted for.
    pub on_behalf_of: Option<String>,
}

/// One changed field.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct HistoryChange {
    /// The field, as the API names it.
    pub field: String,
    /// The value before; absent for a secret field, and where there was none.
    #[schema(value_type = Option<Object>)]
    pub before: Option<serde_json::Value>,
    /// The value after; absent for a secret field, and where there is none.
    #[schema(value_type = Option<Object>)]
    pub after: Option<serde_json::Value>,
}

/// `GET /api/v1/w/{ws}/objects/{object}/history`.
pub static OBJECT_HISTORY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/objects/{object}/history",
    Credential::Needs {
        verb: "use",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["at, newest first", "id"])
.doc(Doc {
    operation_id: "list_object_history",
    summary: "Who changed an object the caller may read, what and when, newest first. `object` is any resource id \
              (`dash_…`, `cmp_…`).",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of changes.",
        page_of::<HistoryEntry>,
    )],
});

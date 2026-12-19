// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tenancy routes of phase 1 (`tenancy.md` section 7): the caller's organization, its workspaces, and a
//! workspace's settings. Their handlers are TN1-1's; the shapes are here until a tenancy module crate exists.
//! The organization's operations (`/api/v1/org/operations/{op}`) are the frame's (API1-1).

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation::Operation;
use krishiv_platform_api::{Audit, Method, RouteEntry, VersionField};
use serde::{Deserialize, Serialize};

use crate::common::{ORG_ADMIN, ORG_USE, Setting, SettingValue, WS_ADMIN, WS_USE};

/// The caller's organization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Organization {
    /// Its id.
    pub id: krishiv_platform_types::OrgId,
    /// Its name.
    pub name: String,
    /// The region it lives in.
    pub region: String,
    /// Raised by every change; the `ETag`.
    pub version: i64,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
}

/// The organization's limits; `null` is no limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OrgQuotas {
    /// The vCPUs running at once, over every workspace.
    #[schema(required, nullable)]
    pub compute_vcpus: Option<i64>,
    /// Raised by every change, `0` while nothing is set; the `ETag`.
    pub version: i64,
}

/// The body that sets the organization's limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OrgQuotaValues {
    /// The vCPUs running at once; `null` removes the limit.
    #[schema(required, nullable, minimum = 0)]
    pub compute_vcpus: Option<i64>,
}

/// A workspace's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceState {
    /// Being made; the first workspace stays here with its error until `:retry`.
    Creating,
    /// In use.
    Active,
    /// Deleted, inside its grace period; `:restore` brings it back.
    Deleted,
}

/// A workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Workspace {
    /// Its id.
    pub id: krishiv_platform_types::WorkspaceId,
    /// Its name.
    pub name: String,
    /// The label of its host names; never derived from the id.
    pub endpoint_label: String,
    /// Its state.
    pub state: WorkspaceState,
    /// Raised by every change; the `ETag`.
    pub version: i64,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it was deleted (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub deleted_at: Option<String>,
    /// When a deleted workspace is purged (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub purge_at: Option<String>,
}

const VERSIONED: VersionField = VersionField::Version;

/// `GET /api/v1/org`.
pub static ORG: RouteEntry =
    RouteEntry::new(Method::Get, "/api/v1/org", ORG_USE, Audit::ReadNotRecorded)
        .phase(1)
        .versioned(VERSIONED)
        .doc(Doc {
            operation_id: "get_organization",
            summary: "The caller's organization.",
            request: None,
            answers: &[Answer::json(
                200,
                "The organization.",
                schema::<Organization>,
            )],
        });

/// `PATCH /api/v1/org`.
pub static ORG_UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/org",
    ORG_ADMIN,
    Audit::Action("organization.update"),
)
.phase(1)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "update_organization",
    summary: "Renames the organization.",
    request: Some(schema::<OrgNamed>),
    answers: &[Answer::json(
        200,
        "The organization.",
        schema::<Organization>,
    )],
});

/// `GET /api/v1/org/quotas`.
pub static ORG_QUOTAS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/quotas",
    ORG_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "get_organization_quotas",
    summary: "The organization's quotas.",
    request: None,
    answers: &[Answer::json(200, "The quotas.", schema::<OrgQuotas>)],
});

/// `PUT /api/v1/org/quotas`.
pub static ORG_QUOTAS_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/quotas",
    ORG_ADMIN,
    Audit::Action("organization_quota.set"),
)
.phase(2)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "set_organization_quotas",
    summary: "Sets the organization's quotas (the open edition; elsewhere they are the plan's).",
    request: Some(schema::<OrgQuotaValues>),
    answers: &[Answer::json(200, "The quotas.", schema::<OrgQuotas>)],
});

/// `GET /api/v1/org/workspaces`.
///
/// `USE` on the organization lets the call in; the handler filters to the workspaces the caller may
/// see, and a hidden one is `404`.
pub static WORKSPACES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/workspaces",
    ORG_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_workspaces",
    summary: "The workspaces the caller is a member of (every one for an organization admin), by name.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Workspace>)],
});

/// `POST /api/v1/org/workspaces`.
pub static WORKSPACE_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/workspaces",
    ORG_ADMIN,
    Audit::Action("workspace.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "create_workspace",
    summary: "Makes a workspace: an operation of the organization root.",
    request: Some(schema::<WorkspaceNamed>),
    answers: &[Answer::json(202, "The operation.", schema::<Operation>)],
});

/// `GET /api/v1/org/workspaces/{ws}`.
///
/// `USE` on the organization lets the call in; the handler filters to the workspaces the caller may
/// see, and a hidden one is `404`.
pub static WORKSPACE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/workspaces/{ws}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "get_workspace",
    summary: "One workspace.",
    request: None,
    answers: &[Answer::json(200, "The workspace.", schema::<Workspace>)],
});

/// `PATCH /api/v1/org/workspaces/{ws}`.
pub static WORKSPACE_UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/org/workspaces/{ws}",
    WS_ADMIN,
    Audit::Action("workspace.rename"),
)
.phase(1)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "update_workspace",
    summary: "Renames a workspace; a reserved name is `400 KRISHIV_NAME_RESERVED`.",
    request: Some(schema::<WorkspaceNamed>),
    answers: &[Answer::json(200, "The workspace.", schema::<Workspace>)],
});

/// `DELETE /api/v1/org/workspaces/{ws}`.
pub static WORKSPACE_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/org/workspaces/{ws}",
    ORG_ADMIN,
    Audit::Action("workspace.delete"),
)
.phase(1)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "delete_workspace",
    summary: "Deletes a workspace with a grace period; `:restore` within it brings it back.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `POST /api/v1/org/workspaces/{ws}:restore`.
pub static WORKSPACE_RESTORE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/workspaces/{ws}:restore",
    ORG_ADMIN,
    Audit::Action("workspace.restore"),
)
.phase(1)
.doc(Doc {
    operation_id: "restore_workspace",
    summary: "Brings a deleted workspace back inside its grace period.",
    request: None,
    answers: &[Answer::json(200, "The workspace.", schema::<Workspace>)],
});

/// `POST /api/v1/org/workspaces/{ws}:retry`.
pub static WORKSPACE_RETRY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/workspaces/{ws}:retry",
    ORG_ADMIN,
    Audit::Action("workspace.retry"),
)
.phase(1)
.doc(Doc {
    operation_id: "retry_workspace",
    summary: "Retries making the first workspace while it is `creating`.",
    request: None,
    answers: &[Answer::json(202, "The operation.", schema::<Operation>)],
});

/// `GET /api/v1/w/{ws}/settings/{key}`.
pub static SETTING: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/settings/{key}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "get_workspace_setting",
    summary: "One workspace setting; a key not on the list is `404`.",
    request: None,
    answers: &[Answer::json(200, "The setting.", schema::<Setting>)],
});

/// `PUT /api/v1/w/{ws}/settings/{key}`.
pub static SETTING_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/settings/{key}",
    WS_ADMIN,
    Audit::Action("workspace_setting.set"),
)
.phase(1)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "set_workspace_setting",
    summary: "Sets one workspace setting.",
    request: Some(schema::<SettingValue>),
    answers: &[Answer::json(200, "The setting.", schema::<Setting>)],
});

/// The tenancy entries.
pub(crate) fn entries() -> [&'static RouteEntry; 13] {
    [
        &ORG,
        &ORG_UPDATE,
        &ORG_QUOTAS,
        &ORG_QUOTAS_PUT,
        &WORKSPACES,
        &WORKSPACE_CREATE,
        &WORKSPACE,
        &WORKSPACE_UPDATE,
        &WORKSPACE_DELETE,
        &WORKSPACE_RESTORE,
        &WORKSPACE_RETRY,
        &SETTING,
        &SETTING_PUT,
    ]
}

/// The names `krishiv-platform-tenancy`'s `names::RESERVED` refuses, in lower case: the schema of a workspace name
/// leaves them out (a test there keeps the two lists equal).
pub const RESERVED_WORKSPACE_NAMES: &[&str] = &[
    "system",
    "admin",
    "users",
    "default",
    "krishiv",
    "workspace",
    "me",
];

/// The body that renames the organization: the same wire shape as the other name bodies (one `name`), with the
/// organization name's rules in its schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OrgNamed {
    /// The organization's name.
    #[schema(schema_with = crate::field_schema::org_name)]
    pub name: String,
}

/// The body that makes or renames a workspace: the same wire shape as the other name bodies (one `name`), with the
/// workspace name's rules in its schema (`tenancy.md` section 3: rule 1's form, never the form of an id, not a reserved name in any case).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceNamed {
    /// The workspace's name.
    #[schema(schema_with = workspace_name)]
    pub name: String,
}

fn workspace_name() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    // A reserved name in any case: every letter as either case, so the schema needs no case-insensitive flag.
    let reserved: Vec<serde_json::Value> = RESERVED_WORKSPACE_NAMES
        .iter()
        .map(|name| {
            let any_case: String = name
                .chars()
                .map(|c| format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()))
                .collect();
            serde_json::json!({"pattern": format!("^{any_case}$")})
        })
        .collect();
    let mut not = reserved;
    // The form of an id, whatever the prefix: letters, `_`, then 26 characters of the id alphabet in either case.
    not.push(serde_json::json!({"pattern": "^[A-Za-z]+_[0-9a-hjkmnp-tv-zA-HJKMNP-TV-Z]{26}$"}));
    serde_json::from_value(serde_json::json!({
        "description": "1 to 63 ASCII letters, digits, `-` and `_`, beginning with a letter; not the form of an id \
                        and not a reserved name.",
        "type": "string",
        "pattern": "^[A-Za-z][A-Za-z0-9_-]{0,62}$",
        // `not` under `krishiv-platform-http`'s `NOT_MARK`: utoipa's model drops a bare `not`, the document renames it.
        "x-krishiv-not": {"anyOf": not},
    }))
    .unwrap_or_else(|_| {
        utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(
            utoipa::openapi::schema::Object::new(),
        ))
    })
}

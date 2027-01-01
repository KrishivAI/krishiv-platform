// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tenancy routes of phase 1 (`tenancy.md` section 7): the caller's organization, its workspaces, and a
//! workspace's settings. Their handlers are TN1-1's; the shapes are here until a tenancy module crate exists.
//! The organization's operations (`/api/v1/org/operations/{op}`) are the frame's (API1-1).

use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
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

/// One holder's quota in a workspace, or the workspace's default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WorkspaceQuota {
    /// The quota: `personal_storage`, the bytes of the holder's personal schemas.
    pub quota: String,
    /// A principal's id (`usr_` or `sp_`), or `default`.
    pub holder: String,
    /// `person`, `service` or `agent`; null for the default.
    #[schema(required, nullable)]
    pub holder_kind: Option<String>,
    /// The limit that applies; null is no limit.
    #[schema(required, nullable)]
    pub limit: Option<i64>,
    /// `bytes`.
    pub unit: String,
    /// What the holder uses now; null for the default.
    #[schema(required, nullable)]
    pub in_use: Option<i64>,
    /// `ok`, `warned` (80% of the limit or more) or `exceeded`; null for the default.
    #[schema(required, nullable)]
    pub state: Option<String>,
    /// Raised by every change of the holder's own limit, `0` while it has none; the `ETag`.
    pub version: i64,
}

/// The quotas of a workspace that the caller sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WorkspaceQuotas {
    /// The default first, then the holders by id.
    pub quotas: Vec<WorkspaceQuota>,
}

/// The body that sets a holder's limit, or the default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceQuotaValue {
    /// The limit in the quota's unit; `null` is no limit.
    #[schema(required, nullable, minimum = 0)]
    pub limit: Option<i64>,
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
.query(&[QueryParam::one_of(
    "state",
    "`deleting`: only the deleted workspaces, for an organization admin; anyone else gets an empty page. Absent: \
     only the ones that are not deleted.",
    &["deleting"],
)])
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

/// `GET /api/v1/w/{ws}/quotas`.
pub static WORKSPACE_QUOTAS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/quotas",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(3)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "list_workspace_quotas",
    summary: "The default quota and the caller's own; every holder's for an admin.",
    request: None,
    answers: &[Answer::json(200, "The quotas.", schema::<WorkspaceQuotas>)],
});

/// `PUT /api/v1/w/{ws}/quotas/{quota}/{holder}`.
pub static WORKSPACE_QUOTA_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/quotas/{quota}/{holder}",
    WS_ADMIN,
    Audit::Action("quota.set"),
)
.phase(3)
.versioned(VERSIONED)
.doc(Doc {
    operation_id: "set_workspace_quota",
    summary: "Sets a holder's limit, or with the holder `default` the workspace's default.",
    request: Some(schema::<WorkspaceQuotaValue>),
    answers: &[Answer::json(200, "The quota.", schema::<WorkspaceQuota>)],
});

/// The tenancy entries.
pub(crate) fn entries() -> [&'static RouteEntry; 15] {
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
        &WORKSPACE_QUOTAS,
        &WORKSPACE_QUOTA_PUT,
    ]
}

/// The names no workspace takes, in lower case: those no resource takes, and the catalog's that are well-formed
/// (`tenancy.md` section 3 rule 6). The schema of a workspace name leaves them out; a test of `platformd`, which sees
/// both lists, keeps this one equal to them.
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
    crate::field_schema::name_but(RESERVED_WORKSPACE_NAMES)
}

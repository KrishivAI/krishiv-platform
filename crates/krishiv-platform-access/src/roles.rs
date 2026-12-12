// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Role bindings (section 6 rows 4 and 5): a workspace's roles (`role_bindings`: viewer, operator, admin) and the
//! organization admin role (`org_role_bindings`). A principal's roles are set as a whole by `PUT
//! …/role-bindings/{principal}`; an empty list removes them. The last organization admin cannot be removed (`409
//! last_admin`).

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry};
use krishiv_platform_types::PrincipalRef;
use serde::{Deserialize, Serialize};

const WS_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};
const ORG_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};

/// A role: the workspace's three, or the organization admin; an open value.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A workspace's viewer.
    Viewer,
    /// A workspace's operator.
    Operator,
    /// A workspace's admin (a delegated admin when not an organization admin).
    Admin,
    /// The organization admin (organization bindings only).
    OrgAdmin,
}

/// One principal's roles in a scope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RoleBinding {
    /// The principal's id.
    pub id: String,
    /// The principal.
    pub principal: PrincipalRef,
    /// Its name.
    pub name: String,
    /// The roles it holds here.
    pub roles: Vec<Role>,
}

/// The body of `PUT …/role-bindings/{principal}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    /// Every role the principal holds here after the call.
    pub roles: Vec<Role>,
}

/// `GET /api/v1/w/{ws}/role-bindings`.
pub static BINDINGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/role-bindings",
    WS_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_role_bindings",
    summary: "Who holds a role in the workspace, by name.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<RoleBinding>)],
});

/// `PUT /api/v1/w/{ws}/role-bindings/{principal}`.
pub static BINDING_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/role-bindings/{principal}",
    WS_ADMIN,
    Audit::Action("role_binding.set"),
)
.phase(1)
.doc(Doc {
    operation_id: "set_role_binding",
    summary: "Sets a member's workspace roles; an empty list removes them.",
    request: Some(schema::<Roles>),
    answers: &[Answer::json(200, "The binding.", schema::<RoleBinding>)],
});

/// `GET /api/v1/org/role-bindings`.
pub static ORG_BINDINGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/role-bindings",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_org_role_bindings",
    summary: "The organization admins, by name.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<RoleBinding>)],
});

/// `PUT /api/v1/org/role-bindings/{principal}`.
pub static ORG_BINDING_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/org/role-bindings/{principal}",
    ORG_ADMIN,
    Audit::Action("org_role_binding.set"),
)
.phase(1)
.doc(Doc {
    operation_id: "set_org_role_binding",
    summary: "Makes a person an organization admin, or not; the last one stays (`409 last_admin`).",
    request: Some(schema::<Roles>),
    answers: &[Answer::json(200, "The binding.", schema::<RoleBinding>)],
});

/// The role-binding entries.
pub(crate) fn entries() -> [&'static RouteEntry; 4] {
    [&BINDINGS, &BINDING_PUT, &ORG_BINDINGS, &ORG_BINDING_PUT]
}

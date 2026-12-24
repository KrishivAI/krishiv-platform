// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Governed tags (design `platform-id2-governed-tags.md` section 1, row ID2-3a): a tag is a workspace object with
//! an owner, a key unique in the workspace (compared as the catalog compares names) and an optional list of allowed
//! values. Its routes are handled in [`crate::tag_routes`].
//!
//! The route table asks only `USE` on the workspace; each handler decides the tag's own verb: `USE` on the tag to
//! see it (otherwise `404`), `CREATE TAG` on the workspace to make one, `MANAGE` on the tag to change or delete it.
//! The three writes record their own `403`s, which name the privilege the caller lacked rather than the route's `USE`.
//!
//! **Assignments** (design section 2) are handled in [`crate::tag_assignment_routes`]: putting a tag on an object
//! or a column, or taking it off, needs `WRITE` on the tag and `MANAGE` on the object; the tag's assignment list
//! needs `USE` on the tag and holds only the objects the caller sees.
//!
//! **Policies** (design section 4, row ID2-4) are handled in [`crate::policy_routes`]: a mask for the columns that
//! carry the tag, or a row filter for the tables that do. Making or deleting one needs `MANAGE` on the tag, seeing
//! them `USE`.

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Credential, Method, QueryParam, RouteEntry, VersionField};
use krishiv_platform_types::{PageToken, PrincipalRef, TagAssignmentId, TagPolicyId};
use serde::{Deserialize, Serialize};

const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// A governed tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Tag {
    /// The tag's id (`tag_…`).
    pub id: String,
    /// Its key, as it was written (NFC); unique in the workspace without regard to case.
    pub key: String,
    /// The values an assignment may name; empty when the tag takes no value.
    pub allowed_values: Vec<String>,
    /// Free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub description: Option<String>,
    /// Its owner, who holds `MANAGE` on it.
    pub owner: PrincipalRef,
    /// Who made it.
    pub created_by: PrincipalRef,
    /// When it was made.
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it last changed.
    #[schema(format = DateTime)]
    pub updated_at: String,
    /// Its version, which each change raises: the `ETag`, for `If-Match`.
    pub version: u64,
}

/// The body of `POST /api/v1/w/{ws}/tags`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewTag {
    /// The key: 1 to 255 characters, no control character, `=` or `/`, no space at either end.
    pub key: String,
    /// The values an assignment may name (at most 100, each 1 to 255 characters, no two alike); none by default.
    #[serde(default)]
    pub allowed_values: Vec<String>,
    /// Free text, at most 2,000 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub description: Option<String>,
}

/// The body of `PATCH /api/v1/w/{ws}/tags/{tag}`: the fields to change; an absent one is kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TagPatch {
    /// Every allowed value after the call. A value in use by an assignment, a grant or a policy cannot be removed,
    /// and a tag that is assigned without a value cannot be given its first values (`409`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub allowed_values: Option<Vec<String>>,
    /// The new description; an empty string removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub description: Option<String>,
}

/// `GET /api/v1/w/{ws}/tags`.
pub static TAGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tags",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["key", "id"])
.doc(Doc {
    operation_id: "list_tags",
    summary: "The workspace's governed tags the caller may use, by key.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Tag>)],
});

/// `POST /api/v1/w/{ws}/tags`.
pub static TAG_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/tags",
    WS_USE,
    Audit::Action("tag.create"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "create_tag",
    summary: "Makes a governed tag, owned by the caller; needs `CREATE TAG` on the workspace. A key in use is \
              `409 KRISHIV_TAG_EXISTS`.",
    request: Some(schema::<NewTag>),
    answers: &[Answer::json(201, "The tag.", schema::<Tag>)],
});

/// `GET /api/v1/w/{ws}/tags/{tag}`.
pub static TAG: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tags/{tag}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_tag",
    summary: "One governed tag; needs `USE` on it. `ETag` is the `version`.",
    request: None,
    answers: &[Answer::json(200, "The tag.", schema::<Tag>)],
});

/// `PATCH /api/v1/w/{ws}/tags/{tag}`.
pub static TAG_UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/tags/{tag}",
    WS_USE,
    Audit::Action("tag.update"),
)
.phase(2)
.versioned(VersionField::Version)
.records_own_denials()
.doc(Doc {
    operation_id: "update_tag",
    summary: "Changes a tag's allowed values or description; needs `MANAGE` on it. Removing a value that an \
              assignment, a grant or a policy uses, or giving the first values to a tag assigned without one, is \
              `409 KRISHIV_TAG_VALUE_IN_USE`. `If-Match` takes the `version` the change is based on.",
    request: Some(schema::<TagPatch>),
    answers: &[
        Answer::json(200, "The tag.", schema::<Tag>),
        Answer::empty(412, "The tag changed since the version in `If-Match`."),
    ],
});

/// `DELETE /api/v1/w/{ws}/tags/{tag}`.
pub static TAG_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/tags/{tag}",
    WS_USE,
    Audit::Action("tag.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.records_own_denials()
.doc(Doc {
    operation_id: "delete_tag",
    summary: "Deletes a tag with its assignments, grants and policies, in one change; needs `MANAGE` on it. `If-Match` takes \
              the `version` the caller read.",
    request: None,
    answers: &[
        Answer::empty(204, "Deleted."),
        Answer::empty(412, "The tag changed since the version in `If-Match`."),
    ],
});

/// A tag on an object or one of its columns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TagAssignment {
    /// The assignment's id (`tga_…`); a change of value keeps it.
    pub id: TagAssignmentId,
    /// The tag (`tag_…`).
    pub tag: String,
    /// The tag's key.
    pub key: String,
    /// The object, as `<kind>/<id>`.
    pub object: String,
    /// The object's name; given in a list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// The column the tag is on; absent for the object itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub column: Option<String>,
    /// The value; absent for a tag that takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub value: Option<String>,
    /// Who assigned it (last).
    pub assigned_by: PrincipalRef,
    /// When.
    #[schema(format = DateTime)]
    pub assigned_at: String,
}

/// The body of `PUT /api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TagAssignmentBody {
    /// One of the tag's allowed values; absent for a tag that has none, required for one that has some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub value: Option<String>,
    /// A column of the table or view (1 to 255 characters); absent for the object itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub column: Option<String>,
}

/// One page of `GET /api/v1/w/{ws}/tags/{tag}/assignments`: only the objects the caller sees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TagAssignmentPage {
    /// The assignments, by `(assigned_at, id)`.
    pub items: Vec<TagAssignment>,
    /// The token for the next page; absent on the last, and when `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
    /// The scan stopped at its bound (1,000 assignments) before the page was full: the list ends here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

const COLUMN: &[QueryParam] = &[QueryParam::optional(
    "column",
    "The column the tag is on; absent for the object itself.",
)];

/// `PUT /api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}`.
pub static TAG_ASSIGN: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}",
    WS_USE,
    Audit::Action("tag.assign"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "assign_tag",
    summary: "Puts a tag on an object or one of its columns, or changes its value there; needs `WRITE` on the tag \
              and `MANAGE` on the object.",
    request: Some(schema::<TagAssignmentBody>),
    answers: &[Answer::json(200, "The assignment.", schema::<TagAssignment>)],
});

/// `DELETE /api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}?column=`.
pub static TAG_UNASSIGN: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}",
    WS_USE,
    Audit::Action("tag.unassign"),
)
.phase(2)
.records_own_denials()
.query(COLUMN)
.doc(Doc {
    operation_id: "unassign_tag",
    summary: "Takes a tag off an object or one of its columns; needs `WRITE` on the tag and `MANAGE` on the object.",
    request: None,
    answers: &[Answer::empty(204, "Removed.")],
});

/// `GET /api/v1/w/{ws}/tags/{tag}/assignments`.
pub static TAG_ASSIGNMENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tags/{tag}/assignments",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["assigned_at", "id"])
.doc(Doc {
    operation_id: "list_tag_assignments",
    summary: "The objects and columns a tag is on; needs `USE` on the tag. Objects the caller cannot see are left \
              out.",
    request: None,
    answers: &[Answer::json(200, "One page.", schema::<TagAssignmentPage>)],
});

/// What a tag's policy does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TagPolicyKind {
    /// Shows a value in place of a column's.
    Mask,
    /// Decides which rows of a table are shown.
    RowFilter,
}

/// A policy of a tag: what a compute shows of what carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TagPolicy {
    /// The policy's id (`tgp_…`).
    pub id: TagPolicyId,
    /// The tag (`tag_…`).
    pub tag: String,
    /// The tag's key.
    pub key: String,
    /// The value it is for; absent when it is for every value, and for a tag that takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub value: Option<String>,
    /// A mask or a row filter.
    pub kind: TagPolicyKind,
    /// Its SQL.
    pub expression: String,
    /// The teams it does not apply to; one deleted since is left out.
    pub except_teams: Vec<PrincipalRef>,
    /// Who made it.
    pub created_by: PrincipalRef,
    /// When.
    #[schema(format = DateTime)]
    pub created_at: String,
}

/// The body of `POST /api/v1/w/{ws}/tags/{tag}/policies`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewTagPolicy {
    /// One of the tag's allowed values; absent for every value, and for a tag that takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub value: Option<String>,
    /// A mask or a row filter.
    pub kind: TagPolicyKind,
    /// SQL of at most 4,000 characters, checked when it is saved: literals, operators, `CASE`, `CAST` and the
    /// deterministic built-in functions. A mask names the column's value `col` and gives the value to show; a row
    /// filter is a condition over the table's columns, and a row is shown when it is true. `:groups` is the list
    /// of the reader's teams. Subqueries, other tables, windows and aggregates are refused.
    pub expression: String,
    /// The teams it does not apply to (`team_…`), at most 100; none by default.
    #[serde(default)]
    pub except_teams: Vec<String>,
}

/// `GET /api/v1/w/{ws}/tags/{tag}/policies`.
pub static TAG_POLICIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tags/{tag}/policies",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_tag_policies",
    summary: "The masks and row filters of a tag; needs `USE` on the tag.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<TagPolicy>)],
});

/// `POST /api/v1/w/{ws}/tags/{tag}/policies`.
pub static TAG_POLICY_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/tags/{tag}/policies",
    WS_USE,
    Audit::Action("policy.create"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "create_tag_policy",
    summary: "Gives a tag a mask for the columns that carry it, or a row filter for the tables that do; needs \
              `MANAGE` on the tag. A table that a policy applies to is read through a compute only.",
    request: Some(schema::<NewTagPolicy>),
    answers: &[Answer::json(201, "The policy.", schema::<TagPolicy>)],
});

/// `DELETE /api/v1/w/{ws}/tags/{tag}/policies/{id}`.
pub static TAG_POLICY_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/tags/{tag}/policies/{id}",
    WS_USE,
    Audit::Action("policy.delete"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "delete_tag_policy",
    summary: "Deletes a policy of a tag; needs `MANAGE` on the tag.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// The tag entries.
pub(crate) fn entries() -> [&'static RouteEntry; 11] {
    [
        &TAGS,
        &TAG_CREATE,
        &TAG,
        &TAG_UPDATE,
        &TAG_DELETE,
        &TAG_ASSIGN,
        &TAG_UNASSIGN,
        &TAG_ASSIGNMENTS,
        &TAG_POLICIES,
        &TAG_POLICY_CREATE,
        &TAG_POLICY_DELETE,
    ]
}

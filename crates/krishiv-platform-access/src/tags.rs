// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Governed tags (design `platform-id2-governed-tags.md` section 1, row ID2-3a): a tag is a workspace object with
//! an owner, a key unique in the workspace (compared as the catalog compares names) and an optional list of allowed
//! values. Its routes are handled in [`crate::tag_routes`].
//!
//! The route table asks only `USE` on the workspace; each handler decides the tag's own verb: `USE` on the tag to
//! see it (otherwise `404`), `CREATE TAG` on the workspace to make one, `MANAGE` on the tag to change or delete it.
//! The three writes record their own `403`s, which name the privilege the caller lacked rather than the route's `USE`.

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry};
use krishiv_platform_types::PrincipalRef;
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
    /// Every allowed value after the call. A value in use by an assignment cannot be removed (`409`).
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
.doc(Doc {
    operation_id: "get_tag",
    summary: "One governed tag; needs `USE` on it.",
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
.records_own_denials()
.doc(Doc {
    operation_id: "update_tag",
    summary: "Changes a tag's allowed values or description; needs `MANAGE` on it. Removing a value an assignment \
              uses is `409 KRISHIV_TAG_VALUE_IN_USE`.",
    request: Some(schema::<TagPatch>),
    answers: &[Answer::json(200, "The tag.", schema::<Tag>)],
});

/// `DELETE /api/v1/w/{ws}/tags/{tag}`.
pub static TAG_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/tags/{tag}",
    WS_USE,
    Audit::Action("tag.delete"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "delete_tag",
    summary: "Deletes a tag with its assignments and grants, in one change; needs `MANAGE` on it.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// The tag entries.
pub(crate) fn entries() -> [&'static RouteEntry; 5] {
    [&TAGS, &TAG_CREATE, &TAG, &TAG_UPDATE, &TAG_DELETE]
}

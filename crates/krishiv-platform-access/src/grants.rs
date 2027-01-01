// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants (section 6a rows `grants?object=` and `shared`): `GET, POST, DELETE /api/v1/w/{ws}/grants` and
//! `/api/v1/org/grants`, `POST /api/v1/w/{ws}/access:explain`, and `GET /api/v1/w/{ws}/shared`.
//!
//! **The credentials.** Reading the grants of an object asks for `use` on the workspace; the handler then answers
//! by section 6a's rule (`MANAGE` on the object sees every row, another caller who sees the object only its own
//! rows, one who cannot see it `404`). A write asks for `manage` on the object the body names (`resource_kind`
//! `object`: the kind comes from the body, so the checker decides on it). `/org/grants` asks `manage` on the
//! organization for all three: an organization admin (section 6's table, [`crate::org_grant_routes`]).

use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, schema};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry};
use krishiv_platform_types::{GrantId, PageToken, PrincipalRef};
use serde::{Deserialize, Deserializer, Serialize};

/// `?object=&grantee=` of `GET …/grants`.
const GRANTS_QUERY: &[QueryParam] = &[
    QueryParam::required(
        "object",
        "The object, `<kind>/<id>` or `<kind>/<name>` (`table/main.ops.readings`).",
    ),
    QueryParam::optional(
        "grantee",
        "Only the rows of this principal's id (and of the teams it is in); the owner and warnings likewise.",
    ),
];

/// `?object=&grantee=` of `GET /org/grants`.
const ORG_GRANTS_QUERY: &[QueryParam] = &[
    QueryParam::required(
        "object",
        "The object, `<kind>/<id>`: a team or a service principal, by its id only.",
    ),
    QueryParam::optional(
        "grantee",
        "Only the rows of this principal's id (and of the teams it is in).",
    ),
];

/// Any member of the workspace.
const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
/// An organization admin (`/org/grants`, all three: section 6's table).
const ORG_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};
/// `MANAGE` on the object the body names.
const OBJECT_MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "object",
};

/// Where a grant row comes from: `"direct"`, `{"inherited_from": …}` or `{"role": …}`. Its schema is written by hand
/// so that the two object forms are closed (`additionalProperties: false`), as `serde` reads them: a derived one
/// leaves them open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantSource {
    /// A grant on this object.
    Direct,
    /// A grant on a parent that reaches this object: `<kind>/<id>` of the parent.
    InheritedFrom(String),
    /// A workspace role the grantee holds (`viewer`, `operator`, `admin`).
    Role(String),
}

impl utoipa::PartialSchema for GrantSource {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{AdditionalProperties, ObjectBuilder, OneOfBuilder, Type};
        let text = |description: &str| {
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some(description))
        };
        let one_field = |field: &str, description: &str| {
            ObjectBuilder::new()
                .schema_type(Type::Object)
                .description(Some(description))
                .property(field, text(description))
                .required(field)
                .additional_properties(Some(AdditionalProperties::FreeForm(false)))
        };
        OneOfBuilder::new()
            .description(Some("Where a grant row comes from."))
            .item(text("A grant on this object.").enum_values(Some(["direct"])))
            .item(one_field(
                "inherited_from",
                "A grant on a parent that reaches this object: `<kind>/<id>` of the parent; or one on a governed tag \
                 that this object or a parent carries: `tag/<tag_…>`, with `=<value>` for a grant on one value.",
            ))
            .item(one_field(
                "role",
                "A workspace role the grantee holds (`viewer`, `operator`, `admin`).",
            ))
            .into()
    }
}

impl utoipa::ToSchema for GrantSource {}

/// One row of an object's grants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Grant {
    /// The grantee.
    pub grantee: PrincipalRef,
    /// The verb (`USE`, `READ`, `WRITE`, `RUN`, `CREATE`, `MANAGE`).
    pub verb: String,
    /// For `CREATE`, the object kind it creates; empty for every other verb.
    pub kind: String,
    /// Where the row comes from; inherited and role rows are read-only in the dialog.
    pub source: GrantSource,
    /// When the grant ends (RFC 3339): from then on it gives nothing. Absent when it has no end; an inherited row
    /// shows the parent grant's end, and a role has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub expires_at: Option<String>,
}

/// A warning the server attaches to an object's grants; an open value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrantWarningCode {
    /// The grantee lacks `USE` on a parent, so the grant gives nothing.
    ParentNotVisible,
    /// A parent grant already gives the verb, and ends no earlier than the grant on the object.
    AlreadyInherited,
}

/// A warning about one grantee's rows; a caller without `MANAGE` gets only those about its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct GrantWarning {
    /// What it is.
    pub code: GrantWarningCode,
    /// Whom it is about.
    pub grantee: PrincipalRef,
}

/// The grants of one object (`GET …/grants?object=<kind>/<id>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ObjectGrants {
    /// The object's owner (ownership is a column, read as `MANAGE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub owner: Option<PrincipalRef>,
    /// The rows the caller may see.
    pub items: Vec<Grant>,
    /// The server's warnings.
    pub warnings: Vec<GrantWarning>,
}

/// The body of `POST` (adds) and `DELETE` (removes) of `…/grants`. An add that exists and a remove that does
/// not are no change (an add that asks for another end than the grant has changes it); a call that changes nothing
/// writes nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantChange {
    /// The object, `<kind>/<id>` or `<kind>/<name>` (`table/main.ops.readings`).
    pub object: String,
    /// The grantee's id.
    pub grantee: String,
    /// The verbs to add or remove.
    pub verbs: Vec<String>,
    /// For `CREATE`, the object kind it creates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub kind: Option<String>,
    /// `POST` on an object of a workspace only: when the grants end (RFC 3339 with an offset, in the future).
    /// Absent, a grant that exists keeps its end and a new one has none; `null` removes the end. `MANAGE` takes no
    /// end.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub expires_at: Option<Option<String>>,
}

/// The body of `POST` (adds) and `DELETE` (removes) of `/org/grants`. An add that exists and a remove that does not
/// are no change and write nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OrgGrantChange {
    /// The object, `<kind>/<id>`: a team or a service principal, by its id only.
    pub object: String,
    /// The grantee's id.
    pub grantee: String,
    /// The verbs to add or remove.
    pub verbs: Vec<String>,
    /// Not taken here: it goes with `CREATE`, which no object of the organization has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub kind: Option<String>,
    /// Not taken here: a grant on the organization has no end.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub expires_at: Option<Option<String>>,
}

/// A field that is present (`Some`), with `null` as `Some(None)`; absent is `None` through `#[serde(default)]`.
fn present<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

/// `POST /api/v1/w/{ws}/access:explain`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExplainRequest {
    /// The principal asked about; the caller when absent (read, not recorded). Another principal needs
    /// `MANAGE` on the object and is recorded (`access.explain`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub principal: Option<String>,
    /// The verb.
    pub verb: String,
    /// The object, `<kind>/<id>` or `<kind>/<name>` (`table/main.ops.readings`).
    pub object: String,
}

/// One link of a decision's chain: the grant, where it sits and how the principal holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ChainLink {
    /// The object the grant or the missing `USE` sits on, `<kind>/<id>`.
    pub object: String,
    /// The verb.
    pub verb: String,
    /// How it is held: `direct`, `team`, `role`, `owner`, `member` (membership gives `USE` on the workspace),
    /// `organization_admin`, `tag` (a `READ` on a governed tag that `object` carries); or `missing`.
    pub held_by: String,
    /// The team it is held through (`team`, or a `role` or `tag` grant of a team), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub through: Option<String>,
    /// The role (`viewer`, `operator`, `admin`) of a `role` link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub role: Option<String>,
    /// The governed tag (`tag_…`) the grant of a `tag` link sits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub tag: Option<String>,
    /// When the grant ends (RFC 3339): from then on it gives nothing. Absent when it has no end or is no grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub expires_at: Option<String>,
}

/// The answer of `access:explain`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Explanation {
    /// Whether the verb is allowed.
    pub allowed: bool,
    /// The chain that allows it, or the links up to the missing one.
    pub chain: Vec<ChainLink>,
    /// A denial by the principal's state names the state (`deactivated`) and no grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub state: Option<String>,
}

/// One row of the shared lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Shared {
    /// The grant row's id.
    pub id: GrantId,
    /// The object, `<kind>/<id>`.
    pub object: String,
    /// The object's name.
    pub name: String,
    /// The verb (`USE`, `READ`, `WRITE`, `RUN`, `RUN CODE`, `CREATE`, `MANAGE`).
    pub verb: String,
    /// For `CREATE`, the object kind it creates; empty for every other verb.
    pub kind: String,
    /// The grantee.
    pub grantee: PrincipalRef,
    /// Who granted it.
    pub granted_by: PrincipalRef,
    /// When (RFC 3339).
    #[schema(format = DateTime)]
    pub granted_at: String,
    /// When the grant ends (RFC 3339): from then on it gives nothing. Absent when it has no end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub expires_at: Option<String>,
}

/// One page of `GET …/shared`: the objects shared with the caller, only those the caller may see.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SharedPage {
    /// The rows, by `(granted_at, id)`.
    pub items: Vec<Shared>,
    /// The token for the next page; absent on the last, and when `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
    /// The scan stopped at its bound (1,000 candidates) before the page was full: the list ends here. It tells
    /// only that at least 1,000 rows of the caller's matched, visible or not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// `GET /api/v1/w/{ws}/grants?object=&grantee=`.
pub static GRANTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/grants",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.query(GRANTS_QUERY)
.doc(Doc {
    operation_id: "list_grants",
    summary: "The grants of `object` (`<kind>/<id or name>`) the caller may see, with inherited and role rows.",
    request: None,
    answers: &[Answer::json(200, "The grants.", schema::<ObjectGrants>)],
});

/// `POST /api/v1/w/{ws}/grants`.
///
/// `200`, not `201` (api.md section 1 item 2): a grant change makes no single resource with a `Location`; the
/// answer is the object's grants after the change.
pub static GRANT_ADD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/grants",
    OBJECT_MANAGE,
    Audit::Action("grant.create"),
)
.phase(1)
.records_own_denials()
.doc(Doc {
    operation_id: "add_grants",
    summary: "Adds verbs on an object to a grantee, with an end if asked; notifies the members it reaches.",
    request: Some(schema::<GrantChange>),
    answers: &[Answer::json(
        200,
        "The object's grants.",
        schema::<ObjectGrants>,
    )],
});

/// `DELETE /api/v1/w/{ws}/grants`.
pub static GRANT_REMOVE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/grants",
    OBJECT_MANAGE,
    Audit::Action("grant.delete"),
)
.phase(1)
.records_own_denials()
.doc(Doc {
    operation_id: "remove_grants",
    summary: "Removes verbs on an object from a grantee.",
    request: Some(schema::<GrantChange>),
    answers: &[Answer::empty(204, "Removed.")],
});

/// `POST /api/v1/w/{ws}/access:explain`.
pub static EXPLAIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/access:explain",
    WS_USE,
    Audit::Action("access.explain"),
)
.phase(1)
.records_own_denials()
.doc(Doc {
    operation_id: "explain_access",
    summary: "Why a principal may or may not use a verb on an object: the chain, or the missing grant.",
    request: Some(schema::<ExplainRequest>),
    answers: &[Answer::json(
        200,
        "The explanation.",
        schema::<Explanation>,
    )],
});

/// `GET /api/v1/w/{ws}/shared?direction=with_me|by_me&kind=`.
pub static SHARED: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/shared",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["granted_at", "id"])
.query(&[
    QueryParam::required_one_of(
        "direction",
        "`with_me`: the rows granted to the caller or its teams; `by_me`: the rows the caller granted.",
        &["with_me", "by_me"],
    ),
    QueryParam::optional("kind", "Only objects of this kind."),
])
.doc(Doc {
    operation_id: "list_shared",
    summary: "What is shared with the caller (`with_me`) or by the caller (`by_me`); objects it cannot see are left out.",
    request: None,
    answers: &[Answer::json(200, "One page.", schema::<SharedPage>)],
});

/// `GET /api/v1/org/grants?object=&grantee=`.
pub static ORG_GRANTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/grants",
    ORG_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(1)
.query(ORG_GRANTS_QUERY)
.doc(Doc {
    operation_id: "list_org_grants",
    summary: "The grants on an organization object (a team, a service principal).",
    request: None,
    answers: &[Answer::json(200, "The grants.", schema::<ObjectGrants>)],
});

/// `POST /api/v1/org/grants`.
///
/// `200`, not `201` (api.md section 1 item 2): a grant change makes no single resource with a `Location`; the
/// answer is the object's grants after the change.
pub static ORG_GRANT_ADD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/grants",
    ORG_ADMIN,
    Audit::Action("org_grant.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "add_org_grants",
    summary: "Adds verbs on an organization object to a grantee.",
    request: Some(schema::<OrgGrantChange>),
    answers: &[Answer::json(
        200,
        "The object's grants.",
        schema::<ObjectGrants>,
    )],
});

/// `DELETE /api/v1/org/grants`.
pub static ORG_GRANT_REMOVE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/org/grants",
    ORG_ADMIN,
    Audit::Action("org_grant.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "remove_org_grants",
    summary: "Removes verbs on an organization object from a grantee.",
    request: Some(schema::<OrgGrantChange>),
    answers: &[Answer::empty(204, "Removed.")],
});

/// The grant entries.
pub(crate) fn entries() -> [&'static RouteEntry; 8] {
    [
        &GRANTS,
        &GRANT_ADD,
        &GRANT_REMOVE,
        &EXPLAIN,
        &SHARED,
        &ORG_GRANTS,
        &ORG_GRANT_ADD,
        &ORG_GRANT_REMOVE,
    ]
}

#[cfg(test)]
mod tests {
    use super::GrantSource;

    /// The object forms of a grant's source are closed: `{"role": …, "inherited_from": …}` matches no form, in
    /// the schema as in `serde`.
    #[test]
    fn a_source_object_with_another_field_is_refused() {
        let schema = serde_json::to_value(<GrantSource as utoipa::PartialSchema>::schema())
            .unwrap_or_default();
        let objects: Vec<_> = schema["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|form| form["type"] == "object")
            .collect();
        assert_eq!(objects.len(), 2, "{schema}");
        assert!(
            objects
                .iter()
                .all(|form| form["additionalProperties"] == false),
            "{schema}"
        );
        let mixed = r#"{"role":"viewer","inherited_from":"workspace/ws_1"}"#;
        assert!(serde_json::from_str::<GrantSource>(mixed).is_err());
        assert_eq!(
            serde_json::from_str::<GrantSource>(r#"{"role":"viewer"}"#).ok(),
            Some(GrantSource::Role("viewer".to_owned()))
        );
    }
}

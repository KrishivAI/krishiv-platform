// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's identity routes (7 to 9 and section 6a's `members` and `principals` rows): its members (only
//! an admin adds, X1), the Share picker, the compute and statement tokens (section 3a rules 4 and 4a) and the
//! data-plane tickets.

use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
use krishiv_platform_api::{Audit, Method, RouteEntry};
use serde::{Deserialize, Serialize};

use crate::common::{PrincipalKind, WS_ADMIN, WS_USE};
use crate::org::{Member, NewMember};

/// One principal the Share picker offers: nothing else of it (no state, credentials or bindings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PrincipalChoice {
    /// Its id.
    pub id: String,
    /// Its kind.
    pub kind: PrincipalKind,
    /// Its name.
    pub name: String,
    /// A person's address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub email: Option<String>,
}

/// The picker's answer: at most 20, no page token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PrincipalChoices {
    /// The matches, exact names first.
    pub items: Vec<PrincipalChoice>,
}

/// A compute token for the caller (X10).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ComputeToken {
    /// The token, for the compute's Spark Connect or Flight SQL endpoint.
    pub token: krishiv_platform_types::Secret,
    /// When it ends (RFC 3339).
    #[schema(format = DateTime)]
    pub expires_at: String,
}

/// The page's statement token for one compute (HQ14-1): its audience is the compute's own, it lives 10 minutes and
/// is held in memory only.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct StatementToken {
    /// The token, for `Authorization: Bearer` on the compute's statement routes.
    pub token: krishiv_platform_types::Secret,
    /// When it ends (RFC 3339). The page mints again before then, and after a `401`.
    #[schema(format = DateTime)]
    pub expires_at: String,
    /// The compute (`cmp_...`).
    pub compute: String,
    /// Where the statement routes answer: the compute's `endpoints.statements`.
    pub endpoint: String,
}

/// `POST …/statement-tokens`: `{}` for the page's statement token (HQ2), or a handle-bound one (HQ2a): `statement`
/// and `space` together. A body with one of the two only is refused (`400 invalid_request`), and the document says
/// so: its schema is one of the two forms, each closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "StatementTokenWire")]
pub struct StatementTokenRequest {
    /// The statement handle the token is bound to (HQ2a); set with `space`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement: Option<String>,
    /// The space the statement runs in; set with `statement`. Once this form is served, the caller needs `USE` on
    /// the space instead of `RUN` on the compute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
}

/// The body as sent, before the pair is checked. A field is absent or a string: an explicit `null` is refused, as
/// the document's closed forms refuse it (`{"statement": null, "space": null}` is not `{}`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatementTokenWire {
    #[serde(default, deserialize_with = "present_text")]
    statement: Option<String>,
    #[serde(default, deserialize_with = "present_text")]
    space: Option<String>,
}

/// A field that is present holds a string; only its absence means `None`.
fn present_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

impl TryFrom<StatementTokenWire> for StatementTokenRequest {
    type Error = &'static str;

    fn try_from(wire: StatementTokenWire) -> Result<Self, Self::Error> {
        if wire.statement.is_some() != wire.space.is_some() {
            return Err("`statement` and `space` go together: send both or neither");
        }
        Ok(Self {
            statement: wire.statement,
            space: wire.space,
        })
    }
}

impl utoipa::PartialSchema for StatementTokenRequest {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{AdditionalProperties, ObjectBuilder, OneOfBuilder, Type};
        let closed = || AdditionalProperties::FreeForm(false);
        let text = |description: &str| {
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some(description))
        };
        let page = ObjectBuilder::new()
            .schema_type(Type::Object)
            .description(Some("`{}`: the page's statement token (HQ2)."))
            .additional_properties(Some(closed()));
        let bound = ObjectBuilder::new()
            .schema_type(Type::Object)
            .description(Some("A token bound to one statement handle (HQ2a). Not served yet: `400`."))
            .property(
                "statement",
                text("The statement handle the token is bound to."),
            )
            .property(
                "space",
                text(
                    "The space the statement runs in. Once this form is served, the caller needs `USE` on the \
                     space instead of `RUN` on the compute.",
                ),
            )
            .required("statement")
            .required("space")
            .additional_properties(Some(closed()));
        OneOfBuilder::new()
            .description(Some(
                "`POST …/statement-tokens`: no body or `{}` for the page's statement token. `statement` and \
                 `space` together ask for a handle-bound one, which is not served yet (`400`).",
            ))
            .item(page)
            .item(bound)
            .into()
    }
}

impl utoipa::ToSchema for StatementTokenRequest {}

/// The kinds of ticket; only `files` so far (`gateway` and `experiment` come later).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TicketKind {
    /// A small file of a volume, through the data plane.
    Files,
}

/// What a ticket allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TicketMode {
    /// One `GET`.
    Read,
    /// One `PUT`.
    Write,
}

/// `POST /api/v1/w/{ws}/tickets`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TicketRequest {
    /// The kind.
    pub kind: TicketKind,
    /// The volume's name (`me.files` for My files).
    pub volume: String,
    /// The file's path in the volume.
    pub path: String,
    /// Read or write.
    pub mode: TicketMode,
}

/// A ticket for one data-plane call: sent as `Authorization: Ticket <ticket>`, with no cookie.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Ticket {
    /// The ticket.
    pub ticket: krishiv_platform_types::Secret,
    /// The data plane's small-file path on the console's origin.
    pub url: String,
    /// When it ends (RFC 3339).
    #[schema(format = DateTime)]
    pub expires_at: String,
}

/// The kinds `kind` takes in the member and principal searches (agents are service principals).
pub(crate) const MEMBER_KINDS: &[&str] = &["person", "team", "service_principal"];

/// What `include` adds to the member list.
pub(crate) const MEMBER_INCLUDES: &[&str] = &["team_members"];

/// `GET /api/v1/w/{ws}/members?q=&kind=&include=`.
pub static MEMBERS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/members",
    WS_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["name", "id"])
.query(&[
    QueryParam::optional("q", "A prefix of the name or the address."),
    QueryParam::one_of("kind", "Only members of this kind.", MEMBER_KINDS),
    QueryParam::one_of(
        "include",
        "Also the principals that are members only through a team; `through` names the teams.",
        MEMBER_INCLUDES,
    ),
])
.doc(Doc {
    operation_id: "list_members",
    summary: "The workspace's members, by name; `q` a prefix of the name or address, `kind` one kind.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Member>)],
});

/// `POST /api/v1/w/{ws}/members`.
pub static MEMBER_ADD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/members",
    WS_ADMIN,
    Audit::Action("workspace.member_add"),
)
.phase(1)
.doc(Doc {
    operation_id: "add_member",
    summary: "Adds a person, a team or a service principal to the workspace.",
    request: Some(schema::<NewMember>),
    answers: &[Answer::json(201, "The member.", schema::<Member>)],
});

/// `DELETE /api/v1/w/{ws}/members/{principal}`.
pub static MEMBER_REMOVE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/members/{principal}",
    WS_ADMIN,
    Audit::Action("workspace.member_remove"),
)
.phase(1)
.doc(Doc {
    operation_id: "remove_member",
    summary: "Ends a membership: the row and the member's preferences go; the audit record is the history.",
    request: None,
    answers: &[Answer::empty(204, "Removed.")],
});

/// `GET /api/v1/w/{ws}/principals?q=&kind=&scope=` ([`crate::picker`]).
pub static PRINCIPALS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/principals",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.query(&[
    QueryParam::required(
        "q",
        "A prefix of the name or the address, at least one character.",
    ),
    QueryParam::one_of("kind", "Only principals of this kind.", MEMBER_KINDS),
    QueryParam::one_of(
        "scope",
        "`workspace` (the default): the workspace's members; `organization`: the whole organization, \
         for an admin of the workspace only.",
        &["workspace", "organization"],
    ),
])
.doc(Doc {
    operation_id: "find_principals",
    summary: "The Share picker: active members matching `q` (required, a prefix), at most 20; \
              `scope=organization` searches the whole organization for an admin of the workspace \
              (`403 KRISHIV_ADMIN_ONLY` for any other member).",
    request: None,
    answers: &[Answer::json(
        200,
        "The matches.",
        schema::<PrincipalChoices>,
    )],
});

/// `POST /api/v1/w/{ws}/computes/{compute}/tokens`.
///
/// The route table asks `USE` on the workspace and the handler asks `RUN` on the compute (section 3a rule 4), as the
/// statement routes do: the route's check knows workspace roles only, so it would refuse a member whose `RUN` is a
/// grant on this one compute, and answer `403` where a hidden compute is `404`. A refusal of `RUN` is the decision's
/// own record, `compute.run`, as a statement's is.
pub static COMPUTE_TOKEN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}/tokens",
    WS_USE,
    Audit::Action("token.compute"),
)
.phase(1)
.records_own_denials()
.doc(Doc {
    operation_id: "create_compute_token",
    summary: "A compute token for the caller; checks `RUN` on the compute.",
    request: None,
    answers: &[Answer::json(201, "The token.", schema::<ComputeToken>)],
});

/// `POST /api/v1/w/{ws}/computes/{compute}/statement-tokens`.
///
/// The route table asks only `USE` on the workspace: the two cases need different rights, so the handler decides in
/// rule 4a's order. An empty body needs `RUN` on the compute; a body with `statement` and `space` needs `USE` on the
/// space in place of `RUN`, and its three refusals (no `USE`, a space of another compute, another person's handle)
/// answer one `404`. A `RUN` check here would refuse the second case before the handler, and before its one answer.
/// A refusal of `RUN` is the decision's own record, `compute.run`, so the route writes none of its own.
pub static STATEMENT_TOKEN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}/statement-tokens",
    WS_USE,
    Audit::Action("token.statement"),
)
.phase(1)
.records_own_denials()
.optional_body()
.doc(Doc {
    operation_id: "create_statement_token",
    summary: "The page's statement token (`RUN` on the compute). A handle-bound one (`statement` and `space`) is not served yet: `400`.",
    request: Some(schema::<StatementTokenRequest>),
    answers: &[Answer::json(201, "The token.", schema::<StatementToken>)],
});

/// `POST /api/v1/w/{ws}/tickets`.
pub static TICKET: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/tickets",
    WS_USE,
    Audit::Action("ticket.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "create_ticket",
    summary: "A ticket for one data-plane call on one path; takes the cookie or a token.",
    request: Some(schema::<TicketRequest>),
    answers: &[Answer::json(201, "The ticket.", schema::<Ticket>)],
});

/// The workspace's identity entries.
pub(crate) fn entries() -> [&'static RouteEntry; 7] {
    [
        &MEMBERS,
        &MEMBER_ADD,
        &MEMBER_REMOVE,
        &PRINCIPALS,
        &COMPUTE_TOKEN,
        &STATEMENT_TOKEN,
        &TICKET,
    ]
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::Credential;

    use super::{STATEMENT_TOKEN, StatementTokenRequest};

    /// A member with `USE` on a space and no `RUN` on its compute must reach the handler (rule 4a).
    #[test]
    fn the_statement_token_route_does_not_ask_run_on_the_compute() {
        assert_eq!(
            STATEMENT_TOKEN.credential,
            Credential::Needs {
                verb: "use",
                resource_kind: "workspace"
            }
        );
    }

    fn parse(text: &str) -> Result<StatementTokenRequest, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    #[test]
    fn statement_and_space_go_together() {
        assert_eq!(
            parse("{}"),
            Ok(StatementTokenRequest {
                statement: None,
                space: None
            })
        );
        assert_eq!(
            parse(r#"{"statement":"stmt_1","space":"spc_1"}"#),
            Ok(StatementTokenRequest {
                statement: Some("stmt_1".to_owned()),
                space: Some("spc_1".to_owned())
            })
        );
        for half in [r#"{"statement":"stmt_1"}"#, r#"{"space":"spc_1"}"#] {
            assert!(
                parse(half).is_err_and(|e| e.contains("go together")),
                "{half}"
            );
        }
        assert!(parse(r#"{"handle":"stmt_1"}"#).is_err());
    }

    #[test]
    fn an_explicit_null_is_refused_as_the_schema_refuses_it() {
        for nulls in [
            r#"{"statement":null,"space":null}"#,
            r#"{"statement":null}"#,
            r#"{"space":null}"#,
            r#"{"statement":"stmt_1","space":null}"#,
        ] {
            assert!(parse(nulls).is_err_and(|e| e.contains("null")), "{nulls}");
        }
    }

    #[test]
    fn the_schema_is_one_of_the_two_closed_forms() {
        let schema =
            serde_json::to_value(<StatementTokenRequest as utoipa::PartialSchema>::schema())
                .unwrap_or_default();
        let forms = schema["oneOf"].as_array().cloned().unwrap_or_default();
        assert_eq!(forms.len(), 2, "{schema}");
        assert!(
            forms.iter().all(|f| f["additionalProperties"] == false),
            "{schema}"
        );
        assert_eq!(forms[0].get("properties"), None, "{schema}");
        assert_eq!(
            forms[1]["required"],
            serde_json::json!(["statement", "space"])
        );
    }
}

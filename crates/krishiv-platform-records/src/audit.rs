// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit search (OP-1 3b: the audit spec's rows "Search audit", "Organization audit" and "One
//! record"): `GET /api/v1/w/{ws}/audit`, `GET /api/v1/org/audit`, `GET /api/v1/org/system/audit`, and one record of each
//! by its id.
//!
//! **Who sees what.** An admin of the workspace or of the organization sees every record of the workspace's trail; any
//! other member their own: for a person, the records where they are the principal, which includes what their agents did
//! for them; for a service principal or an agent, the records where it is the principal or the actor. A member's own
//! refusals that were answered as a missing object ([`HIDDEN_REASON`]) are left out, and by id they answer like a
//! record that is not there: they would tell the member that the object exists. The
//! organization's trail is for its admins only. A search stays in one trail: a workspace's records are behind that
//! workspace's row security, so `/org/audit` holds the organization's own records and no workspace's.
//!
//! **The installation's trail** (`/org/system/audit`) holds what belongs to no organization: failed sign-ins before there
//! was one, and the events of the install's signing key. A self-hosted install has one organization, so its admins are the
//! people who run the install and read it. Its two routes are in a list of their own ([`install_audit_entries`]), which
//! only the self-hosted server mounts. Its rows are readable by the cross-organization role alone, so they are read on
//! that role's pool, before the caller's own transaction opens.
//!
//! **A read of what others did leaves a record itself** (`audit.search`), in the trail that was read (a read of the
//! installation's trail leaves it in the organization's, with the object `installation`), before the answer: one for
//! each request, so one for each page. The scope of the request decides and not what it found: an admin's search
//! without `principal` set to themselves leaves one even when it finds nothing. One's own records are read without one.
//! A read that fails answered nothing and leaves none, but a refused one leaves its `denied` record as on every route.
//! When that record cannot be written the read answers nothing: `unavailable` (503) when the database cannot be
//! reached, an internal error (500) when the row is refused.
//!
//! **The order** is the time, then the id, newest first: the tables' primary key, read backward. The page token holds
//! both, and the start of the range, so that a search with no `from` keeps the range of its first page.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::page::{TOKEN_LIFETIME, decode, encode, filters_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    RouteEntry, TextParam, store_error, time_text,
};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::records::denials::HIDDEN_REASON;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    AUDIT_ACTIONS, ApiError, AuditRecordId, ComputeId, ErrorCode, McpClientId, OrgId, Page,
    PageSize, PageToken, PersonId, PlatformId, ServicePrincipalId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::queries::{Sql, bad_field, micros, micros_of, signed_in, sql_error, workspace_of};

/// The action of a read of what others did.
const SEARCH: Audit = Audit::AuditedRead("audit.search");

/// What a workspace's trail asks for: every member and the organization's admins have it. Which records they see is this
/// module's rule.
const TRAIL_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "audit",
};

/// What the organization's trail asks for: its admins have it.
const ORG_MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};

const HOUR_US: i64 = 3_600_000_000;

/// The range of a search with no `from`: the 24 hours before its end.
const DEFAULT_RANGE_US: i64 = 24 * HOUR_US;

/// The longest range, so that a search never opens a year of daily partitions.
const MAX_RANGE_US: i64 = 31 * 24 * HOUR_US;

/// The longest text a filter on an object takes, in bytes.
const OBJECT_MAX: usize = 256;

/// The outcomes a record may have.
const OUTCOMES: &[&str] = &["allowed", "denied", "failed"];

/// The filters of an organization's records, as the documents write them.
const FILTERS: &[TextParam] = &filters(
    "A person's (`usr_`) or service principal's (`sp_`) id: what it did, or an agent did for it. A caller who is no \
     admin may name only themselves.",
);

/// The filters of the installation's records, which only admins read.
const INSTALL_FILTERS: &[TextParam] = &filters(
    "A person's (`usr_`) or service principal's (`sp_`) id: what it did, or an agent did for it.",
);

/// The filters, with what `principal` says for the list.
const fn filters(principal: &'static str) -> [TextParam; 8] {
    [
        TextParam {
            name: "principal",
            description: principal,
            values: &[],
            format: None,
        },
        TextParam {
            name: "actor",
            description: "The id (`sp_`) of the agent or service that acted for someone else.",
            values: &[],
            format: None,
        },
        TextParam {
            name: "action",
            description: "An action of `GET /api/v1/audit/actions`, or the start of one that ends in `.`, such as \
                      `compute.`.",
            values: &[],
            format: None,
        },
        TextParam {
            name: "object_kind",
            description: "The kind of the object acted on, such as `workspace`.",
            values: &[],
            format: None,
        },
        TextParam {
            name: "object_id",
            description: "The id of the object acted on.",
            values: &[],
            format: None,
        },
        TextParam {
            name: "outcome",
            description: "How it ended: `allowed`, `denied` or `failed`.",
            values: OUTCOMES,
            format: None,
        },
        TextParam {
            name: "from",
            description: "Records of this time or later; absent, 24 hours before `to`. At most 31 days before `to`.",
            values: &[],
            format: Some("date-time"),
        },
        TextParam {
            name: "to",
            description: "Records before this time; absent, up to now.",
            values: &[],
            format: Some("date-time"),
        },
    ]
}

/// The list's order, as the documents write it.
const ORDER: &[&str] = &["at, newest first", "id"];

/// `GET /api/v1/w/{ws}/audit`.
pub static SEARCH_AUDIT: RouteEntry =
    RouteEntry::new(Method::Get, "/api/v1/w/{ws}/audit", TRAIL_USE, SEARCH)
        .phase(2)
        .lists(ORDER)
        .text_query(FILTERS)
        .doc(Doc {
            operation_id: "search_audit",
            summary: "A workspace's audit records, newest first: every record for an admin, else the caller's own. A \
                      read of other people's records leaves an audit record itself, one for each page.",
            request: None,
            answers: &[Answer::json(
                200,
                "One page of records.",
                page_of::<AuditEntry>,
            )],
        });

/// `GET /api/v1/w/{ws}/audit/{record}`.
pub static GET_AUDIT_RECORD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/audit/{record}",
    TRAIL_USE,
    SEARCH,
)
.phase(2)
.doc(Doc {
    operation_id: "get_audit_record",
    summary: "One audit record of a workspace. A read of another person's record leaves an audit record itself.",
    request: None,
    answers: &[Answer::json(200, "The record.", schema::<AuditEntry>)],
});

/// `GET /api/v1/org/audit`.
pub static SEARCH_ORG_AUDIT: RouteEntry =
    RouteEntry::new(Method::Get, "/api/v1/org/audit", ORG_MANAGE, SEARCH)
        .phase(2)
        .lists(ORDER)
        .text_query(FILTERS)
        .doc(Doc {
            operation_id: "search_org_audit",
            summary: "The organization's own audit records, newest first, for its admins; a workspace's records are in \
                      that workspace's list. A read of other people's records leaves an audit record itself, one for \
                      each page.",
            request: None,
            answers: &[Answer::json(
                200,
                "One page of records.",
                page_of::<AuditEntry>,
            )],
        });

/// `GET /api/v1/org/audit/{record}`.
pub static GET_ORG_AUDIT_RECORD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/audit/{record}",
    ORG_MANAGE,
    SEARCH,
)
.phase(2)
.doc(Doc {
    operation_id: "get_org_audit_record",
    summary: "One of the organization's own audit records, for its admins. A read of another person's record leaves an \
              audit record itself.",
    request: None,
    answers: &[Answer::json(200, "The record.", schema::<AuditEntry>)],
});

/// `GET /api/v1/org/system/audit`.
pub static SEARCH_INSTALL_AUDIT: RouteEntry =
    RouteEntry::new(Method::Get, "/api/v1/org/system/audit", ORG_MANAGE, SEARCH)
        .phase(2)
        .lists(ORDER)
        .text_query(INSTALL_FILTERS)
        .doc(Doc {
            operation_id: "search_install_audit",
            summary: "The installation's own audit records, newest first, for the admins of the organization \
                      that runs it: failed sign-ins before there was an organization, and the events of the installation's signing key. A \
                      read leaves an audit record in the organization's list, one for each page. Self-hosted only.",
            request: None,
            answers: &[Answer::json(
                200,
                "One page of records.",
                page_of::<AuditEntry>,
            )],
        });

/// `GET /api/v1/org/system/audit/{record}`.
pub static GET_INSTALL_AUDIT_RECORD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/system/audit/{record}",
    ORG_MANAGE,
    SEARCH,
)
.phase(2)
.doc(Doc {
    operation_id: "get_install_audit_record",
    summary: "One of the installation's own audit records, for the admins of the organization that \
              runs it. A read leaves an audit record in the organization's list. Self-hosted only.",
    request: None,
    answers: &[Answer::json(200, "The record.", schema::<AuditEntry>)],
});

/// The module's entries, for the public table.
#[must_use]
pub fn audit_entries() -> Vec<&'static RouteEntry> {
    vec![
        &SEARCH_AUDIT,
        &GET_AUDIT_RECORD,
        &SEARCH_ORG_AUDIT,
        &GET_ORG_AUDIT_RECORD,
        &GET_ORG_AUDIT_DIGESTS,
    ]
}

/// `GET /api/v1/org/audit/digests/{day}`.
pub static GET_ORG_AUDIT_DIGESTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/audit/digests/{day}",
    ORG_MANAGE,
    Audit::ReadNotRecorded,
)
.phase(3)
.doc(Doc {
    operation_id: "get_org_audit_digests",
    summary: "The digests of one UTC day's audit records (`YYYY-MM-DD`), for the organization's admins. The cloud \
              edition takes them the next day.",
    request: None,
    answers: &[Answer::json(
        200,
        "The day's digests.",
        schema::<AuditDigestDay>,
    )],
});

/// The digests of one day.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AuditDigestDay {
    /// The UTC day.
    pub day: String,
    /// The organization's digest: over its own records, the workspaces' digests and the day before.
    pub organization: AuditDigest,
    /// The organization's digest of the day before, in hexadecimal; null for the first.
    pub previous_sha256: Option<String>,
    /// Each workspace's digest, in workspace id order.
    pub workspaces: Vec<WorkspaceAuditDigest>,
}

/// One digest.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AuditDigest {
    /// The records it covers.
    pub row_count: i64,
    /// Their SHA-256, in hexadecimal.
    pub sha256: String,
}

/// A workspace's digest.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct WorkspaceAuditDigest {
    /// The workspace.
    pub workspace_id: String,
    /// The records it covers.
    pub row_count: i64,
    /// Their SHA-256, in hexadecimal.
    pub sha256: String,
}

/// The entries of the installation's trail, for the self-hosted server's table only.
#[must_use]
pub fn install_audit_entries() -> Vec<&'static RouteEntry> {
    vec![&SEARCH_INSTALL_AUDIT, &GET_INSTALL_AUDIT_RECORD]
}

/// Who acted, or for whom.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AuditParty {
    /// Its id (`usr_`, `sp_`, or `mcpc_` for a connected program).
    pub id: String,
    /// Its name when the record was written, else its name now; null when it has none.
    pub name: Option<String>,
    /// `person`, `service` or `agent`.
    pub kind: Option<String>,
}

/// What was acted on.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AuditObject {
    /// Its kind, such as `workspace`.
    pub kind: String,
    /// Its id, when it has one.
    pub id: Option<String>,
    /// Its name at the time, when the record holds it; else, for an admin, the compute's name now, even if deleted.
    pub name: Option<String>,
}

/// One field that changed.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AuditChange {
    /// The field.
    pub field: String,
    /// Its value before; `<changed>` for a secret, null when it had none.
    pub from: Option<String>,
    /// Its value after; `<changed>` for a secret, null when it has none.
    pub to: Option<String>,
}

/// One audit record.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct AuditEntry {
    /// The record's id (`aud_`).
    pub id: String,
    /// When it was written (RFC 3339).
    pub at: String,
    /// `platform` or `engine`.
    pub source: String,
    /// Whose action it is; null for a failed sign-in and for what the platform did by itself.
    pub principal: Option<AuditParty>,
    /// The agent or service that acted for the principal.
    pub actor: Option<AuditParty>,
    /// The action, one of `GET /api/v1/audit/actions`.
    pub action: String,
    /// What was acted on.
    pub object: Option<AuditObject>,
    /// `allowed`, `denied` or `failed`.
    pub outcome: String,
    /// Why it was denied or failed, as an error class or code.
    pub reason_class: Option<String>,
    /// The privilege that was checked.
    pub privilege: Option<String>,
    /// The id of the principal the actor acted for.
    pub on_behalf_of: Option<String>,
    /// The token's id, never its value.
    pub token_id: Option<String>,
    /// `console`, `cli`, `api`, `mcp` or `engine`.
    pub client: Option<String>,
    /// The client's address, for an admin and for the record's principal; else null.
    pub client_ip: Option<String>,
    /// The client's user agent, as `client_ip`.
    pub user_agent: Option<String>,
    /// The fields that changed.
    pub changes: Vec<AuditChange>,
    /// How a refusal was decided, for an admin; else null.
    pub chain: Option<Value>,
    /// Other facts, by name.
    pub details: Value,
    /// The compute, when the action is one of a compute or ran on one.
    pub compute_id: Option<String>,
    /// That compute's name now, a deleted one's too; null when there is none or the reader is not an admin.
    pub compute_name: Option<String>,
    /// The query.
    pub query_id: Option<String>,
    /// The request's support id.
    pub support_id: Option<String>,
    /// How many equal refusals this record stands for, when it stands for more than one.
    pub repeat_count: Option<i64>,
}

/// The search's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    principal: Option<String>,
    actor: Option<String>,
    action: Option<String>,
    object_kind: Option<String>,
    object_id: Option<String>,
    outcome: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

/// The actions a search reads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ActionFilter {
    Exact(String),
    /// A prefix that ends in `.`.
    Under(String),
}

/// The filters, checked.
#[derive(Debug, Default)]
struct Filters {
    principal: Option<String>,
    actor: Option<String>,
    action: Option<ActionFilter>,
    object_kind: Option<String>,
    object_id: Option<String>,
    outcome: Option<String>,
    from: i64,
    /// `None`: up to now. The page token's position bounds every later page.
    to: Option<i64>,
}

/// Where a page resumes: after this record, in the range that starts at `from`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct After {
    at: i64,
    id: Uuid,
    from: i64,
}

impl After {
    fn token_key(self) -> Vec<Value> {
        vec![json!(self.at), json!(self.id), json!(self.from)]
    }

    fn of_token(key: &[Value]) -> Option<Self> {
        let [at, id, from] = key else { return None };
        Some(Self {
            at: at.as_i64()?,
            id: Uuid::try_parse(id.as_str()?).ok()?,
            from: from.as_i64()?,
        })
    }
}

fn action_filter(text: &str) -> Result<ActionFilter, ApiError> {
    if AUDIT_ACTIONS.iter().any(|a| a.action == text) {
        return Ok(ActionFilter::Exact(text.to_owned()));
    }
    if text.ends_with('.') && AUDIT_ACTIONS.iter().any(|a| a.action.starts_with(text)) {
        return Ok(ActionFilter::Under(text.to_owned()));
    }
    Err(bad_field(
        "action",
        "is no action of `GET /api/v1/audit/actions`, nor the start of one that ends in `.`",
    ))
}

fn object_filter(field: &str, text: &str) -> Result<String, ApiError> {
    if text.is_empty() || text.len() > OBJECT_MAX || text.contains(char::is_control) {
        return Err(bad_field(
            field,
            "is a text of 1 to 256 bytes with no control character",
        ));
    }
    Ok(text.to_owned())
}

impl Filters {
    /// The filters of `query` at `now` (microseconds), on the page after `after`.
    fn of(query: &SearchQuery, now: i64, after: Option<&After>) -> Result<Self, ApiError> {
        let principal = match query.principal.as_deref() {
            Some(p)
                if p.parse::<PersonId>().is_err() && p.parse::<ServicePrincipalId>().is_err() =>
            {
                return Err(bad_field(
                    "principal",
                    "is not a person's (`usr_`) or service principal's (`sp_`) id",
                ));
            }
            other => other.map(str::to_owned),
        };
        let actor = match query.actor.as_deref() {
            Some(a) if a.parse::<ServicePrincipalId>().is_err() => {
                return Err(bad_field(
                    "actor",
                    "is not an agent's or a service's (`sp_`) id",
                ));
            }
            other => other.map(str::to_owned),
        };
        let outcome = match query.outcome.as_deref() {
            Some(o) if !OUTCOMES.contains(&o) => {
                return Err(bad_field("outcome", "is one of allowed, denied, failed"));
            }
            other => other.map(str::to_owned),
        };
        let object = |field: &str, text: &Option<String>| {
            text.as_deref().map(|t| object_filter(field, t)).transpose()
        };
        let time = |field: &str, text: &Option<String>| {
            text.as_deref().map(|t| micros_of(field, t)).transpose()
        };
        let to = time("to", &query.to)?;
        let end = to.unwrap_or(now);
        let from = match (time("from", &query.from)?, after) {
            (Some(from), _) => from,
            (None, Some(after)) => after.from,
            (None, None) => end.saturating_sub(DEFAULT_RANGE_US),
        };
        // With no `to` the end moves on while the pages are read, for as long as a token lives.
        let longest = match (to, after) {
            (None, Some(_)) => {
                MAX_RANGE_US.saturating_add(TOKEN_LIFETIME.as_secs().saturating_mul(1_000_000))
            }
            _ => MAX_RANGE_US,
        };
        if from >= end {
            return Err(bad_field("from", "is not before the end of the range"));
        }
        if end.saturating_sub(from) > longest {
            return Err(bad_field(
                "from",
                "is more than 31 days before the end of the range",
            ));
        }
        Ok(Self {
            principal,
            actor,
            action: query.action.as_deref().map(action_filter).transpose()?,
            object_kind: object("object_kind", &query.object_kind)?,
            object_id: object("object_id", &query.object_id)?,
            outcome,
            from,
            to,
        })
    }

    /// The filters as a record's details hold them: what was asked, and never what was found.
    fn details(&self) -> Result<Vec<(&'static str, String)>, ApiError> {
        let mut details = vec![("from", time_text(self.from)?)];
        if let Some(to) = self.to {
            details.push(("to", time_text(to)?));
        }
        let action = self.action.as_ref().map(|a| match a {
            ActionFilter::Exact(text) | ActionFilter::Under(text) => text,
        });
        for (name, value) in [
            ("principal", self.principal.as_ref()),
            ("actor", self.actor.as_ref()),
            ("action", action),
            ("object_kind", self.object_kind.as_ref()),
            ("object_id", self.object_id.as_ref()),
            ("outcome", self.outcome.as_ref()),
        ] {
            if let Some(value) = value {
                details.push((name, value.clone()));
            }
        }
        Ok(details)
    }
}

/// Which trail a request reads.
#[derive(Debug, Clone, Copy)]
enum Trail {
    Workspace(Uuid),
    Organization,
    Installation,
}

impl Trail {
    const fn sql_table(self) -> &'static str {
        match self {
            Self::Workspace(_) => "audit_records",
            Self::Organization => "org_audit_records",
            Self::Installation => "install_audit_records",
        }
    }

    /// Where the record of a read of this trail goes.
    const fn record_table(self) -> RecordTable {
        match self {
            Self::Workspace(_) => RecordTable::Workspace,
            Self::Organization | Self::Installation => RecordTable::Organization,
        }
    }
}

/// Whose records a caller sees.
struct Seen {
    /// Every record of the trail.
    all: bool,
    /// The caller, as a person and as a service principal: an id names one principal, so only one can match.
    person: String,
    service: String,
}

impl Seen {
    /// Whether `id` is the caller.
    fn is_caller(&self, id: &str) -> bool {
        id == self.person || id == self.service
    }

    /// Whether `entry` is one of the caller's own.
    fn owns(&self, entry: &AuditEntry) -> bool {
        entry
            .principal
            .as_ref()
            .is_some_and(|p| self.is_caller(&p.id))
            || entry.actor.as_ref().is_some_and(|a| a.id == self.service)
    }

    /// `entry` without the fields this caller may not read.
    fn shown(&self, mut entry: AuditEntry) -> AuditEntry {
        if !self.all {
            entry.chain = None;
            if !entry
                .principal
                .as_ref()
                .is_some_and(|p| self.is_caller(&p.id))
            {
                entry.client_ip = None;
                entry.user_agent = None;
            }
        }
        entry
    }
}

/// The columns [`entry_of`] reads, by name.
fn columns() -> String {
    format!(
        "{} AS at_us, id, source, principal_id, principal_name, principal_kind, actor_id, actor_name, actor_kind, \
         action, object_kind, object_id, object_name, outcome, reason_class, privilege, on_behalf_of, token_id, \
         client, host(client_ip) AS client_ip, user_agent, changes, chain, details, compute_id, query_id, support_id, \
         repeat_count",
        micros("at")
    )
}

/// One page: at most `limit` records after `after`.
fn page_sql(
    trail: Trail,
    seen: &Seen,
    filters: &Filters,
    after: Option<&After>,
    limit: usize,
) -> Sql {
    let mut sql = Sql::default();
    let mut conditions = vec![format!("at >= {}", sql.time(filters.from))];
    if !seen.all {
        let principal = sql.list(vec![seen.person.clone(), seen.service.clone()]);
        let actor = sql.text(Some(seen.service.clone()));
        conditions.push(format!(
            "(principal_id = ANY({principal}) OR actor_id = {actor})"
        ));
        let hidden = sql.text(Some(HIDDEN_REASON.to_owned()));
        conditions.push(format!("reason_class IS DISTINCT FROM {hidden}"));
    }
    for (column, value) in [
        ("principal_id", &filters.principal),
        ("actor_id", &filters.actor),
        ("object_kind", &filters.object_kind),
        ("object_id", &filters.object_id),
        ("outcome", &filters.outcome),
    ] {
        if let Some(value) = value {
            conditions.push(format!("{column} = {}", sql.text(Some(value.clone()))));
        }
    }
    match &filters.action {
        Some(ActionFilter::Exact(action)) => {
            conditions.push(format!("action = {}", sql.text(Some(action.clone()))));
        }
        Some(ActionFilter::Under(prefix)) => {
            conditions.push(format!(
                "starts_with(action, {})",
                sql.text(Some(prefix.clone()))
            ));
        }
        None => {}
    }
    if let Some(to) = filters.to {
        conditions.push(format!("at < {}", sql.time(to)));
    }
    if let Some(after) = after {
        let at = sql.time(after.at);
        let id = sql.text(Some(after.id.to_string()));
        conditions.push(format!("(at, id) < ({at}, {id}::uuid)"));
    }
    let limit = sql.int(Some(i64::try_from(limit).unwrap_or(i64::MAX)));
    sql.text = format!(
        "SELECT {} FROM {} WHERE {} ORDER BY at DESC, id DESC LIMIT {limit}",
        columns(),
        trail.sql_table(),
        conditions.join(" AND "),
    );
    sql
}

/// The record `id`, read in the one partition of its day.
fn one_sql(trail: Trail, id: AuditRecordId) -> Sql {
    let mut sql = Sql::default();
    let day = sql.text(Some(id.day.to_string()));
    let key = sql.text(Some(id.id.to_string()));
    sql.text = format!(
        "SELECT {} FROM {} WHERE at >= ({day}::timestamp AT TIME ZONE 'UTC') \
         AND at < (({day}::timestamp + interval '1 day') AT TIME ZONE 'UTC') AND id = {key}::uuid",
        columns(),
        trail.sql_table(),
    );
    sql
}

/// A record as it is read, with what the next page needs.
struct Read {
    at: i64,
    id: Uuid,
    entry: AuditEntry,
}

fn bad_row() -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause("a stored audit record has a time or a change that cannot be read")
}

/// The stored changes: an array of `{field, before, after}`.
fn changes_of(stored: Option<Value>) -> Result<Vec<AuditChange>, ApiError> {
    #[derive(Deserialize)]
    struct Stored {
        field: String,
        before: Option<String>,
        after: Option<String>,
    }
    let Some(stored) = stored else {
        return Ok(Vec::new());
    };
    let stored: Vec<Stored> = serde_json::from_value(stored).map_err(|_| bad_row())?;
    Ok(stored
        .into_iter()
        .map(|c| AuditChange {
            field: c.field,
            from: c.before,
            to: c.after,
        })
        .collect())
}

fn read_row(row: &PgRow) -> Result<Read, ApiError> {
    let text = |column: &str| row.try_get::<Option<String>, _>(column).map_err(sql_error);
    let must = |column: &str| row.try_get::<String, _>(column).map_err(sql_error);
    let json = |column: &str| row.try_get::<Option<Value>, _>(column).map_err(sql_error);
    let party = |id: &str, name: &str, kind: &str| -> Result<Option<AuditParty>, ApiError> {
        Ok(match text(id)? {
            Some(id) => Some(AuditParty {
                id,
                name: text(name)?,
                kind: text(kind)?,
            }),
            None => None,
        })
    };
    let at: i64 = row.try_get("at_us").map_err(sql_error)?;
    let id: Uuid = row.try_get("id").map_err(sql_error)?;
    let day = jiff::Timestamp::from_microsecond(at)
        .map_err(|_| bad_row())?
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    let entry = AuditEntry {
        id: AuditRecordId { day, id }.to_string(),
        at: time_text(at)?,
        source: must("source")?,
        principal: party("principal_id", "principal_name", "principal_kind")?,
        actor: party("actor_id", "actor_name", "actor_kind")?,
        action: must("action")?,
        object: match text("object_kind")? {
            Some(kind) => Some(AuditObject {
                kind,
                id: text("object_id")?,
                name: text("object_name")?,
            }),
            None => None,
        },
        outcome: must("outcome")?,
        reason_class: text("reason_class")?,
        privilege: text("privilege")?,
        on_behalf_of: text("on_behalf_of")?,
        token_id: text("token_id")?,
        client: text("client")?,
        client_ip: text("client_ip")?,
        user_agent: text("user_agent")?,
        changes: changes_of(json("changes")?)?,
        chain: json("chain")?,
        details: json("details")?.unwrap_or_else(|| json!({})),
        compute_id: text("compute_id")?,
        compute_name: None,
        query_id: text("query_id")?,
        support_id: text("support_id")?,
        repeat_count: row.try_get("repeat_count").map_err(sql_error)?,
    };
    Ok(Read { at, id, entry })
}

/// The principal's id in the `principals` table.
fn principal_uuid(id: &str) -> Option<Uuid> {
    id.parse::<PersonId>()
        .map(|p| p.as_uuid())
        .or_else(|_| id.parse::<ServicePrincipalId>().map(|s| s.as_uuid()))
        .ok()
}

/// A connected program's id in the `oauth_clients` table.
fn program_uuid(id: &str) -> Option<Uuid> {
    id.parse::<McpClientId>().map(|c| c.as_uuid()).ok()
}

/// A compute's id in the `computes` table; the engine's records name it by the bare UUID.
fn compute_uuid(id: &str) -> Option<Uuid> {
    id.parse::<ComputeId>()
        .map(|c| c.as_uuid())
        .ok()
        .or_else(|| Uuid::try_parse(id).ok())
}

/// The names `sql` (the ids as `$1`) gives the rows of `ids`; no question to the database for none.
async fn names_of(
    tx: &mut TenantTx,
    sql: &'static str,
    ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, String>, ApiError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(sqlx::query_as::<_, (Uuid, String)>(sql)
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?
        .into_iter()
        .collect())
}

/// Gives each party of `records` with no stored name the name it has now, and with `computes` (the reader is an
/// admin) each compute its name. A deleted compute keeps its row, so it keeps its name here.
///
/// Another reader gets a compute's id only: a record of a refused action can name a compute that they may not see.
async fn name_records(
    tx: &mut TenantTx,
    records: &mut [Read],
    computes: bool,
) -> Result<(), ApiError> {
    let unnamed = |of: fn(&str) -> Option<Uuid>| -> Vec<Uuid> {
        records
            .iter()
            .flat_map(|r| [r.entry.principal.as_ref(), r.entry.actor.as_ref()])
            .flatten()
            .filter(|p| p.name.is_none())
            .filter_map(|p| of(&p.id))
            .collect()
    };
    let (principals, programs) = (unnamed(principal_uuid), unnamed(program_uuid));
    let computes = records
        .iter()
        .filter(|_| computes)
        .flat_map(|r| {
            let object = r
                .entry
                .object
                .as_ref()
                .filter(|o| o.kind == ComputeId::KIND.name);
            [
                r.entry.compute_id.as_deref(),
                object.and_then(|o| o.id.as_deref()),
            ]
        })
        .flatten()
        .filter_map(compute_uuid)
        .collect();
    let principals = names_of(
        tx,
        "SELECT id, name FROM principals WHERE id = ANY($1)",
        principals,
    )
    .await?;
    let programs = names_of(
        tx,
        "SELECT id, name FROM oauth_clients WHERE id = ANY($1)",
        programs,
    )
    .await?;
    let computes = names_of(
        tx,
        "SELECT id, name FROM computes WHERE id = ANY($1)",
        computes,
    )
    .await?;
    let compute_name = |id: &str| compute_uuid(id).and_then(|id| computes.get(&id).cloned());
    for AuditEntry {
        principal,
        actor,
        object,
        compute_id,
        compute_name: name,
        ..
    } in records.iter_mut().map(|r| &mut r.entry)
    {
        for party in [principal, actor].into_iter().flatten() {
            if party.name.is_none() {
                party.name = principal_uuid(&party.id)
                    .and_then(|id| principals.get(&id))
                    .or_else(|| program_uuid(&party.id).and_then(|id| programs.get(&id)))
                    .cloned();
            }
        }
        *name = compute_id.as_deref().and_then(compute_name);
        if let Some(object) = object
            && object.kind == ComputeId::KIND.name
            && object.name.is_none()
        {
            object.name = object.id.as_deref().and_then(compute_name);
        }
    }
    Ok(())
}

/// The audit search: the store, and the question whether a caller administers a workspace.
#[derive(Clone)]
pub struct AuditTrail {
    store: Store,
    admin: Arc<dyn HoldsCheck>,
}

impl std::fmt::Debug for AuditTrail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditTrail").finish_non_exhaustive()
    }
}

impl AuditTrail {
    /// Over `store`; `admin` is asked whether the caller holds `manage` on the workspace (not recorded).
    #[must_use]
    pub fn new(store: Store, admin: Arc<dyn HoldsCheck>) -> Self {
        Self { store, admin }
    }

    async fn seen(&self, caller: &Caller, trail: Trail) -> Result<Seen, ApiError> {
        let all = match trail {
            // The route's own decision let in admins only.
            Trail::Organization | Trail::Installation => true,
            Trail::Workspace(ws) => {
                let params = [("ws".to_owned(), WorkspaceId::from_uuid(ws).to_string())];
                self.admin
                    .holds(caller, "manage", "workspace", &params)
                    .await?
            }
        };
        Ok(Seen {
            all,
            person: PersonId::from_uuid(caller.principal_id).to_string(),
            service: ServicePrincipalId::from_uuid(caller.principal_id).to_string(),
        })
    }

    /// The records `sql` finds in `trail`, and the caller's transaction on it, for the rest of the request.
    async fn read(
        &self,
        caller: &Caller,
        trail: Trail,
        sql: &Sql,
    ) -> Result<(TenantTx, Vec<Read>), ApiError> {
        let (tx, rows) = match trail {
            Trail::Workspace(ws) => {
                let mut tx = self
                    .store
                    .workspace(caller.org_id, ws)
                    .await
                    .map_err(store_error)?;
                let rows = sql.fetch(&mut tx).await;
                (tx, rows)
            }
            Trail::Organization => {
                let mut tx = self.organization(caller).await?;
                let rows = sql.fetch(&mut tx).await;
                (tx, rows)
            }
            Trail::Installation => {
                // Finished before the caller's transaction opens, so that no request waits for one pool while it
                // holds a connection of the other.
                let mut install = self.store.cross_organization().await.map_err(store_error)?;
                let runs_it: Option<String> =
                    sqlx::query_scalar("SELECT value FROM install_settings WHERE key = 'org_id'")
                        .fetch_optional(&mut *install)
                        .await
                        .map_err(sql_error)?;
                if runs_it.and_then(|id| Uuid::parse_str(&id).ok()) != Some(caller.org_id) {
                    return Err(ApiError::new(
                        ErrorCode::PermissionDenied,
                        "The installation's audit records are for the admins of the organization that runs it.",
                    ));
                }
                let rows = sql.fetch(&mut install).await;
                drop(install);
                (self.organization(caller).await?, rows)
            }
        };
        let records = rows
            .map_err(sql_error)?
            .iter()
            .map(read_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok((tx, records))
    }

    async fn organization(&self, caller: &Caller) -> Result<TenantTx, ApiError> {
        self.store
            .organization(caller.org_id)
            .await
            .map_err(store_error)
    }

    /// One page of the trail.
    async fn search(
        &self,
        caller: Caller,
        trail: Trail,
        entry: &'static RouteEntry,
        query: &SearchQuery,
        raw: Option<&str>,
        recorder: &Recorder,
    ) -> Result<Page<AuditEntry>, HttpError> {
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => Some(
                After::of_token(&decode(token, &filter_text, now)?)
                    .ok_or_else(|| bad_field("page_token", "is not valid"))?,
            ),
        };
        let filters = Filters::of(query, now.as_microsecond(), after.as_ref())?;
        let seen = self.seen(&caller, trail).await?;
        let own_only = filters
            .principal
            .as_deref()
            .is_some_and(|p| seen.is_caller(p));
        if !seen.all && filters.principal.is_some() && !own_only {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "You may read your own audit records only.",
            )
            .with_hint("Leave out `principal`, or ask an admin of the workspace.")
            .into());
        }
        let sql = page_sql(trail, &seen, &filters, after.as_ref(), size + 1);
        let (mut tx, mut records) = self.read(&caller, trail, &sql).await?;
        let more = records.len() > size;
        records.truncate(size);
        name_records(&mut tx, &mut records, seen.all).await?;
        // Every read of the installation's records is recorded: they are no one's own.
        if seen.all && (!own_only || matches!(trail, Trail::Installation)) {
            let details = filters.details()?;
            let details: Vec<(&str, &str)> =
                details.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let (kind, id) = match trail {
                Trail::Workspace(ws) => ("workspace", Some(WorkspaceId::from_uuid(ws).to_string())),
                Trail::Organization => (
                    "organization",
                    Some(OrgId::from_uuid(caller.org_id).to_string()),
                ),
                Trail::Installation => ("installation", None),
            };
            let object = (kind, id.as_deref());
            record_read(&mut tx, trail, entry, recorder, object, &details).await?;
        }
        tx.commit().await.map_err(store_error)?;
        let next = records.last().filter(|_| more).map(|last| {
            let after = After {
                at: last.at,
                id: last.id,
                from: filters.from,
            };
            encode(after.token_key(), &filter_text, now)
        });
        let items = records.into_iter().map(|r| seen.shown(r.entry)).collect();
        Ok(match next {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// One record; `404` when it is not there, and when the caller may not see it.
    async fn get(
        &self,
        caller: Caller,
        trail: Trail,
        entry: &'static RouteEntry,
        text: &str,
        recorder: &Recorder,
    ) -> Result<AuditEntry, HttpError> {
        let id: AuditRecordId = text
            .parse()
            .map_err(|_| ApiError::not_found().with_cause(no_such_record(text)))?;
        let seen = self.seen(&caller, trail).await?;
        let (mut tx, mut records) = self.read(&caller, trail, &one_sql(trail, id)).await?;
        name_records(&mut tx, &mut records, seen.all).await?;
        let found = records
            .pop()
            .ok_or_else(|| ApiError::not_found().with_cause(no_such_record(text)))?
            .entry;
        if !seen.all && found.reason_class.as_deref() == Some(HIDDEN_REASON) {
            return Err(ApiError::hidden().into());
        }
        if !seen.owns(&found) || matches!(trail, Trail::Installation) {
            if !seen.all {
                return Err(ApiError::hidden().into());
            }
            record_read(
                &mut tx,
                trail,
                entry,
                recorder,
                ("audit_record", Some(&found.id)),
                &[],
            )
            .await?;
        }
        tx.commit().await.map_err(store_error)?;
        Ok(seen.shown(found))
    }
}

/// A row of `audit_digests`: the holder, the rows it covers, their digest and the day before's.
type DigestRow = (String, i64, Vec<u8>, Option<Vec<u8>>);

impl AuditTrail {
    /// The digests of `day`; none for the open edition, which takes none.
    async fn digests(&self, caller: Caller, day: &str) -> Result<AuditDigestDay, HttpError> {
        let day: jiff::civil::Date = day
            .parse()
            .map_err(|_| bad_field("day", "is not a day, such as `2026-01-31`"))?;
        let mut tx = self
            .store
            .organization(caller.org_id)
            .await
            .map_err(store_error)?;
        let rows: Vec<DigestRow> = sqlx::query_as(
            "SELECT holder, row_count, sha256, previous_sha256 FROM audit_digests \
             WHERE org_id = $1 AND day = $2::date \
               AND EXISTS (SELECT 1 FROM organizations WHERE id = $1 AND plan <> 'open') \
             ORDER BY holder",
        )
        .bind(caller.org_id)
        .bind(day.to_string())
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut organization = None;
        let mut workspaces = Vec::new();
        for (holder, row_count, sha256, previous) in rows {
            let sha256 = hex(&sha256);
            match Uuid::try_parse(&holder) {
                Ok(id) => workspaces.push(WorkspaceAuditDigest {
                    workspace_id: WorkspaceId::from_uuid(id).to_string(),
                    row_count,
                    sha256,
                }),
                Err(_) => {
                    organization = Some((AuditDigest { row_count, sha256 }, previous));
                }
            }
        }
        let (organization, previous) = organization.ok_or_else(ApiError::not_found)?;
        Ok(AuditDigestDay {
            day: day.to_string(),
            organization,
            previous_sha256: previous.as_deref().map(hex),
            workspaces,
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing to a `String` cannot fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Writes the record of a read of what others did, in the trail [`Trail::record_table`] names.
async fn record_read(
    tx: &mut TenantTx,
    trail: Trail,
    entry: &'static RouteEntry,
    recorder: &Recorder,
    (kind, id): (&str, Option<&str>),
    details: &[(&str, &str)],
) -> Result<(), HttpError> {
    recorder
        .record(
            tx,
            entry,
            &Changed {
                table: trail.record_table(),
                object: Object {
                    kind,
                    id,
                    name: None,
                },
                changes: &[],
                details,
                compute_id: None,
            },
        )
        .await
}

/// The cause of a `404` for a record's id: the length of the text only, as it may be anything.
fn no_such_record(text: &str) -> Cause {
    Cause::new("no audit record has the id in the path (")
        .length_of(text)
        .words(")")
}

/// Mounts [`audit_entries`] on `router`, answered from `trail`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_audit<S>(router: ApiRouter<S>, trail: &AuditTrail) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (search, get) = (trail.clone(), trail.clone());
    let (org_search, org_get) = (trail.clone(), trail.clone());
    let digests = trail.clone();
    router
        .mount(
            &SEARCH_AUDIT,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  recorder: Recorder,
                  ApiQuery(query): ApiQuery<SearchQuery>| async move {
                let caller = signed_in(caller)?;
                let trail = Trail::Workspace(workspace_of(&ws)?);
                search
                    .search(
                        caller,
                        trail,
                        &SEARCH_AUDIT,
                        &query,
                        raw.as_deref(),
                        &recorder,
                    )
                    .await
                    .map(ApiJson)
            },
        )?
        .mount(
            &GET_AUDIT_RECORD,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, record)): Path<(String, String)>,
                  recorder: Recorder| async move {
                let caller = signed_in(caller)?;
                let trail = Trail::Workspace(workspace_of(&ws)?);
                get.get(caller, trail, &GET_AUDIT_RECORD, &record, &recorder)
                    .await
                    .map(ApiJson)
            },
        )?
        .mount(
            &SEARCH_ORG_AUDIT,
            move |caller: Option<Extension<Caller>>,
                  RawQuery(raw): RawQuery,
                  recorder: Recorder,
                  ApiQuery(query): ApiQuery<SearchQuery>| async move {
                let caller = signed_in(caller)?;
                org_search
                    .search(
                        caller,
                        Trail::Organization,
                        &SEARCH_ORG_AUDIT,
                        &query,
                        raw.as_deref(),
                        &recorder,
                    )
                    .await
                    .map(ApiJson)
            },
        )?
        .mount(
            &GET_ORG_AUDIT_RECORD,
            move |caller: Option<Extension<Caller>>,
                  Path(record): Path<String>,
                  recorder: Recorder| async move {
                let caller = signed_in(caller)?;
                org_get
                    .get(
                        caller,
                        Trail::Organization,
                        &GET_ORG_AUDIT_RECORD,
                        &record,
                        &recorder,
                    )
                    .await
                    .map(ApiJson)
            },
        )?
        .mount(
            &GET_ORG_AUDIT_DIGESTS,
            move |caller: Option<Extension<Caller>>, Path(day): Path<String>| async move {
                let caller = signed_in(caller)?;
                digests.digests(caller, &day).await.map(ApiJson)
            },
        )
}

/// Mounts [`install_audit_entries`] on `router`, answered from `trail`: the self-hosted server only. The router needs the
/// access check ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_install_audit<S>(
    router: ApiRouter<S>,
    trail: &AuditTrail,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (search, get) = (trail.clone(), trail.clone());
    router
        .mount(
            &SEARCH_INSTALL_AUDIT,
            move |caller: Option<Extension<Caller>>,
                  RawQuery(raw): RawQuery,
                  recorder: Recorder,
                  ApiQuery(query): ApiQuery<SearchQuery>| async move {
                let caller = signed_in(caller)?;
                search
                    .search(
                        caller,
                        Trail::Installation,
                        &SEARCH_INSTALL_AUDIT,
                        &query,
                        raw.as_deref(),
                        &recorder,
                    )
                    .await
                    .map(ApiJson)
            },
        )?
        .mount(
            &GET_INSTALL_AUDIT_RECORD,
            move |caller: Option<Extension<Caller>>,
                  Path(record): Path<String>,
                  recorder: Recorder| async move {
                let caller = signed_in(caller)?;
                get.get(
                    caller,
                    Trail::Installation,
                    &GET_INSTALL_AUDIT_RECORD,
                    &record,
                    &recorder,
                )
                .await
                .map(ApiJson)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_000_000_000_000;

    fn bad(f: impl FnOnce(&mut SearchQuery)) -> Option<u16> {
        let mut query = SearchQuery::default();
        f(&mut query);
        Filters::of(&query, NOW, None).err().map(|e| e.status())
    }

    #[test]
    fn filters_are_checked() {
        assert_eq!(bad(|_| ()), None);
        assert_eq!(bad(|q| q.principal = Some("ws_x".into())), Some(400));
        let person = PersonId::from_uuid(Uuid::new_v4()).to_string();
        assert_eq!(bad(|q| q.principal = Some(person.clone())), None);
        assert_eq!(bad(|q| q.actor = Some(person)), Some(400));
        assert_eq!(bad(|q| q.outcome = Some("refused".into())), Some(400));
        assert_eq!(bad(|q| q.object_id = Some(String::new())), Some(400));
        assert_eq!(bad(|q| q.object_kind = Some("a\0".into())), Some(400));
        assert_eq!(bad(|q| q.object_id = Some("x".repeat(257))), Some(400));
        assert_eq!(bad(|q| q.from = Some("yesterday".into())), Some(400));
    }

    #[test]
    fn an_action_is_a_registered_one_or_a_prefix_of_one() {
        assert_eq!(
            action_filter("audit.search").ok(),
            Some(ActionFilter::Exact("audit.search".into()))
        );
        assert_eq!(
            action_filter("compute.").ok(),
            Some(ActionFilter::Under("compute.".into()))
        );
        for unknown in ["", ".", "compute", "computes.", "audit.read"] {
            assert!(action_filter(unknown).is_err(), "{unknown}");
        }
    }

    #[test]
    fn a_range_is_at_most_31_days_and_24_hours_by_default() {
        let filters = Filters::of(&SearchQuery::default(), NOW, None).ok();
        assert_eq!(
            filters.map(|f| (f.from, f.to)),
            Some((NOW - DEFAULT_RANGE_US, None))
        );
        let days = |from: &str, to: &str| {
            bad(|q| {
                q.from = Some(from.into());
                q.to = Some(to.into());
            })
        };
        assert_eq!(days("2026-11-01T00:00:00Z", "2026-12-02T00:00:00Z"), None);
        assert_eq!(
            days("2026-11-01T00:00:00Z", "2026-12-02T00:00:01Z"),
            Some(400)
        );
        assert_eq!(
            days("2026-12-02T00:00:00Z", "2026-12-02T00:00:00Z"),
            Some(400)
        );
    }

    #[test]
    fn a_later_page_keeps_the_range_of_the_first() {
        let after = After {
            at: NOW - HOUR_US,
            id: Uuid::new_v4(),
            from: NOW - MAX_RANGE_US,
        };
        assert_eq!(After::of_token(&after.token_key()), Some(after));
        assert_eq!(After::of_token(&[json!(1), json!("x"), json!(2)]), None);
        assert_eq!(After::of_token(&[]), None);
        // An hour after the first page the range with no `to` is longer than 31 days, and the page is still answered.
        let later = Filters::of(&SearchQuery::default(), NOW + HOUR_US, Some(&after)).ok();
        assert_eq!(later.map(|f| f.from), Some(after.from));
        let far = After {
            from: NOW - 2 * MAX_RANGE_US,
            ..after
        };
        assert!(Filters::of(&SearchQuery::default(), NOW, Some(&far)).is_err());
    }

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = bad_row();
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("a stored audit record has a time or a change that cannot be read")
        );
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of the module and their bodies.
//!
//! [`ROUTES`] is the list of the whole module. An entry joins the API frame's table together with its handler, because
//! `serve` refuses an entry with no handler: the agents, their credentials, their admission to a workspace, their
//! limits there and the workspace's agent settings are mounted by the identity crate (`agent_routes` and
//! `agent_limits`); the rest is a **draft** until its handlers land.
//! The context items' routes are served too: their handlers are in `krishiv-platform-catalog` (`context`), next to
//! the tables the items name.

use jiff::Timestamp;
use krishiv_platform_types::{
    AgentCredentialId, ComputeId, ContextItemId, PrincipalRef, ProposalId, Secret,
    ServicePrincipalId, TableId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::PartialSchema as _;
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{AdditionalProperties, Schema};

use crate::limits::{COUNT_MAX, Limits, LimitsError, in_range};
use crate::proposal::{ProposalKind, ProposalState};
use crate::suspension::Standing;

/// One route, under `/api/v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// The HTTP method.
    pub method: &'static str,
    /// The path under `/api/v1`.
    pub path: &'static str,
    /// Who may call it. Anyone else gets the same `404` as for an id that does not exist.
    pub who: &'static str,
    /// The audit action it records; empty for a read.
    pub audit: &'static str,
}

const fn route(
    method: &'static str,
    path: &'static str,
    who: &'static str,
    audit: &'static str,
) -> Route {
    Route {
        method,
        path,
        who,
        audit,
    }
}

const OWNER: &str = "the agent's owner, organization admins";
const ORG_ADMIN: &str = "organization admins";
const WS_ADMIN: &str = "workspace admins";
const APPROVER: &str = "a person who holds the proposal's verb on its object";

/// The routes of the module.
pub const ROUTES: &[Route] = &[
    route(
        "GET",
        "/org/agents",
        "organization admins: all; others: the agents they own",
        "",
    ),
    route("POST", "/org/agents", ORG_ADMIN, "agent.create"),
    route("GET", "/org/agents/{agent}", OWNER, ""),
    route("PATCH", "/org/agents/{agent}", OWNER, "agent.update"),
    route("DELETE", "/org/agents/{agent}", ORG_ADMIN, "agent.delete"),
    route(
        "POST",
        "/org/agents/{agent}:transfer",
        ORG_ADMIN,
        "agent.transfer",
    ),
    route(
        "POST",
        "/org/agents/{agent}:suspend",
        OWNER,
        "agent.suspend",
    ),
    route(
        "POST",
        "/org/agents/{agent}:resume",
        "organization admins; the agent's owner, unless an organization admin suspended it",
        "agent.resume",
    ),
    route("GET", "/org/agents/{agent}/credentials", OWNER, ""),
    route(
        "POST",
        "/org/agents/{agent}/credentials",
        OWNER,
        "agent_credential.create",
    ),
    route(
        "DELETE",
        "/org/agents/{agent}/credentials/{credential}",
        OWNER,
        "agent_credential.delete",
    ),
    route("GET", "/w/{ws}/agents", "members", ""),
    route(
        "POST",
        "/w/{ws}/agents",
        WS_ADMIN,
        "agent_membership.create",
    ),
    route(
        "DELETE",
        "/w/{ws}/agents/{agent}",
        WS_ADMIN,
        "agent_membership.delete",
    ),
    route(
        "GET",
        "/w/{ws}/agents/{agent}/limits",
        "workspace admins, the agent's owner",
        "",
    ),
    route(
        "PUT",
        "/w/{ws}/agents/{agent}/limits",
        WS_ADMIN,
        "agent_limits.update",
    ),
    route(
        "GET",
        "/w/{ws}/agents/{agent}/activity",
        "workspace admins, the agent's owner",
        "",
    ),
    route("GET", "/w/{ws}/settings/agents", WS_ADMIN, ""),
    route(
        "PUT",
        "/w/{ws}/settings/agents",
        WS_ADMIN,
        "agent_settings.update",
    ),
    route(
        "GET",
        "/w/{ws}/proposals",
        "approvers: what they may decide; a proposer: its own",
        "",
    ),
    route(
        "GET",
        "/w/{ws}/proposals/{proposal}",
        "approvers, the proposer",
        "",
    ),
    route(
        "POST",
        "/w/{ws}/proposals/{proposal}:accept",
        APPROVER,
        "proposal.accept",
    ),
    route(
        "POST",
        "/w/{ws}/proposals/{proposal}:reject",
        APPROVER,
        "proposal.reject",
    ),
    route(
        "POST",
        "/w/{ws}/proposals/{proposal}:withdraw",
        "the proposer",
        "proposal.withdraw",
    ),
    route(
        "GET",
        "/w/{ws}/context",
        "workspace admins: all; members: published items whose tables they may all see",
        "",
    ),
    route("POST", "/w/{ws}/context", WS_ADMIN, "context_item.create"),
    route(
        "PUT",
        "/w/{ws}/context/{item}",
        WS_ADMIN,
        "context_item.update",
    ),
    route(
        "DELETE",
        "/w/{ws}/context/{item}",
        WS_ADMIN,
        "context_item.delete",
    ),
];

/// Where an agent stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// It may sign in.
    Active,
    /// Its credentials do not work and its sessions are ended.
    Suspended,
}

/// What an agent's owner may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentOwnerKind {
    /// A person (`usr_...`).
    Person,
    /// A team of people (`team_...`).
    Team,
}

impl AgentOwnerKind {
    /// The kind as the database keeps it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Team => "team",
        }
    }
}

/// The owner a request names: an agent owns nothing, so only a person or a team.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentOwner {
    /// Its kind.
    pub kind: AgentOwnerKind,
    /// Its id, with the kind's prefix.
    pub id: String,
}

/// `POST /org/agents`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
    /// Unique among the organization's live agents; fixed.
    pub name: String,
    /// A person or a team.
    pub owner: AgentOwner,
    /// One line: what it is for.
    pub purpose: String,
    /// What runs it, as stated.
    #[serde(default)]
    #[schema(nullable = false)]
    pub software: Option<String>,
}

/// `PATCH /org/agents/{agent}`, with `If-Match`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeAgent {
    /// The new purpose.
    #[schema(nullable = false)]
    pub purpose: Option<String>,
    /// The new software; an empty string clears it.
    #[schema(nullable = false)]
    pub software: Option<String>,
}

/// `POST /org/agents/{agent}:transfer`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TransferAgent {
    /// The new owner.
    pub owner: AgentOwner,
}

/// `POST /org/agents/{agent}:suspend`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SuspendAgent {
    /// Why; on the agent's page and in the audit record. One line of at most 500 characters.
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

/// An agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Agent {
    /// `sp_...`: an agent is a service principal of kind `agent`.
    pub id: ServicePrincipalId,
    /// Its name.
    pub name: String,
    /// Who answers for it.
    pub owner: PrincipalRef,
    /// What it is for.
    pub purpose: String,
    /// What runs it, as its owner states it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub software: Option<String>,
    /// Where it stands.
    pub state: AgentState,
    /// Of a suspended agent: whose suspension it is. An organization admin's is ended by an organization admin only.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub suspended_as: Option<Standing>,
    /// Of a suspended agent: why, when a reason was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub suspension_reason: Option<String>,
    /// Of a suspended agent: when the last token it holds ends. Until then a compute may still take it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, format = DateTime, nullable = false)]
    pub tokens_end_at: Option<Timestamp>,
    /// When it was made.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    /// For `If-Match`.
    pub version: i64,
}

/// `POST /org/agents/{agent}/credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCredential {
    /// When it ends; at most the organization's longest life, which is also the default.
    #[serde(default)]
    #[schema(value_type = String, format = DateTime, nullable = false)]
    pub expires_at: Option<Timestamp>,
}

/// A credential, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AgentCredential {
    /// `agc_...`.
    pub id: AgentCredentialId,
    /// The client id the agent signs in with.
    pub client_id: String,
    /// When it was made.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    /// When it ends.
    #[schema(value_type = String, format = DateTime)]
    pub expires_at: Timestamp,
    /// When it was last exchanged for a token.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, format = DateTime, nullable = false)]
    pub last_used_at: Option<Timestamp>,
}

/// The answer to a new credential: the only place its secret is ever shown.
#[derive(Serialize, utoipa::ToSchema)]
pub struct NewCredential {
    /// The credential.
    #[serde(flatten)]
    pub credential: AgentCredential,
    /// The secret.
    pub client_secret: Secret,
}

/// Without the secret, so it reaches no log.
impl std::fmt::Debug for NewCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewCredential")
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

/// `POST /w/{ws}/agents`. The agent gets the role `viewer`, the only one an agent can hold.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AdmitAgent {
    /// The agent.
    pub agent: ServicePrincipalId,
}

/// [`Limits`] written out where a request holds them: answers hold them too, and a request keeps the closed list of
/// their enum. A field's description would wrap them in an `allOf`, which the SDK generator refuses.
fn request_limits() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    <Limits as utoipa::PartialSchema>::schema()
}

/// `PUT /w/{ws}/agents/{agent}/limits`, the whole state, with `If-Match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentLimits {
    /// The agent's own numbers; an absent one is the workspace's default.
    #[schema(schema_with = request_limits)]
    pub limits: Limits,
    /// The compute its tools use when a call names none.
    #[serde(default)]
    pub default_compute: Option<ComputeId>,
    /// Whether its `RUN` on a job lets the tools `trigger_run` and `cancel_run` use it.
    #[serde(default)]
    pub allow_trigger_run: bool,
}

/// `GET /w/{ws}/agents/{agent}/limits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AgentLimitsAnswer {
    /// The agent's own numbers; a null one is the workspace's default.
    pub limits: Limits,
    /// The compute its tools use when a call names none; null: the workspace's.
    pub default_compute: Option<ComputeId>,
    /// Whether its `RUN` on a job lets the tools `trigger_run` and `cancel_run` use it.
    pub allow_trigger_run: bool,
    /// What holds, with the defaults filled in.
    pub in_force: Limits,
    /// Computes that do not hold these limits yet. The agent cannot open a session on one of them.
    pub pending_computes: Vec<ComputeId>,
    /// For `If-Match`; 0 while nothing was set.
    pub version: i64,
}

/// Which data tools the platform MCP serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpDataTools {
    /// All.
    On,
    /// Those that return no table values.
    MetadataOnly,
    /// None.
    Off,
}

/// `PUT /w/{ws}/settings/agents`, the whole state, with `If-Match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    /// Whether the workspace's MCP address answers at all.
    pub mcp_enabled: bool,
    /// Which data tools it serves.
    pub mcp_data_tools: McpDataTools,
    /// How long a proposal waits for a person.
    pub approval_expiry_seconds: u64,
    /// The compute of a call that names none.
    pub default_mcp_compute: Option<ComputeId>,
    /// The defaults of every agent of the workspace.
    #[schema(schema_with = request_limits)]
    pub defaults: Limits,
    /// A person's tool calls a minute.
    pub person_tool_calls_per_minute: Option<u64>,
    /// A person's tool calls at once.
    pub person_max_calls_at_once: Option<u64>,
}

/// `GET /w/{ws}/settings/agents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AgentSettingsAnswer {
    /// Whether the workspace's MCP address answers at all.
    pub mcp_enabled: bool,
    /// Which data tools it serves.
    pub mcp_data_tools: McpDataTools,
    /// How long a proposal waits for a person.
    pub approval_expiry_seconds: u64,
    /// The compute of a call that names none.
    pub default_mcp_compute: Option<ComputeId>,
    /// The defaults of every agent of the workspace.
    pub defaults: Limits,
    /// A person's tool calls a minute.
    pub person_tool_calls_per_minute: Option<u64>,
    /// A person's tool calls at once.
    pub person_max_calls_at_once: Option<u64>,
    /// For `If-Match`; 0 while nothing was set.
    pub version: i64,
}

/// The longest [`AgentSettings::approval_expiry_seconds`]: 30 days.
pub const APPROVAL_EXPIRY_MAX_SECONDS: u64 = 30 * 24 * 60 * 60;

impl Default for AgentSettings {
    /// The settings of a workspace that set none.
    fn default() -> Self {
        Self {
            mcp_enabled: true,
            mcp_data_tools: McpDataTools::On,
            approval_expiry_seconds: 24 * 60 * 60,
            default_mcp_compute: None,
            defaults: Limits::default(),
            person_tool_calls_per_minute: None,
            person_max_calls_at_once: None,
        }
    }
}

impl AgentSettings {
    /// Checks every number.
    ///
    /// # Errors
    /// [`LimitsError`], naming the first field at fault.
    pub fn check(&self) -> Result<(), LimitsError> {
        for (name, value, max) in [
            (
                "approval_expiry_seconds",
                Some(self.approval_expiry_seconds),
                APPROVAL_EXPIRY_MAX_SECONDS,
            ),
            (
                "person_tool_calls_per_minute",
                self.person_tool_calls_per_minute,
                COUNT_MAX,
            ),
            (
                "person_max_calls_at_once",
                self.person_max_calls_at_once,
                COUNT_MAX,
            ),
        ] {
            in_range(name, value, 1, max)?;
        }
        self.defaults.check()
    }
}

/// What `propose_change` files. The principal is the token's and the object is derived from the target: a field of
/// either name is refused as unknown.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum FileProposal {
    /// One call of an API operation that takes proposals.
    Api {
        /// One line for the person who decides.
        summary: String,
        /// The operation's id.
        operation: String,
        /// Its path parameters and its body.
        arguments: Value,
    },
    /// A change to one volume file.
    Diff {
        /// One line for the person who decides.
        summary: String,
        /// The file's id.
        file: String,
        /// The version that was read.
        base_version: String,
        /// A unified diff.
        diff: String,
    },
}

/// A proposal as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Proposal {
    /// `prp_...`.
    pub id: ProposalId,
    /// What it changes.
    pub kind: ProposalKind,
    /// Who filed it.
    pub proposer: PrincipalRef,
    /// The operation's id of an `api` proposal, the file's id of a `diff`: what is done, derived by the platform. A page
    /// shows it before the summary.
    pub target: String,
    /// Its one line, in the proposer's words: it may say something else than `target`.
    pub summary: String,
    /// The object it changes.
    pub object_type: String,
    /// That object's id.
    pub object_id: String,
    /// The verb the approver must hold on it.
    pub verb: String,
    /// Where it stands.
    pub state: ProposalState,
    /// When it was filed.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    /// When it stops waiting.
    #[schema(value_type = String, format = DateTime)]
    pub expires_at: Timestamp,
    /// Who decided.
    pub decided_by: Option<PrincipalRef>,
    /// Of a failed one, the error's class.
    pub error_class: Option<String>,
}

/// `GET /w/{ws}/proposals/{proposal}`: with everything the person decides on.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ProposalDetail {
    /// The proposal.
    #[serde(flatten)]
    pub proposal: Proposal,
    /// What it would do, in full.
    pub payload: ProposalPayload,
}

/// What a proposal would do. Never summarized: a page that cannot show it offers no "accept".
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(tag = "held", rename_all = "snake_case")]
pub enum ProposalPayload {
    /// The operation's arguments, as they will be sent.
    Here {
        /// Path parameters and body.
        arguments: Value,
    },
    /// It has free text, so it is an object in the organization's storage.
    Storage {
        /// Where.
        object: String,
        /// The SHA-256 of what will be applied, in hexadecimal.
        sha256: String,
        /// Its size.
        bytes: u64,
    },
}

/// What a context item holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum ContextDocument {
    /// A business term.
    Term {
        /// What it means here.
        definition: String,
        /// Other names for it.
        #[serde(default)]
        synonyms: Vec<String>,
    },
    /// How two tables join.
    Relationship {
        /// The side that refers.
        from: ColumnsOf,
        /// The side referred to.
        to: ColumnsOf,
        /// What the join means: "the date the order shipped".
        role: String,
    },
    /// A question and the statement somebody checked for it.
    VerifiedQuery {
        /// The question.
        question: String,
        /// The statement.
        sql: String,
    },
}

/// Why a context item's tables are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContextError {
    /// A relationship names its tables itself.
    #[error("the tables of a relationship are taken from it; leave `tables` out")]
    Derived,
    /// Nothing can tell yet which tables a statement reads, and an empty list would show it to everybody.
    #[error("name every table the verified query reads in `tables`")]
    NoTables,
}

impl ContextDocument {
    /// The tables a reader must all see to see the item: a relationship's own two, otherwise the ones its author
    /// `stated`. Those are not checked against the text. A term about no table is for every member.
    ///
    /// # Errors
    /// [`ContextError`].
    pub fn tables(&self, stated: Vec<TableId>) -> Result<Vec<TableId>, ContextError> {
        let mut tables = match self {
            Self::Relationship { .. } if !stated.is_empty() => return Err(ContextError::Derived),
            Self::VerifiedQuery { .. } if stated.is_empty() => return Err(ContextError::NoTables),
            Self::Relationship { from, to, .. } => vec![from.table, to.table],
            Self::Term { .. } | Self::VerifiedQuery { .. } => stated,
        };
        tables.sort_unstable();
        tables.dedup();
        Ok(tables)
    }
}

/// `POST /w/{ws}/context`, and `PUT /w/{ws}/context/{item}` with `If-Match`: the whole item.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteContextItem {
    /// Unique among the workspace's items of its kind.
    pub name: String,
    /// What it holds.
    #[schema(schema_with = written_document)]
    pub document: ContextDocument,
    /// Where it comes from: a document, a dashboard, a person.
    pub source: String,
    /// The tables it is about ([`ContextDocument::tables`]). The author vouches that a verified query's are all here.
    #[serde(default)]
    pub tables: Vec<TableId>,
    /// Whether members and tools read it.
    #[serde(default)]
    pub published: bool,
}

/// The document as a request writes it: [`ContextDocument`]'s own schema in place, each kind refusing a field it does
/// not know. Not a reference to the component: an answer's `kind` is open to later kinds, a request's is not.
fn written_document() -> RefOr<Schema> {
    let mut schema = ContextDocument::schema();
    if let RefOr::T(Schema::OneOf(kinds)) = &mut schema {
        for kind in &mut kinds.items {
            if let RefOr::T(Schema::Object(fields)) = kind {
                fields.additional_properties =
                    Some(Box::new(AdditionalProperties::FreeForm(false)));
            }
        }
    }
    schema
}

/// Columns of one table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ColumnsOf {
    /// The table.
    pub table: TableId,
    /// The columns, in the join's order.
    pub columns: Vec<String>,
}

/// One item of the workspace's context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ContextItem {
    /// `ctx_...`.
    pub id: ContextItemId,
    /// Unique among the workspace's items of its kind.
    pub name: String,
    /// What it holds.
    pub document: ContextDocument,
    /// Where it comes from, as its author states it. A context tool answers it with `id` and `version`.
    pub source: String,
    /// The tables it is about.
    pub tables: Vec<TableId>,
    /// Whether tools answer it.
    pub published: bool,
    /// For `If-Match`.
    pub version: i64,
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use krishiv_platform_types::PlatformId;

    use super::*;

    fn table(n: u128) -> TableId {
        TableId::from_uuid(uuid::Uuid::from_u128(n))
    }

    #[test]
    fn a_context_item_names_its_tables_or_is_refused() {
        let columns = |n| ColumnsOf {
            table: table(n),
            columns: vec!["id".into()],
        };
        let join = ContextDocument::Relationship {
            from: columns(2),
            to: columns(1),
            role: "r".into(),
        };
        assert_eq!(join.tables(vec![]), Ok(vec![table(1), table(2)]));
        assert_eq!(join.tables(vec![table(1)]), Err(ContextError::Derived));
        let query = ContextDocument::VerifiedQuery {
            question: "q".into(),
            sql: "SELECT 1".into(),
        };
        assert_eq!(query.tables(vec![]), Err(ContextError::NoTables));
        assert_eq!(query.tables(vec![table(3), table(3)]), Ok(vec![table(3)]));
    }

    #[test]
    fn settings_and_limits_refuse_what_cannot_hold() {
        let settings = |expiry, calls| AgentSettings {
            mcp_enabled: true,
            mcp_data_tools: McpDataTools::On,
            approval_expiry_seconds: expiry,
            default_mcp_compute: None,
            defaults: Limits::default(),
            person_tool_calls_per_minute: calls,
            person_max_calls_at_once: None,
        };
        assert_eq!(settings(86_400, Some(60)).check(), Ok(()));
        assert!(settings(0, None).check().is_err());
        assert!(settings(u64::MAX, None).check().is_err());
        assert!(settings(60, Some(u64::MAX)).check().is_err());
        let misspelt = r#"{"limits":{},"default_computee":null}"#;
        assert!(serde_json::from_str::<AgentLimits>(misspelt).is_err());
    }

    #[test]
    fn a_route_is_listed_once_and_every_write_is_audited() {
        let mut seen = HashSet::new();
        for r in ROUTES {
            assert!(seen.insert((r.method, r.path)), "{} {}", r.method, r.path);
            assert_eq!(
                r.audit.is_empty(),
                r.method == "GET",
                "{} {}",
                r.method,
                r.path
            );
        }
    }

    #[test]
    fn a_proposal_cannot_name_its_principal_or_object() {
        let filed = |extra: &str| {
            serde_json::from_str::<FileProposal>(&format!(
                r#"{{"kind":"api","summary":"s","operation":"pause_job","arguments":{{}}{extra}}}"#
            ))
        };
        assert!(filed("").is_ok());
        assert!(filed(r#","proposer":"sp_x""#).is_err());
        assert!(filed(r#","objects":["job_x"]"#).is_err());
    }

    #[test]
    fn a_sql_proposal_is_no_kind() {
        let sql = r#"{"kind":"sql","summary":"s","statement":"DROP TABLE t"}"#;
        assert!(serde_json::from_str::<FileProposal>(sql).is_err());
    }
}

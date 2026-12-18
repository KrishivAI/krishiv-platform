// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of the module and their bodies.
//!
//! **Draft:** [`ROUTES`] is the list the handlers will mount. They are not entries of the API frame's table yet,
//! because `serve` refuses an entry with no handler.

use jiff::Timestamp;
use krishiv_platform_types::{
    AgentCredentialId, ComputeId, ContextItemId, PrincipalRef, ProposalId, ServicePrincipalId,
    TableId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::limits::Limits;
use crate::proposal::{ProposalKind, ProposalState};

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
    route("POST", "/org/agents/{agent}:resume", OWNER, "agent.resume"),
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
        "members, for items whose tables they may all see",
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// It may sign in.
    Active,
    /// Its credentials do not work and its sessions are ended.
    Suspended,
}

/// `POST /org/agents`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
    /// Unique among the organization's live agents; fixed.
    pub name: String,
    /// A person or a team.
    pub owner: PrincipalRef,
    /// One line: what it is for.
    pub purpose: String,
    /// What runs it, as stated.
    #[serde(default)]
    pub software: Option<String>,
}

/// `PATCH /org/agents/{agent}`, with `If-Match`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ChangeAgent {
    /// The new purpose.
    pub purpose: Option<String>,
    /// The new software; an empty string clears it.
    pub software: Option<String>,
}

/// `POST /org/agents/{agent}:transfer`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferAgent {
    /// The new owner.
    pub owner: PrincipalRef,
}

/// `POST /org/agents/{agent}:suspend`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SuspendAgent {
    /// Why; on the agent's page and in the audit record.
    pub reason: Option<String>,
}

/// An agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    pub software: Option<String>,
    /// Where it stands.
    pub state: AgentState,
    /// Of a suspended agent: when the last token it holds ends. Until then a compute may still take it.
    pub tokens_end_at: Option<Timestamp>,
    /// When it was made.
    pub created_at: Timestamp,
    /// For `If-Match`.
    pub version: i64,
}

/// `POST /org/agents/{agent}/credentials`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCredential {
    /// When it ends; at most the organization's longest life, which is also the default.
    #[serde(default)]
    pub expires_at: Option<Timestamp>,
}

/// A credential, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentCredential {
    /// `agc_...`.
    pub id: AgentCredentialId,
    /// The client id the agent signs in with.
    pub client_id: String,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it ends.
    pub expires_at: Timestamp,
    /// When it was last exchanged for a token.
    pub last_used_at: Option<Timestamp>,
}

/// The answer to a new credential: the only place its secret is ever shown.
#[derive(Serialize)]
pub struct NewCredential {
    /// The credential.
    #[serde(flatten)]
    pub credential: AgentCredential,
    /// The secret.
    pub client_secret: String,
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmitAgent {
    /// The agent.
    pub agent: ServicePrincipalId,
}

/// `PUT /w/{ws}/agents/{agent}/limits`, the whole state, with `If-Match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLimits {
    /// The agent's own numbers; an absent one is the workspace's default.
    pub limits: Limits,
    /// The compute its tools use when a call names none.
    #[serde(default)]
    pub default_compute: Option<ComputeId>,
    /// Whether its `RUN` on a job lets the tool `trigger_run` start it.
    #[serde(default)]
    pub allow_trigger_run: bool,
}

/// `GET /w/{ws}/agents/{agent}/limits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentLimitsAnswer {
    /// What was set for the agent.
    #[serde(flatten)]
    pub own: AgentLimits,
    /// What holds, with the defaults filled in.
    pub in_force: Limits,
    /// Computes that do not hold these limits yet. The agent cannot open a session on one of them.
    pub pending_computes: Vec<ComputeId>,
    /// For `If-Match`.
    pub version: i64,
}

/// Which data tools the platform MCP serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpDataTools {
    /// All.
    On,
    /// Those that return no table values.
    MetadataOnly,
    /// None.
    Off,
}

/// `GET` and `PUT /w/{ws}/settings/agents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub defaults: Limits,
    /// A person's tool calls a minute.
    pub person_tool_calls_per_minute: Option<u64>,
    /// A person's tool calls at once.
    pub person_max_calls_at_once: Option<u64>,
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

/// A proposal, without its payload: a person reads that from where it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    /// `prp_...`.
    pub id: ProposalId,
    /// What it changes.
    pub kind: ProposalKind,
    /// Who filed it.
    pub proposer: PrincipalRef,
    /// Its one line.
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
    pub created_at: Timestamp,
    /// When it stops waiting.
    pub expires_at: Timestamp,
    /// Who decided.
    pub decided_by: Option<PrincipalRef>,
    /// Of a failed one, the error's class.
    pub error_class: Option<String>,
}

/// What a context item holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Columns of one table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnsOf {
    /// The table.
    pub table: TableId,
    /// The columns, in the join's order.
    pub columns: Vec<String>,
}

/// One item of the workspace's context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextItem {
    /// `ctx_...`.
    pub id: ContextItemId,
    /// Unique among the workspace's items of its kind.
    pub name: String,
    /// What it holds.
    pub document: ContextDocument,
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

    use super::*;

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

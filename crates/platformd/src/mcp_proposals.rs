// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What `propose_change` files into: the proposals of the platform's store.
//!
//! The call names the agent principal of a live MCP token. The arguments are the proposal and nothing else: who
//! proposes comes from the token, never from them. A person, a team or a service principal is refused (a person
//! makes the change itself). The proposal and its audit row are written in one workspace transaction.
//!
//! The audit row is written with the audit writer `main` has; it moves to the shared writer of OP-1 when that lands.

use krishiv_platform_agent::api::FileProposal;
use krishiv_platform_catalog::proposals::events;
use krishiv_platform_catalog::proposals::propose::{Agent, ProposeError, propose};
use krishiv_platform_catalog::proposals::store::{Filed, ProposalRow};
use krishiv_platform_mcp::internal::BackendFuture;
use krishiv_platform_mcp::proposals::{McpProposals, ProposeRequest};
use krishiv_platform_mcp::reads::ReadAnswer;
use krishiv_platform_store::Store;
use krishiv_platform_store::records::audit::{
    ActorKind, AuditRecord, Client, Object, Outcome, Party, PrincipalKind as AuditKind,
    RecordTable, write_record,
};
use krishiv_platform_types::{
    ApiError, ErrorCode, OrgId, PlatformId, PrincipalKind, ProposalId, WorkspaceId,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::mcp_statements::{principal_row, uuid_of};

/// The audit action of one filing.
pub const AUDIT_ACTION: &str = "mcp_proposal.file";

/// `propose_change` over the platform's store.
#[derive(Clone)]
pub struct StoreProposals {
    store: Store,
}

impl std::fmt::Debug for StoreProposals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreProposals").finish_non_exhaustive()
    }
}

impl StoreProposals {
    /// The tool over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    async fn file(&self, request: &ProposeRequest) -> Result<ReadAnswer, ApiError> {
        let org = uuid_of::<OrgId>(&request.org_id).ok_or_else(ApiError::not_found)?;
        let workspace =
            uuid_of::<WorkspaceId>(&request.workspace_id).ok_or_else(ApiError::not_found)?;
        let Some((principal, _, canonical, _)) = principal_row(&request.principal) else {
            return Err(only_agents());
        };
        if request.principal.kind != PrincipalKind::Agent {
            return Err(only_agents());
        }
        let filed = file_proposal(&request.arguments)?;
        // A diff is free text, which belongs in the organization's storage, and nothing writes it there yet.
        if matches!(filed, FileProposal::Diff { .. }) {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "A `diff` proposal is not taken yet; file an `api` proposal.",
            ));
        }
        let agent = Agent {
            kind: request.principal.kind,
            org_id: org,
            workspace_id: workspace,
            principal_id: principal,
            name: request.principal.name.as_deref().unwrap_or(&canonical),
        };
        let mut tx = self
            .store
            .workspace(org, workspace)
            .await
            .map_err(unavailable)?;
        let filed = propose(&mut tx, &agent, filed).await.map_err(refused)?;
        let (row, repeat) = match filed {
            Filed::New(row) => (row, false),
            Filed::Repeat(row) => (row, true),
        };
        let id = ProposalId::from_uuid(row.id).to_string();
        if !repeat {
            let actor = serde_json::json!({ "principal_id": principal.to_string() });
            events::emit(&mut tx, workspace, "proposal.created", &row, &actor)
                .await
                .map_err(unavailable)?;
            let mut details: Vec<(&str, &str)> = vec![
                ("client_id", &request.client_id),
                ("kind", kind_text(&row)),
                ("target", &row.target),
                ("activity_outcome", "proposed"),
            ];
            details.push(("verb", &row.verb));
            let mut audit = AuditRecord::new(
                Uuid::new_v4(),
                RecordTable::Workspace,
                AUDIT_ACTION,
                Outcome::Allowed,
            );
            audit.principal = Some(Party {
                id: &canonical,
                name: request.principal.name.as_deref(),
                kind: AuditKind::Agent,
            });
            audit.actor = Some(Party {
                id: &request.client_id,
                name: None,
                kind: ActorKind::Agent,
            });
            audit.token_id = Some(&request.jti);
            audit.client = Some(Client::Mcp);
            audit.object = Some(Object {
                kind: "proposal",
                id: Some(&id),
                name: None,
            });
            audit.details = &details;
            write_record(&mut tx, &audit).await.map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(answer(&row, &id, &request.workspace_id))
    }
}

impl McpProposals for StoreProposals {
    fn propose<'a>(&'a self, request: &'a ProposeRequest) -> BackendFuture<'a, ReadAnswer> {
        Box::pin(self.file(request))
    }
}

fn only_agents() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "Only an agent files a proposal; a person makes the change itself.",
    )
}

fn unavailable(e: impl Into<krishiv_platform_store::StoreError>) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The platform's store could not be written.",
    )
    .with_cause(krishiv_platform_api::store_cause(&e.into()))
}

fn refused(error: ProposeError) -> ApiError {
    match error {
        ProposeError::NotAnAgent => only_agents(),
        ProposeError::Refused(refused) => {
            ApiError::new(ErrorCode::InvalidRequest, refused.to_string())
        }
        ProposeError::Store(e) => unavailable(e),
    }
}

fn kind_text(row: &ProposalRow) -> &'static str {
    match row.kind {
        krishiv_platform_agent::proposal::ProposalKind::Api => "api",
        krishiv_platform_agent::proposal::ProposalKind::Diff => "diff",
    }
}

/// The tool's arguments as the proposal they describe; the arguments of the other kind are refused.
fn file_proposal(arguments: &Map<String, Value>) -> Result<FileProposal, ApiError> {
    serde_json::from_value(Value::Object(arguments.clone())).map_err(|e| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The proposal is not valid: {e}"),
        )
    })
}

fn answer(row: &ProposalRow, id: &str, workspace: &str) -> ReadAnswer {
    let state = serde_json::to_value(row.state).unwrap_or(Value::Null);
    let expires = jiff::Timestamp::from_microsecond(row.expires_us)
        .map(|t| t.to_string())
        .unwrap_or_default();
    let mut result = Map::new();
    for (key, value) in [
        ("proposal", json!(id)),
        ("state", state),
        (
            "url",
            json!(format!("/workspaces/{workspace}/proposals/{id}")),
        ),
        ("expires_at", json!(expires)),
    ] {
        result.insert(key.to_owned(), value);
    }
    ReadAnswer { result }
}

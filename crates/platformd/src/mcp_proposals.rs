// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What `propose_change` files into: the proposals of the platform's store.
//!
//! The call names the agent principal of a live MCP token. The arguments are the proposal and nothing else: who
//! proposes comes from the token, never from them. A person, a team or a service principal is refused (a person
//! makes the change itself), and so is an agent that is suspended or no longer admitted to the workspace; each
//! refusal writes the denial record before it answers. The proposal and its audit row are written in one workspace
//! transaction.
//!
//! The audit row is written with the audit writer `main` has; it moves to the shared writer of OP-1 when that lands.

use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_agent::api::FileProposal;
use krishiv_platform_catalog::proposals::events;
use krishiv_platform_catalog::proposals::propose::{Agent, ProposeError, propose};
use krishiv_platform_catalog::proposals::store::{Filed, ProposalRow};
use krishiv_platform_mcp::internal::BackendFuture;
use krishiv_platform_mcp::proposals::{McpProposals, ProposeRequest};
use krishiv_platform_mcp::reads::ReadAnswer;
use krishiv_platform_store::records::audit::{
    ActorKind, AuditRecord, Client, Object, Outcome, Party, PrincipalKind as AuditKind,
    RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::clock::Clock;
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
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for StoreProposals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreProposals").finish_non_exhaustive()
    }
}

impl StoreProposals {
    /// The tool over `store`, refusals counted by `clock`.
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    /// Writes the denial record of a refused filing in `tx`, or counts it when equal ones filled its minute, and
    /// commits. Answers the `403`, or `503` when the record cannot be written.
    async fn deny(
        &self,
        mut tx: TenantTx,
        request: &ProposeRequest,
        workspace: Uuid,
        (principal, kind): (&str, AuditKind),
    ) -> ApiError {
        let reason = ErrorCode::PermissionDenied.as_str();
        let workspace = WorkspaceId::from_uuid(workspace).to_string();
        let id = Uuid::new_v4();
        let mut audit = AuditRecord::new(
            id,
            RecordTable::Workspace,
            AUDIT_ACTION,
            Outcome::Denied {
                chain: None,
                reason_class: Some(reason),
            },
        );
        audit.principal = Some(Party {
            id: principal,
            name: request.principal.name.as_deref(),
            kind,
        });
        audit.actor = Some(Party {
            id: &request.client_id,
            name: None,
            kind: ActorKind::Agent,
        });
        audit.token_id = Some(&request.jti);
        audit.client = Some(Client::Mcp);
        audit.object = Some(Object {
            kind: "workspace",
            id: Some(&workspace),
            name: None,
        });
        let details = [("client_id", request.client_id.as_str())];
        audit.details = &details;
        let denial = Denial::Data {
            principal_id: principal,
            action: AUDIT_ACTION,
            object_id: &workspace,
            reason_class: reason,
        };
        let now = self.clock.now();
        let minute =
            Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now);
        let written = async {
            if count_denial(&mut tx, &denial, minute, id).await? == Verdict::Write {
                write_record(&mut tx, &audit).await?;
            }
            tx.commit().await
        };
        match written.await {
            Ok(()) => only_agents(),
            Err(e) => unavailable(e),
        }
    }

    async fn file(&self, request: &ProposeRequest) -> Result<ReadAnswer, ApiError> {
        let org = uuid_of::<OrgId>(&request.org_id).ok_or_else(ApiError::not_found)?;
        let workspace =
            uuid_of::<WorkspaceId>(&request.workspace_id).ok_or_else(ApiError::not_found)?;
        let Some((principal, _, canonical, kind)) = principal_row(&request.principal) else {
            return Err(only_agents());
        };
        if request.principal.kind != PrincipalKind::Agent {
            let tx = self
                .store
                .workspace(org, workspace)
                .await
                .map_err(unavailable)?;
            return Err(self.deny(tx, request, workspace, (&canonical, kind)).await);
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
        let filed = match propose(&mut tx, &agent, filed).await {
            Ok(filed) => filed,
            Err(ProposeError::NotAdmitted) => {
                return Err(self.deny(tx, request, workspace, (&canonical, kind)).await);
            }
            Err(e) => return Err(refused(e)),
        };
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
        "Only an agent of this workspace files a proposal; a person makes the change itself.",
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
        ProposeError::NotAnAgent | ProposeError::NotAdmitted => only_agents(),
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
        // The console's page for the proposal; its `{ws}` takes the workspace's id or name.
        ("url", json!(format!("/w/{workspace}/approvals/{id}"))),
        ("expires_at", json!(expires)),
    ] {
        result.insert(key.to_owned(), value);
    }
    ReadAnswer { result }
}

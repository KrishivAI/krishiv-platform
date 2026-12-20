// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backends of the MCP role's internal statement route (`POST /internal/v1/mcp/statements`, AO1-4)
//! over the store, mounted by `serve` on the program-internal socket.
//!
//! - [`StoreTokens`]: the live `mcp_token_ids` row (all of organization, workspace, `jti`, principal and OAuth
//!   client compared; live is a row whose `expires_at` is still ahead, a revoked token's row is deleted).
//! - [`StoreComputes`]: `resolve` finds the compute the address names, by id or by name, among the workspace's live
//!   computes. Setup stores the workspace's `default_mcp_compute_id` (`workspace_agent_settings`), but `resolve`
//!   does not read it yet (the MCP row's reader; no agent default is stored), so with none named it is
//!   `KRISHIV_MCP_NO_COMPUTE`.
//!   **Fail closed:** `may_run` refuses every caller until the decision the public statement routes ask (`RUN` on
//!   the compute, `crate::statement_access`) is composed here too, and `run` refuses with
//!   `KRISHIV_MCP_READ_ONLY_UNAVAILABLE` until `platformd` holds a program certificate and the engine has ON-E1's
//!   read-only session; no statement is ever run in a writable session.
//! - [`StoreAudit`]: one `mcp_statement.run` workspace record per statement: `succeeded` is `allowed` with
//!   `details.state = finished` (what `first_query` reads), `cancelled` is `allowed` with `details.state =
//!   cancelled`, `refused` is `denied`, `failed` is `failed` with its error class. Never the statement's text or
//!   a row. A `refused` statement is counted first (as `Denial::Data`: principal, action, compute, reason; a
//!   refusal before any compute resolved is keyed on the workspace, so that key's summary names the workspace as
//!   its object while the rows it sums name none): past the identical key's cap of 10 a minute, or the
//!   principal's 100, it is only counted and no record is written.

use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_catalog::names;
use krishiv_platform_mcp::StatementRequest;
use krishiv_platform_mcp::errors::read_only_unavailable;
use krishiv_platform_mcp::internal::{
    AUDIT_ACTION, BackendFuture, ComputeRef, McpTokenRows, StatementAudit, StatementBackends,
    StatementCaps, StatementComputes, StatementOutcome, StatementRecord, StatementRows, no_compute,
};
use krishiv_platform_store::Store;
use krishiv_platform_store::records::audit::{
    ActorKind, AuditRecord, Client, Object, Outcome, Party, PrincipalKind as AuditKind,
    RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::{
    ApiError, ErrorCode, OrgId, PersonId, PlatformId, PrincipalKind, PrincipalRef,
    ServicePrincipalId, WorkspaceId,
};
use uuid::Uuid;

/// The route's backends over `store`.
#[must_use]
pub fn backends(store: &Store) -> StatementBackends {
    StatementBackends::new(
        Arc::new(StoreTokens(store.clone())),
        Arc::new(StoreComputes(store.clone())),
        Arc::new(StoreAudit::new(store.clone(), Arc::new(SystemClock))),
    )
}

/// An organization or workspace id as the role names it: prefixed (`org_…`, `ws_…`) or a bare UUID.
fn uuid_of<I: PlatformId>(text: &str) -> Option<Uuid> {
    text.parse::<I>()
        .map(|id| id.as_uuid())
        .ok()
        .or_else(|| Uuid::parse_str(text).ok())
}

/// The tenant of `request`; `None` when either id is malformed.
fn tenant(request: &StatementRequest) -> Option<(Uuid, Uuid)> {
    Some((
        uuid_of::<OrgId>(&request.org_id)?,
        uuid_of::<WorkspaceId>(&request.workspace_id)?,
    ))
}

/// The principal's row id, its kind as `principals.kind` stores it and its canonical public id; `None` for a kind
/// that holds no MCP token (a team, an agent until G1) or an id that is not the kind's prefixed form. A bare UUID is
/// refused here, unlike the tenant's ids: the audit record and `first_query` compare the principal as `usr_…` /
/// `sp_…` text, so one person must never be written in two forms.
fn principal_row(principal: &PrincipalRef) -> Option<(Uuid, &'static str, String, AuditKind)> {
    match principal.kind {
        PrincipalKind::Person => {
            let id = principal.id.parse::<PersonId>().ok()?;
            Some((id.as_uuid(), "person", id.to_string(), AuditKind::Person))
        }
        PrincipalKind::ServicePrincipal => {
            let id = principal.id.parse::<ServicePrincipalId>().ok()?;
            Some((id.as_uuid(), "service", id.to_string(), AuditKind::Service))
        }
        PrincipalKind::Team | PrincipalKind::Agent => None,
    }
}

fn store_failed(e: impl Into<krishiv_platform_store::StoreError>) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The platform's store could not be read.",
    )
    .with_cause(krishiv_platform_api::store_cause(&e.into()))
}

/// [`McpTokenRows`] over `mcp_token_ids`.
#[derive(Debug, Clone)]
pub struct StoreTokens(pub Store);

impl McpTokenRows for StoreTokens {
    fn live<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, bool> {
        Box::pin(async move {
            let (Some((org, ws)), Some((principal, kind, _, _))) =
                (tenant(request), principal_row(&request.principal))
            else {
                return Ok(false);
            };
            let mut tx = self.0.workspace(org, ws).await.map_err(store_failed)?;
            // The principal's kind is compared too: a person's UUID named as a service principal is not live. A
            // principal that is no longer active has no live token either, whatever its rows say.
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM mcp_token_ids t \
                 JOIN principals p ON p.org_id = t.org_id AND p.id = t.principal_id \
                 WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.jti = $3 AND t.principal_id = $4 \
                   AND t.client_id = $5 AND t.expires_at > now() AND p.kind = $6 \
                   AND p.state = 'active')",
            )
            .bind(org)
            .bind(ws)
            .bind(&request.jti)
            .bind(principal)
            .bind(&request.client_id)
            .bind(kind)
            .fetch_one(&mut *tx)
            .await
            .map_err(store_failed)?;
            tx.commit().await.map_err(store_failed)?;
            Ok(live)
        })
    }
}

/// [`StatementComputes`] over the computes table, fail closed past `resolve` (see the module documentation).
#[derive(Debug, Clone)]
pub struct StoreComputes(pub Store);

impl StatementComputes for StoreComputes {
    fn resolve<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, ComputeRef> {
        Box::pin(async move {
            // No agent `default_compute_id` is stored, and the workspace's `default_mcp_compute_id` (set by setup)
            // is not read here yet: that reader is the MCP row's.
            let Some(named) = request.compute.as_deref() else {
                return Err(no_compute());
            };
            let Some((org, ws)) = tenant(request) else {
                return Err(ApiError::not_found());
            };
            // An id or a name: text that reads as a UUID is tried as an id first, then as a name, so a
            // compute named with a UUID's text (or 32 hex digits) can still be named.
            let by_id = Uuid::parse_str(named).ok();
            let mut tx = self.0.workspace(org, ws).await.map_err(store_failed)?;
            let found: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM computes \
                 WHERE org_id = $1 AND workspace_id = $2 AND deleted_at IS NULL \
                   AND (id = $3 OR name_key = $4) \
                 ORDER BY (id = $3) IS TRUE DESC LIMIT 1",
            )
            .bind(org)
            .bind(ws)
            .bind(by_id)
            .bind(names::name_key(named))
            .fetch_optional(&mut *tx)
            .await
            .map_err(store_failed)?;
            tx.commit().await.map_err(store_failed)?;
            found
                .map(|id| ComputeRef { id: id.to_string() })
                .ok_or_else(ApiError::not_found)
        })
    }

    fn may_run<'a>(
        &'a self,
        _principal: &'a PrincipalRef,
        _compute: &'a ComputeRef,
    ) -> BackendFuture<'a, ()> {
        // Refused until the decision the public routes ask (`RUN` on the compute) is composed here too (see the
        // module documentation); `run` refuses every statement before then anyway.
        Box::pin(async {
            Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "No access decision is configured on this server.",
            ))
        })
    }

    fn run<'a>(
        &'a self,
        _request: &'a StatementRequest,
        compute: &'a ComputeRef,
        _caps: StatementCaps,
    ) -> BackendFuture<'a, StatementRows> {
        Box::pin(async move {
            Err(read_only_unavailable(&compute.id)
                .with_cause("no program certificate is configured for the members' engines"))
        })
    }
}

/// [`StatementAudit`] over the workspace's audit records; a refusal is counted in `clock`'s minute
/// (`count_denial` takes the caller's clock).
#[derive(Debug, Clone)]
pub struct StoreAudit {
    store: Store,
    clock: Arc<dyn Clock>,
}

impl StoreAudit {
    /// The records of `store`, refusals counted by `clock` ([`SystemClock`] in `serve`; a test pins it).
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    /// The start of `clock`'s current minute, the one a refusal is counted in.
    fn denial_minute(&self) -> Timestamp {
        let now = self.clock.now();
        Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now)
    }
}

/// The audit outcome and `details.state` of `record`. The outcome follows the route's `outcome_of`, which goes by
/// the answer's code: `KRISHIV_MCP_READ_ONLY_UNAVAILABLE` is `unavailable`, so it is recorded `failed` with its
/// class, not `denied`, although calls it a refusal: the statement was allowed and could not be run.
fn audit_outcome(record: &StatementRecord) -> (Outcome<'_>, Option<&'static str>) {
    let reason = record.reason_class.as_deref();
    match record.outcome {
        StatementOutcome::Succeeded => (Outcome::Allowed, Some("finished")),
        StatementOutcome::Cancelled => (Outcome::Allowed, Some("cancelled")),
        StatementOutcome::Refused => (
            Outcome::Denied {
                chain: None,
                // The key's default too, so a swept summary and the rows it sums name one reason.
                reason_class: Some(reason.unwrap_or(ErrorCode::PermissionDenied.as_str())),
            },
            None,
        ),
        StatementOutcome::Failed => (
            Outcome::Failed {
                reason_class: reason.unwrap_or("internal"),
            },
            None,
        ),
    }
}

impl StatementAudit for StoreAudit {
    fn record(&self, record: StatementRecord) -> BackendFuture<'_, ()> {
        Box::pin(async move {
            let Some((org, ws)) = tenant_of(&record) else {
                return Err(ApiError::new(
                    ErrorCode::InvalidRequest,
                    "The statement names a malformed organization or workspace.",
                ));
            };
            // The canonical id the token check used, never the request's text (finding 1). A team or an agent holds
            // no MCP token, so no statement of one passes the check and no record of one is made.
            let Some((_, _, principal_id, kind)) = principal_row(&record.principal) else {
                return Err(ApiError::new(
                    ErrorCode::InvalidRequest,
                    "Only a person or a service principal runs MCP statements.",
                ));
            };
            let (outcome, state) = audit_outcome(&record);
            let mut details: Vec<(&str, &str)> = vec![("client_id", &record.client_id)];
            if let Some(state) = state {
                details.push(("state", state));
            }
            let id = Uuid::new_v4();
            let mut audit = AuditRecord::new(id, RecordTable::Workspace, AUDIT_ACTION, outcome);
            audit.principal = Some(Party {
                id: &principal_id,
                name: record.principal.name.as_deref(),
                kind,
            });
            audit.actor = Some(Party {
                id: &record.client_id,
                name: None,
                kind: ActorKind::Agent,
            });
            audit.token_id = Some(&record.jti);
            audit.client = Some(Client::Mcp);
            audit.object = record.compute_id.as_deref().map(|id| Object {
                kind: "compute",
                id: Some(id),
                name: None,
            });
            audit.privilege = Some("RUN");
            audit.details = &details;
            audit.compute_id = record.compute_id.as_deref();
            audit.query_id = record.query_id.as_deref();
            let mut tx = self.store.workspace(org, ws).await.map_err(store_failed)?;
            if let Outcome::Denied { reason_class, .. } = outcome {
                // The canonical workspace id, never the request's text, so both spellings share one key.
                let workspace = WorkspaceId::from_uuid(ws).to_string();
                let denial = Denial::Data {
                    principal_id: &principal_id,
                    action: AUDIT_ACTION,
                    object_id: record.compute_id.as_deref().unwrap_or(&workspace),
                    reason_class: reason_class.unwrap_or(ErrorCode::PermissionDenied.as_str()),
                };
                if count_denial(&mut tx, &denial, self.denial_minute(), id)
                    .await
                    .map_err(store_failed)?
                    == Verdict::CountOnly
                {
                    tx.commit().await.map_err(store_failed)?;
                    return Ok(());
                }
            }
            write_record(&mut tx, &audit).await.map_err(store_failed)?;
            tx.commit().await.map_err(store_failed)?;
            Ok(())
        })
    }
}

fn tenant_of(record: &StatementRecord) -> Option<(Uuid, Uuid)> {
    Some((
        uuid_of::<OrgId>(&record.org_id)?,
        uuid_of::<WorkspaceId>(&record.workspace_id)?,
    ))
}

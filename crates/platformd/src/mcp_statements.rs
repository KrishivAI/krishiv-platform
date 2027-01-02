// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backends of the MCP role's internal statement route (`POST /internal/v1/mcp/statements`, AO1-4)
//! over the store, mounted by `serve` on the program-internal socket.
//!
//! - [`StoreTokens`]: the live `mcp_token_ids` row (all of organization, workspace, `jti`, principal and OAuth
//!   client compared; live is a row whose `expires_at` is still ahead, a revoked token's row is deleted).
//! - [`StoreComputes`]: persons and agents; every other kind of principal is refused before a compute is looked up.
//!   `resolve` finds the compute the address names, by id or by name, among the workspace's live computes; with none
//!   named, the agent's own default there (`agent_workspace_limits`), then the workspace's `default_mcp_compute_id`
//!   (`workspace_agent_settings`), else `KRISHIV_MCP_NO_COMPUTE`.
//!   `may_run` is the decision the public statement routes ask (`RUN` on the compute, `crate::statement_access`),
//!   without its record: [`StoreAudit`]'s carries the chain. A default compute the principal may not see is a
//!   `404` that says it is a default, without its name. `run` is the computes crate's read-only runner
//!   ([`run_read_only`]). **Fail closed:** an engine that does not confirm the read-only session runs nothing
//!   (`KRISHIV_MCP_READ_ONLY_UNAVAILABLE`); no statement is ever run in a writable session.
//! - [`StoreAudit`]: one `mcp_statement.run` workspace record per statement: `succeeded` is `allowed` with
//!   `details.state = finished` (what `first_query` reads), `cancelled` is `allowed` with `details.state =
//!   cancelled`, `refused` is `denied`, `failed` is `failed` with its error class. Never the statement's text or
//!   a row. A `refused` statement is counted first (as `Denial::Data`: principal, action, compute, reason; a
//!   refusal before any compute resolved is keyed on the workspace, so that key's summary names the workspace as
//!   its object while the rows it sums name none): past the identical key's cap of 10 a minute, or the
//!   principal's 100, it is only counted and no record is written.

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::onboarding::announce;
use krishiv_platform_catalog::names;
use krishiv_platform_computes::statement_api::{
    AgentCall, McpRefused, McpStatement, ReadFor, RunDecision, StatementApi, StatementEngine,
    TYPE_NOT_SHOWN, is_one_query, run_read_only,
};
use krishiv_platform_computes::statements::{OUTCOME_UNKNOWN, OUTCOME_UNKNOWN_MESSAGE};
use krishiv_platform_mcp::errors::{
    compute_starting, invalid_argument, read_only_unavailable, statement_not_allowed,
};
use krishiv_platform_mcp::internal::{
    AUDIT_ACTION, BackendFuture, ComputeRef, McpTokenRows, StatementAudit, StatementBackends,
    StatementCaps, StatementComputes, StatementOutcome, StatementRecord, StatementRows, no_compute,
};
use krishiv_platform_mcp::{
    ActivityRequest, ActivityWritten, McpActivity, StatementForm, StatementRequest,
};
use krishiv_platform_store::Store;
use krishiv_platform_store::onboarding::{PersonStep, turns_done};
use krishiv_platform_store::records::activity::write_activity;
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
use serde::Deserialize as _;
use serde_json::Value;
use uuid::Uuid;

use crate::statement_access::{DESCRIBE_TABLE, DecisionStatements, EXPLAIN};

/// The route's backends over `store`, running on `engine` (`serve`'s, the public statement routes' too).
#[must_use]
pub fn backends(store: &Store, engine: Arc<dyn StatementEngine>) -> StatementBackends {
    StatementBackends::new(
        Arc::new(StoreTokens(store.clone())),
        Arc::new(StoreComputes::new(store.clone(), engine)),
        Arc::new(StoreAudit::new(store.clone(), Arc::new(SystemClock))),
    )
    .with_activity(Arc::new(StoreActivity(store.clone())))
}

/// [`McpActivity`] over `agent_activity`.
struct StoreActivity(Store);

impl McpActivity for StoreActivity {
    fn write<'a>(&'a self, request: &'a ActivityRequest) -> BackendFuture<'a, ActivityWritten> {
        Box::pin(async move {
            let (Some(org), Some(ws)) = (
                uuid_of::<OrgId>(&request.org_id),
                uuid_of::<WorkspaceId>(&request.workspace_id),
            ) else {
                return Err(ApiError::unprocessable(
                    "`org_id` or `workspace_id` is not an id.",
                ));
            };
            let rows = Value::Array(request.rows.clone());
            let mut ids = Vec::with_capacity(request.rows.len());
            let mut kinds = Vec::with_capacity(request.rows.len());
            for row in &request.rows {
                let principal = row
                    .get("principal")
                    .and_then(|p| PrincipalRef::deserialize(p).ok());
                // An agent holds no statement, so `principal_row` leaves it out, but its calls are recorded.
                let found = principal.as_ref().and_then(|p| match p.kind {
                    PrincipalKind::Agent => {
                        let id = p.id.parse::<ServicePrincipalId>().ok()?;
                        Some((id.as_uuid(), "agent"))
                    }
                    _ => principal_row(p).map(|(id, kind, _, _)| (id, kind)),
                });
                let Some((id, kind)) = found else {
                    return Err(ApiError::unprocessable("A row has no principal."));
                };
                ids.push(id);
                kinds.push(kind);
            }
            let mut tx = self.0.workspace(org, ws).await.map_err(store_failed)?;
            // The role serves every workspace, so what ties a row to this one is checked here: the workspace is
            // the organization's (the table's foreign key) and each principal is too. A principal who has since
            // lost access keeps its row in `principals`, so a late delivery still lands.
            let strangers: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM unnest($2::uuid[], $3::text[]) AS r(id, kind) \
                 WHERE NOT EXISTS (SELECT 1 FROM principals p \
                   WHERE p.org_id = $1 AND p.id = r.id AND p.kind = r.kind)",
            )
            .bind(org)
            .bind(&ids)
            .bind(&kinds)
            .fetch_one(&mut *tx)
            .await
            .map_err(store_failed)?;
            if strangers > 0 {
                return Err(ApiError::unprocessable(
                    "A row's principal is not the organization's.",
                ));
            }
            let written = write_activity(&mut tx, org, ws, &rows)
                .await
                .map_err(|e| activity_failed(e, &request.rows, Timestamp::now()))?;
            tx.commit().await.map_err(store_failed)?;
            Ok(ActivityWritten { written })
        })
    }
}

/// An organization or workspace id as the role names it: prefixed (`org_…`, `ws_…`) or a bare UUID.
pub(crate) fn uuid_of<I: PlatformId>(text: &str) -> Option<Uuid> {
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
/// that holds no MCP token (a team) or an id that is not the kind's prefixed form. A bare UUID is
/// refused here, unlike the tenant's ids: the audit record and `first_query` compare the principal as `usr_…` /
/// `sp_…` text, so one person must never be written in two forms.
pub(crate) fn principal_row(
    principal: &PrincipalRef,
) -> Option<(Uuid, &'static str, String, AuditKind)> {
    match principal.kind {
        PrincipalKind::Person => {
            let id = principal.id.parse::<PersonId>().ok()?;
            Some((id.as_uuid(), "person", id.to_string(), AuditKind::Person))
        }
        PrincipalKind::ServicePrincipal => {
            let id = principal.id.parse::<ServicePrincipalId>().ok()?;
            Some((id.as_uuid(), "service", id.to_string(), AuditKind::Service))
        }
        // An agent's id is a service principal's (`sp_…`); its row is of the kind `agent`, which is also its audit kind.
        PrincipalKind::Agent => {
            let id = principal.id.parse::<ServicePrincipalId>().ok()?;
            Some((id.as_uuid(), "agent", id.to_string(), AuditKind::Agent))
        }
        PrincipalKind::Team => None,
    }
}

fn store_failed(e: impl Into<krishiv_platform_store::StoreError>) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The platform's store could not be read.",
    )
    .with_cause(krishiv_platform_api::store_cause(&e.into()))
}

/// `records_partition_ensure()` makes the days from 8 before today on, so a day that ended this long ago and has no
/// partition (its retention dropped it) never gets one again.
const NEVER_MADE_AGAIN: SignedDuration = SignedDuration::from_hours(9 * 24);

/// [`write_failed`] for activity rows: a missing day partition is `422` too when one of `rows` is so old that the day is
/// never made again. The spool then sends the rows one at a time and sets aside only those the table refuses.
fn activity_failed(
    e: krishiv_platform_store::StoreError,
    rows: &[Value],
    now: Timestamp,
) -> ApiError {
    // PostgreSQL answers a missing partition as a `check_violation` that names no constraint.
    if let krishiv_platform_store::StoreError::Database(sqlx::Error::Database(db)) = &e
        && db.code().as_deref() == Some("23514")
        && db.constraint().is_none()
        && rows.iter().any(|row| never_gets_a_partition(row, now))
    {
        return ApiError::unprocessable("A row is older than the records kept.")
            .with_cause(krishiv_platform_api::store_cause(&e));
    }
    write_failed(e)
}

/// Whether `row`'s `event_time` is at least [`NEVER_MADE_AGAIN`] before `now`.
fn never_gets_a_partition(row: &Value, now: Timestamp) -> bool {
    row.get("event_time")
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<Timestamp>().ok())
        .is_some_and(|time| now.duration_since(time) >= NEVER_MADE_AGAIN)
}

/// A batch the table will never take (it breaks a constraint or holds a value of the wrong shape) is `422`, which
/// the role's spool sets aside; anything else is retried. A missing day partition names no constraint, so it is
/// retried too.
fn write_failed(e: krishiv_platform_store::StoreError) -> ApiError {
    if let krishiv_platform_store::StoreError::Database(sqlx::Error::Database(db)) = &e
        && let Some(code) = db.code()
        && (code.starts_with("22")
            || code == "23502"
            || (code.starts_with("23") && db.constraint().is_some()))
    {
        return ApiError::unprocessable("A row cannot be written.")
            .with_cause(krishiv_platform_api::store_cause(&e));
    }
    store_failed(e)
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

/// [`StatementComputes`] over the computes table and the statement runner (see the module documentation).
#[derive(Debug, Clone)]
pub struct StoreComputes {
    store: Store,
    access: DecisionStatements,
    statements: StatementApi,
}

impl StoreComputes {
    /// Over `store`, running on `engine`.
    #[must_use]
    pub fn new(store: Store, engine: Arc<dyn StatementEngine>) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let access = DecisionStatements::new(store.clone(), Arc::clone(&clock));
        let statements = StatementApi::new(store.clone(), Arc::new(access.clone()), engine, clock);
        Self {
            store,
            access,
            statements,
        }
    }
}

/// The person or the agent `request` runs as. A service principal is refused: what one may run through
/// `run_query` is not decided yet.
fn runs_as(request: &StatementRequest) -> Result<Uuid, ApiError> {
    match principal_row(&request.principal) {
        Some((id, _, _, AuditKind::Person | AuditKind::Agent)) => Ok(id),
        _ => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "`run_query` runs for a person or an agent only on this server.",
        )),
    }
}

/// The client id of the agent that calls for a person; `None` when an agent calls for itself, which the member
/// takes over Spark Connect only.
fn agent_of(request: &StatementRequest) -> Option<String> {
    match principal_row(&request.principal) {
        Some((_, _, _, AuditKind::Person)) => Some(request.client_id.clone()),
        _ => None,
    }
}

/// The tool whose call a statement of this `form` answers.
const fn tool_of(form: Option<StatementForm>) -> &'static str {
    match form {
        None => "run_query",
        Some(StatementForm::Explain) => EXPLAIN,
        Some(StatementForm::ExplainAnalyze) => "explain_analyze",
        Some(StatementForm::Sample) => DESCRIBE_TABLE,
    }
}

/// The live compute `named` (an id or a name) of the workspace.
async fn named_compute(
    store: &Store,
    org: Uuid,
    ws: Uuid,
    named: &str,
) -> Result<Option<Uuid>, ApiError> {
    // An id or a name: text that reads as a UUID is tried as an id first, then as a name, so a
    // compute named with a UUID's text (or 32 hex digits) can still be named.
    let by_id = Uuid::parse_str(named).ok();
    let mut tx = store.workspace(org, ws).await.map_err(store_failed)?;
    let found = sqlx::query_scalar(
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
    Ok(found)
}

/// The live compute `principal`'s statements run on when the address names none: an agent's own default, then the
/// workspace's.
async fn default_compute(
    store: &Store,
    org: Uuid,
    ws: Uuid,
    principal: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    let mut tx = store.workspace(org, ws).await.map_err(store_failed)?;
    let found = sqlx::query_scalar(
        "SELECT c.id FROM ( \
             SELECT 0 AS place, default_compute_id AS id FROM agent_workspace_limits \
             WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3 \
             UNION ALL \
             SELECT 1, default_mcp_compute_id FROM workspace_agent_settings \
             WHERE org_id = $1 AND workspace_id = $2) d \
         JOIN computes c ON c.org_id = $1 AND c.workspace_id = $2 AND c.id = d.id AND c.deleted_at IS NULL \
         ORDER BY d.place LIMIT 1",
    )
    .bind(org)
    .bind(ws)
    .bind(principal)
    .fetch_optional(&mut *tx)
    .await
    .map_err(store_failed)?;
    tx.commit().await.map_err(store_failed)?;
    Ok(found)
}

/// The route's answer for a statement the runner refused or that failed.
fn refused(refused: McpRefused, compute: &ComputeRef) -> ApiError {
    match refused {
        // Only an analysis is refused for a compute that serves nothing now; a tool call waits for its start.
        McpRefused::Starting | McpRefused::NotServing => compute_starting(),
        McpRefused::NotReadOnly => read_only_unavailable(&compute.id),
        McpRefused::NotAllowed(failure) => statement_not_allowed(&failure.message),
        // `conflict`, as the console's result read of a failed statement: the record says `failed`, not `refused`.
        McpRefused::Engine(failure) => {
            let sqlstate = failure.sqlstate.map(|s| s.as_str().to_owned());
            ApiError::new(
                ErrorCode::Conflict,
                format!("The statement failed: {}", failure.message),
            )
            .with_class(failure.class, sqlstate)
        }
        McpRefused::NotShown(what) => ApiError::new(
            ErrorCode::Conflict,
            format!("`run_query` cannot show this result: {what}. Cast the column to a string."),
        )
        .with_class(TYPE_NOT_SHOWN, None),
        McpRefused::Api(error) => *error,
        McpRefused::NoAnswer(cause) => {
            ApiError::new(ErrorCode::Unavailable, OUTCOME_UNKNOWN_MESSAGE)
                .with_class(OUTCOME_UNKNOWN, None)
                .with_cause(cause)
        }
    }
}

/// The ids a resolved request and its compute carry.
fn ids(request: &StatementRequest, compute: &ComputeRef) -> Result<(Uuid, Uuid, Uuid), ApiError> {
    let (org, ws) = tenant(request).ok_or_else(ApiError::not_found)?;
    let compute = Uuid::parse_str(&compute.id).map_err(|_| ApiError::not_found())?;
    Ok((org, ws, compute))
}

impl StatementComputes for StoreComputes {
    fn resolve<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, ComputeRef> {
        Box::pin(async move {
            // First, so a principal that may run nothing here learns no compute's name.
            let principal = runs_as(request)?;
            let (org, ws) = tenant(request).ok_or_else(ApiError::not_found)?;
            let found = match request.compute.as_deref() {
                Some(named) => named_compute(&self.store, org, ws, named)
                    .await?
                    .ok_or_else(ApiError::not_found)?,
                None => default_compute(&self.store, org, ws, principal)
                    .await?
                    .ok_or_else(no_compute)?,
            };
            Ok(ComputeRef {
                id: found.to_string(),
            })
        })
    }

    fn may_run<'a>(
        &'a self,
        request: &'a StatementRequest,
        compute: &'a ComputeRef,
    ) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            let principal = runs_as(request)?;
            let (org, ws, id) = ids(request, compute)?;
            match self
                .access
                .decide_unrecorded(org, principal, ws, id)
                .await?
            {
                RunDecision::Allowed { .. } => Ok(()),
                RunDecision::Denied { chain } => Err(ApiError::permission_denied(
                    "You do not have the privilege RUN on this compute.",
                    chain,
                )),
                RunDecision::Hidden if request.compute.is_none() => Err(ApiError::new(
                    ErrorCode::NotFound,
                    "You have no access to the default MCP compute here. Add `/c/<compute>` to the MCP address to \
                     name another; a workspace admin can change the default.",
                )),
                RunDecision::Hidden => Err(ApiError::not_found()),
            }
        })
    }

    fn run<'a>(
        &'a self,
        request: &'a StatementRequest,
        compute: &'a ComputeRef,
        caps: StatementCaps,
    ) -> BackendFuture<'a, StatementRows> {
        Box::pin(async move {
            let principal = runs_as(request)?;
            let (org_id, workspace_id, compute_id) = ids(request, compute)?;
            let text = engine_text(request)?;
            let statement = McpStatement {
                org_id,
                workspace_id,
                principal,
                read_for: ReadFor::Tool {
                    call: AgentCall {
                        jti: request.jti.clone(),
                        client_id: request.client_id.clone(),
                        tool: tool_of(request.form),
                    },
                    actor: agent_of(request),
                },
                compute_id,
                text,
                outside: self.access.outside_of(org_id).await?,
                max_rows: u32::try_from(caps.max_rows).unwrap_or(u32::MAX),
                max_bytes: caps.max_bytes,
                time: Duration::try_from_secs_f64(caps.max_seconds).unwrap_or_default(),
            };
            let rows = run_read_only(&self.statements, statement)
                .await
                .map_err(|e| refused(e, compute))?;
            Ok(StatementRows {
                query_id: rows.query_id.to_string(),
                columns: rows.columns,
                rows: rows.rows,
                more: rows.more,
                bytes_cut: rows.bytes_cut,
                timed_out: rows.timed_out,
            })
        })
    }
}

/// The statement the engine gets. A plan's words are put before one query only: `explain` with `ANALYZE SELECT …`
/// would otherwise run what it says it only explains.
fn engine_text(request: &StatementRequest) -> Result<String, ApiError> {
    let prefix = match request.form {
        None | Some(StatementForm::Sample) => return Ok(request.sql.clone()),
        Some(StatementForm::Explain) => "EXPLAIN",
        Some(StatementForm::ExplainAnalyze) => "EXPLAIN ANALYZE",
    };
    if !is_one_query(&request.sql) {
        return Err(invalid_argument("`sql` must be one query".to_owned()));
    }
    Ok(format!("{prefix} {}", request.sql))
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

/// The audit outcome and `details.state` of `record`, a refusal's with `chain`, the decision's as JSON text.
/// The outcome follows the route's `outcome_of`, which goes by the answer's code:
/// `KRISHIV_MCP_READ_ONLY_UNAVAILABLE` is `unavailable`, so it is recorded `failed` with its class, not `denied`:
/// the statement was allowed and could not be run.
fn audit_outcome<'a>(
    record: &'a StatementRecord,
    chain: Option<&'a str>,
) -> (Outcome<'a>, Option<&'static str>) {
    let reason = record.reason_class.as_deref();
    match record.outcome {
        StatementOutcome::Succeeded => (Outcome::Allowed, Some("finished")),
        StatementOutcome::Cancelled => (Outcome::Allowed, Some("cancelled")),
        StatementOutcome::Refused => (
            Outcome::Denied {
                chain,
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
            // The canonical id the token check used, never the request's text (finding 1). A team holds no MCP
            // token, so no statement of one passes the check and no record of one is made.
            let Some((_, _, principal_id, kind)) = principal_row(&record.principal) else {
                return Err(ApiError::new(
                    ErrorCode::InvalidRequest,
                    "Only a person, an agent or a service principal runs MCP statements.",
                ));
            };
            let chain = record.chain.as_ref().map(serde_json::Value::to_string);
            let (outcome, state) = audit_outcome(&record, chain.as_deref());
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
            let first = match first_query_of(kind, &principal_id, state) {
                Some(person) => turns_done(&mut tx, &principal_id, PersonStep::FirstQuery)
                    .await
                    .map_err(store_failed)?
                    .then_some(person),
                None => None,
            };
            write_record(&mut tx, &audit).await.map_err(store_failed)?;
            if let Some(person) = first {
                announce(&mut tx, ws, person).await.map_err(store_failed)?;
            }
            tx.commit().await.map_err(store_failed)?;
            Ok(())
        })
    }
}

/// The person whose `first_query` setup step a statement's record may turn: a person's finished statement only.
fn first_query_of(kind: AuditKind, principal_id: &str, state: Option<&str>) -> Option<Uuid> {
    (matches!(kind, AuditKind::Person) && state == Some("finished"))
        .then(|| uuid_of::<PersonId>(principal_id))
        .flatten()
}

fn tenant_of(record: &StatementRecord) -> Option<(Uuid, Uuid)> {
    Some((
        uuid_of::<OrgId>(&record.org_id)?,
        uuid_of::<WorkspaceId>(&record.workspace_id)?,
    ))
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::json;

    use krishiv_platform_mcp::{StatementForm, StatementRequest};
    use krishiv_platform_types::{PrincipalKind, PrincipalRef};

    use super::{engine_text, never_gets_a_partition};

    #[test]
    fn explain_prefixes_one_query_and_refuses_the_rest() {
        let mut request = StatementRequest {
            org_id: "org_1".into(),
            workspace_id: "ws_1".into(),
            principal: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: "agt_1".into(),
                name: None,
            },
            client_id: "c".into(),
            jti: "j".into(),
            compute: None,
            sql: "SELECT 1".into(),
            max_rows: None,
            max_bytes: None,
            max_seconds: None,
            allow_heavy: false,
            form: None,
        };
        for (form, sent) in [
            (None, "SELECT 1"),
            (Some(StatementForm::Sample), "SELECT 1"),
            (Some(StatementForm::Explain), "EXPLAIN SELECT 1"),
            (
                Some(StatementForm::ExplainAnalyze),
                "EXPLAIN ANALYZE SELECT 1",
            ),
        ] {
            request.form = form;
            assert_eq!(
                engine_text(&request).ok().as_deref(),
                Some(sent),
                "{form:?}"
            );
        }
        for sql in ["ANALYZE SELECT 1", "DELETE FROM t", "SELECT 1; SELECT 2"] {
            request.sql = sql.into();
            request.form = Some(StatementForm::Explain);
            assert!(engine_text(&request).is_err(), "{sql}");
        }
    }

    #[test]
    fn only_a_day_nine_days_back_is_never_made_again() -> Result<(), jiff::Error> {
        let now: Timestamp = "2026-12-26T12:00:00Z".parse()?;
        for (event_time, never) in [
            (json!("2026-12-17T12:00:00Z"), true),
            (json!("2026-12-17T12:00:01Z"), false),
            (json!("2026-12-26T11:00:00Z"), false),
            (json!("2027-01-30T00:00:00Z"), false),
            (json!("yesterday"), false),
            (json!(null), false),
        ] {
            let row = json!({ "event_time": event_time });
            assert_eq!(never_gets_a_partition(&row, now), never, "{row}");
        }
        Ok(())
    }
}

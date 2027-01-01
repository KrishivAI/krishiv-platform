// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an agent may use in a workspace, and the workspace's settings for agents and MCP: the statements, the entries
//! and what each one answers.
//!
//! - **The whole state.** A `PUT` replaces everything: a field left out is not set. With no row the state is the
//!   defaults at version 0, so `If-Match: "0"` is "nobody has set anything yet".
//! - **Three levels.** An agent's own number, else the workspace's default, else the platform's
//!   ([`Limits::PLATFORM`]). The answer has the agent's own and what is in force.
//! - **Who.** A workspace admin changes both and reads the settings. The agent's limits are also read by its owner and
//!   an organization admin; anyone else gets the `404` of an agent that is not there.
//! - **Locks.** An agent's row in `principals`, then the compute named as a default, then the limits' row: a delete of
//!   that compute takes the last two in the same order, so a deleted compute is never left as a default.
//! - **An agent that left** has no limits here, though its row stays until its last token has ended.

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::header::IF_MATCH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_agent::api::{
    AgentLimits, AgentLimitsAnswer, AgentSettings, AgentSettingsAnswer, McpDataTools,
};
use krishiv_platform_agent::limits::{BudgetPeriod, Limits, LimitsError};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, ETag, HttpError, IfMatch, Method, MountError, RouteEntry,
    VersionField,
};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::records::audit::{Change, Object};
use krishiv_platform_types::{
    ApiError, ComputeId, FieldProblem, PlatformId as _, ServicePrincipalId, WorkspaceId,
};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::agent;
use crate::agent_routes::{Peer, in_workspace, not_found, object, two_ids, workspace_id};
use crate::authn::Signed;
use crate::common::{WS_ADMIN, WS_USE};
use crate::own::{Context, may_change, signed};
use crate::routes::{AuthApi, commit, internal, store_failure};

/// `GET /api/v1/w/{ws}/agents/{agent}/limits`.
pub static AGENT_LIMITS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/agents/{agent}/limits",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_agent_limits",
    summary: "What an agent may use in the workspace: its own limits and those in force. For a workspace admin, the \
              agent's owner and an organization admin.",
    request: None,
    answers: &[Answer::json(
        200,
        "The agent's limits.",
        schema::<AgentLimitsAnswer>,
    )],
});

/// `PUT /api/v1/w/{ws}/agents/{agent}/limits`.
pub static AGENT_LIMITS_UPDATE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/agents/{agent}/limits",
    WS_ADMIN,
    Audit::Action("agent_limits.update"),
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_agent_limits",
    summary: "Sets everything an agent may use in the workspace. A limit left out is the workspace's default.",
    request: Some(schema::<AgentLimits>),
    answers: &[Answer::json(
        200,
        "The agent's limits as they are now.",
        schema::<AgentLimitsAnswer>,
    )],
});

/// `GET /api/v1/w/{ws}/settings/agents`.
pub static AGENT_SETTINGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/settings/agents",
    WS_ADMIN,
    Audit::ReadNotRecorded,
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_agent_settings",
    summary: "The workspace's settings for agents and MCP.",
    request: None,
    answers: &[Answer::json(
        200,
        "The settings.",
        schema::<AgentSettingsAnswer>,
    )],
});

/// `PUT /api/v1/w/{ws}/settings/agents`.
pub static AGENT_SETTINGS_UPDATE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/settings/agents",
    WS_ADMIN,
    Audit::Action("agent_settings.update"),
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_agent_settings",
    summary: "Sets all of the workspace's settings for agents and MCP. A limit left out is the platform's default.",
    request: Some(schema::<AgentSettings>),
    answers: &[Answer::json(
        200,
        "The settings as they are now.",
        schema::<AgentSettingsAnswer>,
    )],
});

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &AGENT_LIMITS,
        &AGENT_LIMITS_UPDATE,
        &AGENT_SETTINGS,
        &AGENT_SETTINGS_UPDATE,
    ]
}

/// Mounts [`entries`]; the router needs what [`crate::agent_routes::mount`] does.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&AGENT_LIMITS, get_limits)?
        .mount(&AGENT_LIMITS_UPDATE, put_limits)?
        .mount(&AGENT_SETTINGS, get_settings)?
        .mount(&AGENT_SETTINGS_UPDATE, put_settings)
}

/// The twelve columns of [`Limits`], which both tables have.
macro_rules! limit_columns {
    () => {
        "max_concurrent, max_queued, per_query_memory_bytes, agent_memory_bytes, scan_budget_bytes, \
         scan_budget_period, max_scan_bytes, max_query_seconds, max_result_rows, max_result_bytes, \
         tool_calls_per_minute, max_calls_at_once"
    };
}

#[derive(sqlx::FromRow)]
struct LimitsRow {
    max_concurrent: Option<i64>,
    max_queued: Option<i64>,
    per_query_memory_bytes: Option<i64>,
    agent_memory_bytes: Option<i64>,
    scan_budget_bytes: Option<i64>,
    scan_budget_period: Option<String>,
    max_scan_bytes: Option<i64>,
    max_query_seconds: Option<i64>,
    max_result_rows: Option<i64>,
    max_result_bytes: Option<i64>,
    tool_calls_per_minute: Option<i64>,
    max_calls_at_once: Option<i64>,
}

/// A number the table's checks keep from being negative.
fn read(value: Option<i64>) -> Option<u64> {
    value.map(i64::unsigned_abs)
}

/// A number as its column holds it. The state was checked, so it fits.
fn write(value: Option<u64>) -> Option<i64> {
    value.map(|v| i64::try_from(v).unwrap_or(i64::MAX))
}

/// A text column this version does not know, written by a newer one.
fn unknown(column: &str) -> StoreError {
    StoreError::Database(sqlx::Error::Decode(
        format!("`{column}` has a value this version does not know").into(),
    ))
}

const fn period(period: BudgetPeriod) -> &'static str {
    match period {
        BudgetPeriod::Hour => "hour",
        BudgetPeriod::Day => "day",
    }
}

const fn data_tools(tools: McpDataTools) -> &'static str {
    match tools {
        McpDataTools::On => "on",
        McpDataTools::MetadataOnly => "metadata_only",
        McpDataTools::Off => "off",
    }
}

impl TryFrom<LimitsRow> for Limits {
    type Error = StoreError;

    fn try_from(row: LimitsRow) -> Result<Self, StoreError> {
        Ok(Self {
            max_concurrent: read(row.max_concurrent),
            max_queued: read(row.max_queued),
            per_query_memory_bytes: read(row.per_query_memory_bytes),
            agent_memory_bytes: read(row.agent_memory_bytes),
            scan_budget_bytes: read(row.scan_budget_bytes),
            scan_budget_period: match row.scan_budget_period.as_deref() {
                None => None,
                Some("hour") => Some(BudgetPeriod::Hour),
                Some("day") => Some(BudgetPeriod::Day),
                Some(_) => return Err(unknown("scan_budget_period")),
            },
            max_scan_bytes: read(row.max_scan_bytes),
            max_query_seconds: read(row.max_query_seconds),
            max_result_rows: read(row.max_result_rows),
            max_result_bytes: read(row.max_result_bytes),
            tool_calls_per_minute: read(row.tool_calls_per_minute),
            max_calls_at_once: read(row.max_calls_at_once),
        })
    }
}

type Statement<'q> = sqlx::query::QueryScalar<'q, sqlx::Postgres, i64, sqlx::postgres::PgArguments>;

/// Binds the twelve values in the order of [`limit_columns`].
fn bind_limits<'q>(statement: Statement<'q>, limits: &Limits) -> Statement<'q> {
    statement
        .bind(write(limits.max_concurrent))
        .bind(write(limits.max_queued))
        .bind(write(limits.per_query_memory_bytes))
        .bind(write(limits.agent_memory_bytes))
        .bind(write(limits.scan_budget_bytes))
        .bind(limits.scan_budget_period.map(period))
        .bind(write(limits.max_scan_bytes))
        .bind(write(limits.max_query_seconds))
        .bind(write(limits.max_result_rows))
        .bind(write(limits.max_result_bytes))
        .bind(write(limits.tool_calls_per_minute))
        .bind(write(limits.max_calls_at_once))
}

#[derive(sqlx::FromRow)]
struct AgentRow {
    #[sqlx(flatten)]
    limits: LimitsRow,
    default_compute_id: Option<Uuid>,
    allow_trigger_run: bool,
    version: i64,
}

/// What was set for the agent, and its version: nothing at 0 with no row.
async fn own_limits(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    id: ServicePrincipalId,
) -> Result<(AgentLimits, i64), StoreError> {
    let row: Option<AgentRow> = sqlx::query_as(concat!(
        "SELECT ",
        limit_columns!(),
        ", default_compute_id, allow_trigger_run, version FROM agent_workspace_limits \
         WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3"
    ))
    .bind(org_id)
    .bind(ws)
    .bind(id.as_uuid())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        let none = AgentLimits {
            limits: Limits::default(),
            default_compute: None,
            allow_trigger_run: false,
        };
        return Ok((none, 0));
    };
    let own = AgentLimits {
        limits: row.limits.try_into()?,
        default_compute: row.default_compute_id.map(ComputeId::from_uuid),
        allow_trigger_run: row.allow_trigger_run,
    };
    Ok((own, row.version))
}

/// Writes `own` as the agent's; the new version. The caller holds the agent's principal, so no row appears meanwhile.
async fn set_own_limits(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    id: ServicePrincipalId,
    own: &AgentLimits,
    by: Uuid,
) -> Result<i64, StoreError> {
    let statement = sqlx::query_scalar(concat!(
        "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, set_by, default_compute_id, \
                                             allow_trigger_run, ",
        limit_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18) \
         ON CONFLICT (org_id, workspace_id, agent_id) DO UPDATE SET \
             set_by = EXCLUDED.set_by, default_compute_id = EXCLUDED.default_compute_id, \
             allow_trigger_run = EXCLUDED.allow_trigger_run, max_concurrent = EXCLUDED.max_concurrent, \
             max_queued = EXCLUDED.max_queued, per_query_memory_bytes = EXCLUDED.per_query_memory_bytes, \
             agent_memory_bytes = EXCLUDED.agent_memory_bytes, scan_budget_bytes = EXCLUDED.scan_budget_bytes, \
             scan_budget_period = EXCLUDED.scan_budget_period, max_scan_bytes = EXCLUDED.max_scan_bytes, \
             max_query_seconds = EXCLUDED.max_query_seconds, max_result_rows = EXCLUDED.max_result_rows, \
             max_result_bytes = EXCLUDED.max_result_bytes, \
             tool_calls_per_minute = EXCLUDED.tool_calls_per_minute, \
             max_calls_at_once = EXCLUDED.max_calls_at_once, \
             version = agent_workspace_limits.version + 1, updated_at = now() \
         RETURNING version"
    ))
    .bind(org_id)
    .bind(ws)
    .bind(id.as_uuid())
    .bind(by)
    .bind(own.default_compute.map(|c| c.as_uuid()))
    .bind(own.allow_trigger_run);
    Ok(bind_limits(statement, &own.limits)
        .fetch_one(&mut *conn)
        .await?)
}

#[derive(sqlx::FromRow)]
struct SettingsRow {
    #[sqlx(flatten)]
    defaults: LimitsRow,
    mcp_enabled: bool,
    mcp_data_tools: String,
    approval_expiry_seconds: i64,
    default_mcp_compute_id: Option<Uuid>,
    person_tool_calls_per_minute: Option<i64>,
    person_max_calls_at_once: Option<i64>,
    version: i64,
}

/// The workspace's settings and their version: the defaults at 0 with no row. A row is locked until the transaction
/// ends when they are read to `change` them.
async fn settings_of(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    change: bool,
) -> Result<(AgentSettings, i64), StoreError> {
    macro_rules! settings {
        ($lock:literal) => {
            concat!(
                "SELECT ",
                limit_columns!(),
                ", mcp_enabled, mcp_data_tools, approval_expiry_seconds, default_mcp_compute_id, \
                 person_tool_calls_per_minute, person_max_calls_at_once, version \
                 FROM workspace_agent_settings WHERE org_id = $1 AND workspace_id = $2",
                $lock
            )
        };
    }
    let statement = if change {
        settings!(" FOR UPDATE")
    } else {
        settings!("")
    };
    let row: Option<SettingsRow> = sqlx::query_as(statement)
        .bind(org_id)
        .bind(ws)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else {
        return Ok((AgentSettings::default(), 0));
    };
    let settings = AgentSettings {
        mcp_enabled: row.mcp_enabled,
        mcp_data_tools: match row.mcp_data_tools.as_str() {
            "on" => McpDataTools::On,
            "metadata_only" => McpDataTools::MetadataOnly,
            "off" => McpDataTools::Off,
            _ => return Err(unknown("mcp_data_tools")),
        },
        approval_expiry_seconds: row.approval_expiry_seconds.unsigned_abs(),
        default_mcp_compute: row.default_mcp_compute_id.map(ComputeId::from_uuid),
        defaults: row.defaults.try_into()?,
        person_tool_calls_per_minute: read(row.person_tool_calls_per_minute),
        person_max_calls_at_once: read(row.person_max_calls_at_once),
    };
    Ok((settings, row.version))
}

/// Writes `settings` over the version `current`, which the caller read and, when it is not 0, locked. `None`: it read
/// no row and somebody has made one since.
async fn set_settings(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    settings: &AgentSettings,
    current: i64,
) -> Result<Option<i64>, StoreError> {
    let statement = sqlx::query_scalar(concat!(
        "INSERT INTO workspace_agent_settings AS s (org_id, workspace_id, mcp_enabled, mcp_data_tools, \
             approval_expiry_seconds, default_mcp_compute_id, person_tool_calls_per_minute, \
             person_max_calls_at_once, ",
        limit_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET \
             mcp_enabled = EXCLUDED.mcp_enabled, mcp_data_tools = EXCLUDED.mcp_data_tools, \
             approval_expiry_seconds = EXCLUDED.approval_expiry_seconds, \
             default_mcp_compute_id = EXCLUDED.default_mcp_compute_id, \
             person_tool_calls_per_minute = EXCLUDED.person_tool_calls_per_minute, \
             person_max_calls_at_once = EXCLUDED.person_max_calls_at_once, \
             max_concurrent = EXCLUDED.max_concurrent, max_queued = EXCLUDED.max_queued, \
             per_query_memory_bytes = EXCLUDED.per_query_memory_bytes, \
             agent_memory_bytes = EXCLUDED.agent_memory_bytes, scan_budget_bytes = EXCLUDED.scan_budget_bytes, \
             scan_budget_period = EXCLUDED.scan_budget_period, max_scan_bytes = EXCLUDED.max_scan_bytes, \
             max_query_seconds = EXCLUDED.max_query_seconds, max_result_rows = EXCLUDED.max_result_rows, \
             max_result_bytes = EXCLUDED.max_result_bytes, \
             tool_calls_per_minute = EXCLUDED.tool_calls_per_minute, \
             max_calls_at_once = EXCLUDED.max_calls_at_once, \
             version = s.version + 1, set_at = now() \
         WHERE s.version = $9 \
         RETURNING s.version"
    ))
    .bind(org_id)
    .bind(ws)
    .bind(settings.mcp_enabled)
    .bind(data_tools(settings.mcp_data_tools))
    .bind(write(Some(settings.approval_expiry_seconds)))
    .bind(settings.default_mcp_compute.map(|c| c.as_uuid()))
    .bind(write(settings.person_tool_calls_per_minute))
    .bind(write(settings.person_max_calls_at_once))
    .bind(current);
    Ok(bind_limits(statement, &settings.defaults)
        .fetch_optional(&mut *conn)
        .await?)
}

/// Whether the agent is admitted to the workspace.
async fn is_admitted(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    id: ServicePrincipalId,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM role_bindings \
                        WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3)",
    )
    .bind(org_id)
    .bind(ws)
    .bind(id.as_uuid())
    .fetch_one(&mut *conn)
    .await?)
}

/// Whether `caller` is an admin of the workspace, as the access check decides it: by its own role, a person's
/// only while a member itself, or by the role of an active team it is in; never an agent.
async fn is_workspace_admin(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    caller: Uuid,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM role_bindings b \
                        JOIN principals p ON p.org_id = b.org_id AND p.id = $3 \
                        WHERE b.org_id = $1 AND b.workspace_id = $2 AND b.role = 'admin' \
                          AND p.kind <> 'agent' \
                          AND (b.principal_id IN (SELECT t.team_id FROM active_teams_of($3) t) \
                               OR (b.principal_id = $3 \
                                   AND (p.kind <> 'person' \
                                        OR EXISTS (SELECT 1 FROM workspace_members m \
                                                   WHERE m.org_id = b.org_id AND m.workspace_id = b.workspace_id \
                                                     AND m.principal_id = $3)))))",
    )
    .bind(org_id)
    .bind(ws)
    .bind(caller)
    .fetch_one(&mut *conn)
    .await?)
}

/// The workspace's running computes. None holds an agent's limits yet, so all of them are pending.
async fn pending_computes(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
) -> Result<Vec<ComputeId>, StoreError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM computes WHERE org_id = $1 AND workspace_id = $2 AND deleted_at IS NULL \
           AND desired_state = 'running' ORDER BY id",
    )
    .bind(org_id)
    .bind(ws)
    .fetch_all(&mut *conn)
    .await?;
    Ok(ids.into_iter().map(ComputeId::from_uuid).collect())
}

/// One field of the body at fault, as the answer.
fn invalid(field: String, problem: String) -> HttpError {
    HttpError(ApiError::invalid_fields(
        format!("`{field}` is not valid: {problem}"),
        vec![FieldProblem { field, problem }],
    ))
}

/// A number at fault; `within` is the object of the body that has the limits.
fn out_of_range(error: LimitsError, within: &str) -> HttpError {
    let name = match error {
        LimitsError::Zero(name) | LimitsError::TooLarge(name, _) => name,
        LimitsError::BudgetWithoutPeriod => "scan_budget_period",
    };
    let own = matches!(
        name,
        "approval_expiry_seconds" | "person_tool_calls_per_minute" | "person_max_calls_at_once"
    );
    let field = if own {
        name.to_owned()
    } else {
        format!("{within}.{name}")
    };
    invalid(field, format!("{error}."))
}

/// Holds the compute that `field` names, so that it is not deleted before the change commits.
async fn hold_default(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    field: &str,
    compute: Option<ComputeId>,
) -> Result<(), HttpError> {
    let Some(compute) = compute else {
        return Ok(());
    };
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL \
         FOR SHARE",
    )
    .bind(org_id)
    .bind(ws)
    .bind(compute.as_uuid())
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| store_failure(&StoreError::Database(e)))?;
    found.map(|_| ()).ok_or_else(|| {
        invalid(
            field.to_owned(),
            "This workspace has no such compute.".to_owned(),
        )
    })
}

/// Refuses a stale `If-Match`.
fn current(if_match: &IfMatch, version: i64) -> Result<(), HttpError> {
    if_match.check(tag(version)?.0)
}

fn tag(version: i64) -> Result<ETag, HttpError> {
    u64::try_from(version)
        .map(ETag)
        .map_err(|_| internal("the version of an agent setting is negative"))
}

/// Every value of a state by its field's path, joined by `_` as an audit field is one word, with nothing for one
/// that is not set.
fn fields(state: &impl Serialize) -> Result<Vec<(String, Option<String>)>, HttpError> {
    let state = serde_json::to_value(state).map_err(crate::routes::bad_json(
        "an agent setting cannot be written as JSON",
    ))?;
    let mut fields = Vec::new();
    flatten("", &state, &mut fields);
    Ok(fields)
}

fn flatten(path: &str, value: &Value, fields: &mut Vec<(String, Option<String>)>) {
    match value {
        Value::Object(object) => {
            for (name, value) in object {
                let path = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}_{name}")
                };
                flatten(&path, value, fields);
            }
        }
        Value::Null => fields.push((path.to_owned(), None)),
        Value::String(text) => fields.push((path.to_owned(), Some(text.clone()))),
        other => fields.push((path.to_owned(), Some(other.to_string()))),
    }
}

/// The fields that differ between two states of the same type.
fn changes<'a>(
    before: &'a [(String, Option<String>)],
    after: &'a [(String, Option<String>)],
) -> Vec<Change<'a>> {
    before
        .iter()
        .zip(after)
        .filter(|((_, before), (_, after))| before != after)
        .map(|((field, before), (_, after))| Change {
            field,
            before: before.as_deref(),
            after: after.as_deref(),
            secret: false,
        })
        .collect()
}

/// The agent's limits as they are answered.
async fn limits_answer(
    conn: &mut PgConnection,
    org_id: Uuid,
    ws: Uuid,
    own: AgentLimits,
    version: i64,
) -> Result<AgentLimitsAnswer, StoreError> {
    let (settings, _) = settings_of(conn, org_id, ws, false).await?;
    Ok(AgentLimitsAnswer {
        in_force: own.limits.or(settings.defaults).or(Limits::PLATFORM),
        limits: own.limits,
        default_compute: own.default_compute,
        allow_trigger_run: own.allow_trigger_run,
        pending_computes: pending_computes(conn, org_id, ws).await?,
        version,
    })
}

fn answer<T: Serialize>(version: i64, body: T) -> Result<Response, HttpError> {
    Ok((StatusCode::OK, tag(version)?, ApiJson(body)).into_response())
}

fn settings_answer(settings: AgentSettings, version: i64) -> Result<Response, HttpError> {
    let body = AgentSettingsAnswer {
        mcp_enabled: settings.mcp_enabled,
        mcp_data_tools: settings.mcp_data_tools,
        approval_expiry_seconds: settings.approval_expiry_seconds,
        default_mcp_compute: settings.default_mcp_compute,
        defaults: settings.defaults,
        person_tool_calls_per_minute: settings.person_tool_calls_per_minute,
        person_max_calls_at_once: settings.person_max_calls_at_once,
        version,
    };
    answer(version, body)
}

/// `GET /api/v1/w/{ws}/agents/{agent}/limits`.
async fn get_limits(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let (ws, id) = two_ids::<WorkspaceId, ServicePrincipalId>(path)?;
    let (org_id, caller, ws) = (signed.org_id, signed.principal_id, ws.as_uuid());
    let mut tx = in_workspace(&api, org_id, ws).await?;
    let read = async {
        let answers_for = agent::standing(&mut tx, org_id, caller, id)
            .await?
            .is_some();
        if !answers_for && !is_workspace_admin(&mut tx, org_id, ws, caller).await? {
            return Ok(None);
        }
        // An admitted agent is a live one: a delete takes it out of every workspace.
        if !is_admitted(&mut tx, org_id, ws, id).await?
            || agent::get(&mut tx, org_id, id).await?.is_none()
        {
            return Ok(None);
        }
        let (own, version) = own_limits(&mut tx, org_id, ws, id).await?;
        limits_answer(&mut tx, org_id, ws, own, version)
            .await
            .map(Some)
    }
    .await
    .map_err(|e: StoreError| store_failure(&e))?
    .ok_or_else(not_found)?;
    commit(tx).await?;
    answer(read.version, read)
}

/// `PUT /api/v1/w/{ws}/agents/{agent}/limits`.
async fn put_limits(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<AgentLimits>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let (ws, id) = two_ids::<WorkspaceId, ServicePrincipalId>(path)?;
    let ws = ws.as_uuid();
    let (org_id, caller) = (context.signed.org_id, context.signed.principal_id);
    let wire = id.to_string();
    let mut attempt = context.attempt_in_workspace(&api, ws).await?;
    let made = async {
        let tx = attempt.tx();
        let agent = agent::locked(tx, org_id, id)
            .await
            .map_err(|e| store_failure(&e))?
            .ok_or_else(not_found)?;
        if !is_admitted(tx, org_id, ws, id)
            .await
            .map_err(|e| store_failure(&e))?
        {
            return Err(not_found());
        }
        body.limits.check().map_err(|e| out_of_range(e, "limits"))?;
        hold_default(tx, org_id, ws, "default_compute", body.default_compute).await?;
        let (before, version) = own_limits(tx, org_id, ws, id)
            .await
            .map_err(|e| store_failure(&e))?;
        current(&if_match, version)?;
        let version = set_own_limits(tx, org_id, ws, id, &body, caller)
            .await
            .map_err(|e| store_failure(&e))?;
        let (before, after) = (fields(&before)?, fields(&body)?);
        context
            .record_changes_in_workspace(
                tx,
                &AGENT_LIMITS_UPDATE,
                object(&wire, Some(&agent.name)),
                &changes(&before, &after),
            )
            .await?;
        limits_answer(tx, org_id, ws, body, version)
            .await
            .map_err(|e| store_failure(&e))
    }
    .await;
    let made = context
        .end_in_workspace(
            attempt,
            &AGENT_LIMITS_UPDATE,
            object(&wire, None),
            &[],
            made,
        )
        .await?;
    answer(made.version, made)
}

/// `GET /api/v1/w/{ws}/settings/agents`.
async fn get_settings(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let ws = workspace_id(path)?;
    let mut tx = in_workspace(&api, signed.org_id, ws).await?;
    let (settings, version) = settings_of(&mut tx, signed.org_id, ws, false)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    settings_answer(settings, version)
}

/// The settings as a record's object.
const SETTINGS: Object<'static> = Object {
    kind: "workspace_setting",
    id: Some("agents"),
    name: Some("agents"),
};

/// `PUT /api/v1/w/{ws}/settings/agents`.
async fn put_settings(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Peer,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<AgentSettings>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let ws = workspace_id(path)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt_in_workspace(&api, ws).await?;
    let made = async {
        let tx = attempt.tx();
        body.check().map_err(|e| out_of_range(e, "defaults"))?;
        hold_default(
            tx,
            org_id,
            ws,
            "default_mcp_compute",
            body.default_mcp_compute,
        )
        .await?;
        // With no row there is nothing to lock. When another caller makes it first, the second pass reads and locks
        // theirs, and checks `If-Match` against it.
        for _ in 0..2 {
            let (before, version) = settings_of(tx, org_id, ws, true)
                .await
                .map_err(|e| store_failure(&e))?;
            current(&if_match, version)?;
            let Some(version) = set_settings(tx, org_id, ws, &body, version)
                .await
                .map_err(|e| store_failure(&e))?
            else {
                continue;
            };
            let (before, after) = (fields(&before)?, fields(&body)?);
            context
                .record_changes_in_workspace(
                    tx,
                    &AGENT_SETTINGS_UPDATE,
                    SETTINGS,
                    &changes(&before, &after),
                )
                .await?;
            return Ok(version);
        }
        Err(HttpError(ApiError::stale_version()))
    }
    .await;
    let version = context
        .end_in_workspace(attempt, &AGENT_SETTINGS_UPDATE, SETTINGS, &[], made)
        .await?;
    settings_answer(body, version)
}

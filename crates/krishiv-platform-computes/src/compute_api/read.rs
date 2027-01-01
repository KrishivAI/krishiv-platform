// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /computes` and `GET /computes/{compute}`: the rows, their live members, state and the wire form.

use std::collections::HashMap;
use std::net::IpAddr;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::page;
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, ETag, HttpError};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ComputeId, FieldProblem, PageSize, PageToken, PlatformId, WorkspaceId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::wire::{
    Compute, ComputeList, Effective, Endpoints, EndpointsNote, LastFailure, LimitEnforcement,
    Privilege, StartWaiting, StatementsCapability, StatementsUnavailable, TlsRoot,
};
use super::{ComputeApi, ComputeRules, caller, internal, invalid};
use crate::auto::Auto;
use crate::claims::START_WAITING;
use crate::compute_state::{DesiredState, LiveMember, PageState, StopReason};
use crate::engine::{self, Channel};
use crate::home::{REGISTERED_FRESH_SECONDS, page_state, page_word, parsed};
use crate::member::{MemberState, StateReason};
use crate::settings::{Limits, Profile};
use crate::statement_token::capability;

/// Every word `state` takes, the filter's closed list.
pub(super) const STATE_WORDS: [&str; 9] = [
    "running",
    "starting",
    "queued",
    "upgrading",
    "stopping",
    "failed_restarting",
    "failed",
    "stopped",
    "unreachable",
];

const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");

/// A compute row as the reads take it.
pub(super) struct Row {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) size: String,
    pub(super) profile: String,
    pub(super) backend: String,
    pub(super) workload: Option<String>,
    pub(super) engine_setting: String,
    pub(super) spark_version: String,
    pub(super) idle_timeout: Option<i32>,
    pub(super) limits: String,
    /// `computes.limits_confirmed`: the limits an admin named since 0.1 (`Limits::confirmed_by`).
    pub(super) limits_confirmed: String,
    pub(super) mode: String,
    pub(super) auto_bounds: serde_json::Value,
    pub(super) pinned: Vec<String>,
    pub(super) auto_values: serde_json::Value,
    pub(super) owner_principal: Uuid,
    pub(super) url: Option<String>,
    pub(super) flight_sql_url: Option<String>,
    pub(super) health_ok: bool,
    pub(super) trusts_install_root: bool,
    pub(super) trust_stale: bool,
    pub(super) fresh: bool,
    pub(super) health_reason: Option<String>,
    /// `running` too while the start of a stopped compute waits for its turn: it was asked to run.
    pub(super) desired_state: String,
    pub(super) stop_reason: Option<String>,
    pub(super) start_refusal: Option<String>,
    pub(super) generation: i64,
    pub(super) created_us: i64,
}

/// `records_reason` while a member's collector has stopped reading: the collector's `REASON_BUFFER_FULL`.
const RECORDS_BUFFER_FULL: &str = "records_buffer_full";

/// A live member as the reads take it.
struct Member {
    compute_id: Uuid,
    state: String,
    accepts_new: bool,
    engine_version: Option<String>,
    client_endpoints: Option<String>,
    groups_version: Option<String>,
    ready_us: Option<i64>,
    idle_us: Option<i64>,
    /// A member that waits for a user of the range, whose word `start_waiting` gives.
    user_freeing: bool,
    /// The text and the time of the member's newest event, while that says that its start waits.
    waits_for: Option<String>,
    waits_us: Option<i64>,
}

/// The newest ended member of a compute, when it failed.
pub(super) struct Failed {
    compute_id: Uuid,
    state_reason: Option<String>,
    message: Option<String>,
    at_us: i64,
}

/// What [`members`] reads: the live members, the computes whose newest ended member failed, and the computes
/// with a live member whose records buffer is full.
type Members = (Vec<Member>, Vec<Failed>, Vec<Uuid>);

/// The members of the computes `ids` that are not ended, and the computes whose newest ended member failed, with
/// the event of that failure.
async fn members(tx: &mut TenantTx, org_id: Uuid, ids: &[Uuid]) -> Result<Members, StoreError> {
    let live = sqlx::query_as!(
        Member,
        "SELECT m.compute_id, m.state, m.accepts_new, m.engine_version, \
                m.client_endpoints::text AS client_endpoints, m.groups_version, \
                (extract(epoch FROM m.ready_at) * 1000000)::bigint AS ready_us, \
                (extract(epoch FROM m.idle_since) * 1000000)::bigint AS idle_us, \
                coalesce(m.state_reason = $4 AND m.local_uid IS NULL, false) AS \"user_freeing!\", \
                CASE WHEN e.reason = $3 THEN e.message END AS waits_for, \
                CASE WHEN e.reason = $3 THEN (extract(epoch FROM e.at) * 1000000)::bigint END AS waits_us \
         FROM compute_members m \
         LEFT JOIN LATERAL ( \
             SELECT reason, message, at FROM compute_events \
             WHERE m.state = 'pending' AND org_id = m.org_id AND workspace_id = m.workspace_id \
               AND compute_id = m.compute_id AND member_id = m.id \
             ORDER BY seq DESC LIMIT 1) e ON true \
         WHERE m.org_id = $1 AND m.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND m.compute_id = ANY($2::uuid[]) AND m.state NOT IN ('stopped', 'failed') \
         ORDER BY m.compute_id, m.id",
        org_id,
        ids,
        START_WAITING,
        StateReason::LocalUserFreeing.as_str(),
    )
    .fetch_all(&mut **tx)
    .await?;
    let failed = sqlx::query_as!(
        Failed,
        "SELECT newest.compute_id AS \"compute_id!\", newest.state_reason, e.message AS \"message?\", \
                (extract(epoch FROM coalesce(e.at, newest.updated_at)) * 1000000)::bigint AS \"at_us!\" \
         FROM ( \
             SELECT DISTINCT ON (compute_id) compute_id, id, state, state_reason, updated_at FROM compute_members \
             WHERE org_id = $1 AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
               AND compute_id = ANY($2::uuid[]) AND state IN ('stopped', 'failed') \
             ORDER BY compute_id, updated_at DESC, id DESC) newest \
         LEFT JOIN LATERAL ( \
             SELECT message, at FROM compute_events \
             WHERE org_id = $1 AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
               AND compute_id = newest.compute_id AND member_id = newest.id \
               AND reason IN ('MemberFailed', 'MemberCrashed', 'compute.log_writer_lost') \
             ORDER BY seq DESC LIMIT 1) e ON true \
         WHERE newest.state = 'failed'",
        org_id,
        ids,
    )
    .fetch_all(&mut **tx)
    .await?;
    let full = sqlx::query_scalar::<_, Uuid>(
        "SELECT DISTINCT compute_id FROM compute_members \
         WHERE org_id = $1 AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND compute_id = ANY($2) AND state NOT IN ('stopped', 'failed') AND records_buffer_full",
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok((live, failed, full))
}

fn time(us: i64, what: &str) -> Result<Timestamp, HttpError> {
    Timestamp::from_microsecond(us).map_err(|_| {
        internal(
            Cause::new("computes: ")
                .plain(what)
                .words(": a time out of range"),
        )
    })
}

fn store(e: StoreError) -> HttpError {
    internal(e)
}

/// `host:port`'s host, without IPv6 brackets.
fn host_of(endpoint: &str) -> &str {
    let host = endpoint.rsplit_once(':').map_or(endpoint, |(h, _)| h);
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

fn loopback(endpoint: &str) -> bool {
    let host = host_of(endpoint);
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// A stored registered URL's `host:port` (`sc://h:p/;use_ssl=true`, `grpc+tls://h:p`; the table's checks).
fn registered_host_port(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("sc://")
        .or_else(|| url.strip_prefix("grpc+tls://"))?;
    Some(rest.split('/').next().unwrap_or(rest).to_owned())
}

/// The router-off `endpoints` of a member's `client_endpoints`, and the note for a protocol it has none for.
fn member_endpoints(
    client_endpoints: Option<&str>,
    backend: &str,
) -> Result<(Endpoints, Option<EndpointsNote>), HttpError> {
    let value: Value = match client_endpoints {
        Some(text) => serde_json::from_str(text).map_err(internal)?,
        None => Value::Null,
    };
    let field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
    let (spark_connect, flight_sql) = (field("spark_connect"), field("flight_sql"));
    let note = if spark_connect.iter().chain(&flight_sql).any(|e| loopback(e)) {
        Some(EndpointsNote::LoopbackOnly)
    } else if spark_connect.is_none() && flight_sql.is_none() {
        // A serving member with no client host at all: the wildcard bind without the install's
        // `compute.client_address` ("the leaf's names"), the one case a backend publishes neither protocol
        // (Fable b3a6c1fb3, nit 7).
        Some(EndpointsNote::NoClientAddress)
    } else if spark_connect.is_none() || flight_sql.is_none() {
        Some(EndpointsNote::NotPublished)
    } else {
        None
    };
    //  "TLS in both forms": the member's own leaf under the install authority for `local` and `docker`; the
    // other backends' roots are defined with them.
    let tls_root =
        matches!(backend, "local" | "docker" | "kubernetes").then_some(TlsRoot::Platform);
    Ok((
        Endpoints {
            spark_connect,
            flight_sql,
            port: None,
            tls_root,
            statements: None,
        },
        note,
    ))
}

/// The wire form of a compute with no member yet (a create's answer).
pub(super) fn wire_new(
    rules: &ComputeRules,
    row: Row,
    privileges: Vec<Privilege>,
    owner: super::ComputePrincipal,
) -> Result<Compute, HttpError> {
    wire(rules, row, &[], None, privileges, owner)
}

/// The shipped version a member of `row` runs when it is not one `row`'s setting names.
fn engine_fallback(rules: &ComputeRules, row: &Row) -> Option<String> {
    let shipped = rules
        .engines
        .as_ref()?
        .channel(Channel::Stable)?
        .to_string();
    (row.backend != "registered" && !engine::meets(&shipped, &row.engine_setting))
        .then_some(shipped)
}

fn wire(
    rules: &ComputeRules,
    row: Row,
    live: &[&Member],
    last_failed: Option<&Failed>,
    privileges: Vec<Privilege>,
    owner: super::ComputePrincipal,
) -> Result<Compute, HttpError> {
    let limits = Limits::from_json(&serde_json::from_str(&row.limits).map_err(internal)?)
        .map_err(internal)?;
    let auto = Auto::from_columns(&row.mode, &row.auto_bounds, &row.pinned, &row.auto_values)
        .map_err(internal)?;
    let own_idle = row.idle_timeout.and_then(|s| u32::try_from(s).ok());
    let idle_timeout = auto.idle_timeout(own_idle);
    let confirmed =
        Limits::from_json(&serde_json::from_str(&row.limits_confirmed).map_err(internal)?)
            .map_err(internal)?;
    let in_force = auto.limits(limits.confirmed_by(&confirmed));
    let in_effect = auto.limits(limits);
    let profile = Profile::parse(&row.profile).map_err(internal)?;
    let held = live.iter().all(|m| {
        m.state != "running"
            || crate::resource_groups::holds_limits(
                m.groups_version.as_deref(),
                profile,
                in_force,
                m.engine_version.as_deref(),
            )
    });
    let engine_fallback = engine_fallback(rules, &row);
    let mut compute = Compute {
        id: ComputeId::from_uuid(row.id).to_string(),
        name: row.name,
        kind: row.kind,
        size: row.size,
        profile: row.profile,
        enforcement: LimitEnforcement::of(
            &in_effect,
            &in_force,
            &row.backend,
            held,
            !live.is_empty()
                && live
                    .iter()
                    .all(|m| crate::resource_groups::takes_time_limit(m.engine_version.as_deref())),
        ),
        backend: row.backend,
        workload: row.workload,
        state: String::new(),
        health_reason: None,
        records_reason: None,
        managed_tables_reason: None,
        last_failure: None,
        start_waiting: None,
        trusts_install_root: None,
        trust_stale: None,
        start_refusal: row.start_refusal,
        floor_replace: None,
        privileges,
        endpoints: None,
        endpoints_note: None,
        statements: StatementsCapability::unavailable(StatementsUnavailable::NoMember),
        wake: None,
        engine_setting: row.engine_setting,
        engine_fallback,
        engine_version: None,
        spark_version: row.spark_version,
        idle_timeout: own_idle,
        limits: limits.into(),
        mode: auto.mode.into(),
        auto: auto.bounds.into(),
        pinned: auto.pinned.iter().copied().map(Into::into).collect(),
        effective: Effective {
            idle_timeout,
            concurrency: in_effect.concurrency,
        },
        running_queries: None,
        queued_queries: None,
        running_since: None,
        idle_stop_at: None,
        generation: row.generation,
        created_at: time(row.created_us, "created_at")?.to_string(),
        owner_principal: owner,
    };
    if compute.backend == "registered" {
        // No members: the health check decides (CS3), and the endpoints are what was registered, in both
        // health states.
        let running = row.health_ok && row.fresh;
        compute.state = if running { "running" } else { "unreachable" }.to_owned();
        compute.trusts_install_root = Some(row.trusts_install_root);
        compute.trust_stale = Some(row.trust_stale);
        compute.health_reason = (!running).then(|| match row.health_reason {
            Some(reason) if row.fresh => reason,
            _ => "not_checked".to_owned(),
        });
        let flight_sql = row.flight_sql_url.as_deref().and_then(registered_host_port);
        compute.endpoints_note = flight_sql.is_none().then_some(EndpointsNote::NotRegistered);
        compute.endpoints = Some(Endpoints {
            spark_connect: row.url.as_deref().and_then(registered_host_port),
            flight_sql,
            port: None,
            tls_root: Some(TlsRoot::Admin),
            statements: None,
        });
        compute.statements = capability(&compute.kind, &compute.backend, false);
        return Ok(compute);
    }
    let parse = |e: StoreError| internal(e);
    let members = live
        .iter()
        .map(|m| {
            Ok(LiveMember {
                state: parsed::<MemberState>(&m.state).map_err(parse)?,
                accepts_new: m.accepts_new,
            })
        })
        .collect::<Result<Vec<_>, HttpError>>()?;
    let desired: DesiredState = parsed(&row.desired_state).map_err(parse)?;
    let stop_reason: Option<StopReason> = row
        .stop_reason
        .as_deref()
        .map(parsed)
        .transpose()
        .map_err(parse)?;
    let page = page_state(desired, stop_reason, &members, last_failed.is_some());
    compute.state = page_word(page).to_owned();
    if let (PageState::Failed | PageState::FailedRestarting, Some(f)) = (page, last_failed) {
        compute.last_failure = Some(LastFailure {
            reason: f
                .state_reason
                .clone()
                .unwrap_or_else(|| MemberState::Failed.as_str().to_owned()),
            message: f.message.clone().filter(|m| !m.is_empty()),
            at: time(f.at_us, "last_failure.at")?.to_string(),
        });
    }
    if let Some((m, message, us)) = live
        .iter()
        .find_map(|m| Some((m, m.waits_for.as_ref()?, m.waits_us?)))
    {
        compute.start_waiting = Some(StartWaiting {
            reason: if m.user_freeing {
                StateReason::LocalUserFreeing.as_str()
            } else {
                "backend_unavailable"
            }
            .to_owned(),
            message: message.clone(),
            since: time(us, "start_waiting.since")?.to_string(),
        });
    }
    let serving = live
        .iter()
        .find(|m| m.accepts_new && m.state == MemberState::Running.as_str());
    if let Some(m) = serving {
        compute.engine_version.clone_from(&m.engine_version);
        compute.running_since = m
            .ready_us
            .map(|us| time(us, "ready_at"))
            .transpose()?
            .map(|t| t.to_string());
        compute.idle_stop_at = match (m.idle_us, idle_timeout) {
            (Some(us), Some(seconds)) => Some(
                time(us, "idle_since")?
                    .checked_add(SignedDuration::from_secs(i64::from(seconds)))
                    .map_err(internal)?
                    .to_string(),
            ),
            _ => None,
        };
        // A job compute's run reaches its member directly: no endpoints (6.4).
        if compute.kind != "job" {
            let (endpoints, note) =
                member_endpoints(m.client_endpoints.as_deref(), &compute.backend)?;
            compute.endpoints = Some(endpoints);
            compute.endpoints_note = note;
        }
    }
    compute.statements = capability(&compute.kind, &compute.backend, serving.is_some());
    Ok(compute)
}

/// The caller's rights on a compute; `None` when it is hidden (no `USE`).
async fn sight(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    compute_id: Uuid,
) -> Result<Option<Vec<Privilege>>, HttpError> {
    let rights = api
        .access
        .privileges(caller, workspace_id, compute_id)
        .await
        .map_err(HttpError)?;
    Ok(seen(rights))
}

/// The rights sorted, without repeats; `None` without `USE` (hidden).
fn seen(mut rights: Vec<Privilege>) -> Option<Vec<Privilege>> {
    if !rights.contains(&Privilege::Use) {
        return None;
    }
    rights.sort_unstable();
    rights.dedup();
    Some(rights)
}

/// The members of `rows`, read in the transaction that read the rows (one transaction; under read committed its
/// two statements still read two snapshots, Fable b3a6c1fb3 nit).
async fn members_of(tx: &mut TenantTx, org_id: Uuid, rows: &[Row]) -> Result<Members, HttpError> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    members(tx, org_id, &ids).await.map_err(store)
}

/// Builds the wire forms of `rows` the caller sees, in order, with their members (`live`, `failed`: read with the
/// rows).
async fn answer(
    api: &ComputeApi,
    caller: &Caller,
    rows: Vec<(Row, Vec<Privilege>)>,
    (live, failed, full): &Members,
    owners: &mut HashMap<Uuid, super::ComputePrincipal>,
) -> Result<Vec<Compute>, HttpError> {
    let mut items = Vec::with_capacity(rows.len());
    for (row, rights) in rows {
        let owner = match owners.get(&row.owner_principal) {
            Some(o) => o.clone(),
            None => {
                let o = api
                    .access
                    .principal(caller.org_id, row.owner_principal)
                    .await
                    .map_err(HttpError)?;
                owners.insert(row.owner_principal, o.clone());
                o
            }
        };
        let own: Vec<&Member> = live.iter().filter(|m| m.compute_id == row.id).collect();
        let last_failed = failed.iter().find(|f| f.compute_id == row.id);
        let records_full = full.contains(&row.id);
        let mut compute = wire(&api.rules, row, &own, last_failed, rights, owner)?;
        compute.records_reason = records_full.then(|| RECORDS_BUFFER_FULL.to_owned());
        compute.managed_tables_reason = api
            .managed_tables_reason
            .filter(|_| compute.backend != "registered")
            .map(str::to_owned);
        items.push(compute);
    }
    Ok(items)
}

pub(super) fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, NO_STORE);
    response
}

/// The list's query (`usable=1` is the console picker's form of the same list: it lists only the computes the
/// caller may `USE` already).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    kind: Option<String>,
    state: Option<String>,
    usable: Option<String>,
}

fn field(name: &str, problem: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        format!("The `{name}` filter is not valid."),
        vec![FieldProblem {
            field: name.to_owned(),
            problem: problem.to_owned(),
        }],
    ))
}

pub(super) fn workspace(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<WorkspaceId>()
        .map(|w| w.as_uuid())
        .map_err(|e| invalid(e.to_string()))
}

/// `GET /api/v1/w/{ws}/computes`: every compute the caller sees.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    Path(ws): Path<String>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let workspace_id = workspace(&ws)?;
    if query.usable.as_deref().is_some_and(|u| u != "1") {
        return Err(field("usable", "is not `1`"));
    }
    if query.kind.as_deref().is_some_and(str::is_empty) {
        return Err(field("kind", "is empty"));
    }
    if let Some(state) = query.state.as_deref()
        && !STATE_WORDS.contains(&state)
    {
        return Err(field("state", "is not a compute state"));
    }
    let filters = page::filters_of(raw.as_deref());
    let found = page_of(
        &api,
        &caller,
        workspace_id,
        &query,
        &filters,
        Privilege::Use,
    )
    .await?;
    Ok(no_store(ApiJson(found).into_response()))
}

/// The filter text of [`ComputeApi::runnable`]'s page tokens: no query of the route has it, so a token of one
/// list is refused by the other.
const RUNNABLE: &str = "runnable=1";

impl ComputeApi {
    /// One page of the workspace's computes on which the caller holds `RUN`, in the order of `GET /computes`.
    ///
    /// # Errors
    /// `invalid_request` for a page size out of range or a page token of another list; a store failure is
    /// `internal`.
    pub async fn runnable(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        page_size: Option<u32>,
        page_token: Option<PageToken>,
    ) -> Result<ComputeList, ApiError> {
        let query = ListQuery {
            page_size,
            page_token,
            ..ListQuery::default()
        };
        page_of(self, caller, workspace_id, &query, RUNNABLE, Privilege::Run)
            .await
            .map_err(|e| e.0)
    }

    /// One compute of the workspace by id or name, when the caller holds `RUN` on it.
    ///
    /// # Errors
    /// `not_found` when it is absent, hidden, or visible without `RUN`; a store failure is `internal`.
    pub async fn runnable_named(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        named: &str,
    ) -> Result<Compute, ApiError> {
        let id = named.parse::<ComputeId>().ok().map(|id| id.as_uuid());
        let (_, compute) = found(self, caller, workspace_id, named, id)
            .await
            .map_err(|e| e.0)?;
        if compute.privileges.contains(&Privilege::Run) {
            Ok(compute)
        } else {
            Err(ApiError::not_found())
        }
    }
}

/// One page of the computes on which the caller holds `need`, by `name` (byte order), then `id`. The others and
/// those of another `state` are skipped, so candidates come in keyset batches until the page and one item after
/// it are found.
async fn page_of(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    query: &ListQuery,
    filters: &str,
    need: Privilege,
) -> Result<ComputeList, HttpError> {
    let size = usize::try_from(PageSize::new(query.page_size).map_err(HttpError)?.get())
        .unwrap_or(usize::MAX);
    let now = Timestamp::now();
    let (mut after_name, mut after_id) = match &query.page_token {
        Some(token) => {
            let key = page::decode(token, filters, now).map_err(HttpError)?;
            let text = |at: usize| key.get(at).and_then(Value::as_str).map(str::to_owned);
            let id = text(1)
                .and_then(|t| t.parse::<ComputeId>().ok())
                .map(|id| id.as_uuid());
            match (text(0), id) {
                (Some(name), Some(id)) => (Some(name), Some(id)),
                _ => return Err(internal("a page token without its key")),
            }
        }
        None => (None, None),
    };
    let batch = size.saturating_add(1);
    let limit = i64::try_from(batch).map_err(internal)?;
    let mut owners = HashMap::new();
    let mut items: Vec<Compute> = Vec::new();
    let mut more = false;
    'batches: loop {
        let mut tx = api
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store)?;
        let rows = sqlx::query_as!(
            Row,
            "SELECT id, name, kind, size, profile, backend, workload, engine_setting, spark_version, idle_timeout, \
                    limits::text AS \"limits!\", limits_confirmed::text AS \"limits_confirmed!\", mode, auto_bounds, pinned, auto_values, owner_principal, url, flight_sql_url, health_ok, \
                    trusts_install_root, trust_stale, \
                    coalesce(health_checked_at >= now() - make_interval(secs => $6), false) AS \"fresh!\", \
                    health_reason, stop_reason, start_refusal, generation, \
                    CASE WHEN EXISTS (SELECT 1 FROM compute_claims q \
                        WHERE q.org_id = computes.org_id AND q.workspace_id = computes.workspace_id \
                          AND q.compute_id = computes.id AND q.start_cause IS NOT NULL AND q.start_turn IS NOT NULL) \
                        THEN 'running' ELSE desired_state END AS \"desired_state!\", \
                    (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\" \
             FROM computes \
             WHERE org_id = $1 \
               AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
               AND deleted_at IS NULL \
               AND ($2::text IS NULL OR kind = $2) \
               AND ($3::text IS NULL OR (name COLLATE \"C\", id) > ($3 COLLATE \"C\", $4::uuid)) \
             ORDER BY name COLLATE \"C\", id LIMIT $5",
            caller.org_id,
            query.kind,
            after_name,
            after_id,
            limit,
            REGISTERED_FRESH_SECONDS,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| store(e.into()))?;
        let read = members_of(&mut tx, caller.org_id, &rows).await?;
        tx.rollback().await.map_err(store)?;
        let full = rows.len() == batch;
        let end = rows.last().map(|row| (row.name.clone(), row.id));
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let rights = api
            .access
            .privileges_of(caller, workspace_id, &ids)
            .await
            .map_err(HttpError)?;
        if rights.len() != rows.len() {
            return Err(internal("the access answered another number of computes"));
        }
        let visible: Vec<(Row, Vec<Privilege>)> = rows
            .into_iter()
            .zip(rights)
            .filter_map(|(row, r)| seen(r).map(|r| (row, r)))
            .filter(|(_, r)| r.contains(&need))
            .collect();
        for compute in answer(api, caller, visible, &read, &mut owners).await? {
            if query.state.as_deref().is_some_and(|s| s != compute.state) {
                continue;
            }
            if items.len() == size {
                more = true;
                break 'batches;
            }
            items.push(compute);
        }
        match end {
            Some((name, id)) if full => (after_name, after_id) = (Some(name), Some(id)),
            _ => break,
        }
    }
    let next_page_token = items.last().filter(|_| more).map(|last| {
        page::encode(vec![json!(last.name), json!(last.id)], filters, now)
            .as_str()
            .to_owned()
    });
    Ok(ComputeList {
        items,
        next_page_token,
    })
}

/// `GET /api/v1/w/{ws}/computes/{compute}`: by the name's key; hidden or deleted is `404`.
pub(super) async fn get(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    one(&api, &caller, workspace_id, &name, None).await
}

/// One compute by name as `GET` answers it (also `PATCH`'s answer): `404` when absent or hidden. With `id` the
/// compute is that one, not the live one of that name: `PATCH` answers the compute it changed, never one made
/// under the same name after a delete (`404` once it is deleted).
pub(super) async fn one(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
    id: Option<Uuid>,
) -> Result<Response, HttpError> {
    let (generation, compute) = found(api, caller, workspace_id, name, id).await?;
    Ok(no_store(
        (ETag(generation), ApiJson(compute)).into_response(),
    ))
}

/// The compute [`one`] answers, and its generation.
pub(super) async fn found(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
    id: Option<Uuid>,
) -> Result<(u64, Compute), HttpError> {
    let name_key = api.access.name_key(name);
    let mut tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(store)?;
    let row = sqlx::query_as!(
        Row,
        "SELECT id, name, kind, size, profile, backend, workload, engine_setting, spark_version, idle_timeout, \
                limits::text AS \"limits!\", limits_confirmed::text AS \"limits_confirmed!\", mode, auto_bounds, pinned, auto_values, owner_principal, url, flight_sql_url, health_ok, \
                trusts_install_root, trust_stale, \
                coalesce(health_checked_at >= now() - make_interval(secs => $3), false) AS \"fresh!\", \
                health_reason, stop_reason, start_refusal, generation, \
                CASE WHEN EXISTS (SELECT 1 FROM compute_claims q \
                    WHERE q.org_id = computes.org_id AND q.workspace_id = computes.workspace_id \
                      AND q.compute_id = computes.id AND q.start_cause IS NOT NULL AND q.start_turn IS NOT NULL) \
                    THEN 'running' ELSE desired_state END AS \"desired_state!\", \
                (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\" \
         FROM computes \
         WHERE org_id = $1 \
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND (id = $4 OR ($4::uuid IS NULL AND name_key = $2)) AND deleted_at IS NULL",
        caller.org_id,
        name_key,
        REGISTERED_FRESH_SECONDS,
        id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| store(e.into()))?;
    let not_found = || HttpError(ApiError::not_found());
    let row = row.ok_or_else(not_found)?;
    let read = members_of(&mut tx, caller.org_id, std::slice::from_ref(&row)).await?;
    tx.rollback().await.map_err(store)?;
    let rights = sight(api, caller, workspace_id, row.id)
        .await?
        .ok_or_else(not_found)?;
    let generation = u64::try_from(row.generation).map_err(internal)?;
    let mut items = answer(api, caller, vec![(row, rights)], &read, &mut HashMap::new()).await?;
    let compute = items.pop().ok_or_else(not_found)?;
    Ok((generation, compute))
}

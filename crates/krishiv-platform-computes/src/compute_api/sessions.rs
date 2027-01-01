// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/sessions` and `POST …/sessions/{session}:close`: the engine sessions open on
//! a compute, read from its members when they are asked for.
//!
//! Listing and closing one's own sessions takes `RUN`, everybody's takes `MANAGE`; with neither the answer is `403`,
//! before the refusals of [`super::engine_views`]. The specification writes that order for the workload; the sessions
//! follow it too. A compute has one member that takes new sessions and, during an upgrade, others that drain: the list
//! merges them all, and fails as a whole when one does not answer, as a list without that member's sessions would look
//! complete.
//!
//! The close asks the engine inside the transaction that writes its operation, its audit record and its answer: the
//! operation is never left open, as nothing would end it later. A session that ends by itself meanwhile is closed too.

use std::collections::{HashMap, HashSet};

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, HttpError, RouteEntry, page};
use krishiv_platform_engine_client::proto;
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::session_grants::{self, Ended};
use krishiv_platform_types::{ApiError, ComputeId, PageSize, PageToken, PlatformId};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use uuid::Uuid;

use super::act::{answer, find};
use super::audit::{attempted, others, record};
use super::engine_views::{AdminMember, Ready, asked, client, ready};
use super::read::{no_store, workspace};
use super::wire::{ComputePrincipal, Privilege};
use super::{ComputeApi, caller, during, internal, invalid};
use crate::claims::ComputeKey;

/// The kind of a close's operation.
const CLOSE_KIND: &str = "compute.session_close";

/// Who a session runs as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SessionPrincipal {
    /// `person` or `service_principal`.
    pub kind: String,
    /// The principal's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Whether it is an agent.
    pub agent: bool,
}

/// A session open on a compute's engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeSession {
    /// The engine's id of it.
    pub id: String,
    /// Who it runs as.
    pub principal: SessionPrincipal,
    /// The job run it belongs to; absent until the platform runs jobs on a compute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_run_id: Option<String>,
    /// What opened it: `console`, `pyspark`, `flight_sql`, `jdbc`, `mcp`, or another word of the engine's.
    pub client: String,
    /// What the client calls itself, when it says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_detail: Option<String>,
    /// Its current catalog; absent until the engine reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    /// When it was opened.
    #[schema(format = DateTime)]
    pub opened_at: String,
    /// Whether a statement runs in it.
    pub running: bool,
    /// Since when nothing runs in it; absent while something does.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime)]
    pub idle_since: Option<String>,
    /// Whether the caller may close it.
    pub closable: bool,
}

/// A page of a compute's sessions, the oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeSessionList {
    /// The sessions.
    pub items: Vec<ComputeSession>,
    /// The next page's token; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionsQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// An open session, and what the lists sort and decide by.
struct Open {
    opened_at: Timestamp,
    principal: Uuid,
    /// Its member, by its place in [`Ready::members`].
    member: usize,
    session: proto::AdminSession,
}

impl Open {
    fn key(&self) -> (i64, &str) {
        (self.opened_at.as_microsecond(), &self.session.session_id)
    }

    /// Whether `caller` may know of it: everybody's with `MANAGE`, else their own.
    fn known(&self, compute: &Ready, caller: &Caller) -> bool {
        compute.may(Privilege::Manage) || self.principal == caller.principal_id
    }
}

/// The sessions open on `compute`, everybody's, the oldest first.
async fn open(api: &ComputeApi, compute: &Ready, now: Timestamp) -> Result<Vec<Open>, HttpError> {
    let mut clients = Vec::with_capacity(compute.members.len());
    for member in &compute.members {
        clients.push(client(api, member).await?);
    }
    let answers = asked(async {
        let mut answers = Vec::with_capacity(clients.len());
        for client in &clients {
            answers.push(client.open_sessions().await?);
        }
        Ok(answers)
    })
    .await
    .map_err(|e| e.answer())?;
    let mut open: Vec<Open> = answers
        .into_iter()
        .enumerate()
        .flat_map(|(member, sessions)| sessions.into_iter().map(move |s| (member, s)))
        .filter_map(|(member, session)| {
            // One of no principal of the platform is the engine's own.
            let principal = session.principal.parse::<Uuid>().ok()?;
            let opened_at = session.created.as_ref().and_then(at).unwrap_or(now);
            Some(Open {
                opened_at,
                principal,
                member,
                session,
            })
        })
        .collect();
    open.sort_by(|a, b| a.key().cmp(&b.key()));
    Ok(open)
}

pub(super) fn at(time: &proto::Timestamp) -> Option<Timestamp> {
    Timestamp::new(time.seconds, time.nanos).ok()
}

/// Who each of `ids` is, as the lists show them.
pub(super) async fn principals(
    api: &ComputeApi,
    caller: &Caller,
    ids: impl Iterator<Item = Uuid>,
) -> Result<HashMap<Uuid, SessionPrincipal>, HttpError> {
    let ids: HashSet<Uuid> = ids.collect();
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let agents = api
        .access
        .agents(caller.org_id, &ids)
        .await
        .map_err(HttpError)?;
    let mut named = HashMap::with_capacity(ids.len());
    for of in ids {
        let ComputePrincipal { kind, id, name } = api
            .access
            .principal(caller.org_id, of)
            .await
            .map_err(HttpError)?;
        let agent = agents.contains(&of);
        named.insert(
            of,
            SessionPrincipal {
                kind,
                id,
                name,
                agent,
            },
        );
    }
    Ok(named)
}

/// The console's word for the way a session came in, from the engine's `transport` and what the client calls itself.
fn client_word(transport: &str, client_type: &str) -> String {
    match transport {
        "connect" => "pyspark",
        "flight_sql" if client_type.to_ascii_lowercase().contains("jdbc") => "jdbc",
        "ui" | "statement" => "console",
        other => other,
    }
    .to_owned()
}

/// `GET /api/v1/w/{ws}/computes/{compute}/sessions`.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<SessionsQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let size = usize::try_from(PageSize::new(query.page_size).map_err(HttpError)?.get())
        .unwrap_or(usize::MAX);
    let filters = page::filters_of(raw.as_deref());
    let now = Timestamp::now();
    let after = match &query.page_token {
        None => None,
        Some(token) => {
            let key = page::decode(token, &filters, now).map_err(HttpError)?;
            let after = match key.as_slice() {
                [opened_at, id] => opened_at.as_i64().zip(id.as_str().map(str::to_owned)),
                // Another list's token.
                _ => None,
            };
            Some(after.ok_or_else(|| HttpError(page::no_longer_valid()))?)
        }
    };
    let compute = ready(&api, &caller, workspace_id, &name, "sessions", true).await?;
    let mut rows = open(&api, &compute, now).await?;
    rows.retain(|o| o.known(&compute, &caller));
    if let Some((opened_at, id)) = &after {
        rows.retain(|o| o.key() > (*opened_at, id.as_str()));
    }
    let more = rows.len() > size;
    rows.truncate(size);
    let next_page_token = rows.last().filter(|_| more).map(|last| {
        let (opened_at, id) = last.key();
        page::encode(vec![json!(opened_at), json!(id)], &filters, now)
            .as_str()
            .to_owned()
    });

    let names = principals(&api, &caller, rows.iter().map(|o| o.principal)).await?;
    let items = rows
        .into_iter()
        .map(|o| {
            let principal = names
                .get(&o.principal)
                .cloned()
                .ok_or_else(|| internal("a session's principal"))?;
            let running = o.session.queries_running > 0;
            let last_active = o.session.last_active.as_ref().and_then(at);
            Ok(ComputeSession {
                principal,
                job_run_id: None,
                client: client_word(&o.session.transport, &o.session.client_type),
                client_detail: Some(o.session.client_type).filter(|c| !c.is_empty()),
                catalog: None,
                opened_at: o.opened_at.to_string(),
                running,
                idle_since: last_active.filter(|_| !running).map(|t| t.to_string()),
                // The caller sees everybody's with `MANAGE` and their own with `RUN`: what they see they may close.
                closable: true,
                id: o.session.session_id,
            })
        })
        .collect::<Result<Vec<_>, HttpError>>()?;
    Ok(no_store(
        ApiJson(ComputeSessionList {
            items,
            next_page_token,
        })
        .into_response(),
    ))
}

/// `POST /api/v1/w/{ws}/computes/{compute}/sessions/{session}:close`.
pub(super) async fn close(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    no_fields(&body).map_err(HttpError)?;
    let Path((ws, name, session)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let (compute_id, member) = match holder(&api, &caller, workspace_id, &name, &session).await {
        Ok(found) => found,
        Err(error) => {
            let at = (workspace_id, name.as_str());
            let route = &super::CLOSE_SESSION;
            return Err(unmade(&api, &caller, at, &recorder, route, error).await);
        }
    };
    let key = ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id,
    };
    // In a task of its own, so that a dropped request does not end the session without its record.
    tokio::spawn(async move {
        let by = (&recorder, reservation.as_ref());
        end(&api, &caller, &key, (&member, &session), by).await
    })
    .await
    .map_err(|e| internal(during("the close's handler: ", &e)))?
}

/// The compute `name` and its member that has the open session `session`, when the caller may close it.
async fn holder(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
    session: &str,
) -> Result<(Uuid, AdminMember), HttpError> {
    let compute = ready(api, caller, workspace_id, name, "sessions", true).await?;
    let found = open(api, &compute, Timestamp::now())
        .await?
        .into_iter()
        .find(|o| o.session.session_id == session)
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if !found.known(&compute, caller) {
        // Answers as one that is not there; the refusal has its audit record.
        return Err(others(compute.compute_id));
    }
    let member = compute
        .members
        .get(found.member)
        .cloned()
        .ok_or_else(|| internal("a session's member"))?;
    Ok((compute.compute_id, member))
}

/// The answer to a close or a cancel that ended before its transaction: `error`, with the `failed` record of a compute
/// that does not run or does not answer. A `403` and a `404` have theirs, if any, from the access check.
pub(super) async fn unmade(
    api: &ComputeApi,
    caller: &Caller,
    (workspace_id, name): (Uuid, &str),
    recorder: &Recorder,
    route: &'static RouteEntry,
    error: HttpError,
) -> HttpError {
    if matches!(error.0.status(), 403 | 404) {
        return error;
    }
    let begun = async {
        let id = find(api, caller, workspace_id, name).await?;
        let tx = api
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(internal)?;
        Ok((
            ComputeId::from_uuid(id).to_string(),
            Attempt::begin(tx).await?,
        ))
    };
    match begun.await {
        Ok((id, attempt)) => {
            let on = attempted(Some(&id), None);
            attempt.failed(recorder, route, &on, error).await
        }
        // As in `Attempt::failed`: no refusal goes out without its record, and an error of ours is answered as it is.
        Err(unrecorded) if error.0.status() < 500 => unrecorded,
        Err(_) => error,
    }
}

/// The close, its operation, its record and its answer, in one transaction.
async fn end(
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    on: (&AdminMember, &str),
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<Response, HttpError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = end_in(attempt.tx(), api, caller, key, on, (recorder, reservation)).await;
    attempt
        .end(
            recorder,
            &super::CLOSE_SESSION,
            &Changed {
                details: &[("session", on.1)],
                ..attempted(Some(&id), None)
            },
            made,
        )
        .await
        .map(IntoResponse::into_response)
}

async fn end_in(
    tx: &mut TenantTx,
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    (member, session): (&AdminMember, &str),
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
    let scope = Scope::Workspace(key.workspace_id);
    let target = ResourceRef::of(ComputeId::from_uuid(key.compute_id));
    let made = operation::create(
        tx,
        key.org_id,
        scope,
        CLOSE_KIND,
        target,
        caller.principal_id,
    )
    .await
    .map_err(HttpError)?;
    operation::start(tx, scope, made.id)
        .await
        .map_err(HttpError)?;
    let operation_id = made.id.to_string();
    let details = [("operation", operation_id.as_str()), ("session", session)];
    record(recorder, tx, &super::CLOSE_SESSION, key, &[], &details).await?;
    let done = operation::finish(tx, scope, made.id, &Outcome::Succeeded(None))
        .await
        .map_err(HttpError)?;
    let answer = answer(tx, reservation, key, &done)
        .await
        .map_err(HttpError)?;
    // Before the kill, so that the member's own report of this close waits for this transaction and finds it said.
    session_grants::close(
        tx,
        (key.org_id, key.workspace_id, member.id),
        session,
        Ended::ClosedBy(caller.principal_id),
    )
    .await
    .map_err(internal)?;
    // Last, so that whatever fails before it leaves the session open. `false` is a session that ended by itself.
    let admin = client(api, member).await?;
    asked(admin.kill_session(session, &operation_id))
        .await
        .map_err(|e| e.answer())?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::client_word;

    #[test]
    fn a_client_is_named_by_its_way_in() {
        for (transport, client_type, word) in [
            ("connect", "", "pyspark"),
            ("flight_sql", "adbc_driver_flightsql", "flight_sql"),
            ("flight_sql", "Arrow Flight SQL JDBC Driver", "jdbc"),
            ("mcp", "", "mcp"),
            ("ui", "", "console"),
            ("statement", "", "console"),
            ("embedded", "", "embedded"),
        ] {
            assert_eq!(client_word(transport, client_type), word, "{transport}");
        }
    }
}

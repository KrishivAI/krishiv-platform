// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/queries` and `POST …/sessions/{session}/queries/{query}:cancel`: the queries
//! running or queued on a compute, however they came in, read from its members' `ListQueries` when they are asked for,
//! and the cancel of one, through `CancelQuery`.
//!
//! Listing one's own queries takes `RUN`, everybody's takes `MANAGE`, as for the sessions. The list merges every member
//! of the compute and fails as a whole when one does not answer: without that member's queries it would look complete.
//! A query's text is masked here ([`mask_literals`]), the caller's own too, as in the query history: the engine gives it
//! as written unless its own configuration masks it. What has ended is in the query history, not here.
//!
//! Cancelling one's own query takes `RUN`, another's takes `MANAGE`; another's without it answers as one that is not
//! there, as for a session. The engine names a query by its id alone, and an id is unique only within its session, so
//! an id that is live in two sessions is refused: the engine would choose which of the two it cancels. A caller who may
//! not see the other session is not told of it: the list does not count it and the refusal does not name it. That the
//! cancel is refused stays visible, until the engine's `CancelQuery` takes a session.
//!
//! The engine is asked inside the transaction that writes the operation, its audit record and its answer, as for the
//! close of a session. Directly before the cancel the member's queries are read once more, as the query may have ended
//! and its id may be another session's by then: a query that has ended is cancelled too, and an id now live in another
//! session is refused. Between that reading and the engine's own lookup one round trip remains in which the id could
//! still pass to another session; only an engine that takes the session closes it. A query that the engine says it does
//! not have although it lists it is refused too, so no answer says that a running query was cancelled.
//!
//! When the engine does not answer the cancel, the queries are read again: one that is gone is answered as cancelled.
//! Else the cancel fails, and its `failed` record names the session and the query, as the engine may still have done it.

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
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, HttpError, page};
use krishiv_platform_engine_client::proto;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::sql_mask::mask_literals;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PageSize, PageToken, PlatformId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::act::answer;
use super::audit::{attempted, others, record};
use super::engine_views::{AdminMember, Ready, asked, client, ready};
use super::read::{no_store, workspace};
use super::sessions::{SessionPrincipal, at, principals};
use super::wire::Privilege;
use super::{ComputeApi, caller, during, internal, invalid, sessions};
use crate::claims::ComputeKey;

/// The kind of a cancel's operation.
const CANCEL_KIND: &str = "compute.query_cancel";

/// The query as the path names it.
struct Named {
    session: String,
    query: String,
}

/// A query running or queued on a compute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeQuery {
    /// The engine's id of it, unique within its session.
    pub id: String,
    /// The engine session it is in.
    pub session_id: String,
    /// Who it runs as.
    pub principal: SessionPrincipal,
    /// `queued` or `running`.
    pub state: String,
    /// `READ`, `WRITE`, `DDL`, `SESSION` or `ADMIN`; absent while the engine has not classified it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_class: Option<String>,
    /// Its text, which the engine may have cut, with every literal as `?`; absent when the engine has none. A text
    /// whose literals cannot be told apart, or that takes a value without quotes (`SET key=value`), is `?` as a whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// When it was submitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime)]
    pub submitted_at: Option<String>,
    /// When it started to run; absent while it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime)]
    pub started_at: Option<String>,
    /// `false` when another session the caller may see runs a query with the same id, as the engine cannot tell the
    /// two apart: closing the session stops it. `true` is no promise: the cancel can still be refused.
    pub cancellable: bool,
}

/// A page of a compute's running and queued queries, the oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeQueryList {
    /// The queries.
    pub items: Vec<ComputeQuery>,
    /// The next page's token; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QueriesQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// A live query, and what the list sorts and decides by.
struct Live {
    submitted_at: Option<Timestamp>,
    principal: Uuid,
    cancellable: bool,
    query: proto::AdminQuery,
}

impl Live {
    /// The oldest first; one without a time before them all, so that its place does not move between two pages.
    fn key(&self) -> (i64, &str, &str) {
        (
            self.submitted_at
                .map_or(i64::MIN, Timestamp::as_microsecond),
            &self.query.session_id,
            &self.query.query_id,
        )
    }
}

/// The running and queued queries of each member of `compute`, in the members' order.
async fn live(api: &ComputeApi, compute: &Ready) -> Result<Vec<Vec<proto::AdminQuery>>, HttpError> {
    let mut clients = Vec::with_capacity(compute.members.len());
    for member in &compute.members {
        clients.push(client(api, member).await?);
    }
    asked(async {
        let mut answers = Vec::with_capacity(clients.len());
        for client in &clients {
            answers.push(client.queries().await?);
        }
        Ok(answers)
    })
    .await
    .map_err(|e| e.answer())
}

/// Whether `caller` may know of `query`: `everybodys` is `MANAGE`, else it is one of their own.
fn known(query: &proto::AdminQuery, everybodys: bool, caller: Uuid) -> bool {
    everybodys || query.principal.parse::<Uuid>().is_ok_and(|p| p == caller)
}

/// The queries of `answers` that `caller` may see, the oldest first.
fn seen(answers: Vec<Vec<proto::AdminQuery>>, everybodys: bool, caller: Uuid) -> Vec<Live> {
    let mut sessions: HashMap<String, HashSet<String>> = HashMap::new();
    for query in answers
        .iter()
        .flatten()
        .filter(|q| known(q, everybodys, caller))
    {
        sessions
            .entry(query.query_id.clone())
            .or_default()
            .insert(query.session_id.clone());
    }
    let mut seen: Vec<Live> = answers
        .into_iter()
        .flatten()
        .filter_map(|query| {
            // One of no principal of the platform is the engine's own.
            let principal = query.principal.parse::<Uuid>().ok()?;
            known(&query, everybodys, caller).then(|| Live {
                submitted_at: query.submitted.as_ref().and_then(at),
                principal,
                cancellable: sessions.get(&query.query_id).is_none_or(|s| s.len() == 1),
                query,
            })
        })
        .collect();
    seen.sort_by(|a, b| a.key().cmp(&b.key()));
    seen
}

/// `GET /api/v1/w/{ws}/computes/{compute}/queries`.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<QueriesQuery>,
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
            let word = |of: &Value| of.as_str().map(str::to_owned);
            let after = match key.as_slice() {
                [submitted, session, id] => submitted.as_i64().zip(word(session)).zip(word(id)),
                // Another list's token.
                _ => None,
            };
            Some(after.ok_or_else(|| HttpError(page::no_longer_valid()))?)
        }
    };
    let compute = ready(&api, &caller, workspace_id, &name, "sessions", true).await?;
    let answers = live(&api, &compute).await?;
    let mut rows = seen(answers, compute.may(Privilege::Manage), caller.principal_id);
    if let Some(((submitted, session), id)) = &after {
        rows.retain(|q| q.key() > (*submitted, session.as_str(), id.as_str()));
    }
    let more = rows.len() > size;
    rows.truncate(size);
    let next_page_token = rows.last().filter(|_| more).map(|last| {
        let (submitted, session, id) = last.key();
        page::encode(
            vec![json!(submitted), json!(session), json!(id)],
            &filters,
            now,
        )
        .as_str()
        .to_owned()
    });
    let names = principals(&api, &caller, rows.iter().map(|q| q.principal)).await?;
    let items = rows
        .into_iter()
        .map(|q| {
            let said = |word: String| Some(word).filter(|w| !w.is_empty());
            Ok(ComputeQuery {
                principal: names
                    .get(&q.principal)
                    .cloned()
                    .ok_or_else(|| internal("a query's principal"))?,
                state: q.query.state,
                statement_class: said(q.query.statement_class),
                text: said(mask_literals(&q.query.text)),
                submitted_at: q.submitted_at.map(|t| t.to_string()),
                started_at: q.query.started.as_ref().and_then(at).map(|t| t.to_string()),
                cancellable: q.cancellable,
                session_id: q.query.session_id,
                id: q.query.query_id,
            })
        })
        .collect::<Result<Vec<_>, HttpError>>()?;
    Ok(no_store(
        ApiJson(ComputeQueryList {
            items,
            next_page_token,
        })
        .into_response(),
    ))
}

/// `POST /api/v1/w/{ws}/computes/{compute}/sessions/{session}/queries/{query}:cancel`.
pub(super) async fn cancel(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String, String, String)>, PathRejection>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    no_fields(&body).map_err(HttpError)?;
    let Path((ws, name, session, query)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let named = Named { session, query };
    let (compute_id, found) = match holder(&api, &caller, workspace_id, &name, named).await {
        Ok(found) => found,
        Err(error) => {
            let at = (workspace_id, name.as_str());
            let route = &super::CANCEL_QUERY;
            return Err(sessions::unmade(&api, &caller, at, &recorder, route, error).await);
        }
    };
    let key = ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id,
    };
    // In a task of its own, so that a dropped request does not cancel the query without its record.
    tokio::spawn(async move {
        let by = (&recorder, reservation.as_ref());
        end(&api, &caller, &key, &found, by).await
    })
    .await
    .map_err(|e| internal(during("the cancel's handler: ", &e)))?
}

/// Where a query is live, by the lists of a compute's members.
struct Place {
    /// The query named, and its member by its place in [`Ready::members`].
    found: Option<(usize, proto::AdminQuery)>,
    /// The queries of other sessions with the same id.
    others: Vec<proto::AdminQuery>,
}

impl Place {
    fn of(named: &Named, answers: Vec<Vec<proto::AdminQuery>>) -> Self {
        let mut place = Self {
            found: None,
            others: Vec::new(),
        };
        for (member, queries) in answers.into_iter().enumerate() {
            for query in queries.into_iter().filter(|q| q.query_id == named.query) {
                if query.session_id == named.session {
                    place.found = Some((member, query));
                } else {
                    place.others.push(query);
                }
            }
        }
        place
    }

    /// Refuses a query whose id is live in another session too; the refusal names that session's query only to a
    /// caller who may know of it.
    fn alone(&self, everybodys: bool, caller: Uuid) -> Result<(), HttpError> {
        if self.others.is_empty() {
            return Ok(());
        }
        let told = self.others.iter().any(|q| known(q, everybodys, caller));
        Err(conflict(if told {
            "Another session on this compute runs a query with the same id, and the engine cannot tell them apart. \
             Close the session to stop this query."
        } else {
            NOT_ALONE
        }))
    }
}

/// The refusal of a cancel that the engine cannot do, without why.
const NOT_ALONE: &str =
    "The engine cannot cancel this query on its own. Close the session to stop it.";

fn conflict(message: &'static str) -> HttpError {
    HttpError(ApiError::new(ErrorCode::Conflict, message))
}

/// A query that `holder` found, and whom the cancel is for.
struct Found {
    member: AdminMember,
    named: Named,
    /// Whether the caller may see everybody's queries.
    everybodys: bool,
}

/// The compute `name` and its member that has the query `named`, when the caller may cancel it.
async fn holder(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
    named: Named,
) -> Result<(Uuid, Found), HttpError> {
    let compute = ready(api, caller, workspace_id, name, "sessions", true).await?;
    let place = Place::of(&named, live(api, &compute).await?);
    let everybodys = compute.may(Privilege::Manage);
    let (member, query) = place
        .found
        .as_ref()
        // One of no principal of the platform is the engine's own.
        .filter(|(_, query)| query.principal.parse::<Uuid>().is_ok())
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if !known(query, everybodys, caller.principal_id) {
        // Answers as one that is not there; the refusal has its audit record.
        return Err(others(compute.compute_id));
    }
    place.alone(everybodys, caller.principal_id)?;
    let member = compute
        .members
        .get(*member)
        .cloned()
        .ok_or_else(|| internal("a query's member"))?;
    let found = Found {
        member,
        named,
        everybodys,
    };
    Ok((compute.compute_id, found))
}

/// The cancel, its operation, its record and its answer, in one transaction.
async fn end(
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    on: &Found,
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
            &super::CANCEL_QUERY,
            &Changed {
                details: &[
                    ("session", on.named.session.as_str()),
                    ("query", on.named.query.as_str()),
                ],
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
    on: &Found,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
    let named = &on.named;
    let scope = Scope::Workspace(key.workspace_id);
    let target = ResourceRef::of(ComputeId::from_uuid(key.compute_id));
    let made = operation::create(
        tx,
        key.org_id,
        scope,
        CANCEL_KIND,
        target,
        caller.principal_id,
    )
    .await
    .map_err(HttpError)?;
    operation::start(tx, scope, made.id)
        .await
        .map_err(HttpError)?;
    let operation_id = made.id.to_string();
    let details = [
        ("operation", operation_id.as_str()),
        ("session", named.session.as_str()),
        ("query", named.query.as_str()),
    ];
    record(recorder, tx, &super::CANCEL_QUERY, key, &[], &details).await?;
    let done = operation::finish(tx, scope, made.id, &Outcome::Succeeded(None))
        .await
        .map_err(HttpError)?;
    let answer = answer(tx, reservation, key, &done)
        .await
        .map_err(HttpError)?;
    // Last, so that whatever fails before it leaves the query running.
    let admin = client(api, &on.member).await?;
    let place = async || {
        asked(admin.queries())
            .await
            .map(|queries| Place::of(named, vec![queries]))
            .map_err(|e| e.answer())
    };
    let now = place().await?;
    if now.found.is_none() {
        // It ended by itself, and its id may be another query's now.
        return Ok(answer);
    }
    now.alone(on.everybodys, caller.principal_id)?;
    let cancelled = match asked(admin.cancel_query(&named.query, &operation_id)).await {
        Ok(cancelled) => cancelled,
        // The engine may have done it and its answer was lost: a query that is gone needs no second try.
        Err(unread) => match place().await {
            Ok(now) if now.found.is_none() => true,
            _ => return Err(unread.answer()),
        },
    };
    // Not there to cancel: it ended by itself, or the engine looked at another session's query with this id.
    if !cancelled && place().await?.found.is_some() {
        return Err(conflict(NOT_ALONE));
    }
    Ok(answer)
}

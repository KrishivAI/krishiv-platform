// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/queries` and `POST …/sessions/{session}/queries/{query}:cancel`: the queries
//! running or queued on a compute, however they came in, read from its members' `ListQueries` when they are asked for,
//! and the cancel of one.
//!
//! Listing one's own queries takes `RUN`, everybody's takes `MANAGE`, as for the sessions. The list merges every member
//! of the compute and fails as a whole when one does not answer: without that member's queries it would look complete.
//! A query's text is masked here ([`mask_literals`]), the caller's own too, as in the query history: the engine gives it
//! as written unless its own configuration masks it. What has ended is in the query history, not here.
//!
//! Cancelling one's own query takes `RUN`, another's takes `MANAGE`; another's without it answers as one that is not
//! there, as for a session. A query id is unique only within its session, so the engine is asked by both, and another
//! session's query with the same id runs on.
//!
//! A cancel cannot be taken back, so its operation, its audit record and its answer are committed before the engine is
//! asked, and the operation's end with its own record after. The answer is the operation as it was accepted; the
//! request waits for the end, so the operation has ended when it is first read. It ends `succeeded` when the query no
//! longer runs, whoever ended it. When the engine did not find the query, or its answer was lost, its queries are read
//! again: one that is still there ends the operation `failed`. An operation whose end was not written, because the
//! process stopped or the database could not be reached, is ended `failed` by [`QueryCancels`], since what the engine
//! did is not known then.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, HttpError, new_support_id, page};
use krishiv_platform_engine_client::{AdminClient, proto};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::sql_mask::mask_literals;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, OperationId, PageSize, PageToken, PlatformId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::act::answer;
use super::audit::{attempted, others, record};
use super::engine_views::{Ready, asked, client, ready};
use super::read::{no_store, workspace};
use super::sessions::{SessionPrincipal, at, principals};
use super::wire::Privilege;
use super::{ComputeApi, caller, during, internal, invalid, sessions};
use crate::claims::ComputeKey;
use crate::operations;

/// How long a cancel may be `running` before [`QueryCancels`] ends it: far longer than its request asks the engine.
const CANCEL_LEFT: SignedDuration = SignedDuration::from_mins(5);
/// How many cancels one step of [`QueryCancels`] ends.
const CANCEL_BATCH: i64 = 100;

/// The query as the path names it.
struct Named {
    session: String,
    query: String,
}

impl Named {
    /// It in a member's `queries`, if it is there.
    fn among<'a>(&self, queries: &'a [proto::AdminQuery]) -> Option<&'a proto::AdminQuery> {
        queries
            .iter()
            .find(|q| q.query_id == self.query && q.session_id == self.session)
    }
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
    let mut seen: Vec<Live> = answers
        .into_iter()
        .flatten()
        .filter_map(|query| {
            // One of no principal of the platform is the engine's own.
            let principal = query.principal.parse::<Uuid>().ok()?;
            known(&query, everybodys, caller).then(|| Live {
                submitted_at: query.submitted.as_ref().and_then(at),
                principal,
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
    // In a task of its own, so that a dropped request does not leave the operation without its end.
    tokio::spawn(async move {
        let by = (&recorder, reservation.as_ref());
        end(&api, &caller, &key, &found, by).await
    })
    .await
    .map_err(|e| internal(during("the cancel's handler: ", &e)))?
}

/// A query that `holder` found, and the way to its member.
struct Found {
    admin: AdminClient,
    named: Named,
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
    let answers = live(api, &compute).await?;
    let (member, query) = compute
        .members
        .iter()
        .zip(&answers)
        .find_map(|(member, queries)| Some((member, named.among(queries)?)))
        // One of no principal of the platform is the engine's own.
        .filter(|(_, query)| query.principal.parse::<Uuid>().is_ok())
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if !known(query, compute.may(Privilege::Manage), caller.principal_id) {
        // Answers as one that is not there; the refusal has its audit record.
        return Err(others(compute.compute_id));
    }
    let admin = client(api, member).await?;
    Ok((compute.compute_id, Found { admin, named }))
}

/// The accept of the cancel, the cancel and its end, in this order.
async fn end(
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    on: &Found,
    by: (&Recorder, Option<&Reservation>),
) -> Result<Response, HttpError> {
    let (id, answer) = accept(api, caller, key, &on.named, by).await?;
    let outcome = asked_to_end(on).await;
    if let Err(e) = ended(&api.store, key, id, &outcome).await {
        // `QueryCancels` ends it later.
        tracing::warn!(
            compute_id = %key.compute_id,
            workspace_id = %key.workspace_id,
            cause = %krishiv_platform_api::store_cause(&e),
            "the end of a query's cancel was not written"
        );
    }
    Ok(answer.into_response())
}

/// The cancel's operation, its record and its answer, committed.
async fn accept(
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    named: &Named,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<(OperationId, StoredAnswer), HttpError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(internal)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await?;
    let made = accept_in(attempt.tx(), caller, key, named, (recorder, reservation)).await;
    attempt
        .end(
            recorder,
            &super::CANCEL_QUERY,
            &Changed {
                details: &[
                    ("session", named.session.as_str()),
                    ("query", named.query.as_str()),
                ],
                ..attempted(Some(&id), None)
            },
            made,
        )
        .await
}

async fn accept_in(
    tx: &mut TenantTx,
    caller: &Caller,
    key: &ComputeKey,
    named: &Named,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<(OperationId, StoredAnswer), HttpError> {
    let scope = Scope::Workspace(key.workspace_id);
    let target = ResourceRef::of(ComputeId::from_uuid(key.compute_id));
    let made = operation::create(
        tx,
        key.org_id,
        scope,
        operations::QUERY_CANCEL,
        target,
        caller.principal_id,
    )
    .await
    .map_err(HttpError)?;
    let started = operation::start(tx, scope, made.id)
        .await
        .map_err(HttpError)?;
    let operation_id = started.id.to_string();
    let details = [
        ("operation", operation_id.as_str()),
        ("session", named.session.as_str()),
        ("query", named.query.as_str()),
    ];
    record(recorder, tx, &super::CANCEL_QUERY, key, &[], &details).await?;
    let answer = answer(tx, reservation, key, &started)
        .await
        .map_err(HttpError)?;
    Ok((started.id, answer))
}

/// Asks the engine to cancel the query, and how that ended.
async fn asked_to_end(on: &Found) -> Outcome {
    let named = &on.named;
    let answer = asked(on.admin.cancel_query(&named.session, &named.query)).await;
    if matches!(answer, Ok(true)) {
        return Outcome::Succeeded(None);
    }
    // It ended by itself, or the answer was lost and the engine may have done it.
    match asked(on.admin.queries()).await {
        Ok(queries) if named.among(&queries).is_none() => Outcome::Succeeded(None),
        Ok(_) if answer.is_ok() => failed(
            ErrorCode::Conflict,
            "The engine did not cancel the query, and it still runs.",
            "Try again, or close the session to stop it.",
        ),
        _ => failed(
            ErrorCode::Unavailable,
            "The compute's engine did not answer the cancel.",
            "The query may still run: look at the compute's queries and try again.",
        ),
    }
}

/// The outcome with this error object.
fn failed(code: ErrorCode, message: &str, hint: &str) -> Outcome {
    Outcome::Failed(json!({
        "code": code,
        "message": message,
        "hint": hint,
        "support_id": new_support_id().to_string(),
    }))
}

/// Ends the cancel `id` and writes the record of its end, unless it has ended.
async fn ended(
    store: &Store,
    key: &ComputeKey,
    id: OperationId,
    outcome: &Outcome,
) -> Result<(), StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    operations::finish_open(&mut tx, key, id.as_uuid(), outcome).await?;
    tx.commit().await
}

/// Ends the cancels whose request could not write their end ([the module](self)).
#[derive(Debug, Clone)]
struct QueryCancels {
    store: Store,
}

/// The housekeeping work of the queries' cancels.
#[must_use]
pub fn query_cancels_work(store: &Store) -> Arc<dyn Work> {
    Arc::new(QueryCancels {
        store: store.clone(),
    })
}

impl QueryCancels {
    /// Reads in `tx` and ends each in its workspace's own transaction, as the loop's role may not write `operations`.
    async fn step(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let before = now
            .checked_sub(CANCEL_LEFT)
            .map_err(|e| StoreError::Refused(format!("query cancels: {now}: {e}")))?;
        sqlx::query(
            "SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)",
        )
        .execute(&mut **tx)
        .await?;
        // The kind as text, as the partial index has it.
        let left = sqlx::query_as::<_, (Uuid, Uuid, Uuid, Uuid)>(
            "SELECT org_id, workspace_id, target_id, id FROM operations \
             WHERE kind = 'compute.query_cancel' AND state = 'running' \
               AND created_at <= to_timestamp($1::bigint / 1000000.0) \
             ORDER BY created_at LIMIT $2",
        )
        .bind(before.as_microsecond())
        .bind(CANCEL_BATCH)
        .fetch_all(&mut **tx)
        .await?;
        let more = i64::try_from(left.len()).is_ok_and(|n| n == CANCEL_BATCH);
        // One that cannot be ended does not keep the others.
        let mut first = Ok(());
        for (org_id, workspace_id, compute_id, id) in left {
            let key = ComputeKey {
                org_id,
                workspace_id,
                compute_id,
            };
            let outcome = failed(
                ErrorCode::Unavailable,
                "Whether the query was cancelled is not known.",
                "Look at the compute's queries and cancel it again if it still runs.",
            );
            let end = ended(&self.store, &key, OperationId::from_uuid(id), &outcome).await;
            first = first.and(end);
        }
        first?;
        Ok(if more { Step::More } else { Step::Done })
    }
}

impl Work for QueryCancels {
    fn name(&self) -> &'static str {
        "computes.query_cancels"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now))
    }
}

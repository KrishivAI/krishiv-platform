// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST …/computes/{compute}/sessions/{session}/queries/{query}:cancel`: cancels one query running or queued on a
//! compute, through the engine's admin `CancelQuery`, however it came in.
//!
//! Cancelling one's own query takes `RUN`, another's takes `MANAGE`; another's without it answers as one that is not
//! there, as for a session. The engine names a query by its id alone, and an id is unique only within its session, so
//! an id that is live in two sessions is refused: the engine would choose which of the two it cancels.
//!
//! The engine is asked inside the transaction that writes the operation, its audit record and its answer, as for the
//! close of a session. A query that ends by itself meanwhile is cancelled too.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::idempotency::{IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId};
use uuid::Uuid;

use super::act::answer;
use super::audit::{attempted, record};
use super::engine_views::{AdminMember, asked, client, ready};
use super::read::workspace;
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
    let (compute_id, member) = match holder(&api, &caller, workspace_id, &name, &named).await {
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
        end(&api, &caller, &key, (&member, &named), by).await
    })
    .await
    .map_err(|e| internal(during("the cancel's handler: ", &e)))?
}

/// The compute `name` and its member that has the query `named`, when the caller may cancel it.
async fn holder(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
    named: &Named,
) -> Result<(Uuid, AdminMember), HttpError> {
    let compute = ready(api, caller, workspace_id, name, "sessions", true).await?;
    let mut clients = Vec::with_capacity(compute.members.len());
    for member in &compute.members {
        clients.push(client(api, member).await?);
    }
    let answers = asked(async {
        let mut answers = Vec::with_capacity(clients.len());
        for client in &clients {
            answers.push(client.queries().await?);
        }
        Ok(answers)
    })
    .await
    .map_err(|e| e.answer())?;
    let mut found = None;
    let mut shared = false;
    for (member, queries) in answers.into_iter().enumerate() {
        for query in queries.into_iter().filter(|q| q.query_id == named.query) {
            if query.session_id == named.session {
                found = Some((member, query));
            } else {
                shared = true;
            }
        }
    }
    let everybodys = compute.may(Privilege::Manage);
    let member = found
        .filter(|(_, query)| {
            // One of no principal of the platform is the engine's own.
            query
                .principal
                .parse::<Uuid>()
                .is_ok_and(|p| everybodys || p == caller.principal_id)
        })
        .and_then(|(member, _)| compute.members.get(member).cloned())
        // Another's query, for a caller without `MANAGE`, answers as one that is not there.
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if shared {
        return Err(HttpError(ApiError::new(
            ErrorCode::Conflict,
            "Another session on this compute runs a query with the same id, and the engine cannot tell them apart. \
             Close the session to stop this query.",
        )));
    }
    Ok((compute.compute_id, member))
}

/// The cancel, its operation, its record and its answer, in one transaction.
async fn end(
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    on: (&AdminMember, &Named),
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
            &attempted(Some(&id), None),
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
    (member, named): (&AdminMember, &Named),
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, HttpError> {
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
    // Last, so that whatever fails before it leaves the query running. `false` is a query that ended by itself.
    let admin = client(api, member).await?;
    asked(admin.cancel_query(&named.query, &operation_id))
        .await
        .map_err(|e| e.answer())?;
    Ok(answer)
}

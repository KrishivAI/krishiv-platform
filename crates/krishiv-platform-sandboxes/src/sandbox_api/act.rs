// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST …/sandboxes/{sandbox}:stop`.
//!
//! The answer is `202` with an operation. The stop, the operation, its place on the sandbox's row, the audit record
//! and the request's idempotency answer are one transaction; the manager ends the operation when the sandbox is
//! destroyed ([`crate::store::end_operation`]). A second stop answers with the first one's operation, and a stop of a
//! sandbox that is gone with one that has succeeded.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder, record_operation_end};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, Operation, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::sandboxes::{SandboxKey, StopReason};
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId};

use super::{STOP, SandboxApi, caller, read, server};
use crate::row::{Row, stop_word};
use crate::store;

/// The kind of a stop's operation.
pub const STOP_KIND: &str = "sandbox.stop";

/// `POST …/sandboxes/{sandbox}:stop`.
pub(super) async fn stop(
    State(api): State<SandboxApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    IdempotentRequest(reservation): IdempotentRequest,
    body: Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let key = read::key(&caller, path)?;
    no_fields(&body).map_err(HttpError)?;
    // A task of its own: a caller that goes away does not cut the transaction short.
    tokio::spawn(async move { ask(&api, &caller, &key, &recorder, reservation.as_ref()).await })
        .await
        .map_err(|e| {
            HttpError(server(if e.is_panic() {
                "the stop's handler panicked"
            } else {
                "the stop's handler was cancelled"
            }))
        })?
        .map_err(HttpError)
}

async fn ask(
    api: &SandboxApi,
    caller: &Caller,
    key: &SandboxKey,
    recorder: &Recorder,
    reservation: Option<&Reservation>,
) -> Result<Response, ApiError> {
    // Before the transaction: the answer needs a connection of its own.
    let manages = api.access.manages(caller, key.workspace).await?;
    let tx = api
        .store
        .workspace(key.org.as_uuid(), key.workspace.as_uuid())
        .await
        .map_err(server)?;
    let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
    let made = ask_in(
        attempt.tx(),
        (caller, manages),
        key,
        api.clock.now(),
        (recorder, reservation),
    )
    .await;
    let id = key.id.to_string();
    attempt
        .end(recorder, &STOP, &change(&id, &[]), made.map_err(HttpError))
        .await
        .map(IntoResponse::into_response)
        .map_err(|e| e.0)
}

async fn ask_in(
    tx: &mut TenantTx,
    (caller, manages): (&Caller, bool),
    key: &SandboxKey,
    now: jiff::Timestamp,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<StoredAnswer, ApiError> {
    let row = store::lock(tx, key).await.map_err(server)?;
    let row = row.ok_or_else(ApiError::not_found)?;
    let reason = reason(&row, caller, manages)?;
    let scope = Scope::Workspace(key.workspace.as_uuid());
    let operation = if let Some(op) = in_flight(tx, scope, row.operation).await? {
        accepted(recorder, tx, key, reason, op.id).await?;
        op
    } else {
        let stopped = store::stop_in(tx, key, reason, now).await.map_err(server)?;
        let target = ResourceRef::of(key.id);
        let org = key.org.as_uuid();
        let made =
            operation::create(tx, org, scope, STOP_KIND, target, caller.principal_id).await?;
        accepted(recorder, tx, key, reason, made.id).await?;
        // A row that is over keeps no operation: no pass of the manager comes to end it.
        if !stopped && row.state.is_final() {
            let outcome = Outcome::Succeeded(None);
            let ended = operation::finish(tx, scope, made.id, &outcome).await?;
            record_operation_end(tx, scope, &ended, &outcome, None).await?;
            ended
        } else {
            // One it named before is no longer kept: an operation is removed some days after it has ended.
            store::name_operation(tx, key, made.id, row.operation)
                .await
                .map_err(server)?;
            operation::start(tx, scope, made.id).await?
        }
    };
    answer(tx, reservation, key, &operation).await
}

/// Why this caller may stop it. The owner's own stop is the owner's, also when they manage the workspace.
fn reason(row: &Row, caller: &Caller, manages: bool) -> Result<StopReason, ApiError> {
    if row.owner == caller.principal_id {
        Ok(StopReason::Owner)
    } else if manages {
        Ok(StopReason::Admin)
    } else {
        Err(ApiError::hidden())
    }
}

/// The operation the row names, when it has one that this workspace still keeps.
async fn in_flight(
    tx: &mut TenantTx,
    scope: Scope,
    named: Option<OperationId>,
) -> Result<Option<Operation>, ApiError> {
    let Some(id) = named else {
        return Ok(None);
    };
    match operation::get(tx, scope, id).await {
        Ok(op) => Ok(Some(op)),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

async fn accepted(
    recorder: &Recorder,
    tx: &mut TenantTx,
    key: &SandboxKey,
    reason: StopReason,
    operation: OperationId,
) -> Result<(), ApiError> {
    let id = key.id.to_string();
    let operation = operation.to_string();
    let details = [
        ("operation", operation.as_str()),
        ("state", "accepted"),
        ("reason", stop_word(reason)),
    ];
    recorder
        .record(tx, &STOP, &change(&id, &details))
        .await
        .map_err(|e| e.0)
}

const fn change<'a>(id: &'a str, details: &'a [(&'a str, &'a str)]) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "sandbox",
            id: Some(id),
            name: None,
        },
        changes: &[],
        details,
        compute_id: None,
    }
}

async fn answer(
    tx: &mut TenantTx,
    reservation: Option<&Reservation>,
    key: &SandboxKey,
    operation: &Operation,
) -> Result<StoredAnswer, ApiError> {
    let body =
        serde_json::to_value(operation).map_err(|_| server("an operation's answer as JSON"))?;
    let location = format!("/api/v1/w/{}/operations/{}", key.workspace, operation.id);
    let answer = StoredAnswer::new(StatusCode::ACCEPTED, body).location(location);
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok(answer)
}

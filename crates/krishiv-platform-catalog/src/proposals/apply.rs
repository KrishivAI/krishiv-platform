// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A person's decision on an open proposal. An accepted `api` proposal is applied in the transaction that approves it,
//! as the approver: the same code as the API route, so the same checks and the same records, with the agent named on
//! the `proposal.apply` record.
//!
//! A change that the operation refuses leaves the proposal `failed` with the refusal's error class; a failure of the
//! server leaves it open.

use krishiv_platform_agent::api::WriteContextItem;
use krishiv_platform_agent::proposal::ProposalKind;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{HttpError, IfMatch};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{
    ActorKind, AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_types::{
    ApiError, ContextItemId, ErrorCode, PersonId, PlatformId, ProposalId, ServicePrincipalId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::events;
use super::store::{self, ProposalRow, StoredPayload};
use crate::context::check::checked;
use crate::context::routes::{delete_in, update_in};

/// The class of a decision on a proposal that no longer takes one.
pub const PROPOSAL_NOT_APPROVABLE: &str = "KRISHIV_PROPOSAL_NOT_APPROVABLE";

/// Who decides, on what, and with which request.
#[derive(Debug, Clone, Copy)]
pub struct Decision<'a> {
    /// The workspace the request names.
    pub workspace: Uuid,
    /// The proposal.
    pub id: Uuid,
    /// The person deciding.
    pub approver: Uuid,
    /// The request's recorder.
    pub recorder: &'a Recorder,
}

fn failed(error: impl Into<krishiv_platform_store::StoreError>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "The server failed to answer.")
            .with_cause(krishiv_platform_api::store_cause(&error.into())),
    )
}

/// Refuses a caller who is not a person: an agent never decides.
async fn require_person(tx: &mut TenantTx, id: Uuid) -> Result<(), HttpError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(failed)?;
    if kind.as_deref() == Some("person") {
        return Ok(());
    }
    Err(HttpError(ApiError::new(
        ErrorCode::PermissionDenied,
        "Only a person can decide on a proposal.",
    )))
}

/// Refuses to accept a proposal whose object is not the workspace the route's `manage` check was made on. An error
/// here rolls the approval back.
fn require_object(row: &ProposalRow, workspace: Uuid) -> Result<(), HttpError> {
    if row.object_type == "workspace"
        && krishiv_platform_api::operation_routes::workspace_of(&row.object_id).ok()
            == Some(workspace)
    {
        return Ok(());
    }
    Err(HttpError(ApiError::new(
        ErrorCode::PermissionDenied,
        "The proposal's object is not this workspace, so it cannot be accepted here.",
    )))
}

/// Why a decision changed nothing: the proposal is absent, or in a state that takes none.
async fn not_decided(tx: &mut TenantTx, id: Uuid) -> HttpError {
    match store::get(tx, id).await {
        Ok(Some(row)) => {
            let state = if row.state == krishiv_platform_agent::proposal::ProposalState::Open {
                json!("expired")
            } else {
                json!(row.state)
            };
            HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    format!(
                        "The proposal is {}, so it cannot be decided on.",
                        state.as_str().unwrap_or("not open")
                    ),
                )
                .with_class(PROPOSAL_NOT_APPROVABLE, None),
            )
        }
        Ok(None) => HttpError(ApiError::not_found()),
        Err(error) => failed(error),
    }
}

/// Approves the proposal and applies its change.
///
/// # Errors
/// The caller is not a person, the proposal takes no decision, or the server failed; nothing is then changed.
pub async fn accept(
    tx: &mut TenantTx,
    decision: &Decision<'_>,
    entry: &'static krishiv_platform_api::RouteEntry,
) -> Result<ProposalRow, HttpError> {
    let Decision {
        workspace,
        id,
        approver,
        recorder,
    } = *decision;
    require_person(tx, approver).await?;
    let Some(row) = store::approve(tx, id, approver).await.map_err(failed)? else {
        return Err(not_decided(tx, id).await);
    };
    require_object(&row, workspace)?;
    let text = ProposalId::from_uuid(id).to_string();
    recorder
        .record(tx, entry, &super::routes::on_proposal(&text))
        .await?;
    let actor = json!({ "principal_id": approver.to_string() });
    events::emit(tx, workspace, "proposal.approved", &row, &actor)
        .await
        .map_err(failed)?;

    sqlx::query("SAVEPOINT apply")
        .execute(&mut **tx)
        .await
        .map_err(failed)?;
    let error_class = match apply(tx, &row, workspace, recorder).await {
        Ok(()) => None,
        Err(HttpError(error)) if error.status() < 500 => {
            sqlx::query("ROLLBACK TO SAVEPOINT apply")
                .execute(&mut **tx)
                .await
                .map_err(failed)?;
            Some(class_of(&error))
        }
        Err(error) => return Err(error),
    };
    let done = store::finish(tx, id, error_class.as_deref())
        .await
        .map_err(failed)?;
    record_apply(tx, &done, decision).await?;
    let kind = if error_class.is_none() {
        "proposal.applied"
    } else {
        "proposal.failed"
    };
    events::emit(tx, workspace, kind, &done, &actor)
        .await
        .map_err(failed)?;
    Ok(done)
}

/// Rejects the proposal.
///
/// # Errors
/// The caller is not a person, the proposal takes no decision, or the server failed; nothing is then changed.
pub async fn reject(
    tx: &mut TenantTx,
    decision: &Decision<'_>,
    entry: &'static krishiv_platform_api::RouteEntry,
) -> Result<ProposalRow, HttpError> {
    require_person(tx, decision.approver).await?;
    let Some(row) = store::reject(tx, decision.id, decision.approver)
        .await
        .map_err(failed)?
    else {
        return Err(not_decided(tx, decision.id).await);
    };
    let text = ProposalId::from_uuid(decision.id).to_string();
    decision
        .recorder
        .record(tx, entry, &super::routes::on_proposal(&text))
        .await?;
    let actor = json!({ "principal_id": decision.approver.to_string() });
    events::emit(tx, decision.workspace, "proposal.rejected", &row, &actor)
        .await
        .map_err(failed)?;
    Ok(row)
}

/// The error class of a refused change, or its code when it has none.
fn class_of(error: &ApiError) -> String {
    error.class().map_or_else(
        || match serde_json::to_value(error.code()) {
            Ok(Value::String(code)) => code,
            _ => "unknown".to_owned(),
        },
        str::to_owned,
    )
}

/// The `proposal.apply` record: the approver as the principal, the agent as the actor. The changed operation is the
/// `target` detail: `operation` names a long-running operation.
/// Its outcome is `allowed` whether or not the change was made, for the approver was let decide; a refused change is
/// told apart by the `error_class` detail.
async fn record_apply(
    tx: &mut TenantTx,
    row: &ProposalRow,
    decision: &Decision<'_>,
) -> Result<(), HttpError> {
    let id = ProposalId::from_uuid(row.id).to_string();
    let approver = PersonId::from_uuid(decision.approver).to_string();
    let agent = ServicePrincipalId::from_uuid(row.proposer_id).to_string();
    let mut details: Vec<(&str, &str)> = vec![("target", &row.target)];
    if let Some(class) = &row.error_class {
        details.push(("error_class", class));
    }
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "proposal.apply",
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: &approver,
        name: None,
        kind: PrincipalKind::Person,
    });
    record.actor = Some(Party {
        id: &agent,
        name: Some(&row.proposer_name),
        kind: ActorKind::Agent,
    });
    record.object = Some(Object {
        kind: ProposalId::KIND.name,
        id: Some(&id),
        name: None,
    });
    record.details = &details;
    decision.recorder.fill(&mut record);
    write_record(tx, &record).await.map(|_| ()).map_err(failed)
}

/// An `api` proposal's arguments: the operation's path, body and `If-Match`, as an HTTP call names them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    path: ItemPath,
    body: Option<Value>,
    if_match: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemPath {
    ws: String,
    item: String,
}

fn unusable(problem: &str) -> HttpError {
    HttpError(ApiError::new(
        ErrorCode::InvalidRequest,
        format!("The proposal's arguments cannot be used: {problem}"),
    ))
}

/// Makes the proposed change in `tx` as the approver.
async fn apply(
    tx: &mut TenantTx,
    row: &ProposalRow,
    workspace: Uuid,
    recorder: &Recorder,
) -> Result<(), HttpError> {
    let stored = store::payload(tx, row.id).await.map_err(failed)?;
    let (ProposalKind::Api, Some(StoredPayload::Here(arguments))) = (row.kind, stored) else {
        return Err(unusable("this kind of proposal cannot be applied yet."));
    };
    let arguments: Arguments = serde_json::from_value(arguments)
        .map_err(|_| unusable("they take `path`, `body` and `if_match`."))?;
    if krishiv_platform_api::operation_routes::workspace_of(&arguments.path.ws).ok()
        != Some(workspace)
    {
        return Err(unusable("`path.ws` is not this workspace."));
    }
    let item = arguments
        .path
        .item
        .parse::<ContextItemId>()
        .map_err(|_| HttpError(ApiError::not_found()))?
        .as_uuid();
    let if_match = arguments
        .if_match
        .map(|text| {
            axum::http::HeaderValue::from_str(&text)
                .map_err(|_| unusable("`if_match` is not an `ETag`."))
        })
        .transpose()?;
    let if_match = IfMatch::parse(if_match.as_ref()).map_err(HttpError)?;
    match (row.target.as_str(), arguments.body) {
        ("update_context_item", Some(body)) => {
            let body: WriteContextItem = serde_json::from_value(body)
                .map_err(|_| unusable("`body` is not a context item."))?;
            let new = checked(body).map_err(HttpError)?;
            update_in(tx, item, &new, &if_match, recorder)
                .await
                .map(|_| ())
        }
        ("delete_context_item", None) => delete_in(tx, item, &if_match, recorder).await,
        _ => Err(unusable(
            "the operation or its `body` is not one that can be applied.",
        )),
    }
}

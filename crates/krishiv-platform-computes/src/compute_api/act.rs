// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /computes/{compute}:start`, `:stop`, `:restart` and `:resize` (CM-T11 slice 1b, KB1-g part D): each answers `202` with TA4.8's
//! operation and its `Location`, the ask, the operation and the request's idempotency answer committed in one
//! transaction of the workspace ([`crate::start`]'s `*_in` paths lock the claim row first, so the operation
//! column of [`crate::operations`] is read and written under that lock).
//!
//! - `:start` (`RUN`): the start gate first; a refusal is `409` with its class and word and writes nothing. On a
//!   compute a running member serves, the operation is `succeeded` at once; on one with the same kind in flight
//!   (it is starting from an earlier `:start`), the answer is that operation (the same id); while a `:restart` is
//!   in flight, the answer is the restart's operation and its cause stays (Fable b3a6c1fb3, nit 7).
//! - `:stop` (`MANAGE`): a person's stop; with no live member the operation is `succeeded` at once.
//! - `:restart` (`MANAGE`): stop then start of a compute that should run; on a stopped one `409`
//!   `KRISHIV_COMPUTE_STATE_CONFLICT` *(mine: a stopped compute is started with `:start`)*; the gate runs first.
//! - `:resize` (`MANAGE`): `{"size": ...}`, a size open to new computes. The operation's `progress` is
//!   `{"mode": "replace" | "stop_start"}` from the `202` on ([`crate::replace::mode`]). On a stopped compute, or
//!   with the size it has, the operation is `succeeded` at once and one in flight is left alone. A `:start` while
//!   a resize is in flight answers the resize's operation.
//!
//! An ask of one kind while another kind's operation is in flight ends that one `cancelled` (its intent was
//! replaced). The pass ends a stored operation ([`crate::reconcile`]).
//!
//! An ask that is taken leaves an audit record with the operation's id, also when it answers with the one in
//! flight; the operation's end leaves its own ([`crate::operations`]).
//!
//! **Not here yet:** the `engine_not_allowed` cause and its `KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED` answer
//! (the gate has no engine resolution yet); `KRISHIV_COMPUTE_STOPPED`'s message parameter (the refusal word): the
//! platform's `ApiError` carries a class and a SQLSTATE but no message parameters yet, so the word is only in the
//! message text.
//!
//! A `registered` compute refuses all four before any write (`KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND`): it is
//! somebody else's server.

use axum::Extension;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::SignedDuration;
use krishiv_platform_api::audited::{Attempt, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation::{self, Operation, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::no_fields;
use krishiv_platform_api::{Caller, HttpError, RouteEntry};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, OperationId, PlatformId, WorkspaceId,
};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::audit::{attempted, record};
use super::create::refused_field;
use super::wire::Privilege;
use super::{ComputeApi, Failure, caller, during, internal, invalid, object_body};
use crate::claims::{self, ComputeKey};
use crate::member::MemberState;
use crate::operations::{self, OperationKind};
use crate::refusal::GateRefusal;
use crate::registered;
use crate::replace::{self, Mode, Seat};
use crate::start::{self, AskError, AskedStart};
use crate::start_queue::Class;

/// `KRISHIV_COMPUTE_STATE_CONFLICT`: a `:restart` of a stopped compute.
pub(super) const KRISHIV_COMPUTE_STATE_CONFLICT: &str = "KRISHIV_COMPUTE_STATE_CONFLICT";

/// One of the four actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Start,
    Stop,
    Restart,
    Resize,
}

impl Act {
    const fn kind(self) -> OperationKind {
        match self {
            Self::Start => OperationKind::Start,
            Self::Stop => OperationKind::Stop,
            Self::Restart => OperationKind::Restart,
            Self::Resize => OperationKind::Resize,
        }
    }

    fn entry(self) -> &'static RouteEntry {
        match self {
            Self::Start => &super::START,
            Self::Stop => &super::STOP,
            Self::Restart => &super::RESTART,
            Self::Resize => &super::RESIZE,
        }
    }

    const fn needs(self) -> Privilege {
        match self {
            Self::Start => Privilege::Run,
            Self::Stop | Self::Restart | Self::Resize => Privilege::Manage,
        }
    }
}

macro_rules! handler {
    ($name:ident, $act:expr, $doc:literal) => {
        #[doc = $doc]
        pub(super) async fn $name(
            State(api): State<ComputeApi>,
            caught: Option<Extension<Caller>>,
            path: Result<Path<(String, String)>, PathRejection>,
            recorder: Recorder,
            IdempotentRequest(reservation): IdempotentRequest,
            body: Bytes,
        ) -> Result<Response, HttpError> {
            act(api, $act, caught, path, (recorder, reservation), &body).await
        }
    };
}

handler!(start, Act::Start, "`:start`.");
handler!(stop, Act::Stop, "`:stop`.");
handler!(restart, Act::Restart, "`:restart`.");
handler!(resize, Act::Resize, "`:resize`.");

/// The body of `:resize`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ComputeResize {
    /// A size of the install's list that is open to new computes.
    size: String,
}

/// The handler: the access check, then the request's own task, so a dropped request cannot split the ask from
/// its commit.
async fn act(
    api: ComputeApi,
    act: Act,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    (recorder, reservation): (Recorder, Option<Reservation>),
    body: &Bytes,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let size = if act == Act::Resize {
        Some(object_body::<ComputeResize>(body, "a compute resize (`size`)")?.size)
    } else {
        no_fields(body).map_err(HttpError)?;
        None
    };
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = ws
        .parse::<WorkspaceId>()
        .map(|w| w.as_uuid())
        .map_err(|e| invalid(e.to_string()))?;
    let (compute_id, backend) = find_backend(&api, &caller, workspace_id, &name).await?;
    let rights = api
        .access
        .privileges(&caller, workspace_id, compute_id)
        .await
        .map_err(HttpError)?;
    if !rights.contains(&Privilege::Use) {
        return Err(HttpError(unseen()));
    }
    if !rights.contains(&act.needs()) {
        let word = match act.needs() {
            Privilege::Run => "RUN",
            _ => "MANAGE",
        };
        return Err(HttpError(ApiError::permission_denied(
            format!("You need {word} on this compute."),
            serde_json::json!([]),
        )));
    }
    let size = size
        .map(|s| {
            let def = api.rules.sizes.for_new(&s);
            def.map(|d| d.name.clone())
                .map_err(|e| refused_field(e.error_class(), "size", format!("{e}.")))
        })
        .transpose()?;
    let outside = api.access.outside(&caller).await.map_err(HttpError)?;
    let key = ComputeKey {
        org_id: caller.org_id,
        workspace_id,
        compute_id,
    };
    tokio::spawn(async move {
        ask(
            &api,
            &caller,
            &key,
            (act, backend == "registered", size.as_deref()),
            &outside,
            (&recorder, reservation.as_ref()),
        )
        .await
    })
    .await
    .map_err(|e| internal(during("the action's handler: ", &e)))?
    .map_err(HttpError)
}

/// The `404` of a compute the path names: no live one has the name, or the caller may not see it. The answer and the
/// record of the refusal are the same.
pub(super) fn unseen() -> ApiError {
    ApiError::unseen_name(ComputeId::KIND.name, "USE")
}

/// The compute's id by its name's key; `404` when there is none (or it is deleted).
pub(super) async fn find(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
) -> Result<Uuid, HttpError> {
    find_backend(api, caller, workspace_id, name)
        .await
        .map(|(id, _)| id)
}

/// The compute's id and backend by its name's key; `404` when there is none (or it is deleted). The backend
/// never changes after the create (`PATCH` refuses it), so a later transaction may act on what this read.
async fn find_backend(
    api: &ComputeApi,
    caller: &Caller,
    workspace_id: Uuid,
    name: &str,
) -> Result<(Uuid, String), HttpError> {
    let name_key = api.access.name_key(name);
    let mut tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    let row = sqlx::query!(
        "SELECT id, backend FROM computes \
         WHERE org_id = $1 \
           AND workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND name_key = $2 AND deleted_at IS NULL",
        caller.org_id,
        name_key,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    row.map(|r| (r.id, r.backend))
        .ok_or_else(|| HttpError(unseen()))
}

/// `409` `KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND`: a `registered` compute is somebody else's server, so none of
/// the three actions is ours to run; nothing is written.
fn not_ours(act: Act) -> ApiError {
    let op = match act {
        Act::Start => registered::Operation::Start,
        Act::Stop => registered::Operation::Stop,
        Act::Restart => registered::Operation::Restart,
        Act::Resize => registered::Operation::Resize,
    };
    let refusal = registered::Refusal::Operation(op);
    ApiError::new(
        ErrorCode::Conflict,
        format!(
            "A registered compute is not run by Krishiv, so it has no {}; its owner runs it.",
            op.as_str()
        ),
    )
    .with_class(refusal.error_class(), None)
}

/// The ask, the operation and the answer, in one transaction.
async fn ask(
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    (act, registered, size): (Act, bool, Option<&str>),
    outside: &start::Outside,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<Response, ApiError> {
    let tx = api
        .store
        .workspace(key.org_id, key.workspace_id)
        .await
        .map_err(server)?;
    let id = ComputeId::from_uuid(key.compute_id).to_string();
    let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
    let made = if registered {
        Err(not_ours(act))
    } else {
        ask_in(
            attempt.tx(),
            api,
            caller,
            key,
            (act, size),
            outside,
            (recorder, reservation),
        )
        .await
    };
    let (made, asked) = match made {
        Ok((answer, asked)) => (Ok(answer), Some(asked)),
        Err(e) => (Err(e), None),
    };

    let on = attempted(Some(&id), None);
    let response = attempt
        .end(recorder, act.entry(), &on, made.map_err(HttpError))
        .await
        .map(IntoResponse::into_response)
        .map_err(|e| e.0)?;
    // Committed: a start that lost its place to this one is told at once, else its pass's timer does it.
    if let Some(asked) = asked {
        start::wake_displaced(&api.store, key, asked).await;
    }
    Ok(response)
}

/// The ask, in its transaction: the answer, and what the start path did (for [`start::wake_displaced`] after the
/// commit).
async fn ask_in(
    tx: &mut TenantTx,
    api: &ComputeApi,
    caller: &Caller,
    key: &ComputeKey,
    (act, size): (Act, Option<&str>),
    outside: &start::Outside,
    (recorder, reservation): (&Recorder, Option<&Reservation>),
) -> Result<(StoredAnswer, start::Asked), ApiError> {
    // The handler reads `size` for a resize.
    if act == Act::Resize {
        super::enforce::check_resize(tx, api, key, size.unwrap_or_default())
            .await
            .map_err(|e| e.0)?;
    }
    let asked = match act {
        Act::Start => {
            start::start_in(tx, key, AskedStart::Start, outside, &api.rules.admission).await
        }
        Act::Stop => start::ask_stop_in(tx, key, outside).await,
        Act::Restart => start::ask_restart_in(tx, key, outside).await,
        Act::Resize => start::ask_resize_in(tx, key, size.unwrap_or_default(), outside).await,
    };
    let asked = asked.map_err(|e| {
        if let AskError::Full(full) = &e {
            full.count(&api.metrics, AskedStart::Start.class());
        }
        refused(e)
    })?;
    let scope = Scope::Workspace(key.workspace_id);
    let kind = act.kind();
    // A resize with nothing to wait for (a compute that should not run, or a member of the stored size serves): it
    // changes no member, so it replaces no operation in flight.
    let same_size = act == Act::Resize && matches!(asked, start::Asked::Unchanged);
    let settled = act == Act::Resize
        && (!should_run(tx, key).await? || (same_size && there(tx, key, act).await?));
    let operation = match in_flight(tx, key).await? {
        // The same kind answers with the one in flight; so does a `:start` while a restart is in flight: the
        // restart's (or resize's) new member is the start asked (its cause is kept, `start::leave_cause`).
        Some(op)
            if OperationKind::of(&op.kind) == Some(kind)
                || (matches!(act, Act::Start)
                    && matches!(
                        OperationKind::of(&op.kind),
                        Some(OperationKind::Restart | OperationKind::Resize)
                    ))
                // The stored size again while no member of it serves: the start in flight brings one.
                || (same_size
                    && !settled
                    && matches!(
                        OperationKind::of(&op.kind),
                        Some(OperationKind::Start | OperationKind::Restart)
                    )) =>
        {
            if matches!(act, Act::Start) {
                wait_longer(tx, key, api.rules.admission.queue_wait()).await?;
            }
            accepted(recorder, tx, key, act, op.id).await?;
            op
        }
        prior => {
            if let Some(prior) = prior
                && !settled
            {
                operations::finish_open(tx, key, prior.id.as_uuid(), &Outcome::Cancelled)
                    .await
                    .map_err(server)?;
            }
            let made = operation::create(
                tx,
                key.org_id,
                scope,
                kind.as_str(),
                ResourceRef::of(ComputeId::from_uuid(key.compute_id)),
                caller.principal_id,
            )
            .await?;
            if act == Act::Resize {
                let progress = serde_json::json!({ "mode": mode(tx, api, key).await?.as_str() });
                operation::report(tx, scope, made.id, Some(&progress)).await?;
            }
            accepted(recorder, tx, key, act, made.id).await?;
            if settled {
                operations::finish(tx, key, made.id, &Outcome::Succeeded(None)).await?
            } else if there(tx, key, act).await? {
                operations::clear(tx, key).await.map_err(server)?;
                operations::finish(tx, key, made.id, &Outcome::Succeeded(None)).await?
            } else {
                let wait = matches!(act, Act::Start).then(|| api.rules.admission.queue_wait());
                hold(tx, key, made.id, wait).await?;
                operation::start(tx, scope, made.id).await?
            }
        }
    };
    let operation = if matches!(asked, start::Asked::Queued { .. }) {
        says_queued(tx, scope, operation).await?
    } else {
        operation
    };
    let answer = answer(tx, reservation, key, &operation).await?;
    Ok((answer, asked))
}

/// `operation`, whose start the queue took, with the progress that says so. One that says it already keeps its
/// `queued_since`.
async fn says_queued(
    tx: &mut TenantTx,
    scope: Scope,
    operation: Operation,
) -> Result<Operation, ApiError> {
    if operation.progress.is_some() || operation.state.is_finished() {
        return Ok(operation);
    }
    // The database's clock, as the deadline beside it.
    let since =
        sqlx::query_scalar!("SELECT (extract(epoch FROM now()) * 1000000)::bigint AS \"now_us!\"")
            .fetch_one(&mut **tx)
            .await
            .map_err(server)?;
    let since = claims::time(since, "now()").map_err(server)?;
    let progress = operations::queued(since, Class::Interactive);
    operation::report(tx, scope, operation.id, Some(&progress)).await?;
    operation::get(tx, scope, operation.id).await
}

/// The audit record of an ask that was taken: `operation` is the one it answers with.
async fn accepted(
    recorder: &Recorder,
    tx: &mut TenantTx,
    key: &ComputeKey,
    act: Act,
    operation: OperationId,
) -> Result<(), ApiError> {
    record(
        recorder,
        tx,
        act.entry(),
        key,
        &[],
        &[("operation", &operation.to_string()), ("state", "accepted")],
    )
    .await
    .map_err(|e| e.0)
}

/// The `202` with `operation`, stored for the idempotency key.
pub(super) async fn answer(
    tx: &mut TenantTx,
    reservation: Option<&Reservation>,
    key: &ComputeKey,
    operation: &Operation,
) -> Result<StoredAnswer, ApiError> {
    let body = serde_json::to_value(operation)
        .map_err(|e| server(during("an operation's answer: ", &e)))?;
    let location = format!(
        "/api/v1/w/{}/operations/{}",
        WorkspaceId::from_uuid(key.workspace_id),
        operation.id
    );
    let answer = StoredAnswer::new(StatusCode::ACCEPTED, body).location(location);
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok(answer)
}

/// The claim row's operation when it has not ended (the row is locked by the ask).
async fn in_flight(tx: &mut TenantTx, key: &ComputeKey) -> Result<Option<Operation>, ApiError> {
    let id = sqlx::query_scalar!(
        "SELECT operation_id FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(server)?
    .flatten();
    let Some(id) = id else {
        return Ok(None);
    };
    match operation::get(
        tx,
        Scope::Workspace(key.workspace_id),
        OperationId::from_uuid(id),
    )
    .await
    {
        Ok(op) if !op.state.is_finished() => Ok(Some(op)),
        Ok(_) => Ok(None),
        Err(e) if e.code() == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether the compute is meant to run.
async fn should_run(tx: &mut TenantTx, key: &ComputeKey) -> Result<bool, ApiError> {
    sqlx::query_scalar!(
        "SELECT desired_state = 'running' AS \"running!\" FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(server)
}

/// How a resize of this compute replaces its member.
async fn mode(tx: &mut TenantTx, api: &ComputeApi, key: &ComputeKey) -> Result<Mode, ApiError> {
    let serving = sqlx::query!(
        "SELECT id, size FROM compute_members \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
           AND state = 'running' AND accepts_new",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(server)?;
    let seats: Vec<Seat> = serving
        .into_iter()
        .map(|m| Seat {
            id: m.id,
            state: MemberState::Running,
            accepts_new: true,
            size: m.size,
            engine_version: None,
            admin_trust: None,
            beside: false,
        })
        .collect();
    Ok(replace::mode(api.router_on, &seats))
}

/// Whether the compute is already where `act` asks it to be: a running member that takes new sessions for a
/// start or a resize (a resize not while a restart is asked), no live member for a stop. A restart always waits for
/// its new member.
async fn there(tx: &mut TenantTx, key: &ComputeKey, act: Act) -> Result<bool, ApiError> {
    let row = sqlx::query!(
        "SELECT coalesce(bool_or(m.state = 'running' AND m.accepts_new AND m.size = c.size), false) \
                    AS \"running!\", \
                count(*) > 0 AS \"live!\", \
                EXISTS (SELECT 1 FROM compute_claims w WHERE w.org_id = $1 AND w.workspace_id = $2 \
                        AND w.compute_id = $3 AND w.start_cause = 'restart') AS \"restarting!\" \
         FROM compute_members m \
         JOIN computes c ON c.org_id = m.org_id AND c.workspace_id = m.workspace_id AND c.id = m.compute_id \
         WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.compute_id = $3 \
           AND m.state NOT IN ('stopped', 'failed')",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(server)?;
    let (running, live, restarting) = (row.running, row.live, row.restarting);
    Ok(match act {
        Act::Start => running,
        Act::Stop => !live,
        Act::Restart => false,
        Act::Resize => running && !restarting,
    })
}

/// Leaves the operation on the claim row for the pass, with how long it waits for a start slot.
async fn hold(
    tx: &mut TenantTx,
    key: &ComputeKey,
    id: OperationId,
    wait: Option<SignedDuration>,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE compute_claims SET operation_id = $4, \
             operation_deadline = now() + make_interval(secs => $5::bigint) \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        id.as_uuid(),
        wait.map(|w| w.as_secs()),
    )
    .execute(&mut **tx)
    .await
    .map_err(server)?;
    Ok(())
}

/// A `:start` joined the one whose operation waits: the operation waits until the later of their deadlines, as the
/// compute's entry in the queue does. An operation with no deadline (a restart's) keeps none.
async fn wait_longer(
    tx: &mut TenantTx,
    key: &ComputeKey,
    wait: SignedDuration,
) -> Result<(), ApiError> {
    sqlx::query!(
        "UPDATE compute_claims \
         SET operation_deadline = greatest(operation_deadline, now() + make_interval(secs => $4::bigint)) \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND operation_deadline IS NOT NULL",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        wait.as_secs(),
    )
    .execute(&mut **tx)
    .await
    .map_err(server)?;
    Ok(())
}

fn refused(e: AskError) -> ApiError {
    match e {
        AskError::Refused(refusal) => {
            let message = match refusal {
                GateRefusal::Stopped(word) => format!("The compute does not start now ({word})."),
                GateRefusal::WorkloadNotAllowed => {
                    "This compute's workload does not run in this workspace.".to_owned()
                }
                GateRefusal::LocalUsersExhausted => {
                    "The compute's last start found no free user of \
                    compute.local_users (local_users_exhausted); try again in a minute."
                        .to_owned()
                }
            };
            ApiError::new(ErrorCode::NotReady, message).with_class(refusal.error_class(), None)
        }
        AskError::NotFound => ApiError::not_found(),
        AskError::NotRunning => ApiError::new(
            ErrorCode::Conflict,
            "The compute is stopped; start it instead.",
        )
        .with_class(KRISHIV_COMPUTE_STATE_CONFLICT, None),
        AskError::Full(full) => full.error(),
        AskError::Quota(over) => over.error(),
        AskError::Store(e) => server(e),
    }
}

fn server(failure: impl Failure) -> ApiError {
    internal(failure).0
}

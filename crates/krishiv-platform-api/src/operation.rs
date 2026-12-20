// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Operations: long work (`api.md` section 3, tables `operations` and `org_operations`).
//!
//! Work past 10 seconds answers `202` with an [`Operation`] and a `Location`; the client polls
//! `GET .../operations/{op}`. A workspace's operation is in `operations`, an organization's (a workspace being
//! created) in `org_operations`: [`Scope`] picks the table. Every call runs in the caller's [`TenantTx`], so an
//! operation is made in the same transaction as the change that starts it, and with the idempotency answer that
//! names it ([`crate::idempotency::commit`]): a repeat of the request answers with the same operation.
//!
//! States move `pending` → `running` → one of `succeeded`, `failed`, `cancelled` (also straight from `pending`);
//! every move raises `version`. A finished operation is kept 7 days (housekeeping, not here).
//!
//! `created_at` and `finished_at` are the database's time (`now()`), as record times are; the leases and
//! deadlines that decide something read the clock of decisions instead. The two may differ by the clocks' skew,
//! which the 7-day retention does not notice.

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, IdKind, OperationId, PlatformId};
use serde::Serialize;
use uuid::Uuid;

use crate::db::{INTERNAL_MESSAGE, json, sql_error, time_text};

/// The `LISTEN` channel every move of an operation notifies, with the operation's id as the payload (in the move's
/// transaction, so a waiter is woken only after it commits): the waiting `GET` of [`crate::operation_routes`]
/// re-reads only the operation a notification names.
pub const MOVES_CHANNEL: &str = "krishiv_operation_moves";

/// Whether an operation of a kind may be cancelled. A module that starts operations of a kind registers its rule
/// ([`crate::operation_routes::Operations::kind`]); a kind with no rule is [`CancelRule::Never`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelRule {
    /// Never: `409 conflict`.
    Never,
    /// While it is `pending`, before any work started, **by the principal who started it** (anyone else is `403
    /// permission_denied`); a `running` one answers `409 not_ready`. A kind whose running work can stop safely, or
    /// that others may cancel (with the verb the kind names), adds a rule of its own when it needs one: who else
    /// may cancel is the spec's (`api.md` section 1 item 7), not a default here.
    WhilePending,
}

/// Which table an operation is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// A workspace's (`operations`); the transaction must be that workspace's.
    Workspace(Uuid),
    /// The organization's root (`org_operations`).
    Organization,
}

/// An operation's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    /// Accepted, not started.
    Pending,
    /// Started.
    Running,
    /// Done; `result` names what it made, if anything.
    Succeeded,
    /// Ended with `error`.
    Failed,
    /// Cancelled before it finished.
    Cancelled,
}

impl OperationState {
    /// Its name, as the API and the tables write it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn from_db(text: &str) -> Result<Self, ApiError> {
        match text {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE)
                .with_cause(Cause::new("a stored operation state ").plain(other))),
        }
    }

    /// Whether the operation has ended.
    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// A resource an operation works on or made: `{"type": "workspace", "id": "ws_..."}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceRef {
    /// The resource's kind (its row of the prefix list).
    pub kind: IdKind,
    /// The id as stored.
    pub id: Uuid,
}

impl ResourceRef {
    /// The reference of a typed id.
    #[must_use]
    pub fn of<T: PlatformId>(id: T) -> Self {
        Self {
            kind: T::KIND,
            id: id.as_uuid(),
        }
    }

    fn from_db(kind: &str, id: Uuid) -> Result<Self, ApiError> {
        IdKind::named(kind)
            .map(|kind| Self { kind, id })
            .ok_or_else(|| {
                ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE)
                    .with_cause(Cause::new("a stored resource kind ").plain(kind))
            })
    }
}

impl utoipa::PartialSchema for ResourceRef {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, Type};
        let kinds = krishiv_platform_types::ID_KINDS.iter().map(|k| k.name);
        ObjectBuilder::new()
            .description(Some("A resource: its kind and its id."))
            .property(
                "type",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(kinds)),
            )
            .required("type")
            .property("id", ObjectBuilder::new().schema_type(Type::String))
            .required("id")
            .build()
            .into()
    }
}

impl utoipa::ToSchema for ResourceRef {}

impl Serialize for ResourceRef {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("ResourceRef", 2)?;
        s.serialize_field("type", self.kind.name)?;
        s.serialize_field("id", &self.kind.format(self.id))?;
        s.end()
    }
}

/// An operation as the API answers it.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Operation {
    /// Its id (`op_...`).
    pub id: OperationId,
    /// What it does (`workspace.create`).
    pub kind: String,
    /// Where it is.
    pub state: OperationState,
    /// What it works on.
    pub target: ResourceRef,
    /// Free progress, when the kind reports any.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub progress: Option<serde_json::Value>,
    /// The error object of TA4.6, when it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub error: Option<serde_json::Value>,
    /// What it made, when it succeeded and made something.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub result: Option<ResourceRef>,
    /// When it was accepted (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it ended (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime)]
    pub finished_at: Option<String>,
    /// Raised by every move; not part of the answer.
    #[serde(skip)]
    pub version: i64,
}

/// How an operation ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Done, with what it made, if anything.
    Succeeded(Option<ResourceRef>),
    /// Ended with this error object (without the envelope).
    Failed(serde_json::Value),
    /// Cancelled.
    Cancelled,
}

/// A row as both tables give it.
struct Row {
    id: Uuid,
    kind: String,
    state: String,
    target_type: String,
    target_id: Uuid,
    progress: Option<String>,
    error: Option<String>,
    result_type: Option<String>,
    result_id: Option<Uuid>,
    created_at: i64,
    finished_at: Option<i64>,
    version: i64,
}

impl Row {
    fn into_operation(self) -> Result<Operation, ApiError> {
        let result = match (self.result_type, self.result_id) {
            (Some(kind), Some(id)) => Some(ResourceRef::from_db(&kind, id)?),
            _ => None,
        };
        Ok(Operation {
            id: OperationId::from_uuid(self.id),
            kind: self.kind,
            state: OperationState::from_db(&self.state)?,
            target: ResourceRef::from_db(&self.target_type, self.target_id)?,
            progress: json(self.progress.as_deref())?,
            error: json(self.error.as_deref())?,
            result,
            created_at: time_text(self.created_at)?,
            finished_at: self.finished_at.map(time_text).transpose()?,
            version: self.version,
        })
    }
}

/// Makes a `pending` operation in the transaction's organization (`org_id`, the transaction's own).
///
/// # Errors
/// `500 internal` when the store refuses (also when `scope` is not the transaction's).
pub async fn create(
    tx: &mut TenantTx,
    org_id: Uuid,
    scope: Scope,
    kind: &str,
    target: ResourceRef,
    created_by: Uuid,
) -> Result<Operation, ApiError> {
    let id = Uuid::now_v7();
    let row = match scope {
        Scope::Workspace(workspace_id) => sqlx::query_as!(
            Row,
            "INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             RETURNING id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version",
            org_id,
            workspace_id,
            id,
            kind,
            target.kind.name,
            target.id,
            created_by,
        )
        .fetch_one(&mut **tx)
        .await,
        Scope::Organization => sqlx::query_as!(
            Row,
            "INSERT INTO org_operations (org_id, id, kind, target_type, target_id, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             RETURNING id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version",
            org_id,
            id,
            kind,
            target.kind.name,
            target.id,
            created_by,
        )
        .fetch_one(&mut **tx)
        .await,
    }
    .map_err(sql_error)?;
    row.into_operation()
}

/// The operation `id` of `scope`, as the transaction may see it.
///
/// # Errors
/// `404 not_found` when there is none (or the caller may not see it); `500 internal` when the store refuses.
pub async fn get(tx: &mut TenantTx, scope: Scope, id: OperationId) -> Result<Operation, ApiError> {
    let row = match scope {
        Scope::Workspace(workspace_id) => sqlx::query_as!(
            Row,
            "SELECT id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version \
             FROM operations WHERE workspace_id = $1 AND id = $2",
            workspace_id,
            id.as_uuid(),
        )
        .fetch_optional(&mut **tx)
        .await,
        Scope::Organization => sqlx::query_as!(
            Row,
            "SELECT id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version \
             FROM org_operations WHERE id = $1",
            id.as_uuid(),
        )
        .fetch_optional(&mut **tx)
        .await,
    }
    .map_err(sql_error)?;
    row.ok_or_else(ApiError::not_found)?.into_operation()
}

/// The principal who started the operation `id` of `scope`.
///
/// # Errors
/// `404 not_found` when there is none; `500 internal` when the store refuses.
pub(crate) async fn started_by(
    tx: &mut TenantTx,
    scope: Scope,
    id: OperationId,
) -> Result<Uuid, ApiError> {
    match scope {
        Scope::Workspace(workspace_id) => {
            sqlx::query_scalar!(
                "SELECT created_by FROM operations WHERE workspace_id = $1 AND id = $2",
                workspace_id,
                id.as_uuid(),
            )
            .fetch_optional(&mut **tx)
            .await
        }
        Scope::Organization => {
            sqlx::query_scalar!(
                "SELECT created_by FROM org_operations WHERE id = $1",
                id.as_uuid(),
            )
            .fetch_optional(&mut **tx)
            .await
        }
    }
    .map_err(sql_error)?
    .ok_or_else(ApiError::not_found)
}

/// Moves a `pending` operation to `running`.
///
/// # Errors
/// `409 not_ready` when it is not `pending`; `404 not_found` when there is none; `500 internal` when the store
/// refuses.
pub async fn start(
    tx: &mut TenantTx,
    scope: Scope,
    id: OperationId,
) -> Result<Operation, ApiError> {
    let row = match scope {
        Scope::Workspace(workspace_id) => sqlx::query_as!(
            Row,
            "UPDATE operations SET state = 'running', version = version + 1 \
             WHERE workspace_id = $1 AND id = $2 AND state = 'pending' \
             RETURNING id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version",
            workspace_id,
            id.as_uuid(),
        )
        .fetch_optional(&mut **tx)
        .await,
        Scope::Organization => sqlx::query_as!(
            Row,
            "UPDATE org_operations SET state = 'running', version = version + 1 \
             WHERE id = $1 AND state = 'pending' \
             RETURNING id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version",
            id.as_uuid(),
        )
        .fetch_optional(&mut **tx)
        .await,
    }
    .map_err(sql_error)?;
    match row {
        Some(row) => {
            notify_move(tx, id).await?;
            row.into_operation()
        }
        None => Err(not_moved(tx, scope, id, "is not pending").await),
    }
}

/// Sets or clears (`None`) the progress of an operation that has not ended. `false`: nothing changed (there is no such
/// operation, it has ended, or its progress is that already).
///
/// # Errors
/// `500 internal` when the store refuses.
pub async fn report(
    tx: &mut TenantTx,
    scope: Scope,
    id: OperationId,
    progress: Option<&serde_json::Value>,
) -> Result<bool, ApiError> {
    let progress = progress.map(ToString::to_string);
    let done = match scope {
        Scope::Workspace(workspace_id) => {
            sqlx::query!(
                "UPDATE operations SET progress = $3::text::jsonb, version = version + 1 \
                 WHERE workspace_id = $1 AND id = $2 AND state IN ('pending', 'running') \
                   AND progress IS DISTINCT FROM $3::text::jsonb",
                workspace_id,
                id.as_uuid(),
                progress,
            )
            .execute(&mut **tx)
            .await
        }
        Scope::Organization => {
            sqlx::query!(
                "UPDATE org_operations SET progress = $2::text::jsonb, version = version + 1 \
                 WHERE id = $1 AND state IN ('pending', 'running') \
                   AND progress IS DISTINCT FROM $2::text::jsonb",
                id.as_uuid(),
                progress,
            )
            .execute(&mut **tx)
            .await
        }
    }
    .map_err(sql_error)?;
    let changed = done.rows_affected() > 0;
    if changed {
        notify_move(tx, id).await?;
    }
    Ok(changed)
}

/// Ends a `pending` or `running` operation.
///
/// # Errors
/// `409 not_ready` when it has already ended; `404 not_found` when there is none; `500 internal` when the store
/// refuses.
pub async fn finish(
    tx: &mut TenantTx,
    scope: Scope,
    id: OperationId,
    outcome: &Outcome,
) -> Result<Operation, ApiError> {
    let (state, error, result) = match outcome {
        Outcome::Succeeded(result) => ("succeeded", None, *result),
        Outcome::Failed(error) => ("failed", Some(error.to_string()), None),
        Outcome::Cancelled => ("cancelled", None, None),
    };
    let result_type = result.map(|r| r.kind.name);
    let result_id = result.map(|r| r.id);
    let row = match scope {
        Scope::Workspace(workspace_id) => sqlx::query_as!(
            Row,
            "UPDATE operations SET state = $3, error = $4::text::jsonb, result_type = $5, result_id = $6, \
             finished_at = now(), version = version + 1 \
             WHERE workspace_id = $1 AND id = $2 AND state IN ('pending', 'running') \
             RETURNING id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version",
            workspace_id,
            id.as_uuid(),
            state,
            error,
            result_type,
            result_id,
        )
        .fetch_optional(&mut **tx)
        .await,
        Scope::Organization => sqlx::query_as!(
            Row,
            "UPDATE org_operations SET state = $2, error = $3::text::jsonb, result_type = $4, result_id = $5, \
             finished_at = now(), version = version + 1 \
             WHERE id = $1 AND state IN ('pending', 'running') \
             RETURNING id, kind, state, target_type, target_id, progress::text AS progress, error::text AS error, \
             result_type, result_id, (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_at!\", \
             (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at, version",
            id.as_uuid(),
            state,
            error,
            result_type,
            result_id,
        )
        .fetch_optional(&mut **tx)
        .await,
    }
    .map_err(sql_error)?;
    match row {
        Some(row) => {
            notify_move(tx, id).await?;
            row.into_operation()
        }
        None => Err(not_moved(tx, scope, id, "has already ended").await),
    }
}

/// Cancels the operation `id` of `scope` for principal `by`, by its kind's rule ([`CancelRule`]): a `pending`
/// one of a [`CancelRule::WhilePending`] kind becomes `cancelled` when `by` started it. The row is locked first, so a cancel and a start of the
/// same operation never both win. The second part of the answer is the state it left, `None` when it was cancelled
/// already: that call changed nothing.
///
/// # Errors
/// `404 not_found` when there is none; `403 permission_denied` when its rule lets only its starter cancel it and
/// `by` is not; `409 conflict` when its kind is never cancelled; `409 not_ready` when it is
/// running (and its kind cannot be stopped once started) or has ended otherwise than cancelled (a cancelled one is
/// answered as it is); `500 internal` when the store refuses.
pub async fn cancel(
    tx: &mut TenantTx,
    scope: Scope,
    id: OperationId,
    by: Uuid,
    rule_of: impl Fn(&str) -> CancelRule,
) -> Result<(Operation, Option<OperationState>), ApiError> {
    let row = match scope {
        Scope::Workspace(workspace_id) => sqlx::query!(
            "SELECT kind, state, created_by FROM operations WHERE workspace_id = $1 AND id = $2 FOR UPDATE",
            workspace_id,
            id.as_uuid(),
        )
        .fetch_optional(&mut **tx)
        .await
        .map(|r| r.map(|r| (r.kind, r.state, r.created_by))),
        Scope::Organization => sqlx::query!(
            "SELECT kind, state, created_by FROM org_operations WHERE id = $1 FOR UPDATE",
            id.as_uuid(),
        )
        .fetch_optional(&mut **tx)
        .await
        .map(|r| r.map(|r| (r.kind, r.state, r.created_by))),
    }
    .map_err(sql_error)?;
    let (kind, state, created_by) = row.ok_or_else(ApiError::not_found)?;
    let state = OperationState::from_db(&state)?;
    let rule = rule_of(&kind);
    if rule == CancelRule::WhilePending && created_by != by {
        return Err(ApiError::permission_denied(
            "Only the principal who started this operation may cancel it.",
            serde_json::json!([]),
        ));
    }
    match (rule, state) {
        // Cancelled already (a retry without a key): the answer is the operation, as the first one was.
        (_, OperationState::Cancelled) => Ok((get(tx, scope, id).await?, None)),
        (_, s) if s.is_finished() => Err(ApiError::new(
            ErrorCode::NotReady,
            "The operation has already ended.",
        )),
        (CancelRule::Never, _) => Err(ApiError::new(
            ErrorCode::Conflict,
            "This kind of operation cannot be cancelled.",
        )),
        (CancelRule::WhilePending, OperationState::Running) => Err(ApiError::new(
            ErrorCode::NotReady,
            "The operation is running; this kind cannot be cancelled once started.",
        )),
        (CancelRule::WhilePending, left) => {
            let ended = finish(tx, scope, id, &Outcome::Cancelled).await?;
            Ok((ended, Some(left)))
        }
    }
}

/// Wakes the waiting reads of `id` once the move commits.
async fn notify_move(tx: &mut TenantTx, id: OperationId) -> Result<(), ApiError> {
    sqlx::query!(
        "SELECT pg_notify($1, $2) AS sent",
        MOVES_CHANNEL,
        id.as_uuid().to_string()
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// Why a move changed no row: there is no such operation, or it is in another state.
async fn not_moved(tx: &mut TenantTx, scope: Scope, id: OperationId, why: &str) -> ApiError {
    match get(tx, scope, id).await {
        Ok(_) => ApiError::new(ErrorCode::NotReady, format!("The operation {why}.")),
        Err(error) => error,
    }
}

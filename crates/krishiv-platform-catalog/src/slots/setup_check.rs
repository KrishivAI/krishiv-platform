// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/connections/{con}:cdc-check`: is the source ready for a change stream?
//!
//! The check signs in to the source as the role that follows changes, so an instance that may reach the source does
//! it. The caller gets an operation, whose `progress` is the [`CdcCheckResult`] when it has succeeded. A source that is
//! not ready is a check that succeeded with `passes` false; the operation fails only when the check could not be done.

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{self, Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation::{self, Operation, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, ErrorEnvelope, HttpError, Method, MountError, RouteEntry,
};
use krishiv_platform_cdc_setup::{Report, Setup, UnboundedWal};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{
    ApiError, ConnectionId, ErrorCode, OperationId, PlatformId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::script::{self, CdcScriptRequest, CdcTable, PublicationOwner, SourceService};
use super::tasks::{NO_WORKER, SetupTask};
use crate::connections::check::REPLICATION_USER;
use crate::connections::routes::{Asked, MANAGER, changed, connection_of};
use crate::connections::store::ConnectionRow;
use crate::connections::{Connections, db_failed, field, internal, store_failed};
use crate::context::store::Tenant;

/// The kind of the operation, and the action of its audit record.
pub const CHECK_KIND: &str = "connection.cdc_check";

/// The secret that the role that follows changes signs in with.
const REPLICATION_PASSWORD: &str = "replication_password";

/// What a change stream will need. The role is the connection's `replication_user`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CdcCheckRequest {
    /// The publication's name.
    pub publication_name: String,
    /// The tables to follow: 1 to 1000.
    pub tables: Vec<CdcTable>,
    /// Who makes the publication. `provided` unless given.
    #[serde(default)]
    pub publication: PublicationOwner,
    /// Where the source runs. `self_managed` unless given.
    #[serde(default)]
    pub service: SourceService,
    /// Whether a source that sets no limit on the log of a slot is accepted. Its disk can then fill. `false` unless
    /// given.
    #[serde(default)]
    pub allow_unbounded_wal: bool,
}

impl CdcCheckRequest {
    /// The set-up to compare the source with.
    ///
    /// # Errors
    /// A name that a source cannot have, or `role` is the role that the connection queries with.
    pub fn setup(&self, role: &str, database: &str, query_role: &str) -> Result<Setup, ApiError> {
        let request = CdcScriptRequest {
            role: role.to_owned(),
            publication_name: self.publication_name.clone(),
            tables: self.tables.clone(),
            publication: self.publication,
            service: self.service,
            new_role: Some(false),
        };
        let mut setup = script::setup_of(&request, database, query_role)?;
        if self.allow_unbounded_wal {
            setup.unbounded_wal = UnboundedWal::Accepted;
        }
        Ok(setup)
    }
}

/// What the check found. It is the operation's `progress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CdcCheckResult {
    /// Whether a stream can start.
    pub passes: bool,
    /// What the check found, and the statement that adds missing tables to the publication.
    #[serde(flatten)]
    pub report: Report,
}

impl From<Report> for CdcCheckResult {
    fn from(report: Report) -> Self {
        Self {
            passes: report.passes(),
            report,
        }
    }
}

pub(crate) static CDC_CHECK: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/connections/{con}:cdc-check",
    MANAGER,
    Audit::Action(CHECK_KIND),
)
.phase(2)
.doc(Doc {
    operation_id: "check_cdc_setup",
    summary: "Checks that the source is ready for a change stream: its settings, the role, the publication and the \
              tables. It signs in as the connection's `replication_user` and changes nothing. The answer is an \
              operation; when it has succeeded, its `progress` is `{passes, findings, add_tables}`. Needs MANAGE on \
              the connection.",
    request: Some(schema::<CdcCheckRequest>),
    answers: &[
        Answer::json(202, "The check is asked for.", schema::<Operation>),
        Answer::json(
            409,
            "The connection has no role that follows changes, or nothing here reaches a source.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

fn option<'a>(row: &'a ConnectionRow, key: &str) -> Option<&'a str> {
    row.options.get(key).and_then(Value::as_str)
}

/// The name of the role that follows changes. A drop and a check sign in as it, never as the role that queries.
///
/// # Errors
/// `409` when the connection names none, or has no password for it.
pub(super) fn follower(row: &ConnectionRow) -> Result<&str, ApiError> {
    option(row, REPLICATION_USER)
        .filter(|_| row.secret_refs.contains_key(REPLICATION_PASSWORD))
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::NotReady,
                "The connection has no role that follows changes.",
            )
            .with_class("KRISHIV_CDC_NO_REPLICATION_ROLE", None)
            .with_hint("Set replication_user and replication_password on the connection.")
        })
}

/// The refusal when nothing on this install reaches a source.
pub(super) fn no_worker() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "Nothing on this installation can reach the source now.",
    )
    .with_class(NO_WORKER, None)
    .with_hint("Try again in a minute. If it stays so, ask the operator of the platform.")
}

/// Keeps an answer `202` with an operation.
pub(super) async fn accepted(
    tx: &mut TenantTx,
    workspace_id: Uuid,
    operation: &Operation,
    reservation: Option<&Reservation>,
) -> Result<StoredAnswer, HttpError> {
    let body = serde_json::to_value(operation)
        .map_err(|_| HttpError(internal("an operation is not JSON".into())))?;
    let answer = StoredAnswer::new(StatusCode::ACCEPTED, body).location(format!(
        "/api/v1/w/{}/operations/{}",
        WorkspaceId::from_uuid(workspace_id),
        operation.id
    ));
    idempotency::store_answer(tx, reservation, &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer)
}

fn connection_object<'a>(id: &'a str, name: Option<&'a str>) -> Object<'a> {
    Object {
        kind: "connection",
        id: Some(id),
        name,
    }
}

/// Ends the check `task_id` with what it found, or with the error object that says why it could not be done. A check
/// that has ended already stays as it is.
///
/// # Errors
/// The store failed.
pub async fn end(
    tx: &mut TenantTx,
    at: Tenant,
    task_id: Uuid,
    result: Result<&CdcCheckResult, Value>,
) -> Result<(), ApiError> {
    let scope = Scope::Workspace(at.workspace_id);
    let id = OperationId::from_uuid(task_id);
    let outcome = match result {
        Ok(found) => {
            let found = serde_json::to_value(found)
                .map_err(|_| internal("the result of a check is not JSON".into()))?;
            if !operation::report(tx, scope, id, Some(&found)).await? {
                return Ok(());
            }
            Outcome::Succeeded(None)
        }
        Err(error) => Outcome::Failed(error),
    };
    match operation::finish(tx, scope, id, &outcome).await {
        Ok(ended) => audited::record_operation_end(tx, scope, &ended, &outcome, None).await,
        Err(error) if error.code() == ErrorCode::Conflict => Ok(()),
        Err(error) => Err(error),
    }
}

impl Connections {
    async fn cdc_check(
        &self,
        asked: &Asked<'_>,
        connection_id: Uuid,
        request: CdcCheckRequest,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .cdc_check_in(attempt.tx(), asked, connection_id, &request, reservation)
            .await;
        let id = ConnectionId::from_uuid(connection_id).to_string();
        let on = changed(connection_object(&id, None), &[]);
        let answer = attempt.end(asked.recorder, &CDC_CHECK, &on, made).await?;
        Ok(answer.into_response())
    }

    async fn cdc_check_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        connection_id: Uuid,
        request: &CdcCheckRequest,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, HttpError> {
        let row = self
            .lock_managed(tx, asked, connection_id)
            .await
            .map_err(HttpError)?;
        if row.kind != "postgres" {
            return Err(HttpError(field(
                "con",
                "Only a connection of kind postgres has a change stream.",
            )));
        }
        let role = follower(&row).map_err(HttpError)?;
        // The worker makes the same set-up again: what it cannot make is refused here, to the person who asked.
        let database = option(&row, "database").unwrap_or_default();
        let query_role = option(&row, "user").unwrap_or_default();
        request
            .setup(role, database, query_role)
            .map_err(HttpError)?;
        if !self.tasks().ready() {
            return Err(HttpError(no_worker()));
        }
        let by = asked.caller.principal_id;
        let id = ConnectionId::from_uuid(row.id);
        let operation = operation::create(
            tx,
            asked.caller.org_id,
            Scope::Workspace(asked.workspace_id),
            CHECK_KIND,
            ResourceRef::of(id),
            by,
        )
        .await
        .map_err(HttpError)?;
        let task = SetupTask {
            task_id: operation.id.as_uuid(),
            connection_id: row.id,
            connection_version: row.version,
            request,
            by,
        };
        self.tasks()
            .check_setup(tx, asked.tenant(), &task)
            .await
            .map_err(|e| HttpError(store_failed(e)))?;
        let (id, shown) = (id.to_string(), operation.id.to_string());
        let details = [("operation", shown.as_str()), ("state", "accepted")];
        let on = Changed {
            details: &details,
            ..changed(connection_object(&id, Some(&row.name)), &[])
        };
        asked.recorder.record(tx, &CDC_CHECK, &on).await?;
        accepted(tx, asked.workspace_id, &operation, reservation).await
    }
}

/// Mounts the route.
pub(crate) fn mount<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let connections = connections.clone();
    router.mount(
        &CDC_CHECK,
        move |caller: Option<Extension<Caller>>,
              Path((ws, con)): Path<(String, String)>,
              recorder: Recorder,
              IdempotentRequest(reservation): IdempotentRequest,
              ApiJson(request): ApiJson<CdcCheckRequest>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let asked = Asked {
                caller: &caller,
                workspace_id: workspace_of(&ws).map_err(HttpError)?,
                recorder: &recorder,
            };
            let con = connection_of(&con).map_err(HttpError)?;
            connections
                .cdc_check(&asked, con, request, reservation.as_ref())
                .await
        },
    )
}

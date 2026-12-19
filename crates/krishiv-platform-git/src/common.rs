// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes of this crate share: the module's state, the ids of a path, the caller's id and the audit record.

use std::fmt;
use std::sync::Arc;

use axum::Extension;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::{Caller, HttpError, RouteEntry, not_a_workspace_id, store_error};
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, GitCopyId, GitOperationId, PersonId, PlatformId,
    ServicePrincipalId, WorkspaceId,
};
use uuid::Uuid;

use crate::seams::{Folders, Runner, Secrets, Sides};

/// The SQL of a time bound as microseconds since 1970.
macro_rules! at {
    ($param:literal) => {
        concat!("to_timestamp(", $param, "::bigint / 1000000.0)")
    };
}
/// The SQL of a time column as microseconds since 1970.
macro_rules! micros {
    ($column:literal) => {
        concat!("(extract(epoch FROM ", $column, ") * 1000000)::bigint")
    };
}
pub(crate) use {at, micros};

/// The Git routes' state.
#[derive(Clone)]
pub struct Git {
    pub(crate) store: Store,
    pub(crate) secrets: Arc<dyn Secrets>,
    pub(crate) folders: Arc<dyn Folders>,
    pub(crate) sides: Arc<dyn Sides>,
    pub(crate) runner: Arc<dyn Runner>,
}

impl fmt::Debug for Git {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Git")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl Git {
    /// The module over the store and the four seams.
    #[must_use]
    pub fn new(
        store: Store,
        secrets: Arc<dyn Secrets>,
        folders: Arc<dyn Folders>,
        sides: Arc<dyn Sides>,
        runner: Arc<dyn Runner>,
    ) -> Self {
        Self {
            store,
            secrets,
            folders,
            sides,
            runner,
        }
    }

    pub(crate) async fn tx(&self, caller: &Caller, workspace: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(store_error)
    }

    /// Writes the audit record of the change `entry` to this copy (none when it was being made) that failed with
    /// `error`, and gives the answer. The change itself is already rolled back; what the caller may not see or do leaves
    /// no record here.
    pub(crate) async fn failed(
        &self,
        (caller, workspace): (&Caller, Uuid),
        recorder: &Recorder,
        entry: &'static RouteEntry,
        copy: Option<Uuid>,
        error: ApiError,
    ) -> HttpError {
        let error = HttpError(error);
        let attempt = match self.tx(caller, workspace).await {
            Ok(tx) => Attempt::begin(tx).await,
            Err(e) => Err(HttpError(e)),
        };
        let Ok(attempt) = attempt else {
            return error;
        };
        let id = copy.map(|copy| GitCopyId::from_uuid(copy).to_string());
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: "git_copy",
                id: id.as_deref(),
                name: None,
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        attempt.failed(recorder, entry, &on, error).await
    }
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller
        .map(|Extension(caller)| caller)
        .ok_or_else(|| HttpError(ApiError::new(ErrorCode::Unauthenticated, "Sign in first.")))
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found().with_cause(not_a_workspace_id(text)))
}

pub(crate) fn copy_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<GitCopyId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

pub(crate) fn operation_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<GitOperationId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

/// A refusal with one of the module's classes.
pub(crate) fn refused(code: ErrorCode, class: &'static str, message: &str) -> ApiError {
    ApiError::new(code, message).with_class(class, None)
}

pub(crate) fn invalid(message: &str, field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(crate) fn sql(error: sqlx::Error) -> ApiError {
    store_error(error.into())
}

/// `now` less `age`, in microseconds since 1970: the cut of "older than".
pub(crate) fn before(now: Timestamp, age: SignedDuration) -> i64 {
    now.as_microsecond()
        .saturating_sub(i64::try_from(age.as_micros()).unwrap_or(i64::MAX))
}

/// A row of `principals`, as the public form of its id and its kind.
#[derive(Debug, Clone)]
pub(crate) struct Principal {
    pub(crate) id: String,
    pub(crate) kind: PrincipalKind,
}

impl Principal {
    /// From the row's kind, absent when the row is gone.
    pub(crate) fn of(id: Uuid, kind: Option<&str>) -> Self {
        let (text, kind) = match kind {
            Some("service") => (
                ServicePrincipalId::from_uuid(id).to_string(),
                PrincipalKind::Service,
            ),
            Some("agent") => (
                ServicePrincipalId::from_uuid(id).to_string(),
                PrincipalKind::Agent,
            ),
            _ => (PersonId::from_uuid(id).to_string(), PrincipalKind::Person),
        };
        Self { id: text, kind }
    }
}

pub(crate) async fn principal(tx: &mut TenantTx, id: Uuid) -> Result<Principal, sqlx::Error> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(Principal::of(id, kind.as_deref()))
}

/// Writes the audit record of an action on one copy: the repository, the branch, commit ids and, for a settled
/// conflict, a path. Never a commit message and never content.
pub(crate) async fn record(
    tx: &mut TenantTx,
    action: &'static str,
    copy: Uuid,
    person: Uuid,
    recorder: &Recorder,
    details: &[(&str, &str)],
) -> Result<(), StoreError> {
    let id = GitCopyId::from_uuid(copy).to_string();
    let who = principal(tx, person).await?;
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "git_copy",
        id: Some(&id),
        name: None,
    });
    recorder.fill(&mut record);
    record.principal = Some(Party {
        id: &who.id,
        name: None,
        kind: who.kind,
    });
    record.details = details;
    audit::write_record(tx, &record).await?;
    Ok(())
}

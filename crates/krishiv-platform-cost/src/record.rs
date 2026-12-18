// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes of this crate share: the caller, the failure's answer and the audit record of a change.

use axum::Extension;
use krishiv_platform_api::{Caller, HttpError, store_cause};
use krishiv_platform_store::records::audit::{
    AuditRecord, Change, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId, ServicePrincipalId};
use uuid::Uuid;

pub(crate) fn failed(error: impl Into<StoreError>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "The server failed to answer.")
            .with_cause(store_cause(&error.into())),
    )
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| HttpError(ApiError::new(ErrorCode::Unauthenticated, "Sign in first.")))
}

/// One change that a record tells of.
pub(crate) struct Changed<'a> {
    pub table: RecordTable,
    pub action: &'static str,
    pub object: Object<'a>,
    pub changes: &'a [Change<'a>],
    pub support: Option<&'a str>,
}

/// Writes the change's record, in its transaction.
pub(crate) async fn write(
    tx: &mut TenantTx,
    caller: Caller,
    changed: Changed<'_>,
) -> Result<(), StoreError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(caller.principal_id)
        .fetch_optional(&mut **tx)
        .await?;
    let service = || ServicePrincipalId::from_uuid(caller.principal_id).to_string();
    let (id, kind) = match kind.as_deref() {
        Some("service") => (service(), PrincipalKind::Service),
        Some("agent") => (service(), PrincipalKind::Agent),
        _ => (
            PersonId::from_uuid(caller.principal_id).to_string(),
            PrincipalKind::Person,
        ),
    };
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        changed.table,
        changed.action,
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: &id,
        name: None,
        kind,
    });
    record.object = Some(changed.object);
    record.changes = changed.changes;
    record.support_id = changed.support;
    write_record(tx, &record).await.map(|_| ())
}

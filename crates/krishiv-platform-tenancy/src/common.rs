// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the tenancy handlers share: the caller, the error answers, time as RFC 3339 text and the two
//! organization-level reads (an organization admin, the region).

use axum::Extension;
use krishiv_platform_api::{Caller, HttpError, store_cause};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

/// The message of an answer the server could not give.
const INTERNAL: &str =
    "This did not finish. Try again. If it keeps happening, send the support id to your admin.";

pub(crate) fn store_error(error: StoreError) -> HttpError {
    HttpError(ApiError::new(ErrorCode::Internal, INTERNAL).with_cause(store_cause(&error)))
}

pub(crate) fn sql_error(error: sqlx::Error) -> HttpError {
    store_error(StoreError::from(error))
}

pub(crate) fn internal(cause: impl Into<Cause>) -> HttpError {
    HttpError(ApiError::new(ErrorCode::Internal, INTERNAL).with_cause(cause))
}

pub(crate) fn not_found() -> HttpError {
    HttpError(ApiError::not_found())
}

/// `403 permission_denied`, for a caller that sees the object but may not change it.
pub(crate) fn denied(what: &str) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::PermissionDenied,
            format!("Only an organization admin can {what}."),
        )
        .with_hint("Ask an organization admin."),
    )
}

pub(crate) fn caller(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "The request has no credentials.",
        ))
    })
}

pub(crate) fn time_text(micros: i64) -> Result<String, HttpError> {
    jiff::Timestamp::from_microsecond(micros)
        .map(|t| t.to_string())
        .map_err(|_| internal("a stored time is out of range"))
}

/// A stored number that does not fit its type (a version, a limit).
pub(crate) fn out_of_range(_: std::num::TryFromIntError) -> HttpError {
    internal("a number is out of its type's range")
}

/// A JSON value that does not serialise, or a stored one that does not parse.
pub(crate) fn not_json(_: serde_json::Error) -> HttpError {
    internal("a JSON value does not serialise or parse")
}

/// Whether `principal` holds `org_admin` in the transaction's organization.
pub(crate) async fn is_org_admin(tx: &mut TenantTx, principal: Uuid) -> Result<bool, HttpError> {
    let found = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM org_role_bindings WHERE principal_id = $1 AND role = 'org_admin') \
         AS \"found!\"",
        principal,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(found)
}

/// The organization's region: its own (phase 4), else the install's (`install_settings`), else `local`.
pub(crate) async fn region(tx: &mut TenantTx, org_id: Uuid) -> Result<String, HttpError> {
    let region = sqlx::query_scalar!(
        "SELECT coalesce((SELECT region FROM organizations WHERE id = $1), \
         (SELECT value FROM install_settings WHERE key = 'region'), 'local') AS \"region!\"",
        org_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(region)
}

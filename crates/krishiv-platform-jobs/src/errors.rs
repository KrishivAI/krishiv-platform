// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The errors and small request checks that every job route shares.

use axum::Extension;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, PlatformId as _, WorkspaceId};
use uuid::Uuid;

use crate::jobs::KRISHIV_JOB_NOT_FOUND;

pub(crate) fn internal(cause: impl Into<Cause>) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

pub(crate) fn sql_error(error: sqlx::Error) -> ApiError {
    store_error(krishiv_platform_store::StoreError::from(error))
}

pub(crate) fn not_found(job: &str) -> ApiError {
    ApiError::not_found()
        .with_class(KRISHIV_JOB_NOT_FOUND, None)
        .with_cause(Cause::new("job ").length_of(job))
}

pub(crate) fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|ws| ws.as_uuid())
        .map_err(|_| {
            ApiError::not_found().with_cause(Cause::new("not a workspace id: ").length_of(text))
        })
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = internal("a cause");
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(error.cause().map(Cause::as_str), Some("a cause"));
    }
}

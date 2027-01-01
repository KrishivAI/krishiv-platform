// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The errors and small request checks that every job route shares.

use axum::Extension;
use krishiv_platform_api::{Caller, json_cause, store_error};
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

/// [`internal`] for a value that is not the JSON it must be: `what`, and the parser's cause after it.
pub(crate) fn bad_json(what: &'static str) -> impl Fn(serde_json::Error) -> ApiError {
    move |e| internal(Cause::new(what).words(": ").cause(&json_cause(&e)))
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

    #[test]
    fn a_value_that_does_not_parse_keeps_the_parsers_cause_without_the_value() {
        let error = serde_json::from_str::<u32>("\"hunter2\"")
            .map_err(bad_json("a stored job definition does not parse"))
            .err();
        assert_eq!(
            error.as_ref().and_then(ApiError::cause).map(Cause::as_str),
            Some(
                "a stored job definition does not parse: JSON: a value of the wrong shape at line 1 column 9"
            )
        );
    }

    #[test]
    fn a_job_that_is_not_there_has_its_class_and_its_cause_holds_no_name() {
        let error = not_found("payroll");
        assert_eq!(error.code(), ErrorCode::NotFound);
        assert_eq!(error.class(), Some(KRISHIV_JOB_NOT_FOUND));
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("job <text, 7 bytes>")
        );
    }

    #[test]
    fn a_path_that_holds_no_workspace_id_is_not_found_and_is_not_repeated() {
        let ws = WorkspaceId::from_uuid(Uuid::from_u128(7));
        assert_eq!(workspace_of(&ws.to_string()).ok(), Some(ws.as_uuid()));
        let error = workspace_of("payroll").err();
        assert_eq!(
            error.as_ref().map(ApiError::code),
            Some(ErrorCode::NotFound)
        );
        assert_eq!(
            error.as_ref().and_then(ApiError::cause).map(Cause::as_str),
            Some("not a workspace id: <text, 7 bytes>")
        );
    }

    #[test]
    fn a_call_without_a_caller_is_asked_to_sign_in() {
        let error = signed_in(None).err();
        assert_eq!(
            error.as_ref().map(ApiError::code),
            Some(ErrorCode::Unauthenticated)
        );
        assert_eq!(error.as_ref().map(ApiError::status), Some(401));
    }
}

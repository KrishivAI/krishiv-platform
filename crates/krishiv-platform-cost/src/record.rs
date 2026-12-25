// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the routes of this crate share: the caller and the failure's answer.

use axum::Extension;
use krishiv_platform_api::{Caller, HttpError, store_cause};
use krishiv_platform_store::StoreError;
use krishiv_platform_types::{ApiError, ErrorCode};

pub(crate) fn failed(error: impl Into<StoreError>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
            .with_cause(store_cause(&error.into())),
    )
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, HttpError> {
    caller.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to continue.",
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::log::Cause;

    #[test]
    fn a_call_without_a_caller_is_told_to_sign_in() {
        let refused = signed_in(None).err().map(|HttpError(e)| e);
        assert_eq!(
            refused.as_ref().map(|e| (e.code(), e.message())),
            Some((ErrorCode::Unauthenticated, "Sign in to continue."))
        );
    }

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = failed(StoreError::Database(sqlx::Error::RowNotFound)).0;
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("database: no row where one was expected")
        );
    }
}

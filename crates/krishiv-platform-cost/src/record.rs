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

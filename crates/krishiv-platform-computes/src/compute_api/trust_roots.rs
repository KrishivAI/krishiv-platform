// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/trust-roots.pem`: the install authority's root and the accepted router trust roots as one PEM
//! bundle, the same bytes for every compute of the workspace. Roots are not secret: the router's check (a principal
//! that may use the workspace, else `404`) is the only one. A client trusts them for its one connection, never in a
//! process-wide store.

use axum::Extension;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_types::{ApiError, ErrorCode};

use super::read::no_store;
use super::{ComputeApi, caller};

/// The bundle's content type.
pub(super) const PEM: &str = "application/x-pem-file";

/// `GET /api/v1/w/{ws}/trust-roots.pem`.
pub(super) async fn get(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
) -> Result<Response, HttpError> {
    caller(caught)?;
    let roots = match &api.engine {
        Some(engine) => engine.trust_roots().await,
        None => None,
    };
    let Some(roots) = roots else {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::Unavailable,
                "The install's trust roots cannot be read now.",
            )
            .with_hint("Ask an install admin whether the install authority is set up."),
        ));
    };
    let mut response = roots.into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PEM));
    Ok(no_store(response))
}

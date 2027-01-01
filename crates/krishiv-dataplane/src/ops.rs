// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ops listener's routes: `/livez`, `/readyz`, `/metrics`.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::header;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use krishiv_platform_http::{FrameConfig, HttpError, frame};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{ApiError, ErrorCode};
use tokio::sync::watch;

#[derive(Clone)]
struct Ops {
    ready: watch::Receiver<bool>,
    stopping: watch::Receiver<bool>,
    metrics: Arc<Metrics>,
}

/// The routes. The program is ready while `ready` is true (it has ticket keys, or `platformd` answers it) and it is
/// not stopping. `metrics` is rendered, and the
/// requests of this listener are not counted in it.
pub(crate) fn routes(
    ready: watch::Receiver<bool>,
    stopping: watch::Receiver<bool>,
    metrics: Arc<Metrics>,
) -> Router {
    Router::new()
        .route("/livez", get(|| async { "ok\n" }))
        .route("/readyz", get(readyz))
        .route("/metrics", get(render))
        .with_state(Ops {
            ready,
            stopping,
            metrics,
        })
        .layer(from_fn_with_state(FrameConfig::default(), frame))
}

async fn readyz(State(ops): State<Ops>) -> Response {
    if *ops.ready.borrow() && !*ops.stopping.borrow() {
        return "ready\n".into_response();
    }
    HttpError(ApiError::new(
        ErrorCode::Unavailable,
        "Krishiv is not available right now. Try again in a minute.",
    ))
    .into_response()
}

async fn render(State(ops): State<Ops>) -> Response {
    let kind = [(
        header::CONTENT_TYPE,
        "text/plain; version=0.0.4; charset=utf-8",
    )];
    (kind, ops.metrics.render()).into_response()
}

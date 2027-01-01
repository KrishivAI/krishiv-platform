// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute-internal listener (J6-E4): `/internal/compute/v1/`, called by a member with its own
//! compute-internal token (the file the member's engine setting names as `<member-token>`). It holds the Iceberg
//! REST catalog under [`ICEBERG_ROOT`], so a started member's engine reads the workspace's catalogs as the
//! statement's owner (`crate::act_as`), the metric view routes under [`METRIC_VIEWS_ROOT`] (the same callers),
//! [`ACCESS_CHECK`], which says whether a session may open on the member, the renewal and the close of a session's
//! grant (`crate::session_grants`), its exchange for a token of the AI gateway (`crate::gateway_token`), and records
//! ingest (`records:ingest`, a member's collector posting its query events:
//! `krishiv_platform_records::serve`). Under [`FOREIGN_ROOT`] are the routes from which an engine reads the tables of
//! a foreign catalog in place ([`compute`]), with their errors in a flat body.
//!
//! **The caller:** every request under the root carries `Authorization: Bearer <token>`, checked by the listener's
//! [`InternalAuth`] ([`BearerTokens`] over a [`VerifyToken`]); a missing or refused token is `401`
//! `NotAuthorizedException` in the specification's body, before the act-as check runs. The verified caller is put
//! in the request as its [`InternalCaller`], which `crate::act_as` reads.
//!
//! **The verifier:** `serve` gives [`router`] the `platform` issuer's key set
//! ([`krishiv_platform_identity::verifier::PlatformKeys`]: ES256, `iss` `platform`, live by its times), loaded from
//! `signing_keys` while the listener serves; [`InternalClaims`](krishiv_platform_api::internal::InternalClaims) then
//! asks for the listener's own audience and a member's kind. Until a key is published (before `init`) every token
//! is refused, so the listener is closed, not open. [`NoVerifier`] refuses every token always (tests).
//!
//! **Transport:** plain HTTP, and on a loopback address only (`serve::check_compute_internal`): TA4.20's server
//! certificate for the internal listeners (the install authority's server-certificate key, trusted by members
//! through their trust material) is not built yet, so a token or an act-as header must not cross a network.
//!
//! A refused token's cause is handed to the frame, which logs it under the support id; the body says only `401`.
//!
//! The table holds [`ACCESS_CHECK`], `RENEW_GRANT`, `CLOSE_GRANT`, `GATEWAY_TOKEN` and `records:ingest`; the
//! catalog is a protocol root, so the frame gives it the support id, the deadline and the body limit.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::internal::{BearerTokens, InternalAuth, InternalCaller, VerifyToken};
use krishiv_platform_api::{ApiRouter, FrameConfig, HttpError, Listener, Protocol, RouteTable};
use krishiv_platform_catalog::api::browse::compute::{self, ForeignReads};
use krishiv_platform_catalog::iceberg::routes::{
    BODY_LIMIT as ICEBERG_BODY_LIMIT, DEADLINE as ICEBERG_DEADLINE, IcebergState, frame_error,
};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::throttle::ActAsLimits;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_records::ingest::ingest_entries;
use krishiv_platform_records::serve::{IngestService, mount_ingest};
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::clock::SystemClock;
use serde_json::Value;

use crate::access_check::{ACCESS_CHECK, SessionAccess, check_access};
use crate::act_as::{foreign_internal, iceberg_internal, metric_views_internal};
use crate::gateway_token::{GATEWAY_TOKEN, create_gateway_token};
use crate::install_authority::InstallAuthority;
use crate::managed::{ManagedCommits, StorageRoot};
use crate::mounts::{NoCommits, iceberg_state};
use crate::program_engine::Assertions;
use crate::serve::ServeError;
use crate::session_grants::{CLOSE_GRANT, RENEW_GRANT, close_grant, renew_grant};
use crate::statement_exchange::{self, Exchange};

/// The root of the metric view routes (`{ws}/metric-views`), with the callers of [`ICEBERG_ROOT`].
pub const METRIC_VIEWS_ROOT: &str = "/internal/compute/v1/w";

/// The largest metric view body: its parts are limited one by one.
const METRIC_VIEWS_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// The Iceberg REST catalog's root on this listener: a member's `krishiv.catalog.<name>.uri` is the listener's
/// address with this path.
pub const ICEBERG_ROOT: &str = "/internal/compute/v1/iceberg";

/// The root of the foreign catalogs' routes (`{ws}/{catalog}/schemas`, `.../reads`), with the callers of
/// [`ICEBERG_ROOT`]. An engine reads it from the `uri` of a catalog of type `postgres`.
pub const FOREIGN_ROOT: &str = "/internal/compute/v1/foreign";

/// The deadline of a foreign catalog's request: above the 40 seconds it waits for a listing at the longest.
const FOREIGN_DEADLINE: Duration = Duration::from_secs(50);

/// A verifier that refuses every token, so no request reaches the catalog (tests; `serve` uses the key set).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoVerifier;

impl VerifyToken for NoVerifier {
    fn verify(&self, _token: &str) -> Result<Value, String> {
        Err("this platformd has no compute-internal token verifier yet".to_owned())
    }
}

/// The compute-internal router: the Iceberg catalog under [`ICEBERG_ROOT`], its callers proven by `verifier`,
/// inside the frame of `frame` (`serve` gives the default; a test, a capturing error log). Its commits are
/// refused (`crate::mounts::NoCommits`); `serve` builds it with `router_over` and the public listener's
/// Iceberg state, so both listeners commit through the same managed folder. `authority` names the program whose
/// certificate may act for a principal in [`ACCESS_CHECK`]; without one none may. `metrics` counts
/// the sessions refused there.
///
/// # Errors
/// [`ServeError`] when the router cannot be built (a bug: the table and the root are fixed).
pub fn router(
    store: &Store,
    verifier: impl VerifyToken,
    frame: FrameConfig,
    authority: Option<Arc<InstallAuthority>>,
    metrics: Arc<Metrics>,
) -> Result<Router, ServeError> {
    router_over(
        iceberg_state(store.clone(), Arc::new(NoCommits)),
        SessionAccess::new(store.clone(), Arc::new(SystemClock), authority, metrics),
        &IngestService::new(store.clone(), Arc::default()),
        verifier,
        frame,
        None,
        None,
    )
}

/// [`router`] committing through the managed storage at `root` (already [`StorageRoot::prepare`]d), as `serve`
/// commits on a folder: a caller's writes are admitted or refused instead of failing for lack of a root.
///
/// # Errors
/// As [`router`], and [`ServeError::Config`] when `root` needs an object store.
pub fn router_committing(
    store: &Store,
    verifier: impl VerifyToken,
    frame: FrameConfig,
    root: &StorageRoot,
) -> Result<Router, ServeError> {
    let commits = ManagedCommits::open(root, None, "", store)?;
    router_over(
        iceberg_state(store.clone(), Arc::new(commits)),
        SessionAccess::new(store.clone(), Arc::new(SystemClock), None, Arc::default()),
        &IngestService::new(store.clone(), Arc::default()),
        verifier,
        frame,
        None,
        None,
    )
}

/// [`router`] with the statement token exchange (`exchange`) mounted beside the catalog, as `serve` builds the
/// listener. No program's certificate may act for a principal in [`ACCESS_CHECK`] here.
///
/// # Errors
/// As [`router`].
pub fn router_with_exchange(
    store: &Store,
    verifier: impl VerifyToken,
    frame: FrameConfig,
    exchange: Exchange,
) -> Result<Router, ServeError> {
    router_over(
        iceberg_state(store.clone(), Arc::new(NoCommits)),
        SessionAccess::new(
            store.clone(),
            Arc::new(SystemClock),
            None,
            Arc::clone(&exchange.metrics),
        )
        .with_signer(exchange.signer.clone()),
        &IngestService::new(store.clone(), Arc::default()),
        verifier,
        frame,
        Some(exchange),
        None,
    )
}

/// [`router`] with the routes of the foreign catalogs, as `serve` builds the listener.
///
/// # Errors
/// As [`router`].
pub fn router_with_foreign(
    store: &Store,
    verifier: impl VerifyToken,
    frame: FrameConfig,
    foreign: ForeignReads,
) -> Result<Router, ServeError> {
    router_over(
        iceberg_state(store.clone(), Arc::new(NoCommits)),
        SessionAccess::new(store.clone(), Arc::new(SystemClock), None, Arc::default()),
        &IngestService::new(store.clone(), Arc::default()),
        verifier,
        frame,
        None,
        Some(foreign),
    )
}

/// [`router`] over `state` (the Iceberg side, gate and commits, the public listener serves), `access` and `ingest`;
/// with `exchange`, the statement token exchange under [`crate::statement_exchange::STATEMENT_ROOT`] too, outside
/// the bearer check; with `foreign`, the routes of the foreign catalogs under [`FOREIGN_ROOT`].
pub(crate) fn router_over(
    state: IcebergState,
    access: SessionAccess,
    ingest: &IngestService,
    verifier: impl VerifyToken,
    frame: FrameConfig,
    exchange: Option<Exchange>,
    foreign: Option<ForeignReads>,
) -> Result<Router, ServeError> {
    let auth: Arc<dyn InternalAuth> = Arc::new(BearerTokens::new(verifier));
    let catalog = iceberg_internal(state.clone())
        .layer(middleware::from_fn_with_state(auth.clone(), authenticate));
    let metric_views = metric_views_internal(state)
        .layer(middleware::from_fn_with_state(auth.clone(), authenticate));
    let mut entries = ingest_entries();
    entries.extend([&ACCESS_CHECK, &RENEW_GRANT, &CLOSE_GRANT, &GATEWAY_TOKEN]);
    let table = RouteTable::new(entries).map_err(ServeError::Table)?;
    let protocol = Protocol::new(ICEBERG_ROOT, catalog, frame_error)
        .deadline(ICEBERG_DEADLINE)
        .body_limit(ICEBERG_BODY_LIMIT);
    let metric_views = Protocol::new(METRIC_VIEWS_ROOT, metric_views, frame_error)
        .deadline(ICEBERG_DEADLINE)
        .body_limit(METRIC_VIEWS_BODY_LIMIT);
    let router = ApiRouter::internal(table, Listener::ComputeInternal, auth.clone())?
        .mount(&ACCESS_CHECK, check_access)?
        .mount(&RENEW_GRANT, renew_grant)?
        .mount(&CLOSE_GRANT, close_grant)?
        .mount(&GATEWAY_TOKEN, create_gateway_token)?;
    let mut router = mount_ingest(router, ingest)?
        .protocol(protocol)?
        .protocol(metric_views)?;
    if let Some(exchange) = exchange {
        router = router.protocol(statement_exchange::protocol(exchange))?;
    }
    if let Some(foreign) = foreign {
        let routes =
            foreign_internal(foreign).layer(middleware::from_fn_with_state(auth, authenticate));
        let foreign = Protocol::new(FOREIGN_ROOT, routes, compute::frame_error)
            .deadline(FOREIGN_DEADLINE)
            .body_limit(compute::BODY_LIMIT);
        router = router.protocol(foreign)?;
    }
    Ok(router.finish(access, frame)?)
}

/// What [`router_at`] makes the listener of.
pub(crate) struct Parts<'a> {
    pub(crate) state: IcebergState,
    pub(crate) access: SessionAccess,
    pub(crate) ingest: &'a IngestService,
    pub(crate) store: Store,
    pub(crate) keys: PlatformKeys,
    pub(crate) signer: SignerSlot,
    pub(crate) assertions: &'a Assertions,
    pub(crate) metrics: Arc<Metrics>,
    pub(crate) foreign: ForeignReads,
}

/// [`router_over`] for the listener bound at `bound`, with the statement token exchange: the exchange's issuer is
/// the listener's root URL, which the act-as assertions name from here on.
pub(crate) fn router_at(bound: SocketAddr, parts: Parts<'_>) -> Result<Router, ServeError> {
    let issuer: Arc<str> = Arc::from(format!("http://{bound}"));
    parts.assertions.issued_at(Arc::clone(&issuer));
    let access = parts.access.with_signer(parts.signer.clone());
    let exchange = Exchange {
        store: parts.store,
        keys: parts.keys.clone(),
        signer: parts.signer,
        issuer,
        limits: Arc::new(ActAsLimits::default()),
        metrics: parts.metrics,
    };
    let (state, config) = (parts.state, FrameConfig::default());
    router_over(
        state,
        access,
        parts.ingest,
        parts.keys,
        config,
        Some(exchange),
        Some(parts.foreign),
    )
}

/// The token check in front of the catalog: the caller into the request, or the refusal handed to the frame,
/// which logs its fixed cause (`the token was refused`; the verifier's reason is not kept) under the support id
/// and writes the body through the protocol's `frame_error` (`401` `NotAuthorizedException`), never the cause.
async fn authenticate(
    State(auth): State<Arc<dyn InternalAuth>>,
    mut request: Request,
    next: Next,
) -> Response {
    match auth.caller(&request) {
        Ok(caller) => {
            request.extensions_mut().insert::<InternalCaller>(caller);
            next.run(request).await
        }
        Err(error) => HttpError(error).into_response(),
    }
}

#[cfg(test)]
mod tests {
    mod real_engine_tests;
}

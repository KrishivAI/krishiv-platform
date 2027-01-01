// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store-free part of the Krishiv Data Platform HTTP frame (`api.md` sections 1 to 3): route table entries as
//! data ([`RouteEntry`], [`RouteTable`]), the one error shape on every answer ([`HttpError`], [`frame`]), the
//! extractors ([`ApiJson`], [`ApiQuery`], [`IfMatch`]), the request's [`Caller`], the internal listeners'
//! callers ([`internal`]) and the OpenAPI pieces ([`openapi`]).
//!
//! It depends on neither the store nor `sqlx`, so a service crate that must not reach the store
//! (`krishiv-platform-mcp`) declares its routes with it. `krishiv-platform-api` re-exports all of it and adds
//! the store-backed parts (the router, `Idempotency-Key`, operations, serving).

pub mod caller;
pub mod extract;
pub mod internal;
pub mod openapi;
pub mod respond;
pub mod route;
pub mod trace;
pub mod workspace_token;

pub use caller::{
    Caller, CallerClient, CallerService, CallerSession, CallerToken, CapScope, Restricted,
    TOKEN_SCOPE, TokenCap,
};
pub use extract::{ApiForm, ApiJson, ApiQuery, ETag, IfMatch, OptionalJson};
/// The program's metrics, which [`FrameConfig::metrics`] counts every answer into.
pub use krishiv_platform_telemetry::metrics::Metrics;
pub use respond::{
    AnswerBy, AnswerCause, BODY_LIMIT, CSRF_HEADER, ClientIds, EXPECTED_PERSON_HEADER, ErrorLine,
    ErrorLog, FrameConfig, HttpError, KnownSegments, MAX_UNMATCHED_ROUTE, ProtocolErrors,
    REQUEST_DEADLINE, REQUEST_ID, RouteSlot, answered_error, frame, new_support_id,
    unmatched_route,
};
pub use route::{
    Audit, AuditedQuery, Credential, DEFAULT_SQL_STATEMENTS, Listener, Method, OTHER_PERSON,
    OwnErrors, PathShape, QueryKind, QueryParam, RouteEntry, RouteProblem, RouteTable,
    SECOND_FACTOR_REQUIRED, SESSION_REQUIRED, STATE_CHANGING_GETS, Stability, Stage, TextParam,
    VersionField,
};
pub use trace::{KeptBudget, TraceContext};

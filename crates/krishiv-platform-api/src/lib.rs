// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform API frame (`api.md` sections 1 to 3): the route table as data, mounting handlers only by
//! entry, the one `:verb` helper, the support id and the one error shape on every answer, the `Origin` check of a
//! cookie session, the body limit and the request deadline, `If-Match` and `ETag`, `GET /api/v1/version` and `GET
//! /api/v1/audit/actions`, the count and duration of every answer the frame writes (a refusal of the
//! [`forwarded`] rule comes before the frame and is not counted), and `GET /metrics` for an ops listener.
//!
//! With the store: `Idempotency-Key` reserved then committed in the change's own transaction ([`idempotency`]),
//! and operations for long work ([`operation`]).
//!
//! And what one module asks of another: a sandbox ([`sandboxes`]).

pub mod access;
pub mod alert_statement;
pub mod analytics_switch;
pub mod audited;
pub mod catalog_names;
pub mod console;
mod db;
pub mod denials;
pub mod emit;
pub mod forwarded;
pub mod git;
pub mod health;
pub mod home;
pub mod housekeeping;
pub mod idempotency;
pub mod limits;
pub mod lineage;
pub mod member_step;
pub mod onboarding;
pub mod operation;
pub mod operation_routes;
pub mod page;
pub mod placement;
pub mod product_events;
pub mod project_kind;
mod router;
pub mod run_as;
pub mod sandboxes;
pub mod serve;
pub mod statement_read;
pub mod statement_start;
pub mod system_health;
pub mod task_session;
pub mod usage;
pub mod volumes;
pub mod workspace_admin;

pub use krishiv_platform_http::{KeptBudget, TraceContext};
pub(crate) use krishiv_platform_http::{caller, extract, respond, route};
pub use krishiv_platform_http::{internal, openapi, trace, workspace_token};

pub use db::{database_cause, not_a_workspace_id, store_cause, store_error, time_text};
pub use krishiv_platform_http::{
    AnswerBy, AnswerCause, ApiForm, ApiJson, ApiQuery, Audit, BODY_LIMIT, CSRF_HEADER, Caller,
    CallerClient, CallerService, CallerSession, CallerToken, CapScope, ClientIds, Credential,
    DEFAULT_SQL_STATEMENTS, ETag, EXPECTED_PERSON_HEADER, ErrorLine, ErrorLog, FrameConfig,
    HttpError, IfMatch, Listener, Method, Metrics, OTHER_PERSON, OptionalJson, OwnErrors,
    PathShape, ProtocolErrors, QueryKind, QueryParam, REQUEST_DEADLINE, REQUEST_ID, Restricted,
    RouteEntry, RouteProblem, RouteTable, SECOND_FACTOR_REQUIRED, SESSION_REQUIRED,
    STATE_CHANGING_GETS, Stability, Stage, TOKEN_SCOPE, TextParam, TokenCap, VersionField, frame,
    new_support_id,
};
pub use router::{
    AUDIT_ACTION_LIST, ApiRouter, AuditActionInfo, AuditActions, AuditFieldInfo, Deprecated,
    MountError, Protocol, REFUSED_PATH, STABILITY, VERSION, VersionInfo, frame_entries,
    protocol_app, split_action,
};

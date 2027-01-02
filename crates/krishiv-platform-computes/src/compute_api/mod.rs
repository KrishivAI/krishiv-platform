// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute routes (task CM-T11): slice 1a, the reads. `GET /computes` (then id; filters `kind` and `state`)
//! and `GET /computes/{compute}` (`{compute}` is the name, matched by its `name_key`).
//!
//! **What a call does:** the authentication layer has put the [`Caller`] in the request (none is `401`) and the
//! router's access check has decided `use` on the path's workspace (every route, as the statement routes). Each
//! compute is then asked of [`ComputeAccess::privileges`]: without `USE` it is absent (`404`, or left out of the
//! list: hidden means absent), and the rights answered are the item's `privileges`, from the same decision.
//!
//! **No cache**: most fields are derived and change with no change of the row, so both reads send `Cache-Control:
//! no-store`, ignore `If-None-Match` and never answer `304`; the single read sends the `generation` as its `ETag`,
//! for `If-Match` only.
//!
//! **Router off only:** the router is not on main, so `endpoints` are the router-off form (the `client_endpoints`
//! of the member that takes new sessions, `port` null) and `wake` is null. `running_queries` and `queued_queries`
//! are null until AU-T2's `query_live` is on main; `floor_replace` is null until's wait columns are; `mcp` and
//! `month_credits` (cloud) are absent.
//!
//! **Actions** (slice 1b, the `act` module): `:start` (`RUN`), `:stop` and `:restart` (`MANAGE`) answer `202` with the
//! operation, which the reconcile pass ends ([`crate::operations`]). They take an `Idempotency-Key`.
//!
//! **Create** (slice 1c, the `create` module): `POST /computes` (`create` on a `compute` of the workspace, the
//! router's check) answers `201` with the compute; the install's rules for it are [`ComputeRules`].
//!
//! **Edit and delete** (slice 1c, the `edit` module): `PATCH` (a merge patch of the editable fields) and
//! `DELETE` (`204`), both `MANAGE` with `If-Match` = the `generation`.
//!
//! **Sizes** (the `sizes` module): `GET /compute-sizes`, the install's list ([`ComputeRules::sizes`]).
//!
//! **Setup's compute** (slice 1d, the `setup` module): [`ComputeApi::make_default`] makes the compute `default`
//! in setup's redeem transaction.
//!
//! **What happened** (the `events` module): `GET …/events`, the compute's starts, stops and changes.
//!
//! **The engine's views** (the `capabilities`, `sessions` and `workload` modules): `GET …/capabilities` says which the
//! compute has; `GET …/sessions`, `POST …/sessions/{session}:close` and `GET …/workload` ask the running engine
//! through [`MemberAdmin`], with the refusals in one order (`engine_views`).
//!
//! **Trust roots** (the `trust_roots` module): `GET /trust-roots.pem`, what a client's one connection trusts.
//!
//! **The network allowlist** (the `network` module): the workspace's list, `MANAGE` on the
//! workspace for all three routes.
//!
//! `platformd` mounts these routes once its [`ComputeAccess`] exists over the decision function (ID1-6).

mod act;
mod audit;
mod capabilities;
mod create;
mod decisions;
mod edit;
mod enforce;
mod engine_views;
mod events;
mod job;
mod network;
mod policies;
mod queries;
mod read;
mod report_tokens;
mod sessions;
mod setup;
mod sizes;
mod trust_roots;
mod wire;
mod workload;

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::FromRef;
use krishiv_platform_api::operation::Operation;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, QueryParam, RouteEntry,
    VersionField, database_cause,
    openapi::{Answer, Doc, schema},
    store_cause,
};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::admission::Admission;
use crate::engine::EngineCatalog;
use crate::settings::{IdleRange, WorkspaceDefaults};
use crate::sizes::SizeList;
use crate::start::Outside;

pub use capabilities::{ComputeCapabilities, ComputeView};
pub use create::{
    ComputeCreate, KRISHIV_COMPUTE_BACKEND_UNAVAILABLE, KRISHIV_COMPUTE_ENGINE_SETTING_INVALID,
    KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE, KRISHIV_COMPUTE_NAME_RESERVED,
    KRISHIV_COMPUTE_NAME_TAKEN,
};
pub use decisions::{AutoDecision, AutoDecisionList};
pub use enforce::{ComputeComplianceList, ComputeNonCompliance};
pub use engine_views::{
    AdminMember, KRISHIV_COMPUTE_NOT_RUNNING, KRISHIV_COMPUTE_VIEW_UNAVAILABLE, MemberAdmin,
};
pub use events::{ComputeEvent, ComputeEventList};
pub use job::{JobCompute, JobRefused, MOST_JOB_COMPUTES, NewJobCompute, Started};
pub use network::{
    KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL, KRISHIV_NETWORK_ALLOWLIST_INVALID,
    KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT, NetworkAllowlist, NetworkAllowlistEntry,
    NetworkAllowlistMode, NetworkAllowlistPut, NetworkAllowlistTest, NetworkAllowlistTested,
};
pub use policies::{ComputePolicy, ComputePolicyCreate, ComputePolicyList, ComputePolicyPatch};
pub use queries::{ComputeQuery, ComputeQueryList, query_cancels_work};
pub use report_tokens::{
    CreateReportToken, CreatedReportToken, ReportToken, ReportTokens, ReportsSeen,
};
pub use sessions::{ComputeSession, ComputeSessionList, SessionPrincipal};
pub use setup::{SETUP_COMPUTE, SetupCompute};
pub use sizes::{ComputeSize, ComputeSizeList};
pub use wire::{
    AutoBounds, Compute, ComputeLimits, ComputeList, ComputeMode, ComputePatch, ComputePrincipal,
    Effective, Endpoints, EndpointsNote, Enforcement, FloorReplace, LastFailure, LimitEnforcement,
    PinnedField, Privilege, StartWaiting, StatementsCapability, StatementsUnavailable, TlsRoot,
};
pub use workload::{ResourceGroup, ResourceGroupList};

/// What the compute routes ask outside the compute manager: the decision function (identity's, a module crate
/// this one never depends on), the catalog's name key, and principals' names. `platformd` implements it; the
/// tests over a fixed list.
pub trait ComputeAccess: Send + Sync {
    /// The key a compute name is unique by.
    fn name_key(&self, name: &str) -> String;

    /// The caller's rights on the compute; without [`Privilege::Use`] the compute is hidden (absent). The
    /// compute's owner (`owner_principal`, its creator) must hold all three: the create answers `USE`, `RUN` and
    /// `MANAGE` without asking, and nothing in this crate records a grant, so a later `GET` must agree with it.
    fn privileges<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<Vec<Privilege>, ApiError>>;

    /// [`ComputeAccess::privileges`] of each of `compute_ids` (in that order), for a list page: an access that
    /// reads facts shared by the computes of one workspace (the caller's roles) reads them once per page, not once
    /// per compute (Fable b3a6c1fb3, nit 4). The default asks [`ComputeAccess::privileges`] for each.
    fn privileges_of<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        compute_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<Vec<Vec<Privilege>>, ApiError>> {
        Box::pin(async move {
            let mut all = Vec::with_capacity(compute_ids.len());
            for id in compute_ids {
                all.push(self.privileges(caller, workspace_id, *id).await?);
            }
            Ok(all)
        })
    }

    /// Removes the grants on a compute that is deleted, in the delete's transaction. The default keeps none, so it
    /// removes none.
    fn forget<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _org_id: Uuid,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Ok(()) })
    }

    /// A principal of the caller's organization with its name (a removed one as identity names it).
    fn principal<'a>(
        &'a self,
        org_id: Uuid,
        principal_id: Uuid,
    ) -> BoxFuture<'a, Result<ComputePrincipal, ApiError>>;

    /// Which of `principals` are agents, a deleted one included.
    fn agents<'a>(
        &'a self,
        org_id: Uuid,
        principals: &'a [Uuid],
    ) -> BoxFuture<'a, Result<HashSet<Uuid>, ApiError>>;

    /// The start gate's outside causes for the caller's organization: the admin run state, the
    /// certificate, the operations workspace. Asked by `:start`, `:stop` and `:restart`.
    fn outside<'a>(&'a self, caller: &'a Caller) -> BoxFuture<'a, Result<Outside, ApiError>>;
}

/// The install's rules for a create and an edit (`platformd.toml`'s, read at start).
#[derive(Debug, Clone)]
pub struct ComputeRules {
    /// The size list.
    pub sizes: SizeList,
    /// The allowed idle range.
    pub idle: IdleRange,
    /// The idle defaults per profile (the install's until a workspace setting stores its own).
    pub idle_defaults: WorkspaceDefaults,
    /// The admin's engine list; `None` checks only the setting's grammar.
    pub engines: Option<EngineCatalog>,
    /// The backends the install offers for a create, the default first.
    pub backends: Vec<String>,
    /// The Spark version a new compute answers as.
    pub spark_version: String,
    /// A new `endpoint_label` (lower-case base 32, 26 characters; the tenancy crate's `new_label`, which this
    /// crate does not depend on).
    pub label: fn() -> String,
    /// The bounds and waits of the queue of starts.
    pub admission: Admission,
}

/// What the routes share.
#[derive(Clone)]
pub struct ComputeApi {
    /// The store.
    pub store: Store,
    /// The access checker's side.
    pub access: Arc<dyn ComputeAccess>,
    /// The install's rules for a create and an edit.
    pub rules: Arc<ComputeRules>,
    /// Counts the starts the full queue refused; its own registry unless the mount sets `serve`'s.
    pub metrics: Arc<Metrics>,
    /// The way to the running members; `None` (an install without its authority) answers `503` for what needs it.
    pub engine: Option<Arc<dyn MemberAdmin>>,
    /// Whether clients reach members through the router, as the pass's
    /// [`crate::reconcile::Policy::router_on`]: a resize's `progress.mode` says so.
    pub router_on: bool,
    /// Why the computes the install starts reach no managed tables ([`Compute::managed_tables_reason`]).
    pub managed_tables_reason: Option<&'static str>,
}

impl std::fmt::Debug for ComputeApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputeApi")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl ComputeApi {
    /// The routes' state.
    #[must_use]
    pub fn new(store: Store, access: Arc<dyn ComputeAccess>, rules: ComputeRules) -> Self {
        Self {
            store,
            access,
            rules: Arc::new(rules),
            metrics: Arc::default(),
            engine: None,
            router_on: false,
            managed_tables_reason: None,
        }
    }
}

/// What the router's access check decides before every compute route: `use` on the path's workspace. The rights
/// on one compute need its row, so the handlers ask [`ComputeAccess::privileges`] after it.
const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// `GET /api/v1/w/{ws}/computes`.
pub static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 4)
.lists(&["name", "id"])
.query(&[
    QueryParam::optional("kind", "Only computes of this kind."),
    QueryParam::one_of("state", "Only computes in this state.", &read::STATE_WORDS),
    QueryParam::one_of(
        "usable",
        "`1`: the console picker's form (only the computes the caller may USE already).",
        &["1"],
    ),
])
.doc(Doc {
    operation_id: "list_computes",
    summary: "The computes the caller may USE (hidden means absent), by name; filters `kind` and `state`.",
    request: None,
    answers: &[Answer::json(200, "A page of computes.", schema::<ComputeList>)],
});

/// `GET /api/v1/w/{ws}/compute-sizes`.
pub static SIZES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/compute-sizes",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "list_compute_sizes",
    summary: "The install's compute sizes in the admin's order, each with `available` (a create takes only those).",
    request: None,
    answers: &[Answer::json(200, "The sizes.", schema::<ComputeSizeList>)],
});

/// `POST /api/v1/w/{ws}/computes` (the policy check is phase 2's H3).
pub static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes",
    Credential::Needs {
        verb: "create",
        resource_kind: "compute",
    },
    Audit::Action("compute.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "create_compute",
    summary: "Creates a compute, or registers a server with `backend: registered`; it starts stopped.",
    request: Some(schema::<ComputeCreate>),
    answers: &[Answer::json(201, "The compute.", schema::<Compute>)],
});

/// `GET /api/v1/w/{ws}/computes/{compute}`.
pub static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.versioned(VersionField::Generation)
.doc(Doc {
    operation_id: "get_compute",
    summary: "One compute by name (USE; hidden means absent). `ETag` is the generation, for `If-Match` only.",
    request: None,
    answers: &[Answer::json(200, "The compute.", schema::<Compute>)],
});

/// `PATCH /api/v1/w/{ws}/computes/{compute}`.
pub static PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/computes/{compute}",
    WORKSPACE_USE,
    Audit::Action("compute.update"),
)
.phase(1)
.versioned(VersionField::Generation)
.doc(Doc {
    operation_id: "update_compute",
    summary: "Edits a compute (MANAGE): a merge patch of `idle_timeout`, `engine_setting`, `profile`, `limits` \
              and a registered compute's URLs; `If-Match` takes the `generation` (stale: `412`).",
    request: Some(schema::<ComputePatch>),
    answers: &[Answer::json(200, "The compute.", schema::<Compute>)],
});

/// `DELETE /api/v1/w/{ws}/computes/{compute}`.
pub static DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/computes/{compute}",
    WORKSPACE_USE,
    Audit::Action("compute.delete"),
)
.phase(1)
.versioned(VersionField::Generation)
.doc(Doc {
    operation_id: "delete_compute",
    summary: "Deletes a compute (MANAGE): absent at once, its members drain; `If-Match` takes the `generation`.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `POST /api/v1/w/{ws}/computes/{compute}:start`.
pub static START: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}:start",
    WORKSPACE_USE,
    Audit::Action("compute.start"),
)
.phase(1)
.doc(Doc {
    operation_id: "start_compute",
    summary: "Asks the compute to start (RUN): `202` with the operation once the ask is accepted; the members \
              start when the reconcile loop runs; `409` with the start gate's word when a cause holds.",
    request: None,
    answers: &[Answer::json(202, "The start's operation.", schema::<Operation>)],
});

/// `POST /api/v1/w/{ws}/computes/{compute}:stop`.
pub static STOP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}:stop",
    WORKSPACE_USE,
    Audit::Action("compute.stop"),
)
.phase(1)
.doc(Doc {
    operation_id: "stop_compute",
    summary: "Asks the compute to stop (MANAGE): `202` with the operation; its members drain when the reconcile \
              loop runs; only `:start` starts it again.",
    request: None,
    answers: &[Answer::json(
        202,
        "The stop's operation.",
        schema::<Operation>,
    )],
});

/// `POST /api/v1/w/{ws}/computes/{compute}:restart`.
pub static RESTART: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}:restart",
    WORKSPACE_USE,
    Audit::Action("compute.restart"),
)
.phase(1)
.doc(Doc {
    operation_id: "restart_compute",
    summary: "Asks a compute that runs to restart (MANAGE): `202` with the operation (the one in flight when a \
              restart is already asked); the reconcile loop drains its members, then starts a new one.",
    request: None,
    answers: &[Answer::json(
        202,
        "The restart's operation.",
        schema::<Operation>,
    )],
});

/// `POST /api/v1/w/{ws}/computes/{compute}:resize`.
pub static RESIZE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}:resize",
    WORKSPACE_USE,
    Audit::Action("compute.resize"),
)
.phase(1)
.doc(Doc {
    operation_id: "resize_compute",
    summary: "Changes the compute's size (MANAGE): `202` with the operation, whose `progress.mode` is `replace` \
              (the new member starts beside the old one) or `stop_start` (clients are dropped); `succeeded` at \
              once on a stopped compute. `400` when the owner's compute policy does not allow the size.",
    request: Some(schema::<act::ComputeResize>),
    answers: &[Answer::json(
        202,
        "The resize's operation.",
        schema::<Operation>,
    )],
});

/// `GET /api/v1/w/{ws}/computes/{compute}/decisions`.
pub static DECISIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/decisions",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.lists(&["decided_at", "id"])
.doc(Doc {
    operation_id: "list_compute_auto_decisions",
    summary: "What Auto changed on the compute (USE; hidden means absent), newest first, kept 30 days.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of decisions.",
        schema::<AutoDecisionList>,
    )],
});

/// `GET /api/v1/w/{ws}/computes/{compute}/events`.
pub static EVENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/events",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.lists(&["seq descending", "id"])
.doc(Doc {
    operation_id: "list_compute_events",
    summary: "What happened to the compute (USE; hidden means absent), newest first.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of events.",
        schema::<ComputeEventList>,
    )],
});

/// `GET /api/v1/w/{ws}/computes/{compute}/capabilities`.
pub static CAPABILITIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/capabilities",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.doc(Doc {
    operation_id: "get_compute_capabilities",
    summary: "Which engine views the compute has now (USE; hidden means absent).",
    request: None,
    answers: &[Answer::json(
        200,
        "The views.",
        schema::<ComputeCapabilities>,
    )],
});

/// `GET /api/v1/w/{ws}/computes/{compute}/sessions`.
pub static SESSIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/sessions",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.lists(&["opened_at", "id"])
.doc(Doc {
    operation_id: "list_compute_sessions",
    summary: "The engine sessions open on the compute, oldest first (RUN: the caller's own; MANAGE: everybody's).",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of sessions.",
        schema::<ComputeSessionList>,
    )],
});

/// `POST /api/v1/w/{ws}/computes/{compute}/sessions/{session}:close`.
pub static CLOSE_SESSION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}/sessions/{session}:close",
    WORKSPACE_USE,
    Audit::Action("compute.session_close"),
)
.phase(1)
.doc(Doc {
    operation_id: "close_compute_session",
    summary: "Closes a session and cancels what it runs (RUN: the caller's own; MANAGE: anybody's).",
    request: None,
    answers: &[Answer::json(
        202,
        "The close's operation.",
        schema::<Operation>,
    )],
});

/// `GET /api/v1/w/{ws}/computes/{compute}/queries`.
pub static QUERIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/queries",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.lists(&["submitted_at", "session_id", "id"])
.doc(Doc {
    operation_id: "list_compute_queries",
    summary: "The queries running or queued on the compute, oldest first (RUN: the caller's own; MANAGE: everybody's).",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of queries.",
        schema::<ComputeQueryList>,
    )],
});

/// Cancels one query running or queued on a compute (`queries`).
pub static CANCEL_QUERY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}/sessions/{session}/queries/{query}:cancel",
    WORKSPACE_USE,
    Audit::Action("compute.query_cancel"),
)
.phase(1)
.doc(Doc {
    operation_id: "cancel_compute_query",
    summary: "Cancels a query running or queued on a compute (RUN: the caller's own; MANAGE: anybody's).",
    request: None,
    answers: &[Answer::json(
        202,
        "The cancel's operation, whose end says whether the query was cancelled.",
        schema::<Operation>,
    )],
});

/// `GET /api/v1/w/{ws}/computes/{compute}/workload`.
pub static WORKLOAD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/workload",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.cost(1, 2)
.lists(&["the engine's order", "id"])
.doc(Doc {
    operation_id: "get_compute_workload",
    summary: "The engine's resource groups (USE); what runs in them now with MANAGE only.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of resource groups.",
        schema::<ResourceGroupList>,
    )],
});

/// `GET /api/v1/w/{ws}/trust-roots.pem`.
pub static TRUST_ROOTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/trust-roots.pem",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_trust_roots",
    summary: "The roots a client of the workspace's computes trusts, the same for each of them.",
    request: None,
    answers: &[Answer::bytes(200, "The PEM bundle.", trust_roots::PEM)],
});

/// What the policy and allowlist routes need: `manage` on the path's workspace.
const WORKSPACE_MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// `GET /api/v1/w/{ws}/computes/{compute}/report-tokens`.
pub static REPORT_TOKEN_LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes/{compute}/report-tokens",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "list_compute_report_tokens",
    summary: "The tokens a registered compute reports its queries with (MANAGE), without their text, and what it reported.",
    request: None,
    answers: &[Answer::json(200, "The tokens.", schema::<ReportTokens>)],
});

/// `POST /api/v1/w/{ws}/computes/{compute}/report-tokens`.
pub static REPORT_TOKEN_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/computes/{compute}/report-tokens",
    WORKSPACE_USE,
    Audit::Action("compute.report_token_create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_compute_report_token",
    summary: "Makes a token a registered compute reports its queries with (MANAGE); its text is shown once.",
    request: Some(schema::<CreateReportToken>),
    answers: &[Answer::json(
        201,
        "The token and its text.",
        schema::<CreatedReportToken>,
    )],
});

/// `DELETE /api/v1/w/{ws}/computes/{compute}/report-tokens/{token}`.
pub static REPORT_TOKEN_REVOKE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/computes/{compute}/report-tokens/{token}",
    WORKSPACE_USE,
    Audit::Action("compute.report_token_revoke"),
)
.phase(2)
.doc(Doc {
    operation_id: "revoke_compute_report_token",
    summary: "Revokes a report token (MANAGE): the next report made with it is refused.",
    request: None,
    answers: &[Answer::empty(204, "Revoked.")],
});

/// `GET /api/v1/w/{ws}/compute-policies`.
pub static POLICY_LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/compute-policies",
    WORKSPACE_MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["id"])
.doc(Doc {
    operation_id: "list_compute_policies",
    summary: "The workspace's compute policies, oldest first. A person's own policy replaces every team policy; among team policies any one that allows a compute is enough, and `max_computes` is the largest, or unlimited when a team has none.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of policies.",
        schema::<ComputePolicyList>,
    )],
});

/// `GET /api/v1/w/{ws}/compute-policies/compliance`.
pub static POLICY_COMPLIANCE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/compute-policies/compliance",
    WORKSPACE_MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "list_compute_policy_compliance",
    summary: "The workspace's computes that do not meet their owner's compute policies.",
    request: None,
    answers: &[Answer::json(
        200,
        "The computes that break a policy, with what each breaks.",
        schema::<enforce::ComputeComplianceList>,
    )],
});

/// `POST /api/v1/w/{ws}/compute-policies`.
pub static POLICY_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/compute-policies",
    WORKSPACE_MANAGE,
    Audit::Action("compute_policy.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_compute_policy",
    summary: "Makes the policy of a team or a principal; `409` when it has one.",
    request: Some(schema::<ComputePolicyCreate>),
    answers: &[Answer::json(201, "The policy.", schema::<ComputePolicy>)],
});

/// `GET /api/v1/w/{ws}/compute-policies/{policy}`.
pub static POLICY_GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/compute-policies/{policy}",
    WORKSPACE_MANAGE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_compute_policy",
    summary: "One compute policy.",
    request: None,
    answers: &[Answer::json(200, "The policy.", schema::<ComputePolicy>)],
});

/// `PATCH /api/v1/w/{ws}/compute-policies/{policy}`.
pub static POLICY_PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/compute-policies/{policy}",
    WORKSPACE_MANAGE,
    Audit::Action("compute_policy.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_compute_policy",
    summary: "A merge patch of a policy (`null` removes a restriction); `If-Match` takes the `version`.",
    request: Some(schema::<ComputePolicyPatch>),
    answers: &[Answer::json(200, "The policy.", schema::<ComputePolicy>)],
});

/// `DELETE /api/v1/w/{ws}/compute-policies/{policy}`.
pub static POLICY_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/compute-policies/{policy}",
    WORKSPACE_MANAGE,
    Audit::Action("compute_policy.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_compute_policy",
    summary: "Deletes a compute policy; `If-Match` takes the `version`.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `GET /api/v1/w/{ws}/network/allowlist`.
pub static ALLOWLIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/network/allowlist",
    WORKSPACE_MANAGE,
    Audit::ReadNotRecorded,
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_network_allowlist",
    summary: "The workspace's network allowlist: the mode and the networks that may connect to its computes; \
              mode `off` and version 0 before the first save.",
    request: None,
    answers: &[Answer::json(200, "The list.", schema::<NetworkAllowlist>)],
});

/// `PUT /api/v1/w/{ws}/network/allowlist`.
pub static ALLOWLIST_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/network/allowlist",
    WORKSPACE_MANAGE,
    Audit::Action(network::UPDATE_ACTION),
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "put_network_allowlist",
    summary: "Replaces the whole network allowlist; open connections are never cut. `If-Match` takes the \
              `version` (stale: `412`). An empty list in mode `allowlist` needs `confirm: true`.",
    request: Some(schema::<NetworkAllowlistPut>),
    answers: &[Answer::json(200, "The list.", schema::<NetworkAllowlist>)],
});

/// `POST /api/v1/w/{ws}/network/allowlist:test`.
pub static ALLOWLIST_TEST: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/network/allowlist:test",
    WORKSPACE_MANAGE,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "test_network_allowlist",
    summary: "Whether the saved network allowlist lets a public connection from an address in. Changes nothing.",
    request: Some(schema::<NetworkAllowlistTest>),
    answers: &[Answer::json(
        200,
        "What the list does with the address.",
        schema::<NetworkAllowlistTested>,
    )],
});

/// The routes' entries, for the route table `platformd` assembles.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST,
        &CREATE,
        &GET,
        &PATCH,
        &DELETE,
        &START,
        &STOP,
        &RESTART,
        &RESIZE,
        &SIZES,
        &DECISIONS,
        &EVENTS,
        &CAPABILITIES,
        &SESSIONS,
        &CLOSE_SESSION,
        &QUERIES,
        &CANCEL_QUERY,
        &WORKLOAD,
        &TRUST_ROOTS,
        &POLICY_LIST,
        &POLICY_COMPLIANCE,
        &POLICY_CREATE,
        &POLICY_GET,
        &POLICY_PATCH,
        &POLICY_DELETE,
        &ALLOWLIST,
        &ALLOWLIST_PUT,
        &ALLOWLIST_TEST,
        &REPORT_TOKEN_LIST,
        &REPORT_TOKEN_CREATE,
        &REPORT_TOKEN_REVOKE,
    ]
}

/// Mounts the routes on a router whose state gives a [`ComputeApi`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    ComputeApi: FromRef<S>,
{
    router
        .mount(&LIST, read::list)?
        .mount(&CREATE, create::create)?
        .mount(&GET, read::get)?
        .mount(&PATCH, edit::patch)?
        .mount(&DELETE, edit::delete)?
        .mount(&START, act::start)?
        .mount(&STOP, act::stop)?
        .mount(&RESTART, act::restart)?
        .mount(&RESIZE, act::resize)?
        .mount(&SIZES, sizes::list)?
        .mount(&DECISIONS, decisions::list)?
        .mount(&EVENTS, events::list)?
        .mount(&CAPABILITIES, capabilities::get)?
        .mount(&SESSIONS, sessions::list)?
        .mount(&CLOSE_SESSION, sessions::close)?
        .mount(&QUERIES, queries::list)?
        .mount(&CANCEL_QUERY, queries::cancel)?
        .mount(&WORKLOAD, workload::get)?
        .mount(&TRUST_ROOTS, trust_roots::get)?
        .mount(&POLICY_LIST, policies::list)?
        .mount(&POLICY_COMPLIANCE, enforce::compliance)?
        .mount(&POLICY_CREATE, policies::create)?
        .mount(&POLICY_GET, policies::get)?
        .mount(&POLICY_PATCH, policies::patch)?
        .mount(&POLICY_DELETE, policies::delete)?
        .mount(&ALLOWLIST, network::get)?
        .mount(&ALLOWLIST_PUT, network::put)?
        .mount(&ALLOWLIST_TEST, network::test)?
        .mount(&REPORT_TOKEN_LIST, report_tokens::list)?
        .mount(&REPORT_TOKEN_CREATE, report_tokens::create)?
        .mount(&REPORT_TOKEN_REVOKE, report_tokens::revoke)
}

fn caller(caught: Option<axum::Extension<Caller>>) -> Result<Caller, HttpError> {
    caught.map(|axum::Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to read computes.",
        ))
    })
}

/// A JSON object body decoded as `T`: serde decodes a struct from an array by position as well, so a body that is
/// not an object (after leading white space) is refused first, with `what` naming the expected body.
fn object_body<T: serde::de::DeserializeOwned>(body: &[u8], what: &str) -> Result<T, HttpError> {
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(invalid(format!(
            "The body is not {what}: a JSON object is needed."
        )));
    }
    serde_json::from_slice(body).map_err(|e| invalid(format!("The body is not {what}: {e}.")))
}

fn invalid(message: impl Into<String>) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message))
}

fn internal(failure: impl Failure) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
            .with_cause(failure.cause()),
    )
}

/// A failure a route answers `500 internal` for: its cause, without the failure's text (which may hold a
/// stored value).
trait Failure {
    /// The cause the error line keeps.
    fn cause(&self) -> Cause;
}

impl Failure for Cause {
    fn cause(&self) -> Cause {
        self.clone()
    }
}

impl Failure for &'static str {
    fn cause(&self) -> Cause {
        Cause::new(self)
    }
}

impl Failure for StoreError {
    fn cause(&self) -> Cause {
        store_cause(self)
    }
}

impl Failure for sqlx::Error {
    fn cause(&self) -> Cause {
        database_cause(self)
    }
}

impl Failure for serde_json::Error {
    fn cause(&self) -> Cause {
        Cause::new("JSON: ")
            .words(match self.classify() {
                serde_json::error::Category::Io => "i/o",
                serde_json::error::Category::Syntax => "a syntax error",
                serde_json::error::Category::Data => "a value of the wrong shape",
                serde_json::error::Category::Eof => "the text ends early",
            })
            .words(" at line ")
            .number(self.line())
            .words(" column ")
            .number(self.column())
    }
}

impl Failure for tokio::task::JoinError {
    fn cause(&self) -> Cause {
        Cause::new(if self.is_panic() {
            "panicked"
        } else {
            "cancelled"
        })
    }
}

impl Failure for crate::start::AskError {
    fn cause(&self) -> Cause {
        match self {
            Self::Refused(refusal) => Cause::new("refused: ").words(refusal.error_class()),
            Self::NotFound => Cause::new("no such compute"),
            Self::NotRunning => Cause::new(crate::start::STOPPED),
            Self::Full(full) => {
                Cause::new("the queue of compute starts is full: ").words(full.as_str())
            }
            Self::Quota(_) => Cause::new("the organization's vCPU quota is full"),
            Self::Store(e) => store_cause(e),
        }
    }
}

/// A failure with what failed in front: `the delete's wake: ` and its cause.
fn during(what: &'static str, failure: &impl Failure) -> Cause {
    Cause::new(what).cause(&failure.cause())
}

impl Failure for crate::ParseError {
    fn cause(&self) -> Cause {
        Cause::new("a stored ")
            .words(self.what)
            .words(" ")
            .plain(&self.word)
            .words(" names no known value")
    }
}

impl Failure for crate::settings::LimitsError {
    fn cause(&self) -> Cause {
        let cause = Cause::new("stored limits: ");
        match self {
            Self::Malformed(_) => cause.words("malformed"),
            Self::Zero(field) => cause.words(field).words(" is zero"),
            Self::NeedsEngine { field, .. } => cause.words(field).words(" needs the engine"),
        }
    }
}

impl Failure for jiff::Error {
    fn cause(&self) -> Cause {
        Cause::new("a time out of range")
    }
}

impl Failure for std::num::TryFromIntError {
    fn cause(&self) -> Cause {
        Cause::new("a number out of range")
    }
}

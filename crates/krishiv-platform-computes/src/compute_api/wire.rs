// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute resource on the wire ("The compute resource and its sub-lists"; the console's stub
//! `ui/apps/console/api/openapi.stub.json`, `Compute`). Field names are the spec's list; a test compares the
//! generated schema's names with it.

use serde::Serialize;
use utoipa::ToSchema;

use crate::settings::Limits;

/// A compute (`GET /computes/{compute}`, each item of `GET /computes`).
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Compute {
    /// `cmp_...`.
    pub id: String,
    /// The name, as written.
    pub name: String,
    /// `shared`, `job`, `pipeline` (an open list).
    pub kind: String,
    /// A size name of `GET .../compute-sizes`.
    pub size: String,
    /// The compute profile.
    pub profile: String,
    /// `local`, `docker`, `kubernetes`, `setu`, `registered`, `serverless`.
    pub backend: String,
    /// The workload class a module set, or null.
    pub workload: Option<String>,
    /// The page state as a word; a `registered` compute is `running` or `unreachable` only.
    pub state: String,
    /// A `registered` compute's health word while `unreachable`; null while `running` and for every other backend.
    pub health_reason: Option<String>,
    /// Why the last member failed, while the state is `failed` or `failed_restarting`; null otherwise and for a
    /// `registered` compute.
    pub last_failure: Option<LastFailure>,
    /// A `registered` compute's trust of the install's root (set at register and by `PATCH`); null for every
    /// other backend.
    pub trusts_install_root: Option<bool>,
    /// A `registered` compute marked by a `--now` root rotation until its restart is confirmed: no new
    /// session reaches it; null for every other backend.
    pub trust_stale: Option<bool>,
    /// The start refusal, or null.
    pub start_refusal: Option<String>,
    /// The below-floor replace's wait for the owner, or null.
    pub floor_replace: Option<FloorReplace>,
    /// The caller's rights on the compute: `USE`, `RUN`, `MANAGE`.
    pub privileges: Vec<Privilege>,
    /// Where clients connect, or null while no member takes sessions (a `registered` compute: always).
    pub endpoints: Option<Endpoints>,
    /// Why a protocol of `endpoints` is null, or null.
    pub endpoints_note: Option<EndpointsNote>,
    /// Whether a page may send statements to the compute itself, with a statement token; while not, the console
    /// uses `platformd`'s statement routes.
    pub statements: StatementsCapability,
    /// The router's wake word with the router on; null with the router off and for a job compute.
    pub wake: Option<String>,
    /// `stable`, `lts`, `preview`, a minor line or an exact version.
    pub engine_setting: String,
    /// The exact version of the member that takes new sessions; null with none.
    pub engine_version: Option<String>,
    /// The Spark version the engine answers as.
    pub spark_version: String,
    /// Seconds; null is always on.
    pub idle_timeout: Option<u32>,
    /// The compute's own limits.
    pub limits: ComputeLimits,
    /// The live members' running queries; null until the query records are on main (AU-T2's `query_live`).
    pub running_queries: Option<u64>,
    /// The live members' queued queries; null until the query records are on main (AU-T2's `query_live`).
    pub queued_queries: Option<u64>,
    /// `ready_at` of the member that takes new sessions (RFC 3339); null with none.
    pub running_since: Option<String>,
    /// When the idle stop comes if no query does (RFC 3339); null unless the member is idle and `idle_timeout` is set.
    pub idle_stop_at: Option<String>,
    /// TA4.5's version, also the `ETag`; `PATCH` and `DELETE` take it in `If-Match`.
    pub generation: i64,
    /// RFC 3339.
    pub created_at: String,
    /// The owner.
    pub owner_principal: ComputePrincipal,
}

/// A right on a compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum Privilege {
    /// See it, read it.
    Use,
    /// Start it, run statements on it.
    Run,
    /// Stop, edit, delete it.
    Manage,
}

/// A principal with its name (the console's `NamedPrincipal`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputePrincipal {
    /// `person` or `service_principal`.
    pub kind: String,
    /// Its id (`usr_...`, `sp_...`).
    pub id: String,
    /// Its name.
    pub name: String,
}

/// `endpoints`: where a client connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Endpoints {
    /// Spark Connect's `host:port` (or the router's host name), or null.
    pub spark_connect: Option<String>,
    /// Flight SQL's `host:port` (or the router's `-f` host name), or null.
    pub flight_sql: Option<String>,
    /// 443 with the router on; null with it off and for a `registered` compute.
    pub port: Option<u16>,
    /// The roots that verify the chain a client meets: `public`, `platform` or `admin`; null where not yet defined.
    /// A page sends statements to the compute only under `public`: it cannot give `fetch` a root.
    pub tls_root: Option<TlsRoot>,
    /// The statement routes' `host:port` (the router's `-http` host name, or the member's Spark Connect address
    /// with the router off), or null while `statements` is unavailable. Never the member's admin listener.
    pub statements: Option<String>,
}

/// `statements`: the compute's statement surface, as a page reads it before it mints a statement token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatementsCapability {
    /// True when every member that takes sessions serves the statement routes and enforces the compute's own
    /// token audience.
    pub available: bool,
    /// Why not, or null while available.
    pub reason: Option<StatementsUnavailable>,
}

impl StatementsCapability {
    /// Not available, for `reason`.
    #[must_use]
    pub fn unavailable(reason: StatementsUnavailable) -> Self {
        Self {
            available: false,
            reason: Some(reason),
        }
    }
}

/// `statements.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatementsUnavailable {
    /// No member takes sessions: the page asks for the state and starts the compute first.
    NoMember,
    /// A member that takes sessions has no statement surface (an engine before it).
    EngineHasNoStatements,
    /// A member that takes sessions does not enforce the compute's own token audience.
    EngineLacksComputeAudience,
    /// A job compute: its run reaches its member directly.
    JobCompute,
    /// A `registered` compute: the platform mints no token for a server it does not run.
    Registered,
}

/// `endpoints.tls_root`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TlsRoot {
    /// The public set.
    Public,
    /// The install authority's root (`trust-roots.pem`).
    Platform,
    /// The `registered` server's admin's.
    Admin,
}

/// `endpoints_note`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EndpointsNote {
    /// The backend publishes no client-reachable address for a protocol.
    NotPublished,
    /// The endpoints are reachable on the compute's machine only.
    LoopbackOnly,
    /// A wildcard bind and no `compute.client_address`: both protocols are null.
    NoClientAddress,
    /// A `registered` compute with no `flight_sql_url`.
    NotRegistered,
}

/// `last_failure`: the newest member's end, as the compute's event says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LastFailure {
    /// The member's stable word: `start_failed`, `start_timeout`, `crashed`, ...
    pub reason: String,
    /// What happened. For a member that was never ready, with the last lines its engine wrote.
    pub message: Option<String>,
    /// When (RFC 3339).
    pub at: String,
}

/// `floor_replace`: the below-floor replace's bound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FloorReplace {
    /// The engine setting the wait is for.
    pub engine_setting: String,
    /// The last replace's failure.
    pub last_failure: Option<String>,
}

/// `limits`: `None` is no limit of the compute's own. Also the schema of a create's and a patch's
/// `limits`, which [`crate::settings::Limits`] reads with unknown fields refused, so the schema says so too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputeLimits {
    /// Concurrent queries.
    pub concurrency: Option<u32>,
    /// Memory per query in bytes.
    pub memory_per_query_bytes: Option<u64>,
    /// Statement time limit in seconds.
    pub time_limit_seconds: Option<u32>,
    /// Null (and refused when set) until E6.
    pub scan_bytes: Option<u64>,
    /// Null (and refused when set) until E6.
    pub result_bytes: Option<u64>,
}

impl From<Limits> for ComputeLimits {
    fn from(l: Limits) -> Self {
        Self {
            concurrency: l.concurrency,
            memory_per_query_bytes: l.memory_per_query_bytes,
            time_limit_seconds: l.time_limit_seconds,
            scan_bytes: l.scan_bytes,
            result_bytes: l.result_bytes,
        }
    }
}

/// `GET /computes`: a TA4.3 page.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ComputeList {
    /// The page's computes.
    pub items: Vec<Compute>,
    /// The next page's token, or null on the last page.
    pub next_page_token: Option<String>,
}

/// A `PATCH` body as the document writes it: a JSON merge patch (RFC 7396) of the editable fields. A field left
/// out keeps its value; `null` removes `idle_timeout` (always on) and `flight_sql_url`, and `limits: null` removes
/// every limit; `null` is refused for the others. `limits` entries are merged; `{}` changes nothing. Any other
/// field is refused.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ComputePatch {
    /// Seconds, or `null` for always on.
    pub idle_timeout: Option<u32>,
    /// `stable`, `lts`, `preview`, a minor line or an exact version.
    #[schema(nullable = false)]
    pub engine_setting: Option<String>,
    /// The compute's profile.
    #[schema(nullable = false)]
    pub profile: Option<String>,
    /// The compute's own limits, merged into the stored ones; `null` removes every limit.
    pub limits: Option<ComputeLimits>,
    /// A registered compute's Spark Connect address.
    #[schema(nullable = false)]
    pub url: Option<String>,
    /// A registered compute's Flight SQL address, or `null` for none.
    pub flight_sql_url: Option<String>,
    /// A registered compute: the server trusts the install's root.
    #[schema(nullable = false)]
    pub trusts_install_root: Option<bool>,
}

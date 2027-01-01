// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute resource on the wire ("The compute resource and its sub-lists"; the console's stub
//! `ui/apps/console/api/openapi.stub.json`, `Compute`). Field names are the spec's list; a test compares the
//! generated schema's names with it.

use serde::Serialize;
use utoipa::ToSchema;

use crate::auto::{Bounds, Knob, Mode};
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
    /// `records_buffer_full` while a live member's records collector has a full buffer and has stopped reading, so
    /// records arrive late; null otherwise.
    pub records_reason: Option<String>,
    /// Why this compute reaches none of the managed tables while they are in an object store: `static_keys`, the store
    /// gives no short-lived keys; `engine_too_old`, the engine does not keep one person's key from another. Null
    /// otherwise and for a `registered` compute.
    pub managed_tables_reason: Option<String>,
    /// Why the last member failed, while the state is `failed` or `failed_restarting`; null otherwise and for a
    /// `registered` compute.
    pub last_failure: Option<LastFailure>,
    /// What the start of a member waits for, while the platform tries it again until its start timeout; null
    /// otherwise and for a `registered` compute.
    pub start_waiting: Option<StartWaiting>,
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
    /// The version a start runs because this release has none that `engine_setting` names; null when it has one, for
    /// a registered compute and on an install without an engine of its own.
    pub engine_fallback: Option<String>,
    /// The exact version of the member that takes new sessions; null with none.
    pub engine_version: Option<String>,
    /// The Spark version the engine answers as.
    pub spark_version: String,
    /// Seconds; null is always on.
    pub idle_timeout: Option<u32>,
    /// The compute's own limits.
    pub limits: ComputeLimits,
    /// `auto`: Auto may move `idle_timeout` and `limits.concurrency` within `auto`, except a field in `pinned`.
    pub mode: ComputeMode,
    /// The bounds of Auto's values.
    pub auto: AutoBounds,
    /// The fields that a create or a change named, which Auto does not move.
    pub pinned: Vec<PinnedField>,
    /// The values in effect of the fields that Auto can move.
    pub effective: Effective,
    /// How each limit in effect is enforced.
    pub enforcement: LimitEnforcement,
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

/// `start_waiting`: why a member's start has not been accepted yet, as the compute's event says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StartWaiting {
    /// A stable word: `local_user_freeing` (a member that ended still holds the user the new one needs) or
    /// `backend_unavailable` (an open list).
    pub reason: String,
    /// What the backend answered.
    pub message: String,
    /// Since when it waits for this (RFC 3339).
    pub since: String,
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
    /// Statement time limit in seconds; `enforcement` says whether a session can change it.
    pub time_limit_seconds: Option<u32>,
    /// Queries that may wait for a slot; 0 lets none wait.
    pub max_queued: Option<u32>,
    /// Null (and refused when set) until engine K2-E2.
    pub max_queued_time_s: Option<u32>,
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
            max_queued: l.max_queued,
            max_queued_time_s: l.max_queued_time_s,
            scan_bytes: l.scan_bytes,
            result_bytes: l.result_bytes,
        }
    }
}

/// `mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComputeMode {
    /// Auto moves the fields that are not pinned.
    Auto,
    /// Every field is as set.
    Fixed,
}

impl From<Mode> for ComputeMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Auto => Self::Auto,
            Mode::Fixed => Self::Fixed,
        }
    }
}

/// `auto`: the bounds of Auto's values. Also the schema of a create's and a patch's `auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AutoBounds {
    /// The shortest idle timeout in seconds; null is one minute.
    pub idle_timeout_min_s: Option<u32>,
    /// The longest idle timeout in seconds; null is the compute's own `idle_timeout`, which Auto then only shortens.
    pub idle_timeout_max_s: Option<u32>,
    /// The least concurrent queries; null is 1.
    pub concurrency_min: Option<u32>,
    /// The most concurrent queries; null is no bound.
    pub concurrency_max: Option<u32>,
}

impl From<Bounds> for AutoBounds {
    fn from(b: Bounds) -> Self {
        Self {
            idle_timeout_min_s: b.idle_timeout_min_s,
            idle_timeout_max_s: b.idle_timeout_max_s,
            concurrency_min: b.concurrency_min,
            concurrency_max: b.concurrency_max,
        }
    }
}

/// A field that Auto can move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PinnedField {
    /// `idle_timeout`.
    IdleTimeout,
    /// `limits.concurrency`.
    Concurrency,
}

impl From<Knob> for PinnedField {
    fn from(knob: Knob) -> Self {
        match knob {
            Knob::IdleTimeout => Self::IdleTimeout,
            Knob::Concurrency => Self::Concurrency,
        }
    }
}

/// `effective`: the value that a person set, or else Auto's within its bounds, or else the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct Effective {
    /// Seconds; null is no idle stop by a timeout.
    pub idle_timeout: Option<u32>,
    /// Concurrent queries; null is no limit of the compute's own. `enforcement` says whether it is in force.
    pub concurrency: Option<u32>,
}

/// How a limit is enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// The engine holds every session to it.
    Locked,
    /// The default of new sessions: a session can change it, and an open one keeps the value it has.
    SessionDefault,
    /// Stored, not in force.
    Pending,
    /// Stored, and never in force: the platform does not configure a `registered` compute's server.
    NotApplicable,
}

/// `enforcement`: one entry per limit, null where the limit is not set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct LimitEnforcement {
    /// Of `limits.concurrency`.
    pub concurrency: Option<Enforcement>,
    /// Of `limits.memory_per_query_bytes`.
    pub memory_per_query_bytes: Option<Enforcement>,
    /// Of `limits.time_limit_seconds`.
    pub time_limit_seconds: Option<Enforcement>,
    /// Of `limits.max_queued`.
    pub max_queued: Option<Enforcement>,
}

impl LimitEnforcement {
    /// The enforcement of each limit `in_effect` sets. On a backend whose members take the platform's group document
    /// ([`crate::resource_groups::writes_groups`]) `concurrency`, `max_queued` and `memory_per_query_bytes` (and
    /// `time_limit_seconds` when `time_held`: every live member's engine takes it,
    /// [`crate::resource_groups::takes_time_limit`]) are
    /// [`Enforcement::Locked`] where `in_force` (the limits the pass writes) holds the same value: the pass sets them on
    /// every running member and on each one that replaces it. While `groups_held` is false (a running member does
    /// not hold the limits in force yet, [`crate::resource_groups::holds_limits`]) they are pending too. Every other limit that is set is
    /// [`Enforcement::Pending`]; on a `registered` compute, which has no member, [`Enforcement::NotApplicable`].
    #[must_use]
    pub fn of(
        in_effect: &Limits,
        in_force: &Limits,
        backend: &str,
        groups_held: bool,
        time_held: bool,
    ) -> Self {
        let word = if backend == "registered" {
            Enforcement::NotApplicable
        } else {
            Enforcement::Pending
        };
        let written = groups_held && crate::resource_groups::writes_groups(backend);
        let stated = |set: bool| set.then_some(word);
        let grouped = |effect: Option<u64>, force: Option<u64>| {
            effect.map(|v| {
                if written && force == Some(v) {
                    Enforcement::Locked
                } else {
                    word
                }
            })
        };
        Self {
            concurrency: grouped(
                in_effect.concurrency.map(u64::from),
                in_force.concurrency.map(u64::from),
            ),
            memory_per_query_bytes: grouped(
                in_effect.memory_per_query_bytes,
                in_force.memory_per_query_bytes,
            ),
            time_limit_seconds: if time_held {
                grouped(
                    in_effect.time_limit_seconds.map(u64::from),
                    in_force.time_limit_seconds.map(u64::from),
                )
            } else {
                stated(in_effect.time_limit_seconds.is_some())
            },
            max_queued: grouped(
                in_effect.max_queued.map(u64::from),
                in_force.max_queued.map(u64::from),
            ),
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
    /// `auto` or `fixed`, which drops the values that Auto chose.
    #[schema(nullable = false, value_type = Option<ComputeMode>)]
    pub mode: Option<String>,
    /// The bounds of Auto's values, merged into the stored ones; `null` removes every bound.
    pub auto: Option<AutoBounds>,
    /// The fields that stay pinned: leave one out to give it free. A field that this change names is pinned too,
    /// so send only the fields that a person changed.
    #[schema(nullable = false, value_type = Option<Vec<PinnedField>>)]
    pub pinned: Option<Vec<String>>,
    /// A registered compute's Spark Connect address.
    #[schema(nullable = false)]
    pub url: Option<String>,
    /// A registered compute's Flight SQL address, or `null` for none.
    pub flight_sql_url: Option<String>,
    /// A registered compute: the server trusts the install's root.
    #[schema(nullable = false)]
    pub trusts_install_root: Option<bool>,
}

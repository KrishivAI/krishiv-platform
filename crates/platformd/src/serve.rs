// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve`: the store checks, the public and ops listeners and the housekeeping loop of one process.
//!
//! **Start order** ([`start`]): the OIDC client ([`oidc_client`]: a set
//! [`krishiv_platform_identity::secret_ref::SECRETS_DIR`] must be a directory), then
//! [`Store::verify`] (each pool's role, never a superuser or `BYPASSRLS` one), then
//! the schema's compatibility row ([`migrate::schema_compat`]: this binary's [`RELEASE`] must be one the schema
//! admits), then [`partitions::ensure`] on the housekeeping role's connection, then the install authority is
//! read or made ([`AUTHORITY_DIR`], optional; [`crate::install_authority`]), then both routers are built, then
//! the ops and public addresses are bound. Any failure before the bind ends the process with no port open; each
//! database step has a time limit ([`START_STEP_TIMEOUT`]).
//!
//! **Readiness:** `/readyz` answers `200` while the process serves and the compatibility row, read on each probe
//! under [`PROBE_TIMEOUT`], still admits [`RELEASE`]; `503` when the read fails or refuses.
//!
//! **Shutdown** ([`Started::run`]): the caller makes its signal streams before [`start`], so a stop during the
//! checks is seen. When `shutdown` resolves, `/readyz` turns `503` at once and the public listener stops
//! accepting and drains its open requests; the ops listener stops only after that, so `/readyz` answers `503`
//! for the whole drain; the housekeeping loop ends after its current pass. A listener that ends early stops the
//! process the same way and is reported. The volumes' copy worker ([`crate::volume_files`]) stops with the
//! first stage; a copy it was in the middle of is finished by the next run.
//!
//! **Caller address:** the public listener gives each request its TCP peer as `ConnectInfo<SocketAddr>` (the
//! sign-in records' `client_ip` and the per-peer sign-in limit read it). Behind reverse proxies,
//! [`PUBLIC_TRUSTED_PROXIES`] (and [`PUBLIC_FORWARDED_HEADER`]) set the forwarded-address rule
//! ([`krishiv_platform_api::forwarded`]), with [`PUBLIC_TRUSTED_NETWORKS`] required beside it (the networks the
//! proxies connect from); off by default, and the listener is not served behind a proxy without it.
//!
//! **Connections:** one replica opens up to 16 application, 8 + 8 cross-organization and position connections
//! (the `LISTEN`s of the operations, the housekeeping, the compute loop and the volumes' copy worker hold up to 4 of
//! the cross-organization 8), and one housekeeping connection (the records
//! partitions, at start and in the hourly `records.partitions` work): 33. Size `max_connections` for that times the replicas.
//!
//! **Sign-in and access:** the public router authenticates every request with identity's layer
//! ([`krishiv_platform_identity::authn::authenticate`]: a session cookie or a bearer token gives the
//! [`Caller`](krishiv_platform_api::Caller); none leaves the request without one, so a `Credential::Needs` route answers `401`) and decides
//! with [`PublicCheck`]: the access module's decision for a volume (roles, grants, teams, ownership) and its minimal
//! checker for every other kind ([`RoleCheck`], ID1-6a: organization admin and workspace roles). The
//! sign-in routes ([`krishiv_platform_identity::routes`]: setup link, setup, password, methods, OIDC) and the
//! caller's own profile, sessions and tokens ([`krishiv_platform_identity::own`]) are mounted, and so are the access
//! module's grant, `access:explain`, shared-with and role-binding routes, workspace and organization
//! ([`krishiv_platform_access::entries`]; grants resolve the workspace, governed tags and the catalog's securables
//! ([`crate::catalog_objects::with_catalog_objects`]); a kind without a resolver is `404`). **The gate honours less than these routes
//! write:** they write and explain by the full decision, the gate reads memberships and the roles bound to the caller
//! itself. So a role bound to a team, `USE` granted to a person who is not a member, and `MANAGE` on the workspace
//! given by a grant have no effect on the gate until it decides with the full decision, although `access:explain` says
//! they hold. Volumes' files, the catalog's own routes and the Iceberg REST catalog decide each object by its
//! grants. A cookie session's
//! state-changing request is admitted only from the console's origin ([`CONSOLE_URL`], the frame's
//! `allowed_origins`); the sign-in routes' host is that origin's. The public table holds only the entries of
//! mounted modules: [`krishiv_platform_api::ApiRouter::finish`] refuses an unmounted one. The Iceberg REST catalog
//! is a protocol root inside the frame (its errors keep the specification's body; bearer credentials only); it and
//! the statement routes run over fail-closed stand-ins until their real sides exist (`mounts`, core gap W2).
//!
//! **MCP** (`mcp_mount`): `/w/{workspace}/mcp`, `/w/{workspace}/mcp/c/{compute}` and the protected-resource metadata
//! are on the public listener, in a frame of their own beside the API's, so they are not in its route table. Off,
//! with a log line, when [`CONSOLE_URL`] is plain `http` on another host.
//!
//! **Program-internal socket** ([`LISTEN_PROGRAMS`], optional; unset: no such listener, and the MCP role of this
//! process still calls the same router in process): the all-in-one form of the program-internal listener, a Unix
//! socket whose peers are proven by their user id. Only `platformd`'s own user is a program there, as `Platformd`
//! in the role `platform-mcp`: the MCP role of the same process or container. It serves the MCP statement route (`POST /internal/v1/mcp/statements`) over the store
//! ([`crate::mcp_statements`]), fail closed past the token and compute checks. It drains with the public listener.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::ext::Extensions;
use axum::Router;
use axum::http::{HeaderName, HeaderValue};
use jiff::Timestamp;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::console::{Console, ConsoleError};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::forwarded::{Forwarded, ProxyNetwork};
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::internal::{CertPrograms, InternalAuth, PeerPrograms, Program};
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::serve::{
    OpsProbe, ProbeFuture, bind_unix, ops_entries, ops_router, serve_tcp, serve_unix,
};
use krishiv_platform_api::system_health::{
    SystemHealth, mount_system_health, system_health_entries,
};
use krishiv_platform_api::usage::{Usage, mount_usage};
use krishiv_platform_api::{
    ApiRouter, FrameConfig, Listener, Metrics, MountError, Protocol, RouteEntry, RouteProblem,
    RouteTable, VERSION, frame_entries,
};
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_catalog::context::routes::mount_context;
use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_catalog::iceberg::routes::{
    BODY_LIMIT as ICEBERG_BODY_LIMIT, DEADLINE as ICEBERG_DEADLINE, ROOT as ICEBERG_ROOT,
    frame_error,
};
use krishiv_platform_catalog::{FoldVersionError, check_fold_version};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_computes::health::ComputesHealth;
use krishiv_platform_computes::home::ComputesHome;
use krishiv_platform_computes::local;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start_queue;
use krishiv_platform_computes::statement_api::{EngineReattach, StatementApi, StatementEngine};
use krishiv_platform_computes::statements::statements_work;
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::watch::{BudgetWatch, Sizes};
use krishiv_platform_identity::agent_sweep::{Held, SuspendedSessions, removal_work};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::authority::{AuthorityError, ProgramCertificate};
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::exchange_keys::OutboundExchangeKeys;
use krishiv_platform_identity::oidc_client::OutboundOidcClient;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_mcp::internal::{MCP_ROLE, STATEMENTS, run_statement};
use krishiv_platform_mcp::reads::{McpReads, READS, run_read};
use krishiv_platform_notebooks::routes::mount_notebooks;
use krishiv_platform_outbound::resolve::SystemResolver;
use krishiv_platform_outbound::{Egress, Rules};
use krishiv_platform_projects::room::Limits;
use krishiv_platform_projects::routes::{Projects, mount_projects, project_entries};
use krishiv_platform_records::alert_routes::{AlertRules, alert_rule_entries, mount_alert_rules};
use krishiv_platform_records::audit::{AuditTrail, audit_entries, mount_audit};
use krishiv_platform_records::diagnoses::{Diagnoses, DiagnosesFailure, MemoryOfSize};
use krishiv_platform_records::expire::UsageExpire;
use krishiv_platform_records::health::QueriesHealth;
use krishiv_platform_records::hours::UsageSplit;
use krishiv_platform_records::late::UsageLate;
use krishiv_platform_records::queries::{Queries, mount_queries, query_entries};
use krishiv_platform_records::serve::IngestService;
use krishiv_platform_store::migrate::{self, Release, SchemaCompat};
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::queue::housekeeping::{Housekeeping, store_work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::{self, partitions};
use krishiv_platform_store::{Store, StoreConfig, StoreError};
use krishiv_platform_telemetry::metrics::StartQueue;
use krishiv_platform_types::clock::{Clock, SystemClock};

use crate::access_mount::access_routes;
use crate::agent_sessions::MemberSessions;
use crate::compute_internal;
use crate::config::{CONSOLE_URL, console_url};
use crate::managed::{ManagedCommits, STORAGE_ROOT, StorageRoot};
use crate::mcp_mount;
use crate::object_store::ObjectStoreConfig;
use krishiv_platform_catalog::api::branch_routes::mount_branches;
use krishiv_platform_catalog::api::browse::mount_browse;
use krishiv_platform_catalog::api::trash_routes::mount_trash;
use krishiv_platform_catalog::branches::bases::BranchBases;
use krishiv_platform_catalog::branches::cleanup::BranchCleanup;
use krishiv_platform_catalog::branches::expiry::BranchExpiry;
use krishiv_platform_catalog::branches::strays::StrayRefs;
use krishiv_platform_catalog::samples::bundle::DirBundle;
use krishiv_platform_catalog::samples::install::SampleData;
use krishiv_platform_catalog::samples::route::{Samples, mount_samples};
use krishiv_platform_catalog::samples::sweep::{SweepError, sweep};
use krishiv_platform_identity::verifier::PlatformKeys;
use sqlx::postgres::PgConnectOptions;
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::watch;
use uuid::Uuid;

use crate::compute_loop::{self, Computes, SignerReaders};
use crate::computes_mount::{self, RoleComputes, SetupComputes};
use crate::flag_routes;
use crate::install_authority::InstallAuthority;
use crate::job_loops::JobLoops;
use crate::log_text::log_error;
use crate::mcp_reads::StoreReads;
use crate::mcp_statements;
use crate::mounts::{self, PublicState};
use crate::notebooks_mount;
use crate::program_engine::ProgramEngine;
use crate::programs_tls::{ProgramsTls, ProgramsTlsConfig};
use crate::settings_file::Settings;
use crate::statement_access::DecisionStatements;
use crate::system_health::{
    CollectorPart, DatabasePart, DiskPart, KeptRoot, SigningKeyPart, StoragePart,
};
use crate::volume_access::PublicCheck;
use crate::volume_files::{self, VolumeCopies, VolumeStore};
use crate::webhook_routes;

/// The file holding the application role's database URL.
pub const APP_URL_FILE: &str = "KRISHIV_DATABASE_APP_URL_FILE";
/// The file holding the cross-organization role's database URL.
pub const XORG_URL_FILE: &str = "KRISHIV_DATABASE_XORG_URL_FILE";
/// The file holding the relay's position role's database URL.
pub const POSITION_URL_FILE: &str = "KRISHIV_DATABASE_POSITION_URL_FILE";
/// The file holding the housekeeping role's database URL (records partitions).
pub const HOUSEKEEPING_URL_FILE: &str = "KRISHIV_DATABASE_HOUSEKEEPING_URL_FILE";
/// The public listener's address (`ip:port`). Plain HTTP, so a loopback address only (`127.0.0.0/8`, `::1`;
/// [`check_plain_listener`]) unless [`CONTAINER_PUBLISHED_ON_LOOPBACK`] is set.
pub const LISTEN_PUBLIC: &str = "KRISHIV_LISTEN_PUBLIC";
/// The ops listener's address (`ip:port`): a loopback address only, as [`LISTEN_PUBLIC`].
pub const LISTEN_OPS: &str = "KRISHIV_LISTEN_OPS";
/// `1` lets the public and ops listeners bind a non-loopback address: the compose form only, whose container address
/// is published on the host's loopback. Not a config-file key and not in the config reference; every start with it
/// set and such a bind logs a warning naming it. Unset or empty: off; any other value is refused.
pub const CONTAINER_PUBLISHED_ON_LOOPBACK: &str =
    "KRISHIV_PLATFORMD_CONTAINER_PUBLISHED_ON_LOOPBACK";
/// The reason word when a plain-HTTP listener is given a non-loopback address: `serve` has no TLS
/// certificate and key to serve it with.
pub const PUBLIC_BIND_NEEDS_TLS: &str = "public_bind_needs_tls";
/// The reason word for an IPv4-mapped IPv6 listen address (`::ffff:127.0.0.1`): no form of an address is left
/// undefined.
pub const LISTEN_MAPPED_ADDRESS: &str = "listen_mapped_address";
/// The reason word for a listen address that is not an IP literal with a port (a host name such as
/// `localhost`): the listener binds exactly the address it is given, never a name's lookup.
pub const LISTEN_NOT_IP: &str = "listen_not_ip";
/// A console build directory served in place of the compiled-in files (development); optional.
pub const CONSOLE_DIR: &str = "KRISHIV_CONSOLE_DIR";
/// The program-internal Unix socket's path; optional (unset or empty: no program-internal listener). Its directory
/// must give others no access ([`bind_unix`]).
pub const LISTEN_PROGRAMS: &str = "KRISHIV_LISTEN_PROGRAMS";
/// The compute-internal listener's address ([`crate::compute_internal`]); unset or empty: no such listener. A
/// loopback address only ([`check_compute_internal`]): the listener is plain HTTP until it presents TA4.20's
/// server certificate.
pub const LISTEN_COMPUTE_INTERNAL: &str = "KRISHIV_LISTEN_COMPUTE_INTERNAL";
/// The program-internal TLS listener's address ([`crate::programs_tls`]); unset or empty: no such listener. Any
/// address but an IPv4-mapped one or one another listener has; needs [`AUTHORITY_DIR`].
pub const LISTEN_PROGRAMS_TLS: &str = "KRISHIV_LISTEN_PROGRAMS_TLS";
/// The program TLS listener's server-certificate names: comma-separated DNS names, at least one.
pub const LISTEN_PROGRAMS_TLS_NAMES: &str = "KRISHIV_LISTEN_PROGRAMS_TLS_NAMES";
/// An absolute path `platformd` writes the install root's PEM to (mode 0444, by a rename) each time it reads or
/// makes the install authority, for the router to trust the program TLS listener with; optional, and only with
/// [`LISTEN_PROGRAMS_TLS`].
pub const INSTALL_ROOT_FILE: &str = "KRISHIV_INSTALL_ROOT_FILE";
/// The install authority's directory (`computes.md` section 6.8), under `platformd`'s data directory and
/// readable by its user only; optional (unset or empty: no authority, and no program certificate for the engine
/// calls). The first start or first use after `init` that finds no authority and no record of one makes it, with
/// an `install_authority.create` record; one that does not read, is missing or is not the recorded one stops the
/// start, never replaced ([`crate::install_authority`]).
pub const AUTHORITY_DIR: &str = "KRISHIV_AUTHORITY_DIR";
/// The sample bundle's folder (`deploy/samples/build.sh`'s output: `<dir>/<table>/*.parquet`); optional. Set, it
/// must open ([`DirBundle::open`]) and needs [`STORAGE_ROOT`], or the start stops; unset or empty, the console's
/// "Load sample data" ends `failed` (no files) and nothing else changes.
pub const SAMPLES_DIR: &str = "KRISHIV_SAMPLES_DIR";
/// The program-internal socket's mode: `platformd`'s user and group only.
const PROGRAMS_SOCKET_MODE: u32 = 0o660;

/// The console's built files compiled in by the `console` feature (`build.rs`); empty without the feature or
/// without a build, and then the public listener answers console paths with a one-line page.
pub static CONSOLE_FILES: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/console_files.rs"));
/// The number of trusted reverse proxies in front of the public listener; unset or `0` (the default): none, the
/// TCP peer is the caller's address and any forwarded header is ignored
/// ([`krishiv_platform_api::forwarded`]).
pub const PUBLIC_TRUSTED_PROXIES: &str = "KRISHIV_PUBLIC_TRUSTED_PROXIES";
/// The header those proxies append the caller's address to; only with [`PUBLIC_TRUSTED_PROXIES`] above `0`.
/// Default `x-forwarded-for`.
pub const PUBLIC_FORWARDED_HEADER: &str = "KRISHIV_PUBLIC_FORWARDED_HEADER";
/// The networks the innermost of those proxies connects from, comma-separated (`10.0.0.0/8, 2001:db8::/32`; a bare
/// address is one address); required with [`PUBLIC_TRUSTED_PROXIES`] above `0`, refused without it. A request whose
/// TCP peer is in none of them is refused (`400`).
pub const PUBLIC_TRUSTED_NETWORKS: &str = "KRISHIV_PUBLIC_TRUSTED_NETWORKS";

/// Connections of the application pool.
const APP_CONNECTIONS: u32 = 16;
/// Connections of each cross-organization pool: the housekeeping loop's and the operations' `LISTEN` hold one
/// each for the life of the process.
const XORG_CONNECTIONS: u32 = 8;
/// How long a call waits for a pool's connection.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
/// The limit on each database step of [`start`] (a connect has none of its own: a host that does not answer would
/// hang the start without a message).
pub const START_STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// The limit on `/readyz`'s read of the compatibility row and on `/metrics`' of the queue of starts.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// The server-side limit (`lock_timeout` and `statement_timeout`) on each statement of that read, under
/// [`PROBE_TIMEOUT`]: a read the client gives up on would otherwise hold its pooled connection until the server
/// answers, and a few probes against a locked row or a slow database would empty the cross-organization pool.
const PROBE_STATEMENT_TIMEOUT: &str =
    "SET LOCAL lock_timeout = '1500ms'; SET LOCAL statement_timeout = '1500ms'";

/// This binary's release (`<major>.<minor>` of the package version), as the compatibility row names releases.
pub const RELEASE: Release = Release::new(
    parse_u32(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u32(env!("CARGO_PKG_VERSION_MINOR")),
);

const fn parse_u32(text: &str) -> u32 {
    let bytes = text.as_bytes();
    let mut value = 0_u32;
    let mut i = 0;
    while i < bytes.len() {
        value = value * 10 + (bytes[i] - b'0') as u32;
        i += 1;
    }
    value
}

/// Why `serve` could not start or stopped.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// A setting is missing or malformed; the message names the variable, never a URL.
    #[error("{0}")]
    Config(String),
    /// The store refused a role or could not be reached.
    #[error("the store: {0}")]
    Store(#[from] StoreError),
    /// The stored name keys were made by another fold version: names would be found and compared wrongly.
    #[error("the name keys: {0}")]
    Names(#[from] FoldVersionError),
    /// The start's sweep of stopped sample installs failed (the store, not a setting).
    #[error("the samples sweep: {0}")]
    Sweep(#[from] SweepError),
    /// The route table is inconsistent.
    #[error("the route table: {0:?}")]
    Table(Vec<RouteProblem>),
    /// A router could not be built.
    #[error("the router: {0}")]
    Router(#[from] MountError),
    /// The console's files are not a whole build.
    #[error("the console: {0}")]
    Console(#[from] ConsoleError),
    /// An address could not be bound.
    #[error("bind {addr}: {source}")]
    Bind {
        /// The address.
        addr: SocketAddr,
        /// The bind's error.
        source: io::Error,
    },
    /// The program-internal socket could not be bound.
    #[error("bind {}: {source}", .path.display())]
    BindSocket {
        /// The socket's path.
        path: PathBuf,
        /// The bind's error.
        source: io::Error,
    },
    /// The schema is not one this release may run on, or has no compatibility row.
    #[error("this binary is release {release}; the schema {}", describe(*.schema))]
    Schema {
        /// This binary's release.
        release: Release,
        /// The schema's compatibility row, `None` when the schema has none (not migrated).
        schema: Option<SchemaCompat>,
    },
    /// A database step of the start did not finish within [`START_STEP_TIMEOUT`].
    #[error("{0} did not finish within {START_STEP_TIMEOUT:?}")]
    Timeout(&'static str),
    /// A listener failed while serving, or ended before shutdown.
    #[error("serve: {0}")]
    Serve(io::Error),
    /// The install authority could not be made or read ([`AUTHORITY_DIR`]); the start stops (never a new one).
    #[error("{0}")]
    Authority(#[from] AuthorityError),
    /// The install authority is due for a renewal and this machine's clock is too far from the database's to sign it;
    /// nothing was written.
    #[error(
        "this machine's clock is {} s from the database's; correct the one that is wrong",
        .off.as_secs()
    )]
    AuthorityClock {
        /// How far apart the two are.
        off: Duration,
    },
    /// The install authority was renewed, but the renewal's record could not be written.
    #[error("the certificates are renewed, their record is not written: {0}")]
    AuthorityRecord(Box<ServeError>),
    /// The directory holds another authority than the install recorded.
    #[error("{}: {}: root {found}, recorded {recorded}", crate::install_authority::MISMATCH, dir.display())]
    AuthorityMismatch {
        /// The directory.
        dir: PathBuf,
        /// The recorded root fingerprint.
        recorded: String,
        /// The directory's root fingerprint.
        found: String,
    },
}

fn describe(schema: Option<SchemaCompat>) -> String {
    schema.map_or_else(
        || "has no compatibility row (not migrated)".to_owned(),
        |s| {
            format!(
                "is release {} and admits releases from {}",
                s.schema_release, s.oldest_release
            )
        },
    )
}

/// What `serve` needs: the four roles' connections, the two addresses and the object store.
///
/// The listener rule is checked by [`ServeConfig::from_vars`], which `platformd serve` goes through; a config
/// built by hand, as in the tests, is not checked.
#[derive(Clone)]
pub struct ServeConfig {
    /// The application role.
    pub app: PgConnectOptions,
    /// The cross-organization role.
    pub cross_org: PgConnectOptions,
    /// The relay's position role.
    pub position: PgConnectOptions,
    /// The housekeeping role (records partitions only).
    pub housekeeping: PgConnectOptions,
    /// The public listener's address.
    pub public: SocketAddr,
    /// The ops listener's address.
    pub ops: SocketAddr,
    /// The object store, when the install gives one ([`ObjectStoreConfig::from_vars`]).
    pub object_store: Option<ObjectStoreConfig>,
    /// A console build directory to serve instead of the compiled-in files ([`CONSOLE_DIR`]).
    pub console_dir: Option<PathBuf>,
    /// The public listener's forwarded-address rule; `None`: the TCP peer is the caller's address.
    pub forwarded: Option<Forwarded>,
    /// The console's origin ([`CONSOLE_URL`], read by [`console_url`]): the one origin a cookie session's
    /// state-changing request is admitted from, and the sign-in routes' host.
    pub console_url: String,
    /// The program-internal socket's path ([`LISTEN_PROGRAMS`]); `None`: no program-internal listener.
    pub programs_socket: Option<PathBuf>,
    /// The compute-internal listener's address ([`LISTEN_COMPUTE_INTERNAL`]); `None`: no compute-internal listener.
    pub compute_internal: Option<SocketAddr>,
    /// The program TLS listener ([`LISTEN_PROGRAMS_TLS`]); `None`: no such listener.
    pub programs_tls: Option<ProgramsTlsConfig>,
    /// The install authority's directory ([`AUTHORITY_DIR`]); `None`: no authority.
    pub authority_dir: Option<PathBuf>,
    /// The compute loop's settings ([`crate::compute_loop::Computes`]); `None`: no compute loop.
    pub computes: Option<Computes>,
    /// The managed storage root ([`crate::managed::STORAGE_ROOT`]); `None`: the Iceberg commit path refuses every
    /// commit, and the start logs a warning.
    pub storage_root: Option<StorageRoot>,
    /// The sample bundle's folder ([`SAMPLES_DIR`]); `None`: no bundle.
    pub samples_dir: Option<PathBuf>,
    /// `[admission]` of the settings file ([`crate::settings_file::SETTINGS_FILE`]).
    pub admission: Admission,
    /// The address policy of the OIDC client's requests ([`Egress::from_vars`]: the cell's ranges, the named
    /// private hosts); empty: globally routable addresses only.
    pub egress: Egress,
    /// Where the OIDC client reads a provider's client secret ([`EnvOrFile::from_vars`]).
    pub oidc_secrets: EnvOrFile,
}

impl fmt::Debug for ServeConfig {
    // The connection options carry passwords: only the addresses are shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeConfig")
            .field("public", &self.public)
            .field("ops", &self.ops)
            .field("object_store", &self.object_store)
            .field("console_dir", &self.console_dir)
            .field("forwarded", &self.forwarded)
            .field("console_url", &self.console_url)
            .field("programs_socket", &self.programs_socket)
            .field("compute_internal", &self.compute_internal)
            .field("programs_tls", &self.programs_tls)
            .field("authority_dir", &self.authority_dir)
            .field("computes", &self.computes)
            .field("storage_root", &self.storage_root)
            .field("samples_dir", &self.samples_dir)
            .field("admission", &self.admission)
            .finish_non_exhaustive()
    }
}

impl ServeConfig {
    /// Reads the configuration through `var` (the process environment in `main`): each database URL from the
    /// file its `*_URL_FILE` variable names (a mounted secret), each address from its variable, and the object
    /// store's settings ([`ObjectStoreConfig::from_vars`]) and the console's origin ([`CONSOLE_URL`]).
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing, unreadable or malformed.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let required =
            |name: &str| var(name).ok_or_else(|| ServeError::Config(format!("{name} is not set")));
        let url = |name: &str| database_url(&var, name);
        let addr = |name: &str| -> Result<SocketAddr, ServeError> {
            let text = required(name)?;
            text.parse().map_err(|e| {
                ServeError::Config(format!(
                    "{LISTEN_NOT_IP}: {name}: `{text}` is not an IP address and port: {e}"
                ))
            })
        };
        let authority_dir = var(AUTHORITY_DIR)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        let computes = Computes::from_vars(&var)?;
        if let Some(computes) = &computes
            && authority_dir.is_none()
        {
            return Err(ServeError::Config(format!(
                "{} is set but {AUTHORITY_DIR} is not: members are given the install authority's trust",
                computes.selector()
            )));
        }
        let published = published_on_loopback(&var)?;
        let public = check_plain_listener(LISTEN_PUBLIC, addr(LISTEN_PUBLIC)?, published)?;
        let ops = check_plain_listener(LISTEN_OPS, addr(LISTEN_OPS)?, published)?;
        let compute_internal = match var(LISTEN_COMPUTE_INTERNAL).filter(|a| !a.is_empty()) {
            Some(_) => Some(check_compute_internal(addr(LISTEN_COMPUTE_INTERNAL)?)?),
            None => None,
        };
        let mut others = vec![(LISTEN_PUBLIC, public), (LISTEN_OPS, ops)];
        others.extend(compute_internal.map(|a| (LISTEN_COMPUTE_INTERNAL, a)));
        let programs_tls = ProgramsTlsConfig::from_vars(&var, &others, authority_dir.is_some())?;
        Ok(Self {
            app: url(APP_URL_FILE)?,
            cross_org: url(XORG_URL_FILE)?,
            position: url(POSITION_URL_FILE)?,
            housekeeping: url(HOUSEKEEPING_URL_FILE)?,
            public,
            ops,
            object_store: ObjectStoreConfig::from_vars(&var)?,
            // An empty value is unset, as a shell's `KRISHIV_CONSOLE_DIR=` means.
            console_dir: var(CONSOLE_DIR)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            forwarded: forwarded(&var)?,
            console_url: console_url(&var).map_err(|e| ServeError::Config(e.to_string()))?,
            programs_socket: var(LISTEN_PROGRAMS)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            compute_internal,
            programs_tls,
            authority_dir,
            computes,
            storage_root: var(STORAGE_ROOT)
                .filter(|root| !root.is_empty())
                .map(|root| StorageRoot::parse(&root))
                .transpose()
                .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?,
            samples_dir: var(SAMPLES_DIR)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            admission: Settings::from_vars(&var)?.admission,
            egress: Egress::from_vars(&var).map_err(|e| ServeError::Config(e.to_string()))?,
            oidc_secrets: EnvOrFile::from_vars(&var),
        })
    }
}

/// Refuses a compute-internal address that is not loopback (`127.0.0.0/8`, `::1`). The listener speaks plain HTTP:
/// TA4.20's server certificate (the install authority's server-certificate key, which members trust through their
/// trust material) is not built yet, and a member token or `x-krishiv-act-as-user` must never cross a network in
/// clear text. A wildcard address is refused too: it listens on every interface. An IPv4-mapped address
/// (`::ffff:127.0.0.1`) is refused by name ([`listen_loopback`]).
///
/// # Errors
/// [`ServeError::Config`] naming [`LISTEN_COMPUTE_INTERNAL`], or [`LISTEN_MAPPED_ADDRESS`] for a mapped address.
pub fn check_compute_internal(addr: SocketAddr) -> Result<SocketAddr, ServeError> {
    if listen_loopback(LISTEN_COMPUTE_INTERNAL, addr)? {
        Ok(addr)
    } else {
        Err(ServeError::Config(format!(
            "{LISTEN_COMPUTE_INTERNAL}: `{addr}` is not a loopback address; the compute-internal listener is plain \
             HTTP until it serves TLS with the install's server certificate"
        )))
    }
}

/// The connection options in the file the variable `name` names (a mounted secret).
///
/// # Errors
/// [`ServeError::Config`] naming the variable when it is missing, its file unreadable or not a postgres URL; never
/// the URL itself.
pub fn database_url(
    var: impl Fn(&str) -> Option<String>,
    name: &str,
) -> Result<PgConnectOptions, ServeError> {
    let path = var(name).ok_or_else(|| ServeError::Config(format!("{name} is not set")))?;
    let text = std::fs::read_to_string(Path::new(&path))
        .map_err(|e| ServeError::Config(format!("{name}: cannot read {path}: {e}")))?;
    // The parse error may quote the URL, password included: only the variable is named.
    PgConnectOptions::from_str(text.trim())
        .map_err(|_| ServeError::Config(format!("{name}: {path} does not hold a postgres URL")))
}

/// The public listener's forwarded-address rule from [`PUBLIC_TRUSTED_PROXIES`], [`PUBLIC_FORWARDED_HEADER`] and
/// [`PUBLIC_TRUSTED_NETWORKS`].
fn forwarded(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Forwarded>, ServeError> {
    let trusted = match var(PUBLIC_TRUSTED_PROXIES) {
        None => 0,
        Some(text) => text.trim().parse::<usize>().map_err(|e| {
            ServeError::Config(format!(
                "{PUBLIC_TRUSTED_PROXIES}: `{text}` is not a count of proxies: {e}"
            ))
        })?,
    };
    let header = var(PUBLIC_FORWARDED_HEADER);
    let networks = var(PUBLIC_TRUSTED_NETWORKS);
    let Some(trusted) = NonZeroUsize::new(trusted) else {
        // A header or networks without proxies would be ignored: say so rather than serve the proxy's address for
        // every caller.
        return match (header, networks) {
            (Some(_), _) => Err(ServeError::Config(format!(
                "{PUBLIC_FORWARDED_HEADER} is set but {PUBLIC_TRUSTED_PROXIES} is not above 0"
            ))),
            (None, Some(_)) => Err(ServeError::Config(format!(
                "{PUBLIC_TRUSTED_NETWORKS} is set but {PUBLIC_TRUSTED_PROXIES} is not above 0"
            ))),
            (None, None) => Ok(None),
        };
    };
    let networks = networks
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|n| !n.trim().is_empty())
        .map(|n| {
            n.parse::<ProxyNetwork>()
                .map_err(|e| ServeError::Config(format!("{PUBLIC_TRUSTED_NETWORKS}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if networks.is_empty() {
        // Without them every request would be refused, or (the old rule) a direct caller chooses its address.
        return Err(ServeError::Config(format!(
            "{PUBLIC_TRUSTED_PROXIES} is above 0 but {PUBLIC_TRUSTED_NETWORKS} names no network"
        )));
    }
    let text = header.unwrap_or_else(|| Forwarded::DEFAULT_HEADER.to_owned());
    let name = HeaderName::try_from(text.trim().to_ascii_lowercase()).map_err(|e| {
        ServeError::Config(format!(
            "{PUBLIC_FORWARDED_HEADER}: `{text}` is not a header name: {e}"
        ))
    })?;
    Ok(Some(Forwarded::new(name, trusted, networks)))
}

/// `/readyz`'s answer: the serving flag (set once the process serves, cleared when shutdown begins), and-ed with
/// a read of the compatibility row on each probe.
#[derive(Debug)]
struct Ready {
    serving: AtomicBool,
    store: Store,
    /// The answers the public and ops listeners' frames counted.
    metrics: Arc<Metrics>,
}

impl OpsProbe for Ready {
    fn ready(&self) -> ProbeFuture<'_, bool> {
        let serving = self.serving.load(Ordering::Acquire);
        Box::pin(async move {
            if !serving {
                return false;
            }
            match tokio::time::timeout(PROBE_TIMEOUT, read_compat(&self.store)).await {
                Ok(Ok(Some(compat))) => compat.admits(RELEASE),
                Ok(Ok(None)) => {
                    log("readyz_failed", "the compatibility row is missing");
                    false
                }
                Ok(Err(e)) => {
                    log_error("readyz_failed", None, &e);
                    false
                }
                Err(_) => {
                    log("readyz_failed", "the compatibility row read timed out");
                    false
                }
            }
        })
    }

    fn metrics(&self) -> ProbeFuture<'_, String> {
        Box::pin(async move {
            let queue = match tokio::time::timeout(PROBE_TIMEOUT, read_starts(&self.store)).await {
                Ok(Ok(queue)) => Some(queue),
                Ok(Err(e)) => {
                    log_error("metrics_read_failed", None, &e);
                    None
                }
                Err(_) => {
                    log("metrics_read_failed", "the queue of starts read timed out");
                    None
                }
            };
            self.metrics.render_with(queue)
        })
    }
}

/// The public listener's entries: the frame's and every mounted module's. [`start`] leaves out the volumes' files
/// when the install has no store for them ([`crate::volume_files`]).
#[must_use]
pub fn public_entries() -> Vec<&'static RouteEntry> {
    public_entries_with(&Extensions::open())
}

/// [`public_entries`] over `ext`: the workspace lifecycle is `ext`'s.
#[must_use]
pub fn public_entries_with(ext: &Extensions) -> Vec<&'static RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(krishiv_platform_identity::routes::entries());
    entries.extend(krishiv_platform_identity::own::entries());
    entries.extend(krishiv_platform_identity::oidc_provider_routes::entries());
    entries.extend(krishiv_platform_identity::org_setting_routes::entries());
    entries.extend(krishiv_platform_identity::service_principal_routes::entries());
    entries.extend(krishiv_platform_identity::agent_routes::entries());
    entries.extend(krishiv_platform_identity::team_routes::entries());
    entries.extend(krishiv_platform_identity::workspace_member_routes::entries());
    entries.extend(krishiv_platform_identity::people_routes::entries());
    entries.extend(krishiv_platform_identity::passkey_routes::entries());
    entries.extend(krishiv_platform_identity::compute_token::entries());
    entries.extend(krishiv_platform_identity::statement_token::entries());
    entries.extend(krishiv_platform_access::entries());
    entries.extend(ext.tenancy.entries());
    entries.extend(krishiv_platform_computes::statement_api::entries());
    entries.extend(krishiv_platform_catalog::samples::route::entries());
    entries.extend(krishiv_platform_catalog::volumes::route::entries());
    entries.extend(krishiv_platform_catalog::api::entries());
    entries.extend(krishiv_platform_catalog::context::routes::entries());
    entries.extend(krishiv_platform_computes::compute_api::entries());
    entries.extend(query_entries());
    entries.extend(krishiv_platform_cost::entries());
    entries.extend(krishiv_platform_dashboards::routes::entries());
    entries.extend(krishiv_platform_dashboards::alert_api::entries());
    entries.extend(alert_rule_entries());
    entries.extend(audit_entries());
    entries.extend(krishiv_platform_notebooks::routes::entries());
    entries.extend(webhook_routes::entries());
    entries.extend(flag_routes::entries());
    // Self-hosted only: the open edition's binary is the one that mounts it.
    entries.extend(system_health_entries());
    entries.extend(krishiv_platform_jobs::entries());
    entries.extend(project_entries());
    entries
}

/// The compatibility row, read on the cross-organization pool (the row is granted to it), each statement bounded
/// on the server by [`PROBE_STATEMENT_TIMEOUT`].
async fn read_compat(store: &Store) -> Result<Option<SchemaCompat>, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::raw_sql(PROBE_STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await?;
    let compat = migrate::schema_compat(&mut tx).await?;
    tx.rollback().await?;
    Ok(compat)
}

/// The install's queue of starts, read as [`read_compat`] reads its row.
async fn read_starts(store: &Store) -> Result<StartQueue, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::raw_sql(PROBE_STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await?;
    let queue = start_queue::counts(&mut tx, Timestamp::now()).await?;
    tx.rollback().await?;
    Ok(queue)
}

/// The catalog's check that the stored name keys were made by this build's fold (`catalog.md` section 3.2), read as
/// [`read_compat`] reads. The store's own failure stays a [`StoreError`], so the outer result is the read's.
async fn read_fold_version(store: &Store) -> Result<Result<(), FoldVersionError>, StoreError> {
    let mut tx = store.cross_organization().await?;
    sqlx::raw_sql(PROBE_STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await?;
    let checked = match check_fold_version(&mut tx).await {
        Err(FoldVersionError::Store(e)) => return Err(e.into()),
        checked => checked,
    };
    tx.rollback().await?;
    Ok(checked)
}

/// Runs one database step of [`start`] under [`START_STEP_TIMEOUT`].
pub(crate) async fn step<T>(
    name: &'static str,
    work: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, ServeError> {
    tokio::time::timeout(START_STEP_TIMEOUT, work)
        .await
        .map_err(|_| ServeError::Timeout(name))?
        .map_err(ServeError::Store)
}

/// A process past its checks, with both addresses bound.
pub struct Started {
    ingest: IngestService,
    pub(crate) store: Store,
    ops: TcpListener,
    public: TcpListener,
    programs: Option<(UnixListener, Router, PathBuf)>,
    /// The listener, its router and the key set its verifier reads (loaded while the listener serves).
    compute_internal: Option<(TcpListener, Router)>,
    /// The platform's keys, which the compute-internal verifier and the MCP token check read: loaded while the
    /// process serves.
    keys: PlatformKeys,
    /// The program TLS listener, its router (the socket's routes, callers proven by certificate) and its state.
    programs_tls: Option<(TcpListener, Router, Arc<ProgramsTls>)>,
    ops_router: Router,
    pub(crate) public_router: Router,
    ready: Arc<Ready>,
    extra_work: Vec<Arc<dyn Work>>,
    /// The worker that copies and clears the volumes' files; `None` without a store for them.
    copies: Option<VolumeCopies>,
    authority: Option<Arc<InstallAuthority>>,
    engine: Arc<dyn StatementEngine>,
    /// The compute loop's settings; `run` starts it only with an authority (checked by [`ServeConfig::from_vars`]).
    computes: Option<Computes>,
    /// The managed storage root's folder, for the members' catalogs ([`compute_loop::catalog_wiring`]).
    storage_folder: Option<PathBuf>,
    /// Where the compute loop puts the signer for the public listener's compute token route, the MCP clients' token
    /// route and the notebook tickets.
    signer: TokenSignerSlot,
    /// The compute loop's part of `[admission]`.
    admission: Admission,
    /// The job scheduler's loops; `None` without the compute loop's settings and an authority.
    job_loops: Option<JobLoops>,
}

impl fmt::Debug for Started {
    // Only the bound addresses are shown: nothing else in it says more, and a field added later with connection
    // options would print their password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Started")
            .field("ops", &self.ops.local_addr().ok())
            .field("public", &self.public.local_addr().ok())
            .field(
                "programs",
                &self
                    .programs
                    .as_ref()
                    .and_then(|(l, _, _)| l.local_addr().ok()),
            )
            .field(
                "compute_internal",
                &self
                    .compute_internal
                    .as_ref()
                    .and_then(|(l, _)| l.local_addr().ok()),
            )
            .field(
                "programs_tls",
                &self
                    .programs_tls
                    .as_ref()
                    .and_then(|(l, _, _)| l.local_addr().ok()),
            )
            .finish_non_exhaustive()
    }
}

/// The OIDC client the sign-in routes reach a provider with (TA1.10 through TA1.20's outbound client): `https`
/// only, under `config`'s egress policy, client secrets from its secret source.
///
/// # Errors
/// [`ServeError::Config`] when the client's TLS configuration cannot be built, or when the secrets directory
/// ([`krishiv_platform_identity::secret_ref::SECRETS_DIR`]) is set and is not a directory (found at start, not at
/// the first sign-in).
pub fn oidc_client(
    config: &ServeConfig,
    clock: Arc<dyn Clock>,
) -> Result<OutboundOidcClient, ServeError> {
    if let Some(dir) = config.oidc_secrets.files_dir()
        && !dir.is_dir()
    {
        return Err(ServeError::Config(format!(
            "{}: `{}` is not a directory",
            krishiv_platform_identity::secret_ref::SECRETS_DIR,
            dir.display()
        )));
    }
    OutboundOidcClient::for_install(config.egress.clone(), config.oidc_secrets.clone(), clock)
        .map_err(|e| ServeError::Config(format!("the OIDC client: {e}")))
}

/// Builds the OIDC client, checks the store, ensures the records partitions, builds both routers and binds both
/// addresses, in that order (see the module documentation). It binds the addresses as given: the listener rule is checked in
/// [`ServeConfig::from_vars`], not here.
///
/// # Errors
/// [`ServeError`] from the first step that fails; nothing is bound then unless the bind itself failed.
pub async fn start(config: &ServeConfig) -> Result<Started, ServeError> {
    // Boxed: the startup future is large enough to overflow a 2 MiB thread stack in a debug build.
    Box::pin(start_with(config, &Extensions::open())).await
}

/// [`start`] over `ext`, the extensions this binary links.
///
/// # Errors
/// As [`start`].
pub async fn start_with(config: &ServeConfig, ext: &Extensions) -> Result<Started, ServeError> {
    // Before anything else, as `from_vars` does: a config built by hand is checked too.
    if let Some(addr) = config.compute_internal {
        check_compute_internal(addr)?;
    }
    // Before the store is written to: a wrong secrets directory stops the start with nothing changed.
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let oidc = Arc::new(oidc_client(config, Arc::clone(&clock))?);
    let store = Store::connect_lazy(&StoreConfig {
        app: config.app.clone(),
        cross_org: config.cross_org.clone(),
        position: config.position.clone(),
        housekeeping: config.housekeeping.clone(),
        app_max_connections: APP_CONNECTIONS,
        cross_org_max_connections: XORG_CONNECTIONS,
        acquire_timeout: ACQUIRE_TIMEOUT,
    });
    step("the store's role check", store.verify()).await?;
    let compat = step("the compatibility row read", read_compat(&store)).await?;
    if !compat.is_some_and(|c| c.admits(RELEASE)) {
        return Err(ServeError::Schema {
            release: RELEASE,
            schema: compat,
        });
    }
    step("the fold version read", read_fold_version(&store)).await??;
    let made = step("the records partition ensure", partitions::ensure(&store)).await?;
    log("records_partitions", &format!("made {made}"));
    // One registry: the public, ops and program-internal frames and the install authority count into it, `/metrics` renders it.
    let metrics = Arc::new(Metrics::new());
    let authority = config.authority_dir.as_ref().map(|dir| {
        Arc::new(
            InstallAuthority::new(store.clone(), dir.clone(), Arc::clone(&metrics)).with_root_file(
                config
                    .programs_tls
                    .as_ref()
                    .and_then(|tls| tls.root_file.clone()),
            ),
        )
    });
    if let Some(authority) = &authority {
        // Tried once here: an error stops the start when an install exists; before `init` it is `None`.
        match authority.program_certificate().await {
            Ok(_) => {}
            // Only a running `serve` renews, so this one starts and renews the certificates (ended, or signed by a
            // clock that was ahead) as it begins to serve; the compute loop reads the authority after that.
            Err(ServeError::Authority(e)) if e.is_renewable_issuer() => {
                log("install_authority", &format!("{e}; it is renewed now"));
                authority.ask_renewal();
            }
            Err(e) => return Err(e),
        }
    }
    // The statement routes' and the housekeeping's engine: the program certificate once it exists, else no call.
    let engine: Arc<dyn StatementEngine> = Arc::new(ProgramEngine::new(authority.clone()));
    // Without an install authority this process runs no members, so there are no sessions to end.
    let agent_sweep = authority.as_ref().map(|authority| {
        let sessions = MemberSessions::new(Arc::clone(authority), Arc::clone(&metrics));
        Arc::new(SuspendedSessions::new(Arc::new(sessions))) as Arc<dyn Work>
    });

    let ready = Arc::new(Ready {
        serving: AtomicBool::new(false),
        store: store.clone(),
        metrics: Arc::clone(&metrics),
    });
    let ops_table = RouteTable::new(ops_entries()).map_err(ServeError::Table)?;
    let ops_router = ops_router(
        ops_table,
        Arc::clone(&ready) as Arc<dyn OpsProbe>,
        FrameConfig {
            metrics: Arc::clone(&metrics),
            ..FrameConfig::default()
        },
    )?;
    let volumes = VolumeStore::from_config(config)?;
    let mut entries = public_entries_with(ext);
    if volumes.is_none() {
        volume_files::leave_out(&mut entries);
    }
    let public_table = RouteTable::new(entries).map_err(ServeError::Table)?;
    // No operation kind is registered: the only operation the public table makes today is `workspace.create`,
    // which the housekeeping loop's runner ends (see `Started::run`).
    let operations = Operations::new(store.clone()).listen().await;
    // With no backend configured a compute is still made for `local`, and stays stopped.
    let backend = config
        .computes
        .as_ref()
        .map_or(local::KIND, Computes::backend);
    let rules = computes_mount::install_rules(backend, config.admission)
        .map_err(|e| ServeError::Config(format!("the computes' idle maximum: {e}")))?;
    // Auto's loop (RT2-a1): a step a minute per compute in mode `auto`, under the install's idle maximum, with the pass
    // policy's start timeout as the cold-start allowance.
    let auto_work = krishiv_platform_computes::auto_loop::auto_work(
        &store,
        rules.idle,
        krishiv_platform_computes::reconcile::Policy::default().start_timeout,
        Some(Arc::clone(&metrics)),
    );
    let mut computes = ComputeApi::new(
        store.clone(),
        Arc::new(RoleComputes::new(store.clone())),
        rules,
    );
    let signer = TokenSignerSlot::default();
    computes.metrics = Arc::clone(&metrics);
    // Setup's redeem also makes the compute `default` (I12).
    let auth = AuthApi::new(
        store.clone(),
        sign_in_host(&config.console_url),
        env!("CARGO_PKG_VERSION"),
    )
    .with_clock(Arc::clone(&clock))
    .with_setup_compute(Arc::new(SetupComputes::new(computes.clone())))
    .with_mcp_signer(signer.clone())
    .with_compute_tokens(
        Arc::new(DecisionStatements::new(store.clone(), Arc::clone(&clock))),
        signer.clone(),
    )
    .with_statement_tokens(
        Arc::new(DecisionStatements::new(store.clone(), Arc::clone(&clock))),
        signer.clone(),
    )
    .with_workspace_admin(Arc::new(
        krishiv_platform_access::workspace_admin::LockedManage,
    ))
    .with_origin(config.console_url.as_str())
    // Each module's owned kinds: `/org/people/{p}/owned` and `:deactivate`'s reassign.
    .with_owned_kinds(
        krishiv_platform_catalog::OWNED_KINDS
            .iter()
            .chain(krishiv_platform_computes::OWNED_KINDS)
            .chain(krishiv_platform_jobs::OWNED_KINDS)
            .copied(),
    );
    // The passkey relying party is the console's host (WebAuthn's RP id, no port) at the console's origin. A console
    // address WebAuthn refuses (an IP address) leaves the passkey routes answering `503`; the rest still serves.
    let auth = match Party::new(&rp_id(&config.console_url), &config.console_url, "Krishiv") {
        Ok(party) => auth.with_passkeys(party),
        Err(e) => {
            log("passkeys", &format!("off: {e}"));
            auth
        }
    };
    // The token exchange (ID2-1) fetches an issuer's keys through the same egress policy, `https` only.
    let exchange_keys =
        OutboundExchangeKeys::for_install(config.egress.clone(), Arc::clone(&clock))
            .map_err(|e| ServeError::Config(format!("the token exchange's key client: {e}")))?;
    let auth = auth
        .with_oidc(oidc)
        .with_exchange_keys(Arc::new(exchange_keys));
    let frame = FrameConfig {
        allowed_origins: vec![HeaderValue::from_str(&config.console_url).map_err(|e| {
            ServeError::Config(format!("{CONSOLE_URL} `{}`: {e}", config.console_url))
        })?],
        metrics: Arc::clone(&metrics),
        ..FrameConfig::default()
    };
    // One check for the gate and for `/me/capabilities`, so the console's menu cannot differ from the routes.
    let access: Arc<dyn AccessCheck> = Arc::new(PublicCheck::new(&store));
    let router = ApiRouter::new(public_table, Listener::Public)
        .authenticate(axum::middleware::from_fn_with_state(
            auth.clone(),
            authenticate,
        ))
        .access(Arc::clone(&access))
        .denials(
            Denials::new(store.clone(), Arc::clone(&clock)).settings(
                krishiv_platform_tenancy::settings::KEYS
                    .iter()
                    .map(|(key, ..)| *key)
                    .chain(krishiv_platform_identity::org_setting_routes::KEYS),
            ),
        )
        .idempotency(Idempotency::new(store.clone(), Arc::clone(&clock)))
        .mount_version()?
        .mount_audit_actions()?;
    // Plain functions: what they move stays off this future's stack frame, which every start pays for.
    let router = identity_routes(router)?;
    let router = access_routes(router, &store, access)?;
    let router = ext.tenancy.mount(router, &store)?;
    let router = krishiv_platform_computes::statement_api::mount(router)?;
    // The compute routes (CM-T11) over the role decision and the install's rules (see `computes_mount`).
    let router = krishiv_platform_computes::compute_api::mount(router)?;
    // The query history (J6-D, AU-T3): a caller's own queries, and every query of a workspace for its admin.
    let queries = Queries::new(
        store.clone(),
        Arc::new(mounts::AdminManaged::new(store.clone())),
    );
    let webhooks = webhook_routes::Webhooks::new(
        store.clone(),
        Rules {
            egress: config.egress.clone(),
            allow_http: false,
        },
        Arc::new(SystemResolver),
        Arc::new(webhook_routes::NoSecrets),
    );
    let public_state = PublicState::new(
        store.clone(),
        auth,
        computes.clone(),
        Arc::clone(&engine),
        webhooks,
    );
    // A dashboard's run and an alert's evaluation start their statements as the statement routes do.
    let statements = Arc::new(public_state.statements());
    let router = workspace_routes(router, &store, &queries, &signer, statements)?;
    // The jobs, their runs and their coming fires. `run` starts the loops that run them ([`job_loops`]).
    let job_loops = match (&config.computes, &authority) {
        (Some(_), Some(authority)) => Some(JobLoops {
            store: store.clone(),
            authority: Arc::clone(authority),
            computes: computes.clone(),
            clock: Arc::clone(&clock),
            metrics: Arc::clone(&metrics),
        }),
        _ => {
            log("job_loops", "not started: a run stays queued");
            None
        }
    };
    let jobs = Jobs::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(&metrics),
    );
    let router = krishiv_platform_jobs::mount(router, &jobs)?;
    // Project deployments. No module brings a kind of object yet, so a plan that declares a resource is refused.
    let projects = Projects::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Limits::default(),
    );
    let router = mount_projects(router, &projects)?;
    // The Iceberg routes inside the frame under their own root (see `mounts`): their errors keep the protocol's
    // body, the root takes a bearer credential only, and a commit's own time limits fit in its deadline.
    let mut kept_root = None;
    let (commits, bundle): (Arc<dyn Commits>, Arc<dyn SampleData>) =
        match (&config.storage_root, &config.samples_dir) {
            (Some(root), samples_dir) => {
                root.prepare()
                    .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?;
                log("storage", &format!("managed root {root:?}"));
                // The system health's storage part checks later that the root is still this folder.
                kept_root = Some(
                    KeptRoot::at_start(root.folder())
                        .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?,
                );
                let commits = ManagedCommits::new(root);
                let bundle: Arc<dyn SampleData> = match samples_dir {
                    Some(dir) => {
                        let bundle = DirBundle::open(dir, Arc::new(commits.writes()))
                            .map_err(|e| ServeError::Config(format!("{SAMPLES_DIR}: {e}")))?;
                        log("samples", &format!("bundle {}", dir.display()));
                        Arc::new(bundle)
                    }
                    None => {
                        log("samples", &format!("no bundle ({SAMPLES_DIR} unset)"));
                        Arc::new(mounts::NoBundle)
                    }
                };
                (Arc::new(commits), bundle)
            }
            (None, Some(_)) => {
                return Err(ServeError::Config(format!(
                    "{SAMPLES_DIR} is set without {STORAGE_ROOT}: the samples need managed storage"
                )));
            }
            (None, None) => {
                log(
                    "storage",
                    &format!("no managed root ({STORAGE_ROOT} unset): Iceberg commits are refused"),
                );
                (Arc::new(mounts::NoCommits), Arc::new(mounts::NoBundle))
            }
        };
    let browse = crate::trash::browse_routes(store.clone(), Arc::clone(&commits));
    let iceberg_state = mounts::iceberg_state(store.clone(), commits);
    let branch_work: Vec<Arc<dyn Work>> = vec![
        Arc::new(BranchCleanup::new(iceberg_state.clone())),
        Arc::new(BranchBases::new(iceberg_state.clone())),
        Arc::new(StrayRefs::new(iceberg_state.clone(), |found| {
            log("branch_ref_check", &found.to_string())
        })),
    ];
    // An install a stopped `platformd` left `installing` ends `failed` before the route is served (one process in
    // phase 1, so no run of another process is cut short).
    // Bounded like the other start steps: a transaction holding a stopped install's row lock cannot keep both
    // listeners unbound. Each install it ended is committed, so the next start selects only the rest.
    let swept = tokio::time::timeout(START_STEP_TIMEOUT, sweep(&store, 0))
        .await
        .map_err(|_| ServeError::Timeout("the samples sweep"))??;
    if !swept.installs.is_empty() {
        log(
            "samples",
            &format!("ended {} stopped install(s) failed", swept.installs.len()),
        );
    }
    let samples = Samples::new(iceberg_state.clone(), bundle);
    let router = mount_samples(router, &samples)?;
    // The install's health (OP-1 piece 4), for the organization's admins; mounted here only (self-hosted).
    let disk_folders = kept_root
        .as_ref()
        .map(|r: &KeptRoot| (r.folder().to_owned(), STORAGE_ROOT))
        .into_iter()
        .chain(config.authority_dir.clone().map(|d| (d, AUTHORITY_DIR)));
    let system_health = SystemHealth::new(env!("CARGO_PKG_VERSION"), &RELEASE.to_string())
        .part(Arc::new(DatabasePart::new(store.clone(), RELEASE)))
        .part(Arc::new(StoragePart::new(kept_root.clone())))
        .part(Arc::new(SigningKeyPart::new(authority.clone())))
        .part(Arc::new(CollectorPart))
        .part(Arc::new(DiskPart::new(disk_folders)));
    let router = mount_system_health(router, &system_health)?;
    let router = mount_trash(router, &crate::trash::trash_routes(store.clone()))?;
    let router = mount_browse(router, &browse)?;
    let (router, copies) = match volumes {
        Some(volumes) => {
            log("volumes", &format!("files on {volumes}"));
            let (router, copies) = volumes.mount(router, &store).await?;
            (router, Some(copies))
        }
        None => {
            log(
                "volumes",
                &format!(
                    "no files routes ({} and {STORAGE_ROOT} unset)",
                    crate::object_store::URL
                ),
            );
            (router, None)
        }
    };
    let router = mount_branches(router, &crate::trash::branch_routes(store.clone()))?;
    // What the workspace wrote about its tables: the routes, and the MCP tools that read the same items.
    let context = ContextItems::new(
        iceberg_state.clone(),
        Arc::new(RoleCheck::new(store.clone())),
    );
    let router = mount_context(router, &context)?;
    let mcp_reads = Arc::new(StoreReads::new(
        computes,
        queries,
        context,
        Arc::new(RoleCheck::new(store.clone())),
    ));
    let iceberg = Protocol::new(
        ICEBERG_ROOT,
        mounts::iceberg(iceberg_state.clone()),
        frame_error,
    )
    .deadline(ICEBERG_DEADLINE)
    .body_limit(ICEBERG_BODY_LIMIT);
    // The webhook routes (`api.md` section 8a). No secrets store yet, so a create answers `503`.
    let router = webhook_routes::mount(router)?;
    let router = flag_routes::mount(router)?;
    let public_router = mount_operations(router, &operations)?
        .protocol(iceberg)?
        .finish(public_state, frame.clone())?;
    let keys = PlatformKeys::new();
    let install_id = install_id(&store).await?;
    let own_uid = rustix::process::geteuid().as_raw();
    let peers = PeerPrograms::new(
        install_id,
        [(own_uid, (Program::Platformd, MCP_ROLE.to_owned()))].into(),
    );
    let tls_reads: Arc<dyn McpReads> = mcp_reads.clone();
    let tls_metrics = Arc::clone(&metrics);
    let program_routes = programs_router(
        &store,
        Arc::clone(&engine),
        mcp_reads,
        metrics,
        Arc::new(peers),
    )?;
    let public_router = match mcp_mount::router(
        &config.console_url,
        keys.clone(),
        store.clone(),
        clock,
        program_routes.clone(),
        frame,
    ) {
        Some(mcp) => public_router.merge(mcp),
        None => public_router,
    };
    let console = match &config.console_dir {
        Some(dir) => Console::dir(dir)?,
        None => Console::compiled(CONSOLE_FILES)?,
    };
    // The page sends a file's parts to the store itself, at the address their URLs are signed for.
    let store_origin = config
        .object_store
        .as_ref()
        .and_then(|store| store.public_address(&config.console_url))
        .and_then(browser_origin);
    let console = console.connect_to(store_origin.as_slice())?;
    log("console", &format!("{console:?}"));
    let public_router = console.serve(public_router);
    // Outermost, so the console's answers see the same caller address as the API's.
    let public_router = match config.forwarded.clone() {
        Some(rule) => rule.apply(public_router),
        None => public_router,
    };

    let programs_tls_router = match (&config.programs_tls, &authority) {
        (Some(_), Some(authority)) => Some(programs_router(
            &store,
            Arc::clone(&engine),
            tls_reads,
            tls_metrics,
            Arc::new(CertPrograms::new(authority.install_id())),
        )?),
        (Some(_), None) => {
            return Err(ServeError::Config(format!(
                "{LISTEN_PROGRAMS_TLS} is set but {AUTHORITY_DIR} is not"
            )));
        }
        (None, _) => None,
    };

    // One records ingest for the members that post over HTTP and the collectors this process runs.
    let ingest = IngestService::new(store.clone(), Arc::default());
    let compute_internal_router = match config.compute_internal {
        Some(_) => Some(compute_internal::router_over(
            iceberg_state,
            &ingest,
            keys.clone(),
            FrameConfig::default(),
        )?),
        None => None,
    };

    let ops = bind(config.ops).await?;
    let public = bind(config.public).await?;
    let compute_internal = match (config.compute_internal, compute_internal_router) {
        (Some(addr), Some(router)) => {
            let listener = bind(addr).await?;
            let bound = listener.local_addr().unwrap_or(addr);
            log("compute_internal", &bound.to_string());
            Some((listener, router))
        }
        _ => None,
    };
    let programs_tls = match (&config.programs_tls, programs_tls_router) {
        (Some(tls), Some(router)) => {
            let listener = bind(tls.addr).await?;
            log(
                "programs_tls",
                &listener.local_addr().unwrap_or(tls.addr).to_string(),
            );
            Some((listener, router, ProgramsTls::new(tls.names.clone())))
        }
        _ => None,
    };
    let programs = match &config.programs_socket {
        Some(path) => {
            let listener =
                bind_unix(path, PROGRAMS_SOCKET_MODE).map_err(|source| ServeError::BindSocket {
                    path: path.clone(),
                    source,
                })?;
            log("programs_socket", &path.display().to_string());
            Some((listener, program_routes, path.clone()))
        }
        None => None,
    };
    // The agents' sweep, auto's loop and the branches' housekeeping.
    let mut extra_work: Vec<Arc<dyn Work>> = agent_sweep.into_iter().chain(auto_work).collect();
    extra_work.extend(branch_work);
    extra_work.extend(ext.tenancy.work(&store));
    Ok(Started {
        store,
        ops,
        public,
        programs,
        compute_internal,
        keys,
        programs_tls,
        ops_router,
        public_router,
        ready,
        extra_work,
        copies,
        authority,
        engine,
        computes: config.computes.clone(),
        storage_folder: config.storage_root.as_ref().map(|r| r.folder().to_owned()),
        signer,
        ingest,
        admission: config.admission,
        job_loops,
    })
}

/// The sign-in routes' host: the console's origin without its scheme (the console is served by the public
/// listener, so its host and port are the install's).
fn sign_in_host(console_url: &str) -> String {
    console_url
        .strip_prefix("https://")
        .or_else(|| console_url.strip_prefix("http://"))
        .unwrap_or(console_url)
        .to_owned()
}

/// The console's host name without its port, in lower case: the passkey relying party's id. `Url::parse` lowers
/// the origin's host, so an id with capitals would never be "under" it and passkeys would go off.
fn rp_id(console_url: &str) -> String {
    let host = sign_in_host(console_url);
    let host = host.split('/').next().unwrap_or_default();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.to_ascii_lowercase()
}

/// Mounts the identity module's routes.
fn identity_routes(
    router: ApiRouter<mounts::PublicState>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = krishiv_platform_identity::routes::mount(router)?;
    let router = krishiv_platform_identity::own::mount(router)?;
    let router = krishiv_platform_identity::oidc_provider_routes::mount(router)?;
    let router = krishiv_platform_identity::org_setting_routes::mount(router)?;
    let router = krishiv_platform_identity::service_principal_routes::mount(router)?;
    let router = krishiv_platform_identity::agent_routes::mount(router)?;
    let router = krishiv_platform_identity::team_routes::mount(router)?;
    let router = krishiv_platform_identity::workspace_member_routes::mount(router)?;
    let router = krishiv_platform_identity::people_routes::mount(router)?;
    let router = krishiv_platform_identity::passkey_routes::mount(router)?;
    let router = krishiv_platform_identity::compute_token::mount(router)?;
    let router = krishiv_platform_identity::statement_token::mount(router)?;
    Ok(router)
}

/// Mounts a workspace's own pages: home, health, queries, alert rules, audit, usage, budgets, dashboards, alerts and
/// notebooks.
fn workspace_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    queries: &Queries,
    signer: &TokenSignerSlot,
    statements: Arc<StatementApi>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    // The frame's `GET /api/v1/w/{ws}/home` (API1-6), with the compute manager's section.
    let home = Home::new(store.clone()).section(Arc::new(ComputesHome));
    let router = mount_home(router, &home)?;
    // The frame's `GET /api/v1/w/{ws}/health` (OP-1 piece 4): the compute manager's part, then records'.
    let health = Health::new(store.clone())
        .part(Arc::new(ComputesHealth))
        .part(Arc::new(QueriesHealth));
    let router = mount_health(router, &health)?;
    // The query history (J6-D, AU-T3).
    let router = mount_queries(router, queries)?;
    // The workspace's alert rules (OP-1 piece 5); a rule's compute is shown to the callers who manage it.
    let alert_rules = AlertRules::new(
        store.clone(),
        Arc::new(mounts::AdminManaged::new(store.clone())),
    );
    let router = mount_alert_rules(router, &alert_rules)?;
    // The audit search (OP-1 3b): every record for an admin, else the caller's own; the role check answers which.
    let trail = AuditTrail::new(store.clone(), Arc::new(RoleCheck::new(store.clone())));
    let router = mount_audit(router, &trail)?;
    // The workspace's usage (BI-T14): every query for a workspace admin, else the caller's own; the role check
    // answers the admin question.
    let usage = Usage::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
    )
    .rates(size_rates());
    let router = mount_usage(router, &usage)?;
    // The organization's declared cost tag keys and the workspaces' budgets; the role check says who is an admin.
    let budgets = Budgets::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
        Sizes {
            cores: size_cores(),
            rates: size_rates(),
        },
    );
    let router = krishiv_platform_cost::mount(router, &budgets)?;
    // Saved queries and dashboards: a caller's own, and every one of a workspace for its admin, by the role check.
    let dashboards = krishiv_platform_dashboards::routes::Dashboards::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(&statements) as _,
    );
    let router = krishiv_platform_dashboards::routes::mount(router, &dashboards)?;
    // The alerts' routes. Nothing evaluates a saved alert on its schedule yet: only `:evaluate` does.
    let router = krishiv_platform_dashboards::alert_routes::mount_alerts(
        router,
        &dashboards,
        statements as _,
    )?;
    // The notebooks' sessions, presence and tickets; the tickets are signed with the slot's current key, which a
    // rotation replaces.
    let router = mount_notebooks(router, &notebooks_mount::notebooks(store, signer.clone()))?;
    Ok(router)
}

/// The install's id: its organization's. Before `platformd init` there is none, and no token row exists either, so
/// every statement is refused at the token check. Read once: a `serve` started before `init` keeps the nil id until a
/// restart. No check of the program socket's routes reads it (the object of both is `CheckedByHandler`); read it per
/// request once a route there does.
async fn install_id(store: &Store) -> Result<Uuid, ServeError> {
    Ok(step("the install identity read", store.install_identity())
        .await?
        .map_or(Uuid::nil(), |identity| identity.org_id))
}

/// The program-internal router: the MCP statement and read routes over the store, their callers proven by `auth`:
/// on the socket by their peer's user id, of which only this process's own is a program (`Platformd`, role
/// `platform-mcp`); on the TLS listener by their client certificate.
fn programs_router(
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
    auth: Arc<dyn InternalAuth>,
) -> Result<Router, ServeError> {
    let table = RouteTable::new(vec![&VERSION, &STATEMENTS, &READS]).map_err(ServeError::Table)?;
    Ok(ApiRouter::internal(table, Listener::ProgramInternal, auth)?
        .mount(&STATEMENTS, run_statement)?
        .mount(&READS, run_read)?
        .finish(
            mcp_statements::backends(store, engine).with_reads(reads),
            FrameConfig {
                metrics,
                ..FrameConfig::default()
            },
        )?)
}

async fn bind(addr: SocketAddr) -> Result<TcpListener, ServeError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind { addr, source })
}

/// The cores of each size of the operator's list, on all its machines, for the usage split. A size too large for the
/// column is left out, as one that is in no list.
fn size_cores() -> BTreeMap<String, i32> {
    SizeList::open_default()
        .all()
        .iter()
        .filter_map(|s| {
            Some((
                s.name.clone(),
                s.cpu.checked_mul(s.machines)?.try_into().ok()?,
            ))
        })
        .collect()
}

/// The operator's cost of an hour of each size that has one, for the usage answer.
fn size_rates() -> BTreeMap<String, u64> {
    SizeList::open_default()
        .all()
        .iter()
        .filter_map(|s| Some((s.name.clone(), s.cost_per_hour?)))
        .collect()
}

impl Started {
    /// The ops listener's bound address.
    ///
    /// # Errors
    /// The socket's error.
    pub fn ops_addr(&self) -> io::Result<SocketAddr> {
        self.ops.local_addr()
    }

    /// The public listener's bound address.
    ///
    /// # Errors
    /// The socket's error.
    pub fn public_addr(&self) -> io::Result<SocketAddr> {
        self.public.local_addr()
    }

    /// The compute-internal listener's bound address; `None` when it is not served.
    ///
    /// # Errors
    /// The socket's error.
    pub fn compute_internal_addr(&self) -> io::Result<Option<SocketAddr>> {
        self.compute_internal
            .as_ref()
            .map(|(l, _)| l.local_addr())
            .transpose()
    }

    /// The program TLS listener's bound address; `None` when it is not served.
    ///
    /// # Errors
    /// The socket's error.
    pub fn programs_tls_addr(&self) -> io::Result<Option<SocketAddr>> {
        self.programs_tls
            .as_ref()
            .map(|(l, _, _)| l.local_addr())
            .transpose()
    }

    /// Whether the program-internal socket is bound.
    #[must_use]
    pub const fn serves_programs(&self) -> bool {
        self.programs.is_some()
    }

    /// `platformd`'s program certificate for the engine calls ([`AUTHORITY_DIR`]); `None` without the directory or
    /// before `init`. Read at the first call after `init` when the start found no install, then kept.
    ///
    /// # Errors
    /// As [`InstallAuthority::program_certificate`].
    pub async fn program_certificate(&self) -> Result<Option<Arc<ProgramCertificate>>, ServeError> {
        match &self.authority {
            Some(authority) => authority.program_certificate().await,
            None => Ok(None),
        }
    }

    /// Adds a piece of housekeeping work beside the process's own, registered by [`Started::run`].
    #[must_use]
    pub fn with_work(mut self, work: Arc<dyn Work>) -> Self {
        self.extra_work.push(work);
        self
    }

    /// Registers the housekeeping work, then serves both listeners and runs the loop until `shutdown`
    /// completes or a listener ends; `/readyz` is `200` in between. Then the shutdown order of the module
    /// documentation: public drain, then ops, while the loop finishes its pass.
    ///
    /// # Errors
    /// [`ServeError::Store`] when the work cannot be registered (nothing was served then);
    /// [`ServeError::Serve`] when a listener failed or ended before shutdown.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), ServeError> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        // The records work counts into it; the metrics registry (OB-T1) reads it when it lands.
        let counters = Arc::new(RecordsCounters::default());
        let mut loop_ = Housekeeping::new(self.store.clone(), clock, Uuid::new_v4());
        // The diagnoses of failed and cancelled queries (OP-1 piece 6), with the size list the computes run at.
        let diagnoses = Diagnoses::new(
            self.store.clone(),
            memory_of_size(SizeList::open_default()),
            Arc::clone(&counters),
            Arc::new(log_diagnoses_failure),
        );
        for work in store_work()
            .into_iter()
            .chain(records::records_work(&self.store, &counters))
            .chain([Arc::new(diagnoses) as _])
            .chain(krishiv_platform_api::housekeeping::api_work())
            .chain([
                Arc::new(UsageSplit::new(self.store.clone(), size_cores())) as _,
                Arc::new(UsageLate::new(self.store.clone(), counters.clone())) as _,
                Arc::new(UsageExpire::default()) as _,
                Arc::new(BudgetWatch::new(
                    self.store.clone(),
                    Sizes {
                        cores: size_cores(),
                        rates: size_rates(),
                    },
                )) as _,
            ])
            .chain(krishiv_platform_notebooks::housekeeping::notebook_work(
                self.store.clone(),
            ))
            .chain(krishiv_platform_access::expiry::access_work(&self.store))
            // The statements' housekeeping asks the members with the statement routes' engine (HQ1-2b).
            .chain(statements_work(Arc::new(EngineReattach::new(self.engine))))
            .chain([Arc::new(crate::trash::trash_purge(|held| {
                log("trash_purge_held", held)
            })) as _])
            .chain(self.authority.as_ref().map(|a| a.renewal_work()))
            .chain(removal_work(
                &self.store,
                &(Arc::new(|held: &str| log("agent_removal_held", held)) as Held),
            ))
            .chain([Arc::new(BranchExpiry::new(self.store.clone())) as _])
            .chain(self.extra_work)
        {
            loop_.register(work)?;
        }
        loop_.start().await?;
        let mut copies = self.copies;
        if let Some(copies) = &copies {
            copies.start().await?;
        }

        // The stage: 0 serving, 1 the public listener drains, 2 the ops listener and the loop stop too.
        let (stage, staged) = watch::channel(0_u8);
        let at = |mut rx: watch::Receiver<u8>, level: u8| async move {
            // An error means the sender is gone, which also means stop.
            let _ = rx.wait_for(|s| *s >= level).await;
        };
        let mut ops = tokio::spawn(serve_tcp(self.ops, self.ops_router, at(staged.clone(), 2)));
        // The platform's key set is loaded beside the public listener, which always runs, and stops with it (the load
        // never ends on its own).
        let mut public = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let (public, router) = (self.public, self.public_router);
            let load = self
                .keys
                .clone()
                .run(self.store.clone(), |e| log("platform_keys", e));
            async move {
                tokio::select! {
                    served = serve_tcp(public, router, stop) => served,
                    never = load => match never {},
                }
            }
        });
        // No socket: a task that waits for the stop and ends cleanly, so the stages stay one shape.
        let mut programs = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let programs = self.programs;
            async move {
                match programs {
                    Some((listener, router, path)) => {
                        // The socket's file is unlinked inside the shutdown future, which axum polls while this
                        // listener is still open: the file is provably this process's then (`bind_unix` refuses a
                        // socket that answers). Not after the drain: axum drops the listener when the stop fires and
                        // only then waits for the open requests, so during the drain the file is a socket nobody
                        // answers, which a second `platformd` may replace with its own. The open connections drain
                        // on their own, without the file.
                        let stop = async move {
                            stop.await;
                            if let Err(e) = std::fs::remove_file(&path)
                                && e.kind() != io::ErrorKind::NotFound
                            {
                                log("programs_socket_left", &format!("{}: {e}", path.display()));
                            }
                        };
                        serve_unix(listener, router, stop).await
                    }
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        // Taken before the listener's task takes the listener.
        let listener_names = self
            .programs_tls
            .as_ref()
            .map(|(_, _, tls)| tls.names().clone())
            .unwrap_or_default();
        // Drains with the public listener; no listener: a task that waits for the stop, as the socket's.
        let mut programs_tls = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let served = self.programs_tls.zip(self.authority.clone());
            let metrics = Arc::clone(&self.ready.metrics);
            async move {
                match served {
                    Some(((listener, router, tls), authority)) => {
                        tls.serve(listener, router, authority, metrics, stop).await
                    }
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        let compute_internal_addr = self
            .compute_internal
            .as_ref()
            .and_then(|(l, _)| l.local_addr().ok());
        // Drains with the public listener; no listener: a task that waits for the stop, as the socket's.
        let mut compute_internal = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let compute_internal = self.compute_internal;
            async move {
                match compute_internal {
                    Some((listener, router)) => serve_tcp(listener, router, stop).await,
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        // The loop's shutdown is the stage, never the caller's future: a pass has no bound, and the listeners must
        // not wait for it.
        // The volumes' copy worker shares the task, so a panic of either ends the process and none stops unseen.
        let mut housekeeping = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let stop_copies = at(staged.clone(), 1);
            async move {
                let copying = async {
                    if let Some(copies) = &mut copies {
                        copies.run(stop_copies).await;
                    }
                };
                let passes = loop_.run(stop, |pass| match pass {
                    Err(e) => log_error("housekeeping_failed", None, &e),
                    Ok(report) => {
                        for (name, e) in &report.failed {
                            log_error("housekeeping_work_failed", Some(name), e);
                        }
                    }
                });
                tokio::join!(passes, copying);
            }
        });
        // The install authority's renewals, asked for by the housekeeping work, stop with it.
        let mut renewals = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let authority = self.authority.clone();
            async move {
                match authority {
                    Some(authority) => authority.keep(stop).await,
                    None => stop.await,
                }
            }
        });
        // Members of this machine reach the listener at its bound (loopback) address.
        let compute_internal_url = compute_internal_addr.map(|addr| format!("http://{addr}"));
        // The compute loop stops with the housekeeping loop, at the first stage (a pass has no bound either).
        let mut computes = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let store = self.store.clone();
            let storage_folder = self.storage_folder;
            let readers = SignerReaders {
                keys: Some(self.keys.clone()),
                slot: self.signer,
            };
            let signer_users = compute_loop::SignerUsers {
                keys: Some(self.keys),
            };
            let admission = self.admission;
            let ingest = self.ingest;
            let metrics = Arc::clone(&self.ready.metrics);
            let setup = match (self.computes, self.authority.clone()) {
                (Some(computes), Some(authority)) => Some((computes, authority)),
                (Some(_), None) => {
                    log("compute_loop", "not started: no install authority");
                    None
                }
                (None, _) => {
                    log(
                        "compute_loop",
                        "not configured: computes asked to start stay starting",
                    );
                    None
                }
            };
            async move {
                if let Some((computes, authority)) = setup {
                    compute_loop::run(
                        store,
                        authority,
                        computes,
                        compute_internal_url,
                        signer_users,
                        storage_folder,
                        readers,
                        admission,
                        metrics,
                        ingest,
                        listener_names,
                        stop,
                    )
                    .await;
                } else {
                    stop.await;
                }
            }
        });
        // The job loops stop with the compute loop: a run's compute is asked of that one.
        let mut job_loops = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let job_loops = self.job_loops;
            async move {
                match job_loops {
                    Some(job_loops) => job_loops.run(stop).await,
                    None => stop.await,
                }
            }
        });
        self.ready.serving.store(true, Ordering::Release);
        log("serving", "ready");

        let mut public_ended = None;
        let mut programs_ended = None;
        let mut programs_tls_ended = None;
        let mut compute_internal_ended = None;
        let mut ops_ended = None;
        let mut loop_ended = None;
        tokio::select! {
            () = shutdown => log("stopping", "shutdown"),
            ended = &mut public => public_ended = Some(ended),
            ended = &mut programs => programs_ended = Some(ended),
            ended = &mut programs_tls => programs_tls_ended = Some(ended),
            ended = &mut compute_internal => compute_internal_ended = Some(ended),
            ended = &mut ops => ops_ended = Some(ended),
            ended = &mut housekeeping => loop_ended = Some(ended),
        }
        let early = if public_ended.is_some() {
            Some("the public listener")
        } else if programs_ended.is_some() {
            Some("the program-internal listener")
        } else if programs_tls_ended.is_some() {
            Some("the program TLS listener")
        } else if compute_internal_ended.is_some() {
            Some("the compute-internal listener")
        } else if ops_ended.is_some() {
            Some("the ops listener")
        } else if loop_ended.is_some() {
            Some("the housekeeping loop")
        } else {
            None
        };
        if let Some(what) = early {
            log("stopping", &format!("{what} ended before shutdown"));
        }
        self.ready.serving.store(false, Ordering::Release);
        // A send fails only when every receiver is gone: nothing is left to stop then.
        let _ = stage.send(1);
        log("stopping", "draining the public listener");
        let public_ended = match public_ended {
            Some(ended) => ended,
            None => public.await,
        };
        let programs_ended = match programs_ended {
            Some(ended) => ended,
            None => programs.await,
        };
        let programs_tls_ended = match programs_tls_ended {
            Some(ended) => ended,
            None => programs_tls.await,
        };
        let compute_internal_ended = match compute_internal_ended {
            Some(ended) => ended,
            None => compute_internal.await,
        };
        let _ = stage.send(2);
        log("stopping", "draining the ops listener");
        let ops_ended = match ops_ended {
            Some(ended) => ended,
            None => ops.await,
        };
        let loop_ended = match loop_ended {
            Some(ended) => ended,
            None => housekeeping.await,
        };
        // The compute loop is not one of the early ends: without settings it only waits for the stage.
        if let Err(e) = (&mut computes).await {
            log("compute_loop_failed", &e.to_string());
        }
        if let Err(e) = (&mut job_loops).await {
            log("job_loops_failed", &e.to_string());
        }
        if let Err(e) = (&mut renewals).await {
            log("install_authority_renewal_failed", &e.to_string());
        }

        // The first real error, else the early end itself.
        let mut failed = None;
        for ended in [
            public_ended,
            programs_ended,
            programs_tls_ended,
            compute_internal_ended,
            ops_ended,
        ] {
            match ended {
                Ok(Ok(())) => {}
                Ok(Err(e)) => failed = failed.or(Some(e)),
                Err(e) => failed = failed.or(Some(io::Error::other(e))),
            }
        }
        if let Err(e) = loop_ended {
            failed = failed.or(Some(io::Error::other(e)));
        }
        let failed = failed.or_else(|| {
            early.map(|what| io::Error::other(format!("{what} ended before shutdown")))
        });
        failed.map_or(Ok(()), |e| Err(ServeError::Serve(e)))
    }
}

/// Whether [`CONTAINER_PUBLISHED_ON_LOOPBACK`] is on: `1`; unset or empty is off.
///
/// # Errors
/// [`ServeError::Config`] naming the variable for any other value.
fn published_on_loopback(var: impl Fn(&str) -> Option<String>) -> Result<bool, ServeError> {
    match var(CONTAINER_PUBLISHED_ON_LOOPBACK).as_deref() {
        None | Some("") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(ServeError::Config(format!(
            "{CONTAINER_PUBLISHED_ON_LOOPBACK}: `{other}` is not `1` (unset it to turn it off)"
        ))),
    }
}

/// Whether `addr` is a loopback address (`127.0.0.0/8`, `::1`).
///
/// # Errors
/// [`ServeError::Config`] with [`LISTEN_MAPPED_ADDRESS`] naming `name` for an IPv4-mapped IPv6 address, loopback
/// or not.
pub fn listen_loopback(name: &str, addr: SocketAddr) -> Result<bool, ServeError> {
    match addr.ip() {
        IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some() => Err(ServeError::Config(format!(
            "{LISTEN_MAPPED_ADDRESS}: {name}: `{addr}` is an IPv4-mapped address; give the IPv4 address itself"
        ))),
        ip => Ok(ip.is_loopback()),
    }
}

/// Refuses a plain-HTTP listener's address (public, ops) that is not loopback: `serve` has no TLS certificate
/// and key, and a session cookie, a token or a password must never cross a network in clear text. A wildcard
/// address is refused too: it listens on every interface. With `published_on_loopback`
/// ([`CONTAINER_PUBLISHED_ON_LOOPBACK`]) a non-loopback address is taken, and a warning naming the variable is
/// logged.
///
/// # Errors
/// [`ServeError::Config`] naming `name`: [`PUBLIC_BIND_NEEDS_TLS`] for a non-loopback address,
/// [`LISTEN_MAPPED_ADDRESS`] for an IPv4-mapped one.
pub fn check_plain_listener(
    name: &str,
    addr: SocketAddr,
    published_on_loopback: bool,
) -> Result<SocketAddr, ServeError> {
    if listen_loopback(name, addr)? {
        return Ok(addr);
    }
    if published_on_loopback {
        log(
            "listen_not_loopback",
            &format!(
                "{name} binds `{addr}` because {CONTAINER_PUBLISHED_ON_LOOPBACK} is set: only the compose form, \
                 whose container port is published on the host's loopback, may set it"
            ),
        );
        return Ok(addr);
    }
    Err(ServeError::Config(format!(
        "{PUBLIC_BIND_NEEDS_TLS}: {name}: `{addr}` is not a loopback address (127.0.0.0/8, ::1), and this listener \
         speaks plain HTTP: no TLS certificate and key are configured"
    )))
}

/// The object store's address for the console's `connect-src`, or `None` with a log line when the policy header cannot
/// name its host: the store works for the server, so `serve` starts, and only uploads from the browser do not.
fn browser_origin(endpoint: &str) -> Option<&str> {
    let known = Console::can_connect_to(endpoint);
    if !known {
        log(
            "console",
            &format!(
                "{}: the browser cannot upload to `{endpoint}`: the policy header cannot name it",
                crate::object_store::URL
            ),
        );
    }
    known.then_some(endpoint)
}

/// One JSON line on standard error (the frame's error lines go there too, until observability's logger). `detail` is
/// written as it is: an error that can hold the database's words is logged by [`log_error`]
/// instead.
pub(crate) fn log(event: &str, detail: &str) {
    use std::io::Write as _;
    let line = serde_json::json!({ "event": event, "detail": detail });
    // A log that cannot be written stops nothing.
    let _ = writeln!(io::stderr().lock(), "{line}");
}

/// A member's memory by its size name: the size's memory times its machines; `None` for a name the list no longer
/// has or a product past `i64`.
fn memory_of_size(sizes: SizeList) -> MemoryOfSize {
    Arc::new(move |name: &str| {
        let size = sizes.get(name).ok()?;
        let bytes = size.memory_bytes.checked_mul(u64::from(size.machines))?;
        i64::try_from(bytes).ok()
    })
}

/// The diagnoses task's failures: a rule that panicked (by name), a query or a workspace whose transaction the
/// database refused (its error through [`log_error`], which keeps the database's words out).
fn log_diagnoses_failure(failure: &DiagnosesFailure<'_>) {
    match failure {
        DiagnosesFailure::RuleFailed { rule } => log("diagnosis_rule_failed", rule),
        DiagnosesFailure::Query {
            org_id,
            workspace_id,
            error,
        } => log_error(
            "diagnosis_query_failed",
            Some(&format!("org {org_id} workspace {workspace_id}")),
            *error,
        ),
        DiagnosesFailure::Workspace {
            org_id,
            workspace_id,
            error,
        } => log_error(
            "diagnosis_workspace_failed",
            Some(&format!("org {org_id} workspace {workspace_id}")),
            *error,
        ),
    }
}

#[cfg(test)]
mod tests {
    mod cases;
}

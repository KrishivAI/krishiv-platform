// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve`: the store checks, the public and ops listeners and the housekeeping loop of one process.
//!
//! **Start order** ([`start`]): [`Store::verify`] (each pool's role, never a superuser or `BYPASSRLS` one), then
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
//! process the same way and is reported.
//!
//! **Caller address:** the public listener gives each request its TCP peer as `ConnectInfo<SocketAddr>` (the
//! sign-in records' `client_ip` and the per-peer sign-in limit read it). Behind reverse proxies,
//! [`PUBLIC_TRUSTED_PROXIES`] (and [`PUBLIC_FORWARDED_HEADER`]) set the forwarded-address rule
//! ([`krishiv_platform_api::forwarded`]), with [`PUBLIC_TRUSTED_NETWORKS`] required beside it (the networks the
//! proxies connect from); off by default, and the listener is not served behind a proxy without it.
//!
//! **Connections:** one replica opens up to 16 application, 8 + 8 cross-organization and position connections
//! (the two `LISTEN`s hold 2 of the cross-organization 8), and one housekeeping connection (the records
//! partitions, at start and in the hourly `records.partitions` work): 33. Size `max_connections` for that times the replicas.
//!
//! **Sign-in and access:** the public router authenticates every request with identity's layer
//! ([`krishiv_platform_identity::authn::authenticate`]: a session cookie or a bearer token gives the
//! [`Caller`](krishiv_platform_api::Caller); none leaves the request without one, so a `Credential::Needs` route answers `401`) and decides
//! with the access module's minimal checker ([`RoleCheck`], ID1-6a: organization admin and workspace roles). The
//! sign-in routes ([`krishiv_platform_identity::routes`]: setup link, setup, password, methods, OIDC) and the
//! caller's own profile, sessions and tokens ([`krishiv_platform_identity::own`]) are mounted. A cookie session's
//! state-changing request is admitted only from the console's origin ([`CONSOLE_URL`], the frame's
//! `allowed_origins`); the sign-in routes' host is that origin's. The public table holds only the entries of
//! mounted modules: [`krishiv_platform_api::ApiRouter::finish`] refuses an unmounted one. The Iceberg REST catalog
//! is a protocol root inside the frame (its errors keep the specification's body; bearer credentials only); it and
//! the statement routes run over fail-closed stand-ins until their real sides exist (`mounts`, core gap W2).
//!
//! **Program-internal socket** ([`LISTEN_PROGRAMS`], optional; unset: no such listener): the all-in-one form of
//! the program-internal listener, a Unix socket whose peers are proven by their user id. Only `platformd`'s own
//! user is a program there, as `Platformd` in the role `platform-mcp`: the MCP role of the same process or
//! container. It serves the MCP statement route (`POST /internal/v1/mcp/statements`) over the store
//! ([`crate::mcp_statements`]), fail closed past the token and compute checks. It drains with the public listener.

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

use axum::Router;
use axum::http::{HeaderName, HeaderValue};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::console::{Console, ConsoleError};
use krishiv_platform_api::forwarded::{Forwarded, ProxyNetwork};
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::internal::{PeerPrograms, Program};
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
use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_catalog::iceberg::routes::{
    BODY_LIMIT as ICEBERG_BODY_LIMIT, DEADLINE as ICEBERG_DEADLINE, ROOT as ICEBERG_ROOT,
    frame_error,
};
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_computes::health::ComputesHealth;
use krishiv_platform_computes::home::ComputesHome;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::statement_api::{EngineReattach, StatementEngine};
use krishiv_platform_computes::statements::statements_work;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::authority::{AuthorityError, ProgramCertificate};
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::oidc_client::OutboundOidcClient;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_mcp::internal::{MCP_ROLE, STATEMENTS, run_statement};
use krishiv_platform_outbound::Egress;
use krishiv_platform_records::diagnoses::{Diagnoses, DiagnosesFailure, MemoryOfSize};
use krishiv_platform_records::health::QueriesHealth;
use krishiv_platform_records::queries::{Queries, mount_queries, query_entries};
use krishiv_platform_store::migrate::{self, Release, SchemaCompat};
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::queue::housekeeping::{Housekeeping, store_work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::{self, partitions};
use krishiv_platform_store::{Store, StoreConfig, StoreError};
use krishiv_platform_tenancy::runner::{StepFailure, WorkspaceCreate};
use krishiv_platform_types::clock::{Clock, SystemClock};

use crate::compute_internal;
use crate::config::{CONSOLE_URL, console_url};
use crate::managed::{ManagedCommits, STORAGE_ROOT, StorageRoot};
use crate::object_store::ObjectStoreConfig;
use krishiv_platform_catalog::samples::bundle::DirBundle;
use krishiv_platform_catalog::samples::install::SampleData;
use krishiv_platform_catalog::samples::route::{Samples, mount_samples};
use krishiv_platform_catalog::samples::sweep::{SweepError, sweep};
use krishiv_platform_identity::verifier::PlatformKeys;
use sqlx::postgres::PgConnectOptions;
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::watch;
use uuid::Uuid;

use crate::compute_loop::{self, LocalComputes};
use crate::computes_mount::{self, RoleComputes, SetupComputes};
use crate::install_authority::InstallAuthority;
use crate::log_text::log_error;
use crate::mcp_statements;
use crate::mounts::{self, PublicState};
use crate::program_engine::ProgramEngine;
use crate::system_health::{
    CollectorPart, DatabasePart, DiskPart, KeptRoot, SigningKeyPart, StoragePart,
};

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
/// The limit on `/readyz`'s read of the compatibility row.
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
    /// The install authority's directory ([`AUTHORITY_DIR`]); `None`: no authority.
    pub authority_dir: Option<PathBuf>,
    /// The `local` compute loop's settings ([`crate::compute_loop::LOCAL_ENGINE`]); `None`: no compute loop.
    pub computes: Option<LocalComputes>,
    /// The managed storage root ([`crate::managed::STORAGE_ROOT`]); `None`: the Iceberg commit path refuses every
    /// commit, and the start logs a warning.
    pub storage_root: Option<StorageRoot>,
    /// The sample bundle's folder ([`SAMPLES_DIR`]); `None`: no bundle.
    pub samples_dir: Option<PathBuf>,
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
            .field("authority_dir", &self.authority_dir)
            .field("computes", &self.computes)
            .field("storage_root", &self.storage_root)
            .field("samples_dir", &self.samples_dir)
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
        let computes = LocalComputes::from_vars(&var)?;
        if computes.is_some() && authority_dir.is_none() {
            return Err(ServeError::Config(format!(
                "{} is set but {AUTHORITY_DIR} is not: members are given the install authority's trust",
                crate::compute_loop::LOCAL_ENGINE
            )));
        }
        let published = published_on_loopback(&var)?;
        Ok(Self {
            app: url(APP_URL_FILE)?,
            cross_org: url(XORG_URL_FILE)?,
            position: url(POSITION_URL_FILE)?,
            housekeeping: url(HOUSEKEEPING_URL_FILE)?,
            public: check_plain_listener(LISTEN_PUBLIC, addr(LISTEN_PUBLIC)?, published)?,
            ops: check_plain_listener(LISTEN_OPS, addr(LISTEN_OPS)?, published)?,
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
            compute_internal: match var(LISTEN_COMPUTE_INTERNAL).filter(|a| !a.is_empty()) {
                Some(_) => Some(check_compute_internal(addr(LISTEN_COMPUTE_INTERNAL)?)?),
                None => None,
            },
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
        let text = self.metrics.render();
        Box::pin(async move { text })
    }
}

/// The public listener's entries: the frame's and every mounted module's.
#[must_use]
pub fn public_entries() -> Vec<&'static RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(krishiv_platform_identity::routes::entries());
    entries.extend(krishiv_platform_identity::own::entries());
    entries.extend(krishiv_platform_identity::oidc_provider_routes::entries());
    entries.extend(krishiv_platform_identity::service_principal_routes::entries());
    entries.extend(krishiv_platform_identity::team_routes::entries());
    entries.extend(krishiv_platform_identity::people_routes::entries());
    entries.extend(krishiv_platform_identity::passkey_routes::entries());
    entries.extend(krishiv_platform_tenancy::entries());
    entries.extend(krishiv_platform_computes::statement_api::entries());
    entries.extend(krishiv_platform_catalog::samples::route::entries());
    entries.extend(krishiv_platform_computes::compute_api::entries());
    entries.extend(query_entries());
    // Self-hosted only: the open edition's binary is the one that mounts it.
    entries.extend(system_health_entries());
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
    store: Store,
    ops: TcpListener,
    public: TcpListener,
    programs: Option<(UnixListener, Router, PathBuf)>,
    /// The listener, its router and the key set its verifier reads (loaded while the listener serves).
    compute_internal: Option<(TcpListener, Router, PlatformKeys)>,
    ops_router: Router,
    public_router: Router,
    ready: Arc<Ready>,
    extra_work: Vec<Arc<dyn Work>>,
    authority: Option<Arc<InstallAuthority>>,
    engine: Arc<dyn StatementEngine>,
    /// The compute loop's settings; `run` starts it only with an authority (checked by [`ServeConfig::from_vars`]).
    computes: Option<LocalComputes>,
    /// The managed storage root's folder, for the members' catalogs ([`compute_loop::catalog_wiring`]).
    storage_folder: Option<PathBuf>,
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

/// Checks the store, ensures the records partitions, builds both routers and binds both addresses, in that
/// order (see the module documentation). It binds the addresses as given: the listener rule is checked in
/// [`ServeConfig::from_vars`], not here.
///
/// # Errors
/// [`ServeError`] from the first step that fails; nothing is bound then unless the bind itself failed.
pub async fn start(config: &ServeConfig) -> Result<Started, ServeError> {
    // Before anything else, as `from_vars` does: a config built by hand is checked too.
    if let Some(addr) = config.compute_internal {
        check_compute_internal(addr)?;
    }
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
    let made = step("the records partition ensure", partitions::ensure(&store)).await?;
    log("records_partitions", &format!("made {made}"));
    // One registry: the public, ops and program-internal frames and the install authority count into it, `/metrics` renders it.
    let metrics = Arc::new(Metrics::new());
    let authority = config.authority_dir.as_ref().map(|dir| {
        Arc::new(InstallAuthority::new(
            store.clone(),
            dir.clone(),
            Arc::clone(&metrics),
        ))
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
    let public_table = RouteTable::new(public_entries()).map_err(ServeError::Table)?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    // No operation kind is registered: the only operation the public table makes today is `workspace.create`,
    // which the housekeeping loop's runner ends (see `Started::run`).
    let operations = Operations::new(store.clone()).listen().await;
    let rules = computes_mount::install_rules()
        .map_err(|e| ServeError::Config(format!("the computes' idle maximum: {e}")))?;
    let computes = ComputeApi::new(
        store.clone(),
        Arc::new(RoleComputes::new(store.clone())),
        rules,
    );
    // Setup's redeem also makes the compute `default` (I12).
    let auth = AuthApi::new(
        store.clone(),
        sign_in_host(&config.console_url),
        env!("CARGO_PKG_VERSION"),
    )
    .with_clock(Arc::clone(&clock))
    .with_setup_compute(Arc::new(SetupComputes::new(computes.clone())))
    .with_origin(config.console_url.as_str())
    // Each module's owned kinds: `/org/people/{p}/owned` and `:deactivate`'s reassign.
    .with_owned_kinds(
        krishiv_platform_catalog::OWNED_KINDS
            .iter()
            .chain(krishiv_platform_computes::OWNED_KINDS)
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
    let auth = auth.with_oidc(Arc::new(oidc_client(config, Arc::clone(&clock))?));
    let frame = FrameConfig {
        allowed_origins: vec![HeaderValue::from_str(&config.console_url).map_err(|e| {
            ServeError::Config(format!("{CONSOLE_URL} `{}`: {e}", config.console_url))
        })?],
        metrics: Arc::clone(&metrics),
        ..FrameConfig::default()
    };
    let router = ApiRouter::new(public_table, Listener::Public)
        .authenticate(axum::middleware::from_fn_with_state(
            auth.clone(),
            authenticate,
        ))
        .access(Arc::new(RoleCheck::new(store.clone())))
        .idempotency(Idempotency::new(store.clone(), clock))
        .mount_version()?
        .mount_audit_actions()?;
    let router = krishiv_platform_identity::routes::mount(router)?;
    let router = krishiv_platform_identity::own::mount(router)?;
    let router = krishiv_platform_identity::oidc_provider_routes::mount(router)?;
    let router = krishiv_platform_identity::service_principal_routes::mount(router)?;
    let router = krishiv_platform_identity::team_routes::mount(router)?;
    let router = krishiv_platform_identity::people_routes::mount(router)?;
    let router = krishiv_platform_identity::passkey_routes::mount(router)?;
    let router = krishiv_platform_tenancy::mount(router)?;
    let router = krishiv_platform_computes::statement_api::mount(router)?;
    // The compute routes (CM-T11) over the role decision and the install's rules (see `computes_mount`).
    let router = krishiv_platform_computes::compute_api::mount(router)?;
    // The frame's `GET /api/v1/w/{ws}/home` (API1-6), with the compute manager's section.
    let home = Home::new(store.clone()).section(Arc::new(ComputesHome));
    let router = mount_home(router, &home)?;
    // The frame's `GET /api/v1/w/{ws}/health` (OP-1 piece 4): the compute manager's part, then records'.
    let health = Health::new(store.clone())
        .part(Arc::new(ComputesHealth))
        .part(Arc::new(QueriesHealth));
    let router = mount_health(router, &health)?;
    // The query history (J6-D, AU-T3): a caller's own queries, and every query of a workspace for its admin.
    let queries = Queries::new(
        store.clone(),
        Arc::new(mounts::AdminManaged::new(store.clone())),
    );
    let router = mount_queries(router, &queries)?;
    // The workspace's usage (BI-T14): every query for a workspace admin, else the caller's own; the role check
    // answers the admin question.
    let usage = Usage::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
    );
    let router = mount_usage(router, &usage)?;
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
    let iceberg_state = mounts::iceberg_state(store.clone(), commits);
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
    let iceberg = Protocol::new(
        ICEBERG_ROOT,
        mounts::iceberg(iceberg_state.clone()),
        frame_error,
    )
    .deadline(ICEBERG_DEADLINE)
    .body_limit(ICEBERG_BODY_LIMIT);
    let public_router = mount_operations(router, &operations)?
        .protocol(iceberg)?
        .finish(
            PublicState::new(store.clone(), auth, computes, Arc::clone(&engine)),
            frame,
        )?;
    let console = match &config.console_dir {
        Some(dir) => Console::dir(dir)?,
        None => Console::compiled(CONSOLE_FILES)?,
    };
    log("console", &format!("{console:?}"));
    let public_router = console.serve(public_router);
    // Outermost, so the console's answers see the same caller address as the API's.
    let public_router = match config.forwarded.clone() {
        Some(rule) => rule.apply(public_router),
        None => public_router,
    };

    let programs_router = match &config.programs_socket {
        Some(_) => Some(programs_router(&store, metrics).await?),
        None => None,
    };

    let compute_internal_router = match config.compute_internal {
        Some(_) => {
            let keys = PlatformKeys::new();
            let router =
                compute_internal::router_over(iceberg_state, keys.clone(), FrameConfig::default())?;
            Some((router, keys))
        }
        None => None,
    };

    let ops = bind(config.ops).await?;
    let public = bind(config.public).await?;
    let compute_internal = match (config.compute_internal, compute_internal_router) {
        (Some(addr), Some((router, keys))) => {
            let listener = bind(addr).await?;
            let bound = listener.local_addr().unwrap_or(addr);
            log("compute_internal", &bound.to_string());
            Some((listener, router, keys))
        }
        _ => None,
    };
    let programs = match (&config.programs_socket, programs_router) {
        (Some(path), Some(router)) => {
            let listener =
                bind_unix(path, PROGRAMS_SOCKET_MODE).map_err(|source| ServeError::BindSocket {
                    path: path.clone(),
                    source,
                })?;
            log("programs_socket", &path.display().to_string());
            Some((listener, router, path.clone()))
        }
        _ => None,
    };
    Ok(Started {
        store,
        ops,
        public,
        programs,
        compute_internal,
        ops_router,
        public_router,
        ready,
        extra_work: Vec::new(),
        authority,
        engine,
        computes: config.computes.clone(),
        storage_folder: config.storage_root.as_ref().map(|r| r.folder().to_owned()),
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

/// The program-internal router: the MCP statement route over the store, its callers proven by their socket peer's
/// user id, of which only this process's own is a program (`Platformd`, role `platform-mcp`).
async fn programs_router(store: &Store, metrics: Arc<Metrics>) -> Result<Router, ServeError> {
    // The install's organization names the install; before `platformd init` there is none, and no token row exists
    // either, so every statement is refused at the token check. Read once: a `serve` started before `init` keeps
    // the nil id until a restart. No check of this socket's routes reads it (the statement route's object is
    // `CheckedByHandler`); read it per request once a route here does.
    let install_id = step("the install identity read", store.install_identity())
        .await?
        .map_or(Uuid::nil(), |identity| identity.org_id);
    let own_uid = rustix::process::geteuid().as_raw();
    let peers = PeerPrograms::new(
        install_id,
        [(own_uid, (Program::Platformd, MCP_ROLE.to_owned()))].into(),
    );
    let table = RouteTable::new(vec![&VERSION, &STATEMENTS]).map_err(ServeError::Table)?;
    Ok(
        ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(peers))?
            .mount(&STATEMENTS, run_statement)?
            .finish(
                mcp_statements::backends(store),
                FrameConfig {
                    metrics,
                    ..FrameConfig::default()
                },
            )?,
    )
}

async fn bind(addr: SocketAddr) -> Result<TcpListener, ServeError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind { addr, source })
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
        // No steps yet: an organization admin's `POST /org/workspaces` makes the workspace `active` on the runner's
        // first attempt. The catalog and storage steps join when their modules are composed here.
        let runner =
            WorkspaceCreate::new(self.store.clone(), Vec::new(), Arc::new(log_step_failure));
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
            // The statements' housekeeping asks the members with the statement routes' engine (HQ1-2b).
            .chain(statements_work(Arc::new(EngineReattach::new(self.engine))))
            .chain([Arc::new(runner) as _])
            .chain(self.authority.as_ref().map(|a| a.renewal_work()))
            .chain(self.extra_work)
        {
            loop_.register(work)?;
        }
        loop_.start().await?;

        // The stage: 0 serving, 1 the public listener drains, 2 the ops listener and the loop stop too.
        let (stage, staged) = watch::channel(0_u8);
        let at = |mut rx: watch::Receiver<u8>, level: u8| async move {
            // An error means the sender is gone, which also means stop.
            let _ = rx.wait_for(|s| *s >= level).await;
        };
        let mut ops = tokio::spawn(serve_tcp(self.ops, self.ops_router, at(staged.clone(), 2)));
        let mut public = tokio::spawn(serve_tcp(
            self.public,
            self.public_router,
            at(staged.clone(), 1),
        ));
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
        let compute_internal_addr = self
            .compute_internal
            .as_ref()
            .and_then(|(l, _, _)| l.local_addr().ok());
        let platform_keys = self.compute_internal.as_ref().map(|(_, _, k)| k.clone());
        // Drains with the public listener; no listener: a task that waits for the stop, as the socket's. The key
        // set its verifier reads is loaded beside it and stops with it (the load never ends on its own).
        let mut compute_internal = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let compute_internal = self.compute_internal;
            let store = self.store.clone();
            async move {
                match compute_internal {
                    Some((listener, router, keys)) => {
                        let load = keys.run(store, |e| log("platform_keys", e));
                        tokio::select! {
                            served = serve_tcp(listener, router, stop) => served,
                            never = load => match never {},
                        }
                    }
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        // The loop's shutdown is the stage, never the caller's future: a pass has no bound, and the listeners must
        // not wait for it.
        let mut housekeeping = tokio::spawn({
            let stop = at(staged.clone(), 1);
            async move {
                loop_
                    .run(stop, |pass| match pass {
                        Err(e) => log_error("housekeeping_failed", None, &e),
                        Ok(report) => {
                            for (name, e) in &report.failed {
                                log_error("housekeeping_work_failed", Some(name), e);
                            }
                        }
                    })
                    .await;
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
                        platform_keys,
                        storage_folder,
                        stop,
                    )
                    .await;
                } else {
                    stop.await;
                }
            }
        });
        self.ready.serving.store(true, Ordering::Release);
        log("serving", "ready");

        let mut public_ended = None;
        let mut programs_ended = None;
        let mut compute_internal_ended = None;
        let mut ops_ended = None;
        let mut loop_ended = None;
        tokio::select! {
            () = shutdown => log("stopping", "shutdown"),
            ended = &mut public => public_ended = Some(ended),
            ended = &mut programs => programs_ended = Some(ended),
            ended = &mut compute_internal => compute_internal_ended = Some(ended),
            ended = &mut ops => ops_ended = Some(ended),
            ended = &mut housekeeping => loop_ended = Some(ended),
        }
        let early = if public_ended.is_some() {
            Some("the public listener")
        } else if programs_ended.is_some() {
            Some("the program-internal listener")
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
        if let Err(e) = (&mut renewals).await {
            log("install_authority_renewal_failed", &e.to_string());
        }

        // The first real error, else the early end itself.
        let mut failed = None;
        for ended in [
            public_ended,
            programs_ended,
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

fn log_step_failure(failure: &StepFailure) {
    log(
        "workspace_create_step_failed",
        &format!(
            "operation {} workspace {} step {} support_id {}: {} ({})",
            failure.operation,
            failure.workspace_id,
            failure.step,
            failure.support_id,
            failure.error.message(),
            failure.error.cause().map_or("no cause", |c| c.as_str()),
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rp_id_is_the_lower_case_host_without_port_or_path() {
        for (url, id) in [
            ("https://krishiv.example.com", "krishiv.example.com"),
            (
                "https://Krishiv.Example.COM:8470/console/",
                "krishiv.example.com",
            ),
            ("http://localhost:8470", "localhost"),
            ("http://[::1]:8470", "[::1]"),
            ("http://[::1]", "[::1]"),
        ] {
            assert_eq!(rp_id(url), id, "{url}");
        }
    }

    fn rule(vars: &[(&str, &str)]) -> Result<Option<Forwarded>, ServeError> {
        forwarded(&|name: &str| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn the_forwarded_rule_is_off_by_default() {
        assert!(matches!(rule(&[]), Ok(None)));
        assert!(matches!(rule(&[(PUBLIC_TRUSTED_PROXIES, "0")]), Ok(None)));
    }

    #[test]
    fn the_forwarded_rule_from_its_variables() {
        let one = rule(&[
            (PUBLIC_TRUSTED_PROXIES, "1"),
            (PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8"),
        ]);
        assert!(
            matches!(&one, Ok(Some(r)) if r.trusted().get() == 1 && r.header() == "x-forwarded-for"
                && r.networks().iter().map(ToString::to_string).collect::<Vec<_>>() == ["10.0.0.0/8"]),
            "{one:?}"
        );
        let named = rule(&[
            (PUBLIC_TRUSTED_PROXIES, " 2 "),
            (PUBLIC_FORWARDED_HEADER, "X-Real-Forwarded"),
            (
                PUBLIC_TRUSTED_NETWORKS,
                " 10.0.0.0/8, ,2001:db8::/32 , 192.0.2.7",
            ),
        ]);
        assert!(
            matches!(&named, Ok(Some(r)) if r.trusted().get() == 2 && r.header() == "x-real-forwarded"
                && r.networks().len() == 3),
            "{named:?}"
        );
    }

    #[test]
    fn a_malformed_or_lonely_forwarded_variable_is_refused() {
        for vars in [
            &[(PUBLIC_TRUSTED_PROXIES, "-1")][..],
            &[(PUBLIC_TRUSTED_PROXIES, "one")][..],
            &[(PUBLIC_FORWARDED_HEADER, "x-forwarded-for")][..],
            &[(PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8")][..],
            &[
                (PUBLIC_TRUSTED_PROXIES, "0"),
                (PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8"),
            ][..],
            &[
                (PUBLIC_TRUSTED_PROXIES, "1"),
                (PUBLIC_FORWARDED_HEADER, "not a header"),
                (PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8"),
            ][..],
            &[(PUBLIC_TRUSTED_PROXIES, "1")][..],
            &[
                (PUBLIC_TRUSTED_PROXIES, "1"),
                (PUBLIC_TRUSTED_NETWORKS, " , "),
            ][..],
            &[
                (PUBLIC_TRUSTED_PROXIES, "1"),
                (PUBLIC_TRUSTED_NETWORKS, "10.0.0.1/8"),
            ][..],
        ] {
            assert!(matches!(rule(vars), Err(ServeError::Config(_))), "{vars:?}");
        }
    }

    #[test]
    fn the_internal_listeners_from_their_variables() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::DirBuilderExt as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
        // dummy URL that is never connected to.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!(
            "platformd-serve-vars-{}-{nanos}",
            std::process::id()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let url = dir.join("url");
        let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
            let url = url.display().to_string();
            let config = |programs: Option<&str>, compute: Option<&str>| {
                ServeConfig::from_vars(|name| match name {
                    APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                        Some(url.clone())
                    }
                    LISTEN_PUBLIC | LISTEN_OPS => Some("127.0.0.1:0".to_owned()),
                    LISTEN_PROGRAMS => programs.map(str::to_owned),
                    LISTEN_COMPUTE_INTERNAL => compute.map(str::to_owned),
                    _ => None,
                })
                .map(|c| (c.programs_socket, c.compute_internal))
            };
            (
                config(Some("/run/krishiv/programs.sock"), Some("127.0.0.1:7443")),
                config(Some(""), Some("")),
                config(None, None),
                config(None, Some("localhost")).err(),
                [
                    config(None, Some("0.0.0.0:7443")).err(),
                    config(None, Some("[::]:7443")).err(),
                    config(None, Some("10.0.0.5:7443")).err(),
                ],
                config(None, Some("[::1]:7443")),
            )
        });
        // Removed before the assertions, so a failed one leaves nothing behind.
        std::fs::remove_dir_all(&dir)?;
        let (set, empty, unset, malformed, not_loopback, v6_loopback) = read?;
        assert_eq!(
            set?,
            (
                Some(PathBuf::from("/run/krishiv/programs.sock")),
                Some(SocketAddr::from(([127, 0, 0, 1], 7443)))
            )
        );
        assert_eq!(empty?, (None, None), "empty is unset");
        assert_eq!(unset?, (None, None));
        assert!(
            malformed.is_some_and(|e| e.to_string().contains(LISTEN_COMPUTE_INTERNAL)),
            "a malformed address names its variable"
        );
        for refused in not_loopback {
            assert!(
                refused.is_some_and(|e| e.to_string().contains("not a loopback address")),
                "plain HTTP off loopback is refused"
            );
        }
        assert_eq!(
            v6_loopback?.1,
            Some(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 7443)))
        );
        Ok(())
    }

    #[test]
    fn the_program_socket_and_the_storage_root_from_their_variables()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::DirBuilderExt as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
        // dummy URL that is never connected to.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!(
            "platformd-serve-vars-{}-{nanos}",
            std::process::id()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let url = dir.join("url");
        let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
            let url = url.display().to_string();
            let config = |programs: Option<&str>, root: Option<&str>| {
                ServeConfig::from_vars(|name| match name {
                    APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                        Some(url.clone())
                    }
                    LISTEN_PUBLIC | LISTEN_OPS => Some("127.0.0.1:0".to_owned()),
                    LISTEN_PROGRAMS => programs.map(str::to_owned),
                    STORAGE_ROOT => root.map(str::to_owned),
                    _ => None,
                })
            };
            let socket = |programs| config(programs, None).map(|c| c.programs_socket);
            let root = |root| config(None, Some(root)).map(|c| c.storage_root);
            (
                (
                    socket(Some("/run/krishiv/programs.sock")),
                    socket(Some("")),
                    socket(None),
                ),
                (
                    root("file:///var/lib/krishiv/lake/"),
                    root(""),
                    root("s3://bucket/lake/"),
                    [
                        root("file:///srv/lake,1/"),
                        root("file:///srv/<member-token>/"),
                    ],
                ),
            )
        });
        // Removed before the assertions, so a failed one leaves nothing behind.
        std::fs::remove_dir_all(&dir)?;
        let ((set, empty, unset), (folder, no_root, s3, unlisted)) = read?;
        assert_eq!(set?, Some(PathBuf::from("/run/krishiv/programs.sock")));
        assert_eq!(empty?, None, "empty is unset");
        assert_eq!(unset?, None);
        assert_eq!(
            folder?.map(|r| r.url().to_owned()).as_deref(),
            Some("file:///var/lib/krishiv/lake/")
        );
        assert_eq!(no_root?, None, "empty is unset");
        assert!(
            matches!(&s3, Err(ServeError::Config(e)) if e.contains(STORAGE_ROOT)),
            "{s3:?}"
        );
        // A member's `allowedRoots` names a folder under the root: refused at the start, naming the variable,
        // not at each compute start.
        for refused in unlisted {
            assert!(
                matches!(&refused, Err(ServeError::Config(e)) if e.contains(STORAGE_ROOT)),
                "{refused:?}"
            );
        }
        Ok(())
    }

    fn refusal(result: Result<SocketAddr, ServeError>) -> String {
        match result {
            Err(ServeError::Config(message)) => message,
            other => format!("not a config refusal: {other:?}"),
        }
    }

    #[test]
    fn a_plain_listener_takes_a_loopback_address_only() -> Result<(), ServeError> {
        for text in ["127.0.0.1:8470", "127.8.9.10:0", "[::1]:8470"] {
            let addr: SocketAddr = text
                .parse()
                .map_err(|_| ServeError::Config(text.to_owned()))?;
            assert_eq!(
                check_plain_listener(LISTEN_PUBLIC, addr, false)?,
                addr,
                "{text}"
            );
        }
        for text in [
            "0.0.0.0:8470",
            "[::]:8470",
            "192.168.1.20:8470",
            "10.0.0.5:80",
            "[fe80::1]:8470",
        ] {
            let addr: SocketAddr = text
                .parse()
                .map_err(|_| ServeError::Config(text.to_owned()))?;
            let message = refusal(check_plain_listener(LISTEN_PUBLIC, addr, false));
            assert!(
                message.starts_with(&format!(
                    "{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_PUBLIC}: `{addr}`"
                )),
                "{text}: {message}"
            );
        }
        let ops: SocketAddr = "0.0.0.0:8471"
            .parse()
            .map_err(|_| ServeError::Config(String::new()))?;
        assert!(
            refusal(check_plain_listener(LISTEN_OPS, ops, false))
                .starts_with(&format!("{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_OPS}:"))
        );
        Ok(())
    }

    #[test]
    fn an_ipv4_mapped_address_is_refused_even_with_the_compose_variable() -> Result<(), ServeError>
    {
        for text in ["[::ffff:127.0.0.1]:8470", "[::ffff:10.0.0.5]:8470"] {
            let addr: SocketAddr = text
                .parse()
                .map_err(|_| ServeError::Config(text.to_owned()))?;
            for published in [false, true] {
                let message = refusal(check_plain_listener(LISTEN_PUBLIC, addr, published));
                assert!(
                    message.starts_with(&format!("{LISTEN_MAPPED_ADDRESS}: {LISTEN_PUBLIC}:")),
                    "{text} {published}: {message}"
                );
            }
        }
        Ok(())
    }

    /// The compute-internal listener gives a mapped loopback address the same named refusal as a public listener,
    /// and takes the IPv4 and IPv6 loopback addresses.
    #[test]
    fn the_compute_internal_listener_refuses_a_mapped_address_by_name() -> Result<(), ServeError> {
        let parse = |text: &str| {
            text.parse::<SocketAddr>()
                .map_err(|_| ServeError::Config(text.to_owned()))
        };
        for text in ["[::ffff:127.0.0.1]:8472", "[::ffff:10.0.0.5]:8472"] {
            let message = refusal(check_compute_internal(parse(text)?));
            assert!(
                message.starts_with(&format!(
                    "{LISTEN_MAPPED_ADDRESS}: {LISTEN_COMPUTE_INTERNAL}:"
                )),
                "{text}: {message}"
            );
        }
        for text in ["127.0.0.1:8472", "[::1]:8472"] {
            assert_eq!(check_compute_internal(parse(text)?)?, parse(text)?);
        }
        Ok(())
    }

    #[test]
    fn the_compose_variable_lets_a_container_address_bind() -> Result<(), ServeError> {
        for text in [
            "0.0.0.0:8470",
            "[::]:8471",
            "172.18.0.3:8470",
            "127.0.0.1:8470",
        ] {
            let addr: SocketAddr = text
                .parse()
                .map_err(|_| ServeError::Config(text.to_owned()))?;
            assert_eq!(
                check_plain_listener(LISTEN_PUBLIC, addr, true)?,
                addr,
                "{text}"
            );
        }
        let var = |value: Option<&'static str>| {
            move |name: &str| {
                (name == CONTAINER_PUBLISHED_ON_LOOPBACK)
                    .then_some(value)
                    .flatten()
                    .map(str::to_owned)
            }
        };
        assert!(!published_on_loopback(var(None))?);
        assert!(!published_on_loopback(var(Some("")))?, "empty is unset");
        assert!(published_on_loopback(var(Some("1")))?);
        for other in ["0", "true", "yes", " 1"] {
            assert!(
                matches!(published_on_loopback(var(Some(other))), Err(ServeError::Config(m)) if m.starts_with(CONTAINER_PUBLISHED_ON_LOOPBACK)),
                "{other:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn from_vars_refuses_a_plain_public_bind_off_loopback() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::fs::DirBuilderExt as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        // A test-only scratch directory, created exclusively (0700); its dummy URL is never connected to.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!(
            "platformd-serve-bind-{}-{nanos}",
            std::process::id()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let url = dir.join("url");
        let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
            let url = url.display().to_string();
            let config = |public: &str, ops: &str, published: Option<&str>| {
                ServeConfig::from_vars(|name| match name {
                    APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                        Some(url.clone())
                    }
                    LISTEN_PUBLIC => Some(public.to_owned()),
                    LISTEN_OPS => Some(ops.to_owned()),
                    CONTAINER_PUBLISHED_ON_LOOPBACK => published.map(str::to_owned),
                    _ => None,
                })
                .map(|c| (c.public.to_string(), c.ops.to_string()))
                .map_err(|e| e.to_string())
            };
            [
                config("127.0.0.1:8470", "[::1]:8471", None),
                config("0.0.0.0:8470", "127.0.0.1:8471", None),
                config("127.0.0.1:8470", "0.0.0.0:8471", None),
                config("0.0.0.0:8470", "0.0.0.0:8471", Some("1")),
                config("0.0.0.0:8470", "0.0.0.0:8471", Some("yes")),
                config("localhost:8470", "127.0.0.1:8471", None),
            ]
        });
        std::fs::remove_dir_all(&dir)?;
        let [loopback, public, ops, compose, bad, name] = read?;
        assert_eq!(
            loopback,
            Ok(("127.0.0.1:8470".to_owned(), "[::1]:8471".to_owned()))
        );
        assert!(
            public.is_err_and(
                |m| m.starts_with(&format!("{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_PUBLIC}:"))
            )
        );
        assert!(
            ops.is_err_and(|m| m.starts_with(&format!("{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_OPS}:")))
        );
        assert_eq!(
            compose,
            Ok(("0.0.0.0:8470".to_owned(), "0.0.0.0:8471".to_owned()))
        );
        assert!(bad.is_err_and(|m| m.starts_with(CONTAINER_PUBLISHED_ON_LOOPBACK)));
        assert!(name.is_err_and(|m| m.starts_with(&format!("{LISTEN_NOT_IP}: {LISTEN_PUBLIC}:"))));
        Ok(())
    }

    /// The config `from_vars` reads with the four URL files at a dummy URL, both listeners and `extra`.
    fn config_with(
        extra: &[(&str, &str)],
    ) -> Result<Result<ServeConfig, ServeError>, Box<dyn std::error::Error>> {
        use std::os::unix::fs::DirBuilderExt as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
        // dummy URL that is never connected to.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!(
            "platformd-serve-egress-{}-{nanos}",
            std::process::id()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let url = dir.join("url");
        let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
            let url = url.display().to_string();
            ServeConfig::from_vars(|name| match name {
                APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                    Some(url.clone())
                }
                LISTEN_PUBLIC | LISTEN_OPS => Some("127.0.0.1:0".to_owned()),
                _ => extra
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| (*v).to_owned()),
            })
        });
        std::fs::remove_dir_all(&dir)?;
        Ok(read?)
    }

    #[tokio::test]
    async fn the_sign_in_routes_get_the_outbound_oidc_client()
    -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_platform_identity::oidc_sign_in::{OidcClient as _, OidcClientError};
        use krishiv_platform_outbound::{EGRESS_CELL_RANGES, EGRESS_PRIVATE_HOSTS};

        let unset = config_with(&[])??;
        assert_eq!(unset.egress, Egress::default());
        let config = config_with(&[
            (EGRESS_CELL_RANGES, "10.20.0.0/16"),
            (EGRESS_PRIVATE_HOSTS, "IdP.Corp.Example"),
        ])??;
        assert_eq!(config.egress.allow_private_hosts, ["idp.corp.example"]);
        let bad = config_with(&[(EGRESS_CELL_RANGES, "10.20.0.0")])?;
        assert!(
            matches!(&bad, Err(ServeError::Config(text)) if text.contains(EGRESS_CELL_RANGES)),
            "{bad:?}"
        );

        // The served client judges the address (a refusal, before any connection); the state's default
        // `NoOidcClient` would answer "cannot be reached" for every issuer instead.
        let client = oidc_client(&config, Arc::new(SystemClock))?;
        for issuer in [
            "https://127.0.0.1",
            "https://10.20.0.5",
            "http://idp.corp.example",
        ] {
            let answer = client.authorization_endpoint(issuer).await;
            assert!(
                matches!(answer, Err(OidcClientError::Refused(_))),
                "{issuer}: {answer:?}"
            );
        }

        // A secrets directory that does not exist is refused at start, naming the variable.
        use krishiv_platform_identity::secret_ref::SECRETS_DIR;
        let missing = config_with(&[(SECRETS_DIR, "/nonexistent/krishiv-oidc-secrets")])??;
        let refused = oidc_client(&missing, Arc::new(SystemClock));
        assert!(
            matches!(&refused, Err(ServeError::Config(text)) if text.contains(SECRETS_DIR)),
            "{:?}",
            refused.as_ref().err()
        );
        let present = config_with(&[(SECRETS_DIR, "/")])??;
        assert!(oidc_client(&present, Arc::new(SystemClock)).is_ok());
        Ok(())
    }
}

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve`: the store checks, the public and ops listeners and the housekeeping loop of one process.
//!
//! **Start order** ([`start`]): the OIDC client ([`oidc_client`]: a set
//! [`krishiv_platform_identity::secret_ref::SECRETS_DIR`] must be a directory), then
//! [`Store::verify`] (each pool's role, never a superuser or `BYPASSRLS` one), then
//! the schema's compatibility row ([`migrate::schema_compat`](krishiv_platform_store::migrate::schema_compat): this binary's [`RELEASE`] must be one the schema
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
//! first stage; a copy it was in the middle of is finished by the next run. The MCP's spooled tool calls are
//! sent once more after the listeners drained.
//!
//! **Outbox relay** ([`Relay`](krishiv_platform_store::outbox::relay::Relay)): every process runs one, and the one holding the lease gives the rows of the outbox
//! and of the record tables their positions; the others wait for the lease. Housekeeping removes only rows with a
//! position, so without a relay these tables would only grow. It stops with the first stage; rows written after
//! that get their positions from another process or the next start.
//!
//! **Caller address:** the public listener gives each request its TCP peer as `ConnectInfo<SocketAddr>` (the
//! sign-in records' `client_ip` and the per-peer sign-in limit read it). Behind reverse proxies,
//! [`PUBLIC_TRUSTED_PROXIES`] (and [`PUBLIC_FORWARDED_HEADER`]) set the forwarded-address rule
//! ([`krishiv_platform_api::forwarded`]), with [`PUBLIC_TRUSTED_NETWORKS`] required beside it (the networks the
//! proxies connect from); off by default, and the listener is not served behind a proxy without it.
//!
//! **Connections:** one replica opens up to 16 application, 8 + 8 cross-organization and position
//! connections (the `LISTEN`s of the operations, the housekeeping, the outbox relay, the compute
//! loop and the volumes' copy worker and, with a router domain, the router table hold up to 6 of
//! the cross-organization 8), and one housekeeping connection (the records partitions, at start
//! and in the hourly `records.partitions` work): 33. Size `max_connections` for that times the
//! replicas.
//!
//! **Sign-in and access:** the public router authenticates every request with identity's layer
//! ([`krishiv_platform_identity::authn::authenticate`]: a session cookie or a bearer token gives the
//! [`Caller`](krishiv_platform_api::Caller); none leaves the request without one, so a `Credential::Needs` route answers `401`) and decides
//! with [`PublicCheck`](crate::volume_access::PublicCheck): the access module's decision for a volume (roles, grants, teams, ownership) and its minimal
//! checker for every other kind ([`RoleCheck`], ID1-6a: organization admin and workspace roles). The
//! sign-in routes ([`krishiv_platform_identity::routes`]: setup link, setup, password, methods, OIDC) and the
//! caller's own profile, sessions and tokens ([`krishiv_platform_identity::own`]) are mounted, and so are the access
//! module's grant, `access:explain`, shared-with and role-binding routes, workspace and organization
//! ([`krishiv_platform_access::entries`]; grants resolve the workspace, governed tags, the catalog's securables
//! ([`crate::catalog_objects::with_catalog_objects`]), connections
//! ([`crate::connection_access::with_connections`]), storage credentials and external locations
//! ([`crate::storage_access::with_storage`]); a kind without a resolver is `404`). **The gate honours less
//! than these routes write:** they write and explain by the full decision, the gate reads memberships and roles, the
//! caller's own and those of the active teams it is in. So `USE` granted to a person who is not a member, and
//! `MANAGE` on the workspace given by a grant, have no effect on the gate until it decides with the full decision,
//! although `access:explain` says they hold. Volumes' files, the catalog's own routes and the Iceberg REST catalog decide each object by its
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

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use std::{fmt, io};

use axum::Router;
use axum::http::HeaderValue;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::operation::CancelRule;
use krishiv_platform_api::operation_routes::Operations;
use krishiv_platform_api::product_events::EventQueue;
use krishiv_platform_api::serve::{OpsProbe, bind_unix, ops_entries, ops_router};
use krishiv_platform_api::{FrameConfig, Metrics, RouteTable};
use krishiv_platform_catalog::samples::route::Samples;
use krishiv_platform_catalog::table_loads::route::TableLoads;
use krishiv_platform_catalog::trash::FolderPurge;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::compute_api::{ComputeApi, MemberAdmin};
use krishiv_platform_computes::local;
use krishiv_platform_computes::router_stream::Relay as RouterRelay;
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_computes::wake_route::WakeApi;
use krishiv_platform_ext::EventSink;
use krishiv_platform_identity::agent_sweep::SuspendedSessions;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_jobs::logs::RunLogs;
use krishiv_platform_mcp::spool::{DEFAULT_SHARE, Spool};
use krishiv_platform_outbound::Rules;
use krishiv_platform_outbound::resolve::SystemResolver;
use krishiv_platform_records::queries::Queries;
use krishiv_platform_records::serve::{IngestCounters, IngestService};
use krishiv_platform_store::migrate::Release;
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::records::partitions;
use krishiv_platform_store::{Store, StoreConfig, StoreError};
use krishiv_platform_types::clock::{Clock, SystemClock};
use tokio::net::{TcpListener, UnixListener};
use uuid::Uuid;

use crate::access_check::SessionAccess;
use crate::agent_sessions::MemberSessions;
use crate::compute_loop::Computes;
use crate::computes_mount::{self, RoleComputes};
use crate::config::CONSOLE_URL;
use crate::ext::Extensions;
use crate::install_authority::InstallAuthority;
use crate::job_loops::JobLoops;
use crate::managed::STORAGE_ROOT;
use crate::mcp_reads::StoreReads;
use crate::member_admin::InstallMembers;
use crate::mounts::{self, PublicState};
use crate::program_engine::{Assertions, ProgramEngine};
use crate::programs_tls::ProgramsTls;
use crate::result_shares::StatementShares;
use crate::root_key::RootKeys;
use crate::sandbox_loop::SandboxSettings;
use crate::seed_sealer::RootSeeds;
use crate::table_loads::{self, StatementLoads};
use crate::task_logs::VolumeLogs;
use crate::task_logs::retention::LogRetention;
use crate::view_lineage::ViewLineage;
use crate::volume_files::{self, Mounted, VolumeCopies, VolumeStore};
use crate::{compute_internal, mcp_mount, webhook_routes};

use events::product_events;
use parts::{
    api_routes, auth_api, catalog_routes, connection_routes, finished_api, folder_purges,
    job_routes, proposal_routes, with_console,
};
use sign_in::{rp_id, sign_in_host};
use storage::ManagedStorage;
use workspace::workspace_routes;

mod catalog;
mod config;
mod console;
mod error;
mod events;
mod jobs;
mod listeners;
mod parts;
mod probe;
mod programs;
mod reports;
mod routes;
mod run;
mod sign_in;
mod sizes;
mod storage;
mod workspace;

use crate::job_container::SandboxSlot;
use catalog::{branch_work, end_stopped_installs};
pub use config::{
    APP_URL_FILE, AUTHORITY_DIR, CONSOLE_DIR, CONTAINER_PUBLISHED_ON_LOOPBACK,
    HOUSEKEEPING_URL_FILE, INSTALL_ROOT_FILE, LISTEN_COMPUTE_INTERNAL, LISTEN_MAPPED_ADDRESS,
    LISTEN_NOT_IP, LISTEN_OPS, LISTEN_PROGRAMS, LISTEN_PROGRAMS_TLS, LISTEN_PROGRAMS_TLS_NAMES,
    LISTEN_PUBLIC, MCP_SPOOL_DIR, POSITION_URL_FILE, PROGRAMS_ROUTER_UID, PUBLIC_BIND_NEEDS_TLS,
    PUBLIC_FORWARDED_HEADER, PUBLIC_TRUSTED_NETWORKS, PUBLIC_TRUSTED_PROXIES, ROUTER_DOMAIN,
    RouterSettings, SAMPLES_DIR, ServeConfig, XORG_URL_FILE, check_compute_internal, database_url,
};
pub use console::CONSOLE_FILES;
pub use error::ServeError;
use jobs::{TaskOutlets, job_loops};
pub use listeners::{check_plain_listener, listen_loopback};
pub use probe::PROBE_TIMEOUT;
use probe::{Ready, read_compat, read_fold_version};
use programs::{PROGRAMS_SOCKET_MODE, RouterRoutes};
pub use routes::{public_entries, public_entries_with};
pub use sign_in::oidc_client;

/// Connections of the application pool.
const APP_CONNECTIONS: u32 = 16;
/// Connections of each cross-organization pool: the housekeeping loop's, the outbox relay's and the operations'
/// `LISTEN` hold one each for the life of the process; the jobs loops, once started here, hold two more.
const XORG_CONNECTIONS: u32 = 8;
/// How long a call waits for a pool's connection.
pub(crate) const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
/// The limit on each database step of [`start`] (a connect has none of its own: a host that does not answer would
/// hang the start without a message).
pub const START_STEP_TIMEOUT: Duration = Duration::from_secs(30);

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
    root_keys: Option<Arc<RootKeys>>,
    /// The product events' queue and where `run` writes it; `None` without a place to write.
    events: Option<(Arc<EventQueue>, Arc<dyn EventSink>)>,
    engine: Arc<dyn StatementEngine>,
    /// The compute loop's settings; `run` starts it only with an authority (checked by [`ServeConfig::from_vars`]).
    computes: Option<Computes>,
    /// The managed storage root's folder, for the members' catalogs ([`crate::compute_loop::catalog_wiring`]).
    storage_folder: Option<PathBuf>,
    /// The MCP's spooled tool calls and the router their delivery goes through.
    activity: Option<(Arc<Spool>, Router)>,
    /// Deletes the files of purged tables and volumes; `None` without a store for either.
    purge_files: Option<Arc<dyn FolderPurge>>,
    /// Where the compute loop puts the signer for the public listener's compute token route, the MCP clients' token
    /// route and the notebook tickets.
    signer: TokenSignerSlot,
    /// The sandbox manager's settings and clock; `run` starts it only with an authority.
    sandbox_manager: Option<(SandboxSettings, Arc<dyn Clock>)>,
    /// Where the started sandbox manager is put, for the job loops.
    sandbox_slot: SandboxSlot,
    /// The compute loop's part of `[admission]`.
    admission: Admission,
    /// The job scheduler's loops; `None` without the compute loop's settings and an authority.
    job_loops: Option<JobLoops>,
    /// The loop that finds out what the views read.
    view_lineage: ViewLineage,
    /// The pipelines whose deploys the sweep finishes.
    pipelines: krishiv_platform_pipelines::Pipelines,
    /// The task logs' route, whose open streams end when the copy stops.
    run_logs: RunLogs,
    /// The router table's streams, which end when the copy stops.
    router_relay: Option<Arc<RouterRelay>>,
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
    // Boxed: the start's future is large enough to overflow a thread's default stack in a caller's future.
    Box::pin(start_parts(config, ext)).await
}

/// What [`prepare`] builds before the routes are mounted.
struct Prepared {
    clock: Arc<dyn Clock>,
    store: Store,
    metrics: Arc<Metrics>,
    authority: Option<Arc<InstallAuthority>>,
    signer: TokenSignerSlot,
    assertions: Assertions,
    engine: Arc<dyn StatementEngine>,
    agent_sweep: Option<Arc<dyn Work>>,
    records: Arc<IngestCounters>,
    ready: Arc<Ready>,
    ops_router: Router,
    volumes: Option<VolumeStore>,
    with_loads: bool,
    operations: Operations,
    computes: ComputeApi,
    sandbox_manager: Option<(SandboxSettings, Arc<dyn Clock>)>,
    frame: FrameConfig,
    events: Option<events::ProductEvents>,
    auto_work: Vec<Arc<dyn Work>>,
    root_keys: Option<Arc<RootKeys>>,
}

/// The mounted routes and what [`finish`] still needs from mounting them.
struct Routed {
    router: krishiv_platform_api::ApiRouter<PublicState>,
    access: Arc<dyn krishiv_platform_api::access::AccessCheck>,
    public_state: PublicState,
    queries: Queries,
    view_lineage: ViewLineage,
    log_retention: Option<LogRetention>,
    job_loops: Option<JobLoops>,
    /// The job loops' sandbox runner slot, filled when the sandbox manager starts.
    sandbox_slot: SandboxSlot,
    run_logs: RunLogs,
    pipelines: krishiv_platform_pipelines::pipelines::Pipelines,
    bundle: Arc<dyn krishiv_platform_catalog::samples::install::SampleData>,
    storage_health: storage::StorageHealth,
    browse: krishiv_platform_catalog::api::browse::BrowseRoutes,
    iceberg_state: krishiv_platform_catalog::iceberg::routes::IcebergState,
    branch_work: Vec<Arc<dyn Work>>,
}

/// Builds the start in three stages. Each has its own stack frame: as one function, the locals held while the routes
/// were mounted overflowed a test thread's stack.
async fn start_parts(config: &ServeConfig, ext: &Extensions) -> Result<Started, ServeError> {
    let (prepared, public_table, auth, sandboxes) = Box::pin(prepare(config, ext)).await?;
    let routed = routes(config, ext, &prepared, public_table, auth, sandboxes)?;
    Box::pin(finish(config, ext, prepared, routed)).await
}

/// The settings' checks, the store and the services the routes use.
async fn prepare(
    config: &ServeConfig,
    ext: &Extensions,
) -> Result<
    (
        Box<Prepared>,
        RouteTable,
        krishiv_platform_identity::routes::AuthApi,
        krishiv_platform_sandboxes::sandbox_api::SandboxApi,
    ),
    ServeError,
> {
    // Before anything else, as `from_vars` does: a config built by hand is checked too.
    if let Some(addr) = config.compute_internal {
        check_compute_internal(addr)?;
    }
    Computes::check_access_check(config.computes.as_ref(), config.compute_internal.is_some())?;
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
        match authority.certificates().await {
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
    let root_keys = config
        .root_key
        .clone()
        .map(|files| Arc::new(RootKeys::new(store.clone(), files, Arc::clone(&metrics))));
    if let Some(root_keys) = &root_keys {
        root_keys.check().await?;
    }
    // The statement routes' and the housekeeping's engine: the program certificate once it exists, else no call.
    // The `platform` signer, set by the compute loop, for compute tokens and for act-as assertions (their issuer: below).
    let signer = TokenSignerSlot::default();
    let assertions = Assertions::new(signer.clone());
    let engine: Arc<dyn StatementEngine> =
        Arc::new(ProgramEngine::new(authority.clone()).signing(assertions.clone()));
    // Without an install authority this process runs no members, so there are no sessions to end.
    let agent_sweep = authority.as_ref().map(|authority| {
        let sessions = MemberSessions::new(Arc::clone(authority), Arc::clone(&metrics));
        Arc::new(SuspendedSessions::new(Arc::new(sessions))) as Arc<dyn Work>
    });

    let records = Arc::new(IngestCounters::default());
    let ready = Arc::new(Ready {
        serving: AtomicBool::new(false),
        store: store.clone(),
        metrics: Arc::clone(&metrics),
        records: Arc::clone(&records),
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
    // With no backend configured a compute is still made for `local`, and stays stopped.
    let backend = config
        .computes
        .as_ref()
        .map_or(local::KIND, Computes::backend);
    let with_loads =
        backend == local::KIND && volumes.as_ref().is_some_and(VolumeStore::has_folder);
    if !with_loads {
        table_loads::leave_out(&mut entries);
    }
    let public_table = RouteTable::new(entries).map_err(ServeError::Table)?;
    // `workspace.create` and a sandbox's stop are not registered: the housekeeping loop's runner (see `Started::run`)
    // and the sandbox manager end them.
    let operations = Operations::new(store.clone())
        .kind(
            krishiv_platform_catalog::table_loads::KIND,
            CancelRule::Never,
        )
        .listen()
        .await;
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
    let sandboxes = crate::sandboxes_mount::api(&store, Arc::clone(&clock));
    computes.metrics = Arc::clone(&metrics);
    computes.engine = authority
        .clone()
        .map(|authority| Arc::new(InstallMembers::new(authority)) as Arc<dyn MemberAdmin>);
    let sandbox_manager = config
        .sandboxes
        .clone()
        .map(|settings| (settings, Arc::clone(&clock)));
    // Setup's redeem also makes the compute `default` (I12).
    let auth = auth_api(config, &store, &computes, &clock, &signer, oidc)?;
    // Authenticator app seeds are sealed by the secrets store; without a root key those routes answer `503`.
    let auth = match &root_keys {
        Some(root_keys) => auth.with_seed_sealer(Arc::new(RootSeeds(Arc::clone(root_keys)))),
        None => auth,
    };
    let frame = FrameConfig {
        allowed_origins: vec![HeaderValue::from_str(&config.console_url).map_err(|e| {
            ServeError::Config(format!("{CONSOLE_URL} `{}`: {e}", config.console_url))
        })?],
        metrics: Arc::clone(&metrics),
        ..FrameConfig::default()
    };
    let events = product_events(config, ext, &store, &metrics).await?;
    // Plain functions from here on (`parts`): what they move stays off this future's stack frame, which every start
    // pays for.
    let prepared = Box::new(Prepared {
        clock,
        store,
        metrics,
        authority,
        signer,
        assertions,
        engine,
        agent_sweep,
        records,
        ready,
        ops_router,
        volumes,
        with_loads,
        operations,
        computes,
        sandbox_manager,
        frame,
        events,
        auto_work,
        root_keys,
    });
    Ok((prepared, public_table, auth, sandboxes))
}

/// Mounts the public routes.
fn routes(
    config: &ServeConfig,
    ext: &Extensions,
    prepared: &Prepared,
    public_table: RouteTable,
    auth: krishiv_platform_identity::routes::AuthApi,
    sandboxes: krishiv_platform_sandboxes::sandbox_api::SandboxApi,
) -> Result<Box<Routed>, ServeError> {
    let Prepared {
        clock,
        store,
        metrics,
        authority,
        signer,
        engine,
        volumes,
        computes,
        events,
        ..
    } = prepared;
    let recorder = events.as_ref().map(|(events, ..)| Arc::clone(events));
    let (router, access) = api_routes(
        public_table,
        &auth,
        store,
        clock,
        config.limits,
        recorder,
        ext,
    )?;
    // The sandbox routes: one's own sandboxes, and every one of a workspace for its admin (see `sandboxes_mount`).
    let router = krishiv_platform_sandboxes::sandbox_api::mount(router)?;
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
        sandboxes,
        Arc::clone(engine),
        webhooks,
    );
    // A dashboard's run and an alert's evaluation start their statements as the statement routes do.
    let statements = Arc::new(public_state.statements());
    // The views' lineage asks the engine for plans the same way ([`view_lineage`]).
    let view_lineage = ViewLineage::over(store, &statements, clock);
    let router = workspace_routes(router, store, &queries, signer, statements)?;
    let task_logs = VolumeLogs::open(store, volumes.as_ref());
    let log_retention = LogRetention::new(store, volumes.as_ref(), config.jobs.log_retention_days);
    let sandbox_slot = SandboxSlot::default();
    // Runs need the job loops, so an installation without the compute loop has none.
    let engine_calls = config.computes.as_ref().and(computes.engine.as_ref());
    let pipelines =
        crate::pipelines_mount::pipelines(store, config.storage_root.as_ref(), engine_calls);
    let job_loops = job_loops(
        store,
        config.computes.as_ref().and(authority.as_ref()),
        computes,
        clock,
        metrics,
        TaskOutlets {
            config,
            logs: task_logs.clone(),
            sandboxes: &sandbox_slot,
        },
        &pipelines,
    );
    let (router, run_logs) = job_routes(router, store, metrics, task_logs)?;
    let router = krishiv_platform_pipelines::mount(router, &pipelines)?;
    let ManagedStorage {
        commits,
        bundle,
        health: storage_health,
    } = ManagedStorage::open(config, store)?;
    let browse = crate::trash::browse_routes(store.clone(), Arc::clone(&commits));
    let iceberg_state = mounts::iceberg_state(store.clone(), commits);
    let branch_work = branch_work(&iceberg_state);
    Ok(Box::new(Routed {
        router,
        access,
        public_state,
        queries,
        view_lineage,
        log_retention,
        job_loops,
        sandbox_slot,
        run_logs,
        pipelines,
        bundle,
        storage_health,
        browse,
        iceberg_state,
        branch_work,
    }))
}

/// Mounts the rest, binds the listeners and collects what runs.
async fn finish(
    config: &ServeConfig,
    ext: &Extensions,
    prepared: Box<Prepared>,
    routed: Box<Routed>,
) -> Result<Started, ServeError> {
    let Prepared {
        clock,
        store,
        metrics,
        authority,
        signer,
        assertions,
        engine,
        agent_sweep,
        records,
        ready,
        ops_router,
        volumes,
        with_loads,
        operations,
        computes,
        sandbox_manager,
        frame,
        events,
        auto_work,
        root_keys,
    } = *prepared;
    let Routed {
        router,
        access,
        public_state,
        queries,
        view_lineage,
        log_retention,
        job_loops,
        sandbox_slot,
        run_logs,
        pipelines,
        bundle,
        storage_health,
        browse,
        iceberg_state,
        branch_work,
    } = *routed;
    end_stopped_installs(&store).await?;
    let samples = Samples::new(iceberg_state.clone(), bundle);
    let (purge_files, temporary_files) =
        folder_purges(config, storage_health.kept_root.as_ref(), volumes.as_ref());
    let router = catalog_routes(
        router,
        config,
        &store,
        storage_health,
        authority.as_ref(),
        &samples,
        &browse,
    )?;
    let (router, copies, contents) = match volumes {
        Some(volumes) => {
            log("volumes", &format!("files on {volumes}"));
            let statements = Arc::new(StatementShares::new(public_state.statements()));
            let Mounted {
                router,
                copies,
                sources,
                contents,
            } = Box::pin(volumes.mount(router, &store, statements)).await?;
            let router = match sources.filter(|_| with_loads) {
                Some(files) => {
                    let runner = StatementLoads::new(public_state.statements(), store.clone());
                    let loads =
                        TableLoads::new(iceberg_state.clone(), files, Arc::new(runner), access);
                    table_loads::mount(router, &loads).await?
                }
                None => router,
            };
            (router, Some(copies), Some(contents))
        }
        None => {
            log(
                "volumes",
                &format!(
                    "no files routes ({} and {STORAGE_ROOT} unset)",
                    crate::object_store::URL
                ),
            );
            (router, None, None)
        }
    };
    let (router, context) = proposal_routes(router, &store, &iceberg_state)?;
    let router = connection_routes(router, config, &store)?;
    let mcp_reads = Arc::new(StoreReads::new(
        computes,
        queries,
        context,
        pipelines.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        browse.clone(),
    ));
    let public_router = finished_api(
        router,
        &operations,
        &iceberg_state,
        public_state,
        frame.clone(),
    )?;
    let keys = PlatformKeys::new();
    let install_id = install_id(&store).await?;
    let mut relay_notebooks = crate::notebooks_mount::notebooks(&store, signer.clone());
    if let Some(contents) = contents {
        relay_notebooks = relay_notebooks.with_contents(contents);
    }
    // Boxed: its future would otherwise add to this one's stack frame.
    let router_routes = Box::pin(start_router(config, &store, &metrics)).await?;
    // A plain function: the routers it assembles stay off this future's stack frame.
    let programs::Routers {
        socket: socket_routes,
        public: program_routes,
        tls: programs_tls_router,
    } = programs::routers(
        config,
        &store,
        &engine,
        mcp_reads.clone(),
        &metrics,
        install_id,
        authority.as_ref().map(|authority| authority.install_id()),
        router_routes.as_ref(),
        &relay_notebooks,
    )?;
    let spool = match &config.mcp_spool_dir {
        Some(dir) => {
            Some(Arc::new(Spool::open(dir, DEFAULT_SHARE).map_err(|e| {
                ServeError::Config(format!("{MCP_SPOOL_DIR}: {e}"))
            })?))
        }
        None => {
            log(
                "mcp",
                &format!("tool calls are not recorded ({MCP_SPOOL_DIR} unset)"),
            );
            None
        }
    };
    let public_router = match mcp_mount::router(
        &config.console_url,
        keys.clone(),
        store.clone(),
        clock,
        program_routes.clone(),
        frame,
        spool.clone(),
    ) {
        Some(mcp) => public_router.merge(mcp),
        None => public_router,
    };
    let public_router = with_console(config, public_router)?;

    // One records ingest for the members that post over HTTP and the collectors this process runs.
    let ingest = IngestService::new(store.clone(), records);
    let ops = bind(config.ops).await?;
    let public = bind(config.public).await?;
    let compute_internal = match config.compute_internal {
        Some(addr) => {
            let listener = bind(addr).await?;
            let bound = listener.local_addr().unwrap_or(addr);
            log("compute_internal", &bound.to_string());
            let parts = compute_internal::Parts {
                state: iceberg_state,
                access: SessionAccess::new(
                    store.clone(),
                    Arc::new(SystemClock),
                    authority.clone(),
                    Arc::clone(&metrics),
                ),
                ingest: &ingest,
                store: store.clone(),
                keys: keys.clone(),
                signer: signer.clone(),
                assertions: &assertions,
                metrics,
            };
            let router = compute_internal::router_at(bound, parts)?;
            Some((listener, router))
        }
        None => None,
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
            Some((listener, socket_routes, path.clone()))
        }
        None => None,
    };
    // The agents' sweep, auto's loop and the branches' housekeeping.
    let mut extra_work: Vec<Arc<dyn Work>> = agent_sweep.into_iter().chain(auto_work).collect();
    extra_work.extend(branch_work);
    extra_work.extend(temporary_files);
    extra_work.extend(log_retention.map(|work| Arc::new(work) as Arc<dyn Work>));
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
        root_keys,
        events: events.map(|(_, queue, sink)| (queue, sink)),
        engine,
        computes: config.computes.clone(),
        activity: spool.map(|spool| (spool, program_routes)),
        storage_folder: config
            .storage_root
            .as_ref()
            .and_then(|r| r.folder().map(std::path::Path::to_owned)),
        purge_files,
        signer,
        sandbox_manager,
        sandbox_slot,
        ingest,
        admission: config.admission,
        job_loops,
        view_lineage,
        pipelines,
        run_logs,
        router_relay: router_routes.map(|r| r.relay),
    })
}

/// The router's routes, when the router is configured: they are mounted on the program listeners.
async fn start_router(
    config: &ServeConfig,
    store: &Store,
    metrics: &Arc<Metrics>,
) -> Result<Option<RouterRoutes>, ServeError> {
    if config
        .router
        .as_ref()
        .is_some_and(|r| r.socket_uid.is_none())
        && config.programs_tls.is_none()
    {
        log(
            "router",
            &format!(
                "no router can reach its routes: no {PROGRAMS_ROUTER_UID} and no TLS listener"
            ),
        );
    }
    let Some(router) = &config.router else {
        return Ok(None);
    };
    let relay = RouterRelay::start(store.clone(), &router.domain)
        .await
        .map_err(ServeError::Store)?;
    Ok(Some(RouterRoutes {
        relay: Arc::new(relay),
        wake: WakeApi::new(
            store.clone(),
            Arc::new(RoleComputes::new(store.clone())),
            config.admission,
            Arc::clone(metrics),
        ),
    }))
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

async fn bind(addr: SocketAddr) -> Result<TcpListener, ServeError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind { addr, source })
}

/// One JSON line on standard error (the frame's error lines go there too, until observability's logger). `detail` is
/// written as it is: an error that can hold the database's words is logged by
/// [`log_error`](crate::log_text::log_error) instead.
pub(crate) fn log(event: &str, detail: &str) {
    use std::io::Write as _;
    let line = serde_json::json!({ "event": event, "detail": detail });
    // A log that cannot be written stops nothing.
    let _ = writeln!(io::stderr().lock(), "{line}");
}

#[cfg(test)]
mod tests {
    mod cases;
}

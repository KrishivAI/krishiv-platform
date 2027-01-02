// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve`: the store checks, the public and ops listeners and the housekeeping loop of one process.
//!
//! **Start order** ([`start`]): the OIDC client ([`oidc_client`]: a set
//! [`krishiv_platform_identity::secret_ref::SECRETS_DIR`] must be a directory), then
//! [`Store::verify`] (each pool's role, never a superuser or `BYPASSRLS` one), then
//! the schema's compatibility row ([`migrate::schema_compat`](krishiv_platform_store::migrate::schema_compat): this binary's [`RELEASE`] must be one the schema
//! admits), then [`partitions::ensure`](krishiv_platform_store::records::partitions::ensure) on the housekeeping role's connection, then the install authority is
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
//! **Connections:** one replica opens up to 16 application, 17 + 17 cross-organization and position
//! connections (the `LISTEN`s of the operations, the housekeeping, the outbox relay, the compute
//! loop, the volumes' copy worker, the job scheduler's two loops, with a root key the webhook sender
//! and, with a router domain, the router table hold up to 9 of the cross-organization 17), one
//! housekeeping connection (the records partitions, at start and in the hourly `records.partitions`
//! work) and, outside the pools, one for the lock of the webhook sender: 52. Each pipeline that is
//! being deployed holds one more meanwhile. Size `max_connections` for that times the replicas.
//!
//! **Sign-in and access:** the public router authenticates every request with identity's layer
//! ([`krishiv_platform_identity::authn::authenticate`]: a session cookie or a bearer token gives the
//! [`Caller`](krishiv_platform_api::Caller); none leaves the request without one, so a `Credential::Needs` route answers `401`) and decides
//! with [`PublicCheck`](crate::volume_access::PublicCheck): the access module's decision for a volume (roles, grants, teams, ownership) and its minimal
//! checker for every other kind ([`RoleCheck`](krishiv_platform_access::decide::RoleCheck), ID1-6a: organization admin and workspace roles). The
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
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::HeaderValue;
use krishiv_platform_api::operation::CancelRule;
use krishiv_platform_api::operation_routes::Operations;
use krishiv_platform_api::{FrameConfig, Metrics, RouteTable};
use krishiv_platform_catalog::connections::external::External;
use krishiv_platform_catalog::samples::route::Samples;
use krishiv_platform_computes::compute_api::{ComputeApi, MemberAdmin};
use krishiv_platform_computes::local;
use krishiv_platform_computes::router_stream::Relay as RouterRelay;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_computes::wake_route::WakeApi;
use krishiv_platform_dashboards::alert_mails::AlertMails;
use krishiv_platform_identity::agent_sweep::SuspendedSessions;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::org_mail::{OrgMailer, PasswordSealer};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_jobs::logs::RunLogs;
use krishiv_platform_jobs::task_log::LogStore;
use krishiv_platform_mail::Sender;
use krishiv_platform_outbound::{Http, Rules};
use krishiv_platform_records::queries::Queries;
use krishiv_platform_records::serve::{IngestCounters, IngestService};
use krishiv_platform_sandboxes::seams::Results;
use krishiv_platform_store::migrate::Release;
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::{Clock, SystemClock};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::access_check::SessionAccess;
use crate::agent_sessions::MemberSessions;
use crate::alert_mail::AlertMailOut;
use crate::compute_internal;
use crate::compute_loop::Computes;
use crate::computes_mount::RoleComputes;
use crate::config::CONSOLE_URL;
use crate::connection_secrets::RootConnectionSecrets;
use crate::ext::Extensions;
use crate::install_authority::InstallAuthority;
use crate::job_container::SandboxSlot;
use crate::job_loops::JobLoops;
use crate::mail_sealer::RootMailPasswords;
use crate::member_admin::InstallMembers;
use crate::mounts::{self, PublicState};
use crate::pipeline_checks::ComputeChecks;
use crate::program_engine::{Assertions, ProgramEngine};
use crate::result_shares::StatementShares;
use crate::root_key::RootKeys;
use crate::sandbox_loop::{SandboxSettings, Setup};
use crate::secret_vault::RootVault;
use crate::seed_sealer::RootSeeds;
use crate::table_loads;
use crate::task_logs::VolumeLogs;
use crate::task_logs::retention::LogRetention;
use crate::view_lineage::ViewLineage;
use crate::volume_files::{self, VolumeStore};

use events::product_events;
use features::mcp::{McpParts, McpRoutes};
use open::{
    files_routes, open_authority, open_compute_internal, open_programs_socket, open_programs_tls,
    open_store, ops_routes,
};
use parts::{api_routes, auth_api, catalog_routes, finished_api, folder_purges, with_console};
use sign_in::{rp_id, sign_in_host};
use storage::ManagedStorage;
use workspace::workspace_routes;

mod catalog;
mod config;
mod console;
mod error;
mod events;
mod features;
mod jobs;
mod listeners;
mod open;
mod parts;
mod probe;
mod programs;
mod reports;
mod routes;
mod run;
mod sign_in;
mod sizes;
mod started;
mod storage;
mod workspace;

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
use probe::Ready;
use programs::RouterRoutes;
pub use routes::{public_entries, public_entries_with};
pub use sign_in::oidc_client;
pub use started::Started;

/// Connections of the application pool.
const APP_CONNECTIONS: u32 = 16;
/// Connections of each cross-organization pool. With every loop on, nine `LISTEN`s hold one each for the life of the
/// process (the module documentation names them). The rest must be enough for the loops' transactions: a pool that
/// the listeners fill lets no loop work again. A new listener raises this number with it.
pub const XORG_CONNECTIONS: u32 = 17;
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
    sizes: SizeList,
    alert_mails: AlertMails,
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
    run_logs: RunLogs,
    pipelines: krishiv_platform_pipelines::pipelines::Pipelines,
    bundle: Arc<dyn krishiv_platform_catalog::samples::install::SampleData>,
    storage_health: storage::StorageHealth,
    browse: krishiv_platform_catalog::api::browse::BrowseRoutes,
    iceberg_state: krishiv_platform_catalog::iceberg::routes::IcebergState,
    branch_work: Vec<Arc<dyn Work>>,
    alert_work: Vec<Arc<dyn Work>>,
    ingest: IngestService,
    /// The job loops' sandbox runner slot, filled when the sandbox manager starts.
    sandbox_slot: SandboxSlot,
    /// Where the sandbox manager keeps the files of tasks.
    task_results: Option<Arc<dyn Results>>,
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
    // Boxed, as every awaited part here: its future would otherwise add to this one's stack frame.
    let store = Box::pin(open_store(config)).await?;
    // One registry: the public, ops and program-internal frames and the install authority count into it, `/metrics` renders it.
    let metrics = Arc::new(Metrics::new());
    let authority = Box::pin(open_authority(config, &store, &metrics)).await?;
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
    let (ready, ops_router) = ops_routes(&store, &metrics, &records)?;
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
        .kind(
            krishiv_platform_catalog::connections::tasks::TEST,
            CancelRule::Never,
        )
        .listen()
        .await;
    // The one size list of the process, with the settings file's rates on it.
    let sizes = config
        .compute
        .size_list()
        .map_err(|e| ServeError::Config(format!("[compute] {e}")))?;
    let rules = parts::compute_rules(
        backend,
        config.computes.as_ref(),
        config.admission,
        sizes.clone(),
    )?;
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
    // An organization's emails go to its own mail server, under the same address policy as the OIDC client's calls.
    let mailer = OrgMailer::new(
        Sender::new(Rules {
            egress: config.egress.clone(),
            http: Http::Never,
        }),
        root_keys.as_ref().map(|root_keys| {
            Arc::new(RootMailPasswords(Arc::clone(root_keys))) as Arc<dyn PasswordSealer>
        }),
        config.mail.daily_limit,
    );
    let alert_mails = AlertMails::new(
        store.clone(),
        Arc::new(AlertMailOut::new(store.clone(), &mailer)),
        &config.console_url,
        Arc::clone(&metrics),
    );
    let auth = auth.with_mailer(mailer);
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
        sizes,
        alert_mails,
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
        records,
        sizes,
        root_keys,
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
    let router = features::computes::mount_sandboxes(router)?;
    // The query history (J6-D, AU-T3): a caller's own queries, and every query of a workspace for its admin.
    let queries = Queries::new(
        store.clone(),
        Arc::new(mounts::AdminManaged::new(store.clone())),
    );
    let webhooks = features::webhooks::state(config, store, root_keys.as_ref());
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
    // One records ingest for the members that post over HTTP, the collectors this process runs and the engines of
    // registered computes.
    let (router, ingest) = parts::records_ingest(router, store, Arc::clone(records))?;
    // The views' lineage asks the engine for plans the same way ([`view_lineage`]).
    let view_lineage = ViewLineage::over(store, &statements, clock);
    let checks = ComputeChecks::over(store, &statements, clock);
    let alert_work = features::dashboards::alert_work(store, &statements, metrics);
    let router = workspace_routes(router, store, &queries, signer, statements, sizes)?;
    let task_logs = VolumeLogs::open(store, volumes.as_ref());
    let log_retention = LogRetention::new(store, volumes.as_ref(), config.jobs.log_retention_days);
    let ManagedStorage {
        commits,
        bundle,
        health: storage_health,
    } = ManagedStorage::open(config, store)?;
    let browse = crate::trash::browse_routes(store.clone(), Arc::clone(&commits));
    let browse = match root_keys {
        Some(root_keys) => browse.with_vault(Arc::new(RootVault(Arc::clone(root_keys)))),
        None => browse,
    };
    let iceberg_state = mounts::iceberg_state(store.clone(), commits);
    let branch_work = branch_work(&iceberg_state);
    // Runs need the job loops, so an installation without the compute loop has none.
    let engine_calls = config.computes.as_ref().and(computes.engine.as_ref());
    let pipelines =
        crate::pipelines_mount::pipelines(store, config.storage_root.as_ref(), engine_calls)
            .with_checker(Arc::new(checks));
    let engine_authority = config.computes.as_ref().and(authority.as_ref());
    let pipelines = match engine_authority {
        Some(authority) => {
            crate::pipelines_mount::with_engine(pipelines, store, clock, authority, &iceberg_state)
        }
        None => pipelines,
    };
    let sandbox_slot = SandboxSlot::default();
    let task_results = task_logs.clone().map(|logs| logs as Arc<dyn Results>);
    let task_logs = task_logs.map(|logs| logs as Arc<dyn LogStore>);
    let job_loops = job_loops(
        store,
        engine_authority,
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
    let (router, run_logs) = features::jobs::mount(router, store, metrics, task_logs, sizes)?;
    let router = features::jobs::mount_pipelines(router, &pipelines)?;
    Ok(Box::new(Routed {
        router,
        access,
        public_state,
        queries,
        view_lineage,
        log_retention,
        job_loops,
        run_logs,
        pipelines,
        bundle,
        storage_health,
        browse,
        iceberg_state,
        branch_work,
        alert_work,
        ingest,
        sandbox_slot,
        task_results,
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
        records: _,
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
        sizes,
        alert_mails,
        ..
    } = *prepared;
    let Routed {
        router,
        access,
        public_state,
        queries,
        view_lineage,
        log_retention,
        job_loops,
        run_logs,
        pipelines,
        bundle,
        storage_health,
        browse,
        iceberg_state,
        branch_work,
        alert_work,
        ingest,
        sandbox_slot,
        task_results,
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
    let loads = with_loads.then(|| (public_state.statements(), iceberg_state.clone(), access));
    let shares = Arc::new(StatementShares::new(public_state.statements()));
    let (router, copies, contents) =
        Box::pin(files_routes(router, &store, volumes, shares, loads)).await?;
    let (router, context) = features::proposals::mount(router, &store, &iceberg_state)?;
    let router = features::connections::mount(router, config, &store, root_keys.clone())?;
    let mcp_reads = features::mcp::reads(
        &store,
        computes,
        queries,
        context,
        pipelines.clone(),
        browse.clone(),
    );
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
    let external = External::new(
        store.clone(),
        Arc::new(RootConnectionSecrets::new(root_keys.clone())),
    )
    .with_listings(browse.listings());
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
        &external,
    )?;
    let McpRoutes {
        public_router,
        spool,
    } = features::mcp::routes(
        public_router,
        McpParts {
            config,
            store: &store,
            program_routes: program_routes.clone(),
            keys: keys.clone(),
            clock,
            frame,
        },
    )?;
    let public_router = with_console(config, public_router)?;

    let ops = bind(config.ops).await?;
    let public = bind(config.public).await?;
    let compute_internal = Box::pin(open_compute_internal(
        config,
        compute_internal::Parts {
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
        },
    ))
    .await?;
    let programs_tls = Box::pin(open_programs_tls(config, programs_tls_router)).await?;
    let programs = open_programs_socket(config, &socket_routes)?;
    // The agents' sweep, auto's loop and the branches' housekeeping.
    let mut extra_work: Vec<Arc<dyn Work>> = agent_sweep.into_iter().chain(auto_work).collect();
    extra_work.extend(branch_work);
    extra_work.extend(alert_work);
    extra_work.extend(temporary_files);
    extra_work.extend(log_retention.map(|work| Arc::new(work) as Arc<dyn Work>));
    extra_work.extend(ext.tenancy.work(&store));
    extra_work.push(Arc::new(features::jobs::project_apply(&store)));
    let webhooks = features::webhooks::sender(config, &store, root_keys.as_ref())?;
    Ok(Started {
        webhooks,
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
        sandbox_manager: sandbox_manager.map(|(settings, clock)| Setup {
            settings,
            clock,
            results: task_results,
        }),
        ingest,
        admission: config.admission,
        sizes,
        job_loops,
        view_lineage,
        alert_mails,
        pipelines,
        run_logs,
        router_relay: router_routes.map(|r| r.relay),
        external,
        root_keys,
        sandbox_slot,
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

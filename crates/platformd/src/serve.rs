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
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::console::ConsoleError;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::product_events::EventQueue;
use krishiv_platform_api::serve::{OpsProbe, bind_unix, ops_entries, ops_router};
use krishiv_platform_api::{
    ApiRouter, FrameConfig, Listener, Metrics, MountError, Protocol, RouteProblem, RouteTable,
};
use krishiv_platform_catalog::FoldVersionError;
use krishiv_platform_catalog::iceberg::routes::{
    BODY_LIMIT as ICEBERG_BODY_LIMIT, DEADLINE as ICEBERG_DEADLINE, ROOT as ICEBERG_ROOT,
    frame_error,
};
use krishiv_platform_catalog::samples::route::{Samples, mount_samples};
use krishiv_platform_catalog::samples::sweep::SweepError;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::compute_api::{ComputeApi, MemberAdmin};
use krishiv_platform_computes::local;
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_ext::EventSink;
use krishiv_platform_identity::agent_sweep::SuspendedSessions;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::authority::AuthorityError;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_jobs::logs::RunLogs;
use krishiv_platform_outbound::Rules;
use krishiv_platform_outbound::resolve::SystemResolver;
use krishiv_platform_records::queries::Queries;
use krishiv_platform_records::serve::IngestService;
use krishiv_platform_store::migrate::{Release, SchemaCompat};
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::records::partitions;
use krishiv_platform_store::{Store, StoreConfig, StoreError};
use krishiv_platform_types::clock::{Clock, SystemClock};
use tokio::net::{TcpListener, UnixListener};

use crate::access_check::SessionAccess;
use crate::access_mount::access_routes;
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
use crate::task_logs::VolumeLogs;
use crate::task_logs::retention::LogRetention;
use crate::volume_access::PublicCheck;
use crate::volume_files::{self, VolumeCopies, VolumeStore};
use crate::{compute_internal, flag_routes, mcp_mount, webhook_routes};

use console::console_routes;
use events::product_events;
use health::health_routes;
use routes::identity_routes;
use sign_in::auth_api;
use workspace::workspace_routes;

mod catalog;
mod config;
mod console;
mod events;
mod health;
mod jobs;
mod listeners;
mod probe;
mod programs;
mod reports;
mod routes;
mod run;
mod sign_in;
mod workspace;

use catalog::{
    Managed, branch_work, context_routes, end_stopped_installs, managed_storage, object_routes,
};
pub use config::{
    APP_URL_FILE, AUTHORITY_DIR, CONSOLE_DIR, CONTAINER_PUBLISHED_ON_LOOPBACK,
    HOUSEKEEPING_URL_FILE, LISTEN_COMPUTE_INTERNAL, LISTEN_MAPPED_ADDRESS, LISTEN_NOT_IP,
    LISTEN_OPS, LISTEN_PROGRAMS, LISTEN_PUBLIC, POSITION_URL_FILE, PUBLIC_BIND_NEEDS_TLS,
    PUBLIC_FORWARDED_HEADER, PUBLIC_TRUSTED_NETWORKS, PUBLIC_TRUSTED_PROXIES, SAMPLES_DIR,
    ServeConfig, XORG_URL_FILE, check_compute_internal, database_url,
};
pub use console::CONSOLE_FILES;
use jobs::{job_loops, job_routes};
pub use listeners::{check_plain_listener, listen_loopback};
pub use probe::PROBE_TIMEOUT;
use probe::{Ready, read_compat, read_fold_version};
use programs::{PROGRAMS_SOCKET_MODE, programs_router};
pub use routes::{public_entries, public_entries_with};
pub use sign_in::oidc_client;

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
    ops_router: Router,
    pub(crate) public_router: Router,
    ready: Arc<Ready>,
    extra_work: Vec<Arc<dyn Work>>,
    /// The worker that copies and clears the volumes' files; `None` without a store for them.
    copies: Option<VolumeCopies>,
    authority: Option<Arc<InstallAuthority>>,
    /// The product events' queue and where `run` writes it; `None` without a place to write.
    events: Option<(Arc<EventQueue>, Arc<dyn EventSink>)>,
    engine: Arc<dyn StatementEngine>,
    /// The compute loop's settings; `run` starts it only with an authority (checked by [`ServeConfig::from_vars`]).
    computes: Option<Computes>,
    /// The managed storage root's folder, for the members' catalogs ([`crate::compute_loop::catalog_wiring`]).
    storage_folder: Option<PathBuf>,
    /// Where the compute loop puts the signer for the public listener's compute token route, the MCP clients' token
    /// route and the notebook tickets.
    signer: TokenSignerSlot,
    /// The compute loop's part of `[admission]`.
    admission: Admission,
    /// The job scheduler's loops; `None` without the compute loop's settings and an authority.
    job_loops: Option<JobLoops>,
    /// The task logs' route, whose open streams end when the copy stops.
    run_logs: RunLogs,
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

async fn start_parts(config: &ServeConfig, ext: &Extensions) -> Result<Started, ServeError> {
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
    computes.metrics = Arc::clone(&metrics);
    computes.engine = authority
        .clone()
        .map(|authority| Arc::new(InstallMembers::new(authority)) as Arc<dyn MemberAdmin>);
    let auth = auth_api(config, &store, &clock, &computes, &signer, oidc)?;
    let frame = FrameConfig {
        allowed_origins: vec![HeaderValue::from_str(&config.console_url).map_err(|e| {
            ServeError::Config(format!("{CONSOLE_URL} `{}`: {e}", config.console_url))
        })?],
        metrics: Arc::clone(&metrics),
        ..FrameConfig::default()
    };
    let events = product_events(config, ext, &store, &metrics).await?;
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
        // Before the mounts: only what is mounted after it is recorded.
        .events(events.as_ref().map(|(events, ..)| Arc::clone(events)))
        .mount_version()?
        .mount_audit_actions()?
        .mount_product_events()?;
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
    let task_logs = VolumeLogs::open(&store, volumes.as_ref());
    let log_retention = LogRetention::new(&store, volumes.as_ref(), config.jobs.log_retention_days);
    let job_loops = job_loops(
        config,
        &store,
        authority.as_ref(),
        &computes,
        &clock,
        &metrics,
        task_logs.clone(),
    );
    let (router, run_logs) = job_routes(router, &store, &metrics, task_logs)?;
    // The Iceberg routes inside the frame under their own root (see `mounts`): their errors keep the protocol's
    // body, the root takes a bearer credential only, and a commit's own time limits fit in its deadline.
    let Managed {
        kept_root,
        commits,
        bundle,
    } = managed_storage(config)?;
    let browse = crate::trash::browse_routes(store.clone(), Arc::clone(&commits));
    let iceberg_state = mounts::iceberg_state(store.clone(), commits);
    let branch_work = branch_work(&iceberg_state);
    end_stopped_installs(&store).await?;
    let samples = Samples::new(iceberg_state.clone(), bundle);
    let router = mount_samples(router, &samples)?;
    let router = health_routes(router, config, &store, kept_root, authority.as_ref())?;
    let router = object_routes(router, &store, &browse)?;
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
    let (router, context) = context_routes(router, &store, &iceberg_state)?;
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
    let exchange_metrics = Arc::clone(&metrics);
    let programs_router = programs_router(&store, Arc::clone(&engine), mcp_reads, metrics).await?;
    let public_router = match mcp_mount::router(
        &config.console_url,
        keys.clone(),
        store.clone(),
        clock,
        programs_router.clone(),
        frame,
    ) {
        Some(mcp) => public_router.merge(mcp),
        None => public_router,
    };
    let public_router = console_routes(config, public_router)?;
    // Outermost, so the console's answers see the same caller address as the API's.
    let public_router = match config.forwarded.clone() {
        Some(rule) => rule.apply(public_router),
        None => public_router,
    };

    // One records ingest for the members that post over HTTP and the collectors this process runs.
    let ingest = IngestService::new(store.clone(), Arc::default());
    let ops = bind(config.ops).await?;
    let public = bind(config.public).await?;
    let compute_internal = match config.compute_internal {
        Some(addr) => {
            let listener = bind(addr).await?;
            let bound = listener.local_addr().unwrap_or(addr);
            log("compute_internal", &bound.to_string());
            let parts = compute_internal::Parts {
                state: iceberg_state,
                access: SessionAccess::new(store.clone(), Arc::new(SystemClock), authority.clone()),
                ingest: &ingest,
                store: store.clone(),
                keys: keys.clone(),
                signer: signer.clone(),
                assertions: &assertions,
                metrics: exchange_metrics,
            };
            let router = compute_internal::router_at(bound, parts)?;
            Some((listener, router))
        }
        None => None,
    };
    let programs = match &config.programs_socket {
        Some(path) => {
            let listener =
                bind_unix(path, PROGRAMS_SOCKET_MODE).map_err(|source| ServeError::BindSocket {
                    path: path.clone(),
                    source,
                })?;
            log("programs_socket", &path.display().to_string());
            Some((listener, programs_router, path.clone()))
        }
        None => None,
    };
    // The agents' sweep, auto's loop and the branches' housekeeping.
    let mut extra_work: Vec<Arc<dyn Work>> = agent_sweep.into_iter().chain(auto_work).collect();
    extra_work.extend(branch_work);
    extra_work.extend(log_retention.map(|work| Arc::new(work) as Arc<dyn Work>));
    extra_work.extend(ext.tenancy.work(&store));
    Ok(Started {
        store,
        ops,
        public,
        programs,
        compute_internal,
        keys,
        ops_router,
        public_router,
        ready,
        extra_work,
        copies,
        authority,
        events: events.map(|(_, queue, sink)| (queue, sink)),
        engine,
        computes: config.computes.clone(),
        storage_folder: config.storage_root.as_ref().map(|r| r.folder().to_owned()),
        signer,
        ingest,
        admission: config.admission,
        job_loops,
        run_logs,
    })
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

// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the start opens: the store, the install authority, the files' store, the MCP spool and the listeners.
//!
//! Each is a function of its own, called in the start's order, so that what it builds is not on the stack frame of the
//! start's future, which lies under every call the start makes (see [`super::parts`]). The start boxes the futures.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use axum::Router;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::serve::{OpsProbe, bind_unix, ops_entries, ops_router};
use krishiv_platform_api::{ApiRouter, FrameConfig, Metrics, RouteTable};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::result_shares::source::ShareSource;
use krishiv_platform_catalog::table_loads::ingest::Ingest;
use krishiv_platform_catalog::table_loads::route::TableLoads;
use krishiv_platform_computes::statement_api::StatementApi;
use krishiv_platform_jobs::ingest_task::VolumeLoads;
use krishiv_platform_mcp::spool::{DEFAULT_SHARE, Spool};
use krishiv_platform_notebooks::seams::Contents;
use krishiv_platform_records::serve::IngestCounters;
use krishiv_platform_store::records::partitions;
use krishiv_platform_store::{Store, StoreConfig};
use tokio::net::{TcpListener, UnixListener};

use super::probe::{Ready, read_compat, read_fold_version};
use super::programs::PROGRAMS_SOCKET_MODE;
use super::{
    ACQUIRE_TIMEOUT, APP_CONNECTIONS, MCP_SPOOL_DIR, RELEASE, ServeConfig, ServeError,
    XORG_CONNECTIONS, bind, log, step,
};
use crate::compute_internal;
use crate::install_authority::InstallAuthority;
use crate::job_ingest::JobIngest;
use crate::job_volumes::JobVolumes;
use crate::managed::STORAGE_ROOT;
use crate::mounts::PublicState;
use crate::programs_tls::ProgramsTls;
use crate::table_loads::{self, StatementLoads};
use crate::volume_files::{Mounted, VolumeCopies, VolumeStore};

/// The store, once its roles, its schema and the records' partitions are as this release needs them.
pub(super) async fn open_store(config: &ServeConfig) -> Result<Store, ServeError> {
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
    Ok(store)
}

/// The install authority of the configured directory, its certificates read once; `None` without one.
pub(super) async fn open_authority(
    config: &ServeConfig,
    store: &Store,
    metrics: &Arc<Metrics>,
) -> Result<Option<Arc<InstallAuthority>>, ServeError> {
    let authority = config.authority_dir.as_ref().map(|dir| {
        Arc::new(
            InstallAuthority::new(store.clone(), dir.clone(), Arc::clone(metrics)).with_root_file(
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
    Ok(authority)
}

/// The readiness probe and the ops listener's routes over it.
pub(super) fn ops_routes(
    store: &Store,
    metrics: &Arc<Metrics>,
    records: &Arc<IngestCounters>,
) -> Result<(Arc<Ready>, Router), ServeError> {
    let ready = Arc::new(Ready {
        serving: AtomicBool::new(false),
        store: store.clone(),
        metrics: Arc::clone(metrics),
        records: Arc::clone(records),
    });
    let table = RouteTable::new(ops_entries()).map_err(ServeError::Table)?;
    let router = ops_router(
        table,
        Arc::clone(&ready) as Arc<dyn OpsProbe>,
        FrameConfig {
            metrics: Arc::clone(metrics),
            ..FrameConfig::default()
        },
    )?;
    Ok((ready, router))
}

/// The router with the files routes, their worker and the notebook files' bytes, these two only with a store, and what
/// `ingest` tasks load with.
type FilesRoutes = (
    ApiRouter<PublicState>,
    Option<VolumeCopies>,
    Option<Arc<dyn Contents>>,
    Arc<dyn VolumeLoads>,
);

/// The volumes' files routes, the shared results read from `shares` and, where the computes read the files
/// (`with_loads`), the table loads from them; without a store for files, none of them. An `ingest` task copies the
/// tables of a registered database everywhere, and files where there are table loads.
pub(super) async fn files_routes(
    router: ApiRouter<PublicState>,
    store: &Store,
    volumes: Option<VolumeStore>,
    shares: Arc<dyn ShareSource>,
    (statements, iceberg_state, access): (StatementApi, IcebergState, Arc<dyn AccessCheck>),
    with_loads: bool,
) -> Result<FilesRoutes, ServeError> {
    let ingest = |files| -> Arc<dyn VolumeLoads> {
        Arc::new(JobIngest {
            ingest: Ingest::new(iceberg_state.clone(), files),
            statements: statements.clone(),
            volumes: JobVolumes::new(store.clone()),
        })
    };
    let Some(volumes) = volumes else {
        log(
            "volumes",
            &format!(
                "no files routes ({} and {STORAGE_ROOT} unset)",
                crate::object_store::URL
            ),
        );
        return Ok((router, None, None, ingest(None)));
    };
    log("volumes", &format!("files on {volumes}"));
    let Mounted {
        router,
        copies,
        sources,
        contents,
    } = Box::pin(volumes.mount(router, store, shares)).await?;
    let (router, volume_loads) = match sources.filter(|_| with_loads) {
        Some(files) => {
            let volume_loads = ingest(Some(Arc::clone(&files)));
            let runner = StatementLoads::new(statements, store.clone());
            let loads = TableLoads::new(iceberg_state, files, Arc::new(runner), access);
            let router = table_loads::mount(router, &loads).await?;
            (router, volume_loads)
        }
        None => (router, ingest(None)),
    };
    Ok((router, Some(copies), Some(contents), volume_loads))
}

/// The folder the MCP's tool calls are spooled in; `None` when it is not configured.
pub(super) fn open_spool(config: &ServeConfig) -> Result<Option<Arc<Spool>>, ServeError> {
    let Some(dir) = &config.mcp_spool_dir else {
        log(
            "mcp",
            &format!("tool calls are not recorded ({MCP_SPOOL_DIR} unset)"),
        );
        return Ok(None);
    };
    let spool = Spool::open(dir, DEFAULT_SHARE)
        .map_err(|e| ServeError::Config(format!("{MCP_SPOOL_DIR}: {e}")))?;
    Ok(Some(Arc::new(spool)))
}

/// The compute-internal listener and its routes, whose token issuer is the bound address.
pub(super) async fn open_compute_internal(
    config: &ServeConfig,
    parts: compute_internal::Parts<'_>,
) -> Result<Option<(TcpListener, Router)>, ServeError> {
    let Some(addr) = config.compute_internal else {
        return Ok(None);
    };
    let listener = bind(addr).await?;
    let bound = listener.local_addr().unwrap_or(addr);
    log("compute_internal", &bound.to_string());
    let router = compute_internal::router_at(bound, parts)?;
    Ok(Some((listener, router)))
}

/// The programs' TLS listener over `router`; `None` without its settings.
pub(super) async fn open_programs_tls(
    config: &ServeConfig,
    router: Option<Router>,
) -> Result<Option<(TcpListener, Router, Arc<ProgramsTls>)>, ServeError> {
    let (Some(tls), Some(router)) = (&config.programs_tls, router) else {
        return Ok(None);
    };
    let listener = bind(tls.addr).await?;
    log(
        "programs_tls",
        &listener.local_addr().unwrap_or(tls.addr).to_string(),
    );
    Ok(Some((
        listener,
        router,
        ProgramsTls::new(tls.names.clone()),
    )))
}

/// The programs' socket over `router`; `None` without its path.
pub(super) fn open_programs_socket(
    config: &ServeConfig,
    router: &Router,
) -> Result<Option<(UnixListener, Router, PathBuf)>, ServeError> {
    let Some(path) = &config.programs_socket else {
        return Ok(None);
    };
    let listener =
        bind_unix(path, PROGRAMS_SOCKET_MODE).map_err(|source| ServeError::BindSocket {
            path: path.clone(),
            source,
        })?;
    log("programs_socket", &path.display().to_string());
    Ok(Some((listener, router.clone(), path.clone())))
}

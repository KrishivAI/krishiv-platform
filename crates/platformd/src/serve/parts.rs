// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The parts of the start that wait for nothing: the sign-in state, the order of the public mounts and the console.
//! Each feature's mounts are in [`super::features`].
//!
//! They are plain functions, called in this order by the start: what each one builds and moves is on its own stack
//! frame, gone when it returns, and not on the frame of the start's future, which lies under every call it makes.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::console::Console;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::emit::Events;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Protocol, RouteTable};
use krishiv_platform_catalog::api::browse::BrowseRoutes;
use krishiv_platform_catalog::iceberg::routes::{
    BODY_LIMIT as ICEBERG_BODY_LIMIT, DEADLINE as ICEBERG_DEADLINE, IcebergState,
    ROOT as ICEBERG_ROOT, frame_error,
};
use krishiv_platform_catalog::samples::route::Samples;
use krishiv_platform_catalog::trash::FolderPurge;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::compute_api::{ComputeApi, ComputeRules};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::exchange_keys::OutboundExchangeKeys;
use krishiv_platform_identity::oidc_client::OutboundOidcClient;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_records::serve::{IngestCounters, IngestService};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_tenancy::purge::WorkspaceFolders;
use krishiv_platform_types::clock::Clock;

use super::features::{access, catalog, computes, health, identity, records, webhooks};
use super::listeners::browser_origin;
use super::routes::frame_routes;
use super::storage::StorageHealth;
use super::{CONSOLE_FILES, ServeConfig, ServeError, log, rp_id, sign_in_host};
use crate::compute_loop::Computes;
use crate::computes_mount::{self, SetupComputes};
use crate::ext::Extensions;
use crate::folder_purge::{FolderPurges, TemporaryFiles};
use crate::install_authority::InstallAuthority;
use crate::managed::StorageRoot;
use crate::mounts::{self, PublicState};
use crate::statement_access::DecisionStatements;
use crate::system_health::KeptRoot;
use crate::volume_access::PublicCheck;
use crate::volume_files::VolumeStore;

/// The sign-in routes' state, over the install's `computes` and `signer`.
pub(super) fn auth_api(
    config: &ServeConfig,
    store: &Store,
    computes: &ComputeApi,
    clock: &Arc<dyn Clock>,
    signer: &TokenSignerSlot,
    oidc: Arc<OutboundOidcClient>,
) -> Result<AuthApi, ServeError> {
    let auth = AuthApi::new(
        store.clone(),
        sign_in_host(&config.console_url),
        env!("CARGO_PKG_VERSION"),
    )
    .with_clock(Arc::clone(clock))
    .with_setup_compute(Arc::new(SetupComputes::new(computes.clone())))
    .with_mcp_signer(signer.clone())
    .with_compute_tokens(
        Arc::new(DecisionStatements::new(store.clone(), Arc::clone(clock))),
        signer.clone(),
    )
    .with_statement_tokens(
        Arc::new(DecisionStatements::new(store.clone(), Arc::clone(clock))),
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
            .chain(krishiv_platform_pipelines::OWNED_KINDS)
            .copied(),
    );
    let auth = crate::catalog_wiring::wire(auth);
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
    let exchange_keys = OutboundExchangeKeys::for_install(config.egress.clone(), Arc::clone(clock))
        .map_err(|e| ServeError::Config(format!("the token exchange's key client: {e}")))?;
    Ok(auth
        .with_oidc(oidc)
        .with_exchange_keys(Arc::new(exchange_keys)))
}

/// The public router over `table`, with its checks and records, and the frame's, identity's, access', tenancy's and
/// computes' routes. Also gives the access check, for the routes mounted later.
pub(super) fn api_routes(
    table: RouteTable,
    auth: &AuthApi,
    store: &Store,
    clock: &Arc<dyn Clock>,
    limits: RequestLimits,
    events: Option<Arc<Events>>,
    ext: &Extensions,
) -> Result<(ApiRouter<PublicState>, Arc<dyn AccessCheck>), ServeError> {
    // One check for the gate and for `/me/capabilities`, so the console's menu cannot differ from the routes.
    let access: Arc<dyn AccessCheck> = Arc::new(PublicCheck::new(store));
    let router = ApiRouter::new(table, Listener::Public)
        .authenticate(axum::middleware::from_fn_with_state(
            auth.clone(),
            authenticate,
        ))
        .access(Arc::clone(&access))
        .denials(
            Denials::new(store.clone(), Arc::clone(clock)).settings(
                krishiv_platform_tenancy::settings::KEYS
                    .iter()
                    .map(|(key, ..)| *key)
                    .chain(krishiv_platform_identity::org_setting_routes::KEYS),
            ),
        )
        .idempotency(Idempotency::new(store.clone(), Arc::clone(clock)))
        // Before the mounts: only what is mounted after it is recorded.
        .events(events);
    let router = frame_routes(router, store, limits)?;
    let router = identity::mount(router)?;
    let router = access::mount(router, store, Arc::clone(&access), ext)?;
    let router = computes::mount(router)?;
    Ok((router, access))
}

/// The computes' rules under the configured engines, admission limits and sizes. Out of line, like [`records_ingest`]: what
/// it holds would otherwise widen the start future's stack frame.
#[inline(never)]
pub(super) fn compute_rules(
    backend: &str,
    computes: Option<&Computes>,
    admission: Admission,
    sizes: SizeList,
) -> Result<ComputeRules, ServeError> {
    let engines = computes.map(Computes::engines).transpose()?;
    computes_mount::install_rules(backend, engines, admission, sizes)
        .map_err(|e| ServeError::Config(format!("the computes' idle maximum: {e}")))
}

/// The records ingest and its report route on `router`.
#[inline(never)]
pub(super) fn records_ingest(
    router: ApiRouter<PublicState>,
    store: &Store,
    records: Arc<IngestCounters>,
) -> Result<(ApiRouter<PublicState>, IngestService), ServeError> {
    let ingest = IngestService::new(store.clone(), records);
    Ok((records::mount_ingest(router, &ingest)?, ingest))
}

/// What deletes the files of purged tables and volumes, and the folders a deleted workspace leaves: one
/// [`FolderPurges`], for the two modules that ask for them.
pub(super) struct PurgeFiles {
    pub(super) objects: Arc<dyn FolderPurge>,
    pub(super) workspaces: Arc<dyn WorkspaceFolders>,
}

/// What [`folder_purges`] prepares: the removal of purged folders and of the storage root's temporary files.
type FolderWork = (Option<PurgeFiles>, Option<Arc<dyn Work>>);

/// The removal of purged folders, over the storage root and the volumes' object store this start has, and the removal
/// of the storage root's old temporary files.
pub(super) fn folder_purges(
    config: &ServeConfig,
    kept_root: Option<&KeptRoot>,
    volumes: Option<&VolumeStore>,
) -> FolderWork {
    let root = config.storage_root.as_ref();
    let object_store = volumes.and_then(VolumeStore::object_store);
    let purge_files = (root.is_some() || object_store.is_some()).then(|| {
        let purges = Arc::new(FolderPurges::new(
            root.map(|root| (root, kept_root.cloned())),
            object_store,
            Arc::new(|line: &str| log("trash_purge_files", line)),
        ));
        PurgeFiles {
            objects: Arc::clone(&purges) as _,
            workspaces: purges,
        }
    });
    let swept = root
        .filter(|_| kept_root.is_some())
        .and_then(StorageRoot::folder);
    let temporary_files = swept.map(|folder| {
        Arc::new(TemporaryFiles::new(
            folder,
            Arc::new(|line: &str| log("storage_temporary_files", line)),
        )) as Arc<dyn Work>
    });
    (purge_files, temporary_files)
}

/// Mounts the samples, the install's health, the organization's overview, the backups, the trash and the catalog's
/// browse routes.
pub(super) fn catalog_routes(
    router: ApiRouter<PublicState>,
    config: &ServeConfig,
    store: &Store,
    storage: StorageHealth,
    authority: Option<&Arc<InstallAuthority>>,
    samples: &Samples,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = catalog::mount_sample_routes(router, samples)?;
    let router = health::mount(router, config, store, storage, authority)?;
    catalog::mount_pages(router, store, browse)
}

/// Mounts the last routes and the Iceberg protocol root, and ends the public router.
pub(super) fn finished_api(
    router: ApiRouter<PublicState>,
    operations: &Operations,
    iceberg_state: &IcebergState,
    public_state: PublicState,
    frame: FrameConfig,
) -> Result<Router, ServeError> {
    // The Iceberg routes inside the frame under their own root (see `mounts`): their errors keep the protocol's
    // body, the root takes a bearer credential only, and a commit's own time limits fit in its deadline.
    let iceberg = Protocol::new(
        ICEBERG_ROOT,
        mounts::iceberg(iceberg_state.clone()),
        frame_error,
    )
    .deadline(ICEBERG_DEADLINE)
    .body_limit(ICEBERG_BODY_LIMIT);
    let router = webhooks::mount(router)?;
    Ok(mount_operations(router, operations)?
        .protocol(iceberg)?
        .finish(public_state, frame)?)
}

/// Serves the console beside the API, under the forwarded-address rule.
pub(super) fn with_console(
    config: &ServeConfig,
    public_router: Router,
) -> Result<Router, ServeError> {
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
    Ok(match config.forwarded.clone() {
        Some(rule) => rule.apply(public_router),
        None => public_router,
    })
}

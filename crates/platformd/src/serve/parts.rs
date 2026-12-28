// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The parts of the start that wait for nothing: the sign-in state, the public routes and the console.
//!
//! They are plain functions, called in this order by the start: what each one builds and moves is on its own stack
//! frame, gone when it returns, and not on the frame of the start's future, which lies under every call it makes.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::console::Console;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::emit::Events;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::system_health::{SystemHealth, mount_system_health};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, Protocol, RouteTable};
use krishiv_platform_catalog::api::branch_routes::mount_branches;
use krishiv_platform_catalog::api::browse::{BrowseRoutes, mount_browse};
use krishiv_platform_catalog::api::trash_routes::mount_trash;
use krishiv_platform_catalog::connections::Connections;
use krishiv_platform_catalog::connections::routes::mount_connections;
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_catalog::context::routes::mount_context;
use krishiv_platform_catalog::iceberg::routes::{
    BODY_LIMIT as ICEBERG_BODY_LIMIT, DEADLINE as ICEBERG_DEADLINE, IcebergState,
    ROOT as ICEBERG_ROOT, frame_error,
};
use krishiv_platform_catalog::location::Location;
use krishiv_platform_catalog::proposals::routes::{Proposals, mount_proposals};
use krishiv_platform_catalog::samples::route::{Samples, mount_samples};
use krishiv_platform_catalog::storage::Storage;
use krishiv_platform_catalog::storage::credentials::mount_storage_credentials;
use krishiv_platform_catalog::storage::locations::mount_external_locations;
use krishiv_platform_catalog::trash::FolderPurge;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::compute_api::{ComputeApi, ComputeRules};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::exchange_keys::OutboundExchangeKeys;
use krishiv_platform_identity::oidc_client::OutboundOidcClient;
use krishiv_platform_identity::org::Edition;
use krishiv_platform_identity::overview::Install;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::logs::{FollowLimits, RunLogs};
use krishiv_platform_jobs::task_log::LogStore;
use krishiv_platform_projects::apply::Apply;
use krishiv_platform_projects::room::Limits;
use krishiv_platform_projects::routes::{Projects, mount_projects};
use krishiv_platform_records::report_route::mount_report;
use krishiv_platform_records::serve::{IngestCounters, IngestService};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_types::clock::Clock;

use super::listeners::browser_origin;
use super::routes::{frame_routes, identity_routes};
use super::sizes::size_rates;
use super::storage::StorageHealth;
use super::{
    AUTHORITY_DIR, CONSOLE_FILES, RELEASE, ServeConfig, ServeError, log, rp_id, sign_in_host,
};
use crate::access_mount::access_routes;
use crate::backup::{health::BackupPart, routes as backup_routes};
use crate::compute_loop::Computes;
use crate::computes_mount::{self, SetupComputes};
use crate::connection_access::ConnectionGrants;
use crate::ext::Extensions;
use crate::folder_purge::{FolderPurges, TemporaryFiles};
use crate::install_authority::InstallAuthority;
use crate::job_grants::HeldOnJobs;
use crate::managed::{STORAGE_ROOT, StorageRoot};
use crate::mounts::{self, PublicState};
use crate::statement_access::DecisionStatements;
use crate::storage_access::StorageGrants;
use crate::system_health::{CollectorPart, DatabasePart, DiskPart, KeptRoot, SigningKeyPart};
use crate::volume_access::PublicCheck;
use crate::volume_files::VolumeStore;
use crate::{flag_routes, webhook_routes};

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
    let router = identity_routes(router)?;
    let router = access_routes(router, store, Arc::clone(&access))?;
    let router = ext.tenancy.mount(router, store)?;
    let router = krishiv_platform_computes::statement_api::mount(router)?;
    // The compute routes (CM-T11) over the role decision and the install's rules (see `computes_mount`).
    let router = krishiv_platform_computes::compute_api::mount(router)?;
    Ok((router, access))
}

/// Mounts the jobs', their runs' and the projects' routes; the run logs are also the job loops'.
pub(super) fn job_routes(
    router: ApiRouter<PublicState>,
    store: &Store,
    metrics: &Arc<Metrics>,
    task_logs: Option<Arc<dyn LogStore>>,
) -> Result<(ApiRouter<PublicState>, RunLogs), ServeError> {
    let jobs = Jobs::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(metrics),
    )
    .rates(size_rates())
    .with_volumes(Arc::new(crate::JobVolumes::new(store.clone())))
    .with_grants(Arc::new(HeldOnJobs(store.clone())));
    let run_logs = RunLogs::new(jobs.clone(), task_logs, FollowLimits::default());
    let router = krishiv_platform_jobs::mount(router, &jobs, &run_logs)?;
    // Project deployments. No module brings a kind of object yet, so a plan that declares a resource is refused.
    let projects = Projects::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Limits::default(),
    );
    Ok((mount_projects(router, &projects)?, run_logs))
}

/// The computes' rules under the configured engines and admission limits. Out of line, like [`records_ingest`]: what
/// it holds would otherwise widen the start future's stack frame.
#[inline(never)]
pub(super) fn compute_rules(
    backend: &str,
    computes: Option<&Computes>,
    admission: Admission,
) -> Result<ComputeRules, ServeError> {
    let engines = computes.map(Computes::engines).transpose()?;
    computes_mount::install_rules(backend, engines, admission)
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
    Ok((mount_report(router, &ingest)?, ingest))
}

/// The loop that applies the project deployments, with the kinds of object the modules bring: none yet.
pub(super) fn project_apply(store: &Store) -> Apply {
    Apply::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        [],
        Arc::new(|deployment, error| log("project_apply", &format!("{deployment}: {error:?}"))),
    )
}

/// What [`folder_purges`] prepares: the removal of purged folders and of the storage root's temporary files.
type FolderWork = (Option<Arc<dyn FolderPurge>>, Option<Arc<dyn Work>>);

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
        Arc::new(FolderPurges::new(
            root.map(|root| (root, kept_root.cloned())),
            object_store,
            Arc::new(|line: &str| log("trash_purge_files", line)),
        )) as Arc<dyn FolderPurge>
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
    let router = mount_samples(router, samples)?;
    // The install's health (OP-1 piece 4), for the organization's admins; mounted here only (self-hosted).
    let disk_folders = storage
        .kept_root
        .as_ref()
        .map(|r: &KeptRoot| (r.folder().to_owned(), STORAGE_ROOT))
        .into_iter()
        .chain(config.authority_dir.clone().map(|d| (d, AUTHORITY_DIR)));
    let system_health = SystemHealth::new(env!("CARGO_PKG_VERSION"), &RELEASE.to_string())
        .part(Arc::new(DatabasePart::new(store.clone(), RELEASE)))
        .part(Arc::new(storage.part))
        .part(Arc::new(SigningKeyPart::new(authority.cloned())))
        .part(Arc::new(CollectorPart))
        .part(Arc::new(DiskPart::new(disk_folders)))
        .part(Arc::new(BackupPart::new(store.clone())));
    let router = mount_system_health(router, &system_health)?;
    let router = krishiv_platform_identity::overview::mount(
        router,
        Install {
            edition: Edition::Open,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            health: Some(system_health),
        },
    )?;
    let has_store = config.object_store.is_some();
    let backups = backup_routes::Backups::new(store.clone(), &config.backup, has_store);
    let router = backup_routes::mount(router, &backups)?;
    let router = mount_trash(router, &crate::trash::trash_routes(store.clone()))?;
    Ok(mount_browse(router, browse)?)
}

/// Mounts the branches', the context items' and the proposals' routes; the MCP tools read the same context items.
pub(super) fn proposal_routes(
    router: ApiRouter<PublicState>,
    store: &Store,
    iceberg_state: &IcebergState,
) -> Result<(ApiRouter<PublicState>, ContextItems), ServeError> {
    let router = mount_branches(router, &crate::trash::branch_routes(store.clone()))?;
    // What the workspace wrote about its tables: the routes, and the MCP tools that read the same items.
    let context = ContextItems::new(
        iceberg_state.clone(),
        Arc::new(RoleCheck::new(store.clone())),
    );
    let router = mount_context(router, &context)?;
    // The inbox of what agents proposed.
    let proposals = Proposals::new(store.clone(), Arc::new(RoleCheck::new(store.clone())));
    Ok((mount_proposals(router, &proposals)?, context))
}

/// Mounts the connections', the storage credentials' and the external locations' routes.
pub(super) fn connection_routes(
    router: ApiRouter<PublicState>,
    config: &ServeConfig,
    store: &Store,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let connections = Connections::new(store.clone(), Arc::new(ConnectionGrants));
    let router = mount_connections(router, &connections)?;
    // An external location never lies in the platform's own bucket. The storage folder needs no such check: a location
    // is on S3, and the folder is not.
    let lake = config
        .object_store
        .as_ref()
        .map(|o| Location::parse(&format!("s3://{}", o.bucket)))
        .transpose()
        .map_err(|e| ServeError::Config(format!("{}: {e}", crate::object_store::BUCKET)))?;
    let storage = Storage::new(store.clone(), Arc::new(StorageGrants), lake);
    let router = mount_storage_credentials(router, &storage)?;
    Ok(mount_external_locations(router, &storage)?)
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
    // The webhook routes (`api.md` section 8a). No secrets store yet, so a create answers `503`.
    let router = webhook_routes::mount(router)?;
    let router = flag_routes::mount(router)?;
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

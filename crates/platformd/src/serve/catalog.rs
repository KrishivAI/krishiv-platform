// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's side of the start: managed storage, the samples, the branches' work and the object routes.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::ApiRouter;
use krishiv_platform_catalog::api::branch_routes::mount_branches;
use krishiv_platform_catalog::api::browse::{BrowseRoutes, mount_browse};
use krishiv_platform_catalog::api::trash_routes::mount_trash;
use krishiv_platform_catalog::branches::bases::BranchBases;
use krishiv_platform_catalog::branches::cleanup::BranchCleanup;
use krishiv_platform_catalog::branches::strays::StrayRefs;
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_catalog::context::routes::mount_context;
use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::proposals::routes::{Proposals, mount_proposals};
use krishiv_platform_catalog::samples::bundle::DirBundle;
use krishiv_platform_catalog::samples::install::SampleData;
use krishiv_platform_catalog::samples::sweep::sweep;
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;

use super::config::{SAMPLES_DIR, ServeConfig};
use super::{START_STEP_TIMEOUT, ServeError, log};
use crate::managed::{ManagedCommits, STORAGE_ROOT};
use crate::mounts;
use crate::system_health::KeptRoot;

/// What the managed storage root gives the catalog's routes.
pub(super) struct Managed {
    /// The root's folder as it was at the start; `None` without a root.
    pub(super) kept_root: Option<KeptRoot>,
    /// The Iceberg commit path.
    pub(super) commits: Arc<dyn Commits>,
    /// The sample bundle.
    pub(super) bundle: Arc<dyn SampleData>,
}

/// Prepares the managed storage root and opens the sample bundle, as `config` gives them.
pub(super) fn managed_storage(config: &ServeConfig) -> Result<Managed, ServeError> {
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
    Ok(Managed {
        kept_root,
        commits,
        bundle,
    })
}

/// The branches' housekeeping work.
pub(super) fn branch_work(iceberg_state: &IcebergState) -> Vec<Arc<dyn Work>> {
    vec![
        Arc::new(BranchCleanup::new(iceberg_state.clone())),
        Arc::new(BranchBases::new(iceberg_state.clone())),
        Arc::new(StrayRefs::new(iceberg_state.clone(), |found| {
            log("branch_ref_check", &found.to_string())
        })),
    ]
}

/// Ends the sample installs a stopped `platformd` left `installing`.
pub(super) async fn end_stopped_installs(store: &Store) -> Result<(), ServeError> {
    // An install a stopped `platformd` left `installing` ends `failed` before the route is served (one process in
    // phase 1, so no run of another process is cut short).
    // Bounded like the other start steps: a transaction holding a stopped install's row lock cannot keep both
    // listeners unbound. Each install it ended is committed, so the next start selects only the rest.
    let swept = tokio::time::timeout(START_STEP_TIMEOUT, sweep(store, 0))
        .await
        .map_err(|_| ServeError::Timeout("the samples sweep"))??;
    if !swept.installs.is_empty() {
        log(
            "samples",
            &format!("ended {} stopped install(s) failed", swept.installs.len()),
        );
    }
    Ok(())
}

/// Mounts the trash and the browse routes.
pub(super) fn object_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = mount_trash(router, &crate::trash::trash_routes(store.clone()))?;
    let router = mount_browse(router, browse)?;
    Ok(router)
}

/// Mounts the branches, the context items and the proposals.
pub(super) fn context_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    iceberg_state: &IcebergState,
) -> Result<(ApiRouter<mounts::PublicState>, ContextItems), ServeError> {
    let router = mount_branches(router, &crate::trash::branch_routes(store.clone()))?;
    // What the workspace wrote about its tables: the routes, and the MCP tools that read the same items.
    let context = ContextItems::new(
        iceberg_state.clone(),
        Arc::new(RoleCheck::new(store.clone())),
    );
    let router = mount_context(router, &context)?;
    // The inbox of what agents proposed.
    let proposals = Proposals::new(store.clone(), Arc::new(RoleCheck::new(store.clone())));
    let router = mount_proposals(router, &proposals)?;
    Ok((router, context))
}

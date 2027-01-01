// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's side of the start: the housekeeping work that commits to tables and the sweep of stopped sample installs.

use std::sync::Arc;

use krishiv_platform_catalog::branches::bases::BranchBases;
use krishiv_platform_catalog::branches::cleanup::BranchCleanup;
use krishiv_platform_catalog::branches::strays::StrayRefs;
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::maintenance::expiry::SnapshotExpiry;
use krishiv_platform_catalog::samples::sweep::sweep;
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;

use super::{START_STEP_TIMEOUT, ServeError, log};

/// The housekeeping work that commits to tables: the branches' and the snapshot expiry.
pub(super) fn branch_work(iceberg_state: &IcebergState) -> Vec<Arc<dyn Work>> {
    vec![
        Arc::new(BranchCleanup::new(iceberg_state.clone())),
        Arc::new(BranchBases::new(iceberg_state.clone())),
        Arc::new(SnapshotExpiry::new(iceberg_state.clone())),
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

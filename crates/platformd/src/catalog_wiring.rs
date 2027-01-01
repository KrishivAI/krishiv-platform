// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `serve` takes from the catalog module for the sign-in routes and for the housekeeping task.

use krishiv_platform_catalog::{defaults, personal, workspace_names::WorkspaceNames};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_store::Store;
use std::{future::Future, sync::Arc};

use crate::log_text::log_error;

/// The catalog's workspace names, and each added member's personal schema in the add's transaction
/// (catalog.md section 4.2).
pub(crate) fn wire(auth: AuthApi) -> AuthApi {
    auth.with_catalog(Arc::new(WorkspaceNames))
        .with_member_step(Arc::new(personal::PersonalSchemas))
}

/// Makes what was not made at the time, until `stop`: the personal schemas the member step could not (a team's
/// members, a workspace's creator, and those added before the workspace had its `users` catalog), and the default
/// catalogs of workspaces made before they were given them.
pub(crate) async fn backfills(store: Store, stop: impl Future<Output = ()>) {
    let personal = personal::Backfill::new(store.clone());
    let defaults = defaults::Backfill::new(store);
    tokio::select! {
        () = stop => {}
        () = async {
            tokio::join!(
                personal.run(|e| log_error("personal_schemas_failed", None, e)),
                defaults.run(|e| log_error("default_catalogs_failed", None, e)),
            );
        } => {}
    }
}

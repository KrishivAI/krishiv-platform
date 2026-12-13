// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The catalog's trash as this program composes it: every purged or hard-deleted securable loses its grants in the
//! same transaction (`catalog.md` section 5.1a). The trash is catalog's and the grants are access's, two modules that
//! never depend on each other, so the hook between them is here.

use std::sync::Arc;

use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_catalog::api::trash_routes::TrashRoutes;
use krishiv_platform_catalog::{Level, PurgeHook, Trash};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::trash_gate::TrashGrants;

/// Deletes a purged securable's grants ([`purge_grants`]).
struct GrantsPurge;

impl PurgeHook for GrantsPurge {
    fn purged<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        _level: Level,
        id: Uuid,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(purge_grants(conn, org_id, workspace_id, id))
    }
}

/// The trash every drop and the purge of this program go through. It has no folder purge yet, so a dropped managed
/// table or volume stays held past its time.
#[must_use]
pub fn trash() -> Trash {
    Trash::default().with_hook(Arc::new(GrantsPurge))
}

/// The `GET /dropped`, `:undrop` and `:purge` routes over [`trash`], decided by the caller's grants.
#[must_use]
pub fn trash_routes(store: Store) -> TrashRoutes {
    TrashRoutes::new(store, trash(), Arc::new(TrashGrants))
}
